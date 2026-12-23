//! Arbitrary-width bit vectors `Bits<N>` for CL modeling (spec §1).
//!
//! The PyMTL3 `BitsN` equivalent: an unsigned N-bit value with
//! wrapping arithmetic modulo 2^N, bit slicing, and concatenation.
//! Plain fixed-size data — inline storage, no heap — so it can be a
//! `#[state]` field, a `Pending<Bits<N>>` payload, a `Next<Bits<N>>`
//! value, or a temporary in a checked body.
//!
//! Width cap: stable Rust cannot size backing storage by
//! `N.div_ceil(64)` (that needs `generic_const_exprs`), so storage is
//! a fixed `[u64; 8]` and `N` is capped at [`MAX_BITS`] = 512,
//! enforced by a const assertion in every constructor. Widths above
//! the cap are a compile error, not a silent truncation.
//!
//! Invariant: bits at positions `>= N` in the backing words are
//! always zero; every operation masks before returning. Equality,
//! ordering, and hashing rely on it.
//!
//! Semantics choices (spec §1):
//! - arithmetic wraps modulo 2^N (`Bits<7>` 127 + 1 = 0);
//! - shifts are logical; shifting by `>= N` yields zero;
//! - `get`/`set`/`slice` index out of range panics, like array
//!   indexing;
//! - `to_u64`/`to_u128` return the low bits (truncation);
//!   `from_u64`/`from_u128` zero-extend, then mask to N bits.

use std::cmp::Ordering;
use std::fmt;
use std::ops::{
    Add, AddAssign, BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Mul, Neg,
    Not, Shl, Shr, Sub, SubAssign,
};

/// Maximum supported width. Backing storage is `[u64; MAX_BITS / 64]`.
pub const MAX_BITS: usize = 512;
const WORDS: usize = MAX_BITS / 64;

/// An unsigned `N`-bit vector, `1 <= N <= 512`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Bits<const N: usize> {
    words: [u64; WORDS],
}

impl<const N: usize> Bits<N> {
    const ASSERT_WIDTH: () = assert!(
        N >= 1 && N <= MAX_BITS,
        "Bits<N>: width must satisfy 1 <= N <= 512"
    );

    /// All-zero value. Usable as a `#[state]` default:
    /// `#[state(default = Bits::<37>::ZERO)]` (a path, not a call, so
    /// it passes the value-construction default rule, §2).
    pub const ZERO: Self = Self::zero();
    /// All-ones value (low N bits set).
    pub const ONES: Self = Self::ones();

    pub const fn zero() -> Self {
        let _ = Self::ASSERT_WIDTH;
        Bits { words: [0; WORDS] }
    }

    pub const fn ones() -> Self {
        let _ = Self::ASSERT_WIDTH;
        let mut words = [u64::MAX; WORDS];
        let full = N / 64;
        let rem = N % 64;
        let mut i = full;
        if rem != 0 {
            words[full] = (1u64 << rem) - 1;
            i = full + 1;
        }
        while i < WORDS {
            words[i] = 0;
            i += 1;
        }
        Bits { words }
    }

    /// Zero-extend `v`, masking to N bits.
    pub const fn from_u64(v: u64) -> Self {
        let mut words = [0; WORDS];
        words[0] = v;
        Self::masked(words)
    }

    /// Zero-extend `v`, masking to N bits.
    pub const fn from_u128(v: u128) -> Self {
        let mut words = [0; WORDS];
        words[0] = v as u64;
        words[1] = (v >> 64) as u64;
        Self::masked(words)
    }

    const fn masked(mut words: [u64; WORDS]) -> Self {
        let _ = Self::ASSERT_WIDTH;
        let full = N / 64;
        let rem = N % 64;
        let mut i = full;
        if rem != 0 {
            words[full] &= (1u64 << rem) - 1;
            i = full + 1;
        }
        while i < WORDS {
            words[i] = 0;
            i += 1;
        }
        Bits { words }
    }

    /// Width in bits.
    pub const fn width(&self) -> usize {
        N
    }

    /// Backing words for waveform tracing (spec §9.1).
    pub(crate) fn __cl_trace_words(&self) -> [u64; WORDS] {
        self.words
    }

    pub fn is_zero(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    /// Low 64 bits (truncates if N > 64).
    pub fn to_u64(&self) -> u64 {
        self.words[0]
    }

    /// Low 128 bits (truncates if N > 128).
    pub fn to_u128(&self) -> u128 {
        self.words[0] as u128 | ((self.words[1] as u128) << 64)
    }

    /// Signed interpretation, sign-extended from bit N-1. For
    /// N > 128 the low 128 bits are interpreted as an `i128`
    /// (truncation, like `to_u128`).
    pub fn to_i128(&self) -> i128 {
        let v = self.to_u128();
        if N >= 128 {
            v as i128
        } else if self.get(N - 1) {
            (v | (!0u128 << N)) as i128
        } else {
            v as i128
        }
    }

    /// Bit `i` (0 = LSB). Panics if `i >= N`, like array indexing.
    pub fn get(&self, i: usize) -> bool {
        assert!(i < N, "Bits<{N}>::get: index {i} out of range");
        (self.words[i / 64] >> (i % 64)) & 1 == 1
    }

    /// Set bit `i` (0 = LSB). Panics if `i >= N`.
    pub fn set(&mut self, i: usize, v: bool) {
        assert!(i < N, "Bits<{N}>::set: index {i} out of range");
        if v {
            self.words[i / 64] |= 1u64 << (i % 64);
        } else {
            self.words[i / 64] &= !(1u64 << (i % 64));
        }
    }

    /// Bits `[lo + M - 1 : lo]` as a `Bits<M>` (PyMTL3 `x[hi:lo]`
    /// with `hi = lo + M - 1`). Panics if `lo + M > N`.
    pub fn slice<const M: usize>(&self, lo: usize) -> Bits<M> {
        assert!(
            lo + M <= N,
            "Bits<{N}>::slice::<{M}>: lo {lo} out of range"
        );
        let shifted = *self >> lo;
        let mut words = [0; WORDS];
        words.copy_from_slice(&shifted.words);
        Bits::<M>::masked(words)
    }

    /// Concatenate: `self` in the high bits, `other` in the low
    /// bits. Stable Rust cannot write the result width as
    /// `Bits<{N + M}>` (needs `generic_const_exprs`), so the result
    /// width `R` is a parameter checked at compile time:
    /// `let c: Bits<74> = a.concat(b);` infers `R` from the target
    /// type, and `R != N + M` is a compile error.
    pub fn concat<const M: usize, const R: usize>(&self, other: Bits<M>) -> Bits<R> {
        const { assert!(R == N + M, "Bits::concat: result width R must equal N + M") }
        let hi = Bits::<R>::masked(self.words) << M;
        let lo = Bits::<R>::masked(other.words);
        hi | lo
    }

    /// Zero-extend to width `M >= N` (compile error if `M < N`).
    pub fn zext<const M: usize>(&self) -> Bits<M> {
        const { assert!(M >= N, "Bits::zext: target width M must be >= N") }
        Bits::<M>::masked(self.words)
    }

    /// Sign-extend from bit N-1 to width `M >= N`
    /// (compile error if `M < N`).
    pub fn sext<const M: usize>(&self) -> Bits<M> {
        const { assert!(M >= N, "Bits::sext: target width M must be >= N") }
        if self.get(N - 1) {
            let ones = Bits::<M>::ones() << N;
            Bits::<M>::masked(self.words) | ones
        } else {
            Bits::<M>::masked(self.words)
        }
    }

    /// Alias for [`Bits::sext`].
    pub fn sign_extend<const M: usize>(&self) -> Bits<M> {
        self.sext::<M>()
    }

    pub fn wrapping_add(&self, rhs: Self) -> Self {
        let mut words = [0; WORDS];
        let mut carry = 0u128;
        for i in 0..WORDS {
            let s = self.words[i] as u128 + rhs.words[i] as u128 + carry;
            words[i] = s as u64;
            carry = s >> 64;
        }
        Self::masked(words)
    }

    pub fn wrapping_sub(&self, rhs: Self) -> Self {
        let mut words = [0; WORDS];
        let mut borrow = 0i128;
        for i in 0..WORDS {
            let d = self.words[i] as i128 - rhs.words[i] as i128 - borrow;
            words[i] = d as u64;
            borrow = if d < 0 { 1 } else { 0 };
        }
        Self::masked(words)
    }

    /// Low N bits of the product.
    pub fn wrapping_mul(&self, rhs: Self) -> Self {
        let mut words = [0; WORDS];
        for i in 0..WORDS {
            if self.words[i] == 0 {
                continue;
            }
            let mut carry = 0u128;
            for j in 0..(WORDS - i) {
                let idx = i + j;
                let p = self.words[i] as u128 * rhs.words[j] as u128
                    + words[idx] as u128
                    + carry;
                words[idx] = p as u64;
                carry = p >> 64;
            }
        }
        Self::masked(words)
    }

    pub fn wrapping_neg(&self) -> Self {
        Self::zero().wrapping_sub(*self)
    }
}

impl Bits<1> {
    pub fn from_bool(v: bool) -> Self {
        Bits::from_u64(v as u64)
    }

    pub fn to_bool(&self) -> bool {
        self.words[0] & 1 == 1
    }
}

impl<const N: usize> Default for Bits<N> {
    fn default() -> Self {
        Self::zero()
    }
}

impl<const N: usize> PartialOrd for Bits<N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Unsigned ordering.
impl<const N: usize> Ord for Bits<N> {
    fn cmp(&self, other: &Self) -> Ordering {
        for i in (0..WORDS).rev() {
            match self.words[i].cmp(&other.words[i]) {
                Ordering::Equal => {}
                ord => return ord,
            }
        }
        Ordering::Equal
    }
}

impl<const N: usize> Add for Bits<N> {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
}

impl<const N: usize> Sub for Bits<N> {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

impl<const N: usize> Mul for Bits<N> {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        self.wrapping_mul(rhs)
    }
}

impl<const N: usize> Neg for Bits<N> {
    type Output = Self;
    fn neg(self) -> Self {
        self.wrapping_neg()
    }
}

impl<const N: usize> BitAnd for Bits<N> {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        let mut words = [0; WORDS];
        for i in 0..WORDS {
            words[i] = self.words[i] & rhs.words[i];
        }
        Self::masked(words)
    }
}

impl<const N: usize> BitOr for Bits<N> {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        let mut words = [0; WORDS];
        for i in 0..WORDS {
            words[i] = self.words[i] | rhs.words[i];
        }
        Self::masked(words)
    }
}

impl<const N: usize> BitXor for Bits<N> {
    type Output = Self;
    fn bitxor(self, rhs: Self) -> Self {
        let mut words = [0; WORDS];
        for i in 0..WORDS {
            words[i] = self.words[i] ^ rhs.words[i];
        }
        Self::masked(words)
    }
}

impl<const N: usize> Not for Bits<N> {
    type Output = Self;
    fn not(self) -> Self {
        let mut words = [0; WORDS];
        for i in 0..WORDS {
            words[i] = !self.words[i];
        }
        Self::masked(words)
    }
}

/// Logical shift left; shift `>= N` yields zero.
impl<const N: usize> Shl<usize> for Bits<N> {
    type Output = Self;
    fn shl(self, sh: usize) -> Self {
        if sh >= N {
            return Self::zero();
        }
        let word_sh = sh / 64;
        let bit_sh = sh % 64;
        let mut words = [0; WORDS];
        for i in (0..WORDS).rev() {
            if i < word_sh {
                continue;
            }
            let mut v = self.words[i - word_sh] << bit_sh;
            if bit_sh != 0 && i - word_sh > 0 {
                v |= self.words[i - word_sh - 1] >> (64 - bit_sh);
            }
            words[i] = v;
        }
        Self::masked(words)
    }
}

/// Logical shift right; shift `>= N` yields zero.
impl<const N: usize> Shr<usize> for Bits<N> {
    type Output = Self;
    fn shr(self, sh: usize) -> Self {
        if sh >= N {
            return Self::zero();
        }
        let word_sh = sh / 64;
        let bit_sh = sh % 64;
        let mut words = [0; WORDS];
        for i in 0..WORDS {
            if i + word_sh >= WORDS {
                continue;
            }
            let mut v = self.words[i + word_sh] >> bit_sh;
            if bit_sh != 0 && i + word_sh + 1 < WORDS {
                v |= self.words[i + word_sh + 1] << (64 - bit_sh);
            }
            words[i] = v;
        }
        Self::masked(words)
    }
}

macro_rules! assign_op {
    ($trait:ident, $method:ident, $op:tt) => {
        impl<const N: usize> $trait for Bits<N> {
            fn $method(&mut self, rhs: Self) {
                *self = *self $op rhs;
            }
        }
    };
}
assign_op!(AddAssign, add_assign, +);
assign_op!(SubAssign, sub_assign, -);
assign_op!(BitAndAssign, bitand_assign, &);
assign_op!(BitOrAssign, bitor_assign, |);
assign_op!(BitXorAssign, bitxor_assign, ^);

impl<const N: usize> fmt::LowerHex for Bits<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = N.div_ceil(4);
        // Print from the most significant nibble; words are little-endian.
        for d in (0..digits).rev() {
            let nib = (self.words[d * 4 / 64] >> ((d * 4) % 64)) & 0xf;
            write!(f, "{nib:x}")?;
        }
        Ok(())
    }
}

impl<const N: usize> fmt::UpperHex for Bits<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = N.div_ceil(4);
        for d in (0..digits).rev() {
            let nib = (self.words[d * 4 / 64] >> ((d * 4) % 64)) & 0xf;
            write!(f, "{nib:X}")?;
        }
        Ok(())
    }
}

impl<const N: usize> fmt::Binary for Bits<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for i in (0..N).rev() {
            write!(f, "{}", if self.get(i) { 1 } else { 0 })?;
        }
        Ok(())
    }
}

/// `0x` followed by width-appropriate hex digits.
impl<const N: usize> fmt::Display for Bits<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:x}", self)
    }
}

impl<const N: usize> fmt::Debug for Bits<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bits<{N}>(0x{:x})", self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_construct_and_mask() {
        assert_eq!(Bits::<1>::ones().to_u64(), 1);
        assert_eq!(Bits::<7>::from_u64(0xff).to_u64(), 0x7f);
        assert_eq!(Bits::<37>::ones().to_u128(), (1u128 << 37) - 1);
        assert_eq!(Bits::<64>::ones().to_u64(), u64::MAX);
        assert_eq!(Bits::<65>::ones().to_u128(), (1u128 << 65) - 1);
        assert_eq!(Bits::<128>::ones().to_u128(), u128::MAX);
        let m = Bits::<256>::ones();
        assert_eq!(m.to_u128(), u128::MAX);
        assert!(m.get(255));
        let max = Bits::<512>::ones();
        assert!(max.get(511));
        assert_eq!(max.slice::<1>(511), Bits::<1>::ones());
        assert_eq!(Bits::<37>::default(), Bits::<37>::zero());
        assert!(Bits::<37>::zero().is_zero());
    }

    #[test]
    fn masking_invariant() {
        // Not / neg / shifts never leave bits above N set.
        assert_eq!((!Bits::<37>::zero()).to_u128(), (1u128 << 37) - 1);
        assert_eq!((-Bits::<7>::from_u64(1)).to_u64(), 0x7f);
        assert_eq!((Bits::<37>::ones() << 36).to_u128(), 1u128 << 36);
        assert_eq!(Bits::<65>::from_u128(u128::MAX).to_u128(), (1u128 << 65) - 1);
    }

    #[test]
    fn add_sub_wrap_at_width() {
        assert_eq!(Bits::<7>::from_u64(127) + Bits::<7>::from_u64(1), Bits::<7>::zero());
        assert_eq!(
            Bits::<37>::ones() + Bits::<37>::from_u64(1),
            Bits::<37>::zero()
        );
        assert_eq!(
            Bits::<37>::zero() - Bits::<37>::from_u64(1),
            Bits::<37>::ones()
        );
        let a = Bits::<65>::from_u128((1u128 << 64) + 5);
        assert_eq!((a + Bits::<65>::from_u64(3)).to_u128(), (1u128 << 64) + 8);
        let mut x = Bits::<7>::from_u64(120);
        x += Bits::<7>::from_u64(10);
        assert_eq!(x.to_u64(), 2); // 130 mod 128
    }

    #[test]
    fn mul_low_bits() {
        assert_eq!(
            (Bits::<7>::from_u64(16) * Bits::<7>::from_u64(16)).to_u64(),
            0 // 256 mod 128
        );
        assert_eq!(
            (Bits::<37>::from_u64(1 << 20) * Bits::<37>::from_u64(1 << 20)).to_u128(),
            (1u128 << 40) & ((1u128 << 37) - 1)
        );
        let big = Bits::<256>::ones() * Bits::<256>::from_u64(2);
        assert_eq!(big.slice::<1>(255), Bits::<1>::ones());
        assert_eq!(big.slice::<8>(0).to_u64(), 0xfe);
    }

    #[test]
    fn bitwise_and_compare() {
        let a = Bits::<37>::from_u128(0x1_2345_6789u128);
        let b = Bits::<37>::from_u128(0x0_f0f0_f0f0u128);
        assert_eq!((a & b).to_u128(), 0x1_2345_6789 & 0x0_f0f0_f0f0);
        assert_eq!((a | b).to_u128(), 0x1_2345_6789 | 0x0_f0f0_f0f0);
        assert_eq!((a ^ a), Bits::<37>::zero());
        assert!(Bits::<37>::from_u64(5) < Bits::<37>::from_u64(6));
        assert!(Bits::<65>::from_u128(1u128 << 64) > Bits::<65>::from_u128((1u128 << 64) - 1));
        assert_eq!(Bits::<37>::from_u64(9).cmp(&Bits::<37>::from_u64(9)), Ordering::Equal);
    }

    #[test]
    fn shifts() {
        assert_eq!((Bits::<37>::from_u64(1) << 36).to_u128(), 1u128 << 36);
        assert_eq!(Bits::<37>::from_u64(1) << 37, Bits::<37>::zero());
        assert_eq!(Bits::<37>::ones() >> 37, Bits::<37>::zero());
        assert_eq!((Bits::<37>::ones() >> 36).to_u64(), 1);
        assert_eq!(
            (Bits::<128>::from_u128(1) << 127).to_u128(),
            1u128 << 127
        );
        assert_eq!(
            (Bits::<128>::from_u128(1u128 << 127) >> 127).to_u64(),
            1
        );
        // Cross-word shift.
        assert_eq!(
            (Bits::<256>::from_u64(0xab) << 68).slice::<8>(68).to_u64(),
            0xab
        );
    }

    #[test]
    fn get_set() {
        let mut x = Bits::<37>::zero();
        x.set(36, true);
        x.set(0, true);
        assert!(x.get(36) && x.get(0) && !x.get(35));
        x.set(36, false);
        assert!(!x.get(36));
        assert_eq!(Bits::<1>::from_bool(true).to_bool(), true);
        assert_eq!(Bits::<1>::from_bool(false).to_bool(), false);
    }

    #[test]
    #[should_panic]
    fn get_out_of_range_panics() {
        let _ = Bits::<37>::zero().get(37);
    }

    #[test]
    fn slice_concat_roundtrip() {
        let x = Bits::<37>::from_u128(0x1_2345_6789u128);
        let hi = x.slice::<17>(20);
        let lo = x.slice::<20>(0);
        let back: Bits<37> = hi.concat(lo);
        assert_eq!(back, x);
        assert_eq!(lo.to_u128(), 0x2345_6789u128 & ((1u128 << 20) - 1));
        let c: Bits<74> = x.concat(x);
        assert_eq!(c.slice::<37>(37), x);
        assert_eq!(c.slice::<37>(0), x);
    }

    #[test]
    fn zext_sext() {
        let neg = Bits::<7>::from_u64(0x7f); // -1 in 7 bits
        assert_eq!(neg.zext::<37>().to_u128(), 0x7f);
        assert_eq!(neg.sext::<37>(), Bits::<37>::ones());
        assert_eq!(neg.sign_extend::<128>().to_i128(), -1);
        let pos = Bits::<7>::from_u64(0x3f);
        assert_eq!(pos.sext::<37>().to_u128(), 0x3f);
        assert_eq!(Bits::<37>::ones().to_i128(), -1);
        assert_eq!(Bits::<37>::from_u128(1u128 << 36).to_i128(), -(1i128 << 36));
        assert_eq!(Bits::<128>::ones().to_i128(), -1);
    }

    #[test]
    fn conversions_roundtrip() {
        let v = 0xdead_beef_cafe_f00du128;
        assert_eq!(Bits::<128>::from_u128(v).to_u128(), v);
        assert_eq!(Bits::<64>::from_u64(0x1234).to_u64(), 0x1234);
        // Truncation on the way out.
        assert_eq!(Bits::<128>::from_u128(v).to_u64(), v as u64);
    }

    #[test]
    fn display_formats() {
        let x = Bits::<37>::from_u128(0x1_2345_6789u128);
        assert_eq!(format!("{x}"), "0x0123456789"); // 37 bits -> 10 hex digits
        assert_eq!(format!("{x:x}"), "0123456789");
        assert_eq!(format!("{:x}", Bits::<7>::from_u64(5)), "05");
        assert_eq!(format!("{:b}", Bits::<7>::from_u64(5)), "0000101");
        assert_eq!(format!("{:?}", Bits::<7>::from_u64(5)), "Bits<7>(0x05)");
    }
}
