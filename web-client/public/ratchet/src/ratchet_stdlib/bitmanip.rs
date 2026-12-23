//! Bit-manipulation pure helpers: RISC-V Zbb / Zbkb / Zbc / Zbs
//! operations, width-generic over `Bits<N>`, plus the leading-zero
//! count / log2 / prefix-scan family (common_cells `cc_lzc`,
//! Chisel `Log2` / scan forms).
//!
//! # Attribution / license
//!
//! Operation semantics follow the RISC-V unprivileged ISA
//! specification (Zbb, Zbkb, Zbc, Zbs chapters; the manual is
//! CC-BY-4.0) and, for `lzc`/`tzc`/`log2_*`/scans, the contracts
//! of PULP common_cells `cc_lzc` (SHL-0.51, Apache-2.0 election)
//! and Chisel `chisel3.util` `Log2` (Apache-2.0), as censused in
//! the tranche-13 arithmetic census. This is a clean-room
//! spec-formula implementation, not a translation of Ibex
//! (Apache-2.0) or common_cells RTL. File-level license:
//! Apache-2.0 (election); not covered by a blanket MIT grant.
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
//! # Contract choices where the ISA fixes a width
//!
//! The ISA forms operate at XLEN (32/64) with shift amounts taken
//! modulo XLEN. The generic helpers here take the shift/index
//! modulo `N`, which coincides with the ISA at `N = XLEN` for
//! in-range encodings and defines the out-of-range case instead
//! of leaving it unspecified. `clz`/`ctz` of zero return `N`
//! (ISA behaviour); `log2_floor(0)` returns 0 (Chisel `Log2`
//! circuit behaviour; prefer `lzc`, which reports emptiness).
//! `cpop` is the RISC-V name for the existing
//! `helpers::pure::pop_count` and delegates to it.
//! `clmul`/`clmulh`/`clmulr` need a double-width intermediate:
//! `R` is the intermediate width and must satisfy `R >= 2*N`
//! (asserted); call as `clmul::<64, 128>(a, b)`.
//! Byte forms (`orc_b`, `rev8`, `brev8`) require `N % 8 == 0`;
//! `pack` requires even `N`; `packh` requires `N >= 16`;
//! `sext_b/h/w` and `zext_b/h/w` require `N >= 8/16/32`.
//! All requirements are asserted, never silently truncated.
//!
//! # Equivalence judge
//!
//! Exhaustive spec-formula goldens at small widths (every input
//! at N = 1..=8 unary, every pair at N = 8 for binary ops
//! including `clmul*`), directed ISA corner cases at 32/64, and
//! deterministic randomized goldens at 32/64/128 against
//! `u128`/`i128` formulas (see `tests/bitmanip.rs`).

pub use pure::{
    andn, bclr, bclri, bext, bexti, binv, binvi, brev8, bset, bseti, clmul, clmul_full, clmulh,
    clmulr, clz, cpop, ctz, log2_ceil, log2_floor, low_mask, lzc, max_s, max_u, min_s, min_u,
    orc_b, orn, pack, packh, rev8, rol, roli, ror, rori, scan_or_down, scan_or_up, sext_b,
    sext_from, sext_h, sext_w, tzc, xnor, zext_b, zext_from, zext_h, zext_w,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Zbb `clz`: count of leading zero bits; `clz(0) == N`.
    pub fn clz<const N: usize>(x: Bits<N>) -> u32 {
        let mut count = 0u32;
        let mut i = N;
        let mut seen = false;
        while i > 0 {
            i -= 1;
            if x.get(i) {
                seen = true;
            } else if !seen {
                count += 1;
            }
        }
        count
    }

    /// Zbb `ctz`: count of trailing zero bits; `ctz(0) == N`.
    pub fn ctz<const N: usize>(x: Bits<N>) -> u32 {
        let mut count = 0u32;
        let mut i = 0usize;
        let mut seen = false;
        while i < N {
            if x.get(i) {
                seen = true;
            } else if !seen {
                count += 1;
            }
            i += 1;
        }
        count
    }

    /// Zbb `cpop`: population count. Delegates to the existing
    /// Chisel-derived `helpers::pure::pop_count`.
    pub fn cpop<const N: usize>(x: Bits<N>) -> u32 {
        crate::helpers::pure::pop_count(x)
    }

    /// common_cells `cc_lzc` contract: `(leading_zero_count,
    /// empty)` where `empty` reports the all-zero input (count
    /// is then `N`, as in `clz`).
    pub fn lzc<const N: usize>(x: Bits<N>) -> (u32, bool) {
        (clz(x), x.is_zero())
    }

    /// Trailing counterpart of `lzc` (`cc_lzc` MODE=trailing).
    pub fn tzc<const N: usize>(x: Bits<N>) -> (u32, bool) {
        (ctz(x), x.is_zero())
    }

    /// Chisel `Log2`: floor of log2, i.e. index of the most
    /// significant set bit; `log2_floor(0) == 0` (circuit
    /// behaviour — use `lzc` when zero is possible).
    pub fn log2_floor<const N: usize>(x: Bits<N>) -> u32 {
        if x.is_zero() {
            0
        } else {
            (N - 1) as u32 - clz(x)
        }
    }

    /// Ceiling of log2: smallest `k` with `2^k >= x`;
    /// `log2_ceil(0) == log2_ceil(1) == 0`.
    pub fn log2_ceil<const N: usize>(x: Bits<N>) -> u32 {
        if x.is_zero() || x == Bits::<N>::from_u64(1) {
            0
        } else {
            log2_floor(x - Bits::<N>::from_u64(1)) + 1
        }
    }

    /// Prefix-OR scan upward: result bit `i` is the OR of
    /// `x[i..=0]` (Chisel `scanOr` direction).
    pub fn scan_or_up<const N: usize>(x: Bits<N>) -> Bits<N> {
        let mut result = Bits::<N>::ZERO;
        let mut seen = false;
        let mut i = 0usize;
        while i < N {
            if x.get(i) {
                seen = true;
            }
            result.set(i, seen);
            i += 1;
        }
        result
    }

    /// Prefix-OR scan downward: result bit `i` is the OR of
    /// `x[N-1..=i]`; `clz` of the result is 0 unless `x` is 0.
    pub fn scan_or_down<const N: usize>(x: Bits<N>) -> Bits<N> {
        let mut result = Bits::<N>::ZERO;
        let mut seen = false;
        let mut i = N;
        while i > 0 {
            i -= 1;
            if x.get(i) {
                seen = true;
            }
            result.set(i, seen);
        }
        result
    }

    /// Mask with the low `k` bits set; `k >= N` yields all ones
    /// (HardFloat `lowMask` shape).
    pub fn low_mask<const N: usize>(k: u32) -> Bits<N> {
        let mut result = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            if (i as u32) < k {
                result.set(i, true);
            }
            i += 1;
        }
        result
    }

    /// Zbb `minu`.
    pub fn min_u<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        if a < b {
            a
        } else {
            b
        }
    }

    /// Zbb `maxu`.
    pub fn max_u<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        if a > b {
            a
        } else {
            b
        }
    }

    fn signed_less<const N: usize>(a: Bits<N>, b: Bits<N>) -> bool {
        let sa = a.get(N - 1);
        let sb = b.get(N - 1);
        if sa != sb {
            sa
        } else {
            a < b
        }
    }

    /// Zbb `min` (signed).
    pub fn min_s<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        if signed_less(a, b) {
            a
        } else {
            b
        }
    }

    /// Zbb `max` (signed).
    pub fn max_s<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        if signed_less(a, b) {
            b
        } else {
            a
        }
    }

    /// Sign-extend the low `w` bits of `x` to width `N`
    /// (`1 <= w <= N`, asserted).
    pub fn sext_from<const N: usize>(x: Bits<N>, w: usize) -> Bits<N> {
        assert!(w >= 1 && w <= N);
        let sign = x.get(w - 1);
        let mut result = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            if i < w {
                result.set(i, x.get(i));
            } else {
                result.set(i, sign);
            }
            i += 1;
        }
        result
    }

    /// Zero-extend the low `w` bits of `x` to width `N`
    /// (`w <= N`, asserted).
    pub fn zext_from<const N: usize>(x: Bits<N>, w: usize) -> Bits<N> {
        assert!(w <= N);
        let mut result = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < w {
            result.set(i, x.get(i));
            i += 1;
        }
        result
    }

    /// Zbb `sext.b` (requires `N >= 8`).
    pub fn sext_b<const N: usize>(x: Bits<N>) -> Bits<N> {
        sext_from(x, 8)
    }

    /// Zbb `sext.h` (requires `N >= 16`).
    pub fn sext_h<const N: usize>(x: Bits<N>) -> Bits<N> {
        sext_from(x, 16)
    }

    /// RV64 `sext.w` (requires `N >= 32`).
    pub fn sext_w<const N: usize>(x: Bits<N>) -> Bits<N> {
        sext_from(x, 32)
    }

    /// Zbkb `zext.b` (requires `N >= 8`).
    pub fn zext_b<const N: usize>(x: Bits<N>) -> Bits<N> {
        zext_from(x, 8)
    }

    /// Zbkb `zext.h` (requires `N >= 16`).
    pub fn zext_h<const N: usize>(x: Bits<N>) -> Bits<N> {
        zext_from(x, 16)
    }

    /// `zext.w` form (requires `N >= 32`).
    pub fn zext_w<const N: usize>(x: Bits<N>) -> Bits<N> {
        zext_from(x, 32)
    }

    /// Zbb `rol`: rotate left by `sh mod N`.
    pub fn rol<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        let s = (sh as usize) % N;
        (x << s) | (x >> (N - s))
    }

    /// Zbb `ror`: rotate right by `sh mod N`.
    pub fn ror<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        let s = (sh as usize) % N;
        (x >> s) | (x << (N - s))
    }

    /// Zbb `rori` immediate form; identical to `ror` (the
    /// immediate is the shift argument).
    pub fn rori<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        ror(x, sh)
    }

    /// Rotate-left immediate form; identical to `rol`.
    pub fn roli<const N: usize>(x: Bits<N>, sh: u32) -> Bits<N> {
        rol(x, sh)
    }

    /// Zbb `orc.b`: each byte becomes `0xff` if any of its bits
    /// is set, else `0x00` (requires `N % 8 == 0`).
    pub fn orc_b<const N: usize>(x: Bits<N>) -> Bits<N> {
        assert!(N % 8 == 0);
        let mut result = Bits::<N>::ZERO;
        let mut byte = 0usize;
        while byte < N / 8 {
            let mut any = false;
            let mut i = 0usize;
            while i < 8 {
                if x.get(byte * 8 + i) {
                    any = true;
                }
                i += 1;
            }
            let mut j = 0usize;
            while j < 8 {
                result.set(byte * 8 + j, any);
                j += 1;
            }
            byte += 1;
        }
        result
    }

    /// Zbb `rev8`: reverse the byte order (requires
    /// `N % 8 == 0`).
    pub fn rev8<const N: usize>(x: Bits<N>) -> Bits<N> {
        assert!(N % 8 == 0);
        let mut result = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            let byte = i / 8;
            let bit = i % 8;
            result.set((N / 8 - 1 - byte) * 8 + bit, x.get(i));
            i += 1;
        }
        result
    }

    /// Zbkb `brev8`: reverse the bits within each byte
    /// (requires `N % 8 == 0`).
    pub fn brev8<const N: usize>(x: Bits<N>) -> Bits<N> {
        assert!(N % 8 == 0);
        let mut result = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            let byte = i / 8;
            let bit = i % 8;
            result.set(byte * 8 + (7 - bit), x.get(i));
            i += 1;
        }
        result
    }

    /// Full carry-less product of `a` and `b` in width `R`
    /// (requires `R >= 2*N`, asserted).
    pub fn clmul_full<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<R> {
        assert!(R >= 2 * N);
        let wide = a.zext::<R>();
        let mut result = Bits::<R>::ZERO;
        let mut i = 0usize;
        while i < N {
            if b.get(i) {
                result = result ^ (wide << i);
            }
            i += 1;
        }
        result
    }

    /// Zbc `clmul`: low `N` bits of the carry-less product.
    pub fn clmul<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        clmul_full::<N, R>(a, b).slice::<N>(0)
    }

    /// Zbc `clmulh`: bits `[2N-1:N]` of the carry-less product.
    pub fn clmulh<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        clmul_full::<N, R>(a, b).slice::<N>(N)
    }

    /// Zbc `clmulr`: bits `[2N-2:N-1]` of the carry-less
    /// product (the reversed-operand form).
    pub fn clmulr<const N: usize, const R: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        clmul_full::<N, R>(a, b).slice::<N>(N - 1)
    }

    /// Zbs `bclr`: clear bit `idx mod N`.
    pub fn bclr<const N: usize>(x: Bits<N>, idx: u32) -> Bits<N> {
        let mut result = x;
        result.set((idx as usize) % N, false);
        result
    }

    /// Zbs `bset`: set bit `idx mod N`.
    pub fn bset<const N: usize>(x: Bits<N>, idx: u32) -> Bits<N> {
        let mut result = x;
        result.set((idx as usize) % N, true);
        result
    }

    /// Zbs `binv`: invert bit `idx mod N`.
    pub fn binv<const N: usize>(x: Bits<N>, idx: u32) -> Bits<N> {
        let i = (idx as usize) % N;
        let mut result = x;
        result.set(i, !x.get(i));
        result
    }

    /// Zbs `bext`: extract bit `idx mod N` as `bool` (the ISA
    /// writes 0/1 to `rd`; zero-extend at the call site).
    pub fn bext<const N: usize>(x: Bits<N>, idx: u32) -> bool {
        x.get((idx as usize) % N)
    }

    /// Zbs `bclri` immediate form; identical to `bclr`.
    pub fn bclri<const N: usize>(x: Bits<N>, idx: u32) -> Bits<N> {
        bclr(x, idx)
    }

    /// Zbs `bseti` immediate form; identical to `bset`.
    pub fn bseti<const N: usize>(x: Bits<N>, idx: u32) -> Bits<N> {
        bset(x, idx)
    }

    /// Zbs `binvi` immediate form; identical to `binv`.
    pub fn binvi<const N: usize>(x: Bits<N>, idx: u32) -> Bits<N> {
        binv(x, idx)
    }

    /// Zbs `bexti` immediate form; identical to `bext`.
    pub fn bexti<const N: usize>(x: Bits<N>, idx: u32) -> bool {
        bext(x, idx)
    }

    /// Zbb/Zbkb `andn`: `a & !b`.
    pub fn andn<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        a & !b
    }

    /// Zbb/Zbkb `orn`: `a | !b`.
    pub fn orn<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        a | !b
    }

    /// Zbb/Zbkb `xnor`: `!(a ^ b)`.
    pub fn xnor<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        !(a ^ b)
    }

    /// Zbkb `pack`: low half of the result is the low half of
    /// `a`, high half is the low half of `b` (requires even
    /// `N`).
    pub fn pack<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        assert!(N % 2 == 0);
        let mut result = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N / 2 {
            result.set(i, a.get(i));
            result.set(i + N / 2, b.get(i));
            i += 1;
        }
        result
    }

    /// Zbkb `packh`: low byte of `a` in bits `[7:0]`, low byte
    /// of `b` in bits `[15:8]`, zeros above (requires
    /// `N >= 16`).
    pub fn packh<const N: usize>(a: Bits<N>, b: Bits<N>) -> Bits<N> {
        assert!(N >= 16);
        let mut result = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < 8 {
            result.set(i, a.get(i));
            result.set(i + 8, b.get(i));
            i += 1;
        }
        result
    }
}
