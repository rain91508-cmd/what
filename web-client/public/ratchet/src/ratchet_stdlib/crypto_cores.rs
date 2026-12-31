//! Iterative AES and SHA-2 block cores, distinct from the pure round helpers.
//!
//! # Attribution and license
//!
//! These CL state machines were authored from FIPS-197 and FIPS 180-4, using
//! the pinned secworks AES RTL control organization as the implementation
//! reference: AES key generation emits one 128-bit round key per cycle and
//! AES cipher rounds substitute one 32-bit state word per cycle before the
//! main round step. SHA-256 uses a 16-word rolling schedule, one compression
//! round per cycle, and a separate digest accumulation cycle. No RTL text was
//! copied. Behavioral adaptation references secworks/aes at
//! `2d6fdaad2ddc01ad9c4d6f9adf708306ec88620b` and secworks/sha256 at
//! `6b16a9c08aa81d9383c8ea3ca76ac98b1c8889f9`; both are BSD-2-Clause. Their
//! copyright notices and full conditions/disclaimers are retained in
//! `docs/library/licenses/secworks-AES-BSD-2-Clause.txt` and
//! `docs/library/licenses/secworks-SHA256-BSD-2-Clause.txt`.
//!
//! The code in this file is independently written from the cited public
//! specifications and controller behavior. File-level license: Apache-2.0,
//! consistent with the adjacent `crypto_rounds.rs` file.
//!
//! # Interface contract
//!
//! `AesCoreCL` accepts `init_key(key, keylen_256)` and then block requests via
//! `start(block, encrypt)`. The AES key is eight big-endian 32-bit words; for
//! AES-128 only words 0..4 are used. The block is four big-endian words, with
//! word 0 corresponding to bits 127:96. Key initialization must complete
//! (`ready()`) before a block is started. Start is accepted only while ready.
//! `result_valid()` remains asserted, and `result()` holds the result, until
//! the next accepted command. AES-128 and AES-256 encryption/decryption are
//! supported. The synthesizable block models the secworks-style key and
//! cipher micro-operations, but it has not been cycle-replayed against the
//! upstream RTL.
//!
//! `Sha256CoreCL` accepts a padded 512-bit block as sixteen big-endian
//! 32-bit words. `init(mode_sha256, block)` selects the SHA-256 IV when true
//! and SHA-224 IV when false; `next(block)` compresses another block using
//! the prior digest. Padding, message-length encoding and byte-stream
//! wrappers are outside this block core. `digest_valid()` holds high until
//! the next accepted block; the digest is eight words, of which SHA-224 uses
//! the first seven. `ready()` is high only while idle.
//!
//! # Validation boundary
//!
//! FIPS known-answer and deterministic software-golden tests cover each
//! component. The components are marked `synth` and are separately checked
//! against emitted SystemVerilog with Verilator and Icarus in
//! `ratchet-sv/tests/corpus_tranche.rs`. That establishes CL versus emitted
//! SystemVerilog, not equivalence to the secworks RTL. Formal proofs are not
//! included.

use ratchet::{cl_component, cl_impl, ClTrace, Pending};

#[ratchet::cl_pure]
pub mod pure {
    fn xtime(a: u8) -> u8 {
        let shifted = a.wrapping_shl(1);
        if a & 0x80 != 0 { shifted ^ 0x1b } else { shifted }
    }

    /// FIPS-197 forward S-box lookup.
    #[allow(unreachable_patterns)]
    pub fn aes_sbox_byte(a: u8) -> u8 {
        match a {
            0x00 => 0x63,
            0x01 => 0x7c,
            0x02 => 0x77,
            0x03 => 0x7b,
            0x04 => 0xf2,
            0x05 => 0x6b,
            0x06 => 0x6f,
            0x07 => 0xc5,
            0x08 => 0x30,
            0x09 => 0x01,
            0x0a => 0x67,
            0x0b => 0x2b,
            0x0c => 0xfe,
            0x0d => 0xd7,
            0x0e => 0xab,
            0x0f => 0x76,
            0x10 => 0xca,
            0x11 => 0x82,
            0x12 => 0xc9,
            0x13 => 0x7d,
            0x14 => 0xfa,
            0x15 => 0x59,
            0x16 => 0x47,
            0x17 => 0xf0,
            0x18 => 0xad,
            0x19 => 0xd4,
            0x1a => 0xa2,
            0x1b => 0xaf,
            0x1c => 0x9c,
            0x1d => 0xa4,
            0x1e => 0x72,
            0x1f => 0xc0,
            0x20 => 0xb7,
            0x21 => 0xfd,
            0x22 => 0x93,
            0x23 => 0x26,
            0x24 => 0x36,
            0x25 => 0x3f,
            0x26 => 0xf7,
            0x27 => 0xcc,
            0x28 => 0x34,
            0x29 => 0xa5,
            0x2a => 0xe5,
            0x2b => 0xf1,
            0x2c => 0x71,
            0x2d => 0xd8,
            0x2e => 0x31,
            0x2f => 0x15,
            0x30 => 0x04,
            0x31 => 0xc7,
            0x32 => 0x23,
            0x33 => 0xc3,
            0x34 => 0x18,
            0x35 => 0x96,
            0x36 => 0x05,
            0x37 => 0x9a,
            0x38 => 0x07,
            0x39 => 0x12,
            0x3a => 0x80,
            0x3b => 0xe2,
            0x3c => 0xeb,
            0x3d => 0x27,
            0x3e => 0xb2,
            0x3f => 0x75,
            0x40 => 0x09,
            0x41 => 0x83,
            0x42 => 0x2c,
            0x43 => 0x1a,
            0x44 => 0x1b,
            0x45 => 0x6e,
            0x46 => 0x5a,
            0x47 => 0xa0,
            0x48 => 0x52,
            0x49 => 0x3b,
            0x4a => 0xd6,
            0x4b => 0xb3,
            0x4c => 0x29,
            0x4d => 0xe3,
            0x4e => 0x2f,
            0x4f => 0x84,
            0x50 => 0x53,
            0x51 => 0xd1,
            0x52 => 0x00,
            0x53 => 0xed,
            0x54 => 0x20,
            0x55 => 0xfc,
            0x56 => 0xb1,
            0x57 => 0x5b,
            0x58 => 0x6a,
            0x59 => 0xcb,
            0x5a => 0xbe,
            0x5b => 0x39,
            0x5c => 0x4a,
            0x5d => 0x4c,
            0x5e => 0x58,
            0x5f => 0xcf,
            0x60 => 0xd0,
            0x61 => 0xef,
            0x62 => 0xaa,
            0x63 => 0xfb,
            0x64 => 0x43,
            0x65 => 0x4d,
            0x66 => 0x33,
            0x67 => 0x85,
            0x68 => 0x45,
            0x69 => 0xf9,
            0x6a => 0x02,
            0x6b => 0x7f,
            0x6c => 0x50,
            0x6d => 0x3c,
            0x6e => 0x9f,
            0x6f => 0xa8,
            0x70 => 0x51,
            0x71 => 0xa3,
            0x72 => 0x40,
            0x73 => 0x8f,
            0x74 => 0x92,
            0x75 => 0x9d,
            0x76 => 0x38,
            0x77 => 0xf5,
            0x78 => 0xbc,
            0x79 => 0xb6,
            0x7a => 0xda,
            0x7b => 0x21,
            0x7c => 0x10,
            0x7d => 0xff,
            0x7e => 0xf3,
            0x7f => 0xd2,
            0x80 => 0xcd,
            0x81 => 0x0c,
            0x82 => 0x13,
            0x83 => 0xec,
            0x84 => 0x5f,
            0x85 => 0x97,
            0x86 => 0x44,
            0x87 => 0x17,
            0x88 => 0xc4,
            0x89 => 0xa7,
            0x8a => 0x7e,
            0x8b => 0x3d,
            0x8c => 0x64,
            0x8d => 0x5d,
            0x8e => 0x19,
            0x8f => 0x73,
            0x90 => 0x60,
            0x91 => 0x81,
            0x92 => 0x4f,
            0x93 => 0xdc,
            0x94 => 0x22,
            0x95 => 0x2a,
            0x96 => 0x90,
            0x97 => 0x88,
            0x98 => 0x46,
            0x99 => 0xee,
            0x9a => 0xb8,
            0x9b => 0x14,
            0x9c => 0xde,
            0x9d => 0x5e,
            0x9e => 0x0b,
            0x9f => 0xdb,
            0xa0 => 0xe0,
            0xa1 => 0x32,
            0xa2 => 0x3a,
            0xa3 => 0x0a,
            0xa4 => 0x49,
            0xa5 => 0x06,
            0xa6 => 0x24,
            0xa7 => 0x5c,
            0xa8 => 0xc2,
            0xa9 => 0xd3,
            0xaa => 0xac,
            0xab => 0x62,
            0xac => 0x91,
            0xad => 0x95,
            0xae => 0xe4,
            0xaf => 0x79,
            0xb0 => 0xe7,
            0xb1 => 0xc8,
            0xb2 => 0x37,
            0xb3 => 0x6d,
            0xb4 => 0x8d,
            0xb5 => 0xd5,
            0xb6 => 0x4e,
            0xb7 => 0xa9,
            0xb8 => 0x6c,
            0xb9 => 0x56,
            0xba => 0xf4,
            0xbb => 0xea,
            0xbc => 0x65,
            0xbd => 0x7a,
            0xbe => 0xae,
            0xbf => 0x08,
            0xc0 => 0xba,
            0xc1 => 0x78,
            0xc2 => 0x25,
            0xc3 => 0x2e,
            0xc4 => 0x1c,
            0xc5 => 0xa6,
            0xc6 => 0xb4,
            0xc7 => 0xc6,
            0xc8 => 0xe8,
            0xc9 => 0xdd,
            0xca => 0x74,
            0xcb => 0x1f,
            0xcc => 0x4b,
            0xcd => 0xbd,
            0xce => 0x8b,
            0xcf => 0x8a,
            0xd0 => 0x70,
            0xd1 => 0x3e,
            0xd2 => 0xb5,
            0xd3 => 0x66,
            0xd4 => 0x48,
            0xd5 => 0x03,
            0xd6 => 0xf6,
            0xd7 => 0x0e,
            0xd8 => 0x61,
            0xd9 => 0x35,
            0xda => 0x57,
            0xdb => 0xb9,
            0xdc => 0x86,
            0xdd => 0xc1,
            0xde => 0x1d,
            0xdf => 0x9e,
            0xe0 => 0xe1,
            0xe1 => 0xf8,
            0xe2 => 0x98,
            0xe3 => 0x11,
            0xe4 => 0x69,
            0xe5 => 0xd9,
            0xe6 => 0x8e,
            0xe7 => 0x94,
            0xe8 => 0x9b,
            0xe9 => 0x1e,
            0xea => 0x87,
            0xeb => 0xe9,
            0xec => 0xce,
            0xed => 0x55,
            0xee => 0x28,
            0xef => 0xdf,
            0xf0 => 0x8c,
            0xf1 => 0xa1,
            0xf2 => 0x89,
            0xf3 => 0x0d,
            0xf4 => 0xbf,
            0xf5 => 0xe6,
            0xf6 => 0x42,
            0xf7 => 0x68,
            0xf8 => 0x41,
            0xf9 => 0x99,
            0xfa => 0x2d,
            0xfb => 0x0f,
            0xfc => 0xb0,
            0xfd => 0x54,
            0xfe => 0xbb,
            0xff => 0x16,
            _ => 0,
        }
    }

    /// FIPS-197 inverse S-box lookup.
    #[allow(unreachable_patterns)]
    pub fn aes_inv_sbox_byte(a: u8) -> u8 {
        match a {
            0x00 => 0x52,
            0x01 => 0x09,
            0x02 => 0x6a,
            0x03 => 0xd5,
            0x04 => 0x30,
            0x05 => 0x36,
            0x06 => 0xa5,
            0x07 => 0x38,
            0x08 => 0xbf,
            0x09 => 0x40,
            0x0a => 0xa3,
            0x0b => 0x9e,
            0x0c => 0x81,
            0x0d => 0xf3,
            0x0e => 0xd7,
            0x0f => 0xfb,
            0x10 => 0x7c,
            0x11 => 0xe3,
            0x12 => 0x39,
            0x13 => 0x82,
            0x14 => 0x9b,
            0x15 => 0x2f,
            0x16 => 0xff,
            0x17 => 0x87,
            0x18 => 0x34,
            0x19 => 0x8e,
            0x1a => 0x43,
            0x1b => 0x44,
            0x1c => 0xc4,
            0x1d => 0xde,
            0x1e => 0xe9,
            0x1f => 0xcb,
            0x20 => 0x54,
            0x21 => 0x7b,
            0x22 => 0x94,
            0x23 => 0x32,
            0x24 => 0xa6,
            0x25 => 0xc2,
            0x26 => 0x23,
            0x27 => 0x3d,
            0x28 => 0xee,
            0x29 => 0x4c,
            0x2a => 0x95,
            0x2b => 0x0b,
            0x2c => 0x42,
            0x2d => 0xfa,
            0x2e => 0xc3,
            0x2f => 0x4e,
            0x30 => 0x08,
            0x31 => 0x2e,
            0x32 => 0xa1,
            0x33 => 0x66,
            0x34 => 0x28,
            0x35 => 0xd9,
            0x36 => 0x24,
            0x37 => 0xb2,
            0x38 => 0x76,
            0x39 => 0x5b,
            0x3a => 0xa2,
            0x3b => 0x49,
            0x3c => 0x6d,
            0x3d => 0x8b,
            0x3e => 0xd1,
            0x3f => 0x25,
            0x40 => 0x72,
            0x41 => 0xf8,
            0x42 => 0xf6,
            0x43 => 0x64,
            0x44 => 0x86,
            0x45 => 0x68,
            0x46 => 0x98,
            0x47 => 0x16,
            0x48 => 0xd4,
            0x49 => 0xa4,
            0x4a => 0x5c,
            0x4b => 0xcc,
            0x4c => 0x5d,
            0x4d => 0x65,
            0x4e => 0xb6,
            0x4f => 0x92,
            0x50 => 0x6c,
            0x51 => 0x70,
            0x52 => 0x48,
            0x53 => 0x50,
            0x54 => 0xfd,
            0x55 => 0xed,
            0x56 => 0xb9,
            0x57 => 0xda,
            0x58 => 0x5e,
            0x59 => 0x15,
            0x5a => 0x46,
            0x5b => 0x57,
            0x5c => 0xa7,
            0x5d => 0x8d,
            0x5e => 0x9d,
            0x5f => 0x84,
            0x60 => 0x90,
            0x61 => 0xd8,
            0x62 => 0xab,
            0x63 => 0x00,
            0x64 => 0x8c,
            0x65 => 0xbc,
            0x66 => 0xd3,
            0x67 => 0x0a,
            0x68 => 0xf7,
            0x69 => 0xe4,
            0x6a => 0x58,
            0x6b => 0x05,
            0x6c => 0xb8,
            0x6d => 0xb3,
            0x6e => 0x45,
            0x6f => 0x06,
            0x70 => 0xd0,
            0x71 => 0x2c,
            0x72 => 0x1e,
            0x73 => 0x8f,
            0x74 => 0xca,
            0x75 => 0x3f,
            0x76 => 0x0f,
            0x77 => 0x02,
            0x78 => 0xc1,
            0x79 => 0xaf,
            0x7a => 0xbd,
            0x7b => 0x03,
            0x7c => 0x01,
            0x7d => 0x13,
            0x7e => 0x8a,
            0x7f => 0x6b,
            0x80 => 0x3a,
            0x81 => 0x91,
            0x82 => 0x11,
            0x83 => 0x41,
            0x84 => 0x4f,
            0x85 => 0x67,
            0x86 => 0xdc,
            0x87 => 0xea,
            0x88 => 0x97,
            0x89 => 0xf2,
            0x8a => 0xcf,
            0x8b => 0xce,
            0x8c => 0xf0,
            0x8d => 0xb4,
            0x8e => 0xe6,
            0x8f => 0x73,
            0x90 => 0x96,
            0x91 => 0xac,
            0x92 => 0x74,
            0x93 => 0x22,
            0x94 => 0xe7,
            0x95 => 0xad,
            0x96 => 0x35,
            0x97 => 0x85,
            0x98 => 0xe2,
            0x99 => 0xf9,
            0x9a => 0x37,
            0x9b => 0xe8,
            0x9c => 0x1c,
            0x9d => 0x75,
            0x9e => 0xdf,
            0x9f => 0x6e,
            0xa0 => 0x47,
            0xa1 => 0xf1,
            0xa2 => 0x1a,
            0xa3 => 0x71,
            0xa4 => 0x1d,
            0xa5 => 0x29,
            0xa6 => 0xc5,
            0xa7 => 0x89,
            0xa8 => 0x6f,
            0xa9 => 0xb7,
            0xaa => 0x62,
            0xab => 0x0e,
            0xac => 0xaa,
            0xad => 0x18,
            0xae => 0xbe,
            0xaf => 0x1b,
            0xb0 => 0xfc,
            0xb1 => 0x56,
            0xb2 => 0x3e,
            0xb3 => 0x4b,
            0xb4 => 0xc6,
            0xb5 => 0xd2,
            0xb6 => 0x79,
            0xb7 => 0x20,
            0xb8 => 0x9a,
            0xb9 => 0xdb,
            0xba => 0xc0,
            0xbb => 0xfe,
            0xbc => 0x78,
            0xbd => 0xcd,
            0xbe => 0x5a,
            0xbf => 0xf4,
            0xc0 => 0x1f,
            0xc1 => 0xdd,
            0xc2 => 0xa8,
            0xc3 => 0x33,
            0xc4 => 0x88,
            0xc5 => 0x07,
            0xc6 => 0xc7,
            0xc7 => 0x31,
            0xc8 => 0xb1,
            0xc9 => 0x12,
            0xca => 0x10,
            0xcb => 0x59,
            0xcc => 0x27,
            0xcd => 0x80,
            0xce => 0xec,
            0xcf => 0x5f,
            0xd0 => 0x60,
            0xd1 => 0x51,
            0xd2 => 0x7f,
            0xd3 => 0xa9,
            0xd4 => 0x19,
            0xd5 => 0xb5,
            0xd6 => 0x4a,
            0xd7 => 0x0d,
            0xd8 => 0x2d,
            0xd9 => 0xe5,
            0xda => 0x7a,
            0xdb => 0x9f,
            0xdc => 0x93,
            0xdd => 0xc9,
            0xde => 0x9c,
            0xdf => 0xef,
            0xe0 => 0xa0,
            0xe1 => 0xe0,
            0xe2 => 0x3b,
            0xe3 => 0x4d,
            0xe4 => 0xae,
            0xe5 => 0x2a,
            0xe6 => 0xf5,
            0xe7 => 0xb0,
            0xe8 => 0xc8,
            0xe9 => 0xeb,
            0xea => 0xbb,
            0xeb => 0x3c,
            0xec => 0x83,
            0xed => 0x53,
            0xee => 0x99,
            0xef => 0x61,
            0xf0 => 0x17,
            0xf1 => 0x2b,
            0xf2 => 0x04,
            0xf3 => 0x7e,
            0xf4 => 0xba,
            0xf5 => 0x77,
            0xf6 => 0xd6,
            0xf7 => 0x26,
            0xf8 => 0xe1,
            0xf9 => 0x69,
            0xfa => 0x14,
            0xfb => 0x63,
            0xfc => 0x55,
            0xfd => 0x21,
            0xfe => 0x0c,
            0xff => 0x7d,
            _ => 0,
        }
    }

    fn word_byte(w: u32, row: u32) -> u8 {
        (w.wrapping_shr(24 - row * 8) & 0xff) as u8
    }

    fn pack_word(a: u8, b: u8, c: u8, d: u8) -> u32 {
        ((a as u32) << 24) | ((b as u32) << 16) | ((c as u32) << 8) | d as u32
    }

    pub fn aes_sub_word(w: u32) -> u32 {
        pack_word(
            aes_sbox_byte(word_byte(w, 0)),
            aes_sbox_byte(word_byte(w, 1)),
            aes_sbox_byte(word_byte(w, 2)),
            aes_sbox_byte(word_byte(w, 3)),
        )
    }

    pub fn aes_inv_sub_word(w: u32) -> u32 {
        pack_word(
            aes_inv_sbox_byte(word_byte(w, 0)),
            aes_inv_sbox_byte(word_byte(w, 1)),
            aes_inv_sbox_byte(word_byte(w, 2)),
            aes_inv_sbox_byte(word_byte(w, 3)),
        )
    }

    fn rcon_word(index: u32) -> u32 {
        match index {
            1 => 0x0100_0000,
            2 => 0x0200_0000,
            3 => 0x0400_0000,
            4 => 0x0800_0000,
            5 => 0x1000_0000,
            6 => 0x2000_0000,
            7 => 0x4000_0000,
            8 => 0x8000_0000,
            9 => 0x1b00_0000,
            10 => 0x3600_0000,
            _ => 0,
        }
    }

    /// Expand one 128-bit AES round key, preserving all earlier words.
    /// `round` is 0..=10 for AES-128 and 0..=14 for AES-256.
    pub fn aes_keygen_round(
        mut words: [u32; 60],
        key: [u32; 8],
        round: u32,
        keylen_256: bool,
    ) -> [u32; 60] {
        if round == 0 {
            for j in 0..4 { words[j] = key[j]; }
            return words;
        }
        if keylen_256 && round == 1 {
            for j in 0..4 { words[4 + j] = key[4 + j]; }
            return words;
        }
        let nk = if keylen_256 { 8 } else { 4 };
        let base = round * 4;
        for j in 0..4 {
            let i = base + j;
            let mut temp = words[(i - 1) as usize];
            if i % nk == 0 {
                temp = aes_sub_word(temp.rotate_left(8)) ^ rcon_word(i / nk);
            } else if keylen_256 && i % 8 == 4 {
                temp = aes_sub_word(temp);
            }
            words[i as usize] = words[(i - nk) as usize] ^ temp;
        }
        words
    }

    fn shift_rows(state: [u32; 4], inverse: bool) -> [u32; 4] {
        let mut out = [0u32; 4];
        for col in 0..4u32 {
            let mut bytes = [0u8; 4];
            for row in 0..4u32 {
                let src_col = if inverse { (col + 4 - row) % 4 } else { (col + row) % 4 };
                bytes[row as usize] = word_byte(state[src_col as usize], row);
            }
            out[col as usize] = pack_word(bytes[0], bytes[1], bytes[2], bytes[3]);
        }
        out
    }

    fn mix_word(w: u32) -> u32 {
        let a0 = word_byte(w, 0);
        let a1 = word_byte(w, 1);
        let a2 = word_byte(w, 2);
        let a3 = word_byte(w, 3);
        let x0 = xtime(a0);
        let x1 = xtime(a1);
        let x2 = xtime(a2);
        let x3 = xtime(a3);
        pack_word(
            x0 ^ (x1 ^ a1) ^ a2 ^ a3,
            a0 ^ x1 ^ (x2 ^ a2) ^ a3,
            a0 ^ a1 ^ x2 ^ (x3 ^ a3),
            (x0 ^ a0) ^ a1 ^ a2 ^ x3,
        )
    }

    fn inv_mix_word(w: u32) -> u32 {
        let a0 = word_byte(w, 0);
        let a1 = word_byte(w, 1);
        let a2 = word_byte(w, 2);
        let a3 = word_byte(w, 3);
        let a02 = xtime(a0);
        let a04 = xtime(a02);
        let a08 = xtime(a04);
        let a12 = xtime(a1);
        let a14 = xtime(a12);
        let a18 = xtime(a14);
        let a22 = xtime(a2);
        let a24 = xtime(a22);
        let a28 = xtime(a24);
        let a32 = xtime(a3);
        let a34 = xtime(a32);
        let a38 = xtime(a34);
        let m9_0 = a08 ^ a0;
        let m11_0 = a08 ^ a02 ^ a0;
        let m13_0 = a08 ^ a04 ^ a0;
        let m14_0 = a08 ^ a04 ^ a02;
        let m9_1 = a18 ^ a1;
        let m11_1 = a18 ^ a12 ^ a1;
        let m13_1 = a18 ^ a14 ^ a1;
        let m14_1 = a18 ^ a14 ^ a12;
        let m9_2 = a28 ^ a2;
        let m11_2 = a28 ^ a22 ^ a2;
        let m13_2 = a28 ^ a24 ^ a2;
        let m14_2 = a28 ^ a24 ^ a22;
        let m9_3 = a38 ^ a3;
        let m11_3 = a38 ^ a32 ^ a3;
        let m13_3 = a38 ^ a34 ^ a3;
        let m14_3 = a38 ^ a34 ^ a32;
        pack_word(
            m14_0 ^ m11_1 ^ m13_2 ^ m9_3,
            m9_0 ^ m14_1 ^ m11_2 ^ m13_3,
            m13_0 ^ m9_1 ^ m14_2 ^ m11_3,
            m11_0 ^ m13_1 ^ m9_2 ^ m14_3,
        )
    }

    fn add_round_key(state: [u32; 4], words: [u32; 60], round: u32) -> [u32; 4] {
        [
            state[0] ^ words[(round * 4) as usize],
            state[1] ^ words[(round * 4 + 1) as usize],
            state[2] ^ words[(round * 4 + 2) as usize],
            state[3] ^ words[(round * 4 + 3) as usize],
        ]
    }

    pub fn aes_decrypt_init(block: [u32; 4], words: [u32; 60], round: u32) -> [u32; 4] {
        shift_rows(add_round_key(block, words, round), true)
    }

    pub fn aes_encrypt_main(
        state: [u32; 4],
        words: [u32; 60],
        round: u32,
        final_round: bool,
    ) -> [u32; 4] {
        let shifted = shift_rows(state, false);
        let mixed = if final_round {
            shifted
        } else {
            [mix_word(shifted[0]), mix_word(shifted[1]), mix_word(shifted[2]), mix_word(shifted[3])]
        };
        add_round_key(mixed, words, round)
    }

    pub fn aes_decrypt_main(
        state: [u32; 4],
        words: [u32; 60],
        round: u32,
        final_round: bool,
    ) -> [u32; 4] {
        if final_round {
            add_round_key(state, words, round)
        } else {
            let keyed = add_round_key(state, words, round);
            shift_rows(
                [inv_mix_word(keyed[0]), inv_mix_word(keyed[1]), inv_mix_word(keyed[2]), inv_mix_word(keyed[3])],
                true,
            )
        }
    }

    fn rotr32(x: u32, n: u32) -> u32 { x.rotate_right(n) }

    fn sha_small_sigma0(x: u32) -> u32 { rotr32(x, 7) ^ rotr32(x, 18) ^ (x >> 3) }
    fn sha_small_sigma1(x: u32) -> u32 { rotr32(x, 17) ^ rotr32(x, 19) ^ (x >> 10) }
    fn sha_big_sigma0(x: u32) -> u32 { rotr32(x, 2) ^ rotr32(x, 13) ^ rotr32(x, 22) }
    fn sha_big_sigma1(x: u32) -> u32 { rotr32(x, 6) ^ rotr32(x, 11) ^ rotr32(x, 25) }

    fn sha_k(round: u32) -> u32 {
        match round {
            0 => 0x428a2f98, 1 => 0x71374491, 2 => 0xb5c0fbcf, 3 => 0xe9b5dba5,
            4 => 0x3956c25b, 5 => 0x59f111f1, 6 => 0x923f82a4, 7 => 0xab1c5ed5,
            8 => 0xd807aa98, 9 => 0x12835b01, 10 => 0x243185be, 11 => 0x550c7dc3,
            12 => 0x72be5d74, 13 => 0x80deb1fe, 14 => 0x9bdc06a7, 15 => 0xc19bf174,
            16 => 0xe49b69c1, 17 => 0xefbe4786, 18 => 0x0fc19dc6, 19 => 0x240ca1cc,
            20 => 0x2de92c6f, 21 => 0x4a7484aa, 22 => 0x5cb0a9dc, 23 => 0x76f988da,
            24 => 0x983e5152, 25 => 0xa831c66d, 26 => 0xb00327c8, 27 => 0xbf597fc7,
            28 => 0xc6e00bf3, 29 => 0xd5a79147, 30 => 0x06ca6351, 31 => 0x14292967,
            32 => 0x27b70a85, 33 => 0x2e1b2138, 34 => 0x4d2c6dfc, 35 => 0x53380d13,
            36 => 0x650a7354, 37 => 0x766a0abb, 38 => 0x81c2c92e, 39 => 0x92722c85,
            40 => 0xa2bfe8a1, 41 => 0xa81a664b, 42 => 0xc24b8b70, 43 => 0xc76c51a3,
            44 => 0xd192e819, 45 => 0xd6990624, 46 => 0xf40e3585, 47 => 0x106aa070,
            48 => 0x19a4c116, 49 => 0x1e376c08, 50 => 0x2748774c, 51 => 0x34b0bcb5,
            52 => 0x391c0cb3, 53 => 0x4ed8aa4a, 54 => 0x5b9cca4f, 55 => 0x682e6ff3,
            56 => 0x748f82ee, 57 => 0x78a5636f, 58 => 0x84c87814, 59 => 0x8cc70208,
            60 => 0x90befffa, 61 => 0xa4506ceb, 62 => 0xbef9a3f7, 63 => 0xc67178f2,
            _ => 0,
        }
    }

    pub fn sha256_schedule_word(schedule: [u32; 16], round: u32) -> u32 {
        if round < 16 {
            schedule[round as usize]
        } else {
            let i = round & 15;
            schedule[i as usize]
                .wrapping_add(sha_small_sigma0(schedule[((i + 1) & 15) as usize]))
                .wrapping_add(schedule[((i + 9) & 15) as usize])
                .wrapping_add(sha_small_sigma1(schedule[((i + 14) & 15) as usize]))
        }
    }

    pub fn sha256_round(state: [u32; 8], word: u32, round: u32) -> [u32; 8] {
        let a = state[0]; let b = state[1]; let c = state[2]; let d = state[3];
        let e = state[4]; let f = state[5]; let g = state[6]; let h = state[7];
        let ch = (e & f) ^ ((!e) & g);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t1 = h.wrapping_add(sha_big_sigma1(e)).wrapping_add(ch).wrapping_add(sha_k(round)).wrapping_add(word);
        let t2 = sha_big_sigma0(a).wrapping_add(maj);
        [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g]
    }

    pub fn sha256_schedule_update(schedule: [u32; 16], round: u32, word: u32) -> [u32; 16] {
        if round >= 16 {
            let mut out = schedule;
            out[(round & 15) as usize] = word;
            out
        } else {
            schedule
        }
    }
}

/// AES command payload for `AesCoreCL::init_key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct AesKeyInit {
    pub key: [u32; 8],
    pub keylen_256: bool,
}

/// AES block payload. `encrypt=true` selects encryption; false selects
/// decryption. A key must have been initialized before this request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct AesBlockRequest {
    pub block: [u32; 4],
    pub encrypt: bool,
}

/// AES core status and block output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct AesCoreOutput {
    pub ready: bool,
    pub result_valid: bool,
    pub result: [u32; 4],
}

/// Iterative AES-128/AES-256 encrypt/decrypt core.
#[cl_component(synth)]
pub struct AesCoreCL {
    #[state(default = [0; 60])]
    pub key_words_q: [u32; 60],
    #[state(default = [0; 8])]
    pub key_input_q: [u32; 8],
    #[state(default = false)]
    pub keylen_256_q: bool,
    #[state(default = 0)]
    pub key_round_q: u32,
    #[state(default = 0)]
    pub key_ctrl_q: u32,
    #[state(default = true)]
    pub key_ready_q: bool,
    #[state(default = 0)]
    pub core_ctrl_q: u32,
    #[state(default = true)]
    pub core_ready_q: bool,
    #[state(default = false)]
    pub result_valid_q: bool,
    #[state(default = [0; 4])]
    pub result_q: [u32; 4],
    #[state(default = [0; 4])]
    pub cipher_state_q: [u32; 4],
    #[state(default = [0; 4])]
    pub cipher_block_q: [u32; 4],
    #[state(default = false)]
    pub cipher_encrypt_q: bool,
    #[state(default = 10)]
    pub cipher_nr_q: u32,
    #[state(default = 0)]
    pub cipher_round_q: u32,
    #[state(default = 0)]
    pub cipher_sword_q: u32,
    #[state(default = 0)]
    pub cipher_ctrl_q: u32,
    #[state(default = true)]
    pub cipher_ready_q: bool,
    #[pending(vis = bypass)]
    pub init_req: Pending<AesKeyInit>,
    #[pending(vis = pipe)]
    pub next_req: Pending<AesBlockRequest>,
}

impl AesCoreCL {
    pub fn construct() -> Self { Self::cl_new() }
}

#[cl_impl]
impl AesCoreCL {
    // The two guards prevent a key-init and block-start from being accepted
    // together. Slot visibility orders independently scheduled interfaces:
    // init_req bypasses to start, while next_req pipes to init_key, giving
    // key initialization priority without guard payload reads.
    #[callee(rdy = self.core_ready_q && !self.next_req.valid())]
    pub fn init_key(&mut self, key: [u32; 8], keylen_256: bool) {
        self.init_req.set(AesKeyInit { key, keylen_256 });
    }

    #[callee(rdy = self.core_ready_q && !self.init_req.valid())]
    pub fn start(&mut self, request: AesBlockRequest) {
        self.next_req.set(request);
    }

    #[callee]
    pub fn ready(&self) -> bool { return self.core_ready_q; }

    #[callee]
    pub fn result_valid(&self) -> bool { return self.result_valid_q; }

    #[callee]
    pub fn result(&self) -> [u32; 4] {
        if self.result_valid_q { self.result_q } else { [0; 4] }
    }

    #[commit]
    pub fn up_cycle(&mut self) {
        let init_now = self.init_req.valid();
        let next_now = self.next_req.valid();
        let old_key_ctrl = self.key_ctrl_q;
        let old_key_ready = self.key_ready_q;
        let old_core_ctrl = self.core_ctrl_q;
        let old_cipher_ctrl = self.cipher_ctrl_q;
        let old_cipher_ready = self.cipher_ready_q;

        if init_now {
            let cmd = self.init_req.consume();
            self.key_input_q = cmd.key;
            self.keylen_256_q = cmd.keylen_256;
            self.key_round_q = 0;
            self.key_ctrl_q = 1;
            self.key_ready_q = false;
            self.core_ctrl_q = 1;
            self.core_ready_q = false;
            self.result_valid_q = false;
        }
        if next_now {
            let cmd = self.next_req.consume();
            self.cipher_block_q = cmd.block;
            self.cipher_encrypt_q = cmd.encrypt;
            self.cipher_nr_q = if self.keylen_256_q { 14 } else { 10 };
            self.cipher_ready_q = false;
            self.cipher_ctrl_q = 1;
            self.core_ctrl_q = 2;
            self.core_ready_q = false;
            self.result_valid_q = false;
        }

        if !init_now {
            match old_key_ctrl {
                1 => {
                    self.key_round_q = 0;
                    self.key_ctrl_q = 2;
                }
                2 => {
                    self.key_words_q = pure::aes_keygen_round(
                        self.key_words_q,
                        self.key_input_q,
                        self.key_round_q,
                        self.keylen_256_q,
                    );
                    let last = if self.keylen_256_q { 14 } else { 10 };
                    if self.key_round_q == last {
                        self.key_ctrl_q = 3;
                    } else {
                        self.key_round_q += 1;
                    }
                }
                3 => {
                    self.key_ready_q = true;
                    self.key_ctrl_q = 0;
                }
                _ => {}
            }
        }

        match old_core_ctrl {
            0 => {
                if init_now {
                    self.core_ctrl_q = 1;
                    self.core_ready_q = false;
                } else if next_now {
                    self.core_ctrl_q = 2;
                    self.core_ready_q = false;
                }
            }
            1 => {
                if old_key_ready {
                    self.core_ctrl_q = 0;
                    self.core_ready_q = true;
                }
            }
            2 => {
                if old_cipher_ready {
                    self.core_ctrl_q = 0;
                    self.core_ready_q = true;
                    self.result_q = self.cipher_state_q;
                    self.result_valid_q = true;
                }
            }
            _ => {}
        }

        if next_now {
            // The request is accepted on the same edge that the cipher
            // control leaves idle; INIT_UPDATE is the following cycle.
        } else {
            match old_cipher_ctrl {
                1 => {
                    if self.cipher_encrypt_q {
                        self.cipher_state_q = [
                            self.cipher_block_q[0] ^ self.key_words_q[0],
                            self.cipher_block_q[1] ^ self.key_words_q[1],
                            self.cipher_block_q[2] ^ self.key_words_q[2],
                            self.cipher_block_q[3] ^ self.key_words_q[3],
                        ];
                        self.cipher_round_q = 1;
                    } else {
                        self.cipher_state_q = pure::aes_decrypt_init(
                            self.cipher_block_q,
                            self.key_words_q,
                            self.cipher_nr_q,
                        );
                        self.cipher_round_q = self.cipher_nr_q;
                    }
                    self.cipher_sword_q = 0;
                    self.cipher_ctrl_q = 2;
                }
                2 => {
                    let idx = self.cipher_sword_q as usize;
                    let mut state = self.cipher_state_q;
                    state[idx] = if self.cipher_encrypt_q {
                        pure::aes_sub_word(state[idx])
                    } else {
                        pure::aes_inv_sub_word(state[idx])
                    };
                    self.cipher_state_q = state;
                    if self.cipher_sword_q == 3 {
                        self.cipher_sword_q = 0;
                        if !self.cipher_encrypt_q {
                            self.cipher_round_q -= 1;
                        }
                        self.cipher_ctrl_q = 3;
                    } else {
                        self.cipher_sword_q += 1;
                    }
                }
                3 => {
                    if self.cipher_encrypt_q {
                        let final_round = self.cipher_round_q == self.cipher_nr_q;
                        self.cipher_state_q = pure::aes_encrypt_main(
                            self.cipher_state_q,
                            self.key_words_q,
                            self.cipher_round_q,
                            final_round,
                        );
                        if final_round {
                            self.cipher_ready_q = true;
                            self.cipher_ctrl_q = 0;
                        } else {
                            self.cipher_round_q += 1;
                            self.cipher_ctrl_q = 2;
                        }
                    } else {
                        let final_round = self.cipher_round_q == 0;
                        self.cipher_state_q = pure::aes_decrypt_main(
                            self.cipher_state_q,
                            self.key_words_q,
                            self.cipher_round_q,
                            final_round,
                        );
                        if final_round {
                            self.cipher_ready_q = true;
                            self.cipher_ctrl_q = 0;
                        } else {
                            self.cipher_ctrl_q = 2;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Padded SHA-224/SHA-256 block request. The words are in the FIPS 180-4
/// big-endian block order: word 0 is input bits 511:480.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct Sha256Block {
    pub words: [u32; 16],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct Sha256Request {
    pub block: Sha256Block,
    pub initialize: bool,
    pub mode_sha256: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct Sha256Output {
    pub ready: bool,
    pub digest_valid: bool,
    pub digest: [u32; 8],
}

/// Iterative SHA-224/SHA-256 compression core; accepts already padded blocks.
#[cl_component(synth)]
pub struct Sha256CoreCL {
    #[state(default = [0; 8])]
    pub digest_q: [u32; 8],
    #[state(default = [0; 8])]
    pub work_q: [u32; 8],
    #[state(default = [0; 16])]
    pub schedule_q: [u32; 16],
    #[state(default = 0)]
    pub round_q: u32,
    #[state(default = 0)]
    pub ctrl_q: u32,
    #[state(default = false)]
    pub mode_sha256_q: bool,
    #[state(default = false)]
    pub digest_valid_q: bool,
    #[pending(vis = bypass)]
    pub init_req: Pending<Sha256Request>,
    #[pending(vis = bypass)]
    pub next_req: Pending<Sha256Request>,
}

impl Sha256CoreCL {
    pub fn construct() -> Self { Self::cl_new() }
}

#[cl_impl]
impl Sha256CoreCL {
    #[callee(rdy = self.ctrl_q == 0)]
    pub fn init(&mut self, mode_sha256: bool, block: Sha256Block) {
        self.init_req.set(Sha256Request { block, initialize: true, mode_sha256 });
    }

    #[callee(rdy = self.ctrl_q == 0)]
    pub fn next(&mut self, block: Sha256Block) {
        self.next_req.set(Sha256Request { block, initialize: false, mode_sha256: false });
    }

    #[callee]
    pub fn ready(&self) -> bool { return self.ctrl_q == 0; }

    #[callee]
    pub fn digest_valid(&self) -> bool { return self.digest_valid_q; }

    #[callee]
    pub fn digest(&self) -> [u32; 8] { return self.digest_q; }

    #[commit]
    pub fn up_cycle(&mut self) {
        let old_ctrl = self.ctrl_q;
        let old_round = self.round_q;
        let init_now = self.init_req.valid();
        let next_now = self.next_req.valid();
        let mut req = Sha256Request {
            block: Sha256Block { words: [0; 16] },
            initialize: false,
            mode_sha256: false,
        };
        if init_now {
            req = self.init_req.consume();
        } else if next_now {
            req = self.next_req.consume();
        }
        if init_now || next_now {
            if old_ctrl == 0 {
                self.schedule_q = req.block.words;
                self.round_q = 0;
                if req.initialize {
                    self.mode_sha256_q = req.mode_sha256;
                    if req.mode_sha256 {
                        self.digest_q = [
                            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                            0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
                        ];
                    } else {
                        self.digest_q = [
                            0xc1059ed8, 0x367cd507, 0x3070dd17, 0xf70e5939,
                            0xffc00b31, 0x68581511, 0x64f98fa7, 0xbefa4fa4,
                        ];
                    }
                    self.work_q = self.digest_q;
                } else {
                    self.work_q = self.digest_q;
                }
                self.ctrl_q = 1;
                self.digest_valid_q = false;
            }
        } else if old_ctrl == 1 {
            let word = pure::sha256_schedule_word(self.schedule_q, old_round);
            self.work_q = pure::sha256_round(self.work_q, word, old_round);
            self.schedule_q = pure::sha256_schedule_update(self.schedule_q, old_round, word);
            if old_round == 63 {
                self.ctrl_q = 2;
            } else {
                self.round_q = old_round + 1;
            }
        } else if old_ctrl == 2 {
            self.digest_q = [
                self.digest_q[0].wrapping_add(self.work_q[0]),
                self.digest_q[1].wrapping_add(self.work_q[1]),
                self.digest_q[2].wrapping_add(self.work_q[2]),
                self.digest_q[3].wrapping_add(self.work_q[3]),
                self.digest_q[4].wrapping_add(self.work_q[4]),
                self.digest_q[5].wrapping_add(self.work_q[5]),
                self.digest_q[6].wrapping_add(self.work_q[6]),
                self.digest_q[7].wrapping_add(self.work_q[7]),
            ];
            self.digest_valid_q = true;
            self.ctrl_q = 0;
        }
    }
}
