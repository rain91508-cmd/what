//! Saturating arithmetic, rounding shifts, and Q-format resize
//! pure helpers, width-generic over `Bits<N>`.
//!
//! # Attribution / license
//!
//! Clean-room spec-formula implementation of textbook
//! saturating / fixed-point rounding operations (the shapes
//! censused from fplib, Apache-2.0, and IEEE `fixed_pkg`
//! resize semantics in the tranche-13 arithmetic census).
//! No code was translated from SpinalHDL AFix/FixedPoint
//! (LGPL core; clean-room only per census) or any other
//! source. File-level license: Apache-2.0; not covered by a
//! blanket MIT grant.
//!
//! Licensed under the Apache License, Version 2.0 (the
//! "License"); you may not use this file except in compliance
//! with the License. You may obtain a copy of the License at
//! http://www.apache.org/licenses/LICENSE-2.0 — Unless required
//! by applicable law or agreed to in writing, software
//! distributed under the License is distributed on an "AS IS"
//! BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either
//! express or implied. See the License for the specific
//! language governing permissions and limitations under the
//! License.
//!
//! # Contract
//!
//! Signed values are two's-complement in `N` bits; saturation
//! clamps to the representable range of the result width.
//! Rounding shifts divide by `2^sh` with round-to-nearest-even
//! (`*_rne`) or round-half-away-from-zero (`*_half_up`);
//! signed forms round the magnitude, so they are symmetric
//! about zero. Shift amounts `sh >= N` are defined (the result
//! is 0 or, when the discarded fraction rounds up, one ulp).
//! Q-resize is rounding shift followed by saturating resize;
//! the caller owns the Q-format bookkeeping (integer/fraction
//! split), these helpers own only the value transformation.
//! `sat_mul_*` needs a double-width intermediate `R >= 2*N`
//! (asserted), as in `bitmanip::clmul`.
//!
//! # Equivalence judge
//!
//! Exhaustive `i128`/`u128` goldens at N = 4/8 (every operand
//! pair for add/sub/mul, every input and shift for rounding),
//! directed saturation corners at 32/64, and deterministic
//! randomized goldens at 32/64 (see `tests/saturating.rs`).

pub use pure::{
    clamp_s, clamp_u, q_resize_half_up_s, q_resize_half_up_u, q_resize_rne_s, q_resize_rne_u,
    rne_increment, round_shift_half_up_s, round_shift_half_up_u, round_shift_rne_s,
    round_shift_rne_u, sat_abs_s, sat_add_s, sat_add_u, sat_mul_s, sat_mul_u, sat_neg_s,
    sat_resize_s, sat_resize_u, sat_sub_s, sat_sub_u, sra,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    fn sign<const N: usize>(x: Bits<N>) -> bool {
        x.get(N - 1)
    }

    fn signed_max<const N: usize>() -> Bits<N> {
        let mut result = Bits::<N>::ONES;
        result.set(N - 1, false);
        result
    }

    fn signed_min<const N: usize>() -> Bits<N> {
        let mut result = Bits::<N>::ZERO;
        result.set(N - 1, true);
        result
    }

    /// Saturating unsigned add.
    pub fn sat_add_u<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        let sum = a + b;
        if sum < a {
            Bits::<N>::ONES
        } else {
            sum
        }
    }

    /// Saturating unsigned subtract (floor at zero).
    pub fn sat_sub_u<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        if a < b {
            Bits::<N>::ZERO
        } else {
            a - b
        }
    }

    /// Saturating signed add.
    pub fn sat_add_s<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        let sum = a + b;
        if sign(a) == sign(b) && sign(sum) != sign(a) {
            if sign(a) {
                signed_min::<N>()
            } else {
                signed_max::<N>()
            }
        } else {
            sum
        }
    }

    /// Saturating signed subtract.
    pub fn sat_sub_s<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        let diff = a - b;
        if sign(a) != sign(b) && sign(diff) != sign(a) {
            if sign(a) {
                signed_min::<N>()
            } else {
                signed_max::<N>()
            }
        } else {
            diff
        }
    }

    /// Saturating signed negation: `-MIN` clamps to `MAX`.
    pub fn sat_neg_s<const N: usize>(a: Bits<N>) -> Bits<N> {
        if a == signed_min::<N>() {
            signed_max::<N>()
        } else {
            -a
        }
    }

    /// Saturating signed absolute value: `|MIN|` clamps to
    /// `MAX`.
    pub fn sat_abs_s<const N: usize>(a: Bits<N>) -> Bits<N> {
        if sign(a) {
            sat_neg_s(a)
        } else {
            a
        }
    }

    /// Clamp unsigned `x` to `[lo, hi]` (requires `lo <= hi`;
    /// if not, `hi` wins by construction order below).
    pub fn clamp_u<const N: usize>(x: Bits<N>, lo: Bits<N>, hi: Bits<N>) -> Bits<N> {
        if x < lo {
            lo
        } else if x > hi {
            hi
        } else {
            x
        }
    }

    fn signed_less<const N: usize>(a: Bits<N>, b: Bits<N>) -> bool {
        if sign(a) != sign(b) {
            sign(a)
        } else {
            a < b
        }
    }

    /// Clamp signed `x` to `[lo, hi]`.
    pub fn clamp_s<const N: usize>(x: Bits<N>, lo: Bits<N>, hi: Bits<N>) -> Bits<N> {
        if signed_less(x, lo) {
            lo
        } else if signed_less(hi, x) {
            hi
        } else {
            x
        }
    }

    /// Saturating resize of an unsigned value to `M` bits:
    /// widening zero-extends, narrowing clamps to `2^M - 1`.
    pub fn sat_resize_u<const N: usize, const M: usize>(x: Bits<N>) -> Bits<M> {
        // Bit-copy construction, not zext/slice: zext's const
        // assert (M >= N) fires at monomorphization even on the
        // dead widening branch when M < N.
        let mut overflow = false;
        let mut i = M;
        while i < N {
            if x.get(i) {
                overflow = true;
            }
            i += 1;
        }
        if overflow {
            Bits::<M>::ONES
        } else {
            let mut result = Bits::<M>::ZERO;
            let mut j = 0usize;
            while j < M && j < N {
                result.set(j, x.get(j));
                j += 1;
            }
            result
        }
    }

    /// Saturating resize of a signed value to `M` bits:
    /// widening sign-extends, narrowing clamps to the `M`-bit
    /// signed range.
    pub fn sat_resize_s<const N: usize, const M: usize>(x: Bits<N>) -> Bits<M> {
        // Bit-copy construction, not sext/slice: sext's const
        // assert (M >= N) fires at monomorphization even on the
        // dead widening branch when M < N.
        // Narrowing fits iff every discarded bit equals the new
        // sign bit (bit M-1); widening always fits.
        let mut fits = true;
        if M < N {
            let new_sign = x.get(M - 1);
            let mut i = M;
            while i < N {
                if x.get(i) != new_sign {
                    fits = false;
                }
                i += 1;
            }
        }
        if !fits {
            if sign(x) {
                signed_min::<M>()
            } else {
                signed_max::<M>()
            }
        } else {
            let mut result = Bits::<M>::ZERO;
            let mut j = 0usize;
            while j < M {
                if j < N {
                    result.set(j, x.get(j));
                } else {
                    result.set(j, sign(x));
                }
                j += 1;
            }
            result
        }
    }

    /// Arithmetic (sign-replicating) right shift by `sh`;
    /// `sh >= N` yields all-sign-bits.
    pub fn sra<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        let s = sh as usize;
        let mut result = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            let src = i + s;
            if src < N {
                result.set(i, x.get(src));
            } else {
                result.set(i, sign(x));
            }
            i += 1;
        }
        result
    }

    /// Round-to-nearest-even increment decision for dropping
    /// the low `drop` bits of `x`: true iff the discarded
    /// fraction is above half, or exactly half with the kept
    /// LSB set. `drop == 0` never increments. This is the
    /// guard/sticky core shared by the rounding shifts and
    /// usable directly by FP rounding funnels.
    pub fn rne_increment<const N: usize>(x: Bits<N>, drop: u32) -> bool {
        if drop == 0 {
            false
        } else {
            let guard_idx = (drop - 1) as usize;
            let guard = guard_idx < N && x.get(guard_idx);
            let mut sticky = false;
            let mut i = 0usize;
            while i < guard_idx && i < N {
                if x.get(i) {
                    sticky = true;
                }
                i += 1;
            }
            let kept_lsb = (drop as usize) < N && x.get(drop as usize);
            guard && (sticky || kept_lsb)
        }
    }

    fn half_up_increment<const N: usize>(x: Bits<N>, drop: u32) -> bool {
        if drop == 0 {
            false
        } else {
            let guard_idx = (drop - 1) as usize;
            guard_idx < N && x.get(guard_idx)
        }
    }

    /// Unsigned divide by `2^sh`, round-to-nearest-even.
    pub fn round_shift_rne_u<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        let kept = x >> (sh as usize);
        if rne_increment(x, sh) {
            kept + Bits::<N>::from_u64(1)
        } else {
            kept
        }
    }

    /// Unsigned divide by `2^sh`, round-half-up.
    pub fn round_shift_half_up_u<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        let kept = x >> (sh as usize);
        if half_up_increment(x, sh) {
            kept + Bits::<N>::from_u64(1)
        } else {
            kept
        }
    }

    /// Signed divide by `2^sh`, round-to-nearest-even,
    /// symmetric about zero (magnitude rounding).
    pub fn round_shift_rne_s<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        if sign(x) {
            -round_shift_rne_u(-x, sh)
        } else {
            round_shift_rne_u(x, sh)
        }
    }

    /// Signed divide by `2^sh`, round-half-away-from-zero.
    pub fn round_shift_half_up_s<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        if sign(x) {
            -round_shift_half_up_u(-x, sh)
        } else {
            round_shift_half_up_u(x, sh)
        }
    }

    /// Q-resize unsigned: drop `drop` fraction bits with
    /// round-to-nearest-even, then saturate to `M` bits.
    pub fn q_resize_rne_u<const N: usize, const M: usize>(x: Bits<N>, drop: u32) -> Bits<M> {
        sat_resize_u::<N, M>(round_shift_rne_u(x, drop))
    }

    /// Q-resize signed: drop `drop` fraction bits with
    /// round-to-nearest-even, then saturate to `M` bits.
    pub fn q_resize_rne_s<const N: usize, const M: usize>(x: Bits<N>, drop: u32) -> Bits<M> {
        sat_resize_s::<N, M>(round_shift_rne_s(x, drop))
    }

    /// Q-resize unsigned, round-half-up variant.
    pub fn q_resize_half_up_u<const N: usize, const M: usize>(x: Bits<N>, drop: u32) -> Bits<M> {
        sat_resize_u::<N, M>(round_shift_half_up_u(x, drop))
    }

    /// Q-resize signed, round-half-away-from-zero variant.
    pub fn q_resize_half_up_s<const N: usize, const M: usize>(x: Bits<N>, drop: u32) -> Bits<M> {
        sat_resize_s::<N, M>(round_shift_half_up_s(x, drop))
    }

    /// Saturating unsigned multiply to `N` bits (intermediate
    /// width `R >= 2*N`, asserted).
    pub fn sat_mul_u<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        assert!(R >= 2 * N);
        let product = a.zext::<R>() * b.zext::<R>();
        sat_resize_u::<R, N>(product)
    }

    /// Saturating signed multiply to `N` bits (intermediate
    /// width `R >= 2*N`, asserted).
    pub fn sat_mul_s<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        assert!(R >= 2 * N);
        let product = a.sext::<R>() * b.sext::<R>();
        sat_resize_s::<R, N>(product)
    }
}
