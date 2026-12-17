//! Test host for tok-js worker/SW child processes: the
//! integration test points `PLUTO_TOK_WORKER_EXE` here so
//! `--tok-worker` / `--tok-worker-helper` re-exec this
//! binary instead of the test harness.
//!
//! `cargo build -p pluto-js --features tok-js --example tok_worker_host`

fn main() {
    if let Some(code) = pluto_js::tok_worker::run_child_if_requested() {
        std::process::exit(code);
    }
    eprintln!("tok_worker_host: expected --tok-worker or --tok-worker-helper");
    std::process::exit(2);
}
