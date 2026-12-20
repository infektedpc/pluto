//! The Pluto engine (record 162, worker extraction).
//!
//! Record 161 split the GUI from Pluto: `pluto-embed` is the
//! host-facing view surface, and the libcosmic shell drives
//! its tabs through it. Its stated limit was engine spawn —
//! the renderer worker, the network broker, and the profile
//! still lived in `pluto-browser`, so a host app had to link
//! the shell crate for the factory. This crate removes that
//! limit: everything engine-side moved here, and
//! `pluto-browser` is now a pure consumer (window, tabs,
//! address bar, menus, downloads/DevTools UI).
//!
//! A host app embeds Pluto with two crates and its own
//! windowing:
//!
//! * `pluto-embed` — [`pluto_embed::EmbedView`],
//!   [`pluto_embed::EmbedEvent`], frames, the renderer that
//!   draws them into a host wgpu texture.
//! * `pluto-engine` (this crate) — the factory:
//!   [`headless::HeadlessTab`] spawns a worker and implements
//!   `EmbedView`; [`renderer::run_tab`] runs the sandboxed
//!   per-tab renderer process bridge for hosts that want the
//!   full process model; [`broker::NetworkBroker`] is the
//!   browser-side network broker the renderers ask for
//!   resources through.
//!
//! One host obligation comes with the process model: the
//! renderer child is the host's own binary re-executed with
//! `--renderer <fd>`. Call
//! [`run_renderer_child_if_requested`] first thing in `main`
//! and exit with its code when it returns `Some` — exactly
//! what the shell's `run()` does. Hosts that only use
//! [`headless::HeadlessTab`] (in-process worker) may skip it,
//! at the cost of the sandbox.
//!
//! No libcosmic/iced anywhere in this crate's dependency
//! graph — that is the point of the split, and the gate
//! checks it (`cargo tree -p pluto-engine`).

pub mod atomic;
pub mod bookmarks;
/// The browser-side network broker: renderers hold no
/// sockets; they ask the broker for resources over IPC.
pub mod broker;
pub mod cookies;
pub mod downloads;
pub mod frozen;
/// Nested browsing contexts (Stage 4): iframe child-process
/// frames — policy, discovery, compositing splice.
pub mod frames;
/// Headless tab driver: one renderer worker without a GUI,
/// implementing `pluto_embed::EmbedView`. The embed factory.
pub mod headless;
pub mod history;
pub mod images;
pub mod indexed_db;
pub mod js_host;
pub mod page;
pub mod renderer;
/// The per-tab renderer process: spawn, sandbox, handshake,
/// and the `--renderer` child entry point.
pub mod renderer_process;
pub mod security;
/// Service worker + Cache Storage profile persistence
/// (record 166).
pub mod service_worker;
pub mod zoom;

use pluto_ipc::{CommandSender, RendererToBrowser};

/// What a tab worker tells its host (record 162). This is
/// the engine-side half of what used to be the shell's
/// `Message::RendererReady` / `Message::RendererEvent`
/// variants; the shell maps these onto its own message type
/// in its subscription, and a non-shell host matches on them
/// directly (or uses [`headless::HeadlessTab`], which hides
/// the channel behind `next_event` / `next_embed_event`).
#[derive(Debug)]
pub enum EngineMessage {
    /// The worker's command channel, handed over once at
    /// startup. The tab id rides along so the host binds the
    /// sender to the right tab.
    RendererReady(u64, CommandSender),
    /// One renderer event for the tab.
    RendererEvent(u64, RendererToBrowser),
}

/// If this process was invoked as a `--renderer` child, run
/// the child and return its exit code; otherwise `None` and
/// the host proceeds with its own startup. Call first in
/// `main`, before any GUI setup — the child is headless by
/// design (no window, no GPU, no toolkit).
pub fn run_renderer_child_if_requested() -> Option<i32> {
    let args = renderer_process::parse_renderer_args_full()?;
    Some(renderer_process::run_renderer_child(
        args.fd,
        args.tab_id,
        args.scripting,
        args.tok_worker_helper_fd,
    ))
}

/// If this process was invoked as a tok-js worker child
/// (`--tok-worker [fd]`) or worker-spawn helper
/// (`--tok-worker-helper <fd>`), run it and return its exit
/// code; otherwise `None`. Call first in `main`, before
/// [`run_renderer_child_if_requested`] — the shell does.
/// (The implementation lives in `pluto-embed`, the
/// host-facing boundary; this re-export keeps the engine's
/// child-dispatch pair in one place.)
pub fn run_tok_worker_child_if_requested() -> Option<i32> {
    pluto_embed::run_tok_worker_child_if_requested()
}

/// How many history entries the panel shows / persistence
/// keeps (the shell's History panel and `history.rs` agree
/// on this number; it lives here because persistence does).
pub const HISTORY_PANEL_LIMIT: usize = 50;

/// Test-only lock serialising the tests that mutate the
/// process-global `HOME` env var (profile persistence
/// round-trips, worker tabs, the headless tab). `HOME` is
/// process-global, so two such tests running in parallel
/// clobber each other. Poisoning is tolerated: a test that
/// panics mid-span must not take the rest of the suite down.
/// Unconditional (not `#[cfg(test)]`) because the headless
/// tab holds it for its whole lifetime in production code.
#[doc(hidden)]
pub static TEST_HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
