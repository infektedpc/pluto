//! Browser-profile security state (Stage 9 Recommendation 5).
//!
//! Pluto had no profile/state persistence pattern before this
//! module — nothing on disk was ever read back — so this sets the
//! precedent: serde JSON files under the profile dir,
//! `$HOME/.config/pluto/`:
//!
//! - `hsts.json` — the HSTS store ([`pluto_net::HstsStore`]).
//! - `https-only.json` — the HTTPS-only preference + per-site
//!   exception store ([`pluto_net::HttpsOnly`]).
//!
//! The HSTS store and the HTTPS-only preference live in
//! `pluto-net` (the fetch pipeline consults them); this module
//! only owns their life on disk and the hand-off to a
//! [`pluto_net::ResourceLoader`]: [`load_into`] at startup,
//! [`save_from`] after each navigation completes (HSTS entries
//! are recorded during fetches, so saving after the navigation
//! captures them; the files are small and the write is a
//! temp-file + rename).
//!
//! HTTPS-only failure behaviour: a top-level navigation whose
//! HTTPS-only upgrade fails shows the existing error page
//! (`page::error_document`, via the normal `LoadOutcome::Failed`
//! path) with a reason naming HTTPS-only and the per-site
//! exception; subresource failures are quietly blocked and logged
//! by the load path, as before. There is no interstitial
//! "continue to HTTP" UI — with the mode off by default (record
//! 149) there is nothing to continue from, and the escape hatch
//! when it is on is the exception store below. The API for it is
//! [`add_https_only_exception`] / [`remove_https_only_exception`]
//! (live loader + profile file, together); the mode itself is
//! toggled from about:settings (record 149), via
//! [`set_https_only_enabled`].
//!
//! A corrupt or missing profile file never blocks startup: the
//! load falls back to defaults (empty HSTS store, HTTPS-only off
//! since record 149, no exceptions) and logs to stderr.

use std::path::{Path, PathBuf};

use pluto_net::{HstsStore, HttpsOnly, ResourceLoader};

/// File names inside the profile dir.
pub const HSTS_FILE: &str = "hsts.json";
pub const HTTPS_ONLY_FILE: &str = "https-only.json";

/// The profile directory: `$HOME/.config/pluto`. `None` when
/// `HOME` is unset — persistence is then skipped (in-memory
/// state still works for the session).
pub fn profile_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config").join("pluto"))
}

fn read_file(dir: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(name)).ok()
}

/// Write a file atomically: the shared writer in
/// [`crate::atomic`] (Stage 13 Rec 9 / trap 14 — one copy for the
/// whole browser crate, with `fsync` + a startup temp sweep).
fn write_file_atomic(dir: &Path, name: &str, contents: &str) -> std::io::Result<()> {
    crate::atomic::write_file_atomic(dir, name, contents)
}

/// Load the persisted security state into `loader`. Missing or
/// corrupt files fall back to defaults (logged, not fatal).
/// Both stores are bound to the profile dir they loaded from,
/// with the loaded value as merge baseline (record 173).
pub fn load_into(loader: &ResourceLoader) {
    let Some(dir) = profile_dir() else {
        eprintln!("[pluto] no HOME: security profile persistence disabled");
        return;
    };
    match read_file(&dir, HSTS_FILE) {
        Some(text) => loader.set_hsts_store(HstsStore::from_json(&text)),
        None => eprintln!("[pluto] no persisted HSTS store yet ({})", dir.display()),
    }
    loader
        .hsts_store()
        .lock()
        .unwrap()
        .bind_persistence(dir.clone());
    match read_file(&dir, HTTPS_ONLY_FILE) {
        Some(text) => loader.set_https_only(HttpsOnly::from_json(&text)),
        None => eprintln!("[pluto] no persisted HTTPS-only state yet ({})", dir.display()),
    }
    loader
        .https_only()
        .lock()
        .unwrap()
        .bind_persistence(dir);
}

/// Save the loader's security state to its profile (record
/// 173, the record-167 pattern). Failures are logged, never
/// fatal, and leave the baseline untouched so a later save
/// retries.
///
/// Every renderer process and the broker hold their own
/// snapshots and this runs after navigations, so the old
/// unconditional whole-snapshot writes let a stale process
/// erase HSTS entries / HTTPS-only exceptions another
/// process had just saved, and resolved the profile from
/// `HOME` at save time. Now, per store: unchanged since
/// load/last save writes nothing; the write goes to the
/// bound profile dir; and a changed store replays only its
/// own delta over the file currently on disk, so
/// interleaved saves merge and deletions (max-age=0,
/// removed exceptions) are not resurrected. The merged
/// result becomes the live store. A missing or corrupt
/// file falls back to writing the in-memory value whole.
pub fn save_from(loader: &ResourceLoader) {
    save_hsts(loader);
    save_https_only(loader);
}

fn save_hsts(loader: &ResourceLoader) {
    let arc = loader.hsts_store();
    let mut store = arc.lock().unwrap();
    if store.entries == *store.persist_baseline() && store.persist_dir().is_some() {
        return;
    }
    let dir = match store.persist_dir() {
        Some(dir) => dir.to_path_buf(),
        None => match profile_dir() {
            Some(dir) => dir,
            None => return,
        },
    };
    let baseline = store.persist_baseline().clone();
    let mut merged = match read_file(&dir, HSTS_FILE) {
        Some(text) => HstsStore::from_json(&text),
        None => HstsStore::new(),
    };
    for host in baseline.keys() {
        if !store.entries.contains_key(host) {
            merged.entries.remove(host);
        }
    }
    for (host, entry) in &store.entries {
        if baseline.get(host) != Some(entry) {
            merged.entries.insert(host.clone(), entry.clone());
        }
    }
    let json = merged.to_json(std::time::SystemTime::now());
    if let Err(e) = write_file_atomic(&dir, HSTS_FILE, &json) {
        eprintln!("[pluto] could not save HSTS store: {e}");
        return;
    }
    store.entries = merged.entries;
    store.bind_persistence(dir);
}

fn save_https_only(loader: &ResourceLoader) {
    let arc = loader.https_only();
    let mut store = arc.lock().unwrap();
    if let Some((enabled, exceptions)) = store.persist_baseline()
        && *enabled == store.enabled
        && *exceptions == store.exceptions
    {
        return;
    }
    let dir = match store.persist_dir() {
        Some(dir) => dir.to_path_buf(),
        None => match profile_dir() {
            Some(dir) => dir,
            None => return,
        },
    };
    let baseline = store.persist_baseline().cloned();
    let mut merged = match read_file(&dir, HTTPS_ONLY_FILE) {
        Some(text) => HttpsOnly::from_json(&text),
        None => HttpsOnly::new(),
    };
    // The mode is a single value: replay it only when this
    // store changed it since load (or was never bound), so
    // a stale process saving an exception cannot flip a
    // toggle another process just set. Same-value concurrent
    // toggles are last-writer-win.
    if baseline.as_ref().map(|(enabled, _)| *enabled) != Some(store.enabled) {
        merged.enabled = store.enabled;
    }
    if let Some((_, baseline_exceptions)) = &baseline {
        for host in baseline_exceptions {
            if !store.exceptions.contains(host) {
                merged.exceptions.remove(host);
            }
        }
        for host in &store.exceptions {
            if !baseline_exceptions.contains(host) {
                merged.exceptions.insert(host.clone());
            }
        }
    } else {
        merged.exceptions.extend(store.exceptions.iter().cloned());
    }
    if let Err(e) = write_file_atomic(&dir, HTTPS_ONLY_FILE, &merged.to_json()) {
        eprintln!("[pluto] could not save HTTPS-only state: {e}");
        return;
    }
    store.enabled = merged.enabled;
    store.exceptions = merged.exceptions;
    store.bind_persistence(dir);
}

/// Set the HTTPS-only mode (record 149: the about:settings
/// toggle), live and persisted: the fetch pipeline reads the
/// same shared preference, so the new value applies to the next
/// navigation with no restart and no worker round-trip. Turning
/// it off means plain `http://` loads over HTTP; turning it on
/// restores the M5 upgrade behaviour (every `http://` rewritten
/// to `https://`, except IP literals / localhost and the
/// exception store).
pub fn set_https_only_enabled(loader: &ResourceLoader, enabled: bool) {
    loader.https_only().lock().unwrap().enabled = enabled;
    save_from(loader);
}

/// Add a per-site HTTPS-only exception, live and persisted: the
/// host is fetched over plain HTTP from now on. Returns true when
/// the host was newly excepted.
#[allow(dead_code)] // The settings-UI seam for the escape hatch; no UI calls it yet.
pub fn add_https_only_exception(loader: &ResourceLoader, host: &str) -> bool {
    let added = loader.https_only().lock().unwrap().add_exception(host);
    if added {
        save_from(loader);
    }
    added
}

/// Remove a per-site HTTPS-only exception, live and persisted.
/// Returns true when one was held.
#[allow(dead_code)] // The settings-UI seam for the escape hatch; no UI calls it yet.
pub fn remove_https_only_exception(loader: &ResourceLoader, host: &str) -> bool {
    let removed = loader
        .https_only()
        .lock()
        .unwrap()
        .remove_exception(host);
    if removed {
        save_from(loader);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guard holding the shared HOME lock for the span between
    /// `with_home` and `restore_home` (see `TEST_HOME_LOCK`).
    struct HomeGuard {
        old: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn with_home(dir: &PathBuf) -> HomeGuard {
        // Serialise with every other HOME-mutating test in the
        // crate: `HOME` is process-global, and a parallel test
        // swapping it mid-span made the loader read the wrong home.
        let lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old = std::env::var_os("HOME");
        // SAFETY: HOME is only read by the persistence helpers,
        // which run on this thread while the lock is held.
        unsafe {
            std::env::set_var("HOME", dir);
        }
        HomeGuard { old, _lock: lock }
    }

    fn restore_home(guard: HomeGuard) {
        unsafe {
            match guard.old {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
        // `guard._lock` drops here, after HOME is restored.
    }

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pluto-security-test-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn profile_round_trip() {
        let home = temp_home("round-trip");
        let old = with_home(&home);
        let loader = ResourceLoader::new();
        // Record 149: the mode is off by default, so the
        // upgrade assertions below need it on explicitly.
        loader.https_only().lock().unwrap().enabled = true;
        loader
            .hsts_store()
            .lock()
            .unwrap()
            .record("example.com", true, Some("max-age=31536000; includeSubDomains"), std::time::SystemTime::now());
        loader
            .https_only()
            .lock()
            .unwrap()
            .add_exception("intranet.local");
        save_from(&loader);

        let loader2 = ResourceLoader::new();
        load_into(&loader2);
        assert!(
            loader2
                .hsts_store()
                .lock()
                .unwrap()
                .is_known_shared("sub.example.com", std::time::SystemTime::now()),
            "HSTS store survives a profile round-trip"
        );
        assert!(
            !loader2
                .https_only()
                .lock()
                .unwrap()
                .should_upgrade("intranet.local"),
            "HTTPS-only exception survives a profile round-trip"
        );
        assert!(
            loader2
                .https_only()
                .lock()
                .unwrap()
                .should_upgrade("example.com"),
            "non-excepted hosts still upgrade after a round-trip"
        );
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn missing_profile_loads_defaults() {
        let home = temp_home("missing");
        let old = with_home(&home);
        let loader = ResourceLoader::new();
        load_into(&loader); // No files exist yet: must not panic.
        assert!(
            loader
                .hsts_store()
                .lock()
                .unwrap()
                .entries
                .is_empty()
        );
        // Record 149: the default is HTTPS-only OFF.
        assert!(!loader.https_only().lock().unwrap().enabled);
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn corrupt_profile_loads_defaults() {
        let home = temp_home("corrupt");
        let old = with_home(&home);
        let dir = profile_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(HSTS_FILE), "not json{{").unwrap();
        std::fs::write(dir.join(HTTPS_ONLY_FILE), "{{{{").unwrap();
        let loader = ResourceLoader::new();
        load_into(&loader);
        assert!(
            loader
                .hsts_store()
                .lock()
                .unwrap()
                .entries
                .is_empty()
        );
        // Record 149: the default is HTTPS-only OFF.
        assert!(!loader.https_only().lock().unwrap().enabled);
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn exception_api_updates_loader_and_disk() {
        let home = temp_home("exception-api");
        let old = with_home(&home);
        let loader = ResourceLoader::new();
        // Record 149: the mode is off by default — the
        // exception assertions below need it on, or nothing
        // would upgrade with or without an exception.
        loader.https_only().lock().unwrap().enabled = true;
        assert!(add_https_only_exception(&loader, "intranet.local"));
        assert!(!add_https_only_exception(&loader, "intranet.local"));
        assert!(!loader.https_only().lock().unwrap().should_upgrade("intranet.local"));
        let loader2 = ResourceLoader::new();
        load_into(&loader2);
        assert!(!loader2.https_only().lock().unwrap().should_upgrade("intranet.local"));
        assert!(remove_https_only_exception(&loader, "intranet.local"));
        assert!(loader.https_only().lock().unwrap().should_upgrade("intranet.local"));
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn https_only_toggle_updates_loader_and_disk() {
        // Record 149: the about:settings toggle — the mode
        // flips live and the new value survives a profile
        // round-trip, so the next launch starts with it.
        let home = temp_home("https-only-toggle");
        let old = with_home(&home);
        let loader = ResourceLoader::new();
        assert!(!loader.https_only().lock().unwrap().enabled);
        set_https_only_enabled(&loader, true);
        assert!(loader.https_only().lock().unwrap().enabled);
        assert!(loader
            .https_only()
            .lock()
            .unwrap()
            .should_upgrade("example.com"));
        let loader2 = ResourceLoader::new();
        load_into(&loader2);
        assert!(loader2.https_only().lock().unwrap().enabled);
        set_https_only_enabled(&loader, false);
        assert!(!loader.https_only().lock().unwrap().enabled);
        let loader3 = ResourceLoader::new();
        load_into(&loader3);
        assert!(!loader3.https_only().lock().unwrap().enabled);
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn interleaved_security_stores_merge_on_save() {
        // Record 173: two processes load the same snapshot;
        // each records a different HSTS host / HTTPS-only
        // exception and saves. The second save must merge
        // over the first, not erase it with its stale
        // snapshot — and a clean save writes nothing.
        let home = temp_home("interleaved");
        let old = with_home(&home);
        let a = ResourceLoader::new();
        let b = ResourceLoader::new();
        load_into(&a);
        load_into(&b);
        let now = std::time::SystemTime::now();
        a.hsts_store().lock().unwrap().record(
            "a.example",
            true,
            Some("max-age=31536000"),
            now,
        );
        a.https_only().lock().unwrap().add_exception("a.local");
        save_from(&a);
        b.hsts_store().lock().unwrap().record(
            "b.example",
            true,
            Some("max-age=31536000"),
            now,
        );
        b.https_only().lock().unwrap().add_exception("b.local");
        save_from(&b);
        // b's merged view holds both; a clean save from a
        // third stale snapshot must not touch the files.
        assert!(b.hsts_store().lock().unwrap().entries.contains_key("a.example"));
        let stale = ResourceLoader::new();
        load_into(&stale);
        save_from(&stale);
        let check = ResourceLoader::new();
        load_into(&check);
        let hsts = check.hsts_store();
        let hsts = hsts.lock().unwrap();
        assert!(hsts.entries.contains_key("a.example"));
        assert!(hsts.entries.contains_key("b.example"));
        drop(hsts);
        let https_only = check.https_only();
        let https_only = https_only.lock().unwrap();
        assert!(https_only.exceptions.contains("a.local"));
        assert!(https_only.exceptions.contains("b.local"));
        drop(https_only);
        let _ = std::fs::remove_dir_all(&home);
        restore_home(old);
    }

    #[test]
    fn concurrent_atomic_writes_never_corrupt() {
        // Stage 10 Rec 6, same writer as `storage`'s
        // `concurrent_atomic_writes_never_corrupt` (this module
        // keeps its own copy): concurrent writers to one profile
        // dir must each land a whole document — the old fixed
        // temp name made their writes interleave (and renames
        // fail outright when another writer renamed the shared
        // temp file first).
        let dir = std::env::temp_dir().join("pluto-security-test-atomic-race");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let docs: Vec<String> = (0..4)
            .map(|w| {
                let pad = "x".repeat(512 + w * 997);
                format!("{{\"writer\":{w},\"pad\":\"{pad}\"}}")
            })
            .collect();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for doc in docs.iter() {
            let dir = dir.clone();
            let doc = doc.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || -> std::io::Result<()> {
                barrier.wait();
                for _ in 0..25 {
                    write_file_atomic(&dir, "race.json", &doc)?;
                }
                Ok(())
            }));
        }
        for h in handles {
            h.join().unwrap().expect("every concurrent write succeeds");
        }
        let text = std::fs::read_to_string(dir.join("race.json")).unwrap();
        assert!(
            docs.contains(&text),
            "target holds exactly one writer's document, got {} bytes",
            text.len()
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "race.json")
            .collect();
        assert!(leftovers.is_empty(), "no temp files left behind: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
