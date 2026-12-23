//! Minimal zstd frame writer using raw (uncompressed) blocks only.
//!
//! The KDB container compresses its protobuf payload with zstd, but
//! the payload is a design database that WHAT loads once; trading
//! compression ratio for zero dependencies is the right call here
//! (no zstd crate in the workspace, and the format stays auditable).
//! The frame produced is a standard single-segment zstd frame:
//!
//! - magic `28 b5 2f fd`
//! - frame header: single-segment flag set (window size = frame
//!   content size, so no window descriptor), no dictionary, no
//!   content checksum, frame-content-size field sized to the
//!   payload
//! - raw blocks of at most 128 KiB (the zstd block maximum), last
//!   block flagged; each block header is the 3-byte little-endian
//!   `last | (type=0 raw) << 1 | size << 3`
//!
//! Any conforming zstd decoder (the WHAT loader's ruzstd included)
//! decodes this to exactly the input bytes.

const MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const MAX_BLOCK: usize = 128 * 1024;

/// Wrap `payload` in a single-segment zstd frame of raw blocks.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let size = payload.len() as u64;
    // Frame_Content_Size_flag: 0 = 1-byte FCS (single-segment only),
    // 1 = 2-byte FCS storing size-256, 2 = 4-byte, 3 = 8-byte.
    let (fcs_flag, fcs_len) = if size < 256 {
        (0u8, 1usize)
    } else if size <= 65791 {
        (1, 2)
    } else if size <= u32::MAX as u64 {
        (2, 4)
    } else {
        (3, 8)
    };
    let mut out = Vec::with_capacity(payload.len() + 18 + payload.len() / MAX_BLOCK * 3);
    out.extend_from_slice(&MAGIC);
    // Frame header descriptor: FCS flag in bits 7-6, single-segment
    // in bit 5; checksum/dictionary flags clear.
    out.push((fcs_flag << 6) | (1 << 5));
    let fcs_value = if fcs_flag == 1 { size - 256 } else { size };
    out.extend_from_slice(&fcs_value.to_le_bytes()[..fcs_len]);

    if payload.is_empty() {
        // One empty last raw block.
        out.extend_from_slice(&[1, 0, 0]);
        return out;
    }
    let mut chunks = payload.chunks(MAX_BLOCK).peekable();
    while let Some(chunk) = chunks.next() {
        let last = chunks.peek().is_none();
        let header = (last as u32) | ((chunk.len() as u32) << 3);
        out.extend_from_slice(&header.to_le_bytes()[..3]);
        out.extend_from_slice(chunk);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_shape() {
        // Empty: magic + descriptor (single-segment, 1-byte FCS=0)
        // + one empty last block.
        assert_eq!(
            frame(&[]),
            vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x00, 0x01, 0x00, 0x00]
        );
        // Small payload: FCS flag 0.
        let f = frame(b"abc");
        assert_eq!(&f[..6], &[0x28, 0xb5, 0x2f, 0xfd, 0x20, 3]);
        assert_eq!(&f[6..9], &[1 | (3 << 3), 0, 0]);
        assert_eq!(&f[9..], b"abc");
        // 256 bytes: FCS flag 1, stored value 0.
        let f = frame(&vec![7u8; 256]);
        assert_eq!(f[4], (1 << 6) | (1 << 5));
        assert_eq!(&f[5..7], &[0, 0]);
        // 65792 bytes: FCS flag 2, 4-byte size.
        let f = frame(&vec![7u8; 65792]);
        assert_eq!(f[4], (2 << 6) | (1 << 5));
        assert_eq!(&f[5..9], &65792u32.to_le_bytes());
    }

    #[test]
    fn block_splitting() {
        let payload = vec![0xabu8; MAX_BLOCK * 2 + 5];
        let f = frame(&payload);
        // Walk blocks after the 9-byte header (FCS flag 2).
        let mut i = 9;
        let mut sizes = Vec::new();
        loop {
            let h = u32::from_le_bytes([f[i], f[i + 1], f[i + 2], 0]);
            i += 3;
            let (last, ty, size) = (h & 1, (h >> 1) & 3, (h >> 3) as usize);
            assert_eq!(ty, 0, "raw block");
            sizes.push(size);
            i += size;
            if last == 1 {
                break;
            }
        }
        assert_eq!(sizes, vec![MAX_BLOCK, MAX_BLOCK, 5]);
        assert_eq!(i, f.len());
    }
}
