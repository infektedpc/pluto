//! Prelude install cost (DOM programme FINAL): realm
//! creation to first eval, eager parts vs lazy part triggers.
//!
//! One fresh process per measurement (tok-js init is
//! process-global and idempotent, so a second realm in the
//! same process would measure nothing):
//!
//! ```sh
//! cargo build --release -p pluto-js --features tok-js \
//!   --example tok_install_cost
//! for i in 1 2 3 4 5 6 7; do \
//!   target/release/examples/tok_install_cost; done
//! ```
//!
//! QuickJS comparison is `TabJs::new` (bindings install
//! eagerly there; there is no lazy split) + first eval.

use std::time::Instant;

use pluto_js::{JsEngine, RealmConfig, TabJs, TokJsRealm};

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

fn main() {
    // tok-js: engine init + eager prelude parts 1-7.
    let t = Instant::now();
    let mut tok = TokJsRealm::new().expect("tok-js realm");
    let tok_new = ms(t);
    let t = Instant::now();
    let v = tok.eval_expr("1 + 1").expect("first eval");
    let tok_first_eval = ms(t);
    assert_eq!(v.as_number(), Some(2.0));
    let tok_mem_eager = tok.memory_usage_bytes();

    // Lazy parts 9-12, triggered by first naming script
    // (ensure_lazy_parts keyword scan). Each eval also pays
    // the scan + a trivial typeof, so these are upper bounds
    // on install alone by well under a millisecond.
    let mut lazy = Vec::new();
    for (part, probe) in [
        (9, "typeof indexedDB"),
        (10, "typeof Intl"),
        (11, "typeof Worker"),
        (12, "typeof WebGLRenderingContext"),
    ] {
        let t = Instant::now();
        let v = tok.eval_expr(probe).expect("lazy probe eval");
        lazy.push((part, ms(t), format!("{v:?}")));
    }
    // Steady-state eval after everything is installed.
    let t = Instant::now();
    for _ in 0..100 {
        let _ = tok.eval_expr("1 + 1").expect("steady eval");
    }
    let tok_steady = ms(t) / 100.0;
    let tok_mem_all = tok.memory_usage_bytes();
    // Navigation reset: snapshot restore (startup snapshot
    // stage) vs the old prelude reinstall. 20 resets, mean.
    let t = Instant::now();
    for _ in 0..20 {
        tok.reset().expect("tok reset");
    }
    let tok_reset = ms(t) / 20.0;
    let (snap_bytes, snap_saves, snap_restores, snap_fallbacks) =
        pluto_js::tok_host::snapshot_stats();
    drop(tok);

    // QuickJS: TabJs creation installs the full binding
    // surface eagerly.
    let t = Instant::now();
    let mut quick = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    let quick_new = ms(t);
    let t = Instant::now();
    let v = quick.eval_value("1 + 1").expect("quick first eval");
    let quick_first_eval = ms(t);
    assert_eq!(v.as_number(), Some(2.0));
    let t = Instant::now();
    for _ in 0..100 {
        let _ = quick.eval_value("1 + 1").expect("quick steady eval");
    }
    let quick_steady = ms(t) / 100.0;

    print!(
        "tok_new={tok_new:.2} tok_first_eval={tok_first_eval:.3} \
         tok_steady_eval={tok_steady:.4} tok_mem_eager={tok_mem_eager} \
         tok_mem_all_lazy={tok_mem_all}"
    );
    for (part, cost, seen) in &lazy {
        print!(" lazy{part}={cost:.2}({seen})");
    }
    println!(
        " tok_reset={tok_reset:.2} snap_bytes={snap_bytes} \
         snap_saves={snap_saves} snap_restores={snap_restores} \
         snap_fallbacks={snap_fallbacks} \
         quick_new={quick_new:.2} quick_first_eval={quick_first_eval:.3} \
         quick_steady_eval={quick_steady:.4}"
    );
}
