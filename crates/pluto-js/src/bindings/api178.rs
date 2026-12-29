//! Record 178: deep JS API surface.
//!
//! The implementations live in `api178.js` (Intl, AbortSignal
//! statics, URL extras, streams, MessageChannel, File/
//! FileReader, DOM geometry classes,
//! event constructors, scheduler, navigator extras, Web Locks,
//! document/element surface, CSSStyleSheet + adopted sheets,
//! dialog/popover/details, WAAPI completion). This module only
//! stamps the realm name + core count and evaluates the shim;
//! it runs after the Rust bindings in every realm so prototype
//! patches land on the host-created prototypes.

use rquickjs::{Ctx, Value};

/// Install the record-178 API surface in `ctx`. `realm` is
/// `"page"`, `"worker"`, or `"sw"`.
pub fn install_api178<'js>(ctx: &Ctx<'js>, realm: &str) -> Result<(), String> {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let prelude = format!(
        "globalThis.__pluto_realm = {realm:?};\n\
         globalThis.__pluto_cores = {cores};\n"
    );
    ctx.eval::<(), _>(prelude.as_str())
        .map_err(|e| format!("api178 prelude: {e}"))?;
    // Wrap so a shim throw reports its real message/stack
    // instead of rquickjs's opaque exception error.
    let wrapped = format!(
        "try {{\n{}\n}} catch (e) {{\n\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\n\
         }}",
        include_str!("api178.js")
    );
    ctx.eval::<(), _>(wrapped.as_str())
        .map_err(|e| format!("api178 shim: {e}"))?;
    // SOAP family (round R2): DOMParser/XMLSerializer/
    // XMLDocument/XPath, one implementation run verbatim in
    // both engines (tok-js prelude part 13).
    let wrapped_xml = format!(
        "try {{\n{}\n}} catch (e) {{\n\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\n\
         }}",
        include_str!("xml_family.js")
    );
    ctx.eval::<(), _>(wrapped_xml.as_str())
        .map_err(|e| format!("xml_family shim: {e}"))?;
    // DOM core + events shape (round R3): Window/Navigator/
    // Location/History constructors, NodeList/HTMLCollection/
    // NamedNodeMap identity, event prototype accessors, one
    // implementation run verbatim in both engines (tok-js
    // prelude part 14). Skips worker realms (no Node global).
    let wrapped_core = format!(
        "try {{\n{}\n}} catch (e) {{\n\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\n\
         }}",
        include_str!("dom_core_family.js")
    );
    ctx.eval::<(), _>(wrapped_core.as_str())
        .map_err(|e| format!("dom_core_family shim: {e}"))?;
    // CSSOM/storage/observers/performance shape (round R4):
    // CSSStyleDeclaration/DOMTokenList/Storage/observer
    // entries/Performance/MediaQueryList/DOMRect, one
    // implementation run verbatim in both engines (tok-js
    // prelude part 15). Skips worker realms (no Node global).
    let wrapped_css_obs = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("css_obs_family.js")
    );
    ctx.eval::<(), _>(wrapped_css_obs.as_str())
        .map_err(|e| format!("css_obs_family shim: {e}"))?;
    // Worker/canvas/console shape (round R5): console,
    // Worker, MessageEvent, HTMLCanvasElement,
    // CanvasRenderingContext2D (+ ImageData/CanvasGradient/
    // CanvasPattern/TextMetrics/Path2D), MessagePort/
    // MessageChannel/BroadcastChannel, and the worker-realm
    // shape (DedicatedWorkerGlobalScope, WorkerNavigator/
    // WorkerLocation, worker Performance). One
    // implementation run verbatim in both engines (tok-js
    // prelude part 16); unlike dom_core/css_obs it also
    // runs in worker realms.
    let wrapped_worker_canvas = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("worker_canvas_family.js")
    );
    ctx.eval::<(), _>(wrapped_worker_canvas.as_str())
        .map_err(|e| format!("worker_canvas_family shim: {e}"))?;
    // WinterTC tail (round RT2): URLPattern, Compression/
    // DecompressionStream, BYOB trio, rejection handler
    // props + PromiseRejectionEvent firing, DOMException
    // Error chain, reportError/onerror. One implementation
    // run verbatim in both engines (tok-js prelude part 17).
    let wrapped_wintertc = format!(
        "try {{\n{}
}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("wintertc_family.js")
    );
    ctx.eval::<(), _>(wrapped_wintertc.as_str())
        .map_err(|e| format!("wintertc_family shim: {e}"))?;
    // WebAssembly (round RT3): parser + validator +
    // interpreter in JS, one implementation run verbatim
    // in both engines (tok-js prelude part 18; QuickJS has
    // no native WebAssembly). Byte-identical copy of
    // tok-js/runtime/wasm_family.js, which the tok-js CLI
    // splices into its runtime prelude. The family leaves
    // a native WebAssembly alone if a host provides one.
    let wrapped_wasm = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("wasm_family.js")
    );
    ctx.eval::<(), _>(wrapped_wasm.as_str())
        .map_err(|e| format!("wasm_family shim: {e}"))?;
    // WebAudio (round R6): BaseAudioContext/AudioContext/
    // OfflineAudioContext + node family, deterministic
    // offline rendering, WAV decode. One implementation
    // run verbatim in both engines (tok-js prelude
    // part 19). Worker realms keep OfflineAudioContext
    // only (family drops AudioContext there).
    let wrapped_webaudio = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("webaudio_family.js")
    );
    ctx.eval::<(), _>(wrapped_webaudio.as_str())
        .map_err(|e| format!("webaudio_family shim: {e}"))?;
    // Selection/Range/DataTransfer/clipboard (round R7):
    // AbstractRange/StaticRange, legal Range ctor,
    // Selection shape + modify/selectionchange,
    // DataTransfer(+Item/List)/FileList, DragEvent/
    // ClipboardEvent/InputEvent init, Clipboard/
    // ClipboardItem with honest no-backend rejections,
    // execCommand/caret. One implementation run verbatim
    // in both engines (tok-js prelude part 20); worker
    // realms drop the Window-only family.
    let wrapped_selection = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("selection_family.js")
    );
    ctx.eval::<(), _>(wrapped_selection.as_str())
        .map_err(|e| format!("selection_family shim: {e}"))?;
    // Animation/WAAPI (round R8): Animation/
    // AnimationEffect/KeyframeEffect/timelines/
    // AnimationPlaybackEvent/CSSAnimation/CSSTransition,
    // Element.animate/getAnimations, document.timeline +
    // getAnimations, timing model + ready/finished
    // promises. One implementation run verbatim in both
    // engines (tok-js prelude part 21); it captures the
    // native Element.prototype.animate/getAnimations for
    // host forwarding before replacing them, and worker
    // realms drop the Window-only family.
    let wrapped_animation = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("animation_family.js")
    );
    ctx.eval::<(), _>(wrapped_animation.as_str())
        .map_err(|e| format!("animation_family shim: {e}"))?;
    // ServiceWorker/Cache (round R10): container/
    // registration/worker/cache/clients/managers/event
    // shape over the record-166 SwManager, one
    // implementation run verbatim in both engines
    // (tok-js prelude part 22). The SW realm re-invokes
    // __plutoSwFamilyApplySw after its native globals
    // install (service_worker.rs), the dedicated-worker
    // realm __plutoSwFamilyApplyWorker after caches/
    // fetch install (worker.rs).
    let wrapped_sw = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("service_worker_family.js")
    );
    ctx.eval::<(), _>(wrapped_sw.as_str())
        .map_err(|e| format!("service_worker_family shim: {e}"))?;
    // Media + components (round R11): HTMLMediaElement
    // depth / TimeRanges / TextTrack(+List/Cue/VTTCue) /
    // MediaError / MediaSession+Metadata / MediaStream
    // (+Track/Event) / RemotePlayback / MSE shape /
    // ShadowRoot / HTMLSlotElement /
    // CustomElementRegistry / Screen(+Orientation) /
    // ElementInternals+CustomStateSet+ValidityState,
    // one implementation run verbatim in both engines
    // (tok-js prelude part 23); worker realms drop the
    // Window-only family.
    let wrapped_media_components = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("media_components_family.js")
    );
    ctx.eval::<(), _>(wrapped_media_components.as_str())
        .map_err(|e| format!("media_components_family shim: {e}"))?;
    // Permissions + devices (round R12): Permissions/
    // PermissionStatus over the permissions.rs backend
    // (persistent-storage real, every ungrantable
    // feature honestly "denied"), Geolocation,
    // Notification, MediaDevices, Gamepad, Battery,
    // NetworkInformation, WakeLock, Share, Fullscreen/
    // PointerLock, Touch/TouchList/TouchEvent,
    // DeviceOrientation/Motion, vibration, navigator
    // identity + userAgentData, credentials shape, one
    // implementation run verbatim in both engines
    // (tok-js prelude part 24); worker/SW realms keep
    // the worker subset (Notification in SW only).
    let wrapped_permissions_devices = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("permissions_devices_family.js")
    );
    ctx.eval::<(), _>(wrapped_permissions_devices.as_str())
        .map_err(|e| format!("permissions_devices_family shim: {e}"))?;
    // WebRTC (round R13): RTCPeerConnection family +
    // MediaStream/Track depth, one implementation run
    // verbatim in both engines (tok-js prelude part
    // 25). No host ICE/DTLS/SRTP exists, so the real
    // behaviour is same-realm loopback between two
    // peer connections exchanging generated SDP and
    // host candidates through page signalling (data
    // channels really deliver); a foreign peer fails
    // ICE honestly, never fakes connected. Window-only.
    let wrapped_webrtc = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("webrtc_family.js")
    );
    ctx.eval::<(), _>(wrapped_webrtc.as_str())
        .map_err(|e| format!("webrtc_family shim: {e}"))?;
    // Crypto depth (round R14): Crypto/SubtleCrypto/
    // CryptoKey shape + algorithm normalisation over the
    // bindings::subtle Rust core (symmetric + ECDSA/ECDH/
    // RSA/Ed25519/X25519, wrap/unwrap, all key formats),
    // one implementation run verbatim in both engines
    // (tok-js prelude part 26). Page, worker and SW realms
    // all keep it — crypto is not Window-only.
    let wrapped_crypto = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("crypto_family.js")
    );
    ctx.eval::<(), _>(wrapped_crypto.as_str())
        .map_err(|e| format!("crypto_family shim: {e}"))?;
    // File/payment/identity/speech (round R16):
    // File System Access + OPFS over the bindings::opfs
    // Rust host (origin authoritative, profile backend),
    // PaymentRequest shape + honest no-handler,
    // WebAuthn/credentials depth, SpeechSynthesis/
    // Recognition honest no-host, ImageBitmap real
    // PNG/BMP decode, OffscreenCanvas (host canvas in
    // page, software surface in workers),
    // VideoFrame/AudioData buffers, one implementation
    // run verbatim in both engines (tok-js prelude
    // part 27); worker realms keep OPFS/Offscreen/
    // ImageBitmap and drop the Window-only family.
    let wrapped_file_payment = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("file_payment_family.js")
    );
    ctx.eval::<(), _>(wrapped_file_payment.as_str())
        .map_err(|e| format!("file_payment_family shim: {e}"))?;
    // Long tail (round R17): TrustedTypes/Sanitizer,
    // ReportingObserver + performance-entry tail,
    // WebTransport honest no-QUIC, Scheduler/
    // TaskController + Web Locks shape, remaining
    // event ctors, FileReaderSync (worker), Intl
    // (moved to intl_family.js, installed last below),
    // IdleDetector/
    // EyeDropper/WebOTP/Digital Credentials honest,
    // WebGPU shape (requestAdapter resolves null),
    // DocumentPictureInPicture honest,
    // ViewTransition. One implementation run verbatim
    // in both engines (tok-js prelude parts 29/30/31).
    let wrapped_tail = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("tail_family.js")
    );
    ctx.eval::<(), _>(wrapped_tail.as_str())
        .map_err(|e| format!("tail_family shim: {e}"))?;
    // CSS Typed OM + Houdini-ish + CSSOM tail (round
    // R18): numeric/keyword/math/unparsed/transform/
    // image values, StylePropertyMap over inline +
    // computed style, CSS namespace (supports/escape/
    // registerProperty/unit factories/worklets honest),
    // remaining rule types via the css_obs extra-type
    // registry. One implementation run verbatim in
    // both engines (tok-js prelude parts 32/33/34).
    let wrapped_typed_om = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("typed_om_family.js")
    );
    ctx.eval::<(), _>(wrapped_typed_om.as_str())
        .map_err(|e| format!("typed_om_family shim: {e}"))?;
    // WebCodecs (round R19): VideoEncoder/VideoDecoder
    // over the openh264 host (bindings/webcodecs.rs,
    // registry.webCodecsHost installed before api178 in
    // every realm), PCM AudioEncoder/AudioDecoder,
    // Encoded chunks, VideoColorSpace, ImageDecoder
    // (PNG/BMP/GIF), VideoFrame/AudioData depth. One
    // implementation run verbatim in both engines
    // (tok-js prelude parts 35/36/37). Exposed in page,
    // worker and SW realms alike.
    let wrapped_webcodecs = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("webcodecs_family.js")
    );
    ctx.eval::<(), _>(wrapped_webcodecs.as_str())
        .map_err(|e| format!("webcodecs_family shim: {e}"))?;
    // Devices (round R20): MIDI/USB/Serial/HID/
    // Bluetooth/NFC/Contacts/Window Management/Local
    // Fonts/WebXR/WebNN/Compute Pressure shape +
    // honest denied/empty (no device host or chooser
    // in this build; permissions registry already
    // reports the gated names denied). One
    // implementation run verbatim in both engines
    // (tok-js prelude parts 38/39/40). Window-only
    // except WebNN in dedicated workers.
    let wrapped_devices = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("devices_family.js")
    );
    ctx.eval::<(), _>(wrapped_devices.as_str())
        .map_err(|e| format!("devices_family shim: {e}"))?;
    // Popover/dialog depth + FileSystemObserver +
    // SAB/Atomics (round R21): popover stack, modal
    // dialog stack, invoker commands, view-transition
    // pseudo styles, same-realm OPFS observation,
    // shared SharedArrayBuffer/Atomics replacing the
    // QuickJS native, structuredClone depth,
    // DevicePosture/Ink/handwriting honest shape. One
    // implementation run verbatim in both engines
    // (tok-js prelude parts 41/42/43/44/45).
    let wrapped_popover_fsobs = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("popover_fsobs_family.js")
    );
    ctx.eval::<(), _>(wrapped_popover_fsobs.as_str())
        .map_err(|e| format!("popover_fsobs_family shim: {e}"))?;
    // Web tail 49 (Erin 2026-12-29): SVG/sensors/worklets/
    // media/navigation/cookie-store/misc remaining named
    // APIs, one implementation verbatim both engines
    // (tok-js prelude parts 46/47/48).
    let wrapped_web_tail49 = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("web_tail49_family.js")
    );
    ctx.eval::<(), _>(wrapped_web_tail49.as_str())
        .map_err(|e| format!("web_tail49_family shim: {e}"))?;
    // Intl depth + explicit resource management
    // (2026-12-29): tok-js runtime/intl.js verbatim
    // (real multi-locale data, replacing tail_family's
    // en-US-only Intl and the api178/dom_prelude stubs)
    // plus the __tokUsing* disposal helpers and
    // DisposableStack/AsyncDisposableStack from the
    // tok-js runtime prelude. One implementation
    // verbatim both engines (tok-js prelude parts
    // 49/50/51/52); installed last so its Intl and
    // toLocaleString/localeCompare patches win.
    // QuickJS cannot parse `using` yet: helpers and
    // stacks exist there, the syntax still throws.
    let wrapped_intl = format!(
        "try {{\n{}\n}} catch (e) {{\
           globalThis.__pluto_api178_error = \
             String((e && e.name) + \": \" + (e && e.message) + \"\\n\" + ((e && e.stack) || e));\
         }}",
        include_str!("intl_family.js")
    );
    ctx.eval::<(), _>(wrapped_intl.as_str())
        .map_err(|e| format!("intl_family shim: {e}"))?;
    let globals = ctx.globals();
    if let Ok(err) = globals.get::<_, Value>("__pluto_api178_error")
        && !err.is_undefined()
        && !err.is_null()
    {
        let text = err
            .as_string()
            .and_then(|s| s.to_string().ok())
            .unwrap_or_else(|| "unknown shim error".to_string());
        // A shim throw must not kill the realm (a dead worker
        // is worse than a missing API); log loudly instead.
        // The record178 tests assert the surface is present,
        // so a regression still fails the gate.
        eprintln!("pluto: api178 shim threw in {realm} realm: {text}");
    }
    Ok(())
}
