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
//! void   pluto_console(long level, const char *msg, long len);
//! ```
//!
//! DOM family 1 (C11) adds the `pluto_host_*` externs at the
//! bottom of this module: host-owned window/document/location/
//! navigator state ([`TokDomState`]) that tok-js reaches through
//! its `__tokHost` bridge builtin and Pluto's JS prelude
//! (`tok/dom_prelude.js`). Semantics mirror the QuickJS bindings:
//! getters read state fresh, navigation requests are recorded for
//! the shell (never performed in-realm), unparseable URLs are
//! ignored, and setting the title with no head is refused (the
//! prelude throws `TypeError: the document has no head`).
//!
//! `pluto_console` (stage 2) is tok-js's console sink: the engine
//! formats the line (inspect form, space-joined, no trailing
//! newline) and calls here with a level (0 log, 1 info, 2 debug,
//! 3 warn, 4 error). Lines are captured as `(level, message)`
//! pairs — the same shape as `BindingState::console_lines` /
//! `TabJs::take_console_lines` on the QuickJS side — and mirrored
//! to `tracing` (target `pluto-js:console`), like
//! `bindings::dom::push_console_line`. One realm per process, so
//! one process-wide capture; [`TokJsRealm`] drains it.
//!
//! [`TokJsRealm`]: crate::tok_realm::TokJsRealm
//! `tok_jit_call_d`'s callee is `double (*)(double *)`: JIT code
//! reads its arguments from the array and returns one `f64` in
//! xmm0. That is tok-js's baseline-JIT calling convention; if it
//! changes, this module and the spec in `TOK-JS-EMBEDDING.md`
//! change together.

#![allow(unsafe_code)] // the trampoline is unsafe by definition; each block says why
// extern "C" entry points cannot be `unsafe fn` (tok-js calls them
// by symbol); each documents its caller contract instead.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use core::ffi::c_void;
use std::sync::Mutex;

/// Captured tok-js console lines as `(level, message)` pairs.
static CONSOLE_LINES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Clone the captured console lines without draining them.
pub fn console_lines() -> Vec<(String, String)> {
    CONSOLE_LINES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Drain the captured console lines (each line crosses once).
pub fn take_console_lines() -> Vec<(String, String)> {
    std::mem::take(&mut *CONSOLE_LINES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// tok-js console sink. `msg` is `len` UTF-8 bytes, not
/// NUL-terminated, no trailing newline; level 0 log, 1 info,
/// 2 debug, 3 warn, 4 error (unknown levels report as log).
///
/// # Safety (caller contract)
/// `msg` must point at `len` readable bytes for the call (or be
/// null only when `len` is 0). tok-js's console builtin is the
/// only producer.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_console(level: i64, msg: *const u8, len: i64) {
    let level = match level {
        1 => "info",
        2 => "debug",
        3 => "warn",
        4 => "error",
        _ => "log",
    };
    let message = if msg.is_null() || len <= 0 {
        String::new()
    } else {
        // SAFETY: see the caller contract above.
        let bytes = unsafe { core::slice::from_raw_parts(msg, len as usize) };
        String::from_utf8_lossy(bytes).into_owned()
    };
    match level {
        "warn" => tracing::warn!(target: "pluto-js:console", "{message}"),
        "error" => tracing::error!(target: "pluto-js:console", "{message}"),
        "debug" => tracing::debug!(target: "pluto-js:console", "{message}"),
        _ => tracing::info!(target: "pluto-js:console", "{message}"),
    }
    CONSOLE_LINES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((level.to_string(), message));
}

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

// ---- DOM family 1 host state + pluto_host_* externs (C11) ----

/// Host-owned state behind the tok-js DOM family 1 prelude
/// (`window` / `document` / `location` / `navigator` basics).
/// One realm per process, so one process-wide state, like the
/// console capture above. The production tab host will fill this
/// from its `DomHost` (title / document_url / window_name) and
/// drain `navigations` into `request_navigation`; until that
/// wiring lands, [`TokJsRealm`] exposes it directly for tests
/// and the embedding proof.
///
/// [`TokJsRealm`]: crate::tok_realm::TokJsRealm
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokDomState {
    /// `document.title` (host `DomHost::title`, "" when none).
    pub title: String,
    /// Whether the document has a `<head>` (`set_title` fails
    /// without one, mirroring the QuickJS binding's TypeError).
    pub has_head: bool,
    /// Document URL (`location.href`, host `document_url`;
    /// `about:blank` when unknown, as in the QuickJS bindings).
    pub url: String,
    /// `navigator.language` (Pluto has no locale plumbing yet;
    /// the QuickJS bindings hard-code `en-US` the same way).
    pub language: String,
    /// `navigator.onLine` (no offline mode yet; always true in
    /// production, settable here so the getter is proven live).
    pub online: bool,
    /// `document.readyState` (`loading` / `interactive` /
    /// `complete`).
    pub ready_state: String,
    /// `window.name` (host `window_name`).
    pub window_name: String,
    /// Recorded navigation requests `(resolved_url, replace)`
    /// from `location.assign/replace/href` setters and `reload`
    /// (a reload records the current URL, like the QuickJS
    /// binding). The shell performs them; the realm never
    /// navigates itself, so `location.href` keeps reading `url`
    /// until the host updates it.
    pub navigations: Vec<(String, bool)>,
}

impl Default for TokDomState {
    fn default() -> Self {
        Self {
            title: String::new(),
            has_head: true,
            url: "about:blank".to_string(),
            language: "en-US".to_string(),
            online: true,
            ready_state: "complete".to_string(),
            window_name: String::new(),
            navigations: Vec::new(),
        }
    }
}

static DOM_STATE: Mutex<TokDomState> = Mutex::new(TokDomState {
    title: String::new(),
    has_head: true,
    url: String::new(), // empty reads as about:blank; see dom_url
    language: String::new(),
    online: true,
    ready_state: String::new(),
    window_name: String::new(),
    navigations: Vec::new(),
});

fn dom_lock() -> std::sync::MutexGuard<'static, TokDomState> {
    DOM_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Snapshot of the DOM family 1 host state (defaults filled in:
/// an untouched state reads as `about:blank` / `en-US` /
/// `complete`, the QuickJS bindings' no-document answers).
pub fn dom_state() -> TokDomState {
    let mut state = dom_lock().clone();
    if state.url.is_empty() {
        state.url = "about:blank".to_string();
    }
    if state.language.is_empty() {
        state.language = "en-US".to_string();
    }
    if state.ready_state.is_empty() {
        state.ready_state = "complete".to_string();
    }
    state
}

/// Replace the DOM family 1 host state (host wiring / tests).
pub fn set_dom_state(state: TokDomState) {
    *dom_lock() = state;
}

/// Reset to the no-document defaults (tests; realm recreate).
pub fn reset_dom_state() {
    *dom_lock() = TokDomState::default();
}

/// Drain recorded navigation requests (each crosses once).
pub fn take_navigations() -> Vec<(String, bool)> {
    std::mem::take(&mut dom_lock().navigations)
}

fn dom_url(state: &TokDomState) -> &str {
    if state.url.is_empty() {
        "about:blank"
    } else {
        &state.url
    }
}

/// Copy `value` into the caller's buffer, returning its full
/// byte length (the engine retries with a bigger buffer when
/// the length exceeds capacity).
///
/// # Safety (caller contract)
/// `buf` must point at `cap` writable bytes (or be null only
/// when `cap` is 0). tok-js's `__tokHost` bridge is the only
/// producer.
unsafe fn copy_out(value: &str, buf: *mut u8, cap: i64) -> i64 {
    let bytes = value.as_bytes();
    if !buf.is_null() && cap > 0 {
        let n = bytes.len().min(cap as usize);
        // SAFETY: see the caller contract above.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n) };
    }
    bytes.len() as i64
}

/// Read a `(ptr, len)` UTF-8 slice argument.
///
/// # Safety (caller contract)
/// `ptr` must point at `len` readable bytes (or be null only
/// when `len` is 0).
unsafe fn read_str<'a>(ptr: *const u8, len: i64) -> &'a str {
    if ptr.is_null() || len <= 0 {
        return "";
    }
    // SAFETY: see the caller contract above.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len as usize) };
    core::str::from_utf8(bytes).unwrap_or("")
}

/// `document.title` getter. See [`copy_out`] for the contract.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_title(buf: *mut u8, cap: i64) -> i64 {
    let title = dom_lock().title.clone();
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&title, buf, cap) }
}

/// `document.title` setter: 1 accepted, 0 refused (no head).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_set_title(ptr: *const u8, len: i64) -> i64 {
    // SAFETY: caller contract of read_str.
    let value = unsafe { read_str(ptr, len) }.to_string();
    let mut state = dom_lock();
    if !state.has_head {
        return 0;
    }
    state.title = value;
    1
}

/// `location.href` / `document.URL` getter.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_url(buf: *mut u8, cap: i64) -> i64 {
    let url = dom_url(&dom_lock()).to_string();
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&url, buf, cap) }
}

/// Navigation request (`location.assign/replace`, `href` and
/// part setters): resolve `input` against the document URL and
/// record it for the shell. 1 recorded, 0 ignored (unparseable
/// input, mirroring `navigate_to` in the QuickJS bindings).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_navigate(ptr: *const u8, len: i64, replace: i64) -> i64 {
    // SAFETY: caller contract of read_str.
    let input = unsafe { read_str(ptr, len) }.to_string();
    let mut state = dom_lock();
    let base = dom_url(&state).to_string();
    let resolved = url::Url::parse(&input)
        .ok()
        .or_else(|| url::Url::parse(&base).ok()?.join(&input).ok())
        .map(|u| u.to_string());
    match resolved {
        Some(url) => {
            state.navigations.push((url, replace != 0));
            1
        }
        None => 0,
    }
}

/// `location.reload()`: record a navigation to the current URL
/// (the shell treats a same-URL request as a reload).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_reload() -> i64 {
    let mut state = dom_lock();
    let url = dom_url(&state).to_string();
    state.navigations.push((url, false));
    1
}

/// `navigator.userAgent`: the same per-origin string the wire
/// sends (`pluto_net::user_agent_for_url` on the document URL),
/// exactly as the QuickJS binding computes it.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_user_agent(buf: *mut u8, cap: i64) -> i64 {
    let url = dom_url(&dom_lock()).to_string();
    let ua = pluto_net::user_agent_for_url(&url);
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(ua, buf, cap) }
}

/// `navigator.language` getter.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_language(buf: *mut u8, cap: i64) -> i64 {
    let state = dom_state();
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&state.language, buf, cap) }
}

/// `navigator.onLine` getter (1 online, 0 offline).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_online() -> i64 {
    i64::from(dom_lock().online)
}

/// `document.readyState` getter.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_ready_state(buf: *mut u8, cap: i64) -> i64 {
    let state = dom_state();
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&state.ready_state, buf, cap) }
}

/// `window.name` getter.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_window_name(buf: *mut u8, cap: i64) -> i64 {
    let name = dom_lock().window_name.clone();
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&name, buf, cap) }
}

/// `window.name` setter: always accepted (1).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_set_window_name(ptr: *const u8, len: i64) -> i64 {
    // SAFETY: caller contract of read_str.
    let value = unsafe { read_str(ptr, len) }.to_string();
    dom_lock().window_name = value;
    1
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
