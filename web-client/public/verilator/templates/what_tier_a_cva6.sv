// WHAT Tier A generic SoC wrapper: CVA6 (phase 2 simulate, phase 4
// debug). Contract ports (docs/verilator-backend.md,
// docs/debug-contract.md "Verilator backend"): clk/rst in,
// uart_valid/uart_data/done out, plus the dbg_* debug ports below
// (XLEN=64 concrete for CVA6). The simulate harness ties every dbg_*
// input to 0 under -DWHAT_DBG_PORTS (else --x-initial fast zero),
// so simulate behavior is unchanged; the debug harness
// (harness/harness_debug.cpp) drives them. RAM 1 MiB at 0x8000_0000
// (firmware64.hex loaded with $readmemh from the sim preopen at run
// time; boot_addr = RAM base = ELF entry by contract), UART write-only
// at 0x1000_0000, done at 0x2000_0000, mailbox debug ROM at 0x800
// (mailbox word at 0x900, scratch saves at 0x908/0x910/0x918). The
// cva6 core sources and config package are project files; this
// template is the AXI RAM/UART/done shell around them. The dbg_*
// outputs reach into the core hierarchically (debug_mode, dpc/dcsr,
// decode/commit PC, rvfi_lsu_ctrl, regfile mem); those paths are
// CVA6-version-specific (pinned v5.3.0 low-memory config) and are
// this template's problem, not the harness contract's.
module soc (
  input  logic        clk,
  input  logic        rst,
  output logic        uart_valid,
  output logic [7:0]  uart_data,
  output logic        done,
  // Debug contract (phase 4). Inputs are tied off by the simulate
  // harness; only harness_debug.cpp drives them.
  input  logic        dbg_debug_req,   // halt request to core
  input  logic        dbg_mbox_we,     // ROM mailbox host write (0x900)
  input  logic [31:0] dbg_mbox_wdata,
  output logic [31:0] dbg_mbox_rdata,
  output logic        dbg_debug_mode,  // pause trigger
  output logic [63:0] dbg_dpc,
  output logic [31:0] dbg_dcsr,
  output logic [63:0] dbg_pc,          // decode-stage PC (BP match)
  output logic        dbg_pc_valid,    // decode valid this cycle
  output logic [63:0] dbg_pc_commit,   // commit PC (attribution)
  output logic [1:0]  dbg_commit_ack,  // commit ports acking (count)
  output logic [63:0] dbg_mem_addr,    // watchpoint bus (LSU issue)
  output logic        dbg_mem_valid,
  output logic [7:0]  dbg_mem_wstrb,
  output logic [63:0] dbg_mem_wdata,
  // Register file + RAM/ROM host access (snapshot/poke/SBA while
  // frozen; dbg_ram_* covers RAM 0x8000_0000..0x8010_0000 and the
  // ROM window 0x0..0x1000, byte-strobed, 64-bit aligned word port).
  input  logic [4:0]  dbg_reg_addr,
  output logic [63:0] dbg_reg_rdata,
  input  logic        dbg_reg_we,
  input  logic [63:0] dbg_reg_wdata,
  input  logic [63:0] dbg_ram_addr,
  input  logic        dbg_ram_we,
  input  logic [7:0]  dbg_ram_wstrb,
  input  logic [63:0] dbg_ram_wdata,
  output logic [63:0] dbg_ram_rdata
);
  wire rst_n = ~rst;

  localparam int unsigned AxiAddrWidth = 64;
  localparam int unsigned AxiDataWidth = 64;
  localparam int unsigned AxiIdWidth   = 4;
  localparam int unsigned AxiUserWidth = 64;

  typedef struct packed {
    logic [AxiIdWidth-1:0]   id;
    logic [AxiAddrWidth-1:0] addr;
    logic [7:0]              len;
    logic [2:0]              size;
    logic [1:0]              burst;
    logic                    lock;
    axi_pkg::cache_t         cache;
    axi_pkg::prot_t          prot;
    axi_pkg::qos_t           qos;
    axi_pkg::region_t        region;
    axi_pkg::atop_t          atop;
    logic [AxiUserWidth-1:0] user;
  } aw_chan_t;
  typedef struct packed {
    logic [AxiIdWidth-1:0]   id;
    logic [AxiAddrWidth-1:0] addr;
    logic [7:0]              len;
    logic [2:0]              size;
    logic [1:0]              burst;
    logic                    lock;
    axi_pkg::cache_t         cache;
    axi_pkg::prot_t          prot;
    axi_pkg::qos_t           qos;
    axi_pkg::region_t        region;
    logic [AxiUserWidth-1:0] user;
  } ar_chan_t;
  typedef struct packed {
    logic [AxiDataWidth-1:0]     data;
    logic [(AxiDataWidth/8)-1:0] strb;
    logic                        last;
    logic [AxiUserWidth-1:0]     user;
  } w_chan_t;
  typedef struct packed {
    logic [AxiIdWidth-1:0]   id;
    axi_pkg::resp_t          resp;
    logic [AxiUserWidth-1:0] user;
  } b_chan_t;
  typedef struct packed {
    logic [AxiIdWidth-1:0]   id;
    logic [AxiDataWidth-1:0] data;
    axi_pkg::resp_t          resp;
    logic                    last;
    logic [AxiUserWidth-1:0] user;
  } r_chan_t;
  typedef struct packed {
    aw_chan_t aw;
    logic     aw_valid;
    w_chan_t  w;
    logic     w_valid;
    logic     b_ready;
    ar_chan_t ar;
    logic     ar_valid;
    logic     r_ready;
  } noc_req_t;
  typedef struct packed {
    logic    aw_ready;
    logic    ar_ready;
    logic    w_ready;
    logic    b_valid;
    b_chan_t b;
    logic    r_valid;
    r_chan_t r;
  } noc_resp_t;

  

  noc_req_t  noc_req;
  noc_resp_t noc_resp;

  cva6 dut (
    .clk_i(clk), .rst_ni(rst_n),
    .boot_addr_i(64'h8000_0000), .hart_id_i(64'b0),
    .irq_i(2'b0), .ipi_i(1'b0), .time_irq_i(1'b0),
    .debug_req_i(dbg_debug_req),
    .rvfi_probes_o(), .cvxif_req_o(), .cvxif_resp_i('0),
    .noc_req_o(noc_req), .noc_resp_i(noc_resp)
  );

  // RAM 1 MiB, 64-bit words
  logic [63:0] ram [0:131071];
  // debug ROM 4 KiB
  logic [63:0] rom [0:511];
  initial begin
    $readmemh("firmware64.hex", ram);
    for (int i = 0; i < 512; i++) rom[i] = 64'h0000001300000013; // nop;nop
    // Mailbox debug ROM @0x800 (HaltAddress), mailbox @0x900.
    // Hand-assembled RV64; listing in docs/debug-contract.md
    // (Verilator section). Entry saves s0->dscratch0 + 0x918,
    // t0->0x908, t1->0x910, polls the mailbox: CMD 1 = set
    // dcsr.step, CMD 2 = clear it; both set dcsr.ebreakm, clear the
    // mailbox, fence + fence.i, restore t0/t1/s0 from the save
    // slots (host pokes of s0/t0/t1 write the slots), dret.
    // 0x808 is the exception-in-debug entry (ebreak re-enters).
    rom[256] = 64'h000000130200006f; // @0x800 jal 0x820; nop
    rom[257] = 64'h0000006f00100073; // @0x808 ebreak; jal .
    rom[258] = 64'h0000001300000013; // @0x810 nop;nop
    rom[259] = 64'h0000001300000013; // @0x818 nop;nop
    rom[260] = 64'h000014377b241073; // @0x820 csrw dscratch0,s0; lui s0,1
    rom[261] = 64'h0054342390040413; // @0x828 addi s0,-1792; sd t0,8(s0)
    rom[262] = 64'h7b2022f300643823; // @0x830 sd t1,16(s0); csrr t0,dscratch0
    rom[263] = 64'h0004228300543c23; // @0x838 sd t0,24(s0); poll: lw t0,0(s0)
    rom[264] = 64'h00100313fe028ee3; // @0x840 beq t0,0,poll; addi t1,1
    rom[265] = 64'h0020031300628a63; // @0x848 beq t0,t1,cmd1; addi t1,2
    rom[266] = 64'h0004302300628c63; // @0x850 beq t0,t1,cmd2; sd zero,0(s0)
    rom[267] = 64'h7b0022f3fe5ff06f; // @0x858 jal poll; cmd1: csrr t0,dcsr
    rom[268] = 64'h00c0006f0042e293; // @0x860 ori t0,4 (step=1); jal apply
    rom[269] = 64'hffb2f2937b0022f3; // @0x868 cmd2: csrr t0,dcsr; andi t0,-5
    rom[270] = 64'h0062e2b300008337; // @0x870 apply: lui t1,8; or t0,t0,t1
    rom[271] = 64'h000430237b029073; // @0x878 csrw dcsr,t0; sd zero,0(s0)
    rom[272] = 64'h0000100f0ff0000f; // @0x880 fence iorw,iorw; fence.i
    rom[273] = 64'h0104330300843283; // @0x888 ld t0,8(s0); ld t1,16(s0)
    rom[274] = 64'h7b20007301843403; // @0x890 ld s0,24(s0); dret
    rom[275] = 64'h000000130000006f; // @0x898 jal . (unreachable); nop
    rom[288] = 64'h0;                // mailbox @0x900 (+ saves 0x908..)
  end

  // Debug observability + host access. Hierarchical paths into the
  // pinned CVA6 sources; see the header comment.
  assign dbg_debug_mode = dut.debug_mode;
  assign dbg_dpc        = dut.csr_regfile_i.dpc_q;
  assign dbg_dcsr       = dut.csr_regfile_i.dcsr_q;
  assign dbg_pc         = dut.fetch_entry_if_id[0].address;
  assign dbg_pc_valid   = dut.fetch_valid_if_id[0];
  assign dbg_pc_commit  = dut.pc_commit;
  assign dbg_commit_ack = dut.commit_ack;
  // Watchpoint source: LSU issue (exact addr/be/data), not AXI
  // (wbuffer delay/coalescing, no store PC). valid also covers
  // loads; the harness gates on dbg_mem_wstrb != 0.
  assign dbg_mem_valid  = dut.rvfi_lsu_ctrl.valid;
  assign dbg_mem_addr   = dut.rvfi_lsu_ctrl.vaddr;
  assign dbg_mem_wstrb  = dut.rvfi_lsu_ctrl.be;
  assign dbg_mem_wdata  = dut.rvfi_lsu_ctrl.data;
  assign dbg_mbox_rdata = rom[288][31:0];
  assign dbg_reg_rdata  =
      dut.issue_stage_i.i_issue_read_operands.gen_asic_regfile
         .i_ariane_regfile.mem[dbg_reg_addr];
  // Host regfile write, applied on the clock edge while the harness
  // holds dbg_reg_we (frozen pause; x0 writes dropped, ZERO_REG_ZERO
  // would clear it next cycle anyway).
  always_ff @(posedge clk) begin
    if (dbg_reg_we && dbg_reg_addr != 5'd0)
      dut.issue_stage_i.i_issue_read_operands.gen_asic_regfile
         .i_ariane_regfile.mem[dbg_reg_addr] <= dbg_reg_wdata;
  end
  // Host RAM/ROM word read (combinational; addr is word-aligned by
  // the harness, low 3 bits ignored). Out-of-range reads return 0.
  always_comb begin
    if (dbg_ram_addr >= 64'h8000_0000 && dbg_ram_addr < 64'h8010_0000)
      dbg_ram_rdata = ram[(dbg_ram_addr - 64'h8000_0000) >> 3];
    else if (dbg_ram_addr < 64'h1000)
      dbg_ram_rdata = rom[dbg_ram_addr >> 3];
    else
      dbg_ram_rdata = 64'b0;
  end


  function automatic logic [63:0] read64(input logic [63:0] addr);
    if (addr >= 64'h8000_0000 && addr < 64'h8010_0000)
      return ram[(addr - 64'h8000_0000) >> 3];
    else if (addr < 64'h1000)
      return rom[addr >> 3];
    else
      return 64'b0;
  endfunction

  // AXI read channel: single outstanding, INCR bursts
  typedef enum logic [1:0] {R_IDLE, R_BURST} rstate_e;
  rstate_e rstate = R_IDLE;
  logic [63:0] r_addr;
  logic [8:0]  r_left;
  logic [3:0]  r_id;
  logic [2:0]  r_size;
  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      rstate <= R_IDLE;
      noc_resp.r_valid <= 0;
      noc_resp.ar_ready <= 1;
    end else begin
      case (rstate)
        R_IDLE: begin
          noc_resp.r_valid <= 0;
          noc_resp.ar_ready <= 1;
          if (noc_req.ar_valid && noc_resp.ar_ready) begin
            r_addr <= noc_req.ar.addr;
            r_left <= {1'b0, noc_req.ar.len};
            r_id   <= noc_req.ar.id;
            r_size <= noc_req.ar.size;
            noc_resp.ar_ready <= 0;
            rstate <= R_BURST;
          end
        end
        R_BURST: begin
          if (!noc_resp.r_valid || noc_req.r_ready) begin
            noc_resp.r_valid <= 1;
            noc_resp.r.id    <= r_id;
            noc_resp.r.data  <= read64(r_addr & ~64'h7);
            noc_resp.r.resp  <= axi_pkg::RESP_OKAY;
            noc_resp.r.last  <= (r_left == 0);
            noc_resp.r.user  <= '0;
            if (noc_resp.r_valid && noc_req.r_ready) begin
              if (r_left == 0) begin
                noc_resp.r_valid <= 0;
                noc_resp.ar_ready <= 1;
                rstate <= R_IDLE;
              end else begin
                r_left <= r_left - 1;
                r_addr <= r_addr + (64'd1 << r_size);
                noc_resp.r.data <= read64((r_addr + (64'd1 << r_size)) & ~64'h7);
                noc_resp.r.last <= (r_left == 1);
              end
            end
          end
        end
      endcase
    end
  end

  // UART byte FIFO: back-to-back byte stores can coalesce into AXI
  // burst beats; capturing only the beat at exactly 0x1000_0000 drops
  // characters (observed: "Hell fomCV6!..."). Capture every strobed
  // byte of beats in the UART page and drain one byte per cycle.
  logic [7:0] uart_fifo [0:63];
  logic [5:0] uart_head = 6'd0;
  logic [5:0] uart_tail = 6'd0;
  logic [6:0] uart_count = 7'd0;

  // AXI write channel: single outstanding
  typedef enum logic [1:0] {W_IDLE, W_DATA, W_RESP} wstate_e;
  wstate_e wstate = W_IDLE;
  logic [63:0] w_addr;
  logic [3:0]  w_id;
  logic [2:0]  w_size;
  always_ff @(posedge clk or negedge rst_n) begin
    logic [6:0] uart_pushes;
    uart_pushes = 7'd0;
    if (!rst_n) begin
      wstate <= W_IDLE;
      done <= 1'b0; uart_valid <= 1'b0;
      uart_head <= 6'd0; uart_tail <= 6'd0; uart_count <= 7'd0;
      noc_resp.aw_ready <= 1;
      noc_resp.w_ready  <= 0;
      noc_resp.b_valid  <= 0;
    end else begin
      // Drain one queued UART byte per cycle. Push/pop counts are
      // composed in variables and committed once below (case block
      // adds pushes via uart_pushes/uart_push_data).
      uart_valid <= 1'b0;
      if (uart_count != 7'd0) begin
        uart_valid <= 1'b1;
        uart_data <= uart_fifo[uart_head];
        uart_head <= uart_head + 6'd1;
      end
      case (wstate)
        W_IDLE: begin
          noc_resp.b_valid <= 0;
          noc_resp.aw_ready <= 1;
          noc_resp.w_ready <= 0;
          if (noc_req.aw_valid && noc_resp.aw_ready) begin
            w_addr <= noc_req.aw.addr;
            w_id   <= noc_req.aw.id;
            w_size <= noc_req.aw.size;
            noc_resp.aw_ready <= 0;
            noc_resp.w_ready <= 1;
            wstate <= W_DATA;
          end
        end
        W_DATA: begin
          if (noc_req.w_valid && noc_resp.w_ready) begin
            // apply write
            if (w_addr >= 64'h8000_0000 && w_addr < 64'h8010_0000) begin
              for (int i = 0; i < 8; i++)
                if (noc_req.w.strb[i])
                  ram[(w_addr - 64'h8000_0000) >> 3][i*8 +: 8] <= noc_req.w.data[i*8 +: 8];
            end else if (w_addr < 64'h1000) begin
              // ROM window is RAM-backed: the debug ROM clears its
              // mailbox and saves s0/t0/t1 here (0x900..0x918).
              for (int i = 0; i < 8; i++)
                if (noc_req.w.strb[i])
                  rom[w_addr >> 3][i*8 +: 8] <= noc_req.w.data[i*8 +: 8];
            end else if (w_addr >= 64'h1000_0000 && w_addr < 64'h1000_0040) begin
              // Queue every strobed byte (burst-coalesced stores).
              for (int i = 0; i < 8; i++) begin
                if (noc_req.w.strb[i]) begin
                  uart_fifo[uart_tail + uart_pushes[5:0]] <=
                    noc_req.w.data[i*8 +: 8];
                  uart_pushes = uart_pushes + 7'd1;
                end
              end
            end else if (w_addr >= 64'h2000_0000 && w_addr < 64'h2000_0040) begin
              done <= 1'b1;
            end
            w_addr <= w_addr + (64'd1 << w_size);
            if (noc_req.w.last) begin
              noc_resp.w_ready <= 0;
              noc_resp.b_valid <= 1;
              noc_resp.b.id <= w_id;
              noc_resp.b.resp <= axi_pkg::RESP_OKAY;
              noc_resp.b.user <= '0;
              wstate <= W_RESP;
            end
          end
        end
        W_RESP: begin
          if (noc_req.b_ready) begin
            noc_resp.b_valid <= 0;
            noc_resp.aw_ready <= 1;
            wstate <= W_IDLE;
          end
        end
      endcase
      // Debug host writes (mailbox + RAM/ROM poke), in this block so
      // ram/rom keep a single driver. Applied on the clock edge
      // while the harness holds the strobe during a frozen pause;
      // on a same-cycle AXI write to the same byte the host write
      // wins (later NBA), which cannot happen while frozen.
      if (dbg_mbox_we) rom[288][31:0] <= dbg_mbox_wdata;
      if (dbg_ram_we) begin
        if (dbg_ram_addr >= 64'h8000_0000 && dbg_ram_addr < 64'h8010_0000) begin
          for (int i = 0; i < 8; i++)
            if (dbg_ram_wstrb[i])
              ram[(dbg_ram_addr - 64'h8000_0000) >> 3][i*8 +: 8] <=
                dbg_ram_wdata[i*8 +: 8];
        end else if (dbg_ram_addr < 64'h1000) begin
          for (int i = 0; i < 8; i++)
            if (dbg_ram_wstrb[i])
              rom[dbg_ram_addr >> 3][i*8 +: 8] <= dbg_ram_wdata[i*8 +: 8];
        end
      end
      if (uart_pushes != 7'd0) begin
        uart_tail <= uart_tail + uart_pushes[5:0];
        uart_count <= uart_count + uart_pushes -
                      (uart_count != 7'd0 ? 7'd1 : 7'd0);
      end else if (uart_count != 7'd0) begin
        uart_count <= uart_count - 7'd1;
      end
    end
  end

endmodule
