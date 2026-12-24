//! Host trampoline for tok-js's JIT (2026-12-15).
//!
//! tok-js is a JS engine + baseline JIT written in Tok. Tok has no
//! function pointers, so the embedder provides the two operations
//! the JIT cannot express: allocate executable memory, and call
//! into it. The tok-js repo's `jit_shim.c` is the 15-line C version
//! for its CLI; this module is Pluto's Rust host providing the same
//! symbols, so when tok-js is linked into Pluto as a static library
//! its `extern fn tok_jit_alloc` / `tok_jit_call_d` resolve here.
//!
//! **W^X**: allocation is RW, [`tok_jit_seal`] flips it to RX once
//! emission is done. tok-js JIT stage 2 calls seal before first
//! execution (verified in js.tok), so Pluto never needs RWX.
//! [`tok_jit_alloc_rwx`] remains only as a harness fallback for
//! older tok-js builds; page code runs from sealed RX memory.
//!
//! ABI (must match tok-js's extern declarations exactly):
//! ```c
//! void  *tok_jit_alloc(long size);            // RW, page-rounded, NULL on failure
//! long   tok_jit_seal(void *ptr, long size);  // RW -> RX, 0 ok, -1 failure
//! double tok_jit_call_d(void *fn, double *args);
//! double tok_jit_call2(void *fn, double *args, long *bail);
//! long   tok_libm_addr(long id);  // Math intrinsic addresses, ids 1..=24
//! void   pluto_console(long level, const char *msg, long len);
//! ```
//!
//! DOM family 1 (C11) adds the `pluto_host_*` externs at the
//! bottom of this module: host-owned window/document/location/
//! navigator state ([`TokDomState`]) that tok-js reaches through
//! its `__tokHost` bridge builtin and Pluto's JS prelude
//! (`tok/dom_prelude.js`). Semantics mirror the QuickJS bindings:
//! getters read state fresh, navigation requests are recorded for
//! the shell (never performed in-realm), unparseable URLs are
//! ignored, and setting the title with no head is refused (the
//! prelude throws `TypeError: the document has no head`).
//!
//! DOM stages C/D (2026-12-16) add CSSOM style + geometry +
//! window metrics (ops 1045-1056, viewport state on
//! [`TokDomState`]) and the host-owned timer/rAF/idle loop
//! state ([`TokLoopState`], ops 1057-1061): scheduling lives
//! here (ids, nesting clamp, interval re-arm, frame cadence,
//! performance clock, optional virtual clock for deterministic
//! tests), callbacks live in the prelude, and `TokJsRealm`
//! pumps turns exactly like `TabJs` (one timer task, microtask
//! checkpoint, then a rendering opportunity).
//!
//! DOM stages E/F (2026-12-16) add fetch/XHR (ops 1062-1063)
//! and storage/cookie/history/location completion (ops
//! 1064-1070). Fetch rides the SAME [`FetchBackend`] trait and
//! stream channel QuickJS uses (`start_stream_fetch` ->
//! `FetchStreamEvent`s): the installed backend is the
//! browser-side `pluto-net` backend in production, so CSP
//! `connect-src` / CORS / blocker gates are authoritative
//! there and never bypassed or re-decided in the realm (the
//! realm-side gate is the same pass-through as
//! `bindings::fetch::check_fetch_allowed`). Events queue in
//! the channel; `TokJsRealm`'s turn pump delivers one per
//! turn (Networking priority, ahead of timers) into the
//! prelude. Storage rides the same [`StorageBackend`] trait
//! QuickJS uses, keyed by the fetch backend's document origin
//! exactly like `bindings::storage::storage_key`; history
//! mirrors `bindings::history` (JSON state, same-origin
//! `SecurityError`s, traversal requests recorded for the
//! shell). Production wiring (install the tab fetch/storage
//! backends, drain traversals, fire popstate/hashchange/
//! storage from the shell) is still owed; tests install a
//! deterministic mock `FetchBackend`.
//!
//! DOM stages G/H (2026-12-16) add forms/inputs (op 1071) and
//! canvas 2d (op 1072), both generic JSON ops dispatching to
//! the installed `DomHost`'s form methods / `canvas_call` —
//! the same host state QuickJS `bindings/forms.rs` and the
//! canvas binding in `bindings/dom.rs` drive, including
//! constraint validation computed by `bindings::forms::
//! validity_of` itself so both engines agree flag for flag.
//!
//! DOM stages I/J (2026-12-16) add observers (op 1073) and
//! shadow DOM (ops 1074–1077): mutation records come from the
//! same host queue QuickJS `bindings/observers.rs` drains
//! (`observe_mutation` / `take_mutation_records` /
//! `take_pending_mutation_observers` /
//! `take_pending_slotchanges`); resize/intersection registries
//! live in the prelude (the QuickJS `BindingState` registries'
//! shape) over host geometry/sizes; shadow attach/root/host/
//! mode/template-content/assigned-nodes dispatch to the
//! `DomHost` shadow methods. Op 1078 marks stage I/J active
//! (first observer/custom-element/shadow use) so the realm
//! microtask checkpoint can skip its delivery eval on pages
//! that never touch them -- each host eval bump-allocates
//! tok-js pool space. Stage K (range/selection) needs
//! no new op: boundaries are prelude state over the stage-A
//! tree ops + geometry (op 1051), like QuickJS
//! `bindings/range.rs` over `DomHost` primitives.
//!
//! DOM stage L (2026-12-16) adds blob/text-encoding/streams/
//! websocket/eventsource + URL/misc globals (ops 1079-1083):
//! the prelude part 6 carries the JS surface; the host ops
//! are only where Rust owns the truth QuickJS uses (the `url`
//! crate, `encoding_rs`, /dev/urandom, and the same
//! `WebSocketBackend` trait `bindings/websocket.rs` drives,
//! events one per realm turn like fetch). EventSource rides
//! the stage-E fetch backend (the QuickJS shape). Production
//! wiring (install the tab WebSocket backend) is still owed;
//! tests install a deterministic mock.
//!
//! [`FetchBackend`]: crate::bindings::fetch::FetchBackend
//! [`StorageBackend`]: crate::bindings::storage::StorageBackend
//!
//! DOM stage A (2026-12-16) adds the generic host ABI:
//! [`pluto_host_call`], one op-coded extern (ops >= 1000 through
//! the same `__tokHost` bridge) dispatching to a process-wide
//! `Box<dyn DomHost + Send>` installed with [`set_dom_host`], so
//! new binding families need no js.tok change. The op table is
//! documented at [`pluto_host_call`] and in
//! `TOK-JS-EMBEDDING.md`; the JS side is the Node/Element core in
//! `tok/dom_prelude.js`. When a `DomHost` is installed it is the
//! source of truth for `document.title` / `location.href` too
//! (the family-1 externs consult it first); [`TokDomState`]
//! remains the no-host fallback.
//!
//! `pluto_console` (stage 2) is tok-js's console sink: the engine
//! formats the line (inspect form, space-joined, no trailing
//! newline) and calls here with a level (0 log, 1 info, 2 debug,
//! 3 warn, 4 error). Lines are captured as `(level, message)`
//! pairs — the same shape as `BindingState::console_lines` /
//! `TabJs::take_console_lines` on the QuickJS side — and mirrored
//! to `tracing` (target `pluto-js:console`), like
//! `bindings::dom::push_console_line`. One realm per process, so
//! one process-wide capture; [`TokJsRealm`] drains it.
//!
//! [`TokJsRealm`]: crate::tok_realm::TokJsRealm
//! `tok_jit_call_d`'s callee is `double (*)(double *)`: JIT code
//! reads its arguments from the array and returns one `f64` in
//! xmm0. That is tok-js's baseline-JIT calling convention; if it
//! changes, this module and the spec in `TOK-JS-EMBEDDING.md`
//! change together.

#![allow(unsafe_code)]
// the trampoline is unsafe by definition; each block says why
// extern "C" entry points cannot be `unsafe fn` (tok-js calls them
// by symbol); each documents its caller contract instead.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use core::ffi::c_void;
use std::sync::Mutex;

/// Captured tok-js console lines as `(level, message)` pairs.
static CONSOLE_LINES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Clone the captured console lines without draining them.
pub fn console_lines() -> Vec<(String, String)> {
    CONSOLE_LINES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Drain the captured console lines (each line crosses once).
pub fn take_console_lines() -> Vec<(String, String)> {
    std::mem::take(&mut *CONSOLE_LINES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// tok-js console sink. `msg` is `len` UTF-8 bytes, not
/// NUL-terminated, no trailing newline; level 0 log, 1 info,
/// 2 debug, 3 warn, 4 error (unknown levels report as log).
///
/// # Safety (caller contract)
/// `msg` must point at `len` readable bytes for the call (or be
/// null only when `len` is 0). tok-js's console builtin is the
/// only producer.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_console(level: i64, msg: *const u8, len: i64) {
    let level = match level {
        1 => "info",
        2 => "debug",
        3 => "warn",
        4 => "error",
        _ => "log",
    };
    let message = if msg.is_null() || len <= 0 {
        String::new()
    } else {
        // SAFETY: see the caller contract above.
        let bytes = unsafe { core::slice::from_raw_parts(msg, len as usize) };
        String::from_utf8_lossy(bytes).into_owned()
    };
    // No tracing subscriber is installed in any binary, so the
    // tracing mirrors below are no-ops on the box: warn/error
    // lines (incl. _DumpException dumps) must reach stderr
    // directly or on-box diagnosis is blind (2026-12-24).
    if matches!(level, "warn" | "error") {
        eprintln!("[pluto console:{level}] {message}");
    }
    match level {
        "warn" => tracing::warn!(target: "pluto-js:console", "{message}"),
        "error" => tracing::error!(target: "pluto-js:console", "{message}"),
        "debug" => tracing::debug!(target: "pluto-js:console", "{message}"),
        _ => tracing::info!(target: "pluto-js:console", "{message}"),
    }
    CONSOLE_LINES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((level.to_string(), message));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe extern "C" {
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}

/// Live JIT code mappings, freed wholesale on realm reset
/// (`tok_jit_free_all`, called by jsReset): without this every
/// navigation leaks the previous document's mmap'd code pages.
/// Overflow past the cap leaves mappings for process exit,
/// never a crash (the CLI shim mirrors this).
static JIT_CODE: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
const JIT_CODE_CAP: usize = 32768;

fn register_jit_code(ptr: *mut c_void, size: i64) {
    if ptr.is_null() || size <= 0 {
        return;
    }
    let mut guard = JIT_CODE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() < JIT_CODE_CAP {
        guard.push((ptr as usize, ((size + 4095) / 4096 * 4096) as usize));
    }
}

/// Free every JIT code mapping (realm reset). Returns how many
/// mappings were freed. Caller contract: no JIT code is
/// executing or will be called again (jsReset clears the
/// engine's fid/OSR code pointers before/after this).
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_free_all() -> i64 {
    let mappings = std::mem::take(&mut *JIT_CODE.lock().unwrap_or_else(|e| e.into_inner()));
    let freed = mappings.len() as i64;
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    for (ptr, len) in mappings {
        // SAFETY: ptr/len are live tok_jit_alloc mappings
        // registered above; the caller contract says no code
        // in them runs again.
        unsafe { munmap(ptr as *mut c_void, len) };
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    let _ = mappings;
    freed
}

/// Startup snapshot blob (flip blocker 1, 2026-12-16): after
/// engine init + DOM prelude install, tok-js streams realm
/// state through `pluto_snap_write`; realm creation /
/// navigation reset streams it back through `pluto_snap_read`
/// (memcpy restore) instead of reinstalling the prelude.
/// The blob is host-owned and validated before every restore:
/// magic, format version, tok-js build hash (js.tok + prelude
/// + wrapper, from build.rs), payload length, FNV-1a checksum.
/// Any mismatch -> caller logs and falls back to full
/// reset + reinstall, then re-saves. Host state (backends,
/// storage, viewport) is never in the blob.
const SNAP_MAGIC: &[u8; 8] = b"TOKJSNAP";
const SNAP_VERSION: u32 = 1;
const SNAP_HEADER: usize = 40;

fn snap_build_hash() -> u64 {
    option_env!("TOKJS_BUILD_HASH")
        .and_then(|s| u64::from_str_radix(s, 16).ok())
        .unwrap_or(0)
}

fn snap_checksum(bytes: &[u8]) -> u64 {
    // Word-wise FNV-style mix: byte-wise over an ~8 MB blob
    // cost tens of ms in debug builds, eating the snapshot win.
    // Four independent lanes, 32 bytes per iteration: debug
    // iterator overhead per 8-byte chunk otherwise dominates
    // cross-process snapshot load.
    let mut lanes: [u64; 4] = [
        0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64),
        0x8422_2325_cbf2_9ce4,
        0x9ce4_8422_2325_cbf2,
        0x2325_cbf2_9ce4_8422,
    ];
    let mut chunks = bytes.chunks_exact(32);
    for chunk in &mut chunks {
        for (lane, part) in lanes.iter_mut().zip(chunk.chunks_exact(8)) {
            *lane ^= u64::from_le_bytes(part.try_into().unwrap());
            *lane = lane.wrapping_mul(0x0000_0100_0000_01b3);
            *lane = lane.rotate_left(13);
        }
    }
    let mut hash =
        lanes[0] ^ lanes[1].rotate_left(17) ^ lanes[2].rotate_left(34) ^ lanes[3].rotate_left(51);
    for &b in chunks.remainder() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[derive(Default)]
struct SnapState {
    blob: Option<Vec<u8>>,
    /// Checksum/header validated since last save/write. The
    /// blob lives in-process; re-checksumming ~8 MB on every
    /// navigation ate the snapshot win in debug builds.
    validated: bool,
    cursor: usize,
    saves: u64,
    restores: u64,
    fallbacks: u64,
}

static SNAPSHOT: Mutex<SnapState> = Mutex::new(SnapState {
    blob: None,
    validated: false,
    cursor: 0,
    saves: 0,
    restores: 0,
    fallbacks: 0,
});

fn snap_lock() -> std::sync::MutexGuard<'static, SnapState> {
    SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Snapshot counters for proof tests / diagnostics:
/// `(blob_bytes, saves, restores, fallbacks)`.
pub fn snapshot_stats() -> (usize, u64, u64, u64) {
    let s = snap_lock();
    (
        s.blob.as_ref().map_or(0, |b| b.len()),
        s.saves,
        s.restores,
        s.fallbacks,
    )
}

/// Begin a snapshot save: tok-js calls this (via
/// `pluto_snap_clear`) then streams payload chunks.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_snap_clear() -> i64 {
    let mut s = snap_lock();
    s.blob = Some(vec![0u8; SNAP_HEADER]);
    s.validated = false;
    s.cursor = SNAP_HEADER;
    0
}

/// Rewind the read cursor to the payload start.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_snap_rewind() -> i64 {
    snap_lock().cursor = SNAP_HEADER;
    0
}

/// Append one payload chunk during save. Returns bytes
/// written, or -1 on a bad call (null/short).
///
/// # Safety (caller contract)
/// `ptr` must point at `len` readable bytes; tok-js's
/// snapshot table is the only producer.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_snap_write(ptr: *const u8, len: i64) -> i64 {
    if len < 0 || (len > 0 && ptr.is_null()) {
        return -1;
    }
    if len == 0 {
        return 0;
    }
    // SAFETY: see the caller contract above.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len as usize) };
    let mut s = snap_lock();
    match &mut s.blob {
        Some(blob) => {
            blob.extend_from_slice(bytes);
            len
        }
        None => -1,
    }
}

/// Read the next payload chunk during restore. Returns bytes
/// read, or -1 when the blob is missing/short (caller then
/// falls back to full reinstall; realm state is undefined
/// after a partial restore, so validation happens first).
///
/// # Safety (caller contract)
/// `ptr` must point at `len` writable bytes; tok-js's
/// snapshot table is the only consumer.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_snap_read(ptr: *mut u8, len: i64) -> i64 {
    if len < 0 || (len > 0 && ptr.is_null()) {
        return -1;
    }
    if len == 0 {
        return 0;
    }
    let mut s = snap_lock();
    let start = s.cursor;
    let end = start.saturating_add(len as usize);
    match &s.blob {
        Some(blob) if end <= blob.len() => {
            // SAFETY: see the caller contract above; ranges
            // are bounds-checked against the blob.
            unsafe {
                core::ptr::copy_nonoverlapping(blob[start..end].as_ptr(), ptr, len as usize);
            }
            s.cursor = end;
            len
        }
        _ => -1,
    }
}

/// Seal a streamed snapshot: fill the header (magic, version,
/// build hash, payload length, checksum). Returns total blob
/// bytes, or `None` when nothing usable was streamed.
pub fn snapshot_finish_save() -> Option<usize> {
    let mut s = snap_lock();
    let blob = s.blob.as_mut()?;
    if blob.len() <= SNAP_HEADER {
        s.blob = None;
        return None;
    }
    let payload_len = (blob.len() - SNAP_HEADER) as u64;
    let checksum = snap_checksum(&blob[SNAP_HEADER..]);
    blob[0..8].copy_from_slice(SNAP_MAGIC);
    blob[8..12].copy_from_slice(&SNAP_VERSION.to_le_bytes());
    blob[16..24].copy_from_slice(&snap_build_hash().to_le_bytes());
    blob[24..32].copy_from_slice(&payload_len.to_le_bytes());
    blob[32..40].copy_from_slice(&checksum.to_le_bytes());
    let total = blob.len();
    s.validated = true;
    s.saves += 1;
    Some(total)
}

/// Validate the stored snapshot before restore. `Ok(payload
/// bytes)` when magic/version/build-hash/length/checksum all
/// match this build; `Err(reason)` otherwise (including no
/// snapshot yet).
pub fn snapshot_validate() -> Result<usize, String> {
    let mut s = snap_lock();
    if s.validated {
        return Ok(s.blob.as_ref().map_or(0, |b| b.len() - SNAP_HEADER));
    }
    let blob = s.blob.as_ref().ok_or("no snapshot saved")?;
    if blob.len() <= SNAP_HEADER {
        return Err("snapshot too short".into());
    }
    if &blob[0..8] != SNAP_MAGIC {
        return Err("snapshot magic mismatch".into());
    }
    let version = u32::from_le_bytes(blob[8..12].try_into().unwrap());
    if version != SNAP_VERSION {
        return Err(format!("snapshot version {version} != {SNAP_VERSION}"));
    }
    let build = u64::from_le_bytes(blob[16..24].try_into().unwrap());
    if build != snap_build_hash() {
        return Err("snapshot build hash mismatch".into());
    }
    let payload_len = u64::from_le_bytes(blob[24..32].try_into().unwrap()) as usize;
    if payload_len != blob.len() - SNAP_HEADER {
        return Err("snapshot length mismatch".into());
    }
    let checksum = u64::from_le_bytes(blob[32..40].try_into().unwrap());
    if checksum != snap_checksum(&blob[SNAP_HEADER..]) {
        return Err("snapshot checksum mismatch".into());
    }
    s.validated = true;
    Ok(payload_len)
}

/// Record a successful snapshot restore (diagnostics).
pub fn snapshot_note_restore() {
    snap_lock().restores += 1;
}

/// Record a fallback to full reinstall (diagnostics).
pub fn snapshot_note_fallback() {
    snap_lock().fallbacks += 1;
}

/// Cross-process snapshot file (`PLUTO_TOK_SNAPSHOT_FILE`,
/// set by pluto-engine to the profile dir when tok-js is
/// selected): renderer processes are per-tab, so without a
/// file every tab pays full prelude install once. The blob
/// is build-hash validated on load; a stale/corrupt file
/// falls back to install + re-save, never a dead tab.
pub fn snapshot_file_path() -> Option<std::path::PathBuf> {
    std::env::var_os("PLUTO_TOK_SNAPSHOT_FILE").map(std::path::PathBuf::from)
}

/// Why a snapshot file load did not produce a blob.
/// `Missing` is the normal first run (Erin 2026-12-23:
/// `~/.config/pluto/tok-snapshot.bin: No such file` printed
/// as a startup error) — callers stay silent and install +
/// save. `Failed` is a file that exists but is corrupt or
/// unreadable — that one is worth reporting.
#[derive(Debug)]
pub enum SnapshotLoadError {
    Missing,
    Failed(String),
}

impl std::fmt::Display for SnapshotLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SnapshotLoadError::Missing => write!(f, "no snapshot file yet"),
            SnapshotLoadError::Failed(reason) => write!(f, "{reason}"),
        }
    }
}

/// Load + validate the snapshot file into memory.
pub fn snapshot_load_file() -> Result<usize, SnapshotLoadError> {
    let path = snapshot_file_path()
        .ok_or_else(|| SnapshotLoadError::Failed("no snapshot file configured".into()))?;
    snapshot_load_file_from(&path)
}

/// Path-taking half of [`snapshot_load_file`], split out so
/// tests can drive missing-vs-corrupt without mutating env.
fn snapshot_load_file_from(path: &std::path::Path) -> Result<usize, SnapshotLoadError> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            SnapshotLoadError::Missing
        } else {
            SnapshotLoadError::Failed(format!("snapshot file {}: {e}", path.display()))
        }
    })?;
    {
        let mut s = snap_lock();
        s.blob = Some(bytes);
        s.validated = false;
        s.cursor = SNAP_HEADER;
    }
    snapshot_validate().map_err(SnapshotLoadError::Failed)
}

/// Persist the current blob to the snapshot file (atomic
/// tmp + rename; concurrent tab processes race harmlessly —
/// same build hash, same bytes modulo install-time state).
pub fn snapshot_save_file() -> Result<(), String> {
    let path = snapshot_file_path().ok_or("no snapshot file configured")?;
    let bytes = {
        let s = snap_lock();
        s.blob.clone().ok_or("no snapshot to save")?
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("snapshot dir {}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("bin.tmp-{}", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("snapshot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("snapshot rename {}: {e}", path.display()))
}

/// Test hook: flip one payload byte so validation must fail.
#[cfg(any(test, feature = "tok-js"))]
pub fn snapshot_corrupt_for_test() {
    let mut s = snap_lock();
    if let Some(blob) = &mut s.blob {
        if blob.len() > SNAP_HEADER + 16 {
            blob[SNAP_HEADER + 16] ^= 0xff;
        }
        s.validated = false;
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod imp {
    use super::*;
    pub const PROT_READ: i32 = 1;
    pub const PROT_WRITE: i32 = 2;
    pub const PROT_EXEC: i32 = 4;
    pub const MAP_PRIVATE: i32 = 2;
    pub const MAP_ANONYMOUS: i32 = 0x20;
    pub const PAGE: i64 = 4096;

    pub fn page_round(size: i64) -> usize {
        (((size + PAGE - 1) / PAGE) * PAGE) as usize
    }

    pub fn alloc(size: i64, prot: i32) -> *mut c_void {
        if size <= 0 {
            return core::ptr::null_mut();
        }
        // SAFETY: anonymous private mapping, page-rounded length,
        // no file. Failure is reported as NULL, which tok-js checks.
        let ptr = unsafe {
            mmap(
                core::ptr::null_mut(),
                page_round(size),
                prot,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr as isize == -1 {
            core::ptr::null_mut()
        } else {
            ptr
        }
    }
}

/// Allocate `size` bytes for JIT emission: RW, page-rounded.
/// Returns NULL on failure or non-positive size.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_alloc(size: i64) -> *mut c_void {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let ptr = imp::alloc(size, imp::PROT_READ | imp::PROT_WRITE);
        register_jit_code(ptr, size);
        ptr
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = size;
        core::ptr::null_mut() // no JIT on this platform; tok-js stays interpreted
    }
}

/// CLI-parity RWX allocation. Pluto page code must not use this;
/// it exists so a tok-js build that does not call [`tok_jit_seal`]
/// yet can still be linked and benched in the harness.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_alloc_rwx(size: i64) -> *mut c_void {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let ptr = imp::alloc(size, imp::PROT_READ | imp::PROT_WRITE | imp::PROT_EXEC);
        register_jit_code(ptr, size);
        ptr
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = size;
        core::ptr::null_mut()
    }
}

/// Flip an allocation from RW to RX after emission (W^X).
/// Returns 0 on success, -1 on failure.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_seal(ptr: *mut c_void, size: i64) -> i64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if ptr.is_null() || size <= 0 {
            return -1;
        }
        // SAFETY: ptr/size are a live tok_jit_alloc mapping (the
        // caller's contract, same as the C shim's); mprotect only
        // changes its protection to RX.
        let rc = unsafe { mprotect(ptr, imp::page_round(size), imp::PROT_READ | imp::PROT_EXEC) };
        if rc == 0 { 0 } else { -1 }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = (ptr, size);
        -1
    }
}

/// Call JIT code at `func` with an argument array; returns its f64.
///
/// # Safety (caller contract, inherited from the C shim)
/// `func` must point at sealed RX code with the
/// `double (*)(double *)` convention, and `args` must hold as many
/// f64s as that code reads. tok-js's codegen is the only producer.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_call_d(func: *mut c_void, args: *mut f64) -> f64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if func.is_null() {
            return f64::NAN;
        }
        // SAFETY: see the caller contract above.
        let f: unsafe extern "C" fn(*mut f64) -> f64 = unsafe { core::mem::transmute(func) };
        unsafe { f(args) }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = (func, args);
        f64::NAN
    }
}

/// Call JIT code with args + bail block (JIT stage 2 convention:
/// `double (*)(double *, long *)`, bail[0] = 0 ok / 1 guard bailout).
///
/// # Safety (caller contract, inherited from the C shim)
/// Same as [`tok_jit_call_d`], plus `bail` must hold the i64 status
/// block the JIT code writes.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_call2(func: *mut c_void, args: *mut f64, bail: *mut i64) -> f64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if func.is_null() {
            return f64::NAN;
        }
        // SAFETY: see the caller contract above.
        let f: unsafe extern "C" fn(*mut f64, *mut i64) -> f64 =
            unsafe { core::mem::transmute(func) };
        unsafe { f(args, bail) }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = (func, args, bail);
        f64::NAN
    }
}

// Math helpers whose addresses JIT code calls directly. Semantics
// mirror tok-js's jit_shim.c exactly (JS edge cases libm gets wrong).
extern "C" fn tok_math_pow(x: f64, y: f64) -> f64 {
    if y.is_nan() {
        return f64::NAN;
    }
    if (x == 1.0 || x == -1.0) && y.is_infinite() {
        return f64::NAN;
    }
    x.powf(y)
}
extern "C" fn tok_math_round(x: f64) -> f64 {
    // JS Math.round: half toward +Infinity, -0 preserved.
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    let r = if x - f < 0.5 { f } else { f + 1.0 };
    if r == 0.0 && x < 0.0 { -0.0 } else { r }
}
macro_rules! math1 {
    ($name:ident, $m:ident) => {
        extern "C" fn $name(x: f64) -> f64 {
            x.$m()
        }
    };
}
math1!(tok_math_log, ln);
math1!(tok_math_exp, exp);
math1!(tok_math_sin, sin);
math1!(tok_math_cos, cos);
math1!(tok_math_tan, tan);
math1!(tok_math_asin, asin);
math1!(tok_math_acos, acos);
math1!(tok_math_atan, atan);
extern "C" fn tok_math_atan2(y: f64, x: f64) -> f64 {
    y.atan2(x)
}
extern "C" fn tok_math_fmod(x: f64, y: f64) -> f64 {
    x % y
}
extern "C" fn tok_math_hypot(x: f64, y: f64) -> f64 {
    x.hypot(y)
}
math1!(tok_math_log2, log2);
math1!(tok_math_log10, log10);
math1!(tok_math_log1p, ln_1p);
math1!(tok_math_expm1, exp_m1);
extern "C" fn tok_math_cbrt(x: f64) -> f64 {
    // Exact cubes: libm cbrt(27) is 3.0000000000000004, JS
    // wants 3 (mirrors tok_math_cbrt in jit_shim.c).
    let r = x.cbrt();
    let n = tok_math_round(r);
    if n * n * n == x { n } else { r }
}
math1!(tok_math_sinh, sinh);
math1!(tok_math_cosh, cosh);
math1!(tok_math_tanh, tanh);
math1!(tok_math_asinh, asinh);
math1!(tok_math_acosh, acosh);
math1!(tok_math_atanh, atanh);

/// Address of a Math helper for JIT-emitted calls. IDs must match
/// jitCallLibm callers in js.tok (and jit_shim.c): 1 pow, 2 log,
/// 3 exp, 4 sin, 5 cos, 6 tan, 7 asin, 8 acos, 9 atan, 10 atan2,
/// 11 fmod, 12 round, 13 hypot, 14 log2, 15 log10, 16 log1p,
/// 17 expm1, 18 cbrt, 19 sinh, 20 cosh, 21 tanh, 22 asinh,
/// 23 acosh, 24 atanh. Unknown id returns 0 (js.tok's
/// jitMathCode then refuses the intrinsic and the call stays
/// in the interpreter, so a missing id degrades, never traps).
#[unsafe(no_mangle)]
pub extern "C" fn tok_libm_addr(id: i64) -> i64 {
    let p: usize = match id {
        1 => tok_math_pow as *const () as usize,
        2 => tok_math_log as *const () as usize,
        3 => tok_math_exp as *const () as usize,
        4 => tok_math_sin as *const () as usize,
        5 => tok_math_cos as *const () as usize,
        6 => tok_math_tan as *const () as usize,
        7 => tok_math_asin as *const () as usize,
        8 => tok_math_acos as *const () as usize,
        9 => tok_math_atan as *const () as usize,
        10 => tok_math_atan2 as *const () as usize,
        11 => tok_math_fmod as *const () as usize,
        12 => tok_math_round as *const () as usize,
        13 => tok_math_hypot as *const () as usize,
        14 => tok_math_log2 as *const () as usize,
        15 => tok_math_log10 as *const () as usize,
        16 => tok_math_log1p as *const () as usize,
        17 => tok_math_expm1 as *const () as usize,
        18 => tok_math_cbrt as *const () as usize,
        19 => tok_math_sinh as *const () as usize,
        20 => tok_math_cosh as *const () as usize,
        21 => tok_math_tanh as *const () as usize,
        22 => tok_math_asinh as *const () as usize,
        23 => tok_math_acosh as *const () as usize,
        24 => tok_math_atanh as *const () as usize,
        _ => 0,
    };
    p as i64
}

// ---- tok-wasm host trampolines (wasm_jit.tok) ----
// Mirrors tok-js/jit_shim.c: native wasm entry is
// status = fn(ctx, args, results); host events from native
// code forward to the exported Tok dispatch
// (tok_wasm_dispatch: imports, memory.grow, deadline,
// table ops). W^X as the JS JIT: code via tok_jit_alloc/
// seal, linear memories/registry data plain RW mmap.
// The dispatch reference is cfg'd on the tok-js feature so
// feature-off builds (QuickJS only) still link; without
// tok-js nothing calls these symbols.

#[cfg(feature = "tok-js")]
unsafe extern "C" {
    fn tok_wasm_dispatch(
        ctx: i64,
        event: i64,
        index: i64,
        args: i64,
        results: i64,
    ) -> i64;
}

/// Whether the JIT (JS + tok-wasm) can emit for this host.
#[unsafe(no_mangle)]
pub extern "C" fn tok_jit_supported() -> i64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        1
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        0
    }
}

/// Call a sealed tok-wasm function: `status = fn(ctx, args,
/// results)` over canonical i64 slots.
///
/// # Safety (caller contract, inherited from the C shim)
/// `func` must point at sealed RX tok-wasm code; ctx/args/
/// results must hold the slots that code reads/writes.
/// wasm_jit.tok's codegen is the only producer.
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_call(func: i64, ctx: i64, args: i64, results: i64) -> i64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if func == 0 {
            return 12;
        }
        // SAFETY: see the caller contract above.
        let f: unsafe extern "C" fn(i64, i64, i64) -> i64 =
            unsafe { core::mem::transmute(func as usize) };
        unsafe { f(ctx, args, results) }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = (func, ctx, args, results);
        12
    }
}

extern "C" fn tok_wasm_host(ctx: i64, event: i64, index: i64, args: i64, results: i64) -> i64 {
    #[cfg(feature = "tok-js")]
    {
        // SAFETY: ctx/args/results are the live native frame's
        // instance ctx and scratch slots; dispatch validates
        // the instance id and ctx pointer before use.
        unsafe { tok_wasm_dispatch(ctx, event, index, args, results) }
    }
    #[cfg(not(feature = "tok-js"))]
    {
        let _ = (ctx, event, index, args, results);
        12
    }
}

/// Address of the host-event trampoline native tok-wasm
/// code calls (ctx[16]).
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_host_addr() -> i64 {
    tok_wasm_host as *const () as usize as i64
}

/// Allocate RW native memory (linear memory / registry
/// data), page-rounded. NULL on failure.
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_mem_alloc(bytes: i64) -> *mut c_void {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let n = if bytes <= 0 { 4096 } else { bytes };
        imp::alloc(n, imp::PROT_READ | imp::PROT_WRITE)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = bytes;
        core::ptr::null_mut()
    }
}

/// Free a tok_wasm_mem_alloc mapping (same byte count).
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_mem_free(ptr: i64, bytes: i64) -> i64 {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if ptr == 0 {
            return 0;
        }
        let n = if bytes <= 0 { 4096 } else { bytes };
        // SAFETY: ptr/bytes are a live tok_wasm_mem_alloc
        // mapping (caller contract, same as the C shim).
        unsafe { munmap(ptr as *mut c_void, imp::page_round(n)) as i64 }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let _ = (ptr, bytes);
        0
    }
}

/// Host log (tok-wasm deopt lines): host stderr, never the
/// page console, so QuickJS-vs-tok console observables stay
/// identical.
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_log(msg: *const u8, len: i64) {
    if msg.is_null() || len <= 0 {
        return;
    }
    // SAFETY: msg/len are a live Tok byte slice for the call.
    let bytes = unsafe { core::slice::from_raw_parts(msg, len as usize) };
    eprintln!("{}", String::from_utf8_lossy(bytes));
}

/// Linear-memory sync in: JS byte array (packed doubles,
/// one byte value each) -> native memory.
///
/// # Safety (caller contract)
/// dst must hold n writable bytes; src n readable f64s.
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_sync_in(dst: i64, src: *const f64, n: i64) -> i64 {
    if dst == 0 || src.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: see the caller contract above.
    let d = unsafe { core::slice::from_raw_parts_mut(dst as *mut u8, n as usize) };
    let s = unsafe { core::slice::from_raw_parts(src, n as usize) };
    for i in 0..n as usize {
        d[i] = s[i] as u8;
    }
    0
}

/// Linear-memory sync out: native memory -> JS byte array.
///
/// # Safety (caller contract)
/// dst must hold n writable f64s; src n readable bytes.
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_sync_out(dst: *mut f64, src: i64, n: i64) -> i64 {
    if dst.is_null() || src == 0 || n <= 0 {
        return 0;
    }
    // SAFETY: see the caller contract above.
    let d = unsafe { core::slice::from_raw_parts_mut(dst, n as usize) };
    let s = unsafe { core::slice::from_raw_parts(src as *const u8, n as usize) };
    for i in 0..n as usize {
        d[i] = f64::from(s[i]);
    }
    0
}

/// Fill n i64 table entries at dst with v (table.fill/grow).
///
/// # Safety (caller contract)
/// dst must hold n writable i64s.
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_entries_fill(dst: i64, n: i64, v: i64) -> i64 {
    if dst == 0 || n <= 0 {
        return 0;
    }
    // SAFETY: see the caller contract above.
    let d = unsafe { core::slice::from_raw_parts_mut(dst as *mut i64, n as usize) };
    d.fill(v);
    0
}

/// Fill n bytes at dst with v (native byte buffers,
/// __tokBytes op 6 in wasm_jit.tok).
///
/// # Safety (caller contract)
/// dst must hold n writable bytes.
#[unsafe(no_mangle)]
pub extern "C" fn tok_wasm_fill_bytes(dst: i64, n: i64, v: i64) -> i64 {
    if dst == 0 || n <= 0 {
        return 0;
    }
    // SAFETY: see the caller contract above.
    let d = unsafe { core::slice::from_raw_parts_mut(dst as *mut u8, n as usize) };
    d.fill((v & 0xff) as u8);
    0
}

// ---- DOM family 1 host state + pluto_host_* externs (C11) ----

/// Host-owned state behind the tok-js DOM family 1 prelude
/// (`window` / `document` / `location` / `navigator` basics).
/// One realm per process, so one process-wide state, like the
/// console capture above. The production tab host will fill this
/// from its `DomHost` (title / document_url / window_name) and
/// drain `navigations` into `request_navigation`; until that
/// wiring lands, [`TokJsRealm`] exposes it directly for tests
/// and the embedding proof.
///
/// [`TokJsRealm`]: crate::tok_realm::TokJsRealm
#[derive(Debug, Clone, PartialEq)]
pub struct TokDomState {
    /// `document.title` (host `DomHost::title`, "" when none).
    pub title: String,
    /// Whether the document has a `<head>` (`set_title` fails
    /// without one, mirroring the QuickJS binding's TypeError).
    pub has_head: bool,
    /// Document URL (`location.href`, host `document_url`;
    /// `about:blank` when unknown, as in the QuickJS bindings).
    pub url: String,
    /// `navigator.language` (Pluto has no locale plumbing yet;
    /// the QuickJS bindings hard-code `en-US` the same way).
    pub language: String,
    /// `navigator.onLine` (no offline mode yet; always true in
    /// production, settable here so the getter is proven live).
    pub online: bool,
    /// `document.readyState` (`loading` / `interactive` /
    /// `complete`).
    pub ready_state: String,
    /// `window.name` (host `window_name`).
    pub window_name: String,
    /// Recorded navigation requests `(resolved_url, replace)`
    /// from `location.assign/replace/href` setters and `reload`
    /// (a reload records the current URL, like the QuickJS
    /// binding). The shell performs them; the realm never
    /// navigates itself, so `location.href` keeps reading `url`
    /// until the host updates it.
    pub navigations: Vec<(String, bool)>,
    /// Layout viewport width in CSS px (`window.innerWidth`,
    /// `screen.width`, `matchMedia`): the QuickJS tab default
    /// 1024 (worker default viewport), updated by the shell on
    /// resize in production wiring.
    pub viewport_width: f64,
    /// Layout viewport height in CSS px (`window.innerHeight`).
    pub viewport_height: f64,
    /// `window.devicePixelRatio`: page zoom x 1.0 until the
    /// shell's HiDPI scale reaches the worker (QuickJS parity).
    pub device_pixel_ratio: f64,
}

impl Default for TokDomState {
    fn default() -> Self {
        Self {
            title: String::new(),
            has_head: true,
            url: "about:blank".to_string(),
            language: "en-US".to_string(),
            online: true,
            ready_state: "complete".to_string(),
            window_name: String::new(),
            navigations: Vec::new(),
            viewport_width: 1024.0,
            viewport_height: 768.0,
            device_pixel_ratio: 1.0,
        }
    }
}

static DOM_STATE: Mutex<TokDomState> = Mutex::new(TokDomState {
    title: String::new(),
    has_head: true,
    url: String::new(), // empty reads as about:blank; see dom_url
    language: String::new(),
    online: true,
    ready_state: String::new(),
    window_name: String::new(),
    navigations: Vec::new(),
    viewport_width: 1024.0,
    viewport_height: 768.0,
    device_pixel_ratio: 1.0,
});

fn dom_lock() -> std::sync::MutexGuard<'static, TokDomState> {
    DOM_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Snapshot of the DOM family 1 host state (defaults filled in:
/// an untouched state reads as `about:blank` / `en-US` /
/// `complete`, the QuickJS bindings' no-document answers).
pub fn dom_state() -> TokDomState {
    let mut state = dom_lock().clone();
    if state.url.is_empty() {
        state.url = "about:blank".to_string();
    }
    if state.language.is_empty() {
        state.language = "en-US".to_string();
    }
    if state.ready_state.is_empty() {
        state.ready_state = "complete".to_string();
    }
    state
}

/// Replace the DOM family 1 host state (host wiring / tests).
pub fn set_dom_state(state: TokDomState) {
    *dom_lock() = state;
}

/// Reset to the no-document defaults (tests; realm recreate).
pub fn reset_dom_state() {
    *dom_lock() = TokDomState::default();
}

/// Set `window.name` in the family-1 state without touching
/// the rest (deopt routing: a tab returning from QuickJS to
/// tok-js on navigation carries the name the QuickJS document
/// left on the DomHost into the fresh tok realm; the reverse
/// direction reads `dom_state().window_name` and writes it to
/// the host).
pub fn set_window_name(name: &str) {
    dom_lock().window_name = name.to_string();
}

/// Drain recorded navigation requests (each crosses once).
pub fn take_navigations() -> Vec<(String, bool)> {
    std::mem::take(&mut dom_lock().navigations)
}

fn dom_url(state: &TokDomState) -> &str {
    if state.url.is_empty() {
        "about:blank"
    } else {
        &state.url
    }
}

/// Copy `value` into the caller's buffer, returning its full
/// byte length (the engine retries with a bigger buffer when
/// the length exceeds capacity).
///
/// # Safety (caller contract)
/// `buf` must point at `cap` writable bytes (or be null only
/// when `cap` is 0). tok-js's `__tokHost` bridge is the only
/// producer.
unsafe fn copy_out(value: &str, buf: *mut u8, cap: i64) -> i64 {
    let bytes = value.as_bytes();
    if !buf.is_null() && cap > 0 {
        let n = bytes.len().min(cap as usize);
        // SAFETY: see the caller contract above.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n) };
    }
    bytes.len() as i64
}

/// Read a `(ptr, len)` UTF-8 slice argument.
///
/// # Safety (caller contract)
/// `ptr` must point at `len` readable bytes (or be null only
/// when `len` is 0).
unsafe fn read_str<'a>(ptr: *const u8, len: i64) -> &'a str {
    if ptr.is_null() || len <= 0 {
        return "";
    }
    // SAFETY: see the caller contract above.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len as usize) };
    core::str::from_utf8(bytes).unwrap_or("")
}

/// `document.title` getter. See [`copy_out`] for the contract.
/// An installed `DomHost` (stage A) is the source of truth; the
/// family-1 [`TokDomState`] answers when none is installed.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_title(buf: *mut u8, cap: i64) -> i64 {
    let title = with_dom_host(|host| host.title().unwrap_or_default())
        .unwrap_or_else(|| dom_lock().title.clone());
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&title, buf, cap) }
}

/// `document.title` setter: 1 accepted, 0 refused (no head).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_set_title(ptr: *const u8, len: i64) -> i64 {
    // SAFETY: caller contract of read_str.
    let value = unsafe { read_str(ptr, len) }.to_string();
    if let Some(ok) = with_dom_host(|host| host.set_title(&value)) {
        return i64::from(ok);
    }
    let mut state = dom_lock();
    if !state.has_head {
        return 0;
    }
    state.title = value;
    1
}

/// `location.href` / `document.URL` getter. An installed
/// `DomHost`'s `document_url` wins over the family-1 state
/// (navigation recording still goes through [`TokDomState`]
/// until production wiring drains it into the host).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_url(buf: *mut u8, cap: i64) -> i64 {
    let url = with_dom_host(|host| host.document_url())
        .flatten()
        .unwrap_or_else(|| dom_url(&dom_lock()).to_string());
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&url, buf, cap) }
}

/// Navigation request (`location.assign/replace`, `href` and
/// part setters): resolve `input` against the document URL and
/// record it for the shell. 1 recorded, 0 ignored (unparseable
/// input, mirroring `navigate_to` in the QuickJS bindings).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_navigate(ptr: *const u8, len: i64, replace: i64) -> i64 {
    // SAFETY: caller contract of read_str.
    let input = unsafe { read_str(ptr, len) }.to_string();
    let mut state = dom_lock();
    let base = dom_url(&state).to_string();
    let resolved = url::Url::parse(&input)
        .ok()
        .or_else(|| url::Url::parse(&base).ok()?.join(&input).ok())
        .map(|u| u.to_string());
    match resolved {
        Some(url) => {
            state.navigations.push((url, replace != 0));
            1
        }
        None => 0,
    }
}

/// `location.reload()`: record a navigation to the current URL
/// (the shell treats a same-URL request as a reload).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_reload() -> i64 {
    let mut state = dom_lock();
    let url = dom_url(&state).to_string();
    state.navigations.push((url, false));
    1
}

/// `navigator.userAgent`: the same per-origin string the wire
/// sends (`pluto_net::user_agent_for_url` on the document URL),
/// exactly as the QuickJS binding computes it.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_user_agent(buf: *mut u8, cap: i64) -> i64 {
    let url = dom_url(&dom_lock()).to_string();
    let ua = pluto_net::user_agent_for_url(&url);
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(ua, buf, cap) }
}

/// `navigator.language` getter.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_language(buf: *mut u8, cap: i64) -> i64 {
    let state = dom_state();
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&state.language, buf, cap) }
}

/// `navigator.onLine` getter (1 online, 0 offline).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_online() -> i64 {
    i64::from(dom_lock().online)
}

/// `document.readyState` getter.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_ready_state(buf: *mut u8, cap: i64) -> i64 {
    let state = dom_state();
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&state.ready_state, buf, cap) }
}

/// `window.name` getter. Stage 1A: an installed `DomHost`
/// is the source of truth (the QuickJS binding reads it
/// live), so a name the shell recorded for named-target
/// reuse reads back; the family-1 state is the no-host /
/// deopt-carry fallback (a carried name with an empty host
/// name still reads, until a set syncs both).
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_window_name(buf: *mut u8, cap: i64) -> i64 {
    let host_name = with_dom_host(|host| host.window_name());
    let name = match host_name {
        Some(name) if !name.is_empty() => name,
        _ => dom_lock().window_name.clone(),
    };
    // SAFETY: caller contract of copy_out.
    unsafe { copy_out(&name, buf, cap) }
}

/// `window.name` setter: always accepted (1). Stage 1A:
/// writes both the family-1 state (deopt carry) and the
/// installed `DomHost`, so the renderer's
/// `take_pending_window_name` drain forwards it to the
/// shell exactly like the QuickJS binding — before this a
/// tok-js name set never reached the shell.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_set_window_name(ptr: *const u8, len: i64) -> i64 {
    // SAFETY: caller contract of read_str.
    let value = unsafe { read_str(ptr, len) }.to_string();
    dom_lock().window_name = value.clone();
    with_dom_host(|host| host.set_window_name(&value));
    1
}

// ---- DOM stage D: host-owned timer / rAF / idle loop state ----
//
// Mirrors `event_loop::LoopState` (the QuickJS `TabJs` loop):
// one shared id space for setTimeout/setInterval (clearTimeout
// and clearInterval cancel either), requestIdleCallback rides
// the timer wheel as a delay-0 timer re-tagged at fire time,
// rAF callbacks run only at a rendering opportunity (frame due
// + visible), the HTML nesting clamp forces >= 4 ms past five
// nested levels (interval repeats count), and
// `performance.now()` is ms since creation quantized to
// 5-microsecond steps. Callbacks themselves live in the JS
// prelude's Maps (like the QuickJS registry); this state holds
// only ids and instants, no engine values.
//
// Clock: wall-clock (`Instant`) in production. Tests may pin a
// virtual clock (`set_virtual_clock`): `now` then only moves
// when the realm advances it, so timer/rAF ordering and
// timestamps are deterministic with no wall-clock sleeps —
// the QuickJS side has no virtual clock, so differential
// scripts compare ordering/relative properties, and exact
// virtual timestamps are pinned tok-only.

use std::collections::{HashSet, VecDeque};
use std::time::Instant;

/// Frame cadence (60 Hz), as `event_loop::FRAME_INTERVAL`.
pub const TOK_FRAME_INTERVAL_MS: f64 = 16.0;
/// Nesting clamp level / minimum delay (HTML timer model).
const NESTING_CLAMP_LEVEL: u32 = 5;
const MIN_NESTED_TIMER_DELAY_MS: f64 = 4.0;

#[derive(Debug, Clone)]
struct TokTimerEntry {
    id: u64,
    fire_at_ms: f64,
    interval_ms: Option<f64>,
    nesting: u32,
    seq: u64,
}

/// One queued timer/idle task (the `TaskKind::Timer` /
/// `IdleCallback` slice of the QuickJS loop; script/host tasks
/// have no tok-js counterpart yet).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokTimerTask {
    Timer {
        id: u64,
        nesting: u32,
        repeats: bool,
    },
    Idle {
        id: u64,
    },
}

/// Host loop state for the tok-js realm (one realm per process,
/// so process-wide like the DOM state above).
#[derive(Debug)]
pub struct TokLoopState {
    created: Instant,
    virtual_now_ms: Option<f64>,
    timers: Vec<TokTimerEntry>,
    queue: VecDeque<TokTimerTask>,
    idle: HashSet<u64>,
    raf: Vec<u64>,
    next_timer_id: u64,
    next_raf_id: u64,
    next_seq: u64,
    current_nesting: u32,
    next_frame_at_ms: f64,
    visible: bool,
}

impl TokLoopState {
    fn new() -> Self {
        Self {
            created: Instant::now(),
            virtual_now_ms: None,
            timers: Vec::new(),
            queue: VecDeque::new(),
            idle: HashSet::new(),
            raf: Vec::new(),
            next_timer_id: 1,
            next_raf_id: 1,
            next_seq: 0,
            current_nesting: 0,
            next_frame_at_ms: 0.0, // first frame due immediately
            visible: true,
        }
    }

    /// Raw ms since creation (virtual when pinned).
    pub fn now_raw_ms(&self) -> f64 {
        match self.virtual_now_ms {
            Some(v) => v,
            None => self.created.elapsed().as_secs_f64() * 1000.0,
        }
    }

    /// `performance.now()`: quantized to 5 us steps, exactly
    /// `LoopState::now_ms` on the QuickJS side.
    pub fn now_ms(&self) -> f64 {
        let ms = self.now_raw_ms();
        (ms / 0.005).floor() * 0.005
    }

    pub fn is_virtual(&self) -> bool {
        self.virtual_now_ms.is_some()
    }

    /// Pin/unpin the virtual clock. Pinning freezes `now` at
    /// its current value; unpinning re-bases the wall clock so
    /// `now` continues from the virtual value.
    pub fn set_virtual_clock(&mut self, enabled: bool) {
        match (enabled, self.virtual_now_ms) {
            (true, None) => self.virtual_now_ms = Some(self.now_raw_ms()),
            (false, Some(v)) => {
                self.virtual_now_ms = None;
                self.created =
                    Instant::now() - std::time::Duration::from_secs_f64((v.max(0.0)) / 1000.0);
            }
            _ => {}
        }
    }

    /// Move the virtual clock forward to `target_ms` (never
    /// backwards; no-op on the wall clock).
    pub fn advance_virtual_to(&mut self, target_ms: f64) {
        if let Some(v) = self.virtual_now_ms
            && target_ms > v
        {
            self.virtual_now_ms = Some(target_ms);
        }
    }

    /// Schedule a timer/idle callback. `delay_ms` follows
    /// `duration_from_ms` (negative/NaN/infinite -> 0); nesting
    /// is `current_nesting + 1` with the 4 ms clamp past level
    /// 5, as `LoopState::schedule_timer`.
    pub fn schedule_timer(&mut self, delay_ms: f64, interval: bool, idle: bool) -> u64 {
        let mut delay = if delay_ms.is_finite() && delay_ms > 0.0 {
            delay_ms
        } else {
            0.0
        };
        let nesting = self.current_nesting.saturating_add(1);
        if nesting > NESTING_CLAMP_LEVEL && delay < MIN_NESTED_TIMER_DELAY_MS {
            delay = MIN_NESTED_TIMER_DELAY_MS;
        }
        let id = self.next_timer_id;
        self.next_timer_id += 1;
        self.next_seq += 1;
        self.timers.push(TokTimerEntry {
            id,
            fire_at_ms: self.now_raw_ms() + delay,
            interval_ms: if interval { Some(delay) } else { None },
            nesting,
            seq: self.next_seq,
        });
        if idle {
            self.idle.insert(id);
        }
        id
    }

    /// Cancel a timer/interval/idle callback by id (one pool).
    pub fn cancel_timer(&mut self, id: u64) -> bool {
        let before = self.timers.len();
        self.timers.retain(|t| t.id != id);
        self.idle.remove(&id);
        before != self.timers.len()
    }

    pub fn register_raf(&mut self) -> u64 {
        let id = self.next_raf_id;
        self.next_raf_id += 1;
        self.raf.push(id);
        id
    }

    pub fn cancel_raf(&mut self, id: u64) -> bool {
        let before = self.raf.len();
        self.raf.retain(|r| *r != id);
        before != self.raf.len()
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn set_current_nesting(&mut self, nesting: u32) {
        self.current_nesting = nesting;
    }

    /// Move due timers into the task queue in fire-time order,
    /// re-arming intervals before they fire (nesting + 1, clamp
    /// applied) — `LoopState::fire_due_timers`, minus epochs
    /// (no navigation/reset in this realm yet).
    fn fire_due_timers(&mut self) {
        let now = self.now_raw_ms();
        let mut due: Vec<TokTimerEntry> = Vec::new();
        let mut keep: Vec<TokTimerEntry> = Vec::new();
        for entry in self.timers.drain(..) {
            if entry.fire_at_ms <= now {
                due.push(entry);
            } else {
                keep.push(entry);
            }
        }
        self.timers = keep;
        due.sort_by(|a, b| {
            a.fire_at_ms
                .partial_cmp(&b.fire_at_ms)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.seq.cmp(&b.seq))
        });
        for entry in due {
            if let Some(interval) = entry.interval_ms {
                let nesting = entry.nesting.saturating_add(1);
                let mut fire_at = now + interval;
                if nesting > NESTING_CLAMP_LEVEL && fire_at < now + MIN_NESTED_TIMER_DELAY_MS {
                    fire_at = now + MIN_NESTED_TIMER_DELAY_MS;
                }
                self.next_seq += 1;
                self.timers.push(TokTimerEntry {
                    id: entry.id,
                    fire_at_ms: fire_at,
                    interval_ms: Some(interval),
                    nesting,
                    seq: self.next_seq,
                });
            }
            if self.idle.remove(&entry.id) {
                self.queue.push_back(TokTimerTask::Idle { id: entry.id });
            } else {
                self.queue.push_back(TokTimerTask::Timer {
                    id: entry.id,
                    nesting: entry.nesting,
                    repeats: entry.interval_ms.is_some(),
                });
            }
        }
    }

    /// The next timer/idle task, firing due timers first.
    pub fn next_task(&mut self) -> Option<TokTimerTask> {
        self.fire_due_timers();
        self.queue.pop_front()
    }

    /// Idle-callback budget: ms until the next frame, capped
    /// at 50 (`TabJs` idle task handling).
    pub fn idle_time_remaining_ms(&self) -> f64 {
        (self.next_frame_at_ms - self.now_raw_ms()).clamp(0.0, 50.0)
    }

    /// Take one frame's rAF callbacks when a rendering
    /// opportunity is due (visible + frame time reached +
    /// callbacks pending), with the shared frame timestamp.
    /// Callbacks registered while the frame runs wait for the
    /// next frame (`LoopState::take_raf_frame`).
    pub fn take_raf_frame(&mut self) -> Option<(Vec<u64>, f64)> {
        if !self.visible || self.raf.is_empty() {
            return None;
        }
        let now = self.now_raw_ms();
        if now < self.next_frame_at_ms {
            return None;
        }
        let timestamp = self.now_ms();
        let frame = std::mem::take(&mut self.raf);
        self.next_frame_at_ms = now + TOK_FRAME_INTERVAL_MS;
        Some((frame, timestamp))
    }

    /// When the loop should next wake (ms on this clock): the
    /// earliest timer, or the next frame when rAF is pending
    /// and visible.
    pub fn next_wake_ms(&self) -> Option<f64> {
        let mut wake = self
            .timers
            .iter()
            .map(|t| t.fire_at_ms)
            .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if self.visible && !self.raf.is_empty() {
            wake = Some(match wake {
                Some(t) => t.min(self.next_frame_at_ms),
                None => self.next_frame_at_ms,
            });
        }
        wake
    }

    pub fn has_work(&self) -> bool {
        !self.queue.is_empty() || !self.timers.is_empty() || !self.raf.is_empty()
    }

    /// Drop every scheduled timer/idle/rAF callback (test
    /// isolation; the navigation boundary once production
    /// wiring lands). Id counters keep rising, like a fresh
    /// QuickJS realm's would not — ids are opaque to pages.
    pub fn clear_scheduled(&mut self) {
        self.timers.clear();
        self.queue.clear();
        self.idle.clear();
        self.raf.clear();
        self.current_nesting = 0;
    }
}

static LOOP_STATE: Mutex<Option<TokLoopState>> = Mutex::new(None);

fn loop_lock() -> std::sync::MutexGuard<'static, Option<TokLoopState>> {
    LOOP_STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Run `f` against the loop state, creating it on first use
/// (its creation instant is the `performance.now()` origin;
/// the prelude's first `performance.now()` read at install
/// creates it, so the origin is realm creation in practice).
pub fn with_loop_state<R>(f: impl FnOnce(&mut TokLoopState) -> R) -> R {
    let mut guard = loop_lock();
    f(guard.get_or_insert_with(TokLoopState::new))
}

// ---- DOM stage E: fetch/XHR backend queue ----
//
// The tok-js realm reaches the network only through the same
// `FetchBackend` QuickJS uses: `fetch()` / XHR `send()` in the
// prelude cross op 1062 with a JSON request, this state builds
// the identical `FetchRequest` the QuickJS bindings build and
// calls `start_stream_fetch` with a channel sender; the
// backend (pluto-net in production: CSP connect-src, CORS,
// blocker, credentials rules all authoritative there) sends
// `FetchStreamEvent`s back over the channel from any thread,
// and `TokJsRealm`'s pump delivers one event per turn into
// the prelude (`__plutoFetchEvent`), Networking priority ahead
// of timers, exactly the QuickJS loop's shape. The realm
// never decides CORS/CSP itself and never resolves a promise
// inline in the `fetch()` call. Tests install a deterministic
// mock backend (fixed routes, synchronous channel sends, one
// delayed route) through `TokJsRealm::set_fetch_backend` —
// the same trait object shape `TabJs::set_fetch_backend`
// takes, so one mock serves both engines in the differential.
//
// Request JSON (prelude -> host, op 1062):
//   {url, method, headers: [[name, value], ...],
//    bodyB64: string|null, mode, credentials}
// Event JSON (host -> prelude, via the realm pump):
//   {kind: "headers", id, status, statusText,
//    headers: [[name, value], ...], responseType}
//   {kind: "chunk", id, bytesB64}
//   {kind: "done", id}
//   {kind: "error", id, error}  // FetchError Display text,
//                               // the QuickJS TypeError message
// Bodies cross base64: the ABI is UTF-8 strings, bodies are
// bytes (binary routes must survive intact).

use std::sync::{Arc, mpsc};

use crate::bindings::fetch::{FetchBackend, FetchRequest, FetchStreamEvent};
use crate::bindings::storage::{
    MemoryStorageBackend, StorageBackend, StorageError, StorageKey, StorageKind,
};

/// Process-wide fetch state (one realm per process, like the
/// DOM host above): the installed backend, the stream-event
/// channel both engines' backends speak, ids, and the
/// in-flight set the pump's idle check reads.
struct TokFetchState {
    backend: Option<Arc<dyn FetchBackend>>,
    tx: mpsc::Sender<FetchStreamEvent>,
    rx: mpsc::Receiver<FetchStreamEvent>,
    /// Events received from the channel but not yet delivered
    /// to the prelude (one per turn).
    queue: VecDeque<FetchStreamEvent>,
    next_id: u64,
    pending: HashSet<u64>,
}

static FETCH_STATE: Mutex<Option<TokFetchState>> = Mutex::new(None);

fn with_fetch_state<R>(f: impl FnOnce(&mut TokFetchState) -> R) -> R {
    let mut guard = FETCH_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(|| {
        let (tx, rx) = mpsc::channel();
        TokFetchState {
            backend: None,
            tx,
            rx,
            queue: VecDeque::new(),
            next_id: 1,
            pending: HashSet::new(),
        }
    });
    f(state)
}

/// Install the fetch backend (`TokJsRealm::set_fetch_backend`):
/// the same `Arc<dyn FetchBackend>` `TabJs` takes, so
/// production installs the identical pluto-net backend (CSP /
/// CORS / blocker gates included) and tests install a mock.
/// Returns the previously installed backend. In-flight
/// fetches keep their channel; their events still deliver.
pub fn set_fetch_backend(backend: Arc<dyn FetchBackend>) -> Option<Arc<dyn FetchBackend>> {
    with_fetch_state(|state| state.backend.replace(backend))
}

/// Remove the fetch backend: `fetch()` then rejects with
/// `TypeError: fetch: no fetch backend installed` and XHR
/// fails with an `error` event, the QuickJS no-backend
/// answers.
pub fn clear_fetch_backend() -> Option<Arc<dyn FetchBackend>> {
    with_fetch_state(|state| state.backend.take())
}

/// The document origin the fetch backend tracks (storage
/// keying reads it, like the QuickJS bindings; `None` = no
/// backend / no origin tracked).
pub fn fetch_document_origin() -> Option<pluto_ipc::Origin> {
    with_fetch_state(|state| {
        state
            .backend
            .as_ref()
            .and_then(|backend| backend.document_origin())
    })
}

/// The installed fetch backend, for the worker parent
/// RPC host (`tok_worker`): dedicated-worker fetches and
/// script loads execute on the tab backend exactly like
/// page fetches (CSP/CORS gates included).
#[cfg(feature = "tok-js")]
pub(crate) fn installed_fetch_backend() -> Option<Arc<dyn FetchBackend>> {
    with_fetch_state(|state| state.backend.clone())
}

/// Op 1062: start one fetch/XHR request from its JSON shape.
/// Returns the pending id (> 0), or 0 when no backend is
/// installed (the prelude rejects/fails exactly like QuickJS)
/// or the JSON is malformed (prelude bug; never a crash).
fn fetch_start(request_json: &str) -> i64 {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(request_json) else {
        return 0;
    };
    let text = |name: &str| {
        value
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let headers: Vec<(String, String)> = value
        .get("headers")
        .and_then(|v| v.as_array())
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|pair| {
                    let pair = pair.as_array()?;
                    Some((
                        pair.first()?.as_str()?.to_string(),
                        pair.get(1)?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let body = value
        .get("bodyB64")
        .and_then(|v| v.as_str())
        .and_then(|b64| {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.decode(b64).ok()
        });
    let mode = match text("mode").as_str() {
        "navigate" => pluto_ipc::RequestMode::Navigate,
        "same-origin" => pluto_ipc::RequestMode::SameOrigin,
        "no-cors" => pluto_ipc::RequestMode::NoCors,
        _ => pluto_ipc::RequestMode::Cors,
    };
    let credentials = match text("credentials").as_str() {
        "omit" => pluto_ipc::CredentialsMode::Omit,
        "include" => pluto_ipc::CredentialsMode::Include,
        _ => pluto_ipc::CredentialsMode::SameOrigin,
    };
    with_fetch_state(|state| {
        let Some(backend) = state.backend.clone() else {
            return 0;
        };
        let id = state.next_id;
        state.next_id += 1;
        state.pending.insert(id);
        let request = FetchRequest {
            id,
            url: text("url"),
            method: text("method"),
            headers,
            body,
            mode,
            credentials,
        };
        // The backend owns delivery from here (any thread);
        // events land in the channel for the realm pump. A
        // panicking backend must not unwind across the C ABI.
        let tx = state.tx.clone();
        let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            backend.start_stream_fetch(request, tx);
        }));
        if started.is_err() {
            state.pending.remove(&id);
            return 0;
        }
        id as i64
    })
}

/// Op 1063: cancel an in-flight fetch (AbortSignal / XHR
/// abort / timeout / re-open). Best effort like QuickJS: the
/// backend is told, the pending entry drops, and a late event
/// for the id finds no prelude entry and is ignored.
fn fetch_cancel(id: u64) -> bool {
    with_fetch_state(|state| {
        let was_pending = state.pending.remove(&id);
        if let Some(backend) = &state.backend {
            backend.cancel_fetch(id);
        }
        was_pending
    })
}

/// True while any fetch/XHR is in flight (the pump's
/// `has_pending_work` slice; QuickJS counts pending fetches
/// and XHR send flags the same way).
pub fn has_pending_fetch() -> bool {
    with_fetch_state(|state| !state.pending.is_empty() || !state.queue.is_empty())
}

/// Take the next stream event for delivery (queued first,
/// then the channel, non-blocking). Terminal events
/// (`Done`/`Error`) drop the pending entry. One event per
/// turn is the caller's policy (Networking task shape).
pub fn next_fetch_event() -> Option<FetchStreamEvent> {
    with_fetch_state(|state| {
        while let Ok(event) = state.rx.try_recv() {
            state.queue.push_back(event);
        }
        // Skip events for fetches the current realm did not
        // start (previous document, cancelled): ids are never
        // reused within the process, so pending membership is
        // the exact filter.
        let event = loop {
            let event = state.queue.pop_front()?;
            if state.pending.contains(&event.fetch_id()) {
                break event;
            }
        };
        if matches!(
            event,
            FetchStreamEvent::Done { .. } | FetchStreamEvent::Error { .. }
        ) {
            state.pending.remove(&event.fetch_id());
        }
        Some(event)
    })
}

/// Block up to `timeout` for the next stream event (the
/// pump's idle wait when only network work remains; the
/// network is wall-clock even on the virtual timer clock).
/// Returns true when an event is queued for the next turn.
pub fn wait_fetch_event(timeout: std::time::Duration) -> bool {
    with_fetch_state(|state| {
        if !state.queue.is_empty() {
            return true;
        }
        match state.rx.recv_timeout(timeout) {
            Ok(event) => {
                state.queue.push_back(event);
                true
            }
            Err(_) => false,
        }
    })
}

/// One stream event as the JSON the prelude's
/// `__plutoFetchEvent` consumes (shape in the section docs).
pub fn fetch_event_json(event: &FetchStreamEvent) -> String {
    use base64::Engine as _;
    let value = match event {
        FetchStreamEvent::Headers {
            id,
            status,
            status_text,
            headers,
            response_type,
        } => serde_json::json!({
            "kind": "headers",
            "id": id,
            "status": status,
            "statusText": status_text,
            "headers": headers,
            "responseType": response_type.as_str(),
        }),
        FetchStreamEvent::Chunk { id, bytes } => serde_json::json!({
            "kind": "chunk",
            "id": id,
            "bytesB64": base64::engine::general_purpose::STANDARD.encode(bytes),
        }),
        FetchStreamEvent::Done { id } => serde_json::json!({
            "kind": "done",
            "id": id,
        }),
        FetchStreamEvent::Error { id, error } => serde_json::json!({
            "kind": "error",
            "id": id,
            "error": error.to_string(),
        }),
    };
    value.to_string()
}

// ---- DOM stage F: storage / cookie / history ----
//
// Storage rides the same `StorageBackend` trait QuickJS uses
// (partitioned by (top-level site, origin), 5 MiB quota),
// keyed by the fetch backend's document origin exactly like
// `bindings::storage::storage_key`: no origin / opaque origin
// is a SecurityError for every operation except `length`
// (which reads 0). The default backend is
// `MemoryStorageBackend::default_for_realm()` (local shared
// process-wide, session per realm), created once;
// `reset_storage` mirrors a navigation (fresh session bucket,
// local survives). Production installs the profile-backed
// backend via `TokJsRealm::set_storage_backend` (owed).
// Same-realm writes fire NO `storage` event (QuickJS parity:
// cross-tab events arrive through the backend's
// `drain_storage_events`, which the shell pump delivers —
// production wiring owed, `dispatch_host_event` with the
// storage shape is the entry point meanwhile).
//
// History mirrors `bindings::history`: realm-mirrored
// length/index/state-JSON (shell `HistorySync` authoritative
// in production), push/replace resolve against the effective
// base URL with same-origin SecurityErrors, update the host
// document URL at once, and record the request on the host;
// back/forward/go record a traversal request (the shell
// navigates and fires popstate after the commit —
// `TokJsRealm::dispatch_popstate` is that entry point).

static STORAGE_BACKEND: Mutex<Option<Arc<dyn StorageBackend>>> = Mutex::new(None);

fn storage_backend() -> Arc<dyn StorageBackend> {
    let mut guard = STORAGE_BACKEND.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(guard.get_or_insert_with(|| Arc::new(MemoryStorageBackend::default_for_realm())))
}

/// Install the storage backend (`TokJsRealm::set_storage_backend`):
/// the same `Arc<dyn StorageBackend>` `TabJs` takes.
pub fn set_storage_backend(backend: Arc<dyn StorageBackend>) -> Option<Arc<dyn StorageBackend>> {
    STORAGE_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(backend)
}

/// Back to the in-memory default backend (fresh session
/// bucket; the shared local map survives, like a navigation).
pub fn reset_storage() {
    *STORAGE_BACKEND.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(Arc::new(MemoryStorageBackend::default_for_realm()));
}

/// Op 1064: one storage operation. `kind` is `local` or
/// `session`; the JSON request is `{action, name?, value?,
/// index?}` with action get/set/remove/clear/key/length/keys.
/// The JSON answer is `{value}` or `{error, message}` (the
/// DOMException name/message the prelude throws).
fn storage_op(kind: &str, request_json: &str) -> String {
    let kind = if kind == "session" {
        StorageKind::Session
    } else {
        StorageKind::Local
    };
    let Ok(request) = serde_json::from_str::<serde_json::Value>(request_json) else {
        return serde_json::json!({ "value": null }).to_string();
    };
    let action = request
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    // The QuickJS keying: document origin from the fetch
    // backend; missing/opaque is a SecurityError (length: 0).
    let key = match fetch_document_origin() {
        Some(origin) if !origin.is_opaque() => StorageKey::for_document(&origin),
        _ => {
            if action == "length" {
                return serde_json::json!({ "value": 0 }).to_string();
            }
            return serde_json::json!({
                "error": "SecurityError",
                "message": "storage is unavailable for an opaque origin",
            })
            .to_string();
        }
    };
    let backend = storage_backend();
    let name = request
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let answer = match action {
        "get" => match backend.get_item(kind, &key, name) {
            Ok(value) => serde_json::json!({ "value": value }),
            Err(e) => storage_error_json(e),
        },
        "set" => {
            let value = request
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            match backend.set_item(kind, &key, name, value) {
                Ok(()) => serde_json::json!({ "value": true }),
                Err(e) => storage_error_json(e),
            }
        }
        "remove" => {
            backend.remove_item(kind, &key, name);
            serde_json::json!({ "value": true })
        }
        "clear" => {
            backend.clear(kind, &key);
            serde_json::json!({ "value": true })
        }
        "key" => {
            let index = request.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            serde_json::json!({ "value": backend.key(kind, &key, index) })
        }
        "length" => serde_json::json!({ "value": backend.len(kind, &key) }),
        // Named-property access / ownKeys support: every key
        // name in insertion order (the backend's key(i) walk).
        "keys" => {
            let keys: Vec<Option<String>> = (0..backend.len(kind, &key))
                .map(|i| backend.key(kind, &key, i))
                .collect();
            serde_json::json!({ "value": keys })
        }
        _ => serde_json::json!({ "value": null }),
    };
    answer.to_string()
}

fn storage_error_json(error: StorageError) -> serde_json::Value {
    match error {
        StorageError::QuotaExceeded => serde_json::json!({
            "error": "QuotaExceededError",
            "message": "storage quota exceeded (5 MiB per origin)",
        }),
        StorageError::SecurityError => serde_json::json!({
            "error": "SecurityError",
            "message": "storage is unavailable for an opaque origin",
        }),
    }
}

/// Realm-mirrored session history (the QuickJS
/// `BindingState` history fields + recorded requests).
#[derive(Debug, Clone)]
pub struct TokHistoryState {
    /// `history.length` (shell-mirrored; local pushState
    /// bookkeeping until the shell re-syncs).
    pub length: usize,
    /// Current entry index (pushState truncates forward
    /// entries: length = index + 2).
    pub index: usize,
    /// Current entry state JSON (`None` = no state).
    pub state_json: Option<String>,
    /// Recorded `back`/`forward`/`go` deltas for the shell.
    pub traversals: Vec<i32>,
}

impl Default for TokHistoryState {
    fn default() -> Self {
        Self {
            length: 1,
            index: 0,
            state_json: None,
            traversals: Vec::new(),
        }
    }
}

static HISTORY_STATE: Mutex<Option<TokHistoryState>> = Mutex::new(None);

fn with_history_state<R>(f: impl FnOnce(&mut TokHistoryState) -> R) -> R {
    let mut guard = HISTORY_STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(TokHistoryState::default))
}

/// Snapshot of the mirrored history state.
pub fn history_state() -> TokHistoryState {
    with_history_state(|state| state.clone())
}

/// Mirror the shell's session-history length/index
/// (`TabJs::set_history_length`).
pub fn set_history_length(length: usize, index: usize) {
    with_history_state(|state| {
        state.length = length;
        state.index = index;
    });
}

/// Set the current entry's state JSON (traversal commit;
/// `TabJs::set_history_state`).
pub fn set_history_state_json(state_json: Option<String>) {
    with_history_state(|state| state.state_json = state_json);
}

/// Drain recorded traversal requests (each crosses once).
pub fn take_history_traversals() -> Vec<i32> {
    with_history_state(|state| std::mem::take(&mut state.traversals))
}

/// Reset history to the fresh-document mirror (tests;
/// navigation boundary in production wiring).
pub fn reset_history() {
    with_history_state(|state| *state = TokHistoryState::default());
}

/// Op 1067: `{length, stateJson}` for `history.length/state`.
fn history_info() -> String {
    with_history_state(|state| {
        serde_json::json!({
            "length": state.length,
            "stateJson": state.state_json,
        })
        .to_string()
    })
}

/// Op 1068: pushState/replaceState. Request JSON
/// `{replace, url: string|null, stateJson: string|null}`
/// (state already JSON-serialised by the prelude, the QuickJS
/// subset). Answer `{ok: true}` or `{error, message}` with
/// the exact `bindings::history` shapes: no host is a
/// TypeError, unparseable/cross-origin a SecurityError.
fn history_push_replace(request_json: &str) -> String {
    let error = |name: &str, message: &str| {
        serde_json::json!({ "error": name, "message": message }).to_string()
    };
    let Ok(request) = serde_json::from_str::<serde_json::Value>(request_json) else {
        return error("TypeError", "history: malformed request");
    };
    if !has_dom_host() {
        return error("TypeError", "no document attached to this tab");
    }
    let replace = request
        .get("replace")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let url_input = request.get("url").and_then(|v| v.as_str());
    let state_json = request
        .get("stateJson")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    // Resolve + same-origin check against the host's URLs,
    // exactly `history_push_replace` in bindings/history.rs.
    let resolved = with_dom_host(|host| {
        let current = host
            .document_url()
            .unwrap_or_else(|| "about:blank".to_string());
        let effective = host
            .effective_base_url()
            .unwrap_or_else(|| "about:blank".to_string());
        let target = match url_input {
            Some(input) => {
                let base = url::Url::parse(&effective)
                    .map_err(|_| "history: current URL is not parseable".to_string())?;
                base.join(input)
                    .map_err(|_| "history: the URL could not be resolved".to_string())?
            }
            None => url::Url::parse(&current)
                .map_err(|_| "history: current URL is not parseable".to_string())?,
        };
        let current_url = url::Url::parse(&current)
            .map_err(|_| "history: current URL is not parseable".to_string())?;
        if target.origin() != current_url.origin() {
            return Err("history: a cross-origin URL cannot be pushed".to_string());
        }
        Ok(target.to_string())
    });
    let target = match resolved {
        Some(Ok(target)) => target,
        Some(Err(message)) => return error("SecurityError", &message),
        None => return error("TypeError", "no document attached to this tab"),
    };
    with_history_state(|state| {
        state.state_json = state_json.clone();
        if !replace {
            state.length = state.index + 2;
            state.index += 1;
        }
    });
    // The host updates its document URL (location.href reads
    // the new URL at once) and records the push/replace for
    // the shell; TokDomState stays in sync for the no-host
    // fallback.
    with_dom_host(|host| {
        host.set_document_url(&target);
        if replace {
            host.request_history_replace(&target, state_json.as_deref());
        } else {
            host.request_history_push(&target, state_json.as_deref());
        }
    });
    dom_lock().url = target;
    serde_json::json!({ "ok": true }).to_string()
}

/// Op 1070: resolve `input` against the document's effective
/// base URL (`bindings::dom::resolve_url`): the absolute URL,
/// or the input unchanged when it cannot be resolved (no
/// host / no base / unparseable). XHR `open()` is the caller.
fn resolve_url(input: &str) -> String {
    let base = with_dom_host(|host| host.effective_base_url())
        .flatten()
        .unwrap_or_default();
    if base.is_empty() {
        return input.to_string();
    }
    match url::Url::parse(&base) {
        Ok(base_url) => match base_url.join(input) {
            Ok(joined) => joined.to_string(),
            Err(_) => input.to_string(),
        },
        Err(_) => input.to_string(),
    }
}

/// Op 1069: back/forward/go — record the traversal for the
/// shell and forward it to the host (QuickJS: no host is a
/// silent no-op; the recording still happens here so tests
/// and production wiring can drain it).
fn history_traversal(delta: i32) -> i64 {
    with_history_state(|state| state.traversals.push(delta));
    with_dom_host(|host| host.request_history_traversal(delta));
    1
}

// ---- DOM stage L: blob/text-encoding/streams/websocket/
// eventsource + URL/misc globals (ops 1079-1083) ----
//
// Most of stage L is prelude JS (part 6): Blob/File/FileReader,
// streams, EventSource (over the stage-E fetch backend, the
// QuickJS eventsource.rs shape), atob/btoa, structuredClone and
// the navigator/document/window extras are realm state. The
// host ops are only where Rust owns the truth QuickJS uses:
//   1079 url_op(b=kind, c=JSON) S JSON -- the `url` crate
//        parse/setters behind bindings/dom.rs install_url
//        (href stored verbatim on href-set, parts read from a
//        fresh parse, component setters mutate + reserialise)
//   1080 text_decode_op(b=kind, c=JSON) S JSON -- encoding_rs
//        decoders, the bindings/text_encoding.rs state machine
//        (labels, fatal, ignoreBOM, streaming state by id)
//   1081 random_op(b=byteCount) S base64 -- /dev/urandom, the
//        bindings/dom.rs install_crypto entropy source
//   1082 ws_op(b=kind, c=JSON) S JSON -- the SAME
//        WebSocketBackend trait QuickJS bindings/websocket.rs
//        drives (pluto-net/broker pump in production, owed
//        wiring; a deterministic mock in tests). Events queue
//        on a channel and TokJsRealm delivers one per turn
//        (Networking priority, like fetch).
//   1083 misc_op(b=kind) S -- realm facts with no DomHost:
//        "cores" (navigator.hardwareConcurrency, the api178
//        __pluto_cores stamp), "documentUrl" /
//        "effectiveBaseUrl" (WS/ES resolution + blob: origin).

/// One URL's parts as the prelude consumes them. `href` is the
/// stored text (verbatim after an href-set, reserialised after
/// a component set -- the QuickJS UrlEntry shape); the rest
/// read from a fresh parse, exactly like `url_part`.
fn url_parts_json(href: &str) -> serde_json::Value {
    let Ok(url) = url::Url::parse(href) else {
        return serde_json::json!({ "ok": false });
    };
    let host = url
        .host_str()
        .map(|h| match url.port() {
            Some(p) => format!("{h}:{p}"),
            None => h.to_string(),
        })
        .unwrap_or_default();
    serde_json::json!({
        "ok": true,
        "href": href,
        "protocol": format!("{}:", url.scheme()),
        "host": host,
        "hostname": url.host_str().unwrap_or_default(),
        "port": url.port().map(|p| p.to_string()).unwrap_or_default(),
        "pathname": url.path(),
        "search": url.query().map(|q| format!("?{q}")).unwrap_or_default(),
        "hash": url.fragment().map(|f| format!("#{f}")).unwrap_or_default(),
        "origin": url.origin().ascii_serialization(),
        "username": url.username(),
        "password": url.password().unwrap_or_default(),
        "query": url.query().unwrap_or_default(),
        "queryPairs": url.query_pairs().into_owned().collect::<Vec<_>>(),
    })
}

/// Op 1079. Kinds: "parse" {input, base|null} (base resolution
/// is the url crate join, the QuickJS factory shape; an
/// unparseable input is {ok:false} and the prelude throws
/// TypeError("Invalid URL")), "set" {href, prop, value}
/// (component setters mirror with_url in dom.rs, invalid
/// values ignored; href-set stores verbatim when parseable).
fn url_op(kind: &str, request_json: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(request_json) else {
        return "{\"ok\":false}".to_string();
    };
    let text = |name: &str| {
        value
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let answer = match kind {
        "parse" => {
            let input = text("input");
            let parsed = url::Url::parse(&input).ok().or_else(|| {
                let base = value.get("base").and_then(|v| v.as_str())?;
                url::Url::parse(base).ok()?.join(&input).ok()
            });
            match parsed {
                Some(url) => url_parts_json(url.as_str()),
                None => serde_json::json!({ "ok": false }),
            }
        }
        "set" => {
            let href = text("href");
            let prop = text("prop");
            let v = text("value");
            if prop == "href" {
                if url::Url::parse(&v).is_ok() {
                    url_parts_json(&v)
                } else {
                    url_parts_json(&href)
                }
            } else if let Ok(mut url) = url::Url::parse(&href) {
                match prop.as_str() {
                    "protocol" => {
                        let _ = url.set_scheme(v.trim_end_matches(':'));
                    }
                    "host" | "hostname" => {
                        let _ = url.set_host(Some(&v));
                    }
                    "port" => {
                        let _ = url.set_port(if v.is_empty() {
                            None
                        } else {
                            v.parse::<u16>().ok()
                        });
                    }
                    "pathname" => url.set_path(&v),
                    "search" => url.set_query(if v.is_empty() {
                        None
                    } else {
                        Some(v.strip_prefix('?').unwrap_or(&v))
                    }),
                    "hash" => url.set_fragment(if v.is_empty() {
                        None
                    } else {
                        Some(v.strip_prefix('#').unwrap_or(&v))
                    }),
                    _ => {}
                }
                url_parts_json(url.as_str())
            } else {
                serde_json::json!({ "ok": false })
            }
        }
        _ => serde_json::json!({ "ok": false }),
    };
    answer.to_string()
}

/// One live TextDecoder (bindings/text_encoding.rs
/// DecoderState, same fields): encoding + options + the
/// streaming decoder kept across {stream:true} calls.
struct TokDecoderState {
    encoding: &'static encoding_rs::Encoding,
    fatal: bool,
    ignore_bom: bool,
    decoder: Option<encoding_rs::Decoder>,
}

static TEXT_DECODERS: Mutex<Option<(u64, std::collections::HashMap<u64, TokDecoderState>)>> =
    Mutex::new(None);

/// Op 1080. Kinds: "new" {label, fatal, ignoreBOM} ->
/// {ok,id,name} | {ok:false,name,message} (RangeError for
/// unknown/replacement labels, the text_encoding.rs shapes);
/// "decode" {id, bytesB64, stream} -> {ok,text} | error.
/// State resets after a non-streaming call and on fatal
/// error, exactly like op_decode there.
fn text_decode_op(kind: &str, request_json: &str) -> String {
    use encoding_rs::{CoderResult, REPLACEMENT};
    let Ok(value) = serde_json::from_str::<serde_json::Value>(request_json) else {
        return "{\"ok\":false,\"name\":\"TypeError\",\"message\":\"bad request\"}".to_string();
    };
    let flag = |name: &str| value.get(name).and_then(|v| v.as_bool()).unwrap_or(false);
    let mut guard = TEXT_DECODERS.lock().unwrap_or_else(|e| e.into_inner());
    let (next_id, store) = guard.get_or_insert_with(|| (1, std::collections::HashMap::new()));
    let answer = match kind {
        "new" => {
            let label = value
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            match encoding_rs::Encoding::for_label(label.as_bytes()) {
                Some(encoding) if encoding != REPLACEMENT => {
                    let id = *next_id;
                    *next_id += 1;
                    store.insert(
                        id,
                        TokDecoderState {
                            encoding,
                            fatal: flag("fatal"),
                            ignore_bom: flag("ignoreBOM"),
                            decoder: None,
                        },
                    );
                    serde_json::json!({
                        "ok": true, "id": id,
                        "name": encoding.name().to_ascii_lowercase(),
                    })
                }
                _ => serde_json::json!({
                    "ok": false, "name": "RangeError",
                    "message": format!(
                        "The encoding label provided ('{label}') is invalid."
                    ),
                }),
            }
        }
        "decode" => {
            let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let bytes = value
                .get("bytesB64")
                .and_then(|v| v.as_str())
                .and_then(|b64| {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.decode(b64).ok()
                })
                .unwrap_or_default();
            let stream = flag("stream");
            match store.get_mut(&id) {
                None => serde_json::json!({
                    "ok": false, "name": "TypeError",
                    "message": "argument is not a TextDecoder",
                }),
                Some(state) => {
                    let mut decoder = state.decoder.take().unwrap_or_else(|| {
                        if state.ignore_bom {
                            state.encoding.new_decoder_without_bom_handling()
                        } else {
                            state.encoding.new_decoder_with_bom_removal()
                        }
                    });
                    let mut out = String::new();
                    if let Some(capacity) = decoder.max_utf8_buffer_length(bytes.len()) {
                        out.reserve(capacity);
                    }
                    let mut rest: &[u8] = &bytes;
                    let mut had_errors = false;
                    loop {
                        let (result, read, errors) =
                            decoder.decode_to_string(rest, &mut out, !stream);
                        had_errors |= errors;
                        rest = &rest[read..];
                        match result {
                            CoderResult::InputEmpty => break,
                            CoderResult::OutputFull => {
                                out.reserve(rest.len().max(64));
                            }
                        }
                    }
                    if state.fatal && had_errors {
                        // State resets on a fatal error (the
                        // taken decoder drops here).
                        serde_json::json!({
                            "ok": false, "name": "TypeError",
                            "message":
                                "The encoded data was not valid for the encoding.",
                        })
                    } else {
                        if stream {
                            state.decoder = Some(decoder);
                        }
                        serde_json::json!({ "ok": true, "text": out })
                    }
                }
            }
        }
        _ => serde_json::json!({
            "ok": false, "name": "TypeError",
            "message": format!("unsupported text-encoding operation: {kind}"),
        }),
    };
    answer.to_string()
}

/// Op 1081: `n` OS-random bytes, base64 ("" on RNG failure;
/// the prelude throws the install_crypto TypeError shape).
fn random_op(count: &str) -> String {
    use base64::Engine as _;
    let n = count.parse::<usize>().unwrap_or(0).min(65_536);
    let mut buf = vec![0u8; n];
    // getrandom(2), not /dev/urandom: sandboxed realms
    // (renderer chroot, tok worker child) have no /dev.
    match crate::bindings::subtle::os_random_bytes(&mut buf) {
        Ok(()) => base64::engine::general_purpose::STANDARD.encode(&buf),
        Err(_) => String::new(),
    }
}

/// Process-wide WebSocket state (stage L): the installed
/// backend (the same trait object TabJs takes), the event
/// channel both engines' backends speak, queued events.
struct TokWsState {
    backend: Option<Arc<dyn crate::bindings::websocket::WebSocketBackend>>,
    tx: mpsc::Sender<crate::bindings::websocket::WsEvent>,
    rx: mpsc::Receiver<crate::bindings::websocket::WsEvent>,
    queue: VecDeque<crate::bindings::websocket::WsEvent>,
    next_id: u64,
}

static WS_STATE: Mutex<Option<TokWsState>> = Mutex::new(None);

fn with_ws_state<R>(f: impl FnOnce(&mut TokWsState) -> R) -> R {
    let mut guard = WS_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(|| {
        let (tx, rx) = mpsc::channel();
        TokWsState {
            backend: None,
            tx,
            rx,
            queue: VecDeque::new(),
            next_id: 1,
        }
    });
    f(state)
}

/// Install the WebSocket backend (`TokJsRealm::
/// set_websocket_backend`): the same `Arc<dyn
/// WebSocketBackend>` `TabJs::set_websocket_backend` takes,
/// so production installs the identical browser-side pump
/// (tungstenite in pluto-browser, wiring owed) and tests a
/// deterministic mock. Returns the previous backend.
pub fn set_websocket_backend(
    backend: Arc<dyn crate::bindings::websocket::WebSocketBackend>,
) -> Option<Arc<dyn crate::bindings::websocket::WebSocketBackend>> {
    with_ws_state(|state| state.backend.replace(backend))
}

/// Remove the WebSocket backend: `new WebSocket()` then
/// throws `TypeError: WebSocket: no WebSocket backend
/// attached`, the QuickJS no-backend answer.
pub fn clear_websocket_backend() -> Option<Arc<dyn crate::bindings::websocket::WebSocketBackend>> {
    with_ws_state(|state| state.backend.take())
}

/// True while a WebSocket event is queued for delivery (the
/// pump's pending-work slice; an open-but-quiet socket is
/// not work, exactly like QuickJS has_pending_work).
pub fn has_pending_ws() -> bool {
    with_ws_state(|state| {
        while let Ok(event) = state.rx.try_recv() {
            state.queue.push_back(event);
        }
        !state.queue.is_empty()
    })
}

/// Take the next WebSocket event for delivery (queued first,
/// then the channel, non-blocking; one per turn is the
/// caller's policy, Networking task shape).
pub fn next_ws_event() -> Option<crate::bindings::websocket::WsEvent> {
    with_ws_state(|state| {
        while let Ok(event) = state.rx.try_recv() {
            state.queue.push_back(event);
        }
        state.queue.pop_front()
    })
}

/// One WebSocket event as the JSON the prelude's
/// `__plutoWsEvent` consumes (bindings/websocket.rs
/// resolve_ws_event shapes: opened/protocol, message
/// dataB64+isBinary, closed code/reason/clean, error).
pub fn ws_event_json(event: &crate::bindings::websocket::WsEvent) -> String {
    use crate::bindings::websocket::WsEvent;
    use base64::Engine as _;
    let value = match event {
        WsEvent::Opened { id, protocol } => serde_json::json!({
            "kind": "opened", "id": id, "protocol": protocol,
        }),
        WsEvent::Message {
            id,
            data,
            is_binary,
        } => serde_json::json!({
            "kind": "message", "id": id,
            "dataB64": base64::engine::general_purpose::STANDARD.encode(data),
            "isBinary": is_binary,
        }),
        WsEvent::Closed {
            id,
            code,
            reason,
            clean,
        } => serde_json::json!({
            "kind": "closed", "id": id, "code": code,
            "reason": reason, "clean": clean,
        }),
        WsEvent::Error { id, message } => serde_json::json!({
            "kind": "error", "id": id, "message": message,
        }),
    };
    value.to_string()
}

/// Op 1082. Kinds: "connect" {url, protocols} -> {ok,id} |
/// {ok:false} (no backend; URL/protocol validation is the
/// prelude's, mirroring websocket_new; the handshake Origin
/// is the document origin, read here like the binding),
/// "send" {id, dataB64, isBinary} -> {ok}, "close"
/// {id, code, reason} -> {ok}. A panicking backend must not
/// unwind across the C ABI (the fetch_start shape).
fn ws_op(kind: &str, request_json: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(request_json) else {
        return "{\"ok\":false}".to_string();
    };
    let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    let answer = match kind {
        "connect" => {
            let url = value
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let protocols: Vec<String> = value
                .get("protocols")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let doc_origin = with_dom_host(|host| host.document_url())
                .flatten()
                .unwrap_or_default();
            let origin = pluto_ipc::Origin::from_url(&doc_origin).serialize();
            with_ws_state(|state| {
                let Some(backend) = state.backend.clone() else {
                    return serde_json::json!({ "ok": false });
                };
                let id = state.next_id;
                state.next_id += 1;
                let request = crate::bindings::websocket::WsConnectRequest {
                    id,
                    url,
                    protocols,
                    origin,
                };
                let tx = state.tx.clone();
                let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    backend.connect(request, tx);
                }));
                if started.is_err() {
                    return serde_json::json!({ "ok": false });
                }
                serde_json::json!({ "ok": true, "id": id })
            })
        }
        "send" => {
            let data = value
                .get("dataB64")
                .and_then(|v| v.as_str())
                .and_then(|b64| {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.decode(b64).ok()
                })
                .unwrap_or_default();
            let is_binary = value
                .get("isBinary")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            with_ws_state(|state| {
                if let Some(backend) = state.backend.clone() {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        backend.send(id, data, is_binary);
                    }));
                }
            });
            serde_json::json!({ "ok": true })
        }
        "close" => {
            let code = value.get("code").and_then(|v| v.as_u64()).map(|c| c as u16);
            let reason = value
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            with_ws_state(|state| {
                if let Some(backend) = state.backend.clone() {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        backend.close(id, code, reason);
                    }));
                }
            });
            serde_json::json!({ "ok": true })
        }
        _ => serde_json::json!({ "ok": false }),
    };
    answer.to_string()
}

/// Op 1083: realm facts with no DomHost behind them.
fn misc_op(kind: &str) -> String {
    match kind {
        // api178's __pluto_cores stamp (install_api178).
        "cores" => std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .to_string(),
        // No DomHost (or no URL from it): the family-1
        // TokDomState answers, like pluto_host_url.
        "documentUrl" => with_dom_host(|host| host.document_url())
            .flatten()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| dom_url(&dom_lock()).to_string()),
        "effectiveBaseUrl" => with_dom_host(|host| host.effective_base_url())
            .flatten()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| dom_url(&dom_lock()).to_string()),
        _ => String::new(),
    }
}

// ---- DOM stage M: worker/service-worker/indexeddb/subtle/
// webgl/media/fonts/permissions/api178 remainder (ops
// 1084-1091) ----
//
// Prelude part 7 (+ the indexed_db.js / webgl.js shims as
// parts 8/9, the SAME shim text QuickJS evals) carries the JS
// surface; the host ops are only where Rust owns the truth
// QuickJS uses:
//   1084 idb_op(b=kind, c=JSON) S JSON -- the SAME
//        IdbBackend trait + origin derivation
//        (bindings/indexed_db.rs) behind the shim's
//        origin/load/begin/commit/abort host object
//   1085 subtle_op(b=reqJSON, c=JSON{dataB64,data2B64}) S
//        JSON -- bindings::subtle::dispatch itself (the
//        RustCrypto stack), key store thread-local like the
//        QuickJS closure store
//   1086 media_op(a=handle, b=kind, c=JSON) S JSON --
//        bindings::media::MediaState + pluto_media session,
//        candidates/request_media exactly as media.rs
//   1087 webgl_op(a=handle, b=op, c=JSON args) S JSON --
//        DomHost::webgl_call (pluto-paint via the host)
//   1088 sw_op(b=kind, c=JSON) S JSON -- the SAME SwManager
//        + SwBackend cache store QuickJS drives; register/
//        update run on a helper thread (the QuickJS shape)
//        and results/client events queue for one-per-turn
//        delivery into __plutoSwEvent
//   1089 image_op(a=handle, b=kind, c=JSON) S JSON --
//        image load state + DomHost::request_image (the
//        bindings/dom.rs image_states shape)
//   1090 fonts_op S JSON -- DomHost::fonts_state
// Worker/SW *realm execution* is child-process based
// (tok_worker.rs): tok-js is one realm per process, so a
// dedicated worker / service worker is a re-exec'd
// `--tok-worker` child (op 1094 worker control, op 1095
// child RPC; shell helper spawn in production). Spawn
// failure / parse gap falls back logged: dedicated to the
// prelude closure deopt (op 1091), SW to the manager's
// QuickJS realm thread. See TOK-JS-EMBEDDING.md.

pub(crate) fn b64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(crate) fn b64_decode(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap_or_default()
}

pub(crate) fn json_text(value: &serde_json::Value, name: &str) -> String {
    value
        .get(name)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

// --- IndexedDB (op 1084) ---

static IDB_BACKEND: Mutex<Option<Arc<dyn crate::bindings::indexed_db::IdbBackend>>> =
    Mutex::new(None);

/// Install the IndexedDB backend override
/// (`TokJsRealm::set_idb_backend`): the same
/// `Arc<dyn IdbBackend>` `TabJs::set_idb_backend` takes.
/// Until installed the process-global backend serves (the
/// engine's profile backend in production), exactly like
/// QuickJS. Returns the previous override.
pub fn set_idb_backend(
    backend: Arc<dyn crate::bindings::indexed_db::IdbBackend>,
) -> Option<Arc<dyn crate::bindings::indexed_db::IdbBackend>> {
    IDB_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(backend)
}

/// Remove the IndexedDB backend override (back to the
/// process-global backend; test isolation).
pub fn clear_idb_backend() -> Option<Arc<dyn crate::bindings::indexed_db::IdbBackend>> {
    IDB_BACKEND.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn idb_resolve() -> (
    Arc<dyn crate::bindings::indexed_db::IdbBackend>,
    Option<String>,
) {
    let backend = IDB_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(crate::bindings::indexed_db::global_backend);
    // Origin: the fetch backend's tracked document origin,
    // opaque filtered -- bindings/indexed_db.rs
    // IdbOrigin::Document, never from JS.
    let origin = fetch_document_origin()
        .filter(|origin| !origin.is_opaque())
        .map(|origin| origin.serialize());
    (backend, origin)
}

/// Op 1084. Kinds mirror the shim's host object: "origin"
/// -> {value: string|null}, "load" -> {value}, "begin" ->
/// {value: {token, state}|null}, "commit" {token, state} ->
/// {value: ""|errorName}, "abort" {token} -> {value: null}.
fn idb_op(kind: &str, request_json: &str) -> String {
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let (backend, origin) = idb_resolve();
    let answer = match kind {
        "origin" => serde_json::json!({ "value": origin }),
        "load" => {
            let state = origin.and_then(|origin| backend.load(&origin));
            serde_json::json!({ "value": state })
        }
        "begin" => {
            let begun = origin.and_then(|origin| backend.begin(&origin));
            match begun {
                Some((token, state)) => serde_json::json!({
                    "value": { "token": token.to_string(), "state": state }
                }),
                None => serde_json::json!({ "value": null }),
            }
        }
        "commit" => {
            let token = json_text(&value, "token").parse::<u64>().unwrap_or(0);
            let state = value
                .get("state")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let result = match origin {
                Some(origin) => match backend.commit(token, &origin, state) {
                    Ok(()) => String::new(),
                    Err(error) => error.name().to_string(),
                },
                None => crate::bindings::indexed_db::IdbError::Unknown
                    .name()
                    .to_string(),
            };
            serde_json::json!({ "value": result })
        }
        "abort" => {
            let token = json_text(&value, "token").parse::<u64>().unwrap_or(0);
            if let Some(origin) = origin {
                backend.abort(token, &origin);
            }
            serde_json::json!({ "value": null })
        }
        _ => serde_json::json!({ "value": null }),
    };
    answer.to_string()
}

// --- OPFS (op 1104, round R16) ---

/// Op 1104: the OPFS host object kinds, mirroring op 1084
/// (IndexedDB) over the separate OPFS store
/// (`bindings::opfs::global_backend` — memory until the
/// engine attaches the `<profile>/opfs/` backend). Origin
/// is the fetch backend's tracked document origin, opaque
/// filtered, never from JS.
static OPFS_BACKEND: Mutex<Option<Arc<dyn crate::bindings::indexed_db::IdbBackend>>> =
    Mutex::new(None);

/// Install the OPFS backend override (tok worker child
/// proxy to the parent's store, like `set_idb_backend`).
pub fn set_opfs_backend(
    backend: Arc<dyn crate::bindings::indexed_db::IdbBackend>,
) -> Option<Arc<dyn crate::bindings::indexed_db::IdbBackend>> {
    OPFS_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(backend)
}

/// Remove the OPFS backend override (test isolation).
pub fn clear_opfs_backend() -> Option<Arc<dyn crate::bindings::indexed_db::IdbBackend>> {
    OPFS_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

fn opfs_op(kind: &str, request_json: &str) -> String {
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let backend = OPFS_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(crate::bindings::opfs::global_backend);
    let origin = fetch_document_origin()
        .filter(|origin| !origin.is_opaque())
        .map(|origin| origin.serialize());
    let answer = match kind {
        "origin" => serde_json::json!({ "value": origin }),
        "load" => {
            let state = origin.and_then(|origin| backend.load(&origin));
            serde_json::json!({ "value": state })
        }
        "begin" => {
            let begun = origin.and_then(|origin| backend.begin(&origin));
            match begun {
                Some((token, state)) => serde_json::json!({
                    "value": { "token": token.to_string(), "state": state }
                }),
                None => serde_json::json!({ "value": null }),
            }
        }
        "commit" => {
            let token = json_text(&value, "token").parse::<u64>().unwrap_or(0);
            let state = value
                .get("state")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let result = match origin {
                Some(origin) => match backend.commit(token, &origin, state) {
                    Ok(()) => String::new(),
                    Err(error) => error.name().to_string(),
                },
                None => crate::bindings::indexed_db::IdbError::Unknown
                    .name()
                    .to_string(),
            };
            serde_json::json!({ "value": result })
        }
        "abort" => {
            let token = json_text(&value, "token").parse::<u64>().unwrap_or(0);
            if let Some(origin) = origin {
                backend.abort(token, &origin);
            }
            serde_json::json!({ "value": null })
        }
        _ => serde_json::json!({ "value": null }),
    };
    answer.to_string()
}

// --- WebCodecs (op 1105, round R19) ---

thread_local! {
    static WEBCODECS_STATE: std::cell::RefCell<
        crate::bindings::webcodecs::CodecState,
    > = std::cell::RefCell::new(
        crate::bindings::webcodecs::CodecState::default(),
    );
}

/// Op 1105: one WebCodecs host call (`b` = kind, `c` =
/// request JSON) through `bindings::webcodecs::dispatch`
/// — the identical openh264 avc1 codec state QuickJS
/// realms install as `registry.webCodecsHost`. Worker
/// children run this same host in their own process, so
/// codecs work in workers with per-process state.
fn webcodecs_op(kind: &str, request_json: &str) -> String {
    // Answer cache for the host ABI buffer-retry: an
    // answer over the engine's 8192-byte copy-out
    // buffer re-invokes this op with the identical
    // (kind, request) — including the family's
    // per-call `_seq` nonce — and a stateful codec
    // operation must not run twice (a duplicated
    // decode corrupts the stream). Identical repeat
    // = retry; a new logical call carries a new seq.
    thread_local! {
        static LAST: std::cell::RefCell<
            Option<(String, String, String)>,
        > = const { std::cell::RefCell::new(None) };
    }
    if let Some(answer) = LAST.with(|last| {
        last.borrow()
            .as_ref()
            .and_then(|(k, r, a)| (k == kind && r == request_json).then(|| a.clone()))
    }) {
        return answer;
    }
    let answer = WEBCODECS_STATE.with(|state| {
        crate::bindings::webcodecs::dispatch(&mut state.borrow_mut(), kind, request_json)
    });
    LAST.with(|last| {
        *last.borrow_mut() = Some((kind.to_string(), request_json.to_string(), answer.clone()));
    });
    answer
}

// --- host completion (op 1111, Stage 5b) ---

thread_local! {
    static HOST_COMPLETION_STATE: std::cell::RefCell<
        crate::bindings::host_completion::HostCompletionState,
    > = std::cell::RefCell::new(
        crate::bindings::host_completion::HostCompletionState::default(),
    );
}

/// Op 1111: clipboard / realtime-audio sink / image decode
/// (`registry.hostCompletion`, bindings/host_completion.rs).
/// Same answer-cache discipline as op 1105: a copy-out
/// buffer retry re-invokes with the identical (kind,
/// request) including the prelude's `_seq` nonce, and an
/// audioWrite must not double-count.
fn host_completion_op(kind: &str, request_json: &str) -> String {
    thread_local! {
        static LAST: std::cell::RefCell<
            Option<(String, String, String)>,
        > = const { std::cell::RefCell::new(None) };
    }
    if let Some(answer) = LAST.with(|last| {
        last.borrow()
            .as_ref()
            .and_then(|(k, r, a)| (k == kind && r == request_json).then(|| a.clone()))
    }) {
        return answer;
    }
    let answer = HOST_COMPLETION_STATE.with(|state| {
        crate::bindings::host_completion::dispatch(
            &mut state.borrow_mut(),
            kind,
            request_json,
            &|bytes| with_dom_host(|host| host.decode_image_rgba(bytes)).flatten(),
        )
    });
    LAST.with(|last| {
        *last.borrow_mut() =
            Some((kind.to_string(), request_json.to_string(), answer.clone()));
    });
    answer
}

// --- crypto.subtle (op 1085) ---

thread_local! {
    static SUBTLE_STORE: std::cell::RefCell<crate::bindings::subtle::SubtleStore> =
        std::cell::RefCell::new(crate::bindings::subtle::SubtleStore::new());
}

/// Op 1085: one subtle request through
/// `bindings::subtle::dispatch` (the identical RustCrypto
/// operations QuickJS calls). `b` is the shim's request JSON
/// verbatim; `c` carries the two byte arguments base64.
fn subtle_op(request_json: &str, args_json: &str) -> String {
    let args: serde_json::Value =
        serde_json::from_str(args_json).unwrap_or(serde_json::Value::Null);
    let data = b64_decode(&json_text(&args, "dataB64"));
    let data2 = b64_decode(&json_text(&args, "data2B64"));
    SUBTLE_STORE.with(|store| store.borrow().call_json(request_json, &data, &data2))
}

// --- media (op 1086) + image (op 1089) ---

thread_local! {
    // MediaSession owns a non-Send audio sink; the QuickJS
    // states live in the tab thread's BindingState, these in
    // the realm thread's thread-local (one realm per process).
    static MEDIA_STATES: std::cell::RefCell<
        std::collections::HashMap<i64, crate::bindings::media::MediaState>,
    > = std::cell::RefCell::new(std::collections::HashMap::new());
}

fn with_media_states<R>(
    f: impl FnOnce(&mut std::collections::HashMap<i64, crate::bindings::media::MediaState>) -> R,
) -> R {
    MEDIA_STATES.with(|states| f(&mut states.borrow_mut()))
}

/// Clear media/image state (navigation / test isolation;
/// handles are host-generation-scoped).
pub fn reset_media_image_state() {
    with_media_states(|states| states.clear());
    MSE_STATES.with(|states| states.borrow_mut().clear());
    MSE_BLOB_URLS.with(|urls| urls.borrow_mut().clear());
    MSE_ATTACHED.with(|attached| attached.borrow_mut().clear());
    SB_OWNER.with(|owners| owners.borrow_mut().clear());
    let mut guard = IMAGE_STATES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(states) = guard.as_mut() {
        states.clear();
    }
}

/// Realm reset host side (flip blocker 1): clear every piece
/// of JS-visible host state the old document could observe or
/// be woken by, preserving the shell/profile-owned backends
/// (fetch/storage/IDB/WebSocket/SW manager/permissions/DomHost)
/// and tab-owned state (viewport, DPR, window.name, language,
/// online). Storage contents persist (profile), history is
/// the shell's (caller resets/restores it), in-flight fetches
/// are cancelled at the backend and their late events filtered
/// by pending membership. The engine itself resets via
/// `tokjs_reset`; the prelude reinstalls fresh.
pub fn reset_realm_host_state() {
    // Navigation terminates dedicated workers (worker.rs
    // navigate shape); service workers are profile state
    // and persist in the manager.
    terminate_all_workers();
    CONSOLE_LINES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    // Timers/rAF/idle + performance origin: fresh loop state,
    // preserving tab visibility and the test virtual clock.
    {
        let mut guard = loop_lock();
        let (visible, virtual_now) = guard
            .as_ref()
            .map(|state| (state.visible, state.virtual_now_ms.map(|_| 0.0)))
            .unwrap_or((true, None));
        let mut fresh = TokLoopState::new();
        fresh.visible = visible;
        fresh.virtual_now_ms = virtual_now;
        *guard = Some(fresh);
    }
    with_fetch_state(|state| {
        if let Some(backend) = &state.backend {
            for id in state.pending.drain() {
                backend.cancel_fetch(id);
            }
        } else {
            state.pending.clear();
        }
        state.queue.clear();
        while state.rx.try_recv().is_ok() {}
    });
    with_ws_state(|state| {
        state.queue.clear();
        while state.rx.try_recv().is_ok() {}
    });
    *TEXT_DECODERS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    reset_media_image_state();
    with_sw_state(|state| {
        state.queue.clear();
        state.ops_pending = 0;
        while state.rx.try_recv().is_ok() {}
    });
    STAGE_IJ_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
    set_current_script(None);
    // DOM family-1 state: document-scoped fields reset,
    // tab-scoped fields (viewport/DPR/window.name/language/
    // online) carry over, like QuickJS navigate carries the
    // viewport/activation handles.
    let mut dom = dom_lock();
    let keep = (
        dom.viewport_width,
        dom.viewport_height,
        dom.device_pixel_ratio,
        std::mem::take(&mut dom.window_name),
        std::mem::take(&mut dom.language),
        dom.online,
    );
    *dom = TokDomState::default();
    dom.viewport_width = keep.0;
    dom.viewport_height = keep.1;
    dom.device_pixel_ratio = keep.2;
    dom.window_name = keep.3;
    if !keep.4.is_empty() {
        dom.language = keep.4;
    }
    dom.online = keep.5;
}

/// Register every `<video>`/`<audio>` in the document
/// (`TokJsRealm::register_media_elements`, the
/// `TabJs::register_media_elements` shape): create the
/// media state and start resource selection. The shell
/// calls this after parsing; until then media getters read
/// the unregistered defaults, exactly like QuickJS.
pub fn register_media_elements() {
    fn walk(
        host: &mut (dyn crate::host::DomHost + Send),
        key: crate::host::DomKey,
        out: &mut Vec<crate::host::DomKey>,
    ) {
        if matches!(host.tag_name(key).as_deref(), Some("video" | "audio")) {
            out.push(key);
        }
        for child in host.children(key) {
            walk(host, child, out);
        }
    }
    let keys = with_dom_host(|host| {
        let mut out = Vec::new();
        if let Some(doc) = host.document_node() {
            walk(host, doc, &mut out);
        }
        out
    })
    .unwrap_or_default();
    for key in keys {
        media_start_load(encode_key(Some(key)), key, false);
    }
}

fn media_snapshot(state: &crate::bindings::media::MediaState) -> serde_json::Value {
    let session = &state.session;
    serde_json::json!({
        "currentSrc": state.current_src,
        "readyState": session.ready_state() as u8,
        "networkState": session.network_state() as u8,
        // Infinity (live MSE) does not survive JSON.
        "duration": match session.duration() {
            Some(d) if d.is_infinite() => serde_json::json!("Infinity"),
            Some(d) => serde_json::json!(d),
            None => serde_json::Value::Null,
        },
        "currentTime": session.current_time(),
        "paused": session.paused(),
        "ended": session.ended(),
        "seeking": session.seeking(),
        "volume": session.volume(),
        "playbackRate": session.playback_rate(),
        "muted": session.muted(),
        "loop": session.loop_(),
        "autoplay": state.autoplay,
        "controls": state.controls,
        "defaultMuted": state.default_muted,
        "preload": state.preload,
        "error": session.error().map(|(code, message)| {
            serde_json::json!({ "code": code, "message": message })
        }),
        "buffered": session.buffered(),
        "seekable": mse_seekable(state),
        "srcObjectId": state.src_object_id,
        "videoSize": session.video_size().map(|(w, h)| vec![w, h]),
        "tracks": session.tracks().iter().map(|track| {
            serde_json::json!({
                "kind": track.kind.as_str(),
                "label": track.label,
                "language": track.language,
                "mode": track.mode,
                "cues": track.cues.iter().map(|cue| {
                    let mut cue_json = serde_json::json!({
                        "startTime": cue.start,
                        "endTime": cue.end,
                        "text": cue.text,
                    });
                    if let Some(id) = &cue.id {
                        cue_json["id"] = serde_json::json!(id);
                    }
                    cue_json
                }).collect::<Vec<_>>(),
            })
        }).collect::<Vec<_>>(),
    })
}

fn media_event_names(state: &mut crate::bindings::media::MediaState) -> Vec<String> {
    use pluto_media::MediaEvent;
    state
        .session
        .drain_events()
        .iter()
        .map(|event| {
            match event {
                MediaEvent::LoadStart => "loadstart",
                MediaEvent::Emptied => "emptied",
                MediaEvent::LoadedMetadata => "loadedmetadata",
                MediaEvent::LoadedData => "loadeddata",
                MediaEvent::CanPlay => "canplay",
                MediaEvent::CanPlayThrough => "canplaythrough",
                MediaEvent::Play => "play",
                MediaEvent::Playing => "playing",
                MediaEvent::Pause => "pause",
                MediaEvent::TimeUpdate => "timeupdate",
                MediaEvent::Seeking => "seeking",
                MediaEvent::Seeked => "seeked",
                MediaEvent::Ended => "ended",
                MediaEvent::Error(_) => "error",
                MediaEvent::Progress => "progress",
                MediaEvent::Waiting => "waiting",
                MediaEvent::DurationChange => "durationchange",
            }
            .to_string()
        })
        .collect()
}

/// Candidate collection + selection start, the
/// `bindings/media.rs` collect_candidates/start_media_load/
/// try_next_candidate shape over the installed DomHost.
/// Returns event names drained after selection.
/// Discover `<track>` children (the bindings/media.rs
/// registration twin — tok had none, so deliver_track had
/// no metadata to deliver into): record them once, fetch
/// via the host, parse `data:` tracks inline.
fn discover_tracks(handle: i64, key: crate::host::DomKey) {
    let already = with_media_states(|states| {
        states
            .get(&handle)
            .map(|s| !s.track_elements.is_empty())
            .unwrap_or(false)
    });
    if already {
        return;
    }
    let tracks = with_dom_host(|host| {
        let mut out = Vec::new();
        for child in host.children(key) {
            if host.tag_name(child).as_deref() != Some("track") {
                continue;
            }
            out.push((
                child,
                host.get_attribute(child, "kind")
                    .unwrap_or_else(|| "subtitles".to_string()),
                host.get_attribute(child, "label").unwrap_or_default(),
                host.get_attribute(child, "srclang").unwrap_or_default(),
                host.get_attribute(child, "src").unwrap_or_default(),
                host.get_attribute(child, "default").is_some(),
            ));
        }
        out
    })
    .unwrap_or_default();
    for (track_key, kind, label, language, src, is_default) in tracks {
        let idx = with_media_states(|states| {
            let state = states.entry(handle).or_default();
            state
                .track_elements
                .push((track_key, kind, label, language, is_default));
            state.track_elements.len() - 1
        });
        if let Some(rest) = src.strip_prefix("data:") {
            if let Some((meta, data)) = rest.split_once(',') {
                let bytes = if meta.contains(";base64") {
                    b64_decode(data)
                } else {
                    // Percent-decoded UTF-8 (the common
                    // data:text/vtt,... form).
                    let raw = data.as_bytes();
                    let mut out = Vec::with_capacity(raw.len());
                    let mut i = 0;
                    while i < raw.len() {
                        if raw[i] == b'%'
                            && i + 2 < raw.len()
                            && let Ok(hex) =
                                std::str::from_utf8(&raw[i + 1..i + 3])
                            && let Ok(byte) = u8::from_str_radix(hex, 16)
                        {
                            out.push(byte);
                            i += 3;
                        } else {
                            out.push(raw[i]);
                            i += 1;
                        }
                    }
                    out
                };
                deliver_track(key, idx, bytes);
            }
        } else if !src.is_empty() {
            let resolved = resolve_url(&src);
            with_dom_host(|host| {
                let base = host.document_url().unwrap_or_default();
                host.request_track(key, idx, &resolved, &base);
            });
        }
    }
}

fn media_start_load(
    handle: i64,
    key: crate::host::DomKey,
    explicit: bool,
) -> (Vec<String>, Vec<(i64, String)>) {
    // MSE attach paths first (bindings/media.rs
    // start_media_load shape): srcObject, then a MediaSource
    // blob URL in src; otherwise detach and select normally.
    let src_object_id = with_media_states(|states| {
        states
            .get(&handle)
            .and_then(|s| s.src_object_id)
            .map(|i| i as i64)
    });
    if let Some(id) = src_object_id {
        let (notes, events) = mse_attach(handle, id);
        return (events, notes);
    }
    let src_attr = with_dom_host(|host| host.get_attribute(key, "src")).flatten();
    if let Some(src) = &src_attr {
        let resolved = resolve_url(src);
        let mse_id = MSE_BLOB_URLS.with(|urls| {
            let urls = urls.borrow();
            urls.get(&resolved)
                .copied()
                .or_else(|| urls.get(src).copied())
        });
        if let Some(id) = mse_id {
            with_media_states(|states| {
                states.entry(handle).or_default().current_src = resolved;
            });
            let (notes, events) = mse_attach(handle, id);
            return (events, notes);
        }
    }
    let (mut notes, _) = mse_detach(handle);
    // Raw srcs inside the host closure; resolve_url takes
    // the host lock itself, so resolution happens after.
    let (raw_candidates, preload, autoplay, controls, default_muted, muted_attr) =
        with_dom_host(|host| {
            let mut candidates: Vec<(String, String)> = Vec::new();
            if let Some(src) = host.get_attribute(key, "src")
                && !src.is_empty()
            {
                candidates.push((src, String::new()));
            }
            for child in host.children(key) {
                if host.tag_name(child).as_deref() != Some("source") {
                    continue;
                }
                let Some(src) = host.get_attribute(child, "src") else {
                    continue;
                };
                if src.is_empty() {
                    continue;
                }
                let mime = host.get_attribute(child, "type").unwrap_or_default();
                if !mime.is_empty()
                    && pluto_media::can_play_type(&mime) == pluto_media::CanPlay::Empty
                {
                    continue;
                }
                candidates.push((src, mime));
            }
            (
                candidates,
                host.get_attribute(key, "preload")
                    .unwrap_or_else(|| "auto".to_string()),
                host.get_attribute(key, "autoplay").is_some(),
                host.get_attribute(key, "controls").is_some(),
                host.get_attribute(key, "muted").is_some(),
                host.get_attribute(key, "muted").is_some(),
            )
        })
        .unwrap_or_else(|| (Vec::new(), "auto".to_string(), false, false, false, false));
    let candidates: Vec<crate::bindings::media::MediaCandidate> = raw_candidates
        .into_iter()
        .map(|(src, mime)| crate::bindings::media::MediaCandidate {
            url: resolve_url(&src),
            mime,
        })
        .collect();
    let request = with_media_states(|states| {
        let state = states.entry(handle).or_default();
        state.candidates = candidates;
        state.candidate_idx = None;
        state.current_src = String::new();
        state.loading = false;
        state.preload = preload.clone();
        state.autoplay = autoplay;
        state.controls = controls;
        state.default_muted = default_muted;
        if muted_attr {
            state.session.set_muted(true);
        }
        // Round R11: parser registration of a src-less
        // element stays NETWORK_EMPTY, no error.
        if !explicit && state.candidates.is_empty() {
            return None;
        }
        state.session.begin_selection();
        // try_next_candidate: first candidate or no-source.
        // An explicit load() overrides preload="none".
        let fetch = preload != "none" || state.load_forced;
        match state.candidates.first().cloned() {
            Some(candidate) => {
                state.candidate_idx = Some(0);
                state.current_src = candidate.url.clone();
                state.loading = fetch;
                if fetch {
                    state.load_forced = false;
                    Some(candidate)
                } else {
                    state.session.set_network_idle();
                    None
                }
            }
            None => {
                state.session.no_source();
                state.load_forced = false;
                None
            }
        }
    });
    if let Some(candidate) = request {
        with_dom_host(|host| {
            let base = host.document_url().unwrap_or_default();
            host.request_media(key, &candidate.url, &base, &candidate.mime);
        });
    }
    discover_tracks(handle, key);
    let events = with_media_states(|states| {
        states
            .get_mut(&handle)
            .map(media_event_names)
            .unwrap_or_default()
    });
    (events, std::mem::take(&mut notes))
}

/// Op 1086. Kinds: "state" (snapshot + drained events),
/// "setSrc" {src}, "load", "play" -> {started, mutedOnly},
/// "pause", "seek" {time}, "volume" {value}, "muted"
/// {value}, "bool" {prop, value} (loop/autoplay/controls/
/// defaultMuted, attribute written host-side like media.rs),
/// "preload" {value}, "canPlayType" {mime}. Every answer
/// carries the fresh snapshot + drained event names so the
/// prelude fires events in order (drain_and_fire shape).
fn media_op(handle: i64, kind: &str, request_json: &str) -> String {
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let key = decode_key(handle);
    let mut extra = serde_json::json!({});
    let mut events: Vec<String> = Vec::new();
    let mut mse_notes: Vec<(i64, String)> = Vec::new();
    match kind {
        "canPlayType" => {
            let mime = json_text(&value, "mime");
            extra["canPlay"] = serde_json::json!(match pluto_media::can_play_type(&mime) {
                pluto_media::CanPlay::Empty => "",
                pluto_media::CanPlay::Maybe => "maybe",
                pluto_media::CanPlay::Probably => "probably",
            });
        }
        "setSrc" => {
            if let Some(key) = key {
                let src = json_text(&value, "src");
                let written =
                    with_dom_host(|host| host.set_attribute(key, "src", &src)).unwrap_or(false);
                extra["written"] = serde_json::json!(written);
                if written {
                    (events, mse_notes) = media_start_load(handle, key, true);
                }
            }
        }
        "load" => {
            if let Some(key) = key {
                with_media_states(|states| {
                    states.entry(handle).or_default().load_forced = true;
                });
                (events, mse_notes) = media_start_load(handle, key, true);
            }
        }
        "play" => {
            // Autoplay policy: the default policy over a fresh
            // (inactive) activation -- bindings/media.rs
            // autoplay_decision with no recorded gesture. A
            // recorded user activation is production wiring
            // (the shell's activation cell), noted in the doc.
            let muted = with_media_states(|states| {
                states
                    .get(&handle)
                    .map(|state| state.session.muted())
                    .unwrap_or(false)
            });
            let activation = crate::activation::UserActivation::default();
            let decision = crate::activation::AutoplayPolicy::default().decide(muted, &activation);
            match decision {
                crate::activation::AutoplayDecision::Block => {
                    extra["started"] = serde_json::json!(false);
                    extra["blocked"] = serde_json::json!(true);
                }
                crate::activation::AutoplayDecision::MutedOnly if !muted => {
                    with_media_states(|states| {
                        if let Some(state) = states.get_mut(&handle) {
                            state.session.set_muted(true);
                        }
                    });
                    let started = with_media_states(|states| {
                        states
                            .get_mut(&handle)
                            .map(|state| state.session.play())
                            .unwrap_or(false)
                    });
                    extra["started"] = serde_json::json!(started);
                }
                _ => {
                    let started = with_media_states(|states| {
                        states
                            .get_mut(&handle)
                            .map(|state| state.session.play())
                            .unwrap_or(false)
                    });
                    extra["started"] = serde_json::json!(started);
                }
            }
        }
        "pause" => {
            with_media_states(|states| {
                states.entry(handle).or_default().session.pause();
            });
        }
        "seek" => {
            let time = value.get("time").and_then(|v| v.as_f64()).unwrap_or(0.0);
            with_media_states(|states| {
                states.entry(handle).or_default().session.seek(time);
            });
        }
        "volume" => {
            let volume = value.get("value").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
            with_media_states(|states| {
                states.entry(handle).or_default().session.set_volume(volume);
            });
        }
        "muted" => {
            let muted = value
                .get("value")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            with_media_states(|states| {
                states.entry(handle).or_default().session.set_muted(muted);
            });
        }
        "bool" => {
            let prop = json_text(&value, "prop");
            let flag = value
                .get("value")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Some(key) = key {
                let attr = if prop == "defaultMuted" {
                    "muted"
                } else {
                    &prop
                };
                with_dom_host(|host| {
                    if flag {
                        host.set_attribute(key, attr, "");
                    } else {
                        host.remove_attribute(key, attr);
                    }
                });
            }
            with_media_states(|states| {
                // Round R11: detached elements own state too
                // (media.rs twin).
                let state = states.entry(handle).or_default();
                match prop.as_str() {
                    "loop" => state.session.set_loop(flag),
                    "autoplay" => state.autoplay = flag,
                    "controls" => state.controls = flag,
                    _ => {
                        state.default_muted = flag;
                        if flag {
                            state.session.set_muted(true);
                        }
                    }
                }
            });
        }
        "playbackRate" => {
            let rate = value.get("value").and_then(|v| v.as_f64()).unwrap_or(1.0);
            with_media_states(|states| {
                states
                    .entry(handle)
                    .or_default()
                    .session
                    .set_playback_rate(rate);
            });
        }
        "trackMode" => {
            let index = value.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let mode = json_text(&value, "mode");
            with_media_states(|states| {
                if let Some(state) = states.get_mut(&handle) {
                    state.session.set_track_mode(index, &mode);
                }
            });
        }
        "preload" => {
            let preload = json_text(&value, "value");
            if let Some(key) = key {
                with_dom_host(|host| {
                    host.set_attribute(key, "preload", &preload);
                });
            }
            with_media_states(|states| {
                states.entry(handle).or_default().preload = preload;
            });
        }
        _ => {}
    }
    if events.is_empty() {
        events = with_media_states(|states| {
            states
                .get_mut(&handle)
                .map(media_event_names)
                .unwrap_or_default()
        });
    }
    let snapshot = with_media_states(|states| match states.get(&handle) {
        Some(state) => {
            let mut snap = media_snapshot(state);
            snap["exists"] = serde_json::json!(true);
            snap
        }
        None => {
            let mut snap = media_snapshot(&crate::bindings::media::MediaState::new());
            snap["exists"] = serde_json::json!(false);
            snap
        }
    });
    extra["state"] = snapshot;
    extra["events"] = serde_json::json!(events);
    extra["mseEvents"] = mse_notes_json(&mse_notes);
    extra.to_string()
}

// --- MediaSource Extensions (op 1099; MSE record) ---
//
// The tok twin of bindings/mse.rs: same shared
// pluto_media::MseState, same attach/detach semantics; the
// prelude shim (dom_prelude.js media section) owns the JS
// objects and the async updating queue, exactly like
// mse.js. Answers carry element events + mse notifications
// for the prelude to fire.

thread_local! {
    static MSE_STATES: std::cell::RefCell<
        std::collections::HashMap<i64, std::rc::Rc<std::cell::RefCell<pluto_media::MseState>>>,
    > = std::cell::RefCell::new(std::collections::HashMap::new());
    static MSE_BLOB_URLS: std::cell::RefCell<std::collections::HashMap<String, i64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static MSE_ATTACHED: std::cell::RefCell<std::collections::HashMap<i64, i64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static SB_OWNER: std::cell::RefCell<std::collections::HashMap<i64, i64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    static MSE_COUNTERS: std::cell::Cell<(i64, i64)> = const { std::cell::Cell::new((1, 1)) };
}

fn mse_state_of(id: i64) -> Option<std::rc::Rc<std::cell::RefCell<pluto_media::MseState>>> {
    MSE_STATES.with(|states| states.borrow().get(&id).cloned())
}

/// Element seekable ranges for the media snapshot: the live
/// seekable range when set, else buffered.
fn mse_seekable(state: &crate::bindings::media::MediaState) -> serde_json::Value {
    if let Some(mse_id) = state.mse_id
        && let Some(mse) = mse_state_of(mse_id as i64)
        && let Some((start, end)) = mse.borrow().live_seekable
    {
        return serde_json::json!([[start, end]]);
    }
    serde_json::json!(state.session.buffered())
}

/// Sync the element attached to MediaSource `id`; returns
/// (element handle, drained event names) for the prelude.
fn mse_sync_element(id: i64) -> (i64, Vec<String>) {
    let handle = MSE_ATTACHED.with(|a| a.borrow().get(&id).copied().unwrap_or(0));
    if handle == 0 {
        return (0, Vec::new());
    }
    let events = with_media_states(|states| match states.get_mut(&handle) {
        Some(state) => {
            state.session.sync_mse();
            media_event_names(state)
        }
        None => Vec::new(),
    });
    (handle, events)
}

/// Attach MediaSource `id` to element `handle` (the
/// bindings/mse.rs attach_mse shape). Returns mse
/// notifications [(id, "sourceopen"|"sourceclose")] plus
/// element events.
fn mse_attach(handle: i64, id: i64) -> (Vec<(i64, String)>, Vec<String>) {
    let current =
        with_media_states(|states| states.get(&handle).and_then(|s| s.mse_id).map(|i| i as i64));
    if current == Some(id) {
        let (_, events) = mse_sync_element(id);
        return (Vec::new(), events);
    }
    let mut notes = Vec::new();
    if current.is_some() {
        notes.extend(mse_detach(handle).0);
    }
    let other = MSE_ATTACHED.with(|a| a.borrow().get(&id).copied());
    if let Some(other) = other
        && other != handle
    {
        notes.extend(mse_detach(other).0);
    }
    let Some(mse) = mse_state_of(id) else {
        return (notes, Vec::new());
    };
    mse.borrow_mut().ready_state = pluto_media::MseReadyState::Open;
    mse.borrow_mut().end_error = None;
    MSE_ATTACHED.with(|a| a.borrow_mut().insert(id, handle));
    let events = with_media_states(|states| {
        let state = states.entry(handle).or_default();
        state.mse_id = Some(id as u64);
        state.candidates.clear();
        state.candidate_idx = None;
        state.loading = false;
        state.session.attach_mse(mse);
        media_event_names(state)
    });
    notes.push((id, "sourceopen".to_string()));
    (notes, events)
}

/// Detach the MediaSource on element `handle`, if any.
fn mse_detach(handle: i64) -> (Vec<(i64, String)>, Vec<String>) {
    let current =
        with_media_states(|states| states.get(&handle).and_then(|s| s.mse_id).map(|i| i as i64));
    let Some(id) = current else {
        return (Vec::new(), Vec::new());
    };
    MSE_ATTACHED.with(|a| a.borrow_mut().remove(&id));
    with_media_states(|states| {
        if let Some(state) = states.get_mut(&handle) {
            state.mse_id = None;
            if state.src_object_id == Some(id as u64) {
                state.src_object_id = None;
            }
            state.session.detach_mse();
        }
    });
    if let Some(mse) = mse_state_of(id) {
        mse.borrow_mut().ready_state = pluto_media::MseReadyState::Closed;
    }
    (vec![(id, "sourceclose".to_string())], Vec::new())
}

fn mse_notes_json(notes: &[(i64, String)]) -> serde_json::Value {
    serde_json::json!(
        notes
            .iter()
            .map(|(id, event)| serde_json::json!({ "id": id, "type": event }))
            .collect::<Vec<_>>()
    )
}

fn mse_error_json(name: &str, message: &str) -> serde_json::Value {
    serde_json::json!({ "error": { "name": name, "message": message } })
}

/// Op 1099. Kinds mirror bindings/mse.rs mseHost:
/// create/isTypeSupported/state/addSourceBuffer/
/// removeSourceBuffer/setDuration/endOfStream/
/// setLiveSeekableRange/registerBlobUrl/revokeBlobUrl/
/// attachSrcObject/detachSrcObject/sbState/sbQuota/
/// sbAppend(dataB64)/sbRemove/sbAbort/sbSetMode/
/// sbSetTimestampOffset/sbSetAppendWindow/sbChangeType.
/// Mutation answers carry {elementHandle, elementEvents,
/// mseEvents} so the prelude fires in order.
fn mse_op(kind: &str, request_json: &str) -> String {
    use pluto_media::mse::{AppendMode, MseReadyState, SourceBufferState};
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let id = value.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    let sb_id = value.get("sbId").and_then(|v| v.as_i64()).unwrap_or(0);
    let resolve_sb = |sb_id: i64| {
        let owner = SB_OWNER.with(|o| o.borrow().get(&sb_id).copied())?;
        let buffer = mse_state_of(owner)?.borrow().buffer(sb_id as u64)?;
        Some((owner, buffer))
    };
    let reopen = |owner: i64| -> bool {
        if let Some(mse) = mse_state_of(owner) {
            let mut mse = mse.borrow_mut();
            if mse.ready_state == MseReadyState::Ended {
                mse.ready_state = MseReadyState::Open;
                mse.end_error = None;
                return true;
            }
        }
        false
    };
    let with_element = |owner: i64, mut answer: serde_json::Value| {
        let (handle, events) = mse_sync_element(owner);
        answer["elementHandle"] = serde_json::json!(handle);
        answer["elementEvents"] = serde_json::json!(events);
        answer
    };
    let answer = match kind {
        "create" => {
            let (next_mse, next_sb) = MSE_COUNTERS.with(|c| c.get());
            MSE_COUNTERS.with(|c| c.set((next_mse + 1, next_sb)));
            MSE_STATES.with(|states| {
                states.borrow_mut().insert(
                    next_mse,
                    std::rc::Rc::new(std::cell::RefCell::new(pluto_media::MseState::new())),
                )
            });
            serde_json::json!({ "id": next_mse })
        }
        "isTypeSupported" => serde_json::json!({
            "supported": pluto_media::mse_is_type_supported(&json_text(&value, "mime"))
        }),
        "state" => match mse_state_of(id) {
            Some(mse) => {
                let mse = mse.borrow();
                serde_json::json!({
                    "readyState": mse.ready_state.as_str(),
                    // Infinity does not survive JSON: encode
                    // it as the string "Infinity".
                    "duration": match mse.duration {
                        Some(d) if d.is_infinite() => serde_json::json!("Infinity"),
                        Some(d) => serde_json::json!(d),
                        None => serde_json::Value::Null,
                    },
                })
            }
            None => serde_json::json!({ "readyState": "closed", "duration": null }),
        },
        "addSourceBuffer" => {
            let mime = json_text(&value, "mime");
            match SourceBufferState::new(&mime) {
                Err(e) => mse_error_json(e.name, &e.message),
                Ok(buffer) => match mse_state_of(id) {
                    Some(mse) if mse.borrow().ready_state != MseReadyState::Closed => {
                        let (next_mse, next_sb) = MSE_COUNTERS.with(|c| c.get());
                        MSE_COUNTERS.with(|c| c.set((next_mse, next_sb + 1)));
                        SB_OWNER.with(|o| o.borrow_mut().insert(next_sb, id));
                        mse.borrow_mut().buffers.push((
                            next_sb as u64,
                            std::rc::Rc::new(std::cell::RefCell::new(buffer)),
                        ));
                        serde_json::json!({ "sbId": next_sb })
                    }
                    _ => mse_error_json("InvalidStateError", "MediaSource readyState is closed"),
                },
            }
        }
        "removeSourceBuffer" => {
            SB_OWNER.with(|o| o.borrow_mut().remove(&sb_id));
            if let Some(mse) = mse_state_of(id) {
                mse.borrow_mut()
                    .buffers
                    .retain(|(bid, _)| *bid != sb_id as u64);
            }
            with_element(id, serde_json::json!({}))
        }
        "setDuration" => {
            let duration = match value.get("value") {
                Some(v) if v.as_str() == Some("Infinity") => f64::INFINITY,
                Some(v) => v.as_f64().unwrap_or(f64::NAN),
                None => f64::NAN,
            };
            if duration.is_nan() || duration < 0.0 {
                mse_error_json(
                    "TypeError",
                    "duration must be a non-negative number or Infinity",
                )
            } else if let Some(mse) = mse_state_of(id) {
                let mut mse = mse.borrow_mut();
                if mse.ready_state == MseReadyState::Closed {
                    mse_error_json("InvalidStateError", "MediaSource readyState is closed")
                } else {
                    mse.duration = Some(duration);
                    if mse.ready_state == MseReadyState::Ended {
                        mse.ready_state = MseReadyState::Open;
                    }
                    drop(mse);
                    with_element(id, serde_json::json!({}))
                }
            } else {
                mse_error_json("InvalidStateError", "unknown MediaSource")
            }
        }
        "endOfStream" => {
            let error = value
                .get("error")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if let Some(mse) = mse_state_of(id) {
                let mut mse = mse.borrow_mut();
                if mse.ready_state == MseReadyState::Closed {
                    mse_error_json("InvalidStateError", "MediaSource readyState is closed")
                } else {
                    mse.ready_state = MseReadyState::Ended;
                    mse.end_error = error;
                    if mse.duration.is_none() {
                        mse.duration = Some(mse.max_buffered_end());
                    }
                    drop(mse);
                    with_element(id, serde_json::json!({}))
                }
            } else {
                mse_error_json("InvalidStateError", "unknown MediaSource")
            }
        }
        "setLiveSeekableRange" => {
            let range = match (
                value.get("start").and_then(|v| v.as_f64()),
                value.get("end").and_then(|v| v.as_f64()),
            ) {
                (Some(start), Some(end)) => Some((start, end)),
                _ => None,
            };
            if let Some(mse) = mse_state_of(id) {
                mse.borrow_mut().live_seekable = range;
            }
            serde_json::json!({})
        }
        "registerBlobUrl" => {
            MSE_BLOB_URLS.with(|urls| urls.borrow_mut().insert(json_text(&value, "url"), id));
            serde_json::json!({})
        }
        "revokeBlobUrl" => {
            MSE_BLOB_URLS.with(|urls| urls.borrow_mut().remove(&json_text(&value, "url")));
            serde_json::json!({})
        }
        "attachSrcObject" => {
            let handle = value.get("handle").and_then(|v| v.as_i64()).unwrap_or(0);
            with_media_states(|states| {
                let state = states.entry(handle).or_default();
                state.src_object_id = Some(id as u64);
                state.current_src = String::new();
            });
            let (notes, events) = mse_attach(handle, id);
            serde_json::json!({
                "mseEvents": mse_notes_json(&notes),
                "elementHandle": handle,
                "elementEvents": events,
            })
        }
        "detachSrcObject" => {
            let handle = value.get("handle").and_then(|v| v.as_i64()).unwrap_or(0);
            with_media_states(|states| {
                if let Some(state) = states.get_mut(&handle) {
                    state.src_object_id = None;
                }
            });
            let (notes, events) = mse_detach(handle);
            serde_json::json!({
                "mseEvents": mse_notes_json(&notes),
                "elementHandle": handle,
                "elementEvents": events,
            })
        }
        "sbState" => match resolve_sb(sb_id) {
            Some((_, buffer)) => {
                let buffer = buffer.borrow();
                serde_json::json!({
                    "mode": buffer.mode.as_str(),
                    "timestampOffset": buffer.timestamp_offset,
                    "appendWindowStart": buffer.append_window_start,
                    "appendWindowEnd": buffer.append_window_end,
                    "initSeen": buffer.init_seen,
                    "buffered": buffer.buffered(),
                    "tracks": buffer.tracks.iter().map(|t| serde_json::json!({
                        "id": t.id,
                        "kind": match t.kind {
                            pluto_media::MseTrackKind::Video => "video",
                            pluto_media::MseTrackKind::Audio => "audio",
                        },
                        "language": t.language,
                        "label": "",
                    })).collect::<Vec<_>>(),
                })
            }
            None => serde_json::json!({
                "mode": "segments", "timestampOffset": 0.0,
                "appendWindowStart": 0.0, "appendWindowEnd": null,
                "initSeen": false, "buffered": [], "tracks": [],
            }),
        },
        "sbQuota" => {
            let len = value.get("len").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            serde_json::json!({
                "exceeded": resolve_sb(sb_id)
                    .map(|(_, b)| b.borrow().would_exceed_quota(len))
                    .unwrap_or(false)
            })
        }
        "sbAppend" => match resolve_sb(sb_id) {
            Some((owner, buffer)) => {
                let bytes = b64_decode(&json_text(&value, "dataB64"));
                let reopened = reopen(owner);
                let result = buffer.borrow_mut().append(&bytes);
                match result {
                    Ok(_) => with_element(owner, serde_json::json!({ "reopened": reopened })),
                    Err(e) => {
                        let mut answer = mse_error_json(e.name, &e.message);
                        answer = with_element(owner, answer);
                        answer
                    }
                }
            }
            None => mse_error_json("InvalidStateError", "unknown SourceBuffer"),
        },
        "sbRemove" => match resolve_sb(sb_id) {
            Some((owner, buffer)) => {
                let reopened = reopen(owner);
                let start = value.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let end = value.get("end").and_then(|v| v.as_f64()).unwrap_or(0.0);
                buffer.borrow_mut().remove(start, end);
                with_element(owner, serde_json::json!({ "reopened": reopened }))
            }
            None => mse_error_json("InvalidStateError", "unknown SourceBuffer"),
        },
        "sbAbort" => match resolve_sb(sb_id) {
            Some((owner, buffer)) => {
                let reopened = reopen(owner);
                buffer.borrow_mut().abort_parser();
                with_element(owner, serde_json::json!({ "reopened": reopened }))
            }
            None => mse_error_json("InvalidStateError", "unknown SourceBuffer"),
        },
        "sbSetMode" => match resolve_sb(sb_id) {
            Some((_, buffer)) => {
                buffer.borrow_mut().mode = if json_text(&value, "mode") == "sequence" {
                    AppendMode::Sequence
                } else {
                    AppendMode::Segments
                };
                serde_json::json!({})
            }
            None => mse_error_json("InvalidStateError", "unknown SourceBuffer"),
        },
        "sbSetTimestampOffset" => match resolve_sb(sb_id) {
            Some((_, buffer)) => {
                buffer.borrow_mut().timestamp_offset =
                    value.get("value").and_then(|v| v.as_f64()).unwrap_or(0.0);
                serde_json::json!({})
            }
            None => mse_error_json("InvalidStateError", "unknown SourceBuffer"),
        },
        "sbSetAppendWindow" => match resolve_sb(sb_id) {
            Some((_, buffer)) => {
                let mut buffer = buffer.borrow_mut();
                buffer.append_window_start =
                    value.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0);
                buffer.append_window_end = value
                    .get("end")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(f64::INFINITY);
                serde_json::json!({})
            }
            None => mse_error_json("InvalidStateError", "unknown SourceBuffer"),
        },
        "sbChangeType" => match resolve_sb(sb_id) {
            Some((owner, buffer)) => {
                match buffer.borrow_mut().change_type(&json_text(&value, "mime")) {
                    Ok(()) => with_element(owner, serde_json::json!({})),
                    Err(e) => mse_error_json(e.name, &e.message),
                }
            }
            None => mse_error_json("InvalidStateError", "unknown SourceBuffer"),
        },
        _ => serde_json::json!({}),
    };
    answer.to_string()
}

#[derive(Default, Clone)]
struct TokImageState {
    current_src: String,
    complete: bool,
    width: u32,
    height: u32,
}

static IMAGE_STATES: Mutex<Option<std::collections::HashMap<i64, TokImageState>>> =
    Mutex::new(None);

/// Op 1089. Kinds: "state" -> {currentSrc, complete,
/// naturalWidth, naturalHeight} (bindings/dom.rs
/// image_states; a never-set image reads the src attribute
/// resolved, complete false), "setSrc" {src} (attribute +
/// request_image unless lazy + state reset, set_image_src).
fn image_op(handle: i64, kind: &str, request_json: &str) -> String {
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let key = decode_key(handle);
    if kind == "setSrc"
        && let Some(key) = key
    {
        let src = json_text(&value, "src");
        let written = with_dom_host(|host| host.set_attribute(key, "src", &src)).unwrap_or(false);
        if !written {
            return serde_json::json!({ "written": false }).to_string();
        }
        let resolved = resolve_url(&src);
        let (base, is_lazy) = with_dom_host(|host| {
            (
                host.document_url().unwrap_or_default(),
                host.get_attribute(key, "loading")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy")),
            )
        })
        .unwrap_or_default();
        if !is_lazy {
            with_dom_host(|host| host.request_image(&resolved, &base));
        }
        let mut guard = IMAGE_STATES.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get_or_insert_with(std::collections::HashMap::new)
            .insert(
                handle,
                TokImageState {
                    current_src: resolved,
                    complete: false,
                    width: 0,
                    height: 0,
                },
            );
        return serde_json::json!({ "written": true }).to_string();
    }
    let stored = {
        let guard = IMAGE_STATES.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .and_then(|states| states.get(&handle).cloned())
    };
    let answer = match stored {
        Some(state) => serde_json::json!({
            "currentSrc": state.current_src,
            "complete": state.complete,
            "naturalWidth": state.width,
            "naturalHeight": state.height,
        }),
        None => {
            let current = key
                .and_then(|key| with_dom_host(|host| host.get_attribute(key, "src")).flatten())
                .map(|src| resolve_url(&src))
                .unwrap_or_default();
            serde_json::json!({
                "currentSrc": current,
                "complete": false,
                "naturalWidth": 0,
                "naturalHeight": 0,
            })
        }
    };
    answer.to_string()
}

// --- WebGL (op 1087) ---

fn webgl_arg(value: &serde_json::Value) -> crate::host::WebGlArg {
    use crate::host::WebGlArg;
    match value {
        serde_json::Value::Null => WebGlArg::Null,
        serde_json::Value::Bool(b) => WebGlArg::Bool(*b),
        serde_json::Value::Number(n) => WebGlArg::Num(n.as_f64().unwrap_or(0.0)),
        serde_json::Value::String(s) => WebGlArg::Str(s.clone()),
        serde_json::Value::Array(items) => {
            WebGlArg::Nums(items.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect())
        }
        serde_json::Value::Object(map) => {
            if let Some(bytes) = map.get("$bytes").and_then(|v| v.as_str()) {
                WebGlArg::Bytes(b64_decode(bytes))
            } else if let Some(handle) = map.get("$handle").and_then(|v| v.as_f64()) {
                // texImage source element: DomKey ffi as f64,
                // the convert_arg shape in bindings/webgl.rs.
                WebGlArg::Num(handle)
            } else {
                WebGlArg::Null
            }
        }
    }
}

fn webgl_ret_json(ret: &crate::host::WebGlRet) -> serde_json::Value {
    use crate::host::WebGlRet;
    match ret {
        WebGlRet::Null => serde_json::json!({ "kind": "null" }),
        WebGlRet::Bool(b) => serde_json::json!({ "kind": "bool", "value": b }),
        WebGlRet::Num(n) => serde_json::json!({ "kind": "num", "value": n }),
        WebGlRet::Str(s) => serde_json::json!({ "kind": "str", "value": s }),
        WebGlRet::Bytes(bytes) => {
            serde_json::json!({ "kind": "bytes", "value": b64_encode(bytes) })
        }
        WebGlRet::Nums(nums) => {
            serde_json::json!({ "kind": "nums", "value": nums })
        }
        WebGlRet::Ints(ints) => {
            serde_json::json!({ "kind": "nums", "value": ints })
        }
        WebGlRet::Strs(strs) => {
            serde_json::json!({ "kind": "strs", "value": strs })
        }
        WebGlRet::Obj(fields) => {
            let mut object = serde_json::Map::new();
            for (name, value) in fields {
                object.insert(name.clone(), webgl_ret_json(value));
            }
            serde_json::json!({ "kind": "obj", "value": object })
        }
    }
}

/// Op 1087: one `DomHost::webgl_call` (including
/// "createContext"). Args cross as a JSON array; typed
/// arrays/ArrayBuffers as {"$bytes": base64}, element
/// wrappers as {"$handle": ffi} -- the bindings/webgl.rs
/// convert_arg shapes. No host: Null (getContext -> null).
fn webgl_op(handle: i64, op: &str, args_json: &str) -> String {
    let Some(key) = decode_key(handle) else {
        return webgl_ret_json(&crate::host::WebGlRet::Null).to_string();
    };
    let parsed: serde_json::Value =
        serde_json::from_str(args_json).unwrap_or(serde_json::Value::Null);
    let args: Vec<crate::host::WebGlArg> = parsed
        .as_array()
        .map(|items| items.iter().map(webgl_arg).collect())
        .unwrap_or_default();
    let ret = with_dom_host(|host| host.webgl_call(key, op, &args))
        .unwrap_or(crate::host::WebGlRet::Null);
    webgl_ret_json(&ret).to_string()
}

// --- service worker + caches (op 1088) ---

struct TokSwState {
    manager: Arc<crate::bindings::service_worker::SwManager>,
    bypass_backend: Option<Arc<dyn FetchBackend>>,
    tab_id: Option<u64>,
    tx: mpsc::Sender<crate::bindings::service_worker::SwClientEvent>,
    rx: mpsc::Receiver<crate::bindings::service_worker::SwClientEvent>,
    queue: VecDeque<crate::bindings::service_worker::SwClientEvent>,
    next_op_id: u64,
    ops_pending: usize,
}

static SW_STATE: Mutex<Option<TokSwState>> = Mutex::new(None);

fn with_sw_state<R>(f: impl FnOnce(&mut TokSwState) -> R) -> R {
    let mut guard = SW_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(|| {
        let (tx, rx) = mpsc::channel();
        TokSwState {
            manager: crate::bindings::service_worker::SwManager::global(),
            bypass_backend: None,
            tab_id: None,
            tx,
            rx,
            queue: VecDeque::new(),
            next_op_id: 1,
            ops_pending: 0,
        }
    });
    f(state)
}

/// Install the service worker manager
/// (`TokJsRealm::set_service_worker_manager`): the same
/// `Arc<SwManager>` `TabJs::set_service_worker_manager`
/// takes (process-wide global by default; tests a fresh
/// one). Re-registers the client when a tab id is attached.
pub fn set_sw_manager(manager: Arc<crate::bindings::service_worker::SwManager>) {
    with_sw_state(|state| {
        if let Some(tab_id) = state.tab_id {
            state.manager.unregister_client(tab_id);
            manager.register_client(tab_id, state.tx.clone());
        }
        state.manager = manager;
    });
}

/// Attach this tab's client id (`TokJsRealm::set_sw_client`,
/// the `TabJs::set_sw_client` shape).
pub fn set_sw_client(tab_id: u64) {
    with_sw_state(|state| {
        state.tab_id = Some(tab_id);
        state.manager.register_client(tab_id, state.tx.clone());
    });
}

/// Detach this tab's SW client (deopt routing teardown): the
/// manager stops routing client events to the tok realm's
/// channel; the QuickJS tab re-registers the same tab id with
/// its own channel on swap, and vice versa on the navigation
/// back. Registrations/caches are profile state and persist.
/// Returns the detached tab id, if any.
pub fn clear_sw_client() -> Option<u64> {
    with_sw_state(|state| {
        let tab_id = state.tab_id.take()?;
        state.manager.unregister_client(tab_id);
        state.queue.clear();
        state.ops_pending = 0;
        while state.rx.try_recv().is_ok() {}
        Some(tab_id)
    })
}

/// Install the bypass fetch backend
/// (`TokJsRealm::set_sw_bypass_backend`).
pub fn set_sw_bypass_backend(backend: Arc<dyn FetchBackend>) {
    with_sw_state(|state| state.bypass_backend = Some(backend));
}

/// The installed SW manager + bypass backend + tab id,
/// for the worker parent RPC host (`tok_worker`): caches
/// route to `manager.backend()` at the script origin,
/// SW fetches to the bypass backend.
#[cfg(feature = "tok-js")]
pub(crate) fn sw_host_state() -> (
    Arc<crate::bindings::service_worker::SwManager>,
    Option<Arc<dyn FetchBackend>>,
    Option<u64>,
) {
    let (manager, tab_id) = with_sw_state(|state| (Arc::clone(&state.manager), state.tab_id));
    (manager, sw_bypass_backend(), tab_id)
}

fn sw_bypass_backend() -> Option<Arc<dyn FetchBackend>> {
    let installed = with_sw_state(|state| state.bypass_backend.clone());
    installed.or_else(|| with_fetch_state(|state| state.backend.clone()))
}

fn sw_document_urls() -> (String, String) {
    with_dom_host(|host| {
        let doc = host.document_url().unwrap_or_default();
        let base = host.effective_base_url().unwrap_or_else(|| doc.clone());
        (doc, base)
    })
    .unwrap_or_default()
}

fn sw_resolve(base: &str, url: &str) -> Option<String> {
    if let Ok(parsed) = url::Url::parse(url) {
        return Some(parsed.to_string());
    }
    url::Url::parse(base)
        .ok()?
        .join(url)
        .ok()
        .map(|u| u.to_string())
}

/// True while a service-worker op/client event is queued
/// (the pump's pending-work slice).
pub fn has_pending_sw() -> bool {
    with_sw_state(|state| {
        while let Ok(event) = state.rx.try_recv() {
            state.queue.push_back(event);
        }
        !state.queue.is_empty() || state.ops_pending > 0
    })
}

/// Take the next queued SW event as the JSON the prelude's
/// `__plutoSwEvent` consumes (one per turn, Networking
/// priority like fetch/WS). OpResult payloads carry the
/// registration info / boolean / bypass response the
/// PAGE_SHIM shapes; client events mirror
/// dispatch_sw_client_event. CloneValue message data crosses
/// as tagged JSON the prelude revives.
pub fn next_sw_event_json() -> Option<String> {
    use crate::bindings::service_worker::SwClientEvent;
    let event = with_sw_state(|state| {
        while let Ok(event) = state.rx.try_recv() {
            state.queue.push_back(event);
        }
        state.queue.pop_front()
    })?;
    let value = match event {
        SwClientEvent::OpResult { id, ok, payload } => {
            with_sw_state(|state| state.ops_pending = state.ops_pending.saturating_sub(1));
            serde_json::json!({
                "kind": "op", "id": id, "ok": ok, "payload": payload,
            })
        }
        SwClientEvent::BypassFetch { id, result } => {
            with_sw_state(|state| state.ops_pending = state.ops_pending.saturating_sub(1));
            match result {
                Ok(response) => serde_json::json!({
                    "kind": "bypass", "id": id, "ok": true,
                    "status": response.status,
                    "statusText": response.status_text,
                    "headers": response.headers,
                    "bodyB64": b64_encode(&response.body),
                }),
                Err(message) => serde_json::json!({
                    "kind": "bypass", "id": id, "ok": false,
                    "message": message,
                }),
            }
        }
        SwClientEvent::ControllerChange => {
            serde_json::json!({ "kind": "controllerchange" })
        }
        SwClientEvent::StateChange {
            scope,
            worker_id,
            script_url,
            state,
        } => serde_json::json!({
            "kind": "statechange", "scope": scope, "id": worker_id,
            "scriptURL": script_url, "state": state.as_str(),
        }),
        SwClientEvent::UpdateFound { scope } => {
            serde_json::json!({ "kind": "updatefound", "scope": scope })
        }
        SwClientEvent::Ready { scope } => {
            serde_json::json!({ "kind": "ready", "scope": scope })
        }
        SwClientEvent::Message { data, scope } => {
            let origin = pluto_ipc::Origin::from_url(&scope).serialize();
            serde_json::json!({
                "kind": "message", "scope": scope, "origin": origin,
                "data": clone_value_json(&data),
            })
        }
    };
    Some(value.to_string())
}

/// CloneValue -> tagged JSON (prelude `reviveClone`).
pub(crate) fn clone_value_json(value: &crate::bindings::worker::CloneValue) -> serde_json::Value {
    use crate::bindings::worker::CloneValue;
    match value {
        CloneValue::Undefined => serde_json::json!({ "t": "undefined" }),
        CloneValue::Null => serde_json::json!({ "t": "null" }),
        CloneValue::Bool(b) => serde_json::json!({ "t": "bool", "v": b }),
        CloneValue::Number(n) => {
            // NaN/Infinity would serialise as JSON null and
            // -0 loses its sign; tag them as strings (the
            // prelude encodeClone/reviveClone mirror).
            let v = if n.is_nan() {
                serde_json::json!("NaN")
            } else if n.is_infinite() {
                serde_json::json!(if n.is_sign_positive() {
                    "Infinity"
                } else {
                    "-Infinity"
                })
            } else if *n == 0.0 && n.is_sign_negative() {
                serde_json::json!("-0")
            } else {
                serde_json::json!(n)
            };
            serde_json::json!({ "t": "number", "v": v })
        }
        CloneValue::String(s) => {
            serde_json::json!({ "t": "string", "v": s })
        }
        CloneValue::BigInt(s) => {
            serde_json::json!({ "t": "bigint", "v": s })
        }
        CloneValue::Date(ms) => {
            let v = if ms.is_nan() {
                serde_json::json!("NaN")
            } else {
                serde_json::json!(ms)
            };
            serde_json::json!({ "t": "date", "v": v })
        }
        CloneValue::RegExp { source, flags } => {
            serde_json::json!({ "t": "regexp", "v": [source, flags] })
        }
        CloneValue::Array(items) => serde_json::json!({
            "t": "array",
            "v": items.iter().map(clone_value_json).collect::<Vec<_>>(),
        }),
        CloneValue::Object(fields) => serde_json::json!({
            "t": "object",
            "v": fields.iter().map(|(name, value)| {
                serde_json::json!([name, clone_value_json(value)])
            }).collect::<Vec<_>>(),
        }),
        CloneValue::Map(entries) => serde_json::json!({
            "t": "map",
            "v": entries.iter().map(|(k, v)| {
                serde_json::json!([clone_value_json(k), clone_value_json(v)])
            }).collect::<Vec<_>>(),
        }),
        CloneValue::Set(items) => serde_json::json!({
            "t": "set",
            "v": items.iter().map(clone_value_json).collect::<Vec<_>>(),
        }),
        CloneValue::ArrayBuffer(bytes) => {
            serde_json::json!({ "t": "buffer", "v": b64_encode(bytes) })
        }
        CloneValue::TypedArray { name, bytes } => serde_json::json!({
            "t": "view", "v": [name, b64_encode(bytes)],
        }),
        CloneValue::DataView(bytes) => {
            serde_json::json!({ "t": "dataview", "v": b64_encode(bytes) })
        }
        CloneValue::Error { name, message } => {
            serde_json::json!({ "t": "error", "v": [name, message] })
        }
    }
}

/// Tagged JSON -> CloneValue (prelude `encodeClone`).
pub(crate) fn clone_value_from_json(
    value: &serde_json::Value,
) -> crate::bindings::worker::CloneValue {
    use crate::bindings::worker::CloneValue;
    let tag = value.get("t").and_then(|v| v.as_str()).unwrap_or("null");
    let v = value.get("v").cloned().unwrap_or(serde_json::Value::Null);
    match tag {
        "undefined" => CloneValue::Undefined,
        "bool" => CloneValue::Bool(v.as_bool().unwrap_or(false)),
        "number" => CloneValue::Number(match v.as_str() {
            Some("NaN") => f64::NAN,
            Some("Infinity") => f64::INFINITY,
            Some("-Infinity") => f64::NEG_INFINITY,
            Some("-0") => -0.0,
            _ => v.as_f64().unwrap_or(f64::NAN),
        }),
        "string" => CloneValue::String(v.as_str().unwrap_or_default().to_string()),
        "bigint" => CloneValue::BigInt(v.as_str().unwrap_or_default().to_string()),
        "date" => CloneValue::Date(match v.as_str() {
            Some("NaN") => f64::NAN,
            _ => v.as_f64().unwrap_or(f64::NAN),
        }),
        "regexp" => CloneValue::RegExp {
            source: v
                .get(0)
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string(),
            flags: v
                .get(1)
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string(),
        },
        "array" => CloneValue::Array(
            v.as_array()
                .map(|items| items.iter().map(clone_value_from_json).collect())
                .unwrap_or_default(),
        ),
        "object" => CloneValue::Object(
            v.as_array()
                .map(|fields| {
                    fields
                        .iter()
                        .filter_map(|field| {
                            Some((
                                field.get(0)?.as_str()?.to_string(),
                                clone_value_from_json(field.get(1)?),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        "map" => CloneValue::Map(
            v.as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            Some((
                                clone_value_from_json(entry.get(0)?),
                                clone_value_from_json(entry.get(1)?),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        "set" => CloneValue::Set(
            v.as_array()
                .map(|items| items.iter().map(clone_value_from_json).collect())
                .unwrap_or_default(),
        ),
        "buffer" => CloneValue::ArrayBuffer(b64_decode(v.as_str().unwrap_or_default())),
        "view" => CloneValue::TypedArray {
            name: v
                .get(0)
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string(),
            bytes: b64_decode(v.get(1).and_then(|s| s.as_str()).unwrap_or_default()),
        },
        "dataview" => CloneValue::DataView(b64_decode(v.as_str().unwrap_or_default())),
        "error" => CloneValue::Error {
            name: v
                .get(0)
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string(),
            message: v
                .get(1)
                .and_then(|s| s.as_str())
                .unwrap_or_default()
                .to_string(),
        },
        _ => CloneValue::Null,
    }
}

/// Header pairs from a cache-op JSON field (`[[k, v], …]`,
/// the CACHE_SHIM `headersJson` shape parsed).
fn cache_header_pairs(value: &serde_json::Value, name: &str) -> Vec<(String, String)> {
    value
        .get(name)
        .and_then(|v| v.as_array())
        .map(|pairs| {
            pairs
                .iter()
                .filter_map(|pair| {
                    Some((
                        pair.get(0)?.as_str()?.to_string(),
                        pair.get(1)?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The `CacheQuery` a cache-op JSON request carries
/// (round R10: ignoreSearch/ignoreVary + the query
/// request's headers for Vary matching in Rust).
fn cache_query_of(value: &serde_json::Value) -> crate::bindings::service_worker::CacheQuery {
    crate::bindings::service_worker::CacheQuery {
        ignore_search: value
            .get("ignoreSearch")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        ignore_vary: value
            .get("ignoreVary")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        request_headers: cache_header_pairs(value, "requestHeaders"),
    }
}

/// Op 1088. SW kinds mirror the PAGE_SHIM host object
/// (register/update/unregister async via the event queue,
/// getRegistration/getRegistrations/registrationInfo/
/// readyInfo/controllerInfo sync info JSON, workerPostMessage
/// with tagged-clone data); cache kinds mirror the
/// CACHE_SHIM host object over manager.backend() keyed by
/// the document origin (baseUrl/names/open/has/delete/put/
/// match/matchAll/deleteEntry/keys + bypassFetch async).
/// Validation/error messages are install_service_worker's.
fn sw_op(kind: &str, request_json: &str) -> String {
    use crate::bindings::service_worker::{CachedResponseData, SwClientEvent};
    // Worker child realm: caches live in the parent
    // process (manager.backend() at the script origin),
    // so cache kinds RPC over op 1095's bridge instead of
    // reading this process's (absent) manager state.
    // cacheBypassFetch keeps its async shape: a thread
    // blocks on the RPC, then queues the BypassFetch
    // event the prelude's cache addAll awaits.
    if kind.starts_with("cache") {
        if let Some(hook) = child_rpc_hook() {
            if kind == "cacheBypassFetch" {
                let value: serde_json::Value =
                    serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
                let url = json_text(&value, "url");
                let (id, tx) = with_sw_state(|state| {
                    let id = state.next_op_id;
                    state.next_op_id += 1;
                    state.ops_pending += 1;
                    (id, state.tx.clone())
                });
                std::thread::Builder::new()
                    .name("pluto-worker-cache-add".to_string())
                    .spawn(move || {
                        let answer = hook(
                            "cache",
                            &serde_json::json!({
                                "kind": "cacheBypassFetch",
                                "request": { "url": url },
                            })
                            .to_string(),
                        );
                        let parsed: serde_json::Value =
                            serde_json::from_str(&answer).unwrap_or(serde_json::Value::Null);
                        let result = if parsed.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                            Ok(crate::bindings::fetch::FetchResponse {
                                status: parsed.get("status").and_then(|v| v.as_u64()).unwrap_or(0)
                                    as u16,
                                status_text: json_text(&parsed, "statusText"),
                                headers: parsed
                                    .get("headers")
                                    .and_then(|v| v.as_array())
                                    .map(|pairs| {
                                        pairs
                                            .iter()
                                            .filter_map(|pair| {
                                                Some((
                                                    pair.get(0)?.as_str()?.to_string(),
                                                    pair.get(1)?.as_str()?.to_string(),
                                                ))
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                body: b64_decode(&json_text(&parsed, "bodyB64")),
                                response_type: crate::bindings::fetch::ResponseType::Basic,
                            })
                        } else {
                            Err(json_text(&parsed, "message"))
                        };
                        let _ = tx.send(SwClientEvent::BypassFetch { id, result });
                    })
                    .ok();
                return serde_json::json!({ "ok": true, "id": id }).to_string();
            }
            return hook(
                "cache",
                &serde_json::json!({
                    "kind": kind,
                    "request": serde_json::from_str::<serde_json::Value>(request_json)
                        .unwrap_or(serde_json::Value::Null),
                })
                .to_string(),
            );
        }
    }
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let manager = with_sw_state(|state| Arc::clone(&state.manager));
    let (doc_url, base) = sw_document_urls();
    let origin = pluto_ipc::Origin::from_url(&doc_url).serialize();
    let reject = |name: &str, message: &str| {
        serde_json::json!({
            "ok": false, "name": name, "message": message,
        })
        .to_string()
    };
    match kind {
        "register" => {
            let script_url = json_text(&value, "scriptURL");
            let scope = value
                .get("scope")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let Some(script) = sw_resolve(&base, &script_url) else {
                return reject("TypeError", "service worker script URL could not be parsed");
            };
            if !script.starts_with("http://") && !script.starts_with("https://") {
                return reject("TypeError", "service worker script URL must be http(s)");
            }
            if !pluto_ipc::Origin::from_url(&script)
                .is_same_origin(&pluto_ipc::Origin::from_url(&doc_url))
            {
                return reject(
                    "SecurityError",
                    "service worker script is not same-origin with the document",
                );
            }
            let scope = match scope {
                Some(scope) => match sw_resolve(&base, &scope) {
                    Some(resolved) => {
                        if !pluto_ipc::Origin::from_url(&resolved)
                            .is_same_origin(&pluto_ipc::Origin::from_url(&doc_url))
                        {
                            return reject(
                                "SecurityError",
                                "service worker scope is not same-origin with the document",
                            );
                        }
                        Some(resolved)
                    }
                    None => {
                        return reject("TypeError", "service worker scope URL could not be parsed");
                    }
                },
                None => None,
            };
            let Some(backend) = sw_bypass_backend() else {
                return reject(
                    "TypeError",
                    "no fetch backend attached; service worker cannot register",
                );
            };
            let (id, tx) = with_sw_state(|state| {
                let id = state.next_op_id;
                state.next_op_id += 1;
                state.ops_pending += 1;
                (id, state.tx.clone())
            });
            std::thread::Builder::new()
                .name("pluto-sw-register".to_string())
                .spawn(move || {
                    let (ok, payload) = match manager.register(&backend, &script, scope.as_deref())
                    {
                        Ok(info) => (true, info.to_json().to_string()),
                        Err(e) => (
                            false,
                            serde_json::json!({
                                "name": e.name, "message": e.message
                            })
                            .to_string(),
                        ),
                    };
                    let _ = tx.send(SwClientEvent::OpResult { id, ok, payload });
                })
                .ok();
            serde_json::json!({ "ok": true, "id": id }).to_string()
        }
        "update" => {
            let scope = json_text(&value, "scope");
            let backend = sw_bypass_backend();
            let (id, tx) = with_sw_state(|state| {
                let id = state.next_op_id;
                state.next_op_id += 1;
                state.ops_pending += 1;
                (id, state.tx.clone())
            });
            std::thread::Builder::new()
                .name("pluto-sw-update".to_string())
                .spawn(move || {
                    let (ok, payload) = match manager.update(&scope, backend.as_ref()) {
                        Ok(info) => (true, info.to_json().to_string()),
                        Err(e) => (
                            false,
                            serde_json::json!({
                                "name": e.name, "message": e.message
                            })
                            .to_string(),
                        ),
                    };
                    let _ = tx.send(SwClientEvent::OpResult { id, ok, payload });
                })
                .ok();
            serde_json::json!({ "ok": true, "id": id }).to_string()
        }
        "unregister" => {
            let scope = json_text(&value, "scope");
            let (id, tx) = with_sw_state(|state| {
                let id = state.next_op_id;
                state.next_op_id += 1;
                state.ops_pending += 1;
                (id, state.tx.clone())
            });
            let removed = manager.unregister(&scope);
            let _ = tx.send(SwClientEvent::OpResult {
                id,
                ok: true,
                payload: removed.to_string(),
            });
            serde_json::json!({ "ok": true, "id": id }).to_string()
        }
        "getRegistration" => {
            let target = value
                .get("url")
                .and_then(|v| v.as_str())
                .and_then(|u| sw_resolve(&base, u))
                .unwrap_or_else(|| doc_url.clone());
            let info = manager
                .registration_for_url(&target)
                .map(|info| info.to_json());
            serde_json::json!({ "value": info }).to_string()
        }
        "getRegistrations" => {
            let infos: Vec<serde_json::Value> = manager
                .all_registrations()
                .iter()
                .map(|info| info.to_json())
                .collect();
            serde_json::json!({ "value": infos }).to_string()
        }
        "registrationInfo" => {
            let scope = json_text(&value, "scope");
            let info = manager
                .all_registrations()
                .into_iter()
                .find(|info| info.scope == scope)
                .map(|info| info.to_json());
            serde_json::json!({ "value": info }).to_string()
        }
        "readyInfo" => {
            let info = manager
                .ready_registration(&doc_url)
                .map(|info| info.to_json());
            serde_json::json!({ "value": info }).to_string()
        }
        "controllerInfo" => {
            let tab_id = with_sw_state(|state| state.tab_id);
            let info = manager.controller_for(tab_id, &doc_url).map(|worker| {
                let scope = manager
                    .registration_for_url(&doc_url)
                    .map(|info| info.scope)
                    .unwrap_or_default();
                serde_json::json!({
                    "scope": scope,
                    "worker": {
                        "id": worker.id,
                        "scriptURL": worker.script_url,
                        "state": worker.state.as_str(),
                    },
                })
            });
            serde_json::json!({ "value": info }).to_string()
        }
        "workerPostMessage" => {
            let scope = json_text(&value, "scope");
            let state = json_text(&value, "state");
            let tab_id = with_sw_state(|state| state.tab_id);
            let data = value
                .get("data")
                .map(clone_value_from_json)
                .unwrap_or(crate::bindings::worker::CloneValue::Undefined);
            manager.post_to_worker(&scope, &state, tab_id, data);
            serde_json::json!({ "ok": true }).to_string()
        }
        // Cache Storage (CACHE_SHIM host object).
        "cacheBaseUrl" => serde_json::json!({ "value": doc_url }).to_string(),
        "cacheNames" => serde_json::json!({
            "value": manager.backend().cache_names(&origin)
        })
        .to_string(),
        "cacheOpen" => {
            manager
                .backend()
                .cache_open(&origin, &json_text(&value, "name"));
            serde_json::json!({ "value": null }).to_string()
        }
        "cacheHas" => serde_json::json!({
            "value": manager.backend().cache_has(&origin, &json_text(&value, "name"))
        })
        .to_string(),
        "cacheDelete" => serde_json::json!({
            "value": manager.backend().cache_delete(&origin, &json_text(&value, "name"))
        })
        .to_string(),
        "cachePut" => {
            let entry = CachedResponseData {
                url: json_text(&value, "url"),
                status: value.get("status").and_then(|v| v.as_u64()).unwrap_or(0) as u16,
                status_text: json_text(&value, "statusText"),
                headers: cache_header_pairs(&value, "headers"),
                request_headers: cache_header_pairs(&value, "requestHeaders"),
                body: b64_decode(&json_text(&value, "bodyB64")),
            };
            let ok = manager
                .backend()
                .cache_put(&origin, &json_text(&value, "name"), entry)
                .is_ok();
            serde_json::json!({ "value": ok }).to_string()
        }
        "cacheMatch" => {
            let name = value.get("name").and_then(|v| v.as_str());
            let found = manager.backend().cache_match(
                &origin,
                name,
                &json_text(&value, "url"),
                &cache_query_of(&value),
            );
            serde_json::json!({
                "value": found.map(|entry| serde_json::json!({
                    "url": entry.url, "status": entry.status,
                    "statusText": entry.status_text,
                    "headers": entry.headers,
                    "bodyB64": b64_encode(&entry.body),
                }))
            })
            .to_string()
        }
        "cacheMatchAll" => {
            let url = value.get("url").and_then(|v| v.as_str());
            let entries = manager.backend().cache_match_all(
                &origin,
                &json_text(&value, "name"),
                url,
                &cache_query_of(&value),
            );
            serde_json::json!({
                "value": entries.iter().map(|entry| serde_json::json!({
                    "url": entry.url, "status": entry.status,
                    "statusText": entry.status_text,
                    "headers": entry.headers,
                    "bodyB64": b64_encode(&entry.body),
                })).collect::<Vec<_>>()
            })
            .to_string()
        }
        "cacheDeleteEntry" => serde_json::json!({
            "value": manager.backend().cache_delete_entry(
                &origin,
                &json_text(&value, "name"),
                &json_text(&value, "url"),
                &cache_query_of(&value),
            )
        })
        .to_string(),
        "cacheKeys" => {
            let backend = manager.backend();
            let name = json_text(&value, "name");
            let entries = backend.cache_match_all(
                &origin,
                &name,
                value.get("url").and_then(|v| v.as_str()),
                &cache_query_of(&value),
            );
            let keys: Vec<serde_json::Value> = entries
                .into_iter()
                .map(|entry| {
                    serde_json::json!({
                        "url": entry.url,
                        "headers": entry.request_headers,
                    })
                })
                .collect();
            serde_json::json!({ "value": keys }).to_string()
        }
        "cacheBypassFetch" => {
            let Some(backend) = sw_bypass_backend() else {
                return reject("TypeError", "cache add: no fetch backend attached");
            };
            let url = json_text(&value, "url");
            let (id, tx) = with_sw_state(|state| {
                let id = state.next_op_id;
                state.next_op_id += 1;
                state.ops_pending += 1;
                (id, state.tx.clone())
            });
            std::thread::Builder::new()
                .name("pluto-sw-cache-add".to_string())
                .spawn(move || {
                    let terminate = std::sync::atomic::AtomicBool::new(false);
                    let result = crate::bindings::worker::fetch_blocking_with_headers(
                        &backend,
                        0x5eed,
                        id,
                        &url,
                        pluto_ipc::RequestMode::Cors,
                        &terminate,
                        vec![("cache-control".to_string(), "no-cache".to_string())],
                    )
                    .map(|(status, status_text, headers, body)| {
                        crate::bindings::fetch::FetchResponse {
                            status,
                            status_text,
                            headers,
                            body,
                            response_type: crate::bindings::fetch::ResponseType::Basic,
                        }
                    });
                    let _ = tx.send(SwClientEvent::BypassFetch { id, result });
                })
                .ok();
            serde_json::json!({ "ok": true, "id": id }).to_string()
        }
        _ => serde_json::json!({ "ok": false }).to_string(),
    }
}

// --- fonts (op 1090) ---

// Op 1090: DomHost::fonts_state as the FONTS_SHIM JSON;
// no host is settled-empty, the install_fonts answer.
thread_local! {
    static WORKER_EVALS: std::cell::RefCell<
        std::collections::VecDeque<(u64, String)>,
    > = const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

/// Op 1091: queue a dedicated-Worker script for realm eval.
/// tok-js has no eval/Function, so the prelude cannot run
/// the worker script itself; TokJsRealm::run_turn evals it
/// as a classic script wrapped in the shadowed-globals
/// scope (the stage-M worker deopt: same realm, no
/// isolation -- production wiring is a tok worker
/// process/realm).
fn worker_eval_op(kind: &str, request_json: &str) -> String {
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    if kind == "queue" {
        let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        let source = json_text(&value, "source");
        WORKER_EVALS.with(|queue| queue.borrow_mut().push_back((id, source)));
        return serde_json::json!({ "queued": true }).to_string();
    }
    serde_json::json!({ "queued": false }).to_string()
}

/// Next queued worker script (TokJsRealm::run_turn).
pub fn next_worker_eval() -> Option<(u64, String)> {
    WORKER_EVALS.with(|queue| queue.borrow_mut().pop_front())
}

/// Whether a worker script eval is queued (run_until_idle
/// work accounting).
pub fn has_pending_worker_eval() -> bool {
    WORKER_EVALS.with(|queue| !queue.borrow().is_empty())
}

// --- worker child processes (ops 1094/1095) ---
//
// Dedicated workers and service workers run in child
// processes (tok-js is one realm per process; see
// tok_worker.rs). Op 1094 is the page side: the prelude
// Worker constructor/postMessage/terminate drive spawn/
// post/terminate, child events queue for the realm pump
// (`__plutoWorkerEvent`, one per turn). Op 1095 is the
// child side: the worker overlay's sync RPC bridge to
// the parent (importScripts, caches, clients,
// registration, skipWaiting) plus fire-and-forget event
// kinds (post/close/clientPostMessage/regUpdate/
// regUnregister). The bridge itself is installed by the
// child main loop; in a page realm op 1095 answers
// unavailable.

/// The child-process RPC bridge: (kind, payload JSON) ->
/// answer JSON (`{"ok":true,"value":...}` or
/// `{"ok":false,"name":...,"message":...}`).
pub type ChildRpcHook = Arc<dyn Fn(&str, &str) -> String + Send + Sync>;

static CHILD_RPC_HOOK: Mutex<Option<ChildRpcHook>> = Mutex::new(None);

/// Install the worker-child RPC bridge (child main loop
/// only; one realm per process).
pub fn set_child_rpc_hook(hook: ChildRpcHook) {
    *CHILD_RPC_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

fn child_rpc_hook() -> Option<ChildRpcHook> {
    CHILD_RPC_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

static WORKER_CLOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Worker child `close()` (overlay op 1095): the child
/// main loop polls and exits after the current task.
pub fn queue_worker_close() {
    WORKER_CLOSE.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Take the worker-child close flag.
pub fn take_worker_close() -> bool {
    WORKER_CLOSE.swap(false, std::sync::atomic::Ordering::SeqCst)
}

/// True in a worker child realm (the overlay is live).
pub fn in_worker_child() -> bool {
    CHILD_RPC_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
}

/// Op 1094: dedicated-worker control from the page
/// prelude (`spawn`/`post`/`terminate`).
fn worker_control_op(kind: &str, request_json: &str) -> String {
    #[cfg(feature = "tok-js")]
    {
        crate::tok_worker::worker_control_op(kind, request_json)
    }
    #[cfg(not(feature = "tok-js"))]
    {
        let _ = (kind, request_json);
        serde_json::json!({ "ok": false }).to_string()
    }
}

/// Op 1095: worker-child RPC bridge (overlay -> parent).
fn worker_rpc_op(kind: &str, request_json: &str) -> String {
    match child_rpc_hook() {
        Some(hook) => hook(kind, request_json),
        None => serde_json::json!({
            "ok": false, "name": "InvalidStateError",
            "message": "worker host unavailable",
        })
        .to_string(),
    }
}

// --- BroadcastChannel (op 1100; record 182) ---
//
// Page realm: a thread-local bus endpoint (one realm per
// thread; `reset` at prelude install drops the previous
// realm's endpoint so queued messages cannot leak into a
// fresh document). Worker/SW child: posts forward over the
// RPC bridge to the parent, which owns the child's endpoint
// and forwards deliveries back as `broadcast` frames.

thread_local! {
    static BC_ENDPOINT: std::cell::RefCell<Option<crate::broadcast::BroadcastEndpoint>> =
        const { std::cell::RefCell::new(None) };
}

fn bc_endpoint(origin: &str, reset: bool) -> u64 {
    BC_ENDPOINT.with(|slot| {
        let mut slot = slot.borrow_mut();
        if reset || slot.is_none() {
            *slot = Some(crate::broadcast::BroadcastEndpoint::register(origin));
        } else if let Some(endpoint) = slot.as_ref() {
            endpoint.set_origin(origin);
        }
        slot.as_ref().map(|e| e.id).unwrap_or(0)
    })
}

/// Op 1100 kinds: `reset`/`subscribe` {origin},
/// `post` {name, data (tagged clone JSON), objectId, origin}.
fn broadcast_op(kind: &str, request_json: &str) -> String {
    let value: serde_json::Value =
        serde_json::from_str(request_json).unwrap_or(serde_json::Value::Null);
    let origin = json_text(&value, "origin");
    if let Some(hook) = child_rpc_hook() {
        // Child realm: the parent owns our endpoint.
        let rpc_kind = match kind {
            "post" => "broadcastPost",
            _ => "broadcastSubscribe",
        };
        return hook(rpc_kind, request_json);
    }
    match kind {
        "reset" => {
            let endpoint = bc_endpoint(&origin, true);
            serde_json::json!({ "ok": true, "endpoint": endpoint }).to_string()
        }
        "subscribe" => {
            let endpoint = bc_endpoint(&origin, false);
            serde_json::json!({ "ok": true, "endpoint": endpoint }).to_string()
        }
        "post" => {
            let endpoint = bc_endpoint(&origin, false);
            let data = value
                .get("data")
                .cloned()
                .unwrap_or(serde_json::json!({ "t": "undefined" }));
            crate::broadcast::publish(
                &origin,
                &json_text(&value, "name"),
                data.to_string(),
                endpoint,
                value.get("objectId").and_then(|v| v.as_u64()).unwrap_or(0),
                0,
            );
            serde_json::json!({ "ok": true }).to_string()
        }
        _ => serde_json::json!({ "ok": false }).to_string(),
    }
}

/// Next queued broadcast for the page realm as the JSON the
/// prelude's `__plutoBcDeliver` consumes (one per turn,
/// Networking priority). `own` marks messages this realm
/// sent (sender-object exclusion happens in the prelude).
pub fn next_broadcast_json() -> Option<String> {
    let (endpoint_id, batch) = BC_ENDPOINT.with(|slot| {
        let slot = slot.borrow();
        let endpoint = slot.as_ref()?;
        let batch = endpoint.drain();
        if batch.is_empty() {
            return None;
        }
        Some((endpoint.id, batch))
    })?;
    let items: Vec<serde_json::Value> = batch
        .iter()
        .map(|m| {
            serde_json::json!({
                "name": m.channel,
                "data": serde_json::from_str::<serde_json::Value>(&m.data_json)
                    .unwrap_or(serde_json::Value::Null),
                "origin": m.origin,
                "own": m.source_endpoint == endpoint_id && endpoint_id != 0,
                "objectId": m.source_object,
            })
        })
        .collect();
    Some(serde_json::json!({ "messages": items }).to_string())
}

/// True while a broadcast is queued for the page realm.
pub fn has_pending_broadcast() -> bool {
    BC_ENDPOINT.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|endpoint| endpoint.has_pending())
    })
}

/// Next queued child-worker event as the JSON the
/// prelude's `__plutoWorkerEvent` consumes (realm pump,
/// Networking priority, one per turn).
pub fn next_worker_event_json() -> Option<String> {
    #[cfg(feature = "tok-js")]
    {
        crate::tok_worker::next_worker_event_json()
    }
    #[cfg(not(feature = "tok-js"))]
    {
        None
    }
}

/// True while a child-worker event is queued or a spawn
/// is in flight (run_until_idle work accounting).
pub fn has_pending_worker_event() -> bool {
    #[cfg(feature = "tok-js")]
    {
        crate::tok_worker::has_pending_worker_event()
    }
    #[cfg(not(feature = "tok-js"))]
    {
        false
    }
}

/// Terminate every dedicated worker child (navigation /
/// realm reset / deopt teardown): the QuickJS
/// `WorkerHandle` drop shape, process-wide because the
/// registry is.
pub fn terminate_all_workers() {
    #[cfg(feature = "tok-js")]
    crate::tok_worker::terminate_all_workers();
}

/// Op 1093: navigator.permissions / storage.persist over the
/// installed profile PermissionsBackend (the same trait +
/// origin source QuickJS bindings/permissions.rs uses: the
/// fetch backend's document origin). Kinds: "query" (c=name,
/// answer state text), "querySysex", "persist" (grant
/// persistent-storage, answer "1"/"0"), "persisted".
/// No backend installed: a process-wide MemoryPermissionsBackend
/// (the QuickJS default), so states still round-trip.
fn permissions_op(kind: &str, name: &str) -> String {
    use crate::bindings::permissions::{
        MemoryPermissionsBackend, PermissionName, PermissionState, PermissionsBackend,
    };
    static FALLBACK: Mutex<Option<Arc<MemoryPermissionsBackend>>> = Mutex::new(None);
    let backend: Arc<dyn PermissionsBackend> = {
        let installed = PERMISSIONS_BACKEND
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match installed {
            Some(b) => b,
            None => {
                let mut slot = FALLBACK.lock().unwrap_or_else(|e| e.into_inner());
                let b = slot
                    .get_or_insert_with(|| Arc::new(MemoryPermissionsBackend::new()))
                    .clone();
                b as Arc<dyn PermissionsBackend>
            }
        }
    };
    let origin = fetch_document_origin().unwrap_or_else(pluto_ipc::Origin::opaque);
    match kind {
        "query" | "querySysex" => {
            let Some(perm) = PermissionName::parse(name) else {
                return "prompt".to_string();
            };
            backend
                .query(&origin, perm, kind == "querySysex")
                .as_str()
                .to_string()
        }
        "persist" => {
            if backend.grant_persistent_storage(&origin) {
                "1".to_string()
            } else {
                "0".to_string()
            }
        }
        "persisted" => {
            if backend.query(&origin, PermissionName::PersistentStorage, false)
                == PermissionState::Granted
            {
                "1".to_string()
            } else {
                "0".to_string()
            }
        }
        _ => String::new(),
    }
}

fn fonts_op() -> String {
    let (settled, faces) = with_dom_host(|host| host.fonts_state()).unwrap_or((true, Vec::new()));
    serde_json::json!({ "settled": settled, "faces": faces }).to_string()
}

// ---- Generic host ABI (DOM stage A): pluto_host_call ----
//
// One op-coded extern so new binding families need no js.tok
// change. JS reaches it as __tokHost(op, a, b, c, wantStr) with
// op >= 1000 (legacy family-1 ops 1-11 unchanged): `a` is a node
// handle (DomKey slotmap FFI bits as i64, 0 = null — a real key's
// bits are never 0 because slotmap versions are odd, so the
// first node encodes as 2^32; generation is preserved, so a
// stale handle validates false and never aliases a reused slot),
// `b`/`c` are UTF-8 string args (a second handle crosses as its
// decimal string in b/c), `out` is the string copy-out buffer.
// Returns: handle / status / count as i64, or for string ops the
// full byte length copied into `out` (negative = absent/null;
// the engine retries with a bigger buffer). List ops return
// space-separated decimal handles as a string ("" = empty);
// attribute_names returns newline-separated names. Tree-surgery
// ops return a status: 0 ok, 1 HierarchyRequestError,
// 2 NotFoundError, 3 stale key (TypeError), 4 InvalidStateError,
// 5 NotSupportedError — the prelude throws the same DOMException
// shapes as the QuickJS bindings (throw_host_error). Boolean
// host methods return 1/0. No host installed (or an unknown op,
// or a panicking host method): -1, never a crash; the prelude
// reads that as null / empty / false for getters and throws
// TypeError for mutators, mirroring the QuickJS no-host answers.
//
// Op table (a = handle, b/c = strings; S = string copy-out):
//   1000 validate(a) -> 0/1            1019 has_attribute(a,b)
//   1001 host_generation -> i64        1020 attribute_names(a) S
//        (0 = no host; increments on
//         every install/clear so the
//         JS identity cache can drop
//         wrappers from a swapped host)
//   1002 document_node -> handle       1021 create_element(b)
//   1003 document_element(a=doc)       1022 create_text_node(b)
//   1004 body(a=doc)                   1023 create_comment(b)
//   1005 head(a=doc)                   1024 create_document_fragment
//   1006 parent(a)                     1025 append_child(a,b=child) status
//   1007 children(a) S list            1026 insert_before(a,b=child,c=sib|"0")
//   1008 node_type(a) -> i64|-1        1027 remove_child(a,b=child) status
//   1009 node_name(a) S                1028 replace_child(a,b=new,c=old)
//   1010 tag_name(a) S (raw stored)    1029 get_element_by_id(a=doc,b)
//   1011 namespace_uri(a) S            1030 query_selector(a,b)
//   1012 text_content(a) S             1031 query_selector_all(a,b) S list
//   1013 set_text_content(a,b) 1/0     1032 collection_items(a,b=kind,
//   1014 character_data(a) S                c=arg+"\n"+arg2) S list
//   1015 set_character_data(a,b) 1/0   1033 inner_html(a) S
//   1016 get_attribute(a,b) S          1034 set_inner_html(a,b) 1/0
//   1017 set_attribute(a,b,c) 1/0      1035 clone_node(a,b="1" deep)
//   1018 remove_attribute(a,b) 1/0     1036 matches(a,b=selector) 0/1
//
// Stage B (events) ops, from 1037:
//   1037 is_disabled(a) 0/1            1041 form_owner(a) -> handle
//   1038 input_type(a) S               1042 active_element -> handle
//   1039 form_checked(a) -1|0|1        1043 focus_element(a) 1/0
//   1040 set_form_checked(a,b="1") 1/0 1044 blur_element -> 1
// (form_checked -1 = host has no checked state for the node,
// the QuickJS `checked` getter's null.)
//
// Stage C (CSSOM style + geometry + window metrics) ops, from
// 1045. f64 values cross as JSON number strings (the i64
// return cannot carry them); the prelude Number()/JSON.parse()s.
//   1045 style_text(a) S               1051 geometry(a) S JSON
//   1046 set_style_text(a,b) 1/0            [x,y,width,height]|null
//   1047 known_property(b) 1/0 *       1052 box_metrics(a) S JSON
//   1048 style_value_valid(b,c) 1/0 *       object|null (offsetParent
//   1049 computed_styles(a) S JSON          is a handle)
//        [[name,value],...]            1053 set_scroll_offset(a,
//   1050 computed_style(a,b) S              b=x,c=y) 1/0
//                                      1054 request_viewport_scroll
//                                           (b=x,c=y) 1
//                                      1055 viewport_metrics S JSON
//                                           [innerW,innerH,dpr] *
//                                      1056 media_matches(b) 1/0 *
// Stage D (timers/rAF) ops, from 1057 (all * — scheduling is
// realm state, not document state):
//   1057 performance_now S number      1060 raf_register -> id
//   1058 timer_schedule(b=delayMs,     1061 raf_cancel(b=id) 1/0
//        c=timeout|interval|idle) -> id
//   1059 timer_cancel(b=id) 1/0
// Stage E (fetch/XHR) ops, from 1062 (all * — the backend is
// realm state; events return through the realm pump, not an
// op, one Networking task per turn):
//   1062 fetch_start(b=JSON request) -> id|0 (0 = no backend)
//   1063 fetch_cancel(b=id) 1/0
// Stage F (storage/cookie/history/location) ops, from 1064:
//   1064 storage_op(b=local|session, c=JSON) S JSON answer *
//   1065 cookie_get S ("" with no host/cookies, QuickJS shape)
//   1066 cookie_set(b=text) 1/0 (0 = no host; prelude throws)
//   1067 history_info S JSON {length, stateJson} *
//   1068 history_push_replace(b=JSON) S JSON {ok}|{error,...}
//   1069 history_traversal(b=delta) -> 1 *
//   1070 resolve_url(b=input) S (effective-base resolution,
//        input unchanged when unresolvable, QuickJS shape)
// Stage G (forms/inputs) op, from 1071 (generic, JSON answer):
//   1071 form_op(a,b=kind,c=arg) S JSON — kinds: value /
//        defaultValue (string|null), setValue(c=text) bool,
//        isControl bool, selectedIndex number|null,
//        setSelectedIndex(c=int) bool, entries(c=submitter
//        handle|"") [[name,value]], reset bool, selection
//        [start,end]|null, setSelection(c="s,e") bool,
//        customValidity string|null, setCustomValidity(c)
//        bool, validity {flags,valid,message,willValidate},
//        firstInvalid handle|0, requestSubmit(c=submitter
//        handle|"") bool, documentForms [handles],
//        labels [handles], labelControl handle|0
// Stage H (canvas 2d) op:
//   1072 canvas_op(a,b=JSON {call,n:[f64],s,flag,src,w,h,
//        dataB64}) S JSON {kind,value} — one DomHost::
//        canvas_call per op; pixels cross base64 (the ABI is
//        UTF-8 strings), paint as {color:[r,g,b,a]} or
//        {gradient:id}, outcome kinds mirror CanvasOutcome
// Stage I (observers) op, from 1073 (generic, JSON answer):
//   1073 observer_op(a,b=kind,c=JSON) S JSON — kinds:
//        mutationObserve(a=target,c={id,childList,attributes,
//        characterData,subtree,attributeOldValue,
//        characterDataOldValue,attributeFilter}) bool,
//        mutationDisconnect(c={id}) true, mutationTake(c={id})
//        [records], mutationTakePending [ids] (drained),
//        slotchanges [handles] (drained), sizes(a) {border,
//        content,device,offset,depth}|null (the QuickJS
//        host_observed_sizes shape for ResizeObserver)
// Stage J (shadow DOM) ops, from 1074:
//   1074 shadow_host(a) -> handle    1076 is_shadow_root(a) 0/1
//   1075 assigned_slot(a) -> handle  1077 shadow_op(a,b=kind,
//        c=arg) S JSON — kinds: attach(c=mode) {handle}|
//        {error,message}, shadowRoot handle|0, shadowMode
//        string|null, templateContent handle|0,
//        assignedNodes(c="1" flatten) [handles]
// Stage K (range/selection) adds no op (prelude state over
// the stage-A tree ops + 1051 geometry).
//   1078 stage_ij_active() -> 1 (realm-state op, no host:
//        first observer/CE/shadow use; checkpoint fast path)
// Stage L (blob/text/streams/websocket/eventsource + URL/
// misc) ops, from 1079 (all * -- realm/backend state; WS
// events return through the realm pump like fetch):
//   1079 url_op(b=kind, c=JSON) S JSON (parse/set, url crate)
//   1080 text_decode_op(b=kind, c=JSON) S JSON (new/decode,
//        encoding_rs decoder state by id)
//   1081 random_op(b=byteCount) S base64 (/dev/urandom)
//   1082 ws_op(b=kind, c=JSON) S JSON (connect/send/close
//        over the WebSocketBackend trait QuickJS drives)
//   1083 misc_op(b=kind) S (cores/documentUrl/
//        effectiveBaseUrl)
// (* = answered without a DomHost installed, from TokDomState /
// TokLoopState / pluto-css / the fetch+storage+history realm
// state; the rest report absent with no host, like stage A.)
//
// document_element/body/head/get_element_by_id take the document
// handle so a detached document (createHTMLDocument, a later
// family) reports its own parts; a = 0 or the main document node
// reads the host's main-document answers, exactly like the
// QuickJS bindings. matches() mirrors the QuickJS binding: host
// query_selector_all over the document node, membership test —
// a detached element therefore matches nothing (spec divergence
// inherited from QuickJS, documented in TOK-JS-EMBEDDING.md).

use crate::host::{DomHost, DomHostError, DomKey};
use slotmap::Key as _;

/// The installed stage-A `DomHost` (one realm per process, so
/// one process-wide host, like the console capture). `Send` so
/// the static is `Sync`; entered only from the realm thread in
/// practice, serialised by the mutex either way.
static DOM_HOST: Mutex<Option<Box<dyn DomHost + Send>>> = Mutex::new(None);

/// Bumped on every install/clear; op 1001 reports it (0 when no
/// host is installed) so the prelude's handle->wrapper identity
/// cache never serves a wrapper minted against a previous host
/// whose handles happen to repeat.
static DOM_HOST_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Stage I/J used at least once in this realm (op 1078):
/// the microtask checkpoint then runs its sweep/delivery
/// eval; before that it is a plain job drain.
static STAGE_IJ_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn stage_ij_active() -> bool {
    STAGE_IJ_ACTIVE.load(std::sync::atomic::Ordering::SeqCst)
}

fn dom_host_lock() -> std::sync::MutexGuard<'static, Option<Box<dyn DomHost + Send>>> {
    DOM_HOST.lock().unwrap_or_else(|e| e.into_inner())
}

/// Install the `DomHost` the generic ABI dispatches to
/// (`TokJsRealm::set_dom_host`). Returns the previously
/// installed host, if any. Production wiring (filling this from
/// the tab host) is still owed; tests install a `TestHost`.
pub fn set_dom_host(host: Box<dyn DomHost + Send>) -> Option<Box<dyn DomHost + Send>> {
    DOM_HOST_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    dom_host_lock().replace(host)
}

/// Remove the installed `DomHost`, returning it. Afterwards the
/// generic ops report absent (-1) and family 1 falls back to
/// [`TokDomState`].
pub fn clear_dom_host() -> Option<Box<dyn DomHost + Send>> {
    DOM_HOST_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    dom_host_lock().take()
}

/// True when a `DomHost` is installed.
pub fn has_dom_host() -> bool {
    dom_host_lock().is_some()
}

/// Run `f` against the installed host, or `None` when none is
/// installed. The accessor tests (and the family-1 title/url
/// externs) use to reach the host without taking it out.
pub fn with_dom_host<R>(f: impl FnOnce(&mut (dyn DomHost + Send)) -> R) -> Option<R> {
    let mut guard = dom_host_lock();
    // The closure is load-bearing: `.map(f)` infers a 'static
    // borrow of the guard and does not compile.
    #[allow(clippy::redundant_closure)]
    guard.as_deref_mut().map(|host| f(host))
}

/// Encode a key as the JS-visible handle (0 = null). Slotmap
/// FFI bits: `(version << 32) | index`, version odd and >= 1, so
/// a live key never encodes as 0. Exact as a JS number while
/// version < 2^21 (2^53 limit) — generations that large mean
/// millions of occupants of one slot.
/// Encode a `DomKey` for the JS side (host-event target
/// handles in `TokJsRealm::dispatch_host_event_at`).
pub(crate) fn encode_dom_key(key: DomKey) -> i64 {
    encode_key(Some(key))
}

fn encode_key(key: Option<DomKey>) -> i64 {
    key.map(|k| k.data().as_ffi() as i64).unwrap_or(0)
}

/// Decode a JS handle. 0 and negatives are null (never fed to
/// `from_ffi`, whose 0 would alias index 0 version 1). Any other
/// value decodes to some key; `validate` decides liveness, so a
/// forged/stale handle is safe.
fn decode_key(handle: i64) -> Option<DomKey> {
    if handle <= 0 {
        None
    } else {
        Some(DomKey::from(slotmap::KeyData::from_ffi(handle as u64)))
    }
}

/// A second handle crossing as a decimal string in b/c.
fn decode_key_str(s: &str) -> Option<DomKey> {
    s.parse::<i64>().ok().and_then(decode_key)
}

fn encode_list(keys: &[DomKey]) -> String {
    keys.iter()
        .map(|k| encode_key(Some(*k)).to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn status_of(result: Result<(), DomHostError>) -> i64 {
    match result {
        Ok(()) => 0,
        Err(DomHostError::Hierarchy) => 1,
        Err(DomHostError::NotFound) => 2,
        Err(DomHostError::StaleKey) => 3,
        Err(DomHostError::InvalidState) => 4,
        Err(DomHostError::NotSupported) => 5,
    }
}

/// First child element of `parent` with tag `tag` (detached
/// document parts, mirroring the QuickJS binding's walk).
fn child_element(host: &dyn DomHost, parent: DomKey, tag: &str) -> Option<DomKey> {
    host.children(parent)
        .into_iter()
        .find(|&k| host.tag_name(k).as_deref() == Some(tag))
}

/// First node in `root`'s subtree (inclusive, document order)
/// whose `id` attribute is `id` (detached-document
/// getElementById, mirroring the QuickJS binding's walk).
fn find_by_id_in(host: &dyn DomHost, root: DomKey, id: &str) -> Option<DomKey> {
    let mut stack = vec![root];
    while let Some(key) = stack.pop() {
        if host.get_attribute(key, "id").as_deref() == Some(id) {
            return Some(key);
        }
        let kids = host.children(key);
        for kid in kids.iter().rev() {
            stack.push(*kid);
        }
    }
    None
}

/// What one dispatched op returns: a number, or a string to copy
/// out (`None` = absent, reported as -1).
enum HostOut {
    Num(i64),
    Str(Option<String>),
}

/// Pre-order subtree walk (inclusive), document order.
fn walk_subtree(host: &dyn DomHost, root: DomKey, out: &mut Vec<DomKey>) {
    out.push(root);
    for kid in host.children(root) {
        walk_subtree(host, kid, out);
    }
}

/// The tree root a labels walk starts from: the document node
/// when the control is in it, else the control's own root
/// (detached trees still resolve their labels).
fn tree_root(host: &dyn DomHost, key: DomKey) -> DomKey {
    let mut cur = key;
    while let Some(parent) = host.parent(cur) {
        cur = parent;
    }
    cur
}

fn is_labelable(host: &dyn DomHost, key: DomKey) -> bool {
    match host.tag_name(key).as_deref() {
        Some("textarea" | "select" | "button" | "meter" | "output" | "progress") => true,
        Some("input") => host.input_type(key).as_deref() != Some("hidden"),
        _ => false,
    }
}

/// A `<label>`'s labeled control: the `for` target when the
/// attribute is present (labelable only), else the first
/// labelable descendant.
fn label_control(host: &dyn DomHost, label: DomKey) -> Option<DomKey> {
    if let Some(for_id) = host.get_attribute(label, "for") {
        if for_id.is_empty() {
            return None;
        }
        let root = tree_root(host, label);
        let mut nodes = Vec::new();
        walk_subtree(host, root, &mut nodes);
        return nodes.into_iter().find(|&k| {
            host.get_attribute(k, "id").as_deref() == Some(for_id.as_str()) && is_labelable(host, k)
        });
    }
    let mut nodes = Vec::new();
    walk_subtree(host, label, &mut nodes);
    nodes.into_iter().skip(1).find(|&k| is_labelable(host, k))
}

/// Op 1071 (stage G): one form operation, JSON answer. The
/// prelude shapes these into the QuickJS forms surface; all
/// live state is the host's (see the op table).
fn form_op(host: &mut (dyn DomHost + Send), key: Option<DomKey>, kind: &str, arg: &str) -> String {
    use serde_json::json;
    let answer = match kind {
        "documentForms" => {
            let handles: Vec<i64> = host
                .document_forms()
                .iter()
                .map(|k| encode_key(Some(*k)))
                .collect();
            json!(handles)
        }
        _ => {
            let Some(key) = key else {
                return "null".to_string();
            };
            match kind {
                "value" => json!(host.form_value(key)),
                "defaultValue" => json!(host.form_default_value(key)),
                "setValue" => json!(host.set_form_value(key, arg)),
                "isControl" => json!(host.is_form_control(key)),
                "selectedIndex" => json!(host.form_selected_index(key)),
                "setSelectedIndex" => {
                    json!(host.set_form_selected_index(key, arg.parse().unwrap_or(-1)))
                }
                "entries" => json!(host.form_entries(key, decode_key_str(arg))),
                "reset" => json!(host.reset_form(key)),
                "selection" => match host.form_selection(key) {
                    Some((s, e)) => json!([s, e]),
                    None => json!(null),
                },
                "setSelection" => {
                    let (s, e) = arg.split_once(',').unwrap_or(("0", "0"));
                    json!(host.set_form_selection(
                        key,
                        s.parse().unwrap_or(0),
                        e.parse().unwrap_or(0),
                    ))
                }
                "customValidity" => json!(host.custom_validity(key)),
                "setCustomValidity" => json!(host.set_custom_validity(key, arg)),
                "validity" => {
                    let v = crate::bindings::forms::validity_of(host, key);
                    json!({
                        "valueMissing": v.value_missing,
                        "typeMismatch": v.type_mismatch,
                        "patternMismatch": v.pattern_mismatch,
                        "tooLong": v.too_long,
                        "tooShort": v.too_short,
                        "rangeUnderflow": v.range_underflow,
                        "rangeOverflow": v.range_overflow,
                        "stepMismatch": v.step_mismatch,
                        "badInput": v.bad_input,
                        "customError": v.custom_error,
                        "valid": v.valid(),
                        "message": v.message,
                        "willValidate": crate::bindings::forms::will_validate(host, key),
                    })
                }
                "firstInvalid" => {
                    let bad = host
                        .form_controls(key)
                        .into_iter()
                        .find(|&c| !crate::bindings::forms::validity_of(host, c).valid());
                    json!(encode_key(bad))
                }
                "requestSubmit" => {
                    json!(host.request_form_submit(key, decode_key_str(arg)))
                }
                "labels" => {
                    let root = tree_root(host, key);
                    let mut nodes = Vec::new();
                    walk_subtree(host, root, &mut nodes);
                    let handles: Vec<i64> = nodes
                        .into_iter()
                        .filter(|&k| host.tag_name(k).as_deref() == Some("label"))
                        .filter(|&k| label_control(host, k) == Some(key))
                        .map(|k| encode_key(Some(k)))
                        .collect();
                    json!(handles)
                }
                "labelControl" => json!(encode_key(label_control(host, key))),
                _ => json!(null),
            }
        }
    };
    answer.to_string()
}

/// Op 1072 (stage H): one canvas operation, JSON in/out. The
/// request names a `CanvasCall` variant; numbers ride `n`,
/// strings `s`, the bool `flag`, a source handle `src`, pixel
/// bytes base64 in `dataB64` (see the op table).
fn canvas_op(host: &mut (dyn DomHost + Send), key: DomKey, request_json: &str) -> String {
    use crate::host::{
        CanvasCall, CanvasGradientKindSpec, CanvasGradientSpec, CanvasOutcome, CanvasPaintSpec,
    };
    use base64::Engine as _;
    use serde_json::json;
    let Ok(req) = serde_json::from_str::<serde_json::Value>(request_json) else {
        return json!({ "kind": "unsupported" }).to_string();
    };
    let call_name = req.get("call").and_then(|v| v.as_str()).unwrap_or("");
    let nums: Vec<f64> = req
        .get("n")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect())
        .unwrap_or_default();
    let n = |i: usize| nums.get(i).copied().unwrap_or(0.0);
    let text = req
        .get("s")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let flag = req.get("flag").and_then(|v| v.as_bool()).unwrap_or(false);
    let src = req.get("src").and_then(|v| v.as_i64()).and_then(decode_key);
    let paint = |req: &serde_json::Value| -> Option<CanvasPaintSpec> {
        if let Some(id) = req.get("gradient").and_then(|v| v.as_u64()) {
            return Some(CanvasPaintSpec::Gradient(id));
        }
        if let Some(id) = req.get("pattern").and_then(|v| v.as_u64()) {
            return Some(CanvasPaintSpec::Pattern(id));
        }
        let color = req.get("color")?.as_array()?;
        let byte = |i: usize| color.get(i).and_then(|v| v.as_u64()).unwrap_or(0) as u8;
        Some(CanvasPaintSpec::Color([byte(0), byte(1), byte(2), byte(3)]))
    };
    let call = match call_name {
        "ensure" => CanvasCall::Ensure,
        "ensure2d" => CanvasCall::Ensure2d,
        "resize" => CanvasCall::Resize(n(0).max(0.0) as u32, n(1).max(0.0) as u32),
        "setFill" => match paint(&req) {
            Some(p) => CanvasCall::SetFill(p),
            None => return json!({ "kind": "none" }).to_string(),
        },
        "fillStyle" => CanvasCall::FillStyle,
        "setFillText" => CanvasCall::SetFillText(text),
        "setStroke" => match paint(&req) {
            Some(p) => CanvasCall::SetStroke(p),
            None => return json!({ "kind": "none" }).to_string(),
        },
        "strokeStyle" => CanvasCall::StrokeStyle,
        "setStrokeText" => CanvasCall::SetStrokeText(text),
        "setLineWidth" => CanvasCall::SetLineWidth(n(0)),
        "lineWidth" => CanvasCall::LineWidth,
        "setLineCap" => CanvasCall::SetLineCap(text),
        "lineCap" => CanvasCall::LineCap,
        "setLineJoin" => CanvasCall::SetLineJoin(text),
        "lineJoin" => CanvasCall::LineJoin,
        "setFont" => CanvasCall::SetFont(text),
        "font" => CanvasCall::Font,
        "setTextAlign" => CanvasCall::SetTextAlign(text),
        "textAlign" => CanvasCall::TextAlign,
        "setTextBaseline" => CanvasCall::SetTextBaseline(text),
        "textBaseline" => CanvasCall::TextBaseline,
        // Stage 5a2 drawing state.
        "setGlobalAlpha" => CanvasCall::SetGlobalAlpha(n(0)),
        "globalAlpha" => CanvasCall::GlobalAlpha,
        "setGlobalCompositeOperation" => CanvasCall::SetGlobalCompositeOperation(text),
        "globalCompositeOperation" => CanvasCall::GlobalCompositeOperation,
        "setShadowColor" => CanvasCall::SetShadowColorText(text),
        "shadowColor" => CanvasCall::ShadowColor,
        "setShadowBlur" => CanvasCall::SetShadowBlur(n(0)),
        "shadowBlur" => CanvasCall::ShadowBlur,
        "setShadowOffsetX" => CanvasCall::SetShadowOffsetX(n(0)),
        "shadowOffsetX" => CanvasCall::ShadowOffsetX,
        "setShadowOffsetY" => CanvasCall::SetShadowOffsetY(n(0)),
        "shadowOffsetY" => CanvasCall::ShadowOffsetY,
        "setLineDash" => CanvasCall::SetLineDash(nums.clone()),
        "lineDash" => CanvasCall::LineDash,
        "setLineDashOffset" => CanvasCall::SetLineDashOffset(n(0)),
        "lineDashOffset" => CanvasCall::LineDashOffset,
        "setMiterLimit" => CanvasCall::SetMiterLimit(n(0)),
        "miterLimit" => CanvasCall::MiterLimit,
        "setFilter" => CanvasCall::SetFilter(text),
        "filter" => CanvasCall::Filter,
        "setImageSmoothingEnabled" => CanvasCall::SetImageSmoothingEnabled(flag),
        "imageSmoothingEnabled" => CanvasCall::ImageSmoothingEnabled,
        "setImageSmoothingQuality" => CanvasCall::SetImageSmoothingQuality(text),
        "imageSmoothingQuality" => CanvasCall::ImageSmoothingQuality,
        "fillRect" => CanvasCall::FillRect(n(0), n(1), n(2), n(3)),
        "clearRect" => CanvasCall::ClearRect(n(0), n(1), n(2), n(3)),
        "strokeRect" => CanvasCall::StrokeRect(n(0), n(1), n(2), n(3)),
        "beginPath" => CanvasCall::BeginPath,
        "moveTo" => CanvasCall::MoveTo(n(0), n(1)),
        "lineTo" => CanvasCall::LineTo(n(0), n(1)),
        "closePath" => CanvasCall::ClosePath,
        "rect" => CanvasCall::RectPath(n(0), n(1), n(2), n(3)),
        "arc" => CanvasCall::Arc(n(0), n(1), n(2), n(3), n(4), flag),
        "quadraticCurveTo" => CanvasCall::QuadraticCurveTo(n(0), n(1), n(2), n(3)),
        "bezierCurveTo" => CanvasCall::BezierCurveTo(n(0), n(1), n(2), n(3), n(4), n(5)),
        "fill" => CanvasCall::Fill(flag),
        "stroke" => CanvasCall::Stroke,
        "clip" => CanvasCall::Clip,
        "save" => CanvasCall::Save,
        "restore" => CanvasCall::Restore,
        "translate" => CanvasCall::Translate(n(0), n(1)),
        "scale" => CanvasCall::Scale(n(0), n(1)),
        "rotate" => CanvasCall::Rotate(n(0)),
        "setTransform" => CanvasCall::SetTransform([n(0), n(1), n(2), n(3), n(4), n(5)]),
        "resetTransform" => CanvasCall::ResetTransform,
        "getTransform" => CanvasCall::GetTransform,
        "createLinearGradient" => CanvasCall::CreateGradient(CanvasGradientSpec {
            kind: CanvasGradientKindSpec::Linear(n(0), n(1), n(2), n(3)),
            stops: Vec::new(),
        }),
        "createRadialGradient" => CanvasCall::CreateGradient(CanvasGradientSpec {
            kind: CanvasGradientKindSpec::Radial(n(0), n(1), n(2), n(3), n(4), n(5)),
            stops: Vec::new(),
        }),
        "addColorStop" => CanvasCall::AddColorStop(
            req.get("gradient").and_then(|v| v.as_u64()).unwrap_or(0),
            n(0) as f32,
            text,
        ),
        "createConicGradient" => CanvasCall::CreateGradient(CanvasGradientSpec {
            kind: CanvasGradientKindSpec::Conic(n(0), n(1), n(2)),
            stops: Vec::new(),
        }),
        "createPattern" => {
            let Some(src) = src else {
                return json!({ "kind": "bool", "value": false }).to_string();
            };
            CanvasCall::CreatePattern {
                src,
                repetition: text,
            }
        }
        "setPatternTransform" => CanvasCall::SetPatternTransform(
            req.get("pattern").and_then(|v| v.as_u64()).unwrap_or(0),
            [n(0), n(1), n(2), n(3), n(4), n(5)],
        ),
        "fillText" => CanvasCall::FillText(text, n(0), n(1), if flag { Some(n(2)) } else { None }),
        "strokeText" => {
            CanvasCall::StrokeText(text, n(0), n(1), if flag { Some(n(2)) } else { None })
        }
        "measureText" => CanvasCall::MeasureText(text),
        "drawImageCanvas" | "drawImageElement" => {
            let Some(src) = src else {
                return json!({ "kind": "bool", "value": false }).to_string();
            };
            let (sx, sy, sw, sh, dx, dy, dw, dh) = (n(0), n(1), n(2), n(3), n(4), n(5), n(6), n(7));
            if call_name == "drawImageCanvas" {
                CanvasCall::DrawImageCanvas {
                    src,
                    sx,
                    sy,
                    sw,
                    sh,
                    dx,
                    dy,
                    dw,
                    dh,
                }
            } else {
                CanvasCall::DrawImageElement {
                    src,
                    sx,
                    sy,
                    sw,
                    sh,
                    dx,
                    dy,
                    dw,
                    dh,
                }
            }
        }
        "getImageData" => CanvasCall::GetImageData(n(0), n(1), n(2), n(3)),
        "putImageData" => {
            let data = req
                .get("dataB64")
                .and_then(|v| v.as_str())
                .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
                .unwrap_or_default();
            CanvasCall::PutImageData {
                width: req.get("w").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                height: req.get("h").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                data,
                dx: n(0),
                dy: n(1),
            }
        }
        "toDataURL" => CanvasCall::ToDataUrl,
        "originClean" => CanvasCall::OriginClean,
        _ => return json!({ "kind": "unsupported" }).to_string(),
    };
    let answer = match host.canvas_call(key, call) {
        CanvasOutcome::Unsupported => json!({ "kind": "unsupported" }),
        CanvasOutcome::None => json!({ "kind": "none" }),
        CanvasOutcome::Bool(v) => json!({ "kind": "bool", "value": v }),
        CanvasOutcome::Size(w, h) => json!({ "kind": "size", "value": [w, h] }),
        CanvasOutcome::Number(v) => json!({ "kind": "number", "value": v }),
        CanvasOutcome::Text(t) => json!({ "kind": "text", "value": t }),
        CanvasOutcome::Paint(CanvasPaintSpec::Color(c)) => {
            // The colour string is formatted host-side: the
            // QuickJS getter formats alpha as f32, which JS
            // numbers (f64, no Math.fround in tok-js) cannot
            // reproduce digit for digit.
            let text = if c[3] == 255 {
                format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
            } else {
                format!(
                    "rgba({}, {}, {}, {})",
                    c[0],
                    c[1],
                    c[2],
                    c[3] as f32 / 255.0
                )
            };
            json!({ "kind": "paint",
                    "value": { "color": c, "text": text } })
        }
        CanvasOutcome::Paint(CanvasPaintSpec::Gradient(id)) => {
            json!({ "kind": "paint", "value": { "gradient": id } })
        }
        CanvasOutcome::Paint(CanvasPaintSpec::Pattern(id)) => {
            json!({ "kind": "paint", "value": { "pattern": id } })
        }
        CanvasOutcome::GradientId(id) => json!({ "kind": "gradient", "value": id }),
        CanvasOutcome::PatternId(id) => json!({ "kind": "pattern", "value": id }),
        CanvasOutcome::Numbers(values) => {
            json!({ "kind": "numbers", "value": values })
        }
        CanvasOutcome::ImageData(img) => json!({
            "kind": "image",
            "value": {
                "width": img.width,
                "height": img.height,
                "dataB64": base64::engine::general_purpose::STANDARD
                    .encode(&img.data),
            },
        }),
        CanvasOutcome::Bitmap(_) => json!({ "kind": "none" }),
        CanvasOutcome::Transform(m) => json!({ "kind": "transform", "value": m }),
        CanvasOutcome::Tainted => json!({ "kind": "tainted" }),
    };
    answer.to_string()
}

/// Op 1073 (stage I): one observer operation, JSON answer.
/// Mutation records come from the host's own queue — the same
/// `DomHost` methods QuickJS `bindings/observers.rs` drains —
/// so both engines see identical records for identical
/// mutations. Resize/intersection registries live in the
/// prelude; `sizes` is their host read (the QuickJS
/// `host_observed_sizes` shape: border from `geometry()`,
/// content from `content_size()` with the border fallback,
/// device = content at DPR 1, offset (0,0)).
fn observer_op(
    host: &mut (dyn DomHost + Send),
    key: Option<DomKey>,
    kind: &str,
    arg_json: &str,
) -> String {
    use serde_json::json;
    let arg: serde_json::Value = serde_json::from_str(arg_json).unwrap_or(serde_json::Value::Null);
    let id = arg.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    let flag = |name: &str| arg.get(name).and_then(|v| v.as_bool()).unwrap_or(false);
    let handles =
        |keys: &[DomKey]| -> Vec<i64> { keys.iter().map(|k| encode_key(Some(*k))).collect() };
    let answer = match kind {
        "mutationObserve" => {
            let Some(target) = key else {
                return "false".to_string();
            };
            let options = pluto_html::observers::MutationObserverOptions {
                child_list: flag("childList"),
                attributes: flag("attributes"),
                character_data: flag("characterData"),
                subtree: flag("subtree"),
                attribute_old_value: flag("attributeOldValue"),
                character_data_old_value: flag("characterDataOldValue"),
                attribute_filter: arg.get("attributeFilter").and_then(|v| {
                    v.as_array().map(|items| {
                        items
                            .iter()
                            .filter_map(|i| i.as_str().map(str::to_string))
                            .collect()
                    })
                }),
            };
            json!(host.observe_mutation(id, target, options))
        }
        "mutationDisconnect" => {
            host.disconnect_mutation_observer(id);
            json!(true)
        }
        "mutationTake" => {
            let records: Vec<serde_json::Value> = host
                .take_mutation_records(id)
                .iter()
                .map(|rec| {
                    json!({
                        "type": rec.kind.type_name(),
                        "target": encode_key(Some(rec.target)),
                        "added": handles(&rec.added_nodes),
                        "removed": handles(&rec.removed_nodes),
                        "previousSibling": encode_key(rec.previous_sibling),
                        "nextSibling": encode_key(rec.next_sibling),
                        "attributeName": rec.attribute_name,
                        "oldValue": rec.old_value,
                    })
                })
                .collect();
            json!(records)
        }
        "mutationTakePending" => json!(host.take_pending_mutation_observers()),
        "slotchanges" => json!(handles(&host.take_pending_slotchanges())),
        "sizes" => {
            let Some(target) = key else {
                return "null".to_string();
            };
            match host.observed_sizes(target) {
                Some(sizes) => json!({
                    "border": [sizes.border.0, sizes.border.1],
                    "content": [sizes.content.0, sizes.content.1],
                    "device": [sizes.device_pixel.0, sizes.device_pixel.1],
                    "offset": [sizes.content_offset.0, sizes.content_offset.1],
                    "depth": host.depth(target).unwrap_or(0),
                }),
                None => json!(null),
            }
        }
        _ => json!(null),
    };
    answer.to_string()
}

/// Op 1077 (stage J): one shadow-DOM operation, JSON answer.
/// `attach` errors carry the QuickJS `throw_host_error` name +
/// message so the prelude throws the identical DOMException.
fn parse_shadow_init(arg: &str) -> crate::host::ShadowInit {
    let mut parts = arg.split('|');
    let mode = parts.next().unwrap_or("open");
    let flag = |parts: &mut std::str::Split<'_, char>| parts.next() == Some("1");
    let delegates_focus = flag(&mut parts);
    let clonable = flag(&mut parts);
    let serializable = flag(&mut parts);
    let manual = flag(&mut parts);
    crate::host::ShadowInit {
        mode: mode.to_string(),
        delegates_focus,
        clonable,
        serializable,
        slot_assignment: if manual {
            "manual".to_string()
        } else {
            "named".to_string()
        },
    }
}

fn shadow_op(host: &mut (dyn DomHost + Send), key: DomKey, kind: &str, arg: &str) -> String {
    use serde_json::json;
    let answer = match kind {
        // `arg` is `mode|delegatesFocus|clonable|serializable|manual`
        // (Shadow DOM completion; a bare mode still parses).
        "attach" => match host.attach_shadow(key, &parse_shadow_init(arg)) {
            Ok(root) => json!({ "handle": encode_key(Some(root)) }),
            Err(e) => {
                let (name, message) = match e {
                    DomHostError::StaleKey => {
                        ("TypeError", "the node is no longer in the document")
                    }
                    DomHostError::Hierarchy => (
                        "HierarchyRequestError",
                        "the node cannot be inserted at the specified point in the hierarchy",
                    ),
                    DomHostError::NotFound => ("NotFoundError", "the node was not found"),
                    DomHostError::InvalidState => {
                        ("InvalidStateError", "the document is in an invalid state")
                    }
                    DomHostError::NotSupported => {
                        ("NotSupportedError", "the operation is not supported")
                    }
                };
                json!({ "error": name, "message": message })
            }
        },
        "shadowRoot" => json!(encode_key(host.shadow_root(key))),
        "shadowMode" => json!(host.shadow_mode(key)),
        "shadowOptions" => match host.shadow_options(key) {
            Some(init) => json!({
                "mode": init.mode,
                "delegatesFocus": init.delegates_focus,
                "clonable": init.clonable,
                "serializable": init.serializable,
                "slotAssignment": init.slot_assignment,
            }),
            None => json!(null),
        },
        // `arg` is comma-separated node handles.
        "assign" => {
            let nodes: Vec<DomKey> = arg
                .split(',')
                .filter(|part| !part.is_empty())
                .filter_map(|part| part.parse::<i64>().ok())
                .filter_map(decode_key)
                .collect();
            match host.assign_slot(key, &nodes) {
                Ok(()) => json!({ "ok": true }),
                Err(e) => {
                    let (name, message) = match e {
                        DomHostError::NotFound => ("NotFoundError", "the node was not found"),
                        _ => ("NotSupportedError", "the operation is not supported"),
                    };
                    json!({ "error": name, "message": message })
                }
            }
        }
        "templateContent" => json!(encode_key(host.template_content(key))),
        "assignedNodes" => {
            let keys = host.assigned_nodes(key, arg == "1");
            let list: Vec<i64> = keys.iter().map(|k| encode_key(Some(*k))).collect();
            json!(list)
        }
        _ => json!(null),
    };
    answer.to_string()
}

/// Op 1110 (Stage 1A): `window.open` / `close` / `name` /
/// `opener` / `closed` / cross-tab `postMessage` — the tok-js
/// parity path for the QuickJS record-107 bindings
/// (`bindings/dom.rs` install_window + make_window_proxy).
/// Every kind forwards to the same `DomHost` record-107
/// methods QuickJS drives, so the renderer's existing drains
/// (`take_pending_window_opens` and friends) and shell
/// plumbing serve both engines unchanged. `b` = kind,
/// `c` = JSON request; the answer is JSON. No host installed
/// answers -1 at the ABI, and the prelude degrades to a
/// detached proxy / local name rather than throwing.
fn window_op(host: &mut (dyn DomHost + Send), kind: &str, arg_json: &str) -> String {
    use serde_json::json;
    let arg: serde_json::Value = serde_json::from_str(arg_json).unwrap_or(serde_json::Value::Null);
    let text = |name: &str| {
        arg.get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let id = |name: &str| arg.get(name).and_then(|v| v.as_u64()).unwrap_or(0);
    let flag = |name: &str| arg.get(name).and_then(|v| v.as_bool()).unwrap_or(false);
    let answer = match kind {
        "open" => json!({ "openId": host.request_window_open(
            &text("url"),
            &text("target"),
            flag("noopener"),
            flag("noreferrer"),
        ) }),
        // `_self` / `_parent` / `_top` open: navigate this tab
        // (the QuickJS binding's request_navigation path).
        "navigate" => {
            host.request_navigation(&text("url"), false);
            json!({ "ok": true })
        }
        "closeSelf" => {
            host.request_window_close(None);
            json!({ "ok": true })
        }
        "closeTab" => {
            host.request_window_close(Some(id("tabId")));
            json!({ "ok": true })
        }
        "closeOpen" => {
            host.request_open_close(id("openId"));
            json!({ "ok": true })
        }
        "isTabClosed" => json!({ "closed": host.is_tab_closed(id("tabId")) }),
        "isOpenClosed" => json!({ "closed": host.is_open_closed(id("openId")) }),
        "isWindowClosed" => json!({ "closed": host.is_window_closed() }),
        "opener" => json!({ "tabId": host.opener_tab_id() }),
        "ownTabId" => json!({ "tabId": host.own_tab_id() }),
        "name" => json!({ "name": host.window_name() }),
        "setName" => {
            // Keep the family-1 state in sync (deopt carry),
            // like pluto_host_set_window_name.
            let name = text("name");
            dom_lock().window_name = name.clone();
            host.set_window_name(&name);
            json!({ "ok": true })
        }
        "crossTab" => {
            host.request_cross_tab_message(
                id("tabId"),
                text("dataJson"),
                text("targetOrigin"),
                text("sourceOrigin"),
            );
            json!({ "ok": true })
        }
        "openMessage" => {
            host.request_open_message(
                id("openId"),
                text("dataJson"),
                text("targetOrigin"),
                text("sourceOrigin"),
            );
            json!({ "ok": true })
        }
        // Stage 4 nested browsing contexts. The iframe
        // handle crosses as a decimal string (exact for
        // every slotmap generation).
        // None = derive from the document URL (host.rs
        // contract), mirroring bindings::dom location.origin;
        // only an explicit opaque override serializes "null".
        "documentOrigin" => json!({ "origin": host.document_origin().unwrap_or_else(|| {
            let doc_url = host
                .document_url()
                .filter(|url| !url.is_empty())
                .unwrap_or_else(|| dom_url(&dom_lock()).to_string());
            crate::bindings::blob::origin_of(&doc_url)
                .unwrap_or_else(|| "null".to_string())
        }) }),
        "frameInfo" => match decode_key_str(&text("handle"))
            .and_then(|key| host.frame_window_info(key))
        {
            Some(info) => json!({
                "origin": info.origin,
                "url": info.url,
                "loaded": info.loaded,
                "sameOrigin": info.same_origin,
                "name": info.name,
            }),
            None => json!(null),
        },
        "frameMessage" => {
            if let Some(key) = decode_key_str(&text("handle")) {
                host.request_frame_message(
                    key,
                    text("dataJson"),
                    text("targetOrigin"),
                    text("sourceOrigin"),
                );
            }
            json!({ "ok": true })
        }
        "parentMessage" => {
            host.request_parent_message(
                text("dataJson"),
                text("targetOrigin"),
                text("sourceOrigin"),
                flag("toTop"),
            );
            json!({ "ok": true })
        }
        "frameNavigate" => {
            if let Some(key) = decode_key_str(&text("handle")) {
                host.request_frame_navigate(key, text("url"));
            }
            json!({ "ok": true })
        }
        "frameTree" => match host.frame_tree_info() {
            Some(info) => json!({
                "parentOrigin": info.parent_origin,
                "topOrigin": info.top_origin,
                "depth": info.depth,
            }),
            None => json!(null),
        },
        "navigateTop" => {
            host.request_top_navigation(text("url"));
            json!({ "ok": true })
        }
        _ => json!(null),
    };
    answer.to_string()
}

/// Parse the JSON `AnimateSpec` the tok prelude sends for
/// `Element.animate` (op 1105, record 180).
fn parse_animate_spec(text: &str) -> Option<crate::host::AnimateSpec> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let steps = v
        .get("steps")?
        .as_array()?
        .iter()
        .map(|step| {
            let offset = step.get(0)?.as_f64()? as f32;
            let decls = step
                .get(1)?
                .as_array()?
                .iter()
                .filter_map(|pair| {
                    Some((
                        pair.get(0)?.as_str()?.to_string(),
                        pair.get(1)?.as_str()?.to_string(),
                    ))
                })
                .collect();
            Some((offset, decls))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(crate::host::AnimateSpec {
        steps,
        duration_ms: v.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
        delay_ms: v.get("delay").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32,
        easing: v
            .get("easing")
            .and_then(|x| x.as_str())
            .unwrap_or("linear")
            .to_string(),
        iterations: match v.get("iterations") {
            Some(serde_json::Value::Null) => None,
            None => Some(1.0),
            Some(x) => x.as_f64().map(|n| n as f32),
        },
        direction: v
            .get("direction")
            .and_then(|x| x.as_str())
            .unwrap_or("normal")
            .to_string(),
        fill: v
            .get("fill")
            .and_then(|x| x.as_str())
            .unwrap_or("none")
            .to_string(),
    })
}

fn dispatch(host: &mut (dyn DomHost + Send), op: i64, a: i64, b: &str, c: &str) -> HostOut {
    let key = decode_key(a);
    // Most ops need a live key; a null handle is absent, not a
    // crash. Create/has_host/document_node take no key.
    macro_rules! need_key {
        () => {
            match key {
                Some(k) => k,
                None => return HostOut::Num(-1),
            }
        };
    }
    match op {
        1000 => HostOut::Num(i64::from(key.is_some_and(|k| host.validate(k)))),
        1001 => HostOut::Num(1),
        1002 => HostOut::Num(encode_key(host.document_node())),
        1003..=1005 => {
            // documentElement / body / head of document `a`
            // (0 or the main document = the host's answers).
            let main = host.document_node();
            let part = match key {
                Some(doc) if Some(doc) != main => {
                    child_element(host, doc, "html").and_then(|html| match op {
                        1003 => Some(html),
                        1004 => child_element(host, html, "body"),
                        _ => child_element(host, html, "head"),
                    })
                }
                _ => match op {
                    1003 => host.document_element(),
                    1004 => host.body(),
                    _ => host.head(),
                },
            };
            HostOut::Num(encode_key(part))
        }
        1006 => HostOut::Num(encode_key(host.parent(need_key!()))),
        1007 => HostOut::Str(Some(encode_list(&host.children(need_key!())))),
        1008 => HostOut::Num(host.node_type(need_key!()).map(i64::from).unwrap_or(-1)),
        1009 => HostOut::Str(host.node_name(need_key!())),
        1010 => HostOut::Str(host.tag_name(need_key!())),
        1011 => HostOut::Str(host.namespace_uri(need_key!())),
        1012 => HostOut::Str(host.text_content(need_key!())),
        1013 => HostOut::Num(i64::from(host.set_text_content(need_key!(), b))),
        1014 => HostOut::Str(host.character_data(need_key!())),
        1015 => HostOut::Num(i64::from(host.set_character_data(need_key!(), b))),
        1016 => HostOut::Str(host.get_attribute(need_key!(), b)),
        1017 => HostOut::Num(i64::from(host.set_attribute(need_key!(), b, c))),
        1018 => HostOut::Num(i64::from(host.remove_attribute(need_key!(), b))),
        1019 => HostOut::Num(i64::from(host.has_attribute(need_key!(), b))),
        1020 => HostOut::Str(Some(host.attribute_names(need_key!()).join("\n"))),
        1021 => HostOut::Num(encode_key(host.create_element(b))),
        1022 => HostOut::Num(encode_key(host.create_text_node(b))),
        1023 => HostOut::Num(encode_key(host.create_comment(b))),
        1024 => HostOut::Num(encode_key(host.create_document_fragment())),
        1025 => {
            let parent = need_key!();
            let Some(child) = decode_key_str(b) else {
                return HostOut::Num(3);
            };
            HostOut::Num(status_of(host.append_child(parent, child)))
        }
        1026 => {
            let parent = need_key!();
            let Some(child) = decode_key_str(b) else {
                return HostOut::Num(3);
            };
            let sibling = decode_key_str(c);
            HostOut::Num(status_of(host.insert_before(parent, child, sibling)))
        }
        1027 => {
            let parent = need_key!();
            let Some(child) = decode_key_str(b) else {
                return HostOut::Num(3);
            };
            HostOut::Num(status_of(host.remove_child(parent, child)))
        }
        1028 => {
            let parent = need_key!();
            let (Some(new), Some(old)) = (decode_key_str(b), decode_key_str(c)) else {
                return HostOut::Num(3);
            };
            HostOut::Num(status_of(host.replace_child(parent, old, new)))
        }
        1029 => {
            if b.is_empty() {
                return HostOut::Num(0);
            }
            let main = host.document_node();
            let found = match key {
                Some(doc) if Some(doc) != main => find_by_id_in(host, doc, b),
                _ => host.get_element_by_id(b),
            };
            HostOut::Num(encode_key(found))
        }
        1030 => HostOut::Num(encode_key(host.query_selector(need_key!(), b))),
        1031 => HostOut::Str(Some(encode_list(&host.query_selector_all(need_key!(), b)))),
        1032 => {
            let (arg, arg2) = c.split_once('\n').unwrap_or((c, ""));
            HostOut::Str(Some(encode_list(&host.collection_items(
                b,
                need_key!(),
                arg,
                arg2,
            ))))
        }
        1033 => HostOut::Str(host.inner_html(need_key!())),
        1034 => HostOut::Num(i64::from(host.set_inner_html(need_key!(), b))),
        // Record 180: Range.createContextualFragment — host
        // parse with already-started reset on scripts.
        1104 => HostOut::Num(encode_key(
            host.parse_contextual_fragment(need_key!(), b),
        )),
        // Record 180: Element.animate (tok parity) —
        // b = JSON AnimateSpec; returns animation id or -1.
        1105 => {
            let key = need_key!();
            let spec = parse_animate_spec(b);
            HostOut::Num(match spec {
                Some(spec) => host
                    .request_animate(key, spec)
                    .map(|id| id as i64)
                    .unwrap_or(-1),
                None => -1,
            })
        }
        // 1106 waapi_control(a=element, b=id, c=op[/seek ms])
        1106 => {
            let key = need_key!();
            let id: u64 = b.parse().unwrap_or(0);
            let (op_name, arg) = c.split_once(':').unwrap_or((c, ""));
            let op = match op_name {
                "pause" => Some(crate::host::WaapiOp::Pause),
                "play" => Some(crate::host::WaapiOp::Play),
                "cancel" => Some(crate::host::WaapiOp::Cancel),
                "finish" => Some(crate::host::WaapiOp::Finish),
                "seek" => arg.parse::<f32>().ok().map(crate::host::WaapiOp::Seek),
                _ => None,
            };
            if let Some(op) = op {
                host.waapi_control(key, id, op);
            }
            HostOut::Num(0)
        }
        // Record 180: document.write/open/close (tok had
        // none — default-engine gap). 1107 write(b=text),
        // 1108 open, 1109 close; 1/0.
        1107 => HostOut::Num(i64::from(host.document_write(b))),
        1108 => HostOut::Num(i64::from(host.document_open())),
        1109 => HostOut::Num(i64::from(host.document_close())),
        // Stage 1A: window.open/close/name/opener/closed +
        // cross-tab postMessage (b = kind, c = JSON; see
        // window_op). Record-107 DomHost methods, shared with
        // the QuickJS bindings.
        1110 => HostOut::Str(Some(window_op(host, b, c))),
        // 1096 insert_adjacent_html(a,b=position,c=html) 1/0
        // (real-site corpus: example.com s.js; QuickJS parity).
        1096 => HostOut::Num(i64::from(host.insert_adjacent_html(need_key!(), b, c))),
        // 1102 create_element_ns(b=namespace,c=tag) -> handle
        // (renumbered from 1097 at merge: origin/main took
        // 1097/1098 insert_nodes/replace_all_children, 1099
        // MSE, 1100 BroadcastChannel, 1101 svg_geometry)
        1102 => HostOut::Num(encode_key(host.create_element_ns(b, c))),
        // 1103 WAAPI (round R8): b = kind, c = JSON.
        // "animate" {steps:[[offset,[[prop,value],...]],...],
        // duration, delay, easing, iterations (null =
        // infinite), direction, fill} -> host anim id or
        // -1; "control" [id, op, arg] / "cssControl"
        // [name, op, arg] with op pause/play/cancel/
        // finish/seek -> 1; "list" -> JSON
        // [[id|null, name|null, finished], ...]. The same
        // DomHost animation engine the QuickJS bindings
        // forward to (bindings/dom.rs).
        1103 => {
            use crate::host::{AnimateSpec, WaapiOp};
            let key = need_key!();
            let parse_op = |op: &str, arg: &serde_json::Value| match op {
                "pause" => Some(WaapiOp::Pause),
                "play" => Some(WaapiOp::Play),
                "cancel" => Some(WaapiOp::Cancel),
                "finish" => Some(WaapiOp::Finish),
                "seek" => arg.as_f64().map(|ms| WaapiOp::Seek(ms as f32)),
                _ => None,
            };
            match b {
                "animate" => {
                    let Ok(spec) = serde_json::from_str::<serde_json::Value>(c) else {
                        return HostOut::Num(-1);
                    };
                    let steps = spec["steps"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|step| {
                                    let offset = step[0].as_f64()? as f32;
                                    let decls = step[1]
                                        .as_array()
                                        .map(|pairs| {
                                            pairs
                                                .iter()
                                                .filter_map(|pair| {
                                                    Some((
                                                        pair[0].as_str()?.to_string(),
                                                        pair[1].as_str()?.to_string(),
                                                    ))
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    Some((offset, decls))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let animate_spec = AnimateSpec {
                        steps,
                        duration_ms: spec["duration"].as_f64().unwrap_or(0.0) as f32,
                        delay_ms: spec["delay"].as_f64().unwrap_or(0.0) as f32,
                        easing: spec["easing"].as_str().unwrap_or("linear").to_string(),
                        iterations: spec["iterations"].as_f64().map(|n| n as f32),
                        direction: spec["direction"].as_str().unwrap_or("normal").to_string(),
                        fill: spec["fill"].as_str().unwrap_or("none").to_string(),
                    };
                    match host.request_animate(key, animate_spec) {
                        Some(id) => HostOut::Num(id as i64),
                        None => HostOut::Num(-1),
                    }
                }
                "control" => {
                    let Ok(payload) = serde_json::from_str::<serde_json::Value>(c) else {
                        return HostOut::Num(0);
                    };
                    if let (Some(id), Some(op)) = (
                        payload[0].as_u64(),
                        payload[1].as_str().and_then(|op| parse_op(op, &payload[2])),
                    ) {
                        host.waapi_control(key, id, op);
                    }
                    HostOut::Num(1)
                }
                "cssControl" => {
                    let Ok(payload) = serde_json::from_str::<serde_json::Value>(c) else {
                        return HostOut::Num(0);
                    };
                    if let (Some(name), Some(op)) = (
                        payload[0].as_str(),
                        payload[1].as_str().and_then(|op| parse_op(op, &payload[2])),
                    ) {
                        host.css_animation_control(key, name, op);
                    }
                    HostOut::Num(1)
                }
                "list" => {
                    let infos: Vec<serde_json::Value> = host
                        .get_animations(key)
                        .into_iter()
                        .map(|info| serde_json::json!([info.id, info.name, info.finished]))
                        .collect();
                    HostOut::Str(Some(
                        serde_json::to_string(&infos).unwrap_or_else(|_| "[]".to_string()),
                    ))
                }
                _ => HostOut::Num(0),
            }
        }
        // 1097 insert_nodes(a=parent,b=before handle|"",c=handles)
        // status; 1098 replace_all_children(a=parent,c=handles)
        // status (observer record: coalesced ParentNode ops).
        1097 => {
            let parent = need_key!();
            let nodes: Vec<DomKey> = c.split_whitespace().filter_map(decode_key_str).collect();
            HostOut::Num(status_of(host.insert_nodes(
                parent,
                decode_key_str(b),
                &nodes,
            )))
        }
        1098 => {
            let parent = need_key!();
            let nodes: Vec<DomKey> = c.split_whitespace().filter_map(decode_key_str).collect();
            HostOut::Num(status_of(host.replace_all_children(parent, &nodes)))
        }
        1035 => HostOut::Num(encode_key(host.clone_node(need_key!(), b == "1"))),
        1036 => {
            let key = need_key!();
            let matched = host
                .document_node()
                .is_some_and(|root| host.query_selector_all(root, b).contains(&key));
            HostOut::Num(i64::from(matched))
        }
        // Stage B (events): click activation + focus state.
        1037 => HostOut::Num(i64::from(host.is_disabled(need_key!()))),
        1038 => HostOut::Str(host.input_type(need_key!())),
        1039 => HostOut::Num(match host.form_checked(need_key!()) {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        }),
        1040 => HostOut::Num(i64::from(host.set_form_checked(need_key!(), b == "1"))),
        1041 => HostOut::Num(encode_key(host.form_owner(need_key!()))),
        1042 => HostOut::Num(encode_key(host.active_element())),
        1043 => HostOut::Num(i64::from(host.focus_element(need_key!()))),
        1044 => {
            host.blur_element();
            HostOut::Num(1)
        }
        // Stage C: CSSOM style + geometry.
        1045 => HostOut::Str(host.style_text(need_key!())),
        1046 => HostOut::Num(i64::from(host.set_style_text(need_key!(), b))),
        1049 => HostOut::Str(Some(
            serde_json::to_string(&host.computed_styles(need_key!()))
                .unwrap_or_else(|_| "[]".to_string()),
        )),
        1050 => HostOut::Str(host.computed_style(need_key!(), b)),
        1051 => HostOut::Str(
            host.geometry(need_key!())
                .map(|g| serde_json::json!([g.x, g.y, g.width, g.height]).to_string()),
        ),
        // Record 182: SVG getBBox/getComputedTextLength.
        1101 => HostOut::Str(host.svg_geometry(need_key!()).map(|(g, length)| {
            serde_json::json!([g.x, g.y, g.width, g.height, length]).to_string()
        })),
        1052 => HostOut::Str(host.box_metrics(need_key!()).map(|m| {
            serde_json::json!({
                "x": m.x, "y": m.y, "width": m.width, "height": m.height,
                "borderTop": m.border_top, "borderLeft": m.border_left,
                "borderRight": m.border_right,
                "borderBottom": m.border_bottom,
                "clientWidth": m.client_width,
                "clientHeight": m.client_height,
                "scrollWidth": m.scroll_width,
                "scrollHeight": m.scroll_height,
                "scrollTop": m.scroll_top, "scrollLeft": m.scroll_left,
                "offsetTop": m.offset_top, "offsetLeft": m.offset_left,
                "offsetParent": encode_key(m.offset_parent),
            })
            .to_string()
        })),
        1053 => {
            let key = need_key!();
            let x = b.parse::<f64>().unwrap_or(f64::NAN);
            let y = c.parse::<f64>().unwrap_or(f64::NAN);
            HostOut::Num(i64::from(host.set_scroll_offset(key, x, y)))
        }
        1054 => {
            let x = b.parse::<f64>().unwrap_or(f64::NAN);
            let y = c.parse::<f64>().unwrap_or(f64::NAN);
            host.request_viewport_scroll(x, y);
            HostOut::Num(1)
        }
        // Stage G: forms/inputs (generic JSON op).
        1071 => HostOut::Str(Some(form_op(host, key, b, c))),
        // Stage H: canvas 2d (generic JSON op). A stale key
        // reads unsupported; the prelude shapes the QuickJS
        // TypeError from its own handle check where needed.
        1072 => HostOut::Str(Some(match key {
            Some(k) if host.validate(k) => canvas_op(host, k, b),
            _ => "{\"kind\":\"unsupported\"}".to_string(),
        })),
        // Stage I: observers (generic JSON op).
        1073 => HostOut::Str(Some(observer_op(host, key, b, c))),
        // Stage J: shadow DOM. The numeric trio is what the
        // prelude's propagation/retarget walk reads per node;
        // the rest ride the generic JSON op.
        1074 => HostOut::Num(encode_key(host.shadow_host(need_key!()))),
        1075 => HostOut::Num(encode_key(host.assigned_slot(need_key!()))),
        1076 => HostOut::Num(i64::from(host.is_shadow_root(need_key!()))),
        1077 => HostOut::Str(Some(shadow_op(host, need_key!(), b, c))),
        // 1092: innerText -- same walk as the QuickJS getter
        // (bindings::dom::inner_text_of_host); stale/no host
        // reads "" in the prelude, QuickJS shape.
        1092 => HostOut::Str(Some(crate::bindings::dom::inner_text_of_host(
            host,
            need_key!(),
        ))),
        _ => HostOut::Num(-1),
    }
}

/// The generic host ABI entry point (stage A; op table above).
/// `b`/`c` are `(ptr, len)` UTF-8 args, `out` the copy-out
/// buffer. No host installed, an unknown op, or a panicking host
/// method returns -1 (absent) — this never crashes the realm.
///
/// # Safety (caller contract)
/// `b`/`c` must point at `b_len`/`c_len` readable bytes (null
/// only when the length is 0); `out` at `cap` writable bytes
/// (null only when `cap` is 0). tok-js's `__tokHost` bridge is
/// the only producer.
#[unsafe(no_mangle)]
pub extern "C" fn pluto_host_call(
    op: i64,
    a: i64,
    b: *const u8,
    b_len: i64,
    c: *const u8,
    c_len: i64,
    out: *mut u8,
    cap: i64,
) -> i64 {
    if op == 1001 {
        return if has_dom_host() {
            DOM_HOST_GENERATION.load(std::sync::atomic::Ordering::SeqCst) as i64
        } else {
            0
        };
    }
    // SAFETY: caller contract of read_str.
    let b = unsafe { read_str(b, b_len) }.to_string();
    // SAFETY: caller contract of read_str.
    let c = unsafe { read_str(c, c_len) }.to_string();
    // Stage C/D ops answered from realm state, no DomHost
    // needed (see the op table): CSS property knowledge,
    // viewport metrics, media queries, and the loop clock /
    // scheduling. String answers copy out like dispatch's.
    let realm_out: Option<HostOut> = match op {
        1078 => {
            STAGE_IJ_ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
            Some(HostOut::Num(1))
        }
        1047 => Some(HostOut::Num(i64::from(
            pluto_css::KNOWN_PROPERTIES.contains(&b.as_str()),
        ))),
        // 1 = store it (no grammar, or grammar-valid), 0 = a
        // grammar-checked property with an invalid value: the
        // QuickJS styleSet/setProperty silent-ignore.
        1048 => Some(HostOut::Num(i64::from(
            pluto_css::grammar_checked_value(&b, &c).is_none_or(|v| v),
        ))),
        1055 => {
            let state = dom_lock();
            Some(HostOut::Str(Some(
                serde_json::json!([
                    state.viewport_width,
                    state.viewport_height,
                    state.device_pixel_ratio
                ])
                .to_string(),
            )))
        }
        1056 => Some(HostOut::Num(i64::from({
            let state = dom_lock();
            pluto_html::media_matches_with_dpr(
                &b,
                state.viewport_width as f32,
                state.device_pixel_ratio as f32,
            )
        }))),
        1057 => Some(HostOut::Str(Some(
            with_loop_state(|state| state.now_ms()).to_string(),
        ))),
        1058 => {
            let delay = b.parse::<f64>().unwrap_or(f64::NAN);
            Some(HostOut::Num(with_loop_state(|state| {
                state.schedule_timer(delay, c == "interval", c == "idle") as i64
            })))
        }
        1059 => Some(HostOut::Num(i64::from(with_loop_state(|state| {
            state.cancel_timer(b.parse::<u64>().unwrap_or(0))
        })))),
        1060 => Some(HostOut::Num(
            with_loop_state(|state| state.register_raf()) as i64
        )),
        1061 => Some(HostOut::Num(i64::from(with_loop_state(|state| {
            state.cancel_raf(b.parse::<u64>().unwrap_or(0))
        })))),
        // Stage E: fetch/XHR through the installed backend.
        1062 => Some(HostOut::Num(fetch_start(&b))),
        1063 => Some(HostOut::Num(i64::from(fetch_cancel(
            b.parse::<u64>().unwrap_or(0),
        )))),
        // Stage F: storage / cookie / history / URL resolve.
        1064 => Some(HostOut::Str(Some(storage_op(&b, &c)))),
        1065 => Some(HostOut::Str(Some(
            with_dom_host(|host| host.document_cookie().unwrap_or_default()).unwrap_or_default(),
        ))),
        // 1 = host present (its bool is ignored, QuickJS
        // shape), 0 = no host (prelude throws TypeError).
        1066 => Some(HostOut::Num(i64::from(
            with_dom_host(|host| {
                host.set_document_cookie(&b);
            })
            .is_some(),
        ))),
        1067 => Some(HostOut::Str(Some(history_info()))),
        1068 => Some(HostOut::Str(Some(history_push_replace(&b)))),
        1069 => Some(HostOut::Num(history_traversal(
            b.parse::<i32>().unwrap_or(0),
        ))),
        1070 => Some(HostOut::Str(Some(resolve_url(&b)))),
        // Stage L: URL/text-decoder/random/websocket/misc.
        1079 => Some(HostOut::Str(Some(url_op(&b, &c)))),
        1080 => Some(HostOut::Str(Some(text_decode_op(&b, &c)))),
        1081 => Some(HostOut::Str(Some(random_op(&b)))),
        1082 => Some(HostOut::Str(Some(ws_op(&b, &c)))),
        1083 => Some(HostOut::Str(Some(misc_op(&b)))),
        // Stage M: idb/subtle/media/webgl/sw+cache/image/fonts.
        1084 => Some(HostOut::Str(Some(idb_op(&b, &c)))),
        1085 => Some(HostOut::Str(Some(subtle_op(&b, &c)))),
        1086 => Some(HostOut::Str(Some(media_op(a, &b, &c)))),
        1087 => Some(HostOut::Str(Some(webgl_op(a, &b, &c)))),
        1088 => Some(HostOut::Str(Some(sw_op(&b, &c)))),
        1089 => Some(HostOut::Str(Some(image_op(a, &b, &c)))),
        1090 => Some(HostOut::Str(Some(fonts_op()))),
        1091 => Some(HostOut::Str(Some(worker_eval_op(&b, &c)))),
        1093 => Some(HostOut::Str(Some(permissions_op(&b, &c)))),
        // Worker child processes: 1094 page-side control,
        // 1095 child-side RPC bridge (tok_worker.rs).
        1094 => Some(HostOut::Str(Some(worker_control_op(&b, &c)))),
        1095 => Some(HostOut::Str(Some(worker_rpc_op(&b, &c)))),
        // MSE record: MediaSource/SourceBuffer host.
        1099 => Some(HostOut::Str(Some(mse_op(&b, &c)))),
        // Record 182: BroadcastChannel bus bridge.
        1100 => Some(HostOut::Str(Some(broadcast_op(&b, &c)))),
        // Round R16: OPFS host (registry.opfsHost).
        1104 => Some(HostOut::Str(Some(opfs_op(&b, &c)))),
        // Round R19: WebCodecs host (registry.webCodecsHost).
        1105 => Some(HostOut::Str(Some(webcodecs_op(&b, &c)))),
        // Stage 5b: host completion (registry.hostCompletion).
        1111 => Some(HostOut::Str(Some(host_completion_op(&b, &c)))),
        _ => None,
    };
    if let Some(out_value) = realm_out {
        return match out_value {
            HostOut::Num(n) => n,
            HostOut::Str(Some(text)) => {
                // SAFETY: caller contract of copy_out.
                unsafe { copy_out(&text, out, cap) }
            }
            HostOut::Str(None) => -1,
        };
    }
    let mut guard = dom_host_lock();
    let Some(host) = guard.as_deref_mut() else {
        return -1;
    };
    // A host method panicking on a forged handle must not unwind
    // across the C ABI into tok-js; report absent instead. The
    // host may be left mid-mutation — the same exposure the
    // QuickJS bindings have when a host method panics, minus the
    // process abort.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dispatch(host, op, a, &b, &c)
    }));
    match result {
        Ok(HostOut::Num(n)) => n,
        Ok(HostOut::Str(Some(s))) => {
            // SAFETY: caller contract of copy_out.
            unsafe { copy_out(&s, out, cap) }
        }
        Ok(HostOut::Str(None)) | Err(_) => -1,
    }
}

// --- production tab driving (flip blocker 1, 2026-12-16) ---
//
// Shell-side delivery into the tok realm, mirroring the
// TabJs entry points the renderer calls: image load outcomes,
// media candidate/track delivery + tick, WebSocket events
// pushed by the shell pump, observer targets, selection from
// drag points, current-script and permissions backend slots.
// Event firing itself stays in the prelude dispatch walk
// (TokTabJs fires the returned event names at the element).

static PERMISSIONS_BACKEND: Mutex<
    Option<Arc<dyn crate::bindings::permissions::PermissionsBackend>>,
> = Mutex::new(None);

/// Install the profile permissions backend; op 1093
/// (`permissions_op`) serves query/persist/persisted from it.
pub fn set_permissions_backend(backend: Arc<dyn crate::bindings::permissions::PermissionsBackend>) {
    *PERMISSIONS_BACKEND
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(backend);
}

static CURRENT_SCRIPT: Mutex<Option<DomKey>> = Mutex::new(None);

/// Record the parser-inserted script element currently
/// executing (`document.currentScript` host side).
pub fn set_current_script(key: Option<DomKey>) {
    *CURRENT_SCRIPT.lock().unwrap_or_else(|e| e.into_inner()) = key;
}

pub fn current_script() -> Option<DomKey> {
    *CURRENT_SCRIPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Queue a shell-pumped WebSocket event for the realm pump
/// (production: the broker delivers WsEvents to the tab;
/// QuickJS `TabJs::deliver_ws_event` shape).
pub fn queue_ws_event(event: crate::bindings::websocket::WsEvent) {
    with_ws_state(|state| state.queue.push_back(event));
}

/// Any queued host work the realm pump can run (fetch/ws/sw/
/// worker events, timers). Open-but-quiet sockets and
/// in-flight fetches with no event queued are not work.
pub fn has_pending_work() -> bool {
    has_pending_fetch()
        || has_pending_ws()
        || has_pending_sw()
        || has_pending_worker_eval()
        || has_pending_worker_event()
        || with_loop_state(|state| state.has_work())
}

/// Live dedicated workers: child processes not yet
/// terminated/closed (the QuickJS `live_worker_count`
/// shape; closure-fallback workers count while their
/// scope is live).
pub fn live_worker_count() -> usize {
    #[cfg(feature = "tok-js")]
    {
        crate::tok_worker::live_worker_count()
    }
    #[cfg(not(feature = "tok-js"))]
    {
        0
    }
}

/// Image load outcome from the shell image store: mark
/// complete with intrinsic size (the caller fires `load`).
pub fn notify_image_loaded(target: DomKey, width: u32, height: u32) {
    let handle = encode_key(Some(target));
    let mut guard = IMAGE_STATES.lock().unwrap_or_else(|e| e.into_inner());
    let states = guard.get_or_insert_with(std::collections::HashMap::new);
    let state = states.entry(handle).or_default();
    state.complete = true;
    state.width = width;
    state.height = height;
    if state.current_src.is_empty() {
        state.current_src = with_dom_host(|host| host.get_attribute(target, "src"))
            .flatten()
            .map(|src| resolve_url(&src))
            .unwrap_or_default();
    }
}

/// Image load failure: complete with zero size (caller
/// fires `error`).
pub fn notify_image_failed(target: DomKey) {
    notify_image_loaded(target, 0, 0);
}

fn media_try_next_candidate(handle: i64, key: DomKey) -> Vec<String> {
    let request = with_media_states(|states| {
        let state = states.get_mut(&handle)?;
        let next = state.candidate_idx.map(|i| i + 1).unwrap_or(0);
        match state.candidates.get(next).cloned() {
            Some(candidate) => {
                state.candidate_idx = Some(next);
                state.current_src = candidate.url.clone();
                let fetch = state.preload != "none" || state.load_forced;
                state.loading = fetch;
                if fetch {
                    state.load_forced = false;
                    Some(candidate)
                } else {
                    state.session.set_network_idle();
                    None
                }
            }
            None => {
                state.loading = false;
                state.session.no_source();
                state.load_forced = false;
                None
            }
        }
    });
    if let Some(candidate) = request {
        with_dom_host(|host| {
            let base = host.document_url().unwrap_or_default();
            host.request_media(key, &candidate.url, &base, &candidate.mime);
        });
    }
    with_media_states(|states| {
        states
            .get_mut(&handle)
            .map(media_event_names)
            .unwrap_or_default()
    })
}

/// Deliver one media candidate's bytes (renderer fetch
/// outcome). Returns event names to fire at the element, in
/// order — the `bindings::media::deliver_media_bytes` shape
/// over the tok media states. Autoplay: muted autoplay
/// starts; unmuted autoplay waits for a gesture (the
/// activation cell is not yet shared with this path —
/// documented divergence from QuickJS).
pub fn deliver_media(
    target: DomKey,
    bytes: Vec<u8>,
    mime: String,
    origin_clean: bool,
    cors_approved: bool,
) -> Vec<String> {
    let handle = encode_key(Some(target));
    let unsupported = with_media_states(|states| {
        let Some(state) = states.get_mut(&handle) else {
            return false;
        };
        state.loading = false;
        state.cors_approved = cors_approved;
        state.session.load(bytes, &mime, origin_clean);
        state
            .session
            .error()
            .map(|(code, _)| code == pluto_media::MEDIA_ERR_SRC_NOT_SUPPORTED)
            .unwrap_or(false)
    });
    if unsupported {
        with_media_states(|states| {
            if let Some(state) = states.get_mut(&handle) {
                state.session.clear_failure();
            }
        });
        return media_try_next_candidate(handle, target);
    }
    with_media_states(|states| {
        if let Some(state) = states.get_mut(&handle)
            && state.autoplay
            && state.session.muted()
        {
            state.session.play();
        }
    });
    with_media_states(|states| {
        states
            .get_mut(&handle)
            .map(media_event_names)
            .unwrap_or_default()
    })
}

/// Media candidate fetch failure: next candidate or
/// NETWORK_NO_SOURCE. Returns event names to fire.
pub fn notify_media_failed(target: DomKey, _reason: &str) -> Vec<String> {
    let handle = encode_key(Some(target));
    with_media_states(|states| {
        if let Some(state) = states.get_mut(&handle) {
            state.loading = false;
        }
    });
    media_try_next_candidate(handle, target)
}

/// Deliver a `<track>` file's bytes into the session.
pub fn deliver_track(target: DomKey, track_idx: usize, bytes: Vec<u8>) {
    let handle = encode_key(Some(target));
    let meta = with_media_states(|states| {
        states
            .get(&handle)
            .and_then(|state| state.track_elements.get(track_idx).cloned())
    });
    let Some((_, kind, label, language, is_default)) = meta else {
        return;
    };
    let kind = match kind.as_str() {
        "captions" => pluto_media::TrackKind::Captions,
        "descriptions" => pluto_media::TrackKind::Descriptions,
        "chapters" => pluto_media::TrackKind::Chapters,
        "metadata" => pluto_media::TrackKind::Metadata,
        _ => pluto_media::TrackKind::Subtitles,
    };
    let vtt = String::from_utf8_lossy(&bytes);
    with_media_states(|states| {
        if let Some(state) = states.get_mut(&handle) {
            let _ = state.session.add_track_vtt_with_mode(
                kind,
                label,
                language,
                &vtt,
                if is_default { "showing" } else { "disabled" },
            );
        }
    });
}

/// Track fetch failure: cue-less, media plays on.
pub fn notify_track_failed(_target: DomKey, _track_idx: usize) {}

/// Advance every media session one tick. Returns presented
/// frames plus (element, event) pairs to fire.
pub fn media_tick() -> (Vec<(DomKey, pluto_ipc::VideoFrame)>, Vec<(DomKey, String)>) {
    let handles: Vec<i64> = with_media_states(|states| states.keys().copied().collect());
    let mut frames = Vec::new();
    let mut events = Vec::new();
    for handle in handles {
        let Some(key) = decode_key(handle) else {
            continue;
        };
        let frame = with_media_states(|states| {
            states
                .get_mut(&handle)
                .and_then(|state| state.session.advance().presented_frame)
        });
        if let Some(mut frame) = frame {
            frame.element_id = key.data().as_ffi();
            frames.push((key, frame));
        }
        for ev in with_media_states(|states| {
            states
                .get_mut(&handle)
                .map(media_event_names)
                .unwrap_or_default()
        }) {
            events.push((key, ev));
        }
    }
    (frames, events)
}

/// Intrinsic video sizes for layout.
pub fn media_intrinsic_sizes() -> std::collections::HashMap<DomKey, (u32, u32, bool)> {
    with_media_states(|states| {
        let mut out = std::collections::HashMap::new();
        for (handle, state) in states.iter() {
            if let (Some(key), Some((w, h))) = (decode_key(*handle), state.session.video_size()) {
                out.insert(key, (w, h, state.session.has_frame()));
            }
        }
        out
    })
}

/// ResizeObserver targets the shell should measure. The tok
/// registries live in the prelude; until a targets export
/// exists the shell step is driven by
/// `run_resize_observers` gathering from DomHost geometry
/// directly, so this reports empty and the renderer takes
/// the tok branch (see renderer observer steps).
pub fn resize_observation_targets() -> Vec<(u64, DomKey, crate::observers::ResizeBoxKind)> {
    Vec::new()
}

pub fn intersection_observation_targets()
-> Vec<(u64, DomKey, Option<DomKey>, crate::observers::RootMargin)> {
    Vec::new()
}

/// Install a drag selection from page points via the host's
/// layout boundaries (QuickJS `set_selection_from_points`).
#[cfg(feature = "tok-js")]
pub fn set_selection_from_points(
    realm: &mut crate::tok_realm::TokJsRealm,
    anchor: (f32, f32),
    focus: (f32, f32),
) -> bool {
    let boundaries = with_dom_host(|host| {
        host.selection_boundaries(
            (anchor.0 as f64, anchor.1 as f64),
            (focus.0 as f64, focus.1 as f64),
        )
    })
    .flatten();
    match boundaries {
        Some((anchor, focus)) => realm.set_selection_from_boundaries(anchor, focus),
        None => false,
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;

    /// Erin 2026-12-23: first run has no tok-snapshot.bin;
    /// that is Missing (silent), not a startup error. A
    /// present-but-corrupt file stays Failed via validate.
    #[test]
    fn snapshot_missing_file_is_missing_not_failed() {
        let path = std::env::temp_dir().join(format!(
            "pluto-no-snapshot-{}-tok-snapshot.bin",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        assert!(matches!(
            snapshot_load_file_from(&path),
            Err(SnapshotLoadError::Missing)
        ));
    }

    /// Emit `double f(double *args) { return args[0] + args[1]; }`
    /// by hand, seal it W^X, and call it through the trampoline —
    /// exactly the shape tok-js's JIT produces.
    #[test]
    fn alloc_seal_call_round_trip() {
        // movsd xmm0,[rdi]; addsd xmm0,[rdi+8]; ret
        let code: [u8; 12] = [
            0xF2, 0x0F, 0x10, 0x07, // movsd xmm0, [rdi]
            0xF2, 0x0F, 0x58, 0x47, 0x08, // addsd xmm0, [rdi+8]
            0xC3, // ret
            0x90, 0x90,
        ];
        let ptr = tok_jit_alloc(code.len() as i64);
        assert!(!ptr.is_null());
        // SAFETY: ptr is a fresh RW mapping of at least code.len().
        unsafe {
            core::ptr::copy_nonoverlapping(code.as_ptr(), ptr as *mut u8, code.len());
        }
        assert_eq!(tok_jit_seal(ptr, code.len() as i64), 0);
        let mut args = [40.0f64, 2.0];
        assert_eq!(tok_jit_call_d(ptr, args.as_mut_ptr()), 42.0);
        // Sealed memory is RX: a second seal is a no-op success,
        // and bad inputs are refused, not crashed on.
        assert_eq!(tok_jit_seal(ptr, code.len() as i64), 0);
        assert_eq!(tok_jit_seal(core::ptr::null_mut(), 16), -1);
        assert!(tok_jit_alloc(0).is_null());
        assert!(tok_jit_call_d(core::ptr::null_mut(), args.as_mut_ptr()).is_nan());
    }

    /// Every libm id js.tok's JIT can ask for (1..=24) resolves
    /// to a callable helper; unknown ids return 0 so jitMathCode
    /// degrades to the interpreter instead of emitting a call
    /// through a null address. Ids 13..=24 are the complete-Math
    /// additions (tok-js c792a78): hypot/log2/log10/log1p/expm1/
    /// cbrt/sinh/cosh/tanh/asinh/acosh/atanh.
    #[test]
    fn libm_addr_ids_1_to_24_resolve_and_compute() {
        for id in 1..=24 {
            assert_ne!(tok_libm_addr(id), 0, "libm id {id} unresolved");
        }
        for id in [0, 25, -1] {
            assert_eq!(tok_libm_addr(id), 0, "libm id {id} must be unknown");
        }
        // SAFETY: ids checked non-zero above; signatures match
        // jit_shim.c (13 hypot is the only two-arg addition).
        let call1 = |id: i64, x: f64| -> f64 {
            let f: extern "C" fn(f64) -> f64 =
                unsafe { core::mem::transmute(tok_libm_addr(id) as usize) };
            f(x)
        };
        let hypot: extern "C" fn(f64, f64) -> f64 =
            unsafe { core::mem::transmute(tok_libm_addr(13) as usize) };
        assert_eq!(hypot(3.0, 4.0), 5.0);
        assert_eq!(hypot(f64::INFINITY, f64::NAN), f64::INFINITY);
        assert_eq!(call1(14, 8.0), 3.0); // log2
        assert_eq!(call1(15, 1000.0), 3.0); // log10
        assert_eq!(call1(16, 0.0), 0.0); // log1p
        assert!((call1(16, 1.0) - core::f64::consts::LN_2).abs() < 1e-15);
        assert_eq!(call1(17, 0.0), 0.0); // expm1
        assert!((call1(17, 1.0) - (core::f64::consts::E - 1.0)).abs() < 1e-15);
        assert_eq!(call1(18, 27.0), 3.0); // cbrt exact cube
        assert_eq!(call1(18, -8.0), -2.0);
        assert_eq!(call1(19, 0.0), 0.0); // sinh
        assert_eq!(call1(20, 0.0), 1.0); // cosh
        assert_eq!(call1(21, 0.0), 0.0); // tanh
        assert_eq!(call1(22, 0.0), 0.0); // asinh
        assert_eq!(call1(23, 1.0), 0.0); // acosh
        assert_eq!(call1(24, 0.0), 0.0); // atanh
        // Round-trip a hyperbolic pair against the identity
        // cosh^2 - sinh^2 = 1 so a swapped id cannot pass.
        let (s, c) = (call1(19, 0.7), call1(20, 0.7));
        assert!((c * c - s * s - 1.0).abs() < 1e-15);
        assert!((call1(22, s) - 0.7).abs() < 1e-15);
        assert!((call1(23, c) - 0.7).abs() < 1e-15);
        assert!((call1(24, call1(21, 0.7)) - 0.7).abs() < 1e-15);
    }
}
