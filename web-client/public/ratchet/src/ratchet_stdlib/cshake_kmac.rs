//! cSHAKE128/256, KMAC128/256, KMACXOF128/256 and SP 800-185 integer encoding.
//!
//! # Attribution and license
//!
//! Authored clean-room from NIST SP 800-185 and FIPS 202; the sponge calls
//! Ratchet's independently authored `keccak::pure::keccak_f1600`. No XKCP
//! implementation or source file was adapted. File-level license: MIT OR
//! Apache-2.0, at the licensee's option.
//!
//! # Scope
//!
//! The byte-slice wrappers accept byte-oriented inputs/customization strings
//! and produce whole-byte outputs. They support strings whose lengths fit the
//! implementation's `u64` bit-length encoding and host memory. SP 800-185
//! permits arbitrary bit strings and larger encodings; those are outside this
//! API. The `Sp800185EncodeCL` component implements `left_encode` and
//! `right_encode` for all `u64` values, with the canonical byte string
//! right-aligned in `EncodedInteger.value` and its meaningful byte count in
//! `EncodedInteger.len`.
//!
//! `cshake128/256(msg, name, customization, out)` falls back to SHAKE when
//! both `name` and `customization` are empty. Otherwise it bytepads the two
//! encoded strings at the corresponding rate and uses the cSHAKE delimited
//! suffix. KMAC prepends `bytepad(encode_string(key), rate)`, appends
//! `right_encode(output_bits)`, and applies the function name `KMAC`; the XOF
//! forms use `right_encode(0)`.
//!
//! # Validation boundary
//!
//! `tests/cshake_kmac.rs` checks SP 800-185 encoding cases, the published
//! cSHAKE128 Email Signature example, SHAKE fallback, KMAC known-answer cases,
//! and XOF prefix/domain-separation behavior. `Sp800185EncodeCL` is marked
//! synthesizable and is checked against emitted SystemVerilog with Verilator
//! and Icarus in `ratchet-sv/tests/sp800185.rs`. These checks establish the
//! CL model versus emitted SV and the wrappers versus known-answer/reference
//! vectors; no XKCP source replay or formal proof is claimed.

use crate::keccak::pure as keccak;
use ratchet::{ClTrace, cl_component, cl_impl};

/// Fixed-width representation of an SP 800-185 integer encoding.
/// `value` contains the canonical bytes in its least-significant `len` bytes;
/// `len` is 2 through 9 for the supported `u64` domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct EncodedInteger {
    pub value: u128,
    pub len: u8,
}

#[ratchet::cl_pure]
pub mod pure {
    use super::EncodedInteger;

    fn byte_len(x: u64) -> u8 {
        if x >> 56 != 0 {
            8
        } else if x >> 48 != 0 {
            7
        } else if x >> 40 != 0 {
            6
        } else if x >> 32 != 0 {
            5
        } else if x >> 24 != 0 {
            4
        } else if x >> 16 != 0 {
            3
        } else if x >> 8 != 0 {
            2
        } else {
            1
        }
    }

    /// SP 800-185 `left_encode(x)` for `x: u64`.
    pub fn left_encode(x: u64) -> EncodedInteger {
        let n = byte_len(x);
        let mut value = n as u128;
        let mut i = 0u32;
        while i < 8 {
            if i < n as u32 {
                let shift = 8 * (n as u32 - 1 - i);
                value = value.wrapping_shl(8) | (x.wrapping_shr(shift) as u8 as u128);
            }
            i += 1;
        }
        EncodedInteger { value, len: n + 1 }
    }

    /// SP 800-185 `right_encode(x)` for `x: u64`.
    pub fn right_encode(x: u64) -> EncodedInteger {
        let n = byte_len(x);
        let mut value = 0u128;
        let mut i = 0u32;
        while i < 8 {
            if i < n as u32 {
                let shift = 8 * (n as u32 - 1 - i);
                value = value.wrapping_shl(8) | (x.wrapping_shr(shift) as u8 as u128);
            }
            i += 1;
        }
        value = value.wrapping_shl(8) | n as u128;
        EncodedInteger { value, len: n + 1 }
    }
}

/// Synthesizable SP 800-185 `left_encode` / `right_encode` for `u64` inputs.
#[cl_component(synth)]
pub struct Sp800185EncodeCL {}

impl Sp800185EncodeCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl Sp800185EncodeCL {
    /// Return `left_encode(x)` in a fixed-width byte container.
    #[callee]
    pub fn left_encode(&self, x: u64) -> EncodedInteger {
        pure::left_encode(x)
    }

    /// Return `right_encode(x)` in a fixed-width byte container.
    #[callee]
    pub fn right_encode(&self, x: u64) -> EncodedInteger {
        pure::right_encode(x)
    }
}

fn output_len_bits(out_len: usize) -> u64 {
    u64::try_from(out_len)
        .expect("SP 800-185 output length exceeds u64")
        .checked_mul(8)
        .expect("SP 800-185 output bit length exceeds u64")
}

fn append_encoded(dst: &mut Vec<u8>, encoded: EncodedInteger) {
    let bytes = encoded.value.to_be_bytes();
    let len = usize::from(encoded.len);
    dst.extend_from_slice(&bytes[bytes.len() - len..]);
}

fn encode_string(bytes: &[u8]) -> Vec<u8> {
    let bit_len = output_len_bits(bytes.len());
    let mut encoded = Vec::with_capacity(bytes.len() + 9);
    append_encoded(&mut encoded, pure::left_encode(bit_len));
    encoded.extend_from_slice(bytes);
    encoded
}

/// `bytepad(X, w)` for byte-oriented `X`, using SP 800-185's leading
/// `left_encode(w)` and zero fill to a multiple of `w` bytes.
fn bytepad(x: &[u8], w: usize) -> Vec<u8> {
    assert!(w > 0, "bytepad width must be nonzero");
    let mut out = Vec::with_capacity(x.len() + w + 9);
    append_encoded(&mut out, pure::left_encode(w as u64));
    out.extend_from_slice(x);
    let rem = out.len() % w;
    if rem != 0 {
        out.resize(out.len() + (w - rem), 0);
    }
    out
}

fn xor_block(state: &mut [u64; 25], block: &[u8]) {
    for (i, lane) in block.chunks_exact(8).enumerate() {
        state[i] ^= u64::from_le_bytes(lane.try_into().expect("eight-byte lane"));
    }
}

/// Sponge a byte string with a FIPS 202 delimited suffix. `0x1f` is SHAKE's
/// suffix; `0x04` is the cSHAKE suffix when its encoded prefix is present.
fn keccak_sponge(input: &[u8], rate: usize, suffix: u8, out: &mut [u8]) {
    assert!(rate > 0 && rate <= 200 && rate % 8 == 0);
    if out.is_empty() {
        return;
    }
    let mut state = [0u64; 25];
    let mut chunks = input.chunks_exact(rate);
    for chunk in &mut chunks {
        xor_block(&mut state, chunk);
        state = keccak::keccak_f1600(state);
    }
    let rem = chunks.remainder();
    let mut block = [0u8; 200];
    block[..rem.len()].copy_from_slice(rem);
    block[rem.len()] = suffix;
    block[rate - 1] |= 0x80;
    xor_block(&mut state, &block[..rate]);
    state = keccak::keccak_f1600(state);

    let mut written = 0usize;
    while written < out.len() {
        let n = rate.min(out.len() - written);
        for (i, byte) in out[written..written + n].iter_mut().enumerate() {
            *byte = (state[i / 8] >> (8 * (i % 8))) as u8;
        }
        written += n;
        if written < out.len() {
            state = keccak::keccak_f1600(state);
        }
    }
}

fn cshake_with_rate(input: &[u8], name: &[u8], customization: &[u8], rate: usize, out: &mut [u8]) {
    if name.is_empty() && customization.is_empty() {
        keccak_sponge(input, rate, 0x1f, out);
        return;
    }
    let name_encoded = encode_string(name);
    let customization_encoded = encode_string(customization);
    let mut prefix = Vec::with_capacity(name_encoded.len() + customization_encoded.len());
    prefix.extend_from_slice(&name_encoded);
    prefix.extend_from_slice(&customization_encoded);
    let mut framed = bytepad(&prefix, rate);
    framed.extend_from_slice(input);
    keccak_sponge(&framed, rate, 0x04, out);
}

/// cSHAKE128 (SP 800-185 §3), byte-oriented interface.
pub fn cshake128(msg: &[u8], name: &[u8], customization: &[u8], out: &mut [u8]) {
    cshake_with_rate(msg, name, customization, 168, out);
}

/// cSHAKE256 (SP 800-185 §3), byte-oriented interface.
pub fn cshake256(msg: &[u8], name: &[u8], customization: &[u8], out: &mut [u8]) {
    cshake_with_rate(msg, name, customization, 136, out);
}

fn kmac_with_rate(
    key: &[u8],
    msg: &[u8],
    customization: &[u8],
    rate: usize,
    xof: bool,
    out: &mut [u8],
) {
    let encoded_key = encode_string(key);
    let mut framed = bytepad(&encoded_key, rate);
    framed.extend_from_slice(msg);
    let encoded_output_bits = if xof { 0 } else { output_len_bits(out.len()) };
    append_encoded(&mut framed, pure::right_encode(encoded_output_bits));
    cshake_with_rate(&framed, b"KMAC", customization, rate, out);
}

/// KMAC128 (SP 800-185 §4), with output length encoded in the input.
pub fn kmac128(key: &[u8], msg: &[u8], customization: &[u8], out: &mut [u8]) {
    kmac_with_rate(key, msg, customization, 168, false, out);
}

/// KMAC256 (SP 800-185 §4), with output length encoded in the input.
pub fn kmac256(key: &[u8], msg: &[u8], customization: &[u8], out: &mut [u8]) {
    kmac_with_rate(key, msg, customization, 136, false, out);
}

/// KMACXOF128 (SP 800-185 §4.3.1), using `right_encode(0)`.
pub fn kmacxof128(key: &[u8], msg: &[u8], customization: &[u8], out: &mut [u8]) {
    kmac_with_rate(key, msg, customization, 168, true, out);
}

/// KMACXOF256 (SP 800-185 §4.3.1), using `right_encode(0)`.
pub fn kmacxof256(key: &[u8], msg: &[u8], customization: &[u8], out: &mut [u8]) {
    kmac_with_rate(key, msg, customization, 136, true, out);
}
