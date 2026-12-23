//! Galois-field GF(2^m) arithmetic: generic GF(2^8) and
//! GF(2^16) multiply / power / inverse over a caller-supplied
//! reduction polynomial, the AES field (0x11b) and Reed-Solomon
//! field (0x11d) specialisations, the AES S-box and inverse
//! S-box, and GF(2^128) GHASH multiplication in the reflected
//! SP 800-38D convention.
//!
//! # Attribution / license
//!
//! Authored clean-room implementation from the public
//! specifications FIPS-197 (AES: field polynomial
//! x^8+x^4+x^3+x+1, S-box affine transform) and NIST
//! SP 800-38D (GCM/GHASH: polynomial x^128+x^7+x^2+x+1,
//! reflected bit convention, reduction constant
//! R = 11100001 || 0^120). The decomposition follows the
//! censused shapes without translating their code: OpenTitan
//! `prim_gf_mult` (Apache-2.0, generic-polynomial GF
//! multiplier), secworks `gcm_ghash` (BSD-2-Clause, bit-serial
//! GHASH), and ISA-L `ec_base.c` (BSD-3-Clause, GF(2^8) over
//! 0x11d with the 0x1d reduction constant). No source was
//! translated. File-level license: MIT OR Apache-2.0, at the
//! licensee's option (the crate's dual license).
//!
//! # Polynomial conventions (the part that must not blur)
//!
//! Three different conventions live in this file and they are
//! **not** interchangeable:
//!
//! - GF(2^8) / GF(2^16) helpers take the reduction polynomial
//!   including its top term (`poly` in `0x100..=0x1ff` for
//!   GF(2^8), e.g. AES `0x11b`, RS `0x11d`). Bit `i` of an
//!   element is the coefficient of `x^i` (normal basis, MSB =
//!   highest degree). AES `0x11b` and RS `0x11d` are different
//!   fields: the same byte pair multiplies differently.
//! - GHASH uses the SP 800-38D *reflected* convention: a
//!   `u128` block is the 16-byte GCM block read big-endian
//!   (first byte most significant), and bit `127 - i` is the
//!   coefficient of `x^i`. The multiplicative identity is
//!   therefore `0x8000...0`, not `1`. `gf128_mul_ghash`
//!   transcribes the SP 800-38D Algorithm 1 shift-and-reduce
//!   (right shifts, XOR with R when the bit shifted out is 1).
//! - The S-box is AES-field inverse (with `inv(0) := 0`, the
//!   FIPS-197 convention) followed by the FIPS-197 affine
//!   transform; the inverse S-box applies the inverse affine
//!   transform first, then the field inverse.
//!
//! `gf8_inv_poly(0) = 0` and `gf8_div_poly(a, 0) = 0` (likewise
//! GF(2^16)) are total-function conventions for hardware use,
//! not field operations; callers that need an error must test
//! for zero themselves. The polynomial is not checked for
//! irreducibility: with a reducible `poly` the multiply is
//! still the ring product mod `poly`, but inverses may not
//! exist and `a^254` need not be one.
//!
//! # Equivalence judge
//!
//! See `tests/gf.rs`: exhaustive GF(2^8) multiply against an
//! independent carry-less-multiply-and-reduce golden for both
//! 0x11b and 0x11d (all 65,536 pairs each), exhaustive inverse
//! (`a * inv(a) = 1` for `a != 0`, both fields), FIPS-197
//! examples (`0x57 * 0x83 = 0xc1`, `0x57 * 0x13 = 0xfe`),
//! exhaustive AES S-box against the FIPS-197 table values
//! embedded in the test plus inverse round-trip, GHASH
//! against the NIST GCM known-answer test (test case 2:
//! zero key, one zero plaintext block, tag reproduced from
//! `H`, the ciphertext block, and the length block), GHASH
//! identity/commutativity/distributivity checks, and GF(2^16)
//! directed + seeded-random checks against the same golden
//! generalised. A SystemVerilog twin of the GF(2^8) multiply
//! (index-loop carry-less form vs the xtime form used here)
//! and of the GHASH step is checked by yosys SAT at small
//! width (see `tests/gf_formal/`).

pub use pure::{
    aes_inv_sbox, aes_sbox, gf128_mul_ghash, gf16_div_poly, gf16_inv_poly, gf16_mul_poly,
    gf16_pow_poly, gf8_div_poly, gf8_inv_aes, gf8_inv_poly, gf8_inv_rs, gf8_mul_aes, gf8_mul_poly,
    gf8_mul_rs, gf8_pow_poly, gf8_xtime_poly, ghash, ghash_step, AES_POLY, GHASH_R, RS_POLY,
};

#[ratchet::cl_pure]
pub mod pure {
    /// AES field polynomial x^8+x^4+x^3+x+1 (FIPS-197).
    pub const AES_POLY: u16 = 0x11b;
    /// Reed-Solomon / ISA-L field polynomial
    /// x^8+x^4+x^3+x^2+1. A different field from AES.
    pub const RS_POLY: u16 = 0x11d;
    /// SP 800-38D GHASH reduction constant
    /// R = 11100001 || 0^120 (reflected convention).
    pub const GHASH_R: u128 = 0xe100_0000_0000_0000_0000_0000_0000_0000;

    /// Multiply by x in GF(2^8) modulo `poly` (which must
    /// include the x^8 term, `0x100..=0x1ff`).
    pub fn gf8_xtime_poly(a: u8, poly: u16) -> u8 {
        assert!(poly >= 0x100 && poly <= 0x1ff);
        let shifted = a.wrapping_shl(1);
        if a & 0x80 != 0 {
            shifted ^ (poly as u8)
        } else {
            shifted
        }
    }

    /// GF(2^8) multiplication modulo `poly` (including the
    /// x^8 term), shift-and-add over the bits of `b`.
    pub fn gf8_mul_poly(a: u8, b: u8, poly: u16) -> u8 {
        assert!(poly >= 0x100 && poly <= 0x1ff);
        let mut result = 0u8;
        let mut aa = a;
        let mut bb = b;
        let mut i = 0u32;
        while i < 8 {
            if bb & 1 != 0 {
                result ^= aa;
            }
            aa = gf8_xtime_poly(aa, poly);
            bb = bb.wrapping_shr(1);
            i = i.wrapping_add(1);
        }
        result
    }

    /// GF(2^8) multiplication in the AES field (0x11b).
    pub fn gf8_mul_aes(a: u8, b: u8) -> u8 {
        gf8_mul_poly(a, b, AES_POLY)
    }

    /// GF(2^8) multiplication in the Reed-Solomon field
    /// (0x11d). Not the AES field.
    pub fn gf8_mul_rs(a: u8, b: u8) -> u8 {
        gf8_mul_poly(a, b, RS_POLY)
    }

    /// GF(2^8) power `a^exp` modulo `poly` by square-and-
    /// multiply. `a^0 = 1` including `0^0 = 1` (the empty
    /// product convention used by exponentiation chains).
    pub fn gf8_pow_poly(a: u8, exp: u32, poly: u16) -> u8 {
        let mut result = 1u8;
        let mut base = a;
        let mut e = exp;
        while e > 0 {
            if e & 1 != 0 {
                result = gf8_mul_poly(result, base, poly);
            }
            base = gf8_mul_poly(base, base, poly);
            e = e.wrapping_shr(1);
        }
        result
    }

    /// GF(2^8) inverse modulo `poly` as `a^254`, with the
    /// total-function convention `inv(0) = 0`. Correct only
    /// when `poly` is irreducible (true for 0x11b and 0x11d).
    pub fn gf8_inv_poly(a: u8, poly: u16) -> u8 {
        if a == 0 {
            0
        } else {
            gf8_pow_poly(a, 254, poly)
        }
    }

    /// Inverse in the AES field, `inv(0) = 0`.
    pub fn gf8_inv_aes(a: u8) -> u8 {
        gf8_inv_poly(a, AES_POLY)
    }

    /// Inverse in the Reed-Solomon field, `inv(0) = 0`.
    pub fn gf8_inv_rs(a: u8) -> u8 {
        gf8_inv_poly(a, RS_POLY)
    }

    /// GF(2^8) division `a / b` modulo `poly`, with the
    /// total-function convention `a / 0 = 0`.
    pub fn gf8_div_poly(a: u8, b: u8, poly: u16) -> u8 {
        if b == 0 {
            0
        } else {
            gf8_mul_poly(a, gf8_inv_poly(b, poly), poly)
        }
    }

    fn rotl8(a: u8, sh: u32) -> u8 {
        a.wrapping_shl(sh) | a.wrapping_shr(8u32.wrapping_sub(sh))
    }

    /// AES forward S-box (FIPS-197): field inverse (0 maps
    /// to 0) followed by the affine transform
    /// `b ^ rotl(b,1) ^ rotl(b,2) ^ rotl(b,3) ^ rotl(b,4)
    /// ^ 0x63`.
    pub fn aes_sbox(a: u8) -> u8 {
        let inv = gf8_inv_aes(a);
        inv ^ rotl8(inv, 1) ^ rotl8(inv, 2) ^ rotl8(inv, 3) ^ rotl8(inv, 4) ^ 0x63
    }

    /// AES inverse S-box (FIPS-197): inverse affine
    /// transform `rotl(a,1) ^ rotl(a,3) ^ rotl(a,6) ^ 0x05`
    /// followed by the field inverse (0 maps to 0).
    pub fn aes_inv_sbox(a: u8) -> u8 {
        let b = rotl8(a, 1) ^ rotl8(a, 3) ^ rotl8(a, 6) ^ 0x05;
        gf8_inv_aes(b)
    }

    /// GF(2^16) multiplication modulo `poly` (including the
    /// x^16 term, `0x10000..=0x1ffff`; e.g. the common
    /// x^16+x^12+x^3+x+1 is `0x1100b`).
    pub fn gf16_mul_poly(a: u16, b: u16, poly: u32) -> u16 {
        assert!(poly >= 0x1_0000 && poly <= 0x1_ffff);
        let mut result = 0u16;
        let mut aa = a;
        let mut bb = b;
        let mut i = 0u32;
        while i < 16 {
            if bb & 1 != 0 {
                result ^= aa;
            }
            let shifted = aa.wrapping_shl(1);
            aa = if aa & 0x8000 != 0 {
                shifted ^ (poly as u16)
            } else {
                shifted
            };
            bb = bb.wrapping_shr(1);
            i = i.wrapping_add(1);
        }
        result
    }

    /// GF(2^16) power `a^exp` modulo `poly`; `0^0 = 1`.
    pub fn gf16_pow_poly(a: u16, exp: u32, poly: u32) -> u16 {
        let mut result = 1u16;
        let mut base = a;
        let mut e = exp;
        while e > 0 {
            if e & 1 != 0 {
                result = gf16_mul_poly(result, base, poly);
            }
            base = gf16_mul_poly(base, base, poly);
            e = e.wrapping_shr(1);
        }
        result
    }

    /// GF(2^16) inverse modulo `poly` as `a^65534`, with
    /// `inv(0) = 0`. Correct only for irreducible `poly`.
    pub fn gf16_inv_poly(a: u16, poly: u32) -> u16 {
        if a == 0 {
            0
        } else {
            gf16_pow_poly(a, 65534, poly)
        }
    }

    /// GF(2^16) division `a / b` modulo `poly`, with
    /// `a / 0 = 0`.
    pub fn gf16_div_poly(a: u16, b: u16, poly: u32) -> u16 {
        if b == 0 {
            0
        } else {
            gf16_mul_poly(a, gf16_inv_poly(b, poly), poly)
        }
    }

    /// GF(2^128) GHASH multiplication (SP 800-38D
    /// Algorithm 1): `x` and `y` are 16-byte blocks read
    /// big-endian; bit `127 - i` of a block is the
    /// coefficient of `x^i` in the field defined by
    /// x^128+x^7+x^2+x+1. The identity element is
    /// `0x8000...0`. This is a fully combinational
    /// 128-step shift-and-reduce; a hardware design would
    /// typically pipeline or digit-serialise it.
    pub fn gf128_mul_ghash(x: u128, y: u128) -> u128 {
        let mut z = 0u128;
        let mut v = y;
        let mut i = 0u32;
        while i < 128 {
            if x.wrapping_shr(127u32.wrapping_sub(i)) & 1 != 0 {
                z ^= v;
            }
            if v & 1 != 0 {
                v = v.wrapping_shr(1) ^ GHASH_R;
            } else {
                v = v.wrapping_shr(1);
            }
            i = i.wrapping_add(1);
        }
        z
    }

    /// One GHASH accumulation step:
    /// `(acc ^ block) * h` in GF(2^128) (SP 800-38D).
    pub fn ghash_step(acc: u128, block: u128, h: u128) -> u128 {
        gf128_mul_ghash(acc ^ block, h)
    }

    /// GHASH over a fixed number of blocks starting from
    /// zero: `((b0 * H ^ b1) * H ^ ... )`. Padding, the
    /// AAD/ciphertext framing, and the final length block
    /// are the caller's responsibility, exactly as in
    /// SP 800-38D.
    pub fn ghash<const N: usize>(blocks: [u128; N], h: u128) -> u128 {
        let mut acc = 0u128;
        let mut i = 0usize;
        while i < N {
            acc = ghash_step(acc, blocks[i], h);
            i = i.wrapping_add(1);
        }
        acc
    }
}
