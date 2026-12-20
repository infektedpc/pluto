//! User Agent Switcher — first-party Pluto extension.
//!
//! The popup is Erin's reference layout: "Preferences…" on top,
//! "Override for Domain" and "Enable Random Mode" toggles, the
//! "Default" radio, then collapsible "Desktop" and "Mobile"
//! sections of radio entries, and the User-Agent string the
//! browser is actually sending at the bottom.
//!
//! The guest owns no catalog and no wire state: profiles and
//! state come from the host's `identity` interface (linked only
//! with the `identity` manifest permission), every switch goes
//! back through it, and the popup re-reads state after each
//! event. Host errors are shown as a text line, never swallowed.

use pluto::browser::identity::{self, IdentityState, UaProfile};
use pluto_ext_sdk::prelude::*;

wit_bindgen::generate!({
    path: "../pluto-ext/wit/browser.wit",
    world: "browser-extension",
});

/// Catalog keys that belong in the Desktop section, used only
/// as a fallback when a host reports a section string this
/// guest does not recognise. The section field is the primary
/// grouping; labels always come from the host.
const DESKTOP_KEYS: &[&str] = &[
    "windows-firefox",
    "linux-firefox",
    "freebsd-firefox",
    "macos-safari",
    "windows-edge",
    "windows-chrome",
    "windows-firefox-esr",
    "macos-chrome",
    "linux-chrome",
    "macos-firefox",
    "linux-webkit",
    "windows-webkit",
];

/// Catalog keys that belong in the Mobile section (fallback
/// grouping only, as above).
const MOBILE_KEYS: &[&str] = &[
    "android-phone-firefox",
    "android-phone-chrome",
    "android-tablet-firefox",
    "android-tablet-chrome",
    "iphone-safari",
    "ipad-safari",
    "iphone-chrome",
    "iphone-firefox",
];

#[derive(PartialEq, Eq)]
enum Section {
    Default,
    Desktop,
    Mobile,
}

fn section_of(profile: &UaProfile) -> Section {
    if profile.key == "pluto" {
        return Section::Default;
    }
    let section = profile.section.to_ascii_lowercase();
    if section.contains("mobile") {
        Section::Mobile
    } else if section.contains("desktop") {
        Section::Desktop
    } else if MOBILE_KEYS.contains(&profile.key.as_str()) {
        Section::Mobile
    } else if DESKTOP_KEYS.contains(&profile.key.as_str()) {
        Section::Desktop
    } else {
        // Unknown profile from a future catalog: keep it visible
        // in Desktop rather than dropping it silently.
        Section::Desktop
    }
}

struct UaSwitcher {
    profiles: Vec<UaProfile>,
    state: IdentityState,
    desktop_open: bool,
    mobile_open: bool,
    /// Last host confirmation, shown until the next event.
    status: Option<String>,
    /// Last host error, shown until the next event succeeds.
    error: Option<String>,
}

impl Default for UaSwitcher {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            state: IdentityState {
                active_key: String::new(),
                override_for_domain: false,
                random_mode: false,
                current_domain: String::new(),
                current_ua: String::new(),
            },
            // The reference layout shows both sections open.
            desktop_open: true,
            mobile_open: true,
            status: None,
            error: None,
        }
    }
}

impl UaSwitcher {
    fn refresh(&mut self) {
        self.profiles = identity::list_profiles();
        self.state = identity::get_state();
    }

    fn apply(&mut self, result: Result<String, String>) {
        match result {
            Ok(message) => {
                self.error = None;
                self.status = if message.is_empty() {
                    None
                } else {
                    Some(message)
                };
            }
            Err(message) => {
                self.status = None;
                self.error = Some(message);
            }
        }
        self.refresh();
    }

    fn radio(&self, profile: &UaProfile) -> Widget {
        let selected = profile.active || profile.key == self.state.active_key;
        let mark = if selected { "◉" } else { "○" };
        Widget::button_active(
            format!("ua:{}", profile.key),
            format!("{mark} {}", profile.label),
            selected,
        )
    }
}

impl Extension for UaSwitcher {
    fn on_load(&mut self) {
        self.refresh();
    }

    fn on_ui_event(&mut self, id: &str, _event_type: &str, value: &str) {
        match id {
            "preferences" => {
                let result = identity::open_preferences();
                self.apply(result);
            }
            "override" => {
                let enabled = match value {
                    "true" => true,
                    "false" => false,
                    _ => !self.state.override_for_domain,
                };
                let result = identity::set_override_for_domain(enabled);
                self.apply(result);
            }
            "random" => {
                let enabled = match value {
                    "true" => true,
                    "false" => false,
                    _ => !self.state.random_mode,
                };
                let result = identity::set_random_mode(enabled);
                self.apply(result);
            }
            "toggle-desktop" => {
                self.desktop_open = !self.desktop_open;
                self.refresh();
            }
            "toggle-mobile" => {
                self.mobile_open = !self.mobile_open;
                self.refresh();
            }
            _ => {
                if let Some(key) = id.strip_prefix("ua:") {
                    let result = identity::set_active(key);
                    self.apply(result);
                } else {
                    self.refresh();
                }
            }
        }
    }

    fn view(&self) -> Widget {
        let mut children = vec![
            Widget::button("preferences", "Preferences…"),
            Widget::toggle(
                "override",
                "Override for Domain",
                self.state.override_for_domain,
            ),
            Widget::toggle("random", "Enable Random Mode", self.state.random_mode),
        ];
        if self.state.override_for_domain && !self.state.current_domain.is_empty() {
            children.push(Widget::text(format!(
                "Domain: {}",
                self.state.current_domain
            )));
        }

        if self.profiles.is_empty() {
            children.push(Widget::text(
                "No User-Agent profiles available — this host provides no identity provider.",
            ));
        } else {
            // Default radio (the "pluto" profile), above the sections.
            match self
                .profiles
                .iter()
                .find(|p| section_of(p) == Section::Default)
            {
                Some(profile) => children.push(self.radio(profile)),
                None => children.push(Widget::button_active(
                    "ua:pluto",
                    if self.state.active_key == "pluto" {
                        "◉ Default"
                    } else {
                        "○ Default"
                    },
                    self.state.active_key == "pluto",
                )),
            }

            children.push(Widget::button(
                "toggle-desktop",
                if self.desktop_open {
                    "Desktop ▾"
                } else {
                    "Desktop ▸"
                },
            ));
            if self.desktop_open {
                for profile in self
                    .profiles
                    .iter()
                    .filter(|p| section_of(p) == Section::Desktop)
                {
                    children.push(self.radio(profile));
                }
            }

            children.push(Widget::button(
                "toggle-mobile",
                if self.mobile_open {
                    "Mobile ▾"
                } else {
                    "Mobile ▸"
                },
            ));
            if self.mobile_open {
                for profile in self
                    .profiles
                    .iter()
                    .filter(|p| section_of(p) == Section::Mobile)
                {
                    children.push(self.radio(profile));
                }
            }
        }

        if let Some(status) = &self.status {
            children.push(Widget::text(status.clone()));
        }
        if let Some(error) = &self.error {
            children.push(Widget::text(format!("Error: {error}")));
        }
        children.push(Widget::text(if self.state.current_ua.is_empty() {
            "Current UA: (unknown)".to_string()
        } else {
            format!("Current UA: {}", self.state.current_ua)
        }));

        Widget::column(children)
    }
}

pluto_ext_sdk::register_extension!(UaSwitcher);
