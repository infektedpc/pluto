//! `pluto-ext` — the extension tool (Record 148, M10 Rec 11).
//!
//! ```text
//! pluto-ext sign <dir> <seed-hex>        sign an extension directory in place
//! pluto-ext keygen                        print a fresh 32-byte seed (hex) — store it yourself
//! pluto-ext verify <dir>                 verify manifest + signature, print the manifest
//! pluto-ext run <dir> [event...]         load the extension, run on-load, print the popup;
//!                                        each event is id:type:value, dispatched in order,
//!                                        re-printing the popup after each one
//! pluto-ext componentize <core.wasm> <out.wasm>
//!                                        wrap a wit-bindgen core module into a component
//! ```
//!
//! `run` is the end-to-end proof: load → popup as native
//! widgets → round-trip. It uses `MemoryTabs` (one tab,
//! `https://example.com`) as the tab provider.

use pluto_ext::{ExtensionHost, MemoryTabs};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn usage() -> ! {
    eprintln!(
        "usage:\n  pluto-ext sign <dir> <seed-hex>\n  pluto-ext keygen\n  pluto-ext verify <dir>\n  pluto-ext run <dir> [id:type:value ...]\n  pluto-ext componentize <core.wasm> <out.wasm>"
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str());
    let code = match cmd {
        Some("sign") => cmd_sign(&args[1..]),
        Some("keygen") => cmd_keygen(),
        Some("verify") => cmd_verify(&args[1..]),
        Some("run") => cmd_run(&args[1..]),
        Some("componentize") => cmd_componentize(&args[1..]),
        _ => usage(),
    };
    std::process::exit(code);
}

fn hex_seed(arg: &str) -> Result<[u8; 32], String> {
    let bytes = hex::decode(arg).map_err(|e| format!("bad seed hex: {e}"))?;
    bytes
        .as_slice()
        .try_into()
        .map_err(|_| "seed must be 32 bytes (64 hex chars)".to_string())
}

fn cmd_keygen() -> i32 {
    let mut seed = [0u8; 32];
    match std::fs::File::open("/dev/urandom") {
        Ok(mut f) => {
            use std::io::Read as _;
            if f.read_exact(&mut seed).is_err() {
                eprintln!("keygen: cannot read /dev/urandom");
                return 1;
            }
        }
        Err(e) => {
            eprintln!("keygen: cannot open /dev/urandom: {e}");
            return 1;
        }
    }
    println!("{}", hex::encode(seed));
    0
}

fn cmd_sign(args: &[String]) -> i32 {
    let (Some(dir), Some(seed_arg)) = (args.first(), args.get(1)) else {
        usage()
    };
    let seed = match hex_seed(seed_arg) {
        Ok(seed) => seed,
        Err(e) => {
            eprintln!("sign: {e}");
            return 1;
        }
    };
    match pluto_ext::sign_extension(Path::new(dir), &seed) {
        Ok(()) => {
            println!("signed {dir}");
            0
        }
        Err(e) => {
            eprintln!("sign: {e}");
            1
        }
    }
}

fn cmd_verify(args: &[String]) -> i32 {
    let Some(dir) = args.first() else { usage() };
    match pluto_ext::verify_extension(Path::new(dir)) {
        Ok(verified) => {
            let ext = &verified.manifest.extension;
            println!("ok: {} {} ({})", ext.name, ext.version, ext.id);
            println!("permissions: {}", verified.manifest.capabilities().map(|c| c.to_string()).unwrap_or_else(|e| e.to_string()));
            println!("entry: {}", ext.entry);
            println!("wasm sha256: {}", hex::encode(verified.wasm_sha256));
            0
        }
        Err(e) => {
            eprintln!("verify: {e}");
            1
        }
    }
}

fn cmd_run(args: &[String]) -> i32 {
    let Some(dir) = args.first() else { usage() };
    let dir = PathBuf::from(dir);
    let mut host = match ExtensionHost::new() {
        Ok(host) => host,
        Err(e) => {
            eprintln!("run: cannot start host: {e}");
            return 1;
        }
    };
    let tabs = Arc::new(MemoryTabs::new(
        "https://example.com",
        "Example Domain",
    ));
    let id = match host.load(&dir, tabs) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("run: load failed: {e}");
            return 1;
        }
    };
    println!("loaded extension {id}");
    match host.popup(&id) {
        Some(Ok(widget)) => println!("popup: {}", widget.summarize()),
        Some(Err(e)) => {
            eprintln!("run: popup malformed: {e}");
            return 1;
        }
        None => println!("popup: (none rendered)"),
    }
    for event in &args[1..] {
        let parts: Vec<&str> = event.splitn(3, ':').collect();
        let (Some(widget_id), Some(event_type)) = (parts.first(), parts.get(1)) else {
            eprintln!("run: bad event {event:?} — want id:type:value");
            return 1;
        };
        let value = parts.get(2).copied().unwrap_or("");
        match host.dispatch_ui_event(&id, widget_id, event_type, value) {
            Ok(Some(widget)) => println!("after {event}: {}", widget.summarize()),
            Ok(None) => println!("after {event}: (no re-render)"),
            Err(e) => {
                eprintln!("run: event failed: {e}");
                return 1;
            }
        }
    }
    0
}

fn cmd_componentize(args: &[String]) -> i32 {
    let (Some(input), Some(output)) = (args.first(), args.get(1)) else {
        usage()
    };
    let bytes = match std::fs::read(input) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("componentize: cannot read {input}: {e}");
            return 1;
        }
    };
    let mut encoder = wit_component::ComponentEncoder::default();
    let component = match encoder.module(&bytes) {
        Ok(encoder) => encoder.validate(true).encode(),
        Err(e) => {
            eprintln!("componentize: {e:#}");
            return 1;
        }
    };
    let component = match component {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("componentize: {e:#}");
            return 1;
        }
    };
    if let Err(e) = std::fs::write(output, &component) {
        eprintln!("componentize: cannot write {output}: {e}");
        return 1;
    }
    println!("componentized {input} -> {output} ({} bytes)", component.len());
    0
}
