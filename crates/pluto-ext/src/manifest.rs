//! Extension manifest + Ed25519 signature verification (Record 148,
//! M10 Rec 11).
//!
//! An extension is a directory holding `manifest.toml` and the
//! `.wasm` component it names. The manifest carries the extension's
//! identity, the permissions it asks for, and an Ed25519 signature
//! that authenticates BOTH the component bytes and the manifest
//! fields — signing only the wasm would let an attacker swap the
//! permissions (or the entry name) without touching the signed
//! bytes.
//!
//! Signing payload, exactly:
//!
//! ```text
//! sha256(wasm_bytes) || name || version || id || permissions.join(",") || entry
//! ```
//!
//! (fields joined with `0x00` separators; permissions in the
//! order written in the manifest). The public key and signature
//! are hex in the `[signature]` table. `sign_extension` takes a
//! 32-byte seed and writes the signature into the manifest; the
//! CLI reads the seed from a file (or `/dev/urandom` for keygen)
//! — no private key is ever stored in the tree. The sample
//! extension's fixture keypair IS committed, on purpose: it is a
//! demo key, labelled as such in the fixture, and the host
//! verifies signatures — it does not trust the key because it is
//! in the tree.

use ed25519_dalek::{Signer, Verifier};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Permissions an extension may ask for: the interfaces in
/// `wit/browser.wit` (`tabs`/`ui` from Record 148, `archive`
/// from Record 172, `identity` for User-Agent switching). An
/// unknown permission is a verification error, never silently
/// dropped — a manifest asking for something the host cannot
/// grant must fail loudly at load, not at first use.
pub const KNOWN_PERMISSIONS: &[&str] = &["tabs", "ui", "archive", "identity"];

/// Hard cap on the component size the host will load: 64 MiB,
/// the same cap as the IPC frames. A bigger file is rejected at
/// verification, before any Wasm is compiled.
pub const MAX_EXTENSION_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("cannot read {0}: {1}")]
    Io(PathBuf, #[source] std::io::Error),
    #[error("manifest.toml is not valid TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("manifest is missing the [extension] table")]
    MissingExtension,
    #[error("manifest is missing the [signature] table — unsigned extensions do not load")]
    MissingSignature,
    #[error("unknown permission {0:?} — known permissions are tabs, ui, archive, identity")]
    UnknownPermission(String),
    #[error("extension id {0:?} is not a valid id (lowercase letters, digits, dashes)")]
    BadId(String),
    #[error("entry {0:?} escapes the extension directory")]
    EntryEscapes(String),
    #[error("entry file {0} is missing")]
    EntryMissing(PathBuf),
    #[error("extension is {0} bytes, over the {MAX_EXTENSION_BYTES}-byte cap")]
    TooBig(usize),
    #[error("signature is not valid hex: {0}")]
    BadSignatureHex(#[source] hex::FromHexError),
    #[error("public key is not valid hex: {0}")]
    BadKeyHex(#[source] hex::FromHexError),
    #[error("signature verification failed — the component or the manifest was tampered with")]
    BadSignature,
    #[error("cannot write manifest {0}: {1}")]
    Write(PathBuf, #[source] std::io::Error),
}

/// The `[extension]` table of `manifest.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionSection {
    pub name: String,
    pub version: String,
    pub id: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    pub entry: String,
}

/// The `[signature]` table of `manifest.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureSection {
    #[serde(rename = "public-key")]
    pub public_key: String,
    pub signature: String,
}

/// A parsed `manifest.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub extension: ExtensionSection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<SignatureSection>,
}

impl ExtensionManifest {
    /// The permissions, validated against the known set.
    pub fn capabilities(&self) -> Result<Capabilities, ManifestError> {
        let mut caps = Capabilities::default();
        for perm in &self.extension.permissions {
            match perm.as_str() {
                "tabs" => caps.tabs = true,
                "ui" => caps.ui = true,
                "archive" => caps.archive = true,
                "identity" => caps.identity = true,
                other => return Err(ManifestError::UnknownPermission(other.to_string())),
            }
        }
        Ok(caps)
    }

    fn validate_id(&self) -> Result<(), ManifestError> {
        let id = &self.extension.id;
        let ok = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if ok {
            Ok(())
        } else {
            Err(ManifestError::BadId(id.clone()))
        }
    }
}

/// What the host links into this extension's store. One bit per
/// interface in `wit/browser.wit`; an interface the manifest did
/// not ask for is never linked, so the component cannot even
/// instantiate against it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub tabs: bool,
    pub ui: bool,
    /// Record 172: capture-active-tab + loopback post-json.
    pub archive: bool,
    /// User-Agent profile listing/switching (`identity`).
    pub identity: bool,
}

/// A verified extension directory: manifest + component bytes.
#[derive(Debug)]
pub struct VerifiedExtension {
    pub manifest: ExtensionManifest,
    pub wasm_bytes: Vec<u8>,
    /// sha256 of the component bytes (the value the signature
    /// covers, alongside the manifest fields).
    pub wasm_sha256: [u8; 32],
}

/// Read and parse `manifest.toml` from an extension directory.
pub fn load_manifest(dir: &Path) -> Result<ExtensionManifest, ManifestError> {
    let path = dir.join("manifest.toml");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| ManifestError::Io(path.clone(), e))?;
    let manifest: ExtensionManifest = toml::from_str(&text)?;
    if manifest.extension.name.is_empty() || manifest.extension.version.is_empty() {
        return Err(ManifestError::MissingExtension);
    }
    manifest.validate_id()?;
    Ok(manifest)
}

/// The exact bytes the Ed25519 signature covers.
pub fn signing_payload(manifest: &ExtensionManifest, wasm_sha256: &[u8; 32]) -> Vec<u8> {
    let ext = &manifest.extension;
    let mut payload = Vec::with_capacity(32 + 128);
    payload.extend_from_slice(wasm_sha256);
    for field in [
        ext.name.as_str(),
        ext.version.as_str(),
        ext.id.as_str(),
        &ext.permissions.join(","),
        ext.entry.as_str(),
    ] {
        payload.extend_from_slice(field.as_bytes());
        payload.push(0);
    }
    payload
}

/// Verify an extension directory: manifest parses, entry exists
/// and stays inside the directory, size is capped, and the
/// Ed25519 signature over the component bytes + manifest fields
/// checks out against the manifest's public key.
pub fn verify_extension(dir: &Path) -> Result<VerifiedExtension, ManifestError> {
    let manifest = load_manifest(dir)?;
    let caps = manifest.capabilities()?;
    let _ = caps;
    let entry = &manifest.extension.entry;
    let entry_path = Path::new(entry);
    if entry_path.is_absolute() || entry_path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(ManifestError::EntryEscapes(entry.clone()));
    }
    let wasm_path = dir.join(entry_path);
    let wasm_bytes = match std::fs::read(&wasm_path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ManifestError::EntryMissing(wasm_path));
        }
        Err(e) => return Err(ManifestError::Io(wasm_path, e)),
    };
    if wasm_bytes.len() > MAX_EXTENSION_BYTES {
        return Err(ManifestError::TooBig(wasm_bytes.len()));
    }
    let signature = manifest
        .signature
        .as_ref()
        .ok_or(ManifestError::MissingSignature)?;
    let public_key = hex::decode(&signature.public_key)
        .map_err(ManifestError::BadKeyHex)?;
    let signature_bytes = hex::decode(&signature.signature)
        .map_err(ManifestError::BadSignatureHex)?;
    let verifying_key = ed25519_dalek::VerifyingKey::from_bytes(
        public_key
            .as_slice()
            .try_into()
            .map_err(|_| ManifestError::BadSignature)?,
    )
    .map_err(|_| ManifestError::BadSignature)?;
    let signature = ed25519_dalek::Signature::from_bytes(
        &signature_bytes
            .as_slice()
            .try_into()
            .map_err(|_| ManifestError::BadSignature)?,
    );
    let wasm_sha256: [u8; 32] = Sha256::digest(&wasm_bytes).into();
    let payload = signing_payload(&manifest, &wasm_sha256);
    verifying_key
        .verify(&payload, &signature)
        .map_err(|_| ManifestError::BadSignature)?;
    Ok(VerifiedExtension {
        manifest,
        wasm_bytes,
        wasm_sha256,
    })
}

/// Sign an extension directory in place: reads the component,
/// signs the payload with the 32-byte seed, and writes the
/// public key + signature into `manifest.toml`. The manifest is
/// rewritten canonically (comments are not preserved).
pub fn sign_extension(dir: &Path, seed: &[u8; 32]) -> Result<(), ManifestError> {
    let mut manifest = load_manifest(dir)?;
    let entry_path = Path::new(&manifest.extension.entry);
    let wasm_path = dir.join(entry_path);
    let wasm_bytes = std::fs::read(&wasm_path)
        .map_err(|e| ManifestError::Io(wasm_path.clone(), e))?;
    let wasm_sha256: [u8; 32] = Sha256::digest(&wasm_bytes).into();
    let signing_key = ed25519_dalek::SigningKey::from_bytes(seed);
    let payload = signing_payload(&manifest, &wasm_sha256);
    let signature = signing_key.sign(&payload);
    manifest.signature = Some(SignatureSection {
        public_key: hex::encode(signing_key.verifying_key().as_bytes()),
        signature: hex::encode(signature.to_bytes()),
    });
    let text = toml::to_string(&manifest).map_err(|e| {
        ManifestError::Io(dir.join("manifest.toml"), std::io::Error::other(e))
    })?;
    let path = dir.join("manifest.toml");
    std::fs::write(&path, text).map_err(|e| ManifestError::Write(path, e))?;
    Ok(())
}

impl fmt::Display for Capabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.tabs {
            parts.push("tabs");
        }
        if self.ui {
            parts.push("ui");
        }
        if self.archive {
            parts.push("archive");
        }
        if self.identity {
            parts.push("identity");
        }
        write!(f, "{}", parts.join(","))
    }
}
