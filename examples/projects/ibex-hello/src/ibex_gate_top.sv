// Gate synthesis wrapper for Ibex. Upstream RTL licenses are retained in ibex-core/.
module ibex_gate_top(
 input logic clk_i,input logic rst_ni,
 output logic instr_req_o, output logic [31:0] instr_addr_o,input logic instr_gnt_i,input logic instr_rvalid_i,input logic [31:0] instr_rdata_i,
 output logic data_req_o, output logic data_we_o, output logic [3:0] data_be_o, output logic [31:0] data_addr_o, output logic [31:0] data_wdata_o,input logic data_gnt_i,input logic data_rvalid_i,input logic [31:0] data_rdata_i);
 logic unused_intg; logic [6:0] unused_wintg; logic [31:0] unused_addr; logic unused_bit;
 ibex_top #(.BaseIsa(ibex_pkg::BaseIsaRV32I),.RV32M(ibex_pkg::RV32MNone),.RV32B(ibex_pkg::RV32BNone),.RV32ZC(ibex_pkg::RV32Zca),.RegFile(ibex_pkg::RegFileFF),.PMPEnable(1'b0),.DbgTriggerEn(1'b0),.DmHaltAddr(32'h40000800),.DmExceptionAddr(32'h40000808)) u_core(
 .clk_i(clk_i),.rst_ni(rst_ni),.test_en_i(1'b0),.ram_cfg_icache_tag_i('0),.ram_cfg_icache_data_i('0),
 .cheriot_enable_i(ibex_pkg::IbexMuBiOff),.cheriot_enable_shadow_i(ibex_pkg::IbexMuBiOff),.cheriot_enable_cmp_i(ibex_pkg::IbexMuBiOff),.hart_id_i('0),.boot_addr_i('0),.trvk_heap_base_addr_i('0),
 .instr_req_o(instr_req_o),.instr_gnt_i(instr_gnt_i),.instr_rvalid_i(instr_rvalid_i),.instr_addr_o(instr_addr_o),.instr_rdata_i(instr_rdata_i),.instr_rdata_intg_i('0),.instr_err_i(1'b0),
 .data_req_o(data_req_o),.data_gnt_i(data_gnt_i),.data_rvalid_i(data_rvalid_i),.data_we_o(data_we_o),.data_be_o(data_be_o),.data_addr_o(data_addr_o),.data_wdata_o(data_wdata_o),.data_wdata_intg_o(unused_wintg),.data_tag_o(unused_bit),.data_rdata_i(data_rdata_i),.data_rdata_intg_i('0),.data_tag_i(ibex_pkg::IbexMuBiOff),.data_err_i(1'b0),
 .trvk_revbm_req_o(),.trvk_revbm_gnt_i(1'b0),.trvk_revbm_rvalid_i(1'b0),.trvk_revbm_addr_o(unused_addr),.trvk_revbm_rdata_i('0),.trvk_revbm_rdata_intg_i('0),.trvk_revbm_err_i(1'b0),
 .irq_software_i(1'b0),.irq_timer_i(1'b0),.irq_external_i(1'b0),.irq_fast_i('0),.irq_nm_i(1'b0),.scramble_key_valid_i(1'b0),.scramble_key_i('0),.scramble_nonce_i('0),.scramble_req_o(),.debug_req_i(1'b0),.crash_dump_o(),.double_fault_seen_o(),.fetch_enable_i(ibex_pkg::IbexMuBiOn),.mcounteren_writable_i(ibex_pkg::IbexMuBiOn),.alert_minor_o(),.alert_major_internal_o(),.alert_major_bus_o(),.core_sleep_o(),.scan_rst_ni(rst_ni),.lockstep_cmp_en_o(),.data_req_shadow_o(),.data_we_shadow_o(),.data_be_shadow_o(),.data_addr_shadow_o(),.data_wdata_intg_shadow_o(),.instr_req_shadow_o(),.instr_addr_shadow_o(),.trvk_revbm_req_shadow_o(),.trvk_revbm_addr_shadow_o());
endmodule
