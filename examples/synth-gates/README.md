# Gate-level synthesis with WHAT

The WHAT shell can run standard Yosys command lines through its pinned YoWASP Yosys build (`0.66.1164`). Synthesis itself is described with ordinary Yosys commands in a `.ys` file; the shell adapter supplies project files to Yosys and saves files the script generates.

Copy `Makefile`, `synth-gates.ys`, `cmos_cells.lib` and `cmos_cells.v` to the project root. Add either `comb.v` or `seq.v` under `src/`, then set the project top to `comb_top` or `seq_top`. Keep the normal `compile` target in the Makefile so the Compile button continues producing the usual KDB and simulation artifacts. Run `make synth-gates` in the project shell to create `build/synth-gates.v`.

The Make target invokes the standard Yosys CLI form `yosys -s synth-gates.ys`. The script reads the cell models and design, checks the hierarchy, runs `synth`, maps sequential cells with `dfflibmap`, maps combinational logic with `abc`, checks and reports the result, then writes the netlist. The script uses normal Yosys syntax and can also be run unchanged with a regular Yosys installation from the project root.

The shell also accepts other standard non-interactive Yosys options, including inline commands such as `yosys -p 'read_verilog src/comb.v; hierarchy -check -top comb_top; synth -top comb_top; write_verilog build/comb-netlist.v'`. Outputs written by the script or command are saved into the project filesystem. The older `__what_yosys_synth_gates` helper remains available for existing projects, but new recipes should use `yosys` and a script.

The `comb.v` and `seq.v` files are independent test designs. `comb.v` exercises combinational mapping; `seq.v` exercises register mapping to the CMOS DFF cell. For the sequential design, edit `synth-gates.ys` to read `src/seq.v` and use `seq_top`. `meta.v` plus `include/logic_mode.vh` exercise SystemVerilog mode, a define and a nested include directory; those options can be expressed directly in the script with standard `read_verilog -sv`, `-D` and `-I` arguments. The Liberty and Verilog cell models are copied from the [official Yosys CMOS example](https://github.com/YosysHQ/yosys/tree/main/examples/cmos).
