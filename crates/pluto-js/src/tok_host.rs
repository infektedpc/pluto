//! Host trampoline for tok-js's JIT (2026-12-15).
//!
//! tok-js is a JS engine + baseline JIT written in Tok. Tok has no
//! function pointers, so the embedder provides the two operations
//! the JIT cannot express: allocate executable memory, and call
//! into it. The tok-js repo's `jit_shim.c` is the 15-line C version
//! for its CLI; this module is Pluto's Rust host providing the same
//! symbols, so when tok-js is linked into Pluto as a static library
//! its `extern fn tok_jit_alloc` / `tok_jit_call_d` resolve here.
//!
//! **W^X**: allocation is RW, [`tok_jit_seal`] flips it to RX once
//! emission is done. tok-js JIT stage 2 calls seal before first
//! execution (verified in js.tok), so Pluto never needs RWX.
//! [`tok_jit_alloc_rwx`] remains only as a harness fallback for
//! older tok-js builds; page code runs from sealed RX memory.
//!
//! ABI (must match tok-js's extern declarations exactly):
//! ```c
//! void  *tok_jit_alloc(long size);            // RW, page-rounded, NULL on failure
//! long   tok_jit_seal(void *ptr, long size);  // RW -> RX, 0 ok, -1 failure
//! double tok_jit_call_d(void *fn, double *args);
//! double tok_jit_call2(void *fn, double *args, long *bail);
//! long   tok_libm_addr(long id);  // Math intrinsic addresses, ids 1..=12
//! ```
//! `tok_jit_call_d`'s callee is `double (*)(double *)`: JIT code
//! reads its arguments from the array and returns one `f64` in
//! xmm0. That is tok-js's baseline-JIT calling convention; if it
//! changes, this module and the spec in `TOK-JS-EMBEDDING.md`
//! change together.

#![allow(unsafe_code)] // the trampoline is unsafe by definition; each block says why

use core::ffi::c_void;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe extern "C" {
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod imp {
    use super::*;
    pub const PROT_READ: i32 = 1;
    pub const PROT_WRITE: i32 = 2;
    pub const PROT_EXEC: i32 = 4;
    pub const MAP_PRIVATE: i32 = 2;
    pub const MAP_ANONYMOUS: i32 = 0x20;
    pub const PAGE: i64 = 4096;

    pub fn page_round(size: i64) -> usize {
        (((size + PAGE - 1) / PAGE) * PAGE) as usize
    }

    pub fn alloc(size: i64, prot: i32) -> *mut c_void {
        if size <= 0 {
            return core::ptr::null_mut();
        }
        // SAFETY: anonymous private mapping, page-rounded length,
        // no file. Failure is reported as NULL, which tok-js checks.
        let ptr = unsafe {
            mmap(
                core::ptr::null_mut(),
                page_round(size),
                prot,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr as isize == -1 {
            core::ptr::null_mut()
        } else {
            ptr
        }
    }
}

/// Allocate `size` bytes for JIT emission: RW, page-rounded.
/// Returns NULL on failure or non-positive size.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_alloc(size: i64) -> *mut c_void {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        imp::alloc(size, imp::PROT_READ | imp::PROT_WRITE)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = size;
        core::ptr::null_mut() // no JIT on this platform; tok-js stays interpreted
    }
}

/// CLI-parity RWX allocation. Pluto page code must not use this;
/// it exists so a tok-js build that does not call [`tok_jit_seal`]
/// yet can still be linked and benched in the harness.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_alloc_rwx(size: i64) -> *mut c_void {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        imp::alloc(size, imp::PROT_READ | imp::PROT_WRITE | imp::PROT_EXEC)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = size;
        core::ptr::null_mut()
    }
}

/// Flip an allocation from RW to RX after emission (W^X).
/// Returns 0 on success, -1 on failure.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_seal(ptr: *mut c_void, size: i64) -> i64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if ptr.is_null() || size <= 0 {
            return -1;
        }
        // SAFETY: ptr/size are a live tok_jit_alloc mapping (the
        // caller's contract, same as the C shim's); mprotect only
        // changes its protection to RX.
        let rc = unsafe { mprotect(ptr, imp::page_round(size), imp::PROT_READ | imp::PROT_EXEC) };
        if rc == 0 { 0 } else { -1 }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = (ptr, size);
        -1
    }
}

/// Call JIT code at `func` with an argument array; returns its f64.
///
/// # Safety (caller contract, inherited from the C shim)
/// `func` must point at sealed RX code with the
/// `double (*)(double *)` convention, and `args` must hold as many
/// f64s as that code reads. tok-js's codegen is the only producer.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_call_d(func: *mut c_void, args: *mut f64) -> f64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if func.is_null() {
            return f64::NAN;
        }
        // SAFETY: see the caller contract above.
        let f: unsafe extern "C" fn(*mut f64) -> f64 = unsafe { core::mem::transmute(func) };
        unsafe { f(args) }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = (func, args);
        f64::NAN
    }
}

/// Call JIT code with args + bail block (JIT stage 2 convention:
/// `double (*)(double *, long *)`, bail[0] = 0 ok / 1 guard bailout).
///
/// # Safety (caller contract, inherited from the C shim)
/// Same as [`tok_jit_call_d`], plus `bail` must hold the i64 status
/// block the JIT code writes.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_call2(func: *mut c_void, args: *mut f64, bail: *mut i64) -> f64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if func.is_null() {
            return f64::NAN;
        }
        // SAFETY: see the caller contract above.
        let f: unsafe extern "C" fn(*mut f64, *mut i64) -> f64 =
            unsafe { core::mem::transmute(func) };
        unsafe { f(args, bail) }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = (func, args, bail);
        f64::NAN
    }
}

// Math helpers whose addresses JIT code calls directly. Semantics
// mirror tok-js's jit_shim.c exactly (JS edge cases libm gets wrong).
extern "C" fn tok_math_pow(x: f64, y: f64) -> f64 {
    if y.is_nan() {
        return f64::NAN;
    }
    if (x == 1.0 || x == -1.0) && y.is_infinite() {
        return f64::NAN;
    }
    x.powf(y)
}
extern "C" fn tok_math_round(x: f64) -> f64 {
    // JS Math.round: half toward +Infinity, -0 preserved.
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    let r = if x - f < 0.5 { f } else { f + 1.0 };
    if r == 0.0 && x < 0.0 { -0.0 } else { r }
}
macro_rules! math1 {
    ($name:ident, $m:ident) => {
        extern "C" fn $name(x: f64) -> f64 {
            x.$m()
        }
    };
}
math1!(tok_math_log, ln);
math1!(tok_math_exp, exp);
math1!(tok_math_sin, sin);
math1!(tok_math_cos, cos);
math1!(tok_math_tan, tan);
math1!(tok_math_asin, asin);
math1!(tok_math_acos, acos);
math1!(tok_math_atan, atan);
extern "C" fn tok_math_atan2(y: f64, x: f64) -> f64 {
    y.atan2(x)
}
extern "C" fn tok_math_fmod(x: f64, y: f64) -> f64 {
    x % y
}

/// Address of a Math helper for JIT-emitted calls. IDs must match
/// jitCallLibm callers in js.tok (and jit_shim.c): 1 pow, 2 log,
/// 3 exp, 4 sin, 5 cos, 6 tan, 7 asin, 8 acos, 9 atan, 10 atan2,
/// 11 fmod, 12 round. Unknown id returns 0.
#[unsafe(no_mangle)]
pub extern "C" fn tok_libm_addr(id: i64) -> i64 {
    let p: usize = match id {
        1 => tok_math_pow as *const () as usize,
        2 => tok_math_log as *const () as usize,
        3 => tok_math_exp as *const () as usize,
        4 => tok_math_sin as *const () as usize,
        5 => tok_math_cos as *const () as usize,
        6 => tok_math_tan as *const () as usize,
        7 => tok_math_asin as *const () as usize,
        8 => tok_math_acos as *const () as usize,
        9 => tok_math_atan as *const () as usize,
        10 => tok_math_atan2 as *const () as usize,
        11 => tok_math_fmod as *const () as usize,
        12 => tok_math_round as *const () as usize,
        _ => 0,
    };
    p as i64
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;

    /// Emit `double f(double *args) { return args[0] + args[1]; }`
    /// by hand, seal it W^X, and call it through the trampoline —
    /// exactly the shape tok-js's JIT produces.
    #[test]
    fn alloc_seal_call_round_trip() {
        // movsd xmm0,[rdi]; addsd xmm0,[rdi+8]; ret
        let code: [u8; 12] = [
            0xF2, 0x0F, 0x10, 0x07, // movsd xmm0, [rdi]
            0xF2, 0x0F, 0x58, 0x47, 0x08, // addsd xmm0, [rdi+8]
            0xC3, // ret
            0x90, 0x90,
        ];
        let ptr = tok_jit_alloc(code.len() as i64);
        assert!(!ptr.is_null());
        // SAFETY: ptr is a fresh RW mapping of at least code.len().
        unsafe {
            core::ptr::copy_nonoverlapping(code.as_ptr(), ptr as *mut u8, code.len());
        }
        assert_eq!(tok_jit_seal(ptr, code.len() as i64), 0);
        let mut args = [40.0f64, 2.0];
        assert_eq!(tok_jit_call_d(ptr, args.as_mut_ptr()), 42.0);
        // Sealed memory is RX: a second seal is a no-op success,
        // and bad inputs are refused, not crashed on.
        assert_eq!(tok_jit_seal(ptr, code.len() as i64), 0);
        assert_eq!(tok_jit_seal(core::ptr::null_mut(), 16), -1);
        assert!(tok_jit_alloc(0).is_null());
        assert!(tok_jit_call_d(core::ptr::null_mut(), args.as_mut_ptr()).is_nan());
    }
}
