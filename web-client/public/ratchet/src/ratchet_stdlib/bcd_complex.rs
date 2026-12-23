//! BCD (packed decimal digits) conversion/arithmetic and
//! complex Q-format arithmetic pure helpers.
//!
//! # Attribution / license
//!
//! Clean-room textbook implementation: binary-to-BCD by the
//! double-dabble (shift-and-add-3) algorithm, BCD-to-binary
//! by Horner evaluation, digitwise BCD add/subtract with the
//! +6 / -6 correction, and complex arithmetic in the
//! saturating Q-format shape censused from CMSIS-DSP
//! (Apache-2.0) `arm_cmplx_*_q15/q31` and KissFFT (BSD-3)
//! fixed-point complex multiply (arithmetic census 3,
//! stream C). No code was translated from any source;
//! SpinalHDL `Bcd` (LGPL) was not used. File-level license:
//! Apache-2.0; not covered by a blanket MIT grant.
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
//! # BCD contract
//!
//! A BCD value is a digit array `[Bits<4>; D]`, index 0 the
//! least significant digit (little-endian digit order). A
//! digit is valid iff it is `0..=9`. Every function that
//! consumes digits reports validity in its result tuple;
//! invalid input digits still produce the deterministic
//! digitwise/Horner result of the stated algorithm, but the
//! caller must check the validity flag before trusting it.
//! `bin_to_bcd` reports overflow when the input is
//! `>= 10^D`; the returned digits are then the low `D`
//! digits of the true decimal value (double-dabble drops
//! the overflowing high digits). `bcd_add` / `bcd_sub`
//! return the carry-out / borrow-out of the most
//! significant digit, so multi-precision chaining is
//! `bcd_add(lo, ..) -> carry -> bcd_add(hi, .., carry)`.
//! `bcd_cmp` assumes valid digits (documented, unchecked:
//! it is a plain lexicographic digit compare).
//!
//! # Complex Q contract
//!
//! Components are `i32` Q-format values with a caller-owned
//! fraction-bit count `frac` (`0..=31`, asserted where it
//! matters): real value `component / 2^frac`. Add/subtract/
//! conjugate/negate saturate per component to
//! `[i32::MIN, i32::MAX]` (CMSIS-DSP q31 shape; note
//! `conj`/`neg` of `i32::MIN` saturate to `i32::MAX`, they
//! do not wrap). Multiply forms the exact `i128` products
//! `re = a.re*b.re - a.im*b.im`,
//! `im = a.re*b.im + a.im*b.re`, rounds each component
//! right by `frac` bits with round-to-nearest-even on the
//! magnitude (symmetric about zero), then saturates to
//! `i32`. Rounding happens once, on the exact sum of
//! products (no per-product rounding); this differs from
//! CMSIS-DSP q31, which truncates each product first —
//! the single-rounding form is the stated contract here.
//! `cx_mul3_rne_sat` is the 3-multiply (Karatsuba-style)
//! form; it is bit-identical to `cx_mul_rne_sat` because
//! all intermediate sums are exact in `i128` before the
//! single rounding. `cx_mag2_rne_sat` returns
//! `re^2 + im^2` rounded/saturated the same way (result
//! scale `2^-frac`, i.e. it returns `|z|^2` in the same
//! Q format), and `cx_dot_rne_sat` is the conjugate dot
//! product `conj(a) * b` under the multiply contract.
//!
//! # Equivalence judge
//!
//! `tests/bcd_complex.rs`: exhaustive binary->BCD->binary
//! round-trip for all `u16` inputs at `D = 5` and all
//! values `< 10^4` at `D = 4` against decimal-string /
//! `u128` goldens; BCD add/sub exhaustive over all valid
//! 2-digit operand pairs with carry/borrow in; directed
//! overflow/invalid-digit corners; complex ops against an
//! exact `i128` rational golden over directed corners
//! (including `i32::MIN` saturation) and deterministic
//! randomized operands at several `frac` values, plus
//! mul-vs-mul3 bit-identity.

pub use pure::{
    bcd_add, bcd_cmp, bcd_is_valid, bcd_pack_u32, bcd_sub, bcd_to_bin, bcd_unpack_u32, bin_to_bcd,
    cx_add_sat, cx_conj_sat, cx_dot_rne_sat, cx_mag2_rne_sat, cx_mul3_rne_sat, cx_mul_rne_sat,
    cx_neg_sat, cx_sub_sat,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    fn digit(d: Bits<4>) -> u32 {
        d.to_u64() as u32
    }

    fn make_digit(v: u32) -> Bits<4> {
        Bits::<4>::from_u64((v & 0xf) as u64)
    }

    /// True iff every digit is `0..=9`.
    pub fn bcd_is_valid<const D: usize>(digits: [Bits<4>; D]) -> bool {
        let mut ok = true;
        let mut i = 0usize;
        while i < D {
            if digit(digits[i]) > 9 {
                ok = false;
            }
            i = i.wrapping_add(1);
        }
        ok
    }

    /// Binary to BCD by double-dabble (shift-and-add-3):
    /// for each input bit from most significant down, add 3
    /// to every digit `>= 5`, then shift the whole digit
    /// array left by one bit bringing the input bit in.
    /// Returns `(digits, overflow)`; `overflow` is true iff
    /// `v >= 10^D`, in which case `digits` holds the low
    /// `D` decimal digits. `D` must be at least 1
    /// (asserted). All 64 input bits are consumed, so
    /// `D >= 20` never overflows.
    pub fn bin_to_bcd<const D: usize>(v: u64) -> ([Bits<4>; D], bool) {
        assert!(D >= 1);
        let mut digits = [Bits::<4>::ZERO; D];
        let mut overflow = false;
        let mut bit = 64u32;
        while bit > 0 {
            bit = bit.wrapping_sub(1);
            // Add 3 to every digit >= 5.
            let mut i = 0usize;
            while i < D {
                let d = digit(digits[i]);
                if d >= 5 {
                    digits[i] = make_digit(d.wrapping_add(3));
                }
                i = i.wrapping_add(1);
            }
            // Shift left by one bit across digits; the bit
            // shifted out of the top digit is decimal
            // overflow (a digit >= 8 before the shift means
            // the value no longer fits in D digits).
            let mut carry = (v.wrapping_shr(bit) & 1) as u32;
            let mut j = 0usize;
            while j < D {
                let d = digit(digits[j]);
                let next_carry = d >> 3;
                digits[j] = make_digit((d << 1) | carry);
                carry = next_carry;
                j = j.wrapping_add(1);
            }
            if carry != 0 {
                overflow = true;
            }
        }
        (digits, overflow)
    }

    /// BCD to binary by Horner evaluation from the most
    /// significant digit. Returns `(value, valid)`. The
    /// value wraps modulo `2^64` if the decimal value does
    /// not fit (only possible for `D >= 20`); `valid` is
    /// false iff some digit exceeds 9, in which case the
    /// value is the Horner result of the raw digit values.
    pub fn bcd_to_bin<const D: usize>(digits: [Bits<4>; D]) -> (u64, bool) {
        let mut value = 0u64;
        let mut valid = true;
        let mut i = D;
        while i > 0 {
            i = i.wrapping_sub(1);
            let d = digit(digits[i]);
            if d > 9 {
                valid = false;
            }
            value = value.wrapping_mul(10).wrapping_add(d as u64);
        }
        (value, valid)
    }

    /// Digitwise BCD addition with the +6 correction:
    /// `a + b + carry_in` modulo `10^D`. Returns
    /// `(digits, carry_out, valid)` where `valid` reports
    /// that both operands were valid BCD. With valid
    /// inputs the result digits are valid.
    pub fn bcd_add<const D: usize>(
        a: [Bits<4>; D],
        b: [Bits<4>; D],
        carry_in: bool,
    ) -> ([Bits<4>; D], bool, bool) {
        let mut digits = [Bits::<4>::ZERO; D];
        let mut carry = carry_in as u32;
        let mut valid = true;
        let mut i = 0usize;
        while i < D {
            let da = digit(a[i]);
            let db = digit(b[i]);
            if da > 9 || db > 9 {
                valid = false;
            }
            let mut sum = da.wrapping_add(db).wrapping_add(carry);
            if sum > 9 {
                sum = sum.wrapping_add(6);
            }
            digits[i] = make_digit(sum);
            carry = sum >> 4;
            i = i.wrapping_add(1);
        }
        (digits, carry != 0, valid)
    }

    /// Digitwise BCD subtraction with the -6 correction:
    /// `a - b - borrow_in` modulo `10^D`. Returns
    /// `(digits, borrow_out, valid)`; `borrow_out` is true
    /// iff the true result is negative (the digits then
    /// hold the ten's-complement residue). With valid
    /// inputs the result digits are valid.
    pub fn bcd_sub<const D: usize>(
        a: [Bits<4>; D],
        b: [Bits<4>; D],
        borrow_in: bool,
    ) -> ([Bits<4>; D], bool, bool) {
        let mut digits = [Bits::<4>::ZERO; D];
        let mut borrow = borrow_in as u32;
        let mut valid = true;
        let mut i = 0usize;
        while i < D {
            let da = digit(a[i]);
            let db = digit(b[i]);
            if da > 9 || db > 9 {
                valid = false;
            }
            // diff in 0..=25 after the +16 bias; borrow iff
            // the unbiased difference was negative.
            let biased = da.wrapping_add(16).wrapping_sub(db).wrapping_sub(borrow);
            if biased < 16 {
                digits[i] = make_digit(biased.wrapping_sub(6));
                borrow = 1;
            } else {
                digits[i] = make_digit(biased.wrapping_sub(16));
                borrow = 0;
            }
            i = i.wrapping_add(1);
        }
        (digits, borrow != 0, valid)
    }

    /// Three-way compare of valid BCD operands: -1, 0, or
    /// 1 as `a < b`, `a == b`, `a > b`. Assumes valid
    /// digits; with invalid digits it is still the plain
    /// lexicographic digit compare.
    pub fn bcd_cmp<const D: usize>(a: [Bits<4>; D], b: [Bits<4>; D]) -> i32 {
        let mut result = 0i32;
        let mut i = D;
        while i > 0 {
            i = i.wrapping_sub(1);
            if result == 0 {
                let da = digit(a[i]);
                let db = digit(b[i]);
                if da < db {
                    result = -1;
                } else if da > db {
                    result = 1;
                }
            }
        }
        result
    }

    /// Pack up to 8 digits into a `u32`, digit `i` at bits
    /// `4*i..4*i+4` (the usual packed-BCD layout, least
    /// significant digit in the low nibble).
    pub fn bcd_pack_u32<const D: usize>(digits: [Bits<4>; D]) -> u32 {
        assert!(D <= 8);
        let mut packed = 0u32;
        let mut i = 0usize;
        while i < D {
            packed |= digit(digits[i]).wrapping_shl(4u32.wrapping_mul(i as u32));
            i = i.wrapping_add(1);
        }
        packed
    }

    /// Unpack the low `D` nibbles of a packed-BCD `u32`
    /// into a digit array (inverse of `bcd_pack_u32`).
    pub fn bcd_unpack_u32<const D: usize>(packed: u32) -> [Bits<4>; D] {
        assert!(D <= 8);
        let mut digits = [Bits::<4>::ZERO; D];
        let mut i = 0usize;
        while i < D {
            digits[i] = make_digit(packed.wrapping_shr(4u32.wrapping_mul(i as u32)));
            i = i.wrapping_add(1);
        }
        digits
    }

    fn sat_i32(v: i128) -> i32 {
        if v > 2147483647i128 {
            2147483647
        } else if v < -2147483648i128 {
            -2147483648
        } else {
            v as i32
        }
    }

    /// Round `v / 2^frac` to nearest, ties to even, on the
    /// magnitude (symmetric about zero), then saturate to
    /// `i32`. `frac` must be `<= 31` (asserted by callers
    /// through this helper).
    fn round_sat(v: i128, frac: u32) -> i32 {
        assert!(frac <= 31);
        if frac == 0 {
            return sat_i32(v);
        }
        let neg = v < 0;
        let mag = if neg { v.wrapping_neg() } else { v } as u128;
        let kept = mag.wrapping_shr(frac);
        let guard = mag.wrapping_shr(frac.wrapping_sub(1)) & 1 != 0;
        let sticky =
            frac >= 2 && mag & 1u128.wrapping_shl(frac.wrapping_sub(1)).wrapping_sub(1) != 0;
        let inc = guard && (sticky || kept & 1 != 0);
        let rounded = if inc { kept.wrapping_add(1) } else { kept };
        if neg {
            if rounded >= (1u128 << 31) {
                -2147483648
            } else {
                (rounded as i32).wrapping_neg()
            }
        } else if rounded > 2147483647 as u128 {
            2147483647
        } else {
            rounded as i32
        }
    }

    /// Saturating complex add, per component.
    pub fn cx_add_sat(a_re: i32, a_im: i32, b_re: i32, b_im: i32) -> (i32, i32) {
        (a_re.saturating_add(b_re), a_im.saturating_add(b_im))
    }

    /// Saturating complex subtract, per component.
    pub fn cx_sub_sat(a_re: i32, a_im: i32, b_re: i32, b_im: i32) -> (i32, i32) {
        (a_re.saturating_sub(b_re), a_im.saturating_sub(b_im))
    }

    /// Saturating conjugate `(re, -im)`; `--2147483648`
    /// saturates to `2147483647`.
    pub fn cx_conj_sat(re: i32, im: i32) -> (i32, i32) {
        (re, im.saturating_neg())
    }

    /// Saturating negation `(-re, -im)`.
    pub fn cx_neg_sat(re: i32, im: i32) -> (i32, i32) {
        (re.saturating_neg(), im.saturating_neg())
    }

    /// Complex multiply in Q format: exact products,
    /// single round-to-nearest-even by `frac` bits,
    /// saturate to `i32` per component. See the module
    /// contract.
    pub fn cx_mul_rne_sat(a_re: i32, a_im: i32, b_re: i32, b_im: i32, frac: u32) -> (i32, i32) {
        let re = (a_re as i128)
            .wrapping_mul(b_re as i128)
            .wrapping_sub((a_im as i128).wrapping_mul(b_im as i128));
        let im = (a_re as i128)
            .wrapping_mul(b_im as i128)
            .wrapping_add((a_im as i128).wrapping_mul(b_re as i128));
        (round_sat(re, frac), round_sat(im, frac))
    }

    /// Three-multiply complex multiply:
    /// `k1 = a.re*(b.re+b.im)`, `k2 = b.re*(a.im-a.re)`,
    /// `k3 = b.im*(a.re+a.im)`, `re = k1-k3`, `im = k1+k2`.
    /// Bit-identical to `cx_mul_rne_sat` (all sums exact
    /// in `i128` before the single rounding); the saving
    /// is one multiplier at the cost of wider pre-adders.
    pub fn cx_mul3_rne_sat(a_re: i32, a_im: i32, b_re: i32, b_im: i32, frac: u32) -> (i32, i32) {
        let k1 = (a_re as i128).wrapping_mul((b_re as i128).wrapping_add(b_im as i128));
        let k2 = (b_re as i128).wrapping_mul((a_im as i128).wrapping_sub(a_re as i128));
        let k3 = (b_im as i128).wrapping_mul((a_re as i128).wrapping_add(a_im as i128));
        (
            round_sat(k1.wrapping_sub(k3), frac),
            round_sat(k1.wrapping_add(k2), frac),
        )
    }

    /// Conjugate dot product `conj(a) * b` under the
    /// multiply contract (the FFT/DSP inner-product form).
    pub fn cx_dot_rne_sat(a_re: i32, a_im: i32, b_re: i32, b_im: i32, frac: u32) -> (i32, i32) {
        let re = (a_re as i128)
            .wrapping_mul(b_re as i128)
            .wrapping_add((a_im as i128).wrapping_mul(b_im as i128));
        let im = (a_re as i128)
            .wrapping_mul(b_im as i128)
            .wrapping_sub((a_im as i128).wrapping_mul(b_re as i128));
        (round_sat(re, frac), round_sat(im, frac))
    }

    /// Squared magnitude `re^2 + im^2`, rounded by `frac`
    /// bits (round-to-nearest-even) and saturated to
    /// `i32`, so the result is `|z|^2` in the same Q
    /// format as the input.
    pub fn cx_mag2_rne_sat(re: i32, im: i32, frac: u32) -> i32 {
        let v = (re as i128)
            .wrapping_mul(re as i128)
            .wrapping_add((im as i128).wrapping_mul(im as i128));
        round_sat(v, frac)
    }
}
