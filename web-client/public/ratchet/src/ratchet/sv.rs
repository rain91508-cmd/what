//! SystemVerilog-generation P0: synthesizable-subset metadata, packed
//! type layout, and the div/mod cost report (`docs/SV_EXPLORATION.md`,
//! decisions D1–D10 ruled 2026-12-22; spec §11 item 1).
//!
//! P0 is the subset checker + layout, no emitter (P1). This module is
//! the layout/cost API the P1 syn-AST emitter (`ratchet-sv` crate,
//! D10) consumes:
//!
//! - [`SynthClass`] is recorded per component at registration from
//!   `#[cl_component(synth)]` / `#[cl_component(blackbox)]` (D1/D8);
//!   elaboration checks closure over handle-held children.
//! - [`TypeLayout`] is the packed layout of a data type: total width
//!   plus structure. Structs pack MSB-first in declaration order, no
//!   padding; payload enums are `{tag, payload}` with the payload
//!   right-aligned (zero-extended) at the maximum variant width;
//!   `Option<T>` is `{valid, value}`. [`SvLayout`] computes it for
//!   concrete types; `#[derive(ClTrace)]` also derives `SvLayout` for
//!   payload structs/enums. Generic payloads whose layout is not
//!   known in the generic context report `None` here — the driver
//!   layout pass (`compiler/ratchet-driver`) computes the same facts
//!   from resolved types and emits them in the same text form
//!   ([`TypeLayout::describe`]).
//! - [`CostReport`] lists every div/mod site in synth actions (D4:
//!   allowed, report mandatory). The macro layer collects sites at
//!   registration; the driver census adds operand widths and divisor
//!   constness from MIR. `Sim::sv_report` renders layout + cost +
//!   notes for every synth/blackbox component in the design.

use crate::summary::FieldClass;
use crate::{Bits, Next, Pending, PendingBatch, Poison};
use std::fmt;
use std::marker::PhantomData;

/// Synthesis class of a component (D1/D8), from
/// `#[cl_component(synth)]` / `#[cl_component(blackbox)]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SynthClass {
    /// Ordinary CL; no subset restrictions (testbench-shaped
    /// components live here).
    #[default]
    None,
    /// In the synthesizable subset; subset checks apply and every
    /// handle-held child must be `Synth` or `Blackbox` (closure).
    Synth,
    /// Declared blackbox (D8): port groups will be generated, the
    /// body supplied as external SV. P0 is declaration only — the CL
    /// body remains the simulation model; port/storage subset and
    /// layout checks apply, action-body subset rules do not.
    Blackbox,
}

impl SynthClass {
    pub fn name(&self) -> &'static str {
        match self {
            SynthClass::None => "none",
            SynthClass::Synth => "synth",
            SynthClass::Blackbox => "blackbox",
        }
    }
    pub fn is_marked(&self) -> bool {
        !matches!(self, SynthClass::None)
    }
}

/// Packed layout of one struct field: `offset` counts bits from the
/// most-significant end (first declared field at offset 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructFieldLayout {
    pub name: String,
    pub offset: u32,
    pub layout: TypeLayout,
}

/// One enum variant's layout; `payload` is `None` for unit variants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantLayout {
    pub name: String,
    pub payload: Option<TypeLayout>,
}

/// Structure of a packed type layout. Widths live on [`TypeLayout`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutKind {
    Unit,
    Bool,
    /// Plain integer; width on the enclosing [`TypeLayout`].
    Int { signed: bool },
    /// `Bits<N>`; width is N.
    Bits,
    Struct { name: String, fields: Vec<StructFieldLayout> },
    /// Tag width is `ceil(log2(variants))` (0 for a single variant);
    /// payload width is the maximum variant payload width.
    Enum { name: String, tag_width: u32, variants: Vec<VariantLayout> },
    Option { elem: Box<TypeLayout> },
    Array { elem: Box<TypeLayout>, len: usize },
    Tuple { elems: Vec<TypeLayout> },
    /// `Pending<T>`: valid bit + payload register (consumed is a
    /// combinational claim, not a register — report §3.2).
    Pending { elem: Box<TypeLayout> },
    /// `PendingBatch<T, N>`: count register
    /// (`ceil(log2(N+1))` bits) + N entry registers.
    Batch { elem: Box<TypeLayout>, capacity: usize },
    /// `Next<T>`: valid bit + value.
    Next { elem: Box<TypeLayout> },
    /// `Poison<T>`: payload register only; the init bit is
    /// simulation-only and the register has no reset (D5).
    Poison { elem: Box<TypeLayout> },
    /// `ProbeVal<T>`: probe payload, zero width — excluded
    /// from the packed layout whatever `T` is (spec §1 probe
    /// payload). The elem layout is recorded for describe
    /// cross-checks only; it contributes no bits.
    ProbeVal { elem: Box<TypeLayout> },
    /// Layout not computable here (generic parameter, foreign type
    /// without a derive); width may still be known (0 = unknown).
    Opaque { type_name: String },
}

/// Packed layout of a data type: total `width` in bits plus
/// structure. This is the P1 emitter's type input (D10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeLayout {
    pub width: u32,
    pub kind: LayoutKind,
}

pub fn tag_width(variants: usize) -> u32 {
    if variants <= 1 {
        0
    } else {
        (usize::BITS - (variants - 1).leading_zeros()) as u32
    }
}

impl TypeLayout {
    pub fn unit() -> Self {
        TypeLayout { width: 0, kind: LayoutKind::Unit }
    }
    pub fn bool() -> Self {
        TypeLayout { width: 1, kind: LayoutKind::Bool }
    }
    pub fn int(width: u32, signed: bool) -> Self {
        TypeLayout { width, kind: LayoutKind::Int { signed } }
    }
    pub fn bits(width: u32) -> Self {
        TypeLayout { width, kind: LayoutKind::Bits }
    }
    pub fn opaque(type_name: &str) -> Self {
        TypeLayout {
            width: 0,
            kind: LayoutKind::Opaque { type_name: type_name.to_string() },
        }
    }
    /// Struct packing: declaration order, first field most
    /// significant, no padding (report §2).
    pub fn struct_of(name: &str, fields: Vec<(String, TypeLayout)>) -> Self {
        let mut offset = 0u32;
        let fields: Vec<StructFieldLayout> = fields
            .into_iter()
            .map(|(name, layout)| {
                let f = StructFieldLayout { name, offset, layout };
                offset += f.layout.width;
                f
            })
            .collect();
        TypeLayout {
            width: offset,
            kind: LayoutKind::Struct { name: name.to_string(), fields },
        }
    }
    pub fn enum_of(name: &str, variants: Vec<(String, Option<TypeLayout>)>) -> Self {
        let tag = tag_width(variants.len());
        let payload = variants
            .iter()
            .filter_map(|(_, p)| p.as_ref().map(|p| p.width))
            .max()
            .unwrap_or(0);
        TypeLayout {
            width: tag + payload,
            kind: LayoutKind::Enum {
                name: name.to_string(),
                tag_width: tag,
                variants: variants
                    .into_iter()
                    .map(|(name, payload)| VariantLayout { name, payload })
                    .collect(),
            },
        }
    }
    pub fn option_of(elem: TypeLayout) -> Self {
        TypeLayout {
            width: 1 + elem.width,
            kind: LayoutKind::Option { elem: Box::new(elem) },
        }
    }
    pub fn array_of(elem: TypeLayout, len: usize) -> Self {
        TypeLayout {
            width: elem.width * len as u32,
            kind: LayoutKind::Array { elem: Box::new(elem), len },
        }
    }
    pub fn tuple_of(elems: Vec<TypeLayout>) -> Self {
        TypeLayout {
            width: elems.iter().map(|e| e.width).sum(),
            kind: LayoutKind::Tuple { elems },
        }
    }
    pub fn pending_of(elem: TypeLayout) -> Self {
        TypeLayout {
            width: 1 + elem.width,
            kind: LayoutKind::Pending { elem: Box::new(elem) },
        }
    }
    pub fn batch_of(elem: TypeLayout, capacity: usize) -> Self {
        let count_width = tag_width(capacity + 1).max(1);
        TypeLayout {
            width: count_width + elem.width * capacity as u32,
            kind: LayoutKind::Batch { elem: Box::new(elem), capacity },
        }
    }
    pub fn next_of(elem: TypeLayout) -> Self {
        TypeLayout {
            width: 1 + elem.width,
            kind: LayoutKind::Next { elem: Box::new(elem) },
        }
    }
    pub fn poison_of(elem: TypeLayout) -> Self {
        TypeLayout { width: elem.width, kind: LayoutKind::Poison { elem: Box::new(elem) } }
    }
    /// `ProbeVal<T>` layout: width 0 always (probe payload is
    /// excluded from SV/formal/FST/KDB; spec §1).
    pub fn probe_val_of(elem: TypeLayout) -> Self {
        TypeLayout { width: 0, kind: LayoutKind::ProbeVal { elem: Box::new(elem) } }
    }

    /// Stable one-line text form, also emitted by the driver layout
    /// pass: `u64`, `bits<37>`, `struct Pkt<72>{x:i64@0,addr:bits<37>@64}`,
    /// `enum Op<3+0>{Add,Nop}`, `option<65>(u64)`, `[u64;4]`,
    /// `pending<65>(u64)`, `batch<..>(u64,4)`, `next<..>(u64)`,
    /// `poison<64>(u64)`, `opaque<T>`. `@N` is the bit offset from
    /// the most-significant end.
    pub fn describe(&self) -> String {
        match &self.kind {
            LayoutKind::Unit => "()".to_string(),
            LayoutKind::Bool => "bool".to_string(),
            LayoutKind::Int { signed } => {
                format!("{}{}", if *signed { "i" } else { "u" }, self.width)
            }
            LayoutKind::Bits => format!("bits<{}>", self.width),
            LayoutKind::Struct { name, fields } => {
                let inner: Vec<String> = fields
                    .iter()
                    .map(|f| format!("{}:{}@{}", f.name, f.layout.describe(), f.offset))
                    .collect();
                format!("struct {name}<{}>{{{}}}", self.width, inner.join(","))
            }
            LayoutKind::Enum { name, tag_width, variants } => {
                let payload = self.width - tag_width;
                let inner: Vec<String> = variants
                    .iter()
                    .map(|v| match &v.payload {
                        Some(p) => format!("{}({})", v.name, p.describe()),
                        None => v.name.clone(),
                    })
                    .collect();
                format!("enum {name}<{tag_width}+{payload}>{{{}}}", inner.join(","))
            }
            LayoutKind::Option { elem } => {
                format!("option<{}>({})", self.width, elem.describe())
            }
            LayoutKind::Array { elem, len } => format!("[{};{len}]", elem.describe()),
            LayoutKind::Tuple { elems } => {
                let inner: Vec<String> = elems.iter().map(|e| e.describe()).collect();
                format!("({})", inner.join(","))
            }
            LayoutKind::Pending { elem } => {
                format!("pending<{}>({})", self.width, elem.describe())
            }
            LayoutKind::Batch { elem, capacity } => {
                format!("batch<{}>({},{capacity})", self.width, elem.describe())
            }
            LayoutKind::Next { elem } => format!("next<{}>({})", self.width, elem.describe()),
            LayoutKind::Poison { elem } => {
                format!("poison<{}>({})", self.width, elem.describe())
            }
            LayoutKind::ProbeVal { elem } => {
                format!("probe-val<{}>({})", self.width, elem.describe())
            }
            LayoutKind::Opaque { type_name } => format!("opaque<{type_name}>"),
        }
    }
}

/// Types with a known packed layout. Deliberately not implemented
/// for `usize`/`isize` (D2: no width truth in storage/payload/ports)
/// or floats (MVP exclusion) — a synth field of such a type has no
/// layout and is rejected by the macro/driver subset checks.
pub trait SvLayout {
    fn sv_layout() -> Option<TypeLayout>;
}

macro_rules! sv_int {
    ($($t:ty => $w:expr, $s:expr);* $(;)?) => {
        $(impl SvLayout for $t {
            fn sv_layout() -> Option<TypeLayout> {
                Some(TypeLayout::int($w, $s))
            }
        })*
    };
}
sv_int! {
    u8 => 8, false; u16 => 16, false; u32 => 32, false;
    u64 => 64, false; u128 => 128, false;
    i8 => 8, true; i16 => 16, true; i32 => 32, true;
    i64 => 64, true; i128 => 128, true;
}

impl SvLayout for bool {
    fn sv_layout() -> Option<TypeLayout> {
        Some(TypeLayout::bool())
    }
}
impl SvLayout for () {
    fn sv_layout() -> Option<TypeLayout> {
        Some(TypeLayout::unit())
    }
}
impl<const N: usize> SvLayout for Bits<N> {
    fn sv_layout() -> Option<TypeLayout> {
        Some(TypeLayout::bits(N as u32))
    }
}
impl<T: SvLayout> SvLayout for Option<T> {
    fn sv_layout() -> Option<TypeLayout> {
        T::sv_layout().map(TypeLayout::option_of)
    }
}
/// Canonical `Option<T>` (frontend stub representation) has
/// the same SV layout as `Option<T>`.
impl<T: SvLayout> SvLayout for crate::ClOpt<T> {
    fn sv_layout() -> Option<TypeLayout> {
        T::sv_layout().map(TypeLayout::option_of)
    }
}
impl<T: SvLayout, const N: usize> SvLayout for [T; N] {
    fn sv_layout() -> Option<TypeLayout> {
        T::sv_layout().map(|e| TypeLayout::array_of(e, N))
    }
}
impl<T: SvLayout + Copy> SvLayout for Pending<T> {
    fn sv_layout() -> Option<TypeLayout> {
        T::sv_layout().map(TypeLayout::pending_of)
    }
}
impl<T: SvLayout + Copy, const N: usize> SvLayout for PendingBatch<T, N> {
    fn sv_layout() -> Option<TypeLayout> {
        T::sv_layout().map(|e| TypeLayout::batch_of(e, N))
    }
}
impl<T: SvLayout + Copy> SvLayout for Next<T> {
    fn sv_layout() -> Option<TypeLayout> {
        T::sv_layout().map(TypeLayout::next_of)
    }
}
impl<T: SvLayout + Copy> SvLayout for Poison<T> {
    fn sv_layout() -> Option<TypeLayout> {
        T::sv_layout().map(TypeLayout::poison_of)
    }
}
/// `ProbeVal<T>` is zero-width in the packed layout (probe
/// payload exclusion, spec §1); the inner layout is recorded
/// for describe cross-checks and contributes no bits, so a
/// struct carrying a tag packs as if the tag were absent.
impl<T: SvLayout + Copy> SvLayout for crate::ProbeVal<T> {
    fn sv_layout() -> Option<TypeLayout> {
        T::sv_layout().map(TypeLayout::probe_val_of)
    }
}
macro_rules! sv_tuple {
    ($($t:ident),+) => {
        impl<$($t: SvLayout),+> SvLayout for ($($t,)+) {
            fn sv_layout() -> Option<TypeLayout> {
                Some(TypeLayout::tuple_of(vec![$($t::sv_layout()?),+]))
            }
        }
    };
}
sv_tuple!(A);
sv_tuple!(A, B);
sv_tuple!(A, B, C);
sv_tuple!(A, B, C, D);

/// Canonical tuples have the same SV layout as std tuples.
macro_rules! sv_cl_tuple {
    ($name:ident, $($t:ident),+) => {
        impl<$($t: SvLayout),+> SvLayout for crate::$name<$($t),+> {
            fn sv_layout() -> Option<TypeLayout> {
                Some(TypeLayout::tuple_of(vec![$($t::sv_layout()?),+]))
            }
        }
    };
}
sv_cl_tuple!(ClTuple1, A);
sv_cl_tuple!(ClTuple2, A, B);
sv_cl_tuple!(ClTuple3, A, B, C);
sv_cl_tuple!(ClTuple4, A, B, C, D);
sv_cl_tuple!(ClTuple5, A, B, C, D, E);
sv_cl_tuple!(ClTuple6, A, B, C, D, E, F);
sv_cl_tuple!(ClTuple7, A, B, C, D, E, F, G);
sv_cl_tuple!(ClTuple8, A, B, C, D, E, F, G, H);

/// Autoref dispatch for layout probing, mirroring the trace /
/// embedded dispatch: generated code writes
/// `LayoutProbe::<Ty>::new().__cl_layout()` with `LayoutDispatch`
/// in scope at a site where `Ty` is concrete (or bounded), yielding
/// `Some` iff `Ty: SvLayout` is known there, `None` otherwise
/// (generic payload without an `SvLayout` bound, wiring types,
/// banned types). It cannot be a generic function: dispatch
/// resolves where the receiver type is known.
#[doc(hidden)]
pub struct LayoutProbe<T>(PhantomData<T>);

impl<T> LayoutProbe<T> {
    pub fn new() -> Self {
        LayoutProbe(PhantomData)
    }
}

#[doc(hidden)]
pub trait LayoutDispatch {
    fn __cl_layout(self) -> Option<TypeLayout>;
}
impl<T> LayoutDispatch for &LayoutProbe<T> {
    fn __cl_layout(self) -> Option<TypeLayout> {
        None
    }
}
impl<T: SvLayout> LayoutDispatch for LayoutProbe<T> {
    fn __cl_layout(self) -> Option<TypeLayout> {
        T::sv_layout()
    }
}

/// Compact probe for derive-generated `SvLayout` bodies: one
/// macro call per field instead of a block with a `use` and a
/// fully-qualified `LayoutProbe` path. The expansion is the
/// autoref dispatch above, resolved at the call site where
/// the field type is known (see [`LayoutProbe`]).
#[macro_export]
macro_rules! __cl_layout_probe {
    ($ty:ty) => {{
        use $crate::sv::LayoutDispatch as _;
        $crate::sv::LayoutProbe::<$ty>::new().__cl_layout()
    }};
}

/// Derive-generated `SvLayout` constructors: array-of-`&str`
/// forms so generated bodies carry no `vec!` / `.to_string()`
/// per field (211 impls / 1,285 fields in the Nova stub;
/// the vec form cost ~2 s of the cl_types crate build).
/// Values are identical to [`TypeLayout::struct_of`] etc.
#[doc(hidden)]
pub fn struct_layout<const N: usize>(
    name: &str,
    fields: [(&str, TypeLayout); N],
) -> Option<TypeLayout> {
    Some(TypeLayout::struct_of(
        name,
        fields
            .into_iter()
            .map(|(n, l)| (n.to_string(), l))
            .collect(),
    ))
}

#[doc(hidden)]
pub fn enum_layout<const N: usize>(
    name: &str,
    variants: [(&str, Option<TypeLayout>); N],
) -> Option<TypeLayout> {
    Some(TypeLayout::enum_of(
        name,
        variants
            .into_iter()
            .map(|(n, l)| (n.to_string(), l))
            .collect(),
    ))
}

#[doc(hidden)]
pub fn tuple_layout<const N: usize>(elems: [TypeLayout; N]) -> TypeLayout {
    TypeLayout::tuple_of(elems.into_iter().collect())
}

/// Layout of one component field, as recorded at registration.
#[derive(Clone, Debug)]
pub struct FieldLayout {
    pub name: String,
    pub class: FieldClass,
    /// `None` when not computable in the registration context
    /// (generic payload, wiring field); the driver layout pass
    /// resolves those from types.
    pub layout: Option<TypeLayout>,
}

/// Layout facts for one marked component (P1 emitter input).
#[derive(Clone, Debug)]
pub struct ComponentLayout {
    pub component: String,
    pub class: SynthClass,
    pub fields: Vec<FieldLayout>,
}

impl fmt::Display for ComponentLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "component {} [{}]", self.component, self.class.name())?;
        for field in &self.fields {
            let layout = field
                .layout
                .as_ref()
                .map(|l| l.describe())
                .unwrap_or_else(|| "unresolved".to_string());
            writeln!(f, "  {} {}: {layout}", field.class.name(), field.name)?;
        }
        Ok(())
    }
}

/// Division or modulo (D4 cost-report site kind).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DivModOp {
    Div,
    Mod,
}

impl DivModOp {
    pub fn name(&self) -> &'static str {
        match self {
            DivModOp::Div => "div",
            DivModOp::Mod => "mod",
        }
    }
}

/// One div/mod site in a synth action. The macro layer fills
/// component/action/op/source and syntactic divisor constness; the
/// driver census fills operand width and MIR divisor constness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DivModSite {
    pub component: String,
    pub action: String,
    pub op: DivModOp,
    /// Operand width in bits, when resolved (driver census).
    pub operand_width: Option<u32>,
    /// Divisor/modulus is a compile-time constant, when known.
    pub divisor_const: Option<bool>,
    /// Source text of the operation, as written.
    pub source: String,
}

impl fmt::Display for DivModSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let width = self
            .operand_width
            .map(|w| w.to_string())
            .unwrap_or_else(|| "?".to_string());
        let divisor = match self.divisor_const {
            Some(true) => "const-divisor",
            Some(false) => "variable-divisor",
            None => "divisor-constness-unknown",
        };
        write!(
            f,
            "{}.{}: {} width={width} {divisor} `{}`",
            self.component,
            self.action,
            self.op.name(),
            self.source
        )
    }
}

/// Mandatory div/mod cost report for a design with synth components
/// (D4). Empty means no div/mod sites — still reported, so absence
/// is a checked fact, not an unasked question.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CostReport {
    pub sites: Vec<DivModSite>,
}

impl fmt::Display for CostReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "div/mod cost report: {} site(s)", self.sites.len())?;
        for site in &self.sites {
            writeln!(f, "  {site}")?;
        }
        Ok(())
    }
}
