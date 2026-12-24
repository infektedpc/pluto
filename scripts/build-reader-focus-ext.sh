#!/usr/bin/env bash
# Build the Reader Focus extension (first-party guest) and install it
# as the signed test fixture the pluto-ext host tests load, plus the
# bundled copy under extensions/reader-focus/.
#
# Same shape as scripts/build-ua-switcher-ext.sh: standalone crate
# building for wasm32-wasip2, wit-bindgen 0.36 emits a component
# directly, fixture signed with the fixed DEMO key (test/first-party
# key only, labelled in KEY.md). Only extension.wasm.b64 is committed
# (snapshot push route is text-only); the .wasm beside it is local.
set -euo pipefail
cd "$(dirname "$0")/.."

DEMO_SEED=0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20
FIXTURE=crates/pluto-ext/tests/fixtures/reader-focus
BUNDLED=extensions/reader-focus

export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release --target wasm32-wasip2 \
    --manifest-path crates/pluto-ext-reader-focus/Cargo.toml
cargo build -p pluto-ext --bin pluto-ext
PLUTO_EXT="${CARGO_TARGET_DIR:-target}/debug/pluto-ext"

mkdir -p "$FIXTURE" "$BUNDLED"
cp crates/pluto-ext-reader-focus/target/wasm32-wasip2/release/pluto_ext_reader_focus.wasm \
    "$FIXTURE/extension.wasm"

cat > "$FIXTURE/manifest.toml" <<'EOF'
[extension]
name = "Reader Focus"
version = "0.1.0"
id = "reader-focus"
permissions = ["tabs", "ui", "archive"]
entry = "extension.wasm"

[signature]
public-key = ""
signature = ""
EOF

cat > "$FIXTURE/KEY.md" <<'EOF'
// Demo / first-party signing key for the Reader Focus fixture.
//
// The seed is `0102…20` (see scripts/build-reader-focus-ext.sh). This
// is a TEST key, committed on purpose: the fixture exists so the
// host's tests can load a signed extension, and the host verifies
// signatures — it does not trust this key because it is in the
// tree. Never sign a real third-party extension with this key.
EOF

"$PLUTO_EXT" sign "$FIXTURE" "$DEMO_SEED"
"$PLUTO_EXT" verify "$FIXTURE"

# Drive the popup end to end through the CLI's fake providers.
"$PLUTO_EXT" run "$FIXTURE" "capture:click:" "next:click:" "prev:click:" "text-size:change:18" "headings-only:change:true" "headings-only:change:false"

base64 -w 76 "$FIXTURE/extension.wasm" > "$FIXTURE/extension.wasm.b64"

cp "$FIXTURE/manifest.toml" "$BUNDLED/manifest.toml"
cp "$FIXTURE/extension.wasm.b64" "$BUNDLED/extension.wasm.b64"
cat > "$BUNDLED/README.md" <<'EOF'
# Reader Focus (bundled)

First-party Pluto extension: a distraction-free reading view of the active tab. It uses the `archive` interface capture (live post-JS DOM) and extracts headings/paragraphs in the guest — no page injection, no network.

- Guest source: `crates/pluto-ext-reader-focus/`
- Rebuild + re-sign: `scripts/build-reader-focus-ext.sh`
- `manifest.toml` is signed with the demo/first-party key
  (see `crates/pluto-ext/tests/fixtures/reader-focus/KEY.md`);
  the host verifies the signature at load.
- `extension.wasm.b64` is the component, base64-encoded
  (the snapshot push route is text-only). Decode it to
  `extension.wasm` beside the manifest to load the directory
  as-is, or embed the bytes and decode at startup.
- Not yet wired into the shell toolbar: loading it there is
  a shell change (same shape as the UA Switcher wiring),
  scoped separately.
EOF

echo "fixture ready: $FIXTURE"
echo "bundled copy ready: $BUNDLED"
