#!/usr/bin/env bash
# Build the Pluto Archiver extension (Record 172, M10 Rec 12)
# and install it as the signed test fixture the pluto-ext host
# tests load. Same shape as scripts/build-sample-ext.sh: the
# archiver is a standalone crate building for wasm32-wasip2,
# signed with the fixed DEMO key (test key only, labelled in
# the fixture's KEY.md). Only extension.wasm.b64 is committed
# (snapshot route is text-only).
set -euo pipefail
cd "$(dirname "$0")/.."

DEMO_SEED=0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20
FIXTURE=crates/pluto-ext/tests/fixtures/archiver

export PATH="$HOME/.cargo/bin:$PATH"

cargo build --release --target wasm32-wasip2 \
    --manifest-path pluto-extensions/pluto-archiver/Cargo.toml
cargo build -p pluto-ext --bin pluto-ext

mkdir -p "$FIXTURE"
cp pluto-extensions/pluto-archiver/target/wasm32-wasip2/release/pluto_archiver.wasm \
    "$FIXTURE/extension.wasm"

cat > "$FIXTURE/manifest.toml" <<'MANIFEST'
[extension]
name = "Pluto Archiver"
version = "0.2.0"
id = "pluto-archiver"
permissions = ["ui", "archive"]
entry = "extension.wasm"

[signature]
public-key = ""
signature = ""
MANIFEST

./target/debug/pluto-ext sign "$FIXTURE" "$DEMO_SEED"
./target/debug/pluto-ext verify "$FIXTURE"

base64 -w 76 "$FIXTURE/extension.wasm" > "$FIXTURE/extension.wasm.b64"

echo "fixture ready: $FIXTURE"
