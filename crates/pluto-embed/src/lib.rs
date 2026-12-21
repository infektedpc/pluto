//! The embeddable Pluto engine boundary (record 161).
//!
//! Joel's order: split the GUI from Pluto so Pluto can be
//! embedded. This crate is that boundary — everything a host
//! app needs to put a Pluto page view inside its own window,
//! with no libcosmic/iced dependency:
//!
//! * [`EmbedView`] — the host-facing control surface: create
//!   (via an engine factory), [`navigate`](EmbedView::navigate),
//!   [`resize`](EmbedView::resize), feed
//!   [`input`](EmbedView::input) (pointer / wheel / key),
//!   set visibility/focus/theme, set the viewport scroll, and
//!   shut down.
//! * [`EmbedEvent`] — what the engine tells the host: title
//!   changed, navigation committed, load progress/failure,
//!   favicon changed, a new [`Frame`] is ready to draw, the
//!   page asked to open a window, the renderer crashed.
//!   [`EmbedEvent::from_renderer`] translates the worker's IPC
//!   vocabulary (`pluto-ipc`) into this surface; shell-only
//!   traffic (downloads, DevTools, broker resource asks, …)
//!   translates to `None` and stays the shell's business.
//! * [`Frame`] + [`EmbedRenderer`] — the render handoff. A
//!   frame is the worker's display list plus the resource
//!   table it resolves against; the host either draws it into
//!   a wgpu texture view it provides
//!   ([`EmbedRenderer::render`]) or takes the display list
//!   itself. This is the same handoff the shell's viewport
//!   already uses — embedding hosts the same engine, not a
//!   fork of it.
//! * [`Compositor`] — the host-side holder for the current
//!   frame and scroll state (moved here from the shell in
//!   record 161; the shell's tabs hold one each, exactly as
//!   before).
//! * [`scrollbar`] — bar geometry, drag math, and the
//!   libcosmic-matching style shape, for hosts that draw
//!   their own chrome over the view.
//!
//! Spawning the engine is `pluto-engine` (record 162): its
//! `headless::HeadlessTab` is the factory and implements
//! [`EmbedView`], its `renderer::run_tab` runs the sandboxed
//! per-tab renderer process, and its
//! `run_renderer_child_if_requested` is the `--renderer`
//! child dispatch a host calls first in `main`. A host app
//! depends on this crate + `pluto-engine` + wgpu — no
//! `pluto-browser`, no libcosmic/iced in the graph. The
//! libcosmic shell is one consumer among equals: it drives
//! each tab through the same trait (its
//! `embed_host::RendererView` adapter) and wraps
//! `pluto-engine`'s worker in an iced subscription.
//!
//! GPU policy: the host owns the wgpu device it hands to
//! [`EmbedRenderer`], so the host owns adapter choice —
//! request a hardware adapter (`HighPerformance`,
//! `force_fallback_adapter: false`; `pluto_paint::gpu` is the
//! shared helper) and log what was chosen. Pluto never
//! silently software-renders on a desktop; a CPU adapter is
//! only the loud last resort when no GPU exists.

pub mod compositor;
pub mod scrollbar;

pub use compositor::Compositor;
pub use pluto_ipc::{DeltaMode, InputEvent, Modifiers, PointerKind, WheelPhase};
pub use pluto_paint::{DisplayList, Resource, ResourceId, ResourceTable};

use pluto_ipc::RendererToBrowser;
use pluto_paint::renderer::PaintRenderer;
use std::sync::Arc;

/// Which JavaScript engine a view's tab runs. `TokJs` is
/// the default since the 2026-12-16 flip (Erin's call after
/// the blocker programme: DOM parity, production wiring,
/// realm reset, pools/GC, startup snapshot, parse gaps +
/// deopt, live-set caps, worker/SW realms + sandbox).
/// `QuickJs` remains the deopt/fallback engine and can be
/// forced with `PLUTO_JS_ENGINE=quickjs`. tok-js requires
/// the `tok-js` cargo feature (on by default in
/// pluto-browser); when the feature is absent or the realm
/// cannot be claimed the tab falls back to QuickJS, logged,
/// never silently. Fixed at spawn, like `javascript`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JsEngineKind {
    QuickJs,
    #[default]
    TokJs,
}

impl JsEngineKind {
    /// Parse the `PLUTO_JS_ENGINE` env value (`quickjs` /
    /// `quick` force QuickJS; `tok-js` / `tokjs` / `tok`
    /// select tok-js; anything else, including unset, is
    /// the default: tok-js).
    pub fn from_env_value(value: Option<&str>) -> Self {
        match value {
            Some("quickjs") | Some("quick") => Self::QuickJs,
            _ => Self::TokJs,
        }
    }

    /// Resolve selection: `PLUTO_JS_ENGINE` when set wins
    /// (so `=quickjs` is the escape hatch); otherwise the
    /// configured choice, whose default is tok-js.
    pub fn resolve(configured: Self) -> Self {
        match std::env::var("PLUTO_JS_ENGINE").ok().as_deref() {
            Some("quickjs") | Some("quick") => Self::QuickJs,
            Some("tok-js") | Some("tokjs") | Some("tok") => Self::TokJs,
            _ => configured,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::QuickJs => "quickjs",
            Self::TokJs => "tok-js",
        }
    }
}

/// If this process was invoked as a tok-js worker child
/// (`--tok-worker [fd]`) or worker-spawn helper
/// (`--tok-worker-helper <fd>`), run it and return its exit
/// code; otherwise `None` and the host proceeds with its own
/// startup. Call first in `main`, before
/// `run_renderer_child_if_requested` and any GUI setup —
/// exactly what the shell's `run()` does.
///
/// tok-js runs one realm per process, so dedicated workers
/// and service workers are child processes of the host
/// binary; the sandboxed renderer cannot spawn them
/// (seccomp kills exec/fork), so the shell spawns the helper
/// per tab and the renderer asks it over a socketpair.
/// Without the `tok-js` feature the flags are still
/// recognised and answered with an error exit — a worker
/// child must never fall through into the host's GUI.
pub fn run_tok_worker_child_if_requested() -> Option<i32> {
    #[cfg(feature = "tok-js")]
    {
        pluto_js::tok_worker::run_child_if_requested()
    }
    #[cfg(not(feature = "tok-js"))]
    {
        let mut args = std::env::args().skip(1);
        match args.next().as_deref() {
            Some("--tok-worker") | Some("--tok-worker-helper") => {
                eprintln!(
                    "[pluto] tok-js worker child requested but this build has no tok-js feature"
                );
                Some(1)
            }
            _ => None,
        }
    }
}

/// Initial geometry for a new view, in CSS px. The engine
/// lays out at this size until the host reports a resize.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmbedConfig {
    pub width: f32,
    pub height: f32,
    /// Whether the view starts visible (a hidden view
    /// produces no frames; JS timers keep running).
    pub visible: bool,
    /// Whether the host prefers a dark page theme.
    pub dark_theme: bool,
    /// Whether JavaScript runs in this view (record 171).
    /// `true` (the default) is the full browser: a QuickJS
    /// realm per navigation, page scripts, workers, media.
    /// `false` is the no-JS static widget mode: no JS realm
    /// is ever created, no media stack initialises, page
    /// scripts (inline, external, module, event-handler
    /// attributes, `javascript:` URLs) never execute and
    /// external scripts are not even fetched — the page
    /// parses with scripting off, so `<noscript>` content
    /// renders, and it still styles, lays out, paints,
    /// scrolls, and follows links. For lightweight surfaces:
    /// desktop widgets, docs viewers, kiosk pages. Fixed at
    /// spawn: a view does not switch modes mid-life.
    pub javascript: bool,
    /// JS engine for this view (see [`JsEngineKind`]).
    /// Default tok-js; QuickJS is deopt/fallback and can be
    /// forced with `PLUTO_JS_ENGINE=quickjs`.
    pub js_engine: JsEngineKind,
}

impl Default for EmbedConfig {
    fn default() -> Self {
        Self {
            width: 1024.0,
            height: 768.0,
            visible: true,
            dark_theme: true,
            javascript: true,
            js_engine: JsEngineKind::TokJs,
        }
    }
}

/// Options for one navigation. The defaults are a fresh,
/// user-typed navigation: no restored history state, scroll
/// at the top, referrer sent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NavigateOptions {
    /// Session-history state JSON to restore (`history.state`
    /// for a traversal/reload entry); `None` = fresh.
    pub state_json: Option<String>,
    /// True only for Back/Forward traversals (fires
    /// `popstate` after commit).
    pub traversal: bool,
    /// Viewport scroll to restore for the entry, CSS px.
    pub scroll: (f32, f32),
    /// Send no `Referer` on the document fetch
    /// (`window.open` with `noreferrer`).
    pub no_referrer: bool,
}

/// The host-facing control surface for one embedded page
/// view. Implementations: the shell's per-tab adapter (in
/// `pluto-browser`) and the headless engine factory (in
/// `pluto-engine`).
/// Every method is fire-and-forget — results arrive as
/// [`EmbedEvent`]s — so a host's UI thread never blocks on
/// the engine.
pub trait EmbedView {
    /// Navigate to `url` with default options.
    fn navigate(&mut self, url: &str) {
        self.navigate_with(url, NavigateOptions::default());
    }
    /// Navigate to `url` with explicit options (traversal,
    /// scroll restore, …).
    fn navigate_with(&mut self, url: &str, options: NavigateOptions);
    /// The host's view area changed size (CSS px). Re-lays
    /// out the retained document; no refetch.
    fn resize(&mut self, width: f32, height: f32);
    /// Feed one input event, in page coordinates (the host
    /// adds its scroll offset — see [`InputEvent`]).
    fn input(&mut self, event: InputEvent);
    /// Set the viewport scroll (CSS px) — e.g. a scrollbar
    /// drag. The host owns the visible offset (its
    /// [`Compositor`]); this keeps the engine's mirror (fixed
    /// / sticky layout, `window.scrollY`, scroll events) in
    /// agreement.
    fn set_scroll(&mut self, x: f32, y: f32);
    /// The view became visible/hidden. Hidden views produce
    /// no frames.
    fn set_visible(&mut self, visible: bool);
    /// The host window gained/lost keyboard focus.
    fn set_focused(&mut self, focused: bool);
    /// The host's colour scheme changed.
    fn set_dark_theme(&mut self, dark: bool);
    /// Shut the engine down. The view is unusable afterwards.
    fn shutdown(&mut self);
}

/// One ready-to-draw frame: the worker's display list, the
/// resource table its image/blob ids resolve against, and
/// the epoch that orders it against other frames (install
/// only a newer epoch — see [`Compositor::submit`]).
#[derive(Debug, Clone)]
pub struct Frame {
    pub epoch: u64,
    pub display: Arc<DisplayList>,
    pub resources: Arc<ResourceTable>,
}

/// What the engine tells the host. Translated from the
/// worker's IPC by [`EmbedEvent::from_renderer`]; shell-only
/// messages (broker resource asks, downloads, DevTools,
/// sandbox reports, …) have no embed meaning and translate
/// to `None`.
#[derive(Debug, Clone)]
pub enum EmbedEvent {
    /// A new frame is ready to draw.
    FrameReady(Frame),
    /// Navigation committed: the URL that actually loaded
    /// (after redirects) and the status line text.
    NavigationCommitted {
        url: String,
        status: String,
        /// `location.replace()` — replace, don't push, a
        /// history entry.
        replace: bool,
    },
    /// Document-load progress: bytes received vs
    /// `Content-Length` (`None` = indeterminate).
    LoadProgress {
        received: u64,
        total: Option<u64>,
    },
    /// A load failed; the error page already arrived as a
    /// frame. This carries the reason for the status line.
    LoadFailed { url: String, reason: String },
    /// The page `<title>` changed.
    TitleChanged { title: String },
    /// The favicon changed: `Some(id)` names the icon in the
    /// frame resource table, `None` = the site has none.
    FaviconChanged { resource_id: Option<ResourceId> },
    /// One decoded resource, delivered out-of-band before
    /// the frame that references it. Hosts that keep their
    /// own resource table (instead of a [`Compositor`])
    /// insert it here; `epoch` is the navigation it belongs
    /// to — drop stale epochs.
    ResourceReady {
        epoch: u64,
        resource_id: ResourceId,
        resource: Resource,
    },
    /// The page asked the host to scroll the viewport by
    /// this delta (CSS px) — the wheel remainder after
    /// nested containers took what they could.
    ScrollViewport { dx: f32, dy: f32 },
    /// The page asked to open a window (`window.open`):
    /// the host decides — new view, same view, or refuse.
    WindowOpen {
        url: String,
        target: String,
        noopener: bool,
        noreferrer: bool,
    },
    /// The renderer died; the host shows its error state.
    Crashed { reason: String },
}

impl EmbedEvent {
    /// Translate one worker IPC message into the embed
    /// surface. `None` = shell-only traffic with no embed
    /// meaning (the shell handles the raw message itself).
    /// A `SubmitDisplayList` whose bytes fail validation also
    /// translates to `None` — a corrupt frame is dropped,
    /// never drawn.
    pub fn from_renderer(event: RendererToBrowser) -> Option<Self> {
        Some(match event {
            RendererToBrowser::SubmitDisplayList {
                epoch,
                bytes,
                resources,
            } => EmbedEvent::FrameReady(Frame {
                epoch,
                display: Arc::new(DisplayList::from_bytes(&bytes).ok()?),
                resources: Arc::new(resources),
            }),
            RendererToBrowser::DidCommit {
                url,
                status,
                replace,
                ..
            } => EmbedEvent::NavigationCommitted {
                url,
                status,
                replace,
            },
            RendererToBrowser::LoadProgress { epoch: _, received, total } => {
                EmbedEvent::LoadProgress { received, total }
            }
            RendererToBrowser::LoadFailed { url, reason, .. } => {
                EmbedEvent::LoadFailed { url, reason }
            }
            RendererToBrowser::TitleChanged { title, .. } => {
                EmbedEvent::TitleChanged { title }
            }
            RendererToBrowser::FaviconChanged { resource_id } => {
                EmbedEvent::FaviconChanged { resource_id }
            }
            RendererToBrowser::ResourceReady {
                epoch,
                resource_id,
                resource,
            } => EmbedEvent::ResourceReady {
                epoch,
                resource_id,
                resource,
            },
            RendererToBrowser::ScrollViewport { dx, dy } => {
                EmbedEvent::ScrollViewport { dx, dy }
            }
            RendererToBrowser::WindowOpen {
                url,
                target,
                noopener,
                noreferrer,
                ..
            } => EmbedEvent::WindowOpen {
                url,
                target,
                noopener,
                noreferrer,
            },
            RendererToBrowser::RendererCrashed { reason } => {
                EmbedEvent::Crashed { reason }
            }
            _ => return None,
        })
    }
}

/// Draws [`Frame`]s into a host-provided wgpu texture view.
/// One renderer per view (it caches GPU buffers between
/// frames); create it lazily on first draw, when the host
/// knows its surface format. Never assumes more than 2 bind
/// groups (the Haswell cap the whole paint stack respects).
pub struct EmbedRenderer {
    paint: PaintRenderer,
    format: wgpu::TextureFormat,
}

impl EmbedRenderer {
    /// A renderer for targets of `format` (the host's
    /// surface/texture format).
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        Self {
            paint: PaintRenderer::new(device, format),
            format,
        }
    }

    /// The target format this renderer was built for.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Draw `frame` into `target`. `viewport` is the view
    /// size in CSS px, `scroll` the host's scroll offset in
    /// CSS px, `target_px` the destination rectangle in
    /// device px `(x, y, width, height)`, and `scale` the
    /// CSS→device scale (zoom × display scale). The caller
    /// owns the encoder and submission, and clears the
    /// target first if it wants a clear (the page's own
    /// canvas fill covers the viewport for loaded pages).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        frame: &Frame,
        viewport: (f32, f32),
        scroll: (f32, f32),
        target_px: (u32, u32, u32, u32),
        scale: f32,
    ) {
        // prepare_scaled wants device px per list px. The
        // embed API folds zoom into `scale` (CSS->device) and
        // does not split it back out, so passing `scale` is
        // exact at zoom 1 and over-rasterizes glyphs (sharper,
        // more atlas) when zoom > 1 is folded in; AA/snap use
        // the finer grid. Documented approximation.
        self.paint.prepare_scaled(
            &frame.display,
            &frame.resources,
            device,
            queue,
            viewport,
            scroll,
            scale,
        );
        self.paint.render(encoder, target, target_px, scale);
    }
}

/// What the address bar shows for a committed URL (record
/// 161): a fresh tab's `about:blank` shows as an empty bar,
/// ready to type — Joel's order. Internal handling is
/// untouched; only the displayed text goes. Every other URL
/// shows as itself.
pub fn address_display(url: &str) -> &str {
    if url == "about:blank" || url == "about:newtab" { "" } else { url }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record161_address_display_hides_about_blank_only() {
        assert_eq!(address_display("about:blank"), "");
        assert_eq!(address_display("about:newtab"), "");
        assert_eq!(address_display("about:settings"), "about:settings");
        assert_eq!(address_display("https://example.com/"), "https://example.com/");
        assert_eq!(address_display(""), "");
    }

    #[test]
    fn record161_embed_event_translation() {
        // Host-meaningful messages translate.
        let title = EmbedEvent::from_renderer(RendererToBrowser::TitleChanged {
            title: "Hi".to_string(),
            epoch: 3,
        });
        assert!(matches!(title, Some(EmbedEvent::TitleChanged { title }) if title == "Hi"));
        let commit = EmbedEvent::from_renderer(RendererToBrowser::DidCommit {
            url: "https://example.com/".to_string(),
            status: "200".to_string(),
            replace: false,
            epoch: 3,
            meta_refresh: None,
        });
        assert!(matches!(
            commit,
            Some(EmbedEvent::NavigationCommitted { replace: false, .. })
        ));
        // Shell-only traffic does not.
        assert!(
            EmbedEvent::from_renderer(RendererToBrowser::Heartbeat).is_none(),
            "heartbeat is shell supervision, not an embed event"
        );
        // A corrupt frame is dropped, never drawn.
        assert!(
            EmbedEvent::from_renderer(RendererToBrowser::SubmitDisplayList {
                epoch: 1,
                bytes: vec![0xff, 0xff, 0xff],
                resources: ResourceTable::new(),
            })
            .is_none()
        );
    }
}
