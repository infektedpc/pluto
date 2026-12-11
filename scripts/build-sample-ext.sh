#!/usr/bin/env bash
# Build the Tab Counter sample extension and install it as the
# signed test fixture the pluto-ext host tests load
# (Record 148, M10 Rec 11).
#
# The sample is a standalone crate (its own workspace, like the
# archiver): it builds for wasm32-wasip2, and wit-bindgen 0.36
# emits a component directly — no separate componentize step.
# The fixture is signed with a fixed DEMO key (seed below);
# it is a test key, labelled as such in the fixture's KEY.md,
# and the host verifies signatures — it does not trust the key
# because it is in the tree.
set -euo pipefail
cd "$(dirname "$0")/.."

# Demo signing seed — 32 bytes, hex. Test key only.
DEMO_SEED=0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20
FIXTURE=crates/pluto-ext/tests/fixtures/tab-counter

export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release --target wasm32-wasip2 -p pluto-ext-sample --manifest-path crates/pluto-ext-sample/Cargo.toml
cargo build -p pluto-ext --bin pluto-ext

mkdir -p "$FIXTURE"
cp crates/pluto-ext-sample/target/wasm32-wasip2/release/pluto_ext_sample.wasm \
    "$FIXTURE/extension.wasm"

cat > "$FIXTURE/manifest.toml" <<'EOF'
[extension]
name = "Tab Counter"
version = "0.1.0"
id = "tab-counter"
permissions = ["tabs", "ui"]
entry = "extension.wasm"

[signature]
public-key = ""
signature = ""
EOF

./target/debug/pluto-ext sign "$FIXTURE" "$DEMO_SEED"
./target/debug/pluto-ext verify "$FIXTURE"
./target/debug/pluto-ext run "$FIXTURE" "inc:click:" "inc:click:" "reset:click:"

# Record 152: emit the base64 form the tests actually load.
# The snapshot push route is text-only and refuses binaries,
# so only extension.wasm.b64 is committed; without this step
# the .b64 went stale on every rebuild (and the browser
# round-trip test passed locally on the leftover binary
# while failing on CI, runs #118–#120). 76-column wrap,
# matching the committed format.
base64 -w 76 "$FIXTURE/extension.wasm" > "$FIXTURE/extension.wasm.b64"

echo "fixture ready: $FIXTURE"
