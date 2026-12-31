//! Resolved data types and packed layout (mirrors `ratchet::sv`).

use ratchet::sv::TypeLayout;

/// A concrete (monomorphized) data type after specialization.
/// Every value is represented in SV as one packed `logic [W-1:0]`
/// vector, MSB-first per the P0 layout rules. `Usize`/`Isize` are
/// the index domain only (D2): represented 32-bit unsigned in SV,
/// banned from storage/payload/ports by the emitter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    Unit,
    Bool,
    Int {
        w: u32,
        signed: bool,
    },
    Bits {
        w: u32,
    },
    /// IEEE float pattern (`f32` w=32 / `f64` w=64), packed
    /// as its bit pattern in storage/ports. Only resolvable
    /// under `EmitConfig::latency_sim_model` (the
    /// NON-SYNTHESIZABLE float-latency simulation model);
    /// arithmetic lowers to Verilog real operations, never
    /// to integer ops on the pattern.
    Float {
        w: u32,
    },
    Usize,
    Isize,
    Struct {
        name: String,
        fields: Vec<(String, Ty)>,
    },
    Enum {
        name: String,
        variants: Vec<(String, Vec<Ty>)>,
    },
    Option(Box<Ty>),
    Array(Box<Ty>, usize),
    Tuple(Vec<Ty>),
    Pending(Box<Ty>),
    Batch(Box<Ty>, usize),
    /// Snapshot value of `PendingBatch::drain()` (`BatchDrain<T, N>`):
    /// packed `{count, entries}` with entry 0 at the LSB end, the
    /// same packing as `Batch`. `next()` shifts entries down.
    Drain(Box<Ty>, usize),
    /// Snapshot value of `PendingBatch::as_slice()` (`&[T]` held in a
    /// body): same packing; the borrow rules make a snapshot exact
    /// for every CL-legal model (no push can alias a live slice).
    Slice(Box<Ty>, usize),
    /// Snapshot value of `PendingBatch::iter()` / `slice.iter()`:
    /// same packing, consumed from entry 0 like `Drain`.
    Iter(Box<Ty>, usize),
    Next(Box<Ty>),
    /// Poison value: packed `{init, payload}` in a local value
    /// (init bit carried, like `Option`/`Pending`/`Next`), so a
    /// local `[Poison<T>; N]` index/`get()` can assert
    /// `poison_init`. A `#[state]` Poison field's register stays
    /// payload-only with separate init tracking (D5 layout);
    /// `state_payload_ty` in lower.rs converts at that boundary.
    Poison(Box<Ty>),
    Caller(Box<Ty>, Box<Ty>),
    /// Probe payload `ProbeVal<T>` (spec §1): zero width,
    /// excluded from every packed layout / port / register.
    /// The inner type is recorded for describe cross-checks
    /// and transform typing only; it contributes no bits, so
    /// a struct carrying a tag packs as if the tag were
    /// absent. Reading it back (`.probe_value()`) is a named
    /// error in lowering; wrapping transforms lower to the
    /// zero-width value.
    ProbeVal(Box<Ty>),
}

pub fn tag_width(variants: usize) -> u32 {
    ratchet::sv::tag_width(variants)
}

impl Ty {
    pub fn width(&self) -> u32 {
        match self {
            Ty::Unit => 0,
            Ty::Bool => 1,
            Ty::Int { w, .. } => *w,
            Ty::Bits { w } => *w,
            Ty::Float { w } => *w,
            Ty::Usize | Ty::Isize => 32,
            Ty::Struct { fields, .. } => fields.iter().map(|(_, t)| t.width()).sum(),
            Ty::Enum { variants, .. } => {
                tag_width(variants.len())
                    + variants
                        .iter()
                        .map(|(_, ps)| ps.iter().map(|t| t.width()).sum::<u32>())
                        .max()
                        .unwrap_or(0)
            }
            Ty::Option(e) => 1 + e.width(),
            Ty::Array(e, n) => e.width() * *n as u32,
            Ty::Tuple(es) => es.iter().map(|t| t.width()).sum(),
            Ty::Pending(e) => 1 + e.width(),
            Ty::Batch(e, n) | Ty::Drain(e, n) | Ty::Slice(e, n) | Ty::Iter(e, n) => {
                Self::count_width(*n) + e.width() * *n as u32
            }
            Ty::Next(e) => 1 + e.width(),
            Ty::Poison(e) => 1 + e.width(),
            Ty::Caller(..) => 0,
            Ty::ProbeVal(..) => 0,
        }
    }

    /// Batch count register width: `ceil(log2(N+1))`, at least 1.
    pub fn count_width(cap: usize) -> u32 {
        tag_width(cap + 1).max(1)
    }

    pub fn is_signed(&self) -> bool {
        matches!(self, Ty::Int { signed: true, .. } | Ty::Isize)
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Ty::Float { .. })
    }

    /// Contains a float anywhere (packed containers included).
    pub fn contains_float(&self) -> bool {
        match self {
            Ty::Float { .. } => true,
            Ty::Struct { fields, .. } => fields.iter().any(|(_, t)| t.contains_float()),
            Ty::Enum { variants, .. } => variants
                .iter()
                .any(|(_, ps)| ps.iter().any(|t| t.contains_float())),
            Ty::Option(e)
            | Ty::Array(e, _)
            | Ty::Pending(e)
            | Ty::Batch(e, _)
            | Ty::Drain(e, _)
            | Ty::Slice(e, _)
            | Ty::Iter(e, _)
            | Ty::Next(e)
            | Ty::Poison(e) => e.contains_float(),
            Ty::Tuple(es) => es.iter().any(|t| t.contains_float()),
            Ty::Caller(a, r) => a.contains_float() || r.contains_float(),
            _ => false,
        }
    }

    pub fn is_int_like(&self) -> bool {
        matches!(
            self,
            Ty::Int { .. } | Ty::Bits { .. } | Ty::Usize | Ty::Isize
        )
    }

    /// Payload width of an enum (max variant payload), tag width.
    pub fn enum_parts(&self) -> Option<(u32, u32)> {
        match self {
            Ty::Enum { variants, .. } => {
                let tag = tag_width(variants.len());
                Some((tag, self.width() - tag))
            }
            _ => None,
        }
    }

    /// Bit offset (from MSB) and width of a struct field.
    pub fn field_slice(&self, field: &str) -> Option<(u32, Ty)> {
        match self {
            Ty::Struct { fields, .. } => {
                let mut off = 0;
                for (n, t) in fields {
                    if n == field {
                        return Some((off, t.clone()));
                    }
                    off += t.width();
                }
                None
            }
            _ => None,
        }
    }

    pub fn tuple_slice(&self, idx: usize) -> Option<(u32, Ty)> {
        match self {
            Ty::Tuple(es) => {
                let mut off = 0;
                for (i, t) in es.iter().enumerate() {
                    if i == idx {
                        return Some((off, t.clone()));
                    }
                    off += t.width();
                }
                None
            }
            Ty::Struct { .. } => {
                // Tuple struct: fields named "0", "1", ...
                self.field_slice(&idx.to_string())
            }
            _ => None,
        }
    }

    /// Contains `usize`/`isize` anywhere (D2 storage ban check).
    pub fn contains_usize(&self) -> bool {
        match self {
            Ty::Usize | Ty::Isize => true,
            Ty::Struct { fields, .. } => fields.iter().any(|(_, t)| t.contains_usize()),
            Ty::Enum { variants, .. } => variants
                .iter()
                .any(|(_, ps)| ps.iter().any(|t| t.contains_usize())),
            Ty::Option(e)
            | Ty::Array(e, _)
            | Ty::Pending(e)
            | Ty::Batch(e, _)
            | Ty::Drain(e, _)
            | Ty::Slice(e, _)
            | Ty::Iter(e, _)
            | Ty::Next(e)
            | Ty::Poison(e) => e.contains_usize(),
            Ty::Tuple(es) => es.iter().any(|t| t.contains_usize()),
            Ty::Caller(a, r) => a.contains_usize() || r.contains_usize(),
            _ => false,
        }
    }

    /// Contains a `ProbeVal<T>` anywhere (probe payload,
    /// spec §1): arithmetic/comparison/branch over such a
    /// value would read the tag back into logic (or silently
    /// drop it), so lowering refuses by name.
    pub fn contains_probe_val(&self) -> bool {
        match self {
            Ty::ProbeVal(_) => true,
            Ty::Struct { fields, .. } => {
                fields.iter().any(|(_, t)| t.contains_probe_val())
            }
            Ty::Enum { variants, .. } => variants
                .iter()
                .any(|(_, ps)| ps.iter().any(|t| t.contains_probe_val())),
            Ty::Option(e)
            | Ty::Array(e, _)
            | Ty::Pending(e)
            | Ty::Batch(e, _)
            | Ty::Drain(e, _)
            | Ty::Slice(e, _)
            | Ty::Iter(e, _)
            | Ty::Next(e)
            | Ty::Poison(e) => e.contains_probe_val(),
            Ty::Tuple(es) => es.iter().any(|t| t.contains_probe_val()),
            Ty::Caller(a, r) => a.contains_probe_val() || r.contains_probe_val(),
            _ => false,
        }
    }

    /// Convert to the P0 layout API type, for cross-checking
    /// against `Sim::sv_layouts` / driver layout facts.
    pub fn layout(&self) -> TypeLayout {
        match self {
            Ty::Unit => TypeLayout::unit(),
            Ty::Bool => TypeLayout::bool(),
            Ty::Int { w, signed } => TypeLayout::int(*w, *signed),
            Ty::Bits { w } => TypeLayout::bits(*w),
            // Packed IEEE pattern: layout width is the float
            // width; describe() names it f32/f64.
            Ty::Float { w } => TypeLayout::bits(*w),
            Ty::Usize => TypeLayout::opaque("usize"),
            Ty::Isize => TypeLayout::opaque("isize"),
            Ty::Struct { name, fields } => TypeLayout::struct_of(
                name,
                fields
                    .iter()
                    .map(|(n, t)| (n.clone(), t.layout()))
                    .collect(),
            ),
            Ty::Enum { name, variants } => TypeLayout::enum_of(
                name,
                variants
                    .iter()
                    .map(|(n, ps)| {
                        let p = match ps.len() {
                            0 => None,
                            1 => Some(ps[0].layout()),
                            _ => Some(TypeLayout::tuple_of(
                                ps.iter().map(|t| t.layout()).collect(),
                            )),
                        };
                        (n.clone(), p)
                    })
                    .collect(),
            ),
            Ty::Option(e) => TypeLayout::option_of(e.layout()),
            Ty::Array(e, n) => TypeLayout::array_of(e.layout(), *n),
            Ty::Tuple(es) => TypeLayout::tuple_of(es.iter().map(|t| t.layout()).collect()),
            Ty::Pending(e) => TypeLayout::pending_of(e.layout()),
            Ty::Batch(e, n) => TypeLayout::batch_of(e.layout(), *n),
            Ty::Drain(..) => TypeLayout::opaque("batch drain"),
            Ty::Slice(..) => TypeLayout::opaque("batch slice"),
            Ty::Iter(..) => TypeLayout::opaque("batch iter"),
            Ty::Next(e) => TypeLayout::next_of(e.layout()),
            Ty::Poison(e) => TypeLayout::poison_of(e.layout()),
            Ty::Caller(..) => TypeLayout::opaque("caller"),
            Ty::ProbeVal(e) => TypeLayout::probe_val_of(e.layout()),
        }
    }

    pub fn describe(&self) -> String {
        if self.contains_float() {
            return self.describe_float();
        }
        self.layout().describe()
    }

    /// describe() for float-carrying types: same shape as the
    /// layout text, with `f32`/`f64` leaf names instead of
    /// the packed `bits<W>` layout spelling.
    fn describe_float(&self) -> String {
        match self {
            Ty::Float { w } => format!("f{w}"),
            Ty::Tuple(es) => {
                let inner: Vec<String> = es.iter().map(|e| e.describe()).collect();
                format!("({})", inner.join(","))
            }
            Ty::Array(e, n) => format!("[{};{n}]", e.describe()),
            Ty::Option(e) => format!("option<{}>({})", self.width(), e.describe()),
            Ty::Pending(e) => format!("pending<{}>({})", self.width(), e.describe()),
            Ty::Batch(e, n) => format!("batch<{}>({},{n})", self.width(), e.describe()),
            Ty::Next(e) => format!("next<{}>({})", self.width(), e.describe()),
            Ty::Poison(e) => format!("poison<{}>({})", self.width(), e.describe()),
            Ty::Struct { name, fields } => {
                let mut off = 0u32;
                let inner: Vec<String> = fields
                    .iter()
                    .map(|(n, t)| {
                        let s = format!("{n}:{}@{off}", t.describe());
                        off += t.width();
                        s
                    })
                    .collect();
                format!("struct {name}<{}>{{{}}}", self.width(), inner.join(","))
            }
            Ty::Enum { name, variants } => {
                let (tag, payload) = self.enum_parts().unwrap_or((0, 0));
                let inner: Vec<String> = variants
                    .iter()
                    .map(|(n, ps)| match ps.len() {
                        0 => n.clone(),
                        1 => format!("{n}({})", ps[0].describe()),
                        _ => {
                            let ps: Vec<String> =
                                ps.iter().map(|t| t.describe()).collect();
                            format!("{n}({})", ps.join(","))
                        }
                    })
                    .collect();
                format!("enum {name}<{tag}+{payload}>{{{}}}", inner.join(","))
            }
            Ty::Caller(a, r) => format!("caller<{},{}>", a.describe(), r.describe()),
            Ty::ProbeVal(e) => format!("probe-val<0>({})", e.describe()),
            Ty::Drain(e, n) | Ty::Slice(e, n) | Ty::Iter(e, n) => {
                format!("snapshot<{}>({},{n})", self.width(), e.describe())
            }
            other => other.layout().describe(),
        }
    }
}

/// SV declaration fragment for a packed width: `logic [W-1:0]`,
/// `logic` for 1 bit. Width 0 must be omitted by the caller.
pub fn logic_decl(w: u32) -> String {
    if w <= 1 {
        "logic".to_string()
    } else {
        format!("logic [{}:0]", w - 1)
    }
}

/// Extract bits `[total-1-offset : total-offset-width]` of `expr`
/// (offset from MSB). `expr` must be a simple name or already
/// parenthesized select-safe form; callers materialize otherwise.
pub fn slice_msb(expr: &str, total: u32, offset: u32, width: u32) -> String {
    if width == 0 {
        return "1'b0".to_string();
    }
    if offset == 0 && width == total {
        return expr.to_string();
    }
    let hi = total - 1 - offset;
    let lo = total - offset - width;
    if hi == lo {
        format!("{expr}[{hi}]")
    } else {
        format!("{expr}[{hi}:{lo}]")
    }
}

/// Resize `expr` (width `from`, signedness `signed`) to `to` bits:
/// sign-extend if signed, zero-extend otherwise, truncate high
/// bits when narrowing. Result is a parenthesized expression of
/// exactly `to` bits (or `1'b0` for `to == 0`).
pub fn resize(expr: &str, from: u32, signed: bool, to: u32) -> String {
    if to == 0 {
        return "1'b0".to_string();
    }
    if from == to {
        return format!("({expr})");
    }
    if from == 0 {
        return format!("{to}'b0");
    }
    if to < from {
        //  must be a simple name here: parenthesized selects
        // are a syntax error in Verilator/Icarus. Callers
        // materialize non-simple expressions first
        // (Emitter::resize_value).
        if to == 1 {
            format!("{expr}[0]")
        } else {
            format!("{expr}[{}:0]", to - 1)
        }
    } else if signed {
        let rep = to - from;
        let hi = from - 1;
        format!("{{{{{rep}{{{expr}[{hi}]}}}}, {expr}}}")
    } else {
        format!("{{{}'b0, ({expr})}}", to - from)
    }
}

/// SV literal for an integer value at a width (two's complement).
pub fn int_literal(value: i128, width: u32) -> String {
    if width == 0 {
        return "1'b0".to_string();
    }
    let mask: u128 = if width >= 128 {
        u128::MAX
    } else {
        (1u128 << width) - 1
    };
    let v = (value as u128) & mask;
    format!("{width}'h{v:x}")
}
