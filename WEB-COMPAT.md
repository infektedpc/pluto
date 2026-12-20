# Web-compat programme (Erin, 2026-12-19)

Audit-first against actual code. Local only; pushes on Erin's word, cards between stages.

## Audit verdicts

1. **Cross-realm/iframes: missing.** One realm per tab; `<iframe>` parse-only shell,
   no contentWindow/contentDocument, no sandbox/srcdoc loading, no nested browsing
   contexts. Sharper: default tok-js `window.open` returns null and cross-tab
   postMessage dispatch is QuickJS-only, so OAuth popups break first. Origin logic
   (`Origin::for_document`) and cookie partitioning already exist as seams.
2. **CSS/layout: flex/grid mostly done (Taffy), tables missing.** min-width:auto,
   intrinsic keywords, grid tracks, flex-basis clamping inherited. Gaps: no table
   algorithm (rows are independent flex, no shared columns/colspan/fixed), root
   %-height chain collapses (html,body{height:100%} legacy shells), mixed calc()
   dropped, min/max intrinsic keywords degrade, word-break absent, DPR is zoom-only,
   border styles render solid, paint does no pixel snapping.
3. **Feature-detection: honest-null mostly, success-but-broken traps remain.**
   WebGL2/WebGPU null at canonical gate but presence-only detectors take broken path;
   canvas alpha/composite/shadow/dash/filter state-only; realtime AudioContext silent
   sink; clipboard rejects + execCommand dead; presence-only pickers/EyeDropper/
   speech/worklets suppress fallbacks; SAB exposed unshared; Intl claims locales it
   doesn't format; connection/deviceMemory fabricated. Devices/XR/payment/permissions
   honest-null: keep.
4. **UA/anti-bot: wire+JS UA agree, surroundings contradict Chrome/Firefox modes.**
   No Accept-Language/Sec-Fetch/Sec-CH-UA, UA missing on preflight/WS, Firefox mode
   exposes userAgentData, uaFullVersion 0.0.0.0, plugins/mimeTypes undefined,
   window.chrome absent. `-webkit-` aliases: only line-clamp + keyframes; prefixed
   selectors poison rule lists. TLS/h2 fingerprint deliberately not impersonated.
   Boundary: mode coherence for site-compat yes; fake chrome internals/TLS mimicry no.
5. **Fonts: strong engine, starved inputs.** cosmic-text/harfrust shaping, bidi,
   UAX#14 paint breaking, colour emoji real. But font-family/style/weight/size per
   span computed then dropped (all default sans), @font-face fetch-only (no woff2,
   three separate FontSystems), measure/min-content whitespace-only breaking,
   direction never reaches shaper, metrics fabricated 0.8/0.2/1.2.

## Stage plan (real-site impact order)

- **Stage 1 (parallel quick wins):** 1A tok-js window.open/opener/postMessage
  MessageEvent fidelity; 1B `-webkit-` alias normalization + selector survival;
  1C hide presence-only traps, SAB gating, honest Intl, hide fake connection/memory,
  WebGL2/WebGPU presence; 1D honest wire (Accept-Language, Sec-Fetch, preflight/WS UA,
  mode-coherent hints/userAgentData, plugins shape).
- **Stage 2 (layout):** root %-height chain; table layout (shared columns auto+fixed,
  colspan/rowspan, shrink-to-fit, border-collapse/spacing, vertical-align);
  mixed calc(); intrinsic min/max + fit-content(len) + flex-basis:content;
  word-break + min-content soft breaks; border styles + hairline snapping; DPR plumbing.
- **Stage 3 (text):** per-span font Attrs; @font-face end-to-end (shared FontSystems,
  woff2 decode); UAX#14 unified measure/min-content; bidi plumbing; real metrics.
- **Stage 4 (nested browsing contexts):** cross-origin iframe child-process context
  (CAPTCHA/Stripe/embeds): contentWindow postMessage proxy, sandbox/allow/
  frame-ancestors/XFO enforcement, compositing, load events; then same-origin/
  srcdoc/about:blank sync access decision (multi-realm vs deopt).
- **Stage 5 (complete-don't-hide):** canvas alpha/GCO/dash/shadow/pattern/conic in
  rasterizer; host clipboard + execCommand; realtime audio out; media rate/captions;
  createImageBitmap formats; worker OffscreenCanvas real raster.

Gates each stage: Pluto 465/0/2 tok-js on, 427/0/2 off, tok_production 1/1
(counts grow with new tests). GPU hardware-first, software loud fallback only.
Bright & Cool untouched.

## Status 2026-12-19 (local, unpushed)

- Stage 1 done: tok open/opener/MessageEvent, -webkit- aliases, trap hiding,
  honest wire/identity. Gate lib 466/0/2 on, 428/0/2 off, tok_production 1/1;
  integration 109 pass, worker-echo failures under rerun.
- Stage 2 done: root %-height, tables, mixed calc, intrinsic min/max,
  word-break. Layout 386/386.
- Stage 3 done: per-span fonts, @font-face shared + WOFF1 (WOFF2 blocked:
  no brotli/transform decoder offline), UAX#14 measure, bidi, real metrics.
- Stage 4 done slice: child-process iframes, src/srcdoc/blank, sandbox gates,
  XFO/frame-ancestors, postMessage proxy both ways, load event, input forward,
  depth 8. Sync same-origin contentDocument deferred (proxy only).
- Stage 5 done: canvas alpha/composite/shadow/dash/pattern/conic/filter
  pixel-real + JS wired both engines; clipboard+execCommand; realtime audio
  (interrupted honest without device); playbackRate; caption burn-in;
  MediaSession dispatch seam (no OS keys); createImageBitmap all formats.
- Remaining: iframe atomic layout + border styles + DPR/snapping (in flight),
  WOFF2, sync cross-realm identity, Permissions-Policy feature gates,
  on-box proof on Joel's box, push on Erin's word.
