//! Stage-1 tok-js embedding build (feature `tok-js`, off by default).
//!
//! With the feature off this script is a no-op: Pluto builds and
//! tests without any Tok toolchain. With it on, it compiles
//! `tok/tokjs.tok.in` (Pluto's wrapper around tok-js's js.tok) with
//! tokc `--lib`, assembles the result, and links it as a static
//! library. The JIT host symbols tok-js imports (`tok_jit_alloc`,
//! `tok_jit_seal`, `tok_jit_call_d`, `tok_jit_call2`,
//! `tok_libm_addr`) are provided by `src/tok_host.rs`.
//!
//! Toolchain discovery, in order:
//! * `TOK_JS_DIR` — directory containing `js.tok` + `wasm_jit.tok`;
//!   otherwise sibling checkouts are discovered relative to the
//!   Pluto repo root (`../tok-js` first — e.g.
//!   `Workspace/{pluto,tok-js,tok-lang}` — then the legacy
//!   grandparent layout `../../tok-js`, then in-repo/CI names)
//! * `TOKC` — path to `tokc.py` or a tokc binary; otherwise the
//!   same sibling discovery finds `../tok-lang/tokc.py`
//!   (run with python3)
//! * `CC` — assembler driver for the `.s` -> `.o` step
//!   (default: `clang`, then `cc`)
//!
//! Only x86_64 Linux is supported in stage 1 (tok-js's JIT target);
//! enabling the feature elsewhere fails the build honestly rather
//! than silently shipping an interpreted-only engine.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(cmd: &mut Command, what: &str) {
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("tok-js feature: cannot run {what}: {e}"));
    if !status.success() {
        panic!("tok-js feature: {what} failed with {status}");
    }
}

/// Candidate checkout dirs for `name` (CI clone: `ci_name`),
/// most-expected first. `manifest` is crates/pluto-js, so:
/// ancestors().nth(2) = Pluto repo root, nth(3) = its parent
/// (sibling checkouts live here: Workspace/{pluto,tok-js,tok-lang}),
/// nth(4) = grandparent (legacy sandbox layout, where Pluto sits
/// one level deeper under an owner dir). In-repo names cover CI.
fn checkout_candidates(manifest: &Path, name: &str, ci_name: &str) -> Vec<PathBuf> {
    let root = manifest.ancestors().nth(2).map(Path::to_path_buf);
    let parent = manifest.ancestors().nth(3).map(Path::to_path_buf);
    let grandparent = manifest.ancestors().nth(4).map(Path::to_path_buf);
    let mut out: Vec<PathBuf> = Vec::new();
    for cand in [
        parent.as_ref().map(|p| p.join(name)),
        grandparent.as_ref().map(|p| p.join(name)),
        root.as_ref().map(|p| p.join(name)),
        root.as_ref().map(|p| p.join(ci_name)),
        parent.as_ref().map(|p| p.join(ci_name)),
    ]
    .into_iter()
    .flatten()
    {
        if !out.contains(&cand) {
            out.push(cand);
        }
    }
    out
}

fn tried_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| format!("\n  - {}", p.display()))
        .collect()
}

/// Clone commands that create the sibling layout next to Pluto.
fn clone_hint(manifest: &Path) -> String {
    let parent = manifest
        .ancestors()
        .nth(3)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".".into());
    format!(
        "clone the sibling checkouts next to Pluto:\n  \
         git clone https://github.com/Erinsahootie/tok-js.git {parent}/tok-js\n  \
         git clone https://github.com/Erinsahootie/tok-lang.git {parent}/tok-lang\n  \
         (or set TOK_JS_DIR / TOKC to existing checkouts)"
    )
}

fn main() {
    println!("cargo:rerun-if-env-changed=TOK_JS_DIR");
    println!("cargo:rerun-if-env-changed=TOKC");
    println!("cargo:rerun-if-env-changed=CC");
    if env::var_os("CARGO_FEATURE_TOK_JS").is_none() {
        return; // feature off: no Tok toolchain needed
    }
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_os != "linux" || target_arch != "x86_64" {
        panic!(
            "tok-js feature: stage 1 supports x86_64 Linux only \
             (target is {target_arch}-{target_os}); tok-js's JIT is \
             x86-64 and other targets are unproven"
        );
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());

    // tok-js checkout: TOK_JS_DIR wins; otherwise discover a
    // sibling checkout (../tok-js relative to the Pluto root).
    // A usable checkout has both js.tok and wasm_jit.tok.
    let tok_js_candidates = match env::var_os("TOK_JS_DIR") {
        Some(dir) => vec![PathBuf::from(dir)],
        None => checkout_candidates(&manifest, "tok-js", "tok-js-ci"),
    };
    let tok_js_dir = tok_js_candidates
        .iter()
        .find(|d| d.join("js.tok").exists() && d.join("wasm_jit.tok").exists())
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "tok-js feature: no tok-js checkout (js.tok + \
                 wasm_jit.tok) found. Tried:{}\n{}",
                tried_list(&tok_js_candidates),
                clone_hint(&manifest)
            )
        });
    let js_tok = tok_js_dir.join("js.tok");
    println!(
        "cargo:warning=tok-js feature: using tok-js checkout {}",
        tok_js_dir.display()
    );
    println!("cargo:rerun-if-changed={}", js_tok.display());
    println!("cargo:rerun-if-changed={}", tok_js_dir.join("wasm_jit.tok").display());
    println!("cargo:rerun-if-changed=tok/tokjs.tok.in");
    println!("cargo:rerun-if-changed=tok/dom_prelude.js");

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let template = std::fs::read_to_string(manifest.join("tok/tokjs.tok.in"))
        .expect("tok-js feature: read tok/tokjs.tok.in");
    // DOM family 1 prelude (C11): embedded as escaped Tok
    // string literals the wrapper evals once at init. Split
    // at the part markers (part 2 = stage E/F, part 3 =
    // stage G/H, part 4 = stage I/J, part 5 = stage K,
    // part 6 = stage L, part 7 = stage M, parts 8/9 =
    // the QuickJS webgl.js/indexed_db.js shims verbatim):
    // stages A-D + E/F as one program crossed tok-js's token
    // cap (CAP_TOK) and died in the lexer, so the wrapper
    // evals each part as its own program, rewinding the AST
    // pool between them.
    let prelude = std::fs::read_to_string(manifest.join("tok/dom_prelude.js"))
        .expect("tok-js feature: read tok/dom_prelude.js");
    let marker = "// === PRELUDE PART 2 (build.rs splits here) ===";
    let (part1, rest) = prelude
        .split_once(marker)
        .expect("tok-js feature: prelude part-2 marker missing");
    let marker3 = "// === PRELUDE PART 3 (build.rs splits here) ===";
    let (part2, rest) = rest
        .split_once(marker3)
        .expect("tok-js feature: prelude part-3 marker missing");
    let marker4 = "// === PRELUDE PART 4 (build.rs splits here) ===";
    let (part3, rest) = rest
        .split_once(marker4)
        .expect("tok-js feature: prelude part-4 marker missing");
    let marker5 = "// === PRELUDE PART 5 (build.rs splits here) ===";
    let (part4, rest) = rest
        .split_once(marker5)
        .expect("tok-js feature: prelude part-5 marker missing");
    let marker6 = "// === PRELUDE PART 6 (build.rs splits here) ===";
    let (part5, rest) = rest
        .split_once(marker6)
        .expect("tok-js feature: prelude part-6 marker missing");
    let marker7 = "// === PRELUDE PART 7 (build.rs splits here) ===";
    let (part6, rest) = rest
        .split_once(marker7)
        .expect("tok-js feature: prelude part-7 marker missing");
    let marker10 = "// === PRELUDE PART 10 (build.rs splits here) ===";
    let (part7, rest) = rest
        .split_once(marker10)
        .expect("tok-js feature: prelude part-10 marker missing");
    let marker11 = "// === PRELUDE PART 11 (build.rs splits here) ===";
    let (part10, rest) = rest
        .split_once(marker11)
        .expect("tok-js feature: prelude part-11 marker missing");
    let marker12 = "// === PRELUDE PART 12 (build.rs splits here) ===";
    let (part11, part12) = rest
        .split_once(marker12)
        .expect("tok-js feature: prelude part-12 marker missing");
    // Stage M parts 8/9: the QuickJS WebGL and IndexedDB JS
    // shims run verbatim in the tok realm over the registry
    // part 7 seeds (same semantics, same host backends).
    println!("cargo:rerun-if-changed=src/bindings/webgl.js");
    println!("cargo:rerun-if-changed=src/bindings/indexed_db.js");
    let part8 = std::fs::read_to_string(manifest.join("src/bindings/webgl.js"))
        .expect("tok-js feature: read src/bindings/webgl.js");
    println!("cargo:rerun-if-changed=src/bindings/xml_family.js");
    let part13 = std::fs::read_to_string(manifest.join("src/bindings/xml_family.js"))
        .expect("tok-js feature: read src/bindings/xml_family.js");
    println!("cargo:rerun-if-changed=src/bindings/dom_core_family.js");
    let part14 = std::fs::read_to_string(manifest.join("src/bindings/dom_core_family.js"))
        .expect("tok-js feature: read src/bindings/dom_core_family.js");
    println!("cargo:rerun-if-changed=src/bindings/css_obs_family.js");
    let part15 = std::fs::read_to_string(manifest.join("src/bindings/css_obs_family.js"))
        .expect("tok-js feature: read src/bindings/css_obs_family.js");
    println!("cargo:rerun-if-changed=src/bindings/worker_canvas_family.js");
    let part16 = std::fs::read_to_string(manifest.join("src/bindings/worker_canvas_family.js"))
        .expect("tok-js feature: read src/bindings/worker_canvas_family.js");
    println!("cargo:rerun-if-changed=src/bindings/wintertc_family.js");
    let part17 = std::fs::read_to_string(manifest.join("src/bindings/wintertc_family.js"))
        .expect("tok-js feature: read src/bindings/wintertc_family.js");
    println!("cargo:rerun-if-changed=src/bindings/wasm_family.js");
    let part18 = std::fs::read_to_string(manifest.join("src/bindings/wasm_family.js"))
        .expect("tok-js feature: read src/bindings/wasm_family.js");
    println!("cargo:rerun-if-changed=src/bindings/webaudio_family.js");
    let part19 = std::fs::read_to_string(manifest.join("src/bindings/webaudio_family.js"))
        .expect("tok-js feature: read src/bindings/webaudio_family.js");
    println!("cargo:rerun-if-changed=src/bindings/selection_family.js");
    let part20 = std::fs::read_to_string(manifest.join("src/bindings/selection_family.js"))
        .expect("tok-js feature: read src/bindings/selection_family.js");
    println!("cargo:rerun-if-changed=src/bindings/animation_family.js");
    let part21 = std::fs::read_to_string(manifest.join("src/bindings/animation_family.js"))
        .expect("tok-js feature: read src/bindings/animation_family.js");
    println!("cargo:rerun-if-changed=src/bindings/service_worker_family.js");
    let part22 = std::fs::read_to_string(manifest.join("src/bindings/service_worker_family.js"))
        .expect("tok-js feature: read src/bindings/service_worker_family.js");
    println!("cargo:rerun-if-changed=src/bindings/media_components_family.js");
    let part23 = std::fs::read_to_string(manifest.join("src/bindings/media_components_family.js"))
        .expect("tok-js feature: read src/bindings/media_components_family.js");
    println!("cargo:rerun-if-changed=src/bindings/permissions_devices_family.js");
    let part24 =
        std::fs::read_to_string(manifest.join("src/bindings/permissions_devices_family.js"))
            .expect("tok-js feature: read src/bindings/permissions_devices_family.js");
    println!("cargo:rerun-if-changed=src/bindings/webrtc_family.js");
    let part25 = std::fs::read_to_string(manifest.join("src/bindings/webrtc_family.js"))
        .expect("tok-js feature: read src/bindings/webrtc_family.js");
    println!("cargo:rerun-if-changed=src/bindings/crypto_family.js");
    let part26 = std::fs::read_to_string(manifest.join("src/bindings/crypto_family.js"))
        .expect("tok-js feature: read src/bindings/crypto_family.js");
    println!("cargo:rerun-if-changed=src/bindings/file_payment_family.js");
    // Round R16: the family file runs whole in QuickJS
    // but splits into tok prelude parts 27/28 at its
    // marker — as one program its cumulative size
    // broke large page scripts in tok-js (react_proof
    // timed out; bisect proved size, not semantics).
    // Part 27 exports the shared closure internals,
    // part 28 re-imports them as locals.
    let family27 = std::fs::read_to_string(manifest.join("src/bindings/file_payment_family.js"))
        .expect("tok-js feature: read src/bindings/file_payment_family.js");
    let split_marker = "  // === PRELUDE SPLIT (build.rs splits here) ===";
    let (family_head, family_tail) = family27
        .split_once(split_marker)
        .expect("tok-js feature: file_payment split marker missing");
    let internals = [
        "G",
        "realmKind",
        "isPage",
        "WINDOW_ONLY",
        "deleteGlobals",
        "defGlobal",
        "setTag",
        "finishCtor",
        "illegalCtor",
        "defGetter",
        "defAccessor",
        "defMethod",
        "domError",
        "domString",
        "requireNew",
        "brandError",
        "protoIncludes",
        "fixHasInstance",
        "chainCtor",
        "queueTask",
        "fireEvent",
        "defEventMethods",
        "defHandler",
        "newSlot",
        "slotGetter",
        "EventTargetProto",
        "fieldInterface",
        "eventCtor",
        "bytesOf",
        "b64EncodeBytes",
        "b64DecodeBytes",
        "isBlob",
        "blobBytes",
        "decodeImageBytes",
        "opfsHost",
        "opfsOrigin",
        "emptyOpfsState",
        "opfsLocks",
        "synthSlots",
        "speechSynthesisInstance",
        "FileSystemSyncAccessHandleCtor",
        "createSyncAccessHandleFn",
        "FileSystemFileHandleProto",
        "bitmapSlots",
        "makeBitmap",
        "cropResizePixels",
        "encodePng",
        "pixelsFromSource",
        "sharedSlots",
    ];
    let export_list = internals
        .iter()
        .map(|name| format!("{name}: {name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let part27 = format!(
        "{family_head}  globalThis.__plutoFilePaymentInternals = {{ {export_list} }};\n}})();\n"
    );
    let import_list = internals
        .iter()
        .map(|name| format!("var {name} = I.{name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    let part28 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoFilePaymentInternals;\n  {import_list}\n{family_tail}"
    );
    println!("cargo:rerun-if-changed=src/bindings/tail_family.js");
    // Round R17: tail family splits into tok prelude
    // parts 29/30/31 at its markers (bytecode budget
    // from the start, R16 lesson). Part 29 exports the
    // shared closure internals, parts 30/31 re-import.
    let tail = std::fs::read_to_string(manifest.join("src/bindings/tail_family.js"))
        .expect("tok-js feature: read src/bindings/tail_family.js");
    let (tail_head, tail_rest) = tail
        .split_once("  // === TAIL SPLIT 1 (build.rs splits here) ===")
        .expect("tok-js feature: tail split-1 marker missing");
    let (tail_mid, tail_end) = tail_rest
        .split_once("  // === TAIL SPLIT 2 (build.rs splits here) ===")
        .expect("tok-js feature: tail split-2 marker missing");
    let tail_internals = [
        "G",
        "realmKind",
        "isPage",
        "H",
        "T",
        "defGlobal",
        "setTag",
        "finishCtor",
        "illegalCtor",
        "defGetter",
        "defAccessor",
        "defMethod",
        "defConst",
        "domError",
        "domString",
        "requireNew",
        "brandError",
        "fixHasInstance",
        "chainCtor",
        "queueTask",
        "fireEvent",
        "defEventMethods",
        "defHandler",
        "newSlot",
        "slotGetter",
        "EventTargetProto",
        "fieldInterface",
        "eventCtor",
        "bytesOf",
        "isBlob",
        "deleteGlobals",
        "str",
        "bool",
        "num",
        "ulong",
        "any",
        "nullableStr",
        "enumOf",
        "legalInterface",
        "defNavGetter",
        "tailState",
    ];
    let tail_export = tail_internals
        .iter()
        .map(|name| format!("{name}: {name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let part29 =
        format!("{tail_head}  globalThis.__plutoTailInternals = {{ {tail_export} }};\n}})();\n");
    let tail_import = tail_internals
        .iter()
        .map(|name| format!("var {name} = I.{name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    let part30 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoTailInternals;\n  {tail_import}\n{tail_mid}  globalThis.__plutoTailInternals = I;\n}})();\n"
    );
    let part31 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoTailInternals;\n  {tail_import}\n{tail_end}"
    );
    println!("cargo:rerun-if-changed=src/bindings/typed_om_family.js");
    // Round R18: typed-OM family splits into tok
    // prelude parts 32/33/34 at its markers (bytecode
    // budget from the start, R16/R17 lesson). Part 32
    // exports the shared closure internals, parts
    // 33/34 re-import them as locals.
    let typed_om = std::fs::read_to_string(manifest.join("src/bindings/typed_om_family.js"))
        .expect("tok-js feature: read src/bindings/typed_om_family.js");
    let (typed_head, typed_rest) = typed_om
        .split_once("  // === TYPED-OM SPLIT 1 (build.rs splits here) ===")
        .expect("tok-js feature: typed-om split-1 marker missing");
    let (typed_mid, typed_end) = typed_rest
        .split_once("  // === TYPED-OM SPLIT 2 (build.rs splits here) ===")
        .expect("tok-js feature: typed-om split-2 marker missing");
    let typed_internals = [
        "G",
        "realmKind",
        "isPage",
        "H",
        "defGlobal",
        "setTag",
        "finishCtor",
        "illegalCtor",
        "defGetter",
        "defAccessor",
        "defMethod",
        "defConst",
        "domError",
        "domString",
        "requireNew",
        "brandError",
        "protoIncludes",
        "fixHasInstance",
        "chainCtor",
        "deleteGlobals",
        "fmtNum",
        "isIdent",
        "makeIface",
        "UNITS",
        "unitInfo",
        "validUnit",
        "finiteNumber",
        "valueSlots",
        "slotOf",
        "isStyleValue",
        "isNumeric",
        "StyleValueIface",
        "serializeValue",
        "NumericIface",
        "UnitIface",
        "makeUnit",
        "KeywordIface",
        "makeKeyword",
        "MathIface",
        "toNumeric",
        "numericList",
        "makeNumericArray",
        "MATH_IFACES",
        "makeMath",
        "serializeMath",
        "categoryOf",
        "convertible",
        "convertUnitValue",
        "typeOf",
        "sumCompatible",
        "flattenSum",
        "combineTerms",
        "addValues",
        "negateValue",
        "scaleValue",
        "isNumberValue",
        "mulValues",
        "invertValue",
        "divValues",
        "minMaxValues",
        "numericEquals",
        "toUnit",
        "VarRefIface",
        "makeVarRef",
        "UnparsedIface",
        "unparsedMember",
        "makeUnparsed",
        "toUnparsed",
        "parseUnparsedText",
        "topLevelComma",
        "splitTopLevelText",
        "balancedText",
        "parseNumericText",
        "tryParseNumeric",
        "KNOWN_PROPERTIES",
        "CSS_WIDE",
        "isColorText",
        "supportsDeclaration",
        "supportsCondition",
        "cssEscape",
        "TransformComponentIface",
        "componentIface",
        "expectCategory",
        "coerceComponentField",
        "refreshIs2D",
        "TranslateIface",
        "RotateIface",
        "ScaleIface",
        "SkewIface",
        "SkewXIface",
        "SkewYIface",
        "toDOMMatrix",
        "MatrixIface",
        "PerspectiveIface",
        "makeComponent",
        "serializeComponent",
        "componentMatrix",
        "TransformIface",
        "makeTransform",
        "parseTransformText",
        "tryParseTransform",
        "ImageIface",
        "makeImage",
        "isImageText",
    ];
    let typed_export = typed_internals
        .iter()
        .map(|name| format!("{name}: {name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let part32 = format!(
        "{typed_head}  globalThis.__plutoTypedOmInternals = {{ {typed_export} }};\n}})();\n"
    );
    let typed_import = typed_internals
        .iter()
        .map(|name| format!("var {name} = I.{name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    // Part 33 defines the registry/parser internals
    // part 34 (style maps, CSS namespace, reset) also
    // needs; export them onto the shared internals
    // object (mutated in place, never reassigned).
    let typed_mid_internals = [
        "registeredProperties",
        "parseSyntax",
        "valueMatchesSyntax",
        "parseBySyntax",
        "registerProperty",
        "makeGeneric",
        "parseSingleComponent",
        "normalizeProperty",
        "parseValueForProperty",
        "splitComponents",
        "parseAllForProperty",
    ];
    let typed_mid_export = typed_mid_internals
        .iter()
        .map(|name| format!("I.{name} = {name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    let typed_mid_import = typed_mid_internals
        .iter()
        .map(|name| format!("var {name} = I.{name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    let part33 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoTypedOmInternals;\n  {typed_import}\n{typed_mid}  {typed_mid_export}\n  globalThis.__plutoTypedOmInternals = I;\n}})();\n"
    );
    let part34 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoTypedOmInternals;\n  {typed_import}\n  {typed_mid_import}\n{typed_end}"
    );
    println!("cargo:rerun-if-changed=src/bindings/webcodecs_family.js");
    // Round R19: webcodecs family splits into tok
    // prelude parts 35/36/37 at its markers (bytecode
    // budget from the start, R16/R17 lesson). Part 35
    // exports the shared closure internals, parts
    // 36/37 re-import them as locals.
    let webcodecs = std::fs::read_to_string(manifest.join("src/bindings/webcodecs_family.js"))
        .expect("tok-js feature: read src/bindings/webcodecs_family.js");
    let (wc_head, wc_rest) = webcodecs
        .split_once("  // === WEBCODECS SPLIT 1 (build.rs splits here) ===")
        .expect("tok-js feature: webcodecs split-1 marker missing");
    let (wc_mid, wc_end) = wc_rest
        .split_once("  // === WEBCODECS SPLIT 2 (build.rs splits here) ===")
        .expect("tok-js feature: webcodecs split-2 marker missing");
    let wc_internals = [
        "G",
        "realmKind",
        "isPage",
        "H",
        "T",
        "defGlobal",
        "setTag",
        "finishCtor",
        "illegalCtor",
        "defGetter",
        "defAccessor",
        "defMethod",
        "domError",
        "domString",
        "requireNew",
        "brandError",
        "protoIncludes",
        "fixHasInstance",
        "chainCtor",
        "queueTask",
        "fireEvent",
        "defEventMethods",
        "defHandler",
        "newSlot",
        "slotGetter",
        "EventTargetProto",
        "bytesOf",
        "isBlob",
        "b64EncodeBytes",
        "b64DecodeBytes",
        "blobBytes",
        "decodeImageBytes",
        "sharedSlots",
        "audioDataSlots",
        "framePlaneSizes",
        "frameRgba",
        "deleteGlobals",
        "isObject",
        "reqDict",
        "reqField",
        "enumField",
        "ulongField",
        "doubleField",
        "boolField",
        "liveSlots",
        "trackLive",
        "colorSpaceInit",
        "makeColorSpace",
        "EncodedVideoChunkIface",
        "EncodedAudioChunkIface",
        "PCM_CODECS",
        "codecHost",
        "nextCodecId",
        "hostCall",
        "videoEncoderConfig",
        "videoDecoderConfig",
        "audioConfig",
        "configEcho",
    ];
    let wc_export = wc_internals
        .iter()
        .map(|name| format!("{name}: {name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let part35 =
        format!("{wc_head}  globalThis.__plutoWebCodecsInternals = {{ {wc_export} }};\n}})();\n");
    let wc_import = wc_internals
        .iter()
        .map(|name| format!("var {name} = I.{name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    // Part 36 defines the conversion/PCM internals
    // part 37 (ImageDecoder, frame depth) also needs;
    // export them onto the shared internals object.
    let wc_mid_internals = [
        "SAMPLE_BYTES",
        "readSample",
        "writeSample",
        "audioSampleAt",
        "frameToI420",
    ];
    let wc_mid_export = wc_mid_internals
        .iter()
        .map(|name| format!("I.{name} = {name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    let wc_mid_import = wc_mid_internals
        .iter()
        .map(|name| format!("var {name} = I.{name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    let part36 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoWebCodecsInternals;\n  {wc_import}\n{wc_mid}  {wc_mid_export}\n  globalThis.__plutoWebCodecsInternals = I;\n}})();\n"
    );
    let part37 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoWebCodecsInternals;\n  {wc_import}\n  {wc_mid_import}\n{wc_end}"
    );
    println!("cargo:rerun-if-changed=src/bindings/devices_family.js");
    // Round R20: devices family splits into tok
    // prelude parts 38/39/40 at its markers (bytecode
    // budget from the start, R16/R17 lesson). Part 38
    // exports the shared closure internals, parts
    // 39/40 re-import them as locals; cross-part
    // instances ride the D state object.
    let devices = std::fs::read_to_string(manifest.join("src/bindings/devices_family.js"))
        .expect("tok-js feature: read src/bindings/devices_family.js");
    let (dev_head, dev_rest) = devices
        .split_once("  // === DEVICES SPLIT 1 (build.rs splits here) ===")
        .expect("tok-js feature: devices split-1 marker missing");
    let (dev_mid, dev_end) = dev_rest
        .split_once("  // === DEVICES SPLIT 2 (build.rs splits here) ===")
        .expect("tok-js feature: devices split-2 marker missing");
    let dev_internals = [
        "G",
        "realmKind",
        "isPage",
        "H",
        "T",
        "defGlobal",
        "finishCtor",
        "illegalCtor",
        "defGetter",
        "defAccessor",
        "defMethod",
        "defConst",
        "domError",
        "domString",
        "requireNew",
        "brandError",
        "fixHasInstance",
        "chainCtor",
        "defEventMethods",
        "defHandler",
        "newSlot",
        "slotGetter",
        "EventTargetProto",
        "eventCtor",
        "bytesOf",
        "D",
        "deleteGlobals",
        "isObject",
        "dictArg",
        "seqArg",
        "ushortField",
        "ulongField",
        "enumField",
        "denied",
        "notFound",
        "unsupported",
        "defIface",
        "addMethods",
        "addHandlers",
        "deviceOp",
        "deviceOps",
        "maplike",
    ];
    let dev_export = dev_internals
        .iter()
        .map(|name| format!("{name}: {name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let part38 =
        format!("{dev_head}  globalThis.__plutoDevicesInternals = {{ {dev_export} }};\n}})();\n");
    let dev_import = dev_internals
        .iter()
        .map(|name| format!("var {name} = I.{name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    let part39 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoDevicesInternals;\n  {dev_import}\n{dev_mid}  globalThis.__plutoDevicesInternals = I;\n}})();\n"
    );
    let part40 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoDevicesInternals;\n  {dev_import}\n{dev_end}"
    );
    println!(
        "cargo:rerun-if-changed=src/bindings/popover_fsobs_family.js"
    );
    // Round R21: popover/dialog + FileSystemObserver
    // + SAB/Atomics family splits into tok prelude
    // parts 41/42/43/44/45 at its markers (bytecode
    // budget from the start, R16/R17 lesson). Part 41
    // exports the shared closure internals, parts
    // 42-45 re-import them as locals; cross-part
    // state rides the D object.
    let popover_fsobs = std::fs::read_to_string(
        manifest.join("src/bindings/popover_fsobs_family.js"),
    )
    .expect("tok-js feature: read src/bindings/popover_fsobs_family.js");
    let (pf_head, pf_rest) = popover_fsobs
        .split_once(
            "  // === POPOVER_FSOBS SPLIT 1 (build.rs splits here) ===",
        )
        .expect("tok-js feature: popover_fsobs split-1 marker missing");
    let (pf_mid1, pf_rest) = pf_rest
        .split_once(
            "  // === POPOVER_FSOBS SPLIT 2 (build.rs splits here) ===",
        )
        .expect("tok-js feature: popover_fsobs split-2 marker missing");
    let (pf_mid2, pf_rest) = pf_rest
        .split_once(
            "  // === POPOVER_FSOBS SPLIT 3 (build.rs splits here) ===",
        )
        .expect("tok-js feature: popover_fsobs split-3 marker missing");
    let (pf_mid3, pf_end) = pf_rest
        .split_once(
            "  // === POPOVER_FSOBS SPLIT 4 (build.rs splits here) ===",
        )
        .expect("tok-js feature: popover_fsobs split-4 marker missing");
    let pf_internals = [
        "G",
        "realmKind",
        "isPage",
        "H",
        "T",
        "defGlobal",
        "finishCtor",
        "illegalCtor",
        "defGetter",
        "defAccessor",
        "defMethod",
        "domError",
        "domString",
        "requireNew",
        "brandError",
        "fixHasInstance",
        "chainCtor",
        "queueTask",
        "defEventMethods",
        "defHandler",
        "newSlot",
        "slotGetter",
        "EventTargetProto",
        "eventCtor",
        "bytesOf",
        "isBlob",
        "D",
        "deleteGlobals",
        "isObject",
        "dictArg",
        "defIface",
        "addMethods",
        "addHandlers",
        "isElement",
        "isConnected",
        "contains",
        "popoverMode",
        "isPopoverOpen",
        "showDisplay",
        "hideDisplay",
        "hidePopoverInternal",
        "showPopoverInternal",
        "closedByMode",
        "closeDialogInternal",
        "requestCloseInternal",
        "openDialog",
    ];
    let pf_export = pf_internals
        .iter()
        .map(|name| format!("{name}: {name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let part41 = format!(
        "{pf_head}  globalThis.__plutoPopoverFsobsInternals = {{ {pf_export} }};\n}})();\n"
    );
    let pf_import = pf_internals
        .iter()
        .map(|name| format!("var {name} = I.{name};"))
        .collect::<Vec<_>>()
        .join("\n  ");
    let pf_wrap = |body: &str| {
        format!(
            "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoPopoverFsobsInternals;\n  {pf_import}\n{body}  globalThis.__plutoPopoverFsobsInternals = I;\n}})();\n"
        )
    };
    let part42 = pf_wrap(pf_mid1);
    let part43 = pf_wrap(pf_mid2);
    let part44 = pf_wrap(pf_mid3);
    let part45 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoPopoverFsobsInternals;\n  {pf_import}\n{pf_end}"
    );
    // Round R9: indexed_db.js is written to the tok-js
    // subset directly (no Object.is, no slice(0, Infinity)),
    // so it runs verbatim in both engines with no rewrites.
    println!("cargo:rerun-if-changed=src/bindings/web_tail49_family.js");
    let web_tail49 = std::fs::read_to_string(
        manifest.join("src/bindings/web_tail49_family.js"),
    )
    .expect("tok-js feature: read src/bindings/web_tail49_family.js");
    let (wt_head, wt_rest) = web_tail49
        .split_once("// === WEB_TAIL49 SPLIT 1 (build.rs splits here) ===")
        .expect("tok-js feature: web_tail49 split-1 marker missing");
    let (wt_mid, wt_end) = wt_rest
        .split_once("// === WEB_TAIL49 SPLIT 2 (build.rs splits here) ===")
        .expect("tok-js feature: web_tail49 split-2 marker missing");
    let part46 = wt_head.to_string();
    let part47 = wt_mid.to_string();
    let part48 = wt_end.to_string();
    println!("cargo:rerun-if-changed=src/bindings/intl_family.js");
    // Intl depth + using helpers (2026-12-29): intl
    // family splits into tok prelude parts 49/50/51/52
    // at its markers (bytecode budget, R16 lesson).
    // Part 49 (helpers + locale/number data) exports
    // the shared closure internals; parts 50/51
    // re-import and add their own; part 52 re-imports
    // all and deletes the stash. Lists are the file's
    // top-level var/function names per part, in order.
    let intl = std::fs::read_to_string(
        manifest.join("src/bindings/intl_family.js"),
    )
    .expect("tok-js feature: read src/bindings/intl_family.js");
    let (intl_head, intl_rest) = intl
        .split_once("  // === INTL SPLIT 1 (build.rs splits here) ===")
        .expect("tok-js feature: intl split-1 marker missing");
    let (intl_mid1, intl_rest) = intl_rest
        .split_once("  // === INTL SPLIT 2 (build.rs splits here) ===")
        .expect("tok-js feature: intl split-2 marker missing");
    let (intl_mid2, intl_end) = intl_rest
        .split_once("  // === INTL SPLIT 3 (build.rs splits here) ===")
        .expect("tok-js feature: intl split-3 marker missing");
    let intl_internals49 = [
        "G",
        "defGlobal",
        "defMethod",
        "defGetter",
        "usingGetMethod",
        "usingDisposeSync",
        "usingDisposeAsync",
        "makeDisposableStack",
        "intlBrand",
        "INTL_LANGS",
        "intlRange",
        "intlType",
        "INTL_GRANDFATHERED",
        "intlParseLocale",
        "intlCanonicalLocales",
        "intlResolveLocale",
        "intlSupportedLocales",
        "intlOptions",
        "intlEnumOpt",
        "intlBoolOpt",
        "intlIntOpt",
        "INTL_DATA",
        "intlData",
        "INTL_DIGITS",
        "intlDigits",
        "intlNumberingSystem",
        "INTL_CURRENCIES",
        "INTL_CURRENCY_CODES",
        "INTL_UNITS",
        "intlUnitName",
    ];
    let intl_internals50 = [
        "intlRoundMode",
        "intlFormatDigits",
        "intlRoundDigits",
        "intlGroup",
        "intlNumberFormatInit",
        "intlNumberParts",
        "intlPartsToString",
        "intlMakeCtor",
        "intlState",
        "IntlNumberFormat",
        "INTL_ZONES",
        "intlZoneTransition",
        "intlZoneOffset",
        "intlLocalZoneName",
    ];
    let intl_internals51 = [
        "INTL_DATE_FIELDS",
        "intlDateTimeInit",
        "intlExpandStyles",
        "intlPad",
        "intlDateParts",
        "IntlDateTimeFormat",
        "intlEngineLocaleCompare",
        "intlCollatorInit",
        "intlCollate",
        "IntlCollator",
        "intlPluralCategory",
        "intlPluralCategories",
        "intlPluralInit",
        "IntlPluralRules",
    ];
    let intl_export49 = intl_internals49
        .iter()
        .map(|name| format!("{name}: {name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let part49 = format!(
        "{intl_head}  globalThis.__plutoIntlInternals = {{ {intl_export49} }};\n}})();\n"
    );
    let intl_import = |names: &[&str]| {
        names
            .iter()
            .map(|name| format!("var {name} = I.{name};"))
            .collect::<Vec<_>>()
            .join("\n  ")
    };
    let intl_add = |names: &[&str]| {
        names
            .iter()
            .map(|name| format!("I.{name} = {name};"))
            .collect::<Vec<_>>()
            .join("\n  ")
    };
    let import49 = intl_import(&intl_internals49);
    let part50 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoIntlInternals;\n  {import49}\n{intl_mid1}  {}\n}})();\n",
        intl_add(&intl_internals50)
    );
    let import50 = format!(
        "{import49}\n  {}",
        intl_import(&intl_internals50)
    );
    let part51 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoIntlInternals;\n  {import50}\n{intl_mid2}  {}\n}})();\n",
        intl_add(&intl_internals51)
    );
    let import51 = format!(
        "{import50}\n  {}",
        intl_import(&intl_internals51)
    );
    let part52 = format!(
        "(function () {{\n  \"use strict\";\n  var I = globalThis.__plutoIntlInternals;\n  {import51}\n{intl_end}"
    );
    let part9 = std::fs::read_to_string(manifest.join("src/bindings/indexed_db.js"))
        .expect("tok-js feature: read src/bindings/indexed_db.js");
    let escape = |s: &str| {
        let mut escaped = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '\\' => escaped.push_str("\\\\"),
                '"' => escaped.push_str("\\\""),
                '\n' => escaped.push_str("\\n"),
                '\r' => escaped.push_str("\\r"),
                '\t' => escaped.push_str("\\t"),
                _ => escaped.push(c),
            }
        }
        escaped
    };
    let wrapper = template
        .replace("@TOK_JS@", &js_tok.display().to_string())
        .replace("@DOM_PRELUDE_JS@", &escape(part1))
        .replace("@DOM_PRELUDE2_JS@", &escape(part2))
        .replace("@DOM_PRELUDE3_JS@", &escape(part3))
        .replace("@DOM_PRELUDE4_JS@", &escape(part4))
        .replace("@DOM_PRELUDE5_JS@", &escape(part5))
        .replace("@DOM_PRELUDE6_JS@", &escape(part6))
        .replace("@DOM_PRELUDE7_JS@", &escape(part7))
        .replace("@DOM_PRELUDE8_JS@", &escape(&part8))
        .replace("@DOM_PRELUDE9_JS@", &escape(&part9))
        .replace("@DOM_PRELUDE10_JS@", &escape(part10))
        .replace("@DOM_PRELUDE11_JS@", &escape(part11))
        .replace("@DOM_PRELUDE12_JS@", &escape(part12))
        .replace("@DOM_PRELUDE13_JS@", &escape(&part13))
        .replace("@DOM_PRELUDE14_JS@", &escape(&part14))
        .replace("@DOM_PRELUDE15_JS@", &escape(&part15))
        .replace("@DOM_PRELUDE16_JS@", &escape(&part16))
        .replace("@DOM_PRELUDE17_JS@", &escape(&part17))
        .replace("@DOM_PRELUDE18_JS@", &escape(&part18))
        .replace("@DOM_PRELUDE19_JS@", &escape(&part19))
        .replace("@DOM_PRELUDE20_JS@", &escape(&part20))
        .replace("@DOM_PRELUDE21_JS@", &escape(&part21))
        .replace("@DOM_PRELUDE22_JS@", &escape(&part22))
        .replace("@DOM_PRELUDE23_JS@", &escape(&part23))
        .replace("@DOM_PRELUDE24_JS@", &escape(&part24))
        .replace("@DOM_PRELUDE25_JS@", &escape(&part25))
        .replace("@DOM_PRELUDE26_JS@", &escape(&part26))
        .replace("@DOM_PRELUDE27_JS@", &escape(&part27))
        .replace("@DOM_PRELUDE28_JS@", &escape(&part28))
        .replace("@DOM_PRELUDE29_JS@", &escape(&part29))
        .replace("@DOM_PRELUDE30_JS@", &escape(&part30))
        .replace("@DOM_PRELUDE31_JS@", &escape(&part31))
        .replace("@DOM_PRELUDE32_JS@", &escape(&part32))
        .replace("@DOM_PRELUDE33_JS@", &escape(&part33))
        .replace("@DOM_PRELUDE34_JS@", &escape(&part34))
        .replace("@DOM_PRELUDE35_JS@", &escape(&part35))
        .replace("@DOM_PRELUDE36_JS@", &escape(&part36))
        .replace("@DOM_PRELUDE37_JS@", &escape(&part37))
        .replace("@DOM_PRELUDE38_JS@", &escape(&part38))
        .replace("@DOM_PRELUDE39_JS@", &escape(&part39))
        .replace("@DOM_PRELUDE40_JS@", &escape(&part40))
        .replace("@DOM_PRELUDE41_JS@", &escape(&part41))
        .replace("@DOM_PRELUDE42_JS@", &escape(&part42))
        .replace("@DOM_PRELUDE43_JS@", &escape(&part43))
        .replace("@DOM_PRELUDE44_JS@", &escape(&part44))
        .replace("@DOM_PRELUDE45_JS@", &escape(&part45))
        .replace("@DOM_PRELUDE46_JS@", &escape(&part46))
        .replace("@DOM_PRELUDE47_JS@", &escape(&part47))
        .replace("@DOM_PRELUDE48_JS@", &escape(&part48))
        .replace("@DOM_PRELUDE49_JS@", &escape(&part49))
        .replace("@DOM_PRELUDE50_JS@", &escape(&part50))
        .replace("@DOM_PRELUDE51_JS@", &escape(&part51))
        .replace("@DOM_PRELUDE52_JS@", &escape(&part52));
    let wrapper_path = out.join("tokjs.tok");
    std::fs::write(&wrapper_path, wrapper).expect("tok-js feature: write wrapper");

    // tokc: TOKC may point at tokc.py (run via python3) or a
    // binary; otherwise discover ../tok-lang/tokc.py the same way.
    let tokc_candidates: Vec<PathBuf> = match env::var_os("TOKC") {
        Some(p) => vec![PathBuf::from(p)],
        None => checkout_candidates(&manifest, "tok-lang", "tok-lang-ci")
            .iter()
            .map(|d| d.join("tokc.py"))
            .collect(),
    };
    let tokc = tokc_candidates
        .iter()
        .find(|p| p.exists())
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "tok-js feature: tokc not found. Tried:{}\n{}",
                tried_list(&tokc_candidates),
                clone_hint(&manifest)
            )
        });
    println!(
        "cargo:warning=tok-js feature: using tokc {}",
        tokc.display()
    );
    let mut cmd = if tokc.extension().is_some_and(|e| e == "py") {
        let mut c = Command::new("python3");
        c.arg(&tokc);
        c
    } else {
        Command::new(&tokc)
    };
    cmd.arg(&wrapper_path)
        // Arena 384 -> 768 MiB (2026-12-29): at 384 the
        // tok realm trapped "arena exhausted" during
        // prelude install and hung, before and after
        // the intl_family parts landed (js.tok pool caps
        // grew past the old arena). BSS is lazy-paged,
        // so the larger arena costs address space, not
        // RSS, until touched.
        .args(["--target", "x86_64", "--lib", "--arena-mib", "768", "-o"])
        .arg(out.join("tokjs"));
    run(&mut cmd, "tokc --lib");

    let cc = env::var("CC").unwrap_or_else(|_| {
        if Command::new("clang").arg("--version").output().is_ok() {
            "clang".into()
        } else {
            "cc".into()
        }
    });
    run(
        Command::new(&cc)
            .arg("-c")
            .arg(out.join("tokjs.s"))
            .arg("-o")
            .arg(out.join("tokjs.o")),
        "assemble tokjs.s",
    );
    let lib = out.join("libtokjs.a");
    let _ = std::fs::remove_file(&lib);
    run(
        Command::new("ar")
            .arg("rcs")
            .arg(&lib)
            .arg(out.join("tokjs.o")),
        "ar libtokjs.a",
    );

    // Snapshot build hash: any change to engine, prelude, or
    // wrapper invalidates a saved startup snapshot (validated
    // in tok_host.rs before restore; mismatch falls back to
    // full reinstall). FNV-1a over the three sources.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for path in [
        js_tok.clone(),
        tok_js_dir.join("wasm_jit.tok"),
        manifest.join("tok/dom_prelude.js"),
        manifest.join("tok/tokjs.tok.in"),
        manifest.join("src/bindings/xml_family.js"),
        manifest.join("src/bindings/dom_core_family.js"),
        manifest.join("src/bindings/css_obs_family.js"),
        manifest.join("src/bindings/worker_canvas_family.js"),
        manifest.join("src/bindings/wintertc_family.js"),
        manifest.join("src/bindings/wasm_family.js"),
        manifest.join("src/bindings/webaudio_family.js"),
        manifest.join("src/bindings/selection_family.js"),
        manifest.join("src/bindings/animation_family.js"),
        manifest.join("src/bindings/service_worker_family.js"),
        manifest.join("src/bindings/media_components_family.js"),
        manifest.join("src/bindings/permissions_devices_family.js"),
        manifest.join("src/bindings/webrtc_family.js"),
        manifest.join("src/bindings/crypto_family.js"),
        manifest.join("src/bindings/file_payment_family.js"),
        manifest.join("src/bindings/tail_family.js"),
        manifest.join("src/bindings/typed_om_family.js"),
        manifest.join("src/bindings/webcodecs_family.js"),
        manifest.join("src/bindings/devices_family.js"),
        manifest.join("src/bindings/popover_fsobs_family.js"),
        manifest.join("src/bindings/web_tail49_family.js"),
        manifest.join("src/bindings/intl_family.js"),
        manifest.join("src/bindings/css_obs_family.js"),
        manifest.join("src/bindings/webgl.js"),
        manifest.join("src/bindings/indexed_db.js"),
    ] {
        let bytes = std::fs::read(&path).unwrap_or_default();
        for b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    println!("cargo:rustc-env=TOKJS_BUILD_HASH={hash:016x}");

    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=tokjs");
    println!("cargo:rustc-link-lib=m");
}
