# Gate-level synthesis with WHAT

WHAT can map an open project's sources to a Liberty cell library through the asynchronous `synth-gates` Make recipe. The YoWASP Yosys build is pinned to the same `0.66.1164` version used by VeriSim. The recipe reads sources in project-manifest order, then applies the manifest's top module, Verilog generation, defines and include paths.

Copy `Makefile`, `cmos_cells.lib` and `cmos_cells.v` to the project root. Add either `comb.v` or `seq.v` under `src/`, then set the project top to `comb_top` or `seq_top`. Keep the normal `compile` target in the Makefile; that leaves the Compile button producing the usual KDB and simulation artifacts. Run `make synth-gates` in the project shell to create `build/synth-gates.v`.

The target invokes the app's async `__what_yosys_synth_gates` recipe, which loads the Verilog models with `read_verilog -lib`, synthesizes the design, runs `dfflibmap -liberty` and `abc -liberty`, reports Yosys logs/statistics in the shell, and writes the mapped netlist as a durable project artifact. The library and model filenames may be changed by passing them as the first and second recipe arguments.

The `comb.v` and `seq.v` files are independent test designs. `comb.v` exercises combinational mapping; `seq.v` exercises register mapping to the CMOS DFF cell. `meta.v` plus `include/logic_mode.vh` exercise SystemVerilog mode, a manifest define and a nested include directory. The Liberty and Verilog cell models are copied from the [official Yosys CMOS example](https://github.com/YosysHQ/yosys/tree/main/examples/cmos).
