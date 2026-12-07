//! Headless tab driver (record 126, M10 Rec 13 — WPT harness).
//!
//! Drives one renderer worker without the GUI shell: navigate to a URL,
//! evaluate JS in the page realm, wait for commits. The e2e tests in
//! `renderer.rs` drive the same worker through test-only helpers; this
//! is the public equivalent, used by the `pluto-wpt` runner crate.
//!
//! A tab reads its profile (cookies, storage, permissions) from HOME,
//! so spawning a tab points HOME at a fresh temp dir that is removed
//! on shutdown — the runner never touches the user's real profile.
//!
//! The worker is the in-process one ([`crate::renderer::run_worker`]):
//! it fetches directly (no broker, no separate process) and renders
//! through the same layout/paint pipeline the GUI uses, so it needs a
//! wgpu adapter — SwiftShader under `scripts/run-gate.sh`, a real GPU
//! on a desktop machine — exactly like the e2e tests.

use std::path::PathBuf;
use std::time::Duration;

use cosmic::iced::futures::channel::mpsc;
use cosmic::iced::futures::StreamExt;
use pluto_ipc::{command_channel, BrowserToRenderer, CommandSender, RendererToBrowser};
use tokio::task::JoinHandle;

use crate::renderer::run_worker;
use crate::Message;

/// What one [`HeadlessTab::eval_outcome`] call observed.
#[derive(Debug, Clone, PartialEq)]
pub enum EvalOutcome {
    /// The worker answered with the eval's string value.
    Answered(String),
    /// No answer within the deadline; the tab is still alive.
    NoAnswer,
    /// The worker's channels are closed: it is dead.
    Dead,
}

/// A fresh temp HOME for one headless tab, restored on drop. Mirrors
/// the `WorkerHomeGuard` in the renderer tests.
/// The guard holds the crate-wide `TEST_HOME_LOCK` for the tab's
/// whole lifetime: HOME is process-global, so a headless tab and a
/// renderer e2e test running in parallel would otherwise clobber
/// each other's profile (the same race the renderer tests' guard
/// exists for).
struct HomeGuard {
    old: Option<std::ffi::OsString>,
    dir: PathBuf,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl HomeGuard {
    fn temp() -> Self {
        let lock = crate::TEST_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join(format!("pluto-headless-home-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("headless home dir");
        let old = std::env::var_os("HOME");
        // SAFETY: HOME is only read by the persistence helpers, which
        // run on the tab thread spawned below; this guard lives until
        // the worker is shut down, and the runner is single-threaded
        // at spawn time. Same reasoning as the renderer tests'
        // `WorkerHomeGuard`.
        unsafe {
            std::env::set_var("HOME", &dir);
        }
        Self {
            old,
            dir,
            _lock: lock,
        }
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        // SAFETY: same as construction — the worker is gone by now
        // (shutdown awaits its end), so nothing reads HOME anymore.
        unsafe {
            match &self.old {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One renderer worker, driven without the shell.
pub struct HeadlessTab {
    cmd_tx: CommandSender,
    event_rx: mpsc::Receiver<Message>,
    handle: JoinHandle<()>,
    _home: HomeGuard,
}

impl HeadlessTab {
    /// Spawn a worker tab. Must be called from inside a tokio runtime.
    pub fn spawn() -> Self {
        let home = HomeGuard::temp();
        let (cmd_tx, cmd_rx) = command_channel();
        let (event_tx, event_rx) = mpsc::channel(100);
        let handle = tokio::spawn(run_worker(0, cmd_rx, event_tx));
        Self {
            cmd_tx,
            event_rx,
            handle,
            _home: home,
        }
    }

    /// Navigate the tab to `url`.
    pub async fn navigate(&self, url: &str) {
        let _ = self.cmd_tx.send(BrowserToRenderer::CommitNavigation {
            url: url.to_string(),
            state_json: None,
            traversal: false,
            scroll: (0.0, 0.0),
            no_referrer: false,
        });
    }

    /// The next renderer event, or `None` if the worker is gone.
    /// Other shell messages never arrive on this channel; they are
    /// skipped defensively rather than panicking the driver.
    pub async fn next_event(&mut self) -> Option<RendererToBrowser> {
        loop {
            match self.event_rx.next().await? {
                Message::RendererEvent(_, event) => return Some(event),
                _ => continue,
            }
        }
    }

    /// Wait for the worker to commit `url` (or fail the load), up to
    /// `timeout`. A crash also ends the wait with `false`.
    pub async fn wait_commit(&mut self, url: &str, timeout: Duration) -> bool {
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return false,
                event = self.next_event() => match event {
                    Some(RendererToBrowser::DidCommit { url: commit, .. }) if commit == url => {
                        return true;
                    }
                    Some(RendererToBrowser::LoadFailed { .. }) => return false,
                    Some(RendererToBrowser::RendererCrashed { .. }) => return false,
                    Some(_) => continue,
                    None => return false,
                },
            }
        }
    }

    /// Evaluate JS in the page realm (DevTools privileges: exactly
    /// like a script the page itself ran). Returns the formatted
    /// value — a string result comes back as the string itself —
    /// or `None` on timeout or a dead worker. Non-eval events that
    /// arrive meanwhile are skipped; a commit that lands during an
    /// eval is the caller's to re-wait for.
    pub async fn eval(&mut self, source: &str, timeout: Duration) -> Option<String> {
        match self.eval_outcome(source, timeout).await {
            EvalOutcome::Answered(result) => Some(result),
            EvalOutcome::NoAnswer | EvalOutcome::Dead => None,
        }
    }

    /// Like [`HeadlessTab::eval`], but distinguishes a worker that is
    /// busy (no answer within the deadline — the tab is still alive)
    /// from one that is dead (its channels are closed). The WPT
    /// runner needs the distinction: a slow layout pass in a debug
    /// build can stall an eval for many seconds without the worker
    /// being dead, and reporting that as a crash would be wrong
    /// (record 126: a 1295-node interpolation file stalled one eval
    /// for over 10 s under SwiftShader, then answered fine).
    pub async fn eval_outcome(&mut self, source: &str, timeout: Duration) -> EvalOutcome {
        if self
            .cmd_tx
            .send(BrowserToRenderer::DevToolsEval {
                source: source.to_string(),
            })
            .is_err()
        {
            return EvalOutcome::Dead;
        }
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return EvalOutcome::NoAnswer,
                event = self.next_event() => match event {
                    Some(RendererToBrowser::DevToolsEvalResult { result }) => {
                        return EvalOutcome::Answered(result);
                    }
                    Some(_) => continue,
                    None => return EvalOutcome::Dead,
                },
            }
        }
    }

    /// Shut the worker down and wait (bounded) for it to end.
    pub async fn shutdown(self) {
        let _ = self.cmd_tx.send(BrowserToRenderer::Shutdown);
        let _ = tokio::time::timeout(Duration::from_secs(10), self.handle).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// One-shot local server: serves `body` for the first request,
    /// then stops. Mirrors the shape of the renderer tests'
    /// `serve_routes`, minimal for one page.
    async fn serve_once(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        format!("http://127.0.0.1:{}/", addr.port())
    }

    #[tokio::test]
    async fn record126_headless_window_load_event_fires() {
        // Record 126: the window `load` event fires at parse
        // completion, for both addEventListener and window.onload.
        let page = "<!doctype html><title>load</title><script>\
            window.__load_listener = false; window.__load_prop = false;\
            window.addEventListener('load', function() { window.__load_listener = true; });\
            window.onload = function() { window.__load_prop = true; };\
            </script><p>x</p>";
        let url = serve_once(page).await;
        let mut tab = HeadlessTab::spawn();
        tab.navigate(&url).await;
        assert!(
            tab.wait_commit(&url, Duration::from_secs(20)).await,
            "local page commits"
        );
        // The load dispatch is a loop task: poll until both flags
        // read true (or time out — a missing load event fails here,
        // not silently in a WPT run).
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let listener = tab
                .eval("window.__load_listener", Duration::from_secs(5))
                .await;
            let prop = tab
                .eval("window.__load_prop", Duration::from_secs(5))
                .await;
            if listener.as_deref() == Some("true") && prop.as_deref() == Some("true") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "window load never fired (listener={listener:?}, onload={prop:?})"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tab.shutdown().await;
    }

    #[tokio::test]
    async fn record126_headless_tab_navigates_and_evals() {
        let url = serve_once("<!doctype html><title>hi</title><p>hello</p>").await;
        let mut tab = HeadlessTab::spawn();
        tab.navigate(&url).await;
        assert!(
            tab.wait_commit(&url, Duration::from_secs(20)).await,
            "local page commits"
        );
        assert_eq!(
            tab.eval("1 + 2", Duration::from_secs(10)).await.as_deref(),
            Some("3")
        );
        assert_eq!(
            tab.eval("document.title", Duration::from_secs(10))
                .await
                .as_deref(),
            Some("hi")
        );
        tab.shutdown().await;
    }
}
