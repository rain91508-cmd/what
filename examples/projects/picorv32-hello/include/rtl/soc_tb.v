// soc_tb: a minimal PicoRV32 system for the WHAT picorv32-hello
// demo. 128 KB of RAM at address 0 (firmware loaded with
// $readmemh), a write-only UART at 0x1000_0000 (each write prints
// one character), and a done register at 0x2000_0000 (a write ends
// the simulation). The CPU stack starts at the top of RAM via the
// core's STACKADDR parameter, so the C firmware needs no assembly
// startup code.
//
// Firmware image: +firmware=<path> (default build/firmware.hex),
// produced from hello.c by tcc32 + elf2hex (see the Makefile).
//
// Debug-ready testbench (Phase 5 grill 2): the same testbench is
// simulated by Simulate and Debug. Without the dbg_vpi side module
// the debug wiring is inert: dbg_vpi_halt_r stays 0, resume_flag
// stays 0, and the separate rom array is never fetched. A debug
// session loads dbg_vpi.wasm with vvp -m; the module forces
// dbg_vpi_halt_r / resume_flag and deposits the debug ROM into rom
// (the client passes +dbg_romdep). The debug contract is:
//   soc_tb.dbg_vpi_halt_r  halt request into the core
//   soc_tb.resume_flag     ROM park-loop resume flag, MMIO read
//                          at 0x2000_000c, module-driven
//   soc_tb.rom[0:63]       debug ROM at 0x4000_0000..0x4000_00ff
//   soc_tb.memory          program RAM; DM-reserved words at
//                          0x3008 (CMD), 0x3010 (BP flag),
//                          0x3014 (PEND) are zeroed after load
//   soc_tb.dbg_*           observed-signal aliases assigned from
//                          the core below (adaptation surface: a
//                          different core only re-points these
//                          assigns; see docs/debug-contract.md).
//                          The one exception is the register
//                          file, soc_tb.cpu.cpuregs[0..31]:
//                          register pokes deposit into the core
//                          regfile, which an alias wire cannot do.
// Simulation finish timeout: +timeout_cycles=<n> (default
// 200000), counting only cycles outside Debug Mode, so a paused
// debug session does not burn the watchdog while a hung program
// still times out.
`timescale 1 ns / 1 ps

module soc_tb;
	reg clk = 1;
	reg resetn = 0;
	wire trap;

	// Driven only by the dbg_vpi module (force) in a debug
	// session; no testbench logic drives it.
	reg dbg_vpi_halt_r = 0;
	wire dbg_halt_req_w = dbg_vpi_halt_r;

	always #5 clk = ~clk;

	initial begin
		repeat (10) @(posedge clk);
		resetn <= 1;
	end

	// Watchdog: the demo program finishes in a few thousand
	// cycles; anything near the limit means it hung. Halt-aware:
	// cycles in Debug Mode do not count.
	integer timeout_cycles = 200000;
	integer wd_cnt = 0;
	initial begin
		if (!$value$plusargs("timeout_cycles=%d", timeout_cycles))
			timeout_cycles = 200000;
		if (timeout_cycles <= 0)
			timeout_cycles = 200000;
	end
	always @(posedge clk) begin
		if (!cpu.dbg_debug_mode)
			wd_cnt <= wd_cnt + 1;
		if (wd_cnt >= timeout_cycles) begin
			$display("\nTIMEOUT: program did not finish");
			$finish;
		end
	end

	always @(posedge clk) begin
		if (resetn && trap) begin
			$display("\nCPU TRAP: illegal instruction or misaligned access");
			$finish;
		end
	end

	initial begin
		$dumpfile("dump.fst");
		$dumpvars(0, soc_tb.cpu);
		$dumpvars(1, soc_tb);
	end

	wire mem_valid;
	wire mem_instr;
	reg mem_ready;
	wire [31:0] mem_addr;
	wire [31:0] mem_wdata;
	wire [3:0] mem_wstrb;
	reg  [31:0] mem_rdata;

	picorv32 #(
		.ENABLE_MUL(1),
		.ENABLE_DIV(1),
		.COMPRESSED_ISA(0),
		.CATCH_ILLINSN(1),
		.PROGADDR_RESET(32'h 0000_0000),
		.STACKADDR(32'h 0002_0000)
	) cpu (
		.clk         (clk           ),
		.resetn      (resetn        ),
		.trap        (trap          ),
		.mem_valid   (mem_valid     ),
		.mem_instr   (mem_instr     ),
		.mem_ready   (mem_ready     ),
		.mem_addr    (mem_addr      ),
		.mem_wdata   (mem_wdata     ),
		.mem_wstrb   (mem_wstrb     ),
		.mem_rdata   (mem_rdata     ),
		.dbg_halt_req(dbg_halt_req_w)
	);

	// Debug observed-signal aliases (contract surface). The
	// dbg_vpi module looks these up at the testbench top level;
	// adapting another core means assigning them from that
	// core's signals, whatever they are named internally.
	wire        dbg_debug_mode  = cpu.dbg_debug_mode;
	wire [2:0]  dbg_dcsr_cause  = cpu.dbg_dcsr_cause;
	wire [31:0] dbg_dpc         = cpu.dbg_dpc;
	wire [31:0] dbg_dcsr        = cpu.dbg_dcsr;
	wire [31:0] dbg_dscratch0   = cpu.dbg_dscratch0;
	wire [31:0] dbg_pc          = cpu.reg_pc;
	wire [63:0] dbg_count_instr = cpu.count_instr;
	wire [31:0] dbg_mem_addr    = cpu.mem_addr;
	wire        dbg_mem_valid   = cpu.mem_valid;
	wire [3:0]  dbg_mem_wstrb   = cpu.mem_wstrb;
	wire        dbg_mem_instr   = cpu.mem_instr;
	wire [31:0] dbg_mem_wdata   = cpu.mem_wdata;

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

	always @(posedge clk) begin
		mem_ready <= 0;
		if (mem_valid && !mem_ready) begin
			mem_ready <= 1;
			mem_rdata <= 32'h 0000_0000;
			if (mem_addr < 32'h 0002_0000) begin
				mem_rdata <= memory[mem_addr[17:2]];
				if (mem_wstrb[0]) memory[mem_addr[17:2]][ 7: 0] <= mem_wdata[ 7: 0];
				if (mem_wstrb[1]) memory[mem_addr[17:2]][15: 8] <= mem_wdata[15: 8];
				if (mem_wstrb[2]) memory[mem_addr[17:2]][23:16] <= mem_wdata[23:16];
				if (mem_wstrb[3]) memory[mem_addr[17:2]][31:24] <= mem_wdata[31:24];
			end else if ((mem_addr >= 32'h 4000_0000) &&
					(mem_addr < 32'h 4000_0100)) begin
				// Debug ROM (separate array, so a ROM patch
				// can never corrupt program RAM).
				mem_rdata <= rom[(mem_addr - 32'h 4000_0000) >> 2];
			end else if (mem_addr == 32'h 2000_000c) begin
				// Resume flag polled by the ROM park loop.
				mem_rdata <= {31'b0, resume_flag};
			end else if (mem_addr == 32'h 1000_0000) begin
				// UART: print the low byte of each write.
				if (mem_wstrb[0])
					$write("%c", mem_wdata[7:0]);
			end else if (mem_addr == 32'h 2000_0000) begin
				// Done register: the program is finished.
				if (mem_wstrb[0]) begin
					$display("\nDONE: program signalled completion");
					$finish;
				end
			end
		end
	end
endmodule
