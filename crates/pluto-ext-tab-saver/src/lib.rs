//! Tab Saver — first-party Pluto extension.
//!
//! Save the current set of open tabs as a named session and
//! reopen it later, built only on the existing extension
//! API: `tabs.list-tabs` reads the strip, `tabs.create`
//! reopens a saved URL as a real tab. Sessions are kept in
//! guest memory, so they survive closing and reopening the
//! popup while Pluto runs — the extension API has no storage
//! interface yet, so they do not survive a browser restart.
//! That limit is stated in the popup, not hidden: a storage
//! API is the follow-up that would make sessions durable.
//!
//! Restore skips URLs that are already open (toggleable),
//! save de-duplicates URLs and skips empty/internal pages
//! that `tabs.create` could not meaningfully reopen.

use pluto::browser::tabs::{self, TabInfo};
use pluto_ext_sdk::prelude::*;

wit_bindgen::generate!({
    path: "../pluto-ext/wit/browser.wit",
    world: "browser-extension",
});

/// Caps so a runaway strip cannot make the guest hold
/// unbounded state.
const MAX_SESSIONS: usize = 20;
const MAX_TABS_PER_SESSION: usize = 100;

#[derive(Clone)]
struct SavedTab {
    title: String,
    url: String,
}

#[derive(Clone)]
struct Session {
    name: String,
    tabs: Vec<SavedTab>,
}

struct TabSaver {
    current: Vec<TabInfo>,
    sessions: Vec<Session>,
    next_session: usize,
    skip_already_open: bool,
    status: Option<String>,
    error: Option<String>,
}

impl Default for TabSaver {
    fn default() -> Self {
        Self {
            current: Vec::new(),
            sessions: Vec::new(),
            next_session: 1,
            skip_already_open: true,
            status: None,
            error: None,
        }
    }
}

/// URLs worth saving: real pages the shell can reopen.
/// Empty, `about:` and Pluto-internal pages are skipped.
fn saveable(url: &str) -> bool {
    let url = url.trim();
    !url.is_empty()
        && !url.starts_with("about:")
        && !url.starts_with("pluto:")
        && !url.starts_with("chrome:")
}

impl TabSaver {
    fn refresh(&mut self) {
        self.current = tabs::list_tabs();
    }

    fn save_session(&mut self) {
        self.refresh();
        let mut seen: Vec<String> = Vec::new();
        let mut saved: Vec<SavedTab> = Vec::new();
        for tab in &self.current {
            if !saveable(&tab.url) || seen.contains(&tab.url) {
                continue;
            }
            seen.push(tab.url.clone());
            saved.push(SavedTab {
                title: if tab.title.trim().is_empty() {
                    tab.url.clone()
                } else {
                    tab.title.clone()
                },
                url: tab.url.clone(),
            });
            if saved.len() >= MAX_TABS_PER_SESSION {
                break;
            }
        }
        if saved.is_empty() {
            self.status = None;
            self.error = Some("No saveable tabs are open.".to_string());
            return;
        }
        if self.sessions.len() >= MAX_SESSIONS {
            self.status = None;
            self.error = Some(format!(
                "Session limit reached ({MAX_SESSIONS}) — delete one first."
            ));
            return;
        }
        let name = format!("Session {}", self.next_session);
        self.next_session += 1;
        let count = saved.len();
        self.sessions.push(Session { name: name.clone(), tabs: saved });
        self.error = None;
        self.status = Some(format!("Saved {name} ({count} tab(s))."));
    }

    fn restore_session(&mut self, index: usize) {
        let Some(session) = self.sessions.get(index).cloned() else {
            self.error = Some("That session no longer exists.".to_string());
            return;
        };
        self.refresh();
        let open: Vec<String> = self.current.iter().map(|t| t.url.clone()).collect();
        let (mut opened, mut skipped) = (0usize, 0usize);
        let mut first_error: Option<String> = None;
        for tab in &session.tabs {
            if self.skip_already_open && open.contains(&tab.url) {
                skipped += 1;
                continue;
            }
            match tabs::create(&tab.url) {
                Ok(_) => opened += 1,
                Err(message) => {
                    if first_error.is_none() {
                        first_error = Some(message);
                    }
                }
            }
        }
        self.refresh();
        self.status = Some(format!(
            "Restored {}: opened {opened} tab(s), skipped {skipped} already open.",
            session.name
        ));
        self.error = first_error.map(|e| format!("Some tabs failed to open: {e}"));
    }

    fn open_saved_tab(&mut self, session_index: usize, tab_index: usize) {
        let Some(url) = self
            .sessions
            .get(session_index)
            .and_then(|s| s.tabs.get(tab_index))
            .map(|t| t.url.clone())
        else {
            self.error = Some("That saved tab no longer exists.".to_string());
            return;
        };
        match tabs::create(&url) {
            Ok(_) => {
                self.error = None;
                self.status = Some(format!("Opened {url}"));
            }
            Err(message) => {
                self.status = None;
                self.error = Some(message);
            }
        }
        self.refresh();
    }
}

impl Extension for TabSaver {
    fn on_load(&mut self) {
        self.refresh();
    }

    fn on_ui_event(&mut self, id: &str, _event_type: &str, value: &str) {
        match id {
            "save" => self.save_session(),
            "refresh" => {
                self.refresh();
                self.error = None;
                self.status = Some(format!("{} tab(s) open.", self.current.len()));
            }
            "skip-open" => {
                self.skip_already_open = match value {
                    "true" => true,
                    "false" => false,
                    _ => !self.skip_already_open,
                };
            }
            _ => {
                if let Some(rest) = id.strip_prefix("restore:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.restore_session(index);
                    }
                } else if let Some(rest) = id.strip_prefix("delete:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        if index < self.sessions.len() {
                            let removed = self.sessions.remove(index);
                            self.error = None;
                            self.status = Some(format!("Deleted {}.", removed.name));
                        }
                    }
                } else if let Some(rest) = id.strip_prefix("open:") {
                    let mut parts = rest.split(':');
                    if let (Some(s), Some(t)) = (parts.next(), parts.next()) {
                        if let (Ok(s), Ok(t)) =
                            (s.parse::<usize>(), t.parse::<usize>())
                        {
                            self.open_saved_tab(s, t);
                        }
                    }
                } else {
                    self.refresh();
                }
            }
        }
    }

    fn view(&self) -> Widget {
        let mut children = vec![
            Widget::text("Tab Saver"),
            Widget::text(format!("{} tab(s) open now", self.current.len())),
            Widget::row(vec![
                Widget::button("save", "Save current tabs"),
                Widget::button("refresh", "Refresh"),
            ]),
            Widget::toggle(
                "skip-open",
                "Skip tabs already open on restore",
                self.skip_already_open,
            ),
        ];

        if self.sessions.is_empty() {
            children.push(Widget::text(
                "No saved sessions yet. Sessions live while Pluto runs; \
                 they are not kept across a browser restart yet.",
            ));
        } else {
            for (index, session) in self.sessions.iter().enumerate() {
                children.push(Widget::text(format!(
                    "{} — {} tab(s)",
                    session.name,
                    session.tabs.len()
                )));
                children.push(Widget::row(vec![
                    Widget::button(
                        format!("restore:{index}"),
                        format!("Restore {}", session.name),
                    ),
                    Widget::button(format!("delete:{index}"), "Delete"),
                ]));
                for (tab_index, tab) in session.tabs.iter().enumerate() {
                    children.push(Widget::button(
                        format!("open:{index}:{tab_index}"),
                        format!("↗ {}", tab.title),
                    ));
                }
            }
        }

        if let Some(status) = &self.status {
            children.push(Widget::text(status.clone()));
        }
        if let Some(error) = &self.error {
            children.push(Widget::text(format!("Error: {error}")));
        }

        Widget::column(children)
    }
}

pluto_ext_sdk::register_extension!(TabSaver);
