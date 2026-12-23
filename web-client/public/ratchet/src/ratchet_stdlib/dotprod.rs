//! Packed dot products: integer dot4 (4x8-bit lanes) and dot2
//! (2x16-bit lanes) into a 32-bit accumulator, and fused
//! E4M3 -> FP32 dot products, as `#[cl_pure]` pure helpers
//! (synth subset; combinational, no state, no latency — wrap
//! in a component with pending slots for staging).
//!
//! # Attribution / license
//!
//! Integer family: structure follows the PULP Xpulp dotp unit
//! in CV32E40P (`rtl/cv32e40p_mult.sv`, dot section; decoder
//! forms `cv.dotup`/`cv.dotusp`/`cv.dotsp` and the
//! sum-accumulate `cv.sdot*` variants), decomposed here into
//! per-signedness pure helpers. CV32E40P is licensed under
//! the Solderpad Hardware License v0.51, which permits the
//! licensee to elect treatment under the Apache License 2.0;
//! that election is made here:
//!
//! Copyright (c) 2020 OpenHW Group. Licensed under the
//! Apache License, Version 2.0 (the "License"); you may not
//! use this file except in compliance with the License. You
//! may obtain a copy of the License at
//! http://www.apache.org/licenses/LICENSE-2.0 — Unless
//! required by applicable law or agreed to in writing,
//! software distributed under the License is distributed on
//! an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF
//! ANY KIND, either express or implied. See the License for
//! the specific language governing permissions and
//! limitations under the License.
//!
//! The wrapping-accumulator semantics also match ARM
//! SDOT/UDOT/USDOT, x86 VPDPBUSD (its `...S` form is the
//! saturating option below), and the draft RISC-V Zvdot4a8i
//! quad-widening dot (semantics only; no code taken).
//!
//! FP family: fused single-rounding shape follows the
//! pulp-platform cvfpu fork's `fpnew_sdotp_multi.sv` (the
//! Snitch/Spatz XFDOTP datapath; SHL-0.51, Apache election
//! as above), restricted to the single format pair
//! E4M3 x E4M3 -> FP32 and decomposed to an exact-integer
//! sum-of-products plus the shared `fp_foundation` rounding
//! funnel. The E4M3 encoding/policy is the OCP FP8 E4M3
//! format (see below); no code was translated from the
//! multi-format sdotp shell.
//!
//! # Integer contract: lanes, exactness, accumulator overflow
//!
//! Lane order: lane 0 is the least significant byte (dot4)
//! or halfword (dot2) of each packed `Bits<32>` operand;
//! lane `i` of `a` multiplies lane `i` of `b`. Signedness
//! is per operand: the named forms are `ss` (both signed),
//! `uu` (both unsigned), `su` (`a` signed, `b` unsigned)
//! and `us` (the swap; identical sum, provided for naming
//! symmetry with scalar-broadcast ISA forms). The generic
//! forms take the two signedness bits explicitly, mirroring
//! the upstream 1-bit sign-extension trick
//! (`{signed & msb, lane}` into one signed multiplier).
//!
//! Products and their lane sum are EXACT: dot4's sum fits
//! 19 bits (range ss [-65024, 65536], uu [0, 260100],
//! su/us [-130560, 129540]) and dot2's fits 33 bits. The
//! sum is formed in an exact wide intermediate and narrowed
//! exactly once, at the accumulator add. In particular
//! dot2 does NOT truncate products to 32 bits before adding
//! (the upstream PULP dot-short path does; the only
//! exposing case, `2 * (-32768)^2 = 2^31`, wraps to
//! `-2^31` under the wrapping contract either way, but the
//! saturating option below sees the exact sum and clamps
//! to `i32::MAX`). There is no intermediate pair-sum
//! saturation (the x86 PMADDUBSW anti-pattern).
//!
//! Accumulator overflow is an explicit contract parameter,
//! because it is the only place overflow can occur:
//!
//! * WRAP (the default, and the named forms): the result is
//!   `(acc + exact_sum) mod 2^32`, read as `i32`. This is
//!   the PULP / Zvdot4a8i / ARM / x86-VPDPBUSD semantics;
//!   repeated accumulation wraps silently, by design.
//! * SATURATE (`*_sat` named forms, or `saturate = true`
//!   in the generic forms): the result is
//!   `clamp(acc + exact_sum, i32::MIN, i32::MAX)` — signed
//!   saturation of the 32-bit accumulator regardless of lane
//!   signedness (x86 VPDPBUSDS shape). Note saturating
//!   accumulation is non-associative: split-K partial sums
//!   saturated per chunk do not equal one sequential
//!   saturating accumulation; the grouping is the caller's
//!   contract, judged as stated.
//!
//! `dot4_8_exact` / `dot2_16_exact` expose the exact lane
//! sum (`i64`) with no accumulator, for callers widening
//! further. `dot4_8_bcast` replicates one 8-bit scalar
//! across the `b` lanes (PULP `.sc` shape).
//!
//! # FP contract: fused single rounding, E4M3 policy
//!
//! `e4m3_dot4(a, b, acc, rm)` computes
//! `acc + a0*b0 + a1*b1 + a2*b2 + a3*b3` (lane 0 = LSB
//! byte) as a FUSED dot: every product is exact, the
//! five-term sum is formed exactly (products are exact
//! scaled integers; the FP32 accumulator is aligned into
//! the same exact window), and the result is rounded ONCE
//! to FP32 with mode `rm` (RISC-V `frm` encoding as in
//! `fp_foundation`: 0 RNE, 1 RTZ, 2 RDN, 3 RUP, 4 RMM;
//! 5..=7 behave as RNE). Flags are RISC-V `fflags` bits
//! (NV=16, OF=4, UF=2, NX=1; DZ never). The result is
//! therefore order-independent: permuting lanes cannot
//! change it.
//!
//! This is a different function from an FMA chain
//! (`fma(a3,b3, fma(a2,b2, ... fma(a0,b0,acc)))`), which
//! rounds after every product and can differ in the last
//! ulp(s), in overflow point, and in NaN behaviour — the
//! RedMule / Gemmini-FP-mesh contract. Callers needing
//! chain compatibility must compose `fp_addmul::f32_fmadd`
//! themselves; this block is the sdotp/mxdotp-style fused
//! contract only. `tests/dotprod.rs` carries a directed
//! discriminator (acc = 2^20, four products of 2^-4: fused
//! gives 2^20 + 1/4 exactly, the chain rounds each half-ulp
//! tie back to 2^20).
//!
//! E4M3 policy (OCP FP8, named by encoding — never bare
//! "FP8", and NOT the AMD FNUZ variant): 1 sign, 4 exponent
//! (bias 7), 3 mantissa bits. Exponent 0 is subnormal/zero
//! (min subnormal 2^-9, gradual, never flushed); exponents
//! 1..=15 are normal, so 0x78..=0x7e are the finite values
//! 256..=448 (max finite 448) — there is NO infinity. The
//! only NaN encodings are 0x7f and 0xff (sign ignored);
//! E4M3 has no signaling/quiet distinction and its NaNs
//! are treated as quiet here (OCP / Zvfofp8min policy).
//!
//! Specials, exhaustively: if any lane is an E4M3 NaN
//! (even multiplied by a zero lane) or the accumulator is
//! a NaN, the result is the canonical FP32 qNaN
//! `0x7fc00000`; NV is raised iff the FP32 accumulator is
//! a signaling NaN (E4M3 NaN lanes alone raise no NV, per
//! the quiet policy above). An infinite accumulator (the
//! products are always finite, |sum| <= 4 * 448^2) yields
//! that infinity, no flags. Overflow is likewise
//! unreachable under RNE/RTZ/RDN/RMM (|product sum| < 2^20
//! against a half-ulp of 2^103 at the top of the FP32
//! range); only directed RUP/RDN past max-finite reaches
//! inf through the shared funnel, with OF+NX. UF is in
//! fact unreachable
//! here: the smallest nonzero product magnitude is 2^-18,
//! so a nonzero exact total is either >= 2^-41 in
//! magnitude (cancellation against an FP32 accumulator) or
//! an exact subnormal accumulator alone — never tiny and
//! inexact. The funnel would raise UF+NX if it arose. An exactly-zero total
//! is -0 iff every term (accumulator and each product) is
//! -0, or under RDN when the zero arises from cancellation
//! or mixed-sign zeros; otherwise +0 (IEEE sum-of-zeros).
//! `e4m3_dot2` is the 2-lane packed form (`Bits<16>`
//! operands); `e4m3_dot::<K>` is the generic lane-array
//! form (K <= 4096 keeps the exact product sum inside the
//! internal window; asserted). `e4m3_to_f32` widens one
//! lane exactly (NaN -> canonical qNaN, no flags: a pure
//! widening convert, quiet policy as above).
//!
//! # Equivalence judge
//!
//! `tests/dotprod.rs`: integer forms against an independent
//! `i64` golden — single-lane-exhaustive over all 65536
//! byte pairs for every signedness combination, corner
//! cube over {-128,-1,0,1,127,128,255} lane values with
//! accumulator extremes for wrap and saturate, asymmetric
//! lane-order KATs, randomized full-width vectors. FP form
//! against an exact-rational golden (scaled-integer sum,
//! rounded once by an independent test-side funnel) —
//! exhaustive single-product over all 256x256 E4M3 pairs,
//! exhaustive widening over all 256 codes, specials matrix,
//! all rounding modes, randomized dot4/dot2/K-lane vectors
//! with directed accumulator exponents, lane-permutation
//! invariance, and the fused-vs-FMA-chain discriminator.
//! Formal: `tests/dotprod_formal/` holds a hand-written
//! SystemVerilog twin of the integer dot4/dot2 datapath
//! (1-bit-extension form) proven by yosys SAT against the
//! behavioral exact-sum golden for ss/uu/su, wrap and
//! saturate. Result at landing: tests pass in debug and release; formal miters PASS where present.

pub use pure::{
    dot2_16, dot2_16_exact, dot2_ss, dot2_ss_sat, dot2_su, dot2_su_sat, dot2_us, dot2_us_sat,
    dot2_uu, dot2_uu_sat, dot4_8, dot4_8_bcast, dot4_8_exact, dot4_ss, dot4_ss_sat, dot4_su,
    dot4_su_sat, dot4_us, dot4_us_sat, dot4_uu, dot4_uu_sat, e4m3_dot, e4m3_dot2, e4m3_dot4,
    e4m3_is_nan, e4m3_to_f32,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    // ---------- integer dot4 / dot2 ----------

    /// Value of one packed lane: `width` bits at `shift`,
    /// sign-extended iff `signed` (the 1-bit-extension trick
    /// spelled out as an exact integer).
    fn lane(packed: u32, shift: u32, width: u32, signed: bool) -> i64 {
        let mask = (1u32).wrapping_shl(width).wrapping_sub(1);
        let raw = packed.wrapping_shr(shift) & mask;
        if signed && raw.wrapping_shr(width.wrapping_sub(1)) & 1 != 0 {
            (raw as i64).wrapping_sub(1i64.wrapping_shl(width))
        } else {
            raw as i64
        }
    }

    /// Exact dot4 lane sum (no accumulator): 4 lanes of
    /// 8 bits, lane 0 = LSB byte. Fits 19 bits.
    pub fn dot4_8_exact(a: Bits<32>, b: Bits<32>, a_signed: bool, b_signed: bool) -> i64 {
        let (pa, pb) = (a.to_u64() as u32, b.to_u64() as u32);
        let mut sum = 0i64;
        let mut i = 0u32;
        while i < 4 {
            sum = sum.wrapping_add(lane(pa, i.wrapping_mul(8), 8, a_signed).wrapping_mul(lane(
                pb,
                i.wrapping_mul(8),
                8,
                b_signed,
            )));
            i = i.wrapping_add(1);
        }
        sum
    }

    /// Exact dot2 lane sum (no accumulator): 2 lanes of
    /// 16 bits, lane 0 = low halfword. Fits 33 bits; products
    /// are not truncated before the add (see module docs).
    pub fn dot2_16_exact(a: Bits<32>, b: Bits<32>, a_signed: bool, b_signed: bool) -> i64 {
        let (pa, pb) = (a.to_u64() as u32, b.to_u64() as u32);
        lane(pa, 0, 16, a_signed)
            .wrapping_mul(lane(pb, 0, 16, b_signed))
            .wrapping_add(lane(pa, 16, 16, a_signed).wrapping_mul(lane(pb, 16, 16, b_signed)))
    }

    /// The one accumulator narrowing: wrap mod 2^32
    /// (`saturate = false`, the default contract) or signed
    /// saturation to the `i32` range.
    fn accumulate(acc: i32, exact_sum: i64, saturate: bool) -> i32 {
        if saturate {
            let total = (acc as i64).wrapping_add(exact_sum);
            if total > 2147483647 {
                2147483647
            } else if total < -2147483648 {
                -2147483648
            } else {
                total as i32
            }
        } else {
            acc.wrapping_add(exact_sum as i32)
        }
    }

    /// Generic dot4: per-operand signedness bits and the
    /// explicit accumulator-overflow parameter
    /// (`saturate = false` wraps, the ISA default).
    pub fn dot4_8(
        a: Bits<32>,
        b: Bits<32>,
        acc: i32,
        a_signed: bool,
        b_signed: bool,
        saturate: bool,
    ) -> i32 {
        accumulate(acc, dot4_8_exact(a, b, a_signed, b_signed), saturate)
    }

    /// Generic dot2: see `dot4_8`.
    pub fn dot2_16(
        a: Bits<32>,
        b: Bits<32>,
        acc: i32,
        a_signed: bool,
        b_signed: bool,
        saturate: bool,
    ) -> i32 {
        accumulate(acc, dot2_16_exact(a, b, a_signed, b_signed), saturate)
    }

    /// Dot4 with the `b` scalar replicated across all lanes
    /// (PULP `.sc` shape); `scalar` is the raw 8-bit pattern,
    /// interpreted per `b_signed`.
    pub fn dot4_8_bcast(
        a: Bits<32>,
        scalar: Bits<8>,
        acc: i32,
        a_signed: bool,
        b_signed: bool,
        saturate: bool,
    ) -> i32 {
        let s = scalar.to_u64() as u32;
        let packed = s | s.wrapping_shl(8) | s.wrapping_shl(16) | s.wrapping_shl(24);
        dot4_8(
            a,
            Bits::<32>::from_u64(packed as u64),
            acc,
            a_signed,
            b_signed,
            saturate,
        )
    }

    // Named forms: wrapping accumulator (the default).
    pub fn dot4_ss(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot4_8(a, b, acc, true, true, false)
    }
    pub fn dot4_uu(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot4_8(a, b, acc, false, false, false)
    }
    /// `a` signed, `b` unsigned (Zvdot4a8i `su`; PULP
    /// `cv.dotusp` has this operand order: a unsigned is
    /// `dot4_us`).
    pub fn dot4_su(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot4_8(a, b, acc, true, false, false)
    }
    pub fn dot4_us(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot4_8(a, b, acc, false, true, false)
    }
    pub fn dot2_ss(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot2_16(a, b, acc, true, true, false)
    }
    pub fn dot2_uu(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot2_16(a, b, acc, false, false, false)
    }
    pub fn dot2_su(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot2_16(a, b, acc, true, false, false)
    }
    pub fn dot2_us(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot2_16(a, b, acc, false, true, false)
    }

    // Named forms: saturating accumulator (explicit option).
    pub fn dot4_ss_sat(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot4_8(a, b, acc, true, true, true)
    }
    pub fn dot4_uu_sat(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot4_8(a, b, acc, false, false, true)
    }
    pub fn dot4_su_sat(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot4_8(a, b, acc, true, false, true)
    }
    pub fn dot4_us_sat(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot4_8(a, b, acc, false, true, true)
    }
    pub fn dot2_ss_sat(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot2_16(a, b, acc, true, true, true)
    }
    pub fn dot2_uu_sat(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot2_16(a, b, acc, false, false, true)
    }
    pub fn dot2_su_sat(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot2_16(a, b, acc, true, false, true)
    }
    pub fn dot2_us_sat(a: Bits<32>, b: Bits<32>, acc: i32) -> i32 {
        dot2_16(a, b, acc, false, true, true)
    }

    // ---------- fused E4M3 -> FP32 dot ----------

    /// E4M3 NaN test: only 0x7f / 0xff (OCP policy; no
    /// infinity encoding exists).
    pub fn e4m3_is_nan(x: Bits<8>) -> bool {
        x.to_u64() & 0x7f == 0x7f
    }

    /// Decode a finite E4M3 code to `(sign, scaled)` with
    /// value `= scaled * 2^-9`, `scaled` in [0, 229376]
    /// (= 448 * 512). NaN codes decode as scaled 0; callers
    /// check `e4m3_is_nan` first.
    fn e4m3_scaled(x: u64) -> (bool, i64) {
        let sign = x.wrapping_shr(7) & 1 != 0;
        let expf = x.wrapping_shr(3) & 0xf;
        let mant = (x & 0x7) as i64;
        let scaled = if expf == 0 {
            mant // subnormal: mant * 2^-9
        } else {
            // (8 + mant) * 2^(expf-7-3); times 2^9 is
            // (8 + mant) << (expf - 1).
            (8i64.wrapping_add(mant)).wrapping_shl((expf as u32).wrapping_sub(1))
        };
        (sign, scaled)
    }

    /// Exact widening E4M3 -> FP32. NaN -> canonical FP32
    /// qNaN (quiet policy, no flags returned).
    pub fn e4m3_to_f32(x: Bits<8>) -> Bits<32> {
        if e4m3_is_nan(x) {
            return Bits::<32>::from_u64(0x7fc00000);
        }
        let (sign, scaled) = e4m3_scaled(x.to_u64());
        if scaled == 0 {
            return Bits::<32>::from_u64(if sign { 0x80000000 } else { 0 });
        }
        // value = scaled * 2^-9, exact in FP32 (scaled has
        // at most 4 significant bits).
        let bl = crate::fp_foundation::pure::bitlen(scaled as u128);
        let exp = bl.wrapping_sub(1).wrapping_sub(9);
        let mant = (scaled as u128).wrapping_shl((128i32.wrapping_sub(bl)) as u32);
        let (raw, _flags) =
            crate::fp_foundation::pure::round_pack::<8, 23>(sign, exp, mant, false, 0);
        Bits::<32>::from_u64(raw)
    }

    /// Fused E4M3 dot, generic lane count: exact sum of
    /// `K` products plus the FP32 accumulator, rounded once
    /// to FP32 (see module docs for the contract, E4M3
    /// policy, and specials). Returns `(result, flags)`.
    /// `K <= 4096` (asserted) keeps the exact product sum
    /// inside the internal alignment window.
    pub fn e4m3_dot<const K: usize>(
        a: [Bits<8>; K],
        b: [Bits<8>; K],
        acc: Bits<32>,
        rm: u32,
    ) -> (Bits<32>, u32) {
        assert!(K <= 4096, "e4m3_dot: K must be <= 4096");
        // Exact product sum P, value = P * 2^-18 (each lane
        // is scaled * 2^-9). Track zero-term signs for the
        // IEEE sum-of-zeros rule.
        let mut p = 0i128;
        let mut any_nan = false;
        let mut all_terms_neg_zero = true;
        let mut k = 0usize;
        while k < K {
            if e4m3_is_nan(a[k]) || e4m3_is_nan(b[k]) {
                any_nan = true;
            }
            let (sa, va) = e4m3_scaled(a[k].to_u64());
            let (sb, vb) = e4m3_scaled(b[k].to_u64());
            let prod = (va as i128).wrapping_mul(vb as i128);
            if prod == 0 {
                if !(sa ^ sb) {
                    all_terms_neg_zero = false;
                }
            } else {
                all_terms_neg_zero = false;
            }
            if sa ^ sb {
                p = p.wrapping_sub(prod);
            } else {
                p = p.wrapping_add(prod);
            }
            k = k.wrapping_add(1);
        }
        // Accumulator specials (FP32, IEEE).
        let (acc_sign, acc_expf, acc_frac, acc_class) =
            crate::fp_foundation::pure::unpack::<8, 23>(acc.to_u64());
        if acc_class == 4 || acc_class == 5 {
            // qNaN: no NV unless signaling; E4M3 NaN lanes
            // are quiet and add no NV.
            let flags = if acc_class == 5 { 16 } else { 0 };
            return (Bits::<32>::from_u64(0x7fc00000), flags);
        }
        if any_nan {
            return (Bits::<32>::from_u64(0x7fc00000), 0);
        }
        if acc_class == 3 {
            // Infinite accumulator, finite products.
            return (acc, 0);
        }
        if acc_class == 0 {
            if !acc_sign {
                all_terms_neg_zero = false;
            }
        } else {
            all_terms_neg_zero = false;
        }
        // Zero-sign rule (module docs): -0 iff all terms are
        // -0, or RDN with cancellation / mixed-sign zeros.
        let zero_sign = if all_terms_neg_zero {
            true
        } else if rm == 2 {
            zero_sign_rdn(a, b, acc_sign, acc_class)
        } else {
            false
        };
        // Product sum as normalized (sign, exp, mant).
        let (p_sign, p_exp, p_mant) = if p == 0 {
            (false, 0i32, 0u128)
        } else {
            let mag = if p < 0 {
                p.wrapping_neg() as u128
            } else {
                p as u128
            };
            let bl = crate::fp_foundation::pure::bitlen(mag);
            (
                p < 0,
                bl.wrapping_sub(1).wrapping_sub(18),
                mag.wrapping_shl((128i32.wrapping_sub(bl)) as u32),
            )
        };
        // Accumulator as normalized (sign, exp, mant).
        let (a_exp, a_mant) = if acc_class == 0 {
            (0i32, 0u128)
        } else {
            let (e, m, _sig, _t) =
                crate::fp_foundation::pure::finite_parts::<8, 23>(acc_expf, acc_frac);
            (e, m)
        };
        // One exact addition of the two exact terms; the
        // single sticky bit is exact for rounding here
        // (product sum <= 49 significant bits at K = 4096,
        // accumulator 24 bits, window 128 — the fp_addmul
        // exactness argument).
        let (sign, exp, mant, sticky) = crate::fp_addmul::pure::add_signed(
            p_sign, p_exp, p_mant, acc_sign, a_exp, a_mant, zero_sign,
        );
        let (raw, flags) =
            crate::fp_foundation::pure::round_pack::<8, 23>(sign, exp, mant, sticky, rm);
        (Bits::<32>::from_u64(raw), flags)
    }

    /// RDN zero sign: -0 unless every term is +0. Only
    /// consulted when the exact total may be zero; the
    /// returned sign is used solely for an exact-zero
    /// result (cancellation or all-zero terms).
    fn zero_sign_rdn<const K: usize>(
        a: [Bits<8>; K],
        b: [Bits<8>; K],
        acc_sign: bool,
        acc_class: u32,
    ) -> bool {
        if acc_class != 0 {
            return true; // cancellation of nonzero terms
        }
        if acc_sign {
            return true; // -0 accumulator term
        }
        let mut k = 0usize;
        while k < K {
            let (sa, va) = e4m3_scaled(a[k].to_u64());
            let (sb, vb) = e4m3_scaled(b[k].to_u64());
            if va != 0 && vb != 0 {
                return true; // nonzero product: cancellation
            }
            if sa ^ sb {
                return true; // a -0 product term
            }
            k = k.wrapping_add(1);
        }
        false // every term is +0
    }

    /// Fused E4M3 dot4: packed lanes, lane 0 = LSB byte.
    pub fn e4m3_dot4(a: Bits<32>, b: Bits<32>, acc: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (pa, pb) = (a.to_u64(), b.to_u64());
        e4m3_dot::<4>(
            [
                Bits::<8>::from_u64(pa & 0xff),
                Bits::<8>::from_u64(pa.wrapping_shr(8) & 0xff),
                Bits::<8>::from_u64(pa.wrapping_shr(16) & 0xff),
                Bits::<8>::from_u64(pa.wrapping_shr(24) & 0xff),
            ],
            [
                Bits::<8>::from_u64(pb & 0xff),
                Bits::<8>::from_u64(pb.wrapping_shr(8) & 0xff),
                Bits::<8>::from_u64(pb.wrapping_shr(16) & 0xff),
                Bits::<8>::from_u64(pb.wrapping_shr(24) & 0xff),
            ],
            acc,
            rm,
        )
    }

    /// Fused E4M3 dot2: packed lanes, lane 0 = low byte
    /// (the sdotp two-product shape at E4M3 -> FP32).
    pub fn e4m3_dot2(a: Bits<16>, b: Bits<16>, acc: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (pa, pb) = (a.to_u64(), b.to_u64());
        e4m3_dot::<2>(
            [
                Bits::<8>::from_u64(pa & 0xff),
                Bits::<8>::from_u64(pa.wrapping_shr(8) & 0xff),
            ],
            [
                Bits::<8>::from_u64(pb & 0xff),
                Bits::<8>::from_u64(pb.wrapping_shr(8) & 0xff),
            ],
            acc,
            rm,
        )
    }
}
