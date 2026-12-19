//! WebGL depth round R15 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of js
//! api's"; ranking + audit in tok-js/docs/WEB-API-NEXT.md
//! — WebGL depth 80). One shared shim
//! (src/bindings/webgl.js, QuickJS via bindings/webgl.rs,
//! tok-js prelude part 8) over DomHost::webgl_call; the
//! host owns the real pluto-paint wgpu context.
//!
//! Adapter-agnostic by design: the sandbox has no Vulkan
//! ICD, so getContext('webgl') honestly returns null +
//! webglcontextcreationerror in both engines; on a host
//! with an adapter (Joel's box) the same scripts exercise
//! the real pipeline (shader compile/link, buffers,
//! textures, framebuffers, uniforms, draw, readPixels).
//! Scripts branch on null and report structural facts, so
//! the two engines must agree on either host. WebGL2 is
//! shape only (no WebGL2 host): creation always fails
//! honestly, never fake pixels.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><canvas id=cv width=4 height=3></canvas></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

struct OriginBackend;
impl pluto_js::bindings::fetch::FetchBackend for OriginBackend {
    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        Some(pluto_ipc::Origin::from_url("https://example.com/"))
    }
    fn start_fetch(
        &self,
        request: pluto_js::bindings::fetch::FetchRequest,
        done: std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchCompletion>,
    ) {
        if request.url.ends_with("/w.js") {
            let _ = done.send(pluto_js::bindings::fetch::FetchCompletion {
                id: request.id,
                result: Ok(pluto_js::bindings::fetch::FetchResponse {
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), "text/javascript".into())],
                    body: WORKER_SCRIPT.as_bytes().to_vec(),
                    response_type: pluto_js::bindings::fetch::ResponseType::Basic,
                }),
            });
            return;
        }
        let _ = done.send(pluto_js::bindings::fetch::FetchCompletion {
            id: request.id,
            result: Err(pluto_js::bindings::fetch::FetchError::Network(
                "no network".into(),
            )),
        });
    }
}

fn diff_wrap(script: &str) -> String {
    format!(
        "(function () {{ try {{ var __r = (function () {{ {script} }})(); \
         return 'ok:' + String(__r); }} catch (e) {{ \
         return 'throw:' + (e && e.name) + ':' + (e && e.message) + \
         ':' + (e && e.code); }} }})()"
    )
}

fn diff_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn tok_setup(realm: &mut TokJsRealm) {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
}

fn tok_teardown(realm: &mut TokJsRealm) {
    realm.set_virtual_clock(false);
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    let _ = realm.eval_expr("__plutoResetStageM()");
    realm.clear_fetch_backend();
    realm.clear_dom_host();
}

fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
    tok_setup(realm);
    realm.set_virtual_clock(false);
    let value = realm
        .eval_expr(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    tok_teardown(realm);
    format!("{value:?}|{console:?}")
}

fn diff_async_wrap(script: &str) -> String {
    format!(
        "globalThis.__diffOut = []; \
         (function () {{ var out = globalThis.__diffOut; \
         try {{ {script} }} catch (e) {{ \
         out.push('throw:' + (e && e.name) + ':' + \
         (e && e.message)); }} }})();"
    )
}

fn diff_async_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
    let idle = tab.run_until_idle();
    let value = tab
        .eval_value("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    let errors = tab.script_errors().len();
    format!(
        "{value:?}|{console:?}|errors={errors}|idle_ok={}",
        idle.is_ok()
    )
}

fn diff_async_tok(realm: &mut TokJsRealm, script: &str) -> String {
    tok_setup(realm);
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
    let _ = realm.script_task_checkpoint();
    let idle = realm.run_until_idle();
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    let errors = realm.take_script_errors().len();
    tok_teardown(realm);
    format!(
        "{value:?}|{console:?}|errors={errors}|idle_ok={}",
        idle.is_ok()
    )
}

fn run_differential(
    realm: &mut TokJsRealm,
    scripts: &[(&str, &str)],
    async_scripts: bool,
) -> Vec<(String, String, String)> {
    let mut mismatches = Vec::new();
    for (name, script) in scripts {
        let (quick, tok) = if async_scripts {
            let q = diff_async_quick(script);
            let t = diff_async_tok(realm, script);
            (q, t)
        } else {
            let q = diff_quick(script);
            let t = diff_tok(realm, script);
            (q, t)
        };
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

fn report(kind: &str, total: usize, mismatches: &[(String, String, String)]) {
    assert!(
        mismatches.is_empty(),
        "webgl {kind} mismatches ({} of {total}):\n{}",
        mismatches.len(),
        mismatches
            .iter()
            .map(|(name, quick, tok)| format!("{name}\n  quick: {quick}\n  tok:   {tok}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    eprintln!("webgl {kind}: {total}/{total} identical");
}

const HELPERS: &str = r##"
function att(fn) {
  try { return String(fn()); }
  catch (e) { return e.name + ":" + e.message; }
}
function freshCanvas(w, h) {
  var c = document.createElement("canvas");
  c.width = w || 4; c.height = h || 3;
  document.body.appendChild(c);
  return c;
}
function creationEvents(c) {
  var events = [];
  c.addEventListener("webglcontextcreationerror",
    function (e) {
      events.push(e.type + ":" + e.constructor.name + ":" +
        e.statusMessage);
    });
  return events;
}
"##;

const SYNC: &[(&str, &str)] = &[
    (
        "presence-shape",
        r##"
        var names = ["WebGLObject", "WebGLBuffer",
          "WebGLTexture", "WebGLProgram", "WebGLShader",
          "WebGLFramebuffer", "WebGLRenderbuffer",
          "WebGLUniformLocation", "WebGLActiveInfo",
          "WebGLShaderPrecisionFormat",
          "WebGLRenderingContext", "WebGL2RenderingContext",
          "WebGLVertexArrayObject", "WebGLQuery",
          "WebGLSampler", "WebGLSync",
          "WebGLTransformFeedback", "WebGLContextEvent",
          "OES_standard_derivatives",
          "OES_element_index_uint", "WEBGL_lose_context",
          "WEBGL_debug_renderer_info"];
        return names.map(function (n) {
          var ctor = globalThis[n];
          return n + "=" + typeof ctor + "/" + ctor.name +
            "/" + ctor.length + "/" +
            Object.prototype.toString.call(
              Object.create(ctor.prototype));
        }).join(",");
        "##,
    ),
    (
        "illegal-ctors",
        r##"
        var names = ["WebGLObject", "WebGLBuffer",
          "WebGLRenderingContext", "WebGL2RenderingContext",
          "WebGLVertexArrayObject", "WEBGL_lose_context"];
        return names.map(function (n) {
          return n + "=" + att(function () {
            return new globalThis[n]();
          });
        }).join("|");
        "##,
    ),
    (
        "chains-descriptors",
        r##"
        function desc(obj, name) {
          var d = Object.getOwnPropertyDescriptor(obj, name);
          if (!d) return "absent";
          return [d.writable, d.enumerable, d.configurable,
            typeof d.get, typeof d.value].join("/");
        }
        return [
          Object.getPrototypeOf(WebGLBuffer.prototype) ===
            WebGLObject.prototype,
          Object.getPrototypeOf(
            WebGLVertexArrayObject.prototype) ===
            WebGLObject.prototype,
          Object.getPrototypeOf(
            WebGLRenderingContext.prototype) ===
            Object.prototype,
          Object.getPrototypeOf(
            WebGL2RenderingContext.prototype) ===
            Object.prototype,
          WebGLRenderingContext.prototype.constructor ===
            WebGLRenderingContext,
          desc(WebGLRenderingContext, "TRIANGLES"),
          desc(WebGLRenderingContext.prototype, "TRIANGLES"),
          desc(WebGLRenderingContext.prototype, "getError"),
          desc(WebGLRenderingContext.prototype, "canvas"),
          desc(WebGLRenderingContext.prototype,
            "drawingBufferWidth"),
          desc(WebGL2RenderingContext.prototype,
            "createVertexArray"),
          WebGLRenderingContext.TRIANGLES,
          WebGLRenderingContext.prototype.COLOR_BUFFER_BIT,
          WebGL2RenderingContext.RGBA8,
          WebGL2RenderingContext.prototype.DRAW_BUFFER3,
          WebGL2RenderingContext.COLOR_ATTACHMENT15,
          WebGL2RenderingContext.INVALID_INDEX,
          WebGL2RenderingContext.TIMEOUT_IGNORED,
          typeof WebGLRenderingContext.RGBA8,
          Object.getOwnPropertyNames(
            WebGLRenderingContext.prototype).length,
          Object.getOwnPropertyNames(
            WebGL2RenderingContext.prototype).length,
          Object.getOwnPropertyNames(
            WebGLRenderingContext).length
        ].join(",");
        "##,
    ),
    (
        "brand-illegal",
        r##"
        var p1 = WebGLRenderingContext.prototype;
        var p2 = WebGL2RenderingContext.prototype;
        return [
          att(function () { return p1.getError.call({}); }),
          att(function () { return p1.createBuffer.call(null); }),
          att(function () {
            return Object.getOwnPropertyDescriptor(p1, "canvas")
              .get.call({});
          }),
          att(function () { return p2.createVertexArray.call({}); }),
          att(function () { return p2.getError.call({}); }),
          att(function () {
            return Object.getOwnPropertyDescriptor(
              WebGLActiveInfo.prototype, "name").get.call({});
          }),
          att(function () {
            return WEBGL_lose_context.prototype.loseContext
              .call({});
          }),
          att(function () {
            return Object.getOwnPropertyDescriptor(
              WebGLContextEvent.prototype, "statusMessage")
              .get.call({});
          })
        ].join("|");
        "##,
    ),
    (
        "context-event",
        r##"
        var ev = new WebGLContextEvent("webglcontextlost",
          { cancelable: true, statusMessage: "gone" });
        var plain = new WebGLContextEvent("x");
        function Sub(type, init) {
          return Reflect.construct(WebGLContextEvent,
            [type, init], Sub);
        }
        Sub.prototype = Object.create(
          WebGLContextEvent.prototype);
        var sub = new Sub("y", { statusMessage: "s" });
        return [ev.type, ev.cancelable, ev.statusMessage,
          ev instanceof WebGLContextEvent,
          ev instanceof Event, plain.statusMessage,
          plain.cancelable, sub instanceof Sub,
          sub.statusMessage,
          att(function () {
            return WebGLContextEvent("z");
          })].join(",");
        "##,
    ),
    (
        "getcontext-webgl2-honest",
        r##"
        var c = freshCanvas();
        var events = creationEvents(c);
        var gl2 = c.getContext("webgl2");
        var again = c.getContext("webgl2");
        return [String(gl2), String(again),
          events.join("+")].join(",");
        "##,
    ),
    (
        "getcontext-modes",
        r##"
        var out = [];
        var c1 = freshCanvas();
        var e1 = creationEvents(c1);
        var ctx2d = c1.getContext("2d");
        out.push("2d:" + (ctx2d !== null));
        out.push("webgl-after-2d:" +
          String(c1.getContext("webgl")));
        out.push("webgl2-after-2d:" +
          String(c1.getContext("webgl2")));
        out.push("events1:" + e1.length);
        out.push("bogus:" + String(c1.getContext("bogus")));
        out.push("empty:" + String(c1.getContext("")));
        var c2 = freshCanvas();
        var e2 = creationEvents(c2);
        var gl = c2.getContext("webgl");
        out.push("webgl-null:" + (gl === null));
        out.push("events2:" + e2.join("+"));
        if (gl !== null) {
          out.push("again-same:" +
            (c2.getContext("experimental-webgl") === gl));
          out.push("2d-after-webgl:" +
            String(c2.getContext("2d")));
          out.push("webgl2-after-webgl:" +
            String(c2.getContext("webgl2")));
          out.push("events2b:" + e2.length);
          out.push("instance:" +
            (gl instanceof WebGLRenderingContext));
          out.push("canvas:" + (gl.canvas === c2));
          out.push("size:" + gl.drawingBufferWidth + "x" +
            gl.drawingBufferHeight);
          out.push("lost:" + gl.isContextLost());
          out.push("error:" + gl.getError());
        } else {
          out.push("again-null:" +
            (c2.getContext("experimental-webgl") === null));
          out.push("events2b:" + e2.length);
        }
        return out.join(",");
        "##,
    ),
    (
        "getcontext-attrs-validation",
        r##"
        var c = freshCanvas();
        return [
          att(function () {
            return c.getContext("webgl",
              { powerPreference: "turbo" });
          }),
          att(function () {
            return c.getContext("webgl2",
              { powerPreference: 42 });
          }),
          att(function () {
            return c.getContext("webgl", 42);
          }),
          att(function () {
            return c.getContext("webgl", "attrs");
          })
        ].join("|");
        "##,
    ),
    (
        "instance-attrs-extensions",
        r##"
        var c = freshCanvas(8, 6);
        var gl = c.getContext("webgl", {
          alpha: false, depth: true, stencil: true,
          antialias: false, premultipliedAlpha: false,
          preserveDrawingBuffer: false,
          powerPreference: "high-performance",
          failIfMajorPerformanceCaveat: false,
          desynchronized: true
        });
        if (gl === null) return "null";
        var attrs = gl.getContextAttributes();
        var dbg = gl.getExtension("WEBGL_debug_renderer_info");
        return [
          attrs.alpha, attrs.depth, attrs.stencil,
          attrs.antialias, attrs.premultipliedAlpha,
          attrs.preserveDrawingBuffer, attrs.powerPreference,
          attrs.failIfMajorPerformanceCaveat,
          attrs.desynchronized,
          gl.getSupportedExtensions().join("+"),
          gl.getExtension("OES_texture_float"),
          gl.getExtension("ANGLE_instanced_arrays"),
          gl.getExtension("oes_standard_derivatives") ===
            gl.getExtension("OES_standard_derivatives"),
          gl.getExtension("WEBKIT_WEBGL_lose_context") ===
            gl.getExtension("WEBGL_lose_context"),
          dbg.UNMASKED_VENDOR_WEBGL,
          dbg.constructor.name,
          gl.getParameter(gl.VERSION),
          gl.getParameter(dbg.UNMASKED_VENDOR_WEBGL) ===
            gl.getParameter(gl.VENDOR) ||
            typeof gl.getParameter(
              dbg.UNMASKED_VENDOR_WEBGL) === "string",
          gl.getParameter(gl.MAX_TEXTURE_SIZE) > 0,
          Array.from(gl.getParameter(gl.VIEWPORT)).join("."),
          gl.getParameter(gl.VIEWPORT) instanceof Int32Array,
          gl.getParameter(gl.COLOR_WRITEMASK).join("."),
          gl.getParameter(gl.CURRENT_PROGRAM),
          gl.getParameter(0x9999),
          gl.getError()
        ].join(",");
        "##,
    ),
    (
        "instance-pipeline",
        r##"
        var c = freshCanvas(4, 3);
        var gl = c.getContext("webgl");
        if (gl === null) return "null";
        function compile(type, src) {
          var sh = gl.createShader(type);
          gl.shaderSource(sh, src);
          gl.compileShader(sh);
          return sh;
        }
        var vs = compile(gl.VERTEX_SHADER,
          "attribute vec2 p; uniform float u;" +
          " void main() { gl_Position = vec4(p * u, 0.0, 1.0); }");
        var fs = compile(gl.FRAGMENT_SHADER,
          "precision mediump float;" +
          " void main() { gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0); }");
        var bad = compile(gl.FRAGMENT_SHADER,
          "precision mediump float;" +
          " void main() { gl_FragColor = nope; }");
        var program = gl.createProgram();
        gl.attachShader(program, vs);
        gl.attachShader(program, fs);
        gl.linkProgram(program);
        gl.useProgram(program);
        var buf = gl.createBuffer();
        gl.bindBuffer(gl.ARRAY_BUFFER, buf);
        gl.bufferData(gl.ARRAY_BUFFER,
          new Float32Array([-1, -1, 3, -1, -1, 3]),
          gl.STATIC_DRAW);
        var loc = gl.getAttribLocation(program, "p");
        gl.enableVertexAttribArray(loc);
        gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
        var uloc = gl.getUniformLocation(program, "u");
        gl.uniform1f(uloc, 1);
        gl.viewport(0, 0, 4, 3);
        gl.clearColor(0, 0, 1, 1);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        var px = new Uint8Array(4);
        gl.readPixels(0, 0, 1, 1, gl.RGBA,
          gl.UNSIGNED_BYTE, px);
        var info = gl.getActiveAttrib(program, 0);
        var uinfo = gl.getActiveUniform(program, 0);
        var prec = gl.getShaderPrecisionFormat(
          gl.FRAGMENT_SHADER, gl.MEDIUM_FLOAT);
        return [
          vs instanceof WebGLShader,
          vs instanceof WebGLObject,
          gl.isShader(vs),
          gl.getShaderParameter(vs, gl.COMPILE_STATUS),
          gl.getShaderParameter(bad, gl.COMPILE_STATUS),
          gl.getShaderInfoLog(bad).length > 0,
          gl.getShaderSource(vs).indexOf("attribute") === 0,
          gl.getProgramParameter(program, gl.LINK_STATUS),
          gl.getAttachedShaders(program).length,
          gl.getParameter(gl.CURRENT_PROGRAM) === program,
          gl.getParameter(gl.ARRAY_BUFFER_BINDING) === buf,
          gl.getBufferParameter(gl.ARRAY_BUFFER,
            gl.BUFFER_SIZE),
          loc >= 0, uloc instanceof WebGLUniformLocation,
          gl.getUniformLocation(program, "u") === uloc,
          gl.getUniformLocation(program, "missing"),
          info.name, info.size, info.type === gl.FLOAT_VEC2,
          uinfo.name, uinfo.type === gl.FLOAT,
          prec.precision > 0, prec.rangeMin > 0,
          Array.from(px).join("."),
          gl.getError(),
          gl.getVertexAttrib(loc,
            gl.VERTEX_ATTRIB_ARRAY_ENABLED),
          gl.getVertexAttrib(loc,
            gl.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) === buf
        ].join(",");
        "##,
    ),
    (
        "instance-texture-framebuffer",
        r##"
        var c = freshCanvas(4, 4);
        var gl = c.getContext("webgl");
        if (gl === null) return "null";
        var tex = gl.createTexture();
        gl.bindTexture(gl.TEXTURE_2D, tex);
        gl.texParameteri(gl.TEXTURE_2D,
          gl.TEXTURE_MIN_FILTER, gl.NEAREST);
        gl.texParameteri(gl.TEXTURE_2D,
          gl.TEXTURE_MAG_FILTER, gl.NEAREST);
        var pixels = new Uint8Array([
          255, 0, 0, 255, 0, 255, 0, 255,
          0, 0, 255, 255, 255, 255, 0, 255]);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0,
          gl.RGBA, gl.UNSIGNED_BYTE, pixels);
        var fb = gl.createFramebuffer();
        gl.bindFramebuffer(gl.FRAMEBUFFER, fb);
        gl.framebufferTexture2D(gl.FRAMEBUFFER,
          gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
        var status = gl.checkFramebufferStatus(
          gl.FRAMEBUFFER);
        var px = new Uint8Array(4);
        gl.readPixels(0, 0, 1, 1, gl.RGBA,
          gl.UNSIGNED_BYTE, px);
        var rb = gl.createRenderbuffer();
        gl.bindRenderbuffer(gl.RENDERBUFFER, rb);
        gl.renderbufferStorage(gl.RENDERBUFFER,
          gl.DEPTH_COMPONENT16, 4, 4);
        gl.framebufferRenderbuffer(gl.FRAMEBUFFER,
          gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, rb);
        var attach = gl.getFramebufferAttachmentParameter(
          gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0,
          gl.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME);
        var out = [
          tex instanceof WebGLTexture, gl.isTexture(tex),
          status === gl.FRAMEBUFFER_COMPLETE,
          Array.from(px).join("."),
          rb instanceof WebGLRenderbuffer,
          gl.isRenderbuffer(rb),
          gl.getRenderbufferParameter(gl.RENDERBUFFER,
            gl.RENDERBUFFER_WIDTH),
          attach === tex,
          gl.isFramebuffer(fb),
          gl.getTexParameter(gl.TEXTURE_2D,
            gl.TEXTURE_MIN_FILTER) === gl.NEAREST,
          gl.getError()
        ];
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        gl.deleteFramebuffer(fb);
        gl.deleteRenderbuffer(rb);
        gl.deleteTexture(tex);
        out.push(gl.isTexture(tex), gl.getError());
        return out.join(",");
        "##,
    ),
    (
        "instance-validation-errors",
        r##"
        var c = freshCanvas();
        var gl = c.getContext("webgl");
        if (gl === null) return "null";
        var c2 = freshCanvas();
        var gl2 = c2.getContext("webgl");
        var foreign = gl2 ? gl2.createBuffer() : null;
        var out = [
          att(function () { return gl.bindBuffer(gl.ARRAY_BUFFER, {}); }),
          att(function () { return gl.bindBuffer(gl.ARRAY_BUFFER); }),
          att(function () { return gl.createShader(); }),
          att(function () { return gl.shaderSource(null, "x"); }),
          att(function () { return gl.uniform1f({}, 1); }),
          att(function () { return gl.texImage2D(1, 2, 3); }),
          att(function () {
            return gl.readPixels(0, 0, 1, 1, gl.RGBA,
              gl.UNSIGNED_BYTE, null);
          }),
          att(function () { return gl.getExtension(); })
        ];
        gl.enable(0x9999);
        out.push("invalid-enum:" +
          (gl.getError() === gl.INVALID_ENUM));
        if (foreign) {
          gl.bindBuffer(gl.ARRAY_BUFFER, foreign);
          out.push("cross:" +
            (gl.getError() === gl.INVALID_OPERATION));
          out.push("cross-is:" + gl.isBuffer(foreign));
        }
        gl.uniform1f(null, 1);
        out.push("null-loc-error:" + gl.getError());
        gl.deleteBuffer(null);
        gl.bindBuffer(gl.ARRAY_BUFFER, null);
        out.push("null-ok:" + gl.getError());
        return out.join("|");
        "##,
    ),
    (
        "instance-lose-restore",
        r##"
        var c = freshCanvas();
        var gl = c.getContext("webgl");
        if (gl === null) return "null";
        var events = [];
        c.addEventListener("webglcontextlost",
          function (e) {
            events.push(e.type + ":" + e.cancelable);
            e.preventDefault();
          });
        c.addEventListener("webglcontextrestored",
          function (e) { events.push(e.type); });
        var ext = gl.getExtension("WEBGL_lose_context");
        var buf = gl.createBuffer();
        ext.loseContext();
        var lost = [
          gl.isContextLost(), gl.getContextAttributes(),
          gl.getSupportedExtensions(),
          gl.getExtension("WEBGL_lose_context"),
          gl.createBuffer(), gl.getParameter(gl.VERSION),
          gl.drawingBufferWidth, gl.getError(),
          gl.getError(), gl.isBuffer(buf)
        ];
        ext.restoreContext();
        return [events.join("+"), lost.join(","),
          gl.isContextLost(),
          gl.getContextAttributes() !== null,
          gl.createBuffer() instanceof WebGLBuffer,
          gl.getError()].join("|");
        "##,
    ),
    (
        "instance-lose-uncanceled",
        r##"
        var c = freshCanvas();
        var gl = c.getContext("webgl");
        if (gl === null) return "null";
        var ext = gl.getExtension("WEBGL_lose_context");
        ext.loseContext();
        ext.restoreContext();
        return [gl.isContextLost(),
          gl.getContextAttributes()].join(",");
        "##,
    ),
];

const ASYNC: &[(&str, &str)] = &[
    (
        "async-creation-and-lose",
        r##"
        var c = freshCanvas();
        var events = creationEvents(c);
        var gl2 = c.getContext("webgl2");
        out.push("webgl2:" + String(gl2) + ":" +
          events.join("+"));
        var gl = c.getContext("webgl");
        out.push("webgl-null:" + (gl === null));
        if (gl !== null) {
          c.addEventListener("webglcontextlost",
            function (e) {
              out.push("lost-event");
              e.preventDefault();
            });
          c.addEventListener("webglcontextrestored",
            function () { out.push("restored-event"); });
          var ext = gl.getExtension("WEBGL_lose_context");
          ext.loseContext();
          out.push("lost:" + gl.isContextLost());
          ext.restoreContext();
          out.push("restored:" + !gl.isContextLost());
        }
        Promise.resolve().then(function () {
          out.push("microtask");
        });
        "##,
    ),
    (
        "async-draw-readpixels",
        r##"
        var c = freshCanvas(2, 2);
        var gl = c.getContext("webgl");
        if (gl === null) {
          out.push("null");
        } else {
          gl.clearColor(0, 0, 1, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          var px = new Uint8Array(4);
          gl.readPixels(0, 0, 1, 1, gl.RGBA,
            gl.UNSIGNED_BYTE, px);
          out.push("pixel:" + Array.from(px).join("."));
          out.push("error:" + gl.getError());
        }
        setTimeout(function () { out.push("timer"); }, 0);
        "##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  ["WebGLRenderingContext", "WebGL2RenderingContext",
   "WebGLBuffer", "WebGLContextEvent",
   "OffscreenCanvas"].forEach(function (n) {
    out.push(n + "=" + typeof globalThis[n]);
  });
  postMessage(out.join(","));
};
"##;

fn worker_exe() {
    if std::env::var_os("PLUTO_TOK_WORKER_EXE").is_some() {
        return;
    }
    let current = std::env::current_exe().expect("current exe");
    let exe = current
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| name == "debug" || name == "release")
        })
        .map(|profile| profile.join("examples").join("tok_worker_host"))
        .expect("example path");
    assert!(
        exe.exists(),
        "tok_worker_host example not built at {}; run: \
         cargo build -p pluto-js --features tok-js --example tok_worker_host",
        exe.display()
    );
    // SAFETY: single-threaded test setup before any spawn.
    unsafe { std::env::set_var("PLUTO_TOK_WORKER_EXE", &exe) };
}

const WORKER_PAGE_SCRIPT: &str = r##"
globalThis.__r = "pending";
var w = new Worker("/w.js");
w.onmessage = function (e) { globalThis.__r = e.data; };
w.onerror = function (e) {
  globalThis.__r = "error:" + (e.message || e.type);
};
w.postMessage("go");
"##;

fn with_helpers(scripts: &[(&str, &str)]) -> Vec<(String, String)> {
    scripts
        .iter()
        .map(|(name, script)| (name.to_string(), format!("{HELPERS}\n{script}")))
        .collect()
}

#[test]
fn webgl_sync_differential() {
    let (_guard, mut realm) = realm();
    let scripts = with_helpers(SYNC);
    let refs: Vec<(&str, &str)> = scripts
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let mismatches = run_differential(&mut realm, &refs, false);
    report("sync", refs.len(), &mismatches);
}

#[test]
fn webgl_async_differential() {
    let (_guard, mut realm) = realm();
    let scripts = with_helpers(ASYNC);
    let refs: Vec<(&str, &str)> = scripts
        .iter()
        .map(|(n, s)| (n.as_str(), s.as_str()))
        .collect();
    let mismatches = run_differential(&mut realm, &refs, true);
    report("async", refs.len(), &mismatches);
}

#[test]
fn webgl_worker_differential() {
    worker_exe();
    let (_guard, mut realm) = realm();
    let quick = {
        let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
        tab.set_dom_host(Box::new(diff_host()));
        tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
        let _ = tab.eval_script(WORKER_PAGE_SCRIPT, "diff.js");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
        loop {
            let value = tab
                .eval_value("String(globalThis.__r)")
                .unwrap_or_else(|e| JsValue::String(format!("{e}")));
            if let JsValue::String(text) = &value {
                if text != "pending" {
                    break text.clone();
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "quick worker timed out"
            );
            let _ = tab.run_turn();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    tok_setup(&mut realm);
    let _ = realm.eval(EvalKind::Classic, WORKER_PAGE_SCRIPT, "diff.js");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    let tok = loop {
        let value = realm
            .eval_expr("String(globalThis.__r)")
            .unwrap_or_else(|e| JsValue::String(format!("{e}")));
        if let JsValue::String(text) = &value {
            if text != "pending" {
                break text.clone();
            }
        }
        assert!(std::time::Instant::now() < deadline, "tok worker timed out");
        let _ = realm.run_turn();
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    tok_teardown(&mut realm);
    assert_eq!(quick, tok, "worker differential");
    eprintln!("webgl worker: 1/1 identical ({quick})");
}

#[test]
fn webgl_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof WebGLRenderingContext + '/' + \
        typeof WebGL2RenderingContext + '/' + \
        WebGLRenderingContext.TRIANGLES + '/' + \
        WebGL2RenderingContext.RGBA8 + '/' + \
        Object.getOwnPropertyNames(\
            WebGLRenderingContext.prototype).length";
    let before = realm
        .eval_expr(script)
        .unwrap_or_else(|e| JsValue::String(format!("{e}")));
    let _ = realm.reset();
    tok_setup(&mut realm);
    let after = realm
        .eval_expr(script)
        .unwrap_or_else(|e| JsValue::String(format!("{e}")));
    tok_teardown(&mut realm);
    assert_eq!(format!("{before:?}"), format!("{after:?}"));
    assert!(format!("{after:?}").contains("function/function/4/"));
}
