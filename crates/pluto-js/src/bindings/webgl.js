// WebGL 1.0 page-visible API (record 170).
//
// The shim owns the API shape — WebGLRenderingContext, the object
// classes, constants, overload resolution, typed-array packing —
// and forwards every operation to one native dispatch function
// per context, which crosses to the host's WebGlContext in
// pluto-paint (real wgpu rendering; see crates/pluto-paint/src/
// webgl.rs). Object wrappers hold only the native integer id.
//
// Honest limits, matching the native side: WebGL2 does not exist
// (getContext('webgl2') returns null), no instancing / MRT /
// compressed or float textures. Extensions that return non-null
// are real: OES_standard_derivatives, OES_element_index_uint,
// WEBGL_lose_context, WEBGL_debug_renderer_info.
(() => {
  const registry = globalThis[Symbol.for('pluto.registry')];

  const CONSTANTS = {
    DEPTH_BUFFER_BIT: 0x0100, STENCIL_BUFFER_BIT: 0x0400, COLOR_BUFFER_BIT: 0x4000,
    POINTS: 0x0000, LINES: 0x0001, LINE_LOOP: 0x0002, LINE_STRIP: 0x0003,
    TRIANGLES: 0x0004, TRIANGLE_STRIP: 0x0005, TRIANGLE_FAN: 0x0006,
    ZERO: 0, ONE: 1, SRC_COLOR: 0x0300, ONE_MINUS_SRC_COLOR: 0x0301,
    SRC_ALPHA: 0x0302, ONE_MINUS_SRC_ALPHA: 0x0303, DST_ALPHA: 0x0304,
    ONE_MINUS_DST_ALPHA: 0x0305, DST_COLOR: 0x0306, ONE_MINUS_DST_COLOR: 0x0307,
    SRC_ALPHA_SATURATE: 0x0308, FUNC_ADD: 0x8006, BLEND_EQUATION: 0x8009,
    BLEND_EQUATION_RGB: 0x8009, BLEND_EQUATION_ALPHA: 0x883D,
    FUNC_SUBTRACT: 0x800A, FUNC_REVERSE_SUBTRACT: 0x800B,
    BLEND_DST_RGB: 0x80C8, BLEND_SRC_RGB: 0x80C9, BLEND_DST_ALPHA: 0x80CA,
    BLEND_SRC_ALPHA: 0x80CB, CONSTANT_COLOR: 0x8001,
    ONE_MINUS_CONSTANT_COLOR: 0x8002, CONSTANT_ALPHA: 0x8003,
    ONE_MINUS_CONSTANT_ALPHA: 0x8004, BLEND_COLOR: 0x8005,
    ARRAY_BUFFER: 0x8892, ELEMENT_ARRAY_BUFFER: 0x8893,
    ARRAY_BUFFER_BINDING: 0x8894, ELEMENT_ARRAY_BUFFER_BINDING: 0x8895,
    STREAM_DRAW: 0x88E0, STATIC_DRAW: 0x88E4, DYNAMIC_DRAW: 0x88E8,
    BUFFER_SIZE: 0x8764, BUFFER_USAGE: 0x8765, CURRENT_VERTEX_ATTRIB: 0x8626,
    FRONT: 0x0404, BACK: 0x0405, FRONT_AND_BACK: 0x0408,
    TEXTURE_2D: 0x0DE1, CULL_FACE: 0x0B44, BLEND: 0x0BE2, DITHER: 0x0BD0,
    STENCIL_TEST: 0x0B90, DEPTH_TEST: 0x0B71, SCISSOR_TEST: 0x0C11,
    POLYGON_OFFSET_FILL: 0x8037, SAMPLE_ALPHA_TO_COVERAGE: 0x809E,
    SAMPLE_COVERAGE: 0x80A0, NO_ERROR: 0, INVALID_ENUM: 0x0500,
    INVALID_VALUE: 0x0501, INVALID_OPERATION: 0x0502, OUT_OF_MEMORY: 0x0505,
    CW: 0x0900, CCW: 0x0901, LINE_WIDTH: 0x0B21,
    ALIASED_POINT_SIZE_RANGE: 0x846D, ALIASED_LINE_WIDTH_RANGE: 0x846E,
    CULL_FACE_MODE: 0x0B45, FRONT_FACE: 0x0B46, DEPTH_RANGE: 0x0B70,
    DEPTH_WRITEMASK: 0x0B72, DEPTH_CLEAR_VALUE: 0x0B73, DEPTH_FUNC: 0x0B74,
    STENCIL_CLEAR_VALUE: 0x0B91, STENCIL_FUNC: 0x0B92, STENCIL_FAIL: 0x0B94,
    STENCIL_PASS_DEPTH_FAIL: 0x0B95, STENCIL_PASS_DEPTH_PASS: 0x0B96,
    STENCIL_REF: 0x0B97, STENCIL_VALUE_MASK: 0x0B93, STENCIL_WRITEMASK: 0x0B98,
    STENCIL_BACK_FUNC: 0x8800, STENCIL_BACK_FAIL: 0x8801,
    STENCIL_BACK_PASS_DEPTH_FAIL: 0x8802, STENCIL_BACK_PASS_DEPTH_PASS: 0x8803,
    STENCIL_BACK_REF: 0x8CA3, STENCIL_BACK_VALUE_MASK: 0x8CA4,
    STENCIL_BACK_WRITEMASK: 0x8CA5, VIEWPORT: 0x0BA2, SCISSOR_BOX: 0x0C10,
    COLOR_CLEAR_VALUE: 0x0C22, COLOR_WRITEMASK: 0x0C23,
    UNPACK_ALIGNMENT: 0x0CF5, PACK_ALIGNMENT: 0x0D05, MAX_TEXTURE_SIZE: 0x0D33,
    MAX_VIEWPORT_DIMS: 0x0D3A, SUBPIXEL_BITS: 0x0D50, RED_BITS: 0x0D52,
    GREEN_BITS: 0x0D53, BLUE_BITS: 0x0D54, ALPHA_BITS: 0x0D55,
    DEPTH_BITS: 0x0D56, STENCIL_BITS: 0x0D57, POLYGON_OFFSET_UNITS: 0x2A00,
    POLYGON_OFFSET_FACTOR: 0x8038, TEXTURE_BINDING_2D: 0x8069,
    SAMPLE_BUFFERS: 0x80A8, SAMPLES: 0x80A9, SAMPLE_COVERAGE_VALUE: 0x80AA,
    SAMPLE_COVERAGE_INVERT: 0x80AB, COMPRESSED_TEXTURE_FORMATS: 0x86A3,
    DONT_CARE: 0x1100, FASTEST: 0x1101, NICEST: 0x1102,
    GENERATE_MIPMAP_HINT: 0x8192, BYTE: 0x1400, UNSIGNED_BYTE: 0x1401,
    SHORT: 0x1402, UNSIGNED_SHORT: 0x1403, INT: 0x1404, UNSIGNED_INT: 0x1405,
    FLOAT: 0x1406, DEPTH_COMPONENT: 0x1902, ALPHA: 0x1906, RGB: 0x1907,
    RGBA: 0x1908, LUMINANCE: 0x1909, LUMINANCE_ALPHA: 0x190A,
    UNSIGNED_SHORT_4_4_4_4: 0x8033, UNSIGNED_SHORT_5_5_5_1: 0x8034,
    UNSIGNED_SHORT_5_6_5: 0x8363, FRAGMENT_SHADER: 0x8B30,
    VERTEX_SHADER: 0x8B31, MAX_VERTEX_ATTRIBS: 0x8869,
    MAX_VERTEX_UNIFORM_VECTORS: 0x8DFB, MAX_VARYING_VECTORS: 0x8DFC,
    MAX_COMBINED_TEXTURE_IMAGE_UNITS: 0x8B4D,
    MAX_VERTEX_TEXTURE_IMAGE_UNITS: 0x8B4C, MAX_TEXTURE_IMAGE_UNITS: 0x8B4E,
    MAX_FRAGMENT_UNIFORM_VECTORS: 0x8DFD, SHADER_TYPE: 0x8B4F,
    DELETE_STATUS: 0x8B80, LINK_STATUS: 0x8B82, VALIDATE_STATUS: 0x8B83,
    ATTACHED_SHADERS: 0x8B85, ACTIVE_UNIFORMS: 0x8B86,
    ACTIVE_ATTRIBUTES: 0x8B89, SHADING_LANGUAGE_VERSION: 0x8B8C,
    CURRENT_PROGRAM: 0x8B8D, NEVER: 0x0200, LESS: 0x0201, EQUAL: 0x0202,
    LEQUAL: 0x0203, GREATER: 0x0204, NOTEQUAL: 0x0205, GEQUAL: 0x0206,
    ALWAYS: 0x0207, KEEP: 0x1E00, REPLACE: 0x1E01, INCR: 0x1E02,
    DECR: 0x1E03, INVERT: 0x150A, INCR_WRAP: 0x8507, DECR_WRAP: 0x8508,
    VENDOR: 0x1F00, RENDERER: 0x1F01, VERSION: 0x1F02,
    NEAREST: 0x2600, LINEAR: 0x2601, NEAREST_MIPMAP_NEAREST: 0x2700,
    LINEAR_MIPMAP_NEAREST: 0x2701, NEAREST_MIPMAP_LINEAR: 0x2702,
    LINEAR_MIPMAP_LINEAR: 0x2703, TEXTURE_MAG_FILTER: 0x2800,
    TEXTURE_MIN_FILTER: 0x2801, TEXTURE_WRAP_S: 0x2802, TEXTURE_WRAP_T: 0x2803,
    TEXTURE: 0x1702, TEXTURE_CUBE_MAP: 0x8513,
    TEXTURE_BINDING_CUBE_MAP: 0x8514, TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515,
    TEXTURE_CUBE_MAP_NEGATIVE_X: 0x8516, TEXTURE_CUBE_MAP_POSITIVE_Y: 0x8517,
    TEXTURE_CUBE_MAP_NEGATIVE_Y: 0x8518, TEXTURE_CUBE_MAP_POSITIVE_Z: 0x8519,
    TEXTURE_CUBE_MAP_NEGATIVE_Z: 0x851A, MAX_CUBE_MAP_TEXTURE_SIZE: 0x851C,
    TEXTURE0: 0x84C0, ACTIVE_TEXTURE: 0x84E0, REPEAT: 0x2901,
    CLAMP_TO_EDGE: 0x812F, MIRRORED_REPEAT: 0x8370, FLOAT_VEC2: 0x8B50,
    FLOAT_VEC3: 0x8B51, FLOAT_VEC4: 0x8B52, INT_VEC2: 0x8B53,
    INT_VEC3: 0x8B54, INT_VEC4: 0x8B55, BOOL: 0x8B56, BOOL_VEC2: 0x8B57,
    BOOL_VEC3: 0x8B58, BOOL_VEC4: 0x8B59, FLOAT_MAT2: 0x8B5A,
    FLOAT_MAT3: 0x8B5B, FLOAT_MAT4: 0x8B5C, SAMPLER_2D: 0x8B5E,
    SAMPLER_CUBE: 0x8B60, VERTEX_ATTRIB_ARRAY_ENABLED: 0x8622,
    VERTEX_ATTRIB_ARRAY_SIZE: 0x8623, VERTEX_ATTRIB_ARRAY_STRIDE: 0x8624,
    VERTEX_ATTRIB_ARRAY_TYPE: 0x8625, VERTEX_ATTRIB_ARRAY_NORMALIZED: 0x886A,
    VERTEX_ATTRIB_ARRAY_BUFFER_BINDING: 0x889F,
    VERTEX_ATTRIB_ARRAY_POINTER: 0x8645, COMPILE_STATUS: 0x8B81,
    LOW_FLOAT: 0x8DF0, MEDIUM_FLOAT: 0x8DF1, HIGH_FLOAT: 0x8DF2,
    LOW_INT: 0x8DF3, MEDIUM_INT: 0x8DF4, HIGH_INT: 0x8DF5,
    FRAMEBUFFER: 0x8D40, RENDERBUFFER: 0x8D41, RGBA4: 0x8056,
    RGB5_A1: 0x8057, RGB565: 0x8D62, DEPTH_COMPONENT16: 0x81A5,
    STENCIL_INDEX8: 0x8D48, DEPTH_STENCIL: 0x84F9, RENDERBUFFER_WIDTH: 0x8D42,
    RENDERBUFFER_HEIGHT: 0x8D43, RENDERBUFFER_INTERNAL_FORMAT: 0x8D44,
    RENDERBUFFER_RED_SIZE: 0x8D50, RENDERBUFFER_GREEN_SIZE: 0x8D51,
    RENDERBUFFER_BLUE_SIZE: 0x8D52, RENDERBUFFER_ALPHA_SIZE: 0x8D53,
    RENDERBUFFER_DEPTH_SIZE: 0x8D54, RENDERBUFFER_STENCIL_SIZE: 0x8D55,
    FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE: 0x8CD0,
    FRAMEBUFFER_ATTACHMENT_OBJECT_NAME: 0x8CD1,
    FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL: 0x8CD2,
    FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE: 0x8CD3,
    COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00,
    STENCIL_ATTACHMENT: 0x8D20, DEPTH_STENCIL_ATTACHMENT: 0x821A, NONE: 0,
    FRAMEBUFFER_COMPLETE: 0x8CD5, FRAMEBUFFER_INCOMPLETE_ATTACHMENT: 0x8CD6,
    FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: 0x8CD7,
    FRAMEBUFFER_INCOMPLETE_DIMENSIONS: 0x8CD9,
    FRAMEBUFFER_UNSUPPORTED: 0x8CDD, FRAMEBUFFER_BINDING: 0x8CA6,
    RENDERBUFFER_BINDING: 0x8CA7, MAX_RENDERBUFFER_SIZE: 0x84E8,
    INVALID_FRAMEBUFFER_OPERATION: 0x0506, UNPACK_FLIP_Y_WEBGL: 0x9240,
    UNPACK_PREMULTIPLY_ALPHA_WEBGL: 0x9241,
    UNPACK_COLORSPACE_CONVERSION_WEBGL: 0x9243, BROWSER_DEFAULT_WEBGL: 0x9244,
    CONTEXT_LOST_WEBGL: 0x9242, IMPLEMENTATION_COLOR_READ_TYPE: 0x8B9A,
    IMPLEMENTATION_COLOR_READ_FORMAT: 0x8B9B,
  };
  for (let i = 1; i < 32; i++) CONSTANTS['TEXTURE' + i] = 0x84C0 + i;

  function illegalConstructor(name) {
    const ctor = function () {
      throw new TypeError(name + ' constructor: Illegal constructor');
    };
    Object.defineProperty(ctor, 'name', { value: name });
    return ctor;
  }

  const WebGLBuffer = illegalConstructor('WebGLBuffer');
  const WebGLTexture = illegalConstructor('WebGLTexture');
  const WebGLProgram = illegalConstructor('WebGLProgram');
  const WebGLShader = illegalConstructor('WebGLShader');
  const WebGLFramebuffer = illegalConstructor('WebGLFramebuffer');
  const WebGLRenderbuffer = illegalConstructor('WebGLRenderbuffer');
  const WebGLUniformLocation = illegalConstructor('WebGLUniformLocation');
  const WebGLActiveInfo = illegalConstructor('WebGLActiveInfo');
  const WebGLShaderPrecisionFormat = illegalConstructor('WebGLShaderPrecisionFormat');
  const WebGLRenderingContext = illegalConstructor('WebGLRenderingContext');
  for (const [name, value] of Object.entries(CONSTANTS)) {
    WebGLRenderingContext[name] = value;
    WebGLRenderingContext.prototype[name] = value;
  }

  globalThis.WebGLBuffer = WebGLBuffer;
  globalThis.WebGLTexture = WebGLTexture;
  globalThis.WebGLProgram = WebGLProgram;
  globalThis.WebGLShader = WebGLShader;
  globalThis.WebGLFramebuffer = WebGLFramebuffer;
  globalThis.WebGLRenderbuffer = WebGLRenderbuffer;
  globalThis.WebGLUniformLocation = WebGLUniformLocation;
  globalThis.WebGLActiveInfo = WebGLActiveInfo;
  globalThis.WebGLShaderPrecisionFormat = WebGLShaderPrecisionFormat;
  globalThis.WebGLRenderingContext = WebGLRenderingContext;

  // Factory called from Rust getContext('webgl'): `dispatch(op,
  // argsArray)` is the native crossing; `canvas` is the element.
  registry.createWebGlContext = function (canvas, dispatch) {
    const ctx = Object.create(WebGLRenderingContext.prototype);
    const objects = new Map(); // id -> wrapper
    const locations = new Map(); // programId:name -> location
    const extensions = new Map();
    let lost = false;

    const call = (op, ...args) => dispatch(op, args);
    const id = (obj) => (obj == null ? null : obj.__glId);
    const wrap = (ctor, nativeId) => {
      if (nativeId == null) return null;
      let obj = objects.get(nativeId);
      if (!obj) {
        obj = Object.create(ctor.prototype);
        obj.__glId = nativeId;
        objects.set(nativeId, obj);
      }
      return obj;
    };
    const unwrapResult = (ctor) => (nativeId) =>
      nativeId == null ? null : wrap(ctor, nativeId);

    Object.defineProperty(ctx, 'canvas', { value: canvas, enumerable: true });
    Object.defineProperty(ctx, 'drawingBufferWidth', {
      enumerable: true,
      get() { return call('drawingBufferSize')[0]; },
    });
    Object.defineProperty(ctx, 'drawingBufferHeight', {
      enumerable: true,
      get() { return call('drawingBufferSize')[1]; },
    });

    ctx.getContextAttributes = function () {
      if (lost) return null;
      return call('getContextAttributes');
    };
    ctx.isContextLost = function () { return call('isContextLost'); };
    ctx.getSupportedExtensions = function () {
      if (lost) return null;
      return call('getSupportedExtensions');
    };
    ctx.getExtension = function (name) {
      const key = String(name);
      if (extensions.has(key)) return extensions.get(key);
      if (!call('getExtension', key)) return null;
      let ext = {};
      if (key === 'WEBGL_lose_context') {
        ext = {
          loseContext() {
            if (lost) return;
            call('loseContext');
            lost = true;
            canvas.dispatchEvent(new Event('webglcontextlost', { cancelable: true }));
          },
          restoreContext() {
            if (!lost) return;
            call('restoreContext');
            lost = false;
            objects.clear();
            locations.clear();
            canvas.dispatchEvent(new Event('webglcontextrestored'));
          },
        };
      } else if (key === 'OES_standard_derivatives') {
        ext = { FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8B8B };
      } else if (key === 'WEBGL_debug_renderer_info') {
        ext = { UNMASKED_VENDOR_WEBGL: 0x9245, UNMASKED_RENDERER_WEBGL: 0x9246 };
      }
      extensions.set(key, ext);
      return ext;
    };
    ctx.getError = function () { return call('getError'); };

    const objectParams = {
      [CONSTANTS.ARRAY_BUFFER_BINDING]: WebGLBuffer,
      [CONSTANTS.ELEMENT_ARRAY_BUFFER_BINDING]: WebGLBuffer,
      [CONSTANTS.CURRENT_PROGRAM]: WebGLProgram,
      [CONSTANTS.FRAMEBUFFER_BINDING]: WebGLFramebuffer,
      [CONSTANTS.RENDERBUFFER_BINDING]: WebGLRenderbuffer,
      [CONSTANTS.TEXTURE_BINDING_2D]: WebGLTexture,
      [CONSTANTS.TEXTURE_BINDING_CUBE_MAP]: WebGLTexture,
    };
    const int32Params = new Set([
      CONSTANTS.VIEWPORT, CONSTANTS.SCISSOR_BOX, CONSTANTS.MAX_VIEWPORT_DIMS,
    ]);
    const float32Params = new Set([
      CONSTANTS.COLOR_CLEAR_VALUE, CONSTANTS.BLEND_COLOR, CONSTANTS.DEPTH_RANGE,
      CONSTANTS.ALIASED_LINE_WIDTH_RANGE, CONSTANTS.ALIASED_POINT_SIZE_RANGE,
    ]);
    ctx.getParameter = function (pname) {
      const value = call('getParameter', pname);
      if (value == null) return null;
      if (objectParams[pname]) return wrap(objectParams[pname], value);
      if (int32Params.has(pname)) return new Int32Array(value);
      if (float32Params.has(pname)) return new Float32Array(value);
      if (pname === CONSTANTS.COLOR_WRITEMASK) return value.map((v) => !!v);
      if (pname === CONSTANTS.COMPRESSED_TEXTURE_FORMATS) return new Uint32Array(value);
      return value;
    };
    ctx.isEnabled = function (cap) { return call('isEnabled', cap); };
    ctx.enable = function (cap) { call('enable', cap); };
    ctx.disable = function (cap) { call('disable', cap); };

    // Plain forwarding methods (numbers/bools only).
    for (const name of [
      'viewport', 'scissor', 'clearColor', 'clearDepth', 'clearStencil',
      'clear', 'colorMask', 'depthMask', 'depthFunc', 'depthRange',
      'blendFunc', 'blendFuncSeparate', 'blendEquation',
      'blendEquationSeparate', 'blendColor', 'cullFace', 'frontFace',
      'stencilFunc', 'stencilFuncSeparate', 'stencilOp',
      'stencilOpSeparate', 'stencilMask', 'stencilMaskSeparate',
      'polygonOffset', 'lineWidth', 'hint', 'pixelStorei',
      'activeTexture', 'generateMipmap', 'drawArrays', 'drawElements',
      'flush', 'finish', 'checkFramebufferStatus',
    ]) {
      ctx[name] = function (...args) { return call(name, ...args); };
    }

    // Buffers
    ctx.createBuffer = function () { return wrap(WebGLBuffer, call('createBuffer')); };
    ctx.deleteBuffer = function (b) { if (b) { call('deleteBuffer', id(b)); objects.delete(id(b)); } };
    ctx.isBuffer = function (b) { return !!b && call('isBuffer', id(b)); };
    ctx.bindBuffer = function (target, b) { call('bindBuffer', target, id(b)); };
    ctx.bufferData = function (target, data, usage) {
      call('bufferData', target, data == null ? null : data, usage);
    };
    ctx.bufferSubData = function (target, offset, data) {
      call('bufferSubData', target, offset, data);
    };
    ctx.getBufferParameter = function (target, pname) {
      return call('getBufferParameter', target, pname);
    };

    // Vertex attribs
    ctx.vertexAttribPointer = function (index, size, type, normalized, stride, offset) {
      call('vertexAttribPointer', index, size, type, !!normalized, stride, offset);
    };
    ctx.enableVertexAttribArray = function (index) {
      call('enableVertexAttribArray', index);
    };
    ctx.disableVertexAttribArray = function (index) {
      call('disableVertexAttribArray', index);
    };
    for (const n of [1, 2, 3, 4]) {
      ctx['vertexAttrib' + n + 'f'] = function (index, ...values) {
        call('vertexAttrib', index, values.slice(0, n));
      };
      ctx['vertexAttrib' + n + 'fv'] = function (index, values) {
        call('vertexAttrib', index, Array.from(values).slice(0, n));
      };
    }
    ctx.getVertexAttrib = function (index, pname) {
      const value = call('getVertexAttrib', index, pname);
      if (pname === CONSTANTS.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) {
        return value == null ? null : wrap(WebGLBuffer, value);
      }
      if (pname === CONSTANTS.CURRENT_VERTEX_ATTRIB && value != null) {
        return new Float32Array(value);
      }
      return value;
    };
    ctx.getVertexAttribOffset = function (index, pname) {
      return call('getVertexAttribOffset', index, pname);
    };

    // Shaders and programs
    ctx.createShader = function (type) {
      return wrap(WebGLShader, call('createShader', type));
    };
    ctx.shaderSource = function (shader, source) {
      call('shaderSource', id(shader), String(source));
    };
    ctx.compileShader = function (shader) { call('compileShader', id(shader)); };
    ctx.getShaderParameter = function (shader, pname) {
      return call('getShaderParameter', id(shader), pname);
    };
    ctx.getShaderInfoLog = function (shader) {
      return call('getShaderInfoLog', id(shader));
    };
    ctx.getShaderSource = function (shader) {
      return call('getShaderSource', id(shader));
    };
    ctx.deleteShader = function (shader) {
      if (shader) { call('deleteShader', id(shader)); objects.delete(id(shader)); }
    };
    ctx.isShader = function (shader) { return !!shader && call('isShader', id(shader)); };
    ctx.getShaderPrecisionFormat = function (shaderType, precisionType) {
      const value = call('getShaderPrecisionFormat', shaderType, precisionType);
      if (value == null) return null;
      const obj = Object.create(WebGLShaderPrecisionFormat.prototype);
      obj.rangeMin = value.rangeMin;
      obj.rangeMax = value.rangeMax;
      obj.precision = value.precision;
      return obj;
    };
    ctx.createProgram = function () { return wrap(WebGLProgram, call('createProgram')); };
    ctx.deleteProgram = function (p) {
      if (p) { call('deleteProgram', id(p)); objects.delete(id(p)); }
    };
    ctx.isProgram = function (p) { return !!p && call('isProgram', id(p)); };
    ctx.attachShader = function (p, s) { call('attachShader', id(p), id(s)); };
    ctx.detachShader = function (p, s) { call('detachShader', id(p), id(s)); };
    ctx.linkProgram = function (p) { call('linkProgram', id(p)); };
    ctx.useProgram = function (p) { call('useProgram', id(p)); };
    ctx.getProgramParameter = function (p, pname) {
      return call('getProgramParameter', id(p), pname);
    };
    ctx.getProgramInfoLog = function (p) { return call('getProgramInfoLog', id(p)); };
    ctx.validateProgram = function (p) { call('validateProgram', id(p)); };
    ctx.getAttachedShaders = function (p) {
      const ids = call('getAttachedShaders', id(p));
      return ids == null ? null : ids.map((shaderId) => wrap(WebGLShader, shaderId));
    };
    ctx.bindAttribLocation = function (p, index, name) {
      call('bindAttribLocation', id(p), index, String(name));
    };
    ctx.getAttribLocation = function (p, name) {
      return call('getAttribLocation', id(p), String(name));
    };
    ctx.getUniformLocation = function (p, name) {
      const key = id(p) + ':' + name;
      if (locations.has(key)) return locations.get(key);
      const leaf = call('getUniformLocation', id(p), String(name));
      if (leaf == null) return null;
      const loc = Object.create(WebGLUniformLocation.prototype);
      loc.__program = id(p);
      loc.__leaf = leaf;
      locations.set(key, loc);
      return loc;
    };
    const activeInfo = (value) => {
      if (value == null) return null;
      const obj = Object.create(WebGLActiveInfo.prototype);
      obj.name = value.name;
      obj.size = value.size;
      obj.type = value.type;
      return obj;
    };
    ctx.getActiveAttrib = function (p, index) {
      return activeInfo(call('getActiveAttrib', id(p), index));
    };
    ctx.getActiveUniform = function (p, index) {
      return activeInfo(call('getActiveUniform', id(p), index));
    };

    // Uniforms
    const setUniform = (loc, kind, values, transpose) => {
      if (loc == null) return;
      call('uniform', loc.__program, loc.__leaf, kind, values, !!transpose);
    };
    for (const n of [1, 2, 3, 4]) {
      ctx['uniform' + n + 'f'] = function (loc, ...values) {
        setUniform(loc, 'f', values.slice(0, n));
      };
      ctx['uniform' + n + 'fv'] = function (loc, values) {
        setUniform(loc, 'f', Array.from(values));
      };
      ctx['uniform' + n + 'i'] = function (loc, ...values) {
        setUniform(loc, 'i', values.slice(0, n).map((v) => v | 0));
      };
      ctx['uniform' + n + 'iv'] = function (loc, values) {
        setUniform(loc, 'i', Array.from(values, (v) => v | 0));
      };
    }
    for (const n of [2, 3, 4]) {
      ctx['uniformMatrix' + n + 'fv'] = function (loc, transpose, values) {
        setUniform(loc, 'matrix', Array.from(values), transpose);
      };
    }
    ctx.getUniform = function (p, loc) {
      if (loc == null) return null;
      const value = call('getUniform', id(p), loc.__leaf);
      if (Array.isArray(value)) {
        if (value.length === 1) return value[0];
        // Float vs int arrays are indistinguishable here; the
        // native side returns numbers either way and pages read
        // them numerically. Float32Array is the common case.
        return new Float32Array(value);
      }
      return value;
    };

    // Textures
    ctx.createTexture = function () { return wrap(WebGLTexture, call('createTexture')); };
    ctx.deleteTexture = function (t) {
      if (t) { call('deleteTexture', id(t)); objects.delete(id(t)); }
    };
    ctx.isTexture = function (t) { return !!t && call('isTexture', id(t)); };
    ctx.bindTexture = function (target, t) { call('bindTexture', target, id(t)); };
    ctx.texParameteri = function (target, pname, param) {
      call('texParameteri', target, pname, param);
    };
    ctx.texParameterf = function (target, pname, param) {
      call('texParameterf', target, pname, param);
    };
    ctx.getTexParameter = function (target, pname) {
      return call('getTexParameter', target, pname);
    };
    const isImageSource = (value) =>
      value != null && typeof value === 'object' &&
      (value instanceof globalThis.HTMLCanvasElement ||
       value instanceof globalThis.HTMLImageElement ||
       (typeof globalThis.HTMLVideoElement !== 'undefined' &&
        value instanceof globalThis.HTMLVideoElement) ||
       (value.width !== undefined && value.height !== undefined &&
        value.data !== undefined));
    ctx.texImage2D = function (...args) {
      if (args.length === 9) {
        const [target, level, internal, w, h, border, format, type, pixels] = args;
        call('texImage2D', target, level, internal, w, h, border, format, type,
             pixels == null ? null : pixels);
      } else if (args.length === 6) {
        const [target, level, internal, format, type, source] = args;
        if (source && source.data !== undefined && source.width !== undefined) {
          // ImageData
          call('texImage2D', target, level, internal, source.width,
               source.height, 0, format, type, source.data);
        } else {
          call('texImage2DSource', target, level, internal, format, type, source);
        }
      }
    };
    ctx.texSubImage2D = function (...args) {
      if (args.length === 9) {
        const [target, level, x, y, w, h, format, type, pixels] = args;
        call('texSubImage2D', target, level, x, y, w, h, format, type, pixels);
      } else if (args.length === 7) {
        const [target, level, x, y, format, type, source] = args;
        if (source && source.data !== undefined && source.width !== undefined) {
          call('texSubImage2D', target, level, x, y, source.width,
               source.height, format, type, source.data);
        } else {
          call('texSubImage2DSource', target, level, x, y, format, type, source);
        }
      }
    };
    ctx.copyTexImage2D = function (...args) { call('copyTexImage2D', ...args); };
    ctx.copyTexSubImage2D = function (...args) { call('copyTexSubImage2D', ...args); };

    // Framebuffers / renderbuffers
    ctx.createFramebuffer = function () {
      return wrap(WebGLFramebuffer, call('createFramebuffer'));
    };
    ctx.deleteFramebuffer = function (f) {
      if (f) { call('deleteFramebuffer', id(f)); objects.delete(id(f)); }
    };
    ctx.isFramebuffer = function (f) { return !!f && call('isFramebuffer', id(f)); };
    ctx.bindFramebuffer = function (target, f) {
      call('bindFramebuffer', target, id(f));
    };
    ctx.framebufferTexture2D = function (target, attachment, textarget, texture, level) {
      call('framebufferTexture2D', target, attachment, textarget, id(texture), level);
    };
    ctx.framebufferRenderbuffer = function (target, attachment, rbtarget, rb) {
      call('framebufferRenderbuffer', target, attachment, rbtarget, id(rb));
    };
    ctx.getFramebufferAttachmentParameter = function (target, attachment, pname) {
      const value = call('getFramebufferAttachmentParameter', target, attachment, pname);
      if (pname === CONSTANTS.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME && value != null) {
        const type = call('getFramebufferAttachmentParameter', target, attachment,
                          CONSTANTS.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE);
        return wrap(type === CONSTANTS.TEXTURE ? WebGLTexture : WebGLRenderbuffer, value);
      }
      return value;
    };
    ctx.createRenderbuffer = function () {
      return wrap(WebGLRenderbuffer, call('createRenderbuffer'));
    };
    ctx.deleteRenderbuffer = function (r) {
      if (r) { call('deleteRenderbuffer', id(r)); objects.delete(id(r)); }
    };
    ctx.isRenderbuffer = function (r) { return !!r && call('isRenderbuffer', id(r)); };
    ctx.bindRenderbuffer = function (target, r) {
      call('bindRenderbuffer', target, id(r));
    };
    ctx.renderbufferStorage = function (...args) {
      call('renderbufferStorage', ...args);
    };
    ctx.getRenderbufferParameter = function (target, pname) {
      return call('getRenderbufferParameter', target, pname);
    };

    ctx.readPixels = function (x, y, w, h, format, type, dst) {
      const bytes = call('readPixels', x, y, w, h, format, type);
      if (typeof bytes === 'string') {
        const err = new Error('readPixels: the canvas is tainted by cross-origin data');
        err.name = bytes;
        throw err;
      }
      if (bytes && dst) {
        dst.set(bytes.subarray(0, Math.min(bytes.length, dst.length)));
      }
    };

    return ctx;
  };
})();
