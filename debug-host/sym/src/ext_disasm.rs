//! Extension disassembly for the instruction families the vendored
//! rv-isa table does not carry: the A extension (LR/SC and the AMO
//! operations), Zicsr (the six CSR instructions), Zifencei
//! (`fence.i`), and the privileged no-operand system instructions
//! (`mret`, `sret`, `wfi`, `dret`).
//!
//! The vendored crate's recorded coverage is RV32I + RV64I with M
//! and C, and per `vendor/rv-isa/VENDORED.md` its sources are not
//! edited locally — gaps are wrapped in `host_sym` instead, which
//! is what this module is. `sym_disassemble` consults rv-isa
//! first, so every encoding rv-isa already decodes renders exactly
//! as before; this decoder only sees words rv-isa rejected, and
//! the encoding spaces are disjoint (the AMO opcode, SYSTEM with
//! funct3 != 0, MISC-MEM with funct3 == 1, and the SYSTEM funct12
//! values below are all outside rv-isa's table), so the
//! consultation order cannot change an existing rendering.
//!
//! Rendering follows rv-isa's disassembly style: ABI register
//! names, decimal immediates, and for atomics the mnemonic carries
//! its width and ordering suffixes (`amoswap.w.aq`). A CSR operand
//! renders as its standard name when the address is a known CSR
//! and as `0x...` otherwise — never a fabricated name.

use rv_isa::{Base, Reg};

/// A successful extension decode, in the shape `sym_disassemble`
/// reports: the mnemonic and the full mnemonic+operands text.
pub struct ExtDecode {
    pub mnemonic: String,
    pub text: String,
    /// True when the encoding is legal only on the base other than
    /// the one requested (the RV64-only `.d` atomics requested on
    /// Rv32): the caller reports the decode with the other-base
    /// error, the same contract rv-isa decodes get.
    pub other_base_only: bool,
}

fn here(mnemonic: &str, text: &str) -> Option<ExtDecode> {
    Some(ExtDecode {
        mnemonic: mnemonic.to_string(),
        text: text.to_string(),
        other_base_only: false,
    })
}

/// Value of bits `high..=low` of `word`, shifted down to bit 0.
fn bits(word: u32, high: u32, low: u32) -> u32 {
    (word >> low) & ((1u32 << (high - low + 1)) - 1)
}

/// ABI name of the register in a 5-bit instruction field.
fn reg(field: u32) -> &'static str {
    Reg::from_field(field).abi_name()
}

/// Ordering suffix from the aq (bit 26) and rl (bit 25) bits.
fn ordering(word: u32) -> &'static str {
    match (bits(word, 26, 26), bits(word, 25, 25)) {
        (0, 0) => "",
        (1, 0) => ".aq",
        (0, 1) => ".rl",
        _ => ".aqrl",
    }
}

fn decode_amo(word: u32, base: Base) -> Option<ExtDecode> {
    // funct3: 010 is `.w`, 011 is `.d` (RV64 only). 000/001 would
    // be the Zabha byte/halfword forms, which are not part of the
    // base A extension and stay illegal here.
    let (width, rv64_only) = match bits(word, 14, 12) {
        0b010 => (".w", false),
        0b011 => (".d", true),
        _ => return None,
    };
    let rd = reg(bits(word, 11, 7));
    let rs1 = reg(bits(word, 19, 15));
    let rs2 = reg(bits(word, 24, 20));
    let order = ordering(word);
    let (name, text) = match bits(word, 31, 27) {
        // LR takes no source register: its rs2 field is part of
        // the encoding and must be zero.
        0b00010 => {
            if bits(word, 24, 20) != 0 {
                return None;
            }
            let name = format!("lr{width}{order}");
            let text = format!("{name} {rd}, ({rs1})");
            (name, text)
        }
        0b00011 => {
            let name = format!("sc{width}{order}");
            let text = format!("{name} {rd}, {rs2}, ({rs1})");
            (name, text)
        }
        funct5 => {
            let op = match funct5 {
                0b00000 => "amoadd",
                0b00001 => "amoswap",
                0b00100 => "amoxor",
                0b01000 => "amoand",
                0b01010 => "amoor",
                0b10000 => "amomin",
                0b10100 => "amomax",
                0b11000 => "amominu",
                0b11100 => "amomaxu",
                _ => return None,
            };
            let name = format!("{op}{width}{order}");
            let text = format!("{name} {rd}, {rs2}, ({rs1})");
            (name, text)
        }
    };
    Some(ExtDecode {
        mnemonic: name,
        text,
        other_base_only: rv64_only && base == Base::Rv32,
    })
}

/// Standard name of a CSR address, when it has one.
fn csr_name(csr: u32) -> Option<String> {
    let single = match csr {
        0x001 => Some("fflags"),
        0x002 => Some("frm"),
        0x003 => Some("fcsr"),
        0x008 => Some("vstart"),
        0x009 => Some("vxsat"),
        0x00A => Some("vxrm"),
        0x00F => Some("vcsr"),
        0x100 => Some("sstatus"),
        0x102 => Some("sedeleg"),
        0x103 => Some("sideleg"),
        0x104 => Some("sie"),
        0x105 => Some("stvec"),
        0x106 => Some("scounteren"),
        0x10A => Some("senvcfg"),
        0x140 => Some("sscratch"),
        0x141 => Some("sepc"),
        0x142 => Some("scause"),
        0x143 => Some("stval"),
        0x144 => Some("sip"),
        0x180 => Some("satp"),
        0x200 => Some("vsstatus"),
        0x204 => Some("vsie"),
        0x205 => Some("vstvec"),
        0x240 => Some("vsscratch"),
        0x241 => Some("vsepc"),
        0x242 => Some("vscause"),
        0x243 => Some("vstval"),
        0x244 => Some("vsip"),
        0x280 => Some("vsatp"),
        0x300 => Some("mstatus"),
        0x301 => Some("misa"),
        0x302 => Some("medeleg"),
        0x303 => Some("mideleg"),
        0x304 => Some("mie"),
        0x305 => Some("mtvec"),
        0x306 => Some("mcounteren"),
        0x30A => Some("menvcfg"),
        0x310 => Some("mstatush"),
        0x320 => Some("mcountinhibit"),
        0x340 => Some("mscratch"),
        0x341 => Some("mepc"),
        0x342 => Some("mcause"),
        0x343 => Some("mtval"),
        0x344 => Some("mip"),
        0x34A => Some("mtinst"),
        0x34B => Some("mtval2"),
        0x747 => Some("mseccfg"),
        0x7A0 => Some("tselect"),
        0x7A1 => Some("tdata1"),
        0x7A2 => Some("tdata2"),
        0x7A3 => Some("tdata3"),
        0x7A4 => Some("tinfo"),
        0x7A5 => Some("tcontrol"),
        0x7B0 => Some("dcsr"),
        0x7B1 => Some("dpc"),
        0x7B2 => Some("dscratch0"),
        0x7B3 => Some("dscratch1"),
        0xB00 => Some("mcycle"),
        0xB02 => Some("minstret"),
        0xC00 => Some("cycle"),
        0xC01 => Some("time"),
        0xC02 => Some("instret"),
        0xC20 => Some("vl"),
        0xC21 => Some("vtype"),
        0xC22 => Some("vlenb"),
        0xC80 => Some("cycleh"),
        0xC81 => Some("timeh"),
        0xC82 => Some("instreth"),
        0xF11 => Some("mvendorid"),
        0xF12 => Some("marchid"),
        0xF13 => Some("mimpid"),
        0xF14 => Some("mhartid"),
        0xF15 => Some("mconfigptr"),
        _ => None,
    };
    if let Some(name) = single {
        return Some(name.to_string());
    }
    // The numbered families: counters, PMP entries, machine
    // counter-event selectors.
    match csr {
        0xC03..=0xC1F => Some(format!("hpmcounter{}", csr - 0xC00)),
        0xC83..=0xC9F => Some(format!("hpmcounter{}h", csr - 0xC80)),
        0xB03..=0xB1F => Some(format!("mhpmcounter{}", csr - 0xB00)),
        0x323..=0x33F => Some(format!("mhpmevent{}", csr - 0x320)),
        0x3A0..=0x3AF => Some(format!("pmpcfg{}", csr - 0x3A0)),
        0x3B0..=0x3EF => Some(format!("pmpaddr{}", csr - 0x3B0)),
        _ => None,
    }
}

fn decode_system(word: u32) -> Option<ExtDecode> {
    match bits(word, 14, 12) {
        0b000 => {
            // The no-operand privileged instructions; rd and rs1
            // must be zero, the same rule rv-isa's table applies
            // to ecall/ebreak.
            if bits(word, 11, 7) != 0 || bits(word, 19, 15) != 0 {
                return None;
            }
            let name = match bits(word, 31, 20) {
                0x102 => "sret",
                0x105 => "wfi",
                0x302 => "mret",
                0x7B2 => "dret",
                _ => return None,
            };
            here(name, name)
        }
        funct3 => {
            let name = match funct3 {
                0b001 => "csrrw",
                0b010 => "csrrs",
                0b011 => "csrrc",
                0b101 => "csrrwi",
                0b110 => "csrrsi",
                0b111 => "csrrci",
                _ => return None,
            };
            let csr = bits(word, 31, 20);
            let csr_text =
                csr_name(csr).unwrap_or_else(|| format!("0x{csr:x}"));
            let rd = reg(bits(word, 11, 7));
            let text = if funct3 >= 0b101 {
                // Immediate forms: the rs1 field is a 5-bit
                // unsigned immediate, rendered decimal like
                // rv-isa's other immediates.
                format!("{name} {rd}, {csr_text}, {}", bits(word, 19, 15))
            } else {
                format!("{name} {rd}, {csr_text}, {}", reg(bits(word, 19, 15)))
            };
            here(name, &text)
        }
    }
}

fn decode_fence_i(word: u32) -> Option<ExtDecode> {
    // fence.i: MISC-MEM with funct3 == 001 and every other field
    // zero (imm12, rs1 and rd are all part of the encoding).
    if bits(word, 14, 12) == 0b001
        && bits(word, 31, 20) == 0
        && bits(word, 19, 15) == 0
        && bits(word, 11, 7) == 0
    {
        here("fence.i", "fence.i")
    } else {
        None
    }
}

/// Decode one 32-bit word from the extension families, for
/// `base`. Returns `None` for encodings outside those families
/// (including reserved funct5/funct3 combinations), leaving the
/// caller's illegal-encoding verdict untouched.
pub fn decode_ext(word: u32, base: Base) -> Option<ExtDecode> {
    match bits(word, 6, 0) {
        0b010_1111 => decode_amo(word, base),
        0b111_0011 => decode_system(word),
        0b000_1111 => decode_fence_i(word),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(word: u32, base: Base) -> Option<(String, bool)> {
        decode_ext(word, base).map(|d| (d.text, d.other_base_only))
    }

    #[test]
    fn csr_instructions_render_with_csr_names() {
        // Words from the ditdah-a1 firmware (objdump-verified):
        // csrr t0, mhartid / csrw mtvec, t1 / csrr a0, mcause.
        assert_eq!(
            text(0xf140_22f3, Base::Rv64),
            Some(("csrrs t0, mhartid, zero".to_string(), false))
        );
        assert_eq!(
            text(0x3053_1073, Base::Rv64),
            Some(("csrrw zero, mtvec, t1".to_string(), false))
        );
        assert_eq!(
            text(0x3420_2573, Base::Rv64),
            Some(("csrrs a0, mcause, zero".to_string(), false))
        );
        // csrrwi a0, mstatus, 3 (hand-encoded).
        assert_eq!(
            text(0x3001_d573, Base::Rv64),
            Some(("csrrwi a0, mstatus, 3".to_string(), false))
        );
        // An unnamed CSR renders as its hex address, not a guess:
        // csrrs t0, 0x999, zero (hand-encoded).
        assert_eq!(
            text(0x9990_22f3, Base::Rv64),
            Some(("csrrs t0, 0x999, zero".to_string(), false))
        );
        // SYSTEM funct3 == 100 is reserved, not a CSR instruction.
        assert!(decode_ext(0x3000_4073, Base::Rv64).is_none());
    }

    #[test]
    fn atomics_render_width_and_ordering() {
        // The ditdah console lock pair (objdump-verified):
        // amoswap.w.aq / amoswap.w.rl on the lock address.
        let acq = decode_ext(0x0cf7_27af, Base::Rv64).unwrap();
        assert_eq!(acq.mnemonic, "amoswap.w.aq");
        assert_eq!(acq.text, "amoswap.w.aq a5, a5, (a4)");
        assert!(!acq.other_base_only);
        let rel = decode_ext(0x0af4_27af, Base::Rv64).unwrap();
        assert_eq!(rel.mnemonic, "amoswap.w.rl");
        assert_eq!(rel.text, "amoswap.w.rl a5, a5, (s0)");
        // sc.w a0, a1, (a2) and lr.d a0, (a1), hand-encoded.
        assert_eq!(
            text(0x18b6_252f, Base::Rv64),
            Some(("sc.w a0, a1, (a2)".to_string(), false))
        );
        assert_eq!(
            text(0x1005_b52f, Base::Rv64),
            Some(("lr.d a0, (a1)".to_string(), false))
        );
        // The same lr.d on Rv32 is the other base's instruction.
        assert_eq!(
            text(0x1005_b52f, Base::Rv32),
            Some(("lr.d a0, (a1)".to_string(), true))
        );
        // lr.w with a nonzero rs2 field is a reserved encoding.
        assert!(decode_ext(0x1015_a52f, Base::Rv64).is_none());
        // Zabha byte AMOs and reserved funct5 values stay illegal.
        assert!(decode_ext(0x0cf7_07af, Base::Rv64).is_none());
        assert!(decode_ext(0x2cf7_27af, Base::Rv64).is_none());
    }

    #[test]
    fn fence_i_and_privileged_system() {
        assert_eq!(
            text(0x0000_100f, Base::Rv32),
            Some(("fence.i".to_string(), false))
        );
        for (word, name) in [
            (0x1020_0073, "sret"),
            (0x1050_0073, "wfi"),
            (0x3020_0073, "mret"),
            (0x7b20_0073, "dret"),
        ] {
            assert_eq!(
                text(word, Base::Rv64),
                Some((name.to_string(), false)),
                "0x{word:08x}"
            );
        }
        // mret with rd nonzero is reserved.
        assert!(decode_ext(0x3020_00f3, Base::Rv64).is_none());
        // Plain I+M words are not this decoder's business.
        assert!(decode_ext(0x00a0_0513, Base::Rv64).is_none());
    }
}
