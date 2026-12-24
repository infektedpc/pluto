mod address_glow;
mod address_suggest;
mod cli;
mod compositor;
mod embed_host;
mod extensions;
mod shell_theme;
mod viewport;

// Record 162 (worker extraction): the engine — renderer
// worker, network broker, profile, headless factory — lives
// in `pluto-engine` now, with no libcosmic dependency, so a
// host app can embed Pluto without linking this shell. The
// shell is a pure consumer: window, tabs, address bar,
// menus, downloads/DevTools UI. These re-exports keep the
// shell's internal `crate::<module>` paths working and keep
// the public paths integration tests use (`broker`,
// `downloads`, `headless`, `renderer_process`) stable.
pub use pluto_engine::{broker, downloads, headless, renderer_process};
pub(crate) use pluto_engine::{
    bookmarks, cookies, frozen, history, images, js_host, page, renderer, security, zoom,
};
#[cfg(test)]
pub(crate) use pluto_engine::{HISTORY_PANEL_LIMIT, TEST_HOME_LOCK};

use bookmarks::{
    Bookmark, BookmarkEntry, BookmarkStore, bookmark_favicon_file_name,
    delete_bookmark_favicon, load_bookmark_favicon, load_bookmarks, save_bookmark_favicon,
    save_bookmarks,
};
use history::{HistoryRecord, HistoryStore};
use crate::js_host::storage::{JsonValue, json_escape, parse_json, write_file_atomic};
use crate::security::profile_dir;
use address_suggest::{SuggestKey, SuggestionState};
use compositor::Compositor;
use embed_host::RendererView;
use pluto_embed::{EmbedView, NavigateOptions, address_display, scrollbar};
use cosmic::app::{Core, Task};
use cosmic::iced::{Alignment, Length};
use cosmic::{Application, Element, executor, widget};
use pluto_ipc::{BrowserToRenderer, CommandSender, Destination, InputEvent, RendererToBrowser};
use pluto_paint::{DisplayList, Resource, ResourceId, ResourceTable, decode_image, perf, resize_rgba};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set the moment the user asks the window to close (WM
/// close request or Pluto's own close control). Erin
/// 2026-12-23: closing Pluto made erin.sh print COMPLETELY
/// FAILED — the event loop's teardown after a normal close
/// surfaces as an `Err`/panic from `cosmic::app::run`, and
/// `main() -> Result` turned that into exit 1. A close the
/// user asked for is success; `run()` consults this flag
/// before letting a teardown error fail the process. A
/// crash with no close requested still fails loudly.
static WINDOW_CLOSE_REQUESTED: AtomicBool = AtomicBool::new(false);

fn note_window_close_requested() {
    WINDOW_CLOSE_REQUESTED.store(true, Ordering::SeqCst);
}

/// Pure half of the close-exit classification, for tests:
/// teardown errors are success only after a user close.
fn teardown_is_success(close_requested: bool) -> bool {
    close_requested
}
use viewport::{SharedThumbnail, ThumbnailSlot, WebViewport};

/// One session-history entry (Stage 16 Phase 3, Rec 8 — finisher):
/// the committed URL, the `history.state` JSON the page pushed for
/// it (`None` = no state, `history.state` reads `null`), the
/// viewport scroll the page was last left at, and the page title
/// once the worker reported it (Record 139, M10 Rec 5 — `None`
/// = unknown, so the History panel searches the URL alone).
/// The shell owns the entries; the worker mirrors the current
/// entry's state in its realm and fires `popstate` on traversal.
/// Scroll is restored on traversal / reload when the new list
/// lands (see Tab's `pending_scroll_restore`); a fresh
/// navigation resets it.
#[derive(Debug, Clone, PartialEq)]
struct HistoryEntry {
    url: String,
    state_json: Option<String>,
    scroll: (f32, f32),
    title: Option<String>,
}

impl HistoryEntry {
    fn new(url: String) -> Self {
        HistoryEntry {
            url,
            state_json: None,
            scroll: (0.0, 0.0),
            title: None,
        }
    }

    fn with_title(url: String, title: Option<String>) -> Self {
        HistoryEntry {
            url,
            state_json: None,
            scroll: (0.0, 0.0),
            title,
        }
    }
}

/// The persisted form of a tab's session history (Record 139,
/// M10 Rec 5): URL + title per entry, in order — the three
/// save sites and the TitleChanged handler all build it the
/// same way, so a title never survives in one path and drops
/// in another.
fn history_records(history: &[HistoryEntry]) -> Vec<HistoryRecord> {
    history
        .iter()
        .map(|entry| HistoryRecord {
            url: entry.url.clone(),
            title: entry.title.clone(),
        })
        .collect()
}

/// One tab (Stage 11 Rec 4): its own compositor holder, history,
/// title, favicon, renderer channel, and load state. The worker
/// owns the document; the shell never lays out. Switching tabs
/// swaps the active compositor — no re-fetch, no re-layout — and
/// closing a tab kills its renderer (see `close_tab`).
/// The inspector's details for one selected node (Stage 18, M9
/// stage 3): tag, attributes in source order, computed style as
/// name/value pairs, and the border-box rect + margin/padding
/// strings — or `None` when the node has no box (`display:
/// none`, or layout pending). Rendered as plain text; the
/// strings are page output, never markup.
#[derive(Debug, Clone, Default)]
struct InspectorNodeDetails {
    tag: String,
    attrs: Vec<(String, String)>,
    computed: Vec<(String, String)>,
    geometry: Option<pluto_ipc::DevToolsBox>,
    /// The rules that matched the node (Stage 19, M9 stage
    /// 4), retained by the style pass in cascade order —
    /// the inspector's matched-rules section renders them,
    /// with the winner per property editable.
    matched: Vec<pluto_ipc::DevToolsMatchedRule>,
}

/// Whether a tab is a web tab or a chrome tab
/// (settings-as-a-tab-page, 2026-11-29): a settings tab has no
/// worker, no renderer subscription, and no navigation history —
/// its content is shell widgets, not a display list. Typing a
/// URL in its address bar converts it to a web tab (see
/// `commit_tab`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabKind {
    /// A normal web tab, rendered by a worker.
    Web,
    /// The Settings page tab.
    Settings,
    /// The Bright & Cool new-tab page (Erin, 2026-12-21).
    NewTab,
    /// The first-run welcome page (Erin, 2026-12-21).
    Welcome,
}

/// The Settings page's address (settings-as-a-tab-page,
/// 2026-11-29): typed in the address bar it opens the Settings
/// tab; it is also what the settings tab shows in the address
/// bar. It is not a fetchable URL — `commit_tab` intercepts it
/// before any worker is involved.
pub const SETTINGS_URL: &str = "about:settings";
/// The new-tab page: Pluto's default startup page and every
/// user-opened new tab. Shell widgets, no worker/fetch.
pub const NEW_TAB_URL: &str = "about:newtab";
/// The welcome page: shown on the very first launch after
/// install, and reachable by typing `about:welcome`.
pub const WELCOME_URL: &str = "about:welcome";
/// The address bar's widget id, so opening a new tab can focus
/// it for immediate typing (Erin, 2026-12-21). Deliberately a
/// *unique* id, never a custom/named one: the input lives
/// inside a `lazy` widget, and iced's named-state harvest
/// (`Tree::take_all_named`) steals a named descendant's state
/// every build — when the lazy hash is unchanged the child is
/// never re-diffed to restore it, and the next diff downcasts
/// the wrong state ("Downcast widget state", tree.rs, on-box
/// 2026-12-21). A unique id is positional, so the state stays
/// in the tree where the lazy widget expects it.
fn address_input_id() -> cosmic::iced::core::widget::Id {
    static ID: std::sync::OnceLock<cosmic::iced::core::widget::Id> =
        std::sync::OnceLock::new();
    ID.get_or_init(cosmic::iced::core::widget::Id::unique)
        .clone()
}

/// A tab's renderer sandbox state (record 125, M10 Rec 3),
/// derived from the child's `SandboxReport`, the in-process
/// fallback flag, and the crash policy — so the shell can say,
/// per tab, whether the renderer is confined, degraded, or
/// dead, instead of the state living only in log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SandboxState {
    /// No report yet (a fresh out-of-process tab, before the
    /// child's first report) — nothing to show.
    Unknown,
    /// All layers landed and the self-test passed: the renderer
    /// is confined. Nothing to show.
    Sandboxed,
    /// A layer did not land: the renderer runs, but degraded.
    Degraded,
    /// The escape hatch is in use (`--no-sandbox` /
    /// `PLUTO_NO_SANDBOX=1`): the renderer runs unconfined.
    Disabled,
    /// The layers landed but the self-test proved a restriction
    /// does not hold: the sandbox cannot be trusted.
    SelfTestFailed,
    /// The renderer runs in-process (spawn fallback): no
    /// sandbox at all, and no report will ever arrive.
    InProcess,
    /// Three crashes in 60 s: the restart policy left the tab
    /// dead until Reload.
    Dead,
}

/// One sandbox / renderer-lifecycle transition, recorded per
/// tab (record 125, M10 Rec 3) so a degraded-mode change is a
/// durable record on the tab — not a log line that scrolls
/// away. The log is capped (see [`Tab::record_sandbox_event`]);
/// the status bar shows the latest state derived from it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SandboxEvent {
    /// The escape hatch is in use for this tab.
    SandboxDisabled,
    /// A load-bearing (or any) layer did not land: the names
    /// that are OFF.
    Degraded { off: Vec<String> },
    /// The self-test failed: the probe names that failed.
    SelfTestFailed { checks: Vec<String> },
    /// The renderer fell back to the in-process worker.
    InProcessFallback,
    /// The renderer died (clean EOF, IPC failure, spawn
    /// failure, or a respawn failure): the bridge's reason.
    RendererCrashed { reason: String },
    /// The watchdog killed an unresponsive renderer: the
    /// bridge's reason (always starts "renderer unresponsive
    /// (watchdog").
    WatchdogKill { reason: String },
    /// A fresh renderer reported in after a crash: the tab
    /// recovered on the next navigation.
    RendererRespawned,
}

struct Tab {
    /// Shell-assigned id, echoed by the worker (never hardcoded 0).
    id: u64,
    /// Record 171 (no-JS mode): whether this tab's renderer
    /// runs JavaScript, captured from the setting when the tab
    /// was created. Fixed for the tab's life — toggling the
    /// setting affects new tabs, never a live renderer.
    javascript: bool,
    /// Web or chrome tab (see `TabKind`).
    kind: TabKind,
    /// The tab's compositor holder (Stage 4 #3): the last-good
    /// display list, its resource table, and the scroll offset.
    compositor: Compositor,
    /// The tab's renderer command channel, once its subscription
    /// starts it (`RendererReady`). `None` until then.
    renderer_tx: Option<CommandSender>,
    /// The tab's decoded resources, accumulated from the
    /// worker's `ResourceReady` frames (Stage 11 Rec 1): the
    /// display list validates against this table, never against
    /// the (empty) table in the submit message. Held as an `Arc`
    /// so a submit clones the pointer, not the pixels; a
    /// `ResourceReady` insert uses `Arc::make_mut` (one map copy
    /// per insert batch after a submit — the M5 broker moves
    /// resources to shared memory and removes this copy).
    resources: Arc<ResourceTable>,
    /// The latest decoded video frame per `<video>` element
    /// (Stage 16 Phase 1, Rec 1): keyed by the frame's
    /// `element_id`, holding exactly one frame per element — a
    /// new frame overwrites the old one, so a slow shell never
    /// accumulates a backlog (the drop policy lives here and in
    /// `pluto_media::FrameChannel`). No `<video>` element exists
    /// yet (Phase 2), so nothing reads this map today; the shell
    /// accepts and stores frames now so the channel is live
    /// before the first element paints. Staleness is enforced
    /// worker-side, like `ResourceReady` (the worker drops stale
    /// epochs before sending).
    video_frames: std::collections::HashMap<u64, pluto_ipc::VideoFrame>,
    /// Frame-blob ids whose RGBA pixels changed since the last
    /// presented primitive (Stage 16, M8 Phase 2, Rec 5):
    /// the shell converts each presented YUV frame into the
    /// tab's live resource table and marks its blob id here;
    /// the viewport drains the set in `prepare()` and calls
    /// `PaintRenderer::advance_image_frame` for each id, so
    /// the GPU re-uploads just that texture. Shared with the
    /// viewport by `Arc<Mutex>` — the primitive must be
    /// `Send + Sync`, so `Rc<RefCell>` cannot ride in it.
    video_dirty: Arc<std::sync::Mutex<HashSet<ResourceId>>>,
    /// Minimal session history (R17), per tab: every committed
    /// entry, in order, plus the index of the current entry.
    /// Address-bar navigation and link clicks push entries (in
    /// `DidCommit`); Back/Forward move the index and navigate
    /// with `history_nav` set, so the commit they cause does not
    /// push a duplicate. Stage 16 Phase 3, Rec 8 (finisher):
    /// entries carry the page's `history.state` JSON and the
    /// scroll the page was left at, so a traversal restores both
    /// and the worker fires `popstate` after the commit.
    /// `:visited` reads the same committed URLs worker-side — the
    /// worker's set and this history hold the same URLs, with no
    /// IPC change. Stage 10 Rec 8: `history.json` in the profile
    /// (newest 50) is saved on every push of the ACTIVE tab only
    /// — per-tab persistence is a follow-up, so a background tab's
    /// history does not survive a restart.
    history: Vec<HistoryEntry>,
    history_index: usize,
    history_nav: bool,
    /// The scroll to restore once the traversed / reloaded page's
    /// list lands (Stage 16 Phase 3, Rec 8 — finisher): applied in
    /// the `SubmitDisplayList` arm, when the new list's max-scroll
    /// is known — a plain `set_scroll` at commit time would clamp
    /// against the OLD page's bounds.
    pending_scroll_restore: Option<(f32, f32)>,
    /// WebSocket pumps for this tab (Stage 16 Phase 3, Rec 11 —
    /// finisher): `socket_id` → the broker pump's command sender.
    /// A socket's events are routed back to this tab's renderer.
    ws_commands: std::collections::HashMap<u64, tokio::sync::mpsc::Sender<crate::broker::WsCommand>>,
    /// The Settings page's draft state (settings-as-a-tab-page,
    /// 2026-11-29): `Some` only on a settings tab. Only the
    /// homepage is a draft — it validates as it is typed; theme,
    /// search provider, tab placement, and the bookmarks-bar
    /// checkbox apply and persist immediately, so they read
    /// straight off the shell.
    settings_draft: Option<SettingsDraft>,
    /// The new-tab page's search/address draft.
    newtab_query: String,
    /// The page title, from the worker's `TitleChanged` (Stage
    /// 11 Rec 8); the URL until the first title arrives. Shown
    /// in the tab strip and, for the active tab, the window title.
    title: String,
    /// The favicon's resource id in this tab's table (Stage 11
    /// Rec 7), if the site has one.
    favicon_id: Option<ResourceId>,
    /// Favicons this tab already knows, by serialized origin
    /// (Record 93): the site favicon's resource id when the
    /// origin has one, `None` when the last attempt failed.
    /// Record 159: the worker re-reports on every commit (adopt
    /// a scanner-fetched icon, retry a failed one), so this map
    /// is only the instant-restore cache for navigation start —
    /// a remembered `None` is overwritten by the next commit's
    /// retry, never a session blacklist.
    favicon_by_origin: std::collections::HashMap<String, Option<ResourceId>>,
    /// Record 159: the tab's captured thumbnail for the hover
    /// preview, shared with the viewport (capture runs in
    /// `Primitive::prepare`; see `viewport::ThumbnailSlot`).
    thumbnail: SharedThumbnail,
    /// The address bar's text for this tab.
    url_input: String,
    /// Record 179: the user has typed an unsubmitted address
    /// (differs from the committed URL's display form). Worker
    /// events (a stale `DidCommit`, `pushState`) must not
    /// clobber the typed text, and a captured Enter while this
    /// is set navigates even if the text input lost focus
    /// (Joel: typed digg.com / clicktheredbutton.com, nothing
    /// happened, tab kept the old page).
    url_input_dirty: bool,
    /// The committed URL for this tab.
    active_url: String,
    /// The status line's text for this tab.
    status: String,
    /// A navigation that arrived before the tab's worker started
    /// (the first load), flushed on `RendererReady`.
    pending_url: Option<String>,
    /// Document-load progress, if a load is in flight (Stage 11
    /// Rec 9): bytes received vs `Content-Length` (`None` =
    /// indeterminate). Cleared on commit.
    progress: Option<(u64, Option<u64>)>,
    /// When the last `LoadProgress` event landed (record 158):
    /// the glow's stale-progress settle reads it — progress
    /// that stops moving without a commit clearing it settles
    /// the glow instead of freezing the arc mid-animation.
    progress_at: Option<std::time::Instant>,
    /// The tab's console lines (Stage 17, M9 stages 1–2): the
    /// `(level, message)` pairs the worker drains once per tick
    /// (`RendererToBrowser::ConsoleLines`), plus the DevTools
    /// REPL's own echo (`> source`, level `""`) and result
    /// lines (level `""`). Page output is untrusted plain text
    /// — rendered as text, never as markup, never evaluated.
    /// Capped at [`CONSOLE_LINES_CAP`] (oldest evicted); the
    /// DevTools panel shows the active tab's buffer.
    console_lines: Vec<(String, String)>,
    /// The inspector's epoch (Stage 18, M9 stage 3): the latest
    /// worker `nav_epoch` this tab knows — bumped when the
    /// shell sends `CommitNavigation` for this tab, and adopted
    /// from inspector answers that carry a newer epoch. An
    /// answer with an older epoch is stale and dropped (the
    /// worker bumps its epoch on worker-side navigations too —
    /// a link click — so the shell learns the new epoch from
    /// the answer, never from its own sends alone).
    inspector_epoch: u64,
    /// The navigation epoch the tab's current document
    /// belongs to (Google hunt 2026-11-28): adopted from
    /// `DidCommit`. A `TitleChanged` whose epoch is older than
    /// this is stale and dropped.
    nav_epoch: u64,
    /// The navigation epoch the tab's current title belongs
    /// to (Google hunt 2026-11-28): set when a `TitleChanged`
    /// for that epoch is accepted. `DidCommit` only clobbers
    /// the title with the URL when no title for its epoch has
    /// arrived yet — otherwise the commit would overwrite a
    /// good title with the URL.
    title_epoch: u64,
    /// The inspector's lazily loaded tree (Stage 18): the node
    /// asked for (`None` = root) → its children, one query per
    /// expansion. Only ever the current document's nodes —
    /// navigation clears it.
    inspector_children: std::collections::HashMap<Option<u64>, Vec<pluto_ipc::DevToolsNodeSummary>>,
    /// The inspector's expanded node ids (Stage 18).
    inspector_expanded: HashSet<u64>,
    /// The inspector's selected node id (Stage 18), if any.
    inspector_selected: Option<u64>,
    /// The selected node's details (Stage 18), if the worker
    /// answered — tag, attributes, computed style, box.
    inspector_details: Option<InspectorNodeDetails>,
    /// The selected node is gone from the document (Stage 18):
    /// its inspect answer came back with the empty tag. The
    /// panel shows "node no longer in the document" instead
    /// of trusting a dead id.
    inspector_gone: bool,
    /// Draft values for matched-rule edits (Stage 19, M9 stage
    /// 4): (rule index in the current matched list, property)
    /// -> the text typed in the value input, not yet submitted.
    /// The rule index is only meaningful against the current
    /// details, so the map is cleared whenever the details are
    /// replaced, the selection changes, or the inspector is
    /// cleared — a stale index must never apply to a different
    /// rule's property.
    devtools_style_drafts: std::collections::HashMap<(usize, String), String>,
    /// Per-layer sandbox results from the child's
    /// `SandboxReport` (Stage 13 Rec 12a): empty until the first
    /// report arrives (in-process tabs never report).
    sandbox_layers: Vec<(String, bool)>,
    /// The child's sandbox self-test probe results (record 125,
    /// M10 Rec 3): empty until the first report arrives, and
    /// empty when the sandbox is disabled (nothing to test).
    /// A `false` entry means the restriction the probe checks
    /// does not hold — the sandbox cannot be trusted even when
    /// every layer reports landed.
    sandbox_self_test: Vec<(String, bool)>,
    /// The tab's renderer runs in-process (record 125, M10 Rec
    /// 3): set when the bridge reports `RendererMode` after
    /// falling back to the in-process worker. An in-process tab
    /// is unsandboxed and never sends a `SandboxReport`.
    renderer_in_process: bool,
    /// Sandbox / renderer-lifecycle transitions, newest last
    /// (record 125, M10 Rec 3): degraded reports, self-test
    /// failures, crashes, watchdog kills, respawns, and the
    /// in-process fallback — capped at 8, so the record stays
    /// small and the latest transition is always present.
    sandbox_events: Vec<SandboxEvent>,
    /// Sad-tab state (Stage 13 Rec 12c): set on
    /// `RendererCrashed`, cleared on the next successful
    /// navigation or Reload.
    crashed: bool,
    /// Times of recent crashes (pruned to the last 60 s): three
    /// or more makes the tab `dead` — the restart policy.
    crash_times: Vec<std::time::Instant>,
    /// The last crash's reason, for the status line.
    crash_reason: String,
    /// Restart policy: three crashes in 60 s. While dead, only
    /// Reload may navigate this tab; other navigations are
    /// blocked with a status message until the user reloads.
    dead: bool,
    /// The cursor shape the worker last asked for (Stage 25):
    /// the page's shape under the pointer — `Default` (arrow)
    /// until the first `CursorChanged` arrives. The viewport
    /// reads it on every `view()` and mirrors it through
    /// `mouse_interaction`. Reset on `DidCommit` (a new
    /// document has no hover yet).
    cursor_kind: pluto_ipc::CursorKind,
    /// Whether this tab is frozen (record 110): its state is on
    /// disk and its renderer is shut down. Frozen tabs show a
    /// ❄ in the strip and a frozen-blue fill over the page.
    frozen: bool,
    /// This tab's page-zoom factor (record 141, M10 Rec 7): 1.0
    /// is unzoomed. The shell owns it — the worker mirrors it
    /// (`TabState::zoom`) after a `SetZoom`, and the compositor
    /// divides its list-derived max-scroll by it. Set from the
    /// per-origin store on navigation (see `DidCommit`), from
    /// the frozen state on unfreeze, and by the zoom actions
    /// below; a frozen tab keeps its factor with no worker to
    /// tell, and the next `RendererReady` re-syncs it.
    zoom: f32,
    /// The freeze animation's progress, 0.0 (unfrozen) ..= 1.0
    /// (fully frozen): the glow sweeps the tab while it rises
    /// and the frozen-blue fill fades in with it; unfreezing
    /// runs it back down. Animated by the freeze ticker.
    freeze_progress: f32,
    /// The state saved to disk at freeze time (the durable copy
    /// is the file under `frozen-tabs/`; this is the in-memory
    /// twin unfreeze restores from). `None` unless frozen.
    frozen_state: Option<frozen::FrozenTabState>,
    /// This browsing context's name (`window.name`, record 107):
    /// set by script, or by the `window.open` target that
    /// created this tab. A later `window.open(url, name)` reuses
    /// the tab with this name instead of opening a new one.
    name: Option<String>,
    /// Whether this tab was opened by script (`window.open`,
    /// record 107): only script-opened tabs close on
    /// `window.close()` / `WindowProxy.close()` — a close ask
    /// for a user-opened tab is a no-op.
    script_opened: bool,
    /// The opener to tell this tab's worker at creation (record
    /// 107): `(opener_tab_id, noopener)`, flushed as
    /// `BrowserToRenderer::SetOpener` on `RendererReady`,
    /// before the first `CommitNavigation`. `None` = no pending
    /// opener (a user-opened tab, or a restarted worker — the
    /// opener survives restarts worker-side, so it is never
    /// re-sent).
    pending_opener: Option<(Option<u64>, bool)>,
    /// Suppress the `Referer` on this tab's next navigation
    /// (record 116): set when the tab was opened / navigated
    /// by a `window.open` with `noreferrer`, consumed by the
    /// next `CommitNavigation` send (`commit_tab` or the
    /// `RendererReady` flush) and cleared there, so it fires
    /// exactly once — the new tab's first fetch, never a later
    /// reload or traversal.
    pending_no_referrer: bool,
    /// Tab context menu (Erin, 2026-12-24): pinned tabs sort
    /// to the strip's front and wear a pin in the chip.
    pinned: bool,
    /// Muted state from the tab menu. No audio pipeline
    /// reaches the shell yet, so this is the durable tab
    /// state + chip marker the audio path will read.
    muted: bool,
    /// Tab group id (`Add Tab to New Group`), if grouped.
    group: Option<u64>,
    /// Multi-selected via `Select All Tabs` (chip check).
    selected: bool,
}

impl Tab {
    /// A fresh tab for `url` (not yet navigated — the
    /// subscription starts its renderer, and `pending_url` is
    /// flushed on `RendererReady`). A blank tab (`about:blank`,
    /// Erin 2026-12-16) is a local new-tab page, not a load: no
    /// pending navigation is ever flushed, no fetch, no loading
    /// status/progress — it just sits empty until the user
    /// types a URL, which navigates normally via `commit_tab`.
    fn new(id: u64, url: String) -> Self {
        let blank = url == "about:blank";
        let kind = match url.as_str() {
            NEW_TAB_URL => TabKind::NewTab,
            WELCOME_URL => TabKind::Welcome,
            _ => TabKind::Web,
        };
        let internal = kind != TabKind::Web;
        Self {
            id,
            javascript: true,
            kind,
            compositor: Compositor::new(),
            renderer_tx: None,
            resources: Arc::new(ResourceTable::new()),
            video_frames: std::collections::HashMap::new(),
            video_dirty: Arc::new(std::sync::Mutex::new(HashSet::new())),
            history: Vec::new(),
            history_index: 0,
            history_nav: false,
            pending_scroll_restore: None,
            ws_commands: std::collections::HashMap::new(),
            title: match kind {
                TabKind::NewTab => "New Tab".to_string(),
                TabKind::Welcome => "Welcome to Pluto".to_string(),
                _ if blank => "New Tab".to_string(),
                _ => url.clone(),
            },
            favicon_id: None,
            favicon_by_origin: std::collections::HashMap::new(),
            thumbnail: Arc::new(std::sync::Mutex::new(ThumbnailSlot::default())),
            url_input: address_display(&url).to_string(), // Record 161: a new tab's about:blank shows as an empty bar.
            url_input_dirty: false,
            active_url: url.clone(),
            status: if blank || internal {
                String::new()
            } else {
                format!("Loading {url}…")
            },
            pending_url: if blank || internal { None } else { Some(url) },
            progress: None,
            progress_at: None,
            console_lines: Vec::new(),
            settings_draft: None,
            newtab_query: String::new(),
            inspector_epoch: 0,
            nav_epoch: 0,
            title_epoch: 0,
            inspector_children: std::collections::HashMap::new(),
            inspector_expanded: HashSet::new(),
            inspector_selected: None,
            inspector_details: None,
            inspector_gone: false,
            devtools_style_drafts: std::collections::HashMap::new(),
            sandbox_layers: Vec::new(),
            sandbox_self_test: Vec::new(),
            renderer_in_process: false,
            sandbox_events: Vec::new(),
            crashed: false,
            crash_times: Vec::new(),
            crash_reason: String::new(),
            dead: false,
            cursor_kind: pluto_ipc::CursorKind::Default,
            frozen: false,
            zoom: 1.0,
            freeze_progress: 0.0,
            frozen_state: None,
            name: None,
            script_opened: false,
            pending_opener: None,
            pending_no_referrer: false,
            pinned: false,
            muted: false,
            group: None,
            selected: false,
        }
    }

    /// The tab's renderer sandbox state (record 125, M10 Rec 3):
    /// derived from the child's report, the in-process fallback
    /// flag, and the crash policy. Priority is deliberate — a
    /// dead tab is dead whatever its last report said, and an
    /// in-process tab is unsandboxed even though no report ever
    /// arrives for it.
    fn sandbox_state(&self) -> SandboxState {
        if self.dead {
            return SandboxState::Dead;
        }
        if self.renderer_in_process {
            return SandboxState::InProcess;
        }
        if self
            .sandbox_layers
            .iter()
            .any(|(name, ok)| name == "sandbox-disabled" && !*ok)
        {
            return SandboxState::Disabled;
        }
        if self.sandbox_self_test.iter().any(|(_, ok)| !*ok) {
            return SandboxState::SelfTestFailed;
        }
        if self.sandbox_layers.is_empty() {
            return SandboxState::Unknown;
        }
        if self.sandbox_layers.iter().any(|(_, ok)| !*ok) {
            return SandboxState::Degraded;
        }
        SandboxState::Sandboxed
    }

    /// The sandbox suffix for the status bar (record 125, M10
    /// Rec 3): `Some` exactly when the state is something the
    /// user must see — degraded, disabled, a failed self-test,
    /// or in-process. `None` for sandboxed (clean), unknown (no
    /// report yet), and dead (the status line already says the
    /// tab is dead and Reload is the only way out).
    fn sandbox_status_suffix(&self) -> Option<String> {
        match self.sandbox_state() {
            SandboxState::Degraded => {
                let off: Vec<&str> = self
                    .sandbox_layers
                    .iter()
                    .filter(|(_, ok)| !*ok)
                    .map(|(name, _)| name.as_str())
                    .collect();
                Some(format!("sandbox degraded: {} OFF", off.join(", ")))
            }
            SandboxState::Disabled => {
                Some("sandbox DISABLED — renderer unconfined".to_string())
            }
            SandboxState::SelfTestFailed => {
                let checks: Vec<&str> = self
                    .sandbox_self_test
                    .iter()
                    .filter(|(_, ok)| !*ok)
                    .map(|(name, _)| name.as_str())
                    .collect();
                // Record 179: `seccomp-ptrace` failing in LOG
                // mode (PLUTO_SANDBOX_LOG=1 in the renderer) is
                // expected — the filter logs, not blocks — and
                // the renderer now reports that mode explicitly.
                // Say which it is; never hide either: LOG mode
                // is still an unenforced sandbox, and a ptrace
                // failure WITHOUT log mode (Joel's box, env
                // unset) is a filter that is not enforcing.
                let log_mode = self
                    .sandbox_self_test
                    .iter()
                    .any(|(name, ok)| name == "seccomp-log-mode" && *ok);
                if log_mode && checks == ["seccomp-ptrace"] {
                    Some(
                        "sandbox LOG mode (PLUTO_SANDBOX_LOG=1): seccomp logging, not enforcing"
                            .to_string(),
                    )
                } else {
                    Some(format!("sandbox self-test failed: {}", checks.join(", ")))
                }
            }
            SandboxState::InProcess => {
                Some("renderer running in-process (unsandboxed)".to_string())
            }
            SandboxState::Sandboxed | SandboxState::Unknown | SandboxState::Dead => None,
        }
    }

    /// Record one sandbox / renderer-lifecycle transition on
    /// this tab (record 125, M10 Rec 3), keeping the last 8 —
    /// the record stays small, and the latest transition is
    /// always present for the status bar and for tests.
    fn record_sandbox_event(&mut self, event: SandboxEvent) {
        self.sandbox_events.push(event);
        if self.sandbox_events.len() > 8 {
            self.sandbox_events.remove(0);
        }
    }

    /// A fresh tab opened by script (`window.open`, record 107):
    /// like `Tab::new`, but marked script-opened (so
    /// `window.close()` may close it), named when the open
    /// carried a named target, and carrying the opener to flush
    /// to its worker on `RendererReady`.
    fn new_script_opened(
        id: u64,
        url: String,
        name: Option<String>,
        opener: (Option<u64>, bool),
    ) -> Self {
        let blank = url == "about:blank";
        let mut tab = Self::new(id, url);
        if blank {
            // A script-opened blank tab still needs its document
            // loaded (opener scripting, document.write) — unlike
            // a user new tab, it is a real local navigation.
            tab.title = "about:blank".to_string();
            tab.status = "Loading about:blank…".to_string();
            tab.pending_url = Some("about:blank".to_string());
        }
        tab.script_opened = true;
        tab.name = name;
        tab.pending_opener = Some(opener);
        tab
    }

    /// A fresh Settings page tab (settings-as-a-tab-page,
    /// 2026-11-29): titled "Settings", showing
    /// `about:settings` in the address bar, with no worker to
    /// start (`pending_url` is `None`, so no navigation is ever
    /// flushed to it) and no history. The homepage draft is
    /// prefilled with the saved homepage, like the old dialog
    /// did when it opened.
    fn new_settings(id: u64, homepage: &str) -> Self {
        let mut tab = Self::new(id, SETTINGS_URL.to_string());
        tab.kind = TabKind::Settings;
        tab.title = "Settings".to_string();
        tab.status = "Settings".to_string();
        tab.pending_url = None;
        tab.settings_draft = Some(SettingsDraft::new(homepage));
        tab
    }

    /// A frozen tab restored at startup (record 120,
    /// session-restore): the tab from a saved `FrozenTabState` —
    /// frozen, fill fully up, title/URL/scroll/history from disk,
    /// and no pending navigation (the renderer stays idle until
    /// the tab is unfrozen, exactly like a tab frozen
    /// mid-session). `state.tab_id` must already be the tab's
    /// id — the caller reassigns it when the saved id collides
    /// with a live tab.
    fn new_frozen(id: u64, state: frozen::FrozenTabState) -> Self {
        let mut tab = Self::new(id, state.url.clone());
        tab.title = state.title.clone();
        tab.url_input = address_display(&state.url).to_string();
        tab.active_url = state.url.clone();
        tab.status = "Tab frozen — press Ctrl+Shift+F to unfreeze".to_string();
        tab.pending_url = None;
        tab.history = state
            .history
            .iter()
            .map(|entry| HistoryEntry {
                url: entry.url.clone(),
                state_json: None,
                scroll: entry.scroll,
                title: entry.title.clone(),
            })
            .collect();
        tab.history_index = tab.history.len().saturating_sub(1);
        tab.frozen = true;
        tab.freeze_progress = 1.0;
        // Record 141 (M10 Rec 7): restore the frozen zoom — and
        // keep the compositor in step, so the scroll maximum and
        // the shader's scroll uniform use it from the first
        // frame after unfreeze.
        tab.zoom = state.zoom;
        tab.compositor.set_zoom(state.zoom);
        tab.frozen_state = Some(state);
        tab
    }

    /// Whether this tab is the Settings page tab.
    fn is_settings(&self) -> bool {
        self.kind == TabKind::Settings
    }
    fn is_new_tab(&self) -> bool { self.kind == TabKind::NewTab }
    fn is_welcome(&self) -> bool { self.kind == TabKind::Welcome }
    /// Shell-widget page (settings/new-tab/welcome): no worker.
    fn is_internal(&self) -> bool { self.kind != TabKind::Web }

    /// Append console lines, evicting the oldest past
    /// [`CONSOLE_LINES_CAP`] (Stage 17, M9 stages 1–2).
    fn push_console_lines(&mut self, lines: Vec<(String, String)>) {
        self.console_lines.extend(lines);
        let excess = self.console_lines.len().saturating_sub(CONSOLE_LINES_CAP);
        if excess > 0 {
            self.console_lines.drain(..excess);
        }
    }
}

/// One user-added/edited new-tab shortcut tile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NewTabTile { title: String, url: String }

/// The tile add/edit form state (plus tile / ✎ on a tile).
#[derive(Debug, Clone)]
struct TileEditor {
    /// URL being edited; `None` = adding a new tile.
    original: Option<String>,
    title: String,
    url: String,
    error: Option<String>,
}

/// Top-5 most visited (title,url) from history records:
/// count desc, then most recent. Internal pages excluded.
fn most_visited(records: &[HistoryRecord]) -> Vec<(String, String)> {
    let mut stats: Vec<(String, String, usize, usize)> = Vec::new();
    for (i, r) in records.iter().enumerate() {
        if !(r.url.starts_with("http://") || r.url.starts_with("https://")) { continue; }
        if let Some(e) = stats.iter_mut().find(|e| e.1 == r.url) {
            e.2 += 1; e.3 = i;
            if let Some(t) = &r.title { if !t.is_empty() { e.0 = t.clone(); } }
        } else {
            let title = r.title.clone().filter(|t| !t.is_empty())
                .unwrap_or_else(|| tile_host(&r.url));
            stats.push((title, r.url.clone(), 1, i));
        }
    }
    stats.sort_by(|a, b| b.2.cmp(&a.2).then(b.3.cmp(&a.3)));
    stats.into_iter().take(5).map(|(t, u, _, _)| (t, u)).collect()
}

fn tile_host(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
        .trim_start_matches("www.").to_string()
}

/// The bookmark dialog's draft state (follow-up UI work,
/// 2026-11-27; Firefox-style restyle, bookmarks round
/// 2026-11-28): the star opens this instead of toggling. The
/// name is editable; the favicon is clickable to pick a custom
/// image. Nothing is written to the store until Save.
#[derive(Debug, Clone)]
struct BookmarkDialog {
    /// The page URL as opened (the bookmark's identity — the
    /// editable `url` below may differ from it).
    original_url: String,
    /// The editable bookmark URL, prefilled with the page URL.
    url: String,
    /// The editable bookmark name, prefilled with the page title
    /// (or the stored title when editing).
    name: String,
    /// The editable tags field, as typed: comma-separated.
    tags: String,
    /// The editable keyword field, as typed: a single word.
    keyword: String,
    /// Whether the tags chevron dropdown is open.
    show_tags: bool,
    /// The custom favicon picked in this dialog, if any: decoded
    /// pixels for display plus the raw file bytes to persist on
    /// Save. `None` means "keep whatever favicon the bookmark
    /// already has (or the site's, for a new bookmark)".
    custom_favicon: Option<(pluto_paint::DecodedImage, Vec<u8>)>,
    /// True when the page was already bookmarked when the dialog
    /// opened — Save edits it in place and a Remove button shows.
    editing: bool,
    /// The last file-pick failure, shown in the dialog.
    error: Option<String>,
}

impl BookmarkDialog {
    /// Open the dialog for `url`: prefill the name with the
    /// stored title when the page is already bookmarked
    /// (`existing`), else with the current page `title`; tags
    /// and keyword prefill from the stored bookmark when
    /// editing, else empty.
    fn new(url: &str, title: &str, existing: Option<&Bookmark>) -> Self {
        let (name, tags, keyword, editing) = match existing {
            Some(bookmark) => (
                bookmark.title.clone(),
                bookmark.tags.join(", "),
                bookmark.keyword.clone().unwrap_or_default(),
                true,
            ),
            None => (title.to_string(), String::new(), String::new(), false),
        };
        Self {
            original_url: url.to_string(),
            url: url.to_string(),
            name,
            tags,
            keyword,
            show_tags: false,
            custom_favicon: None,
            editing,
            error: None,
        }
    }
}

/// The new-folder dialog's draft state (bookmarks round,
/// 2026-11-28): just a name, prefilled "New folder". Nothing
/// is written until Save.
#[derive(Debug, Clone)]
struct FolderDialog {
    name: String,
}

/// The download prompt dialog's draft state (Record 138, M10
/// Rec 4): opened when a worker offers a download, closed on
/// Save / Save As / Cancel. Nothing is written until Save —
/// the prompt is the gate, and there is no silent auto-save:
/// the default is prompt always. The filename is editable
/// (Save As picks a location instead); for an ELF / script /
/// archive payload the dialog shows the "Keep" warning and the
/// Save button IS the explicit keep (its label says so), so
/// the download cannot complete without the user keeping it.
#[derive(Debug, Clone)]
struct DownloadDialog {
    /// `(tab id, worker download id)` — the manager key, and
    /// the id the accept/cancel answers carry back to the
    /// worker.
    key: crate::downloads::DownloadKey,
    /// The tab that offered the download.
    tab_id: u64,
    /// The worker's download id (echoed in the IPC answers).
    download_id: u64,
    /// The prompt the worker sent (filename + origin + size +
    /// the "Keep" flag).
    prompt: crate::downloads::DownloadPrompt,
    /// The URL the response came from (shown in the dialog).
    url: String,
    /// The editable filename, prefilled with the prompt's —
    /// sanitised again on save, so an edited name cannot
    /// smuggle in a path.
    filename: String,
    /// The last save failure, shown in the dialog.
    error: Option<String>,
}

impl DownloadDialog {
    /// Open the dialog for an offered download: prefill the
    /// filename with the prompt's (sanitised) name.
    fn new(
        key: crate::downloads::DownloadKey,
        tab_id: u64,
        download_id: u64,
        prompt: crate::downloads::DownloadPrompt,
        url: &str,
    ) -> Self {
        DownloadDialog {
            key,
            tab_id,
            download_id,
            filename: prompt.filename.clone(),
            prompt,
            url: url.to_string(),
            error: None,
        }
    }
}

/// The Settings page's draft state (settings round,
/// 2026-11-28; moved from the dialog onto the settings tab,
/// settings-as-a-tab-page 2026-11-29): only the homepage is a
/// draft — it is typed free-form, so it validates as it is
/// typed and only a valid value is saved. Theme, search
/// provider, tab placement, and the bookmarks-bar checkbox apply
/// and persist immediately when clicked, so they read straight
/// off the shell.
#[derive(Debug, Clone)]
struct SettingsDraft {
    /// The homepage field as typed, prefilled with the saved
    /// homepage when the settings tab opens.
    homepage_draft: String,
    /// The validation error for the draft, if it is not a
    /// usable homepage (shown on the page; the saved
    /// homepage is untouched until the draft validates).
    homepage_error: Option<String>,
}

impl SettingsDraft {
    fn new(homepage: &str) -> Self {
        Self {
            homepage_draft: homepage.to_string(),
            homepage_error: None,
        }
    }
}

/// Which DevTools view is showing (Stage 18, M9 stage 3; the
/// Network tab joins in Stage 20, M9 stage 5; the Terminal tab
/// in Stage 21, M9 stage 6): the Elements inspector, the Console
/// (stages 1–2), the network waterfall, or the browser-command
/// terminal. The console renders exactly as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DevToolsView {
    /// The Elements inspector (the default view).
    #[default]
    Elements,
    /// The console + REPL (stages 1–2).
    Console,
    /// The network waterfall (Stage 20, M9 stage 5).
    Network,
    /// The browser-command terminal (Stage 21, M9 stage 6).
    Terminal,
}

impl DevToolsView {
    /// The persisted key for this view.
    pub fn key(self) -> &'static str {
        match self {
            DevToolsView::Elements => "elements",
            DevToolsView::Console => "console",
            DevToolsView::Network => "network",
            DevToolsView::Terminal => "terminal",
        }
    }

    /// The view from a persisted key (`None` = unknown key).
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "elements" => Some(DevToolsView::Elements),
            "console" => Some(DevToolsView::Console),
            "network" => Some(DevToolsView::Network),
            "terminal" => Some(DevToolsView::Terminal),
            _ => None,
        }
    }
}

/// The DevTools console panel's draft state (Stage 17, M9
/// stages 1–2): only the REPL input is a draft — the console
/// lines themselves live per tab (see `Tab::console_lines`),
/// and the panel follows the active tab, so switching tabs
/// shows the new tab's lines with the same input draft.
///
/// Stage 21 (M9 stage 6) adds the dropdown state: the slide
/// progress, the terminal tab's input/log/history, and the
/// resize drag. The persisted height and view live on the shell
/// (`devtools_height_frac`, `devtools_view`) and are handed in
/// by `DevToolsPanel::new` on open.
#[derive(Debug, Clone, Default)]
struct DevToolsPanel {
    /// The REPL input as typed.
    repl_input: String,
    /// The view showing (Stage 18, M9 stage 3).
    view: DevToolsView,
    /// Pick mode (Stage 18): while on, the next `PointerDown`
    /// on the web view is intercepted for a hit-test pick
    /// instead of being forwarded to the page.
    pick_mode: bool,
    /// The Network tab's selected row (Stage 20, M9 stage 5):
    /// (tab id, request id) — the detail below the list shows
    /// that request. The tab id rides along because request
    /// ids are only unique per tab; a switch to another tab
    /// hides the detail instead of showing the wrong tab's
    /// row. `None` means no row selected.
    network_selected: Option<(u64, u64)>,
    /// The slide-down progress (Stage 21): 0.0 = fully hidden,
    /// 1.0 = fully open at `height_frac` of the window height.
    /// The panel is created at 0.0 and the `DevToolsTick`
    /// ticker advances it toward `slide_target` (1.0).
    slide_progress: f32,
    /// The slide target (Stage 21): 1.0 while open. Closing is
    /// instant (the panel is dropped at once, as before) — the
    /// target exists so a reopen mid-slide can reverse it.
    slide_target: f32,
    /// The panel's height as a fraction of the window height
    /// (Stage 21): the persisted value, changed by dragging the
    /// bottom edge.
    height_frac: f32,
    /// A height-resize drag is in progress (Stage 21): the
    /// pointer-move subscription runs only while this is true.
    resizing: bool,
    /// The terminal input as typed (Stage 21).
    terminal_input: String,
    /// The terminal's own output log (Stage 21): plain text
    /// lines — the `$ command` echoes and the commands' output.
    /// Capped at [`TERMINAL_LINES_CAP`], oldest evicted; the
    /// tab's console lines are a separate buffer, untouched by
    /// the terminal's Clear.
    terminal_lines: Vec<String>,
    /// The terminal's submitted lines, oldest first (Stage 21):
    /// Up/Down walks them. In-memory only — never persisted.
    terminal_history: Vec<String>,
    /// The history entry being shown (Stage 21): `None` means
    /// the draft, `Some(i)` the i-th history line.
    terminal_history_index: Option<usize>,
    /// The terminal input is the focused widget, as far as the
    /// shell can tell (Stage 21): set when the user types in
    /// it, cleared when they type anywhere else. Tab and
    /// Up/Down complete / walk history only while this is true
    /// — the shell has no focus-change message, so a click
    /// away without typing leaves it stale (see the Stage 21
    /// note in ARCHITECTURE.md).
    terminal_focused: bool,
}

/// The open find-in-page bar (Record 140, M10 Rec 6): one bar
/// for the whole window, following the active tab. `query` is
/// the text in the input; `total` / `current` are the last
/// `FindResults` for the query on `tab_id` (`total: None`
/// means no search has run yet for the current query — the bar
/// shows no count). `case_sensitive` / `whole_word` are the
/// search options. The bar survives a tab switch with its
/// query, and the results survive too — after a switch the
/// count goes blank (it belongs to the old tab's document) and
/// reappears when switching back, its matches still live
/// worker-side; a navigation commit clears the results, since
/// the document is new.
#[derive(Debug, Clone)]
struct FindBarState {
    query: String,
    total: Option<usize>,
    current: Option<usize>,
    case_sensitive: bool,
    whole_word: bool,
    tab_id: u64,
}

impl DevToolsPanel {
    /// Open a panel at the persisted height and view (Stage 21):
    /// the slide starts hidden and animates open.
    fn new(height_frac: f32, view: DevToolsView) -> Self {
        Self {
            view,
            slide_progress: 0.0,
            slide_target: 1.0,
            height_frac,
            ..Default::default()
        }
    }

    /// Append one terminal line, evicting the oldest past
    /// [`TERMINAL_LINES_CAP`] (Stage 21).
    fn push_terminal_line(&mut self, line: String) {
        self.terminal_lines.push(line);
        let excess = self
            .terminal_lines
            .len()
            .saturating_sub(TERMINAL_LINES_CAP);
        if excess > 0 {
            self.terminal_lines.drain(..excess);
        }
    }

    /// Append a command's (possibly multi-line) output, one
    /// terminal line per line (Stage 21).
    fn push_terminal_lines(&mut self, output: &str) {
        for line in output.lines() {
            self.push_terminal_line(line.to_string());
        }
        if output.is_empty() {
            self.push_terminal_line(String::new());
        }
    }
}

impl DevToolsPanel {
    /// Toggle the Network tab's selected row (Stage 20, M9
    /// stage 5): clicking a row selects it, re-clicking the
    /// same row deselects it, clicking another row moves the
    /// selection. A free method on the panel (not inline in
    /// `update()`) so the shell tests can drive the toggle
    /// without constructing a whole browser.
    fn toggle_network_selection(&mut self, tab_id: u64, request_id: u64) {
        let selected = Some((tab_id, request_id));
        self.network_selected = if self.network_selected == selected {
            None
        } else {
            selected
        };
    }
}

/// Which bookmarks-bar context menu is open, if any
/// (bookmarks round, 2026-11-28): the generic bar menu, or the
/// menu for one bookmark chip / folder chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMenuSub { Move, Share, Send, CloseMultiple }

#[derive(Debug, Clone, PartialEq, Eq)]
enum BarContextMenu {
    /// Right-click on empty bar space (or the pencil).
    Bar,
    /// Right-click on a bookmark chip.
    Bookmark { url: String },
    /// Right-click on a folder chip.
    Folder { id: String },
}

/// One entry in the bookmarks bar, in store order (bookmarks
/// round, 2026-11-28): a bookmark chip or a folder chip. The
/// bar reads the store, never a hardcoded list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BarEntry {
    Bookmark { title: String, url: String },
    Folder { id: String, name: String },
}

pub struct PlutoBrowser {
    core: Core,
    /// The tabs, in strip order (Stage 11 Rec 4). Exactly one
    /// is active; switching swaps the compositor with no
    /// re-fetch and no re-layout.
    tabs: Vec<Tab>,
    active_tab: usize,
    /// The next shell-assigned tab id.
    next_tab_id: u64,
    /// Last viewport sent to the workers (CSS px, logical — the page
    /// area of the window). Starts at the default window size; the
    /// viewport widget corrects it on the first frame.
    viewport: (f32, f32),
    /// Whether the window is focused (Stage 8 Rec 1). Focus is
    /// the shell's proxy for visibility in a single-window shell:
    /// an unfocused window produces no frames and no display
    /// lists (the worker still runs JS timers), and the flag is
    /// re-synced to a restarted worker on `RendererReady`.
    visible: bool,
    /// Whether the OS / desktop theme is dark (M6 Phase 3, Rec
    /// 12): read from libcosmic at startup, updated by the
    /// `system_theme_*_update` hooks, and forwarded to every
    /// tab's worker as `SetTheme` — the workers restyle against
    /// it (never a refetch).
    dark_theme: bool,
    /// The persisted bookmarks (nav feature): toggled by the
    /// star, shown on the bookmarks bar and in the add/edit
    /// dialog.
    bookmarks: BookmarkStore,
    /// The persisted visit log (record 168): append-merge
    /// store bound to the profile, fed by active-tab commits,
    /// titles, and push/replaceState. Replaces saving the
    /// active tab's session list whole, which erased other
    /// tabs'/windows' visits.
    history_store: HistoryStore,
    /// The persisted per-origin page zoom (record 141, M10 Rec
    /// 7): loaded once at startup, saved whenever a zoom
    /// changes. The tab owns its current factor; this is the
    /// durable copy `DidCommit` consults on navigation.
    zoom_store: zoom::ZoomStore,
    /// The shell preferences as loaded / last saved (record
    /// 173): the merge baseline `save_prefs` diffs against,
    /// so this window only replays fields it actually
    /// changed over `preferences.json` instead of clobbering
    /// another window's changes with its whole snapshot.
    prefs_baseline: ShellPrefs,
    /// Decoded custom favicons, by bookmark URL (follow-up UI
    /// work, 2026-11-27): loaded once at startup from the
    /// profile dir, so the bookmarks bar and the dialog render
    /// without re-reading or re-decoding files every frame.
    bookmark_favicons: std::collections::HashMap<String, pluto_paint::DecodedImage>,
    /// The default tab favicon (Record 93): Pluto's own icon,
    /// decoded once at startup from the bundled asset and
    /// downscaled to favicon size. Every tab shows this until
    /// the loaded page's favicon arrives — and again when the
    /// page has none. `None` only if the bundled asset fails
    /// to decode, in which case the tab falls back to the
    /// site's initial letter, as before.
    default_favicon: Option<pluto_paint::DecodedImage>,
    /// The open bookmark dialog, if any (follow-up UI work,
    /// 2026-11-27): the star opens this instead of toggling.
    bookmark_dialog: Option<BookmarkDialog>,
    /// The shell's download manager (Record 138, M10 Rec 4):
    /// every offered / streaming / saved / cancelled / failed
    /// download, with the temp-file sinks the bytes stream
    /// through. The worker never writes a file; the shell
    /// writes here.
    downloads: crate::downloads::DownloadManager,
    /// The open download prompt dialog, if any (Record 138):
    /// a worker offered a download and the user has not
    /// answered yet. Nothing is written until Save.
    download_dialog: Option<DownloadDialog>,
    /// Whether the bookmarks bar is shown (bookmarks round,
    /// 2026-11-28): toggled by the hamburger menu's "Bookmarks
    /// bar" checkbox, persisted in `preferences.json`.
    show_bookmarks_bar: bool,
    /// Whether wheel scrolling is reversed (record 143, M10
    /// Rec 8): toggled by the settings page's "Reverse
    /// scrolling" checkbox, persisted in `preferences.json`.
    /// Off by default.
    reverse_scrolling: bool,
    /// Record 171 (no-JS mode): whether NEW tabs run
    /// JavaScript, toggled by the settings page's
    /// "JavaScript" checkbox, persisted in
    /// `preferences.json`. On by default; existing tabs keep
    /// the mode they were created with.
    javascript: bool,
    /// Record 174: the global User-Agent mode key
    /// ("pluto"/"chrome"/"firefox") and per-host overrides
    /// ("host=chrome;…"), persisted in `preferences.json`
    /// and applied to pluto-net + the spawn env on change.
    user_agent: String,
    user_agent_overrides: String,
    /// UA Switcher extension: random mode (re-rolled each
    /// launch) + override-for-domain mode, persisted.
    user_agent_random: bool,
    user_agent_override_domain: bool,
    /// Whether the bookmarks bar is in edit mode (bookmarks
    /// round, 2026-11-28): toggled by the pencil at the bar's
    /// far right; chips show a × to remove them, and chip clicks
    /// do not navigate.
    bookmarks_edit_mode: bool,
    /// The open bookmarks-bar context menu, if any (bookmarks
    /// round, 2026-11-28).
    bar_context_menu: Option<BarContextMenu>,
    /// The nested-MouseArea flag (bookmarks round, 2026-11-28):
    /// the bar's right-click area wraps each chip's own
    /// right-click area, and iced delivers the inner message
    /// before the outer one — so a chip right-click sets this
    /// flag, and the outer (background) handler sees it, clears
    /// it, and leaves the chip menu standing. A background
    /// right-click finds it clear and opens the generic menu.
    bar_context_chip: bool,
    /// Open tab right-click menu: strip index + open submenu.
    tab_context_menu: Option<(usize, Option<TabMenuSub>)>,
    /// Closed-tab stack for `Reopen Closed Tab`: (url, title).
    closed_tabs: Vec<(String, String)>,
    next_group_id: u64,
    /// Split view's right pane tab id, if split is on.
    split_tab_id: Option<u64>,
    /// The open folder dropdown, if any (bookmarks round,
    /// 2026-11-28): the id of the folder whose bookmarks are
    /// listed under the bar.
    open_folder: Option<String>,
    /// The open new-folder dialog, if any (bookmarks round,
    /// 2026-11-28).
    folder_dialog: Option<FolderDialog>,
    /// The theme preference (settings round, 2026-11-28):
    /// System follows the OS; Light / Dark force it. The
    /// effective value lives in `dark_theme` (forwarded to
    /// the workers); this is what the user chose.
    theme_pref: ThemePref,
    /// The default homepage (settings round, 2026-11-28):
    /// the page opened at startup and for an empty address
    /// bar. New tabs open a blank page (records 93–94). A
    /// normalized URL, persisted.
    homepage: String,
    /// Whether the first-run welcome page has been shown.
    welcome_seen: bool,
    /// User-added/edited new-tab tiles + hidden most-visited.
    newtab_tiles: Vec<NewTabTile>,
    newtab_removed: Vec<String>,
    tile_editor: Option<TileEditor>,
    tile_favicons: std::collections::HashMap<String, pluto_paint::DecodedImage>,
    /// The default search provider (settings round,
    /// 2026-11-28): address-bar input that is a query rather
    /// than a URL goes to this provider. Persisted.
    search_provider: page::SearchProvider,
    /// The open DevTools console panel, if any (Stage 17, M9
    /// stages 1–2): opened from the hamburger menu's
    /// "DevTools" entry. The panel follows the active tab.
    devtools_panel: Option<DevToolsPanel>,
    /// Whether the spatial canvas view is open (Record 144,
    /// M10 Rec 8, first slice): the zoomable tab view that
    /// replaces the page area. While open the header tab strip
    /// hides — the canvas is the tab view — and closing
    /// returns to the page view with the active tab unchanged.
    /// Never persisted: the canvas restores closed, like the
    /// DevTools panel.
    canvas_open: bool,
    /// The native-Wasm extension host (Record 148, M10 Rec 11):
    /// lazily created on the first `ext` command, so starting
    /// Pluto never pays for the wasmtime engine. `None` until
    /// then.
    ext_host: Option<pluto_ext::ExtensionHost>,
    /// The tab provider the host calls: a snapshot of the real
    /// tabs, refreshed by the shell before every host call
    /// (see `extensions.rs`).
    ext_tabs: std::sync::Arc<crate::extensions::BrowserTabProvider>,
    /// UA Switcher identity provider (snapshot + pending
    /// actions), shared with the extension host.
    ext_identity: std::sync::Arc<crate::extensions::BrowserIdentityProvider>,
    /// The open extension popup, if any: (extension id, native
    /// widget tree). Set by `ext popup` and by the overlay's
    /// widget events; cleared by the popup's Close button and
    /// by navigation.
    open_extension_popup: Option<(String, pluto_ext::NativeWidget)>,
    /// The window's size in logical px (Stage 21, M9 stage 6):
    /// the DevTools dropdown anchors to the address bar, so it
    /// needs the window width — the `viewport` field is the page
    /// area only. Starts at the default window size; corrected
    /// by `WindowResized`.
    window_size: (f32, f32),
    /// The window's display scale (device px per logical px),
    /// from iced's `Rescaled` window event. Sent to every tab
    /// worker (`SetDisplayScale`) so `devicePixelRatio` is
    /// zoom x scale and resolution media queries evaluate
    /// against it; also synced to (re)started workers.
    /// Starts at 1 until the first `Rescaled` lands.
    display_scale: f32,
    /// The header tab strip's horizontal scroll offset in
    /// logical px (record 142): reported by the strip
    /// scrollable's `on_scroll`, so the scroll arrows know
    /// which end is exhausted and the tab preview popup knows
    /// where its tab sits. Starts at 0 (scrolled fully left).
    tab_scroll_offset: f32,
    /// The header tab strip's maximum scroll offset (record
    /// 142): content width minus viewport width, from the same
    /// `on_scroll` report; 0 when everything fits.
    tab_scroll_max: f32,
    /// The tab the mouse is hovering for the preview popup
    /// (record 142): `Some(strip index)` while the cursor is
    /// over a tab chip, else `None`. Cleared whenever the tab
    /// list changes (new / close / select), since indices
    /// shift — the overlay also guards the index, so a stale
    /// value shows nothing instead of the wrong tab.
    tab_preview: Option<usize>,
    /// The window's last reported position in logical px
    /// (record 135): `WindowMoved` updates it. `None` until
    /// the first move — and forever on Wayland, which never
    /// reports a window position.
    window_position: Option<(f32, f32)>,
    /// The last saved window geometry (record 135): loaded
    /// from preferences at startup, updated by the debounced
    /// geometry save, and written back by `save_prefs` so a
    /// preference change never clobbers it.
    window_geometry: Option<WindowGeometry>,
    /// Whether the tracked geometry changed since the last
    /// save (record 135): set by `WindowResized` /
    /// `WindowMoved`, cleared by the geometry save.
    geometry_dirty: bool,
    /// Generation counter for the debounced geometry save
    /// (record 135): each schedule bumps it; a delayed save
    /// whose generation no longer matches is stale and ignored.
    geometry_save_gen: u64,
    /// The DevTools panel's persisted height fraction (Stage
    /// 21): 0.45 of the window height by default; dragging the
    /// panel's bottom edge changes it and persists it.
    devtools_height_frac: f32,
    /// The DevTools panel's persisted view (Stage 21): reopening
    /// restores the last view.
    devtools_view: DevToolsView,
    /// Whether the hamburger menu is open. Opening a list panel
    /// closes the menu; the menu never shows alongside a panel.
    menu_open: bool,
    /// The open History list panel, if any: history from the
    /// active tab's session history.
    panel: Option<Panel>,
    /// The History panel's search query (Record 139, M10 Rec 5):
    /// substring over URLs + titles, case-insensitive; empty
    /// shows the newest 50 unfiltered.
    history_search: String,
    /// Address-bar autocomplete (round B, 2026-12-23): the
    /// history-suggestion dropdown's rows + highlight. Fed by
    /// typing in the address bar from `history_store` (no
    /// network suggestions, no new persistence); dismissed by
    /// Escape, navigation, and tab switches. The typed text
    /// itself stays in the tab's `url_input`, untouched by
    /// highlighting — see `address_suggest`.
    address_suggest: SuggestionState,
    /// The open find-in-page bar, if any (Record 140, M10 Rec
    /// 6): opened by Ctrl+F / the menu's "Find in Page",
    /// closed by Escape / its × button.
    find_bar: Option<FindBarState>,
    /// The address-bar load glow's fade (2026-11-30): `Some(elapsed)`
    /// while the full-outline flash + fade runs after a load
    /// completes — 0.0..0.35 s is the flash, 0.35..1.15 s fades to
    /// transparent (see `address_glow::glow_fade_alpha`). `None`
    /// when the glow is off or is being driven live by a load in
    /// flight. Shell-level, not per-tab: the glow is drawn for
    /// the active tab only.
    address_glow_fade: Option<f32>,
    /// The modifier keys currently held, as of the last key event
    /// (Stage 8 Rec 9): pointer/wheel messages carry no modifiers
    /// of their own, so the shell tracks them here and stamps
    /// them onto every forwarded event.
    modifiers: pluto_ipc::Modifiers,
    /// Which pointer buttons are held, as a bitmask (bit 0 left,
    /// 1 middle, 2 right) — the `buttons` field on pointer moves
    /// (dragging) and on the press/release itself.
    buttons_held: u16,
    /// When the last wheel event arrived (Stage 8 Rec 9): the
    /// shell synthesises the gesture phase from the gap — a first
    /// wheel, or one after >200 ms idle, is `Began`; the rest are
    /// `Changed`. (`Ended` is synthesised worker-side by timeout.)
    last_wheel: Option<std::time::Instant>,
    /// The browser-side network broker (Stage 13 Rec 11): owns
    /// the one shared `ResourceLoader` (cookie jar, HTTP cache,
    /// HSTS store, blocker) and answers renderer
    /// `RequestResource` messages over IPC. The renderers hold
    /// no sockets and write no profile state of their own.
    broker: Arc<crate::broker::NetworkBroker>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMenuAction {
    NewTabRight, AddToNewGroup, ToggleSplit, Reload, ToggleMute,
    TogglePin, ToggleUnload, Duplicate, Bookmark, MoveLeft,
    MoveRight, MoveStart, MoveEnd, CopyLink, CopyTitle,
    ShareEmail, SelectAll, Close, CloseDuplicates,
    CloseLeft, CloseRight, CloseOthers, ReopenClosed,
}

#[derive(Debug, Clone)]
pub enum Message {
    UrlChanged(String),
    Navigate,
    /// Record 179: captured Enter while an unsubmitted address
    /// edit exists (the text input may have lost focus).
    AddressEnterFallback,
    /// Address-bar autocomplete (round B): Up / Down / Escape
    /// while the suggestion dropdown is open (or Down to
    /// reopen it over an unsubmitted edit).
    AddressSuggestKey(SuggestKey),
    /// Address-bar autocomplete: Enter with a suggestion
    /// highlighted — opens the highlighted history entry
    /// instead of the typed text.
    AddressSuggestionAccept,
    /// Address-bar autocomplete: a click on suggestion row
    /// `index` — opens that history entry.
    AddressSuggestionPick(usize),
    Back,
    Forward,
    Reload,
    /// The Home button: navigate to the configured homepage
    /// (the same one Settings stores, used at startup / New Tab
    /// / empty address bar).
    Home,
    /// The bookmark star: open the bookmark dialog for the
    /// current page (follow-up UI work, 2026-11-27 — the star no
    /// longer toggles immediately; the dialog names the bookmark
    /// and picks its favicon).
    ToggleBookmark,
    /// The bookmark dialog's name field changed.
    BookmarkDialogNameChanged(String),
    /// The bookmark dialog's favicon was clicked: open the file
    /// chooser for a custom favicon image.
    BookmarkDialogPickFavicon,
    /// The favicon file chooser returned: `None` means the user
    /// cancelled; `Some(Ok(..))` is the picked file's bytes plus
    /// its decoded pixels; `Some(Err(..))` is a decode failure
    /// to show in the dialog.
    BookmarkDialogFaviconPicked(
        Option<Result<(Vec<u8>, pluto_paint::DecodedImage), String>>,
    ),
    /// The bookmark dialog's Save/Add button: persist the
    /// bookmark (title + custom favicon) and close the dialog.
    BookmarkDialogSave,
    /// The bookmark dialog's Cancel button: close without saving.
    BookmarkDialogCancel,
    /// The bookmark dialog's Remove button (editing only):
    /// delete the bookmark and its custom favicon, then close.
    BookmarkDialogRemove,
    /// The bookmark dialog's URL field changed.
    BookmarkDialogUrlChanged(String),
    /// The bookmark dialog's tags field changed.
    BookmarkDialogTagsChanged(String),
    /// The bookmark dialog's keyword field changed.
    BookmarkDialogKeywordChanged(String),
    /// The bookmark dialog's tags chevron: show/hide the
    /// existing-tags dropdown.
    BookmarkDialogToggleTags,
    /// A tag in the dialog's tags dropdown was clicked: toggle
    /// it into/out of the tags field.
    BookmarkDialogTagToggle(String),
    /// The hamburger menu's "Bookmarks bar" checkbox: show or
    /// hide the bar (persisted).
    ToggleBookmarksBar,
    /// The settings page's "Reverse scrolling" checkbox
    /// (record 143, M10 Rec 8): flip the wheel direction
    /// (persisted, takes effect immediately).
    ToggleReverseScrolling,
    /// Record 171: flip the JavaScript setting for new tabs.
    ToggleJavaScript,
    /// Record 174: set the global User-Agent mode.
    SettingsUserAgentChanged(pluto_net::UserAgentMode),
    /// Record 174: cycle the per-site User-Agent override
    /// for the most recent web tab's host
    /// (default → Chrome → Firefox → Pluto → default).
    CycleSiteUserAgent,
    /// The settings page's "HTTPS-only" checkbox (record 149):
    /// when on, every `http://` address is rewritten to
    /// `https://` (except IP literals / localhost and the
    /// per-site exception store); when off — the default since
    /// record 149 — plain `http://` loads over HTTP. Persisted
    /// in `https-only.json`, takes effect immediately.
    ToggleHttpsOnly,
    /// The bookmarks bar's pencil: enter/leave edit mode.
    ToggleBookmarksEditMode,
    /// Right-click on a bookmark chip in the bar: open its
    /// context menu.
    BarContextMenuBookmark(String),
    /// Right-click on a folder chip in the bar: open its
    /// context menu.
    BarContextMenuFolder(String),
    /// Right-click on the bar's background: open the generic
    /// bar menu — unless a chip menu was just opened (see
    /// `bar_context_chip`).
    BarContextMenuBar,
    /// Context menu: add the current page as a bookmark, title
    /// as the name, no dialog.
    BarAddBookmark,
    /// Context menu: open the new-folder dialog.
    BarAddFolder,
    /// Context menu (folder chip): add the current page into
    /// that folder, title as the name.
    BarAddBookmarkHere(String),
    /// Context menu: enter bookmarks edit mode.
    BarEditBookmarks,
    /// Context menu: hide the bookmarks bar (unchecks the menu
    /// item too).
    BarHideBookmarksBar,
    /// Context menu (bookmark chip): open the bookmark dialog
    /// for that bookmark.
    BarEditBookmark(String),
    /// Remove the folder (and its bookmarks) — the × in edit
    /// mode and the folder chip's context menu.
    BarRemoveFolder(String),
    /// A folder chip was clicked: open/close its dropdown under
    /// the bar.
    ToggleFolderPopup(String),
    /// The new-folder dialog's name field changed.
    FolderDialogNameChanged(String),
    /// The new-folder dialog's Save: create the folder.
    FolderDialogSave,
    /// The new-folder dialog's Cancel: close without creating.
    FolderDialogCancel,
    /// Menu: open the Settings page in a tab
    /// (settings-as-a-tab-page, 2026-11-29): reuses the existing
    /// settings tab when there is one.
    ShowSettings,
    /// Menu: open the DevTools console panel (Stage 17, M9
    /// stages 1–2). The panel follows the active tab; its
    /// console lines are stored per tab (see `Tab`).
    ShowDevTools,
    /// The DevTools panel's Close button: dismiss the panel.
    /// The tabs keep their console lines — reopening shows
    /// what was captured while it was closed.
    CloseDevTools,
    /// Spatial canvas (Record 144, M10 Rec 8): toggle the
    /// canvas view — the spatial tab view that replaces the
    /// page area. The hamburger menu's "Canvas" entry (✓
    /// while open) and Escape use the same toggle; the
    /// `canvas open` / `canvas close` terminal commands
    /// open and close it directly.
    ToggleCanvas,
    /// Find-in-page (Record 140, M10 Rec 6): open the find bar
    /// (Ctrl+F / the menu's "Find in Page") and focus its input.
    OpenFind,
    /// Page zoom (Record 141, M10 Rec 7): step the active tab's
    /// zoom to the next level up (Ctrl+= / the menu's "Zoom In").
    ZoomIn,
    /// Page zoom (Record 141, M10 Rec 7): step the active tab's
    /// zoom to the next level down (Ctrl+- / the menu's
    /// "Zoom Out").
    ZoomOut,
    /// Page zoom (Record 141, M10 Rec 7): reset the active tab's
    /// zoom to 100% (Ctrl+0 / the menu's "Reset Zoom").
    ZoomReset,
    /// Find-in-page: close the bar and clear the search.
    CloseFind,
    /// The find bar's input changed: re-search as the user types.
    FindQueryChanged(String),
    /// Find-in-page: step to the next match (Enter in the input,
    /// or Ctrl+G anywhere).
    FindNext,
    /// Find-in-page: step to the previous match (Ctrl+Shift+G).
    FindPrevious,
    /// Find-in-page: toggle the "Match case" option and re-search
    /// with the current query.
    FindToggleCase,
    /// Find-in-page: toggle the "Whole word" option and re-search
    /// with the current query.
    FindToggleWholeWord,
    /// F12 (Stage 21, M9 stage 6): toggle the DevTools panel —
    /// the Guake-style drop-down. The same toggle the hamburger
    /// menu's "DevTools" entry opens; closing is instant (the
    /// slide animates on open only — see `DevToolsTick`).
    ToggleDevTools,
    /// The DevTools REPL input changed (the draft lives in the
    /// panel, not per tab — the panel follows the active tab).
    DevToolsInputChanged(String),
    /// The DevTools REPL's submit (Enter or the Run button):
    /// echo the source into the active tab's console lines and
    /// send it to that tab's worker as `DevToolsEval`.
    DevToolsSubmit,
    /// The DevTools panel's view switch (Stage 18, M9 stage 3):
    /// Elements, Console, Network (Stage 20), or Terminal
    /// (Stage 21).
    DevToolsView(DevToolsView),
    /// The inspector's "Pick element" toggle (Stage 18): while
    /// on, the next `PointerDown` on the web view is a
    /// hit-test pick, not a click.
    DevToolsTogglePick,
    /// The inspector's tree chevron (Stage 18): expand the
    /// node (asking the worker for its children) or collapse
    /// it (no query — the cached children stay).
    DevToolsToggleNode(u64),
    /// The inspector's tree row click (Stage 18): select the
    /// node — ask the worker for its details and highlight it.
    DevToolsSelectNode(u64),
    /// The inspector's matched-rule value edit (Stage 19, M9
    /// stage 4): a winning declaration's value input changed —
    /// the draft lives per tab, keyed by (rule index,
    /// property), until it is submitted or a fresh
    /// `DevToolsNode` answer replaces the details.
    DevToolsStyleDraftChanged(usize, String, String),
    /// The inspector's matched-rule value submit (Stage 19):
    /// Enter on a winning declaration's value input — send
    /// the draft as a `DevToolsStyleOverride` for the
    /// selected node, then re-ask for the node's details
    /// (the answer carries the fresh styles). A submit with
    /// no draft, or a draft identical to the rule's current
    /// value, is a no-op.
    DevToolsStyleValueSubmit(usize, String),
    /// The inspector's override remove (Stage 19): the × on a
    /// DevTools-origin declaration — clear that property's
    /// override for the selected node and re-ask for the
    /// node's details.
    DevToolsStyleOverrideRemove(String),
    /// The Network tab's row click (Stage 20, M9 stage 5):
    /// select the request (its detail shows below the list);
    /// clicking the selected row again deselects it.
    DevToolsNetworkSelect(u64),
    /// One frame of the DevTools slide-down animation (Stage
    /// 21, M9 stage 6): the same 16 ms ticker as the hover
    /// flyout, running only while the panel is mid-slide.
    DevToolsTick,
    /// The window itself resized (Stage 21): the DevTools
    /// dropdown anchors to the address bar, so it needs the
    /// window size — distinct from `ViewportResized`, which is
    /// the page area only.
    WindowResized(f32, f32),
    /// The window's display scale changed (iced `Rescaled`):
    /// device px per logical px. Forwarded to every tab
    /// worker as `SetDisplayScale`.
    DisplayScaleChanged(f32),
    /// The window itself moved (record 135): the position feeds
    /// the remembered window geometry — distinct from
    /// `WindowResized`, which is the size only. Never fires on
    /// Wayland, which does not report window positions.
    WindowMoved(f32, f32),
    /// The user asked the window to close (record 135):
    /// best-effort geometry save. The window closes
    /// immediately after this event (`exit_on_close`), so this
    /// message may never be processed — the debounced save from
    /// the last geometry event is the reliable one.
    WindowCloseRequested,
    /// Pluto's own header window controls (Erin, 2026-12-18):
    /// libcosmic's are hidden so close can be just a red ring
    /// (an O: no X, no fill) instead of its symbolic X.
    WindowMinimize,
    WindowToggleMaximize,
    WindowClose,
    /// The debounced window-geometry save is due (record 135):
    /// `generation` must match the latest schedule, or the save is
    /// stale and ignored.
    SaveWindowGeometry(u64),
    /// The live maximised query for a due geometry save
    /// answered (record 135): `generation` is re-checked, since a
    /// newer geometry event may have arrived during the
    /// round-trip.
    WindowGeometryResolved {
        generation: u64,
        maximized: bool,
    },
    /// Re-assert square window corners after a resize (corner
    /// fix, 2026-11-30): libcosmic's `WindowMaximized` arm
    /// overwrites `sharp_corners` with the maximized flag on
    /// every X11 resize, so the flag set in `init` never
    /// survives the first resize. This message is sent by a
    /// short delayed task from `WindowResized`, landing after
    /// libcosmic's `is_maximized` round-trip has overwritten
    /// the flag, and sets it back.
    /// A `<meta http-equiv="refresh">` redirect fired (record
    /// 100): the worker reported the refresh in `DidCommit` and
    /// the shell scheduled this message after the delay. `epoch`
    /// is the navigation epoch the refresh belongs to — the
    /// handler drops it when the tab has navigated on, so a stale
    /// refresh can never hijack a newer page.
    MetaRefresh {
        tab_id: u64,
        url: String,
        epoch: u64,
    },
    SharpCornersReassert,
    /// The DevTools panel's bottom-edge drag started (Stage 21):
    /// a height resize is in progress until `DevToolsResizeEnd`
    /// or `DevToolsPointerReleased`.
    DevToolsResizeStart,
    /// The DevTools panel's bottom-edge drag ended on the handle:
    /// the height is persisted.
    DevToolsResizeEnd,
    /// A pointer move while a panel resize is in progress
    /// (Stage 21): window coordinates — the new panel height is
    /// the pointer's y. Only subscribed while resizing, so the
    /// shell is not woken on every mouse move otherwise.
    DevToolsPointerMoved(f32, f32),
    /// Any mouse button released while a panel resize is in
    /// progress (Stage 21): ends the resize even when the
    /// release happens off the handle, where the handle's own
    /// release message never fires.
    DevToolsPointerReleased,
    /// The DevTools terminal's input changed (Stage 21, M9
    /// stage 6): the draft lives in the panel, like the REPL's.
    TerminalInputChanged(String),
    /// The DevTools terminal's submit (Stage 21): Enter or the
    /// Run button — parse the line and run it through the one
    /// shared command handler.
    TerminalSubmit,
    /// The DevTools terminal's Clear button (Stage 21): empty
    /// the terminal log (the tab's console lines are untouched).
    TerminalClear,
    /// One command from the external `pluto` binary (Stage 21):
    /// a socket request plus where to send the answer. The
    /// shell executes it through the same handler the terminal
    /// uses and answers on the envelope's channel.
    CliRequest(cli::CliEnvelope),
    /// The Settings page's theme choice: apply it at once
    /// (shell chrome + workers) and persist it.
    SettingsThemeChanged(ThemePref),
    /// The Settings page's homepage field changed: the draft
    /// validates as it is typed — a valid value is saved at
    /// once, an invalid one shows an error and saves nothing.
    SettingsHomepageChanged(String),
    /// The Settings page's search-provider choice: apply it
    /// at once and persist it.
    SettingsSearchProviderChanged(page::SearchProvider),
    /// The hamburger button: open/close the menu.
    ToggleMenu,
    /// A press outside the open hamburger menu (the backdrop
    /// layer under the panel): dismiss it, like every other
    /// browser menu. The press is consumed, not forwarded to
    /// the page.
    CloseMenu,
    /// Menu: open the History list panel.
    ShowHistory,
    /// The History panel's search box: substring over URLs +
    /// titles, case-insensitive (Record 139, M10 Rec 5).
    HistorySearchChanged(String),
    /// Close the open list panel.
    ClosePanel,
    /// Menu: open the Downloads list panel (Record 138, M10
    /// Rec 4): the shell's download manager records, with
    /// filename + size + state + progress and an open-folder
    /// action for completed downloads.
    ShowDownloads,
    /// The download prompt's filename field changed.
    DownloadDialogFilenameChanged(String),
    /// The download prompt's Save button: save into the
    /// default download folder under the dialog's filename.
    /// For a payload that needs a "Keep" this IS the explicit
    /// keep (the button label says so when it applies).
    DownloadSave,
    /// The download prompt's "Save As…" button: open the file
    /// picker for a location, then save there.
    DownloadSaveAs,
    /// The Save As file picker returned: `None` means the user
    /// cancelled (the dialog stays open); `Some(path)` is the
    /// chosen destination.
    DownloadSaveAsPicked(Option<std::path::PathBuf>),
    /// The download prompt's Cancel button: abandon the
    /// download (nothing was written) and close the dialog.
    DownloadCancel,
    /// A queued download's "Review" button in the Downloads
    /// panel: reopen the prompt for it.
    DownloadReview(crate::downloads::DownloadKey),
    /// A Downloads-panel Cancel button: cancel an in-progress
    /// (or queued) download — the temp file is removed.
    DownloadPanelCancel(crate::downloads::DownloadKey),
    /// A Downloads-panel "Open folder" button: open the folder
    /// holding a completed download in the file manager.
    DownloadPanelOpenFolder(crate::downloads::DownloadKey),
    /// Navigate to a URL picked from a list panel (a bookmark or
    /// a history entry — already a committed URL).
    NavigateTo(String),
    /// Remove a bookmark from the Bookmarks panel.
    RemoveBookmark(String),
    /// Menu: open a second Pluto window (a new process).
    NewWindow,
    /// Open a new tab (Stage 11 Rec 4): the tab strip's "+" and
    /// the menu's "New Tab" item, plus Ctrl+T.
    NewTab,
    /// The new-tab page search field changed / was submitted.
    NewTabSearchChanged(String),
    NewTabSearchSubmit,
    TileAdd,
    TileEdit(String),
    TileRemove(String),
    TileEditorTitleChanged(String),
    TileEditorUrlChanged(String),
    TileEditorSave,
    TileEditorCancel,
    TileFaviconFetched(String, Option<Vec<u8>>),
    /// Close the tab at this strip index (Stage 11 Rec 4): the
    /// tab's "×" button, plus Ctrl+W. The last tab cannot close.
    CloseTab(usize),
    /// Select the tab at this strip index (Stage 11 Rec 4):
    /// clicking its tab-strip button, plus Ctrl+Tab to cycle.
    SelectTab(usize),
    /// The header tab strip scrolled (record 142): the
    /// scrollable's viewport report — the shell stores the
    /// offset and max so the scroll arrows know which end is
    /// exhausted and the preview popup knows where its tab
    /// sits. No scrollbar is ever shown (the strip uses a
    /// hidden scrollbar); the arrows are the scroll control.
    TabStripScrolled(cosmic::iced::widget::scrollable::Viewport),
    /// Scroll the header tab strip one tab width left (record
    /// 142): the strip's "‹" arrow. Disabled (no press) at
    /// offset 0.
    TabStripScrollLeft,
    /// Scroll the header tab strip one tab width right (record
    /// 142): the strip's "›" arrow. Disabled (no press) at the
    /// maximum offset.
    TabStripScrollRight,
    /// The mouse entered a tab chip (record 142): show that
    /// tab's preview popup (title + URL + thumbnail
    /// placeholder) under the strip.
    TabPreviewHover(usize),
    /// The mouse left a tab chip (record 142): hide the
    /// preview popup.
    TabPreviewLeave,
    /// Freeze / unfreeze the active tab (record 110): Ctrl+Shift+F
    /// and the hamburger menu's Freeze entry. A frozen tab's state
    /// is saved to disk and its renderer is shut down; unfreezing
    /// restores it.
    ToggleFreezeTab,
    /// Close the open extension popup (Record 148, M10 Rec 11):
    /// the popup's own Close button.
    ExtPopupClose,
    /// Toolbar UA Switcher icon: open/close the bundled
    /// extension's dropdown.
    ToggleUaSwitcher,
    /// Toolbar bundled-extension button (Reader Focus /
    /// Tab Saver): load on first click, toggle popup.
    ToggleExtension(String),
    /// Right-click on a tab chip: open its context menu.
    TabContextMenu(usize),
    /// One tab-menu action (see `TabMenuAction`).
    TabMenu(usize, TabMenuAction),
    /// Expand/collapse a tab-menu submenu row.
    TabMenuSubmenu(TabMenuSub),
    CloseTabContextMenu,
    /// A user event on a widget in the open extension popup
    /// (Record 148): the extension id, widget id, event type
    /// ("click" / "change"), and new value. The shell dispatches
    /// it into the guest and re-renders the popup from the new
    /// tree — the same path the `ext click` terminal command
    /// runs.
    ExtUiEvent {
        ext_id: String,
        widget_id: String,
        event_type: String,
        value: String,
    },
    /// One frame of a tab's freeze animation (record 110): the
    /// 16 ms ticker while a tab is freezing or unfreezing.
    FreezeTick,
    /// One frame of the address-bar glow's fade (2026-11-30):
    /// advances the post-load flash + fade while one is running
    /// — the same 16 ms ticker as the hover flyout.
    GlowTick,
    /// A tab's worker subscription started: the tab id and its
    /// command sender.
    RendererReady(u64, CommandSender),
    /// One event from a tab's worker (commit, display list,
    /// failure...), tagged with the tab id.
    RendererEvent(u64, RendererToBrowser),
    /// A broker serve task finished (Stage 13 Rec 11): the
    /// events were already forwarded to the tab as they arrived;
    /// this is just the task's completion signal (no-op).
    BrokerServeDone,
    /// A tracker-list refresh finished (M10 Rec 1): the startup
    /// background refresh, or the `blocker refresh` terminal
    /// command. `None` means there was no profile list dir to
    /// refresh from; `Some` carries the per-list outcome whose
    /// `summary()` is the terminal / log line. The lists are
    /// already swapped in by the time this arrives — this only
    /// reports.
    BlockerRefreshDone(Option<pluto_net::RefreshOutcome>),
    /// A WebSocket pump finished (Stage 16 Phase 3, Rec 11 —
    /// finisher): the `socket_id`'s entry is removed from its
    /// tab's pump map. The pump's events were already forwarded
    /// to the tab's renderer as they arrived.
    WebSocketDone(u64),
    /// The viewport widget's bounds changed (window resize, or the
    /// first frame reporting the real page area).
    ViewportResized(f32, f32),
    /// A wheel event in the viewport, in widget coordinates, with
    /// the raw delta and its mode. The worker owns the whole wheel:
    /// nested containers first, the viewport remainder last
    /// (Stage 8 Rec 9) — the shell no longer scrolls the viewport
    /// blindly on wheel.
    Scrolled {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        delta_mode: pluto_ipc::DeltaMode,
    },
    /// The page scrollbar was dragged or its track clicked
    /// (record 161): set the active tab's viewport scroll on
    /// `axis` to `scroll` CSS px. The shell moves its
    /// compositor offset and tells the worker through the
    /// embed view (`SetViewportScroll`) so its mirror agrees.
    PageScrollbarSet {
        axis: scrollbar::Axis,
        scroll: f32,
    },
    /// The window gained or lost focus (Stage 8 Rec 1): the
    /// shell's visibility signal, forwarded to the worker as
    /// `SetVisible` so a hidden tab stops producing frames. The
    /// same event also sets the worker's keyboard focus
    /// (`SetFocused`, Stage 8 Rec 9).
    WindowFocused(bool),
    /// A pointer move in the viewport, in widget coordinates.
    /// The shell adds the scroll offset before forwarding.
    PointerMoved { x: f32, y: f32 },
    /// A pointer button press in the viewport, in widget
    /// coordinates. `button`: 0 left, 1 middle, 2 right.
    PointerDown { x: f32, y: f32, button: u8 },
    /// A pointer button release in the viewport, in widget
    /// coordinates. A left release over its press target is the
    /// click — the worker synthesises it (Stage 8 Rec 9).
    PointerUp { x: f32, y: f32, button: u8 },
    /// A key press or release, delivered only when no widget
    /// captured it (the page has focus — keys typed into the URL
    /// bar are captured by the text input and never reach the
    /// page). `key` is the logical key, `code` the physical key.
    KeyEvent {
        key: String,
        code: String,
        pressed: bool,
        repeat: bool,
        modifiers: pluto_ipc::Modifiers,
    },
}

impl PlutoBrowser {
    /// The active tab (read-only).
    fn active(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    /// The active tab (mutable).
    fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    /// The tab with this shell-assigned id, if it still exists
    /// (a `RendererReady` for a tab closed before its worker
    /// started finds nothing here and is ignored).
    fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    /// The strip index of the tab with this id, if it exists.
    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// The window title follows the active tab (Stage 11 Rec 8):
    /// "Pluto ~ The far out browser ~ <tab title>", or just
    /// "Pluto ~ The far out browser" when the tab has no title yet.
    fn sync_window_title(&mut self) {
        let title = self.active().title.clone();
        self.core.window.header_title = if title.is_empty() {
            "Pluto ~ The far out browser".to_string()
        } else {
            format!("Pluto ~ The far out browser ~ {title}")
        };
    }

    /// Convert one stored YUV frame to RGBA and insert it under
    /// its deterministic video blob id (Stage 16, M8 Phase 2,
    /// Rec 5), marking the id dirty so the viewport's next
    /// `prepare()` re-uploads the texture. A frame that fails
    /// conversion (zero size, short planes) is dropped — the
    /// previous frame stays on screen, the next presented frame
    /// replaces it.
    fn convert_video_frame(&mut self, tab_index: usize, element_id: u64) {
        use pluto_media::yuv420_to_rgba;
        use pluto_paint::canvas::video_blob_id;
        let Some(frame) = self.tabs[tab_index]
            .video_frames
            .get(&element_id)
            .cloned()
        else {
            return;
        };
        let Some(rgba) = yuv420_to_rgba(&frame) else {
            return;
        };
        // `element_id` IS the slotmap key's ffi value (stamped
        // by the session from the element's `DomKey`), so the
        // key round-trips through `KeyData::from_ffi`.
        let node_id =
            pluto_html::NodeId::from(slotmap::KeyData::from_ffi(element_id));
        let blob = video_blob_id(node_id);
        let tab = &mut self.tabs[tab_index];
        Arc::make_mut(&mut tab.resources).resources.insert(
            blob,
            Resource::Image {
                width: frame.width,
                height: frame.height,
                rgba,
            },
        );
        tab.video_dirty.lock().unwrap().insert(blob);
    }

    /// Convert every stored frame of a tab (called when the tab
    /// becomes active — its frames arrived as YUV while it was
    /// in the background).
    fn convert_stored_video_frames(&mut self, tab_index: usize) {
        let ids: Vec<u64> = self.tabs[tab_index]
            .video_frames
            .keys()
            .copied()
            .collect();
        for id in ids {
            self.convert_video_frame(tab_index, id);
        }
    }

    /// Open a new tab on `url` and select it (Stage 11 Rec 4).
    /// The tab's renderer starts with the subscription (its id
    /// keys it), and the pending navigation flushes on
    /// `RendererReady` — the new tab loads without disturbing
    /// the tab it came from. A new tab on a real URL just loads;
    /// a new blank tab shows the blank page at once (record 131:
    /// no splash, no slide — tab switches are instant).
    fn new_tab(&mut self, url: String) {
        // Round B: the suggestion dropdown belongs to the tab
        // being left; it never follows into the new tab.
        self.address_suggest.dismiss();
        // Record 151: the tab being switched away from stops
        // producing frames — its worker hears it before the new
        // tab becomes active (a no-op when this is the first tab).
        if !self.tabs.is_empty() {
            let old_id = self.tabs[self.active_tab].id;
            self.set_tab_visible(old_id, false);
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new(id, url);
        tab.javascript = self.javascript;
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.sync_window_title();
    }

    /// Open the new-tab page and focus the address bar, ready
    /// to type — every browser does this; Pluto now does too.
    fn open_new_tab(&mut self) -> Task<Message> {
        self.menu_open = false;
        self.tab_preview = None;
        self.new_tab(NEW_TAB_URL.to_string());
        let mut tasks = vec![Self::focus_widget(address_input_id())];
        tasks.extend(self.missing_tile_favicon_tasks());
        Task::batch(tasks)
    }

    /// Favicon fetches for displayed tiles that have none yet
    /// (most-visited tiles never fetched before — only saved
    /// tiles did — so they always showed letter discs).
    fn missing_tile_favicon_tasks(&self) -> Vec<Task<Message>> {
        self.display_tiles().into_iter()
            .filter(|(_, url)| !self.tile_favicons.contains_key(url))
            .map(|(_, url)| self.fetch_tile_favicon(url))
            .collect()
    }

    /// The 5 tiles shown: user tiles first, then most-visited
    /// filling the rest (hidden/duplicate URLs skipped).
    fn display_tiles(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self.newtab_tiles.iter()
            .map(|t| (t.title.clone(), t.url.clone())).collect();
        for (title, url) in most_visited(self.history_store.records()) {
            if out.len() >= 5 { break; }
            if self.newtab_removed.contains(&url) { continue; }
            if out.iter().any(|(_, u)| u == &url) { continue; }
            out.push((title, url));
        }
        out.truncate(5);
        out
    }

    /// Fetch `{origin}/favicon.ico` for a saved tile; the
    /// result lands as `TileFaviconFetched`, decoded + cached.
    fn fetch_tile_favicon(&self, url: String) -> Task<Message> {
        let origin = pluto_ipc::origin_of(&url);
        if !origin.starts_with("http") { return Task::none(); }
        let loader = Arc::clone(self.broker.loader());
        Task::perform(
            async move {
                let bytes = loader.fetch(&format!("{origin}/favicon.ico")).await.ok()
                    .filter(|r| r.status.is_success() && !r.body.is_empty())
                    .map(|r| r.body);
                Message::TileFaviconFetched(url, bytes)
            },
            cosmic::Action::App,
        )
    }

    /// Open a new tab from script (`window.open`, record 107):
    /// like `new_tab`, but marked script-opened, optionally
    /// named, and carrying the opener to flush to its worker on
    /// `RendererReady`. Returns the new tab's id.
    fn open_script_tab(
        &mut self,
        url: String,
        name: Option<String>,
        opener: (Option<u64>, bool),
    ) -> u64 {
        self.address_suggest.dismiss();
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new_script_opened(id, url, name, opener);
        tab.javascript = self.javascript;
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.sync_window_title();
        id
    }

    /// Open the Settings page in a tab (settings-as-a-tab-page,
    /// 2026-11-29): reuse the existing settings tab when there
    /// is one — the menu's "Settings" entry never opens a second
    /// copy — else open a new settings tab and make it active.
    /// Typing `about:settings` in a web tab converts THAT tab
    /// instead (see `commit_tab`), so a second settings tab can
    /// still arise that way; each carries its own homepage
    /// draft, and both save to the same shell homepage.
    fn open_settings_tab(&mut self) {
        self.address_suggest.dismiss();
        self.menu_open = false;
        self.close_bar_popups();
        if let Some(index) = self.tabs.iter().position(|tab| tab.is_settings()) {
            if index != self.active_tab {
                self.active_tab = index;
                self.sync_window_title();
            }
            return;
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let homepage = self.homepage.clone();
        self.tabs.push(Tab::new_settings(id, &homepage));
        self.active_tab = self.tabs.len() - 1;
        self.sync_window_title();
    }

    /// Close the tab at `index` (Stage 11 Rec 4): ask its
    /// renderer to shut down, then drop the tab. The last tab
    /// cannot close — there is always at least one. The neighbour
    /// takes over (same index, or the one before it when the
    /// last tab closed).
    fn close_tab(&mut self, index: usize) {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return;
        }
        self.address_suggest.dismiss();
        self.closed_tabs.push((
            self.tabs[index].active_url.clone(),
            self.tabs[index].title.clone(),
        ));
        if self.closed_tabs.len() > 25 { self.closed_tabs.remove(0); }
        if self.split_tab_id == Some(self.tabs[index].id) {
            self.split_tab_id = None;
        }
        let mut tab = self.tabs.remove(index);
        let closed_id = tab.id;
        // Record 110: a frozen tab's disk state dies with it —
        // its file must not linger for a tab id that will be
        // reused by a later tab.
        if tab.frozen
            && let Some(dir) = frozen::frozen_dir()
        {
            frozen::delete(&dir, closed_id);
        }
        if let Some(tx) = tab.renderer_tx.take() {
            let _ = tx.send(BrowserToRenderer::Shutdown);
        }
        // The tab's renderer is dropped with the tab: its child
        // process is SIGKILLed on drop (see `renderer_process`),
        // so a closed tab leaks no process.
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if index < self.active_tab {
            self.active_tab -= 1;
        }
        // Record 151: the tab that becomes active was
        // backgrounded — tell its worker it draws again (a
        // no-op duplicate when the closed tab was not the
        // active one).
        let active_id = self.tabs[self.active_tab].id;
        self.set_tab_visible(active_id, true);
        // Record 107: tell every remaining tab's worker a tab
        // closed, so a `WindowProxy` held by another tab reads
        // `closed === true` — user closes included, not just
        // script closes.
        let remaining: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        for id in remaining {
            self.send_command_to(id, BrowserToRenderer::TabClosed { tab_id: closed_id });
        }
        self.sync_window_title();
    }

    /// Whether any tab is mid-freeze or mid-unfreeze (record
    /// 110): a frozen tab whose fill has not finished rising, or
    /// an unfrozen tab whose fill has not finished fading. The
    /// freeze ticker runs only while this is true.

    fn restore_active_by_id(&mut self, active_id: u64) {
        if let Some(i) = self.tabs.iter().position(|t| t.id == active_id) {
            self.active_tab = i;
        }
        self.sync_window_title();
    }

    fn insert_tab_at(&mut self, pos: usize, url: String) {
        self.address_suggest.dismiss();
        if !self.tabs.is_empty() {
            let old_id = self.tabs[self.active_tab].id;
            self.set_tab_visible(old_id, false);
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new(id, url);
        tab.javascript = self.javascript;
        let pos = pos.min(self.tabs.len());
        self.tabs.insert(pos, tab);
        self.active_tab = pos;
        self.sync_window_title();
    }

    fn duplicate_count(&self, index: usize) -> usize {
        let url = &self.tabs[index].active_url;
        self.tabs.iter().filter(|t| &t.active_url == url).count().saturating_sub(1)
    }

    fn close_tab_ids(&mut self, ids: Vec<u64>) {
        for id in ids {
            if self.tabs.len() <= 1 { break; }
            if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                self.close_tab(i);
            }
        }
        self.tab_preview = None;
    }

    /// Tab right-click menu actions (Erin, 2026-12-24,
    /// Firefox-shaped menu from her screenshot).
    fn tab_menu_action(&mut self, index: usize, action: TabMenuAction) -> Task<Message> {
        self.tab_context_menu = None;
        self.tab_preview = None;
        if index >= self.tabs.len() && action != TabMenuAction::ReopenClosed {
            return Task::none();
        }
        use TabMenuAction as A;
        match action {
            A::NewTabRight => {
                self.insert_tab_at(index + 1, NEW_TAB_URL.to_string());
                return Self::focus_widget(address_input_id());
            }
            A::AddToNewGroup => {
                let g = self.next_group_id;
                self.next_group_id += 1;
                self.tabs[index].group = Some(g);
                self.tabs[index].status = format!("Added to new group {g}");
            }
            A::ToggleSplit => {
                let id = self.tabs[index].id;
                self.split_tab_id = if self.split_tab_id == Some(id) { None } else { Some(id) };
            }
            A::Reload => {
                if self.tabs[index].frozen {
                    self.unfreeze_tab(index);
                } else {
                    self.tabs[index].dead = false;
                    self.tabs[index].crashed = false;
                    let url = self.tabs[index].active_url.clone();
                    self.commit_tab(index, url);
                }
            }
            A::ToggleMute => {
                self.tabs[index].muted = !self.tabs[index].muted;
                self.tabs[index].status = if self.tabs[index].muted {
                    "Tab muted".into()
                } else { "Tab unmuted".into() };
            }
            A::TogglePin => {
                let active_id = self.tabs[self.active_tab].id;
                self.tabs[index].pinned = !self.tabs[index].pinned;
                let tab = self.tabs.remove(index);
                let pos = if tab.pinned {
                    self.tabs.iter().take_while(|t| t.pinned).count()
                } else {
                    self.tabs.iter().take_while(|t| t.pinned).count()
                };
                self.tabs.insert(pos, tab);
                self.restore_active_by_id(active_id);
            }
            A::ToggleUnload => {
                if self.tabs[index].frozen {
                    self.unfreeze_tab(index);
                } else {
                    self.freeze_tab(index);
                }
            }
            A::Duplicate => {
                let url = self.tabs[index].active_url.clone();
                self.insert_tab_at(index + 1, url);
            }
            A::Bookmark => {
                let url = self.tabs[index].active_url.clone();
                if !url.is_empty() {
                    let title = self.tabs[index].title.clone();
                    let existing = self.bookmarks.bookmark(&url);
                    self.bookmark_dialog = Some(BookmarkDialog::new(&url, &title, existing));
                    self.menu_open = false;
                    self.panel = None;
                    self.close_bar_popups();
                    return cosmic::iced::widget::operation::focus::<
                        cosmic::Action<Message>,
                    >("bookmark-dialog-name")
                    .chain(cosmic::iced::widget::operation::select_all(
                        "bookmark-dialog-name",
                    ));
                }
            }
            A::MoveLeft | A::MoveRight | A::MoveStart | A::MoveEnd => {
                let active_id = self.tabs[self.active_tab].id;
                let tab = self.tabs.remove(index);
                let pos = match action {
                    A::MoveLeft => index.saturating_sub(1),
                    A::MoveRight => (index + 1).min(self.tabs.len()),
                    A::MoveStart => 0,
                    _ => self.tabs.len(),
                };
                self.tabs.insert(pos, tab);
                self.restore_active_by_id(active_id);
            }
            A::CopyLink => {
                let url = self.tabs[index].active_url.clone();
                self.tabs[index].status = "Link copied".into();
                return cosmic::iced::clipboard::write(url);
            }
            A::CopyTitle => {
                let title = self.tabs[index].title.clone();
                return cosmic::iced::clipboard::write(title);
            }
            A::ShareEmail => {
                let url = self.tabs[index].active_url.clone();
                let title = self.tabs[index].title.clone();
                let subject = title.replace(' ', "%20");
                let _ = std::process::Command::new("xdg-open")
                    .arg(format!("mailto:?subject={subject}&body={url}"))
                    .spawn();
            }
            A::SelectAll => {
                for tab in &mut self.tabs { tab.selected = true; }
            }
            A::Close => self.close_tab(index),
            A::CloseDuplicates => {
                let url = self.tabs[index].active_url.clone();
                let keep = self.tabs[index].id;
                let ids: Vec<u64> = self.tabs.iter()
                    .filter(|t| t.active_url == url && t.id != keep)
                    .map(|t| t.id).collect();
                self.close_tab_ids(ids);
            }
            A::CloseLeft => {
                let ids: Vec<u64> = self.tabs[..index].iter().map(|t| t.id).collect();
                self.close_tab_ids(ids);
            }
            A::CloseRight => {
                let ids: Vec<u64> = self.tabs[index + 1..].iter().map(|t| t.id).collect();
                self.close_tab_ids(ids);
            }
            A::CloseOthers => {
                let keep = self.tabs[index].id;
                let ids: Vec<u64> = self.tabs.iter()
                    .filter(|t| t.id != keep).map(|t| t.id).collect();
                self.close_tab_ids(ids);
            }
            A::ReopenClosed => {
                if let Some((url, _title)) = self.closed_tabs.pop() {
                    self.new_tab(url);
                }
            }
        }
        Task::none()
    }

    fn freeze_animating(&self) -> bool {
        self.tabs
            .iter()
            .any(|tab| (tab.frozen && tab.freeze_progress < 1.0) || (!tab.frozen && tab.freeze_progress > 0.0))
    }

    /// Select the tab at `index` (record 110): the shared path
    /// for a strip click, Ctrl+Tab, and the CLI/DevTools switch.
    /// Selecting the tab that is already active is a no-op.
    /// Record 131: the switch is instant — no slide, no splash.
    fn select_tab(&mut self, index: usize) {
        if index >= self.tabs.len() || index == self.active_tab {
            return;
        }
        self.address_suggest.dismiss();
        // Record 110: clicking a frozen tab unfreezes it — the
        // saved state is restored from disk and the tab resumes
        // before the switch, so the switch shows the live page.
        if self.tabs[index].frozen {
            self.unfreeze_tab(index);
        }
        // Record 151: the switch is a visibility change — the
        // old tab stops producing frames, the new one starts.
        // (The unfreeze above already syncs a respawned worker
        // at `RendererReady`; this is a harmless duplicate for it.)
        let old_id = self.tabs[self.active_tab].id;
        self.set_tab_visible(old_id, false);
        self.active_tab = index;
        let new_id = self.tabs[index].id;
        self.set_tab_visible(new_id, true);
        // The newly active tab's compositor is already holding
        // its last-good list — switching shows it at once, with
        // no re-fetch and no re-layout. Its worker already knows
        // the window size (resizes go to every tab), so there is
        // nothing to re-sync here. Its stored video frames
        // convert now (they arrived as YUV while the tab was in
        // the background).
        self.convert_stored_video_frames(index);
        self.sync_window_title();
        // Stage 18 (M9 stage 3): the inspector follows the tab —
        // if the panel is open and this tab has no cached root
        // yet, ask for it (the cached tree survives a switch away
        // and back, so a tab with a root is not re-asked).
        if self.devtools_panel.is_some()
            && !self.tabs[index].inspector_children.contains_key(&None)
        {
            self.request_inspector_root(index);
        }
    }

    /// Freeze the tab at `index` (record 110): capture its state
    /// (URL, title, scroll, history) to disk under
    /// `frozen-tabs/`, shut its renderer down, and start the
    /// freeze animation (the glow sweeps the tab, the frozen-blue
    /// fill fades in). A settings tab has no renderer and nothing
    /// to save — freezing one is a no-op. An already-frozen tab
    /// stays frozen. The command channel to the bridge is KEPT:
    /// sending `Shutdown` makes the bridge drop the child
    /// orderly (no crash is reported — see
    /// `renderer::run_renderer_bridge`), and the next
    /// `CommitNavigation` respawns a fresh renderer on unfreeze.
    fn freeze_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = &mut self.tabs[index];
        if tab.is_settings() || tab.frozen {
            return;
        }
        let state = frozen::FrozenTabState {
            version: frozen::FROZEN_STATE_VERSION,
            tab_id: tab.id,
            url: tab.active_url.clone(),
            title: tab.title.clone(),
            scroll: tab.compositor.scroll(),
            saved_at_unix: frozen::now_unix(),
            // Record 141 (M10 Rec 7): the zoom rides with the
            // frozen state — unfreeze restores it (see
            // `Tab::new_frozen`), and the next `RendererReady`
            // re-syncs it to the respawned worker.
            zoom: tab.zoom,
            history: tab
                .history
                .iter()
                .map(|entry| frozen::FrozenHistoryEntry {
                    url: entry.url.clone(),
                    scroll: entry.scroll,
                    title: entry.title.clone(),
                })
                .collect(),
        };
        if let Some(dir) = frozen::frozen_dir() {
            if let Err(e) = frozen::save(&dir, &state) {
                eprintln!("[pluto] freezing tab {}: could not save state ({e})", tab.id);
            }
        } else {
            eprintln!("[pluto] freezing tab {}: no HOME, state kept in memory only", tab.id);
        }
        let tab = &mut self.tabs[index];
        tab.frozen_state = Some(state);
        if let Some(tx) = &tab.renderer_tx {
            let _ = tx.send(BrowserToRenderer::Shutdown);
        }
        tab.frozen = true;
        tab.freeze_progress = 0.0;
        tab.status = "Tab frozen — press Ctrl+Shift+F to unfreeze".to_string();
    }

    /// Unfreeze the tab at `index` (record 110): the frozen-blue
    /// fill fades back out and the tab re-navigates to its saved
    /// URL, which respawns the renderer through the normal bridge
    /// path. The saved scroll is restored once the new list
    /// lands. The disk file is deleted once the restore is under
    /// way. The disk state is the source of truth — it is read
    /// back first, with the in-memory copy as the fallback when
    /// there was no HOME to save to. A tab that is not frozen is
    /// a no-op.
    fn unfreeze_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let tab_id = self.tabs[index].id;
        let state = if let Some(dir) = frozen::frozen_dir() {
            frozen::load(&dir, tab_id).or_else(|| self.tabs[index].frozen_state.clone())
        } else {
            self.tabs[index].frozen_state.clone()
        };
        let Some(state) = state else {
            return;
        };
        self.tabs[index].frozen = false;
        self.tabs[index].frozen_state = None;
        if let Some(dir) = frozen::frozen_dir() {
            frozen::delete(&dir, tab_id);
        }
        let url = state.url.clone();
        let scroll = state.scroll;
        self.commit_tab(index, url);
        self.tabs[index].pending_scroll_restore = Some(scroll);
    }

    /// Toggle freeze on the active tab (record 110): the
    /// Ctrl+Shift+F and hamburger-menu path. A frozen tab
    /// unfreezes; a live web tab freezes. A settings tab has no
    /// renderer — toggling it does nothing.
    fn toggle_freeze_tab(&mut self) {
        let index = self.active_tab;
        if self.tabs[index].frozen {
            self.unfreeze_tab(index);
        } else {
            self.freeze_tab(index);
        }
    }

    /// Re-open the frozen tabs saved on disk (record 120,
    /// session-restore): called once at startup, after the
    /// homepage tab exists. Each saved tab comes back frozen —
    /// fill fully up, ❄ title, no navigation — until the user
    /// unfreezes it through the existing path. The saved order
    /// (by saved tab id) is the strip order. A saved id that
    /// collides with a live tab (the frozen homepage tab, id 0)
    /// is reassigned a fresh id and its file moves with it
    /// (save-then-delete, so a failed save never loses the
    /// state); ids with no collision keep their file untouched.
    /// Corrupt files were already skipped by `load_all`.
    fn restore_frozen_tabs(&mut self) {
        let Some(dir) = frozen::frozen_dir() else {
            return;
        };
        let saved = frozen::load_all(&dir);
        if saved.is_empty() {
            return;
        }
        // Every id that already has a file on disk: a fresh id
        // must avoid them, or a moved file would overwrite a
        // state that has not been restored yet.
        let mut taken: std::collections::HashSet<u64> =
            saved.iter().map(|state| state.tab_id).collect();
        for tab in &self.tabs {
            taken.insert(tab.id);
        }
        let mut restored = 0;
        for mut state in saved {
            let old_id = state.tab_id;
            let mut new_id = old_id;
            if self.tabs.iter().any(|tab| tab.id == old_id) {
                // Collides with a live tab: pick a fresh id
                // outside every taken one.
                while taken.contains(&self.next_tab_id) {
                    self.next_tab_id = self.next_tab_id.saturating_add(1);
                }
                new_id = self.next_tab_id;
                self.next_tab_id = self.next_tab_id.saturating_add(1);
                state.tab_id = new_id;
                match frozen::save(&dir, &state) {
                    Ok(()) => frozen::delete(&dir, old_id),
                    Err(e) => eprintln!(
                        "[pluto] restoring frozen tab {old_id}: could not re-save state under id {new_id} ({e}); the old file stays"
                    ),
                }
            }
            taken.insert(new_id);
            if new_id >= self.next_tab_id {
                self.next_tab_id = new_id.saturating_add(1);
            }
            let mut tab = Tab::new_frozen(new_id, state);
            tab.javascript = self.javascript;
            self.tabs.push(tab);
            restored += 1;
        }
        if restored > 0 {
            eprintln!("[pluto] restored {restored} frozen tab(s) from the last session");
        }
    }

    /// Whether the address-bar glow is mid-fade (2026-11-30):
    /// a load just completed and the outline is flashing, then
    /// fading. The ticker subscription runs only while this is
    /// true.
    fn glow_animating(&self) -> bool {
        // Record 158: the ticker also runs while the active
        // tab has load progress, so stale progress (events
        // stopped, no commit cleared it) can settle itself.
        self.address_glow_fade.is_some() || self.active().progress.is_some()
    }

    /// Start the address-bar glow's post-load fade (2026-11-30):
    /// the full outline flashes, then fades. Only when a load
    /// was actually in flight — a commit with no progress (a
    /// settings tab, about:blank) starts no fade. Call before
    /// clearing `tab.progress`.
    fn start_address_glow_fade(&mut self, tab_index: usize) {
        if self.tabs[tab_index].progress.is_some() {
            self.address_glow_fade = Some(0.0);
        }
    }

    /// Whether the DevTools slide-down is mid-animation (Stage
    /// 21, M9 stage 6): a panel is open and its progress has not
    /// reached its target yet. The ticker subscription runs only
    /// while this is true.
    fn devtools_animating(&self) -> bool {
        self.devtools_panel
            .as_ref()
            .is_some_and(|p| (p.slide_progress - p.slide_target).abs() > f32::EPSILON)
    }

    /// Whether a DevTools height-resize drag is in progress
    /// (Stage 21): the pointer-move subscription runs only while
    /// this is true.
    fn devtools_resizing(&self) -> bool {
        self.devtools_panel.as_ref().is_some_and(|p| p.resizing)
    }

    /// Focus a text input by id (Stage 21): the free
    /// `text_input::focus` helper does not exist in this pin
    /// (only `TextInput::focus(&mut self)`), so the operation
    /// is built directly via `Task::widget`.
    fn focus_text_input(id: &'static str) -> Task<Message> {
        Self::focus_widget(id.into())
    }

    fn focus_widget(
        id: cosmic::iced::core::widget::Id,
    ) -> Task<Message> {
        cosmic::iced::runtime::task::widget(
            cosmic::iced::core::widget::operation::focusable::focus(id),
        )
    }

    /// Open the DevTools panel (Stage 21): the Guake-style
    /// dropdown, at the persisted height and view, sliding down
    /// from the address bar. The hamburger menu's "DevTools"
    /// entry and F12 share this path. Returns the focus task
    /// for the new view's input (Console → REPL, Terminal →
    /// terminal input), or none when the view has no input.
    fn open_devtools(&mut self) -> Task<Message> {
        self.menu_open = false;
        self.close_bar_popups();
        let panel = DevToolsPanel::new(self.devtools_height_frac, self.devtools_view);
        let view = panel.view;
        self.devtools_panel = Some(panel);
        let index = self.active_tab;
        self.request_inspector_root(index);
        match view {
            DevToolsView::Console => {
                Self::focus_text_input("devtools-repl")
            }
            DevToolsView::Terminal => {
                Self::focus_text_input("devtools-terminal")
            }
            _ => Task::none(),
        }
    }

    /// Close the DevTools panel (Stage 21): the Stage 18
    /// teardown — clear the inspector highlight and selection
    /// so neither survives closing — and drop the panel at once.
    /// Closing is instant; only opening animates.
    fn close_devtools(&mut self) {
        let index = self.active_tab;
        self.send_inspector_highlight(index, None);
        let tab = &mut self.tabs[index];
        tab.inspector_selected = None;
        tab.inspector_details = None;
        tab.inspector_gone = false;
        self.devtools_panel = None;
    }

    /// Toggle the DevTools panel (Stage 21): F12's path.
    fn toggle_devtools(&mut self) -> Task<Message> {
        if self.devtools_panel.is_some() {
            self.close_devtools();
            Task::none()
        } else {
            self.open_devtools()
        }
    }

    /// End a DevTools height-resize drag (Stage 21): persist the
    /// panel's height fraction (the shell's copy too) so the
    /// next open restores it.
    fn end_devtools_resize(&mut self) {
        let mut save = false;
        if let Some(panel) = self.devtools_panel.as_mut() && panel.resizing {
            panel.resizing = false;
            self.devtools_height_frac = panel.height_frac;
            save = true;
        }
        if save {
            self.save_prefs();
        }
    }

    /// Complete the terminal input on Tab (Stage 21): one
    /// candidate replaces the input (plus a space, so a group
    /// name leaves the cursor ready for the subcommand);
    /// several complete their longest common prefix and list
    /// themselves; none does nothing. Returns the focus task —
    /// iced moves focus to the next widget on Tab, so the input
    /// is re-focused after completing.
    fn terminal_complete_tab(&mut self) -> Task<Message> {
        let Some(panel) = self.devtools_panel.as_mut() else {
            return Task::none();
        };
        let input = panel.terminal_input.clone();
        let candidates = pluto_cli_core::complete_command(&input);
        if candidates.len() == 1 {
            let mut completed = candidates[0].to_string();
            completed.push(' ');
            panel.terminal_input = completed;
        } else if candidates.len() > 1 {
            let common = pluto_cli_core::common_prefix(&candidates);
            if common.len() > input.len() {
                panel.terminal_input = common;
            }
            let list = candidates.join("  ");
            panel.push_terminal_line(list);
        }
        Self::focus_text_input("devtools-terminal")
    }

    /// Walk the terminal history on Up/Down (Stage 21): -1 is
    /// older, +1 newer; past the newest entry the input clears.
    /// The input is replaced, never edited in place — a draft
    /// in progress is lost when the user walks away from it.
    fn terminal_history_step(&mut self, step: i32) {
        let Some(panel) = self.devtools_panel.as_mut() else {
            return;
        };
        if panel.terminal_history.is_empty() {
            return;
        }
        let len = panel.terminal_history.len();
        let next = match panel.terminal_history_index {
            None => {
                if step < 0 {
                    Some(len - 1)
                } else {
                    return;
                }
            }
            Some(i) => {
                let next = i as i32 + step;
                if next < 0 {
                    Some(0)
                } else if next as usize >= len {
                    None
                } else {
                    Some(next as usize)
                }
            }
        };
        panel.terminal_history_index = next;
        if let Some(i) = next {
            panel.terminal_input = panel.terminal_history[i].clone();
        } else {
            panel.terminal_input.clear();
        }
    }

    /// Post one command to the active tab's worker, if it is
    /// running. A failed send means the worker is gone; the
    /// subscription restarts it and `RendererReady` re-syncs state.
    fn send_command(&mut self, command: BrowserToRenderer) {
        let tab = self.active_mut();
        if let Some(tx) = &tab.renderer_tx
            && tx.send(command).is_err()
        {
            tab.renderer_tx = None;
        }
    }

    /// Post one command to one tab's worker, by id.
    fn send_command_to(&mut self, tab_id: u64, command: BrowserToRenderer) {
        if let Some(tab) = self.tab_mut(tab_id)
            && let Some(tx) = &tab.renderer_tx
                && tx.send(command).is_err()
            {
                tab.renderer_tx = None;
            }
    }

    /// Tell one tab's worker whether it is the active tab,
    /// through the embed view (record 161).
    fn set_tab_visible(&mut self, tab_id: u64, visible: bool) {
        if let Some(tab) = self.tab_mut(tab_id) {
            RendererView::new(&mut tab.renderer_tx).set_visible(visible);
        }
    }

    /// Feed one input event to the active tab's page through
    /// the embed view (record 161).
    fn view_input(&mut self, event: InputEvent) {
        let tab = self.active_mut();
        RendererView::new(&mut tab.renderer_tx).input(event);
    }

    /// One tab's page view behind the embed boundary
    /// (record 161), if the tab still exists.
    fn tab_view(&mut self, tab_id: u64) -> Option<RendererView<'_>> {
        self.tab_mut(tab_id)
            .map(|tab| RendererView::new(&mut tab.renderer_tx))
    }

    /// Cancel a tab's still-queued (unanswered) downloads and
    /// close its prompt dialog, if open (Record 138, M10 Rec 4):
    /// the tab navigated on — committed or failed — so the worker
    /// already dropped the offered body and the prompt can never
    /// be answered. Downloads already streaming are untouched:
    /// they finish in the background, and their rows stay live
    /// in the Downloads panel.
    fn cancel_tab_downloads(&mut self, tab_id: u64) {
        let queued: Vec<crate::downloads::DownloadKey> = self
            .downloads
            .records()
            .iter()
            .filter(|record| {
                record.key.0 == tab_id
                    && record.state == crate::downloads::DownloadState::Queued
            })
            .map(|record| record.key)
            .collect();
        for key in queued {
            self.downloads.cancel(key);
        }
        if self
            .download_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.tab_id == tab_id)
        {
            self.download_dialog = None;
        }
    }

    /// Save an offered download (Record 138, M10 Rec 4): start
    /// the manager's sink in `dest_dir` under `filename`, then
    /// tell the worker to stream — or, when a complete `.part`
    /// already finalised the file at once, tell the worker to
    /// drop its body instead. `kept` is the user's explicit
    /// "Keep": Save IS the keep for a payload that needs one
    /// (the button label says so), so it is always true here.
    /// On failure the dialog reopens with the error — the offer
    /// stays queued, so the user can retry or cancel.
    fn save_download(
        &mut self,
        dialog: DownloadDialog,
        dest_dir: std::path::PathBuf,
        filename: String,
    ) {
        let key = dialog.key;
        match self.downloads.begin(key, &dest_dir, &filename, true) {
            Ok(crate::downloads::BeginOutcome::Started) => {
                self.send_command_to(
                    dialog.tab_id,
                    BrowserToRenderer::DownloadAccepted {
                        download_id: dialog.download_id,
                    },
                );
                if let Some(tab) = self.tab_mut(dialog.tab_id) {
                    tab.status = format!("Downloading {filename}…");
                }
            }
            Ok(crate::downloads::BeginOutcome::CompletedImmediately(dest)) => {
                // A complete `.part` already held the whole file —
                // no streaming needed; the worker drops its body.
                self.send_command_to(
                    dialog.tab_id,
                    BrowserToRenderer::DownloadCancelled {
                        download_id: dialog.download_id,
                    },
                );
                if let Some(tab) = self.tab_mut(dialog.tab_id) {
                    tab.status = format!("Downloaded {filename} to {}", dest.display());
                }
            }
            Err(e) => {
                let mut dialog = dialog;
                dialog.error = Some(format!("Could not save: {e}"));
                self.download_dialog = Some(dialog);
            }
        }
    }

    /// Clear the inspector's per-tab state (Stage 18, M9 stage
    /// 3): tree cache, expanded set, selection, details, gone
    /// flag. The epoch is NOT cleared — it is the latest known
    /// epoch, and the next answer re-adopts it. Called on
    /// commit / load failure, before re-requesting the root.
    fn clear_inspector(&mut self, tab_index: usize) {
        let tab = &mut self.tabs[tab_index];
        tab.inspector_children.clear();
        tab.inspector_expanded.clear();
        tab.inspector_selected = None;
        tab.inspector_details = None;
        tab.inspector_gone = false;
        tab.devtools_style_drafts.clear();
    }

    /// Ask a tab's worker for the root's children (Stage 18, M9
    /// stage 3) — the inspector's first load, after opening the
    /// panel, switching to a tab without a cached root, or after
    /// a commit. No-op when the tab has no renderer yet.
    fn request_inspector_root(&mut self, tab_index: usize) {
        let (tab_id, epoch) = {
            let tab = &self.tabs[tab_index];
            (tab.id, tab.inspector_epoch)
        };
        self.send_command_to(
            tab_id,
            BrowserToRenderer::DevToolsDomChildren { node: None, epoch },
        );
    }

    /// Set (or clear) the highlight on a tab's worker (Stage 18,
    /// M9 stage 3). The worker re-collects + submits without a
    /// layout pass; a repeat ask for the same node is a no-op
    /// worker-side.
    fn send_inspector_highlight(&mut self, tab_index: usize, node: Option<u64>) {
        let (tab_id, epoch) = {
            let tab = &self.tabs[tab_index];
            (tab.id, tab.inspector_epoch)
        };
        self.send_command_to(
            tab_id,
            BrowserToRenderer::DevToolsHighlight { node, epoch },
        );
    }

    /// Open the find bar (Record 140, M10 Rec 6): a fresh bar
    /// for the active tab, input focused. Reopening keeps the
    /// query and its results. The hamburger menu closes, like
    /// every other menu action. Returns the focus task for the
    /// bar's input.
    /// The extension host, created on first use (Record 148,
    /// M10 Rec 11). The tab snapshot is refreshed from the real
    /// tabs first, so a guest that asks for the active tab sees
    /// the tab the user is actually on.
    fn ext_host_or_create(&mut self) -> Result<&mut pluto_ext::ExtensionHost, String> {
        if self.ext_host.is_none() {
            self.ext_host = Some(
                pluto_ext::ExtensionHost::new()
                    .map_err(|e| format!("cannot start extension host: {e}"))?,
            );
        }
        let snapshot: Vec<pluto_ext::TabInfo> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| pluto_ext::TabInfo {
                id: tab.id,
                url: tab.active_url.clone(),
                title: tab.title.clone(),
                active: index == self.active_tab,
            })
            .collect();
        self.ext_tabs.refresh(snapshot, self.next_tab_id);
        self.refresh_identity_snapshot();
        Ok(self.ext_host.as_mut().expect("host just created"))
    }

    /// Open a real tab for every URL a guest asked for with
    /// `tabs.create` since the last drain (Record 148). The
    /// provider promised each URL the shell's next tab id, and
    /// the shell is single-threaded, so `new_tab` assigns
    /// exactly that id.
    /// Record 172: ask the active tab's worker to capture its
    /// live page for the archiver. Fire-and-forget: the answer
    /// lands in `ext_tabs` via the `SnapshotCaptured` arm, and
    /// the guest's synchronous capture call reads it from
    /// there. Called on extension load, popup open, and after
    /// every popup event, so the stored snapshot is never
    /// older than the user's last interaction with the popup.
    fn request_ext_capture(&mut self) {
        let tab_id = self.active().id;
        self.send_command_to(
            tab_id,
            BrowserToRenderer::CaptureSnapshot { request_id: tab_id },
        );
    }

    fn drain_ext_creates(&mut self) {
        for url in self.ext_tabs.take_pending_creates() {
            self.new_tab(url);
        }
    }

    /// UA Switcher: refresh the identity provider snapshot
    /// from shell state. Active key is the per-domain override
    /// for the current site when override mode is on and one
    /// exists, else the global profile.
    fn refresh_identity_snapshot(&self) {
        let domain = self.current_site_host().unwrap_or_default();
        let overrides = pluto_net::parse_ua_overrides(&self.user_agent_overrides);
        let active = if self.user_agent_override_domain {
            overrides
                .get(&domain)
                .copied()
                .unwrap_or_else(|| {
                    pluto_net::UaProfile::from_key(&self.user_agent).unwrap_or_default()
                })
        } else {
            pluto_net::UaProfile::from_key(&self.user_agent).unwrap_or_default()
        };
        self.ext_identity.refresh(pluto_ext::IdentityState {
            active_key: active.key().to_string(),
            override_for_domain: self.user_agent_override_domain,
            random_mode: self.user_agent_random,
            current_domain: domain,
            current_ua: active.ua_string().to_string(),
        });
    }

    /// UA Switcher: apply + persist whatever the guest asked
    /// for during the last popup event.
    fn drain_identity_actions(&mut self) {
        use crate::extensions::IdentityAction;
        for action in self.ext_identity.take_pending() {
            match action {
                IdentityAction::SetActive(key) => {
                    self.user_agent_random = false;
                    if self.user_agent_override_domain {
                        if let Some(host) = self.current_site_host() {
                            let mut overrides =
                                pluto_net::parse_ua_overrides(&self.user_agent_overrides);
                            if key == "pluto" {
                                overrides.remove(&host);
                            } else if let Some(profile) =
                                pluto_net::UaProfile::from_key(&key)
                            {
                                overrides.insert(host, profile);
                            }
                            self.user_agent_overrides =
                                pluto_net::format_ua_overrides(&overrides);
                        } else {
                            self.user_agent = key;
                        }
                    } else {
                        self.user_agent = key;
                    }
                    self.apply_user_agent();
                    self.save_prefs();
                }
                IdentityAction::SetOverrideForDomain(enabled) => {
                    self.user_agent_override_domain = enabled;
                    self.save_prefs();
                }
                IdentityAction::SetRandomMode(enabled) => {
                    self.user_agent_random = enabled;
                    if enabled {
                        let seed = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_nanos() as u64)
                            .unwrap_or(0)
                            ^ (std::process::id() as u64).rotate_left(32);
                        self.user_agent =
                            pluto_net::random_ua_profile(seed).key().to_string();
                        self.apply_user_agent();
                    }
                    self.save_prefs();
                }
                IdentityAction::OpenPreferences => {
                    self.open_extension_popup = None;
                    self.open_settings_tab();
                }
            }
        }
        self.refresh_identity_snapshot();
    }

    /// UA Switcher toolbar icon: load the bundled extension
    /// (embedded signed component, materialised to the
    /// profile dir) on first click, then toggle its dropdown.
    fn toggle_ua_switcher(&mut self) {
        self.toggle_extension("ua-switcher");
    }

    /// Toolbar bundled extension: load embedded signed
    /// component on first click, toggle its dropdown.
    /// Reader Focus captures the active tab on open, so
    /// request a fresh capture before its popup renders.
    fn toggle_extension(&mut self, ext_id: &str) {
        if matches!(&self.open_extension_popup, Some((id, _)) if id == ext_id) {
            self.open_extension_popup = None;
            return;
        }
        let loaded = self
            .ext_host
            .as_ref()
            .is_some_and(|host| host.loaded_ids().iter().any(|id| id == ext_id));
        if !loaded {
            if let Err(e) = self.load_bundled_extension(ext_id) {
                eprintln!("[pluto] {ext_id} failed to load: {e}");
                return;
            }
        }
        self.request_ext_capture();
        let _ = self.dispatch_ext_event(ext_id, "refresh", "click", "");
        match self.ext_host_or_create() {
            Ok(host) => match host.popup(ext_id) {
                Some(Ok(tree)) => {
                    self.open_extension_popup = Some((ext_id.to_string(), tree));
                }
                Some(Err(e)) => eprintln!("[pluto] {ext_id} popup malformed: {e}"),
                None => eprintln!("[pluto] {ext_id} rendered no popup"),
            },
            Err(e) => eprintln!("[pluto] extension host: {e}"),
        }
    }

    fn load_bundled_extension(&mut self, ext_id: &str) -> Result<(), String> {
        use base64::Engine as _;
        let (manifest, encoded) = match ext_id {
            "ua-switcher" => (
                include_str!("../../../extensions/ua-switcher/manifest.toml"),
                include_str!("../../../extensions/ua-switcher/extension.wasm.b64"),
            ),
            "reader-focus" => (
                include_str!("../../../extensions/reader-focus/manifest.toml"),
                include_str!("../../../extensions/reader-focus/extension.wasm.b64"),
            ),
            "tab-saver" => (
                include_str!("../../../extensions/tab-saver/manifest.toml"),
                include_str!("../../../extensions/tab-saver/extension.wasm.b64"),
            ),
            other => return Err(format!("unknown bundled extension {other}")),
        };
        let dir = profile_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("extensions")
            .join(ext_id);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("manifest.toml"), manifest)
            .map_err(|e| e.to_string())?;
        let wasm = base64::engine::general_purpose::STANDARD
            .decode(encoded.split_whitespace().collect::<String>())
            .map_err(|e| e.to_string())?;
        std::fs::write(dir.join("extension.wasm"), wasm).map_err(|e| e.to_string())?;
        self.refresh_identity_snapshot();
        let tabs: std::sync::Arc<dyn pluto_ext::TabProvider> =
            self.ext_tabs.clone();
        let archive: std::sync::Arc<dyn pluto_ext::ArchiveProvider> =
            self.ext_tabs.clone();
        let identity: std::sync::Arc<dyn pluto_ext::IdentityProvider> =
            self.ext_identity.clone();
        let host = self.ext_host_or_create()?;
        host.load_full(&dir, tabs, archive, identity)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Dispatch one widget event into a loaded extension and
    /// re-render the open popup from the new tree (Record 148).
    /// Returns the new tree's one-line summary, or an error.
    /// A guest that does not re-render leaves the old tree up.
    fn dispatch_ext_event(
        &mut self,
        ext_id: &str,
        widget_id: &str,
        event_type: &str,
        value: &str,
    ) -> Result<String, String> {
        let host = self.ext_host_or_create()?;
        let new_tree = host
            .dispatch_ui_event(ext_id, widget_id, event_type, value)
            .map_err(|e| e.to_string())?;
        self.drain_ext_creates();
        self.drain_identity_actions();
        // Record 172: refresh the stored capture after every
        // popup event, so a Save click archives the page as of
        // the user's last interaction, not popup-open time.
        self.request_ext_capture();
        // UA Switcher: shell-side effects (random roll,
        // per-domain apply) can move the active profile after
        // the guest rendered; one refresh event re-renders
        // from the refreshed snapshot so radios never lie.
        let new_tree = if ext_id == "ua-switcher" {
            match self.ext_host_or_create() {
                Ok(host) => host
                    .dispatch_ui_event(ext_id, "refresh", "click", "")
                    .ok()
                    .flatten()
                    .or(new_tree),
                Err(_) => new_tree,
            }
        } else {
            new_tree
        };
        match new_tree {
            Some(tree) => {
                let summary = tree.summarize();
                self.open_extension_popup = Some((ext_id.to_string(), tree));
                Ok(summary)
            }
            None => Ok("(no re-render)".to_string()),
        }
    }

    /// Open the spatial canvas view (Record 144, M10 Rec 8):
    /// the header tab strip hides (the canvas is the tab
    /// view) and any hover preview is dropped with it — a
    /// stale preview would float over the canvas. The canvas
    /// is chrome, not a navigation: opening sends no Resize
    /// to any worker and touches no tab's compositor.
    fn open_canvas(&mut self) {
        self.menu_open = false;
        self.tab_preview = None;
        self.canvas_open = true;
    }

    /// Close the spatial canvas view (Record 144, M10 Rec 8):
    /// back to the page view with the active tab unchanged.
    /// Closing never closes a tab.
    fn close_canvas(&mut self) {
        self.canvas_open = false;
    }

    fn open_find(&mut self) -> Task<Message> {
        self.menu_open = false;
        if self.find_bar.is_none() {
            let tab_id = self.active().id;
            self.find_bar = Some(FindBarState {
                query: String::new(),
                total: None,
                current: None,
                case_sensitive: false,
                whole_word: false,
                tab_id,
            });
        }
        Self::focus_text_input("find-input")
    }

    /// Close the find bar and clear the search (Record 140, M10
    /// Rec 6): tells the active tab's worker to drop its
    /// matches (no answer expected), so the highlights leave
    /// the display list.
    fn close_find(&mut self) {
        if self.find_bar.take().is_some() {
            let (tab_id, epoch) = {
                let tab = self.active();
                (tab.id, tab.nav_epoch)
            };
            self.send_command_to(tab_id, BrowserToRenderer::FindClear { epoch });
        }
    }

    /// Send the find bar's current query to the active tab's
    /// worker (Record 140, M10 Rec 6): a `FindText` with the
    /// tab's `nav_epoch` (adopted from `DidCommit` — a stale
    /// epoch is ignored worker-side). Retargets the bar at the
    /// active tab, so a search after a tab switch starts fresh
    /// there. No-op when the bar is closed or the tab has no
    /// renderer yet. The answer comes back as `FindResults`.
    fn send_find_text(&mut self) {
        let Some(bar) = &self.find_bar else {
            return;
        };
        let (query, case_sensitive, whole_word) =
            (bar.query.clone(), bar.case_sensitive, bar.whole_word);
        let (tab_id, epoch) = {
            let tab = self.active();
            (tab.id, tab.nav_epoch)
        };
        if let Some(bar) = &mut self.find_bar {
            bar.tab_id = tab_id;
        }
        self.send_command_to(
            tab_id,
            BrowserToRenderer::FindText {
                query,
                case_sensitive,
                whole_word,
                epoch,
            },
        );
    }

    /// Step the current match (Record 140, M10 Rec 6): a
    /// `FindNavigate` to the active tab's worker. With no
    /// search run yet for the current query — or after a tab
    /// switch, where the bar's results belong to another tab —
    /// re-search first (Enter on a fresh bar searches, then
    /// jumps to the first match). No-op when the bar is closed.
    fn send_find_navigate(&mut self, forward: bool) {
        let Some(bar) = &self.find_bar else {
            return;
        };
        if bar.total.is_none() || bar.tab_id != self.active().id {
            self.send_find_text();
            return;
        }
        let (tab_id, epoch) = {
            let tab = self.active();
            (tab.id, tab.nav_epoch)
        };
        self.send_command_to(
            tab_id,
            BrowserToRenderer::FindNavigate { forward, epoch },
        );
    }

    /// Widget coordinates -> page coordinates (record 141, M10
    /// Rec 7): the widget is device px, the page is CSS px — so
    /// divide by the tab's zoom first, then add the viewport
    /// scroll (which the compositor already stores in CSS px).
    /// The worker hit-tests in page coordinates.
    fn page_coords(&self, x: f32, y: f32) -> (f32, f32) {
        let tab = self.active();
        let zoom = tab.zoom;
        let (sx, sy) = tab.compositor.scroll();
        (x / zoom + sx, y / zoom + sy)
    }

    /// Send the active tab's current zoom to its worker (record
    /// 141, M10 Rec 7): a `SetZoom` with the tab's `nav_epoch`
    /// (adopted from `DidCommit` — a stale epoch is ignored
    /// worker-side). No-op when the tab has no renderer yet.
    fn send_zoom(&mut self) {
        let tab_id = self.active().id;
        self.send_zoom_to(tab_id);
    }

    /// Send one tab's current zoom to its worker (record 141,
    /// M10 Rec 7): the per-tab form of `send_zoom`, for
    /// `RendererReady` (the ready tab is not necessarily the
    /// active one). No-op when the tab is gone.
    fn send_zoom_to(&mut self, tab_id: u64) {
        let Some(idx) = self.tab_index(tab_id) else {
            return;
        };
        let (epoch, factor) = {
            let tab = &self.tabs[idx];
            (tab.nav_epoch, tab.zoom)
        };
        self.send_command_to(
            tab_id,
            BrowserToRenderer::SetZoom { factor, epoch },
        );
    }

    /// Apply `factor` as the active tab's zoom (record 141, M10
    /// Rec 7): persist it for the tab's current origin, record
    /// it on the tab, keep the compositor's zoom in step, and
    /// send it to the worker. A no-op when the factor is already
    /// current. The origin is taken from the tab's active URL —
    /// a zoom on an opaque origin (`about:blank`, `data:`) lives
    /// in the tab only and is never persisted.
    fn set_zoom(&mut self, factor: f32) {
        let factor = zoom::clamp_factor(factor);
        let (origin, current) = {
            let tab = self.active();
            (pluto_ipc::origin_of(&tab.active_url), tab.zoom)
        };
        if factor == current {
            return;
        }
        let tab = self.active_mut();
        tab.zoom = factor;
        tab.compositor.set_zoom(factor);
        self.zoom_store.set(&origin, factor);
        self.zoom_store.save();
        self.send_zoom();
    }

    /// Step the active tab's zoom to the next level up (record
    /// 141, M10 Rec 7): `Ctrl++` and the hamburger menu's
    /// Zoom In entry.
    fn zoom_in(&mut self) {
        let current = self.active().zoom;
        self.set_zoom(zoom::step_in(current));
    }

    /// Step the active tab's zoom to the next level down (record
    /// 141, M10 Rec 7): `Ctrl+-` and the hamburger menu's
    /// Zoom Out entry.
    fn zoom_out(&mut self) {
        let current = self.active().zoom;
        self.set_zoom(zoom::step_out(current));
    }

    /// Reset the active tab's zoom to 100% (record 141, M10 Rec
    /// 7): `Ctrl+0` and the hamburger menu's Reset Zoom entry.
    fn zoom_reset(&mut self) {
        self.set_zoom(1.0);
    }

    /// Clear the find results the bar is showing (Record 140,
    /// M10 Rec 6): the count goes blank, but the bar stays
    /// open with its query — the next Enter or keystroke
    /// re-searches. Used on a navigation commit (the results
    /// belong to the old document). A tab switch needs no
    /// clearing: the bar's count is only shown while its
    /// `tab_id` is the active tab (see `find_bar_row`), and
    /// switching back shows the old count again.
    fn clear_find_results(&mut self) {
        if let Some(bar) = &mut self.find_bar {
            bar.total = None;
            bar.current = None;
        }
    }
    /// Tell a tab's worker the shell's session-history length and
    /// index (Stage 16 Phase 3, Rec 8 — finisher): the worker's
    /// realm mirrors them, so `history.length` and the `popstate`
    /// guard agree with the shell after every push / replace /
    /// traversal. No-op when the tab has no renderer yet.
    fn send_history_sync(&mut self, tab_id: u64) {
        if let Some(tab) = self.tab_mut(tab_id)
            && let Some(tx) = &tab.renderer_tx {
                let _ = tx.send(BrowserToRenderer::HistorySync {
                    length: tab.history.len(),
                    index: tab.history_index,
                });
            }
    }

    /// Record a theme change and forward it to every tab's worker
    /// as `SetTheme` (M6 Phase 3, Rec 12). A repeat of the current
    /// theme is not re-sent (both hooks can fire for one switch).
    /// The workers restyle against the new theme — never a refetch.
    fn apply_theme(&mut self, dark: bool) {
        if dark == self.dark_theme {
            return;
        }
        self.dark_theme = dark;
        for tab in &mut self.tabs {
            if let Some(tx) = &tab.renderer_tx {
                let _ = tx.send(BrowserToRenderer::SetTheme { dark });
            }
        }
    }

    /// The theme the preference means right now (settings
    /// round, 2026-11-28): a forced preference decides;
    /// System asks the OS.
    fn effective_dark(&self) -> bool {
        theme_pref_is_dark(self.theme_pref)
    }

    /// Apply the theme preference everywhere it matters
    /// (settings round, 2026-11-28): the workers get the
    /// effective dark flag via `apply_theme` (so
    /// `prefers-color-scheme` follows), and the returned task
    /// switches the shell's own libcosmic theme. For System
    /// the task restores the OS preference; for a forced theme
    /// it installs it. Callers return the task from `update`
    /// (or `init`) so libcosmic runs it.
    fn apply_theme_pref(&mut self) -> Task<Message> {
        self.apply_theme(self.effective_dark());
        match self.theme_pref {
            ThemePref::System => {
                cosmic::command::set_theme(cosmic::theme::system_preference())
            }
            ThemePref::Light => cosmic::command::set_theme(cosmic::Theme::light()),
            ThemePref::Dark => cosmic::command::set_theme(cosmic::Theme::dark()),
        }
    }

    /// Persist the shell's current preferences (settings
    /// round, 2026-11-28): every handler that changes a
    /// preference calls this instead of building a
    /// `ShellPrefs` by hand — a hand-built literal would
    /// silently reset the fields it does not mention.
    /// Record 174: apply the User-Agent settings to pluto-net
    /// (wire, immediately) and to the process env, so
    /// renderer children spawned from now on inherit them and
    /// their `navigator.userAgent` agrees with the wire.
    fn apply_user_agent(&self) {
        apply_user_agent_settings(&self.user_agent, &self.user_agent_overrides);
    }

    /// Record 174: the host a per-site UA override would
    /// apply to — the active web tab's, or the most recent
    /// web tab when Settings itself is active.
    fn current_site_host(&self) -> Option<String> {
        let tab = if self.tabs[self.active_tab].kind == TabKind::Web {
            Some(&self.tabs[self.active_tab])
        } else {
            self.tabs.iter().rev().find(|t| t.kind == TabKind::Web)
        }?;
        let rest = tab
            .active_url
            .strip_prefix("https://")
            .or_else(|| tab.active_url.strip_prefix("http://"))?;
        let authority = rest.split(['/', '?', '#']).next()?;
        let authority = authority.rsplit('@').next()?;
        let host = authority
            .strip_prefix('[')
            .and_then(|a| a.split(']').next())
            .unwrap_or_else(|| authority.split(':').next().unwrap_or_default());
        if host.is_empty() {
            None
        } else {
            Some(host.to_ascii_lowercase())
        }
    }

    fn save_prefs(&mut self) {
        let mut prefs = ShellPrefs {
            show_bookmarks_bar: self.show_bookmarks_bar,
            reverse_scrolling: self.reverse_scrolling,
            javascript: self.javascript,
            user_agent: self.user_agent.clone(),
            user_agent_overrides: self.user_agent_overrides.clone(),
            user_agent_random: self.user_agent_random,
            user_agent_override_domain: self.user_agent_override_domain,
            theme: self.theme_pref,
            homepage: self.homepage.clone(),
            welcome_seen: self.welcome_seen,
            newtab_tiles: self.newtab_tiles.clone(),
            newtab_removed: self.newtab_removed.clone(),
            search_provider: self.search_provider,
            devtools_height_frac: self.devtools_height_frac,
            devtools_view: self.devtools_view,
            // Record 135: the last saved geometry rides along
            // with every prefs write — a preference change must
            // never clobber it.
            window_geometry: self.window_geometry,
            // Record 173: diff against the loaded/last-saved
            // baseline so only fields this window changed
            // replay over the file on disk.
            profile_dir: self.prefs_baseline.profile_dir.clone(),
            baseline: Some(Box::new(self.prefs_baseline.clone())),
        };
        save_shell_prefs(&mut prefs);
        if let Some(baseline) = prefs.baseline {
            self.prefs_baseline = *baseline;
        }
    }

    /// Schedule a debounced window-geometry save (record 135):
    /// the write lands 500 ms after the last geometry event, so
    /// a drag-resize writes once instead of once per motion
    /// event (each write fsyncs). A newer schedule supersedes
    /// an older one via the generation counter; nothing is
    /// scheduled when the geometry has not changed.
    fn schedule_geometry_save(&mut self) -> Task<Message> {
        if !self.geometry_dirty {
            return Task::none();
        }
        self.geometry_save_gen += 1;
        let generation = self.geometry_save_gen;
        Task::perform(
            async move {
                tokio::time::sleep(GEOMETRY_SAVE_DEBOUNCE).await;
                Message::SaveWindowGeometry(generation)
            },
            cosmic::Action::App,
        )
    }

    /// Recompute the address-bar suggestions from the active
    /// tab's typed text against the persisted visit log
    /// (round B). History only — ranking and caps live in
    /// `address_suggest::rank_suggestions`.
    fn refresh_address_suggestions(&mut self) {
        let query = self.active().url_input.clone();
        let items =
            address_suggest::rank_suggestions(self.history_store.records(), &query);
        self.address_suggest.refresh(items);
    }

    /// Whether a shell overlay that owns the keyboard (menu,
    /// list panel, find bar, a dialog, DevTools) is up — the
    /// suggestion dropdown hides under those and its keys
    /// stand down, so e.g. ArrowDown in the history search
    /// box never moves a hidden highlight.
    fn address_suggest_blocked(&self) -> bool {
        self.menu_open
            || self.panel.is_some()
            || self.find_bar.is_some()
            || self.bookmark_dialog.is_some()
            || self.download_dialog.is_some()
            || self.folder_dialog.is_some()
            || self.devtools_panel.is_some()
    }

    /// Start a navigation in the active tab: update the address
    /// bar and status, reset the scroll, and hand the URL to the
    /// worker — or hold it until the worker starts. The old page
    /// stays visible until the new list lands: the holder keeps
    /// the last-good list.
    fn commit(&mut self, url: String) {
        self.commit_tab(self.active_tab, url);
    }

    /// Start a navigation in tab `tab_index` (Stage 16 Phase 3,
    /// Rec 8 — finisher): the same commit, addressed at one tab,
    /// so a background tab's JS traversal (`HistoryGo`) navigates
    /// that tab instead of the active one.
    ///
    /// A Back/Forward commit (`history_nav`, set by
    /// `traverse_to` before calling here) is a traversal — the
    /// target entry's `history.state` JSON rides in
    /// `CommitNavigation` and the worker restores it and fires
    /// `popstate` after the commit; a reload of the current entry
    /// restores its state and its scroll too. A fresh navigation
    /// carries `None` / `false` and resets the scroll. The scroll
    /// to restore is stashed in `pending_scroll_restore` and
    /// applied when the new list lands (its max-scroll is known
    /// only then).
    fn commit_tab(&mut self, tab_index: usize, url: String) {
        // Round B: navigating the active tab closes the
        // suggestion dropdown (a background tab's navigation
        // leaves the user's typing alone).
        if tab_index == self.active_tab {
            self.address_suggest.dismiss();
        }
        // Stage 13 Rec 12c: restart policy — a dead tab (three
        // crashes in 60 s) accepts no navigation except Reload,
        // which clears `dead` before calling here.
        if self.tabs[tab_index].dead {
            self.tabs[tab_index].status =
                "Renderer crashed repeatedly — press Reload to retry".to_string();
            return;
        }
        // Record 110: a frozen tab does not navigate — its
        // renderer is shut down and its state is on disk. The
        // only way back is unfreezing (Ctrl+Shift+F / the menu),
        // which clears `frozen` before calling here itself.
        if self.tabs[tab_index].frozen {
            self.tabs[tab_index].status =
                "Tab is frozen — press Ctrl+Shift+F to unfreeze".to_string();
            return;
        }
        // Settings-as-a-tab-page (2026-11-29): navigating to
        // `about:settings` shows the Settings page in THIS tab —
        // no worker, no fetch, no history entry — and any other
        // navigation in a settings tab converts it to a web tab
        // (the worker starts on the next subscription pass;
        // `pending_url` holds the URL until `RendererReady`
        // flushes it, exactly like a fresh tab's first load).
        if matches!(url.as_str(), SETTINGS_URL | NEW_TAB_URL | WELCOME_URL) {
            let homepage = self.homepage.clone();
            {
                let tab = &mut self.tabs[tab_index];
                tab.kind = match url.as_str() {
                    SETTINGS_URL => TabKind::Settings,
                    NEW_TAB_URL => TabKind::NewTab,
                    _ => TabKind::Welcome,
                };
                tab.title = match tab.kind {
                    TabKind::Settings => "Settings".to_string(),
                    TabKind::NewTab => "New Tab".to_string(),
                    _ => "Welcome to Pluto".to_string(),
                };
                tab.active_url = url.clone();
                tab.url_input = address_display(&url).to_string();
                tab.url_input_dirty = false;
                tab.status = String::new();
                tab.pending_url = None;
                tab.progress = None;
                tab.newtab_query.clear();
                tab.settings_draft = (tab.kind == TabKind::Settings)
                    .then(|| SettingsDraft::new(&homepage));
            }
            self.sync_window_title();
            return;
        }
        if self.tabs[tab_index].is_internal() {
            let tab = &mut self.tabs[tab_index];
            tab.kind = TabKind::Web;
            tab.settings_draft = None;
            tab.newtab_query.clear();
        }
        self.tabs[tab_index].crashed = false;
        // Stage 13 Rec 11: the page being left is the referrer
        // for the next navigation's document fetch (the broker's
        // loader holds the referrer context in broker mode).
        let prev_url = self.tabs[tab_index].active_url.clone();
        self.broker.loader().set_referrer_document(&prev_url);
        // Stage 16 Phase 3, Rec 8 (finisher): what the worker
        // restores. A traversal takes the target entry's state and
        // scroll; a reload takes the current entry's; a fresh
        // navigation takes neither. The page being left keeps its
        // scroll in its entry — except on a traversal, where
        // `traverse_to` already saved it before moving the index.
        // A stale `history_nav` (a traversal whose `DidCommit`
        // never arrived) only counts when the URL is the entry
        // the index points at — anything else is fresh.
        let (state_json, traversal, restore_scroll) = {
            let tab = &mut self.tabs[tab_index];
            let is_traversal = tab.history_nav
                && !tab.history.is_empty()
                && tab.history[tab.history_index].url == url;
            if is_traversal {
                let entry = &tab.history[tab.history_index];
                (entry.state_json.clone(), true, Some(entry.scroll))
            } else {
                tab.history_nav = false;
                if !tab.history.is_empty() {
                    let idx = tab.history_index;
                    tab.history[idx].scroll = tab.compositor.scroll();
                }
                if !tab.history.is_empty() && tab.history[tab.history_index].url == url {
                    let entry = &tab.history[tab.history_index];
                    (entry.state_json.clone(), false, Some(entry.scroll))
                } else {
                    (None, false, None)
                }
            }
        };
        let has_renderer = {
            let tab = &mut self.tabs[tab_index];
            tab.active_url = url.clone();
            tab.url_input = address_display(&url).to_string(); // Record 161: about:blank shows empty.
            tab.url_input_dirty = false;
            tab.title = url.clone();
            match restore_scroll {
                Some(scroll) => tab.pending_scroll_restore = Some(scroll),
                None => tab.compositor.reset_scroll(),
            }
            // A navigation expects a new display list: until it
            // activates, frames presenting the old list count as
            // deadline-missed (Stage 8 Rec 2).
            tab.compositor.note_expected_list();
            // Perf (Stage 8 Rec 5): the page being left gets its
            // summary line first, then the new navigation starts the
            // clock for first paint / first contentful paint.
            eprintln!("{}", perf::summary());
            if let Ok(mut counters) = perf::global().lock() {
                counters.note_navigation_start();
            }
            tab.status = format!("Loading {url}…");
            tab.progress = None;
            // Record 93 + 159: the new page starts on the
            // default (Pluto) icon — unless this tab already
            // knows the new origin's favicon, restored at once
            // so a Back/Forward doesn't flash the default. The
            // worker re-reports at commit either way (adopting
            // the scanner's fetch or retrying a failure).
            let origin = pluto_ipc::origin_of(&url);
            tab.favicon_id = tab.favicon_by_origin.get(&origin).copied().flatten();
            // Record 159: the old page's thumbnail must not
            // preview for the new page.
            tab.thumbnail.lock().unwrap().clear();
            tab.renderer_tx.is_some()
        };
        if has_renderer {
            // Stage 18 (M9 stage 3): the inspector's epoch
            // moves with the navigation — the worker bumps its
            // own on `start_navigation`, so the shell's copy
            // must move here, at the send.
            self.tabs[tab_index].inspector_epoch += 1;
            // Record 116: a `noreferrer` open consumes the flag
            // here — this navigation's fetch sends no `Referer`,
            // and the flag clears so a later reload navigates
            // normally. (When there is no renderer yet the flag
            // stays set and the `RendererReady` flush consumes
            // it instead.)
            let no_referrer = self.tabs[tab_index].pending_no_referrer;
            self.tabs[tab_index].pending_no_referrer = false;
            // Record 161: navigation goes through the embed
            // view, the same surface a host app drives.
            RendererView::new(&mut self.tabs[tab_index].renderer_tx).navigate_with(
                &url,
                NavigateOptions {
                    state_json,
                    traversal,
                    // A traversal / reload restores the entry's
                    // scroll; a fresh navigation starts at the top.
                    scroll: restore_scroll.unwrap_or((0.0, 0.0)),
                    no_referrer,
                },
            );
        } else {
            self.tabs[tab_index].pending_url = Some(url);
        }
    }

    /// Move to the history entry at `index` in tab `tab_index`
    /// (Back/Forward, a History-panel click, or a JS
    /// `HistoryGo`): save the scroll of the entry being left,
    /// move the index, and commit with the target entry's state
    /// and scroll (a traversal). A no-op when the index is out
    /// of range, or when the index is already current.
    fn traverse_to_tab(&mut self, tab_index: usize, index: usize) {
        let url = {
            let tab = &mut self.tabs[tab_index];
            if index >= tab.history.len() || index == tab.history_index {
                return;
            }
            if !tab.history.is_empty() {
                let idx = tab.history_index;
                tab.history[idx].scroll = tab.compositor.scroll();
            }
            tab.history_index = index;
            tab.history_nav = true;
            tab.history[index].url.clone()
        };
        self.commit_tab(tab_index, url);
    }

    /// Move the ACTIVE tab to the history entry at `index`.
    fn traverse_to(&mut self, index: usize) {
        self.traverse_to_tab(self.active_tab, index);
    }

    /// The hamburger menu panel: one text button per working
    /// item (see `menu_items`). It renders in-column below the
    /// nav bar while open — the same list with the same actions
    /// a floating popover would show.
    /// The hamburger menu (UI round, 2026-11-27): a compact
    /// 260px dropdown, right-aligned under the hamburger — not
    /// the half-screen column it was. Below the backend items,
    /// a divider, then the bookmarks-bar checkbox — the only view
    /// option left in the menu (tab placement moved out to the
    /// Settings page only, 2026-11-28).
    fn menu_panel(&self) -> Element<'_, Message> {
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        for label in menu_items() {
            let message = match *label {
                "History" => Message::ShowHistory,
                "New Tab" => Message::NewTab,
                "New Window" => Message::NewWindow,
                "Settings" => Message::ShowSettings,
                "DevTools" => Message::ShowDevTools,
                "Downloads" => Message::ShowDownloads,
                "Find in Page" => Message::OpenFind,
                "Zoom In" => Message::ZoomIn,
                "Zoom Out" => Message::ZoomOut,
                "Reset Zoom" => Message::ZoomReset,
                // `menu_items` is the pinned backend list; a new
                // entry needs a message here too.
                _ => unreachable!("menu item {label} has no message"),
            };
            items.push(
                widget::button::text(*label)
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(message)
                    .width(Length::Fill)
                    .into(),
            );
        }
        // Record 110: the Freeze entry — the discoverable form
        // of Ctrl+Shift+F. The label follows the active tab
        // (frozen tabs offer to unfreeze); a settings tab has no
        // renderer to freeze, so it gets no entry. It is not in
        // `menu_items` (that list is pinned to working backends
        // with static labels) — like the bookmarks-bar checkbox
        // below, it is added separately.
        if !self.active().is_settings() {
            let freeze_label = if self.active().frozen {
                "Unfreeze tab ❄"
            } else {
                "Freeze tab ❄"
            };
            items.push(
                widget::button::text(freeze_label)
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::ToggleFreezeTab)
                    .width(Length::Fill)
                    .into(),
            );
        }
        items.push(widget::divider::horizontal::default().into());
        // The bookmarks-bar checkbox (bookmarks round,
        // 2026-11-28): the only view option in the menu — it is
        // not in `menu_items` (that list is pinned to working
        // backends). Checked = the bar is visible; clicking
        // toggles it and persists the choice.
        let bar_label = if self.show_bookmarks_bar {
            "Bookmarks bar ✓"
        } else {
            "Bookmarks bar"
        };
        items.push(
            widget::button::text(bar_label)
                .class(small_button_style(SmallButtonBase::Text, false))
                .on_press(Message::ToggleBookmarksBar)
                .width(Length::Fill)
                .into(),
        );
        // Record 144 (M10 Rec 8): the spatial canvas toggle —
        // the same ✓ idiom as the bookmarks-bar checkbox
        // above. Checked = the canvas view is open; it is not
        // in `menu_items` (that list is pinned to working
        // backends with static labels), like the Freeze entry.
        let canvas_label = if self.canvas_open {
            "Canvas ✓"
        } else {
            "Canvas"
        };
        items.push(
            widget::button::text(canvas_label)
                .class(small_button_style(SmallButtonBase::Text, false))
                .on_press(Message::ToggleCanvas)
                .width(Length::Fill)
                .into(),
        );
        let panel = widget::column(items).spacing(4).padding(8);
        let boxed = widget::container(panel)
            .width(Length::Fixed(MENU_PANEL_WIDTH))
            .style(panel_container_style);
        widget::row([
            cosmic::iced::widget::space().width(Length::Fill).into(),
            boxed.into(),
        ])
        .into()
    }

    /// The spatial canvas view (Record 144, M10 Rec 8, first
    /// slice): the mode switch only — an empty canvas with a
    /// "no tabs" state. Nodes (Rec 2), drag (Rec 3), and
    /// groups (Rec 4) land in later rounds; this round proves
    /// the switch works. The canvas is chrome, not a
    /// navigation: it sends no Resize to any worker and the
    /// pages underneath are untouched, so closing returns to
    /// the page view with the active tab unchanged.
    fn canvas_view(&self) -> Element<'_, Message> {
        let count = self.tabs.len();
        let body = widget::column([
            widget::text("Spatial canvas").size(20).into(),
            widget::text(format!(
                "{count} tab{} — nodes land in the next round; for now this is the empty canvas.",
                if count == 1 { "" } else { "s" }
            ))
            .size(14)
            .into(),
            widget::text("Esc returns to the page view.")
                .size(12)
                .into(),
        ])
        .spacing(8)
        .align_x(Alignment::Center);
        widget::container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .into()
    }

    /// The bookmarks bar, directly below the nav bar (UI round,
    /// 2026-11-27): a flat 30px strip with the theme's
    /// component background, 8px side padding, 4px gaps, 12px
    /// chip text, and a 16px favicon when one is set — the
    /// bottom divider in `view` is the strip's lower edge.
    /// The pencil at the far right (bookmarks round, 2026-11-28)
    /// toggles edit mode: every chip gets a × that removes it,
    /// and chip clicks stop navigating. Right-click anywhere on
    /// the bar — empty space, pencil, or a chip — opens the
    /// bar's context menu (see `bar_context_menu_overlay`).
    fn bookmarks_bar(&self) -> Element<'_, Message> {
        let entries = bookmarks_bar_entries(&self.bookmarks);
        let mut children: Vec<Element<'_, Message>> = Vec::new();
        if entries.is_empty() {
            children.push(
                widget::text("No bookmarks yet — use the star to save this page.")
                    .size(12)
                    .into(),
            );
        } else {
            for entry in entries {
                children.push(self.bar_chip(entry));
            }
        }
        // The pencil, always last: the edit-mode toggle, pinned
        // to the bar's far right by the fill space before it.
        children.push(cosmic::iced::widget::space().width(Length::Fill).into());
        let pencil = widget::button::custom(
            widget::icon(bundled_icon(PENCIL_ICON_SVG)).size(16),
        )
        .class(bookmarks_bar_control_style(
            SmallButtonBase::Text,
            self.bookmarks_edit_mode,
        ))
        .on_press(Message::ToggleBookmarksEditMode)
        .into();
        children.push(pencil);
        let row = widget::row(children).spacing(4);
        // The bar's own right-click area wraps the whole row:
        // right-click on empty space (or the pencil) opens the
        // generic bar menu. Chips carry their own right-click
        // area (see `bar_chip`), which reports first and makes
        // this outer handler a no-op for that click (see
        // `bar_context_chip`).
        let area = cosmic::iced::widget::mouse_area(row)
            .on_right_press(Message::BarContextMenuBar);
        widget::container(area)
            .style(bookmarks_bar_style)
            .width(Length::Fill)
            .height(Length::Fixed(30.0))
            .padding(cosmic::iced::core::Padding {
                top: 0.0,
                right: 8.0,
                bottom: 0.0,
                left: 8.0,
            })
            .align_y(Alignment::Center)
            .into()
    }

    /// One bookmarks-bar chip (bookmarks round, 2026-11-28): a
    /// bookmark (favicon + title) or a folder (folder icon +
    /// name). In edit mode the chip is not a button — only its ×
    /// acts, so a click on the chip body does nothing. Otherwise
    /// a bookmark chip navigates and a folder chip opens its
    /// dropdown. A right-click area wraps the chip and reports
    /// its own menu before the bar's area sees the click.
    fn bar_chip(&self, entry: BarEntry) -> Element<'_, Message> {
        let (is_folder, label, url, folder_id) = match entry {
            BarEntry::Bookmark { title, url } => {
                (false, ellipsize(&title, 24), Some(url), None)
            }
            BarEntry::Folder { id, name } => (true, ellipsize(&name, 24), None, Some(id)),
        };
        let mut row_children: Vec<Element<'_, Message>> = Vec::new();
        if is_folder {
            let icon: Element<'_, Message> =
                widget::icon(bundled_icon(FOLDER_ICON_SVG)).size(16).into();
            row_children.push(icon);
        } else if let Some(image) = url
            .as_ref()
            .and_then(|url| self.bookmark_favicons.get(url))
        {
            row_children.push(Self::decoded_image_element(image.clone(), 16.0));
        }
        row_children.push(widget::text(label).size(12).into());
        let chip: Element<'_, Message> = if self.bookmarks_edit_mode {
            // Edit mode: the × removes; the chip body is inert
            // (a plain row, not a button, so nothing navigates).
            let mut remove_children = row_children;
            let message = if is_folder {
                Message::BarRemoveFolder(folder_id.clone().unwrap_or_default())
            } else {
                Message::RemoveBookmark(url.clone().unwrap_or_default())
            };
            remove_children.push(
                widget::button::text("×")
                    .class(bookmarks_bar_control_style(SmallButtonBase::Text, false))
                    .on_press(message)
                    .into(),
            );
            widget::row(remove_children).spacing(4).into()
        } else if is_folder {
            let id = folder_id.clone().unwrap_or_default();
            widget::button::custom(widget::row(row_children).spacing(4))
                .class(accent_hover_button_style(
                    SmallButtonBase::Text,
                    self.open_folder.as_deref() == Some(id.as_str()),
                ))
                .on_press(Message::ToggleFolderPopup(id))
                .into()
        } else {
            widget::button::custom(widget::row(row_children).spacing(4))
                .class(small_button_style(SmallButtonBase::Text, false))
                .on_press(Message::NavigateTo(url.clone().unwrap_or_default()))
                .into()
        };
        // The chip's own right-click area: reports its menu
        // before the bar's area, and sets the flag that makes
        // the bar's handler a no-op for this same click.
        let right_message = if is_folder {
            Message::BarContextMenuFolder(folder_id.clone().unwrap_or_default())
        } else {
            Message::BarContextMenuBookmark(url.clone().unwrap_or_default())
        };
        cosmic::iced::widget::mouse_area(chip)
            .on_right_press(right_message)
            .into()
    }

    /// The bookmarks-bar context menu (bookmarks round,
    /// 2026-11-28): a small popup below the bar, left-aligned
    /// (a fixed position — the right-click area reports no
    /// cursor position, so the menu sits at the bar's left
    /// edge). Closes on any item click.
    fn bar_context_menu_overlay(&self) -> Option<Element<'_, Message>> {
        let menu = self.bar_context_menu.as_ref()?;
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        match menu {
            BarContextMenu::Bar => {
                items.push(
                    widget::button::text("Add bookmark")
                        .class(bookmarks_bar_control_style(SmallButtonBase::Text, false))
                        .on_press(Message::BarAddBookmark)
                        .width(Length::Fill)
                        .into(),
                );
                items.push(
                    widget::button::text("Add folder")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::BarAddFolder)
                        .width(Length::Fill)
                        .into(),
                );
                items.push(
                    widget::button::text("Edit bookmarks")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::BarEditBookmarks)
                        .width(Length::Fill)
                        .into(),
                );
                items.push(
                    widget::button::text("Hide bookmarks bar")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::BarHideBookmarksBar)
                        .width(Length::Fill)
                        .into(),
                );
            }
            BarContextMenu::Bookmark { url } => {
                items.push(
                    widget::button::text("Edit")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::BarEditBookmark(url.clone()))
                        .width(Length::Fill)
                        .into(),
                );
                items.push(
                    widget::button::text("Remove")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::RemoveBookmark(url.clone()))
                        .width(Length::Fill)
                        .into(),
                );
            }
            BarContextMenu::Folder { id } => {
                items.push(
                    widget::button::text("Add bookmark here")
                        .class(bookmarks_bar_control_style(SmallButtonBase::Text, false))
                        .on_press(Message::BarAddBookmarkHere(id.clone()))
                        .width(Length::Fill)
                        .into(),
                );
                items.push(
                    widget::button::text("Remove")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::BarRemoveFolder(id.clone()))
                        .width(Length::Fill)
                        .into(),
                );
            }
        }
        let panel = widget::column(items).spacing(4).padding(8);
        let boxed = widget::container(panel)
            .width(Length::Fixed(BAR_POPUP_WIDTH))
            .style(panel_container_style);
        Some(
            widget::column([
                cosmic::iced::widget::space()
                    .height(Length::Fixed(BAR_POPUP_TOP))
                    .into(),
                widget::row([
                    boxed.into(),
                    cosmic::iced::widget::space().width(Length::Fill).into(),
                ])
                .into(),
            ])
            .into(),
        )
    }

    /// The tab preview popup (record 142, Firefox-style round):
    /// the hovered tab's title + URL + thumbnail, under the
    /// header strip and anchored to the tab's strip position
    /// (see `tab_preview_left`). The popup holds no interactive
    /// widgets, so it never takes focus, and it closes when the
    /// mouse leaves the tab chip (`TabPreviewLeave`) or the tab
    /// list changes. Record 159: the thumbnail is a real
    /// offscreen capture of the tab's display list (see
    /// `viewport::ThumbnailSlot`); a tab that never painted
    /// (opened in background, crashed, still loading) keeps the
    /// honestly labelled placeholder, never a faked screenshot.

    fn tab_menu_item(
        &self,
        label: String,
        message: Option<Message>,
    ) -> Element<'_, Message> {
        let mut button = widget::button::text(label)
            .class(small_button_style(SmallButtonBase::Text, false))
            .width(Length::Fill);
        if let Some(message) = message {
            button = button.on_press(message);
        }
        button.into()
    }

    /// Tab right-click menu (Erin, 2026-12-24): the
    /// Firefox-shaped item list from her screenshot, in
    /// Bright & Cool panel styling. Submenu rows expand
    /// inline (Move / Share / Send to Mobile / Close
    /// Multiple); unavailable actions render disabled,
    /// never silently missing.
    fn tab_context_menu_overlay(&self) -> Option<Element<'_, Message>> {
        let (index, sub) = self.tab_context_menu?;
        let tab = self.tabs.get(index)?;
        use TabMenuAction as A;
        let item = |label: &str, action: A| {
            self.tab_menu_item(label.to_string(), Some(Message::TabMenu(index, action)))
        };
        let sep = || -> Element<'_, Message> {
            widget::divider::horizontal::default().into()
        };
        let mut items: Vec<Element<'_, Message>> = vec![
            item("New Tab to Right", A::NewTabRight),
            item("Add Tab to New Group", A::AddToNewGroup),
            item(
                if self.split_tab_id == Some(tab.id) {
                    "Remove Split View"
                } else {
                    "Add Split View"
                },
                A::ToggleSplit,
            ),
            sep(),
            item("Reload Tab", A::Reload),
            item(if tab.muted { "Unmute Tab" } else { "Mute Tab" }, A::ToggleMute),
            item(if tab.pinned { "Unpin Tab" } else { "Pin Tab" }, A::TogglePin),
            item(
                if tab.frozen { "Load Tab" } else { "Unload Tab" },
                A::ToggleUnload,
            ),
            item("Duplicate Tab", A::Duplicate),
            sep(),
            item("Bookmark Tab…", A::Bookmark),
            self.tab_menu_item(
                "Move Tab  ›".into(),
                Some(Message::TabMenuSubmenu(TabMenuSub::Move)),
            ),
        ];
        if sub == Some(TabMenuSub::Move) {
            items.push(item("    Move Left", A::MoveLeft));
            items.push(item("    Move Right", A::MoveRight));
            items.push(item("    Move to Start", A::MoveStart));
            items.push(item("    Move to End", A::MoveEnd));
        }
        items.push(self.tab_menu_item(
            "Share  ›".into(),
            Some(Message::TabMenuSubmenu(TabMenuSub::Share)),
        ));
        if sub == Some(TabMenuSub::Share) {
            items.push(item("    Copy Link", A::CopyLink));
            items.push(item("    Copy Title", A::CopyTitle));
            items.push(item("    Share via Email", A::ShareEmail));
        }
        items.push(item("Select All Tabs", A::SelectAll));
        items.push(self.tab_menu_item(
            "Send to Mobile  ›".into(),
            Some(Message::TabMenuSubmenu(TabMenuSub::Send)),
        ));
        if sub == Some(TabMenuSub::Send) {
            items.push(self.tab_menu_item("    No paired device".into(), None));
        }
        items.push(sep());
        items.push(self.tab_menu_item(
            "Close Tab".into(),
            (self.tabs.len() > 1).then_some(Message::TabMenu(index, A::Close)),
        ));
        let dupes = self.duplicate_count(index);
        items.push(self.tab_menu_item(
            format!("Close Duplicate Tabs ({dupes})"),
            (dupes > 0).then_some(Message::TabMenu(index, A::CloseDuplicates)),
        ));
        items.push(self.tab_menu_item(
            "Close Multiple Tabs  ›".into(),
            Some(Message::TabMenuSubmenu(TabMenuSub::CloseMultiple)),
        ));
        if sub == Some(TabMenuSub::CloseMultiple) {
            items.push(item("    Close Tabs to Left", A::CloseLeft));
            items.push(item("    Close Tabs to Right", A::CloseRight));
            items.push(item("    Close Other Tabs", A::CloseOthers));
        }
        items.push(self.tab_menu_item(
            "Reopen Closed Tab".into(),
            (!self.closed_tabs.is_empty())
                .then_some(Message::TabMenu(index, A::ReopenClosed)),
        ));
        let width = tab_width_for(self.tabs.len(), tab_strip_width(self.window_size.0));
        let left = (index as f32 * (width + TAB_GAP) - self.tab_scroll_offset)
            .clamp(8.0, (self.window_size.0 - 276.0).max(8.0));
        let panel = widget::column(items).spacing(2).padding(8);
        let boxed = widget::container(panel)
            .width(Length::Fixed(260.0))
            .style(panel_container_style);
        Some(
            widget::column([
                cosmic::iced::widget::space()
                    .height(Length::Fixed(TAB_BAR_BUTTON + 4.0))
                    .into(),
                widget::row([
                    cosmic::iced::widget::space()
                        .width(Length::Fixed(left))
                        .into(),
                    boxed.into(),
                    cosmic::iced::widget::space().width(Length::Fill).into(),
                ])
                .into(),
            ])
            .into(),
        )
    }

    /// Split view's right pane: the split tab's last-good
    /// display list (visual split; input stays with the
    /// active/left tab). Internal pages show title + URL.
    fn split_pane<'a>(&'a self, tab: &'a Tab) -> Element<'a, Message> {
        if tab.kind != TabKind::Web {
            return widget::container(
                widget::column([
                    widget::text(tab.title.clone()).size(16).into(),
                    widget::text(tab.active_url.clone()).size(12).into(),
                ])
                .spacing(8)
                .padding(16),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .style(panel_container_style)
            .into();
        }
        cosmic::iced::widget::Shader::new(WebViewport {
            clear_color: [1.0, 1.0, 1.0, 1.0],
            display: tab.compositor.display(),
            resources: Arc::clone(&tab.resources),
            scroll: {
                let (sx, sy) = tab.compositor.scroll();
                (sx * tab.zoom, sy * tab.zoom)
            },
            video_dirty: Arc::clone(&tab.video_dirty),
            thumbnail: Arc::clone(&tab.thumbnail),
            cursor: cosmic::iced::mouse::Interaction::None,
        })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn tab_preview_overlay(&self) -> Option<Element<'_, Message>> {
        let index = self.tab_preview?;
        let tab = self.tabs.get(index)?;
        let width = tab_width_for(
            self.tabs.len(),
            tab_strip_width(self.window_size.0),
        );
        let left = tab_preview_left(
            index,
            width,
            self.tab_scroll_offset,
            self.window_size.0,
        );
        let title = tab_label(tab);
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        items.push(
            widget::row([
                self.favicon_element(tab),
                widget::text(title)
                    .size(13)
                    .width(Length::Fill)
                    .into(),
            ])
            .spacing(4)
            .align_y(Alignment::Center)
            .into(),
        );
        items.push(
            widget::text(tab.active_url.clone())
                .size(11)
                .width(Length::Fill)
                .into(),
        );
        // Record 159: the captured thumbnail when there is one
        // (a fresh handle per view build, like the favicon —
        // 256x144 re-upload on hover frames only), else the
        // honest placeholder.
        let thumbnail = tab
            .thumbnail
            .lock()
            .unwrap()
            .image
            .as_ref()
            .map(|image| (image.width, image.height, image.rgba.clone()));
        match thumbnail {
            Some((width, height, rgba)) => {
                let handle =
                    cosmic::iced::widget::image::Handle::from_rgba(width, height, rgba);
                items.push(
                    cosmic::iced::widget::image(handle)
                        .width(Length::Fill)
                        .height(Length::Fixed(130.0))
                        .into(),
                );
            }
            None => items.push(
                widget::container(
                    widget::text("Thumbnail not captured").size(11),
                )
                .width(Length::Fill)
                .height(Length::Fixed(130.0))
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(|theme: &cosmic::Theme| {
                    use cosmic::iced::core::{Background, Border, Color, border::Radius};
                    let component = &theme.current_container().component;
                    cosmic::iced::widget::container::Style {
                        background: Some(Background::Color(Color::from(component.base))),
                        border: Border {
                            radius: Radius::from(4.0),
                            width: 1.0,
                            color: Color::from(component.divider),
                        },
                        ..Default::default()
                    }
                })
                .into(),
            ),
        }
        let panel = widget::column(items).spacing(8).padding(8);
        let boxed = widget::container(panel)
            .width(Length::Fixed(TAB_PREVIEW_WIDTH))
            .style(panel_container_style);
        Some(
            widget::column([
                cosmic::iced::widget::space()
                    .height(Length::Fixed(TAB_PREVIEW_TOP))
                    .into(),
                widget::row([
                    cosmic::iced::widget::space()
                        .width(Length::Fixed(left))
                        .into(),
                    boxed.into(),
                    cosmic::iced::widget::space().width(Length::Fill).into(),
                ])
                .into(),
            ])
            .into(),
        )
    }

    /// A folder's dropdown under the bookmarks bar (bookmarks
    /// round, 2026-11-28): the folder's bookmarks, one click to
    /// navigate; an empty folder says so instead of showing a
    /// bare empty popup. Closes on any click.
    fn folder_popup_overlay(&self) -> Option<Element<'_, Message>> {
        let id = self.open_folder.as_ref()?;
        let folder = self.bookmarks.folder(id)?;
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        if folder.bookmarks.is_empty() {
            items.push(widget::text("Empty folder").size(12).into());
        } else {
            for bookmark in &folder.bookmarks {
                let mut row_children: Vec<Element<'_, Message>> = Vec::new();
                if let Some(image) = self.bookmark_favicons.get(&bookmark.url) {
                    row_children.push(Self::decoded_image_element(image.clone(), 16.0));
                }
                row_children.push(
                    widget::text(ellipsize(&bookmark.title, 24))
                        .size(12)
                        .into(),
                );
                items.push(
                    widget::button::custom(widget::row(row_children).spacing(4))
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::NavigateTo(bookmark.url.clone()))
                        .width(Length::Fill)
                        .into(),
                );
            }
        }
        let panel = widget::column(items).spacing(4).padding(8);
        let boxed = widget::container(panel)
            .width(Length::Fixed(BAR_POPUP_WIDTH))
            .style(panel_container_style);
        Some(
            widget::column([
                cosmic::iced::widget::space()
                    .height(Length::Fixed(BAR_POPUP_TOP))
                    .into(),
                widget::row([
                    boxed.into(),
                    cosmic::iced::widget::space().width(Length::Fill).into(),
                ])
                .into(),
            ])
            .into(),
        )
    }

    /// The address-bar suggestion dropdown (round B): up to
    /// six history rows hanging under the address bar, as
    /// wide as the bar itself (`address_bar_geometry`, the
    /// same anchor the DevTools dropdown uses), title over
    /// URL, the keyboard-highlighted row filled Bright &
    /// Cool indigo. A click opens the row; Up/Down + Enter
    /// and Escape are handled in `update`. Hidden while a
    /// keyboard-owning overlay is up (see
    /// `address_suggest_blocked`).
    fn address_suggestions_overlay(&self) -> Option<Element<'_, Message>> {
        if !self.address_suggest.is_open() || self.address_suggest_blocked() {
            return None;
        }
        let highlight = self.address_suggest.highlight();
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        for (index, item) in self.address_suggest.items().iter().enumerate() {
            let highlighted = highlight == Some(index);
            // Title leads when known (the match may be in it),
            // the URL follows so the row still says where it
            // goes; no title, the URL leads alone.
            let mut lines: Vec<Element<'_, Message>> = Vec::new();
            if let Some(title) = &item.title {
                let mut text = widget::text(ellipsize(title, 72)).size(13);
                if highlighted {
                    text = text.class(cosmic::theme::Text::Color(
                        cosmic::iced::core::Color::WHITE,
                    ));
                }
                lines.push(text.into());
            }
            let url_color = if highlighted {
                shell_theme::turquoise()
            } else {
                shell_theme::violet()
            };
            lines.push(
                widget::text(ellipsize(&item.url, 96))
                    .size(11)
                    .class(cosmic::theme::Text::Color(url_color))
                    .into(),
            );
            items.push(
                widget::button::custom(widget::column(lines).spacing(1))
                    .class(suggestion_row_style(highlighted))
                    .on_press(Message::AddressSuggestionPick(index))
                    .width(Length::Fill)
                    .into(),
            );
        }
        let (addr_left, addr_width) = address_bar_geometry(self.window_size.0);
        let boxed = widget::container(widget::column(items).spacing(2).padding(6))
            .width(Length::Fixed(addr_width))
            .style(suggestion_panel_style);
        Some(
            widget::container(boxed)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(cosmic::iced::core::Padding {
                    top: MENU_OVERLAY_TOP,
                    right: 0.0,
                    bottom: 0.0,
                    left: addr_left,
                })
                .align_x(Alignment::Start)
                .align_y(Alignment::Start)
                .into(),
        )
    }

    /// The open extension popup (Record 148, M10 Rec 11): the
    /// loaded extension's last-rendered `NativeWidget` tree,
    /// mapped to real libcosmic widgets — text, buttons,
    /// sliders, toggles — in the same panel style as the
    /// bookmarks-bar popups. Widget events route back through
    /// `Message::ExtUiEvent` and re-render the tree; the Close
    /// button clears it. A popup is chrome, not a page: it
    /// never navigates, and it closes on navigation (the
    /// `NavigateTo` arm clears it — see below).
    fn extension_popup_overlay(&self) -> Option<Element<'_, Message>> {
        let (ext_id, tree) = self.open_extension_popup.as_ref()?;
        let name = self
            .ext_host
            .as_ref()
            .and_then(|host| host.manifest(ext_id))
            .map(|manifest| manifest.extension.name.clone())
            .unwrap_or_else(|| ext_id.clone());
        let items: Vec<Element<'_, Message>> = vec![
            widget::row([
                widget::text(name).size(14).width(Length::Fill).into(),
                widget::button::text("Close")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::ExtPopupClose)
                    .into(),
            ])
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            widget::divider::horizontal::default().into(),
            // UA Switcher dropdown is ~28 rows (toggles +
            // Default + Desktop/Mobile radios + current UA):
            // scroll the tree inside the window instead of
            // overflowing it, as Erin's reference menu does.
            cosmic::iced::widget::scrollable(
                crate::extensions::native_widget_element(tree, ext_id),
            )
            .height(Length::Fixed(
                (self.window_size.1 - BAR_POPUP_TOP - 96.0).clamp(240.0, 720.0),
            ))
            .into(),
        ];
        let panel = widget::column(items).spacing(8).padding(8);
        // Wider for the UA Switcher so profile labels and the
        // current-UA line stay readable; other popups keep
        // the bar popup width.
        let width = if ext_id == "ua-switcher" {
            340.0
        } else {
            BAR_POPUP_WIDTH
        };
        let boxed = widget::container(panel)
            .width(Length::Fixed(width))
            .style(panel_container_style);
        // Anchor under the invoking toolbar button at the nav
        // row's right end (Erin, 2026-12-19: "why on this
        // side?" — the panel used to hug the LEFT edge while
        // its button sits right of the address bar). Standard
        // browser behaviour: the popup's right edge aligns
        // with the button's right edge, clamped in-window.
        let left = extension_popup_left(self.window_size.0, width);
        Some(
            widget::column([
                cosmic::iced::widget::space()
                    .height(Length::Fixed(BAR_POPUP_TOP))
                    .into(),
                widget::row([
                    cosmic::iced::widget::space()
                        .width(Length::Fixed(left))
                        .into(),
                    boxed.into(),
                    cosmic::iced::widget::space().width(Length::Fill).into(),
                ])
                .into(),
            ])
            .into(),
        )
    }

    /// The new-folder dialog (bookmarks round, 2026-11-28): a
    /// small centered overlay asking for the folder name,
    /// prefilled "New folder". Save creates the folder at the
    /// bar's end; Cancel creates nothing.
    fn folder_dialog_overlay(&self) -> Option<Element<'_, Message>> {
        let dialog = self.folder_dialog.as_ref()?;
        let input = widget::text_input("Folder name", &dialog.name)
            .on_input(Message::FolderDialogNameChanged)
            .on_submit(|_| Message::FolderDialogSave)
            .padding(8);
        let buttons = widget::row([
            cosmic::iced::widget::space().width(Length::Fill).into(),
            widget::button::text("Cancel")
                .class(small_button_style(SmallButtonBase::Text, false))
                .on_press(Message::FolderDialogCancel)
                .into(),
            widget::button::text("Save")
                .class(small_button_style(SmallButtonBase::Suggested, false))
                .on_press(Message::FolderDialogSave)
                .into(),
        ])
        .spacing(8);
        let content = widget::column([
            widget::text("New folder").size(16).into(),
            input.into(),
            buttons.into(),
        ])
        .spacing(8)
        .padding(16);
        let boxed = widget::container(content)
            .width(Length::Fixed(FOLDER_DIALOG_WIDTH))
            .style(panel_container_style);
        Some(
            widget::container(
                widget::row([
                    cosmic::iced::widget::space().width(Length::Fill).into(),
                    boxed.into(),
                    cosmic::iced::widget::space().width(Length::Fill).into(),
                ])
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .into(),
        )
    }

    /// The vertical-mode content: the web view as the base layer,
    /// spanning the full width, with the floating tab columns
    /// layered on top of it (and the hover flyout above those).
    /// The header tab strip (record 131, replaces the bottom tab
    /// bar of record 110; Firefox-style round, record 142): one
    /// horizontal tab per open tab — favicon + site name — plus
    /// the "+" new-tab button. A frozen tab shows a ❄ before
    /// its name.
    ///
    /// Record 142 (Joel's five requirements): the strip NEVER
    /// shows a scrollbar (the scrollable uses a hidden
    /// scrollbar); tabs SHRINK as more open, from 176 px down
    /// to a 76 px minimum, and only when pinned at the minimum
    /// and still overflowing does the strip scroll; the title
    /// text FADES at its right edge instead of hard-clipping
    /// (see `tab_button`); SCROLL ARROWS ("‹" / "›") appear at
    /// the strip ends when it overflows, each disabled at its
    /// end; hovering a tab shows a PREVIEW popup (title + URL +
    /// thumbnail placeholder) under the strip (see
    /// `tab_preview_overlay`). The arrows take layout space
    /// only when the strip overflows at minimum width, and
    /// their presence is a pure function of tab count and strip
    /// width — never of scroll state — so they cannot flap.
    /// The strip is `Fill` width inside the header's center
    /// region (record 134): libcosmic's header bar wraps the
    /// center elements in a Fill-width container with
    /// `align_x(Center)`, so a `Shrink` strip sat centred with
    /// empty header on both sides — the bug Joel's screenshot
    /// showed. A Fill strip takes the whole center region, and
    /// the row inside stays `Shrink` (content-sized), so the
    /// tabs start at the left and grow right, like Firefox. The
    /// empty header to the right of the tabs is the drag space
    /// (Firefox lesson: the bar's empty areas drag the window,
    /// double-click there toggles maximise). The header bar
    /// itself owns the drag / double-click / window controls
    /// (libcosmic's `header_bar` wires `on_drag`,
    /// `on_double_click`, and the min/max/close buttons); the
    /// tab buttons and the "+" are interactive children, so they
    /// never start a drag. When the tabs fill the whole header
    /// there is no empty drag area left in the strip — the same
    /// known Firefox limit (its "Drag Space" checkbox exists for
    /// exactly this); the header's own start/end padding and the
    /// gap before the window controls still drag.
    fn header_tab_bar(&self) -> Element<'_, Message> {
        let count = self.tabs.len();
        let strip_width = tab_strip_width(self.window_size.0);
        let overflow = tab_strip_overflow(count, strip_width);
        let width = tab_width_for(count, strip_width);
        let mut children: Vec<Element<'_, Message>> = Vec::new();
        for (i, tab) in self.tabs.iter().enumerate() {
            children.push(self.tab_button(i, tab, width));
        }
        children.push(
            // Record 158: an icon button with the bundled plus
            // SVG, not a text "+": the text glyph rendered
            // dark on-box instead of white (see PLUS_ICON_SVG).
            widget::button::icon(bundled_icon(PLUS_ICON_SVG))
                .class(plus_button_style())
                .id(cosmic::iced::core::widget::Id::new("pluto-tab-plus"))
                .on_press(Message::NewTab)
                .width(Length::Fixed(TAB_BAR_BUTTON))
                .height(Length::Fixed(TAB_BAR_BUTTON))
                .into(),
        );
        let row = widget::row(children)
            .spacing(TAB_GAP)
            .width(Length::Shrink)
            .align_y(Alignment::Center);
        // Record 142: the scrollbar is hidden — NO SCROLLBAR
        // EVER — and the strip reports its viewport, so the
        // arrows and the preview anchor know the scroll offset.
        let scrolled = cosmic::iced::widget::scrollable(row)
            .id(cosmic::iced::core::widget::Id::new(TAB_STRIP_SCROLL_ID))
            .width(Length::Fill)
            .height(Length::Fixed(TAB_BAR_BUTTON))
            .direction(cosmic::iced::widget::scrollable::Direction::Horizontal(
                cosmic::iced::widget::scrollable::Scrollbar::hidden(),
            ))
            .on_scroll(Message::TabStripScrolled);
        if !overflow {
            return self.tab_strip_shell(scrolled.into());
        }
        // Record 142: scroll arrows at both ends, in-flow like
        // Firefox — each is a live button only while its
        // direction has room; at an end it renders without a
        // press (the theme's disabled look) instead of
        // vanishing, so the strip never re-lays-out as the
        // arrows enable/disable.
        let mut left = widget::button::text("‹")
            .class(accent_hover_button_style(SmallButtonBase::Text, false))
            .id(cosmic::iced::core::widget::Id::new("pluto-tab-scroll-left"))
            .width(Length::Fixed(TAB_BAR_BUTTON))
            .height(Length::Fixed(TAB_BAR_BUTTON));
        if self.tab_scroll_offset > 0.0 {
            left = left.on_press(Message::TabStripScrollLeft);
        }
        let mut right = widget::button::text("›")
            .class(accent_hover_button_style(SmallButtonBase::Text, false))
            .id(cosmic::iced::core::widget::Id::new("pluto-tab-scroll-right"))
            .width(Length::Fixed(TAB_BAR_BUTTON))
            .height(Length::Fixed(TAB_BAR_BUTTON));
        if self.tab_scroll_offset < self.tab_scroll_max {
            right = right.on_press(Message::TabStripScrollRight);
        }
        self.tab_strip_shell(
            widget::row([left.into(), scrolled.into(), right.into()])
                .spacing(TAB_GAP)
                .width(Length::Fill)
                .align_y(Alignment::Center)
                .into(),
        )
    }

    /// The strip's outer shell (tab-close garble fix,
    /// 2026-12-15): a keyed container whose identity is the
    /// exact set of open tab ids, painting the opaque header
    /// background across the whole strip.
    ///
    /// Why: record 158 keyed only the inner tab button and
    /// clamped the scroll, yet closing a bunch of tabs still
    /// left black chip-shaped remnants across the strip
    /// on-box (Erin, 2026-12-15). The row's children were
    /// ID-less `mouse_area`s, so iced reconciled the chips
    /// by position: chip container/canvas/favicon subtrees
    /// stayed with the slot while the named button state
    /// migrated with the tab, and the scrollable kept its
    /// state across the overflow/non-overflow shape change.
    /// Keying the shell by the tab-id set makes any open or
    /// close rebuild the strip subtree fresh — no stale
    /// chip state, layout, or scrollable content can survive
    /// into the next frame — and the opaque background
    /// guarantees the area a closed tab occupied is painted
    /// header colour, never left as a remnant. The scroll
    /// offset is restored by the `CloseTab` handler's
    /// scroll-to task, so a fresh scrollable does not lose
    /// the user's place in an overflowing strip.
    fn tab_strip_shell<'a>(&self, strip: Element<'a, Message>) -> Element<'a, Message> {
        // NOTE: iced's `Container` is transparent in the
        // widget tree (its `id()` returns the content's id
        // and `diff` delegates), so keying must go through
        // libcosmic's `id_container`, whose id the tree diff
        // actually honours. The plain container around it
        // only paints the opaque background.
        widget::container(cosmic::widget::id_container(
            strip,
            cosmic::iced::core::widget::Id::from(tab_strip_shell_id(
                self.tabs.iter().map(|tab| tab.id),
            )),
        ))
        .width(Length::Fill)
        .height(Length::Fixed(TAB_BAR_BUTTON))
        .style(|theme: &cosmic::Theme| cosmic::iced::widget::container::Style {
            background: Some(cosmic::iced::core::Background::Color(
                cosmic::iced::core::Color::from(
                    theme.cosmic().background(theme.transparent).base,
                ),
            )),
            ..Default::default()
        })
        .into()
    }

    /// One horizontal tab in the header strip: favicon, site name,
    /// and a close button, in the chip style (active = a plain
    /// blue outline, the 2px accent border in `tab_chip_style`,
    /// record 136 — the AddressGlow ring record 134 stacked under
    /// the chip was a mistake: Joel never meant the loading glow
    /// to move to the tabs). Clicking selects the tab; the ×
    /// closes it. While the tab is freezing, the loading glow
    /// sweeps its outline (fraction = the freeze progress) — the
    /// same ring as the address-bar glow, riding under the button
    /// the way the glow rides under the address bar. A fully
    /// frozen tab's whole chip is filled freeze blue (record
    /// 134), so it is unmistakable at a glance.
    /// (Record 131: the tab no longer plays a slide on select —
    /// the switch is instant.)
    ///
    /// Record 142: `width` is the shared tab width for this
    /// strip (see `tab_width_for`) — tabs shrink as more open
    /// instead of a fixed 176 px. The title is NOT ellipsized:
    /// the full title renders and clips at the title box's
    /// edge, where the fade overlay dissolves it — a hard "…"
    /// cut is exactly what Joel asked to replace. Hovering the
    /// chip shows the tab preview popup (`TabPreviewHover` /
    /// `TabPreviewLeave`); the mouse area reports enter/exit
    /// only, so clicks still reach the buttons inside it.
    fn tab_button<'a>(
        &'a self,
        index: usize,
        tab: &'a Tab,
        width: f32,
    ) -> Element<'a, Message> {
        let active = index == self.active_tab;
        let mut row_children: Vec<Element<'_, Message>> = vec![self.favicon_element(tab)];
        let mut markers = String::new();
        if tab.pinned { markers.push_str("📌 "); }
        if tab.muted { markers.push_str("🔇 "); }
        if tab.selected { markers.push_str("✓ "); }
        if let Some(g) = tab.group { markers.push_str(&format!("●{g} ")); }
        if tab.frozen { markers.push_str("❄ "); }
        let title = format!("{markers}{}", tab_label(tab));
        // Record 134: the title is scheme white, not the
        // inherited theme text colour — the chip sits on the dark
        // header bar, so the site name must read white. (Same
        // `Text::Color` pattern as the fallback letter in
        // `favicon_element`: `.color()` does not compile on the
        // pinned libcosmic — `Text::Custom` is a fn pointer, so
        // `From<StyleFn>` is unimplemented for `theme::Text`.)
        //
        // Record 142: the title area is a stack — the text, and
        // the fade canvas over its right edge. Both children
        // ride in full-height containers so the text stays
        // vertically centred in the 28 px chip (a bare text
        // child would sit at the stack's top). The fade's end
        // colour is the chip's own background, so it is
        // invisible over empty space and only shows where
        // glyphs run under it.
        // Record 158: the fade canvas computes its end colour
        // at draw time from the widget tree's theme (see
        // `TabTitleFade`) — no global-theme read here, so the
        // fade always lands on this chip's actual background.
        let theme = cosmic::theme::active();
        // Erin 2026-12-23: the title was wrapping to a second
        // line inside the 28 px chip instead of fading. iced
        // text defaults to Wrapping::Word, so a long title
        // newlined at the title box edge and the fade overlay
        // had nothing to dissolve. Single line, no wrap: the
        // glyphs run under the fade and clip at the box edge.
        // Erin 2026-12-23 photo: the always-on fade painted a
        // visible turquoise slab over the right ~40% of every
        // tab, even short titles ("yahoo.com", "New Tab").
        // Fade ONLY when the title actually overflows its area.
        let mut title_children: Vec<Element<'_, Message>> = vec![
            widget::container(
                widget::text(single_line_title(&title))
                    .class(cosmic::theme::Text::Color(crate::shell_theme::white(&theme)))
                    .wrapping(cosmic::iced::core::text::Wrapping::None)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .size(12),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(Alignment::Center)
            .clip(true)
            .into(),
        ];
        if tab_title_overflows(&title, width) {
            title_children.push(
                widget::container(
                    cosmic::iced::widget::canvas(TabTitleFade {
                        active,
                        frozen: tab.frozen,
                        chip_width: width,
                    })
                        .width(Length::Fixed(TAB_TITLE_FADE_WIDTH))
                        .height(Length::Fill),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::End)
                .into(),
            );
        }
        let title_area = cosmic::iced::widget::stack(title_children)
            .width(Length::Fill)
            .height(Length::Fill);
        row_children.push(title_area.into());
        row_children.push(
            widget::button::text("×")
                .class(accent_hover_button_style(SmallButtonBase::Text, false))
                .on_press(Message::CloseTab(index))
                .width(Length::Fixed(20.0))
                .height(Length::Fixed(20.0))
                .padding(0)
                .into(),
        );
        // The row must be Fill inside the fixed-width button:
        // a shrink row let a long (unwrapped) title push the
        // title area — and the fade canvas at its right edge —
        // past the chip, so visible glyphs hard-clipped at the
        // chip edge with no fade. Fill bounds the title area
        // between favicon and close ×, fade included.
        let button = widget::button::custom(
            widget::row(row_children)
                .spacing(TAB_GAP)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_y(Alignment::Center),
        )
        .padding([0, 6])
        .class(cosmic::theme::Button::Transparent)
        // Record 158: a stable widget id per tab, keyed by the
        // tab's own id — without it iced reconciles the strip
        // by position, so closing a tab shifts every later
        // chip into its neighbour's widget state and the
        // closed chip's rectangle lingered as a grey/black
        // ghost in the strip (Joel's screenshots). The whole
        // chip is keyed too (see the container below,
        // 2026-12-15): keying only this button left the chip
        // container/canvas/favicon subtrees positional.
        .id(cosmic::iced::core::widget::Id::from(format!(
            "pluto-tab-button-{}",
            tab.id
        )))
        .on_press(Message::SelectTab(index))
        .width(Length::Fixed(width))
        .height(Length::Fixed(TAB_BAR_BUTTON));
        let chip = widget::container(button)
            .style(move |theme| tab_chip_style(theme, active, tab.frozen));
        // Record 136: the only thing under the chip is the freeze
        // sweep (while the tab is freezing). The active tab wears
        // NO glow ring: record 134 stacked the AddressGlow
        // full-outline canvas under the chip, but Joel only ever
        // wanted a plain blue outline — that is the 2px accent
        // border in `tab_chip_style`, not a glow. The loading
        // glow stays on the address bar only. A fully frozen tab
        // needs no sweep — its whole chip is freeze blue (see
        // `tab_chip_style`) — so the sweep stops at progress 1.0.
        let mut underlays: Vec<
            cosmic::iced::Element<'_, Message, cosmic::Theme, cosmic::iced::Renderer>,
        > = Vec::new();
        if tab.frozen && tab.freeze_progress < 1.0 {
            underlays.push(
                cosmic::iced::widget::canvas(address_glow::AddressGlow {
                    fraction: tab.freeze_progress,
                    alpha: 1.0,
                    complete: false,
                    radius: SHELL_RADIUS,
                })
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            );
        }
        let element: Element<'_, Message> = if underlays.is_empty() {
            chip.into()
        } else {
            let mut stack = cosmic::iced::widget::stack(vec![chip.into()]);
            for underlay in underlays {
                stack = stack.push_under(underlay);
            }
            stack
                .width(Length::Fixed(width))
                .height(Length::Fixed(TAB_BAR_BUTTON))
                .into()
        };
        // Tab-close garble fix (2026-12-15): the row child
        // itself is keyed by tab id. `mouse_area` has no id
        // in this iced pin and plain `Container` ignores its
        // own id in tree diff, so libcosmic's `id_container`
        // wraps it — iced's row diff then matches the whole
        // chip subtree (container, canvas, favicon, close
        // button) to its tab, instead of leaving those
        // subtrees with the slot a closed tab vacated.
        cosmic::widget::id_container(
            cosmic::iced::widget::mouse_area(element)
                .on_enter(Message::TabPreviewHover(index))
                .on_exit(Message::TabPreviewLeave)
                .on_right_press(Message::TabContextMenu(index)),
            cosmic::iced::core::widget::Id::from(format!("pluto-tab-{}", tab.id)),
        )
        .into()
    }

    /// The find-in-page bar (Record 140, M10 Rec 6): a row
    /// directly below the nav / bookmarks bar, above the page.
    /// The input searches as the user types (Enter steps to the
    /// next match); the count reads "N of M", "No matches", or
    /// nothing before the first search. "Match case" and "Whole
    /// word" are text-button toggles in the menu's ✓ idiom (the
    /// bookmarks-bar checkbox pattern) — this iced pin has no
    /// proven checkbox widget in the shell. `None` when the bar
    /// is closed — the row takes no space at all.
    fn find_bar_row(&self) -> Option<Element<'_, Message>> {
        let bar = self.find_bar.as_ref()?;
        // The count belongs to `bar.tab_id`'s document — after a
        // tab switch it goes blank (the bar keeps its query) until
        // the new tab is searched; switching back shows the old
        // tab's count again, its matches still live worker-side.
        let count = if bar.tab_id == self.active().id {
            match (bar.total, bar.current) {
                (Some(0), _) => "No matches".to_string(),
                (Some(total), Some(current)) => format!("{} of {}", current + 1, total),
                (Some(total), None) => format!("{total} matches"),
                (None, _) => String::new(),
            }
        } else {
            String::new()
        };
        let case_label = if bar.case_sensitive {
            "Match case ✓"
        } else {
            "Match case"
        };
        let whole_label = if bar.whole_word {
            "Whole word ✓"
        } else {
            "Whole word"
        };
        Some(
            widget::row([
                widget::text_input("Find in page", &bar.query)
                    .id("find-input".into())
                    .on_input(Message::FindQueryChanged)
                    .on_submit(|_| Message::FindNext)
                    .style(small_text_input_style())
                    .width(Length::Fill)
                    .into(),
                widget::text(count).size(12).into(),
                widget::button::text("Previous")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::FindPrevious)
                    .into(),
                widget::button::text("Next")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::FindNext)
                    .into(),
                widget::button::text(case_label)
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::FindToggleCase)
                    .into(),
                widget::button::text(whole_label)
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::FindToggleWholeWord)
                    .into(),
                widget::button::text("×")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::CloseFind)
                    .into(),
            ])
            .spacing(8)
            .padding(8)
            .align_y(Alignment::Center)
            .into(),
        )
    }

    /// The frozen tab's cover (record 110): when the ACTIVE tab
    /// is frozen (or mid-freeze), a translucent frozen-blue fill
    /// covers the page area, with a "Frozen" label and the
    /// unfreeze key. The fill's alpha ramps with the freeze
    /// progress; the page underneath is never interactive while
    /// frozen (the fill sits on top of it). A tab with no freeze
    /// progress passes its content through untouched.
    fn frozen_overlay<'a>(&'a self, content: Element<'a, Message>) -> Element<'a, Message> {
        let active = self.active();
        if active.freeze_progress <= 0.0 {
            return content;
        }
        let alpha = frozen::frozen_fill_alpha(active.freeze_progress);
        let label = if active.frozen {
            "❄ Frozen — press Ctrl+Shift+F to unfreeze"
        } else {
            "❄ Freezing…"
        };
        let fill = widget::container(
            widget::text(label)
                .size(16)
                .class(cosmic::theme::Text::Color(shell_theme::white(
                    &cosmic::theme::active(),
                ))),
        )
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(move |_theme| frozen_fill_style(alpha))
        .width(Length::Fill)
        .height(Length::Fill);
        cosmic::iced::widget::stack(vec![content, fill.into()])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// Remove a bookmark and its custom favicon file, then
    /// persist (follow-up UI work, 2026-11-27): the list panel's
    /// Remove button and the dialog's Remove button share this,
    /// so a deleted bookmark never leaves an orphaned favicon
    /// file or a stale decoded icon behind.
    fn remove_bookmark(&mut self, url: &str) {
        if self.bookmarks.remove(url) {
            delete_bookmark_favicon(url);
            self.bookmark_favicons.remove(url);
            save_bookmarks(&mut self.bookmarks);
        }
    }

    /// Remove a folder and every bookmark inside it, with each
    /// bookmark's custom favicon file, then persist (bookmarks
    /// round, 2026-11-28). A folder's open dropdown closes too.
    fn remove_folder(&mut self, id: &str) {
        if let Some(folder) = self.bookmarks.folder(id) {
            for bookmark in &folder.bookmarks {
                delete_bookmark_favicon(&bookmark.url);
                self.bookmark_favicons.remove(&bookmark.url);
            }
        }
        if self.bookmarks.remove_folder(id) {
            if self.open_folder.as_deref() == Some(id) {
                self.open_folder = None;
            }
            save_bookmarks(&mut self.bookmarks);
        }
    }

    /// Close every bookmarks-bar popup (bookmarks round,
    /// 2026-11-28): the context menu, any open folder dropdown,
    /// and the new-folder dialog. Navigation, menu opens, panel
    /// opens, and dialog opens all close them — a popup never
    /// outlives the action that superseded it. The open
    /// extension popup (Record 148) closes here too: a popup
    /// is chrome for the page it was opened on, not a
    /// navigation survivor.
    fn close_bar_popups(&mut self) {
        self.bar_context_menu = None;
        self.open_folder = None;
        self.folder_dialog = None;
        self.open_extension_popup = None;
    }

    /// The active tab's site favicon as decoded pixels, if the
    /// site has one (the tab's resource table holds it as RGBA).
    fn active_site_favicon(&self) -> Option<pluto_paint::DecodedImage> {
        let tab = self.active();
        let favicon_id = tab.favicon_id?;
        // `Resource` has a single variant (`Image`), so this
        // destructure is irrefutable — no `else` needed.
        let pluto_paint::Resource::Image {
            width,
            height,
            rgba,
        } = tab.resources.resources.get(&favicon_id)?;
        Some(pluto_paint::DecodedImage {
            width: *width,
            height: *height,
            rgba: rgba.clone(),
        })
    }

    /// A decoded image as a fixed-size iced image element. The
    /// image is taken by value: the handle owns the pixels
    /// (`from_rgba` takes the bytes), so the element borrows
    /// nothing — a decoded site favicon, which only exists as a
    /// local, can be shown without lifetime gymnastics. A
    /// favicon is a few KiB, so the copy is negligible.
    fn decoded_image_element(
        image: pluto_paint::DecodedImage,
        size: f32,
    ) -> Element<'static, Message> {
        let handle = cosmic::iced::widget::image::Handle::from_rgba(
            image.width,
            image.height,
            image.rgba,
        );
        cosmic::iced::widget::image(handle)
            .width(Length::Fixed(size))
            .height(Length::Fixed(size))
            .into()
    }

    /// The bookmark dialog's favicon (follow-up UI work,
    /// 2026-11-27): the custom image picked in this dialog, else
    /// the bookmark's stored custom favicon, else the active
    /// tab's site favicon, else the host's initial letter. The
    /// caller wraps it in the clickable button. Looked up by the
    /// bookmark's original URL — the editable URL may differ
    /// from it while the dialog is open.
    fn dialog_favicon_element<'a>(
        &'a self,
        dialog: &'a BookmarkDialog,
    ) -> Element<'a, Message> {
        if let Some((decoded, _)) = &dialog.custom_favicon {
            return Self::decoded_image_element(decoded.clone(), 32.0);
        }
        if let Some(decoded) = self.bookmark_favicons.get(&dialog.original_url) {
            return Self::decoded_image_element(decoded.clone(), 32.0);
        }
        if let Some(site) = self.active_site_favicon() {
            return Self::decoded_image_element(site, 32.0);
        }
        widget::text(initial_letter(&dialog.original_url, &dialog.name).to_string())
            .size(20)
            .into()
    }

    /// The hamburger menu as a floating popup (follow-up UI work,
    /// 2026-11-27): an overlay layer above the whole shell, not
    /// an in-flow row — opening it moves nothing around it. The
    /// panel hangs below the nav bar (the top padding clears it);
    /// clicks outside the 260px panel fall through to the page,
    /// because the layer itself captures no pointer events —
    /// only the panel's buttons do.
    fn menu_overlay(&self) -> Element<'_, Message> {
        widget::container(self.menu_panel())
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(cosmic::iced::core::Padding {
                top: menu_overlay_top_offset(),
                right: 8.0,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    }

    /// The bookmark dialog as a floating popup (follow-up UI
    /// work, 2026-11-27): a centered overlay layer, like the
    /// menu — it hovers over the page without moving anything.
    /// The favicon is a button: clicking it opens the file
    /// chooser for a custom favicon image.
    /// Restyled like Firefox's "Add bookmark" dialog
    /// (bookmarks round, 2026-11-28): a star + title row, then
    /// labelled Name / URL / Tags / Keyword fields, helper text
    /// under Tags and Keyword, and Cancel + Save bottom-right
    /// (Save in the accent color). The name is selected on open
    /// (see `BookmarkDialogNameChanged`'s select-all task in
    /// `update`). The tags chevron lists every tag on every
    /// bookmark — clicking one toggles it into the tags field.
    fn bookmark_dialog_overlay<'a>(
        &'a self,
        dialog: &'a BookmarkDialog,
    ) -> Element<'a, Message> {
        let title_star: Element<'_, Message> =
            widget::icon(bundled_icon(STAR_ICON_SVG)).size(16).into();
        let favicon_button = widget::button::custom(self.dialog_favicon_element(dialog))
            .class(small_button_style(SmallButtonBase::Standard, false))
            .on_press(Message::BookmarkDialogPickFavicon);
        let name_input = widget::text_input("Name", &dialog.name)
            .id("bookmark-dialog-name".into())
            .on_input(Message::BookmarkDialogNameChanged)
            .on_submit(|_| Message::BookmarkDialogSave)
            .style(small_text_input_style())
            .width(Length::Fill);
        let url_input = widget::text_input("URL", &dialog.url)
            .on_input(Message::BookmarkDialogUrlChanged)
            .on_submit(|_| Message::BookmarkDialogSave)
            .style(small_text_input_style())
            .width(Length::Fill);
        let tags_input = widget::text_input("Separate tags with commas", &dialog.tags)
            .on_input(Message::BookmarkDialogTagsChanged)
            .on_submit(|_| Message::BookmarkDialogSave)
            .style(small_text_input_style())
            .width(Length::Fill);
        let tags_chevron = widget::button::text("▾")
            .class(small_button_style(SmallButtonBase::Text, false))
            .on_press(Message::BookmarkDialogToggleTags);
        let keyword_input = widget::text_input("Keyword", &dialog.keyword)
            .on_input(Message::BookmarkDialogKeywordChanged)
            .on_submit(|_| Message::BookmarkDialogSave)
            .style(small_text_input_style())
            .width(Length::Fill);
        let mut children: Vec<Element<'_, Message>> = vec![
            widget::row([
                title_star,
                widget::text(if dialog.editing {
                    "Edit bookmark"
                } else {
                    "Add bookmark"
                })
                .size(16)
                .into(),
            ])
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
            widget::text("Name").size(12).into(),
            widget::row([favicon_button.into(), name_input.into()])
                .spacing(8)
                .align_y(Alignment::Center)
                .into(),
            widget::text("URL").size(12).into(),
            url_input.into(),
            widget::text("Tags").size(12).into(),
            widget::row([tags_input.into(), tags_chevron.into()])
                .spacing(4)
                .align_y(Alignment::Center)
                .into(),
            widget::text("Use tags to organize and search for bookmarks from the address bar")
                .size(12)
                .into(),
            widget::text("Keyword").size(12).into(),
            keyword_input.into(),
            widget::text("Use a single keyword to open bookmarks directly from the address bar")
                .size(12)
                .into(),
        ];
        if dialog.show_tags {
            let mut tag_items: Vec<Element<'_, Message>> = Vec::new();
            for tag in self.bookmarks.all_tags() {
                let marked = if parse_tags(&dialog.tags).contains(&tag) {
                    format!("✓ {tag}")
                } else {
                    tag.clone()
                };
                tag_items.push(
                    widget::button::text(marked)
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::BookmarkDialogTagToggle(tag))
                        .width(Length::Fill)
                        .into(),
                );
            }
            if tag_items.is_empty() {
                tag_items.push(widget::text("No tags yet").size(12).into());
            }
            children.push(widget::column(tag_items).spacing(4).into());
        }
        if let Some(error) = &dialog.error {
            children.push(widget::text(error.clone()).size(12).into());
        }
        let mut buttons: Vec<Element<'_, Message>> = Vec::new();
        if dialog.editing {
            buttons.push(
                widget::button::text("Remove")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::BookmarkDialogRemove)
                    .into(),
            );
        }
        buttons.push(
            cosmic::iced::widget::space().width(Length::Fill).into(),
        );
        buttons.push(
            widget::button::text("Cancel")
                .class(small_button_style(SmallButtonBase::Text, false))
                .on_press(Message::BookmarkDialogCancel)
                .into(),
        );
        buttons.push(
            widget::button::text("Save")
                .class(small_button_style(SmallButtonBase::Suggested, false))
                .on_press(Message::BookmarkDialogSave)
                .into(),
        );
        children.push(widget::row(buttons).spacing(8).into());
        let panel = widget::column(children).spacing(8).padding(12);
        let boxed = widget::container(panel)
            .width(Length::Fixed(BOOKMARK_DIALOG_WIDTH))
            .style(panel_container_style);
        widget::container(boxed)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .into()
    }

    /// The download prompt dialog (Record 138, M10 Rec 4): the
    /// shell's rendering of a `DownloadPrompt` — filename (editable),
    /// origin, size, the "Keep" warning for ELF / script / archive
    /// payloads, and Save / Save As… / Cancel. The filename input
    /// submits to Save, like the bookmark dialog's fields. The Save
    /// button IS the explicit keep when one is needed (its label
    /// says so); Save As… opens the file picker for a location.
    /// Nothing is written until one of the two save buttons lands.
    fn download_dialog_overlay<'a>(
        &'a self,
        dialog: &'a DownloadDialog,
    ) -> Element<'a, Message> {
        let size_text = match dialog.prompt.size {
            Some(size) => format!("{size} bytes"),
            None => "unknown size".to_string(),
        };
        let filename_input = widget::text_input("Filename", &dialog.filename)
            .id("download-dialog-filename".into())
            .on_input(Message::DownloadDialogFilenameChanged)
            .on_submit(|_| Message::DownloadSave)
            .style(small_text_input_style())
            .width(Length::Fill);
        let mut children: Vec<Element<'_, Message>> = vec![
            widget::text("Download file").size(16).into(),
            widget::text("Filename").size(12).into(),
            filename_input.into(),
            widget::text(format!("From {} — {}", dialog.prompt.origin, dialog.url))
                .size(12)
                .into(),
            widget::text(format!("Size: {size_text}")).size(12).into(),
        ];
        if dialog.prompt.needs_keep_confirmation {
            children.push(
                widget::text(format!(
                    "This file can harm your computer (executable, script, or archive). Only keep it if you trust {}.",
                    dialog.prompt.origin
                ))
                .size(12)
                .into(),
            );
        }
        if let Some(error) = &dialog.error {
            children.push(widget::text(error.clone()).size(12).into());
        }
        let save_label = if dialog.prompt.needs_keep_confirmation {
            "Keep and save"
        } else {
            "Save"
        };
        let save_as_label = if dialog.prompt.needs_keep_confirmation {
            "Keep and save as…"
        } else {
            "Save as…"
        };
        children.push(
            widget::row([
                cosmic::iced::widget::space().width(Length::Fill).into(),
                widget::button::text("Cancel")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::DownloadCancel)
                    .into(),
                widget::button::text(save_as_label)
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::DownloadSaveAs)
                    .into(),
                widget::button::text(save_label)
                    .class(small_button_style(SmallButtonBase::Suggested, false))
                    .on_press(Message::DownloadSave)
                    .into(),
            ])
            .spacing(8)
            .into(),
        );
        let panel = widget::column(children).spacing(8).padding(12);
        let boxed = widget::container(panel)
            .width(Length::Fixed(BOOKMARK_DIALOG_WIDTH))
            .style(panel_container_style);
        widget::container(boxed)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .into()
    }

    /// Bright & Cool internal-page backdrop (mockup, Erin
    /// 2026-12-21): indigo depth, centered column, scrollable.
    /// With `wallpaper` (new-tab page, Erin 2026-12-24) her
    /// planet-heart wallpaper covers the whole page behind
    /// the column — the smaller planet hero stays on top of
    /// it. The gradient stays underneath as the fallback if
    /// the wallpaper ever fails to decode.
    fn internal_page<'a>(
        &self,
        children: Vec<Element<'a, Message>>,
        wallpaper: bool,
    ) -> Element<'a, Message> {
        let page = widget::column(children)
            .spacing(16)
            .width(Length::Fixed(820.0))
            .align_x(Alignment::Center);
        let scrolled = cosmic::iced::widget::scrollable(
            widget::container(page)
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .padding([48, 24]),
        )
        .width(Length::Fill)
        .height(Length::Fill);
        let content: Element<'a, Message> = match (wallpaper, bundled_newtab_wallpaper()) {
            (true, Some((handle, _, _))) => cosmic::iced::widget::stack(vec![
                cosmic::iced::widget::image(handle.clone())
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .content_fit(cosmic::iced::core::ContentFit::Cover)
                    .into(),
                scrolled.into(),
            ])
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
            _ => scrolled.into(),
        };
        widget::container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_theme: &cosmic::Theme| cosmic::iced::widget::container::Style {
                background: Some(internal_page_background()),
                ..Default::default()
            })
            .into()
    }

    /// New-tab/welcome hero: the Pluto planet-with-heart
    /// image (Erin, 2026-12-23). Original art drawn for
    /// Pluto (Erin picked the fresh image over the GPL
    /// wallpaper crop), MIT OR Apache-2.0 like the code.
    /// Falls back to the letter disc if decode ever fails.
    fn planet_hero(&self, size: f32) -> Element<'_, Message> {
        match bundled_pluto_heart() {
            Some(img) => {
                let handle = cosmic::iced::widget::image::Handle::from_rgba(
                    img.width, img.height, img.rgba.clone());
                cosmic::iced::widget::image(handle)
                    .width(Length::Fixed(size)).height(Length::Fixed(size)).into()
            }
            None => self.planet_disc(size, "P"),
        }
    }

    fn planet_disc(&self, size: f32, letter: &str) -> Element<'_, Message> {
        widget::container(
            widget::text(letter.to_string())
                .size(size * 0.42)
                .class(cosmic::theme::Text::Color(cosmic::iced::core::Color::WHITE)),
        )
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_theme: &cosmic::Theme| cosmic::iced::widget::container::Style {
            background: Some(cosmic::iced::core::Background::Color(
                shell_theme::indigo(),
            )),
            border: cosmic::iced::core::Border {
                radius: cosmic::iced::core::border::Radius::from(size / 2.0),
                width: 3.0,
                color: shell_theme::violet(),
            },
            ..Default::default()
        })
        .into()
    }

    fn shortcut_tile(&self, url: &str, title: &str) -> Element<'_, Message> {
        let disc: Element<'_, Message> = if let Some(img) = self.tile_favicons.get(url) {
            let handle = cosmic::iced::widget::image::Handle::from_rgba(
                img.width, img.height, img.rgba.clone());
            cosmic::iced::widget::image(handle)
                .width(Length::Fixed(44.0)).height(Length::Fixed(44.0)).into()
        } else {
            self.planet_disc(44.0, &initial_letter(url, title).to_string())
        };
        widget::column([
            widget::button::custom(
                widget::column([
                    disc,
                    widget::text(title.to_string()).size(13)
                        .class(cosmic::theme::Text::Color(cosmic::iced::core::Color::WHITE))
                        .into(),
                ]).spacing(6).align_x(Alignment::Center),
            )
            .class(small_button_style(SmallButtonBase::Standard, false))
            .width(Length::Fixed(118.0)).height(Length::Fixed(78.0))
            .on_press(Message::NavigateTo(url.to_string()))
            .into(),
            // Edit/Remove share the tile's 118px exactly —
            // default button padding overflowed it and clipped
            // "Remove" to "Remov" (Erin, 2026-12-23).
            widget::row([
                widget::button::text("Edit")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .padding([4, 2]).width(Length::FillPortion(1))
                    .on_press(Message::TileEdit(url.to_string())).into(),
                widget::button::text("Remove")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .padding([4, 2]).width(Length::FillPortion(1))
                    .on_press(Message::TileRemove(url.to_string())).into(),
            ]).spacing(2).width(Length::Fixed(118.0)).into(),
        ]).width(Length::Fixed(118.0)).height(Length::Fixed(104.0)).into()
    }

    /// The plus tile: same size, outline only.
    fn plus_tile(&self) -> Element<'_, Message> {
        widget::button::custom(
            widget::column([
                widget::text("+").size(40)
                    .class(cosmic::theme::Text::Color(shell_theme::violet())).into(),
                widget::text("Add").size(13)
                    .class(cosmic::theme::Text::Color(shell_theme::turquoise())).into(),
            ]).spacing(2).align_x(Alignment::Center),
        )
        .class(cosmic::theme::Button::Custom {
            active: Box::new(|_f, _t| cosmic::widget::button::Style {
                background: None,
                border_radius: cosmic::iced::core::border::Radius::from(16.0),
                border_width: 2.0, border_color: shell_theme::violet(),
                ..Default::default()
            }),
            hovered: Box::new(|_f, _t| cosmic::widget::button::Style {
                background: Some(cosmic::iced::core::Background::Color(shell_theme::indigo())),
                border_radius: cosmic::iced::core::border::Radius::from(16.0),
                border_width: 2.0, border_color: shell_theme::turquoise(),
                ..Default::default()
            }),
            pressed: Box::new(|_f, _t| cosmic::widget::button::Style {
                background: Some(cosmic::iced::core::Background::Color(shell_theme::indigo())),
                border_radius: cosmic::iced::core::border::Radius::from(16.0),
                border_width: 2.0, border_color: shell_theme::violet(),
                ..Default::default()
            }),
            disabled: Box::new(|_t| cosmic::widget::button::Style::default()),
        })
        .width(Length::Fixed(118.0)).height(Length::Fixed(104.0))
        .on_press(Message::TileAdd)
        .into()
    }

    fn tile_editor_form<'a>(&self, editor: &'a TileEditor) -> Element<'a, Message> {
        let mut children: Vec<Element<'_, Message>> = vec![
            widget::text(if editor.original.is_some() { "Edit tile" } else { "Add tile" })
                .size(18)
                .class(cosmic::theme::Text::Color(shell_theme::turquoise())).into(),
            widget::text_input("Name (optional)", &editor.title)
                .on_input(Message::TileEditorTitleChanged)
                .on_submit(|_| Message::TileEditorSave)
                .style(small_text_input_style()).width(Length::Fill).into(),
            widget::text_input("Address, e.g. google.com", &editor.url)
                .id("tile-editor-url".into())
                .on_input(Message::TileEditorUrlChanged)
                .on_submit(|_| Message::TileEditorSave)
                .style(small_text_input_style()).width(Length::Fill).into(),
            widget::row([
                widget::button::text("Save")
                    .class(small_button_style(SmallButtonBase::Suggested, false))
                    .on_press(Message::TileEditorSave).into(),
                widget::button::text("Cancel")
                    .class(small_button_style(SmallButtonBase::Standard, false))
                    .on_press(Message::TileEditorCancel).into(),
            ]).spacing(8).into(),
        ];
        if let Some(error) = &editor.error {
            children.push(widget::text(error.clone()).size(13)
                .class(cosmic::theme::Text::Color(cosmic::iced::core::Color::from_rgb8(0xff, 0x6b, 0x6b)))
                .into());
        }
        widget::container(widget::column(children).spacing(10).width(Length::Fixed(420.0)))
            .padding(16).into()
    }

    /// The mockup new-tab page: planet, gradient-name heading
    /// (violet in shell widgets), tagline, search pill, tiles.
    fn new_tab_page(&self) -> Element<'_, Message> {
        let active = self.active();
        let search = widget::row([
            widget::text_input("Search or enter address", &active.newtab_query)
                .id("newtab-search".into())
                .on_input(Message::NewTabSearchChanged)
                .on_submit(|_| Message::NewTabSearchSubmit)
                .style(small_text_input_style())
                .width(Length::Fill)
                .into(),
            widget::button::text("Go")
                .class(small_button_style(SmallButtonBase::Suggested, false))
                .on_press(Message::NewTabSearchSubmit)
                .into(),
        ])
        .spacing(8)
        .width(Length::Fixed(580.0))
        .align_y(Alignment::Center);
        self.internal_page(vec![
            self.planet_hero(150.0),
            widget::text("Pluto")
                .size(56)
                .class(cosmic::theme::Text::Color(shell_theme::violet()))
                .into(),
            widget::text("bright & cool · from scratch")
                .size(14)
                .class(cosmic::theme::Text::Color(shell_theme::turquoise()))
                .into(),
            search.into(),
            {
                // Top 5 (user tiles + most visited) + plus tile = 6.
                let mut tiles: Vec<Element<'_, Message>> = self.display_tiles()
                    .iter().map(|(title, url)| self.shortcut_tile(url, title)).collect();
                tiles.push(self.plus_tile());
                widget::row(tiles).spacing(14).into()
            },
            match &self.tile_editor {
                Some(editor) => self.tile_editor_form(editor),
                None => widget::text("").into(),
            },
        ], true)
    }

    fn welcome_card(
        &self,
        url: &str,
        title: &str,
        body: &str,
        host: &str,
    ) -> Element<'_, Message> {
        widget::button::custom(
            widget::column([
                widget::text(title.to_string())
                    .size(16)
                    .class(cosmic::theme::Text::Color(shell_theme::turquoise()))
                    .into(),
                widget::text(body.to_string())
                    .size(13)
                    .class(cosmic::theme::Text::Color(cosmic::iced::core::Color::WHITE))
                    .into(),
                widget::text(host.to_string())
                    .size(12)
                    .class(cosmic::theme::Text::Color(shell_theme::violet()))
                    .into(),
            ])
            .spacing(8),
        )
        .class(small_button_style(SmallButtonBase::Standard, false))
        .width(Length::Fixed(190.0))
        .height(Length::Fixed(150.0))
        .on_press(Message::NavigateTo(url.to_string()))
        .into()
    }

    /// The mockup welcome page, first launch after install.
    fn welcome_page(&self) -> Element<'_, Message> {
        self.internal_page(vec![
            self.planet_hero(140.0),
            widget::text("PLUTO BROWSER")
                .size(13)
                .class(cosmic::theme::Text::Color(shell_theme::turquoise()))
                .into(),
            widget::text("The web, bright & cool.")
                .size(44)
                .class(cosmic::theme::Text::Color(cosmic::iced::core::Color::WHITE))
                .into(),
            widget::text(
                "Pluto is a from-scratch browser written in Rust — its own layout, \
                 its own paint, its own JavaScript engine. No borrowed engine \
                 underneath, just Pluto all the way down.",
            )
            .size(16)
            .class(cosmic::theme::Text::Color(cosmic::iced::core::Color::WHITE))
            .into(),
            widget::row([
                widget::button::text("Read about Pluto")
                    .class(small_button_style(SmallButtonBase::Suggested, false))
                    .on_press(Message::NavigateTo(
                        "https://en.wikipedia.org/wiki/Pluto".to_string(),
                    ))
                    .into(),
                widget::button::text("Visit example.com")
                    .class(small_button_style(SmallButtonBase::Standard, false))
                    .on_press(Message::NavigateTo("https://example.com/".to_string()))
                    .into(),
            ])
            .spacing(12)
            .into(),
            widget::text("Take it for a spin")
                .size(24)
                .class(cosmic::theme::Text::Color(shell_theme::violet()))
                .into(),
            widget::row([
                self.welcome_card(
                    "https://en.wikipedia.org/wiki/Pluto",
                    "Pluto, the dwarf planet",
                    "A heart-shaped glacier, five moons, and a very good name.",
                    "en.wikipedia.org",
                ),
                self.welcome_card(
                    "https://example.com/",
                    "Example Domain",
                    "The most famous placeholder on the internet, rendered by Pluto.",
                    "example.com",
                ),
                self.welcome_card(
                    "https://github.com/Erinsahootie/tok-lang",
                    "Tok",
                    "The token-lean language Pluto's engine is learning to speak.",
                    "github.com",
                ),
                self.welcome_card(
                    "http://neverssl.com/",
                    "Plain HTTP, too",
                    "Not everything is HTTPS yet. Pluto still opens it.",
                    "neverssl.com",
                ),
            ])
            .spacing(14)
            .into(),
            widget::text("about:welcome · rendered from scratch, painted on the GPU")
                .size(12)
                .class(cosmic::theme::Text::Color(shell_theme::turquoise()))
                .into(),
        ], false)
    }

    /// The Settings page (settings-as-a-tab-page, 2026-11-29):
    /// the same controls the floating dialog had, laid out as a
    /// full page in the settings tab — a centered 640px column
    /// in a scrollable, so a short window still reaches every
    /// control. Every control applies and persists at once when
    /// it changes; there is no Save and no Close — the tab
    /// closes like any tab. The homepage is the exception: it
    /// validates as it is typed, and an invalid draft shows an
    /// error and saves nothing (closing the tab discards it).
    /// There is no VPN section — there is no VPN yet (that is
    /// M11), and a settings page for a VPN that does not exist
    /// would be a dead control.
    fn settings_page<'a>(&'a self, draft: &'a SettingsDraft) -> Element<'a, Message> {
        // One option button: a ✓ when it is the current value.
        let option = |label: String, selected: bool, message: Message| {
            widget::button::text(label)
                .class(small_button_style(SmallButtonBase::Text, selected))
                .on_press(message)
                .into()
        };
        let mut theme_buttons: Vec<Element<'_, Message>> = Vec::new();
        for theme in ThemePref::all() {
            let label = if theme == self.theme_pref {
                format!("{} ✓", theme.label())
            } else {
                theme.label().to_string()
            };
            theme_buttons.push(option(
                label,
                theme == self.theme_pref,
                Message::SettingsThemeChanged(theme),
            ));
        }
        let mut provider_buttons: Vec<Element<'_, Message>> = Vec::new();
        for provider in page::SearchProvider::all() {
            let label = if provider == self.search_provider {
                format!("{} ✓", provider.label())
            } else {
                provider.label().to_string()
            };
            provider_buttons.push(option(
                label,
                provider == self.search_provider,
                Message::SettingsSearchProviderChanged(provider),
            ));
        }
        // Record 174: User-Agent mode buttons, same idiom.
        let mut ua_buttons: Vec<Element<'_, Message>> = Vec::new();
        for (mode, label) in [
            (pluto_net::UserAgentMode::Pluto, "Pluto"),
            (pluto_net::UserAgentMode::Chrome, "Chrome"),
            (pluto_net::UserAgentMode::Firefox, "Firefox"),
        ] {
            let selected = self.user_agent == mode.key();
            ua_buttons.push(option(
                if selected {
                    format!("{label} \u{2713}")
                } else {
                    label.to_string()
                },
                selected,
                Message::SettingsUserAgentChanged(mode),
            ));
        }
        let site_host = self.current_site_host();
        let site_ua_label = match &site_host {
            Some(host) => {
                let overrides = pluto_net::parse_ua_overrides(&self.user_agent_overrides);
                match overrides.get(host) {
                    Some(profile) => format!("{host}: {} (tap to change)", profile.label()),
                    None => format!("{host}: default (tap to change)"),
                }
            }
            None => "No web site open".to_string(),
        };
        let bar_label = if self.show_bookmarks_bar {
            "Bookmarks bar ✓"
        } else {
            "Bookmarks bar"
        };
        // Record 143: the reverse-scrolling toggle, in the
        // settings page's ✓ idiom like the bookmarks bar.
        let scroll_label = if self.reverse_scrolling {
            "Reverse scrolling ✓"
        } else {
            "Reverse scrolling"
        };
        // Record 149: the HTTPS-only toggle, same ✓ idiom.
        // Off by default (Joel, 2026-12-10, reversing the M5
        // default-on): plain http:// loads over HTTP.
        let https_only = self
            .broker
            .loader()
            .https_only()
            .lock()
            .unwrap()
            .enabled;
        let https_label = if https_only {
            "HTTPS-only ✓"
        } else {
            "HTTPS-only"
        };
        let mut children: Vec<Element<'_, Message>> = vec![
            widget::text("Settings").size(20).into(),
            widget::text("Theme").size(12).into(),
            widget::row(theme_buttons).spacing(8).into(),
            widget::text("Default homepage").size(12).into(),
            widget::text_input(page::DEFAULT_URL, &draft.homepage_draft)
                .id("settings-homepage".into())
                .on_input(Message::SettingsHomepageChanged)
                .style(small_text_input_style())
                .width(Length::Fill)
                .into(),
            widget::text(
                "The page Pluto opens at startup and for an empty address bar. Default is the new-tab page (about:newtab).",
            )
            .size(12)
            .into(),
            widget::text("Default search provider").size(12).into(),
            widget::row(provider_buttons).spacing(8).into(),
            widget::text("Bookmarks bar").size(12).into(),
            option(
                bar_label.to_string(),
                self.show_bookmarks_bar,
                Message::ToggleBookmarksBar,
            ),
            widget::text("Scrolling").size(12).into(),
            option(
                scroll_label.to_string(),
                self.reverse_scrolling,
                Message::ToggleReverseScrolling,
            ),
            widget::text(
                "Wheel up scrolls down, like a touchscreen. Applies immediately, to pages and nested containers; horizontal scrolling and zoom are unaffected.",
            )
            .size(12)
            .into(),
            widget::text("Security").size(12).into(),
            option(
                https_label.to_string(),
                https_only,
                Message::ToggleHttpsOnly,
            ),
            widget::text(
                "When on, every http:// address is rewritten to https:// before loading. Off by default: http:// loads over plain HTTP. HSTS sites still upgrade — that is the site's own instruction, not this setting. Applies immediately.",
            )
            .size(12)
            .into(),
            widget::text("JavaScript").size(12).into(),
            option(
                if self.javascript {
                    "JavaScript ✓".to_string()
                } else {
                    "JavaScript".to_string()
                },
                self.javascript,
                Message::ToggleJavaScript,
            ),
            widget::text("User agent").size(12).into(),
            widget::row(ua_buttons).spacing(8).into(),
            option(site_ua_label, false, Message::CycleSiteUserAgent),
            widget::text(
                "Some sites serve different pages by user agent. Pluto is the honest default (Google still gets a Chrome string, record 95); Chrome/Firefox apply everywhere, and the per-site row overrides one host. The wire switches immediately; open tabs keep their navigator.userAgent until reopened, new tabs match.",
            )
            .size(12)
            .into(),
            widget::text(
                "Off is the no-JS static mode: new tabs parse, style, and paint without a JavaScript engine — scripts never run or load, <noscript> content shows, links and scrolling still work. Applies to new tabs; open tabs keep their mode.",
            )
            .size(12)
            .into(),
        ];
        if let Some(error) = &draft.homepage_error {
            children.push(widget::text(error.clone()).size(12).into());
        }
        // A page, not a dialog: a centered 640px column in a
        // scrollable — no Close button, the tab itself closes.
        let page = widget::column(children).spacing(12).width(Length::Fixed(640.0));
        let scrolled = cosmic::iced::widget::scrollable(
            widget::container(page)
                .width(Length::Fill)
                .align_x(Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fill);
        let page_el: Element<'_, Message> = widget::container(scrolled)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(24)
            .into();
        page_el
    }

    /// The DevTools panel (Stage 17, M9 stages 1–2, extended in
    /// Stage 18, M9 stage 3): a floating overlay like the
    /// bookmark dialog — a centered panel over the page, in the
    /// `view()` stack layers. A tab strip at the top switches
    /// between the Elements inspector and the Console; the
    /// console tab renders exactly as in stages 1–2 (the
    /// ACTIVE tab's console lines and the REPL input). The
    /// Elements view shows the active tab's lazily loaded DOM
    /// tree on the left and the selected node's details on the
    /// right. Page output is rendered as untrusted plain text
    /// (the text widget — never markup, never evaluated): a
    /// page that logs `<script>…</script>` cannot inject into
    /// the panel. Lines with an empty level are the REPL's own
    /// echo (`> source`) and result lines, rendered as-is; real
    /// console lines render as `level: message` (an error's
    /// formatted stack is inside its message, so it wraps over
    /// several visual lines). The log area is a fixed-height
    /// scrollable, so a chatty page never grows the panel.
    fn devtools_panel_overlay<'a>(
        &'a self,
        panel: &'a DevToolsPanel,
    ) -> Element<'a, Message> {
        let header = widget::row([
            widget::button::text("Elements")
                .class(small_button_style(
                    SmallButtonBase::Text,
                    panel.view == DevToolsView::Elements,
                ))
                .on_press(Message::DevToolsView(DevToolsView::Elements))
                .into(),
            widget::button::text("Console")
                .class(small_button_style(
                    SmallButtonBase::Text,
                    panel.view == DevToolsView::Console,
                ))
                .on_press(Message::DevToolsView(DevToolsView::Console))
                .into(),
            widget::button::text("Network")
                .class(small_button_style(
                    SmallButtonBase::Text,
                    panel.view == DevToolsView::Network,
                ))
                .on_press(Message::DevToolsView(DevToolsView::Network))
                .into(),
            widget::button::text("Terminal")
                .class(small_button_style(
                    SmallButtonBase::Text,
                    panel.view == DevToolsView::Terminal,
                ))
                .on_press(Message::DevToolsView(DevToolsView::Terminal))
                .into(),
            cosmic::iced::widget::space().width(Length::Fill).into(),
            widget::button::text("Close")
                .class(small_button_style(SmallButtonBase::Text, false))
                .on_press(Message::CloseDevTools)
                .into(),
        ])
        .spacing(8);
        // Stage 21 (M9 stage 6): the Guake-style dropdown — exactly
        // as wide as the address bar, dropped from the window's
        // top, at `height_frac` of the window height times the
        // slide progress. Below the minimum height the panel is a
        // bare translucent strip (the header alone would overflow
        // it); the body's rows tier in as the slide grows — see
        // the view fns.
        let (addr_left, addr_width) = address_bar_geometry(self.window_size.0);
        let panel_h = self.window_size.1 * panel.height_frac * panel.slide_progress;
        let body_h = (panel_h - DEVTOOLS_PANEL_CHROME).max(0.0);
        let boxed = if panel_h < DEVTOOLS_PANEL_MIN_HEIGHT {
            widget::container(cosmic::iced::widget::space())
                .width(Length::Fixed(addr_width))
                .height(Length::Fixed(panel_h))
                .style(devtools_panel_style)
        } else {
            let body: Element<'_, Message> = match panel.view {
                DevToolsView::Console => self.devtools_console_view(panel, body_h),
                DevToolsView::Elements => self.devtools_elements_view(panel, body_h),
                DevToolsView::Network => self.devtools_network_view(panel, body_h),
                DevToolsView::Terminal => self.devtools_terminal_view(panel, body_h),
            };
            let children: Vec<Element<'_, Message>> = vec![
                header.into(),
                widget::container(body)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .into(),
                self.devtools_resize_handle(),
            ];
            widget::container(widget::column(children).spacing(8).padding(12))
                .width(Length::Fixed(addr_width))
                .height(Length::Fixed(panel_h))
                .style(devtools_panel_style)
        };
        widget::container(boxed)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(cosmic::iced::core::Padding {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: addr_left,
            })
            .align_x(Alignment::Start)
            .align_y(Alignment::Start)
            .into()
    }

    /// The DevTools panel's bottom-edge resize handle (Stage 21,
    /// M9 stage 6): a 6px grip strip — press starts the drag,
    /// release ends it (a release off the handle ends it via the
    /// pointer listener instead — see `DevToolsPointerReleased`).
    fn devtools_resize_handle<'a>(&'a self) -> Element<'a, Message> {
        let grip = widget::container(cosmic::iced::widget::space())
            .width(Length::Fill)
            .height(Length::Fixed(6.0))
            .style(devtools_resize_handle_style);
        cosmic::iced::widget::mouse_area(grip)
            .on_press(Message::DevToolsResizeStart)
            .on_release(Message::DevToolsResizeEnd)
            .into()
    }

    /// The DevTools Console tab (Stage 17, M9 stages 1–2): the
    /// ACTIVE tab's console lines and the REPL input, exactly
    /// as the whole panel rendered before the Stage 18 tab
    /// strip. Stage 21 (M9 stage 6): the log's height flexes
    /// with the dropdown — the input row and the hint tier in as
    /// the slide grows — and JS exceptions render as structured
    /// stack-frame rows (see `console_line_rows`).
    fn devtools_console_view<'a>(
        &'a self,
        panel: &'a DevToolsPanel,
        body_h: f32,
    ) -> Element<'a, Message> {
        let tab = self.active();
        let show_input = body_h >= 44.0;
        let show_hint = body_h >= 68.0;
        let log_h = (body_h
            - if show_input { 44.0 } else { 0.0 }
            - if show_hint { 24.0 } else { 0.0 })
        .max(0.0);
        let mut line_elements: Vec<Element<'_, Message>> = Vec::new();
        if tab.console_lines.is_empty() {
            line_elements.push(
                widget::text("No console output yet — console.log from this page will appear here.")
                    .size(12)
                    .into(),
            );
        }
        for (level, message) in &tab.console_lines {
            line_elements.extend(console_line_rows(level, message));
        }
        let log = cosmic::iced::widget::scrollable(
            widget::column(line_elements).spacing(2).width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(log_h))
        .direction(cosmic::iced::widget::scrollable::Direction::Vertical(
            Default::default(),
        ));
        let mut children: Vec<Element<'_, Message>> = vec![log.into()];
        if show_input {
            children.push(
                widget::row([
                    widget::text_input("Evaluate in this page…", &panel.repl_input)
                        .id("devtools-repl".into())
                        .on_input(Message::DevToolsInputChanged)
                        .on_submit(|_| Message::DevToolsSubmit)
                        .style(small_text_input_style())
                        .width(Length::Fill)
                        .into(),
                    widget::button::text("Run")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::DevToolsSubmit)
                        .into(),
                ])
                .spacing(8)
                .into(),
            );
        }
        if show_hint {
            children.push(
                widget::text("Runs with page privileges, like a script the page itself ran.")
                    .size(12)
                    .into(),
            );
        }
        widget::column(children).spacing(8).into()
    }

    /// The DevTools Terminal tab (Stage 21, M9 stage 6): the
    /// browser-command terminal — an output log, an input, and a
    /// hint. The log is the terminal's own buffer (see
    /// `DevToolsPanel::terminal_lines`); the tab's console lines
    /// are untouched. `help` lists the commands; `js` evaluates
    /// in the page (the result appears in the Console tab).
    fn devtools_terminal_view<'a>(
        &'a self,
        panel: &'a DevToolsPanel,
        body_h: f32,
    ) -> Element<'a, Message> {
        let show_input = body_h >= 44.0;
        let show_hint = body_h >= 68.0;
        let log_h = (body_h
            - if show_input { 44.0 } else { 0.0 }
            - if show_hint { 24.0 } else { 0.0 })
        .max(0.0);
        let mut line_elements: Vec<Element<'_, Message>> = Vec::new();
        if panel.terminal_lines.is_empty() {
            line_elements.push(
                widget::text("Terminal — browser commands. Type `help` to list them.")
                    .size(12)
                    .into(),
            );
        }
        for line in &panel.terminal_lines {
            line_elements.push(widget::text(line.clone()).size(12).into());
        }
        let log = cosmic::iced::widget::scrollable(
            widget::column(line_elements).spacing(2).width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(log_h))
        .direction(cosmic::iced::widget::scrollable::Direction::Vertical(
            Default::default(),
        ));
        let mut children: Vec<Element<'_, Message>> = vec![log.into()];
        if show_input {
            children.push(
                widget::row([
                    widget::text_input("pluto> type a command…", &panel.terminal_input)
                        .id("devtools-terminal".into())
                        .on_input(Message::TerminalInputChanged)
                        .on_submit(|_| Message::TerminalSubmit)
                        .style(small_text_input_style())
                        .width(Length::Fill)
                        .into(),
                    widget::button::text("Run")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::TerminalSubmit)
                        .into(),
                    widget::button::text("Clear")
                        .class(small_button_style(SmallButtonBase::Text, false))
                        .on_press(Message::TerminalClear)
                        .into(),
                ])
                .spacing(8)
                .into(),
            );
        }
        if show_hint {
            children.push(
                widget::text(
                    "`help` lists the commands. `js` runs in the page — its result appears in the Console tab.",
                )
                .size(12)
                .into(),
            );
        }
        widget::column(children).spacing(8).into()
    }

    /// The DevTools Network tab (Stage 20, M9 stage 5): the
    /// ACTIVE tab's network waterfall, read from the broker's
    /// per-tab log — method, status, truncated URL, bytes,
    /// total, and a timing bar (waiting → body) per row.
    /// Clicking a row selects it and shows its detail below
    /// (full URL, timing breakdown, sanitised headers). Page
    /// output is untrusted plain text, as in the console: URLs
    /// and header values render as text, never markup. The list
    /// clears on navigation (the clear rides the tab's Document
    /// ask) and caps at 200 rows (oldest evicted) — both
    /// interim choices, Joel's calls.
    fn devtools_network_view<'a>(
        &'a self,
        panel: &'a DevToolsPanel,
        body_h: f32,
    ) -> Element<'a, Message> {
        let tab_id = self.active().id;
        let records = self.broker.network_records(tab_id);
        let mut row_elements: Vec<Element<'_, Message>> = Vec::new();
        if records.is_empty() {
            row_elements.push(
                widget::text(
                    "No network requests yet — load a page and its requests will appear here.",
                )
                .size(12)
                .into(),
            );
        }
        // The bar scale: earliest start to latest end across
        // the rows shown (in-flight rows end "now"). The span
        // is floored at 1 ms so a single just-started row still
        // draws a bar instead of dividing by zero.
        let earliest = records.iter().map(|r| r.started).min();
        let latest = records.iter().map(|r| r.started + r.total()).max();
        let span_ms = match (earliest, latest) {
            (Some(first), Some(last)) => {
                (last.duration_since(first).as_secs_f64() * 1000.0).max(1.0)
            }
            _ => 1.0,
        };
        let earliest = earliest.unwrap_or_else(std::time::Instant::now);
        for record in &records {
            let summary = network_row_summary(record);
            let selected = panel.network_selected == Some((tab_id, record.request_id));
            let row_button = widget::button::text(summary)
                .class(small_button_style(SmallButtonBase::Text, selected))
                .on_press(Message::DevToolsNetworkSelect(record.request_id));
            // The timing bar: waiting (start → TTFB, solid
            // accent) then body (TTFB → end, accent at 45%).
            // A request with no headers yet is all waiting.
            let offset_ms = record.started.duration_since(earliest).as_secs_f64() * 1000.0;
            let total_ms = record.total().as_secs_f64() * 1000.0;
            let (wait_ms, body_ms) = match record.ttfb {
                Some(ttfb) => (
                    ttfb.as_secs_f64() * 1000.0,
                    total_ms - ttfb.as_secs_f64() * 1000.0,
                ),
                None => (total_ms, 0.0),
            };
            let offset_w = (offset_ms / span_ms * NETWORK_BAR_WIDTH as f64) as f32;
            let wait_w = ((wait_ms / span_ms * NETWORK_BAR_WIDTH as f64) as f32).max(2.0);
            let body_w = if body_ms > 0.0 {
                ((body_ms / span_ms * NETWORK_BAR_WIDTH as f64) as f32).max(2.0)
            } else {
                0.0
            };
            let bar = widget::row([
                cosmic::iced::widget::space()
                    .width(Length::Fixed(offset_w))
                    .into(),
                widget::container(cosmic::iced::widget::space())
                    .width(Length::Fixed(wait_w))
                    .height(Length::Fixed(8.0))
                    .style(waterfall_wait_style)
                    .into(),
                widget::container(cosmic::iced::widget::space())
                    .width(Length::Fixed(body_w))
                    .height(Length::Fixed(8.0))
                    .style(waterfall_body_style)
                    .into(),
            ])
            .height(Length::Fixed(8.0));
            row_elements.push(
                widget::column(vec![row_button.into(), bar.into()])
                    .spacing(2)
                    .into(),
            );
        }
        // Stage 21: the list flexes with the dropdown — the
        // detail shows only when there is room for it below the
        // list.
        let selected_record =
            selected_network_record(&records, panel.network_selected, tab_id);
        let show_detail = body_h >= 300.0 && selected_record.is_some();
        let list_h = (body_h
            - if show_detail {
                DEVTOOLS_NETWORK_DETAIL_HEIGHT + 8.0
            } else {
                0.0
            })
        .max(0.0);
        let list = cosmic::iced::widget::scrollable(
            widget::column(row_elements).spacing(4).width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(list_h))
        .direction(cosmic::iced::widget::scrollable::Direction::Vertical(
            Default::default(),
        ));
        let mut children: Vec<Element<'_, Message>> = vec![list.into()];
        // The selected row's detail (Stage 20): full URL,
        // timing breakdown, sanitised headers. The selection
        // holds (tab, request) — a switch to another tab hides
        // the detail instead of showing the wrong tab's row,
        // and a selection whose row was evicted or cleared
        // falls back to the hint. Stage 21: the detail renders
        // only when the panel is tall enough for it (see
        // `show_detail` above) — otherwise the list takes the
        // whole body.
        if let Some(record) = show_detail.then_some(selected_record).flatten() {
            let mut detail: Vec<Element<'_, Message>> = Vec::new();
            detail.push(widget::text(record.url.clone()).size(12).into());
            let mut meta = format!(
                "{} · {}",
                record.method,
                destination_label(record.destination)
            );
            if let Some(final_url) = &record.final_url
                && final_url != &record.url
            {
                meta.push_str(&format!(" · final: {final_url}"));
            }
            detail.push(widget::text(meta).size(12).into());
            let status_line = match &record.outcome {
                crate::broker::NetworkOutcome::Done => format!(
                    "Status {} · {} received{}",
                    record
                        .status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "—".into()),
                    fmt_bytes(record.bytes_received),
                    record
                        .content_length
                        .map(|total| format!(" of {}", fmt_bytes(total)))
                        .unwrap_or_default(),
                ),
                crate::broker::NetworkOutcome::InFlight => format!(
                    "In flight · {} received so far",
                    fmt_bytes(record.bytes_received)
                ),
                crate::broker::NetworkOutcome::Error { code, reason } => {
                    format!("Failed: {code}: {reason}")
                }
                crate::broker::NetworkOutcome::Cancelled { reason } => {
                    format!("Cancelled: {reason}")
                }
            };
            detail.push(widget::text(status_line).size(12).into());
            let timing = match record.ttfb {
                Some(ttfb) => format!(
                    "Waiting (start → headers): {} · Body: {} · Total: {}",
                    fmt_ms(ttfb),
                    fmt_ms(record.total().saturating_sub(ttfb)),
                    fmt_ms(record.total()),
                ),
                None => format!(
                    "No headers received yet · Elapsed: {}",
                    fmt_ms(record.total())
                ),
            };
            detail.push(widget::text(timing).size(12).into());
            detail.push(widget::text("Request headers:").size(12).into());
            if record.request_headers.is_empty() {
                detail.push(widget::text("  (none)").size(12).into());
            }
            for (name, value) in &record.request_headers {
                detail.push(widget::text(format!("  {name}: {value}")).size(12).into());
            }
            detail.push(widget::text("Response headers:").size(12).into());
            if record.response_headers.is_empty() {
                detail.push(widget::text("  (none)").size(12).into());
            }
            for (name, value) in &record.response_headers {
                detail.push(widget::text(format!("  {name}: {value}")).size(12).into());
            }
            let detail_scroll = cosmic::iced::widget::scrollable(
                widget::column(detail).spacing(2).width(Length::Fill),
            )
            .width(Length::Fill)
            .height(Length::Fixed(DEVTOOLS_NETWORK_DETAIL_HEIGHT))
            .direction(cosmic::iced::widget::scrollable::Direction::Vertical(
                Default::default(),
            ));
            children.push(detail_scroll.into());
        } else {
            children.push(
                widget::text("Click a row to see its headers and timing.")
                    .size(12)
                    .into(),
            );
        }
        widget::column(children).spacing(8).into()
    }

    /// The DevTools Elements tab (Stage 18, M9 stage 3): the
    /// "Pick element" toggle, the lazily loaded DOM tree on
    /// the left, the selected node's details on the right.
    fn devtools_elements_view<'a>(
        &'a self,
        panel: &'a DevToolsPanel,
        body_h: f32,
    ) -> Element<'a, Message> {
        let tab = self.active();
        let pick_label = if panel.pick_mode {
            "Picking… click the page"
        } else {
            "Pick element"
        };
        let pick = widget::button::text(pick_label)
            .class(small_button_style(
                SmallButtonBase::Text,
                panel.pick_mode,
            ))
            .on_press(Message::DevToolsTogglePick);
        let mut tree_rows: Vec<Element<'_, Message>> = Vec::new();
        match tab.inspector_children.get(&None) {
            None => {
                tree_rows.push(widget::text("Loading…").size(12).into());
            }
            Some(children) if children.is_empty() => {
                tree_rows.push(
                    widget::text("No document loaded yet.").size(12).into(),
                );
            }
            Some(_) => {
                Self::inspector_tree_rows(tab, None, 0, &mut tree_rows);
            }
        }
        // Stage 21: the tree and details flex with the dropdown
        // — the pick row tiers in as the slide grows.
        let show_pick = body_h >= 38.0;
        let tree_h = (body_h - if show_pick { 38.0 } else { 0.0 }).max(0.0);
        let tree = cosmic::iced::widget::scrollable(
            widget::column(tree_rows).spacing(2).width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(tree_h))
        .direction(cosmic::iced::widget::scrollable::Direction::Vertical(
            Default::default(),
        ));
        let details = cosmic::iced::widget::scrollable(
            widget::column(Self::inspector_details_rows(tab))
                .spacing(2)
                .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(tree_h))
        .direction(cosmic::iced::widget::scrollable::Direction::Vertical(
            Default::default(),
        ));
        let mut children: Vec<Element<'_, Message>> = Vec::new();
        if show_pick {
            children.push(pick.into());
        }
        children.push(
            widget::row([tree.into(), details.into()])
                .spacing(12)
                .into(),
        );
        widget::column(children).spacing(8).into()
    }

    /// One inspector tree row's label (Stage 18, M9 stage 3):
    /// the tag, plus the text preview for text / comment nodes.
    /// Page strings are plain text, never markup.
    fn inspector_label(summary: &pluto_ipc::DevToolsNodeSummary) -> String {
        match &summary.text {
            Some(preview) if !preview.is_empty() => {
                format!("{} \"{preview}\"", summary.tag)
            }
            _ => summary.tag.clone(),
        }
    }

    /// The inspector tree's rows for one parent (Stage 18, M9
    /// stage 3), appended to `rows` recursively: a chevron
    /// button (expand / collapse, or a spacer for leaves) plus
    /// a label button (select). Depth indents by 14 px per
    /// level. Only cached children render — an unexpanded node
    /// shows nothing below it until the worker answers.
    fn inspector_tree_rows<'a>(
        tab: &'a Tab,
        parent: Option<u64>,
        depth: usize,
        rows: &mut Vec<Element<'a, Message>>,
    ) {
        let Some(children) = tab.inspector_children.get(&parent) else {
            return;
        };
        for child in children {
            let expanded = tab.inspector_expanded.contains(&child.id);
            let selected = tab.inspector_selected == Some(child.id);
            let chevron: Element<'_, Message> = if !child.has_children {
                widget::text(" ").size(12).into()
            } else if expanded {
                widget::button::text("v")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::DevToolsToggleNode(child.id))
                    .into()
            } else {
                widget::button::text(">")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::DevToolsToggleNode(child.id))
                    .into()
            };
            rows.push(
                widget::row([
                    cosmic::iced::widget::space()
                        .width(Length::Fixed(depth as f32 * 14.0))
                        .into(),
                    chevron,
                    widget::button::text(Self::inspector_label(child))
                        .class(small_button_style(SmallButtonBase::Text, selected))
                        .on_press(Message::DevToolsSelectNode(child.id))
                        .into(),
                ])
                .spacing(4)
                .into(),
            );
            if expanded {
                Self::inspector_tree_rows(tab, Some(child.id), depth + 1, rows);
            }
        }
    }

    /// The selected node's details rows (Stage 18, M9 stage 3):
    /// tag, attributes as plain text, computed style as
    /// name/value rows, and the box model — border-box rect +
    /// margin/padding strings, with the honest note that
    /// borders are unmodelled in Pluto (padding box ==
    /// border box), never invented border numbers. A node with
    /// no box says so instead of showing a fake rect.
    fn inspector_details_rows(tab: &Tab) -> Vec<Element<'_, Message>> {
        if tab.inspector_gone {
            return vec![
                widget::text("node no longer in the document").size(12).into(),
            ];
        }
        let Some(details) = &tab.inspector_details else {
            if tab.inspector_selected.is_some() {
                return vec![widget::text("Loading…").size(12).into()];
            }
            return vec![
                widget::text("Select an element in the tree, or pick one from the page.")
                    .size(12)
                    .into(),
            ];
        };
        let mut rows: Vec<Element<'_, Message>> = vec![
            widget::text(format!("<{}>", details.tag)).size(13).into(),
        ];
        for (name, value) in &details.attrs {
            rows.push(widget::text(format!("{name}=\"{value}\"")).size(12).into());
        }
        for (name, value) in &details.computed {
            rows.push(widget::text(format!("{name}: {value}")).size(12).into());
        }
        // Matched rules (Stage 19, M9 stage 4): cascade order,
        // lowest first. A winning declaration is an editable
        // input — Enter applies the value live through the
        // DevTools override sheet; a losing one is greyed-out
        // plain text. A DevTools-origin row carries a × that
        // clears the override. The input shows the draft while
        // one exists for (rule index, property), else the
        // rule's value — both borrowed from the tab, so the
        // rows stay valid for the view's lifetime.
        rows.push(widget::text("Matched rules").size(13).into());
        rows.push(
            widget::text(
                "Edit a value and press Enter to override it live. Overrides reset on navigation.",
            )
            .size(12)
            .into(),
        );
        for (rule_idx, rule) in details.matched.iter().enumerate() {
            rows.push(
                widget::text(format!(
                    "{} — {} (#{})",
                    rule.selector,
                    rule.origin.label(),
                    rule.source_order
                ))
                .size(12)
                .into(),
            );
            for decl in &rule.declarations {
                if decl.winning {
                    let shown: &str = tab
                        .devtools_style_drafts
                        .get(&(rule_idx, decl.property.clone()))
                        .map(|d| d.as_str())
                        .unwrap_or(&decl.value);
                    let property = decl.property.clone();
                    let property_for_submit = property.clone();
                    let mut row_elements: Vec<Element<'_, Message>> = vec![
                        widget::text(format!("{}:", decl.property)).size(12).into(),
                        widget::text_input("", shown)
                            .id(format!("devtools-style-{rule_idx}-{property}").into())
                            .on_input(move |v| {
                                Message::DevToolsStyleDraftChanged(rule_idx, property.clone(), v)
                            })
                            .on_submit(move |_| {
                                Message::DevToolsStyleValueSubmit(rule_idx, property_for_submit.clone())
                            })
                            .style(small_text_input_style())
                            .width(Length::Fill)
                            .into(),
                    ];
                    if decl.important {
                        row_elements.push(widget::text("!important").size(12).into());
                    }
                    if rule.origin == pluto_ipc::DevToolsRuleOrigin::DevTools {
                        let property_for_remove = decl.property.clone();
                        row_elements.push(
                            widget::button::text("×")
                                .class(accent_hover_button_style(SmallButtonBase::Text, false))
                                .on_press(Message::DevToolsStyleOverrideRemove(property_for_remove))
                                .into(),
                        );
                    }
                    rows.push(widget::row(row_elements).spacing(4).into());
                } else {
                    let mut label =
                        format!("{}: {} (overridden)", decl.property, decl.value);
                    if decl.important {
                        label.push_str(" !important");
                    }
                    rows.push(widget::text(label).size(12).into());
                }
            }
        }
        match &details.geometry {
            Some(b) => {
                rows.push(
                    widget::text(format!(
                        "border box: x {} y {} — {} × {}",
                        b.x, b.y, b.width, b.height
                    ))
                    .size(12)
                    .into(),
                );
                rows.push(
                    widget::text(format!(
                        "margin: {} {} {} {}",
                        b.margin[0], b.margin[1], b.margin[2], b.margin[3]
                    ))
                    .size(12)
                    .into(),
                );
                rows.push(
                    widget::text(format!(
                        "padding: {} {} {} {}",
                        b.padding[0], b.padding[1], b.padding[2], b.padding[3]
                    ))
                    .size(12)
                    .into(),
                );
                rows.push(
                    widget::text("borders not modelled in Pluto — padding box == border box")
                        .size(12)
                        .into(),
                );
            }
            None => {
                rows.push(
                    widget::text("No box — the node has no layout box (display: none, or layout pending).")
                        .size(12)
                        .into(),
                );
            }
        }
        rows
    }

    /// A tab's favicon as a 16px image, or the site's initial
    /// letter when it has no favicon yet (the host's initial —
    /// "example.com" → 'E' — or the title's first character).
    fn favicon_element(&self, tab: &Tab) -> Element<'_, Message> {
        if let Some(favicon_id) = tab.favicon_id
            && let Some(pluto_paint::Resource::Image {
                width,
                height,
                rgba,
            }) = tab.resources.resources.get(&favicon_id)
        {
            // A fresh handle per frame: the favicon is 32x32
            // (4 KiB), so the re-upload is negligible — but
            // the atlas never dedups it, by design of
            // `from_pixels` (a new id per handle).
            let handle = cosmic::iced::widget::image::Handle::from_rgba(
                *width,
                *height,
                rgba.clone(),
            );
            return cosmic::iced::widget::image(handle)
                .width(Length::Fixed(16.0))
                .height(Length::Fixed(16.0))
                .into();
        }
        // Record 93: no site favicon (yet, or at all) — the tab
        // shows Pluto's own icon, decoded once at startup. The
        // site favicon above wins whenever it exists; the letter
        // below is only for a failed bundled-asset decode.
        if let Some(default) = &self.default_favicon {
            let handle = cosmic::iced::widget::image::Handle::from_rgba(
                default.width,
                default.height,
                default.rgba.clone(),
            );
            return cosmic::iced::widget::image(handle)
                .width(Length::Fixed(16.0))
                .height(Length::Fixed(16.0))
                .into();
        }
        let letter = initial_letter(&tab.active_url, &tab.title);
        // The fallback letter is shell text on a dark chip: the
        // scheme white (`neutral_10`), not the inherited theme
        // text colour — so every tab glyph reads the same white.
        // (`.color()` does not compile on the pinned libcosmic:
        // `Text::Custom` is a fn pointer, so `From<StyleFn>` is
        // unimplemented for `theme::Text`; `Text::Color` is the
        // equivalent — the catalog maps it to a style with that
        // colour.)
        widget::text(letter.to_string())
            .class(cosmic::theme::Text::Color(crate::shell_theme::white(
                &cosmic::theme::active(),
            )))
            .into()
    }

    /// The open History list panel: a header row plus one row
    /// per entry. History rows navigate on click (most recent
    /// first, capped — the session history itself is unbounded).
    /// An empty list says so instead of showing a blank panel.
    /// (The Bookmarks list panel was removed with its menu entry,
    /// 2026-11-28 — bookmarks live on the bar and in the dialog.)
    fn list_panel(&self, panel: Panel) -> Element<'_, Message> {
        let title = match panel {
            Panel::History => "History",
            Panel::Downloads => "Downloads",
        };
        let mut children: Vec<Element<'_, Message>> = vec![
            widget::row([
                widget::text(title).into(),
                widget::button::text("Close")
                    .class(small_button_style(SmallButtonBase::Text, false))
                    .on_press(Message::ClosePanel)
                    .into(),
            ])
            .spacing(8)
            .padding(4)
            .into(),
        ];
        match panel {
            Panel::History => {
                // Record 139 (M10 Rec 5): a search box over the
                // active tab's session history — substring over
                // URL + title, case-insensitive. Empty shows the
                // newest 50 unfiltered, as before.
                children.push(
                    widget::text_input("Search history…", &self.history_search)
                        .on_input(Message::HistorySearchChanged)
                        .style(small_text_input_style())
                        .into(),
                );
                let records = history_records(&self.active().history);
                if records.is_empty() {
                    children.push(
                        widget::text("No history yet — pages you visit will appear here.")
                            .into(),
                    );
                } else {
                    let shown = crate::history::search_history(&records, &self.history_search);
                    if shown.is_empty() {
                        children.push(
                            widget::text(format!(
                                "No history matches \"{}\".",
                                self.history_search
                            ))
                            .into(),
                        );
                    }
                    for record in shown {
                        // A known title leads (the match may be
                        // in it), the URL follows so the row still
                        // says where it goes; no title, just the URL.
                        let label = match &record.title {
                            Some(title) => format!("{title}\n{}", record.url),
                            None => record.url.clone(),
                        };
                        children.push(
                            widget::button::text(label)
                                .class(small_button_style(SmallButtonBase::Text, false))
                                .on_press(Message::NavigateTo(record.url.clone()))
                                .width(Length::Fill)
                                .into(),
                        );
                    }
                }
            }
            Panel::Downloads => {
                // Record 138 (M10 Rec 4): the manager's records,
                // newest first — filename, size, state, progress,
                // and the actions each state offers (Review /
                // Cancel while waiting or streaming, Open folder
                // once saved). An empty list says so instead of
                // showing a blank panel.
                let records = self.downloads.records();
                if records.is_empty() {
                    children.push(
                        widget::text("No downloads yet — files you save will appear here.")
                            .into(),
                    );
                }
                for record in records.iter().rev() {
                    let state_text = download_record_state_text(record);
                    children.push(
                        widget::row([
                            widget::text(format!("{} — {state_text}", record.filename))
                                .size(12)
                                .into(),
                            download_record_action(record),
                        ])
                        .spacing(8)
                        .align_y(Alignment::Center)
                        .into(),
                    );
                }
            }
        }
        widget::container(widget::column(children).spacing(4).padding(8))
            .width(Length::Fill)
            .style(panel_container_style)
            .into()
    }
}

/// One Downloads-panel row's state text (Record 138, M10 Rec
/// 4): size + state + progress, so the row reads without a
/// second line — `report.pdf — Downloading 512 / 1024 bytes`,
/// `tool.zip — Waiting for your answer`, `f.bin — Saved`,
/// `x.exe — Failed: size mismatch`.
fn download_record_state_text(record: &crate::downloads::DownloadRecord) -> String {
    use crate::downloads::DownloadState;
    match record.state {
        DownloadState::Queued => "Waiting for your answer".to_string(),
        DownloadState::Downloading => match record.expected_size {
            Some(total) => format!("Downloading {} / {total} bytes", record.received),
            None => format!("Downloading {} bytes", record.received),
        },
        DownloadState::Completed => match record.expected_size {
            Some(total) => format!("Saved — {total} bytes"),
            None => format!("Saved — {} bytes", record.received),
        },
        DownloadState::Cancelled => "Cancelled".to_string(),
        DownloadState::Failed => match &record.error {
            Some(error) => format!("Failed: {error}"),
            None => "Failed".to_string(),
        },
    }
}

/// One Downloads-panel row's action button (Record 138, M10
/// Rec 4): Review / Cancel while the download is waiting or
/// streaming, Open folder once it saved, nothing once it is
/// over (a cancelled / failed row is just a record).
fn download_record_action(record: &crate::downloads::DownloadRecord) -> Element<'_, Message> {
    use crate::downloads::DownloadState;
    match record.state {
        DownloadState::Queued => widget::row([
            widget::button::text("Review")
                .class(small_button_style(SmallButtonBase::Text, false))
                .on_press(Message::DownloadReview(record.key))
                .into(),
            widget::button::text("Cancel")
                .class(small_button_style(SmallButtonBase::Text, false))
                .on_press(Message::DownloadPanelCancel(record.key))
                .into(),
        ])
        .spacing(4)
        .into(),
        DownloadState::Downloading => widget::button::text("Cancel")
            .class(small_button_style(SmallButtonBase::Text, false))
            .on_press(Message::DownloadPanelCancel(record.key))
            .into(),
        DownloadState::Completed => widget::button::text("Open folder")
            .class(small_button_style(SmallButtonBase::Text, false))
            .on_press(Message::DownloadPanelOpenFolder(record.key))
            .into(),
        DownloadState::Cancelled | DownloadState::Failed => {
            widget::text("").size(12).into()
        }
    }
}

/// Which list panel the hamburger menu opened, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    History,
    /// The Downloads list (Record 138, M10 Rec 4): the
    /// manager's records — filename, size, state, progress,
    /// open-in-folder for completed downloads.
    Downloads,
}

// (HISTORY_PANEL_LIMIT — the History panel's cap — moved to
// pluto-engine with history persistence in record 162.)

/// The shell's corner radius (UI round, 2026-11-27): squared-off
/// controls at 4.0px — way less rounded than the theme default,
/// but not straight squares. Applied per-widget (Custom styles
/// and container styles); the theme itself is untouched, so the
/// round nav icons stay round.
pub const SHELL_RADIUS: f32 = 4.0;

/// The hamburger menu panel's fixed width (Chrome/Firefox-sized,
/// not half-screen).
pub const MENU_PANEL_WIDTH: f32 = 260.0;

/// The bookmark dialog's fixed width (follow-up UI work,
/// 2026-11-27; widened to 400 in the bookmarks round,
/// 2026-11-28, for the Firefox-style Name / URL / Tags /
/// Keyword rows).
pub const BOOKMARK_DIALOG_WIDTH: f32 = 400.0;

/// The DevTools dropdown's background alpha (Stage 21, M9 stage
/// 6): semi-transparent, fixed — the text and icons on top stay
/// fully opaque.
pub const DEVTOOLS_PANEL_ALPHA: f32 = 0.90;

/// The DevTools panel's default height fraction (Stage 21):
/// 45% of the window height.
pub const DEVTOOLS_HEIGHT_DEFAULT_FRAC: f32 = 0.45;
/// The DevTools panel's resize range (Stage 21): 15%–85% of the
/// window height, by dragging its bottom edge.
pub const DEVTOOLS_HEIGHT_MIN_FRAC: f32 = 0.15;
pub const DEVTOOLS_HEIGHT_MAX_FRAC: f32 = 0.85;

/// The panel column's chrome (Stage 21): header, resize handle,
/// spacing and padding, with slack for the header's real height.
/// Views size their scrollables against the panel height minus
/// this, so nothing overflows the box mid-slide.
pub const DEVTOOLS_PANEL_CHROME: f32 = 90.0;
/// The smallest panel that shows chrome at all (Stage 21):
/// below this the dropdown is a bare translucent strip.
pub const DEVTOOLS_PANEL_MIN_HEIGHT: f32 = 92.0;

/// The nav row's geometry (Stage 21): see
/// `address_bar_geometry` — the dropdown is exactly as wide as
/// the address bar.
pub const NAV_BAR_PADDING: f32 = 8.0;
pub const NAV_BAR_SPACING: f32 = 8.0;
/// One round nav icon button's width (Stage 21): a 16px symbolic
/// icon plus the theme's `space_xxs` padding on both sides (8px
/// at the standard density — the shell never changes density).
pub const NAV_ICON_BUTTON_WIDTH: f32 = 32.0;

/// The Network tab's selected-row detail height (Stage 20).
pub const DEVTOOLS_NETWORK_DETAIL_HEIGHT: f32 = 160.0;
/// The waterfall bar's full-scale width in px (Stage 20): every
/// row's bar is drawn against the same earliest-start →
/// latest-end span, so rows line up.
pub const NETWORK_BAR_WIDTH: f32 = 540.0;

/// The per-tab console-line cap (Stage 17, M9 stages 1–2):
/// the shell keeps the last 1,000 `(level, message)` lines per
/// tab (oldest evicted), so a page that logs in a loop cannot
/// grow the shell's buffer without bound.
pub const CONSOLE_LINES_CAP: usize = 1000;

/// The terminal log's cap (Stage 21, M9 stage 6): like the
/// console's 1,000 — the terminal keeps its last 1,000 lines
/// (oldest evicted).
pub const TERMINAL_LINES_CAP: usize = 1000;

/// The bookmarks-bar popups' (context menu, folder dropdown)
/// top offset (bookmarks round, 2026-11-28): they hang just
/// below the bar — the nav bar (~48px + divider) + the 30px
/// bar + a divider. Approximate by design, like
/// `MENU_OVERLAY_TOP`.
pub const BAR_POPUP_TOP: f32 = MENU_OVERLAY_TOP + 32.0;

/// The bookmarks-bar popups' fixed width (bookmarks round,
/// 2026-11-28): a little narrower than the menu panel, sized
/// for a chip's worth of text.
pub const BAR_POPUP_WIDTH: f32 = 220.0;

/// How far the extension popup's anchor (its toolbar button's
/// right edge) sits from the window's right edge: the nav
/// row's right padding + the hamburger button + one gap,
/// because the extension button (UA Switcher today) sits
/// immediately left of the hamburger. If the nav row's right
/// end changes, this must change with it.
pub const EXT_POPUP_ANCHOR_RIGHT_INSET: f32 =
    NAV_BAR_PADDING + NAV_ICON_BUTTON_WIDTH + NAV_BAR_SPACING;

/// The new-folder dialog's fixed width (bookmarks round,
/// 2026-11-28): one name field + two buttons.
pub const FOLDER_DIALOG_WIDTH: f32 = 320.0;

/// The bookmarks bar's folder glyph (bookmarks round,
/// 2026-11-28): a built-in 16×16 SVG, the same shape as the
/// other bundled icons (own drawing, filled with the theme's
/// icon color via `symbolic(true)` — no file needed, folders
/// have no favicon to load).
pub const FOLDER_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M2 4.5V4a1 1 0 0 1 1-1h3l1.5 2H13a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V4.5z" fill="currentColor"/></svg>"##;

/// The tab strip's "+" new-tab glyph (record 158): a built-in
/// 16×16 SVG, same treatment as the folder glyph. It was a
/// text "+" in a text button, and on-box it rendered dark
/// instead of Joel's white (2026-11-30 spec) — the label's
/// colour does not reliably follow the button style's
/// `text_color` through libcosmic's text-button builder. As
/// an icon in an icon button it takes the style's
/// `icon_color` exactly like the nav icons (white idle,
/// accent on hover — see `plus_button_style`).
pub const PLUS_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M7 2h2v5h5v2H9v5H7V9H2V7h5z" fill="currentColor"/></svg>"##;

/// Window-control glyphs (Erin, 2026-12-18/19): minimize a
/// vibrant blue line, maximize a violet square outline,
/// close just a red ring — an O with no X and no fill.
/// Bundled like the plus so they render without the Cosmic
/// icon theme; colours come from
/// `window_control_button_style`'s icon colour.
pub const WINDOW_MINIMIZE_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M3 8h10" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/></svg>"##;
pub const WINDOW_MAXIMIZE_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect x="3.5" y="3.5" width="9" height="9" stroke="currentColor" stroke-width="1.8" fill="none"/></svg>"##;
pub const WINDOW_CLOSE_RING_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><circle cx="8" cy="8" r="5.5" stroke="currentColor" stroke-width="2" fill="none"/></svg>"##;

/// Window-control colours (Erin, 2026-12-19): minimize
/// Vibrant Blue #0339F8, maximize Violet #8F00FF,
/// close red ring (tok-ui danger #E5484D), every state.
/// Glyphs are outlines only, so buttons paint no fill of
/// their own either — hover/pressed stay transparent.
pub const WINDOW_MINIMIZE_BLUE: cosmic::iced::core::Color =
    cosmic::iced::core::Color::from_rgb(0.012, 0.224, 0.973);
pub const WINDOW_MAXIMIZE_VIOLET: cosmic::iced::core::Color =
    cosmic::iced::core::Color::from_rgb(0.561, 0.0, 1.0);
pub const WINDOW_CLOSE_RING_RED: cosmic::iced::core::Color =
    cosmic::iced::core::Color::from_rgb(0.898, 0.282, 0.302);

fn window_control_button_style(
    color: cosmic::iced::core::Color,
) -> cosmic::theme::Button {
    use cosmic::widget::button::Style as ButtonStyle;
    let ring = move |mut style: ButtonStyle| -> ButtonStyle {
        style.background = None;
        style.icon_color = Some(color);
        style.text_color = Some(color);
        style
    };
    cosmic::theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            ring(<cosmic::Theme as cosmic::widget::button::Catalog>::active(
                theme,
                focused,
                false,
                &cosmic::theme::Button::HeaderBar,
            ))
        }),
        disabled: Box::new(move |theme| {
            ring(<cosmic::Theme as cosmic::widget::button::Catalog>::disabled(
                theme,
                &cosmic::theme::Button::HeaderBar,
            ))
        }),
        hovered: Box::new(move |focused, theme| {
            ring(<cosmic::Theme as cosmic::widget::button::Catalog>::hovered(
                theme,
                focused,
                false,
                &cosmic::theme::Button::HeaderBar,
            ))
        }),
        pressed: Box::new(move |focused, theme| {
            ring(<cosmic::Theme as cosmic::widget::button::Catalog>::pressed(
                theme,
                focused,
                false,
                &cosmic::theme::Button::HeaderBar,
            ))
        }),
    }
}

/// The bookmarks bar's pencil glyph (bookmarks round,
/// 2026-11-28): a built-in 16×16 SVG, same treatment as the
/// folder glyph — the edit-mode toggle at the bar's far right.
pub const PENCIL_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M11 2.5a1.77 1.77 0 0 1 2.5 0l0 0a1.77 1.77 0 0 1 0 2.5L6 12.5 2.5 13.5 3.5 10 11 2.5z" fill="currentColor"/></svg>"##;

/// The bookmark dialog's star glyph (bookmarks round,
/// 2026-11-28): a built-in 16×16 SVG, same treatment as the
/// folder glyph — the title row's star, matching Firefox's
/// dialog (the nav star is a text glyph; the dialog uses the
/// icon so it renders in both themes).
pub const STAR_ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M8 1.5l2.1 4.2 4.6.7-3.3 3.2.8 4.6L8 12l-4.2 2.2.8-4.6-3.3-3.2 4.6-.7L8 1.5z" fill="currentColor"/></svg>"##;

/// The floating menu overlay's top offset (follow-up UI work,
/// 2026-11-27): how far below the window top the popup hangs, so
/// it clears the hamburger button it drops from. The nav bar is
/// ~48px + a divider. Approximate by design — the panel has its
/// own background and shadow, so a few px either way is cosmetic —
/// but it must stay below the nav bar, never over the button.
pub const MENU_OVERLAY_TOP: f32 = 56.0;

/// The menu overlay's top offset: it clears the nav bar.
pub fn menu_overlay_top_offset() -> f32 {
    MENU_OVERLAY_TOP
}

/// The gap between tabs in the header tab strip, and the
/// strip's padding on every side.
pub const TAB_GAP: f32 = 4.0;

/// One horizontal tab's width in the header tab strip (record
/// 110): fixed, so tabs never shrink to nothing — overflow
/// scrolls the strip instead.
pub const TAB_WIDTH: f32 = 176.0;

/// One horizontal tab's MINIMUM width in the header tab strip
/// (record 142, Firefox-style round): tabs shrink toward this
/// as more open — favicon + a sliver of title + the × — and
/// only when pinned here and still overflowing does the strip
/// scroll. Below this a tab is unreadable, so the strip
/// scrolls instead of shrinking further.
pub const TAB_MIN_WIDTH: f32 = 76.0;

/// The header tab strip's width reserve (record 142): the
/// center slot libcosmic gives the strip is the window width
/// minus this. Derived from the pinned libcosmic's header
/// layout (`header_bar.rs` + `app/mod.rs`): the header content
/// is the window minus 16 px of horizontal padding (7 px
/// header + 1 px outer frame floating, 8 + 0 maximised — the
/// same 16 either way), and the center slot loses the end
/// controls (three 32 px window buttons + 2 × `space_xxs`
/// spacing ≈ 112 px) plus the 8 px slot gaps on both sides —
/// 16 + 112 + 8 + 8 = 144. Deliberately conservative: if the
/// theme ever widens the controls, tabs shrink a touch early
/// rather than overflowing with no arrows to scroll them.
pub const TAB_STRIP_RESERVE: f32 = 144.0;

/// The header tab strip's left edge in window coordinates
/// (record 142): outer frame 1 px + header left padding 7 px
/// + empty start slot 0 px + the 8 px slot gap = 16 px
///   (maximised: 0 + 8 + 0 + 8 — the same 16). The tab preview
///   popup anchors to this + the tab's strip offset.
pub const TAB_STRIP_LEFT: f32 = 16.0;

/// The scrollable strip's widget id (record 142): the scroll
/// arrows drive it with `scrollable::scroll_to`.
pub const TAB_STRIP_SCROLL_ID: &str = "pluto-tab-strip";

/// How wide the title-fade overlay is (record 142): the
/// rightmost 24 px of a tab's title area fade from transparent
/// to the chip background, so a clipped title dissolves
/// instead of ending in a hard edge. (Widened from 24 px
/// 2026-12-23 — Erin: text still didn't fade; 24 px at 12 px
/// type is ~3 glyphs, too abrupt to read as a fade.)
pub const TAB_TITLE_FADE_WIDTH: f32 = 24.0;

/// The tab preview popup's top edge (record 142): the header
/// is 48 px tall (32 px bar + padding, floating or maximised),
/// so 52 px clears it with a 4 px gap.
pub const TAB_PREVIEW_TOP: f32 = 52.0;

/// The tab preview popup's fixed width (record 142): title +
/// URL over a 232 px thumbnail placeholder.
pub const TAB_PREVIEW_WIDTH: f32 = 264.0;

/// The header tab strip's width from the window width (record
/// 142): the center slot libcosmic gives the strip — see
/// [`TAB_STRIP_RESERVE`].
pub fn tab_strip_width(window_width: f32) -> f32 {
    (window_width - TAB_STRIP_RESERVE).max(0.0)
}

/// The tab strip shell's widget identity (tab-close garble
/// fix, 2026-12-15): a hash of the exact open tab ids, in
/// order. Any open/close/reorder changes it, so iced
/// rebuilds the strip subtree fresh instead of reconciling
/// closed chips' state by position; an unchanged tab set
/// keeps the same identity, so ordinary frames (hover,
/// title, favicon updates) keep continuity. Pure, so the
/// identity contract is testable without a renderer.
pub fn tab_strip_shell_id(tab_ids: impl Iterator<Item = u64>) -> String {
    // FNV-1a over the ids with a separator step per id, so
    // [1, 23] and [12, 3] cannot collide by concatenation.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for id in tab_ids {
        for byte in id.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("pluto-tab-strip-{hash:016x}")
}

/// Whether the tab strip overflows at its minimum tab width
/// (record 142): `tab_count` tabs pinned at [`TAB_MIN_WIDTH`]
/// plus the gaps between them and the "+" button still exceed
/// the strip. This is the ONLY overflow test — tabs shrink
/// first (Firefox), the strip scrolls only when shrinking
/// cannot fit them. A pure function of count and strip width,
/// so the arrows' presence never depends on scroll state and
/// cannot flap.
pub fn tab_strip_overflow(tab_count: usize, strip_width: f32) -> bool {
    let count = tab_count as f32;
    count * TAB_MIN_WIDTH + count * TAB_GAP + TAB_BAR_BUTTON > strip_width
}

/// One tab's width for `tab_count` tabs in a strip
/// `strip_width` wide (record 142): the strip's width shared
/// evenly, clamped to [`TAB_MIN_WIDTH`]..=[`TAB_WIDTH`].
/// When the strip overflows, the scroll arrows' space is
/// reserved first (two 28 px arrows + gaps), so the width the
/// tabs compute from is the viewport they actually get — the
/// arrows never steal space after the fact. Pure and total:
/// zero tabs is the maximum width (never divide by zero).
pub fn tab_width_for(tab_count: usize, strip_width: f32) -> f32 {
    if tab_count == 0 {
        return TAB_WIDTH;
    }
    let count = tab_count as f32;
    let available = if tab_strip_overflow(tab_count, strip_width) {
        strip_width - 2.0 * (TAB_BAR_BUTTON + TAB_GAP)
    } else {
        strip_width
    };
    let width = (available - count * TAB_GAP - TAB_BAR_BUTTON) / count;
    width.clamp(TAB_MIN_WIDTH, TAB_WIDTH)
}

/// The tab strip's maximum scroll offset for `tab_count` tabs
/// in a strip `strip_width` wide (record 158): content width
/// (tabs at their shared width + gaps + the "+" button) minus
/// the scrollable's viewport, floored at 0. Pure, so closing
/// a tab can clamp the stored offset immediately instead of
/// waiting for the scrollable's next viewport report — a
/// stale offset past the new end left the strip scrolled
/// into empty space where the closed tab's chip had been
/// (the ghost rectangles). When the strip overflows, the
/// arrows take their space out of the viewport first, the
/// same reserve `tab_width_for` computes from.
pub fn tab_strip_max_scroll(tab_count: usize, strip_width: f32) -> f32 {
    if tab_count == 0 {
        return 0.0;
    }
    let count = tab_count as f32;
    let width = tab_width_for(tab_count, strip_width);
    let content = count * width + count * TAB_GAP + TAB_BAR_BUTTON;
    let viewport = if tab_strip_overflow(tab_count, strip_width) {
        strip_width - 2.0 * (TAB_BAR_BUTTON + TAB_GAP)
    } else {
        strip_width
    };
    (content - viewport).max(0.0)
}

/// The scroll target for a strip arrow (record 142): one tab
/// width in `direction` (-1 left, +1 right), clamped to
/// `[0, max_offset]`. Pure, so the arrow behaviour is
/// testable without driving the scrollable.
pub fn tab_scroll_target(current: f32, direction: f32, step: f32, max_offset: f32) -> f32 {
    (current + direction * step).clamp(0.0, max_offset.max(0.0))
}

/// A tab strip's left edge for the preview popup (record 142):
/// the strip's left edge plus the hovered tab's offset in the
/// scrolled content, clamped so the popup never runs off the
/// window's right edge. Pure, so the anchor math is testable
/// without building the overlay.
pub fn tab_preview_left(
    tab_index: usize,
    tab_width: f32,
    scroll_offset: f32,
    window_width: f32,
) -> f32 {
    let x = TAB_STRIP_LEFT + tab_index as f32 * (tab_width + TAB_GAP) - scroll_offset;
    x.clamp(8.0, (window_width - TAB_PREVIEW_WIDTH - 8.0).max(8.0))
}

/// An extension popup's left edge: right-aligned under its
/// toolbar button (whose right edge is
/// [`EXT_POPUP_ANCHOR_RIGHT_INSET`] from the window's right
/// edge), clamped so the popup never runs off either side of
/// a narrow window. Pure, so the anchor math is testable
/// without building the overlay.
pub fn extension_popup_left(window_width: f32, popup_width: f32) -> f32 {
    let anchor_right = window_width - EXT_POPUP_ANCHOR_RIGHT_INSET;
    (anchor_right - popup_width).clamp(8.0, (window_width - popup_width - 8.0).max(8.0))
}

/// The tab-title fade gradient (record 142): a horizontal
/// gradient across a fade of `width` px, transparent at the
/// left (offset 0) and the chip background at the right
/// (offset 1). The graphics `Linear` takes absolute
/// start/end points in the frame's own space, so there is no
/// angle convention to get wrong — start is the fade's left
/// edge, end its right edge. Pure, so the stops and direction
/// are unit-tested without rendering.
pub fn tab_title_fade_gradient(
    end: cosmic::iced::core::Color,
    width: f32,
) -> cosmic::iced::widget::canvas::gradient::Linear {
    // Same hue at every stop, alpha ramping 0 -> 1: starting
    // from Color::TRANSPARENT (transparent BLACK) interpolated
    // through dark grey, so glyphs darkened before they
    // dissolved. Ease the ramp (slow start) so the fade reads
    // as dissolving, not a translucent slab.
    let at = |a: f32| cosmic::iced::core::Color { a, ..end };
    cosmic::iced::widget::canvas::gradient::Linear::new(
        cosmic::iced::core::Point::new(0.0, 0.0),
        cosmic::iced::core::Point::new(width, 0.0),
    )
    .add_stop(0.0, at(0.0))
    .add_stop(0.45, at(0.35))
    .add_stop(0.75, at(0.75))
    .add_stop(1.0, at(1.0))
}

/// The tab-title fade (record 142): a canvas that paints the
/// fade gradient over the title's right edge, so a clipped
/// title dissolves instead of ending in a hard edge. The end
/// colour is the chip's own background (see
/// `tab_chip_background`), so the fade is invisible over
/// empty space and only shows where glyphs run under it. The
/// canvas itself captures no input — it rides inside the tab
/// button, and clicks still reach the button.
///
/// Record 158: the end colour is computed in `draw` from the
/// theme the widget tree hands the canvas — the same theme
/// context the chip's container style closure receives. It
/// used to be read in `tab_button` from the global active
/// theme, whose `current_container` is not the header bar's
/// container, so the fade's end colour could differ from the
/// chip actually painted under it: on-box one tab faded and
/// the rest hard-clipped. Every tab now fades to its own
/// chip colour, active, inactive, and frozen alike.
struct TabTitleFade {
    active: bool,
    frozen: bool,
    chip_width: f32,
}

/// Estimated rendered width of a tab title at 12 px: rough
/// per-character advances (narrow/wide/upper/default). Only
/// used to decide whether the fade overlay exists at all —
/// short titles must never get one (Erin 2026-12-23 slab).
fn tab_title_est_width(title: &str) -> f32 {
    single_line_title(title).chars().map(|c| match c {
        ' ' | 'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' => 3.5,
        'm' | 'w' | 'M' | 'W' | '@' => 10.0,
        c if c.is_uppercase() => 8.0,
        _ => 6.5,
    }).sum()
}

/// Title area width inside a chip of `chip_width`: padding
/// 6+6, favicon 16, close 20, two TAB_GAPs.
fn tab_title_area_width(chip_width: f32) -> f32 {
    (chip_width - 56.0).max(0.0)
}

fn tab_title_overflows(title: &str, chip_width: f32) -> bool {
    tab_title_est_width(title) > tab_title_area_width(chip_width) - 2.0
}

/// Chip gradient colour at horizontal fraction `frac`
/// (stops mirror `tab_chip_fill`: 0 / 0.55 / 1.0), so the
/// fade matches the chip actually under it at that x —
/// fading to solid turquoise over a violet stretch was the
/// visible slab in Erin's photo.
fn tab_chip_color_at(theme: &cosmic::Theme, active: bool, frozen: bool, frac: f32)
    -> cosmic::iced::core::Color {
    if frozen { return tab_chip_background(theme, active, frozen); }
    let (a, b, c) = if active {
        (shell_theme::accent(theme), shell_theme::violet(), shell_theme::turquoise())
    } else {
        (shell_theme::indigo(), shell_theme::depth(), shell_theme::indigo())
    };
    let lerp = |x: cosmic::iced::core::Color, y: cosmic::iced::core::Color, t: f32| {
        cosmic::iced::core::Color {
            r: x.r + (y.r - x.r) * t,
            g: x.g + (y.g - x.g) * t,
            b: x.b + (y.b - x.b) * t,
            a: 1.0,
        }
    };
    let f = frac.clamp(0.0, 1.0);
    if f <= 0.55 { lerp(a, b, f / 0.55) } else { lerp(b, c, (f - 0.55) / 0.45) }
}

impl
    cosmic::iced::widget::canvas::Program<
        Message,
        cosmic::Theme,
        cosmic::iced::Renderer,
    > for TabTitleFade
{
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &cosmic::iced::Renderer,
        theme: &cosmic::Theme,
        bounds: cosmic::iced::core::Rectangle,
        _cursor: cosmic::iced::core::mouse::Cursor,
    ) -> Vec<cosmic::iced::widget::canvas::Geometry> {
        if bounds.width < 1.0 || bounds.height < 1.0 {
            return Vec::new();
        }
        // Record 158: end colour from THIS theme (the widget
        // tree's, matching the chip style closure), never the
        // global active theme read at view-build time.
        // Fade right edge sits before gap+close+padding
        // (30 px from chip right); sample chip gradient there.
        let fade_right = (self.chip_width - 30.0).max(bounds.width);
        let frac = |x: f32| if self.chip_width > 0.0 { x / self.chip_width } else { 1.0 };
        let at = |offset: f32, alpha: f32| {
            let mut col = tab_chip_color_at(theme, self.active, self.frozen,
                frac(fade_right - bounds.width + offset * bounds.width));
            col.a = alpha;
            col
        };
        let gradient = cosmic::iced::widget::canvas::gradient::Linear::new(
            cosmic::iced::core::Point::new(0.0, 0.0),
            cosmic::iced::core::Point::new(bounds.width, 0.0),
        )
        .add_stop(0.0, at(0.0, 0.0))
        .add_stop(0.45, at(0.45, 0.2))
        .add_stop(0.75, at(0.75, 0.55))
        .add_stop(1.0, at(1.0, 1.0));
        let mut frame = cosmic::iced::widget::canvas::Frame::new(
            renderer,
            cosmic::iced::core::Size::new(bounds.width, bounds.height),
        );
        frame.fill(
            &cosmic::iced::widget::canvas::Path::rectangle(
                cosmic::iced::core::Point::ORIGIN,
                cosmic::iced::core::Size::new(bounds.width, bounds.height),
            ),
            cosmic::iced::widget::canvas::Fill::from(gradient),
        );
        vec![frame.into_geometry()]
    }
}

/// The page scrollbar's thumb for one axis (record 158;
/// geometry moved to `pluto_embed::scrollbar` in record 161,
/// this wrapper keeps the shell's name): `(offset, length)`
/// along a track, or `None` when the page cannot scroll that
/// way.
pub fn scrollbar_thumb(
    track: f32,
    viewport: f32,
    max_scroll: f32,
    scroll: f32,
) -> Option<(f32, f32)> {
    scrollbar::thumb(track, viewport, max_scroll, scroll)
}

/// The libcosmic scrollable style for the page scrollbar
/// (record 161): read from the live COSMIC theme exactly the
/// way libcosmic's own scrollable catalog builds it — rail
/// background the current container's `small_widget` at 0.7
/// alpha (the `Permanent` class), scroller the palette's
/// `neutral_6` (dark) / `neutral_5` (light) at 0.7 alpha,
/// corners at the theme's `radius_s`. Hovered/dragged match
/// active in libcosmic, so they match here too.
fn page_scrollbar_style(theme: &cosmic::Theme) -> scrollbar::ScrollbarStyle {
    use cosmic::iced::core::Color;
    let cosmic_theme = theme.cosmic();
    let scroller = if cosmic_theme.is_dark {
        cosmic_theme.palette.neutral_6
    } else {
        cosmic_theme.palette.neutral_5
    };
    let rail = Color::from(theme.current_container().small_widget);
    let scroller = Color::from(scroller);
    scrollbar::ScrollbarStyle {
        rail: [rail.r, rail.g, rail.b, 0.7],
        scroller: [scroller.r, scroller.g, scroller.b, 0.7],
        radius: cosmic_theme.corner_radii.radius_s[0],
    }
}

/// Drag state the scrollbar canvas keeps across frames
/// (record 161): which axis is being dragged and the grab
/// offset inside its thumb.
#[derive(Debug, Default)]
struct PageScrollbarState {
    drag: Option<(scrollbar::Axis, f32)>,
}

/// The page scrollbar overlay (record 158; draggable +
/// libcosmic-styled in record 161): a canvas over the
/// viewport's right (and, when the page scrolls sideways,
/// bottom) edge, flush to the edge at libcosmic's 10 px rail
/// width. A press on the thumb starts a drag, a press on the
/// track page-jumps (and anchors a drag there); both publish
/// `Message::PageScrollbarSet` and capture, so the page under
/// the bar never sees the press. Presses anywhere else are
/// ignored — wheel and clicks still reach the page. Geometry
/// and drag math live in `pluto_embed::scrollbar`.
struct PageScrollbar {
    /// Compositor scroll offset, CSS px.
    scroll: (f32, f32),
    /// Compositor maximum scroll, CSS px (infinite until the
    /// first display list lands — no bar then).
    max_scroll: (f32, f32),
    /// Page zoom: the CSS viewport is bounds / zoom.
    zoom: f32,
}

impl PageScrollbar {
    /// One axis's `(track, viewport, max_scroll, scroll)` in
    /// the units `pluto_embed::scrollbar` wants: track in
    /// widget px, the rest CSS px.
    fn axis(
        &self,
        axis: scrollbar::Axis,
        bounds: cosmic::iced::core::Rectangle,
    ) -> (f32, f32, f32, f32) {
        match axis {
            scrollbar::Axis::Vertical => (
                bounds.height,
                bounds.height / self.zoom,
                self.max_scroll.1,
                self.scroll.1,
            ),
            scrollbar::Axis::Horizontal => (
                bounds.width,
                bounds.width / self.zoom,
                self.max_scroll.0,
                self.scroll.0,
            ),
        }
    }

    /// Which bar (if any) a widget-space point presses, and
    /// the position along its track. The vertical bar hugs
    /// the right edge, the horizontal the bottom; the corner
    /// belongs to the vertical bar.
    fn hit(
        &self,
        bounds: cosmic::iced::core::Rectangle,
        x: f32,
        y: f32,
    ) -> Option<(scrollbar::Axis, f32)> {
        if scrollbar::in_bar(bounds.width - x)
            && scrollbar::thumb(
                bounds.height,
                bounds.height / self.zoom,
                self.max_scroll.1,
                self.scroll.1,
            )
            .is_some()
        {
            return Some((scrollbar::Axis::Vertical, y));
        }
        if scrollbar::in_bar(bounds.height - y)
            && scrollbar::thumb(
                bounds.width,
                bounds.width / self.zoom,
                self.max_scroll.0,
                self.scroll.0,
            )
            .is_some()
        {
            return Some((scrollbar::Axis::Horizontal, x));
        }
        None
    }
}

impl
    cosmic::iced::widget::canvas::Program<
        Message,
        cosmic::Theme,
        cosmic::iced::Renderer,
    > for PageScrollbar
{
    type State = PageScrollbarState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &cosmic::iced::Event,
        bounds: cosmic::iced::core::Rectangle,
        cursor: cosmic::iced::core::mouse::Cursor,
    ) -> Option<cosmic::iced::widget::canvas::Action<Message>> {
        use cosmic::iced::core::mouse;
        use cosmic::iced::widget::canvas::Action;
        if bounds.width < 1.0 || bounds.height < 1.0 || self.zoom <= 0.0 {
            return None;
        }
        match event {
            cosmic::iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let pos = cursor.position()?;
                let (x, y) = (pos.x - bounds.x, pos.y - bounds.y);
                let (axis, along) = self.hit(bounds, x, y)?;
                let (track, viewport, max_scroll, scroll) = self.axis(axis, bounds);
                match scrollbar::press(track, viewport, max_scroll, scroll, along)? {
                    scrollbar::Press::Drag { grab } => {
                        state.drag = Some((axis, grab));
                        Some(Action::capture())
                    }
                    scrollbar::Press::PageJump { scroll: jumped } => {
                        // Anchor a drag at the thumb's new
                        // position so holding and moving keeps
                        // scrolling from there.
                        let grab = scrollbar::thumb(track, viewport, max_scroll, jumped)
                            .map(|(offset, _)| (along - offset).max(0.0))
                            .unwrap_or(0.0);
                        state.drag = Some((axis, grab));
                        Some(
                            Action::publish(Message::PageScrollbarSet {
                                axis,
                                scroll: jumped,
                            })
                            .and_capture(),
                        )
                    }
                }
            }
            cosmic::iced::Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let (axis, grab) = state.drag?;
                let along = match axis {
                    scrollbar::Axis::Vertical => position.y - bounds.y,
                    scrollbar::Axis::Horizontal => position.x - bounds.x,
                };
                let (track, viewport, max_scroll, _) = self.axis(axis, bounds);
                let scroll = scrollbar::drag_scroll(track, viewport, max_scroll, grab, along)?;
                Some(
                    Action::publish(Message::PageScrollbarSet { axis, scroll })
                        .and_capture(),
                )
            }
            cosmic::iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if state.drag.take().is_some() {
                    Some(Action::capture())
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &cosmic::iced::Renderer,
        theme: &cosmic::Theme,
        bounds: cosmic::iced::core::Rectangle,
        _cursor: cosmic::iced::core::mouse::Cursor,
    ) -> Vec<cosmic::iced::widget::canvas::Geometry> {
        use cosmic::iced::core::{Color, Point, Size};
        use cosmic::iced::widget::canvas::{Fill, Frame, Path};
        if bounds.width < 1.0 || bounds.height < 1.0 || self.zoom <= 0.0 {
            return Vec::new();
        }
        let style = page_scrollbar_style(theme);
        let rail_color = Color::from_rgba(style.rail[0], style.rail[1], style.rail[2], style.rail[3]);
        let thumb_color = Color::from_rgba(
            style.scroller[0],
            style.scroller[1],
            style.scroller[2],
            style.scroller[3],
        );
        let bar = scrollbar::BAR_WIDTH;
        let radius = style.radius.min(bar / 2.0);
        let mut frame = Frame::new(renderer, Size::new(bounds.width, bounds.height));
        let mut drew = false;
        if let Some((offset, len)) = scrollbar_thumb(
            bounds.height,
            bounds.height / self.zoom,
            self.max_scroll.1,
            self.scroll.1,
        ) {
            frame.fill(
                &Path::rounded_rectangle(
                    Point::new(bounds.width - bar, 0.0),
                    Size::new(bar, bounds.height),
                    radius.into(),
                ),
                Fill::from(rail_color),
            );
            frame.fill(
                &Path::rounded_rectangle(
                    Point::new(bounds.width - bar, offset),
                    Size::new(bar, len),
                    radius.into(),
                ),
                Fill::from(thumb_color),
            );
            drew = true;
        }
        if let Some((offset, len)) = scrollbar_thumb(
            bounds.width,
            bounds.width / self.zoom,
            self.max_scroll.0,
            self.scroll.0,
        ) {
            frame.fill(
                &Path::rounded_rectangle(
                    Point::new(0.0, bounds.height - bar),
                    Size::new(bounds.width, bar),
                    radius.into(),
                ),
                Fill::from(rail_color),
            );
            frame.fill(
                &Path::rounded_rectangle(
                    Point::new(offset, bounds.height - bar),
                    Size::new(len, bar),
                    radius.into(),
                ),
                Fill::from(thumb_color),
            );
            drew = true;
        }
        if drew {
            vec![frame.into_geometry()]
        } else {
            Vec::new()
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: cosmic::iced::core::Rectangle,
        cursor: cosmic::iced::core::mouse::Cursor,
    ) -> cosmic::iced::core::mouse::Interaction {
        use cosmic::iced::core::mouse::Interaction;
        if state.drag.is_some() {
            return Interaction::Grabbing;
        }
        if let Some(pos) = cursor.position()
            && self
                .hit(bounds, pos.x - bounds.x, pos.y - bounds.y)
                .is_some()
        {
            return Interaction::Pointer;
        }
        Interaction::default()
    }
}

/// The tab chip's background colour at its right edge
/// (record 142, corrected 2026-12-23): the chip fill is a
/// horizontal Bright & Cool gradient (see `tab_chip_fill`,
/// angle FRAC_PI_2 = left-to-right in iced), so the colour
/// under the title fade's end is the gradient's LAST stop —
/// turquoise active, indigo inactive — not the middle stop
/// (violet/depth) this used to return. Fading to violet over
/// a turquoise edge left a visible slab and the text never
/// read as dissolved (Erin, 2026-12-23). Frozen is solid
/// freeze blue everywhere. Shared by the frozen fill and
/// the title-fade end colour.
fn tab_chip_background(
    _theme: &cosmic::Theme,
    active: bool,
    frozen: bool,
) -> cosmic::iced::core::Color {
    if frozen { address_glow::GLOW_BLUE }
    else if active { shell_theme::turquoise() }
    else { shell_theme::indigo() }
}

/// A tab title on one line (Erin, 2026-12-23): page titles
/// can carry literal newlines/tabs; in the chip they must
/// never newline — collapse all whitespace runs to single
/// spaces. Pair with `Wrapping::None` on the text widget:
/// this stops explicit breaks, that stops soft wrapping.
fn single_line_title(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Bright & Cool gradient tab fill (Erin, 2026-12-21): active
/// Vibrant Blue -> Violet -> Turquoise; inactive Indigo ->
/// depth. Frozen stays solid freeze blue.
fn tab_chip_fill(theme: &cosmic::Theme, active: bool, frozen: bool)
    -> cosmic::iced::core::Background {
    use cosmic::iced::core::{Background, gradient::Linear};
    if frozen { return Background::Color(tab_chip_background(theme, active, frozen)); }
    let (a, b, c) = if active {
        (shell_theme::accent(theme), shell_theme::violet(), shell_theme::turquoise())
    } else {
        (shell_theme::indigo(), shell_theme::depth(), shell_theme::indigo())
    };
    Background::Gradient(Linear::new(std::f32::consts::FRAC_PI_2)
        .add_stop(0.0, a).add_stop(0.55, b).add_stop(1.0, c).into())
}

/// A tab button's height inside the header tab strip (the
/// libcosmic header bar is 48 px tall; the 28 px chip centres
/// in it).
pub const TAB_BAR_BUTTON: f32 = 28.0;

/// The hover slide-out's frame interval (~60 fps).
pub const HOVER_TICK: std::time::Duration = std::time::Duration::from_millis(16);

/// One hover tick's progress step: 18 ticks ≈ 0.3 s, the mockup's
/// slide-out duration.
pub const HOVER_TICK_STEP: f32 = 1.0 / 18.0;

/// The bookmarks bar's entries, in store order: (title, url).
/// The bar reads the store, never a hardcoded list.
/// The initial letter for a URL: the host's first character
/// ("example.com" → 'E'), else the title's first character,
/// else '?'.
/// Record 159: what a tab chip / preview heading shows. The
/// page title when one has arrived; before that the tab's
/// title field holds the full URL (set at navigation start),
/// which clipped to a useless "https://" in the strip — Joel's
/// tabs were indistinguishable, so he couldn't see he'd gone
/// from slow.com to pastebin (2026-12-11). Show the host
/// instead until the real title lands. Non-web URLs
/// (`about:blank`, settings) keep their own text.
fn tab_label(tab: &Tab) -> String {
    if !tab.title.is_empty() && tab.title != tab.active_url {
        return tab.title.clone();
    }
    host_label(&tab.active_url).unwrap_or_else(|| tab.active_url.clone())
}

/// The host part of an http(s) URL for `tab_label`: scheme,
/// credentials, port, and path stripped, a leading `www.`
/// dropped. `None` for non-web or hostless URLs.
fn host_label(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Bright & Cool internal-page backdrop: a real gradient
/// (depth -> indigo -> vibrant blue, diagonal), not the flat
/// depth colour Erin saw 2026-12-23. Dark enough for white
/// text everywhere on it.
fn internal_page_background() -> cosmic::iced::core::Background {
    use cosmic::iced::core::{Background, gradient::Linear};
    Background::Gradient(
        Linear::new(std::f32::consts::FRAC_PI_4)
            .add_stop(0.0, shell_theme::depth())
            .add_stop(0.55, shell_theme::indigo())
            .add_stop(1.0, cosmic::iced::core::Color::from_rgb8(0x03, 0x39, 0xf8))
            .into(),
    )
}

fn initial_letter(url: &str, title: &str) -> char {
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url);
    // www.google.com is "G", not "W" — every tile showed W
    // before this (Erin, 2026-12-23).
    let host = host.strip_prefix("www.").unwrap_or(host);
    host.chars()
        .next()
        .or_else(|| title.chars().next())
        .unwrap_or('?')
        .to_ascii_uppercase()
}

/// Open the OS file chooser for a custom favicon image
/// (follow-up UI work, 2026-11-27): `rfd`'s async dialog
/// (portal on Linux), filtered to image files. `None` is a
/// cancel; `Some(Err(..))` is a file that would not decode
/// (wrong format, corrupt, or absurdly large — the decode
/// limits reject it before pixels are allocated).
async fn pick_favicon_file() -> Option<Result<(Vec<u8>, pluto_paint::DecodedImage), String>> {
    let picked = rfd::AsyncFileDialog::new()
        .add_filter(
            "Images",
            &["png", "jpg", "jpeg", "gif", "webp", "ico", "svg", "bmp"],
        )
        .pick_file()
        .await?;
    let bytes = picked.read().await;
    match pluto_paint::decode_image(&bytes) {
        Ok(decoded) => Some(Ok((bytes, decoded))),
        Err(e) => Some(Err(e.to_string())),
    }
}

/// The Save As file picker (Record 138, M10 Rec 4): the OS
/// save dialog, prefilled with the prompt's filename, in the
/// default download folder. `None` means the user cancelled
/// (the prompt dialog stays open).
async fn pick_download_path(filename: &str) -> Option<std::path::PathBuf> {
    let dest_dir = crate::downloads::DownloadManager::default_download_dir();
    let mut dialog = rfd::AsyncFileDialog::new().set_file_name(filename);
    if let Some(dir) = dest_dir {
        dialog = dialog.set_directory(dir);
    }
    dialog.save_file().await.map(|picked| picked.path().to_path_buf())
}
pub fn bookmarks_bar_entries(store: &BookmarkStore) -> Vec<BarEntry> {
    store
        .entries()
        .iter()
        .map(|entry| match entry {
            BookmarkEntry::Bookmark(bookmark) => BarEntry::Bookmark {
                title: bookmark.title.clone(),
                url: bookmark.url.clone(),
            },
            BookmarkEntry::Folder(folder) => BarEntry::Folder {
                id: folder.id.clone(),
                name: folder.name.clone(),
            },
        })
        .collect()
}

/// Parse the dialog's tags field: split on commas, trim each
/// tag, drop empties, dedupe preserving first-seen order
/// (bookmarks round, 2026-11-28).
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for part in text.split(',') {
        let tag = part.trim().to_string();
        if !tag.is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// Toggle one tag in the dialog's tags field: append it when
/// absent, remove it when present, keeping the field a
/// comma-separated list (bookmarks round, 2026-11-28).
fn toggle_tag_in_text(text: &str, tag: &str) -> String {
    let mut tags = parse_tags(text);
    if let Some(pos) = tags.iter().position(|t| t == tag) {
        tags.remove(pos);
    } else {
        tags.push(tag.to_string());
    }
    tags.join(", ")
}

/// Shorten `s` to at most `max_chars` characters for a bar button
/// (bookmark titles are URLs, and a long one would push the rest
/// of the bar off-screen).
fn ellipsize(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Format a byte count for a network row (Stage 20, M9 stage 5).
fn fmt_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Format a duration for a network row (Stage 20, M9 stage 5):
/// whole ms under a second, two-decimal seconds above.
fn fmt_ms(d: std::time::Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 1.0 {
        "<1 ms".to_string()
    } else if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.2} s", ms / 1000.0)
    }
}

/// The destination label for a network row / detail (Stage 20,
/// M9 stage 5).
fn destination_label(d: Destination) -> &'static str {
    match d {
        Destination::Document => "Document",
        Destination::Stylesheet => "Stylesheet",
        Destination::Script => "Script",
        Destination::Image => "Image",
        Destination::Font => "Font",
        Destination::Fetch => "Fetch",
        Destination::Audio => "Audio",
        Destination::Video => "Video",
        Destination::WebSocket => "WebSocket",
        Destination::Stream => "Stream",
        Destination::Other => "Other",
        Destination::Iframe => "Iframe",
    }
}

/// A waterfall bar's waiting segment (Stage 20, M9 stage 5):
/// a solid accent block, 8px tall, no radius — start → TTFB.
fn waterfall_wait_style(theme: &cosmic::Theme) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::Background;
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(crate::shell_theme::accent(theme))),
        ..Default::default()
    }
}

/// A waterfall bar's body segment (Stage 20, M9 stage 5): the
/// same accent at 45% alpha — TTFB → end. One bar, two phases.
fn waterfall_body_style(theme: &cosmic::Theme) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::Background;
    let mut color = crate::shell_theme::accent(theme);
    color.a = 0.45;
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(color)),
        ..Default::default()
    }
}

/// Which theme button a 4.0px-radius shell button is based on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SmallButtonBase {
    /// The plain button (the bookmark dialog's favicon button).
    Standard,
    /// The plain text button (menu items, bookmarks bar, list panels).
    Text,
    /// The accent (suggested) button — the nav bar's Go button.
    Suggested,
}

impl SmallButtonBase {
    fn class(self) -> cosmic::theme::Button {
        match self {
            SmallButtonBase::Standard => cosmic::theme::Button::Standard,
            SmallButtonBase::Text => cosmic::theme::Button::Text,
            SmallButtonBase::Suggested => cosmic::theme::Button::Suggested,
        }
    }
}

/// A `Button::Custom` style that looks exactly like the theme's
/// `base` button but with the shell's 4.0px radius (UI round,
/// 2026-11-27). `selected` is baked in — the Custom closures do
/// not receive it.
fn small_button_style(base: SmallButtonBase, selected: bool) -> cosmic::theme::Button {
    use cosmic::iced::core::border::Radius;
    use cosmic::widget::button::Style as ButtonStyle;
    let radius = Radius::from(SHELL_RADIUS);
    cosmic::theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::active(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            style
        }),
        disabled: Box::new(move |theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::disabled(
                    theme,
                    &base.class(),
                );
            style.border_radius = radius;
            style
        }),
        hovered: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::hovered(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            style
        }),
        pressed: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::pressed(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            style
        }),
    }
}

/// A `Button::Custom` style that looks exactly like the theme's
/// round icon button (`Button::Icon`) but paints its icon (and
/// text) in the accent while hovered (record 72,
/// Joel-confirmed: adhere to libcosmic colours — the accent is
/// `Vibrant Blue` `#0339F8` (Joel override, record 74 — same as the glow), read via
/// `shell_theme::accent`). Idle is the plain
/// Icon style, bit for bit: the icon colour stays `None`, so
/// the icon falls back to the theme's icon colour. Pressed and
/// disabled delegate unchanged. Used by the nav row's round
/// icon buttons (Back, Forward, Reload, Home, Go, star,
/// hamburger).
fn icon_button_style() -> cosmic::theme::Button {
    use cosmic::widget::button::Style as ButtonStyle;
    cosmic::theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            <cosmic::Theme as cosmic::widget::button::Catalog>::active(
                theme,
                focused,
                false,
                &cosmic::theme::Button::Icon,
            )
        }),
        disabled: Box::new(move |theme| {
            <cosmic::Theme as cosmic::widget::button::Catalog>::disabled(
                theme,
                &cosmic::theme::Button::Icon,
            )
        }),
        hovered: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::hovered(
                    theme,
                    focused,
                    false,
                    &cosmic::theme::Button::Icon,
                );
            let accent = crate::shell_theme::accent(theme);
            style.icon_color = Some(accent);
            style.text_color = Some(accent);
            style
        }),
        pressed: Box::new(move |focused, theme| {
            <cosmic::Theme as cosmic::widget::button::Catalog>::pressed(
                theme,
                focused,
                false,
                &cosmic::theme::Button::Icon,
            )
        }),
    }
}

/// A `Button::Custom` style like the nav icons' `Button::Icon`
/// for the header tab strip's "+" new-tab button
/// (record 110; icon glyph since record 158): the plus is
/// white idle and the accent
/// `#0339F8` while hovered (Joel, 2026-11-30: white plus icon,
/// blue on hover), resolved through
/// `shell_theme::plus_glyph_color` so the palette stays in one
/// place. Pressed and disabled delegate unchanged.
fn plus_button_style() -> cosmic::theme::Button {
    use cosmic::iced::core::border::Radius;
    use cosmic::widget::button::Style as ButtonStyle;
    let radius = Radius::from(SHELL_RADIUS);
    cosmic::theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::active(
                    theme,
                    focused,
                    false,
                    &cosmic::theme::Button::Icon,
                );
            style.border_radius = radius;
            let glyph = crate::shell_theme::plus_glyph_color(theme, false);
            style.icon_color = Some(glyph);
            style.text_color = Some(glyph);
            style
        }),
        disabled: Box::new(move |theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::disabled(
                    theme,
                    &cosmic::theme::Button::Icon,
                );
            style.border_radius = radius;
            style
        }),
        hovered: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::hovered(
                    theme,
                    focused,
                    false,
                    &cosmic::theme::Button::Icon,
                );
            style.border_radius = radius;
            let glyph = crate::shell_theme::plus_glyph_color(theme, true);
            style.icon_color = Some(glyph);
            style.text_color = Some(glyph);
            style
        }),
        pressed: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::pressed(
                    theme,
                    focused,
                    false,
                    &cosmic::theme::Button::Icon,
                );
            style.border_radius = radius;
            style
        }),
    }
}

/// A `Button::Custom` style like `small_button_style(base,
/// selected)` — the shared helper is NOT touched — but with
/// the icon/text in the theme accent while hovered (record 72).
/// Idle, pressed, and disabled are the plain `base` style,
/// bit for bit. Used where a small text button carries an
/// icon: the bookmarks-bar folder chip (its folder icon goes
/// accent on hover; the chip label goes with it, since the
/// button has one text colour) and the "×" close buttons in
/// the tab flyout and the DevTools style rows.
fn accent_hover_button_style(
    base: SmallButtonBase,
    selected: bool,
) -> cosmic::theme::Button {
    use cosmic::iced::core::border::Radius;
    use cosmic::widget::button::Style as ButtonStyle;
    let radius = Radius::from(SHELL_RADIUS);
    cosmic::theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::active(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            style
        }),
        disabled: Box::new(move |theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::disabled(
                    theme,
                    &base.class(),
                );
            style.border_radius = radius;
            style
        }),
        hovered: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::hovered(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            let accent = crate::shell_theme::accent(theme);
            style.icon_color = Some(accent);
            style.text_color = Some(accent);
            style
        }),
        pressed: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::pressed(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            style
        }),
    }
}

/// A `Button::Custom` style like `small_button_style(base,
/// selected)` — again, the shared helper is NOT touched — but
/// with a white base and theme-accent hover (record 72,
/// Joel-confirmed): idle icon/text are the palette's
/// `neutral_10` white, hovered (and pressed, while the pointer
/// is held over it) are the theme accent, disabled is the
/// plain `base` style. Used ONLY by the bookmarks-bar
/// delete/edit/add controls: the edit-mode "×" on every chip,
/// the pencil toggle, and the "Add bookmark" / "Add bookmark
/// here" context-menu items.
fn bookmarks_bar_control_style(
    base: SmallButtonBase,
    selected: bool,
) -> cosmic::theme::Button {
    use cosmic::iced::core::border::Radius;
    use cosmic::widget::button::Style as ButtonStyle;
    let radius = Radius::from(SHELL_RADIUS);
    cosmic::theme::Button::Custom {
        active: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::active(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            let white = crate::shell_theme::white(theme);
            style.icon_color = Some(white);
            style.text_color = Some(white);
            style
        }),
        disabled: Box::new(move |theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::disabled(
                    theme,
                    &base.class(),
                );
            style.border_radius = radius;
            style
        }),
        hovered: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::hovered(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            let accent = crate::shell_theme::accent(theme);
            style.icon_color = Some(accent);
            style.text_color = Some(accent);
            style
        }),
        pressed: Box::new(move |focused, theme| {
            let mut style: ButtonStyle =
                <cosmic::Theme as cosmic::widget::button::Catalog>::pressed(
                    theme,
                    focused,
                    selected,
                    &base.class(),
                );
            style.border_radius = radius;
            let accent = crate::shell_theme::accent(theme);
            style.icon_color = Some(accent);
            style.text_color = Some(accent);
            style
        }),
    }
}

/// A `TextInput::Custom` style that looks exactly like the theme's
/// default input but with the shell's 4.0px radius (UI round,
/// 2026-11-27): the URL bar.
fn small_text_input_style() -> cosmic::theme::TextInput {
    use cosmic::iced::core::border::Radius;
    use cosmic::widget::text_input::Appearance;
    let radius = Radius::from(SHELL_RADIUS);
    cosmic::theme::TextInput::Custom {
        active: Box::new(move |theme| {
            let mut appearance: Appearance =
                <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::active(
                    theme,
                    &cosmic::theme::TextInput::Default,
                );
            appearance.border_radius = radius;
            appearance
        }),
        error: Box::new(move |theme| {
            let mut appearance: Appearance =
                <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::error(
                    theme,
                    &cosmic::theme::TextInput::Default,
                );
            appearance.border_radius = radius;
            appearance
        }),
        hovered: Box::new(move |theme| {
            // Address-bar hover (Joel, 2026-11-30): the bar goes
            // from its darker idle grey to a LIGHT grey on hover.
            // The theme default does not do this — it keeps the
            // idle background and only turns the BORDER accent
            // blue — so override both: the theme's hover surface
            // (`component.hover`, the sanctioned hover grey) for
            // the background, and the neutral divider for the
            // border. No blue anywhere on hover: blue is
            // load-only (the glow).
            let component = &theme.current_container().component;
            let mut appearance: Appearance =
                <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::hovered(
                    theme,
                    &cosmic::theme::TextInput::Default,
                );
            appearance.background = cosmic::iced::core::Background::Color(
                cosmic::iced::core::Color::from(component.hover),
            );
            appearance.border_color = cosmic::iced::core::Color::from(component.divider);
            appearance.border_radius = radius;
            appearance
        }),
        focused: Box::new(move |theme| {
            // Address-bar focus (Joel, 2026-11-30): NO blue on
            // focus either — the theme default draws a 2px accent
            // border with a 2px offset (the cyan outline Joel saw
            // in the video while typing). Neutral treatment
            // instead: the same light-grey hover background, a
            // neutral divider border, and no offset ring.
            let component = &theme.current_container().component;
            let mut appearance: Appearance =
                <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::focused(
                    theme,
                    &cosmic::theme::TextInput::Default,
                );
            appearance.background = cosmic::iced::core::Background::Color(
                cosmic::iced::core::Color::from(component.hover),
            );
            appearance.border_color = cosmic::iced::core::Color::from(component.divider);
            appearance.border_offset = None;
            appearance.border_radius = radius;
            appearance
        }),
        disabled: Box::new(move |theme| {
            let mut appearance: Appearance =
                <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::disabled(
                    theme,
                    &cosmic::theme::TextInput::Default,
                );
            appearance.border_radius = radius;
            appearance
        }),
    }
}


/// Address-bar gradient fill (Erin, 2026-12-21): instead of a
/// ring circling the bar, the bar itself fills with the mockup
/// active-tab gradient (Vibrant Blue -> Violet -> Turquoise)
/// while a page loads, then returns to white when loaded.
/// `strength` 0.0 = white/dark text (loaded), 1.0 = full
/// gradient/white text; in between blends every stop toward
/// white so GlowTick's fade is a smooth return to white.
fn address_bar_style(strength: f32) -> cosmic::theme::TextInput {
    use cosmic::iced::core::{Background, Color, border::Radius, gradient::Linear};
    use cosmic::widget::text_input::Appearance;
    let strength = strength.clamp(0.0, 1.0);
    let radius = Radius::from(SHELL_RADIUS);
    let blend = move |c: Color| Color {
        r: 1.0 + (c.r - 1.0) * strength,
        g: 1.0 + (c.g - 1.0) * strength,
        b: 1.0 + (c.b - 1.0) * strength,
        a: 1.0,
    };
    // Text flips dark -> white as the fill saturates.
    let ink = {
        let t = ((strength - 0.25) / 0.5).clamp(0.0, 1.0);
        Color { r: 0.06 + 0.94 * t, g: 0.06 + 0.94 * t, b: 0.08 + 0.92 * t, a: 1.0 }
    };
    let make = move |theme: &cosmic::Theme| {
        let mut appearance: Appearance =
            <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::active(
                theme,
                &cosmic::theme::TextInput::Default,
            );
        appearance.background = if strength <= 0.0 {
            Background::Color(Color::WHITE)
        } else {
            Background::Gradient(
                Linear::new(std::f32::consts::FRAC_PI_2)
                    .add_stop(0.0, blend(Color::from_rgb8(0x03, 0x39, 0xf8)))
                    .add_stop(0.55, blend(Color::from_rgb8(0x8f, 0x00, 0xff)))
                    .add_stop(1.0, blend(Color::from_rgb8(0x40, 0xe0, 0xd0)))
                    .into(),
            )
        };
        appearance.text_color = Some(ink);
        appearance.placeholder_color = ink;
        appearance.icon_color = Some(ink);
        appearance.border_radius = radius;
        appearance.border_offset = None;
        appearance
    };
    cosmic::theme::TextInput::Custom {
        active: Box::new(make),
        error: Box::new(make),
        hovered: Box::new(make),
        focused: Box::new(make),
        disabled: Box::new(make),
    }
}

/// A floating tab chip's container style: the theme's component
/// background, a 4.0px radius, a 1px divider border (2px accent
/// when active), and a drop shadow so the chip stays readable
/// floating over any page (UI round, 2026-11-27).
///
/// Record 134: a frozen tab's background is solid freeze blue
/// (`address_glow::GLOW_BLUE`, Pluto's accent `#0339F8`) — the
/// whole chip is filled, not just a glow or an accent edge, so a
/// frozen tab is unmistakable at a glance. The white title, the
/// favicon, and the close × sit on top of the fill. The border
/// rule is unchanged (2px accent when active, 1px divider
/// otherwise); the active tab's outline IS that 2px accent
/// border (record 136: the AddressGlow ring record 134 stacked
/// under the chip is gone — a plain blue outline, no glow).
fn tab_chip_style(
    theme: &cosmic::Theme,
    active: bool,
    frozen: bool,
) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::{Border, Color, Shadow, Vector, border::Radius};
    let component = &theme.current_container().component;
    // Record 142: the background comes from
    // `tab_chip_background` (shared with the title fade), so
    // the two can never drift apart. The border depends only
    // on active: 2 px accent for the active tab, 1 px divider
    // otherwise — frozen or not.
    cosmic::iced::widget::container::Style {
        background: Some(tab_chip_fill(theme, active, frozen)),
        border: Border {
            radius: Radius::from(SHELL_RADIUS),
            width: if active { 2.0 } else { 1.0 },
            color: if active {
                crate::shell_theme::accent(theme)
            } else {
                Color::from(component.divider)
            },
        },
        shadow: Shadow {
            color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.35,
            },
            offset: Vector::new(0.0, 2.0),
            blur_radius: 8.0,
        },
        ..Default::default()
    }
}

/// The frozen tab's fill (record 110): a translucent `#0339F8`
/// wash over the whole page area, no radius, no border, no
/// shadow — the frozen page's shape stays faintly visible under
/// it. `alpha` comes from `frozen::frozen_fill_alpha`.
fn frozen_fill_style(alpha: f32) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::{Background, Border, Color, Shadow, Vector, border::Radius};
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(Color::from_rgba(
            62.0 / 255.0,
            136.0 / 255.0,
            1.0,
            alpha,
        ))),
        border: Border {
            radius: Radius::from(0.0),
            width: 0.0,
            color: Color::TRANSPARENT,
        },
        shadow: Shadow {
            color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            offset: Vector::new(0.0, 0.0),
            blur_radius: 0.0,
        },
        ..Default::default()
    }
}

/// The bookmarks bar's container style: the theme's component
/// background as a flat 30px strip, no radius, no border, no
/// shadow (UI round, 2026-11-27) — the bar reads like the
/// mockup's dark strip; the bottom divider in `view` is its
/// lower edge.
fn bookmarks_bar_style(theme: &cosmic::Theme) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::{Background, Border, Color, Shadow, Vector, border::Radius};
    let component = &theme.current_container().component;
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(Color::from(component.base))),
        border: Border {
            radius: Radius::from(0.0),
            width: 0.0,
            color: Color::from(component.divider),
        },
        shadow: Shadow {
            color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            offset: Vector::new(0.0, 0.0),
            blur_radius: 0.0,
        },
        ..Default::default()
    }
}

/// The address bar's geometry (Stage 21, M9 stage 6): the
/// DevTools dropdown is exactly as wide as the address bar and
/// starts at its left edge — Joel's mockup direction, not the
/// full page width. The nav row is `padding 8`, `spacing 8`,
/// four round icon buttons (Back, Forward, Reload, Home), the
/// Fill address bar, then two more icon buttons (star,
/// hamburger) — so the bar starts after 4 buttons + 4 gaps and
/// spans the window minus the padding, the 6 buttons, and the 6
/// gaps. A pure function over layout constants: if the nav row
/// or the theme density changes, this must change with it.
fn address_bar_geometry(window_width: f32) -> (f32, f32) {
    let left = NAV_BAR_PADDING + 4.0 * NAV_ICON_BUTTON_WIDTH + 4.0 * NAV_BAR_SPACING;
    let width = window_width
        - 2.0 * NAV_BAR_PADDING
        - 6.0 * NAV_ICON_BUTTON_WIDTH
        - 6.0 * NAV_BAR_SPACING;
    (left, width.max(0.0))
}

/// The DevTools dropdown's container style (Stage 21): the menu
/// panel's style with a semi-transparent background — the
/// component colour at [`DEVTOOLS_PANEL_ALPHA`], the same 1px
/// divider border and drop shadow. Only the background carries
/// alpha: text and icons render fully opaque on top of it.
fn devtools_panel_style(theme: &cosmic::Theme) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::{Background, Border, Color, Shadow, Vector, border::Radius};
    let component = &theme.current_container().component;
    let mut base = Color::from(component.base);
    base.a = DEVTOOLS_PANEL_ALPHA;
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(base)),
        border: Border {
            radius: Radius::from(SHELL_RADIUS),
            width: 1.0,
            color: Color::from(component.divider),
        },
        shadow: Shadow {
            color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.30,
            },
            offset: Vector::new(0.0, 4.0),
            blur_radius: 16.0,
        },
        ..Default::default()
    }
}

/// The DevTools resize handle's style (Stage 21): a divider
/// bar, full width, 6px tall.
fn devtools_resize_handle_style(
    theme: &cosmic::Theme,
) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::{Background, Color};
    let component = &theme.current_container().component;
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(Color::from(component.divider))),
        ..Default::default()
    }
}

/// One parsed JS stack frame (Stage 21, M9 stage 6): the
/// structured form of an `Exception::stack()` line — `at f
/// (file:line:col)` or `at file:line:col`. rquickjs exposes only
/// the formatted string, no frame API, so the shell parses it
/// (the same frame shape `pluto-js`'s `parse_error_location`
/// reads on the tab thread).
#[derive(Debug, Clone, PartialEq, Eq)]
struct StackFrame {
    function: Option<String>,
    file: String,
    line: u32,
    col: u32,
}

/// Parse a JS exception string into its message and its stack
/// frames (Stage 21): the first line is the message (a leading
/// `JS exception: ` prefix is stripped); each following `at ...`
/// line becomes a frame. Lines that do not parse as frames are
/// dropped — the caller renders the raw string when no frames
/// parse at all.
fn parse_stack_frames(text: &str) -> (String, Vec<StackFrame>) {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    let message = first
        .strip_prefix("JS exception: ")
        .unwrap_or(first)
        .to_string();
    let mut frames = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        let Some(frame) = trimmed.strip_prefix("at ") else {
            continue;
        };
        if let Some(parsed) = parse_stack_frame(frame) {
            frames.push(parsed);
        }
    }
    (message, frames)
}

/// Parse one `at ...` frame: `name (file:line:col)` or
/// `file:line:col`. The location is the last `(...)` group, or
/// the whole frame when there is none.
fn parse_stack_frame(frame: &str) -> Option<StackFrame> {
    let (function, loc) = if let Some(open) = frame.rfind('(')
        && let Some(close) = frame.rfind(')')
        && close > open
    {
        let name = frame[..open].trim();
        (
            if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            },
            &frame[open + 1..close],
        )
    } else {
        (None, frame)
    };
    let (file, line, col) = parse_frame_location(loc)?;
    Some(StackFrame {
        function,
        file,
        line,
        col,
    })
}

/// Split a `file:line:col` location. The file may itself contain
/// colons (a URL), so the line and column are the last two
/// colon-separated parts, both numbers.
fn parse_frame_location(loc: &str) -> Option<(String, u32, u32)> {
    let mut parts = loc.rsplitn(3, ':');
    let col: u32 = parts.next()?.parse().ok()?;
    let line: u32 = parts.next()?.parse().ok()?;
    let file = parts.next()?;
    if file.is_empty() {
        return None;
    }
    Some((file.to_string(), line, col))
}

/// One console line's rows (Stage 21, M9 stage 6): a plain line
/// renders as one row per physical line; a JS exception renders
/// as its message row plus one indented, smaller row per parsed
/// stack frame — the structured view of `Exception::stack()`.
/// A message whose stack does not parse falls back to the raw
/// lines, as before. Render-only: the frames are not clickable
/// (no source viewer exists yet).
fn console_line_rows<'a>(level: &'a str, message: &'a str) -> Vec<Element<'a, Message>> {
    let mut rows = Vec::new();
    if message.contains('\n') {
        let (text, frames) = parse_stack_frames(message);
        if !frames.is_empty() {
            let first = if level.is_empty() {
                text
            } else {
                format!("{level}: {text}")
            };
            rows.push(widget::text(first).size(12).into());
            for frame in frames {
                let rendered = match &frame.function {
                    Some(name) => {
                        format!("at {name} ({}:{}:{})", frame.file, frame.line, frame.col)
                    }
                    None => format!("at {}:{}:{}", frame.file, frame.line, frame.col),
                };
                rows.push(
                    widget::container(widget::text(rendered).size(11))
                        .padding(cosmic::iced::core::Padding {
                            top: 0.0,
                            right: 0.0,
                            bottom: 0.0,
                            left: 16.0,
                        })
                        .into(),
                );
            }
            return rows;
        }
    }
    let shown = if level.is_empty() {
        message.to_string()
    } else {
        format!("{level}: {message}")
    };
    for line in shown.lines() {
        rows.push(widget::text(line.to_string()).size(12).into());
    }
    if rows.is_empty() {
        rows.push(widget::text(String::new()).size(12).into());
    }
    rows
}

/// A menu / list panel's container style: the theme's component
/// background, a 4.0px radius, a 1px divider border, and a drop
/// shadow (UI round, 2026-11-27).
/// The floating status overlay's text, or `None` when it
/// should disappear (Erin, 2026-12-18, Firefox-style): shown
/// while a load/download is in flight or the status is a
/// failure/notice; hidden once the page has loaded. The
/// sandbox suffix (record 125) and non-default zoom (record
/// 141) ride along while the overlay is up, but never keep it
/// up alone: on-box 2026-12-20 the overlay sat bottom-left
/// the whole session (a degraded-sandbox suffix is a
/// session-long state, so "always show, alone if need be"
/// turned the Firefox overlay into the pinned status bar it
/// replaced). No main text, no overlay.
fn status_overlay_text(
    progress: Option<(u64, Option<u64>)>,
    download_summary: Option<String>,
    status: &str,
    sandbox_suffix: Option<String>,
    zoom_percent: Option<String>,
) -> Option<String> {
    let main = match progress {
        Some((received, Some(total))) => {
            Some(format!("Loading… {received} / {total} bytes"))
        }
        Some((received, None)) => Some(format!("Loading… {received} bytes")),
        None => match download_summary {
            Some(summary) => Some(summary),
            None => {
                // "Download:" is the save prompt, "Downloading"
                // is in flight. NOT bare "Download": the
                // terminal statuses "Downloaded …", "Download
                // failed: …" and "Download cancelled …" matched
                // that prefix and pinned the overlay forever.
                let transient = status.starts_with("Loading")
                    || status.starts_with("Downloading")
                    || status.starts_with("Download:")
                    || status.starts_with("Failed")
                    || status.starts_with("Could not")
                    || status.starts_with("Tab frozen")
                    || status.starts_with("Renderer crashed");
                transient.then(|| status.to_string())
            }
        },
    };
    // Suffix/zoom are riders, not reasons: without a main
    // (loading/download/failure) text the overlay is gone,
    // however degraded the sandbox or off-default the zoom.
    let main = main?;
    let mut parts: Vec<String> = vec![main];
    if let Some(suffix) = sandbox_suffix {
        parts.push(suffix);
    }
    if let Some(zoom) = zoom_percent {
        parts.push(format!("Zoom {zoom}"));
    }
    Some(parts.join(" — "))
}

/// The status overlay panel: the theme component colour at
/// ~70% alpha (semi-translucent, Firefox-style), hairline
/// divider border, shell radius. Text stays opaque.
fn status_overlay_style(theme: &cosmic::Theme) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::{Background, Border, Color, border::Radius};
    let component = &theme.current_container().component;
    let mut base = Color::from(component.base);
    base.a = 0.70;
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(base)),
        border: Border {
            radius: Radius::from(SHELL_RADIUS),
            width: 1.0,
            color: Color::from(component.divider),
        },
        ..Default::default()
    }
}

fn panel_container_style(theme: &cosmic::Theme) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::{Background, Border, Color, Shadow, Vector, border::Radius};
    let component = &theme.current_container().component;
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(Color::from(component.base))),
        border: Border {
            radius: Radius::from(SHELL_RADIUS),
            width: 1.0,
            color: Color::from(component.divider),
        },
        shadow: Shadow {
            color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.30,
            },
            offset: Vector::new(0.0, 4.0),
            blur_radius: 16.0,
        },
        ..Default::default()
    }
}

/// The suggestion dropdown's panel (round B): the list
/// panels' component background and shadow, with a Bright &
/// Cool vibrant-blue border tying it to the address bar it
/// hangs from.
fn suggestion_panel_style(theme: &cosmic::Theme) -> cosmic::iced::widget::container::Style {
    use cosmic::iced::core::{Background, Border, Color, Shadow, Vector, border::Radius};
    let component = &theme.current_container().component;
    cosmic::iced::widget::container::Style {
        background: Some(Background::Color(Color::from(component.base))),
        border: Border {
            radius: Radius::from(SHELL_RADIUS),
            width: 1.0,
            color: crate::shell_theme::accent(theme),
        },
        shadow: Shadow {
            color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.30,
            },
            offset: Vector::new(0.0, 4.0),
            blur_radius: 16.0,
        },
        ..Default::default()
    }
}

/// One suggestion row (round B): plain at rest, a violet
/// wash on hover, and the keyboard-highlighted row filled
/// Bright & Cool indigo (its title/URL text colours flip in
/// the view, where the text widgets are built).
fn suggestion_row_style(highlighted: bool) -> cosmic::theme::Button {
    use cosmic::iced::core::{Background, border::Radius};
    use cosmic::widget::button::Style as ButtonStyle;
    let radius = Radius::from(SHELL_RADIUS);
    let row = move |background: Option<Background>| ButtonStyle {
        background,
        border_radius: radius,
        ..Default::default()
    };
    cosmic::theme::Button::Custom {
        active: Box::new(move |_focused, _theme| {
            row(highlighted.then(|| {
                Background::Color(crate::shell_theme::indigo())
            }))
        }),
        disabled: Box::new(move |_theme| row(None)),
        hovered: Box::new(move |_focused, _theme| {
            if highlighted {
                row(Some(Background::Color(crate::shell_theme::indigo())))
            } else {
                let mut wash = crate::shell_theme::violet();
                wash.a = 0.18;
                row(Some(Background::Color(wash)))
            }
        }),
        pressed: Box::new(move |_focused, _theme| {
            row(Some(Background::Color(crate::shell_theme::indigo())))
        }),
    }
}

/// One Network-tab row's summary line (Stage 20, M9 stage 5):
/// method, status, truncated URL, bytes, total. A free function
/// (not inline in the view) so the shell tests can assert what
/// a row shows for each outcome without rendering widgets.
fn network_row_summary(record: &crate::broker::NetworkRecord) -> String {
    let status = match &record.outcome {
        crate::broker::NetworkOutcome::Done => record
            .status
            .map(|s| s.to_string())
            .unwrap_or_else(|| "—".to_string()),
        crate::broker::NetworkOutcome::InFlight => "…".to_string(),
        crate::broker::NetworkOutcome::Error { .. } => "ERR".to_string(),
        crate::broker::NetworkOutcome::Cancelled { .. } => "—".to_string(),
    };
    format!(
        "{:<6} {:>4}  {}  ·  {}  ·  {}",
        record.method,
        status,
        ellipsize(&record.url, 44),
        fmt_bytes(record.bytes_received),
        fmt_ms(record.total()),
    )
}

/// The Network tab's selected row, resolved against the rows
/// the view is showing (Stage 20, M9 stage 5): the selection
/// holds (tab, request), so a switch to another tab hides the
/// detail instead of showing the wrong tab's row, and a
/// selection whose row was evicted or cleared resolves to
/// nothing (the view falls back to the hint). A free function
/// so the shell tests can drive the lookup directly.
fn selected_network_record(
    records: &[crate::broker::NetworkRecord],
    selected: Option<(u64, u64)>,
    tab_id: u64,
) -> Option<&crate::broker::NetworkRecord> {
    selected.and_then(|(t, id)| {
        if t == tab_id {
            records.iter().find(|r| r.request_id == id)
        } else {
            None
        }
    })
}


/// The hamburger menu's items, in order. The menu lists ONLY
/// items with a working backend behind them (Joel's rule): each
/// entry here names an action the shell really performs —
/// History opens the session-history list, New Tab opens a tab
/// in this window (Stage 11 Rec 4), New Window spawns a second
/// Pluto process, Settings opens the Settings page in a tab
/// (settings-as-a-tab-page, 2026-11-29), DevTools opens the console panel (Stage
/// 17, M9 stages 1–2). Downloads opens the downloads list
/// (Record 138, M9 Rec 4 — prompt + sink + list landed
/// together, so the menu item is no longer forbidden). Find in
/// Page opens the find bar (Record 140, M10 Rec 6 — Ctrl+F
/// without the menu).
/// Bookmarks used to open the bookmark list panel here; the
/// entry was removed 2026-11-28 (Joel) and the panel with it —
/// bookmarks live on the bookmarks bar and in the add/edit
/// dialog. Zoom is listed (Record 141, M10 Rec 7 — the backend
/// landed with it: the worker lays out at the CSS viewport and
/// the paint list scales to device px). Nothing else from the
/// reference screenshot qualifies (no sync / profiles /
/// passwords / extensions / print / save-page / translate
/// backend, and Porn Mode is M12, not built), so none of it is
/// listed. No shortcuts are shown next to the items: none of
/// the screenshot's shortcuts are wired.
pub fn menu_items() -> &'static [&'static str] {
    &[
        "History",
        "New Tab",
        "New Window",
        "Settings",
        "DevTools",
        "Downloads",
        "Find in Page",
        "Zoom In",
        "Zoom Out",
        "Reset Zoom",
    ]
}

/// The theme preference (settings round, 2026-11-28):
/// follow the OS, or force light / dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePref {
    /// Follow the OS theme (the default).
    #[default]
    System,
    /// Force the light theme.
    Light,
    /// Force the dark theme.
    Dark,
}

impl ThemePref {
    /// The persisted key for this preference.
    pub fn key(self) -> &'static str {
        match self {
            ThemePref::System => "system",
            ThemePref::Light => "light",
            ThemePref::Dark => "dark",
        }
    }

    /// The preference from a persisted key (`None` = unknown key).
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "system" => Some(ThemePref::System),
            "light" => Some(ThemePref::Light),
            "dark" => Some(ThemePref::Dark),
            _ => None,
        }
    }

    /// The label the Settings page shows.
    pub fn label(self) -> &'static str {
        match self {
            ThemePref::System => "System default",
            ThemePref::Light => "Light",
            ThemePref::Dark => "Dark",
        }
    }

    /// All preferences, in dialog order.
    pub fn all() -> [ThemePref; 3] {
        [ThemePref::Light, ThemePref::Dark, ThemePref::System]
    }
}

/// Whether the theme preference means dark right now: a
/// forced preference decides; System asks the OS.
fn theme_pref_is_dark(pref: ThemePref) -> bool {
    match pref {
        ThemePref::System => cosmic::theme::is_dark(),
        ThemePref::Light => false,
        ThemePref::Dark => true,
    }
}

/// The shell's small preferences: which parts of the shell are
/// visible and how it behaves, persisted across restarts in
/// `preferences.json` in the profile dir (bookmarks round,
/// 2026-11-28; theme / homepage / search provider / tab
/// placement added by the settings round, 2026-11-28). The file
/// is read on startup and rewritten whenever a preference
/// changes; a missing or corrupt file means defaults, and a
/// file from an older version (fewer keys) loads with defaults
/// for the missing ones — never a failed launch.
#[derive(Debug, Clone)]
struct ShellPrefs {
    show_bookmarks_bar: bool,
    theme: ThemePref,
    homepage: String,
    welcome_seen: bool,
    newtab_tiles: Vec<NewTabTile>,
    newtab_removed: Vec<String>,
    search_provider: page::SearchProvider,
    /// The DevTools panel's height fraction (Stage 21, M9
    /// stage 6): 0.45 of the window height by default.
    devtools_height_frac: f32,
    /// The DevTools panel's last view (Stage 21).
    devtools_view: DevToolsView,
    /// The window's last saved geometry (record 135): the
    /// floating size + position and whether the window was
    /// maximised when it closed. `None` on a first run (or an
    /// old prefs file) — the window opens maximised instead.
    window_geometry: Option<WindowGeometry>,
    /// Whether wheel scrolling is reversed (record 143, M10
    /// Rec 8): wheel up scrolls down, the natural-scrolling
    /// direction. Off by default — an old prefs file without
    /// the key loads as off, so existing behaviour is
    /// unchanged unless Joel turns it on.
    reverse_scrolling: bool,
    /// Record 171 (no-JS mode): whether new tabs run
    /// JavaScript. On by default — an old prefs file without
    /// the key loads as on.
    javascript: bool,
    /// Record 174: User-Agent mode key + per-host overrides.
    /// Missing keys (old prefs) load as Pluto / none.
    user_agent: String,
    user_agent_overrides: String,
    user_agent_random: bool,
    user_agent_override_domain: bool,
    /// The profile dir these prefs loaded from (record
    /// 173); saves write there, never to whatever `HOME`
    /// resolves to at save time. `None` until first save
    /// binds it. Not persisted, not compared.
    profile_dir: Option<std::path::PathBuf>,
    /// The prefs as loaded / last saved (record 173): a
    /// save replays only fields changed against this
    /// baseline over the file currently on disk. `None`
    /// for a hand-built value — every field is an upsert.
    /// Not persisted, not compared.
    baseline: Option<Box<ShellPrefs>>,
}

/// Preference equality is field equality; the record-173
/// persistence binding (`profile_dir` / `baseline`) is not
/// part of the value.
impl PartialEq for ShellPrefs {
    fn eq(&self, other: &Self) -> bool {
        self.show_bookmarks_bar == other.show_bookmarks_bar
            && self.theme == other.theme
            && self.homepage == other.homepage
            && self.welcome_seen == other.welcome_seen
            && self.newtab_tiles == other.newtab_tiles
            && self.newtab_removed == other.newtab_removed
            && self.search_provider == other.search_provider
            && self.devtools_height_frac == other.devtools_height_frac
            && self.devtools_view == other.devtools_view
            && self.window_geometry == other.window_geometry
            && self.reverse_scrolling == other.reverse_scrolling
            && self.javascript == other.javascript
            && self.user_agent == other.user_agent
            && self.user_agent_overrides == other.user_agent_overrides
            && self.user_agent_random == other.user_agent_random
            && self.user_agent_override_domain == other.user_agent_override_domain
    }
}

impl Default for ShellPrefs {
    fn default() -> Self {
        Self {
            show_bookmarks_bar: true,
            theme: ThemePref::default(),
            homepage: NEW_TAB_URL.to_string(),
            welcome_seen: false,
            newtab_tiles: Vec::new(),
            newtab_removed: Vec::new(),
            search_provider: page::SearchProvider::default(),
            devtools_height_frac: DEVTOOLS_HEIGHT_DEFAULT_FRAC,
            devtools_view: DevToolsView::default(),
            window_geometry: None,
            reverse_scrolling: false,
            javascript: true,
            user_agent: "pluto".to_string(),
            user_agent_overrides: String::new(),
            user_agent_random: false,
            user_agent_override_domain: false,
            profile_dir: None,
            baseline: None,
        }
    }
}

/// The profile dir's `preferences.json` (same profile dir the
/// bookmark store and history live in). `None` when there is no
/// profile dir (no HOME). Test seam since record 173 —
/// production load/save bind the dir on `ShellPrefs` itself.
#[cfg(test)]
fn shell_prefs_file() -> Option<std::path::PathBuf> {
    profile_dir().map(|dir| dir.join(PREFS_FILE))
}

/// The preferences file's name in the profile dir.
const PREFS_FILE: &str = "preferences.json";

/// Record 174: push User-Agent settings into pluto-net and
/// the process env (renderer children inherit the env at
/// spawn and initialise their own pluto-net state from it).
fn apply_user_agent_settings(mode_key: &str, overrides: &str) {
    let profile = pluto_net::UaProfile::from_key(mode_key).unwrap_or_default();
    pluto_net::set_user_agent_profile(profile);
    pluto_net::set_user_agent_overrides(pluto_net::parse_ua_overrides(overrides));
    // SAFETY: env mutation is process-global; this runs on
    // the shell thread at startup / on a settings change,
    // and readers (renderer spawn) only inherit it. Same
    // pattern as the headless HOME guard.
    unsafe {
        std::env::set_var("PLUTO_UA_PROFILE", profile.key());
        std::env::set_var("PLUTO_UA_MODE", profile.mode().key());
        std::env::set_var("PLUTO_UA_OVERRIDES", overrides);
    }
}

/// Load the shell preferences (missing/corrupt → defaults),
/// bound to the profile dir they loaded from with the loaded
/// value as merge baseline (record 173).
fn load_shell_prefs() -> ShellPrefs {
    let Some(dir) = profile_dir() else {
        return ShellPrefs::default();
    };
    load_shell_prefs_from(&dir)
}

/// Load the shell preferences from `dir`, bound to it.
fn load_shell_prefs_from(dir: &std::path::Path) -> ShellPrefs {
    let mut prefs = match std::fs::read_to_string(dir.join(PREFS_FILE)) {
        Ok(text) => parse_shell_prefs(&text),
        Err(_) => ShellPrefs::default(),
    };
    prefs.profile_dir = Some(dir.to_path_buf());
    let mut baseline = prefs.clone();
    baseline.baseline = None;
    prefs.baseline = Some(Box::new(baseline));
    prefs
}

/// Parse a preferences file (corrupt → defaults, logged).
fn parse_shell_prefs(text: &str) -> ShellPrefs {
    let Ok(parsed) = parse_json(text) else {
        eprintln!("[pluto] corrupt preferences; using defaults");
        return ShellPrefs::default();
    };
    let mut prefs = ShellPrefs::default();
    // An existing prefs file means an existing install: the
    // welcome page is first-install only, so a missing key in
    // an old file counts as seen. A fresh profile has no file
    // and keeps the default (unseen).
    prefs.welcome_seen = true;
    if let Some(JsonValue::Bool(seen)) = parsed.get("welcome_seen") {
        prefs.welcome_seen = *seen;
    }
    if let Some(items) = parsed.get("newtab_tiles").and_then(JsonValue::as_array) {
        prefs.newtab_tiles = items.iter().filter_map(|v| Some(NewTabTile {
            title: v.get("title")?.as_str()?.to_string(),
            url: v.get("url")?.as_str()?.to_string(),
        })).collect();
    }
    if let Some(items) = parsed.get("newtab_removed").and_then(JsonValue::as_array) {
        prefs.newtab_removed = items.iter()
            .filter_map(|v| v.as_str().map(str::to_string)).collect();
    }
    if let Some(JsonValue::Bool(show)) = parsed.get("show_bookmarks_bar") {
        prefs.show_bookmarks_bar = *show;
    }
    if let Some(key) = parsed.get("theme").and_then(JsonValue::as_str)
        && let Some(theme) = ThemePref::from_key(key)
    {
        prefs.theme = theme;
    }
    if let Some(homepage) = parsed.get("homepage").and_then(JsonValue::as_str) {
        if matches!(homepage, NEW_TAB_URL | WELCOME_URL | SETTINGS_URL) {
            prefs.homepage = homepage.to_string();
        } else if homepage == page::DEFAULT_URL {
            // Migration (Erin, 2026-12-21): the old default
            // homepage was example.com; the new-tab page is
            // the default open page now.
            prefs.homepage = NEW_TAB_URL.to_string();
        } else if let Ok(normalized) = page::normalize_url(homepage) {
            // A hand-edited or stale homepage that no longer
            // normalizes falls back to the default, never a
            // broken startup URL.
            prefs.homepage = normalized;
        }
    }
    if let Some(key) = parsed
        .get("search_provider")
        .and_then(JsonValue::as_str)
        && let Some(provider) = page::SearchProvider::from_key(key)
    {
        prefs.search_provider = provider;
    }
    if let Some(JsonValue::Num(frac)) = parsed.get("devtools_height_frac") {
        // Clamp to the resize range — a hand-edited value
        // outside it would make the panel unusable.
        prefs.devtools_height_frac = (*frac as f32)
            .clamp(DEVTOOLS_HEIGHT_MIN_FRAC, DEVTOOLS_HEIGHT_MAX_FRAC);
    }
    if let Some(key) = parsed.get("devtools_view").and_then(JsonValue::as_str)
        && let Some(view) = DevToolsView::from_key(key)
    {
        prefs.devtools_view = view;
    }
    // Record 135: the saved window geometry — a missing or
    // malformed object means none, never a failed launch.
    if let Some(obj) = parsed.get("window_geometry")
        && let Some(geometry) = parse_window_geometry(obj)
    {
        prefs.window_geometry = Some(geometry);
    }
    // Record 143: reverse scrolling — a missing key (an old
    // prefs file) loads as off, never a failed launch.
    if let Some(JsonValue::Bool(reverse)) = parsed.get("reverse_scrolling") {
        prefs.reverse_scrolling = *reverse;
    }
    // Record 171: JavaScript for new tabs — a missing key
    // (an old prefs file) loads as on.
    if let Some(JsonValue::Bool(javascript)) = parsed.get("javascript") {
        prefs.javascript = *javascript;
    }
    // Record 174: User-Agent mode + overrides.
    if let Some(key) = parsed.get("user_agent").and_then(JsonValue::as_str)
        && let Some(profile) = pluto_net::UaProfile::from_key(key)
    {
        prefs.user_agent = profile.key().to_string();
    }
    if let Some(JsonValue::Bool(random)) = parsed.get("user_agent_random") {
        prefs.user_agent_random = *random;
    }
    if let Some(JsonValue::Bool(override_domain)) =
        parsed.get("user_agent_override_domain")
    {
        prefs.user_agent_override_domain = *override_domain;
    }
    if let Some(overrides) = parsed
        .get("user_agent_overrides")
        .and_then(JsonValue::as_str)
    {
        // Normalise through the parser so a hand-edited file
        // cannot carry junk into the env.
        prefs.user_agent_overrides =
            pluto_net::format_ua_overrides(&pluto_net::parse_ua_overrides(overrides));
    }
    prefs
}

/// Serialise the shell preferences for the profile file.
fn shell_prefs_json(prefs: &ShellPrefs) -> String {
    let mut text = format!(
        "{{\"version\":3,\"show_bookmarks_bar\":{},\"theme\":{},\"homepage\":{},\"welcome_seen\":{},\"search_provider\":{},\"devtools_height_frac\":{:.2},\"devtools_view\":{},\"reverse_scrolling\":{},\"javascript\":{},\"user_agent\":{},\"user_agent_overrides\":{},\"user_agent_random\":{},\"user_agent_override_domain\":{}}}",
        prefs.show_bookmarks_bar,
        json_escape(prefs.theme.key()),
        json_escape(&prefs.homepage),
        prefs.welcome_seen,
        json_escape(prefs.search_provider.key()),
        prefs.devtools_height_frac,
        json_escape(prefs.devtools_view.key()),
        prefs.reverse_scrolling,
        prefs.javascript,
        json_escape(&prefs.user_agent),
        json_escape(&prefs.user_agent_overrides),
        prefs.user_agent_random,
        prefs.user_agent_override_domain,
    );
    {
        let tiles: Vec<String> = prefs.newtab_tiles.iter().map(|t| format!(
            "{{\"title\":{},\"url\":{}}}", json_escape(&t.title), json_escape(&t.url)
        )).collect();
        let removed: Vec<String> = prefs.newtab_removed.iter()
            .map(|u| json_escape(u)).collect();
        text.pop();
        text.push_str(&format!(
            ",\"newtab_tiles\":[{}],\"newtab_removed\":[{}]}}",
            tiles.join(","), removed.join(",")
        ));
    }
    // Record 135: the saved geometry rides in the same file,
    // as an optional key — an old file without it loads as
    // `None`, and a file that gains it stays readable by the
    // same loader.
    if let Some(geometry) = &prefs.window_geometry {
        text.pop();
        text.push_str(&format!(
            ",\"window_geometry\":{}}}",
            window_geometry_json(geometry)
        ));
    }
    text
}

/// Save the shell preferences (record 173, the record-167
/// pattern; a failure is logged, not fatal — the in-memory
/// value still applies for this run, and the baseline is
/// left untouched so a later save retries).
///
/// Every window holds its own snapshot, so the old
/// unconditional whole-snapshot write let one window's
/// preference change (or debounced geometry save) erase a
/// change another window had just saved, and resolved the
/// profile from `HOME` at save time. Now: prefs unchanged
/// since load/last save write nothing; the write goes to
/// the bound profile dir; and changed fields replay over
/// the file currently on disk, so interleaved saves merge
/// per field. The baseline becomes this saver's snapshot
/// (not the merged value — the live shell keeps its own
/// fields, and stale fields must not read as changes on
/// the next save). A missing or corrupt file falls back
/// to writing the in-memory prefs whole.
fn save_shell_prefs(prefs: &mut ShellPrefs) {
    if let Some(baseline) = &prefs.baseline
        && **baseline == *prefs
    {
        return;
    }
    let dir = match &prefs.profile_dir {
        Some(dir) => dir.clone(),
        None => match profile_dir() {
            Some(dir) => {
                prefs.profile_dir = Some(dir.clone());
                dir
            }
            None => return,
        },
    };
    let mut merged = match std::fs::read_to_string(dir.join(PREFS_FILE)) {
        Ok(text) => parse_shell_prefs(&text),
        Err(_) => ShellPrefs::default(),
    };
    macro_rules! replay {
        ($field:ident) => {
            if prefs
                .baseline
                .as_ref()
                .map(|baseline| &baseline.$field)
                != Some(&prefs.$field)
            {
                merged.$field = prefs.$field.clone();
            }
        };
    }
    replay!(show_bookmarks_bar);
    replay!(theme);
    replay!(homepage);
    replay!(welcome_seen);
    replay!(newtab_tiles);
    replay!(newtab_removed);
    replay!(search_provider);
    replay!(devtools_height_frac);
    replay!(devtools_view);
    replay!(window_geometry);
    replay!(reverse_scrolling);
    replay!(javascript);
    replay!(user_agent);
    replay!(user_agent_overrides);
    replay!(user_agent_random);
    replay!(user_agent_override_domain);
    if let Err(e) = write_file_atomic(&dir, PREFS_FILE, &shell_prefs_json(&merged)) {
        eprintln!("[pluto] failed to save preferences ({e})");
        return;
    }
    let mut baseline = prefs.clone();
    baseline.baseline = None;
    prefs.baseline = Some(Box::new(baseline));
}

/// Record 143 (M10 Rec 8): the vertical wheel delta after
/// the reverse-scrolling setting. On: the sign flips, so
/// wheel up scrolls down (the natural-scrolling direction);
/// off: the delta passes through unchanged. Pure, so the
/// unit test pins the sign without a shell. Only `dy` ever
/// passes through here — horizontal scrolling (`dx`) is
/// never inverted.
fn reverse_scroll_dy(dy: f32, reverse_scrolling: bool) -> f32 {
    if reverse_scrolling {
        -dy
    } else {
        dy
    }
}

/// The minimum saved window size (record 135): a rect smaller
/// than this is degenerate (a minimised window, a corrupt file)
/// and restores as maximised instead.
const GEOMETRY_MIN_WIDTH: f32 = 200.0;
const GEOMETRY_MIN_HEIGHT: f32 = 150.0;

/// How much of a restored window must stay on-screen (record
/// 135): a saved position is clamped so at least this many
/// logical px of the window overlap the monitor.
const GEOMETRY_MIN_VISIBLE: f32 = 100.0;

/// The debounce between the last geometry event and the
/// preferences write (record 135): a drag-resize fires dozens
/// of events a second, and each write fsyncs — one write 500 ms
/// after the user stops moving is enough.
const GEOMETRY_SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(500);

/// A saved window geometry (record 135): the floating size +
/// position and whether the window was maximised when it closed.
/// `position` is `None` when the platform never reported one
/// (Wayland never fires `Moved`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct WindowGeometry {
    width: f32,
    height: f32,
    position: Option<(f32, f32)>,
    maximized: bool,
}

/// What to do with the window at startup (record 135).
#[derive(Debug, Clone, Copy, PartialEq)]
enum WindowRestore {
    /// No usable saved geometry (or the window was maximised):
    /// open maximised.
    Maximized,
    /// Open at this size, and move there too when a position is
    /// known; without one the window manager places it.
    Rect {
        position: Option<(f32, f32)>,
        size: (f32, f32),
    },
}

/// Resolve saved geometry against the current monitor (record
/// 135). Pure — unit-tested without a display. `monitor` is
/// `None` when the platform does not report one (before the
/// window exists, or on a backend without monitor queries):
/// the rect is then trusted if it is sane, since there is
/// nothing to clamp it against.
fn resolve_window_restore(
    saved: Option<WindowGeometry>,
    monitor: Option<(f32, f32)>,
) -> WindowRestore {
    let Some(geometry) = saved else {
        return WindowRestore::Maximized;
    };
    if geometry.maximized {
        return WindowRestore::Maximized;
    }
    let (mut width, mut height) = (geometry.width, geometry.height);
    if !width.is_finite()
        || !height.is_finite()
        || width < GEOMETRY_MIN_WIDTH
        || height < GEOMETRY_MIN_HEIGHT
    {
        return WindowRestore::Maximized;
    }
    let Some((monitor_w, monitor_h)) = monitor else {
        return WindowRestore::Rect {
            position: geometry
                .position
                .filter(|(x, y)| x.is_finite() && y.is_finite()),
            size: (width, height),
        };
    };
    if !monitor_w.is_finite() || !monitor_h.is_finite() {
        return WindowRestore::Maximized;
    }
    // Clamp the size into the monitor: a saved rect from a
    // bigger (or now-unplugged) display must not open larger
    // than the screen it is on.
    width = width.min(monitor_w);
    height = height.min(monitor_h);
    if width < GEOMETRY_MIN_WIDTH || height < GEOMETRY_MIN_HEIGHT {
        return WindowRestore::Maximized;
    }
    let Some((x, y)) = geometry.position else {
        return WindowRestore::Rect {
            position: None,
            size: (width, height),
        };
    };
    if !x.is_finite() || !y.is_finite() {
        return WindowRestore::Rect {
            position: None,
            size: (width, height),
        };
    }
    // Fully off-screen (e.g. the monitor it was on is gone):
    // maximised is the only safe landing.
    if x >= monitor_w || y >= monitor_h || x + width <= 0.0 || y + height <= 0.0 {
        return WindowRestore::Maximized;
    }
    // Partly off-screen: pull it back until at least
    // GEOMETRY_MIN_VISIBLE px overlap the monitor.
    let x = x.clamp(
        -(width - GEOMETRY_MIN_VISIBLE),
        monitor_w - GEOMETRY_MIN_VISIBLE,
    );
    let y = y.clamp(
        -(height - GEOMETRY_MIN_VISIBLE),
        monitor_h - GEOMETRY_MIN_VISIBLE,
    );
    WindowRestore::Rect {
        position: Some((x, y)),
        size: (width, height),
    }
}

/// Encode a saved geometry as the `window_geometry` value in
/// `preferences.json` (record 135). The position keys are
/// omitted when the platform never reported one.
fn window_geometry_json(geometry: &WindowGeometry) -> String {
    match geometry.position {
        Some((x, y)) => format!(
            "{{\"x\":{x},\"y\":{y},\"width\":{},\"height\":{},\"maximized\":{}}}",
            geometry.width, geometry.height, geometry.maximized
        ),
        None => format!(
            "{{\"width\":{},\"height\":{},\"maximized\":{}}}",
            geometry.width, geometry.height, geometry.maximized
        ),
    }
}

/// Decode a `window_geometry` object (record 135): a missing or
/// mistyped key means no geometry — the caller falls back to
/// maximised, never a failed launch.
fn parse_window_geometry(value: &JsonValue) -> Option<WindowGeometry> {
    let width = value.get("width")?.as_f64()? as f32;
    let height = value.get("height")?.as_f64()? as f32;
    let position = match (value.get("x"), value.get("y")) {
        (Some(x), Some(y)) => {
            let (x, y) = (x.as_f64()? as f32, y.as_f64()? as f32);
            Some((x, y))
        }
        _ => None,
    };
    let maximized = matches!(value.get("maximized"), Some(JsonValue::Bool(true)));
    Some(WindowGeometry {
        width,
        height,
        position,
        maximized,
    })
}

/// Build the startup window-restore task (record 135): ask the
/// shell for the monitor the window is on, resolve the saved
/// geometry against it, and apply the result — maximise, or
/// resize (+ move, when the platform reports a position). The
/// main window is `Id::RESERVED` (iced opens it with that id
/// before `init` runs, so the id is valid here).
fn window_restore_task(saved: Option<WindowGeometry>) -> Task<Message> {
    cosmic::iced::window::monitor_size(cosmic::iced::window::Id::RESERVED).then(
        move |monitor| {
            let monitor = monitor.map(|size| (size.width, size.height));
            match resolve_window_restore(saved, monitor) {
                WindowRestore::Maximized => {
                    cosmic::iced::window::maximize::<cosmic::Action<Message>>(
                        cosmic::iced::window::Id::RESERVED,
                        true,
                    )
                }
                WindowRestore::Rect { position, size } => {
                    let mut tasks: Vec<Task<Message>> = vec![
                        cosmic::iced::window::resize::<cosmic::Action<Message>>(
                            cosmic::iced::window::Id::RESERVED,
                            cosmic::iced::Size::new(size.0, size.1),
                        ),
                    ];
                    if let Some((x, y)) = position {
                        tasks.push(
                            cosmic::iced::window::move_to::<cosmic::Action<Message>>(
                                cosmic::iced::window::Id::RESERVED,
                                cosmic::iced::Point::new(x, y),
                            ),
                        );
                    }
                    Task::batch(tasks)
                }
            }
        },
    )
}

/// The command a New Window spawns: this executable, with no
/// arguments — a bare launch opens the default start page in its
/// own window. A separate process is a real second window, not a
/// tab (New Tab opens a tab in this window instead).
fn new_window_command() -> std::io::Result<std::process::Command> {
    Ok(std::process::Command::new(std::env::current_exe()?))
}

/// Spawn a new Pluto window (see `new_window_command`).
fn spawn_new_window() -> std::io::Result<()> {
    new_window_command()?.spawn().map(|_| ())
}

/// A bundled toolbar icon: a Cosmic symbolic SVG, tinted by the
/// theme to its icon color (white on the dark nav bar).
///
/// Bundled because libcosmic's `from_name` only searches the Cosmic
/// icon theme, which is not installed on every machine — and when
/// the lookup finds nothing it silently draws a blank button.
/// These bytes are compiled into the binary, so the icons render
/// wherever Pluto runs. See `assets/icons/README.md` for the source
/// and license.
///
/// Returns the [`Handle`], which is what `button::icon` takes —
/// the same pattern libcosmic uses for its own bundled link icon.
fn bundled_icon(bytes: &'static [u8]) -> widget::icon::Handle {
    widget::icon::from_svg_bytes(bytes).symbolic(true)
}

/// Decode the bundled Pluto icon (PNG bytes) for the default tab favicon.
///
/// Record 96: the icon is stored base64-encoded
/// (`assets/pluto-icon.png.b64`) because the snapshot push route
/// is text-only — the binary PNG never reaches GitHub, so
/// `include_bytes!` of it broke every fresh checkout (CI
/// doc/clippy/test all died at compile on head `695f67ad`).
/// The `.b64` decodes byte-identically to the PNG (SHA-256
/// `e3ca3d91…`). Returns `None` on any failure; the caller falls
/// back to letter favicons.
fn bundled_pluto_icon_png() -> Option<Vec<u8>> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let text = include_str!("../assets/pluto-icon.png.b64");
    let clean: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    STANDARD.decode(clean).ok()
}

/// Decode the bundled Pluto planet-with-heart hero image
/// (`assets/pluto-heart.png.b64`, same text-only snapshot
/// pattern as the icon; original art, MIT OR Apache-2.0
/// — see `planet_hero`). Decoded once, cached.
fn bundled_pluto_heart() -> Option<&'static pluto_paint::DecodedImage> {
    static HEART: std::sync::OnceLock<Option<pluto_paint::DecodedImage>> =
        std::sync::OnceLock::new();
    HEART.get_or_init(|| {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let text = include_str!("../assets/pluto-heart.png.b64");
        let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        let png = STANDARD.decode(clean).ok()?;
        decode_image(&png).ok()
    }).as_ref()
}

/// Erin's new-tab wallpaper (2026-12-24): her planet-heart
/// image at full 1918x1017, stored as JPEG base64
/// (`assets/pluto-newtab-wallpaper.jpg.b64`, same text-only
/// snapshot pattern as the heart) so it survives the push
/// route. Decoded once and cached as an iced handle — the
/// raw RGBA is ~7.8MB, so cloning it per view rebuild the
/// way the 320px hero does would churn; a handle clone is
/// cheap. Returns the handle plus pixel size for the test.
fn bundled_newtab_wallpaper(
) -> Option<&'static (cosmic::iced::widget::image::Handle, u32, u32)> {
    static WALLPAPER: std::sync::OnceLock<
        Option<(cosmic::iced::widget::image::Handle, u32, u32)>,
    > = std::sync::OnceLock::new();
    WALLPAPER.get_or_init(|| {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let text = include_str!("../assets/pluto-newtab-wallpaper.jpg.b64");
        let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        let jpeg = STANDARD.decode(clean).ok()?;
        let img = decode_image(&jpeg).ok()?;
        let handle = cosmic::iced::widget::image::Handle::from_rgba(
            img.width, img.height, img.rgba);
        Some((handle, img.width, img.height))
    }).as_ref()
}

/// The window-focus filter for the visibility subscription
/// (Stage 8 Rec 1): focus/unfocus map to visibility, everything
/// else is discarded. `listen_with` takes a plain function, so
/// this lives outside the `Application` impl. Focus is the
/// shell's proxy for visibility — a single-window shell has no
/// minimize event in iced, and an unfocused window is the case
/// that matters (the tab keeps its JS timers, it just stops
/// producing frames until focus returns).
fn window_visibility(
    event: cosmic::iced::event::Event,
    _status: cosmic::iced::event::Status,
    _window: cosmic::iced::window::Id,
) -> Option<Message> {
    match event {
        cosmic::iced::event::Event::Window(cosmic::iced::window::Event::Focused) => {
            Some(Message::WindowFocused(true))
        }
        cosmic::iced::event::Event::Window(cosmic::iced::window::Event::Unfocused) => {
            Some(Message::WindowFocused(false))
        }
        // Stage 21 (M9 stage 6): the window size itself — the
        // DevTools dropdown anchors to the address bar, so it
        // needs the window width (the viewport message is the
        // page area only).
        cosmic::iced::event::Event::Window(cosmic::iced::window::Event::Resized(size)) => {
            Some(Message::WindowResized(size.width, size.height))
        }
        // Display scale (device px per logical px): drives
        // devicePixelRatio / resolution media queries in the
        // workers. Fires on startup and on monitor moves.
        cosmic::iced::event::Event::Window(cosmic::iced::window::Event::Rescaled(scale)) => {
            Some(Message::DisplayScaleChanged(scale))
        }
        // Record 135: the window position — the remembered
        // geometry needs it alongside the size. Never fires on
        // Wayland (no window positions there), so the position
        // simply stays `None` on that backend.
        cosmic::iced::event::Event::Window(cosmic::iced::window::Event::Moved(position)) => {
            Some(Message::WindowMoved(position.x, position.y))
        }
        // Record 135: the close request — a best-effort
        // geometry save. The window closes right after this
        // event, so the handler may never run; the debounced
        // save is the reliable one.
        cosmic::iced::event::Event::Window(cosmic::iced::window::Event::CloseRequested) => {
            // Record the close here, at event arrival: the
            // update handler may never run before teardown,
            // and run() needs the flag to classify the exit.
            note_window_close_requested();
            Some(Message::WindowCloseRequested)
        }
        _ => None,
    }
}

/// The captured-key listener (Stage 21, M9 stage 6): F12 while
/// a widget has the keyboard. The Ignored-only `keyboard_event`
/// filter never sees a captured key, so without this listener
/// F12 would fail exactly when the user is typing in the address
/// bar or the REPL. Escape does nothing in the DevTools panel
/// (Joel's call, research Q4) and stays with whatever captured
/// it — except that round B routes captured ArrowUp /
/// ArrowDown / Escape to the address-bar suggestion dropdown;
/// the handler no-ops unless the dropdown is open (or Down can
/// reopen it over an unsubmitted edit) and no other overlay
/// owns the keyboard, so other inputs keep their keys.
fn captured_key_event(
    event: cosmic::iced::event::Event,
    status: cosmic::iced::event::Status,
    _window: cosmic::iced::window::Id,
) -> Option<Message> {
    if !matches!(status, cosmic::iced::event::Status::Captured) {
        return None;
    }
    match event {
        cosmic::iced::event::Event::Keyboard(
            cosmic::iced::keyboard::Event::KeyPressed {
                key:
                    cosmic::iced::keyboard::Key::Named(
                        cosmic::iced::keyboard::key::Named::F12,
                    ),
                repeat: false,
                ..
            },
        ) => Some(Message::ToggleDevTools),
        // Record 179: Enter captured by SOME widget while the
        // address bar holds an unsubmitted edit. If the address
        // input itself has focus its on_submit already fired
        // Navigate and cleared the dirty flag, so the handler
        // no-ops; if focus was lost (view rebuild), this is the
        // navigation Joel typed and never got.
        cosmic::iced::event::Event::Keyboard(
            cosmic::iced::keyboard::Event::KeyPressed {
                key:
                    cosmic::iced::keyboard::Key::Named(
                        cosmic::iced::keyboard::key::Named::Enter,
                    ),
                repeat: false,
                ..
            },
        ) => Some(Message::AddressEnterFallback),
        // Round B: suggestion-dropdown keys while the address
        // input (or any widget) has focus. Arrows may repeat
        // (holding Down walks the list); Escape is one press.
        cosmic::iced::event::Event::Keyboard(
            cosmic::iced::keyboard::Event::KeyPressed {
                key:
                    cosmic::iced::keyboard::Key::Named(
                        cosmic::iced::keyboard::key::Named::ArrowDown,
                    ),
                ..
            },
        ) => Some(Message::AddressSuggestKey(SuggestKey::Down)),
        cosmic::iced::event::Event::Keyboard(
            cosmic::iced::keyboard::Event::KeyPressed {
                key:
                    cosmic::iced::keyboard::Key::Named(
                        cosmic::iced::keyboard::key::Named::ArrowUp,
                    ),
                ..
            },
        ) => Some(Message::AddressSuggestKey(SuggestKey::Up)),
        cosmic::iced::event::Event::Keyboard(
            cosmic::iced::keyboard::Event::KeyPressed {
                key:
                    cosmic::iced::keyboard::Key::Named(
                        cosmic::iced::keyboard::key::Named::Escape,
                    ),
                repeat: false,
                ..
            },
        ) => Some(Message::AddressSuggestKey(SuggestKey::Dismiss)),
        _ => None,
    }
}

/// The DevTools resize-drag pointer listener (Stage 21): cursor
/// moves and button releases, in window coordinates. Only
/// subscribed while a drag is in progress — see
/// `subscription()`.
fn devtools_pointer_event(
    event: cosmic::iced::event::Event,
    _status: cosmic::iced::event::Status,
    _window: cosmic::iced::window::Id,
) -> Option<Message> {
    match event {
        cosmic::iced::event::Event::Mouse(
            cosmic::iced::core::mouse::Event::CursorMoved { position },
        ) => Some(Message::DevToolsPointerMoved(position.x, position.y)),
        cosmic::iced::event::Event::Mouse(
            cosmic::iced::core::mouse::Event::ButtonReleased(_),
        ) => Some(Message::DevToolsPointerReleased),
        _ => None,
    }
}

/// Monotonic milliseconds since the shell started (Stage 8 Rec 9):
/// the timestamp stamped on every input event, for gesture and
/// velocity timing.
fn timestamp_ms() -> u64 {
    static SHELL_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    SHELL_START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// The keyboard filter for the page-key subscription (Stage 8
/// Rec 9): key presses/releases reach the page only when no
/// widget captured them — the page has focus. Keys typed into
/// the URL bar are `Captured` by the text input and are dropped
/// here, so address-bar typing never reaches the page. Modifier
/// keys alone (`Shift` pressed by itself) arrive as key events
/// too, so the shell's modifier state stays current.
fn keyboard_event(
    event: cosmic::iced::event::Event,
    status: cosmic::iced::event::Status,
    _window: cosmic::iced::window::Id,
) -> Option<Message> {
    if !matches!(status, cosmic::iced::event::Status::Ignored) {
        return None;
    }
    match event {
        cosmic::iced::event::Event::Keyboard(
            cosmic::iced::keyboard::Event::KeyPressed {
                key,
                physical_key,
                modifiers,
                repeat,
                ..
            },
        ) => Some(Message::KeyEvent {
            key: key_string(&key),
            code: code_string(&physical_key),
            pressed: true,
            repeat,
            modifiers: to_modifiers(modifiers),
        }),
        cosmic::iced::event::Event::Keyboard(
            cosmic::iced::keyboard::Event::KeyReleased {
                key,
                physical_key,
                modifiers,
                ..
            },
        ) => Some(Message::KeyEvent {
            key: key_string(&key),
            code: code_string(&physical_key),
            pressed: false,
            repeat: false,
            modifiers: to_modifiers(modifiers),
        }),
        _ => None,
    }
}

/// The logical key as a string (Stage 8 Rec 9): character keys
/// give the character (locale- and modifier-aware), named keys
/// give the web key name (`Enter`, `Tab`, `ArrowDown`, `Space`,
/// `Escape`, ...).
fn key_string(key: &cosmic::iced::keyboard::Key) -> String {
    match key {
        cosmic::iced::keyboard::Key::Character(c) => c.to_string(),
        cosmic::iced::keyboard::Key::Named(named) => format!("{named:?}"),
        cosmic::iced::keyboard::Key::Unidentified => "Unidentified".to_string(),
    }
}

/// The physical key as a string (Stage 8 Rec 9): the layout-
/// independent code name (`KeyA`, `Digit1`, `Enter`, `NumpadEnter`,
/// `ArrowLeft`, `Space`, `Tab`, ...).
fn code_string(physical: &cosmic::iced::keyboard::key::Physical) -> String {
    match physical {
        cosmic::iced::keyboard::key::Physical::Code(code) => format!("{code:?}"),
        cosmic::iced::keyboard::key::Physical::Unidentified(_) => "Unidentified".to_string(),
    }
}

/// The iced modifier bitflags as the IPC `Modifiers` (Stage 8
/// Rec 9): `logo` is the platform's meta key (Cmd on macOS,
/// Super on Linux/Windows).
fn to_modifiers(m: cosmic::iced::keyboard::Modifiers) -> pluto_ipc::Modifiers {
    pluto_ipc::Modifiers {
        shift: m.shift(),
        ctrl: m.control(),
        alt: m.alt(),
        meta: m.logo(),
    }
}

/// The subscription that runs the worker for one tab (Stage 11
/// Rec 4): each tab gets its own subscription, keyed by the
/// shell-assigned tab id, so the shell can tell the tabs'
/// renderer events apart. Record 162: the worker itself lives
/// in `pluto-engine` (`renderer::run_tab`); this wrapper is
/// the shell's half — an iced stream channel bridging engine
/// messages onto the shell's `Message` type.
fn renderer_subscription_for_tab(
    tab_id: u64,
    javascript: bool,
) -> cosmic::iced::Subscription<Message> {
    cosmic::iced::Subscription::run_with((tab_id, javascript), |(tab_id, javascript)| {
        let tab_id = *tab_id;
        let javascript = *javascript;
        cosmic::iced::stream::channel(100, async move |mut output| {
            use cosmic::iced::futures::SinkExt;
            let (engine_tx, mut engine_rx) = futures_channel::mpsc::channel(100);
            use cosmic::iced::futures::StreamExt;
            // Join, don't spawn: dropping the subscription
            // (tab closed) must drop the worker with it, the
            // same lifecycle the in-shell worker had.
            let forward = async move {
                while let Some(event) = engine_rx.next().await {
                    let message = match event {
                        pluto_engine::EngineMessage::RendererReady(id, tx) => {
                            Message::RendererReady(id, tx)
                        }
                        pluto_engine::EngineMessage::RendererEvent(id, event) => {
                            Message::RendererEvent(id, event)
                        }
                    };
                    if output.send(message).await.is_err() {
                        break;
                    }
                }
            };
            cosmic::iced::futures::future::join(
                renderer::run_tab_with_scripting(tab_id, engine_tx, javascript),
                forward,
            )
                .await;
        })
    })
}

impl Application for PlutoBrowser {
    type Executor = executor::Default;
    type Flags = bool;
    type Message = Message;

    const APP_ID: &'static str = "org.plutobrowser.Pluto";

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    /// Record 131: the tab strip lives in the header bar's center
    /// region — the tabs are part of the window frame, like
    /// Firefox's tab strip in its (client-side) titlebar. The
    /// header bar shows the center content instead of the title
    /// text when it is non-empty (libcosmic's `header_bar`), so
    /// the active tab's title is the tab itself; `header_title`
    /// (kept in sync by `sync_window_title`) is not rendered
    /// while tabs occupy the center. The header bar's empty areas
    /// drag the window and double-click toggles maximise;
    /// min/max/close ride at the header's end (libcosmic wires
    /// all three) and never collide with the strip.
    fn header_center(&self) -> Vec<Element<'_, Message>> {
        // Record 144 (M10 Rec 8): while the canvas is open
        // the tab strip hides — the canvas is the tab view,
        // and two tab strips over the same tabs would fight.
        // libcosmic shows the title text instead when the
        // center is empty.
        if self.canvas_open {
            return vec![];
        }
        vec![self.header_tab_bar()]
    }

    /// Pluto's own window controls at the header's end, in
    /// Windows order (Erin, 2026-12-18/19): vibrant blue
    /// minimize line, violet maximize square outline, close
    /// as just a red ring.
    /// libcosmic's built-in controls are hidden in `init`
    /// (its close is a symbolic X); these ride `header_end`,
    /// which libcosmic packs before its (now absent) controls,
    /// so the ring stays rightmost.
    fn header_end(&self) -> Vec<Element<'_, Message>> {
        let control = |svg: &'static [u8],
                       class: cosmic::theme::Button,
                       message: Message,
                       id: &'static str| {
            widget::button::icon(bundled_icon(svg))
                .class(class)
                .id(cosmic::iced::core::widget::Id::new(id))
                .padding(8)
                .icon_size(16)
                .on_press(message)
                .into()
        };
        vec![
            control(
                WINDOW_MINIMIZE_ICON_SVG,
                window_control_button_style(WINDOW_MINIMIZE_BLUE),
                Message::WindowMinimize,
                "pluto-window-minimize",
            ),
            control(
                WINDOW_MAXIMIZE_ICON_SVG,
                window_control_button_style(WINDOW_MAXIMIZE_VIOLET),
                Message::WindowToggleMaximize,
                "pluto-window-maximize",
            ),
            control(
                WINDOW_CLOSE_RING_ICON_SVG,
                window_control_button_style(WINDOW_CLOSE_RING_RED),
                Message::WindowClose,
                "pluto-window-close",
            ),
        ]
    }

    fn init(mut core: Core, client_decorations: Self::Flags) -> (Self, Task<Self::Message>) {
        // Record 131: client-side decorations, always — the
        // header bar (with the tabs in it) IS the window frame.
        // `run()` passes `true` as the flags; the flag is kept
        // only so the value reaches `show_headerbar` here.
        core.window.show_headerbar = client_decorations;
        // Erin's red-ring close (2026-12-18): hide libcosmic's
        // min/max/close (symbolic X) — `header_end` supplies
        // Pluto's own, close as a hollow red O.
        core.window.show_minimize = false;
        core.window.show_maximize = false;
        core.window.show_close = false;
        core.window.header_title = "Pluto ~ The far out browser".to_string();
        // Corner fill-in (2026-11-29, reworked 2026-11-30): the
        // window's outer frame had rounded corners on-box —
        // libcosmic's view_main draws the outer container with
        // window_corner_radius = radius_s + 4 unless
        // `core.window.sharp_corners` is set, and the headerbar's
        // corners follow the same flag. Square them off, like the
        // progress bar: the frame is Pluto's own drawing, not the
        // window manager's. NOTE the init-time set alone does NOT
        // stick: the pinned libcosmic's `WindowMaximized` arm
        // (cosmic.rs, `#[cfg(not(wayland_platform))]`) sets
        // `sharp_corners = maximized` on every X11 resize — the
        // `WindowResize` arm returns an `is_maximized` task, so
        // the first resize overwrites the flag to false for a
        // floating window. `WindowResized` re-asserts it (see
        // `SharpCornersReassert`); the earlier comment claiming
        // the arm was compiled out on X11 had it backwards.
        core.window.sharp_corners = true;
        // Settings round (2026-11-28): the preferences load
        // once here and feed the whole shell — the homepage is
        // the first tab's URL, the theme preference decides the
        // starting dark flag and (when forced) the shell theme.
        let mut prefs = load_shell_prefs();
        // UA Switcher random mode: re-roll once per launch
        // (per-session identity, like the Firefox reference),
        // before the first tab spawns.
        if prefs.user_agent_random {
            let seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0)
                ^ (std::process::id() as u64).rotate_left(32);
            prefs.user_agent = pluto_net::random_ua_profile(seed).key().to_string();
        }
        // Record 174: User-Agent settings apply before the
        // first tab spawns, so wire and navigator agree.
        apply_user_agent_settings(&prefs.user_agent, &prefs.user_agent_overrides);
        let first_run = !prefs.welcome_seen;
        let url = if first_run {
            WELCOME_URL.to_string()
        } else {
            prefs.homepage.clone()
        };
        eprintln!("[pluto] starting, loading {url}");
        // Stage 21 (M9 stage 6): the CLI socket listener starts
        // once per process — a second Pluto defers to the live
        // owner, a stale socket is rebound.
        cli::start_cli_listener();
        // No load task here: the worker subscription (Stage 4 #2)
        // starts the pipeline, and the first navigation is flushed
        // to it as `pending_url` when it reports ready.
        // Stage 10 Rec 8: the persisted history (newest 50) is
        // the first tab's starting session history — the History
        // panel simply sees it pre-populated. The index starts on
        // the newest entry, so Back from a fresh launch goes to
        // the previous visit.
        // Stage 13 Rec 11: the broker owns the shared loader —
        // load the persisted HSTS store and cookie jar into it
        // at startup (session cookies were stripped before the
        // last save, so nothing stale comes back).
        let broker_loader = Arc::new(pluto_net::ResourceLoader::new());
        crate::security::load_into(&broker_loader);
        crate::cookies::load_into(&broker_loader);
        let broker = Arc::new(crate::broker::NetworkBroker::new(broker_loader));
        let history_store = HistoryStore::load();
        let history = history_store.records().to_vec();
        let history_index = history.len().saturating_sub(1);
        // Follow-up UI work (2026-11-27): decode each stored
        // custom favicon once, at startup. A file that no longer
        // decodes (removed by hand, corrupt) is skipped with a
        // log line — the bookmark itself survives, it just shows
        // no custom icon.
        let bookmarks = load_bookmarks();
        let mut bookmark_favicons = std::collections::HashMap::new();
        for bookmark in bookmarks.bookmarks() {
            if bookmark.favicon.is_some() {
                match load_bookmark_favicon(&bookmark.url)
                    .and_then(|bytes| pluto_paint::decode_image(&bytes).ok())
                {
                    Some(decoded) => {
                        bookmark_favicons.insert(bookmark.url.clone(), decoded);
                    }
                    None => {
                        eprintln!(
                            "[pluto] custom favicon for {} unreadable; showing none",
                            bookmark.url
                        );
                    }
                }
            }
        }
        // Record 93: the default tab favicon — Pluto's own icon,
        // decoded once at startup and downscaled to favicon size
        // (the asset is 1600x1600; a full-size copy in every tab
        // strip frame would be ~10 MB of re-upload per frame).
        // Record 96: the bytes come from the base64 text copy, not
        // the binary PNG — the snapshot push route is text-only, so
        // the PNG never reaches GitHub and `include_bytes!` of it
        // broke every fresh checkout. A failure here is non-fatal:
        // tabs fall back to the initial letter, as before.
        let default_favicon = bundled_pluto_icon_png()
            .and_then(|png| decode_image(&png).ok())
            .map(|decoded| resize_rgba(&decoded, images::FAVICON_SIZE, images::FAVICON_SIZE));
        if default_favicon.is_none() {
            eprintln!("[pluto] bundled Pluto icon undecodable; tabs show letters");
        }
        let mut first_tab = Tab::new(0, url.clone());
        first_tab.javascript = prefs.javascript;
        // Persisted history stores URL + title (Record 139, M10
        // Rec 5; a version-1 file loads with no titles) —
        // restored entries have no state and no scroll.
        first_tab.history = history
            .into_iter()
            .map(|record| HistoryEntry::with_title(record.url, record.title))
            .collect();
        first_tab.history_index = history_index;
        let mut app = Self {
            core,
            tabs: vec![first_tab],
            active_tab: 0,
            next_tab_id: 1,
            viewport: page::DEFAULT_VIEWPORT,
            visible: true,
            // M6 Phase 3 (Rec 12): the real theme at startup —
            // the preference decides, not just the OS (settings
            // round, 2026-11-28): a forced Light / Dark starts
            // dark or light; System asks the OS. The workers
            // get it on `RendererReady` and on every change
            // after.
            dark_theme: theme_pref_is_dark(prefs.theme),
            bookmarks,
            history_store,
            // Record 141 (M10 Rec 7): the persisted per-origin
            // zoom, loaded once at startup.
            zoom_store: zoom::ZoomStore::load(),
            prefs_baseline: prefs.clone(),
            bookmark_favicons,
            default_favicon,
            bookmark_dialog: None,
            downloads: crate::downloads::DownloadManager::new(),
            download_dialog: None,
            // Bookmarks round (2026-11-28): the bar's visibility
            // comes from the persisted preferences; edit mode,
            // the context menu, the folder dropdown, and the
            // folder dialog all start closed.
            show_bookmarks_bar: prefs.show_bookmarks_bar,
            // Record 143: reverse scrolling comes from the
            // persisted preferences; off on a first run or an
            // old prefs file without the key.
            reverse_scrolling: prefs.reverse_scrolling,
            javascript: prefs.javascript,
            user_agent: prefs.user_agent.clone(),
            user_agent_overrides: prefs.user_agent_overrides.clone(),
            user_agent_random: prefs.user_agent_random,
            user_agent_override_domain: prefs.user_agent_override_domain,
            bookmarks_edit_mode: false,
            bar_context_menu: None,
            tab_context_menu: None,
            closed_tabs: Vec::new(),
            next_group_id: 1,
            split_tab_id: None,
            bar_context_chip: false,
            open_folder: None,
            folder_dialog: None,
            // Settings round (2026-11-28): the persisted
            // preferences.
            theme_pref: prefs.theme,
            homepage: prefs.homepage.clone(),
            welcome_seen: prefs.welcome_seen,
            newtab_tiles: prefs.newtab_tiles.clone(),
            newtab_removed: prefs.newtab_removed.clone(),
            tile_editor: None,
            tile_favicons: prefs.newtab_tiles.iter().filter_map(|t| {
                let bytes = load_bookmark_favicon(&t.url)?;
                let img = decode_image(&bytes).ok()?;
                Some((t.url.clone(), resize_rgba(&img, 44, 44)))
            }).collect(),
            search_provider: prefs.search_provider,
            devtools_panel: None,
            // Record 144 (M10 Rec 8): the canvas restores
            // closed — a spatial view greeting you on launch
            // is a surprise, same rule as the DevTools panel.
            canvas_open: false,
            // Record 148 (M10 Rec 11): no extensions loaded
            // until the first `ext` command creates the host.
            ext_host: None,
            ext_tabs: std::sync::Arc::new(crate::extensions::BrowserTabProvider::new()),
            ext_identity: std::sync::Arc::new(
                crate::extensions::BrowserIdentityProvider::new(),
            ),
            open_extension_popup: None,
            // Stage 21 (M9 stage 6): the window size starts at
            // the default and is corrected by `WindowResized`;
            // the DevTools height and view come from the
            // persisted preferences.
            window_size: page::DEFAULT_VIEWPORT,
            display_scale: 1.0,
            // Record 142: the strip starts unscrolled with no
            // preview showing.
            tab_scroll_offset: 0.0,
            tab_scroll_max: 0.0,
            tab_preview: None,
            // Record 135: no position is known until the first
            // move; the saved geometry (if any) is restored by
            // the task below, and the debounced save keeps it
            // current from then on.
            window_position: None,
            window_geometry: prefs.window_geometry,
            geometry_dirty: false,
            geometry_save_gen: 0,
            devtools_height_frac: prefs.devtools_height_frac,
            devtools_view: prefs.devtools_view,
            menu_open: false,
            panel: None,
            history_search: String::new(),
            address_suggest: SuggestionState::default(),
            find_bar: None,
            // Address-bar glow (2026-11-30): no fade running at
            // startup — the glow only appears once a load does.
            address_glow_fade: None,
            modifiers: pluto_ipc::Modifiers::default(),
            buttons_held: 0,
            last_wheel: None,
            broker,
        };
        // Record 120 (session-restore): the frozen tabs saved
        // by the last session come back frozen — after the
        // homepage tab exists, so a colliding saved id (the
        // frozen homepage tab, id 0) is reassigned, never
        // shared with the live tab.
        if first_run {
            app.welcome_seen = true;
            app.save_prefs();
        }
        app.restore_frozen_tabs();
        // Settings round (2026-11-28): a forced theme applies
        // at startup — the shell chrome switches before the
        // first paint, and the workers get it via `dark_theme`
        // on `RendererReady`. System needs no task: libcosmic
        // already follows the OS.
        let theme_task = match prefs.theme {
            ThemePref::System => Task::none(),
            ThemePref::Light => cosmic::command::set_theme(cosmic::Theme::light()),
            ThemePref::Dark => cosmic::command::set_theme(cosmic::Theme::dark()),
        };
        // M10 Rec 1: the tracker lists refresh in the
        // background at startup — the broker-mode twin of the
        // in-process refresh in `tab_main` (which is skipped in
        // broker mode, so without this the lists would load once
        // and never update). The freshness gate inside
        // `Blocker::refresh` (~4 h) makes this a no-op when the
        // lists are fresh; the outcome lands as a
        // `BlockerRefreshDone` message (logged, not shown — a
        // startup refresh is housekeeping). The loader is cloned
        // out of the broker before `app` moves it in — the task
        // owns its own Arc.
        let broker_loader = Arc::clone(app.broker.loader());
        let refresh_task = Task::perform(
            async move {
                Message::BlockerRefreshDone(
                    crate::broker::refresh_blocker(&broker_loader).await,
                )
            },
            cosmic::Action::App,
        );
        // Record 135: restore the remembered window geometry —
        // maximised when there is none (or the window was
        // maximised), else the saved size (+ position, when the
        // platform reports one).
        let restore_task = window_restore_task(prefs.window_geometry);
        // A startup new-tab page focuses the address bar,
        // ready to type, like a user-opened new tab.
        let focus_task = if app.active().is_new_tab() {
            Self::focus_widget(address_input_id())
        } else {
            Task::none()
        };
        let mut tasks = vec![theme_task, refresh_task, restore_task, focus_task];
        tasks.extend(app.missing_tile_favicon_tasks());
        (app, Task::batch(tasks))
    }

    /// The OS theme mode changed (M6 Phase 3, Rec 12): libcosmic
    /// calls this when the system light/dark mode flips. The mode
    /// carries the dark flag directly — the authoritative signal
    /// for `prefers-color-scheme`. Settings round (2026-11-28):
    /// a forced Light / Dark preference wins over the OS signal
    /// (the workers keep the forced value); System follows the
    /// OS as before.
    fn system_theme_mode_update(
        &mut self,
        _keys: &[&'static str],
        _new_theme: &cosmic::cosmic_theme::ThemeMode,
    ) -> Task<Self::Message> {
        self.apply_theme(self.effective_dark());
        Task::none()
    }

    /// The OS theme itself changed (M6 Phase 3, Rec 12): a theme
    /// switch that keeps the mode (e.g. a new light theme) still
    /// re-reads the active theme — libcosmic installs it before
    /// calling this hook, so `is_dark()` sees the new one.
    /// Settings round (2026-11-28): same preference rule as
    /// the mode hook — a forced theme is not disturbed.
    fn system_theme_update(
        &mut self,
        _keys: &[&'static str],
        _new_theme: &cosmic::cosmic_theme::Theme,
    ) -> Task<Self::Message> {
        self.apply_theme(self.effective_dark());
        Task::none()
    }

    /// The renderer worker subscriptions (Stage 4 #2, Stage 11
    /// Rec 4): one per tab, keyed by the shell-assigned tab id —
    /// plus the window focus subscription (Stage 8 Rec 1), which
    /// is the shell's visibility signal for the workers, and the
    /// keyboard subscription (Stage 8 Rec 9), which forwards page
    /// keys. The page pipeline runs in the workers, off the UI
    /// thread.
    fn subscription(&self) -> cosmic::iced::Subscription<Self::Message> {        let mut subscriptions: Vec<cosmic::iced::Subscription<Self::Message>> = self
            .tabs
            .iter()
            // Settings-as-a-tab-page (2026-11-29): a settings
            // tab has no worker — never subscribe one for it.
            // When the tab converts to a web tab the
            // subscription re-evaluates and the worker starts.
            .filter(|tab| !tab.is_internal())
            .map(|tab| renderer_subscription_for_tab(tab.id, tab.javascript))
            .collect();
        subscriptions.push(cosmic::iced::event::listen_with(window_visibility));
        subscriptions.push(cosmic::iced::event::listen_with(keyboard_event));
        // The captured-key listener (Stage 21, M9 stage 6): F12
        // while a widget has the keyboard — see
        // `captured_key_event`.
        subscriptions.push(cosmic::iced::event::listen_with(captured_key_event));
        // The external `pluto` CLI's socket commands (Stage 21):
        // always subscribed — the socket works whether DevTools
        // is open or not.
        subscriptions.push(cosmic::iced::Subscription::run_with(
            (),
            |_| cli::cli_request_stream(),
        ));
        // The freeze animation's ticker (record 110): only while
        // a tab is freezing or unfreezing — the same 16 ms step.
        if self.freeze_animating() {
            subscriptions.push(
                cosmic::iced::time::every(HOVER_TICK).map(|_| Message::FreezeTick),
            );
        }
        // The DevTools slide-down's ticker (Stage 21): only while
        // the panel is mid-slide — the same 16 ms step as the
        // hover flyout, so the drop takes ~0.3 s.
        if self.devtools_animating() {
            subscriptions.push(
                cosmic::iced::time::every(HOVER_TICK).map(|_| Message::DevToolsTick),
            );
        }
        // The address-bar glow's fade ticker (2026-11-30): only
        // while a load just completed and the outline is flashing
        // then fading — the same 16 ms step, so the 350 ms flash
        // + 0.8 s fade take ~1.15 s.
        if self.glow_animating() {
            subscriptions.push(
                cosmic::iced::time::every(HOVER_TICK).map(|_| Message::GlowTick),
            );
        }
        // The resize drag's pointer listener (Stage 21): only
        // while a drag is in progress, so the shell is not woken
        // on every mouse move otherwise.
        if self.devtools_resizing() {
            subscriptions.push(cosmic::iced::event::listen_with(devtools_pointer_event));
        }
        cosmic::iced::Subscription::batch(subscriptions)
    }

    fn update(&mut self, message: Self::Message) -> Task<Self::Message> {
        match message {
            Message::UrlChanged(val) => {
                let tab = self.active_mut();
                tab.url_input_dirty =
                    val != address_display(&tab.active_url);
                tab.url_input = val;
                // Stage 21: typing in the address bar means the
                // terminal input is not focused — Tab / Up / Down
                // go to the page again, not the terminal.
                if let Some(panel) = self.devtools_panel.as_mut() {
                    panel.terminal_focused = false;
                }
                // Round B: typing refreshes the history
                // suggestions (and clears any highlight — Enter
                // opens the typed text until a row is arrowed
                // onto). Empty / unmatched text closes the list.
                self.refresh_address_suggestions();
            }
            Message::AddressEnterFallback => {
                if self.active().url_input_dirty
                    && self.bookmark_dialog.is_none()
                    && self.download_dialog.is_none()
                    && self.find_bar.is_none()
                    && self.devtools_panel.is_none()
                {
                    // Round B: a highlighted suggestion wins
                    // over the typed text, exactly as Enter in
                    // the focused input does.
                    if self.address_suggest.highlighted_url().is_some() {
                        return self.update(Message::AddressSuggestionAccept);
                    }
                    return self.update(Message::Navigate);
                }
            }
            Message::AddressSuggestKey(key) => {
                if self.address_suggest_blocked() {
                    // Another overlay owns the keyboard; the
                    // dropdown stands down (and closes, so it
                    // does not resurface stale afterwards).
                    self.address_suggest.dismiss();
                } else {
                    match key {
                        SuggestKey::Down => {
                            if !self.address_suggest.is_open()
                                && self.active().url_input_dirty
                            {
                                // Down over an unsubmitted edit
                                // reopens the list (e.g. after
                                // Escape dismissed it).
                                self.refresh_address_suggestions();
                            }
                            self.address_suggest.move_down();
                        }
                        SuggestKey::Up => self.address_suggest.move_up(),
                        // Escape closes the list only — the
                        // typed text is the tab's, untouched.
                        SuggestKey::Dismiss => self.address_suggest.dismiss(),
                    }
                }
            }
            Message::AddressSuggestionAccept => {
                match self.address_suggest.take_highlighted() {
                    Some(url) => self.commit(url),
                    // Defensive: no highlight (stale submit) —
                    // Enter means the typed text.
                    None => return self.update(Message::Navigate),
                }
            }
            Message::AddressSuggestionPick(index) => {
                if let Some(url) = self.address_suggest.take_pick(index) {
                    self.commit(url);
                }
            }
            Message::Navigate => {
                let input = self.active().url_input.clone();
                // Bookmarks round (2026-11-28): a bookmark
                // keyword wins over URL/search handling — typing
                // one in the address bar opens that bookmark.
                if let Some(bookmark) = self.bookmarks.find_by_keyword(&input) {
                    self.commit(bookmark.url.clone());
                    return Task::none();
                }
                // Settings-as-a-tab-page (2026-11-29):
                // `about:settings` opens the Settings page —
                // handled here so it never reaches the scheme
                // guard (which only allows about:blank) or the
                // search provider.
                for internal in [SETTINGS_URL, NEW_TAB_URL, WELCOME_URL] {
                    if input.trim().eq_ignore_ascii_case(internal) {
                        self.commit(internal.to_string());
                        return Task::none();
                    }
                }
                // Settings round (2026-11-28): an empty address
                // bar goes to the homepage, and a query (words,
                // not a host) goes to the default search
                // provider — the browser had no search at all
                // before this, so words used to become a broken
                // `https://<words>` URL.
                if input.trim().is_empty() {
                    let homepage = self.homepage.clone();
                    self.commit(homepage);
                    return Task::none();
                }
                if page::is_search_query(&input) {
                    let url = self.search_provider.search_url(&input);
                    self.commit(url);
                    return Task::none();
                }
                match page::normalize_url(&input) {
                    Ok(url) => self.commit(url),
                    Err(reason) => {
                        // Stage 9 Rec 7 (T11): a disallowed scheme
                        // shows the error page, never a fetch. The
                        // shell cannot render the error page itself,
                        // so the raw input is committed and the
                        // worker-side scheme guard in `load_page`
                        // rejects it before any fetch — the renderer
                        // then renders the error page with this
                        // reason (`LoadOutcome::Failed`).
                        eprintln!("[pluto] blocked navigation: {reason}");
                        self.commit(input.trim().to_string());
                    }
                }
            }
            Message::Reload => {
                // Stage 13 Rec 12c: Reload is the one navigation
                // that may revive a dead tab — clear the restart
                // policy state before committing.
                let tab = self.active_mut();
                tab.dead = false;
                tab.crashed = false;
                let url = tab.active_url.clone();
                self.commit(url);
            }
            Message::Home => {
                // The Home button goes to the configured homepage
                // — the same one Settings stores (startup / New
                // Tab / empty address bar), not the address bar's
                // current text.
                let homepage = self.homepage.clone();
                self.commit(homepage);
            }
            Message::NewTab => {
                // Erin, 2026-12-21: the mockup new-tab page,
                // address bar focused ready to type.
                return self.open_new_tab();
            }
            Message::NewTabSearchChanged(value) => {
                self.active_mut().newtab_query = value;
            }
            Message::NewTabSearchSubmit => {
                let query = self.active().newtab_query.trim().to_string();
                if !query.is_empty() {
                    self.active_mut().url_input = query;
                    return self.update(Message::Navigate);
                }
            }
            Message::TileAdd => {
                self.tile_editor = Some(TileEditor {
                    original: None, title: String::new(),
                    url: String::new(), error: None,
                });
            }
            Message::TileEdit(url) => {
                let title = self.display_tiles().into_iter()
                    .find(|(_, u)| u == &url).map(|(t, _)| t)
                    .unwrap_or_else(|| tile_host(&url));
                self.tile_editor = Some(TileEditor {
                    original: Some(url.clone()), title, url, error: None,
                });
            }
            Message::TileRemove(url) => {
                self.newtab_tiles.retain(|t| t.url != url);
                if !self.newtab_removed.contains(&url) {
                    self.newtab_removed.push(url);
                }
                self.tile_editor = None;
                self.save_prefs();
            }
            Message::TileEditorTitleChanged(v) => {
                if let Some(e) = &mut self.tile_editor { e.title = v; }
            }
            Message::TileEditorUrlChanged(v) => {
                if let Some(e) = &mut self.tile_editor { e.url = v; e.error = None; }
            }
            Message::TileEditorCancel => { self.tile_editor = None; }
            Message::TileEditorSave => {
                let Some(editor) = self.tile_editor.clone() else {
                    return Task::none();
                };
                let raw = editor.url.trim().to_string();
                let normalized = if matches!(raw.as_str(), NEW_TAB_URL | WELCOME_URL) {
                    Ok(raw.clone())
                } else if page::is_search_query(&raw) {
                    Err("enter an address, e.g. google.com".to_string())
                } else {
                    page::normalize_url(&raw)
                };
                match normalized {
                    Err(reason) => {
                        if let Some(e) = &mut self.tile_editor { e.error = Some(reason); }
                    }
                    Ok(url) => {
                        let title = {
                            let t = editor.title.trim();
                            if t.is_empty() { tile_host(&url) } else { t.to_string() }
                        };
                        if let Some(original) = &editor.original {
                            if let Some(slot) = self.newtab_tiles.iter_mut()
                                .find(|t| &t.url == original)
                            {
                                *slot = NewTabTile { title, url: url.clone() };
                            } else {
                                // Editing a most-visited tile: hide
                                // the original, pin the edited one.
                                if !self.newtab_removed.contains(original) {
                                    self.newtab_removed.push(original.clone());
                                }
                                self.newtab_tiles.insert(0, NewTabTile { title, url: url.clone() });
                            }
                        } else {
                            self.newtab_tiles.retain(|t| t.url != url);
                            self.newtab_tiles.insert(0, NewTabTile { title, url: url.clone() });
                        }
                        self.newtab_removed.retain(|u| u != &url);
                        self.tile_editor = None;
                        self.save_prefs();
                        // Favicon on save/enter (Erin): fetch now,
                        // letter disc until/unless it lands.
                        return self.fetch_tile_favicon(url);
                    }
                }
            }
            Message::TileFaviconFetched(url, bytes) => {
                if let Some(bytes) = bytes {
                    if let Ok(img) = decode_image(&bytes) {
                        let _ = save_bookmark_favicon(&url, &bytes);
                        self.tile_favicons.insert(url, resize_rgba(&img, 44, 44));
                    }
                }
            }
            Message::CloseTab(index) => {
                self.tab_context_menu = None;
                // Record 142: closing a tab shifts every later
                // index, so the hover preview (if any) is stale.
                self.tab_preview = None;
                self.close_tab(index);
                // Record 158: clamp the strip's scroll to the
                // new content end NOW, and drive the
                // scrollable there — the stored offset/max
                // otherwise stay stale until the next viewport
                // report, leaving the strip scrolled past the
                // last tab into the closed chip's ghost.
                let max = tab_strip_max_scroll(
                    self.tabs.len(),
                    tab_strip_width(self.window_size.0),
                );
                self.tab_scroll_max = max;
                if self.tab_scroll_offset > max {
                    self.tab_scroll_offset = max;
                }
                // Tab-close garble fix (2026-12-15): the strip
                // shell is keyed by the tab-id set, so closing
                // rebuilds the scrollable fresh at offset 0 —
                // always drive it back to the clamped offset,
                // not only when the clamp moved it, or an
                // overflowing strip would jump to its start on
                // every close.
                if self.tab_scroll_offset > 0.0 {
                    return cosmic::iced::widget::scrollable::scroll_to(
                        cosmic::iced::core::widget::Id::new(TAB_STRIP_SCROLL_ID),
                        cosmic::iced::core::widget::operation::scrollable::AbsoluteOffset {
                            x: Some(self.tab_scroll_offset),
                            y: None,
                        },
                    );
                }
            }
            Message::SelectTab(index) => {
                self.tab_context_menu = None;
                // Record 142: selecting a tab moves the hover
                // target under the cursor — clear the preview
                // and let the next enter event re-show it.
                self.tab_preview = None;
                self.select_tab(index);
            }
            Message::TabStripScrolled(viewport) => {
                // Record 142: the strip's viewport report —
                // store the offset and the max so the arrows and
                // the preview anchor stay correct. The max is
                // content minus viewport, floored at 0.
                self.tab_scroll_offset = viewport.absolute_offset().x;
                self.tab_scroll_max = (viewport.content_bounds().width
                    - viewport.bounds().width)
                    .max(0.0);
            }
            Message::TabStripScrollLeft | Message::TabStripScrollRight => {
                // Record 142: one tab width in the arrow's
                // direction, clamped to [0, max]. The task
                // drives the scrollable by id — the offset in
                // state updates when the scrollable reports
                // back via `TabStripScrolled`, so the arrows
                // never desync from the real position.
                let direction = if matches!(message, Message::TabStripScrollLeft) {
                    -1.0
                } else {
                    1.0
                };
                let step = tab_width_for(
                    self.tabs.len(),
                    tab_strip_width(self.window_size.0),
                );
                let target = tab_scroll_target(
                    self.tab_scroll_offset,
                    direction,
                    step,
                    self.tab_scroll_max,
                );
                return cosmic::iced::widget::scrollable::scroll_to(
                    cosmic::iced::core::widget::Id::new(TAB_STRIP_SCROLL_ID),
                    cosmic::iced::core::widget::operation::scrollable::AbsoluteOffset {
                        x: Some(target),
                        y: None,
                    },
                );
            }
            Message::TabPreviewHover(index) => {
                // Record 142: show the preview only for a tab
                // that still exists — a hover that arrives
                // after the tab closed is dropped.
                if index < self.tabs.len() {
                    self.tab_preview = Some(index);
                }
            }
            Message::TabPreviewLeave => {
                self.tab_preview = None;
            }
            Message::ToggleFreezeTab => {
                self.menu_open = false;
                self.toggle_freeze_tab();
            }
            Message::ExtPopupClose => {
                self.open_extension_popup = None;
            }
            Message::ToggleUaSwitcher => {
                self.toggle_ua_switcher();
            }
            Message::ToggleExtension(ext_id) => {
                self.toggle_extension(&ext_id);
            }
            Message::TabContextMenu(index) => {
                if index < self.tabs.len() {
                    self.tab_preview = None;
                    self.tab_context_menu = Some((index, None));
                }
            }
            Message::TabMenuSubmenu(sub) => {
                if let Some((_, open)) = &mut self.tab_context_menu {
                    *open = if *open == Some(sub) { None } else { Some(sub) };
                }
            }
            Message::CloseTabContextMenu => {
                self.tab_context_menu = None;
            }
            Message::TabMenu(index, action) => {
                return self.tab_menu_action(index, action);
            }
            Message::ExtUiEvent {
                ext_id,
                widget_id,
                event_type,
                value,
            } => {
                // Record 148 (M10 Rec 11): a widget event in the
                // open popup — dispatch it into the guest and
                // re-render from the new tree. A failed dispatch
                // leaves the old tree up (and logs); the popup
                // never goes blank on a guest error.
                let outcome = self.dispatch_ext_event(&ext_id, &widget_id, &event_type, &value);
                if let Err(e) = outcome {
                    eprintln!("[pluto] extension {ext_id} event failed: {e}");
                }
            }
            Message::FreezeTick => {
                // Record 110: freezing tabs rise toward 1.0
                // (glow sweeps the tab, fill fades in);
                // unfrozen tabs fall back toward 0.0 (fill fades
                // out). At the end the ticker stops — see
                // `freeze_animating`.
                for tab in &mut self.tabs {
                    if tab.frozen {
                        tab.freeze_progress =
                            (tab.freeze_progress + frozen::FREEZE_TICK_STEP).min(1.0);
                    } else if tab.freeze_progress > 0.0 {
                        tab.freeze_progress =
                            (tab.freeze_progress - frozen::FREEZE_TICK_STEP).max(0.0);
                    }
                }
            }
            Message::RendererReady(tab_id, tx) => {
                // One tab's worker is up: sync its viewport first
                // (it starts at the default size), then its
                // visibility (a restarted worker defaults to
                // visible), then flush the pending navigation. A
                // ready for a closed tab is ignored.
                let viewport = self.viewport;
                let visible = self.visible;
                let pending = {
                    let Some(tab) = self.tab_mut(tab_id) else {
                        return Task::none();
                    };
                    tab.renderer_tx = Some(tx);
                    tab.pending_url.take()
                };
                // Record 161: the ready sync goes through the
                // embed view (window visibility stays a raw
                // shell send — it is not per-view state).
                if let Some(mut view) = self.tab_view(tab_id) {
                    view.resize(viewport.0, viewport.1);
                }
                self.send_command_to(tab_id, BrowserToRenderer::SetVisible { visible });
                if let Some(mut view) = self.tab_view(tab_id) {
                    view.set_focused(visible);
                }
                // Record 151: sync per-tab visibility — a
                // (re)started worker defaults to visible, so a
                // background tab's worker would otherwise flood
                // submits nobody draws (the stuck-epoch flood).
                let tab_visible = self.tab_index(tab_id) == Some(self.active_tab);
                self.set_tab_visible(tab_id, tab_visible);
                // M6 Phase 3 (Rec 12): a (re)started worker gets
                // the current OS theme, so its first layout
                // evaluates `prefers-color-scheme` correctly.
                let dark = self.dark_theme;
                if let Some(mut view) = self.tab_view(tab_id) {
                    view.set_dark_theme(dark);
                }
                // Record 141 (M10 Rec 7): a (re)started worker
                // gets the tab's zoom — this covers fresh tabs,
                // crash restarts, and unfreeze respawns (the
                // frozen tab's factor is restored onto the tab
                // before the worker starts, so it re-syncs here).
                self.send_zoom_to(tab_id);
                // A (re)started worker gets the window display
                // scale, so devicePixelRatio is right from the
                // first script/layout.
                let display_scale = self.display_scale;
                self.send_command_to(
                    tab_id,
                    BrowserToRenderer::SetDisplayScale { scale: display_scale },
                );
                // Record 107: a script-opened tab's worker learns
                // its opener here, before the first
                // `CommitNavigation` below — `window.opener` is
                // correct from the first script run. A restarted
                // worker gets nothing: the opener survives
                // restarts worker-side.
                if let Some(opener) = self
                    .tab_mut(tab_id)
                    .and_then(|t| t.pending_opener.take())
                {
                    self.send_command_to(
                        tab_id,
                        BrowserToRenderer::SetOpener {
                            opener_tab_id: opener.0,
                            noopener: opener.1,
                        },
                    );
                }
                if let Some(url) = pending {
                    // The first navigation expects a list too, and
                    // starts the first-paint clock (no previous
                    // page to summarise yet).
                    if let Some(tab) = self.tab_mut(tab_id) {
                        tab.compositor.note_expected_list();
                    }
                    if let Ok(mut counters) = perf::global().lock() {
                        counters.note_navigation_start();
                    }
                    // Stage 18 (M9 stage 3): the first
                    // navigation is a `CommitNavigation` send too
                    // — the inspector's epoch moves with it.
                    // Record 116: a `noreferrer` open consumes
                    // its flag here — the new tab's first fetch
                    // sends no `Referer`; the flag clears so a
                    // later navigation is normal.
                    let no_referrer = if let Some(idx) = self.tab_index(tab_id) {
                        self.tabs[idx].inspector_epoch += 1;
                        let flag = self.tabs[idx].pending_no_referrer;
                        self.tabs[idx].pending_no_referrer = false;
                        flag
                    } else {
                        false
                    };
                    if let Some(mut view) = self.tab_view(tab_id) {
                        view.navigate_with(
                            &url,
                            NavigateOptions {
                                no_referrer,
                                ..NavigateOptions::default()
                            },
                        );
                    }
                }
            }
            Message::WindowFocused(visible) => {
                // Stage 8 Rec 1 + Rec 9: forward a real visibility
                // change to EVERY tab's worker; a repeat of the
                // current state is not re-sent (iced may deliver
                // focus events more than once per change). The
                // same event sets each worker's keyboard focus — a
                // single-window shell has no separate focus target,
                // so focus and visibility move together.
                if visible != self.visible {
                    self.visible = visible;
                    for tab in &mut self.tabs {
                        if let Some(tx) = &tab.renderer_tx {
                            let _ = tx.send(BrowserToRenderer::SetVisible { visible });
                            let _ = tx.send(BrowserToRenderer::SetFocused { focused: visible });
                        }
                    }
                }
                // Record 135: focus loss is a good save point —
                // the user has stopped interacting with the
                // window, and unlike `CloseRequested` it is never
                // raced by teardown. A no-op when nothing changed.
                return self.schedule_geometry_save();
            }
            Message::RendererEvent(tab_id, event) => {
                let Some(tab_index) = self.tab_index(tab_id) else {
                    // An event for a closed tab: ignored.
                    return Task::none();
                };
                let is_active = tab_index == self.active_tab;
                // M10 Rec 1: CSP violations the shared loader
                // recorded since the last event — route each into
                // its own tab's console (a violation for a closed
                // tab is dropped, like any event for a closed
                // tab). The drain runs on every renderer event so
                // a violation surfaces within a tick of the
                // refused fetch, with no new IPC variant and no
                // new subscription — the broker is the shared
                // loader, and the shell already owns it. In
                // broker mode (the default) the loader did the
                // fetching, so this is where violations land; in
                // in-process mode the broker's loader never
                // fetches and the sink stays empty — the tab
                // thread drains its own loader on its tick
                // (`renderer.rs`).
                for (violation_tab_id, violation) in self.broker.drain_csp_violations() {
                    let Some(violation_tab_index) = self.tab_index(violation_tab_id) else {
                        continue;
                    };
                    self.tabs[violation_tab_index]
                        .push_console_lines(vec![violation.console_line()]);
                    // Record 124 (M10 Rec 2): the violation also
                    // fires a `SecurityPolicyViolationEvent` on
                    // the tab's document (enforce and report-only
                    // alike).
                    self.send_command_to(
                        violation_tab_id,
                        BrowserToRenderer::CspViolation {
                            report: violation.to_report(),
                        },
                    );
                }
                match event {
                    RendererToBrowser::DidCommit {
                        url,
                        status,
                        replace,
                        epoch,
                        meta_refresh,
                    } => {
                        eprintln!("[pluto] page loaded: {url}");
                        // Stage 18 (M9 stage 3): a commit is a
                        // new document — the inspector's tree,
                        // selection, and highlight are stale.
                        // Clear them and, while the panel is open,
                        // ask for the new root (the answer
                        // re-adopts the epoch, so a worker-side
                        // navigation's bump is picked up here).
                        // This runs before the `about:crashed`
                        // early return below — the crash page is
                        // a new document too.
                        self.clear_inspector(tab_index);
                        // Stage 25: a commit is a new document —
                        // the old page's cursor shape is stale.
                        // Reset here, before the `about:crashed`
                        // early return below, so the crash page
                        // resets it too.
                        self.tabs[tab_index].cursor_kind = pluto_ipc::CursorKind::Default;
                        if self.devtools_panel.is_some() {
                            self.request_inspector_root(tab_index);
                        }
                        // Record 138 (M10 Rec 4): a commit means
                        // the tab navigated on — any download it
                        // offered is abandoned (the worker dropped
                        // the body when this navigation started),
                        // so its prompt can never be answered;
                        // cancel the queued record and close the
                        // dialog. Downloads already streaming are
                        // untouched — they finish in the background.
                        self.cancel_tab_downloads(tab_id);
                        // Record 140 (M10 Rec 6): a commit is a
                        // new document — the old page's find
                        // results are stale. The bar stays open
                        // with its query; the count goes blank
                        // until the user searches again.
                        self.clear_find_results();
                        // Stage 13 Rec 12c: the crash page commits
                        // like any page, but it must not touch the
                        // URL, title, or history — the address bar
                        // keeps the real URL, and the crash status
                        // stays until Reload.
                        if url == "about:crashed" {
                            self.start_address_glow_fade(tab_index);
                            let tab = &mut self.tabs[tab_index];
                            tab.progress = None;
                            return Task::none();
                        }
                        self.start_address_glow_fade(tab_index);
                        let tab = &mut self.tabs[tab_index];
                        tab.active_url = url.clone();
                        if !tab.url_input_dirty {
                            tab.url_input = address_display(&url).to_string();
                        }
                        // Google hunt 2026-11-28: this commit
                        // belongs to `epoch`. Only clobber the
                        // title with the URL when no title for
                        // this epoch has arrived yet — a title
                        // read at commit time beats the URL.
                        tab.nav_epoch = epoch;
                        if tab.title_epoch != epoch {
                            tab.title = url.clone();
                        }
                        tab.status = status;
                        tab.progress = None;
                        tab.crashed = false;
                        tab.dead = false;
                        // History (R17): a back/forward commit only
                        // moves the index (already done in Back/Forward);
                        // a `location.replace()` commit rewrites the
                        // current entry in place (Stage 16 Phase 3,
                        // Rec 8 — finisher); any other commit — address
                        // bar, reload, link click — pushes a new entry
                        // after truncating the forward entries, unless
                        // it is the entry we are already on (a reload).
                        // A replace or push changes the length, so the
                        // worker is re-synced after either.
                        let mut history_changed = false;
                        let replaced_url = if replace {
                            tab.history
                                .get(tab.history_index)
                                .map(|entry| entry.url.clone())
                        } else {
                            None
                        };
                        if tab.history_nav {
                            tab.history_nav = false;
                        } else if replace {
                            if let Some(entry) = tab.history.get_mut(tab.history_index) {
                                entry.url = url.clone();
                                entry.state_json = None;
                                entry.scroll = (0.0, 0.0);
                                // A new URL means a new document —
                                // the old title is stale.
                                entry.title = None;
                            } else {
                                tab.history.push(HistoryEntry::new(url.clone()));
                                tab.history_index = tab.history.len() - 1;
                            }
                            history_changed = true;
                        } else if tab.history.is_empty()
                            || tab.history[tab.history_index].url != url
                        {
                            tab.history.truncate(tab.history_index + 1);
                            tab.history.push(HistoryEntry::new(url.clone()));
                            tab.history_index = tab.history.len() - 1;
                            history_changed = true;
                        }
                        if history_changed {
                            // Record 168: record the visit/replace
                            // in the append-merge history store
                            // (active tab only, as before — a
                            // background tab's session history is
                            // not the visit log).
                            let tab_id = tab.id;
                            if is_active {
                                match &replaced_url {
                                    Some(old) => {
                                        self.history_store.record_replace(old, &url)
                                    }
                                    None => self.history_store.record_visit(&url),
                                }
                            }
                            self.send_history_sync(tab_id);
                        }
                        // Record 141 (M10 Rec 7): a commit is a
                        // new document on a (possibly) new origin
                        // — apply that origin's stored zoom. The
                        // tab keeps its factor across same-origin
                        // navigations and reloads (no re-layout
                        // when nothing changed); a different
                        // origin's factor re-lays out the new page
                        // at it. This also re-applies a zoom
                        // dropped mid-navigation (a stale epoch at
                        // the worker) and a restarted worker's
                        // zoom. The epoch is the commit's own —
                        // the worker's current one.
                        let origin = pluto_ipc::origin_of(&url);
                        let stored = self.zoom_store.get(&origin);
                        if stored != self.tabs[tab_index].zoom {
                            let tab = &mut self.tabs[tab_index];
                            tab.zoom = stored;
                            tab.compositor.set_zoom(stored);
                            self.send_command_to(
                                tab_id,
                                BrowserToRenderer::SetZoom {
                                    factor: stored,
                                    epoch,
                                },
                            );
                        }
                        if is_active {
                            self.sync_window_title();
                        }
                        // Record 159: capture the tab thumbnail
                        // once the committed page's list presents
                        // (the request names the list showing
                        // now — the old page — so capture waits
                        // for a different one). A background tab's
                        // request stays pending until it is shown
                        // and painted.
                        {
                            let tab = &self.tabs[tab_index];
                            let current = Arc::as_ptr(&tab.compositor.display()) as usize;
                            tab.thumbnail.lock().unwrap().request(current);
                        }
                        // Record 100: the committed document asked
                        // for a meta refresh. Schedule it as a
                        // delayed task — the fire-time epoch guard
                        // in `Message::MetaRefresh` drops it when
                        // the tab has navigated on. The crash page
                        // never reaches here (early return above),
                        // so a crashed renderer cannot refresh.
                        if let Some((delay_ms, target)) = meta_refresh {
                            let tab_id = self.tabs[tab_index].id;
                            return Task::perform(
                                async move {
                                    tokio::time::sleep(
                                        std::time::Duration::from_millis(delay_ms),
                                    )
                                    .await;
                                    Message::MetaRefresh {
                                        tab_id,
                                        url: target,
                                        epoch,
                                    }
                                },
                                cosmic::Action::App,
                            );
                        }
                    }
                    RendererToBrowser::CursorChanged { kind } => {
                        // Stage 25: the worker's cursor shape for
                        // the page under the pointer — stored on
                        // the tab, so the viewport mirrors it on
                        // the next `view()` (iced re-queries
                        // `mouse_interaction` every update cycle).
                        // The worker only sends on change, so this
                        // is one store per shape change, not per
                        // mouse move. No redraw is forced: the
                        // viewport is rebuilt on every `view()`
                        // anyway.
                        self.tabs[tab_index].cursor_kind = kind;
                    }
                    RendererToBrowser::SubmitDisplayList {
                        epoch,
                        bytes,
                        resources: _,
                    } => {
                        // The list crosses as postcard bytes even
                        // in-process — the same bytes that cross IPC at
                        // M5. Decode and validate before installing: a
                        // corrupt or out-of-bounds list never reaches
                        // the GPU. Stage 11 Rec 1: the submit's own
                        // `resources` field travels EMPTY — the list
                        // validates against the tab's accumulated
                        // table, built from `ResourceReady` frames.
                        match DisplayList::from_bytes(&bytes) {
                            Ok(list) => {
                                let tab = &mut self.tabs[tab_index];
                                let resources = Arc::clone(&tab.resources);
                                match list.validate(&resources) {
                                    Ok(()) => {
                                        if tab.compositor.submit(epoch, Arc::new(list), resources)
                                        {
                                            // Pending, not active yet: the
                                            // next frame boundary activates
                                            // it (Stage 8 Rec 2).
                                            eprintln!(
                                                "[pluto] display list pending: epoch {epoch} (active {})",
                                                tab.compositor.epoch()
                                            );
                                        }
                                        // Stage 16 Phase 3, Rec 8
                                        // (finisher): the traversed /
                                        // reloaded page's scroll, restored
                                        // once the new list's max-scroll
                                        // is known — the clamp here is
                                        // against the NEW page's bounds.
                                        if let Some((x, y)) =
                                            tab.pending_scroll_restore.take()
                                        {
                                            tab.compositor.set_scroll(x, y);
                                        }
                                    }
                                    Err(err) => eprintln!(
                                        "[pluto] ignoring invalid display list (epoch {epoch}): {err:?}"
                                    ),
                                }
                            }
                            Err(err) => eprintln!(
                                "[pluto] ignoring undecodable display list (epoch {epoch}): {err:?}"
                            ),
                        }
                    }
                    RendererToBrowser::CompositingUpdate { epoch, updates } => {
                        // M6 Phase 2 (Rec 9): a transform/opacity-only
                        // change — patch the submitted list in place
                        // instead of installing a new one. The
                        // compositor targets the active list, or the
                        // pending one when it has not activated yet;
                        // a newer pending list already carries the
                        // new values, so the update is stale then.
                        let tab = &mut self.tabs[tab_index];
                        let patched =
                            tab.compositor.apply_compositing_update(epoch, &updates);
                        if patched > 0 {
                            eprintln!(
                                "[pluto] compositing update: {patched} items (epoch {epoch})"
                            );
                        }
                    }
                    RendererToBrowser::ResourceReady {
                        epoch: _,
                        resource_id,
                        resource,
                    } => {
                        // One decoded resource, out-of-band (Stage
                        // 11 Rec 1): accumulate it into the tab's
                        // table, so the next submit validates
                        // against it. The `epoch` is the navigation
                        // epoch — staleness is enforced worker-side
                        // (the worker drops stale outcomes before
                        // sending); the shell inserts what arrives.
                        // `Arc::make_mut` clones the table only
                        // when a submitted list still holds it.
                        // Record 151: an update to an id the
                        // table already holds is new pixels for
                        // a texture the GPU may already have
                        // uploaded (an animated GIF frame) — mark
                        // it dirty so the next prepare re-uploads
                        // just that texture (see
                        // `PaintRenderer::advance_image_frame`).
                        // A first insert needs no mark: the
                        // submit that follows it uploads the
                        // pixels fresh. Without this, the worker's
                        // identical-submit dedup would freeze
                        // GIFs — the list would never re-send,
                        // and nothing would tell the GPU the
                        // pixels changed.
                        let tab = &mut self.tabs[tab_index];
                        let was_present =
                            tab.resources.resources.contains_key(&resource_id);
                        Arc::make_mut(&mut tab.resources)
                            .resources
                            .insert(resource_id, resource);
                        if was_present {
                            tab.video_dirty.lock().unwrap().insert(resource_id);
                        }
                    }
                    RendererToBrowser::VideoFrame { epoch: _, frame } => {
                        // One decoded video frame, out-of-band
                        // (Stage 16 Phase 1, Rec 1): keep only the
                        // latest frame per element — a new frame
                        // overwrites the old one, so the shell
                        // never holds a backlog. Stage 16 Phase 2
                        // (Rec 5): the ACTIVE tab's frame is
                        // converted to RGBA at once and inserted
                        // under its deterministic blob id; a
                        // background tab's frame waits as YUV
                        // until the tab is selected (see
                        // `convert_stored_video_frames`), so an
                        // unseen tab never burns conversion time.
                        let is_active = tab_index == self.active_tab;
                        let tab = &mut self.tabs[tab_index];
                        let element_id = frame.element_id;
                        tab.video_frames.insert(element_id, frame);
                        if is_active {
                            self.convert_video_frame(tab_index, element_id);
                        }
                    }
                    RendererToBrowser::LoadProgress { epoch, received, total } => {
                        // 2026-12-20: progress for an already-
                        // committed (or superseded) navigation is
                        // stale — the worker's progress channel can
                        // emit the final chunk after DidCommit
                        // cleared progress, resurrecting the
                        // "Loading… N bytes" overlay on a loaded
                        // page. Only a newer-than-committed epoch
                        // is a live load.
                        if epoch <= self.tabs[tab_index].nav_epoch {
                            return Task::none();
                        }
                        // Stage 11 Rec 9: document-load progress —
                        // the address-bar glow (see `view`) plus the
                        // status text. Cleared on the next commit.
                        // A live load supersedes any post-load
                        // glow fade from the previous page.
                        let tab = &mut self.tabs[tab_index];
                        tab.progress = Some((received, total));
                        tab.progress_at = Some(std::time::Instant::now());
                        self.address_glow_fade = None;
                    }
                    RendererToBrowser::ConsoleLines { lines } => {
                        // Stage 17 (M9 stages 1–2): the worker's
                        // per-tick console drain — append to this
                        // tab's buffer (capped, oldest evicted).
                        // The lines are the page's own output, so
                        // they are stored as plain text and the
                        // panel renders them as plain text.
                        let tab = &mut self.tabs[tab_index];
                        tab.push_console_lines(lines);
                    }
                    RendererToBrowser::DevToolsEvalResult { result } => {
                        // Stage 17 (M9 stages 1–2): the REPL's
                        // answer for this tab — the snippet's value
                        // formatted on the tab thread (or the
                        // formatted exception). Level `""`: the
                        // panel renders it as-is, under the `>`
                        // echo the submit already stored.
                        let tab = &mut self.tabs[tab_index];
                        tab.push_console_lines(vec![(String::new(), result)]);
                    }
                    RendererToBrowser::DevToolsChildren {
                        epoch,
                        node,
                        children,
                    } => {
                        // Stage 18 (M9 stage 3): the lazy tree's
                        // answer. A stale epoch (older than the
                        // latest known) is dropped; a newer one is
                        // adopted — a worker-side navigation (a
                        // link click) bumps the worker's epoch
                        // without the shell sending
                        // `CommitNavigation`, so adoption is how
                        // the shell learns the new epoch. The
                        // answer lands in the per-tab tree cache,
                        // keyed by the node asked for.
                        let tab = &mut self.tabs[tab_index];
                        if epoch >= tab.inspector_epoch {
                            if epoch > tab.inspector_epoch {
                                tab.inspector_epoch = epoch;
                            }
                            tab.inspector_children.insert(node, children);
                        }
                    }
                    RendererToBrowser::DevToolsNode {
                        epoch,
                        node,
                        tag,
                        attrs,
                        computed,
                        geometry,
                        matched,
                    } => {
                        // Stage 18: the selected node's details.
                        // A stale epoch is dropped; an answer for
                        // a node that is no longer selected is
                        // dropped too (the user moved on). An
                        // empty tag means the node is gone from
                        // the document.
                        let tab = &mut self.tabs[tab_index];
                        if epoch < tab.inspector_epoch || tab.inspector_selected != Some(node) {
                            // Stale or superseded: ignore.
                        } else {
                            if epoch > tab.inspector_epoch {
                                tab.inspector_epoch = epoch;
                            }
                            // A fresh answer replaces the
                            // details the drafts were typed
                            // against — drop them, or a later
                            // submit would apply a stale (rule
                            // index, property) pair to a different
                            // rule's property.
                            tab.devtools_style_drafts.clear();
                            if tag.is_empty() {
                                tab.inspector_details = None;
                                tab.inspector_gone = true;
                            } else {
                                tab.inspector_details = Some(InspectorNodeDetails {
                                    tag,
                                    attrs,
                                    computed,
                                    // Unbox: the details struct
                                    // holds the box by value (the
                                    // `Box` exists only to keep the
                                    // IPC variant small).
                                    geometry: geometry.map(|b| *b),
                                    matched,
                                });
                                tab.inspector_gone = false;
                            }
                        }
                    }
                    RendererToBrowser::DevToolsPicked { epoch, node } => {
                        // Stage 18: the pick mode's answer. A
                        // stale epoch is dropped; a newer one is
                        // adopted. A hit selects the node —
                        // details + highlight, like a tree click.
                        // A miss (`None`) selects nothing.
                        let picked = {
                            let tab = &mut self.tabs[tab_index];
                            if epoch < tab.inspector_epoch {
                                None
                            } else {
                                if epoch > tab.inspector_epoch {
                                    tab.inspector_epoch = epoch;
                                }
                                match node {
                                    Some(id) => {
                                        tab.inspector_selected = Some(id);
                                        tab.inspector_details = None;
                                        tab.inspector_gone = false;
                                        Some(id)
                                    }
                                    None => None,
                                }
                            }
                        };
                        if let Some(id) = picked {
                            self.send_inspector_highlight(tab_index, Some(id));
                            let tab_id = self.tabs[tab_index].id;
                            self.send_command_to(
                                tab_id,
                                BrowserToRenderer::DevToolsInspectNode { node: id, epoch },
                            );
                        }
                    }
                    RendererToBrowser::TitleChanged { title, epoch } => {
                        // Stage 11 Rec 8: the tab's title, shown
                        // in the tab strip — and the window title,
                        // when this is the active tab.
                        // Google hunt 2026-11-28: a title whose
                        // epoch is older than the tab's current
                        // navigation is stale (a layout during a
                        // stalled fetch re-reading the previous
                        // page) and is dropped.
                        let tab = &mut self.tabs[tab_index];
                        if epoch < tab.nav_epoch {
                            return Task::none();
                        }
                        tab.title = title.clone();
                        tab.title_epoch = epoch;
                        // Record 139 (M10 Rec 5): the title
                        // belongs to the current history entry
                        // too, so the History panel can search
                        // it — and it persists with the entry.
                        // An empty title means "not known yet",
                        // not a title worth storing.
                        if let Some(entry) = tab.history.get_mut(tab.history_index)
                            && entry.url == tab.active_url
                        {
                            entry.title = if title.is_empty() {
                                None
                            } else {
                                Some(title)
                            };
                        }
                        if is_active {
                            // Record 168: title lands on the
                            // visit log's newest entry for the
                            // URL; an unchanged title writes
                            // nothing.
                            let entry_url = tab
                                .history
                                .get(tab.history_index)
                                .filter(|entry| entry.url == tab.active_url)
                                .map(|entry| entry.url.clone());
                            if let Some(entry_url) = entry_url {
                                let stored = if tab.title.is_empty() {
                                    None
                                } else {
                                    Some(tab.title.clone())
                                };
                                self.history_store.record_title(&entry_url, stored);
                            }
                            self.sync_window_title();
                        }
                    }
                    RendererToBrowser::FaviconChanged { resource_id } => {
                        // Stage 11 Rec 7: the tab's favicon, shown
                        // in the tab strip (`None` = default icon).
                        // Record 93 + 159: remember it by origin
                        // for instant restore at navigation start;
                        // the worker re-reports at every commit, so
                        // a remembered `None` (last attempt failed)
                        // is retried and overwritten, not a
                        // blacklist.
                        let tab = &mut self.tabs[tab_index];
                        let origin = pluto_ipc::origin_of(&tab.active_url);
                        tab.favicon_by_origin.insert(origin, resource_id);
                        tab.favicon_id = resource_id;
                    }
                    RendererToBrowser::LoadFailed { reason, epoch, .. } => {
                        // Site-compat Round 3: a failure whose epoch
                        // is older than the tab's current navigation
                        // is stale (a superseded navigation's late
                        // failure) and is dropped whole — same guard
                        // as `TitleChanged` above. It must not clear
                        // the inspector or touch the status line:
                        // those belong to the live page now.
                        let tab = &mut self.tabs[tab_index];
                        if epoch < tab.nav_epoch {
                            return Task::none();
                        }
                        // The error page is the tab's current
                        // document, so the failure's epoch becomes
                        // the tab's navigation epoch — a later,
                        // older failure is stale against it.
                        tab.nav_epoch = epoch;
                        // The worker already submitted the error page as
                        // a display list; the status line says why.
                        // Stage 18 (M9 stage 3): a failed load
                        // still lands a new document (the error
                        // page) — the inspector's tree is stale,
                        // like on a commit.
                        self.clear_inspector(tab_index);
                        if self.devtools_panel.is_some() {
                            self.request_inspector_root(tab_index);
                        }
                        self.start_address_glow_fade(tab_index);
                        let tab = &mut self.tabs[tab_index];
                        tab.status = format!("Failed: {reason}");
                        tab.progress = None;
                        // Record 138 (M10 Rec 4): a failed load
                        // abandons any download the tab offered —
                        // the worker dropped the body when this
                        // navigation failed, so the queued record
                        // can never stream; cancel it (and close
                        // its prompt) instead of leaving a row
                        // that waits forever.
                        self.cancel_tab_downloads(tab_id);
                    }
                    RendererToBrowser::DownloadOffered {
                        download_id,
                        url,
                        filename,
                        origin,
                        size,
                        needs_keep_confirmation,
                        epoch,
                    } => {
                        // Record 138 (M10 Rec 4): the worker
                        // offers a download — prompt always, no
                        // silent auto-save. A stale offer (an
                        // epoch older than the tab's current
                        // navigation) is dropped whole and the
                        // worker is told to forget it, like a
                        // stale `LoadFailed` above.
                        let tab = &mut self.tabs[tab_index];
                        if epoch < tab.nav_epoch {
                            self.send_command_to(
                                tab_id,
                                BrowserToRenderer::DownloadCancelled { download_id },
                            );
                            return Task::none();
                        }
                        let key = (tab_id, download_id);
                        let prompt = crate::downloads::DownloadPrompt {
                            filename,
                            origin,
                            size,
                            needs_keep_confirmation,
                        };
                        self.downloads.offer(key, &prompt, &url);
                        let tab = &mut self.tabs[tab_index];
                        tab.status = format!("Download: {} — choose where to save", prompt.filename);
                        tab.progress = None;
                        // The prompt opens at once when no other
                        // download dialog is open; otherwise the
                        // offer queues in the manager and the user
                        // reviews it from the Downloads panel
                        // (its row gets a Review button) — one
                        // prompt at a time, never a stack.
                        if self.download_dialog.is_none() {
                            self.download_dialog = Some(DownloadDialog::new(
                                key, tab_id, download_id, prompt, &url,
                            ));
                        }
                    }
                    RendererToBrowser::FindResults {
                        epoch,
                        total,
                        current,
                    } => {
                        // Record 140 (M10 Rec 6): the worker's
                        // answer to a `FindText` / `FindNavigate`
                        // — the count the bar shows. A stale
                        // answer (an epoch older than the tab's
                        // current navigation) is dropped: the bar
                        // keeps whatever it had (the new document
                        // cleared it at commit). Results from a
                        // background tab are dropped too — the bar
                        // follows the active tab, and a background
                        // answer must never overwrite the active
                        // tab's count.
                        if epoch < self.tabs[tab_index].nav_epoch || !is_active {
                            return Task::none();
                        }
                        if let Some(bar) = &mut self.find_bar {
                            bar.total = Some(total);
                            bar.current = current;
                            bar.tab_id = tab_id;
                        }
                    }
                    RendererToBrowser::SnapshotCaptured { result, .. } => {
                        // Record 172: a capture answer for the
                        // archiver — store it keyed by tab; the
                        // guest reads it synchronously on Save.
                        // A failed capture is logged, never
                        // stored over a good one.
                        match result {
                            Ok(page) => self.ext_tabs.store_capture(tab_id, page),
                            Err(e) => {
                                eprintln!("[pluto] tab capture failed: {e}");
                            }
                        }
                    }
                    RendererToBrowser::DownloadChunk { download_id, bytes } => {
                        // Record 138 (M10 Rec 4): one chunk of an
                        // accepted download — write it through the
                        // sink. A chunk for an unknown download
                        // (cancelled after the accept went out) is
                        // dropped; the temp file is already gone
                        // with the cancel.
                        let key = (tab_id, download_id);
                        if let Err(e) = self.downloads.write_chunk(key, &bytes) {
                            eprintln!("[pluto] download chunk dropped: {e}");
                        }
                    }
                    RendererToBrowser::DownloadStreamEnd { download_id } => {
                        // Record 138 (M10 Rec 4): the worker sent
                        // the last chunk — verify the size and
                        // finalise into the download folder. A
                        // size mismatch fails the record (the temp
                        // file is removed; no truncated file ever
                        // lands). The status line says where it
                        // saved.
                        let key = (tab_id, download_id);
                        match self.downloads.finish(key) {
                            Ok(dest) => {
                                let filename = self
                                    .downloads
                                    .record(key)
                                    .map(|record| record.filename.clone())
                                    .unwrap_or_else(|| "file".to_string());
                                let tab = &mut self.tabs[tab_index];
                                tab.status =
                                    format!("Downloaded {filename} to {}", dest.display());
                            }
                            Err(reason) => {
                                let tab = &mut self.tabs[tab_index];
                                tab.status = format!("Download failed: {reason}");
                            }
                        }
                    }
                    RendererToBrowser::DownloadGone { download_id } => {
                        // Record 138 (M10 Rec 4): the worker has
                        // no pending download for this id — an
                        // accept raced a new navigation, or a
                        // superseding offer replaced it. Fail the
                        // record (and close its prompt) instead of
                        // waiting on a stream that will never come.
                        let key = (tab_id, download_id);
                        self.downloads.fail(
                            key,
                            "the download is no longer available — the tab navigated away"
                                .to_string(),
                        );
                        if self
                            .download_dialog
                            .as_ref()
                            .is_some_and(|dialog| dialog.key == key)
                        {
                            self.download_dialog = None;
                        }
                        let tab = &mut self.tabs[tab_index];
                        tab.status = "Download cancelled — the tab navigated away".to_string();
                    }
                    RendererToBrowser::CancelResource { request_id } => {
                        // Stage 13 Rec 11: the fetch lives
                        // browser-side behind the broker — cancel it
                        // on the broker's scheduler. Record 105:
                        // the cancel carries the tab too — two tabs
                        // mint the same bare id, and a cancel for
                        // one tab must never touch the other's fetch.
                        self.broker.cancel(tab_id, request_id);
                    }
                    RendererToBrowser::SandboxReport {
                        layers,
                        self_test,
                    } => {
                        // Stage 13 Rec 12a + record 125 (M10 Rec
                        // 3): record the per-layer results and
                        // the self-test probes; derive the tab's
                        // sandbox state and show it in the status
                        // line — persistently, via the status-bar
                        // suffix (see `view()`), not just this
                        // one status write, which the next
                        // navigation would overwrite. A report
                        // arriving while the tab is crashed is a
                        // respawn: a fresh renderer recovered the
                        // tab on the next navigation.
                        let was_crashed = self.tabs[tab_index].crashed;
                        self.tabs[tab_index].sandbox_layers = layers;
                        self.tabs[tab_index].sandbox_self_test = self_test;
                        let tab = &mut self.tabs[tab_index];
                        match tab.sandbox_state() {
                            SandboxState::Disabled => {
                                eprintln!(
                                    "[pluto] sandbox DISABLED on tab {tab_id} — renderer unconfined"
                                );
                                tab.status =
                                    "Sandbox DISABLED — renderer unconfined".to_string();
                                tab.record_sandbox_event(SandboxEvent::SandboxDisabled);
                            }
                            SandboxState::SelfTestFailed => {
                                let checks: Vec<String> = tab
                                    .sandbox_self_test
                                    .iter()
                                    .filter(|(_, ok)| !*ok)
                                    .map(|(name, _)| name.clone())
                                    .collect();
                                eprintln!(
                                    "[pluto] sandbox self-test failed on tab {tab_id}: {}",
                                    checks.join(", ")
                                );
                                tab.status = format!(
                                    "Sandbox self-test failed: {}",
                                    checks.join(", ")
                                );
                                tab.record_sandbox_event(SandboxEvent::SelfTestFailed {
                                    checks,
                                });
                            }
                            SandboxState::Degraded => {
                                let off: Vec<String> = tab
                                    .sandbox_layers
                                    .iter()
                                    .filter(|(_, ok)| !*ok)
                                    .map(|(name, _)| name.clone())
                                    .collect();
                                eprintln!(
                                    "[pluto] sandbox degraded on tab {tab_id}: {} OFF",
                                    off.join(", ")
                                );
                                tab.status =
                                    format!("Sandbox degraded: {} OFF", off.join(", "));
                                tab.record_sandbox_event(SandboxEvent::Degraded { off });
                            }
                            SandboxState::Sandboxed => {
                                if was_crashed {
                                    eprintln!(
                                        "[pluto] renderer respawned on tab {tab_id} — sandbox ok"
                                    );
                                    tab.record_sandbox_event(
                                        SandboxEvent::RendererRespawned,
                                    );
                                }
                            }
                            SandboxState::Unknown | SandboxState::InProcess | SandboxState::Dead => {
                                // Unreachable for a report (a
                                // report means layers arrived),
                                // except Dead: a report from the
                                // fresh renderer of a dead tab
                                // stays dead until Reload, and
                                // the state derivation already
                                // says so — nothing to record.
                            }
                        }
                    }
                    RendererToBrowser::RendererMode { in_process } => {
                        // Record 125 (M10 Rec 3): the bridge fell
                        // back to the in-process worker — this
                        // tab's renderer is unsandboxed, and no
                        // `SandboxReport` will ever arrive for
                        // it. Say so loudly, in the status line
                        // and in the tab's event record, instead
                        // of leaving the tab looking merely
                        // "unknown".
                        if in_process {
                            eprintln!(
                                "[pluto] renderer running in-process on tab {tab_id} — unsandboxed"
                            );
                            let tab = &mut self.tabs[tab_index];
                            tab.renderer_in_process = true;
                            tab.status =
                                "Renderer running in-process (unsandboxed)".to_string();
                            tab.record_sandbox_event(SandboxEvent::InProcessFallback);
                        }
                    }
                    RendererToBrowser::Heartbeat => {
                        // Stage 13 Rec 12b: the watchdog lives in
                        // the bridge (`run_renderer_bridge`), which
                        // sees every event including heartbeats —
                        // the shell needs nothing here.
                    }
                    RendererToBrowser::RendererCrashed { reason } => {
                        // Stage 13 Rec 12c: the sad tab. NOTE the
                        // `renderer_tx` is KEPT: dropping it would
                        // close the bridge's command channel and
                        // the bridge would exit, so no later
                        // navigation could ever respawn the
                        // renderer (that was the pre-M5 behaviour —
                        // "the next navigation recovers" was a
                        // broken promise). The bridge stays alive
                        // with no renderer and respawns on the
                        // next `CommitNavigation`.
                        eprintln!("[pluto] renderer crashed: {reason}");
                        let now = std::time::Instant::now();
                        self.start_address_glow_fade(tab_index);
                        let tab = &mut self.tabs[tab_index];
                        tab.crashed = true;
                        tab.crash_reason = reason.clone();
                        tab.crash_times.retain(|t| now.duration_since(*t).as_secs() < 60);
                        tab.crash_times.push(now);
                        // Record 125 (M10 Rec 3): record the
                        // crash as a transition on the tab — a
                        // watchdog kill is its own event (the
                        // bridge's reason starts "renderer
                        // unresponsive (watchdog"), every other
                        // death carries its reason — so the
                        // kill/reload cycle is a durable record,
                        // not a log line.
                        if reason.starts_with("renderer unresponsive (watchdog") {
                            tab.record_sandbox_event(SandboxEvent::WatchdogKill {
                                reason: reason.clone(),
                            });
                        } else {
                            tab.record_sandbox_event(SandboxEvent::RendererCrashed {
                                reason: reason.clone(),
                            });
                        }
                        // Restart policy: three crashes in 60 s
                        // makes the tab dead — only Reload may
                        // navigate it until the user reloads.
                        let dead = tab.crash_times.len() >= 3;
                        if dead {
                            tab.dead = true;
                            tab.status = "Renderer crashed repeatedly — press Reload to retry"
                                .to_string();
                        } else {
                            tab.status =
                                format!("Renderer crashed: {reason} — press Reload to retry");
                        }
                        tab.progress = None;
                        if dead {
                            // A dead tab takes no further navigation
                            // — not even the crash page. A renderer
                            // whose layout thread died but whose
                            // process survived crashes every
                            // about:crashed load the same way
                            // ("layout actor is gone"), so
                            // re-navigating here spins forever
                            // (epochs 3–121+ on google.com,
                            // 2026-11-28) instead of leaving the
                            // tab dead for Reload. The stale list
                            // stays visible with the status above.
                            return Task::none();
                        }
                        // Show the crash page: the bridge respawns
                        // a fresh renderer for this navigation, and
                        // the worker renders `about:crashed`
                        // locally (no fetch). The resize/visibility
                        // re-sync follows so the fresh child lays
                        // the page out at the real window size.
                        // Stage 18 (M9 stage 3): the crash page
                        // is a `CommitNavigation` send too — the
                        // inspector's epoch moves with it.
                        if let Some(idx) = self.tab_index(tab_id) {
                            self.tabs[idx].inspector_epoch += 1;
                        }
                        self.send_command_to(
                            tab_id,
                            BrowserToRenderer::CommitNavigation {
                                url: "about:crashed".to_string(),
                                state_json: None,
                                traversal: false,
                                scroll: (0.0, 0.0),
                                // A crash reload is never a
                                // `noreferrer` open.
                                no_referrer: false,
                            },
                        );
                        let viewport = self.viewport;
                        self.send_command_to(
                            tab_id,
                            BrowserToRenderer::Resize {
                                width: viewport.0,
                                height: viewport.1,
                            },
                        );
                        let visible = self.visible;
                        self.send_command_to(
                            tab_id,
                            BrowserToRenderer::SetVisible { visible },
                        );
                        self.send_command_to(
                            tab_id,
                            BrowserToRenderer::SetFocused { focused: visible },
                        );
                        let dark = self.dark_theme;
                        self.send_command_to(tab_id, BrowserToRenderer::SetTheme { dark });
                    }
                    RendererToBrowser::ScrollViewport { dx, dy } => {
                        // Stage 8 Rec 9: the worker owns the wheel —
                        // containers first, and only the leftover delta
                        // comes back here as the viewport scroll.
                        self.tabs[tab_index].compositor.scroll_by(dx, dy);
                    }
                    RendererToBrowser::RequestResource(request) => {
                        eprintln!("[pluto-broker] shell got RequestResource id={} url={}", request.request_id, request.url);
                        // Stage 13 Rec 11: serve the request on the
                        // broker and forward its events to the tab as
                        // they arrive. The future runs serve + the
                        // forward loop itself (no extra spawn): the
                        // events channel closes when the fetch ends.
                        let Some(tx) = self.tabs[tab_index].renderer_tx.clone() else {
                            return Task::none();
                        };
                        let broker = Arc::clone(&self.broker);
                        let request_id = request.request_id;
                        return Task::perform(
                            async move {
                                let (events_tx, mut events_rx) =
                                    tokio::sync::mpsc::channel(64);
                                // Record 133: per-event forwarding is
                                // debug-only (`PLUTO_DEBUG_FORWARD=1`).
                                // One line per 16 KB chunk flooded the
                                // terminal on every page load; the
                                // per-request `forward end` summary
                                // below stays on.
                                let debug_forward = std::env::var_os("PLUTO_DEBUG_FORWARD")
                                    .is_some_and(|v| v == "1");
                                let serve = broker.serve(request, events_tx);
                                tokio::pin!(serve);
                                loop {
                                    tokio::select! {
                                        _ = &mut serve => {
                                            // serve ended — drain any
                                            // event still buffered in
                                            // events_rx (try_recv only:
                                            // serve has returned, so
                                            // nothing more will ever
                                            // arrive) before breaking,
                                            // or the terminal Done —
                                            // and any trailing chunks —
                                            // is dropped unread and the
                                            // renderer's fetch waits
                                            // forever. This was the
                                            // paint stall: `forward end
                                            // reason=serve-done
                                            // buffered=3` with no
                                            // preceding `forward event
                                            // … kind=done` (confirmed
                                            // on-box 2026-11-27).
                                            while let Ok(event) = events_rx.try_recv() {
                                                if debug_forward {
                                                    let (kind, bytes) = match &event {
                                                        pluto_ipc::ResourceEvent::ResponseHeaders { .. } => ("headers", 0),
                                                        pluto_ipc::ResourceEvent::BodyChunk { bytes, .. } => ("chunk", bytes.len()),
                                                        pluto_ipc::ResourceEvent::Done { .. } => ("done", 0),
                                                        pluto_ipc::ResourceEvent::Error { .. } => ("error", 0),
                                                        pluto_ipc::ResourceEvent::Cancelled { .. } => ("cancelled", 0),
                                                    };
                                                    eprintln!("[pluto-worker] forward event id={} kind={} bytes={}", request_id, kind, bytes);
                                                }
                                                if tx.send(BrowserToRenderer::ResourceEvent(event))
                                                    .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            eprintln!("[pluto-worker] forward end id={} reason=serve-done buffered={}", request_id, events_rx.len());
                                            break;
                                        }
                                        event = events_rx.recv() => match event {
                                            Some(event) => {
                                                if debug_forward {
                                                    let (kind, bytes) = match &event {
                                                        pluto_ipc::ResourceEvent::ResponseHeaders { .. } => ("headers", 0),
                                                        pluto_ipc::ResourceEvent::BodyChunk { bytes, .. } => ("chunk", bytes.len()),
                                                        pluto_ipc::ResourceEvent::Done { .. } => ("done", 0),
                                                        pluto_ipc::ResourceEvent::Error { .. } => ("error", 0),
                                                        pluto_ipc::ResourceEvent::Cancelled { .. } => ("cancelled", 0),
                                                    };
                                                    eprintln!("[pluto-worker] forward event id={} kind={} bytes={}", request_id, kind, bytes);
                                                }
                                                if tx.send(BrowserToRenderer::ResourceEvent(event))
                                                    .is_err()
                                                {
                                                    eprintln!("[pluto-worker] forward end id={} reason=send-failed buffered={}", request_id, events_rx.len());
                                                    break;
                                                }
                                            }
                                            None => {
                                                eprintln!("[pluto-worker] forward end id={} reason=channel-closed buffered={}", request_id, events_rx.len());
                                                break;
                                            }
                                        },
                                    }
                                }
                                Message::BrokerServeDone
                            },
                            cosmic::Action::App,
                        );
                    }
                    RendererToBrowser::HistoryPush { url, state_json } => {
                        // Stage 16 Phase 3, Rec 8 (finisher): the
                        // page's `pushState` — truncate the forward
                        // entries, append the new entry, update the
                        // address bar. The page being left keeps its
                        // scroll in its entry. The realm already
                        // updated its own length/index optimistically;
                        // `HistorySync` corrects it to the shell's.
                        let (tab_id, persist) = {
                            let tab = &mut self.tabs[tab_index];
                            if !tab.history.is_empty() {
                                let idx = tab.history_index;
                                tab.history[idx].scroll = tab.compositor.scroll();
                            }
                            tab.history.truncate(tab.history_index + 1);
                            tab.history.push(HistoryEntry {
                                url: url.clone(),
                                state_json,
                                scroll: (0.0, 0.0),
                                title: None,
                            });
                            tab.history_index = tab.history.len() - 1;
                            tab.active_url = url.clone();
                            if !tab.url_input_dirty {
                                tab.url_input = address_display(&url).to_string();
                            }
                            (tab.id, is_active)
                        };
                        if persist {
                            self.history_store.record_visit(&url);
                        }
                        if is_active {
                            self.sync_window_title();
                        }
                        self.send_history_sync(tab_id);
                    }
                    RendererToBrowser::HistoryReplace { url, state_json } => {
                        // `replaceState`: the current entry takes the
                        // new URL and state in place — no new entry,
                        // no truncation, no navigation. Empty history
                        // (a replace before the first commit) pushes.
                        let (tab_id, persist) = {
                            let tab = &mut self.tabs[tab_index];
                            let old_url = tab
                                .history
                                .get(tab.history_index)
                                .map(|entry| entry.url.clone());
                            if let Some(entry) = tab.history.get_mut(tab.history_index) {
                                entry.url = url.clone();
                                entry.state_json = state_json;
                                // A new URL means a new document —
                                // the old title is stale.
                                entry.title = None;
                            } else {
                                tab.history.push(HistoryEntry {
                                    url: url.clone(),
                                    state_json,
                                    scroll: (0.0, 0.0),
                                    title: None,
                                });
                                tab.history_index = tab.history.len() - 1;
                            }
                            tab.active_url = url.clone();
                            if !tab.url_input_dirty {
                                tab.url_input = address_display(&url).to_string();
                            }
                            (tab.id, if is_active { old_url } else { None })
                        };
                        if let Some(old_url) = persist {
                            self.history_store.record_replace(&old_url, &url);
                        }
                        if is_active {
                            self.sync_window_title();
                        }
                        self.send_history_sync(tab_id);
                    }
                    RendererToBrowser::HistoryGo { delta } => {
                        // `history.back()` / `forward()` / `go(n)`
                        // from JS: the shell moves the index (clamped)
                        // and navigates with a traversal commit — the
                        // worker restores the entry's state and fires
                        // `popstate`. A delta that moves nowhere is a
                        // no-op (no message back).
                        if delta != 0 {
                            let target = {
                                let tab = &self.tabs[tab_index];
                                let len = tab.history.len() as i32;
                                let idx = tab.history_index as i32 + delta;
                                idx.clamp(0, len.saturating_sub(1)) as usize
                            };
                            self.traverse_to_tab(tab_index, target);
                            let tab_id = self.tabs[tab_index].id;
                            self.send_history_sync(tab_id);
                        }
                    }
                    RendererToBrowser::WindowOpen {
                        open_id,
                        url,
                        target,
                        noopener,
                        noreferrer,
                    } => {
                        // Record 107: `window.open` from this tab's
                        // page. `noreferrer` implies `noopener`.
                        // The opener's worker is answered with the
                        // tab id its `WindowProxy` resolves
                        // against — for every path, including a
                        // `_self` navigation (the proxy then
                        // addresses this window).
                        let noopener = noopener || noreferrer;
                        let answer = |shell: &mut Self, open_id: u64, id: u64| {
                            shell.send_command_to(
                                tab_id,
                                BrowserToRenderer::WindowOpened { open_id, tab_id: id },
                            );
                        };
                        match target.to_ascii_lowercase().as_str() {
                            "_self" | "_parent" | "_top" => {
                                // Same browsing context (Pluto has
                                // no frames, so parent / top ==
                                // self): navigate this tab.
                                // Record 116: a `noreferrer` open
                                // suppresses the `Referer` on this
                                // navigation's fetch.
                                self.tabs[tab_index].pending_no_referrer = noreferrer;
                                self.commit_tab(tab_index, url);
                                answer(self, open_id, tab_id);
                            }
                            "" | "_blank" => {
                                let new_id = self.open_script_tab(
                                    url,
                                    None,
                                    (Some(tab_id), noopener),
                                );
                                // Record 116: the new tab's first
                                // fetch carries no `Referer` when
                                // the open said `noreferrer` — the
                                // flag is consumed by the
                                // `RendererReady` flush.
                                if let Some(idx) = self.tab_index(new_id) {
                                    self.tabs[idx].pending_no_referrer = noreferrer;
                                }
                                answer(self, open_id, new_id);
                            }
                            _ => {
                                // Named target: reuse the tab with
                                // this name when one exists
                                // (navigate it), else open a new
                                // named tab. Names are
                                // case-sensitive; only the
                                // `_blank` / `_self` / `_parent` /
                                // `_top` keywords match
                                // case-insensitively.
                                if let Some(idx) = self
                                    .tabs
                                    .iter()
                                    .position(|t| t.name.as_deref() == Some(target.as_str()))
                                {
                                    let target_id = self.tabs[idx].id;
                                    // Record 116: a `noreferrer`
                                    // open suppresses the `Referer`
                                    // on this navigation's fetch.
                                    self.tabs[idx].pending_no_referrer = noreferrer;
                                    self.commit_tab(idx, url);
                                    answer(self, open_id, target_id);
                                } else {
                                    let new_id = self.open_script_tab(
                                        url,
                                        Some(target),
                                        (Some(tab_id), noopener),
                                    );
                                    // Record 116: the new tab's
                                    // first fetch carries no
                                    // `Referer` when the open said
                                    // `noreferrer`.
                                    if let Some(idx) = self.tab_index(new_id) {
                                        self.tabs[idx].pending_no_referrer = noreferrer;
                                    }
                                    answer(self, open_id, new_id);
                                }
                            }
                        }
                    }
                    RendererToBrowser::WindowClose { target_tab_id } => {
                        // Record 107: `window.close()` /
                        // `WindowProxy.close()` — only a tab opened
                        // by script closes; a close ask for a
                        // user-opened tab (or a missing tab) is a
                        // no-op. The last tab never closes either
                        // (`close_tab` guards that).
                        let close_id = target_tab_id.unwrap_or(tab_id);
                        if let Some(idx) = self.tab_index(close_id)
                            && self.tabs[idx].script_opened
                        {
                            self.close_tab(idx);
                        }
                    }
                    RendererToBrowser::WindowName { name } => {
                        // Record 107: `window.name` was set — an
                        // empty name means unnamed.
                        self.tabs[tab_index].name =
                            if name.is_empty() { None } else { Some(name) };
                    }
                    RendererToBrowser::CrossTabMessage {
                        target_tab_id,
                        data_json,
                        target_origin,
                        source_origin,
                    } => {
                        // Record 107: forward a `postMessage` to
                        // the target tab's worker. A missing /
                        // closed target drops it silently — the
                        // sender never learns the target is gone.
                        self.send_command_to(
                            target_tab_id,
                            BrowserToRenderer::CrossTabMessage {
                                source_tab_id: tab_id,
                                data_json,
                                target_origin,
                                source_origin,
                            },
                        );
                    }
                    RendererToBrowser::BroadcastMessage {
                        message_id,
                        channel,
                        data_json,
                        source_origin,
                    } => {
                        // Record 182: fan a BroadcastChannel post
                        // out to every other tab. Receivers check
                        // origin against their endpoints and dedupe
                        // by message id (in-process tabs already
                        // heard it through the shared bus).
                        let targets: Vec<u64> = self
                            .tabs
                            .iter()
                            .map(|t| t.id)
                            .filter(|id| *id != tab_id)
                            .collect();
                        for target in targets {
                            self.send_command_to(
                                target,
                                BrowserToRenderer::BroadcastMessage {
                                    message_id: message_id.clone(),
                                    channel: channel.clone(),
                                    data_json: data_json.clone(),
                                    source_origin: source_origin.clone(),
                                    source_tab_id: tab_id,
                                },
                            );
                        }
                    }
                    RendererToBrowser::MetaCsp {
                        policy,
                        report_only,
                    } => {
                        // Record 124 (M10 Rec 2): the worker's
                        // parser saw a `<meta http-equiv=
                        // "Content-Security-Policy">` — extend the
                        // broker's policy container with it, so
                        // the fetch gate applies the meta policy
                        // to subresources discovered after the
                        // meta element. (The broker's container is
                        // shared across tabs, like the header
                        // policies it already holds.)
                        self.broker
                            .loader()
                            .csp_policies()
                            .lock()
                            .unwrap()
                            .add_meta_policy(&policy, report_only);
                    }
                    RendererToBrowser::CspViolation { report } => {
                        // Record 124 (M10 Rec 2): the worker
                        // recorded a violation itself (a blocked
                        // inline script, a refused `data:`
                        // script) — record it into the broker's
                        // scheduler, so it flows through the same
                        // drain as broker-recorded violations
                        // (console line, violation event, report
                        // send).
                        self.broker.loader().record_csp_violation(
                            tab_id,
                            pluto_net::csp::Violation::from_report(&report),
                        );
                    }
                    RendererToBrowser::WebSocketOpen {
                        socket_id,
                        url,
                        protocols,
                        origin,
                    } => {
                        // Stage 16 Phase 3, Rec 11 (finisher): the
                        // worker asked for a socket — run the pump on
                        // the broker (the renderer never opens a
                        // socket itself) and forward its events to
                        // this tab's renderer as they arrive. The
                        // pump's command sender is kept per tab so
                        // `WebSocketSend` / `WebSocketClose` reach it.
                        let (commands_tx, commands_rx) = tokio::sync::mpsc::channel(64);
                        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(64);
                        self.tabs[tab_index].ws_commands.insert(socket_id, commands_tx);
                        let Some(tx) = self.tabs[tab_index].renderer_tx.clone() else {
                            return Task::none();
                        };
                        let broker = Arc::clone(&self.broker);
                        return Task::perform(
                            async move {
                                let serve = broker.serve_websocket(
                                    socket_id, url, protocols, origin, commands_rx, events_tx,
                                );
                                tokio::pin!(serve);
                                loop {
                                    tokio::select! {
                                        _ = &mut serve => {
                                            // Drain any event still
                                            // buffered in events_rx
                                            // before breaking (same
                                            // race as the document
                                            // fetch loop: a frame
                                            // buffered when the pump
                                            // ends would otherwise be
                                            // dropped unread).
                                            while let Ok(event) = events_rx.try_recv() {
                                                if tx.send(BrowserToRenderer::WebSocketEvent {
                                                    socket_id,
                                                    event,
                                                })
                                                .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            break;
                                        }
                                        event = events_rx.recv() => match event {
                                            Some(event) => {
                                                if tx.send(BrowserToRenderer::WebSocketEvent {
                                                    socket_id,
                                                    event,
                                                })
                                                .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            None => break,
                                        },
                                    }
                                }
                                Message::WebSocketDone(socket_id)
                            },
                            cosmic::Action::App,
                        );
                    }
                    RendererToBrowser::WebSocketSend {
                        socket_id,
                        data,
                        is_binary,
                    } => {
                        // Forward to the pump's command channel; a
                        // closed or unknown socket drops the frame
                        // (the worker already treats a closed socket
                        // as an error on its next operation).
                        if let Some(commands) = self.tabs[tab_index].ws_commands.get(&socket_id)
                        {
                            let _ = commands.try_send(crate::broker::WsCommand::Send {
                                data,
                                is_binary,
                            });
                        }
                    }
                    RendererToBrowser::WebSocketClose {
                        socket_id,
                        code,
                        reason,
                    } => {
                        if let Some(commands) = self.tabs[tab_index].ws_commands.get(&socket_id)
                        {
                            let _ = commands.try_send(crate::broker::WsCommand::Close {
                                code,
                                reason,
                            });
                        }
                    }
                    // Stage 4: frame messages/load are consumed by
                    // parent renderer; reaching shell means top-level
                    // relay with nowhere to go — drop honestly.
                    RendererToBrowser::FramePostMessage { .. } => {}
                    RendererToBrowser::FrameLoaded { .. } => {}
                }
            }
            Message::BrokerServeDone => {}
            Message::BlockerRefreshDone(outcome) => {
                // M10 Rec 1: the lists are already swapped in —
                // this only reports. Always a log line; if the
                // terminal panel happens to be open, the summary
                // lands there too (the in-app command's
                // "refreshing…" was printed when it ran, so this
                // is its answer; a startup refresh is just
                // housekeeping in the log).
                match outcome {
                    Some(outcome) => {
                        let summary = outcome.summary();
                        if summary.is_empty() {
                            eprintln!("[pluto] blocker refresh: no lists configured");
                        } else {
                            eprintln!("[pluto] blocker refresh: {summary}");
                        }
                        if let Some(panel) = self.devtools_panel.as_mut() {
                            panel.push_terminal_lines(&format!(
                                "blocker refresh: {}",
                                if summary.is_empty() {
                                    "no lists configured".to_string()
                                } else {
                                    summary
                                }
                            ));
                        }
                    }
                    None => {
                        eprintln!("[pluto] blocker refresh: no profile list dir");
                        if let Some(panel) = self.devtools_panel.as_mut() {
                            panel.push_terminal_lines(
                                "blocker refresh: no profile list dir",
                            );
                        }
                    }
                }
            }
            Message::WebSocketDone(socket_id) => {
                // The pump is gone: drop its command sender from
                // whichever tab held it (a closed tab's map is
                // already gone with the tab).
                for tab in &mut self.tabs {
                    tab.ws_commands.remove(&socket_id);
                }
            }
            Message::ViewportResized(width, height) => {
                // Degenerate sizes (minimised window) carry no layout;
                // a real size arrives when the window is restored.
                if width < 1.0 || height < 1.0 {
                    return Task::none();
                }
                // Skip when nothing changed: the widget only publishes
                // on a bounds change, and the layout is deterministic
                // at a fixed size, so a repeat would be pure waste.
                if (width, height) == self.viewport {
                    return Task::none();
                }
                self.viewport = (width, height);
                // A resize re-lays out, so a new list is expected —
                // on the active tab, the one presenting frames. The
                // resize itself goes to EVERY tab's worker: they all
                // share the window size, and a background tab must
                // not keep a stale viewport for when it is selected.
                self.active_mut().compositor.note_expected_list();
                for tab in &mut self.tabs {
                    // Record 161: resize through the embed view.
                    RendererView::new(&mut tab.renderer_tx).resize(width, height);
                }
            }
            Message::PageScrollbarSet { axis, scroll } => {
                // Record 161: scrollbar drag / track jump. The
                // shell owns the visible offset — move the
                // compositor (it clamps) — and mirror it into
                // the worker through the embed view so fixed /
                // sticky layout and `window.scrollY` agree.
                let tab = self.active_mut();
                let (x, y) = tab.compositor.scroll();
                let (x, y) = match axis {
                    scrollbar::Axis::Vertical => (x, scroll),
                    scrollbar::Axis::Horizontal => (scroll, y),
                };
                tab.compositor.set_scroll(x, y);
                let (x, y) = tab.compositor.scroll();
                RendererView::new(&mut tab.renderer_tx).set_scroll(x, y);
            }
            Message::Scrolled {
                x,
                y,
                dx,
                dy,
                delta_mode,
            } => {
                // Stage 8 Rec 9: the wheel goes to the worker whole
                // — it owns nested containers, and only the leftover
                // delta comes back as `ScrollViewport`. The shell
                // synthesises the gesture phase from the gap since
                // the last wheel: a first wheel, or one after
                // >200 ms idle, begins a gesture; the rest continue
                // it. (`Ended` is synthesised worker-side by
                // timeout.) Widget coords -> page coords: add the
                // viewport scroll offset.
                let now = std::time::Instant::now();
                let phase = match self.last_wheel {
                    Some(last) if now.duration_since(last) < std::time::Duration::from_millis(200) => {
                        pluto_ipc::WheelPhase::Changed
                    }
                    _ => pluto_ipc::WheelPhase::Began,
                };
                self.last_wheel = Some(now);
                // Record 143 (M10 Rec 8): reverse scrolling
                // flips the vertical delta here, before the
                // worker sees it — the page, nested containers,
                // and wheel chaining all reverse together,
                // because the worker owns them all from this one
                // forwarded delta. Horizontal scrolling (dx) is
                // never flipped, and zoom has no wheel gesture
                // (keyboard/menu only, record 141), so nothing
                // else changes. Touchpad two-finger scroll
                // arrives through the same WheelScrolled event,
                // so it reverses too.
                let dy = reverse_scroll_dy(dy, self.reverse_scrolling);
                // Record 141 (M10 Rec 7): widget -> page coords
                // divides by the tab's zoom (see `page_coords`).
                let (px, py) = self.page_coords(x, y);
                self.view_input(InputEvent::Wheel {
                    x: px,
                    y: py,
                    dx,
                    dy,
                    delta_mode,
                    phase,
                    modifiers: self.modifiers,
                    timestamp_ms: timestamp_ms(),
                });
            }
            Message::PointerMoved { x, y } => {
                // Widget coords -> page coords; the worker hit-tests
                // for hover restyle (Stage 8 Rec 9) and coalesces
                // moves to the latest per frame. `button` is None
                // (a move presses nothing); `buttons` is the mask
                // of buttons currently held (for dragging).
                let (px, py) = self.page_coords(x, y);
                self.view_input(InputEvent::Pointer {
                    kind: pluto_ipc::PointerKind::Move,
                    x: px,
                    y: py,
                    button: None,
                    buttons: self.buttons_held,
                    modifiers: self.modifiers,
                    timestamp_ms: timestamp_ms(),
                    pointer_id: 0,
                });
            }
            Message::PointerDown { x, y, button } => {
                // Stage 18 (M9 stage 3): pick mode intercepts
                // the next primary click on the web view — it is
                // NOT forwarded to the page. The widget coords
                // become page coords with the same `x + scroll`
                // pattern as a normal click, and the worker
                // answers with the hit node (`DevToolsPicked`).
                if button == 0
                    && let Some(panel) = self.devtools_panel.as_mut()
                    && panel.view == DevToolsView::Elements
                    && panel.pick_mode
                {
                    panel.pick_mode = false;
                    let (px, py) = self.page_coords(x, y);
                    let epoch = self.active().inspector_epoch;
                    self.send_command(BrowserToRenderer::DevToolsPickNode {
                        x: px,
                        y: py,
                        epoch,
                    });
                    return Task::none();
                }
                // Record the held button before forwarding, so the
                // event's own `buttons` mask includes it.
                self.buttons_held |= 1 << button;
                let (px, py) = self.page_coords(x, y);
                self.view_input(InputEvent::Pointer {
                    kind: pluto_ipc::PointerKind::Down,
                    x: px,
                    y: py,
                    button: Some(button),
                    buttons: self.buttons_held,
                    modifiers: self.modifiers,
                    timestamp_ms: timestamp_ms(),
                    pointer_id: 0,
                });
            }
            Message::PointerUp { x, y, button } => {
                // Clear the released button before forwarding, so
                // the event's own `buttons` mask excludes it.
                self.buttons_held &= !(1 << button);
                let (px, py) = self.page_coords(x, y);
                self.view_input(InputEvent::Pointer {
                    kind: pluto_ipc::PointerKind::Up,
                    x: px,
                    y: py,
                    button: Some(button),
                    buttons: self.buttons_held,
                    modifiers: self.modifiers,
                    timestamp_ms: timestamp_ms(),
                    pointer_id: 0,
                });
            }
            Message::KeyEvent {
                key,
                code,
                pressed,
                repeat,
                modifiers,
            } => {
                // The modifiers ride every key event, so the
                // shell's copy stays current for pointer/wheel
                // events, which carry no modifiers of their own.
                self.modifiers = modifiers;
                // Stage 21 (M9 stage 6): F12 toggles the DevTools
                // dropdown — on press only, never forwarded to the
                // page (a page listening for F12 keydown stops
                // receiving it while Pluto is focused — see the
                // Stage 21 note in ARCHITECTURE.md). Escape does
                // nothing in the panel (Joel's call, research
                // Q4): it falls through to the page exactly as
                // before, whether the panel is open or not.
                if pressed && !repeat && key == "F12" {
                    return self.toggle_devtools();
                }
                // Stage 21: Tab completion and Up/Down history in
                // the DevTools terminal — only while the terminal
                // input is focused (see `terminal_focused`), and
                // never with Ctrl held (Ctrl+Tab still cycles
                // tabs). The keys fall through to the page
                // otherwise.
                if pressed
                    && !repeat
                    && !modifiers.ctrl
                    && !modifiers.meta
                    && self
                        .devtools_panel
                        .as_ref()
                        .is_some_and(|p| p.view == DevToolsView::Terminal && p.terminal_focused)
                {
                    match key.as_str() {
                        "Tab" => {
                            return self.terminal_complete_tab();
                        }
                        "ArrowUp" => {
                            self.terminal_history_step(-1);
                            return Task::none();
                        }
                        "ArrowDown" => {
                            self.terminal_history_step(1);
                            return Task::none();
                        }
                        _ => {}
                    }
                }
                // Escape dismisses the hamburger menu when it
                // is open — same transient-overlay idiom as
                // the find bar below.
                if pressed && !repeat && key == "Escape" && self.menu_open {
                    self.menu_open = false;
                    return Task::none();
                }
                // Record 140 (M10 Rec 6): Escape closes the find
                // bar when it is open — on press only, never
                // forwarded to the page. With no bar open,
                // Escape falls through to the page exactly as
                // before (unlike the DevTools panel, where
                // Escape does nothing by Joel's call — the find
                // bar is a transient overlay, so Escape dismisses
                // it, the Firefox idiom).
                if pressed && !repeat && key == "Escape" && self.find_bar.is_some() {
                    self.close_find();
                    return Task::none();
                }
                // Record 144 (M10 Rec 8): Escape closes the
                // canvas when it is open — after the find bar
                // (which closes first), on press only, never
                // forwarded to the page. Closing never closes a
                // tab; the active tab is unchanged.
                if pressed && !repeat && key == "Escape" && self.canvas_open {
                    self.close_canvas();
                    return Task::none();
                }
                // Round B: while the address-bar suggestion
                // dropdown is open, Up / Down / Escape belong
                // to it, not the page — this is the path for
                // keys no widget captured (the captured-key
                // listener covers the focused-input case).
                // Arrows may repeat; Escape is one press.
                if pressed
                    && !modifiers.ctrl
                    && !modifiers.meta
                    && !modifiers.alt
                    && self.address_suggest.is_open()
                    && !self.address_suggest_blocked()
                {
                    match key.as_str() {
                        "ArrowDown" => {
                            return self
                                .update(Message::AddressSuggestKey(SuggestKey::Down));
                        }
                        "ArrowUp" => {
                            return self
                                .update(Message::AddressSuggestKey(SuggestKey::Up));
                        }
                        "Escape" if !repeat => {
                            return self.update(Message::AddressSuggestKey(
                                SuggestKey::Dismiss,
                            ));
                        }
                        _ => {}
                    }
                }
                // Stage 11 Rec 4: tab shortcuts, intercepted here
                // — never forwarded to the page. Ctrl+T opens a
                // tab, Ctrl+W closes the active tab, Ctrl+Tab
                // cycles to the next tab, Ctrl+Shift+F freezes /
                // unfreezes the active tab (record 110). Only on
                // press (not release, not auto-repeat).
                if pressed && !repeat && modifiers.ctrl {
                    match key.as_str() {
                        "t" | "T" => {
                            // Record 93: Ctrl+T is the keyboard
                            // form of the "+" button — a blank tab,
                            // like `Message::NewTab`.
                            return self.open_new_tab();
                        }
                        "w" | "W" => {
                            let index = self.active_tab;
                            self.close_tab(index);
                            return Task::none();
                        }
                        "f" | "F" if modifiers.shift => {
                            // Record 110: freeze / unfreeze the
                            // active tab. Shift is required, so a
                            // plain Ctrl+F (find-in-page, M10 Rec
                            // 6) stays free for the find bar.
                            self.toggle_freeze_tab();
                            return Task::none();
                        }
                        "f" | "F" => {
                            // Record 140 (M10 Rec 6): plain
                            // Ctrl+F opens the find bar (and
                            // focuses its input) — never forwarded
                            // to the page.
                            return self.open_find();
                        }
                        "g" | "G" => {
                            // Record 140 (M10 Rec 6): Ctrl+G steps
                            // to the next match, Ctrl+Shift+G to
                            // the previous one — the Firefox idiom
                            // for stepping without touching the
                            // input. With no bar open, either opens
                            // the bar first (then Enter / Ctrl+G
                            // searches).
                            if self.find_bar.is_none() {
                                return self.open_find();
                            }
                            if modifiers.shift {
                                self.send_find_navigate(false);
                            } else {
                                self.send_find_navigate(true);
                            }
                            return Task::none();
                        }
                        "=" | "+" => {
                            // Record 141 (M10 Rec 7): Ctrl+= /
                            // Ctrl++ steps the page zoom in — never
                            // forwarded to the page.
                            self.zoom_in();
                            return Task::none();
                        }
                        "-" | "_" => {
                            // Record 141 (M10 Rec 7): Ctrl+- steps
                            // the page zoom out — never forwarded
                            // to the page.
                            self.zoom_out();
                            return Task::none();
                        }
                        "0" => {
                            // Record 141 (M10 Rec 7): Ctrl+0 resets
                            // the page zoom to 100% — never
                            // forwarded to the page.
                            self.zoom_reset();
                            return Task::none();
                        }
                        "Tab" => {
                            let next = (self.active_tab + 1) % self.tabs.len();
                            // Record 110: cycling is a selection —
                            // the shared path starts the slide.
                            self.select_tab(next);
                            return Task::none();
                        }
                        _ => {}
                    }
                }
                self.view_input(InputEvent::Key {
                    key,
                    code,
                    pressed,
                    repeat,
                    modifiers,
                    timestamp_ms: timestamp_ms(),
                });
            }
            Message::Back => {
                let index = self.active().history_index;
                if index > 0 {
                    self.traverse_to(index - 1);
                }
            }
            Message::Forward => {
                let tab = self.active();
                let index = tab.history_index + 1;
                if index < tab.history.len() {
                    self.traverse_to(index);
                }
            }
            Message::ToggleBookmark => {
                // Follow-up UI work (2026-11-27): the star opens
                // the bookmark dialog instead of toggling. The
                // name prefills with the page title (the URL
                // until the first TitleChanged arrives); a page
                // that is already bookmarked opens prefilled for
                // editing, with a Remove button in the dialog.
                let url = self.active().active_url.clone();
                if !url.is_empty() {
                    let title = self.active().title.clone();
                    let existing = self.bookmarks.bookmark(&url);
                    self.bookmark_dialog =
                        Some(BookmarkDialog::new(&url, &title, existing));
                    self.menu_open = false;
                    self.panel = None;
                    self.close_bar_popups();
                    // The name is selected on open (Firefox does
                    // this too): focus the name field, then select
                    // all of it, so typing replaces the prefill.
                    return cosmic::iced::widget::operation::focus::<
                        cosmic::Action<Message>,
                    >("bookmark-dialog-name")
                    .chain(cosmic::iced::widget::operation::select_all(
                        "bookmark-dialog-name",
                    ));
                }
            }
            Message::BookmarkDialogNameChanged(name) => {
                if let Some(dialog) = self.bookmark_dialog.as_mut() {
                    dialog.name = name;
                }
            }
            Message::BookmarkDialogUrlChanged(url) => {
                if let Some(dialog) = self.bookmark_dialog.as_mut() {
                    dialog.url = url;
                }
            }
            Message::BookmarkDialogTagsChanged(tags) => {
                if let Some(dialog) = self.bookmark_dialog.as_mut() {
                    dialog.tags = tags;
                }
            }
            Message::BookmarkDialogKeywordChanged(keyword) => {
                if let Some(dialog) = self.bookmark_dialog.as_mut() {
                    dialog.keyword = keyword;
                }
            }
            Message::BookmarkDialogToggleTags => {
                if let Some(dialog) = self.bookmark_dialog.as_mut() {
                    dialog.show_tags = !dialog.show_tags;
                }
            }
            Message::BookmarkDialogTagToggle(tag) => {
                if let Some(dialog) = self.bookmark_dialog.as_mut() {
                    dialog.tags = toggle_tag_in_text(&dialog.tags, &tag);
                }
            }
            Message::BookmarkDialogPickFavicon => {
                // The chooser runs as an iced task: the OS dialog
                // is async (portal on Linux), and the decode
                // happens in the task, off the UI thread.
                return Task::perform(
                    async {
                        Message::BookmarkDialogFaviconPicked(pick_favicon_file().await)
                    },
                    cosmic::Action::App,
                );
            }
            Message::BookmarkDialogFaviconPicked(picked) => {
                let Some(dialog) = self.bookmark_dialog.as_mut() else {
                    return Task::none();
                };
                match picked {
                    // Cancelled: leave the dialog exactly as it
                    // was (keep any earlier pick and error).
                    None => {}
                    Some(Ok((bytes, decoded))) => {
                        dialog.custom_favicon = Some((decoded, bytes));
                        dialog.error = None;
                    }
                    Some(Err(reason)) => {
                        dialog.error = Some(format!(
                            "Couldn't use that image ({reason}) — try a PNG, JPEG, GIF, WebP, ICO or SVG file."
                        ));
                    }
                }
            }
            Message::BookmarkDialogSave => {
                let Some(dialog) = self.bookmark_dialog.take() else {
                    return Task::none();
                };
                // The edited URL wins, trimmed; an emptied URL
                // falls back to the original. An empty name falls
                // back to the (new) URL — a bookmark always has
                // something to show.
                let url = if dialog.url.trim().is_empty() {
                    dialog.original_url.clone()
                } else {
                    dialog.url.trim().to_string()
                };
                let title = if dialog.name.trim().is_empty() {
                    url.clone()
                } else {
                    dialog.name.trim().to_string()
                };
                let tags = parse_tags(&dialog.tags);
                let keyword = {
                    let keyword = dialog.keyword.trim().to_string();
                    if keyword.is_empty() {
                        None
                    } else {
                        Some(keyword)
                    }
                };
                // When editing and the URL moved onto one that is
                // already bookmarked elsewhere, keep the original
                // URL and save the rest in place — never silently
                // merge two bookmarks.
                let target = if dialog.editing
                    && url != dialog.original_url
                    && self.bookmarks.is_bookmarked(&url)
                {
                    dialog.original_url.clone()
                } else {
                    url.clone()
                };
                // A fresh pick replaces the stored favicon; no
                // pick keeps the bookmark's existing one
                // (editing) or none (new). A failed favicon
                // write logs and keeps the bookmark — the title
                // still saves. When the URL moved, the stored
                // favicon file moves with it (the old file is
                // deleted); a fresh pick replaces it and the old
                // file is deleted too.
                let mut favicon = self
                    .bookmarks
                    .bookmark(&dialog.original_url)
                    .and_then(|b| b.favicon.clone());
                let mut decoded = None;
                if let Some((picked, bytes)) = dialog.custom_favicon {
                    match save_bookmark_favicon(&target, &bytes) {
                        Ok(name) => {
                            favicon = Some(name);
                            decoded = Some(picked);
                        }
                        Err(e) => {
                            eprintln!("[pluto] could not save custom favicon: {e}");
                        }
                    }
                } else if target != dialog.original_url && favicon.is_some() {
                    // The favicon file is named by the URL's
                    // hash, so a moved bookmark needs its file
                    // re-saved under the new URL.
                    if let Some(bytes) = load_bookmark_favicon(&dialog.original_url) {
                        if save_bookmark_favicon(&target, &bytes).is_ok() {
                            favicon = Some(bookmark_favicon_file_name(&target));
                        }
                        delete_bookmark_favicon(&dialog.original_url);
                    }
                }
                if let Some(decoded) = decoded {
                    self.bookmark_favicons.insert(target.clone(), decoded);
                } else if target != dialog.original_url {
                    // No fresh pick: carry the decoded icon to
                    // the new URL, or drop it when there was
                    // none to carry.
                    if let Some(decoded) = self
                        .bookmark_favicons
                        .remove(&dialog.original_url)
                    {
                        self.bookmark_favicons.insert(target.clone(), decoded);
                    }
                }
                if dialog.editing {
                    if target != dialog.original_url {
                        self.bookmarks.set_url(&dialog.original_url, &target);
                    }
                    self.bookmarks.set_title(&target, &title);
                    self.bookmarks.set_favicon(&target, favicon);
                    self.bookmarks.set_tags(&target, tags);
                    self.bookmarks.set_keyword(&target, keyword);
                } else {
                    self.bookmarks
                        .add_full(&target, &title, favicon, tags, keyword);
                }
                save_bookmarks(&mut self.bookmarks);
            }
            Message::BookmarkDialogCancel => {
                self.bookmark_dialog = None;
            }
            Message::BookmarkDialogRemove => {
                if let Some(dialog) = self.bookmark_dialog.take() {
                    self.remove_bookmark(&dialog.original_url);
                }
            }
            Message::ToggleMenu => {
                self.menu_open = !self.menu_open;
                if self.menu_open {
                    self.panel = None;
                    self.close_bar_popups();
                }
            }
            Message::CloseMenu => {
                self.menu_open = false;
            }
            Message::ShowHistory => {
                self.menu_open = false;
                // Record 139 (M10 Rec 5): the panel opens
                // unfiltered — a stale query from the last
                // visit would hide entries for no reason.
                self.history_search = String::new();
                self.panel = Some(Panel::History);
                self.close_bar_popups();
            }
            Message::HistorySearchChanged(query) => {
                self.history_search = query;
            }
            Message::ShowDownloads => {
                self.menu_open = false;
                self.panel = Some(Panel::Downloads);
                self.close_bar_popups();
            }
            Message::DownloadDialogFilenameChanged(filename) => {
                if let Some(dialog) = self.download_dialog.as_mut() {
                    dialog.filename = filename;
                }
            }
            Message::DownloadSave => {
                let Some(dialog) = self.download_dialog.take() else {
                    return Task::none();
                };
                let Some(dest_dir) =
                    crate::downloads::DownloadManager::default_download_dir()
                else {
                    let mut dialog = dialog;
                    dialog.error = Some(
                        "No home directory — pick a location with Save As…".to_string(),
                    );
                    self.download_dialog = Some(dialog);
                    return Task::none();
                };
                let filename = dialog.filename.clone();
                self.save_download(dialog, dest_dir, filename);
            }
            Message::DownloadSaveAs => {
                let Some(dialog) = &self.download_dialog else {
                    return Task::none();
                };
                let filename = dialog.filename.clone();
                return Task::perform(
                    async move { Message::DownloadSaveAsPicked(pick_download_path(&filename).await) },
                    cosmic::Action::App,
                );
            }
            Message::DownloadSaveAsPicked(picked) => {
                let Some(dialog) = self.download_dialog.take() else {
                    // The prompt closed while the picker was out
                    // (the tab navigated on) — nothing to save.
                    return Task::none();
                };
                let Some(path) = picked else {
                    // The picker was cancelled — the prompt stays
                    // open, so the user can Save or Cancel.
                    self.download_dialog = Some(dialog);
                    return Task::none();
                };
                let filename = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| dialog.filename.clone());
                let dest_dir = path.parent().map(|dir| dir.to_path_buf()).or_else(
                    crate::downloads::DownloadManager::default_download_dir,
                );
                let Some(dest_dir) = dest_dir else {
                    let mut dialog = dialog;
                    dialog.error = Some(
                        "No folder for this file — pick a location with Save As…".to_string(),
                    );
                    self.download_dialog = Some(dialog);
                    return Task::none();
                };
                self.save_download(dialog, dest_dir, filename);
            }
            Message::DownloadCancel => {
                let Some(dialog) = self.download_dialog.take() else {
                    return Task::none();
                };
                self.downloads.cancel(dialog.key);
                self.send_command_to(
                    dialog.tab_id,
                    BrowserToRenderer::DownloadCancelled {
                        download_id: dialog.download_id,
                    },
                );
            }
            Message::DownloadReview(key) => {
                // Reopen the prompt for a queued download (its
                // row's Review button). A prompt already open for
                // another download is replaced — that offer stays
                // queued in the manager and can be reviewed again
                // from the panel.
                let Some(record) = self.downloads.record(key) else {
                    return Task::none();
                };
                if record.state != crate::downloads::DownloadState::Queued {
                    return Task::none();
                }
                let prompt = crate::downloads::DownloadPrompt {
                    filename: record.filename.clone(),
                    origin: record.origin.clone(),
                    size: record.expected_size,
                    needs_keep_confirmation: record.needs_keep_confirmation,
                };
                self.download_dialog = Some(DownloadDialog::new(
                    key,
                    key.0,
                    key.1,
                    prompt,
                    &record.url.clone(),
                ));
            }
            Message::DownloadPanelCancel(key) => {
                let state = self
                    .downloads
                    .record(key)
                    .map(|record| record.state);
                self.downloads.cancel(key);
                if self
                    .download_dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.key == key)
                {
                    self.download_dialog = None;
                }
                // Only a waiting or streaming download has a
                // worker-side body to drop; a finished record's
                // cancel is a no-op and needs no answer.
                if matches!(
                    state,
                    Some(
                        crate::downloads::DownloadState::Queued
                            | crate::downloads::DownloadState::Downloading
                    )
                ) {
                    self.send_command_to(
                        key.0,
                        BrowserToRenderer::DownloadCancelled { download_id: key.1 },
                    );
                }
            }
            Message::DownloadPanelOpenFolder(key) => {
                // Open the folder holding a completed download
                // in the file manager (best-effort: a missing
                // `xdg-open` just logs, it never errors the UI).
                if let Some(record) = self.downloads.record(key)
                    && let Some(dest) = &record.dest_path
                    && let Some(folder) = dest.parent()
                {
                    let folder = folder.to_path_buf();
                    if let Err(e) = std::process::Command::new("xdg-open")
                        .arg(&folder)
                        .spawn()
                    {
                        eprintln!("[pluto] could not open folder {}: {e}", folder.display());
                    }
                }
            }
            Message::ClosePanel => {
                self.panel = None;
                self.close_bar_popups();
            }
            Message::GlowTick => {
                // Record 158: stale progress settles — if the
                // active tab's progress events stopped for
                // GLOW_STALE_PROGRESS_SECS without a commit /
                // failure / crash clearing them, the load has
                // settled silently; clear the progress and run
                // the normal flash + fade instead of leaving
                // the arc frozen mid-animation (rocket.com).
                if self.address_glow_fade.is_none() {
                    let stale = self.active().progress.is_some()
                        && self.active().progress_at.is_some_and(|at| {
                            at.elapsed().as_secs_f32()
                                >= address_glow::GLOW_STALE_PROGRESS_SECS
                        });
                    if stale {
                        let index = self.active_tab;
                        self.start_address_glow_fade(index);
                        self.tabs[index].progress = None;
                        self.tabs[index].progress_at = None;
                    }
                }
                // Address-bar glow (2026-11-30): advance the
                // post-load flash + fade; at the end of the fade
                // the glow is gone (and the ticker with it — see
                // `glow_animating`).
                if let Some(elapsed) = self.address_glow_fade.as_mut() {
                    *elapsed += HOVER_TICK.as_secs_f32();
                    if *elapsed
                        >= address_glow::GLOW_FLASH_HOLD_SECS + address_glow::GLOW_FADE_SECS
                    {
                        self.address_glow_fade = None;
                    }
                }
            }
            Message::NavigateTo(url) => {
                self.menu_open = false;
                self.panel = None;
                self.close_bar_popups();
                // A History-panel click is a traversal to that entry
                // when it is one (state + scroll restore, `popstate`
                // after the commit); a bookmark click is a fresh
                // navigation. Repeated URLs pick the newest entry —
                // the panel cannot tell them apart either.
                if let Some(index) = self
                    .active()
                    .history
                    .iter()
                    .rposition(|entry| entry.url == url)
                {
                    self.traverse_to(index);
                } else {
                    self.commit(url);
                }
            }
            Message::RemoveBookmark(url) => {
                self.remove_bookmark(&url);
                self.close_bar_popups();
            }
            Message::ToggleBookmarksBar => {
                self.show_bookmarks_bar = !self.show_bookmarks_bar;
                self.save_prefs();
                self.menu_open = false;
                if !self.show_bookmarks_bar {
                    // A hidden bar shows no pencil and no chips —
                    // edit mode and the folder dropdown go with it.
                    self.bookmarks_edit_mode = false;
                    self.close_bar_popups();
                }
            }
            Message::ToggleReverseScrolling => {
                // Record 143: flip and persist at once — the
                // next wheel event already uses the new value,
                // so the toggle takes effect immediately, with
                // no restart and no worker round-trip.
                self.reverse_scrolling = !self.reverse_scrolling;
                self.save_prefs();
            }
            Message::ToggleJavaScript => {
                // Record 171: flip + persist at once. Only new
                // tabs read it (each tab captures the flag at
                // creation), so no live renderer restarts.
                self.javascript = !self.javascript;
                self.save_prefs();
            }
            Message::SettingsUserAgentChanged(mode) => {
                // Record 174: persist + apply at once (wire
                // immediately, new tabs' navigator via env).
                self.user_agent = mode.key().to_string();
                self.apply_user_agent();
                self.save_prefs();
            }
            Message::CycleSiteUserAgent => {
                if let Some(host) = self.current_site_host() {
                    let mut overrides =
                        pluto_net::parse_ua_overrides(&self.user_agent_overrides);
                    let next = match overrides.get(&host) {
                        None => Some(pluto_net::UaProfile::ChromeLinux),
                        Some(pluto_net::UaProfile::ChromeLinux) => {
                            Some(pluto_net::UaProfile::FirefoxLinux)
                        }
                        Some(pluto_net::UaProfile::FirefoxLinux) => {
                            Some(pluto_net::UaProfile::Pluto)
                        }
                        _ => None,
                    };
                    match next {
                        Some(mode) => {
                            overrides.insert(host, mode);
                        }
                        None => {
                            overrides.remove(&host);
                        }
                    }
                    self.user_agent_overrides =
                        pluto_net::format_ua_overrides(&overrides);
                    self.apply_user_agent();
                    self.save_prefs();
                }
            }
            Message::ToggleHttpsOnly => {
                // Record 149: flip the shared preference and
                // persist it at once — the fetch pipeline reads
                // the same lock, so the next navigation already
                // uses the new value, with no restart and no
                // worker round-trip.
                let loader = self.broker.loader();
                let enabled = !loader.https_only().lock().unwrap().enabled;
                crate::security::set_https_only_enabled(loader, enabled);
            }
            Message::ToggleBookmarksEditMode => {
                self.bookmarks_edit_mode = !self.bookmarks_edit_mode;
                self.close_bar_popups();
            }
            Message::BarContextMenuBookmark(url) => {
                // The chip's right-click area reports before the
                // bar's (see `bar_context_chip`): this menu
                // stands, and the bar's handler for the same
                // click becomes a no-op.
                self.bar_context_menu = Some(BarContextMenu::Bookmark { url });
                self.bar_context_chip = true;
            }
            Message::BarContextMenuFolder(id) => {
                self.bar_context_menu = Some(BarContextMenu::Folder { id });
                self.bar_context_chip = true;
            }
            Message::BarContextMenuBar => {
                if self.bar_context_chip {
                    // A chip right-clicked first — its menu is
                    // already open; this background event belongs
                    // to the same click, so it does nothing.
                    self.bar_context_chip = false;
                } else {
                    self.bar_context_menu = Some(BarContextMenu::Bar);
                }
            }
            Message::BarAddBookmark => {
                self.close_bar_popups();
                let url = self.active().active_url.clone();
                if !url.is_empty() {
                    let title = self.active().title.clone();
                    if self.bookmarks.add(&url, &title) {
                        save_bookmarks(&mut self.bookmarks);
                    }
                }
            }
            Message::BarAddFolder => {
                self.bar_context_menu = None;
                self.folder_dialog = Some(FolderDialog {
                    name: "New folder".to_string(),
                });
            }
            Message::BarAddBookmarkHere(folder_id) => {
                self.close_bar_popups();
                let url = self.active().active_url.clone();
                if !url.is_empty() {
                    let title = self.active().title.clone();
                    if self.bookmarks.add_to_folder(&folder_id, &url, &title) {
                        save_bookmarks(&mut self.bookmarks);
                    }
                }
            }
            Message::BarEditBookmarks => {
                self.bookmarks_edit_mode = true;
                self.close_bar_popups();
            }
            Message::BarHideBookmarksBar => {
                self.show_bookmarks_bar = false;
                self.save_prefs();
                self.bookmarks_edit_mode = false;
                self.close_bar_popups();
            }
            Message::BarEditBookmark(url) => {
                self.close_bar_popups();
                let title = self
                    .bookmarks
                    .bookmark(&url)
                    .map(|bookmark| bookmark.title.clone())
                    .unwrap_or_else(|| url.clone());
                let existing = self.bookmarks.bookmark(&url);
                self.bookmark_dialog =
                    Some(BookmarkDialog::new(&url, &title, existing));
                return cosmic::iced::widget::operation::focus::<
                    cosmic::Action<Message>,
                >("bookmark-dialog-name")
                .chain(cosmic::iced::widget::operation::select_all(
                    "bookmark-dialog-name",
                ));
            }
            Message::BarRemoveFolder(id) => {
                self.remove_folder(&id);
                self.close_bar_popups();
            }
            Message::ToggleFolderPopup(id) => {
                self.bar_context_menu = None;
                self.open_folder = if self.open_folder.as_deref() == Some(id.as_str()) {
                    None
                } else {
                    Some(id)
                };
            }
            Message::FolderDialogNameChanged(name) => {
                if let Some(dialog) = self.folder_dialog.as_mut() {
                    dialog.name = name;
                }
            }
            Message::FolderDialogSave => {
                if let Some(dialog) = self.folder_dialog.take() {
                    self.bookmarks.add_folder(&dialog.name);
                    save_bookmarks(&mut self.bookmarks);
                }
            }
            Message::FolderDialogCancel => {
                self.folder_dialog = None;
            }
            Message::ShowSettings => {
                self.open_settings_tab();
            }
            Message::ShowDevTools => {
                // Stage 17 (M9 stages 1–2): the console panel,
                // opened from the hamburger menu like the settings
                // dialog. The panel follows the active tab; the
                // tabs keep their console lines while it is
                // closed, so reopening shows what was captured.
                // Stage 18 (M9 stage 3): opening also asks the
                // active tab's worker for the inspector's root
                // children — the Elements view's first load.
                // Stage 21 (M9 stage 6): the open is the
                // Guake-style dropdown — see `open_devtools`.
                return self.open_devtools();
            }
            Message::CloseDevTools => {
                // Stage 18 (M9 stage 3): closing clears the
                // highlight on the active tab's worker (the
                // worker re-collects without it) and the
                // selection — the highlight must never survive
                // DevTools closing. The tree cache and expanded
                // set stay, so reopening re-requests only the
                // root and re-expands from the cache. Stage 21:
                // closing is instant — see `close_devtools`.
                self.close_devtools();
            }
            Message::ToggleCanvas => {
                // Record 144 (M10 Rec 8): the hamburger menu's
                // "Canvas" entry — the same toggle Escape and
                // the `canvas` terminal commands run.
                if self.canvas_open {
                    self.close_canvas();
                } else {
                    self.open_canvas();
                }
            }
            Message::OpenFind => {
                // Record 140 (M10 Rec 6): Ctrl+F / the menu's
                // "Find in Page" — open the bar and focus its
                // input.
                return self.open_find();
            }
            Message::ZoomIn => {
                // Record 141 (M10 Rec 7): the menu's "Zoom In"
                // (the keyboard form is Ctrl+=, handled in the
                // key handler above).
                self.zoom_in();
            }
            Message::ZoomOut => {
                // Record 141 (M10 Rec 7): the menu's "Zoom Out"
                // (the keyboard form is Ctrl+-, handled in the
                // key handler above).
                self.zoom_out();
            }
            Message::ZoomReset => {
                // Record 141 (M10 Rec 7): the menu's "Reset Zoom"
                // (the keyboard form is Ctrl+0, handled in the
                // key handler above).
                self.zoom_reset();
            }
            Message::CloseFind => {
                // Record 140 (M10 Rec 6): Escape / the bar's ×
                // button — close the bar and clear the search.
                self.close_find();
            }
            Message::FindQueryChanged(query) => {
                // Record 140 (M10 Rec 6): typing re-searches as
                // the user types — the worker answers with
                // `FindResults` and the bar shows the new count.
                // The results belong to the active tab: a query
                // typed after a tab switch starts a fresh search
                // there.
                if let Some(bar) = &mut self.find_bar {
                    bar.query = query;
                    bar.total = None;
                    bar.current = None;
                }
                self.send_find_text();
            }
            Message::FindNext => {
                // Record 140 (M10 Rec 6): Enter in the input /
                // Ctrl+G — step to the next match (or search
                // first, when no search has run yet).
                self.send_find_navigate(true);
            }
            Message::FindPrevious => {
                // Record 140 (M10 Rec 6): Ctrl+Shift+G — step
                // to the previous match.
                self.send_find_navigate(false);
            }
            Message::FindToggleCase => {
                // Record 140 (M10 Rec 6): flip "Match case" and
                // re-search with the current query.
                if let Some(bar) = &mut self.find_bar {
                    bar.case_sensitive = !bar.case_sensitive;
                    bar.total = None;
                    bar.current = None;
                }
                self.send_find_text();
            }
            Message::FindToggleWholeWord => {
                // Record 140 (M10 Rec 6): flip "Whole word" and
                // re-search with the current query.
                if let Some(bar) = &mut self.find_bar {
                    bar.whole_word = !bar.whole_word;
                    bar.total = None;
                    bar.current = None;
                }
                self.send_find_text();
            }
            Message::ToggleDevTools => {
                // Stage 21 (M9 stage 6): F12's path — see
                // `toggle_devtools`.
                return self.toggle_devtools();
            }
            Message::DevToolsTick => {
                // Stage 21: one slide frame — advance toward the
                // target by the same 1/18 step as the hover
                // flyout, so the drop takes ~0.3 s.
                if let Some(panel) = self.devtools_panel.as_mut() {
                    if panel.slide_progress < panel.slide_target {
                        panel.slide_progress =
                            (panel.slide_progress + HOVER_TICK_STEP).min(panel.slide_target);
                    } else if panel.slide_progress > panel.slide_target {
                        panel.slide_progress =
                            (panel.slide_progress - HOVER_TICK_STEP).max(panel.slide_target);
                    }
                }
            }
            Message::WindowResized(width, height) => {
                // Stage 21: degenerate sizes (minimised window)
                // carry no layout; a real size arrives when the
                // window is restored.
                if width >= 1.0 && height >= 1.0 {
                    self.window_size = (width, height);
                    // Record 135: a real size is new geometry —
                    // mark it dirty for the debounced save.
                    self.geometry_dirty = true;
                    // Record 158: a resize (maximise /
                    // un-maximise) ends any running glow fade —
                    // the flash outline was traced for the old
                    // bar geometry and must not linger detached
                    // across the new one. A live load's glow
                    // redraws from current bounds every frame
                    // and is untouched.
                    self.address_glow_fade = None;
                }
                // Corner fix (2026-11-30): a resize is exactly
                // when libcosmic overwrites `sharp_corners` with
                // the maximized flag (false for a floating window)
                // — re-assert it now, and again after a short
                // delay, so the re-assert lands after libcosmic's
                // `is_maximized` round-trip. The delayed task is
                // the one that sticks; the immediate set covers
                // the case where the overwrite already happened.
                self.core.window.sharp_corners = true;
                return Task::batch(vec![
                    Task::perform(
                        async {
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            Message::SharpCornersReassert
                        },
                        cosmic::Action::App,
                    ),
                    // Record 135: the debounced geometry save.
                    self.schedule_geometry_save(),
                ]);
            }
            Message::DisplayScaleChanged(scale) => {
                let scale = if scale.is_finite() && scale > 0.0 {
                    scale.clamp(0.1, 16.0)
                } else {
                    1.0
                };
                if scale != self.display_scale {
                    self.display_scale = scale;
                    let tab_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
                    for tab_id in tab_ids {
                        self.send_command_to(
                            tab_id,
                            BrowserToRenderer::SetDisplayScale { scale },
                        );
                    }
                }
            }
            Message::WindowMoved(x, y) => {
                // Record 135: track the position for the
                // geometry save. A move during a drag fires
                // constantly; the save is debounced, so this
                // only marks dirty and schedules.
                if x.is_finite() && y.is_finite() {
                    self.window_position = Some((x, y));
                    self.geometry_dirty = true;
                }
                return self.schedule_geometry_save();
            }
            Message::WindowMinimize => {
                return self.core.minimize(None);
            }
            Message::WindowToggleMaximize => {
                return self.core.toggle_maximize(None);
            }
            Message::WindowClose => {
                note_window_close_requested();
                // Same close libcosmic's Action::Close performs
                // (Pluto has no on_app_exit override): close the
                // main window; CloseRequested still fires for
                // the best-effort geometry save.
                if let Some(id) = self.core.main_window_id() {
                    return cosmic::iced::window::close(id);
                }
            }
            Message::WindowCloseRequested => {
                // Record 135: best-effort save on close. The
                // window closes immediately after this event, so
                // this schedule usually never fires — the
                // debounced save from the last geometry event is
                // the reliable one. Returning the schedule costs
                // nothing and covers a slow close.
                return self.schedule_geometry_save();
            }
            Message::SaveWindowGeometry(generation) => {
                // Record 135: only the latest generation saves;
                // older delayed saves are stale. The maximised
                // flag needs a live query — libcosmic's
                // `core.window.is_maximized` is never maintained
                // on this (X11) path, so ask the shell instead
                // of reading a stale field.
                if generation != self.geometry_save_gen || !self.geometry_dirty {
                    return Task::none();
                }
                return cosmic::iced::window::is_maximized(cosmic::iced::window::Id::RESERVED)
                    .map(move |maximized| {
                        cosmic::Action::App(Message::WindowGeometryResolved { generation, maximized })
                    });
            }
            Message::WindowGeometryResolved { generation, maximized } => {
                // Record 135: re-check the generation — a newer
                // geometry event may have arrived during the
                // `is_maximized` round-trip.
                if generation != self.geometry_save_gen || !self.geometry_dirty {
                    return Task::none();
                }
                self.geometry_dirty = false;
                let geometry = WindowGeometry {
                    width: self.window_size.0,
                    height: self.window_size.1,
                    position: self.window_position,
                    maximized,
                };
                // A degenerate size must never overwrite the
                // last good rect (a minimised window reports
                // 0, and `WindowResized` already ignores those
                // — this is the belt to those braces).
                if geometry.width.is_finite()
                    && geometry.height.is_finite()
                    && geometry.width >= GEOMETRY_MIN_WIDTH
                    && geometry.height >= GEOMETRY_MIN_HEIGHT
                {
                    self.window_geometry = Some(geometry);
                    self.save_prefs();
                }
            }
            Message::SharpCornersReassert => {
                // See `WindowResized`: Pluto wants square corners
                // always — a floating window must not be re-rounded
                // by libcosmic's maximized-flag overwrite.
                self.core.window.sharp_corners = true;
            }
            Message::MetaRefresh {
                tab_id,
                url,
                epoch,
            } => {
                // Record 100: a meta-refresh delay elapsed. The
                // epoch guard is the whole point — the refresh
                // belongs to the commit that reported it, and a
                // tab that navigated on (or was closed) must not
                // be yanked back. A reload bumps the epoch too,
                // so a refreshing page that the user reloaded does
                // not double-refresh.
                let Some(tab_index) = self.tab_index(tab_id) else {
                    return Task::none();
                };
                if self.tabs[tab_index].nav_epoch != epoch {
                    return Task::none();
                }
                eprintln!("[pluto] meta refresh: {url}");
                self.commit_tab(tab_index, url);
            }
            Message::DevToolsResizeStart => {
                if let Some(panel) = self.devtools_panel.as_mut() {
                    panel.resizing = true;
                }
            }
            Message::DevToolsResizeEnd => {
                self.end_devtools_resize();
            }
            Message::DevToolsPointerMoved(_x, y) => {
                // Stage 21: the drag — the panel's top is the
                // window's top, so its height is the pointer's y,
                // clamped to the resize range. Saved on release,
                // not per move.
                if let Some(panel) = self.devtools_panel.as_mut() && panel.resizing {
                    panel.height_frac = (y / self.window_size.1)
                        .clamp(DEVTOOLS_HEIGHT_MIN_FRAC, DEVTOOLS_HEIGHT_MAX_FRAC);
                }
            }
            Message::DevToolsPointerReleased => {
                self.end_devtools_resize();
            }
            Message::TerminalInputChanged(draft) => {
                if let Some(panel) = self.devtools_panel.as_mut() {
                    panel.terminal_input = draft;
                    panel.terminal_focused = true;
                }
            }
            Message::TerminalSubmit => {
                // Stage 21: take the line out of the panel (the
                // borrow ends here — the executor needs &mut
                // self), echo it, and run it through the one
                // shared command handler. A blank line is a
                // no-op; a parse failure prints clap's usage /
                // error text (or the help text for `help`).
                let Some(line) = self.devtools_panel.as_mut().and_then(|panel| {
                    let line = std::mem::take(&mut panel.terminal_input);
                    if line.trim().is_empty() {
                        None
                    } else {
                        panel.terminal_history.push(line.clone());
                        panel.terminal_history_index = None;
                        panel.push_terminal_line(format!("$ {line}"));
                        Some(line)
                    }
                }) else {
                    return Task::none();
                };
                return match pluto_cli_core::parse_command_line(&line) {
                    Ok(cmd) => {
                        let outcome = self.execute_cli_command(cmd);
                        if let Some(panel) = self.devtools_panel.as_mut() {
                            panel.push_terminal_lines(&outcome.output);
                        }
                        outcome.task
                    }
                    Err(text) => {
                        if !text.is_empty()
                            && let Some(panel) = self.devtools_panel.as_mut()
                        {
                            panel.push_terminal_lines(&text);
                        }
                        Task::none()
                    }
                };
            }
            Message::TerminalClear => {
                if let Some(panel) = self.devtools_panel.as_mut() {
                    panel.terminal_lines.clear();
                }
            }
            Message::CliRequest(envelope) => {
                // Stage 21: one socket command — the same
                // handler the terminal uses, and the answer goes
                // back on the envelope's channel.
                let outcome = self.execute_cli_command(envelope.request.command);
                let response = pluto_cli_core::CliResponse {
                    id: envelope.request.id,
                    ok: outcome.ok,
                    output: outcome.output,
                };
                let _ = envelope.respond_to.send(response);
                return outcome.task;
            }
            Message::DevToolsView(view) => {
                if let Some(panel) = self.devtools_panel.as_mut() {
                    panel.view = view;
                }
                // Stage 21: the view persists — reopening
                // restores the last view.
                self.devtools_view = view;
                self.save_prefs();
            }
            Message::DevToolsTogglePick => {
                if let Some(panel) = self.devtools_panel.as_mut() {
                    panel.pick_mode = !panel.pick_mode;
                }
            }
            Message::DevToolsToggleNode(id) => {
                // Stage 18: expand the node — ask the worker for
                // its children (the cached answer lands in
                // `inspector_children`) — or collapse it, which
                // needs no query; the cached children stay for
                // the next expansion.
                let index = self.active_tab;
                let expanding = {
                    let tab = &mut self.tabs[index];
                    if tab.inspector_expanded.contains(&id) {
                        tab.inspector_expanded.remove(&id);
                        false
                    } else {
                        tab.inspector_expanded.insert(id);
                        true
                    }
                };
                if expanding {
                    let (tab_id, epoch) = {
                        let tab = &self.tabs[index];
                        (tab.id, tab.inspector_epoch)
                    };
                    self.send_command_to(
                        tab_id,
                        BrowserToRenderer::DevToolsDomChildren {
                            node: Some(id),
                            epoch,
                        },
                    );
                }
            }
            Message::DevToolsSelectNode(id) => {
                // Stage 18: select the node — ask the worker for
                // its details and highlight it, like a pick.
                let index = self.active_tab;
                {
                    let tab = &mut self.tabs[index];
                    tab.inspector_selected = Some(id);
                    tab.inspector_details = None;
                    tab.inspector_gone = false;
                    tab.devtools_style_drafts.clear();
                }
                self.send_inspector_highlight(index, Some(id));
                let (tab_id, epoch) = {
                    let tab = &self.tabs[index];
                    (tab.id, tab.inspector_epoch)
                };
                self.send_command_to(
                    tab_id,
                    BrowserToRenderer::DevToolsInspectNode { node: id, epoch },
                );
            }
            Message::DevToolsStyleDraftChanged(rule_idx, property, draft) => {
                // Stage 19 (M9 stage 4): stash the typed value
                // against (rule index, property) — the input
                // shows it until it is submitted or a fresh
                // `DevToolsNode` answer replaces the details.
                let tab = &mut self.tabs[self.active_tab];
                tab.devtools_style_drafts
                    .insert((rule_idx, property), draft);
            }
            Message::DevToolsStyleValueSubmit(rule_idx, property) => {
                // Stage 19 (M9 stage 4): send the draft as a
                // live-CSS override for the selected node, then
                // re-ask for its details — the answer carries
                // the fresh styles (and clears the drafts). A
                // submit with no draft, no selected node, no
                // details, or a draft identical to the rule's
                // current value is a no-op.
                let index = self.active_tab;
                let (tab_id, epoch, node, value) = {
                    let tab = &self.tabs[index];
                    let Some(node) = tab.inspector_selected else {
                        return Task::none();
                    };
                    let Some(details) = &tab.inspector_details else {
                        return Task::none();
                    };
                    let Some(draft) = tab
                        .devtools_style_drafts
                        .get(&(rule_idx, property.clone()))
                    else {
                        return Task::none();
                    };
                    let current = details.matched.get(rule_idx).and_then(|r| {
                        r.declarations
                            .iter()
                            .find(|d| d.property == property)
                            .map(|d| d.value.clone())
                    });
                    if Some(draft.clone()) == current {
                        return Task::none();
                    }
                    (tab.id, tab.inspector_epoch, node, draft.clone())
                };
                self.send_command_to(
                    tab_id,
                    BrowserToRenderer::DevToolsStyleOverride {
                        node,
                        property,
                        value,
                        enabled: true,
                        epoch,
                    },
                );
                self.send_command_to(
                    tab_id,
                    BrowserToRenderer::DevToolsInspectNode { node, epoch },
                );
            }
            Message::DevToolsStyleOverrideRemove(property) => {
                // Stage 19 (M9 stage 4): clear the property's
                // override for the selected node, then re-ask
                // for its details. No-op without a selected node.
                let index = self.active_tab;
                let (tab_id, epoch, node) = {
                    let tab = &self.tabs[index];
                    let Some(node) = tab.inspector_selected else {
                        return Task::none();
                    };
                    (tab.id, tab.inspector_epoch, node)
                };
                self.send_command_to(
                    tab_id,
                    BrowserToRenderer::DevToolsStyleOverride {
                        node,
                        property,
                        value: String::new(),
                        enabled: false,
                        epoch,
                    },
                );
                self.send_command_to(
                    tab_id,
                    BrowserToRenderer::DevToolsInspectNode { node, epoch },
                );
            }
            Message::DevToolsNetworkSelect(id) => {
                // Stage 20 (M9 stage 5): toggle the Network
                // tab's selected row — the detail below the list
                // shows that request. The toggle lives on the
                // panel so the shell tests can drive it.
                let tab_id = self.active().id;
                if let Some(panel) = self.devtools_panel.as_mut() {
                    panel.toggle_network_selection(tab_id, id);
                }
            }
            Message::DevToolsInputChanged(draft) => {
                if let Some(panel) = self.devtools_panel.as_mut() {
                    panel.repl_input = draft;
                    // Stage 21: typing in the REPL means the
                    // terminal input is not focused.
                    panel.terminal_focused = false;
                }
            }
            Message::DevToolsSubmit => {
                // Stage 17 (M9 stages 1–2): the REPL submit —
                // echo the source into the active tab's console
                // lines (level `""`: rendered as-is, `> source`),
                // clear the input, and send the snippet to that
                // tab's worker. An empty snippet is a no-op (the
                // echo would be a bare `>`). A tab with no worker
                // yet still gets the echo; the worker's
                // `DevToolsEval` answer (or its "no page loaded"
                // answer) arrives as `DevToolsEvalResult`.
                let Some(panel) = self.devtools_panel.as_mut() else {
                    return Task::none();
                };
                let source = std::mem::take(&mut panel.repl_input);
                if source.trim().is_empty() {
                    return Task::none();
                }
                self.active_mut().push_console_lines(vec![(
                    String::new(),
                    format!("> {source}"),
                )]);
                self.send_command(BrowserToRenderer::DevToolsEval { source });
            }
            Message::SettingsThemeChanged(theme) => {
                if theme != self.theme_pref {
                    self.theme_pref = theme;
                    self.save_prefs();
                    return self.apply_theme_pref();
                }
            }
            Message::SettingsHomepageChanged(draft) => {
                // The draft lives on the settings tab
                // (settings-as-a-tab-page, 2026-11-29): the input
                // only exists on that page, so a message with no
                // draft on the active tab is stale and ignored.
                let Some(state) = self
                    .tabs
                    .get_mut(self.active_tab)
                    .and_then(|tab| tab.settings_draft.as_mut())
                else {
                    return Task::none();
                };
                state.homepage_draft = draft;
                // Validate as it is typed: a valid value is
                // saved at once (normalized — a bare host
                // gains `https://`); an invalid one shows an
                // error and saves nothing, so the saved
                // homepage is never a broken URL.
                let draft = state.homepage_draft.trim().to_string();
                let validated = if matches!(draft.as_str(), NEW_TAB_URL | WELCOME_URL) {
                    Ok(draft)
                } else { page::normalize_url(&draft) };
                match validated {
                    Ok(normalized) => {
                        state.homepage_error = None;
                        if normalized != self.homepage {
                            self.homepage = normalized;
                            self.save_prefs();
                        }
                    }
                    Err(reason) => {
                        state.homepage_error = Some(reason);
                    }
                }
            }
            Message::SettingsSearchProviderChanged(provider) => {
                if provider != self.search_provider {
                    self.search_provider = provider;
                    self.save_prefs();
                }
            }
            Message::NewWindow => {
                self.menu_open = false;
                if let Err(e) = spawn_new_window() {
                    eprintln!("[pluto] could not open a new window: {e}");
                    self.active_mut().status = format!("Could not open a new window: {e}");
                }
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Self::Message> {
        // NOTE: in this iced pin, `row()`/`column()` take their children
        // as an argument (no zero-arg builder + `.push()` chain).
        // Round icon buttons (ButtonClass::Icon), not the pill-shaped
        // text buttons — the glyphs render oval in a text button.
        // The icons are bundled SVGs (see `bundled_icon`): a
        // `from_name` lookup only searches the Cosmic icon theme and
        // draws a blank button where that theme is not installed.
        let active = self.active();
        let star = if self.bookmarks.is_bookmarked(&active.active_url) {
            widget::button::icon(bundled_icon(include_bytes!(
                "../assets/icons/star-filled-symbolic.svg"
            )))
            .class(icon_button_style())
        } else {
            widget::button::icon(bundled_icon(include_bytes!(
                "../assets/icons/star-symbolic.svg"
            )))
            .class(icon_button_style())
        };
        // The bookmark star (filled when the current page is
        // bookmarked) and the hamburger menu, both after the
        // address bar. Nav row order: Back, Forward, Reload,
        // Home, address bar (Go lives inside it, at its right
        // end, as a trailing icon button), star, hamburger.
        // Go is an icon button in the theme icon color like the
        // other nav icons — never a cyan text button — and Home
        // is a round icon button like Back/Forward/Reload.
        let nav_bar = widget::row([
            widget::button::icon(bundled_icon(include_bytes!(
                "../assets/icons/go-previous-symbolic.svg"
            )))
            .class(icon_button_style())
            .on_press(Message::Back)
            .into(),
            widget::button::icon(bundled_icon(include_bytes!(
                "../assets/icons/go-next-symbolic.svg"
            )))
            .class(icon_button_style())
            .on_press(Message::Forward)
            .into(),
            widget::button::icon(bundled_icon(include_bytes!(
                "../assets/icons/view-refresh-symbolic.svg"
            )))
            .class(icon_button_style())
            .on_press(Message::Reload)
            .into(),
            widget::button::icon(bundled_icon(include_bytes!(
                "../assets/icons/go-home-symbolic.svg"
            )))
            .class(icon_button_style())
            .on_press(Message::Home)
            .into(),
            // Address-bar gradient fill (Erin, 2026-12-21) in a
            // lazy widget keyed on (url, fill permille): GlowTick
            // only advances the fade, so only this little area
            // rebuilds per tick — the rest of the shell view is
            // not re-laid-out for a colour change. Fill = mockup
            // active-tab gradient while loading, white loaded.
            // Joel on-box 2026-12-24: hamburger (and star/UA/
            // Reader/Tabs) gone, address bar ran to the right
            // edge. The pinned iced `Lazy::size_hint` is
            // Shrink/Shrink even though the inner input is
            // Fill, so the nav row itself sized Shrink and the
            // trailing buttons could be pushed/clipped off
            // the right edge. The Fill container restores a
            // Fill size_hint for the address slot, so flex
            // reserves the trailing buttons before allocating
            // the address bar its remaining width.
            widget::container(cosmic::iced::widget::lazy(
                (
                    active.url_input.clone(),
                    (address_glow::fill_strength(
                        active.progress,
                        self.address_glow_fade,
                    ) * 1000.0) as u32,
                    address_input_id(),
                    // Round B: whether a suggestion is
                    // highlighted decides what Enter opens, so
                    // it is part of the lazy key — arrowing
                    // onto a row must rebuild the input's
                    // submit message, not leave a stale one.
                    self.address_suggest.highlighted_url().is_some(),
                ),
                |(url, permille, input_id, suggestion_highlighted)| {
                    let go = widget::button::icon(bundled_icon(include_bytes!(
                        "../assets/icons/go-symbolic.svg"
                    )))
                    .class(icon_button_style())
                    .on_press(Message::Navigate);
                    let suggestion_highlighted = *suggestion_highlighted;
                    widget::text_input("Enter URL...", url.clone())
                        .id(input_id.clone())
                        .on_input(Message::UrlChanged)
                        .on_submit(move |_| {
                            if suggestion_highlighted {
                                Message::AddressSuggestionAccept
                            } else {
                                Message::Navigate
                            }
                        })
                        .style(address_bar_style(*permille as f32 / 1000.0))
                        .trailing_icon(go.into())
                        .width(Length::Fill)
                },
            ))
            .width(Length::Fill)
            .into(),
            star.on_press(Message::ToggleBookmark).into(),
            // UA Switcher extension icon + active-profile
            // indicator (Erin, 2026-12-19): click opens the
            // bundled extension's dropdown; the short label
            // always shows the live identity.
            widget::button::custom(
                widget::row([
                    widget::icon(bundled_icon(include_bytes!(
                        "../assets/icons/user-agent-symbolic.svg"
                    )))
                    .into(),
                    widget::text(
                        pluto_net::UaProfile::from_key(&self.user_agent)
                            .unwrap_or_default()
                            .short_label(),
                    )
                    .size(11)
                    .into(),
                ])
                .spacing(4)
                .align_y(Alignment::Center),
            )
            .class(icon_button_style())
            .on_press(Message::ToggleUaSwitcher)
            .into(),
            // Reader Focus + Tab Saver bundled extensions
            // (Erin, 2026-12-24): same popup path as UA.
            widget::button::text("Reader")
                .class(icon_button_style())
                .on_press(Message::ToggleExtension("reader-focus".to_string()))
                .into(),
            widget::button::text("Tabs")
                .class(icon_button_style())
                .on_press(Message::ToggleExtension("tab-saver".to_string()))
                .into(),
            // Hamburger: explicit id + icon size so it can
            // never collapse to a zero/invisible slot at the
            // nav row's right end (Joel, 2026-12-24).
            widget::button::icon(bundled_icon(include_bytes!(
                "../assets/icons/open-menu-symbolic.svg"
            )))
            .class(icon_button_style())
            .id(cosmic::iced::core::widget::Id::new(
                "pluto-hamburger-menu",
            ))
            .icon_size(16)
            .on_press(Message::ToggleMenu)
            .into(),
        ])
        .spacing(8)
        .padding(8)
        .width(Length::Fill)
        .align_y(Alignment::Center);

        // The content area: the spatial canvas when it is
        // open (Record 144, M10 Rec 8 — it replaces the page
        // area whole), else the Settings page for a settings
        // tab (settings-as-a-tab-page, 2026-11-29), else the
        // viewport, which draws whatever the compositor holder
        // currently holds; the worker updates it from its thread.
        // Stage 16 (M8 Phase 2, Rec 5): the viewport reads
        // the tab's LIVE resource table, not the compositor's
        // submit-time snapshot — a video frame converted after
        // the last submit must still reach `prepare()` (the
        // table is insert-only, so the live table is always a
        // superset of the submitted one; the display list itself
        // still goes through pending/activate).
        let content: Element<'_, Message> = if self.canvas_open {
            self.canvas_view()
        } else if active.is_new_tab() {
            self.new_tab_page()
        } else if active.is_welcome() {
            self.welcome_page()
        } else if active.is_settings() {
            match active.settings_draft.as_ref() {
                Some(draft) => self.settings_page(draft),
                // A settings tab always carries its draft; this
                // is only a totality fallback, never expected.
                None => widget::text("Settings").size(20).into(),
            }
        } else {
            // Record 158: the page scrollbar rides over the
            // viewport's edges (a canvas stack layer). Record
            // 161: it captures presses on the bar itself
            // (thumb drag, track page-jump); everything else
            // still reaches the page. It draws only when the
            // compositor says the page can scroll; before the
            // first list the maximum is unbounded and no bar
            // shows.
            cosmic::iced::widget::stack(vec![
                cosmic::iced::widget::Shader::new(WebViewport {
                clear_color: [1.0, 1.0, 1.0, 1.0],
                display: active.compositor.display(),
                resources: Arc::clone(&active.resources),
                // Record 141 (M10 Rec 7): the compositor keeps
                // scroll in CSS px, but the display list is
                // device px — the shader's scroll uniform scales
                // with the zoom (it is subtracted from list
                // coordinates in the vertex shader).
                scroll: {
                    let (sx, sy) = active.compositor.scroll();
                    (sx * active.zoom, sy * active.zoom)
                },
                video_dirty: Arc::clone(&active.video_dirty),
                thumbnail: Arc::clone(&active.thumbnail),
                // Stage 25: the worker's cursor shape for the
                // page under the pointer — the viewport mirrors
                // it through `mouse_interaction`.
                cursor: match active.cursor_kind {
                    pluto_ipc::CursorKind::Default => cosmic::iced::mouse::Interaction::None,
                    pluto_ipc::CursorKind::Pointer => cosmic::iced::mouse::Interaction::Pointer,
                    pluto_ipc::CursorKind::Text => cosmic::iced::mouse::Interaction::Text,
                },
                })
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
                cosmic::iced::widget::canvas(PageScrollbar {
                    scroll: active.compositor.scroll(),
                    max_scroll: active.compositor.max_scroll(),
                    zoom: active.zoom,
                })
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            ])
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        };

        let content: Element<'_, Message> = match self
            .split_tab_id
            .and_then(|id| self.tabs.iter().find(|t| t.id == id))
        {
            Some(split) if !self.canvas_open => widget::row([
                content,
                widget::divider::vertical::default().into(),
                self.split_pane(split),
            ])
            .width(Length::Fill)
            .height(Length::Fill)
            .into(),
            _ => content,
        };

        // Firefox-style status overlay (Erin, 2026-12-18): no
        // pinned status bar stealing page height. While a load
        // or download is in flight (or a failure/notice needs
        // saying) a semi-translucent panel floats bottom-left
        // over the page, exactly as wide as its text; when the
        // load finishes it disappears and the page keeps the
        // room. Sandbox/zoom notes (records 125/141) ride along
        // while it is up but never keep it up alone — a
        // session-long suffix pinned it bottom-left all session
        // on-box 2026-12-20.
        let status_overlay_text = status_overlay_text(
            active.progress,
            self.downloads.active_summary(),
            &active.status,
            active.sandbox_status_suffix(),
            (active.zoom != 1.0).then(|| zoom::format_percent(active.zoom)),
        );

        // The column (UI round, 2026-11-27): the nav bar and the
        // bookmarks bar span the full window width; the web view
        // takes the middle; the tab strip lives in the header bar
        // (record 131 — the bottom tab bar is gone) and the status
        // line spans the full width at the very bottom.
        // Bookmarks round (2026-11-28): a hidden bar takes no
        // space at all — bar and divider both go, and the web
        // view takes the space.
        let mut children: Vec<Element<'_, Self::Message>> = vec![
            nav_bar.into(),
            widget::divider::horizontal::default().into(),
        ];
        if self.show_bookmarks_bar {
            children.push(self.bookmarks_bar());
            children.push(widget::divider::horizontal::default().into());
        }
        if let Some(panel) = self.panel {
            children.push(self.list_panel(panel));
            children.push(widget::divider::horizontal::default().into());
        }
        // Record 140 (M10 Rec 6): the find-in-page bar, when
        // open — between the panel/bookmarks rows and the page.
        // Closed, it takes no space at all.
        if let Some(row) = self.find_bar_row() {
            children.push(row);
            children.push(widget::divider::horizontal::default().into());
        }
        // Record 110: the frozen tab's fill rides over the page
        // area (a no-op when the active tab is not freezing).
        // Record 144 (M10 Rec 8): the canvas is chrome, not a
        // page — the frozen overlay never rides over it.
        if self.canvas_open {
            children.push(content);
        } else {
            children.push(self.frozen_overlay(content));
        }
        // Address-bar glow (2026-11-30): the 3px bottom progress
        // bar (Stage 11 Rec 9) is gone — the load progress now
        // traces around the address bar's outline instead (see
        // the glow canvas in the nav bar above), and the byte
        // count rides the floating status overlay layer below.
        // The shell column is the base layer; the menu and the
        // bookmark dialog ride on top of it as overlay layers
        // (follow-up UI work, 2026-11-27) — opening either moves
        // nothing around it, because a stack layer never affects
        // the base layer's layout: the column lays out identically
        // with the layers present or absent.
        let base = widget::column(children);
        let mut layers: Vec<Element<'_, Message>> = vec![base.into()];
        // The floating status overlay: bottom-left, text-width,
        // semi-translucent, above the page and below every
        // dialog/menu layer. Container+text handle no events,
        // so clicks pass through to the page beneath, like
        // Firefox's status panel.
        if let Some(text) = status_overlay_text {
            let panel = widget::container(widget::text(text).size(12))
                .padding([4, 8])
                .style(status_overlay_style);
            layers.push(
                widget::container(panel)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Start)
                    .align_y(Alignment::End)
                    .padding(8)
                    .into(),
            );
        }
        // Round B: the address-bar suggestion dropdown hangs
        // under the bar, above the page and the status
        // overlay, below every menu/dialog layer (and hidden
        // outright while one of those owns the keyboard).
        if let Some(dropdown) = self.address_suggestions_overlay() {
            layers.push(dropdown);
        }
        if self.menu_open {
            // Backdrop under the panel: a full-window
            // mouse_area whose press dismisses the menu
            // (Joel on-box, 2026-12-16 — before this, only
            // re-clicking the hamburger closed it). The panel
            // layer above captures its own button presses
            // first, so menu items still work; a press
            // anywhere else lands here and is consumed.
            layers.push(
                cosmic::iced::widget::mouse_area(
                    widget::container(widget::text(""))
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .on_press(Message::CloseMenu)
                .into(),
            );
            layers.push(self.menu_overlay());
        }
        if let Some(dialog) = &self.bookmark_dialog {
            layers.push(self.bookmark_dialog_overlay(dialog));
        }
        // Record 138 (M10 Rec 4): the download prompt rides on
        // top too, above the bookmark dialog — the two dialogs
        // never open together (a download offer while the
        // bookmark dialog is open queues in the manager; see
        // `DownloadOffered`), but the layer order is the safe
        // one either way.
        if let Some(dialog) = &self.download_dialog {
            layers.push(self.download_dialog_overlay(dialog));
        }
        // Stage 17 (M9 stages 1–2): the DevTools console panel
        // rides on top too, above the bookmark dialog.
        if let Some(panel) = &self.devtools_panel {
            layers.push(self.devtools_panel_overlay(panel));
        }
        // Bookmarks round (2026-11-28): the bar's context menu,
        // a folder's dropdown, and the new-folder dialog ride
        // on top too — above the dialog, so the menu is usable
        // while the dialog is open (it never is, but the layer
        // order is the safe one).
        if let Some(menu) = self.bar_context_menu_overlay() {
            layers.push(menu);
        }
        if let Some(popup) = self.folder_popup_overlay() {
            layers.push(popup);
        }
        // Record 148 (M10 Rec 11): the open extension popup
        // rides above the folder popup, below the tab preview.
        if let Some(popup) = self.extension_popup_overlay() {
            layers.push(popup);
        }
        // Record 142: the tab preview popup rides on top of
        // everything — it is transient hover UI, above the
        // folder popup and the dialogs.
        if self.tab_context_menu.is_some() {
            layers.push(
                cosmic::iced::widget::mouse_area(
                    widget::container(widget::text(""))
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .on_press(Message::CloseTabContextMenu)
                .into(),
            );
            if let Some(menu) = self.tab_context_menu_overlay() {
                layers.push(menu);
            }
        }
        if let Some(preview) = self.tab_preview_overlay() {
            layers.push(preview);
        }
        if let Some(folder_dialog) = self.folder_dialog_overlay() {
            layers.push(folder_dialog);
        }
        cosmic::iced::widget::stack(layers).into()
    }
}

/// Run Pluto: the `--renderer` child if invoked as one, else the
/// libcosmic browser window. `main()` is a thin wrapper over this
/// so integration tests can use the crate as a library (notably to
/// spawn real `--renderer` children via `renderer_process`).
/// `WGPU_POWER_PREF` to set at launch: `high` unless the user
/// already chose a value or forced software rendering.
fn wgpu_power_pref_default(current: Option<&str>, force_software: bool)
    -> Option<&'static str> {
    if current.is_some() || force_software { None } else { Some("high") }
}

pub fn run() -> cosmic::iced::Result {
    // Hardware-first (Erin 2026-12-21): default
    // WGPU_POWER_PREF=high before any child dispatch, so the
    // shell and every spawned renderer/worker inherit it.
    // A user-set value always wins.
    if let Some(pref) = wgpu_power_pref_default(
        std::env::var("WGPU_POWER_PREF").ok().as_deref(),
        pluto_paint::gpu::force_software(),
    ) {
        // SAFETY: single-threaded startup, before libcosmic
        // spawns its event loop or any renderer child.
        unsafe { std::env::set_var("WGPU_POWER_PREF", pref); }
    }
    // Stage 9 Rec 9: the `--renderer` child runs headless — no
    // window, no wgpu device, no libcosmic — so it is dispatched
    // before any GUI setup. The child only parses, lays out, runs
    // JS, and builds display lists over the inherited IPC socket.
    // tok-js worker/service-worker child processes (and the
    // per-tab spawn helper the sandboxed renderer asks to
    // spawn them) dispatch before the renderer child and
    // any GUI setup. No-op without the flags; an error exit
    // with them in a build without the tok-js feature.
    if let Some(code) = pluto_embed::run_tok_worker_child_if_requested() {
        std::process::exit(code);
    }
    if let Some(code) = pluto_engine::run_renderer_child_if_requested() {
        std::process::exit(code);
    }
    // Record 131: client-side decorations, always — Pluto draws
    // its own frame with libcosmic and the tabs live in the
    // header bar. The old decoration flags and the session
    // auto-detect are gone: there is no server-side frame to
    // prefer, because no window manager hosts tabs in its frame
    // (Firefox research, 2026-12-07 — Firefox always draws the
    // strip itself too). `true` is also the flags value, so
    // `init` shows the header bar.
    let client_decorations = true;
    eprintln!("[pluto] window decorations: client-side (libcosmic)");
    // Hardware-first rendering (Erin 2026-12-18: no software
    // rendering on her side). The shell's wgpu device is chosen
    // by libcosmic/iced, which defaults to HighPerformance but
    // disables the NVIDIA ICD on hybrid Wayland setups unless
    // WGPU_POWER_PREF=high — set it (unless the user already
    // chose, or PLUTO_FORCE_SOFTWARE=1 is the explicit debug
    // override) so the discrete GPU is never quietly skipped.
    // Pluto-owned adapter requests (WebGL, tests) go through
    // pluto_paint::gpu and log the chosen adapter by name.
    if pluto_paint::gpu::force_software() {
        eprintln!(
            "[pluto] gpu (shell): PLUTO_FORCE_SOFTWARE set — \
             software rendering forced by env override"
        );
    } else {
        eprintln!(
            "[pluto] gpu (shell): hardware-first \
             (WGPU_POWER_PREF={})",
            std::env::var("WGPU_POWER_PREF").unwrap_or_default()
        );
    }
    // Record 135: open at the saved size when there is one.
    // `Settings::size()` exists on this pin (the old comment
    // claiming otherwise was wrong — a compile probe proves
    // it): the window is created at the saved size, so a
    // restored window never flashes at the default 1024x768.
    // The position and the maximised state still go through
    // the init task — `Settings` has no position, and the
    // monitor size is only known once the window exists.
    let mut settings = cosmic::app::Settings::default().client_decorations(client_decorations);
    let saved_geometry = load_shell_prefs().window_geometry;
    if let WindowRestore::Rect { size, .. } = resolve_window_restore(saved_geometry, None) {
        settings = settings.size(cosmic::iced::Size::new(size.0, size.1));
    }
    // Erin 2026-12-23: a normal window close made erin.sh
    // verdict COMPLETELY FAILED. Teardown after the user
    // closes (surface/event-loop going away under the
    // shell) can surface here as an Err or a panic; neither
    // is a failure when the close was asked for. Anything
    // before a close request — startup failure, real
    // crash — keeps its error/panic and exit code.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cosmic::app::run::<PlutoBrowser>(settings, client_decorations)
    }));
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            if teardown_is_success(WINDOW_CLOSE_REQUESTED.load(Ordering::SeqCst)) {
                eprintln!(
                    "[pluto] closed by user; ignoring teardown error: {error}"
                );
                Ok(())
            } else {
                Err(error)
            }
        }
        Err(panic) => {
            if teardown_is_success(WINDOW_CLOSE_REQUESTED.load(Ordering::SeqCst)) {
                eprintln!("[pluto] closed by user; ignoring teardown panic");
                Ok(())
            } else {
                std::panic::resume_unwind(panic)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Firefox-style status overlay (Erin, 2026-12-18): shows
    /// while loading/downloading or on failure, disappears
    /// when the load finishes. Sandbox/zoom notes ride along
    /// but never keep it up alone (on-box 2026-12-20: stuck
    /// bottom-left the whole session).
    #[test]
    fn status_overlay_shows_loading_and_hides_when_done() {
        assert_eq!(
            status_overlay_text(Some((10, Some(100))), None, "Loaded x", None, None),
            Some("Loading… 10 / 100 bytes".to_string())
        );
        assert_eq!(
            status_overlay_text(None, None, "Loading https://example.com…", None, None),
            Some("Loading https://example.com…".to_string())
        );
        assert_eq!(
            status_overlay_text(None, None, "Loaded https://example.com", None, None),
            None
        );
        assert_eq!(status_overlay_text(None, None, "Settings", None, None), None);
        assert_eq!(
            status_overlay_text(None, None, "Failed: dns", None, None),
            Some("Failed: dns".to_string())
        );
        assert_eq!(
            status_overlay_text(
                None,
                Some("Downloading a.pdf…".to_string()),
                "Loaded x",
                None,
                None
            ),
            Some("Downloading a.pdf…".to_string())
        );
        // Sandbox/zoom alone do NOT keep the overlay up once
        // the load has finished — that pinned it bottom-left
        // for the whole session on-box.
        assert_eq!(
            status_overlay_text(
                None,
                None,
                "Loaded x",
                Some("Sandbox degraded: chroot OFF".to_string()),
                Some("150%".to_string())
            ),
            None
        );
        // …but they still ride along while a load is in flight.
        assert_eq!(
            status_overlay_text(
                None,
                None,
                "Loading https://example.com…",
                Some("Sandbox degraded: chroot OFF".to_string()),
                Some("150%".to_string())
            ),
            Some(
                "Loading https://example.com… — Sandbox degraded: chroot OFF — Zoom 150%"
                    .to_string()
            )
        );
        // Terminal download statuses are not transient: the
        // bare "Download" prefix used to pin the overlay on
        // "Downloaded …" forever. The save prompt still shows.
        for done in [
            "Downloaded a.pdf to /home/x",
            "Download failed: dns",
            "Download cancelled — the tab navigated away",
        ] {
            assert_eq!(
                status_overlay_text(None, None, done, None, None),
                None,
                "{done:?} must not pin the overlay"
            );
        }
        assert_eq!(
            status_overlay_text(
                None,
                None,
                "Download: a.pdf — choose where to save",
                None,
                None
            ),
            Some("Download: a.pdf — choose where to save".to_string())
        );
    }

    /// The bundled nav icons must be present, well-formed SVG, and
    /// single-color shapes — so the symbolic tint paints them wholly
    /// in the theme's icon color. A truncated or corrupt asset would
    /// otherwise fail silently at runtime: the same blank button as
    /// the theme lookup it replaced.
    ///
    /// The shape fill is `currentColor` (record 72): no per-icon
    /// hex may remain in the source. The fill value is inert
    /// under the symbolic recoloring — iced's `Svg.color`
    /// ("the whole Svg will be painted with it — ignoring any
    /// intrinsic colors") always supplies the icon colour from
    /// the button style (or the renderer fallback), so the
    /// `currentColor` fill never renders as a colour of its own.
    /// The Xvfb screenshots in the round report prove the icons
    /// follow the white / theme-accent scheme end to end.
    #[test]
    fn bundled_nav_icons_are_valid_single_color_svgs() {
        let icons: [&[u8]; 6] = [
            include_bytes!("../assets/icons/go-previous-symbolic.svg") as &[u8],
            include_bytes!("../assets/icons/go-next-symbolic.svg") as &[u8],
            include_bytes!("../assets/icons/view-refresh-symbolic.svg") as &[u8],
            include_bytes!("../assets/icons/star-symbolic.svg") as &[u8],
            include_bytes!("../assets/icons/star-filled-symbolic.svg") as &[u8],
            include_bytes!("../assets/icons/open-menu-symbolic.svg") as &[u8],
        ];
        for bytes in icons {
            let text = std::str::from_utf8(bytes).expect("icon is UTF-8");
            assert!(text.starts_with("<svg"), "icon starts with <svg");
            assert!(text.contains("</svg>"), "icon closes </svg>");
            assert!(
                text.contains("viewBox=\"0 0 16 16\""),
                "icon is a 16x16 canvas"
            );
            // Every painted fill must be `currentColor`. The
            // root fill="none" is not painted, and the clip-path
            // rect's white is a mask, never drawn.
            let fills: Vec<&str> = text
                .split("fill=\"")
                .skip(1)
                .map(|s| s.split('"').next().unwrap_or(""))
                .filter(|f| *f != "none" && *f != "white")
                .collect();
            assert!(!fills.is_empty(), "icon has a painted fill");
            assert!(
                fills.iter().all(|f| *f == "currentColor"),
                "icon is a single-color shape: {fills:?}"
            );
            // And the handle builds without panicking.
            let _handle = bundled_icon(bytes);
        }
        // The inline bookmark icons carry the same rule: folder,
        // pencil, and dialog star are `currentColor` shapes, and
        // no `#232323` (or any hex) remains in them.
        for bytes in [FOLDER_ICON_SVG, PENCIL_ICON_SVG, STAR_ICON_SVG] {
            let text = std::str::from_utf8(bytes).expect("icon is UTF-8");
            assert!(
                text.contains("fill=\"currentColor\""),
                "inline icon uses currentColor"
            );
            assert!(!text.contains('#'), "inline icon has no hex fill");
            let _handle = bundled_icon(bytes);
        }
    }

    /// Hex for a test print (rounded — `as u8` truncation would
    /// read `#62` for a `0x63/255` channel).
    fn hex_of(c: cosmic::iced::core::Color) -> String {
        format!(
            "#{:02X}{:02X}{:02X}",
            (c.r * 255.0).round() as u8,
            (c.g * 255.0).round() as u8,
            (c.b * 255.0).round() as u8,
        )
    }

    #[test]
    fn shell_scheme_values() {
        // Record 72 (Joel-confirmed: adhere to libcosmic
        // colours): the scheme names libcosmic palette entries,
        // it invents no hex. This test pins the dark-default
        // values those entries resolve to, so a pinned-libcosmic
        // change fails loudly here instead of silently
        // recolouring the shell. The print is the record: run
        // with `--nocapture` to read the theme shades back.
        use cosmic::iced::core::Color;
        let theme = cosmic::Theme::dark();
        let component = &theme.current_container().component;
        let base = Color::from(component.base);
        let hover = Color::from(component.hover);
        let divider = Color::from(component.divider);
        let on = Color::from(component.on);
        let accent = crate::shell_theme::accent(&theme);
        let white = crate::shell_theme::white(&theme);
        eprintln!(
            "scheme dark: base={} hover={} divider={} on={} accent={} white={} accent_text={}",
            hex_of(base),
            hex_of(hover),
            hex_of(divider),
            hex_of(on),
            hex_of(accent),
            hex_of(white),
            hex_of(Color::from(theme.cosmic().accent_text_color())),
        );
        // The accent is Joel's `Vibrant Blue` override `#0339F8`
        // (not the palette's `accent_blue` `#63D0DF`); the white
        // is the palette's neutral_10. Compared as hex: the theme
        // path converts via Srgba, `from_rgb8` divides directly,
        // and the two f32 roundings differ in the last bit.
        assert_eq!(hex_of(accent), "#0339F8");
        assert_eq!(hex_of(white), "#FFFFFF");
        // The shell shades, read back from the dark default:
        // base is neutral_3, hover a step lighter, divider and
        // the on-colour a light grey — all neutral (no hue).
        assert_eq!(hex_of(base), "#2E2E2E");
        assert_eq!(hex_of(hover), "#434343");
        assert_eq!(hex_of(divider), "#C0C0C0");
        assert_eq!(hex_of(on), "#C0C0C0");
        for (name, c) in [
            ("base", base),
            ("hover", hover),
            ("divider", divider),
            ("on", on),
        ] {
            // Rounded bytes: the Srgba→Color conversion leaves
            // last-bit float noise between channels.
            let byte = |v: f32| (v * 255.0).round() as u8;
            assert_eq!(byte(c.r), byte(c.g), "{name} is a neutral grey");
            assert_eq!(byte(c.g), byte(c.b), "{name} is a neutral grey");
        }
        assert!(base.r < hover.r, "hover is lighter than base");
        assert!(hover.r < divider.r, "divider is lighter than hover");
        // The glow's blue IS the accent now (see the remap test
        // below): both are `Vibrant Blue` `#0339F8`.
        assert_eq!(hex_of(address_glow::GLOW_BLUE), "#0339F8");
    }

    #[test]
    fn glow_and_accent_are_the_same_remapped_value() {
        // RESOLVED by Joel (2026-11-30 record 74, superseding
        // record 73): the glow was `Vibrant Blue` `#0339F8` and the
        // accent `ext_blue` `#48B9C7`. He said accent and glow
        // should be the same — so the accent is now `Vibrant Blue`
        // `#0339F8` too. This test pins both hexes and their
        // equality so neither side can drift silently.
        let theme = cosmic::Theme::dark();
        assert_eq!(hex_of(address_glow::GLOW_BLUE), "#0339F8");
        assert_eq!(hex_of(crate::shell_theme::accent(&theme)), "#0339F8");
        assert_eq!(address_glow::GLOW_BLUE, crate::shell_theme::accent(&theme));
    }

    #[test]
    fn plus_glyph_color_is_white_idle_and_accent_hovered() {
        // Record 72: the "+" glyph is the scheme white idle and
        // the accent on hover — white is `neutral_10`, the
        // accent is Joel's `Vibrant Blue` override `#0339F8`
        // (record 74 — same as the glow), both read via `shell_theme`.
        // (Hex-compared: the theme path converts via Srgba and
        // `from_rgb8` divides directly — last-bit f32 differs.)
        let theme = cosmic::Theme::dark();
        assert_eq!(
            hex_of(crate::shell_theme::plus_glyph_color(&theme, false)),
            "#FFFFFF"
        );
        assert_eq!(
            hex_of(crate::shell_theme::plus_glyph_color(&theme, true)),
            "#0339F8"
        );
        // And the helper agrees with the scheme readers.
        assert_eq!(
            crate::shell_theme::plus_glyph_color(&theme, false),
            crate::shell_theme::white(&theme)
        );
        assert_eq!(
            crate::shell_theme::plus_glyph_color(&theme, true),
            crate::shell_theme::accent(&theme)
        );
    }

    #[test]
    fn icon_button_style_hover_is_theme_accent_idle_is_icon() {
        // Record 72: the nav icons keep the plain Icon style
        // idle (icon colour `None` = theme fallback) and turn
        // the theme accent on hover; nothing else moves.
        let theme = cosmic::Theme::dark();
        let (active, hovered) = match icon_button_style() {
            cosmic::theme::Button::Custom {
                active, hovered, ..
            } => (active, hovered),
            _ => panic!("icon_button_style must be Button::Custom"),
        };
        let idle = active(false, &theme);
        assert_eq!(idle.icon_color, None);
        let accent = crate::shell_theme::accent(&theme);
        let hov = hovered(false, &theme);
        assert_eq!(hov.icon_color, Some(accent));
        assert_eq!(hov.text_color, Some(accent));
        // Backgrounds are the plain Icon style's, untouched.
        let plain_idle =
            <cosmic::Theme as cosmic::widget::button::Catalog>::active(
                &theme,
                false,
                false,
                &cosmic::theme::Button::Icon,
            );
        let plain_hover =
            <cosmic::Theme as cosmic::widget::button::Catalog>::hovered(
                &theme,
                false,
                false,
                &cosmic::theme::Button::Icon,
            );
        assert_eq!(idle.background, plain_idle.background);
        assert_eq!(hov.background, plain_hover.background);
    }

    #[test]
    fn accent_hover_button_style_hover_is_accent_idle_matches_small_button_style() {
        // Record 72: the folder chip and the flyout / DevTools
        // "×" buttons keep the shared small-button look idle
        // and turn the theme accent on hover.
        let theme = cosmic::Theme::dark();
        let (active, hovered) = match accent_hover_button_style(SmallButtonBase::Text, false)
        {
            cosmic::theme::Button::Custom {
                active, hovered, ..
            } => (active, hovered),
            _ => panic!("accent_hover_button_style must be Button::Custom"),
        };
        let plain_active = <cosmic::Theme as cosmic::widget::button::Catalog>::active(
            &theme,
            false,
            false,
            &cosmic::theme::Button::Text,
        );
        let plain_hover = <cosmic::Theme as cosmic::widget::button::Catalog>::hovered(
            &theme,
            false,
            false,
            &cosmic::theme::Button::Text,
        );
        let idle = active(false, &theme);
        assert_eq!(idle.icon_color, plain_active.icon_color);
        assert_eq!(idle.text_color, plain_active.text_color);
        assert_eq!(idle.background, plain_active.background);
        let accent = crate::shell_theme::accent(&theme);
        let hov = hovered(false, &theme);
        assert_eq!(hov.icon_color, Some(accent));
        assert_eq!(hov.text_color, Some(accent));
        assert_eq!(hov.background, plain_hover.background);
    }

    #[test]
    fn bookmarks_bar_control_style_is_white_idle_accent_hovered() {
        // Record 72: the bookmarks-bar delete/edit/add
        // controls are the scheme white idle and the theme
        // accent on hover (and while pressed); disabled is the
        // plain Text style, and the shared helper is untouched
        // (its own tests still pin it).
        let theme = cosmic::Theme::dark();
        let (active, disabled, hovered, pressed) =
            match bookmarks_bar_control_style(SmallButtonBase::Text, false) {
                cosmic::theme::Button::Custom {
                    active,
                    disabled,
                    hovered,
                    pressed,
                } => (active, disabled, hovered, pressed),
                _ => panic!("bookmarks_bar_control_style must be Button::Custom"),
            };
        let white = crate::shell_theme::white(&theme);
        let idle = active(false, &theme);
        assert_eq!(idle.icon_color, Some(white));
        assert_eq!(idle.text_color, Some(white));
        let accent = crate::shell_theme::accent(&theme);
        let hov = hovered(false, &theme);
        assert_eq!(hov.icon_color, Some(accent));
        assert_eq!(hov.text_color, Some(accent));
        let press = pressed(false, &theme);
        assert_eq!(press.icon_color, Some(accent));
        assert_eq!(press.text_color, Some(accent));
        let plain_disabled =
            <cosmic::Theme as cosmic::widget::button::Catalog>::disabled(
                &theme,
                &cosmic::theme::Button::Text,
            );
        let dis = disabled(&theme);
        assert_eq!(dis.icon_color, plain_disabled.icon_color);
        assert_eq!(dis.text_color, plain_disabled.text_color);
        assert_eq!(dis.background, plain_disabled.background);
    }

    #[test]
    fn menu_lists_only_working_items() {
        // The exact menu contents — and the exclusion list: every
        // screenshot item whose backend does not exist. If a new
        // backend lands, this test is the place that grows the
        // menu (add the item to `menu_items` and the case here).
        // Stage 11 Rec 4: New Tab has a backend now (the
        // multi-tab shell), so it is listed, not excluded.
        // Record 138 (M10 Rec 4): Downloads has a backend now
        // (prompt + streaming sink + list landed together), so
        // it is listed, not excluded. Record 140 (M10 Rec 6):
        // Find in Page has a backend now (the find bar +
        // renderer search), so it is listed, not excluded.
        // Record 141 (M10 Rec 7): Zoom In / Zoom Out / Reset
        // Zoom have a backend now (the worker lays out at the
        // CSS viewport, the paint list scales to device px), so
        // they are listed — the old bare "Zoom" entry (a
        // sub-menu in the reference screenshot, with no backend
        // then) is not.
        assert_eq!(
            menu_items(),
            &[
                "History",
                "New Tab",
                "New Window",
                "Settings",
                "DevTools",
                "Downloads",
                "Find in Page",
                "Zoom In",
                "Zoom Out",
                "Reset Zoom"
            ]
        );
        for forbidden in [
            "Bookmarks",
            "Sync and save data",
            "Profiles",
            "Porn Mode",
            "Passwords",
            "Extensions and Themes",
            "Print",
            "Save Page As",
            "Translate Page",
            "Zoom",
        ] {
            assert!(
                !menu_items().contains(&forbidden),
                "menu must not list {forbidden} (no working backend)"
            );
        }
    }

    // Record 138 (M10 Rec 4): the full download flow through the
    // shell — offer opens the prompt, Save tells the worker to
    // stream, chunks land in the temp file, the end marker
    // finalises into ~/Downloads, and the Downloads panel lists
    // the saved file. The fake worker channel (`renderer_tx`)
    // proves the shell's answers, not just its state.
    #[test]
    fn download_offer_opens_prompt_and_save_streams_to_disk() {
        let (dir, home, mut app) = test_shell("download-offer-save");
        let tab_id = app.active().id;
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadOffered {
                download_id: 3,
                url: "https://example.com/report.pdf".to_string(),
                filename: "report.pdf".to_string(),
                origin: "https://example.com".to_string(),
                size: Some(6),
                needs_keep_confirmation: false,
                epoch: 0,
            },
        ));
        let key = (tab_id, 3);
        assert!(app.download_dialog.is_some());
        assert_eq!(app.download_dialog.as_ref().unwrap().filename, "report.pdf");
        assert_eq!(
            app.downloads.record(key).unwrap().state,
            crate::downloads::DownloadState::Queued
        );
        // The prompt dialog renders (filename + origin + size).
        let _ = app.download_dialog_overlay(app.download_dialog.as_ref().unwrap());
        let _ = app.update(Message::DownloadSave);
        assert!(app.download_dialog.is_none());
        assert_eq!(
            app.downloads.record(key).unwrap().state,
            crate::downloads::DownloadState::Downloading
        );
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::DownloadAccepted { download_id: 3 }
        );
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadChunk {
                download_id: 3,
                bytes: b"abc".to_vec(),
            },
        ));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadChunk {
                download_id: 3,
                bytes: b"def".to_vec(),
            },
        ));
        assert_eq!(app.downloads.record(key).unwrap().received, 6);
        assert!(
            app.downloads
                .active_summary()
                .unwrap()
                .contains("report.pdf")
        );
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadStreamEnd { download_id: 3 },
        ));
        let record = app.downloads.record(key).unwrap();
        assert_eq!(record.state, crate::downloads::DownloadState::Completed);
        let dest = record.dest_path.clone().unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"abcdef");
        assert_eq!(
            record.sha256_hex.as_deref(),
            Some(crate::downloads::hash_bytes(b"abcdef").as_str())
        );
        assert!(app.active().status.contains("Downloaded report.pdf"));
        // The Downloads panel lists it.
        let _ = app.update(Message::ShowDownloads);
        assert_eq!(app.panel, Some(Panel::Downloads));
        let _ = app.list_panel(Panel::Downloads);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 138 (M10 Rec 4): cancel abandons the offer (the
    // worker is told, the record cancels, nothing is written);
    // a "gone" offer fails the record and closes the prompt;
    // a stale offer (older epoch) is dropped and the worker is
    // told to forget it. A payload that needs a Keep renders
    // the prompt with the keep warning.
    #[test]
    fn download_cancel_and_gone_and_stale_offer() {
        let (dir, home, mut app) = test_shell("download-cancel-keep");
        let tab_id = app.active().id;
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let offer = |download_id: u64, filename: &str, keep: bool, epoch: u64| {
            RendererToBrowser::DownloadOffered {
                download_id,
                url: format!("https://example.com/{filename}"),
                filename: filename.to_string(),
                origin: "https://example.com".to_string(),
                size: None,
                needs_keep_confirmation: keep,
                epoch,
            }
        };
        // An ELF payload: the prompt wants a Keep.
        let _ = app.update(Message::RendererEvent(tab_id, offer(5, "tool", true, 0)));
        let dialog = app.download_dialog.as_ref().unwrap();
        assert!(dialog.prompt.needs_keep_confirmation);
        let _ = app.download_dialog_overlay(dialog);
        let _ = app.update(Message::DownloadCancel);
        assert!(app.download_dialog.is_none());
        assert_eq!(
            app.downloads.record((tab_id, 5)).unwrap().state,
            crate::downloads::DownloadState::Cancelled
        );
        assert_eq!(
            next_download_answer(&mut rx),
            BrowserToRenderer::DownloadCancelled { download_id: 5 }
        );
        // A gone offer fails the record and closes the prompt.
        let _ = app.update(Message::RendererEvent(tab_id, offer(6, "f.bin", false, 0)));
        assert!(app.download_dialog.is_some());
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadGone { download_id: 6 },
        ));
        assert_eq!(
            app.downloads.record((tab_id, 6)).unwrap().state,
            crate::downloads::DownloadState::Failed
        );
        assert!(app.download_dialog.is_none());
        // A commit advances the tab's epoch; an older offer is
        // stale — dropped, and the worker is told to forget it.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DidCommit {
                url: "https://example.com/".to_string(),
                status: "Loaded https://example.com/".to_string(),
                replace: false,
                epoch: 4,
                meta_refresh: None,
            },
        ));
        let _ = app.update(Message::RendererEvent(tab_id, offer(7, "old.bin", false, 0)));
        assert!(app.download_dialog.is_none());
        assert!(app.downloads.record((tab_id, 7)).is_none());
        assert_eq!(
            next_download_answer(&mut rx),
            BrowserToRenderer::DownloadCancelled { download_id: 7 }
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 138 (M10 Rec 4): a commit abandons a still-queued
    // offer (prompt closes, record cancels — the worker already
    // dropped the body), but a download already streaming
    // survives the navigation and finishes in the background.
    #[test]
    fn download_commit_abandons_queued_offer_but_not_streaming() {
        let (dir, home, mut app) = test_shell("download-commit-abandon");
        let tab_id = app.active().id;
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let commit = |epoch: u64| {
            RendererToBrowser::DidCommit {
                url: "https://example.com/".to_string(),
                status: "Loaded https://example.com/".to_string(),
                replace: false,
                epoch,
                meta_refresh: None,
            }
        };
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadOffered {
                download_id: 1,
                url: "https://example.com/a.bin".to_string(),
                filename: "a.bin".to_string(),
                origin: "https://example.com".to_string(),
                size: Some(3),
                needs_keep_confirmation: false,
                epoch: 0,
            },
        ));
        assert!(app.download_dialog.is_some());
        let _ = app.update(Message::RendererEvent(tab_id, commit(1)));
        assert!(app.download_dialog.is_none());
        assert_eq!(
            app.downloads.record((tab_id, 1)).unwrap().state,
            crate::downloads::DownloadState::Cancelled
        );
        // A streaming download survives the next commit.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadOffered {
                download_id: 2,
                url: "https://example.com/b.bin".to_string(),
                filename: "b.bin".to_string(),
                origin: "https://example.com".to_string(),
                size: Some(3),
                needs_keep_confirmation: false,
                epoch: 1,
            },
        ));
        let _ = app.update(Message::DownloadSave);
        assert_eq!(
            next_download_answer(&mut rx),
            BrowserToRenderer::DownloadAccepted { download_id: 2 }
        );
        assert_eq!(
            app.downloads.record((tab_id, 2)).unwrap().state,
            crate::downloads::DownloadState::Downloading
        );
        let _ = app.update(Message::RendererEvent(tab_id, commit(2)));
        assert_eq!(
            app.downloads.record((tab_id, 2)).unwrap().state,
            crate::downloads::DownloadState::Downloading,
            "a streaming download survives its tab navigating on"
        );
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadChunk {
                download_id: 2,
                bytes: b"abc".to_vec(),
            },
        ));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DownloadStreamEnd { download_id: 2 },
        ));
        assert_eq!(
            app.downloads.record((tab_id, 2)).unwrap().state,
            crate::downloads::DownloadState::Completed
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn new_window_spawns_this_executable() {
        // The New Window action spawns this binary with no args
        // (a bare launch opens the start page in its own window).
        // The test checks the command, not the spawn itself —
        // spawning would open a real window.
        let cmd = new_window_command().expect("current exe resolves");
        assert_eq!(
            cmd.get_program(),
            std::env::current_exe().expect("current exe resolves")
        );
        assert_eq!(cmd.get_args().count(), 0);
    }

    #[test]
    fn history_panel_is_capped_and_most_recent_first() {
        // The panel's slice logic, over a 60-entry session
        // history: the newest 50, newest first.
        let history: Vec<HistoryEntry> = (0..60)
            .map(|i| HistoryEntry::new(format!("https://example.com/{i}")))
            .collect();
        let shown: Vec<&HistoryEntry> =
            history.iter().rev().take(HISTORY_PANEL_LIMIT).collect();
        assert_eq!(shown.len(), HISTORY_PANEL_LIMIT);
        assert_eq!(shown[0].url, "https://example.com/59");
        assert_eq!(shown[49].url, "https://example.com/10");
    }

    #[test]
    fn record139_title_lands_on_history_entry_and_search_finds_it() {
        // Record 139 (M10 Rec 5): a TitleChanged stores the
        // title on the current history entry (and persists it),
        // and the panel's search matches it — substring over
        // URL + title, case-insensitive, newest first.
        let (dir, home, mut app) = test_shell("history-search-title");
        let tab_id = app.active().id;
        let commit = |url: &str, epoch: u64| {
            Message::RendererEvent(
                tab_id,
                RendererToBrowser::DidCommit {
                    url: url.to_string(),
                    status: format!("Loaded {url}"),
                    replace: false,
                    epoch,
                    meta_refresh: None,
                },
            )
        };
        let title = |title: &str, epoch: u64| {
            Message::RendererEvent(
                tab_id,
                RendererToBrowser::TitleChanged {
                    title: title.to_string(),
                    epoch,
                },
            )
        };
        let _ = app.update(commit("https://en.wikipedia.org/wiki/Rust", 1));
        let _ = app.update(title("Rust (programming language) - Wikipedia", 1));
        let _ = app.update(commit("https://example.com/", 2));
        let _ = app.update(title("Example Domain", 2));
        let history = &app.active().history;
        assert_eq!(history.len(), 2);
        assert_eq!(
            history[0].title.as_deref(),
            Some("Rust (programming language) - Wikipedia")
        );
        assert_eq!(history[1].title.as_deref(), Some("Example Domain"));
        // The panel filter, over the same entries the view
        // renders: title-only match, URL match, no match.
        let query = "rust".to_lowercase();
        let shown: Vec<&HistoryEntry> = history
            .iter()
            .rev()
            .filter(|entry| {
                crate::history::history_matches(&entry.url, entry.title.as_deref(), &query)
            })
            .take(HISTORY_PANEL_LIMIT)
            .collect();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].url, "https://en.wikipedia.org/wiki/Rust");
        let query = "example".to_lowercase();
        let shown: Vec<&HistoryEntry> = history
            .iter()
            .rev()
            .filter(|entry| {
                crate::history::history_matches(&entry.url, entry.title.as_deref(), &query)
            })
            .take(HISTORY_PANEL_LIMIT)
            .collect();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].url, "https://example.com/");
        let query = "zzz-no-such-page".to_lowercase();
        assert!(history.iter().rev().all(|entry| !crate::history::history_matches(
            &entry.url,
            entry.title.as_deref(),
            &query
        )));
        // And the title survived to disk in the version-2
        // file, so a restart still searches it.
        let loaded = crate::history::load_history();
        assert_eq!(loaded.len(), 2);
        assert_eq!(
            loaded[0].title.as_deref(),
            Some("Rust (programming language) - Wikipedia")
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 140 (M10 Rec 6): the find bar through the shell —
    // open, type (searches as you type, the worker is asked
    // over the fake channel), results land the count, Enter
    // steps forward, Ctrl+Shift+G steps back, Escape closes the
    // bar and clears the search worker-side. The fake worker
    // channel (`renderer_tx`) proves the shell's sends, not just
    // its state.
    #[test]
    fn record140_find_bar_search_steps_and_closes() {
        let (dir, home, mut app) = test_shell("find-bar-flow");
        let tab_id = app.active().id;
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        // The bar starts closed and takes no space.
        assert!(app.find_bar.is_none());
        assert!(app.find_bar_row().is_none());
        let _ = app.update(Message::OpenFind);
        assert!(app.find_bar.is_some());
        assert_eq!(app.find_bar.as_ref().unwrap().query, "");
        assert!(app.find_bar_row().is_some());
        // Typing searches at once.
        let _ = app.update(Message::FindQueryChanged("domain".to_string()));
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::FindText {
                query: "domain".to_string(),
                case_sensitive: false,
                whole_word: false,
                epoch: 0,
            }
        );
        // The worker's answer lands the count.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::FindResults {
                epoch: 0,
                total: 3,
                current: Some(0),
            },
        ));
        let bar = app.find_bar.as_ref().unwrap();
        assert_eq!(bar.total, Some(3));
        assert_eq!(bar.current, Some(0));
        // Enter steps to the next match.
        let _ = app.update(Message::FindNext);
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::FindNavigate {
                forward: true,
                epoch: 0
            }
        );
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::FindResults {
                epoch: 0,
                total: 3,
                current: Some(1),
            },
        ));
        assert_eq!(app.find_bar.as_ref().unwrap().current, Some(1));
        // Ctrl+Shift+G steps back.
        let _ = app.update(Message::KeyEvent {
            key: "g".to_string(),
            code: "KeyG".to_string(),
            pressed: true,
            repeat: false,
            modifiers: pluto_ipc::Modifiers {
                shift: true,
                ctrl: true,
                alt: false,
                meta: false,
            },
        });
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::FindNavigate {
                forward: false,
                epoch: 0
            }
        );
        // Escape closes the bar and clears the search.
        let _ = app.update(Message::KeyEvent {
            key: "Escape".to_string(),
            code: "Escape".to_string(),
            pressed: true,
            repeat: false,
            modifiers: pluto_ipc::Modifiers::default(),
        });
        assert!(app.find_bar.is_none());
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::FindClear { epoch: 0 }
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 140 (M10 Rec 6): no match shows as total 0; a
    // stale answer (older epoch) and a commit clear the count
    // without closing the bar; the option toggles re-search with
    // the new option.
    #[test]
    fn record140_find_no_match_stale_results_and_commit_clear() {
        let (dir, home, mut app) = test_shell("find-no-match");
        let tab_id = app.active().id;
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let commit = |url: &str, epoch: u64| {
            Message::RendererEvent(
                tab_id,
                RendererToBrowser::DidCommit {
                    url: url.to_string(),
                    status: format!("Loaded {url}"),
                    replace: false,
                    epoch,
                    meta_refresh: None,
                },
            )
        };
        let _ = app.update(commit("https://example.com/", 1));
        // The commit also syncs the session history to the
        // worker — drain it so the channel shows the find sends.
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::HistorySync {
                length: 1,
                index: 0
            }
        );
        let _ = app.update(Message::OpenFind);
        let _ = app.update(Message::FindQueryChanged("zzz".to_string()));
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::FindText {
                query: "zzz".to_string(),
                case_sensitive: false,
                whole_word: false,
                epoch: 1,
            }
        );
        // A stale answer (epoch 0 < the tab's 1) is dropped.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::FindResults {
                epoch: 0,
                total: 9,
                current: Some(0),
            },
        ));
        assert_eq!(app.find_bar.as_ref().unwrap().total, None);
        // The fresh answer lands: no match.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::FindResults {
                epoch: 1,
                total: 0,
                current: None,
            },
        ));
        let bar = app.find_bar.as_ref().unwrap();
        assert_eq!(bar.total, Some(0));
        assert_eq!(bar.current, None);
        // A commit clears the count but keeps the bar + query.
        let _ = app.update(commit("https://example.org/", 2));
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::HistorySync {
                length: 2,
                index: 1
            }
        );
        let bar = app.find_bar.as_ref().unwrap();
        assert_eq!(bar.query, "zzz");
        assert_eq!(bar.total, None);
        assert_eq!(bar.current, None);
        // The option toggles re-search with the new option.
        let _ = app.update(Message::FindToggleCase);
        assert!(app.find_bar.as_ref().unwrap().case_sensitive);
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::FindText {
                query: "zzz".to_string(),
                case_sensitive: true,
                whole_word: false,
                epoch: 2,
            }
        );
        let _ = app.update(Message::FindToggleWholeWord);
        assert!(app.find_bar.as_ref().unwrap().whole_word);
        assert_eq!(
            rx.try_recv().unwrap(),
            BrowserToRenderer::FindText {
                query: "zzz".to_string(),
                case_sensitive: true,
                whole_word: true,
                epoch: 2,
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 140 (M10 Rec 6): Ctrl+F opens the bar; the bar
    // follows the active tab — after a switch its results are
    // kept (not cleared) but the next step re-searches on the
    // new tab, and a background tab's answer is dropped.
    #[test]
    fn record140_find_ctrl_f_opens_and_results_follow_active_tab() {
        let (dir, home, mut app) = test_shell("find-tab-follow");
        let tab1_id = app.active().id;
        let (tx1, mut rx1) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx1);
        // Ctrl+F opens the bar.
        let _ = app.update(Message::KeyEvent {
            key: "f".to_string(),
            code: "KeyF".to_string(),
            pressed: true,
            repeat: false,
            modifiers: pluto_ipc::Modifiers {
                shift: false,
                ctrl: true,
                alt: false,
                meta: false,
            },
        });
        assert!(app.find_bar.is_some());
        let _ = app.update(Message::FindQueryChanged("domain".to_string()));
        assert_eq!(
            rx1.try_recv().unwrap(),
            BrowserToRenderer::FindText {
                query: "domain".to_string(),
                case_sensitive: false,
                whole_word: false,
                epoch: 0,
            }
        );
        let _ = app.update(Message::RendererEvent(
            tab1_id,
            RendererToBrowser::FindResults {
                epoch: 0,
                total: 2,
                current: Some(0),
            },
        ));
        assert_eq!(app.find_bar.as_ref().unwrap().total, Some(2));
        // A new tab becomes active with its own worker channel;
        // the bar stays open with its query and its old results
        // are kept — but the next step re-searches here, it does
        // not navigate the old tab's matches.
        app.new_tab("https://example.org".to_string());
        let tab2_id = app.active().id;
        assert_ne!(tab2_id, tab1_id);
        let (tx2, mut rx2) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx2);
        let bar = app.find_bar.as_ref().unwrap();
        assert_eq!(bar.query, "domain");
        assert_eq!(bar.total, Some(2));
        assert_eq!(bar.tab_id, tab1_id);
        let _ = app.update(Message::FindNext);
        assert_eq!(
            rx2.try_recv().unwrap(),
            BrowserToRenderer::FindText {
                query: "domain".to_string(),
                case_sensitive: false,
                whole_word: false,
                epoch: 0,
            }
        );
        let _ = app.update(Message::RendererEvent(
            tab2_id,
            RendererToBrowser::FindResults {
                epoch: 0,
                total: 1,
                current: Some(0),
            },
        ));
        let bar = app.find_bar.as_ref().unwrap();
        assert_eq!(bar.total, Some(1));
        assert_eq!(bar.tab_id, tab2_id);
        // Switching back: a background tab's answer is dropped.
        app.select_tab(0);
        let _ = app.update(Message::RendererEvent(
            tab2_id,
            RendererToBrowser::FindResults {
                epoch: 0,
                total: 7,
                current: Some(3),
            },
        ));
        let bar = app.find_bar.as_ref().unwrap();
        assert_eq!(bar.total, Some(1));
        assert_eq!(bar.tab_id, tab2_id);
        // The active tab's answer lands and retargets the bar.
        let _ = app.update(Message::RendererEvent(
            tab1_id,
            RendererToBrowser::FindResults {
                epoch: 0,
                total: 2,
                current: Some(1),
            },
        ));
        let bar = app.find_bar.as_ref().unwrap();
        assert_eq!(bar.total, Some(2));
        assert_eq!(bar.current, Some(1));
        assert_eq!(bar.tab_id, tab1_id);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 142 (Firefox-style round, supersedes record
    // 131's fixed-width contract): tabs SHRINK as more open —
    // from 176 px down to a 76 px minimum — and only when
    // pinned at the minimum and still overflowing does the
    // strip scroll. The width math is pure, so it is asserted
    // directly; the strip itself is built headlessly with
    // several tabs (and a frozen one) to prove the pieces fit.
    #[test]
    fn header_tab_bar_tabs_shrink_then_scroll() {
        assert_eq!(TAB_WIDTH, 176.0);
        assert_eq!(TAB_MIN_WIDTH, 76.0);
        assert_eq!(TAB_BAR_BUTTON, 28.0);
        const { assert!(TAB_WIDTH > TAB_BAR_BUTTON) };
        const { assert!(TAB_MIN_WIDTH > TAB_BAR_BUTTON) };
        // The strip at a 1920 px window is 1776 px wide.
        assert_eq!(tab_strip_width(1920.0), 1776.0);
        // One tab, and nine tabs, fit at full width.
        assert_eq!(tab_width_for(1, 1776.0), 176.0);
        assert_eq!(tab_width_for(9, 1776.0), 176.0);
        // Ten tabs shrink evenly instead of scrolling:
        // (1776 - 10*4 - 28) / 10 = 170.8.
        assert!((tab_width_for(10, 1776.0) - 170.8).abs() < 0.01);
        assert!(!tab_strip_overflow(10, 1776.0));
        // Thirty tabs pin at the minimum and overflow:
        // 30*76 + 30*4 + 28 = 2428 > 1776.
        assert_eq!(tab_width_for(30, 1776.0), 76.0);
        assert!(tab_strip_overflow(30, 1776.0));
        // A narrow 800 px window shrinks five tabs to 121.6.
        assert_eq!(tab_strip_width(800.0), 656.0);
        assert!((tab_width_for(5, 656.0) - 121.6).abs() < 0.01);
        assert!(!tab_strip_overflow(5, 656.0));
        // Zero tabs never divides by zero.
        assert_eq!(tab_width_for(0, 1776.0), 176.0);
        // The strip builds with several tabs (and a frozen one)
        // — the header helper is exercised headlessly; the
        // assertions are on the state that builds it.
        let (dir, home, mut app) = test_shell("tab-bar-widths");
        app.new_tab("https://example.com".to_string());
        app.new_tab("https://example.org".to_string());
        assert_eq!(app.tabs.len(), 3);
        let _ = app.header_tab_bar();
        // The strip is what the header's center region shows.
        assert_eq!(app.header_center().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 142: the title fade runs transparent (left) to
    // the chip background (right) across exactly the fade
    // width — the stops and the direction are asserted on the
    // gradient data, without rendering.
        /// Record 159: before the page title arrives the tab
    /// label is the host, never the full URL clipping to
    /// "https://"; the real title wins once it lands.
    #[test]
    fn record159_tab_label_shows_host_until_title_arrives() {
        let mut tab = Tab::new(1, "https://www.slow.com/".to_string());
        assert_eq!(tab_label(&tab), "slow.com");
        tab.active_url = "https://pastebin.com/raw/4bEbyYdE".to_string();
        tab.title = tab.active_url.clone();
        assert_eq!(tab_label(&tab), "pastebin.com");
        tab.title = "Slow Loot".to_string();
        assert_eq!(tab_label(&tab), "Slow Loot");
        tab.active_url = "about:blank".to_string();
        tab.title = tab.active_url.clone();
        assert_eq!(tab_label(&tab), "about:blank");
        assert_eq!(
            host_label("http://user@127.0.0.1:8080/x?y").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(host_label("about:settings"), None);
    }

    #[test]
    fn tab_title_fade_gradient_runs_transparent_to_chip() {
        let end = cosmic::iced::core::Color::from_rgb(0.2, 0.3, 0.4);
        let gradient = tab_title_fade_gradient(end, 24.0);
        assert_eq!(gradient.start.x, 0.0);
        assert_eq!(gradient.end.x, 24.0);
        assert_eq!(gradient.start.y, gradient.end.y);
        let stops: Vec<_> = gradient.stops.iter().flatten().collect();
        assert_eq!(stops.len(), 4);
        assert_eq!(stops[0].offset, 0.0);
        // Same hue, alpha 0 — never transparent black.
        assert_eq!(stops[0].color, cosmic::iced::core::Color { a: 0.0, ..end });
        assert!(stops.windows(2).all(|w| w[0].color.a < w[1].color.a));
        assert!(stops.iter().all(|s| (s.color.r, s.color.g, s.color.b)
            == (end.r, end.g, end.b)));
        assert_eq!(stops[3].offset, 1.0);
        assert_eq!(stops[3].color, end);
    }

    #[test]
    fn tab_fade_only_on_overflow() {
        // Erin's photo: short titles got a turquoise slab.
        assert!(!tab_title_overflows("yahoo.com", TAB_WIDTH));
        assert!(!tab_title_overflows("New Tab", TAB_WIDTH));
        assert!(tab_title_overflows(
            "A very long page title that cannot fit in one tab chip",
            TAB_WIDTH));
        assert_eq!(TAB_TITLE_FADE_WIDTH, 24.0);
        // Fade end colour is chip gradient at that x, not
        // solid turquoise: at frac 0.7 active is violet->turq mix.
        let theme = cosmic::theme::active();
        let mid = tab_chip_color_at(&theme, true, false, 0.7);
        assert_ne!(mid, shell_theme::turquoise());
        assert_eq!(tab_chip_color_at(&theme, true, false, 1.0),
                   shell_theme::turquoise());
    }

    #[test]
    fn tab_title_is_single_line() {
        assert_eq!(single_line_title("a\nb\r\nc\td"), "a b c d");
        assert_eq!(single_line_title("  spaced   out  "), "spaced out");
        assert_eq!(single_line_title("Plain Title"), "Plain Title");
        assert_eq!(single_line_title(""), "");
    }

    // Record 142: the fade's end colour is the chip's own
    // background — frozen is freeze blue, active the hover
    // shade, inactive the base shade — so the fade can never
    // show a seam against its chip.
    #[test]
    fn tab_chip_background_matches_chip_style() {
        use cosmic::iced::core::Background;
        let theme = cosmic::theme::active();
        for (active, frozen) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let bg = tab_chip_style(&theme, active, frozen).background;
            if frozen {
                assert_eq!(bg, Some(Background::Color(tab_chip_background(
                    &theme, active, frozen))));
            } else {
                assert!(matches!(bg, Some(Background::Gradient(_))),
                    "Bright & Cool gradient tab (active={active})");
            }
        }
    }

    // Record 158: the page scrollbar shows exactly when the
    // page can scroll — no bar for a page that fits, none
    // before the first list (unbounded maximum), and the
    // thumb tracks scroll from track start to track end.
    #[test]
    fn record158_scrollbar_thumb_presence_and_geometry() {
        // Fits / unbounded / degenerate: no bar.
        assert_eq!(scrollbar_thumb(800.0, 800.0, 0.0, 0.0), None);
        assert_eq!(scrollbar_thumb(800.0, 800.0, f32::INFINITY, 0.0), None);
        assert_eq!(scrollbar_thumb(0.0, 800.0, 400.0, 0.0), None);
        // Content twice the viewport: half-track thumb.
        let (off, len) = scrollbar_thumb(800.0, 800.0, 800.0, 0.0).unwrap();
        assert_eq!((off, len), (0.0, 400.0));
        // Halfway and bottom.
        assert_eq!(scrollbar_thumb(800.0, 800.0, 800.0, 400.0), Some((200.0, 400.0)));
        assert_eq!(scrollbar_thumb(800.0, 800.0, 800.0, 800.0), Some((400.0, 400.0)));
        // Overscroll clamps to the end, never past it.
        assert_eq!(scrollbar_thumb(800.0, 800.0, 800.0, 9999.0), Some((400.0, 400.0)));
        // A huge page still shows the 24 px floor thumb.
        let (_, len) = scrollbar_thumb(800.0, 800.0, 800_000.0, 0.0).unwrap();
        assert_eq!(len, 24.0);
    }

    // Record 158: closing a tab clamps the strip scroll to
    // the new content end immediately (no ghost space), and
    // the max-scroll math agrees with the strip geometry.
    #[test]
    fn record158_close_tab_clamps_strip_scroll() {
        // No overflow: no scroll room at any count that fits.
        assert_eq!(tab_strip_max_scroll(3, 1776.0), 0.0);
        assert_eq!(tab_strip_max_scroll(0, 1776.0), 0.0);
        // Overflow at minimum width: content minus viewport.
        let max = tab_strip_max_scroll(40, 656.0);
        assert!(max > 0.0);
        assert!(tab_strip_max_scroll(39, 656.0) < max);
        let (dir, home, mut app) = test_shell("record158-ghost");
        for i in 0..6 {
            app.new_tab(format!("https://example.com/{i}"));
        }
        app.window_size = (800.0, 600.0);
        app.tab_scroll_offset = 9999.0;
        app.tab_scroll_max = 9999.0;
        let _ = app.update(Message::CloseTab(1));
        let expect = tab_strip_max_scroll(app.tabs.len(), tab_strip_width(800.0));
        assert_eq!(app.tab_scroll_max, expect);
        assert_eq!(app.tab_scroll_offset, expect);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Tab-close garble fix (2026-12-15, Erin on-box: black
    // chip-shaped remnants across the strip after closing a
    // bunch of tabs): the strip shell identity is the exact
    // tab-id set, and reconciling the strip tree across
    // closing many tabs leaves exactly the remaining chips
    // keyed by their tab ids plus the "+" — no stale chip
    // subtree survives a close, from the front, middle, or
    // end. (Pixels are on-box proof; this pins the tree and
    // identity contract the repaint relies on.)
    #[test]
    fn tab_close_garble_strip_rebuilds_without_stale_chips() {
        // Identity: stable for an unchanged set, changes on
        // any close/open/reorder, no concatenation collisions.
        assert_eq!(
            tab_strip_shell_id([1, 2, 3].into_iter()),
            tab_strip_shell_id([1, 2, 3].into_iter())
        );
        assert_ne!(
            tab_strip_shell_id([1, 2, 3].into_iter()),
            tab_strip_shell_id([1, 3].into_iter())
        );
        assert_ne!(
            tab_strip_shell_id([1, 23].into_iter()),
            tab_strip_shell_id([12, 3].into_iter())
        );
        assert_ne!(
            tab_strip_shell_id([1, 2].into_iter()),
            tab_strip_shell_id([2, 1].into_iter())
        );

        fn strip_child_ids(
            tree: &cosmic::iced::core::widget::Tree,
        ) -> Vec<String> {
            // shell container -> scrollable -> row -> chips/plus
            let row = &tree.children[0].children[0];
            row.children
                .iter()
                .map(|child| format!("{:?}", child.id))
                .collect()
        }

        let (dir, home, mut app) = test_shell("tab-close-garble");
        for i in 0..11 {
            app.new_tab(format!("https://example.com/{i}"));
        }
        app.window_size = (1280.0, 800.0);
        let mut tree = {
            let mut element = app.header_tab_bar();
            let mut tree =
                cosmic::iced::core::widget::Tree::new(element.as_widget());
            tree.diff(element.as_widget_mut());
            tree
        };
        fn dump(tree: &cosmic::iced::core::widget::Tree, depth: usize) -> String {
            let mut out = format!(
                "{}{:?} children={}\n",
                "  ".repeat(depth),
                tree.id,
                tree.children.len()
            );
            for child in &tree.children {
                out.push_str(&dump(child, depth + 1));
            }
            out
        }
        assert_eq!(
            strip_child_ids(&tree).len(),
            app.tabs.len() + 1,
            "{}",
            dump(&tree, 0)
        );
        // Close from the front, then the middle, then the
        // end, down to one tab — mirroring
        // UserInterface::build (harvest named state, diff).
        let mut step = 0;
        while app.tabs.len() > 1 {
            let index = match step % 3 {
                0 => 0,
                1 => app.tabs.len() / 2,
                _ => app.tabs.len() - 1,
            };
            step += 1;
            let _ = app.update(Message::CloseTab(index));
            cosmic::iced::core::widget::tree::NAMED.with(|named| {
                *named.borrow_mut() = tree.take_all_named();
            });
            {
                let mut element = app.header_tab_bar();
                tree.diff(element.as_widget_mut());
            }
            cosmic::iced::core::widget::tree::NAMED.with(|named| {
                named.borrow_mut().clear();
            });
            let ids = strip_child_ids(&tree);
            assert_eq!(
                ids.len(),
                app.tabs.len() + 1,
                "strip children must be remaining tabs + plus: {ids:?}"
            );
            for (child, tab) in ids.iter().zip(app.tabs.iter()) {
                assert!(
                    child.contains(&format!("pluto-tab-{}", tab.id)),
                    "chip keyed by its tab id: {child} vs tab {}",
                    tab.id
                );
            }
            assert!(
                ids.last().unwrap().contains("pluto-tab-plus"),
                "plus stays last: {ids:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 158: the plus is an icon glyph now — its style
    // paints the icon white idle and accent hovered, on the
    // plain Icon button background (like the nav icons).
    #[test]
    fn record158_plus_style_is_white_idle_accent_hovered() {
        let theme = cosmic::Theme::dark();
        let (active, hovered) = match plus_button_style() {
            cosmic::theme::Button::Custom {
                active, hovered, ..
            } => (active, hovered),
            _ => panic!("plus_button_style must be Button::Custom"),
        };
        assert_eq!(
            active(false, &theme).icon_color,
            Some(crate::shell_theme::white(&theme))
        );
        assert_eq!(
            hovered(false, &theme).icon_color,
            Some(crate::shell_theme::accent(&theme))
        );
        // The glyph itself is a plus: two bars in the SVG.
        let svg = std::str::from_utf8(PLUS_ICON_SVG).unwrap();
        assert!(svg.contains("M7 2h2v5h5v2H9v5H7V9H2V7h5z"));
    }

    // Record 158: stale load progress settles the glow, and
    // a resize ends a running fade (old-geometry outline).
    #[test]
    fn record158_glow_settles_stale_progress_and_resize_ends_fade() {
        let (dir, home, mut app) = test_shell("record158-glow");
        // Fresh progress does not settle.
        app.active_mut().progress = Some((10, None));
        app.active_mut().progress_at = Some(std::time::Instant::now());
        let _ = app.update(Message::GlowTick);
        assert!(app.active().progress.is_some());
        // Stale progress settles: cleared, fade started.
        app.active_mut().progress_at = Some(
            std::time::Instant::now()
                - std::time::Duration::from_secs_f32(
                    address_glow::GLOW_STALE_PROGRESS_SECS + 1.0,
                ),
        );
        let _ = app.update(Message::GlowTick);
        assert!(app.active().progress.is_none());
        assert!(app.address_glow_fade.is_some());
        // A resize ends the fade at once.
        let _ = app.update(Message::WindowResized(1600.0, 900.0));
        assert!(app.address_glow_fade.is_none());
        assert_eq!(app.window_size, (1600.0, 900.0));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // 2026-12-21 on-box: startup panic "Downcast widget state"
    // (iced tree.rs) after the address bar went lazy. Mirror
    // UserInterface::build (harvest named state, diff) over the
    // whole shell view across glow ticks — fill changing and
    // fill steady — the lazy address bar must survive both.
    #[test]
    fn lazy_address_bar_survives_repeated_view_diffs() {
        let (dir, home, mut app) = test_shell("lazy-address-bar");
        app.active_mut().progress = Some((10, Some(100)));
        let mut tree = {
            let mut element = app.view();
            let mut tree =
                cosmic::iced::core::widget::Tree::new(element.as_widget());
            tree.diff(element.as_widget_mut());
            tree
        };
        for step in 0..8 {
            // Alternate steady fill (lazy hash unchanged) with
            // advancing progress/fade (hash changes).
            if step % 2 == 1 {
                app.active_mut().progress =
                    Some((10 + step * 10, Some(100)));
            }
            if step == 6 {
                app.active_mut().progress = None;
                app.address_glow_fade = Some(0.1);
            }
            cosmic::iced::core::widget::tree::NAMED.with(|named| {
                *named.borrow_mut() = tree.take_all_named();
            });
            {
                let mut element = app.view();
                tree.diff(element.as_widget_mut());
            }
            cosmic::iced::core::widget::tree::NAMED.with(|named| {
                named.borrow_mut().clear();
            });
        }
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // 2026-12-20: progress landing after its navigation committed
    // (the worker's progress channel races the commit) must not
    // resurrect the "Loading… N bytes" overlay on a loaded page
    // (mozilla.org stuck loading overlay on-box). Live progress
    // (newer epoch than the committed one) still shows.
    #[test]
    fn stale_load_progress_after_commit_does_not_resurrect_overlay() {
        let (dir, home, mut app) = test_shell("stale-progress");
        let tab_id = app.active().id;
        let progress = |epoch: u64| RendererToBrowser::LoadProgress {
            epoch,
            received: 4096,
            total: Some(8192),
        };
        // Live load (epoch 1 > committed 0): progress shows.
        let _ = app.update(Message::RendererEvent(tab_id, progress(1)));
        assert_eq!(app.active().progress, Some((4096, Some(8192))));
        // Commit epoch 1: progress clears.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DidCommit {
                url: "https://example.com/".to_string(),
                status: "Loaded https://example.com/".to_string(),
                replace: false,
                epoch: 1,
                meta_refresh: None,
            },
        ));
        assert!(app.active().progress.is_none());
        // The final chunk's late progress for epoch 1: dropped.
        let _ = app.update(Message::RendererEvent(tab_id, progress(1)));
        assert!(
            app.active().progress.is_none(),
            "stale progress must not resurrect the loading overlay"
        );
        // Next navigation (epoch 2): progress shows again.
        let _ = app.update(Message::RendererEvent(tab_id, progress(2)));
        assert_eq!(app.active().progress, Some((4096, Some(8192))));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 142: an arrow step is one tab width, clamped to
    // [0, max] — left never goes below 0, right never past
    // the max, and a zero max pins both.
    #[test]
    fn tab_scroll_target_clamps_to_the_strip_ends() {
        assert_eq!(tab_scroll_target(0.0, -1.0, 176.0, 500.0), 0.0);
        assert_eq!(tab_scroll_target(100.0, -1.0, 176.0, 500.0), 0.0);
        assert_eq!(tab_scroll_target(100.0, 1.0, 176.0, 500.0), 276.0);
        assert_eq!(tab_scroll_target(400.0, 1.0, 176.0, 500.0), 500.0);
        assert_eq!(tab_scroll_target(0.0, 1.0, 176.0, 0.0), 0.0);
    }

    // Record 142: the preview popup anchors to its tab's
    // strip position minus the scroll offset, and clamps
    // inside the window — tab 0 sits at the strip's left
    // edge, a scrolled tab further left, and a tab near the
    // right edge never pushes the popup off-screen.
    #[test]
    fn tab_preview_left_anchors_to_the_tab() {
        assert_eq!(tab_preview_left(0, 176.0, 0.0, 1920.0), 16.0);
        assert_eq!(tab_preview_left(2, 176.0, 0.0, 1920.0), 376.0);
        assert_eq!(tab_preview_left(2, 176.0, 100.0, 1920.0), 276.0);
        assert_eq!(
            tab_preview_left(10, 176.0, 0.0, 1920.0),
            1920.0 - TAB_PREVIEW_WIDTH - 8.0
        );
    }

    // Erin, 2026-12-19 ("why on this side?"): the extension
    // popup anchors under its right-side toolbar button, not
    // the window's left edge — its right edge aligns with the
    // button's right edge, and a narrow window clamps it
    // in-window instead of pushing it off-screen.
    #[test]
    fn extension_popup_left_anchors_under_toolbar_button() {
        // UA Switcher width in a full-HD window: right edge at
        // the button's right edge (48px inset), not x=0.
        let left = extension_popup_left(1920.0, 340.0);
        assert_eq!(left + 340.0, 1920.0 - EXT_POPUP_ANCHOR_RIGHT_INSET);
        // Narrow window: clamped to the 8px left margin.
        assert_eq!(extension_popup_left(360.0, 340.0), 8.0);
        // Popup wider than the window: still the left margin,
        // never negative.
        assert_eq!(extension_popup_left(300.0, 340.0), 8.0);
    }

    // Record 142: hovering a tab shows its preview (title +
    // URL + placeholder); leaving hides it; closing a tab
    // clears it (indices shift); a hover for a tab that no
    // longer exists shows nothing.
    #[test]
    fn tab_preview_overlay_follows_hover_and_tab_changes() {
        let (dir, home, mut app) = test_shell("tab-preview");
        app.new_tab("https://example.com".to_string());
        assert!(app.tab_preview_overlay().is_none());
        let _ = app.update(Message::TabPreviewHover(1));
        assert_eq!(app.tab_preview, Some(1));
        assert!(app.tab_preview_overlay().is_some());
        let _ = app.update(Message::TabPreviewLeave);
        assert_eq!(app.tab_preview, None);
        assert!(app.tab_preview_overlay().is_none());
        // A hover for a missing tab is dropped.
        let _ = app.update(Message::TabPreviewHover(99));
        assert_eq!(app.tab_preview, None);
        assert!(app.tab_preview_overlay().is_none());
        // Closing a tab clears a live preview.
        let _ = app.update(Message::TabPreviewHover(1));
        assert_eq!(app.tab_preview, Some(1));
        let _ = app.update(Message::CloseTab(1));
        assert_eq!(app.tab_preview, None);
        assert!(app.tab_preview_overlay().is_none());
        // Selecting a tab clears it too.
        let _ = app.update(Message::TabPreviewHover(0));
        assert_eq!(app.tab_preview, Some(0));
        let _ = app.update(Message::SelectTab(0));
        assert_eq!(app.tab_preview, None);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 134: the strip must be Fill width — libcosmic's
    // header bar centers a Shrink child, so a Shrink strip is
    // the record 131 centering bug back again (tabs centred with
    // empty header on both sides). Fill takes the whole center
    // region, so the tabs start at the left and grow right.
    // (The width itself is pinned by the record134 grep-gate:
    // this iced version's `Widget` trait exposes no `width()`
    // on `&dyn Widget`, so the element tree cannot report it.)
    //
    // Same round: a titled tab carries its site favicon (the
    // worker's `FaviconChanged` lands in `favicon_id`, and the
    // chip renders that image), and its title is scheme white
    // (`shell_theme::white`) so it reads on the dark header bar.
    // A blank tab keeps the default icon and no invented title.
    #[test]
    fn header_tab_bar_strip_left_aligned_white_title_site_favicon() {
        let (dir, home, mut app) = test_shell("tab-strip-left");
        app.new_tab("https://example.com".to_string());
        app.new_tab("https://example.org".to_string());
        assert_eq!(app.tabs.len(), 3);
        // The strip builds with titled tabs (white title + site
        // favicon path) and with the blank tab.
        let _ = app.header_tab_bar();
        // The title colour the chip uses is scheme white.
        assert_eq!(
            crate::shell_theme::white(&cosmic::theme::active()),
            cosmic::iced::core::Color::WHITE,
            "tab titles must be white on the dark header bar"
        );
        // A titled tab with a fetched favicon carries it.
        let tab_id = app.tabs[1].id;
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::ResourceReady {
                epoch: 0,
                resource_id: ResourceId(7),
                resource: Resource::Image {
                    width: 32,
                    height: 32,
                    rgba: vec![200; 32 * 32 * 4],
                },
            },
        ));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::FaviconChanged {
                resource_id: Some(ResourceId(7)),
            },
        ));
        assert_eq!(app.tabs[1].favicon_id, Some(ResourceId(7)));
        let _ = app.favicon_element(&app.tabs[1]);
        let _ = app.header_tab_bar();
        // A blank tab has no site favicon and no invented title.
        let _ = app.update(Message::NewTab);
        assert_eq!(app.active().favicon_id, None);
        let _ = app.header_tab_bar();
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 136 corrects record 134: the active tab's indicator
    // is a plain blue outline — the 2px accent border in
    // `tab_chip_style` — NOT the AddressGlow glow ring record 134
    // stacked under the chip. The loading glow stays on the
    // address bar only. A frozen tab's whole chip is still filled
    // freeze blue (`tab_chip_style` background = GLOW_BLUE).
    // Both are asserted directly on the pure style function.
    #[test]
    fn header_tab_bar_active_outline_and_frozen_fill() {
        use cosmic::iced::core::Background;
        let theme = cosmic::theme::active();
        let component = &theme.current_container().component;
        // Active: a plain blue outline — 2px, accent colour
        // (#0339F8). Frozen or not, the border rule is the same.
        for frozen in [false, true] {
            let style = tab_chip_style(&theme, true, frozen);
            assert_eq!(
                style.border.width, 2.0,
                "an active tab's outline must be 2px (frozen={frozen})"
            );
            assert_eq!(
                style.border.color,
                crate::shell_theme::accent(&theme),
                "an active tab's outline must be the accent blue (frozen={frozen})"
            );
        }
        // Inactive: a 1px divider edge, not an outline.
        for frozen in [false, true] {
            let style = tab_chip_style(&theme, false, frozen);
            assert_eq!(
                style.border.width, 1.0,
                "an inactive tab has only the 1px divider edge (frozen={frozen})"
            );
        }
        // Frozen: the whole chip is freeze blue, active or not.
        for active in [false, true] {
            let style = tab_chip_style(&theme, active, true);
            assert_eq!(
                style.background,
                Some(Background::Color(address_glow::GLOW_BLUE)),
                "a frozen tab's chip must be filled freeze blue (active={active})"
            );
        }
        // Not frozen: the old backgrounds stand — active is the
        // hover shade, inactive the base shade.
        assert!(matches!(
            tab_chip_style(&theme, true, false).background,
            Some(Background::Gradient(_))
        ), "active tab is a Bright & Cool gradient");
        assert!(matches!(
            tab_chip_style(&theme, false, false).background,
            Some(Background::Gradient(_))
        ), "inactive tab is a dimmer gradient");
        // The strip builds with an active tab (plain blue outline,
        // no glow ring) and with a frozen tab (blue fill + ❄).
        let (dir, home, mut app) = test_shell("tab-outline-fill");
        app.new_tab("https://example.com".to_string());
        let _ = app.header_tab_bar();
        let (tx, _rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let _ = app.update(Message::ToggleFreezeTab);
        assert!(app.active().frozen);
        let _ = app.header_tab_bar();
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn tab_switch_is_instant_with_no_animation() {
        // Record 131: opening a blank tab and selecting an
        // existing tab both switch at once — no splash, no slide,
        // no ticker. Selecting the active tab stays a no-op.
        let (dir, home, mut app) = test_shell("switch-instant");
        let _ = app.update(Message::NewTab);
        assert_eq!(app.active().active_url, NEW_TAB_URL);
        assert_eq!(app.active_tab, 1);
        app.new_tab("https://example.com".to_string());
        app.new_tab("https://example.org".to_string());
        // Tab 0 is the shell's first tab (the homepage URL).
        let first_url = app.tabs[0].active_url.clone();
        let _ = app.update(Message::SelectTab(0));
        assert_eq!(app.active_tab, 0);
        assert_eq!(app.active().active_url, first_url);
        let active = app.active_tab;
        let _ = app.update(Message::SelectTab(active));
        assert_eq!(app.active_tab, active);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn freeze_still_works_from_the_header_tab_strip() {
        // Record 131: freeze/unfreeze did not move with the
        // animations — Ctrl+Shift+F still freezes the active tab
        // from the header strip, and the frozen tab still shows
        // its ❄ marker in its tab chip.
        let (dir, home, mut app) = test_shell("freeze-header");
        let (tx, _rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let _ = app.update(Message::ToggleFreezeTab);
        assert!(app.active().frozen);
        // The strip still builds for a frozen tab (chip + glow).
        let _ = app.header_tab_bar();
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }


    #[test]
    fn freeze_saves_state_to_disk_and_shuts_the_renderer_down() {
        // Record 110: Ctrl+Shift+F freezes the active tab — its
        // state lands on disk, a Shutdown goes to its renderer,
        // and the freeze animation runs to full.
        let (dir, home, mut app) = test_shell("freeze-disk");
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let tab_id = app.active().id;
        let url = app.active().active_url.clone();
        let _ = app.update(Message::KeyEvent {
            key: "F".to_string(),
            code: "KeyF".to_string(),
            pressed: true,
            repeat: false,
            modifiers: pluto_ipc::Modifiers {
                shift: true,
                ctrl: true,
                alt: false,
                meta: false,
            },
        });
        assert!(app.active().frozen);
        assert_eq!(app.active().freeze_progress, 0.0);
        // The disk state is the source of truth: URL, title,
        // scroll, and the tab id all round-trip.
        let frozen_dir = frozen::frozen_dir().expect("temp HOME has a profile dir");
        let saved = frozen::load(&frozen_dir, tab_id).expect("freeze writes its disk state");
        assert_eq!(saved.url, url);
        assert_eq!(saved.title, "Example Domain");
        assert_eq!(saved.scroll, (0.0, 0.0));
        // The renderer got its shutdown (the bridge drops the
        // child orderly on it — no crash is reported).
        let mut saw_shutdown = false;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, BrowserToRenderer::Shutdown) {
                saw_shutdown = true;
            }
        }
        assert!(saw_shutdown, "freeze sends Shutdown to the renderer");
        // The freeze animation runs to full on the ticker.
        let mut ticks = 0;
        while app.active().freeze_progress < 1.0 {
            let _ = app.update(Message::FreezeTick);
            ticks += 1;
            assert!(ticks < 100, "the freeze never completed");
        }
        assert_eq!(app.active().freeze_progress, 1.0);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn unfreeze_restores_state_and_re_navigates() {
        // Record 110: unfreezing reads the disk state back, deletes
        // the file, and re-navigates to the saved URL — which
        // respawns the renderer through the normal bridge path.
        let (dir, home, mut app) = test_shell("unfreeze-restore");
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let tab_id = app.active().id;
        let url = app.active().active_url.clone();
        let _ = app.update(Message::ToggleFreezeTab);
        assert!(app.active().frozen);
        // Drain the Shutdown so only the unfreeze's commands remain.
        while rx.try_recv().is_ok() {}
        let _ = app.update(Message::ToggleFreezeTab);
        assert!(!app.active().frozen);
        // The disk file is gone once the restore is under way.
        let frozen_dir = frozen::frozen_dir().expect("temp HOME has a profile dir");
        assert!(frozen::load(&frozen_dir, tab_id).is_none());
        // The re-navigation went out on the (kept) command channel.
        let mut saw_commit = false;
        while let Ok(cmd) = rx.try_recv() {
            if let BrowserToRenderer::CommitNavigation { url: got, .. } = cmd {
                assert_eq!(got, url);
                saw_commit = true;
            }
        }
        assert!(saw_commit, "unfreeze re-navigates to the saved URL");
        assert_eq!(app.active().pending_scroll_restore, Some((0.0, 0.0)));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn clicking_a_frozen_tab_unfreezes_it() {
        // Record 110: a frozen tab unfreezes when it is clicked
        // (or selected any other way) — the disk state is
        // restored and the tab resumes, then the slide plays.
        let (dir, home, mut app) = test_shell("frozen-click");
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let tab_id = app.active().id;
        let _ = app.update(Message::ToggleFreezeTab);
        assert!(app.active().frozen);
        app.new_tab("https://example.com".to_string());
        assert_eq!(app.active_tab, 1);
        while rx.try_recv().is_ok() {}
        let _ = app.update(Message::SelectTab(0));
        assert!(!app.tabs[0].frozen);
        assert_eq!(app.active_tab, 0);
        let frozen_dir = frozen::frozen_dir().expect("temp HOME has a profile dir");
        assert!(frozen::load(&frozen_dir, tab_id).is_none());
        let mut saw_commit = false;
        while let Ok(cmd) = rx.try_recv() {
            if matches!(cmd, BrowserToRenderer::CommitNavigation { .. }) {
                saw_commit = true;
            }
        }
        assert!(saw_commit, "clicking a frozen tab re-navigates it");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn frozen_tab_blocks_navigation() {
        // Record 110: a frozen tab does not navigate — its
        // renderer is shut down. The only way back is unfreezing.
        let (dir, home, mut app) = test_shell("frozen-blocks-nav");
        let url = app.active().active_url.clone();
        let _ = app.update(Message::ToggleFreezeTab);
        assert!(app.active().frozen);
        app.commit_tab(0, "https://example.com".to_string());
        assert_eq!(app.active().active_url, url);
        assert!(app.active().status.contains("frozen"));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn freeze_is_a_noop_for_settings_tabs() {
        // Record 110: a settings tab has no renderer and nothing
        // to save — freezing it does nothing (and the menu shows
        // no Freeze entry for it).
        let (dir, home, mut app) = test_shell("freeze-settings");
        let _ = app.update(Message::ShowSettings);
        assert!(app.active().is_settings());
        let _ = app.update(Message::ToggleFreezeTab);
        assert!(!app.active().frozen);
        assert!(app.active().frozen_state.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn closing_a_frozen_tab_deletes_its_disk_state() {
        // Record 110: a frozen tab's disk state dies with it —
        // its file must not linger for a tab id a later tab reuses.
        let (dir, home, mut app) = test_shell("frozen-close");
        app.new_tab("https://example.com".to_string());
        let tab_id = app.active().id;
        let _ = app.update(Message::ToggleFreezeTab);
        assert!(app.active().frozen);
        let frozen_dir = frozen::frozen_dir().expect("temp HOME has a profile dir");
        assert!(frozen::load(&frozen_dir, tab_id).is_some());
        let _ = app.update(Message::CloseTab(app.active_tab));
        assert!(frozen::load(&frozen_dir, tab_id).is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn startup_restores_saved_frozen_tabs_in_order() {
        // Record 120: two frozen tabs saved by a previous
        // session come back frozen at startup, in saved-id
        // order, with their titles — and no navigation happens
        // (a frozen tab does no network until unfrozen).
        let five = frozen_json(5, "https://five.example/", "Fifth Page", (0.0, 100.0));
        let two = frozen_json(2, "https://two.example/", "Second Page", (0.0, 0.0));
        let (dir, home, app) = test_shell_with_frozen(
            "restore-two",
            &[("tab-5.json", &five), ("tab-2.json", &two)],
        );
        assert_eq!(app.tabs.len(), 3, "homepage + two restored frozen tabs");
        assert_eq!(app.active_tab, 0, "the homepage tab stays active");
        let first = &app.tabs[1];
        assert!(first.frozen);
        assert_eq!(first.title, "Second Page");
        assert_eq!(first.active_url, "https://two.example/");
        assert_eq!(first.freeze_progress, 1.0);
        assert!(
            first.pending_url.is_none(),
            "a restored frozen tab never navigates"
        );
        assert_eq!(first.history.len(), 2);
        assert_eq!(first.history_index, 1);
        let second = &app.tabs[2];
        assert!(second.frozen);
        assert_eq!(second.title, "Fifth Page");
        // No collision, so the files stay put under their ids.
        let frozen_dir = frozen::frozen_dir().expect("temp HOME has a profile dir");
        assert!(frozen::load(&frozen_dir, 2).is_some());
        assert!(frozen::load(&frozen_dir, 5).is_some());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn startup_skips_corrupt_frozen_state() {
        // Record 120: a corrupt JSON file (and an unrelated
        // file) never blocks startup — only the good state
        // restores.
        let good = frozen_json(3, "https://three.example/", "Third Page", (0.0, 0.0));
        let (dir, home, app) = test_shell_with_frozen(
            "restore-corrupt",
            &[
                ("tab-3.json", &good),
                ("tab-9.json", "{not json"),
                ("notes.txt", "not a frozen tab"),
            ],
        );
        assert_eq!(app.tabs.len(), 2, "only the valid frozen tab restores");
        assert!(app.tabs[1].frozen);
        assert_eq!(app.tabs[1].title, "Third Page");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn restored_frozen_tab_unfreezes_through_the_existing_path() {
        // Record 120: a tab restored at startup unfreezes
        // exactly like a tab frozen in this session — the disk
        // state is read back, the file is deleted, the tab
        // re-navigates, and the saved scroll is restored. The
        // unfreeze path never assumes the freeze happened in
        // this session.
        let saved = frozen_json(4, "https://four.example/page", "Fourth Page", (0.0, 420.0));
        let (dir, home, mut app) =
            test_shell_with_frozen("restore-unfreeze", &[("tab-4.json", &saved)]);
        assert_eq!(app.tabs.len(), 2);
        assert!(app.tabs[1].frozen);
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.tabs[1].renderer_tx = Some(tx);
        app.unfreeze_tab(1);
        assert!(!app.tabs[1].frozen);
        assert!(app.tabs[1].frozen_state.is_none());
        let frozen_dir = frozen::frozen_dir().expect("temp HOME has a profile dir");
        assert!(
            frozen::load(&frozen_dir, 4).is_none(),
            "unfreeze deletes the disk file"
        );
        let mut saw_commit = false;
        while let Ok(cmd) = rx.try_recv() {
            if let BrowserToRenderer::CommitNavigation { url, .. } = cmd {
                assert_eq!(url, "https://four.example/page");
                saw_commit = true;
            }
        }
        assert!(saw_commit, "unfreeze re-navigates to the saved URL");
        assert_eq!(app.tabs[1].pending_scroll_restore, Some((0.0, 420.0)));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn startup_reassigns_colliding_frozen_ids() {
        // Record 120: the previous session froze the startup
        // tab (id 0) and the next tab (id 1). At startup the
        // homepage tab is id 0 again, so the saved states need
        // fresh ids — in saved order, with neither file lost
        // to the other's move.
        let zero = frozen_json(0, "https://zero.example/", "Zero Page", (0.0, 0.0));
        let one = frozen_json(1, "https://one.example/", "One Page", (0.0, 50.0));
        let (dir, home, app) = test_shell_with_frozen(
            "restore-collision",
            &[("tab-0.json", &zero), ("tab-1.json", &one)],
        );
        assert_eq!(app.tabs.len(), 3, "homepage + two restored frozen tabs");
        let first = &app.tabs[1];
        let second = &app.tabs[2];
        assert!(first.frozen && second.frozen);
        assert_eq!(first.title, "Zero Page");
        assert_eq!(second.title, "One Page");
        assert_ne!(
            first.id, 0,
            "the restored tab must not share the homepage tab's id"
        );
        assert_ne!(
            second.id, 0,
            "the second restored tab keeps id 1, which no live tab holds"
        );
        assert_ne!(first.id, second.id, "restored tabs get distinct ids");
        assert!(
            app.next_tab_id > first.id.max(second.id),
            "later tabs never reuse a restored id"
        );
        // Both states still load back from disk under their new
        // ids — the move lost neither file.
        let frozen_dir = frozen::frozen_dir().expect("temp HOME has a profile dir");
        let back_first =
            frozen::load(&frozen_dir, first.id).expect("first restored state on disk");
        assert_eq!(back_first.title, "Zero Page");
        let back_second =
            frozen::load(&frozen_dir, second.id).expect("second restored state on disk");
        assert_eq!(back_second.title, "One Page");
        // The old tab-0 file is gone; tab-1 survives only when
        // the second tab kept id 1.
        assert!(!frozen_dir.join("tab-0.json").exists());
        if let Some(kept) = frozen::load(&frozen_dir, 1) {
            assert_eq!(kept.title, "One Page");
        }
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }
    #[test]
    fn revisit_restores_remembered_favicon() {
        // Record 93: the worker reports an origin's favicon
        // once, so navigating away and back restores it from the
        // tab's memory instead of leaving the default icon.
        let (dir, home, mut app) = test_shell("favicon-revisit");
        let tab_id = app.active().id;
        let home_url = app.active().active_url.clone();
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::ResourceReady {
                epoch: 0,
                resource_id: ResourceId(7),
                resource: Resource::Image {
                    width: 32,
                    height: 32,
                    rgba: vec![200; 32 * 32 * 4],
                },
            },
        ));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::FaviconChanged {
                resource_id: Some(ResourceId(7)),
            },
        ));
        assert_eq!(app.active().favicon_id, Some(ResourceId(7)));
        // Away to an origin with no known favicon: default icon.
        app.commit_tab(0, "https://elsewhere.example/".to_string());
        assert_eq!(app.active().favicon_id, None);
        // Back to the known origin: the favicon is restored at
        // once, with no worker round-trip.
        app.commit_tab(0, home_url);
        assert_eq!(app.active().favicon_id, Some(ResourceId(7)));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn menu_panel_width_is_compact() {
        // Chrome/Firefox-sized, not half-screen. The `<=` bound
        // is the contract; the allow is deliberate, as above.
        assert_eq!(MENU_PANEL_WIDTH, 260.0);
        assert!(MENU_PANEL_WIDTH <= 320.0);
    }

    #[test]
    fn shell_radius_is_small_and_nonzero() {
        assert_eq!(SHELL_RADIUS, 4.0);
    }

    #[test]
    fn close_control_is_red_ring_only() {
        // Erin, 2026-12-18: close is just a red O — no X, no
        // fill. libcosmic's controls hidden, Pluto's own in
        // header_end, ring SVG is a stroked unfilled circle.
        let (app, _) = PlutoBrowser::init(Core::default(), true);
        assert!(!app.core.window.show_close);
        assert!(!app.core.window.show_minimize);
        assert!(!app.core.window.show_maximize);
        assert_eq!(app.header_end().len(), 3);
        let svg = std::str::from_utf8(WINDOW_CLOSE_RING_ICON_SVG).unwrap();
        assert!(svg.contains("<circle"));
        assert!(svg.contains("fill=\"none\""));
        assert!(!svg.contains("<path"));
    }

    #[test]
    fn init_sets_sharp_window_corners() {
        // Corner fill-in (2026-11-29): init sets sharp_corners so
        // libcosmic's view_main draws the window's outer container
        // with radius 0 instead of radius_s + 4 — the rounded frame
        // Joel saw on-box. Set for both decoration modes: the outer
        // container is Pluto's own drawing either way.
        for decorations in [true, false] {
            let (app, _) = PlutoBrowser::init(Core::default(), decorations);
            assert!(app.core.window.sharp_corners);
        }
    }

    #[test]
    fn address_bar_hover_lightens_and_focus_is_neutral() {
        // Address-bar spec (Joel, 2026-11-30): hover goes darker
        // grey -> light grey; blue is load-only, so focus must
        // not be blue either. The theme default fails both: on
        // hover it keeps the idle background and only turns the
        // border accent blue; on focus it draws a 2px accent
        // border with a 2px offset ring (the cyan outline in the
        // video). The fix uses the theme's own hover surface
        // (`component.hover` — the sanctioned hover grey, the
        // same background the theme's `Inline` hovered variant
        // uses) for hover and focus, with the neutral divider
        // border and no offset ring. Lightness itself is a theme
        // fact (the hover surface is lighter than the idle
        // surface by design); this test pins the mechanism —
        // hover/focus resolve to the hover surface, the borders
        // are the divider, and focus has no offset ring.
        let theme = cosmic::Theme::dark();
        let style = small_text_input_style();
        let component = &theme.current_container().component;
        let hover_color =
            cosmic::iced::core::Color::from(component.hover);
        let divider =
            cosmic::iced::core::Color::from(component.divider);
        let bg_color = |a: &cosmic::widget::text_input::Appearance| match a.background
        {
            cosmic::iced::core::Background::Color(c) => Some(c),
            _ => None,
        };
        let active = <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::active(
            &theme, &style,
        );
        let hovered = <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::hovered(
            &theme, &style,
        );
        let focused = <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::focused(
            &theme, &style,
        );
        let active_bg = bg_color(&active).expect("active has a color background");
        let hovered_bg = bg_color(&hovered).expect("hovered has a color background");
        let focused_bg = bg_color(&focused).expect("focused has a color background");
        assert_eq!(hovered_bg, hover_color);
        assert_eq!(focused_bg, hovered_bg);
        assert_ne!(hovered_bg, active_bg);
        assert_eq!(hovered.border_color, divider);
        assert_eq!(focused.border_color, divider);
        assert_eq!(focused.border_offset, None);
    }

    #[test]
    fn address_bar_fill_gradient_loading_white_loaded() {
        // Erin 2026-12-21: gradient fill while loading, white loaded.
        let theme = cosmic::Theme::dark();
        let appearance = |strength: f32| {
            <cosmic::Theme as cosmic::widget::text_input::StyleSheet>::active(
                &theme, &address_bar_style(strength))
        };
        assert_eq!(appearance(0.0).background,
            cosmic::iced::core::Background::Color(cosmic::iced::core::Color::WHITE));
        assert!(matches!(appearance(1.0).background,
            cosmic::iced::core::Background::Gradient(_)));
        assert!(matches!(appearance(0.5).background,
            cosmic::iced::core::Background::Gradient(_)));
        // White text on full gradient, dark text on white.
        assert_eq!(appearance(1.0).text_color, Some(cosmic::iced::core::Color::WHITE));
        assert!(appearance(0.0).text_color.unwrap().r < 0.2);
    }

    #[test]
    fn resize_reasserts_sharp_window_corners() {
        // Corner fix (2026-11-30): libcosmic's `WindowMaximized`
        // arm overwrites `sharp_corners = maximized` on every X11
        // resize, so the init-time set never survives the first
        // resize. Both the resize handler and the delayed
        // re-assert message must set the flag back — the handler
        // covers the overwrite that already happened, the delayed
        // message covers the one still in flight.
        let (mut app, _) = PlutoBrowser::init(Core::default(), false);
        app.core.window.sharp_corners = false;
        let _ = app.update(Message::WindowResized(1024.0, 800.0));
        assert!(app.core.window.sharp_corners);
        app.core.window.sharp_corners = false;
        let _ = app.update(Message::SharpCornersReassert);
        assert!(app.core.window.sharp_corners);
    }

    #[test]
    fn bookmarks_bar_entries_reads_the_store_in_order() {
        let mut store = BookmarkStore::new();
        assert!(bookmarks_bar_entries(&store).is_empty());
        assert!(store.add("https://a.example/", "A"));
        let folder = store.add_folder("News");
        assert!(store.add("https://b.example/", "B"));
        assert_eq!(
            bookmarks_bar_entries(&store),
            vec![
                BarEntry::Bookmark {
                    title: "A".to_string(),
                    url: "https://a.example/".to_string(),
                },
                BarEntry::Folder {
                    id: folder,
                    name: "News".to_string(),
                },
                BarEntry::Bookmark {
                    title: "B".to_string(),
                    url: "https://b.example/".to_string(),
                },
            ]
        );
    }

    #[test]
    fn bookmark_dialog_prefill_new_and_editing() {
        let url = "https://example.com/";
        let fresh = BookmarkDialog::new(url, "Example Domain", None);
        assert_eq!(fresh.url, url);
        assert_eq!(fresh.original_url, url);
        assert_eq!(fresh.name, "Example Domain");
        assert!(!fresh.editing);
        assert!(fresh.tags.is_empty());
        assert!(fresh.keyword.is_empty());
        assert!(fresh.custom_favicon.is_none());
        assert!(fresh.error.is_none());
        let stored = Bookmark {
            url: url.to_string(),
            title: "My Name".to_string(),
            favicon: None,
            tags: vec!["rust".to_string(), "news".to_string()],
            keyword: Some("ex".to_string()),
        };
        let editing = BookmarkDialog::new(url, "Example Domain", Some(&stored));
        assert_eq!(editing.name, "My Name");
        assert_eq!(editing.tags, "rust, news");
        assert_eq!(editing.keyword, "ex");
        assert!(editing.editing);
    }

    #[test]
    fn initial_letter_uses_host_then_title() {
        assert_eq!(initial_letter("https://example.com/page", ""), 'E');
        assert_eq!(initial_letter("http://sub.example.org/", ""), 'S');
        assert_eq!(initial_letter("https://www.google.com/", "Google"), 'G');
        assert_eq!(initial_letter("https://www.youtube.com/", ""), 'Y');
        assert_eq!(initial_letter("https://www.reddit.com/", ""), 'R');
        assert_eq!(initial_letter("", "Hello"), 'H');
        assert_eq!(initial_letter("", ""), '?');
        assert_eq!(initial_letter("about:blank", ""), 'A');
    }

    #[test]
    fn internal_page_background_is_gradient_and_heart_decodes() {
        assert!(matches!(
            internal_page_background(),
            cosmic::iced::core::Background::Gradient(_)
        ));
        let heart = bundled_pluto_heart().expect("heart asset decodes");
        assert_eq!((heart.width, heart.height), (320, 320));
        // Erin's wallpaper decodes at full size behind the
        // new-tab column (hero above stays).
        let (_, w, h) = bundled_newtab_wallpaper().expect("wallpaper asset decodes");
        assert_eq!((*w, *h), (1918, 1017));
    }

    #[test]
    fn menu_overlay_top_offset_clears_the_nav_bar() {
        assert_eq!(menu_overlay_top_offset(), MENU_OVERLAY_TOP);
        // It clears the ~48px nav bar (+ divider).
        assert_eq!(MENU_OVERLAY_TOP, 56.0);
    }

    /// A temp HOME guard, mirroring the one in `bookmarks::tests`:
    /// profile reads/writes in these tests land in a throwaway
    /// dir, never in the real profile.
    struct DialogTestHome {
        old: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn with_test_home(tag: &str) -> (std::path::PathBuf, DialogTestHome) {
        let dir = std::env::temp_dir().join(format!("pluto-dialog-test-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old = std::env::var_os("HOME");
        // SAFETY: HOME is only read by the persistence helpers,
        // which run on this thread while the lock is held.
        unsafe {
            std::env::set_var("HOME", &dir);
        }
        (dir, DialogTestHome { old, _lock: lock })
    }

    fn restore_test_home(home: DialogTestHome) {
        unsafe {
            match home.old {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    /// A fresh shell under a temp HOME (no real profile, no real
    /// bookmarks) for the dialog state-machine tests, on a known
    /// page so the dialog prefills from the tab title.
    fn test_shell(tag: &str) -> (std::path::PathBuf, DialogTestHome, PlutoBrowser) {
        let (dir, guard) = with_test_home(tag);
        // Installed-user profile: welcome seen, known homepage.
        let profile = dir.join(".config/pluto");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join(PREFS_FILE),
            "{\"version\":3,\"welcome_seen\":true,\"homepage\":\"https://example.org\"}")
            .unwrap();
        let (mut app, _) = PlutoBrowser::init(Core::default(), false);
        app.active_mut().title = "Example Domain".to_string();
        (dir, guard, app)
    }

    /// The shell's next download answer on a fake worker channel
    /// (Record 138, M10 Rec 4): `DownloadAccepted` /
    /// `DownloadCancelled`, skipping the other commands the shell
    /// sends the worker in the same flow (a commit's
    /// `HistorySync` lands in the channel too — the download
    /// answer is what the test is proving, not the sync).
    fn next_download_answer(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<BrowserToRenderer>,
    ) -> BrowserToRenderer {
        loop {
            match rx.try_recv() {
                Ok(msg @ (BrowserToRenderer::DownloadAccepted { .. }
                | BrowserToRenderer::DownloadCancelled { .. })) => return msg,
                Ok(_) => continue,
                Err(_) => panic!("the shell sent no download answer"),
            }
        }
    }

    /// A frozen tab's saved JSON, for seeding the frozen-tabs
    /// dir before `init` in the record 120 restore tests.
    fn frozen_json(tab_id: u64, url: &str, title: &str, scroll: (f32, f32)) -> String {
        serde_json::to_string(&frozen::FrozenTabState {
            version: frozen::FROZEN_STATE_VERSION,
            tab_id,
            url: url.to_string(),
            title: title.to_string(),
            scroll,
            saved_at_unix: 1_700_000_000,
            history: vec![
                frozen::FrozenHistoryEntry {
                    url: "https://example.com/".to_string(),
                    scroll: (0.0, 0.0),
                    title: Some("Example".to_string()),
                },
                frozen::FrozenHistoryEntry {
                    url: url.to_string(),
                    scroll,
                    title: Some(title.to_string()),
                },
            ],
            zoom: 1.0,
        })
        .unwrap()
    }

    /// A fresh shell under a temp HOME whose frozen-tabs dir
    /// already holds `files` (name → contents) — the
    /// session-restore seed for record 120 tests. `init` runs
    /// the restore, so the app comes back with the saved frozen
    /// tabs already open.
    fn test_shell_with_frozen(
        tag: &str,
        files: &[(&str, &str)],
    ) -> (std::path::PathBuf, DialogTestHome, PlutoBrowser) {
        let (dir, guard) = with_test_home(tag);
        let frozen_dir = frozen::frozen_dir().expect("temp HOME has a profile dir");
        std::fs::create_dir_all(&frozen_dir).unwrap();
        for (name, contents) in files {
            std::fs::write(frozen_dir.join(name), contents).unwrap();
        }
        let (mut app, _) = PlutoBrowser::init(Core::default(), false);
        app.active_mut().title = "Example Domain".to_string();
        (dir, guard, app)
    }

    /// Record 107: `window.open` with `_blank` opens a new
    /// script-opened tab (active, opener recorded) and answers
    /// the opener's worker with the new tab's id.
    #[test]
    fn record107_window_open_creates_script_opened_tab() {
        let (dir, home, mut app) = test_shell("record107-open");
        let opener_id = app.active().id;
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let _ = app.update(Message::RendererEvent(
            opener_id,
            RendererToBrowser::WindowOpen {
                open_id: 1,
                url: "https://a.example/x".to_string(),
                target: "_blank".to_string(),
                noopener: false,
                noreferrer: false,
            },
        ));
        assert_eq!(app.tabs.len(), 2);
        let new_id = app.active().id;
        assert_ne!(new_id, opener_id);
        let tab = app.active();
        assert!(tab.script_opened);
        assert_eq!(tab.name, None);
        assert_eq!(tab.active_url, "https://a.example/x");
        assert_eq!(tab.pending_opener, Some((Some(opener_id), false)));
        assert_eq!(
            rx.try_recv().expect("opener answered"),
            BrowserToRenderer::WindowOpened {
                open_id: 1,
                tab_id: new_id
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 107: a `_self` target navigates the opener
    /// instead of opening a tab — no new tab, and the opener's
    /// worker is answered with its own id.
    #[test]
    fn record107_window_open_self_navigates_opener() {
        let (dir, home, mut app) = test_shell("record107-self");
        let opener_id = app.active().id;
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let _ = app.update(Message::RendererEvent(
            opener_id,
            RendererToBrowser::WindowOpen {
                open_id: 1,
                url: "https://a.example/self".to_string(),
                target: "_self".to_string(),
                noopener: false,
                noreferrer: false,
            },
        ));
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active().active_url, "https://a.example/self");
        // With a renderer attached, the navigation is a real
        // `CommitNavigation` to the worker (not a stashed
        // `pending_url`), followed by the `WindowOpened` answer
        // with this tab's own id.
        match rx.try_recv().expect("navigation dispatched") {
            BrowserToRenderer::CommitNavigation { url, .. } => {
                assert_eq!(url, "https://a.example/self");
            }
            other => panic!("expected CommitNavigation, got {other:?}"),
        }
        assert_eq!(
            rx.try_recv().expect("opener answered"),
            BrowserToRenderer::WindowOpened {
                open_id: 1,
                tab_id: opener_id
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 107: a named target opens a named tab the first
    /// time, and reuses (navigates) that tab the second time —
    /// spec-correct named-target reuse, not always-new-tab.
    #[test]
    fn record107_window_open_named_target_reuses_tab() {
        let (dir, home, mut app) = test_shell("record107-named");
        let opener_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            opener_id,
            RendererToBrowser::WindowOpen {
                open_id: 1,
                url: "https://a.example/one".to_string(),
                target: "chat".to_string(),
                noopener: false,
                noreferrer: false,
            },
        ));
        assert_eq!(app.tabs.len(), 2);
        let named_id = app.active().id;
        assert_eq!(app.active().name.as_deref(), Some("chat"));
        assert!(app.active().script_opened);
        let _ = app.update(Message::RendererEvent(
            opener_id,
            RendererToBrowser::WindowOpen {
                open_id: 2,
                url: "https://a.example/two".to_string(),
                target: "chat".to_string(),
                noopener: false,
                noreferrer: false,
            },
        ));
        assert_eq!(app.tabs.len(), 2, "named target reuses, never duplicates");
        let idx = app.tab_index(named_id).expect("named tab still there");
        assert_eq!(app.tabs[idx].active_url, "https://a.example/two");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 107: `window.close()` closes a tab opened by
    /// script and no-ops on a user-opened tab — including a
    /// `close()` with no target from the user tab itself.
    #[test]
    fn record107_window_close_only_script_opened_tabs() {
        let (dir, home, mut app) = test_shell("record107-close");
        let user_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            user_id,
            RendererToBrowser::WindowOpen {
                open_id: 1,
                url: "https://a.example/x".to_string(),
                target: "_blank".to_string(),
                noopener: false,
                noreferrer: false,
            },
        ));
        assert_eq!(app.tabs.len(), 2);
        let script_id = app.active().id;
        // Closing the user tab from the script tab is a no-op.
        let _ = app.update(Message::RendererEvent(
            script_id,
            RendererToBrowser::WindowClose {
                target_tab_id: Some(user_id),
            },
        ));
        assert_eq!(app.tabs.len(), 2);
        // Closing the script-opened tab closes it.
        let _ = app.update(Message::RendererEvent(
            script_id,
            RendererToBrowser::WindowClose {
                target_tab_id: Some(script_id),
            },
        ));
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active().id, user_id);
        // `window.close()` with no target from the user tab is a
        // no-op too (and the last tab never closes anyway).
        let _ = app.update(Message::RendererEvent(
            user_id,
            RendererToBrowser::WindowClose { target_tab_id: None },
        ));
        assert_eq!(app.tabs.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 107: `window.name` sets the tab's name, and an
    /// empty name clears it.
    #[test]
    fn record107_window_name_sets_tab_name() {
        let (dir, home, mut app) = test_shell("record107-name");
        let tab_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::WindowName {
                name: "chat".to_string(),
            },
        ));
        assert_eq!(app.active().name.as_deref(), Some("chat"));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::WindowName {
                name: String::new(),
            },
        ));
        assert_eq!(app.active().name, None);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 107: a cross-tab `postMessage` is forwarded to
    /// the target tab's worker with the sender's id.
    #[test]
    fn record107_cross_tab_message_forwarded_to_target() {
        let (dir, home, mut app) = test_shell("record107-xmsg");
        let sender_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            sender_id,
            RendererToBrowser::WindowOpen {
                open_id: 1,
                url: "https://a.example/x".to_string(),
                target: "_blank".to_string(),
                noopener: false,
                noreferrer: false,
            },
        ));
        let target_id = app.active().id;
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let _ = app.update(Message::RendererEvent(
            sender_id,
            RendererToBrowser::CrossTabMessage {
                target_tab_id: target_id,
                data_json: "{\"ping\":1}".to_string(),
                target_origin: "*".to_string(),
                source_origin: "https://example.com".to_string(),
            },
        ));
        match rx.try_recv().expect("forwarded to target") {
            BrowserToRenderer::CrossTabMessage {
                source_tab_id,
                data_json,
                target_origin,
                source_origin,
            } => {
                assert_eq!(source_tab_id, sender_id);
                assert_eq!(data_json, "{\"ping\":1}");
                assert_eq!(target_origin, "*");
                assert_eq!(source_origin, "https://example.com");
            }
            other => panic!("expected CrossTabMessage, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 107: a script-opened tab's worker learns its
    /// opener on `RendererReady`, before the first
    /// `CommitNavigation` — and the opener is one-shot.
    #[test]
    fn record107_renderer_ready_flushes_opener_first() {
        let (dir, home, mut app) = test_shell("record107-ready");
        let opener_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            opener_id,
            RendererToBrowser::WindowOpen {
                open_id: 1,
                url: "https://a.example/x".to_string(),
                target: "_blank".to_string(),
                noopener: false,
                noreferrer: false,
            },
        ));
        let new_id = app.active().id;
        assert_eq!(
            app.active().pending_opener,
            Some((Some(opener_id), false))
        );
        let (tx, mut rx) = pluto_ipc::command_channel();
        let _ = app.update(Message::RendererReady(new_id, tx));
        let mut saw_opener = false;
        let mut saw_commit = false;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                BrowserToRenderer::SetOpener {
                    opener_tab_id,
                    noopener,
                } => {
                    assert!(!saw_commit, "opener flushes before the first commit");
                    assert_eq!(opener_tab_id, Some(opener_id));
                    assert!(!noopener);
                    saw_opener = true;
                }
                BrowserToRenderer::CommitNavigation { .. } => saw_commit = true,
                _ => {}
            }
        }
        assert!(saw_opener, "SetOpener flushed on RendererReady");
        assert!(saw_commit, "first navigation still follows");
        assert!(
            app.active().pending_opener.is_none(),
            "opener is one-shot"
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 116: a `window.open` with `noreferrer` carries
    /// the suppression through to the new tab's first
    /// `CommitNavigation` — and `noopener` alone does not
    /// suppress the referrer (the two features are
    /// independent). The flag is one-shot: a later navigation
    /// on the same tab commits normally.
    #[test]
    fn record116_noreferrer_open_suppresses_first_commit_referer() {
        let (dir, home, mut app) = test_shell("record116-noreferrer");
        let opener_id = app.active().id;
        // `noreferrer` (with `noopener` too, as pages usually
        // write it): the new tab's first commit carries
        // `no_referrer`.
        let _ = app.update(Message::RendererEvent(
            opener_id,
            RendererToBrowser::WindowOpen {
                open_id: 1,
                url: "https://a.example/x".to_string(),
                target: "_blank".to_string(),
                noopener: true,
                noreferrer: true,
            },
        ));
        let new_id = app.active().id;
        assert!(
            app.active().pending_no_referrer,
            "noreferrer open sets the flag"
        );
        let (tx, mut rx) = pluto_ipc::command_channel();
        let _ = app.update(Message::RendererReady(new_id, tx));
        let mut saw_commit = false;
        while let Ok(cmd) = rx.try_recv() {
            if let BrowserToRenderer::CommitNavigation { no_referrer, .. } = cmd {
                assert!(
                    no_referrer,
                    "first commit of a noreferrer tab sends no Referer"
                );
                saw_commit = true;
            }
        }
        assert!(saw_commit, "first navigation follows the ready flush");
        assert!(
            !app.active().pending_no_referrer,
            "flag is one-shot"
        );
        // A second navigation on the same tab commits normally
        // again — the flag cleared at the first commit.
        let new_idx = app
            .tabs
            .iter()
            .position(|t| t.id == new_id)
            .expect("noreferrer tab exists");
        let (tx2, mut rx2) = pluto_ipc::command_channel();
        app.tabs[new_idx].renderer_tx = Some(tx2);
        app.commit_tab(new_idx, "https://a.example/y".to_string());
        let mut saw_second = false;
        while let Ok(cmd) = rx2.try_recv() {
            if let BrowserToRenderer::CommitNavigation { no_referrer, .. } = cmd {
                assert!(
                    !no_referrer,
                    "a later navigation sends the Referer again"
                );
                saw_second = true;
            }
        }
        assert!(saw_second, "second navigation commits");
        // `noopener` WITHOUT `noreferrer`: the opener is
        // severed but the referrer is NOT suppressed.
        let _ = app.update(Message::RendererEvent(
            opener_id,
            RendererToBrowser::WindowOpen {
                open_id: 2,
                url: "https://a.example/z".to_string(),
                target: "_blank".to_string(),
                noopener: true,
                noreferrer: false,
            },
        ));
        let third_id = app.active().id;
        assert!(
            !app.active().pending_no_referrer,
            "noopener alone sets no flag"
        );
        let (tx3, mut rx3) = pluto_ipc::command_channel();
        let _ = app.update(Message::RendererReady(third_id, tx3));
        let mut saw_third_commit = false;
        while let Ok(cmd) = rx3.try_recv() {
            if let BrowserToRenderer::CommitNavigation { no_referrer, .. } = cmd {
                assert!(
                    !no_referrer,
                    "noopener alone must not suppress the Referer"
                );
                saw_third_commit = true;
            }
        }
        assert!(saw_third_commit, "noopener tab still navigates");
        // `_self` with `noreferrer`: the flag is set on the
        // opener tab itself and consumed by its next commit.
        let opener_idx = app
            .tabs
            .iter()
            .position(|t| t.id == opener_id)
            .expect("opener tab exists");
        let _ = app.update(Message::RendererEvent(
            opener_id,
            RendererToBrowser::WindowOpen {
                open_id: 3,
                url: "https://a.example/self".to_string(),
                target: "_self".to_string(),
                noopener: false,
                noreferrer: true,
            },
        ));
        assert!(
            app.tabs[opener_idx].pending_no_referrer,
            "_self noreferrer open sets the flag"
        );
        let (tx4, mut rx4) = pluto_ipc::command_channel();
        app.tabs[opener_idx].renderer_tx = Some(tx4);
        app.commit_tab(opener_idx, "https://a.example/self".to_string());
        let mut saw_self_commit = false;
        while let Ok(cmd) = rx4.try_recv() {
            if let BrowserToRenderer::CommitNavigation { no_referrer, .. } = cmd {
                assert!(
                    no_referrer,
                    "_self noreferrer navigation sends no Referer"
                );
                saw_self_commit = true;
            }
        }
        assert!(saw_self_commit, "_self navigation commits");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 124 (M10 Rec 2): in broker mode the worker's
    /// `<meta http-equiv="Content-Security-Policy">` reaches
    /// the shell as `RendererToBrowser::MetaCsp`, and the shell
    /// extends the broker's policy container with it — so the
    /// broker's fetch gate applies the meta policy to
    /// subresources. A worker-recorded violation likewise
    /// reaches the shell as `RendererToBrowser::CspViolation`
    /// and lands in the broker's scheduler, where the normal
    /// drain picks it up.
    #[test]
    fn record124_shell_meta_csp_and_violation_reach_broker() {
        let (dir, home, mut app) = test_shell("record124-meta-csp-shell");
        let tab_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::MetaCsp {
                policy: "script-src 'none'".to_string(),
                report_only: false,
            },
        ));
        // The broker's gate now refuses scripts for any origin.
        let origin = pluto_ipc::Origin::from_url("https://example.com/");
        let allowed = app
            .broker
            .loader()
            .csp_policies()
            .lock()
            .unwrap()
            .check("script-src", "https://example.com/x.js", &origin);
        assert!(!allowed, "meta CSP must reach the broker's gate");
        // A worker-recorded violation lands in the broker's
        // scheduler.
        let report = pluto_ipc::CspViolationReport {
            document_url: "https://example.com/".to_string(),
            blocked_url: "inline".to_string(),
            effective_directive: "script-src".to_string(),
            original_policy: "script-src 'none'".to_string(),
            report_only: false,
            source_file: None,
            line_number: None,
        };
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::CspViolation { report },
        ));
        let drained = app.broker.drain_csp_violations();
        assert_eq!(drained.len(), 1, "one violation drains from the broker");
        assert_eq!(drained[0].0, tab_id, "violation is tagged with its tab");
        assert_eq!(drained[0].1.effective_directive, "script-src");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn star_opens_dialog_prefilled_for_new_page() {
        let (dir, home, mut app) = test_shell("star-new");
        let _ = app.update(Message::ToggleBookmark);
        let dialog = app
            .bookmark_dialog
            .as_ref()
            .expect("star opens the dialog");
        assert_eq!(dialog.url, app.active().active_url);
        assert_eq!(dialog.name, "Example Domain");
        assert!(!dialog.editing);
        assert!(!app.menu_open);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn dialog_save_adds_bookmark_and_cancel_leaves_store_untouched() {
        let (dir, home, mut app) = test_shell("save-cancel");
        let url = app.active().active_url.clone();
        // Save path: rename in the dialog, then save.
        let _ = app.update(Message::ToggleBookmark);
        let _ = app.update(Message::BookmarkDialogNameChanged(
            "My Example".to_string(),
        ));
        let _ = app.update(Message::BookmarkDialogSave);
        assert!(app.bookmark_dialog.is_none());
        assert!(app.bookmarks.is_bookmarked(&url));
        assert_eq!(app.bookmarks.bookmarks()[0].title, "My Example");
        // Cancel path: the page is bookmarked now, so the dialog
        // opens in editing mode prefilled with the stored title;
        // renaming then cancelling keeps the stored title.
        let _ = app.update(Message::ToggleBookmark);
        assert!(app.bookmark_dialog.as_ref().unwrap().editing);
        assert_eq!(
            app.bookmark_dialog.as_ref().unwrap().name,
            "My Example"
        );
        let _ = app.update(Message::BookmarkDialogNameChanged(
            "Renamed".to_string(),
        ));
        let _ = app.update(Message::BookmarkDialogCancel);
        assert!(app.bookmark_dialog.is_none());
        assert_eq!(app.bookmarks.bookmarks()[0].title, "My Example");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn dialog_remove_deletes_bookmark() {
        let (dir, home, mut app) = test_shell("remove");
        let url = app.active().active_url.clone();
        let _ = app.update(Message::ToggleBookmark);
        let _ = app.update(Message::BookmarkDialogSave);
        assert!(app.bookmarks.is_bookmarked(&url));
        let _ = app.update(Message::ToggleBookmark);
        assert!(app.bookmark_dialog.as_ref().unwrap().editing);
        let _ = app.update(Message::BookmarkDialogRemove);
        assert!(app.bookmark_dialog.is_none());
        assert!(!app.bookmarks.is_bookmarked(&url));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn dialog_custom_favicon_pick_is_saved_and_cached() {
        let (dir, home, mut app) = test_shell("favicon-pick");
        let url = app.active().active_url.clone();
        let bytes = vec![1u8, 2, 3, 4];
        let decoded = pluto_paint::DecodedImage {
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
        };
        let _ = app.update(Message::ToggleBookmark);
        let _ = app.update(Message::BookmarkDialogFaviconPicked(Some(Ok((
            bytes.clone(),
            decoded.clone(),
        )))));
        assert!(app
            .bookmark_dialog
            .as_ref()
            .unwrap()
            .custom_favicon
            .is_some());
        let _ = app.update(Message::BookmarkDialogSave);
        let bookmarks = app.bookmarks.bookmarks();
        let bookmark = bookmarks.first().expect("one bookmark saved");
        assert!(bookmark.favicon.is_some());
        assert_eq!(app.bookmark_favicons.get(&url), Some(&decoded));
        // The bytes round-trip through the profile file.
        assert_eq!(load_bookmark_favicon(&url).as_deref(), Some(&bytes[..]));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn dialog_favicon_pick_failure_shows_error_and_keeps_dialog() {
        let (dir, home, mut app) = test_shell("favicon-error");
        let _ = app.update(Message::ToggleBookmark);
        let _ = app.update(Message::BookmarkDialogFaviconPicked(Some(Err(
            "image decode failed: unsupported format".to_string(),
        ))));
        let dialog = app.bookmark_dialog.as_ref().expect("dialog stays open");
        assert!(dialog.error.is_some());
        assert!(dialog.custom_favicon.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn bookmarks_bar_builds_with_an_empty_store() {
        let (dir, home, app) = test_shell("bar-empty");
        // The bar is always present now (an Element, not an
        // Option): building it with no bookmarks must not panic.
        // The return type is the guarantee — there is no None
        // branch left to take.
        let _ = app.bookmarks_bar();
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn menu_overlay_leaves_shell_geometry_untouched() {
        let (dir, home, mut app) = test_shell("menu-geometry");
        let viewport_before = app.viewport;
        let tabs_before = app.tabs.len();
        // The whole shell renders with the menu closed (base
        // layer only)...
        let _ = app.view();
        let _ = app.update(Message::ToggleMenu);
        assert!(app.menu_open);
        // ...and with it open (base layer + overlay layer): the
        // overlay never feeds back into the base layout, so the
        // geometry inputs are unchanged.
        assert_eq!(app.viewport, viewport_before);
        assert_eq!(app.tabs.len(), tabs_before);
        let _ = app.view();
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn parse_tags_splits_trims_and_dedupes() {
        assert_eq!(
            parse_tags("rust, news , ,rust,docs "),
            vec!["rust".to_string(), "news".to_string(), "docs".to_string()]
        );
        assert!(parse_tags("").is_empty());
        assert!(parse_tags(" , , ").is_empty());
        assert_eq!(parse_tags("solo"), vec!["solo".to_string()]);
    }

    #[test]
    fn toggle_tag_in_text_adds_and_removes() {
        assert_eq!(toggle_tag_in_text("", "rust"), "rust");
        assert_eq!(toggle_tag_in_text("rust, news", "docs"), "rust, news, docs");
        assert_eq!(toggle_tag_in_text("rust, news", "rust"), "news");
        assert_eq!(toggle_tag_in_text("rust", "rust"), "");
    }

    #[test]
    fn prefs_default_visible_and_round_trip() {
        let (dir, home, _app) = test_shell("prefs-default");
        // test_shell seeds an installed profile; defaults proper:
        assert_eq!(ShellPrefs::default().homepage, NEW_TAB_URL);
        assert!(!ShellPrefs::default().welcome_seen);
        assert_eq!(load_shell_prefs().homepage, "https://example.org");
        assert!(ShellPrefs::default().show_bookmarks_bar);
        save_shell_prefs(&mut ShellPrefs {
            show_bookmarks_bar: false,
            ..ShellPrefs::default()
        });
        assert!(!load_shell_prefs().show_bookmarks_bar);
        save_shell_prefs(&mut ShellPrefs {
            show_bookmarks_bar: true,
            ..ShellPrefs::default()
        });
        assert!(load_shell_prefs().show_bookmarks_bar);
        // A corrupt file falls back to the default, not an error.
        std::fs::write(
            shell_prefs_file().expect("temp HOME has a profile dir"),
            "{not json",
        )
        .unwrap();
        assert!(load_shell_prefs().show_bookmarks_bar);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn interleaved_shell_prefs_merge_on_save() {
        // Record 173: two windows load the same snapshot;
        // each changes a different field and saves. The
        // second save must merge per field over the first,
        // not erase it with its stale snapshot — and a
        // clean save writes nothing.
        let (dir, home, _app) = test_shell("prefs-interleaved");
        let mut a = load_shell_prefs();
        let mut b = load_shell_prefs();
        a.show_bookmarks_bar = false;
        save_shell_prefs(&mut a);
        b.reverse_scrolling = true;
        save_shell_prefs(&mut b);
        let mut stale = load_shell_prefs();
        save_shell_prefs(&mut stale);
        let loaded = load_shell_prefs();
        assert!(!loaded.show_bookmarks_bar);
        assert!(loaded.reverse_scrolling);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_opens_from_menu_and_closes() {
        // Stage 17 (M9 stages 1–2): the DevTools panel opens
        // from the hamburger menu (like the Settings page)
        // and closes from its Close button — the panel follows
        // the active tab, and the tabs keep their console lines
        // while it is closed.
        let (dir, home, mut app) = test_shell("devtools-open");
        assert!(app.devtools_panel.is_none());
        let _ = app.update(Message::ToggleMenu);
        assert!(app.menu_open);
        let _ = app.update(Message::ShowDevTools);
        assert!(!app.menu_open);
        assert!(app.devtools_panel.is_some());
        let _ = app.update(Message::CloseDevTools);
        assert!(app.devtools_panel.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn canvas_toggle_from_menu_hides_strip_and_esc_closes() {
        // Record 144 (M10 Rec 8, first slice): the hamburger
        // menu's "Canvas" entry opens the canvas view, the
        // header tab strip hides while it is open (the canvas
        // is the tab view), and Escape closes it again — the
        // active tab is unchanged throughout. The view builds
        // with the canvas open (the empty state, no nodes yet).
        let (dir, home, mut app) = test_shell("canvas-toggle");
        assert!(!app.canvas_open);
        assert!(!app.header_center().is_empty());
        let _ = app.update(Message::ToggleMenu);
        assert!(app.menu_open);
        let _ = app.update(Message::ToggleCanvas);
        assert!(!app.menu_open);
        assert!(app.canvas_open);
        assert!(app.header_center().is_empty());
        let _ = app.view();
        let _ = app.update(Message::KeyEvent {
            key: "Escape".to_string(),
            code: "Escape".to_string(),
            pressed: true,
            repeat: false,
            modifiers: pluto_ipc::Modifiers::default(),
        });
        assert!(!app.canvas_open);
        assert!(!app.header_center().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn canvas_terminal_commands_open_and_close() {
        // Record 144 (M10 Rec 8): `canvas open` / `canvas
        // close` run the same open/close the menu and Escape
        // run — the commands wrap the existing shell methods,
        // like every other terminal command.
        let (dir, home, mut app) = test_shell("canvas-terminal");
        let opened = app.execute_cli_command(pluto_cli_core::CliCommand::Canvas {
            action: pluto_cli_core::CanvasAction::Open,
        });
        assert!(opened.ok);
        assert_eq!(opened.output, "canvas open");
        assert!(app.canvas_open);
        let closed = app.execute_cli_command(pluto_cli_core::CliCommand::Canvas {
            action: pluto_cli_core::CanvasAction::Close,
        });
        assert!(closed.ok);
        assert_eq!(closed.output, "canvas closed");
        assert!(!app.canvas_open);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_console_lines_route_to_the_tab_and_cap() {
        // Stage 17 (M9 stages 1–2): a `ConsoleLines` drain
        // reaches the shell-side buffer of the tab it belongs
        // to, and the buffer caps at 1,000 lines with the oldest
        // evicted — a page logging in a loop cannot grow it
        // without bound.
        let (dir, home, mut app) = test_shell("devtools-cap");
        let tab_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::ConsoleLines {
                lines: vec![
                    ("log".to_string(), "first".to_string()),
                    ("warn".to_string(), "second".to_string()),
                ],
            },
        ));
        assert_eq!(
            app.active().console_lines,
            vec![
                ("log".to_string(), "first".to_string()),
                ("warn".to_string(), "second".to_string()),
            ]
        );
        let flood: Vec<(String, String)> = (0..CONSOLE_LINES_CAP + 5)
            .map(|i| ("log".to_string(), format!("line {i}")))
            .collect();
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::ConsoleLines { lines: flood },
        ));
        assert_eq!(app.active().console_lines.len(), CONSOLE_LINES_CAP);
        assert_eq!(
            app.active().console_lines.first().unwrap().1,
            "line 5".to_string(),
            "the oldest lines are evicted first"
        );
        assert_eq!(
            app.active().console_lines.last().unwrap().1,
            format!("line {}", CONSOLE_LINES_CAP + 4)
        );
        // An event for a closed tab is ignored, not a panic.
        let _ = app.update(Message::RendererEvent(
            tab_id + 1000,
            RendererToBrowser::ConsoleLines {
                lines: vec![("log".to_string(), "ghost".to_string())],
            },
        ));
        assert_eq!(app.active().console_lines.len(), CONSOLE_LINES_CAP);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn cursor_changed_stores_kind_and_commit_resets_it() {
        // Stage 25: a `CursorChanged` from the worker lands on
        // the tab (the viewport mirrors it on the next `view()`),
        // and a `DidCommit` resets it — a new document has no
        // hover yet, so a stale hand must not survive a
        // navigation.
        let (dir, home, mut app) = test_shell("cursor-changed");
        let tab_id = app.active().id;
        assert_eq!(app.active().cursor_kind, pluto_ipc::CursorKind::Default);
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::CursorChanged {
                kind: pluto_ipc::CursorKind::Pointer,
            },
        ));
        assert_eq!(app.active().cursor_kind, pluto_ipc::CursorKind::Pointer);
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DidCommit {
                url: "http://example.com/".to_string(),
                status: "200 OK".to_string(),
                replace: false,
                epoch: 1,
                meta_refresh: None,
            },
        ));
        assert_eq!(app.active().cursor_kind, pluto_ipc::CursorKind::Default);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record100_meta_refresh_fires_only_for_the_current_epoch() {
        // Record 100: a `DidCommit` carrying a meta refresh sets
        // the tab's navigation epoch; the delayed `MetaRefresh`
        // fires only while the tab is still on that epoch — a
        // refresh from the page before the last navigation is
        // dropped, and one for a closed tab is ignored.
        let (dir, home, mut app) = test_shell("meta-refresh-epoch");
        let tab_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DidCommit {
                url: "http://example.com/".to_string(),
                status: "200 OK".to_string(),
                replace: false,
                epoch: 1,
                meta_refresh: Some((0, "http://example.com/next".to_string())),
            },
        ));
        assert_eq!(app.active().nav_epoch, 1);
        assert_eq!(app.active().active_url, "http://example.com/");
        // Stale epoch: the tab stays put.
        let _ = app.update(Message::MetaRefresh {
            tab_id,
            url: "http://example.com/stale".to_string(),
            epoch: 0,
        });
        assert_eq!(app.active().active_url, "http://example.com/");
        // Closed tab: ignored, not a panic.
        let _ = app.update(Message::MetaRefresh {
            tab_id: tab_id + 1000,
            url: "http://example.com/ghost".to_string(),
            epoch: 1,
        });
        assert_eq!(app.active().active_url, "http://example.com/");
        // Current epoch: navigates.
        let _ = app.update(Message::MetaRefresh {
            tab_id,
            url: "http://example.com/next".to_string(),
            epoch: 1,
        });
        assert_eq!(app.active().active_url, "http://example.com/next");
        assert!(app.active().status.starts_with("Loading "));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Local server for the CSP console test (M10 Rec 1):
    /// `/csp-doc` answers with a policy forbidding every image;
    /// every other path answers the plain hello.
    async fn csp_local_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
                    let response = if path == "/csp-doc" {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Security-Policy: img-src 'none'\r\nContent-Length: 3\r\nConnection: close\r\n\r\ndoc"
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
                    };
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        format!("http://127.0.0.1:{}/", addr.port())
    }

    #[tokio::test]
    async fn csp_violation_surfaces_in_tab_console() {
        // M10 Rec 1: a CSP refusal on the shared loader drains
        // into the tab's console on the next renderer event —
        // the developer sees `CSP: Refused to load …` in the
        // DevTools console, at error level, with the directive
        // named. The fetch runs through the shell's own broker
        // (the production path), not a seeded sink.
        let (dir, home, mut app) = test_shell("csp-console");
        let tab_id = app.active().id;
        let base = csp_local_server().await;
        // Document with `img-src 'none'`.
        let doc =
            pluto_ipc::ResourceRequest::navigate(1, tab_id, 0, &format!("{base}csp-doc"));
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let serve = app.broker.serve(doc, tx);
        let drain = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if matches!(
                    event,
                    pluto_ipc::ResourceEvent::Done { .. }
                        | pluto_ipc::ResourceEvent::Error { .. }
                        | pluto_ipc::ResourceEvent::Cancelled { .. }
                ) {
                    break;
                }
            }
        });
        serve.await;
        let _ = drain.await;
        // The image fetch is refused by the policy (a classic
        // subresource: NoCors, like the real renderer sends).
        let mut img =
            pluto_ipc::ResourceRequest::navigate(2, tab_id, 0, &format!("{base}ok"));
        img.destination = Destination::Image;
        img.mode = pluto_ipc::RequestMode::NoCors;
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let serve = app.broker.serve(img, tx);
        let drain = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if matches!(
                    event,
                    pluto_ipc::ResourceEvent::Done { .. }
                        | pluto_ipc::ResourceEvent::Error { .. }
                        | pluto_ipc::ResourceEvent::Cancelled { .. }
                ) {
                    break;
                }
            }
        });
        serve.await;
        let _ = drain.await;
        // Any renderer event triggers the drain — a console
        // drain with no lines is the cheapest probe.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::ConsoleLines { lines: vec![] },
        ));
        let lines = &app.active().console_lines;
        assert_eq!(
            lines.len(),
            1,
            "the violation lands as one console line: {lines:?}"
        );
        assert_eq!(lines[0].0, "error");
        assert!(
            lines[0].1.contains("img-src"),
            "the line names the directive: {}",
            lines[0].1
        );
        // A second event drains nothing new.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::ConsoleLines { lines: vec![] },
        ));
        assert_eq!(app.active().console_lines.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_repl_submit_echoes_and_clears() {
        // Stage 17 (M9 stages 1–2): submitting the REPL echoes
        // `> source` into the active tab's console lines and
        // clears the input (the worker is not running in the
        // test shell, so `send_command` is a no-op — the echo
        // and the `DevToolsEvalResult` arm are the shell-side
        // halves, tested separately). An empty submit is a
        // no-op, and the result line lands under the echo.
        let (dir, home, mut app) = test_shell("devtools-repl");
        let tab_id = app.active().id;
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsInputChanged("1 + 2".to_string()));
        let _ = app.update(Message::DevToolsSubmit);
        assert_eq!(
            app.devtools_panel
                .as_ref()
                .expect("panel stays open")
                .repl_input,
            ""
        );
        assert_eq!(
            app.active().console_lines,
            vec![(String::new(), "> 1 + 2".to_string())]
        );
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsEvalResult {
                result: "3".to_string(),
            },
        ));
        assert_eq!(
            app.active().console_lines,
            vec![
                (String::new(), "> 1 + 2".to_string()),
                (String::new(), "3".to_string()),
            ]
        );
        let _ = app.update(Message::DevToolsInputChanged("   ".to_string()));
        let _ = app.update(Message::DevToolsSubmit);
        assert_eq!(app.active().console_lines.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_inspector_stale_epoch_answers_dropped_and_newer_adopted() {
        // Stage 18 (M9 stage 3): the epoch rule — an inspector
        // answer older than the latest known epoch is dropped
        // outright, and a newer one is adopted (the worker
        // bumps its epoch on worker-side navigations, so the
        // shell learns the new epoch from the answer). The
        // worker is not running in the test shell, so the
        // answers are fed in by hand.
        let (dir, home, mut app) = test_shell("devtools-epoch");
        let tab_id = app.active().id;
        let _ = app.update(Message::ShowDevTools);
        assert_eq!(app.active().inspector_epoch, 0);
        let html = pluto_ipc::DevToolsNodeSummary {
            id: 7,
            tag: "html".to_string(),
            text: None,
            has_children: true,
        };
        // Epoch 5 is newer than 0: adopted, and the answer lands.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 5,
                node: None,
                children: vec![html.clone()],
            },
        ));
        assert_eq!(app.active().inspector_epoch, 5);
        assert_eq!(app.active().inspector_children.get(&None).unwrap().len(), 1);
        // Epoch 3 is stale: dropped, the cache is untouched.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 3,
                node: None,
                children: Vec::new(),
            },
        ));
        assert_eq!(app.active().inspector_epoch, 5);
        assert_eq!(app.active().inspector_children.get(&None).unwrap().len(), 1);
        // A keyed answer at the current epoch lands; a stale
        // keyed answer never creates an entry.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 5,
                node: Some(7),
                children: Vec::new(),
            },
        ));
        assert!(app.active().inspector_children.contains_key(&Some(7)));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 4,
                node: Some(8),
                children: vec![html],
            },
        ));
        assert!(!app.active().inspector_children.contains_key(&Some(8)));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_inspector_node_details_and_gone() {
        // Stage 18 (M9 stage 3): the selected node's details
        // land from `DevToolsNode` — tag, attributes, computed
        // style, box — while an answer for a different node, or
        // a stale epoch, is dropped. An empty tag means the
        // node is gone from the document: the panel shows that
        // instead of trusting a dead id.
        let (dir, home, mut app) = test_shell("devtools-node");
        let tab_id = app.active().id;
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsSelectNode(7));
        assert_eq!(app.active().inspector_selected, Some(7));
        assert!(app.active().inspector_details.is_none());
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsNode {
                epoch: 0,
                node: 7,
                tag: "div".to_string(),
                attrs: vec![("id".to_string(), "a".to_string())],
                computed: vec![("display".to_string(), "block".to_string())],
                geometry: Some(Box::new(pluto_ipc::DevToolsBox {
                    x: 0.0,
                    y: 0.0,
                    width: 200.0,
                    height: 100.0,
                    margin: ["0px".into(), "0px".into(), "0px".into(), "0px".into()],
                    padding: ["0px".into(), "0px".into(), "0px".into(), "0px".into()],
                })),
                matched: vec![pluto_ipc::DevToolsMatchedRule {
                    selector: "div".to_string(),
                    origin: pluto_ipc::DevToolsRuleOrigin::Author,
                    source_order: 3,
                    declarations: vec![
                        pluto_ipc::DevToolsMatchedDecl {
                            property: "display".to_string(),
                            value: "block".to_string(),
                            important: false,
                            winning: true,
                        },
                        pluto_ipc::DevToolsMatchedDecl {
                            property: "color".to_string(),
                            value: "#ff0000".to_string(),
                            important: false,
                            winning: false,
                        },
                    ],
                }],
            },
        ));
        let details = app.active().inspector_details.as_ref().expect("details land");
        assert_eq!(details.tag, "div");
        assert_eq!(details.attrs, vec![("id".to_string(), "a".to_string())]);
        assert_eq!(
            details.computed,
            vec![("display".to_string(), "block".to_string())]
        );
        assert_eq!(details.geometry.as_ref().unwrap().width, 200.0);
        assert!(!app.active().inspector_gone);
        // Stage 19 (M9 stage 4): the matched rules land with
        // the details — selector, origin, and the winner per
        // property.
        assert_eq!(details.matched.len(), 1);
        assert_eq!(details.matched[0].selector, "div");
        assert_eq!(
            details.matched[0].origin,
            pluto_ipc::DevToolsRuleOrigin::Author
        );
        assert!(details.matched[0].declarations[0].winning);
        assert!(!details.matched[0].declarations[1].winning);
        // A draft is stashed against (rule index, property)
        // and cleared by the next fresh answer — a stale
        // index must never apply to a different rule.
        let _ = app.update(Message::DevToolsStyleDraftChanged(
            0,
            "display".to_string(),
            "inline".to_string(),
        ));
        assert_eq!(
            app.active()
                .devtools_style_drafts
                .get(&(0, "display".to_string()))
                .map(|d| d.as_str()),
            Some("inline")
        );
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsNode {
                epoch: 0,
                node: 7,
                tag: "div".to_string(),
                attrs: vec![("id".to_string(), "a".to_string())],
                computed: vec![("display".to_string(), "inline".to_string())],
                geometry: None,
                matched: vec![pluto_ipc::DevToolsMatchedRule {
                    selector: "div".to_string(),
                    origin: pluto_ipc::DevToolsRuleOrigin::DevTools,
                    source_order: u32::MAX,
                    declarations: vec![pluto_ipc::DevToolsMatchedDecl {
                        property: "display".to_string(),
                        value: "inline".to_string(),
                        important: false,
                        winning: true,
                    }],
                }],
            },
        ));
        assert!(app.active().devtools_style_drafts.is_empty());
        assert_eq!(
            app.active()
                .inspector_details
                .as_ref()
                .unwrap()
                .matched[0]
                .origin,
            pluto_ipc::DevToolsRuleOrigin::DevTools
        );
        // A submit with no draft is a no-op, and a remove with
        // no worker behind the tab is a no-op — neither panics.
        let _ = app.update(Message::DevToolsStyleValueSubmit(
            0,
            "display".to_string(),
        ));
        let _ = app.update(Message::DevToolsStyleOverrideRemove(
            "display".to_string(),
        ));
        // An answer for a node that is no longer selected is
        // dropped — the details stay the div's.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsNode {
                epoch: 0,
                node: 8,
                tag: "span".to_string(),
                attrs: Vec::new(),
                computed: Vec::new(),
                geometry: None,
                matched: vec![],
            },
        ));
        assert_eq!(app.active().inspector_details.as_ref().unwrap().tag, "div");
        // A stale epoch is dropped too: first adopt epoch 5,
        // then answer at 3.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 5,
                node: None,
                children: Vec::new(),
            },
        ));
        assert_eq!(app.active().inspector_epoch, 5);
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsNode {
                epoch: 3,
                node: 7,
                tag: "p".to_string(),
                attrs: Vec::new(),
                computed: Vec::new(),
                geometry: None,
                matched: vec![],
            },
        ));
        assert_eq!(app.active().inspector_details.as_ref().unwrap().tag, "div");
        // An empty tag at the current epoch: the node is gone.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsNode {
                epoch: 5,
                node: 7,
                tag: String::new(),
                attrs: Vec::new(),
                computed: Vec::new(),
                geometry: None,
                matched: vec![],
            },
        ));
        assert!(app.active().inspector_details.is_none());
        assert!(app.active().inspector_gone);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_inspector_picked_selects_node_and_miss_selects_nothing() {
        // Stage 18 (M9 stage 3): the pick mode's answer — a hit
        // selects the node (the worker is not running in the
        // test shell, so the details + highlight sends are
        // no-ops; the selection is the shell-side half), a miss
        // selects nothing, and a stale epoch is dropped.
        let (dir, home, mut app) = test_shell("devtools-picked");
        let tab_id = app.active().id;
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsPicked {
                epoch: 0,
                node: Some(9),
            },
        ));
        assert_eq!(app.active().inspector_selected, Some(9));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsPicked {
                epoch: 0,
                node: None,
            },
        ));
        assert_eq!(app.active().inspector_selected, Some(9));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 5,
                node: None,
                children: Vec::new(),
            },
        ));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsPicked {
                epoch: 3,
                node: Some(10),
            },
        ));
        assert_eq!(app.active().inspector_selected, Some(9));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_inspector_pick_mode_intercepts_pointer_down() {
        // Stage 18 (M9 stage 3): while pick mode is on, the
        // next primary `PointerDown` on the web view is
        // intercepted — it is NOT forwarded to the page (the
        // `buttons_held` mask stays clear, which is exactly
        // what forwarding would set), and pick mode switches
        // off. A non-primary button, or pick mode in the
        // Console view, forwards as usual.
        let (dir, home, mut app) = test_shell("devtools-pick");
        let _ = app.update(Message::ShowDevTools);
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().view,
            DevToolsView::Elements
        );
        let _ = app.update(Message::DevToolsTogglePick);
        assert!(app.devtools_panel.as_ref().unwrap().pick_mode);
        let _ = app.update(Message::PointerDown {
            x: 10.0,
            y: 20.0,
            button: 0,
        });
        assert!(!app.devtools_panel.as_ref().unwrap().pick_mode);
        assert_eq!(app.buttons_held, 0, "the click was not forwarded");
        // A non-primary button does not intercept.
        let _ = app.update(Message::DevToolsTogglePick);
        let _ = app.update(Message::PointerDown {
            x: 10.0,
            y: 20.0,
            button: 1,
        });
        assert!(app.devtools_panel.as_ref().unwrap().pick_mode);
        assert_eq!(app.buttons_held, 1 << 1);
        let _ = app.update(Message::PointerUp {
            x: 10.0,
            y: 20.0,
            button: 1,
        });
        // In the Console view, pick mode does not intercept.
        let _ = app.update(Message::DevToolsView(DevToolsView::Console));
        let _ = app.update(Message::PointerDown {
            x: 10.0,
            y: 20.0,
            button: 0,
        });
        assert!(app.devtools_panel.as_ref().unwrap().pick_mode);
        assert_eq!(app.buttons_held, 1);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_inspector_commit_and_load_failed_clear_tree() {
        // Stage 18 (M9 stage 3): a commit — and a failed load,
        // which still lands a new document (the error page) —
        // clears the inspector's tree cache, expanded set,
        // selection, details, and gone flag. The epoch is NOT
        // cleared: it is the latest known epoch.
        let (dir, home, mut app) = test_shell("devtools-clear");
        let tab_id = app.active().id;
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 2,
                node: None,
                children: vec![pluto_ipc::DevToolsNodeSummary {
                    id: 7,
                    tag: "html".to_string(),
                    text: None,
                    has_children: true,
                }],
            },
        ));
        let _ = app.update(Message::DevToolsToggleNode(7));
        let _ = app.update(Message::DevToolsSelectNode(7));
        assert!(!app.active().inspector_children.is_empty());
        assert!(!app.active().inspector_expanded.is_empty());
        assert_eq!(app.active().inspector_selected, Some(7));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DidCommit {
                url: "https://example.com/".to_string(),
                status: "OK".to_string(),
                replace: false,
                epoch: 1,
                meta_refresh: None,
            },
        ));
        assert!(app.active().inspector_children.is_empty());
        assert!(app.active().inspector_expanded.is_empty());
        assert!(app.active().inspector_selected.is_none());
        assert!(app.active().inspector_details.is_none());
        assert!(!app.active().inspector_gone);
        assert_eq!(app.active().inspector_epoch, 2, "the epoch survives");
        // Re-seed, then a failed load clears it the same way.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 2,
                node: None,
                children: vec![pluto_ipc::DevToolsNodeSummary {
                    id: 7,
                    tag: "html".to_string(),
                    text: None,
                    has_children: true,
                }],
            },
        ));
        let _ = app.update(Message::DevToolsSelectNode(7));
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::LoadFailed {
                reason: "dns".to_string(),
                url: "https://example.com/".to_string(),
                epoch: 2,
            },
        ));
        assert!(app.active().inspector_children.is_empty());
        assert!(app.active().inspector_selected.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record92_title_follows_navigation_not_previous_page() {
        // Record 92 item 5: after navigating Google -> Facebook,
        // the tab title must follow the current page. Drive the
        // realistic shell sequence: Google commits and titles,
        // then a load-time tick emits an EMPTY title for the new
        // epoch (the worker's epoch gate reads empty while the
        // old document is still installed), then Facebook commits
        // and titles. The empty title must not poison the epoch
        // (the DidCommit clobber must not be skipped by it, and
        // the real title must land), and a late title from the
        // previous navigation must be dropped.
        let (dir, home, mut app) = test_shell("title-follows-nav");
        let tab_id = app.active().id;
        let commit = |url: &str, epoch: u64| {
            Message::RendererEvent(
                tab_id,
                RendererToBrowser::DidCommit {
                    url: url.to_string(),
                    status: format!("Loaded {url}"),
                    replace: false,
                    epoch,
                    meta_refresh: None,
                },
            )
        };
        let title = |title: &str, epoch: u64| {
            Message::RendererEvent(
                tab_id,
                RendererToBrowser::TitleChanged {
                    title: title.to_string(),
                    epoch,
                },
            )
        };
        let _ = app.update(commit("https://www.google.com/", 1));
        let _ = app.update(title("Google", 1));
        assert_eq!(app.active().title, "Google");
        // Load-time tick during the Facebook fetch: empty title
        // for epoch 2 (accepted — epoch 2 is not older than the
        // current navigation), then the Facebook commit.
        let _ = app.update(title("", 2));
        assert_eq!(app.active().title, "");
        let _ = app.update(commit("https://www.facebook.com/", 2));
        // No clobber to the URL: title_epoch already equals 2
        // (the empty title arrived for it) — the title stays
        // empty until the real title lands, it must not stay
        // "Google" and must not become the URL.
        assert_eq!(app.active().title, "");
        let _ = app.update(title("Facebook", 2));
        assert_eq!(app.active().title, "Facebook");
        // Rapid second navigation: Wikipedia commits, then the
        // Facebook title arrives LATE — stale (epoch 2 < 3),
        // dropped; the Wikipedia title wins.
        let _ = app.update(commit("https://www.wikipedia.org/", 3));
        let _ = app.update(title("Facebook", 2));
        assert_eq!(
            app.active().title,
            "https://www.wikipedia.org/",
            "late Facebook title is dropped; the commit clobber stands until Wikipedia titles"
        );
        let _ = app.update(title("Wikipedia", 3));
        assert_eq!(app.active().title, "Wikipedia");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 94 item 1 — end-to-end reproduction attempt for
    /// the on-box stale title: a REAL worker attached to the
    /// test shell's tab, driven through the REAL typed path
    /// (`Message::Navigate` after setting `url_input`, exactly
    /// what the address bar does on Enter), then Reload.
    /// Google first, then Facebook, then Reload on Facebook.
    /// The worker-level probes pass and the synthetic shell
    /// probe above passes — this is the wiring between them.
    /// Diagnostic probe (kept, not ignored): it LOGS the full
    /// event sequence, so a failure names the exact event that
    /// clobbers the title.
    #[test]
    fn record94_typed_navigation_title_end_to_end() {
        let (dir, home, mut app) = test_shell("record94-typed-nav");
        let tab_id = app.active().id;
        let google = "<!doctype html><html><head><title>Google</title></head><body><p>google</p></body></html>";
        let facebook = "<!doctype html><html><head><title>Facebook</title></head><body><p>facebook</p></body></html>";
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        rt.block_on(async {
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
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(record94_serve_routes(listener, routes));
            let (cmd_tx, cmd_rx) = pluto_ipc::command_channel();
            let shutdown_tx = cmd_tx.clone();
            let (event_tx, mut event_rx) =
                cosmic::iced::futures::channel::mpsc::channel(100);
            let handle = tokio::spawn(crate::renderer::run_worker(
                tab_id, cmd_rx, event_tx,
            ));
            app.active_mut().renderer_tx = Some(cmd_tx);
            // Phase 1: type the Google URL, Enter.
            app.active_mut().url_input =
                format!("http://127.0.0.1:{}/", addr.port());
            let _ = app.update(Message::Navigate);
            assert!(
                record94_pump_until_title(&mut app, &mut event_rx, "Google", 15).await,
                "Google title never lands; final title={:?} nav_epoch={} title_epoch={}",
                app.active().title,
                app.active().nav_epoch,
                app.active().title_epoch
            );
            // Phase 2: type the Facebook URL, Enter. This is
            // Joel's exact on-box sequence — the title must
            // follow to "Facebook".
            app.active_mut().url_input =
                format!("http://127.0.0.1:{}/fb", addr.port());
            let _ = app.update(Message::Navigate);
            assert!(
                record94_pump_until_title(&mut app, &mut event_rx, "Facebook", 15).await,
                "Facebook title never lands after typed navigation; final title={:?} nav_epoch={} title_epoch={}",
                app.active().title,
                app.active().nav_epoch,
                app.active().title_epoch
            );
            // Phase 3: Reload on Facebook — the title must stay
            // "Facebook" (Joel: Reload leaves it stuck on
            // "Google" on-box).
            let _ = app.update(Message::Reload);
            // Reload re-emits the title; wait for the commit to
            // settle, then check the title is still Facebook.
            record94_pump_until_title(&mut app, &mut event_rx, "Facebook", 10).await;
            assert_eq!(
                app.active().title,
                "Facebook",
                "title after Reload: nav_epoch={} title_epoch={}",
                app.active().nav_epoch,
                app.active().title_epoch
            );
            let _ = shutdown_tx.send(BrowserToRenderer::Shutdown);
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                handle,
            )
            .await;
        });
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 94 item 1 — the same typed navigation, but with
    /// the worker behind the BROKER-mode stack: `run_worker_
    /// transport` over a channel transport pair (the exact code
    /// the child renderer process runs, minus the process
    /// spawn), with a bridge task mirroring `run_renderer_
    /// bridge` (commands in, events out, document asks answered
    /// from the route table). The in-process probe above passes;
    /// this is the leg the on-box browser actually uses, and
    /// the one no probe had ever driven a title through.
    #[test]
    fn record94_typed_navigation_title_via_transport() {
        let (dir, home, mut app) = test_shell("record94-typed-nav-transport");
        let tab_id = app.active().id;
        let google = "<!doctype html><html><head><title>Google</title></head><body><p>google</p></body></html>";
        let facebook = "<!doctype html><html><head><title>Facebook</title></head><body><p>facebook</p></body></html>";
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        rt.block_on(async {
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
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(record94_serve_routes(listener, routes.clone()));
            let (browser_t, renderer_t) =
                pluto_ipc::transport::channel_transport_pair();
            let (cmd_tx, cmd_rx) = pluto_ipc::command_channel();
            let shutdown_tx = cmd_tx.clone();
            let (event_tx, mut event_rx) =
                cosmic::iced::futures::channel::mpsc::channel(100);
            let worker_handle = tokio::spawn(crate::renderer::run_worker_transport(
                renderer_t, tab_id,
            ));
            let bridge_handle = tokio::spawn(record94_bridge(
                browser_t, cmd_rx, event_tx, tab_id, routes,
            ));
            app.active_mut().renderer_tx = Some(cmd_tx);
            // Phase 1: type the Google URL, Enter.
            app.active_mut().url_input =
                format!("http://127.0.0.1:{}/", addr.port());
            let _ = app.update(Message::Navigate);
            assert!(
                record94_pump_until_title(&mut app, &mut event_rx, "Google", 15).await,
                "Google title never lands via transport; final title={:?} nav_epoch={} title_epoch={}",
                app.active().title,
                app.active().nav_epoch,
                app.active().title_epoch
            );
            // Phase 2: type the Facebook URL, Enter.
            app.active_mut().url_input =
                format!("http://127.0.0.1:{}/fb", addr.port());
            let _ = app.update(Message::Navigate);
            assert!(
                record94_pump_until_title(&mut app, &mut event_rx, "Facebook", 15).await,
                "Facebook title never lands via transport after typed navigation; final title={:?} nav_epoch={} title_epoch={}",
                app.active().title,
                app.active().nav_epoch,
                app.active().title_epoch
            );
            // Phase 3: Reload on Facebook.
            let _ = app.update(Message::Reload);
            record94_pump_until_title(&mut app, &mut event_rx, "Facebook", 10).await;
            assert_eq!(
                app.active().title,
                "Facebook",
                "title after Reload via transport: nav_epoch={} title_epoch={}",
                app.active().nav_epoch,
                app.active().title_epoch
            );
            let _ = shutdown_tx.send(BrowserToRenderer::Shutdown);
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                worker_handle,
            )
            .await;
            bridge_handle.abort();
        });
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Record 94 item 1 — multi-tab discrimination: two tabs,
    /// each with its own worker, Google on both, then the FIRST
    /// tab types Facebook while the second tab sits on Google.
    /// If worker events are misrouted between tabs, tab 0 keeps
    /// "Google" (or tab 1 flips to "Facebook") — the single-tab
    /// probes above all pass, so a cross-tab mix-up is the main
    /// structural difference left on-box, where Joel runs
    /// several Google tabs at once.
    #[test]
    fn record94_typed_navigation_title_two_tabs() {
        let (dir, home, mut app) = test_shell("record94-typed-nav-two-tabs");
        let tab0_id = app.active().id;
        let google = "<!doctype html><html><head><title>Google</title></head><body><p>google</p></body></html>";
        let facebook = "<!doctype html><html><head><title>Facebook</title></head><body><p>facebook</p></body></html>";
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        rt.block_on(async {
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
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(record94_serve_routes(listener, routes));
            // Worker A for tab 0.
            let (cmd_a, cmd_rx_a) = pluto_ipc::command_channel();
            let shutdown_a = cmd_a.clone();
            let (event_tx_a, mut event_rx_a) =
                cosmic::iced::futures::channel::mpsc::channel(100);
            let handle_a = tokio::spawn(crate::renderer::run_worker(
                tab0_id, cmd_rx_a, event_tx_a,
            ));
            app.active_mut().renderer_tx = Some(cmd_a);
            // Tab 0 to Google.
            app.active_mut().url_input =
                format!("http://127.0.0.1:{}/", addr.port());
            let _ = app.update(Message::Navigate);
            assert!(
                record94_pump_until_title(&mut app, &mut event_rx_a, "Google", 15).await,
                "tab 0 Google title never lands; title={:?}",
                app.active().title
            );
            // Open tab 1 (+ button) and give it its own worker.
            let _ = app.update(Message::NewTab);
            let tab1_id = app.active().id;
            let (cmd_b, cmd_rx_b) = pluto_ipc::command_channel();
            let shutdown_b = cmd_b.clone();
            let (event_tx_b, mut event_rx_b) =
                cosmic::iced::futures::channel::mpsc::channel(100);
            let handle_b = tokio::spawn(crate::renderer::run_worker(
                tab1_id, cmd_rx_b, event_tx_b,
            ));
            app.active_mut().renderer_tx = Some(cmd_b);
            app.active_mut().pending_url = None;
            // Tab 1 to Google as well.
            app.active_mut().url_input =
                format!("http://127.0.0.1:{}/", addr.port());
            let _ = app.update(Message::Navigate);
            assert!(
                record94_pump_until_title(&mut app, &mut event_rx_b, "Google", 15).await,
                "tab 1 Google title never lands; title={:?}",
                app.active().title
            );
            // Back to tab 0; type Facebook, Enter.
            let _ = app.update(Message::SelectTab(0));
            app.active_mut().url_input =
                format!("http://127.0.0.1:{}/fb", addr.port());
            let _ = app.update(Message::Navigate);
            assert!(
                record94_pump_until_title(&mut app, &mut event_rx_a, "Facebook", 15).await,
                "tab 0 Facebook title never lands with two tabs; tab0 title={:?} nav_epoch={} title_epoch={} tab1 title={:?}",
                app.tabs[0].title,
                app.tabs[0].nav_epoch,
                app.tabs[0].title_epoch,
                app.tabs[1].title
            );
            assert_eq!(
                app.tabs[1].title, "Google",
                "tab 1 must keep Google while tab 0 goes to Facebook"
            );
            let _ = shutdown_a.send(BrowserToRenderer::Shutdown);
            let _ = shutdown_b.send(BrowserToRenderer::Shutdown);
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                handle_a,
            )
            .await;
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                handle_b,
            )
            .await;
        });
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Bridge task for the record-94 transport probe: forwards
    /// shell commands to the worker transport, answers document
    /// `RequestResource` asks from the probe's route table, and
    /// forwards every other worker event to the shell's pump
    /// channel. Mirrors `run_renderer_bridge` minus the process
    /// spawn and watchdog.
    async fn record94_bridge(
        mut browser: pluto_ipc::transport::ChannelTransport,
        mut cmd_rx: pluto_ipc::CommandReceiver,
        mut event_tx: cosmic::iced::futures::channel::mpsc::Sender<pluto_engine::EngineMessage>,
        tab_id: u64,
        routes: std::sync::Arc<Vec<(String, String, Vec<u8>)>>,
    ) {
        use cosmic::iced::futures::SinkExt;
        use pluto_ipc::transport::{recv_renderer_message, Transport};
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { return; };
                    if browser.send_message(&cmd).await.is_err() {
                        return;
                    }
                }
                ev = recv_renderer_message(&mut browser) => {
                    let Ok(Some(event)) = ev else {
                        return;
                    };
                    if let RendererToBrowser::RequestResource(request) = event {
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
                        match routes.iter().find(|(p, _, _)| *p == path) {
                            Some((_, ct, body)) => {
                                let _ = browser
                                    .send_message(&BrowserToRenderer::ResourceEvent(
                                        pluto_ipc::ResourceEvent::ResponseHeaders {
                                            request_id: request.request_id,
                                            status: 200,
                                            url: request.url.clone(),
                                            headers: vec![(
                                                "content-type".to_string(),
                                                ct.clone(),
                                            )],
                                            content_length: Some(body.len() as u64),
                                        },
                                    ))
                                    .await;
                                let _ = browser
                                    .send_message(&BrowserToRenderer::ResourceEvent(
                                        pluto_ipc::ResourceEvent::BodyChunk {
                                            request_id: request.request_id,
                                            bytes: body.clone(),
                                        },
                                    ))
                                    .await;
                                let _ = browser
                                    .send_message(&BrowserToRenderer::ResourceEvent(
                                        pluto_ipc::ResourceEvent::Done {
                                            request_id: request.request_id,
                                        },
                                    ))
                                    .await;
                            }
                            None => {
                                let _ = browser
                                    .send_message(&BrowserToRenderer::ResourceEvent(
                                        pluto_ipc::ResourceEvent::Error {
                                            request_id: request.request_id,
                                            code: "not_found".to_string(),
                                            reason: "probe has no such route".to_string(),
                                        },
                                    ))
                                    .await;
                            }
                        }
                    } else if event_tx
                        .send(pluto_engine::EngineMessage::RendererEvent(tab_id, event))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
    }

    /// Pump worker events into the shell until the active tab's
    /// title equals `want`, or `secs` pass. Logs every
    /// DidCommit / TitleChanged / LoadFailed / crash so a
    /// failure names the exact event in the sequence.
    async fn record94_pump_until_title(
        app: &mut PlutoBrowser,
        event_rx: &mut cosmic::iced::futures::channel::mpsc::Receiver<pluto_engine::EngineMessage>,
        want: &str,
        secs: u64,
    ) -> bool {
        use cosmic::iced::futures::StreamExt;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            if app.active().title == want {
                return true;
            }
            let Some(engine_msg) = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                event_rx.next(),
            )
            .await
            .ok()
            .flatten()
            else {
                continue;
            };
            // Record 162: the worker speaks EngineMessage now;
            // map onto the shell Message exactly as the
            // subscription bridge does.
            let msg = match engine_msg {
                pluto_engine::EngineMessage::RendererReady(id, tx) => {
                    Message::RendererReady(id, tx)
                }
                pluto_engine::EngineMessage::RendererEvent(id, event) => {
                    Message::RendererEvent(id, event)
                }
            };
            if let Message::RendererEvent(id, ref event) = msg {
                match event {
                    RendererToBrowser::DidCommit { url, epoch, .. } => {
                        eprintln!(
                            "[probe94] DidCommit tab={id} epoch={epoch} url={url}"
                        );
                    }
                    RendererToBrowser::TitleChanged { title, epoch } => {
                        eprintln!(
                            "[probe94] TitleChanged tab={id} epoch={epoch} title={title:?}"
                        );
                    }
                    RendererToBrowser::LoadFailed {
                        url, reason, epoch, ..
                    } => {
                        eprintln!(
                            "[probe94] LoadFailed tab={id} epoch={epoch} url={url} reason={reason}"
                        );
                    }
                    RendererToBrowser::RendererCrashed { reason } => {
                        eprintln!("[probe94] RendererCrashed tab={id} reason={reason}");
                    }
                    _ => {}
                }
            }
            let _ = app.update(msg);
            if app.active().title == want {
                return true;
            }
        }
        app.active().title == want
    }

    /// Minimal localhost route server for the record-94 probe
    /// (the renderer's `serve_bytes_routes` lives in its test
    /// module and is not reachable from here).
    async fn record94_serve_routes(
        listener: tokio::net::TcpListener,
        routes: std::sync::Arc<Vec<(String, String, Vec<u8>)>>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

    #[test]
    fn load_failed_stale_epoch_is_ignored_and_current_adopts() {
        // Site-compat Round 3: `LoadFailed` carries the worker's
        // navigation epoch. A failure older than the tab's current
        // navigation is stale — a superseded navigation's late
        // failure — and must not touch the status line; the
        // current failure lands, and adopting its epoch keeps an
        // older failure stale afterwards.
        let (dir, home, mut app) = test_shell("load-failed-epoch");
        let tab_id = app.active().id;
        // No commit ever landed, so the tab's navigation epoch is
        // 0 — but a failure for epoch 2 is still the current
        // navigation's outcome (a failed fetch never commits).
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::LoadFailed {
                url: "https://example.com/".to_string(),
                reason: "dns".to_string(),
                epoch: 2,
            },
        ));
        assert_eq!(app.active().status, "Failed: dns");
        // The older failure arrives late: stale, ignored — this
        // is the adoption proof (without it, nav_epoch would
        // still be 0 and epoch 1 would land).
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::LoadFailed {
                url: "https://stale.example/".to_string(),
                reason: "timeout".to_string(),
                epoch: 1,
            },
        ));
        assert_eq!(app.active().status, "Failed: dns");
        // A newer failure still lands.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::LoadFailed {
                url: "https://example.com/".to_string(),
                reason: "reset".to_string(),
                epoch: 3,
            },
        ));
        assert_eq!(app.active().status, "Failed: reset");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_inspector_view_switch_and_toggle_node() {
        // Stage 18 (M9 stage 3): the panel opens on Elements
        // (the default view) and switches to Console and back;
        // the tree chevron expands (inserting into the expanded
        // set) and collapses (removing it, with no query).
        let (dir, home, mut app) = test_shell("devtools-view");
        let tab_id = app.active().id;
        let _ = app.update(Message::ShowDevTools);
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().view,
            DevToolsView::Elements
        );
        let _ = app.update(Message::DevToolsView(DevToolsView::Console));
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().view,
            DevToolsView::Console
        );
        let _ = app.update(Message::DevToolsView(DevToolsView::Elements));
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().view,
            DevToolsView::Elements
        );
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::DevToolsChildren {
                epoch: 0,
                node: None,
                children: vec![pluto_ipc::DevToolsNodeSummary {
                    id: 7,
                    tag: "html".to_string(),
                    text: None,
                    has_children: true,
                }],
            },
        ));
        let _ = app.update(Message::DevToolsToggleNode(7));
        assert!(app.active().inspector_expanded.contains(&7));
        let _ = app.update(Message::DevToolsToggleNode(7));
        assert!(!app.active().inspector_expanded.contains(&7));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn close_menu_dismisses_open_menu() {
        // Joel on-box 2026-12-16: clicking outside the
        // hamburger menu must dismiss it (backdrop press ->
        // CloseMenu), not only re-clicking the hamburger.
        let (dir, home, mut app) = test_shell("close-menu");
        let _ = app.update(Message::ToggleMenu);
        assert!(app.menu_open);
        let _ = app.update(Message::CloseMenu);
        assert!(!app.menu_open);
        // Idempotent when already closed.
        let _ = app.update(Message::CloseMenu);
        assert!(!app.menu_open);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn settings_opens_in_a_tab_from_menu() {
        let (dir, home, mut app) = test_shell("settings-open");
        assert_eq!(app.tabs.len(), 1);
        let _ = app.update(Message::ToggleMenu);
        assert!(app.menu_open);
        let _ = app.update(Message::ShowSettings);
        assert!(!app.menu_open);
        // A new tab, active, titled "Settings", showing
        // about:settings — with no worker behind it.
        assert_eq!(app.tabs.len(), 2);
        let tab = app.active();
        assert!(tab.is_settings());
        assert_eq!(tab.title, "Settings");
        assert_eq!(tab.active_url, SETTINGS_URL);
        assert_eq!(tab.url_input, SETTINGS_URL);
        assert!(tab.renderer_tx.is_none());
        assert!(tab.pending_url.is_none());
        let draft = tab.settings_draft.as_ref().expect("settings draft");
        assert_eq!(draft.homepage_draft, app.homepage);
        assert!(draft.homepage_error.is_none());
        // Opening again reuses the tab — no second copy.
        let _ = app.update(Message::ShowSettings);
        assert_eq!(app.tabs.len(), 2);
        assert!(app.active().is_settings());
        // The tab closes like any tab; the settings page is gone
        // with it.
        let _ = app.update(Message::CloseTab(app.active_tab));
        assert_eq!(app.tabs.len(), 1);
        assert!(!app.active().is_settings());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn settings_tab_reopens_after_close() {
        let (dir, home, mut app) = test_shell("settings-reopen");
        let _ = app.update(Message::ShowSettings);
        assert!(app.active().is_settings());
        let _ = app.update(Message::CloseTab(app.active_tab));
        assert!(!app.active().is_settings());
        // And it opens again, fresh, from the menu.
        let _ = app.update(Message::ShowSettings);
        assert_eq!(app.tabs.len(), 2);
        assert!(app.active().is_settings());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn about_settings_in_address_bar_opens_settings_tab() {
        let (dir, home, mut app) = test_shell("settings-about-url");
        assert!(!app.active().is_settings());
        app.active_mut().url_input = "about:settings".to_string();
        let _ = app.update(Message::Navigate);
        // The same tab converts — no new tab, no worker.
        assert_eq!(app.tabs.len(), 1);
        assert!(app.active().is_settings());
        assert_eq!(app.active().active_url, SETTINGS_URL);
        assert!(app.active().renderer_tx.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn settings_tab_navigating_away_converts_to_web() {
        let (dir, home, mut app) = test_shell("settings-to-web");
        let _ = app.update(Message::ShowSettings);
        assert!(app.active().is_settings());
        app.active_mut().url_input = "example.com".to_string();
        let _ = app.update(Message::Navigate);
        // The tab is a web tab now, holding the navigation until
        // its worker starts (no worker runs in tests).
        assert!(!app.active().is_settings());
        assert_eq!(app.active().active_url, "https://example.com");
        assert_eq!(
            app.active().pending_url.as_deref(),
            Some("https://example.com")
        );
        assert!(app.active().settings_draft.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn settings_tab_reload_stays_on_settings() {
        let (dir, home, mut app) = test_shell("settings-reload");
        let _ = app.update(Message::ShowSettings);
        assert!(app.active().is_settings());
        let _ = app.update(Message::Reload);
        assert!(app.active().is_settings());
        assert_eq!(app.active().active_url, SETTINGS_URL);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn settings_theme_applies_and_persists() {
        let (dir, home, mut app) = test_shell("settings-theme");
        assert_eq!(app.theme_pref, ThemePref::System);
        let _ = app.update(Message::SettingsThemeChanged(ThemePref::Dark));
        assert_eq!(app.theme_pref, ThemePref::Dark);
        assert!(app.dark_theme);
        assert_eq!(load_shell_prefs().theme, ThemePref::Dark);
        // A new shell in the same temp HOME reads it back.
        let (app2, _) = PlutoBrowser::init(Core::default(), false);
        assert_eq!(app2.theme_pref, ThemePref::Dark);
        assert!(app2.dark_theme);
        // And back to Light, then to System (which follows the OS).
        let _ = app.update(Message::SettingsThemeChanged(ThemePref::Light));
        assert!(!app.dark_theme);
        assert_eq!(load_shell_prefs().theme, ThemePref::Light);
        let _ = app.update(Message::SettingsThemeChanged(ThemePref::System));
        assert_eq!(app.theme_pref, ThemePref::System);
        assert_eq!(app.dark_theme, cosmic::theme::is_dark());
        assert_eq!(load_shell_prefs().theme, ThemePref::System);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn settings_homepage_applies_and_persists() {
        let (dir, home, mut app) = test_shell("settings-homepage");
        let _ = app.update(Message::ShowSettings);
        // A bare host gains https:// and is saved at once.
        let _ = app.update(Message::SettingsHomepageChanged(
            "example.org".to_string(),
        ));
        assert_eq!(app.homepage, "https://example.org");
        assert_eq!(load_shell_prefs().homepage, "https://example.org");
        // A new shell starts on it.
        let (app2, _) = PlutoBrowser::init(Core::default(), false);
        assert_eq!(app2.homepage, "https://example.org");
        assert_eq!(app2.active().active_url, "https://example.org");
        // A rejected scheme shows an error and saves nothing.
        let _ = app.update(Message::SettingsHomepageChanged(
            "javascript:alert(1)".to_string(),
        ));
        let draft = app
            .active()
            .settings_draft
            .as_ref()
            .expect("settings tab stays open");
        assert!(draft.homepage_error.is_some());
        assert_eq!(app.homepage, "https://example.org");
        assert_eq!(load_shell_prefs().homepage, "https://example.org");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn settings_prefs_round_trip_without_tab_placement() {
        // Record 110: the Tabs section is gone from Settings
        // (the header strip is the only tab UI) — prefs still
        // round-trip, and a prefs file that still carries a
        // tab_placement key loads fine (the key is ignored).
        let (dir, home, mut app) = test_shell("settings-prefs");
        let _ = app.update(Message::ToggleBookmarksBar);
        assert!(!load_shell_prefs().show_bookmarks_bar);
        let (app2, _) = PlutoBrowser::init(Core::default(), false);
        assert!(!app2.show_bookmarks_bar);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn prefs_v1_file_loads_with_defaults_for_new_fields() {
        let (dir, home, _app) = test_shell("prefs-v1");
        // Nothing has been saved yet in this temp HOME, so the
        // profile dir does not exist — create it before writing
        // the v1 file by hand.
        let path = shell_prefs_file().expect("temp HOME has a profile dir");
        std::fs::create_dir_all(path.parent().expect("prefs file has a dir"))
            .unwrap();
        std::fs::write(
            path,
            "{\"version\":1,\"show_bookmarks_bar\":false}",
        )
        .unwrap();
        let prefs = load_shell_prefs();
        assert!(!prefs.show_bookmarks_bar);
        assert_eq!(prefs.theme, ThemePref::System);
        assert_eq!(prefs.homepage, NEW_TAB_URL);
        assert_eq!(
            prefs.search_provider,
            page::SearchProvider::DuckDuckGo
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn settings_pref_keys_round_trip() {
        for theme in ThemePref::all() {
            assert_eq!(ThemePref::from_key(theme.key()), Some(theme));
        }
        assert_eq!(ThemePref::from_key("nope"), None);
    }

    #[test]
    fn menu_toggle_hides_bar_and_persists() {
        let (dir, home, mut app) = test_shell("menu-bar-toggle");
        assert!(app.show_bookmarks_bar);
        let _ = app.update(Message::ToggleBookmarksBar);
        assert!(!app.show_bookmarks_bar);
        assert!(!app.menu_open);
        assert!(!load_shell_prefs().show_bookmarks_bar);
        // The new shell in the same temp HOME reads it back.
        let (mut app2, _) = PlutoBrowser::init(Core::default(), false);
        assert!(!app2.show_bookmarks_bar);
        let _ = app2.update(Message::ToggleBookmarksBar);
        assert!(app2.show_bookmarks_bar);
        assert!(load_shell_prefs().show_bookmarks_bar);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn reverse_scroll_dy_flips_sign_when_on() {
        // Record 143: the pure sign flip — off passes the
        // delta through, on negates it, zero stays zero.
        assert_eq!(reverse_scroll_dy(120.0, false), 120.0);
        assert_eq!(reverse_scroll_dy(-48.0, false), -48.0);
        assert_eq!(reverse_scroll_dy(120.0, true), -120.0);
        assert_eq!(reverse_scroll_dy(-48.0, true), 48.0);
        assert_eq!(reverse_scroll_dy(0.0, true), 0.0);
    }

    #[test]
    fn reverse_scrolling_toggle_persists() {
        // Record 143: the toggle writes preferences.json and
        // a fresh shell in the same temp HOME reads it back.
        let (dir, home, mut app) = test_shell("reverse-scroll-toggle");
        assert!(!app.reverse_scrolling);
        assert!(!load_shell_prefs().reverse_scrolling);
        let _ = app.update(Message::ToggleReverseScrolling);
        assert!(app.reverse_scrolling);
        assert!(load_shell_prefs().reverse_scrolling);
        let (app2, _) = PlutoBrowser::init(Core::default(), false);
        assert!(app2.reverse_scrolling);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// The settings page's HTTPS-only toggle, read off the
    /// shell's broker loader (the same shared preference the
    /// fetch pipeline consults).
    fn https_only_enabled(app: &PlutoBrowser) -> bool {
        app.broker
            .loader()
            .https_only()
            .lock()
            .unwrap()
            .enabled
    }

    #[test]
    fn https_only_toggle_persists() {
        // Record 149: the toggle writes https-only.json and a
        // fresh shell in the same temp HOME reads it back —
        // off by default, on after one tap, off after two.
        let (dir, home, mut app) = test_shell("https-only-toggle");
        assert!(!https_only_enabled(&app));
        let _ = app.update(Message::ToggleHttpsOnly);
        assert!(https_only_enabled(&app));
        let (app2, _) = PlutoBrowser::init(Core::default(), false);
        assert!(https_only_enabled(&app2));
        let _ = app.update(Message::ToggleHttpsOnly);
        assert!(!https_only_enabled(&app));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record143_scrolled_forwards_flipped_dy_when_reversed() {
        // Record 143: the fake worker channel proves the
        // shell's sends — off, the wheel delta forwards
        // unchanged; on, dy flips and dx does not.
        let (dir, home, mut app) = test_shell("scroll-flip");
        let (tx, mut rx) = pluto_ipc::command_channel();
        app.active_mut().renderer_tx = Some(tx);
        let _ = app.update(Message::Scrolled {
            x: 10.0,
            y: 20.0,
            dx: 5.0,
            dy: -120.0,
            delta_mode: pluto_ipc::DeltaMode::Pixel,
        });
        match rx.try_recv().unwrap() {
            BrowserToRenderer::InputEvent(InputEvent::Wheel { dx, dy, .. }) => {
                assert_eq!(dx, 5.0);
                assert_eq!(dy, -120.0);
            }
            other => panic!("expected a Wheel event, got {other:?}"),
        }
        let _ = app.update(Message::ToggleReverseScrolling);
        let _ = app.update(Message::Scrolled {
            x: 10.0,
            y: 20.0,
            dx: 5.0,
            dy: -120.0,
            delta_mode: pluto_ipc::DeltaMode::Pixel,
        });
        match rx.try_recv().unwrap() {
            BrowserToRenderer::InputEvent(InputEvent::Wheel { dx, dy, .. }) => {
                assert_eq!(dx, 5.0);
                assert_eq!(dy, 120.0);
            }
            other => panic!("expected a Wheel event, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn keyword_in_address_bar_navigates_to_bookmark() {
        let (dir, home, mut app) = test_shell("keyword-nav");
        let url = "https://github.com/";
        assert!(app.bookmarks.add_full(
            url,
            "GitHub",
            None,
            Vec::new(),
            Some("gh".to_string()),
        ));
        app.active_mut().url_input = "GH".to_string();
        let _ = app.update(Message::Navigate);
        assert_eq!(app.active().active_url, url);
        // A non-keyword still goes through normal URL handling.
        app.active_mut().url_input = "example.com".to_string();
        let _ = app.update(Message::Navigate);
        assert_eq!(app.active().active_url, "https://example.com");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn address_bar_query_goes_to_search_provider() {
        let (dir, home, mut app) = test_shell("query-search");
        // The homepage is changed first so the empty-bar case
        // below proves the bar really went to it — through the
        // Settings page, like the real flow (the homepage draft
        // lives on the settings tab).
        let _ = app.update(Message::ShowSettings);
        let _ = app.update(Message::SettingsHomepageChanged(
            "example.org".to_string(),
        ));
        assert_eq!(app.homepage, "https://example.org");
        // The default provider is DuckDuckGo.
        app.active_mut().url_input = "rust browser".to_string();
        let _ = app.update(Message::Navigate);
        assert_eq!(
            app.active().active_url,
            "https://duckduckgo.com/?q=rust+browser"
        );
        // Switching provider switches the search, and persists.
        let _ = app.update(Message::SettingsSearchProviderChanged(
            page::SearchProvider::Google,
        ));
        assert_eq!(
            load_shell_prefs().search_provider,
            page::SearchProvider::Google
        );
        app.active_mut().url_input = "rust browser".to_string();
        let _ = app.update(Message::Navigate);
        assert_eq!(
            app.active().active_url,
            "https://www.google.com/search?q=rust+browser"
        );
        // A bare host still navigates — it is not a query.
        app.active_mut().url_input = "example.com".to_string();
        let _ = app.update(Message::Navigate);
        assert_eq!(app.active().active_url, "https://example.com");
        // An empty address bar goes to the homepage.
        app.active_mut().url_input = "   ".to_string();
        let _ = app.update(Message::Navigate);
        assert_eq!(app.active().active_url, "https://example.org");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Round B: typing in the address bar suggests history
    /// entries (host-prefix first); Down + Enter opens the
    /// highlighted entry, not the typed text; the dropdown
    /// closes on navigation.
    #[test]
    fn address_suggestions_from_history_open_highlighted_on_enter() {
        let (dir, home, mut app) = test_shell("address-suggest-enter");
        app.history_store.record_visit("https://github.com/infektedpc/pluto");
        app.history_store
            .record_title("https://github.com/infektedpc/pluto", Some("Pluto".into()));
        app.history_store.record_visit("https://example.com/git-notes");
        let _ = app.update(Message::UrlChanged("git".to_string()));
        assert!(app.address_suggest.is_open());
        assert_eq!(app.address_suggest.items().len(), 2);
        assert_eq!(
            app.address_suggest.items()[0].url,
            "https://github.com/infektedpc/pluto"
        );
        assert_eq!(
            app.address_suggest.items()[0].title.as_deref(),
            Some("Pluto")
        );
        assert_eq!(app.address_suggest.highlight(), None);
        // Down highlights the first row without touching the
        // typed text; Enter (the accept message the input's
        // submit sends while highlighted) opens it.
        let _ = app.update(Message::AddressSuggestKey(SuggestKey::Down));
        assert_eq!(app.address_suggest.highlight(), Some(0));
        assert_eq!(app.active().url_input, "git");
        let _ = app.update(Message::AddressSuggestionAccept);
        assert_eq!(
            app.active().active_url,
            "https://github.com/infektedpc/pluto"
        );
        assert!(!app.address_suggest.is_open());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Round B: Escape dismisses the dropdown and keeps the
    /// typed text; Down reopens it; a click opens its row;
    /// switching tabs clears it.
    #[test]
    fn address_suggestions_escape_keeps_text_click_opens_tab_switch_clears() {
        let (dir, home, mut app) = test_shell("address-suggest-esc");
        app.history_store.record_visit("https://github.com/");
        app.history_store.record_visit("https://gitlab.com/");
        let _ = app.update(Message::UrlChanged("git".to_string()));
        assert_eq!(app.address_suggest.items().len(), 2);
        let _ = app.update(Message::AddressSuggestKey(SuggestKey::Dismiss));
        assert!(!app.address_suggest.is_open());
        assert_eq!(app.active().url_input, "git");
        assert!(app.active().url_input_dirty);
        // Down over the unsubmitted edit reopens + highlights.
        let _ = app.update(Message::AddressSuggestKey(SuggestKey::Down));
        assert!(app.address_suggest.is_open());
        assert_eq!(app.address_suggest.highlight(), Some(0));
        // Clicking the second row opens it (most recent first:
        // gitlab, then github).
        let _ = app.update(Message::AddressSuggestionPick(1));
        assert_eq!(app.active().active_url, "https://github.com/");
        assert!(!app.address_suggest.is_open());
        // A fresh dropdown does not follow across tabs.
        let _ = app.update(Message::UrlChanged("gitl".to_string()));
        assert!(app.address_suggest.is_open());
        let _ = app.update(Message::NewTab);
        assert!(!app.address_suggest.is_open());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn home_button_navigates_to_configured_homepage() {
        let (dir, home, mut app) = test_shell("home-button");
        // Set the homepage through the Settings page, like the
        // real flow, then navigate away from it.
        let _ = app.update(Message::ShowSettings);
        let _ = app.update(Message::SettingsHomepageChanged(
            "example.org".to_string(),
        ));
        assert_eq!(app.homepage, "https://example.org");
        app.active_mut().url_input = "example.com".to_string();
        let _ = app.update(Message::Navigate);
        assert_eq!(app.active().active_url, "https://example.com");
        // Home goes back to the configured homepage — and the
        // address bar follows it (commit sets url_input).
        let _ = app.update(Message::Home);
        assert_eq!(app.active().active_url, "https://example.org");
        assert_eq!(app.active().url_input, "https://example.org");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn context_menu_chip_beats_background() {
        let (dir, home, mut app) = test_shell("context-order");
        let url = app.active().active_url.clone();
        assert!(app.bookmarks.add(&url, "Example"));
        // A chip right-click opens the bookmark menu and sets
        // the flag; the background handler for the same click
        // consumes the flag and leaves the chip menu standing.
        let _ = app.update(Message::BarContextMenuBookmark(url.clone()));
        assert_eq!(
            app.bar_context_menu,
            Some(BarContextMenu::Bookmark { url: url.clone() })
        );
        assert!(app.bar_context_chip);
        let _ = app.update(Message::BarContextMenuBar);
        assert_eq!(
            app.bar_context_menu,
            Some(BarContextMenu::Bookmark { url })
        );
        assert!(!app.bar_context_chip);
        // A plain background right-click opens the generic menu.
        let _ = app.update(Message::BarContextMenuBar);
        assert_eq!(app.bar_context_menu, Some(BarContextMenu::Bar));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn context_menu_add_bookmark_saves_current_page() {
        let (dir, home, mut app) = test_shell("context-add");
        let url = app.active().active_url.clone();
        let _ = app.update(Message::BarContextMenuBar);
        assert_eq!(app.bar_context_menu, Some(BarContextMenu::Bar));
        let _ = app.update(Message::BarAddBookmark);
        assert!(app.bar_context_menu.is_none());
        assert!(app.bookmarks.is_bookmarked(&url));
        assert_eq!(app.bookmarks.bookmarks()[0].title, "Example Domain");
        // Adding the same page again is a no-op (dedup).
        let _ = app.update(Message::BarAddBookmark);
        assert_eq!(app.bookmarks.bookmarks().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn edit_mode_x_removes_bookmark_and_folder() {
        let (dir, home, mut app) = test_shell("edit-mode-x");
        let url = app.active().active_url.clone();
        assert!(app.bookmarks.add(&url, "Example"));
        let folder = app.bookmarks.add_folder("News");
        assert!(app
            .bookmarks
            .add_to_folder(&folder, "https://news.example/", "News"));
        // The pencil enters edit mode; the × on a bookmark
        // removes it, and the × on a folder removes the folder
        // and its contents.
        let _ = app.update(Message::ToggleBookmarksEditMode);
        assert!(app.bookmarks_edit_mode);
        let _ = app.update(Message::RemoveBookmark(url.clone()));
        assert!(!app.bookmarks.is_bookmarked(&url));
        let _ = app.update(Message::BarRemoveFolder(folder.clone()));
        assert!(app.bookmarks.folder(&folder).is_none());
        assert!(!app.bookmarks.is_bookmarked("https://news.example/"));
        // Clicking the pencil again exits edit mode.
        let _ = app.update(Message::ToggleBookmarksEditMode);
        assert!(!app.bookmarks_edit_mode);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn folder_dialog_creates_folder_and_cancel_leaves_none() {
        let (dir, home, mut app) = test_shell("folder-dialog");
        let _ = app.update(Message::BarAddFolder);
        assert!(app.folder_dialog.is_some());
        assert_eq!(app.folder_dialog.as_ref().unwrap().name, "New folder");
        let _ = app.update(Message::FolderDialogCancel);
        assert!(app.folder_dialog.is_none());
        assert!(app.bookmarks.entries().is_empty());
        let _ = app.update(Message::BarAddFolder);
        let _ = app.update(Message::FolderDialogNameChanged("Read".to_string()));
        let _ = app.update(Message::FolderDialogSave);
        assert!(app.folder_dialog.is_none());
        assert_eq!(app.bookmarks.entries().len(), 1);
        assert!(matches!(
            &app.bookmarks.entries()[0],
            BookmarkEntry::Folder(folder) if folder.name == "Read"
        ));
        // The folder survives a save/load round-trip.
        let reloaded = BookmarkStore::from_json(&app.bookmarks.to_json());
        assert_eq!(reloaded.entries().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn folder_popup_open_close_and_empty_line() {
        let (dir, home, mut app) = test_shell("folder-popup");
        let folder = app.bookmarks.add_folder("Empty");
        // Clicking the folder chip opens its dropdown; clicking
        // again closes it.
        let _ = app.update(Message::ToggleFolderPopup(folder.clone()));
        assert_eq!(app.open_folder.as_deref(), Some(folder.as_str()));
        assert!(app.folder_popup_overlay().is_some());
        let _ = app.update(Message::ToggleFolderPopup(folder.clone()));
        assert!(app.open_folder.is_none());
        // Navigation closes the dropdown too.
        let _ = app.update(Message::ToggleFolderPopup(folder.clone()));
        let _ = app.update(Message::NavigateTo("https://example.com/".to_string()));
        assert!(app.open_folder.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn ext_load_popup_click_round_trip() {
        // Record 148 (M10 Rec 11): the whole slice through the
        // shell — `ext load` the signed Tab Counter fixture,
        // `ext popup` opens the native-widget overlay, a button
        // event through `Message::ExtUiEvent` (the same path the
        // overlay button takes) increments the counter and
        // re-renders, Close clears the popup.
        let (dir, home, mut app) = test_shell("ext-round-trip");
        // Record 152: materialize the fixture in a temp dir,
        // decoding the committed `extension.wasm.b64` — the
        // snapshot push route is text-only, so no binary
        // `extension.wasm` exists in a fresh checkout, and
        // loading the fixture dir directly failed on CI
        // (runs #118–#120) while passing locally wherever
        // build-sample-ext.sh had left a built wasm behind.
        // Same pattern as the pluto-ext host tests.
        let fixture_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pluto-ext/tests/fixtures/tab-counter");
        assert!(
            fixture_src.join("manifest.toml").exists(),
            "sample fixture missing — run scripts/build-sample-ext.sh"
        );
        let fixture = dir.join("tab-counter-fixture");
        std::fs::create_dir_all(&fixture).expect("fixture temp dir");
        std::fs::copy(
            fixture_src.join("manifest.toml"),
            fixture.join("manifest.toml"),
        )
        .expect("copy fixture manifest");
        let encoded = std::fs::read_to_string(fixture_src.join("extension.wasm.b64"))
            .expect("fixture .b64 present");
        let clean: Vec<u8> = encoded
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let wasm = STANDARD.decode(clean).expect("fixture .b64 decodes");
        std::fs::write(fixture.join("extension.wasm"), wasm).expect("write fixture wasm");
        let loaded = app.execute_cli_command(pluto_cli_core::CliCommand::Ext {
            action: pluto_cli_core::ExtAction::Load {
                path: fixture.to_string_lossy().into_owned(),
            },
        });
        assert!(loaded.ok, "ext load failed: {}", loaded.output);
        assert!(loaded.output.contains("tab-counter"), "{}", loaded.output);
        let listed = app.execute_cli_command(pluto_cli_core::CliCommand::Ext {
            action: pluto_cli_core::ExtAction::List,
        });
        assert!(listed.ok && listed.output.contains("tab-counter"), "{}", listed.output);
        let popup = app.execute_cli_command(pluto_cli_core::CliCommand::Ext {
            action: pluto_cli_core::ExtAction::Popup {
                id: "tab-counter".to_string(),
            },
        });
        assert!(popup.ok, "ext popup failed: {}", popup.output);
        assert!(popup.output.contains("Count: 0"), "{}", popup.output);
        assert!(popup.output.contains("Example Domain"), "{}", popup.output);
        assert!(app.extension_popup_overlay().is_some());
        let _ = app.update(Message::ExtUiEvent {
            ext_id: "tab-counter".to_string(),
            widget_id: "inc".to_string(),
            event_type: "click".to_string(),
            value: String::new(),
        });
        let (_, tree) = app
            .open_extension_popup
            .as_ref()
            .expect("popup still open after click");
        assert!(
            tree.summarize().contains("Count: 1"),
            "click should increment: {}",
            tree.summarize()
        );
        // The terminal click path is the same dispatch.
        let clicked = app.execute_cli_command(pluto_cli_core::CliCommand::Ext {
            action: pluto_cli_core::ExtAction::Click {
                id: "tab-counter".to_string(),
                widget: "reset".to_string(),
                event: None,
                value: None,
            },
        });
        assert!(clicked.ok, "ext click failed: {}", clicked.output);
        assert!(clicked.output.contains("Count: 0"), "{}", clicked.output);
        let _ = app.update(Message::ExtPopupClose);
        assert!(app.open_extension_popup.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn ua_switcher_toolbar_dropdown_drives_identity() {
        // Erin 2026-12-19: toolbar icon -> bundled UA Switcher
        // extension dropdown (photo layout); selecting a radio
        // moves global profile + pluto-net decision; override
        // toggle + select writes a per-domain override instead;
        // random toggle rolls a non-Pluto profile.
        let (dir, home, mut app) = test_shell("ua-switcher");
        let _ = app.update(Message::ToggleUaSwitcher);
        let (id, tree) = app
            .open_extension_popup
            .as_ref()
            .expect("UA dropdown opens");
        assert_eq!(id, "ua-switcher");
        let summary = tree.summarize();
        for needle in [
            "Preferences",
            "Override for Domain",
            "Enable Random Mode",
            "Default",
            "Desktop",
            "Windows / Chrome 158",
            "Mobile",
            "iPhone / Safari 26",
        ] {
            assert!(summary.contains(needle), "missing {needle}: {summary}");
        }
        let click = |app: &mut PlutoBrowser, widget: &str, event: &str, value: &str| {
            let _ = app.update(Message::ExtUiEvent {
                ext_id: "ua-switcher".to_string(),
                widget_id: widget.to_string(),
                event_type: event.to_string(),
                value: value.to_string(),
            });
        };
        click(&mut app, "ua:windows-chrome", "click", "");
        assert_eq!(app.user_agent, "windows-chrome");
        assert_eq!(
            pluto_net::user_agent_profile_for_url("https://example.com/"),
            pluto_net::UaProfile::ChromeWindows
        );
        assert!(pluto_net::client_hints_for_url("https://example.com/").is_some());
        // Override for domain: selection lands per-host.
        click(&mut app, "override", "change", "true");
        assert!(app.user_agent_override_domain);
        click(&mut app, "ua:iphone-safari", "click", "");
        assert_eq!(app.user_agent, "windows-chrome", "global unchanged");
        assert!(
            app.user_agent_overrides.contains("iphone-safari"),
            "{}",
            app.user_agent_overrides
        );
        // Random mode rolls a real profile and persists flag.
        click(&mut app, "override", "change", "false");
        click(&mut app, "random", "change", "true");
        assert!(app.user_agent_random);
        assert_ne!(app.user_agent, "pluto");
        // Reset to Default.
        click(&mut app, "ua:pluto", "click", "");
        assert_eq!(app.user_agent, "pluto");
        assert!(!app.user_agent_random);
        // Icon toggles closed.
        let _ = app.update(Message::ToggleUaSwitcher);
        assert!(app.open_extension_popup.is_none());
        pluto_net::set_user_agent_profile(pluto_net::UaProfile::Pluto);
        pluto_net::set_user_agent_overrides(std::collections::HashMap::new());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn dialog_save_persists_tags_and_keyword() {
        let (dir, home, mut app) = test_shell("dialog-tags");
        let url = app.active().active_url.clone();
        let _ = app.update(Message::ToggleBookmark);
        let _ = app.update(Message::BookmarkDialogTagsChanged(
            "rust, news".to_string(),
        ));
        let _ = app.update(Message::BookmarkDialogKeywordChanged("ex".to_string()));
        let _ = app.update(Message::BookmarkDialogSave);
        let bookmark = app.bookmarks.bookmark(&url).expect("saved");
        assert_eq!(
            bookmark.tags,
            vec!["rust".to_string(), "news".to_string()]
        );
        assert_eq!(bookmark.keyword.as_deref(), Some("ex"));
        // Reopening the dialog prefills both, and the keyword
        // now navigates from the address bar.
        let _ = app.update(Message::ToggleBookmark);
        let dialog = app.bookmark_dialog.as_ref().unwrap();
        assert_eq!(dialog.tags, "rust, news");
        assert_eq!(dialog.keyword, "ex");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn dialog_save_with_moved_url_keeps_original_when_taken() {
        let (dir, home, mut app) = test_shell("dialog-url-move");
        let url_a = app.active().active_url.clone();
        let url_b = "https://other.example/";
        assert!(app.bookmarks.add(url_b, "Other"));
        let _ = app.update(Message::ToggleBookmark);
        let _ = app.update(Message::BookmarkDialogSave);
        assert!(app.bookmarks.is_bookmarked(&url_a));
        // Edit the first bookmark, move its URL onto the
        // second's: the original URL is kept, the rest saves.
        let _ = app.update(Message::ToggleBookmark);
        let _ = app.update(Message::BookmarkDialogUrlChanged(url_b.to_string()));
        let _ = app.update(Message::BookmarkDialogNameChanged("Renamed".to_string()));
        let _ = app.update(Message::BookmarkDialogSave);
        assert!(app.bookmarks.is_bookmarked(&url_a));
        assert!(app.bookmarks.is_bookmarked(url_b));
        assert_eq!(app.bookmarks.bookmark(&url_a).unwrap().title, "Renamed");
        assert_eq!(app.bookmarks.bookmark(url_b).unwrap().title, "Other");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn bar_context_menu_overlay_builds_for_each_target() {
        let (dir, home, mut app) = test_shell("context-overlay");
        let url = app.active().active_url.clone();
        assert!(app.bookmarks.add(&url, "Example"));
        let folder = app.bookmarks.add_folder("News");
        let _ = app.update(Message::BarContextMenuBar);
        assert!(app.bar_context_menu_overlay().is_some());
        let _ = app.update(Message::BarContextMenuBookmark(url));
        assert!(app.bar_context_menu_overlay().is_some());
        let _ = app.update(Message::BarContextMenuFolder(folder));
        assert!(app.bar_context_menu_overlay().is_some());
        // Hiding the bar closes the menu.
        let _ = app.update(Message::BarHideBookmarksBar);
        assert!(!app.show_bookmarks_bar);
        assert!(app.bar_context_menu.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }


    #[test]
    fn tab_context_menu_actions_work() {
        let (dir, home, mut app) = test_shell("tab-menu");
        let _ = app.update(Message::NewTab);
        let _ = app.update(Message::NewTab);
        assert_eq!(app.tabs.len(), 3);
        // Menu opens + overlay builds, submenu expands.
        let _ = app.update(Message::TabContextMenu(0));
        assert!(app.tab_context_menu_overlay().is_some());
        let _ = app.update(Message::TabMenuSubmenu(TabMenuSub::Move));
        assert!(app.tab_context_menu_overlay().is_some());
        // New tab to right inserts at index 1 and selects it.
        let _ = app.update(Message::TabMenu(0, TabMenuAction::NewTabRight));
        assert_eq!(app.tabs.len(), 4);
        assert_eq!(app.active_tab, 1);
        assert!(app.tabs[1].is_new_tab());
        // Group, mute, split, select-all state.
        let _ = app.update(Message::TabMenu(0, TabMenuAction::AddToNewGroup));
        assert_eq!(app.tabs[0].group, Some(1));
        let _ = app.update(Message::TabMenu(0, TabMenuAction::ToggleMute));
        assert!(app.tabs[0].muted);
        let first_id = app.tabs[0].id;
        let _ = app.update(Message::TabMenu(0, TabMenuAction::ToggleSplit));
        assert_eq!(app.split_tab_id, Some(first_id));
        let _ = app.update(Message::TabMenu(0, TabMenuAction::SelectAll));
        assert!(app.tabs.iter().all(|t| t.selected));
        // Pin moves tab to front; duplicate inserts a copy.
        let _ = app.update(Message::TabMenu(2, TabMenuAction::TogglePin));
        assert!(app.tabs[0].pinned);
        let before = app.tabs.len();
        let _ = app.update(Message::TabMenu(0, TabMenuAction::Duplicate));
        assert_eq!(app.tabs.len(), before + 1);
        assert_eq!(app.tabs[0].active_url, app.tabs[1].active_url);
        // Close duplicates keeps one, reopen restores one.
        let _ = app.update(Message::TabMenu(0, TabMenuAction::CloseDuplicates));
        assert_eq!(app.duplicate_count(0), 0);
        let closed = app.tabs.len();
        let _ = app.update(Message::TabMenu(0, TabMenuAction::ReopenClosed));
        assert_eq!(app.tabs.len(), closed + 1);
        // Move end + close others leaves one tab.
        let _ = app.update(Message::TabMenu(0, TabMenuAction::MoveEnd));
        let _ = app.update(Message::TabMenu(0, TabMenuAction::CloseOthers));
        assert_eq!(app.tabs.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn toolbar_extensions_toggle_popups() {
        let (dir, home, mut app) = test_shell("toolbar-ext");
        for id in ["reader-focus", "tab-saver"] {
            let _ = app.update(Message::ToggleExtension(id.to_string()));
            let (open, _) = app.open_extension_popup.as_ref()
                .unwrap_or_else(|| panic!("{id} popup opens"));
            assert_eq!(open, id);
            let _ = app.update(Message::ToggleExtension(id.to_string()));
            assert!(app.open_extension_popup.is_none(), "{id} toggles closed");
        }
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn dialog_tag_chevron_toggles_tags_into_field() {
        let (dir, home, mut app) = test_shell("tag-chevron");
        // A stored tag exists from another bookmark.
        assert!(app.bookmarks.add_full(
            "https://rust.example/",
            "Rust",
            None,
            vec!["rust".to_string()],
            None,
        ));
        let _ = app.update(Message::ToggleBookmark);
        let _ = app.update(Message::BookmarkDialogToggleTags);
        assert!(app.bookmark_dialog.as_ref().unwrap().show_tags);
        let _ = app.update(Message::BookmarkDialogTagToggle("rust".to_string()));
        assert_eq!(app.bookmark_dialog.as_ref().unwrap().tags, "rust");
        let _ = app.update(Message::BookmarkDialogTagToggle("rust".to_string()));
        assert_eq!(app.bookmark_dialog.as_ref().unwrap().tags, "");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // ---- Network waterfall (Stage 20, M9 stage 5) ----

    /// A finished network record for the Network-view tests,
    /// built the production way (`NetworkRecord::new` sanitises
    /// request headers at construction) then closed as Done.
    fn finished_network_record(
        request_id: u64,
        tab_id: u64,
        url: &str,
        destination: Destination,
    ) -> crate::broker::NetworkRecord {
        let mut req =
            pluto_ipc::ResourceRequest::navigate(request_id, tab_id, 0, url);
        req.destination = destination;
        let mut record = crate::broker::NetworkRecord::new(&req);
        record.status = Some(200);
        record.bytes_received = 512;
        record.outcome = crate::broker::NetworkOutcome::Done;
        record.ended = Some(std::time::Duration::from_millis(12));
        record
    }

    #[test]
    fn network_seeded_records_land_in_the_view() {
        // Stage 20 (M9 stage 5): records seeded into the
        // shell's broker are what the Network tab renders — the
        // view reads exactly `network_records(active_tab)`, so
        // the seeded rows (finished + in-flight, this tab only,
        // start order) are the rows the panel shows.
        let (dir, home, mut app) = test_shell("network-seeded");
        let tab_id = app.active().id;
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsView(DevToolsView::Network));
        // The empty state builds without panicking.
        let _ = app.devtools_network_view(app.devtools_panel.as_ref().unwrap(), 400.0);
        app.broker.seed_network_record(finished_network_record(
            1,
            tab_id,
            "https://example.com/app.js",
            Destination::Script,
        ));
        app.broker.seed_network_record(finished_network_record(
            2,
            tab_id,
            "https://example.com/style.css",
            Destination::Stylesheet,
        ));
        app.broker.seed_network_record(finished_network_record(
            3,
            tab_id,
            "https://example.com/tracker.js",
            Destination::Script,
        ));
        // The in-flight row: built, never closed.
        let mut in_flight_req =
            pluto_ipc::ResourceRequest::navigate(4, tab_id, 0, "https://example.com/slow.png");
        in_flight_req.destination = Destination::Image;
        app.broker
            .seed_network_record(crate::broker::NetworkRecord::new(&in_flight_req));
        // And one row for another tab, which must not leak
        // across.
        app.broker.seed_network_record(finished_network_record(
            1,
            999,
            "https://other.example/x.js",
            Destination::Script,
        ));
        let rows = app.broker.network_records(tab_id);
        assert_eq!(rows.len(), 4, "this tab's rows only: {rows:?}");
        assert_eq!(rows[0].url, "https://example.com/app.js");
        assert_eq!(rows[1].url, "https://example.com/style.css");
        assert_eq!(rows[2].url, "https://example.com/tracker.js");
        assert_eq!(rows[3].url, "https://example.com/slow.png");
        assert!(matches!(
            rows[3].outcome,
            crate::broker::NetworkOutcome::InFlight
        ));
        assert_eq!(app.broker.network_records(999).len(), 1);
        // The rows render: a Done row shows its status, an
        // in-flight row shows the ellipsis, and nothing is
        // selected before a click.
        assert!(network_row_summary(&rows[0]).contains("200"));
        assert!(network_row_summary(&rows[0]).contains("app.js"));
        assert!(network_row_summary(&rows[3]).contains("…"));
        assert!(
            selected_network_record(&rows, None, tab_id).is_none(),
            "no selection, no detail"
        );
        // The populated view builds without panicking, rows +
        // timing bars + the click hint.
        let _ = app.devtools_network_view(app.devtools_panel.as_ref().unwrap(), 400.0);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn network_view_caps_at_200_oldest_evicted() {
        // Stage 20 (M9 stage 5): the shell reads the broker's
        // ring buffer, so seeding 205 finished rows through the
        // seed hook must leave exactly the newest 200 in the
        // view's data source.
        let (dir, home, app) = test_shell("network-cap");
        let tab_id = app.active().id;
        for i in 0..crate::broker::NETWORK_RECORDS_CAP + 5 {
            app.broker.seed_network_record(finished_network_record(
                i as u64 + 1,
                tab_id,
                &format!("https://example.com/r{i}.js"),
                Destination::Script,
            ));
        }
        let rows = app.broker.network_records(tab_id);
        assert_eq!(rows.len(), crate::broker::NETWORK_RECORDS_CAP);
        assert_eq!(
            rows.first().unwrap().url,
            "https://example.com/r5.js",
            "the oldest five are evicted first"
        );
        assert_eq!(
            rows.last().unwrap().url,
            format!(
                "https://example.com/r{}.js",
                crate::broker::NETWORK_RECORDS_CAP + 4
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn network_detail_view_never_shows_secrets() {
        // Stage 20 (M9 stage 5): the detail view renders the
        // stored record verbatim, so the sanitisation that
        // matters is at record time — `NetworkRecord::new`
        // redacts Cookie / Authorization values as the record
        // is built, and the seeded row the view reads must
        // carry no secret. (Response headers take the same path
        // in `record_event`; that half is covered at the broker
        // level by
        // `log_sanitises_cookie_and_authorization_at_record_time`.)
        let (dir, home, app) = test_shell("network-secrets");
        let tab_id = app.active().id;
        let mut req =
            pluto_ipc::ResourceRequest::navigate(1, tab_id, 0, "https://example.com/api");
        req.destination = Destination::Fetch;
        req.headers = vec![
            ("Cookie".to_string(), "session=abc123".to_string()),
            ("AUTHORIZATION".to_string(), "Bearer secret".to_string()),
            ("X-Custom".to_string(), "visible".to_string()),
        ];
        let mut record = crate::broker::NetworkRecord::new(&req);
        record.outcome = crate::broker::NetworkOutcome::Done;
        record.ended = Some(std::time::Duration::from_millis(5));
        app.broker.seed_network_record(record);
        let rows = app.broker.network_records(tab_id);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            row.request_headers,
            vec![
                ("Cookie".to_string(), "(redacted)".to_string()),
                ("AUTHORIZATION".to_string(), "(redacted)".to_string()),
                ("X-Custom".to_string(), "visible".to_string()),
            ]
        );
        assert!(
            !row.request_headers
                .iter()
                .any(|(_, v)| v.contains("abc123") || v.contains("secret")),
            "no secret value survives: {:?}",
            row.request_headers
        );
        // And the detail lookup hands the view that same
        // redacted row.
        let selected =
            selected_network_record(&rows, Some((tab_id, 1)), tab_id)
                .expect("the selected row resolves");
        assert_eq!(selected.request_id, 1);
        assert!(selected.request_headers.iter().all(|(_, v)| !v
            .contains("abc123")
            && !v.contains("secret")));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn network_row_click_selects_and_deselects() {
        // Stage 20 (M9 stage 5): the real click path — the
        // `DevToolsNetworkSelect` message toggles the panel's
        // selection, re-clicking deselects, another row moves
        // it; the detail lookup then resolves only the selected
        // row, only for this tab.
        let (dir, home, mut app) = test_shell("network-select");
        let tab_id = app.active().id;
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsView(DevToolsView::Network));
        app.broker.seed_network_record(finished_network_record(
            1,
            tab_id,
            "https://example.com/a.js",
            Destination::Script,
        ));
        app.broker.seed_network_record(finished_network_record(
            2,
            tab_id,
            "https://example.com/b.js",
            Destination::Script,
        ));
        let _ = app.update(Message::DevToolsNetworkSelect(1));
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().network_selected,
            Some((tab_id, 1))
        );
        let _ = app.update(Message::DevToolsNetworkSelect(1));
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().network_selected,
            None,
            "re-clicking the same row deselects it"
        );
        let _ = app.update(Message::DevToolsNetworkSelect(2));
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().network_selected,
            Some((tab_id, 2))
        );
        let rows = app.broker.network_records(tab_id);
        let detail = selected_network_record(
            &rows,
            app.devtools_panel.as_ref().unwrap().network_selected,
            tab_id,
        )
        .expect("row 2 resolves");
        assert_eq!(detail.url, "https://example.com/b.js");
        assert!(
            selected_network_record(&rows, Some((tab_id + 1, 2)), tab_id).is_none(),
            "a selection stamped with another tab hides the detail"
        );
        assert!(
            selected_network_record(&rows, Some((tab_id, 999)), tab_id).is_none(),
            "an evicted/unknown id resolves to nothing"
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[tokio::test]
    async fn network_list_clears_on_navigation() {
        // Stage 20 (M9 stage 5): the list clears on navigation
        // — the clear rides the tab's Document ask, so serving
        // a real navigation through the shell's broker must
        // leave only the new document row behind. The target is
        // a refused local port, so the fetch fails fast and the
        // row lands as an Error (the panel shows the failure,
        // not a hole).
        let (dir, home, app) = test_shell("network-clear");
        let tab_id = app.active().id;
        app.broker.seed_network_record(finished_network_record(
            1,
            tab_id,
            "https://example.com/a.js",
            Destination::Script,
        ));
        app.broker.seed_network_record(finished_network_record(
            2,
            tab_id,
            "https://example.com/b.css",
            Destination::Stylesheet,
        ));
        assert_eq!(app.broker.network_records(tab_id).len(), 2);
        let req = pluto_ipc::ResourceRequest::navigate(
            3,
            tab_id,
            0,
            "http://127.0.0.1:9/unreachable",
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let serve = app.broker.serve(req, tx);
        let drain = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if matches!(
                    event,
                    pluto_ipc::ResourceEvent::Done { .. }
                        | pluto_ipc::ResourceEvent::Error { .. }
                        | pluto_ipc::ResourceEvent::Cancelled { .. }
                ) {
                    break;
                }
            }
        });
        serve.await;
        let _ = drain.await;
        let rows = app.broker.network_records(tab_id);
        assert_eq!(
            rows.len(),
            1,
            "only the new document row remains: {rows:?}"
        );
        assert_eq!(rows[0].request_id, 3);
        assert!(
            matches!(
                rows[0].outcome,
                crate::broker::NetworkOutcome::Error { .. }
            ),
            "the refused connect lands as an Error row"
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // ---- Stage 21 (M9 stage 6): Guake-style DevTools dropdown,
    // terminal tab, and the shared CLI handler. ----

    fn f12_key(pressed: bool, repeat: bool) -> Message {
        Message::KeyEvent {
            key: "F12".to_string(),
            code: "F12".to_string(),
            pressed,
            repeat,
            modifiers: pluto_ipc::Modifiers::default(),
        }
    }

    #[test]
    fn cli_request_envelope_answers_on_its_channel() {
        // Stage 21: the socket's request path — an envelope
        // arriving as `Message::CliRequest` is executed by the
        // one shared handler and the response goes back on the
        // envelope's channel. (The socket bytes around it are
        // the listener's job; the `pluto` binary's side was
        // verified by hand: --help renders, no-Pluto exits 1.)
        let (dir, home, mut app) = test_shell("cli-envelope");
        let (tx, rx) = std::sync::mpsc::channel();
        let envelope = crate::cli::CliEnvelope {
            request: pluto_cli_core::CliRequest {
                id: 7,
                command: pluto_cli_core::CliCommand::Version,
            },
            respond_to: tx,
        };
        let _ = app.update(Message::CliRequest(envelope));
        let response = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the handler answers on the envelope's channel");
        assert_eq!(response.id, 7);
        assert!(response.ok);
        assert!(response.output.contains(&format!("pluto {}", env!("CARGO_PKG_VERSION"))));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_f12_toggles_panel_and_esc_does_nothing() {
        // Stage 21: F12 opens the dropdown (slide starts at
        // 0.0, target 1.0) and F12 again closes it instantly;
        // a repeated F12 press does not toggle; Escape does
        // nothing at all — Joel's call, research Q4 — the
        // panel stays open and the key falls through to the
        // page.
        let (dir, home, mut app) = test_shell("devtools-f12");
        assert!(app.devtools_panel.is_none());
        let _ = app.update(f12_key(true, false));
        let panel = app.devtools_panel.as_ref().expect("F12 opens");
        assert_eq!(panel.slide_progress, 0.0);
        assert_eq!(panel.slide_target, 1.0);
        let _ = app.update(f12_key(true, true));
        assert!(app.devtools_panel.is_some(), "repeat F12 ignored");
        let _ = app.update(Message::KeyEvent {
            key: "Escape".to_string(),
            code: "Escape".to_string(),
            pressed: true,
            repeat: false,
            modifiers: pluto_ipc::Modifiers::default(),
        });
        assert!(app.devtools_panel.is_some(), "Esc does nothing");
        let _ = app.update(f12_key(true, false));
        assert!(app.devtools_panel.is_none(), "F12 again closes");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_tick_advances_slide_to_open() {
        // Stage 21: one tick is the same 1/18 step as the
        // hover flyout, so the drop takes ~0.3 s (18 ticks)
        // and then stops — the panel is animating until the
        // progress reaches its target.
        let (dir, home, mut app) = test_shell("devtools-tick");
        let _ = app.update(Message::ShowDevTools);
        assert!(app.devtools_animating());
        for _ in 0..17 {
            let _ = app.update(Message::DevToolsTick);
        }
        assert!(app.devtools_animating());
        assert!(
            app.devtools_panel.as_ref().unwrap().slide_progress < 1.0,
            "17 of 18 ticks is not fully open"
        );
        let _ = app.update(Message::DevToolsTick);
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().slide_progress,
            1.0
        );
        assert!(!app.devtools_animating());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_address_bar_geometry_matches_nav_row() {
        // Stage 21: the dropdown is exactly as wide as the
        // address bar — left = the nav row's padding + four
        // icon buttons + their spacing, width = window −
        // padding − six buttons − six spacings (see the
        // `address_bar_geometry` comment).
        assert_eq!(address_bar_geometry(1024.0), (168.0, 768.0));
        assert_eq!(address_bar_geometry(800.0), (168.0, 544.0));
    }

    #[test]
    fn devtools_window_resized_updates_window_size() {
        // Stage 21: the shell tracks the window size for the
        // panel geometry and the resize drag; degenerate
        // sizes (a minimised window) carry no layout and are
        // ignored.
        let (dir, home, mut app) = test_shell("devtools-resize-win");
        let _ = app.update(Message::WindowResized(1280.0, 800.0));
        assert_eq!(app.window_size, (1280.0, 800.0));
        let _ = app.update(Message::WindowResized(0.0, 0.0));
        assert_eq!(app.window_size, (1280.0, 800.0));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_resize_drag_changes_height_and_persists() {
        // Stage 21: a drag on the panel's bottom handle sets
        // the height fraction from the pointer's y over the
        // window height (clamped to the resize range), and
        // releasing persists it — the next open restores it.
        let (dir, home, mut app) = test_shell("devtools-drag");
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::WindowResized(1024.0, 800.0));
        let _ = app.update(Message::DevToolsResizeStart);
        let _ = app.update(Message::DevToolsPointerMoved(512.0, 400.0));
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().height_frac,
            0.5
        );
        let _ = app.update(Message::DevToolsPointerMoved(512.0, 80.0));
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().height_frac,
            DEVTOOLS_HEIGHT_MIN_FRAC,
            "below the range clamps to the minimum"
        );
        let _ = app.update(Message::DevToolsPointerReleased);
        assert!(!app.devtools_panel.as_ref().unwrap().resizing);
        assert_eq!(app.devtools_height_frac, DEVTOOLS_HEIGHT_MIN_FRAC);
        assert_eq!(
            load_shell_prefs().devtools_height_frac,
            DEVTOOLS_HEIGHT_MIN_FRAC
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_view_persists_across_reopen() {
        // Stage 21: the last DevTools view is remembered — a
        // reopen restores the Terminal tab, not the default
        // Elements view.
        let (dir, home, mut app) = test_shell("devtools-view");
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsView(DevToolsView::Terminal));
        assert_eq!(app.devtools_view, DevToolsView::Terminal);
        let _ = app.update(Message::CloseDevTools);
        let _ = app.update(Message::ShowDevTools);
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().view,
            DevToolsView::Terminal
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_terminal_and_console_views_build_at_any_height() {
        // Stage 21: the body views tier down as the panel
        // shrinks — a 50 px body shows the terminal input
        // without the hint, a 30 px console body hides its
        // input row entirely — and none of it panics.
        let (dir, home, mut app) = test_shell("devtools-view-build");
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsView(DevToolsView::Terminal));
        let panel = app.devtools_panel.as_ref().unwrap();
        let _ = app.devtools_terminal_view(panel, 50.0);
        let _ = app.devtools_terminal_view(panel, 400.0);
        let _ = app.devtools_console_view(panel, 30.0);
        let _ = app.devtools_console_view(panel, 400.0);
        let _ = app.devtools_elements_view(panel, 20.0);
        let _ = app.devtools_network_view(panel, 50.0);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_theme_command_sets_pref_and_persists() {
        // Stage 21: `theme` wraps `apply_theme_pref` — the
        // preference changes and is saved, and the report
        // names the new theme.
        let (dir, home, mut app) = test_shell("terminal-theme");
        let light = app.execute_cli_command(pluto_cli_core::CliCommand::Theme {
            mode: pluto_cli_core::ThemeMode::Light,
        });
        assert!(light.ok);
        assert!(light.output.contains("theme: light"));
        let dark = app.execute_cli_command(pluto_cli_core::CliCommand::Theme {
            mode: pluto_cli_core::ThemeMode::Dark,
        });
        assert!(dark.ok);
        assert_eq!(dark.output, "theme: dark");
        assert_eq!(app.theme_pref, ThemePref::Dark);
        assert_eq!(load_shell_prefs().theme, ThemePref::Dark);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_tab_commands_list_switch_open_close() {
        // Stage 21: `tab` operates on the real vertical rail
        // — list, open, switch, close — and refuses the last
        // tab, exactly like the shell's own close path.
        let (dir, home, mut app) = test_shell("terminal-tab");
        let list = app.execute_cli_command(pluto_cli_core::CliCommand::Tab {
            action: pluto_cli_core::TabAction::List,
        });
        assert!(list.ok);
        assert!(list.output.starts_with("*1. Example Domain"));
        let opened = app.execute_cli_command(pluto_cli_core::CliCommand::Tab {
            action: pluto_cli_core::TabAction::Open { url: None },
        });
        assert!(opened.ok);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active_tab, 1);
        let switched =
            app.execute_cli_command(pluto_cli_core::CliCommand::Tab {
                action: pluto_cli_core::TabAction::Switch {
                    target: "1".to_string(),
                },
            });
        assert!(switched.ok);
        assert_eq!(app.active_tab, 0);
        assert!(switched.output.contains("tab 1:"));
        let closed = app.execute_cli_command(pluto_cli_core::CliCommand::Tab {
            action: pluto_cli_core::TabAction::Close {
                target: "2".to_string(),
            },
        });
        assert!(closed.ok);
        assert_eq!(app.tabs.len(), 1);
        let last = app.execute_cli_command(pluto_cli_core::CliCommand::Tab {
            action: pluto_cli_core::TabAction::Close {
                target: "1".to_string(),
            },
        });
        assert!(!last.ok);
        assert_eq!(last.output, "cannot close the last tab");
        let missing =
            app.execute_cli_command(pluto_cli_core::CliCommand::Tab {
                action: pluto_cli_core::TabAction::Switch {
                    target: "99".to_string(),
                },
            });
        assert!(!missing.ok);
        assert_eq!(missing.output, "no tab '99'");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record96_bundled_icon_decodes_from_base64() {
        // Record 96: the default tab favicon must not depend on the
        // binary PNG — the snapshot push route is text-only, so the
        // PNG never reaches a fresh checkout (CI doc/clippy/test
        // all died at compile on head `695f67ad`). The base64 text
        // copy is the only source; it must decode to the real
        // 1600x1600 Pluto icon.
        let png = bundled_pluto_icon_png().expect("bundled icon .b64 decodes");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let decoded = decode_image(&png).expect("bundled icon PNG decodes");
        assert_eq!(decoded.width, 1600);
        assert_eq!(decoded.height, 1600);
    }

    #[test]
    fn record94_cli_tab_open_without_url_is_new_tab_page() {
        // Record 94 item 2: the second new-tab path — the
        // DevTools terminal / external CLI `tab open` with no URL
        // used to open the homepage (Google for Joel). Like the
        // "+" button and Ctrl+T, it now opens about:blank with
        // the Pluto icon.
        let (dir, home, mut app) = test_shell("record94-cli-tab-open-blank");
        assert_eq!(app.tabs.len(), 1);
        let opened = app.execute_cli_command(pluto_cli_core::CliCommand::Tab {
            action: pluto_cli_core::TabAction::Open { url: None },
        });
        assert!(opened.ok);
        assert_eq!(app.tabs.len(), 2);
        let tab = app.active();
        assert_eq!(tab.active_url, NEW_TAB_URL);
        assert!(tab.is_new_tab());
        // Address bar empty, ready to type.
        assert_eq!(tab.url_input, "");
        assert_eq!(tab.favicon_id, None);
        assert!(app.default_favicon.is_some());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn new_tab_is_local_page_not_a_load() {
        // Erin 2026-12-16: a new tab must not load about:blank
        // as a page — no pending navigation (so RendererReady
        // flushes no fetch), no loading status/progress, empty
        // address bar. Typing a URL then navigates normally.
        let (dir, home, mut app) = test_shell("new-tab-local-blank");
        let _ = app.update(Message::NewTab);
        let tab = app.active();
        assert_eq!(tab.active_url, NEW_TAB_URL);
        assert!(tab.is_new_tab());
        assert_eq!(tab.url_input, "");
        assert_eq!(tab.title, "New Tab");
        assert!(tab.pending_url.is_none(), "no navigation to flush");
        assert!(tab.progress.is_none(), "no loading progress");
        assert!(
            !tab.status.contains("Loading"),
            "no loading status, got {:?}",
            tab.status
        );
        // Navigating from the blank tab works as usual: with no
        // renderer up yet the URL is held as pending + loading.
        app.commit("https://example.com".to_string());
        let tab = app.active();
        assert_eq!(tab.active_url, "https://example.com");
        assert_eq!(tab.pending_url.as_deref(), Some("https://example.com"));
        assert_eq!(tab.status, "Loading https://example.com…");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    /// Erin 2026-12-23: closing the window must verdict
    /// SUCCESS in erin.sh; a crash before any close must
    /// still verdict FAILED.
    #[test]
    fn teardown_after_user_close_is_success() {
        assert!(teardown_is_success(true), "user close = success");
        assert!(!teardown_is_success(false), "no close = real failure");
    }

    #[test]
    fn wgpu_power_pref_defaults_high_unless_user_set() {
        assert_eq!(wgpu_power_pref_default(None, false), Some("high"));
        assert_eq!(wgpu_power_pref_default(Some("low"), false), None);
        assert_eq!(wgpu_power_pref_default(None, true), None);
    }

    #[test]
    fn first_run_welcome_then_new_tab_default() {
        // Fresh profile: welcome first, seen persisted; next
        // launch opens the new-tab page (default homepage).
        let (dir, home) = with_test_home("first-run-welcome");
        let (app, _) = PlutoBrowser::init(Core::default(), false);
        assert!(app.active().is_welcome(), "first launch: welcome");
        assert_eq!(app.active().title, "Welcome to Pluto");
        assert!(app.active().pending_url.is_none());
        assert!(load_shell_prefs().welcome_seen, "seen persisted");
        let (app2, _) = PlutoBrowser::init(Core::default(), false);
        assert!(app2.active().is_new_tab(), "later launches: new-tab page");
        assert_eq!(app2.active().url_input, "");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn most_visited_top5_and_tile_edit_remove_add() {
        let rec = |url: &str, title: &str| HistoryRecord {
            url: url.to_string(), title: Some(title.to_string()),
        };
        let records = vec![
            rec("https://a.example/", "A"), rec("https://b.example/", "B"),
            rec("https://a.example/", "A"), rec("about:newtab", "skip"),
            rec("https://c.example/", "C"), rec("https://a.example/", "A"),
            rec("https://b.example/", "B"), rec("https://d.example/", "D"),
            rec("https://e.example/", "E"), rec("https://f.example/", "F"),
        ];
        let top = most_visited(&records);
        assert_eq!(top.len(), 5);
        assert_eq!(top[0].1, "https://a.example/");
        assert_eq!(top[1].1, "https://b.example/");

        let (dir, home, mut app) = test_shell("tile-edit-remove");
        // Add via plus-tile form: google.com normalizes.
        let _ = app.update(Message::TileAdd);
        let _ = app.update(Message::TileEditorUrlChanged("google.com".to_string()));
        let _ = app.update(Message::TileEditorSave);
        assert_eq!(app.newtab_tiles.len(), 1);
        assert_eq!(app.newtab_tiles[0].url, "https://google.com");
        assert_eq!(app.newtab_tiles[0].title, "google.com");
        assert!(load_shell_prefs().newtab_tiles.len() == 1, "tile persisted");
        // Edit it, then remove it.
        let _ = app.update(Message::TileEdit("https://google.com".to_string()));
        let _ = app.update(Message::TileEditorTitleChanged("Google".to_string()));
        let _ = app.update(Message::TileEditorSave);
        assert_eq!(app.newtab_tiles[0].title, "Google");
        let _ = app.update(Message::TileRemove("https://google.com".to_string()));
        assert!(app.newtab_tiles.is_empty());
        assert!(app.newtab_removed.contains(&"https://google.com".to_string()));
        assert!(app.display_tiles().len() <= 5);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn prefs_old_homepage_migrates_and_existing_install_skips_welcome() {
        let prefs = parse_shell_prefs(
            "{\"version\":3,\"homepage\":\"https://example.com\"}");
        assert_eq!(prefs.homepage, NEW_TAB_URL);
        assert!(prefs.welcome_seen, "existing install: no welcome");
        assert!(!ShellPrefs::default().welcome_seen, "fresh: welcome");
    }

    #[test]
    fn record94_cli_tab_open_with_url_keeps_url() {
        // Record 94 item 2: `tab open <url>` still opens exactly
        // the URL given — only the no-URL default changed.
        let (dir, home, mut app) = test_shell("record94-cli-tab-open-url");
        let opened = app.execute_cli_command(pluto_cli_core::CliCommand::Tab {
            action: pluto_cli_core::TabAction::Open {
                url: Some("https://example.com".to_string()),
            },
        });
        assert!(opened.ok);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active().active_url, "https://example.com");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_bookmark_and_history_commands() {
        // Stage 21: `bookmark add` bookmarks the current
        // page, `bookmark list` shows it, `bookmark remove`
        // drops it (twice is an error); `history` is empty
        // in a fresh profile.
        let (dir, home, mut app) = test_shell("terminal-bookmark");
        let url = app.active().active_url.clone();
        let added = app.execute_cli_command(pluto_cli_core::CliCommand::Bookmark {
            action: pluto_cli_core::BookmarkAction::Add {
                url: None,
                title: vec![],
            },
        });
        assert!(added.ok);
        assert!(added.output.contains("bookmarked: Example Domain"));
        let listed =
            app.execute_cli_command(pluto_cli_core::CliCommand::Bookmark {
                action: pluto_cli_core::BookmarkAction::List,
            });
        assert!(listed.ok);
        assert!(listed.output.contains(&url));
        let removed =
            app.execute_cli_command(pluto_cli_core::CliCommand::Bookmark {
                action: pluto_cli_core::BookmarkAction::Remove { url: url.clone() },
            });
        assert!(removed.ok);
        let gone = app.execute_cli_command(pluto_cli_core::CliCommand::Bookmark {
            action: pluto_cli_core::BookmarkAction::Remove { url: url.clone() },
        });
        assert!(!gone.ok);
        assert_eq!(gone.output, format!("no bookmark for {url}"));
        let history = app.execute_cli_command(pluto_cli_core::CliCommand::History {
            n: None,
        });
        assert!(history.ok);
        assert_eq!(history.output, "no history yet");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_network_and_console_clear() {
        // Stage 21: `network clear` reports how many records
        // it dropped and empties the tab's log; `console
        // clear` empties the tab's console lines.
        let (dir, home, mut app) = test_shell("terminal-clear");
        let tab_id = app.active().id;
        app.broker.seed_network_record(finished_network_record(
            1,
            tab_id,
            "https://example.com/a.js",
            Destination::Script,
        ));
        app.broker.seed_network_record(finished_network_record(
            2,
            tab_id,
            "https://example.com/b.css",
            Destination::Stylesheet,
        ));
        let cleared = app.execute_cli_command(pluto_cli_core::CliCommand::Network {
            action: pluto_cli_core::NetworkAction::Clear,
        });
        assert!(cleared.ok);
        assert_eq!(cleared.output, "network log cleared (2 records)");
        assert!(app.broker.network_records(tab_id).is_empty());
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::ConsoleLines {
                lines: vec![("log".to_string(), "hello".to_string())],
            },
        ));
        assert_eq!(app.active().console_lines.len(), 1);
        let console = app.execute_cli_command(pluto_cli_core::CliCommand::Console {
            action: pluto_cli_core::ConsoleAction::Clear,
        });
        assert!(console.ok);
        assert_eq!(console.output, "console cleared");
        assert!(app.active().console_lines.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_js_echoes_to_console_and_version_reports() {
        // Stage 21: `js` echoes `> source` into the tab's
        // console lines (the result lands in the Console tab
        // via `DevToolsEvalResult`, as for the REPL) and an
        // empty `js` is an error; `version` names the crate
        // version and the IPC protocol.
        let (dir, home, mut app) = test_shell("terminal-js");
        let js = app.execute_cli_command(pluto_cli_core::CliCommand::Js {
            code: vec!["1".to_string(), "+".to_string(), "2".to_string()],
        });
        assert!(js.ok);
        assert!(js.output.contains("Console tab"));
        assert_eq!(
            app.active().console_lines.last(),
            Some(&(String::new(), "> 1 + 2".to_string()))
        );
        let empty = app.execute_cli_command(pluto_cli_core::CliCommand::Js {
            code: vec![],
        });
        assert!(!empty.ok);
        assert_eq!(empty.output, "js: nothing to evaluate");
        let version = app.execute_cli_command(pluto_cli_core::CliCommand::Version);
        assert!(version.ok);
        assert!(version.output.contains(env!("CARGO_PKG_VERSION")));
        // The IPC protocol version (Record 172 bumped it 29 ->
        // 30: the capture channel, appended last so existing
        // postcard discriminants never move).
        assert!(version.output.contains(&pluto_ipc::PROTOCOL_VERSION.to_string()));
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_go_navigates_like_the_address_bar() {
        // Stage 21: `go` commits the navigation the address
        // bar would — a URL sets the tab's URL and title, and
        // the worker is not running in the test shell, so no
        // fetch starts (the tab just reports Loading).
        let (dir, home, mut app) = test_shell("terminal-go");
        let outcome = app.execute_cli_command(pluto_cli_core::CliCommand::Go {
            target: vec!["https://example.com".to_string()],
        });
        assert!(outcome.ok);
        assert_eq!(outcome.output, "navigating to https://example.com");
        assert_eq!(app.active().active_url, "https://example.com");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_submit_runs_version_help_and_unknown() {
        // Stage 21: submitting in the terminal echoes `$ line`,
        // clears the input, records history, and prints the
        // command's output — clap's help for `help`, clap's
        // error for an unknown command (`archive` is not one).
        let (dir, home, mut app) = test_shell("terminal-submit");
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsView(DevToolsView::Terminal));
        let _ = app.update(Message::TerminalInputChanged("version".to_string()));
        let _ = app.update(Message::TerminalSubmit);
        let panel = app.devtools_panel.as_ref().unwrap();
        assert_eq!(panel.terminal_input, "");
        assert_eq!(panel.terminal_history, vec!["version".to_string()]);
        assert_eq!(panel.terminal_lines[0], "$ version");
        assert!(panel.terminal_lines[1].contains(&format!("pluto {}", env!("CARGO_PKG_VERSION"))));
        let _ = app.update(Message::TerminalInputChanged("archive".to_string()));
        let _ = app.update(Message::TerminalSubmit);
        let lines = app
            .devtools_panel
            .as_ref()
            .unwrap()
            .terminal_lines
            .join("\n");
        assert!(
            lines.contains("unrecognized subcommand 'archive'"),
            "archive is not a command: {lines}"
        );
        let _ = app.update(Message::TerminalInputChanged("help".to_string()));
        let _ = app.update(Message::TerminalSubmit);
        let lines = app
            .devtools_panel
            .as_ref()
            .unwrap()
            .terminal_lines
            .join("\n");
        assert!(lines.contains("Usage:"), "help prints clap usage");
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_blocker_refresh_reports_when_done() {
        // M10 Rec 1: `blocker refresh` answers "refreshing…"
        // at once (the fetch is async) and the completion
        // message prints the per-list summary into the terminal
        // — here simulated directly, since the test shell never
        // runs the returned task.
        let (dir, home, mut app) = test_shell("terminal-blocker");
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsView(DevToolsView::Terminal));
        let _ = app.update(Message::TerminalInputChanged(
            "blocker refresh".to_string(),
        ));
        let _ = app.update(Message::TerminalSubmit);
        let lines = app
            .devtools_panel
            .as_ref()
            .unwrap()
            .terminal_lines
            .join("\n");
        assert!(lines.contains("$ blocker refresh"), "{lines}");
        assert!(
            lines.contains("refreshing tracker lists"),
            "the async answer, not a result yet: {lines}"
        );
        // No profile list dir in the test home.
        let _ = app.update(Message::BlockerRefreshDone(None));
        let lines = app
            .devtools_panel
            .as_ref()
            .unwrap()
            .terminal_lines
            .join("\n");
        assert!(
            lines.contains("blocker refresh: no profile list dir"),
            "{lines}"
        );
        // A real outcome: one list updated, one skipped as
        // recent — the summary line carries both.
        let outcome = pluto_net::RefreshOutcome {
            results: vec![
                pluto_net::blocker::ListRefresh {
                    source: pluto_net::blocker::ListSource::EasyList,
                    status: pluto_net::blocker::RefreshStatus::Updated,
                    reason: None,
                },
                pluto_net::blocker::ListRefresh {
                    source: pluto_net::blocker::ListSource::EasyPrivacy,
                    status: pluto_net::blocker::RefreshStatus::SkippedRecent,
                    reason: None,
                },
            ],
        };
        let _ = app.update(Message::BlockerRefreshDone(Some(outcome)));
        let lines = app
            .devtools_panel
            .as_ref()
            .unwrap()
            .terminal_lines
            .join("\n");
        assert!(
            lines.contains("blocker refresh: EasyList: updated; EasyPrivacy: skipped (recent)"),
            "{lines}"
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn terminal_tab_completion_and_history_walk() {
        // Stage 21: Tab completes a single candidate (plus a
        // space) and completes the common prefix of several
        // while listing them; Up/Down walk the submitted
        // history, and past the newest entry the input clears.
        let (dir, home, mut app) = test_shell("terminal-complete");
        let _ = app.update(Message::ShowDevTools);
        let _ = app.update(Message::DevToolsView(DevToolsView::Terminal));
        let _ = app.update(Message::TerminalInputChanged("th".to_string()));
        let _ = app.terminal_complete_tab();
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().terminal_input,
            "theme "
        );
        let _ = app.update(Message::TerminalInputChanged("ta".to_string()));
        let _ = app.terminal_complete_tab();
        let panel = app.devtools_panel.as_ref().unwrap();
        assert_eq!(panel.terminal_input, "tab");
        assert_eq!(
            panel.terminal_lines.last().unwrap(),
            "tab  tab close  tab list  tab open  tab switch"
        );
        let _ = app.update(Message::TerminalInputChanged("version".to_string()));
        let _ = app.update(Message::TerminalSubmit);
        let _ = app.update(Message::TerminalInputChanged("theme dark".to_string()));
        let _ = app.update(Message::TerminalSubmit);
        app.terminal_history_step(-1);
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().terminal_input,
            "theme dark"
        );
        app.terminal_history_step(-1);
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().terminal_input,
            "version"
        );
        app.terminal_history_step(1);
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().terminal_input,
            "theme dark"
        );
        app.terminal_history_step(1);
        assert_eq!(
            app.devtools_panel.as_ref().unwrap().terminal_input,
            ""
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn devtools_stack_frames_parse() {
        // Stage 21: a JS exception string splits into its
        // message and structured frames — named frames carry
        // the function, bare `file:line:col` frames do not,
        // and unparseable lines are dropped (the caller
        // renders the raw string when no frame parses).
        let (message, frames) = parse_stack_frames(
            "JS exception: Error: boom\n at f (https://example.com/app.js:10:5)\n at g (https://example.com/app.js:20:3)",
        );
        assert_eq!(message, "Error: boom");
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].function.as_deref(), Some("f"));
        assert_eq!(frames[0].file, "https://example.com/app.js");
        assert_eq!((frames[0].line, frames[0].col), (10, 5));
        assert_eq!(frames[1].function.as_deref(), Some("g"));
        assert_eq!((frames[1].line, frames[1].col), (20, 3));
        let (message, frames) =
            parse_stack_frames("Error: x\n at https://example.com/b.js:1:2");
        assert_eq!(message, "Error: x");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].function, None);
        assert_eq!(frames[0].file, "https://example.com/b.js");
        let (message, frames) = parse_stack_frames("Error: x\n at ???");
        assert_eq!(message, "Error: x");
        assert!(frames.is_empty());
    }

    #[test]
    fn prefs_devtools_height_and_view_round_trip() {
        // Stage 21: preferences.json is version 3 — the
        // DevTools height fraction and view round-trip, and
        // the defaults are the 45% height and the Elements
        // view.
        let (dir, home, _app) = test_shell("prefs-devtools");
        assert_eq!(
            ShellPrefs::default().devtools_height_frac,
            DEVTOOLS_HEIGHT_DEFAULT_FRAC
        );
        assert_eq!(ShellPrefs::default().devtools_view, DevToolsView::Elements);
        save_shell_prefs(&mut ShellPrefs {
            devtools_height_frac: 0.6,
            devtools_view: DevToolsView::Terminal,
            ..ShellPrefs::default()
        });
        let loaded = load_shell_prefs();
        assert_eq!(loaded.devtools_height_frac, 0.6);
        assert_eq!(loaded.devtools_view, DevToolsView::Terminal);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record135_resolve_window_restore() {
        // Record 135: the startup restore resolution, pure —
        // no display needed.
        let monitor = Some((1920.0, 1080.0));
        // No saved geometry → maximised.
        assert_eq!(
            resolve_window_restore(None, monitor),
            WindowRestore::Maximized
        );
        // A maximised window reopens maximised, whatever the rect.
        assert_eq!(
            resolve_window_restore(
                Some(WindowGeometry {
                    width: 800.0,
                    height: 600.0,
                    position: Some((100.0, 100.0)),
                    maximized: true,
                }),
                monitor
            ),
            WindowRestore::Maximized
        );
        // A sane rect on the same monitor comes back unchanged.
        assert_eq!(
            resolve_window_restore(
                Some(WindowGeometry {
                    width: 1280.0,
                    height: 800.0,
                    position: Some((100.0, 120.0)),
                    maximized: false,
                }),
                monitor
            ),
            WindowRestore::Rect {
                position: Some((100.0, 120.0)),
                size: (1280.0, 800.0),
            }
        );
        // A rect bigger than the monitor clamps to it.
        assert_eq!(
            resolve_window_restore(
                Some(WindowGeometry {
                    width: 2560.0,
                    height: 1600.0,
                    position: Some((0.0, 0.0)),
                    maximized: false,
                }),
                monitor
            ),
            WindowRestore::Rect {
                position: Some((0.0, 0.0)),
                size: (1920.0, 1080.0),
            }
        );
        // Fully off-screen (the monitor it was on is gone) →
        // maximised.
        assert_eq!(
            resolve_window_restore(
                Some(WindowGeometry {
                    width: 1280.0,
                    height: 800.0,
                    position: Some((3000.0, 0.0)),
                    maximized: false,
                }),
                monitor
            ),
            WindowRestore::Maximized
        );
        // Partly off-screen pulls back until 100 px overlap.
        assert_eq!(
            resolve_window_restore(
                Some(WindowGeometry {
                    width: 1280.0,
                    height: 800.0,
                    position: Some((1850.0, 100.0)),
                    maximized: false,
                }),
                monitor
            ),
            WindowRestore::Rect {
                position: Some((1820.0, 100.0)),
                size: (1280.0, 800.0),
            }
        );
        // Degenerate sizes → maximised.
        for (width, height) in [
            (0.0, 800.0),
            (1280.0, 0.0),
            (100.0, 800.0),
            (f32::NAN, 800.0),
        ] {
            assert_eq!(
                resolve_window_restore(
                    Some(WindowGeometry {
                        width,
                        height,
                        position: Some((0.0, 0.0)),
                        maximized: false,
                    }),
                    monitor
                ),
                WindowRestore::Maximized,
                "degenerate {width}x{height} must maximise"
            );
        }
        // No monitor info: a sane rect is trusted as-is.
        assert_eq!(
            resolve_window_restore(
                Some(WindowGeometry {
                    width: 1280.0,
                    height: 800.0,
                    position: Some((100.0, 100.0)),
                    maximized: false,
                }),
                None
            ),
            WindowRestore::Rect {
                position: Some((100.0, 100.0)),
                size: (1280.0, 800.0),
            }
        );
        // No position (Wayland): size-only restore.
        assert_eq!(
            resolve_window_restore(
                Some(WindowGeometry {
                    width: 1280.0,
                    height: 800.0,
                    position: None,
                    maximized: false,
                }),
                monitor
            ),
            WindowRestore::Rect {
                position: None,
                size: (1280.0, 800.0),
            }
        );
    }

    #[test]
    fn record135_window_geometry_round_trips_in_prefs() {
        // Record 135: the geometry rides in preferences.json
        // alongside the other shell prefs, survives a reload,
        // and is absent (not an error) in old files.
        let (dir, home, _app) = test_shell("record135-geometry");
        assert_eq!(load_shell_prefs().window_geometry, None);
        let geometry = WindowGeometry {
            width: 1280.0,
            height: 800.0,
            position: Some((100.0, 120.0)),
            maximized: false,
        };
        save_shell_prefs(&mut ShellPrefs {
            window_geometry: Some(geometry),
            ..ShellPrefs::default()
        });
        assert_eq!(load_shell_prefs().window_geometry, Some(geometry));
        // A maximised window round-trips as maximised.
        save_shell_prefs(&mut ShellPrefs {
            window_geometry: Some(WindowGeometry {
                maximized: true,
                ..geometry
            }),
            ..ShellPrefs::default()
        });
        assert_eq!(
            load_shell_prefs().window_geometry,
            Some(WindowGeometry {
                maximized: true,
                ..geometry
            })
        );
        // A hand-written file without the key loads as None —
        // old prefs files keep working.
        std::fs::write(
            shell_prefs_file().expect("temp HOME has a profile dir"),
            "{\"version\":3,\"show_bookmarks_bar\":true}",
        )
        .unwrap();
        assert_eq!(load_shell_prefs().window_geometry, None);
        // A corrupt geometry object is ignored, not fatal.
        std::fs::write(
            shell_prefs_file().expect("temp HOME has a profile dir"),
            "{\"version\":3,\"window_geometry\":{\"width\":\"wide\"}}",
        )
        .unwrap();
        assert_eq!(load_shell_prefs().window_geometry, None);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record135_window_events_track_geometry_for_save() {
        // Record 135: resize/move events update the tracked
        // geometry and mark it dirty for the debounced save.
        // The delayed save task itself is dropped here — the
        // round-trip to `is_maximized` needs a live window.
        let (dir, home, mut app) = test_shell("record135-track");
        assert!(!app.geometry_dirty);
        let _ = app.update(Message::WindowResized(1280.0, 800.0));
        assert_eq!(app.window_size, (1280.0, 800.0));
        assert!(app.geometry_dirty);
        let _ = app.update(Message::WindowMoved(100.0, 120.0));
        assert_eq!(app.window_position, Some((100.0, 120.0)));
        assert!(app.geometry_dirty);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    // Record 125 (M10 Rec 3): the sandbox state derivation, the
    // event log, and the shell-side handling of `SandboxReport`,
    // `RendererMode`, and `RendererCrashed`.

    #[test]
    fn record179_sandbox_log_mode_suffix_is_explicit() {
        let mut tab = Tab::new(0, "https://example.com/".to_string());
        tab.sandbox_layers = vec![("seccomp".to_string(), true)];
        // LOG mode reported: expected failure, named as such.
        tab.sandbox_self_test = vec![
            ("seccomp-ptrace".to_string(), false),
            ("seccomp-log-mode".to_string(), true),
            ("seccomp-mode=2".to_string(), true),
        ];
        assert_eq!(
            tab.sandbox_status_suffix().as_deref(),
            Some("sandbox LOG mode (PLUTO_SANDBOX_LOG=1): seccomp logging, not enforcing")
        );
        // No log mode (Joel's box): the failure stays a failure.
        tab.sandbox_self_test = vec![
            ("seccomp-ptrace".to_string(), false),
            ("seccomp-mode=2".to_string(), true),
            ("seccomp-ptrace-errno=0".to_string(), true),
        ];
        assert_eq!(
            tab.sandbox_status_suffix().as_deref(),
            Some("sandbox self-test failed: seccomp-ptrace")
        );
    }

    #[test]
    fn record179_typed_address_survives_and_enter_fallback_navigates() {
        let (dir, home, mut app) = test_shell("record179-nav");
        let _ = app.update(Message::UrlChanged("digg.com".to_string()));
        assert!(app.active().url_input_dirty);
        // Enter captured elsewhere (focus lost): still navigates.
        let _ = app.update(Message::AddressEnterFallback);
        assert_eq!(app.active().active_url, "https://digg.com");
        assert!(!app.active().url_input_dirty);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record125_sandbox_state_derivation() {
        let mut tab = Tab::new(0, "https://example.com/".to_string());
        assert_eq!(tab.sandbox_state(), SandboxState::Unknown);
        assert_eq!(tab.sandbox_status_suffix(), None);
        // All layers + self-test ok: sandboxed, nothing to show.
        tab.sandbox_layers = vec![
            ("user-namespace".to_string(), true),
            ("chroot".to_string(), true),
            ("seccomp".to_string(), true),
        ];
        tab.sandbox_self_test = vec![
            ("fs-etc-passwd".to_string(), true),
            ("seccomp-ptrace".to_string(), true),
        ];
        assert_eq!(tab.sandbox_state(), SandboxState::Sandboxed);
        assert_eq!(tab.sandbox_status_suffix(), None);
        // One load-bearing layer off: degraded, suffix names it.
        tab.sandbox_layers = vec![
            ("user-namespace".to_string(), true),
            ("chroot".to_string(), false),
            ("seccomp".to_string(), true),
        ];
        assert_eq!(tab.sandbox_state(), SandboxState::Degraded);
        assert_eq!(
            tab.sandbox_status_suffix().as_deref(),
            Some("sandbox degraded: chroot OFF")
        );
        // The escape hatch: disabled, even with nothing else off
        // — and the self-test is empty there (nothing to test).
        tab.sandbox_layers = vec![("sandbox-disabled".to_string(), false)];
        tab.sandbox_self_test = Vec::new();
        assert_eq!(tab.sandbox_state(), SandboxState::Disabled);
        assert_eq!(
            tab.sandbox_status_suffix().as_deref(),
            Some("sandbox DISABLED — renderer unconfined")
        );
        // Layers ok but a probe failed: the sandbox cannot be
        // trusted, whatever the layers say.
        tab.sandbox_layers = vec![
            ("user-namespace".to_string(), true),
            ("chroot".to_string(), true),
            ("seccomp".to_string(), true),
        ];
        tab.sandbox_self_test = vec![
            ("fs-etc-passwd".to_string(), true),
            ("seccomp-ptrace".to_string(), false),
        ];
        assert_eq!(tab.sandbox_state(), SandboxState::SelfTestFailed);
        assert_eq!(
            tab.sandbox_status_suffix().as_deref(),
            Some("sandbox self-test failed: seccomp-ptrace")
        );
        // In-process beats everything but death.
        tab.renderer_in_process = true;
        assert_eq!(tab.sandbox_state(), SandboxState::InProcess);
        assert_eq!(
            tab.sandbox_status_suffix().as_deref(),
            Some("renderer running in-process (unsandboxed)")
        );
        // Dead beats in-process — and has no suffix, because the
        // status line already says the tab is dead.
        tab.dead = true;
        assert_eq!(tab.sandbox_state(), SandboxState::Dead);
        assert_eq!(tab.sandbox_status_suffix(), None);
    }

    #[test]
    fn record125_sandbox_event_log_caps_at_eight() {
        let mut tab = Tab::new(0, "https://example.com/".to_string());
        for i in 0..12 {
            tab.record_sandbox_event(SandboxEvent::RendererCrashed {
                reason: format!("crash {i}"),
            });
        }
        assert_eq!(tab.sandbox_events.len(), 8);
        assert_eq!(
            tab.sandbox_events[0],
            SandboxEvent::RendererCrashed {
                reason: "crash 4".to_string()
            },
            "oldest events evict first"
        );
        assert_eq!(
            tab.sandbox_events[7],
            SandboxEvent::RendererCrashed {
                reason: "crash 11".to_string()
            },
            "latest event is kept"
        );
    }

    #[test]
    fn record125_sandbox_report_drives_status_and_events() {
        let (dir, home, mut app) = test_shell("record125-sandbox-report");
        let tab_id = app.active().id;
        // Degraded report: status names the layer, event recorded.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::SandboxReport {
                layers: vec![
                    ("user-namespace".to_string(), true),
                    ("chroot".to_string(), false),
                    ("seccomp".to_string(), true),
                ],
                self_test: vec![("fs-etc-passwd".to_string(), true)],
            },
        ));
        assert!(
            app.active().status.contains("Sandbox degraded: chroot OFF"),
            "status: {}",
            app.active().status
        );
        assert!(
            app.active().sandbox_events.contains(&SandboxEvent::Degraded {
                off: vec!["chroot".to_string()]
            }),
            "events: {:?}",
            app.active().sandbox_events
        );
        assert_eq!(app.active().sandbox_state(), SandboxState::Degraded);
        // Self-test failure beats a clean layer set.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::SandboxReport {
                layers: vec![
                    ("user-namespace".to_string(), true),
                    ("chroot".to_string(), true),
                    ("seccomp".to_string(), true),
                ],
                self_test: vec![
                    ("fs-etc-passwd".to_string(), true),
                    ("seccomp-ptrace".to_string(), false),
                ],
            },
        ));
        assert!(
            app.active()
                .status
                .contains("Sandbox self-test failed: seccomp-ptrace"),
            "status: {}",
            app.active().status
        );
        assert_eq!(
            app.active().sandbox_state(),
            SandboxState::SelfTestFailed
        );
        // Escape hatch: disabled, even though nothing else is off.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::SandboxReport {
                layers: vec![("sandbox-disabled".to_string(), false)],
                self_test: vec![],
            },
        ));
        assert_eq!(app.active().sandbox_state(), SandboxState::Disabled);
        assert!(
            app.active()
                .sandbox_events
                .contains(&SandboxEvent::SandboxDisabled),
            "events: {:?}",
            app.active().sandbox_events
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record125_renderer_mode_marks_tab_in_process() {
        let (dir, home, mut app) = test_shell("record125-renderer-mode");
        let tab_id = app.active().id;
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::RendererMode { in_process: true },
        ));
        assert!(app.active().renderer_in_process);
        assert_eq!(app.active().sandbox_state(), SandboxState::InProcess);
        assert!(
            app.active().status.contains("in-process"),
            "status: {}",
            app.active().status
        );
        assert!(
            app.active()
                .sandbox_events
                .contains(&SandboxEvent::InProcessFallback),
            "events: {:?}",
            app.active().sandbox_events
        );
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }

    #[test]
    fn record125_crash_watchdog_and_respawn_events() {
        let (dir, home, mut app) = test_shell("record125-crash-events");
        let tab_id = app.active().id;
        // Watchdog kill: its own event, distinct from a crash.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::RendererCrashed {
                reason: "renderer unresponsive (watchdog: no heartbeat or progress for 30s)"
                    .to_string(),
            },
        ));
        assert!(
            app.active()
                .sandbox_events
                .iter()
                .any(|e| matches!(e, SandboxEvent::WatchdogKill { .. })),
            "events: {:?}",
            app.active().sandbox_events
        );
        // Plain crash: its own event, with the reason kept.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::RendererCrashed {
                reason: "renderer exited".to_string(),
            },
        ));
        assert!(
            app.active().sandbox_events.iter().any(|e| matches!(
                e,
                SandboxEvent::RendererCrashed { reason }
                    if reason == "renderer exited"
            )),
            "events: {:?}",
            app.active().sandbox_events
        );
        // A fresh all-ok report while crashed: respawn recorded,
        // state back to sandboxed.
        let _ = app.update(Message::RendererEvent(
            tab_id,
            RendererToBrowser::SandboxReport {
                layers: vec![
                    ("user-namespace".to_string(), true),
                    ("chroot".to_string(), true),
                    ("seccomp".to_string(), true),
                ],
                self_test: vec![
                    ("fs-etc-passwd".to_string(), true),
                    ("seccomp-ptrace".to_string(), true),
                ],
            },
        ));
        assert!(
            app.active()
                .sandbox_events
                .iter()
                .any(|e| matches!(e, SandboxEvent::RendererRespawned)),
            "events: {:?}",
            app.active().sandbox_events
        );
        assert_eq!(app.active().sandbox_state(), SandboxState::Sandboxed);
        let _ = std::fs::remove_dir_all(&dir);
        restore_test_home(home);
    }
}
