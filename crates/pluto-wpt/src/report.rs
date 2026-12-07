//! wptreport JSON: the machine-readable format `./wpt run
//! --log-wptreport` produces
//! (`tools/wptrunner/wptrunner/formatters/wptreport.py` in the WPT
//! checkout) and wpt.fyi consumes.
//!
//! Top level: `run_info`, `time_start` / `time_end` (epoch ms),
//! `results`, `subsuites`. Each result carries the test path (with a
//! leading `/`), its harness status, its subtests, and its duration
//! in ms. Status words are WPT's: file level `OK` / `ERROR` /
//! `TIMEOUT` / `CRASH`, subtest level `PASS` / `FAIL` / `TIMEOUT` /
//! `NOTRUN` / `PRECONDITION_FAILED`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One whole run, in wptreport shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WptReport {
    pub run_info: BTreeMap<String, serde_json::Value>,
    pub time_start: u64,
    pub time_end: u64,
    pub results: Vec<TestResult>,
    #[serde(default)]
    pub subsuites: BTreeMap<String, serde_json::Value>,
}

/// One test file's result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestResult {
    pub test: String,
    #[serde(default)]
    pub subsuite: String,
    /// `OK` / `ERROR` / `TIMEOUT` / `CRASH`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub subtests: Vec<SubtestResult>,
    /// Milliseconds from navigation to completion (or timeout).
    #[serde(default)]
    pub duration: u64,
}

/// One `test()` / `promise_test()` inside a test file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtestResult {
    pub name: String,
    /// `PASS` / `FAIL` / `TIMEOUT` / `NOTRUN` / `PRECONDITION_FAILED`.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Counts over a report. "Files OK" means the harness finished the
/// file without an error; subtest pass rate is the finer number.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub files: usize,
    pub files_ok: usize,
    pub files_error: usize,
    pub files_timeout: usize,
    pub files_crash: usize,
    pub subtests: usize,
    pub subtests_pass: usize,
    pub subtests_fail: usize,
    pub subtests_timeout: usize,
    pub subtests_notrun: usize,
}

impl WptReport {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("wptreport serializes")
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    pub fn summarize(&self) -> Summary {
        let mut s = Summary {
            files: self.results.len(),
            files_ok: 0,
            files_error: 0,
            files_timeout: 0,
            files_crash: 0,
            subtests: 0,
            subtests_pass: 0,
            subtests_fail: 0,
            subtests_timeout: 0,
            subtests_notrun: 0,
        };
        for r in &self.results {
            match r.status.as_str() {
                "OK" => s.files_ok += 1,
                "ERROR" => s.files_error += 1,
                "TIMEOUT" => s.files_timeout += 1,
                "CRASH" => s.files_crash += 1,
                _ => s.files_error += 1,
            }
            for sub in &r.subtests {
                s.subtests += 1;
                match sub.status.as_str() {
                    "PASS" => s.subtests_pass += 1,
                    "FAIL" => s.subtests_fail += 1,
                    "TIMEOUT" => s.subtests_timeout += 1,
                    "NOTRUN" | "PRECONDITION_FAILED" => s.subtests_notrun += 1,
                    _ => s.subtests_fail += 1,
                }
            }
        }
        s
    }

    /// Pass rate over subtests, as a fraction (0.0–1.0). `None` when
    /// the run collected no subtests at all.
    pub fn subtest_pass_rate(&self) -> Option<f64> {
        let s = self.summarize();
        if s.subtests == 0 {
            None
        } else {
            Some(s.subtests_pass as f64 / s.subtests as f64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> WptReport {
        WptReport {
            run_info: BTreeMap::from([(
                "product".to_string(),
                serde_json::Value::String("pluto".to_string()),
            )]),
            time_start: 1000,
            time_end: 2000,
            results: vec![
                TestResult {
                    test: "/dom/historical.html".to_string(),
                    subsuite: String::new(),
                    status: "OK".to_string(),
                    message: None,
                    subtests: vec![
                        SubtestResult {
                            name: "a".to_string(),
                            status: "PASS".to_string(),
                            message: None,
                        },
                        SubtestResult {
                            name: "b".to_string(),
                            status: "FAIL".to_string(),
                            message: Some("expected true".to_string()),
                        },
                    ],
                    duration: 42,
                },
                TestResult {
                    test: "/dom/timeout.html".to_string(),
                    subsuite: String::new(),
                    status: "TIMEOUT".to_string(),
                    message: Some("no completion".to_string()),
                    subtests: vec![],
                    duration: 20000,
                },
            ],
            subsuites: BTreeMap::new(),
        }
    }

    #[test]
    fn record126_wptreport_round_trip() {
        let report = sample();
        let json = report.to_json();
        let back = WptReport::from_json(&json).expect("parses");
        assert_eq!(report, back);
        // The shape matches the wptrunner formatter's keys.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(value.get("run_info").is_some());
        assert!(value.get("time_start").is_some());
        assert!(value.get("results").is_some());
        assert_eq!(value["results"][0]["test"], "/dom/historical.html");
        assert_eq!(value["results"][0]["subtests"][1]["status"], "FAIL");
    }

    #[test]
    fn record126_wptreport_summary_counts() {
        let s = sample().summarize();
        assert_eq!(s.files, 2);
        assert_eq!(s.files_ok, 1);
        assert_eq!(s.files_timeout, 1);
        assert_eq!(s.subtests, 2);
        assert_eq!(s.subtests_pass, 1);
        assert_eq!(s.subtests_fail, 1);
        assert!((sample().subtest_pass_rate().unwrap() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn record126_wptreport_empty_has_no_pass_rate() {
        let empty = WptReport {
            run_info: BTreeMap::new(),
            time_start: 0,
            time_end: 0,
            results: vec![],
            subsuites: BTreeMap::new(),
        };
        assert_eq!(empty.subtest_pass_rate(), None);
        assert_eq!(empty.summarize().files, 0);
    }
}
