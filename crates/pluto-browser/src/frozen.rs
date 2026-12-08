//! Tab freezing (record 110, 2026-12-04): a frozen tab's state
//! is serialized to slower disk storage under the profile dir
//! (`$HOME/.config/pluto/frozen-tabs/tab-<id>.json`), and its
//! renderer is shut down until the tab is unfrozen — a frozen tab
//! does no network, no JS, no paint. Unfreezing restores the
//! saved state from disk (URL, title, scroll, history) and
//! re-navigates, which respawns the renderer through the normal
//! bridge path (see `renderer::run_renderer_bridge`: a
//! `CommitNavigation` with no live renderer spawns a fresh one).
//!
//! The disk file is the durable copy; the tab also keeps an
//! in-memory copy (`Tab::frozen_state`) so unfreeze never has to
//! re-read the disk. Record 120 (session-restore): at startup
//! the saved files come back as frozen tabs (`load_all` +
//! `Tab::new_frozen`) — the tab stays frozen until the user
//! unfreezes it through the existing path.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The frozen-state files live in this subdir of the profile dir.
pub const FROZEN_DIR_NAME: &str = "frozen-tabs";
/// The only frozen-state format version written so far.
/// `load` refuses anything else rather than guessing.
pub const FROZEN_STATE_VERSION: u32 = 1;

/// One freeze animation tick's progress step: 36 ticks ≈ 0.6 s
/// at the 16 ms tick, the same step the hover flyout used.
pub const FREEZE_TICK_STEP: f32 = 1.0 / 36.0;

/// The frozen-blue fill's alpha at `progress` (0 = unfrozen,
/// 1 = fully frozen): a translucent `#3E88FF` wash, never opaque
/// — the frozen page's shape stays faintly visible under it.
pub fn frozen_fill_alpha(progress: f32) -> f32 {
    0.45 * progress.clamp(0.0, 1.0)
}

/// One frozen tab's durable state: everything unfreeze needs
/// to put the tab back where it was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrozenTabState {
    /// Format version (`FROZEN_STATE_VERSION`).
    pub version: u32,
    /// The shell-assigned tab id (matches the file name).
    pub tab_id: u64,
    /// The committed URL the tab was on.
    pub url: String,
    /// The page title at freeze time.
    pub title: String,
    /// The scroll the page was left at.
    pub scroll: (f32, f32),
    /// Unix seconds when the tab was frozen.
    pub saved_at_unix: u64,
    /// The tab's session history (URL + scroll per entry), so
    /// Back/Forward still work after an unfreeze.
    pub history: Vec<FrozenHistoryEntry>,
    /// The tab's page-zoom factor at freeze time (record 141,
    /// M10 Rec 7). `#[serde(default)]` so frozen states saved
    /// before this record still load — they simply unfreeze at
    /// 100%. A serde default for f32 would be 0.0 (a dead zoom),
    /// so the default is the function below.
    #[serde(default = "default_zoom")]
    pub zoom: f32,
}

/// The zoom a pre-record-141 frozen state unfreezes at: 100%.
fn default_zoom() -> f32 {
    1.0
}

/// One session-history entry in a frozen tab's state.
/// `title` is `#[serde(default)]` so frozen states saved
/// before Record 139 (M10 Rec 5) still load — they simply
/// have no title on their entries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrozenHistoryEntry {
    pub url: String,
    pub scroll: (f32, f32),
    #[serde(default)]
    pub title: Option<String>,
}

/// The frozen-state dir (`None` when `HOME` is unset — the tab
/// still freezes in memory, it just has no disk copy).
pub fn frozen_dir() -> Option<PathBuf> {
    crate::security::profile_dir().map(|dir| dir.join(FROZEN_DIR_NAME))
}

fn file_name(tab_id: u64) -> String {
    format!("tab-{tab_id}.json")
}

/// Write `state` to disk atomically (temp file + rename +
/// fsync, the shared writer — see `crate::atomic`).
pub fn save(dir: &Path, state: &FrozenTabState) -> std::io::Result<()> {
    let json = serde_json::to_string(state).map_err(std::io::Error::other)?;
    crate::atomic::write_file_atomic(dir, &file_name(state.tab_id), &json)
}

/// Read a frozen tab's state back (`None` = no file, corrupt
/// JSON, or an unknown version — never a guess).
pub fn load(dir: &Path, tab_id: u64) -> Option<FrozenTabState> {
    let text = std::fs::read_to_string(dir.join(file_name(tab_id))).ok()?;
    let state: FrozenTabState = serde_json::from_str(&text).ok()?;
    if state.version != FROZEN_STATE_VERSION {
        return None;
    }
    Some(state)
}

/// Parse a frozen-state file name (`tab-<id>.json`) into its tab
/// id (`None` = not a frozen-state file).
fn file_name_tab_id(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("tab-")?.strip_suffix(".json")?;
    rest.parse().ok()
}

/// Load every frozen tab's state in `dir`, in saved-tab-id order
/// (record 120, session-restore): corrupt JSON, unknown
/// versions, and unrelated files are skipped with a log line —
/// one bad file never blocks the rest, and a missing dir is
/// simply no frozen tabs.
pub fn load_all(dir: &Path) -> Vec<FrozenTabState> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut states = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(tab_id) = file_name_tab_id(name) else {
            continue;
        };
        match load(dir, tab_id) {
            Some(state) => states.push(state),
            None => eprintln!("[pluto] frozen state {name} unreadable; skipping it at startup"),
        }
    }
    states.sort_by_key(|state| state.tab_id);
    states
}

/// Delete a frozen tab's disk state (best-effort: a missing file
/// is fine — the tab may never have had a disk copy).
pub fn delete(dir: &Path, tab_id: u64) {
    let _ = std::fs::remove_file(dir.join(file_name(tab_id)));
}

/// Unix seconds now (0 when the clock is unavailable).
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pluto-frozen-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_state() -> FrozenTabState {
        FrozenTabState {
            version: FROZEN_STATE_VERSION,
            tab_id: 7,
            url: "https://example.com/page".to_string(),
            title: "Example Page".to_string(),
            scroll: (0.0, 420.0),
            saved_at_unix: 1_700_000_000,
            history: vec![
                FrozenHistoryEntry {
                    url: "https://example.com/".to_string(),
                    scroll: (0.0, 0.0),
                    title: Some("Example".to_string()),
                },
                FrozenHistoryEntry {
                    url: "https://example.com/page".to_string(),
                    scroll: (0.0, 420.0),
                    title: Some("Example Page".to_string()),
                },
            ],
            // Record 141 (M10 Rec 7): the sample is zoomed, so
            // the round-trip test proves the factor survives.
            zoom: 1.5,
        }
    }

    #[test]
    fn frozen_state_round_trips_through_disk() {
        let dir = test_dir();
        let state = sample_state();
        save(&dir, &state).unwrap();
        let back = load(&dir, 7).expect("saved state must load back");
        assert_eq!(back, state);
        assert_eq!(back.history.len(), 2);
        assert_eq!(back.scroll, (0.0, 420.0));
        assert_eq!(back.zoom, 1.5);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn frozen_state_without_zoom_loads_at_100_percent() {
        // Record 141 (M10 Rec 7): a state saved before the zoom
        // field existed has no `zoom` key — it must still load,
        // at 100% (a serde default of 0.0 would be a dead zoom).
        let dir = test_dir();
        let json = r#"{"version":1,"tab_id":7,"url":"https://example.com/page","title":"Example Page","scroll":[0.0,420.0],"saved_at_unix":1700000000,"history":[]}"#;
        std::fs::write(dir.join("tab-7.json"), json).unwrap();
        let back = load(&dir, 7).expect("old-format state must load");
        assert_eq!(back.zoom, 1.0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn frozen_state_missing_file_loads_nothing() {
        let dir = test_dir();
        assert!(load(&dir, 99).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn frozen_state_corrupt_json_loads_nothing() {
        let dir = test_dir();
        std::fs::write(dir.join("tab-7.json"), "{not json").unwrap();
        assert!(load(&dir, 7).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn frozen_state_wrong_version_loads_nothing() {
        let dir = test_dir();
        let mut state = sample_state();
        state.version = 999;
        save(&dir, &state).unwrap();
        assert!(load(&dir, 7).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn frozen_state_delete_removes_the_file() {
        let dir = test_dir();
        save(&dir, &sample_state()).unwrap();
        assert!(dir.join("tab-7.json").exists());
        delete(&dir, 7);
        assert!(!dir.join("tab-7.json").exists());
        // Deleting again is fine (a tab may never have had a copy).
        delete(&dir, 7);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn frozen_fill_alpha_ramps_with_progress() {
        assert!((frozen_fill_alpha(0.0) - 0.0).abs() < 1e-6);
        assert!((frozen_fill_alpha(0.5) - 0.225).abs() < 1e-6);
        assert!((frozen_fill_alpha(1.0) - 0.45).abs() < 1e-6);
        // Out-of-range clamps, never overshoots the wash.
        assert!((frozen_fill_alpha(2.0) - 0.45).abs() < 1e-6);
        assert!((frozen_fill_alpha(-1.0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn load_all_returns_states_sorted_by_tab_id() {
        // Record 120: the restore order is the saved tab id,
        // not the directory order — files are seeded out of
        // order on purpose.
        let dir = test_dir();
        let mut fifth = sample_state();
        fifth.tab_id = 5;
        fifth.title = "Fifth".to_string();
        save(&dir, &fifth).unwrap();
        let mut second = sample_state();
        second.tab_id = 2;
        second.title = "Second".to_string();
        save(&dir, &second).unwrap();
        let states = load_all(&dir);
        assert_eq!(states.len(), 2);
        assert_eq!(states[0].tab_id, 2);
        assert_eq!(states[0].title, "Second");
        assert_eq!(states[1].tab_id, 5);
        assert_eq!(states[1].title, "Fifth");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_all_skips_corrupt_and_unrelated_files() {
        // Record 120: one bad file never blocks the rest —
        // corrupt JSON, a wrong-version id in the name, and an
        // unrelated file are all skipped with a log line.
        let dir = test_dir();
        let mut good = sample_state();
        good.tab_id = 3;
        save(&dir, &good).unwrap();
        std::fs::write(dir.join("tab-9.json"), "{not json").unwrap();
        std::fs::write(dir.join("notes.txt"), "not a frozen tab").unwrap();
        std::fs::write(dir.join("tab-abc.json"), "{}").unwrap();
        let states = load_all(&dir);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].tab_id, 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_all_missing_dir_is_empty() {
        // Record 120: no frozen-tabs dir yet (a fresh profile)
        // is simply no frozen tabs — never an error.
        let dir = test_dir();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(load_all(&dir).is_empty());
    }
}
