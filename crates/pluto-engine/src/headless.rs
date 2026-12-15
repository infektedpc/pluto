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

use futures_channel::mpsc;
use futures_util::StreamExt;
use pluto_embed::{EmbedConfig, EmbedEvent, EmbedView, InputEvent, NavigateOptions};
use pluto_ipc::{command_channel, BrowserToRenderer, CommandSender, RendererToBrowser};
use tokio::task::JoinHandle;

use crate::renderer::run_worker_with_scripting;
use crate::EngineMessage;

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
    event_rx: mpsc::Receiver<EngineMessage>,
    handle: JoinHandle<()>,
    _home: HomeGuard,
}

impl HeadlessTab {
    /// Spawn a worker tab with the default config (JavaScript
    /// on). Must be called from inside a tokio runtime.
    pub fn spawn() -> Self {
        // Exactly the pre-171 spawn: no initial resize/theme/
        // visibility commands, so existing hosts (the WPT
        // runner) see byte-identical behaviour.
        Self::spawn_inner(EmbedConfig::default(), false)
    }

    /// Spawn a worker tab from an [`EmbedConfig`] (record
    /// 171): geometry, visibility, and theme are applied as
    /// the host's initial state, and `javascript: false`
    /// spawns the no-JS static widget mode — no QuickJS realm
    /// or media stack is ever created for the tab, page
    /// scripts never execute or fetch, and `<noscript>`
    /// content renders. Must be called from inside a tokio
    /// runtime.
    pub fn spawn_with_config(config: EmbedConfig) -> Self {
        Self::spawn_inner(config, true)
    }

    fn spawn_inner(config: EmbedConfig, apply_initial: bool) -> Self {
        let home = HomeGuard::temp();
        let (cmd_tx, cmd_rx) = command_channel();
        let (event_tx, event_rx) = mpsc::channel(100);
        let handle = tokio::spawn(run_worker_with_scripting(
            0,
            cmd_rx,
            event_tx,
            config.javascript,
        ));
        let mut tab = Self {
            cmd_tx,
            event_rx,
            handle,
            _home: home,
        };
        if apply_initial {
            tab.resize(config.width, config.height);
            tab.set_dark_theme(config.dark_theme);
            tab.set_visible(config.visible);
        }
        tab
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
                EngineMessage::RendererEvent(_, event) => return Some(event),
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

    /// The next event on the embed surface (record 161):
    /// worker messages translated by
    /// [`EmbedEvent::from_renderer`], shell-only traffic
    /// skipped. `None` when the worker is gone. This is what
    /// a non-shell host polls.
    pub async fn next_embed_event(&mut self) -> Option<EmbedEvent> {
        loop {
            let event = self.next_event().await?;
            if let Some(embed) = EmbedEvent::from_renderer(event) {
                return Some(embed);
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

    /// Capture the live page (Record 172, M10 Rec 12): the
    /// serialised post-JS DOM plus in-memory stylesheet
    /// assets, via the worker's `CaptureSnapshot` channel.
    /// `Err` on timeout, a dead worker, or the worker's own
    /// refusal (no page loaded, over the capture cap).
    pub async fn capture_snapshot(
        &mut self,
        timeout: Duration,
    ) -> Result<pluto_ipc::CapturedPage, String> {
        static NEXT_ID: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let request_id =
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self
            .cmd_tx
            .send(BrowserToRenderer::CaptureSnapshot { request_id })
            .is_err()
        {
            return Err("renderer worker is gone".to_string());
        }
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return Err("capture timed out".to_string()),
                event = self.next_event() => match event {
                    Some(RendererToBrowser::SnapshotCaptured {
                        request_id: got,
                        result,
                    }) if got == request_id => return result,
                    Some(_) => continue,
                    None => return Err("renderer worker is gone".to_string()),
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

/// Record 161 (embed split): the headless tab IS an embed
/// view — a non-shell host drives it through exactly the
/// `pluto-embed` surface the shell uses for its tabs. (The
/// inherent `navigate`/`shutdown` above stay for the WPT
/// runner; the trait's are the host-facing ones.)
impl EmbedView for HeadlessTab {
    fn navigate_with(&mut self, url: &str, options: NavigateOptions) {
        let _ = self.cmd_tx.send(BrowserToRenderer::CommitNavigation {
            url: url.to_string(),
            state_json: options.state_json,
            traversal: options.traversal,
            scroll: options.scroll,
            no_referrer: options.no_referrer,
        });
    }

    fn resize(&mut self, width: f32, height: f32) {
        let _ = self
            .cmd_tx
            .send(BrowserToRenderer::Resize { width, height });
    }

    fn input(&mut self, event: InputEvent) {
        let _ = self.cmd_tx.send(BrowserToRenderer::InputEvent(event));
    }

    fn set_scroll(&mut self, x: f32, y: f32) {
        let _ = self
            .cmd_tx
            .send(BrowserToRenderer::SetViewportScroll { x, y });
    }

    fn set_visible(&mut self, visible: bool) {
        // A headless view is its host's only view: per-tab
        // and window visibility move together.
        let _ = self
            .cmd_tx
            .send(BrowserToRenderer::SetTabVisible { visible });
        let _ = self
            .cmd_tx
            .send(BrowserToRenderer::SetVisible { visible });
    }

    fn set_focused(&mut self, focused: bool) {
        let _ = self
            .cmd_tx
            .send(BrowserToRenderer::SetFocused { focused });
    }

    fn set_dark_theme(&mut self, dark: bool) {
        let _ = self.cmd_tx.send(BrowserToRenderer::SetTheme { dark });
    }

    fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(BrowserToRenderer::Shutdown);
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

    /// Record 172 (M10 Rec 12): capture serialises the LIVE
    /// DOM — the script-mutated title/text, not the fetched
    /// bytes — and carries the fetched stylesheet as an asset
    /// from memory.
    #[tokio::test]
    async fn record172_capture_snapshot_live_dom_over_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let (ctype, body) = if req.contains("/style.css") {
                        ("text/css", "p { color: rgb(1, 2, 3); }")
                    } else {
                        (
                            "text/html",
                            "<!doctype html><title>before</title>                             <link rel=stylesheet href=/style.css>                             <p id=x>static</p>                             <script>document.title='after';                             document.getElementById('x').textContent='mutated-live';</script>",
                        )
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let url = format!("http://127.0.0.1:{}/page", addr.port());
        let mut tab = HeadlessTab::spawn();
        tab.navigate(&url).await;
        assert!(
            tab.wait_commit(&url, Duration::from_secs(20)).await,
            "local page commits"
        );
        // Wait for the script mutation to land.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let title = tab.eval("document.title", Duration::from_secs(5)).await;
            if title.as_deref() == Some("after") {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "script never ran");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let page = tab
            .capture_snapshot(Duration::from_secs(10))
            .await
            .expect("capture succeeds");
        assert_eq!(page.url, url);
        assert_eq!(page.title, "after");
        assert!(
            page.html.contains("mutated-live"),
            "live DOM text captured: {}",
            page.html
        );
        assert!(
            !page.html.contains(">static<"),
            "fetched bytes must not win over live DOM: {}",
            page.html
        );
        assert!(page.captured_at_unix_ms > 0);
        let css = page
            .assets
            .iter()
            .find(|a| a.url.ends_with("/style.css"))
            .expect("stylesheet asset captured from memory");
        assert_eq!(css.mime_type, "text/css");
        assert!(String::from_utf8_lossy(&css.data).contains("rgb(1, 2, 3)"));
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

    /// Record 161 (embed split): a non-shell host drives the
    /// engine through ONLY the `pluto-embed` surface —
    /// `EmbedView` to navigate/resize, `EmbedEvent` for
    /// title/commit/frame, `EmbedRenderer` to draw the frame
    /// into a texture the host provides — and the pixels are
    /// the page's, not blank. Needs a wgpu adapter;
    /// `PLUTO_REQUIRE_GPU=1` makes a missing adapter a
    /// failure, not a skip (record 117 rule).
    #[tokio::test]
    async fn record161_embed_host_navigates_and_renders() {
        use pluto_embed::EmbedRenderer;
        let page = "<!doctype html><title>embed</title>\
            <body style=\"margin:0;background:#ff0000\">\
            <p style=\"color:#ffffff\">hello embed</p></body>";
        let url = serve_once(page).await;
        let mut view = HeadlessTab::spawn();
        EmbedView::resize(&mut view, 800.0, 600.0);
        EmbedView::navigate(&mut view, &url);
        // Poll the embed surface until the commit, the title,
        // and a non-empty frame have all arrived.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let (mut committed, mut titled, mut frame) = (false, false, None);
        while !(committed && titled && frame.is_some()) {
            let event = tokio::time::timeout_at(deadline, view.next_embed_event())
                .await
                .expect("embed events arrive before the deadline")
                .expect("worker alive");
            match event {
                EmbedEvent::NavigationCommitted { url: got, .. } => {
                    assert_eq!(got, url);
                    committed = true;
                }
                EmbedEvent::TitleChanged { title } => {
                    assert_eq!(title, "embed");
                    titled = true;
                }
                EmbedEvent::FrameReady(f) if !f.display.0.is_empty() => {
                    frame = Some(f);
                }
                _ => {}
            }
        }
        let frame = frame.expect("a frame arrived");
        // Draw it into a host texture and read the pixels back.
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: true,
            })
            .await;
        let adapter = match adapter {
            Ok(adapter) => adapter,
            Err(err) => {
                assert!(
                    std::env::var_os("PLUTO_REQUIRE_GPU").is_none(),
                    "PLUTO_REQUIRE_GPU set but no adapter: {err:?}"
                );
                view.shutdown().await;
                return;
            }
        };
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("pluto record161 embed host"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            })
            .await
            .expect("device");
        const W: u32 = 256;
        const H: u32 = 192;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pluto record161 embed target"),
            size: wgpu::Extent3d {
                width: W,
                height: H,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pluto record161 embed readback"),
            size: (W * H * 4) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut renderer = EmbedRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pluto record161 embed encoder"),
        });
        renderer.render(
            &device,
            &queue,
            &mut encoder,
            &target,
            &frame,
            (800.0, 600.0),
            (0.0, 0.0),
            (0, 0, W, H),
            W as f32 / 800.0,
        );
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(W * 4),
                    rows_per_image: Some(H),
                },
            },
            wgpu::Extent3d {
                width: W,
                height: H,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        let (tx, rx) = tokio::sync::oneshot::channel();
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("device poll");
        rx.await.expect("readback callback").expect("map readback");
        let rgba = staging.slice(..).get_mapped_range().to_vec();
        staging.unmap();
        // Bottom-centre is page background: the page's red,
        // not blank/white/black.
        let center = (((H - 8) * W + W / 2) * 4) as usize;
        assert_eq!(
            &rgba[center..center + 4],
            &[255, 0, 0, 255],
            "embedded frame renders the page's red background"
        );
        view.shutdown().await;
    }

    /// Record 170: WebGL end to end over local HTTP — a real
    /// page creates a context, compiles shaders, draws a
    /// triangle through the production host, and reads the
    /// centre pixel back into `document.title`.
    #[tokio::test]
    async fn record170_webgl_triangle_over_http() {
        let page = "<!doctype html><title>webgl-pending</title>\
            <canvas id=\"c\" width=\"64\" height=\"64\"></canvas><script>\
            try {\
              const gl = document.getElementById('c').getContext('webgl');\
              if (!gl) { document.title = 'webgl:null'; } else {\
                const compile = (type, src) => {\
                  const shader = gl.createShader(type);\
                  gl.shaderSource(shader, src);\
                  gl.compileShader(shader);\
                  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS))\
                    throw new Error(gl.getShaderInfoLog(shader));\
                  return shader;\
                };\
                const program = gl.createProgram();\
                gl.attachShader(program, compile(gl.VERTEX_SHADER,\
                  'attribute vec2 pos; void main() {'\
                  + ' gl_Position = vec4(pos, 0.0, 1.0); }'));\
                gl.attachShader(program, compile(gl.FRAGMENT_SHADER,\
                  'precision mediump float; void main() {'\
                  + ' gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }'));\
                gl.linkProgram(program);\
                if (!gl.getProgramParameter(program, gl.LINK_STATUS))\
                  throw new Error(gl.getProgramInfoLog(program));\
                gl.useProgram(program);\
                const buffer = gl.createBuffer();\
                gl.bindBuffer(gl.ARRAY_BUFFER, buffer);\
                gl.bufferData(gl.ARRAY_BUFFER,\
                  new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);\
                const loc = gl.getAttribLocation(program, 'pos');\
                gl.enableVertexAttribArray(loc);\
                gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);\
                gl.viewport(0, 0, 64, 64);\
                gl.clearColor(0, 0, 1, 1);\
                gl.clear(gl.COLOR_BUFFER_BIT);\
                gl.drawArrays(gl.TRIANGLES, 0, 3);\
                const px = new Uint8Array(4);\
                gl.readPixels(32, 32, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);\
                document.title = 'webgl:' + Array.from(px).join(',')\
                  + ':' + gl.getError();\
              }\
            } catch (e) { document.title = 'webgl:err:' + e.message; }\
            </script>";
        let url = serve_once(page).await;
        let mut tab = HeadlessTab::spawn();
        tab.navigate(&url).await;
        assert!(
            tab.wait_commit(&url, Duration::from_secs(20)).await,
            "local WebGL page commits"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let title = loop {
            let title = tab
                .eval("document.title", Duration::from_secs(5))
                .await
                .unwrap_or_default();
            if title.starts_with("webgl:") {
                break title;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "WebGL page never reported (title={title:?})"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        if title == "webgl:null" {
            assert!(
                std::env::var_os("PLUTO_REQUIRE_GPU").is_none(),
                "PLUTO_REQUIRE_GPU set but the page got no WebGL context"
            );
        } else {
            assert_eq!(title, "webgl:255,0,0,255:0");
        }
        tab.shutdown().await;
    }

    /// Record 171 (no-JS static widget mode), end to end over
    /// local HTTP through ONLY the embed surface: a page whose
    /// inline + external scripts mutate the title, with a
    /// `<noscript>` block and a link. With `javascript: false`
    /// the title never mutates, the external script is never
    /// even fetched, the noscript text paints (glyph count),
    /// eval answers honestly that JS is disabled (no realm
    /// exists to eval in), and the link still navigates. The
    /// same page with JS on mutates and fetches, as today.
    #[tokio::test]
    async fn record171_no_js_mode_static_page() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // Routes server with a hit counter for the script.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let script_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits = std::sync::Arc::clone(&script_hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let hits = std::sync::Arc::clone(&hits);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]);
                    let path = request
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let (content_type, body): (&str, String) = match path.as_str() {
                        "/x.js" => {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (
                                "text/javascript",
                                "document.title = 'mutated-external';".to_string(),
                            )
                        }
                        "/two" => (
                            "text/html",
                            "<!doctype html><title>two</title><p>second page</p>".to_string(),
                        ),
                        _ => (
                            "text/html",
                            "<!doctype html><title>static</title>                             <style>body{margin:0} a{display:block;width:200px;height:40px}</style>                             <a href=\"/two\">go-two</a>                             <noscript><p>noscript-visible-text</p></noscript>                             <script>document.title = 'mutated-inline';</script>                             <script src=\"/x.js\"></script>"
                                .to_string(),
                        ),
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let two_url = format!("http://127.0.0.1:{}/two", addr.port());

        fn glyph_count(frame: &pluto_embed::Frame) -> usize {
            frame
                .display
                .0
                .iter()
                .map(|item| match item {
                    pluto_paint::DisplayItem::Glyphs { glyphs, .. } => glyphs.len(),
                    _ => 0,
                })
                .sum()
        }

        // --- No-JS view ---
        let mut view = HeadlessTab::spawn_with_config(EmbedConfig {
            javascript: false,
            ..EmbedConfig::default()
        });
        EmbedView::navigate(&mut view, &url);
        // Collect until commit + a painted frame, then settle
        // briefly so a (buggy) late script would have landed.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let (mut committed, mut titles, mut glyphs) = (false, Vec::new(), 0usize);
        while !committed || glyphs == 0 {
            let event = tokio::time::timeout_at(deadline, view.next_embed_event())
                .await
                .expect("embed events arrive before the deadline")
                .expect("worker alive");
            match event {
                EmbedEvent::NavigationCommitted { url: got, .. } => {
                    assert_eq!(got, url);
                    committed = true;
                }
                EmbedEvent::TitleChanged { title } => titles.push(title),
                EmbedEvent::FrameReady(frame) => {
                    glyphs = glyphs.max(glyph_count(&frame));
                }
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            script_hits.load(Ordering::SeqCst),
            0,
            "external script must not even be fetched in no-JS mode"
        );
        assert!(
            titles.iter().all(|t| t == "static"),
            "title must never mutate without JS: {titles:?}"
        );
        // "go-two" (6) + "noscript-visible-text" (21) glyphs.
        assert!(
            glyphs >= 27,
            "noscript text paints in no-JS mode (glyphs={glyphs})"
        );
        // No realm exists: eval says so honestly.
        assert_eq!(
            view.eval("1 + 2", Duration::from_secs(5)).await.as_deref(),
            Some("JavaScript is disabled in this view (no-JS mode).")
        );
        // The link still navigates: click at (20, 20), inside
        // the 200x40 block link at the top-left.
        for kind in [pluto_embed::PointerKind::Down, pluto_embed::PointerKind::Up] {
            EmbedView::input(
                &mut view,
                InputEvent::Pointer {
                    kind,
                    x: 20.0,
                    y: 20.0,
                    button: Some(0),
                    buttons: 1,
                    modifiers: pluto_embed::Modifiers::default(),
                    timestamp_ms: 0,
                    pointer_id: 0,
                },
            );
        }
        assert!(
            view.wait_commit(&two_url, Duration::from_secs(20)).await,
            "link click navigates in no-JS mode"
        );
        view.shutdown().await;

        // --- Same page, JS on (today's behaviour) ---
        let mut tab = HeadlessTab::spawn();
        tab.navigate(&url).await;
        assert!(
            tab.wait_commit(&url, Duration::from_secs(20)).await,
            "local page commits with JS on"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let title = tab
                .eval("document.title", Duration::from_secs(5))
                .await
                .unwrap_or_default();
            if title == "mutated-external" {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "scripts must run with JS on (title={title:?})"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            script_hits.load(Ordering::SeqCst) >= 1,
            "external script fetched with JS on"
        );
        tab.shutdown().await;
    }

    /// Record 174: import maps end to end — a page whose
    /// module imports the bare specifier `react` (github.com's
    /// shape) resolves it through `<script type="importmap">`,
    /// the mapped module is pre-fetched through the normal
    /// loader, and the entry executes.
    #[tokio::test]
    async fn record174_import_map_bare_specifier_over_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let path = request
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let (content_type, body) = match path.as_str() {
                        "/react.js" => (
                            "text/javascript",
                            "export const version = '19';".to_string(),
                        ),
                        "/main.js" => (
                            "text/javascript",
                            "import { version } from 'react'; \
                             document.title = 'react:' + version;"
                                .to_string(),
                        ),
                        _ => (
                            "text/html",
                            "<!doctype html><title>importmap</title>\
                             <script type=\"importmap\">\
                             {\"imports\":{\"react\":\"/react.js\"}}\
                             </script>\
                             <script type=\"module\" src=\"/main.js\"></script>\
                             <p>x</p>"
                                .to_string(),
                        ),
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let url = format!("http://127.0.0.1:{}/", addr.port());
        let mut tab = HeadlessTab::spawn();
        tab.navigate(&url).await;
        assert!(
            tab.wait_commit(&url, Duration::from_secs(20)).await,
            "import-map page commits"
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let title = tab
                .eval("document.title", Duration::from_secs(5))
                .await
                .unwrap_or_default();
            if title == "react:19" {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "bare specifier never resolved through the import map (title={title:?})"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tab.shutdown().await;
    }
}
