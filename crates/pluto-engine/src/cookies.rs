//! Cookie persistence: `cookies.json` in the profile dir (Stage 13
//! Rec 9).
//!
//! The jar lives in the shared loader (`SharedLoader::jar`); this
//! module only owns its life on disk, mirroring the
//! `security::load_into` / `save_from` pattern:
//!
//! * [`load_into`] at startup (browser start, and the broker's
//!   start): restores persistent cookies; `CookieJar::from_json`
//!   prunes expired entries and re-bases the sequence numbers.
//! * [`save_from`] after every navigation and on tab close — and
//!   the broker calls it after any fetch that took in a
//!   `Set-Cookie`, so a login survives even a crash mid-session.
//!
//! Session cookies are stripped with `clear_session_cookies`
//! **before the first save** — `to_json` serialises session
//! cookies too, so saving without stripping would make them
//! persistent (trap 2).

use pluto_net::{CookieJar, ResourceLoader};

/// File name inside the profile dir.
pub const COOKIES_FILE: &str = "cookies.json";

/// Persistent-cookie snapshot JSON of `jar` (session cookies
/// stripped on a clone — the live jar keeps them; the old save
/// path cleared them from the live jar on every save).
fn persistent_snapshot(jar: &CookieJar) -> Option<String> {
    let mut snapshot = jar.clone();
    snapshot.clear_session_cookies();
    snapshot.to_json().ok()
}

/// One cookie's merge identity: partition + RFC identity
/// (name, domain, host-only, path).
type CookieId = (String, String, String, bool, String);

/// Entries of a jar JSON snapshot by identity:
/// `(normalised, original)` — normalised has sequence numbers
/// stripped for change detection (last-access bumps on every
/// send must not count as a change worth writing); original is
/// what gets written back.
fn entries_by_id(
    json: &str,
) -> std::collections::HashMap<CookieId, (serde_json::Value, serde_json::Value)> {
    let mut out = std::collections::HashMap::new();
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return out;
    };
    let Some(partitions) = root.get("partitions").and_then(|v| v.as_object()) else {
        return out;
    };
    for (partition, entries) in partitions {
        let Some(entries) = entries.as_array() else {
            continue;
        };
        for entry in entries {
            // `cookie_store::Cookie` serialises as an object
            // whose `raw_cookie` carries `name=value; attrs`.
            let cookie = entry
                .get("cookie")
                .and_then(|v| {
                    v.as_str().or_else(|| {
                        v.get("raw_cookie").and_then(|r| r.as_str())
                    })
                })
                .unwrap_or_default();
            let name = cookie
                .split(';')
                .next()
                .unwrap_or_default()
                .split('=')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            let id = (
                partition.clone(),
                name,
                entry
                    .get("domain")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                entry
                    .get("host_only")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                entry
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
            );
            let mut normalised = entry.clone();
            if let Some(obj) = normalised.as_object_mut() {
                obj.remove("created_seq");
                obj.remove("last_access_seq");
            }
            out.insert(id, (normalised, entry.clone()));
        }
    }
    out
}

/// Serialise identity-keyed entries back into jar JSON shape.
fn entries_to_jar_json(
    entries: &std::collections::HashMap<CookieId, (serde_json::Value, serde_json::Value)>,
) -> String {
    let mut partitions: std::collections::HashMap<String, Vec<serde_json::Value>> =
        std::collections::HashMap::new();
    for ((partition, ..), (_, entry)) in entries {
        partitions
            .entry(partition.clone())
            .or_default()
            .push(entry.clone());
    }
    let root = serde_json::json!({
        "partitions": partitions,
        "seq": 0,
    });
    root.to_string()
}

/// Load the persisted cookie jar into `loader`. Missing or corrupt
/// files fall back to an empty jar (logged, not fatal). The jar
/// is bound to the profile dir it loaded from, with the loaded
/// persistent snapshot as its merge baseline (record 168).
pub fn load_into(loader: &ResourceLoader) {
    let Some(dir) = crate::security::profile_dir() else {
        eprintln!("[pluto] no HOME: cookie persistence disabled");
        return;
    };
    let jar_arc = loader.cookie_jar();
    let mut jar = jar_arc.lock().unwrap();
    match std::fs::read_to_string(dir.join(COOKIES_FILE)) {
        Ok(text) => match CookieJar::from_json(&text) {
            Ok(loaded) => *jar = loaded,
            Err(e) => eprintln!("[pluto] corrupt {COOKIES_FILE}, starting empty: {e}"),
        },
        Err(_) => eprintln!(
            "[pluto] no persisted cookie jar yet ({})",
            dir.display()
        ),
    }
    let baseline = persistent_snapshot(&jar).unwrap_or_else(|| "{}".to_string());
    jar.bind_persistence(dir, baseline);
}

/// Save the loader's jar to its profile (record 168, the
/// record-167 pattern). Session cookies never reach the file
/// (stripped from the snapshot, kept in the live jar).
///
/// Every renderer process and the broker hold their own jar
/// snapshot and this runs after navigations/fetches, so the
/// old unconditional whole-jar write let a stale process
/// erase logins another process had just saved, and resolved
/// the profile from `HOME` at save time. Now: a jar whose
/// persistent cookies are unchanged since load/last save
/// writes nothing; the write goes to the bound profile dir;
/// and a changed jar replays only its per-cookie delta
/// (set/delete) over the file currently on disk, so
/// interleaved saves merge and deletions are not resurrected.
/// The merged persistent set becomes the live jar's (session
/// cookies preserved). A missing or corrupt file falls back
/// to writing the current persistent snapshot whole.
pub fn save_from(loader: &ResourceLoader) {
    let jar_arc = loader.cookie_jar();
    let mut jar = jar_arc.lock().unwrap();
    let Some(current_json) = persistent_snapshot(&jar) else {
        eprintln!("[pluto] could not serialise cookie jar");
        return;
    };
    let dir = match jar.persist_dir() {
        Some(dir) => dir.to_path_buf(),
        None => match crate::security::profile_dir() {
            Some(dir) => {
                // Never loaded: baseline is empty, so every
                // persistent cookie is an upsert merging over
                // whatever is already on disk.
                jar.bind_persistence(dir.clone(), "{}".to_string());
                dir
            }
            None => return,
        },
    };
    let baseline = entries_by_id(jar.persist_baseline().unwrap_or("{}"));
    let current = entries_by_id(&current_json);
    let normalised = |map: &std::collections::HashMap<
        CookieId,
        (serde_json::Value, serde_json::Value),
    >| {
        map.iter()
            .map(|(id, (norm, _))| (id.clone(), norm.clone()))
            .collect::<std::collections::HashMap<_, _>>()
    };
    if normalised(&current) == normalised(&baseline) {
        return;
    }
    let mut merged = match std::fs::read_to_string(dir.join(COOKIES_FILE)) {
        Ok(text) => match CookieJar::from_json(&text) {
            Ok(disk) => persistent_snapshot(&disk)
                .map(|json| entries_by_id(&json))
                .unwrap_or_else(|| current.clone()),
            Err(_) => current.clone(),
        },
        Err(_) => current.clone(),
    };
    for id in baseline.keys() {
        if !current.contains_key(id) {
            merged.remove(id);
        }
    }
    for (id, entry) in &current {
        if baseline.get(id).map(|(norm, _)| norm) != Some(&entry.0) {
            merged.insert(id.clone(), entry.clone());
        }
    }
    let merged_json = entries_to_jar_json(&merged);
    if let Err(e) = crate::atomic::write_file_atomic(&dir, COOKIES_FILE, &merged_json) {
        eprintln!("[pluto] could not save cookie jar: {e}");
        return;
    }
    // Live jar := merged persistent cookies + this jar's
    // session cookies (identities not in the persistent set).
    let live = jar.to_json().map(|json| entries_by_id(&json)).unwrap_or_default();
    let mut combined = merged;
    for (id, entry) in live {
        if !current.contains_key(&id) {
            combined.insert(id, entry);
        }
    }
    if let Ok(mut restored) = CookieJar::from_json(&entries_to_jar_json(&combined)) {
        restored.bind_persistence(dir, merged_json);
        *jar = restored;
    } else {
        jar.bind_persistence(dir, merged_json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::profile_dir;

    /// Stage 13 Rec 9: a persistent cookie survives save +
    /// reload into a fresh loader, and a session cookie is
    /// stripped before the first save (it must NOT come back).
    #[test]
    fn cookies_persist_across_restart_without_session_cookies() {
        let _lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let home = std::env::temp_dir().join(format!(
            "pluto-cookies-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let old = std::env::var_os("HOME");
        // SAFETY: HOME is only read by the persistence helpers,
        // which run on this thread while the lock is held.
        unsafe { std::env::set_var("HOME", &home) };
        let dir = profile_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        {
            let loader = ResourceLoader::new();
            let jar = loader.cookie_jar();
            jar.lock().unwrap().store_set_cookie(
                "https://shop.example/",
                "shop.example",
                &[
                    "perm=keep-me; Max-Age=3600; Path=/".to_string(),
                    "sess=drop-me; Path=/".to_string(),
                ],
            );
            save_from(&loader);
        }
        // The file holds the persistent cookie only.
        let text = std::fs::read_to_string(dir.join(COOKIES_FILE)).unwrap();
        assert!(text.contains("keep-me"), "persistent cookie saved");
        assert!(!text.contains("drop-me"), "session cookie stripped before save");
        {
            let loader = ResourceLoader::new();
            load_into(&loader);
            let header = loader
                .cookie_jar()
                .lock()
                .unwrap()
                .cookie_header("https://shop.example/", "shop.example", true, true, true);
            let header = header.expect("a cookie header comes back after reload");
            assert!(header.contains("perm=keep-me"), "login survives a restart: {header}");
            assert!(!header.contains("sess="), "session cookie stays dropped: {header}");
        }
        let _ = std::fs::remove_dir_all(&home);
        unsafe {
            match old {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
    }
    /// Record 168 — two loaders over one profile (broker +
    /// renderer, or two renderers): interleaved saves merge
    /// per-cookie instead of the stale jar erasing the newer
    /// login, deletions are not resurrected, and a clean jar
    /// writes nothing. Pre-fix each save wrote its whole jar.
    #[test]
    fn interleaved_cookie_jars_merge_on_save() {
        let _lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let home = std::env::temp_dir().join(format!(
            "pluto-cookies-merge-168-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let old = std::env::var_os("HOME");
        // SAFETY: HOME is only read by the persistence helpers,
        // which run on this thread while the lock is held.
        unsafe { std::env::set_var("HOME", &home) };
        let dir = profile_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let set = |loader: &ResourceLoader, header: &str| {
            loader.cookie_jar().lock().unwrap().store_set_cookie(
                "https://shop.example/",
                "shop.example",
                &[header.to_string()],
            );
        };
        let a = ResourceLoader::new();
        let b = ResourceLoader::new();
        load_into(&a);
        load_into(&b);
        set(&a, "perm=keep-me; Max-Age=3600; Path=/");
        save_from(&a);
        // b is stale (never saw perm); its save must not erase it.
        set(&b, "other=also-keep; Max-Age=3600; Path=/");
        save_from(&b);
        let text = std::fs::read_to_string(dir.join(COOKIES_FILE)).unwrap();
        assert!(text.contains("keep-me"), "a's login survives b's stale save: {text}");
        assert!(text.contains("also-keep"), "b's cookie saved: {text}");
        // Deletion by a, then a stale save by b: no resurrection.
        set(&a, "perm=; Max-Age=0; Path=/");
        save_from(&a);
        set(&b, "third=three; Max-Age=3600; Path=/");
        save_from(&b);
        let text = std::fs::read_to_string(dir.join(COOKIES_FILE)).unwrap();
        assert!(!text.contains("keep-me"), "deleted cookie stays deleted: {text}");
        assert!(text.contains("also-keep") && text.contains("three"), "{text}");
        // Clean jar writes nothing.
        let c = ResourceLoader::new();
        load_into(&c);
        set(&c, "fourth=four; Max-Age=3600; Path=/");
        save_from(&c);
        save_from(&b);
        let text = std::fs::read_to_string(dir.join(COOKIES_FILE)).unwrap();
        assert!(text.contains("four"), "clean save writes nothing: {text}");
        let _ = std::fs::remove_dir_all(&home);
        unsafe {
            match old {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
    }
}
