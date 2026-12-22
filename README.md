# Pluto

Pluto is a web browser written from scratch in Rust. No Mozilla code, no
Google code, no Apple code — no Servo, no Chromium, no WebKit. Every line
of the engine is written originally for Pluto: its own HTML tokenizer and
WHATWG tree builder, its own CSS parser and cascade, its own layout,
paint, networking, JavaScript bindings, and IPC. It is built in mind
for the cosmic desktop: the shell is libcosmic, pages render through
wgpu, and the engine is embeddable in other Rust apps (see
[Embedding](#embedding-pluto-in-another-app)).

Current version: **0.10.60** (DDG IntersectionObserver fix — observer
wrapper copies native registry id and inherits __pluto_* helpers through
the ctor chain, spec prototype surface guaranteed; matchMedia
mediaFeature JS/CSS evaluator agreement; top-level Error.stack kept in
console/rejection reports; corpus text_sample for bot-wall
classification and honest engine labelling; tok-js arena 448 MiB).
Previous: 0.10.59 tok-js complete-Math JIT intrinsics (host shim libm
ids 13–24).
Pluto is under active
development and is not yet a daily-driver browser — see
[Honest limits](#honest-limits) before relying on it.

## Goals

- **Fast.** Pages render through a wgpu display list with glyph and
  image atlases, style and layout run in parallel where the design
  allows, and the network layer pools connections per origin. The bar
  for "done" on real sites is 60+ FPS scrolling and clicking. (Not met
  everywhere yet: layout on heavy pages is still 100 ms+ — see limits.)
- **Robust.** The parser recovers from malformed HTML the way the
  WHATWG spec says to (it passes 99.6% of the html5lib tree-construction
  corpus); a failed fetch renders an error page, never a blank window;
  a renderer that dies must not take the browser with it.
- **Rust, end to end.** Memory safety from the language, not from a
  sandbox bolted on afterwards — and then a sandbox anyway (see
  Security below).
- **Independent.** Pluto shares no code with Google, Apple, or Mozilla
  projects. It builds on Rust libraries (hyper, rustls, rquickjs, wgpu,
  taffy, cosmic-text, libcosmic) and on web standards text — never on
  another browser's code.
- **Embeddable.** The GUI is split from the engine. `pluto-embed` +
  `pluto-engine` host a page view in any Rust app with no libcosmic or
  iced in the dependency graph; the libcosmic shell is one consumer
  among equals.

## Build and run

```sh
git clone https://github.com/infektedpc/pluto.git
git clone https://github.com/Erinsahootie/tok-js.git
git clone https://github.com/Erinsahootie/tok-lang.git
cd pluto
cargo run --release -p pluto-browser
```

Pluto's default page-JS engine is tok-js, compiled at build time
by tokc, so the three checkouts sit side by side
(`Workspace/{pluto,tok-js,tok-lang}`) and the build finds the
siblings itself — no environment variables needed. Checkouts
elsewhere: set `TOK_JS_DIR=/path/to/tok-js` and
`TOKC=/path/to/tok-lang/tokc.py` to override discovery. If a
checkout is missing, the build error lists every path tried and
the exact clone commands.

Release is recommended for browsing real sites; a debug build works but
is noticeably slower on heavy pages.

- Toolchain: stable Rust 1.99+ (`cargo` on `PATH`; install via
  https://rustup.rs if it's missing). The workspace is edition 2024.
  First build downloads the dependency tree including the libcosmic git
  pin, so allow a few minutes and a network connection.
- System libraries: the libcosmic/Wayland/X11 stack. If a build error
  names a missing system library, that's the one to install.
- No libclang needed: `pluto-js` uses rquickjs with pre-generated
  bindings (the `bindgen` feature was dropped during bootstrap).
- Clones are plain git — three sibling repos, no submodules.

The window opens with tabs in the header bar (client-side decorations,
always — Pluto draws its own frame, record 131), a nav bar (Back /
Forward / Reload / address bar / bookmark star / menu), a loading glow
on the address bar, and a status line. A new tab opens with an empty
address bar, ready to type; a bare host works (`example.com` becomes
`https://example.com`), plain `http://` loads normally, and text that
isn't a URL goes to the default search engine, DuckDuckGo. A failed
fetch renders an error page instead of a blank window. Bookmarks,
history, cookies, and settings persist across restarts in the profile
directory (`~/.config/pluto/`).

## What's built

- **Tabs**: one sandboxed renderer process per tab, shrinking tab strip
  with scroll arrows, title fade, hover preview with a real page
  thumbnail, site favicons, frozen-tab restore, per-tab zoom
  (25%–500%, persisted per origin).
- **Navigation & chrome**: Back/Forward, find-in-page (Ctrl+F, match
  count, match-case / whole-word), bookmarks, history with substring
  search, downloads panel, `about:settings`, reverse-scrolling toggle,
  draggable page scrollbar styled to match libcosmic's.
- **Engine**: streaming HTML parse (first paint before the document
  finishes arriving), CSS with flex/grid, positioning, transforms,
  transitions/animations, `@font-face`; inline SVG and 2D canvas;
  images (PNG/JPEG/WebP/GIF, `srcset`/`<picture>`, animated GIF);
  audio/video playback; forms with constraint validation.
- **JavaScript**: QuickJS-NG via rquickjs, ES2020, one realm per tab,
  modules, `fetch`, WebSocket, `EventSource`, Mutation/Resize/
  Intersection observers, History API, Web Components
  (`customElements`) and Shadow DOM (open/closed roots, slots, style
  encapsulation, event retargeting), `crypto.getRandomValues` /
  `randomUUID` / `crypto.subtle` (symmetric first slice), and
  dedicated Web Workers (classic + module, structured-clone
  messaging, `importScripts`, worker `fetch`), service workers
  (register/install/activate, fetch interception, persisted Cache
  Storage), and IndexedDB (object stores, indexes, transactions,
  cursors, per-origin profile persistence; page, worker, and
  service-worker realms), WebGL 1.0 (record 170: real
  GLSL ES 1.00 shaders, buffers/textures/framebuffers on wgpu,
  compositing through the same canvas bitmap path as 2D), and
  `TextEncoder`/`TextDecoder` (record 173: full WHATWG label
  table via `encoding_rs`, `fatal`/`ignoreBOM`/streaming decode;
  page, worker, and service-worker realms), and import maps
  (record 174: `<script type="importmap">` with scopes and
  prefix mappings, so bare specifiers like `react` resolve).
- **DevTools**: console + REPL, DOM/style inspector with pick and
  highlight, matched rules with live CSS overrides, network waterfall,
  and a terminal (also reachable from the external `pluto` CLI).
- **Content blocking**: native EasyList/EasyPrivacy-compatible engine —
  network rules, cosmetic element hiding, scriptlets, procedural
  `:upward()`/`:remove()`, `:style()` rules, `$redirect` resources,
  per-site toggles and stats.
- **Extensions**: native Wasm only — no Chrome/Firefox WebExtension
  support, ever. Extensions are wasmtime components with Ed25519-signed
  manifests, capability-gated `tabs`/`ui`/`archive` imports, fuel
  and memory limits, and popups rendered as native widgets. The
  TabCounter sample and the Pluto Archiver ship as signed fixtures:
  the archiver captures the live (post-JS) DOM of the active tab —
  permission-gated, stylesheet assets from memory, no refetch —
  and posts it to the local vault (`pluto-vault/`, 127.0.0.1:8420,
  systemd `--user` unit included; `post-json` is loopback-only).
  Background workers, content scripts, and distribution are not
  built yet.
- **Networking**: HTTP proxies from the environment
  (`HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY`, curl
  rules; CONNECT tunnels for https/wss, absolute-form for
  http, basic auth; record 174), `SSL_CERT_FILE` CA bundles
  added to the compiled-in Mozilla roots, and a switchable
  User-Agent (toolbar User Agent Switcher extension:
  Chrome/WebKit/Firefox/Safari/Edge profiles per OS, Desktop
  and Mobile menus, per-domain override, random mode;
  `navigator.userAgent`, the wire header and `Sec-CH-UA`
  client hints always move together).
- **Spatial canvas mode**: first slice — the mode switch only (menu
  entry, `canvas open|close`, Escape to leave). Nodes and dragging are
  not built yet.

## Embedding Pluto in another app

Two crates, plus wgpu, and your own windowing — no `pluto-browser`, no
libcosmic, no iced:

- **`pluto-embed`** — the host-facing boundary. `EmbedView` is the
  control surface for one page view (`navigate`, `resize`, `input`,
  `set_scroll`, `set_visible`, `set_focused`, `set_dark_theme`,
  `shutdown` — all fire-and-forget). `EmbedEvent` is what the engine
  tells the host: frame ready, navigation committed, load
  progress/failure, title and favicon changes, window-open requests,
  renderer crashed. `Frame` + `EmbedRenderer` draw a frame into a
  wgpu texture view the host provides.
- **`pluto-engine`** — the factory and everything engine-side:
  `headless::HeadlessTab` spawns a worker and implements `EmbedView`
  (with a `next_embed_event` stream); `renderer::run_tab` runs the
  sandboxed per-tab renderer process for hosts that want the full
  process model; the network broker and profile live here too.

One host obligation comes with the process model: the renderer child
is your own binary re-executed with `--renderer <fd>`, so `main` calls
`run_renderer_child_if_requested` first and exits with its code when
present. Hosts using only the in-process `HeadlessTab` may skip it, at
the cost of the sandbox.

```rust
use pluto_embed::{EmbedEvent, EmbedView};

fn main() {
    // Renderer-child dispatch first, before any GUI setup.
    if let Some(code) = pluto_engine::run_renderer_child_if_requested() {
        std::process::exit(code);
    }

    let mut view = pluto_engine::headless::HeadlessTab::spawn();
    view.resize(1024.0, 768.0);
    view.navigate("https://example.com");
    // Then poll `view.next_embed_event().await` in your async
    // runtime: on `EmbedEvent::FrameReady(frame)`, draw it with
    // `pluto_embed::EmbedRenderer` into your wgpu texture view.
}
```

The libcosmic shell drives each tab through this same surface — the
embedded engine is the browser's engine, not a fork of it.

**No-JS static mode** (record 171) is for lightweight surfaces — a
desktop widget, a docs viewer, a kiosk page. Spawn with
`HeadlessTab::spawn_with_config(EmbedConfig { javascript: false, ..Default::default() })`
(or `renderer::run_tab_with_scripting(id, tx, false)` for the process
model): no QuickJS runtime or realm is created, no media stack
starts, and page scripts — inline, external, module, event-handler
attributes, `javascript:` links — never execute; external scripts are
not even fetched. The page still loads, styles, lays out, paints,
scrolls, and follows links; `<noscript>` content renders, images and
stylesheets load, and CSS animations/transitions still run (they are
engine-driven, not script-driven). What degrades, honestly: canvas
paints blank, `<video>` shows its poster but never plays, forms submit
by Enter but a submit-button click does nothing, and
`<details>`/`<summary>` shows its content expanded (no native toggle
yet, in either mode). The mode is fixed when the view spawns — there
is no realm to switch on later. The shell exposes the same switch as
Settings → JavaScript, applying to new tabs.

## Crate map

| Crate | What it is |
|---|---|
| `pluto-browser` | The libcosmic shell: window, tabs, address bar, menus, downloads/DevTools UI. A pure consumer of the engine. |
| `pluto-embed` | Host-facing embed boundary: `EmbedView`, `EmbedEvent`, `Frame`, `EmbedRenderer`, compositor, scrollbar geometry. No libcosmic/iced. |
| `pluto-engine` | Engine spawn: renderer worker, sandbox, network broker, profile, page loading, JS host, headless factory. No libcosmic/iced. |
| `pluto-net` | Networking: hyper + rustls (ring), connection pooling, scheduler, cache, blocker engine. |
| `pluto-html` | WHATWG HTML tokenizer + tree construction over an arena DOM. |
| `pluto-css` | CSS parser, selectors, cascade. |
| `pluto-layout` | Layout and text: taffy (flex/grid) + cosmic-text shaping. |
| `pluto-paint` | Display list + wgpu 2D/text renderer. |
| `pluto-js` | JavaScript host: rquickjs/QuickJS-NG bindings, DOM, event loop. |
| `pluto-ipc` | Browser ↔ renderer message protocol (version 29). |
| `pluto-media` | Audio/video demux and decode. |
| `pluto-ext` | Native-Wasm extension host (wasmtime, signed manifests). |
| `pluto-ext-sdk` | Guest SDK extension authors build against. |
| `pluto-ext-sample` | TabCounter sample extension (built separately, not a workspace member). |
| `pluto-ext-ua-switcher` | User Agent Switcher extension guest (bundled signed component in `extensions/ua-switcher/`). |
| `pluto-wpt` | Web Platform Tests runner over a checked-in subset (see `WPT-RUNNER.md`). |
| `pluto-cli` / `pluto-cli-core` | External `pluto` command and the shared command parser. |

## Security

Each tab runs its renderer in a separate process under a seccomp
sandbox (best-effort; `--no-sandbox` escapes it), so a renderer that
dies doesn't take the browser with it. Renderers hold no sockets —
requests go through a browser-side broker with a real Origin type,
CORS, a partitioned cookie jar (SameSite Lax by default,
`__Secure-`/`__Host-` prefixes enforced), HSTS, CSP, subresource
integrity checks, and the content blocker. HTTPS-only mode exists but
is **off by default** (record 149): plain `http://` loads normally,
HSTS still upgrades its own hosts, and the mode can be turned on in
`about:settings`. Details in `ARCHITECTURE.md`.

## Honest limits

Pluto loads many real sites, but plenty of the platform is missing or
partial. Absent rather than faked:

- No SharedWorker, nested workers, or WebRTC. MediaSource
  Extensions are a first slice: fragmented MP4 with H.264 video
  and/or AAC-LC audio, plus fragmented WebM with Vorbis audio,
  decode and play through appended SourceBuffers on both JS
  engines. VP8/VP9/AV1/Opus and HE-AAC have no decoder in this
  tree, so `MediaSource.isTypeSupported` returns false for them
  rather than faking playback. WebGL is a first slice (record 170): WebGL 1.0
  core on wgpu with real shader compilation, but no WebGL2,
  instancing, transform feedback, multiple render targets,
  compressed or float textures; `preserveDrawingBuffer` always
  reads back true (the buffer is never auto-cleared), and video
  elements are not texture sources yet. IndexedDB is a first
  slice (record 169): real
  stores/indexes/transactions/cursors persisted per origin
  (64 MiB bound), but no Blob/File values, blocked/versionchange
  coordination is same-realm only, and readonly transactions
  serialize with writers. Dedicated workers are a first slice:
  transferables are `ArrayBuffer`-only, cyclic structured
  clone throws instead of cloning, and `BroadcastChannel`
  delivery is same-realm only (no cross-tab). Service workers are a first
  slice (record 166): real register/install/activate lifecycle,
  fetch interception, and persisted Cache Storage (32 MiB per
  origin), but no push notifications, background/periodic sync,
  navigation preload, or idle stop — a worker realm lives in the
  renderer process while it runs and respawns from the persisted
  registration on the next navigation. There is no secure-context
  gating anywhere in Pluto yet, so service workers register on
  plain `http://` too.
- Archiver captures omit shadow-root contents, canvas bitmaps,
  iframe documents, computed styles, and image bytes (stylesheet
  assets only); the shell captures on popup open / popup events,
  so Save archives the page as of the last popup interaction.
- No declarative shadow DOM or `::slotted()` / `::part` styling;
  `ElementInternals` exists (record 178) but form-associated
  custom element submission is partial; shadow `<link>`
  stylesheets aren't fetched yet.
- Layout is still 100 ms+ on heavy pages, and pages with shadow roots
  pay full layout rebuilds. Scrolling heavy pages is not yet 60 FPS.
- Performance Timeline (record 177) covers marks, measures,
  navigation, and fetch/XHR resource entries; subresource
  (script/css/img) resource entries and paint/longtask entries
  are not generated.
- Record 178 deepened the JS API surface (Intl, streams,
  MessageChannel, File/FileReader, DOMParser, constructed
  stylesheets + `adoptedStyleSheets`, `document.styleSheets`,
  dialog/popover, scheduler, Web Locks, navigator extras).
  Limits: Intl formats with en-US rules for every locale
  (`resolvedOptions` reports the requested locale);
  `document.styleSheets` lists `<link>` sheets but their
  `cssRules` text is empty; popover has no top layer or
  light-dismiss; no Notification, speechSynthesis,
  AudioContext, RTCPeerConnection, OffscreenCanvas,
  `createImageBitmap`, CompressionStream, or SharedWorker.
- Record 180 (YouTube + script-insertion audit): script
  already-started/parser-inserted flags are now explicit —
  innerHTML scripts stay inert, `createContextualFragment`
  scripts execute on insertion with inserter trust,
  `cloneNode` copies the flags, and post-parse
  `document.write` scripts execute parser-inserted
  (nonce/hash-gated, no trust inheritance; execution drains
  after the turn, not synchronously mid-parse). YouTube's
  app shell now upgrades (`ytd-app` defined, DOM grows past
  the skeleton) after `CharacterData`/`Window` globals,
  legacy `performance.timing`, property-indexed
  `Element.animate` keyframes, an Event-constructor closure
  fix (ShadyDOM wraps `window.Event`), and a 30 s script
  budget — but video content does not stamp yet: remaining
  app TypeErrors and bundle execution cost in debug builds
  (the 9.8 MB bundle takes seconds to tens of seconds) keep
  the home feed empty. tok-js deopts YouTube to QuickJS on
  a parse gap in an early inline script.
- Google search submits, but Google answers Pluto with its bot-check
  page instead of results. Some sites will still render wrong, hang,
  or crash their renderer (the tab shows a crash state; the browser
  survives).
- The scrollbar drags and track-clicks page-jump, but holding the
  track doesn't auto-repeat.
- Proxy support is environment-configured only (no settings UI
  yet) and HTTP proxies only — a SOCKS proxy URL fails closed
  with an error instead of silently connecting direct. Plain
  `ws:` through a proxy needs CONNECT to port 80, which some
  proxies refuse. `SSL_CERT_DIR` is not read, only
  `SSL_CERT_FILE`.
- Milestone 11 (built-in WireGuard VPN) and Milestone 12 (porn mode,
  replacing private mode) are designed in `ARCHITECTURE.md` but not
  built. There is no private/incognito mode today.

## Tests

Full workspace suite: **2256 tests** (11 ignored; one
tok-js differential mismatch, `dom_stage_b_differential`
document-window-dispatch, is open as of record 180 — the
tok-js default gate also has pre-existing worker hangs, so
record 180's gate numbers are from the QuickJS engine;
WPT subset 319/329, borders 168/168). Run the gate the way that actually exercises the GPU code:

```sh
scripts/run-gate.sh
```

That points the Vulkan loader at a software ICD when one is available
and sets `PLUTO_REQUIRE_GPU=1`, so pixel tests render for real instead
of skipping silently. Extra args pass through to `cargo test`
(e.g. `scripts/run-gate.sh -p pluto-paint --lib`).

WPT: `pluto-wpt` runs a checked-in subset; the current 20-file check
stands at 20 OK / 0 timeouts, 320 of 329 subtests passing. Numbers are
only valid for the subset run — see `WPT-RUNNER.md`.

## Version notes (read before "upgrading" anything)

The spec this started from named wgpu 24, cosmic-text 0.12, and taffy
0.7, and a bare `https://github.com` libcosmic URL. All three were
corrected during bootstrap, verified against the actual sources:

- **libcosmic** is pinned to `pop-os/libcosmic` rev
  `ecc5fe4164e1c9024b932382d24ea41f24147e75`. Unpinning to latest main
  is a one-line change in the root `Cargo.toml`, but it moves
  wgpu/cosmic-text/taffy under you.
- **wgpu 28, cosmic-text 0.19, taffy 0.15**: what that libcosmic pin's
  iced actually uses (verified against the pin's lockfile: 28.0.0 /
  0.19.0 / 0.15.1). Older majors would pull second copies of each
  crate, and the `wgpu::Device` from libcosmic would no longer be the
  same type `pluto-paint` sees.
- **Shader widget path**: `cosmic::widget::shader` and
  `cosmic::iced_wgpu::wgpu` do not exist in this pin. The real paths
  are `cosmic::iced::widget::Shader` and `cosmic::iced::wgpu`.

## Milestones

- **M1 — done.** "Hello, example.com": fetch + render through the
  worker/renderer split.
- **M2 — done.** Real-world CSS: full selectors and specificity, UA
  stylesheet, external `<link>` CSS, grid, border-radius, box-shadow,
  overflow/scroll, hit-testing, clickable links, Back/Forward history —
  plus a partitioned HTTP cache, `:visited`, persisted history, and a
  frame-time histogram for the 60 FPS bar.
- **M3 — done.** Images and the multi-tab shell: PNG/JPEG/WebP/GIF
  decode, intrinsic sizing, `background-image`, `srcset`/`<picture>`
  selection, favicons, page titles, loading progress, preconnect +
  DNS cache, animated images, strict decode limits.
- **M4 — done.** JavaScript leftovers finished: the module loader,
  layout-kind measurement with safe-root widening, image map into the
  incremental path, subtree restyle, the binding batch (`location`,
  `URL`, `dataset`, `cloneNode`, typed events, fetch surface,
  `onerror`, console), and the production shell wiring for all of it.
- **M5 — done.** Forms, cookies + storage on disk, multi-process
  sandboxing: form state + real key/input dispatch, focus model,
  text editing with caret, the value/state JS APIs, submission +
  FormData, constraint validation, persisted cookies, one shared
  storage store across tabs, fetch behind a broker, fail-closed
  sandbox with watchdog + sad tab.
- **M6 — done.** Modern CSS: fixed/sticky/absolute positioning,
  `z-index` with Appendix E paint order, stacking contexts, opacity,
  2D transforms, transitions/`@keyframes` on a monotonic animation
  engine, `var()`/`calc()`/`clamp()`, `prefers-color-scheme`,
  `@font-face`.
- **M7 — done.** Inline SVG & 2D canvas: SVG namespace threaded
  downstream, replaced-element layout for `<svg>`/`<canvas>`, path
  model + lyon tessellation, raster-first SVG slice, gradients in CSS
  and SVG, full CanvasRenderingContext2D with tainting policy,
  `<use>`/`<image>`/`<foreignObject>`, external `<img src=*.svg>`
  decode.
- **M8 — done.** Audio/video + SPA/real-time APIs: `pluto-media`
  demux/decode with the audio clock as A/V master, autoplay policy,
  History API with same-document navigation, WebSocket transport,
  `ReadableStream` + chunked fetch + `EventSource`,
  IntersectionObserver.
- **M9 — done.** Built-in DevTools: console + REPL, DOM/style
  inspector with pick/highlight, matched rules with live CSS
  overrides, network waterfall, terminal + external CLI. (Docking and
  structured stack frames remain open.)
- **M10 — in progress.** Security hardening, extensions, and polish:
  blocker rounds 1–3, extensions first slice, find-in-page, zoom,
  spatial canvas first slice, site-loading and chrome fixes, Web
  Components + Shadow DOM, and the embed split (records 161–162).
- **M11 — designed, not built.** Built-in WireGuard VPN.
- **M12 — designed, not built.** Porn mode replacing private mode.

See `ARCHITECTURE.md` for the full record-by-record history.

## License

MIT OR Apache-2.0, as declared in the workspace `Cargo.toml`
(`license.workspace = true` in every crate).
