//! IndexedDB profile persistence (record 169): the
//! [`IdbBackend`] implementation over per-origin files in
//! `<profile>/indexeddb/`.
//!
//! One file per serialized origin (percent-escaped origin as
//! the file name), holding that origin's whole IndexedDB
//! state JSON, written atomically (temp + rename + fsync via
//! [`crate::atomic`]) on every transaction commit — the
//! commit is durable before the transaction's `complete`
//! event fires. A sibling `.lock` file carries an `flock`:
//! `begin` takes it non-blocking (`LOCK_EX | LOCK_NB`) and
//! returns `None` when another realm or renderer process
//! holds it, and the JS shim retries on a timer. That lock
//! is what makes the record-167/168 discipline hold across
//! processes: a transaction always starts from the state
//! currently on disk, and no interleaved writer can land a
//! stale snapshot over it.
//!
//! The store is bound to the profile dir resolved at
//! construction (record 168: saves never resolve `HOME` at
//! save time). With no profile dir (no `HOME`), it falls
//! back to an in-memory map so IndexedDB still works for the
//! session. A missing/corrupt state file loads as empty,
//! logged, never fatal. Quota:
//! [`IDB_QUOTA_BYTES`] of serialized state per origin; a
//! commit past it writes nothing.

use std::collections::HashMap;
use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use pluto_js::bindings::indexed_db::{IdbBackend, IdbError, IDB_QUOTA_BYTES};

use crate::security::profile_dir;

/// The profile-backed [`IdbBackend`]. One instance is
/// installed as the process-global backend by the renderer;
/// every realm (page, dedicated worker, service worker)
/// shares it.
pub struct ProfileIdbBackend {
    /// `<profile>/indexeddb`, bound at construction. `None`
    /// when no profile dir resolves: session-only memory.
    dir: Option<PathBuf>,
    /// Live lock files by token: dropping the `File`
    /// releases the `flock`.
    locks: Mutex<HashMap<u64, File>>,
    /// Session-only fallback states when `dir` is `None`,
    /// plus its lock table (origin → token).
    memory: Mutex<MemoryFallback>,
    next_token: AtomicU64,
}

#[derive(Default)]
struct MemoryFallback {
    states: HashMap<String, String>,
    locks: HashMap<String, u64>,
}

impl ProfileIdbBackend {
    pub fn new() -> Self {
        Self::with_profile_dir(profile_dir())
    }

    /// Bind to a specific profile dir (tests).
    pub fn with_profile_dir(profile: Option<PathBuf>) -> Self {
        Self::with_profile_subdir(profile, "indexeddb")
    }

    /// The OPFS store (round R16): the same whole-state
    /// backend over `<profile>/opfs/`.
    pub fn new_opfs() -> Self {
        Self::with_profile_subdir(profile_dir(), "opfs")
    }

    fn with_profile_subdir(profile: Option<PathBuf>, subdir: &str) -> Self {
        Self {
            dir: profile.map(|dir| dir.join(subdir)),
            locks: Mutex::new(HashMap::new()),
            memory: Mutex::new(MemoryFallback::default()),
            next_token: AtomicU64::new(0),
        }
    }

    fn state_file(&self, origin: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join(format!("{}.json", escape_origin(origin))))
    }

    fn read_state(&self, origin: &str) -> Option<String> {
        let path = self.state_file(origin)?;
        match std::fs::read_to_string(&path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                eprintln!("[pluto] indexedDB state unreadable ({path:?}): {error}");
                None
            }
        }
    }
}

impl Default for ProfileIdbBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Percent-escape a serialized origin into a file name.
/// Origins are short (`https://example.com:8443`); escaping
/// everything outside `[A-Za-z0-9.-]` keeps the name flat,
/// collision-free, and reversible for debugging.
fn escape_origin(origin: &str) -> String {
    let mut out = String::with_capacity(origin.len());
    for byte in origin.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

impl IdbBackend for ProfileIdbBackend {
    fn load(&self, origin: &str) -> Option<String> {
        if self.dir.is_none() {
            return self.memory.lock().unwrap().states.get(origin).cloned();
        }
        self.read_state(origin)
    }

    fn begin(&self, origin: &str) -> Option<(u64, Option<String>)> {
        let Some(dir) = &self.dir else {
            let mut memory = self.memory.lock().unwrap();
            if memory.locks.contains_key(origin) {
                return None;
            }
            let token = self.next_token.fetch_add(1, Ordering::Relaxed) + 1;
            memory.locks.insert(origin.to_string(), token);
            return Some((token, memory.states.get(origin).cloned()));
        };
        if let Err(error) = std::fs::create_dir_all(dir) {
            eprintln!("[pluto] indexedDB dir create failed ({dir:?}): {error}");
            return None;
        }
        let lock_path = dir.join(format!("{}.lock", escape_origin(origin)));
        let lock_file = match std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
        {
            Ok(file) => file,
            Err(error) => {
                eprintln!("[pluto] indexedDB lock open failed ({lock_path:?}): {error}");
                return None;
            }
        };
        // Non-blocking exclusive flock: held by another realm
        // or process means "retry", never "block this thread"
        // (the holder's commit may need this thread).
        let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            return None;
        }
        let token = self.next_token.fetch_add(1, Ordering::Relaxed) + 1;
        let state = self.read_state(origin);
        self.locks.lock().unwrap().insert(token, lock_file);
        Some((token, state))
    }

    fn commit(
        &self,
        token: u64,
        origin: &str,
        state: Option<String>,
    ) -> Result<(), IdbError> {
        // Release the lock whatever happens below: a failed
        // commit must not wedge the origin.
        let lock_file = self.locks.lock().unwrap().remove(&token);
        let Some(dir) = &self.dir else {
            let mut memory = self.memory.lock().unwrap();
            if memory.locks.get(origin) != Some(&token) {
                return Err(IdbError::Unknown);
            }
            memory.locks.remove(origin);
            match state {
                Some(json) => {
                    if json.len() > IDB_QUOTA_BYTES {
                        return Err(IdbError::QuotaExceeded);
                    }
                    memory.states.insert(origin.to_string(), json);
                }
                None => {
                    memory.states.remove(origin);
                }
            }
            return Ok(());
        };
        if lock_file.is_none() {
            return Err(IdbError::Unknown);
        }
        let result = match &state {
            Some(json) => {
                if json.len() > IDB_QUOTA_BYTES {
                    Err(IdbError::QuotaExceeded)
                } else {
                    let name = format!("{}.json", escape_origin(origin));
                    crate::atomic::write_file_atomic(dir, &name, json)
                        .map_err(|_| IdbError::Unknown)
                }
            }
            None => {
                // deleteDatabase removed the last database:
                // remove the state file. Missing is fine.
                match self.state_file(origin) {
                    Some(path) => match std::fs::remove_file(&path) {
                        Ok(()) => Ok(()),
                        Err(error)
                            if error.kind() == std::io::ErrorKind::NotFound =>
                        {
                            Ok(())
                        }
                        Err(_) => Err(IdbError::Unknown),
                    },
                    None => Ok(()),
                }
            }
        };
        drop(lock_file);
        result
    }

    fn abort(&self, token: u64, origin: &str) {
        // Dropping the lock file releases the flock.
        self.locks.lock().unwrap().remove(&token);
        let mut memory = self.memory.lock().unwrap();
        if memory.locks.get(origin) == Some(&token) {
            memory.locks.remove(origin);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_profile(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pluto-idb-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn record169_profile_backend_persists_and_locks() {
        let profile = temp_profile("persist");
        let origin = "https://example.com";
        let backend = ProfileIdbBackend::with_profile_dir(Some(profile.clone()));
        assert_eq!(backend.load(origin), None);
        let (token, state) = backend.begin(origin).expect("first begin");
        assert_eq!(state, None);
        // The lock is exclusive: a second begin (another tab
        // or process) gets None and retries, never a stale
        // snapshot to clobber with.
        assert!(backend.begin(origin).is_none());
        // A different origin is unaffected.
        let (other_token, _) = backend
            .begin("https://other.example")
            .expect("other origin begin");
        backend.abort(other_token, "https://other.example");
        backend
            .commit(token, origin, Some("{\"databases\":[]}".to_string()))
            .expect("commit");
        assert_eq!(
            backend.load(origin).as_deref(),
            Some("{\"databases\":[]}")
        );
        // A fresh backend over the same profile (browser
        // restart) reads the persisted state.
        let restarted = ProfileIdbBackend::with_profile_dir(Some(profile.clone()));
        assert_eq!(
            restarted.load(origin).as_deref(),
            Some("{\"databases\":[]}")
        );
        // Two backends interleaving transactions merge by
        // serialization: each begins from the other's commit.
        let (t1, _) = backend.begin(origin).expect("backend begin");
        assert!(restarted.begin(origin).is_none());
        backend
            .commit(t1, origin, Some("{\"databases\":[1]}".to_string()))
            .expect("backend commit");
        let (t2, seen) = restarted.begin(origin).expect("restarted begin");
        assert_eq!(seen.as_deref(), Some("{\"databases\":[1]}"));
        restarted
            .commit(t2, origin, Some("{\"databases\":[1,2]}".to_string()))
            .expect("restarted commit");
        assert_eq!(
            backend.load(origin).as_deref(),
            Some("{\"databases\":[1,2]}")
        );
        // Commit with None deletes the state file.
        let (t3, _) = backend.begin(origin).expect("delete begin");
        backend.commit(t3, origin, None).expect("delete commit");
        assert_eq!(backend.load(origin), None);
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn record169_profile_backend_quota_and_abort() {
        let profile = temp_profile("quota");
        let origin = "https://example.com";
        let backend = ProfileIdbBackend::with_profile_dir(Some(profile.clone()));
        let (token, _) = backend.begin(origin).expect("begin");
        let oversized = "x".repeat(IDB_QUOTA_BYTES + 1);
        assert_eq!(
            backend.commit(token, origin, Some(oversized)),
            Err(IdbError::QuotaExceeded)
        );
        // The failed commit released the lock and wrote
        // nothing.
        assert_eq!(backend.load(origin), None);
        let (token, _) = backend.begin(origin).expect("begin after quota");
        backend.abort(token, origin);
        let (token, _) = backend.begin(origin).expect("begin after abort");
        backend
            .commit(token, origin, Some("{}".to_string()))
            .expect("commit after abort");
        assert_eq!(backend.load(origin).as_deref(), Some("{}"));
        let _ = std::fs::remove_dir_all(&profile);
    }
}
