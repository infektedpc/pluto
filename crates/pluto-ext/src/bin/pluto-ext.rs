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
//! `https://example.com`) as the tab provider and a fake
//! in-memory identity provider (the first-party User-Agent
//! catalog) so identity extensions like the UA Switcher can
//! be driven from the terminal; every identity state change
//! the guest makes is printed. Event widget ids may contain
//! `:` (the switcher's radios are `ua:<key>`), so events are
//! split on the `:click:` / `:change:` separator, not the
//! first colon.

use pluto_ext::{
    DenyArchive, ExtensionHost, IdentityProvider, IdentityState, MemoryTabs, UaProfileInfo,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The first-party User-Agent catalog (key, label, section),
/// in popup order. The browser shell owns the real catalog
/// and the wire strings; this fake exists so `run` can drive
/// the UA Switcher guest end to end.
const UA_CATALOG: &[(&str, &str, &str)] = &[
    ("pluto", "Default", "Default"),
    ("windows-firefox", "Windows / Firefox 161", "Desktop"),
    ("linux-firefox", "Linux / Firefox 161", "Desktop"),
    ("freebsd-firefox", "FreeBSD / Firefox 161", "Desktop"),
    ("macos-safari", "Mac OS X / Safari 26", "Desktop"),
    ("windows-edge", "Windows / Edge 145", "Desktop"),
    ("windows-chrome", "Windows / Chrome 158", "Desktop"),
    ("windows-firefox-esr", "Windows / Firefox 153 ESR", "Desktop"),
    ("macos-chrome", "Mac OS X / Chrome 158", "Desktop"),
    ("linux-chrome", "Linux / Chrome 158", "Desktop"),
    ("macos-firefox", "Mac OS X / Firefox 161", "Desktop"),
    ("linux-webkit", "Linux / WebKit", "Desktop"),
    ("windows-webkit", "Windows / WebKit (legacy Safari)", "Desktop"),
    ("android-phone-firefox", "Android Phone / Firefox 161", "Mobile"),
    ("android-phone-chrome", "Android Phone / Chrome 158", "Mobile"),
    ("android-tablet-firefox", "Android Tablet / Firefox 161", "Mobile"),
    ("android-tablet-chrome", "Android Tablet / Chrome 158", "Mobile"),
    ("iphone-safari", "iPhone / Safari 26", "Mobile"),
    ("ipad-safari", "iPad / Safari 26", "Mobile"),
    ("iphone-chrome", "iPhone / Chrome 158", "Mobile"),
    ("iphone-firefox", "iPhone / Firefox 161", "Mobile"),
];

/// Fake in-memory identity provider for `run`: holds the
/// switch state, prints every change the guest makes. The
/// `current_ua` it reports is a labelled fake derived from
/// the active key — the real wire string is the shell's.
struct FakeIdentity {
    state: Mutex<IdentityState>,
}

impl FakeIdentity {
    fn new() -> Self {
        Self {
            state: Mutex::new(IdentityState {
                active_key: "pluto".to_string(),
                override_for_domain: false,
                random_mode: false,
                current_domain: "example.com".to_string(),
                current_ua: "Pluto (fake CLI identity)".to_string(),
            }),
        }
    }

    fn describe(&self) -> String {
        let state = self.state.lock().unwrap();
        format!(
            "active={} override-for-domain={} random-mode={} domain={} ua={:?}",
            state.active_key,
            state.override_for_domain,
            state.random_mode,
            state.current_domain,
            state.current_ua
        )
    }
}

impl IdentityProvider for FakeIdentity {
    fn profiles(&self) -> Vec<UaProfileInfo> {
        let active = self.state.lock().unwrap().active_key.clone();
        UA_CATALOG
            .iter()
            .map(|(key, label, section)| UaProfileInfo {
                key: key.to_string(),
                label: label.to_string(),
                section: section.to_string(),
                active: *key == active,
            })
            .collect()
    }

    fn state(&self) -> IdentityState {
        self.state.lock().unwrap().clone()
    }

    fn set_active(&self, key: &str) -> Result<String, String> {
        let Some((_, label, _)) = UA_CATALOG.iter().find(|(k, _, _)| *k == key) else {
            return Err(format!("unknown User-Agent profile {key:?}"));
        };
        {
            let mut state = self.state.lock().unwrap();
            state.active_key = key.to_string();
            state.current_ua = format!("{label} (fake CLI identity)");
        }
        println!("identity: {}", self.describe());
        Ok(format!("User-Agent set to {label}"))
    }

    fn set_override_for_domain(&self, enabled: bool) -> Result<String, String> {
        self.state.lock().unwrap().override_for_domain = enabled;
        println!("identity: {}", self.describe());
        Ok(if enabled {
            "Override for Domain on".to_string()
        } else {
            "Override for Domain off".to_string()
        })
    }

    fn set_random_mode(&self, enabled: bool) -> Result<String, String> {
        self.state.lock().unwrap().random_mode = enabled;
        println!("identity: {}", self.describe());
        Ok(if enabled {
            "Random Mode on".to_string()
        } else {
            "Random Mode off".to_string()
        })
    }

    fn open_preferences(&self) -> Result<String, String> {
        println!("identity: open-preferences requested (fake CLI provider)");
        Ok("Preferences requested".to_string())
    }
}

/// Split an `id:type:value` event. Widget ids may contain
/// `:` (UA Switcher radios are `ua:<key>`), so split on the
/// known `:click:` / `:change:` separator when present.
fn parse_event(event: &str) -> Option<(&str, &str, &str)> {
    for sep in [":click:", ":change:"] {
        if let Some(at) = event.find(sep) {
            return Some((
                &event[..at],
                &sep[1..sep.len() - 1],
                &event[at + sep.len()..],
            ));
        }
    }
    let mut parts = event.splitn(3, ':');
    Some((parts.next()?, parts.next()?, parts.next().unwrap_or("")))
}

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
    let identity = Arc::new(FakeIdentity::new());
    let id = match host.load_full(
        &dir,
        tabs,
        Arc::new(DenyArchive),
        identity.clone(),
    ) {
        Ok(id) => id,
        Err(e) => {
            eprintln!("run: load failed: {e}");
            return 1;
        }
    };
    println!("loaded extension {id}");
    println!("identity: {}", identity.describe());
    match host.popup(&id) {
        Some(Ok(widget)) => println!("popup: {}", widget.summarize()),
        Some(Err(e)) => {
            eprintln!("run: popup malformed: {e}");
            return 1;
        }
        None => println!("popup: (none rendered)"),
    }
    for event in &args[1..] {
        let Some((widget_id, event_type, value)) = parse_event(event) else {
            eprintln!("run: bad event {event:?} — want id:type:value");
            return 1;
        };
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
