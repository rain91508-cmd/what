# WHAT import paths and regeneration

WHAT imports every `files[]` manifest member to `src/<manifest path>`; for example, `ibex-core/rtl/ibex_alu.sv` is consumed as `src/ibex-core/rtl/ibex_alu.sv`. `includeFiles` are likewise consumed below `src/`, such as `src/include/rtl/soc_tb.sv`. The unlisted `ibex-core/rtl/ibex_wb_stage.sv` remains at its archive-root path and is handled explicitly by `regenerate-ibex.sh`.

Browser WHAT Make does not support `$(shell ...)`. `HASH_FILES` is a literal, ordered, space-separated list of normalized source paths followed by `src/ibex-converted.v`. The hash checker uses only WHAT's `fs.readFile(path)`, `argv`, `console.error`, and `exit(code)` APIs.

`make regenerate` requires `sv2v` v0.0.13 and expects the WHAT-exported/extracted layout. To use the original ZIP outside WHAT, extract it and reproduce WHAT's import step by copying each manifest `files[]`/`includeFiles` member into `src/<manifest path>`, while leaving unlisted members at archive-root paths. Do not add `build/synth-gates.v`; WHAT's synthesis target creates it.

Functional equivalence is not asserted unless regeneration and gate simulation are run with the required toolchain.
