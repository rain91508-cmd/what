// WHAT Tier A SoC wrapper: ditdah-a1 (CHI configuration, reduced
// test2 config + enableDmi: 2 harts, C off, LQ 1, MSHR 1, no L2,
// real RISC-V Debug 1.0 DM with a DMI port, no JTAG). Contract
// ports (docs/verilator-backend.md): clk/rst in, uart_valid/
// uart_data/done out. Debug: the core's dmi_* ports pass straight
// through to the top (the project debug harness,
// harness/harness_debug_dmi.cpp, is the DMI master; there is no
// dbg_* shim and no hierarchical patching into the core), plus a
// dbg_ram_* host port into this wrapper's RAM array for pause
// snapshots/pokes (RAM-array truth, as in the CVA6 template).
// The simulate harness never drives the debug inputs (they idle
// at 0), so Simulate is cycle-identical with or without them.
//
// Address map (mirrors the core's native testbench contract):
//   RAM     1 MiB at 0x8000_0000 (firmware64.hex loaded with
//           $readmemh; reset vector = RAM base = ELF entry)
//   console write-only at 0x1000_0000, one 4-byte slot per hart at
//           base + 4*hart; the firmware stores one ASCII character
//           per word store (char in the slot's low byte)
//   done    at 0x2000_0000 (write sets done, CVA6-template parity);
//           done also asserts once both harts have emitted a
//           newline-terminated console line and the UART FIFO has
//           drained (the firmware's only completion signal: it
//           prints "hart N online" per hart, writes its results to
//           RAM and parks at its halt loop)
// The core's local interrupt block (0x0200_0000) is serviced inside
// the core's platform bridge and never reaches this AXI port; any
// stray access here reads 0 / ignores writes, like every other
// unmapped address. timeTick ticks 1:1 with the clock in the native
// configuration (TIME_TICK_CYCLES=1, clockHz == timebaseHz), so it
// is tied high; meip is tied off (no external interrupt sources).
//
// The core presents ONE AXI master (64-bit data, 40-bit address,
// 1-bit ID) out of its CHI SNF bridge. This slave is single
// outstanding per channel pair (the bridge tolerates the
// backpressure), supports INCR bursts with per-beat strobe writes,
// and answers OKAY to everything: the verified firmware run issues
// no exclusive transactions on this port (LR/SC and atomics are
// resolved inside the fabric/caches).
module soc (
  input  logic        clk,
  input  logic        rst,
  output logic        uart_valid,
  output logic [7:0]  uart_data,
  output logic        done,
  // DMI pass-through (core clock domain, Decoupled req/resp;
  // op: 1 = read, 2 = write). Driven only by the debug harness.
  input  logic        dmi_request_valid,
  output logic        dmi_request_ready,
  input  logic [6:0]  dmi_request_bits_address,
  input  logic [31:0] dmi_request_bits_data,
  input  logic [1:0]  dmi_request_bits_op,
  input  logic        dmi_response_ready,
  output logic        dmi_response_valid,
  output logic [31:0] dmi_response_bits_data,
  output logic [1:0]  dmi_response_bits_status,
  // RAM host port (snapshot/poke while paused; aligned 64-bit
  // word port, byte strobes, absolute addresses; RAM range only,
  // out-of-range reads return 0). Driven only by the debug
  // harness; writes land on a clock edge while we is held.
  input  logic [63:0] dbg_ram_addr,
  input  logic        dbg_ram_we,
  input  logic [7:0]  dbg_ram_wstrb,
  input  logic [63:0] dbg_ram_wdata,
  output logic [63:0] dbg_ram_rdata
);
  wire rst_n = ~rst;

  // DitDahA1 AXI master signals (1-bit ID, 40-bit address).
  logic        aw_ready, aw_valid, aw_id;
  logic [39:0] aw_addr;
  logic [7:0]  aw_len;
  logic [2:0]  aw_size;
  logic [1:0]  aw_burst;
  logic        aw_lock;
  logic [3:0]  aw_cache;
  logic [2:0]  aw_prot;
  logic [3:0]  aw_qos, aw_region;
  logic        w_ready, w_valid, w_last;
  logic [63:0] w_data;
  logic [7:0]  w_strb;
  logic        b_ready, b_valid, b_id;
  logic [1:0]  b_resp;
  logic        ar_ready, ar_valid, ar_id;
  logic [39:0] ar_addr;
  logic [7:0]  ar_len;
  logic [2:0]  ar_size;
  logic [1:0]  ar_burst;
  logic        ar_lock;
  logic [3:0]  ar_cache;
  logic [2:0]  ar_prot;
  logic [3:0]  ar_qos, ar_region;
  logic        r_ready, r_valid, r_id, r_last;
  logic [63:0] r_data;
  logic [1:0]  r_resp;

  DitDahA1 dut (
    .clock_clock(clk), .reset_reset(rst),
    .dmi_request_valid(dmi_request_valid),
    .dmi_request_ready(dmi_request_ready),
    .dmi_request_bits_address(dmi_request_bits_address),
    .dmi_request_bits_data(dmi_request_bits_data),
    .dmi_request_bits_op(dmi_request_bits_op),
    .dmi_response_ready(dmi_response_ready),
    .dmi_response_valid(dmi_response_valid),
    .dmi_response_bits_data(dmi_response_bits_data),
    .dmi_response_bits_status(dmi_response_bits_status),
    // Debug resets come from the DM itself (ndmreset); the
    // platform system-reset request port is unused here.
    .systemReset_req(1'b0), .systemResetActive_active(),
    .timeTick_tick(1'b1), .meip_lines(2'b0),
    .axi_aw_ready(aw_ready), .axi_aw_valid(aw_valid),
    .axi_aw_bits_id(aw_id), .axi_aw_bits_addr(aw_addr),
    .axi_aw_bits_len(aw_len), .axi_aw_bits_size(aw_size),
    .axi_aw_bits_burst(aw_burst), .axi_aw_bits_lock(aw_lock),
    .axi_aw_bits_cache(aw_cache), .axi_aw_bits_prot(aw_prot),
    .axi_aw_bits_qos(aw_qos), .axi_aw_bits_region(aw_region),
    .axi_w_ready(w_ready), .axi_w_valid(w_valid),
    .axi_w_bits_data(w_data), .axi_w_bits_strb(w_strb),
    .axi_w_bits_last(w_last),
    .axi_b_ready(b_ready), .axi_b_valid(b_valid),
    .axi_b_bits_id(b_id), .axi_b_bits_resp(b_resp),
    .axi_ar_ready(ar_ready), .axi_ar_valid(ar_valid),
    .axi_ar_bits_id(ar_id), .axi_ar_bits_addr(ar_addr),
    .axi_ar_bits_len(ar_len), .axi_ar_bits_size(ar_size),
    .axi_ar_bits_burst(ar_burst), .axi_ar_bits_lock(ar_lock),
    .axi_ar_bits_cache(ar_cache), .axi_ar_bits_prot(ar_prot),
    .axi_ar_bits_qos(ar_qos), .axi_ar_bits_region(ar_region),
    .axi_r_ready(r_ready), .axi_r_valid(r_valid),
    .axi_r_bits_id(r_id), .axi_r_bits_data(r_data),
    .axi_r_bits_resp(r_resp), .axi_r_bits_last(r_last),
    .status_trap(), .status_busy(), .status_sleep()
  );

  // RAM 1 MiB, 64-bit words
  logic [63:0] ram [0:131071];
  initial begin
    $readmemh("firmware64.hex", ram);
  end

  function automatic logic [63:0] read64(input logic [63:0] addr);
    if (addr >= 64'h8000_0000 && addr < 64'h8010_0000)
      return ram[(addr - 64'h8000_0000) >> 3];
    else
      return 64'b0;
  endfunction

  // Debug host RAM read (combinational; low 3 address bits
  // ignored, the harness always presents an aligned word).
  always_comb begin
    if (dbg_ram_addr >= 64'h8000_0000 && dbg_ram_addr < 64'h8010_0000)
      dbg_ram_rdata = ram[(dbg_ram_addr - 64'h8000_0000) >> 3];
    else
      dbg_ram_rdata = 64'b0;
  end

  // AXI read channel: single outstanding, INCR bursts
  typedef enum logic [1:0] {R_IDLE, R_BURST} rstate_e;
  rstate_e rstate = R_IDLE;
  logic [63:0] r_addr;
  logic [8:0]  r_left;
  logic        r_id_r;
  logic [2:0]  r_size;
  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      rstate <= R_IDLE;
      r_valid <= 0;
      ar_ready <= 1;
    end else begin
      case (rstate)
        R_IDLE: begin
          r_valid <= 0;
          ar_ready <= 1;
          if (ar_valid && ar_ready) begin
            r_addr <= {24'b0, ar_addr};
            r_left <= {1'b0, ar_len};
            r_id_r <= ar_id;
            r_size <= ar_size;
            ar_ready <= 0;
            rstate <= R_BURST;
          end
        end
        R_BURST: begin
          if (!r_valid || r_ready) begin
            r_valid <= 1;
            r_id    <= r_id_r;
            r_data  <= read64(r_addr & ~64'h7);
            r_resp  <= 2'b00; // OKAY
            r_last  <= (r_left == 0);
            if (r_valid && r_ready) begin
              if (r_left == 0) begin
                r_valid <= 0;
                ar_ready <= 1;
                rstate <= R_IDLE;
              end else begin
                r_left <= r_left - 1;
                r_addr <= r_addr + (64'd1 << r_size);
                r_data <= read64((r_addr + (64'd1 << r_size)) & ~64'h7);
                r_last <= (r_left == 1);
              end
            end
          end
        end
      endcase
    end
  end

  // Console byte FIFO: drain one byte per cycle to the harness.
  // The firmware stores one character per 4-byte word store, the
  // character in the slot's low byte; capture exactly that byte
  // (the beat's byte lane whose address is 4-aligned) so the zero
  // padding bytes of each word store never reach the console.
  // line_seen[h] records hart h's terminating newline.
  logic [7:0] uart_fifo [0:63];
  logic [5:0] uart_head = 6'd0;
  logic [5:0] uart_tail = 6'd0;
  logic [6:0] uart_count = 7'd0;
  logic [1:0] line_seen = 2'b0;

  // AXI write channel: single outstanding, INCR bursts, AW then W
  typedef enum logic [1:0] {W_IDLE, W_DATA, W_RESP} wstate_e;
  wstate_e wstate = W_IDLE;
  logic [63:0] w_addr;
  logic        w_id_r;
  logic [2:0]  w_size;
  always_ff @(posedge clk or negedge rst_n) begin
    logic [6:0] uart_pushes;
    uart_pushes = 7'd0;
    if (!rst_n) begin
      wstate <= W_IDLE;
      done <= 1'b0; uart_valid <= 1'b0;
      uart_head <= 6'd0; uart_tail <= 6'd0; uart_count <= 7'd0;
      line_seen <= 2'b0;
      aw_ready <= 1;
      w_ready  <= 0;
      b_valid  <= 0;
    end else begin
      // Drain one queued console byte per cycle.
      uart_valid <= 1'b0;
      if (uart_count != 7'd0) begin
        uart_valid <= 1'b1;
        uart_data <= uart_fifo[uart_head];
        uart_head <= uart_head + 6'd1;
      end
      // Both harts printed their line and every queued byte has
      // been emitted: the run is complete.
      if (line_seen == 2'b11 && uart_count == 7'd0)
        done <= 1'b1;
      case (wstate)
        W_IDLE: begin
          b_valid <= 0;
          aw_ready <= 1;
          w_ready <= 0;
          if (aw_valid && aw_ready) begin
            w_addr <= {24'b0, aw_addr};
            w_id_r <= aw_id;
            w_size <= aw_size;
            aw_ready <= 0;
            w_ready <= 1;
            wstate <= W_DATA;
          end
        end
        W_DATA: begin
          if (w_valid && w_ready) begin
            // apply write beat
            if (w_addr >= 64'h8000_0000 && w_addr < 64'h8010_0000) begin
              for (int i = 0; i < 8; i++)
                if (w_strb[i])
                  ram[(w_addr - 64'h8000_0000) >> 3][i*8 +: 8] <= w_data[i*8 +: 8];
            end else if (w_addr >= 64'h1000_0000 && w_addr < 64'h1000_0008) begin
              // Console slots: one char per word store, in the
              // strobed byte lane at the 4-aligned slot address
              // (byte address = beat base (w_addr & ~7) + lane;
              // hart = byte address bit 2).
              for (int i = 0; i < 8; i++) begin
                if (w_strb[i] && (((w_addr & ~64'h7) + i) & 64'h3) == 64'h0) begin
                  uart_fifo[uart_tail + uart_pushes[5:0]] <=
                    w_data[i*8 +: 8];
                  uart_pushes = uart_pushes + 7'd1;
                  if (w_data[i*8 +: 8] == 8'h0a)
                    line_seen[(((w_addr & ~64'h7) + i) >> 2) & 64'h1] <= 1'b1;
                end
              end
            end else if (w_addr >= 64'h2000_0000 && w_addr < 64'h2000_0040) begin
              done <= 1'b1;
            end
            w_addr <= w_addr + (64'd1 << w_size);
            if (w_last) begin
              w_ready <= 0;
              b_valid <= 1;
              b_id <= w_id_r;
              b_resp <= 2'b00; // OKAY
              wstate <= W_RESP;
            end
          end
        end
        W_RESP: begin
          if (b_ready) begin
            b_valid <= 0;
            aw_ready <= 1;
            wstate <= W_IDLE;
          end
        end
      endcase
      // Debug host RAM write, in this block so ram keeps a single
      // driver. Applied on the clock edge while the debug harness
      // holds dbg_ram_we during a frozen pause; on a same-cycle
      // AXI write to the same byte the host write wins (later NBA),
      // which cannot happen while the harts are DM-halted.
      if (dbg_ram_we && dbg_ram_addr >= 64'h8000_0000 &&
          dbg_ram_addr < 64'h8010_0000) begin
        for (int i = 0; i < 8; i++)
          if (dbg_ram_wstrb[i])
            ram[(dbg_ram_addr - 64'h8000_0000) >> 3][i*8 +: 8] <=
              dbg_ram_wdata[i*8 +: 8];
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
