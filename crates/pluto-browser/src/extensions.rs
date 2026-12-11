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
use pluto_ext::{NativeWidget, TabInfo, TabProvider};
use std::sync::Mutex;

/// The shell's tab provider: a snapshot of the real tabs,
/// refreshed by the shell before every host call.
pub struct BrowserTabProvider {
    tabs: Mutex<Vec<TabInfo>>,
    next_id: Mutex<u64>,
    pending_creates: Mutex<Vec<String>>,
}

impl BrowserTabProvider {
    pub fn new() -> Self {
        Self {
            tabs: Mutex::new(Vec::new()),
            next_id: Mutex::new(1),
            pending_creates: Mutex::new(Vec::new()),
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
    pub fn take_pending_creates(&self) -> Vec<String> {
        self.pending_creates
            .lock()
            .map(|mut pending| std::mem::take(&mut *pending))
            .unwrap_or_default()
    }
}

impl TabProvider for BrowserTabProvider {
    fn active_tab(&self) -> Option<TabInfo> {
        self.tabs
            .lock()
            .ok()?
            .iter()
            .find(|t| t.active)
            .cloned()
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
        NativeWidget::Toggle {
            id,
            label,
            checked,
        } => {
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
