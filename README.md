# Pluto

**A web browser written from scratch in Rust — engine, JavaScript, and all.**

Pluto contains no Chromium, WebKit, Gecko, or Servo code. Its HTML
tokenizer and WHATWG tree builder, CSS parser and cascade, layout,
paint, networking, DOM bindings, and IPC were written originally for
this project. Page JavaScript runs by default on **tok-js**, a
JavaScript engine written in [Tok](https://github.com/Erinsahootie/tok-lang)
and compiled into the browser at build time; QuickJS-NG remains
available as an explicitly logged fallback. Pages render through
wgpu on the GPU, the shell is built on libcosmic, and the engine is
embeddable in other Rust applications (see
[Embedding](#embedding-pluto-in-another-app)).

> **Status (2026-12-23):** Pluto is under active development
> (version **0.10.70**, tok-js **0.4.4** as the default page-JS
> engine) and is not yet a daily-driver browser. It loads and
> paints many real sites — in our current headless painting corpus,
> **14 of 21 sites (67%)** paint recognisably, counted honestly —
> but parts of the web platform are still missing or partial. See
> [Honest limits](#honest-limits) before relying on it. Nothing
> here is faked: unsupported features report themselves unsupported
> rather than pretending to work.
>
> Recent progress: Google's homepage, Share panel, and sign-in page
> now render on real hardware (Windows-Chrome user-agent for Google
> sister domains, consistent `navigator`/`window.chrome`, CORS
> Origin fix, paint-order and box-sizing fixes, SVG data-URI logo
> compositing, clean same-origin iframe realms). The apps-grid
> pop-out is the current frontier — see the
> [issue tracker](https://github.com/infektedpc/pluto/issues),
> where bugs are filed one per issue and closed with proof.

## Why Pluto

- **Independent.** No code from Google, Apple, or Mozilla browser
  projects. Pluto builds on Rust libraries (hyper, rustls, wgpu,
  taffy, cosmic-text, libcosmic) and on the web standards themselves.
- **Rust, end to end.** Memory safety from the language — and then a
  per-tab sandboxed renderer process anyway (see
  [Security](#security)).
- **Its own JavaScript engine.** tok-js is written in Tok, with its
  own parser, interpreter, and JIT. `PLUTO_JS_ENGINE=quickjs` selects
  the QuickJS-NG fallback; the active engine is always labelled in
  the log, never silently substituted.
- **GPU-first.** Shell and page paint are hardware-accelerated
  through wgpu; the selected adapter is logged by name at startup,
  and any software rendering path is a loud, labelled fallback.
- **Embeddable.** The GUI is split from the engine. `pluto-embed` +
  `pluto-engine` host a page view in any Rust app with no libcosmic
  or iced in the dependency graph; the desktop shell is one consumer
  among equals.
- **Robust by design.** The parser recovers from malformed HTML the
  way the WHATWG specification prescribes (99.6% of the html5lib
  tree-construction corpus), a failed fetch renders an error page
  rather than a blank window, and a renderer that dies must not take
  the browser with it.

## Build and run

Pluto's default JavaScript engine is compiled at build time, so three
sibling checkouts are required:

```sh
git clone https://github.com/infektedpc/pluto.git
git clone https://github.com/Erinsahootie/tok-js.git
git clone https://github.com/Erinsahootie/tok-lang.git
cd pluto
cargo run --release -p pluto-browser
```

The build discovers `../tok-js` and `../tok-lang` itself — no
environment variables needed. For checkouts elsewhere, set
`TOK_JS_DIR=/path/to/tok-js` and `TOKC=/path/to/tok-lang/tokc.py`.
If a checkout is missing, the build error lists every path tried and
the exact clone commands.

- **Toolchain:** stable Rust 1.99+ via [rustup](https://rustup.rs);
  the workspace uses edition 2024. The first build downloads the
  dependency tree (including the pinned libcosmic), so allow a few
  minutes and a network connection.
- **System libraries:** the libcosmic/Wayland/X11 stack. If a build
  error names a missing system library, that is the one to install.
- **Release builds** are recommended for real sites; debug builds
  work but are noticeably slower on heavy pages.
- No libclang is required, and there are no submodules — three plain
  git clones.

A new tab opens ready to type (address bar focused). A bare host
works (`example.com` becomes `https://example.com`), plain `http://`
loads normally, and text that is not a URL goes to the default search
engine, DuckDuckGo. Bookmarks, history, cookies, and settings
persist in `~/.config/pluto/`.

## What's built

- **Tabs and chrome** — one sandboxed renderer process per tab,
  shrinking tab strip with scroll arrows and hover thumbnails,
  single-line tab titles that fade on overflow, favicons,
  frozen-tab restore, per-tab zoom (25%–500%, persisted per
  origin), find-in-page, bookmarks, history search with
  address-bar autocomplete, downloads, `about:settings`, a
  new-tab page with most-visited tiles, and the Bright & Cool
  theme: blue→indigo→violet gradient tabs, a loading glow that
  fills the address bar, and a Firefox-style bottom loading
  overlay that disappears when the page is done.
- **Engine** — streaming HTML parse (first paint before the document
  finishes arriving), CSS with flex/grid, positioning, transforms,
  transitions/animations and `@font-face`; inline SVG and 2D canvas;
  PNG/JPEG/WebP/GIF images with `srcset`/`<picture>` and animated
  GIF; audio/video playback; forms with constraint validation.
- **JavaScript and web APIs** — tok-js by default (QuickJS-NG
  fallback), ES modules and import maps, `fetch`, WebSocket,
  `EventSource`, Mutation/Resize/Intersection observers, History API,
  Web Components and Shadow DOM, Web Crypto, dedicated and service
  workers, IndexedDB, Cache Storage, and WebGL 1.0 on wgpu. The
  tok-js API surface is developed in differential rounds against
  reference engines; gaps deopt loudly rather than silently.
- **DevTools** — console and REPL, DOM/style inspector with element
  picking, matched rules with live CSS overrides, network waterfall,
  and a terminal (also reachable from the external `pluto` CLI).
- **Content blocking** — a native EasyList/EasyPrivacy-compatible
  engine: network rules, cosmetic hiding, scriptlets, procedural
  rules, `$redirect` resources, per-site toggles and statistics.
- **Extensions** — native WebAssembly only, by design: no
  Chrome/Firefox WebExtension support. Extensions are wasmtime
  components with Ed25519-signed manifests, capability-gated imports,
  and fuel/memory limits. A User Agent Switcher and a page Archiver
  ship as signed fixtures.
- **Networking** — connection pooling per origin, partitioned
  cookies, HSTS, CSP, subresource integrity, environment-configured
  HTTP proxies, custom CA bundles via `SSL_CERT_FILE`, and a
  switchable User-Agent whose `navigator.userAgent`, wire header,
  and Client Hints always move together.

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
model): no JavaScript runtime or realm is created, no media stack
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
| `pluto-js` | JavaScript host and DOM bindings: tok-js by default, QuickJS-NG (rquickjs) as the logged fallback. |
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
- Google is partly unlocked (2026-12-23): the homepage, Share
  panel, and sign-in page render on real hardware, and the
  apps-grid script runs with a clean iframe realm — but the grid
  pop-out widget is still refused by a `frame-ancestors` check
  ([#2](https://github.com/infektedpc/pluto/issues/2)),
  about.google/products renders unstyled
  ([#5](https://github.com/infektedpc/pluto/issues/5)), and a
  Google long task can freeze input for seconds
  ([#6](https://github.com/infektedpc/pluto/issues/6)). TLS/HTTP2
  fingerprints are rustls/hyper, not Chrome's, and are not faked.
  Some sites will still render wrong, hang, or crash their
  renderer (the tab shows a crash state; the browser survives).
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

## Bug tracker

Bugs live in [GitHub Issues](https://github.com/infektedpc/pluto/issues)
(one issue per bug, one solid fix, closed with proof — no layered
duplicate fixes). Open as of 2026-12-23: apps-grid pop-out
`frame-ancestors` refusal (#2), duplicate-fix dedupe trims (#3),
forbidden-headers drift (#4), about.google unstyled (#5), and the
Google long-task freeze (#6). If a site renders wrong, hangs, or
crashes a tab, an issue with the URL and what you saw is the most
useful report there is.

## License

GPL-3.0-or-later, as declared in the workspace `Cargo.toml`
(`license.workspace = true` in every crate). Dependencies keep their own licences.
