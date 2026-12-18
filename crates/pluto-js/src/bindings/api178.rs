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
