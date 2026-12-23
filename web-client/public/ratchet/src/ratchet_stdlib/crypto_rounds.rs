//! AES and SHA-2 round pure helpers: S-box / MixColumns /
//! ShiftRows building blocks, the RISC-V Zkne/Zknd `aes64*`
//! instruction forms, and the Zknh SHA-256/SHA-512
//! sigma/sum/Ch/Maj functions with single-round and
//! message-schedule steps.
//!
//! # Attribution / license
//!
//! Clean-room implementation from the public specifications:
//! FIPS-197 (AES), FIPS 180-4 (SHA-2), and the RISC-V scalar
//! cryptography specification (Zkne/Zknd/Zknh instruction
//! semantics, including its Sail `aes_rv64_shiftrows_*`,
//! `aes_decode_rcon`, and key-schedule definitions; manual
//! CC-BY-4.0). The round-helper decomposition follows the
//! censused secworks shape (BSD-2-Clause) without translating
//! its RTL. File-level license: Apache-2.0; not covered by a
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
//! # Contract / byte order
//!
//! AES state halves are little-endian byte packed: byte `i` of
//! a `u64` half is state byte `i` (columns 0-1 in the first
//! half, columns 2-3 in the second), matching the RISC-V
//! `aes64*` register convention. A MixColumns column word
//! packs row 0 in the least-significant byte. The `aes64es` /
//! `aes64esm` / `aes64ds` / `aes64dsm` forms apply ShiftRows
//! (resp. inverse) across both source halves and SubBytes
//! (resp. inverse), plus MixColumns (resp. inverse) for the
//! `m` forms; they do **not** add the round key — software
//! XORs it, exactly as the ISA defines. Two calls with swapped
//! operands complete a round. `aes64ks1i` asserts
//! `rnum <= 10` (the ISA reserves 11..=15; `rnum == 10` is the
//! AES-256 SubWord-only step with no rotation or rcon).
//! The S-box is computed algebraically (GF(2^8) inverse by
//! exponentiation plus the affine transform), not by table
//! lookup; a hardware design would substitute a table or
//! Canright network with identical semantics.
//!
//! # Equivalence judge
//!
//! Known-answer tests (see `tests/crypto_rounds.rs`): S-box
//! spot values and exhaustive inverse round-trip, FIPS-197
//! MixColumns example column, full AES-128 encrypt/decrypt
//! composed from `aes64esm`/`aes64es`/`aes64dsm`/`aes64ds` +
//! `aes64ks1i`/`aes64ks2`/`aes64im` against the FIPS-197
//! Appendix C vector, and full SHA-256/SHA-512 of "abc"
//! composed from the round/schedule helpers against the
//! FIPS 180-4 examples.

pub use pure::{
    aes64ds, aes64dsm, aes64es, aes64esm, aes64im, aes64ks1i, aes64ks2, aes_inv_mixcolumn32,
    aes_inv_mixcolumns64, aes_inv_sbox, aes_inv_sub_bytes64, aes_mixcolumn32, aes_mixcolumns64,
    aes_rcon, aes_sbox, aes_shiftrows_fwd64, aes_shiftrows_inv64, aes_sub_bytes64, gf_mul8,
    gf_xtime, sha256_ch, sha256_maj, sha256_round, sha256_schedule_word, sha256_sig0, sha256_sig1,
    sha256_sum0, sha256_sum1, sha512_ch, sha512_maj, sha512_round, sha512_schedule_word,
    sha512_sig0, sha512_sig1, sha512_sum0, sha512_sum1,
};

#[ratchet::cl_pure]
pub mod pure {
    /// GF(2^8) multiply-by-x modulo the AES polynomial
    /// `x^8 + x^4 + x^3 + x + 1`.
    pub fn gf_xtime(a: u8) -> u8 {
        let shifted = a.wrapping_shl(1);
        if a & 0x80 != 0 {
            shifted ^ 0x1b
        } else {
            shifted
        }
    }

    /// GF(2^8) multiplication in the AES field.
    pub fn gf_mul8(a: u8, b: u8) -> u8 {
        let mut result = 0u8;
        let mut aa = a;
        let mut bb = b;
        let mut i = 0u32;
        while i < 8 {
            if bb & 1 != 0 {
                result ^= aa;
            }
            aa = gf_xtime(aa);
            bb = bb.wrapping_shr(1);
            i += 1;
        }
        result
    }

    fn gf_inv8(a: u8) -> u8 {
        if a == 0 {
            0
        } else {
            let mut result = 1u8;
            let mut base = a;
            let mut exp = 254u32;
            while exp > 0 {
                if exp & 1 != 0 {
                    result = gf_mul8(result, base);
                }
                base = gf_mul8(base, base);
                exp = exp.wrapping_shr(1);
            }
            result
        }
    }

    fn rotl8(a: u8, sh: u32) -> u8 {
        a.wrapping_shl(sh) | a.wrapping_shr(8u32.wrapping_sub(sh))
    }

    /// AES forward S-box (FIPS-197), computed as the GF
    /// inverse followed by the affine transform.
    pub fn aes_sbox(a: u8) -> u8 {
        let inv = gf_inv8(a);
        inv ^ rotl8(inv, 1) ^ rotl8(inv, 2) ^ rotl8(inv, 3) ^ rotl8(inv, 4) ^ 0x63
    }

    /// AES inverse S-box, computed as the preimage of
    /// `aes_sbox` (exhaustive search; semantics identical to
    /// the FIPS-197 table).
    pub fn aes_inv_sbox(a: u8) -> u8 {
        let mut result = 0u8;
        let mut i = 0u32;
        while i < 256 {
            if aes_sbox(i as u8) == a {
                result = i as u8;
            }
            i += 1;
        }
        result
    }

    fn byte64(x: u64, i: u32) -> u64 {
        x.wrapping_shr(i.wrapping_mul(8)) & 0xff
    }

    /// Apply the forward S-box to each byte of a 64-bit half.
    pub fn aes_sub_bytes64(x: u64) -> u64 {
        let mut result = 0u64;
        let mut i = 0u32;
        while i < 8 {
            result |= (aes_sbox(byte64(x, i) as u8) as u64).wrapping_shl(i.wrapping_mul(8));
            i += 1;
        }
        result
    }

    /// Apply the inverse S-box to each byte of a 64-bit half.
    pub fn aes_inv_sub_bytes64(x: u64) -> u64 {
        let mut result = 0u64;
        let mut i = 0u32;
        while i < 8 {
            result |= (aes_inv_sbox(byte64(x, i) as u8) as u64).wrapping_shl(i.wrapping_mul(8));
            i += 1;
        }
        result
    }

    fn byte32(x: u32, i: u32) -> u8 {
        (x.wrapping_shr(i.wrapping_mul(8)) & 0xff) as u8
    }

    fn pack32(b0: u8, b1: u8, b2: u8, b3: u8) -> u32 {
        (b0 as u32)
            | (b1 as u32).wrapping_shl(8)
            | (b2 as u32).wrapping_shl(16)
            | (b3 as u32).wrapping_shl(24)
    }

    /// AES MixColumns on one column (row 0 in the low byte).
    pub fn aes_mixcolumn32(x: u32) -> u32 {
        let s0 = byte32(x, 0);
        let s1 = byte32(x, 1);
        let s2 = byte32(x, 2);
        let s3 = byte32(x, 3);
        pack32(
            gf_mul8(s0, 2) ^ gf_mul8(s1, 3) ^ s2 ^ s3,
            s0 ^ gf_mul8(s1, 2) ^ gf_mul8(s2, 3) ^ s3,
            s0 ^ s1 ^ gf_mul8(s2, 2) ^ gf_mul8(s3, 3),
            gf_mul8(s0, 3) ^ s1 ^ s2 ^ gf_mul8(s3, 2),
        )
    }

    /// AES inverse MixColumns on one column.
    pub fn aes_inv_mixcolumn32(x: u32) -> u32 {
        let s0 = byte32(x, 0);
        let s1 = byte32(x, 1);
        let s2 = byte32(x, 2);
        let s3 = byte32(x, 3);
        pack32(
            gf_mul8(s0, 14) ^ gf_mul8(s1, 11) ^ gf_mul8(s2, 13) ^ gf_mul8(s3, 9),
            gf_mul8(s0, 9) ^ gf_mul8(s1, 14) ^ gf_mul8(s2, 11) ^ gf_mul8(s3, 13),
            gf_mul8(s0, 13) ^ gf_mul8(s1, 9) ^ gf_mul8(s2, 14) ^ gf_mul8(s3, 11),
            gf_mul8(s0, 11) ^ gf_mul8(s1, 13) ^ gf_mul8(s2, 9) ^ gf_mul8(s3, 14),
        )
    }

    /// MixColumns on both columns of a 64-bit half.
    pub fn aes_mixcolumns64(x: u64) -> u64 {
        let lo = aes_mixcolumn32(x as u32) as u64;
        let hi = aes_mixcolumn32(x.wrapping_shr(32) as u32) as u64;
        lo | hi.wrapping_shl(32)
    }

    /// Inverse MixColumns on both columns of a 64-bit half
    /// (the `aes64im` operation).
    pub fn aes_inv_mixcolumns64(x: u64) -> u64 {
        let lo = aes_inv_mixcolumn32(x as u32) as u64;
        let hi = aes_inv_mixcolumn32(x.wrapping_shr(32) as u32) as u64;
        lo | hi.wrapping_shl(32)
    }

    /// ShiftRows half-selection of `aes64es`/`aes64esm`:
    /// produces the half belonging to `rs1` from the full
    /// state `(rs1, rs2)` (RISC-V Sail
    /// `aes_rv64_shiftrows_fwd`).
    pub fn aes_shiftrows_fwd64(rs1: u64, rs2: u64) -> u64 {
        byte64(rs1, 0)
            | byte64(rs1, 5).wrapping_shl(8)
            | byte64(rs2, 2).wrapping_shl(16)
            | byte64(rs2, 7).wrapping_shl(24)
            | byte64(rs1, 4).wrapping_shl(32)
            | byte64(rs2, 1).wrapping_shl(40)
            | byte64(rs2, 6).wrapping_shl(48)
            | byte64(rs1, 3).wrapping_shl(56)
    }

    /// Inverse ShiftRows half-selection of
    /// `aes64ds`/`aes64dsm` (Sail `aes_rv64_shiftrows_inv`).
    pub fn aes_shiftrows_inv64(rs1: u64, rs2: u64) -> u64 {
        byte64(rs1, 0)
            | byte64(rs2, 5).wrapping_shl(8)
            | byte64(rs2, 2).wrapping_shl(16)
            | byte64(rs1, 7).wrapping_shl(24)
            | byte64(rs1, 4).wrapping_shl(32)
            | byte64(rs1, 1).wrapping_shl(40)
            | byte64(rs2, 6).wrapping_shl(48)
            | byte64(rs2, 3).wrapping_shl(56)
    }

    /// Zkne `aes64es`: final-round encryption half
    /// (ShiftRows + SubBytes; round-key XOR is done by the
    /// caller, as in the ISA).
    pub fn aes64es(rs1: u64, rs2: u64) -> u64 {
        aes_sub_bytes64(aes_shiftrows_fwd64(rs1, rs2))
    }

    /// Zkne `aes64esm`: middle-round encryption half
    /// (ShiftRows + SubBytes + MixColumns).
    pub fn aes64esm(rs1: u64, rs2: u64) -> u64 {
        aes_mixcolumns64(aes64es(rs1, rs2))
    }

    /// Zknd `aes64ds`: final-round decryption half
    /// (inverse ShiftRows + inverse SubBytes).
    pub fn aes64ds(rs1: u64, rs2: u64) -> u64 {
        aes_inv_sub_bytes64(aes_shiftrows_inv64(rs1, rs2))
    }

    /// Zknd `aes64dsm`: middle-round decryption half
    /// (inverse ShiftRows + inverse SubBytes + inverse
    /// MixColumns; equivalent-inverse-cipher round keys are
    /// prepared with `aes64im`).
    pub fn aes64dsm(rs1: u64, rs2: u64) -> u64 {
        aes_inv_mixcolumns64(aes64ds(rs1, rs2))
    }

    /// Zknd `aes64im`: inverse MixColumns of a 64-bit half,
    /// for decryption key-schedule preparation.
    pub fn aes64im(rs1: u64) -> u64 {
        aes_inv_mixcolumns64(rs1)
    }

    /// AES round constant word for `aes64ks1i` round number
    /// `rnum` in `0..=9` (Sail `aes_decode_rcon`); the
    /// constant sits in the low byte of the word.
    pub fn aes_rcon(rnum: u32) -> u32 {
        assert!(rnum <= 9);
        let mut rc = 1u8;
        let mut i = 0u32;
        while i < rnum {
            rc = gf_xtime(rc);
            i += 1;
        }
        rc as u32
    }

    fn sub_word32(x: u32) -> u32 {
        pack32(
            aes_sbox(byte32(x, 0)),
            aes_sbox(byte32(x, 1)),
            aes_sbox(byte32(x, 2)),
            aes_sbox(byte32(x, 3)),
        )
    }

    /// Zkne/Zknd `aes64ks1i`: key-schedule step 1. Takes the
    /// high word of `rs1`, rotates it right by one byte
    /// (except `rnum == 10`, the AES-256 SubWord step),
    /// applies SubWord, XORs the round constant, and
    /// duplicates the word into both halves.
    pub fn aes64ks1i(rs1: u64, rnum: u32) -> u64 {
        assert!(rnum <= 10);
        let tmp1 = rs1.wrapping_shr(32) as u32;
        let tmp2 = if rnum == 10 {
            tmp1
        } else {
            tmp1.rotate_right(8)
        };
        let rc = if rnum == 10 { 0 } else { aes_rcon(rnum) };
        let w = (sub_word32(tmp2) ^ rc) as u64;
        w | w.wrapping_shl(32)
    }

    /// Zkne/Zknd `aes64ks2`: key-schedule step 2 (word XOR
    /// chain; Sail definition).
    pub fn aes64ks2(rs1: u64, rs2: u64) -> u64 {
        let w0 = (rs1.wrapping_shr(32) as u32) ^ (rs2 as u32);
        let w1 = w0 ^ (rs2.wrapping_shr(32) as u32);
        (w0 as u64) | (w1 as u64).wrapping_shl(32)
    }

    /// SHA-256 Ch: `(x & y) ^ (!x & z)`.
    pub fn sha256_ch(x: u32, y: u32, z: u32) -> u32 {
        (x & y) ^ (!x & z)
    }

    /// SHA-256 Maj: `(x & y) ^ (x & z) ^ (y & z)`.
    pub fn sha256_maj(x: u32, y: u32, z: u32) -> u32 {
        (x & y) ^ (x & z) ^ (y & z)
    }

    /// Zknh `sha256sig0`: `rotr7 ^ rotr18 ^ shr3`.
    pub fn sha256_sig0(x: u32) -> u32 {
        x.rotate_right(7) ^ x.rotate_right(18) ^ x.wrapping_shr(3)
    }

    /// Zknh `sha256sig1`: `rotr17 ^ rotr19 ^ shr10`.
    pub fn sha256_sig1(x: u32) -> u32 {
        x.rotate_right(17) ^ x.rotate_right(19) ^ x.wrapping_shr(10)
    }

    /// Zknh `sha256sum0`: `rotr2 ^ rotr13 ^ rotr22`.
    pub fn sha256_sum0(x: u32) -> u32 {
        x.rotate_right(2) ^ x.rotate_right(13) ^ x.rotate_right(22)
    }

    /// Zknh `sha256sum1`: `rotr6 ^ rotr11 ^ rotr25`.
    pub fn sha256_sum1(x: u32) -> u32 {
        x.rotate_right(6) ^ x.rotate_right(11) ^ x.rotate_right(25)
    }

    /// One SHA-256 compression round: state `[a..h]`, round
    /// constant `k`, message word `w`.
    pub fn sha256_round(state: [u32; 8], k: u32, w: u32) -> [u32; 8] {
        let t1 = state[7]
            .wrapping_add(sha256_sum1(state[4]))
            .wrapping_add(sha256_ch(state[4], state[5], state[6]))
            .wrapping_add(k)
            .wrapping_add(w);
        let t2 = sha256_sum0(state[0]).wrapping_add(sha256_maj(state[0], state[1], state[2]));
        [
            t1.wrapping_add(t2),
            state[0],
            state[1],
            state[2],
            state[3].wrapping_add(t1),
            state[4],
            state[5],
            state[6],
        ]
    }

    /// SHA-256 message-schedule word `W[t]` from
    /// `W[t-16], W[t-15], W[t-7], W[t-2]`.
    pub fn sha256_schedule_word(w16: u32, w15: u32, w7: u32, w2: u32) -> u32 {
        w16.wrapping_add(sha256_sig0(w15))
            .wrapping_add(w7)
            .wrapping_add(sha256_sig1(w2))
    }

    /// SHA-512 Ch.
    pub fn sha512_ch(x: u64, y: u64, z: u64) -> u64 {
        (x & y) ^ (!x & z)
    }

    /// SHA-512 Maj.
    pub fn sha512_maj(x: u64, y: u64, z: u64) -> u64 {
        (x & y) ^ (x & z) ^ (y & z)
    }

    /// Zknh `sha512sig0`: `rotr1 ^ rotr8 ^ shr7`.
    pub fn sha512_sig0(x: u64) -> u64 {
        x.rotate_right(1) ^ x.rotate_right(8) ^ x.wrapping_shr(7)
    }

    /// Zknh `sha512sig1`: `rotr19 ^ rotr61 ^ shr6`.
    pub fn sha512_sig1(x: u64) -> u64 {
        x.rotate_right(19) ^ x.rotate_right(61) ^ x.wrapping_shr(6)
    }

    /// Zknh `sha512sum0`: `rotr28 ^ rotr34 ^ rotr39`.
    pub fn sha512_sum0(x: u64) -> u64 {
        x.rotate_right(28) ^ x.rotate_right(34) ^ x.rotate_right(39)
    }

    /// Zknh `sha512sum1`: `rotr14 ^ rotr18 ^ rotr41`.
    pub fn sha512_sum1(x: u64) -> u64 {
        x.rotate_right(14) ^ x.rotate_right(18) ^ x.rotate_right(41)
    }

    /// One SHA-512 compression round.
    pub fn sha512_round(state: [u64; 8], k: u64, w: u64) -> [u64; 8] {
        let t1 = state[7]
            .wrapping_add(sha512_sum1(state[4]))
            .wrapping_add(sha512_ch(state[4], state[5], state[6]))
            .wrapping_add(k)
            .wrapping_add(w);
        let t2 = sha512_sum0(state[0]).wrapping_add(sha512_maj(state[0], state[1], state[2]));
        [
            t1.wrapping_add(t2),
            state[0],
            state[1],
            state[2],
            state[3].wrapping_add(t1),
            state[4],
            state[5],
            state[6],
        ]
    }

    /// SHA-512 message-schedule word `W[t]` from
    /// `W[t-16], W[t-15], W[t-7], W[t-2]`.
    pub fn sha512_schedule_word(w16: u64, w15: u64, w7: u64, w2: u64) -> u64 {
        w16.wrapping_add(sha512_sig0(w15))
            .wrapping_add(w7)
            .wrapping_add(sha512_sig1(w2))
    }
}
