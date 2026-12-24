//! ratchet-picorv32 demo: PicoRV32 converted to ratchet CL
//! components, with an equivalent testbench component.
//!
//! The CPU is a cycle-faithful transliteration of the WHAT
//! picorv32-hello RTL (`picorv32.v`) at that demo's configuration:
//! ENABLE_MUL=1, ENABLE_DIV=1 (slow PCPI mul/div), COMPRESSED_ISA=0,
//! CATCH_MISALIGN=1, CATCH_ILLINSN=1, ENABLE_COUNTERS64=1,
//! ENABLE_REGS_DUALPORT=1, TWO_STAGE_SHIFT=1, BARREL_SHIFTER=0,
//! TWO_CYCLE_ALU/COMPARE=0, PROGADDR_RESET=0, STACKADDR=0x0002_0000,
//! no IRQ, no debug shim. Every RTL register is a field of
//! `CpuState`; the `#[once]` action computes the next state exactly
//! as the RTL always blocks do (decoder, memory interface, main
//! FSM, PCPI mul/div), reading only current state plus the
//! testbench's registered mem_ready/mem_rdata/resetn.
//!
//! The testbench mirrors `soc_tb.v`: 128 KB RAM at 0 (firmware
//! loaded from build/firmware.hex, built from the same hello.c by
//! riscv-clang + elf2hex), write-only UART at 0x1000_0000, done register
//! at 0x2000_0000, reset held for 10 cycles, 200000-cycle watchdog,
//! trap watcher. The debug ROM / dbg_* wiring of soc_tb is omitted
//! (the ratchet backend has no Debug support).
//!
//! Writes build/design.kdb + build/dump.fst for WHAT hierarchy /
//! waveform adoption. With `--trace` (native runs) it also prints
//! one line per cycle for trace comparison against the RTL.
//!
//! Note: the ratchet driver check is not run in the browser
//! (syntactic checks only); the driver stays native/CI.

use ratchet::{bind, Caller, CompHandle, Pending, Sim};
use ratchet::{cl_component, cl_impl, ClTrace};

// cpu_state encodings, identical to the RTL localparams.
const ST_TRAP: u8 = 0b1000_0000;
const ST_FETCH: u8 = 0b0100_0000;
const ST_LD_RS1: u8 = 0b0010_0000;
const ST_LD_RS2: u8 = 0b0001_0000;
const ST_EXEC: u8 = 0b0000_1000;
const ST_SHIFT: u8 = 0b0000_0100;
const ST_STMEM: u8 = 0b0000_0010;
const ST_LDMEM: u8 = 0b0000_0001;

const STACKADDR: u32 = 0x0002_0000;
const RAM_WORDS: usize = 32768; // 128 KB

#[ratchet::cl_pure]
pub mod pure {
    pub fn sext(v: u32, bits: u32) -> u32 {
        let shift = 32 - bits;
        (((v << shift) as i32) >> shift) as u32
    }
}

// ============================ CPU state ============================
// One field per RTL register (picorv32 + pcpi_mul + pcpi_div at the
// demo configuration). fields are the current cycle, `next_state` the next;
// the once action transliterates the RTL always blocks.

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct CpuState {
    pub trap: bool,
    pub count_cycle: u64,
    pub count_instr: u64,
    pub reg_pc: u32,
    pub reg_next_pc: u32,
    pub reg_op1: u32,
    pub reg_op2: u32,
    pub reg_out: u32,
    pub reg_sh: u8,
    pub next_insn_opcode: u32,
    pub cpuregs: [u32; 32],
    pub mem_valid: bool,
    pub mem_instr: bool,
    pub mem_addr: u32,
    pub mem_wdata: u32,
    pub mem_wstrb: u8,
    pub mem_state: u8,
    pub mem_wordsize: u8,
    pub mem_rdata_q: u32,
    pub mem_do_prefetch: bool,
    pub mem_do_rinst: bool,
    pub mem_do_rdata: bool,
    pub mem_do_wdata: bool,
    pub decoded_rd: u8,
    pub decoded_rs1: u8,
    pub decoded_rs2: u8,
    pub decoded_imm: u32,
    pub decoded_imm_j: u32,
    pub decoder_trigger: bool,
    pub decoder_trigger_q: bool,
    pub decoder_pseudo_trigger: bool,
    pub decoder_pseudo_trigger_q: bool,
    pub instr_lui: bool,
    pub instr_auipc: bool,
    pub instr_jal: bool,
    pub instr_jalr: bool,
    pub instr_beq: bool,
    pub instr_bne: bool,
    pub instr_blt: bool,
    pub instr_bge: bool,
    pub instr_bltu: bool,
    pub instr_bgeu: bool,
    pub instr_lb: bool,
    pub instr_lh: bool,
    pub instr_lw: bool,
    pub instr_lbu: bool,
    pub instr_lhu: bool,
    pub instr_sb: bool,
    pub instr_sh: bool,
    pub instr_sw: bool,
    pub instr_addi: bool,
    pub instr_slti: bool,
    pub instr_sltiu: bool,
    pub instr_xori: bool,
    pub instr_ori: bool,
    pub instr_andi: bool,
    pub instr_slli: bool,
    pub instr_srli: bool,
    pub instr_srai: bool,
    pub instr_add: bool,
    pub instr_sub: bool,
    pub instr_sll: bool,
    pub instr_slt: bool,
    pub instr_sltu: bool,
    pub instr_xor: bool,
    pub instr_srl: bool,
    pub instr_sra: bool,
    pub instr_or: bool,
    pub instr_and: bool,
    pub instr_rdcycle: bool,
    pub instr_rdcycleh: bool,
    pub instr_rdinstr: bool,
    pub instr_rdinstrh: bool,
    pub instr_ecall_ebreak: bool,
    pub instr_fence: bool,
    pub instr_csr: bool,
    pub instr_dret: bool,
    pub is_lui_auipc_jal: bool,
    pub is_lb_lh_lw_lbu_lhu: bool,
    pub is_slli_srli_srai: bool,
    pub is_jalr_addi_slti_sltiu_xori_ori_andi: bool,
    pub is_sb_sh_sw: bool,
    pub is_sll_srl_sra: bool,
    pub is_lui_auipc_jal_jalr_addi_add_sub: bool,
    pub is_slti_blt_slt: bool,
    pub is_sltiu_bltu_sltu: bool,
    pub is_beq_bne_blt_bge_bltu_bgeu: bool,
    pub is_lbu_lhu_lw: bool,
    pub is_alu_reg_imm: bool,
    pub is_alu_reg_reg: bool,
    pub is_compare: bool,
    pub cpu_state: u8,
    pub latched_store: bool,
    pub latched_stalu: bool,
    pub latched_branch: bool,
    pub latched_is_lu: bool,
    pub latched_is_lh: bool,
    pub latched_is_lb: bool,
    pub latched_rd: u8,
    pub alu_out_q: u32,
    pub alu_out_0_q: bool,
    pub pcpi_valid: bool,
    pub pcpi_insn: u32,
    pub pcpi_timeout_counter: u8,
    pub pcpi_timeout: bool,
    pub mul_instr_mul: bool,
    pub mul_instr_mulh: bool,
    pub mul_instr_mulhsu: bool,
    pub mul_instr_mulhu: bool,
    pub mul_wait: bool,
    pub mul_wait_q: bool,
    pub mul_rs1: u64,
    pub mul_rs2: u64,
    pub mul_rd: u64,
    pub mul_rdx: u64,
    pub mul_counter: u8,
    pub mul_waiting: bool,
    pub mul_finish: bool,
    pub mul_wr: bool,
    pub mul_ready: bool,
    pub mul_out: u32,
    pub div_instr_div: bool,
    pub div_instr_divu: bool,
    pub div_instr_rem: bool,
    pub div_instr_remu: bool,
    pub div_wait: bool,
    pub div_wait_q: bool,
    pub div_dividend: u32,
    pub div_divisor: u64,
    pub div_quotient: u32,
    pub div_quotient_msk: u32,
    pub div_running: bool,
    pub div_outsign: bool,
    pub div_wr: bool,
    pub div_ready: bool,
    pub div_out: u32,
}

impl CpuState {
    pub const fn zero() -> Self {
        CpuState {
            trap: false, count_cycle: 0, count_instr: 0,
            reg_pc: 0, reg_next_pc: 0, reg_op1: 0, reg_op2: 0,
            reg_out: 0, reg_sh: 0, next_insn_opcode: 0,
            cpuregs: [0; 32],
            mem_valid: false, mem_instr: false, mem_addr: 0,
            mem_wdata: 0, mem_wstrb: 0, mem_state: 0,
            mem_wordsize: 0, mem_rdata_q: 0,
            mem_do_prefetch: false, mem_do_rinst: false,
            mem_do_rdata: false, mem_do_wdata: false,
            decoded_rd: 0, decoded_rs1: 0, decoded_rs2: 0,
            decoded_imm: 0, decoded_imm_j: 0,
            decoder_trigger: false, decoder_trigger_q: false,
            decoder_pseudo_trigger: false,
            decoder_pseudo_trigger_q: false,
            instr_lui: false, instr_auipc: false, instr_jal: false,
            instr_jalr: false, instr_beq: false, instr_bne: false,
            instr_blt: false, instr_bge: false, instr_bltu: false,
            instr_bgeu: false, instr_lb: false, instr_lh: false,
            instr_lw: false, instr_lbu: false, instr_lhu: false,
            instr_sb: false, instr_sh: false, instr_sw: false,
            instr_addi: false, instr_slti: false,
            instr_sltiu: false, instr_xori: false, instr_ori: false,
            instr_andi: false, instr_slli: false, instr_srli: false,
            instr_srai: false, instr_add: false, instr_sub: false,
            instr_sll: false, instr_slt: false, instr_sltu: false,
            instr_xor: false, instr_srl: false, instr_sra: false,
            instr_or: false, instr_and: false,
            instr_rdcycle: false, instr_rdcycleh: false,
            instr_rdinstr: false, instr_rdinstrh: false,
            instr_ecall_ebreak: false, instr_fence: false,
            instr_csr: false, instr_dret: false,
            is_lui_auipc_jal: false, is_lb_lh_lw_lbu_lhu: false,
            is_slli_srli_srai: false,
            is_jalr_addi_slti_sltiu_xori_ori_andi: false,
            is_sb_sh_sw: false, is_sll_srl_sra: false,
            is_lui_auipc_jal_jalr_addi_add_sub: false,
            is_slti_blt_slt: false, is_sltiu_bltu_sltu: false,
            is_beq_bne_blt_bge_bltu_bgeu: false,
            is_lbu_lhu_lw: false, is_alu_reg_imm: false,
            is_alu_reg_reg: false, is_compare: false,
            cpu_state: ST_FETCH,
            latched_store: false, latched_stalu: false,
            latched_branch: false, latched_is_lu: false,
            latched_is_lh: false, latched_is_lb: false,
            latched_rd: 0, alu_out_q: 0, alu_out_0_q: false,
            pcpi_valid: false, pcpi_insn: 0,
            pcpi_timeout_counter: 0, pcpi_timeout: false,
            mul_instr_mul: false, mul_instr_mulh: false,
            mul_instr_mulhsu: false, mul_instr_mulhu: false,
            mul_wait: false, mul_wait_q: false,
            mul_rs1: 0, mul_rs2: 0, mul_rd: 0, mul_rdx: 0,
            mul_counter: 0, mul_waiting: true, mul_finish: false,
            mul_wr: false, mul_ready: false, mul_out: 0,
            div_instr_div: false, div_instr_divu: false,
            div_instr_rem: false, div_instr_remu: false,
            div_wait: false, div_wait_q: false,
            div_dividend: 0, div_divisor: 0, div_quotient: 0,
            div_quotient_msk: 0, div_running: false,
            div_outsign: false, div_wr: false, div_ready: false,
            div_out: 0,
        }
    }
}

// Memory interface between cpu and testbench, sampled once per
// cycle: the cpu presents its registered mem_* outputs, the
// testbench returns its registered mem_ready/mem_rdata/resetn and
// latches the request for its commit (the RTL clock edge).
#[derive(Clone, Copy, Debug, ClTrace)]
pub struct MemReq {
    pub valid: bool,
    pub instr: bool,
    pub addr: u32,
    pub wdata: u32,
    pub wstrb: u8,
}

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct MemResp {
    pub resetn: bool,
    pub ready: bool,
    pub rdata: u32,
}

// ============================ CPU ============================

#[cl_component]
pub struct Picorv32CL {
    #[state(default = false)]
    pub trap: bool,
    #[state(default = 0)]
    pub count_cycle: u64,
    #[state(default = 0)]
    pub count_instr: u64,
    #[state(default = 0)]
    pub reg_pc: u32,
    #[state(default = 0)]
    pub reg_next_pc: u32,
    #[state(default = 0)]
    pub reg_op1: u32,
    #[state(default = 0)]
    pub reg_op2: u32,
    #[state(default = 0)]
    pub reg_out: u32,
    #[state(default = 0)]
    pub reg_sh: u8,
    #[state(default = 0)]
    pub next_insn_opcode: u32,
    #[state(default = [0; 32])]
    pub cpuregs: [u32; 32],
    #[state(default = false)]
    pub mem_valid: bool,
    #[state(default = false)]
    pub mem_instr: bool,
    #[state(default = 0)]
    pub mem_addr: u32,
    #[state(default = 0)]
    pub mem_wdata: u32,
    #[state(default = 0)]
    pub mem_wstrb: u8,
    #[state(default = 0)]
    pub mem_state: u8,
    #[state(default = 0)]
    pub mem_wordsize: u8,
    #[state(default = 0)]
    pub mem_rdata_q: u32,
    #[state(default = false)]
    pub mem_do_prefetch: bool,
    #[state(default = false)]
    pub mem_do_rinst: bool,
    #[state(default = false)]
    pub mem_do_rdata: bool,
    #[state(default = false)]
    pub mem_do_wdata: bool,
    #[state(default = 0)]
    pub decoded_rd: u8,
    #[state(default = 0)]
    pub decoded_rs1: u8,
    #[state(default = 0)]
    pub decoded_rs2: u8,
    #[state(default = 0)]
    pub decoded_imm: u32,
    #[state(default = 0)]
    pub decoded_imm_j: u32,
    #[state(default = false)]
    pub decoder_trigger: bool,
    #[state(default = false)]
    pub decoder_trigger_q: bool,
    #[state(default = false)]
    pub decoder_pseudo_trigger: bool,
    #[state(default = false)]
    pub decoder_pseudo_trigger_q: bool,
    #[state(default = false)]
    pub instr_lui: bool,
    #[state(default = false)]
    pub instr_auipc: bool,
    #[state(default = false)]
    pub instr_jal: bool,
    #[state(default = false)]
    pub instr_jalr: bool,
    #[state(default = false)]
    pub instr_beq: bool,
    #[state(default = false)]
    pub instr_bne: bool,
    #[state(default = false)]
    pub instr_blt: bool,
    #[state(default = false)]
    pub instr_bge: bool,
    #[state(default = false)]
    pub instr_bltu: bool,
    #[state(default = false)]
    pub instr_bgeu: bool,
    #[state(default = false)]
    pub instr_lb: bool,
    #[state(default = false)]
    pub instr_lh: bool,
    #[state(default = false)]
    pub instr_lw: bool,
    #[state(default = false)]
    pub instr_lbu: bool,
    #[state(default = false)]
    pub instr_lhu: bool,
    #[state(default = false)]
    pub instr_sb: bool,
    #[state(default = false)]
    pub instr_sh: bool,
    #[state(default = false)]
    pub instr_sw: bool,
    #[state(default = false)]
    pub instr_addi: bool,
    #[state(default = false)]
    pub instr_slti: bool,
    #[state(default = false)]
    pub instr_sltiu: bool,
    #[state(default = false)]
    pub instr_xori: bool,
    #[state(default = false)]
    pub instr_ori: bool,
    #[state(default = false)]
    pub instr_andi: bool,
    #[state(default = false)]
    pub instr_slli: bool,
    #[state(default = false)]
    pub instr_srli: bool,
    #[state(default = false)]
    pub instr_srai: bool,
    #[state(default = false)]
    pub instr_add: bool,
    #[state(default = false)]
    pub instr_sub: bool,
    #[state(default = false)]
    pub instr_sll: bool,
    #[state(default = false)]
    pub instr_slt: bool,
    #[state(default = false)]
    pub instr_sltu: bool,
    #[state(default = false)]
    pub instr_xor: bool,
    #[state(default = false)]
    pub instr_srl: bool,
    #[state(default = false)]
    pub instr_sra: bool,
    #[state(default = false)]
    pub instr_or: bool,
    #[state(default = false)]
    pub instr_and: bool,
    #[state(default = false)]
    pub instr_rdcycle: bool,
    #[state(default = false)]
    pub instr_rdcycleh: bool,
    #[state(default = false)]
    pub instr_rdinstr: bool,
    #[state(default = false)]
    pub instr_rdinstrh: bool,
    #[state(default = false)]
    pub instr_ecall_ebreak: bool,
    #[state(default = false)]
    pub instr_fence: bool,
    #[state(default = false)]
    pub instr_csr: bool,
    #[state(default = false)]
    pub instr_dret: bool,
    #[state(default = false)]
    pub is_lui_auipc_jal: bool,
    #[state(default = false)]
    pub is_lb_lh_lw_lbu_lhu: bool,
    #[state(default = false)]
    pub is_slli_srli_srai: bool,
    #[state(default = false)]
    pub is_jalr_addi_slti_sltiu_xori_ori_andi: bool,
    #[state(default = false)]
    pub is_sb_sh_sw: bool,
    #[state(default = false)]
    pub is_sll_srl_sra: bool,
    #[state(default = false)]
    pub is_lui_auipc_jal_jalr_addi_add_sub: bool,
    #[state(default = false)]
    pub is_slti_blt_slt: bool,
    #[state(default = false)]
    pub is_sltiu_bltu_sltu: bool,
    #[state(default = false)]
    pub is_beq_bne_blt_bge_bltu_bgeu: bool,
    #[state(default = false)]
    pub is_lbu_lhu_lw: bool,
    #[state(default = false)]
    pub is_alu_reg_imm: bool,
    #[state(default = false)]
    pub is_alu_reg_reg: bool,
    #[state(default = false)]
    pub is_compare: bool,
    #[state(default = ST_FETCH)]
    pub cpu_state: u8,
    #[state(default = false)]
    pub latched_store: bool,
    #[state(default = false)]
    pub latched_stalu: bool,
    #[state(default = false)]
    pub latched_branch: bool,
    #[state(default = false)]
    pub latched_is_lu: bool,
    #[state(default = false)]
    pub latched_is_lh: bool,
    #[state(default = false)]
    pub latched_is_lb: bool,
    #[state(default = 0)]
    pub latched_rd: u8,
    #[state(default = 0)]
    pub alu_out_q: u32,
    #[state(default = false)]
    pub alu_out_0_q: bool,
    #[state(default = false)]
    pub pcpi_valid: bool,
    #[state(default = 0)]
    pub pcpi_insn: u32,
    #[state(default = 0)]
    pub pcpi_timeout_counter: u8,
    #[state(default = false)]
    pub pcpi_timeout: bool,
    #[state(default = false)]
    pub mul_instr_mul: bool,
    #[state(default = false)]
    pub mul_instr_mulh: bool,
    #[state(default = false)]
    pub mul_instr_mulhsu: bool,
    #[state(default = false)]
    pub mul_instr_mulhu: bool,
    #[state(default = false)]
    pub mul_wait: bool,
    #[state(default = false)]
    pub mul_wait_q: bool,
    #[state(default = 0)]
    pub mul_rs1: u64,
    #[state(default = 0)]
    pub mul_rs2: u64,
    #[state(default = 0)]
    pub mul_rd: u64,
    #[state(default = 0)]
    pub mul_rdx: u64,
    #[state(default = 0)]
    pub mul_counter: u8,
    #[state(default = true)]
    pub mul_waiting: bool,
    #[state(default = false)]
    pub mul_finish: bool,
    #[state(default = false)]
    pub mul_wr: bool,
    #[state(default = false)]
    pub mul_ready: bool,
    #[state(default = 0)]
    pub mul_out: u32,
    #[state(default = false)]
    pub div_instr_div: bool,
    #[state(default = false)]
    pub div_instr_divu: bool,
    #[state(default = false)]
    pub div_instr_rem: bool,
    #[state(default = false)]
    pub div_instr_remu: bool,
    #[state(default = false)]
    pub div_wait: bool,
    #[state(default = false)]
    pub div_wait_q: bool,
    #[state(default = 0)]
    pub div_dividend: u32,
    #[state(default = 0)]
    pub div_divisor: u64,
    #[state(default = 0)]
    pub div_quotient: u32,
    #[state(default = 0)]
    pub div_quotient_msk: u32,
    #[state(default = false)]
    pub div_running: bool,
    #[state(default = false)]
    pub div_outsign: bool,
    #[state(default = false)]
    pub div_wr: bool,
    #[state(default = false)]
    pub div_ready: bool,
    #[state(default = 0)]
    pub div_out: u32,
    #[pending]
    pub next_state: Pending<CpuState>,
    #[caller]
    pub mem: Caller<MemReq, MemResp>,
}

impl Picorv32CL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl Picorv32CL {
    #[once]
    pub fn up_cpu(&mut self) {
        let s = CpuState {
            trap: self.trap,
            count_cycle: self.count_cycle,
            count_instr: self.count_instr,
            reg_pc: self.reg_pc,
            reg_next_pc: self.reg_next_pc,
            reg_op1: self.reg_op1,
            reg_op2: self.reg_op2,
            reg_out: self.reg_out,
            reg_sh: self.reg_sh,
            next_insn_opcode: self.next_insn_opcode,
            cpuregs: self.cpuregs,
            mem_valid: self.mem_valid,
            mem_instr: self.mem_instr,
            mem_addr: self.mem_addr,
            mem_wdata: self.mem_wdata,
            mem_wstrb: self.mem_wstrb,
            mem_state: self.mem_state,
            mem_wordsize: self.mem_wordsize,
            mem_rdata_q: self.mem_rdata_q,
            mem_do_prefetch: self.mem_do_prefetch,
            mem_do_rinst: self.mem_do_rinst,
            mem_do_rdata: self.mem_do_rdata,
            mem_do_wdata: self.mem_do_wdata,
            decoded_rd: self.decoded_rd,
            decoded_rs1: self.decoded_rs1,
            decoded_rs2: self.decoded_rs2,
            decoded_imm: self.decoded_imm,
            decoded_imm_j: self.decoded_imm_j,
            decoder_trigger: self.decoder_trigger,
            decoder_trigger_q: self.decoder_trigger_q,
            decoder_pseudo_trigger: self.decoder_pseudo_trigger,
            decoder_pseudo_trigger_q: self.decoder_pseudo_trigger_q,
            instr_lui: self.instr_lui,
            instr_auipc: self.instr_auipc,
            instr_jal: self.instr_jal,
            instr_jalr: self.instr_jalr,
            instr_beq: self.instr_beq,
            instr_bne: self.instr_bne,
            instr_blt: self.instr_blt,
            instr_bge: self.instr_bge,
            instr_bltu: self.instr_bltu,
            instr_bgeu: self.instr_bgeu,
            instr_lb: self.instr_lb,
            instr_lh: self.instr_lh,
            instr_lw: self.instr_lw,
            instr_lbu: self.instr_lbu,
            instr_lhu: self.instr_lhu,
            instr_sb: self.instr_sb,
            instr_sh: self.instr_sh,
            instr_sw: self.instr_sw,
            instr_addi: self.instr_addi,
            instr_slti: self.instr_slti,
            instr_sltiu: self.instr_sltiu,
            instr_xori: self.instr_xori,
            instr_ori: self.instr_ori,
            instr_andi: self.instr_andi,
            instr_slli: self.instr_slli,
            instr_srli: self.instr_srli,
            instr_srai: self.instr_srai,
            instr_add: self.instr_add,
            instr_sub: self.instr_sub,
            instr_sll: self.instr_sll,
            instr_slt: self.instr_slt,
            instr_sltu: self.instr_sltu,
            instr_xor: self.instr_xor,
            instr_srl: self.instr_srl,
            instr_sra: self.instr_sra,
            instr_or: self.instr_or,
            instr_and: self.instr_and,
            instr_rdcycle: self.instr_rdcycle,
            instr_rdcycleh: self.instr_rdcycleh,
            instr_rdinstr: self.instr_rdinstr,
            instr_rdinstrh: self.instr_rdinstrh,
            instr_ecall_ebreak: self.instr_ecall_ebreak,
            instr_fence: self.instr_fence,
            instr_csr: self.instr_csr,
            instr_dret: self.instr_dret,
            is_lui_auipc_jal: self.is_lui_auipc_jal,
            is_lb_lh_lw_lbu_lhu: self.is_lb_lh_lw_lbu_lhu,
            is_slli_srli_srai: self.is_slli_srli_srai,
            is_jalr_addi_slti_sltiu_xori_ori_andi: self.is_jalr_addi_slti_sltiu_xori_ori_andi,
            is_sb_sh_sw: self.is_sb_sh_sw,
            is_sll_srl_sra: self.is_sll_srl_sra,
            is_lui_auipc_jal_jalr_addi_add_sub: self.is_lui_auipc_jal_jalr_addi_add_sub,
            is_slti_blt_slt: self.is_slti_blt_slt,
            is_sltiu_bltu_sltu: self.is_sltiu_bltu_sltu,
            is_beq_bne_blt_bge_bltu_bgeu: self.is_beq_bne_blt_bge_bltu_bgeu,
            is_lbu_lhu_lw: self.is_lbu_lhu_lw,
            is_alu_reg_imm: self.is_alu_reg_imm,
            is_alu_reg_reg: self.is_alu_reg_reg,
            is_compare: self.is_compare,
            cpu_state: self.cpu_state,
            latched_store: self.latched_store,
            latched_stalu: self.latched_stalu,
            latched_branch: self.latched_branch,
            latched_is_lu: self.latched_is_lu,
            latched_is_lh: self.latched_is_lh,
            latched_is_lb: self.latched_is_lb,
            latched_rd: self.latched_rd,
            alu_out_q: self.alu_out_q,
            alu_out_0_q: self.alu_out_0_q,
            pcpi_valid: self.pcpi_valid,
            pcpi_insn: self.pcpi_insn,
            pcpi_timeout_counter: self.pcpi_timeout_counter,
            pcpi_timeout: self.pcpi_timeout,
            mul_instr_mul: self.mul_instr_mul,
            mul_instr_mulh: self.mul_instr_mulh,
            mul_instr_mulhsu: self.mul_instr_mulhsu,
            mul_instr_mulhu: self.mul_instr_mulhu,
            mul_wait: self.mul_wait,
            mul_wait_q: self.mul_wait_q,
            mul_rs1: self.mul_rs1,
            mul_rs2: self.mul_rs2,
            mul_rd: self.mul_rd,
            mul_rdx: self.mul_rdx,
            mul_counter: self.mul_counter,
            mul_waiting: self.mul_waiting,
            mul_finish: self.mul_finish,
            mul_wr: self.mul_wr,
            mul_ready: self.mul_ready,
            mul_out: self.mul_out,
            div_instr_div: self.div_instr_div,
            div_instr_divu: self.div_instr_divu,
            div_instr_rem: self.div_instr_rem,
            div_instr_remu: self.div_instr_remu,
            div_wait: self.div_wait,
            div_wait_q: self.div_wait_q,
            div_dividend: self.div_dividend,
            div_divisor: self.div_divisor,
            div_quotient: self.div_quotient,
            div_quotient_msk: self.div_quotient_msk,
            div_running: self.div_running,
            div_outsign: self.div_outsign,
            div_wr: self.div_wr,
            div_ready: self.div_ready,
            div_out: self.div_out,
        };
        let req = MemReq {
            valid: s.mem_valid,
            instr: s.mem_instr,
            addr: s.mem_addr,
            wdata: s.mem_wdata,
            wstrb: s.mem_wstrb,
        };
        let resp = self.mem.try_call(req).expect("testbench always accepts");
        let resetn = resp.resetn;
        let mem_ready = resp.ready;
        let mem_rdata = resp.rdata;

        let mut n = s;

        // ---- combinational wires (RTL assign / always @*) ----
        let next_pc = if s.latched_store && s.latched_branch {
            s.reg_out & !1
        } else {
            s.reg_next_pc
        };
        let mem_xfer = s.mem_valid && mem_ready;
        let mem_done = resetn
            && ((mem_xfer
                && s.mem_state != 0
                && (s.mem_do_rinst || s.mem_do_rdata || s.mem_do_wdata))
                || (s.mem_state == 3 && s.mem_do_rinst));
        let mem_rdata_latched = if mem_xfer { mem_rdata } else { s.mem_rdata_q };
        let mem_la_read = resetn
            && s.mem_state == 0
            && (s.mem_do_rinst || s.mem_do_prefetch || s.mem_do_rdata);
        let mem_la_write = resetn && s.mem_state == 0 && s.mem_do_wdata;
        let mem_la_addr = if s.mem_do_prefetch || s.mem_do_rinst {
            next_pc & !3
        } else {
            s.reg_op1 & !3
        };
        let (mem_la_wdata, mem_la_wstrb, mem_rdata_word) = match s.mem_wordsize {
            1 => (
                (s.reg_op2 & 0xffff) | ((s.reg_op2 & 0xffff) << 16),
                if s.reg_op1 & 2 != 0 { 0b1100 } else { 0b0011 },
                if s.reg_op1 & 2 != 0 { mem_rdata >> 16 } else { mem_rdata & 0xffff },
            ),
            2 => (
                (s.reg_op2 & 0xff) * 0x0101_0101,
                1u8 << (s.reg_op1 & 3),
                (mem_rdata >> (8 * (s.reg_op1 & 3))) & 0xff,
            ),
            _ => (s.reg_op2, 0b1111, mem_rdata),
        };
        let instr_trap = !(s.instr_lui
            || s.instr_auipc
            || s.instr_jal
            || s.instr_jalr
            || s.instr_beq
            || s.instr_bne
            || s.instr_blt
            || s.instr_bge
            || s.instr_bltu
            || s.instr_bgeu
            || s.instr_lb
            || s.instr_lh
            || s.instr_lw
            || s.instr_lbu
            || s.instr_lhu
            || s.instr_sb
            || s.instr_sh
            || s.instr_sw
            || s.instr_addi
            || s.instr_slti
            || s.instr_sltiu
            || s.instr_xori
            || s.instr_ori
            || s.instr_andi
            || s.instr_slli
            || s.instr_srli
            || s.instr_srai
            || s.instr_add
            || s.instr_sub
            || s.instr_sll
            || s.instr_slt
            || s.instr_sltu
            || s.instr_xor
            || s.instr_srl
            || s.instr_sra
            || s.instr_or
            || s.instr_and
            || s.instr_rdcycle
            || s.instr_rdcycleh
            || s.instr_rdinstr
            || s.instr_rdinstrh
            || s.instr_fence
            || s.instr_csr
            || s.instr_dret);
        let is_rdcycle = s.instr_rdcycle
            || s.instr_rdcycleh
            || s.instr_rdinstr
            || s.instr_rdinstrh;
        // ALU (BARREL_SHIFTER=0, TWO_CYCLE_*=0: purely combinational)
        let alu_add_sub = if s.instr_sub {
            s.reg_op1.wrapping_sub(s.reg_op2)
        } else {
            s.reg_op1.wrapping_add(s.reg_op2)
        };
        let alu_eq = s.reg_op1 == s.reg_op2;
        let alu_lts = (s.reg_op1 as i32) < (s.reg_op2 as i32);
        let alu_ltu = s.reg_op1 < s.reg_op2;
        let alu_out_0 = if s.instr_beq {
            alu_eq
        } else if s.instr_bne {
            !alu_eq
        } else if s.instr_bge {
            !alu_lts
        } else if s.instr_bgeu {
            !alu_ltu
        } else if s.is_slti_blt_slt {
            alu_lts
        } else if s.is_sltiu_bltu_sltu {
            alu_ltu
        } else {
            false
        };
        let alu_out = if s.is_lui_auipc_jal_jalr_addi_add_sub {
            alu_add_sub
        } else if s.is_compare {
            alu_out_0 as u32
        } else if s.instr_xori || s.instr_xor {
            s.reg_op1 ^ s.reg_op2
        } else if s.instr_ori || s.instr_or {
            s.reg_op1 | s.reg_op2
        } else if s.instr_andi || s.instr_and {
            s.reg_op1 & s.reg_op2
        } else {
            0
        };
        let cpuregs_rs1 = if s.decoded_rs1 != 0 {
            s.cpuregs[s.decoded_rs1 as usize]
        } else {
            0
        };
        let cpuregs_rs2 = if s.decoded_rs2 != 0 {
            s.cpuregs[s.decoded_rs2 as usize]
        } else {
            0
        };
        // PCPI internal mux: mul/div ready wins over external (none).
        let (pcpi_int_wr, pcpi_int_rd, pcpi_int_ready, pcpi_int_wait) =
            if s.mul_ready {
                (s.mul_wr, s.mul_out, true, s.mul_wait)
            } else if s.div_ready {
                (s.div_wr, s.div_out, true, s.div_wait)
            } else {
                (false, 0, false, s.mul_wait || s.div_wait)
            };

        // ---- cpuregs write port (combinational, fetch state) ----
        if resetn && s.cpu_state == ST_FETCH && s.latched_rd != 0 {
            if s.latched_branch {
                n.cpuregs[s.latched_rd as usize] = s.reg_pc.wrapping_add(4);
            } else if s.latched_store {
                n.cpuregs[s.latched_rd as usize] =
                    if s.latched_stalu { s.alu_out_q } else { s.reg_out };
            }
        }

        // ---- memory interface always block ----
        if mem_xfer {
            n.mem_rdata_q = mem_rdata;
            n.next_insn_opcode = mem_rdata;
        }
        if !resetn || s.trap {
            if !resetn {
                n.mem_state = 0;
            }
            if !resetn || mem_ready {
                n.mem_valid = false;
            }
        } else {
            if mem_la_read || mem_la_write {
                n.mem_addr = mem_la_addr;
                n.mem_wstrb = if mem_la_write { mem_la_wstrb } else { 0 };
            }
            if mem_la_write {
                n.mem_wdata = mem_la_wdata;
            }
            match s.mem_state {
                0 => {
                    if s.mem_do_prefetch || s.mem_do_rinst || s.mem_do_rdata {
                        n.mem_valid = true;
                        n.mem_instr = s.mem_do_prefetch || s.mem_do_rinst;
                        n.mem_wstrb = 0;
                        n.mem_state = 1;
                    }
                    if s.mem_do_wdata {
                        n.mem_valid = true;
                        n.mem_instr = false;
                        n.mem_state = 2;
                    }
                }
                1 => {
                    if mem_xfer {
                        n.mem_valid = false;
                        n.mem_state = if s.mem_do_rinst || s.mem_do_rdata {
                            0
                        } else {
                            3
                        };
                    }
                }
                2 => {
                    if mem_xfer {
                        n.mem_valid = false;
                        n.mem_state = 0;
                    }
                }
                _ => {
                    if s.mem_do_rinst {
                        n.mem_state = 0;
                    }
                }
            }
        }

        // ---- decoder always block ----
        n.is_lui_auipc_jal = s.instr_lui || s.instr_auipc || s.instr_jal;
        n.is_lui_auipc_jal_jalr_addi_add_sub = s.instr_lui
            || s.instr_auipc
            || s.instr_jal
            || s.instr_jalr
            || s.instr_addi
            || s.instr_add
            || s.instr_sub;
        n.is_slti_blt_slt = s.instr_slti || s.instr_blt || s.instr_slt;
        n.is_sltiu_bltu_sltu = s.instr_sltiu || s.instr_bltu || s.instr_sltu;
        n.is_lbu_lhu_lw = s.instr_lbu || s.instr_lhu || s.instr_lw;
        n.is_compare = s.is_beq_bne_blt_bge_bltu_bgeu
            || s.instr_slti
            || s.instr_slt
            || s.instr_sltiu
            || s.instr_sltu;
        if s.mem_do_rinst && mem_done {
            let w = mem_rdata_latched;
            let op = w & 0x7f;
            n.instr_lui = op == 0b0110111;
            n.instr_auipc = op == 0b0010111;
            n.instr_jal = op == 0b1101111;
            n.instr_jalr = op == 0b1100111 && (w >> 12) & 7 == 0;
            n.instr_dret = w == 0x7b20_0073;
            n.is_beq_bne_blt_bge_bltu_bgeu = op == 0b1100011;
            n.is_lb_lh_lw_lbu_lhu = op == 0b0000011;
            n.is_sb_sh_sw = op == 0b0100011;
            n.is_alu_reg_imm = op == 0b0010011;
            n.is_alu_reg_reg = op == 0b0110011;
            // decoded_imm_j: sign-extended J immediate
            n.decoded_imm_j = pure::sext(
                ((w >> 31) << 20)
                    | (((w >> 12) & 0xff) << 12)
                    | (((w >> 20) & 1) << 11)
                    | (((w >> 21) & 0x3ff) << 1),
                21,
            );
            n.decoded_rd = ((w >> 7) & 31) as u8;
            n.decoded_rs1 = ((w >> 15) & 31) as u8;
            n.decoded_rs2 = ((w >> 20) & 31) as u8;
        }
        if s.decoder_trigger && !s.decoder_pseudo_trigger {
            let w = s.mem_rdata_q;
            let f3 = (w >> 12) & 7;
            let f7 = (w >> 25) & 0x7f;
            n.pcpi_insn = w;
            n.instr_beq = s.is_beq_bne_blt_bge_bltu_bgeu && f3 == 0;
            n.instr_bne = s.is_beq_bne_blt_bge_bltu_bgeu && f3 == 1;
            n.instr_blt = s.is_beq_bne_blt_bge_bltu_bgeu && f3 == 4;
            n.instr_bge = s.is_beq_bne_blt_bge_bltu_bgeu && f3 == 5;
            n.instr_bltu = s.is_beq_bne_blt_bge_bltu_bgeu && f3 == 6;
            n.instr_bgeu = s.is_beq_bne_blt_bge_bltu_bgeu && f3 == 7;
            n.instr_lb = s.is_lb_lh_lw_lbu_lhu && f3 == 0;
            n.instr_lh = s.is_lb_lh_lw_lbu_lhu && f3 == 1;
            n.instr_lw = s.is_lb_lh_lw_lbu_lhu && f3 == 2;
            n.instr_lbu = s.is_lb_lh_lw_lbu_lhu && f3 == 4;
            n.instr_lhu = s.is_lb_lh_lw_lbu_lhu && f3 == 5;
            n.instr_sb = s.is_sb_sh_sw && f3 == 0;
            n.instr_sh = s.is_sb_sh_sw && f3 == 1;
            n.instr_sw = s.is_sb_sh_sw && f3 == 2;
            n.instr_addi = s.is_alu_reg_imm && f3 == 0;
            n.instr_slti = s.is_alu_reg_imm && f3 == 2;
            n.instr_sltiu = s.is_alu_reg_imm && f3 == 3;
            n.instr_xori = s.is_alu_reg_imm && f3 == 4;
            n.instr_ori = s.is_alu_reg_imm && f3 == 6;
            n.instr_andi = s.is_alu_reg_imm && f3 == 7;
            n.instr_slli = s.is_alu_reg_imm && f3 == 1 && f7 == 0;
            n.instr_srli = s.is_alu_reg_imm && f3 == 5 && f7 == 0;
            n.instr_srai = s.is_alu_reg_imm && f3 == 5 && f7 == 0b0100000;
            n.instr_add = s.is_alu_reg_reg && f3 == 0 && f7 == 0;
            n.instr_sub = s.is_alu_reg_reg && f3 == 0 && f7 == 0b0100000;
            n.instr_sll = s.is_alu_reg_reg && f3 == 1 && f7 == 0;
            n.instr_slt = s.is_alu_reg_reg && f3 == 2 && f7 == 0;
            n.instr_sltu = s.is_alu_reg_reg && f3 == 3 && f7 == 0;
            n.instr_xor = s.is_alu_reg_reg && f3 == 4 && f7 == 0;
            n.instr_srl = s.is_alu_reg_reg && f3 == 5 && f7 == 0;
            n.instr_sra = s.is_alu_reg_reg && f3 == 5 && f7 == 0b0100000;
            n.instr_or = s.is_alu_reg_reg && f3 == 6 && f7 == 0;
            n.instr_and = s.is_alu_reg_reg && f3 == 7 && f7 == 0;
            let sys = (w & 0x7f) == 0b1110011;
            n.instr_rdcycle = sys
                && ((w >> 12) == 0b11000000000000000010
                    || (w >> 12) == 0b11000000000100000010);
            n.instr_rdcycleh = sys
                && ((w >> 12) == 0b11001000000000000010
                    || (w >> 12) == 0b11001000000100000010);
            n.instr_rdinstr =
                sys && (w >> 12) == 0b11000000001000000010;
            n.instr_rdinstrh =
                sys && (w >> 12) == 0b11001000001000000010;
            n.instr_ecall_ebreak =
                sys && (w >> 21) == 0 && ((w >> 7) & 0x1fff) == 0;
            n.instr_fence = (w & 0x7f) == 0b0001111 && f3 == 0;
            n.instr_csr = sys
                && (f3 == 1 || f3 == 2 || f3 == 3 || f3 == 5 || f3 == 6 || f3 == 7)
                && ((w >> 20) == 0x7b0 || (w >> 20) == 0x7b1 || (w >> 20) == 0x7b2);
            n.is_slli_srli_srai = s.is_alu_reg_imm
                && ((f3 == 1 && f7 == 0)
                    || (f3 == 5 && f7 == 0)
                    || (f3 == 5 && f7 == 0b0100000));
            n.is_jalr_addi_slti_sltiu_xori_ori_andi = s.instr_jalr
                || (s.is_alu_reg_imm
                    && (f3 == 0 || f3 == 2 || f3 == 3 || f3 == 4 || f3 == 6 || f3 == 7));
            n.is_sll_srl_sra = s.is_alu_reg_reg
                && ((f3 == 1 && f7 == 0)
                    || (f3 == 5 && f7 == 0)
                    || (f3 == 5 && f7 == 0b0100000));
            n.is_lui_auipc_jal_jalr_addi_add_sub = false;
            n.is_compare = false;
            n.decoded_imm = if s.instr_jal {
                s.decoded_imm_j
            } else if s.instr_lui || s.instr_auipc {
                w & 0xffff_f000
            } else if s.instr_jalr || s.is_lb_lh_lw_lbu_lhu || s.is_alu_reg_imm {
                pure::sext(w >> 20, 12)
            } else if s.is_beq_bne_blt_bge_bltu_bgeu {
                pure::sext(
                    ((w >> 31) << 12)
                        | (((w >> 7) & 1) << 11)
                        | (((w >> 25) & 0x3f) << 5)
                        | (((w >> 8) & 0xf) << 1),
                    13,
                )
            } else if s.is_sb_sh_sw {
                pure::sext(((w >> 25) << 5) | ((w >> 7) & 31), 12)
            } else {
                0
            };
        }
        if !resetn {
            n.is_beq_bne_blt_bge_bltu_bgeu = false;
            n.is_compare = false;
            n.instr_beq = false;
            n.instr_bne = false;
            n.instr_blt = false;
            n.instr_bge = false;
            n.instr_bltu = false;
            n.instr_bgeu = false;
            n.instr_addi = false;
            n.instr_slti = false;
            n.instr_sltiu = false;
            n.instr_xori = false;
            n.instr_ori = false;
            n.instr_andi = false;
            n.instr_add = false;
            n.instr_sub = false;
            n.instr_sll = false;
            n.instr_slt = false;
            n.instr_sltu = false;
            n.instr_xor = false;
            n.instr_srl = false;
            n.instr_sra = false;
            n.instr_or = false;
            n.instr_and = false;
            n.instr_fence = false;
        }

        // ---- main FSM always block ----
        n.trap = false;
        n.alu_out_0_q = alu_out_0;
        n.alu_out_q = alu_out;
        let mut set_mem_do_rinst = false;
        let mut set_mem_do_rdata = false;
        let mut set_mem_do_wdata = false;
        if resetn && s.pcpi_valid && !pcpi_int_wait {
            if s.pcpi_timeout_counter != 0 {
                n.pcpi_timeout_counter = s.pcpi_timeout_counter - 1;
            }
        } else {
            n.pcpi_timeout_counter = 0xf;
        }
        n.pcpi_timeout = s.pcpi_timeout_counter == 0;
        n.count_cycle = if resetn { s.count_cycle + 1 } else { 0 };
        n.decoder_trigger = s.mem_do_rinst && mem_done;
        n.decoder_trigger_q = s.decoder_trigger;
        n.decoder_pseudo_trigger = false;
        n.decoder_pseudo_trigger_q = s.decoder_pseudo_trigger;

        if !resetn {
            n.reg_pc = 0;
            n.reg_next_pc = 0;
            n.count_instr = 0;
            n.latched_store = false;
            n.latched_stalu = false;
            n.latched_branch = false;
            n.latched_is_lu = false;
            n.latched_is_lh = false;
            n.latched_is_lb = false;
            n.pcpi_valid = false;
            // STACKADDR set: sp writeback via latched_store path
            n.latched_store = true;
            n.latched_rd = 2;
            n.reg_out = STACKADDR;
            n.cpu_state = ST_FETCH;
        } else {
            match s.cpu_state {
                ST_TRAP => {
                    n.trap = true;
                }
                ST_FETCH => {
                    n.mem_do_rinst = !s.decoder_trigger;
                    n.mem_wordsize = 0;
                    let mut current_pc = s.reg_next_pc;
                    if s.latched_branch {
                        current_pc = if s.latched_store {
                            (if s.latched_stalu { s.alu_out_q } else { s.reg_out }) & !1
                        } else {
                            s.reg_next_pc
                        };
                    }
                    n.reg_pc = current_pc;
                    n.reg_next_pc = current_pc;
                    n.latched_store = false;
                    n.latched_stalu = false;
                    n.latched_branch = false;
                    n.latched_is_lu = false;
                    n.latched_is_lh = false;
                    n.latched_is_lb = false;
                    n.latched_rd = s.decoded_rd;
                    if s.decoder_trigger {
                        n.reg_next_pc = current_pc.wrapping_add(4);
                        n.count_instr = s.count_instr + 1;
                        if s.instr_jal {
                            n.mem_do_rinst = true;
                            n.reg_next_pc =
                                current_pc.wrapping_add(s.decoded_imm_j);
                            n.latched_branch = true;
                        } else {
                            n.mem_do_rinst = false;
                            n.mem_do_prefetch = !s.instr_jalr;
                            n.cpu_state = ST_LD_RS1;
                        }
                    }
                }
                ST_LD_RS1 => {
                    if instr_trap {
                        n.reg_op1 = cpuregs_rs1;
                        n.reg_sh = (cpuregs_rs2 & 31) as u8;
                        n.reg_op2 = cpuregs_rs2;
                        if pcpi_int_ready {
                            n.mem_do_rinst = true;
                            n.pcpi_valid = false;
                            n.reg_out = pcpi_int_rd;
                            n.latched_store = pcpi_int_wr;
                            n.cpu_state = ST_FETCH;
                        } else {
                            n.pcpi_valid = true;
                            if s.pcpi_timeout || s.instr_ecall_ebreak {
                                n.pcpi_valid = false;
                                n.cpu_state = ST_TRAP;
                            }
                        }
                    } else if is_rdcycle {
                        n.reg_out = if s.instr_rdcycle {
                            s.count_cycle as u32
                        } else if s.instr_rdcycleh {
                            (s.count_cycle >> 32) as u32
                        } else if s.instr_rdinstr {
                            s.count_instr as u32
                        } else {
                            (s.count_instr >> 32) as u32
                        };
                        n.latched_store = true;
                        n.cpu_state = ST_FETCH;
                    } else if s.instr_csr || s.instr_dret {
                        // Debug CSRs/dret trap outside Debug Mode;
                        // there is no debug shim in this model.
                        n.reg_op1 = cpuregs_rs1;
                        n.cpu_state = ST_TRAP;
                    } else if s.is_lui_auipc_jal {
                        n.reg_op1 = if s.instr_lui { 0 } else { s.reg_pc };
                        n.reg_op2 = s.decoded_imm;
                        n.mem_do_rinst = s.mem_do_prefetch;
                        n.cpu_state = ST_EXEC;
                    } else if s.is_lb_lh_lw_lbu_lhu {
                        n.reg_op1 = cpuregs_rs1;
                        n.cpu_state = ST_LDMEM;
                        n.mem_do_rinst = true;
                    } else if s.is_slli_srli_srai {
                        n.reg_op1 = cpuregs_rs1;
                        n.reg_sh = s.decoded_rs2;
                        n.cpu_state = ST_SHIFT;
                    } else if s.is_jalr_addi_slti_sltiu_xori_ori_andi {
                        n.reg_op1 = cpuregs_rs1;
                        n.reg_op2 = s.decoded_imm;
                        n.mem_do_rinst = s.mem_do_prefetch;
                        n.cpu_state = ST_EXEC;
                    } else {
                        n.reg_op1 = cpuregs_rs1;
                        n.reg_sh = (cpuregs_rs2 & 31) as u8;
                        n.reg_op2 = cpuregs_rs2;
                        if s.is_sb_sh_sw {
                            n.cpu_state = ST_STMEM;
                            n.mem_do_rinst = true;
                        } else if s.is_sll_srl_sra {
                            n.cpu_state = ST_SHIFT;
                        } else {
                            n.mem_do_rinst = s.mem_do_prefetch;
                            n.cpu_state = ST_EXEC;
                        }
                    }
                }
                ST_LD_RS2 => {
                    // Unreachable with ENABLE_REGS_DUALPORT=1, kept
                    // for FSM completeness.
                    n.reg_sh = (cpuregs_rs2 & 31) as u8;
                    n.reg_op2 = cpuregs_rs2;
                    if s.is_sb_sh_sw {
                        n.cpu_state = ST_STMEM;
                        n.mem_do_rinst = true;
                    } else if s.is_sll_srl_sra {
                        n.cpu_state = ST_SHIFT;
                    } else {
                        n.mem_do_rinst = s.mem_do_prefetch;
                        n.cpu_state = ST_EXEC;
                    }
                }
                ST_EXEC => {
                    n.reg_out = s.reg_pc.wrapping_add(s.decoded_imm);
                    if s.is_beq_bne_blt_bge_bltu_bgeu {
                        n.latched_rd = 0;
                        n.latched_store = alu_out_0;
                        n.latched_branch = alu_out_0;
                        if mem_done {
                            n.cpu_state = ST_FETCH;
                        }
                        if alu_out_0 {
                            n.decoder_trigger = false;
                            set_mem_do_rinst = true;
                        }
                    } else {
                        n.latched_branch = s.instr_jalr;
                        n.latched_store = true;
                        n.latched_stalu = true;
                        n.cpu_state = ST_FETCH;
                    }
                }
                ST_SHIFT => {
                    n.latched_store = true;
                    if s.reg_sh == 0 {
                        n.reg_out = s.reg_op1;
                        n.mem_do_rinst = s.mem_do_prefetch;
                        n.cpu_state = ST_FETCH;
                    } else if s.reg_sh >= 4 {
                        n.reg_op1 = if s.instr_slli || s.instr_sll {
                            s.reg_op1 << 4
                        } else if s.instr_srli || s.instr_srl {
                            s.reg_op1 >> 4
                        } else {
                            ((s.reg_op1 as i32) >> 4) as u32
                        };
                        n.reg_sh = s.reg_sh - 4;
                    } else {
                        n.reg_op1 = if s.instr_slli || s.instr_sll {
                            s.reg_op1 << 1
                        } else if s.instr_srli || s.instr_srl {
                            s.reg_op1 >> 1
                        } else {
                            ((s.reg_op1 as i32) >> 1) as u32
                        };
                        n.reg_sh = s.reg_sh - 1;
                    }
                }
                ST_STMEM => {
                    if !s.mem_do_prefetch || mem_done {
                        if !s.mem_do_wdata {
                            n.mem_wordsize = if s.instr_sb {
                                2
                            } else if s.instr_sh {
                                1
                            } else {
                                0
                            };
                            n.reg_op1 = s.reg_op1.wrapping_add(s.decoded_imm);
                            set_mem_do_wdata = true;
                        }
                        if !s.mem_do_prefetch && mem_done {
                            n.cpu_state = ST_FETCH;
                            n.decoder_trigger = true;
                            n.decoder_pseudo_trigger = true;
                        }
                    }
                }
                ST_LDMEM => {
                    n.latched_store = true;
                    if !s.mem_do_prefetch || mem_done {
                        if !s.mem_do_rdata {
                            n.mem_wordsize = if s.instr_lb || s.instr_lbu {
                                2
                            } else if s.instr_lh || s.instr_lhu {
                                1
                            } else {
                                0
                            };
                            n.latched_is_lu = s.is_lbu_lhu_lw;
                            n.latched_is_lh = s.instr_lh;
                            n.latched_is_lb = s.instr_lb;
                            n.reg_op1 = s.reg_op1.wrapping_add(s.decoded_imm);
                            set_mem_do_rdata = true;
                        }
                        if !s.mem_do_prefetch && mem_done {
                            n.reg_out = if s.latched_is_lu {
                                mem_rdata_word
                            } else if s.latched_is_lh {
                                pure::sext(mem_rdata_word, 16)
                            } else {
                                pure::sext(mem_rdata_word, 8)
                            };
                            n.decoder_trigger = true;
                            n.decoder_pseudo_trigger = true;
                            n.cpu_state = ST_FETCH;
                        }
                    }
                }
                _ => {}
            }
        }

        // misalign checks (CATCH_MISALIGN=1)
        if resetn && (s.mem_do_rdata || s.mem_do_wdata) {
            if (s.mem_wordsize == 0 && s.reg_op1 & 3 != 0)
                || (s.mem_wordsize == 1 && s.reg_op1 & 1 != 0)
            {
                n.cpu_state = ST_TRAP;
            }
        }
        if resetn && s.mem_do_rinst && s.reg_pc & 3 != 0 {
            n.cpu_state = ST_TRAP;
        }

        if !resetn || mem_done {
            n.mem_do_prefetch = false;
            n.mem_do_rinst = false;
            n.mem_do_rdata = false;
            n.mem_do_wdata = false;
        }
        if set_mem_do_rinst {
            n.mem_do_rinst = true;
        }
        if set_mem_do_rdata {
            n.mem_do_rdata = true;
        }
        if set_mem_do_wdata {
            n.mem_do_wdata = true;
        }

        // ---- PCPI mul (picorv32_pcpi_mul, STEPS_AT_ONCE=1,
        // CARRY_CHAIN=4) ----
        {
            let any_mul =
                s.mul_instr_mul || s.mul_instr_mulh || s.mul_instr_mulhsu || s.mul_instr_mulhu;
            let any_mulh = s.mul_instr_mulh || s.mul_instr_mulhsu || s.mul_instr_mulhu;
            let rs1_signed = s.mul_instr_mulh || s.mul_instr_mulhsu;
            let rs2_signed = s.mul_instr_mulh;
            let mul_start = s.mul_wait && !s.mul_wait_q;
            n.mul_instr_mul = false;
            n.mul_instr_mulh = false;
            n.mul_instr_mulhsu = false;
            n.mul_instr_mulhu = false;
            if resetn
                && s.pcpi_valid
                && (s.pcpi_insn & 0x7f) == 0b0110011
                && (s.pcpi_insn >> 25) == 1
            {
                match (s.pcpi_insn >> 12) & 7 {
                    0 => n.mul_instr_mul = true,
                    1 => n.mul_instr_mulh = true,
                    2 => n.mul_instr_mulhsu = true,
                    3 => n.mul_instr_mulhu = true,
                    _ => {}
                }
            }
            n.mul_wait = any_mul;
            n.mul_wait_q = s.mul_wait;
            // carry-save accumulator combinational step
            let this_rs2 = if s.mul_rs1 & 1 != 0 { s.mul_rs2 } else { 0 };
            let mut next_rd = s.mul_rd;
            let mut next_rdt: u64 = 0;
            let mut j = 0;
            while j < 64 {
                let chunk = ((s.mul_rd >> j) & 0xf)
                    + ((s.mul_rdx >> j) & 0xf)
                    + ((this_rs2 >> j) & 0xf);
                next_rd = (next_rd & !(0xfu64 << j)) | ((chunk & 0xf) << j);
                if chunk & 0x10 != 0 {
                    next_rdt |= 1u64 << (j + 3);
                }
                j += 4;
            }
            let next_rdx = next_rdt << 1;
            n.mul_finish = false;
            if !resetn {
                n.mul_waiting = true;
            } else if s.mul_waiting {
                n.mul_rs1 = if rs1_signed {
                    (s.reg_op1 as i32) as i64 as u64
                } else {
                    s.reg_op1 as u64
                };
                n.mul_rs2 = if rs2_signed {
                    (s.reg_op2 as i32) as i64 as u64
                } else {
                    s.reg_op2 as u64
                };
                n.mul_rd = 0;
                n.mul_rdx = 0;
                n.mul_counter = if any_mulh { 62 } else { 30 };
                n.mul_waiting = !mul_start;
            } else {
                n.mul_rd = next_rd;
                n.mul_rdx = next_rdx;
                n.mul_rs1 = s.mul_rs1 >> 1;
                n.mul_rs2 = s.mul_rs2 << 1;
                n.mul_counter = s.mul_counter.wrapping_sub(1) & 0x7f;
                if s.mul_counter & 0x40 != 0 {
                    n.mul_finish = true;
                    n.mul_waiting = true;
                }
            }
            n.mul_wr = false;
            n.mul_ready = false;
            if s.mul_finish && resetn {
                n.mul_wr = true;
                n.mul_ready = true;
                n.mul_out = if any_mulh {
                    (s.mul_rd >> 32) as u32
                } else {
                    s.mul_rd as u32
                };
            }
        }

        // ---- PCPI div (picorv32_pcpi_div) ----
        {
            let any_div =
                s.div_instr_div || s.div_instr_divu || s.div_instr_rem || s.div_instr_remu;
            let start = s.div_wait && !s.div_wait_q;
            n.div_instr_div = false;
            n.div_instr_divu = false;
            n.div_instr_rem = false;
            n.div_instr_remu = false;
            if resetn
                && s.pcpi_valid
                && !s.div_ready
                && (s.pcpi_insn & 0x7f) == 0b0110011
                && (s.pcpi_insn >> 25) == 1
            {
                match (s.pcpi_insn >> 12) & 7 {
                    4 => n.div_instr_div = true,
                    5 => n.div_instr_divu = true,
                    6 => n.div_instr_rem = true,
                    7 => n.div_instr_remu = true,
                    _ => {}
                }
            }
            n.div_wait = any_div && resetn;
            n.div_wait_q = s.div_wait && resetn;
            n.div_ready = false;
            n.div_wr = false;
            if !resetn {
                n.div_running = false;
            } else if start {
                n.div_running = true;
                n.div_dividend =
                    if (s.div_instr_div || s.div_instr_rem) && s.reg_op1 & 0x8000_0000 != 0 {
                        s.reg_op1.wrapping_neg()
                    } else {
                        s.reg_op1
                    };
                n.div_divisor = (if (s.div_instr_div || s.div_instr_rem)
                    && s.reg_op2 & 0x8000_0000 != 0
                {
                    s.reg_op2.wrapping_neg()
                } else {
                    s.reg_op2
                } as u64)
                    << 31;
                n.div_outsign = (s.div_instr_div
                    && ((s.reg_op1 ^ s.reg_op2) & 0x8000_0000 != 0)
                    && s.reg_op2 != 0)
                    || (s.div_instr_rem && s.reg_op1 & 0x8000_0000 != 0);
                n.div_quotient = 0;
                n.div_quotient_msk = 1 << 31;
            } else if s.div_quotient_msk == 0 && s.div_running {
                n.div_running = false;
                n.div_ready = true;
                n.div_wr = true;
                n.div_out = if s.div_instr_div || s.div_instr_divu {
                    if s.div_outsign {
                        s.div_quotient.wrapping_neg()
                    } else {
                        s.div_quotient
                    }
                } else if s.div_outsign {
                    s.div_dividend.wrapping_neg()
                } else {
                    s.div_dividend
                };
            } else {
                if s.div_divisor <= s.div_dividend as u64 {
                    n.div_dividend =
                        s.div_dividend.wrapping_sub(s.div_divisor as u32);
                    n.div_quotient = s.div_quotient | s.div_quotient_msk;
                }
                n.div_divisor = s.div_divisor >> 1;
                n.div_quotient_msk = s.div_quotient_msk >> 1;
            }
        }

        self.next_state.set(n);
    }
    #[commit]
    pub fn commit_cpu(&mut self) {
        if self.next_state.valid() {
            let n = self.next_state.consume();
            self.trap = n.trap;
            self.count_cycle = n.count_cycle;
            self.count_instr = n.count_instr;
            self.reg_pc = n.reg_pc;
            self.reg_next_pc = n.reg_next_pc;
            self.reg_op1 = n.reg_op1;
            self.reg_op2 = n.reg_op2;
            self.reg_out = n.reg_out;
            self.reg_sh = n.reg_sh;
            self.next_insn_opcode = n.next_insn_opcode;
            self.cpuregs = n.cpuregs;
            self.mem_valid = n.mem_valid;
            self.mem_instr = n.mem_instr;
            self.mem_addr = n.mem_addr;
            self.mem_wdata = n.mem_wdata;
            self.mem_wstrb = n.mem_wstrb;
            self.mem_state = n.mem_state;
            self.mem_wordsize = n.mem_wordsize;
            self.mem_rdata_q = n.mem_rdata_q;
            self.mem_do_prefetch = n.mem_do_prefetch;
            self.mem_do_rinst = n.mem_do_rinst;
            self.mem_do_rdata = n.mem_do_rdata;
            self.mem_do_wdata = n.mem_do_wdata;
            self.decoded_rd = n.decoded_rd;
            self.decoded_rs1 = n.decoded_rs1;
            self.decoded_rs2 = n.decoded_rs2;
            self.decoded_imm = n.decoded_imm;
            self.decoded_imm_j = n.decoded_imm_j;
            self.decoder_trigger = n.decoder_trigger;
            self.decoder_trigger_q = n.decoder_trigger_q;
            self.decoder_pseudo_trigger = n.decoder_pseudo_trigger;
            self.decoder_pseudo_trigger_q = n.decoder_pseudo_trigger_q;
            self.instr_lui = n.instr_lui;
            self.instr_auipc = n.instr_auipc;
            self.instr_jal = n.instr_jal;
            self.instr_jalr = n.instr_jalr;
            self.instr_beq = n.instr_beq;
            self.instr_bne = n.instr_bne;
            self.instr_blt = n.instr_blt;
            self.instr_bge = n.instr_bge;
            self.instr_bltu = n.instr_bltu;
            self.instr_bgeu = n.instr_bgeu;
            self.instr_lb = n.instr_lb;
            self.instr_lh = n.instr_lh;
            self.instr_lw = n.instr_lw;
            self.instr_lbu = n.instr_lbu;
            self.instr_lhu = n.instr_lhu;
            self.instr_sb = n.instr_sb;
            self.instr_sh = n.instr_sh;
            self.instr_sw = n.instr_sw;
            self.instr_addi = n.instr_addi;
            self.instr_slti = n.instr_slti;
            self.instr_sltiu = n.instr_sltiu;
            self.instr_xori = n.instr_xori;
            self.instr_ori = n.instr_ori;
            self.instr_andi = n.instr_andi;
            self.instr_slli = n.instr_slli;
            self.instr_srli = n.instr_srli;
            self.instr_srai = n.instr_srai;
            self.instr_add = n.instr_add;
            self.instr_sub = n.instr_sub;
            self.instr_sll = n.instr_sll;
            self.instr_slt = n.instr_slt;
            self.instr_sltu = n.instr_sltu;
            self.instr_xor = n.instr_xor;
            self.instr_srl = n.instr_srl;
            self.instr_sra = n.instr_sra;
            self.instr_or = n.instr_or;
            self.instr_and = n.instr_and;
            self.instr_rdcycle = n.instr_rdcycle;
            self.instr_rdcycleh = n.instr_rdcycleh;
            self.instr_rdinstr = n.instr_rdinstr;
            self.instr_rdinstrh = n.instr_rdinstrh;
            self.instr_ecall_ebreak = n.instr_ecall_ebreak;
            self.instr_fence = n.instr_fence;
            self.instr_csr = n.instr_csr;
            self.instr_dret = n.instr_dret;
            self.is_lui_auipc_jal = n.is_lui_auipc_jal;
            self.is_lb_lh_lw_lbu_lhu = n.is_lb_lh_lw_lbu_lhu;
            self.is_slli_srli_srai = n.is_slli_srli_srai;
            self.is_jalr_addi_slti_sltiu_xori_ori_andi = n.is_jalr_addi_slti_sltiu_xori_ori_andi;
            self.is_sb_sh_sw = n.is_sb_sh_sw;
            self.is_sll_srl_sra = n.is_sll_srl_sra;
            self.is_lui_auipc_jal_jalr_addi_add_sub = n.is_lui_auipc_jal_jalr_addi_add_sub;
            self.is_slti_blt_slt = n.is_slti_blt_slt;
            self.is_sltiu_bltu_sltu = n.is_sltiu_bltu_sltu;
            self.is_beq_bne_blt_bge_bltu_bgeu = n.is_beq_bne_blt_bge_bltu_bgeu;
            self.is_lbu_lhu_lw = n.is_lbu_lhu_lw;
            self.is_alu_reg_imm = n.is_alu_reg_imm;
            self.is_alu_reg_reg = n.is_alu_reg_reg;
            self.is_compare = n.is_compare;
            self.cpu_state = n.cpu_state;
            self.latched_store = n.latched_store;
            self.latched_stalu = n.latched_stalu;
            self.latched_branch = n.latched_branch;
            self.latched_is_lu = n.latched_is_lu;
            self.latched_is_lh = n.latched_is_lh;
            self.latched_is_lb = n.latched_is_lb;
            self.latched_rd = n.latched_rd;
            self.alu_out_q = n.alu_out_q;
            self.alu_out_0_q = n.alu_out_0_q;
            self.pcpi_valid = n.pcpi_valid;
            self.pcpi_insn = n.pcpi_insn;
            self.pcpi_timeout_counter = n.pcpi_timeout_counter;
            self.pcpi_timeout = n.pcpi_timeout;
            self.mul_instr_mul = n.mul_instr_mul;
            self.mul_instr_mulh = n.mul_instr_mulh;
            self.mul_instr_mulhsu = n.mul_instr_mulhsu;
            self.mul_instr_mulhu = n.mul_instr_mulhu;
            self.mul_wait = n.mul_wait;
            self.mul_wait_q = n.mul_wait_q;
            self.mul_rs1 = n.mul_rs1;
            self.mul_rs2 = n.mul_rs2;
            self.mul_rd = n.mul_rd;
            self.mul_rdx = n.mul_rdx;
            self.mul_counter = n.mul_counter;
            self.mul_waiting = n.mul_waiting;
            self.mul_finish = n.mul_finish;
            self.mul_wr = n.mul_wr;
            self.mul_ready = n.mul_ready;
            self.mul_out = n.mul_out;
            self.div_instr_div = n.div_instr_div;
            self.div_instr_divu = n.div_instr_divu;
            self.div_instr_rem = n.div_instr_rem;
            self.div_instr_remu = n.div_instr_remu;
            self.div_wait = n.div_wait;
            self.div_wait_q = n.div_wait_q;
            self.div_dividend = n.div_dividend;
            self.div_divisor = n.div_divisor;
            self.div_quotient = n.div_quotient;
            self.div_quotient_msk = n.div_quotient_msk;
            self.div_running = n.div_running;
            self.div_outsign = n.div_outsign;
            self.div_wr = n.div_wr;
            self.div_ready = n.div_ready;
            self.div_out = n.div_out;
        }
    }

}

// ============================ testbench ============================
// Mirrors soc_tb.v: reset held 10 cycles, registered
// mem_ready/mem_rdata, 128 KB RAM, UART + done MMIO, watchdog and
// trap watcher are in the harness loop (they only stop the run).

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct TbState {
    pub resetn: bool,
    pub reset_cnt: u32,
    pub mem_ready: bool,
    pub mem_rdata: u32,
    pub done: bool,
    pub cycles: u64,
    pub uart: [u8; 64],
    pub uart_len: u32,
    // Sparse write overlay over the plain firmware image: RAM
    // writes (stack/data) land here, reads check it first. A
    // full 32768-word state array would trace as 32768 waveform
    // signals; the demo's write footprint is far below 128 words.
    // Firmware image deposited by the harness (riscv-clang lays
    // hello.c out densely at 0; 128-word cap refuses by name).
    pub code: [u32; 128],
    pub overlay_addr: [u32; 128],
    pub overlay_data: [u32; 128],
    pub overlay_len: u32,
}

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct TbEdge {
    pub ready: bool,
    pub rdata: u32,
    pub done: bool,
    pub uart_byte: u8,
    pub uart_valid: bool,
    pub wr_addr: u32,
    pub wr_data: u32,
    pub wr_valid: bool,
}

#[cl_component]
pub struct SocTbCL {
    #[state(default = false)]
    pub resetn: bool,
    #[state(default = 0)]
    pub reset_cnt: u32,
    #[state(default = false)]
    pub mem_ready: bool,
    #[state(default = 0)]
    pub mem_rdata: u32,
    #[state(default = false)]
    pub done: bool,
    #[state(default = 0)]
    pub cycles: u64,
    #[state(default = [0; 64])]
    pub uart: [u8; 64],
    #[state(default = 0)]
    pub uart_len: u32,
    #[state(default = [0; 128])]
    pub code: [u32; 128],
    #[state(default = [0; 128])]
    pub overlay_addr: [u32; 128],
    #[state(default = [0; 128])]
    pub overlay_data: [u32; 128],
    #[state(default = 0)]
    pub overlay_len: u32,
    #[pending]
    pub edge: Pending<TbEdge>,

}

impl SocTbCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl SocTbCL {
    /// CPU samples the registered interface once per cycle. The
    /// response is the current registered ready/rdata/resetn; the
    /// request's effect on the registered values is latched in
    /// `edge` and applied by the commit (the RTL clock edge),
    /// exactly as soc_tb's always block does. RAM writes apply
    /// here, one cycle before the cpu sees mem_ready -- no other
    /// observer can tell (the memory interface is serial).
    #[callee(vis = bypass)]
    #[requires(true)]
    #[ensures(ok)]
    pub fn sample(&mut self, req: MemReq) -> MemResp {
        let resp = MemResp {
            resetn: self.resetn,
            ready: self.mem_ready,
            rdata: self.mem_rdata,
        };
        let mut edge = TbEdge {
            ready: false,
            rdata: self.mem_rdata,
            done: false,
            uart_byte: 0,
            uart_valid: false,
            wr_addr: 0,
            wr_data: 0,
            wr_valid: false,
        };
        if req.valid && !self.mem_ready {
            edge.ready = true;
            edge.rdata = 0;
            if req.addr < 0x0002_0000 {
                let idx = ((req.addr >> 2) & 0x7fff) as usize;
let mut word = if idx < 128 { self.code[idx] } else { 0 };
                for i in 0..self.overlay_len as usize {
                    if self.overlay_addr[i] == (req.addr & !3) {
                        word = self.overlay_data[i];
                    }
                }
                edge.rdata = word;
                if req.wstrb != 0 {
                    for lane in 0..4 {
                        if req.wstrb & (1 << lane) != 0 {
                            let shift = 8 * lane;
                            word = (word & !(0xffu32 << shift))
                                | (req.wdata & (0xffu32 << shift));
                        }
                    }
                    edge.wr_addr = req.addr & !3;
                    edge.wr_data = word;
                    edge.wr_valid = true;
                }
            } else if req.addr == 0x1000_0000 {
                if req.wstrb & 1 != 0 {
                    edge.uart_byte = req.wdata as u8;
                    edge.uart_valid = true;
                }
            } else if req.addr == 0x2000_0000 {
                if req.wstrb & 1 != 0 {
                    edge.done = true;
                }
            }
        }
        self.edge.set(edge);
        resp
    }

    #[commit]
    pub fn up_tb(&mut self) {
        let mut n = TbState {
            resetn: self.resetn,
            reset_cnt: self.reset_cnt,
            mem_ready: self.mem_ready,
            mem_rdata: self.mem_rdata,
            done: self.done,
            cycles: self.cycles,
            uart: self.uart,
            uart_len: self.uart_len,
            code: self.code,
            overlay_addr: self.overlay_addr,
            overlay_data: self.overlay_data,
            overlay_len: self.overlay_len,
        };
        n.cycles = self.cycles + 1;
        if self.reset_cnt < 10 {
            n.reset_cnt = self.reset_cnt + 1;
            if n.reset_cnt == 10 {
                n.resetn = true;
            }
        }
        if self.edge.valid() {
            let edge = self.edge.consume();
            n.mem_ready = edge.ready;
            n.mem_rdata = edge.rdata;
            if edge.done {
                n.done = true;
            }
            if edge.wr_valid {
                let mut found = false;
                for i in 0..n.overlay_len as usize {
                    if n.overlay_addr[i] == edge.wr_addr {
                        n.overlay_data[i] = edge.wr_data;
                        found = true;
                    }
                }
                if !found {
                    assert!(
                        n.overlay_len < 128,
                        "ratchet-picorv32 tb: write overlay full (128 words)"
                    );
                    n.overlay_addr[n.overlay_len as usize] = edge.wr_addr;
                    n.overlay_data[n.overlay_len as usize] = edge.wr_data;
                    n.overlay_len += 1;
                }
            }
            if edge.uart_valid && n.uart_len < 64 {
                n.uart[n.uart_len as usize] = edge.uart_byte;
                n.uart_len += 1;
            }
        }
        self.resetn = n.resetn;
        self.reset_cnt = n.reset_cnt;
        self.mem_ready = n.mem_ready;
        self.mem_rdata = n.mem_rdata;
        self.done = n.done;
        self.cycles = n.cycles;
        self.uart = n.uart;
        self.uart_len = n.uart_len;
        self.code = n.code;
        self.overlay_addr = n.overlay_addr;
        self.overlay_data = n.overlay_data;
        self.overlay_len = n.overlay_len;
    }
}

// ============================ top ============================

#[cl_component]
pub struct SocCL {
    pub cpu: CompHandle<Picorv32CL>,
    pub tb: CompHandle<SocTbCL>,
}

impl SocCL {
    pub fn construct(sim: &mut Sim, memory: Vec<u32>) -> CompHandle<SocCL> {
        let cpu = sim.add_named("cpu", Picorv32CL::construct());
        let tb = sim.add_named("tb", SocTbCL::construct());
        assert!(
            memory.len() <= 128,
            "ratchet-picorv32 tb: firmware {} words exceeds 128-word code array",
            memory.len()
        );
        tb.borrow_mut().code[..memory.len()].copy_from_slice(&memory);
        bind(&mut cpu.borrow_mut().mem, &tb, SocTbCL::sample_ref());
        sim.add_named("soc_tb", SocCL::cl_new(cpu, tb))
    }
}

#[cl_impl]
impl SocCL {}

// ============================ harness ============================

fn load_firmware(path: &str) -> Vec<u32> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot open firmware {path} (build it first: make): {e}"));
    let mut memory = vec![0u32; RAM_WORDS];
    let mut i = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue; // elf2hex header comment
        }
        if i >= RAM_WORDS {
            break;
        }
        memory[i] = u32::from_str_radix(line, 16)
            .unwrap_or_else(|_| panic!("bad firmware hex word {}: {line}", i));
        i += 1;
    }
    while memory.last() == Some(&0) {
        memory.pop();
    }
    memory
}

fn main() {
    let trace = std::env::args().any(|a| a == "--trace");
    std::fs::create_dir_all("build").expect("create build/");
    let memory = load_firmware("build/firmware.hex");
    let mut sim = Sim::new();
    let top = SocCL::construct(&mut sim, memory);
    sim.elaborate().expect("soc elaborates");

    let kdb_path = "build/design.kdb";
    ratchet_kdb::write_kdb(&sim, "soc_tb", kdb_path).expect("write kdb");

    let fst_path = "build/dump.fst";
    sim.trace_fst(fst_path).expect("trace starts");
    // No tick_reset: state defaults are the reset state and the
    // deposited firmware in tb.code must survive.
    let (cpu, tb) = {
        let top = top.borrow();
        (top.cpu.clone(), top.tb.clone())
    };
    let mut cycles: u64 = 0;
    let mut uart_printed = 0usize;
    loop {
        sim.tick();
        cycles += 1;
        // UART output as it arrives, like $write in soc_tb.
        {
            let tb = tb.borrow();
            let len = tb.uart_len as usize;
            if len > uart_printed {
                print!("{}", String::from_utf8_lossy(&tb.uart[uart_printed..len]));
                uart_printed = len;
            }
        }
        let (done, trap, resetn) = {
            let tb = tb.borrow();
            (tb.done, cpu.borrow().trap, tb.resetn)
        };
        if trace {
            let c = cpu.borrow();
            let t = tb.borrow();
            println!(
                "TRACE {cycles} state={:02x} pc={:08x} valid={} instr={} addr={:08x} wstrb={:x} wdata={:08x} ready={} rdata={:08x} trap={} count_instr={}",
                c.cpu_state,
                c.reg_pc,
                c.mem_valid as u8,
                c.mem_instr as u8,
                c.mem_addr,
                c.mem_wstrb,
                c.mem_wdata,
                t.mem_ready as u8,
                t.mem_rdata,
                c.trap as u8,
                c.count_instr,
            );
        }
        if done {
            println!("\nDONE: program signalled completion");
            break;
        }
        if resetn && trap {
            println!("\nCPU TRAP: illegal instruction or misaligned access");
            break;
        }
        if cycles >= 200_000 {
            println!("\nTIMEOUT: program did not finish");
            break;
        }
    }
    let signals = sim.trace_signal_count().unwrap_or(0);
    sim.trace_finish().expect("trace finishes");
    let c = cpu.borrow();
    println!(
        "picorv32: {cycles} cycles, pc={:#010x} count_instr={} count_cycle={}",
        c.reg_pc, c.count_instr, c.count_cycle
    );
    let kdb_len = std::fs::metadata(kdb_path).map(|m| m.len()).unwrap_or(0);
    let fst_len = std::fs::metadata(fst_path).map(|m| m.len()).unwrap_or(0);
    println!("{kdb_path}: {kdb_len} bytes");
    println!("{fst_path}: {fst_len} bytes, {signals} signals");
}
