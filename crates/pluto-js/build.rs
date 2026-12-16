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
    // DOM family 1 prelude (C11): embedded as an escaped Tok
    // string literal the wrapper evals once at init.
    let prelude = std::fs::read_to_string(manifest.join("tok/dom_prelude.js"))
        .expect("tok-js feature: read tok/dom_prelude.js");
    let mut escaped = String::with_capacity(prelude.len());
    for c in prelude.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            _ => escaped.push(c),
        }
    }
    let wrapper = template
        .replace("@TOK_JS@", &js_tok.display().to_string())
        .replace("@DOM_PRELUDE_JS@", &escaped);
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
        .args(["--target", "x86_64", "--lib", "-o"])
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

    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=tokjs");
    println!("cargo:rustc-link-lib=m");
}
