//! GLSL ES 1.00 → GLSL 450 translation for WebGL (record 170).
//!
//! Page shaders arrive as GLSL ES 1.00 (`attribute` / `varying` /
//! `texture2D` / `gl_FragColor`). Naga's GLSL frontend — the shader
//! compiler wgpu already ships — speaks desktop GLSL 450 with
//! explicit `layout(location=…)` / `layout(set=…, binding=…)`, and
//! rejects ES outright (verified 2026-12-12: `attribute` is an
//! invalid token, `#version 300 es` an invalid version). So this
//! module rewrites the page shader into the 450 shape naga accepts,
//! and naga does the real parsing, type checking, and validation —
//! compile errors are naga's, surfaced through `getShaderInfoLog`,
//! never faked.
//!
//! The rewrite, in order:
//!
//! 1. Preprocessor: `#version` must be absent or `100` (a WebGL 1.0
//!    context); `#extension` lines are checked (only
//!    `GL_OES_standard_derivatives`, and only once the page enabled
//!    it via `getExtension`) and dropped. Other directives
//!    (`#define`, `#ifdef`, …) pass through to naga's preprocessor.
//!    Because replacements run on the unexpanded text, an
//!    `attribute`/`varying`/`uniform` declaration produced by a
//!    macro is NOT seen by the declaration collector and will fail
//!    in naga with a real error — stated, not hidden.
//! 2. Top-level declarations are collected and removed from the
//!    body: `attribute`s, `varying`s, sampler `uniform`s, and plain
//!    `uniform`s. Struct definitions are hoisted above everything.
//! 3. The header re-emits them in 450 form: attributes/varyings
//!    with explicit locations, plain uniforms merged into one
//!    `layout(std140, set=0, binding=0)` block (so a program with
//!    thirty uniforms still costs ONE uniform buffer — the
//!    per-uniform-binding shape would hit
//!    `max_uniform_buffers_per_shader_stage`, 15 on SwiftShader),
//!    and each sampler split into a `texture2D`/`textureCube` +
//!    `sampler` pair in set 1 (naga has no combined samplers).
//! 4. Body tokens: `texture2D`→`texture` (with the sampler
//!    argument rewritten to the split pair), `gl_FragColor`→a
//!    declared `out`, precision qualifiers stripped, and
//!    identifiers that are legal ES 1.00 but reserved in 450
//!    (`filter`, `sample`, `smooth`, …) renamed consistently.
//!
//! Locations/bindings are assigned by the caller: `compileShader`
//! translates with provisional assignments to validate, `linkProgram`
//! re-translates both stages with the final merged assignments
//! (canonical uniform block shared by both stages, varying
//! locations matched by name, `bindAttribLocation` honoured).

use std::collections::HashMap;

/// Which stage a shader is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// One collected top-level declaration (`attribute vec3 pos;`,
/// `uniform float weights[4];`, …).
#[derive(Debug, Clone, PartialEq)]
pub struct Decl {
    pub name: String,
    /// GLSL type name as written (`vec3`, `mat4`, `sampler2D`, or a
    /// user struct name).
    pub ty: String,
    /// Array length, when declared `name[N]`.
    pub array: Option<u32>,
    /// Numeric initializer values (`uniform float u = 1.0;`), when
    /// the initializer was a plain number / constructor of numbers.
    pub init: Option<Vec<f64>>,
}

/// A user struct definition, parsed for uniform layout.
#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<Decl>,
}

/// A parsed page shader: collected declarations plus the body with
/// those declarations removed (ready for [`translate`]).
#[derive(Debug, Clone)]
pub struct ParsedShader {
    pub stage: Stage,
    pub attributes: Vec<Decl>,
    pub varyings: Vec<Decl>,
    /// Non-sampler uniforms (go into the std140 block).
    pub uniforms: Vec<Decl>,
    /// Sampler uniforms (`sampler2D` / `samplerCube`).
    pub samplers: Vec<Decl>,
    pub structs: Vec<StructDef>,
    /// Struct definition source, hoisted verbatim.
    struct_source: Vec<String>,
    /// Body source (declarations removed, tokens not yet rewritten).
    body: String,
    /// Whether the fragment body writes `gl_FragColor`.
    pub uses_frag_color: bool,
}

/// Assignments the caller makes at link time (or provisionally at
/// compile time).
pub struct TranslateOpts<'a> {
    /// Attribute name → location.
    pub attrib_locations: &'a HashMap<String, u32>,
    /// Varying name → base location.
    pub varying_locations: &'a HashMap<String, u32>,
    /// The canonical uniform block members (merged across stages).
    pub uniform_block: &'a [Decl],
    /// Sampler name → set-1 binding of its texture (the sampler
    /// object sits at binding+1). Array samplers expand to
    /// consecutive pairs from this base.
    pub sampler_bindings: &'a HashMap<String, u32>,
    /// Emit the fragment `out` (false when rendering to a
    /// depth-only framebuffer, where a colour output has nowhere
    /// to go).
    pub frag_out: bool,
}

/// Identifiers legal in GLSL ES 1.00 but reserved words / qualifiers
/// in desktop GLSL 450. Renamed with a `pluto_` prefix everywhere
/// they appear as whole tokens.
const RESERVED_450: &[&str] = &[
    "active", "asm", "binding", "buffer", "class", "coherent", "common", "compute", "demote",
    "enum", "extern", "external", "filter", "fixed", "flat", "goto", "half", "image", "inline",
    "input", "interface", "layout", "location", "long", "namespace", "noinline", "noperspective",
    "output", "partition", "patch", "precise", "public", "readonly", "restrict", "row_major",
    "sample", "set", "shared", "short", "smooth", "static", "subroutine", "superp", "template",
    "this", "typedef", "union", "unsigned", "using", "volatile", "writeonly",
];

const TEXTURE_FUNCS: &[(&str, &str)] = &[
    ("texture2D", "texture"),
    ("textureCube", "texture"),
    ("texture2DProj", "textureProj"),
    ("texture2DLodEXT", "textureLod"),
    ("texture2DProjLodEXT", "textureProjLod"),
    ("textureCubeLodEXT", "textureLod"),
];

/// Parse a page shader. `derivatives_enabled` is whether the page
/// enabled `OES_standard_derivatives` on this context. Errors are
/// info-log text.
pub fn parse_shader(
    stage: Stage,
    source: &str,
    derivatives_enabled: bool,
) -> Result<ParsedShader, String> {
    let stripped = strip_comments(source);
    let mut body_lines: Vec<String> = Vec::new();
    let mut derivatives_used = false;
    for line in stripped.lines() {
        let trimmed = line.trim_start();
        if let Some(directive) = trimmed.strip_prefix('#') {
            let directive = directive.trim_start();
            if let Some(rest) = directive.strip_prefix("version") {
                let version = rest.trim();
                if version != "100" {
                    return Err(format!(
                        "ERROR: #version {version} is not supported in a WebGL 1.0 context \
                         (GLSL ES 1.00 shaders only)"
                    ));
                }
                continue;
            }
            if let Some(rest) = directive.strip_prefix("extension") {
                let name = rest
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .trim();
                match name {
                    "GL_OES_standard_derivatives" => {
                        if !derivatives_enabled {
                            return Err(
                                "ERROR: GL_OES_standard_derivatives is not enabled; \
                                 call getExtension('OES_standard_derivatives') first"
                                    .to_string(),
                            );
                        }
                        derivatives_used = true;
                    }
                    "all" => {
                        return Err(
                            "ERROR: '#extension all' is not supported in WebGL".to_string()
                        );
                    }
                    other => {
                        return Err(format!(
                            "ERROR: extension '{other}' is not supported in this WebGL context"
                        ));
                    }
                }
                continue;
            }
            // #define / #ifdef / #endif / … pass through to naga's
            // preprocessor unchanged.
            body_lines.push(line.to_string());
            continue;
        }
        body_lines.push(line.to_string());
    }
    let text = body_lines.join("\n");

    if stage == Stage::Fragment
        && !derivatives_enabled
        && !derivatives_used
        && ["dFdx", "dFdy", "fwidth"]
            .iter()
            .any(|f| contains_token(&text, f))
    {
        return Err(
            "ERROR: dFdx/dFdy/fwidth require OES_standard_derivatives; \
             call getExtension('OES_standard_derivatives') first"
                .to_string(),
        );
    }
    if contains_token(&text, "gl_FragData") {
        return Err(
            "ERROR: gl_FragData is not supported (no multiple render targets)".to_string(),
        );
    }

    // Split the top level into statements / definitions.
    let mut parsed = ParsedShader {
        stage,
        attributes: Vec::new(),
        varyings: Vec::new(),
        uniforms: Vec::new(),
        samplers: Vec::new(),
        structs: Vec::new(),
        struct_source: Vec::new(),
        body: String::new(),
        uses_frag_color: contains_token(&text, "gl_FragColor"),
    };
    let mut const_ints: HashMap<String, u32> = HashMap::new();
    let mut body = String::new();
    for chunk in split_top_level(&text) {
        let trimmed = chunk.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            body.push_str(&chunk);
            body.push('\n');
            continue;
        }
        // Struct definition, possibly with declarators after the
        // closing brace (`struct S { … } s;` / `uniform struct …`).
        if let Some(struct_def) = parse_struct_chunk(trimmed, &const_ints) {
            parsed.struct_source.push(struct_def.source);
            if let Some(def) = struct_def.def {
                parsed.structs.push(def);
            }
            for decl in struct_def.decls {
                push_decl(&mut parsed, decl.0, decl.1);
            }
            continue;
        }
        if trimmed.ends_with(';') && !trimmed.contains('{') {
            match classify_declaration(trimmed, &const_ints) {
                DeclKind::Collected(kind, decls) => {
                    for decl in decls {
                        push_decl(&mut parsed, kind, decl);
                    }
                    continue;
                }
                DeclKind::ConstInt(name, value) => {
                    const_ints.insert(name, value);
                    body.push_str(&chunk);
                    body.push('\n');
                    continue;
                }
                DeclKind::Keep => {}
            }
        }
        body.push_str(&chunk);
        body.push('\n');
    }
    parsed.body = body;
    Ok(parsed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclKindTag {
    Attribute,
    Varying,
    Uniform,
    Sampler,
}

enum DeclKind {
    Collected(DeclKindTag, Vec<Decl>),
    ConstInt(String, u32),
    Keep,
}

fn push_decl(parsed: &mut ParsedShader, kind: DeclKindTag, decl: Decl) {
    let list = match kind {
        DeclKindTag::Attribute => &mut parsed.attributes,
        DeclKindTag::Varying => &mut parsed.varyings,
        DeclKindTag::Uniform => &mut parsed.uniforms,
        DeclKindTag::Sampler => &mut parsed.samplers,
    };
    // A redeclaration replaces (GLSL would error; naga never sees
    // the duplicate because we removed both — keep the last so the
    // header stays valid; the duplicate itself is not diagnosed).
    if let Some(existing) = list.iter_mut().find(|d| d.name == decl.name) {
        *existing = decl;
    } else {
        list.push(decl);
    }
}

/// Translate a parsed shader to GLSL 450 with the given assignments.
pub fn translate(parsed: &ParsedShader, opts: &TranslateOpts) -> Result<String, String> {
    let mut out = String::from("#version 450\n");
    // Builtin constants GLSL ES 1.00 predefines.
    out.push_str(
        "const int gl_MaxVertexAttribs = 16;\n\
         const int gl_MaxVertexUniformVectors = 224;\n\
         const int gl_MaxVaryingVectors = 15;\n\
         const int gl_MaxVertexTextureImageUnits = 16;\n\
         const int gl_MaxCombinedTextureImageUnits = 32;\n\
         const int gl_MaxTextureImageUnits = 16;\n\
         const int gl_MaxFragmentUniformVectors = 224;\n\
         const int gl_MaxDrawBuffers = 1;\n",
    );
    for source in &parsed.struct_source {
        out.push_str(source);
        out.push('\n');
    }
    if parsed.stage == Stage::Vertex {
        for attr in &parsed.attributes {
            let location = opts.attrib_locations.get(&attr.name).copied().unwrap_or(0);
            out.push_str(&format!(
                "layout(location={location}) in {} {};\n",
                gl_name(&attr.ty),
                gl_name(&attr.name)
            ));
        }
    }
    for varying in &parsed.varyings {
        let location = opts
            .varying_locations
            .get(&varying.name)
            .copied()
            .unwrap_or(0);
        let direction = match parsed.stage {
            Stage::Vertex => "out",
            Stage::Fragment => "in",
        };
        let array = match varying.array {
            Some(n) => format!("[{n}]"),
            None => String::new(),
        };
        out.push_str(&format!(
            "layout(location={location}) {direction} {} {}{array};\n",
            gl_name(&varying.ty),
            gl_name(&varying.name)
        ));
    }
    if !opts.uniform_block.is_empty() {
        out.push_str("layout(std140, set=0, binding=0) uniform PlutoUniforms {\n");
        for uniform in opts.uniform_block {
            let array = match uniform.array {
                Some(n) => format!("[{n}]"),
                None => String::new(),
            };
            out.push_str(&format!(
                "    {} {}{array};\n",
                gl_name(&uniform.ty),
                gl_name(&uniform.name)
            ));
        }
        out.push_str("};\n");
    }
    for sampler in &parsed.samplers {
        let base = opts.sampler_bindings.get(&sampler.name).copied().unwrap_or(0);
        let texture_ty = if sampler.ty == "samplerCube" {
            "textureCube"
        } else {
            "texture2D"
        };
        let count = sampler.array.unwrap_or(1);
        for i in 0..count {
            let name = gl_name(&sampler_element_name(sampler, i));
            let binding = base + i * 2;
            out.push_str(&format!(
                "layout(set=1, binding={binding}) uniform {texture_ty} {name};\n\
                 layout(set=1, binding={}) uniform sampler {name}_sampler;\n",
                binding + 1
            ));
        }
    }
    if parsed.stage == Stage::Fragment {
        if opts.frag_out {
            out.push_str("layout(location=0) out vec4 pluto_frag_color;\n");
        } else {
            out.push_str("vec4 pluto_frag_color;\n");
        }
    }
    out.push_str(&rewrite_body(parsed)?);
    Ok(out)
}

/// The GLSL name of sampler element `i` (arrays expand to
/// `name_0`, `name_1`, …).
pub fn sampler_element_name(sampler: &Decl, i: u32) -> String {
    if sampler.array.is_some() {
        format!("{}_{i}", sampler.name)
    } else {
        sampler.name.clone()
    }
}

/// Rewrite body tokens: texture functions + sampler arguments,
/// `gl_FragColor`, precision qualifiers, reserved identifiers.
fn rewrite_body(parsed: &ParsedShader) -> Result<String, String> {
    let sampler_names: HashMap<&str, &Decl> = parsed
        .samplers
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    let src = &parsed.body;
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '#' {
            // Preprocessor line: copy verbatim to end of line.
            let end = src[i..].find('\n').map(|p| i + p).unwrap_or(src.len());
            out.push_str(&src[i..end]);
            i = end;
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < bytes.len() && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] == b'_')
            {
                i += 1;
            }
            let ident = &src[start..i];
            // Texture function call?
            if let Some((_, replacement)) = TEXTURE_FUNCS.iter().find(|(from, _)| *from == ident) {
                // Skip whitespace to the '('.
                let mut j = i;
                while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    // Find the first argument (to the top-level
                    // comma or closing paren).
                    let arg_start = j + 1;
                    let mut depth = 0i32;
                    let mut k = arg_start;
                    while k < bytes.len() {
                        match bytes[k] {
                            b'(' | b'[' => depth += 1,
                            b')' | b']' => {
                                if depth == 0 {
                                    break;
                                }
                                depth -= 1;
                            }
                            b',' if depth == 0 => break,
                            _ => {}
                        }
                        k += 1;
                    }
                    let first_arg = src[arg_start..k].trim();
                    let rewritten = rewrite_sampler_arg(first_arg, &sampler_names)?;
                    out.push_str(replacement);
                    out.push('(');
                    out.push_str(&rewritten);
                    i = k;
                    continue;
                }
            }
            match ident {
                "gl_FragColor" => out.push_str("pluto_frag_color"),
                "gl_FragDepthEXT" => out.push_str("gl_FragDepth"),
                "highp" | "mediump" | "lowp" | "invariant" => {
                    // Precision / invariant qualifiers: desktop
                    // GLSL 450 has no use for them. (A standalone
                    // `precision mediump float;` statement keeps
                    // its qualifier — see below.)
                    if out.trim_end().ends_with("precision") {
                        out.push_str(ident);
                    }
                }
                _ if RESERVED_450.contains(&ident) => {
                    out.push_str("pluto_");
                    out.push_str(ident);
                }
                _ => out.push_str(ident),
            }
            continue;
        }
        // Copy one UTF-8 char.
        let ch_len = src[i..].chars().next().map(|ch| ch.len_utf8()).unwrap_or(1);
        out.push_str(&src[i..i + ch_len]);
        i += ch_len;
    }
    Ok(out)
}

/// Rewrite a texture call's first argument: a sampler name (or
/// literal-indexed sampler array element) becomes the split pair
/// constructor `sampler2D(name, name_sampler)`. Anything else
/// (a sampler passed as a function parameter) is passed through —
/// naga will reject it with a real error, since split pairs cannot
/// be function parameters in this translation.
fn rewrite_sampler_arg(
    arg: &str,
    samplers: &HashMap<&str, &Decl>,
) -> Result<String, String> {
    if let Some(decl) = samplers.get(arg) {
        if decl.array.is_some() {
            return Err(format!(
                "ERROR: sampler array '{arg}' must be indexed with a constant"
            ));
        }
        let ctor = if decl.ty == "samplerCube" {
            "samplerCube"
        } else {
            "sampler2D"
        };
        let name = gl_name(arg);
        return Ok(format!("{ctor}({name}, {name}_sampler)"));
    }
    // name[literal]
    if let Some(open) = arg.find('[')
        && arg.ends_with(']')
    {
        let name = arg[..open].trim();
        let index = arg[open + 1..arg.len() - 1].trim();
        if let Some(decl) = samplers.get(name) {
            let Ok(i) = index.parse::<u32>() else {
                return Err(format!(
                    "ERROR: sampler array '{name}' indexed by a non-constant \
                     expression is not supported"
                ));
            };
            let element = gl_name(&sampler_element_name(decl, i));
            let ctor = if decl.ty == "samplerCube" {
                "samplerCube"
            } else {
                "sampler2D"
            };
            return Ok(format!("{ctor}({element}, {element}_sampler)"));
        }
    }
    Ok(arg.to_string())
}

/// Strip `//` and `/* */` comments, preserving newlines (so line
/// numbers in naga's errors still match the page shader roughly).
fn strip_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
        } else {
            let ch_len = source[i..]
                .chars()
                .next()
                .map(|ch| ch.len_utf8())
                .unwrap_or(1);
            out.push_str(&source[i..i + ch_len]);
            i += ch_len;
        }
    }
    out
}

/// Split source into top-level chunks: each ends at a `;` at brace
/// depth 0, at the `}` closing a top-level block, or at a
/// preprocessor line.
fn split_top_level(text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'#' if depth == 0 && (i == 0 || bytes[i - 1] == b'\n') => {
                if start < i {
                    chunks.push(text[start..i].to_string());
                }
                let end = text[i..].find('\n').map(|p| i + p + 1).unwrap_or(text.len());
                chunks.push(text[i..end].to_string());
                i = end;
                start = i;
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    // Chunk may continue to a ';' (struct
                    // declarators) — look ahead.
                    let mut j = i + 1;
                    while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] != b';' {
                        // Could be `} name;` or `} name, name2;`:
                        // scan to the ';' if no '{' intervenes.
                        let mut k = j;
                        let mut is_decl = false;
                        while k < bytes.len() {
                            match bytes[k] {
                                b';' => {
                                    is_decl = true;
                                    break;
                                }
                                b'{' | b'(' => break,
                                _ => k += 1,
                            }
                        }
                        if is_decl {
                            chunks.push(text[start..=k].to_string());
                            i = k + 1;
                            start = i;
                            continue;
                        }
                    } else if j < bytes.len() {
                        chunks.push(text[start..=j].to_string());
                        i = j + 1;
                        start = i;
                        continue;
                    }
                    chunks.push(text[start..=i].to_string());
                    i += 1;
                    start = i;
                    continue;
                }
            }
            b';' if depth == 0 => {
                chunks.push(text[start..=i].to_string());
                i += 1;
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    if start < text.len() {
        chunks.push(text[start..].to_string());
    }
    chunks
}

struct StructChunk {
    source: String,
    def: Option<StructDef>,
    decls: Vec<(DeclKindTag, Decl)>,
}

/// Parse a chunk that defines a struct (optionally declaring
/// variables of it). Returns None when the chunk is not a struct
/// definition.
fn parse_struct_chunk(chunk: &str, const_ints: &HashMap<String, u32>) -> Option<StructChunk> {
    let tokens = tokenize(chunk);
    // Find `struct` at the start (after an optional qualifier).
    let mut idx = 0;
    let mut qualifier = None;
    if matches!(tokens.first().map(|s| s.as_str()), Some("uniform" | "varying" | "attribute")) {
        qualifier = Some(tokens[0].clone());
        idx = 1;
    }
    if tokens.get(idx).map(|s| s.as_str()) != Some("struct") {
        return None;
    }
    let name = tokens.get(idx + 1)?.clone();
    if tokens.get(idx + 2).map(|s| s.as_str()) != Some("{") {
        return None;
    }
    // Fields until matching '}'.
    let mut fields = Vec::new();
    let mut depth = 0i32;
    let mut field_tokens: Vec<String> = Vec::new();
    let mut end = None;
    for (pos, token) in tokens.iter().enumerate().skip(idx + 2) {
        match token.as_str() {
            "{" => {
                depth += 1;
                if depth > 1 {
                    field_tokens.push(token.clone());
                }
            }
            "}" => {
                depth -= 1;
                if depth == 0 {
                    end = Some(pos);
                    break;
                }
                field_tokens.push(token.clone());
            }
            ";" if depth == 1 => {
                if let Some(decls) = parse_declarators(&field_tokens, const_ints) {
                    fields.extend(decls);
                }
                field_tokens.clear();
            }
            _ => field_tokens.push(token.clone()),
        }
    }
    let end = end?;
    // Declarators after '}': `uniform struct S { … } s, t[2];`
    let rest: Vec<String> = tokens[end + 1..]
        .iter()
        .filter(|t| t.as_str() != ";")
        .cloned()
        .collect();
    let mut decls = Vec::new();
    if !rest.is_empty() {
        let kind = match qualifier.as_deref() {
            Some("uniform") => DeclKindTag::Uniform,
            Some("varying") => DeclKindTag::Varying,
            Some("attribute") => DeclKindTag::Attribute,
            _ => DeclKindTag::Uniform,
        };
        let mut with_type = vec![name.clone()];
        with_type.extend(rest);
        if qualifier.is_some()
            && let Some(parsed) = parse_declarators(&with_type, const_ints)
        {
            decls = parsed.into_iter().map(|d| (kind, d)).collect();
        }
    }
    // Hoisted source: just the definition.
    let mut source = String::from("struct ");
    source.push_str(&gl_name(&name));
    source.push_str(" {\n");
    for field in &fields {
        let array = match field.array {
            Some(n) => format!("[{n}]"),
            None => String::new(),
        };
        source.push_str(&format!(
            "    {} {}{array};\n",
            gl_name(&field.ty),
            gl_name(&field.name)
        ));
    }
    source.push_str("};");
    Some(StructChunk {
        source,
        def: Some(StructDef { name, fields }),
        decls,
    })
}

/// Classify a top-level `…;` declaration.
fn classify_declaration(chunk: &str, const_ints: &HashMap<String, u32>) -> DeclKind {
    let tokens = tokenize(chunk.trim_end_matches(';'));
    let mut idx = 0;
    // Skip precision / invariant qualifiers.
    while matches!(
        tokens.get(idx).map(|s| s.as_str()),
        Some("highp" | "mediump" | "lowp" | "invariant")
    ) {
        idx += 1;
    }
    let Some(head) = tokens.get(idx).map(|s| s.as_str()) else {
        return DeclKind::Keep;
    };
    match head {
        "precision" => DeclKind::Keep,
        "const" => {
            // `const int NAME = 4;` — remember for array sizes.
            if tokens.get(idx + 1).map(|s| s.as_str()) == Some("int")
                && let Some(name) = tokens.get(idx + 2)
                && tokens.get(idx + 3).map(|s| s.as_str()) == Some("=")
                && let Some(value) = tokens.get(idx + 4).and_then(|v| v.parse::<u32>().ok())
            {
                return DeclKind::ConstInt(name.clone(), value);
            }
            DeclKind::Keep
        }
        "attribute" | "varying" | "uniform" => {
            let rest = &tokens[idx + 1..];
            // Skip a precision qualifier between keyword and type.
            let rest = if matches!(
                rest.first().map(|s| s.as_str()),
                Some("highp" | "mediump" | "lowp")
            ) {
                &rest[1..]
            } else {
                rest
            };
            let Some(decls) = parse_declarators(rest, const_ints) else {
                return DeclKind::Keep;
            };
            if decls.is_empty() {
                return DeclKind::Keep;
            }
            let kind = match head {
                "attribute" => DeclKindTag::Attribute,
                "varying" => DeclKindTag::Varying,
                _ => {
                    if decls.iter().all(|d| d.ty == "sampler2D" || d.ty == "samplerCube") {
                        DeclKindTag::Sampler
                    } else {
                        DeclKindTag::Uniform
                    }
                }
            };
            DeclKind::Collected(kind, decls)
        }
        _ => DeclKind::Keep,
    }
}

/// Parse `<type> <declarator>[, <declarator>…]` tokens into decls.
/// A declarator is `name`, `name[N]`, optionally `= initializer`.
fn parse_declarators(tokens: &[String], const_ints: &HashMap<String, u32>) -> Option<Vec<Decl>> {
    let ty = tokens.first()?.clone();
    if !is_type_name(&ty) && !is_identifier(&ty) {
        return None;
    }
    // Split the rest on top-level commas.
    let mut groups: Vec<Vec<String>> = vec![Vec::new()];
    let mut depth = 0i32;
    for token in &tokens[1..] {
        match token.as_str() {
            "(" | "[" => depth += 1,
            ")" | "]" => depth -= 1,
            "," if depth == 0 => {
                groups.push(Vec::new());
                continue;
            }
            _ => {}
        }
        groups.last_mut().expect("group").push(token.clone());
    }
    let mut decls = Vec::new();
    for group in groups {
        let name = group.first()?.clone();
        if !is_identifier(&name) {
            return None;
        }
        let mut array = None;
        let mut init = None;
        let mut i = 1;
        while i < group.len() {
            match group[i].as_str() {
                "[" => {
                    let size_token = group.get(i + 1)?;
                    array = Some(
                        size_token
                            .parse::<u32>()
                            .ok()
                            .or_else(|| const_ints.get(size_token).copied())?,
                    );
                    i += 3; // '[', size, ']'
                }
                "=" => {
                    init = parse_numeric_init(&group[i + 1..]);
                    break;
                }
                _ => return None,
            }
        }
        decls.push(Decl {
            name,
            ty: ty.clone(),
            array,
            init,
        });
    }
    Some(decls)
}

/// Numeric initializer: `1.0`, `vec4(1.0, 0.5, 0.0, 1.0)`, `-2`.
fn parse_numeric_init(tokens: &[String]) -> Option<Vec<f64>> {
    let mut values = Vec::new();
    let mut sign = 1.0;
    for token in tokens {
        match token.as_str() {
            "-" => sign = -1.0,
            "+" => {}
            "(" | ")" | "," => {}
            t if is_type_name(t) => {}
            t => {
                let value: f64 = t.trim_end_matches(['f', 'F']).parse().ok()?;
                values.push(sign * value);
                sign = 1.0;
            }
        }
    }
    if values.is_empty() {
        None
    } else {
        Some(values)
    }
}

fn is_type_name(token: &str) -> bool {
    matches!(
        token,
        "float"
            | "int"
            | "bool"
            | "vec2"
            | "vec3"
            | "vec4"
            | "ivec2"
            | "ivec3"
            | "ivec4"
            | "bvec2"
            | "bvec3"
            | "bvec4"
            | "mat2"
            | "mat3"
            | "mat4"
            | "sampler2D"
            | "samplerCube"
    )
}

fn is_identifier(token: &str) -> bool {
    let mut chars = token.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whole-token containment check.
pub fn contains_token(text: &str, token: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if (bytes[i] as char).is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len()
                && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] == b'_')
            {
                i += 1;
            }
            if &text[start..i] == token {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

/// Tokenize a declaration chunk: identifiers, numbers, and single
/// punctuation characters.
fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < bytes.len()
                && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] == b'_')
            {
                i += 1;
            }
            tokens.push(text[start..i].to_string());
        } else if c.is_ascii_digit() || (c == '.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            while i < bytes.len()
                && ((bytes[i] as char).is_ascii_alphanumeric() || bytes[i] == b'.')
            {
                // Stop a '.' that starts a swizzle after an integer
                // only when followed by a letter handled above by
                // alphanumeric consumption; GLSL numbers are simple
                // enough here.
                i += 1;
            }
            tokens.push(text[start..i].to_string());
        } else {
            tokens.push(text[i..i + 1].to_string());
            i += 1;
        }
    }
    tokens
}

/// The name a declaration carries in the translated shader:
/// page names that are reserved in GLSL 450 get the `pluto_`
/// prefix, matching the body rewrite.
pub fn gl_name(name: &str) -> String {
    if RESERVED_450.contains(&name) {
        format!("pluto_{name}")
    } else {
        name.to_string()
    }
}

/// Locations a varying of this type/array occupies.
pub fn varying_location_span(decl: &Decl) -> u32 {
    let per = match decl.ty.as_str() {
        "mat2" => 2,
        "mat3" => 3,
        "mat4" => 4,
        _ => 1,
    };
    per * decl.array.unwrap_or(1)
}

/// Locations an attribute of this type occupies (matrix attributes
/// take one location per column).
pub fn attribute_location_span(decl: &Decl) -> u32 {
    match decl.ty.as_str() {
        "mat2" => 2,
        "mat3" => 3,
        "mat4" => 4,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts<'a>(
        attribs: &'a HashMap<String, u32>,
        varyings: &'a HashMap<String, u32>,
        block: &'a [Decl],
        samplers: &'a HashMap<String, u32>,
    ) -> TranslateOpts<'a> {
        TranslateOpts {
            attrib_locations: attribs,
            varying_locations: varyings,
            uniform_block: block,
            sampler_bindings: samplers,
            frag_out: true,
        }
    }

    #[test]
    fn translates_es100_vertex_and_fragment() {
        let vs = parse_shader(
            Stage::Vertex,
            "attribute vec3 pos; attribute vec2 uv; uniform mat4 mvp; \
             varying vec2 v_uv; void main() { v_uv = uv; \
             gl_Position = mvp * vec4(pos, 1.0); }",
            false,
        )
        .unwrap();
        assert_eq!(vs.attributes.len(), 2);
        assert_eq!(vs.uniforms.len(), 1);
        let attribs = HashMap::from([("pos".to_string(), 0), ("uv".to_string(), 1)]);
        let varyings = HashMap::from([("v_uv".to_string(), 0)]);
        let samplers = HashMap::new();
        let out = translate(&vs, &opts(&attribs, &varyings, &vs.uniforms, &samplers)).unwrap();
        assert!(out.contains("layout(location=0) in vec3 pos;"), "{out}");
        assert!(out.contains("layout(std140, set=0, binding=0) uniform PlutoUniforms"));
        assert!(out.contains("layout(location=0) out vec2 v_uv;"));

        let fs = parse_shader(
            Stage::Fragment,
            "precision mediump float; varying vec2 v_uv; \
             uniform sampler2D tex; uniform vec4 tint; \
             void main() { gl_FragColor = texture2D(tex, v_uv) * tint; }",
            false,
        )
        .unwrap();
        assert_eq!(fs.samplers.len(), 1);
        let sampler_bindings = HashMap::from([("tex".to_string(), 0)]);
        let out = translate(
            &fs,
            &opts(&attribs, &varyings, &fs.uniforms, &sampler_bindings),
        )
        .unwrap();
        assert!(out.contains("layout(set=1, binding=0) uniform texture2D tex;"), "{out}");
        assert!(out.contains("layout(set=1, binding=1) uniform sampler tex_sampler;"));
        assert!(out.contains("texture(sampler2D(tex, tex_sampler), v_uv)"), "{out}");
        assert!(out.contains("pluto_frag_color ="), "{out}");
    }

    #[test]
    fn rejects_version_300_and_unenabled_derivatives() {
        assert!(parse_shader(Stage::Vertex, "#version 300 es\nvoid main(){}", false).is_err());
        let fs = "precision mediump float; void main(){ float d = dFdx(1.0); gl_FragColor = vec4(d); }";
        assert!(parse_shader(Stage::Fragment, fs, false).is_err());
        assert!(parse_shader(Stage::Fragment, fs, true).is_ok());
    }

    #[test]
    fn reserved_identifiers_renamed() {
        let vs = parse_shader(
            Stage::Vertex,
            "attribute vec3 pos; uniform float filter; \
             void main() { gl_Position = vec4(pos * filter, 1.0); }",
            false,
        )
        .unwrap();
        let attribs = HashMap::from([("pos".to_string(), 0)]);
        let varyings = HashMap::new();
        let samplers = HashMap::new();
        let out = translate(&vs, &opts(&attribs, &varyings, &vs.uniforms, &samplers)).unwrap();
        assert!(out.contains("float pluto_filter;"), "{out}");
        assert!(out.contains("pos * pluto_filter"), "{out}");
    }
}
