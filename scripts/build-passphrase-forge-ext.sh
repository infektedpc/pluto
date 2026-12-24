#!/usr/bin/env bash
# Build the Passphrase Forge extension (first-party guest,
# `ui` permission only) and install it as the signed bundled
# copy under extensions/passphrase-forge/.
#
# Same shape as scripts/build-ua-switcher-ext.sh, minus the
# test fixture: the guest is a standalone crate (its own
# workspace) building for wasm32-wasip2, wit-bindgen 0.36
# emits a component directly, and the bundled copy is signed
# with the fixed DEMO key (seed below; test/first-party key
# only, labelled in KEY.md — the host verifies signatures, it
# does not trust the key because it is in the tree). Only
# extension.wasm.b64 is committed (the snapshot push route is
# text-only and refuses binaries); the .wasm beside it is a
# local build artifact.
#
# The CLI proof run's popup output is piped through a redactor:
# generated secrets are replaced by their length before
# anything is printed, so a secret never lands in a terminal
# log from this script.
set -euo pipefail
cd "$(dirname "$0")/.."

# Demo signing seed — 32 bytes, hex. Test key only.
DEMO_SEED=0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20
BUNDLED=extensions/passphrase-forge

export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release --target wasm32-wasip2 \
    --manifest-path crates/pluto-ext-passphrase-forge/Cargo.toml
cargo build -p pluto-ext --bin pluto-ext
PLUTO_EXT="${CARGO_TARGET_DIR:-target}/debug/pluto-ext"

mkdir -p "$BUNDLED"
cp crates/pluto-ext-passphrase-forge/target/wasm32-wasip2/release/pluto_ext_passphrase_forge.wasm \
    "$BUNDLED/extension.wasm"

cat > "$BUNDLED/manifest.toml" <<'EOF'
[extension]
name = "Passphrase Forge"
version = "0.1.0"
id = "passphrase-forge"
permissions = ["ui"]
entry = "extension.wasm"

[signature]
public-key = ""
signature = ""
EOF

cat > "$BUNDLED/KEY.md" <<'EOF'
// Demo / first-party signing key for the Passphrase Forge bundle.
//
// The seed is `0102…20` (see scripts/build-passphrase-forge-ext.sh).
// This is a TEST key, committed on purpose: the host verifies
// signatures — it does not trust this key because it is in the
// tree. Never sign a real third-party extension with this key.
EOF

"$PLUTO_EXT" sign "$BUNDLED" "$DEMO_SEED"
"$PLUTO_EXT" verify "$BUNDLED"

# Drive the popup end to end through the CLI: on-load
# generation, Generate click, mode switch to password, length
# slider, back to words, word-count slider, separator switch,
# digit + capitalise toggles. Popup text is redacted (secret
# replaced by its length) before printing.
"$PLUTO_EXT" run "$BUNDLED" \
    "generate:click:" \
    "mode-password:click:" \
    "pw-length:change:28" \
    "mode-words:click:" \
    "word-count:change:7" \
    "sep-dot:click:" \
    "append-digit:change:true" \
    "capitalise:change:true" \
  | python3 -c '
import re, sys

SECRET = re.compile(
    r"^(?:[a-z]+(?:[-. ][a-z]+){2,}|[A-Z][a-z]+(?:[-. ][A-Z][a-z]+){2,})\d?$"
    r"|^\S{12,}$"
)

def redact(match):
    body = match.group(1)
    if SECRET.match(body):
        return "text(\"<secret redacted, %d chars>\")" % len(body)
    return match.group(0)

for line in sys.stdin:
    sys.stdout.write(re.sub(r"text\(\"((?:[^\"\\\\]|\\\\.)*)\"\)", redact, line))
'

# Base64 form (76-column wrap, matching the committed format
# of the other bundled extensions).
base64 -w 76 "$BUNDLED/extension.wasm" > "$BUNDLED/extension.wasm.b64"

cat > "$BUNDLED/README.md" <<'EOF'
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
EOF

echo "bundled copy ready: $BUNDLED"
