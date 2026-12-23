//! Number-theoretic transform (NTT) butterflies, base
//! multiplication, and Montgomery/Barrett reduction for the
//! two lattice moduli that matter in practice: Kyber /
//! ML-KEM (`q = 3329`, incomplete NTT) and Dilithium /
//! ML-DSA (`q = 8380417`, complete NTT).
//!
//! # Attribution / license
//!
//! Translated from the pq-crystals reference implementations
//! `kyber/ref/{reduce,ntt}.c` and `dilithium/ref/{reduce,
//! ntt}.c` (public domain CC0 or Apache-2.0, at the
//! licensee's option; this file elects Apache-2.0). The loop
//! structure, reduction formulas, constants (`QINV`, `MONT`,
//! the inverse-NTT scale factors 1441 and 41978), and
//! coefficient-bound discipline are preserved. One deliberate
//! deviation: the zeta tables are not transcribed; each zeta
//! is recomputed from its definition
//! (`17^bitrev7(k) * 2^16 mod 3329`, resp.
//! `1753^bitrev8(k) * 2^32 mod 8380417`, centred), which is
//! the generating rule recorded in the Kyber source comment,
//! and the test suite checks the generated values against
//! the upstream tables. File-level license: Apache-2.0; not
//! covered by a blanket MIT grant.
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
//! # The two moduli are not interchangeable
//!
//! - Kyber `q = 3329 = 13 * 2^8 + 1`: a primitive 256th root
//!   of unity exists (17) but no 512th root, so
//!   `x^256 + 1` splits only into 128 quadratics. The NTT is
//!   *incomplete* (7 stages, lengths 128..2) and NTT-domain
//!   multiplication is 128 degree-1 *base multiplications*
//!   modulo `x^2 - zeta` / `x^2 + zeta`, not pointwise
//!   multiplication. Coefficients are `i16`.
//! - Dilithium `q = 8380417 = 2^23 - 2^13 + 1`: a primitive
//!   512th root exists (1753), `x^256 + 1` splits completely,
//!   the NTT has 8 stages (lengths 128..1), and NTT-domain
//!   multiplication is pointwise. Coefficients are `i32`.
//!
//! Feeding one scheme's coefficients, zetas, or reduction
//! constants to the other's helpers is a category error; the
//! `kyber_` / `dilithium_` prefixes are part of the contract.
//!
//! # Representative and Montgomery conventions
//!
//! Coefficients are centred representatives, not canonical
//! residues: reductions return values in `(-q, q)` (Kyber
//! Barrett: `[-(q-1)/2, (q-1)/2]`), and NTT stages do not
//! reduce after additions/subtractions, exactly as upstream.
//! Callers needing canonical residues apply `kyber_freeze` /
//! `dilithium_freeze`.
//!
//! Montgomery factors: Kyber `R = 2^16`, Dilithium
//! `R = 2^32`. Zetas are stored in Montgomery form
//! (`zeta * R mod q`), so `fqmul(zeta, b)` yields the plain
//! product `zeta * b mod q` and the forward NTT output is in
//! the plain (non-Montgomery) NTT domain, congruent to the
//! FIPS 203 / FIPS 204 NTT definition. Base/pointwise
//! multiplication introduces one factor `R^-1`, and the
//! inverse transforms are the upstream `invntt_tomont`
//! forms: they multiply by `R`, cancelling that factor, so
//! `invntt(basemul(ntt(a), ntt(b))) = a * b mod (x^256+1)`.
//! Consequently `invntt(ntt(a))` is `a * R mod q`, **not**
//! `a`; this is upstream behaviour, preserved and tested.
//!
//! Input bounds (upstream discipline; outside them the
//! wrapping arithmetic still mirrors the C truncation but
//! results are not meaningful): Kyber forward NTT inputs in
//! `[0, q)` (outputs then satisfy `|c| < 8q`, inside `i16`);
//! Kyber inverse NTT inputs are base-multiplication outputs
//! (`|c| < 2q`); Dilithium inverse NTT inputs satisfy
//! `|c| < q`. Montgomery reduction input bounds are stated
//! per function.
//!
//! # Equivalence judge
//!
//! See `tests/ntt.rs`: generated zetas against the upstream
//! pq-crystals tables (full Kyber table, Dilithium spot
//! values); Montgomery/Barrett reduction against an exact
//! `i128` modular golden over boundary and seeded-random
//! inputs; forward NTT against an independent transcription
//! of the FIPS 203 NTT definition (plain modular arithmetic,
//! no Montgomery form); and the end-to-end judge — NTT-domain
//! multiplication vs a naive O(N^2) negacyclic polynomial
//! multiplication golden mod `x^256 + 1`, for both moduli,
//! on directed and seeded-random polynomials. This is a
//! polynomial-level judge; no ML-KEM/ML-DSA key-generation
//! or encapsulation KAT is claimed.

pub use pure::{
    dilithium_butterfly, dilithium_caddq, dilithium_freeze, dilithium_inv_butterfly,
    dilithium_invntt_tomont, dilithium_montgomery_reduce, dilithium_ntt,
    dilithium_pointwise_montgomery, dilithium_reduce32, dilithium_zeta, kyber_barrett_reduce,
    kyber_basemul, kyber_butterfly, kyber_caddq, kyber_fqmul, kyber_freeze, kyber_inv_butterfly,
    kyber_invntt_tomont, kyber_montgomery_reduce, kyber_ntt, kyber_poly_basemul_montgomery,
    kyber_zeta, DILITHIUM_Q, KYBER_Q,
};

#[ratchet::cl_pure]
pub mod pure {
    /// Kyber / ML-KEM modulus 3329 = 13 * 2^8 + 1.
    pub const KYBER_Q: i16 = 3329;
    /// Dilithium / ML-DSA modulus 8380417 = 2^23 - 2^13 + 1.
    pub const DILITHIUM_Q: i32 = 8380417;

    // ======================= Kyber (q = 3329) =======================

    /// Kyber Montgomery reduction: given `a` in
    /// `{-q*2^15, ..., q*2^15 - 1}`, returns the centred
    /// representative in `{-q+1, ..., q-1}` congruent to
    /// `a * R^-1 mod q` with `R = 2^16`. Transcribes
    /// pq-crystals `montgomery_reduce` (`QINV = -3327 =
    /// q^-1 mod 2^16`, signed).
    pub fn kyber_montgomery_reduce(a: i32) -> i16 {
        let t = (a as i16).wrapping_mul(-3327);
        let r = a.wrapping_sub((t as i32).wrapping_mul(KYBER_Q as i32));
        r.wrapping_shr(16) as i16
    }

    /// Kyber Barrett reduction: given any `i16` `a`, returns
    /// the centred representative in
    /// `{-(q-1)/2, ..., (q-1)/2}` congruent to `a mod q`.
    /// The multiplier is `v = ((1<<26) + q/2) / q = 20159`.
    pub fn kyber_barrett_reduce(a: i16) -> i16 {
        let v: i32 = 20159;
        let t = (v.wrapping_mul(a as i32).wrapping_add(1 << 25)).wrapping_shr(26);
        (a as i32).wrapping_sub(t.wrapping_mul(KYBER_Q as i32)) as i16
    }

    /// Add `q` if `a` is negative (pq-crystals `caddq`
    /// shape for Kyber coefficients).
    pub fn kyber_caddq(a: i16) -> i16 {
        a.wrapping_add((a.wrapping_shr(15)) & KYBER_Q)
    }

    /// Canonical representative in `[0, q)`: Barrett
    /// reduction followed by conditional add of `q`.
    pub fn kyber_freeze(a: i16) -> i16 {
        kyber_caddq(kyber_barrett_reduce(a))
    }

    /// Multiply then Montgomery-reduce: congruent to
    /// `a * b * R^-1 mod q`, result in `(-q, q)`.
    pub fn kyber_fqmul(a: i16, b: i16) -> i16 {
        kyber_montgomery_reduce((a as i32).wrapping_mul(b as i32))
    }

    fn bitrev7(k: u32) -> u32 {
        let mut r = 0u32;
        let mut i = 0u32;
        while i < 7 {
            r = r.wrapping_shl(1) | (k.wrapping_shr(i) & 1);
            i = i.wrapping_add(1);
        }
        r
    }

    /// Kyber zeta table entry `k` (`0 <= k < 128`, asserted),
    /// recomputed from its definition: the centred
    /// representative of `17^bitrev7(k) * 2^16 mod q`
    /// (Montgomery form). `kyber_zeta(0)` is `MONT = -1044`
    /// (i.e. `2^16 mod q`, centred) and is not used by the
    /// forward transform, matching upstream indexing.
    pub fn kyber_zeta(k: u32) -> i16 {
        assert!(k < 128);
        let mut z: i32 = 1;
        let mut e = bitrev7(k);
        let mut base: i32 = 17;
        while e > 0 {
            if e & 1 != 0 {
                z = z.wrapping_mul(base) % (KYBER_Q as i32);
            }
            base = base.wrapping_mul(base) % (KYBER_Q as i32);
            e = e.wrapping_shr(1);
        }
        // Montgomery form: multiply by R = 2^16 mod q = 2285.
        z = z.wrapping_mul(2285) % (KYBER_Q as i32);
        if z > (KYBER_Q as i32) / 2 {
            z = z.wrapping_sub(KYBER_Q as i32);
        }
        z as i16
    }

    /// One Kyber forward NTT butterfly:
    /// `(a, b) -> (a + zeta*b, a - zeta*b)` where `zeta` is
    /// in Montgomery form, so the product is the plain
    /// `zeta_true * b mod q`. No reduction after the
    /// add/subtract (upstream discipline).
    pub fn kyber_butterfly(a: i16, b: i16, zeta: i16) -> [i16; 2] {
        let t = kyber_fqmul(zeta, b);
        [a.wrapping_add(t), a.wrapping_sub(t)]
    }

    /// One Kyber inverse NTT butterfly (Gentleman-Sande):
    /// `(a, b) -> (barrett(a + b), zeta * (b - a))` with
    /// `zeta` in Montgomery form.
    pub fn kyber_inv_butterfly(a: i16, b: i16, zeta: i16) -> [i16; 2] {
        let t = a;
        [
            kyber_barrett_reduce(t.wrapping_add(b)),
            kyber_fqmul(zeta, b.wrapping_sub(t)),
        ]
    }

    /// Kyber forward NTT (incomplete, 7 stages): input in
    /// standard order with coefficients in `[0, q)`, output
    /// in bit-reversed order, congruent to the FIPS 203 NTT
    /// definition, representatives with `|c| < 8q`.
    pub fn kyber_ntt(r: [i16; 256]) -> [i16; 256] {
        let mut out = r;
        let mut k: u32 = 1;
        let mut len: usize = 128;
        while len >= 2 {
            let mut start: usize = 0;
            while start < 256 {
                let zeta = kyber_zeta(k);
                k = k.wrapping_add(1);
                let mut j = start;
                while j < start.wrapping_add(len) {
                    let pair = kyber_butterfly(out[j], out[j.wrapping_add(len)], zeta);
                    out[j] = pair[0];
                    out[j.wrapping_add(len)] = pair[1];
                    j = j.wrapping_add(1);
                }
                start = start.wrapping_add(len.wrapping_mul(2));
            }
            len = len.wrapping_shr(1);
        }
        out
    }

    /// Kyber inverse NTT and multiplication by the
    /// Montgomery factor `R = 2^16` (upstream
    /// `invntt_tomont`): input in bit-reversed order
    /// (base-multiplication outputs, `|c| < 2q`), output in
    /// standard order. The final scale is
    /// `fqmul(c, 1441)` with `1441 = R^2 / 128 mod q`
    /// (centred), combining the `1/128` inverse-transform
    /// factor with the Montgomery factor.
    pub fn kyber_invntt_tomont(r: [i16; 256]) -> [i16; 256] {
        let mut out = r;
        let mut k: u32 = 127;
        let mut len: usize = 2;
        while len <= 128 {
            let mut start: usize = 0;
            while start < 256 {
                let zeta = kyber_zeta(k);
                k = k.wrapping_sub(1);
                let mut j = start;
                while j < start.wrapping_add(len) {
                    let pair = kyber_inv_butterfly(out[j], out[j.wrapping_add(len)], zeta);
                    out[j] = pair[0];
                    out[j.wrapping_add(len)] = pair[1];
                    j = j.wrapping_add(1);
                }
                start = start.wrapping_add(len.wrapping_mul(2));
            }
            len = len.wrapping_shl(1);
        }
        let mut j: usize = 0;
        while j < 256 {
            out[j] = kyber_fqmul(out[j], 1441);
            j = j.wrapping_add(1);
        }
        out
    }

    /// Kyber base multiplication: product of two degree-1
    /// polynomials modulo `x^2 - zeta`, where `zeta` is the
    /// Montgomery-form table entry (so each `fqmul`
    /// contributes the plain product times `R^-1`; the
    /// result carries one overall `R^-1` factor, cancelled
    /// by `kyber_invntt_tomont`). Transcribes pq-crystals
    /// `basemul`.
    pub fn kyber_basemul(a: [i16; 2], b: [i16; 2], zeta: i16) -> [i16; 2] {
        let r0 = kyber_fqmul(kyber_fqmul(a[1], b[1]), zeta).wrapping_add(kyber_fqmul(a[0], b[0]));
        let r1 = kyber_fqmul(a[0], b[1]).wrapping_add(kyber_fqmul(a[1], b[0]));
        [r0, r1]
    }

    /// Full Kyber NTT-domain multiplication (upstream
    /// `poly_basemul_montgomery`): 128 base multiplications,
    /// pairs `(4i, 4i+1)` modulo `x^2 - zetas[64+i]` and
    /// `(4i+2, 4i+3)` modulo `x^2 + zetas[64+i]`. The result
    /// carries the `R^-1` factor described on
    /// `kyber_basemul`.
    pub fn kyber_poly_basemul_montgomery(a: [i16; 256], b: [i16; 256]) -> [i16; 256] {
        let mut out = [0i16; 256];
        let mut i: usize = 0;
        while i < 64 {
            let zeta = kyber_zeta(64u32.wrapping_add(i as u32));
            let lo = kyber_basemul([a[4 * i], a[4 * i + 1]], [b[4 * i], b[4 * i + 1]], zeta);
            let hi = kyber_basemul(
                [a[4 * i + 2], a[4 * i + 3]],
                [b[4 * i + 2], b[4 * i + 3]],
                zeta.wrapping_neg(),
            );
            out[4 * i] = lo[0];
            out[4 * i + 1] = lo[1];
            out[4 * i + 2] = hi[0];
            out[4 * i + 3] = hi[1];
            i = i.wrapping_add(1);
        }
        out
    }

    // ==================== Dilithium (q = 8380417) ====================

    /// Dilithium Montgomery reduction: given `a` with
    /// `-2^31 * q <= a <= q * 2^31`, returns `r` in
    /// `(-q, q)` congruent to `a * R^-1 mod q` with
    /// `R = 2^32`. Transcribes pq-crystals
    /// `montgomery_reduce` (`QINV = 58728449 = q^-1 mod
    /// 2^32`).
    pub fn dilithium_montgomery_reduce(a: i64) -> i32 {
        let t = (a as i32).wrapping_mul(58728449);
        let r = a.wrapping_sub((t as i64).wrapping_mul(DILITHIUM_Q as i64));
        r.wrapping_shr(32) as i32
    }

    /// Dilithium `reduce32`: given `a <= 2^31 - 2^22 - 1`,
    /// returns `r` congruent to `a mod q` with
    /// `-6283008 <= r <= 6283008`, exploiting
    /// `q = 2^23 - 2^13 + 1`.
    pub fn dilithium_reduce32(a: i32) -> i32 {
        let t = a.wrapping_add(1 << 22).wrapping_shr(23);
        a.wrapping_sub(t.wrapping_mul(DILITHIUM_Q))
    }

    /// Add `q` if `a` is negative (pq-crystals `caddq`).
    pub fn dilithium_caddq(a: i32) -> i32 {
        a.wrapping_add(a.wrapping_shr(31) & DILITHIUM_Q)
    }

    /// Canonical representative in `[0, q)` for inputs in
    /// the `dilithium_reduce32` range: `reduce32` then
    /// conditional add of `q` (pq-crystals `freeze`).
    pub fn dilithium_freeze(a: i32) -> i32 {
        dilithium_caddq(dilithium_reduce32(a))
    }

    fn bitrev8(k: u32) -> u32 {
        let mut r = 0u32;
        let mut i = 0u32;
        while i < 8 {
            r = r.wrapping_shl(1) | (k.wrapping_shr(i) & 1);
            i = i.wrapping_add(1);
        }
        r
    }

    /// Dilithium zeta table entry `k` (`0 <= k < 256`,
    /// asserted), recomputed from its definition: the
    /// centred representative of
    /// `1753^bitrev8(k) * 2^32 mod q` (Montgomery form).
    /// Upstream stores 0 at index 0 and never reads it (the
    /// forward transform pre-increments `k`); here
    /// `dilithium_zeta(0)` is the definitional value
    /// `2^32 mod q` centred (`MONT = -4186625`), also unused
    /// by the transforms below.
    pub fn dilithium_zeta(k: u32) -> i32 {
        assert!(k < 256);
        let mut z: i64 = 1;
        let mut e = bitrev8(k);
        let mut base: i64 = 1753;
        while e > 0 {
            if e & 1 != 0 {
                z = z.wrapping_mul(base) % (DILITHIUM_Q as i64);
            }
            base = base.wrapping_mul(base) % (DILITHIUM_Q as i64);
            e = e.wrapping_shr(1);
        }
        // Montgomery form: multiply by R = 2^32 mod q.
        z = z.wrapping_mul(4193792) % (DILITHIUM_Q as i64);
        if z > (DILITHIUM_Q as i64) / 2 {
            z = z.wrapping_sub(DILITHIUM_Q as i64);
        }
        z as i32
    }

    /// One Dilithium forward NTT butterfly:
    /// `(a, b) -> (a + zeta*b, a - zeta*b)` with `zeta` in
    /// Montgomery form. No reduction after the
    /// add/subtract (upstream discipline).
    pub fn dilithium_butterfly(a: i32, b: i32, zeta: i32) -> [i32; 2] {
        let t = dilithium_montgomery_reduce((zeta as i64).wrapping_mul(b as i64));
        [a.wrapping_add(t), a.wrapping_sub(t)]
    }

    /// One Dilithium inverse NTT butterfly
    /// (Gentleman-Sande): `(a, b) -> (a + b, zeta*(a - b))`
    /// with `zeta` the negated Montgomery-form table entry,
    /// as upstream passes `-zetas[k]`.
    pub fn dilithium_inv_butterfly(a: i32, b: i32, zeta: i32) -> [i32; 2] {
        [
            a.wrapping_add(b),
            dilithium_montgomery_reduce((zeta as i64).wrapping_mul(a.wrapping_sub(b) as i64)),
        ]
    }

    /// Dilithium forward NTT (complete, 8 stages): input in
    /// standard order, output in bit-reversed order,
    /// congruent to the FIPS 204 NTT definition. No modular
    /// reduction after additions/subtractions.
    pub fn dilithium_ntt(r: [i32; 256]) -> [i32; 256] {
        let mut out = r;
        let mut k: u32 = 0;
        let mut len: usize = 128;
        while len > 0 {
            let mut start: usize = 0;
            while start < 256 {
                k = k.wrapping_add(1);
                let zeta = dilithium_zeta(k);
                let mut j = start;
                while j < start.wrapping_add(len) {
                    let pair = dilithium_butterfly(out[j], out[j.wrapping_add(len)], zeta);
                    out[j] = pair[0];
                    out[j.wrapping_add(len)] = pair[1];
                    j = j.wrapping_add(1);
                }
                start = start.wrapping_add(len.wrapping_mul(2));
            }
            len = len.wrapping_shr(1);
        }
        out
    }

    /// Dilithium inverse NTT and multiplication by the
    /// Montgomery factor `R = 2^32` (upstream
    /// `invntt_tomont`): input in bit-reversed order with
    /// `|c| < q`, output in standard order with `|c| < q`.
    /// The final scale `montgomery_reduce(41978 * c)` with
    /// `41978 = R^2 / 256 mod q` combines the `1/256`
    /// inverse-transform factor with the Montgomery factor.
    pub fn dilithium_invntt_tomont(r: [i32; 256]) -> [i32; 256] {
        let mut out = r;
        let mut k: u32 = 256;
        let mut len: usize = 1;
        while len < 256 {
            let mut start: usize = 0;
            while start < 256 {
                k = k.wrapping_sub(1);
                let zeta = dilithium_zeta(k).wrapping_neg();
                let mut j = start;
                while j < start.wrapping_add(len) {
                    let pair = dilithium_inv_butterfly(out[j], out[j.wrapping_add(len)], zeta);
                    out[j] = pair[0];
                    out[j.wrapping_add(len)] = pair[1];
                    j = j.wrapping_add(1);
                }
                start = start.wrapping_add(len.wrapping_mul(2));
            }
            len = len.wrapping_shl(1);
        }
        let mut j: usize = 0;
        while j < 256 {
            out[j] = dilithium_montgomery_reduce(41978i64.wrapping_mul(out[j] as i64));
            j = j.wrapping_add(1);
        }
        out
    }

    /// Dilithium NTT-domain pointwise multiplication with
    /// Montgomery reduction (upstream
    /// `poly_pointwise_montgomery`): each output coefficient
    /// is congruent to `a[i] * b[i] * R^-1 mod q`, the
    /// `R^-1` being cancelled by
    /// `dilithium_invntt_tomont`.
    pub fn dilithium_pointwise_montgomery(a: [i32; 256], b: [i32; 256]) -> [i32; 256] {
        let mut out = [0i32; 256];
        let mut i: usize = 0;
        while i < 256 {
            out[i] = dilithium_montgomery_reduce((a[i] as i64).wrapping_mul(b[i] as i64));
            i = i.wrapping_add(1);
        }
        out
    }
}
