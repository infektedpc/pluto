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
//! One process-wide shared store (like the shared
//! `localStorage` store): in-process tabs share it, a broker
//! renderer child has its own process and reads/writes the
//! same files (last-writer-wins across processes — the same
//! posture as `local-storage.json` today). Every mutation
//! saves atomically (temp + rename + fsync via
//! [`crate::atomic`]). A missing/corrupt file loads as empty,
//! logged, never fatal. When the profile directory changes
//! (tests swapping `HOME`), the store reloads from the new
//! directory instead of carrying the old profile across.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine as _;
use pluto_js::bindings::service_worker::{
    CACHE_QUOTA_BYTES, CacheError, CachedResponseData, PersistedRegistration, SwBackend,
    cache_url_matches,
};

const REGISTRATIONS_FILE: &str = "service-workers.json";
const CACHES_FILE: &str = "cache-storage.json";

#[derive(Default)]
struct ProfileStore {
    /// The directory this store was loaded from; a change
    /// triggers a reload (see module docs).
    loaded_dir: Option<PathBuf>,
    registrations: Vec<PersistedRegistration>,
    /// origin → caches in creation order.
    caches: HashMap<String, Vec<(String, Vec<CachedResponseData>)>>,
}

fn shared_store() -> Arc<Mutex<ProfileStore>> {
    static STORE: OnceLock<Arc<Mutex<ProfileStore>>> = OnceLock::new();
    Arc::clone(STORE.get_or_init(|| Arc::new(Mutex::new(ProfileStore::default()))))
}

/// The profile-backed [`SwBackend`] (process-shared store).
pub struct ProfileSwBackend {
    store: Arc<Mutex<ProfileStore>>,
}

impl ProfileSwBackend {
    pub fn new() -> Self {
        Self {
            store: shared_store(),
        }
    }

    /// Run `f` against the store, reloading first when the
    /// profile directory changed since the last load.
    fn with_store<T>(&self, f: impl FnOnce(&mut ProfileStore) -> T) -> T {
        let mut store = self.store.lock().unwrap();
        let dir = crate::security::profile_dir();
        if store.loaded_dir != dir {
            *store = load_store(dir.clone());
            store.loaded_dir = dir;
        }
        f(&mut store)
    }

    fn save_registrations_locked(store: &ProfileStore) {
        let Some(dir) = &store.loaded_dir else {
            return;
        };
        let json: Vec<serde_json::Value> = store
            .registrations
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
        let text = serde_json::Value::Array(json).to_string();
        if let Err(e) = crate::atomic::write_file_atomic(dir, REGISTRATIONS_FILE, &text) {
            eprintln!("[pluto] service worker registrations save failed: {e}");
        }
    }

    fn save_caches_locked(store: &ProfileStore) {
        let Some(dir) = &store.loaded_dir else {
            return;
        };
        let mut root = serde_json::Map::new();
        for (origin, caches) in &store.caches {
            let mut origin_map = serde_json::Map::new();
            for (name, entries) in caches {
                let entries_json: Vec<serde_json::Value> = entries
                    .iter()
                    .map(|entry| {
                        serde_json::json!({
                            "url": entry.url,
                            "status": entry.status,
                            "status_text": entry.status_text,
                            "headers": entry.headers,
                            "body_b64": base64::engine::general_purpose::STANDARD
                                .encode(&entry.body),
                        })
                    })
                    .collect();
                origin_map.insert(name.clone(), serde_json::Value::Array(entries_json));
            }
            root.insert(origin.clone(), serde_json::Value::Object(origin_map));
        }
        let text = serde_json::Value::Object(root).to_string();
        if let Err(e) = crate::atomic::write_file_atomic(dir, CACHES_FILE, &text) {
            eprintln!("[pluto] cache storage save failed: {e}");
        }
    }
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
                    store.registrations.push(PersistedRegistration {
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
                                body,
                            });
                        }
                        caches.push((name, entries));
                    }
                    store.caches.insert(origin, caches);
                }
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("[pluto] cache-storage.json unreadable, starting empty: {e}");
            }
        }
    }
    store
}

impl SwBackend for ProfileSwBackend {
    fn load_registrations(&self) -> Vec<PersistedRegistration> {
        self.with_store(|store| store.registrations.clone())
    }

    fn save_registrations(&self, registrations: &[PersistedRegistration]) {
        self.with_store(|store| {
            store.registrations = registrations.to_vec();
            Self::save_registrations_locked(store);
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
            if let Some((_, entries)) = caches.iter().find(|(n, _)| n == name)
                && let Some(old) = entries.iter().find(|e| e.url == entry.url)
            {
                total -= old.body.len();
            }
            if total + entry.body.len() > CACHE_QUOTA_BYTES {
                return Err(CacheError::QuotaExceeded);
            }
            let entries = &mut caches
                .iter_mut()
                .find(|(n, _)| n == name)
                .expect("cache created above")
                .1;
            if let Some(old) = entries.iter_mut().find(|e| e.url == entry.url) {
                *old = entry;
            } else {
                entries.push(entry);
            }
            Self::save_caches_locked(store);
            Ok(())
        })
    }

    fn cache_match(
        &self,
        origin: &str,
        name: Option<&str>,
        url: &str,
        ignore_search: bool,
    ) -> Option<CachedResponseData> {
        self.with_store(|store| {
            let caches = store.caches.get(origin)?;
            for (cache_name, entries) in caches {
                if name.is_some_and(|n| n != cache_name) {
                    continue;
                }
                if let Some(entry) = entries
                    .iter()
                    .find(|e| cache_url_matches(&e.url, url, ignore_search))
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
        ignore_search: bool,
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
                .filter(|e| url.is_none_or(|u| cache_url_matches(&e.url, u, ignore_search)))
                .cloned()
                .collect()
        })
    }

    fn cache_delete_entry(
        &self,
        origin: &str,
        name: &str,
        url: &str,
        ignore_search: bool,
    ) -> bool {
        self.with_store(|store| {
            let removed = match store.caches.get_mut(origin) {
                Some(caches) => match caches.iter_mut().find(|(n, _)| n == name) {
                    Some((_, entries)) => {
                        let before = entries.len();
                        entries.retain(|e| !cache_url_matches(&e.url, url, ignore_search));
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
