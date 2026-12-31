//! Posit arithmetic: decode/encode, add/subtract/multiply,
//! and quire fused-dot-product accumulation for
//! `posit<N, es>` with `N` in `4..=32` (standard formats
//! posit8/es0, posit16/es1, posit32/es2) and a quire
//! accumulator component.
//!
//! # Attribution / license
//!
//! Authored from the posit standard (Gustafson & Yonemoto,
//! "Beating Floating Point at its own Game", and the Posit
//! Standard 2022) with SoftPosit (BSD-3-Clause, A*STAR) as
//! the reference golden for conventions and test vectors.
//! No RTL was transliterated: the permissive-RTL census
//! found only PACoGen (BSD-3, pre-standard `es` defaults)
//! clean, and the remaining posit RTL copyleft/research
//! (PERCIVAL/FloPoCo), which was not used (arithmetic
//! census 3, stream C). File-level license: BSD-3-Clause;
//! not covered by a blanket MIT grant.
//!
//! Redistribution and use in source and binary forms, with
//! or without modification, are permitted provided that
//! the following conditions are met: redistributions of
//! source code must retain this notice; redistributions in
//! binary form must reproduce this notice in the
//! documentation; neither the name of the copyright holder
//! nor the names of contributors may be used to endorse
//! products derived from this software without specific
//! prior written permission. THIS SOFTWARE IS PROVIDED
//! "AS IS", WITHOUT WARRANTY OF ANY KIND.
//!
//! # Format and tapered precision
//!
//! A posit code is sign, regime (a run of identical bits
//! plus terminator), `es` exponent bits, then fraction
//! bits, with negative values stored as the two's
//! complement of the positive code. The regime value `k`
//! scales by `useed = 2^(2^es)`; the value is
//! `(-1)^sign * useed^k * 2^e * (1.fraction)`. The only
//! special values are zero (`0...0`) and NaR (`10...0`,
//! "not a real"); there is no infinity and no negative
//! zero. Fraction width tapers with `|k|`: it is maximal
//! near 1.0 and shrinks to zero at the extremes, so
//! precision is highest where values are near 1 and the
//! spacing grows geometrically toward `maxpos`/`minpos`:
//!
//! | format      | max frac bits | maxpos   | minpos   | quire |
//! |-------------|---------------|----------|----------|-------|
//! | posit8, es0 | 5             | 2^6      | 2^-6     | 32b   |
//! | posit16, es1| 12            | 2^28     | 2^-28    | 128b  |
//! | posit32, es2| 27            | 2^120    | 2^-120   | 512b  |
//!
//! (`maxpos = useed^(N-2)` exactly; the next code below
//! it is already a factor of about `useed` smaller — the
//! taper is coarse at the extremes by design.)
//!
//! # Rounding contract
//!
//! Add/subtract/multiply and quire-to-posit conversion
//! compute the exact result and round once by
//! round-to-nearest-even on the infinite posit bit
//! pattern (guard/sticky), the posit-standard / SoftPosit
//! definition. Note this is not nearest-value rounding at
//! regime boundaries, where spacing jumps by `useed`:
//! posit16 `minpos + minpos` rounds up to code 2
//! (`2^-26`) although the exact `2^-27` is nearer code 1
//! (`2^-28`). Overflow saturates to
//! `maxpos`/`-maxpos` (never NaR, never infinity); a
//! nonzero exact result never rounds to zero — underflow
//! saturates to `minpos`/`-minpos`. NaR propagates: any
//! operation with a NaR operand returns NaR. These are
//! the posit-standard / SoftPosit conventions, verified
//! against SoftPosit vectors in `tests/posit.rs`.
//!
//! `es` is a runtime parameter (`0..=4`, asserted) so one
//! datapath serves standard and non-standard formats;
//! `N` is a const generic. The named wrappers
//! (`posit8_add`, `posit16_mul`, `posit32_add`, ...) pin
//! the standard `(N, es)` pairs.
//!
//! # Quire contract
//!
//! The quire is an exact two's-complement fixed-point
//! accumulator `Bits<Q>` (`Q <= 512`) holding
//! `integer * 2^-P` with `P = 2*(N-2)*2^es`, so the
//! smallest product `minpos^2 = 2^-P` is exactly one quire
//! ulp and the standard triples `(8,0,32)`, `(16,1,128)`,
//! `(32,2,512)` match SoftPosit's quire8/16/32 scaling.
//! `quire_fdp_add` adds the exact product `a*b` (no
//! rounding at any point); accumulation is exact until
//! the integer range is exhausted, where it wraps modulo
//! `2^Q` (the caller owns capacity: the standard triples
//! leave 6/14/30 bits of accumulation headroom above
//! `maxpos^2`). A NaR operand, or a quire already holding
//! the NaR pattern (sign bit only, `10...0`), makes the
//! quire NaR and it stays NaR until cleared;
//! `quire_to_posit` of the NaR pattern is NaR.
//! `QuireAccCL` is the synth component form: one fused
//! dot-product accumulate (or clear) per accepted issue,
//! with combinational readout of the quire and its
//! rounded posit value.
//!
//! # Equivalence judge
//!
//! `tests/posit.rs`: exact-rational oracle (decode to
//! scaled integers, compute exactly, round once by
//! nearest-code search) exhaustive over all posit8 operand
//! pairs for add/sub/mul at es=0 and es=1, randomized and
//! directed at posit16/32 and non-standard `es`;
//! decode/encode round-trip exhaustive at posit8/16;
//! SoftPosit (BSD-3) golden vectors for posit8/16/32
//! add/sub/mul (directed cross-product plus randomized)
//! and quire dot-product sequences; quire exactness
//! against an `i128`/limb golden including cancellation
//! and capacity wrap. `tests/posit_formal/` holds a
//! SystemVerilog twin of posit8 add/mul checked by yosys
//! SAT against a behavioral exact fixed-point form
//! (add PASS; mul solver-bound, opt-in in run.sh).

use ratchet::{cl_component, cl_impl, Bits, ClTrace, Pending};

pub use pure::{
    posit16_add, posit16_mul, posit16_sub, posit32_add, posit32_mul, posit32_sub, posit8_add,
    posit8_mul, posit8_sub, posit_add, posit_decode, posit_encode, posit_is_nar, posit_is_zero,
    posit_maxpos, posit_minpos, posit_mul, posit_nar, posit_neg, posit_sub, posit_to_quire,
    quire16_fdp_add, quire16_fdp_sub, quire16_to_posit16, quire32_fdp_add, quire32_fdp_sub,
    quire32_to_posit32, quire8_fdp_add, quire8_fdp_sub, quire8_to_posit8, quire_fdp_add,
    quire_fdp_sub, quire_is_nar, quire_point, quire_to_posit,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    fn check_format<const N: usize>(es: u32) {
        assert!(N >= 4 && N <= 32);
        assert!(es <= 4);
    }

    fn mask<const N: usize>() -> u64 {
        if N >= 64 {
            !0u64
        } else {
            1u64.wrapping_shl(N as u32).wrapping_sub(1)
        }
    }

    /// The NaR code `10...0`.
    pub fn posit_nar<const N: usize>() -> Bits<N> {
        Bits::<N>::from_u64(1u64.wrapping_shl((N - 1) as u32))
    }

    /// The largest finite posit code `01...1`
    /// (`useed^(N-2)`).
    pub fn posit_maxpos<const N: usize>() -> Bits<N> {
        Bits::<N>::from_u64(mask::<N>().wrapping_shr(1))
    }

    /// The smallest positive posit code `0...01`
    /// (`useed^-(N-2)`).
    pub fn posit_minpos<const N: usize>() -> Bits<N> {
        Bits::<N>::from_u64(1)
    }

    /// True iff the code is NaR.
    pub fn posit_is_nar<const N: usize>(a: Bits<N>) -> bool {
        a.to_u64() == 1u64.wrapping_shl((N - 1) as u32)
    }

    /// True iff the code is zero.
    pub fn posit_is_zero<const N: usize>(a: Bits<N>) -> bool {
        a.to_u64() == 0
    }

    /// Negation: two's complement of the code. NaR and
    /// zero negate to themselves.
    pub fn posit_neg<const N: usize>(a: Bits<N>) -> Bits<N> {
        Bits::<N>::from_u64(a.to_u64().wrapping_neg() & mask::<N>())
    }

    /// Decode a posit code to
    /// `(neg, significand, exponent, is_nar, is_zero)` with
    /// value `(-1)^neg * significand * 2^exponent`. The
    /// significand includes the hidden bit
    /// (`significand >= 1` for nonzero finite values) and
    /// is not normalized: its width is one plus the
    /// fraction-bit count the regime left room for, which
    /// is exactly the tapered-precision statement. For
    /// zero and NaR the significand/exponent are 0.
    pub fn posit_decode<const N: usize>(a: Bits<N>, es: u32) -> (bool, u64, i32, bool, bool) {
        check_format::<N>(es);
        let code = a.to_u64() & mask::<N>();
        if code == 0 {
            return (false, 0, 0, false, true);
        }
        if code == 1u64.wrapping_shl((N - 1) as u32) {
            return (true, 0, 0, true, false);
        }
        let neg = code.wrapping_shr((N - 1) as u32) & 1 != 0;
        let mag = if neg {
            code.wrapping_neg() & mask::<N>()
        } else {
            code
        };
        // Regime: run of identical bits below the sign.
        let r = mag.wrapping_shr((N - 2) as u32) & 1;
        let mut run = 0usize;
        let mut pos = N - 2;
        loop {
            if mag.wrapping_shr(pos as u32) & 1 != r {
                break;
            }
            run = run.wrapping_add(1);
            if pos == 0 {
                break;
            }
            pos = pos.wrapping_sub(1);
        }
        // run = regime run length m. If the run consumed
        // every bit below the sign (maxpos), there is no
        // terminator and no exponent/fraction.
        let (k, rem_bits) = if run == N - 1 {
            ((N - 2) as i32, 0usize)
        } else if r == 1 {
            ((run as i32).wrapping_sub(1), N - 2 - run)
        } else {
            ((run as i32).wrapping_neg(), N - 2 - run)
        };
        let esz = es as usize;
        let (e, frac_bits, frac) = if rem_bits >= esz {
            let fb = rem_bits - esz;
            let e = if esz == 0 {
                0
            } else {
                (mag.wrapping_shr(fb as u32) & 1u64.wrapping_shl(esz as u32).wrapping_sub(1)) as i32
            };
            let frac = if fb == 0 {
                0
            } else {
                mag & 1u64.wrapping_shl(fb as u32).wrapping_sub(1)
            };
            (e, fb, frac)
        } else {
            // Exponent field truncated by the regime: the
            // present bits are its high bits.
            let e = (mag & 1u64.wrapping_shl(rem_bits as u32).wrapping_sub(1))
                .wrapping_shl((esz - rem_bits) as u32) as i32;
            (e, 0usize, 0u64)
        };
        let sig = 1u64.wrapping_shl(frac_bits as u32) | frac;
        let exp = k
            .wrapping_mul(1i32.wrapping_shl(es))
            .wrapping_add(e)
            .wrapping_sub(frac_bits as i32);
        (neg, sig, exp, false, false)
    }

    /// Bit `p` of the infinite positive posit pattern for
    /// regime `k`, exponent `e`, and significand `sig`
    /// (value `sig * 2^exp`, `sig` msb at position `msb`).
    /// Pattern layout: sign, regime, exponent, fraction,
    /// then zeros. Generating the pattern literally is
    /// what makes tapered truncation (regime eating into
    /// the exponent/fraction fields) fall out of the
    /// rounding step instead of needing case analysis.
    fn pattern_bit(p: i32, k: i32, e: i32, es: u32, sig: Bits<512>, msb: i32) -> bool {
        if p == 0 {
            return false;
        }
        let regime_len = if k >= 0 {
            k.wrapping_add(2)
        } else {
            k.wrapping_neg().wrapping_add(1)
        };
        if p < 1i32.wrapping_add(regime_len) {
            if k >= 0 {
                // k+1 ones, then a zero terminator.
                p <= k.wrapping_add(1)
            } else {
                // -k zeros, then a one terminator.
                p == k.wrapping_neg().wrapping_add(1)
            }
        } else if p < 1i32.wrapping_add(regime_len).wrapping_add(es as i32) {
            let idx = p.wrapping_sub(1).wrapping_sub(regime_len);
            e.wrapping_shr((es as i32).wrapping_sub(1).wrapping_sub(idx) as u32) & 1 != 0
        } else {
            let fidx = p
                .wrapping_sub(1)
                .wrapping_sub(regime_len)
                .wrapping_sub(es as i32);
            // Fraction bit fidx is significand bit msb-1-fidx.
            let sbit = msb.wrapping_sub(1).wrapping_sub(fidx);
            sbit >= 0 && sig.get(sbit as usize)
        }
    }


    /// Sticky bit of the infinite posit pattern strictly
    /// beyond the guard position: any `pattern_bit(p)` for
    /// `p` in `[n + 1, n + 600)`, in closed form by pattern
    /// region (regime / exponent / fraction). The literal
    /// 600-iteration scan unrolls to a module Verilator
    /// cannot lint (gate-optimization memory blowup on the
    /// 4 MB QuireAccCL emission); this is the same predicate
    /// evaluated by region. Fraction bits end by pattern
    /// position `1 + regime + es + msb`; a longer regime is
    /// all-ones/all-zeros there and saturation / minpos in
    /// `encode_wide` decides, exactly as the scan bound did.
    fn pattern_sticky(
        n: i32,
        k: i32,
        e: i32,
        es: u32,
        sig: Bits<512>,
        msb: i32,
        sticky: bool,
    ) -> bool {
        if sticky {
            return true;
        }
        let lo = n as i64 + 1;
        let hi = n as i64 + 599;
        let regime_len: i64 = if k >= 0 {
            k as i64 + 2
        } else {
            (k as i64).wrapping_neg() + 1
        };
        // Regime region: p in [1, regime_len]. For k >= 0
        // the ones run to p = k + 1; for k < 0 the single
        // terminator one is at p = regime_len.
        if k >= 0 {
            if lo <= k as i64 + 1 {
                return true;
            }
        } else if lo <= regime_len && regime_len <= hi {
            return true;
        }
        // Exponent region: p in [1 + regime_len,
        // regime_len + es], bit e[es - 1 - (p - 1 -
        // regime_len)].
        let exp_lo = 1 + regime_len;
        let exp_hi = regime_len + es as i64;
        let a = if lo > exp_lo { lo } else { exp_lo };
        let b = if hi < exp_hi { hi } else { exp_hi };
        if a <= b {
            let bit_lo = es as i64 - 1 - (b - 1 - regime_len);
            let bit_hi = es as i64 - 1 - (a - 1 - regime_len);
            let mask = (1i64.wrapping_shl((bit_hi + 1) as u32) - 1)
                ^ (1i64.wrapping_shl(bit_lo as u32) - 1);
            if e as i64 & mask != 0 {
                return true;
            }
        }
        // Fraction region: p >= 1 + regime_len + es, bit
        // sig[msb + regime_len + es - p] (sbit >= 0).
        let frac_lo = 1 + regime_len + es as i64;
        let a = if lo > frac_lo { lo } else { frac_lo };
        let frac_hi = msb as i64 + regime_len + es as i64;
        let b = if hi < frac_hi { hi } else { frac_hi };
        if a <= b {
            let sbit_hi = frac_hi - a;
            let sbit_lo = frac_hi - b;
            let s_lo = if sbit_lo > 0 { sbit_lo } else { 0 };
            let s_hi = if sbit_hi < 511 { sbit_hi } else { 511 };
            if s_lo <= s_hi {
                let window =
                    (sig << ((511 - s_hi) as usize)) >> ((511 - s_hi + s_lo) as usize);
                if !window.is_zero() {
                    return true;
                }
            }
        }
        false
    }

    /// Encode `(neg, sig, exp, sticky)` — value
    /// `(-1)^neg * (sig + eps) * 2^exp` with
    /// `0 <= eps < 1` present iff `sticky` — to a posit
    /// code by round-to-nearest-even on the infinite
    /// posit bit pattern (guard/sticky), saturating to
    /// maxpos and never rounding a nonzero value to zero.
    /// `sig` must be nonzero; `sticky` is only used as
    /// rounding sticky (callers keep it below the guard
    /// position, see `posit_add`).
    ///
    /// Pattern rounding is the posit-standard /
    /// SoftPosit definition, and it is not identical to
    /// nearest-value rounding: spacing changes by a
    /// factor of `useed` across a regime boundary, so
    /// e.g. posit16 `minpos + minpos` (exact `2^-27`,
    /// between codes `2^-28` and `2^-26`) rounds up to
    /// code 2 even though `2^-28` is the nearer value.
    /// This matches SoftPosit bit-for-bit; see the
    /// module contract.
    fn encode_wide<const N: usize>(
        neg: bool,
        sig: Bits<512>,
        exp: i32,
        sticky: bool,
        es: u32,
    ) -> Bits<N> {
        check_format::<N>(es);
        let mut msb = 511i32;
        while msb > 0 && !sig.get(msb as usize) {
            msb = msb.wrapping_sub(1);
        }
        // Value in [2^big_e, 2^(big_e+1)).
        let big_e = exp.wrapping_add(msb);
        // k = floor(big_e / 2^es), e = big_e - k*2^es
        // (arithmetic shift floors for negative big_e).
        let k = big_e.wrapping_shr(es);
        let e = big_e & 1i32.wrapping_shl(es).wrapping_sub(1);
        let n = N as i32;
        let mut code = 0u64;
        let mut p = 0i32;
        while p < n {
            if pattern_bit(p, k, e, es, sig, msb) {
                code |= 1u64.wrapping_shl((n - 1 - p) as u32);
            }
            p = p.wrapping_add(1);
        }
        let guard = pattern_bit(n, k, e, es, sig, msb);
        let sticky_out = pattern_sticky(n, k, e, es, sig, msb, sticky);
        if guard && (sticky_out || code & 1 != 0) {
            code = code.wrapping_add(1);
        }
        let maxpos = mask::<N>().wrapping_shr(1);
        if code > maxpos {
            code = maxpos;
        }
        if code == 0 {
            // Nonzero exact value: underflow saturates to
            // minpos, never to zero.
            code = 1;
        }
        if neg {
            code = code.wrapping_neg() & mask::<N>();
        }
        Bits::<N>::from_u64(code)
    }

    /// Encode a finite nonzero value
    /// `(-1)^neg * sig * 2^exp` (`sig` nonzero, asserted)
    /// to the nearest `posit<N, es>`, ties to even,
    /// saturating to maxpos/minpos. This is the funnel
    /// every operation rounds through; composing
    /// `posit_decode` with `posit_encode` converts between
    /// formats.
    pub fn posit_encode<const N: usize>(neg: bool, sig: u64, exp: i32, es: u32) -> Bits<N> {
        assert!(sig != 0);
        encode_wide::<N>(neg, Bits::<512>::from_u64(sig), exp, false, es)
    }

    /// Normalize a significand to msb at bit 100 in a
    /// `u128`, adjusting the exponent to keep the value.
    /// The wide form keeps alignment sticky far below
    /// the guard position in `encode_wide`.
    fn normalize100(sig: u64, exp: i32) -> (u128, i32) {
        let mut msb = 63i32;
        while msb > 0 && sig.wrapping_shr(msb as u32) & 1 == 0 {
            msb = msb.wrapping_sub(1);
        }
        let shift = 100i32.wrapping_sub(msb);
        (
            (sig as u128).wrapping_shl(shift as u32),
            exp.wrapping_sub(shift),
        )
    }

    /// Posit addition: exact sum, single rounding
    /// (see module contract). NaR propagates.
    pub fn posit_add<const N: usize>(a: Bits<N>, b: Bits<N>, es: u32) -> Bits<N> {
        let da = posit_decode::<N>(a, es);
        let db = posit_decode::<N>(b, es);
        if da.3 || db.3 {
            return posit_nar::<N>();
        }
        if da.4 {
            return b;
        }
        if db.4 {
            return a;
        }
        // Normalize significands to msb at bit 100, then
        // align the smaller exponent with sticky
        // compression. The sticky epsilon sits below the
        // kept significand's ulp, far below the rounding
        // guard position, so it can only break exact
        // pattern ties upward — the correct
        // direction for the magnitude.
        let na = normalize100(da.1, da.2);
        let nb = normalize100(db.1, db.2);
        let (sa, ea) = (na.0, na.1);
        let (sb, eb) = (nb.0, nb.1);
        // Order by magnitude: (exp, sig) lexicographic on
        // the normalized forms.
        let a_bigger = ea > eb || (ea == eb && sa >= sb);
        let (big_neg, big_sig, big_exp, small_neg, small_sig, small_exp) = if a_bigger {
            (da.0, sa, ea, db.0, sb, eb)
        } else {
            (db.0, sb, eb, da.0, sa, ea)
        };
        let diff = big_exp.wrapping_sub(small_exp);
        let (aligned, sticky) = if diff == 0 {
            (small_sig, false)
        } else if diff >= 128 {
            (0u128, small_sig != 0)
        } else {
            let dropped = small_sig & 1u128.wrapping_shl(diff as u32).wrapping_sub(1);
            (small_sig.wrapping_shr(diff as u32), dropped != 0)
        };
        if big_neg == small_neg {
            let sum = big_sig.wrapping_add(aligned);
            encode_wide::<N>(big_neg, Bits::<512>::from_u128(sum), big_exp, sticky, es)
        } else {
            // Exact cancellation only when the aligned
            // magnitudes are equal and nothing was dropped.
            if big_sig == aligned && !sticky {
                return Bits::<N>::ZERO;
            }
            let mut mag = big_sig.wrapping_sub(aligned);
            let mut sticky_out = false;
            if sticky {
                // True magnitude is mag - eps, 0 < eps < 1
                // ulp: rewrite as (mag - 1) + (1 - eps).
                // mag >= 1 here: sticky implies the small
                // operand was shifted, so aligned < big_sig
                // unless the exponents were equal, in which
                // case nothing was dropped.
                mag = mag.wrapping_sub(1);
                sticky_out = true;
            }
            encode_wide::<N>(
                big_neg,
                Bits::<512>::from_u128(mag),
                big_exp,
                sticky_out,
                es,
            )
        }
    }

    /// Posit subtraction: `a + (-b)` under the add
    /// contract (NaR negates to itself, so NaR propagates).
    pub fn posit_sub<const N: usize>(a: Bits<N>, b: Bits<N>, es: u32) -> Bits<N> {
        posit_add::<N>(a, posit_neg::<N>(b), es)
    }

    /// Posit multiplication: exact product, single
    /// rounding (see module contract). NaR propagates;
    /// zero times anything finite is zero.
    pub fn posit_mul<const N: usize>(a: Bits<N>, b: Bits<N>, es: u32) -> Bits<N> {
        let da = posit_decode::<N>(a, es);
        let db = posit_decode::<N>(b, es);
        if da.3 || db.3 {
            return posit_nar::<N>();
        }
        if da.4 || db.4 {
            return Bits::<N>::ZERO;
        }
        let sig = (da.1 as u128).wrapping_mul(db.1 as u128);
        encode_wide::<N>(
            da.0 != db.0,
            Bits::<512>::from_u128(sig),
            da.2.wrapping_add(db.2),
            false,
            es,
        )
    }

    /// Quire binary-point position `P` for `posit<N, es>`:
    /// the quire integer holds `value * 2^P`. See the
    /// module quire contract.
    pub fn quire_point<const N: usize>(es: u32) -> i32 {
        check_format::<N>(es);
        2i32.wrapping_mul((N as i32).wrapping_sub(2))
            .wrapping_mul(1i32.wrapping_shl(es))
    }

    fn check_quire<const N: usize, const Q: usize>(es: u32) {
        check_format::<N>(es);
        assert!(Q >= 8 && Q <= 512);
        // Capacity: point below the integer part, and room
        // for maxpos^2 plus a carry above it. Accumulation
        // headroom beyond that is the caller's budget.
        let p = quire_point::<N>(es);
        assert!(p < Q as i32);
        assert!(
            (Q as i32).wrapping_sub(p)
                >= 2i32
                    .wrapping_mul((N as i32).wrapping_sub(2))
                    .wrapping_mul(1i32.wrapping_shl(es))
                    .wrapping_add(2)
        );
    }

    /// The quire NaR pattern (sign bit only).
    fn quire_nar<const Q: usize>() -> Bits<Q> {
        let mut q = Bits::<Q>::ZERO;
        q.set(Q - 1, true);
        q
    }

    /// True iff the quire holds the NaR pattern.
    pub fn quire_is_nar<const Q: usize>(q: Bits<Q>) -> bool {
        q == quire_nar::<Q>()
    }

    /// Exact product `a * b` as a quire integer increment,
    /// or `None`-equivalent flag in the second tuple slot
    /// when either operand is NaR. Zero product is a zero
    /// increment.
    fn product_increment<const N: usize, const Q: usize>(
        a: Bits<N>,
        b: Bits<N>,
        es: u32,
    ) -> (Bits<Q>, bool) {
        let da = posit_decode::<N>(a, es);
        let db = posit_decode::<N>(b, es);
        if da.3 || db.3 {
            return (Bits::<Q>::ZERO, true);
        }
        if da.4 || db.4 {
            return (Bits::<Q>::ZERO, false);
        }
        let sig = (da.1 as u128).wrapping_mul(db.1 as u128);
        let shift = da.2.wrapping_add(db.2).wrapping_add(quire_point::<N>(es));
        // shift >= 0: the smallest product is minpos^2 =
        // 2^-P exactly. Capacity is asserted in
        // check_quire, so the shifted product fits in Q
        // bits with accumulation headroom to spare.
        assert!(shift >= 0 && (shift as usize) < Q);
        let mag = Bits::<Q>::from_u128(sig) << (shift as usize);
        if da.0 != db.0 {
            (-mag, false)
        } else {
            (mag, false)
        }
    }

    /// Quire fused dot-product accumulate: `q += a * b`
    /// exactly. NaR operand or NaR quire yields the NaR
    /// quire. Wraps modulo `2^Q` on capacity overflow.
    pub fn quire_fdp_add<const N: usize, const Q: usize>(
        q: Bits<Q>,
        a: Bits<N>,
        b: Bits<N>,
        es: u32,
    ) -> Bits<Q> {
        check_quire::<N, Q>(es);
        if quire_is_nar::<Q>(q) {
            return q;
        }
        let inc = product_increment::<N, Q>(a, b, es);
        if inc.1 {
            return quire_nar::<Q>();
        }
        q + inc.0
    }

    /// Quire fused dot-product subtract: `q -= a * b`
    /// exactly, same NaR/capacity contract as
    /// `quire_fdp_add`.
    pub fn quire_fdp_sub<const N: usize, const Q: usize>(
        q: Bits<Q>,
        a: Bits<N>,
        b: Bits<N>,
        es: u32,
    ) -> Bits<Q> {
        quire_fdp_add::<N, Q>(q, a, posit_neg::<N>(b), es)
    }

    /// Convert a posit value into the quire exactly
    /// (`posit_to_quire(NaR)` is the NaR quire).
    pub fn posit_to_quire<const N: usize, const Q: usize>(a: Bits<N>, es: u32) -> Bits<Q> {
        check_quire::<N, Q>(es);
        let da = posit_decode::<N>(a, es);
        if da.3 {
            return quire_nar::<Q>();
        }
        if da.4 {
            return Bits::<Q>::ZERO;
        }
        let shift = da.2.wrapping_add(quire_point::<N>(es));
        assert!(shift >= 0 && (shift as usize) < Q);
        let mag = Bits::<Q>::from_u64(da.1) << (shift as usize);
        if da.0 {
            -mag
        } else {
            mag
        }
    }

    /// Round the quire value to the nearest `posit<N, es>`
    /// (ties to even, saturating, nonzero never to zero).
    /// The NaR quire converts to NaR; a zero quire to zero.
    pub fn quire_to_posit<const N: usize, const Q: usize>(q: Bits<Q>, es: u32) -> Bits<N> {
        check_quire::<N, Q>(es);
        if quire_is_nar::<Q>(q) {
            return posit_nar::<N>();
        }
        if q.is_zero() {
            return Bits::<N>::ZERO;
        }
        let neg = q.get(Q - 1);
        let mag = if neg { -q } else { q };
        encode_wide::<N>(
            neg,
            mag.zext::<512>(),
            quire_point::<N>(es).wrapping_neg(),
            false,
            es,
        )
    }

    /// posit8 (es=0) add.
    pub fn posit8_add(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        posit_add::<8>(a, b, 0)
    }
    /// posit8 (es=0) subtract.
    pub fn posit8_sub(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        posit_sub::<8>(a, b, 0)
    }
    /// posit8 (es=0) multiply.
    pub fn posit8_mul(a: Bits<8>, b: Bits<8>) -> Bits<8> {
        posit_mul::<8>(a, b, 0)
    }
    /// posit16 (es=1) add.
    pub fn posit16_add(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        posit_add::<16>(a, b, 1)
    }
    /// posit16 (es=1) subtract.
    pub fn posit16_sub(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        posit_sub::<16>(a, b, 1)
    }
    /// posit16 (es=1) multiply.
    pub fn posit16_mul(a: Bits<16>, b: Bits<16>) -> Bits<16> {
        posit_mul::<16>(a, b, 1)
    }
    /// posit32 (es=2) add.
    pub fn posit32_add(a: Bits<32>, b: Bits<32>) -> Bits<32> {
        posit_add::<32>(a, b, 2)
    }
    /// posit32 (es=2) subtract.
    pub fn posit32_sub(a: Bits<32>, b: Bits<32>) -> Bits<32> {
        posit_sub::<32>(a, b, 2)
    }
    /// posit32 (es=2) multiply.
    pub fn posit32_mul(a: Bits<32>, b: Bits<32>) -> Bits<32> {
        posit_mul::<32>(a, b, 2)
    }
    /// quire8 (32b) fused dot-product add, posit8/es0.
    pub fn quire8_fdp_add(q: Bits<32>, a: Bits<8>, b: Bits<8>) -> Bits<32> {
        quire_fdp_add::<8, 32>(q, a, b, 0)
    }
    /// quire8 (32b) fused dot-product subtract.
    pub fn quire8_fdp_sub(q: Bits<32>, a: Bits<8>, b: Bits<8>) -> Bits<32> {
        quire_fdp_sub::<8, 32>(q, a, b, 0)
    }
    /// quire8 to posit8, single rounding.
    pub fn quire8_to_posit8(q: Bits<32>) -> Bits<8> {
        quire_to_posit::<8, 32>(q, 0)
    }
    /// quire16 (128b) fused dot-product add, posit16/es1.
    pub fn quire16_fdp_add(q: Bits<128>, a: Bits<16>, b: Bits<16>) -> Bits<128> {
        quire_fdp_add::<16, 128>(q, a, b, 1)
    }
    /// quire16 (128b) fused dot-product subtract.
    pub fn quire16_fdp_sub(q: Bits<128>, a: Bits<16>, b: Bits<16>) -> Bits<128> {
        quire_fdp_sub::<16, 128>(q, a, b, 1)
    }
    /// quire16 to posit16, single rounding.
    pub fn quire16_to_posit16(q: Bits<128>) -> Bits<16> {
        quire_to_posit::<16, 128>(q, 1)
    }
    /// quire32 (512b) fused dot-product add, posit32/es2.
    pub fn quire32_fdp_add(q: Bits<512>, a: Bits<32>, b: Bits<32>) -> Bits<512> {
        quire_fdp_add::<32, 512>(q, a, b, 2)
    }
    /// quire32 (512b) fused dot-product subtract.
    pub fn quire32_fdp_sub(q: Bits<512>, a: Bits<32>, b: Bits<32>) -> Bits<512> {
        quire_fdp_sub::<32, 512>(q, a, b, 2)
    }
    /// quire32 to posit32, single rounding.
    pub fn quire32_to_posit32(q: Bits<512>) -> Bits<32> {
        quire_to_posit::<32, 512>(q, 2)
    }
}

/// One quire-accumulator issue: accumulate `a * b`
/// (subtracted when `sub`), or clear the quire to zero
/// when `clear` (operands ignored).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct QuireReq<const N: usize> {
    pub a: ratchet::Bits<N>,
    pub b: ratchet::Bits<N>,
    pub sub: bool,
    pub clear: bool,
}

/// Quire fused-dot-product accumulator component for
/// `posit<N, es>` with a `Q`-bit quire (standard triples
/// `(8, 32)`, `(16, 128)`, `(32, 512)`; `es` fixed at
/// construct). One issue is accepted per cycle; the
/// accumulation lands in that cycle's commit, so
/// back-to-back issues accumulate at throughput 1.
/// Readout is combinational from state: `quire()` is the
/// exact accumulator, `value()` its single-rounded posit,
/// `is_nar()` the sticky NaR state (cleared only by a
/// `clear` issue).
#[cl_component(synth)]
pub struct QuireAccCL<const N: usize, const Q: usize> {
    #[state(default = Bits::<Q>::ZERO)]
    pub q: ratchet::Bits<Q>,
    pub es: u32,
    #[pending(vis = bypass)]
    pub req: Pending<QuireReq<N>>,
}

impl<const N: usize, const Q: usize> QuireAccCL<N, Q> {
    pub fn construct(es: u32) -> Self {
        assert!(N >= 4 && N <= 32 && Q >= 8 && Q <= 512 && es <= 4);
        Self::cl_new(es)
    }
}

#[cl_impl]
impl<const N: usize, const Q: usize> QuireAccCL<N, Q> {
    /// Present one accumulate/clear operation. Always
    /// ready: the quire update is a single exact add.
    #[callee(vis = bypass)]
    pub fn issue(&mut self, req: QuireReq<N>) {
        self.req.set(req);
    }

    /// The exact quire accumulator (state, before any
    /// issue presented this cycle commits).
    #[callee]
    pub fn quire(&self) -> ratchet::Bits<Q> {
        self.q
    }

    /// The quire rounded once to `posit<N, es>`.
    #[callee]
    pub fn value(&self) -> ratchet::Bits<N> {
        pure::quire_to_posit::<N, Q>(self.q, self.es)
    }

    /// True iff the quire holds the sticky NaR pattern.
    #[callee]
    pub fn is_nar(&self) -> bool {
        pure::quire_is_nar::<Q>(self.q)
    }

    /// Commit: apply the presented accumulate/clear.
    #[commit]
    pub fn up_quire(&mut self) {
        if self.req.valid() {
            let req = self.req.consume();
            if req.clear {
                self.q = ratchet::Bits::<Q>::ZERO;
            } else if req.sub {
                self.q = pure::quire_fdp_sub::<N, Q>(self.q, req.a, req.b, self.es);
            } else {
                self.q = pure::quire_fdp_add::<N, Q>(self.q, req.a, req.b, self.es);
            }
        }
    }
}
