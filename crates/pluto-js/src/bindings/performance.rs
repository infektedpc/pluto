//! Performance Timeline install (record 177): evaluates the
//! JS shim in `performance.js`, which augments the realm's
//! existing `performance` object (installed earlier with
//! `now()` — and `timeOrigin` in worker realms) with
//! mark/measure/getEntries*/PerformanceObserver and the entry
//! constructors. See the shim header for what entries are
//! real and what is deliberately absent.

use rquickjs::Ctx;

pub fn install_performance<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    ctx.eval::<(), _>(include_str!("performance.js"))
        .map_err(|e| {
            let caught = ctx.catch();
            format!(
                "performance timeline shim: {e}: {}",
                crate::bindings::format_error_value(ctx, &caught)
            )
        })
}
