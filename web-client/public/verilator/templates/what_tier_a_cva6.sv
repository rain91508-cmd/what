// WHAT Tier A generic SoC wrapper: CVA6 (phase 2).
// Contract ports (docs/verilator-backend.md): clk/rst in,
// uart_valid/uart_data/done out. RAM 1 MiB at 0x8000_0000
// (firmware64.hex loaded with $readmemh from the sim preopen at run
// time; boot_addr = RAM base = ELF entry by contract), UART write-only
// at 0x1000_0000, done at 0x2000_0000, debug ROM park loop at 0x800
// (debug_req tied off in simulate; debug is phase 4). The cva6 core
// sources and config package are project files; this template is the
// AXI RAM/UART/done shell around them.
module soc (
  input  logic       clk,
  input  logic       rst,
  output logic       uart_valid,
  output logic [7:0] uart_data,
  output logic       done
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
    .debug_req_i(1'b0),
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
    // ROM @0x800: word index 256: park loop: jal x0,0  (0x0000006f) + nop
    rom[256] = 64'h000000130000006f;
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
