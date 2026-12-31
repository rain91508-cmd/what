//! FP divide / square-root unit (library tranche 13, stream D):
//! RISC-V `FDIV`/`FSQRT` for the F (binary32) and D (binary64)
//! formats, iterative radix-2 digit recurrence, exact fixed
//! latency, canonical NaN, all five RISC-V rounding modes,
//! `fflags` out. The user flagged FP div/sqrt as a Nova RISC-V
//! building block that must not be silently dropped when the
//! arithmetic census deferred it; this module is that block.
//!
//! # Source unit chosen, and why not the FPnew unit verbatim
//!
//! FPnew's div/sqrt is not in the FPnew tree as translatable
//! RTL. `fpnew_divsqrt_th_32.sv` (492 lines) and
//! `fpnew_divsqrt_th_64_multi.sv` (497 lines) are wrappers
//! (input/output pipeline registers, IDLE/BUSY/HOLD handshake
//! FSM, tag/mask/aux hold) around T-Head vendor cores
//! (`pa_fdsu_top`, E906; the C910 unit for THMULTI) that are
//! **not vendored in the census clone**
//! (`/Local/chenpeng/lib-census2/fpnew`, `e02e0ad`;
//! `vendor/opene906` / `vendor/openc910` carry only lock/hjson
//! files). Census sizes for the vendor cores are ~3,677 lines
//! (TH32, FP32 only) and ~7,236 lines (THMULTI, FP64+SIMD):
//! SRT digit recurrence with vendor-specific special-case
//! sideband (`special_sel`/`special_sign`), data-dependent
//! latency, and no in-tree testbench to judge a translation
//! against. Translating that core is therefore impractical
//! here: the source is absent, and even with it, a line
//! translation would import an opaque SRT selection table
//! whose only judge would be the same golden semantics used
//! below. The legacy PULP `fpu_div_sqrt_mvp` was rejected for
//! the census-documented reason (known 1-ulp/inexact rounding
//! defect, 3,370-line control module, no testbench): shape
//! source, not golden. HardFloat `DivSqrtRecFN_small`
//! (restoring recurrence, latency ~sigWidth+3, recoded format,
//! no output backpressure) is the shape reference for the
//! recurrence chosen here, not translated code.
//!
//! What is taken from FPnew is the *contract shape* of the
//! wrapper: two operands + rounding mode in, result + status
//! out, valid/ready on both sides, one operation in flight,
//! result held under downstream backpressure (the HOLD state),
//! `busy` indication. The datapath is an authored radix-2
//! restoring digit recurrence (one quotient/root bit per
//! cycle) with the same functional contract and an exact,
//! documented latency of our own (below). No upstream code is
//! translated in this file; interface conventions follow
//! FPnew (SHL-0.51, ETH Zurich / University of Bologna) and
//! semantics follow the RISC-V unprivileged ISA (F/D
//! extensions). This file is therefore MIT OR Apache-2.0 at
//! file level; no SHL-0.51 code is reproduced.
//!
//! # Interface
//!
//! `FpDivSqrtCL<W, EXP, MAN>` is generic over the IEEE format
//! (`W = 1 + EXP + MAN`, `MAN <= 52`, `W <= 64`); the aliases
//! `FpDivSqrt32CL` (F) and `FpDivSqrt64CL` (D) are the
//! intended instantiations. Operands and result are `Bits<W>`
//! at the boundary; there is no float storage anywhere.
//!
//! - `req(FpDivSqrtReq { op, rm, a, b })`: accept one
//!   operation. `op` is `FpDivSqrtOp::Div` (`a / b`) or
//!   `::Sqrt` (`sqrt(a)`; `b` ignored). `rm` is the RISC-V
//!   rounding-mode encoding in `Bits<3>` (`RM_RNE` 000,
//!   `RM_RTZ` 001, `RM_RDN` 010, `RM_RUP` 011, `RM_RMM` 100);
//!   the caller resolves `frm`/DYN (111) before issuing, as a
//!   decoder would. Reserved encodings (101/110/111) are
//!   defined to return the canonical NaN with NV rather than
//!   silently rounding some other way; they are unreachable
//!   from a conforming decoder (illegal instruction there).
//! - `deq() -> FpDivSqrtResp { result, fflags }`: take the
//!   result. Ready exactly when a result is held and not yet
//!   taken; the result is held indefinitely under
//!   backpressure, and no new `req` is accepted while a result
//!   is held (single outstanding operation, FPnew HOLD
//!   analogue).
//! - `busy() -> bool`: an operation is in flight or a result
//!   is held (true already in the `req` cycle).
//! - `resp_ready() -> bool`: `deq` would be ready.
//!
//! `fflags` is the RISC-V bit order in `Bits<5>`: NV=16,
//! DZ=8, OF=4, UF=2, NX=1 (FPnew `status_t` field order).
//!
//! # Latency contract (exact)
//!
//! Let the `req` be accepted in cycle N (the callee call
//! succeeds). `deq` is ready in cycle N + L where
//!
//! - finite nonzero operands taking the recurrence path:
//!   **L = MAN + 5** — F: **28 cycles**, D: **57 cycles**.
//!   Cycle N classifies/normalizes and loads the recurrence;
//!   cycles N+1 ..= N+MAN+4 produce one quotient/root bit
//!   each (hidden bit, MAN kept fraction bits, guard, round,
//!   sticky-position bit); the last iteration cycle rounds
//!   and presents the result. There is **no early
//!   termination** on this path: exact results (zero final
//!   remainder) take the full latency, so latency does not
//!   depend on operand values beyond the special-case split.
//! - special cases (any NaN/inf/zero operand, sqrt of a
//!   negative, reserved `rm`): **L = 2** (early-out; result
//!   computed the cycle after accept, presented through the
//!   registered response slot the cycle after that).
//!
//! Minimum `req`-to-`req` period is L + 1 cycles: `deq` in
//! cycle N+L, next `req` accepted in cycle N+L+1. A `req`
//! offered while busy or while a result is held is simply not
//! ready (valid/ready semantics; the caller holds it).
//!
//! # Semantics (RISC-V F/D)
//!
//! - Canonical NaN result (sign 0, quiet bit set, payload 0:
//!   `0x7fc0_0000` / `0x7ff8_0000_0000_0000`) for every NaN
//!   result, whatever the input payloads/signs. NV is raised
//!   for sNaN inputs, 0/0, inf/inf, and sqrt of a negative
//!   (including -inf); a qNaN input alone raises nothing.
//! - Finite nonzero / 0 = signed inf with DZ. 0 / finite =
//!   signed zero, exact. Finite / inf = signed zero, exact.
//!   Inf / finite = signed inf. `sqrt(+inf) = +inf`,
//!   `sqrt(+0) = +0`, `sqrt(-0) = -0`, all exact.
//! - Subnormal inputs are normalized exactly; subnormal
//!   results are produced with gradual underflow. UF follows
//!   RISC-V tininess-after-rounding: UF+NX when the rounded
//!   result is tiny (subnormal or zero) and inexact; a result
//!   that rounds up to the minimum normal raises NX only.
//! - Overflow: OF+NX, result inf or max-finite per rounding
//!   mode and sign (RNE/RMM: inf; RTZ: max-finite; RDN:
//!   -inf/+max-finite; RUP: -max-finite/+inf).
//! - NX exactly when the rounded result differs from the
//!   exact result. Correct rounding (round-to-nearest-even,
//!   toward-zero, down, up, nearest-ties-to-max-magnitude) is
//!   from exact guard/round/sticky: the recurrence produces
//!   guard and round bits exactly and sticky is
//!   (sticky-position bit OR final remainder nonzero), which
//!   is exact for both div (remainder of the scaled division)
//!   and sqrt (radicand minus root squared).
//!
//! # Recurrence
//!
//! Operands are normalized to significands in
//! `[2^MAN, 2^(MAN+1))` with unbiased exponents (subnormals
//! shifted up). Division pre-normalizes the dividend so the
//! quotient is in `[1, 2)`, then iterates the restoring
//! recurrence `rem = 2*rem; if rem >= divisor { rem -=
//! divisor; bit = 1 }` (leading digit 1 first). Sqrt makes
//! the exponent even (doubling the significand if needed),
//! then iterates the radix-2 digit recurrence over radicand
//! bit pairs: `rem = 4*rem + pair; trial = 4*root + 1; if
//! rem >= trial { rem -= trial; root = 2*root + 1 } else
//! { root = 2*root }`. Both share one rounding funnel
//! (`pure::fp_round`). One bit per cycle is deliberately the
//! simple, exactly-latencied point in the design space; a
//! radix-4 SRT step would halve latency at the cost of a
//! selection table and on-the-fly conversion, and can replace
//! the step function without changing the interface or the
//! funnel.
//!
//! # Ready class
//!
//! **P-class** with respect to the FPnew wrapper: functional
//! results and flags are exact, the valid/ready shape matches,
//! but the ready waveform and latency are this unit's own
//! (the vendor core's data-dependent SRT latency is neither
//! reproduced nor observable from the wrapper). Within its
//! own contract above the unit is exact (E-class behaviour
//! against the stated latency/handshake).
//!
//! # Equivalence judge
//!
//! No original RTL is available to replay against (above), so
//! the judge is golden semantics, stated honestly:
//!
//! 1. Directed vectors generated by an independent exact-
//!    rational Python model (`fractions.Fraction` for div,
//!    integer-sqrt bounds for sqrt; its own rounding funnel,
//!    overflow/underflow/flag rules) covering specials, all
//!    rounding modes, subnormal in/out, overflow boundary,
//!    ties, and known constants — embedded in
//!    `tests/fp_divsqrt.rs`.
//! 2. Randomized comparison (both formats, both ops, all
//!    modes, operand distributions biased to subnormals,
//!    boundary exponents, and specials) against an exact
//!    scaled-integer golden model in the test file (u128
//!    division / integer sqrt + separately written funnel),
//!    driving the pure setup/step recurrence directly, plus
//!    component-level runs through the Sim for handshake and
//!    latency.
//! 3. RNE cross-check against host IEEE `f32`/`f64` div/sqrt
//!    (correctly rounded on the test host) for random finite
//!    operands, canonicalizing NaN results.
//!
//! Formal equivalence against a small-format original was not
//! run: there is no original. The recurrence invariant
//! (remainder bounds, sticky exactness) is instead exercised
//! by the randomized golden comparison at full width.
//!
//! # Integration notes (stream C coordination)
//!
//! Naming follows the `fp_*` module convention
//! (`fp_divsqrt`, `FpDivSqrt*`, `pure::fp_classify`,
//! `pure::fp_round`). This stream is self-contained:
//! classify/normalize/round helpers live here and will
//! duplicate stream C's foundation helpers if it lands its
//! own; at integration, keep one copy (the funnel here is
//! div/sqrt-shaped: hidden-bit significand + guard/round/
//! sticky in, which an add/mul funnel may not match exactly).
//! NaN-boxing of F results in 64-bit registers is the
//! caller's job; this unit's F boundary is `Bits<32>`.

use ratchet::{cl_component, cl_impl, Bits, ClTrace, Next, Pending};

/// Rounding-mode encodings (RISC-V `frm` values).
pub const RM_RNE: Bits<3> = Bits::from_u64(0);
pub const RM_RTZ: Bits<3> = Bits::from_u64(1);
pub const RM_RDN: Bits<3> = Bits::from_u64(2);
pub const RM_RUP: Bits<3> = Bits::from_u64(3);
pub const RM_RMM: Bits<3> = Bits::from_u64(4);

/// `fflags` bit values (RISC-V order).
pub const FLAG_NX: u32 = 1;
pub const FLAG_UF: u32 = 2;
pub const FLAG_OF: u32 = 4;
pub const FLAG_DZ: u32 = 8;
pub const FLAG_NV: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub enum FpDivSqrtOp {
    Div,
    Sqrt,
}

/// One div/sqrt request. For `Sqrt`, `b` is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct FpDivSqrtReq<const W: usize> {
    pub op: FpDivSqrtOp,
    pub rm: Bits<3>,
    pub a: Bits<W>,
    pub b: Bits<W>,
}

impl<const W: usize> FpDivSqrtReq<W> {
    pub fn div(rm: Bits<3>, a: Bits<W>, b: Bits<W>) -> Self {
        FpDivSqrtReq {
            op: FpDivSqrtOp::Div,
            rm,
            a,
            b,
        }
    }
    pub fn sqrt(rm: Bits<3>, a: Bits<W>) -> Self {
        FpDivSqrtReq {
            op: FpDivSqrtOp::Sqrt,
            rm,
            a,
            b: Bits::ZERO,
        }
    }
}

/// Result bits plus RISC-V `fflags` (NV=16, DZ=8, OF=4, UF=2,
/// NX=1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct FpDivSqrtResp<const W: usize> {
    pub result: Bits<W>,
    pub fflags: Bits<5>,
}

/// Classification of one operand (FPnew `fp_info_t` shape,
/// minus boxing: this unit's boundary is unboxed `Bits<W>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct FpClass {
    pub sign: bool,
    pub exp_field: u32,
    pub man: u64,
    pub is_zero: bool,
    pub is_subnormal: bool,
    pub is_normal: bool,
    pub is_inf: bool,
    pub is_nan: bool,
    pub is_snan: bool,
}

/// Recurrence engine state. Plain fixed-size data; the
/// component holds it in a `#[state]`/`#[next]` pair, and
/// tests may drive `pure::fp_divsqrt_setup` /
/// `pure::fp_divsqrt_step` directly.
///
/// `phase`: 0 idle, 1 iterating, 2 done (result/flags valid).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct FpDivSqrtState {
    pub phase: u32,
    pub count: u32,
    pub is_sqrt: bool,
    pub sign: bool,
    pub exp: i32,
    pub rm: Bits<3>,
    pub rem: u64,
    pub quo: u64,
    pub divisor: u64,
    pub dvd: Bits<128>,
    pub result: u64,
    pub fflags: u32,
}

impl FpDivSqrtState {
    pub const IDLE: Self = FpDivSqrtState {
        phase: 0,
        count: 0,
        is_sqrt: false,
        sign: false,
        exp: 0,
        rm: Bits::ZERO,
        rem: 0,
        quo: 0,
        divisor: 0,
        dvd: Bits::ZERO,
        result: 0,
        fflags: 0,
    };
}

/// Recurrence-path latency in cycles from `req` accept to
/// `deq` ready, for a format with `MAN` mantissa bits
/// (special cases: 2 cycles). F: 28, D: 57.
pub const fn fp_divsqrt_latency(man: usize) -> u32 {
    man as u32 + 5
}

pub use pure::{
    f32_div, f32_sqrt, f64_div, f64_sqrt, fp_classify, fp_divsqrt_setup, fp_divsqrt_step,
    fp_round,
};

// Plain-integer arithmetic in the helpers is spelled wrapping_*:
// the driver rejects unchecked arithmetic in checked code, and the
// release compiler proves away the shift-overflow checks on these
// bounded shifts, leaving unchecked MIR. All values are bounded by
// the format parameters (MAN <= 52, W <= 64) and the recurrence
// invariants, so wrapping never actually wraps here.
#[ratchet::cl_pure]
pub mod pure {
    use super::{
        FpClass, FpDivSqrtOp, FpDivSqrtReq, FpDivSqrtResp, FpDivSqrtState, FLAG_DZ, FLAG_NV,
        FLAG_NX, FLAG_OF, FLAG_UF,
    };
    use ratchet::Bits;

    fn bias<const EXP: usize>() -> i32 {
        1i32.wrapping_shl((EXP as u32).wrapping_sub(1))
            .wrapping_sub(1)
    }

    fn canonical_nan<const W: usize, const EXP: usize, const MAN: usize>() -> u64 {
        (1u64.wrapping_shl(EXP as u32)
            .wrapping_sub(1)
            .wrapping_shl(MAN as u32))
            | 1u64.wrapping_shl((MAN as u32).wrapping_sub(1))
    }

    fn encode<const W: usize, const EXP: usize, const MAN: usize>(
        sign: bool,
        exp_field: u64,
        man: u64,
    ) -> u64 {
        let s = if sign {
            1u64.wrapping_shl((W as u32).wrapping_sub(1))
        } else {
            0
        };
        s | exp_field.wrapping_shl(MAN as u32) | man
    }

    /// Classify one operand. `W = 1 + EXP + MAN`, `W <= 64`.
    pub fn fp_classify<const W: usize, const EXP: usize, const MAN: usize>(
        x: Bits<W>,
    ) -> FpClass {
        let v = x.to_u64();
        let man = v & 1u64.wrapping_shl(MAN as u32).wrapping_sub(1);
        let exp_field = (v.wrapping_shr(MAN as u32)
            & 1u64.wrapping_shl(EXP as u32).wrapping_sub(1)) as u32;
        let exp_max = 1u32.wrapping_shl(EXP as u32).wrapping_sub(1);
        let is_nan = exp_field == exp_max && man != 0;
        FpClass {
            sign: v.wrapping_shr((W as u32).wrapping_sub(1)) & 1 == 1,
            exp_field,
            man,
            is_zero: exp_field == 0 && man == 0,
            is_subnormal: exp_field == 0 && man != 0,
            is_normal: exp_field != 0 && exp_field != exp_max,
            is_inf: exp_field == exp_max && man == 0,
            is_nan,
            is_snan: is_nan && man.wrapping_shr((MAN as u32).wrapping_sub(1)) & 1 == 0,
        }
    }

    /// Normalized significand in `[2^MAN, 2^(MAN+1))` and
    /// unbiased exponent, for a finite nonzero operand:
    /// value = (sig / 2^MAN) * 2^exp.
    fn normalize<const EXP: usize, const MAN: usize>(c: FpClass) -> (u64, i32) {
        if c.exp_field != 0 {
            (
                1u64.wrapping_shl(MAN as u32) | c.man,
                (c.exp_field as i32).wrapping_sub(bias::<EXP>()),
            )
        } else {
            let mut sig = c.man;
            let mut exp = 1i32.wrapping_sub(bias::<EXP>());
            while sig < 1u64.wrapping_shl(MAN as u32) {
                sig = sig.wrapping_shl(1);
                exp = exp.wrapping_sub(1);
            }
            (sig, exp)
        }
    }

    fn special(result: u64, fflags: u32) -> FpDivSqrtState {
        let mut st = FpDivSqrtState::IDLE;
        st.phase = 2;
        st.result = result;
        st.fflags = fflags;
        st
    }

    /// Rounding funnel shared by div and sqrt. `quo` is the
    /// truncated significand with hidden bit at position
    /// `MAN+3` (kept bits above, guard/round/sticky-position
    /// in the low 3 bits); `sticky` is the exact remainder
    /// contribution below the sticky-position bit. The exact
    /// magnitude is `(quo + frac) / 2^(MAN+3) * 2^exp` with
    /// `0 <= frac < 1`, `frac != 0` iff `sticky`.
    pub fn fp_round<const W: usize, const EXP: usize, const MAN: usize>(
        sign: bool,
        exp: i32,
        quo: u64,
        sticky: bool,
        rm: Bits<3>,
    ) -> FpDivSqrtResp<W> {
        let emin = 1i32.wrapping_sub(bias::<EXP>());
        let emax = bias::<EXP>();
        let rmv = rm.to_u64();
        // Shift right for subnormal results: kept precision
        // drops by (emin - exp) bits.
        let sh: i32 = if exp < emin {
            emin.wrapping_sub(exp)
        } else {
            0
        };
        let ts = sh.wrapping_add(3); // bits of quo below the kept field
        let kept: u64 = if ts >= 64 {
            0
        } else {
            quo.wrapping_shr(ts as u32)
        };
        let guard =
            ts.wrapping_sub(1) < 64 && quo.wrapping_shr(ts.wrapping_sub(1) as u32) & 1 == 1;
        let round =
            ts.wrapping_sub(2) < 64 && quo.wrapping_shr(ts.wrapping_sub(2) as u32) & 1 == 1;
        let sticky_low = if ts.wrapping_sub(2) >= 64 {
            quo != 0
        } else if ts.wrapping_sub(2) == 0 {
            false
        } else {
            quo & 1u64
                .wrapping_shl(ts.wrapping_sub(2) as u32)
                .wrapping_sub(1)
                != 0
        };
        let stick = sticky_low || sticky;
        let inexact = guard || round || stick;
        let inc = match rmv {
            0 => guard && (round || stick || kept & 1 == 1), // RNE
            1 => false,                                      // RTZ
            2 => sign && inexact,                            // RDN
            3 => !sign && inexact,                           // RUP
            _ => guard,                                      // RMM
        };
        let kept2 = if inc { kept.wrapping_add(1) } else { kept };
        let nx = if inexact { FLAG_NX } else { 0 };
        if exp > emax
            || (exp == emax && kept2 >= 1u64.wrapping_shl((MAN as u32).wrapping_add(1)))
        {
            // Overflow: inf or max-finite per mode and sign.
            let to_inf = match rmv {
                0 | 4 => true,
                1 => false,
                2 => sign,
                _ => !sign,
            };
            let result = if to_inf {
                encode::<W, EXP, MAN>(
                    sign,
                    1u64.wrapping_shl(EXP as u32).wrapping_sub(1),
                    0,
                )
            } else {
                encode::<W, EXP, MAN>(
                    sign,
                    1u64.wrapping_shl(EXP as u32).wrapping_sub(2),
                    1u64.wrapping_shl(MAN as u32).wrapping_sub(1),
                )
            };
            return FpDivSqrtResp {
                result: Bits::<W>::from_u64(result),
                fflags: Bits::<5>::from_u64((FLAG_OF | FLAG_NX) as u64),
            };
        }
        if exp < emin {
            if kept2 >= 1u64.wrapping_shl(MAN as u32) {
                // Rounded up to the minimum normal: not tiny
                // after rounding, so no UF.
                return FpDivSqrtResp {
                    result: Bits::<W>::from_u64(encode::<W, EXP, MAN>(sign, 1, 0)),
                    fflags: Bits::<5>::from_u64(nx as u64),
                };
            }
            let uf = if inexact { FLAG_UF } else { 0 };
            return FpDivSqrtResp {
                result: Bits::<W>::from_u64(encode::<W, EXP, MAN>(sign, 0, kept2)),
                fflags: Bits::<5>::from_u64((uf | nx) as u64),
            };
        }
        let (mut e, mut k) = (exp, kept2);
        if k >= 1u64.wrapping_shl((MAN as u32).wrapping_add(1)) {
            k = k.wrapping_shr(1);
            e = e.wrapping_add(1);
        }
        // e <= emax here: exp == emax with carry was overflow
        // above; exp < emax with carry lands at most at emax.
        FpDivSqrtResp {
            result: Bits::<W>::from_u64(encode::<W, EXP, MAN>(
                sign,
                e.wrapping_add(bias::<EXP>()) as u64,
                k.wrapping_sub(1u64.wrapping_shl(MAN as u32)),
            )),
            fflags: Bits::<5>::from_u64(nx as u64),
        }
    }

    /// Classify, resolve special cases, and load the
    /// recurrence. Returns phase 2 (done, early-out) for
    /// specials, phase 1 with `count = MAN + 4` otherwise.
    pub fn fp_divsqrt_setup<const W: usize, const EXP: usize, const MAN: usize>(
        req: FpDivSqrtReq<W>,
    ) -> FpDivSqrtState {
        let cnan = canonical_nan::<W, EXP, MAN>();
        if req.rm.to_u64() > 4 {
            return special(cnan, FLAG_NV);
        }
        let ca = fp_classify::<W, EXP, MAN>(req.a);
        match req.op {
            FpDivSqrtOp::Sqrt => {
                if ca.is_nan {
                    return special(cnan, if ca.is_snan { FLAG_NV } else { 0 });
                }
                if ca.sign && !ca.is_zero {
                    // Negative finite or -inf.
                    return special(cnan, FLAG_NV);
                }
                if ca.is_inf || ca.is_zero {
                    return special(req.a.to_u64(), 0);
                }
                let (mut sig, mut exp) = normalize::<EXP, MAN>(ca);
                if exp & 1 != 0 {
                    sig = sig.wrapping_shl(1);
                    exp = exp.wrapping_sub(1);
                }
                // Radicand V = sig << (MAN+6); root quo =
                // floor(sqrt(V)) has MAN+4 bits, hidden at
                // MAN+3. Align V to the top of the 128-bit
                // shift register; pairs are consumed MSB-first.
                let v = (sig as u128).wrapping_shl((MAN as u32).wrapping_add(6));
                let dvd = Bits::<128>::from_u128(
                    v.wrapping_shl(120u32.wrapping_sub((MAN as u32).wrapping_mul(2))),
                );
                let mut st = FpDivSqrtState::IDLE;
                st.phase = 1;
                st.count = (MAN as u32).wrapping_add(4);
                st.is_sqrt = true;
                st.sign = ca.sign;
                st.exp = exp.wrapping_div(2);
                st.rm = req.rm;
                st.dvd = dvd;
                st
            }
            FpDivSqrtOp::Div => {
                let cb = fp_classify::<W, EXP, MAN>(req.b);
                if ca.is_nan || cb.is_nan {
                    let nv = if ca.is_snan || cb.is_snan {
                        FLAG_NV
                    } else {
                        0
                    };
                    return special(cnan, nv);
                }
                let sign = ca.sign != cb.sign;
                if ca.is_inf && cb.is_inf {
                    return special(cnan, FLAG_NV);
                }
                if ca.is_zero && cb.is_zero {
                    return special(cnan, FLAG_NV);
                }
                if ca.is_inf {
                    return special(
                        encode::<W, EXP, MAN>(
                            sign,
                            1u64.wrapping_shl(EXP as u32).wrapping_sub(1),
                            0,
                        ),
                        0,
                    );
                }
                if cb.is_inf || ca.is_zero {
                    return special(encode::<W, EXP, MAN>(sign, 0, 0), 0);
                }
                if cb.is_zero {
                    return special(
                        encode::<W, EXP, MAN>(
                            sign,
                            1u64.wrapping_shl(EXP as u32).wrapping_sub(1),
                            0,
                        ),
                        FLAG_DZ,
                    );
                }
                let (mut sig_a, ea) = normalize::<EXP, MAN>(ca);
                let (sig_b, eb) = normalize::<EXP, MAN>(cb);
                let mut exp = ea.wrapping_sub(eb);
                if sig_a < sig_b {
                    sig_a = sig_a.wrapping_shl(1);
                    exp = exp.wrapping_sub(1);
                }
                // Quotient in [1, 2); leading digit is 1.
                let mut st = FpDivSqrtState::IDLE;
                st.phase = 1;
                st.count = (MAN as u32).wrapping_add(4);
                st.is_sqrt = false;
                st.sign = sign;
                st.exp = exp;
                st.rm = req.rm;
                st.rem = sig_a;
                st.divisor = sig_b;
                st
            }
        }
    }

    /// One recurrence cycle. Phase 1 -> phase 1, or phase 2
    /// with result/flags filled on the last iteration. Other
    /// phases are returned unchanged.
    pub fn fp_divsqrt_step<const W: usize, const EXP: usize, const MAN: usize>(
        st: FpDivSqrtState,
    ) -> FpDivSqrtState {
        let mut s = st;
        if s.phase != 1 {
            return s;
        }
        if s.is_sqrt {
            let pair = (s.dvd >> 126usize).to_u64();
            s.dvd = s.dvd << 2usize;
            s.rem = s.rem.wrapping_shl(2) | pair;
            let trial = s.quo.wrapping_shl(2) | 1;
            if s.rem >= trial {
                s.rem = s.rem.wrapping_sub(trial);
                s.quo = s.quo.wrapping_shl(1) | 1;
            } else {
                s.quo = s.quo.wrapping_shl(1);
            }
        } else if s.count == (MAN as u32).wrapping_add(4) {
            // Leading quotient digit (quotient in [1, 2)).
            s.rem = s.rem.wrapping_sub(s.divisor);
            s.quo = 1;
        } else {
            s.rem = s.rem.wrapping_shl(1);
            if s.rem >= s.divisor {
                s.rem = s.rem.wrapping_sub(s.divisor);
                s.quo = s.quo.wrapping_shl(1) | 1;
            } else {
                s.quo = s.quo.wrapping_shl(1);
            }
        }
        s.count = s.count.wrapping_sub(1);
        if s.count == 0 {
            let resp = fp_round::<W, EXP, MAN>(s.sign, s.exp, s.quo, s.rem != 0, s.rm);
            s.result = resp.result.to_u64();
            s.fflags = resp.fflags.to_u64() as u32;
            s.phase = 2;
        }
        s
    }

    pub fn fp_divsqrt_idle() -> FpDivSqrtState {
        FpDivSqrtState::IDLE
    }

    // ---------- combinational div/sqrt (float phase part A) ----------
    //
    // Single-cycle pure helpers with the same semantics as the
    // iterative unit above: same classification, normalization,
    // canonical NaN, reserved-`rm` behaviour (canonical NaN + NV),
    // and the same `fp_round` funnel fed with a truncated
    // significand (hidden bit at `MAN+3`) plus exact sticky. The
    // only difference is how the truncated significand is
    // produced: one exact `u128` division (div) or integer
    // square root (sqrt) instead of the digit recurrence, so
    // results and flags are bit-identical to `FpDivSqrtCL` for
    // every input and rounding mode. `rm` is the RISC-V encoding
    // as `u32` (0 RNE, 1 RTZ, 2 RDN, 3 RUP, 4 RMM), matching the
    // `fp_addmul` combinational helpers; flags are the RISC-V
    // `fflags` bit order in `u32` (NV=16, DZ=8, OF=4, UF=2, NX=1).

    /// Exact integer square root `floor(sqrt(v))`, given that
    /// the root is `< 2^(top_bit+1)`. Bit-by-bit trial: each
    /// candidate bit is kept iff the squared trial still fits
    /// under `v`. Callers bound `v < 2^112`, so the trial square
    /// never wraps.
    fn isqrt_u128(v: u128, top_bit: u32) -> u128 {
        let mut root = 0u128;
        let mut bit = 1u128.wrapping_shl(top_bit);
        while bit != 0 {
            let trial = root | bit;
            if trial.wrapping_mul(trial) <= v {
                root = trial;
            }
            bit = bit.wrapping_shr(1);
        }
        root
    }

    /// Combinational FDIV core, generic over the format.
    fn div_comb<const W: usize, const EXP: usize, const MAN: usize>(
        a: Bits<W>,
        b: Bits<W>,
        rm: u32,
    ) -> (Bits<W>, u32) {
        let cnan = canonical_nan::<W, EXP, MAN>();
        if rm > 4 {
            return (Bits::<W>::from_u64(cnan), FLAG_NV);
        }
        let ca = fp_classify::<W, EXP, MAN>(a);
        let cb = fp_classify::<W, EXP, MAN>(b);
        if ca.is_nan || cb.is_nan {
            let nv = if ca.is_snan || cb.is_snan {
                FLAG_NV
            } else {
                0
            };
            return (Bits::<W>::from_u64(cnan), nv);
        }
        let sign = ca.sign != cb.sign;
        let exp_max = 1u64.wrapping_shl(EXP as u32).wrapping_sub(1);
        if (ca.is_inf && cb.is_inf) || (ca.is_zero && cb.is_zero) {
            return (Bits::<W>::from_u64(cnan), FLAG_NV);
        }
        if ca.is_inf {
            return (
                Bits::<W>::from_u64(encode::<W, EXP, MAN>(sign, exp_max, 0)),
                0,
            );
        }
        if cb.is_inf || ca.is_zero {
            return (Bits::<W>::from_u64(encode::<W, EXP, MAN>(sign, 0, 0)), 0);
        }
        if cb.is_zero {
            return (
                Bits::<W>::from_u64(encode::<W, EXP, MAN>(sign, exp_max, 0)),
                FLAG_DZ,
            );
        }
        let (mut sig_a, ea) = normalize::<EXP, MAN>(ca);
        let (sig_b, eb) = normalize::<EXP, MAN>(cb);
        let mut exp = ea.wrapping_sub(eb);
        if sig_a < sig_b {
            sig_a = sig_a.wrapping_shl(1);
            exp = exp.wrapping_sub(1);
        }
        // Quotient significand in [1, 2). Scale the dividend by
        // 2^(126-MAN): sig_a < 2^(MAN+2) after the adjustment
        // above, so the scaled dividend fits u128, and
        // q = floor(sig_a * 2^(126-MAN) / sig_b) has exactly
        // 127-MAN bits (>= MAN+4 for MAN <= 61). The funnel
        // wants the top MAN+4 bits; everything below them, plus
        // the division remainder, is exact sticky.
        let sh = 126u32.wrapping_sub(MAN as u32);
        let num = (sig_a as u128).wrapping_shl(sh);
        let q = num.wrapping_div(sig_b as u128);
        let r = num.wrapping_rem(sig_b as u128);
        let drop = 123u32.wrapping_sub((MAN as u32).wrapping_mul(2));
        let quo = q.wrapping_shr(drop) as u64;
        let sticky = r != 0
            || q & 1u128.wrapping_shl(drop).wrapping_sub(1) != 0;
        let resp = fp_round::<W, EXP, MAN>(
            sign,
            exp,
            quo,
            sticky,
            Bits::<3>::from_u64(rm as u64),
        );
        (resp.result, resp.fflags.to_u64() as u32)
    }

    /// Combinational FSQRT core, generic over the format.
    fn sqrt_comb<const W: usize, const EXP: usize, const MAN: usize>(
        a: Bits<W>,
        rm: u32,
    ) -> (Bits<W>, u32) {
        let cnan = canonical_nan::<W, EXP, MAN>();
        if rm > 4 {
            return (Bits::<W>::from_u64(cnan), FLAG_NV);
        }
        let ca = fp_classify::<W, EXP, MAN>(a);
        if ca.is_nan {
            return (
                Bits::<W>::from_u64(cnan),
                if ca.is_snan { FLAG_NV } else { 0 },
            );
        }
        if ca.sign && !ca.is_zero {
            // Negative finite or -inf.
            return (Bits::<W>::from_u64(cnan), FLAG_NV);
        }
        if ca.is_inf || ca.is_zero {
            // +inf, +0, -0: exact, sign preserved.
            return (a, 0);
        }
        let (mut sig, mut exp) = normalize::<EXP, MAN>(ca);
        if exp & 1 != 0 {
            sig = sig.wrapping_shl(1);
            exp = exp.wrapping_sub(1);
        }
        // Radicand V = sig << (MAN+6) (< 2^112); its integer
        // root is the truncated significand with hidden bit at
        // MAN+3, and V - root^2 != 0 is exact sticky. Same
        // radicand the recurrence consumes bit-pair by bit-pair.
        let v = (sig as u128).wrapping_shl((MAN as u32).wrapping_add(6));
        let root = isqrt_u128(v, (MAN as u32).wrapping_add(3));
        let sticky = root.wrapping_mul(root) != v;
        let resp = fp_round::<W, EXP, MAN>(
            ca.sign,
            exp.wrapping_div(2),
            root as u64,
            sticky,
            Bits::<3>::from_u64(rm as u64),
        );
        (resp.result, resp.fflags.to_u64() as u32)
    }

    /// FDIV.S combinational: `(result, fflags)`.
    pub fn f32_div(a: Bits<32>, b: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        div_comb::<32, 8, 23>(a, b, rm)
    }

    /// FDIV.D combinational: `(result, fflags)`.
    pub fn f64_div(a: Bits<64>, b: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        div_comb::<64, 11, 52>(a, b, rm)
    }

    /// FSQRT.S combinational: `(result, fflags)`.
    pub fn f32_sqrt(a: Bits<32>, rm: u32) -> (Bits<32>, u32) {
        sqrt_comb::<32, 8, 23>(a, rm)
    }

    /// FSQRT.D combinational: `(result, fflags)`.
    pub fn f64_sqrt(a: Bits<64>, rm: u32) -> (Bits<64>, u32) {
        sqrt_comb::<64, 11, 52>(a, rm)
    }
}

/// Iterative FP div/sqrt unit; see module documentation for
/// the latency and handshake contract.
#[cl_component(synth)]
pub struct FpDivSqrtCL<const W: usize, const EXP: usize, const MAN: usize> {
    #[state(default = FpDivSqrtState::IDLE)]
    pub eng: FpDivSqrtState,
    #[next]
    pub eng_next: Next<FpDivSqrtState>,
    #[pending(vis = bypass)]
    pub req_slot: Pending<FpDivSqrtReq<W>>,
    #[pending(vis = pipe)]
    pub resp_slot: Pending<FpDivSqrtResp<W>>,
    #[pending(vis = pipe)]
    pub taken: Pending<()>,
}

/// F format (binary32): recurrence latency 28 cycles.
pub type FpDivSqrt32CL = FpDivSqrtCL<32, 8, 23>;
/// D format (binary64): recurrence latency 57 cycles.
pub type FpDivSqrt64CL = FpDivSqrtCL<64, 11, 52>;

impl<const W: usize, const EXP: usize, const MAN: usize> FpDivSqrtCL<W, EXP, MAN> {
    pub fn construct() -> Self {
        assert!(W == 1 + EXP + MAN, "FpDivSqrtCL: W must be 1 + EXP + MAN");
        assert!(MAN >= 2 && MAN <= 52, "FpDivSqrtCL: MAN must be 2..=52");
        assert!(EXP >= 2 && W <= 64, "FpDivSqrtCL: EXP >= 2, W <= 64");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const W: usize, const EXP: usize, const MAN: usize> FpDivSqrtCL<W, EXP, MAN> {
    /// Accept one operation; ready only when idle and no
    /// result is held.
    #[callee(rdy = self.eng.phase == 0 && !self.resp_slot.valid(), vis = bypass)]
    pub fn req(&mut self, r: FpDivSqrtReq<W>) {
        self.req_slot.set(r);
    }

    /// Take the held result.
    #[callee(rdy = self.resp_slot.valid() && !self.taken.valid())]
    pub fn deq(&mut self) -> FpDivSqrtResp<W> {
        self.taken.set(());
        self.resp_slot.peek()
    }

    /// `deq` would be ready.
    #[callee]
    pub fn resp_ready(&self) -> bool {
        self.resp_slot.valid() && !self.taken.valid()
    }

    /// Operation in flight or result held (true already in
    /// the `req` cycle).
    #[callee]
    pub fn busy(&self) -> bool {
        self.eng.phase != 0 || self.req_slot.valid() || self.resp_slot.valid()
    }

    #[once]
    pub fn up_engine(&mut self) {
        if self.eng.phase == 2 {
            // Special-case early-out: present the result.
            self.resp_slot.set(FpDivSqrtResp {
                result: Bits::<W>::from_u64(self.eng.result),
                fflags: Bits::<5>::from_u64(self.eng.fflags as u64),
            });
            self.eng_next.set(pure::fp_divsqrt_idle());
        } else if self.eng.phase == 1 {
            let st = pure::fp_divsqrt_step::<W, EXP, MAN>(self.eng);
            if st.phase == 2 {
                self.resp_slot.set(FpDivSqrtResp {
                    result: Bits::<W>::from_u64(st.result),
                    fflags: Bits::<5>::from_u64(st.fflags as u64),
                });
                self.eng_next.set(pure::fp_divsqrt_idle());
            } else {
                self.eng_next.set(st);
            }
        } else if self.req_slot.valid() {
            let r = self.req_slot.consume();
            self.eng_next.set(pure::fp_divsqrt_setup::<W, EXP, MAN>(r));
        }
    }

    #[commit]
    pub fn up_clear(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
            self.resp_slot.consume();
        }
    }
}
