//! Record 178: deep JS API surface.
//!
//! The implementations live in `api178.js` (Intl, AbortSignal
//! statics, URL extras, streams, MessageChannel, File/
//! FileReader, DOMParser/XMLSerializer, DOM geometry classes,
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
             String((e && e.stack) || e);\n\
         }}",
        include_str!("api178.js")
    );
    ctx.eval::<(), _>(wrapped.as_str())
        .map_err(|e| format!("api178 shim: {e}"))?;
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
