# CV32E40P gate RTL regeneration

`synth/cv32e40p-gate-rtl.v` is generated with **sv2v v0.0.13**. The exact ordered conversion inputs are `tools/sv2v-source-list.txt`: `fpnew_pkg.sv`, the three CV32E40P packages, the selected `src/core/*.sv` files, and `src/cv32e40p_gate_top.sv`. `cv32e40p_register_file_latch.sv` is intentionally excluded because it duplicates the `cv32e40p_register_file` module from `cv32e40p_register_file_ff.sv`. The exact sv2v include paths are `src/core/include`, `src/core/vendor/pulp_platform_common_cells/include`, and `src/core/vendor/pulp_platform_fpnew/src`; this source list currently resolves no additional `` `include`` files.

The CMOS cell Verilog and Liberty files are direct synthesis inputs and are included in the hash manifest. Every `synth-gates`, `compile-gates`, and `sim-gates` run hashes the inputs into `build/generated-hashes` and invokes `js tools/check-synth-inputs.js`, even if output files exist. A direct `make build/synth-gates.v` performs the same check whenever that target needs rebuilding. The checker compares the hash lists and prints the native regeneration command if they differ.

On a native host with `sha256sum` and sv2v v0.0.13:

```sh
SV2V=/path/to/sv2v-v0.0.13/sv2v sh tools/regenerate-synth-gates.sh
```

The script uses the exact source list and include paths, regenerates `synth/cv32e40p-gate-rtl.v`, and refreshes `tools/generated-hashes`. It does not require Yosys; run `make synth-gates` afterward to rebuild the mapped netlist when Yosys is available.
