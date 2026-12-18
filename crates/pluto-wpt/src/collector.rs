//! The result collector injected into each test page.
//!
//! testharness.js names the integration point in the header comment
//! of testharnessreport.js: test systems attach with
//! `add_completion_callback(callback(tests, harness_status))`, where
//! `tests` is the array of Test objects and `harness_status` the
//! file-level status. The runner injects this script immediately
//! after the `<script src=".../testharness.js">` tag, so it runs
//! after testharness.js defines the function and before any test
//! code — a callback registered any later would miss synchronous
//! tests that finish during parsing.
//!
//! Status numbers are testharness.js's own (`Test.statuses`:
//! PASS 0, FAIL 1, TIMEOUT 2, NOTRUN 3, PRECONDITION_FAILED 4;
//! `TestsStatus.statuses`: OK 0, ERROR 1, TIMEOUT 2,
//! PRECONDITION_FAILED 3), mapped to words here so the runner only
//! ever parses words.

use serde::{Deserialize, Serialize};

/// Served at this path by the runner's server (it is the runner's
/// own script, not part of the WPT checkout).
pub const COLLECTOR_PATH: &str = "/resources/pluto-wpt-collector.js";

/// The injected script. Registers the completion callback and stores
/// the collected results as JSON on `window`, with a done flag the
/// runner polls for.
pub const COLLECTOR_JS: &str = r#"(function () {
  // Pluto WPT collector (record 126). Injected by the pluto-wpt
  // runner immediately after the testharness.js script tag.
  // Output rendering off (testharnessreport.js does the
  // same for automated runs): results come via callback.
  // (The tmp-root overflow once blamed on show_results was
  // obj[undefined] recursing in tok-js keyToKeyAt, hit by
  // testharness assert-message substitution; fixed in tok-js
  // 2026-12-18, tests/31-property-key-primitive.js.)
  try { setup({ output: false }); } catch (e) {}
  window.__pluto_wpt_done = false;
  window.__pluto_wpt_results = null;
  var TEST_STATUS = ["PASS", "FAIL", "TIMEOUT", "NOTRUN", "PRECONDITION_FAILED"];
  var HARNESS_STATUS = ["OK", "ERROR", "TIMEOUT", "PRECONDITION_FAILED"];
  add_completion_callback(function (tests, harness_status) {
    try {
      var subtests = [];
      for (var i = 0; i < tests.length; i++) {
        var t = tests[i];
        subtests.push({
          name: t.name,
          status: TEST_STATUS[t.status] || "NOTRUN",
          message: t.message || null
        });
      }
      window.__pluto_wpt_results = JSON.stringify({
        status: HARNESS_STATUS[harness_status.status] || "ERROR",
        message: harness_status.message || null,
        subtests: subtests
      });
    } catch (e) {
      window.__pluto_wpt_results = JSON.stringify({
        status: "ERROR",
        message: "collector: " + e,
        subtests: []
      });
    }
    window.__pluto_wpt_done = true;
  });
})();
"#;

/// What the collector stored: the file-level status plus one entry
/// per subtest, in wptreport words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Collected {
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub subtests: Vec<CollectedSubtest>,
}

/// One subtest as the collector saw it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectedSubtest {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub message: Option<String>,
}

/// Parse the JSON the collector stored on the page. A string that is
/// not the collector's JSON (an eval error, a missing page) is an
/// error, never silently an empty pass.
pub fn parse_collected(json: &str) -> Result<Collected, String> {
    serde_json::from_str(json).map_err(|e| format!("collector JSON: {e}: {json}"))
}

/// The expression the runner polls until it reads `"true"`.
pub const DONE_EXPR: &str = "window.__pluto_wpt_done === true";

/// The expression the runner reads once done.
pub const RESULTS_EXPR: &str = "window.__pluto_wpt_results";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record126_collector_result_parses() {
        let json = r#"{"status":"OK","message":null,"subtests":[{"name":"a","status":"PASS","message":null},{"name":"b","status":"FAIL","message":"expected true"}]}"#;
        let got = parse_collected(json).expect("parses");
        assert_eq!(got.status, "OK");
        assert_eq!(got.subtests.len(), 2);
        assert_eq!(got.subtests[1].status, "FAIL");
        assert_eq!(got.subtests[1].message.as_deref(), Some("expected true"));
    }

    #[test]
    fn record126_collector_rejects_garbage() {
        assert!(parse_collected("not json").is_err());
        assert!(parse_collected("undefined").is_err());
        assert!(parse_collected("").is_err());
        // A JSON value of the wrong shape is an error, not an empty pass.
        assert!(parse_collected(r#"{"status":"OK"}"#).is_ok()); // subtests default empty
        assert!(parse_collected(r#"{"subtests":[]}"#).is_err()); // status required
    }

    #[test]
    fn record126_collector_script_registers_the_callback() {
        // The script must reference the testharness integration point
        // and the two window flags the runner polls for — a typo here
        // fails every test silently, so assert on the text itself.
        assert!(COLLECTOR_JS.contains("add_completion_callback"));
        assert!(COLLECTOR_JS.contains("__pluto_wpt_done"));
        assert!(COLLECTOR_JS.contains("__pluto_wpt_results"));
        assert!(COLLECTOR_JS.contains("JSON.stringify"));
    }
}
