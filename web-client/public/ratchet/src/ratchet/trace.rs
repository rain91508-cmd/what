//! FST waveform tracing (spec §9.1): signal metadata, value
//! extraction, and the dispatch that lets tracing work with no model
//! changes.
//!
//! Every registered component field and every bound callee interface
//! contributes signals. The macros emit, per field, a *describe*
//! closure (signal paths + widths, type-level) and a *sample* closure
//! (leaf values, reading raw slot state — no consumes, no `rdy` side
//! effects). `Sim::trace_fst` collects the descriptions, writes the
//! FST header, and samples once per tick at end of tick.
//!
//! Value extraction dispatch: a field/payload/argument type that
//! implements [`TraceValue`] (primitives, `Bits<N>`, arrays, tuples,
//! `Option<T>`, and user structs/enums carrying `#[derive(ClTrace)]`)
//! is flattened to leaf signals. Any other `Copy` type — a struct or
//! enum without the derive, or a generic parameter without a
//! `TraceValue` bound — degrades gracefully to one opaque signal of
//! `size_of::<T>() * 8` bits holding the raw memory image, so tracing
//! never breaks a model that compiled before. The dispatch is the
//! autoref-specialization pattern: specific impls live on `&T`,
//! the opaque fallback one autoref level deeper on `&&T`, and
//! method resolution picks the specific impl when one applies. Generic parameters *with* a
//! `TraceValue` bound are dispatched directly by the macros (they can
//! see the bound syntactically), which is how the stdlib queues
//! flatten their payloads.

use crate::summary::FieldClass;
use crate::Bits;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How a leaf signal is declared in the FST header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceKind {
    /// Plain bit vector (`logic`).
    Logic,
    /// One-bit signal (`bit`): valid/consumed/rdy/call strobes, bool.
    Bit,
    /// Signed integer (two's-complement bits, signed var type so
    /// viewers display negative values).
    Signed,
    /// Enum tag. Variant names ride in
    /// [`TraceSignalDef::enum_names`]; the fst-writer crate has no
    /// enum-table API, so viewers show the tag number for now.
    Enum,
}

/// One leaf signal: hierarchy path (last segment is the variable
/// name, the rest are FST scopes) and width in bits.
#[derive(Clone, Debug)]
pub struct TraceSignalDef {
    pub path: Vec<String>,
    pub width: u32,
    pub kind: TraceKind,
    /// Variant names for enum tags, in tag order, when known.
    pub enum_names: Option<Vec<String>>,
}

impl TraceSignalDef {
    pub fn new(path: Vec<String>, width: u32) -> Self {
        TraceSignalDef { path, width, kind: TraceKind::Logic, enum_names: None }
    }

    /// Dotted full path, e.g. `fetch.redir.payload`. Array elements
    /// keep their bracket form: `execute.regs[3]`.
    pub fn dotted(&self) -> String {
        self.path.join(".")
    }
}

/// One sampled leaf value: ASCII bits, MSB first, exactly `width`
/// bytes of `b'0'` / `b'1'` / `b'x'` (the fst-writer value format).
pub type TraceLeaf = Vec<u8>;

pub fn leaf_bool(v: bool) -> TraceLeaf {
    vec![if v { b'1' } else { b'0' }]
}

pub fn leaf_x(width: u32) -> TraceLeaf {
    vec![b'x'; width as usize]
}

/// Low `width` bits of `v`, MSB first.
pub fn leaf_bits(v: u128, width: u32) -> TraceLeaf {
    (0..width)
        .map(|i| {
            let bit = width - 1 - i;
            if bit < 128 && (v >> bit) & 1 == 1 {
                b'1'
            } else {
                b'0'
            }
        })
        .collect()
}

// ---------- Descriptor trace tables (batch 10c) ----------
//
// The frontend emits per-component trace leaf tables
// (`RawTraceField` / method `RawTraceLeaf` slices in
// the registration descriptor): the data form of the
// derive describe/sample closures. The interpreter
// below expands them to signal defs and sampled
// leaves; Sim differentially checks the expansion
// against the typed describe at elaboration and then
// samples from the tables. A host driver (JS wasm /
// C-ld native) interprets the same tables against
// arena memory — this is the host FST I/O contract:
// describe = table expansion (vec counts frozen at
// trace start), sample = leaf interpretation over
// instance bytes, values as ASCII bits MSB first.

fn raw_kind(kind: u8) -> TraceKind {
    match kind {
        1 => TraceKind::Bit,
        2 => TraceKind::Signed,
        3 => TraceKind::Enum,
        _ => TraceKind::Logic,
    }
}

fn subst_path(template: &str, indices: &[u64]) -> Vec<String> {
    if template.is_empty() {
        return Vec::new();
    }
    let mut path = template.to_string();
    for (i, idx) in indices.iter().enumerate() {
        path = path.replace(&format!("{{{i}}}"), &idx.to_string());
    }
    path.split('.').map(|s| s.to_string()).collect()
}

/// Expand one leaf table (method arg/ret/resp, or a
/// single section's leaves at fixed indices) to defs
/// under `scope`.
pub fn raw_leaves_describe(
    leaves: &[crate::RawTraceLeaf],
    scope: &[String],
    indices: &[u64],
    out: &mut Vec<TraceSignalDef>,
) {
    for leaf in leaves {
        let mut path = scope.to_vec();
        path.extend(subst_path(leaf.path, indices));
        out.push(TraceSignalDef {
            path,
            width: leaf.width,
            kind: raw_kind(leaf.kind),
            enum_names: if leaf.enum_names.is_empty() {
                None
            } else {
                Some(leaf.enum_names.iter().map(|n| n.to_string()).collect())
            },
        });
    }
}

/// Read `len` bytes at `base + offset` (raw instance
/// memory; the caller guarantees the range is inside
/// the value). Zero-fills on a null base.
fn raw_bytes(base: u64, offset: u64, len: u64) -> Vec<u8> {
    if base == 0 || len == 0 {
        return vec![0; len as usize];
    }
    // SAFETY: descriptor offsets are canonical-layout
    // values differentially checked at elaboration;
    // base is the live instance/value pointer.
    unsafe {
        std::slice::from_raw_parts((base + offset) as *const u8, len as usize).to_vec()
    }
}

fn raw_u64(base: u64, offset: u64) -> u64 {
    let b = raw_bytes(base, offset, 8);
    u64::from_le_bytes(b.try_into().unwrap())
}

fn cond_holds(base: u64, conds: &[(u64, i64, u8)]) -> bool {
    conds.iter().all(|&(off, val, kind)| match kind {
        0 => raw_bytes(base, off, 1)[0] as i64 == val,
        1 => raw_bytes(base, off, 1)[0] as i64 != val,
        2 => {
            let b = raw_bytes(base, off, 4);
            u32::from_le_bytes(b.try_into().unwrap()) as i64 == val
        }
        // Batch entry presence: written word > index.
        _ => raw_u64(base, off) > val as u64,
    })
}

/// Sample one leaf at value base `base`.
pub fn raw_leaf_sample(leaf: &crate::RawTraceLeaf, base: u64, out: &mut Vec<TraceLeaf>) {
    if !leaf.conds.is_empty() && !cond_holds(base, leaf.conds) {
        out.push(leaf_x(leaf.width));
        return;
    }
    match leaf.mode {
        5 => out.push(leaf_x(leaf.width)),
        3 => out.push(leaf_bool(raw_bytes(base, leaf.offset, 1)[0] == 1)),
        4 => out.push(leaf_bool(raw_bytes(base, leaf.offset, 1)[0] != 0)),
        2 => {
            let b = raw_bytes(base, leaf.offset, 4);
            let tag = u32::from_le_bytes(b.try_into().unwrap()) as i64;
            let idx = leaf.tag_map.iter().position(|&d| d == tag).unwrap_or(0);
            out.push(leaf_bits(idx as u128, leaf.width));
        }
        1 | 7 => {
            // Opaque image: MSB byte first, each byte
            // MSB bit first; width == byte_len * 8.
            let bytes = raw_bytes(base, leaf.offset, leaf.byte_len);
            let mut leaf_out = Vec::with_capacity(leaf.width as usize);
            for byte in bytes.iter().rev() {
                for bit in (0..8).rev() {
                    leaf_out.push(if (byte >> bit) & 1 == 1 { b'1' } else { b'0' });
                }
            }
            leaf_out.truncate(leaf.width as usize);
            while (leaf_out.len() as u32) < leaf.width {
                leaf_out.push(b'0');
            }
            out.push(leaf_out);
        }
        _ => {
            // Little-endian integer: low `width` bits.
            let bytes = raw_bytes(base, leaf.offset, leaf.byte_len);
            let mut leaf_out = vec![b'0'; leaf.width as usize];
            for (i, slot) in leaf_out.iter_mut().enumerate() {
                let bit = leaf.width as usize - 1 - i;
                if bit / 8 < bytes.len() && (bytes[bit / 8] >> (bit % 8)) & 1 == 1 {
                    *slot = b'1';
                }
            }
            out.push(leaf_out);
        }
    }
}

/// Frozen repeat counts for one section, captured at
/// trace start (vec length) or from the table (fixed
/// / batch capacity).
pub fn raw_section_counts(field: &crate::RawTraceField, instance: u64) -> Vec<u64> {
    field
        .repeats
        .iter()
        .map(|r| {
            if r.count == u64::MAX {
                // Vec header {cap, ptr, len}.
                raw_u64(instance, field.base_offset + 16)
            } else {
                r.count
            }
        })
        .collect()
}

/// Expand one section to defs under the component
/// scope, with frozen `counts`.
pub fn raw_section_describe(
    field: &crate::RawTraceField,
    scope: &[String],
    counts: &[u64],
    out: &mut Vec<TraceSignalDef>,
) {
    fn walk(
        field: &crate::RawTraceField,
        scope: &[String],
        counts: &[u64],
        dim: usize,
        indices: &mut Vec<u64>,
        out: &mut Vec<TraceSignalDef>,
    ) {
        if dim == counts.len() {
            raw_leaves_describe(field.leaves, scope, indices, out);
            return;
        }
        for i in 0..counts[dim] {
            indices.push(i);
            walk(field, scope, counts, dim + 1, indices, out);
            indices.pop();
        }
    }
    walk(field, scope, counts, 0, &mut Vec::new(), out);
}

/// Sample one section from instance memory with
/// frozen `counts`. Vec shrink x-fills the tail;
/// growth beyond the frozen count is ignored (the
/// typed closures instead changed leaf count, which
/// is how the pre-10c FST failure manifested).
pub fn raw_section_sample(
    field: &crate::RawTraceField,
    instance: u64,
    counts: &[u64],
    out: &mut Vec<TraceLeaf>,
) {
    fn walk(
        field: &crate::RawTraceField,
        instance: u64,
        counts: &[u64],
        dim: usize,
        indices: &mut Vec<u64>,
        out: &mut Vec<TraceLeaf>,
    ) {
        if dim == counts.len() {
            let mut base = match field.repeat_kind {
                2 => raw_u64(instance, field.base_offset + 8),
                _ => instance + field.base_offset,
            };
            let mut present = true;
            for (d, &idx) in indices.iter().enumerate() {
                base += idx * field.repeats[d].stride;
            }
            if field.repeat_kind == 2 {
                let live = raw_u64(instance, field.base_offset + 16);
                if indices.first().copied().unwrap_or(0) >= live {
                    present = false;
                }
            }
            if field.repeat_kind == 3 {
                let written = raw_u64(instance, field.aux_offset);
                if indices.first().copied().unwrap_or(0) >= written {
                    present = false;
                }
            }
            for leaf in field.leaves {
                if present {
                    raw_leaf_sample(leaf, base, out);
                } else {
                    out.push(leaf_x(leaf.width));
                }
            }
            return;
        }
        for i in 0..counts[dim] {
            indices.push(i);
            walk(field, instance, counts, dim + 1, indices, out);
            indices.pop();
        }
    }
    walk(field, instance, counts, 0, &mut Vec::new(), out);
}

/// A type whose values can be flattened to leaf trace signals.
///
/// Implemented for primitives, `Bits<N>`, arrays, tuples up to 4,
/// `Option<T>`, and derived for user structs/enums with
/// `#[derive(ClTrace)]`. Manual implementations must keep describe
/// and sample in the same leaf order.
pub trait TraceValue: Copy {
    /// Append leaf signal definitions for this type at `path`
    /// (the path of the value itself; push/pop segments for fields).
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>);
    /// Append leaf values, in describe order.
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>);
}

fn leaf_def(path: &[String], width: u32, kind: TraceKind, out: &mut Vec<TraceSignalDef>) {
    out.push(TraceSignalDef { path: path.to_vec(), width, kind, enum_names: None });
}

macro_rules! trace_int {
    ($($t:ty),*) => {$(
        impl TraceValue for $t {
            fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
                leaf_def(path, (std::mem::size_of::<$t>() * 8) as u32, TraceKind::Logic, out);
            }
            fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
                out.push(leaf_bits(*self as u128, (std::mem::size_of::<$t>() * 8) as u32));
            }
        }
    )*};
}
trace_int!(u8, u16, u32, u64, u128, usize);

macro_rules! trace_signed {
    ($($t:ty),*) => {$(
        impl TraceValue for $t {
            fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
                leaf_def(path, (std::mem::size_of::<$t>() * 8) as u32, TraceKind::Signed, out);
            }
            fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
                out.push(leaf_bits(*self as i128 as u128, (std::mem::size_of::<$t>() * 8) as u32));
            }
        }
    )*};
}
trace_signed!(i8, i16, i32, i64, i128, isize);

impl TraceValue for bool {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        leaf_def(path, 1, TraceKind::Bit, out);
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        out.push(leaf_bool(*self));
    }
}

impl TraceValue for char {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        leaf_def(path, 32, TraceKind::Logic, out);
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        out.push(leaf_bits(*self as u128, 32));
    }
}

impl TraceValue for f32 {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        leaf_def(path, 32, TraceKind::Logic, out);
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        // Raw bits, per spec: the waveform shows the bit pattern.
        out.push(leaf_bits(self.to_bits() as u128, 32));
    }
}

impl TraceValue for f64 {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        leaf_def(path, 64, TraceKind::Logic, out);
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        out.push(leaf_bits(self.to_bits() as u128, 64));
    }
}

impl TraceValue for () {
    fn trace_describe(_path: &mut Vec<String>, _out: &mut Vec<TraceSignalDef>) {}
    fn trace_sample(&self, _out: &mut Vec<TraceLeaf>) {}
}

impl<const N: usize> TraceValue for Bits<N> {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        leaf_def(path, N as u32, TraceKind::Logic, out);
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        let words = self.__cl_trace_words();
        let mut leaf = Vec::with_capacity(N);
        for i in (0..N).rev() {
            leaf.push(if (words[i / 64] >> (i % 64)) & 1 == 1 { b'1' } else { b'0' });
        }
        out.push(leaf);
    }
}

/// `Const<T>` traces as its inner value: a config leaf (§9.1).
/// Plain (config) fields already dump; a `Const<T>` held in one
/// dumps the same leaves the plain `T` would, with no wrapper
/// segment, so FST/KDB naming is unchanged by the wrapper.
impl<T: TraceValue> TraceValue for crate::Const<T> {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        T::trace_describe(path, out);
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        self.get().trace_sample(out);
    }
}

/// `ProbeVal<T>` contributes no trace leaves, whatever `T`
/// is: probe payload is excluded from FST/KDB signals (spec
/// §1 probe payload), so a payload struct's tag leaf never
/// appears and describe/sample stay in lockstep at zero
/// leaves. (A containing struct still needs
/// `#[derive(ClTrace)]` to flatten at all; without it the
/// whole struct is the opaque raw-image fallback, as for any
/// payload type.)
impl<T: Copy> TraceValue for crate::ProbeVal<T> {
    fn trace_describe(_path: &mut Vec<String>, _out: &mut Vec<TraceSignalDef>) {}
    fn trace_sample(&self, _out: &mut Vec<TraceLeaf>) {}
}

impl<T: TraceValue, const N: usize> TraceValue for [T; N] {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        // Element segment is `name[i]` (GTKWave/Surfer array form):
        // rewrite the last path segment per element.
        let last = path.pop().unwrap_or_default();
        for i in 0..N {
            path.push(format!("{last}[{i}]"));
            T::trace_describe(path, out);
            path.pop();
        }
        path.push(last);
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        for e in self {
            e.trace_sample(out);
        }
    }
}

impl<T: TraceValue> TraceValue for Option<T> {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        path.push("valid".to_string());
        leaf_def(path, 1, TraceKind::Bit, out);
        path.pop();
        path.push("value".to_string());
        T::trace_describe(path, out);
        path.pop();
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        out.push(leaf_bool(self.is_some()));
        match self {
            Some(v) => v.trace_sample(out),
            None => {
                // No stale value in an Option: x-fill the payload leaves.
                let mut defs = Vec::new();
                let mut p = vec!["value".to_string()];
                T::trace_describe(&mut p, &mut defs);
                for d in defs {
                    out.push(leaf_x(d.width));
                }
            }
        }
    }
}

/// Canonical `Option<T>` (frontend stub representation) traces
/// exactly as `Option<T>`: valid bit + value leaves, x-filled
/// when `None`, so FST naming/widths are unchanged by the
/// layout flip.
impl<T: TraceValue> TraceValue for crate::ClOpt<T> {
    fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        path.push("valid".to_string());
        leaf_def(path, 1, TraceKind::Bit, out);
        path.pop();
        path.push("value".to_string());
        T::trace_describe(path, out);
        path.pop();
    }
    fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
        out.push(leaf_bool(self.is_some()));
        match self {
            crate::ClOpt::Some(v) => v.trace_sample(out),
            crate::ClOpt::None => {
                let mut defs = Vec::new();
                let mut p = vec!["value".to_string()];
                T::trace_describe(&mut p, &mut defs);
                for d in defs {
                    out.push(leaf_x(d.width));
                }
            }
        }
    }
}

macro_rules! trace_tuple {
    ($($t:ident $i:tt),*) => {
        impl<$($t: TraceValue),*> TraceValue for ($($t,)*) {
            fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
                $(path.push($i.to_string()); $t::trace_describe(path, out); path.pop();)*
            }
            fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
                $(self.$i.trace_sample(out);)*
            }
        }
    };
}
trace_tuple!(A 0, B 1);
trace_tuple!(A 0, B 1, C 2);
trace_tuple!(A 0, B 1, C 2, D 3);

/// Canonical tuples trace exactly as std tuples (index
/// segments), so FST naming is unchanged by the layout flip.
macro_rules! trace_cl_tuple {
    ($name:ident, $($t:ident $i:tt),*) => {
        impl<$($t: TraceValue),*> TraceValue for crate::$name<$($t),*> {
            fn trace_describe(path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
                $(path.push($i.to_string()); $t::trace_describe(path, out); path.pop();)*
            }
            fn trace_sample(&self, out: &mut Vec<TraceLeaf>) {
                $(self.$i.trace_sample(out);)*
            }
        }
    };
}
trace_cl_tuple!(ClTuple1, A 0);
trace_cl_tuple!(ClTuple2, A 0, B 1);
trace_cl_tuple!(ClTuple3, A 0, B 1, C 2);
trace_cl_tuple!(ClTuple4, A 0, B 1, C 2, D 3);
trace_cl_tuple!(ClTuple5, A 0, B 1, C 2, D 3, E 4);
trace_cl_tuple!(ClTuple6, A 0, B 1, C 2, D 3, E 4, F 5);
trace_cl_tuple!(ClTuple7, A 0, B 1, C 2, D 3, E 4, F 5, G 6);
trace_cl_tuple!(ClTuple8, A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

// ---------- autoref dispatch with opaque fallback ----------
//
// Both dispatch receivers are `&T`: specific impls live on `&T`
// (primitives and containers here, derived types in their own
// crate — `&` is a fundamental type, so those impls are
// orphan-legal), the opaque fallback one autoref level deeper on
// `&&T`. Sample dispatch receives a real value. Describe dispatch
// is type-level and receives a fabricated reference to
// uninitialized storage (see the macro-generated call site);
// describe impls must therefore never dereference `self`.

#[doc(hidden)]
pub trait TraceDescribeDispatch {
    fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>);
}

#[doc(hidden)]
pub trait TraceSampleDispatch {
    fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>);
}

/// Opaque fallback: one signal holding the raw memory image.
/// Zero-sized types contribute no signal.
impl<X> TraceDescribeDispatch for &&X {
    fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        let width = (std::mem::size_of::<X>() * 8) as u32;
        if width > 0 {
            leaf_def(path, width, TraceKind::Logic, out);
        }
    }
}

impl<X> TraceSampleDispatch for &&X {
    fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
        let n = std::mem::size_of::<X>();
        if n == 0 {
            return;
        }
        // Raw memory image, most-significant byte first (on the
        // little-endian hosts this targets, integer-like values read
        // correctly; padding bytes are whatever the value holds).
        let bytes =
            unsafe { std::slice::from_raw_parts(*self as *const X as *const u8, n) };
        let mut leaf = Vec::with_capacity(n * 8);
        for b in bytes.iter().rev() {
            for i in (0..8).rev() {
                leaf.push(if (b >> i) & 1 == 1 { b'1' } else { b'0' });
            }
        }
        out.push(leaf);
    }
}

macro_rules! dispatch_concrete {
    ($($t:ty),*) => {$(
        impl TraceDescribeDispatch for &$t {
            fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
                <$t as TraceValue>::trace_describe(path, out);
            }
        }
        impl TraceSampleDispatch for &$t {
            fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
                self.trace_sample(out);
            }
        }
    )*};
}
dispatch_concrete!(
    bool, char, f32, f64, u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize, ()
);

impl<const N: usize> TraceDescribeDispatch for &Bits<N> {
    fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        <Bits<N> as TraceValue>::trace_describe(path, out);
    }
}
impl<const N: usize> TraceSampleDispatch for &Bits<N> {
    fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
        self.trace_sample(out);
    }
}

impl<T: TraceValue> TraceDescribeDispatch for &crate::Const<T> {
    fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        <crate::Const<T> as TraceValue>::trace_describe(path, out);
    }
}
impl<T: TraceValue> TraceSampleDispatch for &crate::Const<T> {
    fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
        self.trace_sample(out);
    }
}

impl<T: Copy> TraceDescribeDispatch for &crate::ProbeVal<T> {
    fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        <crate::ProbeVal<T> as TraceValue>::trace_describe(path, out);
    }
}
impl<T: Copy> TraceSampleDispatch for &crate::ProbeVal<T> {
    fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
        self.trace_sample(out);
    }
}

impl<T: TraceValue, const N: usize> TraceDescribeDispatch for &[T; N] {
    fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        <[T; N] as TraceValue>::trace_describe(path, out);
    }
}
impl<T: TraceValue, const N: usize> TraceSampleDispatch for &[T; N] {
    fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
        self.trace_sample(out);
    }
}

impl<T: TraceValue> TraceDescribeDispatch for &Option<T> {
    fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        <Option<T> as TraceValue>::trace_describe(path, out);
    }
}
impl<T: TraceValue> TraceSampleDispatch for &Option<T> {
    fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
        self.trace_sample(out);
    }
}

/// Canonical `Option<T>` dispatch (batch 10c): the
/// stub's field/arg types are canonicalized to
/// `ClOpt`, while derive describe tokens name the
/// written `Option<T>` — without these impls describe
/// flattened and sample fell back to one opaque leaf,
/// so sampled leaf counts diverged from described
/// (the Nova FST leaf-count failure). Same for the
/// canonical tuples below.
impl<T: TraceValue> TraceDescribeDispatch for &crate::ClOpt<T> {
    fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
        <crate::ClOpt<T> as TraceValue>::trace_describe(path, out);
    }
}
impl<T: TraceValue> TraceSampleDispatch for &crate::ClOpt<T> {
    fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
        self.trace_sample(out);
    }
}

macro_rules! dispatch_cl_tuple {
    ($name:ident, $($t:ident),*) => {
        impl<$($t: TraceValue),*> TraceDescribeDispatch for &crate::$name<$($t),*> {
            fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
                <crate::$name<$($t),*> as TraceValue>::trace_describe(path, out);
            }
        }
        impl<$($t: TraceValue),*> TraceSampleDispatch for &crate::$name<$($t),*> {
            fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
                self.trace_sample(out);
            }
        }
    };
}
dispatch_cl_tuple!(ClTuple1, A);
dispatch_cl_tuple!(ClTuple2, A, B);
dispatch_cl_tuple!(ClTuple3, A, B, C);
dispatch_cl_tuple!(ClTuple4, A, B, C, D);
dispatch_cl_tuple!(ClTuple5, A, B, C, D, E);
dispatch_cl_tuple!(ClTuple6, A, B, C, D, E, F);
dispatch_cl_tuple!(ClTuple7, A, B, C, D, E, F, G);
dispatch_cl_tuple!(ClTuple8, A, B, C, D, E, F, G, H);

macro_rules! dispatch_tuple {
    ($($t:ident),*) => {
        impl<$($t: TraceValue),*> TraceDescribeDispatch for &($($t,)*) {
            fn trace_describe_dispatch(self, path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>) {
                <($($t,)*) as TraceValue>::trace_describe(path, out);
            }
        }
        impl<$($t: TraceValue),*> TraceSampleDispatch for &($($t,)*) {
            fn trace_sample_dispatch(self, out: &mut Vec<TraceLeaf>) {
                self.trace_sample(out);
            }
        }
    };
}
dispatch_tuple!(A, B);
dispatch_tuple!(A, B, C);
dispatch_tuple!(A, B, C, D);

// ---------- per-field / per-method metadata ----------

/// Trace metadata for one component field, emitted by
/// `#[cl_component]` at registration. Describe and sample must agree
/// on leaf order; both closures capture the component handle.
pub struct FieldTrace {
    /// Field name, for joining trace leaves back to the field's
    /// `FieldInfo` (design snapshot, TODO 4).
    pub name: String,
    /// Field class, same join.
    pub class: FieldClass,
    pub describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    pub sample: Rc<dyn Fn(&mut Vec<TraceLeaf>)>,
}

/// Trace metadata for one callee method's argument/return values,
/// emitted by `#[cl_impl]` into the `MethodRef` and transferred to
/// the bound `Caller` at `bind`. Describe closures receive the
/// method's scope path and push argument-name / `ret` segments.
pub struct MethodTraceMeta<A, R> {
    pub arg_describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    pub ret_describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    pub arg_sample: Rc<dyn Fn(&A, &mut Vec<TraceLeaf>)>,
    pub ret_sample: Rc<dyn Fn(&R, &mut Vec<TraceLeaf>)>,
}

impl<A, R> MethodTraceMeta<A, R> {
    /// No trace leaves (latency accept interface: the response
    /// is not a same-cycle return, so no arg/ret capture).
    pub fn empty() -> Self {
        MethodTraceMeta {
            arg_describe: Rc::new(|_, _| {}),
            ret_describe: Rc::new(|_, _| {}),
            arg_sample: Rc::new(|_, _| {}),
            ret_sample: Rc::new(|_, _| {}),
        }
    }
}

/// Trace metadata for a latency unit's response interface
/// (`resp_valid` / `resp`), attached to the bound caller cell.
#[derive(Clone)]
pub struct LatencyTraceMeta {
    pub resp_valid_describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    pub resp_describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    pub resp_valid_sample: Rc<dyn Fn() -> bool>,
    pub resp_sample: Rc<dyn Fn(&mut Vec<TraceLeaf>)>,
}

/// Last call's captured argument/return leaves for one bound callee
/// method instance, plus the fired-this-cycle strobe. Argument and
/// return leaves hold their last-call values between calls (stale,
/// with `fired` alongside — the pending-payload convention).
#[derive(Default)]
pub struct CallCapture {
    pub arg: Vec<TraceLeaf>,
    pub ret: Vec<TraceLeaf>,
    pub fired: bool,
}

/// Shared trace gate consulted by installed call wrappers. Mirrors
/// `Sim::trace_enable` while a trace is active.
pub type TraceGate = Rc<Cell<bool>>;

// ---------- exclude filter ----------

/// Does `pattern` exclude the dotted signal path `path`?
///
/// A pattern containing `*` is a glob over the whole dotted path
/// (`*` matches any run of characters, including dots and brackets).
/// A pattern without `*` matches the path itself or any path under
/// it as a scope/element prefix: `fetch.imem` excludes
/// `fetch.imem[3].op`, and `execute.regs` excludes `execute.regs[3]`.
pub fn trace_excluded(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|p| {
        if p.contains('*') {
            glob_match(p, path)
        } else {
            path == p
                || path
                    .strip_prefix(p.as_str())
                    .is_some_and(|rest| rest.starts_with('.') || rest.starts_with('['))
        }
    })
}

fn glob_match(pattern: &str, text: &str) -> bool {
    // Iterative glob with backtracking on the last '*'.
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut retry) = (usize::MAX, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            retry = ti;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            retry += 1;
            ti = retry;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// x-filled leaves matching `defs` (initial / stale-none values).
pub fn x_leaves(defs: &[TraceSignalDef]) -> Vec<TraceLeaf> {
    defs.iter().map(|d| leaf_x(d.width)).collect()
}

pub type SharedCapture = Rc<RefCell<CallCapture>>;
