// tb_e203_gates: gate-level smoke test for the synthesized
// E203 wrapper, the counterpart of tb_picorv32_gates in
// picorv32-hello. It serves the gate top's five ICB buses with
// the same protocol as soc_tb -- 128 KiB of RAM at address 0
// and the done register at 0x2000_0000 on the system bus, the
// UART at 0x1000_0000 on the PPI bus, dummy responders on
// CLINT/PLIC/FIO -- and runs the same firmware.hex as the
// functional simulation, but with no debug machinery: no debug
// ROM, no resume flag, no hierarchical debug taps (a netlist
// has no internals to tap). The watchdog (+timeout_cycles,
// default 200000) is the failure signal alongside the missing
// DONE.
//
// The waveform dump is depth-limited to this testbench and
// the gate top's ports, where tb_picorv32_gates dumps its
// whole hierarchy: measured on this design, a full-depth dump
// of the ~43k-cell netlist grows past 400 MB in the first
// minutes of the run (the functional README makes the same
// observation for the RTL), which neither the browser nor the
// OPFS store can carry. The bus traffic -- the level a gate
// smoke test is inspected at -- is all at this depth.
`timescale 1 ns / 1 ps

module tb_e203_gates;
	reg clk = 1;
	reg resetn = 0;
	wire trap;

	always #5 clk = ~clk;

	initial begin
		repeat (10) @(posedge clk);
		resetn <= 1;
	end

	// Watchdog.
	integer timeout_cycles = 200000;
	integer wd_cnt = 0;
	initial begin
		if (!$value$plusargs("timeout_cycles=%d", timeout_cycles))
			timeout_cycles = 200000;
		if (timeout_cycles <= 0)
			timeout_cycles = 200000;
	end
	always @(posedge clk) begin
		wd_cnt <= wd_cnt + 1;
		if (wd_cnt >= timeout_cycles) begin
			$display("\nTIMEOUT: program did not finish");
			$finish;
		end
	end

	initial begin
		$dumpfile("dump-gates.fst");
		$dumpvars(1, tb_e203_gates);
	end

	// ---------------------------------------------------------------
	// ICB channels between the gate top and the servers below
	// (same wiring shape as soc_tb).
	// ---------------------------------------------------------------
	wire        mem_icb_cmd_valid, mem_icb_cmd_ready, mem_icb_cmd_read;
	wire [31:0] mem_icb_cmd_addr, mem_icb_cmd_wdata;
	wire [3:0]  mem_icb_cmd_wmask;
	wire        mem_icb_rsp_valid, mem_icb_rsp_ready, mem_icb_rsp_err;
	wire [31:0] mem_icb_rsp_rdata;

	wire        ppi_icb_cmd_valid, ppi_icb_cmd_ready, ppi_icb_cmd_read;
	wire [31:0] ppi_icb_cmd_addr, ppi_icb_cmd_wdata;
	wire [3:0]  ppi_icb_cmd_wmask;
	wire        ppi_icb_rsp_valid, ppi_icb_rsp_ready, ppi_icb_rsp_err;
	wire [31:0] ppi_icb_rsp_rdata;

	wire        clint_icb_cmd_valid, clint_icb_cmd_ready, clint_icb_cmd_read;
	wire [31:0] clint_icb_cmd_addr, clint_icb_cmd_wdata;
	wire [3:0]  clint_icb_cmd_wmask;
	wire        clint_icb_rsp_valid, clint_icb_rsp_ready, clint_icb_rsp_err;
	wire [31:0] clint_icb_rsp_rdata;

	wire        plic_icb_cmd_valid, plic_icb_cmd_ready, plic_icb_cmd_read;
	wire [31:0] plic_icb_cmd_addr, plic_icb_cmd_wdata;
	wire [3:0]  plic_icb_cmd_wmask;
	wire        plic_icb_rsp_valid, plic_icb_rsp_ready, plic_icb_rsp_err;
	wire [31:0] plic_icb_rsp_rdata;

	wire        fio_icb_cmd_valid, fio_icb_cmd_ready, fio_icb_cmd_read;
	wire [31:0] fio_icb_cmd_addr, fio_icb_cmd_wdata;
	wire [3:0]  fio_icb_cmd_wmask;
	wire        fio_icb_rsp_valid, fio_icb_rsp_ready, fio_icb_rsp_err;
	wire [31:0] fio_icb_rsp_rdata;

	e203_gate_top cpu (
		.clk              (clk              ),
		.resetn           (resetn           ),
		.trap             (trap             ),

		.mem_icb_cmd_valid(mem_icb_cmd_valid),
		.mem_icb_cmd_ready(mem_icb_cmd_ready),
		.mem_icb_cmd_addr (mem_icb_cmd_addr ),
		.mem_icb_cmd_read (mem_icb_cmd_read ),
		.mem_icb_cmd_wdata(mem_icb_cmd_wdata),
		.mem_icb_cmd_wmask(mem_icb_cmd_wmask),
		.mem_icb_rsp_valid(mem_icb_rsp_valid),
		.mem_icb_rsp_ready(mem_icb_rsp_ready),
		.mem_icb_rsp_err  (mem_icb_rsp_err  ),
		.mem_icb_rsp_rdata(mem_icb_rsp_rdata),

		.ppi_icb_cmd_valid(ppi_icb_cmd_valid),
		.ppi_icb_cmd_ready(ppi_icb_cmd_ready),
		.ppi_icb_cmd_addr (ppi_icb_cmd_addr ),
		.ppi_icb_cmd_read (ppi_icb_cmd_read ),
		.ppi_icb_cmd_wdata(ppi_icb_cmd_wdata),
		.ppi_icb_cmd_wmask(ppi_icb_cmd_wmask),
		.ppi_icb_rsp_valid(ppi_icb_rsp_valid),
		.ppi_icb_rsp_ready(ppi_icb_rsp_ready),
		.ppi_icb_rsp_err  (ppi_icb_rsp_err  ),
		.ppi_icb_rsp_rdata(ppi_icb_rsp_rdata),

		.clint_icb_cmd_valid(clint_icb_cmd_valid),
		.clint_icb_cmd_ready(clint_icb_cmd_ready),
		.clint_icb_cmd_addr (clint_icb_cmd_addr ),
		.clint_icb_cmd_read (clint_icb_cmd_read ),
		.clint_icb_cmd_wdata(clint_icb_cmd_wdata),
		.clint_icb_cmd_wmask(clint_icb_cmd_wmask),
		.clint_icb_rsp_valid(clint_icb_rsp_valid),
		.clint_icb_rsp_ready(clint_icb_rsp_ready),
		.clint_icb_rsp_err  (clint_icb_rsp_err  ),
		.clint_icb_rsp_rdata(clint_icb_rsp_rdata),

		.plic_icb_cmd_valid(plic_icb_cmd_valid),
		.plic_icb_cmd_ready(plic_icb_cmd_ready),
		.plic_icb_cmd_addr (plic_icb_cmd_addr ),
		.plic_icb_cmd_read (plic_icb_cmd_read ),
		.plic_icb_cmd_wdata(plic_icb_cmd_wdata),
		.plic_icb_cmd_wmask(plic_icb_cmd_wmask),
		.plic_icb_rsp_valid(plic_icb_rsp_valid),
		.plic_icb_rsp_ready(plic_icb_rsp_ready),
		.plic_icb_rsp_err  (plic_icb_rsp_err  ),
		.plic_icb_rsp_rdata(plic_icb_rsp_rdata),

		.fio_icb_cmd_valid(fio_icb_cmd_valid),
		.fio_icb_cmd_ready(fio_icb_cmd_ready),
		.fio_icb_cmd_addr (fio_icb_cmd_addr ),
		.fio_icb_cmd_read (fio_icb_cmd_read ),
		.fio_icb_cmd_wdata(fio_icb_cmd_wdata),
		.fio_icb_cmd_wmask(fio_icb_cmd_wmask),
		.fio_icb_rsp_valid(fio_icb_rsp_valid),
		.fio_icb_rsp_ready(fio_icb_rsp_ready),
		.fio_icb_rsp_err  (fio_icb_rsp_err  ),
		.fio_icb_rsp_rdata(fio_icb_rsp_rdata)
	);

	reg [31:0] memory [0:32767];  // 128 KB

	reg [8*256-1:0] firmware_file;
	integer fw_handle;
	initial begin
		if (!$value$plusargs("firmware=%s", firmware_file))
			firmware_file = "build/firmware.hex";
		fw_handle = $fopen(firmware_file, "r");
		if (fw_handle == 0) begin
			$display("ERROR: cannot open firmware %0s (build it first: make)", firmware_file);
			$finish;
		end
		$fclose(fw_handle);
		$readmemh(firmware_file, memory);
	end

	// ---------------------------------------------------------------
	// System-memory ICB server: RAM and the done register. One
	// transaction at a time; the response is delivered the cycle
	// after acceptance (same as soc_tb).
	// ---------------------------------------------------------------
	reg        mem_rsp_valid_r;
	reg [31:0] mem_rsp_rdata_r;
	reg        mem_done_r;
	assign mem_icb_cmd_ready = !mem_rsp_valid_r;
	assign mem_icb_rsp_valid = mem_rsp_valid_r;
	assign mem_icb_rsp_rdata = mem_rsp_rdata_r;
	assign mem_icb_rsp_err   = 1'b0;

	always @(posedge clk) begin
		if (!resetn) begin
			mem_rsp_valid_r <= 1'b0;
			mem_done_r <= 1'b0;
		end else begin
			if (mem_rsp_valid_r && mem_icb_rsp_ready) begin
				mem_rsp_valid_r <= 1'b0;
				if (mem_done_r) begin
					$display("\nDONE: program signalled completion");
					$finish;
				end
			end
			if (mem_icb_cmd_valid && mem_icb_cmd_ready) begin
				mem_rsp_valid_r <= 1'b1;
				mem_rsp_rdata_r <= 32'h0000_0000;
				if (mem_icb_cmd_addr < 32'h 0002_0000) begin
					mem_rsp_rdata_r <= memory[mem_icb_cmd_addr[17:2]];
					// The core drives cmd_wmask on read
					// transactions too (it is a don't-care
					// there): only a write command may
					// store.
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[0]) memory[mem_icb_cmd_addr[17:2]][ 7: 0] <= mem_icb_cmd_wdata[ 7: 0];
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[1]) memory[mem_icb_cmd_addr[17:2]][15: 8] <= mem_icb_cmd_wdata[15: 8];
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[2]) memory[mem_icb_cmd_addr[17:2]][23:16] <= mem_icb_cmd_wdata[23:16];
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[3]) memory[mem_icb_cmd_addr[17:2]][31:24] <= mem_icb_cmd_wdata[31:24];
				end else if (mem_icb_cmd_addr == 32'h 2000_0000) begin
					// Done register: the program is finished.
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[0])
						mem_done_r <= 1'b1;
				end
			end
		end
	end

	// ---------------------------------------------------------------
	// PPI ICB server: the UART at 0x1000_0000 (one character per
	// write, low byte); everything else reads as zero.
	// ---------------------------------------------------------------
	reg        ppi_rsp_valid_r;
	reg [31:0] ppi_rsp_rdata_r;
	assign ppi_icb_cmd_ready = !ppi_rsp_valid_r;
	assign ppi_icb_rsp_valid = ppi_rsp_valid_r;
	assign ppi_icb_rsp_rdata = ppi_rsp_rdata_r;
	assign ppi_icb_rsp_err   = 1'b0;

	always @(posedge clk) begin
		if (!resetn) begin
			ppi_rsp_valid_r <= 1'b0;
		end else begin
			if (ppi_rsp_valid_r && ppi_icb_rsp_ready)
				ppi_rsp_valid_r <= 1'b0;
			if (ppi_icb_cmd_valid && ppi_icb_cmd_ready) begin
				ppi_rsp_valid_r <= 1'b1;
				ppi_rsp_rdata_r <= 32'h0000_0000;
				if ((ppi_icb_cmd_addr == 32'h 1000_0000) &&
				    !ppi_icb_cmd_read && ppi_icb_cmd_wmask[0])
					$write("%c", ppi_icb_cmd_wdata[7:0]);
			end
		end
	end

	// ---------------------------------------------------------------
	// CLINT / PLIC / FIO dummy responders: read-as-zero.
	// ---------------------------------------------------------------
	icb_dummy u_clint_dummy (
		.clk(clk), .resetn(resetn),
		.cmd_valid(clint_icb_cmd_valid), .cmd_ready(clint_icb_cmd_ready),
		.rsp_valid(clint_icb_rsp_valid), .rsp_ready(clint_icb_rsp_ready),
		.rsp_err(clint_icb_rsp_err), .rsp_rdata(clint_icb_rsp_rdata)
	);
	icb_dummy u_plic_dummy (
		.clk(clk), .resetn(resetn),
		.cmd_valid(plic_icb_cmd_valid), .cmd_ready(plic_icb_cmd_ready),
		.rsp_valid(plic_icb_rsp_valid), .rsp_ready(plic_icb_rsp_ready),
		.rsp_err(plic_icb_rsp_err), .rsp_rdata(plic_icb_rsp_rdata)
	);
	icb_dummy u_fio_dummy (
		.clk(clk), .resetn(resetn),
		.cmd_valid(fio_icb_cmd_valid), .cmd_ready(fio_icb_cmd_ready),
		.rsp_valid(fio_icb_rsp_valid), .rsp_ready(fio_icb_rsp_ready),
		.rsp_err(fio_icb_rsp_err), .rsp_rdata(fio_icb_rsp_rdata)
	);
endmodule

// icb_dummy: accepts one ICB command at a time and responds the
// next cycle with zero data and no error. (Copy of the module
// soc_tb.v defines for the functional build; the two builds are
// compiled separately, so each carries its own.)
module icb_dummy(
	input clk,
	input resetn,
	input cmd_valid,
	output cmd_ready,
	output rsp_valid,
	input rsp_ready,
	output rsp_err,
	output [31:0] rsp_rdata
	);
	reg rsp_valid_r;
	assign cmd_ready = !rsp_valid_r;
	assign rsp_valid = rsp_valid_r;
	assign rsp_err = 1'b0;
	assign rsp_rdata = 32'b0;
	always @(posedge clk) begin
		if (!resetn)
			rsp_valid_r <= 1'b0;
		else begin
			if (rsp_valid_r && rsp_ready)
				rsp_valid_r <= 1'b0;
			if (cmd_valid && cmd_ready)
				rsp_valid_r <= 1'b1;
		end
	end
endmodule
