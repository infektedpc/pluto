//! Per-origin page zoom (record 141, M10 Rec 7).
//!
//! Persistence follows the record-167/168 pattern: one serde
//! JSON file under the profile dir (`$HOME/.config/pluto/`,
//! see [`crate::security::profile_dir`]) — `zoom.json`, an
//! origin -> factor map. The store is bound to the profile
//! dir it loaded from, a clean store writes nothing, and a
//! changed store replays only its per-origin delta over the
//! file currently on disk (record 173) — every window holds
//! its own snapshot, so the old unconditional whole-snapshot
//! write let one window's zoom change erase another's.
//! Atomic write (temp file + rename, the shared writer),
//! corrupt or missing file falls back to empty (every origin
//! 100%). Opaque origins serialize to `"null"` and are never
//! persisted — a zoom set on `about:blank` / `data:` lives
//! in the tab only.
//!
//! Levels are Chrome's (25%–500%): stepping snaps to the next
//! level; an arbitrary stored factor steps from the nearest level
//! boundary. The worker clamps again on receipt (it never trusts
//! the shell's arithmetic), so these are the shell's levels, not
//! a security boundary.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// File name inside the profile dir.
pub const ZOOM_FILE: &str = "zoom.json";

/// The supported zoom range: 25%–500%.
pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 5.0;

/// Chrome's zoom levels, in order. `Ctrl++` steps to the next
/// level above the current factor, `Ctrl+-` to the next below.
pub const ZOOM_LEVELS: &[f32] = &[
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

/// Clamp a factor to the supported range; a non-finite factor is
/// unzoomed (a NaN must never reach the worker — it would poison
/// every layout computation it touches).
pub fn clamp_factor(factor: f32) -> f32 {
    if !factor.is_finite() {
        return 1.0;
    }
    factor.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// The next level above `current` (the top level when already at
/// or above it).
pub fn step_in(current: f32) -> f32 {
    let current = clamp_factor(current);
    for &level in ZOOM_LEVELS {
        if level > current + f32::EPSILON {
            return level;
        }
    }
    MAX_ZOOM
}

/// The next level below `current` (the bottom level when already
/// at or below it).
pub fn step_out(current: f32) -> f32 {
    let current = clamp_factor(current);
    for &level in ZOOM_LEVELS.iter().rev() {
        if level < current - f32::EPSILON {
            return level;
        }
    }
    MIN_ZOOM
}

/// `1.5` -> `"150%"`, for the status line and the menu.
pub fn format_percent(factor: f32) -> String {
    format!("{}%", (factor * 100.0).round() as u32)
}

/// The persisted per-origin zoom store: serialized origin
/// (`scheme://host`, `:port` when non-default — see
/// [`pluto_ipc::origin_of`]) -> factor.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ZoomStore {
    #[serde(default)]
    pub origins: HashMap<String, f32>,
    /// The profile dir this store loaded from (record 173);
    /// saves write there, never to whatever `HOME` resolves
    /// to at save time. `None` until first save binds it.
    #[serde(skip)]
    profile_dir: Option<PathBuf>,
    /// Origins as loaded / last saved (record 173): a save
    /// replays only the delta against this baseline over the
    /// file currently on disk.
    #[serde(skip)]
    baseline: HashMap<String, f32>,
}

impl ZoomStore {
    /// Load the store from the profile dir, bound to it.
    /// Missing or corrupt falls back to empty (logged, never
    /// fatal) — a bad file must not block startup, and a
    /// factor outside the range is clamped rather than
    /// rejected.
    pub fn load() -> Self {
        let Some(dir) = crate::security::profile_dir() else {
            return Self::default();
        };
        Self::load_from_dir(&dir)
    }

    /// Load the store from `dir`, bound to it (the profile
    /// dir is a process-global `HOME`, so tests load from a
    /// temp dir instead).
    pub fn load_from_dir(dir: &Path) -> Self {
        let mut store = match std::fs::read_to_string(dir.join(ZOOM_FILE)) {
            Ok(text) => match serde_json::from_str::<ZoomStore>(&text) {
                Ok(mut store) => {
                    store.origins.retain(|origin, factor| {
                        if origin == "null" {
                            return false;
                        }
                        *factor = clamp_factor(*factor);
                        true
                    });
                    store
                }
                Err(e) => {
                    eprintln!("[pluto] could not parse {ZOOM_FILE}: {e}");
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        };
        store.profile_dir = Some(dir.to_path_buf());
        store.baseline = store.origins.clone();
        store
    }

    /// Save the store to its profile (record 173, the
    /// record-167 pattern). Failures are logged, never
    /// fatal, and leave the baseline untouched so a later
    /// save retries.
    ///
    /// Every window loads its own snapshot, so the old
    /// unconditional whole-snapshot write let one window's
    /// zoom change erase a factor another window had just
    /// saved, and resolved the profile from `HOME` at save
    /// time. Now: a store unchanged since load/last save
    /// writes nothing; the write goes to the profile dir
    /// the store loaded from; and a changed store replays
    /// only its per-origin delta over the file currently on
    /// disk, so interleaved saves merge. The merged result
    /// becomes this store's origins. A missing or corrupt
    /// file falls back to writing the in-memory origins
    /// whole.
    pub fn save(&mut self) {
        if self.origins == self.baseline {
            return;
        }
        let dir = match &self.profile_dir {
            Some(dir) => dir.clone(),
            None => match crate::security::profile_dir() {
                Some(dir) => {
                    self.profile_dir = Some(dir.clone());
                    dir
                }
                None => return,
            },
        };
        let mut merged = match std::fs::read_to_string(dir.join(ZOOM_FILE)) {
            Ok(text) => serde_json::from_str::<ZoomStore>(&text)
                .map(|store| store.origins)
                .unwrap_or_default(),
            Err(_) => HashMap::new(),
        };
        for origin in self.baseline.keys() {
            if !self.origins.contains_key(origin) {
                merged.remove(origin);
            }
        }
        for (origin, factor) in &self.origins {
            if self.baseline.get(origin) != Some(factor) {
                merged.insert(origin.clone(), *factor);
            }
        }
        let out = ZoomStore {
            origins: merged,
            profile_dir: None,
            baseline: HashMap::new(),
        };
        let json = match serde_json::to_string(&out) {
            Ok(json) => json,
            Err(e) => {
                eprintln!("[pluto] could not serialize {ZOOM_FILE}: {e}");
                return;
            }
        };
        if let Err(e) = crate::atomic::write_file_atomic(&dir, ZOOM_FILE, &json) {
            eprintln!("[pluto] could not save {ZOOM_FILE}: {e}");
            return;
        }
        self.origins = out.origins;
        self.baseline = self.origins.clone();
    }

    /// The stored factor for `origin` (100% when unstored).
    pub fn get(&self, origin: &str) -> f32 {
        self.origins.get(origin).copied().unwrap_or(1.0)
    }

    /// Store `factor` for `origin` (clamped). An opaque origin
    /// (`"null"`) is never persisted.
    pub fn set(&mut self, origin: &str, factor: f32) {
        if origin == "null" {
            return;
        }
        self.origins
            .insert(origin.to_string(), clamp_factor(factor));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_rejects_non_finite_and_out_of_range() {
        assert_eq!(clamp_factor(f32::NAN), 1.0);
        assert_eq!(clamp_factor(f32::INFINITY), 1.0);
        assert_eq!(clamp_factor(f32::NEG_INFINITY), 1.0);
        assert_eq!(clamp_factor(0.1), 0.25);
        assert_eq!(clamp_factor(9.0), 5.0);
        assert_eq!(clamp_factor(1.5), 1.5);
    }

    #[test]
    fn stepping_snaps_to_levels_and_stops_at_the_ends() {
        assert_eq!(step_in(1.0), 1.1);
        assert_eq!(step_out(1.0), 0.9);
        assert_eq!(step_in(5.0), 5.0);
        assert_eq!(step_out(0.25), 0.25);
        // An off-level factor steps from the nearest boundary.
        assert_eq!(step_in(1.2), 1.25);
        assert_eq!(step_out(1.2), 1.1);
        assert_eq!(step_in(0.3), 0.33);
    }

    #[test]
    fn format_percent_rounds() {
        assert_eq!(format_percent(1.0), "100%");
        assert_eq!(format_percent(1.5), "150%");
        assert_eq!(format_percent(0.33), "33%");
    }

    #[test]
    fn store_round_trips_and_drops_null_origins() {
        let dir = std::env::temp_dir().join("pluto-zoom-test-store");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut store = ZoomStore::load_from_dir(&dir);
        store.set("https://example.com", 1.5);
        store.set("null", 2.0);
        store.set("https://example.org", 9.0);
        store.save();
        let loaded = ZoomStore::load_from_dir(&dir);
        assert_eq!(loaded.get("https://example.com"), 1.5);
        assert_eq!(loaded.get("https://example.org"), 5.0);
        assert_eq!(loaded.get("https://never-seen.example"), 1.0);
        assert!(!loaded.origins.contains_key("null"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interleaved_zoom_stores_merge_on_save() {
        // Record 173: two windows load the same snapshot;
        // each sets a different origin's zoom and saves. The
        // second save must merge over the first, not erase
        // it with its stale snapshot — and a clean store
        // writes nothing at all.
        let dir = std::env::temp_dir().join("pluto-zoom-test-interleaved");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut a = ZoomStore::load_from_dir(&dir);
        let mut b = ZoomStore::load_from_dir(&dir);
        a.set("https://a.example", 1.5);
        a.save();
        b.set("https://b.example", 2.0);
        b.save();
        // b's merged view now holds both; a clean save from
        // a third stale snapshot must not touch the file.
        assert_eq!(b.get("https://a.example"), 1.5);
        let mut stale = ZoomStore::load_from_dir(&dir);
        stale.origins.clear();
        stale.baseline.clear();
        stale.save();
        let loaded = ZoomStore::load_from_dir(&dir);
        assert_eq!(loaded.get("https://a.example"), 1.5);
        assert_eq!(loaded.get("https://b.example"), 2.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
