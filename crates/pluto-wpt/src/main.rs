//! `pluto-wpt` — Pluto's WPT runner binary (record 126, M10 Rec 13).
//!
//! ```text
//! pluto-wpt run --wpt-root ~/workspace/wpt --out report.json
//! ```
//!
//! Serves the WPT checkout over plain HTTP on localhost, drives
//! Pluto's headless renderer through each test file in the subset,
//! and writes wptreport JSON. See `WPT-RUNNER.md` for the full
//! story, including what this runner does not cover.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use pluto_wpt::driver::{run_subset, FileOutcome, RunConfig};
use pluto_wpt::manifest::load_subset_file;

#[derive(Parser)]
#[command(
    name = "pluto-wpt",
    about = "Pluto's Web Platform Tests runner (record 126, M10 Rec 13)"
)]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a subset of WPT testharness files against Pluto and write
    /// a wptreport JSON file.
    Run {
        /// WPT checkout root (default ~/workspace/wpt).
        #[arg(long)]
        wpt_root: Option<PathBuf>,
        /// Subset file, one test path per line (default
        /// ~/workspace/pluto-archives/wpt/subset-record126.txt).
        #[arg(long)]
        subset_file: Option<PathBuf>,
        /// Write the wptreport JSON here (default
        /// ~/workspace/pluto-archives/wpt/report-<date>.json).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Port for the test server (0 = a free port).
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Per-test timeout in seconds.
        #[arg(long, default_value_t = 20)]
        per_test_timeout: u64,
        /// Run at most N files from the subset.
        #[arg(long)]
        limit: Option<usize>,
        /// Only list the subset, don't run it.
        #[arg(long)]
        list_only: bool,
        /// JS engine: quickjs (default) or tok-js (needs the
        /// tok-js cargo feature; logged QuickJS fallback).
        #[arg(long, default_value = "quickjs")]
        engine: String,
    },
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("~"))
}

fn default_wpt_root() -> PathBuf {
    home_dir().join("workspace").join("wpt")
}

fn default_subset_file() -> PathBuf {
    home_dir()
        .join("workspace")
        .join("pluto-archives")
        .join("wpt")
        .join("subset-record126.txt")
}

fn default_out() -> PathBuf {
    let date = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86400)
        .unwrap_or(0);
    home_dir()
        .join("workspace")
        .join("pluto-archives")
        .join("wpt")
        .join(format!("report-{date}.json"))
}

/// Best-effort WPT checkout revision (`git rev-parse --short HEAD`
/// in the checkout), "unknown" when git cannot tell us.
fn wpt_revision(root: &PathBuf) -> String {
    std::process::Command::new("git")
        .args(["-C"])
        .arg(root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Best-effort OS pretty name from /etc/os-release.
fn os_version() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.strip_prefix("PRETTY_NAME=")
                    .map(|v| v.trim_matches('"').to_string())
            })
        })
        .unwrap_or_else(|| "unknown".to_string())
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let Cmd::Run {
        wpt_root,
        subset_file,
        out,
        port,
        per_test_timeout,
        limit,
        list_only,
        engine,
    } = args.cmd;
    let js_engine = pluto_embed::JsEngineKind::from_env_value(Some(engine.as_str()));

    let wpt_root = wpt_root.unwrap_or_else(default_wpt_root);
    if !wpt_root.join("resources").join("testharness.js").is_file() {
        eprintln!("error: no WPT checkout at {}", wpt_root.display());
        eprintln!("clone it first:");
        eprintln!("  git clone --depth 1 --filter=blob:none --sparse https://github.com/web-platform-tests/wpt.git {}", wpt_root.display());
        eprintln!("  cd {} && git sparse-checkout set resources tools dom html css content-security-policy", wpt_root.display());
        std::process::exit(2);
    }
    let subset_file = subset_file.unwrap_or_else(default_subset_file);
    let mut tests = match load_subset_file(&subset_file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };
    if let Some(limit) = limit {
        tests.truncate(limit);
    }
    if list_only {
        for t in &tests {
            println!("{t}");
        }
        println!("{} tests", tests.len());
        return;
    }
    if tests.is_empty() {
        eprintln!("error: subset file {} is empty", subset_file.display());
        std::process::exit(2);
    }

    let mut run_info = BTreeMap::new();
    run_info.insert(
        "product".to_string(),
        serde_json::Value::String("pluto".to_string()),
    );
    run_info.insert(
        "browser_version".to_string(),
        serde_json::Value::String(env!("CARGO_PKG_VERSION").to_string()),
    );
    run_info.insert(
        "os".to_string(),
        serde_json::Value::String(std::env::consts::OS.to_string()),
    );
    run_info.insert(
        "os_version".to_string(),
        serde_json::Value::String(os_version()),
    );
    run_info.insert(
        "bits".to_string(),
        serde_json::Value::Number(64.into()),
    );
    run_info.insert(
        "record".to_string(),
        serde_json::Value::String("126".to_string()),
    );
    run_info.insert(
        "subset".to_string(),
        serde_json::Value::String(format!(
            "{} ({} files)",
            subset_file.display(),
            tests.len()
        )),
    );
    run_info.insert(
        "js_engine".to_string(),
        serde_json::Value::String(js_engine.name().to_string()),
    );
    run_info.insert(
        "wpt_revision".to_string(),
        serde_json::Value::String(wpt_revision(&wpt_root)),
    );

    eprintln!(
        "pluto-wpt: {} tests from {} (per-test timeout {}s)",
        tests.len(),
        subset_file.display(),
        per_test_timeout
    );
    let config = RunConfig {
        wpt_root: wpt_root.clone(),
        tests: tests.clone(),
        per_test_timeout: Duration::from_secs(per_test_timeout),
        poll_interval: Duration::from_millis(250),
        port,
        js_engine,
        run_info,
    };
    let report = run_subset(config, |i, total, path, outcome| {
        let status = match outcome {
            FileOutcome::Completed(r) => r.status.clone(),
            FileOutcome::Timeout(_) => "TIMEOUT".to_string(),
            FileOutcome::NoCommit => "NOCOMMIT".to_string(),
            FileOutcome::Crashed => "CRASH".to_string(),
        };
        eprintln!("[{i}/{total}] {status:8} {path}");
    })
    .await;

    let summary = report.summarize();
    let rate = report.subtest_pass_rate().unwrap_or(0.0);
    eprintln!(
        "done: {} files ({} OK, {} ERROR, {} TIMEOUT, {} CRASH); {} subtests, {} pass ({:.1}%)",
        summary.files,
        summary.files_ok,
        summary.files_error,
        summary.files_timeout,
        summary.files_crash,
        summary.subtests,
        summary.subtests_pass,
        rate * 100.0
    );
    // Top failing areas, by top-level directory.
    let mut by_dir: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for r in &report.results {
        let dir = r.test.split('/').nth(1).unwrap_or("").to_string();
        let e = by_dir.entry(dir).or_default();
        e.0 += 1;
        if r.status != "OK" {
            e.1 += 1;
        }
    }
    for (dir, (total, bad)) in &by_dir {
        eprintln!("  {dir}: {bad}/{total} files not OK");
    }

    let out = out.unwrap_or_else(default_out);
    if let Some(parent) = out.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&out, report.to_json()) {
        Ok(()) => eprintln!("wrote {}", out.display()),
        Err(e) => {
            eprintln!("error: cannot write {}: {e}", out.display());
            std::process::exit(1);
        }
    }
}
