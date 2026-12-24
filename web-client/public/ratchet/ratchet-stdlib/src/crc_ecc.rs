//! CRC processor + catalog subset and SECDED ECC helpers
//! (library translation tranche item 6).
//!
//! Sources and attribution:
//! - CRC: translated from Amaranth `amaranth.lib.crc` (`Algorithm` /
//!   `Parameters` / `Processor` and the `catalog` parameter sets;
//!   Amaranth is BSD-2-Clause). The parameterisation is the Williams
//!   model: width, polynomial (implicit top term omitted), initial
//!   register value, reflect input/output, xor output. Processor
//!   semantics preserved: `valid` accepts one data word per cycle and
//!   the updated CRC is visible the next cycle; `start` re-initialises
//!   the register, and `start`+`valid` in the same cycle starts a new
//!   computation with the current word; `match_detected` reports the
//!   register holding the algorithm's residue (valid trailing CRC).
//!   The catalog subset below is CRC-32/ISO-HDLC, CRC-32/BZIP2,
//!   CRC-16/X-25, CRC-16/XMODEM and CRC-16/CCITT-FALSE, with check
//!   and residue values from the reveng catalogue as recorded in
//!   Amaranth's `tests/test_lib_crc.py`.
//! - ECC: translated from PULP common_cells `cc_ecc_encode` /
//!   `cc_ecc_decode` (ETH Zurich / University of Bologna, Solderpad
//!   Hardware License v0.51): SECDED Hamming code, parity bits
//!   interleaved at power-of-two codeword positions, plus an overall
//!   parity bit carried separately (the SV packed struct
//!   `{parity, code_word}`). Decode flags and the correction rule are
//!   preserved exactly, including that the syndrome bit-flip is
//!   applied whenever the syndrome is non-zero — also in the
//!   double-error case, where the flags (not the data) carry the
//!   verdict; a syndrome pointing past the codeword (possible only
//!   under double error when the codeword is shorter than
//!   2^parity_width - 1) flips nothing, matching the SV out-of-range
//!   bit-select assignment being dropped.
//!
//! Equivalence judges:
//! - ECC: original `cc_ecc_encode.sv`/`cc_ecc_decode.sv` simulated
//!   under Verilator (Icarus Verilog cannot elaborate the decode
//!   module's packed-struct bit selects; the full `cc_pkg.sv` does
//!   not parse under Icarus either, so the two `ecc_get_*_width`
//!   functions were extracted verbatim into a stub package — the
//!   encode/decode modules themselves are unmodified). Vectors:
//!   DataWidth=8 encode for all 256 data words; decode for 3 data
//!   words under every 0/1/2-bit flip of the 13-bit encoded word
//!   (273 cases, including 45 syndrome-past-codeword double errors);
//!   DataWidth=64 directed encode/decode. Embedded in
//!   `tests/crc_ecc.rs`. Result: exact match.
//! - CRC: known check values for "123456789" and residue values from
//!   the reveng catalogue (via Amaranth's test table), plus an
//!   independent bit-serial Williams-model golden in the test file
//!   cross-checked on seeded-random data for every catalog entry,
//!   and residue/`match_detected` verified by appending the computed
//!   CRC as a trailing codeword. No Amaranth simulation was run (no
//!   Amaranth install on the host); semantics are from a source read
//!   of `amaranth/lib/crc/__init__.py`, whose `Parameters.compute()`
//!   the pure next-state helper transcribes word-at-a-time.
//!
//! Contract differences from the originals:
//! - CRC data width is fixed at 8 bits per cycle (Amaranth allows any
//!   `data_width`); CRC width is at most 32 (register carried in
//!   `Bits<W>` / `u32` helpers). The full reveng catalog (911 lines of
//!   parameter sets) is not translated; five entries are provided and
//!   any other entry is one `Algorithm` constant + type alias away.
//! - CRC inputs arrive as one `step` callee call per cycle; `crc` and
//!   `match_detected` are query callees reading registered state, so
//!   they return the pre-step value in the step cycle and the updated
//!   value from the next cycle — Amaranth's registered-output timing.
//!   No `step` call = valid/start both low (hold). Ready class E under
//!   this mapping (catalog aliases inherit it): no ready signal upstream
//!   to mask — `step` is always accepted once per cycle and outputs are
//!   registered, cycle-exact against the source-read Amaranth semantics
//!   (no Amaranth simulation was run; see judges above).
//! - ECC is pure combinational helpers (as in SV), generic over data
//!   width DW, parity width PW and codeword width CW as separate
//!   const generics (stable Rust cannot compute CW from DW in a type);
//!   use `ecc_parity_width`/`ecc_codeword_width` to derive consistent
//!   values. Helpers assert the consistency relations.

use ratchet::{cl_component, cl_impl, Bits, ClTrace, Pending};

/// One CRC algorithm parameter set (Amaranth `Algorithm`, Williams
/// model) plus its reveng check/residue values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Algorithm {
    pub crc_width: u32,
    pub polynomial: u32,
    pub initial_crc: u32,
    pub reflect_input: bool,
    pub reflect_output: bool,
    pub xor_output: u32,
    /// CRC of the ASCII string "123456789" (reveng check value).
    pub check: u32,
    /// Register value (output orientation) after a valid trailing CRC.
    pub residue: u32,
}

/// CRC-32/ISO-HDLC (Ethernet, PKZIP, XZ): reflected, init/xor all-ones.
pub const CRC32_ISO_HDLC: Algorithm = Algorithm {
    crc_width: 32,
    polynomial: 0x04c1_1db7,
    initial_crc: 0xffff_ffff,
    reflect_input: true,
    reflect_output: true,
    xor_output: 0xffff_ffff,
    check: 0xcbf4_3926,
    residue: 0xdebb_20e3,
};

/// CRC-32/BZIP2: non-reflected twin of the ISO-HDLC polynomial.
pub const CRC32_BZIP2: Algorithm = Algorithm {
    crc_width: 32,
    polynomial: 0x04c1_1db7,
    initial_crc: 0xffff_ffff,
    reflect_input: false,
    reflect_output: false,
    xor_output: 0xffff_ffff,
    check: 0xfc89_1918,
    residue: 0xc704_dd7b,
};

/// CRC-16/X-25 (IBM-SDLC, ISO-HDLC): reflected, init/xor all-ones.
pub const CRC16_X25: Algorithm = Algorithm {
    crc_width: 16,
    polynomial: 0x1021,
    initial_crc: 0xffff,
    reflect_input: true,
    reflect_output: true,
    xor_output: 0xffff,
    check: 0x906e,
    residue: 0xf0b8,
};

/// CRC-16/XMODEM: non-reflected, zero init, no final xor.
pub const CRC16_XMODEM: Algorithm = Algorithm {
    crc_width: 16,
    polynomial: 0x1021,
    initial_crc: 0x0000,
    reflect_input: false,
    reflect_output: false,
    xor_output: 0x0000,
    check: 0x31c3,
    residue: 0x0000,
};

/// CRC-16/CCITT-FALSE: non-reflected, all-ones init, no final xor.
pub const CRC16_CCITT_FALSE: Algorithm = Algorithm {
    crc_width: 16,
    polynomial: 0x1021,
    initial_crc: 0xffff,
    reflect_input: false,
    reflect_output: false,
    xor_output: 0x0000,
    check: 0x29b1,
    residue: 0x0000,
};

/// Inputs for one `CrcProcessorCL` cycle (Amaranth Processor ports).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct CrcInputs {
    pub start: bool,
    pub valid: bool,
    pub data: u8,
}

/// ECC encoded word: overall parity bit + Hamming codeword, matching
/// the SV packed struct `{parity, code_word}` (parity is the MSB
/// when the pair is flattened).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct EccEncoded<const CW: usize> {
    pub parity: bool,
    pub code_word: Bits<CW>,
}

/// ECC decode result: corrected data, syndrome, and error flags with
/// the SV meanings (single = correctable codeword-bit error,
/// parity_error = overall parity bit in error, double = detected
/// uncorrectable; all clear = no error).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct EccDecoded<const DW: usize, const PW: usize> {
    pub data: Bits<DW>,
    pub syndrome: Bits<PW>,
    pub single_error: bool,
    pub parity_error: bool,
    pub double_error: bool,
}

/// Parity width for a data width, transcribing `cc_pkg`'s
/// `ecc_get_parity_width`: smallest p >= 2 with 2^p >= p + DW + 1.
pub const fn ecc_parity_width(data_width: usize) -> usize {
    let mut p = 2usize;
    while (1usize << p) < p + data_width + 1 {
        p += 1;
    }
    p
}

/// Codeword width (data + Hamming parity; overall parity separate),
/// transcribing `cc_pkg`'s `ecc_get_cw_width`.
pub const fn ecc_codeword_width(data_width: usize) -> usize {
    data_width + ecc_parity_width(data_width)
}

// Plain-integer arithmetic in the helpers is spelled wrapping_*:
// the driver rejects unchecked arithmetic in checked code, and the
// release compiler proves away the overflow checks on these bounded
// loops/shifts, leaving unchecked MIR. All values are bounded well
// inside their types, so wrapping never actually wraps here.
#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    pub use super::{EccDecoded, EccEncoded};

    /// Bit-reflect the low `width` bits of `word`.
    pub fn crc_reflect(word: u32, width: u32) -> u32 {
        let mut out = 0u32;
        let mut i = 0u32;
        while i < width {
            if word.wrapping_shr(i) & 1 == 1 {
                out |= 1u32.wrapping_shl(width.wrapping_sub(1).wrapping_sub(i));
            }
            i = i.wrapping_add(1);
        }
        out
    }

    /// CRC register next state for one 8-bit data word, transcribing
    /// Amaranth `Parameters.compute()` for a single word: the register
    /// is kept in MSB-first orientation (initial value and polynomial
    /// as specified); only the input word is reflected when
    /// `reflect_input` is set. Output reflection/xor are applied by
    /// `crc_output`, never fed back into the register.
    pub fn crc_next_raw(
        crc: u32,
        data: u8,
        width: u32,
        polynomial: u32,
        reflect_input: bool,
    ) -> u32 {
        assert!(width >= 1 && width <= 32);
        let word = if reflect_input {
            crc_reflect(data as u32, 8)
        } else {
            data as u32
        };
        // Widened computation exactly as Amaranth's compute(): align
        // MSBs regardless of width vs data width, 8 shift steps.
        let mut reg = (crc as u64).wrapping_shl(8);
        reg ^= (word as u64).wrapping_shl(width);
        let top_bit = 1u64.wrapping_shl(width.wrapping_add(7));
        let mask = 1u64.wrapping_shl(width.wrapping_add(8)).wrapping_sub(1);
        let poly_shifted = (polynomial as u64).wrapping_shl(8);
        let mut i = 0u32;
        while i < 8 {
            if reg & top_bit != 0 {
                reg = reg.wrapping_shl(1) ^ poly_shifted;
            } else {
                reg = reg.wrapping_shl(1);
            }
            i = i.wrapping_add(1);
        }
        (reg & mask).wrapping_shr(8) as u32
    }

    /// CRC output value from the raw register: optional reflection,
    /// then xor (Amaranth Processor `crc` port).
    pub fn crc_output(raw: u32, width: u32, reflect_output: bool, xor_output: u32) -> u32 {
        let oriented = if reflect_output {
            crc_reflect(raw, width)
        } else {
            raw
        };
        oriented ^ xor_output
    }

    fn is_pow2(x: usize) -> bool {
        x != 0 && (x & x.wrapping_sub(1)) == 0
    }

    /// `cc_ecc_encode`: SECDED encode. Requires CW = DW + PW with PW
    /// the `ecc_parity_width(DW)` value.
    pub fn ecc_encode<const DW: usize, const PW: usize, const CW: usize>(
        data: Bits<DW>,
    ) -> EccEncoded<CW> {
        assert!(CW == DW + PW);
        // Expand data into non-parity codeword positions (1-based
        // positions that are not powers of two), in order.
        let mut expanded = Bits::<CW>::ZERO;
        let mut idx = 0usize;
        let mut pos = 1usize;
        while pos <= CW {
            if !is_pow2(pos) {
                expanded.set(pos.wrapping_sub(1), data.get(idx));
                idx = idx.wrapping_add(1);
            }
            pos = pos.wrapping_add(1);
        }
        // Hamming parity bits: parity i covers positions with bit i set.
        let mut code_word = expanded;
        let mut i = 0usize;
        while i < PW {
            let mut p = false;
            let mut j = 1usize;
            while j <= CW {
                if j.wrapping_shr(i as u32) & 1 == 1 {
                    p = p != expanded.get(j.wrapping_sub(1));
                }
                j = j.wrapping_add(1);
            }
            code_word.set(1usize.wrapping_shl(i as u32).wrapping_sub(1), p);
            i = i.wrapping_add(1);
        }
        // Overall parity over the whole codeword.
        let mut parity = false;
        let mut k = 0usize;
        while k < CW {
            parity = parity != code_word.get(k);
            k = k.wrapping_add(1);
        }
        EccEncoded { parity, code_word }
    }

    /// `cc_ecc_decode`: SECDED decode with the SV flag/correction
    /// semantics described in the module header.
    pub fn ecc_decode<const DW: usize, const PW: usize, const CW: usize>(
        encoded: EccEncoded<CW>,
    ) -> EccDecoded<DW, PW> {
        assert!(CW == DW + PW);
        // Overall parity check: 1 = mismatch.
        let mut parity = encoded.parity;
        let mut k = 0usize;
        while k < CW {
            parity = parity != encoded.code_word.get(k);
            k = k.wrapping_add(1);
        }
        // Syndrome: parity-check i over positions with bit i set.
        let mut syndrome = Bits::<PW>::ZERO;
        let mut i = 0usize;
        while i < PW {
            let mut s = false;
            let mut j = 1usize;
            while j <= CW {
                if j.wrapping_shr(i as u32) & 1 == 1 {
                    s = s != encoded.code_word.get(j.wrapping_sub(1));
                }
                j = j.wrapping_add(1);
            }
            syndrome.set(i, s);
            i = i.wrapping_add(1);
        }
        let syndrome_not_zero = !syndrome.is_zero();
        // Correct whenever syndrome != 0 (also under double error);
        // a syndrome past the codeword flips nothing.
        let mut correct = encoded.code_word;
        if syndrome_not_zero {
            let pos = syndrome.to_u64() as usize;
            if pos >= 1 && pos <= CW {
                correct.set(pos.wrapping_sub(1), !correct.get(pos.wrapping_sub(1)));
            }
        }
        // Extract data from non-parity positions.
        let mut data = Bits::<DW>::ZERO;
        let mut idx = 0usize;
        let mut pos = 1usize;
        while pos <= CW {
            if !is_pow2(pos) {
                data.set(idx, correct.get(pos.wrapping_sub(1)));
                idx = idx.wrapping_add(1);
            }
            pos = pos.wrapping_add(1);
        }
        EccDecoded {
            data,
            syndrome,
            single_error: parity && syndrome_not_zero,
            parity_error: parity && !syndrome_not_zero,
            double_error: !parity && syndrome_not_zero,
        }
    }
}

/// Amaranth CRC `Processor` with 8-bit data words. The const
/// generics are the `Algorithm` fields plus the residue; use the
/// catalog type aliases below or spell a custom algorithm the same
/// way. `W` is the CRC width (<= 32).
#[cl_component(synth)]
pub struct CrcProcessorCL<
    const W: usize,
    const POLY: u32,
    const INIT: u32,
    const REFLECT_IN: bool,
    const REFLECT_OUT: bool,
    const XOR_OUT: u32,
    const RESIDUE: u32,
> {
    // Register carried in u32 (W <= 32): the state default must be
    // value construction, so a Bits<W> register could not take the
    // nonzero INIT const generic as its reset value. Ports are
    // Bits<W>; the stored value is always masked to W bits.
    #[state(default = INIT)]
    pub reg: u32,
    #[pending]
    pub req: Pending<CrcInputs>,
}

impl<
        const W: usize,
        const POLY: u32,
        const INIT: u32,
        const REFLECT_IN: bool,
        const REFLECT_OUT: bool,
        const XOR_OUT: u32,
        const RESIDUE: u32,
    > CrcProcessorCL<W, POLY, INIT, REFLECT_IN, REFLECT_OUT, XOR_OUT, RESIDUE>
{
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<
        const W: usize,
        const POLY: u32,
        const INIT: u32,
        const REFLECT_IN: bool,
        const REFLECT_OUT: bool,
        const XOR_OUT: u32,
        const RESIDUE: u32,
    > CrcProcessorCL<W, POLY, INIT, REFLECT_IN, REFLECT_OUT, XOR_OUT, RESIDUE>
{
    /// Present this cycle's start/valid/data; the register update
    /// lands at the cycle edge, as in Amaranth's sync domain.
    #[callee]
    pub fn step(&mut self, inp: CrcInputs) {
        self.req.set(inp);
    }

    /// Current CRC output (registered; reflection/xor applied).
    #[callee]
    pub fn crc(&self) -> Bits<W> {
        Bits::<W>::from_u64(pure::crc_output(self.reg, W as u32, REFLECT_OUT, XOR_OUT) as u64)
    }

    /// True when the register holds the residue, i.e. the words fed
    /// since `start` end with a valid trailing CRC.
    #[callee]
    pub fn match_detected(&self) -> bool {
        let oriented = if REFLECT_OUT {
            pure::crc_reflect(self.reg, W as u32)
        } else {
            self.reg
        };
        oriented == RESIDUE
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.req.valid() {
            let inp = self.req.consume();
            if inp.valid {
                let source = if inp.start { INIT } else { self.reg };
                let next = pure::crc_next_raw(source, inp.data, W as u32, POLY, REFLECT_IN);
                self.reg = next;
            } else if inp.start {
                self.reg = INIT;
            }
        }
    }
}

/// CRC-32/ISO-HDLC processor (Ethernet/PKZIP/XZ), 8-bit words.
pub type Crc32IsoHdlcCL =
    CrcProcessorCL<32, 0x04c1_1db7, 0xffff_ffff, true, true, 0xffff_ffff, 0xdebb_20e3>;
/// CRC-32/BZIP2 processor, 8-bit words.
pub type Crc32Bzip2CL =
    CrcProcessorCL<32, 0x04c1_1db7, 0xffff_ffff, false, false, 0xffff_ffff, 0xc704_dd7b>;
/// CRC-16/X-25 processor, 8-bit words.
pub type Crc16X25CL = CrcProcessorCL<16, 0x1021, 0xffff, true, true, 0xffff, 0xf0b8>;
/// CRC-16/XMODEM processor, 8-bit words.
pub type Crc16XmodemCL = CrcProcessorCL<16, 0x1021, 0x0000, false, false, 0x0000, 0x0000>;
/// CRC-16/CCITT-FALSE processor, 8-bit words.
pub type Crc16CcittFalseCL = CrcProcessorCL<16, 0x1021, 0xffff, false, false, 0x0000, 0x0000>;
