#!/usr/bin/env bash
# Pluto gate (record 117): the full workspace test suite, run the way
# that actually exercises the GPU code.
#
# Background: the record-113 clip uniform (`array<vec2<f32>, 32>` in a
# uniform, rejected by Naga) shipped to GitHub and broke all painting
# on-box, because the sandbox/CI pixel tests never exercised pipeline
# creation — the sandbox has no wgpu adapter, so the pixel tests
# skipped silently and `cargo test` swallowed the SKIP message. This
# script makes the gate real:
#
#   1. It points the Vulkan loader at a software ICD when one is
#      available in this environment (SwiftShader in the sandbox,
#      lavapipe on a Mesa machine) so the pixel tests render for real
#      instead of skipping. An already-set VK_ICD_FILENAMES is left
#      alone, and on a machine with a real GPU nothing is set at all
#      — the real driver is found through the default ICD paths.
#   2. It exports PLUTO_REQUIRE_GPU=1, so a missing adapter is a hard
#      failure in `test_device` (pluto-paint) instead of a silent
#      skip. A gate that cannot see a GPU must go red, not green.
#
# Usage: scripts/run-gate.sh [extra args passed to `cargo test`]
# e.g.   scripts/run-gate.sh -p pluto-paint --lib
set -euo pipefail
cd "$(dirname "$0")/.."

command -v cargo >/dev/null 2>&1 || export PATH="$HOME/.cargo/bin:$PATH"

if [ -z "${VK_ICD_FILENAMES:-}" ]; then
    if [ -f /opt/meta-chromium/vk_swiftshader_icd.json ]; then
        export VK_ICD_FILENAMES=/opt/meta-chromium/vk_swiftshader_icd.json
    elif [ -f /usr/share/vulkan/icd.d/lvp_icd.x86_64.json ]; then
        export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json
    fi
fi
export PLUTO_REQUIRE_GPU=1

echo "[gate] VK_ICD_FILENAMES=${VK_ICD_FILENAMES:-<unset — using system/default ICDs>}"
echo "[gate] PLUTO_REQUIRE_GPU=1 — a missing wgpu adapter fails the pixel tests instead of skipping them"
echo "[gate] (software ICDs render slowly; the full gate takes longer than the old skipping one)"

exec cargo test --workspace "$@"
