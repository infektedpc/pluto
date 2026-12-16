//! Stage-1 tok-js realm: [`JsEngine`] over tok-js, the JS engine +
//! baseline JIT written in Tok (see `TOK-JS-EMBEDDING.md`).
//!
//! Behind the `tok-js` cargo feature (off by default). QuickJS
//! ([`crate::TabRealm`]) remains the default engine and the deopt
//! path for everything tok-js cannot run yet: modules, top-level
//! await, bytecode, async. This realm is eval-only proof that the
//! embedding works — static lib, FFI, JIT code running in-process
//! through [`crate::tok_host`] — not a page engine yet.
//!
//! # Constraints (stage 1, honest list)
//!
//! * **One realm per process.** tok-js keeps global state; Pluto's
//!   renderer-process-per-tab shape fits, but two live
//!   [`TokJsRealm`]s would share one JS global. Enforced: the
//!   second `new()` errors. Dropping and recreating reuses the
//!   same engine state (globals persist) — there is no reset yet.
//! * **Syntax errors exit the process.** tok-js's lexer/parser
//!   `exit(1)` on a parse error; JS exceptions are captured by the
//!   wrapper's try/catch and returned as [`JsError::Exception`],
//!   but a syntax error is fatal until js.tok returns parse errors
//!   (tok-js side, stage 2). Do not feed page scripts to this realm.
//! * **Completion value** is `globalThis.__tokjs_result` (undefined
//!   unless the script assigns it); tok-js discards script
//!   completion values. [`TokJsRealm::eval_expr`] wraps an
//!   expression source and returns its value properly.
//! * **console.log writes to stdout** (tok-js `print`); redirecting
//!   it through a host callback is stage-2 host-ABI work.
//! * **No budgets yet**: no deadline/memory limit exports in
//!   tok-js, so a runaway script runs away. Stage 2/3.
//! * Not `Send`: the realm is entered only on its owning thread,
//!   like [`crate::TabRealm`].

use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::engine::{EvalKind, JsEngine, JsValue};
use crate::error::JsError;

// FFI to the Tok wrapper (tok/tokjs.tok.in, compiled by build.rs
// with tokc --lib). Slice parameters cross as (ptr, len) i64 pairs,
// matching Tok's export ABI exactly.
unsafe extern "C" {
    fn tokjs_init() -> i64;
    fn tokjs_eval(src: *const u8, len: i64) -> i64;
    fn tokjs_eval_expr(src: *const u8, len: i64) -> i64;
    fn tokjs_last_tag() -> i64;
    fn tokjs_last_num() -> f64;
    fn tokjs_last_obj() -> i64;
    fn tokjs_last_str(buf: *mut u8, cap: i64) -> i64;
    fn tokjs_last_error(buf: *mut u8, cap: i64) -> i64;
}

// tok-js value tags (js.tok T_* constants).
const T_UNDEF: i64 = 0;
const T_NULL: i64 = 1;
const T_BOOL: i64 = 2;
const T_NUM: i64 = 3;
const T_STR: i64 = 4;
const T_FN: i64 = 7;
const T_BUILTIN: i64 = 8;

static REALM_CLAIMED: AtomicBool = AtomicBool::new(false);

/// One tok-js realm (the process's only one; see module docs).
pub struct TokJsRealm {
    // !Send/!Sync: entered only on the owning thread.
    _thread: PhantomData<*mut c_void>,
}

impl TokJsRealm {
    /// Claim the process's tok-js realm and initialise the engine.
    /// Errors if another live realm already holds it.
    pub fn new() -> Result<Self, JsError> {
        if REALM_CLAIMED.swap(true, Ordering::SeqCst) {
            return Err(JsError::Internal(
                "tok-js: one realm per process (global engine state); \
                 a TokJsRealm is already live"
                    .into(),
            ));
        }
        // SAFETY: tokjs_init is idempotent; the claim above makes
        // this the only live realm entering the engine.
        let rc = unsafe { tokjs_init() };
        if rc != 0 {
            REALM_CLAIMED.store(false, Ordering::SeqCst);
            return Err(JsError::Internal(format!("tokjs_init returned {rc}")));
        }
        Ok(Self {
            _thread: PhantomData,
        })
    }

    /// Evaluate an expression source and return its value
    /// (stage-1 completion-value path; see module docs).
    pub fn eval_expr(&mut self, source: &str) -> Result<JsValue, JsError> {
        self.run(source, true)
    }

    fn run(&mut self, source: &str, expr: bool) -> Result<JsValue, JsError> {
        // SAFETY: source is a valid UTF-8 slice for the call; the
        // wrapper copies it into tok-js's byte pool. The realm
        // claim guarantees no concurrent entry.
        let status = unsafe {
            if expr {
                tokjs_eval_expr(source.as_ptr(), source.len() as i64)
            } else {
                tokjs_eval(source.as_ptr(), source.len() as i64)
            }
        };
        if status != 0 {
            let mut buf = vec![0u8; 4096];
            // SAFETY: buf is writable for cap bytes.
            let n = unsafe { tokjs_last_error(buf.as_mut_ptr(), buf.len() as i64) };
            let msg = String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned();
            return Err(JsError::Exception(if msg.is_empty() {
                "tok-js exception (no message captured)".into()
            } else {
                msg
            }));
        }
        Ok(self.last_value())
    }

    fn last_value(&self) -> JsValue {
        // SAFETY: accessors read wrapper globals set by the last
        // eval; no JS runs during these calls.
        unsafe {
            match tokjs_last_tag() {
                T_UNDEF => JsValue::Undefined,
                T_NULL => JsValue::Null,
                T_BOOL => JsValue::Bool(tokjs_last_obj() != 0),
                T_NUM => JsValue::Number(tokjs_last_num()),
                T_STR => {
                    let mut buf = vec![0u8; 65536];
                    let n = tokjs_last_str(buf.as_mut_ptr(), buf.len() as i64);
                    JsValue::String(String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned())
                }
                T_FN | T_BUILTIN => JsValue::Function,
                _ => JsValue::Object,
            }
        }
    }

    fn unsupported(what: &str) -> JsError {
        JsError::Internal(format!(
            "tok-js stage 1: {what} unsupported — deopt to QuickJS"
        ))
    }
}

impl Drop for TokJsRealm {
    fn drop(&mut self) {
        // Engine state persists (no reset in tok-js yet); releasing
        // the claim lets a later realm reuse the same global.
        REALM_CLAIMED.store(false, Ordering::SeqCst);
    }
}

impl JsEngine for TokJsRealm {
    fn eval(&mut self, kind: EvalKind, source: &str, _filename: &str) -> Result<JsValue, JsError> {
        match kind {
            EvalKind::Classic => self.run(source, false),
            EvalKind::ClassicAwait => Err(Self::unsupported("top-level await")),
            EvalKind::Module => Err(Self::unsupported("modules")),
        }
    }

    fn eval_module(&mut self, _url: &str, _source: &str) -> Result<JsValue, JsError> {
        Err(Self::unsupported("modules"))
    }

    fn compile_module(&mut self, _url: &str, _source: &str) -> Result<Vec<u8>, JsError> {
        Err(Self::unsupported("bytecode"))
    }

    fn compile_script(&mut self, _url: &str, _source: &str) -> Result<Vec<u8>, JsError> {
        Err(Self::unsupported("bytecode"))
    }

    fn eval_script_bytecode(&mut self, _url: &str, _bytecode: &[u8]) -> Result<JsValue, JsError> {
        Err(Self::unsupported("bytecode"))
    }

    fn eval_module_bytecode(&mut self, _url: &str, _bytecode: &[u8]) -> Result<JsValue, JsError> {
        Err(Self::unsupported("bytecode"))
    }

    fn drain_jobs(&mut self) -> Result<usize, JsError> {
        Ok(0) // no promise job queue in tok-js yet
    }

    fn memory_usage_bytes(&self) -> u64 {
        0 // no arena high-water export yet (stage 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // One realm per process: serialise every test through one lock
    // and one realm (globals persist across tests by design).
    static LOCK: Mutex<()> = Mutex::new(());

    fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        (guard, TokJsRealm::new().expect("claim tok-js realm"))
    }

    #[test]
    fn eval_arithmetic_string_bool() {
        let (_g, mut r) = realm();
        assert_eq!(r.eval_expr("1 + 2 * 3").unwrap(), JsValue::Number(7.0));
        assert_eq!(
            r.eval_expr("'hel' + 'lo'").unwrap(),
            JsValue::String("hello".into())
        );
        assert_eq!(r.eval_expr("3 > 2").unwrap(), JsValue::Bool(true));
        assert_eq!(r.eval_expr("null").unwrap(), JsValue::Null);
        assert_eq!(r.eval_expr("undefined").unwrap(), JsValue::Undefined);
    }

    #[test]
    fn globals_persist_and_closures_classes_objects() {
        let (_g, mut r) = realm();
        r.eval(
            EvalKind::Classic,
            "var counter = 41; function bump() { return ++counter; }",
            "test.js",
        )
        .unwrap();
        assert_eq!(r.eval_expr("bump()").unwrap(), JsValue::Number(42.0));
        assert_eq!(r.eval_expr("counter").unwrap(), JsValue::Number(42.0));
        // closure
        r.eval(
            EvalKind::Classic,
            "function adder(n) { return function(x) { return x + n; }; } var add5 = adder(5);",
            "test.js",
        )
        .unwrap();
        assert_eq!(r.eval_expr("add5(37)").unwrap(), JsValue::Number(42.0));
        // class + object via __tokjs_result completion
        let v = r
            .eval(
                EvalKind::Classic,
                "class P { constructor(x) { this.x = x; } get() { return this.x * 2; } } \
                 globalThis.__tokjs_result = new P(21).get();",
                "test.js",
            )
            .unwrap();
        assert_eq!(v, JsValue::Number(42.0));
        assert_eq!(
            r.eval_expr("({a: 1, b: [1,2,3]}).b.length").unwrap(),
            JsValue::Number(3.0)
        );
    }

    #[test]
    fn exception_returns_error_and_realm_survives() {
        let (_g, mut r) = realm();
        let err = r
            .eval(EvalKind::Classic, "throw new Error('boom')", "test.js")
            .unwrap_err();
        assert!(
            matches!(&err, JsError::Exception(m) if m.contains("boom")),
            "got {err:?}"
        );
        assert_eq!(r.eval_expr("6 * 7").unwrap(), JsValue::Number(42.0));
    }

    #[test]
    fn jit_hot_loop_correct_result() {
        // Hot numeric function: tok-js JIT-compiles it, emitting
        // code into tok_host memory, sealing W^X, calling through
        // tok_jit_call2 — all inside this process.
        let (_g, mut r) = realm();
        r.eval(
            EvalKind::Classic,
            "function tokSum(n) { var s = 0; for (var i = 0; i < n; i++) s += i; return s; }",
            "test.js",
        )
        .unwrap();
        assert_eq!(
            r.eval_expr("tokSum(10000000)").unwrap(),
            JsValue::Number(49_999_995_000_000.0)
        );
        // second call: already-JIT'd path
        assert_eq!(r.eval_expr("tokSum(100)").unwrap(), JsValue::Number(4950.0));
    }

    #[test]
    fn unsupported_kinds_deopt() {
        let (_g, mut r) = realm();
        assert!(r.eval(EvalKind::Module, "1", "m.js").is_err());
        assert!(r.eval(EvalKind::ClassicAwait, "1", "a.js").is_err());
        assert!(r.compile_script("s.js", "1").is_err());
        assert_eq!(r.drain_jobs().unwrap(), 0);
    }

    #[test]
    fn second_live_realm_refused() {
        let (_g, _r) = realm();
        assert!(TokJsRealm::new().is_err());
    }
}
