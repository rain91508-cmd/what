//! Reed-Solomon coding over GF(2^8) (polynomial 0x11d,
//! primitive element alpha = 2): systematic encoding, an
//! error-and-erasure decoder (syndrome, Berlekamp-Massey,
//! Chien search, Forney magnitudes), and a separate
//! erasure-only matrix codec (Cauchy matrix form).
//!
//! # Attribution / license
//!
//! The erasure matrix form and GF(2^8)/0x11d conventions
//! follow ISA-L `erasure_code/ec_base.c`
//! (`gf_gen_cauchy1_matrix`, `gf_invert_matrix`; Intel,
//! BSD-3-Clause): identity rows for data shards, Cauchy
//! parity rows `inv(i XOR j)`. The error decoder is the
//! textbook syndrome/Berlekamp-Massey/Chien/Forney pipeline
//! (the censused logikbench RS decoder, MIT, is the same
//! pipeline at GF(2^10) for a fixed RS(544,514) code; no
//! code was translated from it). Authored implementation;
//! file-level license: MIT OR Apache-2.0, at the licensee's
//! option (the crate's dual license).
//!
//! # Erasure recovery is not error decoding
//!
//! These are two different contracts and must not be
//! conflated:
//!
//! - **Erasure** (`rs_erasure_parity` /
//!   `rs_erasure_recover`): the *positions* of the lost
//!   shards are known. Any `K` of the `K + M` shards
//!   reconstruct the data (the Cauchy matrix is MDS), so up
//!   to `M` losses are recoverable. It cannot detect or
//!   correct a shard that is present but wrong: a corrupted
//!   surviving shard silently corrupts the result.
//! - **Error decoding** (`rs_decode` /
//!   `rs_decode_erasures`): positions are unknown. With
//!   `NSYM = N - K` parity symbols the decoder corrects any
//!   combination of `e` errors and `s` erasures with
//!   `2e + s <= NSYM` (an unknown-position error costs two
//!   parity symbols, a known-position erasure costs one).
//!   Beyond that bound it reports `success = false` when it
//!   can detect the failure (locator degree/root-count
//!   mismatch or residual syndrome); as with every bounded-
//!   distance decoder, some beyond-bound patterns
//!   miscorrect to a different valid codeword and are
//!   undetectable in principle.
//!
//! The two codecs also use different parity constructions
//! (Cauchy matrix vs generator polynomial) and their
//! codewords are **not** interchangeable, even at the same
//! `K`/`M`/`NSYM`.
//!
//! # Conventions
//!
//! Codewords are descending-coefficient polynomials:
//! `codeword[0]` is the highest-degree coefficient, the
//! message occupies the first `K` symbols and parity the
//! last `NSYM`. The generator polynomial is
//! `g(x) = prod_{i=0}^{NSYM-1} (x - alpha^(fcr+i))` with
//! first consecutive root `fcr` (0 and 1 are the common
//! choices; both are supported and tested — encoder and
//! decoder must agree). `N <= 255`, `NSYM <= 64` (decoder
//! scratch bound, so `t = NSYM/2 <= 32` correctable errors),
//! erasure-matrix recovery `K <= 32` (matrix scratch bound).
//! `rs_gf_inv(0) = 0` / `rs_gf_div(a, 0) = 0` are
//! total-function conventions, not field operations.
//!
//! The pure helpers are fully combinational transcriptions
//! of the algorithms (data-dependent loops unrolled by
//! their bounds); a hardware design would typically
//! sequence the decoder phases in an FSM over a codeword
//! buffer. No such component is provided here.
//!
//! # Equivalence judge
//!
//! See `tests/rs.rs`: a directed known-answer codeword
//! (16-byte message, `NSYM = 10`, `fcr = 0`) with zero
//! syndromes; seeded-random corruption sweeps — for several
//! `(K, NSYM, fcr)` including `N = 255`, every error count
//! `0..=t`, erasure counts `0..=NSYM`, and mixed
//! `2e + s = NSYM` patterns recover the exact original
//! codeword; `t + 1` errors are never silently accepted as
//! the original (detected or miscorrected, counted);
//! erasure-matrix recovery from every surviving-shard
//! subset at small `K`/`M` (MDS sweep) and seeded-random
//! subsets at `K = 16, M = 8`.

use ratchet::ClTrace;

pub use pure::{
    rs_decode, rs_decode_erasures, rs_encode, rs_erasure_coeff, rs_erasure_parity,
    rs_erasure_recover, rs_gf_div, rs_gf_exp, rs_gf_inv, rs_gf_log, rs_gf_mul, rs_gf_pow,
    rs_syndromes,
};

/// Result of `rs_decode` / `rs_decode_erasures`. On
/// `success = false` the codeword is the unmodified input
/// and `errors_corrected` is 0. On success
/// `errors_corrected` counts the located error/erasure
/// positions (including erasure positions whose value
/// happened to be already correct).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct RsDecoded<const N: usize> {
    pub codeword: [u8; N],
    pub errors_corrected: u32,
    pub success: bool,
}

/// Result of `rs_erasure_recover`. On `success = false`
/// (duplicate or out-of-range shard indices, or a singular
/// surviving matrix) `data` is zeroed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct RsErasureDecoded<const K: usize> {
    pub data: [u8; K],
    pub success: bool,
}

#[ratchet::cl_pure]
pub mod pure {
    pub use super::{RsDecoded, RsErasureDecoded};

    // GF(2^8) over 0x11d, alpha = 2 (self-contained; the
    // same field as `gf::gf8_mul_rs`, duplicated so this
    // module lands independently).

    /// GF(2^8) multiplication modulo 0x11d.
    pub fn rs_gf_mul(a: u8, b: u8) -> u8 {
        let mut result = 0u8;
        let mut aa = a;
        let mut bb = b;
        let mut i = 0u32;
        while i < 8 {
            if bb & 1 != 0 {
                result ^= aa;
            }
            let shifted = aa.wrapping_shl(1);
            aa = if aa & 0x80 != 0 {
                shifted ^ 0x1d
            } else {
                shifted
            };
            bb = bb.wrapping_shr(1);
            i = i.wrapping_add(1);
        }
        result
    }

    /// GF(2^8) power `a^exp`; `0^0 = 1`.
    pub fn rs_gf_pow(a: u8, exp: u32) -> u8 {
        let mut result = 1u8;
        let mut base = a;
        let mut e = exp;
        while e > 0 {
            if e & 1 != 0 {
                result = rs_gf_mul(result, base);
            }
            base = rs_gf_mul(base, base);
            e = e.wrapping_shr(1);
        }
        result
    }

    /// Inverse in GF(2^8)/0x11d as `a^254`, with
    /// `inv(0) = 0`.
    pub fn rs_gf_inv(a: u8) -> u8 {
        if a == 0 {
            0
        } else {
            rs_gf_pow(a, 254)
        }
    }

    /// GF(2^8) division `a / b`, with `a / 0 = 0`.
    pub fn rs_gf_div(a: u8, b: u8) -> u8 {
        if b == 0 {
            0
        } else {
            rs_gf_mul(a, rs_gf_inv(b))
        }
    }

    /// `alpha^e` for the primitive element `alpha = 2`;
    /// the exponent is taken modulo 255.
    pub fn rs_gf_exp(e: u32) -> u8 {
        rs_gf_pow(2, e % 255)
    }

    fn alpha_pow_signed(e: i32) -> u8 {
        let mut r = e;
        while r < 0 {
            r = r.wrapping_add(255);
        }
        rs_gf_exp(r as u32)
    }

    /// Discrete log base `alpha = 2`: the `e` in `0..255`
    /// with `alpha^e = a`. Asserts `a != 0`.
    pub fn rs_gf_log(a: u8) -> u32 {
        assert!(a != 0);
        let mut e = 0u32;
        let mut v = 1u8;
        while v != a {
            v = rs_gf_mul(v, 2);
            e = e.wrapping_add(1);
        }
        e
    }

    // Generator polynomial, descending coefficients,
    // length NSYM+1 in a fixed scratch array (NSYM <= 64).
    fn generator(nsym: usize, fcr: u32) -> [u8; 65] {
        let mut g = [0u8; 65];
        g[0] = 1;
        let mut len = 1usize; // current coefficient count
        let mut i = 0usize;
        while i < nsym {
            let root = rs_gf_exp(fcr.wrapping_add(i as u32));
            // Multiply by (x + root), descending form.
            let mut next = [0u8; 65];
            next[0] = g[0];
            let mut j = 1usize;
            while j < len {
                next[j] = g[j] ^ rs_gf_mul(root, g[j - 1]);
                j = j.wrapping_add(1);
            }
            next[len] = rs_gf_mul(root, g[len - 1]);
            g = next;
            len = len.wrapping_add(1);
            i = i.wrapping_add(1);
        }
        g
    }

    /// Systematic Reed-Solomon encoding: returns the
    /// `N`-symbol codeword `message || parity` with
    /// `NSYM = N - K` parity symbols and generator roots
    /// `alpha^fcr .. alpha^(fcr+NSYM-1)`. Requires
    /// `1 <= K < N <= 255`, `NSYM <= 64`, `fcr < 255`
    /// (asserted).
    pub fn rs_encode<const K: usize, const N: usize>(message: [u8; K], fcr: u32) -> [u8; N] {
        assert!(K >= 1 && N > K && N <= 255);
        let nsym = N - K;
        assert!(nsym <= 64 && fcr < 255);
        let g = generator(nsym, fcr);
        let mut out = [0u8; N];
        let mut i = 0usize;
        while i < K {
            out[i] = message[i];
            i = i.wrapping_add(1);
        }
        // Polynomial long division of message * x^NSYM by g;
        // the remainder left in the parity positions is the
        // parity (subtraction = XOR in characteristic 2).
        let mut work = out;
        let mut i = 0usize;
        while i < K {
            let coef = work[i];
            if coef != 0 {
                let mut j = 0usize;
                while j <= nsym {
                    work[i + j] ^= rs_gf_mul(g[j], coef);
                    j = j.wrapping_add(1);
                }
            }
            i = i.wrapping_add(1);
        }
        let mut i = K;
        while i < N {
            out[i] = work[i];
            i = i.wrapping_add(1);
        }
        out
    }

    /// Syndromes `S_i = C(alpha^(fcr+i))` for
    /// `i in 0..NSYM`, evaluating the descending-coefficient
    /// codeword polynomial. All zero iff the codeword is
    /// valid (for the matching `fcr`).
    pub fn rs_syndromes<const N: usize, const NSYM: usize>(
        codeword: [u8; N],
        fcr: u32,
    ) -> [u8; NSYM] {
        assert!(NSYM >= 1 && NSYM <= 64 && fcr < 255);
        let mut out = [0u8; NSYM];
        let mut i = 0usize;
        while i < NSYM {
            let x = rs_gf_exp(fcr.wrapping_add(i as u32));
            let mut acc = 0u8;
            let mut j = 0usize;
            while j < N {
                acc = rs_gf_mul(acc, x) ^ codeword[j];
                j = j.wrapping_add(1);
            }
            out[i] = acc;
            i = i.wrapping_add(1);
        }
        out
    }

    // Evaluate an ascending-coefficient polynomial
    // (coeffs[0] constant term) of degree `deg` at `x`.
    fn eval_asc(coeffs: [u8; 65], deg: usize, x: u8) -> u8 {
        let mut acc = coeffs[deg];
        let mut i = deg;
        while i > 0 {
            i = i.wrapping_sub(1);
            acc = rs_gf_mul(acc, x) ^ coeffs[i];
        }
        acc
    }

    fn degree(coeffs: [u8; 65]) -> usize {
        let mut d = 64usize;
        while d > 0 && coeffs[d] == 0 {
            d = d.wrapping_sub(1);
        }
        d
    }

    /// Error-and-erasure decoding. `erasures` lists known-
    /// bad positions (distinct, `< N`); unknown errors are
    /// located by Berlekamp-Massey + Chien search and
    /// corrected by Forney magnitudes. Corrects any pattern
    /// with `2e + s <= NSYM`. Requires `N <= 255`,
    /// `1 <= NSYM <= 64`, `NSYM < N`, `fcr < 255`
    /// (asserted). Failure (too many erasures, invalid or
    /// duplicate erasure positions, locator/root mismatch,
    /// residual syndrome) returns `success = false` with
    /// the input unmodified.
    pub fn rs_decode_erasures<const N: usize, const NSYM: usize, const S: usize>(
        codeword: [u8; N],
        erasures: [u32; S],
        fcr: u32,
    ) -> RsDecoded<N> {
        assert!(N >= 2 && N <= 255 && NSYM >= 1 && NSYM <= 64 && NSYM < N && fcr < 255);
        let fail = RsDecoded {
            codeword,
            errors_corrected: 0,
            success: false,
        };
        if S > NSYM {
            return fail;
        }
        // Validate erasure positions: in range, distinct.
        let mut i = 0usize;
        while i < S {
            if erasures[i] >= N as u32 {
                return fail;
            }
            let mut j = i.wrapping_add(1);
            while j < S {
                if erasures[j] == erasures[i] {
                    return fail;
                }
                j = j.wrapping_add(1);
            }
            i = i.wrapping_add(1);
        }
        let synd = rs_syndromes::<N, NSYM>(codeword, fcr);
        let mut synd_zero = true;
        let mut i = 0usize;
        while i < NSYM {
            if synd[i] != 0 {
                synd_zero = false;
            }
            i = i.wrapping_add(1);
        }
        if synd_zero && S == 0 {
            return RsDecoded {
                codeword,
                errors_corrected: 0,
                success: true,
            };
        }
        // Erasure locator Gamma(x) = prod (1 - X_j x),
        // X_j = alpha^(N-1-pos), ascending coefficients.
        let mut gamma = [0u8; 65];
        gamma[0] = 1;
        let mut gamma_deg = 0usize;
        let mut i = 0usize;
        while i < S {
            let x = alpha_pow_signed((N as i32 - 1).wrapping_sub(erasures[i] as i32));
            let mut next = [0u8; 65];
            let mut j = 0usize;
            while j <= gamma_deg {
                next[j] ^= gamma[j];
                next[j + 1] ^= rs_gf_mul(x, gamma[j]);
                j = j.wrapping_add(1);
            }
            gamma = next;
            gamma_deg = gamma_deg.wrapping_add(1);
            i = i.wrapping_add(1);
        }
        // Forney syndromes: (S(x) * Gamma(x)) mod x^NSYM with
        // the first S coefficients dropped; Berlekamp-Massey
        // runs on the remaining NSYM - S values.
        let fs_len = NSYM - S;
        let mut fs = [0u8; 64];
        let mut i = 0usize;
        while i < fs_len {
            let mut acc = 0u8;
            let mut j = 0usize;
            while j <= gamma_deg && j <= i + S {
                acc ^= rs_gf_mul(gamma[j], synd[i + S - j]);
                j = j.wrapping_add(1);
            }
            fs[i] = acc;
            i = i.wrapping_add(1);
        }
        // Berlekamp-Massey: shortest recurrence C (ascending,
        // C[0] = 1) generating the Forney syndrome sequence.
        let mut c = [0u8; 65];
        c[0] = 1;
        let mut b_poly = [0u8; 65];
        b_poly[0] = 1;
        let mut l: usize = 0;
        let mut m: usize = 1;
        let mut b_val: u8 = 1;
        let mut i = 0usize;
        while i < fs_len {
            let mut d = fs[i];
            let mut j = 1usize;
            while j <= l {
                d ^= rs_gf_mul(c[j], fs[i - j]);
                j = j.wrapping_add(1);
            }
            if d == 0 {
                m = m.wrapping_add(1);
            } else if 2 * l <= i {
                let t_poly = c;
                let coef = rs_gf_div(d, b_val);
                let mut j = 0usize;
                while j + m <= 64 && j <= degree(b_poly) {
                    c[j + m] ^= rs_gf_mul(coef, b_poly[j]);
                    j = j.wrapping_add(1);
                }
                l = i.wrapping_add(1).wrapping_sub(l);
                b_poly = t_poly;
                b_val = d;
                m = 1;
            } else {
                let coef = rs_gf_div(d, b_val);
                let mut j = 0usize;
                while j + m <= 64 && j <= degree(b_poly) {
                    c[j + m] ^= rs_gf_mul(coef, b_poly[j]);
                    j = j.wrapping_add(1);
                }
                m = m.wrapping_add(1);
            }
            i = i.wrapping_add(1);
        }
        // Combined locator Lambda = C * Gamma.
        let c_deg = degree(c);
        if 2 * c_deg > fs_len {
            return fail;
        }
        let mut lam = [0u8; 65];
        let mut i = 0usize;
        while i <= c_deg {
            let mut j = 0usize;
            while j <= gamma_deg {
                lam[i + j] ^= rs_gf_mul(c[i], gamma[j]);
                j = j.wrapping_add(1);
            }
            i = i.wrapping_add(1);
        }
        let lam_deg = degree(lam);
        // Error evaluator Omega = (S * Lambda) mod x^NSYM.
        let mut omega = [0u8; 65];
        let mut i = 0usize;
        while i < NSYM {
            let mut acc = 0u8;
            let mut j = 0usize;
            while j <= lam_deg && j <= i {
                acc ^= rs_gf_mul(lam[j], synd[i - j]);
                j = j.wrapping_add(1);
            }
            omega[i] = acc;
            i = i.wrapping_add(1);
        }
        // Chien search + Forney magnitudes. Position `pos`
        // is in error iff Lambda(X^-1) = 0 with
        // X = alpha^(N-1-pos); the magnitude is
        // X^(1-fcr) * Omega(X^-1) / Lambda'(X^-1).
        let mut out = codeword;
        let mut found: u32 = 0;
        let mut pos = 0usize;
        while pos < N {
            let x_inv = alpha_pow_signed((pos as i32).wrapping_sub(N as i32 - 1));
            if eval_asc(lam, lam_deg, x_inv) == 0 {
                found = found.wrapping_add(1);
                let x = alpha_pow_signed((N as i32 - 1).wrapping_sub(pos as i32));
                let num = eval_asc(omega, NSYM - 1, x_inv);
                // Lambda'(x) = sum over odd i of lam[i] x^(i-1)
                // (characteristic 2); Horner in x^2.
                let x_inv_sq = rs_gf_mul(x_inv, x_inv);
                let mut den = 0u8;
                let mut idx = lam_deg;
                if idx % 2 == 0 {
                    idx = idx.wrapping_sub(1);
                }
                // idx is the largest odd index <= lam_deg
                // (or underflows the loop when lam_deg = 0,
                // which cannot reach here: a root was found).
                let mut first = true;
                while first || idx >= 1 {
                    first = false;
                    den = rs_gf_mul(den, x_inv_sq) ^ lam[idx];
                    if idx < 2 {
                        break;
                    }
                    idx = idx.wrapping_sub(2);
                }
                if den == 0 {
                    return fail;
                }
                // X^(1-fcr): exponent taken modulo 255.
                let factor = rs_gf_pow(x, (256u32.wrapping_sub(fcr)) % 255);
                let mag = rs_gf_mul(factor, rs_gf_div(num, den));
                out[pos] ^= mag;
            }
            pos = pos.wrapping_add(1);
        }
        if found as usize != lam_deg {
            return fail;
        }
        // Residual syndrome check: never claim success on a
        // word that is not a codeword.
        let check = rs_syndromes::<N, NSYM>(out, fcr);
        let mut i = 0usize;
        while i < NSYM {
            if check[i] != 0 {
                return fail;
            }
            i = i.wrapping_add(1);
        }
        RsDecoded {
            codeword: out,
            errors_corrected: found,
            success: true,
        }
    }

    /// Error-only decoding: `rs_decode_erasures` with no
    /// known erasure positions. Corrects up to
    /// `t = NSYM / 2` errors.
    pub fn rs_decode<const N: usize, const NSYM: usize>(
        codeword: [u8; N],
        fcr: u32,
    ) -> RsDecoded<N> {
        rs_decode_erasures::<N, NSYM, 0>(codeword, [], fcr)
    }

    // ================= erasure matrix codec =================

    /// Cauchy erasure-matrix coefficient: shard `shard`
    /// (0-based; shards `0..K` are the data itself, shards
    /// `K..K+M` are parity) as a combination of data symbol
    /// `j`: `delta(shard, j)` for data shards,
    /// `inv(shard XOR j)` for parity shards (ISA-L
    /// `gf_gen_cauchy1_matrix` form; `shard != j` there
    /// because `shard >= K > j`, so the inverse exists).
    /// Requires `shard <= 255`, `j <= 255` (asserted).
    pub fn rs_erasure_coeff(shard: u32, j: u32, k: u32) -> u8 {
        assert!(shard <= 255 && j <= 255);
        if shard < k {
            if shard == j {
                1
            } else {
                0
            }
        } else {
            rs_gf_inv((shard ^ j) as u8)
        }
    }

    /// Erasure parity shards: `M` parity symbols, each the
    /// Cauchy combination of the `K` data symbols. Any `K`
    /// of the `K + M` shards reconstruct the data. Requires
    /// `K >= 1`, `M >= 1`, `K + M <= 256` (asserted).
    /// Erasure-only: this detects nothing; see module docs.
    pub fn rs_erasure_parity<const K: usize, const M: usize>(data: [u8; K]) -> [u8; M] {
        assert!(K >= 1 && M >= 1 && K + M <= 256);
        let mut out = [0u8; M];
        let mut i = 0usize;
        while i < M {
            let shard = (K + i) as u32;
            let mut acc = 0u8;
            let mut j = 0usize;
            while j < K {
                acc ^= rs_gf_mul(rs_erasure_coeff(shard, j as u32, K as u32), data[j]);
                j = j.wrapping_add(1);
            }
            out[i] = acc;
            i = i.wrapping_add(1);
        }
        out
    }

    /// Erasure recovery from exactly `K` surviving shards:
    /// `indices[i]` is the shard index of `values[i]`
    /// (data shards `0..K`, parity shards `K..K+M` for the
    /// `M` used at encoding; only the indices matter here).
    /// Inverts the surviving Cauchy submatrix by
    /// Gauss-Jordan elimination. Requires `1 <= K <= 32`
    /// (asserted, matrix scratch bound). Duplicate or
    /// out-of-range (`> 255`) indices, or a singular matrix,
    /// return `success = false`. A present-but-corrupted
    /// shard is **not** detected (erasure contract).
    pub fn rs_erasure_recover<const K: usize>(
        indices: [u32; K],
        values: [u8; K],
    ) -> RsErasureDecoded<K> {
        assert!(K >= 1 && K <= 32);
        let fail = RsErasureDecoded {
            data: [0u8; K],
            success: false,
        };
        let mut i = 0usize;
        while i < K {
            if indices[i] > 255 {
                return fail;
            }
            let mut j = i.wrapping_add(1);
            while j < K {
                if indices[j] == indices[i] {
                    return fail;
                }
                j = j.wrapping_add(1);
            }
            i = i.wrapping_add(1);
        }
        // Augmented matrix [A | I], K rows, stride 64
        // (K coefficient columns + K inverse columns).
        let mut mat = [0u8; 2048];
        let mut r = 0usize;
        while r < K {
            let mut j = 0usize;
            while j < K {
                mat[r * 64 + j] = rs_erasure_coeff(indices[r], j as u32, K as u32);
                j = j.wrapping_add(1);
            }
            mat[r * 64 + K + r] = 1;
            r = r.wrapping_add(1);
        }
        // Gauss-Jordan with row pivoting.
        let mut col = 0usize;
        while col < K {
            let mut piv = col;
            while piv < K && mat[piv * 64 + col] == 0 {
                piv = piv.wrapping_add(1);
            }
            if piv == K {
                return fail;
            }
            if piv != col {
                let mut j = 0usize;
                while j < 2 * K {
                    let tmp = mat[col * 64 + j];
                    mat[col * 64 + j] = mat[piv * 64 + j];
                    mat[piv * 64 + j] = tmp;
                    j = j.wrapping_add(1);
                }
            }
            let inv = rs_gf_inv(mat[col * 64 + col]);
            let mut j = 0usize;
            while j < 2 * K {
                mat[col * 64 + j] = rs_gf_mul(mat[col * 64 + j], inv);
                j = j.wrapping_add(1);
            }
            let mut r = 0usize;
            while r < K {
                if r != col && mat[r * 64 + col] != 0 {
                    let factor = mat[r * 64 + col];
                    let mut j = 0usize;
                    while j < 2 * K {
                        mat[r * 64 + j] ^= rs_gf_mul(factor, mat[col * 64 + j]);
                        j = j.wrapping_add(1);
                    }
                }
                r = r.wrapping_add(1);
            }
            col = col.wrapping_add(1);
        }
        // data = A^-1 * values.
        let mut data = [0u8; K];
        let mut r = 0usize;
        while r < K {
            let mut acc = 0u8;
            let mut j = 0usize;
            while j < K {
                acc ^= rs_gf_mul(mat[r * 64 + K + j], values[j]);
                j = j.wrapping_add(1);
            }
            data[r] = acc;
            r = r.wrapping_add(1);
        }
        RsErasureDecoded {
            data,
            success: true,
        }
    }
}
