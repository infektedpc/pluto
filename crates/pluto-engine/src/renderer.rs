//! The per-tab renderer worker (Stage 4 #2): the page pipeline
//! (fetch -> parse -> layout -> display list) runs on a worker task,
//! not the UI thread.
//!
//! The worker runs as a host-spawned task ([`run_tab`]): it creates
//! the command channel, hands the sender to the host as its first
//! event, and then loops on commands. (Record 162 moved it out of
//! the shell, where it was an iced subscription stream; the shell
//! still wraps it in one.)
//!
//! Stage 5 changed how the fetch runs. The old worker awaited each
//! navigation inline in the command loop, so a slow fetch blocked
//! resizes and a second navigation queued behind the first. Now the
//! loop is a `tokio::select!` over commands and navigation outcomes:
//! each navigation runs as a spawned task (fetch via the worker's
//! `ResourceLoader` — one loader per worker, one shared hyper client
//! for the browser — then parse), and its outcome comes back over a
//! channel. A new `CommitNavigation` cancels the previous
//! navigation's [`CancellationToken`] (Stage 5 #5) and bumps the
//! navigation epoch; a stale outcome — a fetch that finished its
//! parse after being cancelled — is discarded by epoch. Layout
//! happens in the loop, at the *current* viewport, so a resize
//! mid-fetch is honoured by the list that lands. The old page stays
//! visible until the new list arrives (Stage 4 #2, unchanged).
//!
//! Two threads live behind the worker task, because two of its values
//! are `!Send` and the iced subscription future must stay `Send`:
//!
//! * Navigation runs on a dedicated per-tab OS thread with a
//!   current-thread tokio runtime inside a `LocalSet`. The streaming
//!   parser (`pluto_html::Parser`, Pluto's own tokenizer/tree-builder,
//!   full of `Cell`/`RefCell`) is single-threaded by construction
//!   and cannot be held across an await in a `tokio::spawn`d future
//!   — so each load runs as a `spawn_local` task on that thread,
//!   and only the `Send` outcome crosses back, over a channel.
//!   Script execution is delegated from the load task to the tab
//!   thread's main loop (which owns the `TabJs` — see `js_host`),
//!   so the main loop stays live while a load runs and a second
//!   navigation can cancel the first mid-flight.
//! * Layout runs on a dedicated layout-actor thread ([`LayoutJob`]).
//!   The [`LayoutTree`](pluto_layout::LayoutTree) owns a
//!   `cosmic-text::FontSystem`, which is `!Send`, so the tree can
//!   never be held across an await in the worker task, nor moved
//!   through `spawn_blocking` (whose outputs must be `Send`). The
//!   actor owns the tree (and the document) on its thread for the
//!   tab's lifetime; the worker sends it jobs and gets `Send`
//!   results back (display lists and hit-test answers). Container scrolling is cheap there
//!   (`set_scroll_offset` + re-collect, no re-layout); a resize is a
//!   rebuild job.
//!
//! The worker speaks the [`pluto_ipc`] protocol throughout: it
//! receives [`BrowserToRenderer`] commands and emits
//! [`RendererToBrowser`] events. The display list crosses to the
//! shell as postcard bytes plus its resource table — the same bytes
//! that cross IPC now that the worker runs out-of-process (Stage 9
//! Rec 9: the subscription spawns one `RendererProcess` per tab
//! and bridges it — see [`run_renderer_bridge`]). The worker never
//! touches a socket, the disk, or the GPU directly: it asks the
//! shell for nothing and draws nothing; it only builds lists.

use crate::images::{ImageOutcome, ImageRequest, ImageStore, document_title};
use crate::js_host::{MediaRequest, TrackRequest};
use crate::page::{self, Document};
use futures_channel::mpsc;
use futures_util::SinkExt;
use pluto_html::NodeId;
use pluto_ipc::transport::{Transport, recv_browser_message};
use pluto_ipc::{
    BrowserToRenderer, CommandReceiver, CredentialsMode, CursorKind, DeltaMode, Destination,
    FrameContext, InputEvent, Origin, PointerKind, Priority, RendererToBrowser, RequestMode, ResourceEvent, ResourceRequest,
    WheelPhase, origin_of,
};
use pluto_js::DomHost;
use pluto_js::bindings::events::TypedEventKind;
use pluto_js::{TabEngine, TabEngineKind};
use pluto_layout::animation::AnimatedValue;
use pluto_layout::{
    ElementState, FontStyle, ImageMap, LayoutTree, OverscrollBehavior, RelayoutKind,
    RelayoutOutcome, Theme, VideoInfo, WebFontFaceInput,
};
use pluto_net::{ResourceLoader, SharedLoader};
use pluto_paint::{
    CompositedUpdate, DisplayList, Resource, ResourceId, ResourceTable, perf, svg::SvgRasterCache,
};
use slotmap::Key as _;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Rendering-step observer helpers (Stage 8 Rec 8): measuring
/// observed targets on the retained layout tree. Declared here
/// with an explicit path so `main.rs` needs no new `mod` line.
#[path = "observers.rs"]
pub(crate) mod observers;

/// Resolve JS engine selection for a tab: tok-js is the
/// default (2026-12-16 flip); `PLUTO_JS_ENGINE=quickjs`
/// forces QuickJS, `=tok-js` forces tok-js, otherwise the
/// configured choice stands. Renderer children inherit the
/// shell's env, so the same resolution runs in-process, in
/// the child, and headless. QuickJS remains deopt/fallback.
pub fn resolve_js_engine(configured: TabEngineKind) -> TabEngineKind {
    let kind = match std::env::var("PLUTO_JS_ENGINE").ok().as_deref() {
        Some("quickjs") | Some("quick") => TabEngineKind::QuickJs,
        Some("tok-js") | Some("tokjs") | Some("tok") => TabEngineKind::TokJs,
        _ => configured,
    };
    if kind == TabEngineKind::TokJs && std::env::var_os("PLUTO_TOK_SNAPSHOT_FILE").is_none() {
        // Cross-process startup snapshot in the profile dir:
        // per-tab renderer processes restore instead of each
        // paying prelude install. Build-hash validated in
        // pluto-js; stale files fall back + re-save.
        if let Some(dir) = crate::security::profile_dir() {
            // SAFETY: set once during engine resolution, before
            // tab workers spawn; renderer children inherit it.
            unsafe {
                std::env::set_var("PLUTO_TOK_SNAPSHOT_FILE", dir.join("tok-snapshot.bin"));
            }
        }
    }
    kind
}

/// Convert the embed surface's engine kind.
pub fn engine_kind(kind: pluto_embed::JsEngineKind) -> TabEngineKind {
    match kind {
        pluto_embed::JsEngineKind::QuickJs => TabEngineKind::QuickJs,
        pluto_embed::JsEngineKind::TokJs => TabEngineKind::TokJs,
    }
}

/// Run one tab's worker until the host drops the event
/// channel (record 162: this was the shell's iced
/// subscription stream; the shell now wraps it in a
/// subscription, and a non-shell host spawns it on its own
/// runtime). Creates the command channel, hands the sender
/// to the host as [`EngineMessage::RendererReady`], then
/// bridges the out-of-process renderer until shutdown
/// (Stage 9 Rec 9). The tab id rides the ready message so
/// the host binds the command sender to the right tab.
///
/// [`EngineMessage::RendererReady`]: crate::EngineMessage::RendererReady
pub async fn run_tab(tab_id: u64, output: mpsc::Sender<crate::EngineMessage>) {
    run_tab_with_scripting(tab_id, output, true).await
}

/// Like [`run_tab`], with the view's scripting flag (record
/// 171): `false` spawns the renderer child with `--no-js`
/// (and the in-process fallback likewise), so the tab never
/// creates a JS realm or media stack — the no-JS static
/// widget mode. Fixed for the tab's life.
pub async fn run_tab_with_scripting(
    tab_id: u64,
    output: mpsc::Sender<crate::EngineMessage>,
    scripting: bool,
) {
    run_tab_with_engine(
        tab_id,
        output,
        scripting,
        resolve_js_engine(TabEngineKind::TokJs),
    )
    .await
}

/// Like [`run_tab_with_scripting`], with explicit JS engine
/// selection (tok-js default; QuickJS deopt/fallback,
/// logged). The renderer child resolves the same selection
/// from its inherited `PLUTO_JS_ENGINE`; the in-process
/// fallback uses `js_engine` directly.
pub async fn run_tab_with_engine(
    tab_id: u64,
    mut output: mpsc::Sender<crate::EngineMessage>,
    scripting: bool,
    js_engine: TabEngineKind,
) {
    let (cmd_tx, cmd_rx) = pluto_ipc::command_channel();
    let _ = output
        .send(crate::EngineMessage::RendererReady(tab_id, cmd_tx))
        .await;
    match std::env::current_exe() {
        Ok(exe) => {
            run_renderer_bridge(
                tab_id,
                &exe,
                cmd_rx,
                output,
                inprocess_fallback_allowed(),
                watchdog_timeout(),
                &[],
                scripting,
                js_engine,
            )
            .await
        }
        Err(e) => {
            // Stage 13 Rec 12d: no executable to spawn and the
            // in-process fallback is OFF by default — report
            // the crash and stay alive. The bridge is entered
            // with an unspawnable path, so it reports the
            // spawn failure as a crash and awaits a
            // navigation (a later Reload retries the spawn).
            eprintln!("[pluto] cannot find own executable ({e})");
            let allow = inprocess_fallback_allowed();
            if allow {
                eprintln!(
                    "[pluto] PLUTO_ALLOW_INPROCESS_FALLBACK=1 — falling back to the in-process renderer"
                );
                // Record 125 (M10 Rec 3): tell the shell the
                // tab is running in-process (unsandboxed)
                // before handing the worker the channel — the
                // shell cannot learn it any other way, and
                // without this the tab would look merely
                // "unknown" forever.
                let _ = output
                    .send(crate::EngineMessage::RendererEvent(
                        tab_id,
                        RendererToBrowser::RendererMode { in_process: true },
                    ))
                    .await;
                run_worker_with_engine(tab_id, cmd_rx, output, scripting, js_engine).await;
            } else {
                run_renderer_bridge(
                    tab_id,
                    std::path::Path::new(""),
                    cmd_rx,
                    output,
                    allow,
                    watchdog_timeout(),
                    &[],
                    scripting,
                    js_engine,
                )
                .await;
            }
        }
    }
}

/// Bridge one out-of-process renderer into the host (Stage 9
/// Rec 9): one `RendererProcess` per tab. Shell commands flow to
/// the child over the socketpair; the child's events flow back as
/// `Message::RendererEvent(tab_id, ...)`.
///
/// If the child dies — clean EOF, a dead socket, or a malformed
/// message the transport treats as compromised — the shell gets
/// `RendererCrashed` (the stale list stays visible, per the
/// shell's existing crash handling) and the bridge stays alive:
/// the next `CommitNavigation` spawns a fresh renderer and the
/// page recovers. Commands other than navigation are dropped
/// while no renderer is alive — there is no page to act on.
///
/// If the child cannot be spawned at all, the bridge reports a
/// crash and stays alive awaiting a navigation (Stage 13 Rec 12d:
/// the in-process fallback runs only with
/// `PLUTO_ALLOW_INPROCESS_FALLBACK=1`, loudly logged, never
/// silent).
/// `watchdog` is the silence budget passed explicitly by the
/// caller — production passes `watchdog_timeout()` (the
/// `PLUTO_WATCHDOG_SECS` override, read once where the env is
/// stable); tests pass an explicit value. It is NEVER read from
/// process env inside the bridge: a parallel test mutating the
/// env var would shrink another bridge's budget mid-flight
/// (record 111: `bridge_watchdog_kills_hung_renderer` used to
/// set `PLUTO_WATCHDOG_SECS=2` process-wide, and the record 94
/// child probe's bridge picked it up — 0-for-4 in CI, killed
/// after 2 s before the child could send anything).
///
/// `child_env` is likewise passed explicitly and set on the
/// spawned child only (via `spawn_with_env`): the hang hook
/// used to ride process env too, so a parallel test's child
/// could inherit it and hang. Production passes `&[]`.
#[allow(clippy::too_many_arguments)]
async fn run_renderer_bridge(
    tab_id: u64,
    exe: &std::path::Path,
    mut commands: CommandReceiver,
    mut output: mpsc::Sender<crate::EngineMessage>,
    allow_inprocess_fallback: bool,
    watchdog: Option<Duration>,
    child_env: &[(&str, &str)],
    scripting: bool,
    js_engine: TabEngineKind,
) {
    // Stage 13 Rec 12b: the watchdog — the last instant any
    // event (heartbeat or otherwise) arrived from the renderer.
    let timeout = watchdog;
    let mut last_progress = tokio::time::Instant::now();
    let mut watchdog_tick = tokio::time::interval(Duration::from_secs(1));
    // Consume the immediate first tick: the first real check is
    // one second in.
    watchdog_tick.tick().await;
    let mut renderer = match crate::renderer_process::RendererProcess::spawn_with_engine(
        exe,
        child_env,
        tab_id,
        scripting,
        scripting,
    )
    .await
    {
        Ok(renderer) => Some(renderer),
        Err(e) => {
            eprintln!("[pluto] renderer process spawn failed ({e})");
            if allow_inprocess_fallback {
                eprintln!(
                    "[pluto] PLUTO_ALLOW_INPROCESS_FALLBACK=1 — falling back to the in-process renderer"
                );
                // Record 125 (M10 Rec 3): tell the shell the
                // tab is running in-process (unsandboxed)
                // before handing the worker the channel (see
                // the no-executable site above).
                let _ = output
                    .send(crate::EngineMessage::RendererEvent(
                        tab_id,
                        RendererToBrowser::RendererMode { in_process: true },
                    ))
                    .await;
                run_worker_with_engine(tab_id, commands, output, scripting, js_engine).await;
                return;
            }
            // Fail closed (Stage 13 Rec 12d): report the crash
            // and stay alive with no renderer — the loop below
            // respawns on the next `CommitNavigation`.
            let _ = output
                .send(crate::EngineMessage::RendererEvent(
                    tab_id,
                    RendererToBrowser::RendererCrashed {
                        reason: format!(
                            "renderer spawn failed: {e} (in-process fallback disabled)"
                        ),
                    },
                ))
                .await;
            None
        }
    };
    // Whether the shell has asked for shutdown: a clean EOF after
    // `Shutdown` is an orderly exit, not a crash.
    let mut shutting_down = false;
    loop {
        tokio::select! {
            cmd = commands.recv() => {
                let Some(cmd) = cmd else {
                    // The shell is gone: shut the renderer down
                    // gracefully, then end the bridge.
                    if let Some(renderer) = renderer.take() {
                        renderer.close().await;
                    }
                    return;
                };
                if matches!(cmd, BrowserToRenderer::Shutdown) {
                    shutting_down = true;
                }
                if renderer.is_some() {
                    let send_failed = renderer
                        .as_mut()
                        .unwrap()
                        .send(&cmd)
                        .await
                        .is_err();
                    if send_failed
                        && matches!(cmd, BrowserToRenderer::CommitNavigation { .. })
                        && !shutting_down
                    {
                        // Record 179: the renderer died before
                        // this navigation (msn.com: layout stack
                        // overflow aborted the child, the NEXT
                        // command's send failed and the tab showed
                        // "Renderer crashed: renderer IPC send
                        // failed"). A navigation is exactly the
                        // revive signal the no-renderer arm below
                        // uses — respawn and resend instead of
                        // reporting a crash for a page that never
                        // got its chance.
                        eprintln!(
                            "[pluto] renderer IPC send failed on navigation; respawning renderer"
                        );
                        renderer.take();
                        match crate::renderer_process::RendererProcess::spawn_with_engine(
                            exe,
                            child_env,
                            tab_id,
                            scripting,
                            scripting,
                        )
                        .await
                        {
                            Ok(mut fresh) => {
                                if fresh.send(&cmd).await.is_err() {
                                    report_renderer_crash(
                                        tab_id,
                                        &mut output,
                                        &mut Some(fresh),
                                        "respawned renderer IPC send failed",
                                        false,
                                    )
                                    .await;
                                } else {
                                    renderer = Some(fresh);
                                }
                            }
                            Err(e) => {
                                let _ = output
                                    .send(crate::EngineMessage::RendererEvent(
                                        tab_id,
                                        RendererToBrowser::RendererCrashed {
                                            reason: format!(
                                                "renderer respawn failed: {e}"
                                            ),
                                        },
                                    ))
                                    .await;
                            }
                        }
                    } else if send_failed {
                        report_renderer_crash(
                            tab_id,
                            &mut output,
                            &mut renderer,
                            "renderer IPC send failed",
                            shutting_down,
                        )
                        .await;
                    }
                } else if matches!(cmd, BrowserToRenderer::CommitNavigation { .. }) {
                    // No renderer alive: a navigation revives it —
                    // a fresh child for a fresh page.
                    match crate::renderer_process::RendererProcess::spawn_with_engine(
                        exe,
                        child_env,
                        tab_id,
                        scripting,
                        scripting,
                    )
                    .await
                    {
                        Ok(mut fresh) => {
                            if fresh.send(&cmd).await.is_err() {
                                report_renderer_crash(
                                    tab_id,
                                    &mut output,
                                    &mut Some(fresh),
                                    "respawned renderer IPC send failed",
                                    false,
                                )
                                .await;
                            } else {
                                renderer = Some(fresh);
                            }
                        }
                        Err(e) => {
                            eprintln!(
                                "[pluto] renderer respawn failed ({e}) — page stays crashed"
                            );
                            let _ = output
                                .send(crate::EngineMessage::RendererEvent(
                                    tab_id,
                                    RendererToBrowser::RendererCrashed {
                                        reason: format!("renderer respawn failed: {e}"),
                                    },
                                ))
                                .await;
                        }
                    }
                }
            }
            event = async {
                match renderer.as_mut() {
                    Some(renderer) => renderer.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match event {
                    Ok(Some(event)) => {
                        // Stage 13 Rec 12b: any event — heartbeat
                        // or otherwise — proves the renderer is
                        // alive; the watchdog clock restarts here.
                        last_progress = tokio::time::Instant::now();
                        if output
                            .send(crate::EngineMessage::RendererEvent(tab_id, event))
                            .await
                            .is_err()
                        {
                            // The shell is gone.
                            if let Some(renderer) = renderer.take() {
                                renderer.close().await;
                            }
                            return;
                        }
                    }
                    Ok(None) => {
                        // Clean EOF: the renderer exited on its
                        // own. After `Shutdown` that is orderly
                        // and the bridge's work is done — return
                        // instead of waiting for a next command
                        // that revival semantics would only honour
                        // for a navigation (a shell holding the
                        // command channel open after Shutdown
                        // otherwise hangs the bridge forever;
                        // connect-src CI hang). Otherwise it is
                        // a crash: report and stay alive so a
                        // navigation can respawn.
                        if shutting_down {
                            return;
                        }
                        let _ = output
                            .send(crate::EngineMessage::RendererEvent(
                                tab_id,
                                RendererToBrowser::RendererCrashed {
                                    reason: "renderer exited".to_string(),
                                },
                            ))
                            .await;
                        renderer = None;
                    }
                    Err(e) => {
                        report_renderer_crash(
                            tab_id,
                            &mut output,
                            &mut renderer,
                            &format!("renderer IPC receive failed: {e}"),
                            shutting_down,
                        )
                        .await;
                    }
                }
            }
            // Stage 13 Rec 12b: the watchdog — a renderer that
            // has sent nothing (no heartbeat, no progress) for
            // the whole timeout is hung, not slow: kill it and
            // report the crash. The bridge stays alive with no
            // renderer; the next navigation respawns. A shutdown
            // in progress never fires it (the child is exiting
            // on purpose, and its silence is expected).
            _ = watchdog_tick.tick(), if timeout.is_some() => {
                if let Some(limit) = timeout
                    && !shutting_down
                    && renderer.is_some()
                    && last_progress.elapsed() > limit
                {
                    eprintln!(
                        "[pluto] renderer watchdog: no heartbeat or progress for {}s — killing",
                        limit.as_secs()
                    );
                    report_renderer_crash(
                        tab_id,
                        &mut output,
                        &mut renderer,
                        &format!(
                            "renderer unresponsive (watchdog: no heartbeat or progress for {}s)",
                            limit.as_secs()
                        ),
                        shutting_down,
                    )
                    .await;
                }
            }
        }
    }
}

/// Report a renderer death to the shell and drop the dead handle
/// (the bridge stays alive; the next navigation respawns). A
/// shutdown-orderly death reports nothing. Dropping the handle
/// SIGKILLs + reaps a still-alive child, so no zombie leaks.
async fn report_renderer_crash(
    tab_id: u64,
    output: &mut mpsc::Sender<crate::EngineMessage>,
    renderer: &mut Option<crate::renderer_process::RendererProcess>,
    reason: &str,
    shutting_down: bool,
) {
    if !shutting_down {
        let _ = output
            .send(crate::EngineMessage::RendererEvent(
                tab_id,
                RendererToBrowser::RendererCrashed {
                    reason: reason.to_string(),
                },
            ))
            .await;
    }
    renderer.take();
}

/// A job for the layout-actor thread, which owns the `!Send`
/// [`LayoutTree`] and the current [`Document`] on its thread for the
/// tab's lifetime. Every job carries a oneshot for its `Send` answer;
/// a dropped reply (actor gone) surfaces as a worker crash, never a
/// hang — the worker always awaits with the reply channel, and the
/// actor exits when the job channel closes (worker end / `Stop`).
/// A job for the layout-actor thread, which owns the `!Send`
/// [`LayoutTree`](pluto_layout::LayoutTree) and the current [`Document`] on its thread for the
/// tab's lifetime. Every job carries a reply channel for its `Send`
/// answer; a dropped reply (actor gone) surfaces as a worker crash, never a
/// hang — the worker always awaits with the reply channel, and the
/// actor exits when the job channel closes (worker end / `Stop`).
///
/// A collected display list plus the resources it references.
type CollectedDisplayList = (Arc<DisplayList>, Vec<(ResourceId, Resource)>);
/// A collected display list for a viewport scroll, plus whether the
/// scroll re-collect changed anything.
type ScrolledDisplayList = (Arc<DisplayList>, bool, Vec<(ResourceId, Resource)>);

/// A drag selection's resolved boundaries: `(text node, UTF-16
/// offset)` per end, in point order — `None` when either end
/// resolves to no boundary (Record 109 resume).
type SelectionBoundaries = Option<((NodeId, u32), (NodeId, u32))>;

/// Wave 2b adds the geometry jobs (`Geometry` / `FlushGeometry`):
/// the JS host's forced synchronous layout flush (the only
/// sanctioned synchronous cross-thread call in the design) and the
/// click hit-test (`HitTest`). They reply over `std` channels /
/// oneshots the tab thread blocks on, because the tab thread is a
/// plain OS thread, not an async task.
/// `Mp4Video` carries the demuxer, track index, and decoder, so it is
/// inherently far larger than the other variants; boxing it would churn
/// every construction and match site for no behavior gain.
#[allow(clippy::large_enum_variant)]
pub enum LayoutJob {
    /// (Re-)lay out at `viewport` with `state`, re-applying the
    /// retained `offsets` after the rebuild — but build NO display
    /// list yet (Stage 8 Rec 8/10: the ResizeObserver and
    /// IntersectionObserver steps run after layout and before the
    /// list is built; see [`layout_and_submit`]). `document: Some` replaces the
    /// actor's document (a new navigation / error page / a
    /// JS-mutated document); `None` re-lays out the retained one
    /// (a resize).
    LayoutTree {
        document: Box<Option<Document>>,
        viewport: (f32, f32),
        /// The page-zoom factor (record 141, M10 Rec 7): the
        /// `viewport` above is the CSS viewport (physical /
        /// zoom), and a fresh build records this factor on the
        /// tree so the display list scales into device px. A
        /// change from the retained tree's zoom forces a full
        /// rebuild, like a theme change.
        zoom: f32,
        state: ElementState,
        offsets: HashMap<NodeId, (f32, f32)>,
        /// Try the Stage 8 Rec 6 incremental path on the actor's
        /// retained tree (the incoming document is a snapshot of
        /// the same live `Dom` — a dirty tick or a resize — so its
        /// node ids match the retained tree). False for a fresh
        /// navigation / error page, whose ids belong to a new
        /// document: the actor must full-rebuild. A failed
        /// incremental attempt falls back to a full rebuild
        /// either way.
        ///
        /// The incremental path takes an image map only when one
        /// arrived since the last layout (Stage 12 Rec 5): the tab
        /// thread sends `images_dirty` with the fresh map, and the
        /// actor hands it to `relayout_incremental`, which treats
        /// the changed `<img>` nodes as damage. Without the flag
        /// the retained map is current. `images` is used on the
        /// full-rebuild path always.
        incremental: bool,
        /// Whether `images` is fresh (an image arrived since the
        /// last layout). The actor passes the map to the
        /// incremental path only when this is set.
        images_dirty: bool,
        /// The decoded-image map for this layout pass (Stage 11
        /// Rec 1/2): per-`<img>` intrinsic sizes + background
        /// images, built by the tab thread from its `ImageStore`.
        /// Passed to the incremental path only when `images_dirty`
        /// is set (see above); used on the full-rebuild path always.
        images: ImageMap,
        /// The shell's theme (M6 Phase 3, Rec 12): a change
        /// forces a full rebuild (restyle, never a refetch).
        theme: Theme,
        /// The viewport (page) scroll the tree mirrors (M6 Phase
        /// 3, Rec 1/3): sticky offsets are scroll-derived, so the
        /// tree re-collects when it changes.
        viewport_scroll: (f32, f32),
        /// In-flight sampled animation values (M6 Phase 3, Rec
        /// 11): the actor applies them over the resolved styles
        /// before classification, so an animated transform routes
        /// through the CompositingOnly path.
        animation_overrides: Vec<(NodeId, Vec<(String, AnimatedValue)>)>,
        /// Downloaded `@font-face` faces waiting to be loaded
        /// (M6 Phase 3, Rec 12; Stage 3 descriptors included):
        /// the actor registers them in the shared webfont
        /// registry; a new face forces a full rebuild.
        fonts: Vec<WebFontFaceInput>,
        /// Which path the layout took (Stage 12 Rec 3): the actor
        /// reports the [`RelayoutOutcome`] — `ColdBuild` for a fresh
        /// tree, the incremental outcome, or `FullLayout` when the
        /// incremental attempt failed or was not attempted against
        /// a retained tree — so the tab thread can record it in the
        /// frame-time histogram and the fallback rate is measured,
        /// not guessed. For a `CompositingOnly` outcome the
        /// `composited` ids name the dirty elements, so the tab
        /// thread can ask for their new compositing state (see
        /// [`LayoutJob::CompositedState`]) instead of rebuilding
        /// the list.
        reply: oneshot::Sender<RelayoutOutcome>,
    },
    /// The compositing state (page transform + opacity) of `ids`
    /// and their descendants, from the actor's retained tree (M6
    /// Phase 2, Rec 9): the tab thread asks for it after a
    /// `CompositingOnly` layout, so it can send a
    /// `CompositingUpdate` with just the changed elements instead
    /// of rebuilding the display list. Empty when the actor has
    /// no tree.
    CompositedState {
        ids: Vec<NodeId>,
        reply: oneshot::Sender<Vec<CompositedUpdate>>,
    },
    /// Build the display list from the actor's retained tree
    /// (after the ResizeObserver step has run). The reply also
    /// carries the fresh raster Blobs (`build_with_svg_and_canvas`,
    /// Stage 15 Rec 5/8): `(ResourceId, Resource)` pairs the tab
    /// thread inserts into its image cache and announces with
    /// `ResourceReady` before submitting the list. Empty when
    /// the list has no new raster content (a scroll re-collect
    /// names the cached ids again, so nothing is returned twice).
    /// `canvas_live` names every live canvas element (its Blob
    /// item is emitted whenever it is live); `canvas_new` carries
    /// the bitmaps that changed since the last announcement;
    /// `svg_images` maps `<svg><image>` nodes to their decoded
    /// resource ids (from the last image map).
    CollectDisplayList {
        canvas_live: Vec<NodeId>,
        canvas_new: Vec<(NodeId, Resource)>,
        svg_images: HashMap<NodeId, ResourceId>,
        reply: oneshot::Sender<CollectedDisplayList>,
    },
    /// Sizes + DOM depths for observed targets, from the retained
    /// tree + document (Stage 8 Rec 8). `None` size = unrendered.
    ResizeSizes {
        ids: Vec<NodeId>,
        reply: oneshot::Sender<Vec<(NodeId, Option<pluto_js::ObservedSizes>, usize)>>,
    },
    /// `ResizeSizes` for a blocking caller (observer record):
    /// the DOM host gathers `ResizeObserver` sizes synchronously
    /// on the tok-js path, so its reply rides a std channel like
    /// the geometry jobs, not a oneshot it would have to block on
    /// inside the async worker.
    ResizeSizesSync {
        ids: Vec<NodeId>,
        reply: std::sync::mpsc::Sender<Vec<(NodeId, Option<pluto_js::ObservedSizes>, usize)>>,
    },
    /// Intersection geometry for observed targets, from the retained
    /// tree + document (Stage 8 Rec 10). `None` = the target (or an
    /// element root) has no box — unrendered, so no entry fires.
    /// `viewport_scroll` is the worker's mirrored viewport scroll
    /// (see `TabState::viewport_scroll`).
    IntersectionGeometry {
        queries: Vec<observers::IntersectionQuery>,
        viewport_scroll: (f32, f32),
        reply: oneshot::Sender<Vec<Option<pluto_js::ComputedIntersection>>>,
    },
    /// The innermost-first chain of scroll containers containing
    /// the point (page coordinates), each with its
    /// `overscroll-behavior` per axis (Stage 8 Rec 9). The worker
    /// applies a wheel to the chain in order, chaining the leftover
    /// delta to the next container — and to the viewport when the
    /// chain is exhausted. Root/body are excluded (their overflow
    /// propagates to the viewport).
    ScrollChain {
        x: f32,
        y: f32,
        reply: oneshot::Sender<Vec<ScrollChainEntry>>,
    },
    /// Scroll several containers at once: apply all offsets, then
    /// re-collect ONE display list (Stage 8 Rec 9 — a wheel that
    /// crosses two containers in one gesture must not submit
    /// twice). `None` when the actor holds no tree. The `Some`
    /// payload also carries the fresh raster Blobs (see
    /// [`LayoutJob::CollectDisplayList`]) — empty on a pure
    /// scroll, since sizes never change and the raster cache hits.
    /// The canvas / svg-image payload is the same as
    /// `CollectDisplayList`'s: a scroll re-collect must still
    /// name live canvases, or they would vanish on scroll.
    ScrollMany {
        scrolls: Vec<(NodeId, f32, f32)>,
        canvas_live: Vec<NodeId>,
        canvas_new: Vec<(NodeId, Resource)>,
        svg_images: HashMap<NodeId, ResourceId>,
        reply: oneshot::Sender<Option<CollectedDisplayList>>,
    },
    /// Hit-test a click (page coordinates) and resolve the nearest
    /// enclosing `<a href>` against the document base URL. `None`
    /// means nothing navigable was hit.
    HitLink {
        x: f32,
        y: f32,
        reply: oneshot::Sender<Option<String>>,
    },
    /// Whether a point falls on a text glyph (Stage 25): the
    /// cursor-shape query — `true` when the winning hit-test
    /// candidate is a glyph. `false` when the point hits a box
    /// with no glyph under it, or nothing at all.
    HitGlyph {
        x: f32,
        y: f32,
        reply: oneshot::Sender<bool>,
    },
    /// The page-x of the caret after `chars` characters of a
    /// text control's value (Stage 25 caret round — see
    /// [`LayoutTree::caret_x`]): `None` when the control has no
    /// box / no glyphs / multi-line text, and the caller falls
    /// back to the left-edge + 7px-per-char guess.
    CaretX {
        id: NodeId,
        chars: usize,
        reply: oneshot::Sender<Option<f32>>,
    },
    /// The tree's scroll containers, excluding root/body (whose
    /// overflow propagates to the viewport instead).
    ScrollContainers { reply: oneshot::Sender<Vec<NodeId>> },
    /// Maximum scroll offset of one scroll container (Stage 10 Rec
    /// 2 — see [`LayoutTree::scrollable_size`]); `None` when the
    /// actor holds no tree / the node has no box.
    ScrollMax {
        id: NodeId,
        reply: oneshot::Sender<Option<(f32, f32)>>,
    },
    /// Maximum viewport (page) scroll offset, per axis: the tree's
    /// `content - viewport`, clamped at zero (Stage 10 Rec 2).
    /// `(0, 0)` when the actor holds no tree.
    PageMaxScroll { reply: oneshot::Sender<(f32, f32)> },
    /// Geometry of one node from the actor's retained tree, with NO
    /// flush (the caller already knows the layout is clean).
    /// `None` when the actor holds no tree / node.
    Geometry {
        id: NodeId,
        reply: std::sync::mpsc::Sender<Option<pluto_js::Geometry>>,
    },
    /// The visible portion of one node's box (Record 119): the
    /// `Geometry` answer clipped to every scroll-container
    /// ancestor ([`LayoutTree::visible_rect`]) — what the lazy
    /// sweep asks for, so an image scrolled out of its container
    /// does not fetch just because the container sits inside the
    /// viewport. `None` when the actor holds no tree / node, or
    /// the node is fully clipped out.
    LazyGeometry {
        id: NodeId,
        reply: std::sync::mpsc::Sender<Option<pluto_js::Geometry>>,
    },
    /// A drag selection's anchor/focus page points resolved to DOM
    /// boundaries (Record 109 resume): `(text node, UTF-16
    /// offset)` per end, in point order, from the actor's retained
    /// tree (`LayoutTree::selection_boundaries`). `None` when the
    /// actor holds no tree, or either end resolves to no boundary.
    /// The caller flushes first when the DOM is dirty (a
    /// `FlushGeometry` on the document node), like `geometry`.
    SelectionBoundaries {
        anchor: (f32, f32),
        focus: (f32, f32),
        reply: std::sync::mpsc::Sender<SelectionBoundaries>,
    },
    /// Geometry of one node from the actor's retained tree, with NO
    /// flush — same answer as `Geometry`, but a oneshot reply so
    /// the async tab thread can await it directly (scroll-to-anchor,
    /// Stage 16 Phase 3 Rec 9). `None` when the actor holds no tree
    /// / node.
    NodeRect {
        id: NodeId,
        reply: oneshot::Sender<Option<pluto_js::Geometry>>,
    },
    /// Forced synchronous layout flush: replace the actor's
    /// document with the live (JS-mutated) one, rebuild the tree
    /// (full re-layout in M4 — dirty-subtree layout is Stage 8),
    /// and return the node's geometry from the fresh tree. The
    /// caller does NOT clear the DOM dirty bits here — the tab
    /// thread's frame tick still re-lays out and submits a fresh
    /// display list, and clears the bits then.
    FlushGeometry {
        // Boxed: a `Document` is far larger than the other
        // variants' payloads (clippy `large_enum_variant`).
        document: Box<Document>,
        viewport: (f32, f32),
        state: ElementState,
        id: NodeId,
        reply: std::sync::mpsc::Sender<Option<pluto_js::Geometry>>,
    },
    /// Full CSSOM layout metrics of one node from the actor's
    /// retained tree (record 102), with NO flush — the caller
    /// already knows the layout is clean. `None` when the actor
    /// holds no tree / node, or the node has no box.
    BoxMetrics {
        id: NodeId,
        reply: std::sync::mpsc::Sender<Option<pluto_js::BoxMetrics>>,
    },
    /// Forced synchronous layout flush for metrics (record 102):
    /// same rebuild as `FlushGeometry`, returning the node's
    /// [`pluto_layout::LayoutMetrics`] from the fresh tree.
    FlushBoxMetrics {
        document: Box<Document>,
        viewport: (f32, f32),
        state: ElementState,
        id: NodeId,
        reply: std::sync::mpsc::Sender<Option<pluto_js::BoxMetrics>>,
    },
    /// Forced synchronous style flush (record 175): replace
    /// the actor's document with the live (JS-mutated) one and
    /// re-lay out incrementally on the retained tree, answering
    /// the [`RelayoutOutcome`] — the host starts the pending
    /// transitions/animations and merges `changed_styles` so a
    /// same-task `getComputedStyle` reads animated values.
    /// Unlike `FlushGeometry` this keeps the retained tree (an
    /// incremental pass needs its old styles to diff against);
    /// with no retained tree it builds fresh and answers an
    /// empty outcome. The dirty bits stay set on the live
    /// `Dom` — the frame tick still submits a display list.
    FlushStyles {
        /// The live `Dom` (record 175: locked by the actor for
        /// the resolve — the requesting JS thread is blocked
        /// on the reply, so no snapshot clone per read).
        dom: std::sync::Arc<std::sync::Mutex<pluto_html::Dom>>,
        sheet: Option<Box<pluto_css::Stylesheet>>,
        viewport: (f32, f32),
        state: ElementState,
        animation_overrides: Vec<(NodeId, Vec<(String, AnimatedValue)>)>,
        /// The element being read (record 176): its computed
        /// pairs ride back even when nothing restyled, so a
        /// `display:none` element's `getComputedStyle` is not
        /// empty.
        target: Option<NodeId>,
        reply: std::sync::mpsc::Sender<RelayoutOutcome>,
    },
    /// Hit-test a click (page coordinates) and return the node hit,
    /// if any (the tab thread resolves links / dispatches the click
    /// event itself).
    HitTest {
        x: f32,
        y: f32,
        reply: oneshot::Sender<Option<NodeId>>,
    },
    /// Synchronous hit-test for the JS host's `elementFromPoint`
    /// (record 129): same answer as `HitTest`, but the reply rides
    /// a `std` channel, like `Geometry`/`FlushGeometry`. The tab
    /// thread calls this synchronously from JS, and it runs inside
    /// a tokio runtime on the headless path — `oneshot::blocking_recv`
    /// panics there ("cannot block the current thread from within
    /// a runtime"), while a `std` `recv_timeout` just parks the
    /// thread. The async click path keeps the oneshot `HitTest`.
    HitTestSync {
        x: f32,
        y: f32,
        reply: std::sync::mpsc::Sender<Option<NodeId>>,
    },
    /// Synchronous `elementsFromPoint` (record 129): every node
    /// at the point, topmost-first (same walk as `HitTest`, minus
    /// the winner rule), over a `std` channel, for the same reason
    /// as `HitTestSync`.
    HitTestAllSync {
        x: f32,
        y: f32,
        reply: std::sync::mpsc::Sender<Vec<NodeId>>,
    },
    /// Set the viewport (page) scroll offset on the actor's
    /// retained tree (M6 Phase 3, Rec 1/3): sticky offsets are
    /// scroll-derived and fixed boxes hit-test in viewport
    /// coordinates, so the tree must know the scroll — and the
    /// re-collected display list is the reply, so the tab thread
    /// submits it in the same frame when it changed. The reply
    /// also carries whether a sticky box moved: a pure viewport
    /// scroll with no sticky content leaves the list identical,
    /// so the worker skips the submit (the shell scrolls its
    /// cached list) and the event stream stays clean — a spurious
    /// submit here used to poison the wheel/resize tests' event
    /// order. `None` when the actor holds no tree. The third
    /// payload element is the fresh raster Blobs (see
    /// [`LayoutJob::CollectDisplayList`]). The canvas / svg-image
    /// payload is the same as `CollectDisplayList`'s (a viewport
    /// scroll that moves a sticky box submits the re-collected
    /// list, which must still name live canvases).
    SetViewportScroll {
        x: f32,
        y: f32,
        canvas_live: Vec<NodeId>,
        canvas_new: Vec<(NodeId, Resource)>,
        svg_images: HashMap<NodeId, ResourceId>,
        reply: oneshot::Sender<Option<ScrolledDisplayList>>,
    },
    /// Computed style + box of one node (Stage 18, M9 stage 3 —
    /// the inspector): the actor reads its retained tree's
    /// `node_styles` and `boxes_for_dom`. `None` when the actor
    /// holds no tree, or the node has neither a retained style
    /// nor a box (a text node has neither — the tab thread
    /// still answers with the DOM's tag + attributes).
    InspectNode {
        id: NodeId,
        reply: oneshot::Sender<Option<InspectNodeData>>,
    },
    /// Set or clear the DevTools highlight (Stage 18, M9 stage
    /// 3): stored on the retained tree's `highlight` field, so
    /// the next display-list build outlines that node's border
    /// box(es). Fire-and-forget — no reply: the tab thread
    /// re-collects + submits after sending this (see
    /// [`recollect_and_submit`]), and the job channel orders
    /// the collect after the set. A full rebuild carries the
    /// highlight over from the old tree; a navigation clears
    /// it (`start_navigation_with_body` sends `None`).
    SetHighlight { id: Option<NodeId> },
    /// Set or clear the document text selection (highlight
    /// round): stored on the retained tree's `text_selection`
    /// field, so the next display-list build paints the
    /// selected runs purple. Same fire-and-forget contract as
    /// `SetHighlight` above — the tab thread re-collects +
    /// submits after sending this, a full rebuild carries it
    /// over, and a navigation clears it.
    SetTextSelection {
        selection: Option<pluto_layout::TextSelection>,
    },
    /// Search the laid-out text (M10 Rec 6): the actor runs
    /// [`pluto_layout::LayoutTree::find_text`] on its retained
    /// tree — storing the matches, the current match (first),
    /// and the query — and replies with the total, the current
    /// index, and the current match's rects, so the tab thread
    /// can scroll it into view. No tree (or an empty query)
    /// answers zero matches. Appended at the end so existing
    /// variants keep their discriminants.
    FindText {
        query: String,
        case_sensitive: bool,
        whole_word: bool,
        reply: oneshot::Sender<FindOutcome>,
    },
    /// Step the current find match (M10 Rec 6): wraps at the
    /// ends, replies with the new current index, the total,
    /// and the new current match's rects. No matches answers
    /// `current: None`. Appended at the end so existing
    /// variants keep their discriminants.
    FindNavigate {
        forward: bool,
        reply: oneshot::Sender<FindOutcome>,
    },
    /// Clear the find-in-page search (M10 Rec 6): drops the
    /// matches, the current match, and the stored query from
    /// the retained tree. Fire-and-forget, like `SetHighlight`
    /// — the tab thread re-collects + submits after sending
    /// this. Appended at the end so existing variants keep
    /// their discriminants.
    FindClear,
}

/// One node's computed style + box, as the layout actor answers
/// it (Stage 18, M9 stage 3 — the inspector's `InspectNode`
/// job): the computed style already formatted as CSS name/value
/// strings (`ComputedStyle::to_pairs`), the border box in page
/// coordinates (`None` when the node has no box), and the
/// margin / padding as CSS strings in top/right/bottom/left
/// order — percentages kept as percentages, never resolved to
/// fake px.
pub struct InspectNodeData {
    pub computed: Vec<(String, String)>,
    pub geometry: Option<pluto_js::Geometry>,
    pub margin: [String; 4],
    pub padding: [String; 4],
    /// The rules that matched the node (Stage 19, M9 stage 4),
    /// retained by the style pass in cascade order — carried
    /// to the shell as `DevToolsMatchedRule`s.
    pub matched: Vec<pluto_layout::MatchedRule>,
}

/// The answer to a [`LayoutJob::FindText`] /
/// [`LayoutJob::FindNavigate`] (M10 Rec 6): the match count,
/// the current match's index (`None` when there are no
/// matches), and the current match's rects in page
/// coordinates — what the tab thread scrolls into view.
pub struct FindOutcome {
    pub total: usize,
    pub current: Option<usize>,
    pub current_rects: Vec<[f32; 4]>,
}

/// One entry of a wheel scroll chain (Stage 8 Rec 9): the scroll
/// container and its `overscroll-behavior` per axis — whether a
/// scroll reaching this container's limit chains onward or stops
/// here — plus the container's maximum scroll offset per axis
/// (Stage 10 Rec 2), so the wheel clamps at the container's end
/// instead of scrolling past it into blank space.
#[derive(Debug, Clone, Copy)]
pub struct ScrollChainEntry {
    pub id: NodeId,
    pub overscroll_x: OverscrollBehavior,
    pub overscroll_y: OverscrollBehavior,
    pub max_scroll: (f32, f32),
}

/// The innermost-first chain of scroll containers containing the
/// point (Stage 8 Rec 9): every scroll container whose rect
/// contains the point, deepest first, ties broken by rect area
/// (the smaller, more nested container wins). Root/body are
/// excluded — their overflow propagates to the viewport, which the
/// worker scrolls with a `ScrollViewport` message instead. Each
/// entry carries the container's `overscroll-behavior` per axis,
/// read from the retained tree's computed styles.
fn scroll_chain_for(tree: &LayoutTree, doc: &Document, x: f32, y: f32) -> Vec<ScrollChainEntry> {
    let dom = doc.dom();
    let mut chain: Vec<(usize, f32, ScrollChainEntry)> = tree
        .scroll_containers()
        .into_iter()
        .filter(|&(id, rect)| {
            // Rect contains the point, and the container is not
            // root/body.
            x >= rect[0]
                && x < rect[0] + rect[2]
                && y >= rect[1]
                && y < rect[1] + rect[3]
                && !matches!(dom.tag(id), Some("html" | "body"))
        })
        .map(|(id, rect)| {
            // DOM depth: walk the parent chain. A detached node
            // (no depth) sorts shallowest.
            let mut depth = 0usize;
            let mut cur = dom.get(id).and_then(|n| n.parent);
            while let Some(parent) = cur {
                depth += 1;
                cur = dom.get(parent).and_then(|n| n.parent);
            }
            let (overscroll_x, overscroll_y) = tree
                .node_styles
                .get(id)
                .map(|s| {
                    (
                        s.computed.overscroll_behavior_x,
                        s.computed.overscroll_behavior_y,
                    )
                })
                .unwrap_or((OverscrollBehavior::Auto, OverscrollBehavior::Auto));
            (
                depth,
                rect[2] * rect[3],
                ScrollChainEntry {
                    id,
                    overscroll_x,
                    overscroll_y,
                    // A container the tree cannot measure (no box)
                    // scrolls nowhere: the whole delta chains on.
                    max_scroll: tree.scrollable_size(id).unwrap_or((0.0, 0.0)),
                },
            )
        })
        .collect();
    // Deepest first; a smaller rect wins a depth tie (the more
    // nested container is usually the smaller one).
    chain.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    chain.into_iter().map(|(_, _, entry)| entry).collect()
}

/// Geometry of one node from a laid-out tree, in page coordinates.
fn geometry_of(tree: &LayoutTree, id: NodeId) -> Option<pluto_js::Geometry> {
    tree.geometry_for_dom(id)
        .map(|(x, y, width, height)| pluto_js::Geometry {
            x: x as f64,
            y: y as f64,
            width: width as f64,
            height: height as f64,
        })
}

/// Full CSSOM layout metrics of one node from a laid-out tree
/// (record 102): [`LayoutTree::box_metrics`] mapped onto the
/// JS-visible [`pluto_js::BoxMetrics`]. `dom` is the actor's
/// retained document (needed for the offset-parent walk);
/// `None` when the tree or the document is absent, or the node
/// has no box.
fn metrics_of(
    tree: &LayoutTree,
    dom: Option<&pluto_html::Dom>,
    id: NodeId,
) -> Option<pluto_js::BoxMetrics> {
    let dom = dom?;
    let m = tree.box_metrics(id, dom)?;
    Some(pluto_js::BoxMetrics {
        x: m.x as f64,
        y: m.y as f64,
        width: m.width as f64,
        height: m.height as f64,
        border_top: m.border_top as f64,
        border_left: m.border_left as f64,
        border_right: m.border_right as f64,
        border_bottom: m.border_bottom as f64,
        client_width: m.client_width as f64,
        client_height: m.client_height as f64,
        scroll_width: m.scroll_width as f64,
        scroll_height: m.scroll_height as f64,
        scroll_top: m.scroll_top as f64,
        scroll_left: m.scroll_left as f64,
        offset_top: m.offset_top as f64,
        offset_left: m.offset_left as f64,
        offset_parent: m.offset_parent,
    })
}

/// The inspector's tag for one node (Stage 18, M9 stage 3): the
/// element name, or `#text` / `#comment` / `#document` /
/// `#doctype` for non-elements. An unknown id has no tag.
/// Convert layout retained matched rules into the IPC
/// shape (Stage 19, M9 stage 4): a plain field-by-field
/// copy — the layout types and the wire types are kept
/// separate so a style-pass change never silently re-shapes
/// the wire.
fn devtools_matched_to_ipc(
    rules: &[pluto_layout::MatchedRule],
) -> Vec<pluto_ipc::DevToolsMatchedRule> {
    rules
        .iter()
        .map(|r| pluto_ipc::DevToolsMatchedRule {
            selector: r.selector.clone(),
            origin: match r.origin {
                pluto_layout::MatchedOrigin::Ua => pluto_ipc::DevToolsRuleOrigin::Ua,
                pluto_layout::MatchedOrigin::User => pluto_ipc::DevToolsRuleOrigin::User,
                pluto_layout::MatchedOrigin::Author => pluto_ipc::DevToolsRuleOrigin::Author,
                pluto_layout::MatchedOrigin::Inline => pluto_ipc::DevToolsRuleOrigin::Inline,
                pluto_layout::MatchedOrigin::DevTools => pluto_ipc::DevToolsRuleOrigin::DevTools,
            },
            source_order: r.source_order,
            declarations: r
                .declarations
                .iter()
                .map(|d| pluto_ipc::DevToolsMatchedDecl {
                    property: d.property.clone(),
                    value: d.value.clone(),
                    important: d.important,
                    winning: d.winning,
                })
                .collect(),
        })
        .collect()
}

fn devtools_tag(dom: &pluto_html::Dom, id: NodeId) -> String {
    match dom.get(id).map(|n| &n.kind) {
        Some(pluto_html::NodeKind::Element { tag }) => tag.clone(),
        Some(pluto_html::NodeKind::Text(_)) => "#text".to_string(),
        Some(pluto_html::NodeKind::Comment(_)) => "#comment".to_string(),
        Some(pluto_html::NodeKind::Document) => "#document".to_string(),
        // WHATWG fix round 3: a template's `content` fragment.
        Some(pluto_html::NodeKind::DocumentFragment) => "#document-fragment".to_string(),
        Some(pluto_html::NodeKind::Doctype { .. }) => "#doctype".to_string(),
        Some(pluto_html::NodeKind::ProcessingInstruction { .. }) => {
            "#processing-instruction".to_string()
        }
        None => String::new(),
    }
}

/// One node's text as a short preview (Stage 18, M9 stage 3):
/// whitespace collapsed to single spaces, trimmed, capped at 40
/// chars — a long text node must not bloat the wire.
fn devtools_text_preview(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(40)
        .collect()
}

/// One row of the inspector's lazy tree (Stage 18, M9 stage 3):
/// the wire id (the slotmap key's ffi value — the shell only
/// echoes it back), the tag, a text preview for text / comment
/// nodes, and whether it has children to expand into.
fn devtools_summary(dom: &pluto_html::Dom, id: NodeId) -> pluto_ipc::DevToolsNodeSummary {
    let text = dom
        .get(id)
        .and_then(|n| n.text().or_else(|| n.comment()))
        .map(devtools_text_preview);
    pluto_ipc::DevToolsNodeSummary {
        id: id.data().as_ffi(),
        tag: devtools_tag(dom, id),
        text,
        has_children: !dom.children(id).is_empty(),
    }
}

/// Full rebuild of the layout tree for `doc`: the fallback for a
/// failed incremental attempt and the path for fresh navigations.
/// Builds the tree directly (not via `layout_document_with_state`,
/// which also builds a display list that would be thrown away here
/// — the list is built after the ResizeObserver step, by
/// `CollectDisplayList`). A layout failure renders the error page
/// through the same pipeline. `old_tree` is the retained tree
/// being replaced: its `FontSystem` is reused for the new build
/// (Stage 8 Rec 9) — a fresh `FontSystem` re-scans the system
/// fonts (~1.5 s), and a hover restyle that lands on the document
/// root would otherwise pay that per pointer event. `images` is
/// the decoded-image map for this pass (Stage 11 Rec 1/2).
fn build_full_tree(
    doc: &Document,
    viewport: (f32, f32),
    state: &ElementState,
    old_tree: Option<LayoutTree>,
    images: &ImageMap,
    theme: Theme,
    zoom: f32,
) -> LayoutTree {
    let old_fonts = old_tree.and_then(|t| t.font_system);
    let result = match old_fonts {
        Some(fonts) => LayoutTree::build_with_state_reusing_font_system_and_images(
            doc.dom(),
            doc.sheet(),
            viewport.0,
            viewport.1,
            state,
            fonts,
            images,
            theme,
            zoom,
        ),
        None => LayoutTree::build_with_state_and_images(
            doc.dom(),
            doc.sheet(),
            viewport.0,
            viewport.1,
            state,
            images,
            theme,
            zoom,
        ),
    };
    match result {
        Ok(tree) => tree,
        Err(e) => {
            let err_doc = page::parse_document(&page::error_document(
                "about:blank",
                &format!("layout failed: {e}"),
            ));
            LayoutTree::build_with_state_and_images(
                err_doc.dom(),
                err_doc.sheet(),
                viewport.0,
                viewport.1,
                state,
                images,
                theme,
                zoom,
            )
            .unwrap_or_default()
        }
    }
}

/// The layout actor: owns the tree + document, answers jobs until the
/// channel closes. Runs on its own OS thread (`pluto-layout`), so the
/// `!Send` tree never crosses an await or a thread boundary.
pub(crate) fn layout_thread(jobs: std::sync::mpsc::Receiver<LayoutJob>) {
    let mut tree: Option<LayoutTree> = None;
    let mut document: Option<Document> = None;
    // Record 175: the last sheet a style flush sent (flushes
    // send `None` while the sheet is unchanged).
    let mut flush_sheet: Option<pluto_css::Stylesheet> = None;
    // Stage 15 Rec 5: the worker-side raster cache for inline
    // SVGs and radial CSS gradient backgrounds (`build_with_svg`).
    // Keyed by element id + bitmap size + content fingerprint —
    // a new document means new node ids, so the cache clears
    // whenever a document is installed (slot ids can be reused
    // by a fresh `Dom`, and a stale bitmap would paint the wrong
    // svg).
    let mut svg_cache = SvgRasterCache::new();
    while let Ok(job) = jobs.recv() {
        match job {
            LayoutJob::LayoutTree {
                document: new_document,
                viewport,
                zoom,
                state,
                offsets,
                incremental,
                images,
                images_dirty,
                theme,
                viewport_scroll,
                animation_overrides,
                fonts,
                reply,
            } => {
                if let Some(doc) = *new_document {
                    document = Some(doc);
                    svg_cache.clear();
                }
                let Some(doc) = document.as_ref() else {
                    let _ = reply.send(RelayoutOutcome {
                        kind: RelayoutKind::NothingToDo,
                        reason: "no document",
                        composited: Vec::new(),
                        pending_transitions: Vec::new(),
                        pending_animations: Vec::new(),
                        changed_styles: Vec::new(),
                    });
                    continue;
                };
                // M6 Phase 3 (Rec 3): the retained tree mirrors
                // the viewport scroll (sticky offsets are
                // scroll-derived). Applied before the incremental
                // attempt so the pass sees current offsets.
                if let Some(retained) = tree.as_mut()
                    && retained.viewport_scroll != viewport_scroll
                {
                    retained.set_viewport_scroll(viewport_scroll.0, viewport_scroll.1);
                }
                // M6 Phase 3 (Rec 12): a theme change forces a
                // full rebuild — restyle, never a refetch. The
                // retained tree records it; the fresh build below
                // (or the incremental path's `full_rebuild`) uses
                // it. `set_theme` only records — the rebuild is
                // what applies it.
                let mut theme_changed = false;
                if let Some(retained) = tree.as_mut()
                    && retained.theme != theme
                {
                    retained.set_theme(theme);
                    theme_changed = true;
                }
                // M6 Phase 3 (Rec 12): newly downloaded
                // `@font-face` bytes land in the retained
                // FontSystem; a new face forces a full rebuild
                // (like an image arrival — the fresh tree builds
                // with the new faces, falling back until they
                // arrive). On a fresh navigation there is no
                // retained tree yet — fonts arrive after the
                // commit, so the first layout never carries any.
                let mut fonts_landed = false;
                if !fonts.is_empty()
                    && let Some(retained) = tree.as_mut()
                {
                    let (changed, errors) = retained.load_web_fonts(&fonts);
                    for (i, e) in errors {
                        eprintln!(
                            "[pluto] @font-face {} not loaded: {e}",
                            fonts.get(i).map(|f| f.family.as_str()).unwrap_or("?")
                        );
                    }
                    fonts_landed = changed;
                }
                // Stage 8 Rec 6: a dirty tick / resize hands the
                // actor a snapshot of the same live Dom the
                // retained tree was built from, so re-lay out
                // incrementally on the retained tree — dirty
                // subtree only, full rebuild only when the root
                // is unsafe (the function decides, and reports
                // which path ran). The caller guarantees the
                // same-document contract: the tick path passes
                // `incremental` only once the current
                // navigation's document has committed (record
                // 128 — during a navigation the host's live Dom
                // is the new document while the retained tree is
                // still the previous page's, and DomIds collide
                // across documents, so an incremental pass there
                // rebuilt a Frankenstein tree and tripped the
                // incremental==cold assertion). A fresh
                // navigation install passes `incremental` false.
                // A failed incremental attempt discards the
                // retained tree and rebuilds from scratch —
                // never a stale or half-updated tree.
                //
                // Stage 12 Rec 3: the kind is reported back so the
                // tab thread can record it. `ColdBuild` is the
                // default (a fresh tree with no retained tree to
                // be incremental against); a retained tree that
                // was rebuilt without attempting the incremental
                // path (resize / flush) is a `FullLayout` fallback,
                // and a failed incremental attempt is one too —
                // the fallback rate counts exactly the layouts
                // that could have been incremental but were not.
                let mut built_fresh = true;
                let mut kind = RelayoutKind::ColdBuild;
                // The incremental outcome rides back to the tab
                // thread whole (M6 Phase 2, Rec 9): a
                // `CompositingOnly` outcome names its dirty
                // elements in `composited`, so the tab thread can
                // ask for their new state instead of rebuilding
                // the list. The fallback paths have no dirty
                // elements, so they report a bare outcome.
                let mut outcome: Option<RelayoutOutcome> = None;
                // A theme change or a newly landed web font is a
                // full rebuild, not an incremental pass (the whole
                // cascade re-evaluates under the new theme / faces).
                // Record 141 (M10 Rec 7): a zoom change is the
                // same — the CSS viewport moved, so the retained
                // tree's boxes are all stale.
                let zoom_changed = tree.as_ref().is_some_and(|t| t.zoom != zoom);
                let force_full = theme_changed || fonts_landed || zoom_changed;
                if incremental
                    && !force_full
                    && let Some(retained) = tree.as_mut()
                {
                    // M6 Phase 3 (Rec 11): the tab thread's
                    // in-flight sampled values ride over the
                    // resolved styles for this pass.
                    retained.animation_overrides = animation_overrides.clone();
                    match retained.relayout_incremental(
                        doc.dom(),
                        doc.sheet(),
                        viewport.0,
                        viewport.1,
                        &state,
                        // Stage 12 Rec 5: the fresh map rides the
                        // incremental path only when an image
                        // arrived; otherwise the retained map is
                        // current and `None` keeps it untouched.
                        if images_dirty { Some(&images) } else { None },
                    ) {
                        Ok(o) => {
                            eprintln!("[pluto] incremental layout: {:?} ({})", o.kind, o.reason);
                            kind = o.kind;
                            built_fresh = false;
                            outcome = Some(o);
                        }
                        Err(e) => {
                            eprintln!("[pluto] incremental layout failed ({e}), full rebuild");
                            kind = RelayoutKind::FullLayout;
                        }
                    }
                } else if tree.is_some() {
                    kind = RelayoutKind::FullLayout;
                }
                if built_fresh {
                    // Hand the retained tree's FontSystem to the
                    // rebuild (Stage 8 Rec 9): a fresh one would
                    // re-scan the system fonts per rebuild.
                    // Stage 18 (M9 stage 3): a fresh build also
                    // carries the DevTools highlight over — the
                    // node still exists in the new tree (same
                    // document), so the outline must survive a
                    // relayout; a dead id draws nothing anyway.
                    let old_highlight = tree.as_ref().and_then(|t| t.highlight);
                    let old_selection = tree.as_ref().and_then(|t| t.text_selection);
                    let old_find_query = tree.as_ref().and_then(|t| t.find_query.clone());
                    let old_tree = tree.take();
                    let mut new_tree =
                        build_full_tree(doc, viewport, &state, old_tree, &images, theme, zoom);
                    new_tree.highlight = old_highlight;
                    new_tree.text_selection = old_selection;
                    // M10 Rec 6: a rebuild of the same document
                    // re-runs the find query against the new
                    // layout, so the matches survive a relayout
                    // instead of vanishing on a DOM mutation. A
                    // navigation clears the query first (the tab
                    // thread sends `FindClear` at navigation
                    // start), so a new page never inherits the
                    // old page's search.
                    if let Some(q) = old_find_query {
                        new_tree.find_text(&q.query, q.case_sensitive, q.whole_word);
                    }
                    if !offsets.is_empty() {
                        for (&id, &(x, y)) in &offsets {
                            new_tree.set_scroll_offset(id, x, y);
                        }
                    }
                    // M6 Phase 3 (Rec 11): a fresh build resolves
                    // underlying styles only — re-apply the
                    // in-flight sampled values over its meta
                    // styles, like `full_rebuild` does.
                    new_tree.animation_overrides = animation_overrides;
                    if !new_tree.animation_overrides.is_empty() {
                        new_tree.apply_animation_overrides_to_meta();
                    }
                    // M6 Phase 3 (Rec 3): a fresh tree starts at
                    // scroll (0, 0) — mirror the job's viewport
                    // scroll so sticky is right on the first list.
                    if viewport_scroll != (0.0, 0.0) {
                        new_tree.set_viewport_scroll(viewport_scroll.0, viewport_scroll.1);
                    }
                    tree = Some(new_tree);
                } else if !offsets.is_empty() {
                    // Incremental success: the retained tree was
                    // updated in place; re-apply the scroll
                    // offsets the same way (they survive in the
                    // tree, but the job's map is authoritative).
                    if let Some(retained) = tree.as_mut() {
                        for (&id, &(x, y)) in &offsets {
                            retained.set_scroll_offset(id, x, y);
                        }
                    }
                }
                let outcome = outcome.unwrap_or(RelayoutOutcome {
                    kind,
                    reason: match kind {
                        RelayoutKind::ColdBuild => "fresh tree",
                        _ => "incremental layout failed or not attempted, full rebuild",
                    },
                    composited: Vec::new(),
                    pending_transitions: Vec::new(),
                    pending_animations: Vec::new(),
                    changed_styles: Vec::new(),
                });
                let _ = reply.send(outcome);
            }
            LayoutJob::CompositedState { ids, reply } => {
                // M6 Phase 2 (Rec 9): the compositing state of
                // the dirty elements AND their descendants — a
                // transform change moves the whole subtree, so
                // every descendant box's page transform changes
                // with it. Empty when the actor has no tree yet.
                let updates = tree
                    .as_ref()
                    .map(|tree| {
                        tree.composited_subtree_state(&ids)
                            .into_iter()
                            .map(|(id, matrix, opacity)| CompositedUpdate {
                                id,
                                matrix,
                                opacity,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let _ = reply.send(updates);
            }
            LayoutJob::CollectDisplayList {
                canvas_live,
                canvas_new,
                svg_images,
                reply,
            } => {
                let (display, blobs) = match tree.as_ref() {
                    Some(tree) => match document.as_ref() {
                        Some(doc) => {
                            let (list, blobs) = DisplayList::build_with_svg_and_canvas(
                                tree,
                                doc.dom(),
                                &mut svg_cache,
                                &svg_images,
                                &canvas_live,
                                &canvas_new,
                            );
                            (Arc::new(list), blobs)
                        }
                        None => (Arc::new(DisplayList::build(tree)), Vec::new()),
                    },
                    None => (Arc::new(DisplayList::new()), Vec::new()),
                };
                let (items, glyphs) = display_list_counts(&display);
                eprintln!(
                    "[pluto-worker] actor display list built items={items} glyphs={glyphs} blobs={}",
                    blobs.len()
                );
                let _ = reply.send((display, blobs));
            }
            LayoutJob::ResizeSizes { ids, reply } => {
                let rows = match (tree.as_ref(), document.as_ref()) {
                    (Some(tree), Some(doc)) => observers::resize_sizes_for(tree, doc.dom(), &ids),
                    _ => ids.iter().map(|&id| (id, None, 0)).collect(),
                };
                let _ = reply.send(rows);
            }
            LayoutJob::ResizeSizesSync { ids, reply } => {
                let rows = match (tree.as_ref(), document.as_ref()) {
                    (Some(tree), Some(doc)) => observers::resize_sizes_for(tree, doc.dom(), &ids),
                    _ => ids.iter().map(|&id| (id, None, 0)).collect(),
                };
                let _ = reply.send(rows);
            }
            LayoutJob::IntersectionGeometry {
                queries,
                viewport_scroll,
                reply,
            } => {
                let rows = match (tree.as_ref(), document.as_ref()) {
                    (Some(tree), Some(doc)) => observers::intersection_geometry_for(
                        tree,
                        doc.dom(),
                        &queries,
                        viewport_scroll,
                    ),
                    _ => queries.iter().map(|_| None).collect(),
                };
                let _ = reply.send(rows);
            }
            LayoutJob::ScrollChain { x, y, reply } => {
                let chain = match (tree.as_ref(), document.as_ref()) {
                    (Some(tree), Some(doc)) => scroll_chain_for(tree, doc, x, y),
                    _ => Vec::new(),
                };
                let _ = reply.send(chain);
            }
            LayoutJob::ScrollMany {
                scrolls,
                canvas_live,
                canvas_new,
                svg_images,
                reply,
            } => {
                let display = tree.as_mut().map(|tree| {
                    for (id, x, y) in scrolls {
                        tree.set_scroll_offset(id, x, y);
                    }
                    let (list, blobs) = match document.as_ref() {
                        Some(doc) => DisplayList::build_with_svg_and_canvas(
                            tree,
                            doc.dom(),
                            &mut svg_cache,
                            &svg_images,
                            &canvas_live,
                            &canvas_new,
                        ),
                        None => (DisplayList::build(tree), Vec::new()),
                    };
                    (Arc::new(list), blobs)
                });
                let _ = reply.send(display);
            }
            LayoutJob::HitLink { x, y, reply } => {
                let target = tree
                    .as_ref()
                    .and_then(|tree| tree.hit_test(x, y))
                    .and_then(|id| {
                        document
                            .as_ref()
                            .and_then(|doc| page::find_link_href(doc, id))
                    });
                let _ = reply.send(target);
            }
            LayoutJob::HitGlyph { x, y, reply } => {
                let on_glyph = tree.as_ref().is_some_and(|tree| tree.glyph_at(x, y));
                let _ = reply.send(on_glyph);
            }
            LayoutJob::CaretX { id, chars, reply } => {
                let x = tree.as_ref().and_then(|tree| tree.caret_x(id, chars));
                let _ = reply.send(x);
            }
            LayoutJob::ScrollContainers { reply } => {
                let containers = tree
                    .as_ref()
                    .map(|tree| tree.scroll_containers())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(id, _)| id)
                    // Root/body overflow belongs to the viewport, not
                    // to a container scroll.
                    .filter(|&id| {
                        !matches!(
                            document.as_ref().and_then(|doc| doc.dom().tag(id)),
                            Some("html" | "body")
                        )
                    })
                    .collect();
                let _ = reply.send(containers);
            }
            LayoutJob::ScrollMax { id, reply } => {
                let max = tree.as_ref().and_then(|tree| tree.scrollable_size(id));
                let _ = reply.send(max);
            }
            LayoutJob::PageMaxScroll { reply } => {
                let max = tree
                    .as_ref()
                    .map(|tree| {
                        (
                            (tree.content_width() - tree.viewport.0).max(0.0),
                            (tree.content_height() - tree.viewport.1).max(0.0),
                        )
                    })
                    .unwrap_or((0.0, 0.0));
                let _ = reply.send(max);
            }
            LayoutJob::Geometry { id, reply } => {
                let geometry = tree.as_ref().and_then(|tree| geometry_of(tree, id));
                let _ = reply.send(geometry);
            }
            LayoutJob::LazyGeometry { id, reply } => {
                // Record 119: the lazy sweep's rect — the node's
                // box clipped to its scroll-container ancestors,
                // so an image hidden inside a scrolled container
                // reads as nowhere near the viewport.
                let geometry = tree.as_ref().and_then(|tree| {
                    document
                        .as_ref()
                        .and_then(|doc| tree.visible_rect(id, doc.dom()))
                        .map(|r| pluto_js::Geometry {
                            x: r[0] as f64,
                            y: r[1] as f64,
                            width: r[2] as f64,
                            height: r[3] as f64,
                        })
                });
                let _ = reply.send(geometry);
            }
            LayoutJob::SelectionBoundaries {
                anchor,
                focus,
                reply,
            } => {
                let boundaries = tree
                    .as_ref()
                    .and_then(|tree| tree.selection_boundaries(anchor, focus));
                let _ = reply.send(boundaries);
            }
            LayoutJob::BoxMetrics { id, reply } => {
                let metrics = tree
                    .as_ref()
                    .and_then(|tree| metrics_of(tree, document.as_ref().map(|d| d.dom()), id));
                let _ = reply.send(metrics);
            }
            LayoutJob::NodeRect { id, reply } => {
                let geometry = tree.as_ref().and_then(|tree| geometry_of(tree, id));
                let _ = reply.send(geometry);
            }
            LayoutJob::FlushGeometry {
                document: new_document,
                viewport,
                state,
                id,
                reply,
            } => {
                document = Some(*new_document);
                svg_cache.clear();
                let doc = document.as_ref().unwrap();
                // A forced flush rebuilds the tree: keep the
                // retained tree's images (Stage 11 Rec 1) — a
                // flush that dropped them would un-render every
                // image until the next tick's rebuild.
                let old_tree = tree.take();
                let images = old_tree
                    .as_ref()
                    .map(|t| t.images.clone())
                    .unwrap_or_default();
                // A flush keeps the retained tree's theme (a
                // theme change arrives through the layout job,
                // not through a flush).
                let theme = old_tree.as_ref().map(|t| t.theme).unwrap_or(Theme::Light);
                // Record 141 (M10 Rec 7): and its zoom factor,
                // for the same reason — the flush rebuilds at
                // the same CSS viewport.
                let zoom = old_tree.as_ref().map(|t| t.zoom).unwrap_or(1.0);
                // Stage 18 (M9 stage 3): and its DevTools
                // highlight, like the `LayoutTree` job does.
                let old_highlight = old_tree.as_ref().and_then(|t| t.highlight);
                let old_selection = old_tree.as_ref().and_then(|t| t.text_selection);
                let old_find_query = old_tree.as_ref().and_then(|t| t.find_query.clone());
                let mut new_tree =
                    build_full_tree(doc, viewport, &state, old_tree, &images, theme, zoom);
                new_tree.highlight = old_highlight;
                new_tree.text_selection = old_selection;
                // M10 Rec 6: same-document flush re-runs the
                // find query against the new layout (see the
                // `LayoutTree` job handler above).
                if let Some(q) = old_find_query {
                    new_tree.find_text(&q.query, q.case_sensitive, q.whole_word);
                }
                let geometry = geometry_of(&new_tree, id);
                tree = Some(new_tree);
                let _ = reply.send(geometry);
            }
            LayoutJob::FlushBoxMetrics {
                document: new_document,
                viewport,
                state,
                id,
                reply,
            } => {
                // Same rebuild as `FlushGeometry`, answering
                // metrics instead of the bare rect (record 102).
                document = Some(*new_document);
                svg_cache.clear();
                let doc = document.as_ref().unwrap();
                let old_tree = tree.take();
                let images = old_tree
                    .as_ref()
                    .map(|t| t.images.clone())
                    .unwrap_or_default();
                let theme = old_tree.as_ref().map(|t| t.theme).unwrap_or(Theme::Light);
                // Record 141 (M10 Rec 7): and its zoom factor,
                // like `FlushGeometry` above.
                let zoom = old_tree.as_ref().map(|t| t.zoom).unwrap_or(1.0);
                let old_highlight = old_tree.as_ref().and_then(|t| t.highlight);
                let old_selection = old_tree.as_ref().and_then(|t| t.text_selection);
                let old_find_query = old_tree.as_ref().and_then(|t| t.find_query.clone());
                let mut new_tree =
                    build_full_tree(doc, viewport, &state, old_tree, &images, theme, zoom);
                new_tree.highlight = old_highlight;
                new_tree.text_selection = old_selection;
                // M10 Rec 6: same-document flush re-runs the
                // find query against the new layout (see the
                // `LayoutTree` job handler above).
                if let Some(q) = old_find_query {
                    new_tree.find_text(&q.query, q.case_sensitive, q.whole_word);
                }
                let metrics = metrics_of(&new_tree, Some(doc.dom()), id);
                tree = Some(new_tree);
                let _ = reply.send(metrics);
            }
            LayoutJob::FlushStyles {
                dom,
                sheet,
                viewport,
                state,
                animation_overrides,
                target,
                reply,
            } => {
                // Record 175: style-only flush on the retained
                // tree (its old styles are the diff base
                // transition detection needs), reading the live
                // `Dom` under its lock — the requesting JS
                // thread blocks on the reply, so the tree cannot
                // move mid-resolve and no snapshot clone is
                // paid per read. Fallbacks (no retained tree,
                // shadow DOM, viewport moved) pay the
                // incremental/full paths; the tick's relayout
                // (flagged pending by the host) brings boxes
                // current after a style-only flush.
                if let Some(sheet) = sheet {
                    flush_sheet = Some(*sheet);
                }
                let sheet: &pluto_css::Stylesheet =
                    flush_sheet.get_or_insert_with(Default::default);
                let dom = dom.lock().unwrap();
                let outcome = match tree.as_mut() {
                    Some(retained) => {
                        retained.animation_overrides = animation_overrides;
                        if let Some(o) = retained
                            .flush_styles(&dom, sheet, viewport.0, viewport.1, &state, target)
                        {
                            o
                        } else {
                            match retained.relayout_incremental(
                                &dom, sheet, viewport.0, viewport.1, &state, None,
                            ) {
                                Ok(o) => o,
                                Err(e) => {
                                    eprintln!(
                                        "[pluto] style flush incremental failed ({e}), full rebuild"
                                    );
                                    let doc =
                                        Document::from_parts(dom.clone(), (*sheet).clone(), "");
                                    let old_tree = tree.take();
                                    let images = old_tree
                                        .as_ref()
                                        .map(|t| t.images.clone())
                                        .unwrap_or_default();
                                    let theme =
                                        old_tree.as_ref().map(|t| t.theme).unwrap_or(Theme::Light);
                                    let zoom = old_tree.as_ref().map(|t| t.zoom).unwrap_or(1.0);
                                    tree = Some(build_full_tree(
                                        &doc, viewport, &state, old_tree, &images, theme, zoom,
                                    ));
                                    RelayoutOutcome {
                                        kind: RelayoutKind::FullLayout,
                                        reason: "style flush incremental failed, full rebuild",
                                        composited: Vec::new(),
                                        pending_transitions: Vec::new(),
                                        pending_animations: Vec::new(),
                                        changed_styles: Vec::new(),
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        let doc = Document::from_parts(dom.clone(), (*sheet).clone(), "");
                        tree = Some(build_full_tree(
                            &doc,
                            viewport,
                            &state,
                            None,
                            &ImageMap::new(),
                            Theme::Light,
                            1.0,
                        ));
                        RelayoutOutcome {
                            kind: RelayoutKind::ColdBuild,
                            reason: "style flush with no retained tree, fresh build",
                            composited: Vec::new(),
                            pending_transitions: Vec::new(),
                            pending_animations: Vec::new(),
                            changed_styles: Vec::new(),
                        }
                    }
                };
                let _ = reply.send(outcome);
            }
            LayoutJob::HitTest { x, y, reply } => {
                let target = tree.as_ref().and_then(|tree| tree.hit_test(x, y));
                let _ = reply.send(target);
            }
            LayoutJob::HitTestSync { x, y, reply } => {
                let target = tree.as_ref().and_then(|tree| tree.hit_test(x, y));
                let _ = reply.send(target);
            }
            LayoutJob::HitTestAllSync { x, y, reply } => {
                let targets = tree
                    .as_ref()
                    .map(|tree| tree.hit_test_all(x, y))
                    .unwrap_or_default();
                let _ = reply.send(targets);
            }
            LayoutJob::SetViewportScroll {
                x,
                y,
                canvas_live,
                canvas_new,
                svg_images,
                reply,
            } => {
                // M6 Phase 3 (Rec 1/3): the tree learns the
                // viewport scroll — sticky offsets are
                // scroll-derived, fixed boxes hit-test in viewport
                // coordinates — and the re-collected display list
                // is the reply, so the tab thread submits it in
                // the same frame. No layout runs (no observers):
                // a scroll frame is a re-collect, like
                // `ScrollMany`.
                let display = tree.as_mut().map(|tree| {
                    let sticky_moved = tree.set_viewport_scroll(x, y);
                    let (list, blobs) = match document.as_ref() {
                        Some(doc) => DisplayList::build_with_svg_and_canvas(
                            tree,
                            doc.dom(),
                            &mut svg_cache,
                            &svg_images,
                            &canvas_live,
                            &canvas_new,
                        ),
                        None => (DisplayList::build(tree), Vec::new()),
                    };
                    (Arc::new(list), sticky_moved, blobs)
                });
                let _ = reply.send(display);
            }
            LayoutJob::InspectNode { id, reply } => {
                // Stage 18 (M9 stage 3): computed style + box
                // from the retained tree. `None` when the actor
                // holds no tree, or the node has neither a
                // retained style nor a box — the tab thread still
                // answers with the DOM's tag + attributes, so
                // the panel shows the node, just without style
                // or box. Margin/padding default to the initial
                // `0px` when the style entry is missing but a
                // box exists (unreachable in practice: every box
                // is built from a retained style).
                let data = tree.as_ref().and_then(|tree| {
                    let style = tree.node_styles.get(id);
                    let has_box = !tree.boxes_for_dom(id).is_empty();
                    if style.is_none() && !has_box {
                        return None;
                    }
                    let computed = style.map(|s| s.computed.to_pairs()).unwrap_or_default();
                    let (margin, padding) = match style {
                        Some(s) => (
                            s.computed.margin.map(|m| m.to_css()),
                            s.computed.padding.map(|p| p.to_css()),
                        ),
                        None => (
                            std::array::from_fn(|_| "0px".to_string()),
                            std::array::from_fn(|_| "0px".to_string()),
                        ),
                    };
                    // Stage 19 (M9 stage 4): the retained matched
                    // rules ride along — a node with a style entry
                    // has them; a box-only node has none.
                    let matched = style.map(|s| s.matched.clone()).unwrap_or_default();
                    Some(InspectNodeData {
                        computed,
                        geometry: geometry_of(tree, id),
                        margin,
                        padding,
                        matched,
                    })
                });
                let _ = reply.send(data);
            }
            LayoutJob::SetHighlight { id } => {
                // Stage 18 (M9 stage 3): store the highlight on
                // the retained tree; the next display-list build
                // outlines it. No reply — the tab thread
                // re-collects after sending this. A tree that
                // does not exist yet drops it (the tab thread
                // only re-collects once a list has been
                // submitted, so a highlight set before the first
                // layout is re-sent by the shell's selection,
                // which survives on the tab).
                if let Some(tree) = tree.as_mut() {
                    tree.highlight = id;
                }
            }
            LayoutJob::SetTextSelection { selection } => {
                // Text selection (highlight round): store the
                // selection on the retained tree; the next
                // display-list build paints it. Same no-reply
                // contract as `SetHighlight` — the tab thread
                // re-collects after sending this.
                if let Some(tree) = tree.as_mut() {
                    tree.text_selection = selection;
                }
            }
            LayoutJob::FindText {
                query,
                case_sensitive,
                whole_word,
                reply,
            } => {
                // M10 Rec 6: search the retained tree — the
                // matches, the current match, and the query are
                // stored on it, so the next display-list build
                // paints them. No tree yet answers zero matches.
                let outcome = match tree.as_mut() {
                    Some(tree) => {
                        let total = tree.find_text(&query, case_sensitive, whole_word);
                        FindOutcome {
                            total,
                            current: tree.find_current,
                            current_rects: tree.current_find_rects(),
                        }
                    }
                    None => FindOutcome {
                        total: 0,
                        current: None,
                        current_rects: Vec::new(),
                    },
                };
                let _ = reply.send(outcome);
            }
            LayoutJob::FindNavigate { forward, reply } => {
                // M10 Rec 6: step the current match (wrapping)
                // and answer with the new current index, the
                // total, and the new current match's rects. No
                // tree, or no matches, answers `current: None`.
                let outcome = match tree.as_mut() {
                    Some(tree) => FindOutcome {
                        total: tree.find_matches.len(),
                        current: tree.find_navigate(forward),
                        current_rects: tree.current_find_rects(),
                    },
                    None => FindOutcome {
                        total: 0,
                        current: None,
                        current_rects: Vec::new(),
                    },
                };
                let _ = reply.send(outcome);
            }
            LayoutJob::FindClear => {
                // M10 Rec 6: drop the matches, the current
                // match, and the stored query — the next
                // display-list build paints no find highlights.
                // Same no-reply contract as `SetHighlight` —
                // the tab thread re-collects after sending this.
                if let Some(tree) = tree.as_mut() {
                    tree.clear_find();
                }
            }
        }
    }
}

// ---------------------------------------------------------------- tab thread
//
// Wave 2b (Stage 7, Rec 7–10): the per-tab worker thread. The iced
// subscription task (`run_worker`) is only a forwarder now — it
// cannot own the `TabJs` (the realm is `!Send`: `Rc` state, a
// single-threaded QuickJS runtime) or the streaming parser (also
// `!Send`), so one dedicated OS thread per tab owns them both for
// the tab's lifetime, plus the `ResourceLoader` and a current-thread
// tokio runtime for network I/O. That thread is the per-tab worker
// thread of the Stage 7 report: it owns the `AsyncRuntime` +
// `AsyncContext` (realm) + event loop + `Dom` + parser. Its main
// loop (`tab_main`) is async — loads are `spawn_local` tasks, so a
// navigation can cancel a load mid-flight, and script execution is
// delegated from the load task to the main loop over a channel
// (`js_host::ExecMsg`).
//
// Frame cadence (Rec 10): there is NO shell frame signal to drive
// rendering opportunities — the shell/compositor exposes no vsync
// tick (the viewport widget only reports bounds; the compositor
// only installs display lists). M4 therefore drives the loop on a
// ~60 Hz timer: the tab thread ticks every 16 ms, drives the
// `TabJs` turns, and re-lays out + submits only when a mutation
// marked the document dirty or an rAF callback is pending (the
// loop's own `maybe_render` already skips frames with nothing to
// do). Hidden tabs stop producing frames (Stage 8 Rec 1):
// the shell forwards window focus as the visibility signal, the
// tick gate skips relayout while hidden (dirty flags stay set, so
// the first visible tick re-lays out), and JS timers keep running.

/// Frame-time histogram (Stage 10 Rec 7): the M2 done criteria
/// demand "scroll smoothly at 60+ FPS", but there is no vsync
/// signal in the shell — the tab thread ticks on a ~16 ms timer
/// and re-lays out only when dirty — and no frame-time
/// measurement existed anywhere, so the 60 FPS claim was
/// unprovable in either direction. This measures first: every
/// submitted frame records its tick-to-submit time (JS drive +
/// restyle/layout + observer steps + display-list collect +
/// submit), broken into phases, so a miss can be attributed to
/// the likely hot spots (a full restyle on every build, or a
/// display-list rebuild on every wheel tick) instead of guessed
/// at. Nothing here changes the tick cadence or any scheduling
/// behaviour — it only observes.
///
/// Overhead is deliberately negligible: one fixed-size ring of
/// pre-allocated samples (no `Vec`, no heap allocation per tick
/// — `record` is a timestamp diff plus one array write), and
/// percentiles sort a stack copy only when read, never per tick.
/// Real 60 FPS numbers can only be measured on Joel's box
/// against a long real page; the sandbox numbers prove the
/// instrumentation works, not the frame rate.
pub(crate) const FRAME_TIME_SAMPLES: usize = 240;

/// One frame's phase breakdown, in milliseconds. `layout` is the
/// layout-actor round trip (restyle + layout tree build);
/// `collect` is the ResizeObserver / IntersectionObserver steps
/// plus the display-list collect; `submit` is the postcard encode
/// and send. Wheel scrolls re-collect without re-laying out, so
/// their samples carry `layout_ms: 0.0` and
/// `layout_kind: NothingToDo` — a scroll frame's cost is its
/// collect, which is exactly the hot spot to watch. `layout_kind`
/// is the path the layout took (Stage 12 Rec 3): the histogram
/// counts kinds so the fallback rate is measured.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct FrameSample {
    pub total_ms: f32,
    pub layout_ms: f32,
    pub collect_ms: f32,
    pub submit_ms: f32,
    pub layout_kind: RelayoutKind,
}

/// Which phase of a [`FrameSample`] a percentile reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FramePhase {
    Total,
    Layout,
    Collect,
    Submit,
}

impl FramePhase {
    fn value(self, sample: &FrameSample) -> f32 {
        match self {
            FramePhase::Total => sample.total_ms,
            FramePhase::Layout => sample.layout_ms,
            FramePhase::Collect => sample.collect_ms,
            FramePhase::Submit => sample.submit_ms,
        }
    }

    fn name(self) -> &'static str {
        match self {
            FramePhase::Total => "total",
            FramePhase::Layout => "layout",
            FramePhase::Collect => "collect",
            FramePhase::Submit => "submit",
        }
    }
}

/// A fixed-size rolling histogram of frame times: the newest
/// [`FRAME_TIME_SAMPLES`] samples (four seconds at 60 Hz), kept
/// in a pre-allocated ring — `record` never allocates, and the
/// storage never grows past `capacity()`. Percentiles use the
/// nearest-rank rule (the same convention as `pluto_paint::perf`,
/// never averages), computed over a stack-sorted copy, so reading
/// them costs no heap allocation either.
#[derive(Debug, Clone)]
pub(crate) struct FrameTimeHistogram {
    samples: [FrameSample; FRAME_TIME_SAMPLES],
    next: usize,
    len: usize,
    total_recorded: u64,
    over_budget: u64,
    /// Frames recorded per [`RelayoutKind`] (indexed by
    /// `RelayoutKind::as_index`), cumulative since the tab
    /// started — the widening metric (Stage 12 Rec 3). The ring
    /// holds the last 240 samples; these counters keep the whole
    /// session, so the fallback rate does not forget the early
    /// frames that rolled off.
    layout_kinds: [u64; RelayoutKind::COUNT],
}

impl Default for FrameTimeHistogram {
    fn default() -> Self {
        Self {
            samples: [FrameSample::default(); FRAME_TIME_SAMPLES],
            next: 0,
            len: 0,
            total_recorded: 0,
            over_budget: 0,
            layout_kinds: [0; RelayoutKind::COUNT],
        }
    }
}

impl FrameTimeHistogram {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Record one frame. O(1), no allocation: one ring write.
    /// Non-finite or negative totals are ignored, never counted.
    pub(crate) fn record(&mut self, sample: FrameSample) {
        if !sample.total_ms.is_finite() || sample.total_ms < 0.0 {
            return;
        }
        self.samples[self.next] = sample;
        self.next = (self.next + 1) % FRAME_TIME_SAMPLES;
        self.len = (self.len + 1).min(FRAME_TIME_SAMPLES);
        self.total_recorded += 1;
        if sample.total_ms > perf::FRAME_BUDGET_MS {
            self.over_budget += 1;
        }
        self.layout_kinds[sample.layout_kind.as_index()] += 1;
    }

    /// Frames recorded with this layout kind, since the tab
    /// started (Stage 12 Rec 3).
    pub(crate) fn layout_kind_count(&self, kind: RelayoutKind) -> u64 {
        self.layout_kinds[kind.as_index()]
    }

    /// Share of layout-taking frames that fell back to a full
    /// rebuild: `FullLayout / (SubtreeLayout + FullLayout)`.
    /// `ColdBuild` frames are excluded — a fresh tree is not a
    /// fallback — and `None` means no layout-taking frame has
    /// been recorded yet. The number the Rec 4 widening is judged
    /// by: it should fall as the safe-root predicate widens.
    pub(crate) fn fallback_rate(&self) -> Option<f32> {
        let full = self.layout_kind_count(RelayoutKind::FullLayout);
        let subtree = self.layout_kind_count(RelayoutKind::SubtreeLayout);
        if full + subtree == 0 {
            None
        } else {
            Some(full as f32 / (full + subtree) as f32)
        }
    }

    /// Samples currently held (at most `capacity()`).
    #[allow(dead_code)]
    pub(crate) fn count(&self) -> usize {
        self.len
    }

    /// The fixed ring capacity — the storage never grows past this.
    #[allow(dead_code)]
    pub(crate) fn capacity(&self) -> usize {
        FRAME_TIME_SAMPLES
    }

    /// Frames recorded since the tab started (including ones that
    /// have rolled off the ring).
    pub(crate) fn total_recorded(&self) -> u64 {
        self.total_recorded
    }

    /// Frames in the ring that missed the 16.67 ms budget.
    #[allow(dead_code)]
    pub(crate) fn over_budget(&self) -> u64 {
        self.over_budget
    }

    /// Share of ring samples over budget, or `None` when empty.
    pub(crate) fn over_budget_ratio(&self) -> Option<f32> {
        if self.len == 0 {
            None
        } else {
            Some(self.over_budget as f32 / self.len as f32)
        }
    }

    /// Nearest-rank percentile (`p` in 0..=100) of one phase, or
    /// `None` when no samples have been recorded yet.
    pub(crate) fn percentile(&self, phase: FramePhase, p: f32) -> Option<f32> {
        if self.len == 0 {
            return None;
        }
        let mut values = [0.0f32; FRAME_TIME_SAMPLES];
        for (i, sample) in self.samples.iter().take(self.len).enumerate() {
            values[i] = phase.value(sample);
        }
        values[..self.len].sort_by(f32::total_cmp);
        let rank = (p / 100.0 * self.len as f32).ceil() as usize;
        values
            .get(rank.saturating_sub(1).min(self.len - 1))
            .copied()
    }

    pub(crate) fn p50(&self, phase: FramePhase) -> Option<f32> {
        self.percentile(phase, 50.0)
    }

    pub(crate) fn p95(&self, phase: FramePhase) -> Option<f32> {
        self.percentile(phase, 95.0)
    }

    pub(crate) fn max(&self, phase: FramePhase) -> Option<f32> {
        self.samples
            .iter()
            .take(self.len)
            .map(|s| phase.value(s))
            .fold(None, |max: Option<f32>, v| {
                Some(match max {
                    Some(m) if m >= v => m,
                    _ => v,
                })
            })
    }

    /// One stderr line with the total + per-phase percentiles and
    /// the over-budget share. `Option` reads print as `-` (no
    /// samples yet). Logged periodically by the tab tick, never
    /// per tick.
    pub(crate) fn summary(&self) -> String {
        let fmt = |v: Option<f32>| v.map_or("-".to_string(), |v| format!("{v:.2}"));
        let pct = |phase: FramePhase| {
            format!(
                "{} p50={} p95={} max={}",
                phase.name(),
                fmt(self.p50(phase)),
                fmt(self.p95(phase)),
                fmt(self.max(phase))
            )
        };
        // Stage 12 Rec 3: the layout-kind counts and the fallback
        // rate ride on the same line, so the widening verdict is
        // visible in the periodic log without a second channel.
        let fallback = self
            .fallback_rate()
            .map_or("-".to_string(), |r| format!("{:.1}%", r * 100.0));
        format!(
            "frames n={} total_recorded={} over_budget={} ({:.1}%) | {} | {} | {} | {} | layout cold={} subtree={} full={} paint={} pos={} comp={} nothing={} fallback={}",
            self.len,
            self.total_recorded,
            self.over_budget,
            self.over_budget_ratio().unwrap_or(0.0) * 100.0,
            pct(FramePhase::Total),
            pct(FramePhase::Layout),
            pct(FramePhase::Collect),
            pct(FramePhase::Submit),
            self.layout_kind_count(RelayoutKind::ColdBuild),
            self.layout_kind_count(RelayoutKind::SubtreeLayout),
            self.layout_kind_count(RelayoutKind::FullLayout),
            self.layout_kind_count(RelayoutKind::PaintOnly),
            self.layout_kind_count(RelayoutKind::PositionOnly),
            self.layout_kind_count(RelayoutKind::CompositingOnly),
            self.layout_kind_count(RelayoutKind::NothingToDo),
            fallback,
        )
    }
}

/// How often the tab thread ticks (the M4 rendering cadence:
/// ~60 Hz; see the module docs — no shell vsync exists to drive it).
const TAB_TICK: Duration = Duration::from_millis(16);

/// Record 153 (perf Fix 2, layout coalescing): minimum spacing
/// between resource-triggered relayouts. During a load, decoded
/// images, landed fonts, late stylesheets and media metadata
/// arrive in bursts; before this, every burst member that landed
/// after a layout finished dirtied the very next 16 ms tick, so a
/// page paid a full layout per arrival batch — with layout p50
/// 103–152 ms on Joel's box (2026-12-10 log), layouts ran
/// back-to-back for the whole load. Resource-only dirty now
/// coalesces: at most one relayout per window, the first one
/// after an idle spell immediate. Urgent dirty (JS mutation,
/// animation, input-driven render requests) never waits — and an
/// urgent layout also flushes every pending resource, so nothing
/// resource-triggered can starve past the window either.
const RESOURCE_LAYOUT_COALESCE: Duration = Duration::from_millis(64);

/// Record 153: the coalescing state for resource-triggered
/// relayouts (see [`RESOURCE_LAYOUT_COALESCE`]). Pure time
/// bookkeeping, unit-tested with synthetic instants.
#[derive(Default)]
struct LayoutCoalescer {
    /// When the last layout (any path) finished submitting.
    last_layout_finished: Option<std::time::Instant>,
    /// Ticks that found resource-only dirty inside the window
    /// and deferred the relayout (diagnostics; the dirty flags
    /// stay set, so the deferred work is never lost).
    coalesced_ticks: u64,
}

impl LayoutCoalescer {
    fn note_layout_finished(&mut self, now: std::time::Instant) {
        self.last_layout_finished = Some(now);
    }

    /// Whether a resource-only dirty batch may lay out now: yes
    /// when no layout has run yet or the last one finished at
    /// least a window ago; inside the window the batch keeps
    /// accumulating arrivals and lays out once when it ends.
    fn resource_due(&self, now: std::time::Instant) -> bool {
        match self.last_layout_finished {
            None => true,
            Some(last) => now.duration_since(last) >= RESOURCE_LAYOUT_COALESCE,
        }
    }
}

/// Heartbeat interval (Stage 13 Rec 12b): the tab thread sends
/// one `RendererToBrowser::Heartbeat` this often while alive, so
/// the bridge watchdog can tell a hung renderer from a slow one.
/// Five seconds against the 30 s watchdog timeout leaves room
/// for six missed beats before a kill.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// Watchdog timeout (Stage 13 Rec 12b): silence longer than this
/// — no heartbeat, no event of any kind — means the renderer is
/// hung; the bridge kills it and reports `RendererCrashed`.
/// `PLUTO_WATCHDOG_SECS` overrides it for tests; `0` disables it.
const WATCHDOG_SECS_DEFAULT: u64 = 30;
const WATCHDOG_ENV: &str = "PLUTO_WATCHDOG_SECS";

/// Debug-only escape hatch (Stage 13 Rec 12d): the in-process
/// fallback is OFF by default — a spawn failure must surface as
/// a crashed tab, never silently run the page in-process.
const ALLOW_INPROCESS_FALLBACK_ENV: &str = "PLUTO_ALLOW_INPROCESS_FALLBACK";

fn inprocess_fallback_allowed() -> bool {
    std::env::var_os(ALLOW_INPROCESS_FALLBACK_ENV).is_some_and(|v| v == "1")
}

fn watchdog_timeout() -> Option<Duration> {
    match std::env::var(WATCHDOG_ENV) {
        Ok(value) => match value.parse::<u64>() {
            Ok(0) => None,
            Ok(secs) => Some(Duration::from_secs(secs)),
            Err(_) => Some(Duration::from_secs(WATCHDOG_SECS_DEFAULT)),
        },
        Err(_) => Some(Duration::from_secs(WATCHDOG_SECS_DEFAULT)),
    }
}

/// The outcome of one navigation's load task, sent back to the
/// tab thread's main loop. Carries the navigation epoch it belongs
/// to: a load that was cancelled by a newer navigation can still
/// have its outcome in flight (it sent it just before the abort
/// landed), and the main loop discards any outcome whose epoch is
/// not the current one — the old page never commits. `pub(crate)`
/// so the page loader can send a first-paint partial (Record 150).
pub enum LoadOutcome {
    Loaded {
        epoch: u64,
        // Boxed: a `Document` is far larger than the `Failed`
        // variant's payloads (clippy `large_enum_variant`).
        document: Box<Document>,
        final_url: String,
    },
    /// Record 150: a first-paint partial — the document-so-far,
    /// snapshot mid-stream when `<body>` is created. The tab
    /// commits it (layout + paint) but keeps the load running:
    /// no history, no `DidCommit`, no favicon/fonts. The final
    /// `Loaded` outcome replaces it. Boxed for the same
    /// `large_enum_variant` reason as `Loaded`. No `final_url`:
    /// the tab already shows the navigating URL, and the partial
    /// must not move it.
    Partial { epoch: u64, document: Box<Document> },
    /// Record 138 (M10 Rec 4): the navigation's response said
    /// "save" — the prompt + whole body, for the shell's
    /// download manager. The body is a plain `Vec<u8>` (already
    /// heap-allocated — boxing it would be a pointless extra
    /// allocation, clippy `box_collection`); the prompt's `size`
    /// already carries the `Content-Length`, so no separate
    /// length rides along.
    Download {
        epoch: u64,
        prompt: crate::downloads::DownloadPrompt,
        body: Vec<u8>,
        final_url: String,
    },
    Failed {
        epoch: u64,
        url: String,
        reason: String,
    },
}

/// A download the worker offered and is holding the body for
/// (Record 138, M10 Rec 4): the shell prompts first, and the
/// body streams only on `DownloadAccepted` — or is dropped on
/// `DownloadCancelled` / a new navigation. One pending download
/// per tab: a second offer replaces the first (the shell is told
/// to cancel the old id first — see `handle_nav_outcome`).
struct PendingDownload {
    download_id: u64,
    prompt: crate::downloads::DownloadPrompt,
    body: Vec<u8>,
}

/// The tab thread's state: everything the per-tab worker owns.
struct TabState {
    /// The shell-assigned tab id (Stage 11 Rec 4): echoed in
    /// every fetch request and child-process arg, never
    /// hardcoded 0.
    tab_id: u64,
    /// Record 171 (no-JS mode): whether scripting is enabled
    /// for this tab, fixed at spawn. `false` means `tab_js`
    /// stays `None` for the tab's whole life — no QuickJS
    /// realm, no media sessions, no service-worker client —
    /// and loads parse with scripting off.
    scripting: bool,
    /// JS engine selected for this tab, fixed at spawn
    /// (tok-js default; QuickJS deopt/fallback).
    js_engine: TabEngineKind,
    layout_tx: std::sync::mpsc::Sender<LayoutJob>,
    loader: ResourceLoader,
    /// Where this tab's fetches go (Stage 13 Rec 11): direct
    /// loader in-process, browser-side broker out-of-process.
    fetch_source: crate::broker::FetchSource,
    /// The broker handle when `fetch_source` is `Broker`
    /// (`None` in-process) — routes inbound `ResourceEvent`s.
    broker_handle: Option<Arc<crate::broker::BrokerHandle>>,
    /// The worker's image pipeline (Stage 11 Rec 1/7/11): decoded
    /// pixels, per-URL state, animation timers, favicon
    /// bookkeeping.
    images: ImageStore,
    /// The last submitted display list, cached so an animation
    /// frame advance can re-submit it with fresh pixels and no
    /// layout at all (Stage 11 Rec 11).
    last_display: Option<Arc<DisplayList>>,
    /// Record 151 (display-list flood): the last display list
    /// actually SENT, with its navigation epoch — `submit`
    /// skips a re-send when the new list is the same Arc, or
    /// encodes to the same bytes, as this one for the same
    /// navigation. An animated GIF used to re-submit this
    /// identical list at its frame rate forever (8,133 submits
    /// of one 60,290-byte list in Joel's /tmp/pluto.log, the
    /// active epoch stuck while pending raced to 8135); the
    /// shell only ever draws the newest, so the duplicates
    /// were pure encode + IPC + view-rebuild burn. The epoch
    /// key matters: a new navigation's first list always
    /// sends, even if it happens to be byte-identical to the
    /// previous page's (two blank pages must both paint).
    last_submitted_display: Option<(u64, Arc<DisplayList>)>,
    /// Record 151: hash of the last sent list's postcard
    /// bytes, keyed by navigation epoch — the backstop when
    /// the new list is a fresh Arc with identical content
    /// (a re-collect that changed nothing).
    last_submitted_hash: Option<(u64, u64)>,
    /// Record 151: the last submit attempt was skipped as a
    /// duplicate — the skip log line fires only on the
    /// transition into this state, so a flood logs once per
    /// episode instead of once per frame.
    last_submit_skipped: bool,
    /// Record 177: one byte-identical layout submit has been
    /// sent as the acknowledgement that work finished (the
    /// record-151 click-ack lesson); further identical layout
    /// submits are skipped until the list actually changes.
    /// On-box churn: microsoft.com / worldwideweb.com
    /// re-submitted identical 198 KB / 713 KB lists at
    /// consecutive epochs after Loaded.
    identical_layout_acked: bool,
    /// Record 151: whether this tab is the shell's active tab
    /// (`SetTabVisible`). A background tab produces no frames
    /// and no display lists — its GIF / caret re-submits and
    /// its dirty-tick relayouts are all gated on it. Defaults
    /// to visible: a fresh worker has not heard from the shell
    /// yet, and the shell syncs it at `RendererReady`.
    tab_visible: bool,
    /// The DevTools highlight the tab thread last asked the
    /// layout actor to draw (Stage 18, M9 stage 3): a mirror of
    /// the actor's `LayoutTree.highlight`, so a repeat
    /// `SetHighlight` for the same node skips the re-collect +
    /// submit. Cleared on navigation with the actor's copy.
    devtools_highlight: Option<NodeId>,
    /// The document text selection (highlight round): a mirror
    /// of the actor's `LayoutTree.text_selection`, so a repeat
    /// `SetTextSelection` for the same points skips the
    /// re-collect + submit. Cleared on navigation with the
    /// actor's copy — a stale point would highlight the wrong
    /// text on the new page.
    text_selection: Option<pluto_layout::TextSelection>,
    /// The DevTools live-CSS overrides for the current document
    /// (Stage 19, M9 stage 4): `node -> [(property, raw value
    /// string)]`, the source of truth — copied into the layout
    /// job's `ElementState` by `layout_and_submit`, so the
    /// style pass applies them above the author cascade.
    /// Never written into the `Dom` or the author sheet (page
    /// JS cannot see the override sheet, only the computed
    /// style it produces), and cleared on navigation with the
    /// highlight above — overrides live in memory per document
    /// and reset on navigation / reload (Joel has not decided
    /// whether they should persist; see ARCHITECTURE.md).
    devtools_overrides: HashMap<NodeId, Vec<(String, String)>>,
    /// Cosmetic filtering (M10 Rec 9, Round 2): the parsed hide
    /// selectors for `cosmetic_doc_url`, the node ids they match
    /// in the current document, and the inputs they were computed
    /// from. The selector list is rebuilt when the document URL
    /// changes; the hide set is re-matched when the document
    /// epoch changes (a new document at the same URL — a reload)
    /// or the DOM revision changes (page JS added / removed /
    /// reclassed nodes). The hide set rides the layout job's
    /// `ElementState` like the DevTools overrides — applied fresh
    /// every pass, never cached. Stale ids are harmless:
    /// `resolve_style` only looks up nodes in the DOM it
    /// resolves, and DomIds collide across documents only when
    /// the structure is the same, which the epoch guard covers.
    cosmetic_selectors: Vec<pluto_css::Selector>,
    /// `:upward()` actions for `cosmetic_doc_url`: (base
    /// selector, ancestor target), parsed at refresh time
    /// (Round 3, M10 Rec 10).
    cosmetic_upward: Vec<(pluto_css::Selector, UpwardParsed)>,
    /// `:style(` rules for `cosmetic_doc_url`: (selector,
    /// declarations), parsed at refresh time (Round 3).
    cosmetic_style_rules: Vec<(pluto_css::Selector, Vec<(String, String)>)>,
    /// Per-node `:style(` declarations for the current
    /// document, computed alongside `cosmetic_hidden` — rides
    /// the layout job's `ElementState` like the hide set.
    cosmetic_styles: HashMap<NodeId, Vec<(String, String)>>,
    /// Navigation epoch scriptlets were last injected for
    /// (Round 3): scriptlets run once per epoch, before the
    /// first page script of that epoch executes.
    scriptlets_run_epoch: Option<u64>,
    cosmetic_doc_url: String,
    cosmetic_hidden: HashSet<NodeId>,
    cosmetic_doc_epoch: Option<u64>,
    cosmetic_dom_revision: u64,
    /// The last title sent to the shell (Stage 11 Rec 8):
    /// `TitleChanged` fires at most once per submit, only when
    /// the title actually changed.
    last_title: String,
    /// The navigation epoch the installed document belongs to
    /// (Google hunt 2026-11-28): `None` while no document of
    /// the current navigation is installed — set where
    /// documents are installed in `handle_nav_outcome`, cleared
    /// at navigation start. The title read in
    /// `layout_and_submit` only trusts a document whose epoch
    /// matches `nav_epoch`, so a layout during a stalled fetch
    /// cannot re-emit the previous page's title.
    document_epoch: Option<u64>,
    /// The favicon URL for the current page (Rec 7), if any.
    favicon_url: Option<String>,
    /// The favicon's resource id in the worker cache, once
    /// decoded (sent to the shell via `FaviconChanged`).
    favicon_resource: Option<ResourceId>,
    /// Image requests reported by the load task (its sender is
    /// cloned into each `LoadSinks`).
    image_request_tx: tokio::sync::mpsc::UnboundedSender<ImageRequest>,
    /// Image requests, received by the main loop (see `exec_rx`).
    image_request_rx: Option<tokio::sync::mpsc::UnboundedReceiver<ImageRequest>>,
    /// Image fetch outcomes, sent back by fetch tasks.
    image_outcome_tx: tokio::sync::mpsc::UnboundedSender<ImageOutcome>,
    /// Image outcomes, received by the main loop (see `exec_rx`).
    image_outcome_rx: Option<tokio::sync::mpsc::UnboundedReceiver<ImageOutcome>>,
    /// Media fetch outcomes, sent back by fetch tasks.
    media_outcome_tx: tokio::sync::mpsc::UnboundedSender<MediaOutcome>,
    /// Media outcomes, received by the main loop (see `exec_rx`).
    media_outcome_rx: Option<tokio::sync::mpsc::UnboundedReceiver<MediaOutcome>>,
    /// True when a media intrinsic size / liveness changed since
    /// the last layout pass (Stage 16 Phase 2, Rec 5): the next
    /// tick rebuilds the image map with fresh `videos` entries.
    /// Set only on change (metadata arrival, first frame) — NOT
    /// on every presented frame, so a playing video does not
    /// re-layout at 30 fps.
    media_dirty: bool,
    /// Record 153: a landed font or late stylesheet is waiting
    /// for a relayout. Resource-triggered like `images_dirty` /
    /// `media_dirty`, so the tick coalesces it (see
    /// [`LayoutCoalescer`]) instead of laying out per arrival —
    /// the stylesheet handler used to lay out immediately, once
    /// per sheet (up to 16 full layouts after one commit).
    resource_layout_pending: bool,
    /// Record 153: the pending resource batch includes a late
    /// stylesheet. A sheet change marks no DOM nodes dirty, so
    /// an incremental pass would find an empty dirty set and
    /// no-op — the batch must rebuild in full (once, for the
    /// whole coalesced batch, where the old code rebuilt once
    /// per sheet).
    resource_layout_force_full: bool,
    /// Record 153: spacing state for resource-triggered
    /// relayouts.
    layout_coalescer: LayoutCoalescer,
    /// Last announced media intrinsic sizes, for the change
    /// check above: (width, height, has_frame) per element.
    last_media_sizes: HashMap<NodeId, (u32, u32, bool)>,
    /// Document-load progress reports from the load task.
    progress_tx: tokio::sync::mpsc::UnboundedSender<(u64, u64, Option<u64>)>,
    /// Load progress, received by the main loop (see `exec_rx`).
    progress_rx: Option<tokio::sync::mpsc::UnboundedReceiver<(u64, u64, Option<u64>)>>,
    /// The decoded-image map of the last layout pass (Stage 11
    /// Rec 11): the animation visibility check walks it for
    /// animated nodes.
    last_image_map: ImageMap,
    /// Hash of the last announced canvas bitmap per canvas
    /// element (Stage 15, M7 Phase 3, Rec 8):
    /// `relayout_and_submit` only re-announces a canvas whose
    /// bitmap changed since its last announcement — an unchanged
    /// canvas is not re-sent at 60 fps. Cleared on navigation (a
    /// new document's keys are a fresh arena).
    last_canvas_announced: HashMap<NodeId, u64>,
    /// Animated resource ids currently on-screen (Stage 11 Rec
    /// 11): refreshed by a `Geometry` job every ~30 ticks; the
    /// advance step only runs for ids in this set.
    animation_visible: HashSet<ResourceId>,
    /// Pending animation-visibility `Geometry` replies: (cache
    /// id, receiver). Polled non-blockingly every tick — the
    /// `Geometry` job replies over a std channel, which cannot
    /// join the `select!`.
    animation_geometry_pending: Vec<(
        ResourceId,
        std::sync::mpsc::Receiver<Option<pluto_js::Geometry>>,
    )>,
    /// Tick of the last animation-visibility check (every ~30
    /// ticks, ~0.5 s).
    last_animation_check_tick: u64,
    /// Pending lazy-image `Geometry` replies (record 103):
    /// (node, request, receiver). Polled non-blockingly every
    /// tick, like the animation-visibility replies above — a
    /// reply whose rect is near the viewport fires the fetch.
    lazy_geometry_pending: Vec<(
        NodeId,
        crate::images::ImageRequest,
        std::sync::mpsc::Receiver<Option<pluto_js::Geometry>>,
    )>,
    /// Tick of the last lazy-image check (every ~30 ticks, ~0.5 s
    /// — the backstop; layout and scroll also trigger checks).
    last_lazy_check_tick: u64,
    /// The tokio runtime handle the `fetch()` backend spawns its
    /// network tasks on (the tab thread's current-thread runtime —
    /// see `tab_thread_main`).
    fetch_handle: tokio::runtime::Handle,
    /// The JS host for this tab (created on the first navigation,
    /// fresh realm per navigation via `TabJs::navigate`).
    tab_js: Option<TabEngine>,
    /// The production `DomHost`, shared with the `TabJs` (see
    /// `js_host::SharedHost`); the tab thread updates its parser /
    /// sheet / viewport between navigations.
    host: Rc<std::sync::Mutex<crate::js_host::BrowserDomHost>>,
    /// The `fetch()` backend, shared with the `TabJs`.
    fetch_backend: Option<std::sync::Arc<crate::js_host::PlutoFetchBackend>>,
    /// The service-worker bypass fetch backend (record 166),
    /// shared with the `TabJs` + manager.
    sw_bypass_backend: Option<std::sync::Arc<crate::js_host::PlutoFetchBackend>>,
    /// The storage + permissions backends (Stage 9 Rec 4/11),
    /// created once per tab and shared with the `TabJs`;
    /// persisted when the tab thread ends.
    tab_backends: Option<crate::js_host::TabBackends>,
    /// The current document (re-synced from the host's live `Dom`
    /// on every re-layout, so JS mutations reach the actor).
    document: Option<Document>,
    has_document: bool,
    element_state: ElementState,
    /// Committed URLs this session (Stage 10 Rec 3): every URL
    /// the worker commits — the same `final_url` it reports in
    /// `DidCommit`, which is exactly what the shell pushes into
    /// its session `history` — so this set and the shell's history
    /// hold the same URLs with no IPC change. Stage 10 Rec 8:
    /// seeded from the persisted `history.json` in `TabState::new`,
    /// so `:visited` survives a restart. Keys are
    /// fragment-stripped (`visited_key`): browsers ignore the
    /// fragment for `:visited`. `refresh_visited` projects this
    /// set onto the current document's link ids before each
    /// layout pass, into `element_state.visited`.
    visited_urls: HashSet<String>,
    scroll_offsets: HashMap<NodeId, (f32, f32)>,
    /// The currently hovered element chain — the hit element plus
    /// its ancestors (browsers hover ancestors too: hovering text
    /// inside a button highlights the button). Drives `:hover`
    /// restyle (Stage 8 Rec 9).
    hovered: Vec<NodeId>,
    /// The cursor shape last sent to the shell (Stage 25): the
    /// worker sends `RendererToBrowser::CursorChanged` only when
    /// the shape changes, so this is the dedup state. Reset to
    /// `Default` on navigation (the shell resets its copy on
    /// `DidCommit`).
    last_cursor_kind: CursorKind,
    /// The element under an active press (for `:active` restyle).
    active_element: Option<NodeId>,
    /// The element a pointer press started on: a left release over
    /// the same target synthesises the click (Stage 8 Rec 9).
    pointer_down_target: Option<NodeId>,
    /// The element with keyboard focus (for `:focus` restyle and
    /// Enter/Space activation).
    focused: Option<NodeId>,
    /// Whether the window is focused (Stage 8 Rec 9): the shell
    /// forwards focus alongside visibility; keyboard input is only
    /// acted on while focused.
    window_focused: bool,
    /// The scroll chain the current wheel gesture is applying to,
    /// picked on the gesture's first wheel (Stage 8 Rec 9).
    wheel_chain: Vec<ScrollChainEntry>,
    /// Ticks since the last wheel event: the gesture expires after
    /// ~200 ms (~12 ticks) with no wheel, and the next wheel
    /// re-picks its chain.
    wheel_idle_ticks: u32,
    /// Frame ticks elapsed (gesture timeout bookkeeping).
    tick_count: u64,
    /// Caret blink clock (Stage 13 Rec 4): reset on every focus
    /// change and edit, so the caret is visible right after
    /// typing; the visible half is ~530 ms.
    caret_blink_epoch: std::time::Instant,
    /// Blink phase at the last submit: the tick re-submits the
    /// cached display list (no layout) when it flips.
    caret_blink_on: bool,
    /// Last heartbeat sent to the bridge (Stage 13 Rec 12b).
    last_heartbeat: std::time::Instant,
    /// The layout viewport in PHYSICAL px (record 141, M10 Rec
    /// 7): what the shell reports on `Resize`. Everything the
    /// page sees — layout, `innerWidth`, media queries, viewport
    /// units, image selection — uses the CSS viewport instead
    /// (see [`TabState::css_viewport`]).
    viewport: (f32, f32),
    /// The tab's page-zoom factor (record 141, M10 Rec 7): 1.0
    /// is unzoomed. Set by the shell's `SetZoom`; the CSS
    /// viewport is `viewport / zoom`, and the display list the
    /// tree builds is scaled by this factor into device px.
    zoom: f32,
    /// The window's display scale (device px per logical px),
    /// set by the shell's `SetDisplayScale` (iced `Rescaled`).
    /// `devicePixelRatio` is `zoom * display_scale`; the CSS
    /// viewport does not move with it. Default 1.
    display_scale: f32,
    /// The viewport scroll offset, mirrored from the shell (Stage 8
    /// Rec 10): every viewport scroll flows through
    /// `emit_scroll_viewport`, which updates this with the same
    /// `[0, page max]` clamp the shell's `compositor.scroll_by`
    /// applies, and `start_navigation` resets it — so the
    /// IntersectionObserver step can compute viewport-root
    /// intersections from the retained tree without a protocol
    /// change. The worker works entirely in page coordinates; the
    /// viewport root is `[viewport_scroll, viewport]` in page
    /// coordinates.
    viewport_scroll: (f32, f32),
    /// When this tab started (the `IntersectionObserver` entry
    /// `time` clock: ms since the tab started).
    tab_started: std::time::Instant,
    /// Display-list epoch (advances per submitted list).
    epoch: u64,
    /// Navigation epoch (cancels the old navigation's fetch +
    /// scripts + timers + promises).
    nav_epoch: u64,
    nav_cancel: Option<CancellationToken>,
    /// Whether the in-flight navigation replaces the current
    /// history entry (`location.replace()` — Stage 16 Phase 3,
    /// Rec 8): `DidCommit` carries it to the shell, which replaces
    /// instead of pushing. Set by `start_navigation`.
    nav_replace: bool,
    /// The download this tab offered and is holding the body
    /// for (Record 138, M10 Rec 4): set in `handle_nav_outcome`
    /// when a navigation resolves to a download, cleared on
    /// `DownloadAccepted` (after streaming), `DownloadCancelled`,
    /// or a new navigation. One at a time: a second offer
    /// replaces the first.
    pending_download: Option<PendingDownload>,
    /// The next per-tab download id (Record 138): minted in
    /// `handle_nav_outcome`, echoed in the offer and in the
    /// shell's accept/cancel answers.
    next_download_id: u64,
    /// Pending `popstate` for a Back/Forward traversal (Stage 16
    /// Phase 3, Rec 8/9): `Some(state_json)` while a traversal
    /// navigation is in flight — the state is restored into the
    /// fresh realm at navigation start, and `popstate` fires after
    /// the commit. `None` for ordinary navigations.
    pending_popstate: Option<Option<String>>,
    /// History API requests staged by the sync host drain (Stage 16
    /// Phase 3, Rec 8): the async drain forwards them to the shell
    /// as `HistoryPush` / `HistoryReplace` / `HistoryGo`. Staged,
    /// not sent, because the sync drain has no event sender.
    staged_history_push: Vec<(String, Option<String>)>,
    staged_history_replace: Vec<(String, Option<String>)>,
    staged_history_traversal: Vec<i32>,
    /// Container scrolls staged by the sync host drain (record
    /// 102): `(node, x, y)` from `scrollTop` / `scrollLeft`
    /// setters and `Element.scrollTo`. The async drain applies
    /// them through `apply_scrolls` (clamped to each container's
    /// maximum) and submits the re-collected display list.
    staged_scrolls: Vec<(NodeId, f32, f32)>,
    /// Viewport scroll staged by the sync host drain (record 102):
    /// `(x, y)` from `window.scrollTo` / `scrollBy` and
    /// `scrollIntoView` reaching the viewport. The async drain
    /// clamps it to the page maximum and applies it.
    staged_viewport_scroll: Option<(f32, f32)>,
    /// A same-document fragment navigation staged by the sync host
    /// drain (Stage 16 Phase 3, Rec 9): `(old_url, new_url)`. The
    /// async drain updates the URL in place, scrolls to the anchor,
    /// and dispatches `hashchange` — no fetch, no new entry.
    pending_same_document: Option<(String, String)>,
    /// `window.open` requests staged by the sync host drain
    /// (record 107): the async drain forwards them to the shell
    /// as `RendererToBrowser::WindowOpen`. Staged, not sent,
    /// because the sync drain has no event sender.
    staged_window_opens: Vec<pluto_js::host::WindowOpenRequest>,
    /// Close requests staged by the sync host drain (record 107):
    /// `None` = this tab, `Some(id)` = that tab. The async drain
    /// forwards them as `RendererToBrowser::WindowClose`.
    staged_window_closes: Vec<Option<u64>>,
    /// `window.name` staged by the sync host drain (record 107):
    /// the async drain forwards it as
    /// `RendererToBrowser::WindowName`.
    staged_window_name: Option<String>,
    /// Cross-tab `postMessage` requests staged by the sync host
    /// drain (record 107): `(target_tab_id, data_json,
    /// target_origin, source_origin)`. The async drain forwards
    /// them as `RendererToBrowser::CrossTabMessage`.
    staged_cross_tab: Vec<(u64, String, String, String)>,
    /// The tab's event sender (to the shell): the `WebSocket`
    /// backend forwards `WebSocketOpen` / `Send` / `Close` through
    /// it (Stage 16 Phase 3, Rec 11).
    events: tokio::sync::mpsc::Sender<RendererToBrowser>,
    /// The running load task, if any (aborted when a newer
    /// navigation commits).
    load_handle: Option<tokio::task::JoinHandle<()>>,
    /// Script-execution requests from load tasks (their sender is
    /// cloned into each `LoadHooks`).
    exec_tx: tokio::sync::mpsc::UnboundedSender<crate::js_host::ExecMsg>,
    /// Script-execution requests, received by the main loop. An
    /// `Option` so `tab_main` can take the receiver out: the
    /// `select!` arms hold the receivers locally, because the arm
    /// bodies borrow `state` mutably and `select!` builds all arm
    /// futures up front.
    exec_rx: Option<tokio::sync::mpsc::UnboundedReceiver<crate::js_host::ExecMsg>>,
    /// Load outcomes, sent back by load tasks.
    load_outcome_tx: tokio::sync::mpsc::UnboundedSender<LoadOutcome>,
    /// Load outcomes, received by the main loop (see `exec_rx`).
    load_outcome_rx: Option<tokio::sync::mpsc::UnboundedReceiver<LoadOutcome>>,
    /// Set by JS mutations (via the host); the tick reads and
    /// clears it, then asks the loop for a rendering opportunity.
    render_requested: Rc<Cell<bool>>,
    /// Frame-time histogram (Stage 10 Rec 7): every submitted
    /// frame records its tick-to-submit time here (see
    /// [`FrameTimeHistogram`]). Read by the tab tick's periodic
    /// log line and by tests through [`TabState::frame_times`].
    /// The shell has no direct handle to the tab thread — and the
    /// renderer runs out-of-process — so the periodic stderr
    /// line is the shell-visible surface, not a struct field.
    frame_times: FrameTimeHistogram,
    /// `total_recorded` at the last periodic frame-time log, so
    /// the tick logs only when new frames landed (no spam on
    /// idle ticks).
    last_frame_log_total: u64,
    /// The CSS transition / keyframe / WAAPI engine lives in
    /// the JS host (record 175), so a `getComputedStyle` read
    /// can flush + sample it synchronously; the tab tick
    /// samples it through the host every frame.
    /// Downloaded `@font-face` bytes waiting for the next layout
    /// (M6 Phase 3, Rec 12): the actor loads them into the
    /// retained FontSystem, then the layout rebuilds with the new
    /// faces (fallback until they arrive — `font-display: swap`
    /// behaviour falls out of the rebuild).
    pending_fonts: Vec<WebFontFaceInput>,
    /// `@font-face` URLs already fetched or in flight for this
    /// document (dedup — one fetch per URL per navigation).
    font_fetch_urls: HashSet<String>,
    /// `@font-face` fetches in flight (record 176): with the
    /// load state and `pending_fonts`, decides when
    /// `document.fonts` settles.
    font_inflight: usize,
    /// Per-face `(url, family, status)` for `document.fonts`
    /// (record 176): `loading` at request, `loaded` / `error`
    /// at outcome.
    font_face_status: Vec<(String, String, String)>,
    /// Font fetch outcomes, sent back by fetch tasks.
    font_outcome_tx: tokio::sync::mpsc::UnboundedSender<FontOutcome>,
    /// Font outcomes, received by the main loop (see `exec_rx`).
    font_outcome_rx: Option<tokio::sync::mpsc::UnboundedReceiver<FontOutcome>>,
    /// Late-stylesheet outcomes, sent back by fetch tasks
    /// (site-compat round: a sheet that timed out during the load,
    /// fetched after commit so the page can restyle).
    stylesheet_outcome_tx: tokio::sync::mpsc::UnboundedSender<StylesheetOutcome>,
    /// Late-stylesheet outcomes, received by the main loop (see
    /// `exec_rx`).
    stylesheet_outcome_rx: Option<tokio::sync::mpsc::UnboundedReceiver<StylesheetOutcome>>,
    /// Late async-script outcomes, sent back by fetch tasks
    /// (Record 157: an async script still in flight at end of
    /// parse, fetched after commit and executed on arrival).
    script_outcome_tx: tokio::sync::mpsc::UnboundedSender<ScriptOutcome>,
    /// Late async-script outcomes, received by the main loop
    /// (see `exec_rx`).
    script_outcome_rx: Option<tokio::sync::mpsc::UnboundedReceiver<ScriptOutcome>>,
    /// Cancels the current document's late async-script fetches
    /// (Record 157) when a new navigation starts — the epoch
    /// check in the outcome handler is the backstop, this stops
    /// the old page's chunks holding per-origin cap slots the
    /// new page needs.
    late_script_cancel: Option<CancellationToken>,
    /// The shell's theme for this tab (M6 Phase 3, Rec 12):
    /// forwarded to the actor on every layout; a change forces a
    /// full rebuild (restyle, never a refetch).
    theme: Theme,
    // Stage 4 nested browsing contexts.
    frame_context: Option<FrameContext>,
    pending_frame_context: Option<FrameContext>,
    frame_sandbox: crate::frames::SandboxFlags,
    document_origin: String,
    document_url: String,
    frames: HashMap<NodeId, FrameState>,
    frame_event_tx: tokio::sync::mpsc::UnboundedSender<FrameEvent>,
    frame_event_rx: Option<tokio::sync::mpsc::UnboundedReceiver<FrameEvent>>,
    next_frame_id: u64,
    next_frame_resource_id: u32,
    focused_frame: Option<NodeId>,
    hover_frame: Option<NodeId>,
    staged_parent_messages: Vec<(String,String,String,bool)>,
    staged_top_navigations: Vec<String>,
    parent_nav_epoch: Arc<std::sync::atomic::AtomicU64>,
    frame_download_routes: HashMap<u64, NodeId>,
    frame_websocket_routes: HashMap<u64, NodeId>,
    frame_open_routes: HashMap<u64, NodeId>,
    pending_srcdoc: Option<(String,String)>,
    frame_allow: String,
    frame_name: String,
}

/// One `@font-face` download outcome (M6 Phase 3, Rec 12): the
/// URL it was fetched for (the dedup key) plus the bytes, or the
/// failure — a failed face is never fatal, the fallback font stays.
enum FontOutcome {
    Loaded {
        url: String,
        epoch: u64,
        /// Descriptor-carrying face (Stage 3): family/weight/
        /// style/unicode-range ride with the bytes.
        face: WebFontFaceInput,
    },
    Failed {
        url: String,
        epoch: u64,
    },
}

/// Build the layout-side face input from a CSS `@font-face`
/// block's descriptors (Stage 3).
fn web_font_input(
    face: &pluto_css::FontFace,
    local_name: Option<String>,
    bytes: Vec<u8>,
) -> WebFontFaceInput {
    WebFontFaceInput {
        family: face
            .family
            .clone()
            .unwrap_or_default()
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_string(),
        weight: face.weight_range(),
        style: match face.style_keyword() {
            "italic" => FontStyle::Italic,
            "oblique" => FontStyle::Oblique,
            _ => FontStyle::Normal,
        },
        unicode_range: face.unicode_ranges(),
        local_name,
        bytes,
    }
}

/// One late-stylesheet outcome (site-compat round; Record 154
/// adds failed sheets and failure reasons): a stylesheet that
/// timed out or failed during the load, re-fetched after commit,
/// with its `@import` chain — or the failure, with why. A sheet
/// that fails its retry is never fatal, but it is logged by URL
/// and reason (the page stays unstyled for it, and the log says
/// so) instead of vanishing silently.
enum StylesheetOutcome {
    Loaded {
        url: String,
        epoch: u64,
        sheets: HashMap<String, String>,
        /// `@import` targets that failed inside an otherwise
        /// loaded chain: `(url, reason)` each (Record 154).
        failures: Vec<(String, String)>,
    },
    Failed {
        url: String,
        epoch: u64,
        reason: String,
    },
}

/// One late async-script outcome (Record 157): an `async`
/// script whose fetch was still in flight at the end of the
/// parse, fetched after commit. Outcomes arrive in fetch
/// completion order, which is the arrival order async scripts
/// execute in. A genuine failure carries its reason for the
/// log — never a routine "skipping".
enum ScriptOutcome {
    Loaded {
        epoch: u64,
        node: NodeId,
        src: String,
        bytes: Vec<u8>,
        /// CSP strict-dynamic record: a dynamically inserted
        /// script (not a late async one) — no pending-list
        /// membership check, and a `load` event fires after
        /// execution.
        dynamic: bool,
    },
    Failed {
        epoch: u64,
        node: NodeId,
        src: String,
        reason: String,
        /// As `Loaded::dynamic`; an `error` event fires.
        dynamic: bool,
    },
}

impl TabState {
    /// The layout viewport in CSS px (record 141, M10 Rec 7):
    /// the physical viewport divided by the zoom factor. This is
    /// what the page sees — `window.innerWidth`, media queries,
    /// viewport units, image selection, and the layout tree's
    /// viewport are all CSS px; the display list scales back
    /// into device px at build time.
    fn css_viewport(&self) -> (f32, f32) {
        (self.viewport.0 / self.zoom, self.viewport.1 / self.zoom)
    }

    /// `window.devicePixelRatio`: page zoom x display scale,
    /// sanitized (both factors are clamped on the way in, so
    /// this is belt-and-braces).
    fn device_pixel_ratio(&self) -> f32 {
        let dpr = self.zoom * self.display_scale;
        if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 }
    }

    /// Record 151: whether this tab may produce frames right
    /// now — its tab is the shell's active one AND the window
    /// is visible. `tab_visible` is the per-tab signal
    /// (`SetTabVisible`, sent on tab switch); the JS realm's
    /// flag is the window signal (`SetVisible`, sent on window
    /// focus change) and defaults to visible when no realm
    /// exists yet. A background tab produces nothing until
    /// active again — the tick gate, the GIF advance, and the
    /// caret blink all read this one predicate.
    fn is_visible(&self) -> bool {
        self.tab_visible
            && self
                .tab_js
                .as_ref()
                .map(|js| js.is_visible())
                .unwrap_or(true)
    }

    fn new(
        layout_tx: std::sync::mpsc::Sender<LayoutJob>,
        fetch_handle: tokio::runtime::Handle,
        tab_id: u64,
        shared: &SharedLoader,
        broker: Option<Arc<crate::broker::BrokerHandle>>,
        events: tokio::sync::mpsc::Sender<RendererToBrowser>,
        scripting: bool,
        js_engine: TabEngineKind,
    ) -> Self {
        let errors = Rc::new(std::sync::Mutex::new(Vec::new()));
        let render_requested = Rc::new(Cell::new(false));
        let host = Rc::new(std::sync::Mutex::new(crate::js_host::BrowserDomHost::new(
            Arc::new(std::sync::Mutex::new(pluto_html::Dom::new())),
            layout_tx.clone(),
            page::DEFAULT_VIEWPORT,
            ElementState::default(),
            "",
            Rc::clone(&errors),
            Rc::clone(&render_requested),
            tab_id,
        )));
        let (exec_tx, exec_rx) = tokio::sync::mpsc::unbounded_channel();
        let (load_outcome_tx, load_outcome_rx) = tokio::sync::mpsc::unbounded_channel();
        let (image_request_tx, image_request_rx) = tokio::sync::mpsc::unbounded_channel();
        let (image_outcome_tx, image_outcome_rx) = tokio::sync::mpsc::unbounded_channel();
        let (media_outcome_tx, media_outcome_rx) = tokio::sync::mpsc::unbounded_channel();
        let (progress_tx, progress_rx) = tokio::sync::mpsc::unbounded_channel();
        let (font_outcome_tx, font_outcome_rx) = tokio::sync::mpsc::unbounded_channel();
        let (stylesheet_outcome_tx, stylesheet_outcome_rx) = tokio::sync::mpsc::unbounded_channel();
        let (script_outcome_tx, script_outcome_rx) = tokio::sync::mpsc::unbounded_channel();
        let (frame_event_tx, frame_event_rx) = tokio::sync::mpsc::unbounded_channel();
        // Stage 9 Rec 5: the tab's loader starts with the
        // persisted HSTS store + HTTPS-only preference/exceptions
        // from the browser profile (defaults when none exists).
        // Stage 11 Rec 5: the loader is built from the shared
        // handle (HSTS store, blocker, cookie jar, HTTP cache
        // shared; CSP, referrer, HTTPS-only, preflight cache,
        // caps/dedup stay per-tab) instead of a fresh private one.
        let loader = ResourceLoader::from_shared(shared);
        // Stage 13 Rec 11: broker mode fetches through the
        // browser-side broker, so this process owns no profile
        // state — no HSTS / cookie load, no temp sweep, no
        // persistence writes (the broker owns all of it).
        let fetch_source = match &broker {
            Some(handle) => crate::broker::FetchSource::Broker(Arc::clone(handle)),
            None => crate::broker::FetchSource::Direct(Arc::new(loader.clone())),
        };
        if broker.is_none() {
            // Stage 13 Rec 10c: `document.cookie` reads/writes
            // the shared jar through the host.
            host.lock().unwrap().set_cookie_jar(loader.cookie_jar());
            crate::security::load_into(&loader);
            // Stage 13 Rec 9: restore the persisted cookie jar
            // into the shared loader (session cookies were
            // stripped before the last save, so nothing stale
            // comes back), and sweep stale atomic-write temp
            // files from the profile dir.
            crate::cookies::load_into(&loader);
            if let Some(dir) = crate::security::profile_dir() {
                crate::atomic::sweep_stale_temps(&dir);
            }
        }
        // Stage 10 Rec 8: seed `:visited` from the persisted
        // history, so links to pages visited in a previous
        // session already match on the first layout pass — the
        // worker's set and the shell's history hold the same
        // URLs (fragment-stripped keys, as on commit).
        let visited_urls: HashSet<String> = crate::history::load_history()
            .iter()
            .map(|record| visited_key(&record.url).to_string())
            .collect();
        Self {
            tab_id,
            scripting,
            js_engine,
            layout_tx,
            loader,
            fetch_source,
            broker_handle: broker,
            fetch_handle,
            images: ImageStore::new(),
            last_display: None,
            last_submitted_display: None,
            last_submitted_hash: None,
            last_submit_skipped: false,
            identical_layout_acked: false,
            tab_visible: true,
            devtools_highlight: None,
            text_selection: None,
            devtools_overrides: HashMap::new(),
            cosmetic_selectors: Vec::new(),
            cosmetic_upward: Vec::new(),
            cosmetic_style_rules: Vec::new(),
            cosmetic_styles: HashMap::new(),
            scriptlets_run_epoch: None,
            cosmetic_doc_url: String::new(),
            cosmetic_hidden: HashSet::new(),
            cosmetic_doc_epoch: None,
            cosmetic_dom_revision: 0,
            last_title: String::new(),
            document_epoch: None,
            favicon_url: None,
            favicon_resource: None,
            image_request_tx,
            image_request_rx: Some(image_request_rx),
            image_outcome_tx,
            image_outcome_rx: Some(image_outcome_rx),
            media_outcome_tx,
            media_outcome_rx: Some(media_outcome_rx),
            media_dirty: false,
            resource_layout_pending: false,
            resource_layout_force_full: false,
            layout_coalescer: LayoutCoalescer::default(),
            last_media_sizes: HashMap::new(),
            progress_tx,
            progress_rx: Some(progress_rx),
            last_image_map: ImageMap::new(),
            last_canvas_announced: HashMap::new(),
            animation_visible: HashSet::new(),
            animation_geometry_pending: Vec::new(),
            last_animation_check_tick: 0,
            lazy_geometry_pending: Vec::new(),
            last_lazy_check_tick: 0,
            tab_js: None,
            host,
            fetch_backend: None,
            sw_bypass_backend: None,
            tab_backends: None,
            document: None,
            has_document: false,
            element_state: ElementState {
                scripting_enabled: scripting,
                ..ElementState::default()
            },
            visited_urls,
            scroll_offsets: HashMap::new(),
            hovered: Vec::new(),
            last_cursor_kind: CursorKind::Default,
            active_element: None,
            pointer_down_target: None,
            focused: None,
            window_focused: true,
            wheel_chain: Vec::new(),
            wheel_idle_ticks: 0,
            tick_count: 0,
            caret_blink_epoch: std::time::Instant::now(),
            caret_blink_on: true,
            last_heartbeat: std::time::Instant::now(),
            viewport: page::DEFAULT_VIEWPORT,
            zoom: 1.0,
            display_scale: 1.0,
            viewport_scroll: (0.0, 0.0),
            tab_started: std::time::Instant::now(),
            epoch: 0,
            nav_epoch: 0,
            nav_cancel: None,
            nav_replace: false,
            pending_download: None,
            next_download_id: 0,
            pending_popstate: None,
            staged_history_push: Vec::new(),
            staged_history_replace: Vec::new(),
            staged_history_traversal: Vec::new(),
            staged_scrolls: Vec::new(),
            staged_viewport_scroll: None,
            pending_same_document: None,
            staged_window_opens: Vec::new(),
            staged_window_closes: Vec::new(),
            staged_window_name: None,
            staged_cross_tab: Vec::new(),
            events,
            load_handle: None,
            exec_tx,
            exec_rx: Some(exec_rx),
            load_outcome_tx,
            load_outcome_rx: Some(load_outcome_rx),
            render_requested,
            frame_times: FrameTimeHistogram::new(),
            last_frame_log_total: 0,
            pending_fonts: Vec::new(),
            font_fetch_urls: HashSet::new(),
            font_inflight: 0,
            font_face_status: Vec::new(),
            font_outcome_tx,
            font_outcome_rx: Some(font_outcome_rx),
            stylesheet_outcome_tx,
            stylesheet_outcome_rx: Some(stylesheet_outcome_rx),
            script_outcome_tx,
            script_outcome_rx: Some(script_outcome_rx),
            late_script_cancel: None,
            theme: Theme::Light,
            frame_context: None, pending_frame_context: None,
            frame_sandbox: crate::frames::SandboxFlags::default(),
            document_origin: "null".to_string(), document_url: String::new(),
            frames: HashMap::new(), frame_event_tx, frame_event_rx: Some(frame_event_rx),
            next_frame_id: 1, next_frame_resource_id: 0x8000_0000,
            focused_frame: None, hover_frame: None,
            staged_parent_messages: Vec::new(), staged_top_navigations: Vec::new(),
            parent_nav_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            frame_download_routes: HashMap::new(), frame_websocket_routes: HashMap::new(), frame_open_routes: HashMap::new(),
            pending_srcdoc: None, frame_allow: String::new(), frame_name: String::new(),
        }
    }

    /// The frame-time histogram for this tab (Stage 10 Rec 7):
    /// p50/p95 per phase plus the sample count, for tests and
    /// the tick's periodic log line.
    // The tick logs via `summary()` on the field directly.
    #[allow(dead_code)]
    pub(crate) fn frame_times(&self) -> &FrameTimeHistogram {
        &self.frame_times
    }

    /// The live `TabJs`, creating it on the first navigation.
    fn tab_js(&mut self) -> &mut TabEngine {
        if self.tab_js.is_none() {
            let started = std::time::Instant::now();
            let (mut js, actual) =
                crate::js_host::new_tab_js(self.js_engine).expect("tab JS realm creates");
            eprintln!(
                "[pluto] tab {} JS engine: {} (selected {}, created in {:?})",
                self.tab_id,
                actual.name(),
                self.js_engine.name(),
                started.elapsed()
            );
            // Compat round 1: the fresh realm's viewport must be
            // the worker's CURRENT viewport, not the 1024×768
            // default — the window is usually a real size by the
            // first navigation (and `TabJs::navigate` carries the
            // shared cell over, so later navigations keep it).
            let css = self.css_viewport();
            js.set_viewport(css.0, css.1);
            // devicePixelRatio = zoom x display scale.
            js.set_device_pixel_ratio(self.device_pixel_ratio());
            js.set_dom_host_send(Box::new(crate::js_host::SharedHost(Rc::clone(&self.host))));
            let backend = std::sync::Arc::new(crate::js_host::PlutoFetchBackend::new(
                self.fetch_source.clone(),
                self.fetch_handle.clone(),
                "",
                self.tab_id,
            ));
            js.set_fetch_backend(
                std::sync::Arc::clone(&backend) as std::sync::Arc<dyn pluto_js::FetchBackend>
            );
            // Record 166: service workers. The bypass backend
            // carries registration/update/cache-add/worker
            // fetches past fetch-event interception; the
            // manager gets the profile backend + this tab as a
            // client.
            let bypass = std::sync::Arc::new(crate::js_host::PlutoFetchBackend::new_bypass_sw(
                self.fetch_source.clone(),
                self.fetch_handle.clone(),
                "",
                self.tab_id,
            ));
            js.set_sw_bypass_backend(
                std::sync::Arc::clone(&bypass) as std::sync::Arc<dyn pluto_js::FetchBackend>
            );
            js.set_sw_client(self.tab_id);
            {
                use pluto_js::bindings::service_worker::SwManager;
                let manager = SwManager::global();
                manager.set_backend(std::sync::Arc::new(
                    crate::service_worker::ProfileSwBackend::new(),
                ));
                manager
                    .set_fetch_backend(std::sync::Arc::clone(&bypass)
                        as std::sync::Arc<dyn pluto_js::FetchBackend>);
                // tok-js tabs run service workers as child
                // processes (spawned via the per-tab helper
                // in production, directly headless); QuickJS
                // tabs keep the worker thread. Keyed on the
                // engine actually created, so a tok-js
                // fallback realm keeps QuickJS SWs.
                #[cfg(feature = "tok-js")]
                manager.set_worker_engine(if actual == TabEngineKind::TokJs {
                    pluto_js::bindings::service_worker::SwWorkerEngine::Tok
                } else {
                    pluto_js::bindings::service_worker::SwWorkerEngine::Quick
                });
            }
            // Record 169: IndexedDB profile backend, shared
            // by page/worker/service-worker realms through
            // the process-global slot.
            pluto_js::bindings::indexed_db::set_global_backend(std::sync::Arc::new(
                crate::indexed_db::ProfileIdbBackend::new(),
            ));
            // Round R16: OPFS profile backend
            // (`<profile>/opfs/`), same discipline.
            pluto_js::bindings::opfs::set_global_backend(std::sync::Arc::new(
                crate::indexed_db::ProfileIdbBackend::new_opfs(),
            ));
            self.sw_bypass_backend = Some(bypass);
            // Stage 16 Phase 3 (Rec 11): the `WebSocket` backend —
            // the realm's sockets open through the shell, never
            // from this process.
            js.set_websocket_backend(std::sync::Arc::new(
                crate::js_host::PlutoWebSocketBackend::new(
                    self.events.clone(),
                    self.fetch_handle.clone(),
                ),
            )
                as std::sync::Arc<dyn pluto_js::bindings::websocket::WebSocketBackend>);
            // Stage 9 Rec 4/11: attach the profile-backed
            // storage + permissions backends (created once per
            // tab; `TabJs::navigate` re-attaches them to the
            // fresh realm on every navigation).
            let backends = crate::js_host::new_tab_backends();
            // Tag this tab's mutations for the cross-tab `storage`
            // event fan-out (Stage 13 Rec 10d).
            backends.storage.set_tab_id(self.tab_id);
            js.set_storage_backend(std::sync::Arc::clone(&backends.storage)
                as std::sync::Arc<dyn pluto_js::bindings::storage::StorageBackend>);
            js.set_permissions_backend(std::sync::Arc::clone(&backends.permissions)
                as std::sync::Arc<dyn pluto_js::bindings::permissions::PermissionsBackend>);
            self.tab_backends = Some(backends);
            self.fetch_backend = Some(backend);
            self.tab_js = Some(js);
        }
        self.tab_js.as_mut().unwrap()
    }
}

/// The tab thread: owns the `TabJs` + loader for the tab's
/// lifetime. It runs ONE `block_on` over an async main loop
/// (`tab_main`) on a current-thread runtime inside a `LocalSet`:
/// the load tasks are `spawn_local` (they hold `Rc` parser/host
/// handles, so they are `!Send` and cannot use `spawn`), and the
/// main loop stays live while a load runs — a second navigation
/// cancels the first mid-flight (token + `JoinHandle::abort`),
/// which the old inline-`block_on` load could not do (the command
/// loop was blocked inside the load until it finished).
fn tab_thread_main(
    commands: tokio::sync::mpsc::Receiver<BrowserToRenderer>,
    events: tokio::sync::mpsc::Sender<RendererToBrowser>,
    layout_tx: std::sync::mpsc::Sender<LayoutJob>,
    tab_id: u64,
    shared: SharedLoader,
    broker: bool,
    scripting: bool,
    js_engine: TabEngineKind,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tab thread runtime builds");
    runtime.block_on(async {
        tokio::task::LocalSet::new()
            .run_until(tab_main(
                commands, events, layout_tx, tab_id, shared, broker, scripting, js_engine,
            ))
            .await;
    });
}

/// The tab thread's main loop: a `select!` over the frame tick
/// (~60 Hz rendering cadence — see the module docs, no shell vsync
/// exists), shell commands, script-execution requests from load
/// tasks, and load outcomes. Everything here runs on the tab
/// thread, so `TabJs` entry is always on its owning thread.
async fn tab_main(
    mut commands: tokio::sync::mpsc::Receiver<BrowserToRenderer>,
    events: tokio::sync::mpsc::Sender<RendererToBrowser>,
    layout_tx: std::sync::mpsc::Sender<LayoutJob>,
    tab_id: u64,
    shared: SharedLoader,
    broker: bool,
    scripting: bool,
    js_engine: TabEngineKind,
) {
    // Stage 13 Rec 11: the out-of-process child fetches through
    // the browser-side broker (no sockets in this process); the
    // in-process worker keeps its direct loader.
    let broker_handle = if broker {
        Some(crate::broker::BrokerHandle::new(events.clone()))
    } else {
        None
    };
    let mut state = TabState::new(
        layout_tx,
        tokio::runtime::Handle::current(),
        tab_id,
        &shared,
        broker_handle,
        events.clone(),
        scripting,
        js_engine,
    );
    // Stage 9 Rec 12: refresh the tracker lists in the
    // background (EasyList + EasyPrivacy, fetched by default).
    // The refresh works on its own copy — loaded from the
    // profile dir — and swaps it in at the end, so page loads
    // never wait on it and never see an empty blocker
    // mid-refresh; it is freshness-gated (~4 h), so only the
    // first tab in the window actually fetches. Skipped in
    // broker mode (Stage 13 Rec 11): the broker owns the
    // blocker, and this process must not write the profile.
    if state.broker_handle.is_none() {
        let blocker = state.loader.blocker();
        tokio::task::spawn(async move {
            let Some(dir) = pluto_net::blocker::profile_list_dir() else {
                return;
            };
            let mut fresh = pluto_net::blocker::Blocker::load_from_dir(&dir);
            fresh.refresh(&dir).await;
            *blocker.lock().unwrap() = fresh;
        });
    }
    // The receivers are taken out of the state so the `select!`
    // arms can hold them without borrowing `state` — the arm bodies
    // borrow it mutably, and `select!` builds all arm futures up
    // front.
    let mut exec_rx = state.exec_rx.take().expect("exec receiver present");
    let mut load_outcome_rx = state
        .load_outcome_rx
        .take()
        .expect("load outcome receiver present");
    let mut image_request_rx = state
        .image_request_rx
        .take()
        .expect("image request receiver present");
    let mut image_outcome_rx = state
        .image_outcome_rx
        .take()
        .expect("image outcome receiver present");
    let mut media_outcome_rx = state
        .media_outcome_rx
        .take()
        .expect("media outcome receiver present");
    let mut progress_rx = state.progress_rx.take().expect("progress receiver present");
    let mut font_outcome_rx = state
        .font_outcome_rx
        .take()
        .expect("font outcome receiver present");
    let mut stylesheet_outcome_rx = state
        .stylesheet_outcome_rx
        .take()
        .expect("stylesheet outcome receiver present");
    let mut script_outcome_rx = state
        .script_outcome_rx
        .take()
        .expect("script outcome receiver present");
    let mut frame_event_rx = state.frame_event_rx.take().expect("frame event receiver present");
    let mut tick = tokio::time::interval(TAB_TICK);
    // `finish_page` blocks this loop for up to a second driving
    // the JS loop after a parse; a Burst interval would then fire
    // dozens of catch-up ticks before the next command is read.
    // Delay skips the backlog instead.
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {
                // Stage 10 Rec 7: the frame clock starts here —
                // the tick-to-submit time is tick start (before
                // the JS drive) to the submit that the dirty
                // relayout performs, so the histogram measures
                // the whole frame, not just the layout half.
                let tick_started = std::time::Instant::now();
                state.tick_count += 1;
                // Stage 13 Rec 12b: heartbeat for the bridge
                // watchdog — best-effort (a full event channel
                // means the bridge is gone; the tick continues).
                if state.last_heartbeat.elapsed() >= HEARTBEAT_INTERVAL {
                    state.last_heartbeat = std::time::Instant::now();
                    let _ = events.try_send(RendererToBrowser::Heartbeat);
                }
                // Wheel gesture expiry (Stage 8 Rec 9): no wheel
                // for ~200 ms (~12 ticks) ends the gesture — the
                // chain is forgotten, so the next wheel re-picks
                // its containers under the cursor.
                if !state.wheel_chain.is_empty() {
                    state.wheel_idle_ticks += 1;
                    if state.wheel_idle_ticks > 12 {
                        state.wheel_chain.clear();
                        state.wheel_idle_ticks = 0;
                    }
                }
                drive_js(&mut state);
                // Stage 17 (M9 stages 1–2): the console drain —
                // once per tick, after the JS drive, forward only
                // the lines captured since the last tick (the
                // take, not a clone — see
                // `TabJs::take_console_lines`). Best-effort like
                // the heartbeat: a full event channel means the
                // bridge is gone, and the tick continues. The
                // drain runs always, whether DevTools is open or
                // not, so lines logged before it opens are still
                // there when it opens (the shell caps its per-tab
                // buffer).
                drain_console_lines(&mut state, &events);
                // Record 166: emit a title change even when no
                // frame follows it. The submit path compares
                // the title captured at layout start, and a
                // `document.title` set while that layout was in
                // flight had its dirty bits cleared by the
                // layout's `clear_dirty` — the new title never
                // reached the shell until some unrelated
                // mutation forced another frame (service-worker
                // offline pages setting their title from an
                // async fetch hit this reliably; SPA title
                // updates hit it too). The epoch guard matches
                // the submit path's: never read the previous
                // page's title during a navigation.
                if state.document_epoch == Some(state.nav_epoch) {
                    let title = state
                        .host
                        .lock()
                        .unwrap()
                        .title()
                        .unwrap_or_default();
                    if title != state.last_title {
                        state.last_title = title.clone();
                        let _ = emit_tab(
                            &events,
                            RendererToBrowser::TitleChanged {
                                title,
                                epoch: state.nav_epoch,
                            },
                        )
                        .await;
                    }
                }
                // Record 124 (M10 Rec 2): violations the tab
                // thread recorded itself (a blocked inline
                // script, a refused `data:` script) — forward
                // them BEFORE the drain below, so they flow
                // through the same sink: into this loader
                // in-process (the drain picks them up in this
                // same tick), or to the shell as
                // `RendererToBrowser::CspViolation` in broker mode
                // (the shell records them into the broker's
                // scheduler).
                let host_violations = state
                    .host
                    .lock()
                    .unwrap()
                    .take_pending_csp_violations();
                if !host_violations.is_empty() {
                    if state.broker_handle.is_none() {
                        for violation in host_violations {
                            state.loader.record_csp_violation(state.tab_id, violation);
                        }
                    } else {
                        for violation in host_violations {
                            let _ = events.try_send(RendererToBrowser::CspViolation {
                                report: violation.to_report(),
                            });
                        }
                    }
                }
                // M10 Rec 1: CSP violations — in-process mode
                // only. The tab thread owns the fetch here (no
                // broker), so its own loader recorded the
                // violations; drain them into the same
                // `ConsoleLines` shape the shell stores. In
                // broker mode the shell drains the broker's
                // loader instead (its `RendererEvent` arm), so
                // this stays skipped there — the two drains never
                // double-report. Nothing is sent when nothing was
                // recorded since the last tick.
                if state.broker_handle.is_none() {
                    let violations = state.loader.drain_csp_violations();
                    if !violations.is_empty() {
                        // Record 124: each violation also fires
                        // a `SecurityPolicyViolationEvent` on the
                        // document (in-process; in broker mode
                        // the shell sends
                        // `BrowserToRenderer::CspViolation` for
                        // the same purpose).
                        if let Some(doc) = state.host.lock().unwrap().document_node()
                            && let Some(js) = state.tab_js.as_mut()
                        {
                            for (_, violation) in &violations {
                                js.dispatch_security_policy_violation(
                                    doc,
                                    violation.clone(),
                                );
                            }
                        }
                        let lines = violations
                            .into_iter()
                            .map(|(_, violation)| violation.console_line())
                            .collect();
                        let _ = events.try_send(RendererToBrowser::ConsoleLines { lines });
                    }
                }
                // Stage 12 Rec 7: a script may have asked for a
                // navigation (`location.assign` / `reload`) or an
                // image load (`Image().src` / `<img>` src) — the
                // host only recorded the request, so the tab
                // thread acts on it here, once per tick.
                drain_host_requests(&mut state);
                drain_host_requests_async(&mut state, &events).await;
                // Stage 11 Rec 11: advance due animations (the
                // visible set is refreshed by a `Geometry` job
                // every ~30 ticks — see below) and re-submit the
                // cached display list with the fresh frame pixels:
                // no layout is involved, and the rate is capped by
                // the decoded per-frame delays plus the tick.
                // Replies to pending visibility checks are polled
                // first, so a just-measured node animates (or
                // pauses) on this tick, not the next check.
                // Record 151 (display-list flood): a background
                // tab does none of this — its GIF frames advance
                // nobody's pixels (the shell never draws it) and
                // the re-submit is the flood itself (the cached
                // list, byte-identical, at the GIF's frame rate).
                // The frames resume on the first visible tick:
                // `next_due` is left in the past, so the advance
                // fires at once. The `submit_if_changed` below is
                // the second line of defence — even a visible tab
                // never re-sends an identical list.
                poll_animation_geometry(&mut state);
                if state.tick_count - state.last_animation_check_tick >= 30 {
                    state.last_animation_check_tick = state.tick_count;
                    check_animation_visibility(&mut state);
                }
                // Record 103: poll the pending lazy-image geometry
                // replies every tick (same as the animation
                // replies above), and re-check for new lazy
                // images on the same ~30-tick cadence — the
                // backstop for images that appear without a
                // relayout or a scroll.
                poll_lazy_geometry(&mut state);
                if state.tick_count - state.last_lazy_check_tick >= 30 {
                    state.last_lazy_check_tick = state.tick_count;
                    check_lazy_images(&mut state);
                }
                let now = std::time::Instant::now();
                let advanced = if state.is_visible() {
                    state
                        .images
                        .advance_animations(now, &state.animation_visible)
                } else {
                    Vec::new()
                };
                if !advanced.is_empty()
                    && let Some(display) = state.last_display.clone()
                {
                    // Fresh pixels for the advanced ids travel
                    // in their own `ResourceReady` frames (same
                    // ids, new pixels — the shell overwrites its
                    // table entries), then the cached list
                    // re-submits: the ids it names are unchanged.
                    let mut sent = true;
                    for id in advanced {
                        if let Some(resource) = state.images.cache.get(id).cloned() {
                            let fits = match &resource {
                                Resource::Image { rgba, .. } => {
                                    ImageStore::resource_fits_frame(rgba.len())
                                }
                            };
                            if !fits {
                                continue;
                            }
                            sent = emit_tab(
                                &events,
                                RendererToBrowser::ResourceReady {
                                    epoch: state.nav_epoch,
                                    resource_id: id,
                                    resource,
                                },
                            )
                            .await;
                            if !sent {
                                break;
                            }
                        }
                    }
                    if sent {
                        submit_if_changed(&mut state, &events, display).await;
                    }
                }
                // M6 Phase 3 (Rec 11): advance the CSS/WAAPI
                // engine from the monotonic clock (never by
                // counting ticks — 16 ms != 16.67 ms). Changed
                // values mark the frame dirty, so the layout below
                // applies them as overrides; finished events
                // dispatch into the realm.
                advance_animations(&mut state, tick_started);
                // Stage 13 Rec 4: caret blink — when the ~530 ms
                // phase flips with a focused text control, re-submit
                // the cached (caret-free) display list with fresh
                // caret items: no layout, just a new submit.
                // Record 151: only while this tab is visible — a
                // background tab's caret blinks for nobody, and
                // the re-submit is part of the flood.
                if state.is_visible() && state.focused.is_some() {
                    let phase = caret_blink_on(&state);
                    if phase != state.caret_blink_on {
                        state.caret_blink_on = phase;
                        if let Some(display) = state.last_display.clone() {
                            let display = with_caret(&mut state, display).await;
                            submit_if_changed(&mut state, &events, display).await;
                        }
                    }
                }
                // Stage 16 (M8 Phase 2, Rec 4/6): advance the
                // media sessions — decode ahead, present due
                // frames on the audio clock, fire drained events
                // — and send presented frames to the shell. A
                // size/liveness change marks the media map dirty
                // (layout re-runs below); a plain frame never does
                // (the shell re-uploads the texture, no layout).
                drive_media(&mut state, &events).await;
                // Dirty-bit flow (Rec 7): a JS mutation sets the
                // host's render flag / dirty bits and returns
                // immediately (no layout); the frame tick re-lays
                // out and submits — with the ResizeObserver step
                // (Rec 8) running inside `relayout_and_submit`,
                // after layout and before the display list is
                // built. Stage 8 Rec 1: a hidden tab
                // skips the relayout — the dirty flags stay set,
                // so the first visible tick re-lays out and
                // submits. A tab with no JS realm yet counts as
                // visible (the first layout must still happen).
                let visible = state.is_visible();
                // Record 153 (perf Fix 2): split dirty into
                // urgent (JS mutation / animation / input — lays
                // out this tick, never waits) and resource-only
                // (decoded images, media metadata, landed fonts,
                // late stylesheets — coalesced to at most one
                // relayout per `RESOURCE_LAYOUT_COALESCE`
                // window). An urgent layout flushes pending
                // resources with it, so resource work never
                // starves; a deferred resource batch keeps its
                // dirty flags set and lays out once when the
                // window ends, carrying every arrival since.
                // Record 176: keep `document.fonts` current —
                // this tick may be the one after the layout
                // that applied the landed faces.
                publish_fonts_state(&state);
                let urgent_dirty = state.render_requested.get()
                    || state.host.lock().unwrap().dom_is_dirty();
                let resource_dirty = state.images.images_dirty
                    || state.media_dirty
                    || state.resource_layout_pending;
                let dirty = urgent_dirty || resource_dirty;
                let layout_due = urgent_dirty
                    || (resource_dirty
                        && state
                            .layout_coalescer
                            .resource_due(std::time::Instant::now()));
                if visible && dirty && layout_due {
                    state.render_requested.set(false);
                    if state.resource_layout_force_full {
                        // Record 153: a late-stylesheet batch is
                        // in the pending work — rebuild in full
                        // once for the whole batch (a sheet
                        // change marks no DOM nodes dirty, so
                        // the incremental path would no-op and
                        // the restyle would never land).
                        let mut document =
                            state.host.lock().unwrap().current_document();
                        if let Some(old) = &state.document {
                            document.inherit_sheet_cache(old);
                        }
                        state.document = Some(document.clone());
                        layout_and_submit(
                            &mut state,
                            &events,
                            Some(document),
                            false,
                            tick_started,
                        )
                        .await;
                    } else {
                        relayout_and_submit(&mut state, &events, tick_started).await;
                    }
                    // Record 103: a fresh layout may have put a
                    // lazy image near the viewport (first paint,
                    // DOM mutation, resize) — check now, don't
                    // wait for the 30-tick backstop.
                    check_lazy_images(&mut state);
                } else if visible && dirty {
                    // Inside the coalesce window: the flags stay
                    // set, the batch keeps accumulating, and a
                    // later tick lays it out once.
                    state.layout_coalescer.coalesced_ticks += 1;
                } else if !visible && dirty {
                    // Perf (Stage 8 Rec 5): a hidden tab that
                    // would have re-laid out counts the skip.
                    if let Ok(mut counters) = perf::global().lock() {
                        counters.frames_hidden_skipped += 1;
                    }
                }
                // Stage 10 Rec 7: one frame-time summary line
                // every ~10 s (600 ticks at 16 ms), and only
                // when new frames landed since the last line —
                // never per tick, never on idle ticks. The
                // line is the shell-visible surface for the
                // histogram (stderr, like the perf summary).
                if state.tick_count.is_multiple_of(600)
                    && state.frame_times.total_recorded() > state.last_frame_log_total
                {
                    state.last_frame_log_total = state.frame_times.total_recorded();
                    eprintln!("[pluto frame-time] {}", state.frame_times.summary());
                }
            }
            cmd = commands.recv() => {
                let Some(cmd) = cmd else { break };
                if !handle_command(&mut state, &events, cmd, &mut commands).await {
                    break;
                }
            }
            msg = exec_rx.recv() => {
                let Some(msg) = msg else { break };
                handle_exec(&mut state, msg);
            }
            outcome = load_outcome_rx.recv() => {
                let Some(outcome) = outcome else { break };
                // A final outcome for the CURRENT navigation
                // settles loading (DidCommit / LoadFailed /
                // DownloadOffered clear the shell's progress).
                // Progress rides its own unbounded channel, so
                // chunk reports queued while this thread was
                // busy can still be sitting in `progress_rx` —
                // forwarded after the commit, they resurrect
                // "Loading… N bytes" on a loaded page (the
                // stuck bottom-left overlay, on-box 2026-12-20;
                // only the shell's 10 s stale-progress settle
                // eventually cleared it). The load task sends
                // every progress report before its outcome, and
                // no new navigation can start while this loop
                // is inside `handle_nav_outcome`, so draining
                // after a current-epoch final outcome drops
                // exactly the stale reports. A Partial keeps
                // loading; a stale-epoch outcome must not eat
                // the live navigation's progress.
                let settles_loading = !matches!(outcome, LoadOutcome::Partial { .. })
                    && match &outcome {
                        LoadOutcome::Loaded { epoch, .. }
                        | LoadOutcome::Partial { epoch, .. }
                        | LoadOutcome::Download { epoch, .. }
                        | LoadOutcome::Failed { epoch, .. } => *epoch == state.nav_epoch,
                    };
                handle_nav_outcome(&mut state, &events, outcome).await;
                if settles_loading {
                    while progress_rx.try_recv().is_ok() {}
                }
            }
            req = image_request_rx.recv() => {
                let Some(req) = req else { break };
                handle_image_request(&mut state, req);
            }
            outcome = image_outcome_rx.recv() => {
                let Some(outcome) = outcome else { break };
                handle_image_outcome(&mut state, &events, outcome).await;
            }
            outcome = media_outcome_rx.recv() => {
                let Some(outcome) = outcome else { break };
                handle_media_outcome(&mut state, outcome);
            }
            outcome = font_outcome_rx.recv() => {
                let Some(outcome) = outcome else { break };
                handle_font_outcome(&mut state, outcome);
            }
            outcome = stylesheet_outcome_rx.recv() => {
                let Some(outcome) = outcome else { break };
                handle_stylesheet_outcome(&mut state, &events, outcome).await;
            }
            outcome = script_outcome_rx.recv() => {
                let Some(outcome) = outcome else { break };
                handle_script_outcome(&mut state, outcome);
            }
            frame_event = frame_event_rx.recv() => {
                let Some(frame_event) = frame_event else { break };
                handle_frame_event(&mut state, &events, frame_event).await;
            }
            progress = progress_rx.recv() => {
                let Some((epoch, received, total)) = progress else { break };
                // Stage 11 Rec 9: document-load progress to the
                // shell's progress bar (indeterminate when the
                // server sent no Content-Length).
                if !emit_tab(
                    &events,
                    RendererToBrowser::LoadProgress { epoch, received, total },
                )
                .await
                {
                    break;
                }
            }
        }
    }
    kill_all_frames(&mut state);
    // Stage 9 Rec 4/11: the tab thread is ending (tab close /
    // shutdown) — persist the tab's storage + permissions
    // backends to the profile.
    if let Some(backends) = state.tab_backends.take() {
        crate::js_host::save_tab_backends(&backends);
    }
    // Stage 13 Rec 11: in broker mode the broker owns the jar.
    if state.broker_handle.is_none() {
        crate::cookies::save_from(&state.loader);
    }
}

/// Handle one shell command. Returns false when the loop should
/// stop (`Shutdown`). Pointer moves are coalesced before handling:
/// only the latest position per frame reaches the worker (Stage 8
/// Rec 9) — a drag can queue dozens of moves between ticks, and
/// only the last one matters for hover. Non-move commands found
/// while draining are handled in order — but never ahead of the
/// moves queued before them: a release handled before the drag
/// moves that precede it would clear a text selection the drag
/// was still forming (and could click a link the user was
/// dragging across, since the release would see a
/// still-collapsed selection). So each drained non-move command
/// is preceded by the coalesced move queued before it.
async fn handle_command(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    cmd: BrowserToRenderer,
    commands: &mut tokio::sync::mpsc::Receiver<BrowserToRenderer>,
) -> bool {
    let BrowserToRenderer::InputEvent(
        ev @ InputEvent::Pointer {
            kind: PointerKind::Move,
            ..
        },
    ) = cmd
    else {
        return handle_single_command(state, events, cmd).await;
    };
    let mut latest: Option<BrowserToRenderer> = Some(BrowserToRenderer::InputEvent(ev));
    loop {
        match commands.try_recv() {
            Ok(
                other @ BrowserToRenderer::InputEvent(InputEvent::Pointer {
                    kind: PointerKind::Move,
                    ..
                }),
            ) => latest = Some(other),
            Ok(other) => {
                // A non-move command queued after moves must not
                // jump ahead of them: handle the coalesced move
                // first, then the command, in queue order.
                if let Some(mv) = latest.take()
                    && !handle_single_command(state, events, mv).await
                {
                    return false;
                }
                if !handle_single_command(state, events, other).await {
                    return false;
                }
            }
            Err(_) => break,
        }
    }
    match latest.take() {
        Some(mv) => handle_single_command(state, events, mv).await,
        None => true,
    }
}

/// Handle one shell command that is not a coalescible pointer
/// move. Returns false when the loop should stop (`Shutdown`).
async fn handle_single_command(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    cmd: BrowserToRenderer,
) -> bool {
    match cmd {
        BrowserToRenderer::Shutdown => return false,
        BrowserToRenderer::CommitNavigation {
            url,
            state_json,
            traversal,
            scroll,
            no_referrer,
        } => {
            // Stage 16 Phase 3, Rec 8 (finisher): a traversal
            // restores the entry's `history.state` and scroll and
            // fires `popstate` after the commit; a plain navigation
            // carries `None` / `false` / `(0.0, 0.0)`.
            start_navigation_with_body(
                state,
                url,
                None,
                false,
                state_json,
                traversal,
                scroll,
                no_referrer,
            );
        }
        BrowserToRenderer::Resize { width, height } => {
            resize(state, events, width, height).await;
        }
        BrowserToRenderer::SetZoom { factor, epoch } => {
            // Record 141 (M10 Rec 7): a stale epoch is ignored
            // outright, like the find channel — a zoom for an old
            // document must not land on the new one. The shell
            // re-applies the tab's zoom after `DidCommit`, so a
            // zoom dropped mid-navigation still lands at commit.
            if epoch == state.nav_epoch {
                set_zoom(state, events, factor).await;
            }
        }
        BrowserToRenderer::SetDisplayScale { scale } => {
            // Display scale is a window property, not a
            // document one: no epoch gate, survives navigation.
            set_display_scale(state, events, scale).await;
        }
        BrowserToRenderer::SetVisible { visible } => {
            // Stage 8 Rec 1: the shell forwards window
            // visibility. A hidden tab keeps its JS
            // timers running (drive_js still runs each
            // tick — a timer fires while hidden) but
            // produces no frames and no display lists
            // until visible again: the tick gate below
            // skips relayout. No realm is created just to
            // record this — a tab with no JS yet is visible
            // by default.
            if let Some(js) = state.tab_js.as_mut() { js.set_visible(visible); }
            forward_to_frames(state, BrowserToRenderer::SetVisible { visible });
        }
        BrowserToRenderer::SetTabVisible { visible } => {
            // Record 151 (display-list flood): the shell
            // forwards per-tab visibility — this tab is or
            // is not the active one. Distinct from
            // `SetVisible` above, which is WINDOW
            // visibility. Recorded on the worker state
            // itself (never just the realm), so a tab
            // backgrounded before its realm exists is
            // still hidden when the realm arrives. The
            // tick reads it through `is_visible` — a
            // background tab produces no frames and no
            // display lists until active again.
            state.tab_visible = visible;
            forward_to_frames(state, BrowserToRenderer::SetTabVisible { visible });
        }
        BrowserToRenderer::SetViewportScroll { x, y } => {
            // Record 161 (scrollbar drag): the host moved the
            // visible offset itself; mirror it here (clamped
            // to the page maximum, like a JS-staged viewport
            // scroll) so fixed/sticky layout, `window.scrollY`
            // and scroll events agree. No `ScrollViewport`
            // echo — the host already moved, an echo would
            // scroll it twice.
            let (max_x, max_y) = page_max_scroll(state).await;
            let clamped = (x.clamp(0.0, max_x), y.clamp(0.0, max_y));
            if clamped != state.viewport_scroll {
                state.viewport_scroll = clamped;
                let _ = apply_viewport_scroll(state, events).await;
            }
        }
        BrowserToRenderer::SetFocused { focused } => {
            // Stage 8 Rec 9: the shell forwards window focus
            // alongside visibility. The shell also filters keys
            // to uncaptured ones only, so this is the
            // worker-side half: keyboard input is acted on only
            // while focused.
            state.window_focused = focused;
            forward_to_frames(state, BrowserToRenderer::SetFocused { focused });
        }
        BrowserToRenderer::SetTheme { dark } => {
            // M6 Phase 3 (Rec 12): the OS / desktop theme
            // changed — restyle against the new theme (the actor
            // force-rebuilds on a theme change; never a refetch).
            // A tab with no document yet just records it; the
            // first layout uses it.
            state.theme = if dark { Theme::Dark } else { Theme::Light };
            forward_to_frames(state, BrowserToRenderer::SetTheme { dark });
            if state.has_document {
                state.render_requested.set(true);
            }
        }
        BrowserToRenderer::ResourceEvent(event) => {
            // Stage 13 Rec 11: the broker streams fetch events
            // back to the renderer — deliver to the waiting
            // fetch by request id. No handle (in-process) means
            // a stray event; ignore it.
            if let Some(handle) = &state.broker_handle {
                handle.deliver(event).await;
            } else {
                eprintln!("[pluto] ignoring ResourceEvent from shell: {event:?}");
            }
        }
        BrowserToRenderer::HistorySync { length, index } => {
            // Stage 16 Phase 3, Rec 8 (finisher): the shell is
            // authoritative for session-history length / index —
            // mirror it into the realm, correcting the optimistic
            // `pushState` / `replaceState` bookkeeping.
            if let Some(js) = state.tab_js.as_mut() {
                js.set_history_length(length, index);
            }
        }
        BrowserToRenderer::WebSocketEvent { socket_id, event } => {
            if route_frame_websocket_event(state, socket_id, &event) { return true; }
            // Stage 16 Phase 3, Rec 11 (finisher): a broker-pump
            // event for one socket — convert to the tab's
            // `WsEvent` (the `socket_id` rides in both, so the
            // tab routes it to the right `WebSocket` object) and
            // deliver it on the JS loop.
            use pluto_js::bindings::websocket::WsEvent;
            let ws_event = match event {
                pluto_ipc::WebSocketEvent::Opened { protocol, .. } => WsEvent::Opened {
                    id: socket_id,
                    protocol,
                },
                pluto_ipc::WebSocketEvent::Message {
                    data, is_binary, ..
                } => WsEvent::Message {
                    id: socket_id,
                    data,
                    is_binary,
                },
                pluto_ipc::WebSocketEvent::Closed {
                    code,
                    reason,
                    clean,
                    ..
                } => WsEvent::Closed {
                    id: socket_id,
                    code,
                    reason,
                    clean,
                },
                pluto_ipc::WebSocketEvent::Error { message, .. } => WsEvent::Error {
                    id: socket_id,
                    message,
                },
            };
            if let Some(js) = state.tab_js.as_mut() {
                js.deliver_ws_event(ws_event);
            }
        }
        BrowserToRenderer::DownloadAccepted { download_id } => {
            if route_frame_download(state, download_id, true) { return true; }
            // Record 138 (M10 Rec 4): the user saved the offered
            // download — stream the pending body to the shell in
            // `DOWNLOAD_IPC_CHUNK_BYTES` pieces, then the end
            // marker. The shell writes each chunk through
            // `DownloadSink` and finalises on the end marker.
            // An unknown id means the offer is gone (a new
            // navigation dropped it, or a superseding offer
            // replaced it) — answer `DownloadGone` so the shell
            // fails the record instead of waiting on a stream
            // that will never come. (The check reads first: a
            // stale accept must never drop a live pending
            // download for another id.) A send that fails means
            // the shell is gone; the rest of the chunks are
            // dropped with it, and the tab loop carries on.
            if !state
                .pending_download
                .as_ref()
                .is_some_and(|p| p.download_id == download_id)
            {
                let _ = emit_tab(events, RendererToBrowser::DownloadGone { download_id }).await;
                return true;
            }
            let pending = state
                .pending_download
                .take()
                .expect("pending download checked above");
            eprintln!(
                "[pluto-worker] download accepted id={download_id} file={} bytes={}",
                pending.prompt.filename,
                pending.body.len()
            );
            let mut sent = true;
            for chunk in pending.body.chunks(pluto_ipc::DOWNLOAD_IPC_CHUNK_BYTES) {
                if !emit_tab(
                    events,
                    RendererToBrowser::DownloadChunk {
                        download_id,
                        bytes: chunk.to_vec(),
                    },
                )
                .await
                {
                    sent = false;
                    break;
                }
            }
            if sent {
                let _ =
                    emit_tab(events, RendererToBrowser::DownloadStreamEnd { download_id }).await;
            }
        }
        BrowserToRenderer::DownloadCancelled { download_id } => {
            if route_frame_download(state, download_id, false) { return true; }
            // Record 138 (M10 Rec 4): the user cancelled the
            // offered download (or the tab navigated away while
            // the prompt was open) — drop the pending body.
            // Nothing was written; an unknown id is ignored
            // (the offer already streamed, or never existed).
            if state
                .pending_download
                .as_ref()
                .is_some_and(|p| p.download_id == download_id)
            {
                state.pending_download = None;
            }
        }
        BrowserToRenderer::DevToolsEval { source } => {
            // Stage 17 (M9 stages 1–2 — the DevTools REPL):
            // evaluate on the tab thread, with page privileges
            // only — exactly like a script the page itself ran —
            // and answer with the result formatted to a string
            // (`eval_to_string` renders it while the value is
            // still live in the realm; a live JS value never
            // crosses threads). A throw answers with the formatted
            // exception. No realm yet (no page loaded) still gets
            // an answer, so the panel never waits forever.
            let result = match state.tab_js.as_mut() {
                Some(js) => js.eval_to_string(&source).unwrap_or_else(|e| e),
                // Record 171: a no-JS view has no realm to eval
                // in, ever — say so, don't claim no page loaded.
                None if !state.scripting => {
                    "JavaScript is disabled in this view (no-JS mode).".to_string()
                }
                None => "No page loaded yet.".to_string(),
            };
            let _ = events.try_send(RendererToBrowser::DevToolsEvalResult { result });
        }
        BrowserToRenderer::CaptureSnapshot { request_id } => {
            // Record 172 (M10 Rec 12): serialise the LIVE Dom
            // from the host (post-JS state — the Document copy
            // is only re-synced on re-layout), with the fetched
            // stylesheet texts the document already holds as
            // assets. No refetch, no canvas/shadow/iframe
            // contents (see pluto_html::serialize_document).
            // Always answer, so the requester never hangs.
            let result = match &state.document {
                None => Err("no page loaded in this tab".to_string()),
                Some(document) => {
                    let dom = state.host.lock().unwrap().dom_snapshot();
                    let html = pluto_html::serialize_document(&dom);
                    let mut assets: Vec<pluto_ipc::CapturedAsset> = document
                        .sheet_cache()
                        .iter()
                        .map(|(url, text)| pluto_ipc::CapturedAsset {
                            url: url.clone(),
                            mime_type: "text/css".to_string(),
                            data: text.clone().into_bytes(),
                        })
                        .collect();
                    assets.sort_by(|a, b| a.url.cmp(&b.url));
                    let total = html.len() + assets.iter().map(|a| a.data.len()).sum::<usize>();
                    if total > 48 * 1024 * 1024 {
                        Err(format!(
                            "captured page is {total} bytes, over the 48 MiB capture cap"
                        ))
                    } else {
                        Ok(pluto_ipc::CapturedPage {
                            url: document.base_url().to_string(),
                            title: state.last_title.clone(),
                            html,
                            assets,
                            captured_at_unix_ms: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0),
                        })
                    }
                }
            };
            let _ = events.try_send(RendererToBrowser::SnapshotCaptured { request_id, result });
        }
        BrowserToRenderer::SetOpener {
            opener_tab_id,
            noopener,
        } => {
            // Record 107: the shell tells a new tab its opener
            // (sent before the first `CommitNavigation`, so
            // `window.opener` is correct from the first script
            // run). The opener belongs to the browsing context,
            // not the document — it survives navigation, so this
            // is recorded on the host, never reset.
            state
                .host
                .lock()
                .unwrap()
                .set_opener(opener_tab_id, noopener);
        }
        BrowserToRenderer::WindowOpened { open_id, tab_id } => {
            if route_frame_window_opened(state, open_id, tab_id) { return true; }
            // Record 107: the shell's answer to a `window.open`
            // from this tab — resolve the opener's `WindowProxy`
            // against the real tab id. Anything the page did on
            // the proxy before the answer (a `close()` / a
            // `postMessage()`) flushes into the pending queues
            // inside `resolve_window_open` and goes out on the
            // next tick drain.
            state
                .host
                .lock()
                .unwrap()
                .resolve_window_open(open_id, tab_id);
        }
        BrowserToRenderer::TabClosed { tab_id } => {
            // Record 107: some tab closed — record it so a
            // `WindowProxy` held by this tab reads `closed ===
            // true` for it.
            state.host.lock().unwrap().mark_tab_closed(tab_id);
        }
        BrowserToRenderer::CrossTabMessage {
            source_tab_id,
            data_json,
            target_origin,
            source_origin,
        } => {
            // Record 107: a `postMessage` from another tab's
            // window. `target_origin` is enforced here, against
            // this document's origin — a mismatch drops the
            // message silently, per spec (the check belongs to
            // the receiving agent, which alone knows its own
            // origin). On a match, dispatch a `message` event on
            // this window with `source` a `WindowProxy` for the
            // sender tab. No realm yet (no page loaded) drops
            // the message — there is no window to receive it.
            let own_origin = {
                let host = state.host.lock().unwrap();
                host.document_url()
                    .map(|u| origin_of(&u))
                    .unwrap_or_else(|| "null".to_string())
            };
            if target_origin != "*" && target_origin != own_origin {
                // Wrong target origin: silently dropped.
            } else if let Some(js) = state.tab_js.as_mut() {
                let _ = js.eval_value(&format!(
                    "__pluto_dispatch_cross_tab({data_json:?}, {source_origin:?}, {source_tab_id})"
                ));
            }
        }
        BrowserToRenderer::BroadcastMessage {
            message_id,
            channel,
            data_json,
            source_origin,
            source_tab_id,
        } => {
            // Record 182: a BroadcastChannel post from another
            // tab. Inject into the process bus; same-origin
            // page/worker/SW endpoints receive it on their task
            // loops, other origins never see it, and the id
            // dedupes the in-process local delivery.
            pluto_js::broadcast::inject_remote(pluto_js::broadcast::BroadcastMessage {
                id: message_id,
                origin: source_origin,
                channel,
                data_json,
                source_endpoint: 0,
                source_object: 0,
                source_tab_id,
            });
        }
        BrowserToRenderer::CspViolation { report } => {
            // Record 124 (M10 Rec 2): the shell recorded a CSP
            // violation for this tab — dispatch the
            // `SecurityPolicyViolationEvent` on the document. No
            // document yet (or no realm) drops it: there is no
            // page to receive it.
            if let Some(doc) = state.host.lock().unwrap().document_node()
                && let Some(js) = state.tab_js.as_mut()
            {
                js.dispatch_security_policy_violation(
                    doc,
                    pluto_net::csp::Violation::from_report(&report),
                );
            }
        }
        BrowserToRenderer::DevToolsDomChildren { node, epoch } => {
            // Stage 18 (M9 stage 3): the lazy DOM tree — answered
            // straight from the tab thread's live `Dom`, no layout
            // job needed. The root ask (`None`) always answers
            // the current document's root children; a keyed ask
            // whose epoch is stale answers empty (a generational
            // id from the old document could collide with a
            // different node in the new one — see the IPC docs).
            // A dead id, or a tab with no document yet, answers
            // empty too — never a panic.
            let children = if epoch != state.nav_epoch && node.is_some() {
                Vec::new()
            } else {
                match state.document.as_ref() {
                    Some(doc) => {
                        let dom = doc.dom();
                        let parent = match node {
                            None => dom.root(),
                            Some(v) => Some(NodeId::from(slotmap::KeyData::from_ffi(v))),
                        };
                        match parent {
                            Some(id) => dom
                                .children(id)
                                .iter()
                                .map(|&child| devtools_summary(dom, child))
                                .collect(),
                            None => Vec::new(),
                        }
                    }
                    None => Vec::new(),
                }
            };
            let _ = events.try_send(RendererToBrowser::DevToolsChildren {
                epoch: state.nav_epoch,
                node,
                children,
            });
        }
        BrowserToRenderer::DevToolsInspectNode { node, epoch } => {
            // Stage 18 (M9 stage 3): tag + attributes from the
            // live DOM, computed style + box from the layout
            // actor. A stale epoch, or an id the document no
            // longer holds, answers with the empty tag — the
            // shell shows "node no longer in the document" for
            // that, never a dead id's stale data. A live node
            // whose actor has no style/box yet (layout pending,
            // `display: none`) still answers with its tag +
            // attributes and empty computed / `None` geometry.
            let id = NodeId::from(slotmap::KeyData::from_ffi(node));
            let (tag, attrs) = if epoch == state.nav_epoch {
                match state.document.as_ref() {
                    Some(doc) => {
                        let dom = doc.dom();
                        match dom.get(id) {
                            Some(n) => (devtools_tag(dom, id), n.attrs.clone()),
                            None => (String::new(), Vec::new()),
                        }
                    }
                    None => (String::new(), Vec::new()),
                }
            } else {
                (String::new(), Vec::new())
            };
            let (computed, geometry, matched) = if tag.is_empty() {
                (Vec::new(), None, Vec::new())
            } else {
                let (reply_tx, reply_rx) = oneshot::channel();
                if state
                    .layout_tx
                    .send(LayoutJob::InspectNode {
                        id,
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    (Vec::new(), None, Vec::new())
                } else {
                    match reply_rx.await {
                        Ok(Some(data)) => {
                            let InspectNodeData {
                                computed,
                                geometry,
                                margin,
                                padding,
                                matched,
                            } = data;
                            (
                                computed,
                                geometry.map(|g| {
                                    Box::new(pluto_ipc::DevToolsBox {
                                        x: g.x as f32,
                                        y: g.y as f32,
                                        width: g.width as f32,
                                        height: g.height as f32,
                                        margin,
                                        padding,
                                    })
                                }),
                                devtools_matched_to_ipc(&matched),
                            )
                        }
                        _ => (Vec::new(), None, Vec::new()),
                    }
                }
            };
            let _ = events.try_send(RendererToBrowser::DevToolsNode {
                epoch: state.nav_epoch,
                node,
                tag,
                attrs,
                computed,
                geometry,
                matched,
            });
        }
        BrowserToRenderer::DevToolsPickNode { x, y, epoch: _ } => {
            // Stage 18 (M9 stage 3): the pick mode's click —
            // the same `HitTest` job every click already uses.
            // Coordinates carry no node id, so the epoch is
            // advisory: always answer against the current tree,
            // with the current epoch (the shell adopts it).
            let hit = hit_test(state, x, y).await;
            let _ = events.try_send(RendererToBrowser::DevToolsPicked {
                epoch: state.nav_epoch,
                node: hit.map(|id| id.data().as_ffi()),
            });
        }
        BrowserToRenderer::DevToolsHighlight { node, epoch } => {
            // Stage 18 (M9 stage 3): a stale epoch is ignored
            // outright — a highlight for an old document's node
            // must not land on the new one. Otherwise store it
            // on the actor and re-collect + submit WITHOUT a
            // layout pass (a highlight is paint-only). A repeat
            // ask for the same node skips the re-collect.
            if epoch == state.nav_epoch {
                let id = node.map(|v| NodeId::from(slotmap::KeyData::from_ffi(v)));
                if id != state.devtools_highlight {
                    state.devtools_highlight = id;
                    let _ = state.layout_tx.send(LayoutJob::SetHighlight { id });
                    // A failed re-collect is already reported as
                    // a crash inside; the loop keeps running like
                    // the tick's own `relayout_and_submit` calls.
                    recollect_and_submit(state, events).await;
                }
            }
        }
        BrowserToRenderer::FindText {
            query,
            case_sensitive,
            whole_word,
            epoch,
        } => {
            // M10 Rec 6: a stale epoch is ignored outright — a
            // search for an old document must not land on the
            // new one. Otherwise search the retained tree (the
            // actor stores the matches + current match + query),
            // scroll the first match into view, re-collect so
            // the highlights paint, and answer with the count +
            // current index. A dead actor answers zero matches.
            if epoch == state.nav_epoch {
                let (reply_tx, reply_rx) = oneshot::channel();
                let outcome = if state
                    .layout_tx
                    .send(LayoutJob::FindText {
                        query,
                        case_sensitive,
                        whole_word,
                        reply: reply_tx,
                    })
                    .is_ok()
                {
                    reply_rx.await.ok()
                } else {
                    None
                };
                let outcome = outcome.unwrap_or(FindOutcome {
                    total: 0,
                    current: None,
                    current_rects: Vec::new(),
                });
                scroll_rects_into_view(state, events, &outcome.current_rects).await;
                recollect_and_submit(state, events).await;
                let _ = events.try_send(RendererToBrowser::FindResults {
                    epoch: state.nav_epoch,
                    total: outcome.total,
                    current: outcome.current,
                });
            }
        }
        BrowserToRenderer::FindNavigate { forward, epoch } => {
            // M10 Rec 6: same shape as `FindText` above — step
            // the current match (wrapping), scroll it into
            // view, re-collect, answer. No matches answers
            // `current: None`.
            if epoch == state.nav_epoch {
                let (reply_tx, reply_rx) = oneshot::channel();
                let outcome = if state
                    .layout_tx
                    .send(LayoutJob::FindNavigate {
                        forward,
                        reply: reply_tx,
                    })
                    .is_ok()
                {
                    reply_rx.await.ok()
                } else {
                    None
                };
                let outcome = outcome.unwrap_or(FindOutcome {
                    total: 0,
                    current: None,
                    current_rects: Vec::new(),
                });
                scroll_rects_into_view(state, events, &outcome.current_rects).await;
                recollect_and_submit(state, events).await;
                let _ = events.try_send(RendererToBrowser::FindResults {
                    epoch: state.nav_epoch,
                    total: outcome.total,
                    current: outcome.current,
                });
            }
        }
        BrowserToRenderer::FindClear { epoch } => {
            // M10 Rec 6: a stale epoch is ignored outright.
            // Otherwise drop the search from the actor and
            // re-collect so the highlights leave the display
            // list. No answer — the shell already knows it
            // cleared.
            if epoch == state.nav_epoch {
                let _ = state.layout_tx.send(LayoutJob::FindClear);
                recollect_and_submit(state, events).await;
            }
        }
        BrowserToRenderer::DevToolsStyleOverride {
            node,
            property,
            value,
            enabled,
            epoch,
        } => {
            // Stage 19 (M9 stage 4): a live-CSS edit from the
            // inspector. Guards first — a stale epoch is ignored
            // outright (the node belongs to an old document), as
            // is an ask with no document or for a node the live
            // `Dom` no longer holds. Otherwise record the
            // override in the per-document map (set replaces an
            // existing value for the property; clear removes it)
            // and restyle the node's subtree through the
            // incremental path — `layout_and_submit` copies the
            // map into the job's `ElementState`, so the pass
            // applies it above the author cascade and retains
            // it as a `DevTools` matched entry. No answer is
            // sent here: the shell re-asks `DevToolsInspectNode`
            // after sending, and messages are processed in
            // order, so the answer carries the fresh styles.
            if epoch == state.nav_epoch
                && state.has_document
                && state.document.as_ref().is_some_and(|doc| {
                    doc.dom()
                        .get(NodeId::from(slotmap::KeyData::from_ffi(node)))
                        .is_some()
                })
            {
                let id = NodeId::from(slotmap::KeyData::from_ffi(node));
                if enabled {
                    let decls = state.devtools_overrides.entry(id).or_default();
                    if let Some(slot) = decls.iter_mut().find(|(p, _)| *p == property) {
                        slot.1 = value;
                    } else {
                        decls.push((property, value));
                    }
                } else if let Some(decls) = state.devtools_overrides.get_mut(&id) {
                    decls.retain(|(p, _)| *p != property);
                    if decls.is_empty() {
                        state.devtools_overrides.remove(&id);
                    }
                }
                restyle(state, events, &[id]).await;
            }
        }
        BrowserToRenderer::SetFrameContext { context } => {
            state.pending_frame_context = Some(context.clone());
            if state.document_epoch.is_none() && state.nav_epoch == 0 {
                apply_frame_context(state, context);
            }
        }
        BrowserToRenderer::CommitSrcdoc { html, base_url } => {
            state.pending_srcdoc = Some((html, base_url));
            start_navigation_with_body(state, "about:srcdoc".to_string(), None, false, None, false, (0.0,0.0), false);
        }
        BrowserToRenderer::FramePostMessage { data_json, target_origin, source_origin, source_is_parent } => {
            handle_incoming_frame_message(state, data_json, target_origin, source_origin, source_is_parent);
        }
        BrowserToRenderer::InputEvent(event) => {
            handle_input(state, events, event).await;
        }
    }
    true
}

/// Drive the JS loop for one tick: a few turns (one turn runs one
/// task + the microtask checkpoint + a rendering opportunity when
/// one is due). A poisoned realm is recreated fresh — a watchdog
/// kill must not wedge the tab.
fn drive_js(state: &mut TabState) {
    if state.tab_js.is_none() {
        return;
    }
    let mut poisoned = false;
    {
        let js = state.tab_js.as_mut().unwrap();
        for _ in 0..8 {
            match js.run_turn() {
                Ok(pluto_js::TurnOutcome::Idle) => break,
                Ok(_) => {}
                Err(e) => {
                    eprintln!("[pluto] event loop error: {e}");
                    poisoned = true;
                    break;
                }
            }
            if !js.work_pending() {
                break;
            }
        }
        if js.realm_poisoned() {
            poisoned = true;
        }
    }
    if poisoned {
        recreate_realm(state);
    }
}

/// Drain one tick's new console lines to the shell (Stage 17,
/// M9 stages 1–2). Nothing is sent when nothing was captured
/// since the last tick — the empty batch stays on the tab
/// thread, never on the wire.
fn drain_console_lines(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
) {
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    let lines = js.take_console_lines();
    if !lines.is_empty() {
        let _ = events.try_send(RendererToBrowser::ConsoleLines { lines });
    }
}

/// Recreate the realm after a watchdog kill (or a load whose scripts
/// killed it): fresh realm, host + fetch backend re-attached by
/// `TabJs::navigate` semantics.
fn recreate_realm(state: &mut TabState) {
    if let Some(js) = state.tab_js.as_mut()
        && js.recreate_realm().is_err()
    {
        eprintln!("[pluto] realm recreation failed; JS is dead for this tab");
    }
}

/// Run one script-execution request from a load task, on the `TabJs`
/// the main loop owns. A request from a stale navigation (its epoch
/// is not the current one — the load was cancelled after sending
/// it) is dropped, never run: an old page's script must not execute
/// in the new document's realm.
fn handle_exec(state: &mut TabState, msg: crate::js_host::ExecMsg) {
    use crate::js_host::ExecMsg;
    let epoch = match &msg {
        ExecMsg::Classic { epoch, .. }
        | ExecMsg::Queued { epoch, .. }
        | ExecMsg::ParseFinished { epoch, .. } => *epoch,
    };
    if epoch != state.nav_epoch {
        // Stale: drop without replying. The load task was aborted
        // (or is about to be); its `reply_rx.await` sees the
        // dropped sender and proceeds.
        return;
    }
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    // Round 3 (M10 Rec 10): scriptlets run once per epoch,
    // before the first page script of that epoch executes —
    // every page script arrives here, so the first `ExecMsg`
    // of the epoch is the document-start point. Browser-trusted
    // code with page privileges (the research report's trust
    // boundary): injected via `TabJs::eval_script`, which the
    // page's CSP does not gate — a content script is exempt
    // from page CSP in every real browser, and the blocker is
    // the browser, not the page. A throwing scriptlet is
    // recorded in the tab's script errors (the `eval_script`
    // contract), not fatal; a poisoned realm aborts the
    // injection for this document.
    if state.scriptlets_run_epoch != Some(epoch) {
        state.scriptlets_run_epoch = Some(epoch);
        let url = state.host.lock().unwrap().base_url().to_string();
        let scriptlets = {
            let blocker = state.loader.blocker();
            let blocker = blocker.lock().unwrap();
            blocker.scriptlets_for(&url)
        };
        for scriptlet in scriptlets {
            let Some(source) = pluto_js::scriptlet_source(&scriptlet.name, &scriptlet.args) else {
                eprintln!(
                    "[pluto] scriptlet {}: unknown scriptlet, skipped (url={})",
                    scriptlet.name, url
                );
                continue;
            };
            eprintln!("[pluto] scriptlet {} injected for {}", scriptlet.name, url);
            if let Err(e) = js.eval_script(&source, &format!("pluto-scriptlet:{}", scriptlet.name))
            {
                eprintln!("[pluto] scriptlet {} failed: {e}", scriptlet.name);
            }
        }
    }
    // Stage 15 (M7 Phase 1, Rec 11): the CSP gate for inline
    // scripts — the CURRENT document's policies, stashed on the
    // shared host by the load task from the document response's
    // headers, plus the document origin (the host's base URL is
    // the in-flight navigation's URL, which is the right origin
    // while the parse is still running and `state.document` is the
    // old page). The host copy — not the loader's — is the source
    // of truth here: in Broker mode the worker-side loader never
    // sees the document response.
    let csp = {
        let policies = state.host.lock().unwrap().csp_policies();
        let origin = Origin::from_url(state.host.lock().unwrap().base_url());
        Some((policies, origin))
    };
    let mut exec = crate::js_host::ScriptExecutor::new(Rc::clone(&state.host), csp);
    match msg {
        ExecMsg::Classic {
            node,
            inline,
            source,
            url,
            reply,
            ..
        } => {
            exec.exec_classic(js, node, &source, &url, inline);
            let _ = reply.send(());
        }
        ExecMsg::Queued {
            node,
            src,
            bytes,
            reply,
            ..
        } => {
            exec.exec_queued(js, node, src, bytes);
            let _ = reply.send(());
        }
        ExecMsg::ParseFinished {
            document, reply, ..
        } => {
            let document = exec.finish_page(js, *document);
            // Stage 16 (M8 Phase 2, Rec 4): the document is
            // parsed — register its media elements so their
            // sessions, candidates and tracks exist before any
            // script or tick touches them.
            js.register_media_elements();
            let _ = reply.send(document);
        }
    }
    if state.tab_js.as_ref().is_some_and(|js| js.realm_poisoned()) {
        recreate_realm(state);
    }
    // Stage 12 Rec 7: a parser / defer script may have asked for
    // a navigation or an image load — act on it now, not on the
    // next tick (a `location.assign` in a parser-blocking script
    // must not wait a frame to start loading).
    drain_host_requests(state);
}

/// Drain the JS requests the host recorded (Stage 12 Rec 7
/// wiring): a navigation (`location.assign` / `replace` /
/// `reload`, `location.href = ...`) and image loads
/// (`Image().src` / an `<img>` `src` set from JS). The
/// navigation goes first: it replaces the document (fresh
/// realm), so image requests recorded in the same turn belong
/// to a page that is already gone and are dropped, not fetched
/// under the new page's epoch.
/// WAAPI starts and play-state controls apply immediately in
/// the host engine (record 175 — formerly queued here for the
/// tick, which made a same-task `animate()` / `pause()` /
/// `currentTime` seek invisible to `getComputedStyle`). What
/// remains for the tick is dispatching the finished events a
/// style flush sampled outside it.
fn drain_animation_events(state: &mut TabState) {
    let events = state
        .host
        .lock()
        .unwrap()
        .advance_animations_tick(std::time::Instant::now(), state.is_visible());
    if let Some(js) = state.tab_js.as_mut() {
        for (id, ev) in &events {
            js.dispatch_event(*id, ev, false);
        }
    }
}

fn drain_host_requests(state: &mut TabState) {
    drain_animation_events(state);
    // tok-js records location/history requests in the realm,
    // not on the DomHost (QuickJS path); merge them into the
    // same staged handling so shell behaviour is identical.
    let (tok_navigations, tok_traversals) = match state.tab_js.as_mut() {
        Some(js) => (js.take_tok_navigations(), js.take_tok_history_traversals()),
        None => (Vec::new(), Vec::new()),
    };
    let (
        mut navigation,
        images,
        media,
        tracks,
        history,
        scrolls,
        viewport_scroll,
        dynamic_scripts,
    ) = {
        let mut host = state.host.lock().unwrap();
        (
            host.take_pending_navigation(),
            host.take_pending_images(),
            host.take_pending_media(),
            host.take_pending_tracks(),
            host.take_pending_history(),
            host.take_pending_scrolls(),
            host.take_pending_viewport_scroll(),
            host.take_pending_dynamic_scripts(),
        )
    };
    // Record 107: `window.open` / `window.close` / `window.name`
    // / cross-tab `postMessage` requests stage here and the
    // async drain forwards them to the shell — the sync drain
    // has no event sender, like the history requests above.
    // (`take_pending_window_opens` and friends are `DomHost`
    // trait methods — the drain needs the trait in scope.)
    let (window_opens, window_closes, window_name, cross_tab) = {
        let mut host = state.host.lock().unwrap();
        (
            host.take_pending_window_opens(),
            host.take_pending_window_closes(),
            host.take_pending_window_name(),
            host.take_pending_cross_tab_messages(),
        )
    };
    state.staged_window_opens.extend(window_opens);
    state.staged_window_closes.extend(window_closes);
    if let Some(name) = window_name {
        state.staged_window_name = Some(name);
    }
    state.staged_cross_tab.extend(cross_tab);
    drain_frame_host_requests(state);
    // Stage 16 Phase 3, Rec 8 (finisher): the sync drain has no
    // event sender, so history requests stage here and the async
    // drain forwards them to the shell.
    let (pushes, replaces, mut traversals) = history;
    traversals.extend(tok_traversals);
    if navigation.is_none() {
        navigation = tok_navigations.into_iter().last();
    }
    state.staged_history_push.extend(pushes);
    state.staged_history_replace.extend(replaces);
    state.staged_history_traversal.extend(traversals);
    // Record 102: scroll requests stage the same way — the async
    // drain applies them (container scrolls via `apply_scrolls`,
    // the viewport scroll clamped to the page maximum).
    state.staged_scrolls.extend(scrolls);
    if let Some(vp) = viewport_scroll {
        state.staged_viewport_scroll = Some(vp);
    }
    if let Some((url, replace)) = navigation {
        // Stage 16 Phase 3, Rec 9 (finisher): a navigation whose
        // URL differs only in the fragment is same-document — no
        // fetch, no new entry. It stages here; the async drain
        // scrolls to the anchor and dispatches `hashchange`.
        if is_fragment_only_change(state, &url) {
            let old_url = state
                .host
                .lock()
                .unwrap()
                .document_url()
                .unwrap_or_default();
            state.pending_same_document = Some((old_url, url));
        } else {
            // `replace` (no new history entry) rides in
            // `nav_replace` to `DidCommit` (Stage 16 Phase 3,
            // Rec 8): a `location.replace()` commit replaces the
            // current entry in place instead of pushing.
            start_navigation_with_body(state, url, None, replace, None, false, (0.0, 0.0), false);
        }
    } else {
        for req in images {
            handle_js_image_request(state, req);
        }
        for req in media {
            handle_js_media_request(state, req);
        }
        for req in tracks {
            handle_js_track_request(state, req);
        }
        // CSP strict-dynamic record: dynamically inserted
        // scripts fetch/execute (dropped when a navigation
        // replaced the document, like the image requests).
        for req in dynamic_scripts {
            handle_dynamic_script(state, req);
        }
    }
}

/// True when `url` differs from the current document's URL only
/// in the fragment (Stage 16 Phase 3, Rec 9): such a navigation
/// is same-document — no fetch, no new entry, just a scroll to
/// the anchor and a `hashchange` event. The "current URL" is the
/// host's URL (set at navigation start, moved in place by
/// `pushState` / same-document changes) — NOT `state.document`,
/// which is `None` until the first load commits and would turn a
/// hash change during the first parse into a full navigation
/// that swallows the `hashchange`.
fn is_fragment_only_change(state: &TabState, url: &str) -> bool {
    let Some(current) = state.host.lock().unwrap().document_url() else {
        return false;
    };
    same_document_url(&current, url) && current != url
}

/// True when two URLs are the same document (Stage 16 Phase 3,
/// Rec 9): equal up to the fragment — the fragment itself may
/// differ or be absent on either side.
fn same_document_url(a: &str, b: &str) -> bool {
    fn strip(u: &str) -> &str {
        u.split('#').next().unwrap_or(u)
    }
    strip(a) == strip(b)
}

/// Drain the JS requests that need an async tab thread (Stage 13
/// Rec 3/6/7): a JS-queued focus change (`el.focus()` /
/// `el.blur()`) and queued form submissions (`form.submit()` /
/// `requestSubmit()` after validation + the `submit` event).
/// Called from the tick, after the sync drain above: focus moves
/// and submissions restyle / navigate, so they need the async
/// context (and the one-tick delay is invisible).
async fn drain_host_requests_async(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
) {
    let (focus, submits) = {
        let mut host = state.host.lock().unwrap();
        (host.take_pending_focus(), host.take_pending_form_submits())
    };
    if let Some(focus) = focus {
        set_focus(state, events, focus).await;
    }
    for (form, submitter) in submits {
        submit_form(state, events, form, submitter).await;
    }
    // Stage 16 Phase 3, Rec 8 (finisher): forward the staged
    // history requests to the shell — pushes, then replaces, then
    // traversals. Each list keeps the page's order; cross-kind
    // order is not observable, since each request is a separate
    // JS call. A failed send means the tab is dead; stop.
    for (url, state_json) in std::mem::take(&mut state.staged_history_push) {
        if !emit_tab(events, RendererToBrowser::HistoryPush { url, state_json }).await {
            return;
        }
    }
    for (url, state_json) in std::mem::take(&mut state.staged_history_replace) {
        if !emit_tab(
            events,
            RendererToBrowser::HistoryReplace { url, state_json },
        )
        .await
        {
            return;
        }
    }
    for delta in std::mem::take(&mut state.staged_history_traversal) {
        if !emit_tab(events, RendererToBrowser::HistoryGo { delta }).await {
            return;
        }
    }
    // Record 107: forward the staged `window.open` / close /
    // name / cross-tab requests to the shell, in page order per
    // kind. A failed send means the tab is dead; stop.
    for req in std::mem::take(&mut state.staged_window_opens) {
        if !frame_window_open_allowed(state, &req) { continue; }
        if !emit_tab(
            events,
            RendererToBrowser::WindowOpen {
                open_id: req.open_id,
                url: req.url,
                target: req.target,
                noopener: req.noopener,
                noreferrer: req.noreferrer,
            },
        )
        .await
        {
            return;
        }
    }
    for target_tab_id in std::mem::take(&mut state.staged_window_closes) {
        if !emit_tab(events, RendererToBrowser::WindowClose { target_tab_id }).await {
            return;
        }
    }
    if let Some(name) = state.staged_window_name.take()
        && !emit_tab(events, RendererToBrowser::WindowName { name }).await
    {
        return;
    }
    for (target_tab_id, data_json, target_origin, source_origin) in
        std::mem::take(&mut state.staged_cross_tab)
    {
        if !emit_tab(
            events,
            RendererToBrowser::CrossTabMessage {
                target_tab_id,
                data_json,
                target_origin,
                source_origin,
            },
        )
        .await
        {
            return;
        }
    }
    drain_staged_frame_requests(state, events).await;
    // Record 182: BroadcastChannel posts awaiting shell
    // fan-out to other tabs (local contexts already heard
    // them through the process bus).
    for message in pluto_js::broadcast::take_pending_shell() {
        if !emit_tab(
            events,
            RendererToBrowser::BroadcastMessage {
                message_id: message.id,
                channel: message.channel,
                data_json: message.data_json,
                source_origin: message.origin,
            },
        )
        .await
        {
            return;
        }
    }
    // Stage 16 Phase 3, Rec 9 (finisher): a staged
    // same-document navigation — update the URL in place, scroll
    // to the anchor, and dispatch `hashchange`. No fetch, no new
    // entry.
    if let Some((old_url, new_url)) = state.pending_same_document.take() {
        navigate_same_document(state, events, old_url, new_url).await;
    }
    // Record 102: staged scrolls from JS — container scrolls
    // apply through `apply_scrolls` (each clamped to its
    // container's maximum by the actor), the viewport scroll is
    // clamped to the page maximum here, mirroring the anchor
    // scroll below. A failed apply is not fatal to the drain.
    let scrolls = std::mem::take(&mut state.staged_scrolls);
    if !scrolls.is_empty() {
        let _ = apply_scrolls(state, events, scrolls).await;
    }
    if let Some((x, y)) = state.staged_viewport_scroll.take() {
        let (max_x, max_y) = page_max_scroll(state).await;
        let clamped = (x.clamp(0.0, max_x), y.clamp(0.0, max_y));
        if clamped != state.viewport_scroll {
            let (dx, dy) = (
                clamped.0 - state.viewport_scroll.0,
                clamped.1 - state.viewport_scroll.1,
            );
            state.viewport_scroll = clamped;
            if emit_tab(events, RendererToBrowser::ScrollViewport { dx, dy }).await {
                let _ = apply_viewport_scroll(state, events).await;
            }
        }
    }
    // Storage events fan out here too (Stage 13 Rec 10d): other
    // tabs' mutations arrive as `storage` events on this tab's
    // window, never the mutating tab's.
    drain_storage_events(state);
}

/// A same-document fragment navigation (Stage 16 Phase 3, Rec 9):
/// no fetch, no new entry, no realm reset — update the URL in
/// place, scroll to the anchor (or the top when there is none),
/// and dispatch `hashchange`. The shell learns the new URL via a
/// `HistoryReplace` (carrying the current state, so the entry's
/// `history.state` survives), so the address bar and the session
/// entry agree.
///
/// No bfcache: Pluto keeps no back/forward cache — a traversal
/// re-fetches and rebuilds the document in a fresh realm (see
/// ARCHITECTURE.md, M8). A same-document navigation never leaves
/// the document, so there is nothing to cache or restore.
async fn navigate_same_document(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    old_url: String,
    new_url: String,
) {
    // The realm's `location` and the fetch base move to the new
    // URL; the document's `base_url` is left alone — a fragment
    // never changes relative-URL resolution.
    {
        let mut host = state.host.lock().unwrap();
        host.set_document_url(&new_url);
        host.set_base_url(&new_url);
    }
    if let Some(backend) = &state.fetch_backend {
        backend.set_base_url(&new_url);
    }
    if let Some(backend) = &state.sw_bypass_backend {
        backend.set_base_url(&new_url);
    }
    // Scroll to the anchor: the element whose `id` is the
    // fragment, at the top of the viewport (clamped to the page's
    // max scroll). No anchor — or an empty fragment — scrolls to
    // the top.
    let fragment = new_url.split('#').nth(1).unwrap_or("");
    let mut target = (0.0, 0.0);
    // Resolve the anchor id first so the host lock is released
    // before the layout round trip below awaits.
    let anchor_id = if fragment.is_empty() {
        None
    } else {
        state.host.lock().unwrap().get_element_by_id(fragment)
    };
    if let Some(id) = anchor_id {
        let (reply_tx, reply_rx) = oneshot::channel();
        if state
            .layout_tx
            .send(LayoutJob::NodeRect {
                id,
                reply: reply_tx,
            })
            .is_ok()
            && let Ok(Some(geometry)) = reply_rx.await
        {
            target = (geometry.x as f32, geometry.y as f32);
        }
    }
    let (max_x, max_y) = page_max_scroll(state).await;
    let clamped = (target.0.clamp(0.0, max_x), target.1.clamp(0.0, max_y));
    if clamped != state.viewport_scroll {
        let (dx, dy) = (
            clamped.0 - state.viewport_scroll.0,
            clamped.1 - state.viewport_scroll.1,
        );
        state.viewport_scroll = clamped;
        if emit_tab(events, RendererToBrowser::ScrollViewport { dx, dy }).await {
            // Sync the actor's tree (sticky offsets are
            // scroll-derived); the frame tick re-collects the list
            // from the synced tree.
            let _ = apply_viewport_scroll(state, events).await;
        }
    }
    // The entry's URL changed in place: tell the shell (a
    // `HistoryReplace` — no new entry), then dispatch `hashchange`
    // on the window. When a load is in flight, skip the replace:
    // the upcoming `DidCommit` carries the fragment (see
    // `handle_nav_outcome`), and a replace now would push the
    // fragment URL into the history ahead of the page being
    // loaded.
    let state_json = state
        .tab_js
        .as_ref()
        .map(|js| js.history_state())
        .unwrap_or(None);
    if state.load_handle.is_none() {
        let _ = emit_tab(
            events,
            RendererToBrowser::HistoryReplace {
                url: new_url.clone(),
                state_json,
            },
        )
        .await;
    }
    if let Some(js) = state.tab_js.as_mut() {
        js.dispatch_hashchange(old_url, new_url);
    }
}

/// Drain cross-tab `storage` events for this tab's origin and
/// dispatch them to the window (Stage 13 Rec 10d). The shared
/// store already filtered out this tab's own mutations; this
/// filters to the current document's origin (storage is
/// partitioned) and hands each event to `TabJs` (which builds a
/// plain `Event('storage')` with `key` / `oldValue` / `newValue`
/// / `url` on the window).
fn drain_storage_events(state: &mut TabState) {
    let Some(backends) = &state.tab_backends else {
        return;
    };
    use pluto_js::bindings::storage::StorageBackend;
    let events = backends.storage.drain_storage_events();
    if events.is_empty() {
        return;
    }
    let origin = state
        .document
        .as_ref()
        .map(|doc| pluto_ipc::Origin::from_url(doc.base_url()).serialize())
        .unwrap_or_default();
    let url = state
        .document
        .as_ref()
        .map(|doc| doc.base_url().to_string())
        .unwrap_or_default();
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    for event in events {
        if event.origin != origin {
            continue;
        }
        let _ = js.dispatch_storage_event(
            event.key.as_deref(),
            event.old_value.as_deref(),
            event.new_value.as_deref(),
            &url,
        );
    }
}

/// How long the `--renderer` child drains the tab thread's
/// final events after `Shutdown` before exiting anyway
/// (record 173). The parent's close grace
/// ([`crate::renderer_process::SHUTDOWN_GRACE`]) must stay
/// comfortably above this: when both were 5 s, a child that
/// used the full drain exited right at the parent's
/// deadline and was SIGKILLed / reported `Killed` instead
/// of `Clean` under load.
pub const CHILD_SHUTDOWN_DRAIN: Duration = Duration::from_secs(5);

/// Run the worker: forward shell commands to the tab thread and tab
/// events to the shell. Ends when the command channel closes, the
/// tab thread ends, or `Shutdown` arrives.
pub async fn run_worker(
    tab_id: u64,
    commands: CommandReceiver,
    events: mpsc::Sender<crate::EngineMessage>,
) {
    run_worker_with_scripting(tab_id, commands, events, true).await
}

/// Like [`run_worker`], with the view's scripting flag
/// (record 171): `false` is the no-JS static widget mode —
/// the tab thread never creates a JS realm or media stack.
pub async fn run_worker_with_scripting(
    tab_id: u64,
    commands: CommandReceiver,
    events: mpsc::Sender<crate::EngineMessage>,
    scripting: bool,
) {
    run_worker_with_engine(
        tab_id,
        commands,
        events,
        scripting,
        resolve_js_engine(TabEngineKind::TokJs),
    )
    .await
}

/// Like [`run_worker_with_scripting`], with explicit JS
/// engine selection (headless/embed path).
pub async fn run_worker_with_engine(
    tab_id: u64,
    mut commands: CommandReceiver,
    mut events: mpsc::Sender<crate::EngineMessage>,
    scripting: bool,
    js_engine: TabEngineKind,
) {
    let threads = spawn_tab_threads(tab_id, false, scripting, js_engine);
    let tab_cmd_tx = threads.tab_cmd_tx;
    let mut tab_event_rx = threads.tab_event_rx;
    let tab_join = threads.tab_join;
    loop {
        tokio::select! {
            cmd = commands.recv() => {
                match cmd {
                    None => {
                        // The shell is gone: shut the tab thread
                        // down, then wait (bounded) for it to end
                        // before returning. The tab thread's
                        // shutdown saves (cookies, storage,
                        // permissions) must land while this
                        // worker's HOME guard is still held — an
                        // early return lets them land in the next
                        // test's home instead (Stage 13: a rare
                        // parallel-run permissions flake traced to
                        // exactly this).
                        let _ = tab_cmd_tx.send(BrowserToRenderer::Shutdown).await;
                        let _ = tokio::time::timeout(
                            Duration::from_secs(5),
                            async {
                                while tab_event_rx.recv().await.is_some() {}
                            },
                        )
                        .await;
                        break;
                    }
                    Some(BrowserToRenderer::Shutdown) => {
                        // Forward, then wait for the tab thread
                        // itself to end (bounded), draining its
                        // final events. Waiting for the event
                        // channel to close is not enough:
                        // process-global tok-js backend slots
                        // retain event-sender clones past tab
                        // teardown, so the channel may never
                        // close and this worker would hang
                        // forever (connect-src CI hang).
                        let _ = tab_cmd_tx
                            .send(BrowserToRenderer::Shutdown)
                            .await;
                        let deadline =
                            tokio::time::Instant::now() + CHILD_SHUTDOWN_DRAIN;
                        while !tab_join.is_finished()
                            && tokio::time::Instant::now() < deadline
                        {
                            match tokio::time::timeout(
                                Duration::from_millis(10),
                                tab_event_rx.recv(),
                            )
                            .await
                            {
                                Ok(Some(event)) => {
                                    if !emit(tab_id, &mut events, event).await {
                                        break;
                                    }
                                }
                                Ok(None) => break,
                                Err(_) => {}
                            }
                        }
                        break;
                    }
                    Some(cmd) => {
                        if tab_cmd_tx.send(cmd).await.is_err() {
                            break;
                        }
                    }
                }
            }
            event = tab_event_rx.recv() => {
                match event {
                    Some(event) => {
                        if !emit(tab_id, &mut events, event).await {
                            break;
                        }
                    }
                    None => break,
                }
            }
        }
        // The shell is gone: there is nobody left to report to.
        // Same bounded wait as above: the tab thread's shutdown
        // saves must finish before this worker returns.
        if events.is_closed() {
            let _ = tab_cmd_tx.send(BrowserToRenderer::Shutdown).await;
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                while tab_event_rx.recv().await.is_some() {}
            })
            .await;
            break;
        }
    }
}

/// The channels to a freshly spawned tab-thread pair (layout actor
/// and tab thread), shared by the in-process worker ([`run_worker`])
/// and the cross-process renderer child ([`run_worker_transport`]).
/// The layout actor owns the `!Send` tree/document on its thread;
/// dropping the tab command sender (worker end) ends the actor.
struct TabThreads {
    tab_cmd_tx: tokio::sync::mpsc::Sender<BrowserToRenderer>,
    tab_event_rx: tokio::sync::mpsc::Receiver<RendererToBrowser>,
    /// Join handle for the tab thread: the authoritative
    /// "tab ended" signal. The event channel alone is not —
    /// process-global tok-js backend slots (fetch/websocket)
    /// retain event-sender clones past tab teardown, so
    /// `tab_event_rx` may never close (connect-src CI hang).
    tab_join: std::thread::JoinHandle<()>,
}

/// Spawn the layout-actor thread and the tab thread for one tab,
/// returning the channels between them and the worker bridge. Both
/// threads are per-tab and outlive the bridge: the tab thread ends
/// when its command channel closes (`Shutdown` / sender dropped),
/// and the actor ends when its job channel closes with it. The
/// shared loader (Stage 11 Rec 5) is built once here, per renderer
/// process — one tab per process today, so one handle covers the
/// tab — and handed to the tab thread, which builds its
/// `ResourceLoader` from it instead of a fresh private one.
fn spawn_tab_threads(
    tab_id: u64,
    broker: bool,
    scripting: bool,
    js_engine: TabEngineKind,
) -> TabThreads {
    let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
    std::thread::Builder::new()
        .name("pluto-layout".to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || layout_thread(layout_rx))
        .expect("layout actor thread spawns");
    let (tab_cmd_tx, tab_cmd_rx) = tokio::sync::mpsc::channel::<BrowserToRenderer>(100);
    let (tab_event_tx, tab_event_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
    let layout_tx2 = layout_tx.clone();
    let shared = SharedLoader::new();
    let tab_join = std::thread::Builder::new()
        .name("pluto-tab".to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            tab_thread_main(
                tab_cmd_rx,
                tab_event_tx,
                layout_tx2,
                tab_id,
                shared,
                broker,
                scripting,
                js_engine,
            )
        })
        .expect("tab thread spawns");
    TabThreads {
        tab_cmd_tx,
        tab_event_rx,
        tab_join,
    }
}

/// Run the worker against a cross-process transport (Stage 9 Rec 9:
/// the `--renderer` child). The same tab thread + layout actor as
/// [`run_worker`], but commands arrive over `transport` and events
/// go back over it — the tab thread itself never knows the difference
/// (it only ever sees tokio channels).
///
/// Returns the process exit code: 0 for a clean shutdown (the
/// browser closed the socket, `Shutdown` ended the tab thread, or
/// the tab thread ended on its own), 1 when the transport failed
/// (a malformed message from the browser, or a dead tab thread — the
/// browser treats the EOF / dead child as a crash either way). A
/// malformed message from the *browser* is never recovered from
/// here either: the trusted peer is gone or corrupt, so the child
/// exits instead of guessing.
///
/// The child never creates a window or a wgpu device: the tab thread
/// only parses, lays out, runs JS, and builds display lists — the
/// same work the in-process worker does, over a different carrier.
pub async fn run_worker_transport<T: Transport>(transport: T, tab_id: u64) -> i32 {
    run_worker_transport_with_scripting(transport, tab_id, true).await
}

/// Like [`run_worker_transport`], with the view's scripting
/// flag (record 171) — the `--renderer --no-js` child runs
/// this.
pub async fn run_worker_transport_with_scripting<T: Transport>(
    transport: T,
    tab_id: u64,
    scripting: bool,
) -> i32 {
    // Renderer child: engine selection rides the inherited
    // PLUTO_JS_ENGINE env (same resolution as the shell).
    run_worker_transport_with_engine(
        transport,
        tab_id,
        scripting,
        resolve_js_engine(TabEngineKind::TokJs),
    )
    .await
}

/// Like [`run_worker_transport_with_scripting`], with
/// explicit JS engine selection.
pub async fn run_worker_transport_with_engine<T: Transport>(
    mut transport: T,
    tab_id: u64,
    scripting: bool,
    js_engine: TabEngineKind,
) -> i32 {
    let threads = spawn_tab_threads(tab_id, true, scripting, js_engine);
    let tab_cmd_tx = threads.tab_cmd_tx;
    let mut tab_event_rx = threads.tab_event_rx;
    let tab_join = threads.tab_join;
    loop {
        tokio::select! {
            cmd = recv_browser_message(&mut transport) => {
                match cmd {
                    Ok(Some(BrowserToRenderer::Shutdown)) => {
                        // Forward the shutdown, then drain the tab
                        // thread's final events (bounded: a tab
                        // thread that will not die cannot hold the
                        // process open) before exiting cleanly.
                        let _ = tab_cmd_tx.send(BrowserToRenderer::Shutdown).await;
                        // Drain until the tab thread itself ends
                        // (bounded): the event channel may never
                        // close while process-global tok-js
                        // backend slots retain sender clones.
                        let deadline =
                            tokio::time::Instant::now() + CHILD_SHUTDOWN_DRAIN;
                        while !tab_join.is_finished()
                            && tokio::time::Instant::now() < deadline
                        {
                            match tokio::time::timeout(
                                Duration::from_millis(10),
                                tab_event_rx.recv(),
                            )
                            .await
                            {
                                Ok(Some(event)) => {
                                    if transport.send_message(&event).await.is_err() {
                                        break;
                                    }
                                }
                                Ok(None) => break,
                                Err(_) => {}
                            }
                        }
                        return 0;
                    }
                    Ok(Some(cmd)) => {
                        if tab_cmd_tx.send(cmd).await.is_err() {
                            eprintln!("[pluto-renderer] tab thread is gone");
                            return 1;
                        }
                    }
                    Ok(None) => {
                        // The browser closed the socket: shut the
                        // tab thread down and exit cleanly.
                        let _ = tab_cmd_tx.send(BrowserToRenderer::Shutdown).await;
                        return 0;
                    }
                    Err(e) => {
                        // A malformed message from the browser, or
                        // a dead socket: exit, never try to recover.
                        eprintln!("[pluto-renderer] IPC receive failed: {e}");
                        return 1;
                    }
                }
            }
            event = tab_event_rx.recv() => {
                match event {
                    Some(event) => {
                        if transport.send_message(&event).await.is_err() {
                            // The browser is gone: nothing left to
                            // report to.
                            return 0;
                        }
                    }
                    None => {
                        // The tab thread ended on its own.
                        return 0;
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------------
// Stage 13 (M5 forms): focus, keys, editing, submission, caret.
// ------------------------------------------------------------------

/// Sync the form pseudo-class sets (`:valid` / `:invalid` /
/// `:required` / `:optional` / `:disabled` / `:checked` /
/// `:read-only`) from the live `Dom` into `element_state`
/// (Stage 13 Rec 8). Called at the top of every `restyle`, so a
/// value edit that flips validity re-matches selectors on the
/// next layout pass. Validity itself is computed by the same
/// `pluto_js::bindings::forms::validity_of` the JS bindings use —
/// one rule, two callers.
fn sync_form_pseudo_state(state: &mut TabState) {
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    let dom = doc.dom();
    let Some(root) = dom.root() else {
        return;
    };
    let shared = crate::js_host::SharedHost(Rc::clone(&state.host));
    let host: &dyn pluto_js::DomHost = &shared;
    let mut invalid = HashSet::new();
    let mut required = HashSet::new();
    let mut disabled = HashSet::new();
    let mut checked = HashSet::new();
    let mut read_only = HashSet::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        stack.extend(dom.children(id).iter().rev());
        if !host.is_form_control(id) && dom.tag(id) != Some("button") {
            continue;
        }
        if dom.attr(id, "required").is_some() {
            required.insert(id);
        }
        if host.is_disabled(id) {
            disabled.insert(id);
        }
        if host.form_checked(id) == Some(true) {
            checked.insert(id);
        }
        if dom.attr(id, "readonly").is_some() {
            read_only.insert(id);
        }
        if pluto_js::bindings::forms::will_validate(host, id)
            && !pluto_js::bindings::forms::validity_of(host, id).valid()
        {
            invalid.insert(id);
        }
    }
    state.element_state.invalid = invalid;
    state.element_state.required = required;
    state.element_state.disabled = disabled;
    state.element_state.checked = checked;
    state.element_state.read_only = read_only;
}

/// Move keyboard focus (Stage 13 Rec 3): updates `state.focused`,
/// the `:focus` set, and the host's `activeElement` mirror, and
/// fires `blur` on the old element then `focus` on the new one
/// (both sync dispatches, so a listener sees the move at once).
/// The caret blink restarts (visible) on every focus change.
async fn set_focus(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    new: Option<NodeId>,
) {
    let old = state.focused;
    if old == new {
        return;
    }
    if let Some(old_id) = old
        && let Some(js) = state.tab_js.as_mut()
    {
        let _ = js.dispatch_event_sync(old_id, "blur", false);
    }
    state.focused = new;
    state.element_state.focus = new.into_iter().collect();
    state.host.lock().unwrap().set_focused(new);
    state.caret_blink_epoch = std::time::Instant::now();
    state.caret_blink_on = true;
    if let Some(new_id) = new
        && let Some(js) = state.tab_js.as_mut()
    {
        let _ = js.dispatch_event_sync(new_id, "focus", false);
    }
    let mut changed: Vec<NodeId> = Vec::new();
    if let Some(old_id) = old {
        changed.push(old_id);
    }
    if let Some(new_id) = new {
        changed.push(new_id);
    }
    let dirty = restyle_dirty_set(state, &changed, pseudo_reach(state, "focus"));
    restyle(state, events, &dirty).await;
}

/// The `tabindex` value of a node (`None` = no `tabindex`
/// attribute; unparseable values count as 0, per spec).
fn tabindex_of(dom: &pluto_html::Dom, id: NodeId) -> Option<i64> {
    dom.attr(id, "tabindex")
        .and_then(|v| v.trim().parse::<i64>().ok().or(Some(0)))
}

/// The Tab-order list (Stage 13 Rec 3): positive-`tabindex`
/// elements first (ascending `tabindex`, DOM order within),
/// then the rest in DOM order. `tabindex="-1"` elements are
/// focusable (click / `focus()`) but never in the Tab order,
/// and disabled controls are excluded entirely.
fn tab_order(doc: &Document) -> Vec<NodeId> {
    let dom = doc.dom();
    let all = focusable_in_order(doc);
    let mut positive: Vec<(i64, usize, NodeId)> = Vec::new();
    let mut rest: Vec<NodeId> = Vec::new();
    for (i, id) in all.into_iter().enumerate() {
        match tabindex_of(dom, id) {
            Some(t) if t > 0 => positive.push((t, i, id)),
            Some(t) if t < 0 => {}
            _ => rest.push(id),
        }
    }
    positive.sort_by_key(|(t, i, _)| (*t, *i));
    positive
        .into_iter()
        .map(|(_, _, id)| id)
        .chain(rest)
        .collect()
}

/// The `code` for a `KeyboardEvent` from its `key` (best effort:
/// physical codes are not available from the shell yet, so the
/// code mirrors the key for named keys and `KeyX` for letters).
fn key_code(key: &str) -> String {
    match key {
        " " => "Space".to_string(),
        "Enter" | "Tab" | "Escape" | "Backspace" | "Delete" | "Home" | "End" | "PageUp"
        | "PageDown" | "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown" => key.to_string(),
        _ => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => {
                    format!("Key{}", c.to_ascii_uppercase())
                }
                _ => key.to_string(),
            }
        }
    }
}

/// Whether `key` is a text control that accepts typed input:
/// `<textarea>`, or a single-line `<input>` of a text-like type.
fn is_text_control(host: &dyn pluto_js::DomHost, key: NodeId) -> bool {
    match host.tag_name(key).as_deref() {
        Some("textarea") => true,
        Some("input") => matches!(
            host.input_type(key).as_deref(),
            Some("text" | "search" | "url" | "tel" | "email" | "password" | "number")
        ),
        _ => false,
    }
}

/// Handle one editing key on a focused text control (Stage 13
/// Rec 2/4): printable keys insert, Backspace/Delete remove,
/// arrows/Home/End move the caret, Ctrl+A selects all, Enter in a
/// `<textarea>` inserts a newline. Mutations fire a sync `input`
/// event and restyle (the value text is part of the layout, and
/// the caret restarts visible). Returns true when the key was
/// consumed (no further default action).
async fn handle_edit_key(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    focused: NodeId,
    key: &str,
    modifiers: pluto_ipc::Modifiers,
) -> bool {
    let is_textarea;
    {
        let shared = crate::js_host::SharedHost(Rc::clone(&state.host));
        let host: &dyn pluto_js::DomHost = &shared;
        if !is_text_control(host, focused) {
            return false;
        }
        is_textarea = host.tag_name(focused).as_deref() == Some("textarea");
    }
    // Ctrl/Meta chords are not text (except Ctrl+A = select all).
    if modifiers.ctrl || modifiers.meta {
        if (key == "a" || key == "A") && !modifiers.alt {
            let len = {
                let host = state.host.lock().unwrap();
                host.form_value(focused)
                    .map(|v| v.chars().count())
                    .unwrap_or(0)
            };
            state
                .host
                .lock()
                .unwrap()
                .set_form_selection(focused, 0, len);
            state.caret_blink_epoch = std::time::Instant::now();
            restyle(state, events, &[focused]).await;
        }
        return false;
    }
    let mut inserted: Option<String> = None;
    match key {
        "Backspace" => {
            state.host.lock().unwrap().delete_form_text(focused, true);
        }
        "Delete" => {
            state.host.lock().unwrap().delete_form_text(focused, false);
        }
        "ArrowLeft" => {
            let (start, end) = state
                .host
                .lock()
                .unwrap()
                .form_selection(focused)
                .unwrap_or((0, 0));
            let at = if modifiers.shift { end } else { start.min(end) };
            let at = at.saturating_sub(1);
            let (s, e) = if modifiers.shift {
                (start.min(at), start.max(at))
            } else {
                (at, at)
            };
            state.host.lock().unwrap().set_form_selection(focused, s, e);
            state.caret_blink_epoch = std::time::Instant::now();
            restyle(state, events, &[focused]).await;
            return true;
        }
        "ArrowRight" => {
            let len = {
                let host = state.host.lock().unwrap();
                host.form_value(focused)
                    .map(|v| v.chars().count())
                    .unwrap_or(0)
            };
            let (start, end) = state
                .host
                .lock()
                .unwrap()
                .form_selection(focused)
                .unwrap_or((0, 0));
            let at = if modifiers.shift { end } else { start.max(end) };
            let at = (at + 1).min(len);
            let (s, e) = if modifiers.shift {
                (start.min(at), start.max(at))
            } else {
                (at, at)
            };
            state.host.lock().unwrap().set_form_selection(focused, s, e);
            state.caret_blink_epoch = std::time::Instant::now();
            restyle(state, events, &[focused]).await;
            return true;
        }
        "Home" => {
            state.host.lock().unwrap().set_form_selection(focused, 0, 0);
            state.caret_blink_epoch = std::time::Instant::now();
            restyle(state, events, &[focused]).await;
            return true;
        }
        "End" => {
            let len = {
                let host = state.host.lock().unwrap();
                host.form_value(focused)
                    .map(|v| v.chars().count())
                    .unwrap_or(0)
            };
            state
                .host
                .lock()
                .unwrap()
                .set_form_selection(focused, len, len);
            state.caret_blink_epoch = std::time::Instant::now();
            restyle(state, events, &[focused]).await;
            return true;
        }
        "Enter" if is_textarea => {
            state.host.lock().unwrap().insert_form_text(focused, "\n");
            inserted = Some("\n".to_string());
        }
        _ => {
            // A single printable character inserts; anything else
            // (arrows handled above, function keys, Tab) falls
            // through to the default action below.
            if key.chars().count() == 1 && !modifiers.alt {
                state.host.lock().unwrap().insert_form_text(focused, key);
                inserted = Some(key.to_string());
            } else {
                return false;
            }
        }
    }
    // The mutation landed: fire `input` (listeners read the new
    // value off the control) and restyle so the painted text and
    // the caret move.
    if let Some(js) = state.tab_js.as_mut() {
        let _ = js.dispatch_typed_event_sync(
            focused,
            "input",
            true,
            TypedEventKind::Input { data: inserted },
        );
    }
    state.caret_blink_epoch = std::time::Instant::now();
    restyle(state, events, &[focused]).await;
    true
}

/// Percent-encode one `application/x-www-form-urlencoded` value:
/// alphanumerics + `-_.` verbatim, space as `+`, the rest `%XX`.
fn form_urlencode(value: &str) -> String {
    let mut out = String::new();
    for &b in value.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Encode an entry list as `application/x-www-form-urlencoded`.
fn encode_urlencoded(entries: &[(String, String)]) -> Vec<u8> {
    entries
        .iter()
        .map(|(n, v)| format!("{}={}", form_urlencode(n), form_urlencode(v)))
        .collect::<Vec<_>>()
        .join("&")
        .into_bytes()
}

/// Encode an entry list as `multipart/form-data` with a fresh
/// boundary (returns body + full `Content-Type` value).
fn encode_multipart(entries: &[(String, String)]) -> (Vec<u8>, String) {
    let boundary = format!(
        "----pluto-form-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id()
    );
    let mut body = Vec::new();
    for (name, value) in entries {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}

/// Encode an entry list as `text/plain` (`name=value` lines).
fn encode_text_plain(entries: &[(String, String)]) -> Vec<u8> {
    entries
        .iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("\r\n")
        .into_bytes()
}

/// First control in `form` that fails constraint validation
/// (Stage 13 Rec 8), in document order — `reportValidity`
/// focuses and reports this one, and submission stops here.
fn first_invalid_control(state: &TabState, form: NodeId) -> Option<NodeId> {
    let shared = crate::js_host::SharedHost(Rc::clone(&state.host));
    let host: &dyn pluto_js::DomHost = &shared;
    host.form_controls(form).into_iter().find(|&control| {
        pluto_js::bindings::forms::will_validate(host, control)
            && !pluto_js::bindings::forms::validity_of(host, control).valid()
    })
}

/// Submit a form (Stage 13 Rec 6/7/8): validation gate first
/// (first invalid control gets an `invalid` event + focus, no
/// navigation), then the cancelable `submit` event
/// (`preventDefault` blocks navigation), then the entry list is
/// encoded and navigated THROUGH THE EXISTING LOADER (same
/// Stage 9 gates as a link click) via `start_navigation_with_body`.
async fn submit_form(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    form: NodeId,
    submitter: Option<NodeId>,
) {
    // Validation gate: report the first invalid control and stop.
    if let Some(invalid) = first_invalid_control(state, form) {
        if let Some(js) = state.tab_js.as_mut() {
            let _ = js.dispatch_event_sync(invalid, "invalid", false);
        }
        set_focus(state, events, Some(invalid)).await;
        return;
    }
    // Cancelable `submit` event (bubbles, per spec).
    let not_prevented = match state.tab_js.as_mut() {
        Some(js) => js.dispatch_event_sync(form, "submit", true).unwrap_or(true),
        None => true,
    };
    if !not_prevented {
        return;
    }
    let (entries, action, method, enctype, target) = {
        let shared = crate::js_host::SharedHost(Rc::clone(&state.host));
        let host: &dyn pluto_js::DomHost = &shared;
        let entries = host.form_entries(form, submitter);
        let action = host.get_attribute(form, "action").unwrap_or_default();
        let method = host
            .get_attribute(form, "method")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let enctype = host
            .get_attribute(form, "enctype")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let target = host.get_attribute(form, "target").unwrap_or_default();
        (entries, action, method, enctype, target)
    };
    // Only `_self` (or no target) navigates this tab; other
    // targets (`_blank`, named frames) are not opened in M5.
    if !target.is_empty() && target != "_self" {
        if !handle_frame_form_target(state, events, &target, form, submitter).await { return; }
        return;
    }
    if !state.frame_sandbox.forms_allowed() { eprintln!("[pluto] form blocked by sandbox"); return; }
    // Record 106: a form's action resolves against the effective
    // base (the `<base>` URL); an empty action submits to the
    // effective base itself.
    let base_url = state
        .document
        .as_ref()
        .map(|doc| doc.effective_base_url().to_string())
        .unwrap_or_default();
    let url = if action.trim().is_empty() {
        base_url.clone()
    } else {
        pluto_html::resolve_url(&base_url, action.trim())
    };
    let method = if method == "post" { "post" } else { "get" };
    if method == "get" {
        // GET: entries ride the query string; the fragment (if
        // any) stays last.
        let query = String::from_utf8_lossy(&encode_urlencoded(&entries)).into_owned();
        let mut url = url;
        if !query.is_empty() {
            let (head, frag) = match url.split_once('#') {
                Some((h, f)) => (h.to_string(), Some(f.to_string())),
                None => (url.clone(), None),
            };
            url = if head.contains('?') {
                format!("{head}&{query}")
            } else {
                format!("{head}?{query}")
            };
            if let Some(f) = frag {
                url = format!("{url}#{f}");
            }
        }
        start_navigation(state, url);
    } else {
        let (body, content_type) = match enctype.as_str() {
            "multipart/form-data" => encode_multipart(&entries),
            "text/plain" => (encode_text_plain(&entries), "text/plain".to_string()),
            _ => (
                encode_urlencoded(&entries),
                "application/x-www-form-urlencoded".to_string(),
            ),
        };
        start_navigation_with_body(
            state,
            url,
            Some(page::PostBody {
                bytes: body,
                content_type,
            }),
            false,
            None,
            false,
            (0.0, 0.0),
            false,
        );
    }
}

/// Reset a form (Stage 13 Rec 6/7): cancelable `reset` event;
/// `preventDefault` keeps the current values, otherwise the
/// seeded defaults return and the form restyles.
async fn reset_form_action(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    form: NodeId,
) {
    let not_prevented = match state.tab_js.as_mut() {
        Some(js) => js.dispatch_event_sync(form, "reset", true).unwrap_or(true),
        None => true,
    };
    if !not_prevented {
        return;
    }
    state.host.lock().unwrap().reset_form(form);
    let shared = crate::js_host::SharedHost(Rc::clone(&state.host));
    let controls = shared.form_controls(form);
    restyle(state, events, &controls).await;
}

/// Enter on a focused control (Stage 13 Rec 6): a submit button
/// submits its form, a reset button resets it, Enter in a
/// single-line text input submits its form, Enter in a
/// `<textarea>` is editing (handled by `handle_edit_key`).
/// Returns true when the key was consumed.
async fn submit_on_enter(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    focused: NodeId,
) -> bool {
    let shared = crate::js_host::SharedHost(Rc::clone(&state.host));
    let host: &dyn pluto_js::DomHost = &shared;
    let tag = host.tag_name(focused);
    let input_type = host.input_type(focused);
    let (form, is_submit, is_reset) = match tag.as_deref() {
        Some("button") => {
            let ty = host
                .get_attribute(focused, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let is_submit = ty.is_empty() || ty == "submit";
            let is_reset = ty == "reset";
            (host.form_owner(focused), is_submit, is_reset)
        }
        Some("input") => match input_type.as_deref() {
            Some("submit") => (host.form_owner(focused), true, false),
            Some("reset") => (host.form_owner(focused), false, true),
            Some("button") => (None, false, false),
            _ => (host.form_owner(focused), false, false),
        },
        _ => (None, false, false),
    };
    let Some(form) = form else {
        return false;
    };
    if is_reset {
        reset_form_action(state, events, form).await;
        return true;
    }
    if is_submit {
        submit_form(state, events, form, Some(focused)).await;
        return true;
    }
    // Enter in a text-like input submits the form (the
    // single-text-input / implicit-submission rule, simplified:
    // any text input Enter submits when a form owns it).
    if tag.as_deref() == Some("input") && is_text_control(host, focused) {
        submit_form(state, events, form, None).await;
        return true;
    }
    false
}

// ------------------------------------------------------------------
// Stage 13 (M5 forms): caret painting.
// ------------------------------------------------------------------

/// Whether the caret blink is currently in its visible half
/// (~530 ms on / ~530 ms off, from the last focus change or edit).
fn caret_blink_on(state: &TabState) -> bool {
    (state.caret_blink_epoch.elapsed().as_millis() / 530).is_multiple_of(2)
}

/// Caret + selection paint items for the focused text control
/// (Stage 13 Rec 4), or `None` when no caret is shown (no focus,
/// not a text control, window unfocused, blink off). The caret's
/// x is read off the control's shaped glyphs when the text is a
/// single visual line (Stage 25): the glyphs carry the alignment
/// and the proportional advances, so the caret sits at the real
/// text end — the old left-edge + 7px-per-char guess lagged it by
/// ~16px on a 10-char string and pinned it left under a centered
/// ancestor. Multi-line text keeps the guess (the actor returns
/// `None` there), as does a dead layout actor.
async fn caret_display_items(state: &mut TabState) -> Vec<pluto_paint::DisplayItem> {
    let Some(focused) = state.focused else {
        return Vec::new();
    };
    if !state.window_focused || !caret_blink_on(state) {
        return Vec::new();
    }
    let shared = crate::js_host::SharedHost(Rc::clone(&state.host));
    let host: &dyn pluto_js::DomHost = &shared;
    if !is_text_control(host, focused) {
        return Vec::new();
    }
    // The host lock lives in a block: the guard must end before
    // the actor round trips below (a `std::MutexGuard` held
    // across an `await` would stall the worker).
    let (geometry, value, sel_start, sel_end) = {
        let mut host_mut = state.host.lock().unwrap();
        let Some(geometry) = host_mut.geometry(focused) else {
            return Vec::new();
        };
        let value = host_mut.form_value(focused).unwrap_or_default();
        let (sel_start, sel_end) = host_mut.form_selection(focused).unwrap_or((0, 0));
        (geometry, value, sel_start, sel_end)
    };
    const CHAR_W: f32 = 7.0;
    const LINE_H: f32 = 16.0;
    const PAD_X: f32 = 2.0;
    const PAD_Y: f32 = 2.0;
    const CARET_H: f32 = 14.0;
    // Single-line controls centre the caret vertically; a
    // textarea's caret walks lines (row = newlines before it).
    let is_textarea = {
        let shared = crate::js_host::SharedHost(Rc::clone(&state.host));
        shared.tag_name(focused).as_deref() == Some("textarea")
    };
    // The glyph-based x applies only on the first line: a caret
    // after a newline walks lines the actor cannot map a char
    // count onto (wrapping breaks the row mapping), so a
    // multi-line caret keeps the guess.
    let row = value.chars().take(sel_end).filter(|&c| c == '\n').count();
    let caret_chars = value.chars().count().min(sel_end);
    let guess_x = geometry.x as f32 + PAD_X + caret_chars as f32 * CHAR_W;
    let glyph_x = if row == 0 {
        caret_x(state, focused, caret_chars).await
    } else {
        None
    };
    let x = glyph_x
        .unwrap_or(guess_x)
        .min(geometry.x as f32 + geometry.width as f32 - 3.0);
    let y = if is_textarea {
        geometry.y as f32 + PAD_Y + row as f32 * LINE_H
    } else {
        geometry.y as f32 + ((geometry.height as f32 - CARET_H).max(0.0) / 2.0)
    };
    let mut items = Vec::new();
    // Selection first (under the caret): single-line only — a
    // multi-line selection rect is a follow-up, not a guess.
    if sel_start != sel_end && !is_textarea {
        let start_chars = value.chars().count().min(sel_start);
        let start_guess_x = geometry.x as f32 + PAD_X + start_chars as f32 * CHAR_W;
        let sx = if row == 0 {
            caret_x(state, focused, start_chars)
                .await
                .unwrap_or(start_guess_x)
        } else {
            start_guess_x
        };
        let sw = (x - sx).max(0.0);
        items.push(pluto_paint::DisplayItem::SelectionRect {
            x: sx,
            y,
            width: sw,
            height: CARET_H,
            color: [0.0, 0.47, 0.84, 0.4],
        });
    }
    items.push(pluto_paint::DisplayItem::Caret {
        x,
        y,
        height: CARET_H,
        color: [0.0, 0.0, 0.0, 1.0],
    });
    items
}

/// The caret's page-x after `chars` characters of a text
/// control's value, from the layout actor's shaped glyphs
/// (Stage 25 — see [`LayoutTree::caret_x`]); `None` when the
/// actor is gone or the text is not a single visual line.
async fn caret_x(state: &TabState, id: NodeId, chars: usize) -> Option<f32> {
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::CaretX {
            id,
            chars,
            reply: reply_tx,
        })
        .is_err()
    {
        return None;
    }
    reply_rx.await.ok().flatten()
}

/// A display list with the caret items appended (Stage 13 Rec 4):
/// the cached `last_display` stays caret-free, so the blink tick
/// can re-derive it from the base each phase.
async fn with_caret(state: &mut TabState, base: Arc<DisplayList>) -> Arc<DisplayList> {
    let items = caret_display_items(state).await;
    if items.is_empty() {
        return base;
    }
    let mut list = (*base).clone();
    for item in items {
        list.push(item);
    }
    Arc::new(list)
}

/// Start a navigation: cancel the previous load (its token and its
/// task — a slow fetch no longer blocks the command loop), get a
/// fresh realm for the new document, then spawn the load as a
/// `spawn_local` task on the tab thread's runtime. The old page
/// stays visible until the new list lands; a stale outcome is
/// discarded by epoch in `handle_nav_outcome`.
fn start_navigation(state: &mut TabState, url: String) {
    start_navigation_with_body(state, url, None, false, None, false, (0.0, 0.0), false);
}

/// Start a navigation with the history semantics attached (Stage
/// 16 Phase 3, Rec 8): `replace` (no new history entry —
/// `location.replace()`), `state_json` (the session-history state
/// to restore into the fresh realm — `Some` for a Back/Forward
/// traversal or a reload of a stateful entry, `None` for a fresh
/// navigation, whose `history.state` is `null`), `traversal`
/// (a Back/Forward traversal fires `popstate` after the commit;
/// a reload restores the state but fires none), and `scroll` (the
/// viewport scroll to restore — the entry's saved scroll for a
/// traversal / reload, `(0.0, 0.0)` for a fresh navigation; the
/// worker's layout mirror must match the shell's compositor, or
/// fixed / sticky elements lay out at the wrong offset).
// Record 116: the eighth parameter (`no_referrer`) pushes
// this past clippy's 7-argument limit — the same allow the
// other navigation entry points carry (`page.rs`).
#[allow(clippy::too_many_arguments)]
fn start_navigation_with_body(
    state: &mut TabState,
    url: String,
    post_body: Option<page::PostBody>,
    replace: bool,
    state_json: Option<String>,
    traversal: bool,
    scroll: (f32, f32),
    // Record 116: the navigation came from a `window.open`
    // with `noreferrer` (via `CommitNavigation`) — the
    // document fetch sends no `Referer`. Every other caller
    // passes false.
    no_referrer: bool,
) {
    // Stage 9 Rec 11: visiting an origin extends its
    // permission grants (they expire after ~90 days of
    // non-visit). Opaque origins are skipped by `note_visit`.
    if let Some(backends) = &state.tab_backends {
        use pluto_js::bindings::permissions::PermissionsBackend;
        backends
            .permissions
            .note_visit(&pluto_ipc::Origin::from_url(&url));
    }
    if let Some(token) = state.nav_cancel.take() {
        token.cancel();
    }
    // Record 157: the old page's late async scripts die with
    // the navigation — their fetches must not hold per-origin
    // cap slots (or execute) under the new page.
    if let Some(token) = state.late_script_cancel.take() {
        token.cancel();
    }
    if let Some(handle) = state.load_handle.take() {
        handle.abort();
    }
    // Record 138 (M10 Rec 4): a new navigation abandons any
    // pending download offer — its body is dropped here, and
    // the shell closes the prompt when this navigation commits
    // (or fails), cancelling the queued record. An accept that
    // races the abandon gets `DownloadGone` (see
    // `handle_single_command`), so the shell never waits on a
    // stream that will never come.
    state.pending_download = None;
    kill_all_frames(state);
    if let Some(context) = state.pending_frame_context.take() { apply_frame_context(state, context); }
    state.document_url = url.clone();
    state.document_origin = compute_document_origin(state, &url);
    state.nav_epoch += 1;
    state.parent_nav_epoch.store(state.nav_epoch, std::sync::atomic::Ordering::SeqCst);
    let epoch = state.nav_epoch;
    // Record 166: the service worker manager learns the
    // client URL + controller before the load starts (so
    // subresources route correctly), and kicks the navigation
    // update check for the controlling registration.
    // Record 171: a no-JS view is never a service-worker
    // client — no registration, no fetch interception.
    if state.scripting {
        pluto_js::bindings::service_worker::SwManager::global().note_navigation(
            state.tab_id,
            &url,
            state
                .sw_bypass_backend
                .clone()
                .map(|b| b as std::sync::Arc<dyn pluto_js::FetchBackend>),
        );
    }
    // Stage 18 (M9 stage 3): a navigation drops the old page's
    // highlight — its node id dies with the document. Best
    // effort, like the other fire-and-forget job sends: a dead
    // actor drops it, and the shell clears its own selection on
    // `DidCommit` too.
    let _ = state.layout_tx.send(LayoutJob::SetHighlight { id: None });
    // Text selection (highlight round): a navigation drops
    // the old page's selection with its highlight — stale
    // points would highlight the wrong text on the new page.
    let _ = state
        .layout_tx
        .send(LayoutJob::SetTextSelection { selection: None });
    state.text_selection = None;
    // M10 Rec 6: a navigation drops the old page's find
    // search with its highlight — the matches belong to the
    // old document, and the rebuild of the new page must not
    // re-run the old query (the actor's rebuild carry-over
    // only re-runs a query the tree still holds, and this
    // clear runs before the new tree builds).
    let _ = state.layout_tx.send(LayoutJob::FindClear);
    state.nav_replace = replace;
    state.pending_popstate = if traversal {
        Some(state_json.clone())
    } else {
        None
    };
    let token = CancellationToken::new();
    state.nav_cancel = Some(token.clone());
    // Stage 9 Rec 15: the navigation's referrer is the current
    // document (link-click behaviour). The loader keeps it as the
    // referrer context until the new document's response
    // re-points it; with no document yet (first load) no Referer
    // is sent. (Typed-URL navigations cannot be told apart from
    // link navigations here — see `service::referer_for_request`.)
    if let Some(doc) = &state.document {
        state.fetch_source.set_referrer_document(doc.base_url());
    }
    // Perf (Stage 8 Rec 5): a navigation — address bar, reload,
    // or link click — starts the first-paint clock here, not just
    // in the shell's `commit` (link clicks bypass `commit`).
    if let Ok(mut counters) = perf::global().lock() {
        counters.note_navigation_start();
    }
    // A new page drops the old page's input state: hover/active/
    // focus chains and any in-flight wheel gesture belong to node
    // ids that no longer exist.
    state.hovered.clear();
    state.last_cursor_kind = CursorKind::Default;
    state.active_element = None;
    state.pointer_down_target = None;
    state.focused = None;
    state.wheel_chain.clear();
    state.wheel_idle_ticks = 0;
    // Stage 11 Rec 1/7/8: a new page drops the old page's image
    // state (in-flight fetches are stale — their outcomes carry
    // the old epoch), its favicon, and its title (re-emitted when
    // the new page's title is read after the first submit).
    state.images.note_navigation();
    state.favicon_url = None;
    state.favicon_resource = None;
    state.last_title = String::new();
    state.document_epoch = None;
    state.last_display = None;
    state.devtools_highlight = None;
    // Stage 19 (M9 stage 4): a navigation drops the old page's
    // overrides with its highlight — their node ids die with
    // the document, and the reset-on-navigation default is the
    // conservative one until Joel decides on persistence.
    state.devtools_overrides.clear();
    state.last_image_map = ImageMap::new();
    state.last_canvas_announced.clear();
    state.animation_visible.clear();
    state.animation_geometry_pending.clear();
    // Record 103: a new page drops the old page's pending lazy
    // geometry replies (their node ids belong to the old DOM).
    state.lazy_geometry_pending.clear();
    // The shell resets its scroll on commit; mirror it here (the
    // viewport scroll is mirrored, not messaged — see
    // `viewport_scroll`). A traversal / reload restores the
    // entry's saved scroll instead (Stage 16 Phase 3, Rec 8 —
    // finisher); the shell restores the same scroll into its
    // compositor when the new list lands, so the two agree.
    state.viewport_scroll = scroll;
    // M6 Phase 3 (Rec 11/12): navigation clears running
    // animations/transitions, sampled values, the computed-style
    // cache, and pending fonts — the new document starts clean
    // and fetches its own faces.
    state.pending_fonts.clear();
    state.font_fetch_urls.clear();
    state.font_inflight = 0;
    state.font_face_status.clear();
    publish_fonts_state(state);
    state.host.lock().unwrap().clear_animations();
    if let Some(backend) = &state.fetch_backend {
        backend.set_epoch(epoch);
        set_fetch_backend_for_navigation(state, backend, &url);
    }
    if let Some(backend) = &state.sw_bypass_backend {
        backend.set_epoch(epoch);
        set_fetch_backend_for_navigation(state, backend, &url);
    }
    // Fresh realm per navigation (fresh globals, fresh wrapper
    // cache, cleared queues, bumped epoch). A failed recreation
    // keeps the old realm — the load still runs, scripts just
    // execute in the old realm; logged, not fatal.
    // Record 171: a no-JS tab never creates the realm at all —
    // `tab_js` stays `None` for the tab's whole life, which is
    // what keeps QuickJS (and the media stack behind it) out
    // of the view entirely.
    if state.scripting {
        let js = state.tab_js();
        if js.navigate().is_err() {
            eprintln!("[pluto] realm recreation failed for navigation to {url}");
        }
        // A traversal / stateful reload restores the entry's state
        // into the fresh realm before any script runs, so the new
        // document's scripts read the right `history.state`.
        if let Some(state_json) = state_json {
            state.tab_js().set_history_state(Some(state_json));
        }
    }
    if let Some(backend) = &state.fetch_backend {
        set_fetch_backend_for_navigation(state, backend, &url);
    }
    if let Some(backend) = &state.sw_bypass_backend {
        set_fetch_backend_for_navigation(state, backend, &url);
    }
    eprintln!("[pluto] worker fetching {url} (epoch {epoch})");
    // The host's viewport / element state for this navigation; the
    // parser itself is created by the load (it knows the final URL
    // after redirects) and the runner attaches the host to its
    // shared `Dom` via `parser_created` before the first chunk is
    // fed — the tab thread never constructs a parser of its own.
    {
        let mut host = state.host.lock().unwrap();
        host.set_viewport(state.css_viewport());
        host.begin_navigation(&url);
        host.set_document_origin_override(Some(state.document_origin.clone()));
        host.set_resolution_base(resolution_base_for_navigation(state, &url));
        host.set_frame_sandbox_tokens(state.frame_sandbox.present, state.frame_sandbox.tokens());
        host.set_frame_tree_info(state.frame_context.as_ref().map(|c| pluto_js::host::FrameTreeInfo { parent_origin: c.parent_origin.clone(), top_origin: c.top_origin.clone(), depth: c.depth }));
        if let Some(context) = &state.frame_context { host.set_window_name_from_frame(&context.name); }
        host.set_element_state(state.element_state.clone());
    }
    let fetch_source = state.fetch_source.clone();
    let exec_tx = state.exec_tx.clone();
    let outcome_tx = state.load_outcome_tx.clone();
    let host = Rc::clone(&state.host);
    // Stage 11 Rec 1/9: the load reports image discoveries and
    // document-fetch progress to the tab thread's sinks; the tab
    // thread owns the image pipeline, the shell owns the bar.
    // Stage 12 Rec 1: the load also pre-fetches module import
    // graphs into the fresh realm's store (`navigate()` above
    // replaced it — grab it after, not before).
    let module_sources = if state.scripting {
        Some(state.tab_js().module_sources())
    } else {
        None
    };
    let sinks = page::LoadSinks {
        images: Some(state.image_request_tx.clone()),
        progress: Some(state.progress_tx.clone()),
        module_sources,
        scripting: state.scripting,
        // Record 124 (M10 Rec 2): the load reports a meta CSP
        // to the shell through this sender (broker mode).
        events: Some(state.events.clone()),
        // Record 150: the load sends a first-paint partial
        // document here when `<body>` is created, mid-stream.
        partial_tx: Some(outcome_tx.clone()),
        frame: frame_load_context(state, &url),
    };
    let tab_id = state.tab_id;
    let scripting = state.scripting;
    let viewport = state.css_viewport();
    // Stage 13 Rec 11: the previous document's URL is the
    // referrer for the mixed-download check (the broker owns the
    // loader-side referrer context in broker mode).
    let referrer = state
        .document
        .as_ref()
        .map(|doc| doc.base_url().to_string())
        .unwrap_or_default();
    let srcdoc = if url == "about:srcdoc" { state.pending_srcdoc.take() } else { None };
    let handle = tokio::task::spawn_local(async move {
        let hooks = crate::js_host::LoadHooks::with_scripting(epoch, exec_tx, host, scripting);
        let outcome = if let Some((html, base_url)) = srcdoc {
            page::load_html_document(&fetch_source, html, "about:srcdoc".to_string(), base_url, token, Some(Box::new(hooks)), sinks, tab_id, epoch, viewport).await
        } else { page::load_page_cancellable_with_hooks(
            &fetch_source,
            url.clone(),
            token,
            Some(Box::new(hooks)),
            sinks,
            tab_id,
            epoch,
            viewport,
            post_body,
            &referrer,
            no_referrer,
        )
        .await };
        let outcome = match outcome {
            Ok(page::PageLoad::Document(document, final_url)) => LoadOutcome::Loaded {
                epoch,
                document,
                final_url,
            },
            // Record 138 (M10 Rec 4): a download resolves here,
            // not as a failure — the body rides to the tab thread,
            // which offers it to the shell for the prompt.
            Ok(page::PageLoad::Download {
                prompt,
                body,
                final_url,
                ..
            }) => LoadOutcome::Download {
                epoch,
                prompt,
                body,
                final_url,
            },
            Err(reason) => LoadOutcome::Failed { epoch, url, reason },
        };
        let _ = outcome_tx.send(outcome);
    });
    state.load_handle = Some(handle);
}

/// A navigation finished: commit the document and lay it out at the
/// current viewport (a resize mid-fetch is honoured here), or render
/// the error page through the same pipeline and report the reason.
/// The document moves to the layout actor, which retains it (and the
/// tree) for later resizes, hit-tests, and container scrolls.
/// A stale outcome (a load cancelled after it sent its result) is
/// discarded by epoch — the old page never commits.
async fn handle_nav_outcome(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    outcome: LoadOutcome,
) {
    let epoch = match &outcome {
        LoadOutcome::Loaded { epoch, .. }
        | LoadOutcome::Partial { epoch, .. }
        | LoadOutcome::Download { epoch, .. }
        | LoadOutcome::Failed { epoch, .. } => *epoch,
    };
    if epoch != state.nav_epoch {
        eprintln!("[pluto] discarding stale navigation outcome (epoch {epoch})");
        return;
    }
    // Record 150: a first-paint partial commits the document-so-far
    // and lays it out, but the load is still running — the outcome
    // does NOT clear the load handle or the nav cancel, touches no
    // history, and emits no DidCommit. The final Loaded outcome
    // replaces it.
    if let LoadOutcome::Partial { document, .. } = outcome {
        state.document = Some((*document).clone());
        state.document_epoch = Some(epoch);
        layout_and_submit(
            state,
            events,
            Some(*document),
            false,
            std::time::Instant::now(),
        )
        .await;
        return;
    }
    state.nav_cancel = None;
    state.load_handle = None;
    // Stage 9 Rec 5: persist the HSTS store (entries may have
    // been recorded during this navigation's fetches) and the
    // HTTPS-only state after every completed navigation.
    // Stage 13 Rec 9: same for the cookie jar — a login taken in
    // during this navigation survives a restart (session cookies
    // are stripped before the write). Skipped in broker mode
    // (Stage 13 Rec 11): the broker owns the jar + HSTS store.
    if state.broker_handle.is_none() {
        crate::security::save_from(&state.loader);
        crate::cookies::save_from(&state.loader);
    }
    match outcome {
        LoadOutcome::Loaded {
            document,
            final_url,
            ..
        } => {
            eprintln!("[pluto] worker fetched {final_url}");
            eprintln!(
                "[pluto-worker] nav outcome loaded epoch={} url={}",
                epoch, final_url
            );
            // Stage 10 Rec 3: a committed URL is visited from now
            // on — record it before laying out, so the new page's
            // own links to it already match `:visited`.
            state
                .visited_urls
                .insert(visited_key(&final_url).to_string());
            state.document = Some((*document).clone());
            state.document_epoch = Some(epoch);
            // Record 106: the fetch backend resolves `fetch()`
            // URLs against the committed document's effective
            // base (the `<base>` URL) from here on.
            if let Some(backend) = &state.fetch_backend {
                backend.set_effective_base_url(document.effective_base_url());
            }
            // Record 166: redirects landed — the service worker
            // client's URL/controller follow the final URL.
            pluto_js::bindings::service_worker::SwManager::global()
                .set_client_url(state.tab_id, &final_url);
            // Stage 11 Rec 7 + record 159: determine the favicon
            // now that the document is committed — link[rel=icon],
            // else the origin's /favicon.ico. Every commit: an
            // icon the scanner already fetched is adopted, a
            // failed one is retried — never blacklisted.
            maybe_request_favicon(state, events, &final_url).await;
            // M6 Phase 3 (Rec 12): the committed document's
            // `@font-face` sources fetch through the loader now.
            maybe_request_font_faces(state);
            // On-box fixes round: the committed document's CSS
            // `background-image` URLs fetch through the image
            // pipeline now (see `maybe_request_background_images`
            // — nothing ever requested them before).
            maybe_request_background_images(state);
            // Site-compat round + Record 154: stylesheets that
            // timed out or failed during the load re-fetch after
            // commit and restyle the page on arrival, instead of
            // never landing / staying unstyled for the session.
            maybe_fetch_pending_stylesheets(state);
            // Record 157: async scripts still in flight at end
            // of parse fetch after commit and execute on
            // arrival, in arrival order. Loading settles HERE —
            // document + defer + `DOMContentLoaded` are done
            // (the load task ran them before this outcome), so
            // `DidCommit` below clears the "Loading… N bytes"
            // status without waiting for async chunks queued
            // behind the per-origin cap; late execution never
            // re-enters the load state.
            maybe_fetch_pending_async_scripts(state);
            if !emit_tab(
                events,
                RendererToBrowser::DidCommit {
                    // Stage 16 Phase 3, Rec 9 (finisher): the
                    // committed URL is the realm's effective URL — a
                    // same-document fragment change during the load
                    // (a script setting `location.hash` during the
                    // first parse) moves the realm's URL before the
                    // commit lands, and the entry must carry the
                    // fragment; the fetch-side URL has none.
                    url: {
                        let host_url = state.host.lock().unwrap().document_url();
                        match host_url {
                            Some(u) if same_document_url(&u, &final_url) => u,
                            _ => final_url.clone(),
                        }
                    },
                    status: format!("Loaded {final_url}"),
                    // Stage 16 Phase 3, Rec 8 (finisher): the shell
                    // replaces the current entry in place on a
                    // `location.replace()` commit instead of pushing.
                    replace: state.nav_replace,
                    epoch,
                    // Record 100: the committed document's
                    // `<meta http-equiv="refresh">`, if any — the
                    // shell schedules the redirect. Record 106: it
                    // resolves against the document's effective base.
                    meta_refresh: crate::page::find_meta_refresh(document.as_ref()),
                },
            )
            .await
            {
                return;
            }
            eprintln!("[pluto-worker] did commit url={}", final_url);
            layout_and_submit(
                state,
                events,
                Some(*document),
                false,
                std::time::Instant::now(),
            )
            .await;
            emit_frame_loaded(state, events, &final_url, epoch).await;
            sync_frames(state, events).await;
            // Stage 16 Phase 3, Rec 8 (finisher): a traversal's
            // `popstate` fires after the commit — the state was
            // restored into the fresh realm at navigation start.
            // A failed traversal load fires none (the error page
            // has no realm state to report); a stale outcome never
            // reaches here (the epoch guard above returns first).
            if let Some(state_json) = state.pending_popstate.take()
                && let Some(js) = state.tab_js.as_mut()
            {
                js.dispatch_popstate(state_json);
            }
        }
        LoadOutcome::Download {
            prompt,
            body,
            final_url,
            ..
        } => {
            // Record 138 (M10 Rec 4): the navigation resolved to
            // a download — no document commits, no error page,
            // no history entry: the tab keeps showing its current
            // page, and the shell prompts for the save. The body
            // stays in the worker until the shell answers.
            eprintln!(
                "[pluto-worker] nav outcome download epoch={epoch} url={final_url} file={}",
                prompt.filename
            );
            // A second offer replaces the first: the old body is
            // dropped, and the shell is told its offer is gone
            // (its prompt closes; the record fails — it never
            // streams).
            if let Some(old) = state.pending_download.take() {
                let _ = emit_tab(
                    events,
                    RendererToBrowser::DownloadGone {
                        download_id: old.download_id,
                    },
                )
                .await;
            }
            let download_id = state.next_download_id;
            state.next_download_id += 1;
            let offer = RendererToBrowser::DownloadOffered {
                download_id,
                url: final_url.clone(),
                filename: prompt.filename.clone(),
                origin: prompt.origin.clone(),
                size: prompt.size,
                needs_keep_confirmation: prompt.needs_keep_confirmation,
                epoch,
            };
            state.pending_download = Some(PendingDownload {
                download_id,
                prompt,
                body,
            });
            let _ = emit_tab(events, offer).await;
        }
        LoadOutcome::Failed { url, reason, .. } => {
            eprintln!("[pluto] worker fetch failed: {reason}");
            eprintln!(
                "[pluto-worker] nav outcome failed epoch={} url={} reason={}",
                epoch, url, reason
            );
            let document = page::parse_document(&page::error_document(&url, &reason));
            state.document = Some(document.clone());
            state.document_epoch = Some(epoch);
            state.scroll_offsets.clear();
            layout_and_submit(
                state,
                events,
                Some(document),
                false,
                std::time::Instant::now(),
            )
            .await;
            emit_frame_loaded(state, events, &url, epoch).await;
            let _ = emit_tab(events, RendererToBrowser::LoadFailed { url, reason, epoch }).await;
        }
        LoadOutcome::Partial { .. } => {
            // Record 150: handled by the early return above — a
            // partial never reaches this match.
            unreachable!("partial outcomes return before the terminal match");
        }
    }
}

/// Stage 11 Rec 7 + record 159: determine the favicon URL for
/// the committed document and make sure the shell hears about
/// it. The preload scanner discovers `<link rel=icon>` during
/// the parse and reports it as an ordinary image, so by commit
/// time the icon is usually already `Ready` (or `Broken`, or
/// still in flight) in the store — the old code then called
/// `request()`, got `false`, and emitted nothing, while its
/// per-origin attempted/missing sets made every later visit a
/// no-op too: every site with a link icon showed Pluto's icon
/// forever (Joel's tabs, 2026-12-10/11). Now, per commit:
/// `Ready` is adopted (`ResourceReady` re-sent, then
/// `FaviconChanged`); in-flight is adopted by naming it
/// `favicon_url`, so its outcome emits `FaviconChanged` when it
/// lands; `Broken`/absent is (re)fetched — a failure on one
/// visit retries on the next navigation/reload, never a
/// session blacklist.
async fn maybe_request_favicon(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    final_url: &str,
) {
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    // Record 106: a favicon `<link href>` resolves against the
    // effective base (the `<base>` URL).
    let Some(favicon_url) = ImageStore::favicon_url_for(doc.dom(), doc.effective_base_url()) else {
        return;
    };
    state.favicon_url = Some(favicon_url.clone());
    if let Some(id) = state.images.ready_id(&favicon_url) {
        state.favicon_resource = Some(id);
        if let Some(resource) = state.images.cache.get(id).cloned() {
            let _ = emit_tab(
                events,
                RendererToBrowser::ResourceReady {
                    epoch: state.nav_epoch,
                    resource_id: id,
                    resource,
                },
            )
            .await;
        }
        let _ = emit_tab(
            events,
            RendererToBrowser::FaviconChanged {
                resource_id: Some(id),
            },
        )
        .await;
        return;
    }
    let req = ImageRequest {
        url: favicon_url,
        base_url: final_url.to_string(),
        is_imageset: false,
        integrity: None,
    };
    if state.images.request_retry(&req) {
        ImageStore::spawn_fetch(
            state.fetch_source.clone(),
            req,
            state.tab_id,
            state.nav_epoch,
            CancellationToken::new(),
            state.image_outcome_tx.clone(),
        );
    }
    // In flight from the scanner's report: `favicon_url` above
    // names it, so `handle_image_outcome` emits `FaviconChanged`
    // when it lands.
}

/// Publish the `document.fonts` state into the JS host
/// (record 176): settled once the document load has finished
/// (no load handle, the committed epoch is current), every
/// `@font-face` fetch has completed, and the landed bytes
/// have been consumed by a layout (`pending_fonts` empty) —
/// so a `fonts.ready` continuation measuring text sees the
/// webfont metrics, not the fallback's. Called on navigation,
/// on font request/outcome, and every frame tick (the tick
/// is what flips it after the layout that applies the faces).
fn publish_fonts_state(state: &TabState) {
    let settled = state.load_handle.is_none()
        && state.document_epoch == Some(state.nav_epoch)
        && state.font_inflight == 0
        && state.pending_fonts.is_empty();
    let faces: Vec<(String, String)> = state
        .font_face_status
        .iter()
        .map(|(_, family, status)| (family.clone(), status.clone()))
        .collect();
    let mut host = state.host.lock().unwrap();
    if host.fonts_state.0 != settled || host.fonts_state.1 != faces {
        host.fonts_state = (settled, faces);
    }
}

/// M6 Phase 3 (Rec 12): fetch the committed document's
/// `@font-face` sources through the existing loader — the same
/// Stage 9 gates as any other subresource (CSP / referrer /
/// HTTPS-only / caps), never a second fetch path. At most 16 faces
/// per document, ~10 MiB per face; dedup by resolved URL. Outcomes
/// arrive on `font_outcome_rx`; the bytes land in `pending_fonts`
/// for the next layout (fallback until they arrive).
fn maybe_request_font_faces(state: &mut TabState) {
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    // Record 123: a `@font-face` source arrives here already
    // absolute — the merge rewrites it against the sheet's own
    // URL, so a face from an external sheet fetches from the
    // sheet's directory. Resolving against the document's
    // effective base below is a no-op for those absolute URLs
    // (an inline `<style>` face resolves against the base, as
    // before). The fetch request's own base stays the document
    // URL: it is the fetch's *origin*, not a resolution base.
    let base_url = doc.effective_base_url().to_string();
    let origin_url = doc.base_url().to_string();
    let mut count = 0;
    for face in doc.sheet().font_faces.iter() {
        if count >= 16 {
            break;
        }
        // Stage 3: choose by decodability, not author order —
        // local first, then TTF/OTF, WOFF1, unknown, WOFF2 last
        // (no offline WOFF2 decoder; a WOFF2-only face is fetched
        // and then reported errored by the registry, honestly).
        let Some(source) = face.best_source() else {
            continue;
        };
        match source {
            pluto_css::FontFaceSource::Local(local_name) => {
                // No fetch: the descriptor family aliases an
                // installed family. Dedup by a local: key.
                let key = format!(
                    "local:{local_name}|{:?}|{:?}|{:?}|{:?}",
                    face.family, face.weight, face.style, face.unicode_range
                );
                if !state.font_fetch_urls.insert(key.clone()) {
                    continue;
                }
                count += 1;
                state.font_face_status.push((
                    key,
                    face.family.clone().unwrap_or_default(),
                    "loaded".to_string(),
                ));
                state
                    .pending_fonts
                    .push(web_font_input(face, Some(local_name), Vec::new()));
                state.resource_layout_pending = true;
            }
            pluto_css::FontFaceSource::Url { url: raw, .. } => {
                let Ok(url) = resolve_font_url(&base_url, &raw) else {
                    continue;
                };
                // Dedup by URL + descriptors: one file can back
                // several faces (weights/subsets).
                let dedup_key = format!(
                    "{url}|{:?}|{:?}|{:?}|{:?}",
                    face.family, face.weight, face.style, face.unicode_range
                );
                if !state.font_fetch_urls.insert(dedup_key) {
                    continue;
                }
                count += 1;
                // Record 176: `document.fonts` tracks the face from
                // request to outcome.
                state.font_inflight += 1;
                state.font_face_status.push((
                    url.clone(),
                    face.family.clone().unwrap_or_default(),
                    "loading".to_string(),
                ));
                let request =
                    page::font_resource_request(&url, &origin_url, state.tab_id, state.nav_epoch);
                let fetch = state.fetch_source.clone();
                let cancel = state.nav_cancel.clone().unwrap_or_default();
                let epoch = state.nav_epoch;
                let tx = state.font_outcome_tx.clone();
                let face = face.clone();
                tokio::task::spawn(async move {
                    let outcome = match fetch.fetch_with(request, cancel).await {
                        Ok(response) => {
                            if response.body.len() > 10 * 1024 * 1024 {
                                FontOutcome::Failed { url, epoch }
                            } else {
                                FontOutcome::Loaded {
                                    url,
                                    epoch,
                                    face: web_font_input(&face, None, response.body),
                                }
                            }
                        }
                        Err(_) => FontOutcome::Failed { url, epoch },
                    };
                    let _ = tx.send(outcome);
                });
            }
        }
    }
    publish_fonts_state(state);
}

/// Resolve a font URL against the document base. Absolute URLs
/// (including `data:`) pass through; relative ones join the base.
fn resolve_font_url(base_url: &str, raw: &str) -> Result<String, url::ParseError> {
    if raw.contains("://") || raw.starts_with("data:") {
        return Ok(raw.to_string());
    }
    let base = url::Url::parse(base_url)?;
    Ok(base.join(raw)?.to_string())
}

/// One `@font-face` outcome: a loaded face waits in
/// `pending_fonts` for the next layout (which rebuilds with it);
/// a failed face leaves the fallback in place, never fatal.
fn handle_font_outcome(state: &mut TabState, outcome: FontOutcome) {
    // Record 176: the outcome settles one in-flight face for
    // `document.fonts` (only in its own epoch — a stale
    // outcome was already zeroed by the navigation reset).
    // Stage 3: a face whose bytes cannot be decoded (WOFF2-only,
    // malformed) is an error for `document.fonts`, not a load —
    // check before reporting status. Registration itself happens
    // in the layout actor via `load_web_fonts`.
    let decode_error = match &outcome {
        FontOutcome::Loaded { face, .. } if face.local_name.is_none() => {
            pluto_layout::decode_font_bytes(&face.bytes).err()
        }
        _ => None,
    };
    let (url, epoch, status) = match &outcome {
        FontOutcome::Loaded { url, epoch, .. } => (
            url.clone(),
            *epoch,
            if decode_error.is_some() { "error" } else { "loaded" },
        ),
        FontOutcome::Failed { url, epoch } => (url.clone(), *epoch, "error"),
    };
    if epoch == state.nav_epoch {
        state.font_inflight = state.font_inflight.saturating_sub(1);
        for face in state.font_face_status.iter_mut() {
            if face.0 == url {
                face.2 = status.to_string();
            }
        }
    }
    match outcome {
        FontOutcome::Loaded { url, epoch, face } => {
            if epoch != state.nav_epoch {
                return;
            }
            if let Some(e) = &decode_error {
                eprintln!("[pluto] font not loaded ({url}): {e}");
                publish_fonts_state(state);
                return;
            }
            eprintln!("[pluto] font loaded: {url}");
            state.pending_fonts.push(face);
            // Record 153: resource-triggered — the tick
            // coalesces a burst of landed faces into one
            // relayout instead of one full rebuild per face.
            state.resource_layout_pending = true;
        }
        FontOutcome::Failed { url, epoch } => {
            if epoch != state.nav_epoch {
                return;
            }
            eprintln!("[pluto] font failed: {url}");
        }
    }
    publish_fonts_state(state);
}

/// Record 154: how many pending stylesheets one commit retries.
/// The old cap was 16 and the rest were dropped silently — a
/// heavy page (github.com) can carry more sheets than that, and
/// every dropped one stayed unstyled with nothing in the log.
/// 128 covers real pages; anything past it is named in the log
/// as not retried (see `maybe_fetch_pending_stylesheets`).
const MAX_LATE_STYLESHEETS: usize = 128;

/// Record 154: backoff before re-fetching a stylesheet that
/// FAILED during the load (timed-out sheets retry at once —
/// they already waited out the render-blocking deadline, and
/// the retry is usually a cache hit). An immediate re-fetch of
/// a failed sheet usually meets the same transient failure (a
/// 503, a reset connection under load); a second later it often
/// clears, and the page restyles instead of staying unstyled.
const FAILED_STYLESHEET_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Split one commit's pending stylesheets into the batch that
/// gets retried and the rest past the cap (Record 154). The
/// caller logs the rest by URL — the cap must never drop a
/// sheet silently again.
fn late_stylesheet_batch(pending: Vec<String>) -> (Vec<String>, Vec<String>) {
    if pending.len() <= MAX_LATE_STYLESHEETS {
        (pending, Vec::new())
    } else {
        let dropped = pending[MAX_LATE_STYLESHEETS..].to_vec();
        (pending[..MAX_LATE_STYLESHEETS].to_vec(), dropped)
    }
}

/// The permanent-failure log line (Record 154): which sheet,
/// why it failed, and the consequence — so an unstyled page is
/// explained by the log instead of leaving Joel guessing.
fn late_stylesheet_failure_log(url: &str, reason: &str) -> String {
    format!(
        "[pluto] stylesheet failed after late retry — page remains unstyled for {url}: {reason}"
    )
}

/// One late-stylesheet outcome: a loaded sheet (with its `@import`
/// chain) is merged into the installed document and marked for a
/// coalesced relayout (Record 153 — the tick lays the batch out
/// once, instead of one immediate full layout per sheet); a sheet
/// that failed its retry is logged by URL and reason and leaves
/// the pending list (Record 154), never fatal. An `@import`
/// target that failed inside a loaded chain gets its own retry
/// spawn if it is still pending. Stale epochs are dropped (a
/// navigation since the fetch started), and so is a sheet that
/// is no longer pending (a second outcome for the same URL).
async fn handle_stylesheet_outcome(
    state: &mut TabState,
    _events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    outcome: StylesheetOutcome,
) {
    let (url, epoch, sheets, failures) = match outcome {
        StylesheetOutcome::Loaded {
            url,
            epoch,
            sheets,
            failures,
        } => (url, epoch, sheets, failures),
        StylesheetOutcome::Failed { url, epoch, reason } => {
            if epoch != state.nav_epoch {
                return;
            }
            let was_pending = state
                .document
                .as_mut()
                .map(|doc| doc.note_late_stylesheet_failed(&url))
                .unwrap_or(false);
            if was_pending {
                eprintln!("{}", late_stylesheet_failure_log(&url, &reason));
            }
            return;
        }
    };
    if epoch != state.nav_epoch {
        return;
    }
    let Some(doc) = state.document.as_mut() else {
        return;
    };
    if !doc.pending_stylesheets.iter().any(|p| p == &url) {
        return;
    }
    if !doc.apply_late_stylesheets(&sheets) {
        return;
    }
    // Record 154: `@import` targets that failed inside this
    // chain. One still pending gets its own retry spawn below
    // (it was recorded pending at load, or is discovered only
    // now); one that is not pending is a permanent miss and is
    // logged as such. Collected here, spawned after the
    // document borrow ends.
    let mut import_retries: Vec<String> = Vec::new();
    for (failed_url, reason) in &failures {
        if failed_url == &url {
            continue;
        }
        if doc.pending_stylesheets.iter().any(|p| p == failed_url) {
            eprintln!("[pluto] @import stylesheet failed, retrying: {failed_url}: {reason}");
            import_retries.push(failed_url.clone());
        } else {
            eprintln!("{}", late_stylesheet_failure_log(failed_url, reason));
        }
    }
    // The host's stored sheet is what the next tick re-lays out
    // from — update it or the late restyle reverts on the next
    // dirty tick (the actor's retained tree is rebuilt from this
    // document, so the full rebuild below and the host must agree).
    let updated = doc.clone();
    state.host.lock().unwrap().set_document(&updated);
    eprintln!("[pluto] late stylesheet applied: {url}");
    // A late sheet can introduce new `background-image` URLs —
    // request them now, like at commit (see
    // `maybe_request_background_images`).
    maybe_request_background_images(state);
    // Record 153: no immediate layout here. A burst of late
    // sheets lands after one commit; laying out in full per sheet
    // was a cold build per sheet for one restyle. The tick's
    // coalesced resource relayout carries the whole batch (and
    // the background images requested above) in one pass. A sheet
    // change marks no DOM nodes dirty, so the batch rebuilds in
    // full — once for the batch, not once per sheet.
    state.resource_layout_pending = true;
    state.resource_layout_force_full = true;
    for failed_url in import_retries {
        spawn_late_stylesheet(state, failed_url, FAILED_STYLESHEET_RETRY_DELAY);
    }
}

/// Spawn one late-stylesheet retry task (Record 154): after
/// `delay` (the backoff for a sheet that failed during the load;
/// zero for one that timed out), fetch the sheet with its
/// `@import` chain through the shared loader and send the
/// outcome to `stylesheet_outcome_rx`. The navigation's
/// cancellation token bounds it, and the epoch check in the
/// outcome handler is the backstop.
fn spawn_late_stylesheet(state: &TabState, url: String, delay: Duration) {
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    let base = doc.base_url().to_string();
    let fetch = state.fetch_source.clone();
    let cancel = state.nav_cancel.clone().unwrap_or_default();
    let epoch = state.nav_epoch;
    let tab_id = state.tab_id;
    let tx = state.stylesheet_outcome_tx.clone();
    tokio::task::spawn(async move {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let fetched =
            page::fetch_sheet_with_imports(&fetch, &url, &base, tab_id, epoch, cancel).await;
        let outcome = if fetched.sheets.contains_key(&url) {
            StylesheetOutcome::Loaded {
                url,
                epoch,
                sheets: fetched.sheets,
                failures: fetched.failures,
            }
        } else {
            let reason = fetched
                .failures
                .iter()
                .find(|(failed_url, _)| failed_url == &url)
                .map(|(_, reason)| reason.clone())
                .unwrap_or_else(|| "fetch returned no stylesheet".to_string());
            StylesheetOutcome::Failed { url, epoch, reason }
        };
        let _ = tx.send(outcome);
    });
}

/// Fetch the committed document's pending stylesheets
/// (site-compat round; Record 154 adds failed sheets): sheets
/// that were still in flight when the render-blocking deadline
/// fired, and sheets that failed outright during the load. One
/// detached task per URL, capped at `MAX_LATE_STYLESHEETS` with
/// anything past the cap named in the log; failed sheets wait
/// the retry backoff, timed-out sheets retry at once. Each runs
/// through the shared loader — usually a cache hit or a dedup
/// waiter on the preload task's copy.
fn maybe_fetch_pending_stylesheets(state: &mut TabState) {
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    let pending = doc.pending_stylesheets.clone();
    if pending.is_empty() {
        return;
    }
    let failed = doc.failed_stylesheets.clone();
    let (batch, dropped) = late_stylesheet_batch(pending);
    if !dropped.is_empty() {
        eprintln!(
            "[pluto] late stylesheet retry cap ({MAX_LATE_STYLESHEETS}) reached; \
             {} stylesheet(s) will NOT be retried and the page may remain unstyled for: {}",
            dropped.len(),
            dropped.join(", ")
        );
    }
    for url in batch {
        let delay = if failed.contains(&url) {
            FAILED_STYLESHEET_RETRY_DELAY
        } else {
            Duration::ZERO
        };
        spawn_late_stylesheet(state, url, delay);
    }
}

/// The permanent-failure log line for a late async script
/// (Record 157): which script and why it failed — a genuine
/// fetch failure is an error with a reason, not the old
/// routine "async script still missing at end of parse;
/// skipping" drop.
fn late_async_script_failure_log(src: &str, reason: &str) -> String {
    format!("[pluto] async script failed ({src}): {reason}")
}

/// One late async-script outcome (Record 157): a loaded script
/// executes now — arrival order is outcome order, and this
/// handler is the only executor, so scripts run in the order
/// their fetches completed. Execution goes through
/// `handle_exec` as a queued script, so scriptlets (once per
/// epoch, before the first page script — a late async script
/// can be that first script), the CSP gate, realm-poison
/// recovery, and host-request draining are exactly the load
/// path's, never a second implementation. A failed script is
/// logged with its reason. Either way the script leaves the
/// document's pending list (a duplicate outcome stays quiet),
/// and a stale epoch is dropped (a navigation since the fetch
/// started — its cancel token also fired).
fn handle_script_outcome(state: &mut TabState, outcome: ScriptOutcome) {
    let (epoch, node, src, result, dynamic) = match outcome {
        ScriptOutcome::Loaded {
            epoch,
            node,
            src,
            bytes,
            dynamic,
        } => (epoch, node, src, Ok(bytes), dynamic),
        ScriptOutcome::Failed {
            epoch,
            node,
            src,
            reason,
            dynamic,
        } => (epoch, node, src, Err(reason), dynamic),
    };
    if epoch != state.nav_epoch {
        eprintln!(
            "[pluto] late async script dropped (stale epoch {epoch} != {}): {src}",
            state.nav_epoch
        );
        return;
    }
    if !dynamic {
        let was_pending = state
            .document
            .as_mut()
            .map(|doc| {
                let before = doc.pending_async_scripts.len();
                doc.pending_async_scripts.retain(|s| s.node != node);
                doc.pending_async_scripts.len() != before
            })
            .unwrap_or(false);
        if !was_pending {
            eprintln!("[pluto] late async script dropped (not pending): {src}");
            return;
        }
    }
    match result {
        Ok(bytes) => {
            let (reply, _reply_rx) = tokio::sync::oneshot::channel();
            handle_exec(
                state,
                crate::js_host::ExecMsg::Queued {
                    epoch,
                    node,
                    src: Some(src),
                    bytes,
                    reply,
                },
            );
            if dynamic {
                if let Some(js) = state.tab_js.as_mut() {
                    js.dispatch_event(node, "load", false);
                }
                drain_host_requests(state);
            }
        }
        Err(reason) => {
            eprintln!("{}", late_async_script_failure_log(&src, &reason));
            if dynamic {
                if let Some(js) = state.tab_js.as_mut() {
                    js.dispatch_event(node, "error", false);
                }
                drain_host_requests(state);
            }
        }
    }
}

/// Fetch/execute one dynamically inserted script (CSP
/// strict-dynamic record): a `document.createElement('script')`
/// that was inserted into the document, queued by the host with
/// the inserter's trust.
/// External scripts fetch through the same late-async path
/// (`page::fetch_late_async_script` — same gates, same module
/// graph walk) and execute on arrival with a `load`/`error`
/// event; inline scripts execute now through `handle_exec`
/// (the inline CSP gate reads the element's nonce and its
/// inherited trust). Execution is after the inserting script's
/// turn (the host queue drains between turns), not synchronous
/// inside `appendChild` as the spec's prepare steps run — a
/// known simplification, same shape as the pending-image drain.
/// `async=false` ordering is likewise not honoured: dynamic
/// scripts execute in arrival order.
fn handle_dynamic_script(
    state: &mut TabState,
    req: crate::js_host::DynamicScriptRequest,
) {
    if !state.scripting {
        return;
    }
    let (src, is_module, nonce, integrity, base_url, effective_base) = {
        let host = state.host.lock().unwrap();
        let dom = host.dom_snapshot();
        (
            dom.attr(req.node, "src")
                .filter(|src| !src.trim().is_empty())
                .map(str::to_string),
            dom.attr(req.node, "type")
                .is_some_and(|t| t.eq_ignore_ascii_case("module")),
            dom.attr(req.node, "nonce").map(str::to_string),
            dom.attr(req.node, "integrity").map(str::to_string),
            host.base_url().to_string(),
            // The host's effective base (record 106) without the
            // trait in scope: resolve `<base>` from the snapshot.
            pluto_html::effective_base_url(&dom, host.base_url()),
        )
    };
    let Some(src) = src else {
        // Inline dynamic script: execute through the queued
        // path (inline text + CSP gate from the live Dom).
        let (reply, _reply_rx) = tokio::sync::oneshot::channel();
        handle_exec(
            state,
            crate::js_host::ExecMsg::Queued {
                epoch: state.nav_epoch,
                node: req.node,
                src: None,
                bytes: Vec::new(),
                reply,
            },
        );
        if let Some(js) = state.tab_js.as_mut() {
            js.dispatch_event(req.node, "load", false);
        }
        return;
    };
    let resolved = pluto_html::resolve_url(&effective_base, &src);
    if resolved.trim_start().starts_with("data:") {
        // A `data:` dynamic script decodes inline under the
        // same CSP gate the load path runs (record 124).
        let policies = state.host.lock().unwrap().csp_policies();
        let violation = {
            let policies = policies.lock().unwrap();
            policies.check_violation(
                "script-src",
                &resolved,
                &Origin::from_url(&base_url),
                &base_url,
                pluto_net::csp::FetchElement {
                    integrity: integrity.as_deref(),
                    nonce: nonce.as_deref(),
                    trusted: req.trusted,
                },
            )
        };
        match (violation, decode_data_url(&resolved)) {
            (None, Some(bytes)) => {
                let (reply, _reply_rx) = tokio::sync::oneshot::channel();
                handle_exec(
                    state,
                    crate::js_host::ExecMsg::Queued {
                        epoch: state.nav_epoch,
                        node: req.node,
                        src: Some(resolved),
                        bytes,
                        reply,
                    },
                );
                if let Some(js) = state.tab_js.as_mut() {
                    js.dispatch_event(req.node, "load", false);
                }
            }
            (violation, _) => {
                if let Some(violation) = violation {
                    state.host.lock().unwrap().push_csp_violation(violation);
                }
                eprintln!("[pluto] dynamic data: script refused ({resolved})");
                if let Some(js) = state.tab_js.as_mut() {
                    js.dispatch_event(req.node, "error", false);
                }
            }
        }
        return;
    }
    let script = page::PendingAsyncScript {
        node: req.node,
        src: resolved,
        is_module,
        integrity,
        nonce,
        trusted: req.trusted,
    };
    let fetch = state.fetch_source.clone();
    let epoch = state.nav_epoch;
    let tab_id = state.tab_id;
    let tx = state.script_outcome_tx.clone();
    let module_sources = state.tab_js.as_ref().map(|js| js.module_sources());
    let cancel = state.nav_cancel.clone().unwrap_or_default();
    tokio::task::spawn(async move {
        let outcome = match page::fetch_late_async_script(
            &fetch,
            &script,
            &base_url,
            tab_id,
            epoch,
            cancel,
            module_sources,
        )
        .await
        {
            Ok(bytes) => ScriptOutcome::Loaded {
                epoch,
                node: script.node,
                src: script.src,
                bytes,
                dynamic: true,
            },
            Err(reason) => ScriptOutcome::Failed {
                epoch,
                node: script.node,
                src: script.src,
                reason,
                dynamic: true,
            },
        };
        let _ = tx.send(outcome);
    });
}

/// Fetch the committed document's pending async scripts
/// (Record 157): scripts still in flight at the end of the
/// parse — on a heavy page, dozens queued behind the
/// per-origin cap of 6. One detached task per script; the
/// scheduler's cap bounds real parallelism and each fetch
/// dedups onto the detached fetch started during the parse
/// (or hits the HTTP cache), so the parked fetch's bytes reach
/// the executor instead of warming the cache for a script that
/// was already dropped. Outcomes execute on arrival in
/// `handle_script_outcome`. No cap on the count: dropping the
/// tail of the queue is the bug this record fixes, and the
/// scheduler already bounds in-flight work.
fn maybe_fetch_pending_async_scripts(state: &mut TabState) {
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    let pending = doc.pending_async_scripts.clone();
    if pending.is_empty() {
        return;
    }
    let base = doc.base_url().to_string();
    let fetch = state.fetch_source.clone();
    let epoch = state.nav_epoch;
    let tab_id = state.tab_id;
    let tx = state.script_outcome_tx.clone();
    let module_sources = state.tab_js.as_ref().map(|js| js.module_sources());
    let cancel = CancellationToken::new();
    state.late_script_cancel = Some(cancel.clone());
    eprintln!(
        "[pluto] {} async script(s) still in flight at commit; executing on arrival",
        pending.len()
    );
    for script in pending {
        let fetch = fetch.clone();
        let base = base.clone();
        let tx = tx.clone();
        let cancel = cancel.clone();
        let module_sources = module_sources.clone();
        tokio::task::spawn(async move {
            let outcome = match page::fetch_late_async_script(
                &fetch,
                &script,
                &base,
                tab_id,
                epoch,
                cancel,
                module_sources,
            )
            .await
            {
                Ok(bytes) => ScriptOutcome::Loaded {
                    epoch,
                    node: script.node,
                    src: script.src,
                    bytes,
                    dynamic: false,
                },
                Err(reason) => ScriptOutcome::Failed {
                    epoch,
                    node: script.node,
                    src: script.src,
                    reason,
                    dynamic: false,
                },
            };
            let _ = tx.send(outcome);
        });
    }
}

/// Fetch the committed document's CSS `background-image` URLs
/// through the image pipeline (on-box fixes round, 2026-11-30).
/// Stage 11 Rec 1/3 wired the LOOKUP — `build_image_map` keys
/// backgrounds by raw CSS url and layout hands paint the
/// resource id — but nothing ever REQUESTED them: the preload
/// scanner only classifies element tags, so no
/// `ResourceDiscovered` event ever carried a stylesheet
/// `url()`, and every `background-image` on every page stayed
/// unpainted (facebook.com's hero photos are background-image
/// divs; the probe counted 388 elements with a non-none
/// background-image and 0 Image items in the display list).
/// This mirrors `maybe_request_font_faces`: one `ImageRequest`
/// per distinct URL from the merged sheet (deduped by the
/// store, capped at 128), so the pixels land and
/// `images_dirty` re-lays out. Called at commit and after a
/// late stylesheet lands (a late sheet can introduce new
/// background URLs). A `data:` background flows through the
/// same inline decode as `<img>` (see
/// `ImageStore::spawn_fetch`).
fn maybe_request_background_images(state: &mut TabState) {
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    // Record 123: a stylesheet `url()` arrives here already
    // absolute — the merge rewrites it against the sheet's own
    // URL, so an external sheet's `url(images/bg.png)` fetches
    // from the sheet's directory. Resolving against the
    // document's effective base below is still needed for the
    // inline `style="..."` URLs mixed in alongside (they never
    // pass the merge), and is a no-op for the absolute sheet
    // URLs. The `ImageRequest`'s own `base_url` stays the
    // document URL: it is the fetch's *origin*, not a
    // resolution base.
    let base_url = doc.effective_base_url().to_string();
    let origin_url = doc.base_url().to_string();
    for (count, raw) in state
        .images
        .document_background_urls(doc.dom(), doc.sheet())
        .into_iter()
        .enumerate()
    {
        if count >= 128 {
            break;
        }
        let url = pluto_html::resolve_url(&base_url, &raw);
        handle_image_request(
            state,
            ImageRequest {
                url,
                base_url: origin_url.clone(),
                is_imageset: false,
                integrity: None,
            },
        );
    }
}

/// One image URL reported by the load (Stage 11 Rec 1): dedup
/// by URL, then fetch + decode on detached tasks (the outcome
/// arrives on `image_outcome_rx`). The fetch takes the current
/// navigation's cancellation token, so a newer navigation aborts
/// in-flight image fetches along with the document load; the
/// epoch check in the outcome handler is the backstop.
fn handle_image_request(state: &mut TabState, req: ImageRequest) {
    if state.images.request(&req) {
        spawn_image_fetch(state, req);
    }
}

/// Fetch + decode one image on detached tasks, for a request the
/// store accepted (see `handle_image_request`).
fn spawn_image_fetch(state: &mut TabState, req: ImageRequest) {
    let cancel = state.nav_cancel.clone().unwrap_or_default();
    ImageStore::spawn_fetch(
        state.fetch_source.clone(),
        req,
        state.tab_id,
        state.nav_epoch,
        cancel,
        state.image_outcome_tx.clone(),
    );
}

/// One image load requested by JS (`Image().src` / an `<img>`
/// `src` set from JS — Stage 12 Rec 7 wiring, drained from the
/// host). A fresh URL fetches like any scanner-reported image;
/// an already-decoded URL reports `load` straight away with the
/// cached size; an already-broken URL reports `error`; a URL
/// still in flight reports nothing now — the outcome handler
/// notifies when it lands.
fn handle_js_image_request(state: &mut TabState, req: ImageRequest) {
    if state.images.request(&req) {
        spawn_image_fetch(state, req);
        return;
    }
    if let Some((width, height)) = state.images.ready_size(&req.url) {
        notify_image_targets(state, &req.url, Some((width, height)));
    } else if state.images.is_broken(&req.url) {
        notify_image_targets(state, &req.url, None);
    }
}

// --- Stage 16 (M8 Phase 2, Rec 4/5): media fetches ---

// Record 92 item 1: media ids come from the process-wide counter
// in `crate::broker` — the old separate counter started at 1
// like the image counter, so the two pipelines collided (the
// broker keys responses by id alone).

/// One media fetch outcome, from a spawned task to the tab
/// thread: the whole fetched file (buffered-whole media until
/// Rec 12 streaming), or the failure reason.
pub enum MediaOutcome {
    /// A media candidate's bytes (or failure) for `key`.
    Media {
        key: NodeId,
        epoch: u64,
        result: Result<MediaDelivery, String>,
    },
    /// A `<track>` file's bytes (or failure) for `key`.
    Track {
        key: NodeId,
        track_idx: usize,
        epoch: u64,
        result: Result<Vec<u8>, String>,
    },
}

/// A delivered media candidate: the bytes, the response
/// Content-Type, and the tainting decision for this fetch.
pub struct MediaDelivery {
    pub bytes: Vec<u8>,
    pub mime: String,
    /// True when the origin is clean for this element:
    /// same-origin, `data:`, or a CORS-approved cross-origin
    /// fetch. The renderer computes it (see
    /// `media_origin_clean`); `pluto-net` enforces CORS, the
    /// renderer records the outcome.
    pub origin_clean: bool,
    /// True when the fetch was CORS-approved (mode `Cors` +
    /// success). M8 always fetches media `NoCors` (no
    /// `crossorigin` attribute support yet), so this is false
    /// today — the field exists so the record is explicit and
    /// the `crossorigin` work can flip it without changing the
    /// delivery shape.
    pub cors_approved: bool,
}

/// Whether a media URL is origin-clean (Stage 16 Phase 2,
/// Rec 4): `data:` URLs never taint; a URL is clean when its
/// origin equals the document base URL's origin. Cross-origin
/// media taints unless the fetch was CORS-approved — the
/// caller passes that in separately (see `MediaDelivery`).
fn media_origin_clean(base_url: &str, url: &str, cors_approved: bool) -> bool {
    if cors_approved {
        return true;
    }
    if url.starts_with("data:") {
        return true;
    }
    Origin::from_url(url) == Origin::from_url(base_url)
}

/// Build a media subresource request (mirrors
/// `image_resource_request` / `subresource_request`): the
/// destination is `Video` / `Audio` by element, mode is
/// `NoCors` (the element has no `crossorigin` attribute in
/// M8), priority Medium.
fn media_resource_request(
    url: &str,
    destination: Destination,
    base_url: &str,
    tab_id: u64,
    epoch: u64,
) -> ResourceRequest {
    let origin = origin_of(base_url);
    ResourceRequest {
        request_id: crate::broker::next_request_id(),
        tab_id,
        epoch,
        url: url.to_string(),
        method: "GET".to_string(),
        headers: Vec::new(),
        is_imageset: false,
        destination,
        priority: Priority::Medium,
        mode: RequestMode::NoCors,
        credentials: CredentialsMode::SameOrigin,
        origin: origin.clone(),
        top_level_site: origin,
        upgrade_insecure_requests: false,
        integrity: None,
        nonce: None,
        csp_trusted: false,
        no_referrer: false,
        body: None,
    }
}

/// Handle one JS media-candidate request: a `data:` URL is
/// decoded inline (the broker never sees it — same belt as
/// the preload scanner's `data:` skip); anything else spawns
/// a broker fetch whose outcome lands on `media_outcome_rx`.
fn handle_js_media_request(state: &mut TabState, req: MediaRequest) {
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    if let Some(bytes) = decode_data_url(&req.url) {
        js.deliver_media(req.key, bytes, req.mime_hint, true, true);
        return;
    }
    let is_video = state.host.lock().unwrap().tag_name(req.key).as_deref() == Some("video");
    let destination = if is_video {
        Destination::Video
    } else {
        Destination::Audio
    };
    let fetch = state.fetch_source.clone();
    let request = media_resource_request(
        &req.url,
        destination,
        &req.base_url,
        state.tab_id,
        state.nav_epoch,
    );
    let cancel = state.nav_cancel.clone().unwrap_or_default();
    let outcome_tx = state.media_outcome_tx.clone();
    let key = req.key;
    let epoch = state.nav_epoch;
    let base_url = req.base_url.clone();
    tokio::task::spawn(async move {
        let result = match fetch.fetch_with(request, cancel).await {
            Ok(response) => {
                let mime = response.content_type().unwrap_or("").to_string();
                // Mode is always NoCors in M8 (see
                // `media_resource_request`), so a cross-origin
                // success is NOT CORS-approved — the clean bit
                // comes from same-origin / data: only.
                let cors_approved = false;
                let origin_clean =
                    media_origin_clean(&base_url, &response.final_url.to_string(), cors_approved);
                Ok(MediaDelivery {
                    bytes: response.body,
                    mime,
                    origin_clean,
                    cors_approved,
                })
            }
            Err(e) => Err(format!("{e}")),
        };
        let _ = outcome_tx.send(MediaOutcome::Media { key, epoch, result });
    });
}

/// Handle one JS `<track>` request: same shape as media
/// (inline `data:` decode, else a broker fetch with
/// `Destination::Video` — tracks ride the media pipeline;
/// the destination only gates CSP media-src, which is the
/// right gate for a track file).
fn handle_js_track_request(state: &mut TabState, req: TrackRequest) {
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    if let Some(bytes) = decode_data_url(&req.url) {
        js.deliver_track(req.key, req.track_idx, bytes);
        return;
    }
    let fetch = state.fetch_source.clone();
    let request = media_resource_request(
        &req.url,
        Destination::Video,
        &req.base_url,
        state.tab_id,
        state.nav_epoch,
    );
    let cancel = state.nav_cancel.clone().unwrap_or_default();
    let outcome_tx = state.media_outcome_tx.clone();
    let key = req.key;
    let track_idx = req.track_idx;
    let epoch = state.nav_epoch;
    tokio::task::spawn(async move {
        let result = match fetch.fetch_with(request, cancel).await {
            Ok(response) => Ok(response.body),
            Err(e) => Err(format!("{e}")),
        };
        let _ = outcome_tx.send(MediaOutcome::Track {
            key,
            track_idx,
            epoch,
            result,
        });
    });
}

/// Apply one media fetch outcome: stale epochs are dropped
/// (a navigation since the fetch started), the rest go to
/// the element's session via `TabJs`.
fn handle_media_outcome(state: &mut TabState, outcome: MediaOutcome) {
    let epoch = match &outcome {
        MediaOutcome::Media { epoch, .. } => *epoch,
        MediaOutcome::Track { epoch, .. } => *epoch,
    };
    if epoch != state.nav_epoch {
        return;
    }
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    match outcome {
        MediaOutcome::Media { key, result, .. } => match result {
            Ok(delivery) => js.deliver_media(
                key,
                delivery.bytes,
                delivery.mime,
                delivery.origin_clean,
                delivery.cors_approved,
            ),
            Err(reason) => js.notify_media_failed(key, reason),
        },
        MediaOutcome::Track {
            key,
            track_idx,
            result,
            ..
        } => match result {
            Ok(bytes) => js.deliver_track(key, track_idx, bytes),
            Err(_) => js.notify_track_failed(key, track_idx),
        },
    }
}

/// Advance every media session one tick and send presented
/// frames to the shell (Stage 16, M8 Phase 2, Rec 4/6). The
/// session's audio clock decides what presents; this only
/// moves the frames. A size/liveness change marks the media
/// map dirty (layout re-runs on the next dirty check); a
/// plain frame never does.
async fn drive_media(state: &mut TabState, events: &tokio::sync::mpsc::Sender<RendererToBrowser>) {
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    let presented = js.media_tick();
    let sizes = js.media_intrinsic_sizes();
    if sizes != state.last_media_sizes {
        state.last_media_sizes = sizes;
        state.media_dirty = true;
    }
    for (_key, frame) in presented {
        if !emit_tab(
            events,
            RendererToBrowser::VideoFrame {
                epoch: state.nav_epoch,
                frame,
            },
        )
        .await
        {
            break;
        }
    }
}

/// Decode a `data:` URL to bytes (`data:[mime][;base64],...`),
/// or `None` when the URL is not a `data:` URL or is
/// malformed. Media and track `data:` sources decode inline
/// here — the broker never sees them — and (Round 1,
/// site-compat) so do `data:` scripts: `fetch_script` decodes
/// them through this same helper instead of fetching.
pub(crate) fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let rest = url.trim_start().strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if meta.contains(";base64") {
        base64_decode(data)
    } else {
        percent_decode(data)
    }
}

/// Minimal base64 decode (no padding-sensitive general
/// decoder; invalid input → None).
fn base64_decode(data: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut nbits = 0;
    for c in data.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' => 62,
            '/' => 63,
            '=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    Some(out)
}

/// Percent-decode a data-URL body (`%XX` → byte).
fn percent_decode(data: &str) -> Option<Vec<u8>> {
    let bytes = data.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let v = u8::from_str_radix(hex, 16).ok()?;
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Whether an image URL is origin-clean for canvas tainting
/// (Stage 15, M7 Phase 3, Rec 9): `data:` URLs never taint,
/// and a URL is clean when its origin equals the document base
/// URL's origin. Cross-origin images taint — the pipeline
/// records no CORS approval for `<img>`, so there is no clean
/// cross-origin case.
fn image_origin_clean(base_url: &str, url: &str) -> bool {
    if url.starts_with("data:") {
        return true;
    }
    Origin::from_url(url) == Origin::from_url(base_url)
}

/// Report one image outcome to JS (Stage 12 Rec 7): every `<img>`
/// whose current `src` resolves to `url` gets a `load` (with the
/// intrinsic size) or `error` event, via `TabJs`. A favicon never
/// reaches here (it has no element). Elements whose `src` moved
/// on since the fetch started do not match, so they hear nothing
/// about the stale load.
///
/// A decoded load also feeds the pixels to the JS host (Stage 15,
/// M7 Phase 3, Rec 8): a later `drawImage(img)` then has the
/// bitmap synchronously, with the origin-clean flag Rec 9
/// requires. The host keeps its own copy of the bytes (see
/// `ImageStore::ready_pixels` for the bound).
fn notify_image_targets(state: &mut TabState, url: &str, outcome: Option<(u32, u32)>) {
    let targets = state.host.lock().unwrap().image_targets(url);
    if targets.is_empty() {
        return;
    }
    if outcome.is_some() {
        let base_url = state.host.lock().unwrap().base_url().to_string();
        let clean = image_origin_clean(&base_url, url);
        if let Some(pixels) = state.images.ready_pixels(url) {
            let mut host = state.host.lock().unwrap();
            for target in &targets {
                host.set_image_pixels(
                    *target,
                    pixels.width,
                    pixels.height,
                    pixels.rgba.clone(),
                    clean,
                );
            }
        }
    }
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    for target in targets {
        match outcome {
            Some((width, height)) => js.notify_image_loaded(target, width, height),
            None => js.notify_image_failed(target),
        }
    }
}

/// One image fetch + decode outcome landed on the tab thread
/// (Stage 11 Rec 1/7/11). Stale epochs are dropped before
/// applying — a newer navigation superseded the page that wanted
/// the image (its `note_navigation` already cleared the
/// in-flight entry, so a later visit re-requests). A decoded image is inserted into the
/// cache and sent to the shell out-of-band in its own
/// `ResourceReady` frame, but only when the encoded frame fits
/// the IPC cap (oversize → broken placeholder; the layout rebuild
/// still happens, so the alt text shows). A favicon outcome also
/// emits `FaviconChanged`, after its `ResourceReady` (per the
/// IPC docs). The `images_dirty` flag the apply sets drives the
/// next tick's full rebuild — this handler never lays out.
async fn handle_image_outcome(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    outcome: ImageOutcome,
) {
    let url = match &outcome {
        ImageOutcome::Decoded { url, .. } | ImageOutcome::Failed { url, .. } => url.clone(),
    };
    let epoch = match &outcome {
        ImageOutcome::Decoded { epoch, .. } | ImageOutcome::Failed { epoch, .. } => *epoch,
    };
    if epoch != state.nav_epoch {
        return;
    }
    let is_favicon = state.favicon_url.as_deref() == Some(url.as_str());
    let applied = state.images.apply_outcome(outcome, is_favicon);
    // Stage 12 Rec 7: report the outcome to JS — a decoded image
    // fires `load` on every `<img>` whose current `src` is this
    // URL, a failure fires `error`. Favicons have no element, so
    // they never notify (`FaviconChanged` below is their report).
    // The listeners run on the next tick's `drive_js`, not here.
    if !is_favicon {
        match &applied {
            Some(a) => notify_image_targets(state, &url, Some((a.width, a.height))),
            None => notify_image_targets(state, &url, None),
        }
    }
    match applied {
        Some(applied) => {
            if let Some(resource) = state.images.cache.get(applied.id).cloned() {
                let fits = match &resource {
                    Resource::Image { rgba, .. } => ImageStore::resource_fits_frame(rgba.len()),
                };
                if fits {
                    if !emit_tab(
                        events,
                        RendererToBrowser::ResourceReady {
                            epoch,
                            resource_id: applied.id,
                            resource,
                        },
                    )
                    .await
                    {
                        return;
                    }
                } else {
                    eprintln!("[pluto] image {url} exceeds the IPC frame cap — broken placeholder");
                }
            }
            if is_favicon {
                state.favicon_resource = Some(applied.id);
                let _ = emit_tab(
                    events,
                    RendererToBrowser::FaviconChanged {
                        resource_id: Some(applied.id),
                    },
                )
                .await;
            }
        }
        None => {
            if is_favicon {
                let _ = emit_tab(
                    events,
                    RendererToBrowser::FaviconChanged { resource_id: None },
                )
                .await;
            }
        }
    }
}

/// Emit one renderer event to the async worker (which forwards it
/// to the shell). Returns false when the worker is gone.
async fn emit_tab(
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    event: RendererToBrowser,
) -> bool {
    events.send(event).await.is_ok()
}

/// Emit one renderer event to the shell (async worker side).
/// Returns false when the shell is gone.
async fn emit(
    tab_id: u64,
    events: &mut mpsc::Sender<crate::EngineMessage>,
    event: RendererToBrowser,
) -> bool {
    events
        .send(crate::EngineMessage::RendererEvent(tab_id, event))
        .await
        .is_ok()
}

/// Insert fresh raster Blobs (Stage 15, M7 Phase 2, Rec 5)
/// into the tab's image cache and announce each with
/// `ResourceReady` BEFORE the display list that names them
/// submits — the shell validates the list against its per-tab
/// table, so a Blob id without pixels would fail validation and
/// drop the frame. Entries the cache already holds (same id,
/// same pixels — the deterministic ids make a scroll re-collect
/// name the same id) are skipped: the shell already has them.
/// An entry under the same id with different pixels (a
/// re-raster after a content change or resize) replaces the
/// cached pixels and re-announces, like the animated-frame
/// precedent above. Oversize-for-frame resources are skipped —
/// they cannot cross IPC (the raster cap in `pluto_paint::svg`
/// is set so this never happens in practice; the check is the
/// belt to that suspender). Returns false when the shell is gone.
/// Drain the host's canvas state for one collect (Stage 15, M7
/// Phase 3, Rec 8): every live canvas element, the bitmaps that
/// changed since the last announcement (as `Resource::Image`s),
/// and the svg-image resource map from the last image map. A
/// bitmap whose hash matches the last announced one is not
/// re-sent — the shell already has those pixels, so an unchanged
/// canvas costs nothing per frame. The drain clears the hosts'
/// dirty flags, so a second call in the same tick finds nothing
/// new.
/// What `collect_canvas_state` returns: live canvas keys, new/changed
/// canvas bitmaps, and the svg-image resource map.
type CanvasState = (
    Vec<NodeId>,
    Vec<(NodeId, Resource)>,
    HashMap<NodeId, ResourceId>,
);

fn collect_canvas_state(state: &mut TabState) -> CanvasState {
    let (live, dirty) = {
        let mut host = state.host.lock().unwrap();
        (host.canvas_live_keys(), host.canvas_take_dirty())
    };
    let mut fresh = Vec::new();
    for (key, width, height, rgba) in dirty {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        use std::hash::{Hash, Hasher};
        rgba.hash(&mut hasher);
        let hash = hasher.finish();
        if state.last_canvas_announced.get(&key).copied() != Some(hash) {
            state.last_canvas_announced.insert(key, hash);
            fresh.push((
                key,
                Resource::Image {
                    width,
                    height,
                    rgba,
                },
            ));
        }
    }
    let svg_images: HashMap<NodeId, ResourceId> = state
        .last_image_map
        .by_node
        .iter()
        .map(|(id, info)| (*id, ResourceId(info.resource)))
        .collect();
    (live, fresh, svg_images)
}

async fn announce_blobs(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    blobs: Vec<(ResourceId, Resource)>,
) -> bool {
    for (id, resource) in blobs {
        if state.images.cache.get(id) == Some(&resource) {
            continue;
        }
        let fits = match &resource {
            Resource::Image { rgba, .. } => ImageStore::resource_fits_frame(rgba.len()),
        };
        if !fits {
            continue;
        }
        if !state.images.cache.insert_with_id(id, resource.clone()) {
            continue;
        }
        if !emit_tab(
            events,
            RendererToBrowser::ResourceReady {
                epoch: state.nav_epoch,
                resource_id: id,
                resource,
            },
        )
        .await
        {
            return false;
        }
    }
    true
}

/// Submit a display list to the shell, stamping the next epoch.
/// Stage 11 Rec 1: the resource table travels EMPTY — decoded
/// resources crossed IPC out-of-band in `ResourceReady` frames,
/// and the shell validates the list against the per-tab table it
/// accumulated from them.
/// Item + glyph counts of a display list, for the `[pluto-worker]` phase log.
fn display_list_counts(display: &DisplayList) -> (usize, usize) {
    let mut glyphs = 0;
    for item in &display.0 {
        if let pluto_paint::DisplayItem::Glyphs { glyphs: g, .. } = item {
            glyphs += g.len();
        }
    }
    (display.0.len(), glyphs)
}

async fn submit(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    display: Arc<DisplayList>,
) -> bool {
    let display = composite_frames(state, events, display).await;
    let started = std::time::Instant::now();
    let bytes = display.to_bytes();
    perf::record_span(
        perf::SpanKind::Ipc,
        started.elapsed().as_secs_f32() * 1000.0,
    );
    let hash = display_bytes_hash(&bytes);
    submit_encoded(state, events, display, bytes, hash).await
}

/// Hash of a display list's postcard bytes (records 151/177
/// identical-list dedup).
fn display_bytes_hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// `submit` with the encode already done (record 177: the
/// layout path hashes first for dedup, so it must not pay
/// the encode twice).
async fn submit_encoded(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    display: Arc<DisplayList>,
    bytes: Vec<u8>,
    hash: u64,
) -> bool {
    let byte_len = bytes.len();
    state.epoch += 1;
    let sent = emit_tab(
        events,
        RendererToBrowser::SubmitDisplayList {
            epoch: state.epoch,
            bytes,
            resources: ResourceTable::new(),
        },
    )
    .await;
    if sent {
        // Record 151: remember what the shell holds, so the
        // tick's periodic re-submits can tell an identical list
        // from a new one (`submit_if_changed` below).
        state.last_submitted_display = Some((state.nav_epoch, Arc::clone(&display)));
        state.last_submitted_hash = Some((state.nav_epoch, hash));
        state.last_submit_skipped = false;
    }
    eprintln!(
        "[pluto-worker] submit display list epoch={} bytes={} sent={}",
        state.epoch, byte_len, sent
    );
    sent
}

/// Record 177: layout-path submit with identical-list
/// dedup. The first byte-identical re-submit still sends —
/// it is the acknowledgement that real work finished
/// (record 151's click-ack lesson) — but a run of identical
/// layout submits (a page mutating on a timer without
/// changing pixels) sends only that one; the rest are
/// skipped until the list changes. Returns true on a skip:
/// the shell already displays exactly this list.
async fn submit_layout(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    display: Arc<DisplayList>,
) -> bool {
    let display = composite_frames(state, events, display).await;
    let bytes = display.to_bytes();
    let hash = display_bytes_hash(&bytes);
    let identical = state.last_submitted_hash == Some((state.nav_epoch, hash));
    if identical && state.identical_layout_acked {
        if !state.last_submit_skipped {
            state.last_submit_skipped = true;
            eprintln!(
                "[pluto-worker] layout submit skipped identical epoch={} bytes={}",
                state.epoch,
                bytes.len()
            );
        }
        return true;
    }
    state.identical_layout_acked = identical;
    submit_encoded(state, events, display, bytes, hash).await
}

/// Record 151 (display-list flood): the tick's periodic
/// re-submits — a GIF frame advance, a caret blink — re-send the
/// cached list with no new information, once per tick, forever
/// (Joel's log: one 60,290-byte list submitted 8,133 times
/// while the active epoch stayed stuck). Never re-send a list
/// the shell already holds: fast path first — the GIF path
/// re-submits the cached Arc itself, so pointer identity decides
/// without an encode — otherwise encode, hash the bytes, and
/// skip when the hash matches the last sent list for this
/// navigation (a re-collect that changed nothing). The epoch
/// advances only on a real send: a skipped submit is not a new
/// frame, and the compositing-update path targets the last sent
/// epoch. Returns true on a skip — the content is already
/// displayed — so the caller treats it like a send. The skip
/// logs once per episode: a flood that logged every frame would
/// be the same spam in a shorter line.
///
/// This is ONLY for the tick's periodic paths. Layout,
/// re-collect, scroll, and commit submits go through `submit()`
/// unconditionally: they are the acknowledgement that real work
/// finished — a plain click that changes nothing still
/// re-submits, and the shell (and the
/// `worker_plain_click_on_text_leaves_no_selection` test) learns
/// the worker processed it from the submit itself — and they are
/// bounded by real work, not by the tick, so they cannot flood.
/// Deduping inside `submit()` was tried first and hung that
/// test: the click's re-submit was skipped as identical and the
/// test waited forever for a list that never came.
async fn submit_if_changed(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    display: Arc<DisplayList>,
) -> bool {
    let nav_epoch = state.nav_epoch;
    let display = composite_frames(state, events, display).await;
    if !has_live_frame_display(state)
        && let Some((epoch, last)) = &state.last_submitted_display
        && *epoch == nav_epoch
        && Arc::ptr_eq(last, &display)
    {
        if !state.last_submit_skipped {
            state.last_submit_skipped = true;
            eprintln!(
                "[pluto-worker] submit display list skipped identical (cached list, nav epoch {nav_epoch})"
            );
        }
        return true;
    }
    // Perf (Stage 8 Rec 5): the postcard encode is the IPC cost.
    let started = std::time::Instant::now();
    let bytes = display.to_bytes();
    perf::record_span(
        perf::SpanKind::Ipc,
        started.elapsed().as_secs_f32() * 1000.0,
    );
    let byte_len = bytes.len();
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        hasher.finish()
    };
    if state.last_submitted_hash == Some((nav_epoch, hash)) {
        if !state.last_submit_skipped {
            state.last_submit_skipped = true;
            eprintln!(
                "[pluto-worker] submit display list skipped identical epoch={} bytes={byte_len}",
                state.epoch
            );
        }
        return true;
    }
    submit_encoded(state, events, display, bytes, hash).await
}

/// Re-collect the display list from the retained tree and submit
/// it, WITHOUT a layout pass (Stage 18, M9 stage 3 — the
/// highlight change path): a highlight is paint-only, so no
/// style resolution, no observers, no relayout. Mirrors the
/// collect step of [`layout_and_submit`] (canvas drain, blob
/// announcement, caret overlay, `last_display` cache) minus the
/// layout. Returns false when the shell is gone or the layout
/// actor died (a crash is emitted in the latter case, like the
/// collect step does). Skipped entirely when no list has ever
/// been submitted — there is no tree to collect from, and an
/// empty list must never blank the page.
/// Store a document text selection (highlight round) and
/// re-collect + submit WITHOUT a layout pass — a selection is
/// paint-only, like the DevTools highlight. A repeat ask for
/// the same points skips the re-collect. A failed re-collect
/// is already reported as a crash inside; the return is
/// ignored like the highlight path's.
async fn set_text_selection(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    selection: Option<pluto_layout::TextSelection>,
) {
    if selection == state.text_selection {
        return;
    }
    state.text_selection = selection;
    let _ = state
        .layout_tx
        .send(LayoutJob::SetTextSelection { selection });
    recollect_and_submit(state, events).await;
}

async fn recollect_and_submit(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
) -> bool {
    if !state.has_document || state.last_display.is_none() {
        return true;
    }
    let (canvas_live, canvas_new, svg_images) = collect_canvas_state(state);
    let (list_tx, list_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::CollectDisplayList {
            canvas_live,
            canvas_new,
            svg_images,
            reply: list_tx,
        })
        .is_err()
    {
        return emit_tab(
            events,
            RendererToBrowser::RendererCrashed {
                reason: "layout actor is gone".to_string(),
            },
        )
        .await;
    }
    match list_rx.await {
        Ok((display, blobs)) => {
            state.last_display = Some(Arc::clone(&display));
            let display = with_caret(state, display).await;
            if !announce_blobs(state, events, blobs).await {
                return false;
            }
            submit(state, events, display).await
        }
        Err(_) => {
            emit_tab(
                events,
                RendererToBrowser::RendererCrashed {
                    reason: "layout actor reply lost".to_string(),
                },
            )
            .await
        }
    }
}

/// Lay out at the tab's viewport on the layout-actor thread and
/// submit the result. `document: Some` hands the actor a new
/// document (a navigation / error page / a JS-mutated document);
/// `None` re-lays out the retained one (a resize). `incremental`
/// tells the actor the document is a snapshot of the same live
/// `Dom` the retained tree was built from (a dirty tick or a
/// resize), so it may re-lay out incrementally (Stage 8 Rec 6);
/// false for a fresh navigation, whose node ids are new. A dead
/// actor is reported as a crash; the old page stays visible until
/// the new list lands either way.
///
/// Stage 8 Rec 8 ordering: (1) build the layout tree, (2) run
/// the ResizeObserver gather/broadcast step against it, (3) build
/// the display list from the tree, (4) submit. A ResizeObserver
/// callback that mutates the DOM marks the document dirty again,
/// so the *next* tick re-lays out and submits a fresh list — the
/// callback's write lands one tick later, not in the list being
/// built here (the actor's tree is already built by then; see
/// `run_resize_observer_step`).
/// M6 Phase 3 (Rec 11) + record 175: fold one layout outcome
/// into the host's animation state — merge `changed_styles`
/// into the computed-style cache, start the pending
/// transitions and keyframe animations (deduped against a
/// style flush that already reported the same change). Runs
/// for every outcome kind, including `CompositingOnly`.
fn process_animation_outcome(
    state: &mut TabState,
    outcome: &RelayoutOutcome,
    now: std::time::Instant,
) {
    state
        .host
        .lock()
        .unwrap()
        .process_style_outcome(outcome, now);
}

/// Advance the animation engine one tick (M6 Phase 3, Rec 11;
/// record 175: the engine lives in the host). Sampled values
/// update the host's cache and mark the frame dirty (the next
/// layout applies them as overrides); finished
/// `transitionend` / `animationend` events dispatch into the
/// realm. While hidden the engine clock freezes.
fn advance_animations(state: &mut TabState, now: std::time::Instant) {
    let events = state
        .host
        .lock()
        .unwrap()
        .advance_animations_tick(now, state.is_visible());
    if let Some(js) = state.tab_js.as_mut() {
        for (id, ev) in &events {
            js.dispatch_event(*id, ev, false);
        }
    }
}

async fn layout_and_submit(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    document: Option<Document>,
    incremental: bool,
    started: std::time::Instant,
) -> bool {
    // Record 153: any layout flushes the pending resource batch
    // (its image map / fonts / sheet ride this pass); a
    // non-incremental pass also discharges a pending
    // late-stylesheet batch. Arrivals during the layout set the
    // flags again and coalesce into the next batch.
    state.resource_layout_pending = false;
    if !incremental {
        state.resource_layout_force_full = false;
    }
    // Stage 10 Rec 3: project the committed-URL set onto the
    // document's links before the state is cloned into the
    // layout job, so `:visited` is fresh for every pass.
    refresh_visited(state);
    // Stage 11 Rec 1/2, wired for the incremental path by Stage 12
    // Rec 5: an image arrival no longer forces a FULL rebuild with
    // a fresh image map — the fresh map rides the layout job with
    // its dirty flag, and the actor hands it to the incremental
    // path, which treats the changed `<img>` nodes as damage. The
    // map is built from the document this pass lays out (or the
    // retained one on a resize, where `document` is `None`) whenever
    // the actor will need it — an image arrival, or any
    // non-incremental pass (a fresh tree builds with the map, never
    // empty). The dirty flag is consumed here: an image that lands
    // mid-layout sets it again, and the next tick rebuilds.
    let images_dirty = state.images.images_dirty;
    let media_dirty = state.media_dirty;
    let images = if images_dirty || media_dirty || !incremental {
        state.images.images_dirty = false;
        state.media_dirty = false;
        let doc = document.as_ref().or(state.document.as_ref());
        let mut images = match doc {
            Some(doc) => state.images.build_image_map(
                doc.dom(),
                doc.sheet(),
                // Record 106: `<img>` / `<picture>` sources
                // resolve against the effective base.
                doc.effective_base_url(),
                state.css_viewport().0,
                state.zoom,
            ),
            None => ImageMap::new(),
        };
        // Stage 16 (M8 Phase 2, Rec 5): the decoded media sizes
        // ride the same map layout reads — the intrinsic size
        // once HAVE_METADATA, and whether a frame is presentable.
        if let Some(js) = state.tab_js.as_ref() {
            for (key, (w, h, live)) in js.media_intrinsic_sizes() {
                images.videos.insert(
                    key,
                    VideoInfo {
                        width: w,
                        height: h,
                        has_frame: live,
                    },
                );
            }
        }
        images
    } else {
        ImageMap::new()
    };
    if images_dirty || media_dirty || !incremental {
        state.last_image_map = images.clone();
    }
    // Stage 11 Rec 8: read the title BEFORE the document moves
    // into the layout job — it is compared after the submit, and
    // `TitleChanged` fires at most once per submit, only when
    // the title actually changed (a title-setting loop cannot
    // spam IPC: one coalesced event per frame at most).
    // Google hunt 2026-11-28: neither the freshly-passed
    // document nor the retained one is trusted unless its epoch
    // matches the current navigation — during a stalled fetch
    // both still hold the previous page, and reading its title
    // is what made the tab say "Example Domain" on google.com.
    // A tick whose host doc lags the install is covered the
    // same way: the host swap precedes the install, so the
    // epoch is not yet set and the title reads empty.
    let title_doc = if state.document_epoch == Some(state.nav_epoch) {
        document.as_ref().or(state.document.as_ref())
    } else {
        None
    };
    let title = title_doc
        .map(|doc| document_title(doc.dom()))
        .unwrap_or_default();
    // Perf (Stage 8 Rec 5): the whole build — layout tree,
    // ResizeObserver step, IntersectionObserver step, display-list
    // collect — is the worker build span. The submit's postcard
    // encode is measured separately, in `submit`. `started` is
    // the caller's frame clock (the tick start on the tick path),
    // so the recorded total is tick-to-submit, not just the build.
    // (1) Layout tree on the actor (no display list yet).
    let layout_started = std::time::Instant::now();
    let (tree_tx, tree_rx) = oneshot::channel();
    // Stage 19 (M9 stage 4): the tab thread's per-document
    // DevTools overrides ride into the style pass on the job's
    // `ElementState` (the existing per-pass style-input
    // carrier — the same shape as the hover / visited / form
    // sets). The host's copy (`restyle`'s `set_element_state`)
    // does NOT carry them: the host never resolves styles.
    // M10 Rec 9 (Round 2, cosmetic filtering): the hide set
    // for the document this pass lays out is refreshed first
    // (a no-op when nothing changed), then rides in the same
    // way — the style pass hides matched elements with
    // `display: none`, above the author cascade.
    refresh_cosmetic_hidden(state, &document);
    let mut element_state = state.element_state.clone();
    element_state.devtools_overrides = state
        .devtools_overrides
        .iter()
        .map(|(id, decls)| (*id, decls.clone()))
        .collect();
    element_state.cosmetic_hidden = state.cosmetic_hidden.clone();
    element_state.cosmetic_styles = state.cosmetic_styles.clone();
    let job = LayoutJob::LayoutTree {
        document: Box::new(document),
        viewport: state.css_viewport(),
        zoom: state.zoom,
        state: element_state,
        offsets: state.scroll_offsets.clone(),
        incremental,
        images,
        images_dirty,
        theme: state.theme,
        // M6 Phase 3 (Rec 3): the tree mirrors the viewport
        // scroll on every layout, so sticky offsets stay current
        // even when the scroll changed without a scroll frame
        // (resize / clamp).
        viewport_scroll: state.viewport_scroll,
        animation_overrides: state.host.lock().unwrap().animation_overrides(),
        fonts: std::mem::take(&mut state.pending_fonts),
        reply: tree_tx,
    };
    if state.layout_tx.send(job).is_err() {
        return emit_tab(
            events,
            RendererToBrowser::RendererCrashed {
                reason: "layout actor is gone".to_string(),
            },
        )
        .await;
    }
    eprintln!(
        "[pluto-worker] layout tree sent epoch={} incremental={}",
        state.nav_epoch, incremental
    );
    // Stage 12 Rec 3: the actor reports which path the layout
    // took; the frame sample carries it into the histogram.
    let outcome = match tree_rx.await {
        Ok(outcome) => outcome,
        Err(_) => {
            return emit_tab(
                events,
                RendererToBrowser::RendererCrashed {
                    reason: "layout actor reply lost".to_string(),
                },
            )
            .await;
        }
    };
    let layout_kind = outcome.kind;
    eprintln!("[pluto-worker] layout tree done kind={layout_kind:?}");
    state.has_document = true;
    // M6 Phase 3 (Rec 11): fold the outcome's animation work
    // into the engine + computed-style cache before any branch —
    // a `CompositingOnly` outcome carries pending transitions too
    // (an animated transform change reports them there).
    process_animation_outcome(state, &outcome, started);
    // M6 Phase 2 (Rec 9): a transform/opacity-only change takes
    // the cheap path — no observers, no list rebuild, no submit.
    // Ask the actor for the changed elements' new compositing
    // state (the dirty elements plus their descendants, whose
    // page transforms move with them), send it as a
    // `CompositingUpdate` against the active list's epoch, patch
    // the worker's cached list the same way so a later
    // caret-blink / GIF re-submit does not clobber the update,
    // and record the frame. The observer steps are skipped: a
    // transform does not change sizes, and intersection geometry
    // is re-measured on the next full frame.
    if layout_kind == RelayoutKind::CompositingOnly {
        let (state_tx, state_rx) = oneshot::channel();
        if state
            .layout_tx
            .send(LayoutJob::CompositedState {
                ids: outcome.composited,
                reply: state_tx,
            })
            .is_err()
        {
            return emit_tab(
                events,
                RendererToBrowser::RendererCrashed {
                    reason: "layout actor is gone".to_string(),
                },
            )
            .await;
        }
        let updates = match state_rx.await {
            Ok(updates) => updates,
            Err(_) => {
                return emit_tab(
                    events,
                    RendererToBrowser::RendererCrashed {
                        reason: "layout actor reply lost".to_string(),
                    },
                )
                .await;
            }
        };
        state.host.lock().unwrap().clear_dirty();
        if let Some(display) = state.last_display.as_mut() {
            Arc::make_mut(display).apply_compositing_update(&updates);
        }
        let sent = emit_tab(
            events,
            RendererToBrowser::CompositingUpdate {
                epoch: state.epoch,
                updates,
            },
        )
        .await;
        state.frame_times.record(FrameSample {
            total_ms: started.elapsed().as_secs_f32() * 1000.0,
            layout_ms: layout_started.elapsed().as_secs_f32() * 1000.0,
            collect_ms: 0.0,
            submit_ms: 0.0,
            layout_kind,
        });
        state
            .layout_coalescer
            .note_layout_finished(std::time::Instant::now());
        return sent;
    }
    // Follow-up 2 (Stage 10): the viewport scroll mirror goes
    // stale when a resize shrinks the page — re-clamp it to the
    // new page maximum now that the tree has landed, and send the
    // correction to the shell so the two stay in sync (the shell's
    // compositor re-clamps on submit too; this keeps the mirror
    // exact for the IntersectionObserver step below).
    let (max_x, max_y) = page_max_scroll(state).await;
    let clamped = (
        state.viewport_scroll.0.clamp(0.0, max_x),
        state.viewport_scroll.1.clamp(0.0, max_y),
    );
    if clamped != state.viewport_scroll {
        let (dx, dy) = (
            clamped.0 - state.viewport_scroll.0,
            clamped.1 - state.viewport_scroll.1,
        );
        state.viewport_scroll = clamped;
        if !emit_tab(events, RendererToBrowser::ScrollViewport { dx, dy }).await {
            return false;
        }
        // M6 Phase 3 (Rec 3): the clamp moved the viewport
        // scroll without a scroll frame — sync the actor's tree
        // now (the list is discarded; the collect step below
        // rebuilds it from the synced tree).
        let (reply_tx, reply_rx) = oneshot::channel();
        if state
            .layout_tx
            .send(LayoutJob::SetViewportScroll {
                x: clamped.0,
                y: clamped.1,
                // The list is discarded (the collect step below
                // rebuilds it), so the canvas drain stays with
                // the collect — passing live keys here would only
                // name Blobs in a list nobody submits.
                canvas_live: Vec::new(),
                canvas_new: Vec::new(),
                svg_images: HashMap::new(),
                reply: reply_tx,
            })
            .is_ok()
        {
            // The list is discarded (the collect step below
            // rebuilds it from the synced tree) — but a fresh
            // Blob in the reply must still be announced, or the
            // re-collect names an id the shell never received.
            if let Ok(Some((_, _, blobs))) = reply_rx.await
                && !announce_blobs(state, events, blobs).await
            {
                return false;
            }
        }
    }
    // Stage 10 Rec 7: the layout phase ends when the tree reply
    // lands; the collect phase runs from here to the list.
    let layout_ms = layout_started.elapsed().as_secs_f32() * 1000.0;
    let collect_started = std::time::Instant::now();
    // (2) ResizeObserver step, after layout, before the list.
    run_resize_observer_step(state).await;
    // (2b) IntersectionObserver step, after layout, before the
    // list: the geometry is computed here, but the callbacks are a
    // queued task — they run after the submit, on a later turn.
    run_intersection_observer_step(state).await;
    // (3) Display list from the retained tree. The canvas drain
    // runs first: the list names canvas Blobs, so fresh bitmaps
    // must be announced (below, via `announce_blobs`) before the
    // list that names them is submitted.
    let (canvas_live, canvas_new, svg_images) = collect_canvas_state(state);
    let (list_tx, list_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::CollectDisplayList {
            canvas_live,
            canvas_new,
            svg_images,
            reply: list_tx,
        })
        .is_err()
    {
        return emit_tab(
            events,
            RendererToBrowser::RendererCrashed {
                reason: "layout actor is gone".to_string(),
            },
        )
        .await;
    }
    match list_rx.await {
        Ok((display, blobs)) => {
            // Stage 10 Rec 7: the collect phase ends when the
            // list lands (it covers the observer steps above
            // plus the collect round trip).
            let collect_ms = collect_started.elapsed().as_secs_f32() * 1000.0;
            let (items, glyphs) = display_list_counts(&display);
            eprintln!(
                "[pluto-worker] display list collected items={items} glyphs={glyphs} blobs={}",
                blobs.len()
            );
            perf::record_span(
                perf::SpanKind::WorkerBuild,
                started.elapsed().as_secs_f32() * 1000.0,
            );
            state.host.lock().unwrap().clear_dirty();
            // Stage 11 Rec 11: cache the submitted list so an
            // animation frame advance can re-submit it with
            // fresh pixels and no layout at all.
            state.last_display = Some(Arc::clone(&display));
            // Stage 13 Rec 4: the caret + selection paint rides
            // on the submitted list, not the cached one — the
            // blink tick re-derives it from the caret-free base.
            let display = with_caret(state, display).await;
            state.caret_blink_on = caret_blink_on(state);
            // Stage 15 Rec 5: the fresh raster Blobs travel in
            // their own `ResourceReady` frames before the list
            // that names them — otherwise the shell's validation
            // would reject the submit for a missing resource.
            if !announce_blobs(state, events, blobs).await {
                return false;
            }
            let submit_started = std::time::Instant::now();
            let submitted = submit_layout(state, events, display).await;
            if submitted { sync_frames(state, events).await; }
            // Stage 11 Rec 8: the title is emitted here, after
            // the submit, coalesced to one event per frame at
            // most — only when it changed since the last submit.
            if submitted && title != state.last_title {
                state.last_title = title.clone();
                if !emit_tab(
                    events,
                    RendererToBrowser::TitleChanged {
                        title,
                        epoch: state.nav_epoch,
                    },
                )
                .await
                {
                    return false;
                }
            }
            // Stage 10 Rec 7: one ring write per submitted
            // frame — total is tick-to-submit (the caller's
            // clock), phases are layout / collect / submit.
            // Stage 12 Rec 3: the kind rides along, so the
            // histogram counts layout paths per frame.
            state.frame_times.record(FrameSample {
                total_ms: started.elapsed().as_secs_f32() * 1000.0,
                layout_ms,
                collect_ms,
                submit_ms: submit_started.elapsed().as_secs_f32() * 1000.0,
                layout_kind,
            });
            state
                .layout_coalescer
                .note_layout_finished(std::time::Instant::now());
            submitted
        }
        Err(_) => {
            emit_tab(
                events,
                RendererToBrowser::RendererCrashed {
                    reason: "layout actor reply lost".to_string(),
                },
            )
            .await
        }
    }
}

/// Stage 8 Rec 8: the ResizeObserver gather/broadcast step, run
/// after layout and before the display list is built. The `TabJs`
/// registry owns the observations; this step only supplies the
/// sizes the layout actor just measured (border + content boxes)
/// and the DOM depths, then lets the loop deliver the callbacks
/// through the JS event loop. No observations → no actor round
/// trip at all. A resize-loop error is logged (the loop already
/// recorded it in the tab's script errors).
async fn run_resize_observer_step(state: &mut TabState) {
    // tok-js: the prelude registry gathers sizes from DomHost
    // geometry itself; no layout-actor round trip.
    if state.tab_js.as_ref().is_some_and(|js| js.is_tok()) {
        if let Some(js) = state.tab_js.as_mut() {
            let outcome = js.run_resize_observers();
            if outcome.loop_error {
                eprintln!("[pluto] ResizeObserver loop completed with undelivered notifications.");
            }
        }
        return;
    }
    let targets = match state.tab_js.as_mut() {
        Some(js) => js.resize_observation_targets(),
        None => return,
    };
    if targets.is_empty() {
        return;
    }
    let ids: Vec<NodeId> = targets.iter().map(|(_, target, _)| *target).collect();
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::ResizeSizes {
            ids,
            reply: reply_tx,
        })
        .is_err()
    {
        return;
    }
    let Ok(rows) = reply_rx.await else {
        return;
    };
    let mut sizes = HashMap::new();
    let mut depths = HashMap::new();
    for (id, size, depth) in rows {
        if let Some(size) = size {
            sizes.insert(id, size);
        }
        depths.insert(id, depth);
    }
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    let outcome = js.run_resize_observers_with_sizes(&sizes, &depths);
    if outcome.loop_error {
        eprintln!("[pluto] ResizeObserver loop completed with undelivered notifications.");
    }
}

/// Stage 8 Rec 10: the IntersectionObserver gather step, run after
/// layout (and after the ResizeObserver step) and before the display
/// list is built. The `TabJs` registry owns the observations; this
/// step only supplies the intersections the layout actor just
/// measured from the retained tree, then lets the registry queue
/// the delivery task — the callbacks run after the submit, on a
/// later turn, never inline here. No observations → no actor round
/// trip at all. Runs on the retained tree, so scrolls can re-run it
/// without a re-layout (see `handle_wheel`).
async fn run_intersection_observer_step(state: &mut TabState) {
    if state.tab_js.as_ref().is_some_and(|js| js.is_tok()) {
        if let Some(js) = state.tab_js.as_mut() {
            js.run_intersection_observers_with_geometry(
                &HashMap::new(),
                state.tab_started.elapsed().as_secs_f64() * 1000.0,
                state.viewport_scroll,
            );
        }
        return;
    }
    let targets = match state.tab_js.as_mut() {
        Some(js) => js.intersection_observation_targets(),
        None => return,
    };
    if targets.is_empty() {
        return;
    }
    let queries: Vec<observers::IntersectionQuery> = targets
        .iter()
        .map(
            |(_, target, root, root_margin)| observers::IntersectionQuery {
                target: *target,
                root: *root,
                root_margin: *root_margin,
            },
        )
        .collect();
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::IntersectionGeometry {
            queries,
            viewport_scroll: state.viewport_scroll,
            reply: reply_tx,
        })
        .is_err()
    {
        return;
    }
    let Ok(rows) = reply_rx.await else {
        return;
    };
    let mut geometry = HashMap::new();
    for ((observer_id, target, _, _), row) in targets.iter().zip(rows) {
        if let Some(geo) = row {
            geometry.insert((*observer_id, *target), geo);
        }
    }
    let time_ms = state.tab_started.elapsed().as_secs_f64() * 1000.0;
    let Some(js) = state.tab_js.as_mut() else {
        return;
    };
    js.run_intersection_observers_with_geometry(&geometry, time_ms, state.viewport_scroll);
}

/// Re-layout the live (possibly JS-mutated) document and submit.
/// The document is re-synced from the host's live `Dom` first, so
/// script mutations reach the actor.
/// Stage 11 Rec 11: poll the pending animation-visibility
/// `Geometry` replies (non-blocking — the job replies over a std
/// channel). A reply updates the animated id's visibility: the
/// node's border box, in page coordinates, against the viewport
/// rect `[viewport_scroll, viewport_scroll + viewport]`. A node
/// with no box (unrendered) is not visible. Replies are consumed
/// in place; a still-pending job stays queued for the next tick.
fn poll_animation_geometry(state: &mut TabState) {
    let (vx, vy) = state.viewport_scroll;
    let (vw, vh) = state.css_viewport();
    let mut i = 0;
    while i < state.animation_geometry_pending.len() {
        let (id, rx) = &state.animation_geometry_pending[i];
        match rx.try_recv() {
            Ok(geometry) => {
                let visible = match geometry {
                    Some(g) => {
                        let x0 = g.x as f32;
                        let y0 = g.y as f32;
                        let x1 = x0 + g.width as f32;
                        let y1 = y0 + g.height as f32;
                        x1 > vx && x0 < vx + vw && y1 > vy && y0 < vy + vh
                    }
                    None => false,
                };
                if visible {
                    state.animation_visible.insert(*id);
                } else {
                    state.animation_visible.remove(id);
                }
                state.animation_geometry_pending.remove(i);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                i += 1;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // The actor is gone (or never answered): treat
                // the animation as visible rather than freezing
                // it forever on a dead reply.
                state.animation_visible.insert(*id);
                state.animation_geometry_pending.remove(i);
            }
        }
    }
}

/// Stage 11 Rec 11: ask the layout actor for the geometry of
/// every animated node in the last layout pass, so the advance
/// step can pause off-screen animations. One `Geometry` job per
/// node, every ~30 ticks (~0.5 s) — replies land on
/// `animation_geometry_pending` and are polled by the tick.
/// Nodes whose check is already pending are not re-asked until
/// their reply lands.
fn check_animation_visibility(state: &mut TabState) {
    if !state.has_document {
        return;
    }
    let pending: HashSet<ResourceId> = state
        .animation_geometry_pending
        .iter()
        .map(|(id, _)| *id)
        .collect();
    let mut animated_nodes: Vec<(NodeId, ResourceId)> = Vec::new();
    for (&node, info) in &state.last_image_map.by_node {
        let id = ResourceId(info.resource);
        if state.images.cache.is_animated(id) && !pending.contains(&id) {
            animated_nodes.push((node, id));
        }
    }
    for (node, id) in animated_nodes {
        let (tx, rx) = std::sync::mpsc::channel();
        if state
            .layout_tx
            .send(LayoutJob::Geometry {
                id: node,
                reply: tx,
            })
            .is_err()
        {
            return;
        }
        state.animation_geometry_pending.push((id, rx));
    }
}

/// Record 103: ask the layout actor for the geometry of every
/// lazy image in the live document that has not been requested
/// yet, so the poll step can fetch the ones near the viewport.
/// Mirrors `check_animation_visibility` (one `Geometry` job per
/// node, replies polled by the tick): nodes already pending or
/// whose URL the store already handled are not re-asked. Runs
/// after a relayout, on scroll, and every ~30 ticks as a
/// backstop — a lazy image is never fetched by the scanner, so
/// this is its only fetch trigger.
fn check_lazy_images(state: &mut TabState) {
    if !state.has_document {
        return;
    }
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    let pending: HashSet<NodeId> = state
        .lazy_geometry_pending
        .iter()
        .map(|(id, _, _)| *id)
        .collect();
    let requests = crate::images::lazy_image_requests(
        doc.dom(),
        // Record 106: lazy `<img>` sources resolve against the
        // effective base.
        doc.effective_base_url(),
        state.css_viewport().0,
        state.zoom,
    );
    for (node, req) in requests {
        if pending.contains(&node) || state.images.has_request(&req.url) {
            continue;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        // Record 119: ask for the *visible* rect, not the bare
        // geometry — a lazy image inside a scrolled container
        // must not fetch while it sits outside that container's
        // visible area, even when the container itself is in view.
        if state
            .layout_tx
            .send(LayoutJob::LazyGeometry {
                id: node,
                reply: tx,
            })
            .is_err()
        {
            return;
        }
        state.lazy_geometry_pending.push((node, req, rx));
    }
}

/// Record 103: poll the pending lazy-image `Geometry` replies
/// (non-blocking, every tick — same shape as
/// `poll_animation_geometry`). A reply whose rect is near the
/// viewport (viewport expanded by `LAZY_LOAD_MARGIN_PX` on every
/// side) fires the fetch; a node with no box is dropped (the
/// next check re-asks it — it may gain a box later); a dead
/// reply channel fails open to a fetch, like the animation
/// check, rather than freezing the image forever. The rect
/// arriving here is already the *visible* rect (Record 119):
/// `check_lazy_images` asked for `LazyGeometry`, so an image
/// scrolled out of its container arrives as `None` and is
/// dropped here until the container scrolls it back into view —
/// the next check re-asks it.
fn poll_lazy_geometry(state: &mut TabState) {
    let (vx, vy) = state.viewport_scroll;
    let (vw, vh) = state.css_viewport();
    let margin = crate::images::LAZY_LOAD_MARGIN_PX;
    let mut i = 0;
    while i < state.lazy_geometry_pending.len() {
        let recv_result = {
            let (_, _, rx) = &state.lazy_geometry_pending[i];
            rx.try_recv()
        };
        match recv_result {
            Ok(geometry) => {
                let visible = match geometry {
                    Some(g) => {
                        let x0 = g.x as f32;
                        let y0 = g.y as f32;
                        let x1 = x0 + g.width as f32;
                        let y1 = y0 + g.height as f32;
                        x1 > vx - margin
                            && x0 < vx + vw + margin
                            && y1 > vy - margin
                            && y0 < vy + vh + margin
                    }
                    None => false,
                };
                let (_, req, _) = state.lazy_geometry_pending.remove(i);
                if visible {
                    handle_image_request(state, req);
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                i += 1;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                let (_, req, _) = state.lazy_geometry_pending.remove(i);
                handle_image_request(state, req);
            }
        }
    }
}

async fn relayout_and_submit(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    started: std::time::Instant,
) {
    if !state.has_document {
        return;
    }
    let mut document = state.host.lock().unwrap().current_document();
    if let Some(old) = &state.document {
        document.inherit_sheet_cache(old);
    }
    state.document = Some(document.clone());
    // Record 128: the incremental path is only valid against the
    // retained tree built from the SAME document. During a
    // navigation the host's live Dom is the new document (shared
    // with the streaming parser via `parser_created`) while the
    // layout actor's retained tree is still the previous page's —
    // and DomIds collide across documents, so an incremental pass
    // rebuilds a Frankenstein tree mixing the two pages (the
    // debug incremental==cold tripwire fired on WPT parsing
    // tests whose scripts run long enough for a tick to
    // interleave before commit). `document_epoch` is set only
    // once the current navigation's document commits, so it is
    // the guard: before the commit, build fresh (progressive
    // rendering still works — it just pays a cold build per
    // tick until the commit lands).
    // Record 175: a style flush consumed the dirty bits
    // without laying out — rebuild in full once.
    let flush_layout_pending = state.host.lock().unwrap().take_layout_pending_after_flush();
    let incremental = state.document_epoch == Some(state.nav_epoch) && !flush_layout_pending;
    // Same-lineage snapshot of the live Dom: the actor may lay
    // out incrementally on its retained tree (Stage 8 Rec 6).
    layout_and_submit(state, events, Some(document), incremental, started).await;
}

/// Hit-test a click (page coordinates: the shell already added the
/// viewport scroll offset) on the layout actor. `None` means nothing
/// was hit (or the actor is gone).
async fn hit_test(state: &TabState, x: f32, y: f32) -> Option<NodeId> {
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::HitTest {
            x,
            y,
            reply: reply_tx,
        })
        .is_err()
    {
        return None;
    }
    reply_rx.await.ok().flatten()
}

/// Hit-test a click and resolve the nearest enclosing `<a href>`
/// against the document base URL. `None` means nothing navigable
/// was hit.
async fn click_target(state: &TabState, x: f32, y: f32) -> Option<String> {
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::HitLink {
            x,
            y,
            reply: reply_tx,
        })
        .is_err()
    {
        return None;
    }
    reply_rx.await.ok().flatten()
}

/// Whether the point falls on a text glyph (Stage 25): the
/// cursor-shape query, asked of the layout actor. `false` when
/// the actor is gone (no tree, no glyphs).
async fn hit_glyph(state: &TabState, x: f32, y: f32) -> bool {
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::HitGlyph {
            x,
            y,
            reply: reply_tx,
        })
        .is_err()
    {
        return false;
    }
    reply_rx.await.unwrap_or(false)
}

/// The cursor shape for a pointer position (Stage 25): a link
/// under the cursor is a hand, text under it is an I-beam,
/// anything else (or nothing) is the default arrow. `target` is
/// the hit-test result the caller already computed — the link
/// check reuses it instead of hit-testing twice. The glyph check
/// is a second actor round trip, but only when the point is not
/// on a link (the common case is one extra round trip per move,
/// on the same channel as the hover hit-test).
async fn cursor_kind_for(state: &TabState, target: Option<NodeId>, x: f32, y: f32) -> CursorKind {
    // No hit at all means no glyph either (both read the same
    // walk) — skip the actor round trip.
    let Some(id) = target else {
        return CursorKind::Default;
    };
    if let Some(doc) = state.document.as_ref()
        && page::find_link_href(doc, id).is_some()
    {
        return CursorKind::Pointer;
    }
    if hit_glyph(state, x, y).await {
        CursorKind::Text
    } else {
        CursorKind::Default
    }
}

/// Input handling (Stage 8 Rec 9, InputEvent v3): pointer
/// move/down/up (hover + active restyle, click synthesis on a
/// left release over its press target), wheel (nested containers
/// first, viewport remainder last), and keys (Tab focus movement,
/// Enter/Space activation, scroll keys).
async fn handle_input(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    event: InputEvent,
) {
    if forward_input_to_frame(state, &event) { return; }
    match event {
        InputEvent::Pointer {
            kind,
            x,
            y,
            button,
            buttons,
            ..
        } => match kind {
            PointerKind::Move => handle_pointer_move(state, events, x, y, buttons).await,
            PointerKind::Down => handle_pointer_down(state, events, x, y, button).await,
            PointerKind::Up => handle_pointer_up(state, events, x, y, button).await,
        },
        InputEvent::Wheel {
            x,
            y,
            dx,
            dy,
            delta_mode,
            phase,
            ..
        } => handle_wheel(state, events, x, y, dx, dy, delta_mode, phase).await,
        InputEvent::Key {
            key,
            pressed,
            modifiers,
            ..
        } => handle_key(state, events, &key, pressed, modifiers).await,
    }
}

/// The `:visited` key for a URL (Stage 10 Rec 3): the URL with
/// its `#fragment` stripped. Browsers ignore the fragment for
/// `:visited` — visiting `page#top` marks `page#bottom` visited
/// too — so both the recorded commits and the link lookups go
/// through this key.
fn visited_key(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

/// The link ids in `doc` whose resolved `href` is in
/// `visited_urls` (Stage 10 Rec 3): the worker-side projection
/// of the committed-URL set onto the document, resolved against
/// the document base URL with the same `find_link_href` the
/// click path uses. This is the `:visited` half of
/// `ElementState` — the matcher only ever sees ids, never URLs.
fn visited_link_ids(doc: &Document, visited_urls: &HashSet<String>) -> HashSet<pluto_html::NodeId> {
    let mut out = HashSet::new();
    if visited_urls.is_empty() {
        return out;
    }
    let dom = doc.dom();
    let mut stack = dom.root().map(|r| vec![r]).unwrap_or_default();
    while let Some(id) = stack.pop() {
        if dom.tag(id) == Some("a")
            && let Some(href) = page::find_link_href(doc, id)
            && visited_urls.contains(visited_key(&href))
        {
            out.insert(id);
        }
        stack.extend(dom.children(id).iter().rev());
    }
    out
}

/// A parsed `:upward()` target (Round 3, M10 Rec 10): the Nth
/// ancestor, or the nearest ancestor matching a selector.
#[derive(Debug, Clone)]
enum UpwardParsed {
    Ancestors(usize),
    Matching(pluto_css::Selector),
}

/// A cosmetic match result: the hidden node set, and the
/// per-node `:style(` declarations. A named alias because the
/// bare tuple trips `clippy::type-complexity`.
type CosmeticMatch = (HashSet<NodeId>, HashMap<NodeId, Vec<(String, String)>>);

/// Match the cosmetic actions against the DOM (M10 Rec 9 hide
/// set, extended by Rec 10 Round 3): hide selectors,
/// `:upward()` ancestor hides, and `:style(` declarations.
/// Returns the hidden node set and the per-node style
/// declarations. Pure — the caller decides when to recompute
/// (document / revision change) and stores the result on the
/// tab state. The match reuses `selector_matches`, the same
/// matcher style resolution uses, so a cosmetic selector means
/// exactly what the same selector would mean in a stylesheet
/// (including `:has()`, `:nth-child()`, and combinators).
/// Detached nodes (a node removed from the tree but still
/// wrapped in JS) can match, but they are never laid out, so a
/// stale id in the set hides nothing. `state` is the pass's
/// `ElementState` — dynamic pseudos (`:hover`, …) evaluate
/// against the live sets, not a frozen copy. A `:remove()`
/// rule arrives here as a plain hide: the visual equivalent —
/// the node stays in the DOM (page JS can still find it), only
/// its box is gone.
fn cosmetic_matched_nodes(
    dom: &pluto_html::Dom,
    selectors: &[pluto_css::Selector],
    upward: &[(pluto_css::Selector, UpwardParsed)],
    styles: &[(pluto_css::Selector, Vec<(String, String)>)],
    state: &ElementState,
) -> CosmeticMatch {
    let mut hidden = HashSet::new();
    let mut styled: HashMap<NodeId, Vec<(String, String)>> = HashMap::new();
    if selectors.is_empty() && upward.is_empty() && styles.is_empty() {
        return (hidden, styled);
    }
    for id in dom.all_node_ids() {
        // Elements only: text / comment / document nodes never
        // match a selector (and never lay out).
        if dom.tag(id).is_none() {
            continue;
        }
        if selectors
            .iter()
            .any(|sel| pluto_layout::selector_matches(dom, id, sel, state))
        {
            hidden.insert(id);
        }
        for (sel, target) in upward {
            if !pluto_layout::selector_matches(dom, id, sel, state) {
                continue;
            }
            let ancestor = match target {
                UpwardParsed::Ancestors(n) => {
                    let mut cur = Some(id);
                    for _ in 0..*n {
                        cur = cur.and_then(|c| dom.get(c).and_then(|node| node.parent));
                    }
                    cur
                }
                UpwardParsed::Matching(sel) => {
                    let mut cur = dom.get(id).and_then(|node| node.parent);
                    while let Some(c) = cur {
                        if pluto_layout::selector_matches(dom, c, sel, state) {
                            break;
                        }
                        cur = dom.get(c).and_then(|node| node.parent);
                    }
                    cur
                }
            };
            if let Some(a) = ancestor {
                hidden.insert(a);
            }
        }
        for (sel, decls) in styles {
            if pluto_layout::selector_matches(dom, id, sel, state) {
                styled.entry(id).or_default().extend(decls.iter().cloned());
            }
        }
    }
    (hidden, styled)
}

/// Refresh the tab's cosmetic state for the document this pass
/// lays out (M10 Rec 9, extended by Rec 10 Round 3). No-op
/// when there is no document, or the document is not the
/// committed one for this navigation — the title read's epoch
/// guard: during a stalled fetch the old page is still on
/// screen, and its hide set is the correct one for the page
/// being shown. The action list is rebuilt from the blocker's
/// lists when the document URL changes (domain-anchored first,
/// generic last, capped — the blocker owns that order); the
/// hide set and the per-node style declarations are
/// re-matched when the document epoch changes (a new document
/// at the same URL) or the DOM revision changes (page JS
/// mutated the tree). A revision bump from an attribute-only
/// change still re-matches the whole tree — the known Round 2
/// perf tradeoff, bounded by the selector cap; measure with
/// the frame-time histogram before optimising it.
fn refresh_cosmetic_hidden(state: &mut TabState, document: &Option<Document>) {
    let Some(doc) = document.as_ref().or(state.document.as_ref()) else {
        return;
    };
    if state.document_epoch != Some(state.nav_epoch) {
        return;
    }
    let url = doc.base_url();
    if state.cosmetic_doc_url.as_str() != url {
        let actions = {
            let blocker = state.loader.blocker();
            let blocker = blocker.lock().unwrap();
            blocker.cosmetic_actions(url)
        };
        let mut selectors = Vec::new();
        let mut upward = Vec::new();
        let mut style_rules = Vec::new();
        for action in actions {
            match action {
                pluto_net::blocker::CosmeticAction::Hide { selector } => {
                    selectors.extend(pluto_css::parse_selectors(&selector));
                }
                pluto_net::blocker::CosmeticAction::HideAncestor {
                    selector,
                    upward: up,
                } => {
                    let target = match up {
                        pluto_net::blocker::Upward::Ancestors(n) => UpwardParsed::Ancestors(n),
                        pluto_net::blocker::Upward::Matching(text) => {
                            match pluto_css::parse_selectors(&text).into_iter().next() {
                                Some(sel) => UpwardParsed::Matching(sel),
                                // An unparseable upward selector
                                // never matches — the rule hides
                                // nothing instead of hiding the
                                // wrong ancestor.
                                None => continue,
                            }
                        }
                    };
                    for sel in pluto_css::parse_selectors(&selector) {
                        upward.push((sel, target.clone()));
                    }
                }
                pluto_net::blocker::CosmeticAction::Style {
                    selector,
                    declarations,
                } => {
                    for sel in pluto_css::parse_selectors(&selector) {
                        style_rules.push((sel, declarations.clone()));
                    }
                }
            }
        }
        state.cosmetic_selectors = selectors;
        state.cosmetic_upward = upward;
        state.cosmetic_style_rules = style_rules;
        state.cosmetic_doc_url = url.to_string();
        // Force the re-match below.
        state.cosmetic_doc_epoch = None;
    }
    let revision = doc.dom().revision();
    if state.cosmetic_doc_epoch != state.document_epoch || revision != state.cosmetic_dom_revision {
        let (hidden, styled) = cosmetic_matched_nodes(
            doc.dom(),
            &state.cosmetic_selectors,
            &state.cosmetic_upward,
            &state.cosmetic_style_rules,
            &state.element_state,
        );
        state.cosmetic_hidden = hidden;
        state.cosmetic_styles = styled;
        state.cosmetic_dom_revision = revision;
        state.cosmetic_doc_epoch = state.document_epoch;
    }
}

/// Recompute `state.element_state.visited` from the current
/// document and the session's committed-URL set (Stage 10 Rec 3).
/// Called at the top of `layout_and_submit` — the choke point
/// for every layout pass (navigation, resize, dirty tick,
/// relayout) — so a Back/Forward revisit, which re-lays out the
/// old page after later URLs were committed, picks up the new
/// visited links too.
fn refresh_visited(state: &mut TabState) {
    if let Some(doc) = state.document.as_ref() {
        state.element_state.visited = visited_link_ids(doc, &state.visited_urls);
    }
}

/// The hover chain for a hit target (Stage 8 Rec 9): the element
/// plus its ancestors, from the tab's synced document. Browsers
/// hover ancestors too — hovering text inside a button highlights
/// the button — so the chain, not just the hit element, is what
/// `:hover` restyles. Falls back to the target alone when there
/// is no document yet.
fn hover_chain(state: &TabState, target: NodeId) -> Vec<NodeId> {
    let mut chain = vec![target];
    if let Some(doc) = state.document.as_ref() {
        let dom = doc.dom();
        // Record 160: hover/active cross shadow boundaries.
        let mut cur = dom.composed_parent(target);
        while let Some(parent) = cur {
            chain.push(parent);
            cur = dom.composed_parent(parent);
        }
    }
    chain
}

/// Expand a restyle set by the sheet's pseudo-class reach (Stage 8
/// Rec 9): a `:hover`/`:active`/`:focus` change may restyle
/// descendants and siblings of the changed elements (per the
/// rules' combinators) and ancestors (`:focus-within`). The
/// changed set itself is always included.
fn restyle_dirty_set(
    state: &TabState,
    changed: &[NodeId],
    reach: pluto_css::PseudoReach,
) -> Vec<NodeId> {
    let mut dirty: HashSet<NodeId> = changed.iter().copied().collect();
    if (reach.descendants || reach.siblings || reach.ancestors)
        && let Some(doc) = state.document.as_ref()
    {
        let dom = doc.dom();
        for &id in changed {
            if reach.descendants {
                collect_descendants(dom, id, &mut dirty);
            }
            if reach.siblings
                && let Some(parent) = dom.get(id).and_then(|n| n.parent)
            {
                for &sib in dom.children(parent) {
                    dirty.insert(sib);
                }
            }
            if reach.ancestors {
                let mut cur = dom.get(id).and_then(|n| n.parent);
                while let Some(parent) = cur {
                    dirty.insert(parent);
                    cur = dom.get(parent).and_then(|n| n.parent);
                }
            }
        }
    }
    // Stage 10 Rec 4: `:has()` anchors are ancestors of the changed
    // element, so they belong in this same expansion. The re-check
    // is still stubbed (returns no nodes — `:has()` matching is not
    // implemented), so this changes nothing today; the gate and the
    // TODO live in `has_anchor_recheck` below.
    for id in has_anchor_recheck(state, changed) {
        dirty.insert(id);
    }
    dirty.into_iter().collect()
}

/// The `:has()` anchor re-check for a restyle (Stage 10 Rec 4,
/// bookkeeping only). Gate first, walk second: the sheet's
/// `:has()` inventory is asked whether any feature of the changed
/// nodes appears in a `:has()` argument, and only then would the
/// ancestors be walked re-checking anchors.
///
/// TODO(Stage 10 Rec 4): the walk itself is NOT IMPLEMENTED.
/// `HasInvalidationIndex::recheck_anchors` (in `pluto-css`) is the
/// stub that will return the candidate rules' anchors to mark
/// dirty; until `:has()` matching lands it returns empty, so this
/// function returns no nodes and `:has()` still never matches —
/// behaviour identical to before this bookkeeping existed. Do not
/// "just wire up matching" here: a naive re-run of
/// `selector_matches` on every ancestor after every change is the
/// quadratic trap the Rec 4 design names.
fn has_anchor_recheck(state: &TabState, changed: &[NodeId]) -> Vec<NodeId> {
    let Some(doc) = state.document.as_ref() else {
        return Vec::new();
    };
    let index = &doc.sheet().pseudo_class_index.has;
    if index.is_empty() {
        return Vec::new();
    }
    let features: Vec<pluto_css::HasArgFeature> = changed
        .iter()
        .flat_map(|&id| has_features_for(state, id))
        .collect();
    if !index.could_affect_any(&features) {
        return Vec::new();
    }
    // Gate passed — a `:has()` argument mentions a changed feature.
    // The ancestor walk goes here once matching exists; today the
    // stub returns no candidate rules, so no anchor is marked.
    let _ = index.recheck_anchors(&features);
    Vec::new()
}

/// The `:has()`-relevant features of one element (Stage 10 Rec 4):
/// its tag, classes, id, and attribute names from the DOM, plus
/// the dynamic pseudo-class state the shell tracks for it
/// (`:hover` / `:active` / `:focus` / `:visited`). The later
/// `:has()` build reads these through
/// `HasInvalidationIndex::could_affect`; structural features
/// (`:first-child`, `:empty`, ...) are not named here — a
/// sibling/child-structure change alters them without any feature
/// on the changed element itself, so the later build must treat
/// structure changes as affecting any argument that mentions one
/// (the inventory records those names; see `pluto-css`).
fn has_features_for(state: &TabState, id: NodeId) -> Vec<pluto_css::HasArgFeature> {
    let mut out = Vec::new();
    if let Some(doc) = state.document.as_ref() {
        let dom = doc.dom();
        if let Some(node) = dom.get(id) {
            if let Some(tag) = node.tag() {
                out.push(pluto_css::HasArgFeature::type_selector(tag));
            }
            if let Some(class) = node.attr("class") {
                for c in class.split_whitespace() {
                    out.push(pluto_css::HasArgFeature::class(c));
                }
            }
            if let Some(i) = node.attr("id") {
                out.push(pluto_css::HasArgFeature::id(i));
            }
            for (name, _) in &node.attrs {
                out.push(pluto_css::HasArgFeature::attribute(name));
            }
        }
    }
    if state.element_state.hover.contains(&id) {
        out.push(pluto_css::HasArgFeature::pseudo_class("hover"));
    }
    if state.element_state.active.contains(&id) {
        out.push(pluto_css::HasArgFeature::pseudo_class("active"));
    }
    if state.element_state.focus.contains(&id) {
        out.push(pluto_css::HasArgFeature::pseudo_class("focus"));
    }
    if state.element_state.visited.contains(&id) {
        out.push(pluto_css::HasArgFeature::pseudo_class("visited"));
    }
    out
}

/// All descendants of `id` (exclusive), into `out`.
fn collect_descendants(dom: &pluto_html::Dom, id: NodeId, out: &mut HashSet<NodeId>) {
    for &child in dom.children(id) {
        out.insert(child);
        collect_descendants(dom, child, out);
    }
}

/// Apply a restyle: sync the host's element-state copy (the
/// forced-flush path reads it), mark the dirty nodes on the live
/// Dom, and re-layout + submit. The incremental path re-resolves
/// styles for the dirty nodes; a failed attempt falls back to a
/// full rebuild. No-op when there is no document yet.
async fn restyle(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    dirty: &[NodeId],
) {
    // Stage 13 Rec 8: form pseudo-classes (`:valid` / `:invalid` /
    // `:required` / `:disabled` / `:checked` / `:read-only`) are
    // derived state — re-derive them from the live `Dom` before
    // every restyle, so a value edit flips them on the next pass.
    sync_form_pseudo_state(state);
    {
        let mut host = state.host.lock().unwrap();
        host.set_element_state(state.element_state.clone());
        host.mark_dirty(dirty);
    }
    relayout_and_submit(state, events, std::time::Instant::now()).await;
}

/// The sheet's pseudo-class reach for `which` (`hover`, `active`,
/// or `focus`): which elements beyond the changed one a restyle
/// may touch. Empty when there is no document yet.
fn pseudo_reach(state: &TabState, which: &str) -> pluto_css::PseudoReach {
    state
        .document
        .as_ref()
        .map(|doc| {
            let index = &doc.sheet().pseudo_class_index;
            match which {
                "active" => index.active_reach,
                "focus" => index.focus_reach,
                _ => index.hover_reach,
            }
        })
        .unwrap_or_default()
}

/// A pointer move: hover restyle. The chain changes only when the
/// hit element (or its ancestors) change — moving within the same
/// element is a no-op. Moving off every element clears the chain.
async fn handle_pointer_move(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    x: f32,
    y: f32,
    buttons: u16,
) {
    let target = hit_test(state, x, y).await;
    // Stage 25: the cursor shape is computed on EVERY move,
    // before the hover-chain early return below — it can change
    // while the chain is unchanged (moving from link text to
    // the empty part of the same block keeps the chain but
    // leaves the link). Sent only when it changes.
    let kind = cursor_kind_for(state, target, x, y).await;
    if kind != state.last_cursor_kind {
        state.last_cursor_kind = kind;
        let _ = events.send(RendererToBrowser::CursorChanged { kind }).await;
    }
    // Text selection drag (highlight round): while the left
    // button is held and a selection is active, the focus
    // follows the pointer and the list re-collects. Runs even
    // when the hover chain is unchanged — dragging inside one
    // element is the common case — and even when the pointer
    // leaves every element (the focus clamps to the nearest
    // text at paint time). A move to the same point skips the
    // re-collect.
    if buttons & 1 == 1
        && let Some(mut selection) = state.text_selection
        && selection.focus != (x, y)
    {
        selection.focus = (x, y);
        set_text_selection(state, events, Some(selection)).await;
    }
    let Some(target) = target else {
        if !state.hovered.is_empty() {
            let old = std::mem::take(&mut state.hovered);
            state.element_state.hover.clear();
            let dirty = restyle_dirty_set(state, &old, pseudo_reach(state, "hover"));
            restyle(state, events, &dirty).await;
        }
        return;
    };
    let chain = hover_chain(state, target);
    if chain == state.hovered {
        return;
    }
    let old = std::mem::replace(&mut state.hovered, chain.clone());
    state.element_state.hover = chain.iter().copied().collect();
    let changed: Vec<NodeId> = old.iter().chain(&chain).copied().collect();
    let dirty = restyle_dirty_set(state, &changed, pseudo_reach(state, "hover"));
    restyle(state, events, &dirty).await;
}

/// A pointer press: `:active` restyle on the hit chain, and the
/// press target is recorded for click synthesis. The press also
/// hovers the chain — a press without a preceding move still
/// highlights. Only a left press records a click target.
async fn handle_pointer_down(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    x: f32,
    y: f32,
    button: Option<u8>,
) {
    // Stage 16 Phase 1, Rec 7: a trusted pointer press is a user
    // gesture — record it BEFORE hit-testing, so a press on empty
    // page still counts (the shell never forwards chrome clicks
    // here). `pointerdown` itself is not dispatched to JS yet;
    // activation is recorded from the `InputEvent` regardless.
    if let Some(js) = state.tab_js.as_mut() {
        js.note_user_activation();
    }
    let Some(target) = hit_test(state, x, y).await else {
        // Text selection (highlight round): a left press on
        // empty page clears any selection; other buttons leave
        // it alone (a right-click must not drop the selection).
        if button == Some(0) {
            set_text_selection(state, events, None).await;
            if let Some(js) = state.tab_js.as_mut() {
                js.clear_selection();
            }
        }
        return;
    };
    // Stage 13 Rec 3: a pointer press moves focus to the hit
    // element BEFORE the click dispatch (the click itself lands
    // on pointer-up) — a click on an input focuses it first.
    if state.focused != Some(target)
        && let Some(doc) = state.document.as_ref()
        && is_focusable(doc.dom(), target)
    {
        set_focus(state, events, Some(target)).await;
    }
    if button == Some(0) {
        state.pointer_down_target = Some(target);
    }
    let chain = hover_chain(state, target);
    let old_hover = std::mem::replace(&mut state.hovered, chain.clone());
    state.element_state.hover = chain.iter().copied().collect();
    state.active_element = Some(target);
    state.element_state.active = chain.iter().copied().collect();
    let changed: Vec<NodeId> = old_hover.iter().chain(&chain).copied().collect();
    let mut reach = pseudo_reach(state, "hover");
    reach |= pseudo_reach(state, "active");
    let dirty = restyle_dirty_set(state, &changed, reach);
    restyle(state, events, &dirty).await;
    // Text selection (highlight round): a left press on text
    // starts a drag selection (anchor = focus = press point);
    // a press elsewhere clears any selection. A press inside
    // a form control is left to the control's own caret
    // selection — the document selection must not paint over
    // an input's text.
    if button == Some(0) {
        let on_text = hit_glyph(state, x, y).await;
        let in_control = state
            .document
            .as_ref()
            .is_some_and(|doc| is_focusable(doc.dom(), target));
        let selection = if on_text && !in_control {
            Some(pluto_layout::TextSelection {
                anchor: (x, y),
                focus: (x, y),
            })
        } else {
            None
        };
        set_text_selection(state, events, selection).await;
        // Record 109 resume: a press that starts no drag clears
        // the JS selection with the paint selection (a press on
        // non-text, or inside a form control, drops the old one).
        if selection.is_none()
            && let Some(js) = state.tab_js.as_mut()
        {
            js.clear_selection();
        }
    }
}

/// A pointer release: clear `:active`, then synthesise the click
/// — a left release over its press target navigates a link, or
/// dispatches a bubbling click into the JS event loop (counters,
/// accordions). A release over a different element is no click.
async fn handle_pointer_up(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    x: f32,
    y: f32,
    button: Option<u8>,
) {
    if let Some(active) = state.active_element.take() {
        let chain = hover_chain(state, active);
        state.element_state.active.clear();
        let dirty = restyle_dirty_set(state, &chain, pseudo_reach(state, "active"));
        restyle(state, events, &dirty).await;
    }
    if button != Some(0) {
        return;
    }
    // Text selection (highlight round): a drag that selected
    // text keeps the selection and swallows the click — a
    // release over a link after selecting must not navigate
    // away. A plain click (collapsed selection) clears the
    // selection and clicks as before.
    if let Some(selection) = state.text_selection {
        if selection.anchor != selection.focus {
            // Record 109 resume: the drag is done — sync the JS
            // Selection with what the highlight paints, so
            // `getSelection().toString()` reads the dragged text.
            if let Some(js) = state.tab_js.as_mut() {
                js.set_selection_from_points(selection.anchor, selection.focus);
            }
            state.pointer_down_target.take();
            return;
        }
        set_text_selection(state, events, None).await;
        if let Some(js) = state.tab_js.as_mut() {
            js.clear_selection();
        }
    }
    let Some(down) = state.pointer_down_target.take() else {
        return;
    };
    let Some(target) = hit_test(state, x, y).await else {
        return;
    };
    if target != down {
        return;
    }
    // Dispatch the bubbling click FIRST, synchronously, link
    // or not: a page handler may preventDefault() to turn an
    // anchor into a menu/button (Google apps grid, SPA
    // routers) — navigating without dispatching made every
    // such anchor follow its href and never run its handler
    // (2026-12-23). Only an unprevented click runs the
    // anchor's default action (navigation, new epoch).
    // Stage 12 Rec 7: a typed mouse event, so the click
    // listener reads `clientX` / `clientY` / `button`
    // instead of a bare `click`.
    let not_prevented = match state.tab_js.as_mut() {
        Some(js) => js
            .dispatch_typed_event_sync(
                target,
                "click",
                true,
                TypedEventKind::Mouse {
                    client_x: x as f64,
                    client_y: y as f64,
                    button: 0,
                },
            )
            .unwrap_or(true),
        None => true,
    };
    if not_prevented && let Some(url) = click_target(state, x, y).await {
        // Record 171: a `javascript:` link in a no-JS view does
        // nothing — no execution (there is no realm) and no
        // error-page navigation either.
        if state.scripting
            || !url
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("javascript:")
        {
            if !handle_frame_link_target(state, events, target, &url).await { start_navigation(state, url); }
        }
    }
}

/// The innermost-first scroll chain under the cursor (page
/// coordinates), from the layout actor. Empty when the actor
/// holds no tree.
async fn scroll_chain(state: &TabState, x: f32, y: f32) -> Vec<ScrollChainEntry> {
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::ScrollChain {
            x,
            y,
            reply: reply_tx,
        })
        .is_err()
    {
        return Vec::new();
    }
    reply_rx.await.unwrap_or_default()
}

/// Maximum viewport (page) scroll offset from the layout actor
/// (Stage 10 Rec 2): `content - viewport` per axis, clamped at
/// zero. `(0, 0)` when the actor is gone or holds no tree — the
/// page scrolls nowhere rather than past its end.
async fn page_max_scroll(state: &TabState) -> (f32, f32) {
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::PageMaxScroll { reply: reply_tx })
        .is_err()
    {
        return (0.0, 0.0);
    }
    reply_rx.await.unwrap_or((0.0, 0.0))
}

/// Scroll the given page-space rects into view with the
/// smallest scroll that shows them (M10 Rec 6): when the
/// rects' span is already fully visible, no scroll; otherwise
/// scroll just enough to bring the nearest edge in — the
/// Firefox find behaviour, not the anchor jump-to-top. The
/// delta rides `ScrollViewport` (the shell owns the viewport
/// scroll) and `apply_viewport_scroll` syncs the actor's tree,
/// exactly like the scroll-to-anchor path in
/// `navigate_same_document` — the target clamps to the page's
/// max scroll, so a match past the end still lands as far as
/// the page goes.
async fn scroll_rects_into_view(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    rects: &[[f32; 4]],
) {
    if rects.is_empty() {
        return;
    }
    let top = rects.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min);
    let bottom = rects
        .iter()
        .map(|r| r[1] + r[3])
        .fold(f32::NEG_INFINITY, f32::max);
    let left = rects.iter().map(|r| r[0]).fold(f32::INFINITY, f32::min);
    let right = rects
        .iter()
        .map(|r| r[0] + r[2])
        .fold(f32::NEG_INFINITY, f32::max);
    let (vx, vy) = state.viewport_scroll;
    let (vw, vh) = state.css_viewport();
    let target_x = if left < vx {
        left
    } else if right > vx + vw {
        right - vw
    } else {
        vx
    };
    let target_y = if top < vy {
        top
    } else if bottom > vy + vh {
        bottom - vh
    } else {
        vy
    };
    if (target_x, target_y) == (vx, vy) {
        return;
    }
    let (max_x, max_y) = page_max_scroll(state).await;
    let clamped = (target_x.clamp(0.0, max_x), target_y.clamp(0.0, max_y));
    if clamped != state.viewport_scroll {
        let (dx, dy) = (clamped.0 - vx, clamped.1 - vy);
        state.viewport_scroll = clamped;
        if emit_tab(events, RendererToBrowser::ScrollViewport { dx, dy }).await {
            let _ = apply_viewport_scroll(state, events).await;
        }
    }
}

/// Maximum scroll offset of one scroll container from the layout
/// actor (Stage 10 Rec 2). `(0, 0)` when the actor is gone or the
/// node has no box — the container scrolls nowhere, and the whole
/// delta chains on.
async fn container_max_scroll(state: &TabState, id: NodeId) -> (f32, f32) {
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::ScrollMax {
            id,
            reply: reply_tx,
        })
        .is_err()
    {
        return (0.0, 0.0);
    }
    reply_rx.await.ok().flatten().unwrap_or((0.0, 0.0))
}

/// Apply a viewport scroll and submit the re-collected display
/// list (M6 Phase 3, Rec 1/3): the actor's tree learns the new
/// scroll (sticky offsets are scroll-derived), and the list
/// submits in the same frame — no layout, no observers, like a
/// container scroll frame (`apply_scrolls`).
async fn apply_viewport_scroll(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
) -> bool {
    if let Some(js) = state.tab_js.as_mut() {
        js.dispatch_window_event("scroll");
    }
    let started = std::time::Instant::now();
    let (canvas_live, canvas_new, svg_images) = collect_canvas_state(state);
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::SetViewportScroll {
            x: state.viewport_scroll.0,
            y: state.viewport_scroll.1,
            canvas_live,
            canvas_new,
            svg_images,
            reply: reply_tx,
        })
        .is_err()
    {
        return false;
    }
    match reply_rx.await {
        Ok(Some((display, sticky_moved, blobs))) => {
            // The tree is synced either way — but the list only
            // submits when a sticky box actually moved. Otherwise
            // the list is byte-identical to the cached one and a
            // submit would be a spurious event in the stream (the
            // shell scrolls its cached list on `ScrollViewport`).
            // The fresh Blobs are still announced: the drain
            // already consumed them, and the list names the
            // canvas Blob ids — skipping the announcement would
            // leave the shell without pixels the next list names.
            // (A canvas pixel change does not alter the list
            // bytes — only the resource — so skipping the submit
            // stays correct.)
            if !sticky_moved {
                return announce_blobs(state, events, blobs).await;
            }
            let collect_ms = started.elapsed().as_secs_f32() * 1000.0;
            state.last_display = Some(Arc::clone(&display));
            if !announce_blobs(state, events, blobs).await {
                return false;
            }
            let submit_started = std::time::Instant::now();
            let submitted = submit(state, events, display).await;
            state.frame_times.record(FrameSample {
                total_ms: started.elapsed().as_secs_f32() * 1000.0,
                layout_ms: 0.0,
                collect_ms,
                submit_ms: submit_started.elapsed().as_secs_f32() * 1000.0,
                layout_kind: RelayoutKind::NothingToDo,
            });
            submitted
        }
        _ => false,
    }
}

/// Apply several container scrolls at once and submit the single
/// re-collected display list (Stage 8 Rec 9). False when the actor
/// is gone or holds no tree.
async fn apply_scrolls(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    scrolls: Vec<(NodeId, f32, f32)>,
) -> bool {
    // Stage 10 Rec 7: a scroll frame re-collects without
    // re-laying out, so its cost is the ScrollMany round trip
    // (collect) plus the submit — no layout phase.
    let started = std::time::Instant::now();
    let (canvas_live, canvas_new, svg_images) = collect_canvas_state(state);
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::ScrollMany {
            scrolls: scrolls.clone(),
            canvas_live,
            canvas_new,
            svg_images,
            reply: reply_tx,
        })
        .is_err()
    {
        return false;
    }
    match reply_rx.await {
        Ok(Some((display, blobs))) => {
            let collect_ms = started.elapsed().as_secs_f32() * 1000.0;
            for (id, x, y) in scrolls {
                state.scroll_offsets.insert(id, (x, y));
            }
            if !announce_blobs(state, events, blobs).await {
                return false;
            }
            let submit_started = std::time::Instant::now();
            let submitted = submit(state, events, display).await;
            state.frame_times.record(FrameSample {
                total_ms: started.elapsed().as_secs_f32() * 1000.0,
                layout_ms: 0.0,
                collect_ms,
                submit_ms: submit_started.elapsed().as_secs_f32() * 1000.0,
                // No layout ran on a scroll frame (Stage 12 Rec 3).
                layout_kind: RelayoutKind::NothingToDo,
            });
            submitted
        }
        _ => false,
    }
}

/// Apply one axis of a wheel delta to a container offset (Stage 8
/// Rec 9, clamped Stage 10 Rec 2). Returns (new offset, remaining
/// delta). The offset clamps to `[0, max]`: a delta that would
/// carry it past either end is only partly consumed, and the
/// remainder chains onward — unless the container's
/// `overscroll-behavior` stops the chain, in which case the
/// remainder is dropped. A container already at its limit consumes
/// nothing, so the whole delta chains on.
fn consume_axis(offset: f32, delta: f32, max: f32, stops: bool) -> (f32, f32) {
    let next = (offset + delta).clamp(0.0, max);
    let consumed = next - offset;
    let mut remaining = delta - consumed;
    if stops {
        remaining = 0.0;
    }
    (next, remaining)
}

/// Emit a `ScrollViewport` delta and mirror it in
/// `state.viewport_scroll` (Stage 8 Rec 10, clamped Stage 10 Rec
/// 2): every viewport scroll flows through here, clamped to `[0,
/// page max]` per axis — the same `[0, max]` clamp the shell's
/// `compositor.scroll_by` applies — so the worker's mirror of the
/// shell scroll stays exact, and the IntersectionObserver step can
/// use it without a protocol change. Only the consumed part of the
/// delta is emitted: the shell clamps too, but sending the
/// unclamped remainder would desync the mirror from the shell.
/// Callers re-run the IntersectionObserver step after a scroll
/// (the geometry changed even though nothing re-laid out).
async fn emit_scroll_viewport(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    dx: f32,
    dy: f32,
) {
    let (max_x, max_y) = page_max_scroll(state).await;
    let next = (
        (state.viewport_scroll.0 + dx).clamp(0.0, max_x),
        (state.viewport_scroll.1 + dy).clamp(0.0, max_y),
    );
    let consumed = (
        next.0 - state.viewport_scroll.0,
        next.1 - state.viewport_scroll.1,
    );
    state.viewport_scroll = next;
    if consumed.0 != 0.0 || consumed.1 != 0.0 {
        emit_tab(
            events,
            RendererToBrowser::ScrollViewport {
                dx: consumed.0,
                dy: consumed.1,
            },
        )
        .await;
        // M6 Phase 3 (Rec 1/3): the actor's tree learns the new
        // scroll and the re-collected list submits — sticky
        // re-positions in the same frame as the scroll.
        apply_viewport_scroll(state, events).await;
    }
}

/// A wheel event (Stage 8 Rec 9): the worker owns the whole wheel.
/// The delta is scaled by mode (lines × 16 px, pages × the
/// viewport size, pixels as-is); a new gesture picks the
/// innermost-first container chain under the cursor, and the delta
/// walks it — each container consumes what it can up to its
/// maximum, the leftover chains onward, and the viewport takes the
/// rest (via `ScrollViewport`, which the shell clamps to `[0, page
/// max]` — the same clamp the worker's mirror applies).
#[allow(clippy::too_many_arguments)]
async fn handle_wheel(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    x: f32,
    y: f32,
    dx: f32,
    dy: f32,
    delta_mode: DeltaMode,
    phase: WheelPhase,
) {
    let (mut rx, mut ry) = match delta_mode {
        DeltaMode::Pixel => (dx, dy),
        DeltaMode::Line => (dx * 16.0, dy * 16.0),
        DeltaMode::Page => {
            let css = state.css_viewport();
            (dx * css.0, dy * css.1)
        }
    };
    if phase == WheelPhase::Began || state.wheel_chain.is_empty() {
        state.wheel_chain = scroll_chain(state, x, y).await;
    }
    state.wheel_idle_ticks = 0;
    let mut scrolls: Vec<(NodeId, f32, f32)> = Vec::new();
    for entry in state.wheel_chain.clone() {
        if rx == 0.0 && ry == 0.0 {
            break;
        }
        let (ox, oy) = state
            .scroll_offsets
            .get(&entry.id)
            .copied()
            .unwrap_or((0.0, 0.0));
        let (nx, rem_x) = consume_axis(
            ox,
            rx,
            entry.max_scroll.0,
            entry.overscroll_x.stops_chaining(),
        );
        let (ny, rem_y) = consume_axis(
            oy,
            ry,
            entry.max_scroll.1,
            entry.overscroll_y.stops_chaining(),
        );
        if (nx, ny) != (ox, oy) {
            scrolls.push((entry.id, nx, ny));
        }
        rx = rem_x;
        ry = rem_y;
    }
    let scrolled = !scrolls.is_empty();
    if scrolled {
        apply_scrolls(state, events, scrolls).await;
    }
    if rx != 0.0 || ry != 0.0 {
        emit_scroll_viewport(state, events, rx, ry).await;
    }
    // A scroll moved the page under the observed targets: re-run
    // the IntersectionObserver step on the retained tree (no
    // re-layout — the step reads the tree as it stands).
    if scrolled || rx != 0.0 || ry != 0.0 {
        run_intersection_observer_step(state).await;
        // Record 103: the same scroll may have moved a lazy
        // image into the prefetch margin — check now.
        check_lazy_images(state);
    }
}

/// The tab's scroll containers, excluding root/body (whose
/// overflow propagates to the viewport). Empty when the actor
/// holds no tree.
async fn scroll_containers(state: &TabState) -> Vec<NodeId> {
    let (reply_tx, reply_rx) = oneshot::channel();
    if state
        .layout_tx
        .send(LayoutJob::ScrollContainers { reply: reply_tx })
        .is_err()
    {
        return Vec::new();
    }
    reply_rx.await.unwrap_or_default()
}

/// A key press / release (Stage 8 Rec 9, Stage 13 Rec 2/4).
/// Releases dispatch a real `keyup` on the focused element.
/// Presses dispatch a cancelable `keydown` first (sync, so
/// `preventDefault()` suppresses the following input and the
/// default action); then editing keys mutate the focused text
/// control (`input` event + restyle), Enter submits, and the
/// remaining keys keep their M2 default actions. Repeats re-fire
/// the action (holding an arrow scrolls repeatedly). Keys are
/// ignored while the window is unfocused — the shell filters to
/// uncaptured keys only, so this is the worker-side half.
async fn handle_key(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    key: &str,
    pressed: bool,
    modifiers: pluto_ipc::Modifiers,
) {
    if !state.window_focused {
        return;
    }
    if pressed {
        // Stage 16 Phase 1, Rec 7: a trusted key press is a user
        // gesture. Recorded before dispatch: a `preventDefault()`d
        // keydown still counts (the gesture happened), and a
        // keyup never counts.
        if let Some(js) = state.tab_js.as_mut() {
            js.note_user_activation();
        }
    }
    if !pressed {
        // A real `keyup` on the focused element (Stage 13 Rec 2).
        if let Some(focused) = state.focused
            && let Some(js) = state.tab_js.as_mut()
        {
            let _ = js.dispatch_typed_event_sync(
                focused,
                "keyup",
                true,
                TypedEventKind::Keyboard {
                    key: key.to_string(),
                    code: key_code(key),
                },
            );
        }
        return;
    }
    // Cancelable `keydown` on the focused element: a prevented
    // keydown suppresses the input AND the default action.
    if let Some(focused) = state.focused {
        let not_prevented = match state.tab_js.as_mut() {
            Some(js) => js
                .dispatch_typed_event_sync(
                    focused,
                    "keydown",
                    true,
                    TypedEventKind::Keyboard {
                        key: key.to_string(),
                        code: key_code(key),
                    },
                )
                .unwrap_or(true),
            None => true,
        };
        if !not_prevented {
            return;
        }
    }
    // Editing keys consume the key on a focused text control.
    if let Some(focused) = state.focused
        && handle_edit_key(state, events, focused, key, modifiers).await
    {
        return;
    }
    // Enter on a focused control submits / resets its form.
    if key == "Enter"
        && let Some(focused) = state.focused
        && submit_on_enter(state, events, focused).await
    {
        return;
    }
    match key {
        "Tab" => move_focus(state, events, !modifiers.shift).await,
        "Enter" | " " => activate_focused(state, events, key).await,
        "ArrowDown" => scroll_focused_or_viewport(state, events, 0.0, 40.0).await,
        "ArrowUp" => scroll_focused_or_viewport(state, events, 0.0, -40.0).await,
        "ArrowRight" => scroll_focused_or_viewport(state, events, 40.0, 0.0).await,
        "ArrowLeft" => scroll_focused_or_viewport(state, events, -40.0, 0.0).await,
        "PageDown" => scroll_focused_or_viewport(state, events, 0.0, state.css_viewport().1).await,
        "PageUp" => scroll_focused_or_viewport(state, events, 0.0, -state.css_viewport().1).await,
        // `Home` and `End` jump to the ends of the page: a huge
        // delta is "scroll to the top / bottom" — `emit_scroll_viewport`
        // clamps it at the page maximum (zero at the top), so the
        // emitted delta is exactly the remaining distance.
        "Home" => {
            emit_scroll_viewport(state, events, 0.0, -1e9).await;
            run_intersection_observer_step(state).await;
        }
        "End" => {
            emit_scroll_viewport(state, events, 0.0, 1e9).await;
            run_intersection_observer_step(state).await;
        }
        _ => {}
    }
}

/// The focusable elements in DOM order: links with `href`,
/// buttons, inputs, selects, textareas, and anything with a
/// `tabindex`. Pre-order walk from the document root.
fn focusable_in_order(doc: &Document) -> Vec<NodeId> {
    let mut out = Vec::new();
    let dom = doc.dom();
    if let Some(root) = dom.root() {
        walk_focusable(dom, root, &mut out);
    }
    out
}

fn walk_focusable(dom: &pluto_html::Dom, id: NodeId, out: &mut Vec<NodeId>) {
    if is_focusable(dom, id) {
        out.push(id);
    }
    for &child in dom.children(id) {
        walk_focusable(dom, child, out);
    }
}

fn is_focusable(dom: &pluto_html::Dom, id: NodeId) -> bool {
    if dom.tag(id) == Some("iframe") { return true; }
    // Stage 13 Rec 3: disabled controls are never focusable —
    // not by click, not by Tab, not by `focus()`.
    if dom.is_control_disabled(id) {
        return false;
    }
    if dom.attr(id, "tabindex").is_some() {
        return true;
    }
    match dom.tag(id) {
        Some("button" | "input" | "select" | "textarea") => true,
        Some("a") => dom
            .attr(id, "href")
            .map(|href| !href.trim().is_empty())
            .unwrap_or(false),
        _ => false,
    }
}

/// Move keyboard focus (Stage 8 Rec 9, Stage 13 Rec 3): Tab
/// forward, Shift+Tab backward, wrapping at the ends, in Tab
/// order (positive `tabindex` first, `tabindex="-1"` and disabled
/// controls excluded). The move goes through `set_focus`, so
/// `blur` / `focus` events fire and `activeElement` stays true.
async fn move_focus(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    forward: bool,
) {
    let Some(doc) = state.document.as_ref() else {
        return;
    };
    let focusable = tab_order(doc);
    if focusable.is_empty() {
        return;
    }
    let next = match state
        .focused
        .and_then(|f| focusable.iter().position(|&id| id == f))
    {
        Some(i) if forward => focusable[(i + 1) % focusable.len()],
        Some(i) => focusable[(i + focusable.len() - 1) % focusable.len()],
        None if forward => focusable[0],
        None => *focusable.last().unwrap(),
    };
    set_focus(state, events, Some(next)).await;
}

/// Activate the focused element (Stage 8 Rec 9): a link navigates,
/// a button/input/select/textarea dispatches a click into the JS
/// event loop. Space on a non-activatable element scrolls a page
/// down; Enter on one does nothing.
async fn activate_focused(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    key: &str,
) {
    let Some(focused) = state.focused else {
        if key == " " {
            scroll_focused_or_viewport(state, events, 0.0, state.css_viewport().1).await;
        }
        return;
    };
    let (tag, href) = {
        let Some(doc) = state.document.as_ref() else {
            return;
        };
        (
            doc.dom().tag(focused).map(|t| t.to_string()),
            page::find_link_href(doc, focused),
        )
    };
    match tag.as_deref() {
        Some("a") => {
            // Same rule as pointer clicks: dispatch first,
            // navigate only if the handler did not
            // preventDefault() (menu anchors).
            let not_prevented = match state.tab_js.as_mut() {
                Some(js) => js
                    .dispatch_typed_event_sync(
                        focused,
                        "click",
                        true,
                        TypedEventKind::Keyboard {
                            key: key.to_string(),
                            code: match key {
                                "Enter" => "Enter".to_string(),
                                " " => "Space".to_string(),
                                other => other.to_string(),
                            },
                        },
                    )
                    .unwrap_or(true),
                None => true,
            };
            if not_prevented && let Some(url) = href {
                start_navigation(state, url);
            }
        }
        Some("button" | "input" | "select" | "textarea") => {
            if let Some(js) = state.tab_js.as_mut() {
                // Stage 12 Rec 7: a typed keyboard event, so
                // the click listener reads which key activated
                // the element (`Enter` / ` `) instead of a bare
                // `click`. The event type stays `click` — this
                // is a click synthesised from the keyboard.
                let code = match key {
                    "Enter" => "Enter",
                    " " => "Space",
                    other => other,
                };
                js.dispatch_typed_event(
                    focused,
                    "click",
                    true,
                    TypedEventKind::Keyboard {
                        key: key.to_string(),
                        code: code.to_string(),
                    },
                );
            }
        }
        _ => {
            if key == " " {
                scroll_focused_or_viewport(state, events, 0.0, state.css_viewport().1).await;
            }
        }
    }
}

/// Scroll the focused element when it is a scroll container,
/// otherwise the viewport (Stage 8 Rec 9). A container at its
/// limit chains to the viewport — keyboard scroll has no
/// `overscroll-behavior` stop (unlike the wheel), so a key always
/// moves something when anything can move.
async fn scroll_focused_or_viewport(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    dx: f32,
    dy: f32,
) {
    if let Some(focused) = state.focused {
        let containers = scroll_containers(state).await;
        if containers.contains(&focused) {
            let (ox, oy) = state
                .scroll_offsets
                .get(&focused)
                .copied()
                .unwrap_or((0.0, 0.0));
            // Clamped to the container's maximum (Stage 10 Rec 2):
            // a key that would carry it past the end consumes
            // nothing, so it falls through to the viewport below —
            // keyboard scroll has no `overscroll-behavior` stop.
            let (max_x, max_y) = container_max_scroll(state, focused).await;
            let (nx, ny) = ((ox + dx).clamp(0.0, max_x), (oy + dy).clamp(0.0, max_y));
            if (nx, ny) != (ox, oy) {
                apply_scrolls(state, events, vec![(focused, nx, ny)]).await;
                run_intersection_observer_step(state).await;
                return;
            }
        }
    }
    emit_scroll_viewport(state, events, dx, dy).await;
    run_intersection_observer_step(state).await;
}

/// A resize: record the viewport and re-lay out the retained
/// document. Degenerate sizes carry no layout; a real size arrives
/// when the window is restored.
async fn resize(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    width: f32,
    height: f32,
) {
    if width < 1.0 || height < 1.0 {
        return;
    }
    if (width, height) == state.viewport {
        return;
    }
    state.viewport = (width, height);
    // Record 141 (M10 Rec 7): the shell reports the physical
    // viewport; the host, the JS realm, and the animation engine
    // all read the CSS viewport (physical / zoom).
    let css = state.css_viewport();
    state.host.lock().unwrap().set_viewport(css);
    // Compat round 1: the JS realm reads the same viewport for
    // `window.matchMedia` / `innerWidth` / `innerHeight`, so a
    // resize must reach the tab's JS handle too (not just the
    // layout host). `tab_js` is `None` before the first
    // navigation creates the realm — the default (1024×768)
    // already matches `state.viewport`'s initial value.
    if let Some(js) = state.tab_js.as_mut() {
        js.set_viewport(css.0, css.1);
        js.dispatch_window_event("resize");
    }
    // M6 Phase 3 (Rec 11): the engine resolves viewport units
    // against the current viewport.
    state.host.lock().unwrap().set_animation_viewport(css);
    if state.has_document {
        eprintln!("[pluto] worker viewport resized to {width}x{height}, re-layout");
        layout_and_submit(state, events, None, true, std::time::Instant::now()).await;
    }
}

/// Apply a page-zoom factor (record 141, M10 Rec 7): clamp to
/// the supported range, record it, re-point the host / JS realm
/// / animation engine at the new CSS viewport, and re-lay out.
/// A full rebuild, not an incremental pass — the CSS viewport
/// moved, so the retained tree's boxes are all stale. A no-op
/// when the factor is already current. With no document yet it
/// just records the factor — the first layout uses it.
async fn set_zoom(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    factor: f32,
) {
    let factor = factor.clamp(0.25, 5.0);
    if factor == state.zoom {
        return;
    }
    state.zoom = factor;
    state.element_state.device_pixel_ratio = state.device_pixel_ratio();
    let css = state.css_viewport();
    state.host.lock().unwrap().set_viewport(css);
    let dpr = state.device_pixel_ratio();
    if let Some(js) = state.tab_js.as_mut() {
        js.set_viewport(css.0, css.1);
        // devicePixelRatio = zoom x display scale.
        js.set_device_pixel_ratio(dpr);
    }
    state.host.lock().unwrap().set_animation_viewport(css);
    for frame in state.frames.values() {
        let _ = frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetZoom { factor, epoch: 0 }));
        let _ = frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::Resize { width: frame.size.0 * factor, height: frame.size.1 * factor }));
    }
    if state.has_document {
        eprintln!("[pluto] worker zoom set to {factor}, re-layout");
        layout_and_submit(state, events, None, false, std::time::Instant::now()).await;
    }
}

/// Apply a display scale (device px per logical px): clamp,
/// record, re-point JS + style state at the new
/// devicePixelRatio (zoom x scale), forward to child frames,
/// and re-lay out so resolution media queries re-evaluate.
/// The CSS viewport does not move. A no-op when unchanged.
async fn set_display_scale(
    state: &mut TabState,
    events: &tokio::sync::mpsc::Sender<RendererToBrowser>,
    scale: f32,
) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.1, 16.0)
    } else {
        1.0
    };
    if scale == state.display_scale {
        return;
    }
    state.display_scale = scale;
    state.element_state.device_pixel_ratio = state.device_pixel_ratio();
    let dpr = state.device_pixel_ratio();
    if let Some(js) = state.tab_js.as_mut() {
        js.set_device_pixel_ratio(dpr);
    }
    forward_to_frames(state, BrowserToRenderer::SetDisplayScale { scale });
    if state.has_document {
        eprintln!("[pluto] worker display scale set to {scale}, re-layout");
        layout_and_submit(state, events, None, false, std::time::Instant::now()).await;
    }
}


// ---- Stage 4 nested browsing contexts ----
struct FrameState {
    spec: crate::frames::FrameSpec,
    last_spec_key: String,
    override_source: bool,
    context: FrameContext,
    effective_sandbox: crate::frames::SandboxFlags,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<FrameCmd>,
    generation: u64,
    rect: Option<[f32;4]>,
    size: (f32,f32),
    display: Option<DisplayList>,
    remap: HashMap<ResourceId, ResourceId>,
    pending_resources: Vec<(ResourceId, Resource)>,
    scroll: (f32,f32),
    url: String,
    origin: String,
    loaded: bool,
    name: String,
    alive: bool,
    scripting: bool,
}
enum FrameCmd { Browser(BrowserToRenderer), Shutdown }
struct FrameEvent { node: NodeId, generation: u64, event: Option<RendererToBrowser>, closed: Option<String> }
fn frame_event(node: NodeId, generation: u64, event: RendererToBrowser) -> FrameEvent { FrameEvent{node,generation,event:Some(event),closed:None} }
fn apply_frame_context(state: &mut TabState, context: FrameContext) {
    state.frame_sandbox = crate::frames::SandboxFlags::from_context(&context);
    state.frame_allow = context.allow.clone();
    state.frame_name = context.name.clone();
    {
        let mut host = state.host.lock().unwrap();
        host.set_frame_tree_info(Some(pluto_js::host::FrameTreeInfo{parent_origin:context.parent_origin.clone(),top_origin:context.top_origin.clone(),depth:context.depth}));
        host.set_frame_sandbox_tokens(state.frame_sandbox.present, state.frame_sandbox.tokens());
        host.set_window_name_from_frame(&context.name);
    }
    state.frame_context = Some(context);
}
fn compute_document_origin(state: &TabState, url: &str) -> String {
    if let Some(context) = &state.frame_context {
        if !state.frame_sandbox.same_origin_allowed() { return "null".to_string(); }
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("data:") { return "null".to_string(); }
        if url.eq_ignore_ascii_case("about:blank") || url.eq_ignore_ascii_case("about:srcdoc") {
            if state.document_url.is_empty() || state.nav_epoch == 0 { return context.parent_origin.clone(); }
            return state.document_origin.clone();
        }
        return origin_of(url);
    }
    Origin::for_document(url, None, false).serialize()
}
fn resolution_base_for_navigation(state: &TabState, url: &str) -> Option<String> {
    let context = state.frame_context.as_ref()?;
    if url.eq_ignore_ascii_case("about:blank") || url.eq_ignore_ascii_case("about:srcdoc") {
        if let Some(doc) = &state.document { return Some(doc.effective_base_url().to_string()); }
        return Some(context.parent_base_url.clone());
    }
    None
}
fn frame_load_context(state: &TabState, url: &str) -> Option<page::FrameLoadContext> {
    let context = state.frame_context.as_ref()?;
    Some(page::FrameLoadContext{
        ancestor_origins: context.ancestor_origins.clone(),
        resolution_base_url: resolution_base_for_navigation(state,url),
        document_origin: Some(state.document_origin.clone()),
        allow_downloads: !state.frame_sandbox.present || state.frame_sandbox.allow_downloads,
    })
}
fn set_fetch_backend_for_navigation(state: &TabState, backend: &crate::js_host::PlutoFetchBackend, url: &str) {
    let effective = resolution_base_for_navigation(state,url).unwrap_or_else(|| url.to_string());
    backend.set_document_origin_serialized(url,&effective,&state.document_origin);
}
async fn emit_frame_loaded(state: &TabState, events: &tokio::sync::mpsc::Sender<RendererToBrowser>, url: &str, epoch: u64) {
    if state.frame_context.is_some() { let _ = emit_tab(events, RendererToBrowser::FrameLoaded{url:url.to_string(),epoch}).await; }
}
fn kill_all_frames(state: &mut TabState) {
    for (_,frame) in state.frames.drain() { let _ = frame.cmd_tx.send(FrameCmd::Shutdown); }
    state.focused_frame=None; state.hover_frame=None;
    state.frame_download_routes.clear(); state.frame_websocket_routes.clear(); state.frame_open_routes.clear();
}
fn forward_to_frames(state: &TabState, cmd: BrowserToRenderer) {
    for frame in state.frames.values() { let _ = frame.cmd_tx.send(FrameCmd::Browser(cmd.clone())); }
}
fn namespace_frame_id(frame_id: u64, original: u64) -> u64 { (frame_id<<32) | (original & 0xffff_ffff) }
fn denamespace_frame_id(id: u64) -> u64 { id & 0xffff_ffff }
fn route_frame_websocket_event(state: &TabState, socket_id: u64, event: &pluto_ipc::WebSocketEvent) -> bool {
    let Some(node)=state.frame_websocket_routes.get(&socket_id) else {return false};
    if let Some(frame)=state.frames.get(node) { let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::WebSocketEvent{socket_id:denamespace_frame_id(socket_id),event:event.clone()})); }
    true
}
fn route_frame_download(state: &TabState, download_id: u64, accepted: bool) -> bool {
    let Some(node)=state.frame_download_routes.get(&download_id) else {return false};
    if let Some(frame)=state.frames.get(node) {
        let cmd=if accepted{BrowserToRenderer::DownloadAccepted{download_id:denamespace_frame_id(download_id)}}else{BrowserToRenderer::DownloadCancelled{download_id:denamespace_frame_id(download_id)}};
        let _=frame.cmd_tx.send(FrameCmd::Browser(cmd));
    } true
}
fn route_frame_window_opened(state: &TabState, open_id: u64, tab_id: u64) -> bool {
    let Some(node)=state.frame_open_routes.get(&open_id) else {return false};
    if let Some(frame)=state.frames.get(node) { let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::WindowOpened{open_id:denamespace_frame_id(open_id),tab_id})); }
    true
}
fn user_activated(state: &TabState) -> bool { state.tab_js.as_ref().is_some_and(|js| js.user_activation_is_active() || js.user_activation_has_been_active()) }
fn frame_window_open_allowed(state: &TabState, req: &pluto_js::host::WindowOpenRequest) -> bool {
    if state.frame_context.is_none() { return true; }
    let target=req.target.to_ascii_lowercase();
    if target=="_top" || target=="_parent" {
        if !state.frame_sandbox.top_navigation_allowed(user_activated(state)) { eprintln!("[pluto] top navigation blocked by sandbox"); return false; }
        return true;
    }
    if !state.frame_sandbox.popups_allowed() { eprintln!("[pluto] popup blocked by sandbox"); return false; }
    true
}
fn drain_frame_host_requests(state: &mut TabState) {
    let (messages,parent_messages,navigations,top_navigations) = {
        let mut host=state.host.lock().unwrap();
        (host.take_pending_frame_messages(),host.take_pending_parent_messages(),host.take_pending_frame_navigations(),host.take_pending_top_navigations())
    };
    for (node,data_json,target_origin,source_origin) in messages {
        if let Some(frame)=state.frames.get(&node) { let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::FramePostMessage{data_json,target_origin,source_origin,source_is_parent:true})); }
    }
    for (node,url) in navigations { navigate_frame(state,node,url,true); }
    state.staged_parent_messages.extend(parent_messages);
    state.staged_top_navigations.extend(top_navigations);
}
async fn drain_staged_frame_requests(state: &mut TabState, events: &tokio::sync::mpsc::Sender<RendererToBrowser>) {
    for (data_json,target_origin,source_origin,to_top) in std::mem::take(&mut state.staged_parent_messages) {
        if state.frame_context.is_some() {
            let _=emit_tab(events,RendererToBrowser::FramePostMessage{data_json,target_origin,source_origin,to_top}).await;
        } else { eprintln!("[pluto] parent postMessage at top level dropped"); }
    }
    for url in std::mem::take(&mut state.staged_top_navigations) {
        if state.frame_context.is_some() {
            if !state.frame_sandbox.top_navigation_allowed(user_activated(state)) { eprintln!("[pluto] top navigation blocked by sandbox: {url}"); continue; }
            let _=emit_tab(events,RendererToBrowser::WindowOpen{open_id:0,url,target:"_top".to_string(),noopener:false,noreferrer:false}).await;
        } else { start_navigation(state,url); }
    }
}
fn handle_incoming_frame_message(state: &mut TabState, data_json: String, target_origin: String, source_origin: String, _source_is_parent: bool) {
    if !crate::frames::target_origin_allows(&target_origin,&state.document_origin) { return; }
    if let Some(js)=state.tab_js.as_mut() {
        let source=format!("typeof globalThis.__pluto_dispatch_parent_message + \":\" + (globalThis.__pluto_dispatch_parent_message && globalThis.__pluto_dispatch_parent_message({},{}))",serde_json::to_string(&data_json).unwrap_or_else(|_|"\"null\"".into()),serde_json::to_string(&source_origin).unwrap_or_else(|_|"\"null\"".into()));
        let _=js.eval_value(&source);
    }
    drain_host_requests(state);
}
fn navigate_frame(state: &mut TabState, node: NodeId, url: String, override_source: bool) {
    let Some(frame)=state.frames.get_mut(&node) else {return};
    if override_source { frame.override_source=true; }
    frame.loaded=false; frame.url=url.clone();
    frame.origin=crate::frames::frame_document_origin(&crate::frames::FrameSource::Url(url.clone()),&state.document_origin,&frame.effective_sandbox);
    update_frame_window_info(state,node);
    if let Some(frame)=state.frames.get(&node) {
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::CommitNavigation{url,state_json:None,traversal:false,scroll:(0.0,0.0),no_referrer:false}));
    }
}
fn update_frame_window_info(state: &TabState, node: NodeId) {
    let info=state.frames.get(&node).map(|frame| pluto_js::host::FrameWindowInfo{
        origin:frame.origin.clone(),url:frame.url.clone(),loaded:frame.loaded,
        same_origin: frame.origin!="null" && frame.origin==state.document_origin && state.document_origin!="null",
        name:frame.name.clone(),
    });
    state.host.lock().unwrap().set_frame_window_info(node,info);
}
fn has_live_frame_display(state: &TabState) -> bool { state.frames.values().any(|f| f.alive && f.display.is_some() && f.rect.is_some()) }
async fn composite_frames(state: &mut TabState, events: &tokio::sync::mpsc::Sender<RendererToBrowser>, display: Arc<DisplayList>) -> Arc<DisplayList> {
    if state.frames.is_empty() { return display; }
    // Announce pending child resources first.
    let mut pending=Vec::new();
    for frame in state.frames.values_mut() { pending.append(&mut frame.pending_resources); }
    for (id,resource) in pending {
        let _=emit_tab(events,RendererToBrowser::ResourceReady{epoch:state.nav_epoch,resource_id:id,resource}).await;
    }
    if !has_live_frame_display(state) { return display; }
    let mut out=(*display).clone();
    let zoom=state.zoom;
    for (node,frame) in state.frames.iter() {
        let (Some(child),Some(rect))=(frame.display.as_ref(),frame.rect) else {continue};
        if !frame.alive {continue;}
        let clip=[rect[0]*zoom,rect[1]*zoom,rect[2]*zoom,rect[3]*zoom];
        let origin=((rect[0]-frame.scroll.0)*zoom,(rect[1]-frame.scroll.1)*zoom);
        // Splice at the iframe's paint-order marker so later
        // siblings paint over the frame. No marker = hidden /
        // display:none iframe: do not composite (appending
        // would paint a hidden frame over the page).
        crate::frames::splice_frame_list_at_marker(
            &mut out,child,clip,origin,&frame.remap,
            pluto_layout::LayoutTree::dom_key(*node),
        );
    }
    Arc::new(out)
}


async fn sync_frames(state: &mut TabState, events: &tokio::sync::mpsc::Sender<RendererToBrowser>) {
    if state.document_epoch != Some(state.nav_epoch) { return; }
    let (dom, base_url) = {
        let host=state.host.lock().unwrap();
        (host.dom_snapshot(), host.effective_base_url().unwrap_or_else(|| state.document_url.clone()))
    };
    let specs=crate::frames::discover_frames(&dom,&base_url);
    let depth=state.frame_context.as_ref().map(|c|c.depth).unwrap_or(0);
    let mut seen=HashSet::new();
    for spec in specs {
        seen.insert(spec.node);
        // Rect query (layout actor retained tree).
        let rect={
            let (tx,rx)=oneshot::channel();
            if state.layout_tx.send(LayoutJob::NodeRect{id:spec.node,reply:tx}).is_ok() {
                rx.await.ok().flatten().map(|g|[g.x as f32,g.y as f32,g.width as f32,g.height as f32])
            } else {None}
        };
        if depth+1>crate::frames::MAX_FRAME_DEPTH {
            eprintln!("[pluto] iframe depth cap {} reached; frame not spawned",crate::frames::MAX_FRAME_DEPTH);
            state.host.lock().unwrap().set_frame_window_info(spec.node,None);
            continue;
        }
        if spec.loading_lazy {
            if let Some(rect)=rect {
                let (vx,vy)=state.viewport_scroll; let (vw,vh)=state.css_viewport();
                let near=rect[0]+rect[2]>vx-200.0 && rect[0]<vx+vw+200.0 && rect[1]+rect[3]>vy-200.0 && rect[1]<vy+vh+200.0;
                if !near && !state.frames.contains_key(&spec.node) { continue; }
            }
        }
        let effective=crate::frames::SandboxFlags::inherit(&state.frame_sandbox,&spec.sandbox);
        let scripting=state.scripting && effective.scripts_allowed();
        let load_key=spec.load_key();
        let existing=state.frames.get(&spec.node).map(|f|(f.last_spec_key.clone(),f.override_source,f.scripting,f.size,f.rect));
        match existing {
            None => {
                spawn_frame(state,spec,rect,effective,scripting,base_url.clone());
            }
            Some((last_key,override_source,old_scripting,old_size,old_rect)) => {
                let size=rect.map(|r|(r[2].max(1.0),r[3].max(1.0))).unwrap_or(spec.initial_size());
                let mut respawn=false;
                if let Some(frame)=state.frames.get_mut(&spec.node) {
                    frame.rect=rect.or(frame.rect);
                    if size!=old_size { frame.size=size; let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::Resize{width:size.0*state.zoom,height:size.1*state.zoom})); }
                    frame.spec=spec.clone();
                }
                if scripting!=old_scripting { respawn=true; }
                if load_key!=last_key {
                    if let Some(frame)=state.frames.get_mut(&spec.node) { frame.last_spec_key=load_key.clone(); frame.override_source=false; }
                    if respawn {
                        kill_frame(state,spec.node);
                        spawn_frame(state,spec,rect,effective,scripting,base_url.clone());
                    } else {
                        send_frame_context(state,spec.node,&spec,&effective);
                        navigate_frame_source(state,spec.node,&spec);
                    }
                } else if respawn {
                    kill_frame(state,spec.node);
                    spawn_frame(state,spec,rect,effective,scripting,base_url.clone());
                } else {
                    // Name/allow updates without reload.
                    if let Some(frame)=state.frames.get_mut(&spec.node) { frame.name=spec.name.clone(); }
                    update_frame_window_info(state,spec.node);
                }
                let _=(override_source,old_rect);
            }
        }
    }
    let removed:Vec<NodeId>=state.frames.keys().copied().filter(|n|!seen.contains(n)).collect();
    for node in removed { kill_frame(state,node); state.host.lock().unwrap().set_frame_window_info(node,None); }
    if !state.frames.is_empty() {
        if let Some(display)=state.last_display.clone() { submit_if_changed(state,events,display).await; }
    }
}
fn kill_frame(state: &mut TabState, node: NodeId) {
    if let Some(frame)=state.frames.remove(&node) { let _=frame.cmd_tx.send(FrameCmd::Shutdown); }
    if state.focused_frame==Some(node){state.focused_frame=None;}
    if state.hover_frame==Some(node){state.hover_frame=None;}
}
fn make_frame_context(state: &mut TabState, spec: &crate::frames::FrameSpec, effective: &crate::frames::SandboxFlags, base_url: &str) -> FrameContext {
    let frame_id=state.next_frame_id; state.next_frame_id+=1;
    let depth=state.frame_context.as_ref().map(|c|c.depth).unwrap_or(0)+1;
    let mut ancestors=vec![state.document_origin.clone()];
    if let Some(parent)=&state.frame_context { ancestors.extend(parent.ancestor_origins.clone()); }
    let top_origin=state.frame_context.as_ref().map(|c|c.top_origin.clone()).unwrap_or_else(||state.document_origin.clone());
    let mut allow=spec.allow.clone();
    if spec.allowfullscreen { if !allow.is_empty(){allow.push_str("; ");} allow.push_str("fullscreen"); }
    FrameContext{frame_id,depth,parent_origin:state.document_origin.clone(),top_origin,ancestor_origins:ancestors,sandbox_tokens:effective.tokens(),sandboxed:effective.present,allow,name:spec.name.clone(),parent_base_url:base_url.to_string()}
}
fn send_frame_context(state: &mut TabState, node: NodeId, spec: &crate::frames::FrameSpec, effective: &crate::frames::SandboxFlags) {
    let base=state.host.lock().unwrap().effective_base_url().unwrap_or_else(||state.document_url.clone());
    let mut context=make_frame_context(state,spec,effective,&base);
    if let Some(frame)=state.frames.get_mut(&node) {
        context.frame_id=frame.context.frame_id;
        frame.context=context.clone(); frame.effective_sandbox=effective.clone();
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetFrameContext{context}));
    }
}
fn navigate_frame_source(state: &mut TabState, node: NodeId, spec: &crate::frames::FrameSpec) {
    let (url,origin,loaded) = match &spec.source {
        crate::frames::FrameSource::Url(url)=>(url.clone(),crate::frames::frame_document_origin(&spec.source,&state.document_origin,&state.frames.get(&node).map(|f|f.effective_sandbox.clone()).unwrap_or_default()),false),
        crate::frames::FrameSource::Srcdoc(_)=>("about:srcdoc".to_string(),crate::frames::frame_document_origin(&spec.source,&state.document_origin,&state.frames.get(&node).map(|f|f.effective_sandbox.clone()).unwrap_or_default()),false),
        crate::frames::FrameSource::Blank=>("about:blank".to_string(),crate::frames::frame_document_origin(&spec.source,&state.document_origin,&state.frames.get(&node).map(|f|f.effective_sandbox.clone()).unwrap_or_default()),false),
    };
    if let Some(frame)=state.frames.get_mut(&node) { frame.url=url; frame.origin=origin; frame.loaded=loaded; frame.scroll=(0.0,0.0); frame.display=None; }
    update_frame_window_info(state,node);
    let base=state.host.lock().unwrap().effective_base_url().unwrap_or_else(||state.document_url.clone());
    if let Some(frame)=state.frames.get(&node) {
        let cmd=match &spec.source {
            crate::frames::FrameSource::Srcdoc(html)=>BrowserToRenderer::CommitSrcdoc{html:html.clone(),base_url:base},
            crate::frames::FrameSource::Url(url)=>BrowserToRenderer::CommitNavigation{url:url.clone(),state_json:None,traversal:false,scroll:(0.0,0.0),no_referrer:!spec.referrer_policy.is_empty() && spec.referrer_policy.eq_ignore_ascii_case("no-referrer")},
            crate::frames::FrameSource::Blank=>BrowserToRenderer::CommitNavigation{url:"about:blank".to_string(),state_json:None,traversal:false,scroll:(0.0,0.0),no_referrer:false},
        };
        let _=frame.cmd_tx.send(FrameCmd::Browser(cmd));
    }
}
fn spawn_frame(state: &mut TabState, spec: crate::frames::FrameSpec, rect: Option<[f32;4]>, effective: crate::frames::SandboxFlags, scripting: bool, base_url: String) {
    let context=make_frame_context(state,&spec,&effective,&base_url);
    let size=rect.map(|r|(r[2].max(1.0),r[3].max(1.0))).unwrap_or(spec.initial_size());
    let (cmd_tx,cmd_rx)=tokio::sync::mpsc::unbounded_channel();
    let generation=context.frame_id;
    let origin=crate::frames::frame_document_origin(&spec.source,&state.document_origin,&effective);
    let url=match &spec.source{crate::frames::FrameSource::Url(u)=>u.clone(),crate::frames::FrameSource::Srcdoc(_)=>"about:srcdoc".into(),crate::frames::FrameSource::Blank=>"about:blank".into()};
    let frame=FrameState{spec:spec.clone(),last_spec_key:spec.load_key(),override_source:false,context:context.clone(),effective_sandbox:effective,cmd_tx,generation,rect,size,display:None,remap:HashMap::new(),pending_resources:Vec::new(),scroll:(0.0,0.0),url,origin,loaded:false,name:spec.name.clone(),alive:true,scripting};
    state.frames.insert(spec.node,frame);
    update_frame_window_info(state,spec.node);
    let driver=FrameDriverConfig{
        node:spec.node,generation,context:context.clone(),scripting,size,zoom:state.zoom,theme_dark:state.theme==Theme::Dark,
        visible:state.is_visible(),tab_visible:state.tab_visible,focused:state.window_focused,
        fetch_source:state.fetch_source.clone(),parent_tab_id:state.tab_id,parent_epoch:Arc::clone(&state.parent_nav_epoch),
        top_origin:context.top_origin.clone(),event_tx:state.frame_event_tx.clone(),
    };
    tokio::task::spawn_local(frame_driver(driver,cmd_rx));
    // Initial commands queue in order behind spawn in driver.
    if let Some(frame)=state.frames.get(&spec.node) {
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetFrameContext{context}));
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::Resize{width:size.0*state.zoom,height:size.1*state.zoom}));
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetZoom{factor:state.zoom,epoch:0}));
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetDisplayScale{scale:state.display_scale}));
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetVisible{visible:state.is_visible()}));
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetTabVisible{visible:state.tab_visible}));
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetFocused{focused:state.window_focused}));
        let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::SetTheme{dark:state.theme==Theme::Dark}));
    }
    navigate_frame_source(state,spec.node,&spec);
}
#[allow(dead_code)]
struct FrameDriverConfig{
    node:NodeId,generation:u64,context:FrameContext,scripting:bool,size:(f32,f32),zoom:f32,theme_dark:bool,visible:bool,tab_visible:bool,focused:bool,
    fetch_source:crate::broker::FetchSource,parent_tab_id:u64,parent_epoch:Arc<std::sync::atomic::AtomicU64>,top_origin:String,
    event_tx:tokio::sync::mpsc::UnboundedSender<FrameEvent>,
}
async fn spawn_frame_process(config:&FrameDriverConfig) -> Result<crate::renderer_process::RendererProcess,String> {
    #[cfg(feature="tok-js")]
    {
        use pluto_js::tok_worker::RendererSpawnMode;
        match pluto_js::tok_worker::renderer_spawn_mode() {
            RendererSpawnMode::Helper=>{
                let tab_id=config.context.frame_id;
                let scripting=config.scripting;
                // Helper spawn blocks on socket; run on blocking thread.
                let transport=tokio::task::spawn_blocking(move||pluto_js::tok_worker::spawn_renderer_transport(tab_id,scripting)).await.map_err(|e|e.to_string())??;
                return crate::renderer_process::RendererProcess::from_stream(transport.stream,transport.terminate).await.map_err(|e|e.to_string());
            }
            RendererSpawnMode::Unavailable=>return Err("frame spawn unavailable: sandboxed renderer has no spawn helper".to_string()),
            RendererSpawnMode::Direct=>{}
        }
    }
    let exe=std::env::var_os("PLUTO_RENDERER_EXE").map(std::path::PathBuf::from).or_else(||std::env::current_exe().ok()).ok_or_else(||"cannot find renderer executable".to_string())?;
    let mut envs:Vec<(String,String)>=Vec::new();
    for key in ["HOME","PLUTO_JS_ENGINE","PLUTO_TOK_SNAPSHOT_FILE","PLUTO_RENDERER_EXE","PLUTO_TOK_WORKER_EXE","TZ","LANG","LC_ALL","LC_CTYPE"] {
        if let Ok(value)=std::env::var(key){envs.push((key.to_string(),value));}
    }
    let env_refs:Vec<(&str,&str)>=envs.iter().map(|(k,v)|(k.as_str(),v.as_str())).collect();
    crate::renderer_process::RendererProcess::spawn_with_engine(&exe,&env_refs,config.context.frame_id,config.scripting,true).await.map_err(|e|e.to_string())
}
async fn frame_driver(config:FrameDriverConfig, mut cmd_rx:tokio::sync::mpsc::UnboundedReceiver<FrameCmd>) {
    let mut child=match spawn_frame_process(&config).await {
        Ok(child)=>child,
        Err(reason)=>{ let _=config.event_tx.send(FrameEvent{node:config.node,generation:config.generation,event:None,closed:Some(reason)}); return; }
    };
    let (fetch_tx,mut fetch_rx)=tokio::sync::mpsc::unbounded_channel::<ResourceEvent>();
    let mut cancels:HashMap<u64,CancellationToken>=HashMap::new();
    loop {
        tokio::select!{
            cmd=cmd_rx.recv()=>{
                match cmd{
                    Some(FrameCmd::Browser(message))=>{
                        if child.send(&message).await.is_err(){break;}
                    }
                    Some(FrameCmd::Shutdown)|None=>{
                        let _=child.send(&BrowserToRenderer::Shutdown).await;
                        child.close().await;
                        return;
                    }
                }
            }
            event=fetch_rx.recv()=>{
                if let Some(event)=event {
                    let terminal=matches!(event,ResourceEvent::Done{..}|ResourceEvent::Error{..}|ResourceEvent::Cancelled{..});
                    let rid=event.request_id();
                    if child.send(&BrowserToRenderer::ResourceEvent(event)).await.is_err(){break;}
                    if terminal { cancels.remove(&rid); }
                }
            }
            message=child.recv()=>{
                match message{
                    Ok(Some(RendererToBrowser::RequestResource(request)))=>{
                        serve_frame_resource(&config,request,fetch_tx.clone(),&mut cancels);
                    }
                    Ok(Some(RendererToBrowser::CancelResource{request_id}))=>{
                        if let Some(token)=cancels.remove(&request_id){token.cancel();}
                    }
                    Ok(Some(event))=>{
                        let _=config.event_tx.send(frame_event(config.node,config.generation,event));
                    }
                    Ok(None)=>break,
                    Err(e)=>{ let _=config.event_tx.send(FrameEvent{node:config.node,generation:config.generation,event:None,closed:Some(e.to_string())}); return; }
                }
            }
        }
    }
    let _=config.event_tx.send(FrameEvent{node:config.node,generation:config.generation,event:None,closed:Some("frame renderer exited".to_string())});
}
fn serve_frame_resource(config:&FrameDriverConfig, mut request:ResourceRequest, fetch_tx:tokio::sync::mpsc::UnboundedSender<ResourceEvent>, cancels:&mut HashMap<u64,CancellationToken>) {
    let child_request_id=request.request_id;
    // Namespace into parent loader/broker key space: child ids restart per frame and collide with parent favicon/document ids.
    request.request_id=0x8000_0000_0000_0000 | ((config.context.frame_id & 0x7fff_ffff) << 32) | (child_request_id & 0xffff_ffff);
    request.tab_id=config.parent_tab_id;
    request.epoch=config.parent_epoch.load(std::sync::atomic::Ordering::SeqCst);
    if request.destination==Destination::Document { request.destination=Destination::Iframe; }
    request.top_level_site=config.top_origin.clone();
    // Origin: keep child's stamped origin, except document navigation origin is target URL origin from navigate(); for srcdoc/blank/opaque subresources child fetch backend stamps document origin. Document request origin should be embedder for frame-src/CORS-ish checks.
    if request.destination==Destination::Iframe { request.origin=config.context.parent_origin.clone(); }
    let token=CancellationToken::new();
    cancels.insert(child_request_id,token.clone());
    let fetch=config.fetch_source.clone();
    tokio::task::spawn_local(async move{
        let (mut stream,stream_cancel)=fetch.fetch_stream(request,token.clone()).await;
        loop{
            tokio::select!{
                _=token.cancelled()=>{ stream_cancel.cancel().await; let _=fetch_tx.send(ResourceEvent::Cancelled{request_id:child_request_id}); break; }
                event=stream.recv()=>{
                    let Some(event)=event else {break};
                    let terminal=matches!(event,ResourceEvent::Done{..}|ResourceEvent::Error{..}|ResourceEvent::Cancelled{..});
                    let _=fetch_tx.send(event.with_request_id(child_request_id));
                    if terminal { stream_cancel.finish().await; break; }
                }
            }
        }
    });
}


async fn handle_frame_event(state:&mut TabState, events:&tokio::sync::mpsc::Sender<RendererToBrowser>, frame_event:FrameEvent) {
    let node=frame_event.node;
    let Some(frame)=state.frames.get(&node) else {return};
    if frame.generation!=frame_event.generation {return;}
    if let Some(reason)=frame_event.closed {
        eprintln!("[pluto] iframe renderer closed: {reason}");
        if let Some(frame)=state.frames.get_mut(&node){frame.alive=false;frame.display=None;frame.loaded=true;}
        update_frame_window_info(state,node);
        if let Some(js)=state.tab_js.as_mut(){js.dispatch_event(node,"load",false);}
        if let Some(display)=state.last_display.clone(){submit_if_changed(state,events,display).await;}
        return;
    }
    let Some(event)=frame_event.event else {return};
    match event {
        RendererToBrowser::DidCommit{url,..}=>{
            if let Some(frame)=state.frames.get_mut(&node){
                frame.url=url.clone(); frame.scroll=(0.0,0.0);
                frame.origin=if !frame.effective_sandbox.same_origin_allowed(){"null".into()}else if url.eq_ignore_ascii_case("about:blank")||url.eq_ignore_ascii_case("about:srcdoc"){state.document_origin.clone()}else if url.to_ascii_lowercase().starts_with("data:"){"null".into()}else{origin_of(&url)};
            }
            update_frame_window_info(state,node);
        }
        RendererToBrowser::LoadFailed{url,reason,..}=>{
            eprintln!("[pluto] iframe load failed {url}: {reason}");
            if let Some(frame)=state.frames.get_mut(&node){frame.url=url;frame.display=None;}
            update_frame_window_info(state,node);
        }
        RendererToBrowser::FrameLoaded{url,..}=>{
            if let Some(frame)=state.frames.get_mut(&node){frame.loaded=true;frame.url=url;}
            update_frame_window_info(state,node);
            if let Some(js)=state.tab_js.as_mut(){js.dispatch_event(node,"load",false);}
            drain_host_requests(state);
        }
        RendererToBrowser::SubmitDisplayList{bytes,..}=>{
            match DisplayList::from_bytes(&bytes){
                Ok(list)=>{ if let Some(frame)=state.frames.get_mut(&node){frame.display=Some(list);} }
                Err(e)=>eprintln!("[pluto] iframe display list decode failed: {e:?}"),
            }
            if let Some(display)=state.last_display.clone(){submit_if_changed(state,events,display).await;}
        }
        RendererToBrowser::ResourceReady{resource_id,resource,..}=>{
            let remapped={
                let frame=state.frames.get_mut(&node).unwrap();
                if let Some(id)=frame.remap.get(&resource_id){*id}else{
                    let id=ResourceId(state.next_frame_resource_id); state.next_frame_resource_id=state.next_frame_resource_id.wrapping_add(1).max(0x8000_0000);
                    frame.remap.insert(resource_id,id); id
                }
            };
            if let Some(frame)=state.frames.get_mut(&node){frame.pending_resources.push((remapped,resource));}
            if let Some(display)=state.last_display.clone(){submit_if_changed(state,events,display).await;}
        }
        RendererToBrowser::FramePostMessage{data_json,target_origin,source_origin,to_top}=>{
            if to_top && state.frame_context.is_some() {
                let _=emit_tab(events,RendererToBrowser::FramePostMessage{data_json,target_origin,source_origin,to_top:true}).await;
            } else if crate::frames::target_origin_allows(&target_origin,&state.document_origin) {
                if let Some(js)=state.tab_js.as_mut(){
                    let handle=node.data().as_ffi().to_string();
                    let source=format!("globalThis.__pluto_dispatch_frame_message && globalThis.__pluto_dispatch_frame_message({},{},{})",
                        serde_json::to_string(&data_json).unwrap_or_else(|_|"\"null\"".into()),
                        serde_json::to_string(&source_origin).unwrap_or_else(|_|"\"null\"".into()),
                        serde_json::to_string(&handle).unwrap_or_else(|_|"\"0\"".into()));
                    let _=js.eval_value(&source);
                }
                drain_host_requests(state);
            }
        }
        RendererToBrowser::WindowOpen{open_id,url,target,noopener,noreferrer}=>{
            handle_frame_window_open(state,events,node,open_id,url,target,noopener,noreferrer).await;
        }
        RendererToBrowser::WindowClose{..}=>{ eprintln!("[pluto] iframe window.close ignored"); }
        RendererToBrowser::WindowName{name}=>{
            if let Some(frame)=state.frames.get_mut(&node){frame.name=name;}
            update_frame_window_info(state,node);
        }
        RendererToBrowser::HistoryPush{url,..}|RendererToBrowser::HistoryReplace{url,..}=>{
            if let Some(frame)=state.frames.get_mut(&node){frame.url=url;}
            update_frame_window_info(state,node);
        }
        RendererToBrowser::HistoryGo{delta}=>eprintln!("[pluto] iframe history.go({delta}) not implemented"),
        RendererToBrowser::ConsoleLines{lines}=>{
            let lines=lines.into_iter().map(|(level,line)|(level,format!("[iframe] {line}"))).collect();
            let _=emit_tab(events,RendererToBrowser::ConsoleLines{lines}).await;
        }
        RendererToBrowser::ScrollViewport{dx,dy}=>{
            if let Some(frame)=state.frames.get_mut(&node){frame.scroll.0=(frame.scroll.0+dx).max(0.0);frame.scroll.1=(frame.scroll.1+dy).max(0.0);}
            if let Some(display)=state.last_display.clone(){submit_if_changed(state,events,display).await;}
        }
        RendererToBrowser::CompositingUpdate{updates,..}=>{
            // Apply salted ids into cached child list items where possible by resubmit; detailed transform mutation is in display items.
            let _=updates;
            if let Some(display)=state.last_display.clone(){submit_if_changed(state,events,display).await;}
        }
        RendererToBrowser::CursorChanged{kind}=>{
            if state.hover_frame==Some(node)||state.focused_frame==Some(node){let _=emit_tab(events,RendererToBrowser::CursorChanged{kind}).await;}
        }
        RendererToBrowser::WebSocketOpen{socket_id,url,protocols,origin}=>{
            let frame_id=state.frames.get(&node).map(|f|f.context.frame_id).unwrap_or(0);
            let namespaced=namespace_frame_id(frame_id,socket_id);
            state.frame_websocket_routes.insert(namespaced,node);
            let _=emit_tab(events,RendererToBrowser::WebSocketOpen{socket_id:namespaced,url,protocols,origin}).await;
        }
        RendererToBrowser::WebSocketSend{socket_id,data,is_binary}=>{
            let frame_id=state.frames.get(&node).map(|f|f.context.frame_id).unwrap_or(0);
            let _=emit_tab(events,RendererToBrowser::WebSocketSend{socket_id:namespace_frame_id(frame_id,socket_id),data,is_binary}).await;
        }
        RendererToBrowser::WebSocketClose{socket_id,code,reason}=>{
            let frame_id=state.frames.get(&node).map(|f|f.context.frame_id).unwrap_or(0);
            let _=emit_tab(events,RendererToBrowser::WebSocketClose{socket_id:namespace_frame_id(frame_id,socket_id),code,reason}).await;
        }
        RendererToBrowser::DownloadOffered{download_id,url,filename,origin,size,needs_keep_confirmation,epoch}=>{
            let allowed=state.frames.get(&node).is_some_and(|f|!f.effective_sandbox.present||f.effective_sandbox.allow_downloads);
            if !allowed { eprintln!("[pluto] iframe download blocked by sandbox"); return; }
            let frame_id=state.frames.get(&node).map(|f|f.context.frame_id).unwrap_or(0);
            let namespaced=namespace_frame_id(frame_id,download_id);
            state.frame_download_routes.insert(namespaced,node);
            let _=emit_tab(events,RendererToBrowser::DownloadOffered{download_id:namespaced,url,filename,origin,size,needs_keep_confirmation,epoch:state.nav_epoch}).await;
            let _=epoch;
        }
        RendererToBrowser::DownloadChunk{download_id,bytes}=>{
            let frame_id=state.frames.get(&node).map(|f|f.context.frame_id).unwrap_or(0);
            let _=emit_tab(events,RendererToBrowser::DownloadChunk{download_id:namespace_frame_id(frame_id,download_id),bytes}).await;
        }
        RendererToBrowser::DownloadStreamEnd{download_id}=>{
            let frame_id=state.frames.get(&node).map(|f|f.context.frame_id).unwrap_or(0);
            let _=emit_tab(events,RendererToBrowser::DownloadStreamEnd{download_id:namespace_frame_id(frame_id,download_id)}).await;
        }
        RendererToBrowser::DownloadGone{download_id}=>{
            let frame_id=state.frames.get(&node).map(|f|f.context.frame_id).unwrap_or(0);
            let _=emit_tab(events,RendererToBrowser::DownloadGone{download_id:namespace_frame_id(frame_id,download_id)}).await;
        }
        RendererToBrowser::CrossTabMessage{target_tab_id,data_json,target_origin,source_origin}=>{
            let _=emit_tab(events,RendererToBrowser::CrossTabMessage{target_tab_id,data_json,target_origin,source_origin}).await;
        }
        RendererToBrowser::BroadcastMessage{..}=>eprintln!("[pluto] iframe BroadcastChannel shell fan-out dropped (gap)"),
        RendererToBrowser::MetaCsp{..}|RendererToBrowser::CspViolation{..}=>eprintln!("[pluto] iframe CSP report dropped to avoid polluting parent broker state (gap)"),
        RendererToBrowser::VideoFrame{..}=>eprintln!("[pluto] iframe video frame dropped (gap)"),
        RendererToBrowser::TitleChanged{..}|RendererToBrowser::FaviconChanged{..}|RendererToBrowser::LoadProgress{..}|RendererToBrowser::Heartbeat|RendererToBrowser::SandboxReport{..}|RendererToBrowser::RendererMode{..}|RendererToBrowser::DevToolsEvalResult{..}|RendererToBrowser::DevToolsChildren{..}|RendererToBrowser::DevToolsNode{..}|RendererToBrowser::DevToolsPicked{..}|RendererToBrowser::FindResults{..}|RendererToBrowser::SnapshotCaptured{..}=>{}
        RendererToBrowser::RendererCrashed{reason}=>{
            eprintln!("[pluto] iframe renderer crashed: {reason}");
            if let Some(frame)=state.frames.get_mut(&node){frame.alive=false;frame.display=None;frame.loaded=true;}
            update_frame_window_info(state,node);
            if let Some(js)=state.tab_js.as_mut(){js.dispatch_event(node,"load",false);}
        }
        RendererToBrowser::RequestResource(_)|RendererToBrowser::CancelResource{..}=>{}
    }
}
async fn handle_frame_window_open(state:&mut TabState,events:&tokio::sync::mpsc::Sender<RendererToBrowser>,node:NodeId,open_id:u64,url:String,target:String,noopener:bool,noreferrer:bool){
    let Some(frame)=state.frames.get(&node) else {return};
    let sandbox=frame.effective_sandbox.clone(); let frame_id=frame.context.frame_id;
    let lower=target.to_ascii_lowercase();
    if lower=="_top"||lower=="_parent" {
        if !sandbox.top_navigation_allowed(user_activated(state)){eprintln!("[pluto] iframe top navigation blocked by sandbox");return;}
        if state.frame_context.is_some(){
            let _=emit_tab(events,RendererToBrowser::WindowOpen{open_id:0,url,target:"_top".into(),noopener,noreferrer}).await;
        } else { start_navigation(state,url); }
        return;
    }
    if !sandbox.popups_allowed(){eprintln!("[pluto] iframe popup blocked by sandbox");return;}
    let namespaced=namespace_frame_id(frame_id,open_id);
    state.frame_open_routes.insert(namespaced,node);
    let _=emit_tab(events,RendererToBrowser::WindowOpen{open_id:namespaced,url,target,noopener,noreferrer}).await;
}
fn frame_at_point(state:&TabState,x:f32,y:f32)->Option<(NodeId,[f32;4],(f32,f32))>{
    // Last discovered wins approximately; proper stacking is layout gap.
    state.frames.iter().filter(|(_,f)|f.alive).filter_map(|(node,f)|f.rect.map(|r|(*node,r,f.scroll))).filter(|(_,r,_)|x>=r[0]&&y>=r[1]&&x<r[0]+r[2]&&y<r[1]+r[3]).last()
}
fn forward_input_to_frame(state:&mut TabState,event:&InputEvent)->bool{
    match event{
        InputEvent::Pointer{kind,x,y,button,buttons,modifiers,timestamp_ms,pointer_id}=>{
            let Some((node,rect,scroll))=frame_at_point(state,*x,*y) else {
                if matches!(kind,PointerKind::Down){state.focused_frame=None;}
                return false;
            };
            state.hover_frame=Some(node);
            if matches!(kind,PointerKind::Down){state.focused_frame=Some(node);state.focused=Some(node);}
            let translated=InputEvent::Pointer{kind:*kind,x:x-rect[0]+scroll.0,y:y-rect[1]+scroll.1,button:*button,buttons:*buttons,modifiers:*modifiers,timestamp_ms:*timestamp_ms,pointer_id:*pointer_id};
            if let Some(frame)=state.frames.get(&node){let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::InputEvent(translated)));}
            true
        }
        InputEvent::Wheel{x,y,dx,dy,delta_mode,phase,modifiers,timestamp_ms}=>{
            let Some((node,rect,scroll))=frame_at_point(state,*x,*y) else {return false};
            state.hover_frame=Some(node);
            let translated=InputEvent::Wheel{x:x-rect[0]+scroll.0,y:y-rect[1]+scroll.1,dx:*dx,dy:*dy,delta_mode:*delta_mode,phase:*phase,modifiers:*modifiers,timestamp_ms:*timestamp_ms};
            if let Some(frame)=state.frames.get(&node){let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::InputEvent(translated)));}
            true
        }
        InputEvent::Key{..}=>{
            let Some(node)=state.focused_frame else {return false};
            if let Some(frame)=state.frames.get(&node){let _=frame.cmd_tx.send(FrameCmd::Browser(BrowserToRenderer::InputEvent(event.clone())));true}else{false}
        }
    }
}
async fn handle_frame_form_target(state:&mut TabState,events:&tokio::sync::mpsc::Sender<RendererToBrowser>,target:&str,_form:NodeId,_submitter:Option<NodeId>)->bool{
    // Form action/entries are computed in submit_form only for _self; for frame targets we currently gate and log POST/body gap.
    let lower=target.to_ascii_lowercase();
    if state.frame_context.is_some() && (lower=="_top"||lower=="_parent"){
        if !state.frame_sandbox.forms_allowed()||!state.frame_sandbox.top_navigation_allowed(user_activated(state)){eprintln!("[pluto] form top navigation blocked by sandbox");return true;}
        eprintln!("[pluto] form target {target} body relay not implemented (gap)");
        return true;
    }
    if lower=="_blank"{
        if state.frame_context.is_some()&&!state.frame_sandbox.popups_allowed(){eprintln!("[pluto] form popup blocked by sandbox");return true;}
        eprintln!("[pluto] form target _blank not implemented (gap)");
        return true;
    }
    let _=events; false
}
async fn handle_frame_link_target(state:&mut TabState,events:&tokio::sync::mpsc::Sender<RendererToBrowser>,target:NodeId,url:&str)->bool{
    let target_attr={
        let host=state.host.lock().unwrap();
        let dom=host.dom_snapshot();
        // Walk ancestors for <a target>.
        let mut cur=Some(target); let mut found=None;
        while let Some(id)=cur{
            if dom.tag(id)==Some("a"){found=dom.attr(id,"target").map(|s|s.to_string());break;}
            cur=dom.get(id).and_then(|n|n.parent);
        } found
    };
    let Some(target_attr)=target_attr else {return false};
    let lower=target_attr.to_ascii_lowercase();
    if lower.is_empty()||lower=="_self"{return false;}
    if lower=="_top"||lower=="_parent"{
        if state.frame_context.is_some(){
            if !state.frame_sandbox.top_navigation_allowed(user_activated(state)){eprintln!("[pluto] link top navigation blocked by sandbox");return true;}
            let _=emit_tab(events,RendererToBrowser::WindowOpen{open_id:0,url:url.to_string(),target:"_top".into(),noopener:false,noreferrer:false}).await;
            return true;
        }
        return false;
    }
    if lower=="_blank"{
        if state.frame_context.is_some()&&!state.frame_sandbox.popups_allowed(){eprintln!("[pluto] link popup blocked by sandbox");return true;}
        let _=emit_tab(events,RendererToBrowser::WindowOpen{open_id:0,url:url.to_string(),target:"_blank".into(),noopener:false,noreferrer:false}).await;
        return true;
    }
    // Named frame target: find iframe name in this document.
    let named=state.frames.iter().find(|(_,f)|f.name==target_attr).map(|(n,_)|*n);
    if let Some(node)=named{navigate_frame(state,node,url.to_string(),true);return true;}
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use pluto_ipc::BrowserToRenderer;
    use pluto_paint::DisplayItem;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const EXAMPLE_COM: &str = r#"<!doctype html>
<html>
<head>
    <title>Example Domain</title>
    <meta charset="utf-8" />
    <style type="text/css">
    body {
        background-color: #f0f0f2;
        margin: 0;
        padding: 0;
    }
    div {
        width: 600px;
        margin: 5em auto;
        padding: 2em;
        background-color: #fdfdff;
    }
    </style>
</head>
<body>
<div>
    <h1>Example Domain</h1>
    <p>This domain is for use in illustrative examples in documents.</p>
</div>
</body>
</html>"#;

    /// A page with one radial-gradient inline SVG (Stage 15,
    /// M7 Phase 2, Rec 5): the worker must rasterise it and
    /// announce the Blob's pixels before the submit that names
    /// them. Served at `/svg` by the test server below.
    const SVG_PAGE: &str = r#"<!doctype html>
<html>
<head><title>SVG</title></head>
<body>
<svg width="100" height="100" viewBox="0 0 100 100"><defs><radialGradient id="rg"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="white"/></radialGradient></defs><rect x="0" y="0" width="100" height="100" fill="url(#rg)"/></svg>
</body>
</html>"#;

    /// A second titled page for the stale-title test: its title
    /// differs from `EXAMPLE_COM`'s, so a re-emission of the old
    /// title during a stalled fetch is observable.
    const OTHER_PAGE: &str = r#"<!doctype html>
<html>
<head><title>Other Page</title></head>
<body><p>other</p></body>
</html>"#;

    /// Local server returning the example document, same pattern as
    /// pluto-net's and page's tests. No internet needed (hyper has
    /// no proxy support). `/slow` answers after 500 ms, so a
    /// navigation to it can be cancelled mid-flight. `/other`
    /// serves a differently-titled page for the stale-title test.
    async fn serve(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                if path == "/slow" {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                // Site-compat round: the late sheet takes 6 s — past
                // the 5 s render-blocking deadline — so the page commits
                // unstyled and the sheet must apply after commit.
                if path == "/late.css" {
                    tokio::time::sleep(Duration::from_secs(6)).await;
                }
                let (content_type, body): (&str, String) = if path == "/svg" {
                    ("text/html", SVG_PAGE.to_string())
                } else if path == "/other" {
                    ("text/html", OTHER_PAGE.to_string())
                } else if path == "/late" {
                    (
                        "text/html",
                        "<!doctype html><html><head><title>Late</title><link rel=\"stylesheet\" href=\"/late.css\"></head><body><p>Late sheet</p></body></html>"
                            .to_string(),
                    )
                } else if path == "/late.css" {
                    // Pure green: an exact f32 colour, so the test's
                    // exact-equality check on the glyph colour holds.
                    ("text/css", "p { color: #00ff00; }".to_string())
                } else if path == "/worker-page" {
                    // Record 165: the page spawns a dedicated
                    // worker, round-trips an object + a
                    // transferred ArrayBuffer, and titles itself
                    // with the computed reply.
                    (
                        "text/html",
                        "<!doctype html><html><head><title>Worker Page</title></head><body>                         <p>worker page</p><script>                         const w = new Worker('/worker.js');                         w.onmessage = (e) => { document.title =                            'worker:' + e.data.sum + ':' + e.data.bytes.join('-'); };                         w.onerror = (e) => { document.title = 'worker-error:' + e.message; };                         const buf = new Uint8Array([4, 5, 6]).buffer;                         w.postMessage({ n: 21, buf }, [buf]);                         </script></body></html>"
                            .to_string(),
                    )
                } else if path == "/worker.js" {
                    (
                        "text/javascript",
                        "onmessage = (e) => {                            postMessage({ sum: e.data.n * 2,                                          bytes: Array.from(new Uint8Array(e.data.buf)) });                          };"
                            .to_string(),
                    )
                } else {
                    ("text/html", EXAMPLE_COM.to_string())
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Guard holding `TEST_HOME_LOCK` with `HOME` pointed at a
    /// fresh temp dir for the whole span a worker tab is alive
    /// (see `TEST_HOME_LOCK` in `lib.rs`). A worker tab reads the
    /// profile at `TabState::new` and writes it back on shutdown,
    /// so it is a HOME-mutating test even though it never touches
    /// `HOME` itself — without this, a parallel
    /// permissions/storage/bookmarks/security round-trip test could
    /// swap `HOME` under it and corrupt the profile (Stage 10
    /// Rec 6). Restores `HOME` on drop; the guard must be held
    /// until the worker task has been awaited.
    struct WorkerHomeGuard {
        old: Option<std::ffi::OsString>,
        dir: std::path::PathBuf,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for WorkerHomeGuard {
        fn drop(&mut self) {
            // Restore HOME first; the lock field drops after this,
            // so no other HOME-mutating test can interleave.
            unsafe {
                match self.old.take() {
                    Some(v) => std::env::set_var("HOME", v),
                    None => std::env::remove_var("HOME"),
                }
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn worker_home() -> WorkerHomeGuard {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pluto-renderer-test-home-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = std::env::var_os("HOME");
        // SAFETY: HOME is only read by the persistence helpers,
        // which run on the tab thread while the lock is held.
        unsafe {
            std::env::set_var("HOME", &dir);
        }
        WorkerHomeGuard {
            old,
            dir,
            _lock: lock,
        }
    }

    /// Drive the worker directly (no iced): send commands in, read
    /// `RendererEvent` messages out. Returns the worker task handle
    /// and the channels, so each test drives its own worker — plus
    /// the `WorkerHomeGuard`, which the caller must hold until the
    /// worker task has ended (the tab reads the profile at startup
    /// and writes it back on shutdown).
    fn spawn_worker() -> (
        WorkerHomeGuard,
        tokio::task::JoinHandle<()>,
        pluto_ipc::CommandSender,
        mpsc::Receiver<crate::EngineMessage>,
    ) {
        let home = worker_home();
        let (cmd_tx, cmd_rx) = pluto_ipc::command_channel();
        let (event_tx, event_rx) = mpsc::channel(100);
        let handle = tokio::spawn(run_worker(0, cmd_rx, event_tx));
        (home, handle, cmd_tx, event_rx)
    }

    /// The cross-process worker bridge over an in-process transport
    /// (Stage 9 Rec 9): the same tab thread + layout actor as the
    /// in-process worker, driven through `run_worker_transport` with
    /// a channel transport standing in for the socketpair. A
    /// navigation to `about:blank` exercises the full pipeline with
    /// zero network (pluto-net rejects non-http(s) before any
    /// socket), and `Shutdown` ends the bridge with exit code 0.
    #[tokio::test]
    async fn worker_transport_bridge_exchanges_messages() {
        use pluto_ipc::transport::{channel_transport_pair, recv_renderer_message};
        let _home = worker_home();
        let (mut browser, renderer) = channel_transport_pair();
        let handle = tokio::spawn(run_worker_transport(renderer, 0));
        browser
            .send_message(&BrowserToRenderer::CommitNavigation {
                url: "about:blank".to_string(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .await
            .expect("navigation sends");
        // Record 137: `about:blank` renders locally — no fetch at
        // all — so the worker commits the blank page and paints
        // its background. Any `RequestResource` for it is a
        // regression (the old broker path answered it with
        // `invalid_url` and rendered the error page).
        let mut committed = false;
        let bytes = loop {
            let msg =
                tokio::time::timeout(Duration::from_secs(20), recv_renderer_message(&mut browser))
                    .await
                    .expect("first reply arrives in time")
                    .expect("recv succeeds")
                    .expect("a message arrives");
            match msg {
                RendererToBrowser::SubmitDisplayList { bytes, .. } => break bytes,
                RendererToBrowser::DidCommit { url, .. } => {
                    // DidCommit is emitted synchronously in
                    // `handle_nav_outcome`, before the layout
                    // actor submits the list.
                    assert_eq!(url, "about:blank", "commit is for the blank page");
                    committed = true;
                }
                RendererToBrowser::Heartbeat
                | RendererToBrowser::SandboxReport { .. }
                | RendererToBrowser::RendererMode { .. } => {}
                other => {
                    panic!("unexpected renderer message before the display list, got {other:?}")
                }
            }
        };
        assert!(committed, "DidCommit arrived for the blank page");
        {
            let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
            // The blank page paints exactly its background — one
            // full-viewport white fill, no glyphs, no error
            // content. (The old error page painted 5 items / 90
            // glyphs instead.) This worker never got a Resize, so
            // the viewport is the default one.
            let (vw, vh) = page::DEFAULT_VIEWPORT;
            assert_eq!(
                list.0.len(),
                1,
                "blank page paints only its background: {list:?}"
            );
            assert!(
                matches!(
                    &list.0[0],
                    pluto_paint::DisplayItem::FillRect {
                        x,
                        y,
                        width,
                        height,
                        color
                    } if *x == 0.0 && *y == 0.0 && *width == vw && *height == vh
                        && *color == [1.0, 1.0, 1.0, 1.0]
                ),
                "blank page background is one full-viewport white fill: {list:?}"
            );
        }
        browser
            .send_message(&BrowserToRenderer::Shutdown)
            .await
            .expect("shutdown sends");
        assert_eq!(
            handle.await.expect("bridge task ends"),
            0,
            "a clean Shutdown exits 0"
        );
    }

    /// Stage 13 Rec 12d: when the renderer process cannot be
    /// spawned at all, the bridge FAILS CLOSED by default — it
    /// reports a crash and stays alive awaiting a navigation,
    /// never silently running the page in-process.
    #[tokio::test]
    async fn renderer_bridge_fails_closed_when_spawn_fails() {
        let _home = worker_home();
        let (cmd_tx, cmd_rx) = pluto_ipc::command_channel();
        let (output_tx, mut output_rx) = mpsc::channel::<crate::EngineMessage>(100);
        let handle = tokio::spawn(run_renderer_bridge(
            0,
            std::path::Path::new("/nonexistent/pluto-browser"),
            cmd_rx,
            output_tx,
            false,
            Some(Duration::from_secs(WATCHDOG_SECS_DEFAULT)),
            &[],
            true,
            TabEngineKind::QuickJs,
        ));
        let event = tokio::time::timeout(Duration::from_secs(20), next_event(&mut output_rx))
            .await
            .expect("a renderer event arrives in time");
        assert!(
            matches!(
                event,
                RendererToBrowser::RendererCrashed { ref reason }
                    if reason.contains("in-process fallback disabled")
            ),
            "spawn failure reports a fail-closed crash, got {event:?}"
        );
        // The bridge stays alive: a later navigation retries the
        // spawn and reports the failure again instead of dying.
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: "about:blank".to_string(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("bridge takes the navigation");
        let event = tokio::time::timeout(Duration::from_secs(20), next_event(&mut output_rx))
            .await
            .expect("a renderer event arrives in time");
        assert!(
            matches!(
                event,
                RendererToBrowser::RendererCrashed { ref reason }
                    if reason.contains("respawn failed")
            ),
            "a later navigation retries the spawn, got {event:?}"
        );
        drop(cmd_tx);
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("bridge ends after the shell goes away")
            .expect("bridge task joins");
    }

    /// Stage 9 Rec 9 (gated by Stage 13 Rec 12d): with the
    /// fallback allowed — and only then — the bridge falls back
    /// to the in-process worker when the renderer process cannot
    /// be spawned at all. The flag is passed explicitly (never
    /// via process env — parallel tests would race on it).
    #[tokio::test]
    async fn renderer_bridge_falls_back_to_in_process_worker_when_spawn_fails() {
        let _home = worker_home();
        let (cmd_tx, cmd_rx) = pluto_ipc::command_channel();
        let (output_tx, mut output_rx) = mpsc::channel::<crate::EngineMessage>(100);
        let handle = tokio::spawn(run_renderer_bridge(
            0,
            std::path::Path::new("/nonexistent/pluto-browser"),
            cmd_rx,
            output_tx,
            true,
            Some(Duration::from_secs(WATCHDOG_SECS_DEFAULT)),
            &[],
            true,
            TabEngineKind::QuickJs,
        ));
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: "about:blank".to_string(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("bridge takes the navigation");
        let event = tokio::time::timeout(Duration::from_secs(20), next_event(&mut output_rx))
            .await
            .expect("a renderer event arrives in time");
        // about:blank loads: DidCommit or the first display list —
        // either proves the fallback worker served the navigation.
        assert!(
            matches!(
                event,
                RendererToBrowser::DidCommit { .. } | RendererToBrowser::SubmitDisplayList { .. }
            ),
            "fallback worker emits a navigation event, got {event:?}"
        );
        drop(cmd_tx);
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("bridge ends after the shell goes away")
            .expect("bridge task joins");
    }

    /// Read the next *structural* worker event, skipping the
    /// informational events that interleave freely with the
    /// navigation sequence: `LoadProgress` (reported during the
    /// document fetch, before `DidCommit`), `TitleChanged`
    /// (coalesced onto the display-list submit, after it),
    /// `FaviconChanged` (an async fetch that lands whenever it
    /// lands), `ResourceReady` (one per decoded image, in
    /// arrival order), `Heartbeat` (Stage 13 Rec 12b: every 5 s —
    /// silence-window tests would see one), and `SandboxReport`
    /// (Stage 13 Rec 12a: once, before the first navigation).
    /// Tests that assert on progress, titles, favicons,
    /// resources, heartbeats, or sandbox reports read the raw
    /// channel instead of this helper.
    async fn next_event(rx: &mut mpsc::Receiver<crate::EngineMessage>) -> RendererToBrowser {
        loop {
            match rx.next().await.expect("worker emits an event") {
                crate::EngineMessage::RendererEvent(_, event) => match event {
                    RendererToBrowser::LoadProgress { .. }
                    | RendererToBrowser::TitleChanged { .. }
                    | RendererToBrowser::FaviconChanged { .. }
                    | RendererToBrowser::ResourceReady { .. }
                    | RendererToBrowser::Heartbeat
                    | RendererToBrowser::SandboxReport { .. }
                    | RendererToBrowser::RendererMode { .. }
                    // Stage 17 (M9 stages 1–2): the console drain
                    // and the REPL answer are out-of-band too —
                    // they can arrive between any two navigation
                    // events, so the strict event readers skip
                    // them like the heartbeat.
                    | RendererToBrowser::ConsoleLines { .. }
                    | RendererToBrowser::DevToolsEvalResult { .. }
                    // Stage 18 (M9 stage 3): the inspector
                    // answers are out-of-band the same way — a
                    // drain arriving before `DidCommit` broke a
                    // worker test in stage 1–2, and these would
                    // do the same.
                    | RendererToBrowser::DevToolsChildren { .. }
                    | RendererToBrowser::DevToolsNode { .. }
                    | RendererToBrowser::DevToolsPicked { .. }
                    // Stage 25: the cursor shape is out-of-band
                    // the same way — a pointer move emits it, and
                    // a test that moves the pointer must not trip
                    // over it while waiting for a navigation event.
                    | RendererToBrowser::CursorChanged { .. } => continue,
                    event => return event,
                },
                other => panic!("expected a RendererEvent, got {other:?}"),
            }
        }
    }

    /// Like `next_event`, but returns every `RendererEvent`
    /// including the out-of-band ones `next_event` skips
    /// (`TitleChanged`, `LoadProgress`, …). `None` on timeout or
    /// a closed channel.
    async fn next_renderer_event(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
    ) -> Option<RendererToBrowser> {
        match tokio::time::timeout(Duration::from_secs(10), rx.next()).await {
            Ok(Some(crate::EngineMessage::RendererEvent(_, event))) => Some(event),
            _ => None,
        }
    }

    /// Send a left click (press + release) at page coordinates
    /// (Stage 8 Rec 9: a click is a Down + Up pair on the same
    /// target, not one `Click` event).
    fn send_click(cmd_tx: &pluto_ipc::CommandSender, x: f32, y: f32) {
        let pointer = |kind: PointerKind, buttons: u16| {
            BrowserToRenderer::InputEvent(InputEvent::Pointer {
                kind,
                x,
                y,
                button: Some(0),
                buttons,
                modifiers: pluto_ipc::Modifiers::default(),
                timestamp_ms: 0,
                pointer_id: 0,
            })
        };
        cmd_tx
            .send(pointer(PointerKind::Down, 1))
            .expect("worker takes the pointer down");
        cmd_tx
            .send(pointer(PointerKind::Up, 0))
            .expect("worker takes the pointer up");
    }

    /// Record 95 helper: evaluate one snippet in the worker's realm
    /// and return the formatted result. Console lines arriving
    /// meanwhile are collected into `console` (the drain fires
    /// once, so a line consumed here never arrives again).
    async fn record95_eval(
        cmd_tx: &pluto_ipc::CommandSender,
        event_rx: &mut mpsc::Receiver<crate::EngineMessage>,
        console: &mut Vec<String>,
        source: &str,
    ) -> String {
        cmd_tx
            .send(BrowserToRenderer::DevToolsEval {
                source: source.to_string(),
            })
            .expect("worker takes DevToolsEval");
        loop {
            match next_renderer_event(event_rx).await {
                Some(RendererToBrowser::DevToolsEvalResult { result }) => return result,
                Some(RendererToBrowser::ConsoleLines { lines }) => {
                    for (_, text) in lines {
                        console.push(text);
                    }
                }
                Some(_) => continue,
                None => return "<no result: worker went quiet>".to_string(),
            }
        }
    }

    /// Send one wheel event at page coordinates (Stage 8 Rec 9):
    /// a `Began` pixel-mode wheel, as the shell synthesises for a
    /// first wheel after idle.
    fn send_wheel(cmd_tx: &pluto_ipc::CommandSender, x: f32, y: f32, dx: f32, dy: f32) {
        cmd_tx
            .send(BrowserToRenderer::InputEvent(InputEvent::Wheel {
                x,
                y,
                dx,
                dy,
                delta_mode: DeltaMode::Pixel,
                phase: WheelPhase::Began,
                modifiers: pluto_ipc::Modifiers::default(),
                timestamp_ms: 0,
            }))
            .expect("worker takes the wheel event");
    }

    /// Send one pointer move at page coordinates (Stage 8 Rec 9).
    fn send_move(cmd_tx: &pluto_ipc::CommandSender, x: f32, y: f32) {
        cmd_tx
            .send(BrowserToRenderer::InputEvent(InputEvent::Pointer {
                kind: PointerKind::Move,
                x,
                y,
                button: None,
                buttons: 0,
                modifiers: pluto_ipc::Modifiers::default(),
                timestamp_ms: 0,
                pointer_id: 0,
            }))
            .expect("worker takes the pointer move");
    }

    /// Send one key press (Stage 8 Rec 9). `modifiers` defaults to
    /// none; pass a `Modifiers` with `shift: true` for Shift+Tab.
    fn send_key(
        cmd_tx: &pluto_ipc::CommandSender,
        key: &str,
        code: &str,
        modifiers: pluto_ipc::Modifiers,
    ) {
        cmd_tx
            .send(BrowserToRenderer::InputEvent(InputEvent::Key {
                key: key.to_string(),
                code: code.to_string(),
                pressed: true,
                repeat: false,
                modifiers,
                timestamp_ms: 0,
            }))
            .expect("worker takes the key event");
    }

    /// Send a key release (Stage 13 Rec 2: a real `keyup`).
    fn send_key_release(
        cmd_tx: &pluto_ipc::CommandSender,
        key: &str,
        code: &str,
        modifiers: pluto_ipc::Modifiers,
    ) {
        cmd_tx
            .send(BrowserToRenderer::InputEvent(InputEvent::Key {
                key: key.to_string(),
                code: code.to_string(),
                pressed: false,
                repeat: false,
                modifiers,
                timestamp_ms: 0,
            }))
            .expect("worker takes the key event");
    }

    /// Wait for a `SubmitDisplayList` satisfying `want` (other
    /// lists are skipped; anything else is a failure).
    async fn wait_for_list(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        timeout: Duration,
        want: impl Fn(&DisplayList) -> bool,
    ) -> Option<DisplayList> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let event = match tokio::time::timeout(remaining, next_event(rx)).await {
                Ok(event) => event,
                Err(_) => return None,
            };
            match event {
                RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                    let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                    if want(&list) {
                        return Some(list);
                    }
                }
                other => panic!("expected SubmitDisplayList while waiting, got {other:?}"),
            }
        }
    }

    /// True when no `DidCommit` arrives within `timeout`
    /// (other events — caret-blink resubmits included — are
    /// consumed and ignored).
    async fn no_commit_within(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        timeout: Duration,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return true;
            }
            let event = match tokio::time::timeout(remaining, next_event(rx)).await {
                Ok(event) => event,
                Err(_) => return true,
            };
            if matches!(event, RendererToBrowser::DidCommit { .. }) {
                return false;
            }
        }
    }

    /// Every glyph in a display list as (colour, x, y).
    fn glyph_colors(list: &DisplayList) -> Vec<([f32; 4], f32, f32)> {
        let mut out = Vec::new();
        for item in list.0.iter() {
            if let DisplayItem::Glyphs { color, glyphs } = item {
                for g in glyphs {
                    out.push((*color, g.x, g.y));
                }
            }
        }
        out
    }

    /// Wait for a `SubmitDisplayList` containing a glyph of
    /// `color` (a restyle resubmits), and return that list. Other
    /// display lists are skipped; anything else panics.
    async fn wait_for_glyph_color(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        color: [f32; 4],
        timeout: Duration,
    ) -> Option<DisplayList> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let event = match tokio::time::timeout(remaining, next_event(rx)).await {
                Ok(event) => event,
                Err(_) => return None,
            };
            match event {
                RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                    let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                    if glyph_colors(&list).iter().any(|(c, _, _)| *c == color) {
                        return Some(list);
                    }
                }
                other => {
                    panic!("expected SubmitDisplayList while waiting for a colour, got {other:?}")
                }
            }
        }
    }

    /// True when no event arrives within `timeout`.
    async fn no_event_within(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        timeout: Duration,
    ) -> bool {
        tokio::time::timeout(timeout, next_event(rx)).await.is_err()
    }

    #[tokio::test]
    async fn worker_loads_a_page_and_submits_its_display_list() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: url.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // The fetch commits first, then the display list lands.
        match next_event(&mut event_rx).await {
            RendererToBrowser::DidCommit { url: committed, .. } => {
                assert_eq!(committed, url);
            }
            other => panic!("expected DidCommit first, got {other:?}"),
        }
        let (epoch, bytes) = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList {
                epoch,
                bytes,
                resources,
            } => {
                assert!(resources.is_empty(), "no images in M1");
                (epoch, bytes)
            }
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        assert_eq!(epoch, 1, "first frame is epoch 1");
        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
        assert!(!list.is_empty());
        // The canvas covers the worker's default viewport.
        assert!(matches!(
            list.0[0],
            DisplayItem::FillRect {
                width: 1024.0,
                height: 768.0,
                ..
            }
        ));
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 15 (M7 Phase 2, Rec 5): a page with a
    /// radial-gradient inline SVG produces a `ResourceReady`
    /// BEFORE the `SubmitDisplayList` that names the Blob — the
    /// shell validates the list against its per-tab table, so a
    /// Blob without pixels would fail validation and drop the
    /// frame. Mirrors
    /// `worker_loads_a_page_and_submits_its_display_list`, with
    /// the `/svg` page. (`next_event` skips `ResourceReady`, so
    /// this test reads the channel raw until the submit lands.)
    #[tokio::test]
    async fn worker_announces_svg_blob_before_submit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/svg", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: url.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        let mut ready: Vec<(ResourceId, Resource)> = Vec::new();
        let (epoch, bytes) = loop {
            let msg = tokio::time::timeout(Duration::from_secs(20), event_rx.recv())
                .await
                .expect("an event arrives in time")
                .expect("worker emits an event");
            let event = match msg {
                crate::EngineMessage::RendererEvent(_, event) => event,
                other => panic!("expected a RendererEvent, got {other:?}"),
            };
            match event {
                RendererToBrowser::ResourceReady {
                    resource_id,
                    resource,
                    ..
                } => {
                    ready.push((resource_id, resource));
                }
                RendererToBrowser::SubmitDisplayList {
                    epoch,
                    bytes,
                    resources,
                } => {
                    assert!(resources.is_empty(), "resources travel out-of-band");
                    break (epoch, bytes);
                }
                // LoadProgress / TitleChanged / FaviconChanged /
                // Heartbeat / SandboxReport interleave freely.
                _ => {}
            }
        };
        assert_eq!(epoch, 1, "first frame is epoch 1");
        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
        let blob_ids: Vec<ResourceId> = list
            .0
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Blob { resource, .. } => Some(*resource),
                _ => None,
            })
            .collect();
        assert_eq!(blob_ids.len(), 1, "one radial svg = one Blob");
        let (_, ready_resource) = ready
            .iter()
            .find(|(id, _)| blob_ids.contains(id))
            .expect("the Blob's pixels arrived in a ResourceReady before the submit");
        assert!(
            matches!(
                ready_resource,
                Resource::Image {
                    width: 100,
                    height: 100,
                    rgba,
                } if !rgba.is_empty()
            ),
            "the announced resource is the 100x100 raster"
        );
        let mut table = ResourceTable::new();
        for (id, resource) in &ready {
            table.insert(*id, resource.clone());
        }
        list.validate(&table)
            .expect("the submitted list validates against the announced resources");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    #[tokio::test]
    async fn worker_relayouts_on_resize_without_refetching() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        let first_epoch = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, .. } => epoch,
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        // Resize: a new list, a newer epoch, the canvas at the new
        // size — and no second DidCommit (nothing refetched).
        cmd_tx
            .send(BrowserToRenderer::Resize {
                width: 400.0,
                height: 300.0,
            })
            .expect("worker takes Resize");
        let (epoch, bytes) = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, bytes, .. } => (epoch, bytes),
            other => panic!("expected SubmitDisplayList after resize, got {other:?}"),
        };
        assert!(epoch > first_epoch, "resize advances the epoch");
        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
        assert!(matches!(
            list.0[0],
            DisplayItem::FillRect {
                width: 400.0,
                height: 300.0,
                ..
            }
        ));
        // A resize to the same size is a no-op: no new list.
        cmd_tx
            .send(BrowserToRenderer::Resize {
                width: 400.0,
                height: 300.0,
            })
            .expect("worker takes Resize");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Follow-up 2 (Stage 10): shrinking the viewport re-clamps
    /// the worker's viewport scroll mirror — a `ScrollViewport`
    /// correction (negative, to the new maximum) arrives before
    /// the resized display list.
    #[tokio::test]
    async fn worker_resize_reclamps_the_viewport_scroll() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_overscroll_page(listener, "auto"));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        let first_epoch = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, .. } => epoch,
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        // The page is 1100px tall in a 768px viewport (max 332):
        // wheel down 200px in the tall spacer, where no container
        // sits, so the whole delta scrolls the viewport.
        send_wheel(&cmd_tx, 50.0, 500.0, 0.0, 200.0);
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!((dy - 200.0).abs() < 0.01, "viewport scrolled 200, got {dy}");
            }
            other => panic!("expected ScrollViewport after wheel down, got {other:?}"),
        }
        // Shrink the viewport to 1000px tall: the new maximum is
        // 100, below the current 200 — the resize must emit the
        // -100 correction before the new list lands.
        cmd_tx
            .send(BrowserToRenderer::Resize {
                width: 1024.0,
                height: 1000.0,
            })
            .expect("worker takes Resize");
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!((dy - (-100.0)).abs() < 0.01, "correction is -100, got {dy}");
            }
            other => panic!("expected ScrollViewport correction after resize, got {other:?}"),
        }
        let (epoch, bytes) = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, bytes, .. } => (epoch, bytes),
            other => panic!("expected SubmitDisplayList after resize, got {other:?}"),
        };
        assert!(epoch > first_epoch, "resize advances the epoch");
        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
        assert!(matches!(
            list.0[0],
            DisplayItem::FillRect {
                width: 1024.0,
                height: 1000.0,
                ..
            }
        ));
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    #[tokio::test]
    async fn worker_failed_load_renders_an_error_page() {
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: "ftp://example.com/".to_string(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // The error page arrives as a display list first, then the
        // reason for the status line.
        match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                assert!(!list.is_empty(), "error page still paints");
            }
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        }
        match next_event(&mut event_rx).await {
            RendererToBrowser::LoadFailed { url, reason, epoch } => {
                assert_eq!(url, "ftp://example.com/");
                assert!(!reason.is_empty());
                // One navigation into a fresh worker: epoch 1.
                assert_eq!(epoch, 1, "failure carries the navigation epoch");
            }
            other => panic!("expected LoadFailed, got {other:?}"),
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    #[tokio::test]
    async fn worker_cancels_the_old_navigation_when_a_new_one_commits() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let slow = format!("http://127.0.0.1:{}/slow", addr.port());
        let fast = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: slow,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // Before the slow fetch lands (500 ms), commit the fast one.
        tokio::time::sleep(Duration::from_millis(50)).await;
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: fast.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // The only DidCommit is the fast URL: the slow navigation
        // was cancelled by token, and any stale outcome it reports
        // is discarded by epoch — the old page never commits.
        match next_event(&mut event_rx).await {
            RendererToBrowser::DidCommit { url: committed, .. } => {
                assert_eq!(committed, fast);
            }
            other => panic!("expected DidCommit for the fast navigation, got {other:?}"),
        }
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Regression test (Google hunt 2026-11-28): navigating away
    /// from a titled page to a slow page, then resizing mid-fetch,
    /// re-emitted the OLD page's title — the tab said
    /// "Example Domain" while loading google.com. The worker only
    /// trusts a document whose epoch matches the current
    /// navigation, so a layout during the stall reads no title at
    /// all; the slow page's own title still arrives after it
    /// commits.
    #[tokio::test]
    async fn worker_does_not_reemit_the_old_title_during_a_stalled_fetch() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let first = format!("http://127.0.0.1:{}/other", addr.port());
        let slow = format!("http://127.0.0.1:{}/slow", addr.port());
        let nav = |url: String| BrowserToRenderer::CommitNavigation {
            url,
            state_json: None,
            traversal: false,
            scroll: (0.0, 0.0),
            no_referrer: false,
        };
        cmd_tx.send(nav(first)).expect("worker takes the command");
        // Wait for the first page's title.
        let mut first_titled = false;
        for _ in 0..50 {
            match next_renderer_event(&mut event_rx).await {
                Some(RendererToBrowser::TitleChanged { title, .. }) if title == "Other Page" => {
                    first_titled = true;
                    break;
                }
                Some(_) => continue,
                None => break,
            }
        }
        assert!(first_titled, "the first page's title arrives");
        // Start the slow navigation (500 ms), then resize
        // mid-fetch — the stall's layout is the stale read.
        cmd_tx
            .send(nav(slow.clone()))
            .expect("worker takes the command");
        tokio::time::sleep(Duration::from_millis(50)).await;
        cmd_tx
            .send(BrowserToRenderer::Resize {
                width: 900.0,
                height: 700.0,
            })
            .expect("worker takes the resize");
        // Drain until the slow page commits and titles: the old
        // title must never re-appear, the slow page's own title
        // must arrive.
        let mut saw_old_title = false;
        let mut committed = false;
        let mut new_titled = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let Some(event) = next_renderer_event(&mut event_rx).await else {
                break;
            };
            match event {
                RendererToBrowser::TitleChanged { title, .. } if title == "Other Page" => {
                    saw_old_title = true;
                }
                RendererToBrowser::TitleChanged { title, .. } if title == "Example Domain" => {
                    new_titled = true;
                }
                RendererToBrowser::DidCommit { url, .. } if url == slow => committed = true,
                _ => {}
            }
            if committed && new_titled {
                break;
            }
        }
        assert!(committed, "the slow page commits");
        assert!(
            !saw_old_title,
            "the old title must not re-emit during the stall"
        );
        assert!(new_titled, "the slow page's own title still arrives");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 165 functional proof: a page served over real
    /// HTTP spawns a dedicated worker from the same origin;
    /// the worker script is fetched through the broker path,
    /// an object + transferred ArrayBuffer round-trips, and
    /// the computed reply lands in the page title.
    #[tokio::test]
    async fn record165_worker_round_trip_over_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/worker-page", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut reply_title = None;
        while std::time::Instant::now() < deadline {
            let Some(event) = next_renderer_event(&mut event_rx).await else {
                break;
            };
            if let RendererToBrowser::TitleChanged { title, .. } = event
                && (title.starts_with("worker:") || title.starts_with("worker-error:"))
            {
                reply_title = Some(title);
                break;
            }
        }
        assert_eq!(
            reply_title.as_deref(),
            Some("worker:42:4-5-6"),
            "the worker reply titles the page"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Mutable server state for the record-166 service worker
    /// proof: flip `offline` to simulate the server going
    /// away, change `data` / `sw_version` for the update flow.
    #[derive(Clone)]
    struct SwServerState {
        offline: bool,
        data: String,
        sw_version: u8,
    }

    async fn serve_sw(
        listener: TcpListener,
        state: std::sync::Arc<std::sync::Mutex<SwServerState>>,
    ) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let state = std::sync::Arc::clone(&state);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let snapshot = state.lock().unwrap().clone();
                let (status, content_type, body): (u16, &str, String) = if snapshot.offline {
                    (500, "text/plain", "server offline".to_string())
                } else if path == "/sw-page" {
                    (
                            200,
                            "text/html",
                            "<!doctype html><html><head><title>SW Page</title></head><body>\
                             <p>sw page</p><script>\
                             (async () => { \
                               try { \
                                 if (navigator.serviceWorker.controller) { \
                                   const r = await fetch('/data.txt'); \
                                   document.title = 'sw:controlled:' + (await r.text()); \
                                   return; \
                                 } \
                                 await navigator.serviceWorker.register('/sw.js'); \
                                 await navigator.serviceWorker.ready; \
                                 document.title = 'sw:registered:' + \
                                   (navigator.serviceWorker.controller ? 'controlled' : 'uncontrolled'); \
                               } catch (e) { \
                                 document.title = 'sw:error:' + e.name; \
                               } \
                             })();\
                             </script></body></html>"
                                .to_string(),
                        )
                } else if path == "/sw.js" && snapshot.sw_version == 1 {
                    (
                        200,
                        "text/javascript",
                        "self.addEventListener('install', (e) => { \
                               e.waitUntil(caches.open('v1').then((c) => \
                                 c.addAll(['/sw-page', '/data.txt']))); \
                             }); \
                             self.addEventListener('activate', (e) => \
                               e.waitUntil(clients.claim())); \
                             self.addEventListener('fetch', (e) => { \
                               const url = new URL(e.request.url); \
                               if (url.pathname === '/api') { \
                                 e.respondWith(new Response('synthetic-api')); \
                               } else { \
                                 e.respondWith(caches.match(e.request).then((hit) => \
                                   hit || fetch(e.request))); \
                               } \
                             });"
                        .to_string(),
                    )
                } else if path == "/sw.js" && snapshot.sw_version == 2 {
                    (
                        200,
                        "text/javascript",
                        "self.addEventListener('install', (e) => { \
                               self.skipWaiting(); \
                               e.waitUntil(caches.open('v2').then((c) => \
                                 c.addAll(['/sw-page', '/data.txt']))); \
                             }); \
                             self.addEventListener('activate', (e) => { \
                               e.waitUntil((async () => { \
                                 await caches.delete('v1'); \
                                 await clients.claim(); \
                               })()); \
                             }); \
                             self.addEventListener('fetch', (e) => { \
                               const url = new URL(e.request.url); \
                               if (url.pathname === '/api') { \
                                 e.respondWith(new Response('synthetic-api-v2')); \
                               } else { \
                                 e.respondWith(caches.match(e.request).then((hit) => \
                                   hit || fetch(e.request))); \
                               } \
                             });"
                        .to_string(),
                    )
                } else if path == "/data.txt" {
                    (200, "text/plain", snapshot.data.clone())
                } else if path == "/api" {
                    (200, "text/plain", "network-api".to_string())
                } else {
                    (404, "text/plain", "not found".to_string())
                };
                let reason = if status == 200 { "OK" } else { "Error" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Wait for a `sw:` title, panicking with the last titles
    /// seen on timeout.
    async fn wait_sw_title(event_rx: &mut mpsc::Receiver<crate::EngineMessage>, want: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut seen: Vec<String> = Vec::new();
        while std::time::Instant::now() < deadline {
            let Some(event) = next_renderer_event(event_rx).await else {
                continue;
            };
            match event {
                RendererToBrowser::TitleChanged { title, .. } => {
                    if title == want {
                        return;
                    }
                    seen.push(title);
                }
                RendererToBrowser::ConsoleLines { lines } => {
                    for (level, text) in lines {
                        seen.push(format!("console[{level}]: {text}"));
                    }
                }
                _ => {}
            }
        }
        panic!("timed out waiting for title {want:?}; saw {seen:?}");
    }

    fn navigate_to(cmd_tx: &pluto_ipc::CommandSender, url: String) {
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
    }

    /// Record 166 functional proof over real HTTP: register a
    /// service worker, install caches the page + data, reload
    /// with the server offline is controlled and served from
    /// cache, `respondWith` serves a synthetic response, an
    /// update installs the changed script, cross-origin
    /// registration rejects, and unregister removes control.
    #[tokio::test]
    async fn record166_service_worker_offline_update_unregister() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_state = std::sync::Arc::new(std::sync::Mutex::new(SwServerState {
            offline: false,
            data: "data-v1".to_string(),
            sw_version: 1,
        }));
        tokio::spawn(serve_sw(listener, std::sync::Arc::clone(&server_state)));
        let (home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page = format!("http://127.0.0.1:{}/sw-page", addr.port());

        // 1. Register + install + claim.
        navigate_to(&cmd_tx, page.clone());
        wait_sw_title(&mut event_rx, "sw:registered:controlled").await;
        // Registration + caches persisted in the profile.
        let profile = home.dir.join(".config").join("pluto");
        assert!(
            profile.join("service-workers.json").exists(),
            "registration persisted"
        );
        assert!(
            profile.join("cache-storage.json").exists(),
            "cache storage persisted"
        );

        // 2. Server offline + data changed: reload is served
        // from cache (document and fetch both intercepted).
        {
            let mut state = server_state.lock().unwrap();
            state.offline = true;
            state.data = "data-changed".to_string();
        }
        navigate_to(&cmd_tx, page.clone());
        wait_sw_title(&mut event_rx, "sw:controlled:data-v1").await;

        // 3. Synthetic respondWith.
        let mut console = Vec::new();
        record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "fetch('/api').then((r) => r.text())\
             .then((t) => { document.title = 'sw:api:' + t; }); 'started'",
        )
        .await;
        wait_sw_title(&mut event_rx, "sw:api:synthetic-api").await;

        // 4. Cross-origin registration rejects.
        record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "navigator.serviceWorker.register('http://127.0.0.1:9/sw.js')\
             .then(() => { document.title = 'sw:xorigin:registered'; })\
             .catch((e) => { document.title = 'sw:xorigin:' + e.name; }); 'started'",
        )
        .await;
        wait_sw_title(&mut event_rx, "sw:xorigin:SecurityError").await;

        // 5. Update: v2 script + new data; skipWaiting
        // activates it, reload serves v2 cache.
        {
            let mut state = server_state.lock().unwrap();
            state.offline = false;
            state.sw_version = 2;
            state.data = "data-v2".to_string();
        }
        record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "navigator.serviceWorker.getRegistration()\
             .then((reg) => reg.update())\
             .then(() => { document.title = 'sw:updated'; })\
             .catch((e) => { document.title = 'sw:update-error:' + e.message; }); \
             'started'",
        )
        .await;
        wait_sw_title(&mut event_rx, "sw:updated").await;
        navigate_to(&cmd_tx, page.clone());
        wait_sw_title(&mut event_rx, "sw:controlled:data-v2").await;

        // 6. Unregister removes control: with the script gone
        // (404), a reload hits the network and registration
        // fails instead of serving from cache.
        record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "navigator.serviceWorker.getRegistration()\
             .then((reg) => reg.unregister())\
             .then((removed) => { \
               document.title = 'sw:unregistered:' + removed + ':' + \
                 (navigator.serviceWorker.controller === null); \
             }); 'started'",
        )
        .await;
        wait_sw_title(&mut event_rx, "sw:unregistered:true:true").await;
        server_state.lock().unwrap().sw_version = 0;
        navigate_to(&cmd_tx, page.clone());
        wait_sw_title(&mut event_rx, "sw:error:TypeError").await;

        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 169 functional proof over real HTTP: a page
    /// opens a database (upgrade creates store + index),
    /// writes records, queries by index and cursor; a reload
    /// (fresh realm) reads the persisted data back from the
    /// profile; a unique-index violation errors; a version
    /// bump upgrades; deleteDatabase removes it. Titles carry
    /// the results out, like the record-166 proof.
    #[tokio::test]
    async fn record169_indexeddb_round_trip_over_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_idb(listener));
        let (home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page = format!("http://127.0.0.1:{}/idb-page", addr.port());

        // 1. First load: create + write + query.
        navigate_to(&cmd_tx, page.clone());
        wait_sw_title(&mut event_rx, "idb:written:alpha,beta:2").await;
        // State persisted in the profile, per origin.
        let idb_dir = home.dir.join(".config").join("pluto").join("indexeddb");
        let files: Vec<String> = std::fs::read_dir(&idb_dir)
            .expect("indexeddb profile dir exists")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            files.iter().any(|name| name.ends_with(".json")),
            "origin state file persisted: {files:?}"
        );

        // 2. Reload: fresh realm reads persisted records,
        // unique violation errors, version bump upgrades.
        navigate_to(&cmd_tx, format!("{page}?phase=2"));
        wait_sw_title(
            &mut event_rx,
            "idb:reloaded:alpha:ConstraintError:upgraded:3",
        )
        .await;

        // 3. deleteDatabase removes it.
        navigate_to(&cmd_tx, format!("{page}?phase=3"));
        wait_sw_title(&mut event_rx, "idb:deleted:0").await;

        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    async fn serve_idb(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let phase = if path.contains("phase=3") {
                    3
                } else if path.contains("phase=2") {
                    2
                } else {
                    1
                };
                let script = match phase {
                    1 => {
                        "(async () => { \
                           const reqP = (r) => new Promise((res, rej) => { \
                             r.onsuccess = () => res(r.result); \
                             r.onerror = () => rej(r.error); }); \
                           const txP = (tx) => new Promise((res, rej) => { \
                             tx.oncomplete = res; \
                             tx.onabort = () => rej(tx.error); }); \
                           const req = indexedDB.open('proof', 1); \
                           req.onupgradeneeded = () => { \
                             const store = req.result.createObjectStore('items', \
                               { keyPath: 'id', autoIncrement: true }); \
                             store.createIndex('byName', 'name', { unique: true }); \
                           }; \
                           const db = await reqP(req); \
                           const tx = db.transaction('items', 'readwrite'); \
                           await reqP(tx.objectStore('items').add({ name: 'alpha' })); \
                           await reqP(tx.objectStore('items').add({ name: 'beta' })); \
                           await txP(tx); \
                           const ro = db.transaction('items', 'readonly'); \
                           const names = (await reqP(ro.objectStore('items') \
                             .index('byName').getAll())).map((r) => r.name); \
                           const count = await reqP(ro.objectStore('items').count()); \
                           await txP(ro); \
                           db.close(); \
                           document.title = 'idb:written:' + names.join(',') + ':' + count; \
                         })().catch((e) => { \
                           document.title = 'idb:error:' + e.name + ':' + e.message; \
                         });"
                    }
                    2 => {
                        "(async () => { \
                           const reqP = (r) => new Promise((res, rej) => { \
                             r.onsuccess = () => res(r.result); \
                             r.onerror = () => rej(r.error); }); \
                           const txP = (tx) => new Promise((res, rej) => { \
                             tx.oncomplete = res; \
                             tx.onabort = () => rej(tx.error); }); \
                           let db = await reqP(indexedDB.open('proof', 1)); \
                           let tx = db.transaction('items', 'readonly'); \
                           const first = await reqP(tx.objectStore('items') \
                             .index('byName').get('alpha')); \
                           await txP(tx); \
                           tx = db.transaction('items', 'readwrite'); \
                           const bad = tx.objectStore('items').add({ name: 'alpha' }); \
                           const badName = await new Promise((res) => { \
                             bad.onerror = (e) => { e.preventDefault(); res(bad.error.name); }; \
                           }); \
                           await txP(tx); \
                           db.close(); \
                           const req = indexedDB.open('proof', 2); \
                           req.onupgradeneeded = () => \
                             req.result.createObjectStore('extra', { keyPath: 'id' }); \
                           db = await reqP(req); \
                           tx = db.transaction(['items', 'extra'], 'readwrite'); \
                           await reqP(tx.objectStore('extra').put({ id: 1 })); \
                           const count = await reqP(tx.objectStore('items').count()) + \
                             await reqP(tx.objectStore('extra').count()); \
                           await txP(tx); \
                           db.close(); \
                           document.title = 'idb:reloaded:' + first.name + ':' + \
                             badName + ':upgraded:' + count; \
                         })().catch((e) => { \
                           document.title = 'idb:error:' + e.name + ':' + e.message; \
                         });"
                    }
                    _ => {
                        "(async () => { \
                           const reqP = (r) => new Promise((res, rej) => { \
                             r.onsuccess = () => res(r.result); \
                             r.onerror = () => rej(r.error); }); \
                           await reqP(indexedDB.deleteDatabase('proof')); \
                           const dbs = await indexedDB.databases(); \
                           document.title = 'idb:deleted:' + dbs.length; \
                         })().catch((e) => { \
                           document.title = 'idb:error:' + e.name + ':' + e.message; \
                         });"
                    }
                };
                let body = format!(
                    "<!doctype html><html><head><title>IDB Page</title></head>\
                     <body><p>idb page</p><script>{script}</script></body></html>"
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Two-page server for the click test: `/` is a page with one
    /// big block link to `/page2`; `/page2` is a different page.
    async fn serve_two_pages(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let body = if path == "/page2" {
                    "<!doctype html><html><head><style>body{margin:0}</style></head>\
                     <body><p>page two here</p></body></html>"
                } else {
                    "<!doctype html><html><head><style>body{margin:0}\
                     a{display:block;width:500px;height:100px}</style></head>\
                     <body><a href=\"/page2\">go to page two</a></body></html>"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Clicking a link (R15): the worker hit-tests the retained tree,
    /// resolves the `<a href>` against the base URL, and navigates
    /// through the normal CommitNavigation path (new epoch, old page
    /// stays visible until the new list lands).
    #[tokio::test]
    async fn worker_click_on_a_link_navigates() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_two_pages(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page1 = format!("http://127.0.0.1:{}/", addr.port());
        let page2 = format!("http://127.0.0.1:{}/page2", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: page1,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
        // The link is a 500x100 block at (0,0); (100,50) is inside it.
        // The press/release restyle the link (:hover/:active) and
        // resubmit first; the navigation's commit follows.
        send_click(&cmd_tx, 100.0, 50.0);
        let committed = loop {
            match next_event(&mut event_rx).await {
                RendererToBrowser::DidCommit { url, .. } => break url,
                RendererToBrowser::SubmitDisplayList { .. } => continue,
                other => panic!("expected DidCommit for page2, got {other:?}"),
            }
        };
        assert_eq!(committed, page2);
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
        // A click on empty page area (below the 100px link, e.g.
        // y=500 — the page is otherwise blank) navigates nowhere:
        // no event arrives within 200 ms.
        send_click(&cmd_tx, 100.0, 500.0);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), next_event(&mut event_rx))
                .await
                .is_err(),
            "click on blank area must not navigate"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Send one pointer move with the left button held (a drag),
    /// at page coordinates — `send_move` sends buttons 0, which
    /// is a hover move, not a drag.
    fn send_drag_move(cmd_tx: &pluto_ipc::CommandSender, x: f32, y: f32) {
        cmd_tx
            .send(BrowserToRenderer::InputEvent(InputEvent::Pointer {
                kind: PointerKind::Move,
                x,
                y,
                button: None,
                buttons: 1,
                modifiers: pluto_ipc::Modifiers::default(),
                timestamp_ms: 0,
                pointer_id: 0,
            }))
            .expect("worker takes the drag move");
    }

    /// Send a left press at page coordinates (down only — the
    /// caller sends the moves and the release).
    fn send_press(cmd_tx: &pluto_ipc::CommandSender, x: f32, y: f32) {
        cmd_tx
            .send(BrowserToRenderer::InputEvent(InputEvent::Pointer {
                kind: PointerKind::Down,
                x,
                y,
                button: Some(0),
                buttons: 1,
                modifiers: pluto_ipc::Modifiers::default(),
                timestamp_ms: 0,
                pointer_id: 0,
            }))
            .expect("worker takes the press");
    }

    /// Send a left release at page coordinates.
    fn send_release(cmd_tx: &pluto_ipc::CommandSender, x: f32, y: f32) {
        cmd_tx
            .send(BrowserToRenderer::InputEvent(InputEvent::Pointer {
                kind: PointerKind::Up,
                x,
                y,
                button: Some(0),
                buttons: 0,
                modifiers: pluto_ipc::Modifiers::default(),
                timestamp_ms: 0,
                pointer_id: 0,
            }))
            .expect("worker takes the release");
    }

    /// Load the selection test page and return its first display
    /// list: one paragraph of plain text, no links, so a drag
    /// over it selects text and nothing navigates.
    async fn load_selection_page(
        cmd_tx: &pluto_ipc::CommandSender,
        event_rx: &mut mpsc::Receiver<crate::EngineMessage>,
        addr: std::net::SocketAddr,
    ) -> DisplayList {
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        match next_event(event_rx).await {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                DisplayList::from_bytes(&bytes).expect("list bytes decode")
            }
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        }
    }

    /// The first glyphs item's glyph positions, in page
    /// coordinates (the wire glyphs carry their origin, so the
    /// baseline y is read straight off the list).
    fn first_glyphs(list: &DisplayList) -> Vec<(f32, f32)> {
        list.0
            .iter()
            .find_map(|i| match i {
                DisplayItem::Glyphs { glyphs, .. } => Some(
                    glyphs
                        .iter()
                        .map(|g| (g.x, g.y))
                        .collect::<Vec<(f32, f32)>>(),
                ),
                _ => None,
            })
            .expect("the page paints glyphs")
    }

    /// Text selection (highlight round): dragging across plain
    /// text paints ext_purple #CF7DFF `SelectionRect`s under the
    /// glyphs, the glyphs keep their colour, and the drag does
    /// not navigate anywhere.
    #[tokio::test]
    async fn worker_drag_selects_text_and_highlights_purple() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_fixed_page(
            listener,
            "<!doctype html><html><head><title>sel</title></head><body><p>Hello world, this is a test.</p></body></html>",
        ));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let first = load_selection_page(&cmd_tx, &mut event_rx, addr).await;
        let glyphs = first_glyphs(&first);
        assert!(glyphs.len() >= 5, "enough glyphs to drag across");
        let plain_color = first
            .0
            .iter()
            .find_map(|i| match i {
                DisplayItem::Glyphs { color, .. } => Some(*color),
                _ => None,
            })
            .expect("glyph colour to compare against");
        // The glyph y is its baseline; a few px above it is
        // inside the line box for the default 16px text.
        let y = glyphs[0].1 - 4.0;
        send_press(&cmd_tx, glyphs[0].0, y);
        send_drag_move(&cmd_tx, glyphs[4].0 + 6.0, y);
        send_release(&cmd_tx, glyphs[4].0 + 6.0, y);
        // The press, the drag and the release each re-collect;
        // take submits until one carries the highlight (a drag
        // that navigated would surface as DidCommit instead).
        let highlighted = loop {
            match next_event(&mut event_rx).await {
                RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                    let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                    if list
                        .0
                        .iter()
                        .any(|i| matches!(i, DisplayItem::SelectionRect { .. }))
                    {
                        break list;
                    }
                }
                RendererToBrowser::DidCommit { .. } => {
                    panic!("a text drag must not navigate")
                }
                _ => continue,
            }
        };
        let sels: Vec<&DisplayItem> = highlighted
            .0
            .iter()
            .filter(|i| matches!(i, DisplayItem::SelectionRect { .. }))
            .collect();
        assert!(!sels.is_empty(), "the drag paints a highlight");
        for item in &sels {
            match item {
                DisplayItem::SelectionRect {
                    x, width, color, ..
                } => {
                    assert_eq!(*color, pluto_paint::TEXT_SELECTION_COLOR);
                    assert!(
                        *x <= glyphs[0].0 + 0.5 && x + width >= glyphs[4].0,
                        "highlight spans the dragged glyphs, got x {x} w {width}"
                    );
                }
                other => panic!("expected SelectionRect, got {other:?}"),
            }
        }
        let glyph_color = highlighted
            .0
            .iter()
            .find_map(|i| match i {
                DisplayItem::Glyphs { color, .. } => Some(*color),
                _ => None,
            })
            .expect("glyphs still paint");
        assert_eq!(
            glyph_color, plain_color,
            "the highlight never recolours the text"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Text selection (highlight round): a plain click on text —
    /// press and release with no drag — leaves no highlight
    /// behind. The release clears the collapsed selection and
    /// re-collects, so the next submit is the one to check.
    #[tokio::test]
    async fn worker_plain_click_on_text_leaves_no_selection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_fixed_page(
            listener,
            "<!doctype html><html><head><title>sel</title></head><body><p>Hello world, this is a test.</p></body></html>",
        ));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let first = load_selection_page(&cmd_tx, &mut event_rx, addr).await;
        let glyphs = first_glyphs(&first);
        let y = glyphs[0].1 - 4.0;
        send_click(&cmd_tx, glyphs[0].0, y);
        let list = loop {
            match next_event(&mut event_rx).await {
                RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                    break DisplayList::from_bytes(&bytes).expect("list bytes decode");
                }
                RendererToBrowser::DidCommit { .. } => {
                    panic!("a plain click must not navigate")
                }
                _ => continue,
            }
        };
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::SelectionRect { .. })),
            "a click with no drag paints no highlight"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Listing server for the inline-link click diagnostic: `/`
    /// serves the exact HTML Python's `http.server` generates for
    /// a directory with one file; `/box-shadow-probe.html` is the
    /// target page.
    async fn serve_listing(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/");
                let body = if path == "/box-shadow-probe.html" {
                    "<!doctype html><html><head><title>probe</title></head>\
                     <body><p>probe page</p></body></html>"
                } else {
                    "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01//EN\" \
                     \"http://www.w3.org/TR/html4/strict.dtd\">\n\
                     <html>\n<head>\n\
                     <meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\n\
                     <title>Directory listing for /</title>\n</head>\n<body>\n\
                     <h1>Directory listing for /</h1>\n<hr>\n<ul>\n\
                     <li><a href=\"box-shadow-probe.html\">box-shadow-probe.html</a></li>\n\
                     </ul>\n<hr>\n</body>\n</html>\n"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Click at (x, y) and report whether a `DidCommit` arrives
    /// within `timeout` (other events are skipped). A navigating
    /// click needs the generous timeout: the press restyles
    /// (:hover/:active) and resubmits first, and the navigation's
    /// commit follows — in a debug build that is well over
    /// 500 ms. A non-navigating click just burns the timeout.
    async fn click_navigates(
        cmd_tx: &pluto_ipc::CommandSender,
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        x: f32,
        y: f32,
        timeout: Duration,
    ) -> bool {
        send_click(cmd_tx, x, y);
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return false,
                ev = next_event(rx) => {
                    if matches!(ev, RendererToBrowser::DidCommit { .. }) {
                        return true;
                    }
                }
            }
        }
    }

    /// Commit `url` and wait for its `DidCommit` + display list.
    async fn commit_and_wait(
        cmd_tx: &pluto_ipc::CommandSender,
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        url: &str,
    ) {
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: url.to_string(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        assert!(matches!(
            next_event(rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
    }

    /// Stage 25 input-fix round: click the INLINE link in a
    /// Python `http.server` directory listing. On Joel's box the
    /// click did nothing at all — the inline `<a>` has no layout
    /// box, so hit-testing returned the `<li>` and the anchor was
    /// never found. A click on the link text must now navigate
    /// like the address bar does, while a click on plain text or
    /// empty page area must not navigate.
    #[tokio::test]
    async fn worker_click_on_inline_link_in_listing_navigates() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_listing(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let listing = format!("http://127.0.0.1:{}/", addr.port());
        commit_and_wait(&cmd_tx, &mut event_rx, &listing).await;
        // On the link text (record 179: h1 line-height factor
        // inheritance moved the link row to ~y=99..118, the text
        // starts at x=48): navigates to the probe page.
        assert!(
            click_navigates(
                &cmd_tx,
                &mut event_rx,
                130.0,
                108.0,
                Duration::from_secs(10)
            )
            .await,
            "click on the inline link text must navigate"
        );
        // The click's commit is followed by the probe page's
        // display list (same pattern as
        // worker_click_on_a_link_navigates) — consume it before
        // navigating back, or `commit_and_wait` would read it as
        // the listing's commit.
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
        // Back to the listing for the no-navigation probes.
        commit_and_wait(&cmd_tx, &mut event_rx, &listing).await;
        // On the heading text (plain text, y=21..41): no navigation.
        assert!(
            !click_navigates(
                &cmd_tx,
                &mut event_rx,
                100.0,
                30.0,
                Duration::from_millis(500)
            )
            .await,
            "click on plain text must not navigate"
        );
        // On empty body area (below the listing, y=128): no navigation.
        assert!(
            !click_navigates(
                &cmd_tx,
                &mut event_rx,
                500.0,
                128.0,
                Duration::from_millis(500)
            )
            .await,
            "click on empty page area must not navigate"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Wait for a `CursorChanged` carrying `want` (Stage 25):
    /// other events (display lists from hover restyles, late
    /// titles) are skipped; `false` on timeout.
    async fn wait_for_cursor_kind(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        want: pluto_ipc::CursorKind,
        timeout: Duration,
    ) -> bool {
        tokio::time::timeout(timeout, async {
            loop {
                match next_renderer_event(rx).await {
                    Some(RendererToBrowser::CursorChanged { kind }) if kind == want => {
                        return true;
                    }
                    Some(_) => continue,
                    None => return false,
                }
            }
        })
        .await
        .unwrap_or(false)
    }

    /// Stage 25 input-fix round: a pointer move reports the
    /// cursor shape for what's under the pointer — a hand over a
    /// link, an I-beam over text, the default arrow over empty
    /// page area — and reports nothing when the shape does not
    /// change (the worker dedups on its last-sent kind).
    #[tokio::test]
    async fn worker_pointer_move_reports_cursor_kind() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_listing(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let listing = format!("http://127.0.0.1:{}/", addr.port());
        commit_and_wait(&cmd_tx, &mut event_rx, &listing).await;
        // Over the link text: the pointing hand.
        send_move(&cmd_tx, 130.0, 108.0);
        assert!(
            wait_for_cursor_kind(
                &mut event_rx,
                pluto_ipc::CursorKind::Pointer,
                Duration::from_secs(10)
            )
            .await,
            "move over the link must report Pointer"
        );
        // Over the heading text: the I-beam.
        send_move(&cmd_tx, 100.0, 30.0);
        assert!(
            wait_for_cursor_kind(
                &mut event_rx,
                pluto_ipc::CursorKind::Text,
                Duration::from_secs(10)
            )
            .await,
            "move over plain text must report Text"
        );
        // Over empty body area: the default arrow.
        send_move(&cmd_tx, 500.0, 128.0);
        assert!(
            wait_for_cursor_kind(
                &mut event_rx,
                pluto_ipc::CursorKind::Default,
                Duration::from_secs(10)
            )
            .await,
            "move over empty page area must report Default"
        );
        // A second move over the same empty area: no shape
        // change, so no `CursorChanged` at all.
        send_move(&cmd_tx, 510.0, 110.0);
        assert!(
            !wait_for_cursor_kind(
                &mut event_rx,
                pluto_ipc::CursorKind::Default,
                Duration::from_secs(3)
            )
            .await,
            "unchanged cursor shape must not re-report"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Wait for a `TitleChanged` carrying `want` (Stage 16 Phase
    /// 3): pages under test report JS-observed state by setting
    /// `document.title`, since the worker tests have no JS-eval
    /// channel. Other events are skipped; a timeout fails the test.
    async fn wait_for_title(rx: &mut mpsc::Receiver<crate::EngineMessage>, want: &str) {
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::TitleChanged { title, .. },
                    ) if title == want => return,
                    crate::EngineMessage::RendererEvent(_, _) => continue,
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await;
        assert!(found.is_ok(), "timed out waiting for title {want:?}");
    }

    /// Serve one fixed page body for the history tests below.
    async fn serve_fixed_page(listener: TcpListener, body: &'static str) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(_) = stream.read(&mut buf).await else {
                    return;
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Stage 16 Phase 3, Rec 8 (finisher): a page's `pushState`
    /// reaches the shell as a `HistoryPush` — the drain forwards
    /// the staged request instead of dropping it.
    #[tokio::test]
    async fn worker_history_push_state_reaches_shell() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_fixed_page(
            listener,
            "<!doctype html><html><head><style>body{margin:0}</style></head>\
             <body><script>history.pushState({view:\"home\"}, \"\", \"app#view\");</script>\
             <p>push page</p></body></html>",
        ));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: page.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // The push runs during the parse, so its `HistoryPush`
        // may arrive before or after the commit — collect both,
        // in either order.
        let mut committed = false;
        let mut pushed: Option<(String, Option<String>)> = None;
        while !committed || pushed.is_none() {
            match next_event(&mut event_rx).await {
                RendererToBrowser::DidCommit { .. } => committed = true,
                RendererToBrowser::HistoryPush { url, state_json } => {
                    pushed = Some((url, state_json));
                }
                RendererToBrowser::SubmitDisplayList { .. } => continue,
                other => panic!("expected DidCommit/HistoryPush, got {other:?}"),
            }
        }
        let (url, state_json) = pushed.expect("HistoryPush arrived");
        assert_eq!(url, format!("{page}app#view"));
        assert_eq!(state_json.as_deref(), Some(r#"{"view":"home"}"#));
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 16 Phase 3, Rec 8 (finisher): a traversal commit
    /// restores the entry's state into the fresh realm and fires
    /// `popstate` after the commit — the page's listener reads
    /// the restored `history.state`.
    #[tokio::test]
    async fn worker_traversal_restores_state_and_fires_popstate() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_fixed_page(
            listener,
            "<!doctype html><html><head><style>body{margin:0}</style></head>\
             <body><script>window.addEventListener('popstate', (e) => { \
             document.title = 'popped:' + JSON.stringify(e.state); });</script>\
             <p>popstate page</p></body></html>",
        ));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: page.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        // Drain the first page's submit before the traversal:
        // it is already queued ahead of the traversal's commit.
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
        // A Back/Forward commit to the same page, carrying the
        // entry's state: the worker restores it and fires
        // `popstate` after the commit.
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: page.clone(),
                state_json: Some(r#"{"view":"home"}"#.to_string()),
                traversal: true,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        wait_for_title(&mut event_rx, r#"popped:{"view":"home"}"#).await;
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 16 Phase 3, Rec 9 (finisher): setting
    /// `location.hash` is a same-document navigation — no fetch,
    /// no new entry: `hashchange` fires and no second `DidCommit`
    /// arrives.
    #[tokio::test]
    async fn worker_hash_change_is_same_document() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_fixed_page(
            listener,
            "<!doctype html><html><head><style>body{margin:0}</style></head>\
             <body><div id=\"sec2\" style=\"height:2000px\">section two</div>\
             <script>window.addEventListener('hashchange', () => { \
             document.title = 'hashed:' + location.hash; }); \
             location.hash = 'sec2';</script></body></html>",
        ));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: page.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // The `hashchange` (and its title) may arrive before or
        // after the commit — collect both, in either order.
        let mut committed = false;
        let mut titled = false;
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match event_rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(_, RendererToBrowser::DidCommit { .. }) => {
                        committed = true;
                    }
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::TitleChanged { title, .. },
                    ) if title == "hashed:#sec2" => titled = true,
                    crate::EngineMessage::RendererEvent(_, _) => continue,
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
                if committed && titled {
                    return;
                }
            }
        })
        .await;
        assert!(
            found.is_ok(),
            "timed out waiting for DidCommit + hashed title"
        );
        // A full reload would commit again — no commit (or
        // other navigation event) arrives within the quiet
        // window. Frame submits are allowed through: record
        // 166's tick title emit can surface the hashed title
        // before the hash-scroll frame lands, so a
        // `SubmitDisplayList` may legitimately follow it.
        loop {
            match tokio::time::timeout(Duration::from_millis(200), next_event(&mut event_rx)).await
            {
                Err(_) => break,
                Ok(
                    RendererToBrowser::SubmitDisplayList { .. }
                    | RendererToBrowser::CompositingUpdate { .. },
                ) => continue,
                Ok(other) => panic!(
                    "a hash change must not commit a second load; \
                     extra event discriminant: {:?}",
                    std::mem::discriminant(&other)
                ),
            }
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 16 Phase 3, Rec 8 (finisher): the shell's
    /// `HistorySync` mirrors the session-history length / index
    /// into the realm — `history.length` reads the shell's value,
    /// not the realm's optimistic bookkeeping.
    #[tokio::test]
    async fn worker_history_sync_mirrors_shell_length() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_fixed_page(
            listener,
            "<!doctype html><html><head><style>body{margin:0}</style></head>\
             <body><script>setInterval(() => { \
             if (history.length !== 1) document.title = 'len:' + history.length; }, 100);</script>\
             <p>sync page</p></body></html>",
        ));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: page.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        cmd_tx
            .send(BrowserToRenderer::HistorySync {
                length: 7,
                index: 3,
            })
            .expect("worker takes HistorySync");
        wait_for_title(&mut event_rx, "len:7").await;
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 16 Phase 3, Rec 11 (finisher): `new WebSocket`
    /// asks the shell to open the socket (a `WebSocketOpen`
    /// leaves the worker), and a `WebSocketEvent` from the shell
    /// reaches the socket's `onopen` handler.
    #[tokio::test]
    async fn worker_websocket_open_round_trips() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://127.0.0.1:{}/chat", addr.port());
        let body = format!(
            "<!doctype html><html><head><style>body{{margin:0}}</style></head>\
             <body><script>const ws = new WebSocket('{ws_url}'); \
             ws.onopen = () => {{ document.title = 'ws-open'; }};</script>\
             <p>socket page</p></body></html>"
        );
        let body: &'static str = Box::leak(body.into_boxed_str());
        tokio::spawn(serve_fixed_page(listener, body));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: page.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // `new WebSocket` runs during the parse, so its
        // `WebSocketOpen` may arrive before or after the commit —
        // collect both, in either order.
        let mut socket_id = None;
        let mut committed = false;
        while socket_id.is_none() || !committed {
            match next_event(&mut event_rx).await {
                RendererToBrowser::WebSocketOpen {
                    socket_id: id, url, ..
                } => {
                    assert_eq!(url, ws_url);
                    socket_id = Some(id);
                }
                RendererToBrowser::DidCommit { .. } => committed = true,
                RendererToBrowser::SubmitDisplayList { .. } => continue,
                other => panic!("expected WebSocketOpen/DidCommit, got {other:?}"),
            }
        }
        let socket_id = socket_id.expect("WebSocketOpen arrived");
        // The shell's answer (the broker's handshake, simulated
        // here): the socket opens, and the page's handler runs.
        cmd_tx
            .send(BrowserToRenderer::WebSocketEvent {
                socket_id,
                event: pluto_ipc::WebSocketEvent::Opened {
                    socket_id,
                    protocol: String::new(),
                },
            })
            .expect("worker takes WebSocketEvent");
        wait_for_title(&mut event_rx, "ws-open").await;
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// One-page server with a single nested scroll container, for the
    /// wheel-scroll test: a 100px-tall `overflow:auto` div with ten
    /// lines inside it.
    async fn serve_scroll_page(listener: TcpListener) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let _ = n;
                let mut body = String::from(
                    "<!doctype html><html><head><style>body{margin:0}\
                     div{height:100px;overflow:auto}</style></head><body><div>",
                );
                for i in 0..10 {
                    body.push_str(&format!("<p>line {i}</p>"));
                }
                body.push_str("</div></body></html>");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Wheel over a page with exactly one scroll container (R14/R15):
    /// the worker scrolls that container and resubmits (new epoch,
    /// no re-layout, no refetch) instead of scrolling the viewport.
    #[tokio::test]
    async fn worker_wheel_scrolls_the_single_scroll_container() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_scroll_page(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        let first_epoch = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, .. } => epoch,
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        // The container is a 100px-tall div at (0,0); (50,50) is
        // inside it. The wheel scrolls the container (new epoch)
        // instead of the viewport.
        send_wheel(&cmd_tx, 50.0, 50.0, 0.0, 48.0);
        let (epoch, bytes) = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, bytes, .. } => (epoch, bytes),
            other => panic!("expected SubmitDisplayList after wheel, got {other:?}"),
        };
        assert!(epoch > first_epoch, "wheel scroll resubmits");
        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
        assert!(!list.is_empty());
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// One-page server with a single nested scroll container whose
    /// `overscroll-behavior` is `behavior` (Stage 8 Rec 9): a
    /// 100px-tall `overflow:auto` div with ten lines inside it,
    /// over a 1000px spacer — the page is 1100px tall in a 768px
    /// viewport, so the viewport itself can scroll 332px.
    async fn serve_overscroll_page(listener: TcpListener, behavior: &'static str) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let _ = n;
                let mut body = String::from(
                    "<!doctype html><html><head><style>body{margin:0}\n                     div.c{height:100px;overflow:auto;overscroll-behavior:",
                );
                body.push_str(behavior);
                body.push_str("}</style></head><body><div class=\"c\">");
                for i in 0..10 {
                    body.push_str(&format!("<p>line {i}</p>"));
                }
                body.push_str("</div><div style=\"height:1000px\"></div></body></html>");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Stage 8 Rec 9: hovering a link restyles it (`:hover`), the
    /// restyle resubmits with the new colour; moving within the
    /// same link resubmits nothing; moving off restores the colour.
    #[tokio::test]
    async fn worker_hover_restyle_recolors_the_link() {
        let page = "<!doctype html><html><head><style>body{margin:0}            a{display:block;width:200px;height:40px} a:hover{color:red}</style></head><body>            <a href=\"/page2\">Link</a></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 4);
        // Hover the link: the glyphs turn red.
        send_move(&cmd_tx, 100.0, 20.0);
        assert!(
            wait_for_glyph_color(&mut event_rx, [1.0, 0.0, 0.0, 1.0], Duration::from_secs(5))
                .await
                .is_some(),
            "hover did not recolor the link"
        );
        // Moving within the same link: the chain is unchanged, so
        // no resubmit arrives within 200 ms.
        send_move(&cmd_tx, 100.0, 25.0);
        assert!(
            no_event_within(&mut event_rx, Duration::from_millis(200)).await,
            "move within the hovered link must not resubmit"
        );
        // Moving off the link: the colour leaves red again.
        send_move(&cmd_tx, 400.0, 400.0);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut restored = false;
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(
                deadline.saturating_duration_since(tokio::time::Instant::now()),
                next_event(&mut event_rx),
            )
            .await
            {
                Ok(RendererToBrowser::SubmitDisplayList { bytes, .. }) => {
                    let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                    if !glyph_colors(&list)
                        .iter()
                        .any(|(c, _, _)| *c == [1.0, 0.0, 0.0, 1.0])
                    {
                        restored = true;
                        break;
                    }
                }
                Ok(other) => panic!("expected SubmitDisplayList, got {other:?}"),
                Err(_) => break,
            }
        }
        assert!(restored, "moving off the link did not restore its colour");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Site-compat round: a stylesheet that arrives after the 5 s
    /// render-blocking deadline still restyles the page — the tab
    /// fetches it after commit and applies it late, instead of the
    /// page painting unstyled forever (Facebook's 2.87 MB sheet
    /// on Joel's box). End to end through the real worker.
    #[tokio::test]
    async fn worker_late_stylesheet_applies_after_commit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/late", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        // The first submit is unstyled: the sheet was still in
        // flight when the 5 s deadline fired.
        let first = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                DisplayList::from_bytes(&bytes).expect("list bytes decode")
            }
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        assert!(
            !glyph_colors(&first)
                .iter()
                .any(|(c, _, _)| *c == [0.0, 1.0, 0.0, 1.0]),
            "first submit is unstyled (no green glyphs)"
        );
        // The late fetch lands ~1 s later and restyles the page.
        assert!(
            wait_for_glyph_color(&mut event_rx, [0.0, 1.0, 0.0, 1.0], Duration::from_secs(20))
                .await
                .is_some(),
            "late stylesheet did not restyle the page"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 154: a stylesheet that FAILS during the load (here
    /// a 503 for the first half-second — the preload and parser
    /// attempts both meet it) is not dropped for the session:
    /// the page commits unstyled, the late retry (after its
    /// backoff, by which time the server has recovered) lands,
    /// and the page restyles. Before this record only a timed-out
    /// sheet got the late path; a failed one left the page a
    /// plain unstyled list (github.com on Joel's box). End to
    /// end through the real worker.
    #[tokio::test]
    async fn record154_failed_stylesheet_retries_after_commit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // First stylesheet hit starts the outage clock; the sheet
        // 503s for 500 ms, then serves. The load's attempts land
        // inside the outage; the retry's 1 s backoff lands after
        // it, so the outcome does not depend on how many attempts
        // the preload scanner and parser split between them.
        let outage_start = std::sync::Arc::new(std::sync::Mutex::new(None::<std::time::Instant>));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let outage_start = std::sync::Arc::clone(&outage_start);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let path = request
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let (status, content_type, body) = match path.as_str() {
                        "/flaky" => (
                            "HTTP/1.1 200 OK",
                            "text/html",
                            "<!doctype html><html><head><title>Flaky</title><link rel=\"stylesheet\" href=\"/flaky.css\"></head><body><p>Flaky sheet</p></body></html>".to_string(),
                        ),
                        "/flaky.css" => {
                            let mut start = outage_start.lock().unwrap();
                            let start = *start.get_or_insert_with(std::time::Instant::now);
                            if start.elapsed() < Duration::from_millis(500) {
                                ("HTTP/1.1 503 Service Unavailable", "text/plain", "down".to_string())
                            } else {
                                ("HTTP/1.1 200 OK", "text/css", "p { color: #00ff00; }".to_string())
                            }
                        }
                        _ => ("HTTP/1.1 404 Not Found", "text/plain", "not found".to_string()),
                    };
                    let response = format!(
                        "{status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/flaky", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        // The first submit is unstyled: the sheet failed during
        // the load.
        let first = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                DisplayList::from_bytes(&bytes).expect("list bytes decode")
            }
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        assert!(
            !glyph_colors(&first)
                .iter()
                .any(|(c, _, _)| *c == [0.0, 1.0, 0.0, 1.0]),
            "first submit is unstyled (no green glyphs)"
        );
        // The late retry lands after its backoff and restyles.
        assert!(
            wait_for_glyph_color(&mut event_rx, [0.0, 1.0, 0.0, 1.0], Duration::from_secs(20))
                .await
                .is_some(),
            "failed stylesheet did not retry and restyle the page"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 159: a favicon whose pre-commit scanner fetch
    /// fails (and whose commit-time retry fails too) is not
    /// blacklisted: the next navigation/reload retries and the
    /// tab gets the icon; a further reload re-reports the
    /// already-decoded icon (adopted at commit). Before this
    /// record the scanner fetch landing Ready/Broken made the
    /// commit-time request a no-op and the per-origin
    /// attempted/missing sets made every later visit a no-op —
    /// no `FaviconChanged` ever fired for a site with a
    /// `<link rel=icon>`, so every tab showed Pluto's icon.
    /// End to end through the real worker.
    #[tokio::test]
    async fn record159_favicon_failure_retries_and_ready_icon_is_adopted() {
        // 2x2 red PNG.
        const PNG: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2,
            8, 6, 0, 0, 0, 114, 182, 13, 36, 0, 0, 0, 20, 73, 68, 65, 84, 120, 156, 99, 252, 207,
            192, 240, 159, 129, 129, 129, 129, 137, 1, 10, 0, 31, 23, 2, 2, 79, 148, 206, 190, 0,
            0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let icon_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        tokio::spawn({
            let icon_hits = std::sync::Arc::clone(&icon_hits);
            async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        return;
                    };
                    let icon_hits = std::sync::Arc::clone(&icon_hits);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        let request = String::from_utf8_lossy(&buf[..n]);
                        let path = request
                            .lines()
                            .next()
                            .unwrap_or("")
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .to_string();
                        let (status, content_type, body): (&str, &str, Vec<u8>) =
                            match path.as_str() {
                                "/icon.png" => {
                                    let hit = icon_hits
                                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                    if hit < 2 {
                                        (
                                            "HTTP/1.1 503 Service Unavailable",
                                            "text/plain",
                                            b"down".to_vec(),
                                        )
                                    } else {
                                        ("HTTP/1.1 200 OK", "image/png", PNG.to_vec())
                                    }
                                }
                                _ => (
                                    "HTTP/1.1 200 OK",
                                    "text/html",
                                    "<!doctype html><html><head><title>Icon</title><link rel=\"icon\" href=\"/icon.png\"></head><body><p>icon page</p></body></html>"
                                        .as_bytes()
                                        .to_vec(),
                                ),
                            };
                        let head = format!(
                            "{status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                    });
                }
            }
        });
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let navigate = |cmd_tx: &pluto_ipc::CommandSender| {
            cmd_tx
                .send(BrowserToRenderer::CommitNavigation {
                    url: url.clone(),
                    state_json: None,
                    traversal: false,
                    scroll: (0.0, 0.0),
                    no_referrer: false,
                })
                .expect("worker takes the command");
        };
        // Wait for a `FaviconChanged` carrying `want_some`,
        // draining everything else; false on timeout.
        async fn wait_favicon(
            event_rx: &mut mpsc::Receiver<crate::EngineMessage>,
            want_some: bool,
            secs: u64,
        ) -> bool {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                match tokio::time::timeout(remaining, event_rx.next()).await {
                    Ok(Some(crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::FaviconChanged { resource_id },
                    ))) if resource_id.is_some() == want_some => return true,
                    Ok(Some(_)) => continue,
                    _ => return false,
                }
            }
        }
        navigate(&cmd_tx);
        // The first two icon hits 503: scanner fetch + commit
        // retry (or the adopted in-flight fetch) fail, so the
        // tab is told "no favicon" — but not blacklisted.
        assert!(
            wait_favicon(&mut event_rx, false, 15).await,
            "failed favicon reported as None"
        );
        // Reload until the retry succeeds and the tab gets it.
        // Each navigation consumes one icon hit while the
        // scanner fetch is in flight at commit (adopted, then
        // fails) or two when it lands Broken before commit
        // (commit retries at once) — either way a failure never
        // blacklists the origin, so a bounded number of reloads
        // delivers the icon.
        let mut delivered = false;
        for _ in 0..3 {
            navigate(&cmd_tx);
            if wait_favicon(&mut event_rx, true, 15).await {
                delivered = true;
                break;
            }
        }
        assert!(
            delivered,
            "favicon retry on reload did not deliver the icon"
        );
        assert!(
            icon_hits.load(std::sync::atomic::Ordering::SeqCst) >= 3,
            "icon was actually re-fetched"
        );
        // Reload again: the decoded icon is adopted at commit
        // and re-reported (the pre-159 no-op path).
        navigate(&cmd_tx);
        assert!(
            wait_favicon(&mut event_rx, true, 15).await,
            "ready favicon not adopted/reported on reload"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 154: the late-retry cap no longer drops sheets
    /// silently at 16. A heavy page's 200 pending sheets split
    /// into 128 retried and 72 reported past the cap (the caller
    /// logs those by URL); a normal page's sheets all retry.
    #[test]
    fn record154_late_stylesheet_batch_caps_and_reports_rest() {
        let pending: Vec<String> = (0..200)
            .map(|i| format!("http://example.com/sheet{i}.css"))
            .collect();
        let (batch, dropped) = late_stylesheet_batch(pending);
        assert_eq!(batch.len(), MAX_LATE_STYLESHEETS);
        assert_eq!(batch.len(), 128);
        assert_eq!(dropped.len(), 72);
        assert_eq!(dropped[0], "http://example.com/sheet128.css");
        let (batch, dropped) = late_stylesheet_batch(vec!["http://example.com/a.css".to_string()]);
        assert_eq!(batch.len(), 1);
        assert!(dropped.is_empty());
    }

    /// Record 154: a sheet that fails its late retry too is
    /// logged with its URL and the reason (not silent), and it
    /// leaves the pending lists so the state stays truthful.
    #[tokio::test]
    async fn record154_permanent_stylesheet_failure_is_logged_and_cleared() {
        let line = late_stylesheet_failure_log(
            "https://github.githubassets.com/assets/global.css",
            "HTTP 503 Service Unavailable",
        );
        assert!(line.contains("global.css"), "log names the sheet: {line}");
        assert!(line.contains("HTTP 503"), "log names the reason: {line}");
        assert!(
            line.contains("remains unstyled"),
            "log names the consequence: {line}"
        );
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let (events_tx, _events_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
        let mut doc = page::parse_document(
            "<!doctype html><html><head><title>S</title></head><body><p>unstyled</p></body></html>",
        );
        let url = "http://example.com/gone.css".to_string();
        doc.pending_stylesheets = vec![url.clone()];
        doc.failed_stylesheets = vec![url.clone()];
        state.document = Some(doc);
        state.document_epoch = Some(0);
        handle_stylesheet_outcome(
            &mut state,
            &events_tx,
            StylesheetOutcome::Failed {
                url: url.clone(),
                epoch: 0,
                reason: "HTTP 503 Service Unavailable".to_string(),
            },
        )
        .await;
        let doc = state.document.as_ref().expect("document stays installed");
        assert!(
            doc.pending_stylesheets.is_empty(),
            "permanently failed sheet leaves the pending list"
        );
        assert!(doc.failed_stylesheets.is_empty());
    }

    /// Stage 8 Rec 9: a wheel scrolled up past a container's top
    /// limit chains the leftover to the viewport — unless the
    /// container's `overscroll-behavior` stops the chain, in which
    /// case the leftover is dropped and no `ScrollViewport` arrives.
    async fn wheel_overscroll_case(behavior: &'static str, expect_viewport: bool) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_overscroll_page(listener, behavior));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        let first_epoch = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, .. } => epoch,
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        // Wheel down 48px inside the container: the container
        // scrolls (new epoch), nothing chains to the viewport.
        send_wheel(&cmd_tx, 50.0, 50.0, 0.0, 48.0);
        let (epoch, _) = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, bytes, .. } => (epoch, bytes),
            other => panic!("expected SubmitDisplayList after wheel down, got {other:?}"),
        };
        assert!(epoch > first_epoch, "wheel down resubmits");
        // Wheel down 200px below the container (y=500, in the tall
        // spacer): no container under the cursor, so the whole
        // delta scrolls the viewport — the page is 1100px tall in
        // a 768px viewport, so 200px is inside its maximum. The
        // viewport must be scrolled down first: a leftover that
        // chains to a viewport already at its limit (or at zero,
        // for a negative delta) has nowhere to go.
        send_wheel(&cmd_tx, 50.0, 500.0, 0.0, 200.0);
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!((dy - 200.0).abs() < 0.01, "viewport scrolled 200, got {dy}");
            }
            other => panic!("expected ScrollViewport below the container, got {other:?}"),
        }
        // Wheel up 100px: the container consumes 48 (back to 0)
        // and 52px are left over.
        send_wheel(&cmd_tx, 50.0, 50.0, 0.0, -100.0);
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
        if expect_viewport {
            match next_event(&mut event_rx).await {
                RendererToBrowser::ScrollViewport { dx, dy } => {
                    assert_eq!(dx, 0.0);
                    assert!(
                        (dy - (-52.0)).abs() < 0.01,
                        "leftover delta is -52, got {dy}"
                    );
                }
                other => panic!("expected ScrollViewport with the leftover, got {other:?}"),
            }
        } else {
            assert!(
                no_event_within(&mut event_rx, Duration::from_millis(200)).await,
                "overscroll-behavior:{behavior} must drop the leftover, not chain it"
            );
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    #[tokio::test]
    async fn worker_wheel_overscroll_none_drops_the_remainder() {
        wheel_overscroll_case("none", false).await;
    }

    #[tokio::test]
    async fn worker_wheel_overscroll_auto_chains_to_the_viewport() {
        wheel_overscroll_case("auto", true).await;
    }

    /// `consume_axis` (Stage 10 Rec 2): the offset clamps to
    /// `[0, max]` and only the unconsumed part of the delta chains
    /// on — unless `overscroll-behavior` stops the chain.
    #[test]
    fn consume_axis_clamps_to_both_limits() {
        // At the top, a negative delta is unconsumed (chains on).
        assert_eq!(consume_axis(0.0, -50.0, 100.0, false), (0.0, -50.0));
        // A delta inside the range is fully consumed.
        assert_eq!(consume_axis(0.0, 50.0, 100.0, false), (50.0, 0.0));
        // Past the bottom, only the room up to the maximum is
        // consumed; the rest chains on.
        assert_eq!(consume_axis(80.0, 50.0, 100.0, false), (100.0, 30.0));
        // Already at the maximum, nothing is consumed.
        assert_eq!(consume_axis(100.0, 50.0, 100.0, false), (100.0, 50.0));
        // A negative delta from the maximum is fully consumed.
        assert_eq!(consume_axis(100.0, -30.0, 100.0, false), (70.0, 0.0));
        // `overscroll-behavior` drops the remainder either way.
        assert_eq!(consume_axis(100.0, 50.0, 100.0, true), (100.0, 0.0));
        assert_eq!(consume_axis(0.0, -50.0, 100.0, true), (0.0, 0.0));
    }

    /// A 100px-tall `overflow:auto` div with ten lines, over a
    /// 1000px spacer: page content 1100px, viewport maximum 332px.
    fn tall_container_page() -> String {
        let mut page = String::from(
            "<!doctype html><html><head><style>body{margin:0}div.c{height:100px;overflow:auto}</style></head><body><div class=\"c\">",
        );
        for i in 0..10 {
            page.push_str(&format!("<p>line {i}</p>"));
        }
        page.push_str("</div><div style=\"height:1000px\"></div></body></html>");
        page
    }

    /// Stage 10 Rec 2: a wheel past the end of a short page stops
    /// at the page maximum — the viewport never scrolls into blank
    /// space — and a further wheel in the same direction emits
    /// nothing; the zero clamp still holds on the way back up.
    #[tokio::test]
    async fn worker_wheel_stops_at_the_bottom_of_a_short_page() {
        let page = "<!doctype html><html><head><style>body{margin:0}#tall{height:1000px}</style></head><body><div id=\"tall\"></div></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 0);
        // The page is 1000px tall in a 768px viewport: maximum 232.
        send_wheel(&cmd_tx, 50.0, 500.0, 0.0, 100000.0);
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!(
                    (dy - 232.0).abs() < 0.01,
                    "viewport stopped at its 232 maximum, got {dy}"
                );
            }
            other => panic!("expected ScrollViewport after the wheel, got {other:?}"),
        }
        // Already at the maximum: another wheel down consumes
        // nothing and emits nothing.
        send_wheel(&cmd_tx, 50.0, 500.0, 0.0, 100000.0);
        assert!(
            no_event_within(&mut event_rx, Duration::from_millis(200)).await,
            "wheel past the page maximum must emit nothing"
        );
        // Back up: the whole maximum, then nothing past zero.
        send_wheel(&cmd_tx, 50.0, 500.0, 0.0, -100000.0);
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!(
                    (dy - (-232.0)).abs() < 0.01,
                    "viewport returned to zero, got {dy}"
                );
            }
            other => panic!("expected ScrollViewport after the wheel up, got {other:?}"),
        }
        send_wheel(&cmd_tx, 50.0, 500.0, 0.0, -100000.0);
        assert!(
            no_event_within(&mut event_rx, Duration::from_millis(200)).await,
            "wheel past the top must emit nothing"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 10 Rec 2: a wheel past the end of a short nested
    /// container stops at the container's maximum and chains the
    /// leftover to the viewport — which stops at its own maximum;
    /// a further wheel in the same direction emits nothing.
    #[tokio::test]
    async fn worker_wheel_stops_at_the_bottom_of_a_nested_container() {
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            tall_container_page(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        let mut last_epoch = match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, .. } => epoch,
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        // A wheel down of 100000px inside the container: the
        // container consumes up to its own maximum, the leftover
        // chains to the viewport, which stops at its 332 maximum.
        send_wheel(&cmd_tx, 50.0, 50.0, 0.0, 100000.0);
        match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, .. } => {
                assert!(epoch > last_epoch, "wheel down resubmits");
                last_epoch = epoch;
            }
            other => panic!("expected SubmitDisplayList after wheel down, got {other:?}"),
        }
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!(
                    (dy - 332.0).abs() < 0.01,
                    "leftover chained to the viewport maximum, got {dy}"
                );
            }
            other => panic!("expected ScrollViewport with the chained leftover, got {other:?}"),
        }
        // Both scrollers are at their maximum: another wheel down
        // consumes nothing anywhere and emits nothing.
        send_wheel(&cmd_tx, 50.0, 50.0, 0.0, 100000.0);
        assert!(
            no_event_within(&mut event_rx, Duration::from_millis(200)).await,
            "wheel past both maxima must emit nothing"
        );
        // Wheel up: the container gives back its whole maximum
        // (resubmit) and the viewport its 332.
        send_wheel(&cmd_tx, 50.0, 50.0, 0.0, -100000.0);
        match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { epoch, .. } => {
                assert!(epoch > last_epoch, "wheel up resubmits");
            }
            other => panic!("expected SubmitDisplayList after wheel up, got {other:?}"),
        }
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!(
                    (dy - (-332.0)).abs() < 0.01,
                    "viewport returned to zero, got {dy}"
                );
            }
            other => panic!("expected ScrollViewport after the wheel up, got {other:?}"),
        }
        // Back at both minima, another wheel up emits nothing.
        send_wheel(&cmd_tx, 50.0, 50.0, 0.0, -100000.0);
        assert!(
            no_event_within(&mut event_rx, Duration::from_millis(200)).await,
            "wheel past both minima must emit nothing"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 10 Rec 2: `End` jumps to the bottom of the page (the
    /// viewport maximum) and `Home` back to the top; pressing
    /// either again at its end emits nothing.
    #[tokio::test]
    async fn worker_end_and_home_jump_to_the_bottom_and_top() {
        let page = "<!doctype html><html><head><style>body{margin:0}#tall{height:1000px}</style></head><body><div id=\"tall\"></div></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 0);
        let no_modifiers = pluto_ipc::Modifiers::default();
        // The page is 1000px tall in a 768px viewport: maximum 232.
        send_key(&cmd_tx, "End", "End", no_modifiers);
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!(
                    (dy - 232.0).abs() < 0.01,
                    "End jumped to the 232 maximum, got {dy}"
                );
            }
            other => panic!("expected ScrollViewport after End, got {other:?}"),
        }
        // Already at the bottom: End again emits nothing.
        send_key(&cmd_tx, "End", "End", no_modifiers);
        assert!(
            no_event_within(&mut event_rx, Duration::from_millis(200)).await,
            "End at the bottom must emit nothing"
        );
        send_key(&cmd_tx, "Home", "Home", no_modifiers);
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!(
                    (dy - (-232.0)).abs() < 0.01,
                    "Home returned to zero, got {dy}"
                );
            }
            other => panic!("expected ScrollViewport after Home, got {other:?}"),
        }
        // Already at the top: Home again emits nothing.
        send_key(&cmd_tx, "Home", "Home", no_modifiers);
        assert!(
            no_event_within(&mut event_rx, Duration::from_millis(200)).await,
            "Home at the top must emit nothing"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Click-through for a `pointer-events: none` overlay
    /// (google.com 2026-11-28): a textarea covered by an
    /// absolutely-positioned `pointer-events: none` div — the
    /// click must focus the textarea (a caret item appears) and
    /// the typed text must paint. Before the fix the overlay
    /// swallowed the click and typing did nothing.
    #[tokio::test]
    async fn worker_click_through_pointer_events_none_overlay_types() {
        let page = "<!doctype html><html><head><style>body{margin:0} .wrap{position:relative;width:400px;height:100px} textarea{width:300px;height:40px} .glow{position:absolute;inset:0;pointer-events:none}</style></head><body><div class=\"wrap\"><textarea id=\"q\" name=\"q\"></textarea><div class=\"glow\"></div></div><span>X</span></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 1);
        let no_modifiers = pluto_ipc::Modifiers::default();
        send_click(&cmd_tx, 150.0, 20.0);
        let has_caret = wait_for_list(&mut event_rx, Duration::from_secs(5), |list| {
            list.0
                .iter()
                .any(|i| matches!(i, DisplayItem::Caret { .. }))
        })
        .await
        .is_some();
        assert!(has_caret, "click did not focus the textarea (no caret)");
        send_key(&cmd_tx, "h", "KeyH", no_modifiers);
        send_key(&cmd_tx, "i", "KeyI", no_modifiers);
        assert!(
            wait_for_glyphs(&mut event_rx, 3, Duration::from_secs(5)).await,
            "typed text did not paint"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Google search on-box 2026-11-29: after hitting Enter the
    /// results page's leading `<noscript>` block painted as raw
    /// markup text (`<style>table,div,span,p{display:none}</style>
    /// <meta ... refresh><div>Please click here ...`) instead of
    /// rendering. The block is raw text while scripting is on, so
    /// with the UA sheet hiding `<noscript>` only the real content
    /// paints: "real results" is 11-12 glyphs (space may not shape
    /// to a glyph); the ~265 fallback chars must never reach the
    /// display list. Serves the minimal page shape, not the live
    /// 94 KB Google page (whose results are JS-rendered).
    #[tokio::test]
    async fn worker_google_search_noscript_text_does_not_paint() {
        let page = "<!doctype html><html lang=\"en\"><head><title>Google Search</title><style>body{background-color:#fff}</style></head><body><noscript><style>table,div,span,p{display:none}</style><meta content=\"0;url=/httpservice/retry/enablejs?sei=x\" http-equiv=\"refresh\"><div style=\"display:block\">Please click <a href=\"/httpservice/retry/enablejs?sei=x\">here</a> if you are not redirected within a few seconds.</div></noscript><p>real results</p></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let count = load_and_count(&cmd_tx, &mut event_rx, url).await;
        assert!(
            count > 0 && count < 50,
            "expected only 'real results' to paint, got {count} glyphs"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Round 1 (site-compat): a page shaped like the Facebook
    /// login page — `application/json` + `application/ld+json`
    /// data blocks, a `data:text/javascript;base64,…` bootloader
    /// stub, and a classic script that reports whether the stub
    /// ran. The JSON blocks must never reach the engine (they
    /// threw `SyntaxError: expecting ';'` — all 49 Facebook
    /// console errors), and the `data:` script must execute: the
    /// reporter writes `data-ran=yes` (12 glyphs) when it ran,
    /// `data-ran=null` (13) when it did not.
    #[tokio::test]
    async fn worker_json_data_blocks_skipped_and_data_script_runs() {
        let page = "<!doctype html><html><head><title>t</title></head><body>\
            <script type=\"application/json\">{\"require\":[[\"a\"]]}</script>\
            <script type=\"application/ld+json\">{\"@context\":\"https://schema.org\"}</script>\
            <script src=\"data:text/javascript;base64,ZG9jdW1lbnQuYm9keS5zZXRBdHRyaWJ1dGUoJ2RhdGEtcmFuJywneWVzJyk7\"></script>\
            <script>document.body.textContent = 'data-ran=' + document.body.getAttribute('data-ran');</script>\
            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let count = load_and_count(&cmd_tx, &mut event_rx, url).await;
        assert_eq!(
            count, 12,
            "expected 'data-ran=yes' (12 glyphs): the data: script ran; got {count}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// The REAL google.com page (fixture `/tmp/google.html`,
    /// captured 2026-11-28; skipped when absent): click the
    /// search textarea and type. The textarea is located through
    /// the DevTools tree + its geometry, never by assumed
    /// coordinates — Google's JS and the loaded doodle shift the
    /// layout away from the static-HTML positions. Before the
    /// `pointer-events` + hit-test fixes the click hit the glow
    /// overlay (`div.tgPjse`) and typing did nothing.
    #[tokio::test]
    async fn worker_google_real_page_click_textarea_types() {
        let Ok(html) = std::fs::read_to_string("/tmp/google.html") else {
            eprintln!("SKIP: /tmp/google.html fixture absent");
            return;
        };
        let routes = std::sync::Arc::new(vec![("/".to_string(), "text/html".to_string(), html)]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // Default viewport is 1024x768; the live geometry comes
        // from the inspector below, never from assumed positions.
        let before = load_and_count(&cmd_tx, &mut event_rx, url).await;
        assert!(before > 50, "page did not render: {before} glyphs");
        // BFS the inspector tree for the textareas (there are two
        // in the page: the search field and a `display: none`
        // `csi` beacon — the walk must not stop at the hidden
        // one), then read the first one's live geometry.
        let mut frontier: std::collections::VecDeque<Option<u64>> =
            std::collections::VecDeque::from([None]);
        let mut textareas: Vec<u64> = Vec::new();
        while let Some(node) = frontier.pop_front() {
            cmd_tx
                .send(BrowserToRenderer::DevToolsDomChildren { node, epoch: 1 })
                .expect("worker takes DevToolsDomChildren");
            let (_epoch, children) = wait_for_children(&mut event_rx, node).await;
            for child in children {
                if child.tag == "textarea" {
                    textareas.push(child.id);
                }
                if child.has_children {
                    frontier.push_back(Some(child.id));
                }
            }
        }
        assert!(!textareas.is_empty(), "a textarea in the page");
        let mut geometry = None;
        for id in textareas {
            cmd_tx
                .send(BrowserToRenderer::DevToolsInspectNode { node: id, epoch: 1 })
                .expect("worker takes DevToolsInspectNode");
            let (tag, g) = match wait_for_node(&mut event_rx, id).await {
                RendererToBrowser::DevToolsNode { tag, geometry, .. } => (tag, geometry),
                other => panic!("expected DevToolsNode, got {other:?}"),
            };
            let _ = tag;
            if g.is_some() {
                geometry = g;
                break;
            }
        }
        let geometry = geometry.expect("a visible textarea has a geometry");
        let (cx, cy) = (
            geometry.x + geometry.width / 2.0,
            geometry.y + geometry.height / 2.0,
        );
        let no_modifiers = pluto_ipc::Modifiers::default();
        send_click(&cmd_tx, cx, cy);
        let has_caret = wait_for_list(&mut event_rx, Duration::from_secs(5), |list| {
            list.0
                .iter()
                .any(|i| matches!(i, DisplayItem::Caret { .. }))
        })
        .await
        .is_some();
        assert!(
            has_caret,
            "click did not focus the real textarea (no caret)"
        );
        send_key(&cmd_tx, "h", "KeyH", no_modifiers);
        send_key(&cmd_tx, "i", "KeyI", no_modifiers);
        assert!(
            wait_for_glyphs(&mut event_rx, before + 2, Duration::from_secs(5)).await,
            "typed text did not paint on the real page"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 8 Rec 9: Tab moves keyboard focus between buttons
    /// (`:focus` recolors the focused one, lower on the page each
    /// Tab), and Enter activates the focused button (its click
    /// handler runs).
    #[tokio::test]
    async fn worker_tab_moves_focus_and_enter_activates() {
        let page = "<!doctype html><html><head><style>body{margin:0}            button{display:block} button:focus{color:red}</style></head><body>            <button id=\"b1\">One</button><button id=\"b2\">Two</button><span id=\"c\">0</span>            <script>document.getElementById('b1').addEventListener('click', () => {            document.getElementById('c').textContent = 'clicked'; });</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "One" (3) + "Two" (3) + "0" (1) = 7 glyphs.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 7);
        let no_modifiers = pluto_ipc::Modifiers::default();
        // Tab: focus lands on the first button — its glyphs turn
        // red. Record their height: the second button sits lower.
        send_key(&cmd_tx, "Tab", "Tab", no_modifiers);
        let first_list =
            wait_for_glyph_color(&mut event_rx, [1.0, 0.0, 0.0, 1.0], Duration::from_secs(5))
                .await
                .expect("Tab did not focus the first button");
        let first_red_y = glyph_colors(&first_list)
            .iter()
            .filter(|(c, _, _)| *c == [1.0, 0.0, 0.0, 1.0])
            .map(|(_, _, y)| *y)
            .fold(f32::INFINITY, f32::min);
        // Enter: the focused button's click handler runs — the span
        // becomes "clicked" (7 glyphs): 3 + 3 + 7 = 13.
        send_key(&cmd_tx, "Enter", "Enter", no_modifiers);
        assert!(
            wait_for_glyphs(&mut event_rx, 13, Duration::from_secs(5)).await,
            "Enter did not activate the focused button"
        );
        // Tab again: focus moves to the second button — the red
        // glyphs sit lower on the page than the first button's.
        send_key(&cmd_tx, "Tab", "Tab", no_modifiers);
        let second_list =
            wait_for_glyph_color(&mut event_rx, [1.0, 0.0, 0.0, 1.0], Duration::from_secs(5))
                .await
                .expect("second Tab did not focus the second button");
        let second_red_y = glyph_colors(&second_list)
            .iter()
            .filter(|(c, _, _)| *c == [1.0, 0.0, 0.0, 1.0])
            .map(|(_, _, y)| *y)
            .fold(f32::INFINITY, f32::min);
        assert!(
            second_red_y > first_red_y,
            "focus did not move down: first red y={first_red_y}, second red y={second_red_y}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 8 Rec 10: an `IntersectionObserver` fires its initial
    /// entry for a target in view — the callback runs as a queued
    /// task after paint (so the text it writes lands on a later
    /// submit), and no second entry arrives while the geometry is
    /// unchanged.
    #[tokio::test]
    async fn worker_intersection_observer_fires_initial_entry() {
        let page = "<!doctype html><html><head><style>body{margin:0}#t{width:100px;height:100px}</style></head><body><div id=\"t\">Target</div><div id=\"out\"></div><script>new IntersectionObserver((es) => { document.getElementById('out').textContent = es[0].isIntersecting ? 'IN' : 'OUT'; }).observe(document.getElementById('t'));</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Target" is 6 glyphs; the callback writes "IN" (2 more).
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 6);
        assert!(
            wait_for_glyphs(&mut event_rx, 8, Duration::from_secs(5)).await,
            "IntersectionObserver initial entry did not write IN"
        );
        // Unchanged geometry: no further submit within 300 ms.
        assert!(
            no_event_within(&mut event_rx, Duration::from_millis(300)).await,
            "identical geometry must not deliver a second entry"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 8 Rec 10: scrolling the viewport re-runs the
    /// IntersectionObserver step on the retained tree — a target
    /// that scrolls into view flips `isIntersecting` and the
    /// callback writes the new state.
    #[tokio::test]
    async fn worker_intersection_observer_scroll_changes_the_entry() {
        let page = "<!doctype html><html><head><style>body{margin:0}#sp{height:1000px}#t{width:100px;height:100px}</style></head><body><div id=\"sp\"></div><div id=\"t\">Target</div><div id=\"out\"></div><script>new IntersectionObserver((es) => { document.getElementById('out').textContent = es[0].isIntersecting ? 'IN' : 'OUT'; }).observe(document.getElementById('t'));</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Target" is 6 glyphs; out of view the callback writes
        // "OUT" (3 more).
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 6);
        assert!(
            wait_for_glyphs(&mut event_rx, 9, Duration::from_secs(5)).await,
            "IntersectionObserver initial entry did not write OUT"
        );
        // Wheel down 332px over the spacer: no container, so the
        // whole delta chains to the viewport (target 1000..1100
        // enters the 332..1100 visible region). 332, not 500: the
        // page is 1100px tall in a 768px viewport, so the viewport
        // maximum is 332 (Stage 10 Rec 2 clamps anything larger).
        send_wheel(&cmd_tx, 50.0, 50.0, 0.0, 332.0);
        match next_event(&mut event_rx).await {
            RendererToBrowser::ScrollViewport { dx, dy } => {
                assert_eq!(dx, 0.0);
                assert!((dy - 332.0).abs() < 0.01, "viewport scrolled 332, got {dy}");
            }
            other => panic!("expected ScrollViewport after the wheel, got {other:?}"),
        }
        // The scroll re-ran the step; the callback flips OUT -> IN
        // (2 glyphs instead of 3).
        assert!(
            wait_for_glyphs(&mut event_rx, 8, Duration::from_secs(5)).await,
            "scrolling the target into view did not write IN"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    // ------------------------------------------------ M4 acceptance
    //
    // Stage 7, wave 2b: the M4 done-criteria, end to end through the
    // worker with the local test-server pattern. Text renders as
    // `Glyphs` items (one glyph per character for the spaceless
    // ASCII strings these pages use), so the tests assert on glyph
    // counts: "9" is 1 glyph, "10" is 2, "loading" is 7,
    // "hello-json" is 10. A script-driven DOM update re-lays out
    // and resubmits, so waiting for the new glyph count also proves
    // the dirty-bit flow fired.

    /// Glyphs painted by a display list.
    fn glyph_count(list: &DisplayList) -> usize {
        list.0
            .iter()
            .map(|item| match item {
                DisplayItem::Glyphs { glyphs, .. } => glyphs.len(),
                _ => 0,
            })
            .sum()
    }

    /// Wait for a `SubmitDisplayList` whose glyph count is
    /// `expected` (a script-driven DOM update re-lays out and
    /// resubmits). Other display lists are skipped; anything else
    /// is a failure. False on timeout — the update never landed.
    async fn wait_for_glyphs(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        expected: usize,
        timeout: Duration,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let event = match tokio::time::timeout(remaining, next_event(rx)).await {
                Ok(event) => event,
                Err(_) => return false,
            };
            match event {
                RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                    let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                    if glyph_count(&list) == expected {
                        return true;
                    }
                }
                other => {
                    panic!("expected SubmitDisplayList while waiting for glyphs, got {other:?}")
                }
            }
        }
    }

    /// Commit a navigation and wait for its display list; returns
    /// the list's glyph count.
    async fn load_and_count(
        cmd_tx: &pluto_ipc::CommandSender,
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        url: String,
    ) -> usize {
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        match next_event(rx).await {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                glyph_count(&list)
            }
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        }
    }

    /// Multi-route local server: `routes` maps a path to
    /// (content-type, body). Unknown paths 404.
    async fn serve_routes(
        listener: TcpListener,
        routes: std::sync::Arc<Vec<(String, String, String)>>,
    ) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = std::sync::Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let (content_type, body) = routes
                    .iter()
                    .find(|(p, _, _)| *p == path)
                    .map(|(_, ct, b)| (ct.clone(), b.clone()))
                    .unwrap_or_else(|| ("text/plain".to_string(), "not found".to_string()));
                let status = if body == "not found" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Record 157: like [`serve_routes`], but each route also
    /// carries a response delay — a script fetch that completes
    /// after the end of the parse. Routes are
    /// `(path, delay, content_type, body)`. Unknown paths 404.
    async fn serve_delayed_routes(
        listener: TcpListener,
        routes: std::sync::Arc<Vec<(String, Duration, String, String)>>,
    ) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = std::sync::Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let Some((_, delay, content_type, body)) =
                    routes.iter().find(|(p, _, _, _)| *p == path)
                else {
                    let response = "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found";
                    let _ = stream.write_all(response.as_bytes()).await;
                    return;
                };
                if !delay.is_zero() {
                    tokio::time::sleep(*delay).await;
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// Record 124 (M10 Rec 2): like [`serve_routes`], but each
    /// route also carries extra response headers (one string,
    /// already `\r\n`-terminated per header line) — the sandbox
    /// tests serve a `Content-Security-Policy` header this way.
    /// Routes are `(path, content_type, extra_headers, body)`.
    async fn serve_routes_with_headers(
        listener: TcpListener,
        routes: std::sync::Arc<Vec<(String, String, String, String)>>,
    ) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = std::sync::Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let (content_type, extra_headers, body) = routes
                    .iter()
                    .find(|(p, _, _, _)| *p == path)
                    .map(|(_, ct, h, b)| (ct.clone(), h.clone(), b.clone()))
                    .unwrap_or_else(|| {
                        (
                            "text/plain".to_string(),
                            String::new(),
                            "not found".to_string(),
                        )
                    });
                let status = if body == "not found" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    }

    /// M4: a counter page — click increments, text updates. The
    /// button is a 200x40 block at (0,0); the count span starts at
    /// "9" (1 glyph) and becomes "10" (2 glyphs) after the click.
    #[tokio::test]
    async fn worker_counter_click_increments_text() {
        let page = "<!doctype html><html><head><style>body{margin:0}            button{display:block;width:200px;height:40px}</style></head><body>            <button id=\"inc\">Inc</button><span id=\"count\">9</span>            <script>let n = 9;            document.getElementById('inc').addEventListener('click', () => {            n++; document.getElementById('count').textContent = String(n); });</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Inc" (3) + "9" (1) = 4 glyphs.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 4);
        send_click(&cmd_tx, 100.0, 20.0);
        // "Inc" (3) + "10" (2) = 5 glyphs: the click dispatched,
        // the handler ran, the DOM mutated, and the dirty-bit flow
        // re-laid out and resubmitted.
        assert!(
            wait_for_glyphs(&mut event_rx, 5, Duration::from_secs(5)).await,
            "counter did not reach 10 after the click"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }


    /// Google apps grid (2026-12-23): an anchor whose click
    /// handler preventDefault()s is a menu button, not a
    /// navigation. Physical clicks used to navigate without
    /// ever dispatching to JS. The handler toggles the label;
    /// an unprevented anchor still navigates.
    #[tokio::test]
    async fn worker_anchor_click_handler_prevent_default_blocks_navigation() {
        let page = "<!doctype html><html><head><style>body{margin:0}            a{display:block;width:200px;height:40px}</style></head><body>            <a id=\"apps\" href=\"/products\" aria-expanded=\"false\">Apps</a><span id=\"out\">?</span>            <script>document.getElementById('apps').addEventListener('click', (e) => {            e.preventDefault(); const b=document.getElementById('apps');            b.setAttribute('aria-expanded','true');            document.getElementById('out').textContent='Gmail Drive YouTube Maps'; });</script>            </body></html>";
        let products = "<!doctype html><html><body>ProductsPage</body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            ("/products".to_string(), "text/html".to_string(), products.to_string()),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Apps" (4) + "?" (1) = 5 glyphs.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 5);
        send_click(&cmd_tx, 100.0, 20.0);
        // Menu text paints instead of navigating to /products
        // ("ProductsPage" would be 12 glyphs, menu is 4+24=28).
        assert!(
            wait_for_glyphs(&mut event_rx, 28, Duration::from_secs(5)).await,
            "preventDefault anchor click did not open the menu in place"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Google apps grid on-box (2026-12-23): the physical
    /// click lands on the `<svg><path>` inside the anchor,
    /// not the anchor itself. The click must bubble from the
    /// SVG child to the anchor handler and its
    /// preventDefault must block navigation — a JS
    /// `path.dispatchEvent(click)` already did, the pointer
    /// path navigated to /products.
    #[tokio::test]
    async fn worker_svg_child_click_bubbles_to_anchor_handler() {
        let page = "<!doctype html><html><head><style>body{margin:0}            a{display:block;width:40px;height:40px} svg{width:24px;height:24px;margin:8px}</style></head><body>            <a id=\"apps\" href=\"/products\" aria-expanded=\"false\"><svg viewBox=\"0 0 24 24\"><path d=\"M0,0h24v24H0z\"/></svg></a><span id=\"out\">?</span>            <script>document.getElementById('apps').addEventListener('click', (e) => {            e.preventDefault(); const b=document.getElementById('apps');            b.setAttribute('aria-expanded','true');            document.getElementById('out').textContent='Gmail Drive YouTube Maps'; });</script>            </body></html>";
        let products = "<!doctype html><html><body>ProductsPage</body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            ("/products".to_string(), "text/html".to_string(), products.to_string()),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 1);
        send_click(&cmd_tx, 20.0, 20.0);
        assert!(
            wait_for_glyphs(&mut event_rx, 24, Duration::from_secs(5)).await,
            "svg-child click did not bubble to anchor handler / preventDefault"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 12 Rec 7: a pointer click dispatches a *typed*
    /// mouse event — the listener reads `clientX` / `clientY` /
    /// `button` off it, not a bare `click`. The button is a
    /// 200x40 block at (0,0); (100,20) is inside it.
    #[tokio::test]
    async fn worker_typed_mouse_click_carries_client_coordinates() {
        let page = "<!doctype html><html><head><style>body{margin:0}            button{display:block;width:200px;height:40px}</style></head><body>            <button id=\"go\">Go</button><span id=\"out\">?</span>            <script>document.getElementById('go').addEventListener('click', (e) => {            document.getElementById('out').textContent = e.clientX + ',' + e.clientY + ',' + e.button; });</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Go" (2) + "?" (1) = 3 glyphs.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 3);
        send_click(&cmd_tx, 100.0, 20.0);
        // "Go" (2) + "100,20,0" (8) = 10 glyphs: the click
        // listener saw the mouse coordinates and button.
        assert!(
            wait_for_glyphs(&mut event_rx, 10, Duration::from_secs(5)).await,
            "mouse click did not carry clientX/clientY/button to JS"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 16 Phase 1, Rec 7: a pointer press records user
    /// activation — the click listener (which runs on pointer-up,
    /// after the pointer-down recorded the gesture) reads
    /// `navigator.userActivation.isActive` as true. A key press
    /// does the same: a `keydown` handler reads it live.
    #[tokio::test]
    async fn worker_pointer_and_key_record_user_activation() {
        let page = "<!doctype html><html><head><style>body{margin:0}            button{display:block;width:200px;height:40px}</style></head><body>            <button id=\"go\">Go</button><span id=\"out\">?</span>            <script>document.getElementById('go').addEventListener('click', () => {            document.getElementById('out').textContent = navigator.userActivation.isActive ? 'ACTIVE' : 'IDLE'; });            document.addEventListener('keydown', () => {            document.getElementById('out').textContent = navigator.userActivation.isActive ? 'KEY-ACTIVE' : 'KEY-IDLE'; });</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Go" (2) + "?" (1) = 3 glyphs.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 3);
        send_click(&cmd_tx, 100.0, 20.0);
        // "Go" (2) + "ACTIVE" (6) = 8 glyphs: the pointer press
        // recorded activation before the click dispatched.
        assert!(
            wait_for_glyphs(&mut event_rx, 8, Duration::from_secs(5)).await,
            "pointer press did not record user activation"
        );
        // The click focused the button, so the keydown bubbles
        // from it to the document listener.
        send_key(&cmd_tx, "a", "KeyA", pluto_ipc::Modifiers::default());
        // "Go" (2) + "KEY-ACTIVE" (10) = 12 glyphs.
        assert!(
            wait_for_glyphs(&mut event_rx, 12, Duration::from_secs(5)).await,
            "key press did not record user activation"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 12 Rec 7: keyboard activation (Enter on a focused
    /// button) dispatches a *typed* keyboard event — the click
    /// listener reads which key activated the element.
    #[tokio::test]
    async fn worker_keyboard_activation_click_carries_key() {
        let page = "<!doctype html><html><head><style>body{margin:0}            button{display:block;width:200px;height:40px}</style></head><body>            <button id=\"go\">Go</button><span id=\"out\">?</span>            <script>document.getElementById('go').addEventListener('click', (e) => {            document.getElementById('out').textContent = e.key || 'nokey'; });</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Go" (2) + "?" (1) = 3 glyphs.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 3);
        // Tab focuses the button; Enter activates it.
        send_key(&cmd_tx, "Tab", "Tab", pluto_ipc::Modifiers::default());
        send_key(&cmd_tx, "Enter", "Enter", pluto_ipc::Modifiers::default());
        // "Go" (2) + "Enter" (5) = 7 glyphs: the click listener
        // saw the activating key.
        assert!(
            wait_for_glyphs(&mut event_rx, 7, Duration::from_secs(5)).await,
            "keyboard activation did not carry the key to JS"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Multi-route local server with binary bodies (like
    /// `serve_routes`, but the body is bytes — a PNG cannot
    /// round-trip through a `String`).
    async fn serve_bytes_routes(
        listener: TcpListener,
        routes: std::sync::Arc<Vec<(String, String, Vec<u8>)>>,
    ) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = std::sync::Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let (content_type, body): (String, Vec<u8>) = routes
                    .iter()
                    .find(|(p, _, _)| *p == path)
                    .map(|(_, ct, b)| (ct.clone(), b.clone()))
                    .unwrap_or_else(|| ("text/plain".to_string(), b"not found".to_vec()));
                let status = if body == b"not found" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    }

    /// Encode a small RGBA image to real PNG bytes (same helper
    /// shape as the image store's decode tests — no checked-in
    /// fixture, no hand-built CRCs).
    fn png_2x2_red_bytes() -> Vec<u8> {
        use image::codecs::png::PngEncoder;
        use image::{ExtendedColorType, ImageEncoder};
        let mut out = Vec::new();
        let rgba: Vec<u8> = [255u8, 0, 0, 255].repeat(4);
        PngEncoder::new(&mut out)
            .write_image(&rgba, 2, 2, ExtendedColorType::Rgba8)
            .expect("test PNG encodes");
        out
    }

    /// Stage 12 Rec 7, end to end: a script creates `new
    /// Image()`, attaches `onload` *before* setting `src`, and
    /// the shell-reported load fires the handler. The listener
    /// is attached before the load starts, so there is no race
    /// with the fetch — the `src` set is what starts it.
    #[tokio::test]
    async fn worker_js_image_load_event_fires() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body>            <span id=\"out\">?</span>            <script>const img = new Image();            img.onload = () => { document.getElementById('out').textContent = 'loaded'; };            img.onerror = () => { document.getElementById('out').textContent = 'failed'; };            img.src = '/pic.png';</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/pic.png".to_string(),
                "image/png".to_string(),
                png_2x2_red_bytes(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "?" (1) before the image loads.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 1);
        // "loaded" (6): the `load` event fired on the JS-created
        // image and the handler updated the DOM.
        assert!(
            wait_for_glyphs(&mut event_rx, 6, Duration::from_secs(5)).await,
            "Image() load event did not fire after the shell-reported load"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// M4: an accordion page — click toggles the details text on
    /// and off again.
    #[tokio::test]
    async fn worker_accordion_click_toggles_text() {
        let page = "<!doctype html><html><head><style>body{margin:0}            button{display:block;width:200px;height:40px}</style></head><body>            <button id=\"toggle\">Toggle</button><div id=\"details\"></div>            <script>let open = false;            document.getElementById('toggle').addEventListener('click', () => {            open = !open;            document.getElementById('details').textContent = open ? 'details-here-now' : ''; });</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Toggle" (6), details empty.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 6);
        let click = || {
            send_click(&cmd_tx, 100.0, 20.0);
        };
        click();
        // "Toggle" (6) + "details-here-now" (16) = 22.
        assert!(
            wait_for_glyphs(&mut event_rx, 22, Duration::from_secs(5)).await,
            "accordion did not open after the click"
        );
        click();
        assert!(
            wait_for_glyphs(&mut event_rx, 6, Duration::from_secs(8)).await,
            "accordion did not close after the second click"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// M4: a fetch-JSON loader page — `fetch` → `json()` → DOM
    /// update, same-origin over the local server.
    #[tokio::test]
    async fn worker_fetch_json_loader_updates_dom() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body>            <span id=\"out\">loading</span>            <script>fetch('/data.json').then(r => r.json()).then(d => {            document.getElementById('out').textContent = d.message; });</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            (
                "/data.json".to_string(),
                "application/json".to_string(),
                "{\"message\":\"hello-json\"}".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 7);
        // "hello-json" (10): the promise resolved as a networking
        // task, the DOM updated, and the frame tick resubmitted.
        assert!(
            wait_for_glyphs(&mut event_rx, 10, Duration::from_secs(5)).await,
            "fetch-JSON loader did not update the DOM"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Compat round 1 (JS gaps, gap 2 — Google search results
    /// path): a script data-fetch that fails at the network must
    /// reject the fetch promise with a TypeError (per spec), a
    /// 404 must resolve with `ok: false`, and an unhandled fetch
    /// rejection must reach the console — otherwise the results
    /// phase of a JS-rendered page fails silently (the earlier
    /// headless probe showed zero console lines while rendering
    /// nothing). The dead host is a closed localhost port, so
    /// the failure is a real connection-refused, not a sandbox
    /// proxy artifact. The unhandled fetch is delayed 500 ms:
    /// the console drain fires once per tick, and a rejection
    /// that lands during the load handshake is consumed by the
    /// load waiter (which skips ConsoleLines) before this test
    /// starts collecting — the delay puts it after the handshake.
    #[tokio::test]
    async fn worker_fetch_network_failure_rejects_and_surfaces() {
        let page = "<!doctype html><html><head><title>fetchfail</title></head><body><script>window.__results=[];fetch('http://127.0.0.1:1/dead').then(r=>window.__results.push('dead-resolved:'+r.status)).catch(e=>window.__results.push('dead-caught:'+e.name));fetch('/missing.json').then(r=>window.__results.push('missing:'+r.ok+':'+r.status)).catch(e=>window.__results.push('missing-caught:'+e.name));setTimeout(()=>{fetch('http://127.0.0.1:1/unhandled');},500);</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let _ = load_and_count(&cmd_tx, &mut event_rx, url).await;
        // Poll the recorded outcomes until both fetches settle
        // (or time out): the page writes them to window.__results.
        // ConsoleLines events arriving during the poll are
        // COLLECTED, not discarded — the drain fires once, so a
        // line consumed here never arrives again.
        let mut results = String::new();
        let mut console_seen: Vec<String> = vec![];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            cmd_tx
                .send(BrowserToRenderer::DevToolsEval {
                    source: "window.__results.join('|')".to_string(),
                })
                .expect("worker takes DevToolsEval");
            let got = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match event_rx.next().await.expect("worker emits an event") {
                        crate::EngineMessage::RendererEvent(
                            _,
                            RendererToBrowser::DevToolsEvalResult { result },
                        ) => return result,
                        crate::EngineMessage::RendererEvent(
                            _,
                            RendererToBrowser::ConsoleLines { lines },
                        ) => {
                            for (_, text) in lines {
                                console_seen.push(text);
                            }
                        }
                        crate::EngineMessage::RendererEvent(_, _) => continue,
                        other => panic!("expected a RendererEvent, got {other:?}"),
                    }
                }
            })
            .await;
            if let Ok(got) = got {
                results = got;
                if results.contains("dead-caught:") && results.contains("missing:") {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(
            results.contains("dead-caught:TypeError"),
            "a connection-refused fetch must reject with TypeError, got: {results}"
        );
        assert!(
            results.contains("missing:false:404"),
            "a 404 fetch must resolve with ok=false status=404, got: {results}"
        );
        // The unhandled rejection must reach the console drain,
        // prefixed `Uncaught (in promise)` like a browser console:
        // check the lines collected during the poll first (the
        // drain fires once), then collect for a few more seconds.
        let mut saw_unhandled = console_seen
            .iter()
            .any(|t| t.contains("Uncaught (in promise)"));
        let console_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < console_deadline && !saw_unhandled {
            let remaining = console_deadline.saturating_duration_since(tokio::time::Instant::now());
            let msg = tokio::time::timeout(remaining, event_rx.next()).await;
            let Ok(Some(msg)) = msg else { break };
            if let crate::EngineMessage::RendererEvent(
                _,
                RendererToBrowser::ConsoleLines { lines },
            ) = msg
            {
                for (_, text) in &lines {
                    if text.contains("Uncaught (in promise)") {
                        saw_unhandled = true;
                    }
                }
            }
        }
        assert!(
            saw_unhandled,
            "an unhandled fetch rejection must surface in the console"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Compat round 1 (JS gaps, gap 3 — Apple): a script whose
    /// fetch returns an HTTP error (404) must NOT execute the
    /// error body as JavaScript. The probe server answers a
    /// missing path with the 9-byte body `not found`; before
    /// this fix both `fetch_script` and `fetch_module_source`
    /// stored any `Ok` response body as script source, so the
    /// module loader compiled `not found` and the console filled
    /// with `SyntaxError: expecting ';'` (Apple showed 4×).
    /// A classic 404 script is skipped; a 404 module import
    /// fails cleanly at link time ("not pre-fetched") instead.
    #[tokio::test]
    async fn worker_error_body_is_not_executed_as_script() {
        let page = "<!doctype html><html><head><title>errbody</title></head><body><script src=\"/missing-classic.js\"></script><script type=\"module\">import { x } from '/missing-module.mjs'; window.__result = 'imported:' + x;</script><script type=\"module\">import { x } from '/good-module.mjs'; window.__good = x + 1;</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            (
                "/good-module.mjs".to_string(),
                "text/javascript".to_string(),
                "export const x = 41;".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // Collect console lines from the CommitNavigation onward
        // for 8 s: the module graph pre-fetch + link happen
        // during the load, and `load_and_count`'s strict event
        // reader DROPS ConsoleLines (they are out-of-band), so
        // collecting only after it returns races the link error
        // — the test flaked 2/3 runs once the link landed before
        // the first display list. One loop tracks commit + first
        // list and gathers every console line.
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        let mut console_seen: Vec<String> = vec![];
        let mut committed = false;
        let mut listed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let msg = tokio::time::timeout(remaining, event_rx.next()).await;
            let Ok(Some(msg)) = msg else { break };
            let crate::EngineMessage::RendererEvent(_, event) = msg else {
                continue;
            };
            match event {
                RendererToBrowser::DidCommit { .. } => committed = true,
                RendererToBrowser::SubmitDisplayList { .. } => listed = true,
                RendererToBrowser::ConsoleLines { lines } => {
                    for (_, text) in lines {
                        console_seen.push(text);
                    }
                }
                _ => {}
            }
        }
        assert!(committed, "the test page must commit");
        assert!(listed, "the test page must submit a display list");
        assert!(
            !console_seen.iter().any(|t| t.contains("expecting ';'")),
            "a 404 error body must never be executed as a script, console: {console_seen:?}"
        );
        assert!(
            console_seen.iter().any(|t| t.contains("not pre-fetched")),
            "a 404 module import must fail cleanly at link time, console: {console_seen:?}"
        );
        // Positive control: the inline module importing a GOOD
        // module must actually run (the graph walk is real, not
        // just a clean failure path).
        cmd_tx
            .send(BrowserToRenderer::DevToolsEval {
                source: "window.__good".to_string(),
            })
            .expect("worker takes DevToolsEval");
        let good = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match event_rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::DevToolsEvalResult { result },
                    ) => return result,
                    crate::EngineMessage::RendererEvent(_, _) => continue,
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await;
        assert_eq!(
            good.expect("eval answers in time"),
            "42",
            "an inline module importing a good module must execute"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Compat round 1 (Yahoo): the page's React flight loader
    /// `$RC` flips the `<!--$?-->` Suspense marker before
    /// `<template id="B:0">` via `a.previousSibling.data =
    /// "$~"`. Before this round the chain was missing end to
    /// end (`previousSibling` read `undefined`, comments had no
    /// `data` accessor, the host rejected comment writes) and
    /// every `$RC` call threw "cannot set property 'data' of
    /// undefined" ×5. The `$RC` function below is verbatim from
    /// Yahoo's page (Round 0 mirror); `$RB` / `$RV` are the
    /// loader's own globals, stubbed to no-ops here — the test
    /// proves the marker flip, not the boundary reveal.
    #[tokio::test]
    async fn worker_yahoo_rc_flips_suspense_marker() {
        let page = "<!doctype html><html><head><title>yahoo-rc</title></head><body><div><button type=\"button\">menu</button><!--$?--><template id=\"B:0\"></template><nav id=\"expanded-sidebar-nav-uh\"></nav><!--/$--></div><div hidden id=\"S:0\"><div>status</div></div><script>var $RB=[];var $RV=function(){};$RC=function(a,b){if(b=document.getElementById(b))(a=document.getElementById(a))?(a.previousSibling.data=\"$~\",$RB.push(a,b),2===$RB.length&&(\"number\"!==typeof $RT?requestAnimationFrame($RV.bind(null,$RB)):(a=performance.now(),setTimeout($RV.bind(null,$RB),2300>a&&2E3<a?2300-a:$RT+300-a)))):b.parentNode.removeChild(b)};$RC(\"B:0\",\"S:0\");window.__flipped=document.getElementById('B:0').previousSibling.data;window.__rbLen=$RB.length;</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let _ = load_and_count(&cmd_tx, &mut event_rx, url).await;
        for (source, want) in [
            ("window.__flipped", "$~"),
            ("window.__rbLen", "2"),
            ("document.getElementById('B:0').previousSibling.data", "$~"),
        ] {
            cmd_tx
                .send(BrowserToRenderer::DevToolsEval {
                    source: source.to_string(),
                })
                .expect("worker takes DevToolsEval");
            let got = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match event_rx.next().await.expect("worker emits an event") {
                        crate::EngineMessage::RendererEvent(
                            _,
                            RendererToBrowser::DevToolsEvalResult { result },
                        ) => return result,
                        crate::EngineMessage::RendererEvent(_, _) => continue,
                        other => panic!("expected a RendererEvent, got {other:?}"),
                    }
                }
            })
            .await;
            assert_eq!(got.expect("eval answers in time"), want, "for {source}");
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Site-compat round (example.com): the page ships one English
    /// paragraph plus `<script src=/s.js>`, and s.js injects the
    /// other five translations, reorders by `navigator.languages`,
    /// and adds the book SVG. Before this round s.js died on its
    /// first line (no `insertAdjacentHTML` / `children` /
    /// `prepend` / `navigator.languages`) and only English painted.
    /// The first display list already carries all six paragraphs
    /// (the script is parser-blocking), and DevToolsEval confirms
    /// the DOM result: 6 paragraphs, English first.
    #[tokio::test]
    async fn worker_example_com_script_injects_translations() {
        // Byte-for-byte the page and script example.com serves
        // (2026-11-30).
        let page = "<!doctype html><html lang=en><head><meta charset=utf-8><link rel=icon href=data:,><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>Example Domain</title><style>html{color-scheme:light dark;background:light-dark(#eee,#222)}body{font:16px/1.6 system-ui,sans-serif;max-width:26em;margin:auto;padding:25vh 2em 2em;text-align:center}</style></head><body><p>This domain is for use in documentation examples without needing permission. This is not a service; avoid relying on it for testing and monitoring purposes.</p><script src=/s.js></script></body></html>";
        let script = include_str!("example-s.js");
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            (
                "/s.js".to_string(),
                "text/javascript".to_string(),
                script.to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // Paint proof: the English paragraph alone is ~150 glyphs;
        // the six paragraphs plus the link are ~990 characters, so
        // anything over 400 means the injected text painted (the
        // exact count varies with shaping — ligatures merge glyphs
        // and non-Latin scripts shape per font).
        let glyphs = load_and_count(&cmd_tx, &mut event_rx, url).await;
        assert!(
            glyphs > 400,
            "expected the injected translations to paint, got {glyphs} glyphs"
        );
        // DOM proof, via the DevTools eval path (page privileges).
        // On-box fixes round: assert the FULL language order (all
        // six, in order) — the old test only spot-checked p[0]/p[1]
        // /p[5] and missed the on-box wrong-order/duplicates
        // report — plus the injected SVG's namespace and box
        // (the `clone_from` namespace fix: a fragment-cloned
        // `<svg>` used to lose its SVG namespace and lay out
        // 416x0, invisible).
        for (source, want) in [
            ("document.querySelectorAll('p').length", "6"),
            (
                "[...document.querySelectorAll('p')].map(p=>p.lang).join(',')",
                "en,ar,zh,fr,ru,es",
            ),
            ("document.querySelectorAll('p')[0].lang === 'en'", "true"),
            ("document.querySelectorAll('p')[1].lang === 'ar'", "true"),
            ("document.querySelectorAll('p')[5].lang === 'es'", "true"),
            (
                "document.querySelector('a[href*=\"iana.org\"]') !== null",
                "true",
            ),
            ("document.querySelector('svg') !== null", "true"),
            (
                "document.querySelector('svg').namespaceURI",
                "http://www.w3.org/2000/svg",
            ),
            (
                "(()=>{let r=document.querySelector('svg').getBoundingClientRect();return Math.round(r.width)+'x'+Math.round(r.height);})()",
                "44x44",
            ),
        ] {
            cmd_tx
                .send(BrowserToRenderer::DevToolsEval {
                    source: source.to_string(),
                })
                .expect("worker takes DevToolsEval");
            let found = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    match event_rx.next().await.expect("worker emits an event") {
                        crate::EngineMessage::RendererEvent(
                            _,
                            RendererToBrowser::DevToolsEvalResult { result },
                        ) => {
                            assert_eq!(result, want, "eval `{source}`");
                            return;
                        }
                        crate::EngineMessage::RendererEvent(_, _) => continue,
                        other => panic!("expected a RendererEvent, got {other:?}"),
                    }
                }
            })
            .await;
            assert!(found.is_ok(), "timed out waiting for the REPL result");
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    #[tokio::test]
    async fn worker_data_uri_image_decodes() {
        // On-box fixes round: a `data:` <img> used to never
        // decode — the preload scanner dropped `data:` srcs, the
        // discovery handler dropped them again, and the image
        // pipeline had no `data:` decode branch. Now the
        // discovery flows to the pipeline and decodes inline.
        let img_page = "<!doctype html><html><head><title>img</title><style>body{margin:0}</style></head><body><img src=\"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==\" width=100 height=80></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            img_page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let _ = load_and_count(&cmd_tx, &mut event_rx, url).await;
        // The decode is async — poll until it lands.
        let mut natural = String::new();
        for _ in 0..100 {
            cmd_tx
                .send(BrowserToRenderer::DevToolsEval {
                    source: "document.querySelector('img').naturalWidth".to_string(),
                })
                .expect("worker takes DevToolsEval");
            let got = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match event_rx.next().await.expect("worker emits an event") {
                        crate::EngineMessage::RendererEvent(
                            _,
                            RendererToBrowser::DevToolsEvalResult { result },
                        ) => return result,
                        crate::EngineMessage::RendererEvent(_, _) => continue,
                        other => panic!("expected a RendererEvent, got {other:?}"),
                    }
                }
            })
            .await;
            natural = got.expect("timed out waiting for the REPL result");
            if natural == "1" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(natural, "1", "data: <img> should decode to 1x1");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    #[tokio::test]
    async fn worker_background_image_paints() {
        // On-box fixes round: CSS `background-image` URLs were
        // never requested — the preload scanner only classifies
        // element tags, so no discovery ever carried a stylesheet
        // `url()`. The worker now requests the merged sheet's
        // (and inline styles') background URLs at commit, so the
        // pixels land and paint.
        let page = "<!doctype html><html><head><title>bg</title><style>body{margin:0}#bgdiv{width:100px;height:80px;background-image:url(/pic.png)}</style></head><body><div id=bgdiv></div></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/pic.png".to_string(),
                "image/png".to_string(),
                png_2x2_red_bytes(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // Wait for a submit carrying at least one Image item —
        // the first submit is the commit (no pixels yet); the
        // background fetch lands after it and resubmits.
        let mut images = 0usize;
        let landed = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match event_rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::SubmitDisplayList { bytes, .. },
                    ) => {
                        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                        images = list
                            .0
                            .iter()
                            .filter(|i| matches!(i, DisplayItem::Image { .. }))
                            .count();
                        if images >= 1 {
                            return;
                        }
                    }
                    crate::EngineMessage::RendererEvent(_, _) => continue,
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await;
        assert!(
            landed.is_ok() && images >= 1,
            "expected a background Image item in the display list, got {images}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// M4: a throwing script does not kill later scripts or the
    /// loop — the script after the throw runs, and a timer set by
    /// it still fires.
    #[tokio::test]
    async fn worker_throwing_script_does_not_kill_later_scripts() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body>            <span id=\"ok\">waiting</span>            <script>throw new Error('boom');</script>            <script>document.getElementById('ok').textContent = 'alive';            setTimeout(() => { document.getElementById('ok').textContent = 'ticked'; }, 5000);</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // The second script ran despite the throw: "alive" (5).
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 5);
        // The timer still fired: "ticked" (6) — the loop is alive.
        assert!(
            wait_for_glyphs(&mut event_rx, 6, Duration::from_secs(8)).await,
            "timer set by the later script did not fire"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 17 (M9 stages 1–2): a page's `console.log` reaches
    /// the shell as a `ConsoleLines` drain, and the DevTools REPL
    /// round trip works on the real tab thread — the snippet
    /// evaluates with page privileges (it reads page state) and
    /// the formatted result comes back.
    #[tokio::test]
    async fn worker_console_drain_and_repl_round_trip() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script>console.log('hello-console'); var replState = 41;</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // The drain and the commit arrive in either order — the
        // tick drains the log the parse just captured, while the
        // commit comes from the load path.
        let mut saw_console = false;
        let mut committed = false;
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match event_rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::ConsoleLines { lines },
                    ) => {
                        if lines
                            .iter()
                            .any(|(level, message)| level == "log" && message == "hello-console")
                        {
                            saw_console = true;
                        }
                    }
                    crate::EngineMessage::RendererEvent(_, RendererToBrowser::DidCommit { .. }) => {
                        committed = true;
                    }
                    crate::EngineMessage::RendererEvent(_, _) => {}
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
                if saw_console && committed {
                    return;
                }
            }
        })
        .await;
        assert!(
            found.is_ok(),
            "timed out waiting for the console drain + commit"
        );
        cmd_tx
            .send(BrowserToRenderer::DevToolsEval {
                source: "replState + 1".to_string(),
            })
            .expect("worker takes DevToolsEval");
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match event_rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::DevToolsEvalResult { result },
                    ) => {
                        assert_eq!(result, "42");
                        return;
                    }
                    crate::EngineMessage::RendererEvent(_, _) => continue,
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await;
        assert!(found.is_ok(), "timed out waiting for the REPL result");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// M10 Rec 1: a CSP refusal on the in-process tab thread
    /// drains into the shell as a `ConsoleLines` error — the
    /// tick drain in `tab_main`, the in-process twin of the
    /// shell's broker drain. The page's policy forbids every
    /// image; the `<img>` fetch is refused before any socket,
    /// and the violation surfaces as `CSP: Refused to load …`
    /// at error level, naming the directive.
    #[tokio::test]
    async fn worker_csp_violation_drains_to_console() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let path = request
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");
                    let body = if path == "/" {
                        "<!doctype html><html><body><span>hi</span><img src=\"/pic\"></body></html>"
                            .to_string()
                    } else {
                        "hello".to_string()
                    };
                    let headers = if path == "/" {
                        "Content-Type: text/html\r\nContent-Security-Policy: img-src 'none'\r\n"
                            .to_string()
                    } else {
                        "Content-Type: image/png\r\n".to_string()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match event_rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::ConsoleLines { lines },
                    ) => {
                        if lines
                            .iter()
                            .any(|(level, message)| level == "error" && message.contains("img-src"))
                        {
                            return;
                        }
                    }
                    crate::EngineMessage::RendererEvent(_, _) => {}
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await;
        assert!(
            found.is_ok(),
            "timed out waiting for the CSP violation console line"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): wait up to `timeout` for a console
    /// line (any level) containing `needle`. Returns true when
    /// seen. Fails the test immediately if a line containing
    /// `forbidden` arrives first — a script that must not have
    /// run logged.
    async fn wait_for_console_line(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        needle: &str,
        forbidden: Option<&str>,
        timeout: Duration,
    ) -> bool {
        let found = tokio::time::timeout(timeout, async {
            loop {
                match rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::ConsoleLines { lines },
                    ) => {
                        for (_, message) in &lines {
                            if let Some(bad) = forbidden
                                && message.contains(bad)
                            {
                                panic!("forbidden console line appeared: {message}");
                            }
                            if message.contains(needle) {
                                return;
                            }
                        }
                    }
                    crate::EngineMessage::RendererEvent(_, _) => {}
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await;
        found.is_ok()
    }

    /// Record 180: collect every console line until `needle`
    /// appears (inclusive) or the timeout expires.
    async fn collect_console_until(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        needle: &str,
        timeout: Duration,
    ) -> Vec<String> {
        let mut out = Vec::new();
        let found = tokio::time::timeout(timeout, async {
            loop {
                match rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::ConsoleLines { lines },
                    ) => {
                        let mut done = false;
                        for (_, message) in lines {
                            done |= message.contains(needle);
                            out.push(message);
                        }
                        if done {
                            return;
                        }
                    }
                    crate::EngineMessage::RendererEvent(_, _) => {}
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await;
        assert!(found.is_ok(), "timed out waiting for {needle}; got {out:?}");
        out
    }

    /// Record 124 (M10 Rec 2): wait up to `timeout` for a
    /// `DidCommit` to `url`. Returns true when it arrives —
    /// used to prove a form submit navigated (or, with
    /// `assert!(!...)`, that it did not).
    async fn wait_for_commit_to(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        url: &str,
        timeout: Duration,
    ) -> bool {
        let found = tokio::time::timeout(timeout, async {
            loop {
                match rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::DidCommit { url: commit, .. },
                    ) => {
                        if commit == url {
                            return;
                        }
                    }
                    crate::EngineMessage::RendererEvent(_, _) => {}
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await;
        found.is_ok()
    }

    /// Record 124 (M10 Rec 2): a `<meta http-equiv=
    /// "Content-Security-Policy">` gates only the content AFTER
    /// it — the script before the meta runs, the script after
    /// it is blocked by the same policy a header would carry.
    #[tokio::test]
    async fn record124_meta_csp_applies_after_the_meta_only() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script>console.log('before-ran');</script><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'\"><script>console.log('after-ran');</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // The before-script ran (and its log arrived) while the
        // after-script never did — the forbidden check fails the
        // test the moment 'after-ran' appears.
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "before-ran",
                Some("after-ran"),
                Duration::from_secs(20)
            )
            .await,
            "timed out waiting for the before-meta script's log"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): a meta CSP blocks an external
    /// script discovered after the meta — the fetch is refused
    /// by the in-process loader gate, the script never runs,
    /// and the refusal surfaces as a CSP console error.
    #[tokio::test]
    async fn record124_meta_csp_blocks_external_script() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'\"><script src=\"/blocked.js\"></script></body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            (
                "/blocked.js".to_string(),
                "text/javascript".to_string(),
                "console.log('ext-ran');".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "CSP: Refused to load",
                Some("ext-ran"),
                Duration::from_secs(20)
            )
            .await,
            "timed out waiting for the CSP refusal console line"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): a `data:` script is refused
    /// under a meta `script-src 'self'` policy — the fetch gate
    /// applies to `data:` scripts too, not just http(s).
    #[tokio::test]
    async fn record124_meta_csp_blocks_data_script() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'self'\"><script src=\"data:text/javascript,console.log('data-ran')\"></script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "CSP: Refused to load",
                Some("data-ran"),
                Duration::from_secs(20)
            )
            .await,
            "timed out waiting for the CSP refusal console line"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): the control for the `data:`
    /// refusal — the same script runs when the meta policy
    /// lists `data:` as a source.
    #[tokio::test]
    async fn record124_meta_csp_allows_data_script_when_listed() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'self' data:\"><script src=\"data:text/javascript,console.log('data-ran')\"></script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(&mut event_rx, "data-ran", None, Duration::from_secs(20)).await,
            "timed out waiting for the data: script's log"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// connect-src fetch proof (M10 Rec 2 follow-through, 2026-12-15): a page whose
    /// `Content-Security-Policy` header says `connect-src
    /// 'none'` has its `fetch()` blocked — the promise rejects,
    /// and the `/api` body never reaches the script. This is
    /// the end-to-end proof that the `connect-src` gate the
    /// `pluto-net` fetch path runs actually governs `fetch()`
    /// from page JS, not just subresource loads at the
    /// scheduler level. The catch distinguishes the reason:
    /// a CSP refusal carries "CSP" in its message, so a
    /// CORS or network failure would log
    /// `fetch-blocked-other` and fail this test instead of
    /// passing for the wrong reason. (Known wart, not fixed
    /// here: the refusal is returned as
    /// `NetError::CorsBlocked`, so the broker log reads
    /// `cors_blocked` for a CSP block.)
    #[tokio::test]
    async fn connect_src_fetch_blocked_by_connect_src_none() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script>fetch('/api').then(r=>r.text()).then(t=>console.log('fetch-ran:'+t)).catch(e=>console.log(e.message.includes('CSP') ? 'fetch-blocked-by-csp' : 'fetch-blocked-other:'+e.message));</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                "Content-Security-Policy: connect-src 'none'\r\n".to_string(),
                page.to_string(),
            ),
            (
                "/api".to_string(),
                "text/plain".to_string(),
                String::new(),
                "api-ok".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "fetch-blocked-by-csp",
                Some("fetch-ran"),
                Duration::from_secs(20)
            )
            .await,
            "timed out waiting for fetch() to be blocked by connect-src 'none'"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// connect-src fetch proof: the control for the `connect-src 'none'`
    /// block — the same `fetch()` succeeds when the policy
    /// lists `'self'` and the target is same-origin.
    #[tokio::test]
    async fn connect_src_fetch_allowed_by_connect_src_self() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script>fetch('/api').then(r=>r.text()).then(t=>console.log('fetch-ran:'+t)).catch(e=>console.log('fetch-blocked:'+e.message));</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                "Content-Security-Policy: connect-src 'self'\r\n".to_string(),
                page.to_string(),
            ),
            (
                "/api".to_string(),
                "text/plain".to_string(),
                String::new(),
                "api-ok".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "fetch-ran:api-ok",
                Some("fetch-blocked"),
                Duration::from_secs(20)
            )
            .await,
            "timed out waiting for fetch() to succeed under connect-src 'self'"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// connect-src fetch proof: the report-only control — a
    /// `Content-Security-Policy-Report-Only: connect-src
    /// 'none'` header must NOT block the fetch, even though
    /// the same policy in enforce mode would.
    #[tokio::test]
    async fn connect_src_fetch_allowed_under_report_only_connect_src() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script>fetch('/api').then(r=>r.text()).then(t=>console.log('fetch-ran:'+t)).catch(e=>console.log('fetch-blocked:'+e.message));</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                "Content-Security-Policy-Report-Only: connect-src 'none'\r\n".to_string(),
                page.to_string(),
            ),
            (
                "/api".to_string(),
                "text/plain".to_string(),
                String::new(),
                "api-ok".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "fetch-ran:api-ok",
                Some("fetch-blocked"),
                Duration::from_secs(20)
            )
            .await,
            "timed out waiting for fetch() to succeed under report-only connect-src 'none'"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): a `Content-Security-Policy:
    /// sandbox` header (no `allow-scripts`) blocks an inline
    /// script — and the control with `sandbox allow-scripts`
    /// lets it run.
    #[tokio::test]
    async fn record124_sandbox_header_blocks_inline_script() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script>console.log('sandbox-ran');</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            "Content-Security-Policy: sandbox\r\n".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: url.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // The page committed, and the script never logged: wait
        // a full window after the commit for the (absent) log.
        assert!(
            wait_for_commit_to(&mut event_rx, &url, Duration::from_secs(20)).await,
            "timed out waiting for the page to commit"
        );
        assert!(
            !wait_for_console_line(&mut event_rx, "sandbox-ran", None, Duration::from_secs(5))
                .await,
            "sandboxed script ran despite the sandbox directive"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): the control — `sandbox
    /// allow-scripts` lets the same inline script run.
    #[tokio::test]
    async fn record124_sandbox_allow_scripts_lets_script_run() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script>console.log('sandbox-ran');</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            "Content-Security-Policy: sandbox allow-scripts\r\n".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(&mut event_rx, "sandbox-ran", None, Duration::from_secs(20))
                .await,
            "timed out waiting for the allowed script's log"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// CSP strict-dynamic record: the YouTube/Bing shape. A
    /// parser-inserted external script with a matching nonce
    /// passes a `'strict-dynamic'` policy (host sources are
    /// ignored there — before this record the nonce never
    /// reached the fetch gate and the script was refused), and
    /// the dynamically inserted child (and grandchild) it
    /// creates inherit trust and run with no nonce of their
    /// own.
    #[tokio::test]
    async fn strict_dynamic_nonce_boot_and_trusted_children_run() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script nonce=\"abc123\" src=\"/boot.js\"></script></body></html>";
        let boot = "console.log('boot-ran'); var s = document.createElement('script'); s.src = '/chunk.js'; document.body.appendChild(s);";
        let chunk = "console.log('chunk-ran'); var s = document.createElement('script'); s.src = '/grandchild.js'; document.body.appendChild(s);";
        let grandchild = "console.log('grandchild-ran');";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                "Content-Security-Policy: script-src https: 'unsafe-inline' 'nonce-abc123' 'strict-dynamic'\r\n".to_string(),
                page.to_string(),
            ),
            (
                "/boot.js".to_string(),
                "text/javascript".to_string(),
                String::new(),
                boot.to_string(),
            ),
            (
                "/chunk.js".to_string(),
                "text/javascript".to_string(),
                String::new(),
                chunk.to_string(),
            ),
            (
                "/grandchild.js".to_string(),
                "text/javascript".to_string(),
                String::new(),
                grandchild.to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // One wait for the end of the chain: grandchild-ran can
        // only appear if the nonce'd boot script ran, its
        // dynamically inserted child ran, and trust propagated
        // again. (Waiting per line would race console batches:
        // lines after the needle in one batch are consumed.)
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "grandchild-ran",
                None,
                Duration::from_secs(20)
            )
            .await,
            "nonce boot / trusted child / grandchild chain did not run"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// CSP strict-dynamic record: wrong-nonce and absent-nonce
    /// parser-inserted external scripts stay refused under
    /// `'strict-dynamic'` (the https: host source is ignored),
    /// and an untrusted inline script cannot insert a child
    /// either — it never runs.
    #[tokio::test]
    async fn strict_dynamic_wrong_or_absent_nonce_blocked() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script nonce=\"wrong\" src=\"/boot.js\"></script><script src=\"/other.js\"></script><script>console.log('inline-ran');</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                "Content-Security-Policy: script-src https: 'unsafe-inline' 'nonce-abc123' 'strict-dynamic'\r\n".to_string(),
                page.to_string(),
            ),
            (
                "/boot.js".to_string(),
                "text/javascript".to_string(),
                String::new(),
                "console.log('boot-ran');".to_string(),
            ),
            (
                "/other.js".to_string(),
                "text/javascript".to_string(),
                String::new(),
                "console.log('other-ran');".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: url.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_commit_to(&mut event_rx, &url, Duration::from_secs(20)).await,
            "timed out waiting for the page to commit"
        );
        for needle in ["boot-ran", "other-ran", "inline-ran"] {
            assert!(
                !wait_for_console_line(&mut event_rx, needle, None, Duration::from_secs(3))
                    .await,
                "{needle} ran despite strict-dynamic refusing it"
            );
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// CSP strict-dynamic record: dynamically inserted scripts
    /// execute at all (they were inert before this record) —
    /// external with a `load` event, and inline — under no CSP.
    #[tokio::test]
    async fn dynamic_scripts_execute_and_fire_load() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script>var s = document.createElement('script'); s.src = '/dyn.js'; s.onload = function() { console.log('dyn-loaded-inline-' + (globalThis.__dynInline ? 'yes' : 'no')); }; document.body.appendChild(s); var t = document.createElement('script'); t.textContent = 'globalThis.__dynInline = 1;'; document.body.appendChild(t);</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                String::new(),
                page.to_string(),
            ),
            (
                "/dyn.js".to_string(),
                "text/javascript".to_string(),
                String::new(),
                "console.log('dyn-ran');".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // One wait for the load event's line: it fires only
        // after the external script executed, and it reports
        // whether the inline dynamic script (executed at the
        // drain, before the fetch landed) ran. (Per-line waits
        // race console batches.)
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "dyn-loaded-inline-yes",
                None,
                Duration::from_secs(20)
            )
            .await,
            "dynamic external/inline script did not run / load did not fire"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 180 script-insertion flags, no CSP:
    /// innerHTML scripts are already-started (inert, even
    /// moved/cloned/src-set); a clone of an unstarted
    /// createElement script executes on insertion while a
    /// clone of a started one does not;
    /// createContextualFragment scripts execute on insertion.
    #[tokio::test]
    async fn record180_script_insertion_flags() {
        let page = r#"<!doctype html><html><head><style>body{margin:0}</style></head><body><div id="host"></div><script>
var host = document.getElementById('host');
host.innerHTML = "<script>console.log('innerhtml-ran')<\/script>";
var inert = host.querySelector('script');
document.body.appendChild(inert);
var inertClone = inert.cloneNode(true);
document.body.appendChild(inertClone);
var fresh = document.createElement('script');
fresh.textContent = "console.log('clone-ran')";
var freshClone = fresh.cloneNode(true);
document.body.appendChild(freshClone);
var startedClone = freshClone.cloneNode(true);
document.body.appendChild(startedClone);
var range = document.createRange();
range.selectNodeContents(document.body);
var frag = range.createContextualFragment("<script>console.log('contextual-ran')<\/script>");
document.body.appendChild(frag);
setTimeout(function(){ console.log('flags-done'); }, 50);
</script></body></html>"#;
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            String::new(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        let lines =
            collect_console_until(&mut event_rx, "flags-done", Duration::from_secs(20)).await;
        let count = |needle: &str| lines.iter().filter(|l| l.contains(needle)).count();
        assert_eq!(count("innerhtml-ran"), 0, "innerHTML script ran: {lines:?}");
        assert_eq!(count("clone-ran"), 1, "clone of unstarted/started: {lines:?}");
        assert_eq!(
            count("contextual-ran"),
            1,
            "contextual fragment script: {lines:?}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 180: document.write during parse is
    /// parser-inserted (runs, nonce-gated under
    /// strict-dynamic); post-parse document.write scripts
    /// execute but do NOT inherit the writer's trust — a
    /// nonce'd one runs, an un-nonced one is refused.
    /// createContextualFragment scripts DO inherit trust.
    #[tokio::test]
    async fn record180_document_write_and_contextual_trust() {
        let page = r#"<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script nonce="abc123">
document.write("<script nonce='abc123'>console.log('write-parse-ran')<\/script>");
document.write("<script>console.log('write-parse-nononce-ran')<\/script>");
var range = document.createRange();
range.selectNodeContents(document.body);
document.body.appendChild(range.createContextualFragment("<script>console.log('contextual-trusted-ran')<\/script>"));
setTimeout(function() {
  document.write("<script nonce='abc123'>console.log('write-post-nonce-ran')<\/script>");
  document.write("<script>console.log('write-post-nononce-ran')<\/script>");
  setTimeout(function(){ console.log('write-done'); }, 500);
  setTimeout(function(){ console.log('write-done2'); }, 900);
}, 50);
</script></body></html>"#;
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            "Content-Security-Policy: script-src 'nonce-abc123' 'strict-dynamic'\r\n"
                .to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        let lines =
            collect_console_until(&mut event_rx, "write-done2", Duration::from_secs(20)).await;
        let count = |needle: &str| lines.iter().filter(|l| l.contains(needle)).count();
        assert_eq!(count("write-parse-ran"), 1, "{lines:?}");
        assert_eq!(count("write-parse-nononce-ran"), 0, "{lines:?}");
        assert_eq!(count("contextual-trusted-ran"), 1, "{lines:?}");
        assert_eq!(count("write-post-nonce-ran"), 1, "{lines:?}");
        assert_eq!(count("write-post-nononce-ran"), 0, "{lines:?}");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): a `sandbox` header without
    /// `allow-forms` blocks `form.submit()` — no navigation to
    /// the form's action arrives within the window.
    #[tokio::test]
    async fn record124_sandbox_blocks_form_submit() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><form id=\"f\" action=\"/submitted\"></form><script>document.getElementById('f').submit();</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                "Content-Security-Policy: sandbox allow-scripts\r\n".to_string(),
                page.to_string(),
            ),
            (
                "/submitted".to_string(),
                "text/html".to_string(),
                String::new(),
                "<!doctype html><html><body><span>done</span></body></html>".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let base = format!("http://127.0.0.1:{}/", addr.port());
        let submitted = format!("http://127.0.0.1:{}/submitted", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: base.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_commit_to(&mut event_rx, &base, Duration::from_secs(20)).await,
            "timed out waiting for the page to commit"
        );
        assert!(
            !wait_for_commit_to(&mut event_rx, &submitted, Duration::from_secs(10)).await,
            "sandboxed form submitted despite the missing allow-forms"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): the control — `sandbox
    /// allow-forms` lets the same `form.submit()` navigate to
    /// the action URL.
    #[tokio::test]
    async fn record124_sandbox_allow_forms_lets_form_submit() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><form id=\"f\" action=\"/submitted\"></form><script>document.getElementById('f').submit();</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                "Content-Security-Policy: sandbox allow-scripts allow-forms\r\n".to_string(),
                page.to_string(),
            ),
            (
                "/submitted".to_string(),
                "text/html".to_string(),
                String::new(),
                "<!doctype html><html><body><span>done</span></body></html>".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes_with_headers(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let base = format!("http://127.0.0.1:{}/", addr.port());
        let submitted = format!("http://127.0.0.1:{}/submitted", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: base,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_commit_to(&mut event_rx, &submitted, Duration::from_secs(20)).await,
            "timed out waiting for the allowed form submit to commit"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): a blocked inline script fires a
    /// `SecurityPolicyViolationEvent` on the document — the
    /// listener (registered by an allowed external script)
    /// receives the blocked URI, the effective directive, and
    /// the disposition.
    #[tokio::test]
    async fn record124_security_policy_violation_event_reaches_page() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'self'\"><script src=\"/listener.js\"></script><script>console.log('blocked-ran');</script></body></html>";
        let listener_js = "document.addEventListener('securitypolicyviolation', function(e) { console.log('VIOLATION:' + e.blockedURI + '|' + e.effectiveDirective + '|' + e.disposition); });";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            (
                "/listener.js".to_string(),
                "text/javascript".to_string(),
                listener_js.to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(
                &mut event_rx,
                "VIOLATION:inline|script-src|enforce",
                Some("blocked-ran"),
                Duration::from_secs(20)
            )
            .await,
            "timed out waiting for the securitypolicyviolation listener's log"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): an inline module is blocked
    /// under a meta `script-src 'none'` policy — modules were
    /// ungated before this round.
    #[tokio::test]
    async fn record124_meta_csp_blocks_inline_module() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'none'\"><script type=\"module\">console.log('module-ran');</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: url.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_commit_to(&mut event_rx, &url, Duration::from_secs(20)).await,
            "timed out waiting for the page to commit"
        );
        assert!(
            !wait_for_console_line(&mut event_rx, "module-ran", None, Duration::from_secs(5)).await,
            "inline module ran despite script-src 'none'"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 124 (M10 Rec 2): the control — the same inline
    /// module runs with no CSP policy in place.
    #[tokio::test]
    async fn record124_inline_module_runs_without_policy() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span>hi</span><script type=\"module\">console.log('module-ran');</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(
            wait_for_console_line(&mut event_rx, "module-ran", None, Duration::from_secs(20)).await,
            "timed out waiting for the inline module's log"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Wait for a `DevToolsChildren` answer for `node`, skipping
    /// every other event (the channel carries display lists,
    /// commits, and heartbeats alongside the inspector answers).
    async fn wait_for_children(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        node: Option<u64>,
    ) -> (u64, Vec<pluto_ipc::DevToolsNodeSummary>) {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::DevToolsChildren {
                            epoch,
                            node: answered,
                            children,
                        },
                    ) if answered == node => return (epoch, children),
                    crate::EngineMessage::RendererEvent(_, _) => continue,
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await
        .expect("children answer arrives in time")
    }

    /// Wait for a `DevToolsNode` answer for `node`, skipping
    /// every other event.
    async fn wait_for_node(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        node: u64,
    ) -> RendererToBrowser {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        event @ RendererToBrowser::DevToolsNode { node: answered, .. },
                    ) if answered == node => return event,
                    crate::EngineMessage::RendererEvent(_, _) => continue,
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await
        .expect("node answer arrives in time")
    }

    /// Wait for a `DevToolsPicked` answer, skipping every other
    /// event.
    async fn wait_for_picked(rx: &mut mpsc::Receiver<crate::EngineMessage>) -> (u64, Option<u64>) {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match rx.next().await.expect("worker emits an event") {
                    crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::DevToolsPicked { epoch, node },
                    ) => return (epoch, node),
                    crate::EngineMessage::RendererEvent(_, _) => continue,
                    other => panic!("expected a RendererEvent, got {other:?}"),
                }
            }
        })
        .await
        .expect("pick answer arrives in time")
    }

    #[tokio::test]
    async fn worker_inspector_lazy_tree_inspect_pick_and_highlight() {
        // Stage 18 (M9 stage 3): the lazy inspector on a real tab
        // thread — root children, expand down to the div, inspect
        // it (computed + box present), pick it by coordinates,
        // highlight it (the next submit carries a `Highlight`
        // item for its border box), clear it (the next submit
        // carries none). A stale-epoch ask answers empty with
        // the current epoch.
        let page = "<!doctype html><html><head><style>body{margin:0} div{width:200px;height:100px;background:#eee}</style></head><body><div id=\"a\">hello</div></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // Commit, then the first display list (the epoch is 1
        // after one navigation).
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
        // Root children: the doctype plus <html>.
        cmd_tx
            .send(BrowserToRenderer::DevToolsDomChildren {
                node: None,
                epoch: 1,
            })
            .expect("worker takes DevToolsDomChildren");
        let (epoch, children) = wait_for_children(&mut event_rx, None).await;
        assert_eq!(epoch, 1);
        let html = children
            .iter()
            .find(|c| c.tag == "html")
            .expect("html among root children")
            .id;
        assert!(
            children
                .iter()
                .find(|c| c.tag == "html")
                .unwrap()
                .has_children
        );
        // Expand <html>: <head> + <body>.
        cmd_tx
            .send(BrowserToRenderer::DevToolsDomChildren {
                node: Some(html),
                epoch: 1,
            })
            .expect("worker takes DevToolsDomChildren");
        let (epoch, children) = wait_for_children(&mut event_rx, Some(html)).await;
        assert_eq!(epoch, 1);
        let body = children
            .iter()
            .find(|c| c.tag == "body")
            .expect("body among html children")
            .id;
        // Expand <body>: the div (plus its text node, which is
        // the div's child, not the body's).
        cmd_tx
            .send(BrowserToRenderer::DevToolsDomChildren {
                node: Some(body),
                epoch: 1,
            })
            .expect("worker takes DevToolsDomChildren");
        let (epoch, children) = wait_for_children(&mut event_rx, Some(body)).await;
        assert_eq!(epoch, 1);
        let div_summary = children
            .iter()
            .find(|c| c.tag == "div")
            .expect("div among body children");
        assert!(div_summary.has_children, "the div holds its text");
        let div = div_summary.id;
        // Expand the div: its text node, with a preview.
        cmd_tx
            .send(BrowserToRenderer::DevToolsDomChildren {
                node: Some(div),
                epoch: 1,
            })
            .expect("worker takes DevToolsDomChildren");
        let (epoch, children) = wait_for_children(&mut event_rx, Some(div)).await;
        assert_eq!(epoch, 1);
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].tag, "#text");
        assert_eq!(children[0].text.as_deref(), Some("hello"));
        // Inspect the div: tag + attributes + computed + box.
        cmd_tx
            .send(BrowserToRenderer::DevToolsInspectNode {
                node: div,
                epoch: 1,
            })
            .expect("worker takes DevToolsInspectNode");
        match wait_for_node(&mut event_rx, div).await {
            RendererToBrowser::DevToolsNode {
                epoch,
                tag,
                attrs,
                computed,
                geometry,
                ..
            } => {
                assert_eq!(epoch, 1);
                assert_eq!(tag, "div");
                assert!(
                    attrs.contains(&("id".to_string(), "a".to_string())),
                    "attrs carry id=a: {attrs:?}"
                );
                assert!(
                    computed.contains(&("display".to_string(), "block".to_string())),
                    "computed has display: {computed:?}"
                );
                assert!(
                    computed.contains(&("width".to_string(), "200px".to_string())),
                    "computed has width: {computed:?}"
                );
                assert!(
                    computed.contains(&("background-color".to_string(), "#eeeeee".to_string())),
                    "computed has background: {computed:?}"
                );
                let b = geometry.expect("the div has a box");
                assert_eq!((b.x, b.y, b.width, b.height), (0.0, 0.0, 200.0, 100.0));
                assert_eq!(b.margin, ["0px", "0px", "0px", "0px"]);
                assert_eq!(b.padding, ["0px", "0px", "0px", "0px"]);
            }
            other => panic!("expected DevToolsNode, got {other:?}"),
        }
        // Pick the div by coordinates: (10, 10) is inside it.
        cmd_tx
            .send(BrowserToRenderer::DevToolsPickNode {
                x: 10.0,
                y: 10.0,
                epoch: 1,
            })
            .expect("worker takes DevToolsPickNode");
        let (epoch, picked) = wait_for_picked(&mut event_rx).await;
        assert_eq!(epoch, 1);
        assert_eq!(picked, Some(div), "the click hits the div");
        // Highlight the div: the next submit carries one
        // `Highlight` item for its border box, last in the list.
        cmd_tx
            .send(BrowserToRenderer::DevToolsHighlight {
                node: Some(div),
                epoch: 1,
            })
            .expect("worker takes DevToolsHighlight");
        let list = wait_for_list(&mut event_rx, Duration::from_secs(20), |list| {
            list.0.iter().any(|i| {
                matches!(
                    i,
                    DisplayItem::Highlight {
                        x,
                        y,
                        width,
                        height,
                        ..
                    } if (*x, *y, *width, *height) == (0.0, 0.0, 200.0, 100.0)
                )
            })
        })
        .await
        .expect("a submit carrying the highlight arrives");
        assert!(
            matches!(list.0.last(), Some(DisplayItem::Highlight { .. })),
            "the highlight is last in the submitted list"
        );
        // Clear it: the next submit carries no highlight.
        cmd_tx
            .send(BrowserToRenderer::DevToolsHighlight {
                node: None,
                epoch: 1,
            })
            .expect("worker takes DevToolsHighlight");
        let list = wait_for_list(&mut event_rx, Duration::from_secs(20), |list| {
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::Highlight { .. }))
        })
        .await
        .expect("a submit without the highlight arrives");
        assert!(
            !list
                .0
                .iter()
                .any(|i| matches!(i, DisplayItem::Highlight { .. })),
            "the highlight is gone after clearing"
        );
        // A stale-epoch ask answers empty with the current epoch.
        cmd_tx
            .send(BrowserToRenderer::DevToolsDomChildren {
                node: Some(div),
                epoch: 0,
            })
            .expect("worker takes DevToolsDomChildren");
        let (epoch, children) = wait_for_children(&mut event_rx, Some(div)).await;
        assert_eq!(epoch, 1, "the answer carries the current epoch");
        assert!(children.is_empty(), "a stale ask gets no data");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    #[tokio::test]
    async fn worker_devtools_override_round_trip() {
        // Stage 19 (M9 stage 4): a live-CSS override on a real
        // tab thread — inspect the <p>, see its author rule
        // with the winning red; set an override to green; the
        // next inspect shows the computed color green and a
        // `DevTools override` matched entry winning; clear it
        // and the author rule wins again. A stale-epoch
        // override is ignored outright.
        let page = "<!doctype html><html><head><style>p{color:#ff0000}</style></head><body><p id=\"x\">hi</p></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::SubmitDisplayList { .. }
        ));
        // Walk the tree to the <p>: root -> html -> body -> p.
        cmd_tx
            .send(BrowserToRenderer::DevToolsDomChildren {
                node: None,
                epoch: 1,
            })
            .expect("worker takes DevToolsDomChildren");
        let (_, children) = wait_for_children(&mut event_rx, None).await;
        let html = children
            .iter()
            .find(|c| c.tag == "html")
            .expect("html among root children")
            .id;
        cmd_tx
            .send(BrowserToRenderer::DevToolsDomChildren {
                node: Some(html),
                epoch: 1,
            })
            .expect("worker takes DevToolsDomChildren");
        let (_, children) = wait_for_children(&mut event_rx, Some(html)).await;
        let body = children
            .iter()
            .find(|c| c.tag == "body")
            .expect("body among html children")
            .id;
        cmd_tx
            .send(BrowserToRenderer::DevToolsDomChildren {
                node: Some(body),
                epoch: 1,
            })
            .expect("worker takes DevToolsDomChildren");
        let (_, children) = wait_for_children(&mut event_rx, Some(body)).await;
        let p = children
            .iter()
            .find(|c| c.tag == "p")
            .expect("p among body children")
            .id;
        // Inspect: the author rule wins red.
        cmd_tx
            .send(BrowserToRenderer::DevToolsInspectNode { node: p, epoch: 1 })
            .expect("worker takes DevToolsInspectNode");
        match wait_for_node(&mut event_rx, p).await {
            RendererToBrowser::DevToolsNode {
                computed, matched, ..
            } => {
                assert!(
                    computed.contains(&("color".to_string(), "#ff0000".to_string())),
                    "computed is red before the override: {computed:?}"
                );
                let author = matched
                    .iter()
                    .find(|r| {
                        r.selector == "p" && r.origin == pluto_ipc::DevToolsRuleOrigin::Author
                    })
                    .expect("the author p rule is retained");
                let color = author
                    .declarations
                    .iter()
                    .find(|d| d.property == "color")
                    .expect("author color decl");
                assert!(color.winning, "author color wins before the override");
            }
            other => panic!("expected DevToolsNode, got {other:?}"),
        }
        // Override to green: computed flips, the DevTools
        // entry wins, the author rule loses.
        cmd_tx
            .send(BrowserToRenderer::DevToolsStyleOverride {
                node: p,
                property: "color".to_string(),
                value: "#00ff00".to_string(),
                enabled: true,
                epoch: 1,
            })
            .expect("worker takes DevToolsStyleOverride");
        cmd_tx
            .send(BrowserToRenderer::DevToolsInspectNode { node: p, epoch: 1 })
            .expect("worker takes DevToolsInspectNode");
        match wait_for_node(&mut event_rx, p).await {
            RendererToBrowser::DevToolsNode {
                computed, matched, ..
            } => {
                assert!(
                    computed.contains(&("color".to_string(), "#00ff00".to_string())),
                    "computed is green after the override: {computed:?}"
                );
                let devtools = matched
                    .iter()
                    .find(|r| r.origin == pluto_ipc::DevToolsRuleOrigin::DevTools)
                    .expect("the DevTools override entry is retained");
                assert_eq!(devtools.selector, "DevTools override");
                let color = devtools
                    .declarations
                    .iter()
                    .find(|d| d.property == "color")
                    .expect("override color decl");
                assert!(color.winning, "the override wins its property");
                let author = matched
                    .iter()
                    .find(|r| {
                        r.selector == "p" && r.origin == pluto_ipc::DevToolsRuleOrigin::Author
                    })
                    .expect("the author p rule is still retained");
                assert!(
                    !author
                        .declarations
                        .iter()
                        .find(|d| d.property == "color")
                        .expect("author color decl")
                        .winning,
                    "the author color loses to the override"
                );
            }
            other => panic!("expected DevToolsNode, got {other:?}"),
        }
        // A stale-epoch override is ignored: the color stays green.
        cmd_tx
            .send(BrowserToRenderer::DevToolsStyleOverride {
                node: p,
                property: "color".to_string(),
                value: "#0000ff".to_string(),
                enabled: true,
                epoch: 0,
            })
            .expect("worker takes DevToolsStyleOverride");
        cmd_tx
            .send(BrowserToRenderer::DevToolsInspectNode { node: p, epoch: 1 })
            .expect("worker takes DevToolsInspectNode");
        match wait_for_node(&mut event_rx, p).await {
            RendererToBrowser::DevToolsNode { computed, .. } => {
                assert!(
                    computed.contains(&("color".to_string(), "#00ff00".to_string())),
                    "a stale-epoch override must not land: {computed:?}"
                );
            }
            other => panic!("expected DevToolsNode, got {other:?}"),
        }
        // Clear the override: the author rule wins red again
        // and the DevTools entry is gone.
        cmd_tx
            .send(BrowserToRenderer::DevToolsStyleOverride {
                node: p,
                property: "color".to_string(),
                value: String::new(),
                enabled: false,
                epoch: 1,
            })
            .expect("worker takes DevToolsStyleOverride");
        cmd_tx
            .send(BrowserToRenderer::DevToolsInspectNode { node: p, epoch: 1 })
            .expect("worker takes DevToolsInspectNode");
        match wait_for_node(&mut event_rx, p).await {
            RendererToBrowser::DevToolsNode {
                computed, matched, ..
            } => {
                assert!(
                    computed.contains(&("color".to_string(), "#ff0000".to_string())),
                    "computed is red again after clearing: {computed:?}"
                );
                assert!(
                    !matched
                        .iter()
                        .any(|r| r.origin == pluto_ipc::DevToolsRuleOrigin::DevTools),
                    "no DevTools entry after clearing: {matched:?}"
                );
                let author = matched
                    .iter()
                    .find(|r| {
                        r.selector == "p" && r.origin == pluto_ipc::DevToolsRuleOrigin::Author
                    })
                    .expect("the author p rule is retained");
                assert!(
                    author
                        .declarations
                        .iter()
                        .find(|d| d.property == "color")
                        .expect("author color decl")
                        .winning,
                    "the author color wins again after clearing"
                );
            }
            other => panic!("expected DevToolsNode, got {other:?}"),
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// M4: navigation cancels pending timers — a 500 ms timer set
    /// by the old page never fires after navigating away.
    #[tokio::test]
    async fn worker_navigation_cancels_pending_timer() {
        let page1 = "<!doctype html><html><head><style>body{margin:0}</style></head><body>            <span id=\"x\">page-one</span>            <script>setTimeout(() => {            document.getElementById('x').textContent = 'done'; }, 6000);</script>            </body></html>";
        let page2 = "<!doctype html><html><head><style>body{margin:0}</style></head><body>            <p>page-two-here</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page1.to_string()),
            (
                "/page2".to_string(),
                "text/html".to_string(),
                page2.to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let page1_url = format!("http://127.0.0.1:{}/", addr.port());
        let page2_url = format!("http://127.0.0.1:{}/page2", addr.port());
        // "page-one" (8).
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, page1_url).await, 8);
        // Navigate away well before the 500 ms timer fires.
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: page2_url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // DidCommit and the first SubmitDisplayList for page2 may
        // arrive in either order — the commit path and the layout
        // path emit on different tasks, so their order on the
        // channel is not a contract. Accept both orders (and skip
        // any stale page1 resubmit on the way); the point of this
        // test is the timer, not the event order.
        let mut saw_commit = false;
        let mut saw_list = false;
        for _ in 0..4 {
            if saw_commit && saw_list {
                break;
            }
            match next_event(&mut event_rx).await {
                RendererToBrowser::DidCommit { .. } => saw_commit = true,
                RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                    let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                    if glyph_count(&list) == 13 {
                        saw_list = true;
                    }
                    // Any other list is a stale page1 resubmit.
                }
                other => panic!("unexpected event after navigating to page2: {other:?}"),
            }
        }
        assert!(
            saw_commit && saw_list,
            "page2 commit + display list both arrive"
        );
        // The old timer never fires: nothing resubmits for 5 s.
        // Its 6 s deadline (measured from registration during the
        // parse, ~2.6 s before this wait starts) falls inside the
        // window, so a live timer would have fired here.
        assert!(
            tokio::time::timeout(Duration::from_millis(5000), next_event(&mut event_rx))
                .await
                .is_err(),
            "cancelled timer fired after navigation"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// M4: a module that top-level-awaits a `fetch()` is driven by
    /// the loop across turns (never through the watchdog-poisoning
    /// `await_promise` path) and settles into the DOM.
    #[tokio::test]
    async fn worker_module_top_level_await_fetch_updates_dom() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body>            <span id=\"m\">pending</span>            <script type=\"module\">const r = await fetch('/data.json');            const d = await r.json();            document.getElementById('m').textContent = d.message;</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            (
                "/data.json".to_string(),
                "application/json".to_string(),
                "{\"message\":\"hello-json\"}".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 7);
        assert!(
            wait_for_glyphs(&mut event_rx, 10, Duration::from_secs(5)).await,
            "module top-level-awaiting fetch did not update the DOM"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// M4: `document.write` from a parser-inserted script lands at
    /// the insertion point.
    #[tokio::test]
    async fn worker_document_write_inserts_at_parse() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body>            <script>document.write('<p>written</p>');</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "written" (7) is in the first display list.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 7);
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// M4: `set_inner_html` parses with scripts inert — the
    /// injected markup renders, the injected script never runs.
    #[tokio::test]
    async fn worker_set_inner_html_keeps_scripts_inert() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body>            <div id=\"box\"></div>            <script>document.getElementById('box').innerHTML =            '<p>safe</p><script>document.getElementById(\"box\").textContent = \"pwned\";<\\/script>';</script>            </body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "safe" (4). If the injected script had run, the text
        // would be "pwned" (5) instead.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 4);
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 10 Rec 6: the permissions round-trip under a
    /// concurrently-built tab. The old fixed temp name let a
    /// tab's shutdown save interleave with a permission-grant
    /// save into one corrupt `permissions.json` (the observed
    /// flake: "trailing characters after JSON value", a grant
    /// read back as Prompt). With a unique temp name per write,
    /// every published profile file parses — even when the tab
    /// and the grant loop save at the same time. The final
    /// content is last-writer-wins, so only parse-validity (never
    /// corruption) is asserted, over several rounds.
    #[tokio::test]
    async fn permissions_round_trip_survives_concurrent_tab_save() {
        let _home = worker_home();
        // A real tab: `TabState::new` reads the security profile,
        // `tab_js()` builds the tab backends, loading permissions.
        let (layout_tx, _layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        state.tab_js();
        let backends = std::sync::Arc::new(state.tab_backends.take().expect("tab backends built"));
        let dir = crate::security::profile_dir().expect("profile dir resolves");
        for round in 0..10 {
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
            let mut handles = Vec::new();
            for w in 0..4 {
                let barrier = std::sync::Arc::clone(&barrier);
                let dir = dir.clone();
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    for i in 0..10 {
                        let origin = pluto_ipc::Origin::from_url(&format!(
                            "https://race{round}-{w}-{i}.example/"
                        ));
                        let mut store = crate::js_host::permissions::load_permissions();
                        store.grant_persistent_storage_at(&origin, std::time::SystemTime::now());
                        crate::js_host::permissions::save_permissions(&mut store);
                        // Every published state must parse: a
                        // corrupt publication is the race.
                        let text = std::fs::read_to_string(
                            dir.join(crate::js_host::permissions::PERMISSIONS_FILE),
                        )
                        .expect("permissions file exists");
                        crate::js_host::storage::parse_json(&text)
                            .expect("published permissions file parses");
                    }
                }));
            }
            // The tab's shutdown save, racing the grants.
            let tab_barrier = std::sync::Arc::clone(&barrier);
            let tab_backends = std::sync::Arc::clone(&backends);
            handles.push(std::thread::spawn(move || {
                tab_barrier.wait();
                for _ in 0..10 {
                    crate::js_host::save_tab_backends(&tab_backends);
                }
            }));
            for h in handles {
                h.join().unwrap();
            }
            let text =
                std::fs::read_to_string(dir.join(crate::js_host::permissions::PERMISSIONS_FILE))
                    .expect("permissions file exists");
            crate::js_host::storage::parse_json(&text)
                .expect("permissions file parses after the round");
        }
    }

    /// Record 107: the sync drain stages a `window.open`
    /// request from the host, and the async drain forwards it
    /// to the shell as `RendererToBrowser::WindowOpen`.
    #[tokio::test]
    async fn record107_drain_forwards_window_open() {
        let _home = worker_home();
        let (layout_tx, _layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(100);
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            events_tx,
            true,
            TabEngineKind::QuickJs,
        );
        let js = state.tab_js();
        js.eval_script(
            "window.open('https://a.example/x', '_blank', 'noopener');",
            "test.js",
        )
        .unwrap();
        js.run_until_idle().unwrap();
        drain_host_requests(&mut state);
        assert_eq!(state.staged_window_opens.len(), 1);
        let req = &state.staged_window_opens[0];
        assert_eq!(req.open_id, 1);
        assert_eq!(req.url, "https://a.example/x");
        assert_eq!(req.target, "_blank");
        assert!(req.noopener);
        assert!(!req.noreferrer);
        let events = state.events.clone();
        drain_host_requests_async(&mut state, &events).await;
        assert!(state.staged_window_opens.is_empty());
        let event = events_rx.recv().await.expect("WindowOpen forwarded");
        match event {
            RendererToBrowser::WindowOpen {
                open_id,
                url,
                target,
                noopener,
                noreferrer,
            } => {
                assert_eq!(open_id, 1);
                assert_eq!(url, "https://a.example/x");
                assert_eq!(target, "_blank");
                assert!(noopener);
                assert!(!noreferrer);
            }
            other => panic!("expected WindowOpen, got {other:?}"),
        }
    }

    /// Record 107: `SetOpener` / `WindowOpened` / `TabClosed`
    /// update the host's opener and closed sets, so a
    /// `WindowProxy` held by this tab reads them live.
    #[tokio::test]
    async fn record107_commands_set_opener_and_resolve_open() {
        let _home = worker_home();
        let (layout_tx, _layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        let (events_tx, _events_rx) = tokio::sync::mpsc::channel(100);
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            events_tx,
            true,
            TabEngineKind::QuickJs,
        );
        let events = state.events.clone();
        assert_eq!(state.host.lock().unwrap().opener_tab_id(), None);
        handle_single_command(
            &mut state,
            &events,
            BrowserToRenderer::SetOpener {
                opener_tab_id: Some(3),
                noopener: false,
            },
        )
        .await;
        assert_eq!(state.host.lock().unwrap().opener_tab_id(), Some(3));
        // A `window.open` from this tab, then the shell's answer.
        let js = state.tab_js();
        js.eval_script("window.open('https://a.example/x', '_blank');", "test.js")
            .unwrap();
        js.run_until_idle().unwrap();
        drain_host_requests(&mut state);
        assert_eq!(state.staged_window_opens.len(), 1);
        handle_single_command(
            &mut state,
            &events,
            BrowserToRenderer::WindowOpened {
                open_id: 1,
                tab_id: 7,
            },
        )
        .await;
        assert!(!state.host.lock().unwrap().is_open_closed(1));
        handle_single_command(
            &mut state,
            &events,
            BrowserToRenderer::TabClosed { tab_id: 7 },
        )
        .await;
        assert!(state.host.lock().unwrap().is_open_closed(1));
    }

    /// Record 107: a `CrossTabMessage` whose target origin
    /// matches this document's origin dispatches a `message`
    /// event on the window; a mismatch drops it silently.
    #[tokio::test]
    async fn record107_cross_tab_message_dispatch_and_origin_check() {
        let _home = worker_home();
        let (layout_tx, _layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        let (events_tx, _events_rx) = tokio::sync::mpsc::channel(100);
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            events_tx,
            true,
            TabEngineKind::QuickJs,
        );
        let events = state.events.clone();
        let js = state.tab_js();
        js.eval_script(
            "globalThis.__got = null; \
             window.addEventListener('message', (e) => { __got = e.data; });",
            "test.js",
        )
        .unwrap();
        js.run_until_idle().unwrap();
        // No document loaded: this tab's origin is "null", so a
        // "null" target origin matches and dispatches.
        handle_single_command(
            &mut state,
            &events,
            BrowserToRenderer::CrossTabMessage {
                source_tab_id: 9,
                data_json: "{\"ping\":1}".to_string(),
                target_origin: "null".to_string(),
                source_origin: "https://other.example".to_string(),
            },
        )
        .await;
        let ping = state
            .tab_js()
            .eval_value("__got.ping")
            .expect("message dispatched");
        assert_eq!(ping, pluto_js::JsValue::Number(1.0));
        // A target origin that is not this tab's drops silently
        // — the listener never sees the second message.
        handle_single_command(
            &mut state,
            &events,
            BrowserToRenderer::CrossTabMessage {
                source_tab_id: 9,
                data_json: "{\"ping\":2}".to_string(),
                target_origin: "https://nope.example".to_string(),
                source_origin: "https://other.example".to_string(),
            },
        )
        .await;
        let ping = state
            .tab_js()
            .eval_value("__got.ping")
            .expect("listener state reads back");
        assert_eq!(ping, pluto_js::JsValue::Number(1.0));
    }

    #[test]
    fn visited_key_strips_fragment() {
        assert_eq!(
            visited_key("https://example.com/a#b"),
            "https://example.com/a"
        );
        assert_eq!(
            visited_key("https://example.com/a"),
            "https://example.com/a"
        );
        assert_eq!(
            visited_key("https://example.com/a#"),
            "https://example.com/a"
        );
        assert_eq!(visited_key("about:blank"), "about:blank");
    }

    /// Stage 10 Rec 8: a fresh tab seeds its `:visited` set from
    /// the persisted history — a restart (a new `TabState`) sees
    /// the previous session's URLs, fragment-stripped, with no
    /// navigation in between. The `WorkerHomeGuard` holds
    /// `TEST_HOME_LOCK` while the tab reads the profile.
    #[tokio::test]
    async fn visited_urls_seeded_from_persisted_history() {
        let _home = worker_home();
        {
            let mut store = crate::history::HistoryStore::load();
            store.record_visit("https://example.com/a");
            store.record_visit("https://example.com/b#frag");
            store.record_title("https://example.com/b#frag", Some("B Page".to_string()));
        }
        let (layout_tx, _layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        let state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        assert!(state.visited_urls.contains("https://example.com/a"));
        // The fragment is stripped on seed, as on commit.
        assert!(state.visited_urls.contains("https://example.com/b"));
        assert!(!state.visited_urls.contains("https://example.com/b#frag"));
        assert_eq!(state.visited_urls.len(), 2);
        // And a tab with no persisted history starts unvisited.
        let _ = std::fs::remove_file(
            crate::security::profile_dir()
                .unwrap()
                .join(crate::history::HISTORY_FILE),
        );
        let (layout_tx, _layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        let fresh = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        assert!(fresh.visited_urls.is_empty());
    }

    #[test]
    fn visited_link_ids_match_resolved_hrefs_only() {
        // Stage 10 Rec 3: the worker-side projection of the
        // committed-URL set onto a document's links — absolute
        // hrefs, root-relative hrefs resolved against the base
        // URL, fragment-stripped keys, and href-less anchors
        // excluded.
        let doc = page::parse_document_with_base(
            "<a href=\"https://example.com/a\">A</a><a href=\"/b\">B</a>\
             <a href=\"https://example.com/c#frag\">C</a><a href=\"https://other.example/d\">D</a>\
             <a>No href</a>",
            "https://example.com/index",
        );
        let mut visited = HashSet::new();
        visited.insert("https://example.com/a".to_string());
        visited.insert("https://example.com/b".to_string());
        // The `#frag` link resolves with its fragment; the key
        // strips it, so it counts as visited.
        visited.insert("https://example.com/c".to_string());
        let ids = visited_link_ids(&doc, &visited);
        assert_eq!(ids.len(), 3, "exactly the three visited links match");
        // Every `<a>` in the document is matched iff its resolved
        // href (fragment-stripped) is in the visited set.
        let dom = doc.dom();
        let mut stack = dom.root().map(|r| vec![r]).unwrap_or_default();
        let mut links = 0;
        while let Some(id) = stack.pop() {
            if dom.tag(id) == Some("a") {
                links += 1;
                let href = page::find_link_href(&doc, id);
                let expect = href
                    .as_ref()
                    .is_some_and(|h| visited.contains(visited_key(h)));
                assert_eq!(
                    ids.contains(&id),
                    expect,
                    "link {href:?} visited-ness must follow the set"
                );
            }
            stack.extend(dom.children(id).iter().rev());
        }
        assert_eq!(links, 5, "all five anchors walked");
        // Empty set: nothing matches.
        assert!(visited_link_ids(&doc, &HashSet::new()).is_empty());
    }

    /// Stage 10 Rec 7: the histogram reports correct nearest-rank
    /// p50/p95 on synthetic durations, per phase, plus the
    /// over-budget count — the numbers the 60 FPS verdict reads.
    #[test]
    fn frame_time_histogram_percentiles_on_synthetic_durations() {
        let mut hist = FrameTimeHistogram::new();
        // Empty: every read is None, never a zero masquerading
        // as a measurement.
        assert_eq!(hist.count(), 0);
        assert_eq!(hist.p50(FramePhase::Total), None);
        assert_eq!(hist.p95(FramePhase::Total), None);
        assert_eq!(hist.max(FramePhase::Total), None);
        assert_eq!(hist.over_budget_ratio(), None);
        // Totals 1..=10 ms; layout is half the total, collect a
        // quarter, submit a flat 0.1 ms — distinct per phase, so
        // a crossed wire between phases fails the test.
        for v in 1..=10 {
            hist.record(FrameSample {
                total_ms: v as f32,
                layout_ms: v as f32 * 0.5,
                collect_ms: v as f32 * 0.25,
                submit_ms: 0.1,
                layout_kind: RelayoutKind::NothingToDo,
            });
        }
        assert_eq!(hist.count(), 10);
        assert_eq!(hist.total_recorded(), 10);
        // Nearest-rank, never averages: p50 of 1..=10 is 5.0
        // (an average would say 5.5).
        assert_eq!(hist.p50(FramePhase::Total), Some(5.0));
        assert_eq!(hist.p95(FramePhase::Total), Some(10.0));
        assert_eq!(hist.max(FramePhase::Total), Some(10.0));
        assert_eq!(hist.p50(FramePhase::Layout), Some(2.5));
        assert_eq!(hist.p95(FramePhase::Layout), Some(5.0));
        assert_eq!(hist.p50(FramePhase::Collect), Some(1.25));
        assert_eq!(hist.p95(FramePhase::Collect), Some(2.5));
        assert_eq!(hist.p50(FramePhase::Submit), Some(0.1));
        assert_eq!(hist.p95(FramePhase::Submit), Some(0.1));
        assert_eq!(hist.over_budget(), 0);
        // One 20 ms frame misses the 16.67 ms budget; the rest do
        // not. Non-finite / negative samples are ignored, not
        // counted.
        hist.record(FrameSample {
            total_ms: 20.0,
            layout_ms: 20.0,
            collect_ms: 0.0,
            submit_ms: 0.0,
            layout_kind: RelayoutKind::NothingToDo,
        });
        hist.record(FrameSample {
            total_ms: f32::NAN,
            layout_ms: 0.0,
            collect_ms: 0.0,
            submit_ms: 0.0,
            layout_kind: RelayoutKind::NothingToDo,
        });
        hist.record(FrameSample {
            total_ms: -1.0,
            layout_ms: 0.0,
            collect_ms: 0.0,
            submit_ms: 0.0,
            layout_kind: RelayoutKind::NothingToDo,
        });
        assert_eq!(hist.count(), 11);
        assert_eq!(hist.total_recorded(), 11);
        assert_eq!(hist.over_budget(), 1);
        assert!((hist.over_budget_ratio().unwrap() - 1.0 / 11.0).abs() < 0.001);
        assert_eq!(hist.max(FramePhase::Total), Some(20.0));
    }

    /// Stage 10 Rec 7: the measurement must not itself become
    /// the bottleneck — the storage is one fixed-size,
    /// pre-allocated ring (no `Vec`, no heap field), `record` is
    /// a single array write, and recording far past capacity
    /// rolls the oldest samples off instead of growing.
    #[test]
    fn frame_time_histogram_is_fixed_size_and_never_grows() {
        assert_eq!(FRAME_TIME_SAMPLES, 240, "four seconds at 60 Hz");
        let mut hist = FrameTimeHistogram::new();
        assert_eq!(hist.capacity(), 240);
        // The whole histogram is the ring plus four counters and
        // seven per-kind counters (Stage 14 Rec 9 adds the
        // `CompositingOnly` kind to Stage 12 Rec 3's six): 240
        // samples × 20 bytes, no heap allocation to grow.
        assert_eq!(
            std::mem::size_of::<FrameTimeHistogram>(),
            FRAME_TIME_SAMPLES * std::mem::size_of::<FrameSample>() + 88
        );
        for v in 0..1000 {
            hist.record(FrameSample {
                total_ms: v as f32,
                layout_ms: 0.0,
                collect_ms: 0.0,
                submit_ms: 0.0,
                layout_kind: RelayoutKind::NothingToDo,
            });
        }
        assert_eq!(hist.count(), 240, "the ring caps at capacity");
        assert_eq!(hist.capacity(), 240, "recording never grows it");
        assert_eq!(hist.total_recorded(), 1000, "the count keeps the truth");
        // Samples 760..=999 remain; nearest-rank p50 is index 119.
        assert_eq!(hist.p50(FramePhase::Total), Some(879.0));
        assert_eq!(hist.max(FramePhase::Total), Some(999.0));
    }

    /// Stage 10 Rec 7: the periodic summary line carries the
    /// verdict numbers (total + per-phase percentiles, the
    /// over-budget share) in one line, and renders with no
    /// samples instead of panicking.
    #[test]
    fn frame_time_histogram_summary_names_phases_and_budget() {
        let empty = FrameTimeHistogram::new();
        let line = empty.summary();
        assert!(line.contains("frames n=0"), "empty summary: {line}");
        assert!(line.contains("total p50=-"), "empty summary: {line}");
        let mut hist = FrameTimeHistogram::new();
        hist.record(FrameSample {
            total_ms: 20.0,
            layout_ms: 12.0,
            collect_ms: 7.0,
            submit_ms: 1.0,
            layout_kind: RelayoutKind::ColdBuild,
        });
        let line = hist.summary();
        assert!(line.contains("frames n=1"), "summary: {line}");
        assert!(line.contains("over_budget=1"), "summary: {line}");
        assert!(line.contains("total p50=20.00"), "summary: {line}");
        assert!(line.contains("layout p50=12.00"), "summary: {line}");
        assert!(line.contains("collect p50=7.00"), "summary: {line}");
        assert!(line.contains("submit p50=1.00"), "summary: {line}");
    }

    /// Stage 12 Rec 3: the histogram counts layout kinds per
    /// frame, and the fallback rate is FullLayout /
    /// (SubtreeLayout + FullLayout) — cold builds excluded, so a
    /// fresh navigation does not read as a fallback. The summary
    /// line carries the counts and the rate, and renders `-` for
    /// the rate when no layout-taking frame exists yet.
    #[test]
    fn frame_time_histogram_layout_kinds_and_fallback_rate() {
        let empty = FrameTimeHistogram::new();
        assert_eq!(empty.fallback_rate(), None);
        assert_eq!(empty.layout_kind_count(RelayoutKind::FullLayout), 0);
        assert!(
            empty.summary().contains("fallback=-"),
            "empty summary: {}",
            empty.summary()
        );
        let mut hist = FrameTimeHistogram::new();
        let sample = |kind: RelayoutKind| FrameSample {
            total_ms: 10.0,
            layout_ms: 5.0,
            collect_ms: 3.0,
            submit_ms: 1.0,
            layout_kind: kind,
        };
        // Two cold builds (first layouts), three subtree layouts,
        // one full fallback, one paint-only, one position-only,
        // one scroll frame (nothing-to-do).
        for _ in 0..2 {
            hist.record(sample(RelayoutKind::ColdBuild));
        }
        for _ in 0..3 {
            hist.record(sample(RelayoutKind::SubtreeLayout));
        }
        hist.record(sample(RelayoutKind::FullLayout));
        hist.record(sample(RelayoutKind::PaintOnly));
        hist.record(sample(RelayoutKind::PositionOnly));
        hist.record(sample(RelayoutKind::NothingToDo));
        assert_eq!(hist.count(), 9);
        assert_eq!(hist.layout_kind_count(RelayoutKind::ColdBuild), 2);
        assert_eq!(hist.layout_kind_count(RelayoutKind::SubtreeLayout), 3);
        assert_eq!(hist.layout_kind_count(RelayoutKind::FullLayout), 1);
        assert_eq!(hist.layout_kind_count(RelayoutKind::PaintOnly), 1);
        assert_eq!(hist.layout_kind_count(RelayoutKind::PositionOnly), 1);
        assert_eq!(hist.layout_kind_count(RelayoutKind::NothingToDo), 1);
        // 1 full out of 1 + 3 layout-taking frames — the cold
        // builds do not count on either side.
        assert!((hist.fallback_rate().unwrap() - 0.25).abs() < 0.001);
        let line = hist.summary();
        assert!(line.contains("cold=2"), "summary: {line}");
        assert!(line.contains("subtree=3"), "summary: {line}");
        assert!(line.contains("full=1"), "summary: {line}");
        assert!(line.contains("fallback=25.0%"), "summary: {line}");
        // Ignored samples (non-finite total) never reach the kind
        // counters either.
        hist.record(FrameSample {
            total_ms: f32::NAN,
            layout_ms: 0.0,
            collect_ms: 0.0,
            submit_ms: 0.0,
            layout_kind: RelayoutKind::FullLayout,
        });
        assert_eq!(hist.layout_kind_count(RelayoutKind::FullLayout), 1);
        assert_eq!(hist.total_recorded(), 9);
    }

    /// Stage 10 Rec 7: the instrumented paths still function —
    /// a real `layout_and_submit` through a live layout actor
    /// submits its display list AND records exactly one frame,
    /// and a scroll re-collect (`apply_scrolls`, the wheel path)
    /// records a second frame with a zero layout phase (scrolls
    /// re-collect without re-laying out). This is the tick path
    /// with measurement enabled, minus the timer itself.
    #[tokio::test]
    async fn frame_time_histogram_records_a_real_submitted_frame() {
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
        let doc = page::parse_document(EXAMPLE_COM);
        let submitted = layout_and_submit(
            &mut state,
            &events_tx,
            Some(doc),
            false,
            std::time::Instant::now(),
        )
        .await;
        assert!(submitted, "the instrumented build still submits");
        let event = tokio::time::timeout(Duration::from_secs(20), events_rx.recv())
            .await
            .expect("a display list arrives in time")
            .expect("events channel stays open");
        assert!(
            matches!(event, RendererToBrowser::SubmitDisplayList { .. }),
            "the frame reaches the shell, got {event:?}"
        );
        assert_eq!(state.frame_times().count(), 1);
        assert_eq!(state.frame_times().total_recorded(), 1);
        // Stage 12 Rec 3: the first layout is a cold build (no
        // retained tree), and the recorded kind says so — not a
        // fallback, so the fallback rate stays undefined.
        assert_eq!(
            state
                .frame_times()
                .layout_kind_count(RelayoutKind::ColdBuild),
            1
        );
        assert_eq!(state.frame_times().fallback_rate(), None);
        let p50 = state
            .frame_times()
            .p50(FramePhase::Total)
            .expect("one recorded frame has a p50");
        assert!(
            p50.is_finite() && p50 > 0.0,
            "p50 total is a real time: {p50}"
        );
        assert!(
            state.frame_times().p50(FramePhase::Layout).is_some(),
            "the layout phase was attributed"
        );
        assert!(
            state.frame_times().summary().contains("frames n=1"),
            "the summary reads the recorded frame"
        );
        // The wheel path: re-collect with no layout phase.
        let scrolled = apply_scrolls(&mut state, &events_tx, vec![]).await;
        assert!(scrolled, "the instrumented scroll still submits");
        assert_eq!(state.frame_times().count(), 2);
        // Stage 12 Rec 3: the scroll frame records NothingToDo
        // (no layout ran), and the summary carries the kinds.
        assert_eq!(
            state
                .frame_times()
                .layout_kind_count(RelayoutKind::NothingToDo),
            1
        );
        assert!(
            state.frame_times().summary().contains("cold=1"),
            "summary: {}",
            state.frame_times().summary()
        );
        assert_eq!(
            state.frame_times().p50(FramePhase::Layout),
            Some(0.0),
            "half the samples are scrolls with zero layout time"
        );
        assert!(
            state.frame_times().p50(FramePhase::Collect).is_some(),
            "the scroll's collect phase was attributed"
        );
    }

    /// M10 Rec 9 (Round 2): the hide-set matcher finds every
    /// element any selector matches, and nothing else.
    #[test]
    fn cosmetic_hidden_nodes_matches_selectors() {
        let dom = pluto_html::parse(
            "<!doctype html><html><body><div class=\"ad-banner\">AD</div>\
             <div class=\"content\">HI</div><div id=\"sponsor\">SP</div></body></html>",
        );
        let selectors = pluto_css::parse_selectors(".ad-banner, #sponsor");
        assert_eq!(selectors.len(), 2);
        let (hidden, styled) =
            cosmetic_matched_nodes(&dom, &selectors, &[], &[], &ElementState::default());
        assert_eq!(hidden.len(), 2);
        assert!(styled.is_empty(), "no :style( rules, no styles");
        let ad = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.attr(id, "class") == Some("ad-banner"))
            .expect("ad div exists");
        let sponsor = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.attr(id, "id") == Some("sponsor"))
            .expect("sponsor div exists");
        assert!(hidden.contains(&ad));
        assert!(hidden.contains(&sponsor));
    }

    /// M10 Rec 9 (Round 2): end to end — a domain-anchored
    /// cosmetic rule hides its element from the submitted display
    /// list (no red rect for the ad), while the unhidden sibling
    /// still paints (its green rect is there). The hide set on
    /// the tab state names exactly the ad node.
    #[tokio::test]
    async fn record145_cosmetic_filter_hides_ad_from_display_list() {
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
        // A user list with one domain-anchored hide rule.
        state.loader.blocker().lock().unwrap().load_list(
            pluto_net::blocker::ListSource::User,
            "example.com##.ad-banner\n",
        );
        let doc = page::parse_document_with_base(
            "<!doctype html><html><head><title>T</title></head><body>\
             <div class=\"ad-banner\" style=\"width:100px;height:50px;background-color:#ff0000\">AD</div>\
             <div class=\"content\" style=\"width:100px;height:50px;background-color:#00ff00\">HI</div>\
             </body></html>",
            "https://example.com/",
        );
        let ad_id = doc
            .dom()
            .all_node_ids()
            .into_iter()
            .find(|&id| doc.dom().attr(id, "class") == Some("ad-banner"))
            .expect("ad div exists");
        // Install the document as the committed one, exactly as
        // `handle_nav_outcome` does — the cosmetic refresh only
        // trusts a document whose epoch matches the navigation.
        state.document = Some(doc.clone());
        state.document_epoch = Some(0);
        let submitted = layout_and_submit(
            &mut state,
            &events_tx,
            Some(doc),
            false,
            std::time::Instant::now(),
        )
        .await;
        assert!(submitted, "the cosmetic build still submits");
        assert_eq!(state.cosmetic_hidden.len(), 1, "only the ad hides");
        assert!(state.cosmetic_hidden.contains(&ad_id));
        let event = tokio::time::timeout(Duration::from_secs(20), events_rx.recv())
            .await
            .expect("a display list arrives in time")
            .expect("events channel stays open");
        let bytes = match event {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => bytes,
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
        assert!(!list.is_empty());
        let mut saw_red = false;
        let mut saw_green = false;
        for item in list.0.iter() {
            if let DisplayItem::FillRect { color, .. } = item {
                // #ff0000 / #00ff00, with float slack.
                if color[0] > 0.9 && color[1] < 0.1 && color[2] < 0.1 {
                    saw_red = true;
                }
                if color[0] < 0.1 && color[1] > 0.9 && color[2] < 0.1 {
                    saw_green = true;
                }
            }
        }
        assert!(!saw_red, "the hidden ad paints no red rect");
        assert!(saw_green, "the unhidden sibling still paints green");
    }

    /// M10 Rec 10 (Round 3): the matcher maps `:upward()` to
    /// the ancestor and `:style(` to the per-node declaration
    /// map — the wrapper hides (not the inner div that
    /// matched), and the styled node carries its declarations.
    #[test]
    fn cosmetic_matched_nodes_upward_and_style() {
        let dom = pluto_html::parse(
            "<!doctype html><html><body><div class=\"wrapper\"><div class=\"inner\">IN</div></div>\
             <div class=\"ad\">AD</div></body></html>",
        );
        let wrapper = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.attr(id, "class") == Some("wrapper"))
            .expect("wrapper exists");
        let inner = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.attr(id, "class") == Some("inner"))
            .expect("inner exists");
        let ad = dom
            .all_node_ids()
            .into_iter()
            .find(|&id| dom.attr(id, "class") == Some("ad"))
            .expect("ad exists");
        let upward_sel = pluto_css::parse_selectors(".inner")
            .into_iter()
            .next()
            .expect("inner selector parses");
        let wrapper_sel = pluto_css::parse_selectors(".wrapper")
            .into_iter()
            .next()
            .expect("wrapper selector parses");
        let ad_sel = pluto_css::parse_selectors(".ad")
            .into_iter()
            .next()
            .expect("ad selector parses");
        let (hidden, styled) = cosmetic_matched_nodes(
            &dom,
            &[],
            &[(upward_sel, UpwardParsed::Matching(wrapper_sel))],
            &[(ad_sel, vec![("color".to_string(), "red".to_string())])],
            &ElementState::default(),
        );
        assert_eq!(hidden.len(), 1, "only the wrapper hides");
        assert!(hidden.contains(&wrapper));
        assert!(!hidden.contains(&inner), "the matched node itself stays");
        assert_eq!(styled.len(), 1);
        assert_eq!(
            styled.get(&ad).expect("ad styled"),
            &vec![("color".to_string(), "red".to_string())]
        );
    }

    /// M10 Rec 10 (Round 3): end to end — a domain-anchored
    /// `:style(` rule restyles its element in the submitted
    /// display list (the ad's inline red background becomes
    /// blue), while the unstyled sibling still paints green.
    /// The per-node declaration map on the tab state names
    /// exactly the ad node.
    #[tokio::test]
    async fn record146_style_rule_restyles_ad_in_display_list() {
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
        // A user list with one domain-anchored `:style(` rule.
        state.loader.blocker().lock().unwrap().load_list(
            pluto_net::blocker::ListSource::User,
            "example.com##.ad-banner:style(background-color: #0000ff)\n",
        );
        let doc = page::parse_document_with_base(
            "<!doctype html><html><head><title>T</title></head><body>\
             <div class=\"ad-banner\" style=\"width:100px;height:50px;background-color:#ff0000\">AD</div>\
             <div class=\"content\" style=\"width:100px;height:50px;background-color:#00ff00\">HI</div>\
             </body></html>",
            "https://example.com/",
        );
        let ad_id = doc
            .dom()
            .all_node_ids()
            .into_iter()
            .find(|&id| doc.dom().attr(id, "class") == Some("ad-banner"))
            .expect("ad div exists");
        state.document = Some(doc.clone());
        state.document_epoch = Some(0);
        let submitted = layout_and_submit(
            &mut state,
            &events_tx,
            Some(doc),
            false,
            std::time::Instant::now(),
        )
        .await;
        assert!(submitted, "the cosmetic build still submits");
        assert_eq!(state.cosmetic_styles.len(), 1, "only the ad restyles");
        assert_eq!(
            state.cosmetic_styles.get(&ad_id).expect("ad styled"),
            &vec![("background-color".to_string(), "#0000ff".to_string())]
        );
        let event = tokio::time::timeout(Duration::from_secs(20), events_rx.recv())
            .await
            .expect("a display list arrives in time")
            .expect("events channel stays open");
        let bytes = match event {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => bytes,
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
        assert!(!list.is_empty());
        let mut saw_red = false;
        let mut saw_blue = false;
        let mut saw_green = false;
        for item in list.0.iter() {
            if let DisplayItem::FillRect { color, .. } = item {
                // #ff0000 / #0000ff / #00ff00, with float slack.
                if color[0] > 0.9 && color[1] < 0.1 && color[2] < 0.1 {
                    saw_red = true;
                }
                if color[0] < 0.1 && color[1] < 0.1 && color[2] > 0.9 {
                    saw_blue = true;
                }
                if color[0] < 0.1 && color[1] > 0.9 && color[2] < 0.1 {
                    saw_green = true;
                }
            }
        }
        assert!(!saw_red, "the restyled ad paints no red rect");
        assert!(saw_blue, "the restyled ad paints blue");
        assert!(saw_green, "the unstyled sibling still paints green");
    }

    /// M10 Rec 10 (Round 3): end to end — a domain-anchored
    /// `:upward(1)` rule hides the matched node's parent from
    /// the submitted display list (no red rect for the wrapper,
    /// and the inner child inside it paints nothing either),
    /// while the hide set on the tab state names the wrapper,
    /// not the inner div.
    #[tokio::test]
    async fn record146_upward_rule_hides_ancestor_from_display_list() {
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
        // A user list with one domain-anchored `:upward()` rule.
        state.loader.blocker().lock().unwrap().load_list(
            pluto_net::blocker::ListSource::User,
            "example.com#?#.inner:upward(1)\n",
        );
        let doc = page::parse_document_with_base(
            "<!doctype html><html><head><title>T</title></head><body>\
             <div class=\"wrapper\" style=\"width:100px;height:50px;background-color:#ff0000\">\
             <div class=\"inner\" style=\"width:100px;height:50px;background-color:#00ff00\">IN</div></div>\
             </body></html>",
            "https://example.com/",
        );
        let wrapper_id = doc
            .dom()
            .all_node_ids()
            .into_iter()
            .find(|&id| doc.dom().attr(id, "class") == Some("wrapper"))
            .expect("wrapper div exists");
        let inner_id = doc
            .dom()
            .all_node_ids()
            .into_iter()
            .find(|&id| doc.dom().attr(id, "class") == Some("inner"))
            .expect("inner div exists");
        state.document = Some(doc.clone());
        state.document_epoch = Some(0);
        let submitted = layout_and_submit(
            &mut state,
            &events_tx,
            Some(doc),
            false,
            std::time::Instant::now(),
        )
        .await;
        assert!(submitted, "the cosmetic build still submits");
        assert_eq!(state.cosmetic_hidden.len(), 1, "only the wrapper hides");
        assert!(state.cosmetic_hidden.contains(&wrapper_id));
        assert!(!state.cosmetic_hidden.contains(&inner_id));
        let event = tokio::time::timeout(Duration::from_secs(20), events_rx.recv())
            .await
            .expect("a display list arrives in time")
            .expect("events channel stays open");
        let bytes = match event {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => bytes,
            other => panic!("expected SubmitDisplayList, got {other:?}"),
        };
        let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
        let mut saw_red = false;
        let mut saw_green = false;
        for item in list.0.iter() {
            if let DisplayItem::FillRect { color, .. } = item {
                if color[0] > 0.9 && color[1] < 0.1 && color[2] < 0.1 {
                    saw_red = true;
                }
                if color[0] < 0.1 && color[1] > 0.9 && color[2] < 0.1 {
                    saw_green = true;
                }
            }
        }
        assert!(!saw_red, "the hidden wrapper paints no red rect");
        assert!(
            !saw_green,
            "the child inside the hidden wrapper paints nothing"
        );
    }

    /// Record 128: a frame tick during a navigation — while the
    /// new document is still parsing and its scripts are running
    /// — must NOT run an incremental layout against the previous
    /// page's retained tree. The host's live Dom is the new
    /// document (shared with the streaming parser via
    /// `parser_created`) while the layout actor's retained tree
    /// is still the old page's; DomIds collide across documents,
    /// so the subtree rebuild mixes the two trees and the debug
    /// incremental==cold tripwire fires (the record-126 WPT
    /// panics: parsing tests whose scripts run long enough for a
    /// tick to interleave before commit). The tick takes the
    /// full-build path until the new document commits.
    #[tokio::test]
    async fn record128_tick_during_navigation_builds_full_not_incremental() {
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let (events_tx, _events_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
        // Page A: committed, three text divs in the body.
        let doc_a = page::parse_document(
            "<!doctype html><html><head><title>A</title></head><body><div>one</div><div>two</div><div>three</div></body></html>",
        );
        state
            .host
            .lock()
            .unwrap()
            .set_dom(std::sync::Arc::new(std::sync::Mutex::new(
                doc_a.dom().clone(),
            )));
        state.host.lock().unwrap().set_document(&doc_a);
        let submitted = layout_and_submit(
            &mut state,
            &events_tx,
            Some(doc_a.clone()),
            false,
            std::time::Instant::now(),
        )
        .await;
        assert!(submitted, "page A lays out and submits");
        state.document = Some(doc_a.clone());
        state.document_epoch = Some(0);
        // Navigation to page B starts: the epoch bumps and the
        // committed epoch clears, exactly as `start_navigation`
        // does — the new document is not committed yet.
        state.nav_epoch = 1;
        state.document_epoch = None;
        // Page B: a different document with the same head shape
        // (so the body DomId collides with A's, as in the real
        // WPT pages) and a single empty `#log` div — the node
        // testharness appends during `setup()`. Mark it dirty,
        // as the script-side append does.
        let doc_b = page::parse_document(
            "<!doctype html><html><head><title>B</title></head><body><div id=\"log\"></div></body></html>",
        );
        let log_id = {
            let dom = doc_b.dom();
            let root = dom.root().expect("B has a root");
            let mut stack = vec![root];
            let mut found = None;
            while let Some(id) = stack.pop() {
                if dom.attr(id, "id") == Some("log") {
                    found = Some(id);
                    break;
                }
                stack.extend(dom.children(id).iter().copied());
            }
            found.expect("B has a #log div")
        };
        state
            .host
            .lock()
            .unwrap()
            .set_dom(std::sync::Arc::new(std::sync::Mutex::new(
                doc_b.dom().clone(),
            )));
        state.host.lock().unwrap().set_document(&doc_b);
        state.host.lock().unwrap().mark_dirty(&[log_id]);
        // The mid-navigation tick: pre-fix this ran the
        // incremental path against page A's tree and the layout
        // thread panicked on the incremental==cold tripwire (the
        // reply was lost, so no frame was recorded). Post-fix it
        // builds fresh — the same tree a cold build of B makes.
        relayout_and_submit(&mut state, &events_tx, std::time::Instant::now()).await;
        assert_eq!(
            state.frame_times().total_recorded(),
            2,
            "the mid-navigation tick records a frame"
        );
        assert_eq!(
            state
                .frame_times()
                .layout_kind_count(RelayoutKind::FullLayout),
            1,
            "the mid-navigation tick takes the full-build path"
        );
        assert_eq!(
            state
                .frame_times()
                .layout_kind_count(RelayoutKind::SubtreeLayout),
            0,
            "no subtree layout runs against the previous page's tree"
        );
    }

    /// Record 109 resume: a drag-select wires into the JS
    /// `Selection` — dragging across the paragraph's text makes
    /// `getSelection().toString()` read the dragged text, and a
    /// plain click after it clears the selection again. The full
    /// path, through a live layout actor: pointer handlers →
    /// layout point→boundary query → `TabJs::
    /// set_selection_from_points`.
    #[tokio::test]
    async fn record109_drag_select_wires_into_js_selection() {
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let (events_tx, _events_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
        let doc = page::parse_document(
            "<!doctype html><html><head><style>body { margin: 0; } p { margin: 0; }</style></head><body><p>Hello world, this is a test.</p></body></html>",
        );
        // The test lays out directly instead of navigating, so the
        // host never learned the document from the parser: point
        // its live Dom (and sheet) at this document, or the
        // restyle-triggered rebuilds during the drag re-lay out an
        // empty Dom and the glyphs vanish mid-drag.
        state
            .host
            .lock()
            .unwrap()
            .set_dom(std::sync::Arc::new(std::sync::Mutex::new(
                doc.dom().clone(),
            )));
        state.host.lock().unwrap().set_document(&doc);
        let submitted = layout_and_submit(
            &mut state,
            &events_tx,
            Some(doc),
            false,
            std::time::Instant::now(),
        )
        .await;
        assert!(submitted, "the document lays out and submits");
        // The realm + host must exist before the drag, so the
        // pointer-up sync has a Selection to write into.
        state.tab_js();
        // Drag across the whole line: the text starts at (0, 0),
        // one 16px line, ~230px wide — (2, 10) is on the `H`,
        // (790, 10) is past the final `.`, so the focus clamps
        // to the end of the text.
        handle_pointer_down(&mut state, &events_tx, 2.0, 10.0, Some(0)).await;
        handle_pointer_move(&mut state, &events_tx, 790.0, 10.0, 1).await;
        handle_pointer_up(&mut state, &events_tx, 790.0, 10.0, Some(0)).await;
        assert!(
            state.text_selection.is_some_and(|s| s.anchor != s.focus),
            "the paint selection survives the drag"
        );
        let selected = state
            .tab_js()
            .eval_to_string("getSelection().toString()")
            .expect("getSelection() evaluates");
        assert_eq!(
            selected, "Hello world, this is a test.",
            "JS selection reads the dragged text, got {selected:?}"
        );
        // A plain click collapses and clears both selections.
        handle_pointer_down(&mut state, &events_tx, 2.0, 10.0, Some(0)).await;
        handle_pointer_up(&mut state, &events_tx, 2.0, 10.0, Some(0)).await;
        let cleared = state
            .tab_js()
            .eval_to_string("getSelection().toString()")
            .expect("getSelection() evaluates after the click");
        assert_eq!(
            cleared, "",
            "a plain click clears the JS selection, got {cleared:?}"
        );
    }

    /// Stage 13 Rec 2/4: typing into a focused `<input>` inserts
    /// the text (painted value glyphs), fires `input` events the
    /// page counts, fires real `keyup` events on release, and
    /// paints a caret bar while the blink is on.
    #[tokio::test]
    async fn worker_typing_inserts_text_and_fires_input_and_keyup() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><input id=\"q\"><span id=\"c\">0</span><span id=\"k\">0</span><script>document.getElementById('q').addEventListener('input', () => { const c = document.getElementById('c'); c.textContent = String(Number(c.textContent) + 1); }); document.getElementById('q').addEventListener('keyup', () => { const k = document.getElementById('k'); k.textContent = String(Number(k.textContent) + 1); });</script></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // Two "0" spans = 2 glyphs.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 2);
        let no_modifiers = pluto_ipc::Modifiers::default();
        // Tab focuses the input; type "hi" (press + release each).
        send_key(&cmd_tx, "Tab", "Tab", no_modifiers);
        send_key(&cmd_tx, "h", "KeyH", no_modifiers);
        send_key_release(&cmd_tx, "h", "KeyH", no_modifiers);
        send_key(&cmd_tx, "i", "KeyI", no_modifiers);
        send_key_release(&cmd_tx, "i", "KeyI", no_modifiers);
        // "hi" (2) + input count "2" (1) + keyup count "2" (1) = 4
        // glyphs, with a caret bar painted (blink just restarted,
        // so it is on).
        let list = wait_for_list(&mut event_rx, Duration::from_secs(5), |list| {
            glyph_count(list) == 4
                && list
                    .0
                    .iter()
                    .any(|item| matches!(item, DisplayItem::Caret { .. }))
        })
        .await
        .expect("typing did not paint 'hi' + counts + caret");
        assert!(
            list.0
                .iter()
                .any(|item| matches!(item, DisplayItem::Caret { .. })),
            "caret bar is painted while focused"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 25 (caret round): typing into a text control puts
    /// the caret at the END of the shaped text — not at the old
    /// left-edge + 7px-per-char guess. On Joel's box the typed
    /// text painted centered (the `<center>` inheritance bug)
    /// with the caret pinned left; the UA fix left-aligns the
    /// text and this test pins the caret to the glyphs: after
    /// "gdfgdggdgg" the caret x sits one advance past the last
    /// glyph, well past the 10 * 7px guess.
    #[tokio::test]
    async fn worker_typing_caret_tracks_shaped_text() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><input id=\"q\"></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // No glyphs on the empty page (the input is empty).
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 0);
        let no_modifiers = pluto_ipc::Modifiers::default();
        // Tab focuses the input; type "gdfgdggdgg" (press + release each).
        send_key(&cmd_tx, "Tab", "Tab", no_modifiers);
        for (key, code) in [
            ("g", "KeyG"),
            ("d", "KeyD"),
            ("f", "KeyF"),
            ("g", "KeyG"),
            ("d", "KeyD"),
            ("g", "KeyG"),
            ("d", "KeyD"),
            ("g", "KeyG"),
            ("g", "KeyG"),
            ("g", "KeyG"),
        ] {
            send_key(&cmd_tx, key, code, no_modifiers);
            send_key_release(&cmd_tx, key, code, no_modifiers);
        }
        // 10 glyphs + a caret bar painted (blink just restarted,
        // so it is on).
        let list = wait_for_list(&mut event_rx, Duration::from_secs(5), |list| {
            glyph_count(list) == 10
                && list
                    .0
                    .iter()
                    .any(|item| matches!(item, DisplayItem::Caret { .. }))
        })
        .await
        .expect("typing did not paint 10 glyphs + caret");
        // Every glyph in the list is the input's value (the page
        // has no other text): the caret must sit one advance past
        // the last glyph — past the left + 2 + 10 * 7 guess by a
        // clear margin, and not wildly past the text.
        let mut xs: Vec<f32> = list
            .0
            .iter()
            .filter_map(|item| match item {
                DisplayItem::Glyphs { glyphs, .. } => Some(glyphs.iter().map(|g| g.x)),
                _ => None,
            })
            .flatten()
            .collect();
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(xs.len(), 10, "one glyph per typed char");
        let caret_x = list
            .0
            .iter()
            .find_map(|item| match item {
                DisplayItem::Caret { x, .. } => Some(*x),
                _ => None,
            })
            .expect("caret bar in the list");
        let last_x = xs[9];
        assert!(
            caret_x > last_x,
            "caret {caret_x} must sit past the last glyph {last_x}"
        );
        assert!(
            caret_x - last_x < 20.0,
            "caret {caret_x} must sit ~one advance past the last glyph {last_x}"
        );
        // The old guess: first glyph x (= box left + 2) + 10 * 7.
        let guess = xs[0] + 10.0 * 7.0;
        assert!(
            caret_x > guess + 5.0,
            "caret {caret_x} must beat the 7px guess {guess}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 13 Rec 6: Enter in a text input submits the form as
    /// a GET navigation through the loader — the query string
    /// carries the entry list and the results page loads.
    #[tokio::test]
    async fn worker_form_submit_get_navigates_with_query() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><form action=\"/search\" method=\"get\"><input id=\"q\" name=\"q\"><button>Go</button></form></body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), page.to_string()),
            (
                "/search?q=pluto".to_string(),
                "text/html".to_string(),
                "<!doctype html><html><head><style>body{margin:0}</style></head><body>FOUND</body></html>".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "Go" = 2 glyphs.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 2);
        let no_modifiers = pluto_ipc::Modifiers::default();
        send_key(&cmd_tx, "Tab", "Tab", no_modifiers);
        for (key, code) in [
            ("p", "KeyP"),
            ("l", "KeyL"),
            ("u", "KeyU"),
            ("t", "KeyT"),
            ("o", "KeyO"),
        ] {
            send_key(&cmd_tx, key, code, no_modifiers);
        }
        // "Go" (2) + "pluto" (5) = 7 glyphs before submit.
        assert!(
            wait_for_glyphs(&mut event_rx, 7, Duration::from_secs(5)).await,
            "typed value did not paint"
        );
        send_key(&cmd_tx, "Enter", "Enter", no_modifiers);
        // The submission navigates: DidCommit, then the results
        // page ("FOUND" = 5 glyphs).
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        match next_event(&mut event_rx).await {
            RendererToBrowser::SubmitDisplayList { bytes, .. } => {
                let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                assert_eq!(glyph_count(&list), 5, "results page paints FOUND");
            }
            other => panic!("expected SubmitDisplayList after submit, got {other:?}"),
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 13 Rec 8: Enter on an empty `required` input does
    /// NOT navigate — validation blocks submission before any
    /// navigation, and the form stays put.
    #[tokio::test]
    async fn worker_form_validation_blocks_empty_required_submit() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><form action=\"/search\" method=\"get\"><input id=\"q\" name=\"q\" required><button>Go</button></form></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 2);
        let no_modifiers = pluto_ipc::Modifiers::default();
        send_key(&cmd_tx, "Tab", "Tab", no_modifiers);
        send_key(&cmd_tx, "Enter", "Enter", no_modifiers);
        assert!(
            no_commit_within(&mut event_rx, Duration::from_millis(500)).await,
            "empty required input must not navigate"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Stage 13 Rec 12b: the bridge watchdog kills a hung renderer.
    /// The child hangs after its handshake (the hang hook, set on
    /// the child only), so it never sends a heartbeat or any event;
    /// with a 2 s watchdog budget the bridge must report a watchdog
    /// crash within a few seconds instead of waiting forever.
    /// Record 111: the budget and the hang hook are passed
    /// explicitly — never via process env. The old code set
    /// `PLUTO_WATCHDOG_SECS=2` and `PLUTO_TEST_RENDERER_HANG=1`
    /// on the test process, and a parallel test's bridge read
    /// the 2 s budget (or its child inherited the hang hook):
    /// the record 94 child probe went 0-for-4 in CI, killed
    /// after 2 s before its child could send anything.
    #[tokio::test]
    async fn bridge_watchdog_kills_hung_renderer() {
        // The child binary: the test executable lives in
        // target/debug/deps, the pluto-browser binary in
        // target/debug. Skip (do not fail) when it was not built
        // — `cargo test --lib` does not build bins.
        let exe = match std::env::current_exe() {
            Ok(path) => path
                .parent()
                .and_then(|deps| deps.parent())
                .map(|debug| debug.join("pluto-browser"))
                .filter(|p| p.exists()),
            Err(_) => None,
        };
        let Some(exe) = exe else {
            eprintln!("[pluto] skipping watchdog test: pluto-browser binary not built");
            return;
        };
        let (cmd_tx, cmd_rx) = pluto_ipc::command_channel();
        let (out_tx, mut out_rx) = mpsc::channel::<crate::EngineMessage>(100);
        let bridge = tokio::spawn(async move {
            run_renderer_bridge(
                77,
                &exe,
                cmd_rx,
                out_tx,
                false,
                Some(Duration::from_secs(2)),
                &[(crate::renderer_process::TEST_HANG_ENV, "1")],
                true,
                TabEngineKind::QuickJs,
            )
            .await
        });
        let crashed = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match out_rx.recv().await {
                    Ok(crate::EngineMessage::RendererEvent(
                        _,
                        RendererToBrowser::RendererCrashed { reason },
                    )) => break reason,
                    Ok(_) => continue,
                    Err(_) => panic!("bridge output closed without a crash report"),
                }
            }
        })
        .await
        .expect("watchdog reports within 20 s");
        assert!(
            crashed.contains("watchdog"),
            "crash reason names the watchdog: {crashed}"
        );
        // Closing the command channel ends the bridge: the hung
        // child is already dead (killed by the watchdog), so this
        // must return promptly, not hang.
        drop(cmd_tx);
        tokio::time::timeout(Duration::from_secs(10), bridge)
            .await
            .expect("bridge exits after the command channel closes")
            .expect("bridge task joins");
    }

    /// Record 94 item 1 — the child-process leg: drive a REAL
    /// renderer child process through `run_renderer_bridge`
    /// with the shell's typed-navigation commands
    /// (`CommitNavigation`), answering document asks from the
    /// route table, and log the full DidCommit/TitleChanged
    /// sequence for Google -> Facebook -> Reload. The
    /// in-process, channel-transport, and multi-tab probes all
    /// pass; the child process + socket transport is the one
    /// leg no probe had ever driven a title through. Skipped
    /// when the pluto-browser binary is not built.
    #[tokio::test]
    async fn record94_title_via_child_process() {
        let exe = match std::env::current_exe() {
            Ok(path) => path
                .parent()
                .and_then(|deps| deps.parent())
                .map(|debug| debug.join("pluto-browser"))
                .filter(|p| p.exists()),
            Err(_) => None,
        };
        let Some(exe) = exe else {
            eprintln!("[pluto] skipping record94 child probe: pluto-browser binary not built");
            return;
        };
        let _home = worker_home();
        let google = "<!doctype html><html><head><title>Google</title></head><body><p>google</p></body></html>";
        let facebook = "<!doctype html><html><head><title>Facebook</title></head><body><p>facebook</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                google.as_bytes().to_vec(),
            ),
            (
                "/fb".to_string(),
                "text/html".to_string(),
                facebook.as_bytes().to_vec(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes.clone()));
        let (cmd_tx, cmd_rx) = pluto_ipc::command_channel();
        let (out_tx, mut out_rx) = mpsc::channel::<crate::EngineMessage>(100);
        let bridge = tokio::spawn(async move {
            // Record 111: the watchdog budget is the production
            // default, passed explicitly — never read from process
            // env, where a parallel test could shrink it (the old
            // code went 0-for-4 in CI on a leaked 2 s budget).
            run_renderer_bridge(
                0,
                &exe,
                cmd_rx,
                out_tx,
                false,
                Some(Duration::from_secs(WATCHDOG_SECS_DEFAULT)),
                &[],
                true,
                TabEngineKind::QuickJs,
            )
            .await
        });
        let nav = |url: String| BrowserToRenderer::CommitNavigation {
            url,
            state_json: None,
            traversal: false,
            scroll: (0.0, 0.0),
            no_referrer: false,
        };
        // Answer document asks from the route table (the
        // broker's job on-box); anything else fails the fetch.
        let answer_tx = cmd_tx.clone();
        let answer_routes = std::sync::Arc::clone(&routes);
        let answer = move |request: &pluto_ipc::ResourceRequest| {
            let path = request
                .url
                .split("://")
                .nth(1)
                .unwrap_or("")
                .split('/')
                .skip(1)
                .collect::<Vec<_>>()
                .join("/");
            let path = format!("/{path}");
            match answer_routes.iter().find(|(p, _, _)| *p == path) {
                Some((_, ct, body)) => {
                    let _ = answer_tx.send(BrowserToRenderer::ResourceEvent(
                        pluto_ipc::ResourceEvent::ResponseHeaders {
                            request_id: request.request_id,
                            status: 200,
                            url: request.url.clone(),
                            headers: vec![("content-type".to_string(), ct.clone())],
                            content_length: Some(body.len() as u64),
                        },
                    ));
                    let _ = answer_tx.send(BrowserToRenderer::ResourceEvent(
                        pluto_ipc::ResourceEvent::BodyChunk {
                            request_id: request.request_id,
                            bytes: body.clone(),
                        },
                    ));
                    let _ = answer_tx.send(BrowserToRenderer::ResourceEvent(
                        pluto_ipc::ResourceEvent::Done {
                            request_id: request.request_id,
                        },
                    ));
                }
                None => {
                    let _ = answer_tx.send(BrowserToRenderer::ResourceEvent(
                        pluto_ipc::ResourceEvent::Error {
                            request_id: request.request_id,
                            code: "not_found".to_string(),
                            reason: "probe has no such route".to_string(),
                        },
                    ));
                }
            }
        };
        let base = format!("http://127.0.0.1:{}", addr.port());
        cmd_tx
            .send(nav(format!("{base}/")))
            .expect("first navigation sends");
        let mut saw_google = false;
        let mut saw_facebook = false;
        let mut saw_google_again = false;
        let mut reloaded = false;
        let mut saw_facebook_after_reload = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while std::time::Instant::now() < deadline {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(5), out_rx.recv()).await;
            let Ok(Ok(crate::EngineMessage::RendererEvent(_, event))) = msg else {
                continue;
            };
            match event {
                RendererToBrowser::DidCommit { url, epoch, .. } => {
                    eprintln!("[probe94-child] DidCommit epoch={epoch} url={url}");
                }
                RendererToBrowser::TitleChanged { title, epoch } => {
                    eprintln!("[probe94-child] TitleChanged epoch={epoch} title={title:?}");
                    if title == "Google" && saw_facebook {
                        saw_google_again = true;
                    }
                    if title == "Google" && !saw_google {
                        saw_google = true;
                        cmd_tx
                            .send(nav(format!("{base}/fb")))
                            .expect("second navigation sends");
                    } else if title == "Facebook" && !saw_facebook {
                        // First Facebook title (epoch 2): send the
                        // Reload now — the reload's own title
                        // (epoch 3) is what ends the probe. (An
                        // earlier draft waited for a second
                        // Facebook title before sending the reload,
                        // which deadlocked: nothing re-titles
                        // Facebook until the reload commits.)
                        saw_facebook = true;
                        reloaded = true;
                        cmd_tx
                            .send(nav(format!("{base}/fb")))
                            .expect("reload sends");
                    } else if title == "Facebook" && epoch > 2 {
                        saw_facebook_after_reload = true;
                        break;
                    }
                }
                RendererToBrowser::RequestResource(request) => {
                    answer(&request);
                }
                RendererToBrowser::RendererCrashed { reason } => {
                    eprintln!("[probe94-child] RendererCrashed reason={reason}");
                    break;
                }
                _ => {}
            }
        }
        eprintln!(
            "[probe94-child] saw_google={saw_google} saw_facebook={saw_facebook} saw_google_again={saw_google_again} reloaded={reloaded} saw_facebook_after_reload={saw_facebook_after_reload}"
        );
        assert!(saw_google, "the child never titled the Google page");
        assert!(saw_facebook, "the child never titled the Facebook page");
        assert!(
            !saw_google_again,
            "Google re-emitted after the Facebook title landed"
        );
        assert!(reloaded, "the Reload commit was never sent");
        assert!(
            saw_facebook_after_reload,
            "the Reload commit never re-titled Facebook"
        );
        let _ = cmd_tx.send(BrowserToRenderer::Shutdown);
        // The bridge only exits when the command channel closes
        // — and the `answer` closure holds a clone of the sender,
        // so it must be dropped too, or the bridge waits forever.
        drop(answer);
        drop(cmd_tx);
        tokio::time::timeout(std::time::Duration::from_secs(10), bridge)
            .await
            .expect("bridge exits after Shutdown")
            .expect("bridge task joins");
    }

    // Stage 3: `@font-face` source choice prefers decodable
    // formats over an earlier WOFF2, local over fetch, and
    // descriptors ride into the layout face input.
    #[test]
    fn font_face_source_preference_and_descriptors() {
        let face = pluto_css::FontFace {
            family: Some("'My Face'".to_string()),
            src: Some(
                "url(a.woff2) format('woff2'), url(a.woff) format('woff')".to_string(),
            ),
            unicode_range: Some("U+0041-005A".to_string()),
            display: None,
            weight: Some("700".to_string()),
            style: Some("italic".to_string()),
        };
        assert!(matches!(
            face.best_source(),
            Some(pluto_css::FontFaceSource::Url { ref url, .. }) if url == "a.woff"
        ));
        let input = web_font_input(&face, None, vec![1, 2, 3]);
        assert_eq!(input.family, "My Face");
        assert_eq!(input.weight, (700, 700));
        assert_eq!(input.style, FontStyle::Italic);
        assert_eq!(input.unicode_range, vec![(0x41, 0x5A)]);
        let local = pluto_css::FontFace {
            src: Some("url(a.ttf), local('Installed')".to_string()),
            ..pluto_css::FontFace::default()
        };
        assert_eq!(
            local.best_source(),
            Some(pluto_css::FontFaceSource::Local("Installed".to_string()))
        );
    }

    #[test]
    fn font_url_resolution() {
        assert_eq!(
            resolve_font_url("https://example.com/css/main.css", "fonts/a.woff2").unwrap(),
            "https://example.com/css/fonts/a.woff2"
        );
        assert_eq!(
            resolve_font_url("https://example.com/css/main.css", "/fonts/a.woff2").unwrap(),
            "https://example.com/fonts/a.woff2"
        );
        assert_eq!(
            resolve_font_url(
                "https://example.com/css/main.css",
                "https://cdn.example.com/a.woff2"
            )
            .unwrap(),
            "https://cdn.example.com/a.woff2"
        );
        assert_eq!(
            resolve_font_url("https://example.com/", "data:font/woff2;base64,AAAA").unwrap(),
            "data:font/woff2;base64,AAAA"
        );
        assert!(resolve_font_url("not a url", "fonts/a.woff2").is_err());
    }

    /// Record 91, Bug A: a classic external script runs before the
    /// inline script that follows it, so the inline script sees the
    /// globals the external script defined. Glyph counts: the `#out`
    /// span paints "dollar-ok" (9 glyphs) when `$` is a function,
    /// "dollar-missing" (14) when it is not, "?" (1) when no script
    /// ran at all.
    #[tokio::test]
    async fn classic_script_defines_dollar_before_inline_runs() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span id=\"out\">?</span><script src=\"/jq.js\"></script><script>document.getElementById('out').textContent = (typeof $ === 'function') ? 'dollar-ok' : 'dollar-missing';</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/jq.js".to_string(),
                "text/javascript".to_string(),
                b"window.$ = function () { return 1; };".to_vec(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let n = load_and_count(&cmd_tx, &mut event_rx, url).await;
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
        assert_eq!(
            n, 9,
            "inline script must see $ defined by the classic script"
        );
    }

    /// Record 91, Bug A: per the HTML spec, a deferred script runs
    /// after parsing, so an inline classic script earlier in the
    /// document does NOT see its globals — "dollar-missing" here is
    /// correct behaviour, not a bug. The microsoft.com `$ is not
    /// defined` errors had a different cause: jQuery 1.9.1 threw
    /// during init (missing `document.createDocumentFragment` and
    /// `Element.attributes`), so `$` was never defined at all — see
    /// the `createDocumentFragment` / `attributes` tests in
    /// pluto-js. This test pins the spec behaviour so a future
    /// "fix" does not break defer semantics to chase it.
    #[tokio::test]
    async fn inline_classic_runs_before_deferred_script_per_spec() {
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span id=\"out\">?</span><script defer src=\"/jq.js\"></script><script>document.getElementById('out').textContent = (typeof $ === 'function') ? 'dollar-ok' : 'dollar-missing';</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/jq.js".to_string(),
                "text/javascript".to_string(),
                b"window.$ = function () { return 1; };".to_vec(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let n = load_and_count(&cmd_tx, &mut event_rx, url).await;
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
        assert_eq!(
            n, 14,
            "inline classic script runs before the deferred script (spec behaviour)"
        );
    }

    /// Record 91, Bug A: a script shaped like jQuery 1.9.1's
    /// support-detection IIFE — `document.createDocumentFragment`
    /// + `appendChild` + `cloneNode(true).cloneNode(true).lastChild`
    /// + the `on*` / `attributes[c].expando` event-bubbling check —
    /// must run to completion so `$` gets defined. Before the fix
    /// this threw "TypeError: not a function" (no
    /// `createDocumentFragment`) and then "cannot read property
    /// 'onsubmit' of undefined" (no `Element.attributes`), so the
    /// inline script saw "dollar-missing". The script is a small
    /// stand-in for the real jQuery file, not a vendored copy.
    #[tokio::test]
    async fn jquery_support_shape_defines_dollar_in_worker() {
        let support_shape = r#"(function () {
            var input = document.createElement("input");
            input.setAttribute("type", "radio");
            input.value = "t";
            input.setAttribute("checked", "t");
            input.setAttribute("name", "t");
            var frag = document.createDocumentFragment();
            frag.appendChild(input);
            var checkClone = frag.cloneNode(true).cloneNode(true).lastChild.checked;
            var div = document.createElement("div");
            for (var f in { submit: true, change: true, focusin: true }) {
                var c = "on" + f;
                div.setAttribute(c, "t");
                var bubbles = c in window || div.attributes[c].expando === false;
            }
            void checkClone;
            void bubbles;
            window.$ = function () { return 1; };
        })();"#;
        let page = "<!doctype html><html><head><style>body{margin:0}</style></head><body><span id=\"out\">?</span><script src=\"/jq.js\"></script><script>document.getElementById('out').textContent = (typeof $ === 'function') ? 'dollar-ok' : 'dollar-missing';</script></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/jq.js".to_string(),
                "text/javascript".to_string(),
                support_shape.as_bytes().to_vec(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let n = load_and_count(&cmd_tx, &mut event_rx, url).await;
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
        assert_eq!(n, 9, "jQuery-shaped support test must run so $ is defined");
    }

    /// Record 92 diagnostic probe (ignored in the gate): drive the
    /// worker with the REAL wikipedia.org bytes captured 2026-12-03
    /// (`~/workspace/pluto-archives/record92/`, or
    /// `$PLUTO_RECORD92_DIR`) and log, per submitted display list,
    /// whether the globe `<img>` (200x183) is present, plus the
    /// title events. Joel reported the globe paints then
    /// disappears on-box; this shows whether it disappears in the
    /// worker too, and at which epoch.
    #[tokio::test]
    #[ignore]
    async fn record92_wikipedia_globe_probe() {
        let dir = std::env::var("PLUTO_RECORD92_DIR")
            .unwrap_or_else(|_| "../../../pluto-archives/record92".to_string());
        let read = |name: &str| {
            std::fs::read(format!("{dir}/{name}"))
                .unwrap_or_else(|e| panic!("record92 probe needs {dir}/{name}: {e}"))
        };
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                read("wikipedia.html"),
            ),
            (
                "/portal/wikipedia.org/assets/img/Wikipedia-logo-v2.png".to_string(),
                "image/png".to_string(),
                read("wiki-logo.png"),
            ),
            (
                "/portal/wikipedia.org/assets/img/Wikipedia-logo-v2@2x.png".to_string(),
                "image/png".to_string(),
                read("wiki-logo2x.png"),
            ),
            (
                "/portal/wikipedia.org/assets/js/index-90ec2e9bbd.js".to_string(),
                "text/javascript".to_string(),
                read("wiki-index.js"),
            ),
            (
                "/portal/wikipedia.org/assets/js/gt-ie9-507b16b6be.js".to_string(),
                "text/javascript".to_string(),
                read("wiki-gt-ie9.js"),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // Record 92 item 1 re-probe: 30 s — the worker is slow
        // in the sandbox (the six donate-badge Connect timeouts
        // eat seconds before the first layout submits).
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut submits = 0;
        while std::time::Instant::now() < deadline {
            let Some(event) = next_renderer_event(&mut event_rx).await else {
                break;
            };
            match event {
                RendererToBrowser::DidCommit { url, epoch, .. } => {
                    eprintln!("[probe] DidCommit epoch={epoch} url={url}");
                }
                RendererToBrowser::TitleChanged { title, epoch } => {
                    eprintln!("[probe] TitleChanged epoch={epoch} title={title:?}");
                }
                RendererToBrowser::SubmitDisplayList { epoch, bytes, .. } => {
                    submits += 1;
                    let list = DisplayList::from_bytes(&bytes).expect("list bytes decode");
                    let globe: Vec<(f32, f32)> = list
                        .0
                        .iter()
                        .filter_map(|i| match i {
                            DisplayItem::Image {
                                x,
                                y,
                                width,
                                height,
                                ..
                            }
                            | DisplayItem::Blob {
                                x,
                                y,
                                width,
                                height,
                                ..
                            } if *width == 200.0 && *height == 183.0 => Some((*x, *y)),
                            _ => None,
                        })
                        .collect();
                    // Every raster item, compact: which images made
                    // the list at all.
                    let mut rasters: Vec<String> = Vec::new();
                    for item in &list.0 {
                        match item {
                            DisplayItem::Image {
                                resource,
                                x,
                                y,
                                width,
                                height,
                            }
                            | DisplayItem::Blob {
                                resource,
                                x,
                                y,
                                width,
                                height,
                            } => {
                                rasters.push(format!(
                                    "{resource:?} x={x:.0} y={y:.0} w={width:.0} h={height:.0}"
                                ));
                            }
                            _ => {}
                        }
                    }
                    // Search-area rects (y 540..720): the input box
                    // and the blue Search button.
                    let mut search_items: Vec<String> = Vec::new();
                    for item in &list.0 {
                        match item {
                            DisplayItem::FillRect {
                                x,
                                y,
                                width,
                                height,
                                color,
                            } if *y >= 540.0 && *y < 720.0 => {
                                search_items.push(format!(
                                    "FillRect x={x:.0} y={y:.0} w={width:.0} h={height:.0} color={color:?}"
                                ));
                            }
                            DisplayItem::RoundedRect {
                                x,
                                y,
                                width,
                                height,
                                ..
                            } if *y >= 540.0 && *y < 720.0 => {
                                search_items.push(format!(
                                    "RoundedRect x={x:.0} y={y:.0} w={width:.0} h={height:.0}"
                                ));
                            }
                            DisplayItem::Image {
                                x,
                                y,
                                width,
                                height,
                                ..
                            }
                            | DisplayItem::Blob {
                                x,
                                y,
                                width,
                                height,
                                ..
                            } if *y >= 540.0 && *y < 720.0 => {
                                search_items.push(format!(
                                    "Image x={x:.0} y={y:.0} w={width:.0} h={height:.0}"
                                ));
                            }
                            _ => {}
                        }
                    }
                    eprintln!(
                        "[probe] submit epoch={epoch} items={} globe={globe:?} rasters={rasters:?}",
                        list.0.len()
                    );
                    for s in search_items {
                        eprintln!("[probe]   search: {s}");
                    }
                }
                RendererToBrowser::ConsoleLines { lines } => {
                    for (level, msg) in lines {
                        eprintln!("[probe] console {level}: {msg}");
                    }
                }
                RendererToBrowser::ResourceReady {
                    resource_id,
                    resource,
                    ..
                } => {
                    // `Resource` has a single variant; match it
                    // directly (a `_` arm here is unreachable).
                    let pluto_paint::Resource::Image { width, height, .. } = &resource;
                    eprintln!("[probe] ResourceReady {resource_id:?} Image {width}x{height}");
                }
                _ => {}
            }
        }
        eprintln!("[probe] total submits: {submits}");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 92 diagnostic probe (ignored in the gate): two plain
    /// address-bar navigations, Google-titled page then
    /// Facebook-titled page, logging every title event with its
    /// epoch. The on-box tab keeps the old title after navigation;
    /// this shows whether the worker even emits the new title for
    /// a plain second navigation.
    #[tokio::test]
    #[ignore]
    async fn record92_title_second_navigation_probe() {
        let google = "<!doctype html><html><head><title>Google</title></head><body><p>google</p></body></html>";
        let facebook = "<!doctype html><html><head><title>Facebook</title></head><body><p>facebook</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                google.as_bytes().to_vec(),
            ),
            (
                "/fb".to_string(),
                "text/html".to_string(),
                facebook.as_bytes().to_vec(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let nav = |url: String| BrowserToRenderer::CommitNavigation {
            url,
            state_json: None,
            traversal: false,
            scroll: (0.0, 0.0),
            no_referrer: false,
        };
        cmd_tx
            .send(nav(format!("http://127.0.0.1:{}/", addr.port())))
            .expect("worker takes the command");
        // Wait for the first page's title.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut first_titled = false;
        while std::time::Instant::now() < deadline && !first_titled {
            match next_renderer_event(&mut event_rx).await {
                Some(RendererToBrowser::TitleChanged { title, epoch }) if title == "Google" => {
                    eprintln!("[probe] first TitleChanged epoch={epoch} title={title:?}");
                    first_titled = true;
                }
                Some(_) => continue,
                None => break,
            }
        }
        assert!(first_titled, "the first page's title arrives");
        cmd_tx
            .send(nav(format!("http://127.0.0.1:{}/fb", addr.port())))
            .expect("worker takes the command");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut saw_facebook = false;
        let mut saw_google_again = false;
        while std::time::Instant::now() < deadline {
            let Some(event) = next_renderer_event(&mut event_rx).await else {
                break;
            };
            match event {
                RendererToBrowser::DidCommit { url, epoch, .. } => {
                    eprintln!("[probe] DidCommit epoch={epoch} url={url}");
                }
                RendererToBrowser::TitleChanged { title, epoch } => {
                    eprintln!("[probe] TitleChanged epoch={epoch} title={title:?}");
                    if title == "Facebook" {
                        saw_facebook = true;
                    }
                    if title == "Google" {
                        saw_google_again = true;
                    }
                }
                RendererToBrowser::SubmitDisplayList { epoch, .. } => {
                    eprintln!("[probe] submit epoch={epoch}");
                }
                _ => {}
            }
            if saw_facebook {
                break;
            }
        }
        eprintln!("[probe] saw_facebook={saw_facebook} saw_google_again={saw_google_again}");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 92 item 1: every fetch pipeline draws request ids
    /// from ONE process-wide counter (`crate::broker::
    /// next_request_id`). Separate per-module counters all
    /// starting at 1 collided — the Wikipedia @2x globe fetch
    /// (images id 3) was cancelled by the gt-ie9.js script fetch
    /// (page id 3). Mint from the broker, the image builder, and
    /// the media builder interleaved: all ids distinct, strictly
    /// increasing.
    #[test]
    fn record92_request_ids_are_unique_across_pipelines() {
        let a = crate::broker::next_request_id();
        let img = crate::images::image_resource_request(
            "http://127.0.0.1/x.png",
            false,
            None,
            "http://127.0.0.1/",
            1,
            1,
        );
        let b = crate::broker::next_request_id();
        let media = media_resource_request(
            "http://127.0.0.1/x.mp4",
            Destination::Video,
            "http://127.0.0.1/",
            1,
            1,
        );
        let c = crate::broker::next_request_id();
        let ids = [a, img.request_id, b, media.request_id, c];
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "ids collide: {ids:?}");
        assert!(
            ids.windows(2).all(|w| w[0] < w[1]),
            "ids strictly increase in mint order: {ids:?}"
        );
    }

    /// Record 92 item 5 — the same navigation with REAL
    /// facebook.com bytes: Google-titled page first, then the
    /// 365KB `facebook-real.html` captured 2026-12-02. The
    /// synthetic probe passes; the real page's title sits at byte
    /// 67,499 and its load is slow enough for load-time ticks to
    /// interleave — log the FULL TitleChanged sequence to see
    /// whether the tab ever re-emits "Google" or an empty title
    /// for the Facebook epoch, and whether "Facebook" is the last
    /// title the worker sends.
    #[tokio::test]
    #[ignore]
    async fn record92_title_real_facebook_probe() {
        let dir = std::env::var("PLUTO_RECORD92_DIR")
            .unwrap_or_else(|_| "../../../pluto-archives/record92".to_string());
        let fb = std::fs::read(format!("{dir}/facebook-real.html"))
            .unwrap_or_else(|e| panic!("record92 probe needs {dir}/facebook-real.html: {e}"));
        let google = "<!doctype html><html><head><title>Google</title></head><body><p>google</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                google.as_bytes().to_vec(),
            ),
            ("/fb".to_string(), "text/html".to_string(), fb),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let nav = |url: String| BrowserToRenderer::CommitNavigation {
            url,
            state_json: None,
            traversal: false,
            scroll: (0.0, 0.0),
            no_referrer: false,
        };
        cmd_tx
            .send(nav(format!("http://127.0.0.1:{}/", addr.port())))
            .expect("worker takes the command");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut first_titled = false;
        while std::time::Instant::now() < deadline && !first_titled {
            match next_renderer_event(&mut event_rx).await {
                Some(RendererToBrowser::TitleChanged { title, epoch }) if title == "Google" => {
                    eprintln!("[probe] first TitleChanged epoch={epoch} title={title:?}");
                    first_titled = true;
                }
                Some(_) => continue,
                None => break,
            }
        }
        assert!(first_titled, "the first page's title arrives");
        cmd_tx
            .send(nav(format!("http://127.0.0.1:{}/fb", addr.port())))
            .expect("worker takes the command");
        // Fixed window: collect the whole title sequence after
        // the Facebook navigation instead of breaking on the
        // first "Facebook" — a stale "Google" or empty title
        // arriving AFTER it is the bug.
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut titles: Vec<(u64, String)> = Vec::new();
        let mut commits: Vec<(u64, String)> = Vec::new();
        while std::time::Instant::now() < deadline {
            let Some(event) = next_renderer_event(&mut event_rx).await else {
                break;
            };
            match event {
                RendererToBrowser::DidCommit { url, epoch, .. } => {
                    eprintln!("[probe] DidCommit epoch={epoch} url={url}");
                    commits.push((epoch, url));
                }
                RendererToBrowser::TitleChanged { title, epoch } => {
                    eprintln!("[probe] TitleChanged epoch={epoch} title={title:?}");
                    titles.push((epoch, title));
                }
                _ => {}
            }
        }
        eprintln!("[probe] commits={commits:?}");
        eprintln!("[probe] titles={titles:?}");
        assert!(
            titles.iter().any(|(_, t)| t == "Facebook"),
            "Facebook title is emitted, got {titles:?}"
        );
        assert_eq!(
            titles.last().map(|(_, t)| t.as_str()),
            Some("Facebook"),
            "the last title the worker sends is Facebook, got {titles:?}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 95 diagnostic probe (ignored in the gate): drive the
    /// real google.com homepage bytes Google serves to Pluto's UA
    /// through the worker and capture what the page throws, what
    /// the search box is, and whether typing + Enter submits it.
    /// The served page is the legacy fallback: no textarea, no
    /// external script bundles, plain `<input name="q">` in
    /// `<form action="/search">` — see
    /// `pluto-archives/round95/google-pluto-ua.html` (89,043 B,
    /// vs 219,416 B for the same URL with a Chrome UA).
    #[tokio::test]
    #[ignore]
    async fn record95_google_fallback_probe() {
        let dir = std::env::var("PLUTO_RECORD95_DIR")
            .unwrap_or_else(|_| "../../../pluto-archives/round95".to_string());
        let google = std::fs::read(format!("{dir}/google-pluto-ua.html"))
            .unwrap_or_else(|e| panic!("record95 probe needs {dir}/google-pluto-ua.html: {e}"));
        let results = "<!doctype html><html><head><title>rust browser - Google Search</title></head><body><p>results</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            ("/".to_string(), "text/html".to_string(), google),
            (
                "/search?q=rust+browser".to_string(),
                "text/html".to_string(),
                results.as_bytes().to_vec(),
            ),
            (
                "/search?q=rust%20browser".to_string(),
                "text/html".to_string(),
                results.as_bytes().to_vec(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let base = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: base,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        // Phase 1: load — collect console lines (JS throws) for
        // 25 s, plus commits / titles / submit counts.
        let deadline = std::time::Instant::now() + Duration::from_secs(25);
        let mut console: Vec<String> = vec![];
        let mut commits = 0;
        let mut submits = 0;
        while std::time::Instant::now() < deadline {
            match next_renderer_event(&mut event_rx).await {
                Some(RendererToBrowser::DidCommit { url, epoch, .. }) => {
                    eprintln!("[probe] DidCommit epoch={epoch} url={url}");
                    commits += 1;
                }
                Some(RendererToBrowser::TitleChanged { title, epoch }) => {
                    eprintln!("[probe] TitleChanged epoch={epoch} title={title:?}");
                }
                Some(RendererToBrowser::SubmitDisplayList { epoch, .. }) => {
                    submits += 1;
                    eprintln!("[probe] submit epoch={epoch}");
                }
                Some(RendererToBrowser::ConsoleLines { lines }) => {
                    for (level, text) in lines {
                        eprintln!("[probe] console {level}: {text}");
                        console.push(text);
                    }
                }
                Some(_) => continue,
                None => break,
            }
        }
        eprintln!(
            "[probe] load phase: commits={commits} submits={submits} console_lines={}",
            console.len()
        );
        // Phase 2: realm diagnostics via the DevTools REPL path.
        let checks = [
            "typeof indexedDB",
            "typeof requestIdleCallback",
            "typeof MutationObserver",
            "typeof ResizeObserver",
            "typeof AbortController",
            "typeof queueMicrotask",
            "document.querySelectorAll('textarea').length",
            "document.querySelectorAll('input[name=q]').length",
            "document.querySelector('input[name=q]') ? document.querySelector('input[name=q]').tagName + '/' + document.querySelector('input[name=q]').type : 'missing'",
            "document.forms.length",
            "document.forms[0] ? document.forms[0].action : 'no form'",
        ];
        for source in checks {
            let result = record95_eval(&cmd_tx, &mut event_rx, &mut console, source).await;
            eprintln!("[probe] eval {source} => {result}");
        }
        // Phase 3: type into the fallback search box and submit.
        // Focus via eval (the box's page coordinates are not known
        // to the probe), then send real Key events and Enter, and
        // watch for a navigation to /search.
        let focused = record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "var q = document.querySelector('input[name=q]'); if (q) { q.focus(); 'focused:' + (document.activeElement === q); } else { 'no q input'; }",
        )
        .await;
        eprintln!("[probe] focus => {focused}");
        // The JS focus() queues a pending-focus request the worker
        // drains on its next tick — wait a second so `state.focused`
        // is set before the keys arrive (typing immediately after
        // the eval would race the drain and prove nothing).
        tokio::time::sleep(Duration::from_secs(1)).await;
        let no_modifiers = pluto_ipc::Modifiers::default();
        for ch in "rust browser".chars() {
            let code = match ch {
                ' ' => "Space".to_string(),
                c => format!("Key{}", c.to_ascii_uppercase()),
            };
            send_key(&cmd_tx, &ch.to_string(), &code, no_modifiers);
            send_key_release(&cmd_tx, &ch.to_string(), &code, no_modifiers);
        }
        let value_mid = record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "var q = document.querySelector('input[name=q]'); q ? q.value : 'no q input'",
        )
        .await;
        eprintln!("[probe] q value after typing (before Enter) => {value_mid:?}");
        send_key(&cmd_tx, "Enter", "Enter", no_modifiers);
        send_key_release(&cmd_tx, "Enter", "Enter", no_modifiers);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut searched = false;
        while std::time::Instant::now() < deadline && !searched {
            match next_renderer_event(&mut event_rx).await {
                Some(RendererToBrowser::DidCommit { url, epoch, .. }) => {
                    eprintln!("[probe] post-type DidCommit epoch={epoch} url={url}");
                    if url.contains("/search?") {
                        searched = true;
                    }
                }
                Some(RendererToBrowser::ConsoleLines { lines }) => {
                    for (level, text) in lines {
                        eprintln!("[probe] console {level}: {text}");
                        console.push(text);
                    }
                }
                Some(_) => continue,
                None => break,
            }
        }
        let value = record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "var q = document.querySelector('input[name=q]'); q ? q.value : 'no q input'",
        )
        .await;
        eprintln!("[probe] q value after typing => {value:?}");
        eprintln!("[probe] search submitted: {searched}");
        eprintln!("[probe] total console lines: {}", console.len());
        for text in &console {
            eprintln!("[probe] console-history: {text}");
        }
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// A local server like `serve_routes`, but recording every
    /// request path in `hits` (Record 103 probe pattern): the
    /// lazy tests assert on the fetch log, not the page.
    async fn serve_with_hits(
        listener: TcpListener,
        routes: std::sync::Arc<Vec<(String, String, Vec<u8>)>>,
        hits: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = std::sync::Arc::clone(&routes);
            let hits = std::sync::Arc::clone(&hits);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                hits.lock().unwrap().push(path.clone());
                let (content_type, body): (String, Vec<u8>) = routes
                    .iter()
                    .find(|(p, _, _)| *p == path)
                    .map(|(_, ct, b)| (ct.clone(), b.clone()))
                    .unwrap_or_else(|| ("text/plain".to_string(), b"not found".to_vec()));
                let status = if body == b"not found" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let mut response = response.into_bytes();
                response.extend_from_slice(&body);
                let _ = stream.write_all(&response).await;
            });
        }
    }

    /// Record 103 diagnostic probe (ignored in the gate): drive a
    /// page with two `loading="lazy"` images through the real
    /// worker and watch the server's hit log — the above-fold
    /// image fetches, the one 5000 px down does not, and after a
    /// navigation that restores scroll 5000 the far image fetches
    /// too. Before this round every image fetched eagerly: the
    /// scanner discovered lazy imgs like any other.
    #[tokio::test]
    #[ignore]
    async fn record103_lazy_images_fetch_only_near_viewport() {
        use image::codecs::png::PngEncoder;
        use image::{ExtendedColorType, ImageEncoder};
        // A 2x2 red PNG for both images (same bytes, different
        // URLs — the store dedups by URL, so each fetches once).
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[255u8, 0, 0, 255].repeat(4),
                2,
                2,
                ExtendedColorType::Rgba8,
            )
            .expect("test PNG encodes");
        let page = "<!doctype html><html><head><title>lazy</title></head><body>\
            <img src=\"/above.png\" loading=\"lazy\" width=\"10\" height=\"10\">\
            <div style=\"height:5000px\"></div>\
            <img src=\"/below.png\" loading=\"lazy\" width=\"10\" height=\"10\">\
            </body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/above.png".to_string(),
                "image/png".to_string(),
                png.clone(),
            ),
            ("/below.png".to_string(), "image/png".to_string(), png),
        ]);
        let hits: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        {
            let routes = std::sync::Arc::clone(&routes);
            let hits = std::sync::Arc::clone(&hits);
            tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        return;
                    };
                    let routes = std::sync::Arc::clone(&routes);
                    let hits = std::sync::Arc::clone(&hits);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        let request = String::from_utf8_lossy(&buf[..n]);
                        let path = request
                            .lines()
                            .next()
                            .unwrap_or("")
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .to_string();
                        hits.lock().unwrap().push(path.clone());
                        let (content_type, body): (String, Vec<u8>) = routes
                            .iter()
                            .find(|(p, _, _)| *p == path)
                            .map(|(_, ct, b)| (ct.clone(), b.clone()))
                            .unwrap_or_else(|| ("text/plain".to_string(), b"not found".to_vec()));
                        let status = if body == b"not found" {
                            "404 Not Found"
                        } else {
                            "200 OK"
                        };
                        let response = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let mut response = response.into_bytes();
                        response.extend_from_slice(&body);
                        let _ = stream.write_all(&response).await;
                    });
                }
            });
        }
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let base = format!("http://127.0.0.1:{}/", addr.port());
        let nav = |scroll: (f32, f32)| BrowserToRenderer::CommitNavigation {
            url: base.clone(),
            state_json: None,
            traversal: false,
            scroll,
            no_referrer: false,
        };
        // Drain events until a deadline so the worker's tick
        // loop keeps running and its event channel never blocks.
        async fn drain(rx: &mut mpsc::Receiver<crate::EngineMessage>, secs: u64) {
            let deadline = std::time::Instant::now() + Duration::from_secs(secs);
            while std::time::Instant::now() < deadline {
                let _ = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
            }
        }
        cmd_tx
            .send(nav((0.0, 0.0)))
            .expect("worker takes the command");
        drain(&mut event_rx, 12).await;
        let hits_now = hits.lock().unwrap().clone();
        eprintln!("[probe] phase 1 hits={hits_now:?}");
        assert!(
            hits_now.iter().any(|p| p == "/above.png"),
            "above-fold lazy image fetches, got {hits_now:?}"
        );
        assert!(
            !hits_now.iter().any(|p| p == "/below.png"),
            "below-fold lazy image must NOT fetch yet, got {hits_now:?}"
        );
        // A fresh navigation restoring scroll 5000 puts the far
        // image in view: the lazy check (backstop cadence) must
        // fetch it now.
        cmd_tx
            .send(nav((0.0, 5000.0)))
            .expect("worker takes the command");
        drain(&mut event_rx, 12).await;
        let hits_now = hits.lock().unwrap().clone();
        eprintln!("[probe] phase 2 hits={hits_now:?}");
        assert!(
            hits_now.iter().any(|p| p == "/below.png"),
            "scrolled-into-view lazy image fetches, got {hits_now:?}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 119: JS-set lazy defers the fetch. Two images
    /// below the fold get `loading="lazy"` from a script — one
    /// via `setAttribute`, one via the `loading` IDL property —
    /// before their `src` is set. Neither fetches until a
    /// navigation scrolls them into view. Before this round the
    /// `src` setter asked the host to fetch at once, ignoring
    /// the lazy mark, so both fetched eagerly.
    #[tokio::test]
    async fn record119_js_set_lazy_defers_fetch_until_scrolled_into_view() {
        use image::codecs::png::PngEncoder;
        use image::{ExtendedColorType, ImageEncoder};
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[255u8, 0, 0, 255].repeat(4),
                2,
                2,
                ExtendedColorType::Rgba8,
            )
            .expect("test PNG encodes");
        let page = "<!doctype html><html><head><title>lazy-js</title></head><body>\
            <div style=\"height:5000px\"></div>\
            <img id=\"a\" width=\"10\" height=\"10\">\
            <img id=\"b\" width=\"10\" height=\"10\">\
            <script>\
              var a = document.getElementById('a'); \
              a.setAttribute('loading', 'lazy'); \
              a.src = '/a.png'; \
              var b = document.getElementById('b'); \
              b.loading = 'lazy'; \
              b.src = '/b.png'; \
            </script>\
            </body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            ("/a.png".to_string(), "image/png".to_string(), png.clone()),
            ("/b.png".to_string(), "image/png".to_string(), png),
        ]);
        let hits: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_with_hits(listener, routes, hits.clone()));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let base = format!("http://127.0.0.1:{}/", addr.port());
        let nav = |scroll: (f32, f32)| BrowserToRenderer::CommitNavigation {
            url: base.clone(),
            state_json: None,
            traversal: false,
            scroll,
            no_referrer: false,
        };
        async fn drain(rx: &mut mpsc::Receiver<crate::EngineMessage>, secs: u64) {
            let deadline = std::time::Instant::now() + Duration::from_secs(secs);
            while std::time::Instant::now() < deadline {
                let _ = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
            }
        }
        cmd_tx
            .send(nav((0.0, 0.0)))
            .expect("worker takes the command");
        drain(&mut event_rx, 10).await;
        let hits_now = hits.lock().unwrap().clone();
        eprintln!("[probe] phase 1 hits={hits_now:?}");
        assert!(
            !hits_now.iter().any(|p| p == "/a.png"),
            "JS-setAttribute lazy image must NOT fetch below the fold, got {hits_now:?}"
        );
        assert!(
            !hits_now.iter().any(|p| p == "/b.png"),
            "JS .loading lazy image must NOT fetch below the fold, got {hits_now:?}"
        );
        // A fresh navigation restoring scroll 5000 puts both
        // images in view: the lazy sweep must fetch them now.
        cmd_tx
            .send(nav((0.0, 5000.0)))
            .expect("worker takes the command");
        drain(&mut event_rx, 10).await;
        let hits_now = hits.lock().unwrap().clone();
        eprintln!("[probe] phase 2 hits={hits_now:?}");
        assert!(
            hits_now.iter().any(|p| p == "/a.png"),
            "scrolled-into-view setAttribute lazy image fetches, got {hits_now:?}"
        );
        assert!(
            hits_now.iter().any(|p| p == "/b.png"),
            "scrolled-into-view .loading lazy image fetches, got {hits_now:?}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 119: a lazy image inside a nested scroll container
    /// waits for the container's scroll. The container sits in
    /// the page viewport, but the image is 1000px down inside
    /// the container's scrolled content — outside the
    /// container's visible 200px. It must not fetch until the
    /// container itself scrolls it into view (via `scrollTop`).
    /// Before this round the sweep only checked the page
    /// viewport, so the image fetched at once.
    #[tokio::test]
    async fn record119_lazy_image_in_nested_container_waits_for_container_scroll() {
        use image::codecs::png::PngEncoder;
        use image::{ExtendedColorType, ImageEncoder};
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[255u8, 0, 0, 255].repeat(4),
                2,
                2,
                ExtendedColorType::Rgba8,
            )
            .expect("test PNG encodes");
        let page = "<!doctype html><html><head><title>lazy-nested</title></head><body>\
            <div id=\"c\" style=\"height:200px;overflow:auto\">\
            <div style=\"height:1000px\"></div>\
            <img src=\"/in.png\" loading=\"lazy\" width=\"10\" height=\"10\">\
            </div></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            ("/in.png".to_string(), "image/png".to_string(), png),
        ]);
        let hits: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_with_hits(listener, routes, hits.clone()));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let base = format!("http://127.0.0.1:{}/", addr.port());
        async fn drain(rx: &mut mpsc::Receiver<crate::EngineMessage>, secs: u64) {
            let deadline = std::time::Instant::now() + Duration::from_secs(secs);
            while std::time::Instant::now() < deadline {
                let _ = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
            }
        }
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: base.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        drain(&mut event_rx, 10).await;
        let hits_now = hits.lock().unwrap().clone();
        eprintln!("[probe] phase 1 hits={hits_now:?}");
        assert!(
            !hits_now.iter().any(|p| p == "/in.png"),
            "lazy image hidden inside its scroll container must NOT fetch, got {hits_now:?}"
        );
        // Scroll the container itself so the image enters the
        // container's visible area (clamped to the max 810).
        let mut console = Vec::new();
        let result = record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "document.getElementById('c').scrollTop = 1000; 'scrolled:' + document.getElementById('c').scrollTop",
        )
        .await;
        eprintln!("[probe] container scroll eval => {result}");
        drain(&mut event_rx, 10).await;
        let hits_now = hits.lock().unwrap().clone();
        eprintln!("[probe] phase 2 hits={hits_now:?}");
        assert!(
            hits_now.iter().any(|p| p == "/in.png"),
            "lazy image scrolled into view inside its container fetches, got {hits_now:?}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 123: a `url()` inside an external stylesheet resolves
    /// against the SHEET's URL through the real fetch path — the
    /// background image is fetched from the sheet's directory, not
    /// the document's. The inline `<style>` url on the same page
    /// still resolves against the document base. A second
    /// navigation to a page with `<base href>` keeps the external
    /// sheet sheet-relative while the inline url follows the base.
    /// Before this round the external url resolved against the
    /// document base, so the fetch hit `/images/bg.png`.
    #[tokio::test]
    async fn record123_external_stylesheet_url_resolves_against_sheet_url() {
        use image::codecs::png::PngEncoder;
        use image::{ExtendedColorType, ImageEncoder};
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(
                &[255u8, 0, 0, 255].repeat(4),
                2,
                2,
                ExtendedColorType::Rgba8,
            )
            .expect("test PNG encodes");
        let page = "<!doctype html><html><head><title>sheet-urls</title>\
            <link rel=\"stylesheet\" href=\"/css/main.css\">\
            <style>div.inline { background-image: url(inline-bg.png); }</style>\
            </head><body>\
            <div class=\"ext\" style=\"width:10px;height:10px\"></div>\
            <div class=\"inline\" style=\"width:10px;height:10px\"></div>\
            </body></html>";
        let based = "<!doctype html><html><head><title>sheet-urls-based</title>\
            <base href=\"/other/\">\
            <link rel=\"stylesheet\" href=\"/css/main.css\">\
            <style>div.inline { background-image: url(inline-bg.png); }</style>\
            </head><body>\
            <div class=\"ext\" style=\"width:10px;height:10px\"></div>\
            <div class=\"inline\" style=\"width:10px;height:10px\"></div>\
            </body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/based".to_string(),
                "text/html".to_string(),
                based.as_bytes().to_vec(),
            ),
            (
                "/css/main.css".to_string(),
                "text/css".to_string(),
                b"div.ext { background-image: url(images/bg.png); }".to_vec(),
            ),
            (
                "/css/images/bg.png".to_string(),
                "image/png".to_string(),
                png.clone(),
            ),
            (
                "/images/bg.png".to_string(),
                "image/png".to_string(),
                png.clone(),
            ),
            (
                "/inline-bg.png".to_string(),
                "image/png".to_string(),
                png.clone(),
            ),
            (
                "/css/inline-bg.png".to_string(),
                "image/png".to_string(),
                png.clone(),
            ),
            (
                "/other/inline-bg.png".to_string(),
                "image/png".to_string(),
                png,
            ),
        ]);
        let hits: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_with_hits(listener, routes, hits.clone()));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let base = format!("http://127.0.0.1:{}/", addr.port());
        async fn drain(rx: &mut mpsc::Receiver<crate::EngineMessage>, secs: u64) {
            let deadline = std::time::Instant::now() + Duration::from_secs(secs);
            while std::time::Instant::now() < deadline {
                let _ = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
            }
        }
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: base.clone(),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        drain(&mut event_rx, 10).await;
        let hits_now = hits.lock().unwrap().clone();
        eprintln!("[probe] phase 1 hits={hits_now:?}");
        assert!(
            hits_now.iter().any(|p| p == "/css/main.css"),
            "external sheet itself fetches, got {hits_now:?}"
        );
        assert!(
            hits_now.iter().any(|p| p == "/css/images/bg.png"),
            "external sheet url resolves against the sheet's directory, got {hits_now:?}"
        );
        assert!(
            !hits_now.iter().any(|p| p == "/images/bg.png"),
            "the pre-123 document-relative fetch must not happen, got {hits_now:?}"
        );
        assert!(
            hits_now.iter().any(|p| p == "/inline-bg.png"),
            "inline style url resolves against the document base, got {hits_now:?}"
        );
        assert!(
            !hits_now.iter().any(|p| p == "/css/inline-bg.png"),
            "inline url must not follow the sheet's directory, got {hits_now:?}"
        );
        // Second navigation: a `<base href>` moves the inline url
        // but must not move the external sheet's url.
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url: format!("{base}based"),
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        drain(&mut event_rx, 10).await;
        let hits_now = hits.lock().unwrap().clone();
        eprintln!("[probe] phase 2 hits={hits_now:?}");
        assert!(
            hits_now.iter().any(|p| p == "/other/inline-bg.png"),
            "inline url follows the <base href>, got {hits_now:?}"
        );
        assert!(
            !hits_now.iter().any(|p| p == "/other/images/bg.png"),
            "external sheet url must not follow the <base href>, got {hits_now:?}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 100: `<meta http-equiv="refresh">` — a page
    /// carrying `content="0; url=/target"` reports the refresh in
    /// its `DidCommit` (delay 0, URL resolved against the page),
    /// and a page without one reports `None`. Before this round
    /// the worker never looked for the meta at all, so the
    /// redirect never happened — pages like Google's JS-disabled
    /// retry page sat on a dead "click here" link forever.
    #[tokio::test]
    async fn record100_worker_reports_meta_refresh_in_did_commit() {
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                "<!doctype html><html><head><meta http-equiv=\"refresh\" content=\"0; url=/target\"><title>go</title></head><body><p>redirecting</p></body></html>"
                    .to_string(),
            ),
            (
                "/target".to_string(),
                "text/html".to_string(),
                "<!doctype html><html><head><title>target</title></head><body><p>target page</p></body></html>"
                    .to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let base = format!("http://127.0.0.1:{}", addr.port());
        let nav = |url: &str| {
            cmd_tx
                .send(BrowserToRenderer::CommitNavigation {
                    url: url.to_string(),
                    state_json: None,
                    traversal: false,
                    scroll: (0.0, 0.0),
                    no_referrer: false,
                })
                .expect("worker takes the command");
        };
        // Next DidCommit's refresh, consuming any display list or
        // other event in between.
        let next_meta = async |rx: &mut mpsc::Receiver<crate::EngineMessage>| {
            loop {
                match next_event(rx).await {
                    RendererToBrowser::DidCommit { meta_refresh, .. } => break meta_refresh,
                    _ => continue,
                }
            }
        };
        nav(&format!("{base}/"));
        assert_eq!(
            next_meta(&mut event_rx).await,
            Some((0, format!("{base}/target"))),
            "the refresh meta must ride on the commit"
        );
        nav(&format!("{base}/target"));
        assert_eq!(
            next_meta(&mut event_rx).await,
            None,
            "a page with no refresh meta reports none"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    // Record 151 (display-list flood): a 2-frame GIF, 10 ms per
    // frame, looping forever — the exact shape of Joel's
    // google.com flood (8,133 submits of one 60,290-byte list
    // in /tmp/pluto.log, the active epoch stuck at 46 while
    // pending raced to 8135). 4x4 red / blue frames, generated
    // with PIL; the delay bytes are the two `1, 0` pairs in the
    // graphic control extensions.
    const ANIM_GIF_2FRAME: &[u8] = &[
        71, 73, 70, 56, 57, 97, 4, 0, 4, 0, 129, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 33,
        255, 11, 78, 69, 84, 83, 67, 65, 80, 69, 50, 46, 48, 3, 1, 0, 0, 0, 33, 249, 4, 0, 1, 0, 0,
        0, 44, 0, 0, 0, 0, 4, 0, 4, 0, 0, 8, 9, 0, 1, 8, 28, 72, 176, 32, 128, 128, 0, 33, 249, 4,
        1, 1, 0, 1, 0, 44, 0, 0, 0, 0, 4, 0, 4, 0, 129, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 9,
        0, 1, 8, 28, 72, 176, 32, 128, 128, 0, 59,
    ];

    /// Like [`serve_routes`], but bodies are raw bytes — the
    /// animated-GIF fixture is not valid UTF-8, so it cannot
    /// ride the `String` routes.
    async fn serve_bytes(
        listener: TcpListener,
        routes: std::sync::Arc<Vec<(String, String, Vec<u8>)>>,
    ) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = std::sync::Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]);
                let path = request
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_string();
                let (content_type, body) = routes
                    .iter()
                    .find(|(p, _, _)| *p == path)
                    .map(|(_, ct, b)| (ct.clone(), b.clone()))
                    .unwrap_or_else(|| ("text/plain".to_string(), b"not found".to_vec()));
                let status = if body == b"not found" {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    }

    /// Record 152: wait (event-driven, generous deadline) until
    /// at least `want` `ResourceReady` frames have arrived.
    /// Returns how many actually arrived. Replaces fixed sleeps
    /// that assumed a fast machine: on CI the worker may take
    /// far longer than 700 ms to start flowing, and a fixed
    /// window then counts too few frames.
    async fn wait_for_resources(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        want: usize,
        deadline: Duration,
    ) -> usize {
        let end = tokio::time::Instant::now() + deadline;
        let mut resources = 0;
        while resources < want {
            let remaining = end.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, rx.next()).await {
                Ok(Some(crate::EngineMessage::RendererEvent(
                    _,
                    RendererToBrowser::ResourceReady { .. },
                ))) => resources += 1,
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        resources
    }

    /// Record 152: drain until no display list and no
    /// `ResourceReady` has arrived for `quiet` continuously,
    /// bounded by `deadline` overall. Returns
    /// `(submits, resources, went_quiet)`. This is the
    /// event-driven replacement for "sleep 300 ms and assume
    /// the hide landed": `SetTabVisible` has no acknowledgement,
    /// so on a slow machine frames produced before the worker
    /// processed the hide were still arriving when the old
    /// fixed flush expired, and the counting window then
    /// blamed the hidden tab for them (CI run #121). If the
    /// tab never goes quiet, `went_quiet` is false and the
    /// counts say how much it kept sending — a real bug
    /// still fails, just with evidence.
    async fn drain_until_quiet(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        quiet: Duration,
        deadline: Duration,
    ) -> (usize, usize, bool) {
        let end = tokio::time::Instant::now() + deadline;
        let mut submits = 0;
        let mut resources = 0;
        // Only frame events reset the quiet clock — heartbeats
        // and progress must not keep a stopped tab "loud".
        let mut last_frame = tokio::time::Instant::now();
        loop {
            let now = tokio::time::Instant::now();
            if now >= end {
                return (submits, resources, false);
            }
            let quiet_left = quiet.saturating_sub(now.duration_since(last_frame));
            if quiet_left.is_zero() {
                return (submits, resources, true);
            }
            let wait = quiet_left.min(end.duration_since(now));
            match tokio::time::timeout(wait, rx.next()).await {
                Err(_) => continue,
                Ok(Some(crate::EngineMessage::RendererEvent(_, event))) => match event {
                    RendererToBrowser::SubmitDisplayList { .. } => {
                        submits += 1;
                        last_frame = tokio::time::Instant::now();
                    }
                    RendererToBrowser::ResourceReady { .. } => {
                        resources += 1;
                        last_frame = tokio::time::Instant::now();
                    }
                    _ => {}
                },
                Ok(_) => return (submits, resources, false),
            }
        }
    }

    /// Drain raw worker events for `duration`, counting display
    /// lists and `ResourceReady` frames (the GIF's fresh pixels).
    /// Everything else (heartbeats, titles, progress) is ignored.
    async fn count_frames(
        rx: &mut mpsc::Receiver<crate::EngineMessage>,
        duration: Duration,
    ) -> (usize, usize) {
        let deadline = tokio::time::Instant::now() + duration;
        let mut submits = 0;
        let mut resources = 0;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, rx.next()).await {
                Ok(Some(crate::EngineMessage::RendererEvent(_, event))) => match event {
                    RendererToBrowser::SubmitDisplayList { .. } => submits += 1,
                    RendererToBrowser::ResourceReady { .. } => resources += 1,
                    _ => {}
                },
                _ => break,
            }
        }
        (submits, resources)
    }

    /// Record 151: a looping GIF must not re-submit its display
    /// list once per frame. At a 10 ms frame delay the old code
    /// re-sent the identical list ~once per tick (~120 submits
    /// in 2 s); the dedup holds it to the odd genuine re-layout
    /// (the image arrival itself). The pixels must still flow —
    /// the animation advances through `ResourceReady` frames,
    /// and the shell re-uploads the texture from them.
    #[tokio::test]
    async fn record151_animated_gif_submits_once_not_per_frame() {
        let page = "<!doctype html><html><body><img src=\"/anim.gif\"><p>hello</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/anim.gif".to_string(),
                "image/gif".to_string(),
                ANIM_GIF_2FRAME.to_vec(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // First submit: the document commits and paints.
        let _ = load_and_count(&cmd_tx, &mut event_rx, url).await;
        // Let the GIF arrive, decode, and enter the visible set
        // (the visibility check runs every ~30 ticks).
        tokio::time::sleep(Duration::from_millis(700)).await;
        let (submits, resources) = count_frames(&mut event_rx, Duration::from_secs(2)).await;
        assert!(
            submits <= 3,
            "an unchanged display list must not re-submit per GIF frame: {submits} submits in 2 s"
        );
        assert!(
            resources >= 10,
            "the GIF must still advance (fresh pixels keep flowing): only {resources} ResourceReady frames in 2 s"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 151: a hidden tab sends nothing — no display
    /// lists, no GIF pixels — and the animation resumes when
    /// the tab becomes visible again.
    #[tokio::test]
    async fn record151_hidden_tab_sends_no_display_lists() {
        let page = "<!doctype html><html><body><img src=\"/anim.gif\"><p>hello</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                "text/html".to_string(),
                page.as_bytes().to_vec(),
            ),
            (
                "/anim.gif".to_string(),
                "image/gif".to_string(),
                ANIM_GIF_2FRAME.to_vec(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_bytes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let _ = load_and_count(&cmd_tx, &mut event_rx, url).await;
        // Sanity: the GIF's pixels are flowing while visible.
        // Event-driven (Record 152): wait for the frames
        // themselves instead of sleeping a fixed 700 ms and
        // counting a fixed 500 ms window — on CI that window
        // could close before a slow worker got going.
        let resources = wait_for_resources(&mut event_rx, 5, Duration::from_secs(15)).await;
        assert!(
            resources >= 5,
            "GIF pixels must flow while visible: {resources}"
        );
        // Hide the tab. `SetTabVisible` has no acknowledgement,
        // so wait for the stream to actually go quiet (500 ms
        // with no frame) instead of assuming a fixed 300 ms
        // flush was enough for the worker to process the hide
        // — on CI it was not, and pre-hide frames landed in
        // the counting window (run #121). A tab that keeps
        // sending while hidden never goes quiet and fails
        // here with its counts.
        cmd_tx
            .send(BrowserToRenderer::SetTabVisible { visible: false })
            .expect("worker takes SetTabVisible");
        let (flushed_submits, flushed_resources, went_quiet) = drain_until_quiet(
            &mut event_rx,
            Duration::from_millis(500),
            Duration::from_secs(15),
        )
        .await;
        assert!(
            went_quiet,
            "a hidden tab must stop sending: still flowing after 15 s \
             ({flushed_submits} submits, {flushed_resources} resources)"
        );
        // And it stays stopped: nothing at all for 1.2 s.
        let (submits, resources) = count_frames(&mut event_rx, Duration::from_millis(1200)).await;
        assert_eq!(submits, 0, "a hidden tab must submit nothing: {submits}");
        assert_eq!(
            resources, 0,
            "a hidden tab must not advance its GIF: {resources}"
        );
        // Show it again: the pixels resume (the frozen
        // `next_due` is long past, so the advance fires at
        // once).
        cmd_tx
            .send(BrowserToRenderer::SetTabVisible { visible: true })
            .expect("worker takes SetTabVisible");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut resumed = false;
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, event_rx.next()).await {
                Ok(Some(crate::EngineMessage::RendererEvent(
                    _,
                    RendererToBrowser::ResourceReady { .. },
                ))) => {
                    resumed = true;
                    break;
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        assert!(
            resumed,
            "the GIF must resume when the tab becomes visible again"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 151: the dedup must not swallow a real change —
    /// a script-driven DOM update still lays out and submits a
    /// new display list. (A `setTimeout` in the page was tried
    /// first and proved racy: the 300 ms timer fired before the
    /// first layout, so the first submit already carried the
    /// new text. The mutation is driven by DevToolsEval instead,
    /// after the first submit is consumed, so the ordering is
    /// deterministic.)
    #[tokio::test]
    async fn record151_real_change_still_submits() {
        let page = "<!doctype html><html><body><p id=\"t\">before</p></body></html>";
        let routes = std::sync::Arc::new(vec![(
            "/".to_string(),
            "text/html".to_string(),
            page.to_string(),
        )]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        // "before" is 6 glyphs; the first submit carries it.
        assert_eq!(load_and_count(&cmd_tx, &mut event_rx, url).await, 6);
        // Mutate the DOM from the console: "afterwards!" is 11
        // glyphs, so the re-layout must re-submit with the new
        // count — the dedup only skips byte-identical lists.
        let mut console = Vec::new();
        let result = record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "document.getElementById('t').textContent = 'afterwards!';",
        )
        .await;
        assert!(
            result.contains("afterwards!"),
            "the eval must run the mutation, got {result:?}"
        );
        assert!(
            wait_for_glyphs(&mut event_rx, 11, Duration::from_secs(5)).await,
            "a real DOM change must still submit a new display list"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 153 (perf Fix 2): a burst of resource arrivals
    /// coalesces to at most one relayout per window. Simulated
    /// with synthetic instants: arrivals dirty every tick for
    /// 320 ms (20 ticks at 16 ms) — the old behaviour laid out
    /// on all 20; the coalescer allows the first (after idle)
    /// plus one per 64 ms window.
    #[test]
    fn record153_resource_burst_coalesces_to_one_layout_per_window() {
        let t0 = std::time::Instant::now();
        let mut coalescer = LayoutCoalescer::default();
        // First resource after idle: due at once.
        assert!(coalescer.resource_due(t0));
        coalescer.note_layout_finished(t0);
        let mut layouts = 1;
        for tick in 1..=20u64 {
            let now = t0 + Duration::from_millis(tick * 16);
            if coalescer.resource_due(now) {
                layouts += 1;
                coalescer.note_layout_finished(now);
            }
        }
        // 320 ms of continuous arrivals: layouts at 0, 64, 128,
        // 192, 256, 320 ms — 6, not 21.
        assert_eq!(layouts, 6, "burst coalesces to one layout per window");
        // Inside a window nothing is due; at its end it is.
        let last = t0 + Duration::from_millis(320);
        assert!(!coalescer.resource_due(last + Duration::from_millis(63)));
        assert!(coalescer.resource_due(last + RESOURCE_LAYOUT_COALESCE));
    }

    /// Record 153: a burst of late stylesheets produces NO
    /// layout per sheet. Eight outcomes land back-to-back; the
    /// frame count does not move, the batch flags are set, and
    /// one full flush (what the tick runs when the batch is
    /// due) records exactly one more frame and clears them.
    /// Before this record each outcome laid out immediately in
    /// full — eight cold builds for one restyle.
    #[tokio::test]
    async fn record153_late_stylesheet_burst_lays_out_once() {
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let (events_tx, _events_rx) = tokio::sync::mpsc::channel::<RendererToBrowser>(100);
        let mut doc = page::parse_document(
            "<!doctype html><html><head><title>S</title></head><body><p>styled late</p></body></html>",
        );
        let urls: Vec<String> = (0..8)
            .map(|i| format!("http://example.com/sheet{i}.css"))
            .collect();
        doc.pending_stylesheets = urls.clone();
        state
            .host
            .lock()
            .unwrap()
            .set_dom(std::sync::Arc::new(std::sync::Mutex::new(
                doc.dom().clone(),
            )));
        state.host.lock().unwrap().set_document(&doc);
        state.document = Some(doc.clone());
        state.document_epoch = Some(0);
        let submitted = layout_and_submit(
            &mut state,
            &events_tx,
            Some(doc),
            false,
            std::time::Instant::now(),
        )
        .await;
        assert!(submitted, "the committed document lays out");
        assert_eq!(state.frame_times().total_recorded(), 1);
        // Eight late sheets land in one burst.
        for url in &urls {
            let sheets = HashMap::from([(url.clone(), "p { color: green; }".to_string())]);
            handle_stylesheet_outcome(
                &mut state,
                &events_tx,
                StylesheetOutcome::Loaded {
                    url: url.clone(),
                    epoch: 0,
                    sheets,
                    failures: Vec::new(),
                },
            )
            .await;
        }
        assert_eq!(
            state.frame_times().total_recorded(),
            1,
            "no layout per late stylesheet"
        );
        assert!(state.resource_layout_pending, "the batch is pending");
        assert!(
            state.resource_layout_force_full,
            "a sheet batch rebuilds in full once"
        );
        // The tick's flush for a due force-full batch: one
        // layout for all eight sheets, flags discharged.
        let document = state.host.lock().unwrap().current_document();
        state.document = Some(document.clone());
        let submitted = layout_and_submit(
            &mut state,
            &events_tx,
            Some(document),
            false,
            std::time::Instant::now(),
        )
        .await;
        assert!(submitted, "the coalesced batch lays out");
        assert_eq!(
            state.frame_times().total_recorded(),
            2,
            "eight sheets, one layout"
        );
        assert!(!state.resource_layout_pending);
        assert!(!state.resource_layout_force_full);
    }

    /// Record 157: an async script whose fetch completes AFTER
    /// the end of the parse still executes. The script takes
    /// 2.6 s — past the drain's 2 s concurrent grace window —
    /// so the page commits first (loading settles at document +
    /// defer + DOMContentLoaded; the status line must not sit
    /// at "Loading… N bytes" waiting for it), and the script
    /// then executes on arrival. Before this record the drain
    /// logged "async script still missing at end of parse;
    /// skipping" and the script never ran.
    #[tokio::test]
    async fn record157_async_script_arriving_after_parse_still_executes() {
        let page = "<!doctype html><html><head><title>Late</title>\
                    <script async src=\"/late.js\"></script></head>\
                    <body><p>late async</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                Duration::ZERO,
                "text/html".to_string(),
                page.to_string(),
            ),
            (
                "/late.js".to_string(),
                Duration::from_millis(2600),
                "text/javascript".to_string(),
                "window.__late_async = 'arrived';".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_delayed_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let started = std::time::Instant::now();
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        assert!(
            started.elapsed() < Duration::from_millis(2600),
            "commit settled before the async script arrived: {:?}",
            started.elapsed()
        );
        // It executes on arrival, after commit. (No "missing at
        // commit" eval assert: the commit-elapsed assert above
        // proves commit preceded arrival, and an eval round-trip
        // can legitimately be processed after the arrival it
        // raced with.)
        let mut console = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut arrived = false;
        while std::time::Instant::now() < deadline {
            let value = record95_eval(
                &cmd_tx,
                &mut event_rx,
                &mut console,
                "window.__late_async || 'missing'",
            )
            .await;
            if value.contains("arrived") {
                arrived = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(arrived, "late async script executed on arrival");
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 157: many async scripts queued behind the
    /// per-origin cap of 6 all execute eventually (the
    /// github.com shape). Twelve chunks at 1.5 s each land in
    /// two waves; the first wave executes in the drain window,
    /// the second after commit — none dropped, and commit does
    /// not wait for the second wave.
    #[tokio::test]
    async fn record157_many_queued_async_scripts_all_execute() {
        let mut head = String::from("<script>window.__chunks = [];</script>");
        let mut routes = Vec::new();
        for i in 0..12 {
            head.push_str(&format!("<script async src=\"/chunk-{i}.js\"></script>"));
            routes.push((
                format!("/chunk-{i}.js"),
                Duration::from_millis(1500),
                "text/javascript".to_string(),
                format!("window.__chunks.push({i});"),
            ));
        }
        routes.push((
            "/".to_string(),
            Duration::ZERO,
            "text/html".to_string(),
            format!(
                "<!doctype html><html><head><title>Chunks</title>{head}</head>\
                 <body><p>chunks</p></body></html>"
            ),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_delayed_routes(listener, std::sync::Arc::new(routes)));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let started = std::time::Instant::now();
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        assert!(
            started.elapsed() < Duration::from_millis(2900),
            "commit did not wait for the second wave: {:?}",
            started.elapsed()
        );
        let mut console = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut all = String::new();
        while std::time::Instant::now() < deadline {
            all = record95_eval(
                &cmd_tx,
                &mut event_rx,
                &mut console,
                "window.__chunks.slice().sort(function(a,b){return a-b;}).join(',')",
            )
            .await;
            if all.contains("0,1,2,3,4,5,6,7,8,9,10,11") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            all.contains("0,1,2,3,4,5,6,7,8,9,10,11"),
            "all 12 queued async scripts executed: {all:?}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 157: defer scripts keep document order and run
    /// before DOMContentLoaded, even when the first defer
    /// script's fetch lands after the second's. The drain
    /// awaits defer fetches in full (concurrently), so the
    /// held bytes execute in document order at finish.
    #[tokio::test]
    async fn record157_defer_order_and_domcontentloaded() {
        let page = "<!doctype html><html><head><title>Defer</title>\
                    <script>window.__order = [];\
                    document.addEventListener('DOMContentLoaded', function(){\
                    window.__order.push('dcl'); });</script>\
                    <script defer src=\"/first.js\"></script>\
                    <script defer src=\"/second.js\"></script></head>\
                    <body><p>defer</p></body></html>";
        let routes = std::sync::Arc::new(vec![
            (
                "/".to_string(),
                Duration::ZERO,
                "text/html".to_string(),
                page.to_string(),
            ),
            (
                "/first.js".to_string(),
                Duration::from_millis(600),
                "text/javascript".to_string(),
                "window.__order.push('first');".to_string(),
            ),
            (
                "/second.js".to_string(),
                Duration::ZERO,
                "text/javascript".to_string(),
                "window.__order.push('second');".to_string(),
            ),
        ]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_delayed_routes(listener, routes));
        let (_home, handle, cmd_tx, mut event_rx) = spawn_worker();
        let url = format!("http://127.0.0.1:{}/", addr.port());
        cmd_tx
            .send(BrowserToRenderer::CommitNavigation {
                url,
                state_json: None,
                traversal: false,
                scroll: (0.0, 0.0),
                no_referrer: false,
            })
            .expect("worker takes the command");
        assert!(matches!(
            next_event(&mut event_rx).await,
            RendererToBrowser::DidCommit { .. }
        ));
        let mut console = Vec::new();
        let order = record95_eval(
            &cmd_tx,
            &mut event_rx,
            &mut console,
            "window.__order.join(',')",
        )
        .await;
        assert!(
            order.contains("first,second,dcl"),
            "defer document order, then DOMContentLoaded: {order:?}"
        );
        cmd_tx
            .send(BrowserToRenderer::Shutdown)
            .expect("worker takes Shutdown");
        handle.await.expect("worker task ends cleanly");
    }

    /// Record 157: a late async script whose fetch genuinely
    /// fails is logged with its reason (never the old routine
    /// "skipping") and leaves the pending list.
    #[tokio::test]
    async fn record157_late_async_failure_logged_with_reason_and_cleared() {
        let line = late_async_script_failure_log(
            "https://github.githubassets.com/assets/chunk.js",
            "HTTP 404 Not Found",
        );
        assert!(line.contains("chunk.js"), "log names the script: {line}");
        assert!(line.contains("HTTP 404"), "log names the reason: {line}");
        assert!(
            !line.contains("skipping"),
            "failure is not routine skipping: {line}"
        );
        let _home = worker_home();
        let (layout_tx, layout_rx) = std::sync::mpsc::channel::<LayoutJob>();
        std::thread::Builder::new()
            .name("pluto-layout".to_string())
            .spawn(move || layout_thread(layout_rx))
            .expect("layout actor thread spawns");
        let mut state = TabState::new(
            layout_tx,
            tokio::runtime::Handle::current(),
            0,
            &SharedLoader::new(),
            None,
            tokio::sync::mpsc::channel(100).0,
            true,
            TabEngineKind::QuickJs,
        );
        let mut doc = page::parse_document(
            "<!doctype html><html><head><title>S</title>\
             <script async src=\"/chunk.js\"></script></head>\
             <body><p>x</p></body></html>",
        );
        let node = doc
            .dom()
            .all_node_ids()
            .into_iter()
            .find(|id| doc.dom().tag(*id) == Some("script"))
            .expect("script node present");
        doc.pending_async_scripts = vec![page::PendingAsyncScript {
            node,
            src: "http://example.com/chunk.js".to_string(),
            is_module: false,
            integrity: None,
            nonce: None,
            trusted: false,
        }];
        state.document = Some(doc);
        state.document_epoch = Some(0);
        handle_script_outcome(
            &mut state,
            ScriptOutcome::Failed {
                epoch: 0,
                node,
                src: "http://example.com/chunk.js".to_string(),
                reason: "HTTP 404 Not Found".to_string(),
                dynamic: false,
            },
        );
        let doc = state.document.as_ref().expect("document stays installed");
        assert!(
            doc.pending_async_scripts.is_empty(),
            "failed late script leaves the pending list"
        );
    }
}
