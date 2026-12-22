#!/bin/sh
# WHAT-compatible freshness guard for the converted snapshot and synthesis inputs.
set -eu
cd "$(dirname "$0")/.."
mkdir -p build
sha256sum $(VEER_SYNTH_INPUTS) > build/veer-source-hashes
js tools/check-veer-synth-inputs.js
