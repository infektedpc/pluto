// WebGL 1.0 + WebGL2 shape (record 170; round R15,
// Erin 2026-12-18 "continue to do rounds and rounds of
// js api's" — WebGL depth 80 in tok-js/docs/
// WEB-API-NEXT.md).
//
// ONE implementation, run verbatim in both engines (the
// family precedent): QuickJS evals it in
// bindings/webgl.rs install_webgl; tok-js evals it as
// prelude part 8 (build.rs). The native crossing is one
// dispatch function per context (QuickJS closure / tok
// host op 1087) into DomHost::webgl_call, whose host
// owns the real pluto-paint WebGlContext (wgpu; GLSL ES
// 1.00 translated to WGSL). This file owns the
// page-visible WebIDL shape: interface prototypes,
// constants, brand checks, argument conversion,
// extension objects, context-lost defaults.
//
// Probe first (2026-12-18, sandbox): no Vulkan ICD, so
// no wgpu adapter — getContext('webgl') returned null
// in BOTH engines and fired webglcontextcreationerror;
// the dom_stage_m "WebGL error-text differential" was
// the test script dereferencing that null (engine
// TypeError text differs, behaviour did not). On a
// host with an adapter (Joel's box) the same path
// creates the real context; differential scripts
// branch on null identically and exercise the real
// pipeline when a context exists. Never fake pixels.
//
// Honest limits, matching the native side: there is no
// WebGL2 host, so Stage 1C hides WebGL2RenderingContext
// and the WebGL2-only object interfaces entirely —
// presence sent sites down a WebGL2 path that always
// failed instead of their WebGL1 fallback. The shape
// implementation stays internal for host wiring, and
// getContext('webgl2') still fails creation (null +
// webglcontextcreationerror on a fresh canvas, silent
// null on a canvas another mode owns; a failed webgl2
// attempt does not own the canvas, so a following
// getContext('webgl') fallback still works). No
// instancing / MRT / compressed or float textures in
// WebGL1 either. Extensions that return non-null are
// real: OES_standard_derivatives,
// OES_element_index_uint, WEBGL_lose_context,
// WEBGL_debug_renderer_info; everything else is null
// and absent from getSupportedExtensions.
(function () {
  "use strict";
  var G = globalThis;
  var registry = G[Symbol.for("pluto.registry")];
  if (!registry) return;

  // ---------- WebIDL helpers ----------
  function defGlobal(name, value) {
    Object.defineProperty(G, name, {
      value: value, writable: true, enumerable: false,
      configurable: true
    });
  }
  function finishCtor(ctor, name, length, proto) {
    Object.defineProperty(ctor, "name", {
      value: name, configurable: true
    });
    Object.defineProperty(ctor, "length", {
      value: length, configurable: true
    });
    Object.defineProperty(ctor, "prototype", {
      value: proto, writable: false, enumerable: false,
      configurable: false
    });
    Object.defineProperty(proto, "constructor", {
      value: ctor, writable: true, enumerable: false,
      configurable: true
    });
    Object.defineProperty(proto, Symbol.toStringTag, {
      value: name, configurable: true
    });
    return ctor;
  }
  function illegalCtor(name, parentProto) {
    var proto = parentProto
      ? Object.create(parentProto) : {};
    var ctor = function () {
      throw new TypeError("Failed to construct '" + name +
        "': Illegal constructor");
    };
    finishCtor(ctor, name, 0, proto);
    defGlobal(name, ctor);
    return ctor;
  }
  function defMethod(proto, name, length, fn) {
    Object.defineProperty(fn, "name", {
      value: name, configurable: true
    });
    Object.defineProperty(fn, "length", {
      value: length, configurable: true
    });
    Object.defineProperty(proto, name, {
      value: fn, writable: true, enumerable: false,
      configurable: true
    });
  }
  function defGetter(proto, name, fn) {
    Object.defineProperty(fn, "name", {
      value: "get " + name, configurable: true
    });
    Object.defineProperty(proto, name, {
      get: fn, enumerable: true, configurable: true
    });
  }
  function defConstants(ctor, table) {
    Object.keys(table).forEach(function (name) {
      var desc = {
        value: table[name], writable: false,
        enumerable: true, configurable: false
      };
      Object.defineProperty(ctor, name, desc);
      Object.defineProperty(ctor.prototype, name, desc);
    });
  }
  function illegalInvocation(iface, method) {
    return new TypeError("Failed to execute '" + method +
      "' on '" + iface + "': Illegal invocation");
  }
  function argCount(iface, method, args, required) {
    if (args.length < required) {
      throw new TypeError("Failed to execute '" + method +
        "' on '" + iface + "': " + required +
        " arguments required, but only " + args.length +
        " present.");
    }
  }
  function toNumber(v) {
    if (typeof v === "bigint") {
      throw new TypeError(
        "Cannot convert a BigInt value to a number");
    }
    return Number(v);
  }
  function toInt(v) { return toNumber(v) | 0; }
  function toUint(v) { return toNumber(v) >>> 0; }
  function toFloat(v) { return toNumber(v); }
  function domString(v) {
    if (typeof v === "symbol") {
      throw new TypeError(
        "Cannot convert a Symbol value to a string");
    }
    return String(v);
  }

  // ---------- constants ----------
  var CONSTANTS = {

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
  for (var ti = 1; ti < 32; ti++) {
    CONSTANTS["TEXTURE" + ti] = 0x84C0 + ti;
  }

  // WebGL2-only constants (shape; no WebGL2 host — see
  // header). Values are the Khronos WebGL2 IDL enums.
  var CONSTANTS2 = {
    READ_BUFFER: 0x0C02, UNPACK_ROW_LENGTH: 0x0CF2,
    UNPACK_SKIP_ROWS: 0x0CF3, UNPACK_SKIP_PIXELS: 0x0CF4,
    PACK_ROW_LENGTH: 0x0D02, PACK_SKIP_ROWS: 0x0D03,
    PACK_SKIP_PIXELS: 0x0D04, COLOR: 0x1800,
    DEPTH: 0x1801, STENCIL: 0x1802, RED: 0x1903,
    RGB8: 0x8051, RGBA8: 0x8058, RGB10_A2: 0x8059,
    TEXTURE_BINDING_3D: 0x806A, UNPACK_SKIP_IMAGES: 0x806B,
    UNPACK_IMAGE_HEIGHT: 0x806C, TEXTURE_3D: 0x806F,
    TEXTURE_WRAP_R: 0x8072, MAX_3D_TEXTURE_SIZE: 0x8073,
    UNSIGNED_INT_2_10_10_10_REV: 0x8368,
    MAX_ELEMENTS_VERTICES: 0x80E8,
    MAX_ELEMENTS_INDICES: 0x80E9, TEXTURE_MIN_LOD: 0x813A,
    TEXTURE_MAX_LOD: 0x813B, TEXTURE_BASE_LEVEL: 0x813C,
    TEXTURE_MAX_LEVEL: 0x813D, MIN: 0x8007, MAX: 0x8008,
    DEPTH_COMPONENT24: 0x81A6, MAX_TEXTURE_LOD_BIAS: 0x84FD,
    TEXTURE_COMPARE_MODE: 0x884C,
    TEXTURE_COMPARE_FUNC: 0x884D, CURRENT_QUERY: 0x8865,
    QUERY_RESULT: 0x8866, QUERY_RESULT_AVAILABLE: 0x8867,
    STREAM_READ: 0x88E1, STREAM_COPY: 0x88E2,
    STATIC_READ: 0x88E5, STATIC_COPY: 0x88E6,
    DYNAMIC_READ: 0x88E9, DYNAMIC_COPY: 0x88EA,
    MAX_DRAW_BUFFERS: 0x8824,
    MAX_FRAGMENT_UNIFORM_COMPONENTS: 0x8B49,
    MAX_VERTEX_UNIFORM_COMPONENTS: 0x8B4A,
    SAMPLER_3D: 0x8B5F, SAMPLER_2D_SHADOW: 0x8B62,
    FRAGMENT_SHADER_DERIVATIVE_HINT: 0x8B8B,
    PIXEL_PACK_BUFFER: 0x88EB, PIXEL_UNPACK_BUFFER: 0x88EC,
    PIXEL_PACK_BUFFER_BINDING: 0x88ED,
    PIXEL_UNPACK_BUFFER_BINDING: 0x88EF,
    FLOAT_MAT2x3: 0x8B65, FLOAT_MAT2x4: 0x8B66,
    FLOAT_MAT3x2: 0x8B67, FLOAT_MAT3x4: 0x8B68,
    FLOAT_MAT4x2: 0x8B69, FLOAT_MAT4x3: 0x8B6A,
    SRGB: 0x8C40, SRGB8: 0x8C41, SRGB8_ALPHA8: 0x8C43,
    COMPARE_REF_TO_TEXTURE: 0x884E, RGBA32F: 0x8814,
    RGB32F: 0x8815, RGBA16F: 0x881A, RGB16F: 0x881B,
    VERTEX_ATTRIB_ARRAY_INTEGER: 0x88FD,
    MAX_ARRAY_TEXTURE_LAYERS: 0x88FF,
    MIN_PROGRAM_TEXEL_OFFSET: 0x8904,
    MAX_PROGRAM_TEXEL_OFFSET: 0x8905,
    MAX_VARYING_COMPONENTS: 0x8B4B,
    TEXTURE_2D_ARRAY: 0x8C1A,
    TEXTURE_BINDING_2D_ARRAY: 0x8C1D,
    R11F_G11F_B10F: 0x8C3A,
    UNSIGNED_INT_10F_11F_11F_REV: 0x8C3B,
    RGB9_E5: 0x8C3D, UNSIGNED_INT_5_9_9_9_REV: 0x8C3E,
    TRANSFORM_FEEDBACK_BUFFER_MODE: 0x8C7F,
    MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS: 0x8C80,
    TRANSFORM_FEEDBACK_VARYINGS: 0x8C83,
    TRANSFORM_FEEDBACK_BUFFER_START: 0x8C84,
    TRANSFORM_FEEDBACK_BUFFER_SIZE: 0x8C85,
    TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN: 0x8C88,
    RASTERIZER_DISCARD: 0x8C89,
    MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS: 0x8C8A,
    MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS: 0x8C8B,
    INTERLEAVED_ATTRIBS: 0x8C8C, SEPARATE_ATTRIBS: 0x8C8D,
    TRANSFORM_FEEDBACK_BUFFER: 0x8C8E,
    TRANSFORM_FEEDBACK_BUFFER_BINDING: 0x8C8F,
    RGBA32UI: 0x8D70, RGB32UI: 0x8D71, RGBA16UI: 0x8D76,
    RGB16UI: 0x8D77, RGBA8UI: 0x8D7C, RGB8UI: 0x8D7D,
    RGBA32I: 0x8D82, RGB32I: 0x8D83, RGBA16I: 0x8D88,
    RGB16I: 0x8D89, RGBA8I: 0x8D8E, RGB8I: 0x8D8F,
    RED_INTEGER: 0x8D94, RGB_INTEGER: 0x8D98,
    RGBA_INTEGER: 0x8D99, SAMPLER_2D_ARRAY: 0x8DC1,
    SAMPLER_2D_ARRAY_SHADOW: 0x8DC4,
    SAMPLER_CUBE_SHADOW: 0x8DC5,
    UNSIGNED_INT_VEC2: 0x8DC6, UNSIGNED_INT_VEC3: 0x8DC7,
    UNSIGNED_INT_VEC4: 0x8DC8, INT_SAMPLER_2D: 0x8DCA,
    INT_SAMPLER_3D: 0x8DCB, INT_SAMPLER_CUBE: 0x8DCC,
    INT_SAMPLER_2D_ARRAY: 0x8DCF,
    UNSIGNED_INT_SAMPLER_2D: 0x8DD2,
    UNSIGNED_INT_SAMPLER_3D: 0x8DD3,
    UNSIGNED_INT_SAMPLER_CUBE: 0x8DD4,
    UNSIGNED_INT_SAMPLER_2D_ARRAY: 0x8DD7,
    DEPTH_COMPONENT32F: 0x8CAC, DEPTH32F_STENCIL8: 0x8CAD,
    FLOAT_32_UNSIGNED_INT_24_8_REV: 0x8DAD,
    FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING: 0x8210,
    FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE: 0x8211,
    FRAMEBUFFER_ATTACHMENT_RED_SIZE: 0x8212,
    FRAMEBUFFER_ATTACHMENT_GREEN_SIZE: 0x8213,
    FRAMEBUFFER_ATTACHMENT_BLUE_SIZE: 0x8214,
    FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE: 0x8215,
    FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE: 0x8216,
    FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE: 0x8217,
    FRAMEBUFFER_DEFAULT: 0x8218,
    UNSIGNED_INT_24_8: 0x84FA, DEPTH24_STENCIL8: 0x88F0,
    UNSIGNED_NORMALIZED: 0x8C17,
    DRAW_FRAMEBUFFER_BINDING: 0x8CA6,
    READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9,
    READ_FRAMEBUFFER_BINDING: 0x8CAA,
    RENDERBUFFER_SAMPLES: 0x8CAB,
    FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER: 0x8CD4,
    MAX_COLOR_ATTACHMENTS: 0x8CDF, SAMPLER_BINDING: 0x8919,
    R8: 0x8229, RG8: 0x822B, R16F: 0x822D, R32F: 0x822E,
    RG16F: 0x822F, RG32F: 0x8230, R8I: 0x8231,
    R8UI: 0x8232, R16I: 0x8233, R16UI: 0x8234,
    R32I: 0x8235, R32UI: 0x8236, RG8I: 0x8237,
    RG8UI: 0x8238, RG16I: 0x8239, RG16UI: 0x823A,
    RG32I: 0x823B, RG32UI: 0x823C,
    VERTEX_ARRAY_BINDING: 0x85B5, R8_SNORM: 0x8F94,
    RG8_SNORM: 0x8F95, RGB8_SNORM: 0x8F96,
    RGBA8_SNORM: 0x8F97, SIGNED_NORMALIZED: 0x8F9C,
    COPY_READ_BUFFER: 0x8F36, COPY_WRITE_BUFFER: 0x8F37,
    COPY_READ_BUFFER_BINDING: 0x8F36,
    COPY_WRITE_BUFFER_BINDING: 0x8F37,
    UNIFORM_BUFFER: 0x8A11, UNIFORM_BUFFER_BINDING: 0x8A28,
    UNIFORM_BUFFER_START: 0x8A29,
    UNIFORM_BUFFER_SIZE: 0x8A2A,
    MAX_VERTEX_UNIFORM_BLOCKS: 0x8A2B,
    MAX_FRAGMENT_UNIFORM_BLOCKS: 0x8A2D,
    MAX_COMBINED_UNIFORM_BLOCKS: 0x8A2E,
    MAX_UNIFORM_BUFFER_BINDINGS: 0x8A2F,
    MAX_UNIFORM_BLOCK_SIZE: 0x8A30,
    MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS: 0x8A31,
    MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS: 0x8A33,
    UNIFORM_BUFFER_OFFSET_ALIGNMENT: 0x8A34,
    ACTIVE_UNIFORM_BLOCKS: 0x8A36, UNIFORM_TYPE: 0x8A37,
    UNIFORM_SIZE: 0x8A38, UNIFORM_BLOCK_INDEX: 0x8A3A,
    UNIFORM_OFFSET: 0x8A3B, UNIFORM_ARRAY_STRIDE: 0x8A3C,
    UNIFORM_MATRIX_STRIDE: 0x8A3D,
    UNIFORM_IS_ROW_MAJOR: 0x8A3E,
    UNIFORM_BLOCK_BINDING: 0x8A3F,
    UNIFORM_BLOCK_DATA_SIZE: 0x8A40,
    UNIFORM_BLOCK_ACTIVE_UNIFORMS: 0x8A42,
    UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES: 0x8A43,
    UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER: 0x8A44,
    UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER: 0x8A46,
    INVALID_INDEX: 0xFFFFFFFF,
    MAX_VERTEX_OUTPUT_COMPONENTS: 0x9122,
    MAX_FRAGMENT_INPUT_COMPONENTS: 0x9125,
    MAX_SERVER_WAIT_TIMEOUT: 0x9111,
    OBJECT_TYPE: 0x9112, SYNC_CONDITION: 0x9113,
    SYNC_STATUS: 0x9114, SYNC_FLAGS: 0x9115,
    SYNC_FENCE: 0x9116, SYNC_GPU_COMMANDS_COMPLETE: 0x9117,
    UNSIGNALED: 0x9118, SIGNALED: 0x9119,
    ALREADY_SIGNALED: 0x911A, TIMEOUT_EXPIRED: 0x911B,
    CONDITION_SATISFIED: 0x911C, WAIT_FAILED: 0x911D,
    SYNC_FLUSH_COMMANDS_BIT: 0x00000001,
    VERTEX_ATTRIB_ARRAY_DIVISOR: 0x88FE,
    ANY_SAMPLES_PASSED: 0x8C2F,
    ANY_SAMPLES_PASSED_CONSERVATIVE: 0x8D6A,
    TRANSFORM_FEEDBACK: 0x8E22,
    TRANSFORM_FEEDBACK_PAUSED: 0x8E23,
    TRANSFORM_FEEDBACK_ACTIVE: 0x8E24,
    TRANSFORM_FEEDBACK_BINDING: 0x8E25,
    TEXTURE_IMMUTABLE_FORMAT: 0x912F,
    MAX_ELEMENT_INDEX: 0x8D6B,
    TEXTURE_IMMUTABLE_LEVELS: 0x82DF,
    TIMEOUT_IGNORED: -1,
    MAX_CLIENT_WAIT_TIMEOUT_WEBGL: 0x9247,
    RG: 0x8227, RG_INTEGER: 0x8228
  };
  for (var di = 0; di < 16; di++) {
    CONSTANTS2["DRAW_BUFFER" + di] = 0x8825 + di;
    if (di > 0) {
      CONSTANTS2["COLOR_ATTACHMENT" + di] = 0x8CE0 + di;
    }
  }

  // ---------- interfaces ----------
  var WebGLObject = illegalCtor("WebGLObject");
  var objProto = WebGLObject.prototype;
  function objectCtor(name) {
    return illegalCtor(name, objProto);
  }
  var WebGLBuffer = objectCtor("WebGLBuffer");
  var WebGLTexture = objectCtor("WebGLTexture");
  var WebGLProgram = objectCtor("WebGLProgram");
  var WebGLShader = objectCtor("WebGLShader");
  var WebGLFramebuffer = objectCtor("WebGLFramebuffer");
  var WebGLRenderbuffer = objectCtor("WebGLRenderbuffer");
  var WebGLUniformLocation =
    illegalCtor("WebGLUniformLocation");
  var WebGLActiveInfo = illegalCtor("WebGLActiveInfo");
  ["name", "size", "type"].forEach(function (field) {
    defGetter(WebGLActiveInfo.prototype, field, function () {
      var slot = infoSlots.get(this);
      if (!slot) {
        throw illegalInvocation("WebGLActiveInfo", field);
      }
      return slot[field];
    });
  });
  var WebGLShaderPrecisionFormat =
    illegalCtor("WebGLShaderPrecisionFormat");
  ["rangeMin", "rangeMax", "precision"].forEach(
    function (field) {
      defGetter(WebGLShaderPrecisionFormat.prototype, field,
        function () {
          var slot = infoSlots.get(this);
          if (!slot) {
            throw illegalInvocation(
              "WebGLShaderPrecisionFormat", field);
          }
          return slot[field];
        });
    });
  var infoSlots = new WeakMap();

  // WebGL2 object interfaces (shape only).
  var WebGLVertexArrayObject =
    objectCtor("WebGLVertexArrayObject");
  var WebGLQuery = objectCtor("WebGLQuery");
  var WebGLSampler = objectCtor("WebGLSampler");
  var WebGLSync = objectCtor("WebGLSync");
  var WebGLTransformFeedback =
    objectCtor("WebGLTransformFeedback");

  var WebGLRenderingContext =
    illegalCtor("WebGLRenderingContext");
  var WebGL2RenderingContext =
    illegalCtor("WebGL2RenderingContext");
  defConstants(WebGLRenderingContext, CONSTANTS);
  defConstants(WebGL2RenderingContext, CONSTANTS);
  defConstants(WebGL2RenderingContext, CONSTANTS2);
  // Stage 1C: WebGL2 names hidden (see header). The
  // constructors/prototypes stay internal; only the
  // global exposure goes.
  ["WebGL2RenderingContext", "WebGLVertexArrayObject",
   "WebGLQuery", "WebGLSampler", "WebGLSync",
   "WebGLTransformFeedback"].forEach(function (name) {
    try { delete G[name]; } catch (e) { /* locked */ }
  });

  // Extension interfaces.
  var extSlots = new WeakMap();
  var OES_standard_derivatives =
    illegalCtor("OES_standard_derivatives");
  defConstants(OES_standard_derivatives, {
    FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8B8B
  });
  var OES_element_index_uint =
    illegalCtor("OES_element_index_uint");
  var WEBGL_debug_renderer_info =
    illegalCtor("WEBGL_debug_renderer_info");
  defConstants(WEBGL_debug_renderer_info, {
    UNMASKED_VENDOR_WEBGL: 0x9245,
    UNMASKED_RENDERER_WEBGL: 0x9246
  });
  var WEBGL_lose_context = illegalCtor("WEBGL_lose_context");
  defMethod(WEBGL_lose_context.prototype, "loseContext", 0,
    function () {
      var state = extSlots.get(this);
      if (!state) {
        throw illegalInvocation("WEBGL_lose_context",
          "loseContext");
      }
      loseContext(state);
    });
  defMethod(WEBGL_lose_context.prototype, "restoreContext",
    0, function () {
      var state = extSlots.get(this);
      if (!state) {
        throw illegalInvocation("WEBGL_lose_context",
          "restoreContext");
      }
      restoreContext(state);
    });

  // WebGLContextEvent: legal ctor, Event chain.
  var ctxEventSlots = new WeakMap();
  var WebGLContextEvent = function (type, init) {
    if (!(this instanceof WebGLContextEvent)) {
      throw new TypeError("Failed to construct " +
        "'WebGLContextEvent': Please use the 'new' " +
        "operator, this DOM object constructor cannot be " +
        "called as a function.");
    }
    var dict = init && typeof init === "object" ? init : {};
    var message = dict.statusMessage === undefined
      ? "" : domString(dict.statusMessage);
    var ev = new G.Event(domString(type), dict);
    var thisProto = Object.getPrototypeOf(this);
    try {
      Object.setPrototypeOf(ev,
        thisProto || WebGLContextEvent.prototype);
    } catch (e) { /* locked */ }
    ctxEventSlots.set(ev, message);
    if (this !== ev) {
      // tok-js derived ctors ignore the return override;
      // initialise the subclass `this` the same way.
      ctxEventSlots.set(this, message);
      ["type", "bubbles", "cancelable", "composed",
       "isTrusted", "eventPhase", "defaultPrevented",
       "timeStamp"].forEach(function (field) {
        try {
          if (ev[field] !== undefined) this[field] = ev[field];
        } catch (e) { /* read-only field */ }
      }.bind(this));
    }
    return ev;
  };
  var ctxEventProto = Object.create(
    G.Event ? G.Event.prototype : Object.prototype);
  finishCtor(WebGLContextEvent, "WebGLContextEvent", 1,
    ctxEventProto);
  if (G.Event) {
    try { Object.setPrototypeOf(WebGLContextEvent, G.Event); }
    catch (e) { /* locked */ }
  }
  defGetter(ctxEventProto, "statusMessage", function () {
    if (!ctxEventSlots.has(this)) {
      throw illegalInvocation("WebGLContextEvent",
        "statusMessage");
    }
    return ctxEventSlots.get(this);
  });
  defGlobal("WebGLContextEvent", WebGLContextEvent);

  // ---------- context state ----------
  var ctxSlots = new WeakMap(); // ctx -> state
  var objSlots = new WeakMap(); // wrapper -> {state,id,kind}
  var locSlots = new WeakMap(); // location -> {state,program,leaf}

  function fireContextEvent(canvas, type, cancelable,
      message) {
    var ev = new WebGLContextEvent(type, {
      cancelable: !!cancelable,
      statusMessage: message || ""
    });
    canvas.dispatchEvent(ev);
    return ev;
  }
  function loseContext(state) {
    if (state.lost) return;
    state.dispatch("loseContext", []);
    state.lost = true;
    var ev = fireContextEvent(state.canvas,
      "webglcontextlost", true, "");
    // Spec: an uncanceled lost event means the context
    // will not be restored.
    state.restoreAllowed = ev.defaultPrevented;
  }
  function restoreContext(state) {
    if (!state.lost || !state.restoreAllowed) return;
    state.dispatch("restoreContext", []);
    state.lost = false;
    state.objects.clear();
    state.locations.clear();
    state.jsErrors = [];
    fireContextEvent(state.canvas, "webglcontextrestored",
      false, "");
  }

  // ---------- context methods ----------
  // One table installed on both context prototypes. Only
  // WebGL1 instances carry a brand slot (there is no
  // WebGL2 host), so WebGL2 prototype methods always
  // throw Illegal invocation — no fake context exists
  // for them to run on.
  function defineContextMethods(proto, iface) {
    function brand(self, method) {
      var state = ctxSlots.get(self);
      if (!state) throw illegalInvocation(iface, method);
      return state;
    }
    function method(name, length, fn) {
      defMethod(proto, name, length, function () {
        var state = brand(this, name);
        return fn(state, arguments);
      });
    }
    // Object argument: null/undefined per nullable,
    // branded wrapper of the right kind, else TypeError.
    // A wrapper from another context queues
    // INVALID_OPERATION and yields the CROSS sentinel.
    var CROSS = { cross: true };
    function objArg(state, methodName, value, kind,
        nullable) {
      if (value === null || value === undefined) {
        if (nullable) return null;
        throw new TypeError("Failed to execute '" +
          methodName + "' on '" + iface +
          "': parameter 1 is not of type '" + kind + "'.");
      }
      var slot = (typeof value === "object" ||
        typeof value === "function")
        ? objSlots.get(value) : undefined;
      if (!slot || slot.kind !== kind) {
        throw new TypeError("Failed to execute '" +
          methodName + "' on '" + iface +
          "': parameter 1 is not of type '" + kind + "'.");
      }
      if (slot.state !== state) {
        state.jsErrors.push(CONSTANTS.INVALID_OPERATION);
        return CROSS;
      }
      return slot.id;
    }
    function wrap(state, ctor, kind, nativeId) {
      if (nativeId === null || nativeId === undefined) {
        return null;
      }
      var obj = state.objects.get(nativeId);
      if (!obj) {
        obj = Object.create(ctor.prototype);
        objSlots.set(obj,
          { state: state, id: nativeId, kind: kind });
        state.objects.set(nativeId, obj);
      }
      return obj;
    }
    function call(state, op) {
      var args = [];
      for (var i = 2; i < arguments.length; i++) {
        args.push(arguments[i]);
      }
      return state.dispatch(op, args);
    }

    defGetter(proto, "canvas", function () {
      return brand(this, "canvas").canvas;
    });
    defGetter(proto, "drawingBufferWidth", function () {
      var state = brand(this, "drawingBufferWidth");
      if (state.lost) return 0;
      var size = call(state, "drawingBufferSize");
      return size ? size[0] : 0;
    });
    defGetter(proto, "drawingBufferHeight", function () {
      var state = brand(this, "drawingBufferHeight");
      if (state.lost) return 0;
      var size = call(state, "drawingBufferSize");
      return size ? size[1] : 0;
    });

    method("getContextAttributes", 0, function (state) {
      if (state.lost) return null;
      return call(state, "getContextAttributes");
    });
    method("isContextLost", 0, function (state) {
      return !!call(state, "isContextLost");
    });
    method("getSupportedExtensions", 0, function (state) {
      if (state.lost) return null;
      return call(state, "getSupportedExtensions");
    });
    method("getExtension", 1, function (state, args) {
      argCount(iface, "getExtension", args, 1);
      if (state.lost) return null;
      var raw = domString(args[0]);
      var lower = raw.toLowerCase()
        .replace(/^(webkit_|moz_)/, "");
      var canonical = {
        "oes_standard_derivatives":
          "OES_standard_derivatives",
        "oes_element_index_uint": "OES_element_index_uint",
        "webgl_lose_context": "WEBGL_lose_context",
        "webgl_debug_renderer_info":
          "WEBGL_debug_renderer_info"
      }[lower];
      if (!canonical) return null;
      if (state.extensions.has(canonical)) {
        return state.extensions.get(canonical);
      }
      if (!call(state, "getExtension", canonical)) {
        return null;
      }
      var ctor = {
        "OES_standard_derivatives": OES_standard_derivatives,
        "OES_element_index_uint": OES_element_index_uint,
        "WEBGL_lose_context": WEBGL_lose_context,
        "WEBGL_debug_renderer_info":
          WEBGL_debug_renderer_info
      }[canonical];
      var ext = Object.create(ctor.prototype);
      extSlots.set(ext, state);
      state.extensions.set(canonical, ext);
      return ext;
    });
    method("getError", 0, function (state) {
      if (state.jsErrors.length) {
        return state.jsErrors.shift();
      }
      return call(state, "getError");
    });

    var objectParams = {};
    objectParams[CONSTANTS.ARRAY_BUFFER_BINDING] =
      [WebGLBuffer, "WebGLBuffer"];
    objectParams[CONSTANTS.ELEMENT_ARRAY_BUFFER_BINDING] =
      [WebGLBuffer, "WebGLBuffer"];
    objectParams[CONSTANTS.CURRENT_PROGRAM] =
      [WebGLProgram, "WebGLProgram"];
    objectParams[CONSTANTS.FRAMEBUFFER_BINDING] =
      [WebGLFramebuffer, "WebGLFramebuffer"];
    objectParams[CONSTANTS.RENDERBUFFER_BINDING] =
      [WebGLRenderbuffer, "WebGLRenderbuffer"];
    objectParams[CONSTANTS.TEXTURE_BINDING_2D] =
      [WebGLTexture, "WebGLTexture"];
    objectParams[CONSTANTS.TEXTURE_BINDING_CUBE_MAP] =
      [WebGLTexture, "WebGLTexture"];
    var int32Params = {};
    [CONSTANTS.VIEWPORT, CONSTANTS.SCISSOR_BOX,
     CONSTANTS.MAX_VIEWPORT_DIMS].forEach(function (p) {
      int32Params[p] = true;
    });
    var float32Params = {};
    [CONSTANTS.COLOR_CLEAR_VALUE, CONSTANTS.BLEND_COLOR,
     CONSTANTS.DEPTH_RANGE,
     CONSTANTS.ALIASED_LINE_WIDTH_RANGE,
     CONSTANTS.ALIASED_POINT_SIZE_RANGE].forEach(
      function (p) { float32Params[p] = true; });
    method("getParameter", 1, function (state, args) {
      argCount(iface, "getParameter", args, 1);
      if (state.lost) return null;
      var pname = toUint(args[0]);
      var value = call(state, "getParameter", pname);
      if (value === null || value === undefined) return null;
      if (objectParams[pname]) {
        return wrap(state, objectParams[pname][0],
          objectParams[pname][1], value);
      }
      if (int32Params[pname]) return new Int32Array(value);
      if (float32Params[pname]) {
        return new Float32Array(value);
      }
      if (pname === CONSTANTS.COLOR_WRITEMASK) {
        return value.map(function (v) { return !!v; });
      }
      if (pname === CONSTANTS.COMPRESSED_TEXTURE_FORMATS) {
        return new Uint32Array(value);
      }
      return value;
    });
    method("isEnabled", 1, function (state, args) {
      argCount(iface, "isEnabled", args, 1);
      if (state.lost) return false;
      return !!call(state, "isEnabled", toUint(args[0]));
    });

    // Plain forwarding: [name, length, converters] where
    // each converter is u (GLenum/uint), i (GLint),
    // f (GLfloat), b (boolean). Lost context: no-op,
    // except checkFramebufferStatus returns 0.
    var plain = [
      ["enable", 1, "u"], ["disable", 1, "u"],
      ["viewport", 4, "iiii"], ["scissor", 4, "iiii"],
      ["clearColor", 4, "ffff"], ["clearDepth", 1, "f"],
      ["clearStencil", 1, "i"], ["clear", 1, "u"],
      ["colorMask", 4, "bbbb"], ["depthMask", 1, "b"],
      ["depthFunc", 1, "u"], ["depthRange", 2, "ff"],
      ["blendFunc", 2, "uu"],
      ["blendFuncSeparate", 4, "uuuu"],
      ["blendEquation", 1, "u"],
      ["blendEquationSeparate", 2, "uu"],
      ["blendColor", 4, "ffff"], ["cullFace", 1, "u"],
      ["frontFace", 1, "u"], ["stencilFunc", 3, "uiu"],
      ["stencilFuncSeparate", 4, "uuiu"],
      ["stencilOp", 3, "uuu"],
      ["stencilOpSeparate", 4, "uuuu"],
      ["stencilMask", 1, "u"],
      ["stencilMaskSeparate", 2, "uu"],
      ["polygonOffset", 2, "ff"], ["lineWidth", 1, "f"],
      ["hint", 2, "uu"], ["pixelStorei", 2, "ui"],
      ["activeTexture", 1, "u"],
      ["generateMipmap", 1, "u"],
      ["drawArrays", 3, "uii"],
      ["drawElements", 4, "uiiu"],
      ["flush", 0, ""], ["finish", 0, ""],
      ["checkFramebufferStatus", 1, "u"]
    ];
    plain.forEach(function (spec) {
      var name = spec[0], length = spec[1], conv = spec[2];
      method(name, length, function (state, args) {
        argCount(iface, name, args, length);
        if (state.lost) {
          return name === "checkFramebufferStatus"
            ? 0 : undefined;
        }
        var out = [state, name];
        for (var i = 0; i < length; i++) {
          var c = conv.charAt(i);
          out.push(c === "u" ? toUint(args[i])
            : c === "i" ? toInt(args[i])
            : c === "f" ? toFloat(args[i]) : !!args[i]);
        }
        return call.apply(null, out);
      });
    });

    // Buffers
    method("createBuffer", 0, function (state) {
      if (state.lost) return null;
      return wrap(state, WebGLBuffer, "WebGLBuffer",
        call(state, "createBuffer"));
    });
    method("deleteBuffer", 1, function (state, args) {
      argCount(iface, "deleteBuffer", args, 1);
      var id = objArg(state, "deleteBuffer", args[0],
        "WebGLBuffer", true);
      if (id === null || id === CROSS || state.lost) return;
      call(state, "deleteBuffer", id);
      state.objects.delete(id);
    });
    method("isBuffer", 1, function (state, args) {
      argCount(iface, "isBuffer", args, 1);
      var id = objArg(state, "isBuffer", args[0],
        "WebGLBuffer", true);
      if (id === null || id === CROSS || state.lost) {
        return false;
      }
      return !!call(state, "isBuffer", id);
    });
    method("bindBuffer", 2, function (state, args) {
      argCount(iface, "bindBuffer", args, 2);
      var id = objArg(state, "bindBuffer", args[1],
        "WebGLBuffer", true);
      if (id === CROSS || state.lost) return;
      call(state, "bindBuffer", toUint(args[0]), id);
    });
    method("bufferData", 3, function (state, args) {
      argCount(iface, "bufferData", args, 3);
      if (state.lost) return;
      var data = args[1];
      if (data !== null && data !== undefined &&
          typeof data !== "number" &&
          !(data instanceof ArrayBuffer) &&
          !ArrayBuffer.isView(data)) {
        throw new TypeError("Failed to execute " +
          "'bufferData' on '" + iface + "': parameter 2 " +
          "is not of type 'BufferSource'.");
      }
      call(state, "bufferData", toUint(args[0]),
        data === undefined ? null : data,
        toUint(args[2]));
    });
    method("bufferSubData", 3, function (state, args) {
      argCount(iface, "bufferSubData", args, 3);
      if (state.lost) return;
      call(state, "bufferSubData", toUint(args[0]),
        toInt(args[1]), args[2]);
    });
    method("getBufferParameter", 2, function (state, args) {
      argCount(iface, "getBufferParameter", args, 2);
      if (state.lost) return null;
      return call(state, "getBufferParameter",
        toUint(args[0]), toUint(args[1]));
    });

    // Vertex attribs
    method("vertexAttribPointer", 6, function (state, args) {
      argCount(iface, "vertexAttribPointer", args, 6);
      if (state.lost) return;
      call(state, "vertexAttribPointer", toUint(args[0]),
        toInt(args[1]), toUint(args[2]), !!args[3],
        toInt(args[4]), toInt(args[5]));
    });
    method("enableVertexAttribArray", 1,
      function (state, args) {
        argCount(iface, "enableVertexAttribArray", args, 1);
        if (state.lost) return;
        call(state, "enableVertexAttribArray",
          toUint(args[0]));
      });
    method("disableVertexAttribArray", 1,
      function (state, args) {
        argCount(iface, "disableVertexAttribArray", args, 1);
        if (state.lost) return;
        call(state, "disableVertexAttribArray",
          toUint(args[0]));
      });
    [1, 2, 3, 4].forEach(function (n) {
      method("vertexAttrib" + n + "f", n + 1,
        function (state, args) {
          argCount(iface, "vertexAttrib" + n + "f", args,
            n + 1);
          if (state.lost) return;
          var values = [];
          for (var i = 0; i < n; i++) {
            values.push(toFloat(args[i + 1]));
          }
          call(state, "vertexAttrib", toUint(args[0]),
            values);
        });
      method("vertexAttrib" + n + "fv", 2,
        function (state, args) {
          argCount(iface, "vertexAttrib" + n + "fv", args,
            2);
          if (state.lost) return;
          call(state, "vertexAttrib", toUint(args[0]),
            seqFloats(args[1], n));
        });
    });
    function seqFloats(value, limit) {
      if (value === null || value === undefined ||
          typeof value === "number" ||
          typeof value.length !== "number") {
        throw new TypeError("Failed to execute on '" +
          iface + "': parameter is not a sequence.");
      }
      var out = [];
      var count = limit === undefined
        ? value.length : Math.min(limit, value.length);
      for (var i = 0; i < count; i++) {
        out.push(toFloat(value[i]));
      }
      return out;
    }
    function seqInts(value) {
      if (value === null || value === undefined ||
          typeof value === "number" ||
          typeof value.length !== "number") {
        throw new TypeError("Failed to execute on '" +
          iface + "': parameter is not a sequence.");
      }
      var out = [];
      for (var i = 0; i < value.length; i++) {
        out.push(toInt(value[i]));
      }
      return out;
    }
    method("getVertexAttrib", 2, function (state, args) {
      argCount(iface, "getVertexAttrib", args, 2);
      if (state.lost) return null;
      var pname = toUint(args[1]);
      var value = call(state, "getVertexAttrib",
        toUint(args[0]), pname);
      if (pname ===
          CONSTANTS.VERTEX_ATTRIB_ARRAY_BUFFER_BINDING) {
        return wrap(state, WebGLBuffer, "WebGLBuffer",
          value);
      }
      if (pname === CONSTANTS.CURRENT_VERTEX_ATTRIB &&
          value !== null && value !== undefined) {
        return new Float32Array(value);
      }
      return value === undefined ? null : value;
    });
    method("getVertexAttribOffset", 2,
      function (state, args) {
        argCount(iface, "getVertexAttribOffset", args, 2);
        if (state.lost) return 0;
        return call(state, "getVertexAttribOffset",
          toUint(args[0]), toUint(args[1]));
      });

    // Shaders and programs
    function shaderArg(state, name, value) {
      return objArg(state, name, value, "WebGLShader",
        false);
    }
    function programArg(state, name, value, nullable) {
      return objArg(state, name, value, "WebGLProgram",
        !!nullable);
    }
    method("createShader", 1, function (state, args) {
      argCount(iface, "createShader", args, 1);
      if (state.lost) return null;
      return wrap(state, WebGLShader, "WebGLShader",
        call(state, "createShader", toUint(args[0])));
    });
    method("shaderSource", 2, function (state, args) {
      argCount(iface, "shaderSource", args, 2);
      var id = shaderArg(state, "shaderSource", args[0]);
      if (id === CROSS || state.lost) return;
      call(state, "shaderSource", id, domString(args[1]));
    });
    method("compileShader", 1, function (state, args) {
      argCount(iface, "compileShader", args, 1);
      var id = shaderArg(state, "compileShader", args[0]);
      if (id === CROSS || state.lost) return;
      call(state, "compileShader", id);
    });
    method("getShaderParameter", 2, function (state, args) {
      argCount(iface, "getShaderParameter", args, 2);
      var id = shaderArg(state, "getShaderParameter",
        args[0]);
      if (id === CROSS || state.lost) return null;
      return call(state, "getShaderParameter", id,
        toUint(args[1]));
    });
    method("getShaderInfoLog", 1, function (state, args) {
      argCount(iface, "getShaderInfoLog", args, 1);
      var id = shaderArg(state, "getShaderInfoLog", args[0]);
      if (id === CROSS || state.lost) return null;
      return call(state, "getShaderInfoLog", id);
    });
    method("getShaderSource", 1, function (state, args) {
      argCount(iface, "getShaderSource", args, 1);
      var id = shaderArg(state, "getShaderSource", args[0]);
      if (id === CROSS || state.lost) return null;
      return call(state, "getShaderSource", id);
    });
    method("deleteShader", 1, function (state, args) {
      argCount(iface, "deleteShader", args, 1);
      var id = objArg(state, "deleteShader", args[0],
        "WebGLShader", true);
      if (id === null || id === CROSS || state.lost) return;
      call(state, "deleteShader", id);
      state.objects.delete(id);
    });
    method("isShader", 1, function (state, args) {
      argCount(iface, "isShader", args, 1);
      var id = objArg(state, "isShader", args[0],
        "WebGLShader", true);
      if (id === null || id === CROSS || state.lost) {
        return false;
      }
      return !!call(state, "isShader", id);
    });
    method("getShaderPrecisionFormat", 2,
      function (state, args) {
        argCount(iface, "getShaderPrecisionFormat", args, 2);
        if (state.lost) return null;
        var value = call(state, "getShaderPrecisionFormat",
          toUint(args[0]), toUint(args[1]));
        if (value === null || value === undefined) {
          return null;
        }
        var obj = Object.create(
          WebGLShaderPrecisionFormat.prototype);
        infoSlots.set(obj, {
          rangeMin: value.rangeMin,
          rangeMax: value.rangeMax,
          precision: value.precision
        });
        return obj;
      });
    method("createProgram", 0, function (state) {
      if (state.lost) return null;
      return wrap(state, WebGLProgram, "WebGLProgram",
        call(state, "createProgram"));
    });
    method("deleteProgram", 1, function (state, args) {
      argCount(iface, "deleteProgram", args, 1);
      var id = programArg(state, "deleteProgram", args[0],
        true);
      if (id === null || id === CROSS || state.lost) return;
      call(state, "deleteProgram", id);
      state.objects.delete(id);
    });
    method("isProgram", 1, function (state, args) {
      argCount(iface, "isProgram", args, 1);
      var id = programArg(state, "isProgram", args[0],
        true);
      if (id === null || id === CROSS || state.lost) {
        return false;
      }
      return !!call(state, "isProgram", id);
    });
    method("attachShader", 2, function (state, args) {
      argCount(iface, "attachShader", args, 2);
      var p = programArg(state, "attachShader", args[0]);
      var s = shaderArg(state, "attachShader", args[1]);
      if (p === CROSS || s === CROSS || state.lost) return;
      call(state, "attachShader", p, s);
    });
    method("detachShader", 2, function (state, args) {
      argCount(iface, "detachShader", args, 2);
      var p = programArg(state, "detachShader", args[0]);
      var s = shaderArg(state, "detachShader", args[1]);
      if (p === CROSS || s === CROSS || state.lost) return;
      call(state, "detachShader", p, s);
    });
    method("linkProgram", 1, function (state, args) {
      argCount(iface, "linkProgram", args, 1);
      var p = programArg(state, "linkProgram", args[0]);
      if (p === CROSS || state.lost) return;
      call(state, "linkProgram", p);
    });
    method("useProgram", 1, function (state, args) {
      argCount(iface, "useProgram", args, 1);
      var p = programArg(state, "useProgram", args[0],
        true);
      if (p === CROSS || state.lost) return;
      call(state, "useProgram", p);
    });
    method("getProgramParameter", 2, function (state, args) {
      argCount(iface, "getProgramParameter", args, 2);
      var p = programArg(state, "getProgramParameter",
        args[0]);
      if (p === CROSS || state.lost) return null;
      return call(state, "getProgramParameter", p,
        toUint(args[1]));
    });
    method("getProgramInfoLog", 1, function (state, args) {
      argCount(iface, "getProgramInfoLog", args, 1);
      var p = programArg(state, "getProgramInfoLog",
        args[0]);
      if (p === CROSS || state.lost) return null;
      return call(state, "getProgramInfoLog", p);
    });
    method("validateProgram", 1, function (state, args) {
      argCount(iface, "validateProgram", args, 1);
      var p = programArg(state, "validateProgram", args[0]);
      if (p === CROSS || state.lost) return;
      call(state, "validateProgram", p);
    });
    method("getAttachedShaders", 1, function (state, args) {
      argCount(iface, "getAttachedShaders", args, 1);
      var p = programArg(state, "getAttachedShaders",
        args[0]);
      if (p === CROSS || state.lost) return null;
      var ids = call(state, "getAttachedShaders", p);
      if (ids === null || ids === undefined) return null;
      return ids.map(function (shaderId) {
        return wrap(state, WebGLShader, "WebGLShader",
          shaderId);
      });
    });
    method("bindAttribLocation", 3, function (state, args) {
      argCount(iface, "bindAttribLocation", args, 3);
      var p = programArg(state, "bindAttribLocation",
        args[0]);
      if (p === CROSS || state.lost) return;
      call(state, "bindAttribLocation", p,
        toUint(args[1]), domString(args[2]));
    });
    method("getAttribLocation", 2, function (state, args) {
      argCount(iface, "getAttribLocation", args, 2);
      var p = programArg(state, "getAttribLocation",
        args[0]);
      if (p === CROSS || state.lost) return -1;
      return call(state, "getAttribLocation", p,
        domString(args[1]));
    });
    method("getUniformLocation", 2, function (state, args) {
      argCount(iface, "getUniformLocation", args, 2);
      var p = programArg(state, "getUniformLocation",
        args[0]);
      if (p === CROSS || state.lost) return null;
      var name = domString(args[1]);
      var key = p + ":" + name;
      if (state.locations.has(key)) {
        return state.locations.get(key);
      }
      var leaf = call(state, "getUniformLocation", p, name);
      if (leaf === null || leaf === undefined) return null;
      var loc = Object.create(
        WebGLUniformLocation.prototype);
      locSlots.set(loc,
        { state: state, program: p, leaf: leaf });
      state.locations.set(key, loc);
      return loc;
    });
    function activeInfo(value) {
      if (value === null || value === undefined) {
        return null;
      }
      var obj = Object.create(WebGLActiveInfo.prototype);
      infoSlots.set(obj, {
        name: value.name, size: value.size, type: value.type
      });
      return obj;
    }
    method("getActiveAttrib", 2, function (state, args) {
      argCount(iface, "getActiveAttrib", args, 2);
      var p = programArg(state, "getActiveAttrib", args[0]);
      if (p === CROSS || state.lost) return null;
      return activeInfo(call(state, "getActiveAttrib", p,
        toUint(args[1])));
    });
    method("getActiveUniform", 2, function (state, args) {
      argCount(iface, "getActiveUniform", args, 2);
      var p = programArg(state, "getActiveUniform",
        args[0]);
      if (p === CROSS || state.lost) return null;
      return activeInfo(call(state, "getActiveUniform", p,
        toUint(args[1])));
    });

    // Uniforms
    function locArg(state, name, value) {
      if (value === null || value === undefined) return null;
      var slot = (typeof value === "object" ||
        typeof value === "function")
        ? locSlots.get(value) : undefined;
      if (!slot) {
        throw new TypeError("Failed to execute '" + name +
          "' on '" + iface + "': parameter 1 is not of " +
          "type 'WebGLUniformLocation'.");
      }
      if (slot.state !== state) {
        state.jsErrors.push(CONSTANTS.INVALID_OPERATION);
        return CROSS;
      }
      return slot;
    }
    function setUniform(state, loc, kind, values,
        transpose) {
      if (loc === null || loc === CROSS || state.lost) {
        return;
      }
      call(state, "uniform", loc.program, loc.leaf, kind,
        values, !!transpose);
    }
    [1, 2, 3, 4].forEach(function (n) {
      method("uniform" + n + "f", n + 1,
        function (state, args) {
          argCount(iface, "uniform" + n + "f", args, n + 1);
          var loc = locArg(state, "uniform" + n + "f",
            args[0]);
          var values = [];
          for (var i = 0; i < n; i++) {
            values.push(toFloat(args[i + 1]));
          }
          setUniform(state, loc, "f", values);
        });
      method("uniform" + n + "fv", 2,
        function (state, args) {
          argCount(iface, "uniform" + n + "fv", args, 2);
          var loc = locArg(state, "uniform" + n + "fv",
            args[0]);
          setUniform(state, loc, "f", seqFloats(args[1]));
        });
      method("uniform" + n + "i", n + 1,
        function (state, args) {
          argCount(iface, "uniform" + n + "i", args, n + 1);
          var loc = locArg(state, "uniform" + n + "i",
            args[0]);
          var values = [];
          for (var i = 0; i < n; i++) {
            values.push(toInt(args[i + 1]));
          }
          setUniform(state, loc, "i", values);
        });
      method("uniform" + n + "iv", 2,
        function (state, args) {
          argCount(iface, "uniform" + n + "iv", args, 2);
          var loc = locArg(state, "uniform" + n + "iv",
            args[0]);
          setUniform(state, loc, "i", seqInts(args[1]));
        });
    });
    [2, 3, 4].forEach(function (n) {
      method("uniformMatrix" + n + "fv", 3,
        function (state, args) {
          argCount(iface, "uniformMatrix" + n + "fv", args,
            3);
          var loc = locArg(state,
            "uniformMatrix" + n + "fv", args[0]);
          setUniform(state, loc, "matrix",
            seqFloats(args[2]), args[1]);
        });
    });
    method("getUniform", 2, function (state, args) {
      argCount(iface, "getUniform", args, 2);
      var p = programArg(state, "getUniform", args[0]);
      var loc = locArg(state, "getUniform", args[1]);
      if (p === CROSS || loc === null || loc === CROSS ||
          state.lost) {
        return null;
      }
      if (loc.program !== p) {
        state.jsErrors.push(CONSTANTS.INVALID_OPERATION);
        return null;
      }
      var value = call(state, "getUniform", p, loc.leaf);
      if (Array.isArray(value)) {
        if (value.length === 1) return value[0];
        // Float vs int arrays are indistinguishable at
        // this crossing; Float32Array is the common case
        // (record 170 note, unchanged).
        return new Float32Array(value);
      }
      return value === undefined ? null : value;
    });

    // Textures
    method("createTexture", 0, function (state) {
      if (state.lost) return null;
      return wrap(state, WebGLTexture, "WebGLTexture",
        call(state, "createTexture"));
    });
    method("deleteTexture", 1, function (state, args) {
      argCount(iface, "deleteTexture", args, 1);
      var id = objArg(state, "deleteTexture", args[0],
        "WebGLTexture", true);
      if (id === null || id === CROSS || state.lost) return;
      call(state, "deleteTexture", id);
      state.objects.delete(id);
    });
    method("isTexture", 1, function (state, args) {
      argCount(iface, "isTexture", args, 1);
      var id = objArg(state, "isTexture", args[0],
        "WebGLTexture", true);
      if (id === null || id === CROSS || state.lost) {
        return false;
      }
      return !!call(state, "isTexture", id);
    });
    method("bindTexture", 2, function (state, args) {
      argCount(iface, "bindTexture", args, 2);
      var id = objArg(state, "bindTexture", args[1],
        "WebGLTexture", true);
      if (id === CROSS || state.lost) return;
      call(state, "bindTexture", toUint(args[0]), id);
    });
    method("texParameteri", 3, function (state, args) {
      argCount(iface, "texParameteri", args, 3);
      if (state.lost) return;
      call(state, "texParameteri", toUint(args[0]),
        toUint(args[1]), toInt(args[2]));
    });
    method("texParameterf", 3, function (state, args) {
      argCount(iface, "texParameterf", args, 3);
      if (state.lost) return;
      call(state, "texParameterf", toUint(args[0]),
        toUint(args[1]), toFloat(args[2]));
    });
    method("getTexParameter", 2, function (state, args) {
      argCount(iface, "getTexParameter", args, 2);
      if (state.lost) return null;
      return call(state, "getTexParameter",
        toUint(args[0]), toUint(args[1]));
    });
    function isImageData(value) {
      return value !== null && typeof value === "object" &&
        value.data !== undefined &&
        typeof value.width === "number" &&
        typeof value.height === "number" &&
        (typeof G.ImageData === "undefined" ||
          value instanceof G.ImageData ||
          ArrayBuffer.isView(value.data) ||
          Array.isArray(value.data));
    }
    method("texImage2D", 6, function (state, args) {
      if (args.length !== 6 && args.length !== 9) {
        throw new TypeError("Failed to execute " +
          "'texImage2D' on '" + iface + "': 6 or 9 " +
          "arguments required, but only " + args.length +
          " present.");
      }
      if (state.lost) return;
      if (args.length === 9) {
        call(state, "texImage2D", toUint(args[0]),
          toInt(args[1]), toInt(args[2]), toInt(args[3]),
          toInt(args[4]), toInt(args[5]), toUint(args[6]),
          toUint(args[7]),
          args[8] === undefined ? null : args[8]);
      } else if (isImageData(args[5])) {
        call(state, "texImage2D", toUint(args[0]),
          toInt(args[1]), toInt(args[2]), args[5].width,
          args[5].height, 0, toUint(args[3]),
          toUint(args[4]), args[5].data);
      } else {
        call(state, "texImage2DSource", toUint(args[0]),
          toInt(args[1]), toInt(args[2]), toUint(args[3]),
          toUint(args[4]), args[5]);
      }
    });
    method("texSubImage2D", 7, function (state, args) {
      if (args.length !== 7 && args.length !== 9) {
        throw new TypeError("Failed to execute " +
          "'texSubImage2D' on '" + iface + "': 7 or 9 " +
          "arguments required, but only " + args.length +
          " present.");
      }
      if (state.lost) return;
      if (args.length === 9) {
        call(state, "texSubImage2D", toUint(args[0]),
          toInt(args[1]), toInt(args[2]), toInt(args[3]),
          toInt(args[4]), toInt(args[5]), toUint(args[6]),
          toUint(args[7]),
          args[8] === undefined ? null : args[8]);
      } else if (isImageData(args[6])) {
        call(state, "texSubImage2D", toUint(args[0]),
          toInt(args[1]), toInt(args[2]), toInt(args[3]),
          args[6].width, args[6].height, toUint(args[4]),
          toUint(args[5]), args[6].data);
      } else {
        call(state, "texSubImage2DSource", toUint(args[0]),
          toInt(args[1]), toInt(args[2]), toInt(args[3]),
          toUint(args[4]), toUint(args[5]), args[6]);
      }
    });
    method("copyTexImage2D", 8, function (state, args) {
      argCount(iface, "copyTexImage2D", args, 8);
      if (state.lost) return;
      call(state, "copyTexImage2D", toUint(args[0]),
        toInt(args[1]), toUint(args[2]), toInt(args[3]),
        toInt(args[4]), toInt(args[5]), toInt(args[6]),
        toInt(args[7]));
    });
    method("copyTexSubImage2D", 8, function (state, args) {
      argCount(iface, "copyTexSubImage2D", args, 8);
      if (state.lost) return;
      call(state, "copyTexSubImage2D", toUint(args[0]),
        toInt(args[1]), toInt(args[2]), toInt(args[3]),
        toInt(args[4]), toInt(args[5]), toInt(args[6]),
        toInt(args[7]));
    });
    method("compressedTexImage2D", 7,
      function (state, args) {
        argCount(iface, "compressedTexImage2D", args, 7);
        if (state.lost) return;
        // No compressed-texture support host-side: the
        // host queues INVALID_OPERATION for the op.
        call(state, "compressedTexImage2D",
          toUint(args[0]), toInt(args[1]), toUint(args[2]),
          toInt(args[3]), toInt(args[4]), toInt(args[5]),
          args[6]);
      });
    method("compressedTexSubImage2D", 8,
      function (state, args) {
        argCount(iface, "compressedTexSubImage2D", args, 8);
        if (state.lost) return;
        call(state, "compressedTexSubImage2D",
          toUint(args[0]), toInt(args[1]), toInt(args[2]),
          toInt(args[3]), toInt(args[4]), toInt(args[5]),
          toUint(args[6]), args[7]);
      });

    // Framebuffers / renderbuffers
    method("createFramebuffer", 0, function (state) {
      if (state.lost) return null;
      return wrap(state, WebGLFramebuffer,
        "WebGLFramebuffer", call(state, "createFramebuffer"));
    });
    method("deleteFramebuffer", 1, function (state, args) {
      argCount(iface, "deleteFramebuffer", args, 1);
      var id = objArg(state, "deleteFramebuffer", args[0],
        "WebGLFramebuffer", true);
      if (id === null || id === CROSS || state.lost) return;
      call(state, "deleteFramebuffer", id);
      state.objects.delete(id);
    });
    method("isFramebuffer", 1, function (state, args) {
      argCount(iface, "isFramebuffer", args, 1);
      var id = objArg(state, "isFramebuffer", args[0],
        "WebGLFramebuffer", true);
      if (id === null || id === CROSS || state.lost) {
        return false;
      }
      return !!call(state, "isFramebuffer", id);
    });
    method("bindFramebuffer", 2, function (state, args) {
      argCount(iface, "bindFramebuffer", args, 2);
      var id = objArg(state, "bindFramebuffer", args[1],
        "WebGLFramebuffer", true);
      if (id === CROSS || state.lost) return;
      call(state, "bindFramebuffer", toUint(args[0]), id);
    });
    method("framebufferTexture2D", 5,
      function (state, args) {
        argCount(iface, "framebufferTexture2D", args, 5);
        var id = objArg(state, "framebufferTexture2D",
          args[3], "WebGLTexture", true);
        if (id === CROSS || state.lost) return;
        call(state, "framebufferTexture2D",
          toUint(args[0]), toUint(args[1]), toUint(args[2]),
          id, toInt(args[4]));
      });
    method("framebufferRenderbuffer", 4,
      function (state, args) {
        argCount(iface, "framebufferRenderbuffer", args, 4);
        var id = objArg(state, "framebufferRenderbuffer",
          args[3], "WebGLRenderbuffer", true);
        if (id === CROSS || state.lost) return;
        call(state, "framebufferRenderbuffer",
          toUint(args[0]), toUint(args[1]), toUint(args[2]),
          id);
      });
    method("getFramebufferAttachmentParameter", 3,
      function (state, args) {
        argCount(iface,
          "getFramebufferAttachmentParameter", args, 3);
        if (state.lost) return null;
        var pname = toUint(args[2]);
        var value = call(state,
          "getFramebufferAttachmentParameter",
          toUint(args[0]), toUint(args[1]), pname);
        if (pname ===
            CONSTANTS.FRAMEBUFFER_ATTACHMENT_OBJECT_NAME &&
            value !== null && value !== undefined) {
          var type = call(state,
            "getFramebufferAttachmentParameter",
            toUint(args[0]), toUint(args[1]),
            CONSTANTS.FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE);
          return type === CONSTANTS.TEXTURE
            ? wrap(state, WebGLTexture, "WebGLTexture",
                value)
            : wrap(state, WebGLRenderbuffer,
                "WebGLRenderbuffer", value);
        }
        return value === undefined ? null : value;
      });
    method("createRenderbuffer", 0, function (state) {
      if (state.lost) return null;
      return wrap(state, WebGLRenderbuffer,
        "WebGLRenderbuffer",
        call(state, "createRenderbuffer"));
    });
    method("deleteRenderbuffer", 1, function (state, args) {
      argCount(iface, "deleteRenderbuffer", args, 1);
      var id = objArg(state, "deleteRenderbuffer", args[0],
        "WebGLRenderbuffer", true);
      if (id === null || id === CROSS || state.lost) return;
      call(state, "deleteRenderbuffer", id);
      state.objects.delete(id);
    });
    method("isRenderbuffer", 1, function (state, args) {
      argCount(iface, "isRenderbuffer", args, 1);
      var id = objArg(state, "isRenderbuffer", args[0],
        "WebGLRenderbuffer", true);
      if (id === null || id === CROSS || state.lost) {
        return false;
      }
      return !!call(state, "isRenderbuffer", id);
    });
    method("bindRenderbuffer", 2, function (state, args) {
      argCount(iface, "bindRenderbuffer", args, 2);
      var id = objArg(state, "bindRenderbuffer", args[1],
        "WebGLRenderbuffer", true);
      if (id === CROSS || state.lost) return;
      call(state, "bindRenderbuffer", toUint(args[0]), id);
    });
    method("renderbufferStorage", 4, function (state, args) {
      argCount(iface, "renderbufferStorage", args, 4);
      if (state.lost) return;
      call(state, "renderbufferStorage", toUint(args[0]),
        toUint(args[1]), toInt(args[2]), toInt(args[3]));
    });
    method("getRenderbufferParameter", 2,
      function (state, args) {
        argCount(iface, "getRenderbufferParameter", args, 2);
        if (state.lost) return null;
        return call(state, "getRenderbufferParameter",
          toUint(args[0]), toUint(args[1]));
      });

    method("readPixels", 7, function (state, args) {
      argCount(iface, "readPixels", args, 7);
      if (state.lost) return;
      var dst = args[6];
      if (dst === null || dst === undefined ||
          !ArrayBuffer.isView(dst)) {
        throw new TypeError("Failed to execute " +
          "'readPixels' on '" + iface + "': parameter 7 " +
          "is not of type 'ArrayBufferView'.");
      }
      var bytes = call(state, "readPixels", toInt(args[0]),
        toInt(args[1]), toInt(args[2]), toInt(args[3]),
        toUint(args[4]), toUint(args[5]));
      if (typeof bytes === "string") {
        var err = new Error("readPixels: the canvas is " +
          "tainted by cross-origin data");
        err.name = bytes;
        throw err;
      }
      if (bytes) {
        var count = Math.min(bytes.length, dst.length);
        for (var i = 0; i < count; i++) dst[i] = bytes[i];
      }
    });
  }
  defineContextMethods(WebGLRenderingContext.prototype,
    "WebGLRenderingContext");
  defineContextMethods(WebGL2RenderingContext.prototype,
    "WebGL2RenderingContext");

  // WebGL2-only methods: shape on the (internal,
  // Stage 1C-hidden) prototype. No instance can exist
  // (no WebGL2 host), so every call is an Illegal
  // invocation, never a fake result.
  var WEBGL2_METHODS = [
    ["copyBufferSubData", 5], ["getBufferSubData", 3],
    ["blitFramebuffer", 10], ["framebufferTextureLayer", 5],
    ["invalidateFramebuffer", 2],
    ["invalidateSubFramebuffer", 6],
    ["readBuffer", 1],
    ["getInternalformatParameter", 3],
    ["renderbufferStorageMultisample", 5],
    ["texStorage2D", 5], ["texStorage3D", 6],
    ["texImage3D", 10], ["texSubImage3D", 11],
    ["copyTexSubImage3D", 9],
    ["compressedTexImage3D", 9],
    ["compressedTexSubImage3D", 10],
    ["getFragDataLocation", 2],
    ["uniform1ui", 2], ["uniform2ui", 3],
    ["uniform3ui", 4], ["uniform4ui", 5],
    ["uniform1uiv", 2], ["uniform2uiv", 2],
    ["uniform3uiv", 2], ["uniform4uiv", 2],
    ["uniformMatrix2x3fv", 3], ["uniformMatrix3x2fv", 3],
    ["uniformMatrix2x4fv", 3], ["uniformMatrix4x2fv", 3],
    ["uniformMatrix3x4fv", 3], ["uniformMatrix4x3fv", 3],
    ["vertexAttribI4i", 5], ["vertexAttribI4iv", 2],
    ["vertexAttribI4ui", 5], ["vertexAttribI4uiv", 2],
    ["vertexAttribIPointer", 5],
    ["vertexAttribDivisor", 2],
    ["drawArraysInstanced", 4],
    ["drawElementsInstanced", 5],
    ["drawRangeElements", 6],
    ["drawBuffers", 1], ["clearBufferfv", 3],
    ["clearBufferiv", 3], ["clearBufferuiv", 3],
    ["clearBufferfi", 4],
    ["createQuery", 0], ["deleteQuery", 1],
    ["isQuery", 1], ["beginQuery", 2], ["endQuery", 1],
    ["getQuery", 2], ["getQueryParameter", 2],
    ["createSampler", 0], ["deleteSampler", 1],
    ["isSampler", 1], ["bindSampler", 2],
    ["samplerParameteri", 3], ["samplerParameterf", 3],
    ["getSamplerParameter", 2],
    ["fenceSync", 2], ["isSync", 1], ["deleteSync", 1],
    ["clientWaitSync", 3], ["waitSync", 3],
    ["getSyncParameter", 2],
    ["createTransformFeedback", 0],
    ["deleteTransformFeedback", 1],
    ["isTransformFeedback", 1],
    ["bindTransformFeedback", 2],
    ["beginTransformFeedback", 1],
    ["endTransformFeedback", 0],
    ["transformFeedbackVaryings", 3],
    ["getTransformFeedbackVarying", 2],
    ["pauseTransformFeedback", 0],
    ["resumeTransformFeedback", 0],
    ["bindBufferBase", 3], ["bindBufferRange", 5],
    ["getIndexedParameter", 2],
    ["getUniformIndices", 2], ["getActiveUniforms", 3],
    ["getUniformBlockIndex", 2],
    ["getActiveUniformBlockParameter", 3],
    ["getActiveUniformBlockName", 2],
    ["uniformBlockBinding", 3],
    ["createVertexArray", 0], ["deleteVertexArray", 1],
    ["isVertexArray", 1], ["bindVertexArray", 1]
  ];
  WEBGL2_METHODS.forEach(function (spec) {
    var name = spec[0];
    defMethod(WebGL2RenderingContext.prototype, name,
      spec[1], function () {
        throw illegalInvocation("WebGL2RenderingContext",
          name);
      });
  });

  // ---------- context creation ----------
  // Shared by both engines' getContext: QuickJS
  // (bindings/webgl.rs) and tok (dom_prelude getContext)
  // call webglParseAttrs so validation cannot diverge.
  // Returns the host createContext argument array:
  // [alpha, depth, stencil, antialias,
  //  premultipliedAlpha, preserveDrawingBuffer,
  //  powerPreference, failIfMajorPerformanceCaveat].
  registry.webglParseAttrs = function (attrs) {
    if (attrs === undefined || attrs === null) {
      attrs = {};
    }
    if (typeof attrs !== "object" &&
        typeof attrs !== "function") {
      throw new TypeError("Failed to execute " +
        "'getContext' on 'HTMLCanvasElement': parameter " +
        "2 is not of type 'WebGLContextAttributes'.");
    }
    function boolField(name, fallback) {
      var value = attrs[name];
      return value === undefined ? fallback : !!value;
    }
    var power = attrs.powerPreference;
    if (power === undefined) {
      power = "default";
    } else {
      power = domString(power);
      if (power !== "default" && power !== "low-power" &&
          power !== "high-performance") {
        throw new TypeError("Failed to execute " +
          "'getContext' on 'HTMLCanvasElement': The " +
          "provided value '" + power + "' is not a valid " +
          "enum value of type WebGLPowerPreference.");
      }
    }
    // desynchronized is accepted and ignored: the host
    // reports desynchronized:false in
    // getContextAttributes, which is the truth.
    void attrs.desynchronized;
    return [
      boolField("alpha", true),
      boolField("depth", true),
      boolField("stencil", false),
      boolField("antialias", true),
      boolField("premultipliedAlpha", true),
      boolField("preserveDrawingBuffer", false),
      power,
      boolField("failIfMajorPerformanceCaveat", false)
    ];
  };
  registry.webglCreationError = function (canvas, message) {
    fireContextEvent(canvas, "webglcontextcreationerror",
      false, message || "");
  };

  // Factory called from getContext('webgl') once the
  // host created the context: `dispatch(op, argsArray)`
  // is the native crossing; `canvas` is the element.
  // Worker/SW realms: WebGL is Window-only until
  // OffscreenCanvas lands (R16), matching QuickJS where
  // the shim is never installed in a worker. The tok
  // worker overlay re-invokes this after turning the
  // page realm into a worker scope.
  Object.defineProperty(G, "__plutoWebGlApplyWorker", {
    writable: true, configurable: true,
    value: function () {
      ["WebGLObject", "WebGLBuffer", "WebGLTexture",
       "WebGLProgram", "WebGLShader", "WebGLFramebuffer",
       "WebGLRenderbuffer", "WebGLUniformLocation",
       "WebGLActiveInfo", "WebGLShaderPrecisionFormat",
       "WebGLRenderingContext", "WebGL2RenderingContext",
       "WebGLVertexArrayObject", "WebGLQuery",
       "WebGLSampler", "WebGLSync",
       "WebGLTransformFeedback", "WebGLContextEvent",
       "OES_standard_derivatives",
       "OES_element_index_uint", "WEBGL_lose_context",
       "WEBGL_debug_renderer_info"].forEach(
        function (name) {
          try { delete G[name]; } catch (e) { /* locked */ }
        });
    }
  });

  registry.createWebGlContext = function (canvas, dispatch) {
    var ctx = Object.create(
      WebGLRenderingContext.prototype);
    var state = {
      canvas: canvas,
      dispatch: dispatch,
      objects: new Map(),
      locations: new Map(),
      extensions: new Map(),
      jsErrors: [],
      lost: false,
      restoreAllowed: false
    };
    ctxSlots.set(ctx, state);
    return ctx;
  };
})();
