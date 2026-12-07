//! Pluto's WPT runner (record 126, M10 Rec 13).
//!
//! Drives Pluto's headless renderer through a subset of the Web
//! Platform Tests and writes results in wptreport JSON, the format
//! `./wpt run --log-wptreport` produces and wpt.fyi consumes. See
//! `WPT-RUNNER.md` in the workspace root for how to run it and what
//! it does and does not cover.

pub mod collector;
pub mod driver;
pub mod manifest;
pub mod report;
pub mod server;
