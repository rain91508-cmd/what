//! Floating-point add/subtract, multiply, and fused multiply-add
//! (FADD/FSUB/FMUL, FMADD/FMSUB/FNMADD/FNMSUB) as `#[cl_pure]`
//! pure helpers over `Bits<16>`/`Bits<32>`/`Bits<64>` boundaries,
//! formats H/F/D. Companion to `fp_foundation`, whose exact
//! `(exp, mant, sticky)` engine and rounding funnel this file
//! shares. No `f32`/`f64` storage (synth subset).
//!
//! # Attribution / license
//!
//! Structure follows FPnew `fpnew_fma.sv` (single-format FMA core
//! also serving ADD/MUL, canonical qNaN, LZC normalization),
//! decomposed here into combinational pure helpers; FPnew chosen
//! over HardFloat for the IEEE-format boundary (see
//! `fp_foundation` for the recorded judgment call).
//!
//! Copyright 2019 ETH Zurich and University of Bologna.
//! Licensed under the Apache License, Version 2.0 (the "License")
//! under the Solderpad Hardware License v0.51 Apache election;
//! you may not use this file except in compliance with the
//! License. You may obtain a copy of the License at
//! http://www.apache.org/licenses/LICENSE-2.0 — Unless required by
//! applicable law or agreed to in writing, software distributed
//! under the License is distributed on an "AS IS" BASIS, WITHOUT
//! WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//! See the License for the specific language governing permissions
//! and limitations under the License.
//!
//! This file therefore stays Apache-2.0 at file level; it is not
//! covered by a blanket MIT grant.
//!
//! # Contract (RISC-V semantics, combinational)
//!
//! FPnew's `fpnew_fma` is a pipelined component upstream
//! (`NumPipeRegs`); the arithmetic core is combinational, so this
//! library ships pure helpers with a stated combinational
//! contract — result and flags in the same cycle, no latency, no
//! state — and leaves pipeline staging to the consumer (pending
//! slots around the helper for a fixed-latency unit). This matches
//! how the census priced the block: flagship shape, integration
//! (multi-format/SIMD `fpnew_fma_multi`) deprioritized.
//!
//! * FMA is fused: the product is exact (53x53 -> 106 bits in
//!   `u128` for D) and rounded once with the addend.
//! * Rounding modes and flags as in `fp_foundation` (RISC-V
//!   `frm`/`fflags` encodings, all five modes, canonical NaN,
//!   subnormals in/out, tininess after rounding).
//! * Invalid (NV) cases: any signaling NaN input; `inf - inf`
//!   (same-sign infinities subtracted, opposite added);
//!   `0 * inf`; FMA with `inf * 0` — NV even when the addend is
//!   a quiet NaN (RISC-V rule); FMA infinite product plus
//!   opposite-sign infinite addend. NaN results are canonical.
//! * Exact-zero results: sum of opposite-sign zeros (or exact
//!   cancellation) is `+0` in every mode except RDN (`-0`);
//!   same-sign zeros keep their sign; product zero sign is the
//!   xor of operand signs; FMA zero follows the same sum rule
//!   between product sign and addend sign.
//! * Overflow/underflow/inexact per the shared rounding funnel:
//!   OF+NX with inf or max-finite by mode, UF+NX for tiny
//!   inexact results (after-rounding tininess).
//!
//! # Exactness argument (one sticky bit suffices)
//!
//! Alignment discards bits into `sticky` only when the exponent
//! gap exceeds the spare mantissa width (128 - operand
//! precision). In that regime the larger operand dominates the
//! result magnitude, so post-subtraction normalization shifts by
//! at most one and the sticky fraction stays below the rounding
//! position; when cancellation is deep, the gap is small and
//! alignment is exact. The FMA product (<=106 bits) and addend
//! (<=53 bits) both fit the 128-bit window exactly whenever
//! their exponents are close enough to cancel. Hence the single
//! sticky bit is exact for every rounding decision, including
//! RNE ties.
//!
//! # Equivalence judge
//!
//! Golden = RISC-V semantics, in `tests/fp_addmul.rs`: directed
//! TestFloat-style vectors (specials, cancellation, subnormal
//! boundaries, all five rounding modes, FMA single-vs-double
//! rounding discriminators); randomized F/D add/mul/FMA against
//! host `f32`/`f64` (RNE, bit-exact including `mul_add`);
//! randomized directed-mode checks against an exact rational
//! golden computed in the test; H format exhaustive unary-adjacent
//! sampling plus randomized pairs against the exact golden. No
//! SAT miter (no SV emission of pure helpers yet; exhaustive-H
//! foundation coverage plus exact-golden sampling is the judge,
//! as recorded in `fp_foundation`). Result at landing: 5/5
//! tests in `tests/fp_addmul.rs` pass.

pub use pure::{
    f16_add, f16_fmadd, f16_fmsub, f16_fnmadd, f16_fnmsub, f16_mul, f16_sub, f32_add,
    f32_fmadd, f32_fmsub, f32_fnmadd, f32_fnmsub, f32_mul, f32_sub, f64_add, f64_fmadd,
    f64_fmsub, f64_fnmadd, f64_fnmsub, f64_mul, f64_sub,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Shift mantissa right by `d` (d >= 0), capturing discarded
    /// bits into sticky.
    pub fn align(mant: u128, d: i32) -> (u128, bool) {
        if d <= 0 {
            (mant, false)
        } else if d >= 128 {
            (0, mant != 0)
        } else {
            let kept = mant.wrapping_shr(d as u32);
            let mask = 1u128.wrapping_shl(d as u32).wrapping_sub(1);
            (kept, mant & mask != 0)
        }
    }

    /// Signed addition of two exact finite magnitudes
    /// `(sign, exp, mant)`, mant normalized or zero (exp ignored
    /// when mant is zero). Returns `(sign, exp, mant, sticky)`;
    /// zero result has mant 0 and sign per the exact-zero rule
    /// resolved by the caller via `zero_sign` when both inputs
    /// are zero or cancellation is exact — here the returned
    /// sign for an exact zero is `zero_sign`.
    pub fn add_signed(
        sa: bool,
        ea: i32,
        ma: u128,
        sb: bool,
        eb: i32,
        mb: u128,
        zero_sign: bool,
    ) -> (bool, i32, u128, bool) {
        if ma == 0 && mb == 0 {
            return (zero_sign, 0, 0, false);
        }
        if ma == 0 {
            return (sb, eb, mb, false);
        }
        if mb == 0 {
            return (sa, ea, ma, false);
        }
        if sa == sb {
            // Same sign: align smaller, add magnitudes.
            let (exp, big, small, d) = if ea >= eb {
                (ea, ma, mb, ea.wrapping_sub(eb))
            } else {
                (eb, mb, ma, eb.wrapping_sub(ea))
            };
            let (aligned, sticky) = align(small, d);
            let sum = big.wrapping_add(aligned);
            if sum < big {
                // Carry out of bit 127: shift right one, the
                // shifted-out bit joins sticky.
                let carry_bit = sum & 1 != 0;
                (sa, exp.wrapping_add(1), 1u128.wrapping_shl(127) | sum.wrapping_shr(1), sticky || carry_bit)
            } else {
                (sa, exp, sum, sticky)
            }
        } else {
            // Opposite signs: subtract smaller magnitude.
            let a_bigger = ea > eb || (ea == eb && ma >= mb);
            let (sign, exp, big, small, d) = if a_bigger {
                (sa, ea, ma, mb, ea.wrapping_sub(eb))
            } else {
                (sb, eb, mb, ma, eb.wrapping_sub(ea))
            };
            let (aligned, sticky) = align(small, d);
            if big == aligned && !sticky {
                return (zero_sign, 0, 0, false);
            }
            // Borrow for the sticky fraction: value is
            // (big - aligned - frac) with frac in (0,1) when
            // sticky, i.e. (big - aligned - 1) + (1 - frac).
            let mut diff = big.wrapping_sub(aligned);
            if sticky {
                diff = diff.wrapping_sub(1);
            }
            if diff == 0 {
                // Only reachable with sticky; magnitude is a
                // sub-ulp fraction at this scale. Unreachable
                // for operand precisions <= 106 bits (see module
                // exactness argument); represent as tiny sticky.
                return (sign, exp, 0, true);
            }
            // Normalize: shift left until MSB set. Sticky stays
            // below the LSB (deep cancellation implies exact
            // alignment, so sticky is false whenever the shift
            // is large).
            let mut e = exp;
            let mut m = diff;
            while m.wrapping_shr(127) == 0 {
                m = m.wrapping_shl(1);
                e = e.wrapping_sub(1);
            }
            (sign, e, m, sticky)
        }
    }

    /// FADD (sub=false) / FSUB (sub=true) core.
    pub fn add<const E: usize, const M: usize>(
        a: u64,
        b: u64,
        sub: bool,
        rm: u32,
    ) -> (u64, u32) {
        let (sa, efa, fra, ca) = crate::fp_foundation::pure::unpack::<E, M>(a);
        let (sb0, efb, frb, cb) = crate::fp_foundation::pure::unpack::<E, M>(b);
        let sb = sb0 ^ sub;
        if ca >= 4 || cb >= 4 {
            let nv = ca == 5 || cb == 5;
            return (
                crate::fp_foundation::pure::canonical_nan::<E, M>(),
                if nv { 16 } else { 0 },
            );
        }
        if ca == 3 || cb == 3 {
            if ca == 3 && cb == 3 && sa != sb {
                return (crate::fp_foundation::pure::canonical_nan::<E, M>(), 16);
            }
            let s = if ca == 3 { sa } else { sb };
            return (crate::fp_foundation::pure::infinity::<E, M>(s), 0);
        }
        let (ea, ma) = if ca == 0 {
            (0, 0)
        } else {
            let (e, m, _s, _t) = crate::fp_foundation::pure::finite_parts::<E, M>(efa, fra);
            (e, m)
        };
        let (eb, mb) = if cb == 0 {
            (0, 0)
        } else {
            let (e, m, _s, _t) = crate::fp_foundation::pure::finite_parts::<E, M>(efb, frb);
            (e, m)
        };
        // Exact-zero sign: same-sign zeros keep sign; otherwise
        // +0 except RDN.
        let zero_sign = if ca == 0 && cb == 0 && sa == sb {
            sa
        } else {
            rm == 2
        };
        let (sign, exp, mant, sticky) = add_signed(sa, ea, ma, sb, eb, mb, zero_sign);
        crate::fp_foundation::pure::round_pack::<E, M>(sign, exp, mant, sticky, rm)
    }

    /// FMUL core.
    pub fn mul<const E: usize, const M: usize>(a: u64, b: u64, rm: u32) -> (u64, u32) {
        let (sa, efa, fra, ca) = crate::fp_foundation::pure::unpack::<E, M>(a);
        let (sb, efb, frb, cb) = crate::fp_foundation::pure::unpack::<E, M>(b);
        let sign = sa ^ sb;
        if ca >= 4 || cb >= 4 {
            let nv = ca == 5 || cb == 5;
            return (
                crate::fp_foundation::pure::canonical_nan::<E, M>(),
                if nv { 16 } else { 0 },
            );
        }
        if ca == 3 || cb == 3 {
            if ca == 0 || cb == 0 {
                return (crate::fp_foundation::pure::canonical_nan::<E, M>(), 16);
            }
            return (crate::fp_foundation::pure::infinity::<E, M>(sign), 0);
        }
        if ca == 0 || cb == 0 {
            return ((sign as u64).wrapping_shl((E.wrapping_add(M)) as u32), 0);
        }
        let (_ea, _ma, siga, ta) = crate::fp_foundation::pure::finite_parts::<E, M>(efa, fra);
        let (_eb, _mb, sigb, tb) = crate::fp_foundation::pure::finite_parts::<E, M>(efb, frb);
        let prod = siga.wrapping_mul(sigb);
        let bl = crate::fp_foundation::pure::bitlen(prod);
        let exp = ta.wrapping_add(tb).wrapping_add(bl).wrapping_sub(1);
        let mant = prod.wrapping_shl((128i32.wrapping_sub(bl)) as u32);
        let (r, f) = crate::fp_foundation::pure::round_pack::<E, M>(sign, exp, mant, false, rm);
        (r, f)
    }

    /// FMA core: `(-1)^neg_prod * a * b + (-1)^neg_add * c`,
    /// single rounding. FMADD (F,F), FMSUB (F,T), FNMSUB (T,F),
    /// FNMADD (T,T).
    pub fn fma<const E: usize, const M: usize>(
        a: u64,
        b: u64,
        c: u64,
        neg_prod: bool,
        neg_add: bool,
        rm: u32,
    ) -> (u64, u32) {
        let (sa, efa, fra, ca) = crate::fp_foundation::pure::unpack::<E, M>(a);
        let (sb, efb, frb, cb) = crate::fp_foundation::pure::unpack::<E, M>(b);
        let (sc0, efc, frc, cc) = crate::fp_foundation::pure::unpack::<E, M>(c);
        let prod_sign = sa ^ sb ^ neg_prod;
        let add_sign = sc0 ^ neg_add;
        let any_snan = ca == 5 || cb == 5 || cc == 5;
        let any_nan = ca >= 4 || cb >= 4 || cc >= 4;
        // inf * 0 is invalid even if the addend is a quiet NaN.
        let inf_zero = (ca == 3 && cb == 0) || (cb == 3 && ca == 0);
        if inf_zero {
            return (crate::fp_foundation::pure::canonical_nan::<E, M>(), 16);
        }
        if any_nan {
            return (
                crate::fp_foundation::pure::canonical_nan::<E, M>(),
                if any_snan { 16 } else { 0 },
            );
        }
        let prod_inf = ca == 3 || cb == 3;
        if prod_inf || cc == 3 {
            if prod_inf && cc == 3 && prod_sign != add_sign {
                return (crate::fp_foundation::pure::canonical_nan::<E, M>(), 16);
            }
            let s = if prod_inf { prod_sign } else { add_sign };
            return (crate::fp_foundation::pure::infinity::<E, M>(s), 0);
        }
        // Finite product (exact) plus finite addend.
        let (ep, mp) = if ca == 0 || cb == 0 {
            (0, 0)
        } else {
            let (_ea, _ma, siga, ta) =
                crate::fp_foundation::pure::finite_parts::<E, M>(efa, fra);
            let (_eb, _mb, sigb, tb) =
                crate::fp_foundation::pure::finite_parts::<E, M>(efb, frb);
            let prod = siga.wrapping_mul(sigb);
            let bl = crate::fp_foundation::pure::bitlen(prod);
            let exp = ta.wrapping_add(tb).wrapping_add(bl).wrapping_sub(1);
            (exp, prod.wrapping_shl((128i32.wrapping_sub(bl)) as u32))
        };
        let (ec, mc) = if cc == 0 {
            (0, 0)
        } else {
            let (e, m, _s, _t) = crate::fp_foundation::pure::finite_parts::<E, M>(efc, frc);
            (e, m)
        };
        let zero_sign = if mp == 0 && mc == 0 && prod_sign == add_sign {
            prod_sign
        } else {
            rm == 2
        };
        let (sign, exp, mant, sticky) =
            add_signed(prod_sign, ep, mp, add_sign, ec, mc, zero_sign);
        crate::fp_foundation::pure::round_pack::<E, M>(sign, exp, mant, sticky, rm)
    }

    // ---------- concrete wrappers: H / F / D ----------

    pub fn f16_add(a: Bits<16>, b: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = add::<5, 10>(a.to_u64(), b.to_u64(), false, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_sub(a: Bits<16>, b: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = add::<5, 10>(a.to_u64(), b.to_u64(), true, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_mul(a: Bits<16>, b: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = mul::<5, 10>(a.to_u64(), b.to_u64(), rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_fmadd(a: Bits<16>, b: Bits<16>, c: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fma::<5, 10>(a.to_u64(), b.to_u64(), c.to_u64(), false, false, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_fmsub(a: Bits<16>, b: Bits<16>, c: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fma::<5, 10>(a.to_u64(), b.to_u64(), c.to_u64(), false, true, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_fnmsub(a: Bits<16>, b: Bits<16>, c: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fma::<5, 10>(a.to_u64(), b.to_u64(), c.to_u64(), true, false, rm);
        (Bits::<16>::from_u64(r), f)
    }
    pub fn f16_fnmadd(a: Bits<16>, b: Bits<16>, c: Bits<16>, rm: u32) -> (Bits<16>, u32) {
        let (r, f) = fma::<5, 10>(a.to_u64(), b.to_u64(), c.to_u64(), true, true, rm);
        (Bits::<16>::from_u64(r), f)
    }

    pub fn f32_add(a: Bits<32>, b: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = add::<8, 23>(a.to_u64(), b.to_u64(), false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_sub(a: Bits<32>, b: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = add::<8, 23>(a.to_u64(), b.to_u64(), true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_mul(a: Bits<32>, b: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = mul::<8, 23>(a.to_u64(), b.to_u64(), rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_fmadd(a: Bits<32>, b: Bits<32>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fma::<8, 23>(a.to_u64(), b.to_u64(), c.to_u64(), false, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_fmsub(a: Bits<32>, b: Bits<32>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fma::<8, 23>(a.to_u64(), b.to_u64(), c.to_u64(), false, true, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_fnmsub(a: Bits<32>, b: Bits<32>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fma::<8, 23>(a.to_u64(), b.to_u64(), c.to_u64(), true, false, rm);
        (Bits::<32>::from_u64(r), f)
    }
    pub fn f32_fnmadd(a: Bits<32>, b: Bits<32>, c: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        let (r, f) = fma::<8, 23>(a.to_u64(), b.to_u64(), c.to_u64(), true, true, rm);
        (Bits::<32>::from_u64(r), f)
    }

    pub fn f64_add(a: Bits<64>, b: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = add::<11, 52>(a.to_u64(), b.to_u64(), false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_sub(a: Bits<64>, b: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = add::<11, 52>(a.to_u64(), b.to_u64(), true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_mul(a: Bits<64>, b: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = mul::<11, 52>(a.to_u64(), b.to_u64(), rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_fmadd(a: Bits<64>, b: Bits<64>, c: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = fma::<11, 52>(a.to_u64(), b.to_u64(), c.to_u64(), false, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_fmsub(a: Bits<64>, b: Bits<64>, c: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = fma::<11, 52>(a.to_u64(), b.to_u64(), c.to_u64(), false, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_fnmsub(a: Bits<64>, b: Bits<64>, c: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = fma::<11, 52>(a.to_u64(), b.to_u64(), c.to_u64(), true, false, rm);
        (Bits::<64>::from_u64(r), f)
    }
    pub fn f64_fnmadd(a: Bits<64>, b: Bits<64>, c: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        let (r, f) = fma::<11, 52>(a.to_u64(), b.to_u64(), c.to_u64(), true, true, rm);
        (Bits::<64>::from_u64(r), f)
    }
}
