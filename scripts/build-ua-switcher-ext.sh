#!/usr/bin/env bash
# Build the User Agent Switcher extension (first-party guest,
# `identity` permission) and install it as the signed test
# fixture the pluto-ext host tests load, plus the bundled copy
# under extensions/ua-switcher/ the shell embeds.
#
# Same shape as scripts/build-sample-ext.sh: the guest is a
# standalone crate (its own workspace) building for
# wasm32-wasip2, wit-bindgen 0.36 emits a component directly,
# and the fixture is signed with the fixed DEMO key (seed
# below; test/first-party key only, labelled in KEY.md — the
# host verifies signatures, it does not trust the key because
# it is in the tree). Only extension.wasm.b64 is committed
# (the snapshot push route is text-only and refuses binaries);
# the .wasm beside it is a local build artifact.
set -euo pipefail
cd "$(dirname "$0")/.."

# Demo signing seed — 32 bytes, hex. Test key only.
DEMO_SEED=0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20
FIXTURE=crates/pluto-ext/tests/fixtures/ua-switcher
BUNDLED=extensions/ua-switcher

export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release --target wasm32-wasip2 \
    --manifest-path crates/pluto-ext-ua-switcher/Cargo.toml
cargo build -p pluto-ext --bin pluto-ext
PLUTO_EXT="${CARGO_TARGET_DIR:-target}/debug/pluto-ext"

mkdir -p "$FIXTURE" "$BUNDLED"
cp crates/pluto-ext-ua-switcher/target/wasm32-wasip2/release/pluto_ext_ua_switcher.wasm \
    "$FIXTURE/extension.wasm"

cat > "$FIXTURE/manifest.toml" <<'EOF'
[extension]
name = "User Agent Switcher"
version = "0.1.0"
id = "ua-switcher"
permissions = ["ui", "identity"]
entry = "extension.wasm"

[signature]
public-key = ""
signature = ""
EOF

cat > "$FIXTURE/KEY.md" <<'EOF'
// Demo / first-party signing key for the User Agent Switcher fixture.
//
// The seed is `0102…20` (see scripts/build-ua-switcher-ext.sh). This
// is a TEST key, committed on purpose: the fixture exists so the
// host's tests can load a signed extension, and the host verifies
// signatures — it does not trust this key because it is in the
// tree. Never sign a real third-party extension with this key.
EOF

"$PLUTO_EXT" sign "$FIXTURE" "$DEMO_SEED"
"$PLUTO_EXT" verify "$FIXTURE"

# Drive the popup end to end through the CLI's fake in-memory
# identity provider: switch profile, flip both toggles, open
# preferences, collapse/expand Desktop.
"$PLUTO_EXT" run "$FIXTURE" \
    "ua:windows-chrome:click:" \
    "random:change:true" \
    "override:change:true" \
    "preferences:click:" \
    "toggle-desktop:click:" \
    "toggle-desktop:click:" \
    "ua:pluto:click:"

# Base64 form the tests actually load (76-column wrap, matching
# the committed format of the other fixtures).
base64 -w 76 "$FIXTURE/extension.wasm" > "$FIXTURE/extension.wasm.b64"

# Bundled copy the shell embeds: same signed manifest + wasm.
cp "$FIXTURE/manifest.toml" "$BUNDLED/manifest.toml"
cp "$FIXTURE/extension.wasm.b64" "$BUNDLED/extension.wasm.b64"
cat > "$BUNDLED/README.md" <<'EOF'
# User Agent Switcher (bundled)

First-party Pluto extension: the User-Agent switcher popup
(Preferences…, Override for Domain, Enable Random Mode,
Default / Desktop / Mobile profile radios). It is a signed
Wasm component speaking the `identity` interface in
`crates/pluto-ext/wit/browser.wit`; the host owns the profile
catalog and the wire User-Agent.

- Guest source: `crates/pluto-ext-ua-switcher/`
- Rebuild + re-sign: `scripts/build-ua-switcher-ext.sh`
- `manifest.toml` is signed with the demo/first-party key
  (see `crates/pluto-ext/tests/fixtures/ua-switcher/KEY.md`);
  the host verifies the signature at load.
- `extension.wasm.b64` is the component, base64-encoded
  (the snapshot push route is text-only). Decode it to
  `extension.wasm` beside the manifest to load the directory
  as-is, or embed the bytes and decode at startup.
EOF

echo "fixture ready: $FIXTURE"
echo "bundled copy ready: $BUNDLED"
