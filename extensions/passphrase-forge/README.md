# Passphrase Forge (bundled)

First-party Pluto extension: generates strong passphrases
(3–8 words from an embedded 320-word list, hyphen/space/dot
separators, optional capitalisation and appended digit) and
passwords (12–32 chars, optional symbols/digits/uppercase)
entirely in-guest. Randomness comes from `getrandom`
(OS / WASI `wasi:random/random`); sampling is unbiased
(rejection sampling, no modulo bias) and there is no seeded
PRNG fallback — if randomness fails, the popup shows an
error instead of a guessable secret. Permission: `ui` only.

The popup shows the secret, its entropy in bits, and a plain
warning: there is no clipboard API in the extension contract,
so type the secret where needed or store it in a password
manager. Generating a new one replaces it. Secrets are never
logged.

- Guest source: `crates/pluto-ext-passphrase-forge/`
  (pure logic + unit tests in `src/forge.rs`)
- Rebuild + re-sign: `scripts/build-passphrase-forge-ext.sh`
- `manifest.toml` is signed with the demo/first-party key
  (see `KEY.md`); the host verifies the signature at load.
- `extension.wasm.b64` is the component, base64-encoded
  (the snapshot push route is text-only). Decode it to
  `extension.wasm` beside the manifest to load the directory
  as-is, or embed the bytes and decode at startup.
- Load it with `ext load <abs path to this directory>`, then
  open it with `ext popup passphrase-forge`.
