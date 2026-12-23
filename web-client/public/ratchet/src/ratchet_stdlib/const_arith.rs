//! Constant multiplication by canonical-signed-digit (CSD)
//! shift-add/subtract networks and constant division by
//! magic-number multiply-high, as `#[cl_pure]` pure helpers.
//! The constant is a const generic in every entry point, so a
//! synthesis/elaboration pass sees one fixed network per
//! instantiation: CSD digits are a function of the constant
//! alone, and the division magic parameters are computed by
//! the pure helpers below from the constant alone.
//!
//! # Attribution / license
//!
//! Authored clean-room implementation of textbook algorithms:
//! CSD recoding as in standard computer-arithmetic texts
//! (e.g. Parhami, *Computer Arithmetic*; Ercegovac & Lang,
//! *Digital Arithmetic*), and magic-number division by a
//! constant in the form popularized by Henry S. Warren Jr.,
//! *Hacker's Delight* (the multiplier/shift selection below
//! is derived from the correctness condition stated here, not
//! transcribed from that book's code or tables). Per the
//! arithmetic census, FloPoCo's constant-multiplier/divider
//! operators are an idea source only: no FloPoCo generated
//! output was used or translated. No other RTL or source was
//! translated. File-level license: MIT OR Apache-2.0, at the
//! licensee's option (the crate's dual license).
//!
//! # CSD recoding
//!
//! The canonical signed digit form of `C` writes
//! `C = sum_i d_i * 2^i` with digits `d_i` in `{-1, 0, 1}`,
//! no two adjacent digits nonzero, and the minimum possible
//! nonzero-digit count (never more than `popcount(C)`, and
//! at most `ceil((bits+1)/2)`). Recoding is the textbook
//! left-to-right-free iteration: while `v != 0`, emit
//! `d = 0` if `v` is even, `d = 1` if `v = 1 (mod 4)`,
//! `d = -1` if `v = 3 (mod 4)`, then `v := (v - d) / 2`.
//! For a `u64` constant the highest possible digit index is
//! 64 (`C = 2^64 - 1` recodes to `-1 + 2^64`, two nonzero
//! digits); digits above index 64 are zero. `C = 0` has all
//! digits zero, `C = 1` and powers of two have a single
//! digit `1`. The signed form recodes `|C|` and negates
//! every digit for `C < 0` (`C = i64::MIN` recodes to the
//! single digit `-1` at index 63).
//!
//! `const_mul_csd` is the shift-add/subtract network over
//! those digits: one shifted copy of `x` added or subtracted
//! per nonzero digit, accumulated in `i128`. Accumulation
//! wraps modulo `2^128`: individual terms can leave the
//! `i128` range (e.g. `C = 2^64 - 1`, `x = 2^64 - 1` has the
//! term `x * 2^64`), but the exact product is below `2^128`,
//! so the wrapped accumulator's bits are the exact product.
//! The signed form's exact product fits `i128` outright, and
//! wrapping accumulation is again exact modulo `2^128`.
//! `const_mul_csd_lo32` / `const_mul_csd_lo64` are the
//! wrapping low halves (signedness-independent, as in a
//! hardware `mul`).
//!
//! # Constant division (magic multiply-high)
//!
//! For an `n`-bit unsigned dividend and divisor `D >= 1`,
//! choose the smallest shift `s >= 0` such that, with
//! `M = ceil(2^(n+s) / D)` and error `e = M*D - 2^(n+s)`
//! (so `0 <= e < D`),
//!
//! ```text
//! e * (2^n - 1) < 2^(n+s).                          (*)
//! ```
//!
//! Then `floor(M*x / 2^(n+s)) = x / D` for every `x < 2^n`:
//! `M*x / 2^(n+s) = x/D + e*x / (D * 2^(n+s))`, the second
//! term is nonnegative and, by (*), below `1/D`, so it can
//! never push the sum across the next integer above `x/D`
//! (whose fractional part is at most `(D-1)/D`). Such an
//! `s` always exists with `s <= ceil(log2(D)) <= n`: there
//! `e < D <= 2^s`, hence `e*(2^n - 1) < 2^(n+s)`. This is
//! the Hacker's Delight magic-number construction; the
//! search above is the algorithm, evaluated in pure code on
//! the const-generic divisor (`div_magic_u32` /
//! `div_magic_u64` expose the parameters).
//!
//! Evaluation splits on whether `M` fits the dividend width:
//!
//! - `add = false` (`M < 2^n`): `q = ((M*x) >> n) >> s`
//!   (multiply-high, then shift).
//! - `add = true` (`M >= 2^n`): writing `M = 2^n + m`,
//!   `q = (x + ((m*x) >> n)) >> s`. The sum needs `n+1`
//!   bits; it is formed in the wider intermediate here
//!   (a width-`n` datapath would use the equivalent
//!   `((x - ((m*x) >> n)) >> 1) + ((m*x) >> n)` form
//!   before the final `s-1` shift when `s >= 1`).
//!
//! `D = 1` gives `(M, s, add) = (2^n, 0, true)` and powers
//! of two give `e = 0` at `s = 0` with `M = 2^(n-k)` for
//! `D = 2^k`; `div_const_*` nevertheless takes an explicit
//! shift path for `D = 1` and power-of-two `D`. `D = 0` is
//! rejected by an assertion in the magic-parameter helper
//! (every division/remainder entry point reaches it, except
//! the signed `D = -1` case below); there is no defined
//! quotient. Remainders are `x - q*D` from the quotient.
//!
//! Signed division truncates toward zero (C/Rust/RISC-V
//! `div` semantics): magnitudes divide through the unsigned
//! path, the quotient takes the xor of the signs, and the
//! remainder takes the dividend's sign. `INT_MIN / -1`
//! wraps to `INT_MIN` with remainder 0 (RISC-V semantics;
//! the magnitude quotient `2^(n-1)` is exact in the unsigned
//! path and negating it wraps). `D = -1` is that same
//! wrapping negation for every `x`.
//!
//! # Equivalence judge
//!
//! `tests/const_arith.rs`: CSD digit reconstruction
//! (`sum_i d_i 2^i = C`), no-adjacent-nonzero, and
//! nonzero-count `<= popcount` over directed constants
//! (0, 1, powers of two, `2^64 - 1`, alternating patterns,
//! signed corners incl. `i64::MIN`) plus deterministic
//! randomized constants; CSD multiply against native
//! `u128`/`i128` products randomized and at boundaries
//! (`C` near `2^64 - 1`, `x` maximal, low-half wrapping);
//! division/remainder against native `/` and `%` —
//! exhaustive over all `x < 2^16` for several `D < 256`
//! (the 16-bit subdomain of the 32-bit path), and
//! boundary-plus-randomized `x` for a divisor set including
//! 1, 3, 5, 7, 10, 100, 255, 256, 1000, 65535, `2^31 - 1`,
//! `2^31`, `2^32 - 1` (u32) and wide u64 divisors; signed
//! corners incl. `INT_MIN` with divisors `-1`, `1`, and
//! negative non-powers of two; magic parameters checked
//! against condition (*) and the evaluation formulas above;
//! `D = 0` panics. Formal: a hand-written SystemVerilog
//! twin in `tests/const_arith_formal/` (16-bit CSD multiply
//! by `0x9E37` as a shift-add/subtract network, 16-bit
//! magic division/remainder by 10) is checked by yosys SAT
//! against behavioral `*`, `/`, `%`: both miters PASS
//! (oss-cad-suite Yosys 0.72+30, 2026-12-22, 29 s wall for
//! both; recorded in that directory's `run.sh`).

pub use pure::{
    const_mul_csd, const_mul_csd_lo32, const_mul_csd_lo64, const_mul_csd_s, csd_digit, csd_digit_s,
    csd_nonzero_count, csd_nonzero_count_s, div_const_s32, div_const_s64, div_const_u32,
    div_const_u64, div_magic_u32, div_magic_u64, rem_const_s32, rem_const_s64, rem_const_u32,
    rem_const_u64,
};

#[ratchet::cl_pure]
pub mod pure {
    /// One CSD recoding step on the remaining value `v`:
    /// returns `(digit, (v - digit) / 2)`. `v` is `u128` so
    /// the `v + 1` of the `digit = -1` case cannot overflow
    /// for a `u64` constant (`v <= 2^64` during recoding).
    fn csd_step(v: u128) -> (i32, u128) {
        if v & 1 == 0 {
            (0, v >> 1)
        } else if v & 3 == 1 {
            (1, (v - 1) >> 1)
        } else {
            (-1, (v + 1) >> 1)
        }
    }

    /// CSD digit `i` of the unsigned constant `C`, in
    /// `{-1, 0, 1}`. Digits above index 64 are zero.
    pub fn csd_digit<const C: u64>(i: u32) -> i32 {
        csd_digit_rt(C, i)
    }

    fn csd_digit_rt(c: u64, i: u32) -> i32 {
        if i > 64 {
            return 0;
        }
        let mut v = c as u128;
        let mut k = 0u32;
        while k < i {
            let (_, next) = csd_step(v);
            v = next;
            k += 1;
        }
        let (d, _) = csd_step(v);
        d
    }

    /// CSD digit `i` of the signed constant `C`: the recoding
    /// of `|C|` with every digit negated when `C < 0`.
    pub fn csd_digit_s<const C: i64>(i: u32) -> i32 {
        let d = csd_digit_rt(C.unsigned_abs(), i);
        if C < 0 {
            d.wrapping_neg()
        } else {
            d
        }
    }

    /// Number of nonzero CSD digits of `C` — the number of
    /// shifted copies of `x` in the `const_mul_csd` network.
    /// Never exceeds `C.count_ones()`.
    pub fn csd_nonzero_count<const C: u64>() -> u32 {
        csd_nonzero_count_rt(C)
    }

    fn csd_nonzero_count_rt(c: u64) -> u32 {
        let mut v = c as u128;
        let mut count = 0u32;
        while v != 0 {
            let (d, next) = csd_step(v);
            if d != 0 {
                count += 1;
            }
            v = next;
        }
        count
    }

    /// Number of nonzero CSD digits of the signed constant
    /// `C` (the count for `|C|`).
    pub fn csd_nonzero_count_s<const C: i64>() -> u32 {
        csd_nonzero_count_rt(C.unsigned_abs())
    }

    /// Exact product `C * x` as a CSD shift-add/subtract
    /// network over the digits of `C`, accumulated in `i128`
    /// wrapping modulo `2^128` (see module docs: the exact
    /// product is below `2^128`, so the wrapped bits are
    /// exact). `C = 0` gives 0, `C = 1` gives `x`, a power
    /// of two gives the single shift `x << k`.
    pub fn const_mul_csd<const C: u64>(x: u64) -> u128 {
        let mut v = C as u128;
        let mut acc: i128 = 0;
        let mut i = 0u32;
        while v != 0 {
            let (d, next) = csd_step(v);
            if d == 1 {
                acc = acc.wrapping_add((x as i128).wrapping_shl(i));
            } else if d == -1 {
                acc = acc.wrapping_sub((x as i128).wrapping_shl(i));
            }
            v = next;
            i += 1;
        }
        acc as u128
    }

    /// Exact signed product `C * x` as a CSD
    /// shift-add/subtract network over the signed digits of
    /// `C` (recoding of `|C|`, negated for `C < 0`),
    /// accumulated in `i128` wrapping modulo `2^128`; the
    /// exact product fits `i128`, so the result is exact.
    pub fn const_mul_csd_s<const C: i64>(x: i64) -> i128 {
        let mut v = C.unsigned_abs() as u128;
        let mut acc: i128 = 0;
        let mut i = 0u32;
        while v != 0 {
            let (d, next) = csd_step(v);
            // Signed digit: negate the magnitude digit when
            // C < 0. add = (digit == 1) after negation.
            let add = (d == 1) != (C < 0);
            if d != 0 {
                if add {
                    acc = acc.wrapping_add((x as i128).wrapping_shl(i));
                } else {
                    acc = acc.wrapping_sub((x as i128).wrapping_shl(i));
                }
            }
            v = next;
            i += 1;
        }
        acc
    }

    /// Wrapping low 32 bits of `C * x` (the CSD network
    /// truncated to 32 bits).
    pub fn const_mul_csd_lo32<const C: u64>(x: u32) -> u32 {
        const_mul_csd::<C>(x as u64) as u32
    }

    /// Wrapping low 64 bits of `C * x` (the CSD network
    /// truncated to 64 bits).
    pub fn const_mul_csd_lo64<const C: u64>(x: u64) -> u64 {
        const_mul_csd::<C>(x) as u64
    }

    /// Magic parameters `(M, s, add)` for unsigned division
    /// of an `n`-bit dividend by `d` (module docs, condition
    /// (*)): smallest `s >= 0` with `M = ceil(2^(n+s) / d)`
    /// and `(M*d - 2^(n+s)) * (2^n - 1) < 2^(n+s)`;
    /// `add` is `M >= 2^n`. Panics on `d = 0`.
    fn magic_params(n: u32, d: u128) -> (u128, u32, bool) {
        assert!(d != 0, "const division by zero divisor");
        let max_x = 1u128.wrapping_shl(n).wrapping_sub(1);
        let mut s = 0u32;
        loop {
            let total = n + s;
            // M = ceil(2^total / d) = (2^total - 1) / d + 1.
            // 2^total - 1 is representable even at total = 128.
            let mask = if total >= 128 {
                !0u128
            } else {
                1u128.wrapping_shl(total).wrapping_sub(1)
            };
            let m = mask / d + 1;
            // e = M*d - 2^total, in [0, d); wrapping keeps
            // the total = 128 corner exact modulo 2^128.
            let pow = if total >= 128 {
                0
            } else {
                1u128.wrapping_shl(total)
            };
            let e = m.wrapping_mul(d).wrapping_sub(pow);
            // Condition (*); at total = 128 the right side is
            // 2^128, above every representable left side.
            let ok = total >= 128 || e.wrapping_mul(max_x) < 1u128.wrapping_shl(total);
            if ok {
                return (m, s, m >= 1u128.wrapping_shl(n));
            }
            s += 1;
            // s <= ceil(log2(d)) <= n always satisfies (*),
            // so the loop returns by s = n at the latest.
            assert!(s <= n, "magic parameter search overran");
        }
    }

    /// Magic parameters `(multiplier, shift, add)` for
    /// `div_const_u32::<D>`: `multiplier` is the full `M`
    /// (which may be `2^32` or above, hence `u64`), `shift`
    /// is `s`, and `add` selects the add-correction
    /// evaluation form (module docs). Panics if `D = 0`.
    pub fn div_magic_u32<const D: u32>() -> (u64, u32, bool) {
        let (m, s, add) = magic_params(32, D as u128);
        (m as u64, s, add)
    }

    /// Magic parameters `(multiplier, shift, add)` for
    /// `div_const_u64::<D>`; `multiplier` is the full `M`
    /// (which may be `2^64` or above, hence `u128`).
    /// Panics if `D = 0`.
    pub fn div_magic_u64<const D: u64>() -> (u128, u32, bool) {
        magic_params(64, D as u128)
    }

    /// `x / D` for `u32` by magic multiply-high (explicit
    /// shift path for `D = 1` and power-of-two `D`).
    /// Panics if `D = 0`.
    pub fn div_const_u32<const D: u32>(x: u32) -> u32 {
        div_u32_rt(x, D)
    }

    fn div_u32_rt(x: u32, d: u32) -> u32 {
        assert!(d != 0, "const division by zero divisor");
        if d & d.wrapping_sub(1) == 0 {
            // d = 2^k (including d = 1, k = 0).
            return x.wrapping_shr(d.trailing_zeros());
        }
        let (m128, s, add) = magic_params(32, d as u128);
        let m = m128 as u64;
        if add {
            let hi = m.wrapping_sub(1u64 << 32).wrapping_mul(x as u64) >> 32;
            (x as u64).wrapping_add(hi).wrapping_shr(s) as u32
        } else {
            (m.wrapping_mul(x as u64) >> 32).wrapping_shr(s) as u32
        }
    }

    /// `x % D` for `u32`, as `x - (x / D) * D` over the
    /// magic quotient. Panics if `D = 0`.
    pub fn rem_const_u32<const D: u32>(x: u32) -> u32 {
        x - div_u32_rt(x, D).wrapping_mul(D)
    }

    /// `x / D` for `u64` by magic multiply-high with a
    /// `u128` intermediate (explicit shift path for `D = 1`
    /// and power-of-two `D`). Panics if `D = 0`.
    pub fn div_const_u64<const D: u64>(x: u64) -> u64 {
        div_u64_rt(x, D)
    }

    fn div_u64_rt(x: u64, d: u64) -> u64 {
        assert!(d != 0, "const division by zero divisor");
        if d & d.wrapping_sub(1) == 0 {
            return x.wrapping_shr(d.trailing_zeros());
        }
        let (m, s, add) = magic_params(64, d as u128);
        if add {
            let hi = m.wrapping_sub(1u128 << 64).wrapping_mul(x as u128) >> 64;
            (x as u128).wrapping_add(hi).wrapping_shr(s) as u64
        } else {
            (m.wrapping_mul(x as u128) >> 64).wrapping_shr(s) as u64
        }
    }

    /// `x % D` for `u64`, as `x - (x / D) * D` over the
    /// magic quotient. Panics if `D = 0`.
    pub fn rem_const_u64<const D: u64>(x: u64) -> u64 {
        x - div_u64_rt(x, D).wrapping_mul(D)
    }

    /// Signed `x / D` truncating toward zero, via the
    /// unsigned magic path on magnitudes. `D = -1` is
    /// wrapping negation (`i32::MIN / -1 = i32::MIN`).
    /// Panics if `D = 0`.
    pub fn div_const_s32<const D: i32>(x: i32) -> i32 {
        assert!(D != 0, "const division by zero divisor");
        if D == -1 {
            return x.wrapping_neg();
        }
        let q = div_u32_rt(x.unsigned_abs(), D.unsigned_abs());
        if (x < 0) != (D < 0) {
            (q as i32).wrapping_neg()
        } else {
            q as i32
        }
    }

    /// Signed `x % D`: sign of the dividend, magnitude
    /// `|x| % |D|`; `x % -1 = 0` including `i32::MIN`.
    /// Panics if `D = 0`.
    pub fn rem_const_s32<const D: i32>(x: i32) -> i32 {
        assert!(D != 0, "const division by zero divisor");
        if D == -1 {
            return 0;
        }
        let r = x.unsigned_abs()
            - div_u32_rt(x.unsigned_abs(), D.unsigned_abs()).wrapping_mul(D.unsigned_abs());
        if x < 0 {
            (r as i32).wrapping_neg()
        } else {
            r as i32
        }
    }

    /// Signed `x / D` truncating toward zero, via the
    /// unsigned magic path on magnitudes. `D = -1` is
    /// wrapping negation (`i64::MIN / -1 = i64::MIN`).
    /// Panics if `D = 0`.
    pub fn div_const_s64<const D: i64>(x: i64) -> i64 {
        assert!(D != 0, "const division by zero divisor");
        if D == -1 {
            return x.wrapping_neg();
        }
        let q = div_u64_rt(x.unsigned_abs(), D.unsigned_abs());
        if (x < 0) != (D < 0) {
            (q as i64).wrapping_neg()
        } else {
            q as i64
        }
    }

    /// Signed `x % D`: sign of the dividend, magnitude
    /// `|x| % |D|`; `x % -1 = 0` including `i64::MIN`.
    /// Panics if `D = 0`.
    pub fn rem_const_s64<const D: i64>(x: i64) -> i64 {
        assert!(D != 0, "const division by zero divisor");
        if D == -1 {
            return 0;
        }
        let r = x.unsigned_abs()
            - div_u64_rt(x.unsigned_abs(), D.unsigned_abs()).wrapping_mul(D.unsigned_abs());
        if x < 0 {
            (r as i64).wrapping_neg()
        } else {
            r as i64
        }
    }
}
