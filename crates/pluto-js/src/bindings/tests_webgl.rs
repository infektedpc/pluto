use crate::bindings::test_host::TestHost;
use crate::bindings::tests::{DOC, read_bool, read_num, read_str, run, test_tab};
use crate::host::{CanvasCall, DomHost};
use crate::realm::RealmConfig;
use crate::tab::TabJs;

// Record 170: WebGL 1.0 through page JS against the real wgpu
// renderer in pluto-paint (via TestHost). The gate sets
// PLUTO_REQUIRE_GPU=1 with SwiftShader, so a null context there is
// a failure, not a skip (record 117 lesson). Without the env var
// (a machine with no adapter at all) the pixel tests stand down.

fn run_webgl(tab: &mut TabJs, source: &str) {
    // Page-script exceptions are swallowed by eval_script; capture
    // them so a broken shim fails with its own message instead of
    // a missing-global panic downstream.
    run(
        tab,
        &format!(
            "globalThis.__has_gl = false; globalThis.__err = ''; \
             try {{ {source} }} catch (e) {{ \
               globalThis.__err = String((e && e.name) || '') + ': ' + String((e && e.message) || e) + ' ' + String((e && e.stack) || ''); }}"
        ),
    );
}

fn require_context(tab: &mut TabJs) -> bool {
    if read_bool(tab, "globalThis.__has_gl === true") {
        return true;
    }
    let err = read_str(tab, "globalThis.__err || ''");
    assert!(err.is_empty(), "webgl page script threw: {err}");
    assert!(
        std::env::var_os("PLUTO_REQUIRE_GPU").is_none(),
        "PLUTO_REQUIRE_GPU is set but getContext('webgl') returned null"
    );
    eprintln!("[pluto] webgl JS test: no GPU adapter, standing down");
    false
}

const MAKE_PROGRAM: &str = r#"
globalThis.__makeProgram = (gl, vs, fs) => {
  const compile = (type, src) => {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, src);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
      throw new Error('shader: ' + gl.getShaderInfoLog(shader));
    }
    return shader;
  };
  const program = gl.createProgram();
  gl.attachShader(program, compile(gl.VERTEX_SHADER, vs));
  gl.attachShader(program, compile(gl.FRAGMENT_SHADER, fs));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error('link: ' + gl.getProgramInfoLog(program));
  }
  gl.useProgram(program);
  return program;
};
globalThis.__pixel = (gl, x, y) => {
  const px = new Uint8Array(4);
  gl.readPixels(x, y, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
  return Array.from(px).join(',');
};
"#;

#[test]
fn webgl_context_identity_attributes_and_mode_exclusivity() {
    let mut tab = test_tab();
    run_webgl(
        &mut tab,
        r#"
        const c = document.createElement('canvas');
        c.width = 64; c.height = 48;
        document.body.appendChild(c);
        const gl = c.getContext('webgl', {
          alpha: false, depth: true, stencil: true, antialias: false,
          preserveDrawingBuffer: false, powerPreference: 'high-performance',
        });
        globalThis.__has_gl = gl !== null;
        if (gl) {
          const attrs = gl.getContextAttributes();
          globalThis.__same = c.getContext('experimental-webgl') === gl;
          globalThis.__instance = gl instanceof WebGLRenderingContext;
          globalThis.__canvas = gl.canvas === c;
          globalThis.__size = [gl.drawingBufferWidth, gl.drawingBufferHeight].join(',');
          globalThis.__attrs = [attrs.alpha, attrs.depth, attrs.stencil,
            attrs.antialias, attrs.preserveDrawingBuffer].join(',');
          globalThis.__two_d_null = c.getContext('2d') === null;
          const c2 = document.createElement('canvas');
          c2.getContext('2d');
          globalThis.__webgl_after_2d_null = c2.getContext('webgl') === null;
          const c3 = document.createElement('canvas');
          globalThis.__webgl2_null = c3.getContext('webgl2') === null;
          globalThis.__version = gl.getParameter(gl.VERSION);
          globalThis.__vendor = gl.getParameter(gl.VENDOR);
          globalThis.__renderer = gl.getParameter(gl.RENDERER);
          globalThis.__max_tex = gl.getParameter(gl.MAX_TEXTURE_SIZE);
          globalThis.__viewport = Array.from(gl.getParameter(gl.VIEWPORT)).join(',');
          globalThis.__extensions = gl.getSupportedExtensions().join(' ');
          globalThis.__float_ext_null = gl.getExtension('OES_texture_float') === null;
          globalThis.__instanced_null = gl.getExtension('ANGLE_instanced_arrays') === null;
          const dbg = gl.getExtension('WEBGL_debug_renderer_info');
          globalThis.__unmasked = gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL);
          globalThis.__lost = gl.isContextLost();
          globalThis.__error = gl.getError();
        }
        "#,
    );
    if !require_context(&mut tab) {
        return;
    }
    assert!(read_bool(&mut tab, "__same"));
    assert!(read_bool(&mut tab, "__instance"));
    assert!(read_bool(&mut tab, "__canvas"));
    assert_eq!(read_str(&mut tab, "__size"), "64,48");
    // preserveDrawingBuffer reads back true: the drawing buffer is
    // never auto-cleared, so that is the honest value.
    assert_eq!(read_str(&mut tab, "__attrs"), "false,true,true,false,true");
    assert!(read_bool(&mut tab, "__two_d_null"));
    assert!(read_bool(&mut tab, "__webgl_after_2d_null"));
    assert!(read_bool(&mut tab, "__webgl2_null"));
    assert!(read_str(&mut tab, "__version").starts_with("WebGL 1.0"));
    assert!(!read_str(&mut tab, "__vendor").is_empty());
    assert!(!read_str(&mut tab, "__renderer").is_empty());
    assert!(read_num(&mut tab, "__max_tex") >= 2048.0);
    assert_eq!(read_str(&mut tab, "__viewport"), "0,0,64,48");
    let extensions = read_str(&mut tab, "__extensions");
    for expected in [
        "OES_standard_derivatives",
        "OES_element_index_uint",
        "WEBGL_lose_context",
        "WEBGL_debug_renderer_info",
    ] {
        assert!(
            extensions.contains(expected),
            "missing {expected}: {extensions}"
        );
    }
    assert!(read_bool(&mut tab, "__float_ext_null"));
    assert!(read_bool(&mut tab, "__instanced_null"));
    assert!(!read_str(&mut tab, "__unmasked").is_empty());
    assert!(!read_bool(&mut tab, "__lost"));
    assert_eq!(read_num(&mut tab, "__error"), 0.0);
}

#[test]
fn webgl_triangle_uniforms_read_pixels_and_resize() {
    let mut tab = test_tab();
    run_webgl(
        &mut tab,
        &format!(
            r#"
        {MAKE_PROGRAM}
        const c = document.createElement('canvas');
        c.width = 64; c.height = 64;
        document.body.appendChild(c);
        const gl = c.getContext('webgl');
        globalThis.__has_gl = gl !== null;
        if (gl) {{
          const program = __makeProgram(gl,
            'attribute vec2 pos; attribute vec3 color; varying vec3 v_color;' +
            'uniform vec2 u_offset; uniform mat4 u_matrix;' +
            'void main() {{ v_color = color;' +
            '  gl_Position = u_matrix * vec4(pos + u_offset, 0.0, 1.0); }}',
            'precision mediump float; varying vec3 v_color;' +
            'void main() {{ gl_FragColor = vec4(v_color, 1.0); }}');
          const posBuffer = gl.createBuffer();
          gl.bindBuffer(gl.ARRAY_BUFFER, posBuffer);
          gl.bufferData(gl.ARRAY_BUFFER,
            new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
          const posLoc = gl.getAttribLocation(program, 'pos');
          gl.enableVertexAttribArray(posLoc);
          gl.vertexAttribPointer(posLoc, 2, gl.FLOAT, false, 0, 0);
          const colorBuffer = gl.createBuffer();
          gl.bindBuffer(gl.ARRAY_BUFFER, colorBuffer);
          gl.bufferData(gl.ARRAY_BUFFER,
            new Float32Array([0, 0, 1, 0, 0, 1, 0, 0, 1]), gl.DYNAMIC_DRAW);
          // Rewrite blue to red through bufferSubData.
          gl.bufferSubData(gl.ARRAY_BUFFER, 0,
            new Float32Array([1, 0, 0, 1, 0, 0, 1, 0, 0]));
          const colorLoc = gl.getAttribLocation(program, 'color');
          gl.enableVertexAttribArray(colorLoc);
          gl.vertexAttribPointer(colorLoc, 3, gl.FLOAT, false, 0, 0);
          gl.uniform2f(gl.getUniformLocation(program, 'u_offset'), 0, 0);
          gl.uniformMatrix4fv(gl.getUniformLocation(program, 'u_matrix'), false,
            [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1]);
          globalThis.__uniform = Array.from(
            gl.getUniform(program, gl.getUniformLocation(program, 'u_offset'))).join(',');
          gl.viewport(0, 0, 64, 64);
          gl.clearColor(0, 0, 1, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          gl.drawArrays(gl.TRIANGLES, 0, 3);
          globalThis.__center = __pixel(gl, 32, 32);
          globalThis.__error = gl.getError();
          globalThis.__url = c.toDataURL().slice(0, 22);
          // Object lifecycle.
          const tex = gl.createTexture();
          const fbo = gl.createFramebuffer();
          globalThis.__is_before = [gl.isBuffer(posBuffer), gl.isTexture(tex),
            gl.isFramebuffer(fbo), gl.isProgram(program)].join(',');
          gl.deleteBuffer(posBuffer);
          gl.deleteTexture(tex);
          gl.deleteFramebuffer(fbo);
          gl.deleteProgram(program);
          globalThis.__is_after = [gl.isBuffer(posBuffer), gl.isTexture(tex),
            gl.isFramebuffer(fbo), gl.isProgram(program)].join(',');
          // Resize resets the drawing buffer and state.
          c.width = 32; c.height = 32;
          globalThis.__resized = [gl.drawingBufferWidth, gl.drawingBufferHeight].join(',');
          gl.clearColor(0, 1, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          globalThis.__after_resize = __pixel(gl, 16, 16);
        }}
        "#
        ),
    );
    if !require_context(&mut tab) {
        return;
    }
    assert_eq!(read_str(&mut tab, "__uniform"), "0,0");
    assert_eq!(read_str(&mut tab, "__center"), "255,0,0,255");
    assert_eq!(read_num(&mut tab, "__error"), 0.0);
    assert_eq!(read_str(&mut tab, "__url"), "data:image/png;base64,");
    assert_eq!(read_str(&mut tab, "__is_before"), "true,true,true,true");
    assert_eq!(read_str(&mut tab, "__is_after"), "false,false,false,false");
    assert_eq!(read_str(&mut tab, "__resized"), "32,32");
    assert_eq!(read_str(&mut tab, "__after_resize"), "0,255,0,255");
}

#[test]
fn webgl_shader_compile_and_link_errors_surface() {
    let mut tab = test_tab();
    run_webgl(
        &mut tab,
        r#"
        const c = document.createElement('canvas');
        const gl = c.getContext('webgl');
        globalThis.__has_gl = gl !== null;
        if (gl) {
          const bad = gl.createShader(gl.FRAGMENT_SHADER);
          gl.shaderSource(bad,
            'precision mediump float; void main() { gl_FragColor = vec4(nope); }');
          gl.compileShader(bad);
          globalThis.__compile_status = gl.getShaderParameter(bad, gl.COMPILE_STATUS);
          globalThis.__compile_log = gl.getShaderInfoLog(bad);
          const vs = gl.createShader(gl.VERTEX_SHADER);
          gl.shaderSource(vs,
            'attribute vec2 pos; varying vec2 v; void main() {' +
            ' v = pos; gl_Position = vec4(pos, 0.0, 1.0); }');
          gl.compileShader(vs);
          const fs = gl.createShader(gl.FRAGMENT_SHADER);
          gl.shaderSource(fs,
            'precision mediump float; varying vec3 v; void main() {' +
            ' gl_FragColor = vec4(v, 1.0); }');
          gl.compileShader(fs);
          const program = gl.createProgram();
          gl.attachShader(program, vs);
          gl.attachShader(program, fs);
          gl.linkProgram(program);
          globalThis.__link_status = gl.getProgramParameter(program, gl.LINK_STATUS);
          globalThis.__link_log = gl.getProgramInfoLog(program);
        }
        "#,
    );
    if !require_context(&mut tab) {
        return;
    }
    assert!(!read_bool(&mut tab, "__compile_status"));
    assert!(read_str(&mut tab, "__compile_log").contains("ERROR"));
    assert!(!read_bool(&mut tab, "__link_status"));
    assert!(!read_str(&mut tab, "__link_log").is_empty());
}

#[test]
fn webgl_textured_quad_depth_and_texture_sources() {
    let mut tab = test_tab();
    run_webgl(
        &mut tab,
        &format!(
            r#"
        {MAKE_PROGRAM}
        const c = document.createElement('canvas');
        c.width = 64; c.height = 64;
        document.body.appendChild(c);
        const gl = c.getContext('webgl');
        globalThis.__has_gl = gl !== null;
        if (gl) {{
          const program = __makeProgram(gl,
            'attribute vec2 pos; attribute vec2 uv; varying vec2 v_uv;' +
            'uniform float u_z;' +
            'void main() {{ v_uv = uv; gl_Position = vec4(pos, u_z, 1.0); }}',
            'precision mediump float; varying vec2 v_uv; uniform sampler2D tex;' +
            'void main() {{ gl_FragColor = texture2D(tex, v_uv); }}');
          const tex = gl.createTexture();
          gl.activeTexture(gl.TEXTURE0);
          gl.bindTexture(gl.TEXTURE_2D, tex);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER,
            gl.LINEAR_MIPMAP_LINEAR);
          gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0, gl.RGBA,
            gl.UNSIGNED_BYTE, new Uint8Array([
              255,0,0,255, 0,255,0,255,
              0,0,255,255, 255,255,255,255]));
          gl.generateMipmap(gl.TEXTURE_2D);
          gl.uniform1i(gl.getUniformLocation(program, 'tex'), 0);
          const verts = gl.createBuffer();
          gl.bindBuffer(gl.ARRAY_BUFFER, verts);
          gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
            -1,-1, 0,0,  1,-1, 1,0,  1,1, 1,1,  -1,1, 0,1]), gl.STATIC_DRAW);
          const posLoc = gl.getAttribLocation(program, 'pos');
          const uvLoc = gl.getAttribLocation(program, 'uv');
          gl.enableVertexAttribArray(posLoc);
          gl.vertexAttribPointer(posLoc, 2, gl.FLOAT, false, 16, 0);
          gl.enableVertexAttribArray(uvLoc);
          gl.vertexAttribPointer(uvLoc, 2, gl.FLOAT, false, 16, 8);
          const indices = gl.createBuffer();
          gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, indices);
          gl.bufferData(gl.ELEMENT_ARRAY_BUFFER,
            new Uint16Array([0, 1, 2, 0, 2, 3]), gl.STATIC_DRAW);
          gl.enable(gl.DEPTH_TEST);
          gl.depthFunc(gl.LESS);
          gl.clearColor(0, 0, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
          const zLoc = gl.getUniformLocation(program, 'u_z');
          for (const z of [0.5, -0.5, 0.5]) {{
            gl.uniform1f(zLoc, z);
            gl.drawElements(gl.TRIANGLES, 6, gl.UNSIGNED_SHORT, 0);
          }}
          globalThis.__tl = __pixel(gl, 8, 56);
          globalThis.__tr = __pixel(gl, 56, 56);
          globalThis.__bl = __pixel(gl, 8, 8);
          globalThis.__br = __pixel(gl, 56, 8);
          globalThis.__error = gl.getError();
          // Canvas source: 1x1 magenta.
          gl.disable(gl.DEPTH_TEST);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
          const src = document.createElement('canvas');
          src.width = 1; src.height = 1;
          const sx = src.getContext('2d');
          sx.fillStyle = '#ff00ff';
          sx.fillRect(0, 0, 1, 1);
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA,
            gl.UNSIGNED_BYTE, src);
          gl.uniform1f(zLoc, 0);
          gl.drawElements(gl.TRIANGLES, 6, gl.UNSIGNED_SHORT, 0);
          globalThis.__from_canvas = __pixel(gl, 32, 32);
          // ImageData source: 1x1 cyan.
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA,
            gl.UNSIGNED_BYTE,
            {{ width: 1, height: 1,
               data: new Uint8ClampedArray([0, 255, 255, 255]) }});
          gl.drawElements(gl.TRIANGLES, 6, gl.UNSIGNED_SHORT, 0);
          globalThis.__from_image_data = __pixel(gl, 32, 32);
        }}
        "#
        ),
    );
    if !require_context(&mut tab) {
        return;
    }
    assert_eq!(read_str(&mut tab, "__tl"), "255,0,0,255");
    assert_eq!(read_str(&mut tab, "__tr"), "0,255,0,255");
    assert_eq!(read_str(&mut tab, "__bl"), "0,0,255,255");
    assert_eq!(read_str(&mut tab, "__br"), "255,255,255,255");
    assert_eq!(read_num(&mut tab, "__error"), 0.0);
    assert_eq!(read_str(&mut tab, "__from_canvas"), "255,0,255,255");
    assert_eq!(read_str(&mut tab, "__from_image_data"), "0,255,255,255");
}

#[test]
fn webgl_framebuffer_renderbuffer_and_readback() {
    let mut tab = test_tab();
    run_webgl(
        &mut tab,
        &format!(
            r#"
        {MAKE_PROGRAM}
        const c = document.createElement('canvas');
        c.width = 32; c.height = 32;
        document.body.appendChild(c);
        const gl = c.getContext('webgl');
        globalThis.__has_gl = gl !== null;
        if (gl) {{
          const tex = gl.createTexture();
          gl.bindTexture(gl.TEXTURE_2D, tex);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 16, 16, 0, gl.RGBA,
            gl.UNSIGNED_BYTE, null);
          const fbo = gl.createFramebuffer();
          gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
          gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0,
            gl.TEXTURE_2D, tex, 0);
          const rb = gl.createRenderbuffer();
          gl.bindRenderbuffer(gl.RENDERBUFFER, rb);
          gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT16, 16, 16);
          gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT,
            gl.RENDERBUFFER, rb);
          globalThis.__status = gl.checkFramebufferStatus(gl.FRAMEBUFFER);
          globalThis.__complete = gl.FRAMEBUFFER_COMPLETE;
          gl.viewport(0, 0, 16, 16);
          gl.clearColor(0, 1, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
          globalThis.__fbo_pixel = __pixel(gl, 8, 8);
          gl.bindFramebuffer(gl.FRAMEBUFFER, null);
          gl.viewport(0, 0, 32, 32);
          const program = __makeProgram(gl,
            'attribute vec2 pos; varying vec2 v_uv;' +
            'void main() {{ v_uv = pos * 0.5 + 0.5;' +
            ' gl_Position = vec4(pos, 0.0, 1.0); }}',
            'precision mediump float; varying vec2 v_uv; uniform sampler2D tex;' +
            'void main() {{ gl_FragColor = texture2D(tex, v_uv); }}');
          const verts = gl.createBuffer();
          gl.bindBuffer(gl.ARRAY_BUFFER, verts);
          gl.bufferData(gl.ARRAY_BUFFER,
            new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
          const loc = gl.getAttribLocation(program, 'pos');
          gl.enableVertexAttribArray(loc);
          gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
          gl.drawArrays(gl.TRIANGLES, 0, 3);
          globalThis.__sampled = __pixel(gl, 16, 16);
          globalThis.__error = gl.getError();
        }}
        "#
        ),
    );
    if !require_context(&mut tab) {
        return;
    }
    assert_eq!(
        read_num(&mut tab, "__status"),
        read_num(&mut tab, "__complete")
    );
    assert_eq!(read_str(&mut tab, "__fbo_pixel"), "0,255,0,255");
    assert_eq!(read_str(&mut tab, "__sampled"), "0,255,0,255");
    assert_eq!(read_num(&mut tab, "__error"), 0.0);
}

#[test]
fn webgl_lose_and_restore_context_events() {
    let mut tab = test_tab();
    run_webgl(
        &mut tab,
        r#"
        const c = document.createElement('canvas');
        c.width = 16; c.height = 16;
        document.body.appendChild(c);
        const gl = c.getContext('webgl');
        globalThis.__has_gl = gl !== null;
        if (gl) {
          const events = [];
          c.addEventListener('webglcontextlost', (e) => {
            events.push('lost');
            e.preventDefault();
          });
          c.addEventListener('webglcontextrestored', () => events.push('restored'));
          const buffer = gl.createBuffer();
          const ext = gl.getExtension('WEBGL_lose_context');
          ext.loseContext();
          globalThis.__lost = gl.isContextLost();
          globalThis.__attrs_lost = gl.getContextAttributes() === null;
          ext.restoreContext();
          globalThis.__restored = !gl.isContextLost();
          globalThis.__old_buffer_gone = !gl.isBuffer(buffer);
          globalThis.__events = events.join(',');
          gl.clearColor(1, 0, 0, 1);
          gl.clear(gl.COLOR_BUFFER_BIT);
          const px = new Uint8Array(4);
          gl.readPixels(8, 8, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
          globalThis.__pixel = Array.from(px).join(',');
        }
        "#,
    );
    if !require_context(&mut tab) {
        return;
    }
    assert!(read_bool(&mut tab, "__lost"));
    assert!(read_bool(&mut tab, "__attrs_lost"));
    assert!(read_bool(&mut tab, "__restored"));
    assert!(read_bool(&mut tab, "__old_buffer_gone"));
    assert_eq!(read_str(&mut tab, "__events"), "lost,restored");
    assert_eq!(read_str(&mut tab, "__pixel"), "255,0,0,255");
}

#[test]
fn webgl_cross_origin_image_taints_readback() {
    let mut host = TestHost::from_html(DOC);
    let img_key = host.dom.create_element("img");
    host.dom.set_attribute(img_key, "id", "pic");
    let body = host.body().unwrap();
    host.dom.append_child(body, img_key);
    let mut tab = TabJs::new(&RealmConfig::default()).unwrap();
    tab.set_dom_host(Box::new(host));
    run_webgl(
        &mut tab,
        r#"
        const c = document.createElement('canvas');
        c.width = 4; c.height = 4;
        document.body.appendChild(c);
        const gl = c.getContext('webgl');
        globalThis.__has_gl = gl !== null;
        globalThis.__upload = () => {
          const tex = gl.createTexture();
          gl.bindTexture(gl.TEXTURE_2D, tex);
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA,
            gl.UNSIGNED_BYTE, document.getElementById('pic'));
        };
        globalThis.__read = () => {
          try {
            gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE,
              new Uint8Array(4));
            return 'ok';
          } catch (e) { return 'err:' + e.name; }
        };
        globalThis.__url = () => {
          try { return 'ok:' + c.toDataURL().slice(0, 5); }
          catch (e) { return 'err:' + e.name; }
        };
        "#,
    );
    if !require_context(&mut tab) {
        return;
    }
    tab.notify_image_loaded(img_key, 2, 2);
    tab.dom_host().unwrap().borrow_mut().canvas_call(
        img_key,
        CanvasCall::SetImagePixels {
            key: img_key,
            width: 2,
            height: 2,
            data: [255, 0, 0, 255].repeat(4),
            origin_clean: false,
        },
    );
    run(&mut tab, "__upload();");
    assert_eq!(read_str(&mut tab, "__read()"), "err:SecurityError");
    assert_eq!(read_str(&mut tab, "__url()"), "err:SecurityError");
}
