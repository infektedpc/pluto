//! WebGL 1.0 bindings (record 170): the native side of the JS
//! shim in `webgl.js`.
//!
//! The shim owns the page-visible API; this module owns the
//! crossing: context creation (through [`DomHost::webgl_call`]'s
//! `"createContext"` op), the per-context dispatch function the
//! shim forwards to, and JS ⇄ plain-data conversion. The host
//! owns the actual `WebGlContext` (pluto-paint, wgpu) — pluto-js
//! never imports paint, exactly like 2D canvas.

use std::rc::Rc;
use std::cell::RefCell;

use rquickjs::{Ctx, Function, Object, Value};
use slotmap::Key as _;

use crate::bindings::dom::host_of;
use crate::bindings::{BindingState, dom_key_of_this_opt, js, js_null, registry, registry_map, map_get, map_set, throw_named, throw_type_error};
use crate::host::{DomKey, WebGlArg, WebGlRet};

/// Install the shim (globals + `registry.createWebGlContext`).
pub fn install_webgl(ctx: &Ctx<'_>, _bindings: &Rc<RefCell<BindingState>>) -> Result<(), String> {
    ctx.eval::<(), _>(include_str!("webgl.js"))
        .map_err(|e| format!("webgl shim: {e}"))?;
    Ok(())
}

/// `canvas.getContext('webgl' | 'experimental-webgl', attrs)`:
/// the cached context object, a fresh one, or `null` (no GPU, a
/// 2D context already owns the canvas, or
/// `failIfMajorPerformanceCaveat` met a CPU adapter — the host
/// decides). Creation failure fires `webglcontextcreationerror`
/// on the canvas, per spec.
pub fn get_or_create_webgl_context<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    key: DomKey,
    canvas: &Object<'js>,
    attrs: &Value<'js>,
) -> rquickjs::Result<Value<'js>> {
    let wid = state
        .borrow()
        .wrapper_ids
        .get(&key)
        .copied()
        .ok_or_else(|| throw_type_error(ctx, "canvas has no wrapper"))?;
    let map = registry_map(ctx, "webglContexts")?;
    let existing = map_get(ctx, &map, wid)?;
    if let Some(obj) = existing.as_object() {
        return Ok(Value::from(obj.clone()));
    }
    // Parse context attributes (WebGL defaults when absent).
    let attr_bool = |name: &str, default: bool| -> bool {
        attrs
            .as_object()
            .and_then(|obj| obj.get::<_, Value>(name).ok())
            .map(|value| {
                if value.is_undefined() || value.is_null() {
                    default
                } else {
                    value.as_bool().unwrap_or(default)
                }
            })
            .unwrap_or(default)
    };
    let power_preference = attrs
        .as_object()
        .and_then(|obj| obj.get::<_, Value>("powerPreference").ok())
        .and_then(|value| value.as_string().map(|s| s.to_string().ok()))
        .flatten()
        .unwrap_or_else(|| "default".to_string());
    let create_args = vec![
        WebGlArg::Bool(attr_bool("alpha", true)),
        WebGlArg::Bool(attr_bool("depth", true)),
        WebGlArg::Bool(attr_bool("stencil", false)),
        WebGlArg::Bool(attr_bool("antialias", true)),
        WebGlArg::Bool(attr_bool("premultipliedAlpha", true)),
        WebGlArg::Bool(attr_bool("preserveDrawingBuffer", false)),
        WebGlArg::Str(power_preference),
        WebGlArg::Bool(attr_bool("failIfMajorPerformanceCaveat", false)),
    ];
    let host = host_of(state).map_err(|e| throw_type_error(ctx, &e))?;
    let created = host.borrow_mut().webgl_call(key, "createContext", &create_args);
    if created != WebGlRet::Bool(true) {
        // Spec: fire webglcontextcreationerror, return null.
        if let Ok(f) = ctx.eval::<Function, _>(
            "(canvas) => { try { canvas.dispatchEvent(new Event('webglcontextcreationerror')); } catch (e) {} }",
        ) {
            let _ = f.call::<_, ()>((canvas.clone(),));
        }
        return Ok(js_null(ctx));
    }
    // The dispatch function the shim forwards to.
    let b = Rc::clone(state);
    let dispatch = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, op: String, args: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let converted = convert_args(&ctx, &b, &args)?;
            let host = host_of(&b).map_err(|e| throw_type_error(&ctx, &e))?;
            let ret = host.borrow_mut().webgl_call(key, &op, &converted);
            convert_ret(&ctx, ret)
        },
    )
    .map_err(|e| throw_named(ctx, "TypeError", &format!("webgl dispatch: {e}")))?;
    let reg = registry(ctx)?;
    let factory: Function = reg
        .get("createWebGlContext")
        .map_err(|e| throw_named(ctx, "TypeError", &format!("webgl factory: {e}")))?;
    let context: Object = factory
        .call((canvas.clone(), dispatch))
        .map_err(|e| throw_named(ctx, "TypeError", &format!("webgl context: {e}")))?;
    map_set(ctx, &map, wid, Value::from(context.clone()))?;
    Ok(Value::from(context))
}

/// JS argument array → plain data. Typed arrays / ArrayBuffers
/// become raw bytes; plain number arrays become `Nums`; element
/// wrappers become their DomKey ffi value (the texImage source
/// ops); everything else null/bool/number/string.
fn convert_args<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    args: &Value<'js>,
) -> rquickjs::Result<Vec<WebGlArg>> {
    let Some(array) = args.as_array() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(array.len());
    for item in array.iter::<Value>() {
        out.push(convert_arg(ctx, state, &item?)?);
    }
    Ok(out)
}

fn convert_arg<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<RefCell<BindingState>>,
    value: &Value<'js>,
) -> rquickjs::Result<WebGlArg> {
    if value.is_null() || value.is_undefined() {
        return Ok(WebGlArg::Null);
    }
    if let Some(b) = value.as_bool() {
        return Ok(WebGlArg::Bool(b));
    }
    if let Some(n) = value.as_number() {
        return Ok(WebGlArg::Num(n));
    }
    if let Some(s) = value.as_string() {
        return Ok(WebGlArg::Str(s.to_string().unwrap_or_default()));
    }
    if let Some(array) = value.as_array() {
        let mut nums = Vec::with_capacity(array.len());
        for item in array.iter::<Value>() {
            nums.push(item?.as_number().unwrap_or(0.0));
        }
        return Ok(WebGlArg::Nums(nums));
    }
    if let Some(obj) = value.as_object() {
        // Typed array / ArrayBuffer → bytes (via a JS helper that
        // respects byteOffset/byteLength).
        let bytes: Value = ctx.eval::<Function, _>(
            "(v) => {\n\
               if (v instanceof ArrayBuffer) return new Uint8Array(v);\n\
               if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength);\n\
               return null;\n\
             }",
        )?
        .call((value.clone(),))?;
        if let Some(typed) = bytes.as_object()
            && let Ok(array) = rquickjs::TypedArray::<u8>::from_object(typed.clone())
        {
            return Ok(WebGlArg::Bytes(unsafe { array.as_bytes() }.unwrap_or_default().to_vec()));
        }
        // Element wrapper (texImage source) → DomKey ffi.
        if let Ok(Some(key)) = dom_key_of_this_opt(ctx, state, obj) {
            return Ok(WebGlArg::Num(key.data().as_ffi() as f64));
        }
    }
    Ok(WebGlArg::Null)
}

/// Plain data → JS value.
fn convert_ret<'js>(ctx: &Ctx<'js>, ret: WebGlRet) -> rquickjs::Result<Value<'js>> {
    Ok(match ret {
        WebGlRet::Null => js_null(ctx),
        WebGlRet::Bool(b) => js(ctx, b),
        WebGlRet::Num(n) => js(ctx, n),
        WebGlRet::Str(s) => js(ctx, s),
        WebGlRet::Bytes(bytes) => {
            let array = rquickjs::TypedArray::<u8>::new_copy(ctx.clone(), &bytes)?;
            Value::from(array.into_object())
        }
        WebGlRet::Nums(nums) => {
            let array = rquickjs::Array::new(ctx.clone())?;
            for (i, n) in nums.iter().enumerate() {
                array.set(i, *n)?;
            }
            Value::from(array)
        }
        WebGlRet::Ints(ints) => {
            let array = rquickjs::Array::new(ctx.clone())?;
            for (i, n) in ints.iter().enumerate() {
                array.set(i, *n as f64)?;
            }
            Value::from(array)
        }
        WebGlRet::Strs(strs) => {
            let array = rquickjs::Array::new(ctx.clone())?;
            for (i, s) in strs.iter().enumerate() {
                array.set(i, s.clone())?;
            }
            Value::from(array)
        }
        WebGlRet::Obj(fields) => {
            let obj = Object::new(ctx.clone())?;
            for (name, value) in fields {
                obj.set(name, convert_ret(ctx, value)?)?;
            }
            Value::from(obj)
        }
    })
}
