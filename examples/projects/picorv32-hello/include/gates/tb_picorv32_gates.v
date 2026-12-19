// Gate-level smoke test for the synthesized PicoRV32 wrapper.
// It runs the same hello.c firmware and minimal memory-mapped UART/done
// protocol as the regular SoC testbench, without hierarchical debug taps.
`timescale 1 ns / 1 ps
module tb_picorv32_gates;
    reg clk = 1'b0;
    reg resetn = 1'b0;
    wire trap;
    wire mem_valid;
    wire mem_instr;
    reg mem_ready = 1'b0;
    wire [31:0] mem_addr;
    wire [31:0] mem_wdata;
    wire [3:0] mem_wstrb;
    reg [31:0] mem_rdata = 32'b0;
    reg [31:0] memory [0:32767];
    reg [8*256-1:0] firmware_file;
    integer timeout_cycles = 200000;
    integer wd_cnt = 0;
    integer fw_handle;

    always #5 clk = ~clk;

    picorv32_gate_top cpu (
        .clk(clk),
        .resetn(resetn),
        .trap(trap),
        .mem_valid(mem_valid),
        .mem_instr(mem_instr),
        .mem_ready(mem_ready),
        .mem_addr(mem_addr),
        .mem_wdata(mem_wdata),
        .mem_wstrb(mem_wstrb),
        .mem_rdata(mem_rdata)
    );

    initial begin
        $dumpfile("dump-gates.fst");
        $dumpvars(0, tb_picorv32_gates);
        if (!$value$plusargs("firmware=%s", firmware_file))
            firmware_file = "build/firmware.hex";
        if (!$value$plusargs("timeout_cycles=%d", timeout_cycles))
            timeout_cycles = 200000;
        if (timeout_cycles <= 0)
            timeout_cycles = 200000;
        fw_handle = $fopen(firmware_file, "r");
        if (fw_handle == 0) begin
            $display("ERROR: cannot open firmware %0s (build it first: make)", firmware_file);
            $finish;
        end
        $fclose(fw_handle);
        $readmemh(firmware_file, memory);
        repeat (10) @(posedge clk);
        resetn <= 1'b1;
    end

    always @(posedge clk) begin
        wd_cnt <= wd_cnt + 1;
        if (wd_cnt >= timeout_cycles) begin
            $display("\nTIMEOUT: synthesized CPU program did not finish");
            $finish;
        end
        if (resetn && trap) begin
            $display("\nCPU TRAP: synthesized CPU trapped");
            $finish;
        end
        mem_ready <= 1'b0;
        if (mem_valid && !mem_ready) begin
            mem_ready <= 1'b1;
            mem_rdata <= 32'h00000000;
            if (mem_addr < 32'h00020000) begin
                mem_rdata <= memory[mem_addr[17:2]];
                if (mem_wstrb[0]) memory[mem_addr[17:2]][7:0] <= mem_wdata[7:0];
                if (mem_wstrb[1]) memory[mem_addr[17:2]][15:8] <= mem_wdata[15:8];
                if (mem_wstrb[2]) memory[mem_addr[17:2]][23:16] <= mem_wdata[23:16];
                if (mem_wstrb[3]) memory[mem_addr[17:2]][31:24] <= mem_wdata[31:24];
            end else if (mem_addr == 32'h10000000) begin
                if (mem_wstrb[0]) $write("%c", mem_wdata[7:0]);
            end else if (mem_addr == 32'h20000000) begin
                if (mem_wstrb[0]) begin
                    $display("\nDONE: synthesized CPU signalled completion");
                    $finish;
                end
            end
        end
    end
endmodule
