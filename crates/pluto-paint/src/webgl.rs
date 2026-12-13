//! WebGL 1.0 rendering context (record 170), on wgpu.
//!
//! The context lives in pluto-paint beside [`crate::canvas::Canvas2d`]
//! and follows the same shape: the JS bindings (pluto-js) forward
//! plain-data calls through the host, the host owns one
//! [`WebGlContext`] per `<canvas>` element, and the tab thread
//! drains the dirty bitmap into the same `ResourceReady` + `Blob`
//! path canvas 2D uses — so a WebGL canvas composites into the page
//! exactly like a 2D one, at its `width` × `height` attribute size.
//!
//! Rendering is real wgpu: page GLSL ES 1.00 is translated to
//! GLSL 450 by [`crate::webgl_glsl`], parsed/validated by naga
//! (wgpu's shader compiler), and drawn into an offscreen texture
//! (MSAA-resolved when `antialias` is on and the adapter supports
//! it). Each GL draw/clear submits its own render pass with
//! `LoadOp::Load`; the drawing buffer is never auto-cleared after
//! compositing, so `preserveDrawingBuffer` is honestly reported as
//! `true` whatever was requested (the spec allows the returned
//! attributes to differ from the requested ones).
//!
//! Bind groups: exactly two — group 0 is the program's merged
//! std140 uniform block, group 1 its textures/samplers — inside
//! the Haswell `max_bind_groups = 2` cap.
//!
//! The GPU device is process-global and created lazily on the
//! first context; if no adapter exists, context creation fails
//! and `getContext('webgl')` returns `null`, honestly. In the
//! sandboxed renderer the device is whatever Vulkan the sandbox
//! allows (SwiftShader in the gate, the real GPU on a desktop);
//! `failIfMajorPerformanceCaveat` fails creation on a CPU adapter.
//!
//! Stated limits (absent, not faked): WebGL2 (`getContext('webgl2')`
//! returns `null`), instancing, transform feedback, multiple
//! render targets, compressed textures, float textures,
//! `ANGLE_instanced_arrays`, sampler arrays indexed by a
//! non-constant, sampler function parameters, `gl_FragData`.
//! Extensions that ARE real: `OES_standard_derivatives`,
//! `OES_element_index_uint`, `WEBGL_lose_context`,
//! `WEBGL_debug_renderer_info`. Everything else returns `null`
//! from `getExtension` and is absent from `getSupportedExtensions`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};

use crate::DecodedImage;
use crate::svg::MAX_RASTER_PIXELS;
use crate::webgl_glsl::{Decl, ParsedShader, Stage, StructDef, TranslateOpts};

/// GL enum values used across the context and the JS shim. The
/// shim carries its own copy (it is the page-visible surface);
/// these are the native side's.
pub mod gl {
    pub const FALSE: u32 = 0;
    pub const TRUE: u32 = 1;
    pub const POINTS: u32 = 0x0000;
    pub const LINES: u32 = 0x0001;
    pub const LINE_LOOP: u32 = 0x0002;
    pub const LINE_STRIP: u32 = 0x0003;
    pub const TRIANGLES: u32 = 0x0004;
    pub const TRIANGLE_STRIP: u32 = 0x0005;
    pub const TRIANGLE_FAN: u32 = 0x0006;
    pub const ZERO: u32 = 0;
    pub const ONE: u32 = 1;
    pub const SRC_COLOR: u32 = 0x0300;
    pub const ONE_MINUS_SRC_COLOR: u32 = 0x0301;
    pub const SRC_ALPHA: u32 = 0x0302;
    pub const ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
    pub const DST_ALPHA: u32 = 0x0304;
    pub const ONE_MINUS_DST_ALPHA: u32 = 0x0305;
    pub const DST_COLOR: u32 = 0x0306;
    pub const ONE_MINUS_DST_COLOR: u32 = 0x0307;
    pub const SRC_ALPHA_SATURATE: u32 = 0x0308;
    pub const CONSTANT_COLOR: u32 = 0x8001;
    pub const ONE_MINUS_CONSTANT_COLOR: u32 = 0x8002;
    pub const CONSTANT_ALPHA: u32 = 0x8003;
    pub const ONE_MINUS_CONSTANT_ALPHA: u32 = 0x8004;
    pub const FUNC_ADD: u32 = 0x8006;
    pub const FUNC_SUBTRACT: u32 = 0x800A;
    pub const FUNC_REVERSE_SUBTRACT: u32 = 0x800B;
    pub const BLEND_EQUATION: u32 = 0x8009;
    pub const BLEND_EQUATION_RGB: u32 = 0x8009;
    pub const BLEND_EQUATION_ALPHA: u32 = 0x883D;
    pub const BLEND_DST_RGB: u32 = 0x80C8;
    pub const BLEND_SRC_RGB: u32 = 0x80C9;
    pub const BLEND_DST_ALPHA: u32 = 0x80CA;
    pub const BLEND_SRC_ALPHA: u32 = 0x80CB;
    pub const BLEND_COLOR: u32 = 0x8005;
    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    pub const ARRAY_BUFFER_BINDING: u32 = 0x8894;
    pub const ELEMENT_ARRAY_BUFFER_BINDING: u32 = 0x8895;
    pub const STREAM_DRAW: u32 = 0x88E0;
    pub const STATIC_DRAW: u32 = 0x88E4;
    pub const DYNAMIC_DRAW: u32 = 0x88E8;
    pub const BUFFER_SIZE: u32 = 0x8764;
    pub const BUFFER_USAGE: u32 = 0x8765;
    pub const CURRENT_VERTEX_ATTRIB: u32 = 0x8626;
    pub const FRONT: u32 = 0x0404;
    pub const BACK: u32 = 0x0405;
    pub const FRONT_AND_BACK: u32 = 0x0408;
    pub const CULL_FACE: u32 = 0x0B44;
    pub const BLEND: u32 = 0x0BE2;
    pub const DITHER: u32 = 0x0BD0;
    pub const STENCIL_TEST: u32 = 0x0B90;
    pub const DEPTH_TEST: u32 = 0x0B71;
    pub const SCISSOR_TEST: u32 = 0x0C11;
    pub const POLYGON_OFFSET_FILL: u32 = 0x8037;
    pub const SAMPLE_ALPHA_TO_COVERAGE: u32 = 0x809E;
    pub const SAMPLE_COVERAGE: u32 = 0x80A0;
    pub const NO_ERROR: u32 = 0;
    pub const INVALID_ENUM: u32 = 0x0500;
    pub const INVALID_VALUE: u32 = 0x0501;
    pub const INVALID_OPERATION: u32 = 0x0502;
    pub const OUT_OF_MEMORY: u32 = 0x0505;
    pub const CONTEXT_LOST_WEBGL: u32 = 0x9242;
    pub const CW: u32 = 0x0900;
    pub const CCW: u32 = 0x0901;
    pub const LINE_WIDTH: u32 = 0x0B21;
    pub const ALIASED_POINT_SIZE_RANGE: u32 = 0x846D;
    pub const ALIASED_LINE_WIDTH_RANGE: u32 = 0x846E;
    pub const CULL_FACE_MODE: u32 = 0x0B45;
    pub const FRONT_FACE: u32 = 0x0B46;
    pub const DEPTH_RANGE: u32 = 0x0B70;
    pub const DEPTH_WRITEMASK: u32 = 0x0B72;
    pub const DEPTH_CLEAR_VALUE: u32 = 0x0B73;
    pub const DEPTH_FUNC: u32 = 0x0B74;
    pub const STENCIL_CLEAR_VALUE: u32 = 0x0B91;
    pub const STENCIL_FUNC: u32 = 0x0B92;
    pub const STENCIL_FAIL: u32 = 0x0B94;
    pub const STENCIL_PASS_DEPTH_FAIL: u32 = 0x0B95;
    pub const STENCIL_PASS_DEPTH_PASS: u32 = 0x0B96;
    pub const STENCIL_REF: u32 = 0x0B97;
    pub const STENCIL_VALUE_MASK: u32 = 0x0B93;
    pub const STENCIL_WRITEMASK: u32 = 0x0B98;
    pub const STENCIL_BACK_FUNC: u32 = 0x8800;
    pub const STENCIL_BACK_FAIL: u32 = 0x8801;
    pub const STENCIL_BACK_PASS_DEPTH_FAIL: u32 = 0x8802;
    pub const STENCIL_BACK_PASS_DEPTH_PASS: u32 = 0x8803;
    pub const STENCIL_BACK_REF: u32 = 0x8CA3;
    pub const STENCIL_BACK_VALUE_MASK: u32 = 0x8CA4;
    pub const STENCIL_BACK_WRITEMASK: u32 = 0x8CA5;
    pub const VIEWPORT: u32 = 0x0BA2;
    pub const SCISSOR_BOX: u32 = 0x0C10;
    pub const COLOR_CLEAR_VALUE: u32 = 0x0C22;
    pub const COLOR_WRITEMASK: u32 = 0x0C23;
    pub const UNPACK_ALIGNMENT: u32 = 0x0CF5;
    pub const PACK_ALIGNMENT: u32 = 0x0D05;
    pub const MAX_TEXTURE_SIZE: u32 = 0x0D33;
    pub const MAX_VIEWPORT_DIMS: u32 = 0x0D3A;
    pub const SUBPIXEL_BITS: u32 = 0x0D50;
    pub const RED_BITS: u32 = 0x0D52;
    pub const GREEN_BITS: u32 = 0x0D53;
    pub const BLUE_BITS: u32 = 0x0D54;
    pub const ALPHA_BITS: u32 = 0x0D55;
    pub const DEPTH_BITS: u32 = 0x0D56;
    pub const STENCIL_BITS: u32 = 0x0D57;
    pub const POLYGON_OFFSET_UNITS: u32 = 0x2A00;
    pub const POLYGON_OFFSET_FACTOR: u32 = 0x8038;
    pub const TEXTURE_BINDING_2D: u32 = 0x8069;
    pub const SAMPLE_BUFFERS: u32 = 0x80A8;
    pub const SAMPLES: u32 = 0x80A9;
    pub const SAMPLE_COVERAGE_VALUE: u32 = 0x80AA;
    pub const SAMPLE_COVERAGE_INVERT: u32 = 0x80AB;
    pub const COMPRESSED_TEXTURE_FORMATS: u32 = 0x86A3;
    pub const DONT_CARE: u32 = 0x1100;
    pub const FASTEST: u32 = 0x1101;
    pub const NICEST: u32 = 0x1102;
    pub const GENERATE_MIPMAP_HINT: u32 = 0x8192;
    pub const BYTE: u32 = 0x1400;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const SHORT: u32 = 0x1402;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const INT: u32 = 0x1404;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const FLOAT: u32 = 0x1406;
    pub const DEPTH_COMPONENT: u32 = 0x1902;
    pub const ALPHA: u32 = 0x1906;
    pub const RGB: u32 = 0x1907;
    pub const RGBA: u32 = 0x1908;
    pub const LUMINANCE: u32 = 0x1909;
    pub const LUMINANCE_ALPHA: u32 = 0x190A;
    pub const UNSIGNED_SHORT_4_4_4_4: u32 = 0x8033;
    pub const UNSIGNED_SHORT_5_5_5_1: u32 = 0x8034;
    pub const UNSIGNED_SHORT_5_6_5: u32 = 0x8363;
    pub const FRAGMENT_SHADER: u32 = 0x8B30;
    pub const VERTEX_SHADER: u32 = 0x8B31;
    pub const MAX_VERTEX_ATTRIBS: u32 = 0x8869;
    pub const MAX_VERTEX_UNIFORM_VECTORS: u32 = 0x8DFB;
    pub const MAX_VARYING_VECTORS: u32 = 0x8DFC;
    pub const MAX_COMBINED_TEXTURE_IMAGE_UNITS: u32 = 0x8B4D;
    pub const MAX_VERTEX_TEXTURE_IMAGE_UNITS: u32 = 0x8B4C;
    pub const MAX_TEXTURE_IMAGE_UNITS: u32 = 0x8B4E;
    pub const MAX_FRAGMENT_UNIFORM_VECTORS: u32 = 0x8DFD;
    pub const SHADER_TYPE: u32 = 0x8B4F;
    pub const DELETE_STATUS: u32 = 0x8B80;
    pub const LINK_STATUS: u32 = 0x8B82;
    pub const VALIDATE_STATUS: u32 = 0x8B83;
    pub const ATTACHED_SHADERS: u32 = 0x8B85;
    pub const ACTIVE_UNIFORMS: u32 = 0x8B86;
    pub const ACTIVE_ATTRIBUTES: u32 = 0x8B89;
    pub const SHADING_LANGUAGE_VERSION: u32 = 0x8B8C;
    pub const CURRENT_PROGRAM: u32 = 0x8B8D;
    pub const NEVER: u32 = 0x0200;
    pub const LESS: u32 = 0x0201;
    pub const EQUAL: u32 = 0x0202;
    pub const LEQUAL: u32 = 0x0203;
    pub const GREATER: u32 = 0x0204;
    pub const NOTEQUAL: u32 = 0x0205;
    pub const GEQUAL: u32 = 0x0206;
    pub const ALWAYS: u32 = 0x0207;
    pub const KEEP: u32 = 0x1E00;
    pub const REPLACE: u32 = 0x1E01;
    pub const INCR: u32 = 0x1E02;
    pub const DECR: u32 = 0x1E03;
    pub const INVERT: u32 = 0x150A;
    pub const INCR_WRAP: u32 = 0x8507;
    pub const DECR_WRAP: u32 = 0x8508;
    pub const VENDOR: u32 = 0x1F00;
    pub const RENDERER: u32 = 0x1F01;
    pub const VERSION: u32 = 0x1F02;
    pub const NEAREST: u32 = 0x2600;
    pub const LINEAR: u32 = 0x2601;
    pub const NEAREST_MIPMAP_NEAREST: u32 = 0x2700;
    pub const LINEAR_MIPMAP_NEAREST: u32 = 0x2701;
    pub const NEAREST_MIPMAP_LINEAR: u32 = 0x2702;
    pub const LINEAR_MIPMAP_LINEAR: u32 = 0x2703;
    pub const TEXTURE_MAG_FILTER: u32 = 0x2800;
    pub const TEXTURE_MIN_FILTER: u32 = 0x2801;
    pub const TEXTURE_WRAP_S: u32 = 0x2802;
    pub const TEXTURE_WRAP_T: u32 = 0x2803;
    pub const TEXTURE_2D: u32 = 0x0DE1;
    pub const TEXTURE: u32 = 0x1702;
    pub const TEXTURE_CUBE_MAP: u32 = 0x8513;
    pub const TEXTURE_BINDING_CUBE_MAP: u32 = 0x8514;
    pub const TEXTURE_CUBE_MAP_POSITIVE_X: u32 = 0x8515;
    pub const TEXTURE_CUBE_MAP_NEGATIVE_X: u32 = 0x8516;
    pub const TEXTURE_CUBE_MAP_POSITIVE_Y: u32 = 0x8517;
    pub const TEXTURE_CUBE_MAP_NEGATIVE_Y: u32 = 0x8518;
    pub const TEXTURE_CUBE_MAP_POSITIVE_Z: u32 = 0x8519;
    pub const TEXTURE_CUBE_MAP_NEGATIVE_Z: u32 = 0x851A;
    pub const MAX_CUBE_MAP_TEXTURE_SIZE: u32 = 0x851C;
    pub const TEXTURE0: u32 = 0x84C0;
    pub const ACTIVE_TEXTURE: u32 = 0x84E0;
    pub const REPEAT: u32 = 0x2901;
    pub const CLAMP_TO_EDGE: u32 = 0x812F;
    pub const MIRRORED_REPEAT: u32 = 0x8370;
    pub const FLOAT_VEC2: u32 = 0x8B50;
    pub const FLOAT_VEC3: u32 = 0x8B51;
    pub const FLOAT_VEC4: u32 = 0x8B52;
    pub const INT_VEC2: u32 = 0x8B53;
    pub const INT_VEC3: u32 = 0x8B54;
    pub const INT_VEC4: u32 = 0x8B55;
    pub const BOOL: u32 = 0x8B56;
    pub const BOOL_VEC2: u32 = 0x8B57;
    pub const BOOL_VEC3: u32 = 0x8B58;
    pub const BOOL_VEC4: u32 = 0x8B59;
    pub const FLOAT_MAT2: u32 = 0x8B5A;
    pub const FLOAT_MAT3: u32 = 0x8B5B;
    pub const FLOAT_MAT4: u32 = 0x8B5C;
    pub const SAMPLER_2D: u32 = 0x8B5E;
    pub const SAMPLER_CUBE: u32 = 0x8B60;
    pub const VERTEX_ATTRIB_ARRAY_ENABLED: u32 = 0x8622;
    pub const VERTEX_ATTRIB_ARRAY_SIZE: u32 = 0x8623;
    pub const VERTEX_ATTRIB_ARRAY_STRIDE: u32 = 0x8624;
    pub const VERTEX_ATTRIB_ARRAY_TYPE: u32 = 0x8625;
    pub const VERTEX_ATTRIB_ARRAY_NORMALIZED: u32 = 0x886A;
    pub const VERTEX_ATTRIB_ARRAY_BUFFER_BINDING: u32 = 0x889F;
    pub const VERTEX_ATTRIB_ARRAY_POINTER: u32 = 0x8645;
    pub const COMPILE_STATUS: u32 = 0x8B81;
    pub const LOW_FLOAT: u32 = 0x8DF0;
    pub const MEDIUM_FLOAT: u32 = 0x8DF1;
    pub const HIGH_FLOAT: u32 = 0x8DF2;
    pub const LOW_INT: u32 = 0x8DF3;
    pub const MEDIUM_INT: u32 = 0x8DF4;
    pub const HIGH_INT: u32 = 0x8DF5;
    pub const FRAMEBUFFER: u32 = 0x8D40;
    pub const RENDERBUFFER: u32 = 0x8D41;
    pub const RGBA4: u32 = 0x8056;
    pub const RGB5_A1: u32 = 0x8057;
    pub const RGB565: u32 = 0x8D62;
    pub const DEPTH_COMPONENT16: u32 = 0x81A5;
    pub const STENCIL_INDEX8: u32 = 0x8D48;
    pub const DEPTH_STENCIL: u32 = 0x84F9;
    pub const RENDERBUFFER_WIDTH: u32 = 0x8D42;
    pub const RENDERBUFFER_HEIGHT: u32 = 0x8D43;
    pub const RENDERBUFFER_INTERNAL_FORMAT: u32 = 0x8D44;
    pub const RENDERBUFFER_RED_SIZE: u32 = 0x8D50;
    pub const RENDERBUFFER_GREEN_SIZE: u32 = 0x8D51;
    pub const RENDERBUFFER_BLUE_SIZE: u32 = 0x8D52;
    pub const RENDERBUFFER_ALPHA_SIZE: u32 = 0x8D53;
    pub const RENDERBUFFER_DEPTH_SIZE: u32 = 0x8D54;
    pub const RENDERBUFFER_STENCIL_SIZE: u32 = 0x8D55;
    pub const FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE: u32 = 0x8CD0;
    pub const FRAMEBUFFER_ATTACHMENT_OBJECT_NAME: u32 = 0x8CD1;
    pub const FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL: u32 = 0x8CD2;
    pub const FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE: u32 = 0x8CD3;
    pub const COLOR_ATTACHMENT0: u32 = 0x8CE0;
    pub const DEPTH_ATTACHMENT: u32 = 0x8D00;
    pub const STENCIL_ATTACHMENT: u32 = 0x8D20;
    pub const DEPTH_STENCIL_ATTACHMENT: u32 = 0x821A;
    pub const NONE: u32 = 0;
    pub const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
    pub const FRAMEBUFFER_INCOMPLETE_ATTACHMENT: u32 = 0x8CD6;
    pub const FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: u32 = 0x8CD7;
    pub const FRAMEBUFFER_INCOMPLETE_DIMENSIONS: u32 = 0x8CD9;
    pub const FRAMEBUFFER_UNSUPPORTED: u32 = 0x8CDD;
    pub const FRAMEBUFFER_BINDING: u32 = 0x8CA6;
    pub const RENDERBUFFER_BINDING: u32 = 0x8CA7;
    pub const MAX_RENDERBUFFER_SIZE: u32 = 0x84E8;
    pub const INVALID_FRAMEBUFFER_OPERATION: u32 = 0x0506;
    pub const UNPACK_FLIP_Y_WEBGL: u32 = 0x9240;
    pub const UNPACK_PREMULTIPLY_ALPHA_WEBGL: u32 = 0x9241;
    pub const UNPACK_COLORSPACE_CONVERSION_WEBGL: u32 = 0x9243;
    pub const BROWSER_DEFAULT_WEBGL: u32 = 0x9244;
    pub const IMPLEMENTATION_COLOR_READ_TYPE: u32 = 0x8B9A;
    pub const IMPLEMENTATION_COLOR_READ_FORMAT: u32 = 0x8B9B;
    pub const UNMASKED_VENDOR_WEBGL: u32 = 0x9245;
    pub const UNMASKED_RENDERER_WEBGL: u32 = 0x9246;
}

/// One argument crossing from the JS shim. Object references
/// (buffers, textures, programs, …) travel as their integer ids
/// in `Num`; typed arrays as raw `Bytes`.
#[derive(Debug, Clone, PartialEq)]
pub enum GlArg {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Bytes(Vec<u8>),
    Nums(Vec<f64>),
    Ints(Vec<i64>),
}

/// One return value crossing back to the JS shim. The shim wraps
/// ids into the right WebGL object class and `Nums`/`Ints` into
/// typed arrays where the spec calls for them.
#[derive(Debug, Clone, PartialEq)]
pub enum GlRet {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Bytes(Vec<u8>),
    Nums(Vec<f64>),
    Ints(Vec<i64>),
    Strs(Vec<String>),
    Obj(Vec<(String, GlRet)>),
}

impl GlArg {
    fn num(&self) -> f64 {
        match self {
            GlArg::Num(n) => *n,
            GlArg::Bool(b) => *b as u8 as f64,
            _ => 0.0,
        }
    }
    fn int(&self) -> i64 {
        self.num() as i64
    }
    fn uint(&self) -> u32 {
        self.num() as u32
    }
    fn id(&self) -> Option<u64> {
        match self {
            GlArg::Num(n) if *n > 0.0 => Some(*n as u64),
            _ => None,
        }
    }
    fn str(&self) -> &str {
        match self {
            GlArg::Str(s) => s,
            _ => "",
        }
    }
    fn bool(&self) -> bool {
        match self {
            GlArg::Bool(b) => *b,
            GlArg::Num(n) => *n != 0.0,
            _ => false,
        }
    }
}

fn arg(args: &[GlArg], i: usize) -> GlArg {
    args.get(i).cloned().unwrap_or(GlArg::Null)
}

/// Requested context attributes (`getContext('webgl', attrs)`).
#[derive(Debug, Clone)]
pub struct GlContextAttrs {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub antialias: bool,
    pub premultiplied_alpha: bool,
    pub preserve_drawing_buffer: bool,
    pub power_preference: String,
    pub fail_if_major_performance_caveat: bool,
}

impl Default for GlContextAttrs {
    fn default() -> Self {
        Self {
            alpha: true,
            depth: true,
            stencil: false,
            antialias: true,
            premultiplied_alpha: true,
            preserve_drawing_buffer: false,
            power_preference: "default".to_string(),
            fail_if_major_performance_caveat: false,
        }
    }
}

/// The process-global GPU device every WebGL context shares.
struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    vendor_id: u32,
    backend: String,
    is_cpu: bool,
    limits: wgpu::Limits,
}

static GPU: OnceLock<Option<Arc<Gpu>>> = OnceLock::new();

fn gpu() -> Option<Arc<Gpu>> {
    GPU.get_or_init(|| {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .ok()?;
        let info = adapter.get_info();
        let limits = adapter.limits();
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("pluto-webgl"),
            required_features: wgpu::Features::empty(),
            required_limits: limits.clone(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        }))
        .ok()?;
        device.on_uncaptured_error(Arc::new(|err: wgpu::Error| {
            eprintln!("[pluto] webgl wgpu error: {err}");
        }));
        Some(Arc::new(Gpu {
            device,
            queue,
            adapter_name: info.name,
            vendor_id: info.vendor,
            backend: format!("{:?}", info.backend),
            is_cpu: info.device_type == wgpu::DeviceType::Cpu,
            limits,
        }))
    })
    .clone()
}

/// Minimal `block_on` (pluto-paint has no async runtime dep):
/// poll with a park/unpark waker.
pub(crate) fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Wake};
    struct Parker(std::thread::Thread);
    impl Wake for Parker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Arc::new(Parker(std::thread::current())).into();
    let mut cx = Context::from_waker(&waker);
    let mut future = Box::pin(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

// ------------------------------------------------------------------
// Objects
// ------------------------------------------------------------------

struct BufferObj {
    data: Vec<u8>,
    usage: u32,
    gpu: Option<wgpu::Buffer>,
    deleted: bool,
}

#[derive(Clone)]
struct TexLevel {
    width: u32,
    height: u32,
    /// RGBA8, row-major top-down (GL upload order after flipY).
    rgba: Vec<u8>,
}

struct TextureObj {
    /// `TEXTURE_2D` or `TEXTURE_CUBE_MAP` (set on first bind).
    target: u32,
    /// [face][level]; face 0 only for 2D.
    faces: [Vec<Option<TexLevel>>; 6],
    wrap_s: u32,
    wrap_t: u32,
    mag_filter: u32,
    min_filter: u32,
    gpu: Option<wgpu::Texture>,
    /// (width, height, levels) the GPU texture was built for.
    gpu_shape: (u32, u32, u32),
    /// Shadow changed since the last GPU upload.
    shadow_dirty: bool,
    /// GPU contents are newer than the shadow (rendered into as
    /// a framebuffer attachment).
    gpu_content_newer: bool,
}

impl TextureObj {
    fn new() -> Self {
        Self {
            target: 0,
            faces: Default::default(),
            wrap_s: gl::REPEAT,
            wrap_t: gl::REPEAT,
            mag_filter: gl::LINEAR,
            min_filter: gl::NEAREST_MIPMAP_LINEAR,
            gpu: None,
            gpu_shape: (0, 0, 0),
            shadow_dirty: true,
            gpu_content_newer: false,
        }
    }
    fn level0(&self) -> Option<&TexLevel> {
        self.faces[0].first().and_then(|l| l.as_ref())
    }
    /// WebGL 1.0 texture completeness: level 0 defined (all cube
    /// faces, same size), NPOT restrictions, mipmap chain present
    /// when the min filter needs it.
    fn is_complete(&self) -> bool {
        let Some(base) = self.level0() else {
            return false;
        };
        if base.width == 0 || base.height == 0 {
            return false;
        }
        let faces = if self.target == gl::TEXTURE_CUBE_MAP {
            6
        } else {
            1
        };
        for face in &self.faces[..faces] {
            match face.first().and_then(|l| l.as_ref()) {
                Some(level) if level.width == base.width && level.height == base.height => {}
                _ => return false,
            }
        }
        if self.target == gl::TEXTURE_CUBE_MAP && base.width != base.height {
            return false;
        }
        let pot = base.width.is_power_of_two() && base.height.is_power_of_two();
        let mipmap_filter = matches!(
            self.min_filter,
            gl::NEAREST_MIPMAP_NEAREST
                | gl::LINEAR_MIPMAP_NEAREST
                | gl::NEAREST_MIPMAP_LINEAR
                | gl::LINEAR_MIPMAP_LINEAR
        );
        if !pot
            && (mipmap_filter
                || self.wrap_s != gl::CLAMP_TO_EDGE
                || self.wrap_t != gl::CLAMP_TO_EDGE)
        {
            return false;
        }
        if mipmap_filter {
            let levels = mip_levels(base.width, base.height);
            for face in &self.faces[..faces] {
                for level in 0..levels {
                    let (w, h) = (
                        (base.width >> level).max(1),
                        (base.height >> level).max(1),
                    );
                    match face.get(level as usize).and_then(|l| l.as_ref()) {
                        Some(l) if l.width == w && l.height == h => {}
                        _ => return false,
                    }
                }
            }
        }
        true
    }
}

fn mip_levels(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

struct ShaderObj {
    stage: Stage,
    source: String,
    parsed: Option<ParsedShader>,
    compiled: bool,
    log: String,
    deleted: bool,
}

struct ProgramObj {
    vertex: Option<u64>,
    fragment: Option<u64>,
    linked: bool,
    log: String,
    deleted: bool,
    bind_attrib: HashMap<String, u32>,
    data: Option<Box<LinkedProgram>>,
}

/// One active attribute of a linked program.
#[derive(Clone)]
struct ActiveAttrib {
    name: String,
    ty: String,
    location: u32,
    /// Locations occupied (matrix columns).
    span: u32,
}

/// One uniform leaf (a settable location): a scalar/vector/matrix,
/// one array element, or one struct field.
#[derive(Clone)]
struct UniformLeaf {
    /// Full path: `u_color`, `u_weights[2]`, `u_light.color`.
    path: String,
    /// Byte offset in the std140 block (samplers: unused).
    offset: u32,
    /// Components per value (matrix: cols*rows).
    components: u32,
    /// Matrix columns (0 when not a matrix).
    matrix_cols: u32,
    kind: ScalarKind,
    /// Sampler element index into `LinkedProgram::samplers`.
    sampler: Option<usize>,
}

/// One entry of `getActiveUniform` (top-level declaration).
#[derive(Clone)]
struct ActiveUniform {
    name: String,
    gl_type: u32,
    size: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScalarKind {
    Float,
    Int,
    Bool,
    Sampler2D,
    SamplerCube,
}

/// One sampler element of a linked program (arrays expand).
#[derive(Clone)]
struct SamplerInfo {
    cube: bool,
    /// Set-1 binding of the texture (sampler object at +1).
    binding: u32,
    /// Current texture unit (`uniform1i`), default 0.
    unit: i32,
}

struct LinkedProgram {
    attribs: Vec<ActiveAttrib>,
    active_uniforms: Vec<ActiveUniform>,
    leaves: Vec<UniformLeaf>,
    samplers: Vec<SamplerInfo>,
    /// std140 block size (0 when the program has no plain uniforms).
    block_size: u32,
    /// CPU copy of the uniform block, seeded with initializers.
    uniform_values: Vec<u8>,
    uniform_gpu: Option<wgpu::Buffer>,
    vs_module: wgpu::ShaderModule,
    fs_module: wgpu::ShaderModule,
    /// Fragment module without a colour output (depth-only FBOs).
    fs_module_no_color: Option<wgpu::ShaderModule>,
    /// Translated fragment source, kept to build the no-colour
    /// variant on demand.
    fs_source_no_color: String,
    group0_layout: wgpu::BindGroupLayout,
    group1_layout: wgpu::BindGroupLayout,
    pipeline_cache: HashMap<String, wgpu::RenderPipeline>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Attachment {
    Texture { id: u64, level: u32, face: u32 },
    Renderbuffer { id: u64 },
}

struct FramebufferObj {
    color: Option<Attachment>,
    depth: Option<Attachment>,
    stencil: Option<Attachment>,
}

struct RenderbufferObj {
    width: u32,
    height: u32,
    internal_format: u32,
    gpu: Option<wgpu::Texture>,
}

#[derive(Clone, Copy)]
struct AttribState {
    enabled: bool,
    buffer: Option<u64>,
    size: u32,
    ty: u32,
    normalized: bool,
    stride: u32,
    offset: u32,
    constant: [f32; 4],
}

impl Default for AttribState {
    fn default() -> Self {
        Self {
            enabled: false,
            buffer: None,
            size: 4,
            ty: gl::FLOAT,
            normalized: false,
            stride: 0,
            offset: 0,
            constant: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

#[derive(Clone, Copy)]
struct StencilFace {
    func: u32,
    ref_value: i32,
    value_mask: u32,
    fail: u32,
    depth_fail: u32,
    depth_pass: u32,
    write_mask: u32,
}

impl Default for StencilFace {
    fn default() -> Self {
        Self {
            func: gl::ALWAYS,
            ref_value: 0,
            value_mask: 0xFFFF_FFFF,
            fail: gl::KEEP,
            depth_fail: gl::KEEP,
            depth_pass: gl::KEEP,
            write_mask: 0xFFFF_FFFF,
        }
    }
}

/// The full GL state vector (reset on context creation, resize,
/// and context restore — objects survive resize, not restore).
#[derive(Clone)]
struct GlState {
    viewport: [i32; 4],
    scissor: [i32; 4],
    scissor_test: bool,
    clear_color: [f32; 4],
    clear_depth: f32,
    clear_stencil: i32,
    color_mask: [bool; 4],
    depth_mask: bool,
    depth_test: bool,
    depth_func: u32,
    depth_range: [f32; 2],
    blend: bool,
    blend_src_rgb: u32,
    blend_dst_rgb: u32,
    blend_src_alpha: u32,
    blend_dst_alpha: u32,
    blend_eq_rgb: u32,
    blend_eq_alpha: u32,
    blend_color: [f32; 4],
    cull_face: bool,
    cull_mode: u32,
    front_face: u32,
    stencil_test: bool,
    stencil_front: StencilFace,
    stencil_back: StencilFace,
    polygon_offset_fill: bool,
    polygon_offset_factor: f32,
    polygon_offset_units: f32,
    dither: bool,
    sample_alpha_to_coverage: bool,
    sample_coverage: bool,
    sample_coverage_value: f32,
    sample_coverage_invert: bool,
    line_width: f32,
    generate_mipmap_hint: u32,
    unpack_alignment: u32,
    pack_alignment: u32,
    unpack_flip_y: bool,
    unpack_premultiply_alpha: bool,
    active_texture: u32,
    array_buffer: Option<u64>,
    element_array_buffer: Option<u64>,
    current_program: Option<u64>,
    framebuffer: Option<u64>,
    renderbuffer: Option<u64>,
    /// Per-unit bound textures: (2D binding, cube binding).
    texture_units: [(Option<u64>, Option<u64>); 32],
    attribs: [AttribState; 16],
}

impl GlState {
    fn new(width: u32, height: u32) -> Self {
        Self {
            viewport: [0, 0, width as i32, height as i32],
            scissor: [0, 0, width as i32, height as i32],
            scissor_test: false,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            clear_stencil: 0,
            color_mask: [true; 4],
            depth_mask: true,
            depth_test: false,
            depth_func: gl::LESS,
            depth_range: [0.0, 1.0],
            blend: false,
            blend_src_rgb: gl::ONE,
            blend_dst_rgb: gl::ZERO,
            blend_src_alpha: gl::ONE,
            blend_dst_alpha: gl::ZERO,
            blend_eq_rgb: gl::FUNC_ADD,
            blend_eq_alpha: gl::FUNC_ADD,
            blend_color: [0.0; 4],
            cull_face: false,
            cull_mode: gl::BACK,
            front_face: gl::CCW,
            stencil_test: false,
            stencil_front: StencilFace::default(),
            stencil_back: StencilFace::default(),
            polygon_offset_fill: false,
            polygon_offset_factor: 0.0,
            polygon_offset_units: 0.0,
            dither: true,
            sample_alpha_to_coverage: false,
            sample_coverage: false,
            sample_coverage_value: 1.0,
            sample_coverage_invert: false,
            line_width: 1.0,
            generate_mipmap_hint: gl::DONT_CARE,
            unpack_alignment: 4,
            pack_alignment: 4,
            unpack_flip_y: false,
            unpack_premultiply_alpha: false,
            active_texture: 0,
            array_buffer: None,
            element_array_buffer: None,
            current_program: None,
            framebuffer: None,
            renderbuffer: None,
            texture_units: [(None, None); 32],
            attribs: [AttribState::default(); 16],
        }
    }
}

/// A WebGL 1.0 context: state, objects, and the drawing buffer.
pub struct WebGlContext {
    gpu: Arc<Gpu>,
    attrs: GlContextAttrs,
    /// MSAA actually in use (requested + adapter-supported).
    antialias: bool,
    width: u32,
    height: u32,
    color_tex: Option<wgpu::Texture>,
    msaa_tex: Option<wgpu::Texture>,
    depth_tex: Option<wgpu::Texture>,
    state: GlState,
    buffers: HashMap<u64, BufferObj>,
    textures: HashMap<u64, TextureObj>,
    shaders: HashMap<u64, ShaderObj>,
    programs: HashMap<u64, ProgramObj>,
    framebuffers: HashMap<u64, FramebufferObj>,
    renderbuffers: HashMap<u64, RenderbufferObj>,
    next_id: u64,
    errors: VecDeque<u32>,
    lost: bool,
    origin_clean: bool,
    dirty: bool,
    extensions_enabled: HashSet<String>,
    sampler_cache: HashMap<(u32, u32, u32, u32), wgpu::Sampler>,
    black_2d: Option<wgpu::Texture>,
    black_cube: Option<wgpu::Texture>,
    clear_pipelines: HashMap<String, wgpu::RenderPipeline>,
}

impl WebGlContext {
    /// Create a context at the canvas's attribute size. `None`
    /// when no GPU adapter exists, or when
    /// `failIfMajorPerformanceCaveat` meets a CPU adapter.
    pub fn new(width: u32, height: u32, attrs: GlContextAttrs) -> Option<Self> {
        let gpu = gpu()?;
        if attrs.fail_if_major_performance_caveat && gpu.is_cpu {
            return None;
        }
        let mut ctx = Self {
            gpu,
            attrs,
            antialias: false,
            width: 0,
            height: 0,
            color_tex: None,
            msaa_tex: None,
            depth_tex: None,
            state: GlState::new(width, height),
            buffers: HashMap::new(),
            textures: HashMap::new(),
            shaders: HashMap::new(),
            programs: HashMap::new(),
            framebuffers: HashMap::new(),
            renderbuffers: HashMap::new(),
            next_id: 1,
            errors: VecDeque::new(),
            lost: false,
            origin_clean: true,
            dirty: true,
            extensions_enabled: HashSet::new(),
            sampler_cache: HashMap::new(),
            black_2d: None,
            black_cube: None,
            clear_pipelines: HashMap::new(),
        };
        ctx.allocate_drawing_buffer(width, height);
        Some(ctx)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn origin_clean(&self) -> bool {
        self.origin_clean
    }

    /// Cross-origin data entered the canvas: pixel readback
    /// (`readPixels`, `toDataURL`) is refused from here on.
    pub fn taint(&mut self) {
        self.origin_clean = false;
    }

    fn depth_format(&self) -> Option<wgpu::TextureFormat> {
        match (self.attrs.depth, self.attrs.stencil) {
            (true, true) | (false, true) => Some(wgpu::TextureFormat::Depth24PlusStencil8),
            (true, false) => Some(wgpu::TextureFormat::Depth24Plus),
            (false, false) => None,
        }
    }

    fn sample_count(&self) -> u32 {
        if self.antialias { 4 } else { 1 }
    }

    /// (Re)allocate the drawing buffer at a new size and reset
    /// state, per spec. Objects survive; bindings do not.
    fn allocate_drawing_buffer(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.state = GlState::new(width, height);
        self.color_tex = None;
        self.msaa_tex = None;
        self.depth_tex = None;
        self.antialias = false;
        self.dirty = true;
        if width == 0 || height == 0 {
            return;
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let make = |format, sample_count, usage| {
            self.gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pluto-webgl-drawing-buffer"),
                size,
                mip_level_count: 1,
                sample_count,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        self.color_tex = Some(make(
            wgpu::TextureFormat::Rgba8Unorm,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
        ));
        if self.attrs.antialias {
            // MSAA support is adapter/format dependent; probe with
            // an error scope and fall back honestly.
            let scope = self
                .gpu
                .device
                .push_error_scope(wgpu::ErrorFilter::Validation);
            let msaa = make(
                wgpu::TextureFormat::Rgba8Unorm,
                4,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            );
            let depth_msaa = self.depth_format().map(|format| {
                make(format, 4, wgpu::TextureUsages::RENDER_ATTACHMENT)
            });
            if block_on(scope.pop()).is_none() {
                self.msaa_tex = Some(msaa);
                self.depth_tex = depth_msaa;
                self.antialias = true;
            }
        }
        if self.depth_tex.is_none()
            && let Some(format) = self.depth_format()
        {
            self.depth_tex = Some(make(
                format,
                1,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            ));
        }
        // The drawing buffer starts cleared to transparent black
        // (spec), depth 1, stencil 0 — render one clear pass so
        // LoadOp::Load draws see defined contents.
        self.clear_drawing_buffer_initial();
    }

    /// Resize (canvas `width`/`height` set). False when the size
    /// exceeds the raster cap (the bitmap keeps its old size).
    pub fn resize(&mut self, width: u32, height: u32) -> bool {
        if (width as usize).saturating_mul(height as usize) > MAX_RASTER_PIXELS {
            return false;
        }
        self.allocate_drawing_buffer(width, height);
        true
    }

    fn clear_drawing_buffer_initial(&mut self) {
        let Some(color) = &self.color_tex else {
            return;
        };
        let color_view = color.create_view(&Default::default());
        let msaa_view = self
            .msaa_tex
            .as_ref()
            .map(|t| t.create_view(&Default::default()));
        let depth_view = self
            .depth_tex
            .as_ref()
            .map(|t| t.create_view(&Default::default()));
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pluto-webgl-initial-clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: msaa_view.as_ref().unwrap_or(&color_view),
                    depth_slice: None,
                    resolve_target: msaa_view.as_ref().map(|_| &color_view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: depth_view.as_ref().map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(0),
                            store: wgpu::StoreOp::Store,
                        }),
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        self.gpu.queue.submit([encoder.finish()]);
    }

    /// Read the drawing buffer back to CPU RGBA (top-down,
    /// straight alpha for compositing).
    fn read_drawing_buffer(&mut self) -> DecodedImage {
        let (width, height) = (self.width, self.height);
        if width == 0 || height == 0 || self.color_tex.is_none() {
            return DecodedImage {
                width,
                height,
                rgba: vec![0; (width * height * 4) as usize],
            };
        }
        let texture = self.color_tex.clone().expect("checked");
        let mut rgba = self.read_texture_region(
            &texture,
            TexRegion { level: 0, layer: 0, x: 0, y: 0, width, height },
        );
        // Alpha fixups for compositing: an alpha:false buffer is
        // opaque; a premultiplied buffer is un-premultiplied so
        // the shell's straight-alpha image path shows it right.
        if !self.attrs.alpha {
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        } else if self.attrs.premultiplied_alpha {
            for px in rgba.as_chunks_mut::<4>().0 {
                let a = px[3] as u32;
                if a > 0 && a < 255 {
                    for c in &mut px[..3] {
                        *c = (((*c as u32) * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
        }
        DecodedImage {
            width,
            height,
            rgba,
        }
    }

    /// The bitmap for compositing, clearing the dirty flag.
    pub fn take_bitmap(&mut self) -> DecodedImage {
        self.dirty = false;
        self.read_drawing_buffer()
    }

    /// The bitmap without clearing the dirty flag.
    pub fn bitmap(&mut self) -> DecodedImage {
        self.read_drawing_buffer()
    }

    /// `toDataURL()` PNG. `Err(Tainted)` when tainted.
    pub fn to_data_url(&mut self) -> Result<String, crate::canvas::CanvasError> {
        if !self.origin_clean {
            return Err(crate::canvas::CanvasError::Tainted);
        }
        let img = self.read_drawing_buffer();
        if img.width == 0 || img.height == 0 {
            return Ok("data:,".to_string());
        }
        let mut png = Vec::new();
        {
            let encoder = image::codecs::png::PngEncoder::new(&mut png);
            use image::ImageEncoder as _;
            encoder
                .write_image(&img.rgba, img.width, img.height, image::ExtendedColorType::Rgba8)
                .map_err(|_| crate::canvas::CanvasError::Empty)?;
        }
        Ok(format!(
            "data:image/png;base64,{}",
            crate::canvas::base64_encode(&png)
        ))
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn set_error(&mut self, error: u32) {
        if self.errors.len() < 16 {
            self.errors.push_back(error);
        }
    }
}

// ------------------------------------------------------------------
// Uniform type layout (std140)
// ------------------------------------------------------------------

#[derive(Clone, Debug)]
enum TypeTree {
    Scalar(ScalarKind),
    Vector(ScalarKind, u32),
    Matrix(u32, u32), // cols, rows
    Array(Box<TypeTree>, u32),
    Struct(Vec<(String, TypeTree)>),
}

fn type_tree(ty: &str, structs: &[StructDef]) -> Option<TypeTree> {
    use ScalarKind::*;
    Some(match ty {
        "float" => TypeTree::Scalar(Float),
        "int" => TypeTree::Scalar(Int),
        "bool" => TypeTree::Scalar(Bool),
        "vec2" => TypeTree::Vector(Float, 2),
        "vec3" => TypeTree::Vector(Float, 3),
        "vec4" => TypeTree::Vector(Float, 4),
        "ivec2" => TypeTree::Vector(Int, 2),
        "ivec3" => TypeTree::Vector(Int, 3),
        "ivec4" => TypeTree::Vector(Int, 4),
        "bvec2" => TypeTree::Vector(Bool, 2),
        "bvec3" => TypeTree::Vector(Bool, 3),
        "bvec4" => TypeTree::Vector(Bool, 4),
        "mat2" => TypeTree::Matrix(2, 2),
        "mat3" => TypeTree::Matrix(3, 3),
        "mat4" => TypeTree::Matrix(4, 4),
        "sampler2D" => TypeTree::Scalar(Sampler2D),
        "samplerCube" => TypeTree::Scalar(SamplerCube),
        name => {
            let def = structs.iter().find(|s| s.name == name)?;
            let mut fields = Vec::new();
            for field in &def.fields {
                let mut tree = type_tree(&field.ty, structs)?;
                if let Some(n) = field.array {
                    tree = TypeTree::Array(Box::new(tree), n);
                }
                fields.push((field.name.clone(), tree));
            }
            TypeTree::Struct(fields)
        }
    })
}

/// std140 (alignment, size).
fn std140_layout(tree: &TypeTree) -> (u32, u32) {
    match tree {
        TypeTree::Scalar(_) => (4, 4),
        TypeTree::Vector(_, 2) => (8, 8),
        TypeTree::Vector(_, 3) => (16, 12),
        TypeTree::Vector(_, _) => (16, 16),
        TypeTree::Matrix(cols, _) => (16, cols * 16),
        TypeTree::Array(elem, n) => {
            let (_, size) = std140_layout(elem);
            let stride = size.div_ceil(16) * 16;
            (16, stride * n)
        }
        TypeTree::Struct(fields) => {
            let mut offset: u32 = 0;
            let mut align: u32 = 16;
            for (_, field) in fields {
                let (field_align, field_size) = std140_layout(field);
                align = align.max(field_align);
                offset = offset.div_ceil(field_align) * field_align + field_size;
            }
            (align, offset.div_ceil(16) * 16)
        }
    }
}

fn gl_type_of(tree: &TypeTree) -> u32 {
    use ScalarKind::*;
    match tree {
        TypeTree::Scalar(Float) => gl::FLOAT,
        TypeTree::Scalar(Int) => gl::INT,
        TypeTree::Scalar(Bool) => gl::BOOL,
        TypeTree::Scalar(Sampler2D) => gl::SAMPLER_2D,
        TypeTree::Scalar(SamplerCube) => gl::SAMPLER_CUBE,
        TypeTree::Vector(Float, 2) => gl::FLOAT_VEC2,
        TypeTree::Vector(Float, 3) => gl::FLOAT_VEC3,
        TypeTree::Vector(Float, _) => gl::FLOAT_VEC4,
        TypeTree::Vector(Int, 2) => gl::INT_VEC2,
        TypeTree::Vector(Int, 3) => gl::INT_VEC3,
        TypeTree::Vector(Int, _) => gl::INT_VEC4,
        TypeTree::Vector(Bool, 2) => gl::BOOL_VEC2,
        TypeTree::Vector(Bool, 3) => gl::BOOL_VEC3,
        TypeTree::Vector(Bool, _) => gl::BOOL_VEC4,
        TypeTree::Vector(Sampler2D, _) => gl::SAMPLER_2D,
        TypeTree::Vector(SamplerCube, _) => gl::SAMPLER_CUBE,
        TypeTree::Matrix(2, _) => gl::FLOAT_MAT2,
        TypeTree::Matrix(3, _) => gl::FLOAT_MAT3,
        TypeTree::Matrix(_, _) => gl::FLOAT_MAT4,
        TypeTree::Array(elem, _) => gl_type_of(elem),
        TypeTree::Struct(_) => gl::FLOAT,
    }
}

/// Enumerate settable leaves under a uniform declaration.
fn collect_leaves(
    tree: &TypeTree,
    path: &str,
    offset: u32,
    out: &mut Vec<UniformLeaf>,
) {
    match tree {
        TypeTree::Scalar(kind) => out.push(UniformLeaf {
            path: path.to_string(),
            offset,
            components: 1,
            matrix_cols: 0,
            kind: *kind,
            sampler: None,
        }),
        TypeTree::Vector(kind, n) => out.push(UniformLeaf {
            path: path.to_string(),
            offset,
            components: *n,
            matrix_cols: 0,
            kind: *kind,
            sampler: None,
        }),
        TypeTree::Matrix(cols, rows) => out.push(UniformLeaf {
            path: path.to_string(),
            offset,
            components: cols * rows,
            matrix_cols: *cols,
            kind: ScalarKind::Float,
            sampler: None,
        }),
        TypeTree::Array(elem, n) => {
            let (_, size) = std140_layout(elem);
            let stride = size.div_ceil(16) * 16;
            for i in 0..*n {
                collect_leaves(elem, &format!("{path}[{i}]"), offset + i * stride, out);
            }
        }
        TypeTree::Struct(fields) => {
            let mut field_offset = offset;
            for (name, field) in fields {
                let (align, size) = std140_layout(field);
                field_offset = field_offset.div_ceil(align) * align;
                collect_leaves(field, &format!("{path}.{name}"), field_offset, out);
                field_offset += size;
            }
        }
    }
}

// ------------------------------------------------------------------
// Shader compile + program link
// ------------------------------------------------------------------

/// Parse + validate translated GLSL 450 with naga. On success the
/// module; on failure info-log text.
fn naga_compile(stage: Stage, source: &str) -> Result<naga::Module, String> {
    let naga_stage = match stage {
        Stage::Vertex => naga::ShaderStage::Vertex,
        Stage::Fragment => naga::ShaderStage::Fragment,
    };
    let mut frontend = naga::front::glsl::Frontend::default();
    let module = frontend
        .parse(&naga::front::glsl::Options::from(naga_stage), source)
        .map_err(|errors| format_glsl_errors(source, &errors))?;
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    );
    validator
        .validate(&module)
        .map_err(|err| format!("ERROR: shader validation failed: {err:?}"))?;
    Ok(module)
}

fn format_glsl_errors(
    source: &str,
    errors: &naga::front::glsl::ParseErrors,
) -> String {
    let mut log = String::new();
    for error in &errors.errors {
        let location = error.meta.location(source);
        log.push_str(&format!(
            "ERROR: 0:{}: {:?}\n",
            location.line_number, error.kind
        ));
    }
    if log.is_empty() {
        log.push_str("ERROR: shader compilation failed\n");
    }
    log
}

/// Which uniform-block members / globals a naga module actually
/// references (for active-uniform/attribute determination).
struct ModuleUsage {
    /// Uniform block member indices referenced.
    uniform_members: HashSet<u32>,
    /// Global variable names referenced.
    globals: HashSet<String>,
}

fn module_usage(module: &naga::Module) -> ModuleUsage {
    // Find the uniform block global (set 0 binding 0).
    let mut block_handle = None;
    for (handle, global) in module.global_variables.iter() {
        if global.space == naga::AddressSpace::Uniform {
            block_handle = Some(handle);
        }
    }
    let mut usage = ModuleUsage {
        uniform_members: HashSet::new(),
        globals: HashSet::new(),
    };
    let mut scan = |function: &naga::Function| {
        for (_, expr) in function.expressions.iter() {
            match expr {
                naga::Expression::GlobalVariable(handle) => {
                    if let Some(name) = &module.global_variables[*handle].name {
                        usage.globals.insert(name.clone());
                    }
                }
                naga::Expression::AccessIndex { base, index } => {
                    if let naga::Expression::GlobalVariable(handle) = function.expressions[*base]
                        && Some(handle) == block_handle
                    {
                        usage.uniform_members.insert(*index);
                    }
                }
                _ => {}
            }
        }
    };
    for (_, function) in module.functions.iter() {
        scan(function);
    }
    for entry in &module.entry_points {
        scan(&entry.function);
    }
    usage
}

/// Uniform block member offsets from the naga module (authoritative
/// std140 layout), by member name; plus total span.
fn block_layout(module: &naga::Module) -> (HashMap<String, u32>, u32) {
    for (_, global) in module.global_variables.iter() {
        if global.space != naga::AddressSpace::Uniform {
            continue;
        }
        if let naga::TypeInner::Struct { members, span } = &module.types[global.ty].inner {
            let mut offsets = HashMap::new();
            for member in members {
                if let Some(name) = &member.name {
                    offsets.insert(name.clone(), member.offset);
                }
            }
            return (offsets, *span);
        }
    }
    (HashMap::new(), 0)
}

impl WebGlContext {
    fn derivatives_enabled(&self) -> bool {
        self.extensions_enabled
            .contains("OES_standard_derivatives")
    }

    fn compile_shader(&mut self, id: u64) {
        let Some(shader) = self.shaders.get(&id) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };
        let stage = shader.stage;
        let source = shader.source.clone();
        let parsed = match crate::webgl_glsl::parse_shader(
            stage,
            &source,
            self.derivatives_enabled(),
        ) {
            Ok(parsed) => parsed,
            Err(log) => {
                if let Some(shader) = self.shaders.get_mut(&id) {
                    shader.compiled = false;
                    shader.log = log;
                    shader.parsed = None;
                }
                return;
            }
        };
        // Provisional assignments for validation.
        let mut attrib_locations = HashMap::new();
        let mut next = 0;
        for attr in &parsed.attributes {
            attrib_locations.insert(attr.name.clone(), next);
            next += crate::webgl_glsl::attribute_location_span(attr);
        }
        let mut varying_locations = HashMap::new();
        let mut next = 0;
        for varying in &parsed.varyings {
            varying_locations.insert(varying.name.clone(), next);
            next += crate::webgl_glsl::varying_location_span(varying);
        }
        let mut sampler_bindings = HashMap::new();
        let mut next = 0;
        for sampler in &parsed.samplers {
            sampler_bindings.insert(sampler.name.clone(), next);
            next += sampler.array.unwrap_or(1) * 2;
        }
        let translated = crate::webgl_glsl::translate(
            &parsed,
            &TranslateOpts {
                attrib_locations: &attrib_locations,
                varying_locations: &varying_locations,
                uniform_block: &parsed.uniforms,
                sampler_bindings: &sampler_bindings,
                frag_out: true,
            },
        );
        let result = translated.and_then(|src| naga_compile(stage, &src).map(|_| ()));
        if let Some(shader) = self.shaders.get_mut(&id) {
            match result {
                Ok(()) => {
                    shader.compiled = true;
                    shader.log = String::new();
                    shader.parsed = Some(parsed);
                }
                Err(log) => {
                    shader.compiled = false;
                    shader.log = log;
                    shader.parsed = None;
                }
            }
        }
    }

    fn link_program(&mut self, id: u64) {
        let Some(program) = self.programs.get(&id) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };
        let (vertex_id, fragment_id) = (program.vertex, program.fragment);
        let bind_attrib = program.bind_attrib.clone();
        let fail = |ctx: &mut Self, log: String| {
            if let Some(program) = ctx.programs.get_mut(&id) {
                program.linked = false;
                program.log = log;
                program.data = None;
            }
        };
        let (Some(vertex_id), Some(fragment_id)) = (vertex_id, fragment_id) else {
            fail(
                self,
                "ERROR: program must have both a vertex and a fragment shader attached"
                    .to_string(),
            );
            return;
        };
        let (Some(vs), Some(fs)) = (
            self.shaders.get(&vertex_id),
            self.shaders.get(&fragment_id),
        ) else {
            fail(self, "ERROR: attached shader no longer exists".to_string());
            return;
        };
        if !vs.compiled || !fs.compiled {
            fail(
                self,
                "ERROR: attached shader has not compiled successfully".to_string(),
            );
            return;
        }
        let vs_parsed = vs.parsed.clone().expect("compiled shader is parsed");
        let fs_parsed = fs.parsed.clone().expect("compiled shader is parsed");

        // Varying matching: every fragment varying must be declared
        // in the vertex shader with the same type.
        for fv in &fs_parsed.varyings {
            match vs_parsed.varyings.iter().find(|v| v.name == fv.name) {
                Some(vv) if vv.ty == fv.ty && vv.array == fv.array => {}
                Some(_) => {
                    fail(
                        self,
                        format!("ERROR: varying '{}' has mismatched types", fv.name),
                    );
                    return;
                }
                None => {
                    fail(
                        self,
                        format!(
                            "ERROR: fragment varying '{}' is not declared in the vertex shader",
                            fv.name
                        ),
                    );
                    return;
                }
            }
        }
        // Merge uniforms; type conflicts fail the link.
        let mut uniform_block: Vec<Decl> = Vec::new();
        for decl in vs_parsed.uniforms.iter().chain(fs_parsed.uniforms.iter()) {
            match uniform_block.iter().find(|d| d.name == decl.name) {
                Some(existing) => {
                    if existing.ty != decl.ty || existing.array != decl.array {
                        fail(
                            self,
                            format!("ERROR: uniform '{}' has mismatched types", decl.name),
                        );
                        return;
                    }
                }
                None => uniform_block.push(decl.clone()),
            }
        }
        // Merge samplers (vertex first, then fragment).
        let mut sampler_decls: Vec<Decl> = Vec::new();
        for decl in vs_parsed.samplers.iter().chain(fs_parsed.samplers.iter()) {
            match sampler_decls.iter().find(|d| d.name == decl.name) {
                Some(existing) => {
                    if existing.ty != decl.ty || existing.array != decl.array {
                        fail(
                            self,
                            format!("ERROR: sampler '{}' has mismatched types", decl.name),
                        );
                        return;
                    }
                }
                None => sampler_decls.push(decl.clone()),
            }
        }
        let vs_sampler_count: u32 = vs_parsed
            .samplers
            .iter()
            .map(|s| s.array.unwrap_or(1))
            .sum();
        let fs_sampler_count: u32 = fs_parsed
            .samplers
            .iter()
            .map(|s| s.array.unwrap_or(1))
            .sum();
        if vs_sampler_count > 16 || fs_sampler_count > 16 {
            fail(
                self,
                "ERROR: too many sampler uniforms for one stage (max 16)".to_string(),
            );
            return;
        }
        // Attribute locations: bindAttribLocation first, then
        // sequential assignment skipping used spans.
        let mut attrib_locations: HashMap<String, u32> = HashMap::new();
        let mut used = [false; 16];
        for attr in &vs_parsed.attributes {
            if let Some(&location) = bind_attrib.get(&attr.name) {
                let span = crate::webgl_glsl::attribute_location_span(attr);
                if location + span > 16
                    || (location..location + span).any(|l| used[l as usize])
                {
                    fail(
                        self,
                        format!(
                            "ERROR: attribute '{}' bound to overlapping location {location}",
                            attr.name
                        ),
                    );
                    return;
                }
                for l in location..location + span {
                    used[l as usize] = true;
                }
                attrib_locations.insert(attr.name.clone(), location);
            }
        }
        for attr in &vs_parsed.attributes {
            if attrib_locations.contains_key(&attr.name) {
                continue;
            }
            let span = crate::webgl_glsl::attribute_location_span(attr);
            let mut placed = None;
            for start in 0..=(16 - span) {
                if (start..start + span).all(|l| !used[l as usize]) {
                    placed = Some(start);
                    break;
                }
            }
            let Some(location) = placed else {
                fail(
                    self,
                    "ERROR: too many vertex attributes (max 16 locations)".to_string(),
                );
                return;
            };
            for l in location..location + span {
                used[l as usize] = true;
            }
            attrib_locations.insert(attr.name.clone(), location);
        }
        // Varying locations: fragment order, then vertex-only.
        let mut varying_locations: HashMap<String, u32> = HashMap::new();
        let mut next = 0u32;
        for varying in fs_parsed.varyings.iter().chain(vs_parsed.varyings.iter()) {
            if varying_locations.contains_key(&varying.name) {
                continue;
            }
            varying_locations.insert(varying.name.clone(), next);
            next += crate::webgl_glsl::varying_location_span(varying);
        }
        if next > 15 {
            fail(
                self,
                format!("ERROR: too many varying vectors ({next} > 15)"),
            );
            return;
        }
        // Sampler bindings.
        let mut sampler_bindings: HashMap<String, u32> = HashMap::new();
        let mut next = 0u32;
        for sampler in &sampler_decls {
            sampler_bindings.insert(sampler.name.clone(), next);
            next += sampler.array.unwrap_or(1) * 2;
        }

        let vs_source = crate::webgl_glsl::translate(
            &vs_parsed,
            &TranslateOpts {
                attrib_locations: &attrib_locations,
                varying_locations: &varying_locations,
                uniform_block: &uniform_block,
                sampler_bindings: &sampler_bindings,
                frag_out: true,
            },
        );
        let fs_source = crate::webgl_glsl::translate(
            &fs_parsed,
            &TranslateOpts {
                attrib_locations: &attrib_locations,
                varying_locations: &varying_locations,
                uniform_block: &uniform_block,
                sampler_bindings: &sampler_bindings,
                frag_out: true,
            },
        );
        let fs_source_no_color = crate::webgl_glsl::translate(
            &fs_parsed,
            &TranslateOpts {
                attrib_locations: &attrib_locations,
                varying_locations: &varying_locations,
                uniform_block: &uniform_block,
                sampler_bindings: &sampler_bindings,
                frag_out: false,
            },
        );
        let (vs_source, fs_source, fs_source_no_color) =
            match (vs_source, fs_source, fs_source_no_color) {
                (Ok(a), Ok(b), Ok(c)) => (a, b, c),
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                    fail(self, e);
                    return;
                }
            };
        let vs_module = match naga_compile(Stage::Vertex, &vs_source) {
            Ok(module) => module,
            Err(log) => {
                fail(self, log);
                return;
            }
        };
        let fs_module = match naga_compile(Stage::Fragment, &fs_source) {
            Ok(module) => module,
            Err(log) => {
                fail(self, log);
                return;
            }
        };
        let vs_usage = module_usage(&vs_module);
        let fs_usage = module_usage(&fs_module);
        let (member_offsets, block_span) = {
            let (offsets, span) = block_layout(&vs_module);
            if span > 0 {
                (offsets, span)
            } else {
                block_layout(&fs_module)
            }
        };
        let block_size = if uniform_block.is_empty() {
            0
        } else {
            block_span.max(16)
        };
        if block_size / 16 > 224 {
            fail(
                self,
                "ERROR: too many uniform vectors (max 224)".to_string(),
            );
            return;
        }

        // Struct definitions from both stages.
        let mut structs: Vec<StructDef> = Vec::new();
        for def in vs_parsed.structs.iter().chain(fs_parsed.structs.iter()) {
            if !structs.iter().any(|s| s.name == def.name) {
                structs.push(def.clone());
            }
        }

        // Active attributes: referenced in the vertex module.
        let mut attribs = Vec::new();
        for attr in &vs_parsed.attributes {
            let renamed = crate::webgl_glsl::gl_name(&attr.name);
            if vs_usage.globals.contains(&renamed) {
                attribs.push(ActiveAttrib {
                    name: attr.name.clone(),
                    ty: attr.ty.clone(),
                    location: attrib_locations[&attr.name],
                    span: crate::webgl_glsl::attribute_location_span(attr),
                });
            }
        }
        // Active uniforms + leaves.
        let mut active_uniforms = Vec::new();
        let mut leaves: Vec<UniformLeaf> = Vec::new();
        let mut uniform_values = vec![0u8; block_size as usize];
        for (index, decl) in uniform_block.iter().enumerate() {
            let renamed = crate::webgl_glsl::gl_name(&decl.name);
            let member_index = member_offsets
                .keys()
                .position(|name| name == &renamed)
                .map(|_| index as u32);
            let _ = member_index;
            let active = vs_usage.uniform_members.contains(&(index as u32))
                || fs_usage.uniform_members.contains(&(index as u32));
            let offset = member_offsets.get(&renamed).copied().unwrap_or(0);
            // Seed initializer values whether active or not.
            if let Some(init) = &decl.init {
                write_uniform_init(&mut uniform_values, offset, decl, init);
            }
            if !active {
                continue;
            }
            let Some(mut tree) = type_tree(&decl.ty, &structs) else {
                continue;
            };
            let array_len = decl.array.unwrap_or(1);
            if let Some(n) = decl.array {
                tree = TypeTree::Array(Box::new(tree), n);
            }
            active_uniforms.push(ActiveUniform {
                name: if decl.array.is_some() {
                    format!("{}[0]", decl.name)
                } else {
                    decl.name.clone()
                },
                gl_type: gl_type_of(&tree),
                size: array_len,
            });
            collect_leaves(&tree, &decl.name, offset, &mut leaves);
        }
        // Samplers: active when referenced in either stage.
        let mut samplers: Vec<SamplerInfo> = Vec::new();
        for decl in &sampler_decls {
            let renamed = crate::webgl_glsl::gl_name(&decl.name);
            let count = decl.array.unwrap_or(1);
            let active = (0..count).any(|i| {
                let element = crate::webgl_glsl::gl_name(
                    &crate::webgl_glsl::sampler_element_name(decl, i),
                );
                vs_usage.globals.contains(&element) || fs_usage.globals.contains(&element)
            }) || vs_usage.globals.contains(&renamed)
                || fs_usage.globals.contains(&renamed);
            if active {
                active_uniforms.push(ActiveUniform {
                    name: if decl.array.is_some() {
                        format!("{}[0]", decl.name)
                    } else {
                        decl.name.clone()
                    },
                    gl_type: if decl.ty == "samplerCube" {
                        gl::SAMPLER_CUBE
                    } else {
                        gl::SAMPLER_2D
                    },
                    size: count,
                });
            }
            for i in 0..count {
                let sampler_index = samplers.len();
                samplers.push(SamplerInfo {
                    cube: decl.ty == "samplerCube",
                    binding: sampler_bindings[&decl.name] + i * 2,
                    unit: 0,
                });
                if active {
                    leaves.push(UniformLeaf {
                        path: if decl.array.is_some() {
                            format!("{}[{i}]", decl.name)
                        } else {
                            decl.name.clone()
                        },
                        offset: 0,
                        components: 1,
                        matrix_cols: 0,
                        kind: if decl.ty == "samplerCube" {
                            ScalarKind::SamplerCube
                        } else {
                            ScalarKind::Sampler2D
                        },
                        sampler: Some(sampler_index),
                    });
                }
            }
        }

        // Bind group layouts: group 0 = uniform block, group 1 =
        // texture/sampler pairs. Always exactly two groups.
        let device = &self.gpu.device;
        let group0_entries: &[wgpu::BindGroupLayoutEntry] = if block_size > 0 {
            &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }]
        } else {
            &[]
        };
        let group0_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pluto-webgl-uniforms"),
            entries: group0_entries,
        });
        let mut group1_entries: Vec<wgpu::BindGroupLayoutEntry> = Vec::new();
        for sampler in &samplers {
            group1_entries.push(wgpu::BindGroupLayoutEntry {
                binding: sampler.binding,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: if sampler.cube {
                        wgpu::TextureViewDimension::Cube
                    } else {
                        wgpu::TextureViewDimension::D2
                    },
                    multisampled: false,
                },
                count: None,
            });
            group1_entries.push(wgpu::BindGroupLayoutEntry {
                binding: sampler.binding + 1,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            });
        }
        let group1_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pluto-webgl-textures"),
            entries: &group1_entries,
        });
        let vs_shader_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto-webgl-vertex"),
            source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(vs_module)),
        });
        let fs_shader_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pluto-webgl-fragment"),
            source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(fs_module)),
        });

        if let Some(program) = self.programs.get_mut(&id) {
            program.linked = true;
            program.log = String::new();
            program.data = Some(Box::new(LinkedProgram {
                attribs,
                active_uniforms,
                leaves,
                samplers,
                block_size,
                uniform_values,
                uniform_gpu: None,
                vs_module: vs_shader_module,
                fs_module: fs_shader_module,
                fs_module_no_color: None,
                fs_source_no_color,
                group0_layout,
                group1_layout,
                pipeline_cache: HashMap::new(),
            }));
        }
    }
}

/// Seed a uniform's initializer values into the block.
fn write_uniform_init(values: &mut [u8], offset: u32, decl: &Decl, init: &[f64]) {
    let components = match decl.ty.as_str() {
        "vec2" | "ivec2" | "bvec2" => 2,
        "vec3" | "ivec3" | "bvec3" => 3,
        "vec4" | "ivec4" | "bvec4" => 4,
        "mat2" => 4,
        "mat3" => 9,
        "mat4" => 16,
        _ => 1,
    };
    let matrix_cols = match decl.ty.as_str() {
        "mat2" => 2,
        "mat3" => 3,
        "mat4" => 4,
        _ => 0,
    };
    for (i, value) in init.iter().take(components).enumerate() {
        let byte_offset = if matrix_cols > 0 {
            let rows = components.checked_div(matrix_cols).unwrap_or(1);
            offset as usize + (i / rows) * 16 + (i % rows) * 4
        } else {
            offset as usize + i * 4
        };
        if byte_offset + 4 <= values.len() {
            let bytes = if decl.ty.starts_with('i') || decl.ty.starts_with('b') {
                (*value as i32).to_le_bytes()
            } else {
                (*value as f32).to_le_bytes()
            };
            values[byte_offset..byte_offset + 4].copy_from_slice(&bytes);
        }
    }
}

// ------------------------------------------------------------------
// Render target resolution + drawing
// ------------------------------------------------------------------

/// The resolved current framebuffer for one draw/clear/readback.
struct Target {
    color_view: Option<wgpu::TextureView>,
    resolve_view: Option<wgpu::TextureView>,
    color_format: Option<wgpu::TextureFormat>,
    depth_view: Option<wgpu::TextureView>,
    depth_format: Option<wgpu::TextureFormat>,
    sample_count: u32,
    width: u32,
    height: u32,
    is_default: bool,
    /// Depth/stencil bit depths for getParameter.
    depth_bits: u32,
    stencil_bits: u32,
}

/// One rectangle of one mip level / array layer, for readback.
struct TexRegion {
    level: u32,
    layer: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl WebGlContext {
    /// Ensure a texture's GPU image exists and matches its shadow.
    fn ensure_texture_gpu(&mut self, id: u64) {
        let Some(texture) = self.textures.get(&id) else {
            return;
        };
        let Some(base) = texture.level0().cloned() else {
            return;
        };
        let levels = mip_levels(base.width, base.height);
        let shape = (base.width, base.height, levels);
        let cube = texture.target == gl::TEXTURE_CUBE_MAP;
        let existing_gpu = if texture.gpu_shape == shape {
            texture.gpu.clone()
        } else {
            None
        };
        if let Some(gpu_texture) = existing_gpu {
            if texture.shadow_dirty {
                self.upload_texture_levels(id, &gpu_texture);
                if let Some(texture) = self.textures.get_mut(&id) {
                    texture.shadow_dirty = false;
                    texture.gpu_content_newer = false;
                }
            }
            return;
        }
        let gpu_texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pluto-webgl-texture"),
            size: wgpu::Extent3d {
                width: base.width,
                height: base.height,
                depth_or_array_layers: if cube { 6 } else { 1 },
            },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        self.upload_texture_levels(id, &gpu_texture);
        if let Some(texture) = self.textures.get_mut(&id) {
            texture.gpu = Some(gpu_texture);
            texture.gpu_shape = shape;
            texture.shadow_dirty = false;
            texture.gpu_content_newer = false;
        }
    }

    fn upload_texture_levels(&self, id: u64, gpu_texture: &wgpu::Texture) {
        let Some(texture) = self.textures.get(&id) else {
            return;
        };
        let faces = if texture.target == gl::TEXTURE_CUBE_MAP {
            6
        } else {
            1
        };
        let Some(base) = texture.level0() else {
            return;
        };
        let max_levels = mip_levels(base.width, base.height) as usize;
        for face in 0..faces {
            for (level, tex_level) in texture.faces[face].iter().enumerate() {
                // A level left over from a previous, larger base
                // image can exceed the GPU texture's mip count or
                // disagree with the expected level size; uploading
                // it is a wgpu validation error. It still counts
                // for completeness (is_complete sees the mismatch),
                // it just never reaches the GPU.
                if level >= max_levels {
                    continue;
                }
                let Some(tex_level) = tex_level else {
                    continue;
                };
                let expected = (
                    (base.width >> level).max(1),
                    (base.height >> level).max(1),
                );
                if (tex_level.width, tex_level.height) != expected {
                    continue;
                }
                self.gpu.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: gpu_texture,
                        mip_level: level as u32,
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: face as u32,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &tex_level.rgba,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(tex_level.width * 4),
                        rows_per_image: Some(tex_level.height),
                    },
                    wgpu::Extent3d {
                        width: tex_level.width,
                        height: tex_level.height,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
    }

    fn black_texture(&mut self, cube: bool) -> wgpu::TextureView {
        let slot = if cube {
            &mut self.black_cube
        } else {
            &mut self.black_2d
        };
        if slot.is_none() {
            let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pluto-webgl-incomplete-texture"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: if cube { 6 } else { 1 },
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            for face in 0..if cube { 6 } else { 1 } {
                self.gpu.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: face,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &[0, 0, 0, 255],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(4),
                        rows_per_image: Some(1),
                    },
                    wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                );
            }
            *slot = Some(texture);
        }
        slot.as_ref()
            .expect("just created")
            .create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(if cube {
                    wgpu::TextureViewDimension::Cube
                } else {
                    wgpu::TextureViewDimension::D2
                }),
                ..Default::default()
            })
    }

    fn sampler_for(&mut self, wrap_s: u32, wrap_t: u32, min_filter: u32, mag_filter: u32) -> wgpu::Sampler {
        let key = (wrap_s, wrap_t, min_filter, mag_filter);
        if let Some(sampler) = self.sampler_cache.get(&key) {
            return sampler.clone();
        }
        let address = |wrap: u32| match wrap {
            gl::REPEAT => wgpu::AddressMode::Repeat,
            gl::MIRRORED_REPEAT => wgpu::AddressMode::MirrorRepeat,
            _ => wgpu::AddressMode::ClampToEdge,
        };
        let (min, mipmap) = match min_filter {
            gl::NEAREST => (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest),
            gl::LINEAR => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest),
            gl::NEAREST_MIPMAP_NEAREST => {
                (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest)
            }
            gl::LINEAR_MIPMAP_NEAREST => {
                (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest)
            }
            gl::NEAREST_MIPMAP_LINEAR => {
                (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Linear)
            }
            _ => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Linear),
        };
        let sampler = self.gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pluto-webgl-sampler"),
            address_mode_u: address(wrap_s),
            address_mode_v: address(wrap_t),
            address_mode_w: address(wrap_s),
            mag_filter: if mag_filter == gl::NEAREST {
                wgpu::FilterMode::Nearest
            } else {
                wgpu::FilterMode::Linear
            },
            min_filter: min,
            mipmap_filter: mipmap,
            ..Default::default()
        });
        self.sampler_cache.insert(key, sampler.clone());
        sampler
    }

    /// Framebuffer completeness + resolved target. `Err(status)`
    /// carries the `checkFramebufferStatus` value.
    fn resolve_target(&mut self) -> Result<Target, u32> {
        let Some(fbo_id) = self.state.framebuffer else {
            // Default framebuffer.
            let color_view = self
                .msaa_tex
                .as_ref()
                .or(self.color_tex.as_ref())
                .map(|t| t.create_view(&Default::default()));
            let resolve_view = if self.msaa_tex.is_some() {
                self.color_tex
                    .as_ref()
                    .map(|t| t.create_view(&Default::default()))
            } else {
                None
            };
            return Ok(Target {
                color_view,
                resolve_view,
                color_format: Some(wgpu::TextureFormat::Rgba8Unorm),
                depth_view: self
                    .depth_tex
                    .as_ref()
                    .map(|t| t.create_view(&Default::default())),
                depth_format: self.depth_format(),
                sample_count: self.sample_count(),
                width: self.width,
                height: self.height,
                is_default: true,
                depth_bits: if self.attrs.depth { 24 } else { 0 },
                stencil_bits: if self.attrs.stencil { 8 } else { 0 },
            });
        };
        let Some(fbo) = self.framebuffers.get(&fbo_id) else {
            return Err(gl::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT);
        };
        let (color, depth, stencil) = (fbo.color, fbo.depth, fbo.stencil);
        if color.is_none() && depth.is_none() && stencil.is_none() {
            return Err(gl::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT);
        }
        let mut dims: Option<(u32, u32)> = None;
        let mut check_dims = |w: u32, h: u32| -> Result<(), u32> {
            match dims {
                None => {
                    dims = Some((w, h));
                    Ok(())
                }
                Some((dw, dh)) if dw == w && dh == h => Ok(()),
                Some(_) => Err(gl::FRAMEBUFFER_INCOMPLETE_DIMENSIONS),
            }
        };
        // Colour attachment.
        let mut color_view = None;
        let mut color_format = None;
        if let Some(attachment) = color {
            let (view, format, w, h) = self.attachment_view(attachment, true)?;
            check_dims(w, h)?;
            color_view = Some(view);
            color_format = Some(format);
        }
        // Depth/stencil attachments share one wgpu attachment.
        let mut depth_view = None;
        let mut depth_format = None;
        let mut depth_bits = 0;
        let mut stencil_bits = 0;
        let depth_attachment = depth.or(stencil);
        if let Some(attachment) = depth_attachment {
            if depth.is_some() && stencil.is_some() && depth != stencil {
                // Separate depth and stencil objects: WebGL allows
                // it, wgpu has one attachment — unsupported shape.
                return Err(gl::FRAMEBUFFER_UNSUPPORTED);
            }
            let (view, format, w, h) = self.attachment_view(attachment, false)?;
            check_dims(w, h)?;
            depth_bits = match format {
                wgpu::TextureFormat::Depth16Unorm => 16,
                wgpu::TextureFormat::Depth24Plus
                | wgpu::TextureFormat::Depth24PlusStencil8 => 24,
                _ => 0,
            };
            stencil_bits = if format == wgpu::TextureFormat::Depth24PlusStencil8 {
                8
            } else {
                0
            };
            depth_view = Some(view);
            depth_format = Some(format);
        }
        let (width, height) = dims.unwrap_or((0, 0));
        Ok(Target {
            color_view,
            resolve_view: None,
            color_format,
            depth_view,
            depth_format,
            sample_count: 1,
            width,
            height,
            is_default: false,
            depth_bits,
            stencil_bits,
        })
    }

    /// View + format + size of one attachment. `color` says which
    /// attachment point it must satisfy.
    fn attachment_view(
        &mut self,
        attachment: Attachment,
        color: bool,
    ) -> Result<(wgpu::TextureView, wgpu::TextureFormat, u32, u32), u32> {
        match attachment {
            Attachment::Texture { id, level, face } => {
                if !color {
                    // Depth textures are not supported (no
                    // WEBGL_depth_texture).
                    return Err(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
                }
                let Some(texture) = self.textures.get(&id) else {
                    return Err(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
                };
                let face_index = if texture.target == gl::TEXTURE_CUBE_MAP {
                    (face - gl::TEXTURE_CUBE_MAP_POSITIVE_X) as usize
                } else {
                    0
                };
                let Some(tex_level) = texture
                    .faces
                    .get(face_index)
                    .and_then(|f| f.get(level as usize))
                    .and_then(|l| l.as_ref())
                    .cloned()
                else {
                    return Err(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
                };
                if tex_level.width == 0 || tex_level.height == 0 {
                    return Err(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
                }
                self.ensure_texture_gpu(id);
                let texture = self.textures.get(&id).expect("exists");
                let gpu_texture = texture
                    .gpu
                    .as_ref()
                    .ok_or(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT)?;
                let view = gpu_texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_mip_level: level,
                    mip_level_count: Some(1),
                    base_array_layer: face_index as u32,
                    array_layer_count: Some(1),
                    ..Default::default()
                });
                Ok((
                    view,
                    wgpu::TextureFormat::Rgba8Unorm,
                    tex_level.width,
                    tex_level.height,
                ))
            }
            Attachment::Renderbuffer { id } => {
                let Some(rb) = self.renderbuffers.get(&id) else {
                    return Err(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
                };
                if rb.width == 0 || rb.height == 0 || rb.internal_format == 0 {
                    return Err(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
                }
                let (format, is_color) = renderbuffer_format(rb.internal_format);
                if is_color != color {
                    return Err(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
                }
                let (width, height) = (rb.width, rb.height);
                self.ensure_renderbuffer_gpu(id);
                let rb = self.renderbuffers.get(&id).expect("exists");
                let gpu_texture = rb
                    .gpu
                    .as_ref()
                    .ok_or(gl::FRAMEBUFFER_INCOMPLETE_ATTACHMENT)?;
                Ok((
                    gpu_texture.create_view(&Default::default()),
                    format,
                    width,
                    height,
                ))
            }
        }
    }

    fn ensure_renderbuffer_gpu(&mut self, id: u64) {
        let Some(rb) = self.renderbuffers.get(&id) else {
            return;
        };
        if rb.gpu.is_some() || rb.width == 0 || rb.height == 0 {
            return;
        }
        let (format, _) = renderbuffer_format(rb.internal_format);
        let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pluto-webgl-renderbuffer"),
            size: wgpu::Extent3d {
                width: rb.width,
                height: rb.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        if let Some(rb) = self.renderbuffers.get_mut(&id) {
            rb.gpu = Some(texture);
        }
    }

    fn check_framebuffer_status(&mut self) -> u32 {
        if self.state.framebuffer.is_none() {
            return gl::FRAMEBUFFER_COMPLETE;
        }
        match self.resolve_target() {
            Ok(_) => gl::FRAMEBUFFER_COMPLETE,
            Err(status) => status,
        }
    }
}

fn renderbuffer_format(internal_format: u32) -> (wgpu::TextureFormat, bool) {
    match internal_format {
        gl::DEPTH_COMPONENT16 => (wgpu::TextureFormat::Depth16Unorm, false),
        gl::STENCIL_INDEX8 | gl::DEPTH_STENCIL => {
            (wgpu::TextureFormat::Depth24PlusStencil8, false)
        }
        _ => (wgpu::TextureFormat::Rgba8Unorm, true),
    }
}

impl WebGlContext {
    /// `clear(mask)` via a fullscreen triangle, so scissor, colour
    /// mask, depth mask, and stencil mask are all honoured (a
    /// render-pass `LoadOp::Clear` would ignore every one).
    fn clear(&mut self, mask: u32) {
        let target = match self.resolve_target() {
            Ok(target) => target,
            Err(_) => {
                self.set_error(gl::INVALID_FRAMEBUFFER_OPERATION);
                return;
            }
        };
        if target.width == 0 || target.height == 0 {
            return;
        }
        let clear_color = mask & 0x4000 != 0 && target.color_view.is_some();
        let clear_depth =
            mask & 0x0100 != 0 && target.depth_view.is_some() && self.state.depth_mask;
        let clear_stencil = mask & 0x0400 != 0 && target.depth_view.is_some();
        if !clear_color && !clear_depth && !clear_stencil {
            return;
        }
        let key = format!(
            "clear:{:?}:{:?}:{}:{}:{}:{}:{:?}:{}",
            target.color_format,
            target.depth_format,
            target.sample_count,
            clear_color,
            clear_depth,
            clear_stencil,
            self.state.color_mask,
            self.state.stencil_front.write_mask
        );
        if !self.clear_pipelines.contains_key(&key) {
            let pipeline =
                self.build_clear_pipeline(&target, clear_color, clear_depth, clear_stencil);
            self.clear_pipelines.insert(key.clone(), pipeline);
        }
        // Uniforms for the clear shader ride in a small buffer,
        // recreated per clear (clears are not the hot path).
        let mut uniform_data = [0f32; 12];
        uniform_data[..4].copy_from_slice(&self.state.clear_color);
        uniform_data[4] = self.state.clear_depth;
        let uniform_buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pluto-webgl-clear-uniforms"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.gpu
            .queue
            .write_buffer(&uniform_buffer, 0, bytemuck::cast_slice(&uniform_data));
        let pipeline = self.clear_pipelines.get(&key).expect("built");
        let bind_group = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pluto-webgl-clear"),
                color_attachments: &[target.color_view.as_ref().map(|view| {
                    wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: target.resolve_view.as_ref(),
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    }
                })],
                depth_stencil_attachment: target.depth_view.as_ref().map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            if self.state.scissor_test {
                set_scissor(&mut pass, &self.state, &target);
            }
            if clear_stencil {
                pass.set_stencil_reference(self.state.clear_stencil as u32);
            }
            pass.draw(0..3, 0..1);
        }
        self.gpu.queue.submit([encoder.finish()]);
        if target.is_default {
            self.dirty = true;
        } else {
            self.mark_fbo_texture_newer();
        }
    }

    fn build_clear_pipeline(
        &self,
        target: &Target,
        clear_color: bool,
        clear_depth: bool,
        clear_stencil: bool,
    ) -> wgpu::RenderPipeline {
        let has_color = target.color_format.is_some();
        let frag = match (has_color, clear_depth) {
            (true, true) => {
                "struct FragOut { @location(0) color: vec4<f32>, @builtin(frag_depth) depth: f32 }\n\
                 @fragment fn fs() -> FragOut { var out: FragOut; out.color = u.color; out.depth = u.depth; return out; }"
            }
            (true, false) => {
                "@fragment fn fs() -> @location(0) vec4<f32> { return u.color; }"
            }
            (false, true) => {
                "struct FragOut { @builtin(frag_depth) depth: f32 }\n\
                 @fragment fn fs() -> FragOut { var out: FragOut; out.depth = u.depth; return out; }"
            }
            (false, false) => "@fragment fn fs() { }",
        };
        let source = format!(
            "struct ClearUniforms {{ color: vec4<f32>, depth: f32, _pad: vec3<f32> }}\n\
             @group(0) @binding(0) var<uniform> u: ClearUniforms;\n\
             @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {{\n\
                 var pos = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));\n\
                 return vec4<f32>(pos[i], 0.0, 1.0);\n\
             }}\n{frag}"
        );
        let module = self
            .gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("pluto-webgl-clear-shader"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let layout = self
            .gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[&self.gpu.device.create_bind_group_layout(
                    &wgpu::BindGroupLayoutDescriptor {
                        label: None,
                        entries: &[wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: None,
                            },
                            count: None,
                        }],
                    },
                )],
                immediate_size: 0,
            });
        let color_mask = if clear_color {
            let mut mask = wgpu::ColorWrites::empty();
            if self.state.color_mask[0] {
                mask |= wgpu::ColorWrites::RED;
            }
            if self.state.color_mask[1] {
                mask |= wgpu::ColorWrites::GREEN;
            }
            if self.state.color_mask[2] {
                mask |= wgpu::ColorWrites::BLUE;
            }
            if self.state.color_mask[3] {
                mask |= wgpu::ColorWrites::ALPHA;
            }
            mask
        } else {
            wgpu::ColorWrites::empty()
        };
        let stencil_op = if clear_stencil {
            wgpu::StencilOperation::Replace
        } else {
            wgpu::StencilOperation::Keep
        };
        let stencil_face = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Always,
            fail_op: stencil_op,
            depth_fail_op: stencil_op,
            pass_op: stencil_op,
        };
        self.gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("pluto-webgl-clear"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    targets: &[target.color_format.map(|format| wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: color_mask,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: target.depth_format.map(|format| wgpu::DepthStencilState {
                    format,
                    depth_write_enabled: clear_depth,
                    depth_compare: wgpu::CompareFunction::Always,
                    stencil: wgpu::StencilState {
                        front: stencil_face,
                        back: stencil_face,
                        read_mask: 0xFFFF_FFFF,
                        write_mask: self.state.stencil_front.write_mask,
                    },
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: target.sample_count,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                multiview_mask: None,
                cache: None,
            })
    }
}

/// GL scissor (bottom-left origin) → wgpu scissor (top-left),
/// clamped to the target.
fn set_scissor(pass: &mut wgpu::RenderPass, state: &GlState, target: &Target) {
    let [x, y, w, h] = state.scissor;
    let x0 = x.max(0) as u32;
    let y_top = target.height as i32 - (y + h);
    let y0 = y_top.max(0) as u32;
    let x1 = (x + w).clamp(0, target.width as i32) as u32;
    let y1 = (target.height as i32 - y).clamp(0, target.height as i32) as u32;
    if x1 > x0 && y1 > y0 {
        pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
    } else {
        pass.set_scissor_rect(0, 0, 0, 0);
    }
}

fn compare_function(func: u32) -> wgpu::CompareFunction {
    match func {
        gl::NEVER => wgpu::CompareFunction::Never,
        gl::LESS => wgpu::CompareFunction::Less,
        gl::EQUAL => wgpu::CompareFunction::Equal,
        gl::LEQUAL => wgpu::CompareFunction::LessEqual,
        gl::GREATER => wgpu::CompareFunction::Greater,
        gl::NOTEQUAL => wgpu::CompareFunction::NotEqual,
        gl::GEQUAL => wgpu::CompareFunction::GreaterEqual,
        _ => wgpu::CompareFunction::Always,
    }
}

fn stencil_operation(op: u32) -> wgpu::StencilOperation {
    match op {
        gl::ZERO => wgpu::StencilOperation::Zero,
        gl::REPLACE => wgpu::StencilOperation::Replace,
        gl::INCR => wgpu::StencilOperation::IncrementClamp,
        gl::DECR => wgpu::StencilOperation::DecrementClamp,
        gl::INVERT => wgpu::StencilOperation::Invert,
        gl::INCR_WRAP => wgpu::StencilOperation::IncrementWrap,
        gl::DECR_WRAP => wgpu::StencilOperation::DecrementWrap,
        _ => wgpu::StencilOperation::Keep,
    }
}

fn blend_factor(factor: u32) -> wgpu::BlendFactor {
    match factor {
        gl::ZERO => wgpu::BlendFactor::Zero,
        gl::ONE => wgpu::BlendFactor::One,
        gl::SRC_COLOR => wgpu::BlendFactor::Src,
        gl::ONE_MINUS_SRC_COLOR => wgpu::BlendFactor::OneMinusSrc,
        gl::SRC_ALPHA => wgpu::BlendFactor::SrcAlpha,
        gl::ONE_MINUS_SRC_ALPHA => wgpu::BlendFactor::OneMinusSrcAlpha,
        gl::DST_ALPHA => wgpu::BlendFactor::DstAlpha,
        gl::ONE_MINUS_DST_ALPHA => wgpu::BlendFactor::OneMinusDstAlpha,
        gl::DST_COLOR => wgpu::BlendFactor::Dst,
        gl::ONE_MINUS_DST_COLOR => wgpu::BlendFactor::OneMinusDst,
        gl::SRC_ALPHA_SATURATE => wgpu::BlendFactor::SrcAlphaSaturated,
        gl::CONSTANT_COLOR => wgpu::BlendFactor::Constant,
        gl::ONE_MINUS_CONSTANT_COLOR => wgpu::BlendFactor::OneMinusConstant,
        gl::CONSTANT_ALPHA => wgpu::BlendFactor::Constant,
        gl::ONE_MINUS_CONSTANT_ALPHA => wgpu::BlendFactor::OneMinusConstant,
        _ => wgpu::BlendFactor::One,
    }
}

fn blend_operation(eq: u32) -> wgpu::BlendOperation {
    match eq {
        gl::FUNC_SUBTRACT => wgpu::BlendOperation::Subtract,
        gl::FUNC_REVERSE_SUBTRACT => wgpu::BlendOperation::ReverseSubtract,
        _ => wgpu::BlendOperation::Add,
    }
}

fn type_size(ty: u32) -> u32 {
    match ty {
        gl::BYTE | gl::UNSIGNED_BYTE => 1,
        gl::SHORT | gl::UNSIGNED_SHORT => 2,
        _ => 4,
    }
}

/// wgpu vertex format for one attribute column.
fn vertex_format(size: u32, ty: u32, normalized: bool) -> Option<wgpu::VertexFormat> {
    use wgpu::VertexFormat::*;
    Some(match (ty, size, normalized) {
        (gl::FLOAT, 1, _) => Float32,
        (gl::FLOAT, 2, _) => Float32x2,
        (gl::FLOAT, 3, _) => Float32x3,
        (gl::FLOAT, 4, _) => Float32x4,
        (gl::BYTE, 2, true) => Snorm8x2,
        (gl::BYTE, 4, true) => Snorm8x4,
        (gl::BYTE, 2, false) => Sint8x2,
        (gl::BYTE, 4, false) => Sint8x4,
        (gl::UNSIGNED_BYTE, 2, true) => Unorm8x2,
        (gl::UNSIGNED_BYTE, 4, true) => Unorm8x4,
        (gl::UNSIGNED_BYTE, 2, false) => Uint8x2,
        (gl::UNSIGNED_BYTE, 4, false) => Uint8x4,
        (gl::SHORT, 2, true) => Snorm16x2,
        (gl::SHORT, 4, true) => Snorm16x4,
        (gl::SHORT, 2, false) => Sint16x2,
        (gl::SHORT, 4, false) => Sint16x4,
        (gl::UNSIGNED_SHORT, 2, true) => Unorm16x2,
        (gl::UNSIGNED_SHORT, 4, true) => Unorm16x4,
        (gl::UNSIGNED_SHORT, 2, false) => Uint16x2,
        (gl::UNSIGNED_SHORT, 4, false) => Uint16x4,
        (gl::INT, 1, _) => Sint32,
        (gl::INT, 2, _) => Sint32x2,
        (gl::INT, 3, _) => Sint32x3,
        (gl::INT, 4, _) => Sint32x4,
        (gl::UNSIGNED_INT, 1, _) => Uint32,
        (gl::UNSIGNED_INT, 2, _) => Uint32x2,
        (gl::UNSIGNED_INT, 3, _) => Uint32x3,
        (gl::UNSIGNED_INT, 4, _) => Uint32x4,
        _ => return None,
    })
}

/// Attribute components the shader type wants per column, and the
/// scalar kind. Matrix columns are vec of rows.
fn attrib_shape(ty: &str) -> (u32, ScalarKind) {
    match ty {
        "float" => (1, ScalarKind::Float),
        "vec2" => (2, ScalarKind::Float),
        "vec3" => (3, ScalarKind::Float),
        "vec4" => (4, ScalarKind::Float),
        "int" => (1, ScalarKind::Int),
        "ivec2" => (2, ScalarKind::Int),
        "ivec3" => (3, ScalarKind::Int),
        "ivec4" => (4, ScalarKind::Int),
        "mat2" => (2, ScalarKind::Float),
        "mat3" => (3, ScalarKind::Float),
        "mat4" => (4, ScalarKind::Float),
        _ => (4, ScalarKind::Float),
    }
}

impl WebGlContext {
    /// One draw call. `indices` is Some for drawElements (already
    /// widened to u32), None for drawArrays with `first`.
    fn draw(&mut self, mode: u32, first: u32, count: u32, indices: Option<Vec<u32>>) {
        let Some(program_id) = self.state.current_program else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        let linked = self
            .programs
            .get(&program_id)
            .map(|p| p.linked && p.data.is_some())
            .unwrap_or(false);
        if !linked {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        let topology = match mode {
            gl::POINTS => wgpu::PrimitiveTopology::PointList,
            gl::LINES => wgpu::PrimitiveTopology::LineList,
            gl::LINE_STRIP | gl::LINE_LOOP => wgpu::PrimitiveTopology::LineStrip,
            gl::TRIANGLES => wgpu::PrimitiveTopology::TriangleList,
            gl::TRIANGLE_STRIP | gl::TRIANGLE_FAN => wgpu::PrimitiveTopology::TriangleStrip,
            _ => {
                self.set_error(gl::INVALID_ENUM);
                return;
            }
        };
        if count == 0 {
            return;
        }
        let target = match self.resolve_target() {
            Ok(target) => target,
            Err(_) => {
                self.set_error(gl::INVALID_FRAMEBUFFER_OPERATION);
                return;
            }
        };
        if target.width == 0 || target.height == 0 {
            return;
        }
        // Vertex count the draw touches (for bounds + constants).
        let vertex_count = match &indices {
            Some(indices) => indices.iter().max().map(|m| m + 1).unwrap_or(0),
            None => first + count,
        };
        // Synthesize indices for fan/loop.
        let draw_indices: Option<Vec<u32>> = match (mode, &indices) {
            (gl::TRIANGLE_FAN, Some(indices)) => {
                if indices.len() < 3 {
                    return;
                }
                let mut out = Vec::new();
                for i in 1..indices.len() - 1 {
                    out.extend_from_slice(&[indices[0], indices[i], indices[i + 1]]);
                }
                Some(out)
            }
            (gl::TRIANGLE_FAN, None) => {
                if count < 3 {
                    return;
                }
                let mut out = Vec::new();
                for i in 1..count - 1 {
                    out.extend_from_slice(&[first, first + i, first + i + 1]);
                }
                Some(out)
            }
            (gl::LINE_LOOP, Some(indices)) => {
                if indices.is_empty() {
                    return;
                }
                let mut out = indices.clone();
                out.push(indices[0]);
                Some(out)
            }
            (gl::LINE_LOOP, None) => {
                if count == 0 {
                    return;
                }
                let mut out: Vec<u32> = (first..first + count).collect();
                out.push(first);
                Some(out)
            }
            (_, Some(indices)) => Some(indices.clone()),
            (_, None) => None,
        };
        let effective_topology = match mode {
            gl::TRIANGLE_FAN => wgpu::PrimitiveTopology::TriangleList,
            _ => topology,
        };

        // Snapshot program data needed while mutating self.
        let (attribs, samplers, block_size) = {
            let program = self.programs.get(&program_id).expect("checked");
            let data = program.data.as_ref().expect("checked");
            (
                data.attribs.clone(),
                data.samplers.clone(),
                data.block_size,
            )
        };

        // Build vertex buffer slots: one per attribute column.
        struct Slot {
            format: wgpu::VertexFormat,
            stride: u64,
            location: u32,
            buffer: wgpu::Buffer,
            offset: u64,
        }
        let mut slots: Vec<Slot> = Vec::new();
        let mut slot_key = String::new();
        for attrib in &attribs {
            let (components, kind) = attrib_shape(&attrib.ty);
            for column in 0..attrib.span {
                let location = attrib.location + column;
                let state = self.state.attribs[location as usize];
                // Format: shader wants `components`; the enabled
                // array may supply fewer (GL fills 0,0,0,1) or a
                // different scalar kind (converted). wgpu formats
                // must match the shader input type family; when
                // the array kind differs, expand on CPU.
                let needs_cpu_expand = !state.enabled
                    || state.buffer.is_none()
                    || state.size != components
                    || (kind == ScalarKind::Float
                        && matches!(state.ty, gl::INT | gl::UNSIGNED_INT))
                    || (kind == ScalarKind::Int && state.ty == gl::FLOAT)
                    || vertex_format(state.size, state.ty, state.normalized).is_none();
                if state.enabled && state.buffer.is_none() {
                    self.set_error(gl::INVALID_OPERATION);
                    return;
                }
                if needs_cpu_expand {
                    // Expand to Float32xN / Sint32xN on CPU from
                    // the shadow (or the constant value).
                    let values = self.expand_attrib(&state, components, kind, vertex_count);
                    let Some(values) = values else {
                        self.set_error(gl::INVALID_OPERATION);
                        return;
                    };
                    let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("pluto-webgl-attrib-expand"),
                        size: (values.len() * 4) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    self.gpu
                        .queue
                        .write_buffer(&buffer, 0, bytemuck::cast_slice(&values));
                    let format = vertex_format(
                        components,
                        if kind == ScalarKind::Int {
                            gl::INT
                        } else {
                            gl::FLOAT
                        },
                        false,
                    )
                    .expect("float/int formats exist");
                    slot_key.push_str(&format!("x{location}:{format:?};"));
                    slots.push(Slot {
                        format,
                        stride: (components * 4) as u64,
                        location,
                        buffer,
                        offset: 0,
                    });
                    continue;
                }
                let buffer_id = state.buffer.expect("enabled with buffer");
                let Some(buffer_obj) = self.buffers.get(&buffer_id) else {
                    self.set_error(gl::INVALID_OPERATION);
                    return;
                };
                let stride = if state.stride == 0 {
                    state.size * type_size(state.ty)
                } else {
                    state.stride
                };
                // Bounds: the last vertex touched must fit.
                if vertex_count > 0 {
                    let needed = state.offset as u64
                        + (vertex_count as u64 - 1) * stride as u64
                        + (state.size * type_size(state.ty)) as u64;
                    if needed > buffer_obj.data.len() as u64 {
                        self.set_error(gl::INVALID_OPERATION);
                        return;
                    }
                }
                let format = vertex_format(state.size, state.ty, state.normalized)
                    .expect("checked above");
                let gpu_buffer = self.ensure_buffer_gpu(buffer_id);
                slot_key.push_str(&format!("b{location}:{format:?}:{stride};"));
                slots.push(Slot {
                    format,
                    stride: stride as u64,
                    location,
                    buffer: gpu_buffer,
                    offset: state.offset as u64,
                });
            }
        }

        // Uniform buffer upload.
        if block_size > 0 {
            let program = self.programs.get_mut(&program_id).expect("checked");
            let data = program.data.as_mut().expect("checked");
            if data.uniform_gpu.is_none() {
                data.uniform_gpu = Some(self.gpu.device.create_buffer(
                    &wgpu::BufferDescriptor {
                        label: Some("pluto-webgl-uniforms"),
                        size: block_size as u64,
                        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    },
                ));
            }
            let gpu_buffer = data.uniform_gpu.as_ref().expect("just made").clone();
            let values = data.uniform_values.clone();
            self.gpu.queue.write_buffer(&gpu_buffer, 0, &values);
        }

        // Texture bind group entries.
        let mut texture_entries: Vec<(u32, wgpu::TextureView, wgpu::Sampler)> = Vec::new();
        for sampler in &samplers {
            let unit = sampler.unit;
            let bound = if (0..32).contains(&unit) {
                let (tex2d, cube) = self.state.texture_units[unit as usize];
                if sampler.cube { cube } else { tex2d }
            } else {
                None
            };
            let (view, gl_sampler) = match bound {
                Some(texture_id)
                    if self
                        .textures
                        .get(&texture_id)
                        .map(|t| t.is_complete())
                        .unwrap_or(false) =>
                {
                    self.ensure_texture_gpu(texture_id);
                    let texture = self.textures.get(&texture_id).expect("exists");
                    let view = texture
                        .gpu
                        .as_ref()
                        .expect("ensured")
                        .create_view(&wgpu::TextureViewDescriptor {
                            dimension: Some(if sampler.cube {
                                wgpu::TextureViewDimension::Cube
                            } else {
                                wgpu::TextureViewDimension::D2
                            }),
                            ..Default::default()
                        });
                    let params = (
                        texture.wrap_s,
                        texture.wrap_t,
                        texture.min_filter,
                        texture.mag_filter,
                    );
                    let gl_sampler = self.sampler_for(params.0, params.1, params.2, params.3);
                    (view, gl_sampler)
                }
                _ => {
                    let view = self.black_texture(sampler.cube);
                    let gl_sampler = self.sampler_for(
                        gl::CLAMP_TO_EDGE,
                        gl::CLAMP_TO_EDGE,
                        gl::NEAREST,
                        gl::NEAREST,
                    );
                    (view, gl_sampler)
                }
            };
            texture_entries.push((sampler.binding, view, gl_sampler));
        }

        // Pipeline (cached per program).
        let state = &self.state;
        let pipeline_key = format!(
            "{effective_topology:?}|{:?}|{:?}|{}|blend:{}:{:?}:{:?}:{:?}:{:?}:{:?}:{:?}|mask:{:?}|depth:{}:{:?}:{}|stencil:{}:{:?}:{:?}:{}|cull:{}:{:?}:{:?}|bias:{}:{}:{}|slots:{slot_key}",
            target.color_format,
            target.depth_format,
            target.sample_count,
            state.blend,
            state.blend_src_rgb,
            state.blend_dst_rgb,
            state.blend_src_alpha,
            state.blend_dst_alpha,
            state.blend_eq_rgb,
            state.blend_eq_alpha,
            state.color_mask,
            state.depth_test,
            state.depth_func,
            state.depth_mask,
            state.stencil_test,
            (state.stencil_front.func, state.stencil_front.fail, state.stencil_front.depth_fail, state.stencil_front.depth_pass, state.stencil_front.value_mask, state.stencil_front.write_mask),
            (state.stencil_back.func, state.stencil_back.fail, state.stencil_back.depth_fail, state.stencil_back.depth_pass, state.stencil_back.value_mask, state.stencil_back.write_mask),
            state.sample_alpha_to_coverage,
            state.cull_face,
            state.cull_mode,
            state.front_face,
            state.polygon_offset_fill,
            state.polygon_offset_factor,
            state.polygon_offset_units,
        );
        let program = self.programs.get_mut(&program_id).expect("checked");
        let data = program.data.as_mut().expect("checked");
        if !data.pipeline_cache.contains_key(&pipeline_key) {
            let slot_attributes: Vec<[wgpu::VertexAttribute; 1]> = slots
                .iter()
                .map(|slot| {
                    [wgpu::VertexAttribute {
                        format: slot.format,
                        offset: 0,
                        shader_location: slot.location,
                    }]
                })
                .collect();
            let vertex_layouts: Vec<wgpu::VertexBufferLayout> = slots
                .iter()
                .zip(slot_attributes.iter())
                .map(|(slot, attributes)| wgpu::VertexBufferLayout {
                    array_stride: slot.stride,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes,
                })
                .collect();
            let pipeline = build_pipeline(
                &self.gpu,
                data,
                &target,
                effective_topology,
                &vertex_layouts,
                state,
            );
            match pipeline {
                Some(pipeline) => {
                    data.pipeline_cache.insert(pipeline_key.clone(), pipeline);
                }
                None => {
                    self.set_error(gl::INVALID_OPERATION);
                    return;
                }
            }
        }
        let program = self.programs.get(&program_id).expect("checked");
        let data = program.data.as_ref().expect("checked");
        let pipeline = data.pipeline_cache.get(&pipeline_key).expect("built");
        let group0_entries: &[wgpu::BindGroupEntry] = if block_size > 0 {
            &[wgpu::BindGroupEntry {
                binding: 0,
                resource: data
                    .uniform_gpu
                    .as_ref()
                    .expect("uploaded")
                    .as_entire_binding(),
            }]
        } else {
            &[]
        };
        let group0 = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &data.group0_layout,
            entries: group0_entries,
        });
        let mut group1_bind_entries: Vec<wgpu::BindGroupEntry> = Vec::new();
        for (binding, view, sampler) in &texture_entries {
            group1_bind_entries.push(wgpu::BindGroupEntry {
                binding: *binding,
                resource: wgpu::BindingResource::TextureView(view),
            });
            group1_bind_entries.push(wgpu::BindGroupEntry {
                binding: binding + 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            });
        }
        let group1 = self.gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &data.group1_layout,
            entries: &group1_bind_entries,
        });

        // Index buffer upload.
        let index_buffer = draw_indices.as_ref().map(|indices| {
            let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pluto-webgl-indices"),
                size: (indices.len() * 4) as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.gpu
                .queue
                .write_buffer(&buffer, 0, bytemuck::cast_slice(indices));
            buffer
        });

        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pluto-webgl-draw"),
                color_attachments: &[target.color_view.as_ref().map(|view| {
                    wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: target.resolve_view.as_ref(),
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    }
                })],
                depth_stencil_attachment: target.depth_view.as_ref().map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group0, &[]);
            pass.set_bind_group(1, &group1, &[]);
            // Viewport: GL bottom-left → wgpu top-left.
            let [vx, vy, vw, vh] = self.state.viewport;
            let viewport_x = vx.max(0) as f32;
            let viewport_y = (target.height as i32 - (vy + vh)).max(0) as f32;
            let viewport_w = (vw.max(0) as f32).min(target.width as f32);
            let viewport_h = (vh.max(0) as f32).min(target.height as f32);
            if viewport_w > 0.0 && viewport_h > 0.0 {
                pass.set_viewport(
                    viewport_x,
                    viewport_y,
                    viewport_w,
                    viewport_h,
                    self.state.depth_range[0],
                    self.state.depth_range[1],
                );
            }
            if self.state.scissor_test {
                set_scissor(&mut pass, &self.state, &target);
            }
            if self.state.blend {
                pass.set_blend_constant(wgpu::Color {
                    r: self.state.blend_color[0] as f64,
                    g: self.state.blend_color[1] as f64,
                    b: self.state.blend_color[2] as f64,
                    a: self.state.blend_color[3] as f64,
                });
            }
            pass.set_stencil_reference(self.state.stencil_front.ref_value as u32);
            for (slot_index, slot) in slots.iter().enumerate() {
                pass.set_vertex_buffer(
                    slot_index as u32,
                    slot.buffer.slice(slot.offset..),
                );
            }
            match (&draw_indices, &index_buffer) {
                (Some(indices), Some(buffer)) => {
                    pass.set_index_buffer(buffer.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..indices.len() as u32, 0, 0..1);
                }
                _ => {
                    pass.draw(first..first + count, 0..1);
                }
            }
        }
        self.gpu.queue.submit([encoder.finish()]);
        if target.is_default {
            self.dirty = true;
        } else {
            self.mark_fbo_texture_newer();
        }
    }

    /// The current FBO's colour texture now holds GPU contents
    /// the CPU shadow does not.
    fn mark_fbo_texture_newer(&mut self) {
        if let Some(Attachment::Texture { id, .. }) = self
            .state
            .framebuffer
            .and_then(|fbo| self.framebuffers.get(&fbo))
            .and_then(|fbo| fbo.color)
            && let Some(texture) = self.textures.get_mut(&id)
        {
            texture.gpu_content_newer = true;
        }
    }

    /// Expand one attribute column to f32/i32 words on CPU:
    /// constant value, size mismatch fill (0,0,0,1), kind
    /// conversion, normalization.
    fn expand_attrib(
        &self,
        state: &AttribState,
        components: u32,
        kind: ScalarKind,
        vertex_count: u32,
    ) -> Option<Vec<u32>> {
        let count = vertex_count.max(1);
        let mut out = Vec::with_capacity((count * components) as usize);
        if !state.enabled || state.buffer.is_none() {
            for _ in 0..count {
                for c in 0..components {
                    let value = state.constant[c as usize];
                    out.push(if kind == ScalarKind::Int {
                        value as i32 as u32
                    } else {
                        value.to_bits()
                    });
                }
            }
            return Some(out);
        }
        let buffer = self.buffers.get(&state.buffer?)?;
        let stride = if state.stride == 0 {
            state.size * type_size(state.ty)
        } else {
            state.stride
        };
        for vertex in 0..count {
            let base = state.offset as usize + vertex as usize * stride as usize;
            for c in 0..components {
                if c >= state.size {
                    let value = if c == 3 { 1.0f32 } else { 0.0 };
                    out.push(if kind == ScalarKind::Int {
                        value as i32 as u32
                    } else {
                        value.to_bits()
                    });
                    continue;
                }
                let offset = base + c as usize * type_size(state.ty) as usize;
                let raw = read_scalar(&buffer.data, offset, state.ty)?;
                let value = if state.normalized && kind == ScalarKind::Float {
                    normalize_scalar(raw, state.ty)
                } else {
                    raw
                };
                out.push(if kind == ScalarKind::Int {
                    value as i32 as u32
                } else {
                    (value as f32).to_bits()
                });
            }
        }
        Some(out)
    }

    fn ensure_buffer_gpu(&mut self, id: u64) -> wgpu::Buffer {
        let needs_upload = {
            let buffer = self.buffers.get(&id).expect("buffer exists");
            buffer.gpu.is_none()
                || buffer
                    .gpu
                    .as_ref()
                    .map(|g| g.size() < buffer.data.len() as u64)
                    .unwrap_or(true)
        };
        if needs_upload {
            let data = self.buffers.get(&id).expect("exists").data.clone();
            let gpu_buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pluto-webgl-buffer"),
                size: (data.len() as u64).max(4),
                usage: wgpu::BufferUsages::VERTEX
                    | wgpu::BufferUsages::INDEX
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            if !data.is_empty() {
                self.gpu.queue.write_buffer(&gpu_buffer, 0, &data);
            }
            if let Some(buffer) = self.buffers.get_mut(&id) {
                buffer.gpu = Some(gpu_buffer);
            }
        }
        self.buffers
            .get(&id)
            .expect("exists")
            .gpu
            .as_ref()
            .expect("uploaded")
            .clone()
    }
}

fn read_scalar(data: &[u8], offset: usize, ty: u32) -> Option<f64> {
    let size = type_size(ty) as usize;
    let bytes = data.get(offset..offset + size)?;
    Some(match ty {
        gl::BYTE => bytes[0] as i8 as f64,
        gl::UNSIGNED_BYTE => bytes[0] as f64,
        gl::SHORT => i16::from_le_bytes([bytes[0], bytes[1]]) as f64,
        gl::UNSIGNED_SHORT => u16::from_le_bytes([bytes[0], bytes[1]]) as f64,
        gl::INT => i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64,
        gl::UNSIGNED_INT => {
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        gl::FLOAT => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64,
        _ => return None,
    })
}

fn normalize_scalar(value: f64, ty: u32) -> f64 {
    match ty {
        gl::BYTE => (value / 127.0).max(-1.0),
        gl::UNSIGNED_BYTE => value / 255.0,
        gl::SHORT => (value / 32767.0).max(-1.0),
        gl::UNSIGNED_SHORT => value / 65535.0,
        gl::INT => (value / 2147483647.0).max(-1.0),
        gl::UNSIGNED_INT => value / 4294967295.0,
        _ => value,
    }
}

fn build_pipeline(
    gpu: &Gpu,
    data: &mut LinkedProgram,
    target: &Target,
    topology: wgpu::PrimitiveTopology,
    vertex_buffers: &[wgpu::VertexBufferLayout],
    state: &GlState,
) -> Option<wgpu::RenderPipeline> {
    let layout = gpu
        .device
        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pluto-webgl-pipeline-layout"),
            bind_group_layouts: &[&data.group0_layout, &data.group1_layout],
            immediate_size: 0,
        });
    // Depth-only target: fragment module without colour output.
    let fs_module = if target.color_format.is_none() {
        if data.fs_module_no_color.is_none() {
            let module = naga_compile(Stage::Fragment, &data.fs_source_no_color).ok()?;
            data.fs_module_no_color = Some(gpu.device.create_shader_module(
                wgpu::ShaderModuleDescriptor {
                    label: Some("pluto-webgl-fragment-no-color"),
                    source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(module)),
                },
            ));
        }
        data.fs_module_no_color.as_ref().expect("built")
    } else {
        &data.fs_module
    };
    let blend = if state.blend {
        Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: blend_factor(state.blend_src_rgb),
                dst_factor: blend_factor(state.blend_dst_rgb),
                operation: blend_operation(state.blend_eq_rgb),
            },
            alpha: wgpu::BlendComponent {
                src_factor: blend_factor(state.blend_src_alpha),
                dst_factor: blend_factor(state.blend_dst_alpha),
                operation: blend_operation(state.blend_eq_alpha),
            },
        })
    } else {
        None
    };
    let mut color_mask = wgpu::ColorWrites::empty();
    if state.color_mask[0] {
        color_mask |= wgpu::ColorWrites::RED;
    }
    if state.color_mask[1] {
        color_mask |= wgpu::ColorWrites::GREEN;
    }
    if state.color_mask[2] {
        color_mask |= wgpu::ColorWrites::BLUE;
    }
    if state.color_mask[3] {
        color_mask |= wgpu::ColorWrites::ALPHA;
    }
    let stencil_face = |face: &StencilFace| {
        if state.stencil_test {
            wgpu::StencilFaceState {
                compare: compare_function(face.func),
                fail_op: stencil_operation(face.fail),
                depth_fail_op: stencil_operation(face.depth_fail),
                pass_op: stencil_operation(face.depth_pass),
            }
        } else {
            wgpu::StencilFaceState {
                compare: wgpu::CompareFunction::Always,
                fail_op: wgpu::StencilOperation::Keep,
                depth_fail_op: wgpu::StencilOperation::Keep,
                pass_op: wgpu::StencilOperation::Keep,
            }
        }
    };
    let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let pipeline = gpu
        .device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pluto-webgl-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &data.vs_module,
                entry_point: Some("main"),
                buffers: vertex_buffers,
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: fs_module,
                entry_point: Some("main"),
                targets: &[target.color_format.map(|format| wgpu::ColorTargetState {
                    format,
                    blend,
                    write_mask: color_mask,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology,
                strip_index_format: None,
                front_face: if state.front_face == gl::CW {
                    wgpu::FrontFace::Cw
                } else {
                    wgpu::FrontFace::Ccw
                },
                cull_mode: if state.cull_face {
                    Some(match state.cull_mode {
                        gl::FRONT => wgpu::Face::Front,
                        _ => wgpu::Face::Back,
                    })
                } else {
                    None
                },
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: target.depth_format.map(|format| wgpu::DepthStencilState {
                format,
                depth_write_enabled: state.depth_test && state.depth_mask,
                depth_compare: if state.depth_test {
                    compare_function(state.depth_func)
                } else {
                    wgpu::CompareFunction::Always
                },
                stencil: wgpu::StencilState {
                    front: stencil_face(&state.stencil_front),
                    back: stencil_face(&state.stencil_back),
                    read_mask: if state.stencil_test {
                        state.stencil_front.value_mask
                    } else {
                        0xFFFF_FFFF
                    },
                    write_mask: if state.stencil_test {
                        state.stencil_front.write_mask
                    } else {
                        0
                    },
                },
                bias: wgpu::DepthBiasState {
                    constant: if state.polygon_offset_fill {
                        state.polygon_offset_units as i32
                    } else {
                        0
                    },
                    slope_scale: if state.polygon_offset_fill {
                        state.polygon_offset_factor
                    } else {
                        0.0
                    },
                    clamp: 0.0,
                },
            }),
            multisample: wgpu::MultisampleState {
                count: target.sample_count,
                mask: !0,
                alpha_to_coverage_enabled: state.sample_alpha_to_coverage,
            },
            multiview_mask: None,
            cache: None,
        });
    if let Some(error) = block_on(scope.pop()) {
        eprintln!("[pluto] webgl pipeline creation failed: {error}");
        return None;
    }
    Some(pipeline)
}

// ------------------------------------------------------------------
// Call dispatch (the JS shim's one native entry point)
// ------------------------------------------------------------------

impl WebGlContext {
    /// Execute one WebGL operation by name. Argument conventions
    /// are documented in `bindings/webgl.js`, the only caller.
    pub fn call(&mut self, op: &str, args: &[GlArg]) -> GlRet {
        if self.lost
            && !matches!(
                op,
                "isContextLost"
                    | "restoreContext"
                    | "getError"
                    | "getContextAttributes"
                    | "drawingBufferSize"
            )
        {
            return GlRet::Null;
        }
        match op {
            "getContextAttributes" => GlRet::Obj(vec![
                ("alpha".into(), GlRet::Bool(self.attrs.alpha)),
                ("depth".into(), GlRet::Bool(self.attrs.depth)),
                ("stencil".into(), GlRet::Bool(self.attrs.stencil)),
                ("antialias".into(), GlRet::Bool(self.antialias)),
                (
                    "premultipliedAlpha".into(),
                    GlRet::Bool(self.attrs.premultiplied_alpha),
                ),
                // The drawing buffer is never auto-cleared.
                ("preserveDrawingBuffer".into(), GlRet::Bool(true)),
                (
                    "powerPreference".into(),
                    GlRet::Str(self.attrs.power_preference.clone()),
                ),
                ("failIfMajorPerformanceCaveat".into(), GlRet::Bool(false)),
                ("desynchronized".into(), GlRet::Bool(false)),
            ]),
            "drawingBufferSize" => {
                GlRet::Ints(vec![self.width as i64, self.height as i64])
            }
            "isContextLost" => GlRet::Bool(self.lost),
            "loseContext" => {
                self.lost = true;
                GlRet::Null
            }
            "restoreContext" => {
                if self.lost {
                    self.lost = false;
                    // All objects are invalidated; state resets.
                    self.buffers.clear();
                    self.textures.clear();
                    self.shaders.clear();
                    self.programs.clear();
                    self.framebuffers.clear();
                    self.renderbuffers.clear();
                    self.errors.clear();
                    let (w, h) = (self.width, self.height);
                    self.allocate_drawing_buffer(w, h);
                }
                GlRet::Null
            }
            "getSupportedExtensions" => GlRet::Strs(vec![
                "OES_standard_derivatives".into(),
                "OES_element_index_uint".into(),
                "WEBGL_lose_context".into(),
                "WEBGL_debug_renderer_info".into(),
            ]),
            "getExtension" => {
                let name = arg(args, 0).str().to_string();
                let supported = matches!(
                    name.as_str(),
                    "OES_standard_derivatives"
                        | "OES_element_index_uint"
                        | "WEBGL_lose_context"
                        | "WEBGL_debug_renderer_info"
                );
                if supported {
                    self.extensions_enabled.insert(name);
                }
                GlRet::Bool(supported)
            }
            "getError" => {
                if self.lost {
                    // Reported once, then NO_ERROR (the shim also
                    // guards calls while lost).
                    if self.errors.contains(&gl::CONTEXT_LOST_WEBGL) {
                        self.errors.retain(|e| *e != gl::CONTEXT_LOST_WEBGL);
                        return GlRet::Num(gl::CONTEXT_LOST_WEBGL as f64);
                    }
                    return GlRet::Num(0.0);
                }
                GlRet::Num(self.errors.pop_front().unwrap_or(0) as f64)
            }
            "getParameter" => self.get_parameter(arg(args, 0).uint()),
            "isEnabled" => GlRet::Bool(self.is_enabled(arg(args, 0).uint())),
            "enable" => {
                self.set_enabled(arg(args, 0).uint(), true);
                GlRet::Null
            }
            "disable" => {
                self.set_enabled(arg(args, 0).uint(), false);
                GlRet::Null
            }
            "viewport" => {
                let (x, y, w, h) = (
                    arg(args, 0).int() as i32,
                    arg(args, 1).int() as i32,
                    arg(args, 2).int() as i32,
                    arg(args, 3).int() as i32,
                );
                if w < 0 || h < 0 {
                    self.set_error(gl::INVALID_VALUE);
                } else {
                    self.state.viewport = [x, y, w, h];
                }
                GlRet::Null
            }
            "scissor" => {
                let (x, y, w, h) = (
                    arg(args, 0).int() as i32,
                    arg(args, 1).int() as i32,
                    arg(args, 2).int() as i32,
                    arg(args, 3).int() as i32,
                );
                if w < 0 || h < 0 {
                    self.set_error(gl::INVALID_VALUE);
                } else {
                    self.state.scissor = [x, y, w, h];
                }
                GlRet::Null
            }
            "clearColor" => {
                self.state.clear_color = [
                    arg(args, 0).num() as f32,
                    arg(args, 1).num() as f32,
                    arg(args, 2).num() as f32,
                    arg(args, 3).num() as f32,
                ];
                GlRet::Null
            }
            "clearDepth" => {
                self.state.clear_depth = arg(args, 0).num().clamp(0.0, 1.0) as f32;
                GlRet::Null
            }
            "clearStencil" => {
                self.state.clear_stencil = arg(args, 0).int() as i32;
                GlRet::Null
            }
            "clear" => {
                let mask = arg(args, 0).uint();
                if mask & !0x4700 != 0 {
                    self.set_error(gl::INVALID_VALUE);
                } else {
                    self.clear(mask);
                }
                GlRet::Null
            }
            "colorMask" => {
                self.state.color_mask = [
                    arg(args, 0).bool(),
                    arg(args, 1).bool(),
                    arg(args, 2).bool(),
                    arg(args, 3).bool(),
                ];
                GlRet::Null
            }
            "depthMask" => {
                self.state.depth_mask = arg(args, 0).bool();
                GlRet::Null
            }
            "depthFunc" => {
                let func = arg(args, 0).uint();
                if is_compare_func(func) {
                    self.state.depth_func = func;
                } else {
                    self.set_error(gl::INVALID_ENUM);
                }
                GlRet::Null
            }
            "depthRange" => {
                let (near, far) = (arg(args, 0).num(), arg(args, 1).num());
                if !(0.0..=1.0).contains(&near) || !(0.0..=1.0).contains(&far) {
                    self.set_error(gl::INVALID_VALUE);
                } else {
                    self.state.depth_range = [near as f32, far as f32];
                }
                GlRet::Null
            }
            "blendFunc" => {
                self.state.blend_src_rgb = arg(args, 0).uint();
                self.state.blend_dst_rgb = arg(args, 1).uint();
                self.state.blend_src_alpha = self.state.blend_src_rgb;
                self.state.blend_dst_alpha = self.state.blend_dst_rgb;
                GlRet::Null
            }
            "blendFuncSeparate" => {
                self.state.blend_src_rgb = arg(args, 0).uint();
                self.state.blend_dst_rgb = arg(args, 1).uint();
                self.state.blend_src_alpha = arg(args, 2).uint();
                self.state.blend_dst_alpha = arg(args, 3).uint();
                GlRet::Null
            }
            "blendEquation" => {
                self.state.blend_eq_rgb = arg(args, 0).uint();
                self.state.blend_eq_alpha = self.state.blend_eq_rgb;
                GlRet::Null
            }
            "blendEquationSeparate" => {
                self.state.blend_eq_rgb = arg(args, 0).uint();
                self.state.blend_eq_alpha = arg(args, 1).uint();
                GlRet::Null
            }
            "blendColor" => {
                self.state.blend_color = [
                    arg(args, 0).num() as f32,
                    arg(args, 1).num() as f32,
                    arg(args, 2).num() as f32,
                    arg(args, 3).num() as f32,
                ];
                GlRet::Null
            }
            "cullFace" => {
                let mode = arg(args, 0).uint();
                if matches!(mode, gl::FRONT | gl::BACK | gl::FRONT_AND_BACK) {
                    self.state.cull_mode = mode;
                } else {
                    self.set_error(gl::INVALID_ENUM);
                }
                GlRet::Null
            }
            "frontFace" => {
                let mode = arg(args, 0).uint();
                if matches!(mode, gl::CW | gl::CCW) {
                    self.state.front_face = mode;
                } else {
                    self.set_error(gl::INVALID_ENUM);
                }
                GlRet::Null
            }
            "stencilFunc" => {
                self.set_stencil_func(
                    gl::FRONT_AND_BACK,
                    arg(args, 0).uint(),
                    arg(args, 1).int() as i32,
                    arg(args, 2).uint(),
                );
                GlRet::Null
            }
            "stencilFuncSeparate" => {
                self.set_stencil_func(
                    arg(args, 0).uint(),
                    arg(args, 1).uint(),
                    arg(args, 2).int() as i32,
                    arg(args, 3).uint(),
                );
                GlRet::Null
            }
            "stencilOp" => {
                self.set_stencil_op(
                    gl::FRONT_AND_BACK,
                    arg(args, 0).uint(),
                    arg(args, 1).uint(),
                    arg(args, 2).uint(),
                );
                GlRet::Null
            }
            "stencilOpSeparate" => {
                self.set_stencil_op(
                    arg(args, 0).uint(),
                    arg(args, 1).uint(),
                    arg(args, 2).uint(),
                    arg(args, 3).uint(),
                );
                GlRet::Null
            }
            "stencilMask" => {
                self.set_stencil_mask(gl::FRONT_AND_BACK, arg(args, 0).uint());
                GlRet::Null
            }
            "stencilMaskSeparate" => {
                self.set_stencil_mask(arg(args, 0).uint(), arg(args, 1).uint());
                GlRet::Null
            }
            "polygonOffset" => {
                self.state.polygon_offset_factor = arg(args, 0).num() as f32;
                self.state.polygon_offset_units = arg(args, 1).num() as f32;
                GlRet::Null
            }
            "lineWidth" => {
                let width = arg(args, 0).num();
                if width <= 0.0 {
                    self.set_error(gl::INVALID_VALUE);
                } else {
                    // wgpu lines are 1px; the state reads back what
                    // was set, ALIASED_LINE_WIDTH_RANGE says [1,1].
                    self.state.line_width = width as f32;
                }
                GlRet::Null
            }
            "hint" => {
                if arg(args, 0).uint() == gl::GENERATE_MIPMAP_HINT {
                    self.state.generate_mipmap_hint = arg(args, 1).uint();
                } else {
                    self.set_error(gl::INVALID_ENUM);
                }
                GlRet::Null
            }
            "pixelStorei" => {
                self.pixel_store(arg(args, 0).uint(), &arg(args, 1));
                GlRet::Null
            }
            "flush" => GlRet::Null,
            "finish" => {
                let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
                GlRet::Null
            }
            // --- buffers ---
            "createBuffer" => {
                let id = self.alloc_id();
                self.buffers.insert(
                    id,
                    BufferObj {
                        data: Vec::new(),
                        usage: gl::STATIC_DRAW,
                        gpu: None,
                        deleted: false,
                    },
                );
                GlRet::Num(id as f64)
            }
            "deleteBuffer" => {
                if let Some(id) = arg(args, 0).id() {
                    if self.state.array_buffer == Some(id) {
                        self.state.array_buffer = None;
                    }
                    if self.state.element_array_buffer == Some(id) {
                        self.state.element_array_buffer = None;
                    }
                    for attrib in &mut self.state.attribs {
                        if attrib.buffer == Some(id) {
                            attrib.buffer = None;
                            attrib.enabled = false;
                        }
                    }
                    if let Some(buffer) = self.buffers.get_mut(&id) {
                        buffer.deleted = true;
                    }
                    self.buffers.remove(&id);
                }
                GlRet::Null
            }
            "isBuffer" => GlRet::Bool(
                arg(args, 0)
                    .id()
                    .map(|id| self.buffers.contains_key(&id))
                    .unwrap_or(false),
            ),
            "bindBuffer" => {
                let target = arg(args, 0).uint();
                let id = arg(args, 1).id();
                if let Some(id) = id
                    && !self.buffers.contains_key(&id)
                {
                    self.set_error(gl::INVALID_OPERATION);
                    return GlRet::Null;
                }
                match target {
                    gl::ARRAY_BUFFER => self.state.array_buffer = id,
                    gl::ELEMENT_ARRAY_BUFFER => self.state.element_array_buffer = id,
                    _ => self.set_error(gl::INVALID_ENUM),
                }
                GlRet::Null
            }
            "bufferData" => {
                self.buffer_data(args);
                GlRet::Null
            }
            "bufferSubData" => {
                self.buffer_sub_data(args);
                GlRet::Null
            }
            "getBufferParameter" => {
                let target = arg(args, 0).uint();
                let pname = arg(args, 1).uint();
                let bound = match target {
                    gl::ARRAY_BUFFER => self.state.array_buffer,
                    gl::ELEMENT_ARRAY_BUFFER => self.state.element_array_buffer,
                    _ => {
                        self.set_error(gl::INVALID_ENUM);
                        return GlRet::Null;
                    }
                };
                match bound.and_then(|id| self.buffers.get(&id)) {
                    Some(buffer) => match pname {
                        gl::BUFFER_SIZE => GlRet::Num(buffer.data.len() as f64),
                        gl::BUFFER_USAGE => GlRet::Num(buffer.usage as f64),
                        _ => {
                            self.set_error(gl::INVALID_ENUM);
                            GlRet::Null
                        }
                    },
                    None => {
                        self.set_error(gl::INVALID_OPERATION);
                        GlRet::Null
                    }
                }
            }
            // --- vertex attribs ---
            "vertexAttribPointer" => {
                let index = arg(args, 0).uint();
                let size = arg(args, 1).uint();
                let ty = arg(args, 2).uint();
                let normalized = arg(args, 3).bool();
                let stride = arg(args, 4).uint();
                let offset = arg(args, 5).uint();
                if index >= 16 || !(1..=4).contains(&size)
                    || !matches!(
                        ty,
                        gl::BYTE
                            | gl::UNSIGNED_BYTE
                            | gl::SHORT
                            | gl::UNSIGNED_SHORT
                            | gl::INT
                            | gl::UNSIGNED_INT
                            | gl::FLOAT
                    )
                {
                    self.set_error(gl::INVALID_VALUE);
                } else if self.state.array_buffer.is_none() {
                    self.set_error(gl::INVALID_OPERATION);
                } else {
                    let attrib = &mut self.state.attribs[index as usize];
                    attrib.buffer = self.state.array_buffer;
                    attrib.size = size;
                    attrib.ty = ty;
                    attrib.normalized = normalized;
                    attrib.stride = stride;
                    attrib.offset = offset;
                }
                GlRet::Null
            }
            "enableVertexAttribArray" | "disableVertexAttribArray" => {
                let index = arg(args, 0).uint();
                if index >= 16 {
                    self.set_error(gl::INVALID_VALUE);
                } else {
                    self.state.attribs[index as usize].enabled =
                        op == "enableVertexAttribArray";
                }
                GlRet::Null
            }
            "vertexAttrib" => {
                // (index, Nums) — vertexAttrib{1,2,3,4}f{v}
                let index = arg(args, 0).uint();
                if index >= 16 {
                    self.set_error(gl::INVALID_VALUE);
                } else if let GlArg::Nums(values) = arg(args, 1) {
                    let constant = &mut self.state.attribs[index as usize].constant;
                    *constant = [0.0, 0.0, 0.0, 1.0];
                    for (i, value) in values.iter().take(4).enumerate() {
                        constant[i] = *value as f32;
                    }
                }
                GlRet::Null
            }
            "getVertexAttrib" => self.get_vertex_attrib(arg(args, 0).uint(), arg(args, 1).uint()),
            "getVertexAttribOffset" => {
                let index = arg(args, 0).uint();
                if index >= 16 {
                    self.set_error(gl::INVALID_VALUE);
                    GlRet::Num(0.0)
                } else {
                    GlRet::Num(self.state.attribs[index as usize].offset as f64)
                }
            }
            // --- shaders / programs ---
            "createShader" => {
                let ty = arg(args, 0).uint();
                let stage = match ty {
                    gl::VERTEX_SHADER => Stage::Vertex,
                    gl::FRAGMENT_SHADER => Stage::Fragment,
                    _ => {
                        self.set_error(gl::INVALID_ENUM);
                        return GlRet::Null;
                    }
                };
                let id = self.alloc_id();
                self.shaders.insert(
                    id,
                    ShaderObj {
                        stage,
                        source: String::new(),
                        parsed: None,
                        compiled: false,
                        log: String::new(),
                        deleted: false,
                    },
                );
                GlRet::Num(id as f64)
            }
            "shaderSource" => {
                if let Some(id) = arg(args, 0).id()
                    && let Some(shader) = self.shaders.get_mut(&id)
                {
                    shader.source = arg(args, 1).str().to_string();
                    shader.compiled = false;
                    shader.parsed = None;
                } else {
                    self.set_error(gl::INVALID_VALUE);
                }
                GlRet::Null
            }
            "compileShader" => {
                if let Some(id) = arg(args, 0).id() {
                    self.compile_shader(id);
                } else {
                    self.set_error(gl::INVALID_VALUE);
                }
                GlRet::Null
            }
            "getShaderParameter" => {
                let pname = arg(args, 1).uint();
                match arg(args, 0).id().and_then(|id| self.shaders.get(&id)) {
                    Some(shader) => match pname {
                        gl::SHADER_TYPE => GlRet::Num(match shader.stage {
                            Stage::Vertex => gl::VERTEX_SHADER,
                            Stage::Fragment => gl::FRAGMENT_SHADER,
                        } as f64),
                        gl::COMPILE_STATUS => GlRet::Bool(shader.compiled),
                        gl::DELETE_STATUS => GlRet::Bool(shader.deleted),
                        _ => {
                            self.set_error(gl::INVALID_ENUM);
                            GlRet::Null
                        }
                    },
                    None => {
                        self.set_error(gl::INVALID_VALUE);
                        GlRet::Null
                    }
                }
            }
            "getShaderInfoLog" => GlRet::Str(
                arg(args, 0)
                    .id()
                    .and_then(|id| self.shaders.get(&id))
                    .map(|s| s.log.clone())
                    .unwrap_or_default(),
            ),
            "getShaderSource" => GlRet::Str(
                arg(args, 0)
                    .id()
                    .and_then(|id| self.shaders.get(&id))
                    .map(|s| s.source.clone())
                    .unwrap_or_default(),
            ),
            "deleteShader" => {
                if let Some(id) = arg(args, 0).id() {
                    let attached = self
                        .programs
                        .values()
                        .any(|p| p.vertex == Some(id) || p.fragment == Some(id));
                    if attached {
                        if let Some(shader) = self.shaders.get_mut(&id) {
                            shader.deleted = true;
                        }
                    } else {
                        self.shaders.remove(&id);
                    }
                }
                GlRet::Null
            }
            "isShader" => GlRet::Bool(
                arg(args, 0)
                    .id()
                    .and_then(|id| self.shaders.get(&id))
                    .map(|shader| !shader.deleted)
                    .unwrap_or(false),
            ),
            "getShaderPrecisionFormat" => {
                let precision = arg(args, 1).uint();
                let (range, bits) = match precision {
                    gl::LOW_FLOAT | gl::MEDIUM_FLOAT | gl::HIGH_FLOAT => (127, 23),
                    gl::LOW_INT | gl::MEDIUM_INT | gl::HIGH_INT => (31, 0),
                    _ => {
                        self.set_error(gl::INVALID_ENUM);
                        return GlRet::Null;
                    }
                };
                GlRet::Obj(vec![
                    ("rangeMin".into(), GlRet::Num(range as f64)),
                    ("rangeMax".into(), GlRet::Num(range as f64)),
                    ("precision".into(), GlRet::Num(bits as f64)),
                ])
            }
            "createProgram" => {
                let id = self.alloc_id();
                self.programs.insert(
                    id,
                    ProgramObj {
                        vertex: None,
                        fragment: None,
                        linked: false,
                        log: String::new(),
                        deleted: false,
                        bind_attrib: HashMap::new(),
                        data: None,
                    },
                );
                GlRet::Num(id as f64)
            }
            "deleteProgram" => {
                if let Some(id) = arg(args, 0).id() {
                    if self.state.current_program == Some(id) {
                        if let Some(program) = self.programs.get_mut(&id) {
                            program.deleted = true;
                        }
                    } else {
                        self.programs.remove(&id);
                    }
                }
                GlRet::Null
            }
            "isProgram" => GlRet::Bool(
                arg(args, 0)
                    .id()
                    .and_then(|id| self.programs.get(&id))
                    .map(|program| !program.deleted)
                    .unwrap_or(false),
            ),
            "attachShader" | "detachShader" => {
                let (Some(program_id), Some(shader_id)) =
                    (arg(args, 0).id(), arg(args, 1).id())
                else {
                    self.set_error(gl::INVALID_VALUE);
                    return GlRet::Null;
                };
                let Some(stage) = self.shaders.get(&shader_id).map(|s| s.stage) else {
                    self.set_error(gl::INVALID_VALUE);
                    return GlRet::Null;
                };
                let Some(program) = self.programs.get_mut(&program_id) else {
                    self.set_error(gl::INVALID_VALUE);
                    return GlRet::Null;
                };
                let slot = match stage {
                    Stage::Vertex => &mut program.vertex,
                    Stage::Fragment => &mut program.fragment,
                };
                if op == "attachShader" {
                    if slot.is_some() {
                        self.set_error(gl::INVALID_OPERATION);
                    } else {
                        *slot = Some(shader_id);
                    }
                } else if *slot == Some(shader_id) {
                    *slot = None;
                } else {
                    self.set_error(gl::INVALID_OPERATION);
                }
                GlRet::Null
            }
            "linkProgram" => {
                if let Some(id) = arg(args, 0).id() {
                    self.link_program(id);
                } else {
                    self.set_error(gl::INVALID_VALUE);
                }
                GlRet::Null
            }
            "useProgram" => {
                let id = arg(args, 0).id();
                match id {
                    None => {
                        let old = self.state.current_program.take();
                        self.reap_deleted_program(old);
                    }
                    Some(id) => {
                        let ok = self
                            .programs
                            .get(&id)
                            .map(|p| p.linked)
                            .unwrap_or(false);
                        if ok {
                            let old = self.state.current_program.replace(id);
                            if old != Some(id) {
                                self.reap_deleted_program(old);
                            }
                        } else {
                            self.set_error(gl::INVALID_OPERATION);
                        }
                    }
                }
                GlRet::Null
            }
            "getProgramParameter" => {
                let pname = arg(args, 1).uint();
                match arg(args, 0).id().and_then(|id| self.programs.get(&id)) {
                    Some(program) => match pname {
                        gl::LINK_STATUS => GlRet::Bool(program.linked),
                        gl::DELETE_STATUS => GlRet::Bool(program.deleted),
                        gl::VALIDATE_STATUS => GlRet::Bool(program.linked),
                        gl::ATTACHED_SHADERS => GlRet::Num(
                            (program.vertex.is_some() as u32
                                + program.fragment.is_some() as u32) as f64,
                        ),
                        gl::ACTIVE_ATTRIBUTES => GlRet::Num(
                            program
                                .data
                                .as_ref()
                                .map(|d| d.attribs.len())
                                .unwrap_or(0) as f64,
                        ),
                        gl::ACTIVE_UNIFORMS => GlRet::Num(
                            program
                                .data
                                .as_ref()
                                .map(|d| d.active_uniforms.len())
                                .unwrap_or(0) as f64,
                        ),
                        _ => {
                            self.set_error(gl::INVALID_ENUM);
                            GlRet::Null
                        }
                    },
                    None => {
                        self.set_error(gl::INVALID_VALUE);
                        GlRet::Null
                    }
                }
            }
            "getProgramInfoLog" => GlRet::Str(
                arg(args, 0)
                    .id()
                    .and_then(|id| self.programs.get(&id))
                    .map(|p| p.log.clone())
                    .unwrap_or_default(),
            ),
            "validateProgram" => GlRet::Null,
            "getAttachedShaders" => {
                match arg(args, 0).id().and_then(|id| self.programs.get(&id)) {
                    Some(program) => GlRet::Ints(
                        [program.vertex, program.fragment]
                            .into_iter()
                            .flatten()
                            .map(|id| id as i64)
                            .collect(),
                    ),
                    None => {
                        self.set_error(gl::INVALID_VALUE);
                        GlRet::Null
                    }
                }
            }
            "bindAttribLocation" => {
                let (Some(program_id), index, name) = (
                    arg(args, 0).id(),
                    arg(args, 1).uint(),
                    arg(args, 2).str().to_string(),
                ) else {
                    self.set_error(gl::INVALID_VALUE);
                    return GlRet::Null;
                };
                if index >= 16 || name.starts_with("gl_") {
                    self.set_error(gl::INVALID_VALUE);
                } else if let Some(program) = self.programs.get_mut(&program_id) {
                    program.bind_attrib.insert(name, index);
                } else {
                    self.set_error(gl::INVALID_VALUE);
                }
                GlRet::Null
            }
            "getAttribLocation" => {
                let name = arg(args, 1).str().to_string();
                let location = arg(args, 0)
                    .id()
                    .and_then(|id| self.programs.get(&id))
                    .and_then(|p| p.data.as_ref())
                    .and_then(|d| d.attribs.iter().find(|a| a.name == name))
                    .map(|a| a.location as f64)
                    .unwrap_or(-1.0);
                GlRet::Num(location)
            }
            "getUniformLocation" => {
                let name = arg(args, 1).str().to_string();
                let leaf = arg(args, 0)
                    .id()
                    .and_then(|id| self.programs.get(&id))
                    .and_then(|p| p.data.as_ref())
                    .and_then(|d| {
                        d.leaves.iter().position(|leaf| {
                            leaf.path == name
                                || leaf.path == format!("{name}[0]")
                        })
                    });
                match leaf {
                    Some(index) => GlRet::Num(index as f64),
                    None => GlRet::Null,
                }
            }
            "getActiveAttrib" => {
                let index = arg(args, 1).uint() as usize;
                match arg(args, 0)
                    .id()
                    .and_then(|id| self.programs.get(&id))
                    .and_then(|p| p.data.as_ref())
                    .and_then(|d| d.attribs.get(index))
                {
                    Some(attrib) => GlRet::Obj(vec![
                        ("name".into(), GlRet::Str(attrib.name.clone())),
                        ("size".into(), GlRet::Num(1.0)),
                        (
                            "type".into(),
                            GlRet::Num(
                                type_tree(&attrib.ty, &[])
                                    .map(|t| gl_type_of(&t))
                                    .unwrap_or(gl::FLOAT) as f64,
                            ),
                        ),
                    ]),
                    None => {
                        self.set_error(gl::INVALID_VALUE);
                        GlRet::Null
                    }
                }
            }
            "getActiveUniform" => {
                let index = arg(args, 1).uint() as usize;
                match arg(args, 0)
                    .id()
                    .and_then(|id| self.programs.get(&id))
                    .and_then(|p| p.data.as_ref())
                    .and_then(|d| d.active_uniforms.get(index))
                {
                    Some(uniform) => GlRet::Obj(vec![
                        ("name".into(), GlRet::Str(uniform.name.clone())),
                        ("size".into(), GlRet::Num(uniform.size as f64)),
                        ("type".into(), GlRet::Num(uniform.gl_type as f64)),
                    ]),
                    None => {
                        self.set_error(gl::INVALID_VALUE);
                        GlRet::Null
                    }
                }
            }
            "uniform" => {
                self.set_uniform(args);
                GlRet::Null
            }
            "getUniform" => self.get_uniform(args),
            // --- textures ---
            "createTexture" => {
                let id = self.alloc_id();
                self.textures.insert(id, TextureObj::new());
                GlRet::Num(id as f64)
            }
            "deleteTexture" => {
                if let Some(id) = arg(args, 0).id() {
                    for unit in &mut self.state.texture_units {
                        if unit.0 == Some(id) {
                            unit.0 = None;
                        }
                        if unit.1 == Some(id) {
                            unit.1 = None;
                        }
                    }
                    for fbo in self.framebuffers.values_mut() {
                        for attachment in [&mut fbo.color, &mut fbo.depth, &mut fbo.stencil] {
                            if matches!(attachment, Some(Attachment::Texture { id: a, .. }) if *a == id)
                            {
                                *attachment = None;
                            }
                        }
                    }
                    self.textures.remove(&id);
                }
                GlRet::Null
            }
            "isTexture" => GlRet::Bool(
                arg(args, 0)
                    .id()
                    .map(|id| self.textures.contains_key(&id))
                    .unwrap_or(false),
            ),
            "activeTexture" => {
                let unit = arg(args, 0).uint();
                if (gl::TEXTURE0..gl::TEXTURE0 + 32).contains(&unit) {
                    self.state.active_texture = unit - gl::TEXTURE0;
                } else {
                    self.set_error(gl::INVALID_ENUM);
                }
                GlRet::Null
            }
            "bindTexture" => {
                let target = arg(args, 0).uint();
                let id = arg(args, 1).id();
                if !matches!(target, gl::TEXTURE_2D | gl::TEXTURE_CUBE_MAP) {
                    self.set_error(gl::INVALID_ENUM);
                    return GlRet::Null;
                }
                if let Some(id) = id {
                    match self.textures.get_mut(&id) {
                        Some(texture) => {
                            if texture.target == 0 {
                                texture.target = target;
                            } else if texture.target != target {
                                self.set_error(gl::INVALID_OPERATION);
                                return GlRet::Null;
                            }
                        }
                        None => {
                            self.set_error(gl::INVALID_OPERATION);
                            return GlRet::Null;
                        }
                    }
                }
                let unit = &mut self.state.texture_units[self.state.active_texture as usize];
                if target == gl::TEXTURE_2D {
                    unit.0 = id;
                } else {
                    unit.1 = id;
                }
                GlRet::Null
            }
            "texParameteri" | "texParameterf" => {
                self.tex_parameter(args);
                GlRet::Null
            }
            "getTexParameter" => self.get_tex_parameter(args),
            "texImage2D" => {
                self.tex_image(args, false);
                GlRet::Null
            }
            "texSubImage2D" => {
                self.tex_image(args, true);
                GlRet::Null
            }
            "generateMipmap" => {
                self.generate_mipmap(arg(args, 0).uint());
                GlRet::Null
            }
            "copyTexImage2D" => {
                self.copy_tex_image(args, false);
                GlRet::Null
            }
            "copyTexSubImage2D" => {
                self.copy_tex_image(args, true);
                GlRet::Null
            }
            // --- framebuffers / renderbuffers ---
            "createFramebuffer" => {
                let id = self.alloc_id();
                self.framebuffers.insert(
                    id,
                    FramebufferObj {
                        color: None,
                        depth: None,
                        stencil: None,
                    },
                );
                GlRet::Num(id as f64)
            }
            "deleteFramebuffer" => {
                if let Some(id) = arg(args, 0).id() {
                    if self.state.framebuffer == Some(id) {
                        self.state.framebuffer = None;
                    }
                    self.framebuffers.remove(&id);
                }
                GlRet::Null
            }
            "isFramebuffer" => GlRet::Bool(
                arg(args, 0)
                    .id()
                    .map(|id| self.framebuffers.contains_key(&id))
                    .unwrap_or(false),
            ),
            "bindFramebuffer" => {
                if arg(args, 0).uint() != gl::FRAMEBUFFER {
                    self.set_error(gl::INVALID_ENUM);
                } else {
                    let id = arg(args, 1).id();
                    if id.map(|id| self.framebuffers.contains_key(&id)).unwrap_or(true) {
                        self.state.framebuffer = id;
                    } else {
                        self.set_error(gl::INVALID_OPERATION);
                    }
                }
                GlRet::Null
            }
            "framebufferTexture2D" => {
                self.framebuffer_texture(args);
                GlRet::Null
            }
            "framebufferRenderbuffer" => {
                self.framebuffer_renderbuffer(args);
                GlRet::Null
            }
            "checkFramebufferStatus" => {
                if arg(args, 0).uint() != gl::FRAMEBUFFER {
                    self.set_error(gl::INVALID_ENUM);
                    GlRet::Num(0.0)
                } else {
                    GlRet::Num(self.check_framebuffer_status() as f64)
                }
            }
            "getFramebufferAttachmentParameter" => {
                self.get_attachment_parameter(args)
            }
            "createRenderbuffer" => {
                let id = self.alloc_id();
                self.renderbuffers.insert(
                    id,
                    RenderbufferObj {
                        width: 0,
                        height: 0,
                        internal_format: 0,
                        gpu: None,
                    },
                );
                GlRet::Num(id as f64)
            }
            "deleteRenderbuffer" => {
                if let Some(id) = arg(args, 0).id() {
                    if self.state.renderbuffer == Some(id) {
                        self.state.renderbuffer = None;
                    }
                    for fbo in self.framebuffers.values_mut() {
                        for attachment in [&mut fbo.color, &mut fbo.depth, &mut fbo.stencil] {
                            if matches!(attachment, Some(Attachment::Renderbuffer { id: a }) if *a == id)
                            {
                                *attachment = None;
                            }
                        }
                    }
                    self.renderbuffers.remove(&id);
                }
                GlRet::Null
            }
            "isRenderbuffer" => GlRet::Bool(
                arg(args, 0)
                    .id()
                    .map(|id| self.renderbuffers.contains_key(&id))
                    .unwrap_or(false),
            ),
            "bindRenderbuffer" => {
                if arg(args, 0).uint() != gl::RENDERBUFFER {
                    self.set_error(gl::INVALID_ENUM);
                } else {
                    let id = arg(args, 1).id();
                    if id.map(|id| self.renderbuffers.contains_key(&id)).unwrap_or(true) {
                        self.state.renderbuffer = id;
                    } else {
                        self.set_error(gl::INVALID_OPERATION);
                    }
                }
                GlRet::Null
            }
            "renderbufferStorage" => {
                let internal = arg(args, 1).uint();
                let (width, height) = (arg(args, 2).uint(), arg(args, 3).uint());
                if arg(args, 0).uint() != gl::RENDERBUFFER
                    || !matches!(
                        internal,
                        gl::RGBA4
                            | gl::RGB565
                            | gl::RGB5_A1
                            | gl::DEPTH_COMPONENT16
                            | gl::STENCIL_INDEX8
                            | gl::DEPTH_STENCIL
                    )
                {
                    self.set_error(gl::INVALID_ENUM);
                } else if width > self.max_texture_size() || height > self.max_texture_size() {
                    self.set_error(gl::INVALID_VALUE);
                } else if let Some(rb) = self
                    .state
                    .renderbuffer
                    .and_then(|id| self.renderbuffers.get_mut(&id))
                {
                    rb.width = width;
                    rb.height = height;
                    rb.internal_format = internal;
                    rb.gpu = None;
                } else {
                    self.set_error(gl::INVALID_OPERATION);
                }
                GlRet::Null
            }
            "getRenderbufferParameter" => {
                let pname = arg(args, 1).uint();
                match self
                    .state
                    .renderbuffer
                    .and_then(|id| self.renderbuffers.get(&id))
                {
                    Some(rb) => {
                        let value = match pname {
                            gl::RENDERBUFFER_WIDTH => rb.width,
                            gl::RENDERBUFFER_HEIGHT => rb.height,
                            gl::RENDERBUFFER_INTERNAL_FORMAT => rb.internal_format,
                            gl::RENDERBUFFER_RED_SIZE => match rb.internal_format {
                                gl::RGB565 => 5,
                                gl::RGBA4 => 4,
                                gl::RGB5_A1 => 5,
                                _ => 0,
                            },
                            gl::RENDERBUFFER_GREEN_SIZE => match rb.internal_format {
                                gl::RGB565 => 6,
                                gl::RGBA4 => 4,
                                gl::RGB5_A1 => 5,
                                _ => 0,
                            },
                            gl::RENDERBUFFER_BLUE_SIZE => match rb.internal_format {
                                gl::RGB565 => 5,
                                gl::RGBA4 => 4,
                                gl::RGB5_A1 => 5,
                                _ => 0,
                            },
                            gl::RENDERBUFFER_ALPHA_SIZE => match rb.internal_format {
                                gl::RGBA4 => 4,
                                gl::RGB5_A1 => 1,
                                _ => 0,
                            },
                            gl::RENDERBUFFER_DEPTH_SIZE => match rb.internal_format {
                                gl::DEPTH_COMPONENT16 => 16,
                                gl::DEPTH_STENCIL => 24,
                                _ => 0,
                            },
                            gl::RENDERBUFFER_STENCIL_SIZE => match rb.internal_format {
                                gl::STENCIL_INDEX8 | gl::DEPTH_STENCIL => 8,
                                _ => 0,
                            },
                            _ => {
                                self.set_error(gl::INVALID_ENUM);
                                return GlRet::Null;
                            }
                        };
                        GlRet::Num(value as f64)
                    }
                    None => {
                        self.set_error(gl::INVALID_OPERATION);
                        GlRet::Null
                    }
                }
            }
            // --- drawing ---
            "drawArrays" => {
                let (mode, first, count) = (
                    arg(args, 0).uint(),
                    arg(args, 1).int(),
                    arg(args, 2).int(),
                );
                if first < 0 || count < 0 {
                    self.set_error(gl::INVALID_VALUE);
                } else {
                    self.draw(mode, first as u32, count as u32, None);
                }
                GlRet::Null
            }
            "drawElements" => {
                self.draw_elements(args);
                GlRet::Null
            }
            "readPixels" => self.read_pixels(args),
            _ => {
                eprintln!("[pluto] webgl: unknown op '{op}'");
                self.set_error(gl::INVALID_OPERATION);
                GlRet::Null
            }
        }
    }

    fn reap_deleted_program(&mut self, id: Option<u64>) {
        if let Some(id) = id
            && self
                .programs
                .get(&id)
                .map(|p| p.deleted)
                .unwrap_or(false)
        {
            self.programs.remove(&id);
        }
    }

    fn max_texture_size(&self) -> u32 {
        self.gpu.limits.max_texture_dimension_2d.min(16384)
    }

    fn is_enabled(&self, cap: u32) -> bool {
        match cap {
            gl::BLEND => self.state.blend,
            gl::CULL_FACE => self.state.cull_face,
            gl::DEPTH_TEST => self.state.depth_test,
            gl::DITHER => self.state.dither,
            gl::POLYGON_OFFSET_FILL => self.state.polygon_offset_fill,
            gl::SAMPLE_ALPHA_TO_COVERAGE => self.state.sample_alpha_to_coverage,
            gl::SAMPLE_COVERAGE => self.state.sample_coverage,
            gl::SCISSOR_TEST => self.state.scissor_test,
            gl::STENCIL_TEST => self.state.stencil_test,
            _ => false,
        }
    }

    fn set_enabled(&mut self, cap: u32, enabled: bool) {
        match cap {
            gl::BLEND => self.state.blend = enabled,
            gl::CULL_FACE => self.state.cull_face = enabled,
            gl::DEPTH_TEST => self.state.depth_test = enabled,
            gl::DITHER => self.state.dither = enabled,
            gl::POLYGON_OFFSET_FILL => self.state.polygon_offset_fill = enabled,
            gl::SAMPLE_ALPHA_TO_COVERAGE => {
                self.state.sample_alpha_to_coverage = enabled
            }
            gl::SAMPLE_COVERAGE => self.state.sample_coverage = enabled,
            gl::SCISSOR_TEST => self.state.scissor_test = enabled,
            gl::STENCIL_TEST => self.state.stencil_test = enabled,
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    fn set_stencil_func(&mut self, face: u32, func: u32, ref_value: i32, mask: u32) {
        if !is_compare_func(func) {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        for target in stencil_faces(&mut self.state, face) {
            target.func = func;
            target.ref_value = ref_value;
            target.value_mask = mask;
        }
    }

    fn set_stencil_op(&mut self, face: u32, fail: u32, depth_fail: u32, depth_pass: u32) {
        for target in stencil_faces(&mut self.state, face) {
            target.fail = fail;
            target.depth_fail = depth_fail;
            target.depth_pass = depth_pass;
        }
    }

    fn set_stencil_mask(&mut self, face: u32, mask: u32) {
        for target in stencil_faces(&mut self.state, face) {
            target.write_mask = mask;
        }
    }

    fn pixel_store(&mut self, pname: u32, value: &GlArg) {
        match pname {
            gl::UNPACK_ALIGNMENT | gl::PACK_ALIGNMENT => {
                let alignment = value.uint();
                if matches!(alignment, 1 | 2 | 4 | 8) {
                    if pname == gl::UNPACK_ALIGNMENT {
                        self.state.unpack_alignment = alignment;
                    } else {
                        self.state.pack_alignment = alignment;
                    }
                } else {
                    self.set_error(gl::INVALID_VALUE);
                }
            }
            gl::UNPACK_FLIP_Y_WEBGL => self.state.unpack_flip_y = value.bool(),
            gl::UNPACK_PREMULTIPLY_ALPHA_WEBGL => {
                self.state.unpack_premultiply_alpha = value.bool()
            }
            gl::UNPACK_COLORSPACE_CONVERSION_WEBGL => {
                // Accepted; conversion is not performed (sRGB
                // sources are uploaded as-is, stated).
            }
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    fn buffer_data(&mut self, args: &[GlArg]) {
        let target = arg(args, 0).uint();
        let usage = arg(args, 2).uint();
        let bound = match target {
            gl::ARRAY_BUFFER => self.state.array_buffer,
            gl::ELEMENT_ARRAY_BUFFER => self.state.element_array_buffer,
            _ => {
                self.set_error(gl::INVALID_ENUM);
                return;
            }
        };
        let Some(id) = bound else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        let data = match arg(args, 1) {
            GlArg::Bytes(bytes) => bytes,
            GlArg::Num(size) => {
                if size < 0.0 {
                    self.set_error(gl::INVALID_VALUE);
                    return;
                }
                vec![0u8; size as usize]
            }
            GlArg::Null => Vec::new(),
            _ => Vec::new(),
        };
        if let Some(buffer) = self.buffers.get_mut(&id) {
            buffer.data = data;
            buffer.usage = usage;
            buffer.gpu = None;
        }
    }

    fn buffer_sub_data(&mut self, args: &[GlArg]) {
        let target = arg(args, 0).uint();
        let offset = arg(args, 1).int();
        let GlArg::Bytes(bytes) = arg(args, 2) else {
            return;
        };
        let bound = match target {
            gl::ARRAY_BUFFER => self.state.array_buffer,
            gl::ELEMENT_ARRAY_BUFFER => self.state.element_array_buffer,
            _ => {
                self.set_error(gl::INVALID_ENUM);
                return;
            }
        };
        let Some(id) = bound else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        if offset < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        let offset = offset as usize;
        let Some(buffer) = self.buffers.get_mut(&id) else {
            return;
        };
        if offset + bytes.len() > buffer.data.len() {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        buffer.data[offset..offset + bytes.len()].copy_from_slice(&bytes);
        if let Some(gpu_buffer) = &buffer.gpu {
            self.gpu
                .queue
                .write_buffer(gpu_buffer, offset as u64, &bytes);
        }
    }

    fn get_vertex_attrib(&mut self, index: u32, pname: u32) -> GlRet {
        if index >= 16 {
            self.set_error(gl::INVALID_VALUE);
            return GlRet::Null;
        }
        let attrib = self.state.attribs[index as usize];
        match pname {
            gl::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING => match attrib.buffer {
                Some(id) => GlRet::Num(id as f64),
                None => GlRet::Null,
            },
            gl::VERTEX_ATTRIB_ARRAY_ENABLED => GlRet::Bool(attrib.enabled),
            gl::VERTEX_ATTRIB_ARRAY_SIZE => GlRet::Num(attrib.size as f64),
            gl::VERTEX_ATTRIB_ARRAY_STRIDE => GlRet::Num(attrib.stride as f64),
            gl::VERTEX_ATTRIB_ARRAY_TYPE => GlRet::Num(attrib.ty as f64),
            gl::VERTEX_ATTRIB_ARRAY_NORMALIZED => GlRet::Bool(attrib.normalized),
            gl::CURRENT_VERTEX_ATTRIB => {
                GlRet::Nums(attrib.constant.iter().map(|v| *v as f64).collect())
            }
            _ => {
                self.set_error(gl::INVALID_ENUM);
                GlRet::Null
            }
        }
    }

    fn draw_elements(&mut self, args: &[GlArg]) {
        let mode = arg(args, 0).uint();
        let count = arg(args, 1).int();
        let ty = arg(args, 2).uint();
        let offset = arg(args, 3).int();
        if count < 0 || offset < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        let Some(buffer_id) = self.state.element_array_buffer else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        let Some(buffer) = self.buffers.get(&buffer_id) else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        let size = type_size(ty) as usize;
        if !matches!(ty, gl::UNSIGNED_BYTE | gl::UNSIGNED_SHORT | gl::UNSIGNED_INT) {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        let start = offset as usize;
        let end = start + count as usize * size;
        if end > buffer.data.len() {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        let indices: Vec<u32> = (0..count as usize)
            .map(|i| read_scalar(&buffer.data, start + i * size, ty).unwrap_or(0.0) as u32)
            .collect();
        self.draw(mode, 0, count as u32, Some(indices));
    }
}

fn is_compare_func(func: u32) -> bool {
    matches!(
        func,
        gl::NEVER
            | gl::LESS
            | gl::EQUAL
            | gl::LEQUAL
            | gl::GREATER
            | gl::NOTEQUAL
            | gl::GEQUAL
            | gl::ALWAYS
    )
}

fn stencil_faces(state: &mut GlState, face: u32) -> Vec<&mut StencilFace> {
    match face {
        gl::FRONT => vec![&mut state.stencil_front],
        gl::BACK => vec![&mut state.stencil_back],
        _ => vec![&mut state.stencil_front, &mut state.stencil_back],
    }
}

impl WebGlContext {
    /// `uniform` op: (program, leaf, kind, values)
    /// kind: "f" Nums, "i" Ints, "matrix" (transpose in values
    /// flag arg 4). Shim encodes; see webgl.js.
    fn set_uniform(&mut self, args: &[GlArg]) {
        let (Some(program_id), leaf_index) = (arg(args, 0).id(), arg(args, 1).uint() as usize)
        else {
            return;
        };
        if self.state.current_program != Some(program_id) {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        let kind = arg(args, 2).str().to_string();
        let Some(program) = self.programs.get_mut(&program_id) else {
            return;
        };
        let Some(data) = program.data.as_mut() else {
            return;
        };
        let Some(leaf) = data.leaves.get(leaf_index).cloned() else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        match kind.as_str() {
            "f" => {
                if leaf.kind != ScalarKind::Float || leaf.matrix_cols > 0 {
                    self.set_error(gl::INVALID_OPERATION);
                    return;
                }
                let GlArg::Nums(values) = arg(args, 3) else {
                    return;
                };
                // Array leaves are individual; a fv call with
                // more values writes consecutive array elements
                // when the leaf is an array element. The shim
                // passes the full array; walk leaves from here
                // while paths share the array base.
                let mut written = 0usize;
                let mut index = leaf_index;
                while written < values.len() {
                    let Some(current) = data.leaves.get(index).cloned() else {
                        break;
                    };
                    if current.kind != ScalarKind::Float || current.matrix_cols > 0 {
                        break;
                    }
                    for c in 0..current.components as usize {
                        if written >= values.len() {
                            break;
                        }
                        let offset = current.offset as usize + c * 4;
                        if offset + 4 <= data.uniform_values.len() {
                            data.uniform_values[offset..offset + 4]
                                .copy_from_slice(&(values[written] as f32).to_le_bytes());
                        }
                        written += 1;
                    }
                    index += 1;
                    // Stop at the end of this array: next leaf
                    // must be the next element of the same array.
                    if written < values.len() {
                        let Some(next) = data.leaves.get(index) else {
                            break;
                        };
                        if !same_array(&leaf.path, &next.path) {
                            break;
                        }
                    }
                }
            }
            "i" => {
                let GlArg::Ints(values) = arg(args, 3) else {
                    return;
                };
                if let Some(sampler_index) = leaf.sampler {
                    // Sampler array: consecutive elements.
                    for (i, value) in values.iter().enumerate() {
                        if let Some(sampler) = data.samplers.get_mut(sampler_index + i) {
                            sampler.unit = *value as i32;
                        }
                    }
                    return;
                }
                if !matches!(leaf.kind, ScalarKind::Int | ScalarKind::Bool)
                    || leaf.matrix_cols > 0
                {
                    self.set_error(gl::INVALID_OPERATION);
                    return;
                }
                let mut written = 0usize;
                let mut index = leaf_index;
                while written < values.len() {
                    let Some(current) = data.leaves.get(index).cloned() else {
                        break;
                    };
                    if !matches!(current.kind, ScalarKind::Int | ScalarKind::Bool) {
                        break;
                    }
                    for c in 0..current.components as usize {
                        if written >= values.len() {
                            break;
                        }
                        let offset = current.offset as usize + c * 4;
                        if offset + 4 <= data.uniform_values.len() {
                            data.uniform_values[offset..offset + 4]
                                .copy_from_slice(&(values[written] as i32).to_le_bytes());
                        }
                        written += 1;
                    }
                    index += 1;
                    if written < values.len() {
                        let Some(next) = data.leaves.get(index) else {
                            break;
                        };
                        if !same_array(&leaf.path, &next.path) {
                            break;
                        }
                    }
                }
            }
            "matrix" => {
                if leaf.matrix_cols == 0 {
                    self.set_error(gl::INVALID_OPERATION);
                    return;
                }
                if arg(args, 4).bool() {
                    // transpose must be false in WebGL.
                    self.set_error(gl::INVALID_VALUE);
                    return;
                }
                let GlArg::Nums(values) = arg(args, 3) else {
                    return;
                };
                let rows = leaf.components.checked_div(leaf.matrix_cols).unwrap_or(1);
                // Consecutive matrices for matrix arrays.
                let per_matrix = leaf.components as usize;
                let mut written = 0usize;
                let mut index = leaf_index;
                while written + per_matrix <= values.len() {
                    let Some(current) = data.leaves.get(index).cloned() else {
                        break;
                    };
                    if current.matrix_cols != leaf.matrix_cols {
                        break;
                    }
                    for col in 0..leaf.matrix_cols as usize {
                        for row in 0..rows as usize {
                            let value = values[written + col * rows as usize + row];
                            let offset =
                                current.offset as usize + col * 16 + row * 4;
                            if offset + 4 <= data.uniform_values.len() {
                                data.uniform_values[offset..offset + 4]
                                    .copy_from_slice(&(value as f32).to_le_bytes());
                            }
                        }
                    }
                    written += per_matrix;
                    index += 1;
                    if written < values.len() {
                        let Some(next) = data.leaves.get(index) else {
                            break;
                        };
                        if !same_array(&leaf.path, &next.path) {
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn get_uniform(&mut self, args: &[GlArg]) -> GlRet {
        let (Some(program_id), leaf_index) = (arg(args, 0).id(), arg(args, 1).uint() as usize)
        else {
            return GlRet::Null;
        };
        let Some(data) = self
            .programs
            .get(&program_id)
            .and_then(|p| p.data.as_ref())
        else {
            self.set_error(gl::INVALID_VALUE);
            return GlRet::Null;
        };
        let Some(leaf) = data.leaves.get(leaf_index) else {
            self.set_error(gl::INVALID_OPERATION);
            return GlRet::Null;
        };
        if let Some(sampler_index) = leaf.sampler {
            return GlRet::Num(
                data.samplers
                    .get(sampler_index)
                    .map(|s| s.unit)
                    .unwrap_or(0) as f64,
            );
        }
        let read = |offset: usize| -> [u8; 4] {
            data.uniform_values
                .get(offset..offset + 4)
                .map(|b| [b[0], b[1], b[2], b[3]])
                .unwrap_or([0; 4])
        };
        if leaf.matrix_cols > 0 {
            let rows = leaf.components.checked_div(leaf.matrix_cols).unwrap_or(1);
            let mut values = Vec::new();
            for col in 0..leaf.matrix_cols as usize {
                for row in 0..rows as usize {
                    values.push(
                        f32::from_le_bytes(read(leaf.offset as usize + col * 16 + row * 4))
                            as f64,
                    );
                }
            }
            return GlRet::Nums(values);
        }
        match leaf.kind {
            ScalarKind::Float => GlRet::Nums(
                (0..leaf.components as usize)
                    .map(|c| f32::from_le_bytes(read(leaf.offset as usize + c * 4)) as f64)
                    .collect(),
            ),
            ScalarKind::Bool if leaf.components == 1 => {
                GlRet::Bool(i32::from_le_bytes(read(leaf.offset as usize)) != 0)
            }
            _ => GlRet::Ints(
                (0..leaf.components as usize)
                    .map(|c| i32::from_le_bytes(read(leaf.offset as usize + c * 4)) as i64)
                    .collect(),
            ),
        }
    }

    // --- textures ---

    fn bound_texture(&self, target: u32) -> Option<u64> {
        let unit = self.state.texture_units[self.state.active_texture as usize];
        match target {
            gl::TEXTURE_2D => unit.0,
            gl::TEXTURE_CUBE_MAP => unit.1,
            _ => None,
        }
    }

    fn tex_parameter(&mut self, args: &[GlArg]) {
        let target = arg(args, 0).uint();
        let pname = arg(args, 1).uint();
        let param = arg(args, 2).uint();
        let Some(id) = self.bound_texture(target) else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        let Some(texture) = self.textures.get_mut(&id) else {
            return;
        };
        match pname {
            gl::TEXTURE_WRAP_S | gl::TEXTURE_WRAP_T => {
                if matches!(param, gl::CLAMP_TO_EDGE | gl::REPEAT | gl::MIRRORED_REPEAT) {
                    if pname == gl::TEXTURE_WRAP_S {
                        texture.wrap_s = param;
                    } else {
                        texture.wrap_t = param;
                    }
                } else {
                    self.set_error(gl::INVALID_ENUM);
                }
            }
            gl::TEXTURE_MAG_FILTER => {
                if matches!(param, gl::NEAREST | gl::LINEAR) {
                    texture.mag_filter = param;
                } else {
                    self.set_error(gl::INVALID_ENUM);
                }
            }
            gl::TEXTURE_MIN_FILTER => {
                if matches!(
                    param,
                    gl::NEAREST
                        | gl::LINEAR
                        | gl::NEAREST_MIPMAP_NEAREST
                        | gl::LINEAR_MIPMAP_NEAREST
                        | gl::NEAREST_MIPMAP_LINEAR
                        | gl::LINEAR_MIPMAP_LINEAR
                ) {
                    texture.min_filter = param;
                } else {
                    self.set_error(gl::INVALID_ENUM);
                }
            }
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    fn get_tex_parameter(&mut self, args: &[GlArg]) -> GlRet {
        let target = arg(args, 0).uint();
        let pname = arg(args, 1).uint();
        let Some(id) = self.bound_texture(target) else {
            self.set_error(gl::INVALID_OPERATION);
            return GlRet::Null;
        };
        let Some(texture) = self.textures.get(&id) else {
            return GlRet::Null;
        };
        let value = match pname {
            gl::TEXTURE_WRAP_S => texture.wrap_s,
            gl::TEXTURE_WRAP_T => texture.wrap_t,
            gl::TEXTURE_MAG_FILTER => texture.mag_filter,
            gl::TEXTURE_MIN_FILTER => texture.min_filter,
            _ => {
                self.set_error(gl::INVALID_ENUM);
                return GlRet::Null;
            }
        };
        GlRet::Num(value as f64)
    }

    /// texImage2D / texSubImage2D. Args (shim-normalized):
    /// texImage: (target, level, internalformat, width, height,
    ///   border, format, type, Bytes|Null)
    /// texSub: (target, level, xoffset, yoffset, width, height,
    ///   format, type, Bytes)
    fn tex_image(&mut self, args: &[GlArg], sub: bool) {
        let target = arg(args, 0).uint();
        let level = arg(args, 1).uint();
        let (internal, xoffset, yoffset, width, height, format, ty, pixels) = if sub {
            (
                0,
                arg(args, 2).int(),
                arg(args, 3).int(),
                arg(args, 4).int(),
                arg(args, 5).int(),
                arg(args, 6).uint(),
                arg(args, 7).uint(),
                arg(args, 8),
            )
        } else {
            (
                arg(args, 2).uint(),
                0,
                0,
                arg(args, 3).int(),
                arg(args, 4).int(),
                arg(args, 6).uint(),
                arg(args, 7).uint(),
                arg(args, 8),
            )
        };
        let (bind_target, face) = texture_target_face(target);
        let Some(bind_target) = bind_target else {
            self.set_error(gl::INVALID_ENUM);
            return;
        };
        if !sub && internal != format {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        if !matches!(
            format,
            gl::RGBA | gl::RGB | gl::LUMINANCE | gl::LUMINANCE_ALPHA | gl::ALPHA
        ) {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        if width < 0 || height < 0 || xoffset < 0 || yoffset < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        let (width, height) = (width as u32, height as u32);
        if width > self.max_texture_size() || height > self.max_texture_size() {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        if level > mip_levels(self.max_texture_size(), self.max_texture_size()) {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        let Some(id) = self.bound_texture(bind_target) else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        let rgba = match pixels {
            GlArg::Bytes(bytes) => {
                match convert_pixels(
                    &bytes,
                    width,
                    height,
                    format,
                    ty,
                    UnpackOpts {
                        alignment: self.state.unpack_alignment,
                        flip_y: self.state.unpack_flip_y,
                        premultiply: self.state.unpack_premultiply_alpha,
                    },
                ) {
                    Some(rgba) => rgba,
                    None => {
                        self.set_error(gl::INVALID_OPERATION);
                        return;
                    }
                }
            }
            GlArg::Null if !sub => vec![0u8; (width * height * 4) as usize],
            _ => {
                self.set_error(gl::INVALID_VALUE);
                return;
            }
        };
        if sub {
            self.sync_texture_shadow(id);
        }
        let Some(texture) = self.textures.get_mut(&id) else {
            return;
        };
        let levels = &mut texture.faces[face];
        if levels.len() <= level as usize {
            levels.resize(level as usize + 1, None);
        }
        if sub {
            let Some(existing) = levels[level as usize].as_mut() else {
                self.set_error(gl::INVALID_OPERATION);
                return;
            };
            if xoffset as u32 + width > existing.width
                || yoffset as u32 + height > existing.height
            {
                self.set_error(gl::INVALID_VALUE);
                return;
            }
            for row in 0..height {
                let src = (row * width * 4) as usize;
                let dst = (((yoffset as u32 + row) * existing.width + xoffset as u32) * 4)
                    as usize;
                existing.rgba[dst..dst + (width * 4) as usize]
                    .copy_from_slice(&rgba[src..src + (width * 4) as usize]);
            }
        } else {
            levels[level as usize] = Some(TexLevel {
                width,
                height,
                rgba,
            });
            // A new level 0 invalidates the GPU shape.
            if level == 0 {
                texture.gpu_shape = (0, 0, 0);
            }
        }
        texture.shadow_dirty = true;
    }

    /// If the GPU contents of a texture diverged from the shadow
    /// (rendered into as an FBO attachment), read them back before
    /// a partial shadow update.
    fn sync_texture_shadow(&mut self, id: u64) {
        let stale = self
            .textures
            .get(&id)
            .map(|t| t.gpu_content_newer && t.gpu.is_some())
            .unwrap_or(false);
        if !stale {
            return;
        }
        let (faces, shape) = {
            let texture = self.textures.get(&id).expect("exists");
            (
                if texture.target == gl::TEXTURE_CUBE_MAP {
                    6
                } else {
                    1
                },
                texture.gpu_shape,
            )
        };
        let gpu_texture = self
            .textures
            .get(&id)
            .and_then(|t| t.gpu.clone())
            .expect("checked");
        for face in 0..faces {
            for level in 0..shape.2 {
                let w = (shape.0 >> level).max(1);
                let h = (shape.1 >> level).max(1);
                let rgba = self.read_texture_region(
                    &gpu_texture,
                    TexRegion {
                        level,
                        layer: face as u32,
                        x: 0,
                        y: 0,
                        width: w,
                        height: h,
                    },
                );
                if let Some(texture) = self.textures.get_mut(&id)
                    && let Some(slot) = texture
                        .faces
                        .get_mut(face)
                        .and_then(|f| f.get_mut(level as usize))
                    && slot.is_some()
                {
                    *slot = Some(TexLevel {
                        width: w,
                        height: h,
                        rgba,
                    });
                }
            }
        }
        if let Some(texture) = self.textures.get_mut(&id) {
            texture.gpu_content_newer = false;
            texture.shadow_dirty = false;
        }
    }

    fn generate_mipmap(&mut self, target: u32) {
        let Some(id) = self.bound_texture(target) else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        self.sync_texture_shadow(id);
        let Some(texture) = self.textures.get_mut(&id) else {
            return;
        };
        let Some(base) = texture.level0().cloned() else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        if !base.width.is_power_of_two() || !base.height.is_power_of_two() {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        let faces = if texture.target == gl::TEXTURE_CUBE_MAP {
            6
        } else {
            1
        };
        for face in 0..faces {
            let Some(mut current) = texture.faces[face]
                .first()
                .and_then(|l| l.clone())
            else {
                self.set_error(gl::INVALID_OPERATION);
                return;
            };
            let levels = mip_levels(base.width, base.height);
            if texture.faces[face].len() < levels as usize {
                texture.faces[face].resize(levels as usize, None);
            }
            for level in 1..levels {
                let next = downsample(&current);
                texture.faces[face][level as usize] = Some(next.clone());
                current = next;
            }
        }
        texture.shadow_dirty = true;
    }

    /// copyTexImage2D / copyTexSubImage2D from the current
    /// framebuffer. Args:
    /// copy: (target, level, internalformat, x, y, width, height, border)
    /// sub: (target, level, xoffset, yoffset, x, y, width, height)
    fn copy_tex_image(&mut self, args: &[GlArg], sub: bool) {
        let target = arg(args, 0).uint();
        let level = arg(args, 1).uint();
        let (xoffset, yoffset, x, y, width, height) = if sub {
            (
                arg(args, 2).int(),
                arg(args, 3).int(),
                arg(args, 4).int(),
                arg(args, 5).int(),
                arg(args, 6).int(),
                arg(args, 7).int(),
            )
        } else {
            (
                0,
                0,
                arg(args, 3).int(),
                arg(args, 4).int(),
                arg(args, 5).int(),
                arg(args, 6).int(),
            )
        };
        if width < 0 || height < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        let Some(rgba) = self.read_framebuffer_rgba(x as i32, y as i32, width as u32, height as u32)
        else {
            return;
        };
        let (bind_target, face) = texture_target_face(target);
        let Some(bind_target) = bind_target else {
            self.set_error(gl::INVALID_ENUM);
            return;
        };
        let Some(id) = self.bound_texture(bind_target) else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        if sub {
            self.sync_texture_shadow(id);
        }
        let Some(texture) = self.textures.get_mut(&id) else {
            return;
        };
        let levels = &mut texture.faces[face];
        if levels.len() <= level as usize {
            levels.resize(level as usize + 1, None);
        }
        if sub {
            let Some(existing) = levels[level as usize].as_mut() else {
                self.set_error(gl::INVALID_OPERATION);
                return;
            };
            if xoffset < 0
                || yoffset < 0
                || xoffset as u32 + width as u32 > existing.width
                || yoffset as u32 + height as u32 > existing.height
            {
                self.set_error(gl::INVALID_VALUE);
                return;
            }
            for row in 0..height as u32 {
                let src = (row * width as u32 * 4) as usize;
                let dst = (((yoffset as u32 + row) * existing.width + xoffset as u32) * 4)
                    as usize;
                existing.rgba[dst..dst + (width as u32 * 4) as usize]
                    .copy_from_slice(&rgba[src..src + (width as u32 * 4) as usize]);
            }
        } else {
            levels[level as usize] = Some(TexLevel {
                width: width as u32,
                height: height as u32,
                rgba,
            });
            if level == 0 {
                texture.gpu_shape = (0, 0, 0);
            }
        }
        texture.shadow_dirty = true;
    }

    /// Read a region of the current framebuffer's colour buffer
    /// as top-down RGBA rows. GL coordinates (bottom-left
    /// origin); out-of-bounds pixels are zero.
    fn read_framebuffer_rgba(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Option<Vec<u8>> {
        let target = match self.resolve_target() {
            Ok(target) => target,
            Err(_) => {
                self.set_error(gl::INVALID_FRAMEBUFFER_OPERATION);
                return None;
            }
        };
        if target.color_view.is_none() {
            self.set_error(gl::INVALID_OPERATION);
            return None;
        }
        // Source texture + level/layer.
        let (texture, level, layer) = if target.is_default {
            (self.color_tex.clone()?, 0, 0)
        } else {
            let fbo_id = self.state.framebuffer?;
            let attachment = self.framebuffers.get(&fbo_id)?.color?;
            match attachment {
                Attachment::Texture { id, level, face } => {
                    self.ensure_texture_gpu(id);
                    let texture = self.textures.get(&id)?;
                    let layer = if texture.target == gl::TEXTURE_CUBE_MAP {
                        face - gl::TEXTURE_CUBE_MAP_POSITIVE_X
                    } else {
                        0
                    };
                    (texture.gpu.clone()?, level, layer)
                }
                Attachment::Renderbuffer { id } => {
                    self.ensure_renderbuffer_gpu(id);
                    (self.renderbuffers.get(&id)?.gpu.clone()?, 0, 0)
                }
            }
        };
        // Clip to the target.
        let mut out = vec![0u8; (width * height * 4) as usize];
        let src_x0 = x.max(0);
        let src_y0 = y.max(0);
        let src_x1 = (x + width as i32).min(target.width as i32);
        let src_y1 = (y + height as i32).min(target.height as i32);
        if src_x1 <= src_x0 || src_y1 <= src_y0 {
            return Some(out);
        }
        let clip_w = (src_x1 - src_x0) as u32;
        let clip_h = (src_y1 - src_y0) as u32;
        // GPU rows are top-down; GL y is bottom-up.
        let gpu_y = target.height as i32 - src_y1;
        let pixels = self.read_texture_region(
            &texture,
            TexRegion {
                level,
                layer,
                x: src_x0 as u32,
                y: gpu_y as u32,
                width: clip_w,
                height: clip_h,
            },
        );
        // Place into `out` (top-down rows of the requested rect,
        // whose top row is GL y+height-1).
        for row in 0..clip_h {
            let gl_row = src_y1 - 1 - row as i32; // GL y of this row
            let out_row = (height as i32 - 1 - (gl_row - y)) as usize;
            let src = (row * clip_w * 4) as usize;
            let dst = (out_row * width as usize + (src_x0 - x) as usize) * 4;
            out[dst..dst + (clip_w * 4) as usize]
                .copy_from_slice(&pixels[src..src + (clip_w * 4) as usize]);
        }
        Some(out)
    }

    /// Copy a texture region (one mip level / array layer) to CPU
    /// RGBA, top-down.
    fn read_texture_region(&self, texture: &wgpu::Texture, region: TexRegion) -> Vec<u8> {
        let TexRegion { level, layer, x, y, width, height } = region;
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let bytes_per_row = (width * 4).div_ceil(256) * 256;
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pluto-webgl-readback"),
            size: (bytes_per_row * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: level,
                origin: wgpu::Origin3d { x, y, z: layer },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.gpu.queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        if rx.recv().map(|r| r.is_err()).unwrap_or(true) {
            return vec![0; (width * height * 4) as usize];
        }
        let mapped = slice.get_mapped_range();
        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for row in 0..height {
            let start = (row * bytes_per_row) as usize;
            out.extend_from_slice(&mapped[start..start + (width * 4) as usize]);
        }
        drop(mapped);
        buffer.unmap();
        out
    }

    fn read_pixels(&mut self, args: &[GlArg]) -> GlRet {
        let (x, y, width, height, format, ty) = (
            arg(args, 0).int() as i32,
            arg(args, 1).int() as i32,
            arg(args, 2).int(),
            arg(args, 3).int(),
            arg(args, 4).uint(),
            arg(args, 5).uint(),
        );
        if width < 0 || height < 0 {
            self.set_error(gl::INVALID_VALUE);
            return GlRet::Null;
        }
        if format != gl::RGBA || ty != gl::UNSIGNED_BYTE {
            self.set_error(gl::INVALID_OPERATION);
            return GlRet::Null;
        }
        if !self.origin_clean && self.state.framebuffer.is_none() {
            // Tainted canvas: the shim turns this into a
            // SecurityError (signalled by Str return).
            return GlRet::Str("SecurityError".to_string());
        }
        let (width, height) = (width as u32, height as u32);
        let Some(mut rgba) = self.read_framebuffer_rgba(x, y, width, height) else {
            return GlRet::Null;
        };
        if self.state.framebuffer.is_none() && !self.attrs.alpha {
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
        // readPixels rows are bottom-up; our buffer is top-down.
        let row_bytes = (width * 4) as usize;
        let mut flipped = vec![0u8; rgba.len()];
        for row in 0..height as usize {
            let src = row * row_bytes;
            let dst = (height as usize - 1 - row) * row_bytes;
            flipped[dst..dst + row_bytes].copy_from_slice(&rgba[src..src + row_bytes]);
        }
        // PACK_ALIGNMENT row padding.
        let alignment = self.state.pack_alignment.max(1) as usize;
        if alignment > 1 && !row_bytes.is_multiple_of(alignment) {
            let padded_row = row_bytes.div_ceil(alignment) * alignment;
            let mut padded = vec![0u8; padded_row * height as usize];
            for row in 0..height as usize {
                padded[row * padded_row..row * padded_row + row_bytes]
                    .copy_from_slice(&flipped[row * row_bytes..(row + 1) * row_bytes]);
            }
            // The last row is not padded in GL's size computation,
            // but the shim copies min(len, dst) — returning the
            // full padded buffer is safe.
            return GlRet::Bytes(padded);
        }
        GlRet::Bytes(flipped)
    }

    // --- framebuffer attachments ---

    fn framebuffer_texture(&mut self, args: &[GlArg]) {
        let attachment_point = arg(args, 1).uint();
        let textarget = arg(args, 2).uint();
        let texture_id = arg(args, 3).id();
        let level = arg(args, 4).uint();
        let Some(fbo_id) = self.state.framebuffer else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        if arg(args, 0).uint() != gl::FRAMEBUFFER {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        let attachment = texture_id.map(|id| Attachment::Texture {
            id,
            level,
            face: textarget,
        });
        self.set_attachment(fbo_id, attachment_point, attachment);
    }

    fn framebuffer_renderbuffer(&mut self, args: &[GlArg]) {
        let attachment_point = arg(args, 1).uint();
        let rb_id = arg(args, 3).id();
        let Some(fbo_id) = self.state.framebuffer else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        if arg(args, 0).uint() != gl::FRAMEBUFFER {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        let attachment = rb_id.map(|id| Attachment::Renderbuffer { id });
        self.set_attachment(fbo_id, attachment_point, attachment);
    }

    fn set_attachment(
        &mut self,
        fbo_id: u64,
        attachment_point: u32,
        attachment: Option<Attachment>,
    ) {
        let Some(fbo) = self.framebuffers.get_mut(&fbo_id) else {
            return;
        };
        match attachment_point {
            gl::COLOR_ATTACHMENT0 => fbo.color = attachment,
            gl::DEPTH_ATTACHMENT => fbo.depth = attachment,
            gl::STENCIL_ATTACHMENT => fbo.stencil = attachment,
            gl::DEPTH_STENCIL_ATTACHMENT => {
                fbo.depth = attachment;
                fbo.stencil = attachment;
            }
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    fn get_attachment_parameter(&mut self, args: &[GlArg]) -> GlRet {
        let attachment_point = arg(args, 1).uint();
        let pname = arg(args, 2).uint();
        let Some(fbo) = self
            .state
            .framebuffer
            .and_then(|id| self.framebuffers.get(&id))
        else {
            self.set_error(gl::INVALID_OPERATION);
            return GlRet::Null;
        };
        let attachment = match attachment_point {
            gl::COLOR_ATTACHMENT0 => fbo.color,
            gl::DEPTH_ATTACHMENT => fbo.depth,
            gl::STENCIL_ATTACHMENT => fbo.stencil,
            gl::DEPTH_STENCIL_ATTACHMENT => fbo.depth,
            _ => {
                self.set_error(gl::INVALID_ENUM);
                return GlRet::Null;
            }
        };
        match pname {
            gl::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => GlRet::Num(match attachment {
                None => gl::NONE,
                Some(Attachment::Texture { .. }) => gl::TEXTURE,
                Some(Attachment::Renderbuffer { .. }) => gl::RENDERBUFFER,
            } as f64),
            gl::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => match attachment {
                None => GlRet::Null,
                Some(Attachment::Texture { id, .. }) => GlRet::Num(id as f64),
                Some(Attachment::Renderbuffer { id }) => GlRet::Num(id as f64),
            },
            gl::FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL => match attachment {
                Some(Attachment::Texture { level, .. }) => GlRet::Num(level as f64),
                _ => GlRet::Num(0.0),
            },
            gl::FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE => match attachment {
                Some(Attachment::Texture { face, .. }) => GlRet::Num(face as f64),
                _ => GlRet::Num(0.0),
            },
            _ => {
                self.set_error(gl::INVALID_ENUM);
                GlRet::Null
            }
        }
    }

    // --- getParameter ---

    fn get_parameter(&mut self, pname: u32) -> GlRet {
        let (depth_bits, stencil_bits) = self
            .resolve_target()
            .map(|t| (t.depth_bits, t.stencil_bits))
            .unwrap_or((0, 0));
        let state = &self.state;
        let num = |v: u32| GlRet::Num(v as f64);
        match pname {
            gl::VERSION => GlRet::Str("WebGL 1.0 (Pluto)".into()),
            gl::SHADING_LANGUAGE_VERSION => {
                GlRet::Str("WebGL GLSL ES 1.0 (Pluto)".into())
            }
            gl::VENDOR => GlRet::Str("Pluto".into()),
            gl::RENDERER => GlRet::Str("Pluto WebGL".into()),
            gl::UNMASKED_VENDOR_WEBGL => {
                if self.extensions_enabled.contains("WEBGL_debug_renderer_info") {
                    GlRet::Str(format!("vendor {:#06x}", self.gpu.vendor_id))
                } else {
                    self.set_error(gl::INVALID_ENUM);
                    GlRet::Null
                }
            }
            gl::UNMASKED_RENDERER_WEBGL => {
                if self.extensions_enabled.contains("WEBGL_debug_renderer_info") {
                    GlRet::Str(format!(
                        "{} ({})",
                        self.gpu.adapter_name, self.gpu.backend
                    ))
                } else {
                    self.set_error(gl::INVALID_ENUM);
                    GlRet::Null
                }
            }
            gl::MAX_TEXTURE_SIZE => num(self.max_texture_size()),
            gl::MAX_CUBE_MAP_TEXTURE_SIZE => num(self.max_texture_size()),
            gl::MAX_RENDERBUFFER_SIZE => num(self.max_texture_size()),
            gl::MAX_VIEWPORT_DIMS => GlRet::Ints(vec![
                self.max_texture_size() as i64,
                self.max_texture_size() as i64,
            ]),
            gl::MAX_VERTEX_ATTRIBS => num(16),
            gl::MAX_VERTEX_UNIFORM_VECTORS => num(224),
            gl::MAX_FRAGMENT_UNIFORM_VECTORS => num(224),
            gl::MAX_VARYING_VECTORS => num(15),
            gl::MAX_VERTEX_TEXTURE_IMAGE_UNITS => num(16),
            gl::MAX_TEXTURE_IMAGE_UNITS => num(16),
            gl::MAX_COMBINED_TEXTURE_IMAGE_UNITS => num(32),
            gl::SUBPIXEL_BITS => num(4),
            gl::RED_BITS | gl::GREEN_BITS | gl::BLUE_BITS => num(8),
            gl::ALPHA_BITS => num(if self.attrs.alpha { 8 } else { 0 }),
            gl::DEPTH_BITS => num(depth_bits),
            gl::STENCIL_BITS => num(stencil_bits),
            gl::VIEWPORT => {
                GlRet::Ints(state.viewport.iter().map(|v| *v as i64).collect())
            }
            gl::SCISSOR_BOX => {
                GlRet::Ints(state.scissor.iter().map(|v| *v as i64).collect())
            }
            gl::COLOR_CLEAR_VALUE => {
                GlRet::Nums(state.clear_color.iter().map(|v| *v as f64).collect())
            }
            gl::COLOR_WRITEMASK => GlRet::Ints(
                state
                    .color_mask
                    .iter()
                    .map(|m| if *m { 1 } else { 0 })
                    .collect(),
            ),
            gl::DEPTH_CLEAR_VALUE => GlRet::Num(state.clear_depth as f64),
            gl::DEPTH_FUNC => num(state.depth_func),
            gl::DEPTH_RANGE => {
                GlRet::Nums(state.depth_range.iter().map(|v| *v as f64).collect())
            }
            gl::DEPTH_WRITEMASK => GlRet::Bool(state.depth_mask),
            gl::STENCIL_CLEAR_VALUE => GlRet::Num(state.clear_stencil as f64),
            gl::STENCIL_FUNC => num(state.stencil_front.func),
            gl::STENCIL_REF => GlRet::Num(state.stencil_front.ref_value as f64),
            gl::STENCIL_VALUE_MASK => num(state.stencil_front.value_mask),
            gl::STENCIL_WRITEMASK => num(state.stencil_front.write_mask),
            gl::STENCIL_FAIL => num(state.stencil_front.fail),
            gl::STENCIL_PASS_DEPTH_FAIL => num(state.stencil_front.depth_fail),
            gl::STENCIL_PASS_DEPTH_PASS => num(state.stencil_front.depth_pass),
            gl::STENCIL_BACK_FUNC => num(state.stencil_back.func),
            gl::STENCIL_BACK_REF => GlRet::Num(state.stencil_back.ref_value as f64),
            gl::STENCIL_BACK_VALUE_MASK => num(state.stencil_back.value_mask),
            gl::STENCIL_BACK_WRITEMASK => num(state.stencil_back.write_mask),
            gl::STENCIL_BACK_FAIL => num(state.stencil_back.fail),
            gl::STENCIL_BACK_PASS_DEPTH_FAIL => num(state.stencil_back.depth_fail),
            gl::STENCIL_BACK_PASS_DEPTH_PASS => num(state.stencil_back.depth_pass),
            gl::BLEND => GlRet::Bool(state.blend),
            gl::BLEND_SRC_RGB => num(state.blend_src_rgb),
            gl::BLEND_DST_RGB => num(state.blend_dst_rgb),
            gl::BLEND_SRC_ALPHA => num(state.blend_src_alpha),
            gl::BLEND_DST_ALPHA => num(state.blend_dst_alpha),
            gl::BLEND_EQUATION_RGB => num(state.blend_eq_rgb),
            gl::BLEND_EQUATION_ALPHA => num(state.blend_eq_alpha),
            gl::BLEND_COLOR => {
                GlRet::Nums(state.blend_color.iter().map(|v| *v as f64).collect())
            }
            gl::CULL_FACE => GlRet::Bool(state.cull_face),
            gl::CULL_FACE_MODE => num(state.cull_mode),
            gl::FRONT_FACE => num(state.front_face),
            gl::DEPTH_TEST => GlRet::Bool(state.depth_test),
            gl::DITHER => GlRet::Bool(state.dither),
            gl::STENCIL_TEST => GlRet::Bool(state.stencil_test),
            gl::SCISSOR_TEST => GlRet::Bool(state.scissor_test),
            gl::POLYGON_OFFSET_FILL => GlRet::Bool(state.polygon_offset_fill),
            gl::POLYGON_OFFSET_FACTOR => GlRet::Num(state.polygon_offset_factor as f64),
            gl::POLYGON_OFFSET_UNITS => GlRet::Num(state.polygon_offset_units as f64),
            gl::SAMPLE_ALPHA_TO_COVERAGE => GlRet::Bool(state.sample_alpha_to_coverage),
            gl::SAMPLE_COVERAGE => GlRet::Bool(state.sample_coverage),
            gl::SAMPLE_COVERAGE_VALUE => GlRet::Num(state.sample_coverage_value as f64),
            gl::SAMPLE_COVERAGE_INVERT => GlRet::Bool(state.sample_coverage_invert),
            gl::SAMPLE_BUFFERS => num(if self.antialias { 1 } else { 0 }),
            gl::SAMPLES => num(if self.antialias { 4 } else { 0 }),
            gl::LINE_WIDTH => GlRet::Num(state.line_width as f64),
            gl::ALIASED_LINE_WIDTH_RANGE => GlRet::Nums(vec![1.0, 1.0]),
            gl::ALIASED_POINT_SIZE_RANGE => GlRet::Nums(vec![1.0, 1024.0]),
            gl::GENERATE_MIPMAP_HINT => num(state.generate_mipmap_hint),
            gl::UNPACK_ALIGNMENT => num(state.unpack_alignment),
            gl::PACK_ALIGNMENT => num(state.pack_alignment),
            gl::UNPACK_FLIP_Y_WEBGL => GlRet::Bool(state.unpack_flip_y),
            gl::UNPACK_PREMULTIPLY_ALPHA_WEBGL => {
                GlRet::Bool(state.unpack_premultiply_alpha)
            }
            gl::UNPACK_COLORSPACE_CONVERSION_WEBGL => num(gl::BROWSER_DEFAULT_WEBGL),
            gl::ACTIVE_TEXTURE => num(gl::TEXTURE0 + state.active_texture),
            gl::ARRAY_BUFFER_BINDING => match state.array_buffer {
                Some(id) => GlRet::Num(id as f64),
                None => GlRet::Null,
            },
            gl::ELEMENT_ARRAY_BUFFER_BINDING => match state.element_array_buffer {
                Some(id) => GlRet::Num(id as f64),
                None => GlRet::Null,
            },
            gl::CURRENT_PROGRAM => match state.current_program {
                Some(id) => GlRet::Num(id as f64),
                None => GlRet::Null,
            },
            gl::FRAMEBUFFER_BINDING => match state.framebuffer {
                Some(id) => GlRet::Num(id as f64),
                None => GlRet::Null,
            },
            gl::RENDERBUFFER_BINDING => match state.renderbuffer {
                Some(id) => GlRet::Num(id as f64),
                None => GlRet::Null,
            },
            gl::TEXTURE_BINDING_2D => {
                match state.texture_units[state.active_texture as usize].0 {
                    Some(id) => GlRet::Num(id as f64),
                    None => GlRet::Null,
                }
            }
            gl::TEXTURE_BINDING_CUBE_MAP => {
                match state.texture_units[state.active_texture as usize].1 {
                    Some(id) => GlRet::Num(id as f64),
                    None => GlRet::Null,
                }
            }
            gl::IMPLEMENTATION_COLOR_READ_FORMAT => num(gl::RGBA),
            gl::IMPLEMENTATION_COLOR_READ_TYPE => num(gl::UNSIGNED_BYTE),
            gl::COMPRESSED_TEXTURE_FORMATS => GlRet::Ints(vec![]),
            _ => {
                self.set_error(gl::INVALID_ENUM);
                GlRet::Null
            }
        }
    }
}

/// Whether two leaf paths are elements of the same array
/// (`u_weights[0]` / `u_weights[1]`, `u_lights[0].color` /
/// `u_lights[1].color`).
fn same_array(first: &str, second: &str) -> bool {
    let strip = |path: &str| -> String {
        // Remove the first [n] index.
        if let Some(open) = path.find('[')
            && let Some(close) = path[open..].find(']')
        {
            return format!("{}[]{}", &path[..open], &path[open + close + 1..]);
        }
        path.to_string()
    };
    first != second && strip(first) == strip(second)
}

fn texture_target_face(target: u32) -> (Option<u32>, usize) {
    match target {
        gl::TEXTURE_2D => (Some(gl::TEXTURE_2D), 0),
        gl::TEXTURE_CUBE_MAP_POSITIVE_X..=gl::TEXTURE_CUBE_MAP_NEGATIVE_Z => (
            Some(gl::TEXTURE_CUBE_MAP),
            (target - gl::TEXTURE_CUBE_MAP_POSITIVE_X) as usize,
        ),
        _ => (None, 0),
    }
}

/// The `pixelStorei` unpack state an upload honours.
struct UnpackOpts {
    alignment: u32,
    flip_y: bool,
    premultiply: bool,
}

/// Convert uploaded pixels to RGBA8 top-down rows, honouring
/// unpack alignment, flipY, and premultiplyAlpha.
fn convert_pixels(
    bytes: &[u8],
    width: u32,
    height: u32,
    format: u32,
    ty: u32,
    unpack: UnpackOpts,
) -> Option<Vec<u8>> {
    let UnpackOpts { alignment, flip_y, premultiply } = unpack;
    let components = match format {
        gl::RGBA => 4,
        gl::RGB => 3,
        gl::LUMINANCE_ALPHA => 2,
        gl::LUMINANCE | gl::ALPHA => 1,
        _ => return None,
    };
    let bytes_per_pixel = match ty {
        gl::UNSIGNED_BYTE => components,
        gl::UNSIGNED_SHORT_5_6_5 if format == gl::RGB => 2,
        gl::UNSIGNED_SHORT_4_4_4_4 | gl::UNSIGNED_SHORT_5_5_5_1 if format == gl::RGBA => 2,
        _ => return None,
    };
    let row_bytes = width as usize * bytes_per_pixel;
    let alignment = alignment.max(1) as usize;
    let stride = row_bytes.div_ceil(alignment) * alignment;
    if height > 0 && bytes.len() < stride * (height as usize - 1) + row_bytes {
        return None;
    }
    let mut out = vec![0u8; (width * height * 4) as usize];
    for row in 0..height as usize {
        let src_row = if flip_y {
            height as usize - 1 - row
        } else {
            row
        };
        for col in 0..width as usize {
            let src = src_row * stride + col * bytes_per_pixel;
            let dst = (row * width as usize + col) * 4;
            let (mut r, mut g, mut b, a) = match (format, ty) {
                (gl::RGBA, gl::UNSIGNED_BYTE) => {
                    (bytes[src], bytes[src + 1], bytes[src + 2], bytes[src + 3])
                }
                (gl::RGB, gl::UNSIGNED_BYTE) => (bytes[src], bytes[src + 1], bytes[src + 2], 255),
                (gl::LUMINANCE_ALPHA, _) => (bytes[src], bytes[src], bytes[src], bytes[src + 1]),
                (gl::LUMINANCE, _) => (bytes[src], bytes[src], bytes[src], 255),
                (gl::ALPHA, _) => (0, 0, 0, bytes[src]),
                (gl::RGB, gl::UNSIGNED_SHORT_5_6_5) => {
                    let v = u16::from_le_bytes([bytes[src], bytes[src + 1]]);
                    (
                        ((v >> 11) & 0x1F) as u8 * 255 / 31,
                        ((v >> 5) & 0x3F) as u8 * 255 / 63,
                        (v & 0x1F) as u8 * 255 / 31,
                        255,
                    )
                }
                (gl::RGBA, gl::UNSIGNED_SHORT_4_4_4_4) => {
                    let v = u16::from_le_bytes([bytes[src], bytes[src + 1]]);
                    (
                        ((v >> 12) & 0xF) as u8 * 17,
                        ((v >> 8) & 0xF) as u8 * 17,
                        ((v >> 4) & 0xF) as u8 * 17,
                        (v & 0xF) as u8 * 17,
                    )
                }
                (gl::RGBA, gl::UNSIGNED_SHORT_5_5_5_1) => {
                    let v = u16::from_le_bytes([bytes[src], bytes[src + 1]]);
                    (
                        ((v >> 11) & 0x1F) as u8 * 255 / 31,
                        ((v >> 6) & 0x1F) as u8 * 255 / 31,
                        ((v >> 1) & 0x1F) as u8 * 255 / 31,
                        if v & 1 == 1 { 255 } else { 0 },
                    )
                }
                _ => return None,
            };
            if premultiply && a < 255 {
                r = (r as u32 * a as u32 / 255) as u8;
                g = (g as u32 * a as u32 / 255) as u8;
                b = (b as u32 * a as u32 / 255) as u8;
            }
            out[dst] = r;
            out[dst + 1] = g;
            out[dst + 2] = b;
            out[dst + 3] = a;
        }
    }
    Some(out)
}

/// Box-filter downsample by 2 (mipmap generation).
fn downsample(level: &TexLevel) -> TexLevel {
    let width = (level.width / 2).max(1);
    let height = (level.height / 2).max(1);
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0u32; 4];
            let mut count = 0;
            for dy in 0..2 {
                for dx in 0..2 {
                    let sx = (x * 2 + dx).min(level.width - 1);
                    let sy = (y * 2 + dy).min(level.height - 1);
                    let src = ((sy * level.width + sx) * 4) as usize;
                    for (c, total) in sum.iter_mut().enumerate() {
                        *total += level.rgba[src + c] as u32;
                    }
                    count += 1;
                }
            }
            let dst = ((y * width + x) * 4) as usize;
            for (c, total) in sum.iter().enumerate() {
                rgba[dst + c] = (total / count) as u8;
            }
        }
    }
    TexLevel {
        width,
        height,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(width: u32, height: u32) -> Option<WebGlContext> {
        match WebGlContext::new(width, height, GlContextAttrs::default()) {
            Some(ctx) => Some(ctx),
            None => {
                if std::env::var_os("PLUTO_REQUIRE_GPU").is_some() {
                    panic!(
                        "PLUTO_REQUIRE_GPU is set but no wgpu adapter was found; \
                         set VK_ICD_FILENAMES=/opt/meta-chromium/vk_swiftshader_icd.json"
                    );
                }
                eprintln!("webgl test SKIP — no wgpu adapter");
                None
            }
        }
    }

    fn num(ret: GlRet) -> f64 {
        match ret {
            GlRet::Num(n) => n,
            other => panic!("expected Num, got {other:?}"),
        }
    }

    fn shader(ctx: &mut WebGlContext, ty: u32, source: &str) -> u64 {
        let id = num(ctx.call("createShader", &[GlArg::Num(ty as f64)])) as u64;
        ctx.call(
            "shaderSource",
            &[GlArg::Num(id as f64), GlArg::Str(source.to_string())],
        );
        ctx.call("compileShader", &[GlArg::Num(id as f64)]);
        id
    }

    fn program(ctx: &mut WebGlContext, vs: &str, fs: &str) -> u64 {
        let vs_id = shader(ctx, gl::VERTEX_SHADER, vs);
        let fs_id = shader(ctx, gl::FRAGMENT_SHADER, fs);
        for (id, stage) in [(vs_id, "vertex"), (fs_id, "fragment")] {
            let ok = ctx.call(
                "getShaderParameter",
                &[GlArg::Num(id as f64), GlArg::Num(gl::COMPILE_STATUS as f64)],
            );
            assert_eq!(
                ok,
                GlRet::Bool(true),
                "{stage} shader failed: {:?}",
                ctx.call("getShaderInfoLog", &[GlArg::Num(id as f64)])
            );
        }
        let program = num(ctx.call("createProgram", &[])) as u64;
        ctx.call(
            "attachShader",
            &[GlArg::Num(program as f64), GlArg::Num(vs_id as f64)],
        );
        ctx.call(
            "attachShader",
            &[GlArg::Num(program as f64), GlArg::Num(fs_id as f64)],
        );
        ctx.call("linkProgram", &[GlArg::Num(program as f64)]);
        let linked = ctx.call(
            "getProgramParameter",
            &[
                GlArg::Num(program as f64),
                GlArg::Num(gl::LINK_STATUS as f64),
            ],
        );
        assert_eq!(
            linked,
            GlRet::Bool(true),
            "link failed: {:?}",
            ctx.call("getProgramInfoLog", &[GlArg::Num(program as f64)])
        );
        ctx.call("useProgram", &[GlArg::Num(program as f64)]);
        program
    }

    fn buffer(ctx: &mut WebGlContext, target: u32, bytes: Vec<u8>) -> u64 {
        let id = num(ctx.call("createBuffer", &[])) as u64;
        ctx.call(
            "bindBuffer",
            &[GlArg::Num(target as f64), GlArg::Num(id as f64)],
        );
        ctx.call(
            "bufferData",
            &[
                GlArg::Num(target as f64),
                GlArg::Bytes(bytes),
                GlArg::Num(gl::STATIC_DRAW as f64),
            ],
        );
        id
    }

    fn read_pixel(ctx: &mut WebGlContext, x: i32, y: i32) -> [u8; 4] {
        match ctx.call(
            "readPixels",
            &[
                GlArg::Num(x as f64),
                GlArg::Num(y as f64),
                GlArg::Num(1.0),
                GlArg::Num(1.0),
                GlArg::Num(gl::RGBA as f64),
                GlArg::Num(gl::UNSIGNED_BYTE as f64),
            ],
        ) {
            GlRet::Bytes(bytes) => [bytes[0], bytes[1], bytes[2], bytes[3]],
            other => panic!("readPixels: {other:?}"),
        }
    }

    const VS_COLOR: &str = "attribute vec2 pos; attribute vec3 color; \
        varying vec3 v_color; uniform vec2 u_offset; \
        void main() { v_color = color; gl_Position = vec4(pos + u_offset, 0.0, 1.0); }";
    const FS_COLOR: &str = "precision mediump float; varying vec3 v_color; \
        void main() { gl_FragColor = vec4(v_color, 1.0); }";

    #[test]
    fn triangle_renders_and_reads_back() {
        let Some(mut ctx) = context(64, 64) else { return };
        let program = program(&mut ctx, VS_COLOR, FS_COLOR);
        // Full-screen triangle, red at every vertex.
        let positions: Vec<f32> = vec![-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];
        let colors: Vec<f32> = vec![1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        buffer(
            &mut ctx,
            gl::ARRAY_BUFFER,
            bytemuck::cast_slice(&positions).to_vec(),
        );
        let pos_loc = num(ctx.call(
            "getAttribLocation",
            &[GlArg::Num(program as f64), GlArg::Str("pos".into())],
        )) as u32;
        ctx.call(
            "vertexAttribPointer",
            &[
                GlArg::Num(pos_loc as f64),
                GlArg::Num(2.0),
                GlArg::Num(gl::FLOAT as f64),
                GlArg::Bool(false),
                GlArg::Num(0.0),
                GlArg::Num(0.0),
            ],
        );
        ctx.call("enableVertexAttribArray", &[GlArg::Num(pos_loc as f64)]);
        buffer(
            &mut ctx,
            gl::ARRAY_BUFFER,
            bytemuck::cast_slice(&colors).to_vec(),
        );
        let color_loc = num(ctx.call(
            "getAttribLocation",
            &[GlArg::Num(program as f64), GlArg::Str("color".into())],
        )) as u32;
        ctx.call(
            "vertexAttribPointer",
            &[
                GlArg::Num(color_loc as f64),
                GlArg::Num(3.0),
                GlArg::Num(gl::FLOAT as f64),
                GlArg::Bool(false),
                GlArg::Num(0.0),
                GlArg::Num(0.0),
            ],
        );
        ctx.call("enableVertexAttribArray", &[GlArg::Num(color_loc as f64)]);
        let offset_loc = num(ctx.call(
            "getUniformLocation",
            &[GlArg::Num(program as f64), GlArg::Str("u_offset".into())],
        ));
        ctx.call(
            "uniform",
            &[
                GlArg::Num(program as f64),
                GlArg::Num(offset_loc),
                GlArg::Str("f".into()),
                GlArg::Nums(vec![0.0, 0.0]),
            ],
        );
        ctx.call(
            "clearColor",
            &[
                GlArg::Num(0.0),
                GlArg::Num(0.0),
                GlArg::Num(1.0),
                GlArg::Num(1.0),
            ],
        );
        ctx.call("clear", &[GlArg::Num(0x4000 as f64)]);
        ctx.call(
            "drawArrays",
            &[
                GlArg::Num(gl::TRIANGLES as f64),
                GlArg::Num(0.0),
                GlArg::Num(3.0),
            ],
        );
        assert_eq!(num(ctx.call("getError", &[])), 0.0);
        assert_eq!(read_pixel(&mut ctx, 32, 32), [255, 0, 0, 255]);
        // Bitmap (compositing path) is top-down red too.
        let bitmap = ctx.take_bitmap();
        assert_eq!(&bitmap.rgba[..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn textured_quad_and_depth_ordering() {
        let Some(mut ctx) = context(64, 64) else { return };
        let program = program(
            &mut ctx,
            "attribute vec2 pos; attribute vec2 uv; varying vec2 v_uv; \
             uniform float u_z; \
             void main() { v_uv = uv; gl_Position = vec4(pos, u_z, 1.0); }",
            "precision mediump float; varying vec2 v_uv; uniform sampler2D tex; \
             void main() { gl_FragColor = texture2D(tex, v_uv); }",
        );
        // 2x2 texture: red green / blue white (top row first).
        let texture = num(ctx.call("createTexture", &[])) as u64;
        ctx.call(
            "bindTexture",
            &[GlArg::Num(gl::TEXTURE_2D as f64), GlArg::Num(texture as f64)],
        );
        ctx.call(
            "texParameteri",
            &[
                GlArg::Num(gl::TEXTURE_2D as f64),
                GlArg::Num(gl::TEXTURE_MIN_FILTER as f64),
                GlArg::Num(gl::NEAREST as f64),
            ],
        );
        ctx.call(
            "texParameteri",
            &[
                GlArg::Num(gl::TEXTURE_2D as f64),
                GlArg::Num(gl::TEXTURE_MAG_FILTER as f64),
                GlArg::Num(gl::NEAREST as f64),
            ],
        );
        ctx.call(
            "pixelStorei",
            &[
                GlArg::Num(gl::UNPACK_FLIP_Y_WEBGL as f64),
                GlArg::Bool(true),
            ],
        );
        ctx.call(
            "texImage2D",
            &[
                GlArg::Num(gl::TEXTURE_2D as f64),
                GlArg::Num(0.0),
                GlArg::Num(gl::RGBA as f64),
                GlArg::Num(2.0),
                GlArg::Num(2.0),
                GlArg::Num(0.0),
                GlArg::Num(gl::RGBA as f64),
                GlArg::Num(gl::UNSIGNED_BYTE as f64),
                GlArg::Bytes(vec![
                    255, 0, 0, 255, 0, 255, 0, 255, // top: red green
                    0, 0, 255, 255, 255, 255, 255, 255, // bottom: blue white
                ]),
            ],
        );
        let tex_loc = num(ctx.call(
            "getUniformLocation",
            &[GlArg::Num(program as f64), GlArg::Str("tex".into())],
        ));
        ctx.call(
            "uniform",
            &[
                GlArg::Num(program as f64),
                GlArg::Num(tex_loc),
                GlArg::Str("i".into()),
                GlArg::Ints(vec![0]),
            ],
        );
        // Quad via drawElements.
        let verts: Vec<f32> = vec![
            -1.0, -1.0, 0.0, 0.0, //
            1.0, -1.0, 1.0, 0.0, //
            1.0, 1.0, 1.0, 1.0, //
            -1.0, 1.0, 0.0, 1.0,
        ];
        buffer(
            &mut ctx,
            gl::ARRAY_BUFFER,
            bytemuck::cast_slice(&verts).to_vec(),
        );
        for (name, size, offset) in [("pos", 2, 0), ("uv", 2, 8)] {
            let loc = num(ctx.call(
                "getAttribLocation",
                &[GlArg::Num(program as f64), GlArg::Str(name.into())],
            ));
            ctx.call(
                "vertexAttribPointer",
                &[
                    GlArg::Num(loc),
                    GlArg::Num(size as f64),
                    GlArg::Num(gl::FLOAT as f64),
                    GlArg::Bool(false),
                    GlArg::Num(16.0),
                    GlArg::Num(offset as f64),
                ],
            );
            ctx.call("enableVertexAttribArray", &[GlArg::Num(loc)]);
        }
        buffer(
            &mut ctx,
            gl::ELEMENT_ARRAY_BUFFER,
            bytemuck::cast_slice(&[0u16, 1, 2, 0, 2, 3]).to_vec(),
        );
        let z_loc = num(ctx.call(
            "getUniformLocation",
            &[GlArg::Num(program as f64), GlArg::Str("u_z".into())],
        ));
        ctx.call("enable", &[GlArg::Num(gl::DEPTH_TEST as f64)]);
        ctx.call(
            "clearColor",
            &[
                GlArg::Num(0.0),
                GlArg::Num(0.0),
                GlArg::Num(0.0),
                GlArg::Num(1.0),
            ],
        );
        ctx.call("clear", &[GlArg::Num((0x4000 | 0x0100) as f64)]);
        // Far quad first (z=0.5), then near quad (z=-0.5) drawn
        // over it; then far again — depth must reject the third.
        for z in [0.5, -0.5, 0.5] {
            ctx.call(
                "uniform",
                &[
                    GlArg::Num(program as f64),
                    GlArg::Num(z_loc),
                    GlArg::Str("f".into()),
                    GlArg::Nums(vec![z]),
                ],
            );
            ctx.call(
                "drawElements",
                &[
                    GlArg::Num(gl::TRIANGLES as f64),
                    GlArg::Num(6.0),
                    GlArg::Num(gl::UNSIGNED_SHORT as f64),
                    GlArg::Num(0.0),
                ],
            );
        }
        assert_eq!(num(ctx.call("getError", &[])), 0.0);
        // GL coords: (8, 56) is top-left quadrant → red (flipY).
        assert_eq!(read_pixel(&mut ctx, 8, 56), [255, 0, 0, 255]);
        assert_eq!(read_pixel(&mut ctx, 56, 56), [0, 255, 0, 255]);
        assert_eq!(read_pixel(&mut ctx, 8, 8), [0, 0, 255, 255]);
        assert_eq!(read_pixel(&mut ctx, 56, 8), [255, 255, 255, 255]);
    }

    #[test]
    fn framebuffer_render_and_readback() {
        let Some(mut ctx) = context(32, 32) else { return };
        // Render green into an FBO texture, then sample it to the
        // default framebuffer.
        let fbo_texture = num(ctx.call("createTexture", &[])) as u64;
        ctx.call(
            "bindTexture",
            &[
                GlArg::Num(gl::TEXTURE_2D as f64),
                GlArg::Num(fbo_texture as f64),
            ],
        );
        ctx.call(
            "texParameteri",
            &[
                GlArg::Num(gl::TEXTURE_2D as f64),
                GlArg::Num(gl::TEXTURE_MIN_FILTER as f64),
                GlArg::Num(gl::NEAREST as f64),
            ],
        );
        ctx.call(
            "texImage2D",
            &[
                GlArg::Num(gl::TEXTURE_2D as f64),
                GlArg::Num(0.0),
                GlArg::Num(gl::RGBA as f64),
                GlArg::Num(16.0),
                GlArg::Num(16.0),
                GlArg::Num(0.0),
                GlArg::Num(gl::RGBA as f64),
                GlArg::Num(gl::UNSIGNED_BYTE as f64),
                GlArg::Null,
            ],
        );
        let fbo = num(ctx.call("createFramebuffer", &[])) as u64;
        ctx.call(
            "bindFramebuffer",
            &[GlArg::Num(gl::FRAMEBUFFER as f64), GlArg::Num(fbo as f64)],
        );
        ctx.call(
            "framebufferTexture2D",
            &[
                GlArg::Num(gl::FRAMEBUFFER as f64),
                GlArg::Num(gl::COLOR_ATTACHMENT0 as f64),
                GlArg::Num(gl::TEXTURE_2D as f64),
                GlArg::Num(fbo_texture as f64),
                GlArg::Num(0.0),
            ],
        );
        assert_eq!(
            num(ctx.call(
                "checkFramebufferStatus",
                &[GlArg::Num(gl::FRAMEBUFFER as f64)]
            )),
            gl::FRAMEBUFFER_COMPLETE as f64
        );
        ctx.call(
            "viewport",
            &[
                GlArg::Num(0.0),
                GlArg::Num(0.0),
                GlArg::Num(16.0),
                GlArg::Num(16.0),
            ],
        );
        ctx.call(
            "clearColor",
            &[
                GlArg::Num(0.0),
                GlArg::Num(1.0),
                GlArg::Num(0.0),
                GlArg::Num(1.0),
            ],
        );
        ctx.call("clear", &[GlArg::Num(0x4000 as f64)]);
        assert_eq!(read_pixel(&mut ctx, 8, 8), [0, 255, 0, 255]);
        // Back to default framebuffer, sample the FBO texture.
        ctx.call(
            "bindFramebuffer",
            &[GlArg::Num(gl::FRAMEBUFFER as f64), GlArg::Null],
        );
        ctx.call(
            "viewport",
            &[
                GlArg::Num(0.0),
                GlArg::Num(0.0),
                GlArg::Num(32.0),
                GlArg::Num(32.0),
            ],
        );
        let program = program(
            &mut ctx,
            "attribute vec2 pos; varying vec2 v_uv; \
             void main() { v_uv = pos * 0.5 + 0.5; gl_Position = vec4(pos, 0.0, 1.0); }",
            "precision mediump float; varying vec2 v_uv; uniform sampler2D tex; \
             void main() { gl_FragColor = texture2D(tex, v_uv); }",
        );
        let verts: Vec<f32> = vec![-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];
        buffer(
            &mut ctx,
            gl::ARRAY_BUFFER,
            bytemuck::cast_slice(&verts).to_vec(),
        );
        let loc = num(ctx.call(
            "getAttribLocation",
            &[GlArg::Num(program as f64), GlArg::Str("pos".into())],
        ));
        ctx.call(
            "vertexAttribPointer",
            &[
                GlArg::Num(loc),
                GlArg::Num(2.0),
                GlArg::Num(gl::FLOAT as f64),
                GlArg::Bool(false),
                GlArg::Num(0.0),
                GlArg::Num(0.0),
            ],
        );
        ctx.call("enableVertexAttribArray", &[GlArg::Num(loc)]);
        ctx.call(
            "drawArrays",
            &[
                GlArg::Num(gl::TRIANGLES as f64),
                GlArg::Num(0.0),
                GlArg::Num(3.0),
            ],
        );
        assert_eq!(num(ctx.call("getError", &[])), 0.0);
        assert_eq!(read_pixel(&mut ctx, 16, 16), [0, 255, 0, 255]);
    }

    #[test]
    fn shader_compile_error_surfaces_in_info_log() {
        let Some(mut ctx) = context(16, 16) else { return };
        let id = shader(
            &mut ctx,
            gl::FRAGMENT_SHADER,
            "precision mediump float; void main() { gl_FragColor = vec4(nope); }",
        );
        assert_eq!(
            ctx.call(
                "getShaderParameter",
                &[GlArg::Num(id as f64), GlArg::Num(gl::COMPILE_STATUS as f64)]
            ),
            GlRet::Bool(false)
        );
        match ctx.call("getShaderInfoLog", &[GlArg::Num(id as f64)]) {
            GlRet::Str(log) => assert!(log.contains("ERROR"), "log: {log}"),
            other => panic!("info log: {other:?}"),
        }
    }
}
