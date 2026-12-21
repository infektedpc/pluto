//! GPU viewport: the web page renders into this shader widget.
//!
//! libcosmic renders with wgpu under the hood, so `cosmic::iced::widget::Shader`
//! hands the engine the shared `wgpu::Device`, `wgpu::Queue`, and render pass
//! directly -- no CPU pixel readbacks. The `Program` produces a `Primitive`
//! per frame; `Primitive::prepare` uploads the display-list vertex buffers
//! and glyph atlas through [`PaintRenderer`], and `Primitive::render` draws
//! them into the viewport's scissored region of the window texture.
//!
//! Import notes (verified against the pinned libcosmic rev `ecc5fe4`):
//! - The shader widget is NOT `cosmic::widget::shader`; it lives at
//!   `cosmic::iced::widget::shader`.
//! - The wgpu crate is NOT `cosmic::iced_wgpu::wgpu`; it is re-exported as
//!   `cosmic::iced::wgpu`, and it is wgpu 28 -- the same version the
//!   workspace pins, so these types match the shared device exactly.

use cosmic::iced::wgpu;
use cosmic::iced::widget::shader::{self, Pipeline, Primitive, Program};
use cosmic::iced::{Rectangle, mouse};
use pluto_paint::renderer::PaintRenderer;
use pluto_paint::{DecodedImage, DisplayList, ResourceId, ResourceTable};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Record 159: tab thumbnail capture size. 256 wide keeps the
/// readback row at exactly 1024 bytes (256-aligned for
/// `copy_texture_to_buffer`); the preview shows it at 232x130.
pub const THUMBNAIL_WIDTH: u32 = 256;
pub const THUMBNAIL_HEIGHT: u32 = 144;

/// Record 159: one tab's captured thumbnail + capture state,
/// shared shell <-> viewport by `Arc<Mutex>` (same pattern as
/// `video_dirty`: the primitive must be `Send + Sync`, and the
/// readback callback writes from wgpu's thread). Capture runs
/// in `Primitive::prepare` — the only place the shell holds
/// the device/queue plus the tab's display list — rendering
/// the list offscreen at thumbnail size with a dedicated
/// `PaintRenderer`, then an async map readback into `image`.
/// Only the ACTIVE tab's viewport exists, so a background tab
/// captures when it is next shown (its commit-time request
/// stays pending); a tab that never painted honestly has no
/// thumbnail and the preview says so.
#[derive(Debug, Default)]
pub struct ThumbnailSlot {
    pub image: Option<DecodedImage>,
    /// Display-list pointer the stored image was captured from.
    captured_ptr: usize,
    /// A capture was requested (at `DidCommit`) once the
    /// display list is no longer this pointer — the list that
    /// was showing when the commit landed is the OLD page, and
    /// capturing it would label the new tab with the old page.
    requested_after: Option<usize>,
    seen_ptr: usize,
    seen_since: Option<Instant>,
    last_capture: Option<Instant>,
    in_flight: bool,
    /// Bumped on clear (new navigation): a readback landing
    /// after the clear belongs to the old page and is dropped.
    generation: u64,
}

pub type SharedThumbnail = Arc<Mutex<ThumbnailSlot>>;

impl ThumbnailSlot {
    /// New navigation: the old page's thumbnail must not show
    /// for the new page.
    pub fn clear(&mut self) {
        self.image = None;
        self.captured_ptr = 0;
        self.requested_after = None;
        self.seen_ptr = 0;
        self.seen_since = None;
        self.last_capture = None;
        self.generation += 1;
    }

    /// `DidCommit`: capture once a list other than the one
    /// currently showing (`current_ptr`) is presented.
    pub fn request(&mut self, current_ptr: usize) {
        self.requested_after = Some(current_ptr);
    }

    /// Should `prepare` capture this list now? Pure decision,
    /// unit-tested: requested-and-new-list captures at once;
    /// no image yet captures once the list is stable 500 ms
    /// (a tab restored/shown without a fresh commit); a changed
    /// list refreshes at most every 2 s (images landing, late
    /// stylesheets) — never per frame.
    fn decide(&mut self, ptr: usize, non_empty: bool, now: Instant) -> bool {
        if !non_empty || self.in_flight || ptr == self.captured_ptr {
            return false;
        }
        if self.seen_ptr != ptr {
            self.seen_ptr = ptr;
            self.seen_since = Some(now);
        }
        if let Some(after) = self.requested_after
            && after != ptr
        {
            return true;
        }
        if self.image.is_none() {
            return self
                .seen_since
                .is_some_and(|since| now.duration_since(since) >= Duration::from_millis(500));
        }
        self.last_capture
            .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(2))
    }
}

#[derive(Debug, Clone)]
pub struct WebViewport {
    pub clear_color: [f32; 4],
    /// The page to draw; empty until M1.4 wires fetch -> parse -> layout.
    pub display: Arc<DisplayList>,
    /// The resource table the display list's image/blob ids resolve
    /// against. Owned by the shell's compositor holder (Stage 4 #3);
    /// empty until M3 produces images.
    pub resources: Arc<ResourceTable>,
    /// The compositor holder's scroll offset, in page pixels. It is
    /// a view transform only: the renderer subtracts it in the
    /// vertex shader, so a wheel event never round-trips to layout.
    pub scroll: (f32, f32),
    /// Frame-blob ids whose RGBA pixels changed since the last
    /// presented primitive (Stage 16, M8 Phase 2, Rec 5):
    /// shared with the shell's tab (`Arc<Mutex>` — the
    /// primitive must be `Send + Sync`). Drained in
    /// `prepare()`, never copied: an id is advanced exactly
    /// once per conversion.
    pub video_dirty: Arc<std::sync::Mutex<HashSet<ResourceId>>>,
    /// The cursor shape the worker last asked for (Stage 25):
    /// the page's shape under the pointer — `None` (the arrow)
    /// until the first `CursorChanged`. `mouse_interaction`
    /// returns it when the cursor is over the viewport, so the
    /// shape follows the page under the pointer instead of
    /// staying the iced default arrow.
    pub cursor: mouse::Interaction,
    /// Record 159: the active tab's thumbnail slot — capture
    /// requests land here at commit, `prepare` captures into
    /// it, the hover preview reads it.
    pub thumbnail: SharedThumbnail,
}

/// State the viewport widget keeps across frames: the last widget
/// bounds reported to the app, so a bounds change is published once.
#[derive(Debug, Default)]
pub struct ViewportState {
    last_reported: Option<(f32, f32)>,
}

impl Program<crate::Message> for WebViewport {
    type State = ViewportState;
    type Primitive = WebPrimitive;

    /// Report the widget's bounds to the app when they change, and
    /// publish pointer + wheel events. The bounds are the page area
    /// (window minus chrome) — the true layout viewport. iced calls
    /// this on every event, including the `RedrawRequested` that
    /// follows a resize's relayout, so the bounds here are current
    /// (the resize event itself still sees the pre-resize layout,
    /// but it publishes nothing: the bounds are unchanged from the
    /// last report then). Publishing only on change means one
    /// message per frame during a drag-resize, and nothing at all
    /// for mouse moves with unchanged bounds. The app re-lays out
    /// from the retained document and skips the message entirely if
    /// the size is unchanged.
    ///
    /// Pointer/wheel events publish widget coordinates; the shell
    /// adds the scroll offset and forwards page coordinates to the
    /// worker (Stage 8 Rec 9, InputEvent v3). The wheel delta is
    /// forwarded raw with its mode — the worker scales lines
    /// (×16 px) and pages (× viewport) itself. A wheel with no
    /// cursor position (cursor outside the window) is dropped: it
    /// cannot be targeted.
    fn update(
        &self,
        state: &mut Self::State,
        event: &cosmic::iced::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<shader::Action<crate::Message>> {
        let widget_pos = |pos: cosmic::iced::Point| (pos.x - bounds.x, pos.y - bounds.y);
        if let cosmic::iced::Event::Mouse(mouse::Event::WheelScrolled { delta }) = event
            && let Some(pos) = cursor.position()
        {
            // iced's ScrollDelta sign is "content moves with
            // the wheel": wheel-down is negative (iced's own
            // scrollable negates it). The worker, the JS
            // WheelEvent delta, and the compositor all use
            // browser sign: positive = scroll down/right.
            // Forwarding raw inverted every wheel tick — at
            // the top of a page, wheel-down clamped to 0 and
            // nothing moved (Joel on-box, 2026-12-16).
            let (dx, dy, delta_mode) = match delta {
                mouse::ScrollDelta::Lines { x, y } => (-*x, -*y, pluto_ipc::DeltaMode::Line),
                mouse::ScrollDelta::Pixels { x, y } => (-*x, -*y, pluto_ipc::DeltaMode::Pixel),
            };
            let (x, y) = widget_pos(pos);
            return Some(shader::Action::publish(crate::Message::Scrolled {
                x,
                y,
                dx,
                dy,
                delta_mode,
            }));
        }
        if let cosmic::iced::Event::Mouse(mouse::Event::CursorMoved { position }) = event {
            let (x, y) = widget_pos(*position);
            return Some(shader::Action::publish(crate::Message::PointerMoved {
                x,
                y,
            }));
        }
        if let cosmic::iced::Event::Mouse(mouse::Event::ButtonPressed(button)) = event
            && let Some(pos) = cursor.position()
        {
            let (x, y) = widget_pos(pos);
            return Some(shader::Action::publish(crate::Message::PointerDown {
                x,
                y,
                button: button_number(button),
            }));
        }
        if let cosmic::iced::Event::Mouse(mouse::Event::ButtonReleased(button)) = event
            && let Some(pos) = cursor.position()
        {
            let (x, y) = widget_pos(pos);
            return Some(shader::Action::publish(crate::Message::PointerUp {
                x,
                y,
                button: button_number(button),
            }));
        }
        let size = (bounds.width, bounds.height);
        if state.last_reported != Some(size) {
            state.last_reported = Some(size);
            return Some(shader::Action::publish(crate::Message::ViewportResized(
                size.0, size.1,
            )));
        }
        None
    }

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: mouse::Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        WebPrimitive {
            bounds,
            clear_color: self.clear_color,
            display: Arc::clone(&self.display),
            resources: Arc::clone(&self.resources),
            scroll: self.scroll,
            video_dirty: Arc::clone(&self.video_dirty),
            thumbnail: Arc::clone(&self.thumbnail),
        }
    }

    /// The cursor shape over the page (Stage 25): the worker's
    /// shape when the cursor is over the viewport, the iced
    /// default (arrow) otherwise. iced re-queries this on every
    /// update cycle, so a stored shape applies without a mouse
    /// move — and a shape for a tab that is no longer showing
    /// never leaks onto another widget, because the bounds test
    /// fails once the pointer leaves the viewport.
    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if cursor.is_over(bounds) {
            self.cursor
        } else {
            mouse::Interaction::default()
        }
    }
}

#[derive(Debug)]
pub struct WebPrimitive {
    bounds: Rectangle,
    clear_color: [f32; 4],
    display: Arc<DisplayList>,
    resources: Arc<ResourceTable>,
    scroll: (f32, f32),
    video_dirty: Arc<std::sync::Mutex<HashSet<ResourceId>>>,
    thumbnail: SharedThumbnail,
}

pub struct WebRenderPipeline {
    renderer: PaintRenderer,
    /// Record 159: dedicated renderer for thumbnail capture —
    /// its own buffers/uniforms, so a capture never disturbs
    /// the frame being presented. Created lazily on first
    /// capture (pipeline compile once, then reused).
    thumbnail_renderer: Option<PaintRenderer>,
}

impl Pipeline for WebRenderPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        Self {
            renderer: PaintRenderer::new(device, format),
            thumbnail_renderer: None,
        }
    }
}

impl Primitive for WebPrimitive {
    type Pipeline = WebRenderPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _bounds: &Rectangle,
        viewport: &shader::Viewport,
    ) {
        // Upload the display-list vertex buffers and any new glyphs.
        // `self.clear_color` is the fallback page background when the
        // display list has no canvas fill yet.
        let _ = self.clear_color;
        // Stage 16 (M8 Phase 2, Rec 5): re-upload every video
        // frame whose pixels changed since the last primitive —
        // `advance_image_frame` marks the texture dirty so
        // `prepare()` below re-uploads just that texture (the
        // pre-existing gap: nothing called this for animated
        // images either — video is the first caller). The set
        // drains here, so an id is advanced once per conversion.
        for id in self.video_dirty.lock().unwrap().drain() {
            pipeline.renderer.advance_image_frame(id);
        }
        // Display scale = device px per list px: the list is
        // already page-zoom scaled and bounds are logical px,
        // so this is the window scale factor alone. It drives
        // glyph atlas raster size, SDF AA width and hairline
        // snapping in prepare_scaled.
        pipeline.renderer.prepare_scaled(
            &self.display,
            &self.resources,
            device,
            queue,
            (self.bounds.width, self.bounds.height),
            self.scroll,
            viewport.scale_factor() as f32,
        );
        // Record 159: thumbnail capture, when the slot's
        // decision says so (commit request / first stable list /
        // 2 s refresh) — after the real prepare, with its own
        // renderer, so the presented frame is untouched.
        let ptr = Arc::as_ptr(&self.display) as usize;
        let capture = {
            let mut slot = self.thumbnail.lock().unwrap();
            slot.decide(ptr, !self.display.0.is_empty(), Instant::now())
        };
        if capture {
            capture_thumbnail(
                pipeline,
                device,
                queue,
                &self.display,
                &self.resources,
                (self.bounds.width, self.bounds.height),
                self.scroll,
                &self.thumbnail,
            );
        }
    }

    fn render(
        &self,
        pipeline: &Self::Pipeline,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        clip_bounds: &Rectangle<u32>,
    ) {
        // Load, don't clear: the target is the whole window texture and the
        // shell chrome (nav bar, divider) lives in it too. The page
        // background gets painted as a quad covering `self.bounds`.
        // Record 115: the renderer owns the passes now (it takes the
        // encoder + target) — the backdrop path ends the page pass
        // mid-frame for its capture + blur + composite, which an
        // already-begun pass cannot do. Without `backdrop-filter`
        // the frame is still one pass into this target, Load, with
        // the viewport + scissor below as its outer bound.
        // The widget rect (physical px) and the physical-per-layout-px
        // scale: per-run scissors are page-space rects, converted
        // inside `render` — `bounds.width` is the widget's layout
        // width, so the ratio is the scale.
        let scale = if self.bounds.width > 0.0 {
            clip_bounds.width as f32 / self.bounds.width
        } else {
            1.0
        };
        pipeline.renderer.render(
            encoder,
            target,
            (
                clip_bounds.x,
                clip_bounds.y,
                clip_bounds.width,
                clip_bounds.height,
            ),
            scale,
        );
    }
}

/// Record 159: render `display` offscreen at thumbnail size
/// and read it back into the slot. The list is page-space at
/// the window's width; preparing with a viewport cropped to
/// the thumbnail aspect (width x width*9/16) and rendering
/// into 256x144 with the matching scale shows the top of the
/// visible page at correct aspect — what a tab preview is.
/// Readback is async (`map_async`): the callback stores the
/// pixels, so `prepare` never blocks on the GPU. A clear()
/// (new navigation) during the readback drops the result via
/// the generation check.
#[allow(clippy::too_many_arguments)]
fn capture_thumbnail(
    pipeline: &mut WebRenderPipeline,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    display: &DisplayList,
    resources: &ResourceTable,
    bounds: (f32, f32),
    scroll: (f32, f32),
    slot: &SharedThumbnail,
) {
    if bounds.0 <= 0.0 {
        return;
    }
    let (generation, ptr) = {
        let mut slot = slot.lock().unwrap();
        if slot.in_flight {
            return;
        }
        slot.in_flight = true;
        (slot.generation, display as *const DisplayList as usize)
    };
    let renderer = pipeline
        .thumbnail_renderer
        .get_or_insert_with(|| PaintRenderer::new(device, wgpu::TextureFormat::Rgba8Unorm));
    let viewport = (
        bounds.0,
        bounds.0 * THUMBNAIL_HEIGHT as f32 / THUMBNAIL_WIDTH as f32,
    );
    // Thumbnail target scale: device (thumbnail) px per list px.
    renderer.prepare_scaled(
        display,
        resources,
        device,
        queue,
        viewport,
        scroll,
        THUMBNAIL_WIDTH as f32 / bounds.0,
    );
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pluto tab thumbnail"),
        size: wgpu::Extent3d {
            width: THUMBNAIL_WIDTH,
            height: THUMBNAIL_HEIGHT,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pluto tab thumbnail readback"),
        size: (THUMBNAIL_WIDTH * THUMBNAIL_HEIGHT * 4) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("pluto tab thumbnail encoder"),
    });
    renderer.render(
        &mut encoder,
        &view,
        (0, 0, THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT),
        THUMBNAIL_WIDTH as f32 / bounds.0,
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
                bytes_per_row: Some(THUMBNAIL_WIDTH * 4),
                rows_per_image: Some(THUMBNAIL_HEIGHT),
            },
        },
        wgpu::Extent3d {
            width: THUMBNAIL_WIDTH,
            height: THUMBNAIL_HEIGHT,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let slot = Arc::clone(slot);
    let staging_readback = staging.clone();
    staging
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let mut slot = slot.lock().unwrap();
            slot.in_flight = false;
            if result.is_err() || slot.generation != generation {
                return;
            }
            let rgba = staging_readback.slice(..).get_mapped_range().to_vec();
            staging_readback.unmap();
            slot.image = Some(DecodedImage {
                width: THUMBNAIL_WIDTH,
                height: THUMBNAIL_HEIGHT,
                rgba,
            });
            slot.captured_ptr = ptr;
            slot.requested_after = None;
            slot.last_capture = Some(Instant::now());
        });
}

/// The IPC button number for an iced mouse button (Stage 8 Rec 9):
/// 0 = left, 1 = middle, 2 = right, 3 = back, 4 = forward. Any
/// other button shares 5 — the worker only distinguishes the left
/// button (click synthesis); the rest get `:active` only.
fn button_number(button: &mouse::Button) -> u8 {
    match button {
        mouse::Button::Left => 0,
        mouse::Button::Middle => 1,
        mouse::Button::Right => 2,
        mouse::Button::Back => 3,
        mouse::Button::Forward => 4,
        mouse::Button::Other(_) => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Record 159: capture decision — a commit request waits
    /// for a NEW list (never captures the old page), a stable
    /// list captures once, a changed list refreshes only after
    /// 2 s, empty/in-flight never captures, clear drops the
    /// image and bumps the generation.
    #[test]
    fn record159_thumbnail_decide() {
        let t0 = Instant::now();
        let mut slot = ThumbnailSlot::default();
        assert!(!slot.decide(11, false, t0), "empty list never captures");
        slot.request(11);
        assert!(!slot.decide(11, true, t0), "old page list not captured");
        assert!(slot.decide(22, true, t0), "new list after commit captures");
        slot.in_flight = true;
        assert!(
            !slot.decide(33, true, t0),
            "in flight never double-captures"
        );
        slot.in_flight = false;
        slot.image = Some(DecodedImage {
            width: THUMBNAIL_WIDTH,
            height: THUMBNAIL_HEIGHT,
            rgba: vec![0; (THUMBNAIL_WIDTH * THUMBNAIL_HEIGHT * 4) as usize],
        });
        slot.captured_ptr = 22;
        slot.requested_after = None;
        slot.last_capture = Some(t0);
        assert!(
            !slot.decide(22, true, t0 + Duration::from_secs(10)),
            "same list"
        );
        assert!(
            !slot.decide(33, true, t0 + Duration::from_secs(1)),
            "changed list inside 2 s does not refresh"
        );
        assert!(
            slot.decide(33, true, t0 + Duration::from_secs(2)),
            "changed list after 2 s refreshes"
        );
        let generation = slot.generation;
        slot.clear();
        assert!(slot.image.is_none());
        assert_eq!(slot.generation, generation + 1);
        // No image + no request: stable list captures at 500 ms.
        assert!(!slot.decide(44, true, t0));
        assert!(slot.decide(44, true, t0 + Duration::from_millis(500)));
    }

    /// Record 159: a real display list renders offscreen into
    /// the slot at thumbnail dimensions with the page's pixels
    /// (a red page captures red, not blank). Needs a wgpu
    /// adapter; `PLUTO_REQUIRE_GPU=1` makes a missing adapter
    /// a failure, not a skip (record 117 rule).
    #[test]
    fn record159_thumbnail_capture_renders_page_pixels() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let Some((device, queue)) = rt.block_on(async {
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::all(),
                ..Default::default()
            });
            // Hardware-first even in tests (pluto_paint::gpu);
            // sandbox gets SwiftShader, logged as fallback.
            let adapter = pluto_paint::gpu::request_adapter(&instance, "thumbnail test").await;
            let adapter = match adapter {
                Ok(adapter) => adapter,
                Err(err) => {
                    assert!(
                        std::env::var_os("PLUTO_REQUIRE_GPU").is_none(),
                        "PLUTO_REQUIRE_GPU set but no adapter: {err:?}"
                    );
                    return None;
                }
            };
            Some(
                adapter
                    .request_device(&wgpu::DeviceDescriptor {
                        label: Some("pluto record159 thumbnail"),
                        required_features: wgpu::Features::empty(),
                        required_limits: wgpu::Limits::default(),
                        memory_hints: wgpu::MemoryHints::Performance,
                        trace: wgpu::Trace::Off,
                        experimental_features: wgpu::ExperimentalFeatures::disabled(),
                    })
                    .await
                    .expect("device"),
            )
        }) else {
            return;
        };
        let mut pipeline = WebRenderPipeline {
            renderer: PaintRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm),
            thumbnail_renderer: None,
        };
        let display = DisplayList(
            vec![pluto_paint::DisplayItem::FillRect {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
                color: [1.0, 0.0, 0.0, 1.0],
            }],
            None,
            0,
        );
        let slot: SharedThumbnail = Arc::new(Mutex::new(ThumbnailSlot::default()));
        capture_thumbnail(
            &mut pipeline,
            &device,
            &queue,
            &display,
            &ResourceTable::new(),
            (800.0, 600.0),
            (0.0, 0.0),
            &slot,
        );
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("device poll");
        let slot = slot.lock().unwrap();
        let image = slot.image.as_ref().expect("thumbnail captured");
        assert_eq!(
            (image.width, image.height),
            (THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT)
        );
        assert_eq!(
            image.rgba.len(),
            (THUMBNAIL_WIDTH * THUMBNAIL_HEIGHT * 4) as usize
        );
        let center = ((THUMBNAIL_HEIGHT / 2 * THUMBNAIL_WIDTH + THUMBNAIL_WIDTH / 2) * 4) as usize;
        assert_eq!(
            &image.rgba[center..center + 4],
            &[255, 0, 0, 255],
            "center pixel is the page's red"
        );
    }
}
