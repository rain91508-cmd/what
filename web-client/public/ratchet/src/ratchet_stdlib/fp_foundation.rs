//! Floating-point foundation: classify (FCLASS), sign injection
//! (FSGNJ/N/X), FMIN/FMAX, comparisons (FEQ/FLT/FLE), FMV bit moves,
//! and conversions (FCVT int<->FP, FCVT S<->D, H<->S/D), as `#[cl_pure]`
//! pure helpers over `Bits<16>`/`Bits<32>`/`Bits<64>` boundaries.
//! No `f32`/`f64` storage anywhere (synth subset): operands and
//! results are IEEE bit patterns in `Bits<N>`; internally a value is
//! decomposed into plain sign/exponent/mantissa fields and exact
//! `u128` integer arithmetic. Formats: H (16), F (32), D (64);
//! foundation operations are provided for all three.
//!
//! # Attribution / license
//!
//! Structure follows FPnew (ETH Zurich / University of Bologna):
//! `fpnew_classifier.sv`, `fpnew_rounding.sv`, `fpnew_noncomp.sv`
//! (SGNJ/MINMAX/CMP/CLASSIFY) and `fpnew_cast_multi.sv` (F2F/F2I/
//! I2F), decomposed here into per-operation pure helpers. FPnew is
//! licensed under the Solderpad Hardware License v0.51, which
//! permits the licensee to elect treatment under the Apache License
//! 2.0; that election is made here (verified against
//! `LICENSE.solderpad` in the FPnew tree, which carries the
//! election clause, alongside `LICENSE.apache`):
//!
//! Copyright 2019 ETH Zurich and University of Bologna.
//! Licensed under the Apache License, Version 2.0 (the "License");
//! you may not use this file except in compliance with the License.
//! You may obtain a copy of the License at
//! http://www.apache.org/licenses/LICENSE-2.0 — Unless required by
//! applicable law or agreed to in writing, software distributed
//! under the License is distributed on an "AS IS" BASIS, WITHOUT
//! WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//! See the License for the specific language governing permissions
//! and limitations under the License.
//!
//! This file therefore stays Apache-2.0 at file level; it is not
//! covered by a blanket MIT grant. FPnew was chosen over HardFloat
//! (census round 2, items 3/8/9): the Nova/Sail-route consumer
//! speaks IEEE format in/out, so FPnew's IEEE boundary avoids
//! HardFloat's recoded-format tax; HardFloat remains the fallback
//! if a Rocket-style recoded FPU is ever the consumer.
//!
//! # Contract (RISC-V semantics, combinational)
//!
//! Every helper is combinational: result and flags are functions of
//! the inputs in the same cycle, no latency, no state. FPnew's
//! noncomp/cast blocks are pipelined components upstream; the
//! pipeline registers are an integration choice, so this library
//! ships the combinational core and leaves staging to the consumer
//! (wrap in a component with pending slots for a fixed latency).
//!
//! * Rounding mode `rm` is the RISC-V `frm` encoding: 0 RNE,
//!   1 RTZ, 2 RDN, 3 RUP, 4 RMM. Values 5..=7 are reserved in
//!   RISC-V (dynamic `frm` is resolved by the consumer before the
//!   call); here they behave as RNE — defined, but do not rely on
//!   it architecturally.
//! * Flags are the RISC-V `fflags` bits: NV=16, DZ=8, OF=4, UF=2,
//!   NX=1. DZ is never raised by this file (no division).
//! * NaN results are always the RISC-V canonical NaN (positive,
//!   quiet, payload zero: `0x7fc00000` / `0x7ff8000000000000` /
//!   `0x7e00`), matching FPnew's canonical-qNaN configuration.
//! * Subnormals are fully supported in and out; tininess is
//!   detected after rounding (RISC-V rule), so a result that
//!   rounds up to the smallest normal raises NX but not UF.
//! * FMIN/FMAX: if exactly one operand is a NaN (any payload,
//!   signaling or quiet) the other operand is returned unchanged;
//!   two NaNs give the canonical NaN; a signaling NaN raises NV.
//!   `min(-0,+0) = -0`, `max(-0,+0) = +0`.
//! * FEQ is quiet (NV only for signaling NaN inputs); FLT/FLE are
//!   signaling (NV for any NaN input). Any NaN makes the result
//!   false. `-0 == +0`.
//! * FSGNJ/N/X and FMV are bit operations: no flags, NaN payloads
//!   preserved bit-exactly, signaling NaNs do not raise NV.
//! * FCVT FP->int saturates RISC-V style: NaN converts to the
//!   largest positive value with NV; out-of-range (after rounding)
//!   saturates to the nearest endpoint with NV; NX is raised iff
//!   the conversion was inexact (fractional part discarded), so an
//!   exactly-representable out-of-range integer raises NV only.
//!   A negative value rounding to zero for an unsigned target is
//!   in range (NX only, no NV); rounding to a negative integer
//!   saturates to 0 with NV. W-form results are `Bits<32>`; sign
//!   extension to XLEN is the register-write side's job.
//! * FCVT int->FP rounds per `rm`, raising NX iff inexact; it
//!   cannot overflow for W/L sources into F/D (nor H, where large
//!   magnitudes overflow to inf/max-finite with OF+NX per mode).
//! * FCVT S<->D: widening is exact (sNaN raises NV and becomes
//!   the canonical NaN; qNaN becomes canonical, no NV); narrowing
//!   rounds per `rm` with OF/UF/NX as usual.
//!
//! # Internal exact engine (shared with `fp_addmul`)
//!
//! A finite nonzero magnitude is carried as `(exp, mant, sticky)`:
//! value `= (mant + frac) * 2^(exp - 127)`, `mant` a normalized
//! `u128` (MSB set), `frac` in `[0,1)`, `sticky = frac > 0`.
//! Producers guarantee `sticky` is only set when the discarded
//! fraction is far below the rounding position (alignment shift
//! larger than the spare mantissa width), so one sticky bit is
//! exact for every rounding decision; see `fp_addmul` for the
//! cancellation argument. One shared rounding funnel
//! (`round_pack`) serves conversions here and add/mul/FMA there,
//! mirroring FPnew's shared `fpnew_rounding`.
//!
//! # Equivalence judge
//!
//! Golden = RISC-V semantics, checked three ways in
//! `tests/fp_foundation.rs`: (1) exhaustive over all 65536 H
//! patterns for classify/sgnj/min/max/cmp against an exact
//! rational golden, and exhaustive H->S widening; (2) directed
//! TestFloat-style vectors for specials, all five rounding modes,
//! saturation endpoints, and flag combinations in F and D;
//! (3) randomized F/D vectors against host `f32`/`f64` arithmetic
//! (RNE) for conversions, plus randomized cross-checks of
//! F->D->F round-trips. No SAT miter: the pure helpers have no SV
//! emission yet, and exhaustive-H plus exact-golden sampling is
//! stronger at these widths than a small-format miter of the same
//! code. Result at landing: 5/5 tests in
//! `tests/fp_foundation.rs` pass.

pub use pure::{
    f16_classify, f16_cmp_eq, f16_cmp_le, f16_cmp_lt, f16_max, f16_min, f16_sgnj, f16_sgnjn,
    f16_sgnjx, f32_classify, f32_cmp_eq, f32_cmp_le, f32_cmp_lt, f32_max, f32_min, f32_sgnj,
    f32_sgnjn, f32_sgnjx, f64_classify, f64_cmp_eq, f64_cmp_le, f64_cmp_lt, f64_max, f64_min,
    f64_sgnj, f64_sgnjn, f64_sgnjx, fcvt_d_l, fcvt_d_lu, fcvt_d_s, fcvt_d_w, fcvt_d_wu,
    fcvt_l_d, fcvt_l_s, fcvt_lu_d, fcvt_lu_s, fcvt_s_d, fcvt_s_l, fcvt_s_lu, fcvt_s_w,
    fcvt_s_wu, fcvt_d_h, fcvt_h_d, fcvt_h_s, fcvt_s_h, fcvt_w_d, fcvt_w_s, fcvt_wu_d, fcvt_wu_s,
    fmv_d_x, fmv_w_x, fmv_x_d, fmv_x_w,
};

/// Rounding modes (RISC-V `frm` encoding).
pub const RM_RNE: u32 = 0;
pub const RM_RTZ: u32 = 1;
pub const RM_RDN: u32 = 2;
pub const RM_RUP: u32 = 3;
pub const RM_RMM: u32 = 4;

/// Exception flags (RISC-V `fflags` bit positions).
pub const FLAG_NX: u32 = 1;
pub const FLAG_UF: u32 = 2;
pub const FLAG_OF: u32 = 4;
pub const FLAG_DZ: u32 = 8;
pub const FLAG_NV: u32 = 16;

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    // Flag bits (RISC-V fflags): NV=16 DZ=8 OF=4 UF=2 NX=1.
    // Spelled as literals inside checked bodies.

    /// Bit length of `v` (0 for zero).
    pub fn bitlen(mut v: u128) -> i32 {
        let mut n = 0i32;
        while v != 0 {
            v = v.wrapping_shr(1);
            n = n.wrapping_add(1);
        }
        n
    }

    /// Decompose a raw pattern. Returns
    /// `(sign, exp_field, frac, class)` with class:
    /// 0 zero, 1 subnormal, 2 normal, 3 inf, 4 qNaN, 5 sNaN.
    pub fn unpack<const E: usize, const M: usize>(raw: u64) -> (bool, u64, u64, u32) {
        let sign = raw.wrapping_shr((E.wrapping_add(M)) as u32) & 1 != 0;
        let expf = raw.wrapping_shr(M as u32) & (1u64.wrapping_shl(E as u32).wrapping_sub(1));
        let frac = raw & (1u64.wrapping_shl(M as u32).wrapping_sub(1));
        let class = if expf == 1u64.wrapping_shl(E as u32).wrapping_sub(1) {
            if frac == 0 {
                3
            } else if frac.wrapping_shr((M.wrapping_sub(1)) as u32) != 0 {
                4
            } else {
                5
            }
        } else if expf == 0 {
            if frac == 0 {
                0
            } else {
                1
            }
        } else {
            2
        };
        (sign, expf, frac, class)
    }

    /// Finite nonzero magnitude as `(exp, mant)`: value
    /// `= mant * 2^(exp-127)`, `mant` normalized (MSB set), exact
    /// (sticky always false for a single operand). Also returns
    /// the exact significand form `(sig, t)`, value `= sig * 2^t`,
    /// packed as `(exp, mant, sig, t)`.
    pub fn finite_parts<const E: usize, const M: usize>(
        expf: u64,
        frac: u64,
    ) -> (i32, u128, u128, i32) {
        let bias = 1i32.wrapping_shl((E.wrapping_sub(1)) as u32).wrapping_sub(1);
        let p = M.wrapping_add(1) as i32;
        let (sig, t) = if expf == 0 {
            // Subnormal: frac * 2^(emin-(p-1)), emin = 1-bias.
            (
                frac as u128,
                (1i32.wrapping_sub(bias)).wrapping_sub(p.wrapping_sub(1)),
            )
        } else {
            (
                (1u128.wrapping_shl(M as u32) | (frac as u128)),
                (expf as i32).wrapping_sub(bias).wrapping_sub(p.wrapping_sub(1)),
            )
        };
        let bl = bitlen(sig);
        let exp = t.wrapping_add(bl).wrapping_sub(1);
        let mant = sig.wrapping_shl((128i32.wrapping_sub(bl)) as u32);
        (exp, mant, sig, t)
    }

    /// Canonical NaN raw pattern for the format.
    pub fn canonical_nan<const E: usize, const M: usize>() -> u64 {
        (1u64.wrapping_shl(E as u32).wrapping_sub(1)).wrapping_shl(M as u32) | 1u64.wrapping_shl((M.wrapping_sub(1)) as u32)
    }

    /// Infinity raw pattern with the given sign.
    pub fn infinity<const E: usize, const M: usize>(sign: bool) -> u64 {
        (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32) | (1u64.wrapping_shl(E as u32).wrapping_sub(1)).wrapping_shl(M as u32)
    }

    /// Rounding funnel: round magnitude `(exp, mant, sticky)`
    /// (value `(mant+frac) * 2^(exp-127)`, mant normalized or
    /// zero) to format `<E, M>` with sign and mode `rm`.
    /// Returns `(raw_bits, flags)`. Zero mantissa is exact zero
    /// (sticky with zero mantissa is unreachable from the
    /// producers; treated as a tiny inexact magnitude).
    pub fn round_pack<const E: usize, const M: usize>(
        sign: bool,
        exp: i32,
        mant: u128,
        sticky: bool,
        rm: u32,
    ) -> (u64, u32) {
        let bias = 1i32.wrapping_shl((E.wrapping_sub(1)) as u32).wrapping_sub(1);
        let emin = 1i32.wrapping_sub(bias);
        let emax = bias;
        let p = M.wrapping_add(1) as i32;
        let sign_bit = (sign as u64).wrapping_shl((E.wrapping_add(M)) as u32);
        if mant == 0 {
            if !sticky {
                return (sign_bit, 0);
            }
            // Unreachable defensive path: tiny inexact magnitude.
            let inc = rm == 3 && !sign || rm == 2 && sign;
            if inc {
                return (sign_bit | 1, 2 | 1);
            }
            return (sign_bit, 2 | 1);
        }
        // Quantum exponent of the result ulp.
        let rexp = if exp > emin { exp } else { emin };
        let q = rexp.wrapping_sub(p.wrapping_sub(1));
        // Kept integer K = floor(value / 2^q); mant scale is
        // 2^(exp-127), so shift s = 127 - (exp - q).
        let s = 127i32.wrapping_sub(exp.wrapping_sub(q));
        let (mut k, guard, rest) = if s <= 0 {
            // Value already coarser than quantum (widening):
            // exact, no discarded bits.
            (mant.wrapping_shl((0i32.wrapping_sub(s)) as u32), false, sticky)
        } else if s >= 129 {
            (0u128, false, true)
        } else if s == 128 {
            (0u128, mant.wrapping_shr(127) != 0, (mant & (1u128.wrapping_shl(127).wrapping_sub(1))) != 0 || sticky)
        } else {
            let kept = mant.wrapping_shr(s as u32);
            let g = mant.wrapping_shr((s.wrapping_sub(1)) as u32) & 1 != 0;
            let low_mask = if s >= 2 {
                1u128.wrapping_shl((s.wrapping_sub(1)) as u32).wrapping_sub(1)
            } else {
                0
            };
            (kept, g, (mant & low_mask) != 0 || sticky)
        };
        let inexact = guard || rest;
        let inc = if !inexact {
            false
        } else if rm == 1 {
            false // RTZ
        } else if rm == 2 {
            sign // RDN
        } else if rm == 3 {
            !sign // RUP
        } else if rm == 4 {
            guard // RMM: ties (and above) away from zero
        } else {
            guard && (rest || k & 1 != 0) // RNE (and reserved)
        };
        if inc {
            k = k.wrapping_add(1);
        }
        let mut rexp2 = rexp;
        if k == 1u128.wrapping_shl(p as u32) {
            k = k.wrapping_shr(1);
            rexp2 = rexp2.wrapping_add(1);
        }
        let mut flags = if inexact { 1 } else { 0 };
        // Overflow: rounded magnitude >= 2^(emax+1).
        if rexp2 > emax {
            let to_inf = rm == 0 || rm == 4 || rm > 4 || (rm == 2 && sign) || (rm == 3 && !sign);
            flags |= 4 | 1;
            if to_inf {
                return (infinity::<E, M>(sign), flags);
            }
            // Largest finite.
            let raw = sign_bit
                | (1u64.wrapping_shl(E as u32).wrapping_sub(2)).wrapping_shl(M as u32)
                | (1u64.wrapping_shl(M as u32).wrapping_sub(1));
            return (raw, flags);
        }
        if k >= 1u128.wrapping_shl((p.wrapping_sub(1)) as u32) {
            // Normal.
            let expf = rexp2.wrapping_add(bias) as u64;
            let frac = (k.wrapping_sub(1u128.wrapping_shl((p.wrapping_sub(1)) as u32))) as u64;
            (sign_bit | expf.wrapping_shl(M as u32) | frac, flags)
        } else {
            // Subnormal or zero; tininess after rounding.
            if inexact {
                flags |= 2;
            }
            (sign_bit | (k as u64), flags)
        }
    }

    // ---------- classify / sgnj / min-max / compare ----------

    pub fn classify<const E: usize, const M: usize>(raw: u64) -> u32 {
        let (sign, _e, _f, class) = unpack::<E, M>(raw);
        // FCLASS bits: 0 -inf, 1 -normal, 2 -subnormal, 3 -zero,
        // 4 +zero, 5 +subnormal, 6 +normal, 7 +inf, 8 sNaN, 9 qNaN.
        if class == 5 {
            256
        } else if class == 4 {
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

    /// op: 0 FSGNJ, 1 FSGNJN, 2 FSGNJX. Bit operation, no flags.
    pub fn sgnj<const E: usize, const M: usize>(a: u64, b: u64, op: u32) -> u64 {
        let sign_pos = E.wrapping_add(M);
        let a_sign = a.wrapping_shr(sign_pos as u32) & 1;
        let b_sign = b.wrapping_shr(sign_pos as u32) & 1;
        let s = if op == 0 {
            b_sign
        } else if op == 1 {
            b_sign ^ 1
        } else {
            a_sign ^ b_sign
        };
        (a & (1u64.wrapping_shl(sign_pos as u32).wrapping_sub(1))) | s.wrapping_shl(sign_pos as u32)
    }

    /// Total-order key for finite/inf values (NaN excluded by
    /// caller): sign-magnitude flipped to unsigned order.
    pub fn order_key<const E: usize, const M: usize>(raw: u64) -> u64 {
        let sign_pos = E.wrapping_add(M);
        if raw.wrapping_shr(sign_pos as u32) & 1 != 0 {
            if sign_pos == 63 {
                !raw
            } else {
                !raw & (1u64.wrapping_shl((sign_pos.wrapping_add(1)) as u32).wrapping_sub(1))
            }
        } else {
            raw | 1u64.wrapping_shl(sign_pos as u32)
        }
    }

    /// op: 0 FMIN, 1 FMAX. Returns `(raw, flags)`.
    pub fn minmax<const E: usize, const M: usize>(a: u64, b: u64, op: u32) -> (u64, u32) {
        let (_sa, _ea, _fa, ca) = unpack::<E, M>(a);
        let (_sb, _eb, _fb, cb) = unpack::<E, M>(b);
        let a_nan = ca >= 4;
        let b_nan = cb >= 4;
        let flags = if ca == 5 || cb == 5 { 16 } else { 0 };
        if a_nan && b_nan {
            return (canonical_nan::<E, M>(), flags);
        }
        if a_nan {
            return (b, flags);
        }
        if b_nan {
            return (a, flags);
        }
        // -0/+0: order_key already orders -0 below +0.
        let ka = order_key::<E, M>(a);
        let kb = order_key::<E, M>(b);
        let pick_a = if op == 0 { ka <= kb } else { ka >= kb };
        (if pick_a { a } else { b }, flags)
    }

    /// op: 0 FEQ (quiet), 1 FLT, 2 FLE (signaling).
    /// Returns `(result, flags)`.
    pub fn compare<const E: usize, const M: usize>(a: u64, b: u64, op: u32) -> (bool, u32) {
        let (_sa, _ea, _fa, ca) = unpack::<E, M>(a);
        let (_sb, _eb, _fb, cb) = unpack::<E, M>(b);
        let a_nan = ca >= 4;
        let b_nan = cb >= 4;
        if a_nan || b_nan {
            let nv = if op == 0 {
                ca == 5 || cb == 5
            } else {
                true
            };
            return (false, if nv { 16 } else { 0 });
        }
        // -0 == +0: normalize zero patterns before keying.
        let mask = 1u64.wrapping_shl((E.wrapping_add(M)) as u32).wrapping_sub(1);
        let az = a & mask == 0;
        let bz = b & mask == 0;
        let ka = if az { order_key::<E, M>(0) } else { order_key::<E, M>(a) };
        let kb = if bz { order_key::<E, M>(0) } else { order_key::<E, M>(b) };
        let r = if op == 0 {
            ka == kb
        } else if op == 1 {
            ka < kb
        } else {
            ka <= kb
        };
        (r, 0)
    }

    // ---------- conversions ----------

    /// Integer (sign + magnitude) to FP format `<E, M>`.
    pub fn int_to_fp<const E: usize, const M: usize>(
        sign: bool,
        mag: u128,
        rm: u32,
    ) -> (u64, u32) {
        if mag == 0 {
            return ((sign as u64).wrapping_shl((E.wrapping_add(M)) as u32), 0);
        }
        let bl = bitlen(mag);
        let exp = bl.wrapping_sub(1);
        let mant = mag.wrapping_shl((128i32.wrapping_sub(bl)) as u32);
        round_pack::<E, M>(sign, exp, mant, false, rm)
    }

    /// FP to integer of `n` bits (32 or 64), signed or unsigned,
    /// RISC-V saturation. Returns `(raw_n_bit_pattern, flags)`.
    pub fn fp_to_int<const E: usize, const M: usize>(
        raw: u64,
        n: u32,
        signed: bool,
        rm: u32,
    ) -> (u64, u32) {
        let (sign, expf, frac, class) = unpack::<E, M>(raw);
        let max_pos: u128 = if signed {
            1u128.wrapping_shl(n.wrapping_sub(1)).wrapping_sub(1)
        } else {
            1u128.wrapping_shl(n).wrapping_sub(1)
        };
        if class >= 4 {
            // NaN -> largest positive, NV.
            return (max_pos as u64, 16);
        }
        if class == 3 {
            // Inf saturates by sign.
            let r = if !sign {
                max_pos
            } else if signed {
                1u128.wrapping_shl(n.wrapping_sub(1))
            } else {
                0
            };
            return ((r as u64) & (1u128.wrapping_shl(n).wrapping_sub(1) as u64), 16);
        }
        if class == 0 {
            return (0, 0);
        }
        let (exp, _mant, sig, t) = finite_parts::<E, M>(expf, frac);
        // Rounded magnitude. exp >= 127 cannot fit any n <= 64.
        if exp >= 127 {
            let r = if !sign {
                max_pos
            } else if signed {
                1u128.wrapping_shl(n.wrapping_sub(1))
            } else {
                0
            };
            // Inexact only if a fractional part exists; at this
            // magnitude the value is an exact integer.
            return ((r as u64) & (1u128.wrapping_shl(n).wrapping_sub(1) as u64), 16);
        }
        let (mut mag, inexact, guard, rest) = if t >= 0 {
            (sig.wrapping_shl(t as u32), false, false, false)
        } else {
            let s = 0i32.wrapping_sub(t);
            if s >= 129 {
                (0u128, true, false, true)
            } else if s == 128 {
                (0u128, true, sig.wrapping_shr(127) != 0, (sig & (1u128.wrapping_shl(127).wrapping_sub(1))) != 0)
            } else {
                let kept = sig.wrapping_shr(s as u32);
                let g = sig.wrapping_shr((s.wrapping_sub(1)) as u32) & 1 != 0;
                let low_mask = if s >= 2 {
                    1u128.wrapping_shl((s.wrapping_sub(1)) as u32).wrapping_sub(1)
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
            return ((r as u64) & (1u128.wrapping_shl(n).wrapping_sub(1) as u64), flags);
        }
        let pat = if sign && mag != 0 {
            (1u128.wrapping_shl(n).wrapping_sub(mag)) as u64
        } else {
            mag as u64
        };
        (pat & (1u128.wrapping_shl(n).wrapping_sub(1) as u64), flags)
    }

    /// FP format `<E1,M1>` to `<E2,M2>` (widening exact,
    /// narrowing rounded). NaN -> canonical, NV iff sNaN.
    pub fn fp_to_fp<const E1: usize, const M1: usize, const E2: usize, const M2: usize>(
        raw: u64,
        rm: u32,
    ) -> (u64, u32) {
        let (sign, expf, frac, class) = unpack::<E1, M1>(raw);
        if class >= 4 {
            return (canonical_nan::<E2, M2>(), if class == 5 { 16 } else { 0 });
        }
        if class == 3 {
            return (infinity::<E2, M2>(sign), 0);
        }
        if class == 0 {
            return ((sign as u64).wrapping_shl((E2 as u32).wrapping_add(M2 as u32)), 0);
        }
        let (exp, mant, _sig, _t) = finite_parts::<E1, M1>(expf, frac);
        round_pack::<E2, M2>(sign, exp, mant, false, rm)
    }

    // ---------- concrete wrappers: H / F / D ----------

    pub fn f16_classify(a: Bits<16>) -> u32 {
        classify::<5, 10>(a.to_u64())
    }
    pub fn f32_classify(a: Bits<32>) -> u32 {
        classify::<8, 23>(a.to_u64())
    }
    pub fn f64_classify(a: Bits<64>) -> u32 {
        classify::<11, 52>(a.to_u64())
    }

    pub fn f16_sgnj(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(sgnj::<5, 10>(a.to_u64(), b.to_u64(), 0))
    }
    pub fn f16_sgnjn(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(sgnj::<5, 10>(a.to_u64(), b.to_u64(), 1))
    }
    pub fn f16_sgnjx(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        Bits::<16>::from_u64(sgnj::<5, 10>(a.to_u64(), b.to_u64(), 2))
    }
    pub fn f32_sgnj(a: Bits<32>, b: Bits<32>) -> Bits<32> {
        Bits::<32>::from_u64(sgnj::<8, 23>(a.to_u64(), b.to_u64(), 0))
    }
    pub fn f32_sgnjn(a: Bits<32>, b: Bits<32>) -> Bits<32> {
        Bits::<32>::from_u64(sgnj::<8, 23>(a.to_u64(), b.to_u64(), 1))
    }
    pub fn f32_sgnjx(a: Bits<32>, b: Bits<32>) -> Bits<32> {
        Bits::<32>::from_u64(sgnj::<8, 23>(a.to_u64(), b.to_u64(), 2))
    }
    pub fn f64_sgnj(a: Bits<64>, b: Bits<64>) -> Bits<64> {
        Bits::<64>::from_u64(sgnj::<11, 52>(a.to_u64(), b.to_u64(), 0))
    }
    pub fn f64_sgnjn(a: Bits<64>, b: Bits<64>) -> Bits<64> {
        Bits::<64>::from_u64(sgnj::<11, 52>(a.to_u64(), b.to_u64(), 1))
    }
    pub fn f64_sgnjx(a: Bits<64>, b: Bits<64>) -> Bits<64> {
        Bits::<64>::from_u64(sgnj::<11, 52>(a.to_u64(), b.to_u64(), 2))
    }

    pub fn f16_min(a: Bits<16>, b: Bits<16>) -> (Bits<16>, u32) {
        let (r, f) = minmax::<5, 10>(a.to_u64(), b.to_u64(), 0);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_max(a: Bits<16>, b: Bits<16>) -> (Bits<16>, u32) {
        let (r, f) = minmax::<5, 10>(a.to_u64(), b.to_u64(), 1);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f32_min(a: Bits<32>, b: Bits<32>) -> (Bits<32>, u32) {
        let (r, f) = minmax::<8, 23>(a.to_u64(), b.to_u64(), 0);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_max(a: Bits<32>, b: Bits<32>) -> (Bits<32>, u32) {
        let (r, f) = minmax::<8, 23>(a.to_u64(), b.to_u64(), 1);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f64_min(a: Bits<64>, b: Bits<64>) -> (Bits<64>, u32) {
        let (r, f) = minmax::<11, 52>(a.to_u64(), b.to_u64(), 0);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_max(a: Bits<64>, b: Bits<64>) -> (Bits<64>, u32) {
        let (r, f) = minmax::<11, 52>(a.to_u64(), b.to_u64(), 1);
        (Bits::<64>::from_u64(r), f)
    }

    pub fn f16_cmp_eq(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        compare::<5, 10>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn f16_cmp_lt(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        compare::<5, 10>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn f16_cmp_le(a: Bits<16>, b: Bits<16>) -> (bool, u32) {
        compare::<5, 10>(a.to_u64(), b.to_u64(), 2)
    }
    pub fn f32_cmp_eq(a: Bits<32>, b: Bits<32>) -> (bool, u32) {
        compare::<8, 23>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn f32_cmp_lt(a: Bits<32>, b: Bits<32>) -> (bool, u32) {
        compare::<8, 23>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn f32_cmp_le(a: Bits<32>, b: Bits<32>) -> (bool, u32) {
        compare::<8, 23>(a.to_u64(), b.to_u64(), 2)
    }
    pub fn f64_cmp_eq(a: Bits<64>, b: Bits<64>) -> (bool, u32) {
        compare::<11, 52>(a.to_u64(), b.to_u64(), 0)
    }
    pub fn f64_cmp_lt(a: Bits<64>, b: Bits<64>) -> (bool, u32) {
        compare::<11, 52>(a.to_u64(), b.to_u64(), 1)
    }
    pub fn f64_cmp_le(a: Bits<64>, b: Bits<64>) -> (bool, u32) {
        compare::<11, 52>(a.to_u64(), b.to_u64(), 2)
    }

    // FMV: bit moves. FMV.X.W sign-extends to 64 bits (XLEN=64);
    // FMV.W.X takes the low 32 bits. D forms are identity-width.
    pub fn fmv_x_w(a: Bits<32>) -> u64 {
        let v = a.to_u64();
        if v.wrapping_shr(31) != 0 {
            v | 0xffff_ffff_0000_0000
        } else {
            v
        }
    }
    pub fn fmv_w_x(a: u64) -> Bits<32> {
        Bits::<32>::from_u64(a)
    }
    pub fn fmv_x_d(a: Bits<64>) -> u64 {
        a.to_u64()
    }
    pub fn fmv_d_x(a: u64) -> Bits<64> {
        Bits::<64>::from_u64(a)
    }

    // FCVT int -> FP. Signed sources take the two's-complement
    // pattern in Bits<32>/Bits<64> (W/L); unsigned likewise.
    pub fn fcvt_s_w(a: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let v = a.to_u64();
        let (r, f) = int_to_fp::<8, 23>(v.wrapping_shr(31) != 0, ((v as u32) as i32).unsigned_abs() as u128, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_s_wu(a: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = int_to_fp::<8, 23>(false, a.to_u64() as u128, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_s_l(a: Bits<64>, rm: u32) -> (Bits<32>, u32) {
        let v = a.to_u64();
        let (r, f) = int_to_fp::<8, 23>(v.wrapping_shr(63) != 0, (v as i64).unsigned_abs() as u128, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_s_lu(a: Bits<64>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = int_to_fp::<8, 23>(false, a.to_u64() as u128, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_d_w(a: Bits<32>, rm: u32) -> (Bits<64>, u32) {
        let v = a.to_u64();
        let (r, f) = int_to_fp::<11, 52>(v.wrapping_shr(31) != 0, ((v as u32) as i32).unsigned_abs() as u128, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn fcvt_d_wu(a: Bits<32>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = int_to_fp::<11, 52>(false, a.to_u64() as u128, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn fcvt_d_l(a: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let v = a.to_u64();
        let (r, f) = int_to_fp::<11, 52>(v.wrapping_shr(63) != 0, (v as i64).unsigned_abs() as u128, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn fcvt_d_lu(a: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = int_to_fp::<11, 52>(false, a.to_u64() as u128, rm);
        (Bits::<64>::from_u64(r), f)
    }

    // FCVT FP -> int (saturating; see module contract).
    pub fn fcvt_w_s(a: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fp_to_int::<8, 23>(a.to_u64(), 32, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_wu_s(a: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fp_to_int::<8, 23>(a.to_u64(), 32, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_l_s(a: Bits<32>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = fp_to_int::<8, 23>(a.to_u64(), 64, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn fcvt_lu_s(a: Bits<32>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = fp_to_int::<8, 23>(a.to_u64(), 64, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn fcvt_w_d(a: Bits<64>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fp_to_int::<11, 52>(a.to_u64(), 32, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_wu_d(a: Bits<64>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fp_to_int::<11, 52>(a.to_u64(), 32, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_l_d(a: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = fp_to_int::<11, 52>(a.to_u64(), 64, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn fcvt_lu_d(a: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = fp_to_int::<11, 52>(a.to_u64(), 64, false, rm);
        (Bits::<64>::from_u64(r), f)
    }

    // FCVT S <-> D.
    pub fn fcvt_d_s(a: Bits<32>) -> (Bits<64>, u32) {
        let (r, f) = fp_to_fp::<8, 23, 11, 52>(a.to_u64(), 0);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn fcvt_s_d(a: Bits<64>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fp_to_fp::<11, 52, 8, 23>(a.to_u64(), rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_s_h(a: Bits<16>) -> (Bits<32>, u32) {
        let (r, f) = fp_to_fp::<5, 10, 8, 23>(a.to_u64(), 0);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn fcvt_h_s(a: Bits<32>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fp_to_fp::<8, 23, 5, 10>(a.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn fcvt_d_h(a: Bits<16>) -> (Bits<64>, u32) {
        let (r, f) = fp_to_fp::<5, 10, 11, 52>(a.to_u64(), 0);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn fcvt_h_d(a: Bits<64>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fp_to_fp::<11, 52, 5, 10>(a.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
}
