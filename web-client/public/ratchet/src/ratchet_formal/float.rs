//! Floating-point formal surface (IEEE 754 via the SMT-LIB
//! floating-point theory, `QF_FP` / `QF_BVFP`).
//!
//! The transition-system encoder is bitvector/Int: a hardware
//! FP unit (FpDivSqrtCL and kin) carries its operands as
//! `Bits`, and its correctness statement -- "this bit pattern
//! is the correctly rounded quotient" -- had no formal
//! spelling. This module is that spelling: a typed FP
//! expression/predicate AST over arbitrary IEEE formats
//! (exponent/significand widths, significand including the
//! hidden bit as in SMT-LIB), all five rounding modes, the
//! full SMT-LIB FP operator set, and pair-required discharge
//! through the same solver configuration / capability gate /
//! proof cache as every other formal query. An engine with
//! no FP theory (yices) is refused by name at the capability
//! gate, never as a silent `Unknown` mid-proof.
//!
//! Semantics are SMT-LIB FP, which is IEEE 754 with two
//! named simplifications: NaN is a single value, and
//! `+0`/`-0` are distinct values that [`FpPred::Eq`]
//! (`fp.eq`, IEEE equality) identifies while
//! [`FpPred::SmtEq`] (`=`) distinguishes. The bit-level
//! layer below (`bits_*`, [`FpPred::has_bits`],
//! [`FpNanPolicy`]) states the hardware contracts SMT-LIB
//! cannot: sign/exponent/fraction fields, signaling vs
//! quiet NaN, NaN payload, quieting, canonical NaN, and
//! payload propagation -- all as BV expressions over the
//! pattern a unit actually carries. There is no FP-to-bits
//! operator in SMT-LIB (`fp.to_ieee_bv` is a z3 extension
//! cvc5/bitwuzla refuse), so [`FpPred::has_bits`] is the
//! observation: `bv` is *a* pattern of the value, exact
//! (unique) for non-NaN and set-valued for NaN, where every
//! NaN pattern qualifies. A deterministic payload contract
//! on an arithmetic result is therefore an assumption on
//! the result pattern (named in the report), never a
//! theorem of the FP theory -- that boundary is stated,
//! not papered over.
//!
//! Concrete evaluation ([`FpExpr::eval`], [`FpPred::eval`])
//! is exact for binary32/binary64 under round-to-nearest-even
//! (the host `f32`/`f64` operations are the correctly rounded
//! IEEE operations, FMA included) plus format-generic
//! classification/comparison/min/max/abs/neg over bit
//! patterns. Other rounding modes and other formats refuse
//! by name in the evaluator -- the solver surface covers
//! them; the evaluator is the differential/replay oracle,
//! not a second soft-float implementation. Counterexample
//! models carry FP variables as bit patterns, so a SAT leg
//! replays concretely whenever the predicate is in the
//! evaluator fragment.

use crate::smt::{smt_name, Expr, SolverResult, Sort};
use crate::solver::{QueryNeeds, SolverConfig};
use std::collections::BTreeMap;

/// An IEEE 754 binary interchange format: `eb` exponent
/// bits, `sb` significand bits including the hidden bit
/// (SMT-LIB `(_ FloatingPoint eb sb)`). Total width is
/// `eb + sb`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FpFormat {
    pub eb: u32,
    pub sb: u32,
}

impl FpFormat {
    pub const F16: FpFormat = FpFormat { eb: 5, sb: 11 };
    pub const BF16: FpFormat = FpFormat { eb: 8, sb: 8 };
    pub const F32: FpFormat = FpFormat { eb: 8, sb: 24 };
    pub const F64: FpFormat = FpFormat { eb: 11, sb: 53 };

    /// Custom format. SMT-LIB requires `eb >= 2`, `sb >= 2`;
    /// the total width is capped at 128 so a bit pattern
    /// always fits the model map's `u128`.
    pub fn new(eb: u32, sb: u32) -> Result<FpFormat, String> {
        if eb < 2 || sb < 2 {
            return Err(format!(
                "float format (eb={eb}, sb={sb}): SMT-LIB floating point needs eb >= 2 and sb >= 2 (named refusal)"
            ));
        }
        if eb + sb > 128 {
            return Err(format!(
                "float format (eb={eb}, sb={sb}): total width {} exceeds 128 (named refusal)",
                eb + sb
            ));
        }
        Ok(FpFormat { eb, sb })
    }

    pub fn width(self) -> u32 {
        self.eb + self.sb
    }
    /// Stored fraction bits (significand minus hidden bit).
    pub fn frac_bits(self) -> u32 {
        self.sb - 1
    }
    pub fn name(self) -> String {
        match self {
            FpFormat::F16 => "binary16".into(),
            FpFormat::BF16 => "bfloat16".into(),
            FpFormat::F32 => "binary32".into(),
            FpFormat::F64 => "binary64".into(),
            f => format!("fp(eb={},sb={})", f.eb, f.sb),
        }
    }
    fn smt_sort(self) -> String {
        format!("(_ FloatingPoint {} {})", self.eb, self.sb)
    }
    pub fn sign_mask(self) -> u128 {
        1u128 << (self.width() - 1)
    }
    pub fn exp_mask(self) -> u128 {
        ((1u128 << self.eb) - 1) << self.frac_bits()
    }
    pub fn frac_mask(self) -> u128 {
        (1u128 << self.frac_bits()) - 1
    }
    pub fn width_mask(self) -> u128 {
        if self.width() >= 128 {
            u128::MAX
        } else {
            (1u128 << self.width()) - 1
        }
    }
    /// The quiet bit: top fraction bit. A NaN with it set is
    /// quiet, clear is signaling (IEEE 754 interchange
    /// formats; the one encoding choice the standard leaves
    /// to implementations, fixed here and named).
    pub fn quiet_bit(self) -> u128 {
        1u128 << (self.frac_bits() - 1)
    }
    /// Payload bits carried below the quiet bit.
    pub fn payload_bits(self) -> u32 {
        self.frac_bits() - 1
    }
    pub fn payload_mask(self) -> u128 {
        if self.payload_bits() == 0 {
            0
        } else {
            (1u128 << self.payload_bits()) - 1
        }
    }
    /// Canonical quiet NaN pattern (RISC-V form: positive
    /// unless `negative`, quiet bit set, payload zero).
    pub fn canonical_nan_bits(self, negative: bool) -> u128 {
        (if negative { self.sign_mask() } else { 0 }) | self.exp_mask() | self.quiet_bit()
    }
}

/// IEEE 754 rounding-direction attributes, SMT-LIB names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoundingMode {
    /// Round to nearest, ties to even.
    Rne,
    /// Round to nearest, ties away from zero.
    Rna,
    /// Round toward +infinity.
    Rtp,
    /// Round toward -infinity.
    Rtn,
    /// Round toward zero.
    Rtz,
}

impl RoundingMode {
    pub fn smt(self) -> &'static str {
        match self {
            RoundingMode::Rne => "RNE",
            RoundingMode::Rna => "RNA",
            RoundingMode::Rtp => "RTP",
            RoundingMode::Rtn => "RTN",
            RoundingMode::Rtz => "RTZ",
        }
    }
    pub fn all() -> [RoundingMode; 5] {
        [
            RoundingMode::Rne,
            RoundingMode::Rna,
            RoundingMode::Rtp,
            RoundingMode::Rtn,
            RoundingMode::Rtz,
        ]
    }
}

/// Classification of a bit pattern in a format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpClass {
    Zero,
    Subnormal,
    Normal,
    Infinite,
    Nan,
}

/// Classify `bits` (masked to the format width) -- exact
/// for every format, no arithmetic involved.
pub fn classify_bits(format: FpFormat, bits: u128) -> FpClass {
    let bits = bits & format.width_mask();
    let exp = bits & format.exp_mask();
    let frac = bits & format.frac_mask();
    if exp == format.exp_mask() {
        if frac == 0 {
            FpClass::Infinite
        } else {
            FpClass::Nan
        }
    } else if exp == 0 {
        if frac == 0 {
            FpClass::Zero
        } else {
            FpClass::Subnormal
        }
    } else {
        FpClass::Normal
    }
}

/// Signaling vs quiet NaN, by the quiet bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpNanKind {
    Quiet,
    Signaling,
}

/// NaN kind of a pattern, `None` when it is not a NaN.
pub fn classify_nan_bits(format: FpFormat, bits: u128) -> Option<FpNanKind> {
    if classify_bits(format, bits) != FpClass::Nan {
        return None;
    }
    Some(if bits & format.quiet_bit() != 0 {
        FpNanKind::Quiet
    } else {
        FpNanKind::Signaling
    })
}

pub fn is_snan_bits(format: FpFormat, bits: u128) -> bool {
    classify_nan_bits(format, bits) == Some(FpNanKind::Signaling)
}

pub fn is_qnan_bits(format: FpFormat, bits: u128) -> bool {
    classify_nan_bits(format, bits) == Some(FpNanKind::Quiet)
}

/// NaN payload (fraction bits below the quiet bit), `None`
/// when the pattern is not a NaN.
pub fn nan_payload_bits(format: FpFormat, bits: u128) -> Option<u128> {
    if classify_bits(format, bits) != FpClass::Nan {
        return None;
    }
    Some(bits & format.payload_mask())
}

/// Quiet a pattern: a signaling NaN becomes quiet with sign
/// and payload preserved; every other pattern (quiet NaN
/// included) is unchanged. This is the bit-level half of
/// IEEE invalid-operation handling; whether an operation
/// quiets, propagates, or canonicalizes is the unit's
/// contract, stated with [`FpNanPolicy`].
pub fn quiet_nan_bits(format: FpFormat, bits: u128) -> u128 {
    let bits = bits & format.width_mask();
    if is_snan_bits(format, bits) {
        bits | format.quiet_bit()
    } else {
        bits
    }
}

// ---- Bit-level layer -------------------------------------
//
// BV expressions over the pattern a hardware unit carries.
// Every builder validates the pattern width against the
// format and refuses by name on mismatch -- a 32-bit pattern
// read as binary64 fields is a contract bug, not a proof.

fn check_pattern(format: FpFormat, bits: &Expr, what: &str) -> Result<(), String> {
    match bits.sort() {
        Sort::Bv(w) if w == format.width() => Ok(()),
        Sort::Bv(w) => Err(format!(
            "float {what}: pattern width {w} != {} width {} (named refusal)",
            format.name(),
            format.width()
        )),
        s => Err(format!(
            "float {what}: pattern sort {s:?} is not a bitvector (named refusal)"
        )),
    }
}

fn field(bits: &Expr, hi: u32, lo: u32) -> Expr {
    Expr::Extract(Box::new(bits.clone()), hi, lo)
}

fn field_eq(bits: &Expr, hi: u32, lo: u32, v: u128) -> Expr {
    Expr::eq(field(bits, hi, lo), Expr::bv(v, hi - lo + 1))
}

/// Sign bit as a 1-bit BV.
pub fn bits_sign(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_sign")?;
    Ok(field(&bits, format.width() - 1, format.width() - 1))
}

/// Exponent field as an `eb`-bit BV (biased, as stored).
pub fn bits_exponent(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_exponent")?;
    Ok(field(&bits, format.width() - 2, format.frac_bits()))
}

/// Fraction field as a `frac_bits`-bit BV (hidden bit not
/// included, as stored).
pub fn bits_fraction(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_fraction")?;
    Ok(field(&bits, format.frac_bits() - 1, 0))
}

/// NaN payload field (fraction below the quiet bit) as a
/// `payload_bits`-bit BV. Refuses when the format carries
/// no payload bits.
pub fn bits_payload(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_payload")?;
    if format.payload_bits() == 0 {
        return Err(format!(
            "float bits_payload: {} carries no payload bits below the quiet bit (named refusal)",
            format.name()
        ));
    }
    Ok(field(&bits, format.payload_bits() - 1, 0))
}

fn exp_all_ones(format: FpFormat, bits: &Expr) -> Expr {
    field_eq(
        bits,
        format.width() - 2,
        format.frac_bits(),
        (1u128 << format.eb) - 1,
    )
}

fn exp_zero(format: FpFormat, bits: &Expr) -> Expr {
    field_eq(bits, format.width() - 2, format.frac_bits(), 0)
}

fn frac_zero(format: FpFormat, bits: &Expr) -> Expr {
    field_eq(bits, format.frac_bits() - 1, 0, 0)
}

fn quiet_set(format: FpFormat, bits: &Expr) -> Expr {
    field_eq(bits, format.frac_bits() - 1, format.frac_bits() - 1, 1)
}

/// Bool BV predicate: pattern is a NaN (either kind).
pub fn bits_is_nan(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_is_nan")?;
    Ok(Expr::and(vec![
        exp_all_ones(format, &bits),
        frac_zero(format, &bits).not(),
    ]))
}

/// Bool BV predicate: pattern is a signaling NaN.
pub fn bits_is_snan(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_is_snan")?;
    Ok(Expr::and(vec![
        exp_all_ones(format, &bits),
        frac_zero(format, &bits).not(),
        quiet_set(format, &bits).not(),
    ]))
}

/// Bool BV predicate: pattern is a quiet NaN.
pub fn bits_is_qnan(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_is_qnan")?;
    Ok(Expr::and(vec![
        exp_all_ones(format, &bits),
        quiet_set(format, &bits),
    ]))
}

pub fn bits_is_infinite(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_is_infinite")?;
    Ok(Expr::and(vec![
        exp_all_ones(format, &bits),
        frac_zero(format, &bits),
    ]))
}

pub fn bits_is_zero(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_is_zero")?;
    Ok(Expr::and(vec![
        exp_zero(format, &bits),
        frac_zero(format, &bits),
    ]))
}

pub fn bits_is_subnormal(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_is_subnormal")?;
    Ok(Expr::and(vec![
        exp_zero(format, &bits),
        frac_zero(format, &bits).not(),
    ]))
}

pub fn bits_is_normal(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_is_normal")?;
    Ok(Expr::and(vec![
        exp_zero(format, &bits).not(),
        exp_all_ones(format, &bits).not(),
    ]))
}

/// Bool BV predicate: pattern is exactly the canonical
/// quiet NaN (either sign when `negative` is `None`).
pub fn bits_is_canonical_nan(
    format: FpFormat,
    bits: Expr,
    negative: Option<bool>,
) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_is_canonical_nan")?;
    Ok(match negative {
        Some(n) => Expr::eq(bits, Expr::bv(format.canonical_nan_bits(n), format.width())),
        None => Expr::or(vec![
            Expr::eq(
                bits.clone(),
                Expr::bv(format.canonical_nan_bits(false), format.width()),
            ),
            Expr::eq(
                bits,
                Expr::bv(format.canonical_nan_bits(true), format.width()),
            ),
        ]),
    })
}

/// Pack sign/exponent/fraction fields into a pattern.
/// Field widths must match the format exactly.
pub fn bits_pack(
    format: FpFormat,
    sign: Expr,
    exponent: Expr,
    fraction: Expr,
) -> Result<Expr, String> {
    for (what, e, w) in [
        ("sign", &sign, 1),
        ("exponent", &exponent, format.eb),
        ("fraction", &fraction, format.frac_bits()),
    ] {
        match e.sort() {
            Sort::Bv(v) if v == w => {}
            Sort::Bv(v) => {
                return Err(format!(
                    "float bits_pack {what}: width {v} != {w} for {} (named refusal)",
                    format.name()
                ))
            }
            s => {
                return Err(format!(
                    "float bits_pack {what}: sort {s:?} is not a bitvector (named refusal)"
                ))
            }
        }
    }
    Ok(Expr::Concat(
        Box::new(Expr::Concat(Box::new(sign), Box::new(exponent))),
        Box::new(fraction),
    ))
}

/// Build a NaN pattern from sign/payload/kind fields.
/// `sign` is 1-bit, `payload` is `payload_bits`-wide (a
/// zero-width payload refuses; use the canonical pattern).
/// A signaling result additionally needs the payload
/// nonzero at discharge time -- that obligation is the
/// caller's predicate, since the payload here is symbolic.
pub fn bits_make_nan(
    format: FpFormat,
    sign: Expr,
    payload: Expr,
    signaling: bool,
) -> Result<Expr, String> {
    if format.payload_bits() == 0 {
        return Err(format!(
            "float bits_make_nan: {} carries no payload bits; only the canonical NaN exists (named refusal)",
            format.name()
        ));
    }
    match payload.sort() {
        Sort::Bv(w) if w == format.payload_bits() => {}
        Sort::Bv(w) => {
            return Err(format!(
                "float bits_make_nan payload: width {w} != {} payload bits of {} (named refusal)",
                format.payload_bits(),
                format.name()
            ))
        }
        s => {
            return Err(format!(
                "float bits_make_nan payload: sort {s:?} is not a bitvector (named refusal)"
            ))
        }
    }
    let frac = Expr::Concat(
        Box::new(Expr::bv(if signaling { 0 } else { 1 }, 1)),
        Box::new(payload),
    );
    bits_pack(
        format,
        sign,
        Expr::bv((1u128 << format.eb) - 1, format.eb),
        frac,
    )
}

/// Pattern with sign bit cleared (bit-level `fp.abs`,
/// payload preserved -- unlike the FP value, where NaN
/// sign is unobservable).
pub fn bits_abs(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_abs")?;
    Ok(Expr::bvand(
        bits,
        Expr::bv(!format.sign_mask() & format.width_mask(), format.width()),
    ))
}

/// Pattern with sign bit flipped (bit-level `fp.neg`).
pub fn bits_neg(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_neg")?;
    Ok(Expr::bvxor(
        bits,
        Expr::bv(format.sign_mask(), format.width()),
    ))
}

/// Pattern of `bits` with the sign of `sign_source`
/// (IEEE `copysign`, payload preserved).
pub fn bits_copysign(format: FpFormat, bits: Expr, sign_source: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_copysign")?;
    check_pattern(format, &sign_source, "bits_copysign sign source")?;
    Ok(Expr::bvor(
        Expr::bvand(
            bits,
            Expr::bv(!format.sign_mask() & format.width_mask(), format.width()),
        ),
        Expr::bvand(sign_source, Expr::bv(format.sign_mask(), format.width())),
    ))
}

/// Quiet a symbolic pattern: signaling NaN gains the quiet
/// bit, sign/payload preserved; anything else unchanged.
/// Concrete twin: [`quiet_nan_bits`].
pub fn bits_quiet_nan(format: FpFormat, bits: Expr) -> Result<Expr, String> {
    check_pattern(format, &bits, "bits_quiet_nan")?;
    Ok(Expr::ite(
        bits_is_snan(format, bits.clone())?,
        Expr::bvor(bits.clone(), Expr::bv(format.quiet_bit(), format.width())),
        bits,
    ))
}

/// How a unit produces a NaN result pattern -- the contract
/// IEEE 754 leaves to implementations and SMT-LIB cannot
/// state. Stated here so a proof names its policy instead
/// of assuming one silently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpNanPolicy {
    /// Always the canonical quiet NaN (RISC-V).
    Canonical,
    /// Propagate the first NaN operand, quieted; canonical
    /// when neither operand is NaN (x86-style source order).
    PropagateFirst,
    /// Propagate the second NaN operand, quieted;
    /// canonical when neither operand is NaN.
    PropagateSecond,
}

/// Result NaN pattern under `policy` for operand patterns
/// `a`/`b`: the pattern the unit must produce when the
/// operation's result is NaN. Pair with
/// [`FpPred::has_bits`] on the arithmetic result plus this
/// equality on the carried pattern to state a full
/// payload contract.
pub fn nan_result_bits(
    format: FpFormat,
    policy: FpNanPolicy,
    a: Expr,
    b: Expr,
) -> Result<Expr, String> {
    check_pattern(format, &a, "nan_result_bits first operand")?;
    check_pattern(format, &b, "nan_result_bits second operand")?;
    let canonical = Expr::bv(format.canonical_nan_bits(false), format.width());
    let (first, second) = match policy {
        FpNanPolicy::Canonical => return Ok(canonical),
        FpNanPolicy::PropagateFirst => (a, b),
        FpNanPolicy::PropagateSecond => (b, a),
    };
    Ok(Expr::ite(
        bits_is_nan(format, first.clone())?,
        bits_quiet_nan(format, first)?,
        Expr::ite(
            bits_is_nan(format, second.clone())?,
            bits_quiet_nan(format, second)?,
            canonical,
        ),
    ))
}

/// Special values (`NaN`, infinities, signed zeros).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpSpecial {
    Nan,
    PosInf,
    NegInf,
    PosZero,
    NegZero,
}

impl FpSpecial {
    fn smt(self) -> &'static str {
        match self {
            FpSpecial::Nan => "NaN",
            FpSpecial::PosInf => "+oo",
            FpSpecial::NegInf => "-oo",
            FpSpecial::PosZero => "+zero",
            FpSpecial::NegZero => "-zero",
        }
    }
    fn bits(self, f: FpFormat) -> u128 {
        match self {
            // Canonical quiet NaN: exponent all ones, top
            // fraction bit set. Payload is not modeled.
            FpSpecial::Nan => f.exp_mask() | (1u128 << (f.frac_bits() - 1)),
            FpSpecial::PosInf => f.exp_mask(),
            FpSpecial::NegInf => f.sign_mask() | f.exp_mask(),
            FpSpecial::PosZero => 0,
            FpSpecial::NegZero => f.sign_mask(),
        }
    }
}

/// A floating-point expression. Constructors are infallible
/// builders; format agreement is validated at emission /
/// evaluation / discharge, where a mismatch refuses by name
/// (the same discipline as the BV expression layer's sort
/// checks, surfaced as `Err` instead of a panic).
#[derive(Clone, Debug, PartialEq)]
pub enum FpExpr {
    Var(String, FpFormat),
    /// Literal bit pattern in the format.
    Lit(u128, FpFormat),
    Special(FpSpecial, FpFormat),
    Abs(Box<FpExpr>),
    Neg(Box<FpExpr>),
    /// `fp.add` / `fp.sub` / `fp.mul` / `fp.div`.
    Bin(&'static str, RoundingMode, Box<FpExpr>, Box<FpExpr>),
    Fma(RoundingMode, Box<FpExpr>, Box<FpExpr>, Box<FpExpr>),
    Sqrt(RoundingMode, Box<FpExpr>),
    /// IEEE remainder (`fp.rem`): exact, no rounding mode.
    Rem(Box<FpExpr>, Box<FpExpr>),
    RoundToIntegral(RoundingMode, Box<FpExpr>),
    /// `fp.min` / `fp.max`: a NaN operand yields the other
    /// operand; `min(+0,-0) = -0`, `max(+0,-0) = +0`.
    MinMax(&'static str, Box<FpExpr>, Box<FpExpr>),
    /// Format conversion `((_ to_fp eb sb) rm x)`.
    Convert(FpFormat, RoundingMode, Box<FpExpr>),
    /// Reinterpret a BV bit pattern: `((_ to_fp eb sb) bv)`.
    /// The BV width must equal the format width.
    FromBits(FpFormat, Expr),
    /// Signed BV to FP: `((_ to_fp eb sb) rm bv)`.
    FromSignedBv(FpFormat, RoundingMode, Expr),
    /// Unsigned BV to FP: `((_ to_fp_unsigned eb sb) rm bv)`.
    FromUnsignedBv(FpFormat, RoundingMode, Expr),
    Ite(Box<FpPred>, Box<FpExpr>, Box<FpExpr>),
}

impl FpExpr {
    pub fn var(name: impl Into<String>, format: FpFormat) -> FpExpr {
        FpExpr::Var(name.into(), format)
    }
    pub fn lit_bits(bits: u128, format: FpFormat) -> FpExpr {
        FpExpr::Lit(bits & format.width_mask(), format)
    }
    pub fn zero(format: FpFormat, negative: bool) -> FpExpr {
        FpExpr::Special(
            if negative {
                FpSpecial::NegZero
            } else {
                FpSpecial::PosZero
            },
            format,
        )
    }
    pub fn inf(format: FpFormat, negative: bool) -> FpExpr {
        FpExpr::Special(
            if negative {
                FpSpecial::NegInf
            } else {
                FpSpecial::PosInf
            },
            format,
        )
    }
    pub fn nan(format: FpFormat) -> FpExpr {
        FpExpr::Special(FpSpecial::Nan, format)
    }
    /// Canonical quiet NaN as a literal pattern. As an
    /// `FpExpr` it is the single SMT NaN value; the pattern
    /// matters through [`FpPred::has_bits`] and the `bits_*`
    /// layer.
    pub fn canonical_nan(format: FpFormat, negative: bool) -> FpExpr {
        FpExpr::lit_bits(format.canonical_nan_bits(negative), format)
    }
    /// NaN literal with an explicit payload. A signaling
    /// NaN needs a nonzero payload (payload zero with the
    /// quiet bit clear is infinity); a payload that does not
    /// fit below the quiet bit refuses by name.
    pub fn nan_with_payload(
        format: FpFormat,
        negative: bool,
        payload: u128,
        signaling: bool,
    ) -> Result<FpExpr, String> {
        if payload > format.payload_mask() {
            return Err(format!(
                "float NaN payload {payload:#x} does not fit {} payload bits of {} (named refusal)",
                format.payload_bits(),
                format.name()
            ));
        }
        if signaling && payload == 0 {
            return Err(
                "float signaling NaN with zero payload is infinity, not a NaN (named refusal)"
                    .into(),
            );
        }
        let bits = (if negative { format.sign_mask() } else { 0 })
            | format.exp_mask()
            | if signaling { 0 } else { format.quiet_bit() }
            | payload;
        Ok(FpExpr::lit_bits(bits, format))
    }
    pub fn abs(self) -> FpExpr {
        FpExpr::Abs(Box::new(self))
    }
    pub fn neg(self) -> FpExpr {
        FpExpr::Neg(Box::new(self))
    }
    pub fn add(rm: RoundingMode, a: FpExpr, b: FpExpr) -> FpExpr {
        FpExpr::Bin("fp.add", rm, Box::new(a), Box::new(b))
    }
    pub fn sub(rm: RoundingMode, a: FpExpr, b: FpExpr) -> FpExpr {
        FpExpr::Bin("fp.sub", rm, Box::new(a), Box::new(b))
    }
    pub fn mul(rm: RoundingMode, a: FpExpr, b: FpExpr) -> FpExpr {
        FpExpr::Bin("fp.mul", rm, Box::new(a), Box::new(b))
    }
    pub fn div(rm: RoundingMode, a: FpExpr, b: FpExpr) -> FpExpr {
        FpExpr::Bin("fp.div", rm, Box::new(a), Box::new(b))
    }
    pub fn fma(rm: RoundingMode, a: FpExpr, b: FpExpr, c: FpExpr) -> FpExpr {
        FpExpr::Fma(rm, Box::new(a), Box::new(b), Box::new(c))
    }
    pub fn sqrt(rm: RoundingMode, a: FpExpr) -> FpExpr {
        FpExpr::Sqrt(rm, Box::new(a))
    }
    pub fn rem(a: FpExpr, b: FpExpr) -> FpExpr {
        FpExpr::Rem(Box::new(a), Box::new(b))
    }
    pub fn round_to_integral(rm: RoundingMode, a: FpExpr) -> FpExpr {
        FpExpr::RoundToIntegral(rm, Box::new(a))
    }
    pub fn min(a: FpExpr, b: FpExpr) -> FpExpr {
        FpExpr::MinMax("fp.min", Box::new(a), Box::new(b))
    }
    pub fn max(a: FpExpr, b: FpExpr) -> FpExpr {
        FpExpr::MinMax("fp.max", Box::new(a), Box::new(b))
    }
    pub fn convert(to: FpFormat, rm: RoundingMode, a: FpExpr) -> FpExpr {
        FpExpr::Convert(to, rm, Box::new(a))
    }
    pub fn from_bits(format: FpFormat, bv: Expr) -> FpExpr {
        FpExpr::FromBits(format, bv)
    }
    pub fn from_signed_bv(format: FpFormat, rm: RoundingMode, bv: Expr) -> FpExpr {
        FpExpr::FromSignedBv(format, rm, bv)
    }
    pub fn from_unsigned_bv(format: FpFormat, rm: RoundingMode, bv: Expr) -> FpExpr {
        FpExpr::FromUnsignedBv(format, rm, bv)
    }
    pub fn ite(c: FpPred, a: FpExpr, b: FpExpr) -> FpExpr {
        FpExpr::Ite(Box::new(c), Box::new(a), Box::new(b))
    }

    fn same_format(op: &str, a: FpFormat, b: FpFormat) -> Result<FpFormat, String> {
        if a == b {
            Ok(a)
        } else {
            Err(format!(
                "float {op}: format mismatch {} vs {} (convert explicitly; named refusal)",
                a.name(),
                b.name()
            ))
        }
    }

    /// The format of this expression, validating every
    /// operand agreement on the way.
    pub fn format(&self) -> Result<FpFormat, String> {
        match self {
            FpExpr::Var(_, f) | FpExpr::Lit(_, f) | FpExpr::Special(_, f) => Ok(*f),
            FpExpr::Abs(a) | FpExpr::Neg(a) => a.format(),
            FpExpr::Bin(op, _, a, b) => {
                Self::same_format(op, a.format()?, b.format()?)
            }
            FpExpr::Fma(_, a, b, c) => {
                let f = Self::same_format("fp.fma", a.format()?, b.format()?)?;
                Self::same_format("fp.fma", f, c.format()?)
            }
            FpExpr::Sqrt(_, a) => a.format(),
            FpExpr::Rem(a, b) => Self::same_format("fp.rem", a.format()?, b.format()?),
            FpExpr::RoundToIntegral(_, a) => a.format(),
            FpExpr::MinMax(op, a, b) => {
                Self::same_format(op, a.format()?, b.format()?)
            }
            FpExpr::Convert(to, _, a) => {
                a.format()?;
                Ok(*to)
            }
            FpExpr::FromBits(f, bv) => {
                match bv.sort() {
                    Sort::Bv(w) if w == f.width() => Ok(*f),
                    Sort::Bv(w) => Err(format!(
                        "float from_bits: bitvector width {w} != {} width {} (named refusal)",
                        f.name(),
                        f.width()
                    )),
                    s => Err(format!(
                        "float from_bits: operand sort {s:?} is not a bitvector (named refusal)"
                    )),
                }
            }
            FpExpr::FromSignedBv(f, _, bv) | FpExpr::FromUnsignedBv(f, _, bv) => {
                match bv.sort() {
                    Sort::Bv(_) => Ok(*f),
                    s => Err(format!(
                        "float BV-to-FP conversion: operand sort {s:?} is not a bitvector (named refusal)"
                    )),
                }
            }
            FpExpr::Ite(c, a, b) => {
                c.validate()?;
                Self::same_format("ite", a.format()?, b.format()?)
            }
        }
    }

    fn uses_bv(&self) -> bool {
        match self {
            FpExpr::Var(..) | FpExpr::Lit(..) | FpExpr::Special(..) => false,
            FpExpr::Abs(a)
            | FpExpr::Neg(a)
            | FpExpr::Sqrt(_, a)
            | FpExpr::RoundToIntegral(_, a)
            | FpExpr::Convert(_, _, a) => a.uses_bv(),
            FpExpr::Bin(_, _, a, b) | FpExpr::Rem(a, b) | FpExpr::MinMax(_, a, b) => {
                a.uses_bv() || b.uses_bv()
            }
            FpExpr::Fma(_, a, b, c) => a.uses_bv() || b.uses_bv() || c.uses_bv(),
            FpExpr::FromBits(..) | FpExpr::FromSignedBv(..) | FpExpr::FromUnsignedBv(..) => true,
            FpExpr::Ite(c, a, b) => c.uses_bv() || a.uses_bv() || b.uses_bv(),
        }
    }

    fn free_vars(
        &self,
        fp: &mut BTreeMap<String, FpFormat>,
        bv: &mut BTreeMap<String, Sort>,
    ) -> Result<(), String> {
        match self {
            FpExpr::Var(name, f) => match fp.get(name) {
                Some(prev) if prev != f => Err(format!(
                    "float variable `{name}` used at both {} and {} (named refusal)",
                    prev.name(),
                    f.name()
                )),
                _ => {
                    fp.insert(name.clone(), *f);
                    Ok(())
                }
            },
            FpExpr::Lit(..) | FpExpr::Special(..) => Ok(()),
            FpExpr::Abs(a)
            | FpExpr::Neg(a)
            | FpExpr::Sqrt(_, a)
            | FpExpr::RoundToIntegral(_, a)
            | FpExpr::Convert(_, _, a) => a.free_vars(fp, bv),
            FpExpr::Bin(_, _, a, b) | FpExpr::Rem(a, b) | FpExpr::MinMax(_, a, b) => {
                a.free_vars(fp, bv)?;
                b.free_vars(fp, bv)
            }
            FpExpr::Fma(_, a, b, c) => {
                a.free_vars(fp, bv)?;
                b.free_vars(fp, bv)?;
                c.free_vars(fp, bv)
            }
            FpExpr::FromBits(_, e)
            | FpExpr::FromSignedBv(_, _, e)
            | FpExpr::FromUnsignedBv(_, _, e) => {
                e.free_vars(bv);
                Ok(())
            }
            FpExpr::Ite(c, a, b) => {
                c.free_vars(fp, bv)?;
                a.free_vars(fp, bv)?;
                b.free_vars(fp, bv)
            }
        }
    }

    /// SMT-LIB spelling, validating formats.
    pub fn to_smt(&self) -> Result<String, String> {
        self.format()?;
        Ok(self.emit())
    }

    fn emit(&self) -> String {
        match self {
            FpExpr::Var(name, _) => smt_name(name),
            FpExpr::Lit(bits, f) => {
                let sign = (bits >> (f.width() - 1)) & 1;
                let exp = (bits >> f.frac_bits()) & ((1u128 << f.eb) - 1);
                let frac = bits & f.frac_mask();
                format!(
                    "(fp #b{sign:01b} #b{exp:0eb$b} #b{frac:0fb$b})",
                    eb = f.eb as usize,
                    fb = f.frac_bits() as usize
                )
            }
            FpExpr::Special(s, f) => format!("(_ {} {} {})", s.smt(), f.eb, f.sb),
            FpExpr::Abs(a) => format!("(fp.abs {})", a.emit()),
            FpExpr::Neg(a) => format!("(fp.neg {})", a.emit()),
            FpExpr::Bin(op, rm, a, b) => {
                format!("({op} {} {} {})", rm.smt(), a.emit(), b.emit())
            }
            FpExpr::Fma(rm, a, b, c) => format!(
                "(fp.fma {} {} {} {})",
                rm.smt(),
                a.emit(),
                b.emit(),
                c.emit()
            ),
            FpExpr::Sqrt(rm, a) => format!("(fp.sqrt {} {})", rm.smt(), a.emit()),
            FpExpr::Rem(a, b) => format!("(fp.rem {} {})", a.emit(), b.emit()),
            FpExpr::RoundToIntegral(rm, a) => {
                format!("(fp.roundToIntegral {} {})", rm.smt(), a.emit())
            }
            FpExpr::MinMax(op, a, b) => format!("({op} {} {})", a.emit(), b.emit()),
            FpExpr::Convert(to, rm, a) => {
                format!("((_ to_fp {} {}) {} {})", to.eb, to.sb, rm.smt(), a.emit())
            }
            FpExpr::FromBits(f, bv) => {
                format!("((_ to_fp {} {}) {})", f.eb, f.sb, bv.to_smt())
            }
            FpExpr::FromSignedBv(f, rm, bv) => {
                format!("((_ to_fp {} {}) {} {})", f.eb, f.sb, rm.smt(), bv.to_smt())
            }
            FpExpr::FromUnsignedBv(f, rm, bv) => format!(
                "((_ to_fp_unsigned {} {}) {} {})",
                f.eb,
                f.sb,
                rm.smt(),
                bv.to_smt()
            ),
            FpExpr::Ite(c, a, b) => {
                format!("(ite {} {} {})", c.emit(), a.emit(), b.emit())
            }
        }
    }

    /// Concrete evaluation to a bit pattern. Exact for
    /// binary32/binary64 arithmetic under RNE and for
    /// format-generic abs/neg/min/max/classification paths;
    /// anything else refuses by name (see module docs).
    pub fn eval(&self, env: &BTreeMap<String, u128>) -> Result<u128, String> {
        let format = self.format()?;
        match self {
            FpExpr::Var(name, _) => {
                env.get(name)
                    .map(|b| b & format.width_mask())
                    .ok_or_else(|| {
                        format!("float eval: no value for variable `{name}` (named refusal)")
                    })
            }
            FpExpr::Lit(bits, _) => Ok(*bits),
            FpExpr::Special(s, f) => Ok(s.bits(*f)),
            FpExpr::Abs(a) => Ok(a.eval(env)? & !format.sign_mask()),
            FpExpr::Neg(a) => Ok(a.eval(env)? ^ format.sign_mask()),
            FpExpr::MinMax(op, a, b) => {
                let (x, y) = (a.eval(env)?, b.eval(env)?);
                Ok(min_max_bits(format, *op == "fp.min", x, y))
            }
            FpExpr::Ite(c, a, b) => {
                if c.eval(env)? {
                    a.eval(env)
                } else {
                    b.eval(env)
                }
            }
            FpExpr::FromBits(_, bv) => eval_bv(bv, env),
            FpExpr::Bin(op, rm, a, b) => {
                check_eval_fragment(format, *rm, op)?;
                let (x, y) = (a.eval(env)?, b.eval(env)?);
                Ok(arith_bits(format, op, x, y, None))
            }
            FpExpr::Fma(rm, a, b, c) => {
                check_eval_fragment(format, *rm, "fp.fma")?;
                let (x, y, z) = (a.eval(env)?, b.eval(env)?, c.eval(env)?);
                Ok(arith_bits(format, "fp.fma", x, y, Some(z)))
            }
            FpExpr::Sqrt(rm, a) => {
                check_eval_fragment(format, *rm, "fp.sqrt")?;
                let x = a.eval(env)?;
                Ok(arith_bits(format, "fp.sqrt", x, 0, None))
            }
            FpExpr::Rem(a, b) => {
                check_eval_fragment(format, RoundingMode::Rne, "fp.rem")?;
                let (x, y) = (a.eval(env)?, b.eval(env)?);
                Ok(arith_bits(format, "fp.rem", x, y, None))
            }
            FpExpr::RoundToIntegral(rm, a) => {
                // Host round/trunc/floor/ceil are the exact
                // directed forms; RNE is round-half-even.
                if format != FpFormat::F32 && format != FpFormat::F64 {
                    return Err(eval_refusal(format, *rm, "fp.roundToIntegral"));
                }
                if *rm == RoundingMode::Rna {
                    return Err(eval_refusal(format, *rm, "fp.roundToIntegral"));
                }
                let x = a.eval(env)?;
                Ok(round_integral_bits(format, *rm, x))
            }
            FpExpr::Convert(to, rm, a) => {
                // Exact widening/narrowing between binary32
                // and binary64 under RNE via host casts;
                // same-format conversion is the identity in
                // every rounding mode (SMT-LIB: to_fp of the
                // same format returns the operand, NaN aside
                // -- payload is not modeled here either).
                let from = a.format()?;
                let x = a.eval(env)?;
                if from == *to {
                    return Ok(x);
                }
                if *rm != RoundingMode::Rne
                    || !matches!(
                        (from, *to),
                        (FpFormat::F32, FpFormat::F64) | (FpFormat::F64, FpFormat::F32)
                    )
                {
                    return Err(eval_refusal(*to, *rm, "to_fp conversion"));
                }
                Ok(if from == FpFormat::F32 {
                    (f32::from_bits(x as u32) as f64).to_bits() as u128
                } else {
                    (f64::from_bits(x as u64) as f32).to_bits() as u128
                })
            }
            FpExpr::FromSignedBv(f, rm, bv) | FpExpr::FromUnsignedBv(f, rm, bv) => {
                if *rm != RoundingMode::Rne || (*f != FpFormat::F32 && *f != FpFormat::F64) {
                    return Err(eval_refusal(*f, *rm, "BV-to-FP conversion"));
                }
                let signed = matches!(self, FpExpr::FromSignedBv(..));
                let w = match bv.sort() {
                    Sort::Bv(w) => w,
                    _ => unreachable!("format() validated BV operand"),
                };
                if w > 64 {
                    return Err(format!(
                        "float eval: BV-to-FP conversion from {w}-bit operand is outside the evaluator fragment (named refusal)"
                    ));
                }
                let v = eval_bv(bv, env)? as u64;
                let bits = match (*f, signed) {
                    (FpFormat::F32, true) => (sign_extend(v, w) as f32).to_bits() as u128,
                    (FpFormat::F32, false) => (v as f32).to_bits() as u128,
                    (_, true) => (sign_extend(v, w) as f64).to_bits() as u128,
                    (_, false) => (v as f64).to_bits() as u128,
                };
                Ok(bits)
            }
        }
    }
}

fn eval_refusal(format: FpFormat, rm: RoundingMode, op: &str) -> String {
    format!(
        "float eval: {op} at {} under {} is outside the concrete evaluator fragment (binary32/binary64 RNE arithmetic; the solver surface covers it; named refusal)",
        format.name(),
        rm.smt()
    )
}

fn check_eval_fragment(format: FpFormat, rm: RoundingMode, op: &str) -> Result<(), String> {
    if rm != RoundingMode::Rne || (format != FpFormat::F32 && format != FpFormat::F64) {
        Err(eval_refusal(format, rm, op))
    } else {
        Ok(())
    }
}

fn sign_extend(v: u64, w: u32) -> i64 {
    if w >= 64 {
        v as i64
    } else if (v >> (w - 1)) & 1 == 1 {
        (v | (!0u64 << w)) as i64
    } else {
        v as i64
    }
}

/// Evaluate a BV subexpression over the same environment
/// (variables and literals and the common operators; the
/// BV layer's full evaluator lives with the transition
/// system, this covers conversion operands).
fn eval_bv(e: &Expr, env: &BTreeMap<String, u128>) -> Result<u128, String> {
    match e {
        Expr::Bool(v) => Ok(*v as u128),
        Expr::Var(name, Sort::Bool) => env.get(name).map(|v| (*v != 0) as u128).ok_or_else(|| {
            format!("float eval: no value for Bool variable `{name}` (named refusal)")
        }),
        Expr::Not(a) => Ok((eval_bv(a, env)? == 0) as u128),
        Expr::And(v) => {
            for a in v {
                if eval_bv(a, env)? == 0 {
                    return Ok(0);
                }
            }
            Ok(1)
        }
        Expr::Or(v) => {
            for a in v {
                if eval_bv(a, env)? != 0 {
                    return Ok(1);
                }
            }
            Ok(0)
        }
        Expr::Implies(a, b) => Ok((eval_bv(a, env)? == 0 || eval_bv(b, env)? != 0) as u128),
        Expr::Eq(a, b) => Ok((eval_bv(a, env)? == eval_bv(b, env)?) as u128),
        Expr::BvCmp(op, a, b) => {
            let (x, y) = (eval_bv(a, env)?, eval_bv(b, env)?);
            let w = match a.sort() {
                Sort::Bv(w) => w,
                _ => {
                    return Err(
                        "float eval: BV comparison on a non-BV operand (named refusal)".into(),
                    )
                }
            };
            let sign = |v: u128| w > 0 && w < 128 && (v >> (w - 1)) & 1 == 1;
            let lt_signed = sign(x) != sign(y) && sign(x) || sign(x) == sign(y) && x < y;
            Ok(match *op {
                "bvult" => x < y,
                "bvule" => x <= y,
                "bvugt" => x > y,
                "bvuge" => x >= y,
                "bvslt" => lt_signed,
                "bvsle" => lt_signed || x == y,
                "bvsgt" => !lt_signed && x != y,
                "bvsge" => !lt_signed,
                other => {
                    return Err(format!(
                        "float eval: BV comparison `{other}` outside the evaluator fragment (named refusal)"
                    ))
                }
            } as u128)
        }
        Expr::Bv(v, w) => Ok(if *w >= 128 {
            *v
        } else {
            v & ((1u128 << w) - 1)
        }),
        Expr::Var(name, Sort::Bv(w)) => env
            .get(name)
            .map(|v| {
                if *w >= 128 {
                    *v
                } else {
                    v & ((1u128 << w) - 1)
                }
            })
            .ok_or_else(|| {
                format!("float eval: no value for BV variable `{name}` (named refusal)")
            }),
        Expr::BvBin(op, a, b) => {
            let w = match e.sort() {
                Sort::Bv(w) => w,
                _ => unreachable!(),
            };
            let mask = if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            let (x, y) = (eval_bv(a, env)?, eval_bv(b, env)?);
            let r = match *op {
                "bvadd" => x.wrapping_add(y),
                "bvsub" => x.wrapping_sub(y),
                "bvmul" => x.wrapping_mul(y),
                "bvand" => x & y,
                "bvor" => x | y,
                "bvxor" => x ^ y,
                "bvshl" => {
                    if y >= 128 {
                        0
                    } else {
                        x << y
                    }
                }
                "bvlshr" => {
                    if y >= 128 {
                        0
                    } else {
                        x >> y
                    }
                }
                other => {
                    return Err(format!(
                        "float eval: BV operator `{other}` in a conversion operand is outside the evaluator fragment (named refusal)"
                    ))
                }
            };
            Ok(r & mask)
        }
        Expr::BvNot(a) => {
            let w = match e.sort() {
                Sort::Bv(w) => w,
                _ => unreachable!(),
            };
            let mask = if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            Ok(!eval_bv(a, env)? & mask)
        }
        Expr::BvNeg(a) => {
            let w = match e.sort() {
                Sort::Bv(w) => w,
                _ => unreachable!(),
            };
            let mask = if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            Ok(eval_bv(a, env)?.wrapping_neg() & mask)
        }
        Expr::Concat(a, b) => {
            let bw = match b.sort() {
                Sort::Bv(w) => w,
                _ => unreachable!(),
            };
            Ok((eval_bv(a, env)? << bw) | eval_bv(b, env)?)
        }
        Expr::Extract(a, hi, lo) => {
            let v = eval_bv(a, env)?;
            Ok((v >> lo) & ((1u128 << (hi - lo + 1)) - 1))
        }
        Expr::ZExt(a, _) => eval_bv(a, env),
        Expr::SExt(a, w) => {
            let aw = match a.sort() {
                Sort::Bv(w) => w,
                _ => unreachable!(),
            };
            let v = eval_bv(a, env)?;
            let mask = if *w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            let ext = if aw < 128 && (v >> (aw - 1)) & 1 == 1 {
                v | (!0u128 << aw)
            } else {
                v
            };
            Ok(ext & mask)
        }
        Expr::Ite(c, a, b) => {
            let cv = eval_bv(c, env)? != 0;
            if cv {
                eval_bv(a, env)
            } else {
                eval_bv(b, env)
            }
        }
        _ => Err(
            "float eval: BV conversion operand outside the evaluator fragment (named refusal)"
                .into(),
        ),
    }
}

/// `fp.min`/`fp.max` over bit patterns, any format: NaN
/// yields the other operand (both NaN yields NaN), signed
/// zeros order `-0 < +0` for min/max purposes.
fn min_max_bits(format: FpFormat, is_min: bool, x: u128, y: u128) -> u128 {
    let cx = classify_bits(format, x);
    let cy = classify_bits(format, y);
    if cx == FpClass::Nan && cy == FpClass::Nan {
        return FpSpecial::Nan.bits(format);
    }
    if cx == FpClass::Nan {
        return y;
    }
    if cy == FpClass::Nan {
        return x;
    }
    // Total order key: flip sign bit for positives, invert
    // all bits for negatives (the standard radix sort key);
    // -0 sorts just below +0 under it.
    let key = |b: u128| {
        if b & format.sign_mask() != 0 {
            !b & format.width_mask()
        } else {
            b | format.sign_mask()
        }
    };
    if (key(x) <= key(y)) == is_min {
        x
    } else {
        y
    }
}

fn arith_bits(format: FpFormat, op: &str, x: u128, y: u128, z: Option<u128>) -> u128 {
    // Canonicalize NaN results: host operations may produce
    // payloads; SMT-LIB NaN is one value, and the evaluator
    // speaks SMT-LIB semantics.
    let canon32 = |v: f32| {
        if v.is_nan() {
            FpSpecial::Nan.bits(FpFormat::F32) as u32
        } else {
            v.to_bits()
        }
    };
    let canon64 = |v: f64| {
        if v.is_nan() {
            FpSpecial::Nan.bits(FpFormat::F64) as u64
        } else {
            v.to_bits()
        }
    };
    if format == FpFormat::F32 {
        let (a, b) = (f32::from_bits(x as u32), f32::from_bits(y as u32));
        let r = match op {
            "fp.add" => a + b,
            "fp.sub" => a - b,
            "fp.mul" => a * b,
            "fp.div" => a / b,
            "fp.fma" => a.mul_add(b, f32::from_bits(z.unwrap() as u32)),
            "fp.sqrt" => a.sqrt(),
            // IEEE remainder: exact, ties to even quotient.
            "fp.rem" => ieee_rem_f32(a, b),
            _ => unreachable!("arith op {op}"),
        };
        canon32(r) as u128
    } else {
        let (a, b) = (f64::from_bits(x as u64), f64::from_bits(y as u64));
        let r = match op {
            "fp.add" => a + b,
            "fp.sub" => a - b,
            "fp.mul" => a * b,
            "fp.div" => a / b,
            "fp.fma" => a.mul_add(b, f64::from_bits(z.unwrap() as u64)),
            "fp.sqrt" => a.sqrt(),
            "fp.rem" => ieee_rem_f64(a, b),
            _ => unreachable!("arith op {op}"),
        };
        canon64(r) as u128
    }
}

/// IEEE 754 remainder via the exact identity
/// `a - round_ties_even(a/b) * b`, computed with the host
/// remainder for the truncating part plus the tie/overshoot
/// adjustment. Exactness: `a % b` is exact in IEEE, and the
/// adjustment subtracts/adds `b` once, also exact when the
/// result magnitude is at most `|b|/2`.
fn ieee_rem_f64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() || a.is_infinite() || b == 0.0 {
        return f64::NAN;
    }
    if b.is_infinite() || a == 0.0 {
        return a;
    }
    let r = a % b; // truncating remainder, sign of a, exact
    let twice = r.abs() * 2.0;
    if twice > b.abs() || (twice == b.abs() && ((a / b).trunc() as i64) % 2 != 0) {
        // Round the quotient away from truncation: move the
        // remainder by one b toward the opposite sign. The
        // tie case needs the even quotient: trunc(a/b) odd
        // means rounding to nearest-even moves one step.
        // (a/b) may overflow the i64 cast for huge ratios;
        // there twice == |b| cannot hold with r != 0 unless
        // the ratio is exactly representable, and the parity
        // read is then exact for ratios below 2^53; above
        // that every representable quotient is even.
        if r > 0.0 {
            r - b.abs()
        } else if r < 0.0 {
            r + b.abs()
        } else {
            r
        }
    } else {
        r
    }
}

fn ieee_rem_f32(a: f32, b: f32) -> f32 {
    // Widening is exact and the remainder of widened values
    // is the widened remainder (both operands and the exact
    // remainder are representable in binary64, and binary32
    // remainder magnitude never exceeds the operands).
    ieee_rem_f64(a as f64, b as f64) as f32
}

fn round_integral_bits(format: FpFormat, rm: RoundingMode, x: u128) -> u128 {
    if format == FpFormat::F32 {
        let a = f32::from_bits(x as u32);
        let r = match rm {
            RoundingMode::Rne => a.round_ties_even(),
            RoundingMode::Rtp => a.ceil(),
            RoundingMode::Rtn => a.floor(),
            RoundingMode::Rtz => a.trunc(),
            RoundingMode::Rna => unreachable!("refused in eval"),
        };
        if r.is_nan() {
            FpSpecial::Nan.bits(format)
        } else {
            r.to_bits() as u128
        }
    } else {
        let a = f64::from_bits(x as u64);
        let r = match rm {
            RoundingMode::Rne => a.round_ties_even(),
            RoundingMode::Rtp => a.ceil(),
            RoundingMode::Rtn => a.floor(),
            RoundingMode::Rtz => a.trunc(),
            RoundingMode::Rna => unreachable!("refused in eval"),
        };
        if r.is_nan() {
            FpSpecial::Nan.bits(format)
        } else {
            r.to_bits() as u128
        }
    }
}

/// A floating-point predicate (Bool-sorted).
#[derive(Clone, Debug, PartialEq)]
pub enum FpPred {
    Bool(bool),
    /// IEEE equality `fp.eq`: NaN unequal to everything,
    /// `+0 == -0`.
    Eq(FpExpr, FpExpr),
    /// SMT equality `=`: NaN equal to NaN, `+0 != -0`.
    SmtEq(FpExpr, FpExpr),
    /// `fp.lt` / `fp.leq` / `fp.gt` / `fp.geq` (false when
    /// either operand is NaN).
    Cmp(&'static str, FpExpr, FpExpr),
    /// `fp.isNaN` / `fp.isInfinite` / `fp.isZero` /
    /// `fp.isNormal` / `fp.isSubnormal` / `fp.isNegative` /
    /// `fp.isPositive`.
    Classify(&'static str, FpExpr),
    /// BV conversion equality:
    /// `(= ((_ fp.to_sbv w) rm a) bv)` or the unsigned form.
    /// SMT-LIB conversion of NaN/infinity/out-of-range is
    /// unspecified; a proof using this predicate must
    /// constrain the operand range in its assumptions --
    /// stated here because the solver will happily pick the
    /// unspecified value otherwise.
    ToBvEq {
        signed: bool,
        width: u32,
        rm: RoundingMode,
        a: FpExpr,
        bv: Expr,
    },
    /// Bit-pattern observation: `bv` is *a* pattern of the
    /// value `a`, spelled `(= ((_ to_fp eb sb) bv) a)`.
    /// Exact and unique for non-NaN; set-valued for NaN,
    /// where every NaN pattern (any sign/payload/kind)
    /// satisfies it -- SMT-LIB has one NaN value and no
    /// FP-to-bits operator, so this is the strongest
    /// observation the theory supports. A deterministic
    /// payload contract is this predicate plus a `bits_*`
    /// equality on `bv`, assumed for a unit's result
    /// pattern and named in the report.
    HasBits {
        a: FpExpr,
        bv: Expr,
    },
    /// Embedded BV/Bool predicate over carried patterns
    /// (the `bits_*` layer), so field/payload contracts
    /// compose with FP predicates in one query.
    Bv(Expr),
    And(Vec<FpPred>),
    Or(Vec<FpPred>),
    Not(Box<FpPred>),
    Implies(Box<FpPred>, Box<FpPred>),
}

impl FpPred {
    pub fn eq(a: FpExpr, b: FpExpr) -> FpPred {
        FpPred::Eq(a, b)
    }
    pub fn smt_eq(a: FpExpr, b: FpExpr) -> FpPred {
        FpPred::SmtEq(a, b)
    }
    pub fn lt(a: FpExpr, b: FpExpr) -> FpPred {
        FpPred::Cmp("fp.lt", a, b)
    }
    pub fn le(a: FpExpr, b: FpExpr) -> FpPred {
        FpPred::Cmp("fp.leq", a, b)
    }
    pub fn gt(a: FpExpr, b: FpExpr) -> FpPred {
        FpPred::Cmp("fp.gt", a, b)
    }
    pub fn ge(a: FpExpr, b: FpExpr) -> FpPred {
        FpPred::Cmp("fp.geq", a, b)
    }
    pub fn is_nan(a: FpExpr) -> FpPred {
        FpPred::Classify("fp.isNaN", a)
    }
    pub fn is_infinite(a: FpExpr) -> FpPred {
        FpPred::Classify("fp.isInfinite", a)
    }
    pub fn is_zero(a: FpExpr) -> FpPred {
        FpPred::Classify("fp.isZero", a)
    }
    pub fn is_normal(a: FpExpr) -> FpPred {
        FpPred::Classify("fp.isNormal", a)
    }
    pub fn is_subnormal(a: FpExpr) -> FpPred {
        FpPred::Classify("fp.isSubnormal", a)
    }
    pub fn is_negative(a: FpExpr) -> FpPred {
        FpPred::Classify("fp.isNegative", a)
    }
    pub fn is_positive(a: FpExpr) -> FpPred {
        FpPred::Classify("fp.isPositive", a)
    }
    pub fn to_sbv_eq(width: u32, rm: RoundingMode, a: FpExpr, bv: Expr) -> FpPred {
        FpPred::ToBvEq {
            signed: true,
            width,
            rm,
            a,
            bv,
        }
    }
    pub fn to_ubv_eq(width: u32, rm: RoundingMode, a: FpExpr, bv: Expr) -> FpPred {
        FpPred::ToBvEq {
            signed: false,
            width,
            rm,
            a,
            bv,
        }
    }
    pub fn has_bits(a: FpExpr, bv: Expr) -> FpPred {
        FpPred::HasBits { a, bv }
    }
    pub fn bv(e: Expr) -> FpPred {
        FpPred::Bv(e)
    }
    pub fn and(v: Vec<FpPred>) -> FpPred {
        FpPred::And(v)
    }
    pub fn or(v: Vec<FpPred>) -> FpPred {
        FpPred::Or(v)
    }
    pub fn not(self) -> FpPred {
        FpPred::Not(Box::new(self))
    }
    pub fn implies(a: FpPred, b: FpPred) -> FpPred {
        FpPred::Implies(Box::new(a), Box::new(b))
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            FpPred::Bool(_) => Ok(()),
            FpPred::Eq(a, b) | FpPred::SmtEq(a, b) => {
                FpExpr::same_format("fp.eq", a.format()?, b.format()?)?;
                Ok(())
            }
            FpPred::Cmp(op, a, b) => {
                FpExpr::same_format(op, a.format()?, b.format()?)?;
                Ok(())
            }
            FpPred::Classify(_, a) => {
                a.format()?;
                Ok(())
            }
            FpPred::ToBvEq { width, a, bv, .. } => {
                a.format()?;
                if *width == 0 || *width > 128 {
                    return Err(format!(
                        "float fp.to_bv conversion width {width} outside 1..=128 (named refusal)"
                    ));
                }
                match bv.sort() {
                    Sort::Bv(w) if w == *width => Ok(()),
                    Sort::Bv(w) => Err(format!(
                        "float fp.to_bv equality: bitvector width {w} != conversion width {width} (named refusal)"
                    )),
                    s => Err(format!(
                        "float fp.to_bv equality: operand sort {s:?} is not a bitvector (named refusal)"
                    )),
                }
            }
            FpPred::HasBits { a, bv } => {
                let f = a.format()?;
                check_pattern(f, bv, "has_bits pattern")
            }
            FpPred::Bv(e) => match e.sort() {
                Sort::Bool => Ok(()),
                s => Err(format!(
                    "float embedded BV predicate: sort {s:?} is not Bool (named refusal)"
                )),
            },
            FpPred::And(v) | FpPred::Or(v) => {
                for p in v {
                    p.validate()?;
                }
                Ok(())
            }
            FpPred::Not(p) => p.validate(),
            FpPred::Implies(a, b) => {
                a.validate()?;
                b.validate()
            }
        }
    }

    fn uses_bv(&self) -> bool {
        match self {
            FpPred::Bool(_) => false,
            FpPred::Eq(a, b) | FpPred::SmtEq(a, b) | FpPred::Cmp(_, a, b) => {
                a.uses_bv() || b.uses_bv()
            }
            FpPred::Classify(_, a) => a.uses_bv(),
            FpPred::ToBvEq { .. } | FpPred::HasBits { .. } | FpPred::Bv(_) => true,
            FpPred::And(v) | FpPred::Or(v) => v.iter().any(|p| p.uses_bv()),
            FpPred::Not(p) => p.uses_bv(),
            FpPred::Implies(a, b) => a.uses_bv() || b.uses_bv(),
        }
    }

    fn free_vars(
        &self,
        fp: &mut BTreeMap<String, FpFormat>,
        bv: &mut BTreeMap<String, Sort>,
    ) -> Result<(), String> {
        match self {
            FpPred::Bool(_) => Ok(()),
            FpPred::Eq(a, b) | FpPred::SmtEq(a, b) | FpPred::Cmp(_, a, b) => {
                a.free_vars(fp, bv)?;
                b.free_vars(fp, bv)
            }
            FpPred::Classify(_, a) => a.free_vars(fp, bv),
            FpPred::ToBvEq { a, bv: e, .. } => {
                a.free_vars(fp, bv)?;
                e.free_vars(bv);
                Ok(())
            }
            FpPred::HasBits { a, bv: e } => {
                a.free_vars(fp, bv)?;
                e.free_vars(bv);
                Ok(())
            }
            FpPred::Bv(e) => {
                e.free_vars(bv);
                Ok(())
            }
            FpPred::And(v) | FpPred::Or(v) => {
                for p in v {
                    p.free_vars(fp, bv)?;
                }
                Ok(())
            }
            FpPred::Not(p) => p.free_vars(fp, bv),
            FpPred::Implies(a, b) => {
                a.free_vars(fp, bv)?;
                b.free_vars(fp, bv)
            }
        }
    }

    /// SMT-LIB spelling, validating formats.
    pub fn to_smt(&self) -> Result<String, String> {
        self.validate()?;
        Ok(self.emit())
    }

    fn emit(&self) -> String {
        match self {
            FpPred::Bool(b) => b.to_string(),
            FpPred::Eq(a, b) => format!("(fp.eq {} {})", a.emit(), b.emit()),
            FpPred::SmtEq(a, b) => format!("(= {} {})", a.emit(), b.emit()),
            FpPred::Cmp(op, a, b) => format!("({op} {} {})", a.emit(), b.emit()),
            FpPred::Classify(op, a) => format!("({op} {})", a.emit()),
            FpPred::ToBvEq {
                signed,
                width,
                rm,
                a,
                bv,
            } => format!(
                "(= ((_ {} {width}) {} {}) {})",
                if *signed { "fp.to_sbv" } else { "fp.to_ubv" },
                rm.smt(),
                a.emit(),
                bv.to_smt()
            ),
            FpPred::HasBits { a, bv } => {
                let f = a.format().expect("validated before emit");
                format!(
                    "(= ((_ to_fp {} {}) {}) {})",
                    f.eb,
                    f.sb,
                    bv.to_smt(),
                    a.emit()
                )
            }
            FpPred::Bv(e) => e.to_smt(),
            FpPred::And(v) => {
                if v.is_empty() {
                    "true".into()
                } else {
                    format!(
                        "(and {})",
                        v.iter().map(|p| p.emit()).collect::<Vec<_>>().join(" ")
                    )
                }
            }
            FpPred::Or(v) => {
                if v.is_empty() {
                    "false".into()
                } else {
                    format!(
                        "(or {})",
                        v.iter().map(|p| p.emit()).collect::<Vec<_>>().join(" ")
                    )
                }
            }
            FpPred::Not(p) => format!("(not {})", p.emit()),
            FpPred::Implies(a, b) => format!("(=> {} {})", a.emit(), b.emit()),
        }
    }

    /// Concrete evaluation; same fragment discipline as
    /// [`FpExpr::eval`], except comparison/classification
    /// are exact at every format over bit patterns.
    pub fn eval(&self, env: &BTreeMap<String, u128>) -> Result<bool, String> {
        self.validate()?;
        match self {
            FpPred::Bool(b) => Ok(*b),
            FpPred::Eq(a, b) => {
                let f = a.format()?;
                let (x, y) = (a.eval(env)?, b.eval(env)?);
                Ok(ieee_eq_bits(f, x, y))
            }
            FpPred::SmtEq(a, b) => {
                let f = a.format()?;
                let (x, y) = (a.eval(env)?, b.eval(env)?);
                // SMT equality: NaN is one value, signed
                // zeros distinct.
                let norm = |v: u128| {
                    if classify_bits(f, v) == FpClass::Nan {
                        FpSpecial::Nan.bits(f)
                    } else {
                        v
                    }
                };
                Ok(norm(x) == norm(y))
            }
            FpPred::Cmp(op, a, b) => {
                let f = a.format()?;
                let (x, y) = (a.eval(env)?, b.eval(env)?);
                if classify_bits(f, x) == FpClass::Nan || classify_bits(f, y) == FpClass::Nan {
                    return Ok(false);
                }
                // Signed zeros compare equal; otherwise the
                // radix key is the numeric order.
                let key = |v: u128| {
                    if classify_bits(f, v) == FpClass::Zero {
                        f.sign_mask()
                    } else if v & f.sign_mask() != 0 {
                        !v & f.width_mask()
                    } else {
                        v | f.sign_mask()
                    }
                };
                let (kx, ky) = (key(x), key(y));
                Ok(match *op {
                    "fp.lt" => kx < ky,
                    "fp.leq" => kx <= ky,
                    "fp.gt" => kx > ky,
                    "fp.geq" => kx >= ky,
                    _ => unreachable!("cmp {op}"),
                })
            }
            FpPred::Classify(op, a) => {
                let f = a.format()?;
                let x = a.eval(env)?;
                let class = classify_bits(f, x);
                let negative = x & f.sign_mask() != 0;
                Ok(match *op {
                    "fp.isNaN" => class == FpClass::Nan,
                    "fp.isInfinite" => class == FpClass::Infinite,
                    "fp.isZero" => class == FpClass::Zero,
                    "fp.isNormal" => class == FpClass::Normal,
                    "fp.isSubnormal" => class == FpClass::Subnormal,
                    // SMT-LIB: isNegative holds for -0, -inf,
                    // and negative finite; NaN is neither.
                    "fp.isNegative" => negative && class != FpClass::Nan,
                    "fp.isPositive" => !negative && class != FpClass::Nan,
                    _ => unreachable!("classify {op}"),
                })
            }
            FpPred::ToBvEq {
                signed,
                width,
                rm,
                a,
                bv,
            } => {
                let f = a.format()?;
                if f != FpFormat::F32 && f != FpFormat::F64 {
                    return Err(eval_refusal(f, *rm, "fp.to_bv conversion"));
                }
                let x = a.eval(env)?;
                let want = eval_bv(bv, env)?;
                let got = to_bv_bits(f, *signed, *width, *rm, x).ok_or_else(|| {
                    "float eval: fp.to_bv conversion of NaN/infinity/out-of-range is unspecified in SMT-LIB (named refusal; constrain the operand)"
                        .to_string()
                })?;
                Ok(got == want)
            }
            FpPred::HasBits { a, bv } => {
                let f = a.format()?;
                let (x, pat) = (a.eval(env)?, eval_bv(bv, env)?);
                // A pattern of the value: identical, or both
                // NaN (any sign/payload/kind).
                Ok(x == pat
                    || (classify_bits(f, x) == FpClass::Nan
                        && classify_bits(f, pat) == FpClass::Nan))
            }
            FpPred::Bv(e) => Ok(eval_bv(e, env)? != 0),
            FpPred::And(v) => {
                for p in v {
                    if !p.eval(env)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            FpPred::Or(v) => {
                for p in v {
                    if p.eval(env)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            FpPred::Not(p) => Ok(!p.eval(env)?),
            FpPred::Implies(a, b) => Ok(!a.eval(env)? || b.eval(env)?),
        }
    }
}

fn ieee_eq_bits(f: FpFormat, x: u128, y: u128) -> bool {
    if classify_bits(f, x) == FpClass::Nan || classify_bits(f, y) == FpClass::Nan {
        return false;
    }
    if classify_bits(f, x) == FpClass::Zero && classify_bits(f, y) == FpClass::Zero {
        return true;
    }
    x == y
}

/// `fp.to_sbv`/`fp.to_ubv` concretely: round per `rm`, then
/// range-check. `None` is the SMT-LIB-unspecified region.
fn to_bv_bits(f: FpFormat, signed: bool, width: u32, rm: RoundingMode, x: u128) -> Option<u128> {
    let v = if f == FpFormat::F32 {
        f32::from_bits(x as u32) as f64
    } else {
        f64::from_bits(x as u64)
    };
    if !v.is_finite() {
        return None;
    }
    let r = match rm {
        RoundingMode::Rne => v.round_ties_even(),
        RoundingMode::Rna => v.round(),
        RoundingMode::Rtp => v.ceil(),
        RoundingMode::Rtn => v.floor(),
        RoundingMode::Rtz => v.trunc(),
    };
    // Range check in f64 is exact for widths up to 53; wider
    // targets take every finite binary64 integral value
    // whose magnitude fits, checked against 2^width bounds
    // representable exactly as powers of two.
    let (lo, hi_exclusive) = if signed {
        (-(2f64.powi(width as i32 - 1)), 2f64.powi(width as i32 - 1))
    } else {
        (0.0, 2f64.powi(width as i32))
    };
    if r < lo || r >= hi_exclusive {
        return None;
    }
    let mask = if width >= 128 {
        u128::MAX
    } else {
        (1u128 << width) - 1
    };
    // r is integral and in range; convert through i128/u128
    // when it fits, else it is a large power-of-two multiple
    // still exactly representable in u128 for width <= 128.
    let bits = if r >= 0.0 {
        r as u128
    } else {
        (r as i128) as u128
    };
    Some(bits & mask)
}

/// Verdict of an FP discharge.
#[derive(Clone, Debug, PartialEq)]
pub enum FpVerdict {
    /// Goal holds under the assumptions (negation UNSAT,
    /// pair-required).
    Proven,
    /// Satisfiable: for `prove_fp` a counterexample to the
    /// goal, for `check_fp_sat` a witness. Assignments are
    /// bit patterns (FP variables at their format width, BV
    /// variables at theirs).
    Sat(BTreeMap<String, u128>),
    /// No counted verdict: Unknown legs, absent engines, or
    /// a single definite leg under pair-required.
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct FpReport {
    pub verdict: FpVerdict,
    /// SMT-LIB logic the query was discharged under.
    pub logic: &'static str,
    /// Assumption predicates as written (named in the
    /// verdict; a proof is modulo exactly these).
    pub assumptions: Vec<String>,
    pub legs: Vec<SolverResult>,
    pub solver: String,
    /// Concrete replay of a SAT model against the asserted
    /// predicates, when every predicate is in the evaluator
    /// fragment: `Some(true)` the model checks out,
    /// `Some(false)` it does not (a solver/model defect,
    /// surfaced), `None` not replayable or not SAT.
    pub replay: Option<bool>,
}

impl FpReport {
    pub fn proven(&self) -> bool {
        matches!(self.verdict, FpVerdict::Proven)
    }
    pub fn summary(&self) -> String {
        let legs: Vec<String> = self
            .legs
            .iter()
            .map(|l| {
                format!(
                    "{}={}{}",
                    l.solver,
                    match &l.verdict {
                        crate::smt::Verdict::Sat(_) => "sat",
                        crate::smt::Verdict::Unsat => "unsat",
                        crate::smt::Verdict::Unknown(_) => "unknown",
                    },
                    if l.cached { "(cached)" } else { "" }
                )
            })
            .collect();
        format!(
            "float {} [{}] legs [{}] assumptions [{}] ({})",
            match &self.verdict {
                FpVerdict::Proven => "PROVEN".to_string(),
                FpVerdict::Sat(m) => format!("SAT ({} assignments)", m.len()),
                FpVerdict::Unknown(why) => format!("UNKNOWN ({why})"),
            },
            self.logic,
            legs.join(", "),
            self.assumptions.join("; "),
            self.solver
        )
    }
}

fn build_query(
    assumptions: &[FpPred],
    asserts: &[FpPred],
) -> Result<(String, QueryNeeds, &'static str), String> {
    let mut fp_vars: BTreeMap<String, FpFormat> = BTreeMap::new();
    let mut bv_vars: BTreeMap<String, Sort> = BTreeMap::new();
    let mut uses_bv = false;
    for p in assumptions.iter().chain(asserts.iter()) {
        p.validate()?;
        p.free_vars(&mut fp_vars, &mut bv_vars)?;
        uses_bv |= p.uses_bv();
    }
    // A name cannot be both an FP variable and a BV/Bool
    // variable in one query.
    for name in fp_vars.keys() {
        if bv_vars.contains_key(name) {
            return Err(format!(
                "float variable `{name}` also used as a bitvector/Bool variable in the same query (named refusal)"
            ));
        }
    }
    let logic = if uses_bv { "QF_BVFP" } else { "QF_FP" };
    let mut text = format!("(set-logic {logic})\n");
    for (name, f) in &fp_vars {
        text.push_str(&format!(
            "(declare-const {} {})\n",
            smt_name(name),
            f.smt_sort()
        ));
    }
    for (name, sort) in &bv_vars {
        text.push_str(&format!(
            "(declare-const {} {})\n",
            smt_name(name),
            sort.smt()
        ));
    }
    for p in assumptions.iter().chain(asserts.iter()) {
        text.push_str(&format!("(assert {})\n", p.emit()));
    }
    text.push_str("(check-sat)\n(get-model)\n");
    Ok((
        text,
        QueryNeeds {
            lia: false,
            bv: uses_bv,
            quantified: false,
            mutual_rec: false,
            datatypes: false,
            fp: true,
            arrays: false,
        },
        logic,
    ))
}

fn discharge(
    cfg: &SolverConfig,
    assumptions: &[FpPred],
    asserts: &[FpPred],
    prove: bool,
) -> Result<FpReport, String> {
    let (text, needs, logic) = build_query(assumptions, asserts)?;
    let legs = cfg.check_smtlib(&text, needs)?;
    let assumption_names: Vec<String> = assumptions
        .iter()
        .map(|p| p.to_smt().unwrap_or_else(|_| "<invalid>".into()))
        .collect();
    let verdict = match SolverConfig::agreed_verdict(&legs) {
        Some(false) if prove => FpVerdict::Proven,
        Some(true) => {
            // Counterexample/witness model from a SAT leg.
            let model = legs
                .iter()
                .find_map(|l| l.model().cloned())
                .unwrap_or_default();
            FpVerdict::Sat(model)
        }
        Some(false) => FpVerdict::Unknown(
            "assertions are unsatisfiable under the assumptions (pair-required UNSAT)".into(),
        ),
        None => FpVerdict::Unknown(
            "no pair-required definite verdict (Unknown/absent/single leg)".into(),
        ),
    };
    // Replay a SAT model concretely when the fragment
    // allows: every assumption and assertion must hold.
    let replay = match &verdict {
        FpVerdict::Sat(model) => {
            let mut ok = true;
            let mut replayable = true;
            for p in assumptions.iter().chain(asserts.iter()) {
                match p.eval(model) {
                    Ok(true) => {}
                    Ok(false) => {
                        ok = false;
                        break;
                    }
                    Err(_) => {
                        replayable = false;
                        break;
                    }
                }
            }
            if replayable {
                Some(ok)
            } else {
                None
            }
        }
        _ => None,
    };
    Ok(FpReport {
        verdict,
        logic,
        assumptions: assumption_names,
        legs,
        solver: cfg.describe(),
        replay,
    })
}

/// Prove `goal` under `assumptions`, pair-required, default
/// solver configuration (environment-selected engines).
pub fn prove_fp(assumptions: &[FpPred], goal: &FpPred) -> Result<FpReport, String> {
    let cfg = SolverConfig::from_env()?;
    prove_fp_with(&cfg, assumptions, goal)
}

/// Prove `goal` under `assumptions` with an explicit solver
/// configuration. The negation is discharged; `Proven`
/// requires pair-required UNSAT. A SAT verdict is a
/// counterexample (bit-pattern assignments, replay-checked
/// when the evaluator fragment covers the predicates).
pub fn prove_fp_with(
    cfg: &SolverConfig,
    assumptions: &[FpPred],
    goal: &FpPred,
) -> Result<FpReport, String> {
    discharge(cfg, assumptions, &[goal.clone().not()], true)
}

/// Check satisfiability of `asserts` under `assumptions`,
/// pair-required. UNSAT is reported as `Unknown` with the
/// reason named (it is a definite verdict, not a proof of
/// a goal); SAT carries the witness model.
pub fn check_fp_sat(assumptions: &[FpPred], asserts: &[FpPred]) -> Result<FpReport, String> {
    let cfg = SolverConfig::from_env()?;
    check_fp_sat_with(&cfg, assumptions, asserts)
}

pub fn check_fp_sat_with(
    cfg: &SolverConfig,
    assumptions: &[FpPred],
    asserts: &[FpPred],
) -> Result<FpReport, String> {
    discharge(cfg, assumptions, asserts, false)
}
