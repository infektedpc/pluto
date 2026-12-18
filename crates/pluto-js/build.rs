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
//! * `TOK_JS_DIR` — directory containing `js.tok`
//!   (default: `<workspace>/tok-js` relative to this crate)
//! * `TOKC` — path to `tokc.py` or a tokc binary
//!   (default: `<workspace>/tok-lang/tokc.py`, run with python3)
//! * `CC` — assembler driver for the `.s` -> `.o` step
//!   (default: `clang`, then `cc`)
//!
//! Only x86_64 Linux is supported in stage 1 (tok-js's JIT target);
//! enabling the feature elsewhere fails the build honestly rather
//! than silently shipping an interpreted-only engine.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn run(cmd: &mut Command, what: &str) {
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("tok-js feature: cannot run {what}: {e}"));
    if !status.success() {
        panic!("tok-js feature: {what} failed with {status}");
    }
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
    // crates/pluto-js -> workspace root is four levels up in the
    // sandbox layout (pluto/crates/pluto-js, tok-js and tok-lang are
    // siblings of the pluto repo's parent). Env overrides win.
    let workspace = manifest
        .ancestors()
        .nth(4)
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| manifest.clone());

    let tok_js_dir = env::var_os("TOK_JS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace.join("tok-js"));
    let js_tok = tok_js_dir.join("js.tok");
    if !js_tok.exists() {
        panic!(
            "tok-js feature: js.tok not found at {} — set TOK_JS_DIR \
             to the tok-js checkout",
            js_tok.display()
        );
    }
    println!("cargo:rerun-if-changed={}", js_tok.display());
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
    let part9 = std::fs::read_to_string(manifest.join("src/bindings/indexed_db.js"))
        .expect("tok-js feature: read src/bindings/indexed_db.js")
        // tok-js has no Object.is and its builtins are
        // immutable; part 7 installs __plutoObjectIs.
        .replace("Object.is(", "__plutoObjectIs(")
        // tok-js slice(0, Infinity) is empty; getAll's
        // unlimited limit rides a filter instead.
        .replace(
            ".slice(0, limit)",
            ".filter(function (_, __i) { return __i < limit; })",
        );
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
        .replace("@DOM_PRELUDE18_JS@", &escape(&part18));
    let wrapper_path = out.join("tokjs.tok");
    std::fs::write(&wrapper_path, wrapper).expect("tok-js feature: write wrapper");

    // tokc: TOKC may point at tokc.py (run via python3) or a binary.
    let tokc = env::var_os("TOKC")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace.join("tok-lang/tokc.py"));
    if !tokc.exists() {
        panic!(
            "tok-js feature: tokc not found at {} — set TOKC to \
             tokc.py or a tokc binary",
            tokc.display()
        );
    }
    let mut cmd = if tokc.extension().is_some_and(|e| e == "py") {
        let mut c = Command::new("python3");
        c.arg(&tokc);
        c
    } else {
        Command::new(&tokc)
    };
    cmd.arg(&wrapper_path)
        .args(["--target", "x86_64", "--lib", "--arena-mib", "288", "-o"])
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
        manifest.join("tok/dom_prelude.js"),
        manifest.join("tok/tokjs.tok.in"),
        manifest.join("src/bindings/xml_family.js"),
        manifest.join("src/bindings/dom_core_family.js"),
        manifest.join("src/bindings/css_obs_family.js"),
        manifest.join("src/bindings/worker_canvas_family.js"),
        manifest.join("src/bindings/wintertc_family.js"),
        manifest.join("src/bindings/wasm_family.js"),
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
