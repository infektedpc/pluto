//! Popup mapping: the flat `ui-node` list a guest pushes across
//! `ui::render-popup` becomes a `NativeWidget` tree (Record 148,
//! M10 Rec 11).
//!
//! This is the "popup as native widgets" step: the tree the host
//! hands the shell is already native widgets — column/row/text/
//! button/slider/toggle — never a web view, never HTML. The shell
//! maps each variant to a libcosmic widget in its popup overlay
//! and routes user events back through `on-ui-event`, so the
//! extension re-renders with updated state.
//!
//! Validation is strict on purpose: node 0 must be a container,
//! every child index must be in range, and the tree must be
//! acyclic (a cycle would hang the shell's renderer). A guest
//! that pushes a malformed tree gets an error and its popup is
//! dropped — the shell never sees it.

use crate::host::ui::{ButtonProps, SliderProps, ToggleProps, UiNode, WidgetKind};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PopupError {
    #[error("popup tree is empty — node 0 must be a container")]
    Empty,
    #[error("popup root (node 0) is not a column or row")]
    RootNotContainer,
    #[error("node {0} lists child {1}, out of range (tree has {2} nodes)")]
    ChildOutOfRange(u32, u32, usize),
    #[error("popup tree has a cycle at node {0}")]
    Cycle(u32),
    #[error("popup tree has {0} nodes, over the 512-node cap")]
    TooManyNodes(usize),
}

/// One native widget in an extension popup.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeWidget {
    Column(Vec<NativeWidget>),
    Row(Vec<NativeWidget>),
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

impl NativeWidget {
    /// A one-line summary for the terminal / logs, e.g.
    /// `column[text("Active tab: …"), button("inc")]`.
    pub fn summarize(&self) -> String {
        match self {
            NativeWidget::Column(children) => format!(
                "column[{}]",
                children
                    .iter()
                    .map(NativeWidget::summarize)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            NativeWidget::Row(children) => format!(
                "row[{}]",
                children
                    .iter()
                    .map(NativeWidget::summarize)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            NativeWidget::Text(text) => format!("text({text:?})"),
            NativeWidget::Button { id, label, active } => {
                format!("button({id:?}, {label:?}, active={active})")
            }
            NativeWidget::Slider {
                id,
                label,
                min,
                max,
                value,
            } => format!("slider({id:?}, {label:?}, {value} in {min}..{max})"),
            NativeWidget::Toggle {
                id,
                label,
                checked,
            } => format!("toggle({id:?}, {label:?}, checked={checked})"),
        }
    }
}

/// Hard cap on popup nodes: a popup is a small chrome surface,
/// not a page. 512 nodes is far above anything a popup needs
/// and bounds the shell's work on a hostile tree.
pub const MAX_POPUP_NODES: usize = 512;

/// Map a flat node list to a native widget tree. Node 0 is the
/// root and must be a column or row.
pub fn map_popup(nodes: &[UiNode]) -> Result<NativeWidget, PopupError> {
    if nodes.is_empty() {
        return Err(PopupError::Empty);
    }
    if nodes.len() > MAX_POPUP_NODES {
        return Err(PopupError::TooManyNodes(nodes.len()));
    }
    if !matches!(
        nodes[0].kind,
        WidgetKind::Column | WidgetKind::Row
    ) {
        return Err(PopupError::RootNotContainer);
    }
    let mut visiting = vec![false; nodes.len()];
    map_node(nodes, 0, &mut visiting)
}

fn map_node(
    nodes: &[UiNode],
    index: usize,
    visiting: &mut [bool],
) -> Result<NativeWidget, PopupError> {
    if visiting[index] {
        return Err(PopupError::Cycle(index as u32));
    }
    visiting[index] = true;
    let node = &nodes[index];
    let widget = match &node.kind {
        WidgetKind::Column => {
            NativeWidget::Column(map_children(nodes, index, visiting)?)
        }
        WidgetKind::Row => NativeWidget::Row(map_children(nodes, index, visiting)?),
        WidgetKind::Text(text) => NativeWidget::Text(text.clone()),
        WidgetKind::Button(ButtonProps { id, label, active }) => NativeWidget::Button {
            id: id.clone(),
            label: label.clone(),
            active: *active,
        },
        WidgetKind::Slider(SliderProps {
            id,
            label,
            min,
            max,
            value,
        }) => NativeWidget::Slider {
            id: id.clone(),
            label: label.clone(),
            min: *min,
            max: *max,
            value: *value,
        },
        WidgetKind::Toggle(ToggleProps {
            id,
            label,
            checked,
        }) => NativeWidget::Toggle {
            id: id.clone(),
            label: label.clone(),
            checked: *checked,
        },
    };
    visiting[index] = false;
    Ok(widget)
}

fn map_children(
    nodes: &[UiNode],
    parent: usize,
    visiting: &mut [bool],
) -> Result<Vec<NativeWidget>, PopupError> {
    let node = &nodes[parent];
    let mut children = Vec::with_capacity(node.children.len());
    for &child in &node.children {
        let child = child as usize;
        if child >= nodes.len() {
            return Err(PopupError::ChildOutOfRange(
                parent as u32,
                child as u32,
                nodes.len(),
            ));
        }
        children.push(map_node(nodes, child, visiting)?);
    }
    Ok(children)
}
