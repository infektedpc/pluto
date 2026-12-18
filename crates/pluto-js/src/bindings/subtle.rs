//! `crypto.subtle` (record 164: Joel's API queue — Shadow DOM
//! 160, embed split 161, worker extraction 162, README 163,
//! then this). Real cryptography only, nothing faked:
//!
//! * `digest` — SHA-1/256/384/512 (RustCrypto `sha1`/`sha2`).
//! * `generateKey` / `importKey` / `exportKey` — AES-GCM,
//!   AES-CBC (128/192/256), HMAC (SHA-256/384/512), and raw
//!   HKDF/PBKDF2 base keys; `raw` and `jwk` formats (`spki` /
//!   `pkcs8` are asymmetric formats and reject
//!   `NotSupportedError` for these symmetric keys, per spec).
//! * `encrypt` / `decrypt` — AES-GCM (`iv`, `additionalData`,
//!   `tagLength` 32/64/96/104/112/120/128) and AES-CBC
//!   (PKCS#7 padding), via RustCrypto `aes-gcm` / `cbc`+`aes`.
//! * `sign` / `verify` — HMAC (`hmac` crate), constant-time
//!   verification through the crate's `verify_slice`.
//! * `deriveBits` / `deriveKey` — HKDF and PBKDF2
//!   (`hkdf` / `pbkdf2` crates).
//!
//! RustCrypto over `ring` (already in the tree for TLS):
//! `ring` has no AES-CBC and no SHA-1 digest for general use,
//! both of which WebCrypto requires, so one consistent
//! RustCrypto stack covers the whole surface. No hand-rolled
//! primitives anywhere; key material comes from the OS RNG
//! (`/dev/urandom`, the same source as `getRandomValues`).
//!
//! Shape: the JS shim below does WebIDL-flavoured argument
//! normalisation and owns the `CryptoKey` objects; each key
//! object maps (JS-side `WeakMap`) to a small integer id into
//! the Rust-side key store captured by the `subtleCall`
//! closure. Rust stores no JS values — ids and key bytes
//! only, the bindings rule. Every operation re-validates
//! usages and algorithm match Rust-side, so a tampered shim
//! cannot widen a key's usages. All methods are `async`, so
//! validation failures reject the promise instead of throwing
//! synchronously, as the spec requires.
//!
//! Secure contexts: Pluto has no secure-context gating
//! anywhere yet (`getRandomValues` is ungated, `isSecureContext`
//! does not exist), so `subtle` matches — present everywhere
//! `crypto` is. Gating it alone would be a half-measure that
//! breaks local/file pages; when secure contexts land, both
//! move together.
//!
//! Not built, absent or rejecting rather than faked: RSA /
//! ECDSA / ECDH / Ed25519 / X25519 asymmetric operations,
//! `wrapKey` / `unwrapKey` (reject `NotSupportedError`),
//! AES-CTR / AES-KW, SHA-3. AES-GCM IVs must be 12 bytes
//! (the `aes-gcm` crate's nonce size; other lengths reject
//! `OperationError` — browsers accept arbitrary IV lengths).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use aes::{Aes128, Aes192, Aes256};
use aes_gcm::aead::{Aead, KeyInit as _, Payload};
use aes_gcm::{AesGcm, Nonce};
use hmac::{Hmac, Mac};
use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, TypedArray};
use serde_json::{Value as Json, json};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::bindings::registry;

/// One stored key. `material` is the raw key bytes (for
/// HKDF/PBKDF2 base keys, the input keying material /
/// password). Never leaves Rust except through `exportKey`
/// on an extractable key.
struct StoredKey {
    /// Canonical algorithm name: "AES-GCM", "AES-CBC", "HMAC",
    /// "HKDF", "PBKDF2".
    alg: &'static str,
    /// Hash name for HMAC keys ("SHA-256" etc.).
    hash: Option<&'static str>,
    material: Vec<u8>,
    extractable: bool,
    usages: Vec<String>,
}

type KeyStore = Rc<RefCell<HashMap<u64, StoredKey>>>;

/// A WebCrypto-shaped error: DOMException name + message.
struct CryptoError {
    name: &'static str,
    message: String,
}

fn err(name: &'static str, message: impl Into<String>) -> CryptoError {
    CryptoError {
        name,
        message: message.into(),
    }
}

fn op_err(message: impl Into<String>) -> CryptoError {
    err("OperationError", message)
}

fn not_supported(message: impl Into<String>) -> CryptoError {
    err("NotSupportedError", message)
}

fn invalid_access(message: impl Into<String>) -> CryptoError {
    err("InvalidAccessError", message)
}

fn data_err(message: impl Into<String>) -> CryptoError {
    err("DataError", message)
}

fn syntax_err(message: impl Into<String>) -> CryptoError {
    err("SyntaxError", message)
}

type CryptoResult<T> = Result<T, CryptoError>;

/// Canonical hash name, or `None` for an unrecognised one.
fn canonical_hash(name: &str) -> Option<&'static str> {
    match name.to_ascii_uppercase().as_str() {
        "SHA-1" => Some("SHA-1"),
        "SHA-256" => Some("SHA-256"),
        "SHA-384" => Some("SHA-384"),
        "SHA-512" => Some("SHA-512"),
        _ => None,
    }
}

fn hash_output_len(hash: &str) -> usize {
    match hash {
        "SHA-1" => 20,
        "SHA-256" => 32,
        "SHA-384" => 48,
        _ => 64,
    }
}

/// HMAC block size in bits — the default generated HMAC key
/// length when the caller does not specify one.
fn hash_block_bits(hash: &str) -> usize {
    match hash {
        "SHA-384" | "SHA-512" => 1024,
        _ => 512,
    }
}

fn digest_bytes(hash: &str, data: &[u8]) -> Vec<u8> {
    match hash {
        "SHA-1" => Sha1::digest(data).to_vec(),
        "SHA-256" => Sha256::digest(data).to_vec(),
        "SHA-384" => Sha384::digest(data).to_vec(),
        _ => Sha512::digest(data).to_vec(),
    }
}

/// OS randomness via `getrandom(2)` -- no `/dev/urandom`
/// open, so sandboxed realms (renderer chroot has no
/// `/dev`; tok worker children likewise) keep working
/// crypto. Shared by subtle, `getRandomValues`, and the
/// tok host random op.
pub(crate) fn os_random_bytes(buf: &mut [u8]) -> std::io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let ret = unsafe {
            libc::getrandom(
                buf[filled..].as_mut_ptr() as *mut libc::c_void,
                buf.len() - filled,
                0,
            )
        };
        if ret < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if ret == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "getrandom returned 0",
            ));
        }
        filled += ret as usize;
    }
    Ok(())
}

/// OS randomness, same source as `getRandomValues`.
fn random_bytes(n: usize) -> CryptoResult<Vec<u8>> {
    let mut buf = vec![0u8; n];
    os_random_bytes(&mut buf).map_err(|e| op_err(format!("crypto: OS RNG unavailable: {e}")))?;
    Ok(buf)
}

/// Usages recognised for an algorithm, per the WebCrypto
/// registry. `None` = algorithm not implemented here.
fn recognised_usages(alg: &str) -> Option<&'static [&'static str]> {
    match alg {
        "AES-GCM" | "AES-CBC" => Some(&["encrypt", "decrypt", "wrapKey", "unwrapKey"]),
        "HMAC" => Some(&["sign", "verify"]),
        "HKDF" | "PBKDF2" => Some(&["deriveKey", "deriveBits"]),
        _ => None,
    }
}

/// Validate a usage list for key creation (generate/import/
/// derive): every usage recognised for the algorithm, and a
/// secret key with no usages is a `SyntaxError`.
fn validate_usages(alg: &str, usages: &[String]) -> CryptoResult<()> {
    let recognised = recognised_usages(alg)
        .ok_or_else(|| not_supported(format!("unsupported algorithm: {alg}")))?;
    for usage in usages {
        if !recognised.contains(&usage.as_str()) {
            return Err(syntax_err(format!(
                "usage '{usage}' is not recognised for {alg}"
            )));
        }
    }
    if usages.is_empty() {
        return Err(syntax_err("usages must not be empty for a secret key"));
    }
    Ok(())
}

fn require_usage(key: &StoredKey, usage: &str) -> CryptoResult<()> {
    if key.usages.iter().any(|u| u == usage) {
        Ok(())
    } else {
        Err(invalid_access(format!(
            "key usages do not include '{usage}'"
        )))
    }
}

/// The `algorithm` object reported on the `CryptoKey`.
fn algorithm_json(key: &StoredKey) -> Json {
    match key.alg {
        "AES-GCM" | "AES-CBC" => json!({
            "name": key.alg,
            "length": key.material.len() * 8,
        }),
        "HMAC" => json!({
            "name": "HMAC",
            "hash": { "name": key.hash.unwrap_or("SHA-256") },
            "length": key.material.len() * 8,
        }),
        other => json!({ "name": other }),
    }
}

/// JWK `alg` value for a key, when one is defined.
fn jwk_alg(key: &StoredKey) -> Option<String> {
    match key.alg {
        "AES-GCM" => Some(format!("A{}GCM", key.material.len() * 8)),
        "AES-CBC" => Some(format!("A{}CBC", key.material.len() * 8)),
        "HMAC" => Some(
            match key.hash {
                Some("SHA-256") => "HS256",
                Some("SHA-384") => "HS384",
                Some("SHA-512") => "HS512",
                _ => return None,
            }
            .to_string(),
        ),
        _ => None,
    }
}

fn b64url_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn b64url_decode(text: &str) -> CryptoResult<Vec<u8>> {
    use base64::Engine as _;
    // JWK uses unpadded base64url; tolerate padding anyway.
    let trimmed = text.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|_| data_err("invalid base64url in JWK"))
}

/// Request fields, pulled from the JSON the shim sends.
struct Req<'a> {
    json: &'a Json,
}

impl Req<'_> {
    fn str_field(&self, name: &str) -> Option<&str> {
        self.json.get(name).and_then(Json::as_str)
    }
    fn bool_field(&self, name: &str) -> bool {
        self.json.get(name).and_then(Json::as_bool).unwrap_or(false)
    }
    fn u64_field(&self, name: &str) -> Option<u64> {
        self.json.get(name).and_then(Json::as_u64)
    }
    fn usages(&self) -> Vec<String> {
        self.json
            .get("usages")
            .and_then(Json::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// What an operation returns to the shim: raw bytes (becomes
/// an `ArrayBuffer`), a JSON value (key metadata / JWK), or
/// a boolean (verify).
enum Outcome {
    Bytes(Vec<u8>),
    Json(Json),
    Bool(bool),
}

/// Insert a key and describe it for the shim.
fn store_key(store: &KeyStore, next_id: &Cell<u64>, key: StoredKey) -> Outcome {
    let id = next_id.get();
    next_id.set(id + 1);
    let meta = json!({
        "id": id,
        "type": "secret",
        "extractable": key.extractable,
        "algorithm": algorithm_json(&key),
        "usages": key.usages,
    });
    store.borrow_mut().insert(id, key);
    Outcome::Json(meta)
}

fn get_key<'a>(
    store: &'a std::cell::Ref<'a, HashMap<u64, StoredKey>>,
    req: &Req,
) -> CryptoResult<&'a StoredKey> {
    let id = req
        .u64_field("keyId")
        .ok_or_else(|| invalid_access("not a CryptoKey"))?;
    store
        .get(&id)
        .ok_or_else(|| invalid_access("unknown CryptoKey"))
}

/// AES key length check shared by generate/import/derive.
fn check_aes_length(bits: usize) -> CryptoResult<()> {
    if [128, 192, 256].contains(&bits) {
        Ok(())
    } else {
        Err(op_err(format!(
            "AES key length must be 128, 192 or 256 bits, got {bits}"
        )))
    }
}

fn op_digest(req: &Req, data: &[u8]) -> CryptoResult<Outcome> {
    let name = req.str_field("hash").unwrap_or("");
    let hash = canonical_hash(name)
        .ok_or_else(|| not_supported(format!("unsupported digest algorithm: {name}")))?;
    Ok(Outcome::Bytes(digest_bytes(hash, data)))
}

fn op_generate_key(store: &KeyStore, next_id: &Cell<u64>, req: &Req) -> CryptoResult<Outcome> {
    let alg = req.str_field("alg").unwrap_or("");
    let usages = req.usages();
    validate_usages(alg, &usages)?;
    let extractable = req.bool_field("extractable");
    let key = match alg {
        "AES-GCM" | "AES-CBC" => {
            let bits = req
                .u64_field("length")
                .ok_or_else(|| op_err("AES generateKey requires a length"))?
                as usize;
            check_aes_length(bits)?;
            StoredKey {
                alg: if alg == "AES-GCM" {
                    "AES-GCM"
                } else {
                    "AES-CBC"
                },
                hash: None,
                material: random_bytes(bits / 8)?,
                extractable,
                usages,
            }
        }
        "HMAC" => {
            let hash_name = req.str_field("hash").unwrap_or("");
            let hash = canonical_hash(hash_name)
                .filter(|h| *h != "SHA-1")
                .ok_or_else(|| not_supported(format!("unsupported HMAC hash: {hash_name}")))?;
            let bits = req
                .u64_field("length")
                .map(|n| n as usize)
                .unwrap_or_else(|| hash_block_bits(hash));
            if bits == 0 {
                return Err(op_err("HMAC key length must not be zero"));
            }
            StoredKey {
                alg: "HMAC",
                hash: Some(hash),
                material: random_bytes(bits.div_ceil(8))?,
                extractable,
                usages,
            }
        }
        "HKDF" | "PBKDF2" => {
            return Err(not_supported(format!(
                "{alg} keys are imported, not generated"
            )));
        }
        other => return Err(not_supported(format!("unsupported algorithm: {other}"))),
    };
    Ok(store_key(store, next_id, key))
}

/// Build a stored key from raw material + algorithm params.
/// Shared by `importKey` (raw/jwk) and `deriveKey`.
fn key_from_material(
    alg: &str,
    hash: Option<&str>,
    mut material: Vec<u8>,
    extractable: bool,
    usages: Vec<String>,
    length_bits: Option<usize>,
) -> CryptoResult<StoredKey> {
    validate_usages(alg, &usages)?;
    match alg {
        "AES-GCM" | "AES-CBC" => {
            check_aes_length(material.len() * 8)
                .map_err(|_| data_err("AES key data must be 16, 24 or 32 bytes"))?;
            Ok(StoredKey {
                alg: if alg == "AES-GCM" {
                    "AES-GCM"
                } else {
                    "AES-CBC"
                },
                hash: None,
                material,
                extractable,
                usages,
            })
        }
        "HMAC" => {
            let hash_name = hash.unwrap_or("");
            let hash = canonical_hash(hash_name)
                .filter(|h| *h != "SHA-1")
                .ok_or_else(|| not_supported(format!("unsupported HMAC hash: {hash_name}")))?;
            if material.is_empty() {
                return Err(data_err("HMAC key data must not be empty"));
            }
            // A specified length shorter than the data truncates
            // the key to that many bits (byte-aligned lengths
            // only here); longer than the data is a DataError.
            if let Some(bits) = length_bits {
                if bits == 0 || bits > material.len() * 8 {
                    return Err(data_err("HMAC length exceeds the key data"));
                }
                material.truncate(bits.div_ceil(8));
            }
            Ok(StoredKey {
                alg: "HMAC",
                hash: Some(hash),
                material,
                extractable,
                usages,
            })
        }
        "HKDF" | "PBKDF2" => {
            if extractable {
                return Err(syntax_err(format!("{alg} keys must not be extractable")));
            }
            Ok(StoredKey {
                alg: if alg == "HKDF" { "HKDF" } else { "PBKDF2" },
                hash: None,
                material,
                extractable,
                usages,
            })
        }
        other => Err(not_supported(format!("unsupported algorithm: {other}"))),
    }
}

fn op_import_key(
    store: &KeyStore,
    next_id: &Cell<u64>,
    req: &Req,
    data: &[u8],
) -> CryptoResult<Outcome> {
    let format = req.str_field("format").unwrap_or("");
    let alg = req.str_field("alg").unwrap_or("");
    let usages = req.usages();
    let extractable = req.bool_field("extractable");
    let material = match format {
        "raw" => data.to_vec(),
        "jwk" => {
            let jwk = req
                .json
                .get("jwk")
                .ok_or_else(|| data_err("jwk import requires a JWK object"))?;
            if jwk.get("kty").and_then(Json::as_str) != Some("oct") {
                return Err(data_err("only oct JWK keys are supported"));
            }
            if let Some(ext) = jwk.get("ext").and_then(Json::as_bool)
                && extractable
                && !ext
            {
                return Err(data_err("JWK ext is false but extractable is true"));
            }
            if let Some(ops) = jwk.get("key_ops").and_then(Json::as_array) {
                for usage in &usages {
                    if !ops.iter().any(|o| o.as_str() == Some(usage.as_str())) {
                        return Err(data_err(format!(
                            "usage '{usage}' is not in the JWK key_ops"
                        )));
                    }
                }
            }
            let k = jwk
                .get("k")
                .and_then(Json::as_str)
                .ok_or_else(|| data_err("JWK is missing 'k'"))?;
            b64url_decode(k)?
        }
        "spki" | "pkcs8" => {
            return Err(not_supported(format!(
                "{format} is an asymmetric key format; {alg} keys import as raw/jwk"
            )));
        }
        other => return Err(not_supported(format!("unsupported key format: {other}"))),
    };
    let key = key_from_material(
        alg,
        req.str_field("hash"),
        material,
        extractable,
        usages,
        req.u64_field("length").map(|n| n as usize),
    )?;
    // A JWK alg member, when present, must agree with the key.
    if format == "jwk"
        && let Some(claimed) = req
            .json
            .get("jwk")
            .and_then(|j| j.get("alg"))
            .and_then(Json::as_str)
        && jwk_alg(&key).as_deref() != Some(claimed)
    {
        return Err(data_err(format!(
            "JWK alg '{claimed}' does not match the import algorithm"
        )));
    }
    Ok(store_key(store, next_id, key))
}

fn op_export_key(store: &KeyStore, req: &Req) -> CryptoResult<Outcome> {
    let format = req.str_field("format").unwrap_or("");
    let borrowed = store.borrow();
    let key = get_key(&borrowed, req)?;
    if !key.extractable {
        return Err(invalid_access("key is not extractable"));
    }
    match format {
        "raw" => {
            if key.alg == "HKDF" || key.alg == "PBKDF2" {
                return Err(invalid_access(format!(
                    "{} keys cannot be exported",
                    key.alg
                )));
            }
            Ok(Outcome::Bytes(key.material.clone()))
        }
        "jwk" => {
            let mut jwk = json!({
                "kty": "oct",
                "k": b64url_encode(&key.material),
                "key_ops": key.usages,
                "ext": true,
            });
            if let Some(alg) = jwk_alg(key) {
                jwk["alg"] = Json::String(alg);
            }
            Ok(Outcome::Json(jwk))
        }
        "spki" | "pkcs8" => Err(not_supported(format!(
            "{format} is an asymmetric key format; {} keys export as raw/jwk",
            key.alg
        ))),
        other => Err(not_supported(format!("unsupported key format: {other}"))),
    }
}

/// AES-GCM encrypt/decrypt for one key size + tag size pair.
/// The tag size is a type parameter in `aes-gcm`, so the
/// runtime `tagLength` dispatches over the spec's set.
macro_rules! gcm_cipher {
    ($aes:ty, $tag:ty, $key:expr) => {
        AesGcm::<$aes, aes_gcm::aes::cipher::consts::U12, $tag>::new_from_slice($key)
            .map_err(|_| op_err("invalid AES-GCM key"))?
    };
}

fn gcm_crypt(
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    tag_bits: usize,
    data: &[u8],
) -> CryptoResult<Vec<u8>> {
    use aes_gcm::aes::cipher::consts::{U4, U8, U12, U13, U14, U15, U16};
    if iv.len() != 12 {
        return Err(op_err(format!(
            "AES-GCM iv must be 12 bytes in Pluto, got {}",
            iv.len()
        )));
    }
    let nonce: &Nonce<U12> = iv
        .try_into()
        .map_err(|_| op_err("AES-GCM iv must be 12 bytes"))?;
    let payload = Payload { msg: data, aad };
    macro_rules! run {
        ($cipher:expr) => {
            if encrypt {
                $cipher.encrypt(nonce, payload)
            } else {
                $cipher.decrypt(nonce, payload)
            }
            .map_err(|_| {
                op_err(if encrypt {
                    "AES-GCM encryption failed"
                } else {
                    "AES-GCM decryption failed (authentication tag mismatch)"
                })
            })
        };
    }
    macro_rules! by_tag {
        ($aes:ty) => {
            match tag_bits {
                32 => run!(gcm_cipher!($aes, U4, key)),
                64 => run!(gcm_cipher!($aes, U8, key)),
                96 => run!(gcm_cipher!($aes, U12, key)),
                104 => run!(gcm_cipher!($aes, U13, key)),
                112 => run!(gcm_cipher!($aes, U14, key)),
                120 => run!(gcm_cipher!($aes, U15, key)),
                128 => run!(gcm_cipher!($aes, U16, key)),
                other => Err(op_err(format!("invalid AES-GCM tagLength: {other}"))),
            }
        };
    }
    match key.len() {
        16 => by_tag!(Aes128),
        24 => by_tag!(Aes192),
        32 => by_tag!(Aes256),
        _ => Err(op_err("invalid AES key length")),
    }
}

fn cbc_crypt(encrypt: bool, key: &[u8], iv: &[u8], data: &[u8]) -> CryptoResult<Vec<u8>> {
    if iv.len() != 16 {
        return Err(op_err(format!(
            "AES-CBC iv must be 16 bytes, got {}",
            iv.len()
        )));
    }
    macro_rules! run {
        ($aes:ty, $size:literal) => {{
            let key_arr: &[u8; $size] = key
                .try_into()
                .map_err(|_| op_err("invalid AES key length"))?;
            let iv_arr: &[u8; 16] = iv.try_into().expect("iv length checked");
            if encrypt {
                let mut buf = vec![0u8; data.len() + 16];
                let ct = cbc::Encryptor::<$aes>::new(key_arr.into(), iv_arr.into())
                    .encrypt_padded_b2b::<Pkcs7>(data, &mut buf)
                    .map_err(|_| op_err("AES-CBC encryption failed"))?;
                Ok(ct.to_vec())
            } else {
                let mut buf = vec![0u8; data.len()];
                let pt = cbc::Decryptor::<$aes>::new(key_arr.into(), iv_arr.into())
                    .decrypt_padded_b2b::<Pkcs7>(data, &mut buf)
                    .map_err(|_| op_err("AES-CBC decryption failed (bad padding)"))?;
                Ok(pt.to_vec())
            }
        }};
    }
    match key.len() {
        16 => run!(Aes128, 16),
        24 => run!(Aes192, 24),
        32 => run!(Aes256, 32),
        _ => Err(op_err("invalid AES key length")),
    }
}

fn op_crypt(
    store: &KeyStore,
    req: &Req,
    iv: &[u8],
    data: &[u8],
    encrypt: bool,
) -> CryptoResult<Outcome> {
    let alg = req.str_field("alg").unwrap_or("");
    let borrowed = store.borrow();
    let key = get_key(&borrowed, req)?;
    require_usage(key, if encrypt { "encrypt" } else { "decrypt" })?;
    if key.alg != alg {
        return Err(invalid_access(format!(
            "key algorithm {} does not match {alg}",
            key.alg
        )));
    }
    let out = match alg {
        "AES-GCM" => {
            let aad = req
                .json
                .get("aad")
                .and_then(Json::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_u64().map(|n| n as u8))
                        .collect::<Vec<u8>>()
                })
                .unwrap_or_default();
            let tag_bits = req.u64_field("tagLength").unwrap_or(128) as usize;
            gcm_crypt(encrypt, &key.material, iv, &aad, tag_bits, data)?
        }
        "AES-CBC" => cbc_crypt(encrypt, &key.material, iv, data)?,
        other => return Err(not_supported(format!("unsupported algorithm: {other}"))),
    };
    Ok(Outcome::Bytes(out))
}

fn hmac_sign(hash: &str, key: &[u8], data: &[u8]) -> CryptoResult<Vec<u8>> {
    macro_rules! run {
        ($digest:ty) => {{
            let mut mac =
                Hmac::<$digest>::new_from_slice(key).map_err(|_| op_err("invalid HMAC key"))?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }};
    }
    match hash {
        "SHA-256" => run!(Sha256),
        "SHA-384" => run!(Sha384),
        "SHA-512" => run!(Sha512),
        other => Err(not_supported(format!("unsupported HMAC hash: {other}"))),
    }
}

fn hmac_verify(hash: &str, key: &[u8], signature: &[u8], data: &[u8]) -> CryptoResult<bool> {
    if signature.len() != hash_output_len(hash) {
        return Ok(false);
    }
    macro_rules! run {
        ($digest:ty) => {{
            let mut mac =
                Hmac::<$digest>::new_from_slice(key).map_err(|_| op_err("invalid HMAC key"))?;
            mac.update(data);
            Ok(mac.verify_slice(signature).is_ok())
        }};
    }
    match hash {
        "SHA-256" => run!(Sha256),
        "SHA-384" => run!(Sha384),
        "SHA-512" => run!(Sha512),
        other => Err(not_supported(format!("unsupported HMAC hash: {other}"))),
    }
}

fn op_sign_verify(
    store: &KeyStore,
    req: &Req,
    signature: &[u8],
    data: &[u8],
    sign: bool,
) -> CryptoResult<Outcome> {
    let alg = req.str_field("alg").unwrap_or("");
    if alg != "HMAC" {
        return Err(not_supported(format!(
            "sign/verify for {alg} is not built (HMAC only)"
        )));
    }
    let borrowed = store.borrow();
    let key = get_key(&borrowed, req)?;
    require_usage(key, if sign { "sign" } else { "verify" })?;
    if key.alg != "HMAC" {
        return Err(invalid_access(format!(
            "key algorithm {} does not match HMAC",
            key.alg
        )));
    }
    let hash = key.hash.unwrap_or("SHA-256");
    if sign {
        Ok(Outcome::Bytes(hmac_sign(hash, &key.material, data)?))
    } else {
        Ok(Outcome::Bool(hmac_verify(
            hash,
            &key.material,
            signature,
            data,
        )?))
    }
}

/// HKDF/PBKDF2 derivation shared by deriveBits/deriveKey.
/// `salt`/`info` arrive as byte arrays in the JSON (small);
/// the base key material never leaves the store.
fn derive_bytes(store: &KeyStore, req: &Req, length_bits: usize) -> CryptoResult<Vec<u8>> {
    let alg = req.str_field("alg").unwrap_or("");
    let usage = req.str_field("requiredUsage").unwrap_or("deriveBits");
    let borrowed = store.borrow();
    let key = get_key(&borrowed, req)?;
    require_usage(key, usage)?;
    if key.alg != alg {
        return Err(invalid_access(format!(
            "key algorithm {} does not match {alg}",
            key.alg
        )));
    }
    if length_bits == 0 || !length_bits.is_multiple_of(8) {
        return Err(op_err("derived length must be a positive multiple of 8"));
    }
    let hash_name = req.str_field("hash").unwrap_or("");
    let hash = canonical_hash(hash_name)
        .ok_or_else(|| not_supported(format!("unsupported hash: {hash_name}")))?;
    let bytes_field = |name: &str| -> Vec<u8> {
        req.json
            .get(name)
            .and_then(Json::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_u64().map(|n| n as u8))
                    .collect()
            })
            .unwrap_or_default()
    };
    let salt = bytes_field("salt");
    let mut out = vec![0u8; length_bits / 8];
    match alg {
        "HKDF" => {
            let info = bytes_field("info");
            macro_rules! run {
                ($digest:ty) => {
                    hkdf::Hkdf::<$digest>::new(Some(&salt), &key.material)
                        .expand(&info, &mut out)
                        .map_err(|_| op_err("HKDF output length too large"))
                };
            }
            match hash {
                "SHA-1" => run!(Sha1)?,
                "SHA-256" => run!(Sha256)?,
                "SHA-384" => run!(Sha384)?,
                _ => run!(Sha512)?,
            }
        }
        "PBKDF2" => {
            let iterations = req.u64_field("iterations").unwrap_or(0);
            if iterations == 0 || iterations > u64::from(u32::MAX) {
                return Err(op_err("PBKDF2 iterations must be a positive integer"));
            }
            let rounds = iterations as u32;
            macro_rules! run {
                ($digest:ty) => {
                    pbkdf2::pbkdf2_hmac::<$digest>(&key.material, &salt, rounds, &mut out)
                };
            }
            match hash {
                "SHA-1" => run!(Sha1),
                "SHA-256" => run!(Sha256),
                "SHA-384" => run!(Sha384),
                _ => run!(Sha512),
            }
        }
        other => return Err(not_supported(format!("unsupported algorithm: {other}"))),
    }
    Ok(out)
}

fn op_derive_bits(store: &KeyStore, req: &Req) -> CryptoResult<Outcome> {
    let bits = req
        .u64_field("length")
        .ok_or_else(|| op_err("deriveBits requires a length"))? as usize;
    Ok(Outcome::Bytes(derive_bytes(store, req, bits)?))
}

fn op_derive_key(store: &KeyStore, next_id: &Cell<u64>, req: &Req) -> CryptoResult<Outcome> {
    let target_alg = req.str_field("targetAlg").unwrap_or("");
    let target_hash = req.str_field("targetHash");
    let bits = match target_alg {
        "AES-GCM" | "AES-CBC" => {
            let bits = req
                .u64_field("targetLength")
                .ok_or_else(|| op_err("deriveKey to AES requires a length"))?
                as usize;
            check_aes_length(bits)?;
            bits
        }
        "HMAC" => {
            let hash_name = target_hash.unwrap_or("");
            let hash = canonical_hash(hash_name)
                .filter(|h| *h != "SHA-1")
                .ok_or_else(|| not_supported(format!("unsupported HMAC hash: {hash_name}")))?;
            req.u64_field("targetLength")
                .map(|n| n as usize)
                .unwrap_or_else(|| hash_block_bits(hash))
        }
        other => {
            return Err(not_supported(format!(
                "deriveKey target {other} is not built"
            )));
        }
    };
    let material = derive_bytes(store, req, bits)?;
    let key = key_from_material(
        target_alg,
        target_hash,
        material,
        req.bool_field("extractable"),
        req.usages(),
        None,
    )?;
    Ok(store_key(store, next_id, key))
}

/// Dispatch one shim request. `data`/`data2` are the large
/// byte arguments (plaintext/ciphertext/signature/key data,
/// iv); small byte params (salt/info/aad) ride in the JSON.
fn dispatch(
    store: &KeyStore,
    next_id: &Cell<u64>,
    req_json: &str,
    data: &[u8],
    data2: &[u8],
) -> CryptoResult<Outcome> {
    let parsed: Json =
        serde_json::from_str(req_json).map_err(|e| op_err(format!("bad subtle request: {e}")))?;
    let req = Req { json: &parsed };
    match req.str_field("op").unwrap_or("") {
        "digest" => op_digest(&req, data),
        "generateKey" => op_generate_key(store, next_id, &req),
        "importKey" => op_import_key(store, next_id, &req, data),
        "exportKey" => op_export_key(store, &req),
        "encrypt" => op_crypt(store, &req, data2, data, true),
        "decrypt" => op_crypt(store, &req, data2, data, false),
        "sign" => op_sign_verify(store, &req, &[], data, true),
        "verify" => op_sign_verify(store, &req, data2, data, false),
        "deriveBits" => op_derive_bits(store, &req),
        "deriveKey" => op_derive_key(store, next_id, &req),
        other => Err(not_supported(format!(
            "unsupported subtle operation: {other}"
        ))),
    }
}

/// The key store as one value, for the tok-js host op
/// (stage M): the same `dispatch` the QuickJS `subtleCall`
/// closure drives, with byte arguments/results base64 in
/// JSON (the host ABI is UTF-8 strings). One store per
/// realm thread, like the closure-captured QuickJS store.
pub(crate) struct SubtleStore {
    store: KeyStore,
    next_id: Cell<u64>,
}

impl SubtleStore {
    pub(crate) fn new() -> Self {
        Self {
            store: Rc::new(RefCell::new(HashMap::new())),
            next_id: Cell::new(1),
        }
    }

    /// One request: `{ok:true, bytesB64|json|bool}` or
    /// `{ok:false, name, message}` (the subtleCall outcome
    /// shapes).
    pub(crate) fn call_json(&self, req_json: &str, data: &[u8], data2: &[u8]) -> String {
        use base64::Engine as _;
        let answer = match dispatch(&self.store, &self.next_id, req_json, data, data2) {
            Ok(Outcome::Bytes(bytes)) => serde_json::json!({
                "ok": true,
                "bytesB64": base64::engine::general_purpose::STANDARD.encode(&bytes),
            }),
            Ok(Outcome::Json(value)) => serde_json::json!({
                "ok": true, "json": value.to_string(),
            }),
            Ok(Outcome::Bool(value)) => serde_json::json!({
                "ok": true, "bool": value,
            }),
            Err(e) => serde_json::json!({
                "ok": false, "name": e.name, "message": e.message,
            }),
        };
        answer.to_string()
    }
}

/// Install `crypto.subtle` (+ the `CryptoKey` global). Called
/// from the `window.crypto` install in `dom.rs`, after
/// `getRandomValues` / `randomUUID` are in place.
pub fn install_subtle<'js>(ctx: &Ctx<'js>) -> Result<(), String> {
    let store: KeyStore = Rc::new(RefCell::new(HashMap::new()));
    let next_id = Rc::new(Cell::new(1u64));
    let call = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              req_json: String,
              data: Opt<TypedArray<'js, u8>>,
              data2: Opt<TypedArray<'js, u8>>|
              -> rquickjs::Result<Object<'js>> {
            // SAFETY: `as_bytes` is unsafe only against a
            // detached buffer; the shim passes fresh copies it
            // created in this call, and we copy out before any
            // JS runs again.
            let data_bytes: Vec<u8> = data
                .0
                .as_ref()
                .and_then(|a| unsafe { a.as_bytes() })
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            let data2_bytes: Vec<u8> = data2
                .0
                .as_ref()
                .and_then(|a| unsafe { a.as_bytes() })
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            let out = Object::new(ctx.clone())?;
            match dispatch(&store, &next_id, &req_json, &data_bytes, &data2_bytes) {
                Ok(Outcome::Bytes(bytes)) => {
                    out.set("ok", true)?;
                    let arr = TypedArray::<u8>::new_copy(ctx.clone(), bytes.as_slice())?;
                    out.set("bytes", arr)?;
                }
                Ok(Outcome::Json(value)) => {
                    out.set("ok", true)?;
                    out.set("json", value.to_string())?;
                }
                Ok(Outcome::Bool(value)) => {
                    out.set("ok", true)?;
                    out.set("bool", value)?;
                }
                Err(e) => {
                    out.set("ok", false)?;
                    out.set("name", e.name)?;
                    out.set("message", e.message)?;
                }
            }
            Ok(out)
        },
    )
    .map_err(|e| format!("install subtle factory: {e}"))?;
    let reg = registry(ctx).map_err(|e| format!("registry: {e}"))?;
    reg.set("subtleCall", call)
        .map_err(|e| format!("install subtle factory: {e}"))?;
    ctx.eval::<(), _>(SUBTLE_SHIM)
        .map_err(|e| format!("install crypto.subtle: {e}"))?;
    Ok(())
}

/// The JS half: WebIDL-shaped normalisation + `CryptoKey`.
/// Every method is `async`, so a validation throw becomes a
/// rejected promise. Byte arguments go to Rust as
/// `Uint8Array`s; small params (salt/info/aad) as JSON arrays.
const SUBTLE_SHIM: &str = r##"
(() => {
  const reg = globalThis[Symbol.for('pluto.registry')];
  const keyIds = new WeakMap();
  const INTERNAL = Symbol('pluto.cryptokey');

  class CryptoKey {
    constructor(token, meta) {
      if (token !== INTERNAL) throw new TypeError('Illegal constructor');
      Object.defineProperties(this, {
        type: { value: meta.type, enumerable: true },
        extractable: { value: meta.extractable, enumerable: true },
        algorithm: { value: Object.freeze(meta.algorithm), enumerable: true },
        usages: { value: Object.freeze([...meta.usages]), enumerable: true },
      });
      keyIds.set(this, meta.id);
    }
  }
  Object.defineProperty(CryptoKey.prototype, Symbol.toStringTag, { value: 'CryptoKey' });
  globalThis.CryptoKey = CryptoKey;

  function call(req, data, data2) {
    const empty = new Uint8Array(0);
    const out = reg.subtleCall(JSON.stringify(req), data || empty, data2 || empty);
    if (!out.ok) throw new DOMException(out.message, out.name);
    return out;
  }
  function bytesOf(out) {
    return out.bytes.buffer.slice(out.bytes.byteOffset, out.bytes.byteOffset + out.bytes.byteLength);
  }
  function toBytes(value, what) {
    if (value instanceof ArrayBuffer) return new Uint8Array(value.slice(0));
    if (ArrayBuffer.isView(value))
      return new Uint8Array(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength));
    throw new TypeError(what + ' must be a BufferSource');
  }
  const KNOWN = ['AES-GCM','AES-CBC','AES-CTR','AES-KW','HMAC','HKDF','PBKDF2',
    'RSA-OAEP','RSA-PSS','RSASSA-PKCS1-V1_5','ECDSA','ECDH','ED25519','X25519',
    'SHA-1','SHA-256','SHA-384','SHA-512'];
  function algName(alg) {
    const raw = typeof alg === 'string' ? alg : (alg && alg.name);
    if (typeof raw !== 'string') throw new TypeError('algorithm must be a string or object with a name');
    const upper = raw.toUpperCase();
    const found = KNOWN.find((k) => k === upper);
    if (!found) throw new DOMException('Unrecognized algorithm name: ' + raw, 'NotSupportedError');
    // Canonical casing for the mixed-case names.
    return found === 'ED25519' ? 'Ed25519' : found === 'X25519' ? 'X25519' : found;
  }
  function hashName(hash) {
    if (hash === undefined || hash === null)
      throw new DOMException('hash is required', 'NotSupportedError');
    return algName(hash);
  }
  function keyIdOf(key) {
    const id = (key && typeof key === 'object') ? keyIds.get(key) : undefined;
    if (id === undefined) throw new TypeError('argument is not a CryptoKey');
    return id;
  }
  function checkUsages(usages) {
    if (!Array.isArray(usages)) throw new TypeError('usages must be an array');
    return usages.map((u) => String(u));
  }

  const subtle = {
    async digest(algorithm, data) {
      const hash = algName(algorithm);
      if (!hash.startsWith('SHA-'))
        throw new DOMException('digest algorithm must be a SHA variant', 'NotSupportedError');
      return bytesOf(call({ op: 'digest', hash }, toBytes(data, 'data')));
    },
    async generateKey(algorithm, extractable, usages) {
      const name = algName(algorithm);
      const req = { op: 'generateKey', alg: name, extractable: !!extractable, usages: checkUsages(usages) };
      if (algorithm && typeof algorithm === 'object') {
        if (algorithm.length !== undefined) req.length = algorithm.length;
        if (name === 'HMAC') req.hash = hashName(algorithm.hash);
      }
      const meta = JSON.parse(call(req).json);
      return new CryptoKey(INTERNAL, meta);
    },
    async importKey(format, keyData, algorithm, extractable, usages) {
      const name = algName(algorithm);
      const req = { op: 'importKey', format: String(format), alg: name,
        extractable: !!extractable, usages: checkUsages(usages) };
      if (algorithm && typeof algorithm === 'object') {
        if (algorithm.length !== undefined) req.length = algorithm.length;
        if (name === 'HMAC') req.hash = hashName(algorithm.hash);
      }
      let data = null;
      if (req.format === 'jwk') {
        if (!keyData || typeof keyData !== 'object') throw new TypeError('jwk keyData must be an object');
        req.jwk = keyData;
      } else {
        data = toBytes(keyData, 'keyData');
      }
      const meta = JSON.parse(call(req, data).json);
      return new CryptoKey(INTERNAL, meta);
    },
    async exportKey(format, key) {
      const out = call({ op: 'exportKey', format: String(format), keyId: keyIdOf(key) });
      return out.json !== undefined ? JSON.parse(out.json) : bytesOf(out);
    },
    async encrypt(algorithm, key, data) {
      return crypt('encrypt', algorithm, key, data);
    },
    async decrypt(algorithm, key, data) {
      return crypt('decrypt', algorithm, key, data);
    },
    async sign(algorithm, key, data) {
      const name = algName(algorithm);
      return bytesOf(call({ op: 'sign', alg: name, keyId: keyIdOf(key) }, toBytes(data, 'data')));
    },
    async verify(algorithm, key, signature, data) {
      const name = algName(algorithm);
      const out = call({ op: 'verify', alg: name, keyId: keyIdOf(key) },
        toBytes(data, 'data'), toBytes(signature, 'signature'));
      return out.bool;
    },
    async deriveBits(algorithm, baseKey, length) {
      const req = deriveReq(algorithm, baseKey, 'deriveBits');
      if (length === null || length === undefined)
        throw new DOMException('deriveBits requires a length', 'OperationError');
      req.op = 'deriveBits'; req.length = length;
      return bytesOf(call(req));
    },
    async deriveKey(algorithm, baseKey, derivedKeyAlgorithm, extractable, usages) {
      const req = deriveReq(algorithm, baseKey, 'deriveKey');
      const target = algName(derivedKeyAlgorithm);
      req.op = 'deriveKey'; req.targetAlg = target;
      req.extractable = !!extractable; req.usages = checkUsages(usages);
      if (derivedKeyAlgorithm && typeof derivedKeyAlgorithm === 'object') {
        if (derivedKeyAlgorithm.length !== undefined) req.targetLength = derivedKeyAlgorithm.length;
        if (target === 'HMAC') req.targetHash = hashName(derivedKeyAlgorithm.hash);
      }
      const meta = JSON.parse(call(req).json);
      return new CryptoKey(INTERNAL, meta);
    },
    async wrapKey() {
      throw new DOMException('wrapKey is not built in Pluto', 'NotSupportedError');
    },
    async unwrapKey() {
      throw new DOMException('unwrapKey is not built in Pluto', 'NotSupportedError');
    },
  };

  function crypt(op, algorithm, key, data) {
    const name = algName(algorithm);
    if (!algorithm || typeof algorithm !== 'object' || algorithm.iv === undefined)
      throw new DOMException(name + ' requires an iv', 'OperationError');
    const req = { op, alg: name, keyId: keyIdOf(key) };
    if (name === 'AES-GCM') {
      if (algorithm.additionalData !== undefined)
        req.aad = [...toBytes(algorithm.additionalData, 'additionalData')];
      if (algorithm.tagLength !== undefined) req.tagLength = algorithm.tagLength;
    }
    return bytesOf(call(req, toBytes(data, 'data'), toBytes(algorithm.iv, 'iv')));
  }
  function deriveReq(algorithm, baseKey, requiredUsage) {
    const name = algName(algorithm);
    if (!algorithm || typeof algorithm !== 'object')
      throw new DOMException(name + ' requires parameters', 'OperationError');
    const req = { alg: name, keyId: keyIdOf(baseKey), requiredUsage,
      hash: hashName(algorithm.hash) };
    if (algorithm.salt === undefined)
      throw new DOMException(name + ' requires a salt', 'OperationError');
    req.salt = [...toBytes(algorithm.salt, 'salt')];
    if (name === 'HKDF') {
      if (algorithm.info === undefined)
        throw new DOMException('HKDF requires info', 'OperationError');
      req.info = [...toBytes(algorithm.info, 'info')];
    }
    if (name === 'PBKDF2') req.iterations = algorithm.iterations;
    return req;
  }

  Object.defineProperty(subtle, Symbol.toStringTag, { value: 'SubtleCrypto', configurable: true });
  globalThis.SubtleCrypto = class SubtleCrypto {
    constructor() { throw new TypeError('Illegal constructor'); }
  };
  Object.defineProperty(globalThis.crypto, 'subtle', { value: subtle, enumerable: true, configurable: true });
})();
"##;
