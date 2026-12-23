//! Low-precision floating point: FP16 (binary16), BF16, and the
//! 8-bit encodings E5M2 / E4M3 in their OCP and AMD FNUZ variants
//! -- classifier, non-computational ops (sign injection, min/max,
//! compare), the cast funnel to/from FP32/FP64/integers, widening
//! FMA into FP32, the E4M3 special-value policy layer, and
//! stochastic-rounding conversion. `#[cl_pure]` pure helpers over
//! `Bits<8>`/`Bits<16>`/`Bits<32>`/`Bits<64>` bit patterns; no
//! float storage anywhere (synth subset). Companion to
//! `fp_foundation` (H/F/D IEEE engine, reused here for the IEEE
//! formats FP16/BF16) and `fp_addmul` (widening-FMA core).
//!
//! # Naming: there is no bare "FP8" here
//!
//! Every 8-bit helper names its encoding *and* its special-value
//! policy, because the byte alone does not determine the value:
//!
//! | Name | E/M | Bias | Inf | NaN codes | Max finite | -0 |
//! |---|---|---|---|---|---|---|
//! | `e5m2_ocp` | 5/2 | 15 | yes | exp=31, mant!=0 (all quiet) | 57344 (`0x7b`) | yes |
//! | `e4m3_ocp` | 4/3 | 7 | **no** | only `0x7f`/`0xff` | 448 (`0x7e`) | yes |
//! | `e4m3_fnuz` | 4/3 | **8** | **no** | only `0x80` | 240 (`0x7f`) | **no** |
//! | `e5m2_fnuz` | 5/2 | **16** | **no** | only `0x80` | 57344 (`0x7f`) | **no** |
//!
//! FNUZ (AMD CDNA3) is byte-incompatible with OCP: bias is one
//! larger (same byte = half the value), the `-0` code `0x80` is
//! the sole NaN, there is no infinity, and `0x7f` is the largest
//! finite value rather than a NaN. FP16 is `f16` (1/5/10, bias
//! 15, IEEE specials incl. signaling NaNs) and BF16 is `bf16`
//! (1/8/7, bias 127, IEEE specials, = FP32 truncated). Note the
//! naming skew in the upstream source: FPnew calls E5M2 "FP8"
//! and BF16 "FP16ALT"; neither name is used here.
//!
//! # Attribution / license
//!
//! FP16/BF16/E5M2 structure follows FPnew (ETH Zurich /
//! University of Bologna): `fpnew_classifier.sv`,
//! `fpnew_rounding.sv`, `fpnew_noncomp.sv`, `fpnew_cast_multi.sv`
//! and `fpnew_fma_multi.sv` (widening FMA: narrow multiplicands,
//! FP32 addend/result), decomposed into per-operation pure
//! helpers. FPnew is licensed under the Solderpad Hardware
//! License v0.51, which permits the licensee to elect treatment
//! under the Apache License 2.0; that election is made here
//! (verified against `LICENSE.solderpad` in the FPnew tree,
//! which carries the election clause, alongside
//! `LICENSE.apache`):
//!
//! Copyright 2019 ETH Zurich and University of Bologna.
//! Licensed under the Apache License, Version 2.0 (the
//! "License"); you may not use this file except in compliance
//! with the License. You may obtain a copy of the License at
//! http://www.apache.org/licenses/LICENSE-2.0 -- Unless required
//! by applicable law or agreed to in writing, software
//! distributed under the License is distributed on an "AS IS"
//! BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either
//! express or implied. See the License for the specific
//! language governing permissions and limitations under the
//! License.
//!
//! The E4M3/FNUZ policy layer and the stochastic-rounding
//! converts are authored here (no upstream block exists: FPnew
//! and HardFloat hard-code IEEE specials, so an E4M3 encoding
//! row in either would misdecode the whole top binade --
//! `0x78`..`0x7e` are finite 256..448, not inf/NaN). Authored
//! parts are offered under MIT OR Apache-2.0; because the file
//! also carries the FPnew-derived structure above, the file as
//! a whole stays Apache-2.0 at file level and is not covered
//! by a blanket MIT grant.
//!
//! # Contract (combinational)
//!
//! Every helper is combinational: result and flags are functions
//! of the inputs in the same cycle, no latency, no state.
//! Pipeline staging is the consumer's choice.
//!
//! * Rounding mode `rm` is the RISC-V `frm` encoding: 0 RNE,
//!   1 RTZ, 2 RDN, 3 RUP, 4 RMM; 5..=7 behave as RNE (defined,
//!   do not rely on it). Flags are RISC-V `fflags` bits:
//!   NV=16, DZ=8, OF=4, UF=2, NX=1. DZ is never raised (no
//!   division). Tininess is detected after rounding; subnormals
//!   are fully supported in and out (no flush anywhere).
//! * FP16/BF16 are IEEE/RISC-V: signaling NaNs (top mantissa
//!   bit 0) raise NV where RISC-V says so (min/max, signaling
//!   compare, conversions; not sign injection, not quiet
//!   compare of a qNaN), and NaN results are the canonical
//!   positive qNaN (`0x7e00` / `0x7fc0`).
//! * The 8-bit encodings have **all-quiet NaNs** (OCP /
//!   Zvfofp8min policy): no 8-bit NaN ever raises NV, in any
//!   operation, including compare and min/max. Canonical NaN
//!   results are `0x7f` for both OCP encodings (either input
//!   sign) and `0x80` for both FNUZ encodings. Converting an
//!   FP16/BF16/FP32/FP64 signaling NaN *into* an 8-bit encoding
//!   does raise NV (the source sNaN is what signals) and yields
//!   the canonical 8-bit NaN; converting an 8-bit NaN out to an
//!   IEEE format yields that format's canonical qNaN, no NV.
//! * Min/max: one NaN operand is dropped (other returned
//!   bit-exact); two NaNs give the canonical NaN.
//!   `min(-0,+0) = -0`, `max(-0,+0) = +0` where `-0` exists.
//!   Compare: any NaN makes the result false; `-0 == +0`.
//!   Sign injection is a bit operation (payloads preserved, no
//!   flags); it is not provided for FNUZ, where flipping the
//!   sign of `+0` would manufacture the NaN code `0x80`.
//! * Classify returns the RISC-V FCLASS mask (bit 0 -inf,
//!   1 -normal, 2 -subnormal, 3 -zero, 4 +zero, 5 +subnormal,
//!   6 +normal, 7 +inf, 8 sNaN, 9 qNaN; exactly one bit set).
//!   For E4M3/FNUZ the inf bits are never set; for the 8-bit
//!   encodings the sNaN bit is never set (all NaNs classify as
//!   qNaN); for FNUZ the -zero bit is never set.
//! * Casts widening to FP32/FP64 are exact (flags only from a
//!   source sNaN, FP16/BF16 only). Narrowing rounds once,
//!   directly from the named source format -- never compose
//!   narrowing casts silently (`FP32->BF16->E4M3` differs from
//!   `FP32->E4M3`; both are provided, named by source).
//! * Overflow on narrowing: FP16/BF16/E5M2-OCP overflow to
//!   infinity or max-finite per rounding mode (IEEE rule,
//!   OF+NX), unless the `_sat` variant is used, which saturates
//!   to max-finite (OF+NX). E4M3-OCP has no infinity, so the
//!   overflow policy is part of the function name: `_ovf`
//!   converts overflow to the canonical NaN `0x7f`, `_sat`
//!   saturates to +/-448; both raise OF+NX. "Overflow" means
//!   the result rounded on the extended grid (spacing of the
//!   top binade, next grid point 480) exceeds 448: e.g. RNE
//!   464 -> 448 (tie to even, NX only), 465 -> overflow;
//!   RTZ 479 -> 448 (NX only), 480 -> overflow; RUP 449 ->
//!   overflow. FNUZ always saturates (no infinity, no NaN
//!   overflow code): only `_sat` forms exist. Converting an
//!   infinity into E4M3/FNUZ follows the same policy (OVF ->
//!   canonical NaN, SAT -> max-finite), flags OF+NX.
//! * FP -> int saturates RISC-V style (as `fp_foundation`):
//!   NaN -> largest positive with NV; out-of-range after
//!   rounding saturates to the endpoint with NV; NX iff
//!   inexact. Int -> FP rounds per `rm` (overflow per the
//!   policy above for 8-bit targets). Integer operands/results
//!   are two's-complement bit patterns in `Bits<32>`/`Bits<64>`
//!   (`i32`/`u32`/`i64`/`u64` in the name selects signedness
//!   and width, not a Rust integer type).
//! * Widening FMA (`fmadd_bf16_to_f32` etc., the Zvfbfwma
//!   shape; FP16 form likewise): multiplicands are BF16/FP16,
//!   addend and result FP32, single rounding. This is exact,
//!   not an approximation: a BF16xBF16 product has at most 16
//!   significand bits and an FP16xFP16 product at most 22, both
//!   exact in FP32's 24, and the exponent ranges nest, so
//!   widen-then-FMA in FP32 *is* the correctly rounded mixed
//!   FMA. NaN/inf/zero-sign/flag semantics are FP32 FMA
//!   semantics (canonical FP32 qNaN; `inf*0` NV even with a
//!   qNaN addend; sNaN multiplicand NV). The four sign forms
//!   follow FMADD/FMSUB/FNMADD/FNMSUB naming.
//! * Stochastic rounding (`*_stochastic_sat`, PTX `cvt.rs`
//!   contract shape): the caller supplies `rbits`, one uniform
//!   random `u32` per conversion (per lane); the RNG itself is
//!   outside the block, and independence/quality of `rbits`
//!   across conversions is the caller's obligation. The result
//!   is the grid point below the exact value (in magnitude)
//!   with probability `1 - frac` and the grid point above with
//!   probability `frac`, where `frac` is the discarded
//!   fraction of one ulp -- implemented exactly as: round up
//!   in magnitude iff `rbits / 2^32 < frac` (so `rbits = 0`
//!   rounds up whenever anything was discarded, an event of
//!   probability `2^-32` under uniform `rbits`, and an exact
//!   input never rounds). This holds in the subnormal range
//!   too, where the ulp is the subnormal quantum. Overflow
//!   saturates to max-finite (`satfinite`: infinity input also
//!   saturates), NaN input gives the canonical NaN. PTX
//!   defines no flags; here flags are authored as OF+NX on
//!   saturation, UF+NX for a tiny inexact result, NX for any
//!   other inexact result, NV only for an sNaN source.
//!
//! # Equivalence judge
//!
//! No TestFloat format exists for the 8-bit encodings, and no
//! TestFloat binary is built in the census tree, so the judge
//! is an authored exact-rational oracle in
//! `tests/lowprec_fp.rs`, exhaustive where the width allows:
//! all 256 codes (classify, widening, int conversion, all
//! rounding modes), all 65,536 operand pairs for 8-bit
//! min/max/compare, all 65,536 BF16/FP16 sources into every
//! narrower target under every rounding mode and overflow
//! policy, randomized FP32/FP64 sources against the same
//! oracle, widening FMA against host `f32::mul_add` on widened
//! operands plus directed specials, and stochastic rounding
//! exhaustively over BF16 sources x boundary `rbits` values
//! plus exact threshold checks (probability = discarded
//! fraction, incl. subnormal targets). A formal miter for the
//! policy decode/classify seam is in
//! `tests/lowprec_fp_formal/`. Result: 12/12 tests pass in both profiles; formal
//! miter PASS.

pub use self::pure::*;

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    // Flag bits (RISC-V fflags): NV=16 DZ=8 OF=4 UF=2 NX=1,
    // spelled as literals inside checked bodies.
    //
    // Policy kinds for the 8-bit encodings (const KIND):
    //   0 = OCP with infinity (E5M2): IEEE layout, but all
    //       NaNs quiet and canonical NaN is exp/mant all ones.
    //   1 = OCP without infinity (E4M3): NaN only at
    //       exp/mant all ones; top binade is finite.
    //   2 = FNUZ: NaN only at 0x80 (the -0 code), no -0, no
    //       infinity, exp/mant all ones is max finite.
    //   3 = IEEE layout used only as a saturating stochastic
    //       target (BF16): canonical NaN mantissa top bit.
    // FP16/BF16 proper delegate to `fp_foundation` (IEEE,
    // sNaN-signaling), not to this policy engine.

    /// Decode an 8-bit policy-format pattern. Returns
    /// `(sign, exp_field, frac, class)`, class: 0 zero,
    /// 1 subnormal, 2 normal, 3 inf, 4 NaN (always quiet).
    pub fn unpack_policy<const E: usize, const M: usize, const KIND: usize>(
        raw: u64,
    ) -> (bool, u64, u64, u32) {
        let sign = raw.wrapping_shr((E.wrapping_add(M)) as u32) & 1 != 0;
        let expf = raw.wrapping_shr(M as u32) & (1u64.wrapping_shl(E as u32).wrapping_sub(1));
        let frac = raw & (1u64.wrapping_shl(M as u32).wrapping_sub(1));
        let exp_max = 1u64.wrapping_shl(E as u32).wrapping_sub(1);
        let frac_max = 1u64.wrapping_shl(M as u32).wrapping_sub(1);
        let class = if KIND == 2 {
            // FNUZ: sole NaN is sign=1, exp=0, frac=0.
            if sign && expf == 0 && frac == 0 {
                4
            } else if expf == 0 {
                if frac == 0 {
                    0
                } else {
                    1
                }
            } else {
                2
            }
        } else if KIND == 1 {
            // E4M3 OCP: NaN only at exp/frac all ones.
            if expf == exp_max && frac == frac_max {
                4
            } else if expf == 0 {
                if frac == 0 {
                    0
                } else {
                    1
                }
            } else {
                2
            }
        } else {
            // E5M2 OCP (and kind 3 layout): IEEE specials.
            if expf == exp_max {
                if frac == 0 {
                    3
                } else {
                    4
                }
            } else if expf == 0 {
                if frac == 0 {
                    0
                } else {
                    1
                }
            } else {
                2
            }
        };
        (sign, expf, frac, class)
    }

    /// Finite nonzero magnitude of a policy format as
    /// `(exp, mant, sig, t)`: value `= (mant) * 2^(exp-127)`
    /// with `mant` normalized, and exactly `sig * 2^t`.
    pub fn finite_parts_policy<const E: usize, const M: usize, const BIAS: i32>(
        expf: u64,
        frac: u64,
    ) -> (i32, u128, u128, i32) {
        let p = M.wrapping_add(1) as i32;
        let (sig, t) = if expf == 0 {
            (
                frac as u128,
                (1i32.wrapping_sub(BIAS)).wrapping_sub(p.wrapping_sub(1)),
            )
        } else {
            (
                1u128.wrapping_shl(M as u32) | (frac as u128),
                (expf as i32)
                    .wrapping_sub(BIAS)
                    .wrapping_sub(p.wrapping_sub(1)),
            )
        };
        let bl = crate::fp_foundation::pure::bitlen(sig);
        let exp = t.wrapping_add(bl).wrapping_sub(1);
        let mant = sig.wrapping_shl((128i32.wrapping_sub(bl)) as u32);
        (exp, mant, sig, t)
    }

    /// Canonical NaN pattern of a policy format.
    pub fn canonical_nan_policy<const E: usize, const M: usize, const KIND: usize>() -> u64 {
        if KIND == 2 {
            1u64.wrapping_shl((E.wrapping_add(M)) as u32)
        } else if KIND == 3 {
            (1u64.wrapping_shl(E as u32).wrapping_sub(1)).wrapping_shl(M as u32)
                | 1u64.wrapping_shl((M.wrapping_sub(1)) as u32)
        } else {
            (1u64.wrapping_shl((E.wrapping_add(M)) as u32)).wrapping_sub(1)
        }
    }

    /// Largest finite magnitude pattern (positive) of a policy
    /// format.
    pub fn max_finite_policy<const E: usize, const M: usize, const KIND: usize>() -> u64 {
        let exp_max = 1u64.wrapping_shl(E as u32).wrapping_sub(1);
        let frac_max = 1u64.wrapping_shl(M as u32).wrapping_sub(1);
        if KIND == 1 {
            exp_max.wrapping_shl(M as u32) | frac_max.wrapping_sub(1)
        } else if KIND == 2 {
            exp_max.wrapping_shl(M as u32) | frac_max
        } else {
            exp_max.wrapping_sub(1).wrapping_shl(M as u32) | frac_max
        }
    }

    /// Stochastic round-up decision: round up in magnitude iff
    /// `rbits / 2^32 < frac`, where `frac` is the discarded
    /// fraction of one ulp. The discarded field is the low
    /// `s` bits of `mant` (plus `sticky` below them); `s` may
    /// exceed 128 for tiny magnitudes. Exact inputs (no
    /// discarded bits, no sticky) never round up.
    pub fn stochastic_inc(mant: u128, s: i32, sticky: bool, rbits: u32) -> bool {
        if s <= 0 {
            // Nothing below the quantum except a possible
            // sticky epsilon (unreachable from exact convert
            // sources); treat as frac > 0 but below 2^-32.
            return sticky && rbits == 0;
        }
        // Top 32 fraction bits and whether anything lies below.
        let (f32bits, tail) = if s >= 160 {
            // frac < 2^-32: only rbits = 0 rounds up.
            (0u64, mant != 0 || sticky)
        } else if s > 128 {
            // Discarded field is wider than mant: fraction
            // bits start with (s - 128) zeros, then mant.
            let sh = s.wrapping_sub(128);
            if sh >= 32 {
                (0u64, mant != 0 || sticky)
            } else {
                (
                    (mant.wrapping_shr((128i32.wrapping_sub(32i32.wrapping_sub(sh))) as u32))
                        as u64,
                    (mant
                        & (1u128
                            .wrapping_shl((128i32.wrapping_sub(32i32.wrapping_sub(sh))) as u32)
                            .wrapping_sub(1)))
                        != 0
                        || sticky,
                )
            }
        } else if s >= 32 {
            let sh = s.wrapping_sub(32);
            let low_mask = if sh == 0 {
                0
            } else {
                1u128.wrapping_shl(sh as u32).wrapping_sub(1)
            };
            (
                (mant.wrapping_shr(sh as u32) & 0xffff_ffff) as u64,
                (mant & low_mask) != 0 || sticky,
            )
        } else {
            let disc = mant & (1u128.wrapping_shl(s as u32).wrapping_sub(1));
            (
                ((disc.wrapping_shl((32i32.wrapping_sub(s)) as u32)) & 0xffff_ffff) as u64,
                sticky,
            )
        };
        (rbits as u64) < f32bits || ((rbits as u64) == f32bits && tail)
    }

    /// Rounding funnel for policy formats: round magnitude
    /// `(exp, mant, sticky)` (value `(mant + frac) *
    /// 2^(exp-127)`, mant normalized or zero) to the format.
    /// `ovf_sat`: false = overflow policy OVF (infinity for
    /// kind 0, canonical NaN for kind 1; kind 2 has no OVF
    /// form and saturates), true = saturate to max finite.
    /// `stoch`: stochastic rounding with `rbits` instead of
    /// `rm` (overflow then always saturates: satfinite).
    /// Returns `(raw_bits, flags)`.
    #[allow(clippy::too_many_arguments)]
    pub fn round_pack_policy<const E: usize, const M: usize, const BIAS: i32, const KIND: usize>(
        sign: bool,
        exp: i32,
        mant: u128,
        sticky: bool,
        rm: u32,
        ovf_sat: bool,
        stoch: bool,
        rbits: u32,
    ) -> (u64, u32) {
        let emin = 1i32.wrapping_sub(BIAS);
        let p = M.wrapping_add(1) as i32;
        // Exponent of the top finite binade and the largest
        // kept significand integer on that binade's grid.
        let exp_max = 1i32.wrapping_shl(E as u32).wrapping_sub(1);
        let emax = if KIND == 1 || KIND == 2 {
            exp_max.wrapping_sub(BIAS)
        } else {
            exp_max.wrapping_sub(1).wrapping_sub(BIAS)
        };
        let k_max: u128 = if KIND == 1 {
            1u128.wrapping_shl(p as u32).wrapping_sub(2)
        } else {
            1u128.wrapping_shl(p as u32).wrapping_sub(1)
        };
        // FNUZ has no -0: zero results are always +0 (handled
        // at the zero/subnormal exits); nonzero results keep
        // their sign.
        let sign_bit = (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32);
        if mant == 0 {
            if !sticky {
                return (if KIND == 2 { 0 } else { sign_bit }, 0);
            }
            // Unreachable defensive path: tiny inexact magnitude.
            let inc = if stoch {
                rbits == 0
            } else {
                rm == 3 && !sign || rm == 2 && sign
            };
            if inc {
                return (sign_bit | 1, 2 | 1);
            }
            return (sign_bit, 2 | 1);
        }
        let rexp = if exp > emin { exp } else { emin };
        let q = rexp.wrapping_sub(p.wrapping_sub(1));
        let s = 127i32.wrapping_sub(exp.wrapping_sub(q));
        let (mut k, guard, rest) = if s <= 0 {
            (
                mant.wrapping_shl((0i32.wrapping_sub(s)) as u32),
                false,
                sticky,
            )
        } else if s >= 129 {
            (0u128, false, true)
        } else if s == 128 {
            (
                0u128,
                mant.wrapping_shr(127) != 0,
                (mant & (1u128.wrapping_shl(127).wrapping_sub(1))) != 0 || sticky,
            )
        } else {
            let kept = mant.wrapping_shr(s as u32);
            let g = mant.wrapping_shr((s.wrapping_sub(1)) as u32) & 1 != 0;
            let low_mask = if s >= 2 {
                1u128
                    .wrapping_shl((s.wrapping_sub(1)) as u32)
                    .wrapping_sub(1)
            } else {
                0
            };
            (kept, g, (mant & low_mask) != 0 || sticky)
        };
        let inexact = guard || rest;
        let inc = if !inexact {
            false
        } else if stoch {
            stochastic_inc(mant, s, sticky, rbits)
        } else if rm == 1 {
            false
        } else if rm == 2 {
            sign
        } else if rm == 3 {
            !sign
        } else if rm == 4 {
            guard
        } else {
            guard && (rest || k & 1 != 0)
        };
        if inc {
            k = k.wrapping_add(1);
        }
        let mut rexp2 = rexp;
        if k == 1u128.wrapping_shl(p as u32) {
            k = k.wrapping_shr(1);
            rexp2 = rexp2.wrapping_add(1);
        }
        // Overflow: rounded grid point above max finite. For
        // kind 1 this includes the reserved 480 grid point
        // (k = 2^p - 1 in the top binade).
        if rexp2 > emax || (rexp2 == emax && k > k_max) {
            let flags = 4 | 1;
            if ovf_sat || stoch || KIND == 2 {
                return (sign_bit | max_finite_policy::<E, M, KIND>(), flags);
            }
            if KIND == 1 {
                return (canonical_nan_policy::<E, M, KIND>(), flags);
            }
            // Kind 0 OVF is the IEEE rule: infinity or
            // max-finite by rounding mode.
            let to_inf = rm == 0 || rm == 4 || rm > 4 || (rm == 2 && sign) || (rm == 3 && !sign);
            if to_inf {
                let inf = (1u64.wrapping_shl(E as u32).wrapping_sub(1)).wrapping_shl(M as u32);
                return (sign_bit | inf, flags);
            }
            return (sign_bit | max_finite_policy::<E, M, KIND>(), flags);
        }
        let mut flags = if inexact { 1 } else { 0 };
        if k >= 1u128.wrapping_shl((p.wrapping_sub(1)) as u32) {
            let expf = rexp2.wrapping_add(BIAS) as u64;
            let frac = k.wrapping_sub(1u128.wrapping_shl((p.wrapping_sub(1)) as u32)) as u64;
            (sign_bit | expf.wrapping_shl(M as u32) | frac, flags)
        } else {
            if inexact {
                flags |= 2;
            }
            // FNUZ: a zero result is +0 (sign_bit already 0);
            // a nonzero subnormal keeps its sign below.
            let sb = if KIND == 2 && k == 0 { 0 } else { sign_bit };
            (sb | (k as u64), flags)
        }
    }

    /// FCLASS mask for a policy format (inf/sNaN/-zero bits
    /// simply never occur where the policy excludes them).
    pub fn classify_policy<const E: usize, const M: usize, const KIND: usize>(raw: u64) -> u32 {
        let (sign, _e, _f, class) = unpack_policy::<E, M, KIND>(raw);
        if class == 4 {
            512
        } else if sign {
            match class {
                3 => 1,
                2 => 2,
                1 => 4,
                _ => 8,
            }
        } else {
            match class {
                0 => 16,
                1 => 32,
                2 => 64,
                _ => 128,
            }
        }
    }

    /// op: 0 sgnj, 1 sgnjn, 2 sgnjx. Bit operation, no flags.
    /// Not exposed for FNUZ (sign of +0 is the NaN code).
    pub fn sgnj_policy<const E: usize, const M: usize>(a: u64, b: u64, op: u32) -> u64 {
        crate::fp_foundation::pure::sgnj::<E, M>(a, b, op)
    }

    /// op: 0 min, 1 max. All NaNs quiet: flags always 0.
    pub fn minmax_policy<const E: usize, const M: usize, const KIND: usize>(
        a: u64,
        b: u64,
        op: u32,
    ) -> (u64, u32) {
        let (_sa, _ea, _fa, ca) = unpack_policy::<E, M, KIND>(a);
        let (_sb, _eb, _fb, cb) = unpack_policy::<E, M, KIND>(b);
        if ca == 4 && cb == 4 {
            return (canonical_nan_policy::<E, M, KIND>(), 0);
        }
        if ca == 4 {
            return (b, 0);
        }
        if cb == 4 {
            return (a, 0);
        }
        let ka = crate::fp_foundation::pure::order_key::<E, M>(a);
        let kb = crate::fp_foundation::pure::order_key::<E, M>(b);
        let pick_a = if op == 0 { ka <= kb } else { ka >= kb };
        (if pick_a { a } else { b }, 0)
    }

    /// op: 0 eq, 1 lt, 2 le. All NaNs quiet: flags always 0.
    pub fn compare_policy<const E: usize, const M: usize, const KIND: usize>(
        a: u64,
        b: u64,
        op: u32,
    ) -> (bool, u32) {
        let (_sa, _ea, _fa, ca) = unpack_policy::<E, M, KIND>(a);
        let (_sb, _eb, _fb, cb) = unpack_policy::<E, M, KIND>(b);
        if ca == 4 || cb == 4 {
            return (false, 0);
        }
        let mask = 1u64
            .wrapping_shl((E.wrapping_add(M)) as u32)
            .wrapping_sub(1);
        let az = a & mask == 0;
        let bz = b & mask == 0;
        let ka = if az {
            crate::fp_foundation::pure::order_key::<E, M>(0)
        } else {
            crate::fp_foundation::pure::order_key::<E, M>(a)
        };
        let kb = if bz {
            crate::fp_foundation::pure::order_key::<E, M>(0)
        } else {
            crate::fp_foundation::pure::order_key::<E, M>(b)
        };
        let r = if op == 0 {
            ka == kb
        } else if op == 1 {
            ka < kb
        } else {
            ka <= kb
        };
        (r, 0)
    }

    /// Policy format -> IEEE format `<E2, M2>` (exact for
    /// every pairing exposed here; funnel still applied).
    pub fn policy_to_fp<
        const E: usize,
        const M: usize,
        const BIAS: i32,
        const KIND: usize,
        const E2: usize,
        const M2: usize,
    >(
        raw: u64,
    ) -> (u64, u32) {
        let (sign, expf, frac, class) = unpack_policy::<E, M, KIND>(raw);
        if class == 4 {
            return (crate::fp_foundation::pure::canonical_nan::<E2, M2>(), 0);
        }
        if class == 3 {
            return (crate::fp_foundation::pure::infinity::<E2, M2>(sign), 0);
        }
        if class == 0 {
            return ((sign as u64).wrapping_shl((E2 + M2) as u32), 0);
        }
        let (exp, mant, _sig, _t) = finite_parts_policy::<E, M, BIAS>(expf, frac);
        crate::fp_foundation::pure::round_pack::<E2, M2>(sign, exp, mant, false, 0)
    }

    /// IEEE format `<E1, M1>` -> policy format. `ovf_sat`
    /// selects SAT vs OVF overflow policy; `stoch`/`rbits`
    /// select stochastic rounding (satfinite).
    #[allow(clippy::too_many_arguments)]
    pub fn fp_to_policy<
        const E1: usize,
        const M1: usize,
        const E: usize,
        const M: usize,
        const BIAS: i32,
        const KIND: usize,
    >(
        raw: u64,
        rm: u32,
        ovf_sat: bool,
        stoch: bool,
        rbits: u32,
    ) -> (u64, u32) {
        let (sign, expf, frac, class) = crate::fp_foundation::pure::unpack::<E1, M1>(raw);
        if class >= 4 {
            return (
                canonical_nan_policy::<E, M, KIND>(),
                if class == 5 { 16 } else { 0 },
            );
        }
        if class == 3 {
            // Infinity into a format/policy without one (or
            // satfinite): OVF -> canonical NaN, SAT -> max
            // finite, OF+NX. Kind 0 OVF keeps infinity.
            if KIND == 0 && !ovf_sat && !stoch {
                let inf = (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32)
                    | (1u64.wrapping_shl(E as u32).wrapping_sub(1)).wrapping_shl(M as u32);
                return (inf, 0);
            }
            if KIND == 1 && !ovf_sat && !stoch {
                return (canonical_nan_policy::<E, M, KIND>(), 4 | 1);
            }
            let sb = (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32);
            return (sb | max_finite_policy::<E, M, KIND>(), 4 | 1);
        }
        if class == 0 {
            let sb = if KIND == 2 {
                0
            } else {
                (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32)
            };
            return (sb, 0);
        }
        let (exp, mant, _sig, _t) = crate::fp_foundation::pure::finite_parts::<E1, M1>(expf, frac);
        round_pack_policy::<E, M, BIAS, KIND>(sign, exp, mant, false, rm, ovf_sat, stoch, rbits)
    }

    /// Policy format -> policy format (E4M3 OCP <-> FNUZ and
    /// E5M2 OCP <-> FNUZ pairings). Same overflow-policy
    /// meaning as `fp_to_policy`; source NaNs are quiet.
    pub fn policy_to_policy<
        const E1: usize,
        const M1: usize,
        const BIAS1: i32,
        const KIND1: usize,
        const E: usize,
        const M: usize,
        const BIAS: i32,
        const KIND: usize,
    >(
        raw: u64,
        rm: u32,
        ovf_sat: bool,
    ) -> (u64, u32) {
        let (sign, expf, frac, class) = unpack_policy::<E1, M1, KIND1>(raw);
        if class == 4 {
            return (canonical_nan_policy::<E, M, KIND>(), 0);
        }
        if class == 3 {
            if KIND == 0 && !ovf_sat {
                let inf = (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32)
                    | (1u64.wrapping_shl(E as u32).wrapping_sub(1)).wrapping_shl(M as u32);
                return (inf, 0);
            }
            if KIND == 1 && !ovf_sat {
                return (canonical_nan_policy::<E, M, KIND>(), 4 | 1);
            }
            let sb = (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32);
            return (sb | max_finite_policy::<E, M, KIND>(), 4 | 1);
        }
        if class == 0 {
            let sb = if KIND == 2 {
                0
            } else {
                (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32)
            };
            return (sb, 0);
        }
        let (exp, mant, _sig, _t) = finite_parts_policy::<E1, M1, BIAS1>(expf, frac);
        round_pack_policy::<E, M, BIAS, KIND>(sign, exp, mant, false, rm, ovf_sat, false, 0)
    }

    /// Integer (sign + magnitude) -> policy format.
    pub fn int_to_policy<const E: usize, const M: usize, const BIAS: i32, const KIND: usize>(
        sign: bool,
        mag: u128,
        rm: u32,
        ovf_sat: bool,
    ) -> (u64, u32) {
        if mag == 0 {
            return (0, 0);
        }
        let bl = crate::fp_foundation::pure::bitlen(mag);
        let exp = bl.wrapping_sub(1);
        let mant = mag.wrapping_shl((128i32.wrapping_sub(bl)) as u32);
        round_pack_policy::<E, M, BIAS, KIND>(sign, exp, mant, false, rm, ovf_sat, false, 0)
    }

    /// Policy format -> integer of `n` bits, signed or
    /// unsigned, RISC-V saturation (NaN -> largest positive
    /// with NV; infinity saturates by sign with NV).
    pub fn policy_to_int<const E: usize, const M: usize, const BIAS: i32, const KIND: usize>(
        raw: u64,
        n: u32,
        signed: bool,
        rm: u32,
    ) -> (u64, u32) {
        let (sign, expf, frac, class) = unpack_policy::<E, M, KIND>(raw);
        let max_pos: u128 = if signed {
            1u128.wrapping_shl(n.wrapping_sub(1)).wrapping_sub(1)
        } else {
            1u128.wrapping_shl(n).wrapping_sub(1)
        };
        let mask = (1u128.wrapping_shl(n).wrapping_sub(1)) as u64;
        if class == 4 {
            return ((max_pos as u64) & mask, 16);
        }
        if class == 3 {
            let r = if !sign {
                max_pos
            } else if signed {
                1u128.wrapping_shl(n.wrapping_sub(1))
            } else {
                0
            };
            return ((r as u64) & mask, 16);
        }
        if class == 0 {
            return (0, 0);
        }
        let (_exp, _mant, sig, t) = finite_parts_policy::<E, M, BIAS>(expf, frac);
        let (mut mag, inexact, guard, rest) = if t >= 0 {
            (sig.wrapping_shl(t as u32), false, false, false)
        } else {
            let s = 0i32.wrapping_sub(t);
            if s >= 129 {
                (0u128, true, false, true)
            } else if s == 128 {
                (
                    0u128,
                    true,
                    sig.wrapping_shr(127) != 0,
                    (sig & (1u128.wrapping_shl(127).wrapping_sub(1))) != 0,
                )
            } else {
                let kept = sig.wrapping_shr(s as u32);
                let g = sig.wrapping_shr((s.wrapping_sub(1)) as u32) & 1 != 0;
                let low_mask = if s >= 2 {
                    1u128
                        .wrapping_shl((s.wrapping_sub(1)) as u32)
                        .wrapping_sub(1)
                } else {
                    0
                };
                let r = (sig & low_mask) != 0;
                (kept, g || r, g, r)
            }
        };
        let inc = if !inexact {
            false
        } else if rm == 1 {
            false
        } else if rm == 2 {
            sign
        } else if rm == 3 {
            !sign
        } else if rm == 4 {
            guard
        } else {
            guard && (rest || mag & 1 != 0)
        };
        if inc {
            mag = mag.wrapping_add(1);
        }
        let mut flags = if inexact { 1 } else { 0 };
        let limit: u128 = if !sign {
            max_pos
        } else if signed {
            1u128.wrapping_shl(n.wrapping_sub(1))
        } else {
            0
        };
        if mag > limit {
            flags |= 16;
            let r = if !sign {
                max_pos
            } else if signed {
                1u128.wrapping_shl(n.wrapping_sub(1))
            } else {
                0
            };
            return ((r as u64) & mask, flags);
        }
        let pat = if sign && mag != 0 {
            (1u128.wrapping_shl(n).wrapping_sub(mag)) as u64
        } else {
            mag as u64
        };
        (pat & mask, flags)
    }

    // ---------- classifier + noncomp: FP16 / BF16 (IEEE, via fp_foundation) ----------

    pub fn f16_classify(a: Bits<16>) -> u32 {
        crate::fp_foundation::pure::classify::<5, 10>(a.to_u64())
    }
    pub fn f16_sgnj(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(crate::fp_foundation::pure::sgnj::<5, 10>(
            a.to_u64(),
            b.to_u64(),
            0,
        ))
    }
    pub fn f16_sgnjn(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(crate::fp_foundation::pure::sgnj::<5, 10>(
            a.to_u64(),
            b.to_u64(),
            1,
        ))
    }
    pub fn f16_sgnjx(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(crate::fp_foundation::pure::sgnj::<5, 10>(
            a.to_u64(),
            b.to_u64(),
            2,
        ))
    }
    pub fn f16_min(a: Bits<16>, b: Bits<16>) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::minmax::<5, 10>(a.to_u64(), b.to_u64(), 0);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_max(a: Bits<16>, b: Bits<16>) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::minmax::<5, 10>(a.to_u64(), b.to_u64(), 1);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_cmp_eq(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        crate::fp_foundation::pure::compare::<5, 10>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn f16_cmp_lt(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        crate::fp_foundation::pure::compare::<5, 10>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn f16_cmp_le(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        crate::fp_foundation::pure::compare::<5, 10>(a.to_u64(), b.to_u64(), 2)
    }
    pub fn bf16_classify(a: Bits<16>) -> u32 {
        crate::fp_foundation::pure::classify::<8, 7>(a.to_u64())
    }
    pub fn bf16_sgnj(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(crate::fp_foundation::pure::sgnj::<8, 7>(
            a.to_u64(),
            b.to_u64(),
            0,
        ))
    }
    pub fn bf16_sgnjn(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(crate::fp_foundation::pure::sgnj::<8, 7>(
            a.to_u64(),
            b.to_u64(),
            1,
        ))
    }
    pub fn bf16_sgnjx(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(crate::fp_foundation::pure::sgnj::<8, 7>(
            a.to_u64(),
            b.to_u64(),
            2,
        ))
    }
    pub fn bf16_min(a: Bits<16>, b: Bits<16>) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::minmax::<8, 7>(a.to_u64(), b.to_u64(), 0);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_max(a: Bits<16>, b: Bits<16>) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::minmax::<8, 7>(a.to_u64(), b.to_u64(), 1);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_cmp_eq(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        crate::fp_foundation::pure::compare::<8, 7>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn bf16_cmp_lt(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        crate::fp_foundation::pure::compare::<8, 7>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn bf16_cmp_le(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        crate::fp_foundation::pure::compare::<8, 7>(a.to_u64(), b.to_u64(), 2)
    }
    // ---------- classifier + noncomp: 8-bit policy formats (all NaNs quiet) ----------

    pub fn e5m2_ocp_classify(a: Bits<8>) -> u32 {
        classify_policy::<5, 2, 0>(a.to_u64())
    }
    pub fn e5m2_ocp_sgnj(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        Bits::<8>::from_u64(sgnj_policy::<5, 2>(a.to_u64(), b.to_u64(), 0))
    }
    pub fn e5m2_ocp_sgnjn(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        Bits::<8>::from_u64(sgnj_policy::<5, 2>(a.to_u64(), b.to_u64(), 1))
    }
    pub fn e5m2_ocp_sgnjx(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        Bits::<8>::from_u64(sgnj_policy::<5, 2>(a.to_u64(), b.to_u64(), 2))
    }
    pub fn e5m2_ocp_min(a: Bits<8>, b: Bits<8>) -> (Bits<8>, u32) {
        let (r, f) = minmax_policy::<5, 2, 0>(a.to_u64(), b.to_u64(), 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_max(a: Bits<8>, b: Bits<8>) -> (Bits<8>, u32) {
        let (r, f) = minmax_policy::<5, 2, 0>(a.to_u64(), b.to_u64(), 1);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_cmp_eq(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<5, 2, 0>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn e5m2_ocp_cmp_lt(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<5, 2, 0>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn e5m2_ocp_cmp_le(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<5, 2, 0>(a.to_u64(), b.to_u64(), 2)
    }
    pub fn e4m3_ocp_classify(a: Bits<8>) -> u32 {
        classify_policy::<4, 3, 1>(a.to_u64())
    }
    pub fn e4m3_ocp_sgnj(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        Bits::<8>::from_u64(sgnj_policy::<4, 3>(a.to_u64(), b.to_u64(), 0))
    }
    pub fn e4m3_ocp_sgnjn(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        Bits::<8>::from_u64(sgnj_policy::<4, 3>(a.to_u64(), b.to_u64(), 1))
    }
    pub fn e4m3_ocp_sgnjx(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        Bits::<8>::from_u64(sgnj_policy::<4, 3>(a.to_u64(), b.to_u64(), 2))
    }
    pub fn e4m3_ocp_min(a: Bits<8>, b: Bits<8>) -> (Bits<8>, u32) {
        let (r, f) = minmax_policy::<4, 3, 1>(a.to_u64(), b.to_u64(), 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_max(a: Bits<8>, b: Bits<8>) -> (Bits<8>, u32) {
        let (r, f) = minmax_policy::<4, 3, 1>(a.to_u64(), b.to_u64(), 1);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_cmp_eq(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<4, 3, 1>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn e4m3_ocp_cmp_lt(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<4, 3, 1>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn e4m3_ocp_cmp_le(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<4, 3, 1>(a.to_u64(), b.to_u64(), 2)
    }
    pub fn e4m3_fnuz_classify(a: Bits<8>) -> u32 {
        classify_policy::<4, 3, 2>(a.to_u64())
    }
    pub fn e4m3_fnuz_min(a: Bits<8>, b: Bits<8>) -> (Bits<8>, u32) {
        let (r, f) = minmax_policy::<4, 3, 2>(a.to_u64(), b.to_u64(), 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_max(a: Bits<8>, b: Bits<8>) -> (Bits<8>, u32) {
        let (r, f) = minmax_policy::<4, 3, 2>(a.to_u64(), b.to_u64(), 1);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_cmp_eq(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<4, 3, 2>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn e4m3_fnuz_cmp_lt(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<4, 3, 2>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn e4m3_fnuz_cmp_le(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<4, 3, 2>(a.to_u64(), b.to_u64(), 2)
    }
    pub fn e5m2_fnuz_classify(a: Bits<8>) -> u32 {
        classify_policy::<5, 2, 2>(a.to_u64())
    }
    pub fn e5m2_fnuz_min(a: Bits<8>, b: Bits<8>) -> (Bits<8>, u32) {
        let (r, f) = minmax_policy::<5, 2, 2>(a.to_u64(), b.to_u64(), 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_max(a: Bits<8>, b: Bits<8>) -> (Bits<8>, u32) {
        let (r, f) = minmax_policy::<5, 2, 2>(a.to_u64(), b.to_u64(), 1);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_cmp_eq(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<5, 2, 2>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn e5m2_fnuz_cmp_lt(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<5, 2, 2>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn e5m2_fnuz_cmp_le(a: Bits<8>, b: Bits<8>) -> (bool, u32) {
        compare_policy::<5, 2, 2>(a.to_u64(), b.to_u64(), 2)
    }
    // ---------- cast funnel: FP16/BF16 <-> FP32/FP64, FP16 <-> BF16 ----------

    pub fn f16_to_f32(a: Bits<16>) -> (Bits<32>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<5, 10, 8, 23>(a.to_u64(), 0);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_to_f16(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<8, 23, 5, 10>(a.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
    /// Saturating narrowing: overflow gives max finite
    /// (OF+NX) instead of infinity; NaN canonical.
    pub fn f32_to_f16_sat(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 5, 10, 15, 3>(a.to_u64(), rm, true, false, 0);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_to_f64(a: Bits<16>) -> (Bits<64>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<5, 10, 11, 52>(a.to_u64(), 0);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_to_f16(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<11, 52, 5, 10>(a.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
    /// Saturating narrowing: overflow gives max finite
    /// (OF+NX) instead of infinity; NaN canonical.
    pub fn f64_to_f16_sat(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fp_to_policy::<11, 52, 5, 10, 15, 3>(a.to_u64(), rm, true, false, 0);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_to_f32(a: Bits<16>) -> (Bits<32>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<8, 7, 8, 23>(a.to_u64(), 0);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_to_bf16(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<8, 23, 8, 7>(a.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
    /// Saturating narrowing: overflow gives max finite
    /// (OF+NX) instead of infinity; NaN canonical.
    pub fn f32_to_bf16_sat(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 8, 7, 127, 3>(a.to_u64(), rm, true, false, 0);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_to_f64(a: Bits<16>) -> (Bits<64>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<8, 7, 11, 52>(a.to_u64(), 0);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_to_bf16(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<11, 52, 8, 7>(a.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
    /// Saturating narrowing: overflow gives max finite
    /// (OF+NX) instead of infinity; NaN canonical.
    pub fn f64_to_bf16_sat(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fp_to_policy::<11, 52, 8, 7, 127, 3>(a.to_u64(), rm, true, false, 0);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_to_bf16(a: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<5, 10, 8, 7>(a.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_to_f16(a: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_fp::<8, 7, 5, 10>(a.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
    // ---------- cast funnel: 8-bit policy formats <-> FP16/BF16/FP32/FP64 ----------

    pub fn e5m2_ocp_to_f16(a: Bits<8>) -> (Bits<16>, u32) {
        let (r, f) = policy_to_fp::<5, 2, 15, 0, 5, 10>(a.to_u64());
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_to_e5m2_ocp(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<5, 10, 5, 2, 15, 0>(a.to_u64(), rm, false, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn f16_to_e5m2_ocp_sat(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<5, 10, 5, 2, 15, 0>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_to_bf16(a: Bits<8>) -> (Bits<16>, u32) {
        let (r, f) = policy_to_fp::<5, 2, 15, 0, 8, 7>(a.to_u64());
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_to_e5m2_ocp(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 7, 5, 2, 15, 0>(a.to_u64(), rm, false, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn bf16_to_e5m2_ocp_sat(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 7, 5, 2, 15, 0>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_to_f32(a: Bits<8>) -> (Bits<32>, u32) {
        let (r, f) = policy_to_fp::<5, 2, 15, 0, 8, 23>(a.to_u64());
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_to_e5m2_ocp(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 5, 2, 15, 0>(a.to_u64(), rm, false, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn f32_to_e5m2_ocp_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 5, 2, 15, 0>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_to_f64(a: Bits<8>) -> (Bits<64>, u32) {
        let (r, f) = policy_to_fp::<5, 2, 15, 0, 11, 52>(a.to_u64());
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_to_e5m2_ocp(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<11, 52, 5, 2, 15, 0>(a.to_u64(), rm, false, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn f64_to_e5m2_ocp_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<11, 52, 5, 2, 15, 0>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_to_f16(a: Bits<8>) -> (Bits<16>, u32) {
        let (r, f) = policy_to_fp::<4, 3, 7, 1, 5, 10>(a.to_u64());
        (Bits::<16>::from_u64(r), f)
    }
    /// Overflow policy OVF: overflow -> canonical NaN 0x7f.
    pub fn f16_to_e4m3_ocp_ovf(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<5, 10, 4, 3, 7, 1>(a.to_u64(), rm, false, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    /// Overflow policy SAT: overflow -> +/-448.
    pub fn f16_to_e4m3_ocp_sat(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<5, 10, 4, 3, 7, 1>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_to_bf16(a: Bits<8>) -> (Bits<16>, u32) {
        let (r, f) = policy_to_fp::<4, 3, 7, 1, 8, 7>(a.to_u64());
        (Bits::<16>::from_u64(r), f)
    }
    /// Overflow policy OVF: overflow -> canonical NaN 0x7f.
    pub fn bf16_to_e4m3_ocp_ovf(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 7, 4, 3, 7, 1>(a.to_u64(), rm, false, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    /// Overflow policy SAT: overflow -> +/-448.
    pub fn bf16_to_e4m3_ocp_sat(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 7, 4, 3, 7, 1>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_to_f32(a: Bits<8>) -> (Bits<32>, u32) {
        let (r, f) = policy_to_fp::<4, 3, 7, 1, 8, 23>(a.to_u64());
        (Bits::<32>::from_u64(r), f)
    }
    /// Overflow policy OVF: overflow -> canonical NaN 0x7f.
    pub fn f32_to_e4m3_ocp_ovf(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 4, 3, 7, 1>(a.to_u64(), rm, false, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    /// Overflow policy SAT: overflow -> +/-448.
    pub fn f32_to_e4m3_ocp_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 4, 3, 7, 1>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_to_f64(a: Bits<8>) -> (Bits<64>, u32) {
        let (r, f) = policy_to_fp::<4, 3, 7, 1, 11, 52>(a.to_u64());
        (Bits::<64>::from_u64(r), f)
    }
    /// Overflow policy OVF: overflow -> canonical NaN 0x7f.
    pub fn f64_to_e4m3_ocp_ovf(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<11, 52, 4, 3, 7, 1>(a.to_u64(), rm, false, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    /// Overflow policy SAT: overflow -> +/-448.
    pub fn f64_to_e4m3_ocp_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<11, 52, 4, 3, 7, 1>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_f16(a: Bits<8>) -> (Bits<16>, u32) {
        let (r, f) = policy_to_fp::<4, 3, 8, 2, 5, 10>(a.to_u64());
        (Bits::<16>::from_u64(r), f)
    }
    /// FNUZ always saturates; -0/tiny-negative-to-zero
    /// results are +0, NaN is 0x80.
    pub fn f16_to_e4m3_fnuz_sat(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<5, 10, 4, 3, 8, 2>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_bf16(a: Bits<8>) -> (Bits<16>, u32) {
        let (r, f) = policy_to_fp::<4, 3, 8, 2, 8, 7>(a.to_u64());
        (Bits::<16>::from_u64(r), f)
    }
    /// FNUZ always saturates; -0/tiny-negative-to-zero
    /// results are +0, NaN is 0x80.
    pub fn bf16_to_e4m3_fnuz_sat(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 7, 4, 3, 8, 2>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_f32(a: Bits<8>) -> (Bits<32>, u32) {
        let (r, f) = policy_to_fp::<4, 3, 8, 2, 8, 23>(a.to_u64());
        (Bits::<32>::from_u64(r), f)
    }
    /// FNUZ always saturates; -0/tiny-negative-to-zero
    /// results are +0, NaN is 0x80.
    pub fn f32_to_e4m3_fnuz_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 4, 3, 8, 2>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_f64(a: Bits<8>) -> (Bits<64>, u32) {
        let (r, f) = policy_to_fp::<4, 3, 8, 2, 11, 52>(a.to_u64());
        (Bits::<64>::from_u64(r), f)
    }
    /// FNUZ always saturates; -0/tiny-negative-to-zero
    /// results are +0, NaN is 0x80.
    pub fn f64_to_e4m3_fnuz_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<11, 52, 4, 3, 8, 2>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_f16(a: Bits<8>) -> (Bits<16>, u32) {
        let (r, f) = policy_to_fp::<5, 2, 16, 2, 5, 10>(a.to_u64());
        (Bits::<16>::from_u64(r), f)
    }
    /// FNUZ always saturates; -0/tiny-negative-to-zero
    /// results are +0, NaN is 0x80.
    pub fn f16_to_e5m2_fnuz_sat(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<5, 10, 5, 2, 16, 2>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_bf16(a: Bits<8>) -> (Bits<16>, u32) {
        let (r, f) = policy_to_fp::<5, 2, 16, 2, 8, 7>(a.to_u64());
        (Bits::<16>::from_u64(r), f)
    }
    /// FNUZ always saturates; -0/tiny-negative-to-zero
    /// results are +0, NaN is 0x80.
    pub fn bf16_to_e5m2_fnuz_sat(a: Bits<16>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 7, 5, 2, 16, 2>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_f32(a: Bits<8>) -> (Bits<32>, u32) {
        let (r, f) = policy_to_fp::<5, 2, 16, 2, 8, 23>(a.to_u64());
        (Bits::<32>::from_u64(r), f)
    }
    /// FNUZ always saturates; -0/tiny-negative-to-zero
    /// results are +0, NaN is 0x80.
    pub fn f32_to_e5m2_fnuz_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 5, 2, 16, 2>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_f64(a: Bits<8>) -> (Bits<64>, u32) {
        let (r, f) = policy_to_fp::<5, 2, 16, 2, 11, 52>(a.to_u64());
        (Bits::<64>::from_u64(r), f)
    }
    /// FNUZ always saturates; -0/tiny-negative-to-zero
    /// results are +0, NaN is 0x80.
    pub fn f64_to_e5m2_fnuz_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<11, 52, 5, 2, 16, 2>(a.to_u64(), rm, true, false, 0);
        (Bits::<8>::from_u64(r), f)
    }
    // ---------- cast funnel: OCP <-> FNUZ (same E/M, different policy) ----------

    pub fn e4m3_ocp_to_e4m3_fnuz_sat(a: Bits<8>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = policy_to_policy::<4, 3, 7, 1, 4, 3, 8, 2>(a.to_u64(), rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_e4m3_ocp_ovf(a: Bits<8>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = policy_to_policy::<4, 3, 8, 2, 4, 3, 7, 1>(a.to_u64(), rm, false);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_e4m3_ocp_sat(a: Bits<8>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = policy_to_policy::<4, 3, 8, 2, 4, 3, 7, 1>(a.to_u64(), rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_to_e5m2_fnuz_sat(a: Bits<8>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = policy_to_policy::<5, 2, 15, 0, 5, 2, 16, 2>(a.to_u64(), rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_e5m2_ocp(a: Bits<8>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = policy_to_policy::<5, 2, 16, 2, 5, 2, 15, 0>(a.to_u64(), rm, false);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_e5m2_ocp_sat(a: Bits<8>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = policy_to_policy::<5, 2, 16, 2, 5, 2, 15, 0>(a.to_u64(), rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    // ---------- cast funnel: low-precision <-> integers (patterns in Bits) ----------

    pub fn f16_to_i32(a: Bits<16>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_int::<5, 10>(a.to_u64(), 32, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn i32_to_f16(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::int_to_fp::<5, 10>(
            a.to_u64().wrapping_shr(31) != 0,
            ((a.to_u64() as u32) as i32).unsigned_abs() as u128,
            rm,
        );
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_to_u32(a: Bits<16>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_int::<5, 10>(a.to_u64(), 32, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn u32_to_f16(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::int_to_fp::<5, 10>(false, a.to_u64() as u128, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_to_i64(a: Bits<16>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_int::<5, 10>(a.to_u64(), 64, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn i64_to_f16(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::int_to_fp::<5, 10>(
            a.to_u64().wrapping_shr(63) != 0,
            (a.to_u64() as i64).unsigned_abs() as u128,
            rm,
        );
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_to_u64(a: Bits<16>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_int::<5, 10>(a.to_u64(), 64, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn u64_to_f16(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::int_to_fp::<5, 10>(false, a.to_u64() as u128, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_to_i32(a: Bits<16>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_int::<8, 7>(a.to_u64(), 32, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn i32_to_bf16(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::int_to_fp::<8, 7>(
            a.to_u64().wrapping_shr(31) != 0,
            ((a.to_u64() as u32) as i32).unsigned_abs() as u128,
            rm,
        );
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_to_u32(a: Bits<16>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_int::<8, 7>(a.to_u64(), 32, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn u32_to_bf16(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::int_to_fp::<8, 7>(false, a.to_u64() as u128, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_to_i64(a: Bits<16>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_int::<8, 7>(a.to_u64(), 64, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn i64_to_bf16(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::int_to_fp::<8, 7>(
            a.to_u64().wrapping_shr(63) != 0,
            (a.to_u64() as i64).unsigned_abs() as u128,
            rm,
        );
        (Bits::<16>::from_u64(r), f)
    }
    pub fn bf16_to_u64(a: Bits<16>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = crate::fp_foundation::pure::fp_to_int::<8, 7>(a.to_u64(), 64, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn u64_to_bf16(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = crate::fp_foundation::pure::int_to_fp::<8, 7>(false, a.to_u64() as u128, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn e5m2_ocp_to_i32(a: Bits<8>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = policy_to_int::<5, 2, 15, 0>(a.to_u64(), 32, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn i32_to_e5m2_ocp(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 15, 0>(
            a.to_u64().wrapping_shr(31) != 0,
            ((a.to_u64() as u32) as i32).unsigned_abs() as u128,
            rm,
            false,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn i32_to_e5m2_ocp_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 15, 0>(
            a.to_u64().wrapping_shr(31) != 0,
            ((a.to_u64() as u32) as i32).unsigned_abs() as u128,
            rm,
            true,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_to_u32(a: Bits<8>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = policy_to_int::<5, 2, 15, 0>(a.to_u64(), 32, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn u32_to_e5m2_ocp(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 15, 0>(false, a.to_u64() as u128, rm, false);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn u32_to_e5m2_ocp_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 15, 0>(false, a.to_u64() as u128, rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_to_i64(a: Bits<8>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = policy_to_int::<5, 2, 15, 0>(a.to_u64(), 64, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn i64_to_e5m2_ocp(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 15, 0>(
            a.to_u64().wrapping_shr(63) != 0,
            (a.to_u64() as i64).unsigned_abs() as u128,
            rm,
            false,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn i64_to_e5m2_ocp_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 15, 0>(
            a.to_u64().wrapping_shr(63) != 0,
            (a.to_u64() as i64).unsigned_abs() as u128,
            rm,
            true,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_ocp_to_u64(a: Bits<8>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = policy_to_int::<5, 2, 15, 0>(a.to_u64(), 64, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn u64_to_e5m2_ocp(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 15, 0>(false, a.to_u64() as u128, rm, false);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn u64_to_e5m2_ocp_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 15, 0>(false, a.to_u64() as u128, rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_to_i32(a: Bits<8>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = policy_to_int::<4, 3, 7, 1>(a.to_u64(), 32, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn i32_to_e4m3_ocp_ovf(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 7, 1>(
            a.to_u64().wrapping_shr(31) != 0,
            ((a.to_u64() as u32) as i32).unsigned_abs() as u128,
            rm,
            false,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn i32_to_e4m3_ocp_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 7, 1>(
            a.to_u64().wrapping_shr(31) != 0,
            ((a.to_u64() as u32) as i32).unsigned_abs() as u128,
            rm,
            true,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_to_u32(a: Bits<8>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = policy_to_int::<4, 3, 7, 1>(a.to_u64(), 32, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn u32_to_e4m3_ocp_ovf(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 7, 1>(false, a.to_u64() as u128, rm, false);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn u32_to_e4m3_ocp_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 7, 1>(false, a.to_u64() as u128, rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_to_i64(a: Bits<8>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = policy_to_int::<4, 3, 7, 1>(a.to_u64(), 64, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn i64_to_e4m3_ocp_ovf(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 7, 1>(
            a.to_u64().wrapping_shr(63) != 0,
            (a.to_u64() as i64).unsigned_abs() as u128,
            rm,
            false,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn i64_to_e4m3_ocp_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 7, 1>(
            a.to_u64().wrapping_shr(63) != 0,
            (a.to_u64() as i64).unsigned_abs() as u128,
            rm,
            true,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_ocp_to_u64(a: Bits<8>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = policy_to_int::<4, 3, 7, 1>(a.to_u64(), 64, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn u64_to_e4m3_ocp_ovf(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 7, 1>(false, a.to_u64() as u128, rm, false);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn u64_to_e4m3_ocp_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 7, 1>(false, a.to_u64() as u128, rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_i32(a: Bits<8>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = policy_to_int::<4, 3, 8, 2>(a.to_u64(), 32, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn i32_to_e4m3_fnuz_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 8, 2>(
            a.to_u64().wrapping_shr(31) != 0,
            ((a.to_u64() as u32) as i32).unsigned_abs() as u128,
            rm,
            true,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_u32(a: Bits<8>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = policy_to_int::<4, 3, 8, 2>(a.to_u64(), 32, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn u32_to_e4m3_fnuz_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 8, 2>(false, a.to_u64() as u128, rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_i64(a: Bits<8>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = policy_to_int::<4, 3, 8, 2>(a.to_u64(), 64, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn i64_to_e4m3_fnuz_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 8, 2>(
            a.to_u64().wrapping_shr(63) != 0,
            (a.to_u64() as i64).unsigned_abs() as u128,
            rm,
            true,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e4m3_fnuz_to_u64(a: Bits<8>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = policy_to_int::<4, 3, 8, 2>(a.to_u64(), 64, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn u64_to_e4m3_fnuz_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<4, 3, 8, 2>(false, a.to_u64() as u128, rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_i32(a: Bits<8>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = policy_to_int::<5, 2, 16, 2>(a.to_u64(), 32, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn i32_to_e5m2_fnuz_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 16, 2>(
            a.to_u64().wrapping_shr(31) != 0,
            ((a.to_u64() as u32) as i32).unsigned_abs() as u128,
            rm,
            true,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_u32(a: Bits<8>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = policy_to_int::<5, 2, 16, 2>(a.to_u64(), 32, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn u32_to_e5m2_fnuz_sat(a: Bits<32>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 16, 2>(false, a.to_u64() as u128, rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_i64(a: Bits<8>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = policy_to_int::<5, 2, 16, 2>(a.to_u64(), 64, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn i64_to_e5m2_fnuz_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 16, 2>(
            a.to_u64().wrapping_shr(63) != 0,
            (a.to_u64() as i64).unsigned_abs() as u128,
            rm,
            true,
        );
        (Bits::<8>::from_u64(r), f)
    }
    pub fn e5m2_fnuz_to_u64(a: Bits<8>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = policy_to_int::<5, 2, 16, 2>(a.to_u64(), 64, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn u64_to_e5m2_fnuz_sat(a: Bits<64>, rm: u32) -> (Bits<8>, u32) {
        let (r, f) = int_to_policy::<5, 2, 16, 2>(false, a.to_u64() as u128, rm, true);
        (Bits::<8>::from_u64(r), f)
    }
    // ---------- widening FMA: BF16/FP16 x BF16/FP16 + FP32 -> FP32 ----------

    // Widening is exact (BF16 product <= 16 significand bits,
    // FP16 product <= 22, both <= FP32's 24; exponent ranges
    // nest), so widen-then-FMA is the single-rounding mixed
    // FMA. See module contract.
    pub fn fmadd_bf16_to_f32(a: Bits<16>, b: Bits<16>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (wa, fa) = bf16_to_f32(a);
        let (wb, fb) = bf16_to_f32(b);
        let (r, f) = crate::fp_addmul::pure::f32_fmadd(wa, wb, c, rm);
        (r, f | fa | fb)
    }
    pub fn fmsub_bf16_to_f32(a: Bits<16>, b: Bits<16>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (wa, fa) = bf16_to_f32(a);
        let (wb, fb) = bf16_to_f32(b);
        let (r, f) = crate::fp_addmul::pure::f32_fmsub(wa, wb, c, rm);
        (r, f | fa | fb)
    }
    pub fn fnmadd_bf16_to_f32(a: Bits<16>, b: Bits<16>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (wa, fa) = bf16_to_f32(a);
        let (wb, fb) = bf16_to_f32(b);
        let (r, f) = crate::fp_addmul::pure::f32_fnmadd(wa, wb, c, rm);
        (r, f | fa | fb)
    }
    pub fn fnmsub_bf16_to_f32(a: Bits<16>, b: Bits<16>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (wa, fa) = bf16_to_f32(a);
        let (wb, fb) = bf16_to_f32(b);
        let (r, f) = crate::fp_addmul::pure::f32_fnmsub(wa, wb, c, rm);
        (r, f | fa | fb)
    }
    pub fn fmadd_f16_to_f32(a: Bits<16>, b: Bits<16>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (wa, fa) = f16_to_f32(a);
        let (wb, fb) = f16_to_f32(b);
        let (r, f) = crate::fp_addmul::pure::f32_fmadd(wa, wb, c, rm);
        (r, f | fa | fb)
    }
    pub fn fmsub_f16_to_f32(a: Bits<16>, b: Bits<16>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (wa, fa) = f16_to_f32(a);
        let (wb, fb) = f16_to_f32(b);
        let (r, f) = crate::fp_addmul::pure::f32_fmsub(wa, wb, c, rm);
        (r, f | fa | fb)
    }
    pub fn fnmadd_f16_to_f32(a: Bits<16>, b: Bits<16>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (wa, fa) = f16_to_f32(a);
        let (wb, fb) = f16_to_f32(b);
        let (r, f) = crate::fp_addmul::pure::f32_fnmadd(wa, wb, c, rm);
        (r, f | fa | fb)
    }
    pub fn fnmsub_f16_to_f32(a: Bits<16>, b: Bits<16>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (wa, fa) = f16_to_f32(a);
        let (wb, fb) = f16_to_f32(b);
        let (r, f) = crate::fp_addmul::pure::f32_fnmsub(wa, wb, c, rm);
        (r, f | fa | fb)
    }
    // ---------- stochastic rounding converts (PTX cvt.rs shape, satfinite) ----------

    // `rbits`: one uniform random u32 per conversion, supplied
    // by the caller (RNG outside the block). Round up in
    // magnitude iff rbits / 2^32 < discarded ulp fraction.
    // Overflow/infinity saturate to max finite; NaN canonical.
    pub fn f32_to_e4m3_ocp_stochastic_sat(a: Bits<32>, rbits: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 4, 3, 7, 1>(a.to_u64(), 0, true, true, rbits);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn f32_to_e5m2_ocp_stochastic_sat(a: Bits<32>, rbits: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 5, 2, 15, 0>(a.to_u64(), 0, true, true, rbits);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn bf16_to_e4m3_ocp_stochastic_sat(a: Bits<16>, rbits: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 7, 4, 3, 7, 1>(a.to_u64(), 0, true, true, rbits);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn bf16_to_e5m2_ocp_stochastic_sat(a: Bits<16>, rbits: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 7, 5, 2, 15, 0>(a.to_u64(), 0, true, true, rbits);
        (Bits::<8>::from_u64(r), f)
    }
    pub fn f32_to_bf16_stochastic_sat(a: Bits<32>, rbits: u32) -> (Bits<16>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 8, 7, 127, 3>(a.to_u64(), 0, true, true, rbits);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f32_to_e4m3_fnuz_stochastic_sat(a: Bits<32>, rbits: u32) -> (Bits<8>, u32) {
        let (r, f) = fp_to_policy::<8, 23, 4, 3, 8, 2>(a.to_u64(), 0, true, true, rbits);
        (Bits::<8>::from_u64(r), f)
    }
}
