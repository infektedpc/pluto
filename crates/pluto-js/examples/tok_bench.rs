//! Stage-1 bench: tok-js vs QuickJS in Pluto's own harness.
//!
//! `cargo run --release -p pluto-js --features tok-js --example tok_bench`
//!
//! loop-sum / fib-iter / poly at n=10M, best of 5 after a warmup
//! call, results verified equal across engines before timing is
//! reported. Targets from the deleted Rust JIT prototype
//! (2026-12-15): QuickJS 380 / 625 / 866 ms on these shapes.

use std::time::Instant;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabRealm, TokJsRealm};

const BENCHES: &[(&str, &str)] = &[
    (
        "loop-sum",
        "function benchF(n){var s=0;for(var i=0;i<n;i++)s+=i;return s;}",
    ),
    (
        "fib-iter",
        "function benchF(n){var a=0,b=1;for(var i=0;i<n;i++){var t=a+b;a=b;b=t;}return a;}",
    ),
    (
        "poly",
        "function benchF(n){var s=0;for(var i=0;i<n;i++)s+=i*i-i/3;return s;}",
    ),
];

fn num(v: &JsValue) -> f64 {
    v.as_number().expect("bench result is a number")
}

fn main() {
    let mut tok = TokJsRealm::new().expect("tok-js realm");
    let mut quick = TabRealm::new(&RealmConfig::default()).expect("quickjs realm");
    println!(
        "{:<10} {:>12} {:>12} {:>8}  result",
        "bench", "tok-js ms", "quickjs ms", "ratio"
    );
    for (name, decl) in BENCHES {
        tok.eval(EvalKind::Classic, decl, "bench.js").unwrap();
        quick.eval(EvalKind::Classic, decl, "bench.js").unwrap();
        // warmup (JIT tier-up on tok-js side) + result check
        let tok_r = num(&tok.eval_expr("benchF(10000000)").unwrap());
        let quick_r = num(&quick
            .eval(EvalKind::Classic, "benchF(10000000)", "bench.js")
            .unwrap());
        assert!(
            tok_r == quick_r || (tok_r.is_infinite() && quick_r.is_infinite()),
            "{name}: results differ tok-js={tok_r} quickjs={quick_r}"
        );
        let mut tok_best = f64::INFINITY;
        let mut quick_best = f64::INFINITY;
        for _ in 0..5 {
            let t = Instant::now();
            let r = num(&tok.eval_expr("benchF(10000000)").unwrap());
            tok_best = tok_best.min(t.elapsed().as_secs_f64() * 1e3);
            assert!(r == tok_r || (r.is_infinite() && tok_r.is_infinite()));
            let t = Instant::now();
            let r = num(&quick
                .eval(EvalKind::Classic, "benchF(10000000)", "bench.js")
                .unwrap());
            quick_best = quick_best.min(t.elapsed().as_secs_f64() * 1e3);
            assert!(r == quick_r || (r.is_infinite() && quick_r.is_infinite()));
        }
        println!(
            "{:<10} {:>12.2} {:>12.2} {:>7.2}x  {}",
            name,
            tok_best,
            quick_best,
            quick_best / tok_best,
            tok_r
        );
    }
}
