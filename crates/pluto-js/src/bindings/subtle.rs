//! `crypto.subtle` (record 164 symmetric core; round R14
//! crypto depth, Erin 2026-12-18 "continue to do rounds").
//! Real cryptography only, nothing faked, no hand-rolled
//! primitives:
//!
//! * `digest` — SHA-1/256/384/512 (RustCrypto `sha1`/`sha2`).
//! * Symmetric — AES-GCM (any IV length: 96-bit via the
//!   `aes-gcm` crate, other lengths via the standard J0 =
//!   GHASH derivation over `ghash` + AES-CTR inc32), AES-CBC
//!   (`cbc`), AES-CTR (counter construction over the `aes`
//!   block cipher, arbitrary counter `length` 1..=128),
//!   AES-KW (`aes-kw`, RFC 3394), HMAC (SHA-1/256/384/512),
//!   HKDF, PBKDF2 (`hkdf`/`pbkdf2`).
//! * Asymmetric — ECDSA + ECDH on P-256/P-384/P-521
//!   (`p256`/`p384`/`p521`), RSA-OAEP / RSA-PSS /
//!   RSASSA-PKCS1-v1_5 (`rsa`, keygen included), Ed25519
//!   (`ed25519-dalek`), X25519 (`x25519-dalek` static
//!   secrets). `generateKey` returns a CryptoKeyPair
//!   dictionary (publicKey/privateKey) for the pair
//!   algorithms, a CryptoKey for the secret ones.
//! * `importKey`/`exportKey` — raw/spki/pkcs8/jwk for every
//!   algorithm family (DER is encoded/parsed here as plain
//!   ASN.1 TLVs around the vetted key material; JWK for
//!   oct/EC/RSA/OKP). `wrapKey`/`unwrapKey` over
//!   AES-GCM/CBC/CTR/KW and RSA-OAEP.
//! * `deriveBits`/`deriveKey` — HKDF, PBKDF2, ECDH, X25519.
//!
//! RustCrypto over `ring` (already in the tree for TLS):
//! `ring` has no AES-CBC, no general SHA-1, no static ECDH
//! private keys, no RSA key generation and no RSA-OAEP, all
//! of which WebCrypto requires, so one consistent RustCrypto
//! stack covers the whole surface. Key material comes from
//! the OS RNG (`getrandom(2)`, the `getRandomValues`
//! source); the RSA crate gets the same source through a
//! small `TryCryptoRng` adapter below.
//!
//! Shape: the shared JS family (`crypto_family.js`, R14)
//! does WebIDL-flavoured argument normalisation and owns the
//! `CryptoKey` objects; each key object maps (JS-side
//! `WeakMap`) to a small integer id into the Rust-side key
//! store. Rust stores no JS values — ids and key material
//! only, the bindings rule. Every operation re-validates
//! usages and algorithm match Rust-side, so a tampered shim
//! cannot widen a key's usages. All methods reject rather
//! than throw synchronously, as the spec requires.
//!
//! Secure contexts: Pluto has no secure-context gating
//! anywhere yet (`getRandomValues` is ungated), so `subtle`
//! matches — present everywhere `crypto` is. When secure
//! contexts land, both move together.
//!
//! Not built, rejecting `NotSupportedError` rather than
//! faked: SHA-3 digests, ML-KEM/ML-DSA and the
//! encapsulate/decapsulate/getPublicKey additions, AES-GCM
//! tag lengths outside the spec set. RSA modulus lengths
//! outside 512..=8192 reject `OperationError` (the `rsa`
//! crate's public-key ceiling).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use aes::cipher::{
    Array, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, KeyInit as _, KeyIvInit,
    block_padding::Pkcs7,
};
use aes::{Aes128, Aes192, Aes256};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{AesGcm, Nonce};
use hmac::{Hmac, Mac};
use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, TypedArray};
use serde_json::{Value as Json, json};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::bindings::registry;

/// Stored key material. Never leaves Rust except through
/// `exportKey`/`wrapKey` on an extractable key. RSA keys are
/// stored as canonical DER (pkcs8 private / spki public) so
/// export is byte-exact and components are one parse away;
/// EC keys as scalar / uncompressed point; Ed25519/X25519 as
/// the 32-byte seed/secret or public key.
enum Material {
    Secret(Vec<u8>),
    EcPrivate(Vec<u8>),
    EcPublic(Vec<u8>),
    RsaPrivate(Vec<u8>),
    RsaPublic(Vec<u8>),
    EdPrivate([u8; 32]),
    EdPublic([u8; 32]),
    XPrivate([u8; 32]),
    XPublic([u8; 32]),
}

struct StoredKey {
    /// Canonical algorithm name ("AES-GCM", "ECDSA",
    /// "RSASSA-PKCS1-v1_5", "Ed25519", ...).
    alg: &'static str,
    /// Hash name for HMAC / RSA keys.
    hash: Option<&'static str>,
    /// Named curve for EC keys.
    curve: Option<&'static str>,
    /// RSA modulus length in bits + public exponent bytes.
    modulus_len: Option<usize>,
    public_exponent: Option<Vec<u8>>,
    material: Material,
    extractable: bool,
    usages: Vec<String>,
}

impl StoredKey {
    fn key_type(&self) -> &'static str {
        match self.material {
            Material::Secret(_) => "secret",
            Material::EcPrivate(_)
            | Material::RsaPrivate(_)
            | Material::EdPrivate(_)
            | Material::XPrivate(_) => "private",
            Material::EcPublic(_)
            | Material::RsaPublic(_)
            | Material::EdPublic(_)
            | Material::XPublic(_) => "public",
        }
    }
    fn secret_bytes(&self) -> Option<&[u8]> {
        match &self.material {
            Material::Secret(b) => Some(b),
            _ => None,
        }
    }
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

fn random_bytes(n: usize) -> CryptoResult<Vec<u8>> {
    let mut buf = vec![0u8; n];
    os_random_bytes(&mut buf).map_err(|e| op_err(format!("crypto: OS RNG unavailable: {e}")))?;
    Ok(buf)
}

/// The OS RNG as the `rsa` crate's `TryCryptoRng` (keygen,
/// OAEP/PSS randomness, blinding) — same source as
/// everything else, no second entropy path.
struct OsRng;
impl rsa::rand_core::TryRng for OsRng {
    type Error = std::io::Error;
    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut b = [0u8; 4];
        os_random_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut b = [0u8; 8];
        os_random_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        os_random_bytes(dst)
    }
}
impl rsa::rand_core::TryCryptoRng for OsRng {}

/// Usages recognised for one key type of an algorithm, per
/// the WebCrypto registry. `None` = algorithm not built.
fn recognised_usages(alg: &str, key_type: &str) -> Option<&'static [&'static str]> {
    Some(match (alg, key_type) {
        ("AES-GCM" | "AES-CBC" | "AES-CTR", "secret") => {
            &["encrypt", "decrypt", "wrapKey", "unwrapKey"]
        }
        ("AES-KW", "secret") => &["wrapKey", "unwrapKey"],
        ("HMAC", "secret") => &["sign", "verify"],
        ("HKDF" | "PBKDF2", "secret") => &["deriveKey", "deriveBits"],
        ("ECDSA" | "RSA-PSS" | "RSASSA-PKCS1-v1_5" | "Ed25519", "private") => &["sign"],
        ("ECDSA" | "RSA-PSS" | "RSASSA-PKCS1-v1_5" | "Ed25519", "public") => &["verify"],
        ("ECDH" | "X25519", "private") => &["deriveKey", "deriveBits"],
        ("ECDH" | "X25519", "public") => &[],
        ("RSA-OAEP", "private") => &["decrypt", "unwrapKey"],
        ("RSA-OAEP", "public") => &["encrypt", "wrapKey"],
        _ => return None,
    })
}

fn is_pair_alg(alg: &str) -> bool {
    matches!(
        alg,
        "ECDSA" | "ECDH" | "RSA-OAEP" | "RSA-PSS" | "RSASSA-PKCS1-v1_5" | "Ed25519" | "X25519"
    )
}

/// Validate a usage list for key creation. Every usage must
/// be recognised for this key type; a secret/private key
/// with no usages is a `SyntaxError` (a public key may have
/// none — e.g. an ECDH public key, or sign-only ECDSA).
fn validate_usages(alg: &str, key_type: &str, usages: &[String]) -> CryptoResult<()> {
    let recognised = recognised_usages(alg, key_type)
        .ok_or_else(|| not_supported(format!("unsupported algorithm: {alg}")))?;
    for usage in usages {
        if !recognised.contains(&usage.as_str()) {
            return Err(syntax_err(format!(
                "usage '{usage}' is not recognised for {alg} {key_type} keys"
            )));
        }
    }
    if usages.is_empty() && key_type != "public" {
        return Err(syntax_err(
            "usages must not be empty for a secret or private key",
        ));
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

fn require_alg(key: &StoredKey, alg: &str) -> CryptoResult<()> {
    if key.alg == alg {
        Ok(())
    } else {
        Err(invalid_access(format!(
            "key algorithm {} does not match {alg}",
            key.alg
        )))
    }
}

/// The `algorithm` object reported on the `CryptoKey`.
/// `publicExponent` rides as a byte array; the JS family
/// turns it into the spec's `Uint8Array`.
fn algorithm_json(key: &StoredKey) -> Json {
    match key.alg {
        "AES-GCM" | "AES-CBC" | "AES-CTR" | "AES-KW" => json!({
            "name": key.alg,
            "length": key.secret_bytes().map_or(0, |b| b.len() * 8),
        }),
        "HMAC" => json!({
            "name": "HMAC",
            "hash": { "name": key.hash.unwrap_or("SHA-256") },
            "length": key.secret_bytes().map_or(0, |b| b.len() * 8),
        }),
        "ECDSA" | "ECDH" => json!({
            "name": key.alg,
            "namedCurve": key.curve.unwrap_or("P-256"),
        }),
        "RSA-OAEP" | "RSA-PSS" | "RSASSA-PKCS1-v1_5" => json!({
            "name": key.alg,
            "modulusLength": key.modulus_len.unwrap_or(0),
            "publicExponent": key.public_exponent.clone().unwrap_or_default(),
            "hash": { "name": key.hash.unwrap_or("SHA-256") },
        }),
        other => json!({ "name": other }),
    }
}

/// JWK `alg` value for a key, when one is defined.
fn jwk_alg(key: &StoredKey) -> Option<String> {
    let hash = key.hash.unwrap_or("");
    Some(match key.alg {
        "AES-GCM" => format!("A{}GCM", key.secret_bytes().map_or(0, |b| b.len() * 8)),
        "AES-CBC" => format!("A{}CBC", key.secret_bytes().map_or(0, |b| b.len() * 8)),
        "AES-CTR" => format!("A{}CTR", key.secret_bytes().map_or(0, |b| b.len() * 8)),
        "AES-KW" => format!("A{}KW", key.secret_bytes().map_or(0, |b| b.len() * 8)),
        "HMAC" => match hash {
            "SHA-256" => "HS256".into(),
            "SHA-384" => "HS384".into(),
            "SHA-512" => "HS512".into(),
            _ => return None,
        },
        "ECDSA" => match key.curve {
            Some("P-256") => "ES256".into(),
            Some("P-384") => "ES384".into(),
            Some("P-521") => "ES512".into(),
            _ => return None,
        },
        "RSASSA-PKCS1-v1_5" => match hash {
            "SHA-256" => "RS256".into(),
            "SHA-384" => "RS384".into(),
            "SHA-512" => "RS512".into(),
            _ => return None,
        },
        "RSA-PSS" => match hash {
            "SHA-256" => "PS256".into(),
            "SHA-384" => "PS384".into(),
            "SHA-512" => "PS512".into(),
            _ => return None,
        },
        "RSA-OAEP" => match hash {
            "SHA-1" => "RSA-OAEP".into(),
            "SHA-256" => "RSA-OAEP-256".into(),
            "SHA-384" => "RSA-OAEP-384".into(),
            "SHA-512" => "RSA-OAEP-512".into(),
            _ => return None,
        },
        "Ed25519" => "Ed25519".into(),
        _ => return None,
    })
}

fn b64url_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn b64url_decode(text: &str) -> CryptoResult<Vec<u8>> {
    use base64::Engine as _;
    let trimmed = text.trim_end_matches('=');
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|_| data_err("invalid base64url in JWK"))
}

/// Request fields, pulled from the JSON the family sends.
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
    fn bytes_field(&self, name: &str) -> Vec<u8> {
        self.json
            .get(name)
            .and_then(Json::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_u64().map(|n| n as u8))
                    .collect()
            })
            .unwrap_or_default()
    }
    fn has_field(&self, name: &str) -> bool {
        self.json.get(name).is_some_and(|v| !v.is_null())
    }
}

/// What an operation returns to the family: raw bytes
/// (becomes an `ArrayBuffer`), a JSON value (key metadata /
/// JWK), or a boolean (verify).
enum Outcome {
    Bytes(Vec<u8>),
    Json(Json),
    Bool(bool),
}

fn key_meta(id: u64, key: &StoredKey) -> Json {
    json!({
        "id": id,
        "type": key.key_type(),
        "extractable": key.extractable,
        "algorithm": algorithm_json(key),
        "usages": key.usages,
    })
}

fn store_key(store: &KeyStore, next_id: &Cell<u64>, key: StoredKey) -> Outcome {
    let id = next_id.get();
    next_id.set(id + 1);
    let meta = key_meta(id, &key);
    store.borrow_mut().insert(id, key);
    Outcome::Json(meta)
}

fn store_pair(
    store: &KeyStore,
    next_id: &Cell<u64>,
    public: StoredKey,
    private: StoredKey,
) -> Outcome {
    let pub_id = next_id.get();
    let priv_id = pub_id + 1;
    next_id.set(priv_id + 1);
    let meta = json!({
        "pair": true,
        "publicKey": key_meta(pub_id, &public),
        "privateKey": key_meta(priv_id, &private),
    });
    let mut map = store.borrow_mut();
    map.insert(pub_id, public);
    map.insert(priv_id, private);
    Outcome::Json(meta)
}

fn get_key<'a>(
    store: &'a std::cell::Ref<'a, HashMap<u64, StoredKey>>,
    req: &Req,
    field: &str,
) -> CryptoResult<&'a StoredKey> {
    let id = req
        .u64_field(field)
        .ok_or_else(|| invalid_access("not a CryptoKey"))?;
    store
        .get(&id)
        .ok_or_else(|| invalid_access("unknown CryptoKey"))
}

fn check_aes_length(bits: usize) -> CryptoResult<()> {
    if [128, 192, 256].contains(&bits) {
        Ok(())
    } else {
        Err(op_err(format!(
            "AES key length must be 128, 192 or 256 bits, got {bits}"
        )))
    }
}

fn aes_alg_static(alg: &str) -> &'static str {
    match alg {
        "AES-CBC" => "AES-CBC",
        "AES-CTR" => "AES-CTR",
        "AES-KW" => "AES-KW",
        _ => "AES-GCM",
    }
}

fn op_digest(req: &Req, data: &[u8]) -> CryptoResult<Outcome> {
    let name = req.str_field("hash").unwrap_or("");
    let hash = canonical_hash(name)
        .ok_or_else(|| not_supported(format!("unsupported digest algorithm: {name}")))?;
    Ok(Outcome::Bytes(digest_bytes(hash, data)))
}

// ---- AES modes -------------------------------------------------

fn aes_block_encrypt(key: &[u8], block: &[u8; 16]) -> [u8; 16] {
    let mut b = Array::from(*block);
    match key.len() {
        16 => Aes128::new_from_slice(key)
            .expect("checked")
            .encrypt_block(&mut b),
        24 => Aes192::new_from_slice(key)
            .expect("checked")
            .encrypt_block(&mut b),
        _ => Aes256::new_from_slice(key)
            .expect("checked")
            .encrypt_block(&mut b),
    }
    b.into()
}

/// AES-CTR: the counter is the rightmost `length` bits of
/// the 128-bit counter block, incremented big-endian; the
/// remaining prefix bits are fixed (WebCrypto AES-CTR).
fn ctr_crypt(key: &[u8], counter: &[u8], length_bits: usize, data: &[u8]) -> CryptoResult<Vec<u8>> {
    if counter.len() != 16 {
        return Err(op_err(format!(
            "AES-CTR counter must be 16 bytes, got {}",
            counter.len()
        )));
    }
    if !(1..=128).contains(&length_bits) {
        return Err(op_err("AES-CTR length must be between 1 and 128"));
    }
    let mut ctr = [0u8; 16];
    ctr.copy_from_slice(counter);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let stream = aes_block_encrypt(key, &ctr);
        out.extend(chunk.iter().zip(stream.iter()).map(|(a, b)| a ^ b));
        // Increment the low `length_bits` bits, big-endian.
        let mut remaining = length_bits;
        for i in (0..16).rev() {
            if remaining == 0 {
                break;
            }
            let bits_here = remaining.min(8);
            let mask: u8 = if bits_here == 8 {
                0xff
            } else {
                (1u8 << bits_here) - 1
            };
            let low = ctr[i] & mask;
            let next = low.wrapping_add(1) & mask;
            ctr[i] = (ctr[i] & !mask) | next;
            remaining -= bits_here;
            if next != 0 {
                break;
            }
        }
    }
    Ok(out)
}

fn kw_crypt(encrypt: bool, key: &[u8], data: &[u8]) -> CryptoResult<Vec<u8>> {
    macro_rules! run {
        ($kw:ty) => {{
            let cipher = <$kw>::new_from_slice(key).map_err(|_| op_err("invalid AES-KW key"))?;
            if encrypt {
                let mut buf = vec![0u8; data.len() + 8];
                cipher.wrap_key(data, &mut buf)
                    .map(|w| w.to_vec())
                    .map_err(|_| op_err("AES-KW wrap failed: data must be at least 16 bytes and a multiple of 8"))
            } else {
                if data.len() < 24 || !data.len().is_multiple_of(8) {
                    return Err(op_err("AES-KW unwrap failed: wrapped data must be at least 24 bytes and a multiple of 8"));
                }
                let mut buf = vec![0u8; data.len() - 8];
                cipher.unwrap_key(data, &mut buf)
                    .map(|w| w.to_vec())
                    .map_err(|_| op_err("AES-KW unwrap failed (integrity check)"))
            }
        }};
    }
    match key.len() {
        16 => run!(aes_kw::KwAes128),
        24 => run!(aes_kw::KwAes192),
        32 => run!(aes_kw::KwAes256),
        _ => Err(op_err("invalid AES key length")),
    }
}

macro_rules! gcm_cipher {
    ($aes:ty, $tag:ty, $key:expr) => {
        AesGcm::<$aes, aes_gcm::aes::cipher::consts::U12, $tag>::new_from_slice($key)
            .map_err(|_| op_err("invalid AES-GCM key"))?
    };
}

fn gcm_crypt_96(
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    tag_bits: usize,
    data: &[u8],
) -> CryptoResult<Vec<u8>> {
    use aes_gcm::aes::cipher::consts::{U4, U8, U12, U13, U14, U15, U16};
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

/// AES-GCM with a non-96-bit IV (SP 800-38D §7.1): J0 is
/// GHASH_H(IV || 0-pad || [len(IV)]64), encryption is CTR
/// with inc32 starting at J0+1, the tag is GHASH over
/// AAD/ciphertext/lengths masked with E(K, J0). The `ghash`
/// crate does the polynomial; AES blocks come from `aes`.
fn gcm_crypt_general(
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    tag_bits: usize,
    data: &[u8],
) -> CryptoResult<Vec<u8>> {
    use ghash::universal_hash::{KeyInit as _, UniversalHash};
    if iv.is_empty() {
        return Err(op_err("AES-GCM iv must not be empty"));
    }
    if ![32, 64, 96, 104, 112, 120, 128].contains(&tag_bits) {
        return Err(op_err(format!("invalid AES-GCM tagLength: {tag_bits}")));
    }
    let tag_len = tag_bits / 8;
    let h = aes_block_encrypt(key, &[0u8; 16]);
    let ghash = |parts: &[&[u8]]| -> [u8; 16] {
        let mut gh = ghash::GHash::new_from_slice(&h).expect("16-byte GHASH key");
        for part in parts {
            gh.update_padded(part);
        }
        gh.finalize().into()
    };
    let j0: [u8; 16] = if iv.len() == 12 {
        let mut j = [0u8; 16];
        j[..12].copy_from_slice(iv);
        j[15] = 1;
        j
    } else {
        let mut len_block = [0u8; 16];
        len_block[8..].copy_from_slice(&((iv.len() as u64) * 8).to_be_bytes());
        ghash(&[iv, &len_block])
    };
    let inc32 = |block: &[u8; 16]| -> [u8; 16] {
        let mut out = *block;
        let n = u32::from_be_bytes(out[12..].try_into().expect("4 bytes")).wrapping_add(1);
        out[12..].copy_from_slice(&n.to_be_bytes());
        out
    };
    let ctr_apply = |input: &[u8]| -> Vec<u8> {
        let mut counter = inc32(&j0);
        let mut out = Vec::with_capacity(input.len());
        for chunk in input.chunks(16) {
            let stream = aes_block_encrypt(key, &counter);
            out.extend(chunk.iter().zip(stream.iter()).map(|(a, b)| a ^ b));
            counter = inc32(&counter);
        }
        out
    };
    let compute_tag = |ciphertext: &[u8]| -> Vec<u8> {
        let mut len_block = [0u8; 16];
        len_block[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        len_block[8..].copy_from_slice(&((ciphertext.len() as u64) * 8).to_be_bytes());
        let s = ghash(&[aad, ciphertext, &len_block]);
        let mask = aes_block_encrypt(key, &j0);
        s.iter()
            .zip(mask.iter())
            .map(|(a, b)| a ^ b)
            .take(tag_len)
            .collect()
    };
    if encrypt {
        let ciphertext = ctr_apply(data);
        let tag = compute_tag(&ciphertext);
        let mut out = ciphertext;
        out.extend_from_slice(&tag);
        Ok(out)
    } else {
        if data.len() < tag_len {
            return Err(op_err(
                "AES-GCM decryption failed (ciphertext shorter than tag)",
            ));
        }
        let (ciphertext, tag) = data.split_at(data.len() - tag_len);
        let expected = compute_tag(ciphertext);
        // Constant-time tag comparison.
        let mut diff = 0u8;
        for i in 0..tag_len {
            diff |= tag[i] ^ expected[i];
        }
        if diff != 0 {
            return Err(op_err(
                "AES-GCM decryption failed (authentication tag mismatch)",
            ));
        }
        Ok(ctr_apply(ciphertext))
    }
}

fn gcm_crypt(
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    tag_bits: usize,
    data: &[u8],
) -> CryptoResult<Vec<u8>> {
    if iv.len() == 12 {
        gcm_crypt_96(encrypt, key, iv, aad, tag_bits, data)
    } else {
        gcm_crypt_general(encrypt, key, iv, aad, tag_bits, data)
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

/// Symmetric encrypt/decrypt core shared by the encrypt /
/// decrypt operations and wrap/unwrap. `iv` is the IV (GCM/
/// CBC) or counter block (CTR); unused for AES-KW.
fn symmetric_crypt(
    encrypt: bool,
    alg: &str,
    key: &[u8],
    req: &Req,
    iv: &[u8],
    data: &[u8],
) -> CryptoResult<Vec<u8>> {
    match alg {
        "AES-GCM" => {
            let aad = req.bytes_field("aad");
            let tag_bits = req.u64_field("tagLength").unwrap_or(128) as usize;
            gcm_crypt(encrypt, key, iv, &aad, tag_bits, data)
        }
        "AES-CBC" => cbc_crypt(encrypt, key, iv, data),
        "AES-CTR" => {
            let length = req
                .u64_field("counterLength")
                .ok_or_else(|| op_err("AES-CTR requires a counter length"))?
                as usize;
            ctr_crypt(key, iv, length, data)
        }
        "AES-KW" => kw_crypt(encrypt, key, data),
        other => Err(not_supported(format!("unsupported algorithm: {other}"))),
    }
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
        "SHA-1" => run!(Sha1),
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
        "SHA-1" => run!(Sha1),
        "SHA-256" => run!(Sha256),
        "SHA-384" => run!(Sha384),
        "SHA-512" => run!(Sha512),
        other => Err(not_supported(format!("unsupported HMAC hash: {other}"))),
    }
}

// ---- DER (ASN.1 TLV) for spki/pkcs8 ----------------------------
// Plain encoding/decoding around the vetted key material;
// the algorithm OIDs below are the whole grammar WebCrypto
// needs. Parsing is strict about tags, lengths and trailing
// bytes; anything else is a DataError, never a guess.

const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_RSASSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];
const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];
const OID_X25519: &[u8] = &[0x2b, 0x65, 0x6e];

fn curve_oid(curve: &str) -> Option<&'static [u8]> {
    match curve {
        "P-256" => Some(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]),
        "P-384" => Some(&[0x2b, 0x81, 0x04, 0x00, 0x22]),
        "P-521" => Some(&[0x2b, 0x81, 0x04, 0x00, 0x23]),
        _ => None,
    }
}

fn curve_field_len(curve: &str) -> usize {
    match curve {
        "P-384" => 48,
        "P-521" => 66,
        _ => 32,
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if content.len() < 0x80 {
        out.push(content.len() as u8);
    } else if content.len() < 0x100 {
        out.push(0x81);
        out.push(content.len() as u8);
    } else {
        out.push(0x82);
        out.extend_from_slice(&(content.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(content);
    out
}
fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    der_tlv(0x30, &parts.concat())
}
fn der_oid(oid: &[u8]) -> Vec<u8> {
    der_tlv(0x06, oid)
}
fn der_null() -> Vec<u8> {
    vec![0x05, 0x00]
}
fn der_octet(bytes: &[u8]) -> Vec<u8> {
    der_tlv(0x04, bytes)
}
fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut content = vec![0u8];
    content.extend_from_slice(bytes);
    der_tlv(0x03, &content)
}
/// DER INTEGER for an unsigned big-endian value.
fn der_uint(bytes: &[u8]) -> Vec<u8> {
    let trimmed = trim_leading_zeros(bytes);
    let mut content = Vec::new();
    if trimmed.is_empty() {
        content.push(0);
    } else {
        if trimmed[0] & 0x80 != 0 {
            content.push(0);
        }
        content.extend_from_slice(trimmed);
    }
    der_tlv(0x02, &content)
}

fn trim_leading_zeros(bytes: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < bytes.len() && bytes[i] == 0 {
        i += 1;
    }
    &bytes[i..]
}

/// One parsed TLV: tag, content, and the remaining bytes.
fn der_read(bytes: &[u8]) -> CryptoResult<(u8, &[u8], &[u8])> {
    if bytes.len() < 2 {
        return Err(data_err("truncated DER"));
    }
    let tag = bytes[0];
    let first = bytes[1];
    let (len, header) = if first < 0x80 {
        (first as usize, 2)
    } else if first == 0x81 {
        if bytes.len() < 3 {
            return Err(data_err("truncated DER length"));
        }
        (bytes[2] as usize, 3)
    } else if first == 0x82 {
        if bytes.len() < 4 {
            return Err(data_err("truncated DER length"));
        }
        (u16::from_be_bytes([bytes[2], bytes[3]]) as usize, 4)
    } else {
        return Err(data_err("unsupported DER length form"));
    };
    if bytes.len() < header + len {
        return Err(data_err("truncated DER value"));
    }
    Ok((tag, &bytes[header..header + len], &bytes[header + len..]))
}

fn der_children(content: &[u8]) -> CryptoResult<Vec<(u8, &[u8])>> {
    let mut out = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let (tag, value, next) = der_read(rest)?;
        out.push((tag, value));
        rest = next;
    }
    Ok(out)
}

fn der_expect_seq(bytes: &[u8]) -> CryptoResult<Vec<(u8, &[u8])>> {
    let (tag, content, rest) = der_read(bytes)?;
    if tag != 0x30 || !rest.is_empty() {
        return Err(data_err("expected a single DER SEQUENCE"));
    }
    der_children(content)
}

/// AlgorithmIdentifier for one of our key families.
fn der_alg_id(alg: &str, curve: Option<&str>) -> Vec<u8> {
    match alg {
        "ECDSA" | "ECDH" => der_seq(&[
            der_oid(OID_EC_PUBLIC_KEY),
            der_oid(curve_oid(curve.unwrap_or("P-256")).unwrap_or_default()),
        ]),
        "Ed25519" => der_seq(&[der_oid(OID_ED25519)]),
        "X25519" => der_seq(&[der_oid(OID_X25519)]),
        _ => der_seq(&[der_oid(OID_RSA_ENCRYPTION), der_null()]),
    }
}

fn spki_der(alg: &str, curve: Option<&str>, public_bytes: &[u8]) -> Vec<u8> {
    der_seq(&[der_alg_id(alg, curve), der_bit_string(public_bytes)])
}

/// Parse an SPKI, checking the algorithm OID matches the
/// requested family/curve. Returns the subjectPublicKey
/// bytes (EC point / RSA SEQUENCE / 32-byte OKP key).
fn parse_spki(alg: &str, curve: Option<&str>, der: &[u8]) -> CryptoResult<Vec<u8>> {
    let parts = der_expect_seq(der)?;
    if parts.len() != 2 || parts[0].0 != 0x30 || parts[1].0 != 0x03 {
        return Err(data_err("malformed SubjectPublicKeyInfo"));
    }
    let alg_parts = der_children(parts[0].1)?;
    if alg_parts.is_empty() || alg_parts[0].0 != 0x06 {
        return Err(data_err("malformed AlgorithmIdentifier"));
    }
    let oid = alg_parts[0].1;
    let ok = match alg {
        "ECDSA" | "ECDH" => {
            oid == OID_EC_PUBLIC_KEY
                && alg_parts.len() == 2
                && alg_parts[1].0 == 0x06
                && Some(alg_parts[1].1) == curve_oid(curve.unwrap_or(""))
        }
        "Ed25519" => oid == OID_ED25519,
        "X25519" => oid == OID_X25519,
        _ => oid == OID_RSA_ENCRYPTION || oid == OID_RSASSA_PSS,
    };
    if !ok {
        return Err(data_err(
            "SPKI algorithm does not match the import algorithm",
        ));
    }
    let bits = parts[1].1;
    if bits.is_empty() || bits[0] != 0 {
        return Err(data_err("SPKI bit string must be byte-aligned"));
    }
    Ok(bits[1..].to_vec())
}

fn pkcs8_der(alg: &str, curve: Option<&str>, private_der: &[u8]) -> Vec<u8> {
    der_seq(&[
        der_uint(&[0]),
        der_alg_id(alg, curve),
        der_octet(private_der),
    ])
}

/// Parse a PKCS#8 PrivateKeyInfo, checking the algorithm
/// OID. Returns the privateKey octet-string contents.
fn parse_pkcs8(alg: &str, curve: Option<&str>, der: &[u8]) -> CryptoResult<Vec<u8>> {
    let parts = der_expect_seq(der)?;
    if parts.len() < 3 || parts[0].0 != 0x02 || parts[1].0 != 0x30 || parts[2].0 != 0x04 {
        return Err(data_err("malformed PrivateKeyInfo"));
    }
    let alg_parts = der_children(parts[1].1)?;
    if alg_parts.is_empty() || alg_parts[0].0 != 0x06 {
        return Err(data_err("malformed AlgorithmIdentifier"));
    }
    let oid = alg_parts[0].1;
    let ok = match alg {
        "ECDSA" | "ECDH" => {
            oid == OID_EC_PUBLIC_KEY
                && alg_parts.len() == 2
                && alg_parts[1].0 == 0x06
                && Some(alg_parts[1].1) == curve_oid(curve.unwrap_or(""))
        }
        "Ed25519" => oid == OID_ED25519,
        "X25519" => oid == OID_X25519,
        _ => oid == OID_RSA_ENCRYPTION || oid == OID_RSASSA_PSS,
    };
    if !ok {
        return Err(data_err(
            "PKCS#8 algorithm does not match the import algorithm",
        ));
    }
    Ok(parts[2].1.to_vec())
}

// ---- EC (P-256/P-384/P-521) ------------------------------------
// One macro stamps the per-curve operations over the three
// RustCrypto curve crates; the dispatchers below pick by
// namedCurve. Signing is prehash (the caller hashes with
// the requested hash; RFC 6979 deterministic k inside).

macro_rules! ec_curve_fns {
    ($point:ident, $validate:ident, $sign:ident, $verify:ident, $ecdh:ident, $m:ident) => {
        fn $point(scalar: &[u8]) -> CryptoResult<Vec<u8>> {
            let sk = $m::ecdsa::SigningKey::from_slice(scalar)
                .map_err(|_| data_err("invalid EC private key"))?;
            Ok(sk.verifying_key().to_sec1_point(false).as_bytes().to_vec())
        }
        fn $validate(point: &[u8]) -> bool {
            $m::PublicKey::from_sec1_bytes(point).is_ok()
        }
        fn $sign(scalar: &[u8], prehash: &[u8]) -> CryptoResult<Vec<u8>> {
            use $m::ecdsa::signature::hazmat::PrehashSigner;
            let sk = $m::ecdsa::SigningKey::from_slice(scalar)
                .map_err(|_| data_err("invalid EC private key"))?;
            let sig: $m::ecdsa::Signature = sk.sign_prehash(prehash)
                .map_err(|_| op_err("ECDSA signing failed"))?;
            Ok(sig.to_bytes().to_vec())
        }
        fn $verify(point: &[u8], prehash: &[u8], signature: &[u8]) -> bool {
            use $m::ecdsa::signature::hazmat::PrehashVerifier;
            let Ok(vk) = $m::ecdsa::VerifyingKey::from_sec1_bytes(point) else { return false };
            let Ok(sig) = $m::ecdsa::Signature::from_slice(signature) else { return false };
            vk.verify_prehash(prehash, &sig).is_ok()
        }
        fn $ecdh(scalar: &[u8], point: &[u8]) -> CryptoResult<Vec<u8>> {
            let secret = $m::SecretKey::from_slice(scalar)
                .map_err(|_| data_err("invalid EC private key"))?;
            let public = $m::PublicKey::from_sec1_bytes(point)
                .map_err(|_| data_err("invalid EC public key"))?;
            Ok(secret.diffie_hellman(&public).raw_secret_bytes().to_vec())
        }
    };
}
ec_curve_fns!(
    ec_point_256,
    ec_validate_256,
    ec_sign_256,
    ec_verify_256,
    ec_ecdh_256,
    p256
);
ec_curve_fns!(
    ec_point_384,
    ec_validate_384,
    ec_sign_384,
    ec_verify_384,
    ec_ecdh_384,
    p384
);
ec_curve_fns!(
    ec_point_521,
    ec_validate_521,
    ec_sign_521,
    ec_verify_521,
    ec_ecdh_521,
    p521
);

fn ec_public_point(curve: &str, scalar: &[u8]) -> CryptoResult<Vec<u8>> {
    match curve {
        "P-384" => ec_point_384(scalar),
        "P-521" => ec_point_521(scalar),
        _ => ec_point_256(scalar),
    }
}
fn ec_validate_point(curve: &str, point: &[u8]) -> bool {
    // WebCrypto raw/SPKI EC points are the uncompressed form.
    if point.len() != 1 + 2 * curve_field_len(curve) || point.first() != Some(&4) {
        return false;
    }
    match curve {
        "P-384" => ec_validate_384(point),
        "P-521" => ec_validate_521(point),
        _ => ec_validate_256(point),
    }
}
fn ec_sign(curve: &str, scalar: &[u8], prehash: &[u8]) -> CryptoResult<Vec<u8>> {
    match curve {
        "P-384" => ec_sign_384(scalar, prehash),
        "P-521" => ec_sign_521(scalar, prehash),
        _ => ec_sign_256(scalar, prehash),
    }
}
fn ec_verify(curve: &str, point: &[u8], prehash: &[u8], signature: &[u8]) -> bool {
    match curve {
        "P-384" => ec_verify_384(point, prehash, signature),
        "P-521" => ec_verify_521(point, prehash, signature),
        _ => ec_verify_256(point, prehash, signature),
    }
}
fn ec_derive(curve: &str, scalar: &[u8], point: &[u8]) -> CryptoResult<Vec<u8>> {
    match curve {
        "P-384" => ec_ecdh_384(scalar, point),
        "P-521" => ec_ecdh_521(scalar, point),
        _ => ec_ecdh_256(scalar, point),
    }
}

/// Generate an EC scalar by rejection sampling from the OS
/// RNG (uniform in [1, n)); P-521's excess top bits are
/// masked first so rejection stays rare.
fn ec_generate_scalar(curve: &str) -> CryptoResult<Vec<u8>> {
    let len = curve_field_len(curve);
    loop {
        let mut scalar = random_bytes(len)?;
        if curve == "P-521" {
            scalar[0] &= 0x01;
        }
        if ec_public_point(curve, &scalar).is_ok() {
            return Ok(scalar);
        }
    }
}

fn canonical_curve(name: &str) -> Option<&'static str> {
    match name {
        "P-256" => Some("P-256"),
        "P-384" => Some("P-384"),
        "P-521" => Some("P-521"),
        _ => None,
    }
}

// ---- RSA --------------------------------------------------------

struct RsaComponents {
    n: Vec<u8>,
    e: Vec<u8>,
    d: Option<Vec<u8>>,
    p: Option<Vec<u8>>,
    q: Option<Vec<u8>>,
    dp: Option<Vec<u8>>,
    dq: Option<Vec<u8>>,
    qi: Option<Vec<u8>>,
}

fn boxed_uint(bytes: &[u8]) -> CryptoResult<rsa::BoxedUint> {
    let trimmed = trim_leading_zeros(bytes);
    let precision = ((trimmed.len() * 8).div_ceil(64) * 64).max(64) as u32;
    rsa::BoxedUint::from_be_slice(trimmed, precision).map_err(|_| data_err("invalid RSA component"))
}

fn modulus_bits(n: &[u8]) -> usize {
    let trimmed = trim_leading_zeros(n);
    if trimmed.is_empty() {
        return 0;
    }
    (trimmed.len() - 1) * 8 + (8 - trimmed[0].leading_zeros() as usize)
}

fn rsa_public_key(components: &RsaComponents) -> CryptoResult<rsa::PublicKey> {
    rsa::PublicKey::new_with_size_limits(
        boxed_uint(&components.n)?,
        boxed_uint(&components.e)?,
        512..=8192,
    )
    .map_err(|e| data_err(format!("invalid RSA public key: {e}")))
}

fn rsa_private_key(components: &RsaComponents) -> CryptoResult<rsa::PrivateKey> {
    let (Some(d), Some(p), Some(q)) = (&components.d, &components.p, &components.q) else {
        return Err(data_err("RSA private key requires d, p and q"));
    };
    rsa::PrivateKey::from_components(
        boxed_uint(&components.n)?,
        boxed_uint(&components.e)?,
        boxed_uint(d)?,
        vec![boxed_uint(p)?, boxed_uint(q)?],
    )
    .map_err(|e| data_err(format!("invalid RSA private key: {e}")))
}

/// Components out of a generated/validated private key
/// (CRT values via precompute + crt_coefficient).
fn rsa_components_of(private: &rsa::PrivateKey) -> CryptoResult<RsaComponents> {
    use rsa::traits::{PrivateKeyParts, PublicKeyParts};
    let mut private = private.clone();
    private
        .precompute()
        .map_err(|e| op_err(format!("RSA precompute failed: {e}")))?;
    let primes = private.primes();
    if primes.len() != 2 {
        return Err(op_err("only two-prime RSA keys are supported"));
    }
    Ok(RsaComponents {
        n: private.n_bytes().to_vec(),
        e: private.e_bytes().to_vec(),
        d: Some(private.d().to_be_bytes_trimmed_vartime().to_vec()),
        p: Some(primes[0].as_ref().to_be_bytes_trimmed_vartime().to_vec()),
        q: Some(primes[1].as_ref().to_be_bytes_trimmed_vartime().to_vec()),
        dp: private
            .dp()
            .map(|v| v.to_be_bytes_trimmed_vartime().to_vec()),
        dq: private
            .dq()
            .map(|v| v.to_be_bytes_trimmed_vartime().to_vec()),
        qi: private
            .crt_coefficient()
            .map(|v| v.to_be_bytes_trimmed_vartime().to_vec()),
    })
}

fn rsa_spki_der(components: &RsaComponents) -> Vec<u8> {
    let inner = der_seq(&[der_uint(&components.n), der_uint(&components.e)]);
    spki_der("RSA-OAEP", None, &inner)
}

fn rsa_pkcs8_der(components: &RsaComponents) -> CryptoResult<Vec<u8>> {
    let (Some(d), Some(p), Some(q), Some(dp), Some(dq), Some(qi)) = (
        &components.d,
        &components.p,
        &components.q,
        &components.dp,
        &components.dq,
        &components.qi,
    ) else {
        return Err(data_err("RSA private key requires CRT components"));
    };
    let inner = der_seq(&[
        der_uint(&[0]),
        der_uint(&components.n),
        der_uint(&components.e),
        der_uint(d),
        der_uint(p),
        der_uint(q),
        der_uint(dp),
        der_uint(dq),
        der_uint(qi),
    ]);
    Ok(pkcs8_der("RSA-OAEP", None, &inner))
}

fn parse_rsa_public_der(spki: &[u8]) -> CryptoResult<RsaComponents> {
    let inner = parse_spki("RSA-OAEP", None, spki)?;
    let parts = der_expect_seq(&inner)?;
    if parts.len() != 2 || parts[0].0 != 0x02 || parts[1].0 != 0x02 {
        return Err(data_err("malformed RSAPublicKey"));
    }
    Ok(RsaComponents {
        n: trim_leading_zeros(parts[0].1).to_vec(),
        e: trim_leading_zeros(parts[1].1).to_vec(),
        d: None,
        p: None,
        q: None,
        dp: None,
        dq: None,
        qi: None,
    })
}

fn parse_rsa_private_der(pkcs8: &[u8]) -> CryptoResult<RsaComponents> {
    let inner = parse_pkcs8("RSA-OAEP", None, pkcs8)?;
    let parts = der_expect_seq(&inner)?;
    if parts.len() != 9 || parts.iter().any(|(tag, _)| *tag != 0x02) {
        return Err(data_err("malformed RSAPrivateKey (two-prime only)"));
    }
    let get = |i: usize| trim_leading_zeros(parts[i].1).to_vec();
    Ok(RsaComponents {
        n: get(1),
        e: get(2),
        d: Some(get(3)),
        p: Some(get(4)),
        q: Some(get(5)),
        dp: Some(get(6)),
        dq: Some(get(7)),
        qi: Some(get(8)),
    })
}

// ---- key construction -------------------------------------------

fn clone_key(key: &StoredKey) -> StoredKey {
    StoredKey {
        alg: key.alg,
        hash: key.hash,
        curve: key.curve,
        modulus_len: key.modulus_len,
        public_exponent: key.public_exponent.clone(),
        material: match &key.material {
            Material::Secret(b) => Material::Secret(b.clone()),
            Material::EcPrivate(b) => Material::EcPrivate(b.clone()),
            Material::EcPublic(b) => Material::EcPublic(b.clone()),
            Material::RsaPrivate(b) => Material::RsaPrivate(b.clone()),
            Material::RsaPublic(b) => Material::RsaPublic(b.clone()),
            Material::EdPrivate(b) => Material::EdPrivate(*b),
            Material::EdPublic(b) => Material::EdPublic(*b),
            Material::XPrivate(b) => Material::XPrivate(*b),
            Material::XPublic(b) => Material::XPublic(*b),
        },
        extractable: key.extractable,
        usages: key.usages.clone(),
    }
}

fn secret_key(
    alg: &'static str,
    hash: Option<&'static str>,
    material: Vec<u8>,
    extractable: bool,
    usages: Vec<String>,
) -> CryptoResult<StoredKey> {
    validate_usages(alg, "secret", &usages)?;
    Ok(StoredKey {
        alg,
        hash,
        curve: None,
        modulus_len: None,
        public_exponent: None,
        material: Material::Secret(material),
        extractable,
        usages,
    })
}

/// Build a secret key from raw material + algorithm params.
/// Shared by importKey (raw/jwk), deriveKey and unwrapKey.
fn secret_from_material(
    alg: &str,
    hash: Option<&str>,
    mut material: Vec<u8>,
    extractable: bool,
    usages: Vec<String>,
    length_bits: Option<usize>,
) -> CryptoResult<StoredKey> {
    match alg {
        "AES-GCM" | "AES-CBC" | "AES-CTR" | "AES-KW" => {
            check_aes_length(material.len() * 8)
                .map_err(|_| data_err("AES key data must be 16, 24 or 32 bytes"))?;
            secret_key(aes_alg_static(alg), None, material, extractable, usages)
        }
        "HMAC" => {
            let hash_name = hash.unwrap_or("");
            let hash = canonical_hash(hash_name)
                .ok_or_else(|| not_supported(format!("unsupported HMAC hash: {hash_name}")))?;
            if material.is_empty() {
                return Err(data_err("HMAC key data must not be empty"));
            }
            if let Some(bits) = length_bits {
                if bits == 0 || bits > material.len() * 8 {
                    return Err(data_err("HMAC length exceeds the key data"));
                }
                material.truncate(bits.div_ceil(8));
            }
            secret_key("HMAC", Some(hash), material, extractable, usages)
        }
        "HKDF" | "PBKDF2" => {
            if extractable {
                return Err(syntax_err(format!("{alg} keys must not be extractable")));
            }
            secret_key(
                if alg == "HKDF" { "HKDF" } else { "PBKDF2" },
                None,
                material,
                extractable,
                usages,
            )
        }
        other => Err(not_supported(format!("unsupported algorithm: {other}"))),
    }
}

struct PairParts {
    alg: &'static str,
    hash: Option<&'static str>,
    curve: Option<&'static str>,
    modulus_len: Option<usize>,
    public_exponent: Option<Vec<u8>>,
    public_material: Material,
    private_material: Material,
}

/// Split generateKey usages across a pair: every usage must
/// be recognised for one side, the private side must end up
/// non-empty, the public key is always extractable.
fn pair_keys(
    parts: PairParts,
    extractable: bool,
    usages: &[String],
) -> CryptoResult<(StoredKey, StoredKey)> {
    let pub_recognised = recognised_usages(parts.alg, "public").unwrap_or(&[]);
    let priv_recognised = recognised_usages(parts.alg, "private").unwrap_or(&[]);
    for usage in usages {
        if !pub_recognised.contains(&usage.as_str()) && !priv_recognised.contains(&usage.as_str()) {
            return Err(syntax_err(format!(
                "usage '{usage}' is not recognised for {}",
                parts.alg
            )));
        }
    }
    let public_usages: Vec<String> = usages
        .iter()
        .filter(|u| pub_recognised.contains(&u.as_str()))
        .cloned()
        .collect();
    let private_usages: Vec<String> = usages
        .iter()
        .filter(|u| priv_recognised.contains(&u.as_str()))
        .cloned()
        .collect();
    validate_usages(parts.alg, "private", &private_usages)?;
    let public = StoredKey {
        alg: parts.alg,
        hash: parts.hash,
        curve: parts.curve,
        modulus_len: parts.modulus_len,
        public_exponent: parts.public_exponent.clone(),
        material: parts.public_material,
        extractable: true,
        usages: public_usages,
    };
    let private = StoredKey {
        alg: parts.alg,
        hash: parts.hash,
        curve: parts.curve,
        modulus_len: parts.modulus_len,
        public_exponent: parts.public_exponent,
        material: parts.private_material,
        extractable,
        usages: private_usages,
    };
    Ok((public, private))
}

fn asymmetric_key(
    alg: &'static str,
    hash: Option<&'static str>,
    curve: Option<&'static str>,
    modulus_len: Option<usize>,
    public_exponent: Option<Vec<u8>>,
    material: Material,
    extractable: bool,
    usages: Vec<String>,
) -> CryptoResult<StoredKey> {
    let key = StoredKey {
        alg,
        hash,
        curve,
        modulus_len,
        public_exponent,
        material,
        extractable,
        usages,
    };
    validate_usages(alg, key.key_type(), &key.usages)?;
    Ok(key)
}

fn alg_static(alg: &str) -> Option<&'static str> {
    Some(match alg {
        "AES-GCM" => "AES-GCM",
        "AES-CBC" => "AES-CBC",
        "AES-CTR" => "AES-CTR",
        "AES-KW" => "AES-KW",
        "HMAC" => "HMAC",
        "HKDF" => "HKDF",
        "PBKDF2" => "PBKDF2",
        "ECDSA" => "ECDSA",
        "ECDH" => "ECDH",
        "RSA-OAEP" => "RSA-OAEP",
        "RSA-PSS" => "RSA-PSS",
        "RSASSA-PKCS1-v1_5" => "RSASSA-PKCS1-v1_5",
        "Ed25519" => "Ed25519",
        "X25519" => "X25519",
        _ => return None,
    })
}

fn req_hash(req: &Req, field: &str) -> CryptoResult<&'static str> {
    let name = req.str_field(field).unwrap_or("");
    canonical_hash(name).ok_or_else(|| not_supported(format!("unsupported hash: {name}")))
}

fn req_curve(req: &Req) -> CryptoResult<&'static str> {
    let name = req.str_field("curve").unwrap_or("");
    canonical_curve(name).ok_or_else(|| not_supported(format!("unsupported namedCurve: {name}")))
}

fn op_generate_key(store: &KeyStore, next_id: &Cell<u64>, req: &Req) -> CryptoResult<Outcome> {
    let alg = req.str_field("alg").unwrap_or("");
    let usages = req.usages();
    let extractable = req.bool_field("extractable");
    match alg {
        "AES-GCM" | "AES-CBC" | "AES-CTR" | "AES-KW" => {
            let bits = req
                .u64_field("length")
                .ok_or_else(|| op_err("AES generateKey requires a length"))?
                as usize;
            check_aes_length(bits)?;
            let key = secret_key(
                aes_alg_static(alg),
                None,
                random_bytes(bits / 8)?,
                extractable,
                usages,
            )?;
            Ok(store_key(store, next_id, key))
        }
        "HMAC" => {
            let hash = req_hash(req, "hash")?;
            let bits = req
                .u64_field("length")
                .map(|n| n as usize)
                .unwrap_or_else(|| hash_block_bits(hash));
            if bits == 0 {
                return Err(op_err("HMAC key length must not be zero"));
            }
            let key = secret_key(
                "HMAC",
                Some(hash),
                random_bytes(bits.div_ceil(8))?,
                extractable,
                usages,
            )?;
            Ok(store_key(store, next_id, key))
        }
        "HKDF" | "PBKDF2" => Err(not_supported(format!(
            "{alg} keys are imported, not generated"
        ))),
        "ECDSA" | "ECDH" => {
            let curve = req_curve(req)?;
            let scalar = ec_generate_scalar(curve)?;
            let point = ec_public_point(curve, &scalar)?;
            let (public, private) = pair_keys(
                PairParts {
                    alg: alg_static(alg).expect("known"),
                    hash: None,
                    curve: Some(curve),
                    modulus_len: None,
                    public_exponent: None,
                    public_material: Material::EcPublic(point),
                    private_material: Material::EcPrivate(scalar),
                },
                extractable,
                &usages,
            )?;
            Ok(store_pair(store, next_id, public, private))
        }
        "RSA-OAEP" | "RSA-PSS" | "RSASSA-PKCS1-v1_5" => {
            let hash = req_hash(req, "hash")?;
            let modulus = req
                .u64_field("modulusLength")
                .ok_or_else(|| op_err("RSA generateKey requires modulusLength"))?
                as usize;
            if !(512..=8192).contains(&modulus) {
                return Err(op_err(format!(
                    "RSA modulusLength must be between 512 and 8192, got {modulus}"
                )));
            }
            let exponent = req.bytes_field("publicExponent");
            let exponent_trimmed = trim_leading_zeros(&exponent);
            if exponent_trimmed.is_empty()
                || exponent_trimmed[exponent_trimmed.len() - 1] % 2 == 0
                || (exponent_trimmed.len() == 1 && exponent_trimmed[0] < 3)
            {
                return Err(op_err(
                    "RSA publicExponent must be an odd integer of at least 3",
                ));
            }
            let exp = boxed_uint(exponent_trimmed)?;
            let mut rng = OsRng;
            let private = if modulus >= 1024 {
                rsa::PrivateKey::new_with_exp(&mut rng, modulus, exp)
            } else {
                rsa::PrivateKey::new_with_exp_unchecked(&mut rng, modulus, exp)
            }
            .map_err(|e| op_err(format!("RSA key generation failed: {e}")))?;
            let components = rsa_components_of(&private)?;
            let (public, private) = pair_keys(
                PairParts {
                    alg: alg_static(alg).expect("known"),
                    hash: Some(hash),
                    curve: None,
                    modulus_len: Some(modulus_bits(&components.n)),
                    public_exponent: Some(components.e.clone()),
                    public_material: Material::RsaPublic(rsa_spki_der(&components)),
                    private_material: Material::RsaPrivate(rsa_pkcs8_der(&components)?),
                },
                extractable,
                &usages,
            )?;
            Ok(store_pair(store, next_id, public, private))
        }
        "Ed25519" => {
            let seed: [u8; 32] = random_bytes(32)?.try_into().expect("32 bytes");
            let public = ed25519_dalek::SigningKey::from_bytes(&seed)
                .verifying_key()
                .to_bytes();
            let (public, private) = pair_keys(
                PairParts {
                    alg: "Ed25519",
                    hash: None,
                    curve: None,
                    modulus_len: None,
                    public_exponent: None,
                    public_material: Material::EdPublic(public),
                    private_material: Material::EdPrivate(seed),
                },
                extractable,
                &usages,
            )?;
            Ok(store_pair(store, next_id, public, private))
        }
        "X25519" => {
            let secret: [u8; 32] = random_bytes(32)?.try_into().expect("32 bytes");
            let public = *x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(secret))
                .as_bytes();
            let (public, private) = pair_keys(
                PairParts {
                    alg: "X25519",
                    hash: None,
                    curve: None,
                    modulus_len: None,
                    public_exponent: None,
                    public_material: Material::XPublic(public),
                    private_material: Material::XPrivate(secret),
                },
                extractable,
                &usages,
            )?;
            Ok(store_pair(store, next_id, public, private))
        }
        other => Err(not_supported(format!("unsupported algorithm: {other}"))),
    }
}

// ---- import -----------------------------------------------------

fn jwk_common_checks(jwk: &Json, extractable: bool, usages: &[String]) -> CryptoResult<()> {
    if let Some(ext) = jwk.get("ext").and_then(Json::as_bool)
        && extractable
        && !ext
    {
        return Err(data_err("JWK ext is false but extractable is true"));
    }
    if let Some(ops) = jwk.get("key_ops").and_then(Json::as_array) {
        for usage in usages {
            if !ops.iter().any(|o| o.as_str() == Some(usage.as_str())) {
                return Err(data_err(format!(
                    "usage '{usage}' is not in the JWK key_ops"
                )));
            }
        }
    }
    Ok(())
}

fn jwk_field(jwk: &Json, name: &str) -> CryptoResult<Vec<u8>> {
    let text = jwk
        .get(name)
        .and_then(Json::as_str)
        .ok_or_else(|| data_err(format!("JWK is missing '{name}'")))?;
    b64url_decode(text)
}

fn import_key_material(
    format: &str,
    data: &[u8],
    alg: &str,
    hash: Option<&str>,
    curve: Option<&str>,
    length_bits: Option<usize>,
    extractable: bool,
    usages: Vec<String>,
    jwk: Option<&Json>,
) -> CryptoResult<StoredKey> {
    let alg_s =
        alg_static(alg).ok_or_else(|| not_supported(format!("unsupported algorithm: {alg}")))?;
    let pair = is_pair_alg(alg);
    let key = match format {
        "raw" => {
            if !pair {
                secret_from_material(alg, hash, data.to_vec(), extractable, usages, length_bits)?
            } else {
                match alg {
                    "ECDSA" | "ECDH" => {
                        let curve = canonical_curve(curve.unwrap_or(""))
                            .ok_or_else(|| not_supported("unsupported namedCurve"))?;
                        if !ec_validate_point(curve, data) {
                            return Err(data_err(
                                "raw EC key data is not a valid uncompressed point",
                            ));
                        }
                        asymmetric_key(
                            alg_s,
                            None,
                            Some(curve),
                            None,
                            None,
                            Material::EcPublic(data.to_vec()),
                            extractable,
                            usages,
                        )?
                    }
                    "Ed25519" => {
                        let bytes: [u8; 32] = data
                            .try_into()
                            .map_err(|_| data_err("raw Ed25519 key data must be 32 bytes"))?;
                        ed25519_dalek::VerifyingKey::from_bytes(&bytes)
                            .map_err(|_| data_err("invalid Ed25519 public key"))?;
                        asymmetric_key(
                            alg_s,
                            None,
                            None,
                            None,
                            None,
                            Material::EdPublic(bytes),
                            extractable,
                            usages,
                        )?
                    }
                    "X25519" => {
                        let bytes: [u8; 32] = data
                            .try_into()
                            .map_err(|_| data_err("raw X25519 key data must be 32 bytes"))?;
                        asymmetric_key(
                            alg_s,
                            None,
                            None,
                            None,
                            None,
                            Material::XPublic(bytes),
                            extractable,
                            usages,
                        )?
                    }
                    _ => return Err(not_supported(format!("{alg} keys do not import as raw"))),
                }
            }
        }
        "spki" => {
            if !pair {
                return Err(not_supported(format!(
                    "spki is an asymmetric key format; {alg} keys import as raw/jwk"
                )));
            }
            match alg {
                "ECDSA" | "ECDH" => {
                    let curve = canonical_curve(curve.unwrap_or(""))
                        .ok_or_else(|| not_supported("unsupported namedCurve"))?;
                    let point = parse_spki(alg, Some(curve), data)?;
                    if !ec_validate_point(curve, &point) {
                        return Err(data_err("SPKI EC point is not valid for the curve"));
                    }
                    asymmetric_key(
                        alg_s,
                        None,
                        Some(curve),
                        None,
                        None,
                        Material::EcPublic(point),
                        extractable,
                        usages,
                    )?
                }
                "Ed25519" | "X25519" => {
                    let bytes = parse_spki(alg, None, data)?;
                    let bytes: [u8; 32] = bytes
                        .as_slice()
                        .try_into()
                        .map_err(|_| data_err("SPKI OKP key must be 32 bytes"))?;
                    if alg == "Ed25519" {
                        ed25519_dalek::VerifyingKey::from_bytes(&bytes)
                            .map_err(|_| data_err("invalid Ed25519 public key"))?;
                        asymmetric_key(
                            alg_s,
                            None,
                            None,
                            None,
                            None,
                            Material::EdPublic(bytes),
                            extractable,
                            usages,
                        )?
                    } else {
                        asymmetric_key(
                            alg_s,
                            None,
                            None,
                            None,
                            None,
                            Material::XPublic(bytes),
                            extractable,
                            usages,
                        )?
                    }
                }
                _ => {
                    let hash = canonical_hash(hash.unwrap_or(""))
                        .ok_or_else(|| not_supported("unsupported RSA hash"))?;
                    let components = parse_rsa_public_der(data)?;
                    rsa_public_key(&components)?;
                    asymmetric_key(
                        alg_s,
                        Some(hash),
                        None,
                        Some(modulus_bits(&components.n)),
                        Some(components.e.clone()),
                        Material::RsaPublic(rsa_spki_der(&components)),
                        extractable,
                        usages,
                    )?
                }
            }
        }
        "pkcs8" => {
            if !pair {
                return Err(not_supported(format!(
                    "pkcs8 is an asymmetric key format; {alg} keys import as raw/jwk"
                )));
            }
            match alg {
                "ECDSA" | "ECDH" => {
                    let curve = canonical_curve(curve.unwrap_or(""))
                        .ok_or_else(|| not_supported("unsupported namedCurve"))?;
                    let inner = parse_pkcs8(alg, Some(curve), data)?;
                    let parts = der_expect_seq(&inner)?;
                    if parts.len() < 2 || parts[0].0 != 0x02 || parts[1].0 != 0x04 {
                        return Err(data_err("malformed ECPrivateKey"));
                    }
                    let raw_scalar = trim_leading_zeros(parts[1].1);
                    let field = curve_field_len(curve);
                    if raw_scalar.len() > field {
                        return Err(data_err("EC private key scalar is too large"));
                    }
                    let mut scalar = vec![0u8; field - raw_scalar.len()];
                    scalar.extend_from_slice(raw_scalar);
                    let point = ec_public_point(curve, &scalar)?;
                    // A [1] publicKey, when present, must agree.
                    for (tag, value) in &parts[2..] {
                        if *tag == 0xa1 {
                            let inner_parts = der_children(value)?;
                            if inner_parts.len() == 1 && inner_parts[0].0 == 0x03 {
                                let bits = inner_parts[0].1;
                                if bits.is_empty() || bits[0] != 0 || bits[1..] != point[..] {
                                    return Err(data_err(
                                        "ECPrivateKey public key does not match the private key",
                                    ));
                                }
                            }
                        }
                    }
                    asymmetric_key(
                        alg_s,
                        None,
                        Some(curve),
                        None,
                        None,
                        Material::EcPrivate(scalar),
                        extractable,
                        usages,
                    )?
                }
                "Ed25519" | "X25519" => {
                    let inner = parse_pkcs8(alg, None, data)?;
                    let (tag, seed, rest) = der_read(&inner)?;
                    if tag != 0x04 || !rest.is_empty() {
                        return Err(data_err("malformed OKP private key"));
                    }
                    let bytes: [u8; 32] = seed
                        .try_into()
                        .map_err(|_| data_err("OKP private key must be 32 bytes"))?;
                    if alg == "Ed25519" {
                        asymmetric_key(
                            alg_s,
                            None,
                            None,
                            None,
                            None,
                            Material::EdPrivate(bytes),
                            extractable,
                            usages,
                        )?
                    } else {
                        asymmetric_key(
                            alg_s,
                            None,
                            None,
                            None,
                            None,
                            Material::XPrivate(bytes),
                            extractable,
                            usages,
                        )?
                    }
                }
                _ => {
                    let hash = canonical_hash(hash.unwrap_or(""))
                        .ok_or_else(|| not_supported("unsupported RSA hash"))?;
                    let components = parse_rsa_private_der(data)?;
                    rsa_private_key(&components)?;
                    asymmetric_key(
                        alg_s,
                        Some(hash),
                        None,
                        Some(modulus_bits(&components.n)),
                        Some(components.e.clone()),
                        Material::RsaPrivate(rsa_pkcs8_der(&components)?),
                        extractable,
                        usages,
                    )?
                }
            }
        }
        "jwk" => {
            let jwk = jwk.ok_or_else(|| data_err("jwk import requires a JWK object"))?;
            jwk_common_checks(jwk, extractable, &usages)?;
            let kty = jwk.get("kty").and_then(Json::as_str).unwrap_or("");
            let key = match kty {
                "oct" => {
                    if pair {
                        return Err(data_err(format!("oct JWK cannot import as {alg}")));
                    }
                    secret_from_material(
                        alg,
                        hash,
                        jwk_field(jwk, "k")?,
                        extractable,
                        usages,
                        length_bits,
                    )?
                }
                "EC" => {
                    if alg != "ECDSA" && alg != "ECDH" {
                        return Err(data_err(format!("EC JWK cannot import as {alg}")));
                    }
                    let curve = canonical_curve(curve.unwrap_or(""))
                        .ok_or_else(|| not_supported("unsupported namedCurve"))?;
                    if jwk.get("crv").and_then(Json::as_str) != Some(curve) {
                        return Err(data_err("JWK crv does not match the import namedCurve"));
                    }
                    let field = curve_field_len(curve);
                    let x = jwk_field(jwk, "x")?;
                    let y = jwk_field(jwk, "y")?;
                    if x.len() != field || y.len() != field {
                        return Err(data_err("JWK EC coordinates have the wrong length"));
                    }
                    let mut point = vec![4u8];
                    point.extend_from_slice(&x);
                    point.extend_from_slice(&y);
                    if !ec_validate_point(curve, &point) {
                        return Err(data_err("JWK EC point is not on the curve"));
                    }
                    if jwk.get("d").is_some() {
                        let d = jwk_field(jwk, "d")?;
                        if d.len() != field || ec_public_point(curve, &d)? != point {
                            return Err(data_err("JWK EC private key does not match x/y"));
                        }
                        asymmetric_key(
                            alg_s,
                            None,
                            Some(curve),
                            None,
                            None,
                            Material::EcPrivate(d),
                            extractable,
                            usages,
                        )?
                    } else {
                        asymmetric_key(
                            alg_s,
                            None,
                            Some(curve),
                            None,
                            None,
                            Material::EcPublic(point),
                            extractable,
                            usages,
                        )?
                    }
                }
                "RSA" => {
                    if !matches!(alg, "RSA-OAEP" | "RSA-PSS" | "RSASSA-PKCS1-v1_5") {
                        return Err(data_err(format!("RSA JWK cannot import as {alg}")));
                    }
                    let hash = canonical_hash(hash.unwrap_or(""))
                        .ok_or_else(|| not_supported("unsupported RSA hash"))?;
                    let mut components = RsaComponents {
                        n: trim_leading_zeros(&jwk_field(jwk, "n")?).to_vec(),
                        e: trim_leading_zeros(&jwk_field(jwk, "e")?).to_vec(),
                        d: None,
                        p: None,
                        q: None,
                        dp: None,
                        dq: None,
                        qi: None,
                    };
                    if jwk.get("d").is_some() {
                        components.d = Some(trim_leading_zeros(&jwk_field(jwk, "d")?).to_vec());
                        components.p = Some(trim_leading_zeros(&jwk_field(jwk, "p")?).to_vec());
                        components.q = Some(trim_leading_zeros(&jwk_field(jwk, "q")?).to_vec());
                        components.dp = Some(trim_leading_zeros(&jwk_field(jwk, "dp")?).to_vec());
                        components.dq = Some(trim_leading_zeros(&jwk_field(jwk, "dq")?).to_vec());
                        components.qi = Some(trim_leading_zeros(&jwk_field(jwk, "qi")?).to_vec());
                        rsa_private_key(&components)?;
                        asymmetric_key(
                            alg_s,
                            Some(hash),
                            None,
                            Some(modulus_bits(&components.n)),
                            Some(components.e.clone()),
                            Material::RsaPrivate(rsa_pkcs8_der(&components)?),
                            extractable,
                            usages,
                        )?
                    } else {
                        rsa_public_key(&components)?;
                        asymmetric_key(
                            alg_s,
                            Some(hash),
                            None,
                            Some(modulus_bits(&components.n)),
                            Some(components.e.clone()),
                            Material::RsaPublic(rsa_spki_der(&components)),
                            extractable,
                            usages,
                        )?
                    }
                }
                "OKP" => {
                    if alg != "Ed25519" && alg != "X25519" {
                        return Err(data_err(format!("OKP JWK cannot import as {alg}")));
                    }
                    if jwk.get("crv").and_then(Json::as_str) != Some(alg) {
                        return Err(data_err("JWK crv does not match the import algorithm"));
                    }
                    let x: [u8; 32] = jwk_field(jwk, "x")?
                        .as_slice()
                        .try_into()
                        .map_err(|_| data_err("JWK OKP x must be 32 bytes"))?;
                    if jwk.get("d").is_some() {
                        let d: [u8; 32] = jwk_field(jwk, "d")?
                            .as_slice()
                            .try_into()
                            .map_err(|_| data_err("JWK OKP d must be 32 bytes"))?;
                        let derived = if alg == "Ed25519" {
                            ed25519_dalek::SigningKey::from_bytes(&d)
                                .verifying_key()
                                .to_bytes()
                        } else {
                            *x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(d))
                                .as_bytes()
                        };
                        if derived != x {
                            return Err(data_err("JWK OKP private key does not match x"));
                        }
                        let material = if alg == "Ed25519" {
                            Material::EdPrivate(d)
                        } else {
                            Material::XPrivate(d)
                        };
                        asymmetric_key(
                            alg_s,
                            None,
                            None,
                            None,
                            None,
                            material,
                            extractable,
                            usages,
                        )?
                    } else {
                        if alg == "Ed25519" {
                            ed25519_dalek::VerifyingKey::from_bytes(&x)
                                .map_err(|_| data_err("invalid Ed25519 public key"))?;
                        }
                        let material = if alg == "Ed25519" {
                            Material::EdPublic(x)
                        } else {
                            Material::XPublic(x)
                        };
                        asymmetric_key(
                            alg_s,
                            None,
                            None,
                            None,
                            None,
                            material,
                            extractable,
                            usages,
                        )?
                    }
                }
                other => return Err(data_err(format!("unsupported JWK kty: {other}"))),
            };
            // A JWK alg member, when present, must agree.
            if let Some(claimed) = jwk.get("alg").and_then(Json::as_str)
                && jwk_alg(&key).as_deref() != Some(claimed)
            {
                return Err(data_err(format!(
                    "JWK alg '{claimed}' does not match the import algorithm"
                )));
            }
            key
        }
        other => return Err(not_supported(format!("unsupported key format: {other}"))),
    };
    Ok(key)
}

fn op_import_key(
    store: &KeyStore,
    next_id: &Cell<u64>,
    req: &Req,
    data: &[u8],
) -> CryptoResult<Outcome> {
    let key = import_key_material(
        req.str_field("format").unwrap_or(""),
        data,
        req.str_field("alg").unwrap_or(""),
        req.str_field("hash"),
        req.str_field("curve"),
        req.u64_field("length").map(|n| n as usize),
        req.bool_field("extractable"),
        req.usages(),
        req.json.get("jwk"),
    )?;
    Ok(store_key(store, next_id, key))
}

// ---- export -----------------------------------------------------

fn export_jwk(key: &StoredKey) -> CryptoResult<Json> {
    let mut jwk = json!({
        "key_ops": key.usages,
        "ext": key.extractable,
    });
    if let Some(alg) = jwk_alg(key) {
        jwk["alg"] = Json::String(alg);
    }
    match &key.material {
        Material::Secret(bytes) => {
            jwk["kty"] = json!("oct");
            jwk["k"] = json!(b64url_encode(bytes));
        }
        Material::EcPrivate(_) | Material::EcPublic(_) => {
            let curve = key.curve.unwrap_or("P-256");
            let field = curve_field_len(curve);
            let point = match &key.material {
                Material::EcPrivate(s) => ec_public_point(curve, s)?,
                Material::EcPublic(p) => p.clone(),
                _ => unreachable!(),
            };
            jwk["kty"] = json!("EC");
            jwk["crv"] = json!(curve);
            jwk["x"] = json!(b64url_encode(&point[1..1 + field]));
            jwk["y"] = json!(b64url_encode(&point[1 + field..]));
            if let Material::EcPrivate(scalar) = &key.material {
                jwk["d"] = json!(b64url_encode(scalar));
            }
        }
        Material::RsaPrivate(der) => {
            let c = parse_rsa_private_der(der)?;
            jwk["kty"] = json!("RSA");
            jwk["n"] = json!(b64url_encode(&c.n));
            jwk["e"] = json!(b64url_encode(&c.e));
            jwk["d"] = json!(b64url_encode(c.d.as_deref().unwrap_or_default()));
            jwk["p"] = json!(b64url_encode(c.p.as_deref().unwrap_or_default()));
            jwk["q"] = json!(b64url_encode(c.q.as_deref().unwrap_or_default()));
            jwk["dp"] = json!(b64url_encode(c.dp.as_deref().unwrap_or_default()));
            jwk["dq"] = json!(b64url_encode(c.dq.as_deref().unwrap_or_default()));
            jwk["qi"] = json!(b64url_encode(c.qi.as_deref().unwrap_or_default()));
        }
        Material::RsaPublic(der) => {
            let c = parse_rsa_public_der(der)?;
            jwk["kty"] = json!("RSA");
            jwk["n"] = json!(b64url_encode(&c.n));
            jwk["e"] = json!(b64url_encode(&c.e));
        }
        Material::EdPrivate(seed) => {
            let public = ed25519_dalek::SigningKey::from_bytes(seed)
                .verifying_key()
                .to_bytes();
            jwk["kty"] = json!("OKP");
            jwk["crv"] = json!("Ed25519");
            jwk["x"] = json!(b64url_encode(&public));
            jwk["d"] = json!(b64url_encode(seed));
        }
        Material::EdPublic(public) => {
            jwk["kty"] = json!("OKP");
            jwk["crv"] = json!("Ed25519");
            jwk["x"] = json!(b64url_encode(public));
        }
        Material::XPrivate(secret) => {
            let public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(*secret));
            jwk["kty"] = json!("OKP");
            jwk["crv"] = json!("X25519");
            jwk["x"] = json!(b64url_encode(public.as_bytes()));
            jwk["d"] = json!(b64url_encode(secret));
        }
        Material::XPublic(public) => {
            jwk["kty"] = json!("OKP");
            jwk["crv"] = json!("X25519");
            jwk["x"] = json!(b64url_encode(public));
        }
    }
    Ok(jwk)
}

/// Export one key in one format as bytes (jwk = UTF-8 JSON,
/// the wrapKey form). Shared by exportKey and wrapKey.
fn export_key_bytes(key: &StoredKey, format: &str) -> CryptoResult<Vec<u8>> {
    if !key.extractable {
        return Err(invalid_access("key is not extractable"));
    }
    if key.alg == "HKDF" || key.alg == "PBKDF2" {
        return Err(not_supported(format!(
            "{} key export is not supported",
            key.alg
        )));
    }
    match format {
        "raw" => match &key.material {
            Material::Secret(bytes) => Ok(bytes.clone()),
            Material::EcPublic(point) => Ok(point.clone()),
            Material::EdPublic(bytes) | Material::XPublic(bytes) => Ok(bytes.to_vec()),
            _ => Err(not_supported(format!(
                "unable to export {} {} key using raw format",
                key.alg,
                key.key_type()
            ))),
        },
        "spki" => match &key.material {
            Material::EcPublic(point) => Ok(spki_der(key.alg, key.curve, point)),
            Material::RsaPublic(der) => Ok(der.clone()),
            Material::EdPublic(bytes) | Material::XPublic(bytes) => {
                Ok(spki_der(key.alg, None, bytes))
            }
            Material::Secret(_) => Err(not_supported(format!(
                "spki is an asymmetric key format; {} keys export as raw/jwk",
                key.alg
            ))),
            _ => Err(invalid_access("key is not a public key")),
        },
        "pkcs8" => match &key.material {
            Material::EcPrivate(scalar) => {
                let curve = key.curve.unwrap_or("P-256");
                let point = ec_public_point(curve, scalar)?;
                let inner = der_seq(&[
                    der_uint(&[1]),
                    der_octet(scalar),
                    der_tlv(0xa1, &der_bit_string(&point)),
                ]);
                Ok(pkcs8_der(key.alg, key.curve, &inner))
            }
            Material::RsaPrivate(der) => Ok(der.clone()),
            Material::EdPrivate(seed) => Ok(pkcs8_der(key.alg, None, &der_octet(seed))),
            Material::XPrivate(secret) => Ok(pkcs8_der(key.alg, None, &der_octet(secret))),
            Material::Secret(_) => Err(not_supported(format!(
                "pkcs8 is an asymmetric key format; {} keys export as raw/jwk",
                key.alg
            ))),
            _ => Err(invalid_access("key is not a private key")),
        },
        "jwk" => Ok(export_jwk(key)?.to_string().into_bytes()),
        other => Err(not_supported(format!("unsupported key format: {other}"))),
    }
}

fn op_export_key(store: &KeyStore, req: &Req) -> CryptoResult<Outcome> {
    let borrowed = store.borrow();
    let key = get_key(&borrowed, req, "keyId")?;
    let format = req.str_field("format").unwrap_or("");
    if format == "jwk" {
        if !key.extractable {
            return Err(invalid_access("key is not extractable"));
        }
        if key.alg == "HKDF" || key.alg == "PBKDF2" {
            return Err(not_supported(format!(
                "{} key export is not supported",
                key.alg
            )));
        }
        return Ok(Outcome::Json(export_jwk(key)?));
    }
    Ok(Outcome::Bytes(export_key_bytes(key, format)?))
}

// ---- encrypt/decrypt, sign/verify -------------------------------

fn rsa_oaep_crypt(
    encrypt: bool,
    key: &StoredKey,
    label: &[u8],
    data: &[u8],
) -> CryptoResult<Vec<u8>> {
    let hash = key.hash.unwrap_or("SHA-256");
    macro_rules! run {
        ($digest:ty) => {{
            if encrypt {
                let Material::RsaPublic(der) = &key.material else {
                    return Err(invalid_access("RSA-OAEP encryption requires a public key"));
                };
                let components = parse_rsa_public_der(der)?;
                let public = rsa_public_key(&components)?;
                public
                    .encrypt(
                        &mut OsRng,
                        rsa::Oaep::<$digest>::new_with_label(label.to_vec()),
                        data,
                    )
                    .map_err(|e| op_err(format!("RSA-OAEP encryption failed: {e}")))
            } else {
                let Material::RsaPrivate(der) = &key.material else {
                    return Err(invalid_access("RSA-OAEP decryption requires a private key"));
                };
                let components = parse_rsa_private_der(der)?;
                let private = rsa_private_key(&components)?;
                private
                    .decrypt_blinded(
                        &mut OsRng,
                        rsa::Oaep::<$digest>::new_with_label(label.to_vec()),
                        data,
                    )
                    .map_err(|_| op_err("RSA-OAEP decryption failed"))
            }
        }};
    }
    match hash {
        "SHA-1" => run!(Sha1),
        "SHA-256" => run!(Sha256),
        "SHA-384" => run!(Sha384),
        _ => run!(Sha512),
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
    let key = get_key(&borrowed, req, "keyId")?;
    // AES-KW is registered for wrap/unwrap only, not for the
    // encrypt/decrypt operations (spec registry).
    if alg == "AES-KW" {
        return Err(not_supported(
            "AES-KW is not an encrypt/decrypt algorithm; use wrapKey/unwrapKey",
        ));
    }
    require_alg(key, alg)?;
    require_usage(key, if encrypt { "encrypt" } else { "decrypt" })?;
    let out = match alg {
        "AES-GCM" | "AES-CBC" | "AES-CTR" => {
            let secret = key
                .secret_bytes()
                .ok_or_else(|| invalid_access("not a secret key"))?;
            symmetric_crypt(encrypt, alg, secret, req, iv, data)?
        }
        "RSA-OAEP" => rsa_oaep_crypt(encrypt, key, &req.bytes_field("label"), data)?,
        other => {
            return Err(not_supported(format!(
                "unsupported encrypt/decrypt algorithm: {other}"
            )));
        }
    };
    Ok(Outcome::Bytes(out))
}

fn rsa_sign(alg: &str, key: &StoredKey, salt_length: usize, data: &[u8]) -> CryptoResult<Vec<u8>> {
    let Material::RsaPrivate(der) = &key.material else {
        return Err(invalid_access("RSA signing requires a private key"));
    };
    let components = parse_rsa_private_der(der)?;
    let private = rsa_private_key(&components)?;
    let hash = key.hash.unwrap_or("SHA-256");
    let hashed = digest_bytes(hash, data);
    if alg != "RSA-PSS" && hash == "SHA-1" {
        // sha1 crate has no AssociatedOid here; the DigestInfo
        // prefix for SHA-1 is fixed (RFC 8017 §9.2 note 1).
        let mut digest_info = vec![
            0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04,
            0x10,
        ];
        digest_info.extend_from_slice(&hashed);
        return private
            .sign_with_rng(
                &mut OsRng,
                rsa::Pkcs1v15Sign::new_unprefixed(),
                &digest_info,
            )
            .map_err(|e| op_err(format!("RSA signing failed: {e}")));
    }
    macro_rules! run {
        ($digest:ty) => {{
            if alg == "RSA-PSS" {
                private
                    .sign_with_rng(
                        &mut OsRng,
                        rsa::Pss::<$digest>::new_with_salt(salt_length),
                        &hashed,
                    )
                    .map_err(|e| op_err(format!("RSA signing failed: {e}")))
            } else {
                private
                    .sign_with_rng(&mut OsRng, rsa::Pkcs1v15Sign::new::<$digest>(), &hashed)
                    .map_err(|e| op_err(format!("RSA signing failed: {e}")))
            }
        }};
    }
    // SHA-1 reaches here only for RSA-PSS (RSASSA handled
    // above); instantiate it without the PKCS1 branch.
    if hash == "SHA-1" {
        return private
            .sign_with_rng(
                &mut OsRng,
                rsa::Pss::<Sha1>::new_with_salt(salt_length),
                &hashed,
            )
            .map_err(|e| op_err(format!("RSA signing failed: {e}")));
    }
    match hash {
        "SHA-256" => run!(Sha256),
        "SHA-384" => run!(Sha384),
        _ => run!(Sha512),
    }
}

fn rsa_verify(
    alg: &str,
    key: &StoredKey,
    salt_length: usize,
    signature: &[u8],
    data: &[u8],
) -> CryptoResult<bool> {
    let Material::RsaPublic(der) = &key.material else {
        return Err(invalid_access("RSA verification requires a public key"));
    };
    let components = parse_rsa_public_der(der)?;
    let public = rsa_public_key(&components)?;
    let hash = key.hash.unwrap_or("SHA-256");
    let hashed = digest_bytes(hash, data);
    if alg != "RSA-PSS" && hash == "SHA-1" {
        let mut digest_info = vec![
            0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04,
            0x10,
        ];
        digest_info.extend_from_slice(&hashed);
        return Ok(public
            .verify(rsa::Pkcs1v15Sign::new_unprefixed(), &digest_info, signature)
            .is_ok());
    }
    macro_rules! run {
        ($digest:ty) => {{
            if alg == "RSA-PSS" {
                public
                    .verify(
                        rsa::Pss::<$digest>::new_with_salt(salt_length),
                        &hashed,
                        signature,
                    )
                    .is_ok()
            } else {
                public
                    .verify(rsa::Pkcs1v15Sign::new::<$digest>(), &hashed, signature)
                    .is_ok()
            }
        }};
    }
    if hash == "SHA-1" {
        return Ok(public
            .verify(
                rsa::Pss::<Sha1>::new_with_salt(salt_length),
                &hashed,
                signature,
            )
            .is_ok());
    }
    Ok(match hash {
        "SHA-256" => run!(Sha256),
        "SHA-384" => run!(Sha384),
        _ => run!(Sha512),
    })
}

fn op_sign_verify(
    store: &KeyStore,
    req: &Req,
    signature: &[u8],
    data: &[u8],
    sign: bool,
) -> CryptoResult<Outcome> {
    let alg = req.str_field("alg").unwrap_or("");
    let borrowed = store.borrow();
    let key = get_key(&borrowed, req, "keyId")?;
    require_alg(key, alg)?;
    require_usage(key, if sign { "sign" } else { "verify" })?;
    match alg {
        "HMAC" => {
            let secret = key
                .secret_bytes()
                .ok_or_else(|| invalid_access("not a secret key"))?;
            let hash = key.hash.unwrap_or("SHA-256");
            if sign {
                Ok(Outcome::Bytes(hmac_sign(hash, secret, data)?))
            } else {
                Ok(Outcome::Bool(hmac_verify(hash, secret, signature, data)?))
            }
        }
        "ECDSA" => {
            let hash = req_hash(req, "hash")?;
            let prehash = digest_bytes(hash, data);
            let curve = key.curve.unwrap_or("P-256");
            if sign {
                let Material::EcPrivate(scalar) = &key.material else {
                    return Err(invalid_access("ECDSA signing requires a private key"));
                };
                Ok(Outcome::Bytes(ec_sign(curve, scalar, &prehash)?))
            } else {
                let Material::EcPublic(point) = &key.material else {
                    return Err(invalid_access("ECDSA verification requires a public key"));
                };
                Ok(Outcome::Bool(ec_verify(curve, point, &prehash, signature)))
            }
        }
        "RSA-PSS" | "RSASSA-PKCS1-v1_5" => {
            let salt_length = req.u64_field("saltLength").unwrap_or(0) as usize;
            if sign {
                Ok(Outcome::Bytes(rsa_sign(alg, key, salt_length, data)?))
            } else {
                Ok(Outcome::Bool(rsa_verify(
                    alg,
                    key,
                    salt_length,
                    signature,
                    data,
                )?))
            }
        }
        "Ed25519" => {
            use ed25519_dalek::{Signer, Verifier};
            if sign {
                let Material::EdPrivate(seed) = &key.material else {
                    return Err(invalid_access("Ed25519 signing requires a private key"));
                };
                let signing = ed25519_dalek::SigningKey::from_bytes(seed);
                Ok(Outcome::Bytes(signing.sign(data).to_bytes().to_vec()))
            } else {
                let Material::EdPublic(public) = &key.material else {
                    return Err(invalid_access("Ed25519 verification requires a public key"));
                };
                let Ok(verifying) = ed25519_dalek::VerifyingKey::from_bytes(public) else {
                    return Ok(Outcome::Bool(false));
                };
                let Ok(sig) = ed25519_dalek::Signature::from_slice(signature) else {
                    return Ok(Outcome::Bool(false));
                };
                Ok(Outcome::Bool(verifying.verify(data, &sig).is_ok()))
            }
        }
        other => Err(not_supported(format!(
            "unsupported sign/verify algorithm: {other}"
        ))),
    }
}

// ---- derive ------------------------------------------------------

/// HKDF/PBKDF2/ECDH/X25519 derivation shared by deriveBits
/// and deriveKey. `length_bits` is None for the full
/// ECDH/X25519 output.
fn derive_bytes(store: &KeyStore, req: &Req, length_bits: Option<usize>) -> CryptoResult<Vec<u8>> {
    let alg = req.str_field("alg").unwrap_or("");
    let usage = req.str_field("requiredUsage").unwrap_or("deriveBits");
    let (base, public) = {
        let borrowed = store.borrow();
        let base = clone_key(get_key(&borrowed, req, "keyId")?);
        let public = if req.has_field("publicKeyId") {
            Some(clone_key(get_key(&borrowed, req, "publicKeyId")?))
        } else {
            None
        };
        (base, public)
    };
    require_alg(&base, alg)?;
    require_usage(&base, usage)?;
    match alg {
        "HKDF" | "PBKDF2" => {
            let Some(length_bits) = length_bits else {
                return Err(op_err(format!("{alg} deriveBits requires a length")));
            };
            if length_bits == 0 || !length_bits.is_multiple_of(8) {
                return Err(op_err("derived length must be a positive multiple of 8"));
            }
            let material = base
                .secret_bytes()
                .ok_or_else(|| invalid_access("not a secret key"))?;
            let hash = req_hash(req, "hash")?;
            let salt = req.bytes_field("salt");
            let mut out = vec![0u8; length_bits / 8];
            if alg == "HKDF" {
                let info = req.bytes_field("info");
                macro_rules! run {
                    ($digest:ty) => {
                        hkdf::Hkdf::<$digest>::new(Some(&salt), material)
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
            } else {
                let iterations = req.u64_field("iterations").unwrap_or(0);
                if iterations == 0 || iterations > u64::from(u32::MAX) {
                    return Err(op_err("PBKDF2 iterations must be a positive integer"));
                }
                let rounds = iterations as u32;
                macro_rules! run {
                    ($digest:ty) => {
                        pbkdf2::pbkdf2_hmac::<$digest>(material, &salt, rounds, &mut out)
                    };
                }
                match hash {
                    "SHA-1" => run!(Sha1),
                    "SHA-256" => run!(Sha256),
                    "SHA-384" => run!(Sha384),
                    _ => run!(Sha512),
                }
            }
            Ok(out)
        }
        "ECDH" | "X25519" => {
            let public = public.ok_or_else(|| op_err(format!("{alg} requires a public key")))?;
            if public.alg != alg || public.key_type() != "public" {
                return Err(invalid_access(format!(
                    "{alg} public key algorithm mismatch"
                )));
            }
            let shared = if alg == "ECDH" {
                if public.curve != base.curve {
                    return Err(invalid_access(
                        "ECDH public key curve does not match the private key",
                    ));
                }
                let (Material::EcPrivate(scalar), Material::EcPublic(point)) =
                    (&base.material, &public.material)
                else {
                    return Err(invalid_access(
                        "ECDH requires a private base key and a public key",
                    ));
                };
                ec_derive(base.curve.unwrap_or("P-256"), scalar, point)?
            } else {
                let (Material::XPrivate(secret), Material::XPublic(point)) =
                    (&base.material, &public.material)
                else {
                    return Err(invalid_access(
                        "X25519 requires a private base key and a public key",
                    ));
                };
                let shared = x25519_dalek::StaticSecret::from(*secret)
                    .diffie_hellman(&x25519_dalek::PublicKey::from(*point));
                if !shared.was_contributory() {
                    return Err(op_err(
                        "X25519 shared secret is all zero (low-order public key)",
                    ));
                }
                shared.as_bytes().to_vec()
            };
            match length_bits {
                None => Ok(shared),
                Some(bits) => {
                    if !bits.is_multiple_of(8) {
                        return Err(op_err("derived length must be a multiple of 8"));
                    }
                    if bits > shared.len() * 8 {
                        return Err(op_err("derived length exceeds the shared secret size"));
                    }
                    Ok(shared[..bits / 8].to_vec())
                }
            }
        }
        other => Err(not_supported(format!(
            "unsupported derive algorithm: {other}"
        ))),
    }
}

fn op_derive_bits(store: &KeyStore, req: &Req) -> CryptoResult<Outcome> {
    let length = req.u64_field("length").map(|n| n as usize);
    Ok(Outcome::Bytes(derive_bytes(store, req, length)?))
}

fn op_derive_key(store: &KeyStore, next_id: &Cell<u64>, req: &Req) -> CryptoResult<Outcome> {
    let target_alg = req.str_field("targetAlg").unwrap_or("");
    let target_hash = req.str_field("targetHash");
    let bits = match target_alg {
        "AES-GCM" | "AES-CBC" | "AES-CTR" | "AES-KW" => {
            let bits = req
                .u64_field("targetLength")
                .ok_or_else(|| op_err("deriveKey to AES requires a length"))?
                as usize;
            check_aes_length(bits)?;
            bits
        }
        "HMAC" => {
            let hash = canonical_hash(target_hash.unwrap_or(""))
                .ok_or_else(|| not_supported("unsupported HMAC hash"))?;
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
    let material = derive_bytes(store, req, Some(bits))?;
    let key = secret_from_material(
        target_alg,
        target_hash,
        material,
        req.bool_field("extractable"),
        req.usages(),
        None,
    )?;
    Ok(store_key(store, next_id, key))
}

// ---- wrap/unwrap --------------------------------------------------

fn wrap_crypt(
    encrypt: bool,
    alg: &str,
    wrapping: &StoredKey,
    req: &Req,
    iv: &[u8],
    data: &[u8],
) -> CryptoResult<Vec<u8>> {
    require_alg(wrapping, alg)?;
    require_usage(wrapping, if encrypt { "wrapKey" } else { "unwrapKey" })?;
    match alg {
        "AES-GCM" | "AES-CBC" | "AES-CTR" | "AES-KW" => {
            let secret = wrapping
                .secret_bytes()
                .ok_or_else(|| invalid_access("not a secret key"))?;
            symmetric_crypt(encrypt, alg, secret, req, iv, data)
        }
        "RSA-OAEP" => rsa_oaep_crypt(encrypt, wrapping, &req.bytes_field("label"), data),
        other => Err(not_supported(format!(
            "unsupported wrap/unwrap algorithm: {other}"
        ))),
    }
}

fn op_wrap_key(store: &KeyStore, req: &Req, iv: &[u8]) -> CryptoResult<Outcome> {
    let (key, wrapping) = {
        let borrowed = store.borrow();
        (
            clone_key(get_key(&borrowed, req, "keyId")?),
            clone_key(get_key(&borrowed, req, "keyId2")?),
        )
    };
    let format = req.str_field("format").unwrap_or("");
    let exported = export_key_bytes(&key, format)?;
    let alg = req.str_field("alg").unwrap_or("");
    Ok(Outcome::Bytes(wrap_crypt(
        true, alg, &wrapping, req, iv, &exported,
    )?))
}

fn op_unwrap_key(
    store: &KeyStore,
    next_id: &Cell<u64>,
    req: &Req,
    wrapped: &[u8],
    iv: &[u8],
) -> CryptoResult<Outcome> {
    let wrapping = {
        let borrowed = store.borrow();
        clone_key(get_key(&borrowed, req, "keyId2")?)
    };
    let alg = req.str_field("alg").unwrap_or("");
    let exported = wrap_crypt(false, alg, &wrapping, req, iv, wrapped)?;
    let format = req.str_field("format").unwrap_or("");
    let jwk = if format == "jwk" {
        Some(
            serde_json::from_slice::<Json>(&exported)
                .map_err(|_| data_err("unwrapped JWK is not valid JSON"))?,
        )
    } else {
        None
    };
    let key = import_key_material(
        format,
        &exported,
        req.str_field("targetAlg").unwrap_or(""),
        req.str_field("targetHash"),
        req.str_field("targetCurve"),
        req.u64_field("targetLength").map(|n| n as usize),
        req.bool_field("extractable"),
        req.usages(),
        jwk.as_ref(),
    )?;
    Ok(store_key(store, next_id, key))
}

/// Dispatch one family request. `data`/`data2` are the large
/// byte arguments (plaintext/ciphertext/signature/key data,
/// iv/counter); small byte params (salt/info/aad/label)
/// ride in the JSON.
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
        "wrapKey" => op_wrap_key(store, &req, data2),
        "unwrapKey" => op_unwrap_key(store, next_id, &req, data, data2),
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
