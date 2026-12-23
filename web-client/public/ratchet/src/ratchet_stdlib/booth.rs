//! Radix-4 (modified) Booth recoding, partial-product generation,
//! full signed/unsigned multiply, and truncated (high-half)
//! multiply with an exact correction term, as `#[cl_pure]` pure
//! helpers over `Bits<N>`, plus a one-stage pipelined Booth
//! multiplier component (`BoothMulCL`).
//!
//! # Attribution / license
//!
//! Authored clean-room implementation of the textbook radix-4
//! Booth algorithm (Booth 1951; modified-Booth recoding as in
//! standard computer-arithmetic texts, e.g. Parhami, *Computer
//! Arithmetic*, and Ercegovac & Lang, *Digital Arithmetic*) and
//! of the guard-column-plus-correction truncated-multiplier
//! construction described below. No RTL or other source was
//! translated. File-level license: MIT OR Apache-2.0, at the
//! licensee's option (the crate's dual license).
//!
//! # Recoding
//!
//! The multiplier `b` is recoded into radix-4 digits
//! `d_i = -2*b_{2i+1} + b_{2i} + b_{2i-1}` in `{-2,-1,0,1,2}`
//! (`b_{-1} = 0`), so `b = sum_i d_i * 4^i` and the product is
//! the sum of the shifted partial products `d_i * a * 4^i`.
//! Above the operand width the multiplier bits are the sign bit
//! for a signed multiplier and zero for an unsigned one (the
//! unsigned form is the signed algorithm on the zero-extended
//! operand, which is why it needs one more digit when `N` is
//! even). Digit counts: `ceil(N/2)` signed, `ceil((N+1)/2)`
//! unsigned (`booth4_digit_count`). The multiplicand `a` is
//! sign- or zero-extended to the product width before the
//! `{-2,-1,0,1,2}` multiple is selected, so `a = INT_MIN` with
//! digit `-2` is exact (the multiple is formed in the wide
//! width, never negated in `N` bits).
//!
//! Signedness is explicit per operand: the core helpers take
//! `sign_a` / `sign_b` flags and the wrappers name the four
//! combinations `ss` / `uu` / `su` / `us` (first letter = `a`).
//! `booth4_mulh` / `booth4_mulhu` / `booth4_mulhsu` are the
//! RISC-V M-extension high halves; `booth4_mul_lo` is the low
//! half (signedness-independent, as in RISC-V `mul`).
//!
//! Widths: full-product helpers take a result width `R >= 2*N`
//! (asserted, as in `bitmanip::clmul`); for `R > 2*N` the
//! product is sign-extended (any signed operand) or
//! zero-extended (unsigned x unsigned) to `R` bits. Call as
//! `booth4_mul_ss::<64, 128>(a, b)`. `N` may be any width
//! `1..=512` subject to `R <= 512`; odd `N` is supported (the
//! top digit reads sign/zero extension bits). Partial products
//! at `idx >= booth4_digit_count` are defined as zero.
//!
//! # Truncated multiply (high `N` bits only)
//!
//! `trunc_mulh_*` keeps only the high half, mulh-style, without
//! forming the full `2*N`-bit product. Construction: one guard
//! column. Each partial product `PP_i` is split at column
//! `N-1` as `PP_i = 2^{N-1} * h_i + l_i` with
//! `0 <= l_i < 2^{N-1}` (`h_i` is the arithmetic shift of the
//! multiple, i.e. the truncated partial-product row; `l_i` is
//! its discarded low part). With `H = sum_i h_i` and the
//! correction term `t = floor(sum_i l_i / 2^{N-1})`
//! (`trunc_correction_*`, the exact carry out of the discarded
//! columns, accumulated as a carry count out of an `N-1`-bit
//! accumulator), the exact high half is `floor((H + t) / 2)`.
//! The main sum `H` is `N+O(1)` bits wide, not `2*N`; the
//! helpers take `R >= N + 4` (asserted) and `N >= 2`.
//!
//! `trunc_mulh_*_approx` omits the correction term and returns
//! `floor(H / 2)`. Error bound: in the integer lift,
//! `0 <= exact - approx <= ceil(t / 2)`, one-sided (the
//! approximation never exceeds the exact high half), where
//! `t <= ceil((N-1)/2) - 1` because only digits with
//! `2i < N-1` contribute a nonzero `l_i`. The returned bits
//! are that lift modulo `2^N`, so for the unsigned form an
//! exact result of `0` can pair with approximate bits
//! `2^N - 1` (lift `-1`); compare modulo `2^N`.
//!
//! # Pipelined component: `BoothMulCL<N, R>`
//!
//! One pipeline register, throughput 1, latency exactly 1
//! cycle, mirroring the shape of `m_unit::MultiplierCL`:
//! `issue(BoothReq { a, b, sign_a, sign_b })` is always ready
//! (a second `issue` in the same cycle is not ready); the next
//! cycle `valid()` is high and `hi()` / `lo()` present the two
//! halves of the Booth product for exactly that one cycle. On
//! an idle cycle only `valid()` falls; `hi()` / `lo()` hold
//! (meaningless while `valid()` is low). Requires `R >= 2*N`
//! (asserted in `construct`). Synth-marked.
//!
//! # Equivalence judge
//!
//! `tests/booth.rs`: exhaustive operand pairs at `N = 1..=8`
//! (full product, high/low halves, partial-product sum, digit
//! reconstruction, truncated exact/approx/correction against
//! `i128`/`u128` goldens and the error bound), directed
//! corners (`INT_MIN`, `-1`, `0`, `1`, `INT_MAX`, alternating
//! patterns) at 32/64/128, deterministic randomized goldens at
//! 32/64 (against `i128`/`u128`) and 128 (against a 64-bit-limb
//! golden), and `BoothMulCL` latency/throughput/back-to-back
//! checks against the pure helpers. Formal: a hand-written
//! SystemVerilog twin of this algorithm in
//! `tests/booth_formal/` is checked by yosys SAT against
//! behavioral multiply at `N = 8` (full product ss/uu/su,
//! truncated-exact high half, and the approx error bound):
//! PASS. At `N = 16` every attempted flow (yosys SAT /
//! equiv_simple, ABC CEC, bitwuzla/cvc5 BV, case split) was
//! solver-bound and timed out, as was a 32-bit attempt; the
//! attempts and timeouts are recorded in that directory's
//! `run.sh`. The 16/32-bit legs therefore rest on the 8-bit
//! formal proof plus the exhaustive/randomized goldens
//! above. Result at landing: tests pass in debug and
//! release, formal miter8 passes.

use ratchet::{cl_component, cl_impl, Bits, ClTrace, Pending};

pub use pure::{
    booth4_digit, booth4_digit_at, booth4_digit_at_signed, booth4_digit_at_unsigned,
    booth4_digit_count, booth4_mul, booth4_mul_lo, booth4_mul_ss, booth4_mul_su, booth4_mul_us,
    booth4_mul_uu, booth4_mulh, booth4_mulhsu, booth4_mulhu, booth4_partial, booth4_partial_ss,
    booth4_partial_su, booth4_partial_us, booth4_partial_uu, booth4_select, trunc_correction,
    trunc_correction_ss, trunc_correction_su, trunc_correction_us, trunc_correction_uu, trunc_mulh,
    trunc_mulh_approx, trunc_mulh_approx_ss, trunc_mulh_approx_su, trunc_mulh_approx_us,
    trunc_mulh_approx_uu, trunc_mulh_ss, trunc_mulh_su, trunc_mulh_us, trunc_mulh_uu,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Radix-4 Booth digit for one overlapping triplet:
    /// `triplet` bit 2 is `b_{2i+1}`, bit 1 is `b_{2i}`, bit 0
    /// is `b_{2i-1}`. Returns `-2*b2 + b1 + b0` in `-2..=2`.
    pub fn booth4_digit(triplet: Bits<3>) -> i32 {
        let mut d = 0i32;
        if triplet.get(0) {
            d += 1;
        }
        if triplet.get(1) {
            d += 1;
        }
        if triplet.get(2) {
            d -= 2;
        }
        d
    }

    /// Hardware select encoding of a triplet as
    /// `(neg, two, one)`: the partial product is
    /// `(-1)^neg * (two ? 2*a : one ? a : 0)`. `neg` is the
    /// top triplet bit, so triplet `111` encodes negative zero
    /// (`neg` set, `two`/`one` clear), which selects 0.
    pub fn booth4_select(triplet: Bits<3>) -> (bool, bool, bool) {
        let b2 = triplet.get(2);
        let b1 = triplet.get(1);
        let b0 = triplet.get(0);
        let one = b1 != b0;
        let two = !one && (b2 != b1);
        (b2, two, one)
    }

    /// Number of radix-4 digits for an `N`-bit multiplier:
    /// `ceil(N/2)` signed, `ceil((N+1)/2)` unsigned.
    pub fn booth4_digit_count<const N: usize>(sign_b: bool) -> u32 {
        if sign_b {
            ((N + 1) / 2) as u32
        } else {
            ((N + 2) / 2) as u32
        }
    }

    fn mult_bit<const N: usize>(b: Bits<N>, sign_b: bool, j: usize) -> bool {
        if j < N {
            b.get(j)
        } else {
            sign_b && b.get(N - 1)
        }
    }

    /// Digit `idx` of the recoding of multiplier `b`
    /// (`sign_b` selects sign- vs zero-extension above bit
    /// `N-1`). Defined for every `idx`; digits at or beyond
    /// `booth4_digit_count` are the extension digits (0 for a
    /// non-negative or unsigned multiplier, and the recoding
    /// still sums to `b` when truncated at the digit count).
    pub fn booth4_digit_at<const N: usize>(sign_b: bool, b: Bits<N>, idx: u32) -> i32 {
        let base = 2 * idx as usize;
        let mut triplet = Bits::<3>::ZERO;
        if idx > 0 && mult_bit(b, sign_b, base - 1) {
            triplet.set(0, true);
        }
        if mult_bit(b, sign_b, base) {
            triplet.set(1, true);
        }
        if mult_bit(b, sign_b, base + 1) {
            triplet.set(2, true);
        }
        booth4_digit(triplet)
    }

    /// Signed-multiplier digit `idx` (see `booth4_digit_at`).
    pub fn booth4_digit_at_signed<const N: usize>(b: Bits<N>, idx: u32) -> i32 {
        booth4_digit_at(true, b, idx)
    }

    /// Unsigned-multiplier digit `idx` (see `booth4_digit_at`).
    pub fn booth4_digit_at_unsigned<const N: usize>(b: Bits<N>, idx: u32) -> i32 {
        booth4_digit_at(false, b, idx)
    }

    fn extend<const N: usize, const R: usize>(sign: bool, a: Bits<N>) -> Bits<R> {
        if sign {
            a.sext::<R>()
        } else {
            a.zext::<R>()
        }
    }

    /// The `{-2,-1,0,1,2}` multiple of the extended
    /// multiplicand, selected by digit `d` (formed in width
    /// `R`, so `INT_MIN` multiples are exact).
    fn multiple<const R: usize>(a_ext: Bits<R>, d: i32) -> Bits<R> {
        if d == 1 {
            a_ext
        } else if d == 2 {
            a_ext << 1usize
        } else if d == -1 {
            -a_ext
        } else if d == -2 {
            -(a_ext << 1usize)
        } else {
            Bits::<R>::ZERO
        }
    }

    /// Partial product `idx`: `d_idx * a * 4^idx` in width
    /// `R` (requires `R >= 2*N`, asserted). Zero for
    /// `idx >= booth4_digit_count(sign_b)`.
    pub fn booth4_partial<const N: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<N>,
        b: Bits<N>,
        idx: u32,
    ) -> Bits<R> {
        assert!(R >= 2 * N);
        if idx >= booth4_digit_count::<N>(sign_b) {
            Bits::<R>::ZERO
        } else {
            let d = booth4_digit_at(sign_b, b, idx);
            multiple(extend(sign_a, a), d) << (2 * idx as usize)
        }
    }

    /// Signed x signed partial product `idx`.
    pub fn booth4_partial_ss<const N: usize, const R: usize>(
        a: Bits<N>,
        b: Bits<N>,
        idx: u32,
    ) -> Bits<R> {
        booth4_partial(true, true, a, b, idx)
    }

    /// Unsigned x unsigned partial product `idx`.
    pub fn booth4_partial_uu<const N: usize, const R: usize>(
        a: Bits<N>,
        b: Bits<N>,
        idx: u32,
    ) -> Bits<R> {
        booth4_partial(false, false, a, b, idx)
    }

    /// Signed x unsigned partial product `idx`.
    pub fn booth4_partial_su<const N: usize, const R: usize>(
        a: Bits<N>,
        b: Bits<N>,
        idx: u32,
    ) -> Bits<R> {
        booth4_partial(true, false, a, b, idx)
    }

    /// Unsigned x signed partial product `idx`.
    pub fn booth4_partial_us<const N: usize, const R: usize>(
        a: Bits<N>,
        b: Bits<N>,
        idx: u32,
    ) -> Bits<R> {
        booth4_partial(false, true, a, b, idx)
    }

    /// Full Booth product in width `R` (requires `R >= 2*N`,
    /// asserted): the sum of the radix-4 partial products.
    pub fn booth4_mul<const N: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<N>,
        b: Bits<N>,
    ) -> Bits<R> {
        assert!(R >= 2 * N);
        let a_ext = extend::<N, R>(sign_a, a);
        let digits = booth4_digit_count::<N>(sign_b);
        let mut sum = Bits::<R>::ZERO;
        let mut idx = 0u32;
        while idx < digits {
            let d = booth4_digit_at(sign_b, b, idx);
            sum = sum + (multiple(a_ext, d) << (2 * idx as usize));
            idx += 1;
        }
        sum
    }

    /// Signed x signed full product (requires `R >= 2*N`).
    pub fn booth4_mul_ss<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<R> {
        booth4_mul(true, true, a, b)
    }

    /// Unsigned x unsigned full product (requires `R >= 2*N`).
    pub fn booth4_mul_uu<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<R> {
        booth4_mul(false, false, a, b)
    }

    /// Signed x unsigned full product (requires `R >= 2*N`).
    pub fn booth4_mul_su<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<R> {
        booth4_mul(true, false, a, b)
    }

    /// Unsigned x signed full product (requires `R >= 2*N`).
    pub fn booth4_mul_us<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<R> {
        booth4_mul(false, true, a, b)
    }

    /// Low `N` bits of the product (RISC-V `mul`;
    /// signedness-independent). Requires `R >= 2*N`.
    pub fn booth4_mul_lo<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        booth4_mul_uu::<N, R>(a, b).slice::<N>(0)
    }

    /// High `N` bits, signed x signed (RISC-V `mulh`).
    /// Requires `R >= 2*N`.
    pub fn booth4_mulh<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        booth4_mul_ss::<N, R>(a, b).slice::<N>(N)
    }

    /// High `N` bits, unsigned x unsigned (RISC-V `mulhu`).
    /// Requires `R >= 2*N`.
    pub fn booth4_mulhu<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        booth4_mul_uu::<N, R>(a, b).slice::<N>(N)
    }

    /// High `N` bits, signed x unsigned (RISC-V `mulhsu`).
    /// Requires `R >= 2*N`.
    pub fn booth4_mulhsu<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        booth4_mul_su::<N, R>(a, b).slice::<N>(N)
    }

    fn ashr<const R: usize>(x: Bits<R>, sh: usize) -> Bits<R> {
        if sh >= R {
            if x.get(R - 1) {
                Bits::<R>::ONES
            } else {
                Bits::<R>::ZERO
            }
        } else if sh == 0 {
            x
        } else {
            let mut result = x >> sh;
            if x.get(R - 1) {
                let mut i = R - sh;
                while i < R {
                    result.set(i, true);
                    i += 1;
                }
            }
            result
        }
    }

    /// Guard-column truncated sum `H` and exact correction
    /// term `t` (see module documentation). `H` is returned
    /// modulo `2^R`; only its bits `[N:1]` (after adding `t`)
    /// are consumed, which `R >= N + 4` covers with margin.
    fn trunc_parts<const N: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<N>,
        b: Bits<N>,
    ) -> (Bits<R>, u32) {
        assert!(N >= 2);
        assert!(R >= N + 4);
        let a_ext = extend::<N, R>(sign_a, a);
        let digits = booth4_digit_count::<N>(sign_b);
        // Low N-1 bits mask and the 2^{N-1} carry threshold.
        let low_mask = Bits::<R>::ONES >> (R - (N - 1));
        let mut threshold = Bits::<R>::ZERO;
        threshold.set(N - 1, true);
        let mut h_sum = Bits::<R>::ZERO;
        let mut acc = Bits::<R>::ZERO;
        let mut t = 0u32;
        let mut idx = 0u32;
        while idx < digits {
            let d = booth4_digit_at(sign_b, b, idx);
            let m = multiple(a_ext, d);
            let shift = 2 * idx as usize;
            // h_i: PP_i split at column N-1 (arithmetic).
            let h_i = if shift >= N - 1 {
                m << (shift - (N - 1))
            } else {
                ashr(m, N - 1 - shift)
            };
            h_sum = h_sum + h_i;
            // l_i: discarded low N-1 bits of PP_i, accumulated
            // with carry counting into the correction term.
            let l_i = (m << shift) & low_mask;
            let s = acc + l_i;
            if s >= threshold {
                t += 1;
                acc = s - threshold;
            } else {
                acc = s;
            }
            idx += 1;
        }
        (h_sum, t)
    }

    /// Exact correction term `t = floor(sum_i l_i / 2^{N-1})`
    /// for the truncated multiply (requires `N >= 2`,
    /// `R >= N + 4`). Bounded by `ceil((N-1)/2) - 1`.
    pub fn trunc_correction<const N: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<N>,
        b: Bits<N>,
    ) -> u32 {
        trunc_parts::<N, R>(sign_a, sign_b, a, b).1
    }

    /// Signed x signed correction term.
    pub fn trunc_correction_ss<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> u32 {
        trunc_correction::<N, R>(true, true, a, b)
    }

    /// Unsigned x unsigned correction term.
    pub fn trunc_correction_uu<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> u32 {
        trunc_correction::<N, R>(false, false, a, b)
    }

    /// Signed x unsigned correction term.
    pub fn trunc_correction_su<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> u32 {
        trunc_correction::<N, R>(true, false, a, b)
    }

    /// Unsigned x signed correction term.
    pub fn trunc_correction_us<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> u32 {
        trunc_correction::<N, R>(false, true, a, b)
    }

    /// Exact truncated multiply: high `N` bits of the product
    /// via the guard-column Booth array plus correction term
    /// (requires `N >= 2`, `R >= N + 4`). Equals the high half
    /// of `booth4_mul` for the same signedness.
    pub fn trunc_mulh<const N: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<N>,
        b: Bits<N>,
    ) -> Bits<N> {
        let (h_sum, t) = trunc_parts::<N, R>(sign_a, sign_b, a, b);
        ashr(h_sum + Bits::<R>::from_u64(t as u64), 1).slice::<N>(0)
    }

    /// Exact truncated high half, signed x signed (`mulh`).
    pub fn trunc_mulh_ss<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        trunc_mulh::<N, R>(true, true, a, b)
    }

    /// Exact truncated high half, unsigned x unsigned
    /// (`mulhu`).
    pub fn trunc_mulh_uu<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        trunc_mulh::<N, R>(false, false, a, b)
    }

    /// Exact truncated high half, signed x unsigned
    /// (`mulhsu`).
    pub fn trunc_mulh_su<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        trunc_mulh::<N, R>(true, false, a, b)
    }

    /// Exact truncated high half, unsigned x signed.
    pub fn trunc_mulh_us<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        trunc_mulh::<N, R>(false, true, a, b)
    }

    /// Approximate truncated multiply: high `N` bits with the
    /// correction term omitted (requires `N >= 2`,
    /// `R >= N + 4`). One-sided error
    /// `0 <= exact - approx <= ceil(t / 2)` ulp in the integer
    /// lift (see module documentation).
    pub fn trunc_mulh_approx<const N: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<N>,
        b: Bits<N>,
    ) -> Bits<N> {
        let (h_sum, _t) = trunc_parts::<N, R>(sign_a, sign_b, a, b);
        ashr(h_sum, 1).slice::<N>(0)
    }

    /// Approximate truncated high half, signed x signed.
    pub fn trunc_mulh_approx_ss<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        trunc_mulh_approx::<N, R>(true, true, a, b)
    }

    /// Approximate truncated high half, unsigned x unsigned.
    pub fn trunc_mulh_approx_uu<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        trunc_mulh_approx::<N, R>(false, false, a, b)
    }

    /// Approximate truncated high half, signed x unsigned.
    pub fn trunc_mulh_approx_su<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        trunc_mulh_approx::<N, R>(true, false, a, b)
    }

    /// Approximate truncated high half, unsigned x signed.
    pub fn trunc_mulh_approx_us<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        trunc_mulh_approx::<N, R>(false, true, a, b)
    }
}

/// One Booth multiplier issue: operands plus per-operand
/// signedness (`sign_a` / `sign_b` as in `pure::booth4_mul`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct BoothReq<const N: usize> {
    pub a: Bits<N>,
    pub b: Bits<N>,
    pub sign_a: bool,
    pub sign_b: bool,
}

/// Pipelined radix-4 Booth multiplier: one pipeline register,
/// throughput 1, latency exactly 1 cycle (see module docs).
/// Requires `R >= 2*N`.
#[cl_component(synth)]
pub struct BoothMulCL<const N: usize, const R: usize> {
    #[state(default = false)]
    pub valid_q: bool,
    #[state(default = Bits::<N>::ZERO)]
    pub hi_q: Bits<N>,
    #[state(default = Bits::<N>::ZERO)]
    pub lo_q: Bits<N>,
    #[pending(vis = bypass)]
    pub req: Pending<BoothReq<N>>,
}

impl<const N: usize, const R: usize> BoothMulCL<N, R> {
    pub fn construct() -> Self {
        assert!(R >= 2 * N, "BoothMulCL: R must be >= 2*N");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const N: usize, const R: usize> BoothMulCL<N, R> {
    /// Present an operation; always ready, one per cycle.
    /// The product halves are presented next cycle.
    #[callee(vis = bypass)]
    pub fn issue(&mut self, req: BoothReq<N>) {
        self.req.set(req);
    }

    /// Result valid (the cycle after `issue`).
    #[callee]
    pub fn valid(&self) -> bool {
        self.valid_q
    }

    /// High `N` bits of the product. Meaningful when
    /// `valid()`; holds its value on idle cycles.
    #[callee]
    pub fn hi(&self) -> Bits<N> {
        self.hi_q
    }

    /// Low `N` bits of the product. Meaningful when
    /// `valid()`; holds its value on idle cycles.
    #[callee]
    pub fn lo(&self) -> Bits<N> {
        self.lo_q
    }

    /// The pipeline register load: Booth partial-product sum
    /// of the issued request. On an idle cycle only
    /// `valid_q` falls; the datapath registers hold.
    #[commit]
    pub fn up_pipe(&mut self) {
        if self.req.valid() {
            let req = self.req.consume();
            let prod = pure::booth4_mul::<N, R>(req.sign_a, req.sign_b, req.a, req.b);
            self.lo_q = prod.slice::<N>(0);
            self.hi_q = prod.slice::<N>(N);
            self.valid_q = true;
        } else {
            self.valid_q = false;
        }
    }
}
