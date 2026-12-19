//! Service worker + Cache Storage profile persistence
//! (record 166): the [`SwBackend`] implementation over two
//! profile files —
//!
//! * `service-workers.json` — registrations (scope, script
//!   URL, active/waiting script source), so a worker realm can
//!   respawn after a restart without the network.
//! * `cache-storage.json` — Cache Storage entries per origin
//!   (bodies base64), bounded at
//!   [`pluto_js::bindings::service_worker::CACHE_QUOTA_BYTES`]
//!   total body bytes per origin.
//!
//! One shared store per profile dir (like the shared
//! `localStorage` store): in-process tabs share it, a broker
//! renderer child has its own process and reads/writes the
//! same files. Record 168 (the record-167 pattern): the
//! store is bound to the profile dir it loaded from — saves
//! never resolve `HOME` at save time — a save with no changes
//! since load/last save writes nothing, and a changed save
//! replays only its own delta (registration upserts/removals
//! by scope; cache/entry upserts/removals by origin/cache/
//! URL) over the file currently on disk, so interleaved
//! writers merge instead of clobbering and unregistrations/
//! cache deletions are not resurrected. Every write is
//! atomic (temp + rename + fsync via [`crate::atomic`]). A
//! missing/corrupt file loads as empty, logged, never fatal.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine as _;
use pluto_js::bindings::service_worker::{
    CACHE_QUOTA_BYTES, CacheError, CacheQuery, CachedResponseData, PersistedRegistration,
    SwBackend, cache_entry_matches, cache_put_replaces,
};

const REGISTRATIONS_FILE: &str = "service-workers.json";
const CACHES_FILE: &str = "cache-storage.json";

type Caches = HashMap<String, Vec<(String, Vec<CachedResponseData>)>>;

#[derive(Default)]
struct ProfileStore {
    /// The directory this store loaded from (record 168):
    /// saves write here regardless of later `HOME` changes.
    loaded_dir: Option<PathBuf>,
    registrations: Vec<PersistedRegistration>,
    /// The registration list the manager last handed us (or
    /// the loaded list): the delta against this baseline is
    /// what a save replays over disk. Deliberately NOT the
    /// merged result — the manager's next list is built from
    /// its own snapshot, so baselining on merged would read
    /// another writer's registration as our removal.
    baseline_registrations: Vec<PersistedRegistration>,
    /// origin → caches in creation order.
    caches: Caches,
    /// Caches as loaded / last saved: delta baseline, as with
    /// registrations. Here the merged result DOES become the
    /// baseline, because this store owns the cache state.
    baseline_caches: Caches,
}

/// Shared store per profile dir, so tests under distinct temp
/// HOMEs get distinct stores and production tabs share one.
fn shared_store(dir: Option<PathBuf>) -> Arc<Mutex<ProfileStore>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<ProfileStore>>>>> =
        OnceLock::new();
    let Some(dir) = dir else {
        return Arc::new(Mutex::new(ProfileStore::default()));
    };
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let mut registry = registry.lock().unwrap();
    registry
        .entry(dir.clone())
        .or_insert_with(|| Arc::new(Mutex::new(load_store(Some(dir)))))
        .clone()
}

/// The profile-backed [`SwBackend`] (process-shared store).
pub struct ProfileSwBackend {
    store: Arc<Mutex<ProfileStore>>,
}

impl ProfileSwBackend {
    pub fn new() -> Self {
        Self {
            store: shared_store(crate::security::profile_dir()),
        }
    }

    /// Run `f` against the bound store.
    fn with_store<T>(&self, f: impl FnOnce(&mut ProfileStore) -> T) -> T {
        f(&mut self.store.lock().unwrap())
    }

    /// Persist caches, merging this store's delta over the
    /// file currently on disk (record 168). Clean writes
    /// nothing; failure keeps the baseline so the next
    /// mutation retries the delta.
    fn save_caches_locked(store: &mut ProfileStore) {
        if store.caches == store.baseline_caches {
            return;
        }
        let Some(dir) = store.loaded_dir.clone() else {
            store.baseline_caches = store.caches.clone();
            return;
        };
        let mut merged = load_caches_from(&dir);
        // Removals: origins/caches/entries in baseline but not
        // in current.
        for (origin, caches) in &store.baseline_caches {
            match store.caches.get(origin) {
                None => {
                    merged.remove(origin);
                }
                Some(current_caches) => {
                    if let Some(merged_caches) = merged.get_mut(origin) {
                        for (name, entries) in caches {
                            match current_caches.iter().find(|(n, _)| n == name) {
                                None => merged_caches.retain(|(n, _)| n != name),
                                Some((_, current_entries)) => {
                                    if let Some((_, merged_entries)) = merged_caches
                                        .iter_mut()
                                        .find(|(n, _)| n == name)
                                    {
                                        // Entry identity is (url,
                                        // request headers): one URL
                                        // may hold several entries
                                        // differing by Vary (R10).
                                        merged_entries.retain(|e| {
                                            current_entries.iter().any(|c| {
                                                c.url == e.url
                                                    && c.request_headers
                                                        == e.request_headers
                                            }) || !entries.iter().any(|b| {
                                                b.url == e.url
                                                    && b.request_headers
                                                        == e.request_headers
                                            })
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // Upserts: caches/entries added or changed vs baseline.
        for (origin, caches) in &store.caches {
            let merged_caches = merged.entry(origin.clone()).or_default();
            for (name, entries) in caches {
                let baseline_entries = store
                    .baseline_caches
                    .get(origin)
                    .and_then(|c| c.iter().find(|(n, _)| n == name))
                    .map(|(_, e)| e);
                // Only touch merged for a cache we actually
                // changed/created — ensuring an unchanged cache
                // would resurrect one the other writer deleted.
                let cache_changed = baseline_entries.is_none()
                    || entries.iter().any(|entry| {
                        !baseline_entries
                            .is_some_and(|b| b.iter().any(|old| old == entry))
                    });
                if !cache_changed {
                    continue;
                }
                if !merged_caches.iter().any(|(n, _)| n == name) {
                    merged_caches.push((name.clone(), Vec::new()));
                }
                for entry in entries {
                    let unchanged = baseline_entries
                        .is_some_and(|b| b.iter().any(|old| old == entry));
                    if unchanged {
                        continue;
                    }
                    let merged_entries = &mut merged_caches
                        .iter_mut()
                        .find(|(n, _)| n == name)
                        .expect("cache ensured above")
                        .1;
                    match merged_entries.iter_mut().find(|e| {
                        e.url == entry.url
                            && e.request_headers == entry.request_headers
                    }) {
                        Some(old) => *old = entry.clone(),
                        None => merged_entries.push(entry.clone()),
                    }
                }
            }
        }
        let text = caches_to_text(&merged);
        if let Err(e) = crate::atomic::write_file_atomic(&dir, CACHES_FILE, &text) {
            eprintln!("[pluto] cache storage save failed: {e}");
            return;
        }
        store.caches = merged;
        store.baseline_caches = store.caches.clone();
    }
}

fn registrations_to_text(registrations: &[PersistedRegistration]) -> String {
    let json: Vec<serde_json::Value> = registrations
        .iter()
        .map(|reg| {
            serde_json::json!({
                "scope": reg.scope,
                "script_url": reg.script_url,
                "active_source": reg.active_source,
                "waiting_source": reg.waiting_source,
            })
        })
        .collect();
    serde_json::Value::Array(json).to_string()
}

fn caches_to_text(caches: &Caches) -> String {
    let mut root = serde_json::Map::new();
    for (origin, origin_caches) in caches {
        let mut origin_map = serde_json::Map::new();
        for (name, entries) in origin_caches {
            let entries_json: Vec<serde_json::Value> = entries
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "url": entry.url,
                        "status": entry.status,
                        "status_text": entry.status_text,
                        "headers": entry.headers,
                        "request_headers": entry.request_headers,
                        "body_b64": base64::engine::general_purpose::STANDARD
                            .encode(&entry.body),
                    })
                })
                .collect();
            origin_map.insert(name.clone(), serde_json::Value::Array(entries_json));
        }
        root.insert(origin.clone(), serde_json::Value::Object(origin_map));
    }
    serde_json::Value::Object(root).to_string()
}

impl Default for ProfileSwBackend {
    fn default() -> Self {
        Self::new()
    }
}

fn load_store(dir: Option<PathBuf>) -> ProfileStore {
    let mut store = ProfileStore::default();
    let Some(dir) = dir else {
        return store;
    };
    store.registrations = load_registrations_from(&dir);
    store.baseline_registrations = store.registrations.clone();
    store.caches = load_caches_from(&dir);
    store.baseline_caches = store.caches.clone();
    store.loaded_dir = Some(dir);
    store
}

fn load_registrations_from(dir: &Path) -> Vec<PersistedRegistration> {
    let mut registrations = Vec::new();
    if let Ok(text) = std::fs::read_to_string(dir.join(REGISTRATIONS_FILE)) {
        match serde_json::from_str::<Vec<serde_json::Value>>(&text) {
            Ok(list) => {
                for item in list {
                    let (Some(scope), Some(script_url)) = (
                        item["scope"].as_str(),
                        item["script_url"].as_str(),
                    ) else {
                        continue;
                    };
                    registrations.push(PersistedRegistration {
                        scope: scope.to_string(),
                        script_url: script_url.to_string(),
                        active_source: item["active_source"]
                            .as_str()
                            .map(|s| s.to_string()),
                        waiting_source: item["waiting_source"]
                            .as_str()
                            .map(|s| s.to_string()),
                    });
                }
            }
            Err(e) => {
                eprintln!("[pluto] service-workers.json unreadable, starting empty: {e}");
            }
        }
    }
    registrations
}

fn load_caches_from(dir: &Path) -> Caches {
    let mut all = Caches::new();
    if let Ok(text) = std::fs::read_to_string(dir.join(CACHES_FILE)) {
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(serde_json::Value::Object(root)) => {
                for (origin, caches_value) in root {
                    let serde_json::Value::Object(caches_map) = caches_value else {
                        continue;
                    };
                    // JSON object order is insertion order with
                    // serde_json's preserve_order (default in
                    // this workspace? not guaranteed) — cache
                    // creation order across restarts is
                    // best-effort either way.
                    let mut caches = Vec::new();
                    for (name, entries_value) in caches_map {
                        let serde_json::Value::Array(entries_json) = entries_value
                        else {
                            continue;
                        };
                        let mut entries = Vec::new();
                        for item in entries_json {
                            let Some(url) = item["url"].as_str() else {
                                continue;
                            };
                            let body = item["body_b64"]
                                .as_str()
                                .and_then(|b64| {
                                    base64::engine::general_purpose::STANDARD
                                        .decode(b64)
                                        .ok()
                                })
                                .unwrap_or_default();
                            entries.push(CachedResponseData {
                                url: url.to_string(),
                                status: item["status"].as_u64().unwrap_or(200) as u16,
                                status_text: item["status_text"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string(),
                                headers: serde_json::from_value(
                                    item["headers"].clone(),
                                )
                                .unwrap_or_default(),
                                // Pre-R10 files have no
                                // request headers: Vary
                                // matching treats them as
                                // headerless requests.
                                request_headers: serde_json::from_value(
                                    item["request_headers"].clone(),
                                )
                                .unwrap_or_default(),
                                body,
                            });
                        }
                        caches.push((name, entries));
                    }
                    all.insert(origin, caches);
                }
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("[pluto] cache-storage.json unreadable, starting empty: {e}");
            }
        }
    }
    all
}

impl SwBackend for ProfileSwBackend {
    fn load_registrations(&self) -> Vec<PersistedRegistration> {
        self.with_store(|store| store.registrations.clone())
    }

    fn save_registrations(&self, registrations: &[PersistedRegistration]) {
        self.with_store(|store| {
            // Clean (same set as the manager last handed us):
            // write nothing. The manager persists on attach
            // too, and that flush used to erase registrations
            // another process had just saved.
            let clean = registrations.len() == store.baseline_registrations.len()
                && registrations
                    .iter()
                    .all(|r| store.baseline_registrations.contains(r));
            if clean {
                return;
            }
            let Some(dir) = store.loaded_dir.clone() else {
                store.registrations = registrations.to_vec();
                store.baseline_registrations = registrations.to_vec();
                return;
            };
            // Replay only our delta (by scope) over disk.
            let mut merged = load_registrations_from(&dir);
            for old in &store.baseline_registrations {
                if !registrations.iter().any(|r| r.scope == old.scope) {
                    merged.retain(|r| r.scope != old.scope);
                }
            }
            for reg in registrations {
                if store.baseline_registrations.contains(reg) {
                    continue;
                }
                match merged.iter_mut().find(|r| r.scope == reg.scope) {
                    Some(existing) => *existing = reg.clone(),
                    None => merged.push(reg.clone()),
                }
            }
            let text = registrations_to_text(&merged);
            if let Err(e) =
                crate::atomic::write_file_atomic(&dir, REGISTRATIONS_FILE, &text)
            {
                eprintln!("[pluto] service worker registrations save failed: {e}");
                return;
            }
            store.registrations = merged;
            store.baseline_registrations = registrations.to_vec();
        });
    }

    fn cache_names(&self, origin: &str) -> Vec<String> {
        self.with_store(|store| {
            store
                .caches
                .get(origin)
                .map(|caches| caches.iter().map(|(name, _)| name.clone()).collect())
                .unwrap_or_default()
        })
    }

    fn cache_open(&self, origin: &str, name: &str) {
        self.with_store(|store| {
            let caches = store.caches.entry(origin.to_string()).or_default();
            if !caches.iter().any(|(n, _)| n == name) {
                caches.push((name.to_string(), Vec::new()));
                Self::save_caches_locked(store);
            }
        });
    }

    fn cache_has(&self, origin: &str, name: &str) -> bool {
        self.with_store(|store| {
            store
                .caches
                .get(origin)
                .is_some_and(|caches| caches.iter().any(|(n, _)| n == name))
        })
    }

    fn cache_delete(&self, origin: &str, name: &str) -> bool {
        self.with_store(|store| {
            let removed = match store.caches.get_mut(origin) {
                Some(caches) => {
                    let before = caches.len();
                    caches.retain(|(n, _)| n != name);
                    caches.len() != before
                }
                None => false,
            };
            if removed {
                Self::save_caches_locked(store);
            }
            removed
        })
    }

    fn cache_put(
        &self,
        origin: &str,
        name: &str,
        entry: CachedResponseData,
    ) -> Result<(), CacheError> {
        self.with_store(|store| {
            let caches = store.caches.entry(origin.to_string()).or_default();
            if !caches.iter().any(|(n, _)| n == name) {
                caches.push((name.to_string(), Vec::new()));
            }
            let mut total: usize = caches
                .iter()
                .flat_map(|(_, entries)| entries.iter())
                .map(|e| e.body.len())
                .sum();
            if let Some((_, entries)) = caches.iter().find(|(n, _)| n == name) {
                for old in entries.iter().filter(|e| cache_put_replaces(e, &entry)) {
                    total -= old.body.len();
                }
            }
            if total + entry.body.len() > CACHE_QUOTA_BYTES {
                return Err(CacheError::QuotaExceeded);
            }
            let entries = &mut caches
                .iter_mut()
                .find(|(n, _)| n == name)
                .expect("cache created above")
                .1;
            entries.retain(|e| !cache_put_replaces(e, &entry));
            entries.push(entry);
            Self::save_caches_locked(store);
            Ok(())
        })
    }

    fn cache_match(
        &self,
        origin: &str,
        name: Option<&str>,
        url: &str,
        query: &CacheQuery,
    ) -> Option<CachedResponseData> {
        self.with_store(|store| {
            let caches = store.caches.get(origin)?;
            for (cache_name, entries) in caches {
                if name.is_some_and(|n| n != cache_name) {
                    continue;
                }
                if let Some(entry) = entries
                    .iter()
                    .find(|e| cache_entry_matches(e, url, query))
                {
                    return Some(entry.clone());
                }
            }
            None
        })
    }

    fn cache_match_all(
        &self,
        origin: &str,
        name: &str,
        url: Option<&str>,
        query: &CacheQuery,
    ) -> Vec<CachedResponseData> {
        self.with_store(|store| {
            let Some(caches) = store.caches.get(origin) else {
                return Vec::new();
            };
            let Some((_, entries)) = caches.iter().find(|(n, _)| n == name) else {
                return Vec::new();
            };
            entries
                .iter()
                .filter(|e| url.is_none_or(|u| cache_entry_matches(e, u, query)))
                .cloned()
                .collect()
        })
    }

    fn cache_delete_entry(
        &self,
        origin: &str,
        name: &str,
        url: &str,
        query: &CacheQuery,
    ) -> bool {
        self.with_store(|store| {
            let removed = match store.caches.get_mut(origin) {
                Some(caches) => match caches.iter_mut().find(|(n, _)| n == name) {
                    Some((_, entries)) => {
                        let before = entries.len();
                        entries.retain(|e| !cache_entry_matches(e, url, query));
                        entries.len() != before
                    }
                    None => false,
                },
                None => false,
            };
            if removed {
                Self::save_caches_locked(store);
            }
            removed
        })
    }

    fn cache_keys(&self, origin: &str, name: &str) -> Vec<String> {
        self.with_store(|store| {
            store
                .caches
                .get(origin)
                .and_then(|caches| caches.iter().find(|(n, _)| n == name))
                .map(|(_, entries)| entries.iter().map(|e| e.url.clone()).collect())
                .unwrap_or_default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backend(dir: &Path) -> ProfileSwBackend {
        // A fresh store over `dir`, as a second process would
        // load it — bypasses the shared registry on purpose.
        ProfileSwBackend {
            store: Arc::new(Mutex::new(load_store(Some(dir.to_path_buf())))),
        }
    }

    fn reg(scope: &str) -> PersistedRegistration {
        PersistedRegistration {
            scope: scope.to_string(),
            script_url: format!("{scope}sw.js"),
            active_source: Some("self".to_string()),
            waiting_source: None,
        }
    }

    fn entry(url: &str, body: &str) -> CachedResponseData {
        CachedResponseData {
            url: url.to_string(),
            request_headers: Vec::new(),
            status: 200,
            status_text: "OK".to_string(),
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    /// Record 168 — two processes over one profile:
    /// interleaved registration/cache saves merge instead of
    /// the stale snapshot clobbering, unregistrations and
    /// cache deletions are not resurrected, and a clean save
    /// writes nothing. Pre-fix every save wrote its whole
    /// snapshot (registrations) / whole cache file.
    #[test]
    fn interleaved_sw_stores_merge_on_save() {
        let dir = std::env::temp_dir().join(format!(
            "pluto-sw-merge-168-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = backend(&dir);
        let b = backend(&dir);
        a.save_registrations(&[reg("https://a.example/")]);
        // b is stale (empty baseline); its save must keep a's.
        b.save_registrations(&[reg("https://b.example/")]);
        let scopes: Vec<String> = backend(&dir)
            .load_registrations()
            .iter()
            .map(|r| r.scope.clone())
            .collect();
        assert!(scopes.contains(&"https://a.example/".to_string()), "{scopes:?}");
        assert!(scopes.contains(&"https://b.example/".to_string()), "{scopes:?}");
        // Unregister a's, then b saves a change: no resurrection.
        a.save_registrations(&[]);
        let mut b_regs = vec![reg("https://b.example/")];
        b_regs[0].active_source = Some("v2".to_string());
        b.save_registrations(&b_regs);
        let loaded = backend(&dir).load_registrations();
        assert_eq!(loaded.len(), 1, "{loaded:?}");
        assert_eq!(loaded[0].scope, "https://b.example/");
        // Clean save writes nothing.
        let c = backend(&dir);
        c.save_registrations(&[reg("https://b.example/"), reg("https://c.example/")]);
        b.save_registrations(&b_regs);
        assert_eq!(backend(&dir).load_registrations().len(), 2);

        // Caches: same shape.
        let a = backend(&dir);
        let b = backend(&dir);
        a.cache_put("https://a.example", "v1", entry("https://a.example/", "A"))
            .unwrap();
        b.cache_put("https://b.example", "v1", entry("https://b.example/", "B"))
            .unwrap();
        let fresh = backend(&dir);
        assert!(fresh.cache_match("https://a.example", None, "https://a.example/", &CacheQuery::exact()).is_some());
        assert!(fresh.cache_match("https://b.example", None, "https://b.example/", &CacheQuery::exact()).is_some());
        // Delete a's cache; b's next put must not resurrect it.
        assert!(a.cache_delete("https://a.example", "v1"));
        b.cache_put("https://b.example", "v1", entry("https://b.example/2", "B2"))
            .unwrap();
        let fresh = backend(&dir);
        assert!(fresh.cache_match("https://a.example", None, "https://a.example/", &CacheQuery::exact()).is_none());
        assert!(fresh.cache_match("https://b.example", None, "https://b.example/2", &CacheQuery::exact()).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
