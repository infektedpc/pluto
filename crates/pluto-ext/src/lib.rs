//! Pluto native-Wasm extension host (Record 148, M10 Rec 11).
//!
//! Extensions are Wasm components speaking the `pluto:browser`
//! contract (`wit/browser.wit`: `tabs` + `ui`, plus
//! `archive` capture/vault-upload from Record 172 and
//! `identity` User-Agent switching). The host is
//! wasmtime 51 with fuel + epoch interruption, per-extension
//! memory caps, a locked-down WASI context (zero ambient
//! authority), and a capability-gated linker — an interface the
//! manifest did not grant is never linked, so the component
//! cannot even instantiate against it.
//!
//! Native Wasm only — no Chrome/Firefox WebExtension support,
//! ever.

pub mod host;
pub mod manifest;
pub mod popup;

pub use host::{
    ArchiveProvider, CapturedAsset, DenyArchive, DenyIdentity, ExtensionHost,
    IdentityProvider, IdentityState, MemoryTabs, PageSnapshot, TabInfo, TabProvider,
    UaProfileInfo, post_json_loopback,
};
pub use manifest::{
    Capabilities, ExtensionManifest, ManifestError, VerifiedExtension, sign_extension,
    verify_extension,
};
pub use popup::{NativeWidget, PopupError, map_popup};
