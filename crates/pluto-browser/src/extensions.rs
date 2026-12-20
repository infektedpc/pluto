//! Extension shell wiring (Record 148, M10 Rec 11).
//!
//! The browser shell owns one `ExtensionHost` (lazily created on
//! the first `ext` command) and one `BrowserTabProvider` — the
//! `TabProvider` the host calls. The provider never touches
//! shell state directly: the shell refreshes its snapshot from
//! the real tabs before every host call, and `create_tab`
//! records a pending create the shell drains right after the
//! call, opening a real tab with `new_tab` (which assigns the
//! very id the provider promised, because the shell is
//! single-threaded and nothing opens a tab in between).
//!
//! The popup overlay itself lives in `lib.rs`
//! (`extension_popup_overlay`); this module maps a
//! `NativeWidget` tree to libcosmic elements and dispatches
//! widget events back into the guest.

use crate::Message;
use cosmic::iced::Length;
use cosmic::{Element, widget};
use pluto_ext::{
    ArchiveProvider, CapturedAsset, IdentityProvider, IdentityState, NativeWidget, PageSnapshot,
    TabInfo, TabProvider, UaProfileInfo,
};
use std::sync::Mutex;

/// The shell's tab provider: a snapshot of the real tabs,
/// refreshed by the shell before every host call.
pub struct BrowserTabProvider {
    tabs: Mutex<Vec<TabInfo>>,
    next_id: Mutex<u64>,
    pending_creates: Mutex<Vec<String>>,
    /// Record 172: the freshest captured page, keyed by the
    /// tab it came from. The shell requests a capture when an
    /// extension loads, when its popup opens, and after every
    /// popup event — the guest's `capture-active-tab` call is
    /// synchronous on the shell thread, so it cannot block
    /// waiting for the renderer's IPC reply (the reply is
    /// delivered by the shell's own update loop; waiting would
    /// deadlock). The snapshot is the live page as of the last
    /// refresh, timestamped in the snapshot itself.
    capture: Mutex<Option<(u64, pluto_ipc::CapturedPage)>>,
}

impl BrowserTabProvider {
    pub fn new() -> Self {
        Self {
            tabs: Mutex::new(Vec::new()),
            next_id: Mutex::new(1),
            pending_creates: Mutex::new(Vec::new()),
            capture: Mutex::new(None),
        }
    }

    /// Refresh the snapshot from the shell's real tabs. `tabs`
    /// is `(id, url, title, active)` in strip order.
    pub fn refresh(&self, tabs: Vec<TabInfo>, next_id: u64) {
        if let Ok(mut snapshot) = self.tabs.lock() {
            *snapshot = tabs;
        }
        if let Ok(mut next) = self.next_id.lock() {
            *next = next_id;
        }
    }

    /// URLs the guest asked to open since the last drain, in
    /// order. The shell opens a real tab for each.
    /// Record 172: store a capture answer from a tab's worker.
    pub fn store_capture(&self, tab_id: u64, page: pluto_ipc::CapturedPage) {
        if let Ok(mut capture) = self.capture.lock() {
            *capture = Some((tab_id, page));
        }
    }

    pub fn take_pending_creates(&self) -> Vec<String> {
        self.pending_creates
            .lock()
            .map(|mut pending| std::mem::take(&mut *pending))
            .unwrap_or_default()
    }
}

impl TabProvider for BrowserTabProvider {
    fn active_tab(&self) -> Option<TabInfo> {
        self.tabs.lock().ok()?.iter().find(|t| t.active).cloned()
    }

    fn list_tabs(&self) -> Vec<TabInfo> {
        self.tabs.lock().map(|t| t.clone()).unwrap_or_default()
    }

    fn create_tab(&self, url: &str) -> Result<TabInfo, String> {
        if url.is_empty() {
            return Err("empty URL".to_string());
        }
        // The URL must parse as something the shell can open;
        // a bare word is a search, which the shell handles, so
        // only the empty string is rejected here.
        let mut tabs = self.tabs.lock().map_err(|e| e.to_string())?;
        let mut next = self.next_id.lock().map_err(|e| e.to_string())?;
        for tab in tabs.iter_mut() {
            tab.active = false;
        }
        let tab = TabInfo {
            id: *next,
            url: url.to_string(),
            title: url.to_string(),
            active: true,
        };
        *next += 1;
        tabs.push(tab.clone());
        if let Ok(mut pending) = self.pending_creates.lock() {
            pending.push(url.to_string());
        }
        Ok(tab)
    }
}

impl ArchiveProvider for BrowserTabProvider {
    fn capture_active_tab(&self) -> Result<PageSnapshot, String> {
        let active = self
            .active_tab()
            .ok_or_else(|| "no active tab to capture".to_string())?;
        let capture = self
            .capture
            .lock()
            .map_err(|e| e.to_string())?
            .clone()
            .ok_or_else(|| {
                "no capture yet — open the extension popup so the shell                  can capture the active tab first"
                    .to_string()
            })?;
        if capture.0 != active.id {
            return Err(
                "the stored capture is for a different tab — reopen the                  extension popup on this tab"
                    .to_string(),
            );
        }
        let page = capture.1;
        Ok(PageSnapshot {
            url: page.url,
            title: page.title,
            serialized_html: page.html,
            assets: page
                .assets
                .into_iter()
                .map(|a| CapturedAsset {
                    url: a.url,
                    mime_type: a.mime_type,
                    data: a.data,
                })
                .collect(),
            captured_at_unix_ms: page.captured_at_unix_ms,
        })
    }

    fn post_json(&self, url: &str, bearer_token: &str, json_body: &str) -> Result<String, String> {
        pluto_ext::post_json_loopback(url, bearer_token, json_body)
    }
}

/// What the UA Switcher guest asked the shell to do, drained
/// after every popup event (same pending pattern as tab
/// creates: the guest call is synchronous on the shell thread,
/// so persistence/settings work happens in the shell after).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityAction {
    SetActive(String),
    SetOverrideForDomain(bool),
    SetRandomMode(bool),
    OpenPreferences,
}

/// The shell's identity provider for the UA Switcher extension:
/// a snapshot of the current UA selection (refreshed by the
/// shell before host calls) plus a pending-action queue. The
/// guest reads profiles/state and records intent; the shell
/// applies + persists. Selection updates the snapshot
/// immediately so the guest's re-render shows the new radio.
pub struct BrowserIdentityProvider {
    state: Mutex<IdentityState>,
    pending: Mutex<Vec<IdentityAction>>,
}

impl BrowserIdentityProvider {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(IdentityState {
                active_key: "pluto".to_string(),
                override_for_domain: false,
                random_mode: false,
                current_domain: String::new(),
                current_ua: String::new(),
            }),
            pending: Mutex::new(Vec::new()),
        }
    }

    pub fn refresh(&self, state: IdentityState) {
        if let Ok(mut slot) = self.state.lock() {
            *slot = state;
        }
    }

    pub fn take_pending(&self) -> Vec<IdentityAction> {
        self.pending
            .lock()
            .map(|mut pending| std::mem::take(&mut *pending))
            .unwrap_or_default()
    }

    fn record(&self, action: IdentityAction) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.push(action);
        }
    }
}

impl IdentityProvider for BrowserIdentityProvider {
    fn profiles(&self) -> Vec<UaProfileInfo> {
        let active = self
            .state
            .lock()
            .map(|s| s.active_key.clone())
            .unwrap_or_default();
        pluto_net::UaProfile::ALL
            .iter()
            .map(|profile| UaProfileInfo {
                key: profile.key().to_string(),
                label: profile.label().to_string(),
                section: profile.section().to_string(),
                active: profile.key() == active,
            })
            .collect()
    }

    fn state(&self) -> IdentityState {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| IdentityState {
                active_key: "pluto".to_string(),
                override_for_domain: false,
                random_mode: false,
                current_domain: String::new(),
                current_ua: String::new(),
            })
    }

    fn set_active(&self, key: &str) -> Result<String, String> {
        let profile = pluto_net::UaProfile::from_key(key)
            .ok_or_else(|| format!("unknown user-agent profile {key:?}"))?;
        if let Ok(mut state) = self.state.lock() {
            state.active_key = profile.key().to_string();
            state.current_ua = profile.ua_string().to_string();
            state.random_mode = false;
        }
        self.record(IdentityAction::SetActive(profile.key().to_string()));
        Ok(profile.label().to_string())
    }

    fn set_override_for_domain(&self, enabled: bool) -> Result<String, String> {
        if let Ok(mut state) = self.state.lock() {
            state.override_for_domain = enabled;
        }
        self.record(IdentityAction::SetOverrideForDomain(enabled));
        Ok(if enabled {
            "override for domain on".to_string()
        } else {
            "override for domain off".to_string()
        })
    }

    fn set_random_mode(&self, enabled: bool) -> Result<String, String> {
        if let Ok(mut state) = self.state.lock() {
            state.random_mode = enabled;
        }
        self.record(IdentityAction::SetRandomMode(enabled));
        Ok(if enabled {
            "random mode on".to_string()
        } else {
            "random mode off".to_string()
        })
    }

    fn open_preferences(&self) -> Result<String, String> {
        self.record(IdentityAction::OpenPreferences);
        Ok("preferences".to_string())
    }
}

/// Map one native widget to a libcosmic element. Buttons,
/// sliders, and toggles route back through
/// `Message::ExtUiEvent { ext_id, widget_id, event_type,
/// value }`; the shell dispatches the event into the guest and
/// re-renders the popup from the new tree. A slider reports
/// "change" with the new value on every move; a toggle reports
/// "change" with "true"/"false".
pub fn native_widget_element<'a>(
    widget: &'a NativeWidget,
    ext_id: &'a str,
) -> Element<'a, Message> {
    match widget {
        NativeWidget::Column(children) => {
            let mut column = widget::column::with_children(
                children
                    .iter()
                    .map(|child| native_widget_element(child, ext_id))
                    .collect::<Vec<_>>(),
            )
            .spacing(8);
            column = column.width(Length::Fill);
            column.into()
        }
        NativeWidget::Row(children) => widget::row::with_children(
            children
                .iter()
                .map(|child| native_widget_element(child, ext_id))
                .collect::<Vec<_>>(),
        )
        .spacing(8)
        .into(),
        NativeWidget::Text(text) => widget::text(text.clone()).size(13).into(),
        NativeWidget::Button { id, label, active } => {
            let button = widget::button::text(label.clone());
            let button = if *active {
                button.class(cosmic::theme::Button::Suggested)
            } else {
                button.class(cosmic::theme::Button::Standard)
            };
            button
                .on_press(Message::ExtUiEvent {
                    ext_id: ext_id.to_string(),
                    widget_id: id.clone(),
                    event_type: "click".to_string(),
                    value: String::new(),
                })
                .into()
        }
        NativeWidget::Slider {
            id,
            label,
            min,
            max,
            value,
        } => {
            let ext_id = ext_id.to_string();
            let widget_id = id.clone();
            widget::column::with_children(vec![
                widget::text(format!("{label}: {value}")).size(13).into(),
                widget::slider(*min..=*max, *value, move |v| Message::ExtUiEvent {
                    ext_id: ext_id.clone(),
                    widget_id: widget_id.clone(),
                    event_type: "change".to_string(),
                    value: v.to_string(),
                })
                .into(),
            ])
            .spacing(2)
            .into()
        }
        NativeWidget::Toggle { id, label, checked } => {
            let ext_id = ext_id.to_string();
            let widget_id = id.clone();
            widget::toggler(*checked)
                .label(label.clone())
                .on_toggle(move |checked| Message::ExtUiEvent {
                    ext_id: ext_id.clone(),
                    widget_id: widget_id.clone(),
                    event_type: "change".to_string(),
                    value: checked.to_string(),
                })
                .into()
        }
    }
}
