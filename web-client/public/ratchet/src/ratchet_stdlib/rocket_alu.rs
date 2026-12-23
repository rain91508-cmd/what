//! Rocket integer ALU + AMO ALU + load/store lane steering, as
//! `#[cl_pure]` pure helpers: a datapath-faithful translation of
//! rocket-chip `ALU.scala` (`RocketALU`) and `AMOALU.scala`
//! (`AMOALU`, `StoreGen`, `LoadGen`), with the `fn` / `cmd`
//! encodings of `ALU.scala` / `Consts.scala`.
//!
//! # Attribution / license
//!
//! Translated from freechips.rocketchip.rocket `ALU.scala`,
//! `AMOALU.scala`, `Consts.scala` (rocket-chip, censused checkout
//! at 052ab7b), dual-licensed upstream under LICENSE.SiFive
//! (Apache-2.0) and LICENSE.Berkeley (BSD-3-Clause style,
//! Copyright (c) 2012-2014 The Regents of the University of
//! California). File-level license: Apache-2.0 (election); not
//! covered by a blanket MIT grant.
//!
//! Licensed under the Apache License, Version 2.0 (the
//! "License"); you may not use this file except in compliance
//! with the License. You may obtain a copy of the License at
//! http://www.apache.org/licenses/LICENSE-2.0 — Unless required
//! by applicable law or agreed to in writing, software
//! distributed under the License is distributed on an "AS IS"
//! BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either
//! express or implied. See the License for the specific
//! language governing permissions and limitations under
//! License.
//!
//! # ALU `func` encoding (5 bits, `ALU.scala` object `ALU`)
//!
//! ```text
//!  0 FN_ADD    1 FN_SL     2 FN_SEQ    3 FN_SNE    4 FN_XOR
//!  5 FN_SR     6 FN_OR     7 FN_AND    8 FN_CZEQZ  9 FN_CZNEZ
//! 10 FN_SUB   11 FN_SRA   12 FN_SLT   13 FN_SGE   14 FN_SLTU
//! 15 FN_SGEU  16 FN_UNARY 17 FN_ROL   18 FN_ROR   19 FN_BEXT
//! 20-23 (unassigned)      24 FN_ANDN  25 FN_ORN   26 FN_XNOR
//! 27 (unassigned)         28 FN_MAX   29 FN_MIN   30 FN_MAXU
//! 31 FN_MINU
//! ```
//!
//! The encoding is load-bearing in the datapath, and this
//! translation keeps it so: `func[3]` is the subtract/invert
//! control (SUB/SRA/SLT../CZEQZ/CZNEZ/ANDN/ORN/XNOR/MAX.. all
//! run the adder as `in1 + ~in2 + 1`), `func[1]`/`func[0]` are
//! the compare unsigned/invert controls, `func[0]` selects
//! rotate direction. `dw64` is rocket's `dw` (`DW_64 = true`,
//! `DW_32 = false`): word forms (`*w`) run the datapath on the
//! low 32 bits (shift amount masked to 5 bits, shift-in high
//! half sign-filled for SRA/zero-filled otherwise) and
//! sign-extend `out[31:0]`; `adder_out`/`cmp_out` are not
//! sign-extended. `use_zbb`/`use_zbs`/`use_czero` are the
//! `coreParams.useZbb` / `useZbs` / `useConditionalZero`
//! elaboration switches, taken as inputs so every configuration
//! is the same helper: with `use_zbb = false`, FN_UNARY /
//! FN_ROL / FN_ROR / FN_MAX..FN_MINU fall through to the
//! shift/logic path (result 0); with `use_zbs = false`, FN_BEXT
//! returns the unmasked shift result; with `use_czero = false`,
//! FN_CZEQZ/FN_CZNEZ return 0. FN_ANDN/FN_ORN/FN_XNOR are not
//! gated in the ALU (decode gates them).
//!
//! FN_UNARY is the Zbb unary group, selected by the 12-bit
//! immediate in `in2[11:0]` exactly as decode presents it
//! (`A2_IMM`): `0x600` clz, `0x601` ctz, `0x602` cpop (word
//! forms clzw/ctzw/cpopw are the same immediates with
//! `dw64 = false`), `0x287` orc.b, `0x6b8` rev8 (RV64;
//! `0x698` on RV32), `0x604` sext.b, `0x605` sext.h, `0x080`
//! zext.h. Any other immediate falls through to the count
//! datapath, as in the circuit: `in2[1]` selects popcount of
//! `in1` (low 32 bits if word form), else the count is the
//! index of the lowest set bit of `in1` (ctz shape, `in2[0]`
//! odd) or of `Reverse(in1)` (clz shape, `in2[0]` even), with
//! the word-form sentinel bit making an all-zero low word
//! count 32 (64/32 for a full-width zero).
//!
//! Translated ISA ops: add/sub/and/or/xor/sll/srl/sra/slt/sltu
//! and word forms; Zbb andn/orn/xnor, clz/ctz/cpop (+w),
//! max/min/maxu/minu, orc.b, rev8, rol/ror (+w), sext.b/h,
//! zext.h; Zicond czero.eqz/nez; Zbs bext/bexti. Excluded, with
//! reason: mul/div/rem reuse `func` values 0-7 as aliases
//! (FN_MUL=FN_ADD etc.) but are computed in the Multiplier, not
//! this ALU (see `m_unit`); Zba sh1/2/3add, add.uw, slli.uw are
//! decode-side pre-shifts of `in1` (`A1_RS1SHL`) feeding
//! FN_ADD/FN_SL, no ALU datapath; Zbs bset/bclr/binv (+i) are
//! decode-side one-hot `in2` (`A2_RS2OH`/`A2_IMMOH`) feeding
//! FN_OR/FN_ANDN/FN_XOR, no dedicated `func`; sext.w is
//! addiw (FN_ADD, `dw64 = false`, `in2 = 0`); Zbkb brev8/pack/
//! packh/packw are not implemented by rocket's ALU (spec forms
//! live in `bitmanip`). FN_SEQ/FN_SNE/FN_SGE/FN_SGEU exist for
//! branch compare: only `cmp_out` is meaningful (`out` is 0 for
//! SEQ/SNE and the un-inverted `slt` bit for SGE/SGEU, as wired).
//! Unassigned `func` 20-23/27 return the shift/logic fall-through
//! (0, sign-extended if word form); `adder_out`/`cmp_out` still
//! follow the encoding bits. All of these circuit-defined
//! corners are replicated, not cleaned up.
//!
//! # AMOALU `cmd` encoding (5 bits, `Consts.scala`)
//!
//! ```text
//!  4 M_XA_SWAP  8 M_XA_ADD  9 M_XA_XOR 10 M_XA_OR  11 M_XA_AND
//! 12 M_XA_MIN  13 M_XA_MAX 14 M_XA_MINU 15 M_XA_MAXU
//! ```
//!
//! `amoalu` returns `(out, out_unmasked)`: `out_unmasked` is
//! the raw operation result, `out` merges it into `lhs` under
//! the byte `mask` (`wmask & result | ~wmask & lhs`). Swap is
//! the min/max path with both selects low, yielding `rhs`.
//! The adder carry chain is partitioned at each sub-width
//! boundary whose top mask byte is clear, and the min/max
//! compare width is the widest of `N, N/2, .., 32` whose
//! `mask[w/16]` bit is set (falling through to the 32-bit
//! compare if none is). Consequences, as in the circuit: word
//! AMOs at either half and doubleword AMOs are ISA-correct in
//! `out` under the usual steering (`rhs` replicated by
//! `store_gen`, `mask` from `store_gen`); `out_unmasked` may
//! differ from the ISA value outside the masked lanes (carry
//! or compare spill). Sub-word (byte/half) AMO logic/swap are
//! masked-correct at any offset, but sub-word add is not: the
//! replicated `rhs` adds in every lane and carries propagate
//! into the target lane from below (only the 32-bit boundary
//! is partitioned), so byte/half add is correct only at lane
//! offset 0. Sub-word min/max are likewise unsupported: no
//! mask bit names a sub-32 compare width. Zabha would need a
//! different circuit/steering.
//! Non-AMO `cmd` values follow the same datapath (min/max path
//! unless the add/logic decodes match). LR/SC have no ALU.
//!
//! # Lane steering (`StoreGen` / `LoadGen`)
//!
//! `store_gen(typ, addr, dat)` returns `(byte_mask, data,
//! misaligned)`: `typ` is log2 of the access size in bytes
//! (0 byte, 1 half, 2 word, 3 double), truncated to the
//! circuit's `size` width (2 bits at these widths); `data` is
//! `dat`'s low `2^typ` bytes replicated across the full width,
//! `byte_mask` the addressed lanes. `load_gen(typ, signed,
//! addr, dat, zero)` extracts the addressed lanes of `dat` and
//! sign/zero-extends; `zero` forces the low byte lane result
//! to zero (the circuit's `zero` input, used for AMO/LR
//! return steering). The `_word` variants are `wordData`:
//! steering that only distinguishes word-and-above sizes
//! (sub-word `typ` passes `dat` through / extracts at word
//! granularity), for callers that guarantee `typ >= 2` and a
//! word-aligned `addr` (`addr[1:0]` is ignored).
//!
//! # Equivalence judge
//!
//! Directed + deterministic randomized RISC-V-semantics goldens
//! per op (every `func`/`cmd`, both `dw` forms, config switches
//! on and off, AMO word/doubleword at both offsets composed
//! with the steering helpers, load/store steering at every
//! size/offset/sign), plus circuit-corner goldens for the
//! documented quirks (see `tests/rocket_alu.rs`). Formal: SAT
//! miter of a behavioral SV twin of this file against
//! firtool-elaborated SV of the original Scala (ALU at xLen 32
//! and 64, AMOALU at 64), all inputs free including `func`,
//! `cmd`, `mask` and the config switches tied per elaboration
//! (see `tests/rocket_alu_formal/`).

/// `dw` input values (`Consts.scala`): word form.
pub const DW_32: bool = false;
/// `dw` input values (`Consts.scala`): full-width form
/// (`DW_XPR` is also `DW_64`).
pub const DW_64: bool = true;

pub const FN_ADD: u32 = 0;
pub const FN_SL: u32 = 1;
pub const FN_SEQ: u32 = 2;
pub const FN_SNE: u32 = 3;
pub const FN_XOR: u32 = 4;
pub const FN_SR: u32 = 5;
pub const FN_OR: u32 = 6;
pub const FN_AND: u32 = 7;
pub const FN_CZEQZ: u32 = 8;
pub const FN_CZNEZ: u32 = 9;
pub const FN_SUB: u32 = 10;
pub const FN_SRA: u32 = 11;
pub const FN_SLT: u32 = 12;
pub const FN_SGE: u32 = 13;
pub const FN_SLTU: u32 = 14;
pub const FN_SGEU: u32 = 15;
pub const FN_UNARY: u32 = 16;
pub const FN_ROL: u32 = 17;
pub const FN_ROR: u32 = 18;
pub const FN_BEXT: u32 = 19;
pub const FN_ANDN: u32 = 24;
pub const FN_ORN: u32 = 25;
pub const FN_XNOR: u32 = 26;
pub const FN_MAX: u32 = 28;
pub const FN_MIN: u32 = 29;
pub const FN_MAXU: u32 = 30;
pub const FN_MINU: u32 = 31;

pub const M_XA_SWAP: u32 = 4;
pub const M_XA_ADD: u32 = 8;
pub const M_XA_XOR: u32 = 9;
pub const M_XA_OR: u32 = 10;
pub const M_XA_AND: u32 = 11;
pub const M_XA_MIN: u32 = 12;
pub const M_XA_MAX: u32 = 13;
pub const M_XA_MINU: u32 = 14;
pub const M_XA_MAXU: u32 = 15;

pub use pure::{alu, amoalu, load_gen, load_gen_word, store_gen, store_gen_word};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    fn reverse<const N: usize>(x: Bits<N>) -> Bits<N> {
        let mut r = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            r.set(i, x.get(N - 1 - i));
            i += 1;
        }
        r
    }

    /// Low `w` bits of `x`, zero above.
    fn low<const N: usize>(x: Bits<N>, w: usize) -> Bits<N> {
        let mut r = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < w && i < N {
            r.set(i, x.get(i));
            i += 1;
        }
        r
    }

    /// Sign-extend the low `w` bits of `x` to `N`.
    fn sext_low<const N: usize>(x: Bits<N>, w: usize) -> Bits<N> {
        let mut r = low(x, w);
        let sign = w > 0 && w <= N && x.get(w - 1);
        let mut i = w;
        while i < N {
            r.set(i, sign);
            i += 1;
        }
        r
    }

    fn bit(v: u32, i: u32) -> bool {
        v.wrapping_shr(i) & 1 == 1
    }

    /// Rocket `ALU` (xLen = `N`, 32 or 64): returns
    /// `(out, adder_out, cmp_out)`. See the module header for
    /// the `func` encoding, config switches, and which outputs
    /// are meaningful per op. `func` must be < 32 (5-bit port).
    pub fn alu<const N: usize>(
        dw64: bool,
        func: u32,
        in1: Bits<N>,
        in2: Bits<N>,
        use_zbb: bool,
        use_zbs: bool,
        use_czero: bool,
    ) -> (Bits<N>, Bits<N>, bool) {
        assert!(N == 32 || N == 64);
        assert!(func < 32);
        let dw32 = !dw64;
        // Encoding-bit controls (ALU.scala object ALU).
        let is_sub = bit(func, 3);
        let cmp_unsigned = bit(func, 1);
        let cmp_inverted = bit(func, 0);
        let cmp_eq = !bit(func, 3);
        let is_cmp = func >= 12 && func <= 15;
        let shift_reverse = func != 5 && func != 11 && func != 18 && func != 19;

        // ADD, SUB (and the compare subtraction).
        let in2_inv = if is_sub { !in2 } else { in2 };
        let in1_xor_in2 = in1 ^ in2_inv;
        let in1_and_in2 = in1 & in2_inv;
        let adder_out = in1 + in2_inv + Bits::<N>::from_u64(if is_sub { 1 } else { 0 });

        // SLT, SLTU and the branch compare.
        let slt = if in1.get(N - 1) == in2.get(N - 1) {
            adder_out.get(N - 1)
        } else if cmp_unsigned {
            in2.get(N - 1)
        } else {
            in1.get(N - 1)
        };
        let cmp_out = cmp_inverted ^ if cmp_eq { in1_xor_in2.is_zero() } else { slt };

        // SLL, SRL, SRA, BEXT shift datapath. Word forms shift
        // the low 32 bits with the high half filled by the word
        // sign for subtract-class ops (SRA), zero otherwise.
        let shamt = if N == 32 {
            (in2.to_u64() & 0x1f) as usize
        } else {
            ((in2.to_u64() & 0x1f) | if dw64 { in2.to_u64() & 0x20 } else { 0 }) as usize
        };
        let shin_r = if N == 64 && dw32 {
            sext_low_if(in1, 32, is_sub)
        } else {
            in1
        };
        let shin = if shift_reverse {
            reverse(shin_r)
        } else {
            shin_r
        };
        let shout_r = shift_right_fill(shin, shamt, is_sub && shin.get(N - 1));
        let shout_l = reverse(shout_r);
        let mut shout = Bits::<N>::ZERO;
        if func == 5 || func == 11 || func == 19 {
            shout = shout | shout_r;
        }
        if func == 1 {
            shout = shout | shout_l;
        }

        // AND, OR, XOR, ANDN, ORN, XNOR (in2 pre-inverted by
        // is_sub for the *N forms).
        let mut logic = Bits::<N>::ZERO;
        if func == 4 || func == 6 || func == 25 || func == 26 {
            logic = logic | in1_xor_in2;
        }
        if func == 6 || func == 7 || func == 25 || func == 24 {
            logic = logic | in1_and_in2;
        }

        let bext_mask = if use_zbs && func == 19 {
            Bits::<N>::from_u64(1)
        } else {
            Bits::<N>::ONES
        };
        let mut shift_logic = logic | (shout & bext_mask);
        if is_cmp && slt {
            shift_logic = shift_logic | Bits::<N>::from_u64(1);
        }
        // CZEQZ, CZNEZ (Zicond).
        if use_czero && ((func == 8 && !in2.is_zero()) || (func == 9 && in2.is_zero())) {
            shift_logic = shift_logic | in1;
        }

        // CLZ, CTZ, CPOP, ORC.B, REV8, SEXT.B/H, ZEXT.H.
        let unary = unary_op(dw32, in1, in2);

        // MAX, MIN, MAXU, MINU ride the compare.
        let maxmin_out = if cmp_out { in2 } else { in1 };

        // ROL, ROR: rotate = shift | counter-shift.
        let rot_shamt = (if dw32 { 32 } else { N }) - shamt;
        let rotin = if bit(func, 0) {
            shin_r
        } else {
            reverse(shin_r)
        };
        let rotout_r = shift_right_fill(rotin, rot_shamt, false);
        let rotout_l = reverse(rotout_r);
        let rotout = if bit(func, 0) {
            rotout_r | shout_l
        } else {
            rotout_l | shout_r
        };

        let mut out = shift_logic;
        if func == 0 || func == 10 {
            out = adder_out;
        } else if use_zbb && func == 16 {
            out = unary;
        } else if use_zbb && func >= 28 {
            out = maxmin_out;
        } else if use_zbb && (func == 17 || func == 18) {
            out = rotout;
        }
        if N > 32 && dw32 {
            out = sext_low(out, 32);
        }
        (out, adder_out, cmp_out)
    }

    /// `sext_low(x, w)` when `sign_fill`, else zero-extended low
    /// `w` bits (the word-form shift-in high half).
    fn sext_low_if<const N: usize>(x: Bits<N>, w: usize, sign_fill: bool) -> Bits<N> {
        if sign_fill {
            sext_low(x, w)
        } else {
            low(x, w)
        }
    }

    /// Logical shift right by `shamt` (may be >= N) with the
    /// vacated high bits filled by `fill`.
    fn shift_right_fill<const N: usize>(x: Bits<N>, shamt: usize, fill: bool) -> Bits<N> {
        let mut r = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            let src = i + shamt;
            r.set(i, if src < N { x.get(src) } else { fill });
            i += 1;
        }
        r
    }

    /// FN_UNARY datapath: count group plus the immediate-table
    /// forms. `in2[11:0]` is the decode immediate.
    fn unary_op<const N: usize>(dw32: bool, in1: Bits<N>, in2: Bits<N>) -> Bits<N> {
        // Count: cpop if in2[1], else lowest-set-bit index of
        // tz_in (see module header).
        let count = if in2.get(1) {
            crate::helpers::pure::pop_count(if dw32 { low(in1, 32) } else { in1 })
        } else {
            let mut c = N as u32;
            let mut i = 0usize;
            let mut seen = false;
            while i <= N {
                if !seen && tz_bit(dw32, in1, in2.get(0), i) {
                    c = i as u32;
                    seen = true;
                }
                i += 1;
            }
            c
        };
        let imm = in2.to_u64() & 0xfff;
        let rev8_imm = if N == 32 { 0x698 } else { 0x6b8 };
        if imm == 0x287 {
            // orc.b: each byte all-ones iff nonzero.
            let mut r = Bits::<N>::ZERO;
            let mut b = 0usize;
            while b < N / 8 {
                let mut nz = false;
                let mut i = 0usize;
                while i < 8 {
                    if in1.get(b * 8 + i) {
                        nz = true;
                    }
                    i += 1;
                }
                let mut i = 0usize;
                while i < 8 {
                    r.set(b * 8 + i, nz);
                    i += 1;
                }
                b += 1;
            }
            r
        } else if imm == rev8_imm {
            let mut r = Bits::<N>::ZERO;
            let mut b = 0usize;
            while b < N / 8 {
                let mut i = 0usize;
                while i < 8 {
                    r.set(b * 8 + i, in1.get((N / 8 - 1 - b) * 8 + i));
                    i += 1;
                }
                b += 1;
            }
            r
        } else if imm == 0x080 {
            low(in1, 16)
        } else if imm == 0x604 {
            sext_low(in1, 8)
        } else if imm == 0x605 {
            sext_low(in1, 16)
        } else {
            Bits::<N>::from_u64(count as u64)
        }
    }

    /// Bit `i` of the count datapath's `tz_in`: keyed by
    /// `{dw32, !in2_0}` — 0: in1, 1: Reverse(in1),
    /// 2: 1 ## in1[31:0], 3: 1 ## Reverse(in1[31:0]).
    fn tz_bit<const N: usize>(dw32: bool, in1: Bits<N>, in2_0: bool, i: usize) -> bool {
        if dw32 {
            if i == 32 {
                true
            } else if i < 32 {
                if in2_0 {
                    in1.get(i)
                } else {
                    in1.get(31 - i)
                }
            } else {
                false
            }
        } else if i < N {
            if in2_0 {
                in1.get(i)
            } else {
                in1.get(N - 1 - i)
            }
        } else {
            false
        }
    }

    /// Rocket `AMOALU` (operandBits = `N` = 32/64/128/256):
    /// returns `(out, out_unmasked)`. `mask` is the byte mask
    /// (low `N/8` bits), `cmd` the 5-bit `M_XA_*` encoding.
    /// See the module header for steering requirements.
    pub fn amoalu<const N: usize>(
        mask: u32,
        cmd: u32,
        lhs: Bits<N>,
        rhs: Bits<N>,
    ) -> (Bits<N>, Bits<N>) {
        assert!(N == 32 || N == 64 || N == 128 || N == 256);
        assert!(cmd < 32);
        let is_max = cmd == 13 || cmd == 15;
        let is_min = cmd == 12 || cmd == 14;
        let is_add = cmd == 8;
        let logic_and = cmd == 10 || cmd == 11;
        let logic_xor = cmd == 9 || cmd == 10;

        // Adder with the carry chain partitioned at each
        // sub-width boundary whose top mask byte is clear.
        let mut carry_mask = Bits::<N>::ONES;
        let mut w = 32usize;
        while w < N {
            if !bit(mask, (w / 8 - 1) as u32) {
                carry_mask.set(w - 1, false);
            }
            w *= 2;
        }
        let adder_out = (lhs & carry_mask) + (rhs & carry_mask);

        // Min/max compare at the widest width the mask names
        // (mask[w/16]), falling through to 32.
        let signed = cmd & 2 == 0;
        let mut less = amo_less(lhs, rhs, 32, signed);
        let mut w = 32usize;
        while w <= N {
            if bit(mask, (w / 16) as u32) {
                less = amo_less(lhs, rhs, w, signed);
            }
            w *= 2;
        }
        let pick_lhs = if less { is_min } else { is_max };
        let minmax = if pick_lhs { lhs } else { rhs };

        let mut logic = Bits::<N>::ZERO;
        if logic_and {
            logic = logic | (lhs & rhs);
        }
        if logic_xor {
            logic = logic | (lhs ^ rhs);
        }
        let out_unmasked = if is_add {
            adder_out
        } else if logic_and || logic_xor {
            logic
        } else {
            minmax
        };

        let mut wmask = Bits::<N>::ZERO;
        let mut b = 0usize;
        while b < N / 8 {
            if bit(mask, b as u32) {
                let mut i = 0usize;
                while i < 8 {
                    wmask.set(b * 8 + i, true);
                    i += 1;
                }
            }
            b += 1;
        }
        let out = (wmask & out_unmasked) | (!wmask & lhs);
        (out, out_unmasked)
    }

    /// `lhs < rhs` over the low `w` bits, signed per `signed`.
    fn amo_less<const N: usize>(lhs: Bits<N>, rhs: Bits<N>, w: usize, signed: bool) -> bool {
        if lhs.get(w - 1) == rhs.get(w - 1) {
            low(lhs, w) < low(rhs, w)
        } else if signed {
            lhs.get(w - 1)
        } else {
            rhs.get(w - 1)
        }
    }

    /// `StoreGen`: `(byte_mask, replicated_data, misaligned)`
    /// for an access of `2^typ` bytes at `addr` within an
    /// `N`-bit (32/64) lane group. `typ` is truncated to the
    /// circuit's 2-bit `size`.
    pub fn store_gen<const N: usize>(
        typ: u32,
        addr: Bits<N>,
        dat: Bits<N>,
    ) -> (u32, Bits<N>, bool) {
        store_gen_from(typ, addr, dat, 0)
    }

    /// `StoreGen.wordData` variant: replication only
    /// distinguishes word-and-above sizes.
    pub fn store_gen_word<const N: usize>(
        typ: u32,
        addr: Bits<N>,
        dat: Bits<N>,
    ) -> (u32, Bits<N>, bool) {
        store_gen_from(typ, addr, dat, 2)
    }

    fn store_gen_from<const N: usize>(
        typ: u32,
        addr: Bits<N>,
        dat: Bits<N>,
        from: usize,
    ) -> (u32, Bits<N>, bool) {
        assert!(N == 32 || N == 64);
        let max_size = N / 8;
        let size = typ & 3;
        let misaligned = (addr.to_u64() as u32
            & 1u32.wrapping_shl(size).wrapping_sub(1)
            & (max_size as u32 - 1))
            != 0;
        // Byte mask, built bit-serially as in the circuit.
        let mut mask = 1u32;
        let mut i = 0usize;
        while 1usize.wrapping_shl(i as u32) < max_size {
            let upper = (if addr.get(i) { mask } else { 0 })
                | if size as usize >= i + 1 {
                    1u32.wrapping_shl(1u32.wrapping_shl(i as u32))
                        .wrapping_sub(1)
                } else {
                    0
                };
            let lower = if addr.get(i) { 0 } else { mask };
            mask = upper.wrapping_shl(1u32.wrapping_shl(i as u32)) | lower;
            i += 1;
        }
        // Replicated store data.
        let mut data = dat;
        let mut i = from;
        let mut done = false;
        while !done {
            if 1usize.wrapping_shl(i as u32) >= max_size {
                data = dat;
                done = true;
            } else if size as usize == i {
                data = replicate_low(dat, 8usize.wrapping_shl(i as u32));
                done = true;
            } else {
                i += 1;
            }
        }
        (mask, data, misaligned)
    }

    /// Low `w` bits of `dat` replicated across `N` (`w` divides
    /// `N` at every call site).
    fn replicate_low<const N: usize>(dat: Bits<N>, w: usize) -> Bits<N> {
        let mut r = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            r.set(i, dat.get(i % w));
            i += 1;
        }
        r
    }

    /// `LoadGen`: extract the `2^typ`-byte lanes at `addr` from
    /// `dat`, sign-extending if `signed`, else zero-extending.
    /// `zero` forces a zero result at byte granularity (see
    /// module header). `typ` is truncated to 2 bits.
    pub fn load_gen<const N: usize>(
        typ: u32,
        signed: bool,
        addr: Bits<N>,
        dat: Bits<N>,
        zero: bool,
    ) -> Bits<N> {
        load_gen_from(typ, signed, addr, dat, zero, 0)
    }

    /// `LoadGen.wordData` variant: extraction only
    /// distinguishes word-and-above sizes.
    pub fn load_gen_word<const N: usize>(
        typ: u32,
        signed: bool,
        addr: Bits<N>,
        dat: Bits<N>,
        zero: bool,
    ) -> Bits<N> {
        load_gen_from(typ, signed, addr, dat, zero, 2)
    }

    fn load_gen_from<const N: usize>(
        typ: u32,
        signed: bool,
        addr: Bits<N>,
        dat: Bits<N>,
        zero: bool,
        from: usize,
    ) -> Bits<N> {
        assert!(N == 32 || N == 64);
        let max_size = N / 8;
        let size = (typ & 3) as usize;
        let mut res = dat;
        let mut i = 0usize;
        while 1usize.wrapping_shl(i as u32) < max_size {
            i += 1;
        }
        // i = log2(max_size); step down to `from`.
        while i > from {
            i -= 1;
            let pos = 8usize.wrapping_shl(i as u32);
            let shifted = if addr.get(i) {
                shift_right_fill(res, pos, false)
            } else {
                res
            };
            let do_zero = i == 0 && zero;
            let zeroed = if do_zero {
                Bits::<N>::ZERO
            } else {
                low(shifted, pos)
            };
            let fill = signed && zeroed.get(pos - 1);
            let mut next = zeroed;
            let mut j = pos;
            while j < N {
                next.set(
                    j,
                    if size == i || do_zero {
                        fill
                    } else {
                        res.get(j)
                    },
                );
                j += 1;
            }
            res = next;
        }
        res
    }
}
