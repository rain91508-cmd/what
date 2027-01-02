//! ratchet-cv32e40p demo: CV32E40P as ratchet CL components
//! (cycle-level Rust model), running the same hello.c/start.S
//! firmware as the cv32e40p-hello RTL demo.
//!
//! Configuration mirrors the RTL wrapper (`what_soc.sv`):
//! COREV_PULP=0, COREV_CLUSTER=0, FPU=0, NUM_MHPMCOUNTERS=1,
//! boot/mtvec=0, fetch_enable=1, no interrupts. RV32IMC plus a
//! machine CSR subset (see README for the exact list and the
//! honest limits). The pipeline is a flattened IF/ID/EX/WB model:
//! prefetch FIFO (2 words) + aligner, ID decode/issue
//! (`pc_valid` = id_valid && is_decoding, as in the RTL
//! dbg_pc_valid), EX (ALU/mul-low/CSR write the register file at
//! the end of EX and forward EX->ID; mulh takes 5 EX cycles;
//! div/rem take clz(divisor)+3 EX cycles, 31 for divisor 10;
//! loads/stores present one OBI data request in EX, misaligned
//! accesses take a second beat and stall ID for one cycle), and
//! WB for loads only (result forwards WB->ID; a load-use or
//! load-WAW consumer stalls one cycle in ID; jalr never takes a
//! forwarded rs1 and stalls until its producer has written the
//! register file). Taken branches redirect fetch from EX (target
//! decodes 3 cycles after the branch, +1 more when the target is
//! a 32-bit instruction at a 2-mod-4 address); jal/jalr redirect
//! from ID (target decodes +2, +1 for a misaligned 32-bit
//! target). CSR-status, ecall, ebreak, fence/fence.i and wfi
//! flush the pipeline (next decode +4); illegal instructions
//! and mret flush with next decode +5. Exceptions go to mtvec;
//! with mtvec == 0 (the reset state) a trap is terminal
//! (`trap` set, pipeline halted) instead of looping at address 0.
//!
//! The testbench mirrors `what_soc.sv`: 128 KiB RAM at 0
//! (firmware deposited into a 128-word code array plus a sparse
//! 128-word write overlay, so the waveform does not carry 32768
//! RAM signals), debug ROM reads at 0x40000000 (writes ignored;
//! there is no debug-mode entry in the model — the debug harness
//! pauses between ticks instead), write-only UART at
//! 0x10000000, done register at 0x20000000, unmapped reads
//! return 0. Both OBI buses grant in the request cycle and
//! respond (rvalid + registered rdata, UART/done side effects)
//! in the next cycle, exactly as the wrapper registers them.
//! Reset is held for 10 cycles; the first instruction request
//! is in cycle 11 and the first `pc_valid` (pc 0) in cycle 13,
//! matching the RTL trace. `count_cycle` counts active cycles
//! from the first cycle after reset release (cycle 10), so the
//! hello firmware finishes with count_cycle=5995 in 6005 ticks
//! including reset; `count_instr` counts instructions completing
//! EX (4574 to and including the DONE store; the final self-jump
//! has decoded but not completed when done asserts).
//!
//! Note: the ratchet driver check is not run in the browser
//! (syntactic checks only); the driver stays native/CI.

use ratchet::{bind, Caller, CompHandle, Pending, Sim};
use ratchet::{cl_component, cl_impl, ClTrace};

pub const RAM_WORDS: usize = 32768; // 128 KiB

// Controller states.
pub const CTRL_DECODE: u8 = 0;
pub const CTRL_FLUSH: u8 = 1;
pub const CTRL_REDIRECT: u8 = 2;
pub const CTRL_HALTED: u8 = 3;
pub const CTRL_BOOT: u8 = 4;

// Instruction classes (id_op / ex_op).
pub const OP_ALU: u8 = 1;
pub const OP_LOAD: u8 = 2;
pub const OP_STORE: u8 = 3;
pub const OP_BRANCH: u8 = 4;
pub const OP_JAL: u8 = 5;
pub const OP_JALR: u8 = 6;
pub const OP_CSR: u8 = 7;
pub const OP_FENCE: u8 = 8;
pub const OP_ECALL: u8 = 9;
pub const OP_EBREAK: u8 = 10;
pub const OP_MRET: u8 = 11;
pub const OP_WFI: u8 = 12;
pub const OP_ILLEGAL: u8 = 13;

// Stall reasons (stall_reason field, for the waveform).
pub const STALL_NONE: u8 = 0;
pub const STALL_LOAD: u8 = 1;
pub const STALL_JR: u8 = 2;
pub const STALL_EX_BUSY: u8 = 3;
pub const STALL_MISALIGNED: u8 = 4;
pub const STALL_FLUSH: u8 = 5;

#[ratchet::cl_pure]
pub mod pure {
    pub fn sext(v: u32, bits: u32) -> u32 {
        let shift = 32 - bits;
        (((v << shift) as i32) >> shift) as u32
    }
    pub fn clz(v: u32) -> u32 {
        let mut n = 0;
        let mut i = 31;
        while i >= 0 {
            if v & (1u32 << i) != 0 {
                return n;
            }
            n += 1;
            i -= 1;
        }
        32
    }
    // ALU operation codes: 0 add, 1 sub, 2 sll, 3 slt, 4 sltu,
    // 5 xor, 6 srl, 7 sra, 8 or, 9 and, 10 mul, 11 mulh,
    // 12 mulhsu, 13 mulhu, 14 div, 15 divu, 16 rem, 17 remu,
    // 18 lui (imm), 19 auipc (pc + imm).
    pub fn alu_result(op: u8, a: u32, b: u32, pc: u32, imm: u32) -> u32 {
        match op {
            0 => a.wrapping_add(b),
            1 => a.wrapping_sub(b),
            2 => a << (b & 31),
            3 => ((a as i32) < (b as i32)) as u32,
            4 => (a < b) as u32,
            5 => a ^ b,
            6 => a >> (b & 31),
            7 => ((a as i32) >> (b & 31)) as u32,
            8 => a | b,
            9 => a & b,
            10 => a.wrapping_mul(b),
            11 => (((a as i32) as i64 * (b as i32) as i64) >> 32) as u32,
            12 => (((a as i32) as i64 * (b as u64) as i64) >> 32) as u32,
            13 => (((a as u64) * (b as u64)) >> 32) as u32,
            14 => {
                if b == 0 {
                    0xffff_ffff
                } else if a == 0x8000_0000 && b == 0xffff_ffff {
                    a
                } else {
                    ((a as i32) / (b as i32)) as u32
                }
            }
            15 => {
                if b == 0 {
                    0xffff_ffff
                } else {
                    a / b
                }
            }
            16 => {
                if b == 0 {
                    a
                } else if a == 0x8000_0000 && b == 0xffff_ffff {
                    0
                } else {
                    ((a as i32) % (b as i32)) as u32
                }
            }
            17 => {
                if b == 0 {
                    a
                } else {
                    a % b
                }
            }
            18 => imm,
            19 => pc.wrapping_add(imm),
            _ => 0,
        }
    }
    // EX latency for div/rem (cv32e40p_alu_div + the ALU shift
    // computation): div_shift = (divisor == 0 ? 31 :
    // clz(|divisor|) - 1) + (signed op with negative dividend
    // ? 0 : 1); latency = div_shift + 3. Divisor 10 unsigned:
    // clz = 28, latency 31 EX cycles (30 ID stall cycles).
    pub fn div_latency(dividend: u32, divisor: u32, signed_op: bool) -> u8 {
        let mag = if signed_op && divisor & 0x8000_0000 != 0 {
            divisor.wrapping_neg()
        } else {
            divisor
        };
        let shift_int = if divisor == 0 { 31 } else { clz(mag) - 1 };
        let extra = if signed_op && dividend & 0x8000_0000 != 0 {
            0
        } else {
            1
        };
        (shift_int + extra + 3) as u8
    }
    pub fn branch_taken(funct3: u8, a: u32, b: u32) -> bool {
        match funct3 {
            0 => a == b,
            1 => a != b,
            4 => (a as i32) < (b as i32),
            5 => (a as i32) >= (b as i32),
            6 => a < b,
            7 => a >= b,
            _ => false,
        }
    }
    // Load result assembly. size: 0 byte, 1 half, 2 word.
    // `first` is the word containing addr[31:2] (the beat-1
    // response for a misaligned access), `second` the next
    // word (beat-2 response); for an aligned access the caller
    // passes the response word as both.
    pub fn load_result(first: u32, second: u32, addr: u32, size: u8, sign: bool) -> u32 {
        let offset = addr & 3;
        let bytes = if size == 0 {
            1
        } else if size == 1 {
            2
        } else {
            4
        };
        let mut v = 0u32;
        let mut i = 0;
        while i < bytes {
            let lane = offset + i;
            let byte = if lane < 4 {
                (first >> (8 * lane)) & 0xff
            } else {
                (second >> (8 * (lane - 4))) & 0xff
            };
            v |= byte << (8 * i);
            i += 1;
        }
        if sign && size == 0 {
            sext(v, 8)
        } else if sign && size == 1 {
            sext(v, 16)
        } else {
            v
        }
    }
    pub fn beat_addr(addr: u32, second: bool) -> u32 {
        if second {
            addr.wrapping_add(4) & !3
        } else {
            addr
        }
    }
    pub fn beat_be(addr: u32, size: u8, second: bool) -> u8 {
        let offset = addr & 3;
        let bytes = if size == 0 {
            1
        } else if size == 1 {
            2
        } else {
            4
        };
        let mut be = 0u8;
        let mut i = 0;
        while i < bytes {
            let lane = offset + i;
            if !second && lane < 4 {
                be |= 1 << lane;
            }
            if second && lane >= 4 {
                be |= 1 << (lane - 4);
            }
            i += 1;
        }
        be
    }
    pub fn beat_wdata(data: u32, addr: u32, size: u8, second: bool) -> u32 {
        let offset = addr & 3;
        let bytes = if size == 0 {
            1
        } else if size == 1 {
            2
        } else {
            4
        };
        let mut v = 0u32;
        let mut i = 0;
        while i < bytes {
            let lane = offset + i;
            let byte = (data >> (8 * i)) & 0xff;
            if !second && lane < 4 {
                v |= byte << (8 * lane);
            }
            if second && lane >= 4 {
                v |= byte << (8 * (lane - 4));
            }
            i += 1;
        }
        v
    }
    pub fn misaligned(addr: u32, size: u8) -> bool {
        (size == 2 && addr & 3 != 0) || (size == 1 && addr & 3 == 3)
    }
    // CSR subset legality / status classification, following
    // cv32e40p_decoder at COREV_PULP=0, FPU=0,
    // NUM_MHPMCOUNTERS=1 (mhpmcounter3 exists; time does not).
    pub fn csr_known(addr: u32) -> bool {
        match addr {
            0x300 | 0x301 | 0x304 | 0x305 | 0x340 | 0x341 | 0x342 | 0x343 | 0x344 => true,
            0xb00 | 0xb02 | 0xb03 | 0xb20 | 0xb23 | 0xb80 | 0xb82 | 0xb83 => true,
            0xc00 | 0xc02 | 0xc03 | 0xc80 | 0xc82 | 0xc83 => true,
            0xf11 | 0xf12 | 0xf13 | 0xf14 => true,
            _ => false,
        }
    }
    pub fn csr_readonly(addr: u32) -> bool {
        match addr {
            0x301 | 0xc00 | 0xc02 | 0xc03 | 0xc80 | 0xc82 | 0xc83 => true,
            0xf11 | 0xf12 | 0xf13 | 0xf14 => true,
            _ => false,
        }
    }
    pub fn csr_status(addr: u32) -> bool {
        match addr {
            0x300 | 0x305 | 0x341 | 0x342 => true,
            0xb00 | 0xb02 | 0xb03 | 0xb20 | 0xb23 | 0xb80 | 0xb82 | 0xb83 => true,
            0xc00 | 0xc02 | 0xc03 | 0xc80 | 0xc82 | 0xc83 => true,
            _ => false,
        }
    }
    // Debug ROM contents (what_soc.sv rom[], zero elsewhere).
    pub fn rom_word(addr: u32) -> u32 {
        match addr {
            0x4000_0800 => 0x0200_006f,
            0x4000_0808 => 0x0010_0073,
            0x4000_0820 => 0x7b24_1073,
            0x4000_0824 => 0x4000_1437,
            0x4000_0828 => 0x9004_0413,
            0x4000_082c => 0x0054_2423,
            0x4000_0830 => 0x0064_2823,
            0x4000_0834 => 0x7b20_22f3,
            0x4000_0838 => 0x0054_2c23,
            0x4000_083c => 0x0004_2283,
            0x4000_0840 => 0xfe02_8ee3,
            0x4000_0844 => 0x0010_0313,
            0x4000_0848 => 0x0062_8a63,
            0x4000_084c => 0x0020_0313,
            0x4000_0850 => 0x0062_8c63,
            0x4000_0854 => 0x0004_2023,
            0x4000_0858 => 0xfe5f_f06f,
            0x4000_085c => 0x7b00_22f3,
            0x4000_0860 => 0x0042_e293,
            0x4000_0864 => 0x00c0_006f,
            0x4000_0868 => 0x7b00_22f3,
            0x4000_086c => 0xffb2_f293,
            0x4000_0870 => 0x0000_8337,
            0x4000_0874 => 0x0062_e2b3,
            0x4000_0878 => 0x7b02_9073,
            0x4000_087c => 0x0004_2023,
            0x4000_0880 => 0x0ff0_000f,
            0x4000_0884 => 0x0000_100f,
            0x4000_0888 => 0x0084_2283,
            0x4000_088c => 0x0104_2303,
            0x4000_0890 => 0x0184_2403,
            0x4000_0894 => 0x7b20_0073,
            _ => 0,
        }
    }
}

// ============================ CPU state ============================
// Flattened pipeline/fetch/aligner/controller/CSR state. The
// component fields are the current cycle's row (post-edge
// settled values, as in the RTL trace); `next_state` is the
// next cycle, computed by the #[once] action from the current
// row plus the testbench's registered OBI responses.

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct CpuState {
    pub trap: bool,
    pub count_cycle: u64,
    pub count_instr: u64,
    pub count_id: u64,
    pub reg_pc: u32,
    pub cpuregs: [u32; 32],
    pub pc_if: u32,
    pub pc_id: u32,
    pub id_valid: bool,
    pub is_decoding: bool,
    pub pc_valid: bool,
    pub instr_req: bool,
    pub instr_gnt: bool,
    pub instr_addr: u32,
    pub data_req: bool,
    pub data_gnt: bool,
    pub data_we: bool,
    pub data_be: u8,
    pub data_addr: u32,
    pub data_wdata: u32,
    pub ctrl_state: u8,
    pub ctrl_wait: u8,
    pub restart_pc: u32,
    pub stall_reason: u8,
    pub boot_cnt: u8,
    pub fetch_addr: u32,
    pub al_pc: u32,
    pub al_word: u32,
    pub al_addr: u32,
    pub al_valid: bool,
    pub fifo0_data: u32,
    pub fifo0_addr: u32,
    pub fifo0_valid: bool,
    pub fifo1_data: u32,
    pub fifo1_addr: u32,
    pub fifo1_valid: bool,
    pub capture_valid: bool,
    pub capture_addr: u32,
    pub id_present: bool,
    pub id_pc: u32,
    pub id_insn: u32,
    pub id_raw: u32,
    pub id_len: u8,
    pub id_op: u8,
    pub id_alu_op: u8,
    pub id_rd: u8,
    pub id_rs1: u8,
    pub id_rs2: u8,
    pub id_imm: u32,
    pub id_rs1_used: bool,
    pub id_rs2_used: bool,
    pub id_writes: bool,
    pub id_imm_op: bool,
    pub id_size: u8,
    pub id_sign: bool,
    pub id_target: u32,
    pub id_csr_status: bool,
    pub id_flush_delay: u8,
    pub id_trap_cause: u32,
    pub id_counts: bool,
    pub id_seq: u64,
    pub ex_present: bool,
    pub ex_pc: u32,
    pub ex_insn: u32,
    pub ex_len: u8,
    pub ex_op: u8,
    pub ex_alu_op: u8,
    pub ex_rd: u8,
    pub ex_rs1: u8,
    pub ex_rs2: u8,
    pub ex_imm: u32,
    pub ex_writes: bool,
    pub ex_result: u32,
    pub ex_op_a: u32,
    pub ex_op_b: u32,
    pub ex_addr: u32,
    pub ex_wdata: u32,
    pub ex_size: u8,
    pub ex_sign: bool,
    pub ex_load: bool,
    pub ex_store: bool,
    pub ex_cycles_left: u8,
    pub ex_misaligned: bool,
    pub ex_second_beat: bool,
    pub ex_branch_taken: bool,
    pub ex_target: u32,
    pub ex_csr_status: bool,
    pub ex_csr_write: bool,
    pub ex_csr_wdata: u32,
    pub ex_flush_delay: u8,
    pub ex_trap_cause: u32,
    pub ex_counts: bool,
    pub wb_present: bool,
    pub wb_pc: u32,
    pub wb_rd: u8,
    pub wb_writes: bool,
    pub wb_addr: u32,
    pub wb_size: u8,
    pub wb_sign: bool,
    pub wb_misaligned: bool,
    pub wb_first_word: u32,
    pub wb_result: u32,
    pub csr_mstatus: u32,
    pub csr_mie: u32,
    pub csr_mtvec: u32,
    pub csr_mscratch: u32,
    pub csr_mepc: u32,
    pub csr_mcause: u32,
    pub csr_mtval: u32,
    pub csr_mip: u32,
    pub csr_mcountinhibit: u32,
    pub csr_mhpmevent3: u32,
    pub csr_mcycle: u64,
    pub csr_minstret: u64,
    pub csr_mhpmcounter3: u64,
}

impl CpuState {
    pub const fn zero() -> Self {
        CpuState {
            trap: false,
            count_cycle: 0,
            count_instr: 0,
            count_id: 0,
            reg_pc: 0,
            cpuregs: [0; 32],
            pc_if: 0,
            pc_id: 0,
            id_valid: true,
            is_decoding: false,
            pc_valid: false,
            instr_req: false,
            instr_gnt: false,
            instr_addr: 4,
            data_req: false,
            data_gnt: false,
            data_we: false,
            data_be: 0xf,
            data_addr: 0,
            data_wdata: 0,
            ctrl_state: CTRL_BOOT,
            ctrl_wait: 0,
            restart_pc: 0,
            stall_reason: 0,
            boot_cnt: 0,
            fetch_addr: 0,
            al_pc: 0,
            al_word: 0,
            al_addr: 0,
            al_valid: false,
            fifo0_data: 0,
            fifo0_addr: 0,
            fifo0_valid: false,
            fifo1_data: 0,
            fifo1_addr: 0,
            fifo1_valid: false,
            capture_valid: false,
            capture_addr: 0,
            id_present: false,
            id_pc: 0,
            id_insn: 0,
            id_raw: 0,
            id_len: 0,
            id_op: 0,
            id_alu_op: 0,
            id_rd: 0,
            id_rs1: 0,
            id_rs2: 0,
            id_imm: 0,
            id_rs1_used: false,
            id_rs2_used: false,
            id_writes: false,
            id_imm_op: false,
            id_size: 0,
            id_sign: false,
            id_target: 0,
            id_csr_status: false,
            id_flush_delay: 0,
            id_trap_cause: 0,
            id_counts: false,
            id_seq: 0,
            ex_present: false,
            ex_pc: 0,
            ex_insn: 0,
            ex_len: 0,
            ex_op: 0,
            ex_alu_op: 0,
            ex_rd: 0,
            ex_rs1: 0,
            ex_rs2: 0,
            ex_imm: 0,
            ex_writes: false,
            ex_result: 0,
            ex_op_a: 0,
            ex_op_b: 0,
            ex_addr: 0,
            ex_wdata: 0,
            ex_size: 0,
            ex_sign: false,
            ex_load: false,
            ex_store: false,
            ex_cycles_left: 0,
            ex_misaligned: false,
            ex_second_beat: false,
            ex_branch_taken: false,
            ex_target: 0,
            ex_csr_status: false,
            ex_csr_write: false,
            ex_csr_wdata: 0,
            ex_flush_delay: 0,
            ex_trap_cause: 0,
            ex_counts: false,
            wb_present: false,
            wb_pc: 0,
            wb_rd: 0,
            wb_writes: false,
            wb_addr: 0,
            wb_size: 0,
            wb_sign: false,
            wb_misaligned: false,
            wb_first_word: 0,
            wb_result: 0,
            csr_mstatus: 0x0000_1800,
            csr_mie: 0,
            csr_mtvec: 0,
            csr_mscratch: 0,
            csr_mepc: 0,
            csr_mcause: 0,
            csr_mtval: 0,
            csr_mip: 0,
            csr_mcountinhibit: 0,
            csr_mhpmevent3: 0,
            csr_mcycle: 0,
            csr_minstret: 0,
            csr_mhpmcounter3: 0,
        }
    }
}

// Dual OBI interface between cpu and testbench, sampled once
// per cycle: the cpu presents its registered instr/data
// requests, the testbench returns its registered responses
// (rvalid/rdata for the previous cycle's requests, resetn) and
// latches the requests' effects for the next cycle.
#[derive(Clone, Copy, Debug, ClTrace)]
pub struct ObiReq {
    pub instr_req: bool,
    pub instr_addr: u32,
    pub data_req: bool,
    pub data_we: bool,
    pub data_be: u8,
    pub data_addr: u32,
    pub data_wdata: u32,
}

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct ObiResp {
    pub resetn: bool,
    pub instr_rvalid: bool,
    pub instr_rdata: u32,
    pub data_rvalid: bool,
    pub data_rdata: u32,
}

// ============================ CPU ============================

#[cl_component]
pub struct Cv32e40pCL {
    #[state(default = false)]
    pub trap: bool,
    #[state(default = 0)]
    pub count_cycle: u64,
    #[state(default = 0)]
    pub count_instr: u64,
    #[state(default = 0)]
    pub count_id: u64,
    #[state(default = 0)]
    pub reg_pc: u32,
    #[state(default = [0; 32])]
    pub cpuregs: [u32; 32],
    #[state(default = 0)]
    pub pc_if: u32,
    #[state(default = 0)]
    pub pc_id: u32,
    #[state(default = true)]
    pub id_valid: bool,
    #[state(default = false)]
    pub is_decoding: bool,
    #[state(default = false)]
    pub pc_valid: bool,
    #[state(default = false)]
    pub instr_req: bool,
    #[state(default = false)]
    pub instr_gnt: bool,
    #[state(default = 4)]
    pub instr_addr: u32,
    #[state(default = false)]
    pub data_req: bool,
    #[state(default = false)]
    pub data_gnt: bool,
    #[state(default = false)]
    pub data_we: bool,
    #[state(default = 0xf)]
    pub data_be: u8,
    #[state(default = 0)]
    pub data_addr: u32,
    #[state(default = 0)]
    pub data_wdata: u32,
    #[state(default = CTRL_BOOT)]
    pub ctrl_state: u8,
    #[state(default = 0)]
    pub ctrl_wait: u8,
    #[state(default = 0)]
    pub restart_pc: u32,
    #[state(default = 0)]
    pub stall_reason: u8,
    #[state(default = 0)]
    pub boot_cnt: u8,
    #[state(default = 0)]
    pub fetch_addr: u32,
    #[state(default = 0)]
    pub al_pc: u32,
    #[state(default = 0)]
    pub al_word: u32,
    #[state(default = 0)]
    pub al_addr: u32,
    #[state(default = false)]
    pub al_valid: bool,
    #[state(default = 0)]
    pub fifo0_data: u32,
    #[state(default = 0)]
    pub fifo0_addr: u32,
    #[state(default = false)]
    pub fifo0_valid: bool,
    #[state(default = 0)]
    pub fifo1_data: u32,
    #[state(default = 0)]
    pub fifo1_addr: u32,
    #[state(default = false)]
    pub fifo1_valid: bool,
    #[state(default = false)]
    pub capture_valid: bool,
    #[state(default = 0)]
    pub capture_addr: u32,
    #[state(default = false)]
    pub id_present: bool,
    #[state(default = 0)]
    pub id_pc: u32,
    #[state(default = 0)]
    pub id_insn: u32,
    #[state(default = 0)]
    pub id_raw: u32,
    #[state(default = 0)]
    pub id_len: u8,
    #[state(default = 0)]
    pub id_op: u8,
    #[state(default = 0)]
    pub id_alu_op: u8,
    #[state(default = 0)]
    pub id_rd: u8,
    #[state(default = 0)]
    pub id_rs1: u8,
    #[state(default = 0)]
    pub id_rs2: u8,
    #[state(default = 0)]
    pub id_imm: u32,
    #[state(default = false)]
    pub id_rs1_used: bool,
    #[state(default = false)]
    pub id_rs2_used: bool,
    #[state(default = false)]
    pub id_writes: bool,
    #[state(default = false)]
    pub id_imm_op: bool,
    #[state(default = 0)]
    pub id_size: u8,
    #[state(default = false)]
    pub id_sign: bool,
    #[state(default = 0)]
    pub id_target: u32,
    #[state(default = false)]
    pub id_csr_status: bool,
    #[state(default = 0)]
    pub id_flush_delay: u8,
    #[state(default = 0)]
    pub id_trap_cause: u32,
    #[state(default = false)]
    pub id_counts: bool,
    #[state(default = 0)]
    pub id_seq: u64,
    #[state(default = false)]
    pub ex_present: bool,
    #[state(default = 0)]
    pub ex_pc: u32,
    #[state(default = 0)]
    pub ex_insn: u32,
    #[state(default = 0)]
    pub ex_len: u8,
    #[state(default = 0)]
    pub ex_op: u8,
    #[state(default = 0)]
    pub ex_alu_op: u8,
    #[state(default = 0)]
    pub ex_rd: u8,
    #[state(default = 0)]
    pub ex_rs1: u8,
    #[state(default = 0)]
    pub ex_rs2: u8,
    #[state(default = 0)]
    pub ex_imm: u32,
    #[state(default = false)]
    pub ex_writes: bool,
    #[state(default = 0)]
    pub ex_result: u32,
    #[state(default = 0)]
    pub ex_op_a: u32,
    #[state(default = 0)]
    pub ex_op_b: u32,
    #[state(default = 0)]
    pub ex_addr: u32,
    #[state(default = 0)]
    pub ex_wdata: u32,
    #[state(default = 0)]
    pub ex_size: u8,
    #[state(default = false)]
    pub ex_sign: bool,
    #[state(default = false)]
    pub ex_load: bool,
    #[state(default = false)]
    pub ex_store: bool,
    #[state(default = 0)]
    pub ex_cycles_left: u8,
    #[state(default = false)]
    pub ex_misaligned: bool,
    #[state(default = false)]
    pub ex_second_beat: bool,
    #[state(default = false)]
    pub ex_branch_taken: bool,
    #[state(default = 0)]
    pub ex_target: u32,
    #[state(default = false)]
    pub ex_csr_status: bool,
    #[state(default = false)]
    pub ex_csr_write: bool,
    #[state(default = 0)]
    pub ex_csr_wdata: u32,
    #[state(default = 0)]
    pub ex_flush_delay: u8,
    #[state(default = 0)]
    pub ex_trap_cause: u32,
    #[state(default = false)]
    pub ex_counts: bool,
    #[state(default = false)]
    pub wb_present: bool,
    #[state(default = 0)]
    pub wb_pc: u32,
    #[state(default = 0)]
    pub wb_rd: u8,
    #[state(default = false)]
    pub wb_writes: bool,
    #[state(default = 0)]
    pub wb_addr: u32,
    #[state(default = 0)]
    pub wb_size: u8,
    #[state(default = false)]
    pub wb_sign: bool,
    #[state(default = false)]
    pub wb_misaligned: bool,
    #[state(default = 0)]
    pub wb_first_word: u32,
    #[state(default = 0)]
    pub wb_result: u32,
    #[state(default = 0x0000_1800)]
    pub csr_mstatus: u32,
    #[state(default = 0)]
    pub csr_mie: u32,
    #[state(default = 0)]
    pub csr_mtvec: u32,
    #[state(default = 0)]
    pub csr_mscratch: u32,
    #[state(default = 0)]
    pub csr_mepc: u32,
    #[state(default = 0)]
    pub csr_mcause: u32,
    #[state(default = 0)]
    pub csr_mtval: u32,
    #[state(default = 0)]
    pub csr_mip: u32,
    #[state(default = 0)]
    pub csr_mcountinhibit: u32,
    #[state(default = 0)]
    pub csr_mhpmevent3: u32,
    #[state(default = 0)]
    pub csr_mcycle: u64,
    #[state(default = 0)]
    pub csr_minstret: u64,
    #[state(default = 0)]
    pub csr_mhpmcounter3: u64,
    #[pending]
    pub next_state: Pending<CpuState>,
    #[caller]
    pub bus: Caller<ObiReq, ObiResp>,
}

impl Cv32e40pCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl Cv32e40pCL {
    #[once]
    pub fn up_cpu(&mut self) {
        let s = CpuState {
            trap: self.trap,
            count_cycle: self.count_cycle,
            count_instr: self.count_instr,
            count_id: self.count_id,
            reg_pc: self.reg_pc,
            cpuregs: self.cpuregs,
            pc_if: self.pc_if,
            pc_id: self.pc_id,
            id_valid: self.id_valid,
            is_decoding: self.is_decoding,
            pc_valid: self.pc_valid,
            instr_req: self.instr_req,
            instr_gnt: self.instr_gnt,
            instr_addr: self.instr_addr,
            data_req: self.data_req,
            data_gnt: self.data_gnt,
            data_we: self.data_we,
            data_be: self.data_be,
            data_addr: self.data_addr,
            data_wdata: self.data_wdata,
            ctrl_state: self.ctrl_state,
            ctrl_wait: self.ctrl_wait,
            restart_pc: self.restart_pc,
            stall_reason: self.stall_reason,
            boot_cnt: self.boot_cnt,
            fetch_addr: self.fetch_addr,
            al_pc: self.al_pc,
            al_word: self.al_word,
            al_addr: self.al_addr,
            al_valid: self.al_valid,
            fifo0_data: self.fifo0_data,
            fifo0_addr: self.fifo0_addr,
            fifo0_valid: self.fifo0_valid,
            fifo1_data: self.fifo1_data,
            fifo1_addr: self.fifo1_addr,
            fifo1_valid: self.fifo1_valid,
            capture_valid: self.capture_valid,
            capture_addr: self.capture_addr,
            id_present: self.id_present,
            id_pc: self.id_pc,
            id_insn: self.id_insn,
            id_raw: self.id_raw,
            id_len: self.id_len,
            id_op: self.id_op,
            id_alu_op: self.id_alu_op,
            id_rd: self.id_rd,
            id_rs1: self.id_rs1,
            id_rs2: self.id_rs2,
            id_imm: self.id_imm,
            id_rs1_used: self.id_rs1_used,
            id_rs2_used: self.id_rs2_used,
            id_writes: self.id_writes,
            id_imm_op: self.id_imm_op,
            id_size: self.id_size,
            id_sign: self.id_sign,
            id_target: self.id_target,
            id_csr_status: self.id_csr_status,
            id_flush_delay: self.id_flush_delay,
            id_trap_cause: self.id_trap_cause,
            id_counts: self.id_counts,
            id_seq: self.id_seq,
            ex_present: self.ex_present,
            ex_pc: self.ex_pc,
            ex_insn: self.ex_insn,
            ex_len: self.ex_len,
            ex_op: self.ex_op,
            ex_alu_op: self.ex_alu_op,
            ex_rd: self.ex_rd,
            ex_rs1: self.ex_rs1,
            ex_rs2: self.ex_rs2,
            ex_imm: self.ex_imm,
            ex_writes: self.ex_writes,
            ex_result: self.ex_result,
            ex_op_a: self.ex_op_a,
            ex_op_b: self.ex_op_b,
            ex_addr: self.ex_addr,
            ex_wdata: self.ex_wdata,
            ex_size: self.ex_size,
            ex_sign: self.ex_sign,
            ex_load: self.ex_load,
            ex_store: self.ex_store,
            ex_cycles_left: self.ex_cycles_left,
            ex_misaligned: self.ex_misaligned,
            ex_second_beat: self.ex_second_beat,
            ex_branch_taken: self.ex_branch_taken,
            ex_target: self.ex_target,
            ex_csr_status: self.ex_csr_status,
            ex_csr_write: self.ex_csr_write,
            ex_csr_wdata: self.ex_csr_wdata,
            ex_flush_delay: self.ex_flush_delay,
            ex_trap_cause: self.ex_trap_cause,
            ex_counts: self.ex_counts,
            wb_present: self.wb_present,
            wb_pc: self.wb_pc,
            wb_rd: self.wb_rd,
            wb_writes: self.wb_writes,
            wb_addr: self.wb_addr,
            wb_size: self.wb_size,
            wb_sign: self.wb_sign,
            wb_misaligned: self.wb_misaligned,
            wb_first_word: self.wb_first_word,
            wb_result: self.wb_result,
            csr_mstatus: self.csr_mstatus,
            csr_mie: self.csr_mie,
            csr_mtvec: self.csr_mtvec,
            csr_mscratch: self.csr_mscratch,
            csr_mepc: self.csr_mepc,
            csr_mcause: self.csr_mcause,
            csr_mtval: self.csr_mtval,
            csr_mip: self.csr_mip,
            csr_mcountinhibit: self.csr_mcountinhibit,
            csr_mhpmevent3: self.csr_mhpmevent3,
            csr_mcycle: self.csr_mcycle,
            csr_minstret: self.csr_minstret,
            csr_mhpmcounter3: self.csr_mhpmcounter3,
        };
        let req = ObiReq {
            instr_req: s.instr_req,
            instr_addr: s.instr_addr,
            data_req: s.data_req,
            data_we: s.data_we,
            data_be: s.data_be,
            data_addr: s.data_addr,
            data_wdata: s.data_wdata,
        };
        let resp = self.bus.try_call(req).expect("testbench always accepts");
        let mut n = s;
        if !resp.resetn {
            n = CpuState {
                trap: false,
                count_cycle: 0,
                count_instr: 0,
                count_id: 0,
                reg_pc: 0,
                cpuregs: [0; 32],
                pc_if: 0,
                pc_id: 0,
                id_valid: true,
                is_decoding: false,
                pc_valid: false,
                instr_req: false,
                instr_gnt: false,
                instr_addr: 4,
                data_req: false,
                data_gnt: false,
                data_we: false,
                data_be: 0xf,
                data_addr: 0,
                data_wdata: 0,
                ctrl_state: CTRL_BOOT,
                ctrl_wait: 0,
                restart_pc: 0,
                stall_reason: 0,
                boot_cnt: 0,
                fetch_addr: 0,
                al_pc: 0,
                al_word: 0,
                al_addr: 0,
                al_valid: false,
                fifo0_data: 0,
                fifo0_addr: 0,
                fifo0_valid: false,
                fifo1_data: 0,
                fifo1_addr: 0,
                fifo1_valid: false,
                capture_valid: false,
                capture_addr: 0,
                id_present: false,
                id_pc: 0,
                id_insn: 0,
                id_raw: 0,
                id_len: 0,
                id_op: 0,
                id_alu_op: 0,
                id_rd: 0,
                id_rs1: 0,
                id_rs2: 0,
                id_imm: 0,
                id_rs1_used: false,
                id_rs2_used: false,
                id_writes: false,
                id_imm_op: false,
                id_size: 0,
                id_sign: false,
                id_target: 0,
                id_csr_status: false,
                id_flush_delay: 0,
                id_trap_cause: 0,
                id_counts: false,
                id_seq: 0,
                ex_present: false,
                ex_pc: 0,
                ex_insn: 0,
                ex_len: 0,
                ex_op: 0,
                ex_alu_op: 0,
                ex_rd: 0,
                ex_rs1: 0,
                ex_rs2: 0,
                ex_imm: 0,
                ex_writes: false,
                ex_result: 0,
                ex_op_a: 0,
                ex_op_b: 0,
                ex_addr: 0,
                ex_wdata: 0,
                ex_size: 0,
                ex_sign: false,
                ex_load: false,
                ex_store: false,
                ex_cycles_left: 0,
                ex_misaligned: false,
                ex_second_beat: false,
                ex_branch_taken: false,
                ex_target: 0,
                ex_csr_status: false,
                ex_csr_write: false,
                ex_csr_wdata: 0,
                ex_flush_delay: 0,
                ex_trap_cause: 0,
                ex_counts: false,
                wb_present: false,
                wb_pc: 0,
                wb_rd: 0,
                wb_writes: false,
                wb_addr: 0,
                wb_size: 0,
                wb_sign: false,
                wb_misaligned: false,
                wb_first_word: 0,
                wb_result: 0,
                csr_mstatus: 0x0000_1800,
                csr_mie: 0,
                csr_mtvec: 0,
                csr_mscratch: 0,
                csr_mepc: 0,
                csr_mcause: 0,
                csr_mtval: 0,
                csr_mip: 0,
                csr_mcountinhibit: 0,
                csr_mhpmevent3: 0,
                csr_mcycle: 0,
                csr_minstret: 0,
                csr_mhpmcounter3: 0,
            };
            n.boot_cnt = s.boot_cnt + 1;
            if n.boot_cnt >= 10 {
                n.count_cycle = 1;
                n.csr_mcycle = 1;
            }
        } else if s.ctrl_state == CTRL_BOOT {
            // First cycle after reset release was the dead cycle
            // (row 10); issue the boot fetch for row 11.
            n = CpuState {
                trap: false,
                count_cycle: 0,
                count_instr: 0,
                count_id: 0,
                reg_pc: 0,
                cpuregs: [0; 32],
                pc_if: 0,
                pc_id: 0,
                id_valid: true,
                is_decoding: false,
                pc_valid: false,
                instr_req: false,
                instr_gnt: false,
                instr_addr: 4,
                data_req: false,
                data_gnt: false,
                data_we: false,
                data_be: 0xf,
                data_addr: 0,
                data_wdata: 0,
                ctrl_state: CTRL_BOOT,
                ctrl_wait: 0,
                restart_pc: 0,
                stall_reason: 0,
                boot_cnt: 0,
                fetch_addr: 0,
                al_pc: 0,
                al_word: 0,
                al_addr: 0,
                al_valid: false,
                fifo0_data: 0,
                fifo0_addr: 0,
                fifo0_valid: false,
                fifo1_data: 0,
                fifo1_addr: 0,
                fifo1_valid: false,
                capture_valid: false,
                capture_addr: 0,
                id_present: false,
                id_pc: 0,
                id_insn: 0,
                id_raw: 0,
                id_len: 0,
                id_op: 0,
                id_alu_op: 0,
                id_rd: 0,
                id_rs1: 0,
                id_rs2: 0,
                id_imm: 0,
                id_rs1_used: false,
                id_rs2_used: false,
                id_writes: false,
                id_imm_op: false,
                id_size: 0,
                id_sign: false,
                id_target: 0,
                id_csr_status: false,
                id_flush_delay: 0,
                id_trap_cause: 0,
                id_counts: false,
                id_seq: 0,
                ex_present: false,
                ex_pc: 0,
                ex_insn: 0,
                ex_len: 0,
                ex_op: 0,
                ex_alu_op: 0,
                ex_rd: 0,
                ex_rs1: 0,
                ex_rs2: 0,
                ex_imm: 0,
                ex_writes: false,
                ex_result: 0,
                ex_op_a: 0,
                ex_op_b: 0,
                ex_addr: 0,
                ex_wdata: 0,
                ex_size: 0,
                ex_sign: false,
                ex_load: false,
                ex_store: false,
                ex_cycles_left: 0,
                ex_misaligned: false,
                ex_second_beat: false,
                ex_branch_taken: false,
                ex_target: 0,
                ex_csr_status: false,
                ex_csr_write: false,
                ex_csr_wdata: 0,
                ex_flush_delay: 0,
                ex_trap_cause: 0,
                ex_counts: false,
                wb_present: false,
                wb_pc: 0,
                wb_rd: 0,
                wb_writes: false,
                wb_addr: 0,
                wb_size: 0,
                wb_sign: false,
                wb_misaligned: false,
                wb_first_word: 0,
                wb_result: 0,
                csr_mstatus: 0x0000_1800,
                csr_mie: 0,
                csr_mtvec: 0,
                csr_mscratch: 0,
                csr_mepc: 0,
                csr_mcause: 0,
                csr_mtval: 0,
                csr_mip: 0,
                csr_mcountinhibit: 0,
                csr_mhpmevent3: 0,
                csr_mcycle: 0,
                csr_minstret: 0,
                csr_mhpmcounter3: 0,
            };
            n.ctrl_state = CTRL_DECODE;
            n.boot_cnt = 11;
            n.count_cycle = 2;
            n.csr_mcycle = 2;
            n.instr_req = true;
            n.instr_gnt = true;
            n.instr_addr = 0;
            n.fetch_addr = 4;
            n.al_pc = 0;
            n.pc_if = 0;
            n.capture_valid = false;
        } else if s.ctrl_state == CTRL_HALTED {
            n.count_cycle = s.count_cycle + 1;
            if s.csr_mcountinhibit & 1 == 0 {
                n.csr_mcycle = s.csr_mcycle + 1;
            }
            n.instr_req = false;
            n.instr_gnt = false;
            n.data_req = false;
            n.data_gnt = false;
            n.pc_valid = false;
            n.id_valid = true;
            n.is_decoding = false;
            n.stall_reason = STALL_FLUSH;
        } else {
            n.count_cycle = s.count_cycle + 1;
            if s.csr_mcountinhibit & 1 == 0 {
                n.csr_mcycle = s.csr_mcycle + 1;
            }
            // Fetch queue locals: aligner word + FIFO0 + FIFO1.
            let mut q0d = s.al_word;
            let mut q0a = s.al_addr;
            let mut q0v = s.al_valid;
            let mut q1d = s.fifo0_data;
            let mut q1a = s.fifo0_addr;
            let mut q1v = s.fifo0_valid;
            let mut q2d = s.fifo1_data;
            let mut q2a = s.fifo1_addr;
            let mut q2v = s.fifo1_valid;
            let mut qcount: u32 = (q0v as u32) + (q1v as u32) + (q2v as u32);
            let mut al_pc = s.al_pc;
            let mut flush_fetch = false;
            let mut req_issued = false;

            // WB load result (resp is this cycle's rvalid) and
            // its register-file write at the end of this cycle.
            let wb_result = pure::load_result(
                if s.wb_misaligned {
                    s.wb_first_word
                } else {
                    resp.data_rdata
                },
                resp.data_rdata,
                s.wb_addr,
                s.wb_size,
                s.wb_sign,
            );
            if s.wb_present {
                n.wb_result = wb_result;
                if s.wb_writes && s.wb_rd != 0 {
                    n.cpuregs[s.wb_rd as usize] = wb_result;
                }
            }
            // CSR read value for the EX instruction this cycle.
            let ex_csr_read = match s.ex_imm {
                0x300 => s.csr_mstatus,
                0x301 => 0x4000_1104,
                0x304 => s.csr_mie,
                0x305 => s.csr_mtvec,
                0x340 => s.csr_mscratch,
                0x341 => s.csr_mepc,
                0x342 => s.csr_mcause,
                0x343 => s.csr_mtval,
                0x344 => s.csr_mip,
                0xb00 | 0xc00 => s.csr_mcycle as u32,
                0xb02 | 0xc02 => s.csr_minstret as u32,
                0xb03 | 0xc03 => s.csr_mhpmcounter3 as u32,
                0xb20 => s.csr_mcountinhibit,
                0xb23 => s.csr_mhpmevent3,
                0xb80 | 0xc80 => (s.csr_mcycle >> 32) as u32,
                0xb82 | 0xc82 => (s.csr_minstret >> 32) as u32,
                0xb83 | 0xc83 => (s.csr_mhpmcounter3 >> 32) as u32,
                _ => 0,
            };
            // EX completion at the end of this cycle.
            let ex_final = s.ex_present && s.ex_cycles_left <= 1;
            if ex_final {
                if s.ex_writes && !s.ex_load && s.ex_rd != 0 {
                    n.cpuregs[s.ex_rd as usize] = if s.ex_op == OP_CSR {
                        ex_csr_read
                    } else {
                        s.ex_result
                    };
                }
                if s.ex_counts {
                    n.count_instr = s.count_instr + 1;
                    if s.csr_mcountinhibit & 4 == 0 {
                        n.csr_minstret = s.csr_minstret + 1;
                    }
                }
                if s.ex_op == OP_CSR && s.ex_csr_write {
                    let v = s.ex_csr_wdata;
                    match s.ex_imm {
                        0x300 => n.csr_mstatus = v & 0x1888,
                        0x304 => n.csr_mie = v & 0x888,
                        0x305 => n.csr_mtvec = v & !3,
                        0x340 => n.csr_mscratch = v,
                        0x341 => n.csr_mepc = v & !1,
                        0x342 => n.csr_mcause = v,
                        0x343 => n.csr_mtval = v,
                        0x344 => n.csr_mip = v & 0x888,
                        0xb00 => n.csr_mcycle = (s.csr_mcycle & 0xffff_ffff_0000_0000) | v as u64,
                        0xb02 => {
                            n.csr_minstret = (n.csr_minstret & 0xffff_ffff_0000_0000) | v as u64
                        }
                        0xb03 => {
                            n.csr_mhpmcounter3 =
                                (s.csr_mhpmcounter3 & 0xffff_ffff_0000_0000) | v as u64
                        }
                        0xb20 => n.csr_mcountinhibit = v & 0xd,
                        0xb23 => n.csr_mhpmevent3 = v,
                        0xb80 => n.csr_mcycle = (s.csr_mcycle & 0xffff_ffff) | ((v as u64) << 32),
                        0xb82 => {
                            n.csr_minstret = (n.csr_minstret & 0xffff_ffff) | ((v as u64) << 32)
                        }
                        0xb83 => {
                            n.csr_mhpmcounter3 =
                                (s.csr_mhpmcounter3 & 0xffff_ffff) | ((v as u64) << 32)
                        }
                        _ => {}
                    }
                }
                if s.ex_op == OP_ECALL || s.ex_op == OP_EBREAK || s.ex_op == OP_ILLEGAL {
                    if s.csr_mtvec == 0 {
                        // No handler installed: terminal trap
                        // instead of fetching the reset vector.
                        n.trap = true;
                        n.ctrl_state = CTRL_HALTED;
                    } else {
                        n.csr_mepc = s.ex_pc;
                        n.csr_mcause = s.ex_trap_cause;
                        n.csr_mtval = if s.ex_op == OP_ILLEGAL { s.ex_insn } else { 0 };
                        let mie = (s.csr_mstatus >> 3) & 1;
                        n.csr_mstatus = (s.csr_mstatus & !0x1888) | (mie << 7) | (3 << 11);
                    }
                }
                if s.ex_op == OP_MRET {
                    let mpie = (s.csr_mstatus >> 7) & 1;
                    n.csr_mstatus = (s.csr_mstatus & !0x1888) | (mpie << 3) | (1 << 7) | (3 << 11);
                }
            }
            // WB slot next cycle: a completing load.
            n.wb_present = ex_final && s.ex_load;
            if n.wb_present {
                n.wb_pc = s.ex_pc;
                n.wb_rd = s.ex_rd;
                n.wb_writes = s.ex_writes;
                n.wb_addr = s.ex_addr;
                n.wb_size = s.ex_size;
                n.wb_sign = s.ex_sign;
                n.wb_misaligned = s.ex_misaligned;
                n.wb_first_word = if s.ex_misaligned { resp.data_rdata } else { 0 };
                n.wb_result = 0;
            }
            // EX slot next cycle: continuing multi-cycle first.
            n.ex_present = false;
            n.ex_cycles_left = 0;
            n.ex_second_beat = false;
            if s.ex_present && !ex_final {
                n.ex_present = true;
                n.ex_cycles_left = s.ex_cycles_left - 1;
                n.ex_second_beat = s.ex_misaligned && s.ex_cycles_left == 2;
            }
            // ID issue this cycle -> EX slot next cycle.
            let mut id_free_next = !s.id_present;
            let mut extract_allowed = s.ctrl_state == CTRL_DECODE || s.ctrl_state == CTRL_REDIRECT;
            if s.pc_valid {
                let ex_fwd_valid = ex_final && s.ex_writes && !s.ex_load;
                let ex_fwd_val = if s.ex_op == OP_CSR {
                    ex_csr_read
                } else {
                    s.ex_result
                };
                let rs1_val = if s.id_rs1 == 0 {
                    0
                } else if ex_fwd_valid && s.ex_rd == s.id_rs1 {
                    ex_fwd_val
                } else if s.wb_present && s.wb_writes && s.wb_rd == s.id_rs1 {
                    wb_result
                } else {
                    s.cpuregs[s.id_rs1 as usize]
                };
                let rs2_val = if s.id_rs2 == 0 {
                    0
                } else if ex_fwd_valid && s.ex_rd == s.id_rs2 {
                    ex_fwd_val
                } else if s.wb_present && s.wb_writes && s.wb_rd == s.id_rs2 {
                    wb_result
                } else {
                    s.cpuregs[s.id_rs2 as usize]
                };
                let op_b = if s.id_imm_op { s.id_imm } else { rs2_val };
                n.ex_present = true;
                n.ex_pc = s.id_pc;
                n.ex_insn = s.id_insn;
                n.ex_len = s.id_len;
                n.ex_op = s.id_op;
                n.ex_alu_op = s.id_alu_op;
                n.ex_rd = s.id_rd;
                n.ex_rs1 = s.id_rs1;
                n.ex_rs2 = s.id_rs2;
                n.ex_imm = s.id_imm;
                n.ex_writes = s.id_writes;
                n.ex_op_a = rs1_val;
                n.ex_op_b = op_b;
                n.ex_addr = rs1_val.wrapping_add(s.id_imm);
                n.ex_wdata = rs2_val;
                n.ex_size = s.id_size;
                n.ex_sign = s.id_sign;
                n.ex_load = s.id_op == OP_LOAD;
                n.ex_store = s.id_op == OP_STORE;
                n.ex_misaligned =
                    (n.ex_load || n.ex_store) && pure::misaligned(n.ex_addr, s.id_size);
                n.ex_second_beat = false;
                n.ex_branch_taken =
                    s.id_op == OP_BRANCH && pure::branch_taken(s.id_alu_op, rs1_val, rs2_val);
                n.ex_target = if s.id_op == OP_BRANCH {
                    s.id_pc.wrapping_add(s.id_imm)
                } else {
                    s.id_target
                };
                n.ex_csr_status = s.id_csr_status;
                n.ex_flush_delay = s.id_flush_delay;
                n.ex_trap_cause = s.id_trap_cause;
                n.ex_counts = s.id_counts;
                n.ex_result = match s.id_op {
                    OP_ALU => pure::alu_result(s.id_alu_op, rs1_val, op_b, s.id_pc, s.id_imm),
                    OP_JAL | OP_JALR => s.id_pc.wrapping_add(s.id_len as u32),
                    _ => 0,
                };
                n.ex_cycles_left = if s.id_op == OP_ALU
                    && (s.id_alu_op == 11 || s.id_alu_op == 12 || s.id_alu_op == 13)
                {
                    5
                } else if s.id_op == OP_ALU && s.id_alu_op >= 14 && s.id_alu_op <= 17 {
                    pure::div_latency(rs1_val, rs2_val, s.id_alu_op == 14 || s.id_alu_op == 16)
                } else if n.ex_misaligned {
                    2
                } else {
                    1
                };
                // CSR write data (old value from this cycle).
                n.ex_csr_write = false;
                n.ex_csr_wdata = 0;
                if s.id_op == OP_CSR {
                    let old = match s.id_imm {
                        0x300 => s.csr_mstatus,
                        0x301 => 0x4000_1104,
                        0x304 => s.csr_mie,
                        0x305 => s.csr_mtvec,
                        0x340 => s.csr_mscratch,
                        0x341 => s.csr_mepc,
                        0x342 => s.csr_mcause,
                        0x343 => s.csr_mtval,
                        0x344 => s.csr_mip,
                        0xb00 | 0xc00 => s.csr_mcycle as u32,
                        0xb02 | 0xc02 => s.csr_minstret as u32,
                        0xb03 | 0xc03 => s.csr_mhpmcounter3 as u32,
                        0xb20 => s.csr_mcountinhibit,
                        0xb23 => s.csr_mhpmevent3,
                        0xb80 | 0xc80 => (s.csr_mcycle >> 32) as u32,
                        0xb82 | 0xc82 => (s.csr_minstret >> 32) as u32,
                        0xb83 | 0xc83 => (s.csr_mhpmcounter3 >> 32) as u32,
                        _ => 0,
                    };
                    let a = if s.id_alu_op >= 5 {
                        s.id_rs1 as u32
                    } else {
                        rs1_val
                    };
                    n.ex_csr_write = s.id_alu_op == 1 || s.id_alu_op == 5 || s.id_rs1 != 0;
                    n.ex_csr_wdata = match s.id_alu_op {
                        1 | 5 => a,
                        2 | 6 => old | a,
                        _ => old & !a,
                    };
                }
                n.count_id = s.count_id + 1;
                id_free_next = true;
                if s.id_op == OP_JAL || s.id_op == OP_JALR {
                    // Fetch was redirected in the issue cycle;
                    // wait for the target to arrive in ID.
                    extract_allowed = false;
                    n.ctrl_state = CTRL_REDIRECT;
                } else if s.id_op == OP_BRANCH && n.ex_branch_taken {
                    flush_fetch = true;
                    q0v = false;
                    q1v = false;
                    q2v = false;
                    qcount = 0;
                    al_pc = n.ex_target;
                    n.ctrl_state = CTRL_REDIRECT;
                    n.instr_req = true;
                    n.instr_gnt = true;
                    n.instr_addr = al_pc & !3;
                    n.fetch_addr = (al_pc & !3).wrapping_add(4);
                    n.capture_valid = false;
                    extract_allowed = false;
                    req_issued = true;
                } else if s.id_flush_delay != 0 {
                    flush_fetch = true;
                    q0v = false;
                    q1v = false;
                    q2v = false;
                    qcount = 0;
                    let restart = match s.id_op {
                        OP_ECALL | OP_EBREAK | OP_ILLEGAL => s.csr_mtvec,
                        OP_MRET => s.csr_mepc,
                        _ => s.id_pc.wrapping_add(s.id_len as u32),
                    };
                    al_pc = restart;
                    n.restart_pc = restart;
                    n.ctrl_state = CTRL_FLUSH;
                    n.ctrl_wait = s.id_flush_delay - 3;
                    extract_allowed = false;
                } else {
                    n.ctrl_state = CTRL_DECODE;
                }
            } else if s.id_present {
                id_free_next = false;
                n.ctrl_state = CTRL_DECODE;
            } else {
                n.ctrl_state = s.ctrl_state;
            }
            if n.trap {
                n.ctrl_state = CTRL_HALTED;
            }
            // Capture the fetch response into the queue.
            if resp.instr_rvalid && s.capture_valid && !flush_fetch && qcount < 3 {
                if qcount == 0 {
                    q0d = resp.instr_rdata;
                    q0a = s.capture_addr;
                    q0v = true;
                } else if qcount == 1 {
                    q1d = resp.instr_rdata;
                    q1a = s.capture_addr;
                    q1v = true;
                } else {
                    q2d = resp.instr_rdata;
                    q2a = s.capture_addr;
                    q2v = true;
                }
                qcount += 1;
            }
            // Extract the next ID instruction from the aligner.
            let mut id_next_present = s.id_present && !s.pc_valid;
            let mut extracted = false;
            if id_free_next && extract_allowed && n.ctrl_state != CTRL_FLUSH && !n.trap && q0v {
                let half = if al_pc & 2 == 0 {
                    q0d & 0xffff
                } else {
                    q0d >> 16
                };
                let compressed = half & 3 != 3;
                let have = compressed || al_pc & 3 == 0 || q1v;
                if have {
                    let d_pc = al_pc;
                    let d_len: u8 = if compressed { 2 } else { 4 };
                    let raw = if compressed {
                        half
                    } else if al_pc & 3 == 0 {
                        q0d
                    } else {
                        (q0d >> 16) | (q1d << 16)
                    };
                    // Expand compressed to a 32-bit encoding,
                    // flagging reserved encodings illegal.
                    let mut insn = raw;
                    let mut illegal = false;
                    if compressed {
                        let h = half;
                        let f3 = h >> 13;
                        let quadrant = h & 3;
                        if h == 0 {
                            illegal = true;
                        } else if quadrant == 0 {
                            let rd = 8 + ((h >> 2) & 7);
                            let rs1 = 8 + ((h >> 7) & 7);
                            if f3 == 0 {
                                let imm = ((h >> 4) & 0x4)
                                    | ((h >> 2) & 0x8)
                                    | ((h >> 7) & 0x30)
                                    | ((h >> 1) & 0x3c0);
                                if imm == 0 {
                                    illegal = true;
                                }
                                insn = (imm << 20) | (2 << 15) | (rd << 7) | 0x13;
                            } else if f3 == 2 || f3 == 6 {
                                let imm = ((h >> 7) & 0x38) | ((h >> 4) & 0x4) | ((h << 1) & 0x40);
                                if f3 == 2 {
                                    insn = (imm << 20) | (rs1 << 15) | (2 << 12) | (rd << 7) | 0x03;
                                } else {
                                    insn = (((imm >> 5) & 0x7f) << 25)
                                        | (rd << 20)
                                        | (rs1 << 15)
                                        | (2 << 12)
                                        | ((imm & 31) << 7)
                                        | 0x23;
                                }
                            } else {
                                illegal = true;
                            }
                        } else if quadrant == 1 {
                            let rd = (h >> 7) & 31;
                            let imm6 = pure::sext(((h >> 2) & 31) | ((h >> 12) & 1) << 5, 6);
                            if f3 == 0 {
                                insn = ((imm6 & 0xfff) << 20) | (rd << 15) | (rd << 7) | 0x13;
                            } else if f3 == 1 || f3 == 5 {
                                let imm = pure::sext(
                                    ((h >> 12) & 1) << 11
                                        | ((h >> 11) & 1) << 4
                                        | ((h >> 9) & 3) << 8
                                        | ((h >> 8) & 1) << 10
                                        | ((h >> 7) & 1) << 6
                                        | ((h >> 6) & 1) << 7
                                        | ((h >> 3) & 7) << 1
                                        | ((h >> 2) & 1) << 5,
                                    12,
                                );
                                let jrd = if f3 == 1 { 1 } else { 0 };
                                insn = ((imm & 0x100000) >> 20 << 31)
                                    | ((imm & 0x7fe) << 20)
                                    | ((imm & 0x800) << 9)
                                    | (imm & 0xff000)
                                    | (jrd << 7)
                                    | 0x6f;
                            } else if f3 == 2 {
                                insn = ((imm6 & 0xfff) << 20) | (rd << 7) | 0x13;
                            } else if f3 == 3 {
                                if rd == 2 {
                                    let imm = pure::sext(
                                        ((h >> 12) & 1) << 9
                                            | ((h >> 6) & 1) << 4
                                            | ((h >> 5) & 1) << 6
                                            | ((h >> 3) & 3) << 7
                                            | ((h >> 2) & 1) << 5,
                                        10,
                                    );
                                    if imm == 0 {
                                        illegal = true;
                                    }
                                    insn = ((imm & 0xfff) << 20) | (2 << 15) | (2 << 7) | 0x13;
                                } else {
                                    if imm6 == 0 || rd == 0 {
                                        illegal = true;
                                    }
                                    insn = (imm6 << 12) | (rd << 7) | 0x37;
                                }
                            } else if f3 == 4 {
                                let rd = 8 + ((h >> 7) & 7);
                                let funct2 = (h >> 10) & 3;
                                if funct2 == 0 || funct2 == 1 {
                                    let shamt = ((h >> 2) & 31) | ((h >> 12) & 1) << 5;
                                    if shamt >= 32 {
                                        illegal = true;
                                    }
                                    let f7 = if funct2 == 1 { 0x20 } else { 0 };
                                    insn = (f7 << 25)
                                        | ((shamt & 31) << 20)
                                        | (rd << 15)
                                        | (5 << 12)
                                        | (rd << 7)
                                        | 0x13;
                                } else if funct2 == 2 {
                                    insn = ((imm6 & 0xfff) << 20)
                                        | (rd << 15)
                                        | (7 << 12)
                                        | (rd << 7)
                                        | 0x13;
                                } else {
                                    let rs2 = 8 + ((h >> 2) & 7);
                                    if h & 0x1000 != 0 {
                                        illegal = true;
                                    }
                                    let f3op = match (h >> 5) & 3 {
                                        0 => 0,
                                        1 => 4,
                                        2 => 6,
                                        _ => 7,
                                    };
                                    let f7 = if (h >> 5) & 3 == 0 { 0x20 } else { 0 };
                                    insn = (f7 << 25)
                                        | (rs2 << 20)
                                        | (rd << 15)
                                        | (f3op << 12)
                                        | (rd << 7)
                                        | 0x33;
                                }
                            } else {
                                let rs1 = 8 + ((h >> 7) & 7);
                                let imm = pure::sext(
                                    ((h >> 12) & 1) << 8
                                        | ((h >> 10) & 3) << 3
                                        | ((h >> 5) & 3) << 6
                                        | ((h >> 3) & 3) << 1
                                        | ((h >> 2) & 1) << 5,
                                    9,
                                );
                                let bf3 = if f3 == 6 { 0 } else { 1 };
                                insn = (((imm >> 12) & 1) << 31)
                                    | (((imm >> 5) & 0x3f) << 25)
                                    | (rs1 << 15)
                                    | (bf3 << 12)
                                    | (((imm >> 1) & 0xf) << 8)
                                    | (((imm >> 11) & 1) << 7)
                                    | 0x63;
                            }
                        } else {
                            let rd = (h >> 7) & 31;
                            let rs2 = (h >> 2) & 31;
                            if f3 == 0 {
                                let shamt = ((h >> 2) & 31) | ((h >> 12) & 1) << 5;
                                if shamt >= 32 {
                                    illegal = true;
                                }
                                insn = ((shamt & 31) << 20)
                                    | (rd << 15)
                                    | (1 << 12)
                                    | (rd << 7)
                                    | 0x13;
                            } else if f3 == 2 {
                                let imm = ((h >> 12) & 1) << 5
                                    | ((h >> 4) & 7) << 2
                                    | ((h >> 2) & 3) << 6;
                                if rd == 0 {
                                    illegal = true;
                                }
                                insn = (imm << 20) | (2 << 15) | (2 << 12) | (rd << 7) | 0x03;
                            } else if f3 == 4 {
                                if h & 0x1000 == 0 {
                                    if rs2 == 0 {
                                        if rd == 0 {
                                            illegal = true;
                                        }
                                        insn = (rd << 15) | 0x67;
                                    } else {
                                        insn = (rs2 << 20) | (rd << 7) | 0x33;
                                    }
                                } else if rs2 == 0 {
                                    if rd == 0 {
                                        insn = 0x0010_0073;
                                    } else {
                                        insn = (rd << 15) | (1 << 7) | 0x67;
                                    }
                                } else {
                                    insn = (rs2 << 20) | (rd << 15) | (rd << 7) | 0x33;
                                }
                            } else if f3 == 6 {
                                let imm = ((h >> 9) & 0xf) << 2 | ((h >> 7) & 3) << 6;
                                insn = (((imm >> 5) & 0x7f) << 25)
                                    | (rs2 << 20)
                                    | (2 << 15)
                                    | (2 << 12)
                                    | ((imm & 31) << 7)
                                    | 0x23;
                            } else {
                                illegal = true;
                            }
                        }
                    }
                    // Common 32-bit decode of the (expanded)
                    // instruction.
                    let opcode = insn & 0x7f;
                    let d_rd = ((insn >> 7) & 31) as u8;
                    let funct3 = ((insn >> 12) & 7) as u8;
                    let d_rs1 = ((insn >> 15) & 31) as u8;
                    let d_rs2 = ((insn >> 20) & 31) as u8;
                    let funct7 = (insn >> 25) & 0x7f;
                    let mut d_op: u8;
                    let mut d_alu_op: u8 = 0;
                    let mut d_imm: u32 = 0;
                    let mut d_rs1_used = false;
                    let mut d_rs2_used = false;
                    let mut d_writes = false;
                    let mut d_imm_op = false;
                    let mut d_size: u8 = 0;
                    let mut d_sign = false;
                    let mut d_csr_status = false;
                    let mut d_flush_delay: u8 = 0;
                    let mut d_trap_cause: u32 = 2;
                    let mut d_counts = true;
                    if illegal || insn == 0 {
                        d_op = OP_ILLEGAL;
                    } else if opcode == 0x37 {
                        d_op = OP_ALU;
                        d_alu_op = 18;
                        d_imm = insn & 0xffff_f000;
                        d_writes = true;
                    } else if opcode == 0x17 {
                        d_op = OP_ALU;
                        d_alu_op = 19;
                        d_imm = insn & 0xffff_f000;
                        d_writes = true;
                    } else if opcode == 0x6f {
                        d_op = OP_JAL;
                        d_imm = pure::sext(
                            ((insn >> 31) << 20)
                                | (((insn >> 12) & 0xff) << 12)
                                | (((insn >> 20) & 1) << 11)
                                | (((insn >> 21) & 0x3ff) << 1),
                            21,
                        );
                        d_writes = true;
                    } else if opcode == 0x67 && funct3 == 0 {
                        d_op = OP_JALR;
                        d_imm = pure::sext(insn >> 20, 12);
                        d_rs1_used = true;
                        d_writes = true;
                    } else if opcode == 0x63 && (funct3 == 0 || funct3 == 1 || funct3 >= 4) {
                        d_op = OP_BRANCH;
                        d_alu_op = funct3;
                        d_imm = pure::sext(
                            ((insn >> 31) << 12)
                                | (((insn >> 7) & 1) << 11)
                                | (((insn >> 25) & 0x3f) << 5)
                                | (((insn >> 8) & 0xf) << 1),
                            13,
                        );
                        d_rs1_used = true;
                        d_rs2_used = true;
                    } else if opcode == 0x03
                        && (funct3 == 0 || funct3 == 1 || funct3 == 2 || funct3 == 4 || funct3 == 5)
                    {
                        d_op = OP_LOAD;
                        d_imm = pure::sext(insn >> 20, 12);
                        d_rs1_used = true;
                        d_writes = true;
                        d_size = match funct3 {
                            0 | 4 => 0,
                            1 | 5 => 1,
                            _ => 2,
                        };
                        d_sign = funct3 == 0 || funct3 == 1;
                    } else if opcode == 0x23 && funct3 <= 2 {
                        d_op = OP_STORE;
                        d_imm = pure::sext(((insn >> 25) << 5) | ((insn >> 7) & 31), 12);
                        d_rs1_used = true;
                        d_rs2_used = true;
                        d_size = funct3;
                    } else if opcode == 0x13 {
                        d_op = OP_ALU;
                        d_rs1_used = true;
                        d_writes = true;
                        d_imm_op = true;
                        if funct3 == 1 && funct7 == 0 {
                            d_alu_op = 2;
                            d_imm = d_rs2 as u32;
                        } else if funct3 == 5 && (funct7 == 0 || funct7 == 0x20) {
                            d_alu_op = if funct7 == 0x20 { 7 } else { 6 };
                            d_imm = d_rs2 as u32;
                        } else if funct3 == 1 || funct3 == 5 {
                            d_op = OP_ILLEGAL;
                            d_writes = false;
                        } else {
                            d_alu_op = match funct3 {
                                0 => 0,
                                2 => 3,
                                3 => 4,
                                4 => 5,
                                6 => 8,
                                _ => 9,
                            };
                            d_imm = pure::sext(insn >> 20, 12);
                        }
                    } else if opcode == 0x33 {
                        d_op = OP_ALU;
                        d_rs1_used = true;
                        d_rs2_used = true;
                        d_writes = true;
                        if funct7 == 1 {
                            d_alu_op = 10 + funct3;
                        } else if funct7 == 0 {
                            d_alu_op = match funct3 {
                                0 => 0,
                                1 => 2,
                                2 => 3,
                                3 => 4,
                                4 => 5,
                                5 => 6,
                                6 => 8,
                                _ => 9,
                            };
                        } else if funct7 == 0x20 && funct3 == 0 {
                            d_alu_op = 1;
                        } else if funct7 == 0x20 && funct3 == 5 {
                            d_alu_op = 7;
                        } else {
                            d_op = OP_ILLEGAL;
                            d_writes = false;
                            d_rs1_used = false;
                            d_rs2_used = false;
                        }
                    } else if opcode == 0x0f && funct3 <= 1 {
                        d_op = OP_FENCE;
                        d_flush_delay = 4;
                    } else if opcode == 0x73 && funct3 == 0 {
                        let imm12 = insn >> 20;
                        if imm12 == 0 {
                            d_op = OP_ECALL;
                            d_trap_cause = 11;
                            d_flush_delay = 4;
                            d_counts = false;
                        } else if imm12 == 1 {
                            d_op = OP_EBREAK;
                            d_trap_cause = 3;
                            d_flush_delay = 4;
                            d_counts = false;
                        } else if imm12 == 0x302 {
                            d_op = OP_MRET;
                            d_flush_delay = 5;
                        } else if imm12 == 0x105 {
                            d_op = OP_WFI;
                            d_flush_delay = 4;
                        } else {
                            d_op = OP_ILLEGAL;
                        }
                    } else if opcode == 0x73 && funct3 != 4 {
                        let csr = insn >> 20;
                        let csr_write_attempt = funct3 == 1 || funct3 == 5 || d_rs1 != 0;
                        if !pure::csr_known(csr) || (pure::csr_readonly(csr) && csr_write_attempt) {
                            d_op = OP_ILLEGAL;
                        } else {
                            d_op = OP_CSR;
                            d_alu_op = funct3;
                            d_imm = csr;
                            d_rs1_used = funct3 < 4;
                            d_writes = true;
                            d_csr_status = pure::csr_status(csr);
                            if d_csr_status {
                                d_flush_delay = 4;
                            }
                        }
                    } else {
                        d_op = OP_ILLEGAL;
                    }
                    if d_op == OP_ILLEGAL {
                        d_flush_delay = 5;
                        d_trap_cause = 2;
                        d_counts = false;
                        d_writes = false;
                        d_rs1_used = false;
                        d_rs2_used = false;
                    }
                    n.id_present = true;
                    n.id_pc = d_pc;
                    n.id_insn = insn;
                    n.id_raw = raw;
                    n.id_len = d_len;
                    n.id_op = d_op;
                    n.id_alu_op = d_alu_op;
                    n.id_rd = d_rd;
                    n.id_rs1 = d_rs1;
                    n.id_rs2 = d_rs2;
                    n.id_imm = d_imm;
                    n.id_rs1_used = d_rs1_used;
                    n.id_rs2_used = d_rs2_used;
                    n.id_writes = d_writes;
                    n.id_imm_op = d_imm_op;
                    n.id_size = d_size;
                    n.id_sign = d_sign;
                    n.id_target = if d_op == OP_JAL {
                        d_pc.wrapping_add(d_imm)
                    } else {
                        0
                    };
                    n.id_csr_status = d_csr_status;
                    n.id_flush_delay = d_flush_delay;
                    n.id_trap_cause = d_trap_cause;
                    n.id_counts = d_counts;
                    n.id_seq = n.count_id;
                    n.pc_id = d_pc;
                    n.reg_pc = d_pc;
                    id_next_present = true;
                    extracted = true;
                    if n.ctrl_state == CTRL_REDIRECT {
                        n.ctrl_state = CTRL_DECODE;
                    }
                    // Consume from the aligner queue.
                    let new_al = al_pc.wrapping_add(d_len as u32);
                    if new_al & !3 != al_pc & !3 {
                        q0d = q1d;
                        q0a = q1a;
                        q0v = q1v;
                        q1d = q2d;
                        q1a = q2a;
                        q1v = q2v;
                        q2v = false;
                        qcount -= 1;
                    }
                    al_pc = new_al;
                }
            }
            if !id_next_present {
                n.id_present = false;
            } else if !extracted {
                n.id_present = true;
            }
            // pc_valid for next cycle: ID issue unless stalled
            // by the EX/WB occupants of that cycle.
            let mut stall = STALL_NONE;
            if id_next_present && n.ctrl_state == CTRL_DECODE && !n.trap {
                if n.ex_present && n.ex_cycles_left > 1 {
                    stall = if n.ex_misaligned {
                        STALL_MISALIGNED
                    } else {
                        STALL_EX_BUSY
                    };
                } else if n.ex_present
                    && n.ex_load
                    && n.ex_rd != 0
                    && ((n.id_rs1_used && n.id_rs1 == n.ex_rd)
                        || (n.id_rs2_used && n.id_rs2 == n.ex_rd)
                        || (n.id_writes && n.id_rd == n.ex_rd))
                {
                    stall = STALL_LOAD;
                }
                if stall == STALL_NONE
                    && n.id_op == OP_JALR
                    && n.id_rs1 != 0
                    && ((n.ex_present && n.ex_writes && n.ex_rd == n.id_rs1)
                        || (n.wb_present && n.wb_writes && n.wb_rd == n.id_rs1))
                {
                    stall = STALL_JR;
                }
            }
            n.pc_valid =
                id_next_present && n.ctrl_state == CTRL_DECODE && stall == STALL_NONE && !n.trap;
            n.is_decoding = id_next_present && n.ctrl_state == CTRL_DECODE && !n.trap;
            n.id_valid = stall == STALL_NONE;
            n.stall_reason = if id_next_present {
                stall
            } else if n.ctrl_state == CTRL_DECODE {
                STALL_NONE
            } else {
                STALL_FLUSH
            };
            // jal/jalr redirect fetch in their issue cycle.
            if n.pc_valid && (n.id_op == OP_JAL || n.id_op == OP_JALR) {
                let target = if n.id_op == OP_JAL {
                    n.id_pc.wrapping_add(n.id_imm)
                } else {
                    (n.cpuregs[n.id_rs1 as usize].wrapping_add(n.id_imm)) & !1
                };
                n.id_target = target;
                q0v = false;
                q1v = false;
                q2v = false;
                qcount = 0;
                al_pc = target;
                n.instr_req = true;
                n.instr_gnt = true;
                n.instr_addr = target & !3;
                n.fetch_addr = (target & !3).wrapping_add(4);
                n.capture_valid = false;
                req_issued = true;
            }
            // Fetch request for next cycle.
            if !req_issued {
                if n.trap {
                    n.instr_req = false;
                    n.instr_gnt = false;
                    n.capture_valid = false;
                } else if s.ctrl_state == CTRL_FLUSH && !s.pc_valid {
                    if s.ctrl_wait <= 1 {
                        q0v = false;
                        q1v = false;
                        q2v = false;
                        al_pc = s.restart_pc;
                        n.instr_req = true;
                        n.instr_gnt = true;
                        n.instr_addr = al_pc & !3;
                        n.fetch_addr = (al_pc & !3).wrapping_add(4);
                        n.capture_valid = false;
                        n.ctrl_state = CTRL_REDIRECT;
                        n.ctrl_wait = 0;
                    } else {
                        n.ctrl_wait = s.ctrl_wait - 1;
                        n.instr_req = false;
                        n.instr_gnt = false;
                        n.capture_valid = false;
                    }
                } else if n.ctrl_state == CTRL_FLUSH {
                    n.instr_req = false;
                    n.instr_gnt = false;
                    n.capture_valid = false;
                } else {
                    let outstanding = if s.instr_req && !flush_fetch { 1 } else { 0 };
                    n.capture_valid = s.instr_req && !flush_fetch;
                    n.capture_addr = s.instr_addr;
                    if qcount + outstanding < 3 {
                        n.instr_req = true;
                        n.instr_addr = n.fetch_addr;
                        n.fetch_addr = n.fetch_addr.wrapping_add(4);
                    } else {
                        n.instr_req = false;
                    }
                    n.instr_gnt = n.instr_req;
                }
            }
            n.al_pc = al_pc;
            n.pc_if = al_pc;
            n.al_word = q0d;
            n.al_addr = q0a;
            n.al_valid = q0v;
            n.fifo0_data = q1d;
            n.fifo0_addr = q1a;
            n.fifo0_valid = q1v;
            n.fifo1_data = q2d;
            n.fifo1_addr = q2a;
            n.fifo1_valid = q2v;
            // Data request for next cycle from the EX slot;
            // we/be/addr/wdata hold their last values when no
            // request is presented, as in the RTL trace.
            if n.ex_present && (n.ex_load || n.ex_store) {
                n.data_req = true;
                n.data_gnt = true;
                n.data_we = n.ex_store;
                n.data_addr = pure::beat_addr(n.ex_addr, n.ex_second_beat);
                n.data_be = pure::beat_be(n.ex_addr, n.ex_size, n.ex_second_beat);
                n.data_wdata = if n.ex_store {
                    pure::beat_wdata(n.ex_wdata, n.ex_addr, n.ex_size, n.ex_second_beat)
                } else {
                    0
                };
            } else {
                n.data_req = false;
                n.data_gnt = false;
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
            self.count_id = n.count_id;
            self.reg_pc = n.reg_pc;
            self.cpuregs = n.cpuregs;
            self.pc_if = n.pc_if;
            self.pc_id = n.pc_id;
            self.id_valid = n.id_valid;
            self.is_decoding = n.is_decoding;
            self.pc_valid = n.pc_valid;
            self.instr_req = n.instr_req;
            self.instr_gnt = n.instr_gnt;
            self.instr_addr = n.instr_addr;
            self.data_req = n.data_req;
            self.data_gnt = n.data_gnt;
            self.data_we = n.data_we;
            self.data_be = n.data_be;
            self.data_addr = n.data_addr;
            self.data_wdata = n.data_wdata;
            self.ctrl_state = n.ctrl_state;
            self.ctrl_wait = n.ctrl_wait;
            self.restart_pc = n.restart_pc;
            self.stall_reason = n.stall_reason;
            self.boot_cnt = n.boot_cnt;
            self.fetch_addr = n.fetch_addr;
            self.al_pc = n.al_pc;
            self.al_word = n.al_word;
            self.al_addr = n.al_addr;
            self.al_valid = n.al_valid;
            self.fifo0_data = n.fifo0_data;
            self.fifo0_addr = n.fifo0_addr;
            self.fifo0_valid = n.fifo0_valid;
            self.fifo1_data = n.fifo1_data;
            self.fifo1_addr = n.fifo1_addr;
            self.fifo1_valid = n.fifo1_valid;
            self.capture_valid = n.capture_valid;
            self.capture_addr = n.capture_addr;
            self.id_present = n.id_present;
            self.id_pc = n.id_pc;
            self.id_insn = n.id_insn;
            self.id_raw = n.id_raw;
            self.id_len = n.id_len;
            self.id_op = n.id_op;
            self.id_alu_op = n.id_alu_op;
            self.id_rd = n.id_rd;
            self.id_rs1 = n.id_rs1;
            self.id_rs2 = n.id_rs2;
            self.id_imm = n.id_imm;
            self.id_rs1_used = n.id_rs1_used;
            self.id_rs2_used = n.id_rs2_used;
            self.id_writes = n.id_writes;
            self.id_imm_op = n.id_imm_op;
            self.id_size = n.id_size;
            self.id_sign = n.id_sign;
            self.id_target = n.id_target;
            self.id_csr_status = n.id_csr_status;
            self.id_flush_delay = n.id_flush_delay;
            self.id_trap_cause = n.id_trap_cause;
            self.id_counts = n.id_counts;
            self.id_seq = n.id_seq;
            self.ex_present = n.ex_present;
            self.ex_pc = n.ex_pc;
            self.ex_insn = n.ex_insn;
            self.ex_len = n.ex_len;
            self.ex_op = n.ex_op;
            self.ex_alu_op = n.ex_alu_op;
            self.ex_rd = n.ex_rd;
            self.ex_rs1 = n.ex_rs1;
            self.ex_rs2 = n.ex_rs2;
            self.ex_imm = n.ex_imm;
            self.ex_writes = n.ex_writes;
            self.ex_result = n.ex_result;
            self.ex_op_a = n.ex_op_a;
            self.ex_op_b = n.ex_op_b;
            self.ex_addr = n.ex_addr;
            self.ex_wdata = n.ex_wdata;
            self.ex_size = n.ex_size;
            self.ex_sign = n.ex_sign;
            self.ex_load = n.ex_load;
            self.ex_store = n.ex_store;
            self.ex_cycles_left = n.ex_cycles_left;
            self.ex_misaligned = n.ex_misaligned;
            self.ex_second_beat = n.ex_second_beat;
            self.ex_branch_taken = n.ex_branch_taken;
            self.ex_target = n.ex_target;
            self.ex_csr_status = n.ex_csr_status;
            self.ex_csr_write = n.ex_csr_write;
            self.ex_csr_wdata = n.ex_csr_wdata;
            self.ex_flush_delay = n.ex_flush_delay;
            self.ex_trap_cause = n.ex_trap_cause;
            self.ex_counts = n.ex_counts;
            self.wb_present = n.wb_present;
            self.wb_pc = n.wb_pc;
            self.wb_rd = n.wb_rd;
            self.wb_writes = n.wb_writes;
            self.wb_addr = n.wb_addr;
            self.wb_size = n.wb_size;
            self.wb_sign = n.wb_sign;
            self.wb_misaligned = n.wb_misaligned;
            self.wb_first_word = n.wb_first_word;
            self.wb_result = n.wb_result;
            self.csr_mstatus = n.csr_mstatus;
            self.csr_mie = n.csr_mie;
            self.csr_mtvec = n.csr_mtvec;
            self.csr_mscratch = n.csr_mscratch;
            self.csr_mepc = n.csr_mepc;
            self.csr_mcause = n.csr_mcause;
            self.csr_mtval = n.csr_mtval;
            self.csr_mip = n.csr_mip;
            self.csr_mcountinhibit = n.csr_mcountinhibit;
            self.csr_mhpmevent3 = n.csr_mhpmevent3;
            self.csr_mcycle = n.csr_mcycle;
            self.csr_minstret = n.csr_minstret;
            self.csr_mhpmcounter3 = n.csr_mhpmcounter3;
        }
    }
}

// ============================ testbench ============================
// Mirrors what_soc.sv: reset held 10 cycles, registered OBI
// responses on both buses (grant = request, rvalid/rdata and
// UART/done side effects one cycle after the request), 128 KiB
// RAM, debug ROM reads, UART + done MMIO. Watchdog and trap
// watcher are in the harness loop (they only stop the run).

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct TbState {
    pub started: bool,
    pub resetn: bool,
    pub reset_cnt: u32,
    pub instr_rvalid: bool,
    pub instr_rdata: u32,
    pub data_rvalid: bool,
    pub data_rdata: u32,
    pub uart_valid: bool,
    pub uart_data: u8,
    pub done: bool,
    pub cycles: u64,
    pub uart: [u8; 64],
    pub uart_len: u32,
    // Sparse write overlay over the plain firmware image: RAM
    // writes (stack/data) land here, reads check it first. A
    // full 32768-word state array would trace as 32768 waveform
    // signals; the demo's write footprint is far below 128
    // words. Firmware image deposited by the harness (128-word
    // cap refuses by name).
    pub code: [u32; 128],
    pub overlay_addr: [u32; 128],
    pub overlay_data: [u32; 128],
    pub overlay_len: u32,
}

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct TbEdge {
    pub instr_rvalid: bool,
    pub instr_rdata: u32,
    pub data_rvalid: bool,
    pub data_rdata: u32,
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
    pub started: bool,
    #[state(default = false)]
    pub resetn: bool,
    #[state(default = 0)]
    pub reset_cnt: u32,
    #[state(default = false)]
    pub instr_rvalid: bool,
    #[state(default = 0)]
    pub instr_rdata: u32,
    #[state(default = false)]
    pub data_rvalid: bool,
    #[state(default = 0)]
    pub data_rdata: u32,
    #[state(default = false)]
    pub uart_valid: bool,
    #[state(default = 0)]
    pub uart_data: u8,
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
    /// response is the current registered rvalid/rdata/resetn;
    /// the requests' effects are latched in `edge` and applied
    /// by the commit (the RTL clock edge), exactly as the
    /// wrapper's always block registers them. RAM writes apply
    /// at the edge, so a same-cycle instruction fetch or data
    /// read of the written word still sees the old value.
    #[callee(vis = bypass)]
    #[requires(true)]
    #[ensures(ok)]
    pub fn sample(&mut self, req: ObiReq) -> ObiResp {
        let resp = ObiResp {
            resetn: self.resetn,
            instr_rvalid: self.instr_rvalid,
            instr_rdata: self.instr_rdata,
            data_rvalid: self.data_rvalid,
            data_rdata: self.data_rdata,
        };
        let mut edge = TbEdge {
            instr_rvalid: false,
            instr_rdata: 0,
            data_rvalid: false,
            data_rdata: 0,
            done: false,
            uart_byte: 0,
            uart_valid: false,
            wr_addr: 0,
            wr_data: 0,
            wr_valid: false,
        };
        if self.resetn {
            if req.instr_req {
                edge.instr_rvalid = true;
                if req.instr_addr < 0x0002_0000 {
                    let idx = ((req.instr_addr >> 2) & 0x7fff) as usize;
                    let mut word = if idx < 128 { self.code[idx] } else { 0 };
                    for i in 0..self.overlay_len as usize {
                        if self.overlay_addr[i] == (req.instr_addr & !3) {
                            word = self.overlay_data[i];
                        }
                    }
                    edge.instr_rdata = word;
                } else if req.instr_addr >= 0x4000_0000 && req.instr_addr < 0x4000_1000 {
                    edge.instr_rdata = pure::rom_word(req.instr_addr & !3);
                }
            }
            if req.data_req {
                edge.data_rvalid = true;
                if req.data_addr < 0x0002_0000 {
                    let idx = ((req.data_addr >> 2) & 0x7fff) as usize;
                    let mut word = if idx < 128 { self.code[idx] } else { 0 };
                    for i in 0..self.overlay_len as usize {
                        if self.overlay_addr[i] == (req.data_addr & !3) {
                            word = self.overlay_data[i];
                        }
                    }
                    edge.data_rdata = word;
                    if req.data_we {
                        for lane in 0..4 {
                            if req.data_be & (1 << lane) != 0 {
                                let shift = 8 * lane;
                                word = (word & !(0xffu32 << shift))
                                    | (req.data_wdata & (0xffu32 << shift));
                            }
                        }
                        edge.wr_addr = req.data_addr & !3;
                        edge.wr_data = word;
                        edge.wr_valid = true;
                    }
                } else if req.data_addr >= 0x4000_0000 && req.data_addr < 0x4000_1000 {
                    // Debug ROM reads; writes are ignored (no
                    // debug-mode entry in this model).
                    edge.data_rdata = pure::rom_word(req.data_addr & !3);
                } else if req.data_addr == 0x1000_0000 {
                    if req.data_we && req.data_be & 1 != 0 {
                        edge.uart_byte = req.data_wdata as u8;
                        edge.uart_valid = true;
                    }
                } else if req.data_addr == 0x2000_0000 {
                    if req.data_we {
                        edge.done = true;
                    }
                }
            }
        }
        self.edge.set(edge);
        resp
    }

    #[commit]
    pub fn up_tb(&mut self) {
        let mut n = TbState {
            started: true,
            resetn: self.resetn,
            reset_cnt: self.reset_cnt,
            instr_rvalid: self.instr_rvalid,
            instr_rdata: self.instr_rdata,
            data_rvalid: self.data_rvalid,
            data_rdata: self.data_rdata,
            uart_valid: self.uart_valid,
            uart_data: self.uart_data,
            done: self.done,
            cycles: self.cycles,
            uart: self.uart,
            uart_len: self.uart_len,
            code: self.code,
            overlay_addr: self.overlay_addr,
            overlay_data: self.overlay_data,
            overlay_len: self.overlay_len,
        };
        if !self.started {
            self.started = true;
            return;
        }
        n.cycles = self.cycles + 1;
        if self.reset_cnt < 10 {
            n.reset_cnt = self.reset_cnt + 1;
            if n.reset_cnt == 10 {
                n.resetn = true;
            }
        }
        if self.edge.valid() {
            let edge = self.edge.consume();
            n.instr_rvalid = edge.instr_rvalid;
            n.instr_rdata = edge.instr_rdata;
            n.data_rvalid = edge.data_rvalid;
            n.data_rdata = edge.data_rdata;
            n.uart_valid = edge.uart_valid;
            if edge.uart_valid {
                n.uart_data = edge.uart_byte;
            }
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
                        "ratchet-cv32e40p tb: write overlay full (128 words)"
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
        self.started = n.started;
        self.resetn = n.resetn;
        self.reset_cnt = n.reset_cnt;
        self.instr_rvalid = n.instr_rvalid;
        self.instr_rdata = n.instr_rdata;
        self.data_rvalid = n.data_rvalid;
        self.data_rdata = n.data_rdata;
        self.uart_valid = n.uart_valid;
        self.uart_data = n.uart_data;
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
    pub cpu: CompHandle<Cv32e40pCL>,
    pub tb: CompHandle<SocTbCL>,
}

impl SocCL {
    pub fn construct(sim: &mut Sim, memory: Vec<u32>) -> CompHandle<SocCL> {
        let cpu = sim.add_named("cpu", Cv32e40pCL::construct());
        let tb = sim.add_named("tb", SocTbCL::construct());
        assert!(
            memory.len() <= 128,
            "ratchet-cv32e40p tb: firmware {} words exceeds 128-word code array",
            memory.len()
        );
        tb.borrow_mut().code[..memory.len()].copy_from_slice(&memory);
        bind(&mut cpu.borrow_mut().bus, &tb, SocTbCL::sample_ref());
        sim.add_named("soc_tb", SocCL::cl_new(cpu, tb))
    }
}

#[cl_impl]
impl SocCL {}

// ============================ firmware ============================

pub fn load_firmware(path: &str) -> Vec<u32> {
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
