//! The browser command line, stage 21 (M9 stage 6): the Unix
//! socket listener the external `pluto` binary talks to, plus the
//! ONE shared execution handler the in-app DevTools terminal and
//! the socket both run — so a command does the same thing however
//! it arrives.
//!
//! Socket: `~/.pluto/pluto.sock` (never /tmp — wiped on reboot,
//! instances collide). A second Pluto that finds a live socket
//! owner logs and carries on without a listener; a stale socket
//! (no owner) is unlinked and rebound. The listener is a plain
//! std thread: it never touches shell state directly — it sends
//! each request over a tokio mpsc channel, the shell's
//! subscription turns it into `Message::CliRequest`, and the
//! shell answers on the per-request std mpsc channel the
//! envelope carries. The response channel is std (Clone), not a
//! tokio oneshot (not Clone) — `Message` derives Clone, so a
//! oneshot sender could not ride a message at all.
//!
//! The command list is an allow-list over things the shell
//! already does (see `pluto_cli_core::CliCommand`). There is no
//! arbitrary OS exec, no shell-out, and no `archive` command:
//! capture needs the M10 capture-tab wiring, so it is omitted
//! entirely rather than shipped as a dead stub.

use crate::{Message, PlutoBrowser, ThemePref, page};
use crate::bookmarks::save_bookmarks;
use crate::history::load_history;
use pluto_cli_core::{
    BlockerAction, BookmarkAction, CanvasAction, CliCommand, CliRequest, CliResponse,
    ConsoleAction, DevToolsAction, ExtAction, NetworkAction, TabAction, ThemeMode,
    cli_socket_path,
};
use cosmic::Application as _;
use cosmic::app::Task;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::time::Duration;

/// One command from the socket, plus where to send the answer.
/// std mpsc: Clone, so it can ride `Message::CliRequest`.
#[derive(Debug, Clone)]
pub struct CliEnvelope {
    pub request: CliRequest,
    pub respond_to: std::sync::mpsc::Sender<CliResponse>,
}

/// The shell-side receiver for socket commands, created once in
/// [`start_cli_listener`] and read by [`cli_request_stream`].
/// A tokio Mutex: the stream holds it across `recv().await`, and
/// there is only ever one consumer stream (subscription id `()`).
static CLI_RX: std::sync::OnceLock<
    Arc<tokio::sync::Mutex<tokio::sync::mpsc::Receiver<CliEnvelope>>>,
> = std::sync::OnceLock::new();

/// Start the CLI socket listener, once per process (idempotent —
/// `init()` runs once per test shell too). A listener that cannot
/// bind (a second Pluto, no HOME) logs and leaves the shell
/// without a listener instead of failing startup.
pub fn start_cli_listener() {
    let _ = CLI_RX.get_or_init(|| {
        let (tx, rx) = tokio::sync::mpsc::channel::<CliEnvelope>(32);
        std::thread::spawn(move || cli_listener_loop(tx));
        Arc::new(tokio::sync::Mutex::new(rx))
    });
}

/// The subscription stream for socket commands: each envelope
/// becomes one `Message::CliRequest` for the shell to execute.
pub fn cli_request_stream(
) -> impl cosmic::iced::futures::stream::Stream<Item = Message> {
    use cosmic::iced::futures::SinkExt as _;
    cosmic::iced::stream::channel(100, async move |mut output| {
        let Some(rx) = CLI_RX.get() else {
            return;
        };
        loop {
            let envelope = {
                let mut guard = rx.lock().await;
                guard.recv().await
            };
            match envelope {
                Some(envelope) => {
                    if output.send(Message::CliRequest(envelope)).await.is_err() {
                        break;
                    }
                }
                None => break,
            }
        }
    })
}

/// Bind the socket (unlinking a stale one, deferring to a live
/// owner) and serve one thread per connection, JSON-lines.
fn cli_listener_loop(tx: tokio::sync::mpsc::Sender<CliEnvelope>) {
    let Some(path) = cli_socket_path() else {
        eprintln!("[pluto] no HOME: CLI socket disabled");
        return;
    };
    if let Some(dir) = path.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        eprintln!(
            "[pluto] cannot create the CLI socket dir {} ({e})",
            dir.display()
        );
        return;
    }
    // A live owner answers a connect — defer to it (a second
    // Pluto). A refused connect means a stale socket file: unlink
    // and bind. Any other connect error is treated as "no owner"
    // too — the bind below is the real arbiter.
    if UnixStream::connect(&path).is_ok() {
        eprintln!(
            "[pluto] another Pluto owns the CLI socket ({}); this instance listens on none",
            path.display()
        );
        return;
    }
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!(
                "[pluto] cannot bind the CLI socket {} ({e}); the external CLI will not work",
                path.display()
            );
            return;
        }
    };
    eprintln!("[pluto] CLI socket listening on {}", path.display());
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let tx = tx.clone();
                std::thread::spawn(move || cli_connection_loop(stream, tx));
            }
            Err(e) => {
                eprintln!("[pluto] CLI accept failed ({e})");
            }
        }
    }
}

/// One socket connection: read JSON-lines requests, forward each
/// to the shell, write the answer back. A request the shell does
/// not answer in 10 s gets an error instead of hanging the
/// external binary forever.
fn cli_connection_loop(
    stream: UnixStream,
    tx: tokio::sync::mpsc::Sender<CliEnvelope>,
) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(stream) => stream,
        Err(e) => {
            eprintln!("[pluto] CLI connection: cannot clone the stream ({e})");
            return;
        }
    });
    let mut writer = stream;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) => {
                eprintln!("[pluto] CLI connection: read failed ({e})");
                return;
            }
        }
        let request: CliRequest = match serde_json::from_str(line.trim()) {
            Ok(request) => request,
            Err(e) => {
                let _ = writer.write_all(
                    CliResponse {
                        id: 0,
                        ok: false,
                        output: format!("bad request: {e}\n"),
                    }
                    .to_line()
                    .as_bytes(),
                );
                continue;
            }
        };
        let (respond_tx, respond_rx) = std::sync::mpsc::channel::<CliResponse>();
        let envelope = CliEnvelope {
            request: request.clone(),
            respond_to: respond_tx,
        };
        if tx.blocking_send(envelope).is_err() {
            return;
        }
        let id = request.id;
        match respond_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(response) => {
                if writer.write_all(response.to_line().as_bytes()).is_err() {
                    return;
                }
            }
            Err(_) => {
                let _ = writer.write_all(
                    CliResponse {
                        id,
                        ok: false,
                        output: "timed out waiting for the browser\n".to_string(),
                    }
                    .to_line()
                    .as_bytes(),
                );
                return;
            }
        }
    }
}

// ------------------------------------------------------------------ executor

/// One executed command's answer: whether it worked, the text to
/// show (the terminal prints it either way; the socket maps
/// `ok: false` to a failing exit), and any iced task the command
/// produced (the theme command's `set_theme`, mostly).
pub struct CliOutcome {
    pub ok: bool,
    pub output: String,
    pub task: Task<Message>,
}

impl CliOutcome {
    fn ok(output: String) -> Self {
        Self {
            ok: true,
            output,
            task: Task::none(),
        }
    }

    fn err(output: String) -> Self {
        Self {
            ok: false,
            output,
            task: Task::none(),
        }
    }
}

impl PlutoBrowser {
    /// Execute one CLI command, from either front-end. Every arm
    /// wraps an existing shell method — the same code the buttons,
    /// the menu, and the address bar run — so the terminal and the
    /// socket can never do something the UI cannot.
    pub fn execute_cli_command(&mut self, command: CliCommand) -> CliOutcome {
        match command {
            CliCommand::Theme { mode } => {
                let pref = match mode {
                    ThemeMode::Light => ThemePref::Light,
                    ThemeMode::Dark => ThemePref::Dark,
                    ThemeMode::System => ThemePref::System,
                };
                let changed = pref != self.theme_pref;
                self.theme_pref = pref;
                self.save_prefs();
                let task = self.apply_theme_pref();
                CliOutcome {
                    ok: true,
                    output: if changed {
                        format!("theme: {}", pref.key())
                    } else {
                        format!("theme: {} (unchanged)", pref.key())
                    },
                    task,
                }
            }
            CliCommand::Go { target } => {
                let input = target.join(" ");
                CliOutcome::ok(self.navigate_input(input))
            }
            CliCommand::Tab { action } => match action {
                TabAction::List => CliOutcome::ok(self.tab_list()),
                TabAction::Switch { target } => match self.resolve_tab(&target) {
                    Some(index) => {
                        if index == self.active_tab {
                            CliOutcome::ok(format!(
                                "already on tab {}: {}",
                                index + 1,
                                self.tabs[index].title
                            ))
                        } else {
                            self.activate_tab(index);
                            CliOutcome::ok(format!(
                                "tab {}: {}",
                                index + 1,
                                self.tabs[index].title
                            ))
                        }
                    }
                    None => CliOutcome::err(format!("no tab '{target}'")),
                },
                TabAction::Close { target } => match self.resolve_tab(&target) {
                    Some(index) => {
                        if self.tabs.len() <= 1 {
                            CliOutcome::err("cannot close the last tab".to_string())
                        } else {
                            let title = self.tabs[index].title.clone();
                            self.close_tab(index);
                            CliOutcome::ok(format!("closed tab: {title}"))
                        }
                    }
                    None => CliOutcome::err(format!("no tab '{target}'")),
                },
                TabAction::Open { url } => {
                    // Record 94: a bare `tab open` opens a blank
                    // tab, like the "+" button and Ctrl+T — the
                    // homepage is for startup and the empty
                    // address bar, not for new tabs.
                    let url = url.unwrap_or_else(|| "about:blank".to_string());
                    self.new_tab(url.clone());
                    CliOutcome::ok(format!(
                        "opened tab {}: {}",
                        self.tabs.len(),
                        self.tabs[self.active_tab].title
                    ))
                }
            },
            CliCommand::Canvas { action } => match action {
                // Record 144 (M10 Rec 8): the spatial canvas
                // commands — the same open/close the hamburger
                // menu's "Canvas" entry and Escape run.
                CanvasAction::Open => {
                    self.open_canvas();
                    CliOutcome::ok("canvas open".to_string())
                }
                CanvasAction::Close => {
                    self.close_canvas();
                    CliOutcome::ok("canvas closed".to_string())
                }
            },
            CliCommand::Bookmark { action } => match action {
                BookmarkAction::List => {
                    let bookmarks = self.bookmarks.bookmarks();
                    if bookmarks.is_empty() {
                        CliOutcome::ok("no bookmarks yet".to_string())
                    } else {
                        CliOutcome::ok(
                            bookmarks
                                .iter()
                                .map(|b| format!("{} — {}", b.title, b.url))
                                .collect::<Vec<_>>()
                                .join("\n"),
                        )
                    }
                }
                BookmarkAction::Add { url, title } => {
                    let active = self.active();
                    let url = url.unwrap_or_else(|| active.active_url.clone());
                    let title = {
                        let joined = title.join(" ");
                        if joined.is_empty() {
                            active.title.clone()
                        } else {
                            joined
                        }
                    };
                    if self.bookmarks.add(&url, &title) {
                        save_bookmarks(&mut self.bookmarks);
                        CliOutcome::ok(format!("bookmarked: {title} — {url}"))
                    } else {
                        CliOutcome::ok(format!("already bookmarked: {url}"))
                    }
                }
                BookmarkAction::Remove { url } => {
                    if self.bookmarks.remove(&url) {
                        save_bookmarks(&mut self.bookmarks);
                        CliOutcome::ok(format!("removed bookmark: {url}"))
                    } else {
                        CliOutcome::err(format!("no bookmark for {url}"))
                    }
                }
            },
            CliCommand::History { n } => {
                let n = n.unwrap_or(10);
                let history = load_history();
                if history.is_empty() {
                    CliOutcome::ok("no history yet".to_string())
                } else {
                    CliOutcome::ok(
                        history
                            .iter()
                            .rev()
                            .take(n)
                            .enumerate()
                            .map(|(i, record)| match &record.title {
                                // Record 139 (M10 Rec 5): a known
                                // title leads, the URL follows.
                                Some(title) => format!("{}. {title} — {}", i + 1, record.url),
                                None => format!("{}. {}", i + 1, record.url),
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                }
            }
            CliCommand::Reload => {
                let task = self.update(Message::Reload);
                CliOutcome {
                    ok: true,
                    output: format!("reloading {}", self.active().active_url),
                    task,
                }
            }
            CliCommand::Back => {
                let index = self.active().history_index;
                if index > 0 {
                    let task = self.update(Message::Back);
                    CliOutcome {
                        ok: true,
                        output: format!("back to {}", self.active().active_url),
                        task,
                    }
                } else {
                    CliOutcome::err("already at the first history entry".to_string())
                }
            }
            CliCommand::Forward => {
                let tab = self.active();
                let index = tab.history_index + 1;
                if index < tab.history.len() {
                    let task = self.update(Message::Forward);
                    CliOutcome {
                        ok: true,
                        output: format!("forward to {}", self.active().active_url),
                        task,
                    }
                } else {
                    CliOutcome::err("already at the latest history entry".to_string())
                }
            }
            CliCommand::Home => {
                let task = self.update(Message::Home);
                CliOutcome {
                    ok: true,
                    output: format!("home: {}", self.homepage),
                    task,
                }
            }
            CliCommand::Network {
                action: NetworkAction::Clear,
            } => {
                let tab_id = self.active().id;
                let count = self.broker.network_records(tab_id).len();
                self.broker.clear_tab(tab_id);
                CliOutcome::ok(format!("network log cleared ({count} records)"))
            }
            CliCommand::Blocker {
                action: BlockerAction::Refresh,
            } => {
                // M10 Rec 1: refresh the tracker lists on the
                // broker's shared loader — the manual trigger
                // next to the startup background refresh. The
                // fetch is async, so the answer here is only
                // "refreshing…": the outcome lands as a
                // `BlockerRefreshDone` message, which logs the
                // summary and prints it into the terminal panel.
                // An external `pluto` binary gets the same
                // "refreshing…" answer and the result in the log
                // — the socket answers synchronously, so it
                // cannot wait for the fetch.
                let loader = Arc::clone(self.broker.loader());
                let task = Task::perform(
                    async move {
                        Message::BlockerRefreshDone(
                            crate::broker::refresh_blocker(&loader).await,
                        )
                    },
                    cosmic::Action::App,
                );
                CliOutcome {
                    ok: true,
                    output: "refreshing tracker lists…".to_string(),
                    task,
                }
            }
            CliCommand::Blocker {
                action: BlockerAction::Stats,
            } => {
                // Round 3 (M10 Rec 10): block stats for the
                // active tab, counted from the broker's network
                // log — the same records the network panel shows.
                // A blocked request is an `Error` outcome whose
                // code is `blocked_by_filter`; anything else that
                // errored is reported separately, so a spike in
                // failures is not mistaken for blocking.
                let tab_id = self.active().id;
                let records = self.broker.network_records(tab_id);
                let total = records.len();
                let mut blocked = 0;
                let mut done = 0;
                let mut in_flight = 0;
                let mut other_errors = 0;
                let mut cancelled = 0;
                for record in &records {
                    match &record.outcome {
                        crate::broker::NetworkOutcome::Error { code, .. }
                            if code == "blocked_by_filter" =>
                        {
                            blocked += 1;
                        }
                        crate::broker::NetworkOutcome::Error { .. } => other_errors += 1,
                        crate::broker::NetworkOutcome::Done => done += 1,
                        crate::broker::NetworkOutcome::InFlight => in_flight += 1,
                        crate::broker::NetworkOutcome::Cancelled { .. } => cancelled += 1,
                    }
                }
                CliOutcome::ok(format!(
                    "blocker stats (tab {tab_id}): {total} requests, {blocked} blocked by filter, \
                     {done} done, {in_flight} in flight, {other_errors} other errors, {cancelled} cancelled"
                ))
            }
            CliCommand::Blocker {
                action: BlockerAction::Site { host },
            } => {
                // Round 3 (M10 Rec 10): per-site toggle. No host
                // means the active tab's site; a page with no
                // host (about:blank, …) has nothing to toggle.
                // The toggle writes the user list and reloads it
                // in place — the next navigation on that site is
                // unblocked (or blocked again). The current page
                // is untouched until it reloads: its document
                // exception is read at navigation time, and its
                // cosmetic hide set was built for the old state.
                let host = match host {
                    Some(host) => host,
                    None => match pluto_net::blocker::site_host(&self.active().active_url) {
                        Some(host) => host,
                        None => {
                            return CliOutcome::err(
                                "no site for the active tab (not a web page)".to_string(),
                            );
                        }
                    },
                };
                let Some(dir) = pluto_net::blocker::profile_list_dir() else {
                    return CliOutcome::err(
                        "no profile directory — cannot write the user list".to_string(),
                    );
                };
                match self
                    .broker
                    .loader()
                    .blocker()
                    .lock()
                    .unwrap()
                    .toggle_site(&dir, &host)
                {
                    Ok(true) => CliOutcome::ok(format!(
                        "blocking disabled for {host} — reload the page to see it"
                    )),
                    Ok(false) => CliOutcome::ok(format!(
                        "blocking re-enabled for {host} — reload the page to see it"
                    )),
                    Err(e) => CliOutcome::err(format!("could not toggle {host}: {e}")),
                }
            }
            CliCommand::Console {
                action: ConsoleAction::Clear,
            } => {
                self.active_mut().console_lines.clear();
                CliOutcome::ok("console cleared".to_string())
            }
            CliCommand::DevTools {
                action: DevToolsAction::Hide,
            } => {
                let task = self.update(Message::CloseDevTools);
                CliOutcome {
                    ok: true,
                    output: "devtools hidden".to_string(),
                    task,
                }
            }
            CliCommand::Js { code } => {
                let source = code.join(" ");
                if source.trim().is_empty() {
                    CliOutcome::err("js: nothing to evaluate".to_string())
                } else {
                    // The REPL's path exactly: echo into the tab's
                    // console lines (level `""`, rendered as-is)
                    // and send the snippet to the worker — the
                    // answer lands as `DevToolsEvalResult` in the
                    // Console tab, and the worker answers "no page
                    // loaded" for a dead tab, as for the REPL.
                    self.active_mut().push_console_lines(vec![(
                        String::new(),
                        format!("> {source}"),
                    )]);
                    self.send_command(pluto_ipc::BrowserToRenderer::DevToolsEval { source });
                    CliOutcome::ok(
                        "sent to the page — the result appears in the Console tab"
                            .to_string(),
                    )
                }
            }
            CliCommand::Version => CliOutcome::ok(format!(
                "pluto {} (IPC protocol {})",
                env!("CARGO_PKG_VERSION"),
                pluto_ipc::PROTOCOL_VERSION
            )),
            CliCommand::Ext { action } => match action {
                // Record 148 (M10 Rec 11): the extension
                // terminal commands — the same load → popup →
                // round-trip the `pluto-ext run` tool proves,
                // against the shell's real tabs.
                ExtAction::Load { path } => {
                    // Clone the provider first: creating the host
                    // borrows `self` mutably, and the load needs
                    // the provider at the same time.
                    let tabs = self.ext_tabs.clone();
                    let host = match self.ext_host_or_create() {
                        Ok(host) => host,
                        Err(e) => return CliOutcome::err(e),
                    };
                    match host.load_with_archive(
                        std::path::Path::new(&path),
                        tabs.clone(),
                        tabs,
                    ) {
                        Ok(id) => {
                            self.drain_ext_creates();
                            self.request_ext_capture();
                            let name = self
                                .ext_host
                                .as_ref()
                                .and_then(|host| host.manifest(&id))
                                .map(|m| m.extension.name.clone())
                                .unwrap_or_default();
                            CliOutcome::ok(format!("loaded extension {id} ({name})"))
                        }
                        Err(e) => CliOutcome::err(format!("extension load failed: {e}")),
                    }
                }
                ExtAction::List => match self.ext_host.as_ref() {
                    Some(host) => {
                        let ids = host.loaded_ids();
                        if ids.is_empty() {
                            CliOutcome::ok("no extensions loaded".to_string())
                        } else {
                            CliOutcome::ok(
                                ids.iter()
                                    .map(|id| {
                                        let name = host
                                            .manifest(id)
                                            .map(|m| m.extension.name.clone())
                                            .unwrap_or_default();
                                        format!("{id} — {name}")
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            )
                        }
                    }
                    None => CliOutcome::ok("no extensions loaded".to_string()),
                },
                ExtAction::Popup { id } => {
                    let tree = {
                        let host = match self.ext_host_or_create() {
                            Ok(host) => host,
                            Err(e) => return CliOutcome::err(e),
                        };
                        host.popup(&id)
                    };
                    match tree {
                        Some(Ok(tree)) => {
                            let summary = tree.summarize();
                            self.open_extension_popup = Some((id, tree));
                            self.request_ext_capture();
                            CliOutcome::ok(format!("popup: {summary}"))
                        }
                        Some(Err(e)) => {
                            CliOutcome::err(format!("popup malformed: {e}"))
                        }
                        None => CliOutcome::err(format!(
                            "no extension loaded with id {id:?} (or it never rendered a popup)"
                        )),
                    }
                }
                ExtAction::Click {
                    id,
                    widget,
                    event,
                    value,
                } => {
                    let event = event.unwrap_or_else(|| "click".to_string());
                    let value = value.unwrap_or_default();
                    match self.dispatch_ext_event(&id, &widget, &event, &value) {
                        Ok(summary) => CliOutcome::ok(format!("popup: {summary}")),
                        Err(e) => CliOutcome::err(format!("extension event failed: {e}")),
                    }
                }
            },
        }
    }

    /// The tab list, one line per tab: 1-based index, `*` for
    /// the active tab, title, URL.
    fn tab_list(&self) -> String {
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let mark = if i == self.active_tab { "*" } else { " " };
                format!("{}{}. {} — {}", mark, i + 1, tab.title, tab.active_url)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Resolve a `tab` target: a 1-based rail index first, then
    /// a tab id (the first tab's id is 0, so `0` means the first
    /// tab by id, never by index).
    fn resolve_tab(&self, target: &str) -> Option<usize> {
        if let Ok(n) = target.parse::<usize>()
            && n >= 1
            && n <= self.tabs.len()
        {
            return Some(n - 1);
        }
        if let Ok(id) = target.parse::<u64>() {
            return self.tabs.iter().position(|tab| tab.id == id);
        }
        None
    }

    /// Activate the tab at `index`: the shared `select_tab`
    /// path (a CLI switch plays the slide, like a strip click).
    fn activate_tab(&mut self, index: usize) {
        self.select_tab(index);
    }

    /// Navigate like the address bar (the `Navigate` arm's
    /// logic): a bookmark keyword wins, an empty input goes to
    /// the homepage, words go to the default search provider,
    /// anything else is normalized as a URL — and a disallowed
    /// scheme is committed raw so the worker shows the error
    /// page, never a fetch. Returns the one-line report.
    fn navigate_input(&mut self, input: String) -> String {
        if let Some(bookmark) = self.bookmarks.find_by_keyword(&input) {
            let url = bookmark.url.clone();
            self.commit(url.clone());
            return format!("bookmark: {url}");
        }
        if input.trim().is_empty() {
            let homepage = self.homepage.clone();
            self.commit(homepage.clone());
            return format!("home: {homepage}");
        }
        if page::is_search_query(&input) {
            let url = self.search_provider.search_url(&input);
            self.commit(url.clone());
            return format!("search: {url}");
        }
        match page::normalize_url(&input) {
            Ok(url) => {
                self.commit(url.clone());
                format!("navigating to {url}")
            }
            Err(reason) => {
                eprintln!("[pluto] blocked navigation: {reason}");
                self.commit(input.trim().to_string());
                format!("blocked: {reason}")
            }
        }
    }
}
