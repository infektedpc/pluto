//! The run loop: drive one headless tab through a subset of test
//! files, one navigation each, and collect wptreport results.
//!
//! Flow per file: navigate to the server URL, wait for the commit,
//! then poll `window.__pluto_wpt_done` until the collector's
//! completion callback fires (or the per-test timeout expires), then
//! read `window.__pluto_wpt_results` and parse it. The tab is
//! reused across files — a navigation resets the realm — and
//! respawned when it stops responding, so one poisoned file cannot
//! kill the rest of the run.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use pluto_embed::{EmbedConfig, JsEngineKind};
use pluto_engine::headless::{EvalOutcome, HeadlessTab};

use crate::collector::{parse_collected, DONE_EXPR, RESULTS_EXPR};
use crate::report::{TestResult, WptReport};
use crate::server::WptServer;

/// How one file ended.
#[derive(Debug, Clone, PartialEq)]
pub enum FileOutcome {
    /// The collector fired; the result carries the harness status.
    Completed(TestResult),
    /// The page never committed (or the load failed).
    NoCommit,
    /// The collector never fired within the per-test timeout.
    Timeout(TestResult),
    /// The worker died or stopped answering; the tab was respawned.
    Crashed,
}

/// Run configuration.
#[derive(Debug, Clone)]
pub struct RunConfig {
    pub wpt_root: PathBuf,
    pub tests: Vec<String>,
    pub per_test_timeout: Duration,
    pub poll_interval: Duration,
    pub port: u16,
    /// JS engine for the tab (tok-js default since the
    /// 2026-12-16 flip; QuickJS deopt/fallback).
    /// The tab is reused across files; navigation resets the
    /// realm on both engines (tok-js: snapshot restore), so
    /// a tok run is a clean A/B against QuickJS.
    pub js_engine: JsEngineKind,
    pub run_info: std::collections::BTreeMap<String, serde_json::Value>,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            wpt_root: PathBuf::from("wpt"),
            tests: Vec::new(),
            per_test_timeout: Duration::from_secs(20),
            poll_interval: Duration::from_millis(250),
            port: 0,
            js_engine: JsEngineKind::TokJs,
            run_info: std::collections::BTreeMap::new(),
        }
    }
}

/// Drive one file through an already-spawned tab.
pub async fn run_one(
    tab: &mut HeadlessTab,
    server: &WptServer,
    test_path: &str,
    per_test_timeout: Duration,
    poll_interval: Duration,
) -> FileOutcome {
    let started = Instant::now();
    // One budget for the whole file: the commit phase gets what is
    // left of it, and the poll loop gets the rest. (Record 126:
    // `wait_commit` used to take the full per-test timeout, so a
    // slow commit left the poll loop almost no time — a file whose
    // commit took 13 s timed out after only 17 s of polling.)
    let deadline = started + per_test_timeout;
    let url = server.url_for(test_path);
    let test = format!("/{test_path}");
    tab.navigate(&url).await;
    let commit_budget = deadline.saturating_duration_since(Instant::now());
    if !tab.wait_commit(&url, commit_budget).await {
        // The worker may have died rather than the load failing;
        // probe it — a dead worker answers nothing.
        return match tab.eval("1", Duration::from_secs(2)).await {
            None => FileOutcome::Crashed,
            Some(_) => FileOutcome::NoCommit,
        };
    }
    loop {
        if Instant::now() >= deadline {
            return FileOutcome::Timeout(TestResult {
                test,
                subsuite: String::new(),
                status: "TIMEOUT".to_string(),
                message: Some(format!(
                    "collector did not fire within {}s",
                    per_test_timeout.as_secs()
                )),
                subtests: vec![],
                duration: started.elapsed().as_millis() as u64,
            });
        }
        // The poll eval gets a generous deadline: the worker can be
        // briefly busy (a slow layout pass under SwiftShader took
        // over 2 s once), and a short deadline misreports that as a
        // crash. The outer per-test timeout still bounds the run.
        // `NoAnswer` (busy but alive) is NOT a crash — keep polling
        // until the per-test deadline; only a dead worker ends the
        // file as CRASH.
        match tab.eval_outcome(DONE_EXPR, Duration::from_secs(10)).await {
            EvalOutcome::Answered(done) if done.trim() == "true" => {
                break;
            }
            EvalOutcome::Answered(_) => {}
            EvalOutcome::NoAnswer => {}
            EvalOutcome::Dead => return FileOutcome::Crashed,
        }
        tokio::time::sleep(poll_interval).await;
    }
    let duration = started.elapsed().as_millis() as u64;
    // A DONE poll can time out (10 s) while the tab is busy, but
    // the timed-out eval is still answered later — and that stale
    // "true" / "false" can be consumed as the RESULTS answer
    // (record 129: `Event-subclasses-constructors` read boolean
    // `true` and lost all 49 subtests). A valid collector payload
    // is a JSON object, never a bare boolean, so retry the eval
    // while the answer is one; the stale answers are finite
    // (bounded by the polls already sent), so a fresh read lands
    // within a few attempts.
    let mut attempts = 0;
    let result_json = loop {
        attempts += 1;
        match tab.eval(RESULTS_EXPR, Duration::from_secs(5)).await {
            Some(json) => {
                let trimmed = json.trim();
                if (trimmed == "true" || trimmed == "false") && attempts < 10 {
                    continue;
                }
                break Some(trimmed.to_string());
            }
            None => break None,
        }
    };
    match result_json {
        Some(json) => match parse_collected(&json) {
            Ok(collected) => FileOutcome::Completed(TestResult {
                test,
                subsuite: String::new(),
                status: collected.status,
                message: collected.message,
                subtests: collected
                    .subtests
                    .into_iter()
                    .map(|s| crate::report::SubtestResult {
                        name: s.name,
                        status: s.status,
                        message: s.message,
                    })
                    .collect(),
                duration,
            }),
            Err(e) => FileOutcome::Completed(TestResult {
                test,
                subsuite: String::new(),
                status: "ERROR".to_string(),
                message: Some(e),
                subtests: vec![],
                duration,
            }),
        },
        None => FileOutcome::Crashed,
    }
}

fn spawn_tab(js_engine: JsEngineKind) -> HeadlessTab {
    // Always pass the kind explicitly: EmbedConfig::default()
    // is tok-js since the flip, so a bare spawn() would run
    // tok-js even for --engine quickjs (caught by WPT A/B).
    HeadlessTab::spawn_with_config(EmbedConfig {
        js_engine,
        ..EmbedConfig::default()
    })
}

/// Run the whole subset and build the report. `on_progress` is
/// called after each file with (index, total, test path, outcome).
/// A crashed tab is respawned and the file is recorded as CRASH;
/// a tab that never commits is respawned too — a worker that
/// answers evals but cannot commit (its layout thread died, as
/// the record-126 first run showed: one layout panic poisoned
/// the next 121 files) is useless for the rest of the run.
pub async fn run_subset<F>(config: RunConfig, mut on_progress: F) -> WptReport
where
    F: FnMut(usize, usize, &str, &FileOutcome),
{
    let time_start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let server = WptServer::serve(config.wpt_root.clone(), config.port)
        .await
        .expect("test server binds");
    let mut tab = spawn_tab(config.js_engine);
    let total = config.tests.len();
    let mut results = Vec::with_capacity(total);
    for (i, test_path) in config.tests.iter().enumerate() {
        let outcome = run_one(
            &mut tab,
            &server,
            test_path,
            config.per_test_timeout,
            config.poll_interval,
        )
        .await;
        on_progress(i + 1, total, test_path, &outcome);
        match &outcome {
            FileOutcome::Completed(r) | FileOutcome::Timeout(r) => results.push(r.clone()),
            FileOutcome::NoCommit => {
                results.push(TestResult {
                    test: format!("/{test_path}"),
                    subsuite: String::new(),
                    status: "ERROR".to_string(),
                    message: Some("page never committed".to_string()),
                    subtests: vec![],
                    duration: 0,
                });
                // The worker answers evals but cannot commit: it is
                // poisoned for the rest of the run (see the doc
                // comment on `run_subset`). Respawn before the next
                // file instead of letting every later file fail the
                // same way.
                tab.shutdown().await;
                tab = spawn_tab(config.js_engine);
            }
            FileOutcome::Crashed => {
                results.push(TestResult {
                    test: format!("/{test_path}"),
                    subsuite: String::new(),
                    status: "CRASH".to_string(),
                    message: Some("renderer worker died or stopped answering".to_string()),
                    subtests: vec![],
                    duration: 0,
                });
                tab.shutdown().await;
                tab = spawn_tab(config.js_engine);
            }
        }
    }
    tab.shutdown().await;
    server.shutdown();
    let time_end = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(time_start);
    WptReport {
        run_info: config.run_info,
        time_start,
        time_end,
        results,
        subsuites: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::WptServer;
    use std::time::Duration;

    /// A minimal fake testharness: defines `add_completion_callback`
    /// and runs two synchronous tests, then fires completion. This
    /// proves the drive path (serve → inject → navigate → poll →
    /// collect) without the real WPT checkout.
    const FAKE_HARNESS: &str = r#"window.__fake_tests = [];
function add_completion_callback(cb) { window.__fake_cb = cb; }
function test(fn, name) {
  var t = { name: name, status: 0, message: null, stack: null };
  try { fn(); } catch (e) { t.status = 1; t.message = String(e); }
  window.__fake_tests.push(t);
}
window.addEventListener("load", function () {
  setTimeout(function () {
    window.__fake_cb(window.__fake_tests, { status: 0, message: null });
  }, 0);
});"#;

    const FAKE_TEST: &str = r#"<!doctype html><title>fake</title>
<script src="/resources/testharness.js"></script>
<script>
test(function() { if (1 + 1 !== 2) throw new Error("math broke"); }, "math works");
test(function() { throw new Error("boom"); }, "always fails");
</script>"#;

    #[tokio::test]
    async fn record126_driver_collects_fake_testharness_run() {
        let root = std::env::temp_dir().join("pluto-wpt-driver-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("resources")).unwrap();
        std::fs::write(root.join("resources/testharness.js"), FAKE_HARNESS).unwrap();
        std::fs::write(root.join("fake.html"), FAKE_TEST).unwrap();
        let server = WptServer::serve(root.clone(), 0).await.expect("binds");
        let mut tab = HeadlessTab::spawn();
        let outcome = run_one(
            &mut tab,
            &server,
            "fake.html",
            Duration::from_secs(20),
            Duration::from_millis(100),
        )
        .await;
        tab.shutdown().await;
        server.shutdown();
        let _ = std::fs::remove_dir_all(&root);
        match outcome {
            FileOutcome::Completed(r) => {
                assert_eq!(r.status, "OK");
                assert_eq!(r.subtests.len(), 2);
                assert_eq!(r.subtests[0].status, "PASS");
                assert_eq!(r.subtests[0].name, "math works");
                assert_eq!(r.subtests[1].status, "FAIL");
                assert_eq!(r.subtests[1].name, "always fails");
            }
            other => panic!("expected a completed run, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn record126_driver_times_out_when_no_completion() {
        let root = std::env::temp_dir().join("pluto-wpt-driver-timeout-test");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("resources")).unwrap();
        // A harness that never fires completion: the file must time
        // out, not hang the run.
        std::fs::write(
            root.join("resources/testharness.js"),
            "function add_completion_callback(cb) {}",
        )
        .unwrap();
        std::fs::write(
            root.join("slow.html"),
            "<script src=\"/resources/testharness.js\"></script><p>x</p>",
        )
        .unwrap();
        let server = WptServer::serve(root.clone(), 0).await.expect("binds");
        let mut tab = HeadlessTab::spawn();
        let outcome = run_one(
            &mut tab,
            &server,
            "slow.html",
            Duration::from_secs(3),
            Duration::from_millis(100),
        )
        .await;
        tab.shutdown().await;
        server.shutdown();
        let _ = std::fs::remove_dir_all(&root);
        match outcome {
            FileOutcome::Timeout(r) => assert_eq!(r.status, "TIMEOUT"),
            other => panic!("expected a timeout, got {other:?}"),
        }
    }
}
