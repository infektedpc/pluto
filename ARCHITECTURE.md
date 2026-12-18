# How the Pluto stack connects

## Why this stack hangs together

This is a cohesive, modern, zero-Mozilla/Google/Apple Rust browser stack —
no Servo, no Chromium, no WebKit. The pairing is not accidental:
libcosmic / iced for the shell pairs naturally with wgpu and cosmic-text,
because **iced already uses wgpu and cosmic-text under the hood**. The
browser chrome and the web content therefore share one unified rendering
and text pipeline: one `wgpu::Device`/`Queue`, one font system, one glyph
shaping path. The shader viewport in `pluto-browser` is not a second
renderer bolted on beside iced — it is a window into the same GPU context
iced is already drawing the nav bar with.

That is also why the version rule below is load-bearing rather than
cosmetic. One shared rule holds the whole stack together: **the workspace
pins one version of every shared crate** (`wgpu 28`, `cosmic-text 0.19`,
`taffy 0.15` — the versions libcosmic rev `ecc5fe4` itself uses). If any
crate drifted to a second major version, the `wgpu::Device`/`Queue` handed
out by libcosmic would be a different type from the one `pluto-paint`
sees, and the text buffers `pluto-layout` measures would not be the ones
`pluto-paint` draws. See `README.md` for why those versions, not the
older ones in early drafts.

| Layer | Crates | Integration glue to write |
| --- | --- | --- |
| 1. Shell & Presentation | libcosmic / iced + wgpu | Custom `iced::widget::Shader` (or Canvas / offscreen `wgpu::Texture`) viewport inside the libcosmic window, so web pages render into a GPU texture composited directly inside the browser tab area. Lives in `pluto-browser/src/viewport.rs`. |
| 2. Networking | hyper + rustls + tokio | `ResourceLoader` in `pluto-net`: one shared hyper client for the whole browser (explicit pool caps: 6 idle/host, 90 s idle timeout, timer set) + one shared rustls config (ALPN `[h2, http/1.1]`, shared resumption, 0-RTT off) over TLS 1.3 (rustls + webpki-roots); a scheduler (priority queue, 6 in-flight/origin, dedup, timeouts) streams `ResourceEvent`s (headers / chunks / done / error / cancelled) per `ResourceRequest`; gzip/deflate decoding, mixed-content gate, redirect audit (301/302/303/307/308, 5 hops, no https→http downgrade). No per-navigation client: the M1 fresh-loader-per-navigation defeated pooling and resumption. |
| 3. Parsing & DOM | Pluto's own WHATWG parser + slotmap | Pluto's own tokenizer + tree-construction machine (WHATWG, `pluto-html`) parses HTML5 into an arena-allocated DOM tree (`NodeId` handles instead of `Rc<RefCell<T>>` cycles); winnow remains for CSS tokenization only. Lives in `pluto-html` / `pluto-css`. |
| 4. Layout & Text | taffy + cosmic-text | `taffy::LayoutPartialTree` over the styled DOM nodes. For text leaf nodes, pass `cosmic_text::Buffer` shaping results inside Taffy's `measure_function` so line wrapping and intrinsic sizes match pixel-for-pixel. Lives in `pluto-layout`. |
| 5. GPU Rendering | wgpu + cosmic-text (swash) | Walk the laid-out Taffy tree in paint order (z-index / stacking contexts) to emit quads (backgrounds, borders, images) and glyph atlases (via cosmic-text's `SwashCache`) into a wgpu render pass. Lives in `pluto-paint`; uploaded in `viewport.rs::Primitive::prepare`, drawn in `Primitive::render`. |
| 6. Scripting | rquickjs | `rquickjs::AsyncRuntime` on the tab's event loop, exposing `NodeId`-backed host objects (`document.getElementById`, `addEventListener`, `fetch`) that mutate the DOM and trigger re-style/re-layout. Lives in `pluto-js`. |

## Data flow (vertical slice)

```
Go pressed
  -> worker: start_navigation cancels the old navigation's token,
     spawns fetch+parse; outcome returns over a channel, stale
     epochs discarded; layout runs in the loop at the current viewport
  -> pluto-net Scheduler::submit(ResourceRequest)   (ResourceEvents)
  -> pluto-html parse -> Dom arena                (NodeIds)
  -> pluto-css parse + cascade -> styled tree     (computed styles)
  -> pluto-layout Taffy tree + measure_fn         (boxes)
  -> pluto-paint DisplayList                      (quads + glyphs)
  -> viewport Primitive::prepare (upload) + render (draw)
  <- pluto-js mutates the Dom -> re-style -> re-layout -> re-paint
```

## Status

- Layer 1 shell + viewport: scaffolded, window opens, viewport is a
  blank white quad (no display list yet).
- Layers 2–6: crate stubs shaped around their glue points (see each
  crate's `src/lib.rs` header).
- Stage 4 (browser architecture): `pluto-ipc` protocol crate
  (PROTOCOL_VERSION 2 since Stage 5 — the message shape changed),
  per-tab worker thread, epoch'd double-buffered compositor holder,
  owned/serialisable validated `DisplayList`, rayon style, image
  decode on the rayon pool. Rasterisation on a worker thread is NOT
  implementable inside iced's Shader widget API — documented in
  `compositor.rs`.
- Stage 5 (networking, applied 2026-11-23): `RequestResource` v1
  frozen (destination/priority/mode/credentials/origin/top-level-site/
  epoch + streaming `ResourceEvent` reply + `CancelResource`); one
  shared hyper client + one shared rustls config; scheduler with
  priority queue, per-origin caps, dedup, timeouts; streaming-only
  bodies with byte caps (Image 50 MiB, everything else 10 MiB);
  cancellation by navigation epoch + `CancellationToken`; mixed-
  content gate; redirect audit; gzip/deflate decoding. Correction
  to the Stage 5 report: Pluto has NO dedicated tokio runtime — all
  async work runs on the iced/libcosmic executor (tokio
  multi-thread); the "stay in-process on a dedicated tokio runtime
  through M5" departure is really "stay in-process on the iced
  executor through M5; no network process". Scheduler state is
  per-`ResourceLoader` (one per worker/tab today); the shared hyper
  client is process-wide, so pooling/resumption are browser-wide
  regardless. Deferred to their milestones: in-memory partitioned
  LRU cache (M2), HSTS + preconnect + DNS TTL cache (M3), cookie jar
  (M5 — evaluate `cookie_store` first pick vs rune-cookie/kekse),
  disk cache + HTTPS-only (M5; default off since record 149),
  CORS in pluto-net (M5), prefetch
  (M5-ish; prerender deferred entirely), CSP + native content
  blocker (M10), H3/DoH/0-RTT (post-M5, feature-gated, only after
  measurement).
- Stage 6 application (integration, applied 2026-11-24): Pluto's
  own WHATWG parser — the tree-construction machine + tokenizer are
  Pluto's own (`crates/pluto-html/src/tokenizer.rs` +
  `builder.rs`, vendored WHATWG `entities.json` with a build-time
  generated table), written after Joel overruled the html5ever
  0.40.1 adoption on 2026-11-24 ("write Pluto's own, do not adopt
  Servo's"). No Servo-origin code remains in the build:
  html5ever/markup5ever/tendril/web_atoms are out of the workspace
  `Cargo.toml`, pluto-html's `Cargo.toml`, and `Cargo.lock`, and
  `sink.rs` (the html5ever `TreeSink` adapter) is deleted;
  `DomEvent` moved from `pluto_html::sink` to `pluto_html` (a
  one-line import fix in `page.rs`). html5lib-tests
  tree-construction corpus: 1965/1973 (99.6%) — the 8 misses are 6
  scripted tests (need JS) + 2 `<search>`; up from 1942/1973 with
  html5ever. Pluto keeps its `Dom`, streaming driver, preload
  scanner, and everything downstream. Streaming parser (`feed` ->
  `DomEvent`s, pause-at-script, encoding-restart buffering) drives
  the worker load path; the preload scanner fires subresource fetches
  (the Stage 5 scheduler dedups them); external `<link
  rel="stylesheet">` + `@import` (serial, resolved against the
  importing sheet, inserted in place, layer preserved) with
  render-blocking (5 s total timeout — a failed or timed-out sheet is
  skipped, never fatal) and full restyle on arrival; `media=""`
  honoured as a condition evaluated at layout time; minimal session
  history in the shell (back/forward stack; address-bar navigation
  and link clicks push entries); click hit-testing against the
  retained `LayoutTree` with `<a href>` navigation (new epoch, Stage
  5 cancellation); nested scroll containers scroll via
  `set_scroll_offset` + re-collect (no re-layout); dirty bits live on
  DOM nodes (Double Dirty Bit data) and in `NodeStyle` hint/damage.
  Deferred: true network streaming (feed chunks as they arrive — the
  M2 simplification scans the whole fetched body post-fetch),
  honouring non-UTF-8 encodings (needs an encoding crate), `:visited`
  (no visited set in `ElementState` yet — that field lives in
  pluto-layout), Spineless Traversal (later swap),
  CORS (M5), CSP (M10), H3/DoH/0-RTT (post-M5). Stage 8 Rec 3/4
  are done: the renderer honours `PushClip`/`PopClip` (rect clips
  as `set_scissor_rect` runs with CPU culling, rounded clips as
  SDF slots in the clip uniform) and rasterises rounded rects +
  box shadows (SDF coverage, erf blur profile, blur capped at
  64); the display list is walked once, in paint order, into
  per-pipeline runs. Stage 8 Rec 9 is done: `InputEvent` v3
  (pointer move/down/up, wheel with position + delta mode +
  gesture phase, keys) with `:hover`/`:active`/`:focus` restyle
  via the sheet's `rules_by_pseudo_class` index, wheel chaining
  over nested scroll containers with `overscroll-behavior`, and
  Tab/Enter/Space/arrows/PageUp/PageDown/Home keyboard handling.
- Stage 7 application (JS engine + event loop, applied 2026-11-24):
  rquickjs 0.14.0 pinned (QuickJS-NG, no JIT — a JIT is a whole
  second compiler, multi-month baseline; engine swap to V8 stays the
  later path). Revisited the Tok way (Erin, 2026-12-15, after
  Record 179): the JIT for Pluto is written in Tok, inside tok-js
  (JS engine in Tok: bytecode VM, hidden classes + inline caches,
  mark-sweep, baseline JIT), and Pluto embeds tok-js behind the
  `JsEngine` trait in stages — host trampoline in
  `pluto-js/src/tok_host.rs` (W^X), ABI spec in
  `crates/pluto-js/TOK-JS-EMBEDDING.md`, DOM bindings last (the
  real QuickJS coupling), QuickJS as deopt until probe parity.
  ES probe verdict: ES2020 floor, no Temporal /
  decorators. Cheap perf win in: per-URL in-memory bytecode cache
  (`pluto-js/src/bytecode.rs`); `-Os` for the QuickJS C build
  landed in Stage 12 (per-package profile overrides scoped to
  `rquickjs-sys`, dev + release — measured ~3.4x on a fixed JS
  workload: dev median 1625.8 ms → 479.3 ms, same result). LTO
  did NOT land: Cargo forbids `lto` in a per-package profile, a
  workspace-wide `[profile.release] lto` would change Rust
  codegen for every crate, and C-level LTO is not reachable
  through Cargo without touching the vendored build script (an
  engine fork, forbidden). One realm per tab: a fresh
  `AsyncRuntime` + `AsyncContext` per navigation, owned by the tab
  worker thread, dropped on navigation; the event loop is
  host-owned (HTML §8.1.7 shape: one task to completion, drain
  microtasks, update-the-rendering only at a rendering
  opportunity), task sources prioritised UserInteraction >
  DomManipulation > Networking > Parser > Script > Timer, Rendering
  never dispatched as a task. Bindings are hand-written (no
  WebIDL/codegen in M4): `window` / `document` / `Element` /
  `EventTarget` / `fetch` / `Response` / `Headers`, timers, rAF,
  console, `document.write` / `open` / `close` (via the parser's
  `DocumentWriter`, scripts inert in `innerHTML` and in written
  fragments), geometry reads. Parser seams: parser-blocking
  scripts execute at `ScriptPaused` (external fetched first,
  stylesheet gate waited on, then parsing resumes), defer drains
  in document order after the parse, then `DOMContentLoaded`;
  async scripts run on arrival; modules dedup by URL and are
  driven by the loop (`start_module` / `poll_module` — a module
  top-level-awaiting a host event never goes through
  `await_promise`, so it cannot poison the realm). Fetch is
  promise-over-task, same-origin only: `PlutoFetchBackend`
  (pluto-browser) builds a Stage-5 `RequestResource` (destination
  Fetch, mode/credentials SameOrigin, epoch) over pluto-net,
  honours epoch cancellation + the mixed-content gate, and sends
  exactly one `FetchCompletion`; absolute cross-origin URLs fail
  before any network access, with `TODO(M5)` CORS and `TODO(M10)`
  CSP `connect-src` markers at that gate. Dirty-bit flow: a JS
  mutation marks the Double Dirty Bit flags + `render_requested`
  and returns with NO layout; the 16 ms frame tick re-lays out
  and submits only when dirty or an rAF callback is pending;
  geometry reads (`getBoundingClientRect` / `offsetWidth` /
  `offsetHeight`) force a synchronous flush via the layout actor,
  counted in a debug forced-flush counter (read/write loop: one
  flush per iteration, by design; batched writes: one flush).
  Full re-layout is the M4 fallback — dirty-subtree layout is
  Stage 8 Rec 6 (safe roots + full-layout fallback + a debug
  incremental==cold assertion), applied after Stage 7. rAF runs
  inside update-the-rendering with one shared frame timestamp;
  the cadence is a ~60 Hz timer on the tab thread (the
  shell/compositor exposes no frame signal), and a hidden tab
  stops producing frames in Stage 8 Rec 1: the shell forwards
  window focus as `SetVisible` (focus is the single-window
  proxy for visibility), the tab tick skips relayout while
  hidden, and JS timers keep running. Error isolation: a throwing script reports via
  `window.onerror` (`onerror` returning `true` suppresses the
  default report) and never blocks later scripts or the loop;
  5 s script budget + 256 MiB memory limit + interrupt handler
  (watchdog) in place. M4 done criteria met in worker tests
  (local test server): counter click increments, accordion click
  toggles, fetch-JSON loader updates the DOM, throwing script
  does not kill later scripts or the loop, navigation cancels a
  pending timer, module top-level-awaiting a fetch updates the
  DOM, `document.write` inserts at parse, `set_inner_html`
  keeps scripts inert, layout-thrash (5 flushes for a read/write
  loop, +1 for batched writes). Departures from the Stage 7
  report, each forced by the code: (1) the realm drives its
  rquickjs futures with a synchronous poll loop (`block_on_sync`)
  instead of owning a tokio runtime — a realm-owned runtime
  panics on nested `block_on` when `TabJs` is called from inside
  the tab thread's network `block_on`; (2) the tab thread runs an
  async main loop (`LocalSet` + `spawn_local` load tasks, script
  execution delegated from the load task to the main loop over
  epoch-stamped `ExecMsg`) instead of running the load inline —
  the inline design blocked the command loop, so a second
  navigation could not cancel the first mid-flight; (3)
  `ScriptHooks` methods are boxed futures and `parse_finished`
  takes/returns the `Document` by value — `async fn` trait
  methods are not dyn-compatible, and the load-task/main-loop
  split needs the document to move; (4) the frame interval uses
  `MissedTickBehavior::Delay` — `Burst` fired dozens of catch-up
  ticks after the blocking post-parse drive and starved the
  command channel for ~500 ms. Deferred, each with a one-line
  `TODO(stage)` at its hook point: full WebIDL/codegen (M5),
  workers (M5), Shadow DOM (M5), import maps (M5), storage APIs
  (M5 — landed in Stage 13: shared localStorage, `document.cookie`,
  storage events, `navigator.storage.estimate()`), full fetch/CORS (M5), CSP (M10). (IntersectionObserver
  was deferred here too — it landed as Stage 8 Rec 10, see the
  entry below.)
- Stage 8 application (rendering pipeline, applied 2026-11-24, all
  13 recommendations; original code only — concepts from the
  research report, nothing copied/ported/adapted from Chromium,
  Firefox, or WebKit): Rec 1 visibility + frame-skip gate (shell
  forwards window focus as `SetVisible`/`SetFocused`; hidden tabs
  keep JS timers but skip relayout, dirty flags stay set);
  Rec 2 pending/active display lists (submit lands pending, the
  frame boundary activates atomically; a frame built with no
  pending list while one is awaited counts a deadline miss);
  Rec 3/4 clip + raster pipelines (one `prepare` walk emitting
  ordered runs with per-run scissor + clip bind group; CPU
  culling; damage scissor; clean skip on identical list +
  viewport + scroll); Rec 5 perf instrumentation (`perf::summary`
  per navigation, `frames_hidden_skipped`, WorkerBuild/Ipc spans,
  first-paint clock started on link clicks too); Rec 6
  dirty-subtree layout (damage classification, safe-root
  predicate, incremental relayout with full-rebuild fallback and
  a debug incremental==cold assertion — plus two fixes found by
  the worker tests: a text change inside an inline span was
  dropped as "not rendered", and every full rebuild re-scanned
  the system fonts, so the retained `FontSystem` is now reused
  across rebuilds); Rec 7 MutationObserver (spec-shaped records,
  delivery at the microtask checkpoint) and Rec 8 ResizeObserver
  (gather/broadcast between layout and display-list build);
  Rec 9 input v3 (see the M2 entry above); Rec 10
  IntersectionObserver (registry + threshold-band change
  detection in pluto-js, clip-chain geometry on the layout
  actor, queued-task delivery after paint — callbacks run on a
  later turn, never inline; viewport scroll is mirrored
  worker-side so viewport-root intersections need no protocol
  change, and wheel/keyboard scrolls re-run the step on the
  retained tree; `isIntersecting` follows the spec text — true
  on any overlap — not the Chrome/Firefox quirk in the report's
  open questions; per-axis overflow clipping, html/body overflow
  propagates to the viewport and never clips); Rec 11 glyph atlas
  LRU (guillotine packer, separate mask/colour atlases, growth
  1024→2048 before eviction) and Rec 12 image cache (64 MiB
  byte cap, LRU, decode-once dedup, mip chains, animated-frame
  dirtying — small-image atlas packing NOT done, follow-up);
  Rec 13 raster-thread spike: PROVEN at the wgpu level (a worker
  thread can encode into an offscreen texture with the device /
  queue handed to `Primitive::prepare` — both are `Send + Sync`
  in wgpu 28, and libcosmic exposes no device creation), but the
  production shell wiring (stash the clones, submit from
  `render`, blit into the swapchain view) is NOT done. On-box
  checks owed after the Stage 8 pull: live fetch + first load,
  resize re-layout, page + nested-container scroll, link-click
  navigation, Back/Forward, external CSS, hover restyle, wheel
  chaining, Tab focus movement, emoji rendering, downscaled
  image draw, animated-frame advance, IntersectionObserver
  initial entry + scroll flip on a real page.

## Roadmap (Joel, 2026-11-23 — replaces the scratched vertical-slice plan)

### Milestone 1: End-to-End Static Page Pipeline ("Hello, example.com")

Goal: type a URL into libcosmic, fetch it over HTTPS, parse basic
HTML/CSS, and draw colored boxes and text on the GPU.

- **pluto-net**: async HTTP/1.1 + HTTP/2 client (hyper + rustls +
  webpki-roots) with redirect following (301/302/303/307/308, 5 hops,
  no https→http downgrade), one shared client + shared rustls config
  (pool caps, resumption, 0-RTT off), scheduler (priority queue,
  per-origin caps, dedup, timeouts), streaming-only bodies with byte
  caps, cancellation by navigation epoch + token, mixed-content gate,
  gzip/deflate decoding.
- **pluto-html & pluto-css**: winnow parsers for core HTML tags
  (`<html>`, `<head>`, `<body>`, `<div>`, `<h1>`–`<h6>`, `<p>`,
  `<span>`, `<a>`, `<style>`) into a slotmap DOM arena, plus basic CSS
  rules (`display`, `width`, `height`, `margin`, `padding`,
  `background-color`, `color`, `font-size`).
- **pluto-layout & pluto-paint**: bridge DOM nodes to taffy (block &
  flex layout) and cosmic-text (text shaping + SwashCache glyph
  rasterization), rendering solid quads and glyphs via wgpu inside
  WebViewport.
- **Done criteria**: navigating to https://example.com renders its
  centered container, heading, paragraph, and link accurately inside
  the libcosmic window.

### Milestone 2: Real-World CSS Styling, Scrolling & Link Navigation

Goal: usable for documentation, blogs, and simple multi-page sites.

- **pluto-css**: full CSS selector matching (tag, `.class`, `#id`,
  descendant/child combinators, pseudo-classes like `:hover`),
  specificity sorting, User-Agent default stylesheet, and
  `<link rel="stylesheet">` external CSS fetching.
- **pluto-layout**: CSS Grid (taffy grid mode), border-radius,
  box-shadow, overflow clipping, vertical/horizontal scroll offsets.
- **pluto-browser**: mouse wheel scrolling, hit-testing (mapping
  (x, y) clicks to DOM nodes), clickable `<a href="...">` links, and
  Back/Forward session history stacks.
- **pluto-net**: in-memory partitioned LRU cache (deferred from
  Stage 5 — build at M2, not before).
- **Done criteria**: click links, scroll smoothly at 60+ FPS, browse
  real static sites (info.cern.ch, Hacker News, Rust docs).

### Milestone 3: Rich Media, Images & Multi-Tab Shell

Goal: visual pages with raster/vector images and standard tab management.

- **pluto-net & pluto-paint**: decode PNG, JPEG, WebP, GIF asynchronously
  (image crate), upload to `wgpu::Texture` atlases, support `<img>`
  intrinsic sizing and CSS `background-image`.
- **pluto-browser**: multiple tabs (each owning its own TabState, DOM,
  layout tree, history), favicons, page `<title>` updates, loading
  progress indicator.
- **pluto-net**: HSTS store + preconnect + DNS TTL cache (deferred
  from Stage 5 — build at M3, not before). Multi-tab promotes the
  loader to a shared handle; until then scheduler state (caps/dedup)
  is per-tab.
- **Done criteria**: pages with photos, icons, and multiple open tabs
  render cleanly without blocking the UI thread during image decoding.
- **Built — Stage 11 (2026-11-25)**: all 12 Stage 11 recommendations
  applied. Image fetch → decode → display is live: `<img>` and
  `background-image` bytes reach the page (fetch through the Stage 9
  gates, decode on the shared rayon pool, never on the tab or UI
  thread); intrinsic sizing from decoded dimensions with alt text /
  broken-image placeholder on failure; srcset/sizes/`<picture>`
  selection before fetching (one candidate only); GIF + APNG driver
  with per-frame delays, loop counts, ~30 fps cap, off-screen pause;
  strict decode limits (8192 px, 64 MiB alloc cap, rejected before
  allocating). IPC decision (documented in `pluto-ipc/src/lib.rs` and
  `pluto-paint/src/lib.rs`): **decode worker-side, resources cross
  IPC out-of-band, one `ResourceReady` frame per image**
  (PROTOCOL_VERSION 4 → 5); a display list never carries decoded
  pixels. Multi-tab shell: `Vec<Tab>` in the shell (own compositor,
  history, title, favicon, renderer_tx per tab), one renderer process
  per tab with a shell-assigned `tab_id`, tab strip above the address
  bar, Ctrl+T / Ctrl+W / Ctrl+Tab, switching swaps the compositor
  with no re-fetch and no re-layout. Loader promoted to a shared
  handle (`SharedLoader`: HSTS, blocker, cookie jar, HTTP cache
  shared; CSP/referrer/caps/dedup per tab); preconnect (max 3/page)
  + DNS TTL cache (60 s positive / 5 s negative) with HSTS applied
  before warming and no preconnect to blocked tracker origins.
  Favicons (`link[rel=icon]` + `/favicon.ico` fallback, once per
  origin per session, miss remembered, 32×32 downscale, shown in the
  tab strip); `TitleChanged` coalesced onto the display-list submit;
  loading progress (`LoadProgress` bytes vs Content-Length, thin bar
  under the address bar). Deferred: dirty-subtree re-layout on image
  arrival (full rebuild, coalesced to one per tick); HTTP cache
  sharing across renderer processes (needs the M5 broker);
  preconnect socket parking in the hyper-util pool (no public API);
  full `background-position`/repeat/multiple backgrounds (cover /
  contain + no-repeat first); per-tab `history.json` persistence
  (only the active tab's history is saved); `document.images` /
  JS `Image()` constructor.

### Milestone 4: Interactive JavaScript & Live DOM Mutation (rquickjs)

Goal: client-side JS that reads and modifies the live page.

- **pluto-js**: embed `rquickjs::AsyncRuntime` with a per-tab event loop
  (`setTimeout`, `setInterval`, `queueMicrotask`, Promise resolution)
  and `<script>` / `<script src="...">` execution in document order.
- **DOM & Web API bindings**: `window`, `document` (`querySelector`,
  `getElementById`, `createElement`), `Element` (`innerHTML`,
  `textContent`, `setAttribute`, `classList`, `style`), `EventTarget`
  (`addEventListener` for click, input, keydown), `fetch()`.
- **Incremental re-layout**: mark dirty DOM subtrees on JS mutation so
  Pluto re-runs cascade, taffy layout, and wgpu display-list generation
  on the next frame.
- **Done criteria**: interactive JS widgets (counters, accordions,
  client-side `fetch()` JSON loaders, dynamic DOM apps) work in real time.
- **Built — Stage 12 (2026-11-25)**: all 12 Stage 12 recommendations
  applied (M4 leftovers — the JS engine core was Stage 7). Module
  loader (Rec 1): `set_loader` on the realm; the load task
  pre-fetches the whole import graph through the existing loader
  (same Stage 9 gates — no second fetch path), sources land in a
  per-navigation `ModuleSources` map, the loader serves from it and
  rejects a miss cleanly; relative/root-absolute/absolute specifiers
  resolve against the importing module's URL; bare specifiers and
  `data:` are rejected (import maps stay M5); dynamic `import()` with
  a string literal goes through the same loader; no loader-side
  bytecode cache (the engine dedups loaded modules by resolved name
  per realm, so a loader cache could never get a second hit).
  `-Os` for the QuickJS C build (Rec 2, see the Stage 7 entry —
  dev median 1625.8 ms → 479.3 ms on the fixed workload test).
  Layout-kind measurement (Rec 3): the layout actor reports its
  `RelayoutKind` (`ColdBuild` for a fresh tree, `FullLayout` when the
  incremental path was not attempted or failed), every submitted
  frame records it in the frame-time histogram, and the periodic
  stderr summary carries the kind counts plus the fallback rate
  (`FullLayout / (SubtreeLayout + FullLayout)`, cold builds
  excluded). Safe-root widening (Rec 4), in stages: definite-width
  auto-height blocks are safe roots now (a height change propagates
  through taffy's recursive `mark_dirty` up the ancestor chain, and
  siblings whose available space changed miss taffy's cache and are
  re-measured), and the margin-collapse guard is gone (taffy
  recomputes the collapse for every dirty ancestor); the debug
  incremental==cold assertion is the tripwire at every step. Image
  map into the incremental path (Rec 5): an image arrival no longer
  forces a full rebuild — the fresh map rides the layout job, the
  changed `<img>` nodes become extra damage, and the subtree path
  runs with the new sizes (a changed background still forces a full
  rebuild — the map is keyed by URL and cannot name its boxes); the
  full-rebuild and debug-cold paths build with the retained map,
  never an empty one. Subtree restyle (Rec 6): the dirty LCA's
  subtree only, seeded from the retained parent style and root font
  size — the merged maps are identical to the whole-document pass
  (pinned by test). rAF stays on the 16 ms timer — there is no
  shell vsync signal to drive it (Rec 11a) — and the geometry-flush
  count now routes into the perf summary (Rec 11b;
  `flushes_found_nothing_dirty` stays 0 by design — the host never
  flushes a clean tree). Engine tracking (Rec 12): no fork — the ES
  gaps (Temporal, decorators) close only via an engine upgrade;
  re-run the ES probe when a newer rquickjs crate lands; Zipp stays
  a watch-candidate; the V8 swap stays the later path. Bindings
  batch (Rec 7): `window.location` (live getters, `assign` /
  `replace` / `reload` via `DomHost::request_navigation`), `URL` /
  `URLSearchParams` (full API, `===`-stable `searchParams`),
  `dataset` (live `Proxy`, `data-foo-bar` ↔ `fooBar`),
  `cloneNode(deep)`, `matches` / `closest`, `getElementsByTagName`
  / `getElementsByClassName` / `getElementsByName` (snapshots, not
  live collections), `document.images`, `Image()` +
  `HTMLImageElement` (`src` / `currentSrc` / `complete` /
  `naturalWidth` / `naturalHeight`, `load` / `error` via
  `fire_image_event`), typed events (`KeyboardEvent` with `key` /
  `code`, `MouseEvent` with `clientX` / `clientY` / `button`,
  `InputEvent` with `data` / `inputType`) via
  `TabJs::dispatch_typed_event`. Fetch surface (Rec 8): `Request`
  (usable as `fetch()` input), `AbortController` / `AbortSignal`
  (cancels backend fetches, rejects pending promises with
  `AbortError`), `Response.url` / `.redirected` / `.blob()` /
  `.arrayBuffer()` / `.clone()`, `Headers.delete` + iteration
  (insertion order — M4 order, not spec's sorted order).
  `window.onerror` (Rec 9) now receives source/line/col (parsed
  from the first stack frame; the `error` argument stays
  `undefined` — it does not survive the realm boundary). Console
  (Rec 10) extends to `trace` / `assert` / `count` / `time` /
  `dir` / `table` / `group`, all landing in `console_lines` and
  tracing. Built — wiring follow-up (`d5ecc741`, Stage 12): the
  production host now overrides the `DomHost` methods above
  (`location` reads the real URL, `cloneNode` round-trips,
  `dataset` reads/writes live attributes, `Image().src` loads
  with onload/onerror), typed events carry clientX/Y + key, and
  the `ImageStore` notifies on JS-created image resolve/fail.
  Deferred: dirty-subtree re-layout is still not the path for
  image arrivals that change a background; per-tab history is still
  single-file.

### Milestone 5: HTML Forms, Storage & Process Isolation

Goal: log into websites, persistent state, crash-safe tab isolation.

**Built — Stage 13 (2026-11-25):** form state model in `pluto-html`
(value/checked/selectedIndex + dirty flags, seeded at parse, reset
restores defaults); production key/input dispatch with
`preventDefault()` suppression; focus model (pointer-down moves
focus first, `tabindex` ordering, disabled excluded); text editing
with caret + selection paint and UA intrinsic sizing for unstyled
controls; value/state JS APIs + `FormData` + cancelable
submit/reset events; constraint validation + `:valid`/`:invalid`/
`:required`/`:optional`/`:disabled`/`:checked`/`:read-only`;
button semantics + submission through the existing loader (GET/POST,
three encodings, Stage 9 gates); cookie jar persisted to
`cookies.json` (session cookies stripped before the first save,
expired pruned, sequences re-based); one shared localStorage store
across tabs with a global cap, debounced saves, `document.cookie`,
storage events, `navigator.storage.estimate()`; fetch moved
browser-side behind the `NetworkBroker` (renderer holds no sockets
in broker mode — proven by a no-socket seccomp test loading a real
page); fail-closed sandbox reporting (`SandboxReport` over IPC),
bridge watchdog (heartbeat + 30 s silence → kill + `RendererCrashed`),
sad tab (`about:crashed` page, Reload re-navigates, 3-crashes-in-60 s
restart policy), and the in-process fallback gated behind
`PLUTO_ALLOW_INPROCESS_FALLBACK=1`. IPC `PROTOCOL_VERSION` 7.
Deferred from the Stage 13 research: storage backends still live in
the renderer (localStorage/sessionStorage writes land in the chroot
tmpfs in broker mode — moving them behind IPC needs a sync-over-IPC
redesign of the `DomHost` storage trait); broker-mode progress is a
single end-of-fetch report; `<meta name="referrer">` policy updates
are not yet threaded over IPC.

- **Forms & input controls**: `<input>`, `<textarea>`, `<button>`,
  `<form>` submission (GET/POST), text cursor caret rendering,
  selection, keyboard focus management.
- **Web storage & cookies**: Cookie jar persistence (Set-Cookie / Cookie
  headers), localStorage, sessionStorage backed by disk storage.
  The jar is browser-side only and is evaluated at M5 (`cookie_store`
  first pick vs rune-cookie/kekse — deferred from Stage 5, do not
  build earlier). `Set-Cookie` is already stripped from the
  `ResourceEvent` headers stream, so the renderer never sees it.
- **pluto-net at M5**: CORS in pluto-net, disk cache + HTTPS-only
  mode (default off since record 149), prefetch (prerender
  deferred entirely) — all deferred from Stage 5.
- **Multi-process sandboxing**: split pluto-browser (UI, network,
  storage) from pluto-renderer worker processes over IPC, sharing
  display lists (and, later, rendered frames for video/canvas)
  cleanly so a misbehaving page or infinite JS loop cannot freeze or
  crash the main browser window. Display lists — not rendered
  frames — are the M5 handoff (Stage 4, departure D1): they align
  Pluto with Firefox/Servo rather than Chromium, keep the browser
  process owning the one wgpu device and font system, and make the
  IPC protocol (pluto-ipc, in-process since Stage 4) the same bytes
  that cross the process boundary. Frame-sharing via DMA-BUF stays
  a post-M5 optimisation for video/canvas only. The renderer at M5
  is the same binary re-executed with `--renderer` (D3); there is
  no separate GPU process at M5 (D4); seccomp sandboxing is
  M5-adjacent, not M5 itself (D5); and the two font systems at M5
  (one per process) are unavoidable under any out-of-process
  renderer (D2).
- **Done criteria**: type into search bars, submit forms, stay logged
  into basic web apps across restarts, close hung tabs cleanly.

### Milestone 6: Modern CSS Architecture & Responsive Design

Goal: handle modern web layouts, animations, and mobile/desktop
responsive sites without layout breakage.

**Built — Stage 14 (2026-11-25):** all 12 Stage 14
recommendations applied, in three phases; suite 845 → 928
(+83 tests). IPC `PROTOCOL_VERSION` 7 → 9. Phase 1 (value +
layout model): `Time`/`Angle`/`Transform`/`Var`/`Calc`/`Clamp`
values, one 2D `Affine` type with `TransformListExt::to_affine`
(origin-resolved against the border box), `Easing`,
`Transition`/`Animation` parsed types, structured `@keyframes`
steps, `Theme` + `prefers-color-scheme` media evaluation;
`ComputedStyle` gains `z_index`/`opacity`/`transform`/
`transform_origin`/`transform_box`/`will_change_transform`/
`transitions`/`animations`/`custom_properties`; transformed
containing blocks fixed both halves together (taffy
`Position::Relative` mapping for transformed static elements +
matching safe-root predicate change); `var()`/`calc()`/`clamp()`
resolution; two-value `background-repeat`. Phase 2 (paint +
IPC): CSS 2.1 Appendix E paint order as the single source of
truth for `DisplayList::build` and hit-testing; stacking
contexts (explicit + implicit) with a real clip stack (the
single `current_clip` scalar is gone); `PushOpacity`/`PopOpacity`
(group opacity as a documented vertex-alpha approximation —
true offscreen group compositing is a future step);
`PushTransform`/`PopTransform` with CPU-side vertex application
(no new bind group — both are spoken for); `CompositingOnly`
classifier (transform/opacity-only diffs, z-index-only diffs
are `PaintOnly`, never swallowed) + out-of-band
`CompositingUpdate` IPC message, so a transform-only frame
neither rebuilds nor resubmits the full list. Phase 3
(geometry + animation engine + extras): `position: fixed`
re-anchored to the viewport via `PushFixed` (translate by
`+scroll` at paint time; the false safe-root exemption that
assumed fixed resolves against the viewport is gone);
positioned inline elements now build a real box instead of
vanishing; `position: sticky` as a scroll-derived offset via
`position_overrides` (never through taffy insets); animation
engine on the tab tick sampling a monotonic `Instant` (never
tick-counting), with `transitionend`/`animationend`,
`getComputedStyle` reflecting in-flight values, and
`Element.animate`/`getAnimations`; `prefers-color-scheme`
driven by the real system theme (`cosmic::theme::is_dark()` at
startup, live updates, `SetTheme` over IPC, restyle never
refetch); `@font-face` downloads through the existing loader
with the Stage 9 gates (never a second fetch path).
Also folded in: a `RendererProcess` poison flag — once a
renderer sends a malformed IPC message, the handle refuses all
further sends/recvs, so a frame the child queued before the
kill can never be delivered (CI run 45699261848).
Deferred from the Stage 14 research: 3D transforms /
perspective / preserve-3d; true offscreen group opacity;
fixed rounded clips stay page-space (documented
approximation); `CompositingOnly` frames skip
ResizeObserver/IntersectionObserver steps; a transform on
`<html>`/`<body>` still full-rebuilds; `getComputedStyle`
covers animatable properties only; WAAPI v1 is
array-of-objects keyframes only.

- **pluto-css & pluto-layout**: CSS Custom Properties (`var(--name)`),
  `@media` queries (viewport width/height, `prefers-color-scheme`
  synced with libcosmic's dark/light theme), `@font-face` web font
  downloading, `calc()` / `clamp()` math functions.
- **Positioning & stacking**: `position: absolute`, `fixed`, and
  `sticky`, z-index stacking contexts, CSS transform (2D/3D matrices in
  wgpu), opacity layers.
- **Animations**: CSS `transition` and `@keyframes` animations ticked
  smoothly on the wgpu frame clock.
- **Done criteria**: modern responsive layouts (Tailwind/Bootstrap sites,
  dark-mode toggles, sticky navbars, animated UI components) render and
  adapt dynamically on window resize.

### Milestone 7: Full HTML5 Spec Parser & Vector Graphics (SVG + Canvas)

Goal: eliminate parsing failures on messy real-world HTML and unlock
charts, icons, and 2D web graphics.

- **pluto-html**: full WHATWG HTML5 tree construction landed in Stage 6
  (Pluto's own tokenizer + tree builder, adoption agency, foster
  parenting, implicit tag closing, malformed markup recovery, entities);
  M7 keeps parser polish only (scripted-corpus gaps need JS, `<search>`
  special-element support).
- **Inline `<svg>` & 2D `<canvas>`**: pure-Rust vector path tessellator
  (lyon or vello / custom wgpu triangle shaders) to render inline `<svg>`
  icons/illustrations and expose the HTML5 `CanvasRenderingContext2D` API
  to rquickjs.
- **Done criteria**: pages with non-strict HTML5 markup, inline SVG icon
  sets (GitHub/Heroicons), and `<canvas>` charts or 2D browser games
  render accurately.

**Built — Stage 15 Phase 1 (2026-11-25):** namespace, layout,
fill/stroke, security — Recs 1, 2, 6, 11. The arena `Node` carries
an `ns` field (`""` = HTML namespace); `document.createElementNS`
creates namespaced nodes, `namespaceURI` is observable from JS,
and `nodeName`/`tagName` preserve case for foreign elements.
`<svg>`/`<canvas>` are replaced-element leaves (intrinsic sizing
from `width`/`height`/`viewBox` + `preserveAspectRatio`, canvas
300×150 default; children build no boxes, so SVG text cannot leak
into flow). `ComputedStyle` gains inherited `fill`/`stroke`/
`stroke-width`/`stop-color`; presentation attributes sit at
specificity 0, below every author rule. CSP inline helpers are
wired to execution: inline `<script>` and `<style>` are gated by
the document's policies (host-carried copy — the broker-mode
worker never sees the response), SVG `<script>` is inert by
namespace, not routing luck. IPC `PROTOCOL_VERSION` unchanged (9).
Painting of SVG/canvas content (paths, tessellation) is Phase 2+.

**Built — Stage 15 Phase 2 (2026-11-25):** paths, tessellation,
vector pipeline, raster-first slice, gradients — Recs 3, 4, 5, 7.
`pluto-paint::path` owns one path type (`SvgPath`) with a full
SVG path-data parser (all commands incl. arc-to-cubic) and shape
builders (rect/circle/ellipse/line/polyline/polygon); lyon 1.0
(verified in the offline registry cache — no resvg/usvg)
tessellates fills (nonzero/evenodd) and strokes (width/cap/join/
miter; dasharray renders solid, documented). `DisplayItem::
VectorPath` (flat coloured triangles, one item per shape) is the
7th wgpu pipeline — a sibling of the rect pipeline (same vertex
layout, group 0 only, so the Haswell 2-bind-group cap holds;
`PROTOCOL_VERSION` 9 → 10, variant appended last). Worker-side
CPU rasteriser (`pluto-paint::raster` + `svg`): radial / multi-stop
gradients rasterise to a coverage mask with per-pixel gradient
evaluation (per-vertex colours cannot express a radial gradient)
into an RGBA bitmap at the box's used size, re-rastered on resize;
the bitmap travels as a `Blob` via `ResourceReady` before the
submit that names it (deterministic ids, `SvgRasterCache` in the
layout actor, `ImageCache::insert_with_id` on the tab thread;
raster cap (64 MiB − 4 KiB) / 4 px so every bitmap fits one IPC
frame). Gradients are shared: CSS `linear-gradient()` /
`radial-gradient()` is a `Value::Gradient` with a computed-style
slot (one property with `url()` — setting one clears the other);
linear backgrounds are a vector quad (one strip per stop segment,
exact for any stop count — the strip is the rect polygon clipped
to the stop range, since an iso-line at `t = 0`/`1` passes exactly
through a corner and f32 rounding decided whether it survived);
radial backgrounds rasterise like SVG fills; SVG
`<linearGradient>` / `<radialGradient>` defs resolve `fill=
"url(#id)"` with `gradientTransform` and `objectBoundingBox` /
`userSpaceOnUse`. Deferred: OffscreenCanvas, full SVG `<text>`,
SMIL, filters/masks/clipPath, patterns, `<use>`/`<image>`/
`<foreignObject>`, gradient `href` inheritance, nested-`<svg>`
`viewBox`, SVG 2 geometry properties, full WAAPI on SVG
attributes, WebGL; 2D canvas (`CanvasRenderingContext2D`) is a
later M7 phase.

**Built — Stage 15 Phase 3 (2026-11-25):** 2D canvas API,
tainting policy, `<use>`/`<image>`/`<foreignObject>`, external
SVG — Recs 8, 9, 10, 12. `pluto-paint::canvas` owns the
`Canvas2d` rasteriser (bitmap + context state; paths flattened
to line segments, coverage-mask clip, per-pixel gradients,
nearest-neighbour `drawImage`, PNG `toDataURL` via the `image`
crate; raster cap 16,776,192 px, resize past it refused).
`HTMLCanvasElement` + `getContext('2d')` follow the
`imageElement` pattern: one plain-data `DomHost::canvas_call`
dispatch (host-owned bitmaps, no paint dependency in
`pluto-js`), `TestHost` implements it against the real
rasteriser via a dev-dependency. The bitmap lives worker-side:
the tab thread drains dirty canvases before each collect
(hash-compared, so an unchanged canvas is never re-sent) and
fresh bitmaps ride `ResourceReady` + `Blob` (deterministic ids
from `0x6000_0000`) before the submit that names them; scroll
re-collects carry the same payload, so canvases survive scroll.
**Tainting (Rec 9, conservative — spec-stricter):** the bitmap
carries an origin-clean flag; `drawImage` of a cross-origin
image without CORS approval taints, and `getImageData` /
`toDataURL` throw `SecurityError` when tainted, while
`putImageData` stays allowed (writes only, exposes nothing);
a canvas drawn from a tainted canvas inherits the taint. The
image pipeline records no CORS approval for `<img>`, so every
cross-origin image taints; `data:` and same-origin images are
clean (origin compared with `pluto-ipc::Origin`, the same
tainting model as `pluto-net::cors::tainting_for`). Same-
document `<use href="#id">` only (external `<use>` skipped;
cycles refused, never looped); `<svg><image>` goes through the
image pipeline and the M7 rasteriser; `<foreignObject>` gets a
real clipped viewport box. External SVG (`<img src=*.svg>`,
`<picture>` SVG `<source>`) decodes via the M7 rasteriser
after the Stage 9 fetch gates, sniffed structurally (first
element `<svg>`, never content-type trust). `PROTOCOL_VERSION`
unchanged (10). Deferred (unchanged): OffscreenCanvas, full SVG
`<text>`, SMIL, filters/masks/clipPath, patterns, SVG 2
geometry properties, full WAAPI on SVG attributes, WebGL.

### Milestone 8: Audio, Video & Real-Time Web APIs

Goal: streaming media, modern SPA routing, and live bidirectional web apps.

- **HTML5 `<audio>` & `<video>`**: pure-Rust media demuxing and decoding
  (symphonia for audio/containers + rav1d / openh264 or platform
  decoders), audio out via cpal, video frames directly to wgpu textures.
- **SPA & real-time APIs**: History API (`pushState`, `replaceState`,
  `popstate`), `MutationObserver`, `ResizeObserver`,
  `IntersectionObserver`, WebSockets (tokio-tungstenite) bridged into
  rquickjs.
- **Done criteria**: single-page applications (React/Vue/Svelte apps),
  live chat apps over WebSockets, and embedded HTML5 video/audio players
  run natively.

**Built — Stage 16 Phase 1 (2026-11-26):** media transport,
destinations, decode stack, autoplay policy — Recs 1, 2, 3, 7, 10.
`pluto-media` is the 9th crate: symphonia 0.5.5 (MP3/FLAC/Vorbis/
WAV/AAC-in-MP4), openh264 0.9.10 (H.264 only — the codec of the
overwhelming majority of real-world web video), mp4 0.14.0 (ISO
BMFF), matroska-demuxer 0.8.1 (pure Rust WebM demux). AV1 (rav1d)
is a later decoder swap, not a redesign; VP9 has no decoder in the
offline registry (only `rav1e`, an encoder) and reports
unsupported, never a fake frame; symphonia 0.5 has no Opus/ALAC.
`RendererToBrowser::VideoFrame` carries one decoded frame per
element (the shell keeps exactly one per `element_id` — a slow
shell never accumulates a backlog). `Destination` splits media
out of `Other` (`Audio` / `Video`, so `media-src` fires and media
inherits the right cap) and gains `WebSocket`. User activation is
the one handle, shared with every fresh `BindingState` (sticky
activation survives navigation); the autoplay policy defaults to
no autoplay with sound. `IntersectionObserver`'s constructor
options move to the constructor, where the spec puts them.
`PROTOCOL_VERSION` 10 → 11. Gate 1054/1054.

**Built — Stage 16 Phase 2 (2026-11-26):** media session,
audio sink, A/V clock, replaced-element leaf — Recs 4, 5, 6.
`MediaSession` is the `<video>` / `<audio>` state machine
(`pluto-js` `bindings/media.rs` drives it); the media element
is a replaced-element leaf in layout/paint with intrinsic sizing
from the decoded frame. The audio sink is cpal (null fallback
when no device exists) and the audio clock is the A/V master —
video is never scheduled by counting 16 ms tab ticks (the tick
drifts ~4% against 16.67 ms and there is no shell vsync signal).
Frames convert YUV → RGBA in the shell into the tab's live
resource table, marked dirty per blob id so the viewport
re-uploads just that texture. The phase-2 gate caught two
timing-dependent failures; the fix was deterministic clock
injection (`cfg(test)` manual clock, production untouched,
`presented > 5` threshold kept) in `session.rs` + `sink.rs`.
`PROTOCOL_VERSION` 11 → 12. Gate 1092/1092.

**Built — Stage 16 Phase 3 (2026-11-26, finisher):** History
API, same-document navigation, WebSocket transport,
`ReadableStream` + `EventSource` — Recs 8, 9, 11, 12. The phase-3
worker landed bindings without wiring and a non-compiling tree
(255 errors: a dropped `libc` dep, un-updated `CommitNavigation`
/ `DidCommit` / `WebSocketEvent` consumers); the finisher
restored the build and wired every path. The shell owns the
session history as `{url, state_json, scroll, title}` entries:
`pushState` / `replaceState` arrive as `HistoryPush` /
`HistoryReplace` (staged by the sync drain, forwarded by the
async drain), `history.back()` / `forward()` / `go(n)` as
`HistoryGo` (the shell moves the index, clamped, and commits
with a traversal); `CommitNavigation` carries `state_json`,
`traversal`, and the entry's `scroll` (the worker's layout
mirror and the shell's compositor must agree, or fixed / sticky
elements lay out at the wrong offset); a traversal restores the
state into the fresh realm and fires `popstate` after the commit
(`pending_popstate`, consumed in `handle_nav_outcome`);
`location.replace()` rides `nav_replace` to `DidCommit` and the
shell rewrites the current entry in place. `HistorySync`
(`{length, index}`) re-syncs the realm after every push /
replace / traversal — the shell is authoritative. A navigation
whose URL differs only in the fragment is same-document: no
fetch, no new entry — the URL updates in place, the anchor
(`NodeRect` geometry, clamped to `PageMaxScroll`) scrolls into
view, `hashchange` fires, and the entry's URL moves via a
`HistoryReplace` carrying the current state. No bfcache: Pluto
keeps none — a traversal re-fetches and rebuilds in a fresh
realm. WebSockets run on the broker (`serve_websocket`,
tokio-tungstenite, NOT the shared hyper client — no shared
client exists for the upgrade), gated by the `Destination::
WebSocket` handshake path; the shell routes `WebSocketOpen` /
`Send` / `Close` to a per-tab pump (`ws_commands`, cleaned up
by `Message::WebSocketDone`) and forwards its events as
`BrowserToRenderer::WebSocketEvent { socket_id, event }`, which
the renderer converts to `WsEvent` and delivers on the JS loop.
`ReadableStream` / `getReader` / `cancel` / `read` and
`EventSource` (retry, Last-Event-ID, CORS) ride the chunked
fetch channel (`FetchStreamEvent`). `PROTOCOL_VERSION` 12 → 13
(`CommitNavigation` fields + `WebSocketEvent.socket_id`).
Deferred: Service workers, WebRTC, MediaSource/MSE (needs Joel's
scoping decision), BroadcastChannel, `navigator.onLine`, full
WebVTT rendering, `<video>` controls UI, Fullscreen/PiP/Media
Session APIs, M5-remainder items, shell vsync signal.

### Milestone 9: Built-in Developer Tools ("Pluto DevTools")

Goal: inspect, debug, and profile websites directly inside Pluto without
relying on external browsers.

- **DOM & style inspector**: split-pane libcosmic DevTools panel showing
  the live DOM tree, computed taffy box-model overlays (margin/border/
  padding highlights in wgpu), and active CSS rules.
- **JS console & network monitor**: interactive rquickjs REPL console with
  `console.log`/`error` stack traces, plus a network waterfall showing
  pluto-net request timings, status codes, and headers.
- **Done criteria**: inspect any element on a page, toggle CSS rules live,
  view network requests, execute JS snippets in the active tab context.

**Stage 17 (M9 stages 1–2) — done 2026-11-28 (NOT the whole
milestone: inspector, matched rules / live CSS, network monitor,
dock, and structured stack frames are still open):** protocol 13
→ 14 (`DevToolsEval` / `DevToolsEvalResult` / `ConsoleLines`,
appended at the end of each enum); the console drain —
`TabJs::take_console_lines()` takes (never clones) the captured
`console` lines plus uncaught-error lines as `("error", …)`,
the tab thread forwards only new lines once per tick, and the
shell keeps the last 1,000 per tab (oldest evicted); the REPL —
`TabJs::eval_to_string()` drains microtasks first and formats
the result with `format_console_arg` on the tab thread (page
privileges only, a throw answers as the formatted exception);
a floating native console panel (hamburger menu → "DevTools")
showing the active tab's lines as untrusted plain text plus a
REPL input (`> source` echo, result line under it). Capture
runs always, so lines logged before DevTools opens are there
when it opens.

**Stage 18 (M9 stage 3) — done 2026-11-28 (NOT the whole
milestone: matched rules / live CSS, network monitor, dock, and
structured stack frames are still open):** protocol 14 → 15
(`DevToolsDomChildren` / `DevToolsInspectNode` / `DevToolsPickNode`
/ `DevToolsHighlight` and `DevToolsChildren` / `DevToolsNode` /
`DevToolsPicked`, appended at the end of each enum). The
inspector, read-only: the tab thread answers lazy DOM-tree
queries straight from the live `Dom` (root children on panel
open, children per expansion — dead ids answer empty, never a
panic); computed style + box come from the layout actor
(`LayoutJob::InspectNode`, reading `node_styles` +
`boxes_for_dom`; `ComputedStyle::to_pairs()` renders the main
properties as CSS strings — percentages stay percentages, never
fake px — and there are NO border fields anywhere: borders are
unmodelled in Pluto, padding box == border box); pick reuses
`LayoutJob::HitTest`; the highlight is a `DisplayItem::Highlight`
drawn as a thin outline (never a fill), emitted last in the
display list from `LayoutTree.highlight`, re-collected without
a layout pass on change, and cleared on panel close, deselect,
and navigation. Epoch discipline: the worker bumps `nav_epoch`
in `start_navigation` (also on worker-side navigations — link
clicks, form submits, JS `location` changes — with NO shell
`CommitNavigation`); the shell's per-tab `inspector_epoch` is
bumped on its own `CommitNavigation` sends AND adopted from
answers carrying a newer epoch, and answers with an older epoch
are dropped (the as-specified `epoch !=` rule would have
permanently dropped every inspector answer after the first link
click). The panel gains an Elements / Console tab strip; the
Elements view has the pick toggle, the lazy tree (chevrons,
tag + text preview), and the selected node's details (tag,
attributes, computed style, box model + the honest borders
note); a selected node whose inspect answer comes back with the
empty tag shows "node no longer in the document".

**Stage 19 (M9 stage 4) — done 2026-11-28 (matched rules +
live CSS; network monitor, dock, and structured stack frames
still open):** protocol 15 → 16 (`DevToolsNode` gains the
matched rules; new `DevToolsStyleOverride` appended at the end
of `BrowserToRenderer`). Matched rules are RETAINED, not
re-derived: `resolve_style` records one `MatchedRule` per
matching (rule, selector) in cascade order on
`NodeStyle.matched`, each with its declarations and the
cascade winner per property (last declaration in cascade
order wins; a winner whose `var()` fails or whose property
`apply_decl` does not know still reads as winning — the
computed style is what actually applied). Selector text comes
from `Selector::to_css()`; values are parsed-value renderings
(`#ff0000` shows as `#ff0000`, percentages stay percentages);
presentation attributes are not rules and are not retained.
Inline style is one entry (`element.style`, origin `Inline`,
source order `u32::MAX`). Live CSS is a separate DevTools
override sheet above the author cascade: overrides live in
the tab thread's per-document map
(`TabState.devtools_overrides`, never in the `Dom` or the
author sheet — page JS cannot see the override sheet, only
the computed style it produces), ride into the style pass on
the job's `ElementState.devtools_overrides`, and are applied
in `resolve_style` with a synthetic maximum `CascadeKey`
(origin rank `u8::MAX`, `!important`, max layer / specificity
/ source order) so they always win their property; they are
recorded as a matched entry (`DevTools override`, origin
`DevTools`) showing the raw typed value. The shell sends
`DevToolsStyleOverride` (set / clear, stale epochs ignored,
node-existence checked against the live `Dom`); the tab
thread updates the map and restyles the node's subtree
through the incremental `restyle` path (a failed incremental
attempt falls back to FullLayout — the pre-existing ~100%
fallback, not a DevTools bug), and the shell re-asks
`DevToolsInspectNode` for the fresh styles — messages are
processed in order, so no new answer variant was needed.
The inspector shows the matched rules under the computed
style: winning declarations are editable inputs (Enter
applies the value live; a submit with no draft, or a draft
identical to the current value, is a no-op), losers render
as `property: value (overridden)`; DevTools-origin rows
carry a × that clears the override. Drafts live per tab
keyed by (rule index, property) and are cleared whenever
the details are replaced, the selection changes, or the
inspector is cleared, so a stale index can never apply to
a different rule. **Open questions for Joel:** overrides
live in memory per document and RESET on navigation / reload
(the conservative default — persistence undecided); there is
no author-rule toggle-off (a rule can only be beaten by an
override, not disabled); an override whose `var()` fails
still reads as winning in its matched entry; editing a value
replaces the details on the next answer, so the input loses
focus after Enter (the draft is dropped with the refresh).

**Stage 20 (M9 stage 5) — done 2026-11-28 (network
waterfall; dock and structured stack frames still open):**
no protocol change — protocol stays 16. The waterfall is
broker-side only, no IPC: `NetworkBroker::serve` builds one
`NetworkRecord` per ask from the `ResourceEvent` stream
(`NetworkRecord` / `NetworkOutcome` / `NetworkLog` in
`broker.rs`), and the shell's Network tab reads the per-tab
log straight from the broker while rendering. A record
carries method, URL, final URL after redirects, destination,
status, content length, bytes received, sanitised request /
response headers, broker-side timing (`started` at `serve`
entry, `ttfb` at headers, `ended` at the terminal event),
and an outcome — `InFlight`, `Done`, `Error { code, reason }`
(a blocked request shows *why* it never hit the network),
or `Cancelled { reason }`. The panel shows method, status,
truncated URL, bytes, total, and a timing bar per row
(waiting start → TTFB solid, body TTFB → end at 45%); the
bar scale spans the earliest start to the latest end across
the rows shown, floored at 1 ms. Clicking a row selects it
(re-click deselects) and shows its detail below — full URL,
timing breakdown, sanitised headers; the selection holds
(tab, request), so switching tabs hides the detail instead
of showing the wrong tab's row, and a selection whose row
was evicted or cleared falls back to the click hint. **Interim
choices (Joel's calls):** the list clears on navigation (the
clear rides the tab's Document ask — a Document ask drops
the tab's whole log, in-flight + finished, before opening
its own fresh record, and a late event for a cleared key is
ignored, never resurrecting a row) and the finished ring
buffer caps at 200 rows per tab, oldest evicted. **Honest
limits:** timing is broker-side only — DNS / connect / TLS
are NOT split out (hyper hides them; the waiting phase is
one block), and a cache hit is not flagged (the broker
cannot tell a fresh-cache serve from a fast network fetch —
same event shape; its TTFB ≈ 0 is the tell). The scheduler
dedups globally, so a duplicate waiter aliases the first
task's record: cross-tab dedup records under the FIRST tab
only, and the second tab shows no row for its wait. Direct
(in-process fallback) mode produces no records at all — the
waterfall only sees broker-mode fetches. **Sanitisation
(§6.5, applied at the source, not hidden in the view):**
`Cookie`, `Authorization`, and `Set-Cookie` VALUES never
reach the panel — the header name is kept with the value
`(redacted)`, case-insensitive, on request headers at
record construction and on response headers at the headers
event (`Set-Cookie` is already stripped upstream; this is
defence in depth). **Tests:** 10 broker tests (timing,
200-cap, document-clear, dedup aliasing, sanitisation,
error outcome, orphan finish, serve-level completed /
failed / clear) + 5 shell tests driving the real shell
(seeded records land in the view, 200-cap through the seed
hook, detail view never shows secrets, click
select/deselect + detail lookup, list clears on a real
navigation serve).

**Stage 21 (M9 stage 6) — done 2026-11-28 (Guake-style
DevTools dropdown + terminal tab + external CLI):** no
protocol change — protocol stays 16. The floating panel
became a dropdown: it slides down out of the address bar
(F12 drops it, F12 again hides it — the hamburger menu's
"DevTools" entry shares the same path), exactly as wide as
the address bar (`address_bar_geometry`, from the nav row's
padding + four icon buttons + their spacing), 45% of the
window height by default, resizable by dragging its bottom
handle (15–85% of window height, saved on release, not per
move), at a fixed 0.90 alpha with fully opaque text. Open
animates (a 16 ms ticker, 1/18 steps, ~0.3 s); close is
instant. A captured-key listener (`listen_with`, Captured
status only) catches F12 while typing in the address bar or
the REPL, where the Ignored-only `KeyEvent` path never
fires; the ordinary `KeyEvent` arm is the second path, so
F12 toggles from anywhere in the window. The panel has a
fourth tab, Terminal, beside Elements / Console / Network:
an input + output log (1,000-line cap), in-memory history
(Up/Down), Tab-completion over the command spellings, and
`clear`. Both the terminal and a thin external `pluto`
binary speak the same language — a new `pluto-cli-core`
crate (clap parser + `CliRequest` / `CliResponse`, JSON
lines over a Unix socket at `~/.pluto/pluto.sock`, stale
socket unlinked + rebound, a live owner deferred to) — and
one shared handler in the shell (`execute_cli_command`,
`cli.rs`) runs them: `theme`, `go` (address-bar logic:
keyword → bookmark, empty → homepage, words → search,
else URL), `tab list|switch|close|open` (the real vertical
rail, 1-based index first, then id; the last tab cannot
close), `canvas open|close` (Record 144, M10 Rec 8: the
spatial canvas view — the header tab strip hides while it
is open, Escape closes it), `bookmark list|add|remove` (persisted),
`history [n]` (persisted file, newest first), `reload`
/ `back` / `forward` / `home`, `network clear`,
`console clear`, `devtools hide`, `blocker refresh|stats|
site [host]` (Record 146, M10 Rec 10: stats count the active
tab's network log, site flips per-site blocking for the host
or the active tab's site), `js` (page-privilege,
reuses the `DevToolsEval` path with the dead-tab guard —
the result lands in the Console tab, as for the REPL),
`version` (`pluto 0.10.28 (IPC protocol 28)`). The socket
side is a std thread + tokio mpsc (no oneshot — `Message`
must be `Clone`); each envelope carries its own
`std::sync::mpsc::Sender<CliResponse>` back. `js` echoes
`> source` into the tab's console lines before sending.
Structured stack frames: the shell parses the formatted
exception string at render time (`parse_stack_frames` —
`JS exception: ` prefix stripped, `at …` lines become
`StackFrame { function, file, line, col }`, URLs with
colons split from the right) and renders each frame as an
indented size-11 row under the message; unparseable stacks
fall back to the raw string. Height fraction and view
persist in preferences.json, now version 3 (v2 files load
with defaults). **Interim choices (Joel's calls):**
address-bar width (his mockup overrules the research's
full-width default); Esc does NOTHING in the panel — it
does not close it, it falls through to the page (research
Q4 correction, 2026-11-28 ~19:56); no hide-on-focus-loss;
opacity is a fixed constant, not a setting; terminal
history is in-memory only; `archive` is OMITTED entirely
(no stub, no dead control — capture needs the M10
capture-tab wiring, and the Vault is SQLite + zstd, not
redb); no tab-grouping (there is no spatial canvas — tabs
are the vertical rail). **Honest limits:** transparency
is unproven in the sandbox (no GUI here — on-box
screenshot proof of readability is owed); F12 is
window-scoped — it will not summon DevTools while
another app is focused — and pages listening for F12
keydown stop receiving it while Pluto is focused;
address-bar geometry is layout constants (a nav-row or
density change breaks it — `NAV_ICON_BUTTON_WIDTH` is
32 px at Standard density only); terminal focus tracking
has a click-away hole (no focus-change message in this
iced pin — Tab/Up/Down are gated on `terminal_focused`,
set by input events); the history walk drops the
in-progress draft; stack frames are render-only (no
source viewer exists); the socket listener starts in
`init` and is idempotent via `OnceLock`, so the first
test's temp HOME owns it in test runs (harmless). The
free `text_input::focus` helper does not exist in this
pin (only `TextInput::focus(&mut self)`), so focusing
goes through `Task::widget` + the focusable operation
directly. **Tests:** 18 shell tests (F12 toggle + Esc
no-op, slide ticks, geometry, window resize, resize drag
+ persistence, view persistence, view builds at small /
large heights, theme / tab / bookmark / history /
network+console clear / js / go / submit / completion+
history / stack frames / prefs v3 round-trip, socket
envelope answers on its channel) + 8 cli-core tests
(parser, completion, `archive` is not a command);
gate 1253, clippy clean across the workspace.

**Stage 22 (M10 Rec 1, security verification pass) — done
2026-11-28:** no protocol change — protocol stays 16. The
three Rec 1 items, verified rather than built: (1) the CORS
preflight fires on live traffic — the stale comment at
`service.rs:765` ("a preflight never fires on live traffic
yet") is fixed, and a live-traffic test proves it end to end
(a recording server sees OPTIONS then PUT, and the second
identical fetch reuses the cached preflight, Max-Age 60).
The test caught a real wire bug on its first run: the
preflight classified the script-declared method, but the
wire always sent GET (the server saw OPTIONS then GET, and
the response check failed on the 404). `execute_fetch` now
sends the script-declared method for CORS fetches
(`request.method`, parsed — an unparseable method fails the
fetch instead of silently becoming GET); other modes stay
GET by construction, and the redirect hop logic already
handled non-GET initials (301/302 POST→GET, 303
non-GET/HEAD→GET). (2) CSP `Violation` records reach the
console: the fetch gate records enforce + report-only
violations into a per-scheduler sink
(`Scheduler::csp_violations`, keyed by `tab_id`),
`Violation::console_line()` formats them (`error` /
"Refused to load…" for enforce, `warn` / "would violate…"
for report-only), and both drains route them into the
per-tab console (the M9 stage 1 drain, capped at 1,000
lines): the shell drains the broker's shared loader on
every `RendererEvent`, and the tab thread drains its own
loader once per tick in in-process mode only
(`broker_handle.is_none()` — the two drains never
double-report). Enforcement itself is unchanged. (3)
`Blocker::refresh` has production callers at last: the
broker-mode twin of the in-process refresh in `tab_main`
(load a fresh copy from the profile dir, refresh, swap
behind the lock) lives as `broker::refresh_blocker`, run
as a background task at startup (batched with the theme
task, outcome as `BlockerRefreshDone`, logged) and on
demand as `blocker refresh` in the terminal / external
`pluto` binary (new `BlockerAction::Refresh` in
`pluto-cli-core`; the answer is "refreshing…" and the
per-list summary — `RefreshOutcome::summary()`, e.g.
`EasyList: updated; EasyPrivacy: skipped (recent)` —
lands in the log and the terminal panel when it
completes; the socket answers synchronously, so an
external binary gets the "refreshing…" line and the
result in the log). The freshness gate (~4 h) still
applies — there is no force flag. `RefreshOutcome` is
re-exported from `pluto-net`. **Interim choices:** the
shell drain rides `RendererEvent` (no new IPC variant, no
new subscription — a violation surfaces within a tick of
the refused fetch); the document URL on a violation is
`request.top_level_site` (the request carries no full
document URL — the origin, not the page URL); the broker
owns the only refresh in broker mode, the tab thread only
in in-process mode. **Honest limits:** proven in the
sandbox by tests (live local servers, real fetches through
the broker and the tab thread), NOT yet on Joel's box — a
real CSP violation on a live page, and a real refresh
against the EasyList servers, are still owed on-box; the
inline CSP checks (`eval_allowed`,
`inline_script_allowed` in `js_host.rs`) still return a
bare bool and produce no `Violation` records — wiring
them is Rec 2, not this slice; meta CSP, report sending,
and the sandbox directive are untouched (Rec 2); the
broker's scheduler — and therefore its CSP policy
container — is still shared across tabs (a pre-existing
design wart; violation routing by per-request `tab_id` is
correct regardless). **Tests:** 7 new (preflight
live-traffic + cached-preflight reuse; CSP enforce +
report-only recording; broker drain with tab id +
sink-emptying; shell CSP console line end to end; terminal
`blocker refresh` + both `BlockerRefreshDone` shapes;
in-process tab-thread drain end to end); gate 1259
passed / 2 failed out of 1261 — the two failures are NOT
Rec 1 regressions: the known flaky pluto-media clock test
(passes alone on rerun) and the temporary live-Google
probe (`probe_live_google_searchbox`, which panics by
design after dumping events and is deleted when the
Google diagnosis lands — it was added by the diagnosis
work, not this slice); clippy clean across the workspace.

**Stage 23 (Google fix round — search box, borders, title,
wraps) — done 2026-11-28, verified in the sandbox, NOT yet
pushed (push waits for Joel's word; on-box proof owed):**
Joel reported on 2026-11-28 that the 7f386144 dots +
untypeable-search fix did NOT hold on his box: google.com
rendered with the logo but the search box ABSENT, "Google
Search / I'm Feeling Lucky" as bare text, the tab still
saying "Example Domain", mid-word wraps ("Image/s"), and
"Sign in" off-center in its button. Diagnosis (read-only,
same day) confirmed all five 7f386144 fixes present in the
pushed head and named four root causes; this round fixes
all four. (1) **Shadow cutoff:** nothing after the first
`BoxShadow` painted on-box. No smoking gun in the shader
math (erf closed-form is NaN-safe), the run machinery, or
the vertex layout; one plausible mechanism is an
out-of-range draw aborting the render pass mid-way, with
the frame then sticking because the next identical frame
is clean-skipped (`last_prepared` identity check). The
round makes the shadow a self-contained draw and adds
diagnostics instead of claiming a root cause: an
`on_uncaptured_error` handler (always on, fires only on a
real wgpu error), per-run tracing + a prepare summary
behind `PLUTO_PAINT_DEBUG=1`, and end-of-`prepare` range
validation that loudly logs and clamps any run whose
range exceeds its buffer instead of submitting it.
`fixtures/box-shadow-probe.html` is the minimal in-repo
test page Joel opens on his box (Google-like shadowed
search box, then "AI Mode" text, a second shadowed card,
and a blue-bordered box — everything after the shadow
must paint). (2) **Borders (the certain fix):** Pluto
painted NO borders at all, so even a working render was
nearly invisible. `pluto-css` now parses `border`,
`border-width/style/color`, and the four `border-<side>`
shorthands (`Value::Border` etc.; thin/medium/thick =
1/3/5px; missing width → medium, missing style → none;
`currentcolor` = current color; per-side styles/colors
differing are dropped — v1 is uniform-only);
`ComputedStyle.border` flows into taffy (`to_taffy_style`)
and the inspector; `DisplayItem::Border` (outer-minus-
inner ring, honoring radius, 30 floats = 120 bytes per
vertex) is emitted after the background, and the renderer
draws it with its own SDF pipeline (one self-contained
draw, like the shadow). This activates the UA rules
`input { border: 1px solid }` etc. — inputs grow 2px per
dimension under content-box sizing. (3) **Title:**
`start_navigation_with_body` reset `last_title` but not
`state.document`, so a layout during the stalled first
fetch re-read the OLD document's title. The worker now
carries `document_epoch: Option<u64>` — cleared at
navigation start, set where documents are installed in
`handle_nav_outcome` — and the title read in
`layout_and_submit` only trusts a document whose epoch
matches `nav_epoch` (else the title is "" and nothing
emits). `TitleChanged` and `DidCommit` both carry the
worker's `epoch` (protocol 16 → 17 — the bump is forced:
both messages changed shape); the shell keeps
`nav_epoch`/`title_epoch` per tab, drops a `TitleChanged`
whose epoch is older than the tab's navigation, and only
lets `DidCommit` clobber the title with the URL when no
title for that epoch has arrived. (4) **"Sign in":** an
inline-block holding only text has NO separate anonymous
text leaf — Taffy's `compute_child_layout` uses the
measure function's returned size DIRECTLY as the node's
border-box size (it adds no padding, unlike
`compute_leaf_layout`), and Pluto's `measure_text`
returned the CONTENT size only, so the `<a>` collapsed
to 46×20 (padding only) with glyphs at the border-box
origin. `measure_text` now takes the resolved
padding+border sums and returns the BORDER-BOX size
(known width stays border-box, definite space is
border-box space, Min/MaxContent add padding); `shape_leaf`
shapes at the content width and offsets glyph origins by
border + padding (content-box origin). (5) **Wraps:**
`shape_leaf` mirrors the measure path's 0.5px tolerance
(`set_size(Some(content_w + 0.5), None)`) and sets
`Wrap::Word` (overlong words overflow instead of
splitting mid-word), `Wrap::None` for `nowrap`/`pre`.
**Joel's correction, 2026-11-28 22:40: this is Pluto's
shadow pipeline/submit bug, NOT a Haswell limitation —
never frame it as hardware.** The no-copy rule was
RELAXED the same evening (Joel 22:44): small snippets
from Chromium/Firefox/WebKit are OK when needed to get
something working, minimal reliance, prefer original
code. **Cleanup:** the temporary
`probe_live_google_searchbox` test is deleted in this
round. **Tests:** 9 new (sign-in content-box origin; CSS border
shorthand + longhands; layout border-in-box + UA input 1px;
border vertices transform/opacity + degenerate inner;
builder border ring + paint order; border prepare run;
post-shadow prepare — refactored to share a `test_device`
helper; worker stale-title stall test — verified to FAIL
with the document-epoch gate disabled, so it genuinely
catches the bug). **Honest limits:** proven in the
sandbox only — the shadow cutoff, border visibility,
title, and wraps all still need Joel's on-box proof with
`fixtures/box-shadow-probe.html` (serve it with
`python3 -m http.server 8000` from `fixtures/`, then
open `http://127.0.0.1:8000/box-shadow-probe.html` —
`file:` URLs are disallowed in the address bar).

**Stage 24 (Settings as a tab page) — done 2026-11-29,
verified in the sandbox, NOT yet pushed (push waits for
Joel's word; on-box proof owed):** Joel changed his mind
(2026-11-28 23:11): Settings stops being the centered
floating dialog (440px) and becomes a full page in a tab,
opened from the hamburger menu entry. Same controls, same
immediate-apply + persist behavior — just living in a tab;
the dialog is gone entirely. Implementation is a chrome
tab, not a web page: `TabKind::{Web, Settings}` on `Tab`
(a settings tab has no worker, no renderer subscription —
`subscription()` skips it — and no history; its homepage
draft lives on the tab as `SettingsDraft`). The menu's
"Settings" entry reuses the existing settings tab when
there is one (`open_settings_tab`); `about:settings` is the
tab's address — typed in a web tab's address bar it
converts THAT tab (`commit_tab` intercepts the URL before
any worker is involved), and navigating away from a
settings tab converts it back to a web tab (the worker
starts on the next subscription pass, `pending_url`
holding the URL until `RendererReady`, exactly like a
fresh tab's first load). Reload on a settings tab stays
put. The page itself is the dialog's controls re-laid-out
as a centered 640px column in a scrollable (`settings_page`,
no Close button — the tab closes like any tab); the
homepage input keeps its live validation (a valid value
saves at once, an invalid one shows an error and saves
nothing). No VPN section — that lands with M11, there is
no VPN to configure yet. No settings, defaults, or file
format changed (preferences.json v3 stays the store); no
protocol bump (stays 17). **Tests:** 5 new + 1 rewritten
(settings opens in a tab from the menu + reuse + close;
reopens after close; `about:settings` in the address bar;
navigating away converts to web; reload stays on
settings). **Honest limits:** proven in the sandbox only —
opening Settings from the menu, each control applying +
persisting across restart, and the tab's address-bar
behavior all still need Joel's on-box proof.

**Stage 25 (Input-fix round: dead link clicks + missing
cursor shapes) — done 2026-11-29, verified in the sandbox,
NOT yet pushed (push waits for Joel's word; on-box proof
owed):** Joel confirmed on his box (2026-11-29 ~02:43):
clicking a link in a Python `http.server` directory listing
did nothing at all — no navigation, no HTTP request — and
the mouse cursor never changed shape over text or links.
Two root causes, one shared path. **(1) Link clicks:**
an inline `<a>` has no layout box of its own — its text
lives in an anonymous text leaf (`dom: None`) — so
hit-testing returned the enclosing `<li>`, and
`find_link_href`, which walks UP from the hit node, never
found the anchor. Fix: `TextSpan.dom` records the
innermost inline element that produced the span
(`append_inline` tags its direct text/br spans; block-level
text and `<br>` stay `None`), `shape_leaf` carries that
owner onto each `ShapedGlyph` (plus `line_top`, from
cosmic-text's `run.line_top` — `run.line_y` is the
BASELINE offset, and using it put every glyph's line one
ascent too low so hit-testing missed the line entirely),
and `LayoutTree::hit_test` resolves a point inside a text
leaf to its glyph owner (same-line glyph with the greatest
x at or left of the point; cell runs to the next glyph's x
or the leaf's right edge; no glyph → the leaf contributes
nothing and the block's own box decides). A glyph hit
displaces its parent block or any ancestor of it; a plain-
text glyph resolves to the parent block itself. **(2)
Cursor shapes:** the shell never overrode iced's
`Program::mouse_interaction`, which defaults to the arrow
— the cursor could never change. Fix: the worker computes
the shape on every pointer move (`handle_pointer_move`,
before the hover-chain early return — the shape can change
while the chain is unchanged) via hit-test + `find_link_href`
(link → `Pointer`) and a new `LayoutJob::HitGlyph` /
`LayoutTree::glyph_at` query (glyph → `Text`, else
`Default`), sending `RendererToBrowser::CursorChanged`
only when the shape changes (deduped on
`TabState.last_cursor_kind`, reset on navigation); the
shell stores it per tab (`Tab.cursor_kind`, reset on
`DidCommit`) and the viewport mirrors it through a
`mouse_interaction` override that returns the stored shape
when the cursor is over the viewport bounds, else the
default. **Protocol bump 17 → 18, forced:** the new
`CursorChanged { kind: CursorKind }` variant (appended at
the end of `RendererToBrowser`, `CursorKind` =
`Default`/`Pointer`/`Text`) is a wire change. **Tests:** 6
(layout 2, worker 2, shell 1, IPC 1) — the two temporary
diagnostic tests became four regression tests (inline-link
click navigates + plain-text/empty clicks don't; inline
anchor hit + plain-text block hit + `glyph_at`), plus the
pointer-move cursor kinds + dedup, the shell store/reset,
and the IPC round-trip.
**(3) Text-input glyph/caret mismatch (added to the round\n2026-11-29 ~05:37 from Joel's screen recording):** typing\n"gdf" / "gdfgdg" / "gdfgdggdgg" into the Google search box\npainted the text CENTERED while the caret stayed pinned at\nthe left edge. **Separate root cause from (1)/(2)** — a\nUA-stylesheet inheritance issue plus a caret approximation,\nnot hit-testing. The glyphs were centered because Pluto's\nUA sheet had no `text-align` rule for text controls, so the\ninput inherited `center` from Google's `<center>` wrapper\n(UA: `center { text-align: center; }`); the caret sat left\nbecause `caret_display_items` computed\n`geometry.x + 2 + chars * 7.0` — left-aligned by assumption,\nwith a fixed 7px char width. Fix, two layers: (a) UA sheet\n`input, select, textarea { text-align: initial; }` — the\nreal browsers' default, which breaks the inheritance (the\nvalue paints left-aligned, as the page intends; an author\n`text-align` on the control still wins); (b) a glyph-based\ncaret — `ShapedGlyph.advance` (x distance to the next glyph\nin its line; the last glyph's advance runs to the line's\nend) computed in `shape_leaf`, `LayoutTree::caret_x(id,\nchars)` reading the caret's page-x off the control's shaped\nglyphs (single visual line only; `None` for multi-line /\nwrapped text or past-the-end), a new `LayoutJob::CaretX`\nactor query, and `caret_display_items`/`with_caret` now\nasync, using the glyph x on the first line (selection ends\ntoo) and falling back to the old guess otherwise. **Tests:**\n+3 (layout 2 — input ignores inherited center; `caret_x`\nfollows glyphs and beats the 7px guess — worker 1 — typing\n10 chars puts the caret one advance past the last glyph).\n**Honest limits:** proven in the sandbox only — a real\nlink click, real cursor shapes, and real search-box typing\nwith the caret at the text end on Joel's box still need his\non-box proof. A `<button>` with no centered ancestor still\nleft-aligns its label (real browsers center it) — unreported,\nleft as a follow-up, not fixed here.

**Stage 26 (Layout-engine round: flex / grid / flow / DOM
layout core) — done 2026-11-29, verified in the sandbox,
NOT yet pushed (push waits for Joel's word; on-box proof
owed):** Joel (2026-11-29 ~06:35): "we need to work out
all the flex grid flux dom shit" — "flux" reads as
flow/float. Diagnose first (Phase 1, 14 failing repros +
7 ignored remainders), then fix in load-bearing order
(Phase 2). Scope: `crates/pluto-layout/` only (+ this
note); `pluto-css` needed no changes, `pluto-browser` /
pluto-ipc untouched. No protocol bump (still 18).
**Floats:** `float`/`clear` had no parse arms at all —
silently dropped, no float layout in Pluto — while taffy
0.15.1 already implements float layout natively (default
`float_layout` feature). Fix: parse arms + `ComputedStyle`
`float: Float` / `clear: Clear` + mapping to taffy's
`Style.float`/`clear`. Two Pluto-side traps found while
wiring it: (a) a floated element was routed through the
inline path and then wrapped in an anonymous flex row,
where taffy ignores floats — `build_children` now
blockifies any element with `float != none` (flush spans,
`build_node`) and `wrap_inline_runs` never wraps a floated
leaf; (b) a floated `<img>` (or `display: block` one) went
through `build_node`'s generic path and collapsed to 0x0 —
`build_node` now sends `<img>` to `build_atomic`, which
sizes it from intrinsic / width-height attributes / CSS.
Floats position, block siblings flow beside them, and
`clear: both` drops below — all proven by repro. **Grid:**
`repeat()`/`minmax()` in track lists collapsed to `Auto`
(`repeat(3, 1fr)` became `[Auto, 1fr]` — wrong count AND
size). Fix: `parse_track_list` rewritten with a top-level
tokenizer (parens-aware) — `GridTrack::{MinMax, Repeat}`
+ `TrackSize` + `RepeatCount::{Count, AutoFill, AutoFit}`,
mapped to taffy's `GridTemplateComponent::Repeat` /
`TrackSizingFunction`. Also new: `align-self` /
`justify-self` (were missing; taffy has them as
`Option<AlignItems>`), `order` (taffy has NO order — Pluto
stable-sorts the container's children by it at build time,
text runs and `<br>` count as order 0, block parents
untouched), `grid-auto-rows`/`grid-auto-columns`,
`grid-template-areas` + `grid-area` (quoted rows parsed
and validated rectangular; the name resolves against the
parent's areas at build time in `style_for`, filling only
`auto` sides so an explicit longhand wins; areas map to
taffy's `GridTemplateAreas`, 1-indexed line numbers),
`aspect-ratio` (`(f32, f32)` → taffy's single factor).
**Single-value track lists were also dropped** — `50px`
parses as `Value::Length`, not `Raw`, so the old arms
ignored `grid-template-columns: 100px` and
`grid-auto-rows: 50px` entirely; `parse_track_list_value`
now handles the single-value form (and `auto`/`none`).
**`display: inline-flex` / `inline-grid`** were dropped
(the arm returned early, keeping the previous display):
new `DisplayKind` variants, mapped to Flex/Grid in
`to_taffy_style`, treated as atomic shrink-to-fit boxes in
`build_children` (same arm as `inline-block`, with the
`build_atomic` → `build_node` fallback for block content).
**`white-space: pre-wrap`** collapsed spaces like
`normal` in `process_text` — now preserved verbatim (the
shaper already gave it `Wrap::Word`, so lines still wrap).
**Incremental classifier:** `layout_properties_changed`
did NOT compare `border`, `justify_content`, `align_items`,
`justify_items`, `align_content`, or `grid_auto_flow` — a
change to any of them rode the PaintOnly path and left
taffy's cached geometry stale (a border-width change
repainted the old box; a `justify-content` change did
nothing at all). All six plus every new Stage 26 field are
now compared. The PaintOnly-path staleness itself
(`refresh_meta_styles` never calls `taffy.set_style`) is
unchanged: the classifier fix routes such changes to
SubtreeLayout/FullLayout, which rebuild the subtree.
**Tests:** +14 layout repros from Phase 1 (13 failed, 1
passed vacuously — the `clear` test, rewritten to
discriminate), 13 now green; +1 new ignored repro
(`float_text_wraps_around_float`). **Deliberately left
(8 ignored repros, each with its reason in the test):**
text wrapping around a float, `vertical-align`, inline
images in text, `display: contents`, list markers,
`::before`/`::after` + `content`, multi-column, and
`overflow-wrap`. The first three share one root cause: they
all need a real line-box model. Taffy 0.15's float code
confirms it — `BlockContext::find_content_slot`, the
line-box narrowing beside a float, is defined and never
called, so a text leaf still shapes at full width from the
container's left edge. The line-box model is the next
layout milestone, not a small fix — it also unblocks
vertical-align and inline images in text. Inline elements
inside a flex/grid container are still merged into the
parent's text run instead of becoming their own items
(pre-existing; common cases work because the run itself is
the item). A floated element nested inside an inline
element is likewise still ignored by the float path.
**Honest limits:** proven in the sandbox only — real
pages exercising flex/grid/flow on Joel's box still need
his on-box proof (a flex row with `align-self`, a grid
with `repeat()`/`minmax()`/areas, a floated image with
wrapping text — the text wrap is the one that will still
look wrong on-box until the line-box model lands).

**Compatibility round 2 (grid/flex + real line-box model) —
done 2026-12-01, verified in the sandbox, NOT yet pushed
(push waits for the main chat's verification):** the line-box
model Stage 26 deferred is now built, in `crates/pluto-layout`
only (+ `pluto-css` for the `PseudoElement: Hash` derive).
**Line-box model:** `plan_leaf_lines` plans each text leaf's
lines against the floats intruding into its block container
(`float_edges`, slide-down below floats, up to 4 retries),
its inline atomic items (img/svg/canvas/video, with
`vertical-align` extents), and `overflow-wrap` splitting;
`shape_leaf` repositions glyphs onto the planned lines by
byte offset; `apply_line_box_heights` (up to 3 rounds) gives
a leaf whose planned height differs from its natural height
a definite taffy height, tracked in
`line_height_overrides` so stale overrides are restored.
**Inline atomics:** replaced elements inside a block
container become zero-width `AtomicItem` tokens in the leaf
(`record_atomic`) instead of separate taffy nodes; `recollect`
synthesizes one `LayoutBox` per planned atomic (paint draws
frames/posters/black exactly as for a standalone leaf).
**`display: contents`:** `build_children_into` recurses
through the ghost so its children land in the parent's flow
and its text merges into the surrounding run.
**`::before`/`::after`:** `resolve_pseudo_style` computes a
pseudo's style from its originating element (non-inherited
props reset, no DevTools/inline styles); `push_pseudo_span`
emits the `content` text into the run.
**List markers:** `list_marker` synthesizes a marker box
(`•`/`◦`/`▪`/`1.` — alpha/roman fall back to disc) outside
the item's left edge; `list-style-position: inside` is not
modelled. **Overflow-wrap:** the plan splits an overlong word
across lines (proportional fragment widths) and shaping uses
`Wrap::WordOrGlyph` for those leaves. **7 of the 8 Stage 26
ignored repros now pass and are un-ignored** (float wrap,
vertical-align, inline image, display: contents, list
marker, ::before, overflow-wrap — the last with a
strengthened test: ≥3 lines and no glyph past the box edge).
**Left: `multicol_splits_content`** — real fragmentation /
column balancing is a bigger build than this round; do NOT
fake it by splitting the child list; `column-count` stays
dropped with no parse arm. **Facebook choke point (PROVEN,
fixed):** `resolve_style` inherited `align-items` /
`justify-content` / `justify-items` / `align-content` —
all four are NOT inherited per CSS — so a `flex-start` on a
distant ancestor shrank the whole login chain to the
placeholder width (email 140, password 58, button 36); all
four now reset to `normal`. Inputs also size by their `size`
attribute (default 20 chars) instead of placeholder text
(`control_width` + `single_line` on `LeafText`). Mirror
re-probe: whole chain 536. **Floated leaf 0×0 (PROVEN,
fixed):** taffy 0.15's float path resolves a definite style
length to "measure with the container width"
(`resolve_sizing_keyword` returns None for a plain length)
instead of passing it as a known dimension, so the measure
result IS the float's size — and Pluto's measure returned
0 for a content-less leaf with no known dimensions. Fix:
`measure_node` passes the node's definite style size
(`definite_dimension`, length or percent against the
available width / parent height) into `measure_text`,
which uses it as the fallback in the non-text-leaf arm.
**Two regressions the line-box work itself introduced,
caught by the suite and fixed this round:** (a) incremental
relayout panics — `apply_line_box_heights` called
`TaffyTree::style` on taffy ids removed by a rebuild, and
`style()` panics on a stale key (it indexes the slotmap
directly); overrides are now pruned to the live tree each
round. (b) `broken_img_renders_alt_text` — the atomic work
moved a broken img's alt text into the parent leaf as a
span, so the img has no box of its own; the test now finds
the alt span by text + span dom instead. **Honest limits:**
a line that grows past the strut into a float is not
re-checked; overflow-wrap fragment widths are proportional
estimates; `white-space: pre`/`nowrap` lines never slide
down; pseudo `font-size` differences are a documented edge
case (leaf font comes from the parent at flush time);
markers use a 0.6em-per-char width estimate.

**Multi-column layout — done 2026-11-30, verified in the
sandbox, unpushed:** the last Stage 26 remainder
(`multicol_splits_content` was deliberately ignored in
compat round 2 — real fragmentation, not child-list
splitting). Taffy 0.15 does no multicol, so this is
Pluto-side fragmentation in `pluto-layout`, three phases
around the line-box pass: **(1)** `apply_multicol_widths`
(pins each `column-count` / `column-width` container to
its column width, box-sizing-proof, restoring previous
overrides first — `TaffyTree::style` panics on stale ids);
**(2)** `apply_multicol_heights` (balances the flow into
columns — smallest height whose band boundaries never cut
a text line, an atomic, a float, or a `break-inside:
avoid` box; a block's head/tail zones are solid so a
fragment never holds zero content; an author `height`
keeps its value and the content overflows into extra
columns to the right) and pins the container's taffy
height so ancestors shrink; **(3)** `fragment_multicol`
in `recollect` (after glyph shaping, before atomic
synthesis) slices each subtree box into one fragment per
overlapped band, the container patched back to full
width; fragments carry sub-plans so atomics land in their
own column. `column-gap: normal` is 1em; count capped at
64. Two traps the suite caught: **(a)** `plan_for_box`
returns `None` for plain wrapping text (it only plans
floats / atomics / overlong words) — the balance derives
those lines arithmetically from the leaf height /
`line_height`, and span slicing forces the same plan via
`plan_leaf_lines` with an inert zero-size float far above
the page. **(b)** Float noise: a line top of 191.99998
vs a boundary of 192.0 put the line in different bands
in balance vs fragmentation — all band comparisons now
quantize to 0.01px (`multicol_q`). `column-count` only
accepts bare numbers (`number_value` also claims
Lengths, so `columns: 2 190px` used to resolve to count
190). **Deliberately left out:** `column-rule` (parsed,
not stored — paint work), `break-before` / `break-after:
column`, `column-fill: auto` (only `balance`), nested
multicol, borders on every fragment (should be first/last
only), transforms inside multicol containers, scrolled
inner containers in a multicol flow.

**Corner fill-in + CI cookie fix — done 2026-11-29,
verified in the sandbox, pushed with Stage 26:** **(a)
Corners (Joel 2026-11-29 ~05:26: "yea just fill it in"):
the rounded corners of the window are libcosmic's outer
container (`window_corner_radius`, ~8–12px unless
`core.window.sharp_corners` is set) — libcosmic CSD is
active on Joel's box (the traffic-light dots), NOT the
window manager's frame. Fix is one line in
`crates/pluto-browser/src/lib.rs` (`init`:
`core.window.sharp_corners = true`) + regression test
`init_sets_sharp_window_corners` (both CSD and SSD).
Caveat: on a Wayland session the first `WindowState`
event re-derives the flag and re-rounds a floating
window's corners — Joel runs X11, so correct for his box.
**(b) CI cookie fix:** CI went red on head `519b5a6c`
(run 46268590321) with exactly one failure,
`cookies::tests::cookies_persist_across_restart_without_session_cookies`
("a cookie header comes back after reload"). Root cause
was a race, not an input-fix regression: the four broker
`serve` tests ran without holding `TEST_HOME_LOCK`, so a
broker test's trailing `cookies::save_from` (which resolves
the profile dir from ambient `HOME` at call time) overwrote
the cookies test's temp-dir `cookies.json` with a
marker-less jar between its file-read assert and its
`load_into`. Fix: `TEST_HOME_LOCK` held through
`serve.await` in all four broker serve tests
(`crates/pluto-browser/src/broker.rs` only); the cookies
test itself is untouched. The CI run itself is the
regression check — no test can deterministically observe a
race that didn't happen.

**Google search noscript paint — done 2026-11-29, verified
in the sandbox, NOT yet pushed:** after hitting Enter on a
Google search, Joel's box showed the results page's leading
`<noscript>` block as raw visible markup (`<style>table,div,
span,p{display:none}</style><meta ... refresh><div>Please
click here ...`) instead of rendering. Root cause was the UA
sheet: it hid `head, title, style, script, meta, link, base`
but NOT `noscript`. With scripting on (always, in Pluto) the
tokenizer keeps noscript contents as one raw-text node, and
nothing suppressed the element — so all ~265 fallback chars
painted as the page's only visible content (repro tests fail
with exactly that string before the fix). Fix is one rule in
`crates/pluto-css/src/lib.rs` (`UA_CSS`: `noscript` joins the
`display: none` list) + two regression tests
(`noscript_raw_text_never_paints_with_scripting_on` in
pluto-layout, `worker_google_search_noscript_text_does_not_paint`
in pluto-browser). Caveat: the rule assumes scripting on — if a
JS-off mode ever lands it must go with it, since scripting-off
noscript contents are real elements that must render.
**Honest remainder:** hiding the block does NOT make search
results appear — the live results page is JS-rendered (zero
server-rendered result links; five inline scripts, no `src`).
A headless probe of the real saved search page paints 9 glyphs
and stays there after 10 s, with zero console lines and no JS
errors at all: the scripts run silently and render nothing.
That silent JS-rendering gap is the next milestone, not this
fix — and it throws no error to chase. Also still open from
this screenshot: `<meta http-equiv="refresh">` is not
implemented anywhere in Pluto (the meta here sits inside
noscript so it is inert either way), and `LoadFailed` carries
no epoch, so a stale failure can overwrite the status bar
after a later commit (the `blocked_by_filter: EasyList:114:
 /a/?ad=` line in the screenshot is a main-frame navigation
failure, but the blocked URL itself is not in the screenshot
and not in the page HTML — it needs Joel's console/network
panel to identify).

**Site-compat Round 1 (JS parse gaps) — done 2026-11-30,
verified in the sandbox, NOT yet pushed:** the Round 0
mirrors showed Facebook failing to parse ALL 49 of its inline
scripts (`SyntaxError: expecting ';'`), Yahoo ×3, Apple ×4 —
and no Facebook JS running at all. Bisecting the extracted
scripts against the bundled QuickJS (parse-only, raw `JS_Eval`
`COMPILE_ONLY`) showed the parser itself was innocent: every
failing inline script was a **data block**
(`type="application/json"` / `application/ld+json`), which
Pluto classified as a classic script and sent to the engine —
JSON's first `:` is a syntax error. Fix is a type gate in
`crates/pluto-html` (`classify_script_type` in `scripts.rs`:
only absent/empty/`module`/JavaScript-MIME `type` executes;
anything else, plus `importmap`, is inert data that is never
fetched or executed — parser in `streaming.rs::handle_script`,
preload scanner in `scanner.rs::classify_element`), with
regression tests in all three files. The same bisect showed
Facebook boots entirely from **`data:` URI scripts** (the
`requireLazy` bootloader stubs), which Pluto skipped as
"failed" fetches (empty bytes under a `src`): `fetch_script`
in `crates/pluto-browser/src/page.rs` now decodes `data:`
scripts inline (reusing the renderer's `decode_data_url`)
instead of fetching, so parser-blocking and async/defer
`data:` scripts execute. The re-probe then exposed the real
blocker: **classic scripts evaluated in strict mode**.
rquickjs's `EvalOptions::default()` has `strict: true`, so a
plain `ctx.eval(source)` runs every classic script strict —
and the stubs' implicit globals (`__annotator = …`,
`requireLazy = …`, `_btldr = …`) threw `ReferenceError` at
their first statement (41 `requireLazy is not defined` in the
first re-probe). Fix is `sloppy_eval_options()` in
`crates/pluto-js/src/realm.rs`: classic eval (plus the REPL
and top-level-await eval) runs sloppy; an in-source `"use
strict"` directive is still honored by QuickJS, and modules
stay strict per spec. Regression tests:
`classic_eval_is_sloppy_unless_source_is_strict` (pluto-js),
`worker_json_data_blocks_skipped_and_data_script_runs`
(pluto-browser). Re-probe of the Round 0 mirrors (40 s per
site, fresh worker each): **parse errors 60 → 4, total
console errors 77 → 15** — Facebook 49 → **0** (its JS now
runs clean), Yahoo 10 → 6, Apple 17 → 9. **Honest
remainder:** the 4 remaining parse errors are all Apple
`SyntaxError: expecting ';'` from the module loader declaring
the 9-byte `not found` body of 404'd imports
(`ComponentMap-…`, `HpViewport-…`, … — missing from the
mirror, present on the live site): Pluto executes error bodies
as scripts instead of skipping failed fetches, a robustness
gap for a later round, not a parse gap. Also still open from
the probes (catalogued, not parse gaps): Yahoo 5× `cannot
set property 'data' of undefined` from its `$RC` chunk
loader (likely a chunk missing from the mirror) + 1 script
over its wall-clock budget; Apple 3× `indexOf` of undefined,
1× `module rejected`, 1× `not a function`. Known gap in the
`data:` fix, for M10 Rec 2 (CSP gaps): unlike a network fetch
it runs no CSP fetch gate. (Probe method note: the mirror
stores files under their FULL URL path including the query
string — `7730-….js?dpl=sha-…` is the filename — so a probe
server must serve the raw request target verbatim; stripping
the query 404s every `?dpl=` asset and its `not found` body
then executes as JS, which is what the first, invalid Round
1 re-probe measured.)

**Site-compat round (Facebook styling) — done 2026-11-30,
verified in the sandbox, NOT yet pushed:** Joel's box showed
facebook.com loading with its JS running but painting as a
single unstyled column, and his log showed the 2.87 MB
stylesheet downloaded in full and then discarded:
`[pluto] render-blocking timeout, skipping stylesheet …`
(`RENDER_BLOCKING_TIMEOUT = 5 s`). Root cause: the load's
`fetch_text` was bounded by the render-blocking deadline, and
on timeout it returned `None` — the sheet's bytes were thrown
away and the page never restyled, unlike a real browser, which
applies a late sheet on arrival. Fix is a late path:
`fetch_stylesheet` / `fetch_text` in
`crates/pluto-browser/src/page.rs` now distinguish timeout
from failure (`FetchTextOutcome::{Got, Failed, TimedOut}`); a
timed-out sheet is recorded in `StreamingLoad::sheet_timed_out`
and reported as `Document::pending_stylesheets` from
`finish_document` (the `Document` keeps its `style_sources` +
`sheet_cache` so the late merge has something to merge from).
After commit the tab thread fetches each pending sheet without
the deadline (`fetch_sheet_with_imports`, same loader and Stage
9 gates, `@import` chain included, scheduler's own 20 s total
timeout as the bound) and applies it via
`Document::apply_late_stylesheets`, updating the host sheet
(`BrowserDomHost::set_document`) and doing a full non-incremental
`layout_and_submit` — the `StylesheetOutcome` channel in
`crates/pluto-browser/src/renderer.rs` mirrors the `@font-face`
outcome pattern (epoch + still-pending checks drop stale or
duplicate outcomes; a failed late sheet leaves the page unstyled
for it, never fatal). The 5 s first-paint timeout is unchanged:
a slow sheet still unblocks first paint, it just restyles on
arrival now. **The "double fetch" in Joel's log was a misread,
not a bug:** the second broker id was a dedup waiter on the
still-running first fetch (no second `run_fetch` / `network
request` / `broker done` for it). The scheduler dedup is
in-flight-only, and a stored response with no freshness and no
validator is a cache MISS (correct per RFC 9111), so a fast
subresource on a bare server whose preload fetch already
finished IS fetched twice — pinned in the test as the boundary,
not fixed here. Regression tests:
`load_page_slow_stylesheet_applies_late` and the `/a.css`
exact-count pin (page.rs),
`worker_late_stylesheet_applies_after_commit` (renderer.rs).
Mirror re-probe (scratch probe, deleted after the run): the
Round 0 Facebook mirror with its 1.4 MB sheet delayed 6 s —
first submit unstyled, late sheet applied, resubmit carries
Facebook's link blue `#0866ff` (the sheet's
`body{color:#1c1e21}` is NOT a fingerprint: every visible text
element overrides it with its own class colour, so it never
paints). **Honest remainder:** FullLayout every frame, 100%
fallback, layout p50 ~3.5 s on the Facebook page — the perf
work is untouched by this round. The small black-box artifact
over the footer text in Joel's screenshot is not explained by
anything in this round and is still open.

**Site-compat round (DOM methods for example.com) — done
2026-11-30, verified in the sandbox, NOT yet pushed:** Joel
found on-box that example.com shows English only in Pluto but
all six languages in Chrome. The page's HTML is one English
paragraph plus `<script src=/s.js>`; s.js injects the other
five paragraphs, reorders by `navigator.languages`, and adds
the book SVG. It died on its first statement in Pluto — and
strictly even before it: `B.children[0]` threw first, since
Pluto had no `children` getter either. Fix implements the four
missing pieces: `Element.insertAdjacentHTML` (all four
positions; new `DomHost::insert_adjacent_html` seam, fragment
parsed in the right context, scripts inert, `SyntaxError` on
an invalid position), `ParentNode.prepend` (moves nodes, never
duplicates; strings become text nodes), the `children` getter
(elements only) and the `lang` content-attribute accessor,
and `navigator.language` / `navigator.languages`
(`["en-US", "en"]` — Pluto has no locale plumbing yet, so
that is the default; `languages` is a plain, not frozen,
array). `querySelectorAll` already returned a real Array, so
the spread in s.js worked. The `<svg>` / `<use href=#q>` in
the injected fragment is handled: `<use>` resolution landed
in M7 Phase 3, and layout keys SVG on tag name, so the
namespace dropped by `BrowserDomHost::clone_from` (unlike the
test host, which preserves it) does not block the icon — that
inconsistency is noted, not fixed here. Regression tests:
`insert_adjacent_html_all_four_positions`,
`insert_adjacent_html_scripts_are_inert`,
`insert_adjacent_html_invalid_position_throws`,
`prepend_moves_existing_node_and_keeps_order`,
`children_returns_elements_only_and_lang_reflects`,
`navigator_languages_defaults`,
`spread_of_query_selector_all_works`,
`example_com_script_injects_translations` (pluto-js, runs the
literal s.js), and the end-to-end
`worker_example_com_script_injects_translations`
(pluto-browser: the real worker serves the saved page + s.js
from localhost; first display list carries the six paragraphs
and DevToolsEval confirms 6 paragraphs, English first). **Not
in this round:** `ParentNode.append` (the sibling of
`prepend`; nothing in s.js needs it), `prepend`/`append` on
`Document`, and RTL shaping of the Arabic paragraph (it
paints; direction correctness is layout work).

**Address-bar glow round — done 2026-11-30, verified in the
sandbox, NOT yet pushed:** Joel saw the animated mockup
(Space `address-bar-glow-mockup`) and loves it. The 3px
bottom progress bar (Stage 11 Rec 9) is REMOVED — the load
progress now traces around the address bar's outline instead.
New `crates/pluto-browser/src/address_glow.rs`: a `canvas`
under the text input in a `stack` draws a 2px ring 3px
outside the bar, starting top-centre and sweeping clockwise,
its filled arc length equal to load progress (0% -> 0 deg,
100% -> 360 deg). Trail grades `#3E88FF` -> `#A1C0EB` along
the arc with a white `#FFFFFF` comet tip over the final
~20 deg; a faint `rgba(62,136,255,0.16)` full-outline track
shows underneath while loading. At 100% the full outline
flashes brighter (x1.25) for 350 ms, then fades out over
0.8 s (ease-in-out); during a stall the arc freezes where
progress stopped. The glow is driven only by real
`LoadProgress` events (fraction = the old bar's mapping:
byte ratio, 1.0 for a zero total, 0.5 indeterminate) plus a
16 ms `GlowTick` fade after a commit / crash / failed load.
The canvas sits BELOW the input and the stack is always
present, so clicks, typing, the Go icon, and the I-beam
cursor are untouched and the input keeps its widget-tree
state when the glow appears or fades. Deviations from the
mockup, forced by the real shell: the mockup's bar is a
38px pill (radius 999px) but Pluto's real address bar is a
`small_text_input_style` input with the shell's 4.0px radius,
so the glow traces a 4px rounded rect (7px at the ring);
iced has no drop-shadow blur, so the outer glow is faked
with two wider, fainter strokes of the filled arc; and
Pluto has no Stop button (Reload only), so there is no
stop-freeze — the glow fades when the load ends. The
`Canvas` widget does not clip to its bounds (its `draw`
translates and draws the geometry as-is), so the ring 3px
outside the input still renders. Tests: `load_fraction`
(known/zero/no total), `glow_fade_alpha` (hold then fade),
`rounded_rect_outline` (top-centre start, clockwise,
perimeter length), `arc_prefix`, `segment_color`
(blue -> bright -> head; no head on a short arc), and
`for_active` (live / complete / fading / idle / live
supersedes fade). **Not in this round:** per-tab glow state
(the fade is shell-level for the active tab only), and the
mockup's Replay/speed/Compare controls (mock-only).

**On-box fixes round 2 — done 2026-11-30, verified in the
sandbox, NOT yet pushed:** Joel pulled head `ac0f4595` and
reported the Google wordmark painting twice, the glow still
not working right, Facebook still wrong, and the rounded
see-through window corners still there.

- **Google double logo — PROVEN + FIXED.** The mirror's
homepage has one `<img id="hplogo">`, but the search buttons
carry `background: url(images/nav_logo229.png) 0 -261px
repeat-x` — a sprite whose button strip sits at y=261. The
`"background"` shorthand handler in `pluto-layout` extracted
only the URL and silently dropped the position and repeat, so
both buttons tiled the sprite from (0,0) — the wordmark —
instead of the y=261 strip. New
`parse_background_shorthand_rest` parses the shorthand's
rest (position, `/` size, repeat, order-independent, with
shorthand reset semantics); the paint side
(`background_tiles`) was already correct. Probe-verified on
the mirror: sprite tiles now sit at y=102 (= button y 363
minus 261), clipped to the button boxes. The footer's
`© 2026 - Privacy - Terms` spacing is the page's own text,
not a Pluto bug. Test:
`background_shorthand_keeps_position_and_repeat`.
- **Glow never traced a load in broker mode — PROVEN +
FIXED.** The glow wiring (progress → arc, fade on commit /
crash / failure) is correct, but `FetchSource::Broker`
fetched the whole response first and reported progress once
at 100% — on-box Pluto runs broker mode, so progress jumped
`None` → ~100% in one event and the glow could only ever
flash after the load. `BrokerHandle::fetch` is now
`fetch_with_progress`, reporting `(0, total)` on headers
and per chunk, mirroring `ResourceLoader`. Test:
`broker_handle_fetch_with_progress_reports_per_chunk`.
**Correction (video, 2026-11-30): the broker fix was NOT
the reason the glow never painted.** Joel's 48 s video
shows google.com mid-load with the status bar reading
"Loading… 87324 / 29624 bytes" — progress WAS reaching
the shell (status bar and glow read the same
`tab.progress`) — and still no glow. The real paint
blocker: an iced `Frame` clips everything outside its own
rectangle, and the ring is drawn 3px outside a frame
exactly the canvas's size, so the whole ring, halo, and
comet dot were clipped away. `draw` now builds the frame
with `Frame::with_bounds` and the clip expanded by
`GLOW_CLIP_MARGIN` (8px) on every side. Test:
`glow_frame_bounds_expands_past_the_ring`. The video also
shows received bytes exceeding the total (87324 / 29624 —
the aggregate counts chunked resources' bytes with no
total to match); `load_fraction` already clamps that to
1.0, so it was never the paint bug.
- **Address-bar hover + focus (Joel, 2026-11-30):** hover
goes darker grey → light grey; blue is load-only, so
focus is neutral too. The theme default failed both: on
hover it kept the idle background and only turned the
border accent blue; on focus it drew a 2px accent border
with a 2px offset ring (the cyan outline in the video
while typing). `small_text_input_style` now overrides
both states: the theme's own hover surface
(`component.hover`) for the background, the neutral
divider for the border, and no offset ring on focus.
Test: `address_bar_hover_lightens_and_focus_is_neutral`.
- **Inter-inline whitespace — PROVEN + FIXED.** The video
shows "Explore the thingsyou love." and footer links
running together with no spaces. Cause: `process_text`
drops whitespace-only nodes entirely under
`white-space: normal`, so the space between two inline
elements (separate spans, separate `<a>` links) vanished.
Both inline collectors now re-add the single space
mid-run (leading whitespace and whitespace between blocks
still drop). Test:
`inter_inline_whitespace_is_one_space_not_nothing`.
- **Rounded see-through corners — PROVEN + FIXED (CSD path);
on-box cause now identified as KWin's frame.** The
init-time `sharp_corners = true` never survived the first
resize: the pinned libcosmic's `WindowMaximized` arm
(`cosmic.rs`, `#[cfg(not(wayland_platform))]`) sets
`sharp_corners = maximized` on every X11 resize — the
`WindowResize` arm returns an `is_maximized` task, so a
floating window is re-rounded at startup. (The 2026-11-29
comment claiming the arm was compiled out on X11 had it
backwards.) `WindowResized` now re-asserts the flag
immediately and again via a 100 ms delayed
`SharpCornersReassert` task, landing after libcosmic's
round-trip. Tests: `init_sets_sharp_window_corners`,
`resize_reasserts_sharp_window_corners`. **But the video
(2026-11-30) logs "[pluto] window decorations:
server-side (window manager)" — KWin draws the frame, not
libcosmic CSD — and every window in the recording (Dolphin,
Konsole, Firefox) has the same slightly rounded
see-through corners. `sharp_corners` only shapes
libcosmic's CSD outer container; under SSD it cannot
square KWin's frame corners. The re-assert fix is correct
for the CSD path (and for `--csd`) and keeps the app's
inner container square, but it is unlikely to change what
Joel sees on his box: the on-box check is to compare
Pluto's corners with any other window — if they match,
they are KWin's, not Pluto's.**
- **Facebook re-probe — button still broken, black squares
NOT in the page.** Three runs of the Round 0 mirror agree
exactly: email 495,127 186x38, password 495,203 76x38
(the placeholder fix holds — the field went from a 4px
sliver to placeholder width), the "Log in" span 0x0, no
`<img>` tags, and no dark item anywhere in the display
list — same for google.com (no dark FillRect). The black
squares at the page's left edge are therefore NOT page
content; by position they sit in the shell's left tab-rail
column (tab chips / "+" chip), but the chip styles use
theme colors with a letter fallback and no code defect was
found there — the cause stays unproven and needs an on-box
pixel check. The button's ancestors could not be walked in
the probe (`parentElement` is unimplemented in Pluto's DOM
bindings; `getComputedStyle` exposes none of the background
properties), so the narrow-button cause is still unproven.
Geometry differs from the previous round's probe (email was
692,217 there) — the page's layout depends on load timing,
which is itself the finding. **Video correction
(2026-11-30, 48 s Pluto recording): the password field is
NOT full-width on-box — it is placeholder-width (~76px)
next to the 186px email field, and the "Log in" button is
still ~36px and cramped. The email field only looks
full-width because its placeholder ("Email or mobile
number") is long; the controls size to content instead of
stretching to the card. That stretch failure is the open
item, narrowed to the 36-wide intermediate div choking
the label/button chain (likely a flex `align-items:center`
ancestor making children shrink-to-fit) — still unproven.
The video also proves the headline words stack and
collide vertically, the hero images are still missing
(left column empty white), and the first paint is
unstyled (plain text dump) before the late sheet lands.**

### Milestone 10: Security Hardening, Extensions & Browser Polish

Goal: prepare Pluto for daily-driver usage with strict web security,
privacy controls, and extensibility.

- **Web security model**: Same-Origin Policy (SOP), CORS preflight checks,
  Content Security Policy (CSP) headers, HTTPS-Only mode, OS-level
  process sandboxing (seccomp on Linux). CSP + the native content
  blocker are deferred from Stage 5 to M10 (gate order when they
  land: HSTS → blocker → CSP → CORS → cache → network).
- **Post-M5 (Stage 5 #16, feature-gated, only after measurement)**:
  HTTP/3, DNS-over-HTTPS, TLS 0-RTT — do not build before then.
- **Browser features**: persistent bookmarks, substring history search
  (URLs + titles, Record 139; full-text over page content is a Vault
  concern, not browser history), download manager (pluto-net streaming
  to disk), find-in-page (Ctrl+F, Record 140: renderer text search +
  match rects, dim-yellow matches / orange current, count "N of M",
  next/previous, Match case / Whole word; matches spanning block
  boundaries are not found), zoom scaling (Record 141, M10 Rec 7:
  per-tab page zoom, Chrome levels 25%–500%, Ctrl+= / Ctrl+- /
  Ctrl+0, hamburger menu entries, persisted per origin, composes
  with find-in-page highlights and frozen tabs), Firefox-style tab
  strip (Record 142: tabs shrink 176 px → 76 px minimum, then
  scroll with "‹"/"›" arrows and no scrollbar ever; titles fade
  at the right edge instead of hard-clipping; hover shows a
  preview popup with title + URL + a labelled thumbnail
  placeholder, no page capture exists), reverse scrolling
  (Record 143, inserted after the tab round at Joel's
  request — not part of the M10 research order: a "Reverse
  scrolling" checkbox in about:settings, persisted in
  preferences.json, default off; when on, the shell negates
  the wheel dy before the worker sees it, so pages, nested
  containers, and wheel chaining reverse together;
  horizontal scrolling and zoom unaffected; touchpad
  two-finger scroll shares the same path), spatial canvas
  (Record 144, M10 Rec 8, first slice: the mode switch
  only — hamburger "Canvas" entry (✓ while open), `canvas
  open` / `canvas close` terminal commands, Escape to leave,
  the header tab strip hides while the canvas is open, and
  an empty canvas state; nodes, drag, and groups land in
  later rounds; no thumbnails — no render-to-texture path
  exists yet), parallel parser-blocking scripts (Record 147,
  perf Fix 1, inserted at Joel's request — not part of the
  M10 research order: a parser-blocking script fetch is
  bounded by a 2 s grace (`SCRIPT_FETCH_GRACE`) instead of
  the scheduler's 20 s, so a stalled script is skipped and
  the parse resumes; async/defer scripts never stall the
  feed on their fetch and are drained at the end of the
  parse; module import graphs are fetched one depth level at
  a time concurrently (`join_all` per level). Execution order
  is unchanged — parallel fetch, ordered execution; a module
  entry whose preload fetch landed first still gets its
  import graph walked), HTTPS-only off by default (Record 149,
  inserted at Joel's request — not part of the M10 research
  order: Joel, 2026-12-10, "pluto shouldnt be https only",
  reversing the M5 default-on. Every `http://` navigation and
  subresource loads over plain HTTP — no rewrite, no
  interstitial, no block; HSTS still upgrades its own hosts,
  a site signal, not this preference. The mode can be turned
  back on from an "HTTPS-only" checkbox in about:settings,
  persisted in `https-only.json`, taking effect on the next
  navigation with no restart; the per-site exception store
  stays as the escape hatch when the mode is on), streaming
  document load (Record 150, inserted at Joel's request — not
  part of the M10 research order: the blank-white hangs
  (good.com, "Loading... 174313 bytes"). The document fetch is
  an event stream (`FetchSource::fetch_stream`) instead of a
  whole-body buffer: chunks feed the parser as they arrive, the
  render/download decision runs on the first 1445 bytes, the
  preload scan runs once over the first 64 KiB, and a snapshot
  of the document-so-far commits for first paint when `<body>`
  is created (`LoadOutcome::Partial` — layout + paint only, no
  history / DidCommit / favicon). A stalled body finishes with
  the bytes that arrived (10 s idle), and a fetch that never
  answers — including one queued behind the per-origin cap of 6,
  where the net layer's 30 s total never starts — fails visibly
  at 30 s from the request (`DOCUMENT_REQUEST_TIMEOUT`)), and
  the display-list flood fix (Record 151, inserted at Joel's
  request — not part of the M10 research order: the whole-
  computer crawl (Joel's /tmp/pluto.log, 2026-12-10: 17,148
  display-list lines, nearly half the log; one 60,290-byte list
  submitted 8,133 times while the active epoch stayed stuck at
  46, and on his terminal 150,092-byte lists with the active
  epoch stuck at 11921 — closing tabs never restored
  performance, only exiting Pluto did). Root cause: the worker
  re-submitted its cached display list on every tick whenever
  an animated image advanced or the caret blinked, with no
  dedup and no visibility check, and the shell never told a
  background tab it was hidden — `SetVisible` carried only
  window visibility. Worse, every re-submit decoded fresh
  postcard bytes into a fresh allocation, so the paint
  renderer's pointer-identity clean skip never fired and each
  re-submit forced a full vertex rebuild + texture re-upload.
  The fix: (1) the tick's periodic re-submits — a GIF frame
  advance, a caret blink — go through `submit_if_changed()`,
  which skips a list identical to the last submitted one for
  the same nav epoch (an `Arc::ptr_eq` fast path plus a
  postcard-bytes hash backstop), and the epoch advances only
  on a real send; layout, re-collect, scroll, and commit
  submits go through `submit()` unconditionally, because they
  are the acknowledgement that real work finished — a plain
  click that changes nothing still re-submits, and the shell
  learns the worker processed it from the submit itself — and
  they are bounded by real work, not by the tick, so they
  cannot flood. (Deduping inside `submit()` was tried first
  and hung `worker_plain_click_on_text_leaves_no_selection`:
  the click's re-submit was skipped as identical and the test
  waited forever for a list that never came.) (2) per-tab
  visibility
  (`BrowserToRenderer::SetTabVisible`, sent by the shell on
  tab switch / new tab / close / `RendererReady`) gates the
  tick's relayout, GIF advance, caret blink, and CSS/WAAPI
  animation — a hidden tab sends nothing, and a frozen
  `next_due` resumes the animation at once when shown again;
  (3) `ResourceReady` still streams every fresh GIF frame and
  the shell marks a re-delivered texture `video_dirty`, so
  the next `prepare` re-uploads just that texture — the GIF
  keeps animating without a new display list. The stuck epoch
  was never a stuck present: `view()` only ever draws the
  active tab, so background tabs' pending lists never
  activate; the fix is stopping their pointless submits, not
  activating them. One accepted corner: a focused input plus
  an animating GIF on the active tab still submits at GIF
  rate, because the GIF path submits the caret-free base whose
  bytes differ from the last caret version — no worse than
  today), and the CI-red extension fixture fix (Record 152:
  CI runs #118–#120 were red on exactly one test,
  `ext_load_popup_click_round_trip`, while it passed in every
  local gate. Cause: the test loaded the Tab Counter fixture
  directory directly, and the manifest's entry
  `extension.wasm` only existed locally, left behind by
  `scripts/build-sample-ext.sh` — the snapshot push route is
  text-only, so a fresh checkout (CI) has only the committed
  `extension.wasm.b64` and the manifest check failed on the
  missing entry file. The pluto-ext host tests already
  decoded the `.b64` into a temp dir at load time (Record
  148); the browser round-trip test never got the same
  treatment. Now it materializes the fixture in a temp dir
  the same way, and `build-sample-ext.sh` emits the `.b64`
  itself (76-column) after building and signing, so the
  committed fixture cannot go stale on rebuild. Same record,
  second CI-red test: `record151_hidden_tab_sends_no_display_lists`
  failed on CI run #121 while passing locally. No bug in the
  hide path — the test slept a fixed 300 ms after
  `SetTabVisible{false}` and assumed the hide had landed;
  the message has no acknowledgement, so on a slower machine
  pre-hide frames arrived inside the counting window. The
  test is now event-driven: wait for the GIF frames
  themselves while visible, drain until the stream has been
  quiet for 500 ms after hiding (a tab that keeps sending
  never goes quiet and fails with its counts), then assert
  1.2 s of nothing, and resume within a 15 s deadline), and
  layout coalescing (Record 153, perf Fix 2: the 2026-12-10
  log showed 88–95% of frames over the 16.67 ms budget with
  layout p50 103–152 ms and FullLayout 100% — every dirty
  tick paid a cold build. Three mechanisms: (1) resource-
  triggered relayouts (decoded images, media metadata, landed
  fonts, late stylesheets) coalesce to at most one per 64 ms
  window via `LayoutCoalescer` — the first after idle is
  immediate, urgent dirty (JS mutation, animation, input)
  never waits and flushes pending resources with it, and a
  deferred batch keeps its dirty flags so nothing is lost;
  (2) a late stylesheet no longer lays out immediately in
  full per sheet (up to 16 cold builds after one commit) —
  it marks the batch pending and the tick rebuilds once for
  the whole batch (a sheet change marks no DOM nodes dirty,
  so that one rebuild is still full); (3) the incremental==
  cold tripwire, which built a second full cold tree on
  every incremental pass in debug builds — what Joel runs
  on-box — now runs only in pluto-layout's tests, or in a
  debug binary with `PLUTO_LAYOUT_TRIPWIRE=1`), and the
  unstyled-page fix (Record 154: github.com painted as a plain
  unstyled list on-box because a stylesheet that FAILED during
  the load was dropped silently and never retried — only a
  timed-out sheet got the late path, the late path silently
  capped at 16 URLs, and a late failure logged no reason. Now
  a failed sheet — network error, HTTP error status (an error
  body is not CSS; it used to be cached as sheet text), or a
  failed `@import` target — joins the pending list exactly
  like a timed-out one and is re-fetched once after commit,
  after a 1 s backoff so the retry does not meet the same
  transient failure; the cap is 128 and anything past it is
  named in the log as not retried; a sheet that fails its
  retry too is logged with its URL, the reason, and that the
  page remains unstyled for it, and leaves the pending list.
  Late sheets still batch into one coalesced relayout,
  Record 153), and the missing-Web-APIs round (Record 155:
  Joel's 2026-12-10 log named `getRandomValues`,
  `devicePixelRatio`, and `createHTMLDocument` missing, with
  scripts failing downstream. `crypto.getRandomValues` fills
  integer typed arrays from the OS RNG (`/dev/urandom`, fresh
  per call) with the WebCrypto validation — `TypeMismatchError`
  for float/DataView/plain arguments, `QuotaExceededError`
  past 65,536 bytes — and `crypto.randomUUID` formats the same
  entropy as a v4 UUID; there is no `crypto.subtle` yet, absent
  rather than faked. `window.devicePixelRatio` reads a shared
  cell the worker writes with the page-zoom factor (the shell's
  HiDPI scale factor never reaches the worker yet), so it is
  1.0 at 100% zoom and tracks zoom. `document.implementation`
  (per-document identity) gains `createHTMLDocument(title?)`:
  a real detached document tree in the same arena — its own
  html/head/body/title, scoped `documentElement`/`body`/`head`/
  `title`/`getElementById`, usable as a scratch tree, never
  laid out — plus legacy `hasFeature`; `createDocument` /
  `createDocumentType` (XML) are not built yet.
  `Node.ownerDocument` landed with it (it read `undefined`).
  The rest of the log sweep verified already present:
  `location.protocol`, `String/Array.prototype.includes`).
  And Web Components, first slice (Record 156: the log's
  `customElements is not defined` ×7, the single most-hit
  missing API. `customElements.define` / `get` /
  `whenDefined` / `upgrade` / `getName` with spec name
  validation (hyphen required, reserved names rejected,
  `SyntaxError`; duplicate name or constructor
  `NotSupportedError`), one registry per realm. Defining
  upgrades the elements already in the document;
  `document.createElement`, direct construction
  (`new MyEl()`), clones, and `innerHTML` insertion upgrade
  at creation/insertion; parser-inserted elements (defined in
  a head script, inserted host-side afterwards) are caught by
  a sweep the tab loop runs around script/host tasks once any
  definition exists. `HTMLElement` became construction-aware:
  `super()` returns the pending element during upgrade, or
  creates it for direct construction; every other call is
  still `Illegal constructor`. Lifecycle reactions
  (`connectedCallback`, `disconnectedCallback`,
  `attributeChangedCallback` for `observedAttributes`) are
  queued and flushed at the end of the initiating operation,
  never re-entrant mid-mutation; a move within the document
  fires disconnected then connected; a throwing constructor
  or callback is reported, never fatal, and a failed upgrade
  is not retried. The registry is a JS shim (definitions hold
  page constructors; Rust stores no JS values and hooks in
  only after the first `define()`, so pages without custom
  elements pay one bool check per mutation). Explicitly not
  built, absent rather than faked: Shadow DOM
  (`attachShadow` does not exist), `<template>` content
  semantics beyond what exists, form-associated custom
  elements, customized built-in elements (`{ extends }`
  throws `NotSupportedError`), `ElementInternals`).
  And async scripts execute on arrival (Record 157: Joel's
  github.com load sat for minutes at "Loading... 539933
  bytes", unstyled, under a wall of "async script still
  missing at end of parse; skipping". Record 147 parked
  async/defer fetches so they never stall the parse, but the
  end-of-parse drain then looped over the parked scripts
  serially, one 2 s grace each, and dropped any async script
  whose bytes had not landed — forever, even when the fetch
  completed a second later. Dozens of GitHub chunks queue
  behind the per-origin cap of 6, so most were still in
  flight at end of parse: minutes of serial graces holding
  the load state, then every script dropped. Now the drain
  settles parked downloads concurrently (deduping onto the
  detached fetches started during the parse, cap still
  bounding real parallelism): `defer` scripts are awaited in
  full and keep document order before `DOMContentLoaded`;
  `async` scripts share one concurrent grace window, landed
  ones execute in arrival order before commit, and ones
  still in flight ride the document as
  `Document::pending_async_scripts` — the tab thread fetches
  each after commit (module entries get their import graph
  walked first) and executes it on arrival through the same
  queued-script path as the load (scriptlets, CSP gate,
  realm recovery), in arrival order. Loading settles at
  document + defer + `DOMContentLoaded`: commit clears the
  "Loading… N bytes" status without waiting for async
  chunks, and late execution never re-enters the load state.
  A fetch that genuinely fails (network error, HTTP error
  status) is logged with its reason and settled, never
  "skipping" as if normal and never retried late. A new
  navigation cancels the old page's late fetches. Stated
  limits: the window `load` event still fires at parse
  completion without waiting for in-flight async scripts
  (the pre-existing v1 model), and an async module whose
  entry landed in the window still walks its import graph
  before commit). And the chrome UI bug round (Record 158:
  Joel's 2026-12-10/11 screenshots, five still-broken chrome
  bugs. (1) Glow bar: the ring outline is recomputed from
  the canvas's current bounds on every draw
  (`address_glow::glow_outline`), a window resize ends any
  running post-load fade instead of leaving its
  old-geometry outline detached across the new bar, and
  load progress that stops moving for 10 s without a commit
  clearing it settles itself into the normal flash + fade
  instead of freezing the arc mid-animation (rocket.com).
  (2) Page scrollbar: there was none at all — a canvas
  overlay now rides the viewport's right (and bottom, when
  the page scrolls sideways) edge, accent `#3E88FF` thumb
  on a translucent base track, drawn exactly when the
  compositor's maximum scroll says the page can scroll
  that way, capturing no input. (3) Ghost tabs: each tab
  chip carries a stable widget id keyed by the tab's own
  id (position-based reconciliation shifted later chips
  into the closed chip's widget state), and closing a tab
  clamps the strip scroll to the new content end at once
  (`tab_strip_max_scroll`) instead of leaving it scrolled
  into the closed chip's space. (4) Plus icon: the "+"
  was a text glyph in a text button and rendered dark
  instead of Joel's white; it is now a bundled SVG in an
  icon button, white idle / accent on hover through the
  style's `icon_color`, like the nav icons. (5) Tab title
  fade: the fade's end colour is computed at draw time
  from the widget tree's theme — the same context the chip
  style closure receives — instead of the global active
  theme read at view-build time, whose container differed
  from the header bar's, so one tab faded and the rest
  hard-clipped; every tab now fades to its own chip
  colour. Tab thumbnails and favicons are explicitly not
  in this record). And tab favicons + thumbnails (Record
  159: Joel's tabs all showed Pluto's icon and read
  "https://", and the hover preview always said "Thumbnail
  not captured". Favicons: the preload scanner discovers
  `<link rel=icon>` during the parse and reports it as an
  ordinary image, so by commit the icon was already Ready
  (or Broken, or in flight) in the store — the commit-time
  `request()` then returned false and emitted nothing,
  while per-origin attempted/missing sets made every later
  visit a no-op too, so no `FaviconChanged` ever fired for
  a site with a link icon. Now every commit adopts a Ready
  icon (`ResourceReady` re-sent, then `FaviconChanged`),
  adopts an in-flight one by name so its outcome reports,
  and retries a Broken/absent one — a failure retries on
  the next navigation/reload, never a session blacklist
  (the sets are deleted). Tab label: before the page title
  arrives the chip shows the host (`slow.com`,
  `pastebin.com`), never the full URL clipping to
  "https://". Thumbnails: the hover preview shows a real
  capture — the viewport renders the active tab's display
  list offscreen at 256x144 in `Primitive::prepare` (its
  own `PaintRenderer`, async map readback into a per-tab
  slot, no frame block), requested at `DidCommit` (waiting
  for a list other than the old page's), refreshed when
  the list changes at most every 2 s, cleared on
  navigation. A background tab captures when next shown;
  a tab that never painted keeps the honest "Thumbnail
  not captured" placeholder).
  And Shadow DOM, first slice (Record 160: Joel ordered the
  missing platform APIs worked; Shadow DOM first because it
  follows Record 156's Web Components. `Element.attachShadow`
  returns a `ShadowRoot` (DocumentFragment subclass) for open
  and closed modes, with `host`/`mode`/`innerHTML`,
  `appendChild`, `querySelector(All)`, and `getElementById`
  scoped to the shadow tree; `element.shadowRoot` is non-null
  only for open. A second attach, or an invalid host element,
  throws `NotSupportedError`; a missing/invalid mode throws
  `TypeError`; custom elements attach in their constructor
  during upgrade. The shadow root is a detached fragment in
  the same DOM arena with host/root side maps, so document and
  host queries, `innerHTML`, and `textContent` stay light-DOM
  only and shadow internals do not leak into document indexes.
  Rendering builds the composed tree: shadow content paints in
  place of light children, default and named `<slot>`s project
  assigned light children (first slot of a name wins), fallback
  content shows when nothing is assigned, unassigned light
  children do not render, and `slotchange` fires (bubbling,
  non-composed) when assignments change. `HTMLSlotElement`
  exposes `name`, `assignedNodes`, and `assignedElements`;
  nodes expose `assignedSlot`. Style encapsulation is scoped
  per tree: page styles do not reach shadow internals, shadow
  `<style>` rules do not leak out, inherited properties and
  custom properties cross from the host, and `:host` /
  `:host(<compound>)` style the host from inside (outer author
  and inline normal declarations win over normal `:host`;
  `:host !important` beats outer normal; outer `!important`
  still wins). Events propagate over the flattened tree:
  composed events cross the shadow boundary, non-composed
  events stop at the shadow root, listeners outside see the
  host as `target`, nested shadow listeners see the inner host,
  and `composedPath()` is available during dispatch;
  `document.activeElement` and `elementFromPoint` retarget to
  the host, while `ShadowRoot.activeElement` /
  `elementFromPoint` stay inside that tree. Custom elements
  inside shadow trees upgrade and connect/disconnect with the
  host. Explicitly not built, absent rather than faked:
  declarative shadow DOM (`<template shadowrootmode>`),
  form-associated custom elements, `ElementInternals`,
  `::slotted()`, `::part`, `:host-context()`,
  `adoptedStyleSheets`, and manual slot assignment
  (`slotAssignment: "manual"` throws `NotSupportedError`,
  `slot.assign()` is absent); `delegatesFocus` is accepted and
  ignored. Stated limits: shadow `<link rel=stylesheet>` is
  not fetched (only shadow `<style>` text applies), shadow
  image/background resource discovery may be incomplete,
  incremental layout forces a full rebuild when shadow roots
  exist and anything is dirty, closed-shadow internals are
  exposed through `composedPath()` during dispatch, assigned
  text inheritance is approximated through the slot/style
  parent, and a custom element inside a shadow tree defined
  after insertion may upgrade on the tab sweep rather than
  synchronously inside `define()`).
  And the embed split (Record 161: Joel — split the GUI from
  Pluto, be able to embed. New crate `pluto-embed`, no
  libcosmic/iced dependency, is the host-facing boundary:
  `EmbedView` (navigate with `NavigateOptions`, resize,
  pointer/wheel/key input, set scroll, visibility, focus,
  dark theme, shutdown — all fire-and-forget), `EmbedEvent`
  (frame ready, navigation committed, load progress/failure,
  title, favicon, resource ready, viewport scroll ask,
  window-open ask, crashed; translated from worker IPC by
  `EmbedEvent::from_renderer`, shell-only traffic —
  downloads, DevTools, broker asks — translates to `None`),
  `Frame` (display list + resource table + epoch) and
  `EmbedRenderer` (draws a frame into a host-provided wgpu
  texture view; never more than 2 bind groups), the
  `Compositor` holder (moved here from the shell; tabs and
  hosts hold one each), `scrollbar` geometry/drag/style, and
  `address_display`. The shell is one consumer: each tab's
  page view is driven through `embed_host::RendererView`
  (navigation, ready-sync resize/focus/theme, per-tab
  visibility, input forwarding, scrollbar scroll), and
  `headless::HeadlessTab` implements `EmbedView` with an
  `next_embed_event` stream — the non-shell host proof
  navigates a local page and renders its red background
  through only this surface. What remains shell-side,
  stated plainly: spawning the engine. The renderer worker
  (in-process or sandboxed child), the network broker, and
  the profile still live in `pluto-browser`, so a host app
  links `pluto-browser` for the `HeadlessTab` factory while
  writing its view code against `pluto-embed`; extracting
  the worker itself is a later record. Two named small
  fixes ride along: a new tab's address bar is empty
  (`about:blank` internal, never displayed — Joel's order),
  and the Record 158 page scrollbar is draggable (thumb
  drag, track click page-jumps one viewport and anchors a
  drag) and restyled to match libcosmic's scrollable —
  10 px rail flush to the edge, rail background the theme's
  `small_widget` at 0.7 alpha, scroller palette `neutral_6`
  (dark) / `neutral_5` (light) at 0.7, `radius_s` corners,
  hover/dragged identical to active because libcosmic's
  are. Dragging moves the shell compositor and mirrors into
  the worker via the new `SetViewportScroll` command (IPC
  protocol 28 -> 29, appended last) so fixed/sticky layout
  and `window.scrollY` agree; the worker clamps and never
  echoes. The viewport is a custom wgpu canvas, so iced's
  `scrollable` widget itself still cannot wrap it — this is
  Pluto's overlay, styled to match).
  And the worker extraction (Record 162: Joel — "pull out
  the worker first", jumping ahead of crypto.subtle. The
  engine spawn Record 161 left shell-side is out: new crate
  `pluto-engine` holds the renderer worker (`renderer::run_tab`
  plus the in-process `run_worker` and the transport worker),
  the sandboxed per-tab renderer process
  (`renderer_process`, `--renderer` child dispatch via
  `run_renderer_child_if_requested`), the network broker,
  the profile (bookmarks, history, cookies, security,
  storage, permissions, zoom, frozen tabs, downloads core),
  page loading, the JS host, images, and the headless
  factory (`headless::HeadlessTab`, still implementing
  `pluto_embed::EmbedView`). Worker events are
  `pluto_engine::EngineMessage` over a futures-channel mpsc
  — the same channel type iced re-exported, now named
  directly so no toolkit rides along; IPC protocol is
  unchanged (29). `pluto-browser` is a pure consumer:
  window, tabs, address bar, menus, downloads/DevTools UI,
  the CLI socket, extension popups, and a thin iced
  subscription wrapping `run_tab` and mapping
  `EngineMessage` onto the shell `Message`. Its dependency
  list shrank accordingly (no more pluto-css/layout/js,
  tokio-tungstenite, libc, ring, rayon, url, http in the
  shell). A host app now depends on `pluto-embed` +
  `pluto-engine` + wgpu only — `cargo tree -p pluto-engine`
  shows no `pluto-browser`, no libcosmic, no iced
  (cosmic-text remains: font shaping, not the toolkit) —
  and the Record 161 non-shell host proof now runs inside
  `pluto-engine`'s own test suite, linking no shell code.
  `pluto-wpt` likewise drives `pluto-engine` directly. One
  host obligation: the renderer child is the host binary
  re-executed with `--renderer <fd>`, so `main` calls
  `run_renderer_child_if_requested` first and exits with
  its code when present; hosts using only the in-process
  `HeadlessTab` may skip it, at the cost of the sandbox).
  And the README standings update (Record 163, docs only,
  no version bump: Joel — update the GitHub README to
  reflect current standings. The README had frozen at M8:
  it still described window-manager frames with `--csd` /
  `--ssd`, a progress bar, example.com on startup, "no
  media yet", and milestones ending at M8. Rewritten
  against the tree at Record 162 / v0.10.30: crate map
  including `pluto-embed` / `pluto-engine`, an embedding
  section with the real `EmbedView` surface and the
  `run_renderer_child_if_requested` obligation, honest
  built/missing lists, gate + WPT instructions, suite
  count 2044 verified from the Record 162 gate log).
  And crypto.subtle, first slice (Record 164: resuming
  Joel's API queue after Shadow DOM 160, the embed split
  161, the worker extraction 162, and the README update
  163. `crypto.subtle` was absent, not faked, since Record
  155's `getRandomValues`/`randomUUID`; sites checking for
  it saw `undefined`. Now real, in
  `crates/pluto-js/src/bindings/subtle.rs`: `digest`
  (SHA-1/256/384/512), `generateKey`/`importKey`/
  `exportKey` for AES-GCM, AES-CBC (128/192/256) and HMAC
  (SHA-256/384/512) plus raw HKDF/PBKDF2 base keys, in
  `raw` and `jwk` formats (`spki`/`pkcs8` are asymmetric
  formats and reject `NotSupportedError` for symmetric
  keys, per spec); `encrypt`/`decrypt` for AES-GCM (`iv`,
  `additionalData`, `tagLength` 32–128) and AES-CBC
  (PKCS#7); HMAC `sign`/`verify`; HKDF and PBKDF2
  `deriveBits`/`deriveKey`. RustCrypto throughout (`sha1`,
  `sha2`, `aes`, `aes-gcm`, `cbc`, `hmac`, `hkdf`,
  `pbkdf2`) rather than `ring`, which has no AES-CBC and
  no general SHA-1 — both WebCrypto-required; no
  hand-rolled primitives, key material from the OS RNG.
  The JS shim does WebIDL-shaped normalisation and owns
  the `CryptoKey` objects; each maps through a `WeakMap`
  to an integer id in the Rust-side key store, so Rust
  holds ids and key bytes only, and every operation
  re-validates usages and algorithm match Rust-side.
  `CryptoKey` exposes `type`/`extractable`/`algorithm`/
  `usages`; wrong-usage use rejects `InvalidAccessError`,
  non-extractable export rejects, unknown algorithms
  reject `NotSupportedError`, and all methods are `async`
  so validation failures reject rather than throw. Proven
  against published vectors: SHA-1/SHA-256 of "abc", the
  NIST AES-GCM zero vector, SP 800-38A AES-CBC, RFC 4231
  HMAC, RFC 5869 HKDF, and the PBKDF2-HMAC-SHA-256
  vector; tampered GCM ciphertext rejects. Not built,
  rejecting rather than faked: RSA/ECDSA/ECDH/Ed25519/
  X25519, `wrapKey`/`unwrapKey`, AES-CTR/AES-KW, SHA-3.
  Stated limits: AES-GCM IVs must be 12 bytes (the
  `aes-gcm` crate's nonce size; browsers accept arbitrary
  lengths), and there is no secure-context gating —
  Pluto has none anywhere yet (`getRandomValues` is
  ungated, `isSecureContext` does not exist), so `subtle`
  matches; both move together when secure contexts
  land).
  And dedicated Web Workers, first slice (Record 165:
  next in Joel's API queue after crypto.subtle 164;
  service workers, IndexedDB, WebGL, then no-JS mode
  follow. `new Worker(url, {type, name})` is real, in
  `crates/pluto-js/src/bindings/worker.rs`: classic and
  module workers, script fetched through the existing
  fetch backend / broker path as a same-origin fetch
  (cross-origin script URLs throw `SecurityError`
  synchronously, per spec; `blob:` and `data:` workers
  carry inline source under the creator origin). A worker
  is a thread inside the renderer process — the sandbox /
  process model is unchanged, workers inherit the tab
  renderer's sandbox — running its own QuickJS realm
  (`TabRealm`) fully isolated from the tab realm: no JS
  value crosses in either direction, messages cross as a
  plain-Rust `CloneValue` over mpsc channels, and the
  `Worker` object holds only its integer id, like every
  other binding. Messaging both ways
  (`postMessage`/`onmessage`/`addEventListener('message')`,
  `MessageEvent` with data/origin/source) with structured
  clone for primitives, plain objects, arrays, `Date`,
  `RegExp`, `Map`/`Set`, `ArrayBuffer`, typed arrays,
  `DataView`, `BigInt`, and `Error`; `ArrayBuffer`
  transferables detach the sender's buffer. Messages
  posted before the worker sets a handler queue until it
  does. `DedicatedWorkerGlobalScope`: `self`, `name`,
  `location`, `navigator` (real userAgent), `console`,
  timers, `queueMicrotask`, `performance.now`, `atob`/
  `btoa`, `close()`, classic `importScripts` (same-origin,
  through the backend), a minimal broker-backed `fetch`
  (status/ok/headers.get/text/json/arrayBuffer), and the
  reused `Event`/`Blob`/`URL`/`structuredClone`/`crypto`
  (incl. `subtle`) installs; `document`/`window` are
  `undefined`, as in a browser. Lifecycle: `terminate()`,
  tab navigation, and tab close all set an atomic flag
  the realm's interrupt handler checks on every VM tick
  (the flag rides `RealmConfig`), so even a worker in
  `while (true) {}` aborts promptly and its thread exits
  without the tab ever joining it; a merely long worker
  task is bounded by the realm's 5 s script budget, then
  interrupted with an `error` event and the worker stays
  alive. Script load failures (HTTP status, network),
  top-level throws, handler/timer throws, and unhandled
  rejections all surface as `error` events on the
  `Worker` object. Worker fetch/import request ids live
  in a high-bit namespace so they cannot collide with
  tab fetch ids in the backend's token map. Proven by
  eight binding tests (round-trip object + transferred
  ArrayBuffer, queued message + scope globals, module
  worker with import graph, cross-origin block + blob/
  data workers, error events + recovery, terminate of a
  busy loop with the tab responsive, fetch +
  importScripts + `close()`, navigation teardown) and an
  engine test over real HTTP (page spawns worker,
  computed reply titles the page). Not built, absent
  rather than faked: nested workers (`Worker` is
  `undefined` inside a worker), `SharedWorker`, service
  workers (a later record), `MessageChannel`/
  `MessagePort`, transferables other than `ArrayBuffer`,
  cyclic structured clone (throws `DataCloneError`;
  shared references duplicate), `worker-src` CSP
  enforcement (the script fetch is a same-origin fetch),
  full `Response` in worker `fetch`, and
  `TextEncoder`/`TextDecoder` (absent page-side too)).
  And service workers, first slice (Record 166: next in
  Joel's API queue after dedicated workers 165; IndexedDB,
  WebGL, then no-JS mode follow. `navigator.serviceWorker`
  is real, in
  `crates/pluto-js/src/bindings/service_worker.rs` with the
  profile persistence in
  `crates/pluto-engine/src/service_worker.rs`:
  `register(scriptURL, {scope})` resolves a
  `ServiceWorkerRegistration` (installing/waiting/active,
  scope, `update()`, `unregister()`, `updatefound`), plus
  `getRegistration(s)`, `ready`, `controller`,
  `controllerchange`, worker `statechange`, and client
  `postMessage` both ways. Same-origin script only
  (cross-origin rejects `SecurityError`); default scope is
  the script's directory, a broader scope needs a
  same-origin `Service-Worker-Allowed` header. Lifecycle is
  the spec shape: install `waitUntil`, activate,
  `skipWaiting()`, `clients.claim()`; update checks run on
  navigation and on `register`/`update()` with a byte
  compare (the script fetch sends `Cache-Control: no-cache`
  so the compare never runs against a stale HTTP-cache
  copy), and a changed script installs and waits while the
  old worker controls clients unless it calls
  `skipWaiting()`. Registrations persist in the profile
  (`service-workers.json`: scope, script URL, active and
  waiting script source), so they survive restarts and the
  registering tab closing: the worker realm itself is a
  thread inside a renderer process (same sandbox model as
  dedicated workers, always alive while that process
  lives — no idle stop yet), and after process death it
  respawns from the persisted source on the first
  navigation/fetch that needs it, without re-firing
  install/activate. Two renderer processes with the same
  scope each run their own realm; the profile files are
  last-writer-wins. Fetch interception hooks the real load
  path renderer-side in `FetchSource` (before the broker
  IPC / direct loader, so both process models behave the
  same): document navigations under an active scope and
  every subresource/`fetch()` destination of a controlled
  client (stylesheet, script, image, font, fetch, audio,
  video, stream, other) dispatch a fetch event;
  `respondWith` serves, no `respondWith` falls through to
  the network, a rejected `respondWith` is a network
  error. Not intercepted: WebSocket handshakes, the
  worker's own `fetch`/`importScripts`, Cache Storage
  `add`/`addAll` fills, registration/update script
  fetches, shell favicon fetches, and non-http(s) URLs.
  Cache Storage is real and persisted (`cache-storage.json`
  in the profile): `caches.open/match/keys/delete/has`,
  Cache `add/addAll/put/match/matchAll/delete/keys`,
  usable from page and worker, bounded at 32 MiB of cached
  body bytes per origin across all caches (`put` past the
  bound rejects `QuotaExceededError` and stores nothing).
  The worker global scope carries `self`, `registration`,
  `clients` (`matchAll`/`claim`/`get`), `skipWaiting`,
  fetch/install/activate/message events, `caches`,
  console, timers, `importScripts`, and a shim
  `Request`/`Response`/`Headers` pair. Pluto has no
  secure-context gating anywhere yet (crypto.subtle
  included), so registration works on plain `http://` —
  stated, not hidden. Two adjacent fixes rode along: page
  `fetch()` with a body silently sent no body
  (`PlutoFetchBackend::build_request` dropped it), and a
  `document.title` set while a layout was in flight lost
  its dirty bits to that layout's `clear_dirty`, so the
  new title never reached the shell until an unrelated
  mutation forced a frame — the tick now emits title
  changes directly. Proven by ten binding tests
  (register/install/claim/ready/cache, synthetic + cache +
  fallthrough interception, update-waits-then-skipWaiting,
  unregister, cross-origin/scope rules, page Cache Storage,
  quota bound, persistence + respawn, client postMessage
  round trip, install failure) and an engine test over
  real HTTP (register, install caches page + data, reload
  with the server offline served controlled from cache,
  synthetic `respondWith`, cross-origin rejection, update
  to a changed script, unregister removes control). Not
  built, absent rather than faked: push notifications,
  background/periodic sync, navigation preload
  (`event.preloadResponse` is a promise of `undefined`),
  `client.navigate()`/`clients.openWindow()`, module
  service workers, `updateViaCache`, idle stop/restart,
  fetch-event `waitUntil` lifetime extension, redirect
  following for `respondWith` 3xx, Cache `ignoreVary`, and
  cross-process coordination).
  And the storage lost-update fix (Record 167: CI #155 on
  Record 165 failed `local_storage_persists_across_loads`
  with the persisted value simply gone, the same shape as
  the Record 144 CI failure in
  `debounced_save_coalesces_and_flush_writes`, which never
  got a dedicated fix. Root cause, reproduced
  deterministically before fixing: `save_local_storage`
  wrote the whole in-memory snapshot unconditionally, to
  whatever profile dir `HOME` resolved to at save time.
  Every renderer process holds its own snapshot, so any tab
  closing — even one that never touched storage — could
  overwrite `local-storage.json` with its load-time state
  and erase keys saved since; and with `HOME`
  process-global (headless tab, test guards), a store could
  write one profile's storage into another profile's file.
  The fix, in `crates/pluto-engine/src/storage.rs`: a clean
  store writes nothing; a store is bound to the profile dir
  it loaded from; and a dirty store replays only its own
  pending mutations (set/remove/clear/evict) over the file
  currently on disk, so interleaved saves from two
  snapshots merge instead of clobbering, and removals are
  not resurrected by the other store's next save. The
  merged result becomes the saver's buckets. A missing or
  corrupt file falls back to writing the in-memory buckets
  whole. Test harness hardened in the same module: unique
  temp homes (the fixed `/tmp/pluto-storage-test-{tag}`
  path was deleted/recreated before the HOME lock was
  taken), `HOME` restored on guard drop so a panicking
  test cannot poison the suite, and the storage-events
  test bound to a temp profile instead of writing into the
  developer's real one. Proven by three regression tests
  that fail on the old mechanism
  (`stale_store_flush_does_not_clobber_newer_writes`,
  `save_writes_to_loaded_profile_not_current_home`,
  `interleaved_stores_merge_on_save`) plus the two
  originally failing tests looped under parallel load.
  Limits, stated: two processes mutating the same key
  still last-writer-win for that key; the other profile
  stores (history, bookmarks, cookies, permissions,
  service workers) still resolve their dir from `HOME` at
  save time and write whole snapshots — same mechanism,
  fixed in Record 168).
  And the remaining profile stores get the same treatment
  (Record 168: every store Record 167 named was verified
  unsafe in code, none was already safe. History was the
  worst: the shell saved the *active tab's session list*
  whole on every navigation/title, so switching tabs and
  navigating erased the other tab's visits from
  `history.json`. Bookmarks were single-writer per window
  but whole-snapshot across windows. Permissions loaded a
  fresh snapshot per tab and `note_visit` saved it whole
  on every navigation. Cookies: every renderer process
  and the broker held its own jar and saved it whole after
  navigations/fetches (and stripped session cookies from
  the live jar on every save). Service workers: the
  process-shared store saved registrations and the whole
  cache file from its load-time snapshot, last-writer-wins
  across processes, reloading only when `HOME` changed.
  The fix applies the Record 167 pattern per store shape:
  each store is bound to the profile dir it loaded from, a
  clean store writes nothing, and a changed store replays
  only its own delta over the file currently on disk —
  history as an append-merge visit log (`HistoryStore`
  records visit/title/replace ops; the shell no longer
  saves session lists), bookmarks as folder/bookmark
  upserts+removals against a baseline, permissions as
  per-key upserts+prunes, cookies as per-cookie
  set/delete by RFC identity (session cookies stripped
  from the snapshot only, kept live), service-worker
  registrations by scope and Cache Storage by
  origin/cache/URL. Merged results become the saver's
  state, and removals are not resurrected by another
  writer's save. Proven by five interleaved-writer
  regression tests, one per store
  (`interleaved_*_merge_on_save`), each covering merge,
  removal non-resurrection where the store has removals,
  and clean-save-writes-nothing. Limits, stated: same-key
  concurrent writes still last-writer-win; a merged Cache
  Storage can exceed the per-origin quota the individual
  puts respected; stale in-memory views (another tab's
  permission query, a manager's registration list) refresh
  on reload/restart, not live; zoom, HSTS/HTTPS-only, and
  shell prefs still write whole snapshots resolved from
  `HOME` at save time — same mechanism, not in this
  record's named scope).
  And IndexedDB, first slice (Record 169: next in Joel's
  API queue, replacing the Record 95 stub that failed every
  open through `onerror`. The API semantics live in a JS
  shim (`crates/pluto-js/src/bindings/indexed_db.js`):
  `indexedDB.open`/`deleteDatabase`/`databases`/`cmp`,
  upgradeneeded with old/new version, blocked +
  versionchange within a realm, object stores with
  keyPath (dotted and compound) and autoIncrement key
  generators, indexes (unique, multiEntry), readonly /
  readwrite / versionchange transactions with
  complete/error/abort, `abort()` rollback and explicit
  `commit()`, requests with real error names
  (ConstraintError, VersionError, NotFoundError,
  InvalidStateError, TransactionInactiveError,
  ReadOnlyError, DataError, AbortError), cursors
  (store/index, key/value, next/prev/unique directions,
  continue/advance/update/delete), `IDBKeyRange`, and spec
  key ordering (number < date < string < binary < array,
  binary keys included). Values are structured-clone
  encoded (plain objects, arrays, Date, RegExp, Map/Set,
  ArrayBuffer, typed arrays, DataView, BigInt, Error;
  Blob/File, functions, and cycles throw
  `DataCloneError`; shared references duplicate, as with
  worker clone). Persistence is the Rust host's job
  (`bindings/indexed_db.rs` + `pluto-engine/src/indexed_db.rs`):
  one JSON state file per origin under
  `<profile>/indexeddb/`, bound to the profile dir at
  construction, written atomically (temp + rename + fsync)
  at transaction commit — durable before `complete` fires.
  Every transaction runs between a non-blocking per-origin
  lock (`flock` on a sibling `.lock` file; the shim retries
  on a timer instead of blocking its thread) and commit,
  against a fresh copy of the state on disk, so two tabs,
  a tab and its worker, or two renderer processes
  serialize at transaction grain and can never clobber
  each other with a stale snapshot — the Record 167/168
  discipline at transaction grain. Installed in page,
  dedicated-worker, and service-worker realms, keyed by
  document/creator/script origin derived Rust-side, never
  from JS; opaque origins throw `SecurityError`. Quota:
  64 MiB of serialized state per origin,
  `QuotaExceededError` past it. Proven by five binding
  tests (open/upgrade/put/get/index/cursor round trip,
  persistence across realms + version bump + delete,
  error names + abort rollback, blocked-until-close,
  dedicated-worker realm), two profile-backend tests
  (persist/lock/interleave, quota/abort), and an engine
  test over real HTTP (create + write + index query,
  reload reads persisted data, unique violation, version
  bump, deleteDatabase). Limits, stated: transactions on
  one database serialize within a realm and readonly
  transactions hold the same exclusive lock; blocked /
  versionchange coordination is same-realm only (a
  cross-realm upgrade makes the stale connection's next
  transaction fail `InvalidStateError` instead of
  delivering versionchange); index entries are derived
  from records per query, not stored; cursor walks
  snapshot the key list at open (values read live, deleted
  records skipped); durability options are accepted but
  every commit is strict; no Blob/File values yet).
  And WebGL, first slice (Record 170: next in Joel's API
  queue, replacing the honest `null` from
  `getContext('webgl')`. The renderer is real wgpu in
  `pluto-paint` (`webgl.rs`): one process-global device
  shared by every context, an offscreen `Rgba8Unorm`
  drawing buffer (4x MSAA when antialiasing is requested
  and supported, depth/stencil attachments per the context
  attributes), and the same dirty-bitmap drain canvas 2D
  uses, so WebGL composites into the page and respects
  canvas resize. The drawing buffer is never auto-cleared,
  so `preserveDrawingBuffer` honestly reads back `true`.
  GLSL ES 1.00 is translated to desktop GLSL 450
  (`webgl_glsl.rs` — Naga's GLSL frontend rejects ES 1.00
  and `#version 300 es`, verified experimentally), parsed
  and validated by Naga so compile/link errors surface as
  real info logs, and handed to wgpu as Naga IR
  (`naga-ir` feature; a WGSL round-trip cannot express
  `gl_PointSize`). Uniforms merge into one std140 block
  (group 0) and each sampler splits into a texture+sampler
  pair (group 1) — exactly two bind groups, inside the
  Haswell cap. The page API is a JS shim
  (`bindings/webgl.js`, the IndexedDB pattern) forwarding
  to one native dispatch; `pluto-js` carries mirror
  plain-data types and never imports paint, and both hosts
  (production `js_host.rs`, test host) own one context per
  canvas with 2D/WebGL mode exclusivity, texture sources
  from canvas/image/ImageData/raw views, and cross-origin
  taint reaching `readPixels`/`toDataURL` as
  `SecurityError`. Real extensions:
  `OES_standard_derivatives`, `OES_element_index_uint`,
  `WEBGL_lose_context` (lose/restore events, restore
  invalidates objects), `WEBGL_debug_renderer_info`
  (honest adapter strings); everything else returns
  `null`. Proven by four paint tests (triangle +
  `readPixels`, textured quad + flipY + depth ordering,
  framebuffer render/readback/sample, shader error log),
  seven binding tests through page JS (identity/attrs/
  exclusivity, uniforms, texture sources, framebuffer +
  renderbuffer, lose/restore, taint), and an engine test
  over local HTTP (page draws a triangle, centre pixel
  lands in `document.title`), all under SwiftShader with
  `PLUTO_REQUIRE_GPU=1`. Limits, stated: no WebGL2
  (`getContext('webgl2')` returns `null`), no instancing,
  transform feedback, multiple render targets, compressed
  or float textures (`OES_texture_float` /
  `ANGLE_instanced_arrays` return `null`); no sampler
  arrays indexed by a non-constant, sampler function
  parameters, or `gl_FragData`; macro-generated
  attribute/varying/uniform declarations are not collected
  and fail in Naga with a real error; `CONSTANT_ALPHA`
  blend factors approximate through wgpu's constant;
  `lineWidth` reads back but lines render 1px
  (`ALIASED_LINE_WIDTH_RANGE` is `[1, 1]`); video elements
  are not texture sources yet; unpack colorspace
  conversion is accepted but not performed).
  And the no-JS static widget mode (Record 171: last in
  Joel's API queue — "no-JS mode, skip the rest"; capability
  manifests, shared buffers, and freeze/replay were
  explicitly skipped and are not built. The switch is
  `EmbedConfig::javascript` (default `true`, byte-identical
  behaviour), fixed when a view spawns:
  `HeadlessTab::spawn_with_config` for in-process hosts,
  `renderer::run_tab_with_scripting` for the process model,
  where the flag rides the child command line as `--no-js`
  beside `--renderer <fd> --tab-id <n>`. The shell exposes
  it as Settings → JavaScript, persisted in
  `preferences.json`, captured per tab at creation, so
  toggling affects new tabs and never restarts a live
  renderer. With scripting off, the tab thread never
  constructs a `TabJs`: no QuickJS runtime, realm, or event
  loop exists, and because media sessions are only ever
  requested through the JS host, no pluto-media init happens
  either. The load path carries the flag end to end
  (`LoadSinks::scripting`): the HTML parser runs with
  scripting disabled, so `<noscript>` contents parse as real
  elements; script discoveries (inline, external, module)
  are skipped before any fetch — external scripts are not
  even requested, and the preload scanner skips script
  destinations too; parser-paused scripts resume without
  executing; the end-of-parse defer drain and
  `DOMContentLoaded` dispatch (both JS-realm work) are
  skipped, while the document still commits to the host for
  layout. Layout selects the UA stylesheet variant
  (`Stylesheet::ua_with_scripting`) that drops `noscript`
  from the `display: none` list, so noscript content
  paints; `script` stays hidden. Link clicks navigate
  natively as before, except `javascript:` links, which are
  ignored instead of erroring; event-handler attributes
  never fire because there is no realm to dispatch into;
  DevTools eval answers "JavaScript is disabled in this
  view (no-JS mode)." A no-JS tab never registers as a
  service-worker client, so SW fetch interception never
  applies to it. What still works, verified: stylesheets,
  images, fonts, find-in-page, zoom, scroll, hover restyle,
  form typing/focus and Enter-to-submit, meta refresh, and
  CSS animations/transitions (the animation engine ticks in
  the tab thread independent of JS). What degrades,
  honestly: canvas paints blank (fallback children do not
  render as such), `<video>` paints its poster but never
  plays, a submit-button click does nothing (only Enter
  submits natively), and `<details>`/`<summary>` content
  shows expanded — there is no native toggle in either
  mode yet. Proven by an engine test over local HTTP
  through only the embed surface (title never mutates,
  external script hit-count stays zero, noscript glyphs
  paint, eval names the mode, link click navigates; the
  same page with JS on mutates and fetches), a layout test
  (noscript paints with scripting off, mirroring the
  scripting-on raw-text test), a CSS test (UA sheet variant
  rule-for-rule), and a renderer-args parse test. Lighter,
  stated without invented numbers: the realm, its event
  loop, and the media stack are never constructed — the
  test proves absence, not a measured delta).
  And Vault wiring (Record 172, M10 Rec 12 — Joel's pick
  2026-12-13; the last M10 recommendation). Current-state
  check first: the archiver guest
  (`pluto-extensions/pluto-archiver`) and the vault server
  (`pluto-vault/`, axum + rusqlite FTS5 + BLAKE3/zstd blobs,
  127.0.0.1:8420) both survived the 2026-12-12 cleanup; the
  one-shot demo host with the mock capture (gradient PNG +
  hardcoded example.com) is deleted, as is the standalone
  `wit/archiver.wit` contract. The archiver is now the second
  consumer of the real contract: `browser.wit` gains an
  `archive` interface (`capture-active-tab` / `post-json`),
  linked only when the signed manifest asks for the
  `archive` permission — an archiver re-signed without it
  cannot instantiate, proven in tests. Capture is the LIVE
  page: IPC protocol 30 adds `CaptureSnapshot` /
  `SnapshotCaptured`; the renderer serialises the host's
  post-JS Dom (`pluto_html::serialize_document`, WHATWG
  §13.3 rules, iterative) with title, URL, capture
  timestamp, and the fetched stylesheet texts the document
  already holds as assets — no refetch. It omits
  shadow-root contents, canvas bitmaps, iframe documents,
  computed styles, and image bytes (decoded pixels are held,
  originals are not); html+assets are capped at 48 MiB with
  an honest error past it. The shell requests a capture on
  extension load, popup open, and after every popup event,
  and the guest's synchronous call reads the stored snapshot
  (blocking on the IPC reply would deadlock: the reply is
  delivered by the shell's own update loop) — so Save
  archives the page as of the last popup interaction,
  timestamped in the snapshot; a capture for a different tab
  is refused, never silently archived. `post-json` is
  restricted host-side to plain-HTTP loopback endpoints
  (127.0.0.1 / localhost / [::1]) — the vault is a localhost
  service and an extension gets no general network egress;
  the guest's endpoint stays configurable within that. The
  archiver popup (presets, quality slider, strip/minify
  toggles, Save) renders through the same native-widget
  mapping as TabCounter and loads through the normal
  `ext load` / popup path — no toolbar entry yet, CLI +
  popup is the deliverable. Its HTML/CSS minifiers are now
  small in-guest conservative passes (the minify-html +
  lightningcss crates pushed the signed fixture past the
  repo snapshot cap; image recompression stays). The signed
  fixture travels as `.b64` like TabCounter's
  (`scripts/build-archiver-ext.sh`, demo key). The vault
  gains a systemd `--user` unit
  (`pluto-vault/pluto-vault.service`, install steps in the
  unit header; shipped, not installed). Proven: host tests
  (archiver captures + posts through the real host, payload
  carries the live DOM with scripts stripped; permission
  gate; loopback refusal + round-trip), an engine test over
  local HTTP (JS-mutated title/text captured, fetched bytes
  do not win, stylesheet asset from memory), and a live
  vault round-trip (POST snapshot → archived id → list +
  FTS search find it).
  And a small-leftovers round (Record 173 — Joel's pick
  2026-12-13). Four previously named items, each verified in
  code first. (1) The remaining whole-snapshot profile
  stores from Record 168 — per-origin zoom (`zoom.json`),
  HSTS (`hsts.json`), HTTPS-only mode + exceptions
  (`https-only.json`), and shell preferences
  (`preferences.json`) — now follow the Record-167 pattern:
  bound to the profile dir loaded from, a clean store
  writes nothing, and a changed store replays only its
  delta (per-origin zoom factors, per-host HSTS entries,
  exception set + mode-only-when-changed, per-field prefs)
  over the file currently on disk, so interleaved windows /
  renderer processes merge instead of clobbering and
  deletions are not resurrected. The prefs baseline is the
  saver's snapshot, not the merged value — the live shell
  keeps its own fields and stale fields never read as
  changes. One interleaved-writer regression test per
  store. Same-key concurrent writes remain
  last-writer-win. (2) The renderer shutdown-boundary race
  (named Record 167): the parent's close grace and the
  child's shutdown drain were both 5 s, so a child that
  used its full drain exited right at the parent's
  deadline and was reported `Killed` instead of `Clean`
  under load; the parent also never read the IPC socket
  while waiting, so the child's final events could fill
  the socket buffer and block it mid-drain. Grace is now
  15 s (`SHUTDOWN_GRACE`, pinned ≥ 2× the child's
  `CHILD_SHUTDOWN_DRAIN` by test) and `close` drains and
  discards final events while waiting; a clean exit still
  returns as soon as the child dies. (3) The `serde_json`
  bump owed since Audit #16 was already done — the
  lockfile is at 1.0.157; verified, nothing changed.
  (4) `TextEncoder`/`TextDecoder` (side finding Record
  164) are real in the page, dedicated-worker, and
  service-worker realms: UTF-8 encode/`encodeInto` in the
  JS shim (lone surrogates → U+FFFD, partial fits never
  split a code point), decode in Rust over `encoding_rs`
  (full WHATWG label table — `utf-16le`/`be`,
  `windows-1252`, legacy CJK, `x-user-defined`;
  replacement labels throw `RangeError`), with `fatal`,
  `ignoreBOM`, and streaming decode state held Rust-side
  by integer id. The worker fetch `text()` shim and the
  service-worker scope's utf8 helpers now use the real
  classes.
  And a site-loading round (Record 174 — Joel's pick
  2026-12-14, diagnosis-first). Headless loads of his named
  sites from the sandbox first proved impossible: the
  sandbox egresses only through an HTTP proxy and Pluto
  spoke only direct TCP, so every navigation died
  `client error (Connect)` — the same failure any
  proxy-only network (corporate) would hit. (1) HTTP proxy
  support (`pluto-net/src/proxy.rs`): env configuration,
  curl rules via hyper-util's `Matcher`
  (`HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY`);
  https/wss ride CONNECT tunnels (basic auth on the
  CONNECT, bytes past the response headers kept as a
  stream prefix), plain http connects to the proxy with
  absolute-form targets (`Connected::proxy(true)`) and
  `Proxy-Authorization` added by `build_request` (never
  inside TLS to an origin); SOCKS URLs fail closed.
  (2) `SSL_CERT_FILE` PEM bundles are added to the
  compiled-in Mozilla roots — TLS-inspecting proxies
  present their own CA, which the OS trusts and Pluto
  previously rejected on every https load. (3) Import
  maps: `<script type="importmap">` parsed (imports,
  scopes, trailing-slash prefix mappings, invalid entries
  skipped), merged into the shared `ModuleSources`, and
  consulted by both the graph pre-fetch and the realm
  resolver — github.com's bare `react` specifier was the
  evidence (it now resolves; execution then hits a deeper
  `TypeError: not a function`, still open). (4) Switchable
  User-Agent (Joel's 2026-12-10 order): Settings
  Pluto/Chrome/Firefox plus per-site overrides, persisted
  in `preferences.json`, applied to pluto-net immediately
  and to the spawn env so new tabs' `navigator.userAgent`
  matches the wire; Pluto mode keeps the Record-95 Google
  exception. Diagnosis table (sandbox, debug build,
  SwiftShader — shape, not Joel's on-box seconds):
  wikipedia/github/bing/facebook/good.com→blackberry/yahoo
  commit and paint (6–42 s to commit; yahoo slowest, a
  script hit the 5 s budget); microsoft.com paints
  partially but never commits in 75 s (47 subresource
  TTFB timeouts — still open); monster 403 and amazon bot
  page are server blocks, not Pluto failures; reddit
  serves a JS-challenge shell that never submits (still
  open, unchanged under a Chrome UA); bing throws
  `PerformanceObserver is not defined` (still open).
  And a discrete-transitions round (Record 175 — Joel's
  pick 2026-12-14, from the WPT subset breakdown: borders
  80 of 168 subtests failing, nearly all
  `discrete-no-interpolation.html`). The discrete engine
  core (Record 130: `transition-behavior: allow-discrete`,
  flip at 50%, visibility rule) was sound; every failure
  was integration. (1) No synchronous style flush:
  `getComputedStyle` read a stale cache, so a same-task
  mutation + read (the WPT harness's whole shape) saw the
  target value before the flip and nothing at all for CSS
  / WAAPI animations. The animation engine moved into the
  JS host; a read flushes pending style changes through a
  style-only actor pass (`LayoutTree::flush_styles` —
  dirty-subtree resolve, transition/animation start
  detection, no layout; the tick relayouts in full after)
  and samples the read element synchronously. WAAPI
  starts/controls/seeks (`currentTime = t`) apply
  immediately in the host instead of queueing for the tick.
  (2) `transition-behavior` was missing from the
  known-property list, so the CSSOM setter silently
  dropped it. (3) Negative times parsed as `Raw`, so every
  negative `transition-delay`/`animation-delay` (the
  harness parks progress at −50 s of 100 s) silently
  zeroed. (4) JS-inserted/edited `<style>` never reached
  the merged sheet, so harness `@keyframes` did not exist;
  the host refreshes style sources from the live `Dom`
  (CSP-gated, external sheets re-merge from cache; a
  JS-inserted `<link>` is still not fetched by the
  refresh). (5) CSS animations never started on freshly
  inserted elements. (6) `SharedHost` never forwarded
  `request_animate`/controls/`get_animations`, so WAAPI
  hit the trait defaults and never reached the engine in
  the real browser at all. (7) Keyframe steps for border
  longhands dropped (`Value::BorderSide` had no
  `AnimatedValue` arm — the `to` step vanished), CSS-wide
  keyword keyframe values (`initial`) sampled unresolved,
  and `transition-property: all` reported its samples
  under the property name `"all"`. WPT borders file
  88/168 → 168/168; the 20-file subset 158/307 → 289/307
  (18 OK / 2 TIMEOUT, the same two CSS2 float files).
  Limits: easing overshoot clamps to 0..1 (discrete flips
  unaffected); a style flush's sibling-selector restyles
  land at the tick's relayout, so a same-task read of an
  unaffected sibling can be stale; CSS animation seek is
  not plumbed; border styles share one uniform style
  across sides.
  And a CSS floats round (Record 176 — Joel's pick
  2026-12-15, from the WPT subset breakdown: floats and
  the two float TIMEOUT files were the largest remaining
  chunk). The failures were mostly not float placement:
  (1) WAAPI keyframes under the CSSOM name `cssFloat`
  kebab-cased to a nonexistent `css-float`, so float
  animations sampled nothing (`cssOffset` likewise).
  (2) `document.fonts` did not exist, so
  `fonts.ready.then(measure)` threw and explicit-done WPT
  files never finished — the two TIMEOUTs were not hangs.
  `FontFace`/`FontFaceSet`/`document.fonts` now exist;
  the tab thread publishes settled/faces as `@font-face`
  fetches land and are applied by a layout, and the shim
  polls that state to resolve `ready`/`load()` and fire
  `loadingdone`. (Subclassing Pluto's Rust `EventTarget`
  constructor yields the subclass function as `this`, so
  the set carries its own listener table.) (3) Window
  named access was missing: bare `test1`/`removeMe`
  identifiers now resolve by element `id` (and `name` on
  embed/form/frame/iframe/img/object), synced at task
  boundaries, never overwriting an own property, with
  page assignment shadowing permanently. (4) `float` now
  computes to `none` when absolutely positioned or
  boxless (CSS2 §9.7), and a computed-style read of a
  `display:none` element returns its retained style
  instead of an empty snapshot. (5) Hit-testing: a
  negative-z-index float child no longer displaces its
  static parent, a link's glyphs win over the float box
  holding them, a text leaf inside a float no longer
  intrudes into its own line plan (floats establish a
  BFC), inline elements report glyph-union geometry, and
  a clean geometry/hit read that answers empty flushes
  once per revision (the retained tree can predate the
  parse). WPT 20-file subset 289/307 (18 OK / 2 TIMEOUT)
  → 320/329 (20 OK / 0 TIMEOUT); floats 78/113 →
  107/113, floats-clear stays 42/42, borders 168/168,
  abspos 1/6 → 3/6. Remaining: intrinsic sizing of
  inline content with floats (6 subtests — min/max-content
  text contribution next to floats) and the abspos
  containing block for a block-in-inline inside a
  relative inline (3 subtests — the inline ancestor has
  no layout box, so percentages resolve against the
  initial containing block). Limits: JS-constructed
  `FontFace`s do not reach the layout font system;
  late-stylesheet `@font-face` faces are not fetched;
  named access syncs at task boundaries, not live;
  multi-match named access is an array, not a live
  `HTMLCollection`. Rider: the unused
  `[workspace.dependencies.pluto-ext-sdk]` entry is gone
  (nothing inherited it; the sample path-deps it), so the
  workspace builds warning-free.
  And a site-loading round (Record 177 — Joel's direction
  2026-12-15: WPT subset 97.3% yet real pages still don't
  load right; diagnosis-first headless loads of his named
  sites plus his on-box screenshots). Root causes pinned
  by experiment, not guessed: (1) HTTP/2 flow control —
  hyper's RFC-minimum 64 KiB windows exhausted against a
  slow body consumer and stalled every stream on the
  connection, headers included (microsoft.com commit 89 s
  / 47 TTFB timeouts, bing.com 65 s / 38; curl fetched the
  same URLs in ~1 s, HTTP/1-only bing committed in
  10.9 s). The client now advertises browser-scale
  windows (1 MiB stream / 4 MiB connection, adaptive):
  bing 10.8 s / 0 timeouts, microsoft full document /
  0 timeouts (Akamai intermittently serves its bot-block
  page to the sandbox egress — server-side, and on-box
  microsoft.com loads and paints). (2) Performance
  Timeline did not exist: bing threw `PerformanceObserver
  is not defined`, every github.com module died at line 1
  on `performance.mark(...)`. Real now — mark/measure/
  clearMarks/getEntries*, PerformanceObserver with
  buffered delivery, entry constructors, one navigation
  entry, resource entries for fetch/XHR completions;
  `supportedEntryTypes` lists only what is generated
  (mark/measure/navigation/resource — no paint/longtask,
  subresource entries not yet). (3) Webpack publicPath:
  `import.meta.url` was empty and `document.currentScript`
  missing; both populated now, plus `reportError` and
  per-tag element constructors (`HTMLButtonElement` et
  al., own prototypes so `instanceof` is tag-accurate).
  Module/unhandled errors keep their stacks. (4) Reddit's
  JS challenge never submitted: `form.elements` was a
  snapshot Array with no `namedItem`. Form controls and
  select options are live collections now (namedItem/
  item/named access, RadioNodeList), `input.name` and
  `option.value` reflect; the challenge submits (the
  sandbox then hits Reddit's server wall). (5) Compound
  layout: inline-run wrapping only ran for Block/FlowRoot
  parents, so bing's inline-block nav stacked vertically
  — inline-block/list-item parents wrap too, nav is one
  row. `min()`/`max()` math and svh/svw/dvh units were
  unparseable, so a responsive hero image rendered at
  natural size; both parse and evaluate now. (6) Churn:
  no-op `setAttribute`/`set_text` writes no longer dirty
  style/layout (MutationObserver still fires), and a run
  of byte-identical layout submits sends only the first
  (the click-ack) — microsoft/worldwideweb/break
  re-submitted identical lists at consecutive epochs
  after Loaded (microsoft solo: epochs 43..313, same
  184,183 bytes, FullLayout every frame). The dirty-LCA
  mechanism behind it: dirty nodes spread across the
  document made the LCA the document root, and the
  incremental path full-rebuilt before ever classifying
  the damage. Non-rendered dirty (head/script/title)
  no longer drags the LCA to the root, and when every
  dirty element is covered by a safe subtree root below
  the document with no style change outside those roots,
  each dirty subtree rebuilds separately instead of the
  whole page. Server blocks unchanged and not Pluto's
  fault: monster 403/captcha, amazon captcha, reddit
  post-challenge wall. Limits: layout cost on heavy
  pages (p50 hundreds of ms on-box, fallback ~100%)
  remains its own problem; github header still renders
  expanded/unstyled in places; `document.styleSheets`
  absent; yahoo black-with-glyphs and good.com
  title-but-no-paint not pinned this round.
  And a deep JS API surface round (Record 178 — Joel's
  direction 2026-12-15: "do as many api js work as you
  can"). Method: a ~280-check feature-detection probe of
  the page realm plus headless loads of the named sites
  capturing JS errors, then implement in impact order.
  The surface lives in `crates/pluto-js/src/bindings/
  api178.js` (+ `api178.rs` installer), evaluated after
  the Rust bindings in every realm (page, dedicated
  worker, service worker; page-only sections deferred
  until the DOM host attaches), define-only-if-absent so
  host implementations always win. Landed: full `Intl`
  (DateTimeFormat/NumberFormat/PluralRules/
  RelativeTimeFormat/ListFormat/Collator/Segmenter/
  DisplayNames, locale helpers rerouted — en-US rules
  for every locale, `resolvedOptions` reports the
  requested one); `AbortSignal.abort/timeout/any` +
  `reason` (worker/SW realms gained real
  `AbortController`/`DOMException`/`structuredClone`
  prerequisites they lacked); URL `canParse/parse`,
  username/password, `URLSearchParams` size/sort,
  `Headers.getSetCookie`, `Response.json/redirect/
  error`, `Request.clone`; streams — JS-constructed
  `ReadableStream` with real queue/pull/cancel on the
  host prototype (fetch bodies stay `instanceof`),
  `from/tee/pipeThrough/pipeTo`, `WritableStream`,
  `TransformStream`, queuing strategies,
  `TextEncoderStream/TextDecoderStream`, `Blob.stream`
  (BYOB throws); `MessageChannel/MessagePort`,
  same-realm `BroadcastChannel`; `File`/`FileReader`;
  `DOMParser` (HTML real, XML minimal) /
  `XMLSerializer`; `DOMRect/DOMPoint/DOMMatrix`,
  `ImageData`; Pointer/Drag/Clipboard/Storage/
  PromiseRejection/BeforeUnload/Animation/Transition
  event constructors + `DataTransfer`;
  `scheduler.postTask/yield` + `TaskController`;
  navigator extras (`hardwareConcurrency` real core
  count, `sendBeacon` real POST, `userAgentData`,
  Web Locks with exclusive/shared/steal/ifAvailable,
  `mediaDevices.enumerateDevices`, `vibrate`/`share`
  honest refusals); `isSecureContext`/
  `crossOriginIsolated`; `visualViewport`,
  `screen.orientation`, window bars/offsets/`find`/
  `print` events, `history.scrollRestoration`,
  `location.ancestorOrigins`; document surface
  (`readyState`, `hidden/visibilityState`, `referrer`,
  `characterSet`, `compatMode`, `scrollingElement`,
  live `links/scripts/embeds/plugins/anchors`
  collections, `importNode/adoptNode`, real
  `execCommand` selectAll/copy/cut, `TreeWalker`/
  `NodeIterator`/`NodeFilter`, caret-from-point);
  constructed `CSSStyleSheet` (`replaceSync/replace/
  insertRule/deleteRule`), `document.styleSheets`,
  `adoptedStyleSheets` on document and shadow roots
  (applied via managed `<style>` elements), style/link
  `.sheet`; element reflection (`title/dir/hidden/
  inert/popover/role/tabIndex/aria*`/`part`),
  `getClientRects`, `checkVisibility`, `outerText`,
  element-sibling/child accessors, pointer capture,
  `computedStyleMap/attributeStyleMap`, popover
  show/hide/toggle (no top layer/light-dismiss),
  `attachInternals`; `dialog` show/showModal/close,
  `details` open + native summary toggle; input
  `valueAsNumber/valueAsDate/stepUp/stepDown/files`,
  img `decode`, canvas `toBlob`; absolutized URL
  reflection (`a.href` returned the raw attribute
  before); WAAPI `finished/ready/id/timeline/effect`,
  `document.timeline/getAnimations`, animation
  constructors; `IntersectionObserver`
  root/rootMargin/thresholds. Absent rather than faked:
  Notification, speechSynthesis, AudioContext,
  RTCPeerConnection, OffscreenCanvas/
  `createImageBitmap`, CompressionStream, SharedWorker,
  file pickers, trustedTypes, wakeLock, connection,
  paint/longtask + subresource resource entries,
  cross-tab BroadcastChannel, `<link>` sheet `cssRules`
  text, structuredClone transfer. Eight `record178_*`
  tests (incl. worker-realm surface); suite 2153.
  And a deep layout + robustness round (Record 179 — Joel's
  on-box screenshot batches: "no matter what site i load it
  doesnt load right"): `line-height` inherits as a FACTOR
  when specified `normal`/unitless (a 68px heading under a
  16px body inherited 19.2px and its lines collided —
  theuselessweb; length/% still inherit px); layout
  `build_node` depth cap 512 + 64 MiB layout/tab thread
  stacks (wikipedia.org aborted headless with a layout
  stack overflow; it now loads, bodyText 6888); DOM cycle
  guards (fragment-children hierarchy checks in
  append/insertBefore, slot `assigned_nodes_flattened`
  visited set); typed address text is never clobbered by
  worker events and a captured Enter navigates even when
  the address input lost focus (navigation-not-taking);
  a dead renderer respawns and resends on navigation
  instead of reporting "renderer IPC send failed"
  (msn.com crash capture); seccomp installs via
  `seccomp(2)` + `SECCOMP_FILTER_FLAG_TSYNC` so every
  thread is filtered (prctl is per-thread), and the
  self-test reports mode/errno/log-mode — the status
  suffix names LOG mode only when provably the cause,
  otherwise the failure stays a failure (Joel's box:
  LOG unset, real failure, now diagnosable). Late async
  script drops log their reason. Honest limits: msn.com
  app still renders empty headless (bundles held, app
  never fills), book.com still no commit in 25 s
  headless, black-page family not root-caused beyond
  mapcrunch content-present.
  Records 180's predecessors (wheel/menu, CSP
  `'strict-dynamic'`, Mutation/ResizeObserver, Shadow DOM,
  CSS 3D projection, MSE, BroadcastChannel + SVG
  `<text>`/clipPath, v0.10.47–0.10.53) are documented in
  their commit messages; this file was not updated per
  record during that stack.
  And record 180 (Joel: "yes lets get youtube content
  showing" — script-insertion audit + YouTube): the host's
  script flags (`js_created_scripts` = non-parser-inserted,
  `started_scripts` = already-started, `trusted_scripts` =
  strict-dynamic trust) are now explicit and complete —
  fragment-parsed scripts are marked already-started at
  clone time (innerHTML/insertAdjacentHTML inert even when
  moved, cloned, or src-set); `cloneNode` copies the flags
  (clone of unstarted JS-created script prepares on
  insertion, clone of started stays inert, trust never
  copies); `Range.createContextualFragment` exists on
  QuickJS too and host-parses with already-started reset
  (op 1104 on tok), so its scripts execute on insertion
  with inserter trust; post-parse `document.write` scripts
  execute parser-inserted via the dynamic queue with
  force-untrusted marking (own nonce/hash only; drains
  after the turn, external fetches async — not synchronous
  mid-parse). YouTube: `CharacterData` prototype/global and
  `Window` global (both engines), legacy
  `performance.timing`/`navigation`, `Element.animate`
  null/property-indexed keyframes (QuickJS) and a real
  tok `Element.animate` over host ops 1105/1106, event
  constructors capture local Event/UIEvent/MouseEvent/
  CustomEvent references (ShadyDOM wraps `window.Event`
  with a `this`-ignoring factory; `Event.call(this)` through
  the global lost `type`, so `WebComponentsReady` dispatch
  threw and app upgrade stalled), script budget 5 s → 30 s
  (the 9.8 MB bundle needs ~7 s+ compile+run in debug),
  wrapper-cache-first `wrap_node`, slow-script log line.
  Headless before: skeleton, 581–598 nodes, text 0, four
  console errors. After: `ytd-app` defined, 1137–1235
  nodes, app children stamped, errors down to remaining
  app TypeErrors (href/style/includes/no-setter) — but
  innerText still 0 and no rich items: content does not
  stamp yet, and bundle execution cost (seconds to tens of
  seconds in debug, one `getComputedStyle` style-flush
  measured at ~6–7 s) is a primary blocker. tok-js deopts
  YouTube to QuickJS on a parse gap in an early inline
  script, so both engines run the same effective path.
- **Privacy & content blocking**: native Rust request/cosmetic filter
  engine (EasyList-compatible rules) inside pluto-net and pluto-css,
  built in stages over a few rounds, not all at once:
  - **Round 1 — basic (in flight, Stage 9 Rec 12)**: domain-hash
    rules first, regex last and capped; EasyList + EasyPrivacy
    defaults; `@@` exceptions, `$document` per-site disable;
    evaluated in the browser process before cache lookup; list
    updates over HTTPS with ETag, keep last-good.
  - **Round 2 — cosmetic (Record 145, M10 Rec 9)**: element
    hiding driven by the lists' cosmetic rules. `blocker.rs`
    parses `##` / `#@#` rules into `CosmeticRule`s (domain
    lists with `~` exclusions; procedural `#?#`, scriptlet
    `##+js`, and `:style(` rules landed in Round 3); the
    tab thread takes the applicable selectors for the
    document's host (domain-anchored first, generic last,
    deduped, capped at 1024 — `Blocker::cosmetic_hide_selectors`,
    `$document` exceptions short-circuit it), matches them
    against the DOM with the style matcher, and hides matched
    elements with `display: none` at style time (the DevTools
    override mechanism, one key below it, recorded as a
    `User`-origin "Cosmetic filter" entry — so the space
    collapses for free). Re-matched when the document epoch or
    the DOM revision changes, so page-JS-added nodes hide too.
    Limits: the hide set re-matches the whole tree on any
    DOM revision bump (bounded by the selector cap, unmeasured
    — see the frame-time histogram before raising it).
  - **Round 3 — advanced (Record 146, M10 Rec 10)**:
    scriptlets, procedural rules, `:style(` rules,
    `$redirect`, per-site toggles, and block stats.
    `blocker.rs` parses `##+js(name, args…)` into
    `ScriptletRule`s, `#?#` into `ProceduralRule`s
    (`:upward(n)` / `:upward(selector)` ancestor hiding,
    `:remove()` as a hide — the visual equivalent, the node
    stays in the DOM), and `:style(` into `StyleRule`s
    (declarations split on `;`, a malformed declaration
    dropped and the rest kept — ABP leniency). The tab thread
    takes the applicable actions for the document's host
    (`Blocker::cosmetic_actions`, `$document` exceptions
    short-circuit it), matches them with the style matcher,
    hides `:upward()` ancestors, and applies `:style(`
    declarations at style time (the same DevTools-override
    mechanism, one key below the hide, so a hide's
    `display: none` still wins a node that is both hidden and
    styled). Scriptlets come from a closed built-in library in
    pluto-js (`abort-on-property-read` /
    `abort-on-property-write`, `set-constant`, `remove-attr` —
    arguments embedded as JSON string literals, never
    interpolated raw; an unknown name resolves to nothing and
    is never executed) and run once per navigation epoch,
    before the first page script of that epoch, via
    `TabJs::eval_script` (no CSP gate — a content script is
    exempt from page CSP, and the blocker is the browser, not
    the page). `$redirect=<name>` rules are answered with a
    built-in resource (`noop.js` / `noop.css` / `noop.txt` /
    `noop.html` / `empty` / `1x1.gif` / `2x2.png` / `32x32.png`)
    as a synthetic 200 response — never for documents, never
    for an unknown name (a plain block instead). `blocker site
    [host]` flips per-site blocking (writes
    `@@||host^$document` to `user-filters.txt` and reloads the
    user list in place; no host means the active tab's site;
    takes effect on the next navigation — reload to see it).
    `blocker stats` counts the active tab's network log
    (requests, blocked by filter, done, in flight, other
    errors, cancelled). Limits: custom lists are still just
    `user-filters.txt` (no list-manager UI yet);
    anti-circumvention handling beyond the four scriptlets is
    not in this slice.
  The porn-mode list (M12) is an extra list set on top of this
  engine, not a second blocker.
- **Web extensions — native Wasm only (Joel, 2026-11-28)**: no
  Chrome/Firefox WebExtension support, ever — no JSON-RPC
  serialization, no background service-worker lifecycles, no
  untrusted HTML/JS popup sandboxes. Extensions are Wasm components;
  the host is wasmtime.
  - **Record 148 (M10 Rec 11, first slice — shipped)**: the design
    below is now real code, not just a sketch. `crates/pluto-ext`
    is the host (wasmtime 51, component model + async): one
    `wasmtime::Store` per extension, locked-down `WasiCtx` (no
    env/args/preopens, sockets denied), `ResourceLimiter` (16 MiB
    memory, 10k table elements, 4 instances), fuel 5,000,000 per
    call with epoch interruption, capability-gated linker — WASI
    always linked, `tabs`/`ui` only when the manifest grants
    them. `crates/pluto-ext/wit/browser.wit` is the contract
    (package `pluto:browser@0.10.0`, world `browser-extension`,
    imports `tabs` + `ui`, exports `on-load` / `on-ui-event`);
    the sketch's recursive `widget` variant cannot be expressed
    in WIT, so the first slice uses a flat node list (root index
    + children indices, validated: empty tree, non-container
    root, out-of-range child, cycle, and >512 nodes are all
    rejected). Manifests are Ed25519-signed (`manifest.toml` +
    `signature`, payload sha256(wasm) || name || version || id ||
    permissions); unsigned, tampered, or unknown-permission
    extensions are refused at load. `crates/pluto-ext-sdk` is the
    guest SDK (`Widget` builders + `Extension` trait +
    `register_extension!` macro; the macro expands at the guest
    call site because `wit_bindgen::export!` is private to the
    crate that ran `generate!`). The sample extension
    (`crates/pluto-ext-sample`, TabCounter: active tab title+URL,
    a counter, Increment/Reset buttons) loads end to end:
    terminal `ext load <dir>`, `ext popup <id>` renders the tree
    as native libcosmic widgets in a chrome popup, clicks
    round-trip through `on-ui-event` with fuel refilled first and
    re-render (`ext click <id> <widget>`). 11 host integration
    tests + 1 browser round-trip test. Still out: background
    workers, content scripts, DOM API, storage/http permissions,
    distribution (no store, no auto-update).
  - **Why Wasm, not native libraries**: Rust has no stable ABI, so
    loading compiled .so/.dll plugins breaks across compiler
    versions. Wasm is the universal, sandboxed plugin target (the
    shape Zed and Zellij use).
  - **Runtime**: embed wasmtime (Bytecode Alliance, Rust) as the
    extension host, with fuel consumption / epoch interruption so a
    buggy extension cannot freeze a thread, plus per-extension
    memory limits.
  - **Contract (.wit)**: the browser's extension APIs are defined
    in WIT files (`wit/browser.wit`, package
    `pluto:extension@0.10.0`); `wasmtime::component::bindgen!`
    generates strongly typed Rust host traits, and extension authors
    get generated bindings in Rust, JS, Python, or C. Resource
    types give extensions opaque handles to stateful objects (tabs,
    requests) instead of raw pointers. The top-level world is
    `browser-extension`: it imports `tabs` and `ui`, and exports
    `on-load` / `on-ui-event` for the browser to call into the
    extension.
    ```wit
    package pluto:extension@0.10.0;

    interface tabs {
        record tab-info {
            id: u64,
            url: string,
            title: string,
            active: bool,
        }

        // Host functions called by the extension
        get-active: func() -> option<tab-info>;
        create: func(url: string) -> result<tab-info, string>;
    }

    interface ui {
        // Declarative UI nodes for popups/sidebars
        variant widget {
            column(list<widget>),
            row(list<widget>),
            text(string),
            button(button-props),
            text-input(input-props),
        }

        record button-props {
            id: string,
            label: string,
        }

        record input-props {
            id: string,
            placeholder: string,
            value: string,
        }

        // Extension pushes a new UI tree to the browser chrome
        render-popup: func(root: widget);
    }

    // The top-level world every extension targets
    world browser-extension {
        import tabs;
        import ui;

        // Guest functions exported by the extension for the browser to call
        export on-load: func();
        export on-ui-event: func(component-id: string, event-type: string, payload: string);
    }
    ```
  - **Host setup**: one `wasmtime::Store` per extension holding its
    `ExtensionState` (extension id, `WasiCtx`, `ResourceTable`, and
    an `mpsc::Sender<BrowserCommand>` back to the browser/UI
    thread). `bindgen!` generates the `tabs::Host` / `ui::Host`
    traits; the host implements them by sending commands (e.g.
    `CreateTab`, `UpdateExtensionUi`) over the channel, never by
    sharing mutable state.
  - **Capability-based security (WASI)**: extensions run with zero
    ambient authority — no filesystem, network, or OS access by
    default. The extension declares permissions in its
    `manifest.toml` (e.g. storage, tabs, http-request); the host
    links only the approved interfaces into that extension's
    `Store`, and builds a locked-down `WasiCtx` (no
    filesystem/network unless granted).
  - **Execution contexts**: background workers are long-lived or
    event-driven Wasm instances on a dedicated async runtime
    (tokio), talking to the browser core over typed message
    channels (`tokio::sync::mpsc`). Content scripts get DOM access
    two ways: a constrained, WIT-defined DOM/CSS selector API
    straight from Pluto's own layout/DOM tree (fast, no JS
    serialization), or Wasm injected alongside the page's rquickjs
    engine via wasm-bindgen bindings.
  - **Extension UI — declarative native widgets, not web views**:
    when the user clicks the extension icon, the host calls the
    extension's `on-popup-open`; the extension builds a `Widget`
    tree and pushes it with `ui::render-popup`; the host maps the
    tree to native libcosmic/iced widgets in `view()` and dispatches
    user events back through `on-ui-event` (refilling fuel first),
    so the extension can re-render with updated state. Native over
    web views because: instant startup (<1 ms, just an enum tree
    across the boundary, vs 20–100 ms to spin up a DOM/CSS/JS
    pipeline per popup), negligible memory (shares the main window's
    wgpu surface and font cache, vs megabytes per popup), and full
    visual cohesion (inherits theme, dark/light mode, spacing,
    typography) — at the cost of layout flexibility (only the widget
    primitives in the .wit file). Escape hatch for custom graphics:
    a `Canvas(width, height, list<u8>)` or `Svg(string)` widget
    variant pushing raw RGBA buffers or vector paths straight to a
    wgpu texture — no full web view needed.
  - **Packaging & distribution**: one signed archive holding a
    single .wasm component binary plus `manifest.toml` (or the
    manifest embedded as a custom Wasm section). Extensions compile
    to `wasm32-wasip2`, so one binary runs identically on Linux,
    macOS, and Windows.
  - **Guest SDK (`pluto-ext-sdk`)**: extension authors never touch
    raw WIT bindings. The SDK crate bundles the WIT file and runs
    `wit_bindgen::generate!` privately inside itself; per-instance
    state lives in a thread-local `RefCell` (Wasm components are
    single-threaded per instance, so zero locking overhead); a
    `#[pluto_ext::main]` procedural macro (or a
    `register_extension!` declarative macro) implements the raw WIT
    `Guest` trait and forwards calls to the developer's struct,
    which implements an Elm-inspired `Extension` trait (`on_load`,
    `on_event`, `view`, `on_ui_event`). After `on_ui_event` or
    `on_event` finishes, the SDK glue automatically calls `view()`
    and pushes the updated `Widget` tree across the boundary via
    `ui::render_popup` — authors never call render functions
    themselves. What an author writes:
    ```rust
    use pluto_ext_sdk::prelude::*;

    #[derive(Default)]
    struct WordCounter {
        count: usize,
    }

    impl Extension for WordCounter {
        fn on_load(&mut self) {
            // Subscribe to page navigation events
            events::subscribe(EventTopic::PageLoaded);
        }

        fn on_event(&mut self, event: BrowserEvent) {
            if let BrowserEvent::PageLoaded { tab_id } = event {
                if let Some(doc) = dom::document(tab_id) {
                    let text = doc.query_selector("body")
                        .map(|el| el.inner_text())
                        .unwrap_or_default();
                    self.count = text.split_whitespace().count();
                }
            }
        }

        fn view(&self) -> Widget {
            Column::new()
                .push(Text::new(format!("Page word count: {}", self.count)))
                .push(Button::new("reset", "Reset Counter"))
                .into()
        }

        fn on_ui_event(&mut self, id: &str, _kind: UiEventKind) {
            if id == "reset" {
                self.count = 0;
            }
        }
    }

    // Expands to the raw WIT `Guest` implementation + `wit_bindgen::export!`
    pluto_ext_sdk::register_extension!(WordCounter);
    ```
  - **Page / DOM interaction (`wit/dom.wit`)**: never serialize a
    whole DOM tree across the boundary — use WIT resource types.
    A resource is an opaque handle (a u32 index in the host's
    `wasmtime::component::ResourceTable`); the DOM nodes stay in
    the browser engine's memory and the extension only holds
    handles and invokes methods on them.
    ```wit
    interface dom {
        // Opaque handles to live host-side DOM objects
        resource document {
            query-selector: func(selector: string) -> option<element>;
            query-selector-all: func(selector: string) -> list<element>;
            create-element: func(tag: string) -> element;
        }

        resource element {
            tag-name: func() -> string;
            get-attribute: func(name: string) -> option<string>;
            set-attribute: func(name: string, value: string);
            inner-text: func() -> string;
            set-inner-text: func(text: string);
            append-child: func(child: borrow<element>);
            remove: func();
        }

        // Entry point gated by activeTab or host permissions
        get-document: func(tab-id: u64) -> result<document, string>;
    }
    ```
    Host-side safety: stale-handle protection — when a user
    navigates away or a node is collected by the layout engine,
    the host removes/invalidates the `ResourceTable` entry, and the
    host resource struct holds a `Weak` pointer or generational
    arena key (`slotmap::DefaultKey`), so calling a method on a
    dead node safely returns a no-op or error instead of crashing.
    Automatic cleanup — when the extension drops an `Element`
    handle, the Component Model invokes `HostElement::drop` on the
    host and frees the handle. Batched mutations — `set_inner_text`
    / `append_child` queue onto the tab's layout/style invalidation
    pipeline, so taffy layout and the wgpu render pass recalculate
    only once per frame.
  - **Extension lifecycle & storage**: extensions are event-driven
    actors, not always-on processes, so startup stays fast and idle
    memory stays low.
    - **Per-extension key-value storage (`wit/storage.wit`)**: no
      direct WASI filesystem access for settings (path traversal
      risk, cluttered directories) — a dedicated, quota-enforced
      interface backed by an embedded Rust database (redb, sled,
      or a SQLite table partitioned by `extension_id`).
      ```wit
      interface storage {
          get: func(key: string) -> result<option<list<u8>>, string>;
          set: func(key: string, value: list<u8>) -> result<_, string>;
          remove: func(key: string) -> result<_, string>;
          clear: func() -> result<_, string>;
      }
      ```
      Quota enforced in `storage::Host` (track bytes per
      `extension_id`, e.g. 5 MB cap for standard extensions)
      before writing to disk. The SDK wraps get/set with generic
      `storage::get_json<T>()` / `storage::set_json<T>()` using
      serde, so developers store typed Rust structs directly.
    - **Event subscriptions & wake-up lifecycle**: no polling
      loops. Extensions declare static wake-up triggers in
      `manifest.toml` (e.g. `events = ["page-loaded",
      "url-match:https://github.com*"]`) and can also call
      `events::subscribe(...)` at runtime. The host keeps a central
      `HashMap<EventTopic, Vec<ExtensionId>>` dispatcher; when a
      tab finishes loading or a network request fires it checks
      which extensions subscribe to that topic (and that their
      manifest permissions allow that URL/domain), then dispatches
      `bindings.call_on_event` if the extension's Store is warm.
      Hibernation: an extension with no event in 60 seconds and no
      open popup has its `wasmtime::Store` dropped to reclaim RAM;
      only its compiled `wasmtime::Component` stays cached in
      memory, and re-instantiating a pre-compiled component takes
      ~50 microseconds, so it is rebuilt on demand when a
      subscribed event fires.
  - **Packaging & manifest schema (`.plutoext`)**: distribute
    extensions as a single-file signed archive — a deterministic
    `tar.zst` (Zstandard-compressed tarball) or ZIP containing
    `manifest.toml`, `extension.wasm`, static assets (icons), and a
    detached cryptographic signature. `manifest.toml` uses strict
    serde deserialization (`#[serde(deny_unknown_fields)]`) so
    malformed manifests fail fast at install time.
    ```toml
    [extension]
    id = "org.example.word-counter" # Reverse-DNS unique identifier
    name = "Word Counter"
    version = "0.1.0"
    sdk_version = "0.1"              # Checked against host WIT compatibility
    entry = "extension.wasm"

    [permissions]
    # Coarse capabilities linked into the Wasmtime Linker
    capabilities = ["tabs", "storage", "dom"]

    # Fine-grained URL patterns (enforced by the host before dispatching events/DOM handles)
    hosts = [
        "https://*.wikipedia.org/*",
        "https://github.com*"
    ]

    # Declarative wake-up triggers (allows cold-booting hibernated extensions)
    [triggers]
    events = ["page-loaded", "toolbar-click"]
    network_filter = true
    ```
    Permission prompts & runtime enforcement, in two layers:
    install-time grants and runtime checks. Linker-level gating —
    if `"tabs"` is not in capabilities,
    `pluto::extension::tabs::add_to_linker` is never called, so the
    extension literally cannot import or invoke tab functions.
    Host-pattern guard — even with `"dom"` linked,
    `dom::get-document(tab_id)` checks the tab's current URL
    against the user-approved hosts glob list (e.g. the `globset`
    crate) before returning a `Document` handle. Install prompts
    group raw capabilities into plain-English risk tiers (e.g.
    `"dom"` + `hosts = ["<all_urls>"]` becomes "Read and modify
    data on all websites"). Cryptographic signing (ed25519-dalek):
    compute a BLAKE3 hash over the canonical concatenation of
    `manifest.toml` + `extension.wasm` + `assets/`; store
    `signature.ed25519` (64-byte signature + 32-byte publisher
    public key) inside the bundle; verify the signature at load,
    before `wasmtime::Component::from_binary`, against either a
    trusted extension-store public key or a user-pinned developer
    key (sideloaded extensions).
  - **Network interception — zero-stall pipeline**: never call into
    a Wasm sandbox synchronously on every HTTP request — two tiers.
    Tier 1, declarative rule engine (zero Wasm overhead): for
    ad-blockers and tracker blockers, extensions register static
    filter rules (EasyList/uBlock-style) via a WIT call on startup;
    the network stack (hyper + rustls) evaluates them natively in
    Rust (compiled Aho-Corasick / regex automata) in nanoseconds
    without waking Wasm. Tier 2, dynamic Wasm interception
    (`wit/network.wit`): when an extension must rewrite headers,
    redirect URLs, or inspect payloads, an async `on-request` hook
    with strict timeouts.
    ```wit
    interface network {
        record request-meta {
            id: u64,
            url: string,
            method: string,
            resource-type: string, // "document", "script", "image", "fetch"
            headers: list<tuple<string, string>>,
        }

        variant intercept-action {
            allow,
            block,
            redirect(string),
            modify-headers(list<tuple<string, string>>),
        }

        // Extension registers URL patterns it wants to dynamically inspect
        register-interceptor: func(url-patterns: list<string>) -> result<_, string>;
    }
    ```
    Preventing page-load stalls: pre-filtering — only invoke Wasm
    if the request URL matches the registered `url-patterns` and
    the extension's manifest `hosts` permissions. Strict fuel +
    wall-clock timeout — wrap `bindings.call_on_request(...)` in a
    15 ms `tokio::time::timeout` alongside a tight wasmtime fuel
    cap; if an extension hangs or exceeds 15 ms, cancel the future
    and fall back to `InterceptAction::Allow` (or a user-configured
    fail-closed mode) so browsing stays snappy.
  - **Cross-extension & web-page messaging**: Wasm components are
    completely memory-isolated from web pages and from each other,
    so all communication flows through structured,
    capability-checked message brokers on the host. Web page ↔
    extension bridge (`window.pluto`): pages are untrusted and must
    never access extension APIs directly. When a tab loads a URL
    matching an extension's `hosts` permission and the extension
    declares `page_bridge = true`, rquickjs injects a frozen global
    helper into the page context
    (`window.pluto.sendMessage("org.example.wallet",
    { type: "CONNECT_REQUEST" })`); the host serializes the JS
    object into a safe intermediate format (JSON or CBOR — never raw
    JS object references), enforces a max payload size (256 KB),
    and passes `(sender_origin, payload_bytes)` into the
    extension's exported `on-page-message` WIT function; the
    extension explicitly checks `sender_origin` before returning a
    response. Cross-extension messaging (`wit/ipc.wit`): extensions
    expose modular services to each other (e.g. a password manager
    providing credentials to a form-filler) without tight coupling.
    ```wit
    interface ipc {
        record message-envelope {
            sender-id: string,
            topic: string,
            payload: list<u8>,
        }

        // Send a request to another installed extension and await its reply
        request: func(target-ext-id: string, topic: string, payload: list<u8>) -> result<list<u8>, string>;
    }
    ```
    Allow-list security: `manifest.toml` specifies
    `accept_ipc_from = ["org.example.trusted-ext"]` (or `"*"` for
    public service extensions); the host's `ipc::Host::request`
    checks the allow-list before routing the bytes across
    `tokio::sync::oneshot` channels between the two extension
    actors.
  - **Workspace scaffolding (`pluto-extensions/`)**: a separate
    multi-crate workspace so the shared .wit contract is the single
    source of truth for host and guests.
    ```
    pluto-extensions/
    ├── Cargo.toml                  # Workspace root
    ├── wit/
    │   └── browser.wit             # Shared WIT contract
    ├── crates/
    │   ├── pluto-ext-host/         # Embedded into your browser binary (Wasmtime + ResourceTable)
    │   ├── pluto-ext-sdk/          # Published crate for extension authors (wit-bindgen + macros)
    │   └── pluto-ext-cli/          # CLI tool (`cargo install pluto-ext`)
    └── examples/
        └── word-counter/           # Sample extension compiling to `wasm32-wasip2`
            ├── Cargo.toml
            ├── manifest.toml
            └── src/lib.rs
    ```
    Root `Cargo.toml`: workspace resolver 2, members
    `crates/pluto-ext-host`, `crates/pluto-ext-sdk`,
    `crates/pluto-ext-cli`, `examples/word-counter`; workspace
    dependencies wasmtime 27.0 (`component-model`, `async`),
    wasmtime-wasi 27.0, wit-bindgen 0.36, tokio 1.41 (`full`),
    serde 1.0 (`derive`), toml 0.8, ed25519-dalek 2.1
    (`rand_core`), blake3 1.5. The SDK keeps raw
    `wit_bindgen::generate!` private and exposes the `Extension`
    trait plus the `register_extension!` macro (thread-local
    `RefCell` instance, `Guest` impl forwarding `on_load` /
    `on_ui_event` with automatic `render_popup` re-render). Example
    extension crates compile as `cdylib` so rustc outputs a Wasm
    component for `wasm32-wasip2`:
    ```toml
    [package]
    name = "word-counter"
    version = "0.1.0"
    edition = "2021"

    [lib]
    crate-type = ["cdylib"]

    [dependencies]
    pluto-ext-sdk = { path = "../../crates/pluto-ext-sdk" }
    ```
  - **Developer tooling (`pluto-ext` CLI)**: one CLI for
    scaffolding, cross-compilation, signing, and live reloading.
    `pluto-ext new <name>` generates a ready-to-build folder
    (`Cargo.toml` with `crate-type = ["cdylib"]`,
    `.cargo/config.toml` defaulting `build.target =
    "wasm32-wasip2"`, `manifest.toml`, starter `src/lib.rs`).
    `pluto-ext build --release` runs `cargo build --target
    wasm32-wasip2 --release`, validates `manifest.toml` against the
    strict schema, and strips debug symbols (`wasm-tools strip`).
    `pluto-ext pack --key developer.pem` hashes manifest +
    extension.wasm with blake3, signs with ed25519-dalek, writes
    `signature.ed25519`, and bundles deterministically into
    `dist/<id>-<version>.plutoext` (tar.zst). `pluto-ext dev`
    (hot-reload) watches `src/` and `manifest.toml` via the `notify`
    crate, recompiles on save, and sends a local IPC message over a
    Unix domain socket (`~/.pluto/dev.sock`) to the running browser;
    state-preserving reload — before swapping the
    `wasmtime::Component`, the host calls an optional
    `serialize-state: func() -> list<u8>` export on the old
    instance, instantiates the new binary, and passes the bytes into
    `restore-state: func(data: list<u8>)`, so popup UI state
    survives code edits.
  - **Security hardening & threat model**: Wasm's memory sandbox
    alone does not cover denial-of-service, spoofing, or
    side-channel vectors from untrusted extensions.
    - **Memory exhaustion** (extension allocates `Vec<u8>` in a
      loop): implement `wasmtime::ResourceLimiter` on every `Store`
      to cap linear memory (32 MB per extension) and table growth;
      `memory_growing` returning false triggers a clean Wasm trap
      instead of an OS OOM kill.
    - **CPU starvation / infinite loops** (`loop {}` inside
      `on-request` or `on-load`, hanging a Tokio worker): enable
      `config.epoch_interruption(true)` alongside
      `consume_fuel(true)`; a lightweight background timer thread
      increments the engine epoch every 10 ms, and each `Store`
      gets an epoch deadline (2 ticks = 20 ms max slice).
    - **UI spoofing / clickjacking** (a popup mimicking the
      browser's master password prompt or URL bar): render extension
      popups strictly inside a sandboxed, visually distinct popover
      container with a non-removable header bar displaying the
      extension's verified name, icon, and publisher badge; never
      allow extensions to position floating overlays outside their
      assigned viewport bounds.
    - **Timing side-channels (Spectre / cache)** (high-resolution
      timers measuring cross-origin network or memory latency):
      provide a coarsened, jittered clock in the WASI time provider
      (100 microsecond resolution + random jitter) unless the user
      explicitly grants a high-precision-timing permission.
    - **Resource handle flooding**
      (`dom::query_selector_all("*")` in a loop without dropping
      handles): cap the maximum active entries in each extension's
      `ResourceTable` (4,096 live handles); reject further handle
      allocations with `Err("Resource limit exceeded")` until the
      guest drops existing handles.
  - **Reference extension — web archiver ("Archive Vault")
    (Joel, 2026-11-28)**: a first-party reference extension for the
    native Wasm extension system above, paired with a self-hosted
    companion server. Unlike a traditional crawler that re-fetches a
    URL from scratch (missing paywalled, authenticated, or
    JS-rendered content), the extension captures the live, post-JS
    DOM directly from the browser — the exact state of the page on
    screen — runs the "fat reducer" optimizer in Wasm, and streams
    the compact snapshot to the Vault for permanent storage. It
    depends on the extensions host (pluto-ext-host + the
    `page-snapshot` WIT interface below), so it lands after the
    extension system itself. Design only — no implementation yet.
    - **Extension UI (pluto-ext-sdk, native libcosmic popover)**:
      the Archive Page toolbar icon opens a native popover with
      presets and a live size estimator. Presets (row of buttons):
      Lossless (100%) — keeps original PNG/JPEG/WebP files, full
      CSS, and raw HTML (legal/reference receipts); Balanced (75%)
      — minifies HTML/CSS, strips unused CSS rules, strips EXIF,
      re-encodes images to WebP at quality 75 (cuts page size
      ~60–70% with no visible quality loss); Ultra-Slim /
      Text-First (30%) — downscales images to 800px max width,
      quality 30, strips web fonts (`@font-face`), removes
      `<video>`/`<iframe>` embeds (thousands of articles on low
      storage). Image quality slider (10–100) fine-tunes
      compression and switches the active badge to "Custom".
      Feature toggles: strip unused CSS (selectors not matching
      the current DOM), remove tracking scripts & ads (strips
      `<script>` tags before saving, so archived pages are static,
      safe, and instant to load), embed assets inline (packs
      everything into a single standalone `.html` file with `data:`
      URIs, versus sending separate deduplicated blobs to the
      server). Action button "Save Snapshot" with a live preview
      badge (e.g. `Estimated: 4.8 MB → 620 KB`).
    - **"Fat reducer" & optimization pipeline (inside Wasm,
      `wasm32-wasip2`)**: pure-Rust passes run in memory before
      upload. (1) Live DOM snapshot (`wit/dom.wit`): ask the host
      to serialize the active tab's live DOM — dynamic JS-rendered
      content and computed input states included — along with the
      already-cached bytes of its stylesheets and images, avoiding
      duplicate network downloads; strip all `<script>` tags,
      `on*` event attributes, and `<link rel="preload">` hints so
      the archived page is 100% static and cannot phone home
      later. (2) CSS tree-shaking & minification (lightningcss):
      parse all `<style>` blocks and external `.css` files, filter
      out `@media print`, unused `@font-face` rules (if toggled),
      and selectors that match no element in the captured DOM, then
      minify whitespace and hex colors. (3) HTML minification
      (minify-html): collapse whitespace, strip HTML comments,
      remove redundant quotes/closing tags. (4) Image fat reducer
      (`image` + `webp` / `ravif`): for every `<img>` and CSS
      background-image — decode the raster bytes, resize if width
      > max_width (1600px in Balanced, 800px in Ultra-Slim),
      re-encode to WebP (fast) or AVIF (smallest) at the slider's
      quality, keep whichever is smaller
      (`compressed.len() < original.len()`), and rewrite the
      `<img src="...">` attribute to point at the optimized blob.
    - **Self-hosted Rust backend ("Archive Vault")**: a
      lightweight single-binary server (axum + tokio) for a home
      server, NAS, or VPS. Content-addressed blob store
      (cross-page deduplication): hash every image and stylesheet
      with BLAKE3, store assets on disk as
      `blobs/<blake3_prefix>/<blake3_hash>.zst` — 50 archived pages
      from the same blog share one copy of the site logo, fonts,
      or CSS framework. Metadata & full-text search: SQLite (sqlx
      or rusqlite) stores snapshot records (id, url, title,
      captured_at, preset_used, original_bytes, saved_bytes,
      html_blob_hash); Tantivy (pure-Rust Lucene alternative)
      indexes the extracted plain text of every archived page for
      millisecond search across the whole offline archive, with
      fuzzy matching and snippet highlighting. Built-in replay
      viewer: serves archived pages back at
      `http://vault.local/<snapshot_id>` with a strict
      Content-Security-Policy (`default-src 'none'; img-src 'self'
      data:; style-src 'self' 'unsafe-inline';`) — archived pages
      can never execute rogue scripts or leak requests to the live
      web.
    - **Host WIT additions (`wit/archive.wit`)**: one
      resource-reading interface on pluto-ext-host, so the
      extension can grab already-downloaded subresources from the
      browser's memory cache without re-fetching them over the
      network.
      ```wit
      interface page-snapshot {
          record captured-asset {
              url: string,
              mime-type: string,
              data: list<u8>,
          }

          record raw-snapshot {
              url: string,
              title: string,
              serialized-html: string,
              assets: list<captured-asset>,
          }

          // Grabs live DOM HTML + cached images/CSS from the active tab
          capture-tab: func(tab-id: u64) -> result<raw-snapshot, string>;
      }
      ```
    - **Staged build order** (three parts, in dependency order):
      (1) the browser host `capture-tab` implementation (serialize
      the live DOM tree, pull cached assets from memory); (2) the
      pluto-ext archiver extension (quality-slider UI,
      lightningcss/minify-html passes, image compressor); (3) the
      self-hosted axum archive server (BLAKE3 deduplicated blob
      store, SQLite schema, Tantivy full-text search).
- **Done criteria**: Pluto safely isolates cross-origin sites, blocks
  trackers natively, manages downloads/bookmarks, passes core security
  & Web Platform Test (WPT) suites, and loads a signed .wasm
  extension in a fuel-limited, permission-gated sandbox whose popup
  renders as native widgets.

### Milestone 11: Built-in WireGuard VPN (Joel, 2026-11-24)

Goal: a VPN inside the browser, no separate app — one toggle, all of
Pluto's traffic through the tunnel.

- **New crate `pluto-vpn`**: userspace WireGuard (boringtun is the
  likely shape — pure Rust, no Chromium/Firefox/WebKit code; kernel
  WireGuard via netlink is the alternative to settle at research
  time). The tunnel is a transport under pluto-net, not a second
  network stack: when the VPN is on, every request and every DNS
  lookup goes through it.
- **Keys & endpoints**: per-profile keypair, stored in the profile
  dir (0600, OS keyring when one is available). Servers and keys are
  Joel-supplied and never committed to the repo.
- **Fail closed**: if the tunnel drops, traffic stops — nothing
  leaks out direct. No kill-switch bypass, no "reconnect in the
  clear".
- **UI**: a toggle in the bottom-right corner of the loading status
  navbar (the status bar at the bottom of the window), showing
  on / off / connecting, plus a server picker.
- **Research first**: a research stage on the VPN design (boringtun
  vs kernel, kill-switch shape, DNS-leak tests, key storage) before
  application, following the usual research-then-apply pattern.
- **Done criteria**: toggle on → all traffic and DNS through the
  tunnel and the exit IP changes; toggle off → direct; tunnel
  drop → no traffic at all until it is back or the toggle is off.

### Milestone 12: Porn Mode (Joel, 2026-11-24)

Goal: the private mode — it replaces incognito/private mode
entirely; there is no separate private mode. Security and privacy
are the mode's core features, not add-ons.

- **Activation relaunches the browser**: porn mode restarts Pluto
  with the M11 VPN turned on and an ephemeral profile — no history
  saved, no cookies/cache written to disk, all storage in-memory
  and wiped on exit (depends on M5 storage work).
- **Auto-mute**: every video is muted by default the moment it
  loads (depends on the M8 media pipeline).
- **Ad blocking on, special list**: the M10 blocker runs with an
  extra porn ad-blocking list on top of the normal lists.
- **Panic key combo** (exact keys TBD by Joel): instantly swaps the
  viewport to a fake work screen — a fake spreadsheet, or a fake
  Zoom call (a video of a Zoom conference call; the video variant
  depends on M8 playback, a static mock comes first).
- **Own homepage**: in porn mode the homepage is a grid of cards
  featuring the top 20 adult sites to visit. The 20 sites are
  Joel's list (TBD by Joel — not picked here).
- **Titlebar**: while porn mode is on, the browser reports as
  "PornBrowser" in the titlebar; switching porn mode off restores
  "Pluto".
- **Research first**: a research stage once M11 lands (VPN shape,
  ephemeral-profile shape, panic-screen shape), before application.
- **Done criteria**: relaunch → VPN on, zero history/cookies/cache
  on disk after exit, videos muted, porn list active, panic combo
  shows the fake work screen, homepage is the 20-site grid,
  titlebar reads "PornBrowser" until the mode is switched off.
