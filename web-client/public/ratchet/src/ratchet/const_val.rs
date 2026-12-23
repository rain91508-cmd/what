//! `Const<T>`: elaboration-constant values in the type (spec §1,
//! ruled 2026-12-22 Q4/Q5).
//!
//! A `Const<T>` is a value fixed at elaboration: a config (plain)
//! field read, a const generic, a literal, or a computation over
//! other `Const` values. Topology sites (`Sim::add_if`,
//! `present_if`, `bind_if`, `Sim::add_count`) take `Const<bool>` /
//! `Const<usize>`, so a data-dependent topology condition is a
//! rustc type error at the site, not a late lowerer rejection.
//!
//! Minting is restricted; there is deliberately no public
//! constructor from a plain `T` and no `From<T>`:
//!
//! - config fields: the generated `self.cfg_<field>()` accessor
//!   (plain fields are frozen after `construct`, §1; the accessor
//!   is generated only for plain fields — unconditionally for
//!   scalar/`Bits`/array/tuple/`Option` and generic config types,
//!   by `#[const_cfg]` opt-in for concrete named config types —
//!   and the summary derivation charges the read as a
//!   non-touching const read, §4);
//! - literals / const generics / const items: [`const_lit!`],
//!   which wraps the expression in an inline `const` block, so
//!   rustc itself rejects a runtime value;
//! - operations on `Const` values (arithmetic, comparison, logic)
//!   yield `Const` values.
//!
//! Extraction is explicit and one-way (Q4): `.get()` yields the
//! plain `T`; there is no `Deref`, and no way back. `Const` fields
//! as a field class are deferred (Q5): config (plain) fields are
//! the storage, `Const<T>` is the value type that flows from them.
//!
//! Overflow pinning (§1) applies identically: plain-integer
//! `Const` arithmetic faults on overflow in every profile (the
//! operations are `checked_*` plus a named fault, so the semantics
//! do not depend on the consuming crate's profile pin); wrapping
//! is spelled `wrapping_*` / `saturating_*` / `checked_*`, and
//! `Const<Bits<N>>` arithmetic wraps modulo 2^N as `Bits<N>` does.

use crate::Bits;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Add, BitAnd, BitOr, BitXor, Div, Mul, Neg, Not, Rem, Shl, Shr, Sub};

/// An elaboration-constant value of type `T`. See the module docs
/// for the minting rules; the only extraction is [`Const::get`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Const<T: Copy>(T);

impl<T: Copy> Const<T> {
    /// Minting primitive for the generated `cfg_<field>()`
    /// accessors and the [`const_lit!`] macro. Not model API:
    /// spelling it in a checked body is rejected by the macro
    /// layer (not a `pure::` helper), and the rustc driver rejects
    /// a mint whose argument is neither a compile-time constant
    /// nor a direct plain (config) field read, so a runtime value
    /// cannot be laundered into a `Const` through unchecked code.
    #[doc(hidden)]
    pub const fn __cl_mint(v: T) -> Self {
        Const(v)
    }

    /// Extract the plain value (Q4: explicit, one-way; no `Deref`).
    pub fn get(self) -> T {
        self.0
    }
}

impl Const<bool> {
    pub const TRUE: Self = Const(true);
    pub const FALSE: Self = Const(false);
}

impl<T: Copy + fmt::Debug> fmt::Debug for Const<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Const({:?})", self.0)
    }
}

impl<T: Copy + fmt::Display> fmt::Display for Const<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl<T: Copy + Hash> Hash for Const<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

/// Mint a `Const<T>` from a literal, const generic, or constant
/// expression. The expression is evaluated in an inline `const`
/// block, so a runtime value is a rustc error:
///
/// ```ignore
/// let n: Const<usize> = const_lit!(N + 1);
/// let on: Const<bool> = const_lit!(ENABLE != 0);
/// ```
///
/// Config (plain) fields are minted with the generated
/// `self.cfg_<field>()` accessor instead; `const_lit!(self.x)` is
/// rejected by name in checked bodies.
#[macro_export]
macro_rules! const_lit {
    ($e:expr) => {
        const { $crate::Const::__cl_mint($e) }
    };
}

fn overflow_fault(op: &str) -> ! {
    panic!(
        "CL hard error: Const arithmetic overflow in `{op}` \
         (overflow is pinned to fault in every profile, spec §1; \
         spell wrapping_*/saturating_*/checked_* for other semantics)"
    )
}

/// Integer `Const` operations: faulting plain arithmetic plus the
/// spelled wrapping/saturating/checked forms, bitwise ops, shifts
/// by a `Const` amount, and checked casts to the topology widths.
macro_rules! const_int {
    ($($t:ty),*) => {$(
        impl Const<$t> {
            pub fn wrapping_add(self, rhs: Self) -> Self {
                Const(self.0.wrapping_add(rhs.0))
            }
            pub fn wrapping_sub(self, rhs: Self) -> Self {
                Const(self.0.wrapping_sub(rhs.0))
            }
            pub fn wrapping_mul(self, rhs: Self) -> Self {
                Const(self.0.wrapping_mul(rhs.0))
            }
            pub fn wrapping_div(self, rhs: Self) -> Self {
                Const(self.0.wrapping_div(rhs.0))
            }
            pub fn wrapping_rem(self, rhs: Self) -> Self {
                Const(self.0.wrapping_rem(rhs.0))
            }
            pub fn wrapping_neg(self) -> Self {
                Const(self.0.wrapping_neg())
            }
            pub fn saturating_add(self, rhs: Self) -> Self {
                Const(self.0.saturating_add(rhs.0))
            }
            pub fn saturating_sub(self, rhs: Self) -> Self {
                Const(self.0.saturating_sub(rhs.0))
            }
            pub fn saturating_mul(self, rhs: Self) -> Self {
                Const(self.0.saturating_mul(rhs.0))
            }
            pub fn checked_add(self, rhs: Self) -> Option<Self> {
                self.0.checked_add(rhs.0).map(Const)
            }
            pub fn checked_sub(self, rhs: Self) -> Option<Self> {
                self.0.checked_sub(rhs.0).map(Const)
            }
            pub fn checked_mul(self, rhs: Self) -> Option<Self> {
                self.0.checked_mul(rhs.0).map(Const)
            }
            pub fn checked_div(self, rhs: Self) -> Option<Self> {
                self.0.checked_div(rhs.0).map(Const)
            }
            pub fn checked_rem(self, rhs: Self) -> Option<Self> {
                self.0.checked_rem(rhs.0).map(Const)
            }
            pub fn checked_neg(self) -> Option<Self> {
                self.0.checked_neg().map(Const)
            }
            /// Checked cast to the topology count width; faults
            /// (named) if the value does not fit.
            pub fn as_usize(self) -> Const<usize> {
                match usize::try_from(self.0) {
                    Ok(v) => Const(v),
                    Err(_) => panic!(
                        "CL hard error: Const value {} does not fit in usize \
                         (as_usize cast in elaboration-constant arithmetic)",
                        self.0
                    ),
                }
            }
            pub fn as_u64(self) -> Const<u64> {
                match u64::try_from(self.0) {
                    Ok(v) => Const(v),
                    Err(_) => panic!(
                        "CL hard error: Const value {} does not fit in u64 \
                         (as_u64 cast in elaboration-constant arithmetic)",
                        self.0
                    ),
                }
            }
            pub fn as_i64(self) -> Const<i64> {
                match i64::try_from(self.0) {
                    Ok(v) => Const(v),
                    Err(_) => panic!(
                        "CL hard error: Const value {} does not fit in i64 \
                         (as_i64 cast in elaboration-constant arithmetic)",
                        self.0
                    ),
                }
            }
            pub fn is_zero(self) -> Const<bool> {
                Const(self.0 == 0)
            }
        }
        impl Add for Const<$t> {
            type Output = Self;
            fn add(self, rhs: Self) -> Self {
                match self.0.checked_add(rhs.0) {
                    Some(v) => Const(v),
                    None => overflow_fault("add"),
                }
            }
        }
        impl Sub for Const<$t> {
            type Output = Self;
            fn sub(self, rhs: Self) -> Self {
                match self.0.checked_sub(rhs.0) {
                    Some(v) => Const(v),
                    None => overflow_fault("sub"),
                }
            }
        }
        impl Mul for Const<$t> {
            type Output = Self;
            fn mul(self, rhs: Self) -> Self {
                match self.0.checked_mul(rhs.0) {
                    Some(v) => Const(v),
                    None => overflow_fault("mul"),
                }
            }
        }
        impl Div for Const<$t> {
            type Output = Self;
            fn div(self, rhs: Self) -> Self {
                match self.0.checked_div(rhs.0) {
                    Some(v) => Const(v),
                    None => overflow_fault("div"),
                }
            }
        }
        impl Rem for Const<$t> {
            type Output = Self;
            fn rem(self, rhs: Self) -> Self {
                match self.0.checked_rem(rhs.0) {
                    Some(v) => Const(v),
                    None => overflow_fault("rem"),
                }
            }
        }
        impl Neg for Const<$t> {
            type Output = Self;
            fn neg(self) -> Self {
                match self.0.checked_neg() {
                    Some(v) => Const(v),
                    None => overflow_fault("neg"),
                }
            }
        }
        impl BitAnd for Const<$t> {
            type Output = Self;
            fn bitand(self, rhs: Self) -> Self {
                Const(self.0 & rhs.0)
            }
        }
        impl BitOr for Const<$t> {
            type Output = Self;
            fn bitor(self, rhs: Self) -> Self {
                Const(self.0 | rhs.0)
            }
        }
        impl BitXor for Const<$t> {
            type Output = Self;
            fn bitxor(self, rhs: Self) -> Self {
                Const(self.0 ^ rhs.0)
            }
        }
        impl Not for Const<$t> {
            type Output = Self;
            fn not(self) -> Self {
                Const(!self.0)
            }
        }
        impl Shl<Const<usize>> for Const<$t> {
            type Output = Self;
            fn shl(self, rhs: Const<usize>) -> Self {
                match u32::try_from(rhs.0).ok().and_then(|s| self.0.checked_shl(s)) {
                    Some(v) => Const(v),
                    None => overflow_fault("shl"),
                }
            }
        }
        impl Shr<Const<usize>> for Const<$t> {
            type Output = Self;
            fn shr(self, rhs: Const<usize>) -> Self {
                match u32::try_from(rhs.0).ok().and_then(|s| self.0.checked_shr(s)) {
                    Some(v) => Const(v),
                    None => overflow_fault("shr"),
                }
            }
        }
        impl Shl<Const<u32>> for Const<$t> {
            type Output = Self;
            fn shl(self, rhs: Const<u32>) -> Self {
                match self.0.checked_shl(rhs.0) {
                    Some(v) => Const(v),
                    None => overflow_fault("shl"),
                }
            }
        }
        impl Shr<Const<u32>> for Const<$t> {
            type Output = Self;
            fn shr(self, rhs: Const<u32>) -> Self {
                match self.0.checked_shr(rhs.0) {
                    Some(v) => Const(v),
                    None => overflow_fault("shr"),
                }
            }
        }
    )*};
}
const_int!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);

impl BitAnd for Const<bool> {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Const(self.0 & rhs.0)
    }
}
impl BitOr for Const<bool> {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Const(self.0 | rhs.0)
    }
}
impl BitXor for Const<bool> {
    type Output = Self;
    fn bitxor(self, rhs: Self) -> Self {
        Const(self.0 ^ rhs.0)
    }
}
impl Not for Const<bool> {
    type Output = Self;
    fn not(self) -> Self {
        Const(!self.0)
    }
}

/// `Const<Bits<N>>`: arithmetic wraps modulo 2^N, exactly as
/// `Bits<N>` arithmetic does (§1); views stay `Const`.
impl<const N: usize> Const<Bits<N>> {
    pub fn wrapping_add(self, rhs: Self) -> Self {
        Const(self.0.wrapping_add(rhs.0))
    }
    pub fn wrapping_sub(self, rhs: Self) -> Self {
        Const(self.0.wrapping_sub(rhs.0))
    }
    pub fn wrapping_mul(self, rhs: Self) -> Self {
        Const(self.0.wrapping_mul(rhs.0))
    }
    pub fn slice<const M: usize>(self, lo: usize) -> Const<Bits<M>> {
        Const(self.0.slice::<M>(lo))
    }
    pub fn zext<const M: usize>(self) -> Const<Bits<M>> {
        Const(self.0.zext::<M>())
    }
    pub fn sext<const M: usize>(self) -> Const<Bits<M>> {
        Const(self.0.sext::<M>())
    }
    pub fn concat<const M: usize, const R: usize>(self, other: Const<Bits<M>>) -> Const<Bits<R>> {
        Const(self.0.concat(other.0))
    }
    pub fn to_u64(self) -> Const<u64> {
        Const(self.0.to_u64())
    }
    pub fn to_u128(self) -> Const<u128> {
        Const(self.0.to_u128())
    }
    pub fn is_zero(self) -> Const<bool> {
        Const(self.0.is_zero())
    }
}

impl<const N: usize> Add for Const<Bits<N>> {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Const(self.0 + rhs.0)
    }
}
impl<const N: usize> Sub for Const<Bits<N>> {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Const(self.0 - rhs.0)
    }
}
impl<const N: usize> Mul for Const<Bits<N>> {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        Const(self.0 * rhs.0)
    }
}
impl<const N: usize> Neg for Const<Bits<N>> {
    type Output = Self;
    fn neg(self) -> Self {
        Const(-self.0)
    }
}
impl<const N: usize> BitAnd for Const<Bits<N>> {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Const(self.0 & rhs.0)
    }
}
impl<const N: usize> BitOr for Const<Bits<N>> {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Const(self.0 | rhs.0)
    }
}
impl<const N: usize> BitXor for Const<Bits<N>> {
    type Output = Self;
    fn bitxor(self, rhs: Self) -> Self {
        Const(self.0 ^ rhs.0)
    }
}
impl<const N: usize> Not for Const<Bits<N>> {
    type Output = Self;
    fn not(self) -> Self {
        Const(!self.0)
    }
}
impl<const N: usize> Shl<Const<usize>> for Const<Bits<N>> {
    type Output = Self;
    fn shl(self, rhs: Const<usize>) -> Self {
        Const(self.0 << rhs.0)
    }
}
impl<const N: usize> Shr<Const<usize>> for Const<Bits<N>> {
    type Output = Self;
    fn shr(self, rhs: Const<usize>) -> Self {
        Const(self.0 >> rhs.0)
    }
}
