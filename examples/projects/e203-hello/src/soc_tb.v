// soc_tb: a minimal E203 Hummingbird v2 system for the WHAT
// e203-hello demo, following the picorv32-hello pattern. The
// core (wrapped by e203_dbg_wrap, instantiated as `cpu`) sees:
//   - 128 KB of RAM at address 0 on its system-memory ICB
//     (firmware loaded with $readmemh from +firmware=<path>),
//   - a write-only UART at 0x1000_0000 on its PPI ICB (the
//     0x1000_0000 region is E203's PPI address window, so the
//     UART necessarily lives on that bus, not the system bus),
//   - a done register at 0x2000_0000 (a write ends the sim),
//   - the debug ROM array `rom` at 0x800..0x8ff while the core
//     is in Debug Mode (E203's hardwired debug entry address is
//     0x800), and aliased at 0x4000_0000..0x4000_00ff (the WHAT
//     contract address; this core never fetches there).
// CLINT/PLIC/FIO buses get dummy responders (read-as-zero), the
// firmware never uses them.
//
// Debug-ready testbench (WHAT debug contract): the same
// testbench is simulated by Simulate and Debug. Without the
// dbg_vpi side module the debug wiring is inert: dbg_vpi_halt_r
// stays 0, resume_flag stays 0, and the rom array is never
// fetched (the core only enters Debug Mode on a halt request).
// A debug session loads dbg_vpi.wasm with vvp -m; the module
// forces dbg_vpi_halt_r / resume_flag and deposits the debug
// ROM into rom (the client passes +dbg_romdep). The contract
// surface is:
//   soc_tb.dbg_vpi_halt_r  halt request into the wrapper
//   soc_tb.resume_flag     ROM park-loop resume flag, MMIO read
//                          at 0x2000_000c, module-driven
//   soc_tb.rom[0:63]       debug ROM (see above)
//   soc_tb.memory          program RAM; DM-reserved words at
//                          0x3008 (CMD), 0x3010 (BP flag),
//                          0x3014 (PEND) are zeroed after load
//   soc_tb.dbg_*           observed-signal aliases assigned from
//                          the wrapper below (see
//                          docs/debug-contract.md). The one
//                          exception is the register file,
//                          soc_tb.cpu.cpuregs[0..31], which
//                          lives in the wrapper itself.
// Simulation finish timeout: +timeout_cycles=<n> (default
// 200000), counting only cycles outside Debug Mode.
`timescale 1 ns / 1 ps

module soc_tb;
	reg clk = 1;
	reg resetn = 0;
	wire trap;

	// Driven only by the dbg_vpi module (force) in a debug
	// session; no testbench logic drives it.
	reg dbg_vpi_halt_r = 0;

	always #5 clk = ~clk;

	initial begin
		repeat (10) @(posedge clk);
		resetn <= 1;
	end

	// Watchdog: halt-aware (cycles in Debug Mode do not count).
	integer timeout_cycles = 200000;
	integer wd_cnt = 0;
	initial begin
		if (!$value$plusargs("timeout_cycles=%d", timeout_cycles))
			timeout_cycles = 200000;
		if (timeout_cycles <= 0)
			timeout_cycles = 200000;
	end
	always @(posedge clk) begin
		if (!cpu.dbg_mode_i)
			wd_cnt <= wd_cnt + 1;
		if (wd_cnt >= timeout_cycles) begin
			$display("\nTIMEOUT: program did not finish");
			$finish;
		end
	end

	always @(posedge clk) begin
		if (resetn && trap) begin
			$display("\nCPU TRAP: exception committed by the core");
			$finish;
		end
	end

	initial begin
		$dumpfile("dump.fst");
		$dumpvars(0, soc_tb.cpu);
		$dumpvars(1, soc_tb);
	end

	// ---------------------------------------------------------------
	// ICB channels between the wrapper and the servers below.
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

	e203_dbg_wrap cpu (
		.clk              (clk              ),
		.resetn           (resetn           ),
		.dbg_halt_req     (dbg_vpi_halt_r   ),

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

	assign trap = cpu.trap_i;

	// Debug observed-signal aliases (contract surface).
	wire        dbg_debug_mode  = cpu.dbg_mode_i;
	wire [2:0]  dbg_dcsr_cause  = cpu.dcsr_i[8:6];
	wire [31:0] dbg_dpc         = cpu.dpc_i;
	wire [31:0] dbg_dcsr        = cpu.dcsr_i;
	wire [31:0] dbg_dscratch0   = cpu.dscratch_i;
	wire [31:0] dbg_pc          = cpu.dbg_pc_i;
	wire [63:0] dbg_count_instr = cpu.dbg_count_instr_i;

	// Memory-bus monitor for the watchpoint / fetch-match logic:
	// a write transaction on any bus wins (watchpoints and the
	// DONE write are write-driven); otherwise the system bus is
	// shown (it carries all fetches and RAM traffic).
	wire wr_mem   = mem_icb_cmd_valid   && !mem_icb_cmd_read;
	wire wr_ppi   = ppi_icb_cmd_valid   && !ppi_icb_cmd_read;
	wire wr_clint = clint_icb_cmd_valid && !clint_icb_cmd_read;
	wire wr_plic  = plic_icb_cmd_valid  && !plic_icb_cmd_read;
	wire wr_fio   = fio_icb_cmd_valid   && !fio_icb_cmd_read;
	wire wr_any   = wr_mem || wr_ppi || wr_clint || wr_plic || wr_fio;

	wire [31:0] dbg_mem_addr =
		wr_mem   ? mem_icb_cmd_addr   :
		wr_ppi   ? ppi_icb_cmd_addr   :
		wr_clint ? clint_icb_cmd_addr :
		wr_plic  ? plic_icb_cmd_addr  :
		wr_fio   ? fio_icb_cmd_addr   :
		mem_icb_cmd_valid ? mem_icb_cmd_addr :
		ppi_icb_cmd_valid ? ppi_icb_cmd_addr :
		clint_icb_cmd_valid ? clint_icb_cmd_addr :
		plic_icb_cmd_valid ? plic_icb_cmd_addr :
		fio_icb_cmd_valid ? fio_icb_cmd_addr : 32'b0;
	wire dbg_mem_valid = mem_icb_cmd_valid || ppi_icb_cmd_valid ||
		clint_icb_cmd_valid || plic_icb_cmd_valid || fio_icb_cmd_valid;
	wire [3:0] dbg_mem_wstrb =
		wr_mem   ? mem_icb_cmd_wmask   :
		wr_ppi   ? ppi_icb_cmd_wmask   :
		wr_clint ? clint_icb_cmd_wmask :
		wr_plic  ? plic_icb_cmd_wmask  :
		wr_fio   ? fio_icb_cmd_wmask   : 4'b0;
	wire [31:0] dbg_mem_wdata =
		wr_mem   ? mem_icb_cmd_wdata   :
		wr_ppi   ? ppi_icb_cmd_wdata   :
		wr_clint ? clint_icb_cmd_wdata :
		wr_plic  ? plic_icb_cmd_wdata  :
		wr_fio   ? fio_icb_cmd_wdata   : mem_icb_cmd_wdata;
	wire dbg_mem_instr = cpu.dbg_mem_instr_i && !wr_any;

	reg [31:0] memory [0:32767];  // 128 KB
	reg [31:0] rom [0:63];        // debug ROM, deposited by dbg_vpi
	reg resume_flag = 0;          // module-driven in a debug session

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
		// DM-reserved RAM words start at zero (CMD / BP flag /
		// PEND); an uninitialized CMD would be misread by the
		// debug ROM as a step command.
		memory[32'hc02] = 32'h00000000;  // CMD  0x3008
		memory[32'hc04] = 32'h00000000;  // BP   0x3010
		memory[32'hc05] = 32'h00000000;  // PEND 0x3014
	end

	// ---------------------------------------------------------------
	// System-memory ICB server: RAM, debug ROM windows,
	// resume_flag, done register. One transaction at a time;
	// the response is delivered the cycle after acceptance.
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
				if (cpu.dbg_mode_i &&
				    (mem_icb_cmd_addr >= 32'h 0000_0800) &&
				    (mem_icb_cmd_addr <  32'h 0000_0900)) begin
					// Debug ROM at the core's entry address.
					mem_rsp_rdata_r <= rom[(mem_icb_cmd_addr - 32'h 0000_0800) >> 2];
				end else if ((mem_icb_cmd_addr >= 32'h 4000_0000) &&
				             (mem_icb_cmd_addr <  32'h 4000_0100)) begin
					// Debug ROM at the contract address.
					mem_rsp_rdata_r <= rom[(mem_icb_cmd_addr - 32'h 4000_0000) >> 2];
				end else if (mem_icb_cmd_addr < 32'h 0002_0000) begin
					mem_rsp_rdata_r <= memory[mem_icb_cmd_addr[17:2]];
					// The core drives cmd_wmask on read
					// transactions too (it is a don't-care
					// there): only a write command may
					// store.
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[0]) memory[mem_icb_cmd_addr[17:2]][ 7: 0] <= mem_icb_cmd_wdata[ 7: 0];
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[1]) memory[mem_icb_cmd_addr[17:2]][15: 8] <= mem_icb_cmd_wdata[15: 8];
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[2]) memory[mem_icb_cmd_addr[17:2]][23:16] <= mem_icb_cmd_wdata[23:16];
					if (!mem_icb_cmd_read && mem_icb_cmd_wmask[3]) memory[mem_icb_cmd_addr[17:2]][31:24] <= mem_icb_cmd_wdata[31:24];
				end else if (mem_icb_cmd_addr == 32'h 2000_000c) begin
					// Resume flag polled by the ROM park loop.
					mem_rsp_rdata_r <= {31'b0, resume_flag};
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
// next cycle with zero data and no error.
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
