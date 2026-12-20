//! Tok-js worker + service-worker child-process realms.
//!
//! Tok-js is one realm per process, so a dedicated worker
//! or service worker on the tok engine is a child process
//! re-executing the host binary with `--tok-worker`,
//! speaking length-prefixed JSON frames over stdin/stdout
//! (direct spawn) or an inherited socketpair fd (helper
//! spawn). The child installs the full DOM prelude, then
//! `tok/worker_prelude.js` turns the page realm into a
//! worker realm (self === globalThis, window/document/
//! Worker deleted, worker location/navigator, message
//! registry, SW registration/clients/FetchEvent), then the
//! worker script runs. Fetch/IDB/caches/clients RPC back
//! to the parent, which executes the real backends
//! (dedicated: tab fetch backend; SW: bypass backend;
//! IDB: process-global; caches: `SwManager::backend()` at
//! the script origin) -- CORS/CSP/interception decisions
//! never move into the child.
//!
//! Spawn seam: the production renderer is seccomp-
//! sandboxed (`execve`/`fork` kill the process), so it
//! cannot spawn children directly. Spawning sits behind
//! an installable [`WorkerSpawner`]: the default direct
//! `current_exe` spawn serves headless/tests/in-process;
//! production installs a helper spawner over a socketpair
//! fd inherited before the sandbox, and the shell-spawned
//! helper (`--tok-worker-helper <fd>`, same binary) spawns
//! `--tok-worker` children on request and passes the
//! child socket back with SCM_RIGHTS. Terminate/reap of
//! helper-spawned children is the helper's job (the
//! renderer has no kill/wait either). A renderer with no
//! helper fd installs an unavailable spawner: spawn fails
//! logged and the fallbacks below engage -- the renderer
//! never attempts a direct exec.
//!
//! Sandbox: the child installs its own confinement
//! after realm+overlay init and before the worker
//! script -- user/mount/net/ipc/uts namespaces, fd
//! close (RPC transport only), empty chroot (tz binds
//! ro), landlock, capability drop, rlimits,
//! no-new-privs, seccomp errno allow-list (no socket/
//! connect/exec/fork/ptrace/kill; clone thread-only).
//! Spawn hardening (both paths): env scrub, cwd `/`,
//! setsid, rlimits; helper-spawned workers also carry
//! PR_SET_PDEATHSIG (helper main thread is the spawner;
//! direct path relies on RPC EOF -- pdeathsig fires on
//! spawner-thread death and direct spawns are transient
//! threads). The child reports layers+escape probes in
//! a `sandboxReport` frame; required-layer failure
//! exits before execution and the parent deopts logged
//! (also re-validated at `ready`). No `--no-sandbox`
//! hatch on this path.
//!
//! Fallbacks, never a dead page: dedicated spawn failure
//! or parse gap re-runs the script in the page realm's
//! shadowed-globals closure deopt (stage M); service
//! worker spawn failure or parse gap before execution
//! deopts to the QuickJS worker thread. Both log.
//!
//! Entry: hosts call [`run_child_if_requested`] before any
//! GUI/renderer setup (pluto-embed re-exports it,
//! pluto-browser checks it in `run()`). Executable
//! resolution: `PLUTO_TOK_WORKER_EXE`, else `current_exe`.
//! Tests point the env var at the `tok_worker_host`
//! example binary.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::bindings::fetch::{FetchBackend, FetchRequest, FetchStreamEvent};
use crate::bindings::service_worker::{SwFetchOutcome, SwManager};
use crate::bindings::worker::CloneValue;
use crate::tok_host::{b64_decode, b64_encode, clone_value_from_json, json_text};

/// Largest single frame (clone/cache/fetch bodies cross
/// base64 in JSON; 64 MiB is far past any cache quota).
const MAX_FRAME: usize = 64 * 1024 * 1024;
/// How long a spawn waits for the child's ready/parse
/// verdict before treating it as a spawn failure (child
/// startup + top-level script under its 5 s budget).
const READY_TIMEOUT: Duration = Duration::from_secs(15);
/// Live-worker idle grace for `run_until_idle`: a quiet
/// worker does not pin the page loop, but a just-spawned
/// or just-active one gets this long to answer before the
/// loop calls itself idle (QuickJS grants 300 ms; a child
/// process start in a debug build needs more).
const WORKER_GRACE: Duration = Duration::from_millis(1500);

// ------------------------------------------------------------ frames

fn write_frame(writer: &mut dyn Write, frame: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(frame).unwrap_or_default();
    let len = (bytes.len() as u32).to_le_bytes();
    writer.write_all(&len)?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn read_frame(reader: &mut dyn Read) -> Option<Value> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).ok()?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME {
        return None;
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

/// Shared frame writer (parent reader/helper threads and
/// the owning handle all write).
#[derive(Clone)]
pub struct FrameWriter {
    inner: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl FrameWriter {
    fn new(writer: Box<dyn Write + Send>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(writer)),
        }
    }

    pub fn send(&self, frame: &Value) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        write_frame(&mut **guard, frame).is_ok()
    }
}

// ------------------------------------------------------------ spawn hardening

/// Environment variables a worker child may inherit. The
/// snapshot path is the only Pluto state it needs (read
/// during realm init, before the sandbox); TZ/locale keep
/// `Date`/`Intl` honest. Everything else -- profile paths,
/// tokens, loader knobs -- is scrubbed at spawn.
const WORKER_ENV_WHITELIST: &[&str] = &[
    "PLUTO_TOK_SNAPSHOT_FILE",
    "PLUTO_JS_ENGINE",
    "PLUTO_RENDERER_EXE",
    "HOME",
    "TZ",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
];

/// Resource ceilings applied in `pre_exec` (and re-applied
/// by the child's own sandbox layers): a worker realm is
/// a 64 MiB arena plus JIT code and thread stacks, so
/// 4 GiB of address space is generous; it writes no files
/// at all (`FSIZE` 64 MiB -- not 0: stderr may be a
/// regular file, and FSIZE 0 would SIGXFSZ-kill the
/// child on its first log line; no core dumps); 256 fds cover the
/// RPC socket, stdio, and thread/runtime anon fds.
const WORKER_RLIMIT_AS: u64 = 4 << 30;
const WORKER_RLIMIT_CPU_SECS: u64 = 600;
const WORKER_RLIMIT_NOFILE: u64 = 256;
const WORKER_RLIMIT_NPROC: u64 = 1024;

fn set_rlimit_capped(resource: u32, target: u64) -> std::io::Result<()> {
    let mut cur = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(resource, &mut cur) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let target = if cur.rlim_max == libc::RLIM_INFINITY {
        target
    } else {
        target.min(cur.rlim_max)
    };
    if cur.rlim_cur == target && cur.rlim_max == target {
        return Ok(());
    }
    let lim = libc::rlimit {
        rlim_cur: target as libc::rlim_t,
        rlim_max: target as libc::rlim_t,
    };
    if unsafe { libc::setrlimit(resource, &lim) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Lower `resource` toward `target`, never below the
/// current soft limit (`RLIMIT_NPROC` counts threads per
/// real uid system-wide; a busy desktop must not make a
/// worker fail to spawn its reader thread).
fn lower_rlimit_toward(resource: u32, target: u64) -> std::io::Result<()> {
    let mut cur = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(resource, &mut cur) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if cur.rlim_cur <= target {
        return Ok(());
    }
    set_rlimit_capped(resource, target)
}

fn install_worker_rlimits() -> std::io::Result<()> {
    set_rlimit_capped(libc::RLIMIT_AS, WORKER_RLIMIT_AS)?;
    set_rlimit_capped(libc::RLIMIT_CPU, WORKER_RLIMIT_CPU_SECS)?;
    set_rlimit_capped(libc::RLIMIT_NOFILE, WORKER_RLIMIT_NOFILE)?;
    lower_rlimit_toward(libc::RLIMIT_NPROC, WORKER_RLIMIT_NPROC)?;
    set_rlimit_capped(libc::RLIMIT_FSIZE, 64 << 20)?;
    set_rlimit_capped(libc::RLIMIT_CORE, 0)?;
    Ok(())
}

/// Harden a `--tok-worker` spawn (direct and helper paths
/// both): scrubbed environment, cwd `/`, and in
/// `pre_exec` -- new session (no controlling terminal),
/// `PR_SET_NO_NEW_PRIVS`, and the rlimits above. A
/// `pre_exec` failure fails the spawn, which deopts
/// logged -- never an unhardened child.
///
/// `pdeathsig` is armed only on the helper spawn path:
/// `PR_SET_PDEATHSIG` fires on parent *thread* death,
/// and the helper's main thread (the spawner) lives for
/// the helper's whole life, so helper death SIGKILLs
/// workers even if a socket somehow stays open. The
/// direct path spawns from a transient thread, where
/// pdeathsig would kill healthy workers when that
/// thread returns; there parent death closes the RPC
/// pipes and the child's reader EOF exits it (same for
/// the helper itself: renderer socket EOF).
fn harden_worker_command(command: &mut std::process::Command, pdeathsig: bool) {
    use std::os::unix::process::CommandExt;
    command.env_clear();
    for key in WORKER_ENV_WHITELIST {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command.current_dir("/");
    // SAFETY: pre_exec runs post-fork/pre-exec in the
    // child; the closure calls only async-signal-safe
    // libc wrappers on stack values.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Writes past RLIMIT_FSIZE must fail, not kill.
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            if pdeathsig && libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            install_worker_rlimits()
        });
    }
}

/// Harden the shell-side `--tok-worker-helper` spawn.
/// The helper is trusted broker code (it runs no page JS
/// and its spawn frame carries no exe/args), so it keeps
/// exec/clone -- but it still gets a scrubbed environment
/// (plus the explicit `envs` the shell passes), cwd `/`,
/// no-new-privs, and rlimits. No pdeathsig: the shell
/// spawns from a transient thread and pdeathsig fires
/// on thread death; renderer-socket EOF is the helper's
/// parent-death signal. Called
/// by pluto-engine's `spawn_tok_worker_helper`.
pub fn harden_helper_command(command: &mut std::process::Command, envs: &[(&str, &str)]) {
    use std::os::unix::process::CommandExt;
    command.env_clear();
    for key in WORKER_ENV_WHITELIST
        .iter()
        .chain(["PLUTO_TOK_WORKER_EXE", "PLUTO_RENDERER_EXE"].iter())
    {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    command.current_dir("/");
    // SAFETY: as `harden_worker_command`.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Writes past RLIMIT_FSIZE must fail, not kill.
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            set_rlimit_capped(libc::RLIMIT_AS, WORKER_RLIMIT_AS)?;
            set_rlimit_capped(libc::RLIMIT_CPU, WORKER_RLIMIT_CPU_SECS)?;
            set_rlimit_capped(libc::RLIMIT_NOFILE, 1024)?;
            lower_rlimit_toward(libc::RLIMIT_NPROC, WORKER_RLIMIT_NPROC)?;
            set_rlimit_capped(libc::RLIMIT_FSIZE, 64 << 20)?;
            set_rlimit_capped(libc::RLIMIT_CORE, 0)
        });
    }
}

// ------------------------------------------------------------ spawn seam

/// One spawned child transport: frame reader/writer plus
/// terminate (kill + reap where this process is the
/// parent; a helper request where it is not).
pub struct WorkerTransport {
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    terminate: Arc<dyn Fn() + Send + Sync>,
}

/// How worker children are spawned in this process.
pub struct RendererTransport { pub stream: std::os::unix::net::UnixStream, pub terminate: Arc<dyn Fn() + Send + Sync> }
pub trait WorkerSpawner: Send + Sync {
    fn spawn_transport(&self) -> Result<WorkerTransport, String>;
    fn spawn_renderer_transport(&self, _tab_id: u64, _scripting: bool) -> Result<RendererTransport, String> {
        Err("renderer spawn unavailable through this spawner".to_string())
    }
    fn renderer_spawn_mode(&self) -> RendererSpawnMode { RendererSpawnMode::Unavailable }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RendererSpawnMode { Direct, Helper, Unavailable }

pub fn renderer_spawn_mode() -> RendererSpawnMode {
    let installed = SPAWNER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match installed { Some(spawner) => spawner.renderer_spawn_mode(), None => RendererSpawnMode::Direct }
}

/// Spawn a frame renderer through installed helper. Direct mode is handled by engine.
pub fn spawn_renderer_transport(tab_id: u64, scripting: bool) -> Result<RendererTransport, String> {
    let installed = SPAWNER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(spawner) = installed else { return Err("direct renderer spawn handled by engine".to_string()) };
    spawner.spawn_renderer_transport(tab_id, scripting)
}
static SPAWNER: Mutex<Option<Arc<dyn WorkerSpawner>>> = Mutex::new(None);

/// Install the process spawner (renderer: helper or
/// unavailable; tests: helper proof / failure injection).
/// `None` restores the direct default.
pub fn set_worker_spawner(spawner: Option<Arc<dyn WorkerSpawner>>) {
    *SPAWNER.lock().unwrap_or_else(|e| e.into_inner()) = spawner;
}

fn spawn_transport() -> Result<WorkerTransport, String> {
    let installed = SPAWNER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match installed {
        Some(spawner) => spawner.spawn_transport(),
        None => DirectSpawner.spawn_transport(),
    }
}

/// The worker executable: `PLUTO_TOK_WORKER_EXE` (tests,
/// the `tok_worker_host` example) else this binary.
fn worker_exe() -> std::path::PathBuf {
    std::env::var_os("PLUTO_TOK_WORKER_EXE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("pluto"))
        })
}

/// Direct spawn (headless / tests / in-process): re-exec
/// `--tok-worker` with stdin/stdout pipes. Never installed
/// in the sandboxed renderer.
pub struct DirectSpawner;

impl WorkerSpawner for DirectSpawner {
    fn renderer_spawn_mode(&self) -> RendererSpawnMode { RendererSpawnMode::Direct }
    fn spawn_transport(&self) -> Result<WorkerTransport, String> {
        let exe = worker_exe();
        let mut command = std::process::Command::new(&exe);
        command
            .arg("--tok-worker")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit());
        harden_worker_command(&mut command, false);
        let mut child = command
            .spawn()
            .map_err(|e| format!("spawn {} --tok-worker: {e}", exe.display()))?;
        let reader = child.stdout.take().expect("stdout piped");
        let writer = child.stdin.take().expect("stdin piped");
        let child = Arc::new(Mutex::new(Some(child)));
        let terminate = {
            let child = Arc::clone(&child);
            Arc::new(move || {
                if let Some(mut child) = child.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }) as Arc<dyn Fn() + Send + Sync>
        };
        Ok(WorkerTransport {
            reader: Box::new(reader),
            writer: Box::new(writer),
            terminate,
        })
    }
}

/// Spawn always fails (sandboxed renderer without a
/// helper): the logged fallback engages instead of a
/// direct exec the seccomp filter would kill.
pub struct UnavailableSpawner {
    pub reason: String,
}

impl WorkerSpawner for UnavailableSpawner {
    fn spawn_transport(&self) -> Result<WorkerTransport, String> { Err(self.reason.clone()) }
    fn spawn_renderer_transport(&self, _tab_id: u64, _scripting: bool) -> Result<RendererTransport, String> { Err(self.reason.clone()) }
}

/// Install the unavailable spawner (renderer child with
/// no helper fd but tok selected).
pub fn install_unavailable_spawner(reason: &str) {
    set_worker_spawner(Some(Arc::new(UnavailableSpawner {
        reason: reason.to_string(),
    })));
}

// ------------------------------------------------------------ helper mode

/// Helper client (renderer side): spawn requests over the
/// inherited socketpair; the helper passes each child
/// socket back with SCM_RIGHTS and owns kill/reap.
pub struct HelperSpawner {
    client: Arc<HelperClient>,
}

struct HelperClient {
    writer: Mutex<std::os::unix::net::UnixStream>,
    pending:
        Mutex<HashMap<u64, mpsc::Sender<Result<(u64, std::os::unix::net::UnixStream), String>>>>,
    next_req: AtomicU64,
    alive: AtomicBool,
}

impl HelperSpawner {
    /// Wrap the inherited helper socket fd. Takes
    /// ownership of the fd.
    pub fn from_fd(fd: std::os::unix::io::RawFd) -> std::io::Result<Arc<Self>> {
        use std::os::unix::io::FromRawFd;
        // SAFETY: the caller hands over a socketpair fd
        // created for this purpose (shell/renderer spawn).
        let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
        let client = Arc::new(HelperClient {
            writer: Mutex::new(stream.try_clone()?),
            pending: Mutex::new(HashMap::new()),
            next_req: AtomicU64::new(1),
            alive: AtomicBool::new(true),
        });
        let reader_client = Arc::clone(&client);
        std::thread::Builder::new()
            .name("pluto-tok-helper-reader".to_string())
            .spawn(move || helper_client_reader(reader_client, stream))
            .ok();
        Ok(Arc::new(Self { client }))
    }
}

impl HelperSpawner {
    fn spawn_kind(&self, frame: Value) -> Result<(u64, std::os::unix::net::UnixStream), String> {
        let client = &self.client;
        if !client.alive.load(Ordering::SeqCst) { return Err("tok worker helper is gone".to_string()); }
        let req = client.next_req.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        client.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(req, tx);
        let mut frame = frame;
        frame["req"] = json!(req);
        let sent = { let mut writer = client.writer.lock().unwrap_or_else(|e| e.into_inner()); write_frame(&mut *writer, &frame).is_ok() };
        if !sent { client.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&req); return Err("tok worker helper write failed".to_string()); }
        rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "tok worker helper spawn timed out".to_string())?
    }
    fn terminate_fn(&self, child_id: u64) -> Arc<dyn Fn() + Send + Sync> {
        let client = Arc::clone(&self.client);
        Arc::new(move || { if let Ok(mut writer) = client.writer.lock() { let _ = write_frame(&mut *writer, &json!({ "t": "terminate", "child": child_id })); } }) as Arc<dyn Fn() + Send + Sync>
    }
}
impl WorkerSpawner for HelperSpawner {
    fn renderer_spawn_mode(&self) -> RendererSpawnMode { RendererSpawnMode::Helper }
    fn spawn_transport(&self) -> Result<WorkerTransport, String> {
        let (child_id, stream) = self.spawn_kind(json!({ "t": "spawn" }))?;
        let reader = stream.try_clone().map_err(|e| format!("clone worker socket: {e}"))?;
        Ok(WorkerTransport { reader: Box::new(reader), writer: Box::new(stream), terminate: self.terminate_fn(child_id) })
    }
    fn spawn_renderer_transport(&self, tab_id: u64, scripting: bool) -> Result<RendererTransport, String> {
        let (child_id, stream) = self.spawn_kind(json!({ "t": "spawnRenderer", "tabId": tab_id, "scripting": scripting }))?;
        Ok(RendererTransport { stream, terminate: self.terminate_fn(child_id) })
    }
}

/// Install the helper spawner from an inherited fd
/// (renderer child startup, AFTER the sandbox hook:
/// this spawns the reader thread, and a multithreaded
/// process cannot `unshare(CLONE_NEWUSER)` — EINVAL —
/// so installing before the sandbox cost the renderer
/// its user/mount/ipc/uts namespaces and chroot. The
/// socket fd survives close-fds; dup/clone are in the
/// renderer's seccomp allow-list).
pub fn install_helper_spawner(fd: std::os::unix::io::RawFd) -> Result<(), String> {
    let spawner = HelperSpawner::from_fd(fd).map_err(|e| e.to_string())?;
    set_worker_spawner(Some(spawner as Arc<dyn WorkerSpawner>));
    Ok(())
}

fn helper_client_reader(client: Arc<HelperClient>, stream: std::os::unix::net::UnixStream) {
    use std::os::unix::io::AsRawFd;
    let fd = stream.as_raw_fd();
    let mut buffer: Vec<u8> = Vec::new();
    let mut pending_fd: Option<std::os::unix::io::RawFd> = None;
    loop {
        // Parse every complete frame in the buffer; an fd
        // received with a chunk belongs to the first frame
        // that chunk completes (helper sends one spawn
        // reply per sendmsg).
        loop {
            if buffer.len() < 4 {
                break;
            }
            let len = u32::from_le_bytes(buffer[..4].try_into().unwrap()) as usize;
            if len > MAX_FRAME {
                client.alive.store(false, Ordering::SeqCst);
                return;
            }
            if buffer.len() < 4 + len {
                break;
            }
            let frame: Value = serde_json::from_slice(&buffer[4..4 + len]).unwrap_or(Value::Null);
            buffer.drain(..4 + len);
            let req = frame.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
            let sender = client
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&req);
            match frame.get("t").and_then(|v| v.as_str()) {
                Some("spawned") => {
                    let child_id = frame.get("child").and_then(|v| v.as_u64()).unwrap_or(0);
                    let result = match pending_fd.take() {
                        Some(raw) => {
                            use std::os::unix::io::FromRawFd;
                            // SAFETY: fd received via SCM_RIGHTS
                            // from the helper for this spawn.
                            Ok((child_id, unsafe {
                                std::os::unix::net::UnixStream::from_raw_fd(raw)
                            }))
                        }
                        None => Err("helper spawn reply carried no fd".to_string()),
                    };
                    if let Some(sender) = sender {
                        let _ = sender.send(result);
                    }
                }
                _ => {
                    if let Some(raw) = pending_fd.take() {
                        // SAFETY: stray received fd; close it.
                        unsafe { libc::close(raw) };
                    }
                    if let Some(sender) = sender {
                        let _ = sender.send(Err(json_text(&frame, "message")));
                    }
                }
            }
        }
        match recv_with_fd(fd) {
            Some((bytes, received_fd)) => {
                if bytes.is_empty() {
                    break;
                }
                if received_fd.is_some() {
                    if let Some(stray) = pending_fd.replace(received_fd.unwrap()) {
                        // SAFETY: superseded received fd.
                        unsafe { libc::close(stray) };
                    }
                }
                buffer.extend_from_slice(&bytes);
            }
            None => break,
        }
    }
    client.alive.store(false, Ordering::SeqCst);
    if let Some(raw) = pending_fd.take() {
        // SAFETY: received fd never claimed.
        unsafe { libc::close(raw) };
    }
    let pending: Vec<_> = client
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
        .collect();
    for (_, sender) in pending {
        let _ = sender.send(Err("tok worker helper exited".to_string()));
    }
}

/// One `recvmsg` on a socket: bytes plus an SCM_RIGHTS fd
/// if the message carried one.
fn recv_with_fd(
    fd: std::os::unix::io::RawFd,
) -> Option<(Vec<u8>, Option<std::os::unix::io::RawFd>)> {
    let mut data = [0u8; 8192];
    let mut control = [0u8; 64];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    // SAFETY: msghdr/iovec/control buffers are stack-owned
    // and sized for one fd; recvmsg writes within them.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = control.len() as _;
        let n = libc::recvmsg(fd, &mut msg, 0);
        if n < 0 {
            return None;
        }
        let mut received = None;
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_ptr = libc::CMSG_DATA(cmsg) as *const std::os::unix::io::RawFd;
                received = Some(*data_ptr);
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
        Some((data[..n as usize].to_vec(), received))
    }
}

/// One `sendmsg` carrying a frame plus an SCM_RIGHTS fd.
fn send_with_fd(
    stream: &std::os::unix::net::UnixStream,
    frame: &Value,
    send_fd: std::os::unix::io::RawFd,
) -> bool {
    use std::os::unix::io::AsRawFd;
    let bytes = serde_json::to_vec(frame).unwrap_or_default();
    let mut payload = Vec::with_capacity(4 + bytes.len());
    payload.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    payload.extend_from_slice(&bytes);
    let mut iov = libc::iovec {
        iov_base: payload.as_mut_ptr() as *mut libc::c_void,
        iov_len: payload.len(),
    };
    let mut control = [0u8; 64];
    // SAFETY: msghdr/iovec/control are stack-owned; the
    // control buffer is sized for one fd (CMSG_SPACE).
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen =
            libc::CMSG_SPACE(std::mem::size_of::<std::os::unix::io::RawFd>() as u32) as _;
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len =
            libc::CMSG_LEN(std::mem::size_of::<std::os::unix::io::RawFd>() as u32) as _;
        let data_ptr = libc::CMSG_DATA(cmsg) as *mut std::os::unix::io::RawFd;
        *data_ptr = send_fd;
        libc::sendmsg(stream.as_raw_fd(), &msg, 0) == payload.len() as isize
    }
}

fn clear_cloexec(fd: std::os::unix::io::RawFd) {
    // SAFETY: fcntl on a live fd we own.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
        }
    }
}

/// Helper mode (`--tok-worker-helper <fd>`): the shell
/// spawns one per tok renderer; it spawns `--tok-worker`
/// children on request (the renderer cannot exec under
/// seccomp), passes each child socket back via SCM_RIGHTS,
/// and owns kill/reap. The spawn frame carries no exe or
/// args -- the helper only ever runs its own binary (or
/// `PLUTO_TOK_WORKER_EXE` in tests) with `--tok-worker`.
/// Renderer EOF kills every child and exits.
fn run_helper(fd: std::os::unix::io::RawFd) -> i32 {
    use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd};
    let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    let mut reader = match stream.try_clone() { Ok(r) => r, Err(_) => return 1 };
    type Kids = Arc<Mutex<HashMap<u64, Arc<Mutex<Vec<std::process::Child>>>>>>;
    let children: Kids = Arc::new(Mutex::new(HashMap::new()));
    let mut next_child: u64 = 1;
    while let Some(frame) = read_frame(&mut reader) {
        match frame.get("t").and_then(|v| v.as_str()) {
            Some(kind @ ("spawn" | "spawnRenderer")) => {
                let req = frame.get("req").and_then(|v| v.as_u64()).unwrap_or(0);
                let child_id = next_child; next_child += 1;
                let tab_id = frame.get("tabId").and_then(|v| v.as_u64()).unwrap_or(0);
                let scripting = frame.get("scripting").and_then(|v| v.as_bool()).unwrap_or(true);
                let spawned = (|| -> Result<std::os::unix::net::UnixStream, String> {
                    let (renderer_end, child_end) = std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
                    let child_fd = child_end.as_raw_fd(); clear_cloexec(child_fd);
                    let exe = std::env::var_os("PLUTO_RENDERER_EXE").map(std::path::PathBuf::from).unwrap_or_else(worker_exe);
                    let mut kids: Vec<std::process::Child> = Vec::new();
                    if kind == "spawn" {
                        let mut command = std::process::Command::new(&exe);
                        command.arg("--tok-worker").arg(child_fd.to_string()).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::inherit());
                        harden_worker_command(&mut command, true);
                        kids.push(command.spawn().map_err(|e| format!("spawn {} --tok-worker: {e}", exe.display()))?);
                    } else {
                        // Nested helper for frame's workers/frames.
                        let (frame_helper_end, nested_helper_end) = std::os::unix::net::UnixStream::pair().map_err(|e| e.to_string())?;
                        clear_cloexec(frame_helper_end.as_raw_fd()); clear_cloexec(nested_helper_end.as_raw_fd());
                        let mut helper_cmd = std::process::Command::new(&exe);
                        helper_cmd.arg("--tok-worker-helper").arg(nested_helper_end.as_raw_fd().to_string()).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::inherit());
                        harden_helper_command(&mut helper_cmd, &[]);
                        let helper_child = helper_cmd.spawn().map_err(|e| format!("spawn nested helper: {e}"))?;
                        drop(nested_helper_end);
                        kids.push(helper_child);
                        let mut command = std::process::Command::new(&exe);
                        command.arg("--renderer").arg(child_fd.to_string()).arg("--tab-id").arg(tab_id.to_string());
                        if !scripting { command.arg("--no-js"); }
                        command.arg("--tok-worker-helper-fd").arg(frame_helper_end.as_raw_fd().to_string());
                        command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::inherit());
                        // Renderer hardening: env whitelist via worker harden, but no worker rlimits? reuse; renderer sandbox installs own.
                        harden_worker_command(&mut command, true);
                        match command.spawn() {
                            Ok(child) => kids.push(child),
                            Err(e) => { for mut k in kids { let _=k.kill(); let _=k.wait(); } return Err(format!("spawn {} --renderer: {e}", exe.display())); }
                        }
                        drop(frame_helper_end);
                    }
                    drop(child_end);
                    let kids = Arc::new(Mutex::new(kids));
                    children.lock().unwrap_or_else(|e| e.into_inner()).insert(child_id, Arc::clone(&kids));
                    let children2 = Arc::clone(&children);
                    std::thread::Builder::new().name("pluto-tok-helper-waiter".to_string()).spawn(move || {
                        loop {
                            let exited = {
                                let mut guard = kids.lock().unwrap_or_else(|e| e.into_inner());
                                // Reap any exited; done when all gone. For renderer+helper, renderer is last.
                                let mut all_gone = true;
                                for process in guard.iter_mut() {
                                    match process.try_wait() { Ok(Some(_)) | Err(_) => {}, Ok(None) => all_gone = false }
                                }
                                all_gone
                            };
                            if exited { children2.lock().unwrap_or_else(|e| e.into_inner()).remove(&child_id); break; }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }).ok();
                    Ok(renderer_end)
                })();
                match spawned {
                    Ok(renderer_end) => {
                        let raw = renderer_end.into_raw_fd();
                        let sent = send_with_fd(&stream, &json!({ "t": "spawned", "req": req, "child": child_id }), raw);
                        unsafe { libc::close(raw) };
                        if !sent { break; }
                    }
                    Err(message) => {
                        let mut writer = &stream;
                        if write_frame(&mut writer, &json!({ "t": "spawnError", "req": req, "message": message })).is_err() { break; }
                    }
                }
            }
            Some("terminate") => {
                let child_id = frame.get("child").and_then(|v| v.as_u64()).unwrap_or(0);
                if let Some(kids) = children.lock().unwrap_or_else(|e| e.into_inner()).remove(&child_id) {
                    for mut process in kids.lock().unwrap_or_else(|e| e.into_inner()).drain(..) { let _ = process.kill(); let _ = process.wait(); }
                }
            }
            _ => {}
        }
    }
    let remaining: Vec<_> = children.lock().unwrap_or_else(|e| e.into_inner()).drain().collect();
    for (_, kids) in remaining {
        for mut process in kids.lock().unwrap_or_else(|e| e.into_inner()).drain(..) { let _ = process.kill(); let _ = process.wait(); }
    }
    0
}

// ------------------------------------------------------------ parent handle

/// The child's startup verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadyOutcome {
    Ready,
    /// Tok-js rejected the script before executing it
    /// (parse gap / pool cap): deopt candidate.
    ParseError(String),
    /// Child exited / transport failed before ready.
    Exited(String),
}

/// Parent-side RPC execution: the reader thread hands
/// each child `rpc` frame here. `Some(result)` replies
/// synchronously; `None` means the host replies later via
/// the writer (registration update/unregister, cache
/// bypass fetch) or never (id 0 fire-and-forget kinds).
pub trait RpcHost: Send + Sync {
    fn handle(
        &self,
        kind: &str,
        payload: &Value,
        writer: &FrameWriter,
    ) -> Option<Result<Value, (String, String)>>;
}

/// One live worker child (parent side).
pub struct TokWorkerChild {
    writer: FrameWriter,
    alive: Arc<AtomicBool>,
    ready: Arc<(Mutex<Option<ReadyOutcome>>, Condvar)>,
    sandbox: Arc<Mutex<Option<WorkerSandboxReport>>>,
    terminate: Arc<dyn Fn() + Send + Sync>,
    terminated: AtomicBool,
}

impl TokWorkerChild {
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn send(&self, frame: &Value) -> bool {
        self.is_alive() && self.writer.send(frame)
    }

    /// Kill + reap (direct) / helper terminate request.
    /// Idempotent; the reader thread's EOF settles state.
    pub fn terminate(&self) {
        if !self.terminated.swap(true, Ordering::SeqCst) {
            (self.terminate)();
        }
        self.alive.store(false, Ordering::SeqCst);
    }

    /// The child's sandbox report, once received.
    pub fn sandbox_report(&self) -> Option<WorkerSandboxReport> {
        self.sandbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The startup verdict if it has landed.
    pub fn ready_outcome(&self) -> Option<ReadyOutcome> {
        self.ready
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Wait up to `timeout` for the startup verdict.
    pub fn wait_ready(&self, timeout: Duration) -> ReadyOutcome {
        let deadline = Instant::now() + timeout;
        let mut guard = self.ready.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(outcome) = &*guard {
                return outcome.clone();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return ReadyOutcome::Exited("worker child startup timed out".to_string());
            }
            let (next, _) = self
                .ready
                .1
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }
}

impl Drop for TokWorkerChild {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Spawn one child, send its init frame, and start the
/// reader thread dispatching child events to `on_event`
/// (msg/error/console/closed/clientMsg/installResult/
/// activateResult/fetchResult frames, plus one synthetic
/// `{"t":"eof"}` at transport end) and RPC frames to
/// `host`. Spawn failure is `Err` -- the caller falls
/// back logged.
pub fn spawn_child(
    init: Value,
    host: Arc<dyn RpcHost>,
    on_event: Arc<dyn Fn(Value) + Send + Sync>,
) -> Result<Arc<TokWorkerChild>, String> {
    let transport = spawn_transport()?;
    let writer = FrameWriter::new(transport.writer);
    let alive = Arc::new(AtomicBool::new(true));
    let ready: Arc<(Mutex<Option<ReadyOutcome>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    let sandbox: Arc<Mutex<Option<WorkerSandboxReport>>> = Arc::new(Mutex::new(None));
    let child = Arc::new(TokWorkerChild {
        writer: writer.clone(),
        alive: Arc::clone(&alive),
        ready: Arc::clone(&ready),
        sandbox: Arc::clone(&sandbox),
        terminate: transport.terminate,
        terminated: AtomicBool::new(false),
    });
    if !writer.send(&init) {
        child.terminate();
        return Err("worker child init write failed".to_string());
    }
    let mut reader = transport.reader;
    let reader_child = Arc::clone(&child);
    std::thread::Builder::new()
        .name("pluto-tok-worker-reader".to_string())
        .spawn(move || {
            while let Some(frame) = read_frame(&mut *reader) {
                match frame.get("t").and_then(|v| v.as_str()) {
                    Some("sandboxReport") => {
                        let report = WorkerSandboxReport::from_json(
                            frame.get("report").unwrap_or(&Value::Null),
                        );
                        eprintln!(
                            "[pluto] tok-js worker sandbox: {}",
                            report.summary()
                        );
                        *LAST_SANDBOX_REPORT
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) =
                            Some(report.clone());
                        *sandbox.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(report);
                    }
                    Some("sandboxError") => {
                        let message = json_text(&frame, "message");
                        eprintln!(
                            "[pluto] tok-js worker sandbox refused, deopting: {message}"
                        );
                        set_ready(&ready, ReadyOutcome::ParseError(message));
                    }
                    Some("ready") => {
                        // Defence in depth: a ready child
                        // must have reported a passing
                        // sandbox (mismatched/old binary
                        // gets killed + deopt, not trusted).
                        let verdict = sandbox
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                            .ok_or_else(|| {
                                "worker ready without sandbox report".to_string()
                            })
                            .and_then(|report| report.required_ok());
                        match verdict {
                            Ok(()) => set_ready(&ready, ReadyOutcome::Ready),
                            Err(message) => {
                                eprintln!(
                                    "[pluto] tok-js worker sandbox invalid at ready, killing + deopting: {message}"
                                );
                                set_ready(
                                    &ready,
                                    ReadyOutcome::ParseError(format!(
                                        "worker sandbox failed: {message}"
                                    )),
                                );
                                reader_child.terminate();
                            }
                        }
                    }
                    Some("parseError") => {
                        set_ready(
                            &ready,
                            ReadyOutcome::ParseError(json_text(&frame, "message")),
                        );
                    }
                    Some("rpc") => {
                        let id = frame.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                        let kind = json_text(&frame, "kind");
                        let mut payload = frame.get("payload").cloned().unwrap_or(Value::Null);
                        if let Some(object) = payload.as_object_mut() {
                            object.insert("__rpcId".to_string(), json!(id));
                        }
                        if let Some(result) = host.handle(&kind, &payload, &writer)
                            && id != 0
                        {
                            let reply = match result {
                                Ok(value) => json!({
                                    "t": "rpcResult", "id": id,
                                    "ok": true, "value": value,
                                }),
                                Err((name, message)) => json!({
                                    "t": "rpcResult", "id": id,
                                    "ok": false, "name": name,
                                    "message": message,
                                }),
                            };
                            writer.send(&reply);
                        }
                    }
                    Some("console") => {
                        tracing::info!(
                            target: "pluto_tok_worker",
                            "worker console {}: {}",
                            json_text(&frame, "level"),
                            json_text(&frame, "message")
                        );
                    }
                    _ => on_event(frame),
                }
            }
            alive.store(false, Ordering::SeqCst);
            set_ready(
                &ready,
                ReadyOutcome::Exited("worker process exited".to_string()),
            );
            on_event(json!({ "t": "eof" }));
            // Reap a naturally-exited direct child (kill on
            // a dead process is a no-op; wait collects it).
            reader_child.terminate();
        })
        .map_err(|e| format!("spawn worker reader thread: {e}"))?;
    Ok(child)
}

fn set_ready(ready: &Arc<(Mutex<Option<ReadyOutcome>>, Condvar)>, outcome: ReadyOutcome) {
    let mut guard = ready.0.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(outcome);
        ready.1.notify_all();
    }
}

// ------------------------------------------------------------ parent RPC host

/// The shared parent RPC host for dedicated + SW
/// children. Origin/scope/backend/manager are captured
/// parent-side at spawn; nothing the child sends can
/// widen them (cache/IDB origin, claim scope, client
/// scope are all parent-fixed).
pub struct ParentHost {
    /// Fetch backend child fetches execute on (dedicated:
    /// tab backend; SW: bypass backend).
    pub fetch_backend: Option<Arc<dyn FetchBackend>>,
    /// Cache + SW operations manager.
    pub manager: Arc<SwManager>,
    /// Script/creator origin (cache + IDB keying).
    pub origin: String,
    /// Script URL (cache base, importScripts base).
    pub script_url: String,
    /// SW scope (`None` for dedicated workers).
    pub scope: Option<String>,
    /// `skipWaiting()` observed (SW install reply).
    pub skip_waiting: Arc<AtomicBool>,
    /// Fetch id namespace so child fetches never collide
    /// with page fetches on a shared backend.
    fetch_seq: AtomicU64,
    /// Child fetch id -> backend fetch id (cancel map).
    fetch_ids: Mutex<HashMap<u64, u64>>,
    /// BroadcastChannel endpoint owned on behalf of the
    /// child (record 182), registered on first subscribe;
    /// a forwarder thread relays deliveries as frames.
    broadcast_endpoint: Mutex<Option<Arc<crate::broadcast::BroadcastEndpoint>>>,
}

impl ParentHost {
    pub fn new(
        fetch_backend: Option<Arc<dyn FetchBackend>>,
        manager: Arc<SwManager>,
        origin: String,
        script_url: String,
        scope: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            fetch_backend,
            manager,
            origin,
            script_url,
            scope,
            skip_waiting: Arc::new(AtomicBool::new(false)),
            fetch_seq: AtomicU64::new(1),
            fetch_ids: Mutex::new(HashMap::new()),
            broadcast_endpoint: Mutex::new(None),
        })
    }

    /// Register (once) the child's broadcast endpoint and
    /// spawn the delivery forwarder. Returns the endpoint id.
    fn broadcast_subscribe(&self, writer: &FrameWriter) -> u64 {
        let mut slot = self
            .broadcast_endpoint
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(endpoint) = slot.as_ref() {
            return endpoint.id;
        }
        let endpoint = Arc::new(crate::broadcast::BroadcastEndpoint::register(&self.origin));
        let id = endpoint.id;
        *slot = Some(Arc::clone(&endpoint));
        drop(slot);
        let writer = writer.clone();
        std::thread::Builder::new()
            .name("pluto-tok-broadcast-fwd".to_string())
            .spawn(move || {
                while let Some(message) = endpoint.recv() {
                    let frame = json!({
                        "t": "broadcast",
                        "messages": [{
                            "name": message.channel,
                            "data": serde_json::from_str::<Value>(&message.data_json)
                                .unwrap_or(Value::Null),
                            "origin": message.origin,
                            "own": message.source_endpoint == id,
                            "objectId": message.source_object,
                        }],
                    });
                    if !writer.send(&frame) {
                        break;
                    }
                }
            })
            .ok();
        id
    }

    fn fetch_start(
        &self,
        payload: &Value,
        writer: &FrameWriter,
    ) -> Result<Value, (String, String)> {
        let Some(backend) = &self.fetch_backend else {
            // The child prelude rejects fetch() itself when
            // op 1062 returns 0; reaching here means the
            // proxy backend was installed without a parent
            // backend -- answer with an error event.
            let id = payload.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            writer.send(&json!({
                "t": "fetchEvent",
                "event": { "kind": "error", "id": id,
                           "error": "fetch: no fetch backend attached" },
            }));
            return Ok(Value::Null);
        };
        let request = payload.get("request").cloned().unwrap_or(Value::Null);
        let child_id = payload.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        let seq = self.fetch_seq.fetch_add(1, Ordering::Relaxed);
        let backend_id = 0x9000_0000_0000_0000u64 | (seq & 0xffff_ffff_ffff);
        self.fetch_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(child_id, backend_id);
        let headers: Vec<(String, String)> = request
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
            .unwrap_or_default();
        let fetch_request = FetchRequest {
            id: backend_id,
            url: json_text(&request, "url"),
            method: {
                let method = json_text(&request, "method");
                if method.is_empty() {
                    "GET".to_string()
                } else {
                    method
                }
            },
            headers,
            body: request
                .get("bodyB64")
                .and_then(|v| v.as_str())
                .map(b64_decode),
            mode: match json_text(&request, "mode").as_str() {
                "navigate" => pluto_ipc::RequestMode::Navigate,
                "same-origin" => pluto_ipc::RequestMode::SameOrigin,
                "no-cors" => pluto_ipc::RequestMode::NoCors,
                _ => pluto_ipc::RequestMode::Cors,
            },
            credentials: match json_text(&request, "credentials").as_str() {
                "omit" => pluto_ipc::CredentialsMode::Omit,
                "include" => pluto_ipc::CredentialsMode::Include,
                _ => pluto_ipc::CredentialsMode::SameOrigin,
            },
        };
        let (tx, rx) = mpsc::channel::<FetchStreamEvent>();
        let writer = writer.clone();
        std::thread::Builder::new()
            .name("pluto-tok-worker-fetch".to_string())
            .spawn(move || {
                while let Ok(event) = rx.recv() {
                    // Re-key the event to the child's fetch id
                    // and reuse the page prelude event shape.
                    let event = match event {
                        FetchStreamEvent::Headers {
                            status,
                            status_text,
                            headers,
                            response_type,
                            ..
                        } => FetchStreamEvent::Headers {
                            id: child_id,
                            status,
                            status_text,
                            headers,
                            response_type,
                        },
                        FetchStreamEvent::Chunk { bytes, .. } => FetchStreamEvent::Chunk {
                            id: child_id,
                            bytes,
                        },
                        FetchStreamEvent::Done { .. } => FetchStreamEvent::Done { id: child_id },
                        FetchStreamEvent::Error { error, .. } => FetchStreamEvent::Error {
                            id: child_id,
                            error,
                        },
                    };
                    let terminal = matches!(
                        event,
                        FetchStreamEvent::Done { .. } | FetchStreamEvent::Error { .. }
                    );
                    let event_json: Value =
                        serde_json::from_str(&crate::tok_host::fetch_event_json(&event))
                            .unwrap_or(Value::Null);
                    if !writer.send(&json!({ "t": "fetchEvent", "event": event_json })) {
                        break;
                    }
                    if terminal {
                        break;
                    }
                }
            })
            .ok();
        backend.start_stream_fetch(fetch_request, tx);
        Ok(Value::Null)
    }

    fn idb(&self, payload: &Value) -> Result<Value, (String, String)> {
        self.store(payload, crate::bindings::indexed_db::global_backend())
    }

    fn opfs(&self, payload: &Value) -> Result<Value, (String, String)> {
        self.store(payload, crate::bindings::opfs::global_backend())
    }

    fn store(
        &self,
        payload: &Value,
        backend: std::sync::Arc<dyn crate::bindings::indexed_db::IdbBackend>,
    ) -> Result<Value, (String, String)> {
        let origin = &self.origin;
        let op = json_text(payload, "op");
        let value = match op.as_str() {
            "load" => json!(backend.load(origin)),
            "begin" => match backend.begin(origin) {
                Some((token, state)) => json!({ "token": token.to_string(), "state": state }),
                None => Value::Null,
            },
            "commit" => {
                let token = json_text(payload, "token").parse::<u64>().unwrap_or(0);
                let state = payload
                    .get("state")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                match backend.commit(token, origin, state) {
                    Ok(()) => json!(""),
                    Err(error) => json!(error.name()),
                }
            }
            "abort" => {
                let token = json_text(payload, "token").parse::<u64>().unwrap_or(0);
                backend.abort(token, origin);
                Value::Null
            }
            _ => Value::Null,
        };
        Ok(json!({ "value": value }))
    }

    fn cache(
        &self,
        payload: &Value,
        writer: &FrameWriter,
    ) -> Option<Result<Value, (String, String)>> {
        use crate::bindings::service_worker::{CacheQuery, CachedResponseData};
        let kind = json_text(payload, "kind");
        let request = payload.get("request").cloned().unwrap_or(Value::Null);
        let origin = &self.origin;
        let backend = self.manager.backend();
        let header_pairs = |name: &str| -> Vec<(String, String)> {
            request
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
        };
        let query = CacheQuery {
            ignore_search: request
                .get("ignoreSearch")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            ignore_vary: request
                .get("ignoreVary")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            request_headers: header_pairs("requestHeaders"),
        };
        let entry_json = |entry: &CachedResponseData| {
            json!({
                "url": entry.url, "status": entry.status,
                "statusText": entry.status_text,
                "headers": entry.headers,
                "bodyB64": b64_encode(&entry.body),
            })
        };
        let value = match kind.as_str() {
            "cacheBaseUrl" => json!(self.script_url),
            "cacheNames" => json!(backend.cache_names(origin)),
            "cacheOpen" => {
                backend.cache_open(origin, &json_text(&request, "name"));
                Value::Null
            }
            "cacheHas" => json!(backend.cache_has(origin, &json_text(&request, "name"))),
            "cacheDelete" => json!(backend.cache_delete(origin, &json_text(&request, "name"))),
            "cachePut" => {
                let entry = CachedResponseData {
                    url: json_text(&request, "url"),
                    status: request.get("status").and_then(|v| v.as_u64()).unwrap_or(0) as u16,
                    status_text: json_text(&request, "statusText"),
                    headers: header_pairs("headers"),
                    request_headers: header_pairs("requestHeaders"),
                    body: b64_decode(&json_text(&request, "bodyB64")),
                };
                json!(
                    backend
                        .cache_put(origin, &json_text(&request, "name"), entry)
                        .is_ok()
                )
            }
            "cacheMatch" => {
                let found = backend.cache_match(
                    origin,
                    request.get("name").and_then(|v| v.as_str()),
                    &json_text(&request, "url"),
                    &query,
                );
                match found {
                    Some(entry) => entry_json(&entry),
                    None => Value::Null,
                }
            }
            "cacheMatchAll" => {
                let entries = backend.cache_match_all(
                    origin,
                    &json_text(&request, "name"),
                    request.get("url").and_then(|v| v.as_str()),
                    &query,
                );
                json!(entries.iter().map(entry_json).collect::<Vec<_>>())
            }
            "cacheDeleteEntry" => json!(backend.cache_delete_entry(
                origin,
                &json_text(&request, "name"),
                &json_text(&request, "url"),
                &query,
            )),
            "cacheKeys" => {
                let name = json_text(&request, "name");
                let entries = backend.cache_match_all(
                    origin,
                    &name,
                    request.get("url").and_then(|v| v.as_str()),
                    &query,
                );
                json!(
                    entries
                        .into_iter()
                        .map(|entry| json!({
                            "url": entry.url,
                            "headers": entry.request_headers,
                        }))
                        .collect::<Vec<_>>()
                )
            }
            "cacheBypassFetch" => {
                // Async: blocking fetch on a helper thread,
                // rpcResult when it lands (the child thread
                // that asked is parked in its cache-add
                // helper, never the child main loop).
                let url = json_text(&request, "url");
                let fetch_backend = self.fetch_backend.clone();
                let writer = writer.clone();
                let rpc_id = payload.get("__rpcId").and_then(|v| v.as_u64()).unwrap_or(0);
                std::thread::Builder::new()
                    .name("pluto-tok-worker-cache-add".to_string())
                    .spawn(move || {
                        let result = match &fetch_backend {
                            Some(backend) => {
                                let terminate = AtomicBool::new(false);
                                crate::bindings::worker::fetch_blocking_with_headers(
                                    backend,
                                    0x5eed,
                                    rpc_id,
                                    &url,
                                    pluto_ipc::RequestMode::Cors,
                                    &terminate,
                                    vec![("cache-control".to_string(), "no-cache".to_string())],
                                )
                                .map(|(status, status_text, headers, body)| {
                                    json!({
                                        "ok": true, "status": status,
                                        "statusText": status_text,
                                        "headers": headers,
                                        "bodyB64": b64_encode(&body),
                                    })
                                })
                                .unwrap_or_else(
                                    |message| json!({ "ok": false, "message": message }),
                                )
                            }
                            None => json!({
                                "ok": false,
                                "message": "cache add: no fetch backend attached",
                            }),
                        };
                        writer.send(&json!({
                            "t": "rpcResult", "id": rpc_id,
                            "ok": true, "value": result,
                        }));
                    })
                    .ok();
                return None;
            }
            _ => Value::Null,
        };
        Some(Ok(json!({ "value": value })))
    }

    fn import_scripts(&self, payload: &Value) -> Result<Value, (String, String)> {
        let urls: Vec<String> = payload
            .get("urls")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let Some(backend) = &self.fetch_backend else {
            return Err((
                "TypeError".to_string(),
                "importScripts: no fetch backend attached".to_string(),
            ));
        };
        let mut sources = Vec::new();
        for (index, url) in urls.iter().enumerate() {
            if !pluto_ipc::Origin::from_url(url)
                .is_same_origin(&pluto_ipc::Origin::from_url(&self.script_url))
            {
                return Err((
                    "SecurityError".to_string(),
                    "importScripts: script is not same-origin with the worker".to_string(),
                ));
            }
            let terminate = AtomicBool::new(false);
            match crate::bindings::worker::fetch_blocking(
                backend,
                0x1a90,
                index as u64,
                url,
                pluto_ipc::RequestMode::SameOrigin,
                &terminate,
            ) {
                Ok((status, _, _, body)) if (200..300).contains(&status) => {
                    sources.push(json!({
                        "url": url,
                        "source": String::from_utf8_lossy(&body).into_owned(),
                    }));
                }
                Ok((status, _, _, _)) => {
                    return Err((
                        "NetworkError".to_string(),
                        format!("importScripts: failed to load: HTTP {status}"),
                    ));
                }
                Err(message) => {
                    return Err((
                        "NetworkError".to_string(),
                        format!("importScripts: failed to load: {message}"),
                    ));
                }
            }
        }
        Ok(json!(sources))
    }
}

impl RpcHost for ParentHost {
    fn handle(
        &self,
        kind: &str,
        payload: &Value,
        writer: &FrameWriter,
    ) -> Option<Result<Value, (String, String)>> {
        match kind {
            "broadcastSubscribe" => {
                self.broadcast_subscribe(writer);
                Some(Ok(Value::Null))
            }
            "broadcastPost" => {
                let endpoint = self.broadcast_subscribe(writer);
                let data = payload
                    .get("data")
                    .cloned()
                    .unwrap_or_else(|| json!({ "t": "undefined" }));
                // Parent-fixed origin: the child cannot widen it.
                crate::broadcast::publish(
                    &self.origin,
                    &json_text(payload, "name"),
                    data.to_string(),
                    endpoint,
                    payload
                        .get("objectId")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                    0,
                );
                Some(Ok(Value::Null))
            }
            "fetchStart" => Some(self.fetch_start(payload, writer)),
            "fetchCancel" => {
                let child_id = payload.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                let backend_id = self
                    .fetch_ids
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&child_id);
                if let (Some(backend), Some(backend_id)) = (&self.fetch_backend, backend_id) {
                    backend.cancel_fetch(backend_id);
                }
                Some(Ok(Value::Null))
            }
            "idb" => Some(self.idb(payload)),
            "opfs" => Some(self.opfs(payload)),
            "cache" => self.cache(payload, writer),
            "importScripts" => Some(self.import_scripts(payload)),
            "clientsClaim" => {
                let scope = self.scope.clone().unwrap_or_default();
                Some(Ok(json!(self.manager.claim(&scope))))
            }
            "clientsMatchAll" => {
                let scope = self.scope.clone().unwrap_or_default();
                let include = payload
                    .get("includeUncontrolled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let clients: Vec<Value> = self
                    .manager
                    .match_clients(&scope, include)
                    .into_iter()
                    .map(|(id, url)| json!({ "id": id, "url": url }))
                    .collect();
                Some(Ok(json!(clients)))
            }
            "clientsGet" => {
                let scope = self.scope.clone().unwrap_or_default();
                let wanted = json_text(payload, "clientId");
                let found = self
                    .manager
                    .match_clients(&scope, true)
                    .into_iter()
                    .find(|(id, _)| *id == wanted)
                    .map(|(id, url)| json!({ "id": id, "url": url }));
                Some(Ok(found.unwrap_or(Value::Null)))
            }
            "clientPostMessage" => {
                let scope = self.scope.clone().unwrap_or_default();
                let data = payload
                    .get("data")
                    .map(clone_value_from_json)
                    .unwrap_or(CloneValue::Undefined);
                self.manager
                    .post_to_client(&json_text(payload, "clientId"), &scope, data);
                Some(Ok(Value::Null))
            }
            "skipWaiting" => {
                self.skip_waiting.store(true, Ordering::SeqCst);
                if let Some(scope) = &self.scope {
                    self.manager.skip_waiting(scope);
                }
                Some(Ok(Value::Null))
            }
            "regUpdate" | "regUnregister" => {
                // Async: update may install/activate a new
                // version and message this worker; the child
                // main loop must stay free to answer.
                let op_id = payload.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                let scope = self.scope.clone().unwrap_or_default();
                let manager = Arc::clone(&self.manager);
                let fetch_backend = self.fetch_backend.clone();
                let writer = writer.clone();
                let update = kind == "regUpdate";
                std::thread::Builder::new()
                    .name("pluto-tok-sw-reg-op".to_string())
                    .spawn(move || {
                        let frame = if update {
                            match manager.update(&scope, fetch_backend.as_ref()) {
                                Ok(info) => json!({
                                    "t": "opResult", "id": op_id, "ok": true,
                                    "value": info.to_json(),
                                }),
                                Err(error) => json!({
                                    "t": "opResult", "id": op_id, "ok": false,
                                    "name": error.name, "message": error.message,
                                }),
                            }
                        } else {
                            json!({
                                "t": "opResult", "id": op_id, "ok": true,
                                "value": manager.unregister(&scope),
                            })
                        };
                        writer.send(&frame);
                    })
                    .ok();
                None
            }
            _ => Some(Err((
                "TypeError".to_string(),
                format!("unknown worker RPC kind {kind}"),
            ))),
        }
    }
}

// ------------------------------------------------------------ dedicated workers (page side)

#[derive(Clone, Copy, PartialEq, Eq)]
enum DedicatedPhase {
    Spawning,
    Running,
    Fallback,
    Closed,
}

struct DedicatedWorker {
    id: u64,
    url: String,
    origin: String,
    name: String,
    module: bool,
    phase: Mutex<DedicatedPhase>,
    child: Mutex<Option<Arc<TokWorkerChild>>>,
    /// Posts queued until the child is ready (replayed in
    /// order; the child then queues until a handler).
    queued_posts: Mutex<Vec<Value>>,
    terminated: AtomicBool,
    last_activity: Mutex<Instant>,
}

struct DedicatedRegistry {
    workers: HashMap<u64, Arc<DedicatedWorker>>,
    events: VecDeque<Value>,
}

static DEDICATED: Mutex<Option<DedicatedRegistry>> = Mutex::new(None);

fn with_dedicated<R>(f: impl FnOnce(&mut DedicatedRegistry) -> R) -> R {
    let mut guard = DEDICATED.lock().unwrap_or_else(|e| e.into_inner());
    let registry = guard.get_or_insert_with(|| DedicatedRegistry {
        workers: HashMap::new(),
        events: VecDeque::new(),
    });
    f(registry)
}

fn queue_worker_event(event: Value) {
    with_dedicated(|registry| registry.events.push_back(event));
}

/// Next queued child-worker event JSON for the realm pump
/// (`__plutoWorkerEvent`).
pub fn next_worker_event_json() -> Option<String> {
    with_dedicated(|registry| registry.events.pop_front()).map(|event| event.to_string())
}

/// Queued events, in-flight spawns, or a live worker
/// inside its idle grace (run_until_idle accounting).
pub fn has_pending_worker_event() -> bool {
    with_dedicated(|registry| {
        if !registry.events.is_empty() {
            return true;
        }
        registry.workers.values().any(|worker| {
            let phase = *worker.phase.lock().unwrap_or_else(|e| e.into_inner());
            match phase {
                DedicatedPhase::Spawning => true,
                DedicatedPhase::Running | DedicatedPhase::Fallback => {
                    worker
                        .last_activity
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .elapsed()
                        < WORKER_GRACE
                }
                DedicatedPhase::Closed => false,
            }
        })
    })
}

/// Live dedicated workers (spawning/running/fallback, not
/// terminated or closed).
pub fn live_worker_count() -> usize {
    with_dedicated(|registry| {
        registry
            .workers
            .values()
            .filter(|worker| {
                !worker.terminated.load(Ordering::SeqCst)
                    && *worker.phase.lock().unwrap_or_else(|e| e.into_inner())
                        != DedicatedPhase::Closed
            })
            .count()
    })
}

/// Terminate every dedicated worker (navigation / realm
/// reset / drop) and clear queued events.
pub fn terminate_all_workers() {
    let workers: Vec<Arc<DedicatedWorker>> = with_dedicated(|registry| {
        registry.events.clear();
        registry.workers.drain().map(|(_, worker)| worker).collect()
    });
    for worker in workers {
        worker.terminated.store(true, Ordering::SeqCst);
        if let Some(child) = worker
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            child.terminate();
        }
    }
}

fn touch(worker: &DedicatedWorker) {
    *worker
        .last_activity
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Instant::now();
}

/// Op 1094: page prelude worker control.
pub fn worker_control_op(kind: &str, request_json: &str) -> String {
    let value: Value = serde_json::from_str(request_json).unwrap_or(Value::Null);
    let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    match kind {
        "spawn" => {
            let worker = Arc::new(DedicatedWorker {
                id,
                url: json_text(&value, "url"),
                origin: json_text(&value, "origin"),
                name: json_text(&value, "name"),
                module: value
                    .get("module")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                phase: Mutex::new(DedicatedPhase::Spawning),
                child: Mutex::new(None),
                queued_posts: Mutex::new(Vec::new()),
                terminated: AtomicBool::new(false),
                last_activity: Mutex::new(Instant::now()),
            });
            with_dedicated(|registry| {
                registry.workers.insert(id, Arc::clone(&worker));
            });
            let inline_source = value
                .get("source")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            std::thread::Builder::new()
                .name("pluto-tok-worker-spawn".to_string())
                .spawn(move || dedicated_spawn(worker, inline_source))
                .ok();
            json!({ "ok": true }).to_string()
        }
        "post" => {
            let worker = with_dedicated(|registry| registry.workers.get(&id).cloned());
            if let Some(worker) = worker
                && !worker.terminated.load(Ordering::SeqCst)
            {
                touch(&worker);
                let data = value.get("data").cloned().unwrap_or(Value::Null);
                let phase = *worker.phase.lock().unwrap_or_else(|e| e.into_inner());
                match phase {
                    DedicatedPhase::Running => {
                        if let Some(child) = worker
                            .child
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                        {
                            child.send(&json!({ "t": "msg", "data": data }));
                        }
                    }
                    DedicatedPhase::Spawning => {
                        worker
                            .queued_posts
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(data);
                    }
                    DedicatedPhase::Fallback => {
                        // Post raced the fallback event: hand
                        // it to the prelude's closure queue.
                        queue_worker_event(json!({
                            "id": worker.id, "kind": "fallbackPost",
                            "data": data,
                        }));
                    }
                    DedicatedPhase::Closed => {}
                }
            }
            json!({ "ok": true }).to_string()
        }
        "terminate" => {
            let worker = with_dedicated(|registry| registry.workers.remove(&id));
            if let Some(worker) = worker {
                worker.terminated.store(true, Ordering::SeqCst);
                if let Some(child) = worker
                    .child
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    child.terminate();
                }
            }
            json!({ "ok": true }).to_string()
        }
        _ => json!({ "ok": false }).to_string(),
    }
}

fn dedicated_error(worker: &DedicatedWorker, message: String) {
    if worker.terminated.load(Ordering::SeqCst) {
        return;
    }
    touch(worker);
    queue_worker_event(json!({
        "id": worker.id, "kind": "error",
        "message": message, "filename": worker.url,
    }));
}

/// Engage the closure fallback: queue the fallback event
/// (prelude runs the script in the shadowed scope), then
/// replay host-queued posts as message events the
/// prelude queues until capture. Module workers fall back
/// as classic -- imports fail in the closure, the stated
/// bound; the child path is the module path.
fn dedicated_fallback(worker: &Arc<DedicatedWorker>, source: &str, reason: &str) {
    if worker.terminated.load(Ordering::SeqCst) {
        return;
    }
    tracing::warn!(
        target: "pluto_tok_worker",
        "dedicated worker {} falling back to closure deopt: {reason}",
        worker.url
    );
    eprintln!(
        "[pluto] tok-js worker {} falling back to closure deopt: {reason}",
        worker.url
    );
    *worker.phase.lock().unwrap_or_else(|e| e.into_inner()) = DedicatedPhase::Fallback;
    touch(worker);
    queue_worker_event(json!({
        "id": worker.id, "kind": "fallback", "source": source,
    }));
    let queued: Vec<Value> = worker
        .queued_posts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    for data in queued {
        queue_worker_event(json!({
            "id": worker.id, "kind": "fallbackPost", "data": data,
        }));
    }
}

fn dedicated_spawn(worker: Arc<DedicatedWorker>, inline_source: Option<String>) {
    // 1. Script source (parent fetch, same-origin, the
    // worker.rs error texts).
    let backend = crate::tok_host::installed_fetch_backend();
    let source = match inline_source {
        Some(source) => source,
        None => {
            let Some(backend) = &backend else {
                *worker.phase.lock().unwrap_or_else(|e| e.into_inner()) = DedicatedPhase::Closed;
                dedicated_error(
                    &worker,
                    "Worker: no fetch backend attached; script cannot load".to_string(),
                );
                return;
            };
            match crate::bindings::worker::fetch_blocking(
                backend,
                worker.id,
                0,
                &worker.url,
                pluto_ipc::RequestMode::SameOrigin,
                &worker.terminated,
            ) {
                Ok((status, _, _, body)) if (200..300).contains(&status) => {
                    String::from_utf8_lossy(&body).into_owned()
                }
                Ok((status, _, _, _)) => {
                    *worker.phase.lock().unwrap_or_else(|e| e.into_inner()) =
                        DedicatedPhase::Closed;
                    dedicated_error(
                        &worker,
                        format!("Worker: script failed to load: HTTP {status}"),
                    );
                    return;
                }
                Err(message) => {
                    *worker.phase.lock().unwrap_or_else(|e| e.into_inner()) =
                        DedicatedPhase::Closed;
                    dedicated_error(&worker, format!("Worker: script failed to load: {message}"));
                    return;
                }
            }
        }
    };
    if worker.terminated.load(Ordering::SeqCst) {
        return;
    }
    // 2. Module graph prefetch (parent-side, worker.rs
    // semantics and error texts).
    let modules: Vec<Value> = if worker.module {
        match crate::bindings::worker::prefetch_module_graph(
            &worker.url,
            &worker.origin,
            backend.as_ref(),
            worker.id,
            &worker.terminated,
            &source,
        ) {
            Ok(sources) => sources
                .snapshot()
                .into_iter()
                .map(|(url, text)| json!({ "url": url, "source": text }))
                .collect(),
            Err(message) => {
                *worker.phase.lock().unwrap_or_else(|e| e.into_inner()) = DedicatedPhase::Closed;
                dedicated_error(&worker, message);
                return;
            }
        }
    } else {
        Vec::new()
    };
    // 3. Spawn the child.
    let (manager, _bypass, _tab_id) = crate::tok_host::sw_host_state();
    let host = ParentHost::new(
        backend.clone(),
        manager,
        worker.origin.clone(),
        worker.url.clone(),
        None,
    );
    let event_worker = Arc::clone(&worker);
    let on_event: Arc<dyn Fn(Value) + Send + Sync> = Arc::new(move |frame: Value| {
        touch(&event_worker);
        match frame.get("t").and_then(|v| v.as_str()) {
            Some("msg") => {
                if !event_worker.terminated.load(Ordering::SeqCst) {
                    queue_worker_event(json!({
                        "id": event_worker.id, "kind": "message",
                        "data": frame.get("data").cloned().unwrap_or(Value::Null),
                    }));
                }
            }
            Some("error") => {
                dedicated_error(&event_worker, json_text(&frame, "message"));
            }
            Some("closed") => {
                *event_worker.phase.lock().unwrap_or_else(|e| e.into_inner()) =
                    DedicatedPhase::Closed;
                queue_worker_event(json!({ "id": event_worker.id, "kind": "closed" }));
            }
            Some("eof") => {
                let phase = *event_worker.phase.lock().unwrap_or_else(|e| e.into_inner());
                if phase == DedicatedPhase::Running
                    && !event_worker.terminated.load(Ordering::SeqCst)
                {
                    // Unexpected child death: surface one
                    // error event, then closed.
                    dedicated_error(&event_worker, "Worker: worker process exited".to_string());
                    *event_worker.phase.lock().unwrap_or_else(|e| e.into_inner()) =
                        DedicatedPhase::Closed;
                    queue_worker_event(json!({ "id": event_worker.id, "kind": "closed" }));
                }
            }
            _ => {}
        }
    });
    let init = json!({
        "t": "init", "kind": "dedicated",
        "url": worker.url, "name": worker.name,
        "origin": worker.origin, "scope": "",
        "source": source, "module": worker.module,
        "modules": modules,
    });
    let child = match spawn_child(init, host, on_event) {
        Ok(child) => child,
        Err(message) => {
            dedicated_fallback(&worker, &source, &message);
            return;
        }
    };
    if worker.terminated.load(Ordering::SeqCst) {
        child.terminate();
        return;
    }
    *worker.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&child));
    // 4. Startup verdict: ready flushes queued posts;
    // parse gap / exit / timeout falls back to the
    // closure (script has not executed in the child on a
    // parse gap; on exit-after-partial-run the closure
    // re-run is the documented deopt bound).
    match child.wait_ready(READY_TIMEOUT) {
        ReadyOutcome::Ready => {
            *worker.phase.lock().unwrap_or_else(|e| e.into_inner()) = DedicatedPhase::Running;
            touch(&worker);
            let queued: Vec<Value> = worker
                .queued_posts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain(..)
                .collect();
            for data in queued {
                child.send(&json!({ "t": "msg", "data": data }));
            }
        }
        ReadyOutcome::ParseError(message) => {
            child.terminate();
            *worker.child.lock().unwrap_or_else(|e| e.into_inner()) = None;
            dedicated_fallback(&worker, &source, &message);
        }
        ReadyOutcome::Exited(message) => {
            child.terminate();
            *worker.child.lock().unwrap_or_else(|e| e.into_inner()) = None;
            dedicated_fallback(&worker, &source, &message);
        }
    }
}

// ------------------------------------------------------------ service worker backend

/// Why a tok SW operation failed: parse gap before
/// execution (deopt to QuickJS) vs a real failure.
pub enum TokSwFailure {
    ParseDeopt(String),
    Failed(String),
}

enum PendingSw {
    Install(mpsc::Sender<Result<bool, String>>),
    Activate(mpsc::Sender<Result<(), String>>),
    Fetch(Box<dyn FnOnce(SwFetchOutcome) + Send>),
}

/// Tok child-process backend behind `SwWorkerHandle`:
/// translates install/activate/fetch/message to child
/// frames; pending operations settle exactly once
/// (result frame, EOF, terminate, or parent timeout).
pub struct TokSwWorker {
    child: Arc<TokWorkerChild>,
    pending: Arc<Mutex<HashMap<u64, PendingSw>>>,
    next_id: AtomicU64,
}

impl TokSwWorker {
    pub fn spawn(
        manager: Arc<SwManager>,
        scope: String,
        script_url: String,
        source: String,
        fetch_backend: Option<Arc<dyn FetchBackend>>,
    ) -> Result<Arc<Self>, String> {
        let origin = pluto_ipc::Origin::from_url(&script_url).serialize();
        let host = ParentHost::new(
            fetch_backend,
            manager,
            origin.clone(),
            script_url.clone(),
            Some(scope.clone()),
        );
        let pending: Arc<Mutex<HashMap<u64, PendingSw>>> = Arc::new(Mutex::new(HashMap::new()));
        let event_pending = Arc::clone(&pending);
        let event_host = Arc::clone(&host);
        let on_event: Arc<dyn Fn(Value) + Send + Sync> = Arc::new(move |frame: Value| match frame
            .get("t")
            .and_then(|v| v.as_str())
        {
            Some("installResult") => {
                let id = frame.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                if let Some(PendingSw::Install(reply)) = event_pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id)
                {
                    let result = if frame.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        Ok(event_host.skip_waiting.load(Ordering::SeqCst))
                    } else {
                        Err(json_text(&frame, "error"))
                    };
                    let _ = reply.send(result);
                }
            }
            Some("activateResult") => {
                let id = frame.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                if let Some(PendingSw::Activate(reply)) = event_pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id)
                {
                    let result = if frame.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        Ok(())
                    } else {
                        Err(json_text(&frame, "error"))
                    };
                    let _ = reply.send(result);
                }
            }
            Some("fetchResult") => {
                let id = frame.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                if let Some(PendingSw::Fetch(reply)) = event_pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id)
                {
                    let outcome = match frame.get("state").and_then(|v| v.as_str()) {
                        Some("done") => SwFetchOutcome::Response {
                            status: frame.get("status").and_then(|v| v.as_u64()).unwrap_or(200)
                                as u16,
                            status_text: json_text(&frame, "statusText"),
                            headers: frame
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
                            body: b64_decode(&json_text(&frame, "bodyB64")),
                        },
                        Some("fallthrough") => SwFetchOutcome::Fallthrough,
                        _ => SwFetchOutcome::Error(json_text(&frame, "error")),
                    };
                    reply(outcome);
                }
            }
            Some("error") => {
                tracing::warn!(
                    target: "pluto_sw",
                    "tok service worker error: {}",
                    json_text(&frame, "message")
                );
            }
            Some("eof") => {
                settle_all_pending(&event_pending, "service worker process exited");
            }
            _ => {}
        });
        let init = json!({
            "t": "init", "kind": "sw",
            "url": script_url, "name": "",
            "origin": origin, "scope": scope,
            "source": source, "module": false, "modules": [],
        });
        let child = spawn_child(init, host.clone() as Arc<dyn RpcHost>, on_event)?;
        Ok(Arc::new(Self {
            child,
            pending,
            next_id: AtomicU64::new(1),
        }))
    }

    pub fn is_alive(&self) -> bool {
        self.child.is_alive()
    }

    pub fn ready_outcome(&self) -> Option<ReadyOutcome> {
        self.child.ready_outcome()
    }

    pub fn wait_ready(&self, timeout: Duration) -> ReadyOutcome {
        self.child.wait_ready(timeout)
    }

    /// Ensure the child executed its script; a parse gap
    /// is the deopt signal (nothing ran yet).
    fn ensure_ready(&self) -> Result<(), TokSwFailure> {
        match self.child.wait_ready(READY_TIMEOUT) {
            ReadyOutcome::Ready => Ok(()),
            ReadyOutcome::ParseError(message) => Err(TokSwFailure::ParseDeopt(message)),
            ReadyOutcome::Exited(message) => Err(TokSwFailure::Failed(message)),
        }
    }

    pub fn install(&self) -> Result<bool, TokSwFailure> {
        self.ensure_ready()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, PendingSw::Install(tx));
        if !self.child.send(&json!({ "t": "install", "id": id })) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(TokSwFailure::Failed(
                "service worker process is gone".to_string(),
            ));
        }
        match rx.recv_timeout(Duration::from_secs(35)) {
            Ok(result) => result.map_err(TokSwFailure::Failed),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(TokSwFailure::Failed(
                    "service worker install timed out".to_string(),
                ))
            }
        }
    }

    pub fn activate(&self) -> Result<(), TokSwFailure> {
        self.ensure_ready()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, PendingSw::Activate(tx));
        if !self.child.send(&json!({ "t": "activate", "id": id })) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(TokSwFailure::Failed(
                "service worker process is gone".to_string(),
            ));
        }
        match rx.recv_timeout(Duration::from_secs(35)) {
            Ok(result) => result.map_err(TokSwFailure::Failed),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(TokSwFailure::Failed(
                    "service worker activation timed out".to_string(),
                ))
            }
        }
    }

    /// Dispatch a fetch interception. False = not
    /// dispatched (dead child); true = reply settles
    /// exactly once (result / EOF / terminate / timeout).
    /// Caller must have resolved the ready verdict (parse
    /// deopt swap) or queue behind it.
    pub fn dispatch_fetch(
        &self,
        request: &pluto_ipc::ResourceRequest,
        reply: Box<dyn FnOnce(SwFetchOutcome) + Send>,
    ) -> bool {
        if !self.is_alive() {
            return false;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, PendingSw::Fetch(reply));
        let frame = json!({
            "t": "fetch", "id": id,
            "clientId": request.tab_id.to_string(),
            "request": {
                "url": request.url,
                "method": request.method,
                "headers": request.headers,
                "mode": match request.mode {
                    pluto_ipc::RequestMode::Navigate => "navigate",
                    pluto_ipc::RequestMode::SameOrigin => "same-origin",
                    pluto_ipc::RequestMode::NoCors => "no-cors",
                    pluto_ipc::RequestMode::Cors => "cors",
                },
                "credentials": match request.credentials {
                    pluto_ipc::CredentialsMode::Omit => "omit",
                    pluto_ipc::CredentialsMode::Include => "include",
                    pluto_ipc::CredentialsMode::SameOrigin => "same-origin",
                },
                "destination": destination_str(request.destination),
                "bodyB64": request.body.as_ref().map(|body| b64_encode(body)),
            },
        });
        if !self.child.send(&frame) {
            if let Some(PendingSw::Fetch(reply)) = self
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id)
            {
                reply(SwFetchOutcome::Error(
                    "service worker process is gone".to_string(),
                ));
            }
            return true;
        }
        // Parent-side respond timeout backstop (the child
        // enforces 30 s itself; this covers a wedged
        // child). Exactly-once via pending removal.
        let pending = Arc::clone(&self.pending);
        std::thread::Builder::new()
            .name("pluto-tok-sw-fetch-timeout".to_string())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(35));
                if let Some(PendingSw::Fetch(reply)) = pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id)
                {
                    reply(SwFetchOutcome::Error("respondWith timed out".to_string()));
                }
            })
            .ok();
        true
    }

    pub fn post_message(&self, tab_id: Option<u64>, data: CloneValue) {
        self.child.send(&json!({
            "t": "swMsg",
            "clientId": tab_id.map(|id| id.to_string()),
            "data": crate::tok_host::clone_value_json(&data),
        }));
    }

    pub fn terminate(&self) {
        settle_all_pending(&self.pending, "service worker terminated");
        self.child.terminate();
    }
}

fn settle_all_pending(pending: &Arc<Mutex<HashMap<u64, PendingSw>>>, message: &str) {
    let drained: Vec<PendingSw> = pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
        .map(|(_, pending)| pending)
        .collect();
    for pending in drained {
        match pending {
            PendingSw::Install(reply) => {
                let _ = reply.send(Err(message.to_string()));
            }
            PendingSw::Activate(reply) => {
                let _ = reply.send(Err(message.to_string()));
            }
            PendingSw::Fetch(reply) => {
                reply(SwFetchOutcome::Error(message.to_string()));
            }
        }
    }
}

fn destination_str(destination: pluto_ipc::Destination) -> &'static str {
    use pluto_ipc::Destination;
    match destination {
        Destination::Document => "document",
        Destination::Script => "script",
        Destination::Stylesheet => "style",
        Destination::Image => "image",
        Destination::Font => "font",
        Destination::Audio => "audio",
        Destination::Video => "video",
        _ => "",
    }
}

// ------------------------------------------------------------ child sandbox

/// The worker child's sandbox outcome, reported to the
/// parent in a `sandboxReport` frame before the worker
/// script runs and re-validated parent-side at `ready`.
/// Required for the script to run at all: seccomp,
/// no-new-privs, rlimits, close-fds, at least one
/// filesystem confinement (chroot or landlock), and every
/// escape probe denied. Anything less and the child
/// exits with `sandboxError` before executing a byte of
/// worker script -- the parent deopts (closure / QuickJS
/// SW thread), logged. There is no unsandboxed run and
/// no `--no-sandbox` hatch on this path: the renderer
/// escape hatch does not extend to worker children.
#[derive(Clone, Debug, Default)]
pub struct WorkerSandboxReport {
    pub layers: Vec<(String, bool)>,
    pub probes: Vec<(String, bool)>,
    /// `PR_GET_PDEATHSIG` readback (SIGKILL = 9).
    pub pdeathsig: i32,
    /// `RLIMIT_NOFILE` soft limit readback.
    pub rlimit_nofile: u64,
}

impl WorkerSandboxReport {
    fn layer(&self, name: &str) -> bool {
        self.layers.iter().any(|(layer, ok)| layer == name && *ok)
    }

    /// The required-layer gate, shared by child (before
    /// script) and parent (at ready, defence in depth
    /// against a mismatched binary).
    pub fn required_ok(&self) -> Result<(), String> {
        for name in ["seccomp", "no-new-privs", "rlimits", "close-fds"] {
            if !self.layer(name) {
                return Err(format!("required sandbox layer failed: {name}"));
            }
        }
        if !self.layer("chroot") && !self.layer("landlock") {
            return Err("no filesystem confinement: chroot and landlock both failed".to_string());
        }
        for (name, ok) in &self.probes {
            if !ok {
                return Err(format!("sandbox escape probe succeeded: {name}"));
            }
        }
        if self.probes.is_empty() {
            return Err("sandbox probes missing".to_string());
        }
        Ok(())
    }

    fn to_json(&self) -> Value {
        let pairs = |items: &[(String, bool)]| {
            Value::Array(items.iter().map(|(name, ok)| json!([name, ok])).collect())
        };
        json!({
            "layers": pairs(&self.layers),
            "probes": pairs(&self.probes),
            "pdeathsig": self.pdeathsig,
            "rlimitNofile": self.rlimit_nofile,
        })
    }

    fn from_json(value: &Value) -> Self {
        let pairs = |key: &str| {
            value
                .get(key)
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            let pair = item.as_array()?;
                            Some((pair.first()?.as_str()?.to_string(), pair.get(1)?.as_bool()?))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            layers: pairs("layers"),
            probes: pairs("probes"),
            pdeathsig: value.get("pdeathsig").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            rlimit_nofile: value
                .get("rlimitNofile")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        }
    }

    fn summary(&self) -> String {
        let fmt = |items: &[(String, bool)]| {
            items
                .iter()
                .map(|(name, ok)| format!("{name}={}", if *ok { "ok" } else { "OFF" }))
                .collect::<Vec<_>>()
                .join(" ")
        };
        format!(
            "layers [{}] probes [{}] pdeathsig={} nofile={}",
            fmt(&self.layers),
            fmt(&self.probes),
            self.pdeathsig,
            self.rlimit_nofile
        )
    }
}

/// Last sandbox report received from any worker child in
/// this process (diagnostics + tests; the per-child gate
/// is `required_ok` at ready).
static LAST_SANDBOX_REPORT: Mutex<Option<WorkerSandboxReport>> = Mutex::new(None);

pub fn last_worker_sandbox_report() -> Option<WorkerSandboxReport> {
    LAST_SANDBOX_REPORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn sandbox_attempt(
    layers: &mut Vec<(String, bool)>,
    name: &str,
    layer: impl FnOnce() -> std::io::Result<()>,
) {
    match layer() {
        Ok(()) => layers.push((name.to_string(), true)),
        Err(e) => {
            eprintln!("[pluto-tok-worker-sandbox] layer failed: {name}: {e}");
            layers.push((name.to_string(), false));
        }
    }
}

/// Install the worker sandbox in the child, after realm
/// + overlay init (trusted code, snapshot read done) and
/// before the worker script. Tighter than the renderer:
/// the worker needs no network, no fonts, no GPU, no
/// profile -- fetch/IDB/caches RPC to the parent -- so
/// it gets an empty network namespace, an empty chroot
/// (timezone files only, read-only, so `Date` stays
/// honest), landlock denying every other path, and a
/// seccomp allow-list with no socket/connect/exec/fork/
/// ptrace/kill/mkdir/rename at all. Seccomp default is
/// `ERRNO(EPERM)`, not the renderer's `KILL_PROCESS`:
/// confinement is identical, but libc fallback paths
/// (tzfile stat, NSS) fail soft instead of killing the
/// worker. Only ever called in the `--tok-worker` child.
fn install_worker_sandbox(rpc_fds: &[i32]) -> WorkerSandboxReport {
    let mut layers: Vec<(String, bool)> = Vec::new();
    sandbox_attempt(&mut layers, "user-namespace", install_user_namespace);
    for (name, flag) in [
        ("ns-mount", libc::CLONE_NEWNS),
        ("ns-net", libc::CLONE_NEWNET),
        ("ns-ipc", libc::CLONE_NEWIPC),
        ("ns-uts", libc::CLONE_NEWUTS),
    ] {
        sandbox_attempt(&mut layers, name, || {
            if unsafe { libc::unshare(flag) } == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    sandbox_attempt(&mut layers, "close-fds", || close_worker_fds(rpc_fds));
    sandbox_attempt(&mut layers, "no-new-privs", || {
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    });
    sandbox_attempt(&mut layers, "chroot", install_worker_chroot);
    sandbox_attempt(&mut layers, "landlock", install_worker_landlock);
    sandbox_attempt(&mut layers, "capabilities", drop_worker_capabilities);
    sandbox_attempt(&mut layers, "rlimits", install_worker_rlimits);
    sandbox_attempt(&mut layers, "seccomp", install_worker_seccomp);

    let mut report = WorkerSandboxReport {
        layers,
        probes: Vec::new(),
        pdeathsig: {
            let mut sig: libc::c_int = 0;
            let ret = unsafe {
                libc::prctl(
                    libc::PR_GET_PDEATHSIG,
                    &mut sig as *mut libc::c_int as libc::c_ulong,
                    0,
                    0,
                    0,
                )
            };
            if ret == 0 { sig } else { -1 }
        },
        rlimit_nofile: {
            let mut cur = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // Direct syscall: glibc getrlimit is prlimit64,
            // which the seccomp filter denies.
            if unsafe { libc::syscall(libc::SYS_getrlimit, libc::RLIMIT_NOFILE, &mut cur) } == 0 {
                cur.rlim_cur as u64
            } else {
                0
            }
        },
    };
    report.probes = run_worker_sandbox_probes(report.layer("seccomp"));
    eprintln!("[pluto-tok-worker-sandbox] {}", report.summary());
    report
}

/// Escape probes, run in the sandboxed child before the
/// script: each must FAIL. The exec/fork/ptrace probes
/// only run when seccomp landed (without the filter an
/// exec probe would replace the process); without
/// seccomp the required gate already refuses the script.
fn run_worker_sandbox_probes(seccomp_ok: bool) -> Vec<(String, bool)> {
    let mut probes = Vec::new();
    let passwd = b"/etc/passwd\0";
    let fd = unsafe { libc::open(passwd.as_ptr() as *const libc::c_char, libc::O_RDONLY) };
    probes.push(("fs-etc-passwd".to_string(), fd < 0));
    if fd >= 0 {
        unsafe { libc::close(fd) };
    }
    let sock = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    probes.push(("net-socket".to_string(), sock < 0));
    if sock >= 0 {
        unsafe { libc::close(sock) };
    }
    if seccomp_ok {
        let path = b"/bin/true\0";
        let argv: [*const libc::c_char; 2] =
            [path.as_ptr() as *const libc::c_char, std::ptr::null()];
        let envp: [*const libc::c_char; 1] = [std::ptr::null()];
        let ret = unsafe {
            libc::syscall(
                libc::SYS_execve,
                path.as_ptr() as *const libc::c_char,
                argv.as_ptr(),
                envp.as_ptr(),
            )
        };
        probes.push(("execve".to_string(), ret == -1));
        let ret = unsafe { libc::syscall(libc::SYS_fork) };
        probes.push(("fork".to_string(), ret == -1));
        let ret = unsafe { libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0) };
        probes.push(("ptrace".to_string(), ret == -1));
        // clone without CLONE_THREAD (a process clone)
        // must fail; thread clones stay allowed.
        let ret = unsafe {
            libc::syscall(
                libc::SYS_clone,
                (libc::SIGCHLD) as libc::c_ulong,
                0usize,
                0usize,
                0usize,
                0usize,
            )
        };
        probes.push(("clone-process".to_string(), ret == -1));
    }
    probes
}

fn install_user_namespace() -> std::io::Result<()> {
    let outer_uid = unsafe { libc::getuid() };
    let outer_gid = unsafe { libc::getgid() };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    std::fs::write("/proc/self/uid_map", format!("0 {outer_uid} 1"))?;
    std::fs::write("/proc/self/setgroups", "deny")?;
    std::fs::write("/proc/self/gid_map", format!("0 {outer_gid} 1"))?;
    Ok(())
}

/// Close every fd except stdio, the RPC transport, and
/// anonymous runtime fds (epoll/eventfd/timerfd/
/// signalfd). Inherited sockets, pipes, files, and
/// device fds all go -- the RPC socket is the child's
/// only channel.
fn close_worker_fds(rpc_fds: &[i32]) -> std::io::Result<()> {
    let path = b"/proc/self/fd\0";
    let dir = unsafe { libc::opendir(path.as_ptr() as *const libc::c_char) };
    if dir.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let dir_fd = unsafe { libc::dirfd(dir) };
    loop {
        let entry = unsafe { libc::readdir(dir) };
        if entry.is_null() {
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        let Ok(fd) = name.to_str().unwrap_or("").parse::<i32>() else {
            continue;
        };
        if fd == dir_fd || fd <= 2 || rpc_fds.contains(&fd) {
            continue;
        }
        let mut link = format!("/proc/self/fd/{fd}").into_bytes();
        link.push(0);
        let mut buf = [0u8; 256];
        let n = unsafe {
            libc::readlink(
                link.as_ptr() as *const libc::c_char,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
            )
        };
        if n <= 0 {
            continue;
        }
        let target = String::from_utf8_lossy(&buf[..n as usize]);
        let keep = target.starts_with("anon_inode:[eventpoll]")
            || target.starts_with("anon_inode:[eventfd]")
            || target.starts_with("anon_inode:[timerfd]")
            || target.starts_with("anon_inode:[signalfd]");
        if !keep {
            unsafe { libc::close(fd) };
        }
    }
    unsafe { libc::closedir(dir) };
    Ok(())
}

fn worker_cstr(s: &str) -> std::io::Result<std::ffi::CString> {
    std::ffi::CString::new(s)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))
}

fn worker_mount(
    source: &str,
    target: &str,
    fstype: Option<&str>,
    flags: libc::c_ulong,
    data: Option<&str>,
) -> std::io::Result<()> {
    let src = worker_cstr(source)?;
    let tgt = worker_cstr(target)?;
    let fs = fstype.map(worker_cstr).transpose()?;
    let dat = data.map(worker_cstr).transpose()?;
    let ret = unsafe {
        libc::mount(
            src.as_ptr(),
            tgt.as_ptr(),
            fs.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            flags,
            dat.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()) as *const libc::c_void,
        )
    };
    if ret == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn worker_mkdir_p(path: &str) -> std::io::Result<()> {
    let mut cur = String::new();
    for part in path.split('/') {
        if part.is_empty() {
            continue;
        }
        cur.push('/');
        cur.push_str(part);
        let c = worker_cstr(&cur)?;
        if unsafe { libc::mkdir(c.as_ptr(), 0o755) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Chroot to an empty tmpfs root. The only binds are the
/// timezone files (`/etc/localtime`, `/usr/share/
/// zoneinfo`), read-only -- glibc `localtime_r` (tok-js
/// `Date`) reads them per call; everything else (home,
/// profile, `/proc`, `/dev`, `/tmp`, binaries) is hidden.
/// Mount privatisation gates the layer: without a mount
/// namespace it fails EPERM and no bind can leak onto
/// the host; landlock then carries fs confinement.
fn install_worker_chroot() -> std::io::Result<()> {
    worker_mount("none", "/", None, libc::MS_REC | libc::MS_PRIVATE, None)?;
    let mut template: Vec<u8> = format!(
        "{}/pluto-tok-worker-root-XXXXXX",
        std::env::temp_dir().display()
    )
    .into_bytes();
    template.push(0);
    let ptr = unsafe { libc::mkdtemp(template.as_mut_ptr() as *mut libc::c_char) };
    if ptr.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let root = unsafe { std::ffi::CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    worker_mount(
        "tmpfs",
        &root,
        Some("tmpfs"),
        libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
        Some("mode=0755"),
    )?;
    // Timezone binds (optional: absent tzdata just means
    // UTC, never a failed layer).
    if std::path::Path::new("/usr/share/zoneinfo").is_dir() {
        let dst = format!("{root}/usr/share/zoneinfo");
        if worker_mkdir_p(&dst).is_ok() {
            let _ = worker_mount(
                "/usr/share/zoneinfo",
                &dst,
                None,
                libc::MS_BIND | libc::MS_REC,
                None,
            )
            .and_then(|()| {
                worker_mount(
                    "",
                    &dst,
                    None,
                    libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_REC,
                    None,
                )
            });
        }
    }
    if std::path::Path::new("/etc/localtime").exists() {
        let dst = format!("{root}/etc/localtime");
        if worker_mkdir_p(&format!("{root}/etc")).is_ok()
            && std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&dst)
                .is_ok()
        {
            let _ =
                worker_mount("/etc/localtime", &dst, None, libc::MS_BIND, None).and_then(|()| {
                    worker_mount(
                        "",
                        &dst,
                        None,
                        libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY,
                        None,
                    )
                });
        }
    }
    let root_c = worker_cstr(&root)?;
    if unsafe { libc::chroot(root_c.as_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let slash = b"/\0";
    if unsafe { libc::chdir(slash.as_ptr() as *const libc::c_char) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Landlock: deny every filesystem right except reading
/// the timezone files. Runs after the chroot attempt, so
/// the paths resolve inside whichever root is current;
/// when the chroot failed (no mount namespace) landlock
/// alone still confines the child to tz reads. Needs
/// `no_new_privs` (installed above). Kernels without
/// landlock report the layer OFF; the gate then requires
/// the chroot.
fn install_worker_landlock() -> std::io::Result<()> {
    // ABI query: NULL attr + version flag.
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            1u32, // LANDLOCK_CREATE_RULESET_VERSION
        )
    };
    if abi < 1 {
        return Err(std::io::Error::last_os_error());
    }
    // handled_access_fs rights by ABI version.
    let mut handled: u64 = 0x1FFF; // v1: execute..make_sym
    if abi >= 2 {
        handled |= 1 << 13; // REFER
    }
    if abi >= 3 {
        handled |= 1 << 14; // TRUNCATE
    }
    if abi >= 5 {
        handled |= 1 << 15; // IOCTL_DEV
    }
    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
        scoped: u64,
    }
    let attr = RulesetAttr {
        handled_access_fs: handled,
        handled_access_net: 0,
        scoped: 0,
    };
    let ruleset_fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const RulesetAttr,
            std::mem::size_of::<RulesetAttr>(),
            0u32,
        )
    };
    if ruleset_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let ruleset_fd = ruleset_fd as i32;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    #[repr(C)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }
    for path in ["/etc/localtime", "/usr/share/zoneinfo"] {
        let c = worker_cstr(path)?;
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if fd < 0 {
            continue; // absent tzdata: nothing to allow
        }
        // READ_DIR on a regular file is EINVAL.
        let is_dir = std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
        let rule = PathBeneathAttr {
            allowed_access: if is_dir {
                READ_FILE | READ_DIR
            } else {
                READ_FILE
            },
            parent_fd: fd,
        };
        let ret = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset_fd,
                1u32, // LANDLOCK_RULE_PATH_BENEATH
                &rule as *const PathBeneathAttr,
                0u32,
            )
        };
        unsafe { libc::close(fd) };
        if ret != 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(ruleset_fd) };
            return Err(std::io::Error::new(
                e.kind(),
                format!("landlock add_rule {path}: {e}"),
            ));
        }
    }
    let ret = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0u32) };
    let err = std::io::Error::last_os_error();
    unsafe { libc::close(ruleset_fd) };
    if ret != 0 {
        return Err(std::io::Error::new(
            err.kind(),
            format!("landlock restrict_self: {err}"),
        ));
    }
    Ok(())
}

fn drop_worker_capabilities() -> std::io::Result<()> {
    for cap in 0..=40 {
        let ret = unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0, 0, 0) };
        if ret != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINVAL) {
                continue; // cap unknown on this kernel
            }
            return Err(err);
        }
    }
    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    let header = CapHeader {
        version: 0x2008_0522,
        pid: 0,
    };
    let data = [CapData::default(); 2];
    if unsafe {
        libc::syscall(
            libc::SYS_capset,
            &header as *const CapHeader,
            &data as *const CapData,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong,
            0,
            0,
            0,
        )
    };
    Ok(())
}

/// The worker seccomp allow-list: RPC socket I/O, thread
/// creation (clone restricted to `CLONE_THREAD` by arg
/// filter; clone3 unchecked -- a process clone stays
/// inside the same chroot/landlock/seccomp, with no exec),
/// memory (JIT mmap/mprotect), time, `getrandom`, signals
/// plumbing, and read-only file access for the tz binds
/// (path confinement is chroot+landlock, not seccomp).
/// Absent by design: socket/connect/bind/listen/accept,
/// execve(at), fork/vfork, ptrace, kill/tgkill, mount/
/// umount/chroot/pivot_root/unshare/setns, bpf,
/// io_uring, keyctl, process_vm_*, setrlimit/prlimit,
/// mkdir/rename/unlink/truncate/chmod/chown/link/symlink,
/// sendmsg/recvmsg (no fd passing), splice/sendfile.
const WORKER_ALLOWED_SYSCALLS: &[libc::c_long] = &[
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_pread64,
    libc::SYS_lseek,
    libc::SYS_close,
    libc::SYS_close_range,
    // Read-only file access (tz binds; chroot/landlock
    // confine paths). Open-for-write is indistinguishable
    // by number, but the binds are ro, the tmpfs root has
    // no create syscalls available, and FSIZE is 0.
    libc::SYS_open,
    libc::SYS_openat,
    libc::SYS_openat2,
    libc::SYS_fstat,
    libc::SYS_stat,
    libc::SYS_lstat,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_fstatfs,
    libc::SYS_statfs,
    libc::SYS_access,
    libc::SYS_faccessat,
    libc::SYS_faccessat2,
    libc::SYS_getdents64,
    libc::SYS_readlink,
    libc::SYS_readlinkat,
    libc::SYS_getcwd,
    libc::SYS_fcntl,
    libc::SYS_dup,
    libc::SYS_dup2,
    libc::SYS_dup3,
    libc::SYS_ioctl,
    // Memory (JIT).
    libc::SYS_mmap,
    libc::SYS_munmap,
    libc::SYS_mprotect,
    libc::SYS_brk,
    libc::SYS_madvise,
    libc::SYS_mremap,
    // Threads.
    libc::SYS_clone,
    libc::SYS_clone3,
    libc::SYS_futex,
    libc::SYS_set_robust_list,
    libc::SYS_get_robust_list,
    libc::SYS_set_tid_address,
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    libc::SYS_sched_setaffinity,
    libc::SYS_sched_getparam,
    libc::SYS_sched_getscheduler,
    libc::SYS_sched_get_priority_max,
    libc::SYS_sched_get_priority_min,
    libc::SYS_getpid,
    libc::SYS_gettid,
    libc::SYS_getppid,
    libc::SYS_getuid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getegid,
    libc::SYS_exit,
    libc::SYS_exit_group,
    libc::SYS_restart_syscall,
    // Signals plumbing (no kill/tgkill: the worker must
    // never signal the parent).
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_sigaltstack,
    // Runtime support.
    libc::SYS_prctl,
    libc::SYS_arch_prctl,
    libc::SYS_rseq,
    libc::SYS_membarrier,
    libc::SYS_getcpu,
    libc::SYS_uname,
    libc::SYS_sysinfo,
    libc::SYS_getrandom,
    libc::SYS_getrlimit,
    libc::SYS_getrusage,
    // Time.
    libc::SYS_clock_gettime,
    libc::SYS_clock_getres,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_gettimeofday,
    libc::SYS_time,
    // Evented I/O on pre-opened/anon fds.
    libc::SYS_epoll_create,
    libc::SYS_epoll_create1,
    libc::SYS_epoll_ctl,
    libc::SYS_epoll_wait,
    libc::SYS_epoll_pwait,
    libc::SYS_eventfd,
    libc::SYS_eventfd2,
    libc::SYS_timerfd_create,
    libc::SYS_timerfd_settime,
    libc::SYS_timerfd_gettime,
    libc::SYS_signalfd,
    libc::SYS_signalfd4,
    libc::SYS_pipe,
    libc::SYS_pipe2,
    libc::SYS_poll,
    libc::SYS_ppoll,
    libc::SYS_select,
    libc::SYS_pselect6,
    // RPC socket I/O: Rust UnixStream read/write are
    // recvfrom/sendto. No socket creation, no connect,
    // no sendmsg/recvmsg fd passing; sendto on the
    // connected stream socket cannot redirect.
    libc::SYS_sendto,
    libc::SYS_recvfrom,
    libc::SYS_shutdown,
    libc::SYS_getsockopt,
    libc::SYS_getsockname,
    libc::SYS_getpeername,
];

fn install_worker_seccomp() -> std::io::Result<()> {
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "no seccomp allow-list for this architecture",
        ));
    }
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        #[cfg(target_arch = "x86_64")]
        const SECCOMP_ARCH: u32 = 0xC000_003E;
        #[cfg(target_arch = "aarch64")]
        const SECCOMP_ARCH: u32 = 0xC000_00B7;
        let stmt = |code: u16, k: u32| libc::sock_filter {
            code,
            jt: 0,
            jf: 0,
            k,
        };
        let jump = |code: u16, k: u32, jt: u8, jf: u8| libc::sock_filter { code, jt, jf, k };
        let ld_w_abs = libc::BPF_LD as u16 | libc::BPF_W as u16 | libc::BPF_ABS as u16;
        let jeq_k = libc::BPF_JMP as u16 | libc::BPF_JEQ as u16 | libc::BPF_K as u16;
        let jset_k = libc::BPF_JMP as u16 | libc::BPF_JSET as u16 | libc::BPF_K as u16;
        let ret_k = libc::BPF_RET as u16 | libc::BPF_K as u16;
        let errno = libc::SECCOMP_RET_ERRNO | (libc::EPERM as u32);
        let mut prog: Vec<libc::sock_filter> =
            Vec::with_capacity(16 + WORKER_ALLOWED_SYSCALLS.len() * 2);
        // Arch check (kill on mismatch: wrong-ABI syscall
        // numbers must never be interpreted).
        prog.push(stmt(ld_w_abs, 4));
        prog.push(jump(jeq_k, SECCOMP_ARCH, 1, 0));
        prog.push(stmt(ret_k, libc::SECCOMP_RET_KILL_PROCESS));
        // clone: allow only with CLONE_THREAD in arg0
        // (seccomp_data args start at offset 16).
        prog.push(stmt(ld_w_abs, 0));
        prog.push(jump(jeq_k, libc::SYS_clone as u32, 0, 4));
        prog.push(stmt(ld_w_abs, 16));
        prog.push(jump(jset_k, libc::CLONE_THREAD as u32, 0, 1));
        prog.push(stmt(ret_k, libc::SECCOMP_RET_ALLOW));
        prog.push(stmt(ret_k, errno));
        // Allow-list.
        prog.push(stmt(ld_w_abs, 0));
        for nr in WORKER_ALLOWED_SYSCALLS {
            if *nr == libc::SYS_clone {
                continue; // arg-filtered above
            }
            prog.push(jump(jeq_k, *nr as u32, 0, 1));
            prog.push(stmt(ret_k, libc::SECCOMP_RET_ALLOW));
        }
        prog.push(stmt(ret_k, errno));
        let fprog = libc::sock_fprog {
            len: prog.len() as u16,
            filter: prog.as_ptr() as *mut libc::sock_filter,
        };
        // TSYNC: every existing thread (reader) filtered,
        // not just this one.
        let ret = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                libc::SECCOMP_FILTER_FLAG_TSYNC,
                &fprog as *const libc::sock_fprog,
            )
        };
        if ret == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::ENOSYS) | Some(libc::EINVAL)) {
            let ret = unsafe {
                libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &fprog as *const libc::sock_fprog,
                )
            };
            if ret == 0 {
                return Ok(());
            }
            return Err(std::io::Error::last_os_error());
        }
        Err(err)
    }
}

// ------------------------------------------------------------ child main

const WORKER_PRELUDE_JS: &str = include_str!("../tok/worker_prelude.js");

/// Host entry check: `--tok-worker [fd]` runs a worker
/// child, `--tok-worker-helper <fd>` runs the spawn
/// helper. Returns the exit code when either matched.
/// Hosts call this before GUI/renderer setup.
pub fn run_child_if_requested() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    for (index, arg) in args.iter().enumerate() {
        match arg.as_str() {
            "--tok-worker" => {
                let fd = args
                    .get(index + 1)
                    .and_then(|value| value.parse::<i32>().ok());
                return Some(run_worker_child(fd));
            }
            "--tok-worker-helper" => {
                let fd = args
                    .get(index + 1)
                    .and_then(|value| value.parse::<i32>().ok());
                return Some(match fd {
                    Some(fd) => run_helper(fd),
                    None => {
                        eprintln!("[pluto] --tok-worker-helper needs an fd argument");
                        1
                    }
                });
            }
            _ => {}
        }
    }
    None
}

/// Proxy fetch backend: `start_stream_fetch` RPCs to the
/// parent, which executes the real backend and streams
/// events back; the child reader thread routes them to
/// the realm's fetch channel by id.
struct ProxyFetchBackend {
    writer: FrameWriter,
    origin: Option<pluto_ipc::Origin>,
    senders: Arc<Mutex<HashMap<u64, mpsc::Sender<FetchStreamEvent>>>>,
}

impl FetchBackend for ProxyFetchBackend {
    fn start_fetch(
        &self,
        request: FetchRequest,
        done: mpsc::Sender<crate::bindings::fetch::FetchCompletion>,
    ) {
        // Buffered shape over the stream proxy.
        let (tx, rx) = mpsc::channel::<FetchStreamEvent>();
        let id = request.id;
        std::thread::Builder::new()
            .name("pluto-tok-worker-fetch-bridge".to_string())
            .spawn(move || {
                let mut status = 0u16;
                let mut status_text = String::new();
                let mut headers = Vec::new();
                let mut body = Vec::new();
                let mut response_type = crate::bindings::fetch::ResponseType::Basic;
                while let Ok(event) = rx.recv() {
                    match event {
                        FetchStreamEvent::Headers {
                            status: s,
                            status_text: t,
                            headers: h,
                            response_type: r,
                            ..
                        } => {
                            status = s;
                            status_text = t;
                            headers = h;
                            response_type = r;
                        }
                        FetchStreamEvent::Chunk { bytes, .. } => body.extend_from_slice(&bytes),
                        FetchStreamEvent::Done { .. } => {
                            let _ = done.send(crate::bindings::fetch::FetchCompletion {
                                id,
                                result: Ok(crate::bindings::fetch::FetchResponse {
                                    status,
                                    status_text,
                                    headers,
                                    body,
                                    response_type,
                                }),
                            });
                            return;
                        }
                        FetchStreamEvent::Error { error, .. } => {
                            let _ = done.send(crate::bindings::fetch::FetchCompletion {
                                id,
                                result: Err(error),
                            });
                            return;
                        }
                    }
                }
            })
            .ok();
        self.start_stream_fetch(request, tx);
    }

    fn start_stream_fetch(&self, request: FetchRequest, events: mpsc::Sender<FetchStreamEvent>) {
        self.senders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(request.id, events);
        self.writer.send(&json!({
            "t": "rpc", "id": 0, "kind": "fetchStart",
            "payload": {
                "id": request.id,
                "request": {
                    "url": request.url,
                    "method": request.method,
                    "headers": request.headers,
                    "bodyB64": request.body.as_ref().map(|body| b64_encode(body)),
                    "mode": match request.mode {
                        pluto_ipc::RequestMode::Navigate => "navigate",
                        pluto_ipc::RequestMode::SameOrigin => "same-origin",
                        pluto_ipc::RequestMode::NoCors => "no-cors",
                        pluto_ipc::RequestMode::Cors => "cors",
                    },
                    "credentials": match request.credentials {
                        pluto_ipc::CredentialsMode::Omit => "omit",
                        pluto_ipc::CredentialsMode::Include => "include",
                        pluto_ipc::CredentialsMode::SameOrigin => "same-origin",
                    },
                },
            },
        }));
    }

    fn cancel_fetch(&self, id: u64) {
        self.senders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        self.writer.send(&json!({
            "t": "rpc", "id": 0, "kind": "fetchCancel",
            "payload": { "id": id },
        }));
    }

    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        self.origin.clone()
    }
}

/// Proxy IDB backend: synchronous RPC to the parent's
/// process-global backend at the script origin. The
/// trait calls arrive on the child main thread (op 1084);
/// the reader thread delivers the reply.
struct ProxyIdbBackend {
    rpc: ChildRpc,
    /// RPC kind: "idb" (IndexedDB) or "opfs" (round
    /// R16) — both are whole-state stores parent-side.
    kind: &'static str,
}

impl crate::bindings::indexed_db::IdbBackend for ProxyIdbBackend {
    fn load(&self, _origin: &str) -> Option<String> {
        let answer = self.rpc.call(self.kind, &json!({ "op": "load" })).ok()?;
        answer
            .get("value")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    fn begin(&self, _origin: &str) -> Option<(u64, Option<String>)> {
        let answer = self.rpc.call(self.kind, &json!({ "op": "begin" })).ok()?;
        let value = answer.get("value")?;
        let token = value.get("token")?.as_str()?.parse::<u64>().ok()?;
        let state = value
            .get("state")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Some((token, state))
    }

    fn commit(
        &self,
        token: u64,
        _origin: &str,
        state: Option<String>,
    ) -> Result<(), crate::bindings::indexed_db::IdbError> {
        let answer = self
            .rpc
            .call(
                self.kind,
                &json!({ "op": "commit", "token": token.to_string(), "state": state }),
            )
            .map_err(|_| crate::bindings::indexed_db::IdbError::Unknown)?;
        match answer.get("value").and_then(|v| v.as_str()) {
            Some("") | None => Ok(()),
            Some("QuotaExceededError") => Err(crate::bindings::indexed_db::IdbError::QuotaExceeded),
            Some(_) => Err(crate::bindings::indexed_db::IdbError::Unknown),
        }
    }

    fn abort(&self, token: u64, _origin: &str) {
        let _ = self
            .rpc
            .call("idb", &json!({ "op": "abort", "token": token.to_string() }));
    }
}

/// Child-side RPC client: sync calls park the calling
/// thread on a reply channel the reader thread fills;
/// events are fire-and-forget frames.
#[derive(Clone)]
struct ChildRpc {
    writer: FrameWriter,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, (String, String)>>>>>,
    next_id: Arc<AtomicU64>,
}

impl ChildRpc {
    fn call(&self, kind: &str, payload: &Value) -> Result<Value, (String, String)> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        if !self.writer.send(&json!({
            "t": "rpc", "id": id, "kind": kind, "payload": payload,
        })) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err((
                "InvalidStateError".to_string(),
                "worker host unavailable".to_string(),
            ));
        }
        rx.recv().unwrap_or_else(|_| {
            Err((
                "InvalidStateError".to_string(),
                "worker host unavailable".to_string(),
            ))
        })
    }

    fn event(&self, kind: &str, payload: &Value) {
        self.writer.send(&json!({
            "t": "rpc", "id": 0, "kind": kind, "payload": payload,
        }));
    }

    /// The op 1095 bridge the overlay calls: (kind,
    /// payload JSON) -> answer JSON. `post`/`close` become
    /// dedicated frames; registration ops and client
    /// postMessage are fire-and-forget RPC; the rest are
    /// sync RPC.
    fn bridge(&self, kind: &str, payload_json: &str) -> String {
        let payload: Value = serde_json::from_str(payload_json).unwrap_or(Value::Null);
        match kind {
            "post" => {
                self.writer.send(&json!({
                    "t": "msg",
                    "data": payload.get("data").cloned().unwrap_or(Value::Null),
                }));
                json!({ "ok": true }).to_string()
            }
            "close" => {
                self.writer.send(&json!({ "t": "closed" }));
                crate::tok_host::queue_worker_close();
                json!({ "ok": true }).to_string()
            }
            "clientPostMessage" | "regUpdate" | "regUnregister" | "broadcastPost"
            | "broadcastSubscribe" => {
                self.event(kind, &payload);
                json!({ "ok": true }).to_string()
            }
            _ => match self.call(kind, &payload) {
                Ok(value) => {
                    // Cache answers already carry {value};
                    // other kinds return the bare value.
                    if kind == "cache" {
                        value.to_string()
                    } else {
                        json!({ "ok": true, "value": value }).to_string()
                    }
                }
                Err((name, message)) => json!({
                    "ok": false, "name": name, "message": message,
                })
                .to_string(),
            },
        }
    }
}

enum ChildCommand {
    Message(Value),
    Broadcast(Value),
    SwMessage {
        client_id: Option<String>,
        data: Value,
    },
    Install(u64),
    Activate(u64),
    Fetch {
        id: u64,
        client_id: String,
        request: Value,
    },
    OpResult(Value),
    Terminate,
}

struct PendingSlot {
    kind: &'static str, // "install" | "activate" | "fetch"
    frame_id: u64,
    slot_id: u64,
    deadline: Instant,
}

fn run_worker_child(fd: Option<i32>) -> i32 {
    use std::os::unix::io::FromRawFd;
    let (mut reader, writer, rpc_fds): (Box<dyn Read + Send>, Box<dyn Write + Send>, Vec<i32>) =
        match fd {
            Some(fd) => {
                use std::os::unix::io::AsRawFd;
                // SAFETY: fd is the socketpair end the helper
                // created for this child.
                let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
                match stream.try_clone() {
                    Ok(reader) => {
                        // Both transport fds survive close-fds.
                        let rpc_fds = vec![fd, reader.as_raw_fd()];
                        (Box::new(reader), Box::new(stream), rpc_fds)
                    }
                    Err(_) => return 1,
                }
            }
            None => (
                Box::new(std::io::stdin()),
                Box::new(std::io::stdout()),
                Vec::new(),
            ),
        };
    let Some(init) = read_frame(&mut *reader) else {
        return 1;
    };
    let writer = FrameWriter::new(writer);
    let kind = json_text(&init, "kind");
    let is_sw = kind == "sw";
    let url = json_text(&init, "url");
    let origin = json_text(&init, "origin");
    let scope = json_text(&init, "scope");
    let source = json_text(&init, "source");
    let module = init
        .get("module")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Reader thread: RPC replies, fetch stream events,
    // and commands for the main loop.
    let rpc = ChildRpc {
        writer: writer.clone(),
        pending: Arc::new(Mutex::new(HashMap::new())),
        next_id: Arc::new(AtomicU64::new(1)),
    };
    let fetch_senders: Arc<Mutex<HashMap<u64, mpsc::Sender<FetchStreamEvent>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let (command_tx, command_rx) = mpsc::channel::<ChildCommand>();
    // Realm: snapshot restore via env, exactly the page
    // path. Proxy backends installed before any script.
    let mut realm = match crate::TokJsRealm::new() {
        Ok(realm) => realm,
        Err(error) => {
            writer.send(&json!({
                "t": "parseError",
                "message": format!("worker realm failed: {error}"),
            }));
            return 1;
        }
    };
    {
        let mut state = realm.dom_state();
        state.url = url.clone();
        state.window_name = String::new();
        realm.set_dom_state(state);
    }
    realm.set_fetch_backend(Arc::new(ProxyFetchBackend {
        writer: writer.clone(),
        origin: Some(pluto_ipc::Origin::from_url(&url)),
        senders: Arc::clone(&fetch_senders),
    }));
    realm.set_idb_backend(Arc::new(ProxyIdbBackend {
        rpc: rpc.clone(),
        kind: "idb",
    }));
    realm.set_opfs_backend(Arc::new(ProxyIdbBackend {
        rpc: rpc.clone(),
        kind: "opfs",
    }));
    {
        let bridge_rpc = rpc.clone();
        crate::tok_host::set_child_rpc_hook(Arc::new(move |kind, payload| {
            bridge_rpc.bridge(kind, payload)
        }));
    }

    // Overlay, then the worker script.
    let config = json!({
        "kind": kind, "url": url, "name": json_text(&init, "name"),
        "origin": origin, "scope": scope, "module": module,
    });
    let config_script = format!("globalThis.__plutoWorkerConfig = {};", config.to_string());
    if let Err(error) = realm
        .eval_host_script(&config_script, "worker-config.js")
        .and_then(|()| realm.eval_host_script(WORKER_PRELUDE_JS, "worker_prelude.js"))
    {
        writer.send(&json!({
            "t": "parseError",
            "message": format!("worker overlay failed: {error}"),
        }));
        return 1;
    }

    // Sandbox before any worker script byte executes:
    // realm + overlay are trusted host code (snapshot
    // read already done); from here the child is confined
    // to the RPC transport. Required-layer failure exits
    // before execution -- parent deopts logged, never an
    // unsandboxed run.
    let sandbox = install_worker_sandbox(&rpc_fds);
    writer.send(&json!({
        "t": "sandboxReport", "report": sandbox.to_json(),
    }));
    if let Err(message) = sandbox.required_ok() {
        eprintln!("[pluto-tok-worker-sandbox] refusing unsandboxed run: {message}");
        writer.send(&json!({
            "t": "sandboxError",
            "message": format!("worker sandbox failed: {message}"),
        }));
        return 1;
    }

    {
        let rpc = rpc.clone();
        let fetch_senders = Arc::clone(&fetch_senders);
        std::thread::Builder::new()
            .name("pluto-tok-worker-child-reader".to_string())
            .spawn(move || {
                while let Some(frame) = read_frame(&mut *reader) {
                    match frame.get("t").and_then(|v| v.as_str()) {
                        Some("rpcResult") => {
                            let id = frame.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                            if let Some(sender) = rpc
                                .pending
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&id)
                            {
                                let result = if frame.get("ok").and_then(|v| v.as_bool())
                                    == Some(true)
                                {
                                    Ok(frame.get("value").cloned().unwrap_or(Value::Null))
                                } else {
                                    Err((json_text(&frame, "name"), json_text(&frame, "message")))
                                };
                                let _ = sender.send(result);
                            }
                        }
                        Some("fetchEvent") => {
                            let event = frame.get("event").cloned().unwrap_or(Value::Null);
                            let id = event.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                            let sender = fetch_senders
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .get(&id)
                                .cloned();
                            if let Some(sender) = sender {
                                let stream_event = match event.get("kind").and_then(|v| v.as_str())
                                {
                                    Some("headers") => FetchStreamEvent::Headers {
                                        id,
                                        status: event
                                            .get("status")
                                            .and_then(|v| v.as_u64())
                                            .unwrap_or(0)
                                            as u16,
                                        status_text: json_text(&event, "statusText"),
                                        headers: event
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
                                        response_type:
                                            crate::bindings::fetch::ResponseType::from_str(
                                                &json_text(&event, "responseType"),
                                            ),
                                    },
                                    Some("chunk") => FetchStreamEvent::Chunk {
                                        id,
                                        bytes: b64_decode(&json_text(&event, "bytesB64")),
                                    },
                                    Some("done") => FetchStreamEvent::Done { id },
                                    _ => FetchStreamEvent::Error {
                                        id,
                                        error: crate::bindings::fetch::FetchError::Network(
                                            json_text(&event, "error"),
                                        ),
                                    },
                                };
                                let terminal = matches!(
                                    stream_event,
                                    FetchStreamEvent::Done { .. } | FetchStreamEvent::Error { .. }
                                );
                                let _ = sender.send(stream_event);
                                if terminal {
                                    fetch_senders
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .remove(&id);
                                }
                            }
                        }
                        Some("msg") => {
                            let _ = command_tx.send(ChildCommand::Message(
                                frame.get("data").cloned().unwrap_or(Value::Null),
                            ));
                        }
                        Some("broadcast") => {
                            let _ = command_tx.send(ChildCommand::Broadcast(frame));
                        }
                        Some("swMsg") => {
                            let _ = command_tx.send(ChildCommand::SwMessage {
                                client_id: frame
                                    .get("clientId")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string),
                                data: frame.get("data").cloned().unwrap_or(Value::Null),
                            });
                        }
                        Some("install") => {
                            let _ = command_tx.send(ChildCommand::Install(
                                frame.get("id").and_then(|v| v.as_u64()).unwrap_or(0),
                            ));
                        }
                        Some("activate") => {
                            let _ = command_tx.send(ChildCommand::Activate(
                                frame.get("id").and_then(|v| v.as_u64()).unwrap_or(0),
                            ));
                        }
                        Some("fetch") => {
                            let _ = command_tx.send(ChildCommand::Fetch {
                                id: frame.get("id").and_then(|v| v.as_u64()).unwrap_or(0),
                                client_id: json_text(&frame, "clientId"),
                                request: frame.get("request").cloned().unwrap_or(Value::Null),
                            });
                        }
                        Some("opResult") => {
                            let _ = command_tx.send(ChildCommand::OpResult(frame));
                        }
                        Some("terminate") => {
                            let _ = command_tx.send(ChildCommand::Terminate);
                            break;
                        }
                        _ => {}
                    }
                }
                // Parent gone: fail parked RPCs, end the loop.
                let parked: Vec<_> = rpc
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain()
                    .collect();
                for (_, sender) in parked {
                    let _ = sender.send(Err((
                        "InvalidStateError".to_string(),
                        "worker host unavailable".to_string(),
                    )));
                }
                let _ = command_tx.send(ChildCommand::Terminate);
            })
            .ok();
    }

    let mut pending_module = false;
    if module {
        let sources = crate::module_loader::ModuleSources::new();
        if let Some(modules) = init.get("modules").and_then(|v| v.as_array()) {
            for entry in modules {
                sources.insert(&json_text(entry, "url"), json_text(entry, "source"));
            }
        }
        let started = realm
            .install_module_loader(sources)
            .and_then(|()| realm.start_module(&url, &source, 1));
        match started {
            Ok(()) => pending_module = true,
            Err(crate::JsError::Deopt(message)) => {
                writer.send(&json!({ "t": "parseError", "message": message }));
                return 0;
            }
            Err(error) => {
                writer.send(&json!({
                    "t": "error", "message": error_text(&error),
                    "filename": url,
                }));
            }
        }
    } else {
        match realm.eval_worker_classic(&source, &url) {
            Ok(()) => {}
            Err(crate::JsError::Deopt(message)) => {
                writer.send(&json!({ "t": "parseError", "message": message }));
                return 0;
            }
            Err(error) => {
                // Top-level throw: error event, realm stays
                // live -- queued messages still deliver to a
                // pre-registered handler (worker.rs shape).
                writer.send(&json!({
                    "t": "error", "message": error_text(&error),
                    "filename": url,
                }));
            }
        }
    }
    drain_child_output(&mut realm, &writer, &url);
    writer.send(&json!({ "t": "ready" }));

    // Main loop: commands, handler-queued messages, SW
    // slot polling, realm turns (timers/fetch/SW cache
    // events), console/script-error drain.
    let mut queued_messages: VecDeque<Value> = VecDeque::new();
    let mut sw_queue: VecDeque<ChildCommand> = VecDeque::new();
    let mut pending_slot: Option<PendingSlot> = None;
    loop {
        if crate::tok_host::take_worker_close() {
            break;
        }
        let mut worked = false;
        while let Ok(command) = command_rx.try_recv() {
            worked = true;
            match command {
                ChildCommand::Terminate => return 0,
                ChildCommand::Message(data) => queued_messages.push_back(data),
                ChildCommand::Broadcast(frame) => {
                    // Record 182: relay into the prelude's
                    // BroadcastChannel delivery.
                    let payload = json!({
                        "messages": frame
                            .get("messages")
                            .cloned()
                            .unwrap_or(Value::Null),
                    });
                    let _ = realm.call_worker_host("__plutoBcDeliver", &payload.to_string());
                }
                ChildCommand::OpResult(frame) => {
                    let payload = json!({
                        "id": frame.get("id").cloned().unwrap_or(Value::Null),
                        "ok": frame.get("ok").cloned().unwrap_or(Value::Bool(false)),
                        "value": frame.get("value").cloned().unwrap_or(Value::Null),
                        "name": json_text(&frame, "name"),
                        "message": json_text(&frame, "message"),
                    });
                    let _ = realm.call_worker_host("__plutoWorkerOpResult", &payload.to_string());
                }
                other => sw_queue.push_back(other),
            }
        }
        // Dedicated messages: queue until a handler exists
        // (including one installed later in a timer).
        if !is_sw && !queued_messages.is_empty() && realm.worker_has_message_handler() {
            while let Some(data) = queued_messages.pop_front() {
                worked = true;
                let payload = json!({ "data": data, "origin": origin });
                match realm.call_worker_host("__plutoWorkerDispatchMessage", &payload.to_string()) {
                    Ok(message) if !message.is_empty() => {
                        writer.send(&json!({
                            "t": "error", "message": format!("Error: {message}"),
                            "filename": url,
                        }));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        writer.send(&json!({
                            "t": "error", "message": error_text(&error),
                            "filename": url,
                        }));
                    }
                }
                if crate::tok_host::take_worker_close() {
                    return 0;
                }
            }
        }
        // SW commands: one lifecycle/fetch op at a time;
        // messages dispatch when no op is pending ahead.
        if pending_slot.is_none() {
            match sw_queue.front() {
                Some(ChildCommand::Install(_)) | Some(ChildCommand::Activate(_)) => {
                    let command = sw_queue.pop_front().unwrap();
                    let (kind, frame_id, event_type) = match command {
                        ChildCommand::Install(id) => ("install", id, "install"),
                        ChildCommand::Activate(id) => ("activate", id, "activate"),
                        _ => unreachable!(),
                    };
                    let payload = json!({ "type": event_type });
                    let slot_id = realm
                        .call_worker_host("__plutoWorkerDispatchLifecycle", &payload.to_string())
                        .ok()
                        .and_then(|text| text.parse::<u64>().ok())
                        .unwrap_or(0);
                    pending_slot = Some(PendingSlot {
                        kind,
                        frame_id,
                        slot_id,
                        deadline: Instant::now() + Duration::from_secs(30),
                    });
                    worked = true;
                }
                Some(ChildCommand::Fetch { .. }) => {
                    let command = sw_queue.pop_front().unwrap();
                    if let ChildCommand::Fetch {
                        id,
                        client_id,
                        request,
                    } = command
                    {
                        let payload = json!({
                            "request": request, "clientId": client_id,
                        });
                        let slot_id = realm
                            .call_worker_host("__plutoWorkerDispatchFetch", &payload.to_string())
                            .ok()
                            .and_then(|text| text.parse::<u64>().ok())
                            .unwrap_or(0);
                        pending_slot = Some(PendingSlot {
                            kind: "fetch",
                            frame_id: id,
                            slot_id,
                            deadline: Instant::now() + Duration::from_secs(30),
                        });
                        worked = true;
                    }
                }
                Some(ChildCommand::SwMessage { .. }) => {
                    let command = sw_queue.pop_front().unwrap();
                    if let ChildCommand::SwMessage { client_id, data } = command {
                        let payload = json!({
                            "clientId": client_id, "data": data,
                        });
                        if let Ok(message) = realm.call_worker_host(
                            "__plutoWorkerDispatchSwMessage",
                            &payload.to_string(),
                        ) && !message.is_empty()
                        {
                            tracing::warn!(
                                target: "pluto_sw",
                                "tok service worker message handler error: {message}"
                            );
                        }
                        worked = true;
                    }
                }
                _ => {}
            }
        }
        // Poll the pending SW slot.
        if let Some(slot) = &pending_slot {
            let polled = realm
                .call_worker_host("__plutoWorkerPollSlot", &slot.slot_id.to_string())
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let state = polled
                .as_ref()
                .and_then(|value| value.get("state"))
                .and_then(|v| v.as_str())
                .unwrap_or("pending")
                .to_string();
            if state != "pending" {
                let slot = pending_slot.take().unwrap();
                let polled = polled.unwrap_or(Value::Null);
                match slot.kind {
                    "install" => {
                        writer.send(&json!({
                            "t": "installResult", "id": slot.frame_id,
                            "ok": state == "done",
                            "error": json_text(&polled, "error"),
                        }));
                    }
                    "activate" => {
                        writer.send(&json!({
                            "t": "activateResult", "id": slot.frame_id,
                            "ok": state == "done",
                            "error": json_text(&polled, "error"),
                        }));
                    }
                    _ => {
                        writer.send(&json!({
                            "t": "fetchResult", "id": slot.frame_id,
                            "state": state,
                            "status": polled.get("status").cloned().unwrap_or(Value::Null),
                            "statusText": json_text(&polled, "statusText"),
                            "headers": polled.get("headers").cloned().unwrap_or(json!([])),
                            "bodyB64": json_text(&polled, "bodyB64"),
                            "error": json_text(&polled, "error"),
                        }));
                    }
                }
                worked = true;
            } else if Instant::now() >= slot.deadline {
                let slot = pending_slot.take().unwrap();
                match slot.kind {
                    "install" => {
                        writer.send(&json!({
                            "t": "installResult", "id": slot.frame_id,
                            "ok": false, "error": "install waitUntil timed out",
                        }));
                    }
                    "activate" => {
                        writer.send(&json!({
                            "t": "activateResult", "id": slot.frame_id,
                            "ok": false, "error": "activate waitUntil timed out",
                        }));
                    }
                    _ => {
                        writer.send(&json!({
                            "t": "fetchResult", "id": slot.frame_id,
                            "state": "error", "error": "respondWith timed out",
                        }));
                    }
                }
                worked = true;
            }
        }
        // Module settlement.
        if pending_module {
            match realm.poll_module(1) {
                Some(Ok(())) => {
                    pending_module = false;
                    worked = true;
                }
                Some(Err(error)) => {
                    pending_module = false;
                    writer.send(&json!({
                        "t": "error", "message": error_text(&error),
                        "filename": url,
                    }));
                    worked = true;
                }
                None => {}
            }
        }
        // One realm turn: timers, fetch stream events, SW
        // cache-bypass events, microtasks.
        match realm.run_turn() {
            Ok(crate::tab::TurnOutcome::RanTask) => worked = true,
            Ok(crate::tab::TurnOutcome::Idle) | Ok(crate::tab::TurnOutcome::DroppedStaleTask) => {}
            Err(error) => {
                writer.send(&json!({
                    "t": "error", "message": error_text(&error),
                    "filename": url,
                }));
                worked = true;
            }
        }
        drain_child_output(&mut realm, &writer, &url);
        if !worked {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    0
}

/// Console lines + recorded script errors (timer throws,
/// unhandled rejections) cross to the parent: console is
/// logged there, errors become the worker error event.
fn drain_child_output(realm: &mut crate::TokJsRealm, writer: &FrameWriter, url: &str) {
    for (level, message) in crate::tok_host::take_console_lines() {
        writer.send(&json!({
            "t": "console", "level": level, "message": message,
        }));
    }
    for message in realm.take_script_errors() {
        writer.send(&json!({
            "t": "error", "message": format!("Error: {message}"),
            "filename": url,
        }));
    }
}

fn error_text(error: &crate::JsError) -> String {
    let text = error.to_string();
    let first = text.lines().next().unwrap_or_default();
    first
        .strip_prefix("JS exception: ")
        .unwrap_or(first)
        .to_string()
}
