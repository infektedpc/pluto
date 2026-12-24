#!/usr/bin/env bash
# Build the Contrast Lab extension (first-party guest, `ui`
# permission only — the least-privilege shape) and install it
# as the signed bundled copy under extensions/contrast-lab/.
#
# Same shape as scripts/build-ua-switcher-ext.sh minus the test
# fixture: the guest is a standalone crate (its own workspace)
# building for wasm32-wasip2, wit-bindgen 0.36 emits a
# component directly, and the bundle is signed with the fixed
# DEMO key (seed below; test/first-party key only, labelled in
# KEY.md — the host verifies signatures, it does not trust the
# key because it is in the tree). Only extension.wasm.b64 is
# committed (the snapshot push route is text-only and refuses
# binaries); the .wasm beside it is a local build artifact.
set -euo pipefail
cd "$(dirname "$0")/.."

# Demo signing seed — 32 bytes, hex. Test key only.
DEMO_SEED=0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20
BUNDLED=extensions/contrast-lab

export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release --target wasm32-wasip2 \
    --manifest-path crates/pluto-ext-contrast-lab/Cargo.toml
cargo build -p pluto-ext --bin pluto-ext
PLUTO_EXT="${CARGO_TARGET_DIR:-target}/debug/pluto-ext"

mkdir -p "$BUNDLED"
cp crates/pluto-ext-contrast-lab/target/wasm32-wasip2/release/pluto_ext_contrast_lab.wasm \
    "$BUNDLED/extension.wasm"

cat > "$BUNDLED/manifest.toml" <<'EOF'
[extension]
name = "Contrast Lab"
version = "0.1.0"
id = "contrast-lab"
permissions = ["ui"]
entry = "extension.wasm"

[signature]
public-key = ""
signature = ""
EOF

cat > "$BUNDLED/KEY.md" <<'EOF'
# Demo / first-party signing key for Contrast Lab.

The seed is `0102…20` (see scripts/build-contrast-lab-ext.sh).
This is a TEST key, committed on purpose: the bundle exists so
the host can load a signed first-party extension, and the host
verifies signatures — it does not trust this key because it is
in the tree. Never sign a real third-party extension with it.
EOF

cat > "$BUNDLED/README.md" <<'EOF'
# Contrast Lab (bundled)

First-party Pluto extension: a WCAG 2.x contrast checker in
the popup. Six RGB sliders (foreground + background), a swap
button, and Bright & Cool palette preset pairs. It shows both
hex colours, the contrast ratio, AA/AAA verdicts for normal
and large text, and both relative luminances.

Least privilege by design: manifest permission is `ui` only.
The guest calls no host interface except popup rendering — no
tabs, no archive, no identity.

- Guest source: `crates/pluto-ext-contrast-lab/`
  (pure math + unit tests in `src/contrast.rs`)
- Rebuild + re-sign: `scripts/build-contrast-lab-ext.sh`
- `manifest.toml` is signed with the demo/first-party key
  (see `KEY.md`); the host verifies the signature at load.
- `extension.wasm.b64` is the component, base64-encoded
  (the snapshot push route is text-only). Decode it to
  `extension.wasm` beside the manifest to load the directory
  as-is, or embed the bytes and decode at startup.

## Limit: no colour swatches

The popup cannot show the actual colours. The host widget set
(column/row/text/button/slider/toggle) has no colour or
swatch widget, so colours are shown as hex text only — preset
buttons carry both hexes in their labels for the same reason.
EOF

"$PLUTO_EXT" sign "$BUNDLED" "$DEMO_SEED"
"$PLUTO_EXT" verify "$BUNDLED"

# Drive the popup end to end through the CLI: a preset, a swap,
# then a slider change — the printed ratio must move each time.
"$PLUTO_EXT" run "$BUNDLED" \
    "preset-2:click:" \
    "swap:click:" \
    "bg-r:change:200"

# Base64 form (76-column wrap, matching the committed format
# of the other bundled extensions).
base64 -w 76 "$BUNDLED/extension.wasm" > "$BUNDLED/extension.wasm.b64"

echo "bundled copy ready: $BUNDLED"
