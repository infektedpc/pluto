//! Guest SDK for Pluto native-Wasm extensions (Record 148, M10
//! Rec 11).
//!
//! Extension authors never touch raw WIT bindings. They run
//! `wit_bindgen::generate!` on the shared contract once, then
//! implement `Extension` (`on_load`, `on_ui_event`, `view`) and
//! call `register_extension!`; guests that need page capture
//! call the generated `pluto::browser::archive` bindings
//! directly (`capture_active_tab` / `post_json`, Record 172 —
//! linked only with the `archive` manifest permission; the
//! archiver in `pluto-extensions/pluto-archiver` is the
//! reference consumer). The SDK glue implements the raw
//! WIT `Guest` trait, keeps per-instance state in a
//! thread-local `RefCell` (components are single-threaded per
//! instance, so zero locking overhead), and pushes the updated
//! `Widget` tree across the boundary with `pluto::browser::ui::render_popup`
//! after every event — authors never call render functions
//! themselves.
//!
//! Why the guest runs `generate!` itself instead of the SDK
//! doing it: `generate!` also generates the `export!` macro,
//! and it is private to the crate that ran `generate!` — the
//! SDK cannot export it. The archiver guest does the same.
//! The flattening code lives inside `register_extension!` so
//! it builds the *guest crate's* generated `pluto::browser::ui::UiNode`s.
//!
//! ```rust,ignore
//! use pluto_ext_sdk::prelude::*;
//!
//! wit_bindgen::generate!({
//!     path: "../pluto-ext/wit/browser.wit",
//!     world: "browser-extension",
//! });
//!
//! #[derive(Default)]
//! struct Counter {
//!     count: usize,
//! }
//!
//! impl Extension for Counter {
//!     fn on_load(&mut self) {}
//!     fn on_ui_event(&mut self, id: &str, _event_type: &str, _value: &str) {
//!         if id == "inc" {
//!             self.count += 1;
//!         }
//!     }
//!     fn view(&self) -> Widget {
//!         Widget::column(vec![
//!             Widget::text(format!("Count: {}", self.count)),
//!             Widget::button("inc", "Increment"),
//!         ])
//!     }
//! }
//!
//! pluto_ext_sdk::register_extension!(Counter);
//! ```

/// A native widget in an extension popup. This is the author
/// facing tree; `register_extension!` flattens it to the flat
/// `ui-node` list the WIT interface carries (index 0 is the
/// root container).
#[derive(Debug, Clone, PartialEq)]
pub enum Widget {
    Column(Vec<Widget>),
    Row(Vec<Widget>),
    Text(String),
    Button {
        id: String,
        label: String,
        active: bool,
    },
    Slider {
        id: String,
        label: String,
        min: f32,
        max: f32,
        value: f32,
    },
    Toggle {
        id: String,
        label: String,
        checked: bool,
    },
}

impl Widget {
    pub fn column(children: Vec<Widget>) -> Self {
        Widget::Column(children)
    }

    pub fn row(children: Vec<Widget>) -> Self {
        Widget::Row(children)
    }

    pub fn text(text: impl Into<String>) -> Self {
        Widget::Text(text.into())
    }

    pub fn button(id: impl Into<String>, label: impl Into<String>) -> Self {
        Widget::Button {
            id: id.into(),
            label: label.into(),
            active: false,
        }
    }

    pub fn button_active(
        id: impl Into<String>,
        label: impl Into<String>,
        active: bool,
    ) -> Self {
        Widget::Button {
            id: id.into(),
            label: label.into(),
            active,
        }
    }

    pub fn slider(
        id: impl Into<String>,
        label: impl Into<String>,
        min: f32,
        max: f32,
        value: f32,
    ) -> Self {
        Widget::Slider {
            id: id.into(),
            label: label.into(),
            min,
            max,
            value,
        }
    }

    pub fn toggle(id: impl Into<String>, label: impl Into<String>, checked: bool) -> Self {
        Widget::Toggle {
            id: id.into(),
            label: label.into(),
            checked,
        }
    }
}

/// The author-facing extension trait. `view` is called after
/// `on_load` and after every `on_ui_event`, and its tree is
/// pushed to the browser automatically.
pub trait Extension: Default {
    fn on_load(&mut self);
    fn on_ui_event(&mut self, id: &str, event_type: &str, value: &str);
    fn view(&self) -> Widget;
}

/// Implements the raw WIT `Guest` trait for `$ty` and exports
/// it. `$ty` must implement `Extension` (and therefore
/// `Default`). The guest crate must have run
/// `wit_bindgen::generate!` on `../pluto-ext/wit/browser.wit`
/// first — `Guest`, `export!`, and the `ui::` bindings in the
/// expansion are the guest crate's own generated items.
#[macro_export]
macro_rules! register_extension {
    ($ty:ty) => {
        thread_local! {
            static STATE: std::cell::RefCell<$ty> =
                std::cell::RefCell::new(<$ty as Default>::default());
        }

        fn __pluto_flatten(view: &$crate::Widget) -> Vec<pluto::browser::ui::UiNode> {
            let mut nodes = Vec::new();
            __pluto_flatten_into(view, &mut nodes);
            nodes
        }

        fn __pluto_flatten_into(
            view: &$crate::Widget,
            nodes: &mut Vec<pluto::browser::ui::UiNode>,
        ) -> u32 {
            let index = nodes.len() as u32;
            // Reserve the slot first so children get higher indices.
            nodes.push(pluto::browser::ui::UiNode {
                kind: pluto::browser::ui::WidgetKind::Column,
                children: Vec::new(),
            });
            let (kind, children) = match view {
                $crate::Widget::Column(children) => (
                    pluto::browser::ui::WidgetKind::Column,
                    __pluto_flatten_children(children, nodes),
                ),
                $crate::Widget::Row(children) => (
                    pluto::browser::ui::WidgetKind::Row,
                    __pluto_flatten_children(children, nodes),
                ),
                $crate::Widget::Text(text) => {
                    (pluto::browser::ui::WidgetKind::Text(text.clone()), Vec::new())
                }
                $crate::Widget::Button { id, label, active } => (
                    pluto::browser::ui::WidgetKind::Button(pluto::browser::ui::ButtonProps {
                        id: id.clone(),
                        label: label.clone(),
                        active: *active,
                    }),
                    Vec::new(),
                ),
                $crate::Widget::Slider {
                    id,
                    label,
                    min,
                    max,
                    value,
                } => (
                    pluto::browser::ui::WidgetKind::Slider(pluto::browser::ui::SliderProps {
                        id: id.clone(),
                        label: label.clone(),
                        min: *min,
                        max: *max,
                        value: *value,
                    }),
                    Vec::new(),
                ),
                $crate::Widget::Toggle {
                    id,
                    label,
                    checked,
                } => (
                    pluto::browser::ui::WidgetKind::Toggle(pluto::browser::ui::ToggleProps {
                        id: id.clone(),
                        label: label.clone(),
                        checked: *checked,
                    }),
                    Vec::new(),
                ),
            };
            nodes[index as usize] = pluto::browser::ui::UiNode { kind, children };
            index
        }

        fn __pluto_flatten_children(
            children: &[$crate::Widget],
            nodes: &mut Vec<pluto::browser::ui::UiNode>,
        ) -> Vec<u32> {
            children
                .iter()
                .map(|child| __pluto_flatten_into(child, nodes))
                .collect()
        }

        struct GuestImpl;

        impl Guest for GuestImpl {
            fn on_load() {
                STATE.with(|s| {
                    let mut state = s.borrow_mut();
                    < $ty as $crate::Extension>::on_load(&mut state);
                    let view = < $ty as $crate::Extension>::view(&state);
                    pluto::browser::ui::render_popup(&__pluto_flatten(&view));
                });
            }

            fn on_ui_event(id: String, event_type: String, value: String) {
                STATE.with(|s| {
                    let mut state = s.borrow_mut();
                    < $ty as $crate::Extension>::on_ui_event(
                        &mut state,
                        &id,
                        &event_type,
                        &value,
                    );
                    let view = < $ty as $crate::Extension>::view(&state);
                    pluto::browser::ui::render_popup(&__pluto_flatten(&view));
                });
            }
        }

        export!(GuestImpl);
    };
}

/// Prelude for extension authors.
pub mod prelude {
    pub use crate::{Extension, Widget, register_extension};
}
