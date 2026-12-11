//! Tab Counter — the sample extension for Record 148 (M10 Rec 11).
//!
//! The whole point is the round-trip, end to end: on load it asks
//! the host for the active tab (`tabs.get-active`) and renders a
//! popup with the tab title, a counter, and two buttons; a click
//! on "inc" or "reset" comes back through `on-ui-event` and the
//! popup re-renders with the new count. Nothing else. If this
//! works, the host, the WIT contract, the SDK glue, and the
//! signature check all work.

use pluto::browser::tabs;
use pluto_ext_sdk::prelude::*;

wit_bindgen::generate!({
    path: "../pluto-ext/wit/browser.wit",
    world: "browser-extension",
});

#[derive(Default)]
struct TabCounter {
    count: usize,
    active_tab: String,
}

impl Extension for TabCounter {
    fn on_load(&mut self) {
        self.active_tab = match tabs::get_active() {
            Some(tab) => format!("{} — {}", tab.title, tab.url),
            None => "(no active tab)".to_string(),
        };
    }

    fn on_ui_event(&mut self, id: &str, _event_type: &str, _value: &str) {
        match id {
            "inc" => self.count += 1,
            "reset" => self.count = 0,
            _ => {}
        }
    }

    fn view(&self) -> Widget {
        Widget::column(vec![
            Widget::text(format!("Active tab: {}", self.active_tab)),
            Widget::text(format!("Count: {}", self.count)),
            Widget::row(vec![
                Widget::button("inc", "Increment"),
                Widget::button("reset", "Reset"),
            ]),
        ])
    }
}

pluto_ext_sdk::register_extension!(TabCounter);
