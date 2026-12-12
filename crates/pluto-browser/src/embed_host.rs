//! The shell's [`EmbedView`] adapter (record 161, embed
//! split): one tab's renderer command channel behind the
//! host-facing `pluto-embed` surface. The libcosmic shell
//! drives each tab's page view through this — navigate,
//! resize, input, scroll, visibility — exactly the way an
//! embedding host would; shell-only traffic (downloads,
//! DevTools, broker, history sync, …) still goes through
//! `send_command_to` on the raw channel, because it has no
//! embed meaning.
//!
//! A failed send means the worker is gone: the channel is
//! cleared so the subscription restarts it and
//! `RendererReady` re-syncs state (the same rule
//! `send_command` always had).

use pluto_embed::{EmbedView, InputEvent, NavigateOptions};
use pluto_ipc::{BrowserToRenderer, CommandSender};

/// A tab's page view, borrowed from the tab's command
/// channel slot.
pub struct RendererView<'a> {
    tx: &'a mut Option<CommandSender>,
}

impl<'a> RendererView<'a> {
    pub fn new(tx: &'a mut Option<CommandSender>) -> Self {
        Self { tx }
    }

    fn send(&mut self, command: BrowserToRenderer) {
        if let Some(tx) = self.tx.as_ref()
            && tx.send(command).is_err()
        {
            *self.tx = None;
        }
    }
}

impl EmbedView for RendererView<'_> {
    fn navigate_with(&mut self, url: &str, options: NavigateOptions) {
        self.send(BrowserToRenderer::CommitNavigation {
            url: url.to_string(),
            state_json: options.state_json,
            traversal: options.traversal,
            scroll: options.scroll,
            no_referrer: options.no_referrer,
        });
    }

    fn resize(&mut self, width: f32, height: f32) {
        self.send(BrowserToRenderer::Resize { width, height });
    }

    fn input(&mut self, event: InputEvent) {
        self.send(BrowserToRenderer::InputEvent(event));
    }

    fn set_scroll(&mut self, x: f32, y: f32) {
        self.send(BrowserToRenderer::SetViewportScroll { x, y });
    }

    fn set_visible(&mut self, visible: bool) {
        // Per-tab visibility (record 151): this tab is or is
        // not the shell's active one. Window visibility is
        // the shell's separate `SetVisible` send.
        self.send(BrowserToRenderer::SetTabVisible { visible });
    }

    fn set_focused(&mut self, focused: bool) {
        self.send(BrowserToRenderer::SetFocused { focused });
    }

    fn set_dark_theme(&mut self, dark: bool) {
        self.send(BrowserToRenderer::SetTheme { dark });
    }

    fn shutdown(&mut self) {
        self.send(BrowserToRenderer::Shutdown);
    }
}
