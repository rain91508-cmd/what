//! SV assertion-emission backend (C3 G1) and the shared
//! leaf-binding discipline for refinement (C3 G2).
//!
//! A property leaf binds to exactly one of:
//! - a boundary-state leaf: the ratchet-sv version-signal
//!   table (`Emitted::signals` / `EmittedDesign::signals`)
//!   names its schedule-versioned signals. The leaf value
//!   during tick N is the boundary state at the start of
//!   tick N, which is the end-of-ONCE (`v`) version of
//!   cycle N-1 — so state leaves are *registered* bindings:
//!   the monitor samples the `v`-phase observation port at
//!   the edge ending each cycle and presents it during the
//!   next; at cycle 0 it presents the encoder init constant.
//!   (The `q` register during cycle N is the post-COMMIT
//!   value of tick N, a different value whenever COMMIT
//!   writes the leaf; binding a property leaf to `q` would
//!   silently shift its meaning.)
//! - a callee input leaf `<m>_called`: the fire condition
//!   `<m>_valid && <m>_ready` (combinational).
//! - a callee argument leaf `<m>_arg0<suffix>`: the leaf's
//!   slice of the packed `<m>_arg` port (packed-slice
//!   binding over the emitter's `PortGroup::arg_slices`
//!   table; a scalar argument is the whole port).
//! - a callee return leaf `<m>_ret<suffix>`: its slice of
//!   `<m>_ret`.
//! - a caller-environment ok leaf `<f>_site<k>_ok`:
//!   the caller port group's `<prefix>_ready` input.
//! - a caller return leaf `<f>_site<k>_ret<suffix>`: its
//!   slice of the `<prefix>_ret` input.
//!
//! Packed layout is the emitter's (struct/tuple/option
//! MSB-first in declaration order, array element 0 at the
//! LSB end, enum tag above right-aligned variant payloads);
//! the formal census leaf may be wider than its slice
//! (8-bit enum tag, widened integer fields) and truncates
//! to it. An enum *payload* leaf binds only under its tag,
//! so it refuses by name here (the tag leaf binds); the
//! refinement miter compares payload slices under the tag
//! condition instead.
//!
//! Refused by name: enum payload leaves, composite leaves
//! whose emission carries no slice table (no
//! `expose_versions`), leaves with no version signal and no port
//! (plain config fields, blackbox state), state leaves
//! whose `v` phase or observation port is absent
//! (emission without `expose_versions`), and unknown leaves.
//!
//! The monitor is plain RTL: leaf registers + a history
//! shift register over the property's decision window, a
//! combinational attempt evaluation mirroring the concrete
//! evaluator (`prop::Prop::eval`) exactly, and
//! assert/assume/cover statements under
//! `RATCHET_FORMAL_ASSERT` for yosys/SymbiYosys (the
//! yosys SVA subset is weak); `bad`/`hit`/`attempt_valid`
//! outputs carry the verdict for simulation testbenches.
//! Native SVA emission (`emit_native_sva` /
//! `append_native_sva`, opt-in) is the preferred form for
//! external formal/simulation tools: the same leaf
//! presentation feeding concurrent
//! assert/assume/cover property statements, appended to
//! generated SV via `bind` so the DUT text is unchanged.
//! Attempt t is decided at cycle t+window; `bad` is high
//! during that cycle iff attempt t violates the property.
//! Attempts needing `$past` history before cycle 0 are
//! undecided (`attempt_valid` low), never passes — the
//! evaluator's `None` verdict. `$past(expr, n, enable)`
//! (monitor RTL, 2026-12-29) is exact streaming state,
//! not a history search: each distinct occurrence gets
//! an enabled-sample shift register (the operand is
//! sampled only on ticks where the enable is decided
//! true; an undecided enable tick clears the register,
//! matching the evaluator's scan), presented as a
//! synthetic value+valid leaf pair and history-shifted
//! like any leaf, so attempts at every offset see the
//! value as of their own cycle. Fewer than n enabled
//! ticks (or an undecided sampled operand) is undecided
//! through the three-valued pair, never a pass/fail.

use crate::encode::Encoded;
use crate::prop::{NamedProp, Prop, PropKind, StmtForm};
use crate::smt::{Expr, Sort};
use ratchet_sv::{LeafClass, PortGroup, PortKind, PortSlice, VersionSignal};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundClass {
    State(LeafClass),
    CalleeCalled,
    CalleeArg,
    CalleeRet,
    CallerOk,
    CallerRet,
    /// Read-probe derived leaf: expression expanded inline
    /// over bound boundary-state leaves (the probe itself
    /// is not emitted to SV).
    ProbeDerived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timing {
    /// Expression is the leaf value during the current cycle.
    Comb,
    /// Expression is the end-of-ONCE (`v`) version sampled at
    /// the edge ending the current cycle; the leaf value
    /// during the next cycle. `init` is the cycle-0 value.
    Registered,
}

#[derive(Clone, Debug)]
pub struct BoundLeaf {
    pub leaf: String,
    pub class: BoundClass,
    pub sort: Sort,
    /// Leaf width in bits (Int leaves take the version
    /// signal's width: occupancy is bounded by construction).
    pub width: u32,
    pub timing: Timing,
    /// SV expression at the DUT boundary (observation port or
    /// port-group expression), already width-adjusted to
    /// `width` (zero-extended / truncated).
    pub expr: String,
    /// Cycle-0 leaf value for registered bindings.
    pub init: u128,
    pub uninit: bool,
}

pub fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn width_adjust(expr: &str, from: u32, to: u32) -> String {
    if from == to {
        expr.to_string()
    } else if from < to {
        format!("{{{}'b0, {expr}}}", to - from)
    } else {
        // Mask form: part-select on a compound operand is
        // not accepted by yosys. The masked value equals the
        // truncation; surrounding width bookkeeping stays
        // value-correct (masked high bits are zero).
        let mask = if to >= 128 { u128::MAX } else { (1u128 << to) - 1 };
        format!("({expr} & {from}'h{mask:x})")
    }
}

fn sort_width(sort: Sort) -> Option<u32> {
        match sort {
        Sort::Bool => Some(1),
        Sort::Bv(w) => Some(w),
        Sort::Int | Sort::Data(_) => None,
    }
}


// ===================== packed-slice binding =====================
//
// A composite arg/ret value crosses the SV boundary as one
// packed port; the formal side carries it as census leaves
// keyed by suffix. The emitter's slice table
// (`PortGroup::arg_slices` / `ret_slices`, populated under
// `expose_versions`) says where each leaf sits in the port.
// Packing (environment leaves -> DUT port) and slice
// comparison (DUT port vs computed leaves) are generated
// from that one table; the layout itself is gated
// differentially against simulator field values, so a
// wrong-but-consistent table cannot pass silently.

/// One census leaf of a packed value: suffix, SV expression
/// for its value, and its formal width in bits. The leaf
/// may be wider than its port slice (truncation, e.g. the
/// 8-bit enum tag); narrower refuses by name (the extension
/// sign is not in the census).
#[derive(Clone, Debug)]
pub struct PackedLeaf {
    pub suffix: String,
    pub expr: String,
    pub width: u32,
}

/// Result of packing census leaves into a port expression.
#[derive(Clone, Debug)]
pub struct PackedBinding {
    /// Packed port value, exactly the port width.
    pub expr: String,
    /// Representability assumptions on the environment
    /// leaves (enum tag below the variant count; a
    /// single-variant tag leaf is 0). The environment
    /// supplies CL values, whose tags are in range by
    /// construction; without this the truncated tag bits
    /// would alias an out-of-range census tag onto a
    /// variant the reference does not select.
    pub assumptions: Vec<String>,
}

fn is_simple_ident(expr: &str) -> bool {
    !expr.is_empty()
        && expr
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !expr.chars().next().unwrap().is_ascii_digit()
}

/// Enum payload conditions in a leaf suffix: each
/// `.v<variant>.` segment contributes (tag suffix, variant).
/// A payload leaf is only the packed value while every
/// enclosing tag selects its variant.
fn enum_conditions(suffix: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut rest = suffix;
    let mut base = String::new();
    while let Some(pos) = rest.find(".v") {
        let after = &rest[pos + 2..];
        let digits: usize = after.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 || !after[digits..].starts_with('.') {
            base.push_str(&rest[..pos + 2]);
            rest = &rest[pos + 2..];
            continue;
        }
        let variant: u32 = after[..digits].parse().unwrap();
        out.push((format!("{base}{}.tag", &rest[..pos]), variant));
        base.push_str(&rest[..pos + 2 + digits]);
        rest = &rest[pos + 2 + digits..];
    }
    out
}

/// Option payload conditions in a leaf suffix: each
/// `.value` segment contributes the sibling `.is_some`
/// suffix. A value leaf is only the packed value while
/// every enclosing Option is present; when absent the
/// packed bits are stale (not CL-observable), mirroring
/// the enum payload rule. A struct field spelled `value`
/// has no sibling `is_some` leaf and is not guarded
/// (checked at the use site).
fn option_conditions(suffix: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = suffix;
    let mut base = String::new();
    while let Some(pos) = rest.find(".value") {
        let after = &rest[pos + 6..];
        if after.is_empty() || after.starts_with('.') || after.starts_with('[') {
            out.push(format!("{}{}.is_some", base, &rest[..pos]));
            base.push_str(&rest[..pos + 6]);
            rest = &rest[pos + 6..];
        } else {
            base.push_str(&rest[..pos + 6]);
            rest = &rest[pos + 6..];
        }
    }
    out
}

/// Match census leaves to port slices. Returns matched
/// (slice, leaf) pairs and leaves with no slice (only a
/// single-variant enum tag leaf, which occupies no bits).
fn match_slices<'a>(
    ctx: &str,
    slices: &'a [PortSlice],
    port_width: u32,
    leaves: &'a [PackedLeaf],
) -> Result<(Vec<(&'a PortSlice, &'a PackedLeaf)>, Vec<&'a PackedLeaf>), String> {
    if port_width > 0 && slices.is_empty() {
        return Err(format!(
            "{ctx}: packed port of {port_width} bits has no slice table              (emission without expose_versions; packed-slice binding refused by name)"
        ));
    }
    let mut matched = Vec::new();
    for slice in slices {
        if slice.lo > slice.hi || slice.hi >= port_width.max(1) && port_width > 0 {
            return Err(format!(
                "{ctx}: slice `{}` [{}:{}] outside {port_width}-bit port (refused by name)",
                slice.suffix, slice.hi, slice.lo
            ));
        }
        let leaf = leaves
            .iter()
            .find(|l| l.suffix == slice.suffix)
            .ok_or_else(|| {
                format!(
                    "{ctx}: port slice `{}` has no census leaf (packed-slice binding refused by name)",
                    slice.suffix
                )
            })?;
        if leaf.width < slice.width() {
            return Err(format!(
                "{ctx}: leaf `{}` width {} narrower than its port slice {}                  (extension sign unknown; packed-slice binding refused by name)",
                leaf.suffix,
                leaf.width,
                slice.width()
            ));
        }
        matched.push((slice, leaf));
    }
    let mut unmatched = Vec::new();
    for leaf in leaves {
        if !slices.iter().any(|sl| sl.suffix == leaf.suffix) {
            if leaf.suffix == ".tag" || leaf.suffix.ends_with(".tag") {
                unmatched.push(leaf);
            } else {
                return Err(format!(
                    "{ctx}: census leaf `{}` has no port slice (packed-slice binding refused by name)",
                    leaf.suffix
                ));
            }
        }
    }
    Ok((matched, unmatched))
}

fn tag_leaf<'a>(leaves: &'a [PackedLeaf], suffix: &str) -> Option<&'a PackedLeaf> {
    leaves.iter().find(|l| l.suffix == suffix)
}

/// Pack census leaves into the packed port expression.
/// Leaf expressions must be simple identifiers (input
/// wires); truncation to the slice width is a bit-select.
pub fn pack_leaves(
    ctx: &str,
    slices: &[PortSlice],
    port_width: u32,
    leaves: &[PackedLeaf],
) -> Result<PackedBinding, String> {
    let (matched, unmatched) = match_slices(ctx, slices, port_width, leaves)?;
    let mut assumptions = Vec::new();
    for (slice, leaf) in &matched {
        if slice.enum_variants > 0 {
            assumptions.push(format!(
                "({} < {}'d{})",
                leaf.expr, leaf.width, slice.enum_variants
            ));
        }
    }
    for leaf in &unmatched {
        assumptions.push(format!("({} == {}'d0)", leaf.expr, leaf.width));
    }
    if port_width == 0 {
        return Ok(PackedBinding {
            expr: "1'b0".to_string(),
            assumptions,
        });
    }
    for (_, leaf) in &matched {
        if !is_simple_ident(&leaf.expr) {
            return Err(format!(
                "{ctx}: leaf `{}` expression `{}` is not a simple wire                  (packed-slice binding refused by name)",
                leaf.suffix, leaf.expr
            ));
        }
    }
    let mut sorted = matched.clone();
    sorted.sort_by_key(|(sl, _)| std::cmp::Reverse(sl.hi));
    let overlaps = sorted.windows(2).any(|w| w[1].0.hi >= w[0].0.lo);
    let expr = if !overlaps {
        // Concatenation MSB-first, zero-filled gaps (enum
        // payload padding above a shorter variant).
        let mut parts: Vec<String> = Vec::new();
        let mut next_hi = port_width;
        for (slice, leaf) in &sorted {
            if slice.hi + 1 < next_hi {
                parts.push(format!("{}'b0", next_hi - slice.hi - 1));
            }
            let sw = slice.width();
            if leaf.width == sw {
                parts.push(leaf.expr.clone());
            } else if sw == 1 {
                parts.push(format!("{}[0]", leaf.expr));
            } else {
                parts.push(format!("{}[{}:0]", leaf.expr, sw - 1));
            }
            next_hi = slice.lo;
        }
        if next_hi > 0 {
            parts.push(format!("{next_hi}'b0"));
        }
        if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            format!("{{{}}}", parts.join(", "))
        }
    } else {
        // Overlapping slices are enum variant payloads
        // overlaid right-aligned: select per bit under the
        // tag condition. An overlap with no tag condition
        // is not a shape this binding generates.
        let mut bits: Vec<String> = Vec::new();
        for bit in (0..port_width).rev() {
            let mut terms: Vec<String> = Vec::new();
            for (slice, leaf) in &matched {
                if bit < slice.lo || bit > slice.hi {
                    continue;
                }
                let leaf_bit = format!("{}[{}]", leaf.expr, bit - slice.lo);
                let conds = enum_conditions(&slice.suffix);
                if conds.is_empty() {
                    terms.push(leaf_bit);
                } else {
                    let mut cond_parts = Vec::new();
                    for (tag_suffix, variant) in &conds {
                        let tag = tag_leaf(leaves, tag_suffix).ok_or_else(|| {
                            format!(
                                "{ctx}: enum payload slice `{}` has no tag leaf `{tag_suffix}` (refused by name)",
                                slice.suffix
                            )
                        })?;
                        cond_parts.push(format!(
                            "({} == {}'d{variant})",
                            tag.expr, tag.width
                        ));
                    }
                    terms.push(format!(
                        "({} ? {leaf_bit} : 1'b0)",
                        cond_parts.join(" && ")
                    ));
                }
            }
            match terms.len() {
                0 => bits.push("1'b0".to_string()),
                1 => bits.push(terms.pop().unwrap()),
                _ => {
                    // At most one term may be unconditional.
                    bits.push(format!("({})", terms.join(" | ")));
                }
            }
        }
        format!("{{{}}}", bits.join(", "))
    };
    Ok(PackedBinding { expr, assumptions })
}

/// Correspondence clauses comparing a packed DUT port
/// against computed census leaves, one per slice. Enum
/// payload slices compare only under their tag condition
/// (inactive payload bits carry the active variant) and
/// Option value slices only while the sibling `is_some`
/// leaf is set (absent-Option bits are stale); padding
/// bits above a shorter variant are unchecked (not
/// CL-observable). A single-variant tag leaf, which has
/// no slice, must be 0.
pub fn slice_compare_clauses(
    ctx: &str,
    port_expr: &str,
    slices: &[PortSlice],
    port_width: u32,
    leaves: &[PackedLeaf],
) -> Result<Vec<String>, String> {
    let (matched, unmatched) = match_slices(ctx, slices, port_width, leaves)?;
    let mut clauses = Vec::new();
    for (slice, leaf) in &matched {
        let port_slice = if slice.lo == 0 && slice.hi + 1 == port_width {
            port_expr.to_string()
        } else if slice.hi == slice.lo {
            format!("{port_expr}[{}]", slice.hi)
        } else {
            format!("{port_expr}[{}:{}]", slice.hi, slice.lo)
        };
        let eq = format!(
            "({port_slice} == {})",
            width_adjust(&leaf.expr, leaf.width, slice.width())
        );
        let conds = enum_conditions(&slice.suffix);
        let mut guards = Vec::new();
        for (tag_suffix, variant) in &conds {
            let tag = tag_leaf(leaves, tag_suffix).ok_or_else(|| {
                format!(
                    "{ctx}: enum payload slice `{}` has no tag leaf `{tag_suffix}` (refused by name)",
                    slice.suffix
                )
            })?;
            guards.push(format!("({} != {}'d{variant})", tag.expr, tag.width));
        }
        for is_some_suffix in option_conditions(&slice.suffix) {
            // Guard only when the sibling is_some leaf is
            // part of this port's leaf set (a struct field
            // spelled `value` has none and compares plainly).
            if let Some(is_some) = leaves.iter().find(|l| l.suffix == is_some_suffix) {
                guards.push(format!("({} == 1'b0)", is_some.expr));
            }
        }
        if guards.is_empty() {
            clauses.push(eq);
        } else {
            clauses.push(format!("({} || {eq})", guards.join(" || ")));
        }
    }
    for leaf in &unmatched {
        clauses.push(format!("({} == {}'d0)", leaf.expr, leaf.width));
    }
    Ok(clauses)
}

/// The slice expression for one leaf of a packed port, for
/// property-leaf binding. Enum payload leaves refuse by
/// name (exact only under their tag); a single-variant tag
/// leaf binds to constant 0.
pub fn packed_leaf_expr(
    ctx: &str,
    port_expr: &str,
    slices: &[PortSlice],
    port_width: u32,
    suffix: &str,
    leaf_width: u32,
) -> Result<String, String> {
    if !enum_conditions(suffix).is_empty() {
        return Err(format!(
            "{ctx}: enum payload leaf `{suffix}` is exact only under its tag              (packed-slice binding refused by name)"
        ));
    }
    if port_width > 0 && slices.is_empty() {
        return Err(format!(
            "{ctx}: packed port of {port_width} bits has no slice table              (emission without expose_versions; packed-slice binding refused by name)"
        ));
    }
    match slices.iter().find(|sl| sl.suffix == suffix) {
        Some(slice) => {
            if leaf_width < slice.width() {
                return Err(format!(
                    "{ctx}: leaf `{suffix}` width {leaf_width} narrower than its port slice {}                      (extension sign unknown; packed-slice binding refused by name)",
                    slice.width()
                ));
            }
            let port_slice = if slice.lo == 0 && slice.hi + 1 == port_width {
                port_expr.to_string()
            } else if slice.hi == slice.lo {
                format!("{port_expr}[{}]", slice.hi)
            } else {
                format!("{port_expr}[{}:{}]", slice.hi, slice.lo)
            };
            Ok(width_adjust(&port_slice, slice.width(), leaf_width))
        }
        None => {
            if suffix == ".tag" || suffix.ends_with(".tag") {
                Ok(format!("{leaf_width}'d0"))
            } else {
                Err(format!(
                    "{ctx}: leaf `{suffix}` has no port slice (packed-slice binding refused by name)"
                ))
            }
        }
    }
}

/// Bind one property leaf to its SV expression. `signals` and
/// `ports` come from an `expose_versions` emission of the
/// same specialization the encoder ran at.
pub fn bind_leaf(
    enc: &Encoded,
    signals: &[VersionSignal],
    ports: &[PortGroup],
    leaf: &str,
) -> Result<BoundLeaf, String> {
    let ts = &enc.ts;
    // rw probe: no derived leaf, refuse by name.
    if enc.probe_layers.iter().any(|p| p.rw && p.field == leaf) {
        return Err(format!(
            "rw probe `{leaf}` has no derived leaf (force/release is a testbench action): it cannot be read in an assertion/contract (refused by name; read probes only)"
        ));
    }
    let leaf_expr = ts.leaves.get(leaf).ok_or_else(|| {
        format!(
            "property leaf `{leaf}` is not in the census of {} (refused by name)",
            ts.name
        )
    })?;
    let sort = leaf_expr.sort();
    // Tier 2 ghost state has no SV counterpart: binding a
    // ghost leaf to the SV path refuses by name (ghost is
    // formal-only history, excluded from emission).
    if enc.ghost_leaves.iter().any(|g| g == leaf) {
        return Err(format!(
            "ghost leaf `{leaf}` has no SV binding (Tier 2 ghost state): ghost state is formal-only history, excluded from SV emission/monitor/refinement (refused by name)"
        ));
    }
    // Read-probe derived leaf: expand the probe expression
    // inline over its boundary-state leaves. Each variable
    // binds Registered (end-of-ONCE version), so the
    // registered probe leaf at cycle t is the expression
    // over boundary state at t; init evaluates it at the
    // encoder init state.
    if enc.probe_leaves.iter().any(|p| p == leaf) {
        let width = sort_width(sort).ok_or_else(|| {
            format!("probe leaf `{leaf}`: Int-sorted probe type has no SV width (refused by name)")
        })?;
        let mut fv = std::collections::BTreeMap::new();
        leaf_expr.free_vars(&mut fv);
        let mut bound: std::collections::BTreeMap<String, BoundLeaf> =
            std::collections::BTreeMap::new();
        for var in fv.keys() {
            let b = bind_leaf(enc, signals, ports, var)?;
            if b.timing != Timing::Registered {
                return Err(format!(
                    "probe leaf `{leaf}`: variable `{var}` binds combinationally, not boundary state (refused by name; probe expression over state only for SV expansion)"
                ));
            }
            bound.insert(var.clone(), b);
        }
        let (expr, w) = expr_to_sv(
            leaf_expr,
            &|name, _sort| {
                bound
                    .get(name)
                    .map(|b| (b.expr.clone(), b.width))
                    .ok_or_else(|| {
                        format!("probe leaf `{leaf}`: unbound variable `{name}`")
                    })
            },
            Some(width),
        )?;
        let init_env: std::collections::BTreeMap<String, u128> = ts
            .init
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&std::collections::BTreeMap::new())))
            .collect();
        return Ok(BoundLeaf {
            leaf: leaf.to_string(),
            class: BoundClass::ProbeDerived,
            sort,
            width,
            timing: Timing::Registered,
            expr: width_adjust(&expr, w, width),
            init: leaf_expr.eval(&init_env),
            uninit: false,
        });
    }
    // Boundary-state leaf: version-signal table.
    if let Some(sig) = signals.iter().find(|s| s.leaf == leaf) {
        let v = sig.v.as_ref().ok_or_else(|| {
            format!(
                "leaf `{leaf}` (class {:?}) has no end-of-ONCE version signal (refused by name)",
                sig.class
            )
        })?;
        let obs = v.obs.as_ref().ok_or_else(|| {
            format!(
                "leaf `{leaf}`: emission without expose_versions has no observation port (refused by name)"
            )
        })?;
        let width = sort_width(sort).unwrap_or(v.width);
        let init = ts
            .init
            .iter()
            .find(|(n, _)| n == leaf)
            .map(|(_, e)| e.eval(&BTreeMap::new()))
            .unwrap_or(0);
        return Ok(BoundLeaf {
            leaf: leaf.to_string(),
            class: BoundClass::State(sig.class),
            sort,
            width,
            timing: Timing::Registered,
            expr: width_adjust(obs, v.width, width),
            init,
            uninit: sig.uninit,
        });
    }
    // Callee called / arg / ret leaves.
    if let Some(prefix) = leaf.strip_suffix("_called") {
        if ports
            .iter()
            .any(|g| g.kind == PortKind::Callee && g.prefix == prefix)
        {
            return Ok(BoundLeaf {
                leaf: leaf.to_string(),
                class: BoundClass::CalleeCalled,
                sort,
                width: 1,
                timing: Timing::Comb,
                expr: format!("({prefix}_valid && {prefix}_ready)"),
                init: 0,
                uninit: false,
            });
        }
    }
    // Callee argument leaves: `<prefix>_arg<k><suffix>`.
    // A multi-argument callee packs its arguments as a
    // tuple, so the slice suffix carries the argument
    // index (`.<k><suffix>`); a single argument's slice
    // suffix is the leaf suffix itself.
    for g in ports.iter().filter(|g| g.kind == PortKind::Callee) {
        if let Some(rest) = leaf.strip_prefix(&format!("{}_arg", g.prefix)) {
            let digits: usize = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits > 0 {
                let k: usize = rest[..digits].parse().unwrap();
                let suffix = &rest[digits..];
                if suffix.is_empty() || suffix.starts_with('.') || suffix.starts_with('[') {
                    let width = sort_width(sort).ok_or_else(|| {
                        format!("leaf `{leaf}`: Int-sorted argument leaf (refused by name)")
                    })?;
                    let indexed = format!(".{k}{suffix}");
                    let slice_suffix =
                        if g.arg_slices.iter().any(|sl| sl.suffix == suffix) {
                            suffix.to_string()
                        } else {
                            indexed
                        };
                    let expr = packed_leaf_expr(
                        &format!("leaf `{leaf}`"),
                        &format!("{}_arg", g.prefix),
                        &g.arg_slices,
                        g.arg_width,
                        &slice_suffix,
                        width,
                    )?;
                    return Ok(BoundLeaf {
                        leaf: leaf.to_string(),
                        class: BoundClass::CalleeArg,
                        sort,
                        width,
                        timing: Timing::Comb,
                        expr,
                        init: 0,
                        uninit: false,
                    });
                }
            }
        }
    }
    // Callee return leaves: `<prefix>_ret<suffix>`.
    for g in ports.iter().filter(|g| g.kind == PortKind::Callee) {
        if let Some(suffix) = leaf.strip_prefix(&format!("{}_ret", g.prefix)) {
            if suffix.is_empty() || suffix.starts_with('.') || suffix.starts_with('[') {
                let width = sort_width(sort).ok_or_else(|| {
                    format!("leaf `{leaf}`: Int-sorted return leaf (refused by name)")
                })?;
                let expr = packed_leaf_expr(
                    &format!("leaf `{leaf}`"),
                    &format!("{}_ret", g.prefix),
                    &g.ret_slices,
                    g.ret_width,
                    suffix,
                    width,
                )?;
                return Ok(BoundLeaf {
                    leaf: leaf.to_string(),
                    class: BoundClass::CalleeRet,
                    sort,
                    width,
                    timing: Timing::Comb,
                    expr,
                    init: 0,
                    uninit: false,
                });
            }
        }
    }
    // Caller-environment leaves: `<field>_site<k>_ok`,
    // `<field>[<i>]_site<k>_ok`, and `_ret<suffix>` forms.
    if let Some((field_part, site_rest)) = leaf.rsplit_once("_site") {
        let digits: usize = site_rest
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if digits > 0 {
            if let Ok(site) = site_rest[..digits].parse::<usize>() {
                let tail = &site_rest[digits..];
                let parsed = if tail == "_ok" {
                    Some((BoundClass::CallerOk, ""))
                } else if let Some(suffix) = tail.strip_prefix("_ret") {
                    if suffix.is_empty()
                        || suffix.starts_with('.')
                        || suffix.starts_with('[')
                    {
                        Some((BoundClass::CallerRet, suffix))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((class, suffix)) = parsed {
                    let (field, elem) = match field_part.split_once('[') {
                        Some((f, rest)) => {
                            let i: usize = rest
                                .trim_end_matches(']')
                                .parse()
                                .map_err(|_| format!("leaf `{leaf}`: bad caller element"))?;
                            (f.to_string(), Some(i))
                        }
                        None => (field_part.to_string(), None),
                    };
                    let groups: Vec<&PortGroup> = ports
                        .iter()
                        .filter(|g| {
                            g.kind == PortKind::Caller
                                && g.name == field
                                && g.caller_index == elem
                        })
                        .collect();
                    let group = groups
                        .iter()
                        .find(|g| g.site_index == Some(site))
                        .or_else(|| {
                            if groups.len() == 1 && site == 0 {
                                groups.first()
                            } else {
                                None
                            }
                        })
                        .ok_or_else(|| {
                            format!(
                                "leaf `{leaf}`: no caller port group for field `{field}` site {site} (refused by name)"
                            )
                        })?;
                    let width = sort_width(sort).ok_or_else(|| {
                        format!("leaf `{leaf}`: Int-sorted caller leaf (refused by name)")
                    })?;
                    let expr = match class {
                        BoundClass::CallerOk => format!("{}_ready", group.prefix),
                        _ => packed_leaf_expr(
                            &format!("leaf `{leaf}`"),
                            &format!("{}_ret", group.prefix),
                            &group.ret_slices,
                            group.ret_width,
                            suffix,
                            width,
                        )?,
                    };
                    return Ok(BoundLeaf {
                        leaf: leaf.to_string(),
                        class,
                        sort,
                        width,
                        timing: Timing::Comb,
                        expr,
                        init: 0,
                        uninit: false,
                    });
                }
            }
        }
    }
    Err(format!(
        "leaf `{leaf}` of {} has no version signal and no port binding (plain config / blackbox / forwarded shape; refused by name)",
        ts.name
    ))
}

/// Bind every leaf of a property.
pub fn bind_prop(
    enc: &Encoded,
    signals: &[VersionSignal],
    ports: &[PortGroup],
    prop: &Prop,
) -> Result<Vec<BoundLeaf>, String> {
    let mut leaves = std::collections::BTreeSet::new();
    prop.leaves(&mut leaves);
    leaves
        .iter()
        .map(|leaf| bind_leaf(enc, signals, ports, leaf))
        .collect()
}

/// Bind every leaf of a named statement, including
/// action format arguments and if/case guards.
pub fn bind_named_prop(
    enc: &Encoded,
    signals: &[VersionSignal],
    ports: &[PortGroup],
    named: &NamedProp,
) -> Result<Vec<BoundLeaf>, String> {
    let mut leaves = std::collections::BTreeSet::new();
    named.leaves(&mut leaves);
    leaves
        .iter()
        .map(|leaf| bind_leaf(enc, signals, ports, leaf))
        .collect()
}

/// One action statement as SV, format arguments bound
/// to leaf expressions at the deciding cycle. `base`
/// is the attempt-relative deciding offset (monitor:
/// window; native: 0, `$past` spells history).
fn action_stmt_sv(
    stmt: &crate::prop::ActionStmt,
    by_leaf: &BTreeMap<&str, &BoundLeaf>,
    leaf_expr: &dyn Fn(&str, i64) -> Result<String, String>,
    base: i64,
    native: bool,
    guard_text: Option<String>,
) -> Result<String, String> {
    use crate::prop::ActionArg;
    let mut parts: Vec<String> = Vec::new();
    if let Some(f) = stmt.finish {
        parts.push(f.to_string());
    }
    if let Some(message) = &stmt.message {
        parts.push(format!(
            "\"{}\"",
            message.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    for arg in &stmt.args {
        parts.push(match arg {
            ActionArg::Expr(e) => {
                arith_expr_sv(e, by_leaf, leaf_expr, None, base, native)?
                    .0
            }
            ActionArg::String(text) => format!(
                "\"{}\"",
                text.replace('\\', "\\\\").replace('"', "\\\"")
            ),
            ActionArg::Time => {
                if native {
                    "$time".to_string()
                } else {
                    "cycle_count".to_string()
                }
            }
            ActionArg::Realtime => {
                if native {
                    "$realtime".to_string()
                } else {
                    "cycle_count".to_string()
                }
            }
        });
    }
    let call = format!("{}({})", stmt.severity.name(), parts.join(", "));
    Ok(match guard_text {
        Some(guard) => format!("if ({guard}) {call}"),
        None => call,
    })
}

/// Leaf comparison SV expression, unsigned, mirroring the
/// SMT monitor compiler (the concrete evaluator casts to
/// i128; they agree below 2^127).
fn leaf_cmp_expr(
    op: &str,
    value: i128,
    v: &str,
    width: u32,
) -> Result<String, String> {
    if value < 0 {
        match op {
            "==" | "<" | "<=" => Ok("1'b0".to_string()),
            "!=" | ">" | ">=" => Ok("1'b1".to_string()),
            _ => Err(format!("leaf op {op}")),
        }
    } else if width < 128 && (value as u128) >= (1u128 << width) {
        match op {
            "==" | ">" | ">=" => Ok("1'b0".to_string()),
            "!=" | "<" | "<=" => Ok("1'b1".to_string()),
            _ => Err(format!("leaf op {op}")),
        }
    } else {
        Ok(format!("({v} {op} {})", lit(value as u128, width)))
    }
}

/// Arithmetic comparison SV expression (Tier 2): SV
/// arithmetic truncates like Rust; signed context
/// (value-spec return type / cast) spells $signed so
/// division/remainder and comparisons take the signed
/// reading. `leaf_expr` resolves a census leaf to its SV
/// expression at the relevant cycle.
/// Arithmetic expression SV text: (text, width, signed).
/// `leaf_expr` resolves a census leaf at an
/// attempt-relative offset; the native-SVA caller
/// ignores the offset and `Past` spells `$past(.., n)`
/// instead (native=true).
fn arith_expr_sv(
        e: &crate::prop::PropExpr,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
        leaf_expr: &dyn Fn(&str, i64) -> Result<String, String>,
        ctx: Option<(bool, u32)>,
        off: i64,
        native: bool,
    ) -> Result<(String, u32, bool), String> {
        use crate::prop::PropExpr;
        match e {
            PropExpr::Leaf(name) => {
                let b = by_leaf.get(name.as_str()).ok_or_else(|| {
                    format!("leaf `{name}` has no binding (refused by name)")
                })?;
                // Census leaves are unsigned (binding
                // widths); signedness enters through
                // casts/sized literals, not the context.
                Ok((leaf_expr(name, off)?, b.width, false))
            }
            PropExpr::CountOnes(inner) => {
                // $countones(expr) is exact in both
                // routes: the monitor evaluates the
                // operand at the attempt-relative offset,
                // native SVA on sampled values. The
                // operand is self-determined (bound form
                // wraps it in its Typed width).
                let (x, _, _) =
                    arith_expr_sv(inner, by_leaf, leaf_expr, None, off, native)?;
                Ok((
                    format!("$countones({x})"),
                    ctx.map(|(_, w)| w).unwrap_or(32),
                    false,
                ))
            }
            PropExpr::Const(v) => {
                let w = ctx.map(|(_, w)| w).unwrap_or(64);
                Ok((lit(*v as u128, w), w, ctx.map(|(s, _)| s).unwrap_or(false)))
            }
            PropExpr::Neg(inner) => {
                let (x, w, signed) =
                    arith_expr_sv(inner, by_leaf, leaf_expr, ctx, off, native)?;
                // Negation at the context width: resize
                // the operand first.
                let (x, w) = match ctx {
                    Some((cs, cw)) if cw > w => (
                        if cs {
                            format!("{cw}'($signed({x}))")
                        } else {
                            format!("{cw}'($unsigned({x}))")
                        },
                        cw,
                    ),
                    _ => (x, w),
                };
                Ok((format!("(-{x})"), w, signed))
            }
            PropExpr::Typed(inner, signed, w) => {
                let (x, xw, xsigned) = arith_expr_sv(inner, by_leaf, leaf_expr, Some((*signed, *w)), off, native)?;
                let text = if xw < *w {
                    // Widening cast extends per the
                    // operand's signedness, not the
                    // result type: an unsigned leaf cast
                    // to a signed type zero-extends.
                    if xsigned {
                        format!("{w}'($signed({x}))")
                    } else {
                        format!("{w}'($unsigned({x}))")
                    }
                } else if xw != *w {
                    format!("{w}'({x})")
                } else {
                    x
                };
                Ok((text, *w, *signed))
            }
            PropExpr::SizedConst(v, w, signed) => {
                let mask = if *w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                let text = if *signed {
                    format!("{w}'sh{:x}", (*v as u128) & mask)
                } else {
                    lit(*v as u128, *w)
                };
                Ok((text, *w, *signed))
            }
            PropExpr::BitNot(inner) => {
                let (x, w, signed) = arith_expr_sv(inner, by_leaf, leaf_expr, ctx, off, native)?;
                // Bitwise not at the context width:
                // resize the operand first, then invert
                // (a cast around ~x would zero-extend
                // the narrow inversion).
                let text = match ctx {
                    Some((cs, cw)) if cw > w => {
                        if cs {
                            format!("(~{cw}'($signed({x})))")
                        } else {
                            format!("(~{cw}'($unsigned({x})))")
                        }
                    }
                    Some((_, cw)) if cw < w => format!("{cw}'(~{x})"),
                    _ => format!("(~{x})"),
                };
                Ok((text, ctx.map(|(_, cw)| cw).unwrap_or(w), signed))
            }
            PropExpr::Reduce(op, inner) => {
                let (x, _, _) = arith_expr_sv(inner, by_leaf, leaf_expr, None, off, native)?;
                Ok((format!("({op}{x})"), 1, false))
            }
            PropExpr::Ternary(c, a, b) => {
                fn bool_text(
                    prop: &Prop,
                    by_leaf: &BTreeMap<&str, &BoundLeaf>,
                    leaf_expr: &dyn Fn(&str, i64) -> Result<String, String>,
                    off: i64,
                    native: bool,
                ) -> Result<String, String> {
                    Ok(match prop {
                        Prop::Leaf { name, op, value } => {
                            let bound = by_leaf.get(name.as_str()).ok_or_else(|| {
                                format!(
                                    "leaf `{name}` has no binding (refused by name)"
                                )
                            })?;
                            leaf_cmp_expr(
                                op,
                                *value,
                                &format!("({})", leaf_expr(name, off)?),
                                bound.width,
                            )?
                        }
                        Prop::ArithCmp { lhs, op, rhs } => {
                            arith_cmp_expr(lhs, op, rhs, by_leaf, leaf_expr, off, native)?
                        }
                        Prop::Not(p) => {
                            format!("(!{})", bool_text(p, by_leaf, leaf_expr, off, native)?)
                        }
                        Prop::And(v) => {
                            let parts: Result<Vec<_>, _> = v
                                .iter()
                                .map(|p| bool_text(p, by_leaf, leaf_expr, off, native))
                                .collect();
                            format!("({})", parts?.join(" && "))
                        }
                        Prop::Or(v) => {
                            let parts: Result<Vec<_>, _> = v
                                .iter()
                                .map(|p| bool_text(p, by_leaf, leaf_expr, off, native))
                                .collect();
                            format!("({})", parts?.join(" || "))
                        }
                        Prop::Implies(a, b) => format!(
                            "(!{} || {})",
                            bool_text(a, by_leaf, leaf_expr, off, native)?,
                            bool_text(b, by_leaf, leaf_expr, off, native)?
                        ),
                        Prop::Iff(a, b) => format!(
                            "({} == {})",
                            bool_text(a, by_leaf, leaf_expr, off, native)?,
                            bool_text(b, by_leaf, leaf_expr, off, native)?
                        ),
                        _ => {
                            return Err(
                                "ternary ?: condition is not a boolean expression (named refusal; temporal/liveness/sampled-value condition)"
                                    .to_string(),
                            )
                        }
                    })
                }
                let cond = bool_text(c, by_leaf, leaf_expr, off, native)?;
                let (x, wx, sx) = arith_expr_sv(a, by_leaf, leaf_expr, ctx, off, native)?;
                let (y, wy, sy) = arith_expr_sv(b, by_leaf, leaf_expr, ctx, off, native)?;
                Ok((
                    format!("({cond} ? {x} : {y})"),
                    wx.max(wy),
                    sx && sy,
                ))
            }
            PropExpr::Select(base, lo, width) => {
                if *width == 0 || *width > 128 {
                    return Err(format!(
                        "select width {width} outside 1..=128 (named refusal)"
                    ));
                }
                let (x, _, _) = arith_expr_sv(base, by_leaf, leaf_expr, None, off, native)?;
                let (lo_text, _, _) = arith_expr_sv(lo, by_leaf, leaf_expr, None, off, native)?;
                let mask = if *width >= 128 {
                    u128::MAX
                } else {
                    (1u128 << width) - 1
                };
                Ok((
                    format!(
                        "((($signed({lo_text}) < 0) ? ($unsigned({x}) << $unsigned(-({lo_text}))) : ($unsigned({x}) >> $unsigned({lo_text}))) & {})",
                        lit(mask, *width)
                    ),
                    *width,
                    false,
                ))
            }
            PropExpr::PastEnabled(inner, n, en) => {
                if native {
                    let (x, w, signed) =
                        arith_expr_sv(inner, by_leaf, leaf_expr, ctx, off, native)?;
                    let en_text = sva_bool_expr(en, by_leaf)?.ok_or_else(|| {
                        "native SVA: $past enable is not a boolean expression (named refusal)".to_string()
                    })?;
                    Ok((format!("$past({x}, {n}, {en_text})"), w, signed))
                } else {
                    Err("monitor: $past(expr, n, enable) gating expression has unbounded history search in streaming RTL (refused by name; SMT compilation, evaluator and native SVA are exact)".into())
                }
            }
            PropExpr::Past(inner, n) => {
                if native {
                    let (x, w, signed) =
                        arith_expr_sv(inner, by_leaf, leaf_expr, ctx, off, native)?;
                    Ok((format!("$past({x}, {n})"), w, signed))
                } else {
                    arith_expr_sv(inner, by_leaf, leaf_expr, ctx, off - *n as i64, native)
                }
            }
            PropExpr::Concat(v) => {
                if v.is_empty() {
                    return Err(
                        "empty concatenation {} (named refusal)".to_string()
                    );
                }
                // Operand width at the binding, mirroring
                // the SMT compiler's bound_width.
                fn bound_width(
                    e: &PropExpr,
                    by_leaf: &BTreeMap<&str, &BoundLeaf>,
                ) -> Result<u32, String> {
                    if let Some(w) = e.static_width() {
                        return Ok(w);
                    }
                    match e {
                        PropExpr::Leaf(name) => by_leaf
                            .get(name.as_str())
                            .map(|b| b.width)
                            .ok_or_else(|| {
                                format!(
                                    "leaf `{name}` has no binding (refused by name)"
                                )
                            }),
                        PropExpr::Const(_) => Err(
                            "unsized constant operand in concatenation {..} (IEEE requires sized operands; spell a sized literal; named refusal)"
                                .to_string(),
                        ),
                        PropExpr::Neg(x)
                        | PropExpr::BitNot(x)
                        | PropExpr::Past(x, _)
                        | PropExpr::PastEnabled(x, ..) => {
                            bound_width(x, by_leaf)
                        }
                        PropExpr::Ternary(_, a, b)
                        | PropExpr::Bin(_, a, b)
                            if !matches!(
                                e,
                                PropExpr::Bin("<<" | ">>" | ">>>", ..)
                            ) =>
                        {
                            match (bound_width(a, by_leaf), bound_width(b, by_leaf)) {
                                (Ok(x), Ok(y)) => Ok(x.max(y)),
                                (Ok(x), Err(_)) => Ok(x),
                                (Err(_), Ok(y)) => Ok(y),
                                (Err(e), _) => Err(e),
                            }
                        }
                        PropExpr::Bin(_, a, _) => bound_width(a, by_leaf),
                        PropExpr::Concat(inner)
                        | PropExpr::StreamConcat(_, _, inner) => {
                            let mut total = 0u32;
                            for operand in inner {
                                total += bound_width(operand, by_leaf)?;
                            }
                            Ok(total)
                        }
                        other => other.static_width().ok_or_else(|| {
                            "concatenation operand has no known width (named refusal)"
                                .to_string()
                        }),
                    }
                }
                let mut parts = Vec::new();
                let mut total = 0u32;
                for operand in v {
                    let w = bound_width(operand, by_leaf)?;
                    if w == 0 || total + w > 128 {
                        return Err(format!(
                            "concatenation width {} exceeds 128 (named refusal)",
                            total + w
                        ));
                    }
                    let (x, xw, _) = arith_expr_sv(
                        operand,
                        by_leaf,
                        leaf_expr,
                        Some((false, w)),
                        off,
                        native,
                    )?;
                    // Resize to the operand width: a cast
                    // truncates a wider mathematical form
                    // (shift amount wider than the lhs) and
                    // zero-extends a narrower one, matching
                    // the SMT extract/zext.
                    let x = if xw != w {
                        format!("{w}'({x})")
                    } else {
                        x
                    };
                    parts.push(x);
                    total += w;
                }
                Ok((format!("({{{}}})", parts.join(", ")), total, false))
            }
            PropExpr::StreamConcat(reverse, slice, v) => {
                if *slice == 0 || *slice > 128 {
                    return Err(format!(
                        "streaming concatenation slice size {slice} outside 1..=128 (named refusal)"
                    ));
                }
                let (text, total, _) = arith_expr_sv(
                    &PropExpr::Concat(v.clone()),
                    by_leaf,
                    leaf_expr,
                    None,
                    off,
                    native,
                )?;
                if native {
                    // Spell the IEEE streaming form over
                    // the resized operand list. A size
                    // cast is required: streaming
                    // concatenation in an implicitly cast
                    // context (comparison operand) is
                    // illegal (IEEE 1800 11.4.14,
                    // Verilator-checked).
                    let inner = text
                        .strip_prefix('(')
                        .and_then(|t| t.strip_suffix(')'))
                        .unwrap_or(&text);
                    let op = if *reverse { "<<" } else { ">>" };
                    Ok((
                        format!("({total}'({{{op}{slice}{inner}}}))"),
                        total,
                        false,
                    ))
                } else if !*reverse {
                    Ok((text, total, false))
                } else {
                    // Monitor expansion: slice blocks
                    // from the right, low block first.
                    let mut parts = Vec::new();
                    let mut lo = 0u32;
                    while lo < total {
                        let w = (*slice).min(total - lo);
                        let mask = if w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << w) - 1
                        };
                        parts.push(format!(
                            "{w}'(({text} >> {lo}) & {})",
                            lit(mask, w)
                        ));
                        lo += w;
                    }
                    Ok((
                        format!("({{{}}})", parts.join(", ")),
                        total,
                        false,
                    ))
                }
            }
            PropExpr::Bin(bop, a, b) => {
                let (x, wx, sx) = arith_expr_sv(a, by_leaf, leaf_expr, ctx, off, native)?;
                let (y, wy, sy) = arith_expr_sv(b, by_leaf, leaf_expr, ctx, off, native)?;
                // IEEE signedness: signed only when every
                // operand is signed (shift: the left
                // operand alone); one unsigned operand
                // zero-extends both.
                let signed = if matches!(*bop, "<<" | ">>" | ">>>") {
                    sx
                } else {
                    sx && sy
                };
                let (x, y) = if signed {
                    (format!("$signed({x})"), format!("$signed({y})"))
                } else {
                    (x, y)
                };
                // Resize operands to the context width,
                // matching the SMT compiler: at a binding
                // that is the IEEE sizing width, so
                // results truncate there; unbound forms
                // widen to 128.
                let target = ctx
                    .map(|(_, w)| w)
                    .unwrap_or(128)
                    .max(wx)
                    .max(wy);
                let x = format!("{target}'({x})");
                let y = format!("{target}'({y})");
                Ok((format!("({x} {bop} {y})"), target, signed))
            }
        }
    }
fn arith_cmp_expr(
    lhs: &crate::prop::PropExpr,
    op: &str,
    rhs: &crate::prop::PropExpr,
    by_leaf: &BTreeMap<&str, &BoundLeaf>,
    // Leaf expression at attempt-relative offset; the
    // native-SVA caller ignores the offset and `Past`
    // spells `$past(.., n)` instead (native=true).
    leaf_expr: &dyn Fn(&str, i64) -> Result<String, String>,
    base: i64,
    native: bool,
) -> Result<String, String> {
    let (x, _, sx) = arith_expr_sv(lhs, by_leaf, leaf_expr, None, base, native)?;
    let (y, _, sy) = arith_expr_sv(rhs, by_leaf, leaf_expr, None, base, native)?;
    let (x, y) = if sx && sy {
        (format!("$signed({x})"), format!("$signed({y})"))
    } else {
        (x, y)
    };
    Ok(format!("({x} {op} {y})"))
}

// ===================== monitor emission =====================

pub struct Monitor {
    pub sv: String,
    pub module: String,
    /// Decision window: attempt t is decided at cycle t+window.
    pub window: u32,
    /// `$past` depth: attempts before cycle `past` are undecided.
    pub past: u32,
    pub bindings: Vec<BoundLeaf>,
}

fn past_depth(prop: &Prop) -> u32 {
    match prop {
        Prop::Leaf { .. } => 0,
        Prop::ArithCmp { lhs, rhs, .. } => {
            lhs.past_depth().max(rhs.past_depth())
        }
        Prop::SysFn(kind, e) => {
            let own = if kind.needs_history() { 1 } else { 0 };
            own + e.past_depth()
        }
        Prop::Past(p) => 1 + past_depth(p),
        // Enabled search is unbounded; no fixed cycle
        // guard can disable undecided attempts (native
        // $past returns x there in a 4-state tool --
        // named boundary; monitor refuses by name).
        Prop::PastEnabled(p, _, en) => {
            past_depth(p).max(past_depth(en))
        }
        // .triggered inspects match starts up to
        // window(seq) cycles back, plus the sequence's
        // own history at the earliest start.
        Prop::Triggered(p) => p.window().unwrap_or(0) + past_depth(p),
        Prop::Not(p)
        | Prop::Next(p)
        | Prop::Delay(_, p)
        | Prop::DelayRange(_, _, p)
        | Prop::Eventually(_, p)
        | Prop::Always(p)
        | Prop::StrongEventually(p)
        | Prop::StrongAlways(p)
        | Prop::Goto(p, ..)
        | Prop::GotoRange(p, ..)
        | Prop::GotoUnbounded(p, ..)
        | Prop::NonConsecutive(p, ..)
        | Prop::NonConsecutiveRange(p, ..)
        | Prop::Repeat(p, ..)
        | Prop::NonConsecutiveUnbounded(p, ..)
        | Prop::FirstMatch(p)
        | Prop::Matched(p)
        | Prop::Clocked(_, p)
        | Prop::InChecker(_, p)
        | Prop::SeqStrength(_, p)
        | Prop::RangedAlways(_, _, _, p)
        | Prop::RangedEventually(_, _, _, p)
        | Prop::NextTime(_, _, p) => past_depth(p),
        Prop::And(v) | Prop::Or(v) => v.iter().map(past_depth).max().unwrap_or(0),
        Prop::Until(a, b, _)
        | Prop::StrongUntil(a, b)
        | Prop::WeakUntil(a, b)
        | Prop::UntilWith(a, b)
        | Prop::StrongUntilWith(a, b)
        | Prop::Implies(a, b)
        | Prop::Iff(a, b)
        | Prop::Overlap(a, b)
        | Prop::NonOverlap(a, b)
        | Prop::FollowedBy(_, a, b)
        | Prop::DisableIf(a, b)
        | Prop::Abort(_, a, b)
        | Prop::Intersect(a, b)
        | Prop::Throughout(a, b)
        | Prop::Within(a, b)
        | Prop::SeqAnd(a, b)
        | Prop::SeqOr(a, b)
        | Prop::Concat(a, _, _, b) => past_depth(a).max(past_depth(b)),
        Prop::If(c, p, q) => past_depth(c)
            .max(past_depth(p))
            .max(q.as_ref().map(|q| past_depth(q)).unwrap_or(0)),
        Prop::Case(e, items, default) => e
            .past_depth()
            .max(
                items
                    .iter()
                    .map(|(vs, p)| {
                        vs.iter()
                            .map(|v| v.past_depth())
                            .max()
                            .unwrap_or(0)
                            .max(past_depth(p))
                    })
                    .max()
                    .unwrap_or(0),
            )
            .max(default.as_ref().map(|q| past_depth(q)).unwrap_or(0)),
    }
}

/// Decision window of a property as a monitor: `always(p)`
/// decides attempt t by p's window (bad iff p fails at
/// attempt t; the concrete evaluator's `Always` verdict at
/// an attempt is trace-global, so differential comparison
/// unwraps one `Always` layer).
fn monitor_window(prop: &Prop) -> Result<u32, String> {
    match prop {
        Prop::Always(p) => monitor_window(p),
        // disable iff over always unwraps per attempt,
        // like top-level always itself.
        Prop::DisableIf(_, p) if matches!(p.as_ref(), Prop::Always(_)) => {
            match p.as_ref() {
                Prop::Always(inner) => monitor_window(inner),
                _ => unreachable!(),
            }
        }
        Prop::Abort(_, _, p) if matches!(p.as_ref(), Prop::Always(_)) => {
            match p.as_ref() {
                Prop::Always(inner) => monitor_window(inner),
                _ => unreachable!(),
            }
        }
        _ if prop.is_liveness() => Err(
            "liveness property (s_eventually/s_always/s_until/weak_until/unbounded goto [->n] / occurrence-range [->lo:hi]/[=lo:hi] / unbounded non-consecutive [=n]/[=n:$] / unbounded repetition [*m:$]/[*]/[+] / unbounded delay ##[*]/##[+]/##[m:$]) has no finite monitor window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                .to_string(),
        ),
        _ => prop
            .window()
            .ok_or_else(|| "unbounded property window (refused by name)".to_string()),
    }
}

fn logic_decl(w: u32) -> String {
    if w <= 1 {
        "logic".to_string()
    } else {
        format!("logic [{}:0]", w - 1)
    }
}

fn lit(v: u128, w: u32) -> String {
    if w == 0 {
        return "1'b0".to_string();
    }
    let mask = if w >= 128 { u128::MAX } else { (1u128 << w) - 1 };
    format!("{w}'h{:x}", v & mask)
}

/// Leaf widths of a binding set for IEEE expression
/// sizing (Bool = 1 bit, BV = its width, both unsigned;
/// Int absent: mathematical arithmetic).
fn binding_widths(bindings: &[BoundLeaf]) -> crate::prop::LeafWidths {
    bindings
        .iter()
                .filter_map(|b| match b.sort {
            Sort::Bool => Some((b.leaf.clone(), (false, 1))),
            Sort::Bv(w) => Some((b.leaf.clone(), (false, w))),
            Sort::Int | Sort::Data(_) => None,
        })
        .collect()
}


/// One distinct `$past(expr, n, enable)` occurrence in a
/// monitor property, lowered to streaming state: an
/// enabled-sample shift register of depth n plus a
/// saturating enabled-tick count, presented to the
/// attempt evaluation as synthetic leaves `__pe{k}`
/// (value) and `__pe{k}_valid` (at least n enabled
/// ticks before the evaluation cycle and the sampled
/// operand was decided). Operand/enable are stored
/// already transformed (nested occurrences are earlier
/// registry entries), so sampling expressions only read
/// census leaves and earlier synthetic leaves.
struct PeOcc {
    name: String,
    width: u32,
    n: u32,
    operand_bool: Option<Prop>,
    operand_expr: Option<crate::prop::PropExpr>,
    enable: Prop,
}

fn pe_register(
    registry: &mut Vec<PeOcc>,
    width: u32,
    n: u32,
    operand_bool: Option<Prop>,
    operand_expr: Option<crate::prop::PropExpr>,
    enable: Prop,
) -> String {
    if let Some(occ) = registry.iter().find(|o| {
        o.n == n
            && o.operand_bool == operand_bool
            && o.operand_expr == operand_expr
            && o.enable == enable
    }) {
        return occ.name.clone();
    }
    let name = format!("__pe{}", registry.len());
    registry.push(PeOcc {
        name: name.clone(),
        width,
        n,
        operand_bool,
        operand_expr,
        enable,
    });
    name
}

fn pe_transform_expr(
    e: &crate::prop::PropExpr,
    bindings: &[BoundLeaf],
    registry: &mut Vec<PeOcc>,
) -> Result<crate::prop::PropExpr, String> {
    use crate::prop::PropExpr;
    Ok(match e {
        PropExpr::PastEnabled(inner, n, en) => {
            let inner = pe_transform_expr(inner, bindings, registry)?;
            let en = pe_transform_prop(en, bindings, registry)?;
            // Operand width/signedness at this binding,
            // with earlier synthetic leaves bound.
            let mut extended: Vec<BoundLeaf> = bindings.to_vec();
            for occ in registry.iter() {
                extended.push(BoundLeaf {
                    leaf: occ.name.clone(),
                    class: BoundClass::ProbeDerived,
                    sort: Sort::Bv(occ.width),
                    width: occ.width,
                    timing: Timing::Comb,
                    expr: String::new(),
                    init: 0,
                    uninit: false,
                });
            }
            let by_leaf: BTreeMap<&str, &BoundLeaf> =
                extended.iter().map(|b| (b.leaf.as_str(), b)).collect();
            let (_, w, signed) = arith_expr_sv(
                &inner,
                &by_leaf,
                &|name, _| Ok(name.to_string()),
                None,
                0,
                false,
            )?;
            if w == 0 || w > 128 {
                return Err(format!(
                    "monitor: $past(expr, {n}, enable) operand width {w} outside 1..=128 (named refusal)"
                ));
            }
            let name = pe_register(registry, w, *n, None, Some(inner), en);
            PropExpr::Typed(
                Box::new(PropExpr::Leaf(name)),
                signed,
                w,
            )
        }
        PropExpr::Leaf(_) | PropExpr::Const(_) | PropExpr::SizedConst(..) => {
            e.clone()
        }
        PropExpr::Neg(x) => PropExpr::Neg(Box::new(pe_transform_expr(
            x, bindings, registry,
        )?)),
        PropExpr::Bin(op, a, b) => PropExpr::Bin(
            op,
            Box::new(pe_transform_expr(a, bindings, registry)?),
            Box::new(pe_transform_expr(b, bindings, registry)?),
        ),
        PropExpr::Typed(x, signed, w) => PropExpr::Typed(
            Box::new(pe_transform_expr(x, bindings, registry)?),
            *signed,
            *w,
        ),
        PropExpr::CountOnes(x) => PropExpr::CountOnes(Box::new(
            pe_transform_expr(x, bindings, registry)?,
        )),
        PropExpr::BitNot(x) => PropExpr::BitNot(Box::new(
            pe_transform_expr(x, bindings, registry)?,
        )),
        PropExpr::Reduce(op, x) => PropExpr::Reduce(
            op,
            Box::new(pe_transform_expr(x, bindings, registry)?),
        ),
        PropExpr::Ternary(c, a, b) => PropExpr::Ternary(
            Box::new(pe_transform_prop(c, bindings, registry)?),
            Box::new(pe_transform_expr(a, bindings, registry)?),
            Box::new(pe_transform_expr(b, bindings, registry)?),
        ),
        PropExpr::Select(base, lo, w) => PropExpr::Select(
            Box::new(pe_transform_expr(base, bindings, registry)?),
            Box::new(pe_transform_expr(lo, bindings, registry)?),
            *w,
        ),
        PropExpr::Past(x, n) => PropExpr::Past(
            Box::new(pe_transform_expr(x, bindings, registry)?),
            *n,
        ),
        PropExpr::Concat(v) => PropExpr::Concat(
            v.iter()
                .map(|x| pe_transform_expr(x, bindings, registry))
                .collect::<Result<_, _>>()?,
        ),
        PropExpr::StreamConcat(rev, slice, v) => PropExpr::StreamConcat(
            *rev,
            *slice,
            v.iter()
                .map(|x| pe_transform_expr(x, bindings, registry))
                .collect::<Result<_, _>>()?,
        ),
    })
}

fn pe_transform_prop(
    p: &Prop,
    bindings: &[BoundLeaf],
    registry: &mut Vec<PeOcc>,
) -> Result<Prop, String> {
    macro_rules! one {
        ($variant:ident, $x:expr) => {
            Prop::$variant(Box::new(pe_transform_prop($x, bindings, registry)?))
        };
    }
    macro_rules! two {
        ($variant:ident, $a:expr, $b:expr) => {
            Prop::$variant(
                Box::new(pe_transform_prop($a, bindings, registry)?),
                Box::new(pe_transform_prop($b, bindings, registry)?),
            )
        };
    }
    Ok(match p {
        Prop::Leaf { .. } => p.clone(),
        Prop::ArithCmp { lhs, op, rhs } => Prop::ArithCmp {
            lhs: pe_transform_expr(lhs, bindings, registry)?,
            op,
            rhs: pe_transform_expr(rhs, bindings, registry)?,
        },
        Prop::PastEnabled(inner, n, en) => {
            let inner = pe_transform_prop(inner, bindings, registry)?;
            let en = pe_transform_prop(en, bindings, registry)?;
            let name = pe_register(registry, 1, *n, Some(inner), None, en);
            Prop::Leaf {
                name,
                op: "==",
                value: 1,
            }
        }
        Prop::SysFn(kind, e) => Prop::SysFn(
            *kind,
            Box::new(pe_transform_expr(e, bindings, registry)?),
        ),
        Prop::Case(e, items, default) => Prop::Case(
            pe_transform_expr(e, bindings, registry)?,
            items
                .iter()
                .map(|(vs, q)| {
                    Ok((
                        vs.iter()
                            .map(|v| pe_transform_expr(v, bindings, registry))
                            .collect::<Result<_, String>>()?,
                        pe_transform_prop(q, bindings, registry)?,
                    ))
                })
                .collect::<Result<_, String>>()?,
            match default {
                Some(q) => Some(Box::new(pe_transform_prop(
                    q, bindings, registry,
                )?)),
                None => None,
            },
        ),
        Prop::If(c, q, r) => Prop::If(
            Box::new(pe_transform_prop(c, bindings, registry)?),
            Box::new(pe_transform_prop(q, bindings, registry)?),
            match r {
                Some(r) => Some(Box::new(pe_transform_prop(
                    r, bindings, registry,
                )?)),
                None => None,
            },
        ),
        Prop::And(v) => Prop::And(
            v.iter()
                .map(|q| pe_transform_prop(q, bindings, registry))
                .collect::<Result<_, _>>()?,
        ),
        Prop::Or(v) => Prop::Or(
            v.iter()
                .map(|q| pe_transform_prop(q, bindings, registry))
                .collect::<Result<_, _>>()?,
        ),
        Prop::Not(x) => one!(Not, x),
        Prop::Next(x) => one!(Next, x),
        Prop::Always(x) => one!(Always, x),
        Prop::StrongEventually(x) => one!(StrongEventually, x),
        Prop::StrongAlways(x) => one!(StrongAlways, x),
        Prop::Past(x) => one!(Past, x),
        Prop::FirstMatch(x) => one!(FirstMatch, x),
        Prop::Triggered(x) => one!(Triggered, x),
        Prop::Matched(x) => one!(Matched, x),
        Prop::Delay(n, x) => Prop::Delay(
            *n,
            Box::new(pe_transform_prop(x, bindings, registry)?),
        ),
        Prop::DelayRange(m, n, x) => Prop::DelayRange(
            *m,
            *n,
            Box::new(pe_transform_prop(x, bindings, registry)?),
        ),
        Prop::Eventually(n, x) => Prop::Eventually(
            *n,
            Box::new(pe_transform_prop(x, bindings, registry)?),
        ),
        Prop::Until(a, b, n) => Prop::Until(
            Box::new(pe_transform_prop(a, bindings, registry)?),
            Box::new(pe_transform_prop(b, bindings, registry)?),
            *n,
        ),
        Prop::Overlap(a, b) => two!(Overlap, a, b),
        Prop::NonOverlap(a, b) => two!(NonOverlap, a, b),
        Prop::DisableIf(a, b) => two!(DisableIf, a, b),
        Prop::StrongUntil(a, b) => two!(StrongUntil, a, b),
        Prop::WeakUntil(a, b) => two!(WeakUntil, a, b),
        Prop::UntilWith(a, b) => two!(UntilWith, a, b),
        Prop::StrongUntilWith(a, b) => two!(StrongUntilWith, a, b),
        Prop::Implies(a, b) => two!(Implies, a, b),
        Prop::Iff(a, b) => two!(Iff, a, b),
        Prop::Intersect(a, b) => two!(Intersect, a, b),
        Prop::Throughout(a, b) => two!(Throughout, a, b),
        Prop::Within(a, b) => two!(Within, a, b),
        Prop::SeqAnd(a, b) => two!(SeqAnd, a, b),
        Prop::SeqOr(a, b) => two!(SeqOr, a, b),
        Prop::FollowedBy(x, a, b) => Prop::FollowedBy(
            *x,
            Box::new(pe_transform_prop(a, bindings, registry)?),
            Box::new(pe_transform_prop(b, bindings, registry)?),
        ),
        Prop::Abort(kind, a, b) => Prop::Abort(
            *kind,
            Box::new(pe_transform_prop(a, bindings, registry)?),
            Box::new(pe_transform_prop(b, bindings, registry)?),
        ),
        Prop::SeqStrength(x, q) => Prop::SeqStrength(
            *x,
            Box::new(pe_transform_prop(q, bindings, registry)?),
        ),
        Prop::RangedAlways(m, n, x, q) => Prop::RangedAlways(
            *m,
            *n,
            *x,
            Box::new(pe_transform_prop(q, bindings, registry)?),
        ),
        Prop::RangedEventually(m, n, x, q) => Prop::RangedEventually(
            *m,
            *n,
            *x,
            Box::new(pe_transform_prop(q, bindings, registry)?),
        ),
        Prop::NextTime(n, x, q) => Prop::NextTime(
            *n,
            *x,
            Box::new(pe_transform_prop(q, bindings, registry)?),
        ),
        Prop::Goto(q, a, b) => Prop::Goto(
            Box::new(pe_transform_prop(q, bindings, registry)?),
            *a,
            *b,
        ),
        Prop::GotoRange(q, a, b) => Prop::GotoRange(
            Box::new(pe_transform_prop(q, bindings, registry)?),
            *a,
            *b,
        ),
        Prop::GotoUnbounded(q, a) => Prop::GotoUnbounded(
            Box::new(pe_transform_prop(q, bindings, registry)?),
            *a,
        ),
        Prop::NonConsecutive(q, a, b) => Prop::NonConsecutive(
            Box::new(pe_transform_prop(q, bindings, registry)?),
            *a,
            *b,
        ),
        Prop::NonConsecutiveRange(q, a, b) => Prop::NonConsecutiveRange(
            Box::new(pe_transform_prop(q, bindings, registry)?),
            *a,
            *b,
        ),
        Prop::Repeat(q, lo, hi) => Prop::Repeat(
            Box::new(pe_transform_prop(q, bindings, registry)?),
            *lo,
            *hi,
        ),
        Prop::NonConsecutiveUnbounded(q, lo, hi) => {
            Prop::NonConsecutiveUnbounded(
                Box::new(pe_transform_prop(q, bindings, registry)?),
                *lo,
                *hi,
            )
        }
        Prop::Concat(a, lo, hi, b) => Prop::Concat(
            Box::new(pe_transform_prop(a, bindings, registry)?),
            *lo,
            *hi,
            Box::new(pe_transform_prop(b, bindings, registry)?),
        ),
        Prop::Clocked(ev, q) => Prop::Clocked(
            ev.clone(),
            Box::new(pe_transform_prop(q, bindings, registry)?),
        ),
        Prop::InChecker(name, q) => Prop::InChecker(
            name.clone(),
            Box::new(pe_transform_prop(q, bindings, registry)?),
        ),
    })
}

/// Emit a plain-RTL monitor module for one named property.
/// Leaf inputs are `in_<leaf>`; the instantiating wrapper
/// connects each to the bound DUT expression.
pub fn emit_monitor(
    module: &str,
    named: &NamedProp,
    bindings: &[BoundLeaf],
) -> Result<Monitor, String> {
    named
        .validate_form()
        .map_err(|e| format!("monitor: {e}"))?;
    if let Some(e) = named.prop.native_only_error() {
        return Err(format!("monitor: {e}"));
    }
    // IEEE expression sizing at this binding.
    let bound_named = named.bind_leaf_widths(&binding_widths(bindings));
    let named = &bound_named;
    let prop = &named.prop;
    if let Some(e) = prop.breadth_error() {
        return Err(format!("monitor: {e}"));
    }
    let window = monitor_window(prop)?;
    // $past(expr, n, enable) occurrences lower to
    // enabled-sample shift registers presented as
    // synthetic value+valid leaves (see PeOcc); the
    // attempt evaluation below only sees the
    // transformed property. Action guards/arguments
    // transform too (an undecided enabled-past action
    // argument reads the register's zero value; the
    // verdict pair stays exact).
    let mut pe_registry: Vec<PeOcc> = Vec::new();
    let transformed_prop =
        pe_transform_prop(prop, bindings, &mut pe_registry)
            .map_err(|e| format!("monitor: {e}"))?;
    let transformed_action = match &named.action {
        Some(action) => {
            let mut stmts = |v: &[crate::prop::ActionStmt]| {
                v.iter()
                    .map(|stmt| {
                        Ok(crate::prop::ActionStmt {
                            args: stmt
                                .args
                                .iter()
                                .map(|arg| match arg {
                                    crate::prop::ActionArg::Expr(e) => {
                                        Ok(crate::prop::ActionArg::Expr(
                                            pe_transform_expr(
                                                e,
                                                bindings,
                                                &mut pe_registry,
                                            )
                                            .map_err(|e| {
                                                format!("monitor: {e}")
                                            })?,
                                        ))
                                    }
                                    other => Ok(other.clone()),
                                })
                                .collect::<Result<_, String>>()?,
                            guard: match &stmt.guard {
                                Some(g) => Some(
                                    pe_transform_prop(
                                        g,
                                        bindings,
                                        &mut pe_registry,
                                    )
                                    .map_err(|e| {
                                        format!("monitor: {e}")
                                    })?,
                                ),
                                None => None,
                            },
                            ..stmt.clone()
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()
            };
            Some(crate::prop::ActionBlock {
                pass: stmts(&action.pass)?,
                fail: stmts(&action.fail)?,
            })
        }
        None => None,
    };
    let transformed_named = NamedProp {
        prop: transformed_prop,
        action: transformed_action,
        ..named.clone()
    };
    let named = &transformed_named;
    let prop = &named.prop;
    let past = past_depth(&bound_named.prop).max(past_depth(prop));
    let hist = window + past;
    let mut extended_bindings: Vec<BoundLeaf> = bindings.to_vec();
    for occ in &pe_registry {
        for (leaf, width) in
            [(occ.name.clone(), occ.width), (format!("{}_valid", occ.name), 1)]
        {
            extended_bindings.push(BoundLeaf {
                leaf,
                class: BoundClass::ProbeDerived,
                sort: Sort::Bv(width),
                width,
                timing: Timing::Comb,
                expr: String::new(),
                init: 0,
                uninit: false,
            });
        }
    }
    let by_leaf: BTreeMap<&str, &BoundLeaf> = extended_bindings
        .iter()
        .map(|b| (b.leaf.as_str(), b))
        .collect();
    let mut leaves = std::collections::BTreeSet::new();
    bound_named.leaves(&mut leaves);
    named.leaves(&mut leaves);
    for occ in &pe_registry {
        leaves.insert(occ.name.clone());
        leaves.insert(format!("{}_valid", occ.name));
        if let Some(operand) = &occ.operand_bool {
            operand.leaves(&mut leaves);
        }
        if let Some(operand) = &occ.operand_expr {
            operand.leaves(&mut leaves);
        }
        occ.enable.leaves(&mut leaves);
    }
    for leaf in &leaves {
        if !by_leaf.contains_key(leaf.as_str()) {
            return Err(format!(
                "monitor {module}: leaf `{leaf}` has no binding (refused by name)"
            ));
        }
    }
    // Leaf value expression at attempt-relative offset `d`
    // (d in [-past, window]); current cycle is offset=window.
    let leaf_at = |leaf: &str, d: i64| -> String {
        let b = by_leaf[leaf];
        let name = sanitize(leaf);
        let cur = format!("leaf_{name}");
        let _ = b;
        if d == window as i64 {
            cur
        } else {
            format!("hist_{name}_{}", window as i64 - d)
        }
    };
    // Sequence match ending exactly at attempt-relative
    // offset `end` (attempt at d=0 in the caller), as a
    // boolean SV expression. Mirrors Prop::match_ends.
    fn seq_end_expr(
        prop: &Prop,
        d: i64,
        end: i64,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
        leaf_at: &dyn Fn(&str, i64) -> String,
    ) -> Result<String, String> {
        if end - d > 128 {
            return Err(format!(
                "monitor: sequence match-end expansion offset {} exceeds the named cap 128 (refused by name)",
                end - d
            ));
        }
        Ok(match prop {
            Prop::Leaf { .. } | Prop::ArithCmp { .. } => {
                if end == d {
                    prop_expr(prop, d, by_leaf, leaf_at)?
                } else {
                    "1'b0".to_string()
                }
            }
            Prop::Not(p) => {
                if end == d && p.window() == Some(0) && !p.admits_empty() {
                    prop_expr(prop, d, by_leaf, leaf_at)?
                } else if end == d {
                    return Err(
                        "monitor: negation of a temporal sequence as sequence operand (named refusal)"
                            .into(),
                    );
                } else {
                    "1'b0".to_string()
                }
            }
            Prop::And(v) => {
                if v.is_empty() {
                    return Ok(if end == d { "1'b1".into() } else { "1'b0".into() });
                }
                fn combos(
                    v: &[Prop],
                    d: i64,
                    end: i64,
                    idx: usize,
                    cur: &mut Vec<Option<i64>>,
                    out: &mut Vec<Vec<Option<i64>>>,
                ) -> Result<(), String> {
                    if out.len() > 4096 {
                        return Err(
                            "monitor: sequence `and` match-end expansion exceeds the named cap 4096 (refused by name)"
                                .into(),
                        );
                    }
                    if idx == v.len() {
                        if cur.iter().flatten().max().copied() == Some(end) {
                            out.push(cur.clone());
                        }
                        return Ok(());
                    }
                    let w = v[idx].window().unwrap_or(0) as i64;
                    let hi = (d + w).min(end);
                    let mut options: Vec<Option<i64>> =
                        (d..=hi).map(Some).collect();
                    if v[idx].admits_empty() {
                        options.push(None);
                    }
                    for o in options {
                        cur.push(o);
                        combos(v, d, end, idx + 1, cur, out)?;
                        cur.pop();
                    }
                    Ok(())
                }
                let mut assignments = Vec::new();
                combos(v, d, end, 0, &mut Vec::new(), &mut assignments)?;
                let mut terms = Vec::new();
                for assignment in assignments {
                    let mut conj = Vec::new();
                    for (p, o) in v.iter().zip(assignment.iter()) {
                        conj.push(match o {
                            None => "1'b1".to_string(),
                            Some(o) => seq_end_expr(p, d, *o, by_leaf, leaf_at)?,
                        });
                    }
                    terms.push(format!("({})", conj.join(" && ")));
                }
                if terms.is_empty() {
                    "1'b0".to_string()
                } else {
                    format!("({})", terms.join(" || "))
                }
            }
            Prop::Or(v) => {
                if v.is_empty() {
                    "1'b0".to_string()
                } else {
                    let parts: Result<Vec<_>, _> = v
                        .iter()
                        .map(|p| seq_end_expr(p, d, end, by_leaf, leaf_at))
                        .collect();
                    format!("({})", parts?.join(" || "))
                }
            }
            Prop::Next(p) => seq_end_expr(
                &Prop::Delay(1, p.clone()),
                d,
                end,
                by_leaf,
                leaf_at,
            )?,
            Prop::Delay(n, p) => {
                if p.admits_empty() && *n >= 1 && end == d + *n as i64 - 1 {
                    "1'b1".to_string()
                } else if end < d + *n as i64 {
                    "1'b0".to_string()
                } else {
                    seq_end_expr(p, d + *n as i64, end, by_leaf, leaf_at)?
                }
            }
            Prop::DelayRange(m, n, p) => {
                let mut terms = Vec::new();
                for k in *m..=*n {
                    terms.push(seq_end_expr(
                        &Prop::Delay(k, p.clone()),
                        d,
                        end,
                        by_leaf,
                        leaf_at,
                    )?);
                }
                if terms.is_empty() {
                    "1'b0".to_string()
                } else {
                    format!("({})", terms.join(" || "))
                }
            }
            Prop::Eventually(n, p) => seq_end_expr(
                &Prop::DelayRange(0, *n, p.clone()),
                d,
                end,
                by_leaf,
                leaf_at,
            )?,
            Prop::Until(a, b, n) => {
                if end < d || end > d + *n as i64 {
                    "1'b0".to_string()
                } else {
                    let mut conj = vec![prop_expr(b, end, by_leaf, leaf_at)?];
                    for j in d..end {
                        conj.push(prop_expr(a, j, by_leaf, leaf_at)?);
                    }
                    format!("({})", conj.join(" && "))
                }
            }
            Prop::PastEnabled(..) => return Err("monitor: $past(expr, n, enable) gating expression has unbounded history search in streaming RTL (refused by name; SMT compilation, evaluator and native SVA are exact)".into()),
            Prop::Past(p) => {
                if end != d {
                    "1'b0".to_string()
                } else if p.window() == Some(0) {
                    prop_expr(p, d - 1, by_leaf, leaf_at)?
                } else {
                    return Err(
                        "monitor: temporal $past as sequence operand (named refusal)".into(),
                    );
                }
            }
            Prop::Goto(p, count, bound) => {
                if end < d || end > d + *bound as i64 {
                    "1'b0".to_string()
                } else {
                    let mut terms = Vec::new();
                    for j in d..end {
                        terms.push(format!(
                            "({} ? 32'd1 : 32'd0)",
                            prop_expr(p, j, by_leaf, leaf_at)?
                        ));
                    }
                    let sum = if terms.is_empty() {
                        "32'd0".to_string()
                    } else {
                        format!("({})", terms.join(" + "))
                    };
                    format!(
                        "({} && ({} == 32'd{}))",
                        prop_expr(p, end, by_leaf, leaf_at)?,
                        sum,
                        count - 1
                    )
                }
            }
            Prop::GotoUnbounded(p, count) => {
                // Fixed end is finite (see prop.rs
                // compile_match_end); the monitor as a
                // whole still refuses unbounded goto via
                // monitor_window (no deciding cycle).
                if end < d {
                    "1'b0".to_string()
                } else {
                    let mut terms = Vec::new();
                    for j in d..end {
                        terms.push(format!(
                            "({} ? 32'd1 : 32'd0)",
                            prop_expr(p, j, by_leaf, leaf_at)?
                        ));
                    }
                    let sum = if terms.is_empty() {
                        "32'd0".to_string()
                    } else {
                        format!("({})", terms.join(" + "))
                    };
                    format!(
                        "({} && ({} == 32'd{}))",
                        prop_expr(p, end, by_leaf, leaf_at)?,
                        sum,
                        count - 1
                    )
                }
            }
            Prop::GotoRange(p, lo, hi) => {
                if end < d {
                    "1'b0".to_string()
                } else {
                    let mut terms = Vec::new();
                    for j in d..end {
                        terms.push(format!(
                            "({} ? 32'd1 : 32'd0)",
                            prop_expr(p, j, by_leaf, leaf_at)?
                        ));
                    }
                    let sum = if terms.is_empty() {
                        "32'd0".to_string()
                    } else {
                        format!("({})", terms.join(" + "))
                    };
                    format!(
                        "({} && ({} >= 32'd{}) && ({} <= 32'd{}))",
                        prop_expr(p, end, by_leaf, leaf_at)?,
                        sum,
                        lo - 1,
                        sum,
                        hi - 1
                    )
                }
            }
            Prop::NonConsecutiveRange(p, lo, hi) => {
                if end < d {
                    "1'b0".to_string()
                } else {
                    let mut before: Vec<String> = Vec::new();
                    let mut through: Vec<String> = Vec::new();
                    for j in d..=end {
                        let term = format!("({} ? 32'd1 : 32'd0)", prop_expr(p, j, by_leaf, leaf_at)?);
                        through.push(term.clone());
                        if j < end {
                            before.push(term);
                        }
                    }
                    let before = if before.is_empty() {
                        "32'd0".to_string()
                    } else {
                        format!("({})", before.join(" + "))
                    };
                    let through = format!("({})", through.join(" + "));
                    match Some(*hi) {
                        Some(h) => format!(
                            "(({} >= 32'd{}) && ({} <= 32'd{}))",
                            before, lo, through, h
                        ),
                        None => format!("({} >= 32'd{})", before, lo),
                    }
                }
            }
            Prop::NonConsecutive(p, count, bound) => {
                if end < d || end > d + *bound as i64 {
                    "1'b0".to_string()
                } else {
                    let mut before: Vec<String> = Vec::new();
                    let mut through: Vec<String> = Vec::new();
                    for j in d..=end {
                        let term = format!("({} ? 32'd1 : 32'd0)", prop_expr(p, j, by_leaf, leaf_at)?);
                        through.push(term.clone());
                        if j < end {
                            before.push(term);
                        }
                    }
                    let before = if before.is_empty() {
                        "32'd0".to_string()
                    } else {
                        format!("({})", before.join(" + "))
                    };
                    let through = format!("({})", through.join(" + "));
                    match Some(*count) {
                        Some(h) => format!(
                            "(({} >= 32'd{}) && ({} <= 32'd{}))",
                            before, count, through, h
                        ),
                        None => format!("({} >= 32'd{})", before, count),
                    }
                }
            }
            Prop::Intersect(a, b) => format!(
                "({} && {})",
                seq_end_expr(a, d, end, by_leaf, leaf_at)?,
                seq_end_expr(b, d, end, by_leaf, leaf_at)?
            ),
            Prop::Throughout(e, seq) => {
                let mut conj = vec![seq_end_expr(seq, d, end, by_leaf, leaf_at)?];
                for j in d..=end {
                    conj.push(prop_expr(e, j, by_leaf, leaf_at)?);
                }
                format!("({})", conj.join(" && "))
            }
            Prop::Within(inner, outer) => {
                let mut contained = Vec::new();
                if inner.admits_empty() {
                    contained.push("1'b1".to_string());
                }
                for start in d..=end {
                    for e in start..=end {
                        contained.push(seq_end_expr(inner, start, e, by_leaf, leaf_at)?);
                    }
                }
                format!(
                    "({} && ({}))",
                    seq_end_expr(outer, d, end, by_leaf, leaf_at)?,
                    contained.join(" || ")
                )
            }
            Prop::SysFn(..) | Prop::Triggered(_) => {
                if end == d {
                    prop_expr(prop, d, by_leaf, leaf_at)?
                } else {
                    "1'b0".to_string()
                }
            }
            Prop::FirstMatch(p) => {
                if p.admits_empty() {
                    return Ok("1'b0".to_string());
                }
                let mut conj = vec![seq_end_expr(p, d, end, by_leaf, leaf_at)?];
                for j in d..end {
                    conj.push(format!(
                        "(!{})",
                        seq_end_expr(p, d, j, by_leaf, leaf_at)?
                    ));
                }
                format!("({})", conj.join(" && "))
            }
            Prop::NonConsecutiveUnbounded(p, lo, hi) => {
                if end < d {
                    "1'b0".to_string()
                } else {
                    let mut before: Vec<String> = Vec::new();
                    let mut through: Vec<String> = Vec::new();
                    for j in d..=end {
                        let term = format!("({} ? 32'd1 : 32'd0)", prop_expr(p, j, by_leaf, leaf_at)?);
                        through.push(term.clone());
                        if j < end {
                            before.push(term);
                        }
                    }
                    let before = if before.is_empty() {
                        "32'd0".to_string()
                    } else {
                        format!("({})", before.join(" + "))
                    };
                    let through = format!("({})", through.join(" + "));
                    match *hi {
                        Some(h) => format!(
                            "(({} >= 32'd{}) && ({} <= 32'd{}))",
                            before, lo, through, h
                        ),
                        None => format!("({} >= 32'd{})", before, lo),
                    }
                }
            }
            Prop::Repeat(p, lo, hi) => {
                if end < d || *hi == Some(0) {
                    "1'b0".to_string()
                } else if p.window() == Some(0) && !p.admits_empty() {
                    let count = (end - d + 1) as u32;
                    if count < *lo || hi.map(|h| count > h).unwrap_or(false) {
                        "1'b0".to_string()
                    } else {
                        let mut conj = Vec::new();
                        for j in d..=end {
                            conj.push(prop_expr(p, j, by_leaf, leaf_at)?);
                        }
                        format!("({})", conj.join(" && "))
                    }
                } else {
                    let span = (end - d + 1) as usize;
                    let k_max = hi
                        .unwrap_or(span as u32)
                        .min(span as u32)
                        .min(64);
                    if *lo > k_max {
                        "1'b0".to_string()
                    } else if (k_max as usize) * span * span > 262_144 {
                        return Err(
                            "monitor: consecutive repetition match-end expansion exceeds the named cap 262144 (refused by name)"
                                .into(),
                        );
                    } else {
                        fn exact(
                            p: &Prop,
                            k: u32,
                            s0: i64,
                            e0: i64,
                            by_leaf: &BTreeMap<&str, &BoundLeaf>,
                            leaf_at: &dyn Fn(&str, i64) -> String,
                            memo: &mut BTreeMap<(u32, i64, i64), String>,
                        ) -> Result<String, String> {
                            if k == 0 || e0 < s0 {
                                return Ok("1'b0".to_string());
                            }
                            if let Some(v) = memo.get(&(k, s0, e0)) {
                                return Ok(v.clone());
                            }
                            let v = if k == 1 {
                                seq_end_expr(p, s0, e0, by_leaf, leaf_at)?
                            } else {
                                let mut terms = Vec::new();
                                for mid in s0..e0 {
                                    terms.push(format!(
                                        "({} && {})",
                                        seq_end_expr(p, s0, mid, by_leaf, leaf_at)?,
                                        exact(p, k - 1, mid + 1, e0, by_leaf, leaf_at, memo)?
                                    ));
                                }
                                if terms.is_empty() {
                                    "1'b0".to_string()
                                } else {
                                    format!("({})", terms.join(" || "))
                                }
                            };
                            memo.insert((k, s0, e0), v.clone());
                            Ok(v)
                        }
                        let mut memo = BTreeMap::new();
                        let mut terms = Vec::new();
                        for k in (*lo).max(1)..=k_max {
                            terms.push(exact(p, k, d, end, by_leaf, leaf_at, &mut memo)?);
                        }
                        format!("({})", terms.join(" || "))
                    }
                }
            }
            Prop::SeqAnd(a, b) => {
                if end < d {
                    "1'b0".to_string()
                } else {
                    let mut options_a: Vec<Option<i64>> =
                        (d..=end).map(Some).collect();
                    if a.admits_empty() {
                        options_a.push(None);
                    }
                    let mut options_b: Vec<Option<i64>> =
                        (d..=end).map(Some).collect();
                    if b.admits_empty() {
                        options_b.push(None);
                    }
                    let mut terms = Vec::new();
                    for x in &options_a {
                        for y in &options_b {
                            let max_end = match (x, y) {
                                (Some(u), Some(v)) => Some((*u).max(*v)),
                                (Some(u), None) => Some(*u),
                                (None, Some(v)) => Some(*v),
                                (None, None) => None,
                            };
                            if max_end != Some(end) {
                                continue;
                            }
                            let ta = match x {
                                None => "1'b1".to_string(),
                                Some(u) => seq_end_expr(a, d, *u, by_leaf, leaf_at)?,
                            };
                            let tb = match y {
                                None => "1'b1".to_string(),
                                Some(v) => seq_end_expr(b, d, *v, by_leaf, leaf_at)?,
                            };
                            terms.push(format!("({ta} && {tb})"));
                        }
                    }
                    if terms.is_empty() {
                        "1'b0".to_string()
                    } else {
                        format!("({})", terms.join(" || "))
                    }
                }
            }
            Prop::SeqOr(a, b) => format!(
                "({} || {})",
                seq_end_expr(a, d, end, by_leaf, leaf_at)?,
                seq_end_expr(b, d, end, by_leaf, leaf_at)?
            ),
            Prop::Concat(a, lo, hi, b) => {
                if end < d {
                    "1'b0".to_string()
                } else {
                    let mut left_options: Vec<Option<i64>> =
                        (d..=end).map(Some).collect();
                    if a.admits_empty() {
                        left_options.push(None);
                    }
                    let span = (end - d) as u32;
                    let k_max = hi.unwrap_or(span + 2).min(span + 2);
                    let mut terms = Vec::new();
                    for left in &left_options {
                        let len_left = match left {
                            None => 0i64,
                            Some(e) => e - d + 1,
                        };
                        for k in *lo..=k_max.max(*lo) {
                            if len_left == 0 && k == 0 {
                                continue;
                            }
                            let s0 = d + len_left + k as i64 - 1;
                            let left_term = match left {
                                None => "1'b1".to_string(),
                                Some(e) => {
                                    seq_end_expr(a, d, *e, by_leaf, leaf_at)?
                                }
                            };
                            if s0 <= end {
                                let total = len_left + k as i64
                                    + (end - s0 + 1) - 1;
                                if d + total - 1 == end {
                                    terms.push(format!(
                                        "({} && {})",
                                        left_term,
                                        seq_end_expr(b, s0, end, by_leaf, leaf_at)?
                                    ));
                                }
                            }
                            if b.admits_empty() && k >= 1 {
                                let total = len_left + k as i64 - 1;
                                if total >= 1 && d + total - 1 == end {
                                    terms.push(left_term);
                                }
                            }
                        }
                    }
                    if terms.is_empty() {
                        "1'b0".to_string()
                    } else {
                        format!("({})", terms.join(" || "))
                    }
                }
            }
            _ => {
                return Err(format!(
                    "monitor: property form {prop:?} is not a bounded sequence operand (named refusal; no match end)"
                ))
            }
        })
    }
    fn prop_expr(
        prop: &Prop,
        d: i64,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
        leaf_at: &dyn Fn(&str, i64) -> String,
    ) -> Result<String, String> {
        Ok(match prop {
            Prop::Leaf { name, op, value } => {
                let b = by_leaf[name.as_str()];
                leaf_cmp_expr(op, *value, &leaf_at(name, d), b.width)?
            }
            Prop::ArithCmp { lhs, op, rhs } => arith_cmp_expr(
                lhs,
                op,
                rhs,
                by_leaf,
                &|name, off| Ok(leaf_at(name, off)),
                d,
                false,
            )?,
            Prop::Not(p) => format!("(!{})", prop_expr(p, d, by_leaf, leaf_at)?),
            Prop::And(v) => {
                if v.is_empty() {
                    "1'b1".to_string()
                } else {
                    let parts: Result<Vec<_>, _> =
                        v.iter().map(|p| prop_expr(p, d, by_leaf, leaf_at)).collect();
                    format!("({})", parts?.join(" && "))
                }
            }
            Prop::Or(v) => {
                if v.is_empty() {
                    "1'b0".to_string()
                } else {
                    let parts: Result<Vec<_>, _> =
                        v.iter().map(|p| prop_expr(p, d, by_leaf, leaf_at)).collect();
                    format!("({})", parts?.join(" || "))
                }
            }
            Prop::Next(p) | Prop::Delay(_, p) | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p) => {
                if p.admits_empty() {
                    return Err(
                        "monitor: delay of an empty-match sequence (named refusal; spell the empty branch inside a ## concatenation, e.g. ##1 seq[*0:hi])"
                            .into(),
                    );
                }
                match prop {
                    Prop::Next(p) => prop_expr(p, d + 1, by_leaf, leaf_at)?,
                    Prop::Delay(n, p) => {
                        prop_expr(p, d + *n as i64, by_leaf, leaf_at)?
                    }
                    Prop::DelayRange(m, n, p) => {
                        let parts: Result<Vec<_>, _> = (*m..=*n)
                            .map(|k| prop_expr(p, d + k as i64, by_leaf, leaf_at))
                            .collect();
                        format!("({})", parts?.join(" || "))
                    }
                    Prop::Eventually(n, p) => {
                        let parts: Result<Vec<_>, _> = (0..=*n)
                            .map(|k| prop_expr(p, d + k as i64, by_leaf, leaf_at))
                            .collect();
                        format!("({})", parts?.join(" || "))
                    }
                    _ => unreachable!(),
                }
            }
            Prop::Until(a, b, n) => {
                // Exists k<=n: b at d+k and a on [d, d+k).
                // Mirrors Prop::eval exactly.
                let mut terms = Vec::new();
                for k in 0..=*n {
                    let mut conj = vec![prop_expr(b, d + k as i64, by_leaf, leaf_at)?];
                    for j in 0..k {
                        conj.push(prop_expr(a, d + j as i64, by_leaf, leaf_at)?);
                    }
                    terms.push(format!("({})", conj.join(" && ")));
                }
                format!("({})", terms.join(" || "))
            }
            Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
                let shift = if matches!(prop, Prop::NonOverlap(..)) {
                    1
                } else {
                    0
                };
                if a.is_sequence_form() {
                    if a.admits_empty() {
                        return Err(
                            "monitor: implication antecedent admits the empty match (named refusal; IEEE 1800 antecedent sequences must not admit an empty match -- put [*0:hi] inside a concatenation)"
                                .into(),
                        );
                    }
                    let w = a.window().ok_or_else(|| {
                        "monitor: sequence implication antecedent is liveness (unbounded goto/repetition/delay/non-consecutive) with no finite monitor window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                            .to_string()
                    })? as i64;
                    if w > 128 {
                        return Err(format!(
                            "monitor: sequence implication antecedent window {w} exceeds the named expansion cap 128 (refused by name)"
                        ));
                    }
                    // Consequent at each antecedent match end.
                    let mut terms = Vec::new();
                    for o in 0..=w {
                        terms.push(format!(
                            "(!{} || {})",
                            seq_end_expr(a, d, d + o, by_leaf, leaf_at)?,
                            prop_expr(b, d + o + shift, by_leaf, leaf_at)?
                        ));
                    }
                    format!("({})", terms.join(" && "))
                } else {
                    format!(
                        "(!{} || {})",
                        prop_expr(a, d, by_leaf, leaf_at)?,
                        prop_expr(b, d + shift, by_leaf, leaf_at)?
                    )
                }
            }
            Prop::FollowedBy(overlap, a, b) => {
                // Some match end with p holding there
                // (existential dual of implication).
                let op = if *overlap { "#-#" } else { "#=#" };
                let shift = if *overlap { 0 } else { 1 };
                if a.admits_empty() {
                    return Err(format!(
                        "monitor: followed-by {op} sequence admits the empty match (named refusal; IEEE 1800 followed-by sequences must not admit an empty match -- put [*0:hi] inside a concatenation)"
                    ));
                }
                let w = a.window().ok_or_else(|| {
                    format!(
                        "monitor: followed-by {op} sequence is liveness (unbounded goto/repetition/delay/non-consecutive) with no finite monitor window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                    )
                })? as i64;
                if w > 128 {
                    return Err(format!(
                        "monitor: followed-by {op} sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                let mut terms = Vec::new();
                for o in 0..=w {
                    terms.push(format!(
                        "({} && {})",
                        seq_end_expr(a, d, d + o, by_leaf, leaf_at)?,
                        prop_expr(b, d + o + shift, by_leaf, leaf_at)?
                    ));
                }
                format!("({})", terms.join(" || "))
            }
            Prop::Implies(a, b) => format!(
                "(!{} || {})",
                prop_expr(a, d, by_leaf, leaf_at)?,
                prop_expr(b, d, by_leaf, leaf_at)?
            ),
            Prop::Iff(a, b) => {
                let x = prop_expr(a, d, by_leaf, leaf_at)?;
                let y = prop_expr(b, d, by_leaf, leaf_at)?;
                format!("(({x} && {y}) || (!{x} && !{y}))")
            }
            Prop::If(c, p, q) => format!(
                "({} ? {} : {})",
                prop_expr(c, d, by_leaf, leaf_at)?,
                prop_expr(p, d, by_leaf, leaf_at)?,
                match q {
                    Some(q) => prop_expr(q, d, by_leaf, leaf_at)?,
                    None => "1'b1".to_string(),
                }
            ),
            Prop::Case(e, items, default) => {
                let mut out = match default {
                    Some(q) => prop_expr(q, d, by_leaf, leaf_at)?,
                    None => "1'b1".to_string(),
                };
                for (values, p) in items.iter().rev() {
                    let mut conds = Vec::new();
                    for v in values {
                        conds.push(arith_cmp_expr(
                            e,
                            "==",
                            v,
                            by_leaf,
                            &|name, off| Ok(leaf_at(name, off)),
                            d,
                            false,
                        )?);
                    }
                    out = format!(
                        "({} ? {} : {})",
                        conds.join(" || "),
                        prop_expr(p, d, by_leaf, leaf_at)?,
                        out
                    );
                }
                format!("({out})")
            }
            Prop::NextTime(n, _, p) => {
                // The monitor decides at attempt+window,
                // by which the tick has occurred: weak
                // and strong agree here.
                prop_expr(p, d + *n as i64, by_leaf, leaf_at)?
            }
            Prop::DisableIf(..) => {
                // Not-false form of the async-abort pair:
                // an aborted attempt does not fail. The
                // hit form is the pair's true arm (see
                // emit_monitor bad/hit split).
                let w = prop.window().ok_or_else(|| {
                    "monitor: disable iff over unbounded property has no finite window (refused by name)"
                        .to_string()
                })? as i64;
                let (_, bad) = prop_pair(prop, d, d + w, by_leaf, leaf_at)?;
                format!("(!{bad})")
            }
            Prop::Abort(_, _, _) => {
                // Not-false form of the abort pair, like
                // disable iff above.
                let w = prop.window().ok_or_else(|| {
                    "monitor: abort operator over unbounded property has no finite window (refused by name)"
                        .to_string()
                })? as i64;
                let (_, bad) = prop_pair(prop, d, d + w, by_leaf, leaf_at)?;
                format!("(!{bad})")
            }
            Prop::SeqStrength(_, seq) => {
                // Bounded sequence: weak/strong agree at
                // the monitor deciding cycle. A liveness
                // sequence refuses in the recursion /
                // monitor window.
                prop_expr(seq, d, by_leaf, leaf_at)?
            }
            Prop::RangedAlways(m, n, _, p) => match n {
                Some(n) => {
                    let parts: Result<Vec<_>, _> = (*m..=*n)
                        .map(|k| prop_expr(p, d + k as i64, by_leaf, leaf_at))
                        .collect();
                    format!("({})", parts?.join(" && "))
                }
                None => {
                    return Err(
                        "monitor: always [m:$] is liveness with no finite window (refused by name; native SVA emission, ranking discharge, or Büchi product for the LTL forms)"
                            .into(),
                    )
                }
            },
            Prop::RangedEventually(m, n, _, p) => match n {
                Some(n) => {
                    let parts: Result<Vec<_>, _> = (*m..=*n)
                        .map(|k| prop_expr(p, d + k as i64, by_leaf, leaf_at))
                        .collect();
                    format!("({})", parts?.join(" || "))
                }
                None => {
                    return Err(
                        "monitor: s_eventually [m:$] is liveness with no finite window (refused by name; native SVA emission, ranking discharge, or Büchi product for the LTL forms)"
                            .into(),
                    )
                }
            },
            Prop::PastEnabled(..) => return Err("monitor: $past(expr, n, enable) gating expression has unbounded history search in streaming RTL (refused by name; SMT compilation, evaluator and native SVA are exact)".into()),
            Prop::Past(p) => {
                if p.admits_empty() {
                    return Err(
                        "monitor: $past of an empty-match sequence (named refusal)"
                            .into(),
                    );
                }
                prop_expr(p, d - 1, by_leaf, leaf_at)?
            }
            Prop::SysFn(kind, e) => {
                use crate::prop::SysFn;
                let leaf_expr = |name: &str, off: i64| {
                    Ok::<String, String>(leaf_at(name, off))
                };
                let (cur, w, _) =
                    arith_expr_sv(e, by_leaf, &leaf_expr, None, d, false)?;
                let lsb = |v: &str| -> String {
                    if w <= 1 {
                        v.to_string()
                    } else {
                        format!("({v})[0]")
                    }
                };
                match kind {
                    SysFn::Rose => {
                        let (prev, _, _) = arith_expr_sv(
                            e,
                            by_leaf,
                            &leaf_expr,
                            None,
                            d - 1,
                            false,
                        )?;
                        format!("({} && !{})", lsb(&cur), lsb(&prev))
                    }
                    SysFn::Fell => {
                        let (prev, _, _) = arith_expr_sv(
                            e,
                            by_leaf,
                            &leaf_expr,
                            None,
                            d - 1,
                            false,
                        )?;
                        format!("(!{} && {})", lsb(&cur), lsb(&prev))
                    }
                    SysFn::Stable => {
                        let (prev, _, _) = arith_expr_sv(
                            e,
                            by_leaf,
                            &leaf_expr,
                            None,
                            d - 1,
                            false,
                        )?;
                        format!("({cur} == {prev})")
                    }
                    SysFn::Changed => {
                        let (prev, _, _) = arith_expr_sv(
                            e,
                            by_leaf,
                            &leaf_expr,
                            None,
                            d - 1,
                            false,
                        )?;
                        format!("({cur} != {prev})")
                    }
                    SysFn::OneHot => format!("$onehot({cur})"),
                    SysFn::OneHot0 => format!("$onehot0({cur})"),
                    // Spelled natively: a 4-state simulator
                    // sees X/Z at the leaf boundary; the
                    // 2-state evaluator/SMT value is false
                    // (named boundary). Verilator folds X
                    // to 2-state (checked 5.055).
                    SysFn::IsUnknown => format!("$isunknown({cur})"),
                }
            }
            Prop::GotoUnbounded(..)
            | Prop::GotoRange(..)
            | Prop::NonConsecutiveRange(..)
            | Prop::NonConsecutiveUnbounded(..) => {
                return Err(
                    "monitor: unbounded goto [->n] / occurrence-range [->lo:hi]/[=lo:hi] / unbounded non-consecutive [=n]/[=n:$] is liveness with no finite window (refused by name; native SVA emission or ranking discharge prove_goto_ranked/prove_nonconsecutive_ranked in crate::ltl; cycle-bounded form spells [->n within bound])"
                        .to_string(),
                )
            }
            Prop::Repeat(_, _, None) | Prop::Concat(_, _, None, _) => {
                return Err(
                    "monitor: liveness sequence (unbounded repetition [*m:$]/[*]/[+] or unbounded delay ##[*]/##[+]/##[m:$]) has no finite window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                        .to_string(),
                )
            }
            Prop::Goto(..)
            | Prop::NonConsecutive(..)
            | Prop::Repeat(..)
            | Prop::SeqAnd(..)
            | Prop::SeqOr(..)
            | Prop::Concat(..)
            | Prop::Intersect(..)
            | Prop::Throughout(..)
            | Prop::Within(..)
            | Prop::FirstMatch(_) => {
                if let Some(e) = prop.breadth_error() {
                    return Err(format!("monitor: {e}"));
                }
                let w = prop.window().ok_or_else(|| {
                    "monitor: sequence is liveness (unbounded repetition/delay/goto/non-consecutive operand) with no finite window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)".to_string()
                })? as i64;
                if w > 128 {
                    return Err(format!(
                        "monitor: sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                let mut parts: Vec<String> = (0..=w)
                    .map(|o| seq_end_expr(prop, d, d + o, by_leaf, leaf_at))
                    .collect::<Result<_, _>>()?;
                if prop.admits_empty() {
                    parts.push("1'b1".to_string());
                }
                format!("({})", parts.join(" || "))
            }
            Prop::Triggered(seq) => {
                if let Some(e) = prop.breadth_error() {
                    return Err(format!("monitor: {e}"));
                }
                let w = seq.window().unwrap() as i64;
                if w > 128 {
                    return Err(format!(
                        "monitor: .triggered sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                // True at d iff a match starting at
                // d-k (k <= window) ends at d. Attempts
                // before cycle past are invalid, so no
                // pre-trace start is ever consulted.
                let parts: Result<Vec<_>, _> = (0..=w)
                    .map(|k| seq_end_expr(seq, d - k, d, by_leaf, leaf_at))
                    .collect();
                format!("({})", parts?.join(" || "))
            }
            Prop::Always(p) => prop_expr(p, d, by_leaf, leaf_at)?,
            Prop::Clocked(ev, p) if ev.is_single_tick() => {
                prop_expr(p, d, by_leaf, leaf_at)?
            }
            Prop::Clocked(_, _) | Prop::Matched(_) | Prop::InChecker(_, _) => {
                return Err(format!(
                    "monitor: {}",
                    prop.native_only_error().unwrap()
                ));
            }
            Prop::StrongEventually(_)
            | Prop::StrongAlways(_)
            | Prop::StrongUntil(..)
            | Prop::WeakUntil(..)
            | Prop::UntilWith(..)
            | Prop::StrongUntilWith(..) => {
                return Err(
                    "monitor: liveness property has no finite window (refused by name)"
                        .to_string(),
                )
            }
        })
    }

    // Three-valued decided pair as SV formulas, mirroring
    // Prop::compile_decided: (decided true by horizon,
    // decided false by horizon) for an attempt starting at
    // attempt-relative offset `d`. Both low means undecided
    // as of the horizon -- in flight or aborted by
    // disable iff. Monitor bad/hit split on this pair so
    // an aborted attempt is neither.
    fn bool_and(parts: Vec<String>) -> String {
        match parts.len() {
            0 => "1'b1".to_string(),
            1 => parts.into_iter().next().unwrap(),
            _ => format!("({})", parts.join(" && ")),
        }
    }
    fn bool_or(parts: Vec<String>) -> String {
        match parts.len() {
            0 => "1'b0".to_string(),
            1 => parts.into_iter().next().unwrap(),
            _ => format!("({})", parts.join(" || ")),
        }
    }
    fn seq_end_pair(
        prop: &Prop,
        d: i64,
        end: i64,
        horizon: i64,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
        leaf_at: &dyn Fn(&str, i64) -> String,
    ) -> Result<(String, String), String> {
        if end >= d && end - d > 128 {
            return Err(format!(
                "monitor: sequence match-end expansion offset {} exceeds the named cap 128 (refused by name)",
                end - d
            ));
        }
        fn count_eq(
            p: &Prop,
            lo: i64,
            hi: i64,
            horizon: i64,
            target: u32,
            by_leaf: &BTreeMap<&str, &BoundLeaf>,
            leaf_at: &dyn Fn(&str, i64) -> String,
        ) -> Result<(String, String), String> {
            let mut known: Vec<String> = Vec::new();
            let mut unknown: Vec<String> = Vec::new();
            for j in lo..hi {
                let (a, b) = prop_pair(p, j, horizon, by_leaf, leaf_at)?;
                known.push(format!("({a} ? 32'd1 : 32'd0)"));
                unknown.push(format!("((!{a} && !{b}) ? 32'd1 : 32'd0)"));
            }
            let known = if known.is_empty() {
                "32'd0".to_string()
            } else {
                format!("({})", known.join(" + "))
            };
            let unknown = if unknown.is_empty() {
                "32'd0".to_string()
            } else {
                format!("({})", unknown.join(" + "))
            };
            Ok((
                format!("(({known} == 32'd{target}) && ({unknown} == 32'd0))"),
                format!(
                    "(({known} > 32'd{target}) || (({known} + {unknown}) < 32'd{target}))"
                ),
            ))
        }
        fn pair_and(terms: Vec<(String, String)>) -> (String, String) {
            (
                bool_and(terms.iter().map(|(a, _)| a.clone()).collect()),
                bool_or(terms.into_iter().map(|(_, b)| b).collect()),
            )
        }
        fn pair_or(terms: Vec<(String, String)>) -> (String, String) {
            (
                bool_or(terms.iter().map(|(a, _)| a.clone()).collect()),
                bool_and(terms.into_iter().map(|(_, b)| b).collect()),
            )
        }
        Ok(match prop {
            Prop::Leaf { .. }
            | Prop::ArithCmp { .. }
            | Prop::SysFn(..)
            | Prop::Triggered(_) => {
                let (a, b) = prop_pair(prop, d, horizon, by_leaf, leaf_at)?;
                if end == d {
                    (
                        if end <= horizon { a } else { "1'b0".into() },
                        b,
                    )
                } else {
                    ("1'b0".into(), "1'b1".into())
                }
            }
            Prop::Not(p) => {
                if end != d {
                    ("1'b0".into(), "1'b1".into())
                } else if p.window() == Some(0) && !p.admits_empty() {
                    let (a, b) = prop_pair(prop, d, horizon, by_leaf, leaf_at)?;
                    (
                        if end <= horizon { a } else { "1'b0".into() },
                        b,
                    )
                } else {
                    return Err(
                        "monitor: negation of a temporal sequence as sequence operand (named refusal)"
                            .into(),
                    );
                }
            }
            Prop::And(v) => {
                if v.is_empty() {
                    return Ok(if end == d {
                        (
                            if end <= horizon {
                                "1'b1".into()
                            } else {
                                "1'b0".into()
                            },
                            "1'b0".into(),
                        )
                    } else {
                        ("1'b0".into(), "1'b1".into())
                    });
                }
                if end < d {
                    return Ok(("1'b0".into(), "1'b1".into()));
                }
                fn combos(
                    v: &[Prop],
                    span: i64,
                    idx: usize,
                    cur: &mut Vec<Option<i64>>,
                    out: &mut Vec<Vec<Option<i64>>>,
                ) -> Result<(), String> {
                    if out.len() > 4096 {
                        return Err(
                            "monitor: sequence `and` match-end expansion exceeds the named cap 4096 (refused by name)"
                                .into(),
                        );
                    }
                    if idx == v.len() {
                        if cur.iter().flatten().max().copied() == Some(span) {
                            out.push(cur.clone());
                        }
                        return Ok(());
                    }
                    let w = v[idx].window().unwrap_or(0) as i64;
                    let mut options: Vec<Option<i64>> =
                        (0..=w.min(span)).map(Some).collect();
                    if v[idx].admits_empty() {
                        options.push(None);
                    }
                    for o in options {
                        cur.push(o);
                        combos(v, span, idx + 1, cur, out)?;
                        cur.pop();
                    }
                    Ok(())
                }
                let mut assignments = Vec::new();
                combos(v, end - d, 0, &mut Vec::new(), &mut assignments)?;
                let mut terms = Vec::new();
                for assignment in assignments {
                    let mut conj = Vec::new();
                    for (p, o) in v.iter().zip(assignment.iter()) {
                        conj.push(match o {
                            None => ("1'b1".into(), "1'b0".into()),
                            Some(o) => seq_end_pair(
                                p,
                                d,
                                d + o,
                                horizon,
                                by_leaf,
                                leaf_at,
                            )?,
                        });
                    }
                    terms.push(pair_and(conj));
                }
                pair_or(terms)
            }
            Prop::Or(v) => {
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for p in v {
                    let (a, b) = seq_end_pair(p, d, end, horizon, by_leaf, leaf_at)?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                (bool_or(true_terms), bool_and(false_terms))
            }
            Prop::Next(p) => seq_end_pair(
                &Prop::Delay(1, p.clone()),
                d,
                end,
                horizon,
                by_leaf,
                leaf_at,
            )?,
            Prop::Delay(n, p) => {
                if p.admits_empty() && *n >= 1 && end == d + *n as i64 - 1 {
                    (
                        if end <= horizon {
                            "1'b1".into()
                        } else {
                            "1'b0".into()
                        },
                        "1'b0".into(),
                    )
                } else if end < d + *n as i64 {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    seq_end_pair(p, d + *n as i64, end, horizon, by_leaf, leaf_at)?
                }
            }
            Prop::DelayRange(m, n, p) => {
                let mut terms = Vec::new();
                for k in *m..=*n {
                    terms.push(seq_end_pair(
                        &Prop::Delay(k, p.clone()),
                        d,
                        end,
                        horizon,
                        by_leaf,
                        leaf_at,
                    )?);
                }
                pair_or(terms)
            }
            Prop::Eventually(n, p) => seq_end_pair(
                &Prop::DelayRange(0, *n, p.clone()),
                d,
                end,
                horizon,
                by_leaf,
                leaf_at,
            )?,
            Prop::Until(a, b, n) => {
                if end < d || end > d + *n as i64 {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let (bt, bf) = prop_pair(b, end, horizon, by_leaf, leaf_at)?;
                    let mut conj = vec![bt];
                    let mut block = vec![bf];
                    for j in d..end {
                        let (at, af) = prop_pair(a, j, horizon, by_leaf, leaf_at)?;
                        conj.push(at);
                        block.push(af);
                    }
                    (
                        if end <= horizon {
                            bool_and(conj)
                        } else {
                            "1'b0".into()
                        },
                        bool_or(block),
                    )
                }
            }
            Prop::PastEnabled(..) => return Err("monitor: $past(expr, n, enable) gating expression has unbounded history search in streaming RTL (refused by name; SMT compilation, evaluator and native SVA are exact)".into()),
            Prop::Past(p) => {
                if end != d {
                    ("1'b0".into(), "1'b1".into())
                } else if p.window() == Some(0) {
                    let (a, b) = prop_pair(p, d - 1, horizon, by_leaf, leaf_at)?;
                    (
                        if end <= horizon { a } else { "1'b0".into() },
                        b,
                    )
                } else {
                    return Err(
                        "monitor: temporal $past as sequence operand (named refusal)"
                            .into(),
                    );
                }
            }
            Prop::Goto(p, count, bound) => {
                if end < d || end > d + *bound as i64 {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let (pt, pf) = prop_pair(p, end, horizon, by_leaf, leaf_at)?;
                    let (ct, cf) =
                        count_eq(p, d, end, horizon, count - 1, by_leaf, leaf_at)?;
                    (
                        if end <= horizon {
                            bool_and(vec![pt, ct])
                        } else {
                            "1'b0".into()
                        },
                        bool_or(vec![pf, cf]),
                    )
                }
            }
            Prop::GotoUnbounded(p, count) => {
                if end < d {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let (pt, pf) = prop_pair(p, end, horizon, by_leaf, leaf_at)?;
                    let (ct, cf) =
                        count_eq(p, d, end, horizon, count - 1, by_leaf, leaf_at)?;
                    (
                        if end <= horizon {
                            bool_and(vec![pt, ct])
                        } else {
                            "1'b0".into()
                        },
                        bool_or(vec![pf, cf]),
                    )
                }
            }
            Prop::NonConsecutive(p, count, bound) => {
                if end < d || end > d + *bound as i64 {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let (mut kb, mut ub, mut kt, mut ut): (
                        Vec<String>, Vec<String>, Vec<String>, Vec<String>,
                    ) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
                    for j in d..=end {
                        let (a, b) = prop_pair(p, j, horizon, by_leaf, leaf_at)?;
                        let known = format!("({a} ? 32'd1 : 32'd0)");
                        let unknown = format!("((!{a} && !{b}) ? 32'd1 : 32'd0)");
                        kt.push(known.clone());
                        ut.push(unknown.clone());
                        if j < end {
                            kb.push(known);
                            ub.push(unknown);
                        }
                    }
                    let sum = |v: Vec<String>| {
                        if v.is_empty() {
                            "32'd0".to_string()
                        } else {
                            format!("({})", v.join(" + "))
                        }
                    };
                    let (kb, ub, kt, ut) = (sum(kb), sum(ub), sum(kt), sum(ut));
                    let before_total = format!("({kb} + {ub})");
                    let through_total = format!("({kt} + {ut})");
                    let true_e = match Some(*count) {
                        Some(h) => format!(
                            "(({kb} >= 32'd{count}) && ({through_total} <= 32'd{h}))"
                        ),
                        None => format!("({kb} >= 32'd{count})"),
                    };
                    let false_e = match Some(*count) {
                        Some(h) => format!(
                            "(({before_total} < 32'd{count}) || ({kt} > 32'd{h}))"
                        ),
                        None => format!("({before_total} < 32'd{count})"),
                    };
                    (
                        if end <= horizon { true_e } else { "1'b0".into() },
                        false_e,
                    )
                }
            }
            Prop::Intersect(a, b) => {
                let (at, af) = seq_end_pair(a, d, end, horizon, by_leaf, leaf_at)?;
                let (bt, bf) = seq_end_pair(b, d, end, horizon, by_leaf, leaf_at)?;
                (bool_and(vec![at, bt]), bool_or(vec![af, bf]))
            }
            Prop::Throughout(e, seq) => {
                let (st, sf) = seq_end_pair(seq, d, end, horizon, by_leaf, leaf_at)?;
                let mut conj = vec![st];
                let mut block = vec![sf];
                if end >= d {
                    for j in d..=end {
                        let (et, ef) = prop_pair(e, j, horizon, by_leaf, leaf_at)?;
                        conj.push(et);
                        block.push(ef);
                    }
                }
                (bool_and(conj), bool_or(block))
            }
            Prop::Within(inner, outer) => {
                let (ot, of) =
                    seq_end_pair(outer, d, end, horizon, by_leaf, leaf_at)?;
                let mut contained_t = Vec::new();
                let mut contained_f = Vec::new();
                if inner.admits_empty() {
                    contained_t.push("1'b1".into());
                    contained_f.push("1'b0".into());
                }
                if end >= d {
                    for s0 in d..=end {
                        for e0 in s0..=end {
                            let (a, b) = seq_end_pair(
                                inner, s0, e0, horizon, by_leaf, leaf_at,
                            )?;
                            contained_t.push(a);
                            contained_f.push(b);
                        }
                    }
                }
                (
                    bool_and(vec![ot, bool_or(contained_t)]),
                    bool_or(vec![of, bool_and(contained_f)]),
                )
            }
            Prop::FirstMatch(p) => {
                if p.admits_empty() {
                    return Ok(("1'b0".into(), "1'b1".into()));
                }
                let (ht, hf) = seq_end_pair(p, d, end, horizon, by_leaf, leaf_at)?;
                let mut earlier_t = Vec::new();
                let mut earlier_f = Vec::new();
                for j in d..end {
                    let (a, b) = seq_end_pair(p, d, j, horizon, by_leaf, leaf_at)?;
                    earlier_t.push(a);
                    earlier_f.push(b);
                }
                (
                    bool_and(vec![ht, bool_and(earlier_f)]),
                    bool_or(vec![hf, bool_or(earlier_t)]),
                )
            }
            Prop::GotoRange(p, lo, hi) => {
                if end < d {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let mut terms = Vec::new();
                    for k in *lo..=*hi {
                        if k == 0 {
                            continue;
                        }
                        let (pt, pf) =
                            prop_pair(p, end, horizon, by_leaf, leaf_at)?;
                        let (ct, cf) = count_eq(
                            p,
                            d,
                            end,
                            horizon,
                            k - 1,
                            by_leaf,
                            leaf_at,
                        )?;
                        terms.push((
                            if end <= horizon {
                                bool_and(vec![pt, ct])
                            } else {
                                "1'b0".into()
                            },
                            bool_or(vec![pf, cf]),
                        ));
                    }
                    pair_or(terms)
                }
            }
            Prop::NonConsecutiveRange(p, lo, hi) => {
                if end < d {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let (mut kb, mut ub, mut kt, mut ut): (
                        Vec<String>, Vec<String>, Vec<String>, Vec<String>,
                    ) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
                    for j in d..=end {
                        let (a, b) = prop_pair(p, j, horizon, by_leaf, leaf_at)?;
                        let known = format!("({a} ? 32'd1 : 32'd0)");
                        let unknown = format!("((!{a} && !{b}) ? 32'd1 : 32'd0)");
                        kt.push(known.clone());
                        ut.push(unknown.clone());
                        if j < end {
                            kb.push(known);
                            ub.push(unknown);
                        }
                    }
                    let sum = |v: Vec<String>| {
                        if v.is_empty() {
                            "32'd0".to_string()
                        } else {
                            format!("({})", v.join(" + "))
                        }
                    };
                    let (kb, ub, kt, ut) = (sum(kb), sum(ub), sum(kt), sum(ut));
                    let before_total = format!("({kb} + {ub})");
                    let through_total = format!("({kt} + {ut})");
                    let true_e = match Some(*hi) {
                        Some(h) => format!(
                            "(({kb} >= 32'd{lo}) && ({through_total} <= 32'd{h}))"
                        ),
                        None => format!("({kb} >= 32'd{lo})"),
                    };
                    let false_e = match Some(*hi) {
                        Some(h) => format!(
                            "(({before_total} < 32'd{lo}) || ({kt} > 32'd{h}))"
                        ),
                        None => format!("({before_total} < 32'd{lo})"),
                    };
                    (
                        if end <= horizon { true_e } else { "1'b0".into() },
                        false_e,
                    )
                }
            }
            Prop::NonConsecutiveUnbounded(p, lo, hi) => {
                if end < d {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let (mut kb, mut ub, mut kt, mut ut): (
                        Vec<String>, Vec<String>, Vec<String>, Vec<String>,
                    ) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
                    for j in d..=end {
                        let (a, b) = prop_pair(p, j, horizon, by_leaf, leaf_at)?;
                        let known = format!("({a} ? 32'd1 : 32'd0)");
                        let unknown = format!("((!{a} && !{b}) ? 32'd1 : 32'd0)");
                        kt.push(known.clone());
                        ut.push(unknown.clone());
                        if j < end {
                            kb.push(known);
                            ub.push(unknown);
                        }
                    }
                    let sum = |v: Vec<String>| {
                        if v.is_empty() {
                            "32'd0".to_string()
                        } else {
                            format!("({})", v.join(" + "))
                        }
                    };
                    let (kb, ub, kt, ut) = (sum(kb), sum(ub), sum(kt), sum(ut));
                    let before_total = format!("({kb} + {ub})");
                    let through_total = format!("({kt} + {ut})");
                    let true_e = match *hi {
                        Some(h) => format!(
                            "(({kb} >= 32'd{lo}) && ({through_total} <= 32'd{h}))"
                        ),
                        None => format!("({kb} >= 32'd{lo})"),
                    };
                    let false_e = match *hi {
                        Some(h) => format!(
                            "(({before_total} < 32'd{lo}) || ({kt} > 32'd{h}))"
                        ),
                        None => format!("({before_total} < 32'd{lo})"),
                    };
                    (
                        if end <= horizon { true_e } else { "1'b0".into() },
                        false_e,
                    )
                }
            }
            Prop::Repeat(p, lo, hi) => {
                if end < d || *hi == Some(0) {
                    ("1'b0".into(), "1'b1".into())
                } else if p.window() == Some(0) && !p.admits_empty() {
                    let count = (end - d + 1) as u32;
                    if count < *lo || hi.map(|h| count > h).unwrap_or(false) {
                        ("1'b0".into(), "1'b1".into())
                    } else {
                        let mut terms = Vec::new();
                        for j in d..=end {
                            terms.push(prop_pair(p, j, horizon, by_leaf, leaf_at)?);
                        }
                        pair_and(terms)
                    }
                } else {
                    let span = (end - d + 1) as usize;
                    let k_max = hi
                        .unwrap_or(span as u32)
                        .min(span as u32)
                        .min(64);
                    if *lo > k_max {
                        ("1'b0".into(), "1'b1".into())
                    } else if (k_max as usize) * span * span > 262_144 {
                        return Err(
                            "monitor: consecutive repetition match-end expansion exceeds the named cap 262144 (refused by name)"
                                .into(),
                        );
                    } else {
                        fn exact(
                            p: &Prop,
                            k: u32,
                            s0: i64,
                            e0: i64,
                            horizon: i64,
                            by_leaf: &BTreeMap<&str, &BoundLeaf>,
                            leaf_at: &dyn Fn(&str, i64) -> String,
                            memo: &mut BTreeMap<
                                (u32, i64, i64),
                                (String, String),
                            >,
                        ) -> Result<(String, String), String> {
                            if k == 0 || e0 < s0 {
                                return Ok(("1'b0".into(), "1'b1".into()));
                            }
                            if let Some(v) = memo.get(&(k, s0, e0)) {
                                return Ok(v.clone());
                            }
                            let v = if k == 1 {
                                seq_end_pair(p, s0, e0, horizon, by_leaf, leaf_at)?
                            } else {
                                let mut terms = Vec::new();
                                for mid in s0..e0 {
                                    let a = seq_end_pair(
                                        p, s0, mid, horizon, by_leaf, leaf_at,
                                    )?;
                                    let b = exact(
                                        p,
                                        k - 1,
                                        mid + 1,
                                        e0,
                                        horizon,
                                        by_leaf,
                                        leaf_at,
                                        memo,
                                    )?;
                                    terms.push(pair_and(vec![a, b]));
                                }
                                pair_or(terms)
                            };
                            memo.insert((k, s0, e0), v.clone());
                            Ok(v)
                        }
                        let mut memo = BTreeMap::new();
                        let mut terms = Vec::new();
                        for k in (*lo).max(1)..=k_max {
                            terms.push(exact(
                                p, k, d, end, horizon, by_leaf, leaf_at,
                                &mut memo,
                            )?);
                        }
                        pair_or(terms)
                    }
                }
            }
            Prop::SeqAnd(a, b) => {
                if end < d {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let mut options_a: Vec<Option<i64>> =
                        (d..=end).map(Some).collect();
                    if a.admits_empty() {
                        options_a.push(None);
                    }
                    let mut options_b: Vec<Option<i64>> =
                        (d..=end).map(Some).collect();
                    if b.admits_empty() {
                        options_b.push(None);
                    }
                    let mut terms = Vec::new();
                    for x in &options_a {
                        for y in &options_b {
                            let max_end = match (x, y) {
                                (Some(u), Some(v)) => Some((*u).max(*v)),
                                (Some(u), None) => Some(*u),
                                (None, Some(v)) => Some(*v),
                                (None, None) => None,
                            };
                            if max_end != Some(end) {
                                continue;
                            }
                            let ta = match x {
                                None => ("1'b1".into(), "1'b0".into()),
                                Some(u) => seq_end_pair(
                                    a, d, *u, horizon, by_leaf, leaf_at,
                                )?,
                            };
                            let tb = match y {
                                None => ("1'b1".into(), "1'b0".into()),
                                Some(v) => seq_end_pair(
                                    b, d, *v, horizon, by_leaf, leaf_at,
                                )?,
                            };
                            terms.push(pair_and(vec![ta, tb]));
                        }
                    }
                    pair_or(terms)
                }
            }
            Prop::SeqOr(a, b) => pair_or(vec![
                seq_end_pair(a, d, end, horizon, by_leaf, leaf_at)?,
                seq_end_pair(b, d, end, horizon, by_leaf, leaf_at)?,
            ]),
            Prop::Concat(a, lo, hi, b) => {
                if end < d {
                    ("1'b0".into(), "1'b1".into())
                } else {
                    let mut left_options: Vec<Option<i64>> =
                        (d..=end).map(Some).collect();
                    if a.admits_empty() {
                        left_options.push(None);
                    }
                    let span = (end - d) as u32;
                    let k_max = hi.unwrap_or(span + 2).min(span + 2);
                    let mut terms = Vec::new();
                    for left in &left_options {
                        let len_left = match left {
                            None => 0i64,
                            Some(e) => e - d + 1,
                        };
                        for k in *lo..=k_max.max(*lo) {
                            if len_left == 0 && k == 0 {
                                continue;
                            }
                            let s0 = d + len_left + k as i64 - 1;
                            let left_term = match left {
                                None => ("1'b1".into(), "1'b0".into()),
                                Some(e) => seq_end_pair(
                                    a, d, *e, horizon, by_leaf, leaf_at,
                                )?,
                            };
                            if s0 <= end {
                                let total = len_left + k as i64
                                    + (end - s0 + 1) - 1;
                                if d + total - 1 == end {
                                    let right = seq_end_pair(
                                        b, s0, end, horizon, by_leaf, leaf_at,
                                    )?;
                                    terms.push(pair_and(vec![
                                        left_term.clone(),
                                        right,
                                    ]));
                                }
                            }
                            if b.admits_empty() && k >= 1 {
                                let total = len_left + k as i64 - 1;
                                if total >= 1 && d + total - 1 == end {
                                    let (lt, lf) = left_term;
                                    terms.push((
                                        if end <= horizon {
                                            lt
                                        } else {
                                            "1'b0".into()
                                        },
                                        lf,
                                    ));
                                }
                            }
                        }
                    }
                    pair_or(terms)
                }
            }
            _ => {
                return Err(format!(
                    "monitor: property form {prop:?} is not a bounded sequence operand (named refusal; no match end)"
                ))
            }
        })
    }
    // Synthetic enabled-past valid signals an arithmetic
    // expression depends on at attempt-relative offset
    // `off` (Past shifts the offset). A comparison over
    // an undecided enabled-past operand is undecided in
    // the pair, never decided by the register's zero.
    fn expr_defined(
        e: &crate::prop::PropExpr,
        off: i64,
        leaf_at: &dyn Fn(&str, i64) -> String,
    ) -> Vec<String> {
        use crate::prop::PropExpr;
        match e {
            PropExpr::Leaf(name) if name.starts_with("__pe") => {
                vec![leaf_at(&format!("{name}_valid"), off)]
            }
            PropExpr::Past(x, n) => expr_defined(x, off - *n as i64, leaf_at),
            PropExpr::Neg(x)
            | PropExpr::Typed(x, ..)
            | PropExpr::BitNot(x)
            | PropExpr::Reduce(_, x)
            | PropExpr::CountOnes(x) => expr_defined(x, off, leaf_at),
            PropExpr::Bin(_, a, b) | PropExpr::Select(a, b, _) => {
                let mut v = expr_defined(a, off, leaf_at);
                v.extend(expr_defined(b, off, leaf_at));
                v
            }
            PropExpr::Ternary(c, a, b) => {
                let mut v = prop_defined(c, off, leaf_at);
                v.extend(expr_defined(a, off, leaf_at));
                v.extend(expr_defined(b, off, leaf_at));
                v
            }
            PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => v
                .iter()
                .flat_map(|x| expr_defined(x, off, leaf_at))
                .collect(),
            _ => Vec::new(),
        }
    }
    fn prop_defined(
        prop: &Prop,
        off: i64,
        leaf_at: &dyn Fn(&str, i64) -> String,
    ) -> Vec<String> {
        match prop {
            Prop::Leaf { name, .. } if name.starts_with("__pe") => {
                vec![leaf_at(&format!("{name}_valid"), off)]
            }
            Prop::ArithCmp { lhs, rhs, .. } => {
                let mut v = expr_defined(lhs, off, leaf_at);
                v.extend(expr_defined(rhs, off, leaf_at));
                v
            }
            Prop::SysFn(_, e) => expr_defined(e, off, leaf_at),
            Prop::Not(p) | Prop::Past(p) => {
                let shift = if matches!(prop, Prop::Past(_)) { 1 } else { 0 };
                prop_defined(p, off - shift, leaf_at)
            }
            Prop::And(v) | Prop::Or(v) => v
                .iter()
                .flat_map(|p| prop_defined(p, off, leaf_at))
                .collect(),
            Prop::Implies(a, b) | Prop::Iff(a, b) => {
                let mut v = prop_defined(a, off, leaf_at);
                v.extend(prop_defined(b, off, leaf_at));
                v
            }
            _ => Vec::new(),
        }
    }
    fn prop_pair(
        prop: &Prop,
        d: i64,
        horizon: i64,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
        leaf_at: &dyn Fn(&str, i64) -> String,
    ) -> Result<(String, String), String> {
        if d > horizon {
            return Ok(("1'b0".into(), "1'b0".into()));
        }
        if let Some(e) = prop.breadth_error() {
            return Err(format!("monitor: {e}"));
        }
        Ok(match prop {
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => {
                let e = prop_expr(prop, d, by_leaf, leaf_at)?;
                let defs = prop_defined(prop, d, leaf_at);
                if defs.is_empty() {
                    (e.clone(), format!("(!{e})"))
                } else {
                    let gate = bool_and(defs);
                    (
                        format!("({gate} && {e})"),
                        format!("({gate} && !{e})"),
                    )
                }
            }
            Prop::Triggered(seq) => {
                // Match-end pair over every start that can
                // end at d; an undecided enabled-past
                // operand inside the sequence keeps the
                // attempt undecided instead of reading
                // the register's zero as a non-match.
                let w = seq.window().ok_or_else(|| {
                    "monitor: .triggered sequence is liveness (named refusal)"
                        .to_string()
                })? as i64;
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for k in 0..=w {
                    let (a, b) =
                        seq_end_pair(seq, d - k, d, horizon, by_leaf, leaf_at)?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                (bool_or(true_terms), bool_and(false_terms))
            }
            Prop::Not(p) => {
                let (a, b) = prop_pair(p, d, horizon, by_leaf, leaf_at)?;
                (b, a)
            }
            Prop::And(v) => {
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for p in v {
                    let (a, b) = prop_pair(p, d, horizon, by_leaf, leaf_at)?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                (bool_and(true_terms), bool_or(false_terms))
            }
            Prop::Or(v) => {
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for p in v {
                    let (a, b) = prop_pair(p, d, horizon, by_leaf, leaf_at)?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                (bool_or(true_terms), bool_and(false_terms))
            }
            Prop::Next(p) => prop_pair(p, d + 1, horizon, by_leaf, leaf_at)?,
            Prop::Delay(n, p) => {
                prop_pair(p, d + *n as i64, horizon, by_leaf, leaf_at)?
            }
            Prop::DelayRange(m, n, p) => {
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for k in *m..=*n {
                    let (a, b) =
                        prop_pair(p, d + k as i64, horizon, by_leaf, leaf_at)?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                (bool_or(true_terms), bool_and(false_terms))
            }
            Prop::Eventually(n, p) => prop_pair(
                &Prop::DelayRange(0, *n, p.clone()),
                d,
                horizon,
                by_leaf,
                leaf_at,
            )?,
            Prop::Until(a, b, n) => {
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for k in 0..=*n {
                    let (bt, bf) =
                        prop_pair(b, d + k as i64, horizon, by_leaf, leaf_at)?;
                    let mut conj = vec![bt];
                    let mut block = vec![bf];
                    for j in 0..k {
                        let (at, af) =
                            prop_pair(a, d + j as i64, horizon, by_leaf, leaf_at)?;
                        conj.push(at);
                        block.push(af);
                    }
                    true_terms.push(bool_and(conj));
                    false_terms.push(bool_or(block));
                }
                (bool_or(true_terms), bool_and(false_terms))
            }
            Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
                let shift = if matches!(prop, Prop::NonOverlap(..)) {
                    1
                } else {
                    0
                };
                if a.is_sequence_form() {
                    // Consequent at each antecedent match end.
                    let w = a.window().ok_or_else(|| {
                        "monitor: sequence implication antecedent is liveness (unbounded goto/repetition/delay/non-consecutive) with no finite monitor window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                            .to_string()
                    })? as i64;
                    if w > 128 {
                        return Err(format!(
                            "monitor: sequence implication antecedent window {w} exceeds the named expansion cap 128 (refused by name)"
                        ));
                    }
                    let mut true_terms = Vec::new();
                    let mut false_terms = Vec::new();
                    for o in 0..=w {
                        let (et, ef) =
                            seq_end_pair(a, d, d + o, horizon, by_leaf, leaf_at)?;
                        let (bt, bf) =
                            prop_pair(b, d + o + shift, horizon, by_leaf, leaf_at)?;
                        true_terms.push(bool_or(vec![ef, bt]));
                        false_terms.push(bool_and(vec![et, bf]));
                    }
                    (bool_and(true_terms), bool_or(false_terms))
                } else {
                    let (at, af) = prop_pair(a, d, horizon, by_leaf, leaf_at)?;
                    let (bt, bf) =
                        prop_pair(b, d + shift, horizon, by_leaf, leaf_at)?;
                    (
                        bool_or(vec![af, bool_and(vec![at.clone(), bt])]),
                        bool_and(vec![at, bf]),
                    )
                }
            }
            Prop::FollowedBy(overlap, a, b) => {
                // Existential dual of the implication pair.
                let op = if *overlap { "#-#" } else { "#=#" };
                let shift = if *overlap { 0 } else { 1 };
                let w = a.window().ok_or_else(|| {
                    format!(
                        "monitor: followed-by {op} sequence is liveness (unbounded goto/repetition/delay/non-consecutive) with no finite monitor window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                    )
                })? as i64;
                if w > 128 {
                    return Err(format!(
                        "monitor: followed-by {op} sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for o in 0..=w {
                    let (et, ef) =
                        seq_end_pair(a, d, d + o, horizon, by_leaf, leaf_at)?;
                    let (bt, bf) =
                        prop_pair(b, d + o + shift, horizon, by_leaf, leaf_at)?;
                    true_terms.push(bool_and(vec![et, bt]));
                    false_terms.push(bool_or(vec![ef, bf]));
                }
                (bool_or(true_terms), bool_and(false_terms))
            }
            Prop::Implies(a, b) => {
                let (at, af) = prop_pair(a, d, horizon, by_leaf, leaf_at)?;
                let (bt, bf) = prop_pair(b, d, horizon, by_leaf, leaf_at)?;
                (
                    bool_or(vec![af, bool_and(vec![at.clone(), bt])]),
                    bool_and(vec![at, bf]),
                )
            }
            Prop::Iff(a, b) => {
                let (at, af) = prop_pair(a, d, horizon, by_leaf, leaf_at)?;
                let (bt, bf) = prop_pair(b, d, horizon, by_leaf, leaf_at)?;
                (
                    bool_or(vec![
                        bool_and(vec![at.clone(), bt.clone()]),
                        bool_and(vec![af.clone(), bf.clone()]),
                    ]),
                    bool_or(vec![
                        bool_and(vec![at, bf]),
                        bool_and(vec![af, bt]),
                    ]),
                )
            }
            Prop::If(c, p, q) => {
                let (ct, cf) = prop_pair(c, d, horizon, by_leaf, leaf_at)?;
                let (pt, pf) = prop_pair(p, d, horizon, by_leaf, leaf_at)?;
                let (qt, qf) = match q {
                    Some(q) => prop_pair(q, d, horizon, by_leaf, leaf_at)?,
                    None => ("1'b1".to_string(), "1'b0".to_string()),
                };
                (
                    bool_or(vec![
                        bool_and(vec![ct.clone(), pt]),
                        bool_and(vec![cf.clone(), qt]),
                    ]),
                    bool_or(vec![
                        bool_and(vec![ct, pf]),
                        bool_and(vec![cf, qf]),
                    ]),
                )
            }
            Prop::Case(e, items, default) => {
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                let mut earlier_false: Vec<String> = Vec::new();
                for (values, p) in items {
                    let mut match_true = Vec::new();
                    let mut match_false = Vec::new();
                    for v in values {
                        let eq = Prop::ArithCmp {
                            lhs: e.clone(),
                            op: "==",
                            rhs: v.clone(),
                        };
                        let (a, b) =
                            prop_pair(&eq, d, horizon, by_leaf, leaf_at)?;
                        match_true.push(a);
                        match_false.push(b);
                    }
                    let (pt, pf) =
                        prop_pair(p, d, horizon, by_leaf, leaf_at)?;
                    let mut conj_t = vec![bool_or(match_true.clone())];
                    conj_t.extend(earlier_false.iter().cloned());
                    conj_t.push(pt);
                    true_terms.push(bool_and(conj_t));
                    let mut conj_f = vec![bool_or(match_true)];
                    conj_f.extend(earlier_false.iter().cloned());
                    conj_f.push(pf);
                    false_terms.push(bool_and(conj_f));
                    earlier_false.push(bool_and(match_false));
                }
                let (dt, df) = match default {
                    Some(q) => prop_pair(q, d, horizon, by_leaf, leaf_at)?,
                    None => ("1'b1".to_string(), "1'b0".to_string()),
                };
                let mut conj_t = earlier_false.clone();
                conj_t.push(dt);
                true_terms.push(bool_and(conj_t));
                let mut conj_f = earlier_false;
                conj_f.push(df);
                false_terms.push(bool_and(conj_f));
                (bool_or(true_terms), bool_or(false_terms))
            }
            Prop::NextTime(n, _, p) => {
                prop_pair(p, d + *n as i64, horizon, by_leaf, leaf_at)?
            }
            Prop::DisableIf(c, p) => {
                // Async abort, decision-time exact (mirrors
                // Prop::compile_decided): decides at the
                // first cycle p decides, only if c is
                // decided false on every cycle through it.
                let scan_end = match p.window() {
                    Some(w) => {
                        if w > 128 {
                            return Err(format!(
                                "monitor: disable iff body window {w} exceeds the named expansion cap 128 (refused by name; evaluator/native SVA have no cap)"
                            ));
                        }
                        horizon.min(d + w as i64)
                    }
                    None => {
                        return Err(
                            "monitor: disable iff over unbounded property has no finite window (refused by name; native SVA emission, ranking discharge, or Büchi product for the LTL forms)"
                                .to_string(),
                        )
                    }
                };
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for dd in d..=scan_end {
                    let (pt, pf) = prop_pair(p, d, dd, by_leaf, leaf_at)?;
                    let (pt_prev, pf_prev) = if dd == d {
                        ("1'b0".to_string(), "1'b0".to_string())
                    } else {
                        prop_pair(p, d, dd - 1, by_leaf, leaf_at)?
                    };
                    let mut no_abort = Vec::new();
                    for k in d..=dd {
                        no_abort.push(prop_pair(c, k, k, by_leaf, leaf_at)?.1);
                    }
                    let first = bool_and(vec![
                        format!("(!{pt_prev})"),
                        format!("(!{pf_prev})"),
                        bool_and(no_abort),
                    ]);
                    true_terms.push(bool_and(vec![pt, first.clone()]));
                    false_terms.push(bool_and(vec![pf, first]));
                }
                (bool_or(true_terms), bool_or(false_terms))
            }
            Prop::Abort(kind, c, p) => {
                // Abort with a verdict, decision-time
                // exact (mirrors Prop::compile_decided).
                let w = match p.window() {
                    Some(w) => {
                        if w > 128 {
                            return Err(format!(
                                "monitor: {} body window {w} exceeds the named expansion cap 128 (refused by name; evaluator/native SVA have no cap)",
                                kind.name()
                            ));
                        }
                        w as i64
                    }
                    None => {
                        return Err(format!(
                            "monitor: {} over unbounded property has no finite window (refused by name; native SVA emission, ranking discharge, or Büchi product for the LTL forms)",
                            kind.name()
                        ))
                    }
                };
                let scan_end = horizon.min(d + w);
                let mut abort_terms = Vec::new();
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for dd in d..=scan_end {
                    let (pt, pf) = prop_pair(p, d, dd, by_leaf, leaf_at)?;
                    let (pt_prev, pf_prev) = if dd == d {
                        ("1'b0".to_string(), "1'b0".to_string())
                    } else {
                        prop_pair(p, d, dd - 1, by_leaf, leaf_at)?
                    };
                    let mut no_abort = Vec::new();
                    for k in d..=dd {
                        no_abort.push(prop_pair(c, k, k, by_leaf, leaf_at)?.1);
                    }
                    let first = bool_and(vec![
                        format!("(!{pt_prev})"),
                        format!("(!{pf_prev})"),
                        bool_and(no_abort),
                    ]);
                    true_terms.push(bool_and(vec![pt, first.clone()]));
                    false_terms.push(bool_and(vec![pf, first]));
                    let ct = prop_pair(c, dd, dd, by_leaf, leaf_at)?.0;
                    abort_terms.push(bool_and(vec![
                        ct,
                        format!("(!{pt_prev})"),
                        format!("(!{pf_prev})"),
                    ]));
                }
                let abort_e = bool_or(abort_terms);
                if kind.verdict() {
                    true_terms.push(abort_e);
                } else {
                    false_terms.push(abort_e);
                }
                (bool_or(true_terms), bool_or(false_terms))
            }
            Prop::SeqStrength(_, seq) => {
                prop_pair(seq, d, horizon, by_leaf, leaf_at)?
            }
            Prop::RangedAlways(m, n, _, p) => match n {
                Some(n) => {
                    let mut true_terms = Vec::new();
                    let mut false_terms = Vec::new();
                    for k in *m..=*n {
                        let (a, b) =
                            prop_pair(p, d + k as i64, horizon, by_leaf, leaf_at)?;
                        true_terms.push(a);
                        false_terms.push(b);
                    }
                    (bool_and(true_terms), bool_or(false_terms))
                }
                None => {
                    return Err(
                        "monitor: always [m:$] is liveness with no finite window (refused by name)"
                            .into(),
                    )
                }
            },
            Prop::RangedEventually(m, n, _, p) => match n {
                Some(n) => {
                    let mut true_terms = Vec::new();
                    let mut false_terms = Vec::new();
                    for k in *m..=*n {
                        let (a, b) =
                            prop_pair(p, d + k as i64, horizon, by_leaf, leaf_at)?;
                        true_terms.push(a);
                        false_terms.push(b);
                    }
                    (bool_or(true_terms), bool_and(false_terms))
                }
                None => {
                    return Err(
                        "monitor: s_eventually [m:$] is liveness with no finite window (refused by name)"
                            .into(),
                    )
                }
            },
            Prop::PastEnabled(..) => return Err("monitor: $past(expr, n, enable) gating expression has unbounded history search in streaming RTL (refused by name; SMT compilation, evaluator and native SVA are exact)".into()),
            Prop::Past(p) => prop_pair(p, d - 1, horizon, by_leaf, leaf_at)?,
            Prop::Clocked(ev, p) if ev.is_single_tick() => {
                prop_pair(p, d, horizon, by_leaf, leaf_at)?
            }
            Prop::Clocked(_, _) | Prop::Matched(_) | Prop::InChecker(_, _) => {
                return Err(format!(
                    "monitor: {}",
                    prop.native_only_error().unwrap()
                ));
            }
            // Monitor attempt semantics: always unwraps
            // per attempt (top-level in emit_monitor,
            // nested here mirrors prop_expr).
            Prop::Always(p) => prop_pair(p, d, horizon, by_leaf, leaf_at)?,
            Prop::StrongEventually(_)
            | Prop::StrongAlways(_)
            | Prop::StrongUntil(..)
            | Prop::WeakUntil(..)
            | Prop::UntilWith(..)
            | Prop::StrongUntilWith(..)
            | Prop::GotoRange(..)
            | Prop::NonConsecutiveRange(..)
            | Prop::NonConsecutiveUnbounded(..)
            | Prop::GotoUnbounded(..) => {
                return Err(
                    "monitor: liveness property (unbounded goto/occurrence-range/non-consecutive) has no finite window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                        .to_string(),
                )
            }
            Prop::Repeat(_, _, None) | Prop::Concat(_, _, None, _) => {
                return Err(
                    "monitor: liveness sequence (unbounded repetition [*m:$]/[*]/[+] or unbounded delay ##[*]/##[+]/##[m:$]) has no finite window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)"
                        .to_string(),
                )
            }
            Prop::Goto(..)
            | Prop::NonConsecutive(..)
            | Prop::Repeat(..)
            | Prop::SeqAnd(..)
            | Prop::SeqOr(..)
            | Prop::Concat(..)
            | Prop::Intersect(..)
            | Prop::Throughout(..)
            | Prop::Within(..)
            | Prop::FirstMatch(_) => {
                let w = prop.window().ok_or_else(|| {
                    "monitor: sequence is liveness (unbounded repetition/delay/goto/non-consecutive operand) with no finite window (refused by name; native SVA emission, ranking discharge in crate::ltl, or Büchi product in crate::buchi for the LTL forms)".to_string()
                })? as i64;
                if w > 128 {
                    return Err(format!(
                        "monitor: sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for o in 0..=w {
                    let (a, b) =
                        seq_end_pair(prop, d, d + o, horizon, by_leaf, leaf_at)?;
                    true_terms.push(a);
                    false_terms.push(b);
                }
                if prop.admits_empty() {
                    // Empty match: decided true, never false.
                    true_terms.push("1'b1".into());
                    (bool_or(true_terms), "1'b0".into())
                } else {
                    (bool_or(true_terms), bool_and(false_terms))
                }
            }
        })
    }
    // Effective per-attempt property: top-level always and
    // disable-over-always unwrap (monitor attempts every
    // cycle already).
    let effective_owned: Prop;
    let effective: &Prop = match prop {
        Prop::Always(inner) => inner.as_ref(),
        Prop::DisableIf(c, p) if matches!(p.as_ref(), Prop::Always(_)) => {
            match p.as_ref() {
                Prop::Always(inner) => {
                    effective_owned =
                        Prop::DisableIf(c.clone(), inner.clone());
                    &effective_owned
                }
                _ => unreachable!(),
            }
        }
        Prop::Abort(kind, c, p) if matches!(p.as_ref(), Prop::Always(_)) => {
            match p.as_ref() {
                Prop::Always(inner) => {
                    effective_owned =
                        Prop::Abort(*kind, c.clone(), inner.clone());
                    &effective_owned
                }
                _ => unreachable!(),
            }
        }
        p => p,
    };
    let (holds, bad_expr, hit_expr) =
        if effective.contains_disable()
            || effective.contains_abort()
            || !pe_registry.is_empty()
        {
        let (hit, bad) =
            prop_pair(effective, 0, window as i64, &by_leaf, &leaf_at)?;
        (format!("(!{bad})"), bad, hit)
    } else {
        let holds = prop_expr(effective, 0, &by_leaf, &leaf_at)?;
        (holds.clone(), format!("(!{holds})"), holds)
    };

    // Enabled-past sampling expressions, evaluated over
    // the current cycle's leaf presentation (offset =
    // window). An enable that is undecided this cycle
    // (nested enabled-past not yet valid, or $past
    // history before cycle 0) clears the register,
    // matching the evaluator's scan meeting an
    // undecided enable; a decided-true enable samples
    // the operand with its own decidedness bit.
    let cycle_guard = |depth: u32| -> String {
        if depth == 0 {
            "1'b1".to_string()
        } else {
            format!("(cycle_count >= 32'd{depth})")
        }
    };
    let mut pe_sampling: Vec<(String, String, String, String)> = Vec::new();
    for occ in &pe_registry {
        let (et, ef) =
            prop_pair(&occ.enable, window as i64, window as i64, &by_leaf, &leaf_at)?;
        let en_guard = cycle_guard(past_depth(&occ.enable));
        let en_defined = format!("({en_guard} && ({et} || {ef}))");
        let en_true = format!("({en_guard} && {et})");
        let (value, op_defined) = match (&occ.operand_bool, &occ.operand_expr) {
            (Some(operand), None) => {
                let (ot, of) = prop_pair(
                    operand,
                    window as i64,
                    window as i64,
                    &by_leaf,
                    &leaf_at,
                )?;
                let guard = cycle_guard(past_depth(operand));
                (ot.clone(), format!("({guard} && ({ot} || {of}))"))
            }
            (None, Some(operand)) => {
                let leaf_expr = |name: &str, off: i64| {
                    Ok::<String, String>(leaf_at(name, off))
                };
                let (text, _, _) = arith_expr_sv(
                    operand,
                    &by_leaf,
                    &leaf_expr,
                    None,
                    window as i64,
                    false,
                )?;
                let defs = expr_defined(operand, window as i64, &leaf_at);
                let guard = cycle_guard(operand.past_depth());
                let defined = if defs.is_empty() {
                    guard
                } else {
                    format!("({guard} && {})", bool_and(defs))
                };
                (text, defined)
            }
            _ => unreachable!("PeOcc operand is boolean xor arithmetic"),
        };
        pe_sampling.push((en_true, en_defined, value, op_defined));
    }

    let kind_name = named.kind.name();
    let form_name = match named.form {
        StmtForm::Property => "property",
        StmtForm::Sequence => "sequence",
        StmtForm::Immediate => "immediate",
        StmtForm::DeferredZero => "deferred #0",
        StmtForm::DeferredFinal => "deferred final",
    };
    if named.kind == PropKind::Expect && past > 0 {
        return Err(
            "monitor: expect with $past/sampled-value history refused by name (the single attempt at cycle 0 has no history; evaluator verdict is undecided, native SVA disable guard aborts it)"
                .to_string(),
        );
    }
    let mut sv = String::new();
    sv.push_str(&format!(
        "// ratchet-formal monitor (C3): {kind_name} {form_name}{}. Plain RTL;\n\
         // attempt t is decided at cycle t+{window}; bad/hit are combinational\n\
         // during the deciding cycle. Statements under RATCHET_FORMAL_ASSERT.\n",
        named
            .name
            .as_ref()
            .map(|n| format!(" `{n}`"))
            .unwrap_or_default()
    ));
    sv.push_str("`timescale 1ns/1ps\n`default_nettype none\n\n");
    sv.push_str(&format!("module {module} (\n    input logic clk,\n    input logic rst"));
    for leaf in &leaves {
        if leaf.starts_with("__pe") {
            continue;
        }
        let b = by_leaf[leaf.as_str()];
        sv.push_str(&format!(
            ",\n    input {} in_{}",
            logic_decl(b.width),
            sanitize(leaf)
        ));
    }
    sv.push_str(
        ",\n    output logic bad,\n    output logic hit,\n    output logic attempt_valid\n);\n",
    );
    // Enabled-past shift registers: pe{k}_s{i} is the
    // i-th most recent enabled sample (i = 1 newest),
    // pe{k}_v{i} its decidedness, pe{k}_cnt the
    // saturating enabled-tick count since the last
    // undecided enable tick.
    for (k, occ) in pe_registry.iter().enumerate() {
        for i in 1..=occ.n {
            sv.push_str(&format!(
                "    {} pe{k}_s{i};\n    logic pe{k}_v{i};\n",
                logic_decl(occ.width)
            ));
        }
        let cnt_w = 32 - occ.n.leading_zeros();
        sv.push_str(&format!(
            "    logic [{}:0] pe{k}_cnt;\n",
            cnt_w - 1
        ));
        sv.push_str(&format!(
            "    wire {} pe{k}_val = pe{k}_s{};\n",
            logic_decl(occ.width),
            occ.n
        ));
        sv.push_str(&format!(
            "    wire pe{k}_ok = ((pe{k}_cnt >= {cnt_w}'d{}) && pe{k}_v{});\n",
            occ.n, occ.n
        ));
    }
    // Leaf current values + history registers.
    for leaf in &leaves {
        let b = by_leaf[leaf.as_str()];
        let name = sanitize(leaf);
        match b.timing {
            Timing::Comb if leaf.starts_with("__pe") => {
                let src = if let Some(base) = leaf.strip_suffix("_valid") {
                    format!("{}_ok", base.trim_start_matches("__"))
                } else {
                    format!("{}_val", leaf.trim_start_matches("__"))
                };
                sv.push_str(&format!(
                    "    {} leaf_{name};\n    assign leaf_{name} = {src};\n",
                    logic_decl(b.width)
                ));
            }
            Timing::Comb => {
                sv.push_str(&format!(
                    "    {} leaf_{name};\n    assign leaf_{name} = in_{name};\n",
                    logic_decl(b.width)
                ));
            }
            Timing::Registered => {
                sv.push_str(&format!(
                    "    {} leaf_{name};\n",
                    logic_decl(b.width)
                ));
            }
        }
        for k in 1..=hist {
            sv.push_str(&format!(
                "    {} hist_{name}_{k};\n",
                logic_decl(b.width)
            ));
        }
    }
    sv.push_str("    logic [31:0] cycle_count;\n");
    sv.push_str("    always_ff @(posedge clk or posedge rst) begin\n        if (rst) begin\n");
    sv.push_str("            cycle_count <= 32'd0;\n");
    for leaf in &leaves {
        let b = by_leaf[leaf.as_str()];
        let name = sanitize(leaf);
        if b.timing == Timing::Registered {
            sv.push_str(&format!(
                "            leaf_{name} <= {}; // encoder init\n",
                lit(b.init, b.width)
            ));
        }
        for k in 1..=hist {
            sv.push_str(&format!("            hist_{name}_{k} <= '0;\n"));
        }
    }
    for (k, occ) in pe_registry.iter().enumerate() {
        for i in 1..=occ.n {
            sv.push_str(&format!(
                "            pe{k}_s{i} <= '0;\n            pe{k}_v{i} <= 1'b0;\n"
            ));
        }
        sv.push_str(&format!("            pe{k}_cnt <= '0;\n"));
    }
    sv.push_str("        end else begin\n");
    sv.push_str("            cycle_count <= cycle_count + 32'd1;\n");
    for leaf in &leaves {
        let b = by_leaf[leaf.as_str()];
        let name = sanitize(leaf);
        if b.timing == Timing::Registered {
            sv.push_str(&format!("            leaf_{name} <= in_{name};\n"));
        }
        if hist >= 1 {
            sv.push_str(&format!("            hist_{name}_1 <= leaf_{name};\n"));
            for k in 2..=hist {
                sv.push_str(&format!(
                    "            hist_{name}_{k} <= hist_{name}_{};\n",
                    k - 1
                ));
            }
        }
    }
    for (k, occ) in pe_registry.iter().enumerate() {
        let (en_true, en_defined, value, op_defined) = &pe_sampling[k];
        let cnt_w = 32 - occ.n.leading_zeros();
        sv.push_str(&format!(
            "            if (!{en_defined}) begin\n"
        ));
        sv.push_str(&format!("                pe{k}_cnt <= '0;\n"));
        for i in 1..=occ.n {
            sv.push_str(&format!("                pe{k}_v{i} <= 1'b0;\n"));
        }
        sv.push_str(&format!(
            "            end else if ({en_true}) begin\n"
        ));
        sv.push_str(&format!(
            "                pe{k}_s1 <= {value};\n                pe{k}_v1 <= {op_defined};\n"
        ));
        for i in 2..=occ.n {
            sv.push_str(&format!(
                "                pe{k}_s{i} <= pe{k}_s{};\n                pe{k}_v{i} <= pe{k}_v{};\n",
                i - 1,
                i - 1
            ));
        }
        sv.push_str(&format!(
            "                if (pe{k}_cnt < {cnt_w}'d{}) pe{k}_cnt <= pe{k}_cnt + {cnt_w}'d1;\n",
            occ.n
        ));
        sv.push_str("            end\n");
    }
    sv.push_str("        end\n    end\n");
    sv.push_str(&format!(
        "    assign attempt_valid = (cycle_count >= 32'd{hist});\n"
    ));
    sv.push_str(&format!("    wire holds = {holds};\n"));
    // Expect is the single attempt at cycle 0: bad/hit
    // gate to its deciding cycle only.
    let expect_gate = if named.kind == PropKind::Expect {
        format!(" && (cycle_count == 32'd{window})")
    } else {
        String::new()
    };
    sv.push_str(&format!(
        "    assign bad = attempt_valid{expect_gate} && {bad_expr};\n"
    ));
    sv.push_str(&format!(
        "    assign hit = attempt_valid{expect_gate} && {hit_expr};\n"
    ));
    sv.push_str("`ifdef RATCHET_FORMAL_ASSERT\n");
    match named.kind {
        // Restrict is formal-only: assume in the formal
        // monitor (ignored in simulation routes).
        PropKind::Assume | PropKind::Restrict => {
            sv.push_str("    always_ff @(posedge clk) begin\n        if (!rst) assume (!bad);\n    end\n")
        }
        PropKind::Cover => {
            sv.push_str("    always_ff @(posedge clk) begin\n        if (!rst) cover (hit);\n    end\n")
        }
        PropKind::Assert | PropKind::Expect => {
            sv.push_str("    always_ff @(posedge clk) begin\n        if (!rst) assert (!bad);\n    end\n")
        }
    }
    sv.push_str("`endif\n");
    // Action-block execution in simulation, opt-in so
    // formal synthesis never sees severity calls.
    if let Some(action) = &named.action {
        let leaf_expr = |leaf: &str, _off: i64| {
            Ok(leaf_at(leaf, window as i64))
        };
        let render_side = |stmts: &[crate::prop::ActionStmt]|
         -> Result<Vec<String>, String> {
            let mut lines = Vec::new();
            for stmt in stmts {
                let guard_text = match &stmt.guard {
                    Some(guard) => Some(prop_expr(
                        guard,
                        window as i64,
                        &by_leaf,
                        &leaf_at,
                    )?),
                    None => None,
                };
                lines.push(action_stmt_sv(
                    stmt,
                    &by_leaf,
                    &leaf_expr,
                    window as i64,
                    false,
                    guard_text,
                )?);
            }
            Ok(lines)
        };
        let pass_lines = render_side(&action.pass)
            .map_err(|e| format!("monitor: {e}"))?;
        let fail_lines = render_side(&action.fail)
            .map_err(|e| format!("monitor: {e}"))?;
        sv.push_str("`ifdef RATCHET_MONITOR_ACTION\n");
        sv.push_str("    always_ff @(posedge clk) begin\n");
        if !pass_lines.is_empty() {
            sv.push_str("        if (!rst && hit) begin\n");
            for line in &pass_lines {
                sv.push_str(&format!("            {line};\n"));
            }
            sv.push_str("        end\n");
        }
        if !fail_lines.is_empty() {
            sv.push_str("        if (!rst && bad) begin\n");
            for line in &fail_lines {
                sv.push_str(&format!("            {line};\n"));
            }
            sv.push_str("        end\n");
        }
        sv.push_str("    end\n`endif\n");
    }
    sv.push_str("endmodule\n`default_nettype wire\n");
    Ok(Monitor {
        sv,
        module: module.to_string(),
        window,
        past,
        bindings: bindings.to_vec(),
    })
}

// ===================== native SVA emission =====================
//
// Preferred form for external formal/simulation tools
// (user ruling 2026-12-24): concurrent SVA
// assert/assume/cover property statements over the same
// census-leaf presentation the monitor uses (registered
// boundary-state leaves presenting the encoder init at
// cycle 0, combinational called/arg/ret leaves direct).
// Opt-in: `append_native_sva` with a disabled config (the
// default) returns the generated SV byte-identical; when
// enabled it appends one checker module per property plus
// a `bind` into the DUT module, so the DUT text is a
// byte-identical prefix.
//
// Translation preserves the concrete evaluator / monitor
// attempt semantics exactly, which is not always the
// idiomatic SVA spelling:
// - `disable_if(c, p)` / SVA `disable iff (c) p` is true
//   asynchronous abort in every route: c at any cycle
//   from attempt start through p's deciding cycle
//   aborts the attempt (neither pass/fail nor cover
//   hit); c after p decided does not retroactively
//   abort. A top-level disable (optionally under / over
//   top-level `always`, which unwraps per attempt)
//   spells the actual SVA `disable iff`, merged with
//   the reset / $past-history guard. Nested disable
//   refuses by name here (IEEE disable is a
//   property_spec form; evaluator/SMT/monitor support
//   the nested combinator), as does a disable over a
//   body whose native translation is a deciding-cycle
//   $past expansion (bounded until with boolean sides,
//   bounded goto/non-consecutive/intersect/throughout/
//   within/first_match, bounded repetition/
//   concatenation/sequence and-or, bounded sequence
//   implication): that attempt stays pending
//   until attempt+window in SVA, so a disable after
//   the logical decision would abort it there but not
//   in the evaluator -- monitor/SMT/evaluator remain
//   exact for those bodies.
// - Overlap/non-overlap with a non-sequence antecedent
//   spell `(not a) or b` / `(not a) or ##1 b`. With a
//   sequence antecedent the consequent starts at the
//   antecedent match end (IEEE 1800): bounded
//   antecedent+consequent expand to the deciding-cycle
//   formula, liveness forms spell native `a |-> b` /
//   `a |=> b` when the antecedent has a native sequence
//   spelling, else refuse by name.
// - Bounded `until` spells its deciding-cycle $past formula.
// Full LTL (2026-12-25): `s_eventually`, `s_until`,
//   weak `until`, and unbounded G spell natively
//   (`always`, since SVA `s_always` is bounded-range
//   only; checked under Verilator, pending strong
//   attempts fail at $finish). Window is unbounded:
//   `NativeSva::window == u32::MAX`, `liveness == true`.
// Unbounded goto (2026-12-26): `p[->n]` spells natively
// as a sequence (boolean operand only, SVA goto
// repetition form; a temporal operand refuses by name).
// Liveness: window u32::MAX. A pending attempt does
// not fail at $finish -- an SVA sequence property is
// weak (checked Verilator 5.055), matching the
// evaluator's undecided/never-false; the ranking
// discharge proves the stronger match-ends statement.
// SVA breadth (2026-12-25): bounded goto/non-consecutive,
// `intersect`, `throughout`, `within`, `first_match`
// expand to the deciding-cycle $past formula (variable-
// length `intersect`, needed to cap a goto match end, is
// rejected by Verilator 5.055, checked; expansion is
// truth-exact and decides at attempt+window).
// SVA tail (2026-12-26): `$isunknown(leaf)` spells
// natively (live only in a 4-state tool; the 2-state
// evaluator/SMT value is constant-false, and Verilator
// folds X to 2-state, checked 5.055). `seq.triggered`
// expands to the boolean $past formula over match
// starts (named/inline `.triggered` is rejected by
// Verilator 5.055, checked); attempts before cycle
// `past` (= window(seq) + inner history) are disabled
// by the history guard, matching the evaluator's
// undecided. `.matched` refuses by name at parse.
// Repetition completion (2026-12-27): bounded
// `[*m:n]`/`[*0:hi]`, concatenation, sequence `and`/`or`
// expand to the deciding-cycle $past formula (empty
// match included); unbounded `##[*]`/`##[+]`/`##[m:$]`,
// `[=n]`/`[=n:$]`, `[*m:$]`/`[+]` spell natively when
// operands have a native sequence spelling (Verilator
// rejects the `$` bound in `[=n:$]`, checked; `[*]` /
// `[*0:hi]` have no native sequence spelling here, so
// unbounded `[*]` refuses by name). Non-consecutive
// repetition ends after the lo-th occurrence, never on
// its cycle (IEEE; Verilator cover-checked). Disable
// over a bounded repetition/concatenation/sequence
// and-or or bounded sequence implication refuses by
// name, like the other deciding-cycle expansions.
// Cheap property operators (2026-12-27): `not`/`and`/
// `or`/`implies`/`iff`/`until_with`/`s_until_with`
// spell natively; `if`/`case`/`nexttime`/`s_nexttime`
// spell natively too, but Verilator 5.055 rejects
// temporal if/case with a pass action and
// nexttime/s_nexttime outright, and until_with in a
// complex property expression (all checked) -- those
// native texts are for external formal tools, while
// evaluator/SMT/monitor are exact and differentially
// gated. Weak vs strong nexttime differ only if time
// ends before the tick (evaluator: weak passes,
// strong fails).
// Refused by name: nested trace-bounded `always`
//   (top-level unwraps: a concurrent assertion already
//   attempts every cycle),
//   temporal `$past` (only boolean $past(expr, depth)),
//   division/remainder in arithmetic predicates (SV
//   division by zero is x, the evaluator's guarded form
//   has no exact SVA spelling), until/delay-range
//   expansions past the named caps, unbound leaves.

/// Opt-in configuration for native SVA emission.
/// Default is disabled: generated SV is unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeSvaConfig {
    pub enabled: bool,
}

impl NativeSvaConfig {
    pub fn enabled() -> Self {
        NativeSvaConfig { enabled: true }
    }
}

pub struct NativeSva {
    pub sv: String,
    pub module: String,
    /// Decision window: attempt t is decided at cycle
    /// t+window (the SVA failure/hit action fires at the
    /// edge ending that cycle).
    pub window: u32,
    /// `$past` depth: attempts before cycle `past` are
    /// disabled, matching the evaluator's undecided.
    pub past: u32,
    /// True for full-LTL properties: `window` is
    /// `u32::MAX` (unbounded; no deciding cycle).
    pub liveness: bool,
    pub bindings: Vec<BoundLeaf>,
    /// The translated SVA property text.
    pub property: String,
    /// Checker declaration name when the property is
    /// checker-packaged (`checker name; ... endchecker`
    /// spelling instead of a module); `module` then
    /// carries the checker name.
    pub checker: Option<String>,
    /// Extra clock input ports (multi-clock authoring):
    /// clock signals other than the single tick `clk`,
    /// connected by name in `bind`.
    pub clocks: Vec<String>,
}

enum SvaForm {
    Bool(String),
    Seq(String),
    Prop(String),
}

impl SvaForm {
    fn text(&self) -> &str {
        match self {
            SvaForm::Bool(s) | SvaForm::Seq(s) | SvaForm::Prop(s) => s,
        }
    }
    fn is_seq(&self) -> bool {
        matches!(self, SvaForm::Bool(_) | SvaForm::Seq(_))
    }
}

fn sva_check_no_division(e: &crate::prop::PropExpr) -> Result<(), String> {
    use crate::prop::PropExpr;
    match e {
        PropExpr::Bin(op, a, b) => {
            if *op == "/" || *op == "%" {
                return Err(format!(
                    "native SVA: arithmetic `{op}` in property predicate refused by name (SV division by zero is x; the guarded-division evaluator form has no exact SVA spelling)"
                ));
            }
            sva_check_no_division(a)?;
            sva_check_no_division(b)
        }
        PropExpr::Neg(inner)
        | PropExpr::Typed(inner, ..)
        | PropExpr::BitNot(inner)
        | PropExpr::Reduce(_, inner)
        | PropExpr::Past(inner, _) => sva_check_no_division(inner),
        PropExpr::PastEnabled(inner, _, en) => {
            sva_check_no_division(inner)?;
            fn en_div(p: &Prop) -> Result<(), String> {
                match p {
                    Prop::ArithCmp { lhs, rhs, .. } => {
                        sva_check_no_division(lhs)?;
                        sva_check_no_division(rhs)
                    }
                    Prop::Not(p) => en_div(p),
                    Prop::And(v) | Prop::Or(v) => {
                        v.iter().try_for_each(en_div)
                    }
                    Prop::Implies(a, b) | Prop::Iff(a, b) => {
                        en_div(a)?;
                        en_div(b)
                    }
                    _ => Ok(()),
                }
            }
            en_div(en)
        }
        PropExpr::Ternary(c, a, b) => {
            fn cond_div(p: &Prop) -> Result<(), String> {
                match p {
                    Prop::ArithCmp { lhs, rhs, .. } => {
                        sva_check_no_division(lhs)?;
                        sva_check_no_division(rhs)
                    }
                    Prop::Not(p) => cond_div(p),
                    Prop::And(v) | Prop::Or(v) => {
                        v.iter().try_for_each(cond_div)
                    }
                    Prop::Implies(a, b) | Prop::Iff(a, b) => {
                        cond_div(a)?;
                        cond_div(b)
                    }
                    _ => Ok(()),
                }
            }
            cond_div(c)?;
            sva_check_no_division(a)?;
            sva_check_no_division(b)
        }
        PropExpr::Select(base, lo, _) => {
            sva_check_no_division(base)?;
            sva_check_no_division(lo)
        }
        PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => {
            v.iter().try_for_each(sva_check_no_division)
        }
        PropExpr::CountOnes(x) => sva_check_no_division(x),
        PropExpr::Leaf(_)
        | PropExpr::Const(_)
        | PropExpr::SizedConst(..) => Ok(()),
    }
}

/// Boolean SVA expression for the boolean fragment of a
/// property, or None when the property is temporal.
/// `$past` of a boolean expression is boolean.
fn sva_bool_expr(
    prop: &Prop,
    by_leaf: &BTreeMap<&str, &BoundLeaf>,
) -> Result<Option<String>, String> {
    Ok(match prop {
        Prop::Leaf { name, op, value } => {
            let b = by_leaf.get(name.as_str()).ok_or_else(|| {
                format!("native SVA: leaf `{name}` has no binding (refused by name)")
            })?;
            Some(leaf_cmp_expr(
                op,
                *value,
                &format!("leaf_{}", sanitize(name)),
                b.width,
            )?)
        }
        Prop::ArithCmp { lhs, op, rhs } => {
            sva_check_no_division(lhs)?;
            sva_check_no_division(rhs)?;
            Some(arith_cmp_expr(
                lhs,
                op,
                rhs,
                by_leaf,
                &|name, _off| Ok(format!("leaf_{}", sanitize(name))),
                0,
                true,
            )?)
        }
        Prop::Not(p) => sva_bool_expr(p, by_leaf)?.map(|x| format!("(!{x})")),
        Prop::And(v) => {
            let mut parts = Vec::new();
            for p in v {
                match sva_bool_expr(p, by_leaf)? {
                    Some(x) => parts.push(x),
                    None => return Ok(None),
                }
            }
            Some(if parts.is_empty() {
                "1'b1".to_string()
            } else {
                format!("({})", parts.join(" && "))
            })
        }
        Prop::Or(v) => {
            let mut parts = Vec::new();
            for p in v {
                match sva_bool_expr(p, by_leaf)? {
                    Some(x) => parts.push(x),
                    None => return Ok(None),
                }
            }
            Some(if parts.is_empty() {
                "1'b0".to_string()
            } else {
                format!("({})", parts.join(" || "))
            })
        }
        Prop::SysFn(kind, e) => {
            sva_check_no_division(e)?;
            let (x, _, _) = arith_expr_sv(
                e,
                by_leaf,
                &|name, _off| Ok(format!("leaf_{}", sanitize(name))),
                None,
                0,
                true,
            )
            .map_err(|err| format!("native SVA: {err}"))?;
            Some(format!("{}({x})", kind.name()))
        }
        Prop::Past(_) => {
            // Flatten $past($past(..)) to $past(expr, depth).
            let mut depth = 0u32;
            let mut inner = prop;
            while let Prop::Past(p) = inner {
                depth += 1;
                inner = p;
            }
            match sva_bool_expr(inner, by_leaf)? {
                Some(x) => Some(format!("$past({x}, {depth})")),
                None => {
                    return Err(
                        "native SVA: temporal $past refused by name (only $past of a boolean expression)"
                            .to_string(),
                    )
                }
            }
        }
        Prop::PastEnabled(p, n, en) => {
            let x = sva_bool_expr(p, by_leaf)?.ok_or_else(|| {
                "native SVA: temporal $past refused by name (only $past of a boolean expression)".to_string()
            })?;
            let en_text = sva_bool_expr(en, by_leaf)?.ok_or_else(|| {
                "native SVA: $past enable is not a boolean expression (named refusal)".to_string()
            })?;
            Some(format!("$past({x}, {n}, {en_text})"))
        }
        _ => None,
    })
}

fn sva_delay_range(
    m: u32,
    n: u32,
    sub: &Prop,
    by_leaf: &BTreeMap<&str, &BoundLeaf>,
    kind: PropKind,
) -> Result<SvaForm, String> {
    if m > n {
        return Err(format!(
            "native SVA: delay range ##[{m}:{n}] with m > n refused by name"
        ));
    }
    if sub.admits_empty() {
        return Err(
            "native SVA: delay of an empty-match sequence (named refusal; spell the empty branch inside a ## concatenation, e.g. ##1 seq[*0:hi])"
                .into(),
        );
    }
    let f = sva_translate(sub, by_leaf, kind)?;
    if f.is_seq() {
        Ok(SvaForm::Seq(format!("(##[{m}:{n}] {})", f.text())))
    } else {
        if n - m > 64 {
            return Err(format!(
                "native SVA: delay range ##[{m}:{n}] over a temporal property exceeds the named expansion cap 64 (refused by name)"
            ));
        }
        let mut parts = Vec::new();
        for k in m..=n {
            parts.push(sva_translate(&Prop::Delay(k, Box::new(sub.clone())), by_leaf, kind)?.text().to_string());
        }
        Ok(SvaForm::Prop(format!("({})", parts.join(" or "))))
    }
}

/// Boolean formula at the deciding cycle (attempt+window)
/// meaning `prop` has a sequence match starting at
/// attempt-relative offset `d` and ending at `end`.
/// Leaves spell through $past. Mirrors Prop::match_ends.
fn sva_seq_end_formula(
    prop: &Prop,
    d: i64,
    end: i64,
    window: i64,
    by_leaf: &BTreeMap<&str, &BoundLeaf>,
    kind: PropKind,
) -> Result<String, String> {
    fn bool_at(
        prop: &Prop,
        d: i64,
        window: i64,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
    ) -> Result<Option<String>, String> {
        if prop.window() != Some(0) {
            return Ok(None);
        }
        match sva_bool_expr(prop, by_leaf)? {
            Some(x) => {
                let back = window - d;
                Ok(Some(if back == 0 {
                    x
                } else {
                    format!("$past({x}, {back})")
                }))
            }
            None => Ok(None),
        }
    }
    fn prop_at(
        prop: &Prop,
        d: i64,
        window: i64,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
        kind: PropKind,
    ) -> Result<String, String> {
        // Boolean/temporal prop holding at offset d, as a
        // deciding-cycle formula. Temporal forms expand
        // through their match ends up to their window.
        if let Some(x) = bool_at(prop, d, window, by_leaf)? {
            return Ok(x);
        }
        let w = prop.window().ok_or_else(|| {
            "native SVA: unbounded sequence operand (refused by name)".to_string()
        })? as i64;
        let mut terms = Vec::new();
        for o in 0..=w {
            terms.push(sva_seq_end_formula(prop, d, d + o, window, by_leaf, kind)?);
        }
        if prop.admits_empty() {
            terms.push("1'b1".to_string());
        }
        Ok(format!("({})", terms.join(" || ")))
    }
    Ok(match prop {
        Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::Not(_) => {
            if end == d {
                match bool_at(prop, d, window, by_leaf)? {
                    Some(x) => x,
                    None => {
                        return Err(
                            "native SVA: negation of a temporal sequence as sequence operand (named refusal)"
                                .into(),
                        )
                    }
                }
            } else {
                "1'b0".to_string()
            }
        }
        Prop::And(v) => {
            if v.iter().all(|p| p.window() == Some(0)) {
                if end == d {
                    prop_at(prop, d, window, by_leaf, kind)?
                } else {
                    "1'b0".to_string()
                }
            } else {
                fn combos(
                    v: &[Prop],
                    d: i64,
                    end: i64,
                    idx: usize,
                    cur: &mut Vec<Option<i64>>,
                    out: &mut Vec<Vec<Option<i64>>>,
                ) -> Result<(), String> {
                    if out.len() > 4096 {
                        return Err(
                            "native SVA: sequence `and` match-end expansion exceeds the named cap 4096 (refused by name)"
                                .into(),
                        );
                    }
                    if idx == v.len() {
                        if cur.iter().flatten().max().copied() == Some(end) {
                            out.push(cur.clone());
                        }
                        return Ok(());
                    }
                    let w = v[idx].window().unwrap_or(0) as i64;
                    let mut options: Vec<Option<i64>> =
                        (d..=(d + w).min(end)).map(Some).collect();
                    if v[idx].admits_empty() {
                        options.push(None);
                    }
                    for o in options {
                        cur.push(o);
                        combos(v, d, end, idx + 1, cur, out)?;
                        cur.pop();
                    }
                    Ok(())
                }
                let mut assignments = Vec::new();
                combos(v, d, end, 0, &mut Vec::new(), &mut assignments)?;
                let mut terms = Vec::new();
                for assignment in assignments {
                    let mut conj = Vec::new();
                    for (p, o) in v.iter().zip(assignment.iter()) {
                        conj.push(match o {
                            None => "1'b1".to_string(),
                            Some(o) => sva_seq_end_formula(
                                p, d, *o, window, by_leaf, kind,
                            )?,
                        });
                    }
                    terms.push(format!("({})", conj.join(" && ")));
                }
                if terms.is_empty() {
                    "1'b0".to_string()
                } else {
                    format!("({})", terms.join(" || "))
                }
            }
        }
        Prop::Or(v) => {
            if v.is_empty() {
                "1'b0".to_string()
            } else {
                let parts: Result<Vec<_>, _> = v
                    .iter()
                    .map(|p| sva_seq_end_formula(p, d, end, window, by_leaf, kind))
                    .collect();
                format!("({})", parts?.join(" || "))
            }
        }
        Prop::Next(p) => sva_seq_end_formula(
            &Prop::Delay(1, p.clone()),
            d,
            end,
            window,
            by_leaf,
            kind,
        )?,
        Prop::Delay(n, p) => {
            if p.admits_empty() && *n >= 1 && end == d + *n as i64 - 1 {
                "1'b1".to_string()
            } else if end < d + *n as i64 {
                "1'b0".to_string()
            } else {
                sva_seq_end_formula(p, d + *n as i64, end, window, by_leaf, kind)?
            }
        }
        Prop::DelayRange(m, n, p) => {
            let mut terms = Vec::new();
            for k in *m..=*n {
                terms.push(sva_seq_end_formula(
                    &Prop::Delay(k, p.clone()),
                    d,
                    end,
                    window,
                    by_leaf,
                    kind,
                )?);
            }
            if terms.is_empty() {
                "1'b0".to_string()
            } else {
                format!("({})", terms.join(" || "))
            }
        }
        Prop::Eventually(n, p) => sva_seq_end_formula(
            &Prop::DelayRange(0, *n, p.clone()),
            d,
            end,
            window,
            by_leaf,
            kind,
        )?,
        Prop::Until(a, b, n) => {
            if end < d || end > d + *n as i64 {
                "1'b0".to_string()
            } else {
                let mut conj = vec![prop_at(b, end, window, by_leaf, kind)?];
                for j in d..end {
                    conj.push(prop_at(a, j, window, by_leaf, kind)?);
                }
                format!("({})", conj.join(" && "))
            }
        }
        Prop::PastEnabled(..) => {
            if end != d {
                "1'b0".to_string()
            } else {
                match bool_at(prop, d, window, by_leaf)? {
                    Some(x) => x,
                    None => {
                        return Err(
                            "native SVA: temporal $past as sequence operand (named refusal)".into(),
                        )
                    }
                }
            }
        }
        Prop::Past(p) => {
            if end != d {
                "1'b0".to_string()
            } else if p.window() == Some(0) {
                prop_at(p, d - 1, window, by_leaf, kind)?
            } else {
                return Err(
                    "native SVA: temporal $past as sequence operand (named refusal)".into(),
                );
            }
        }
        Prop::Goto(p, count, bound) => {
            if end < d || end > d + *bound as i64 {
                "1'b0".to_string()
            } else {
                let mut terms = Vec::new();
                for j in d..end {
                    terms.push(format!(
                        "({} ? 32'd1 : 32'd0)",
                        prop_at(p, j, window, by_leaf, kind)?
                    ));
                }
                let sum = if terms.is_empty() {
                    "32'd0".to_string()
                } else {
                    format!("({})", terms.join(" + "))
                };
                format!(
                    "({} && ({} == 32'd{}))",
                    prop_at(p, end, window, by_leaf, kind)?,
                    sum,
                    count - 1
                )
            }
        }
        Prop::GotoUnbounded(p, count) => {
            if end < d {
                "1'b0".to_string()
            } else {
                let mut terms = Vec::new();
                for j in d..end {
                    terms.push(format!(
                        "({} ? 32'd1 : 32'd0)",
                        prop_at(p, j, window, by_leaf, kind)?
                    ));
                }
                let sum = if terms.is_empty() {
                    "32'd0".to_string()
                } else {
                    format!("({})", terms.join(" + "))
                };
                format!(
                    "({} && ({} == 32'd{}))",
                    prop_at(p, end, window, by_leaf, kind)?,
                    sum,
                    count - 1
                )
            }
        }
        Prop::GotoRange(p, lo, hi) => {
            if end < d {
                "1'b0".to_string()
            } else {
                let mut terms = Vec::new();
                for j in d..end {
                    terms.push(format!(
                        "({} ? 32'd1 : 32'd0)",
                        prop_at(p, j, window, by_leaf, kind)?
                    ));
                }
                let sum = if terms.is_empty() {
                    "32'd0".to_string()
                } else {
                    format!("({})", terms.join(" + "))
                };
                format!(
                    "({} && ({} >= 32'd{}) && ({} <= 32'd{}))",
                    prop_at(p, end, window, by_leaf, kind)?,
                    sum,
                    lo - 1,
                    sum,
                    hi - 1
                )
            }
        }
        Prop::NonConsecutiveRange(p, lo, hi) => {
            if end < d {
                "1'b0".to_string()
            } else {
                let mut before: Vec<String> = Vec::new();
                let mut through: Vec<String> = Vec::new();
                for j in d..=end {
                    let term = format!(
                        "({} ? 32'd1 : 32'd0)",
                        prop_at(p, j, window, by_leaf, kind)?
                    );
                    through.push(term.clone());
                    if j < end {
                        before.push(term);
                    }
                }
                let before = if before.is_empty() {
                    "32'd0".to_string()
                } else {
                    format!("({})", before.join(" + "))
                };
                let through = format!("({})", through.join(" + "));
                match Some(*hi) {
                    Some(h) => format!(
                        "(({} >= 32'd{}) && ({} <= 32'd{}))",
                        before, lo, through, h
                    ),
                    None => format!("({} >= 32'd{})", before, lo),
                }
            }
        }
        Prop::NonConsecutive(p, count, bound) => {
            if end < d || end > d + *bound as i64 {
                "1'b0".to_string()
            } else {
                let mut before: Vec<String> = Vec::new();
                let mut through: Vec<String> = Vec::new();
                for j in d..=end {
                    let term = format!(
                        "({} ? 32'd1 : 32'd0)",
                        prop_at(p, j, window, by_leaf, kind)?
                    );
                    through.push(term.clone());
                    if j < end {
                        before.push(term);
                    }
                }
                let before = if before.is_empty() {
                    "32'd0".to_string()
                } else {
                    format!("({})", before.join(" + "))
                };
                let through = format!("({})", through.join(" + "));
                match Some(*count) {
                    Some(h) => format!(
                        "(({} >= 32'd{}) && ({} <= 32'd{}))",
                        before, count, through, h
                    ),
                    None => format!("({} >= 32'd{})", before, count),
                }
            }
        }
        Prop::Intersect(a, b) => format!(
            "({} && {})",
            sva_seq_end_formula(a, d, end, window, by_leaf, kind)?,
            sva_seq_end_formula(b, d, end, window, by_leaf, kind)?
        ),
        Prop::Throughout(e, seq) => {
            let mut conj = vec![sva_seq_end_formula(seq, d, end, window, by_leaf, kind)?];
            for j in d..=end {
                conj.push(prop_at(e, j, window, by_leaf, kind)?);
            }
            format!("({})", conj.join(" && "))
        }
        Prop::Within(inner, outer) => {
            let mut contained = Vec::new();
            if inner.admits_empty() {
                contained.push("1'b1".to_string());
            }
            for start in d..=end {
                for e in start..=end {
                    contained.push(sva_seq_end_formula(inner, start, e, window, by_leaf, kind)?);
                }
            }
            format!(
                "({} && ({}))",
                sva_seq_end_formula(outer, d, end, window, by_leaf, kind)?,
                contained.join(" || ")
            )
        }
        Prop::SysFn(..) => {
            if end == d {
                match bool_at(prop, d, window, by_leaf)? {
                    Some(x) => x,
                    None => {
                        return Err(
                            "native SVA: system function as sequence operand (named refusal)"
                                .into(),
                        )
                    }
                }
            } else {
                "1'b0".to_string()
            }
        }
        Prop::Triggered(seq) => {
            if end != d {
                "1'b0".to_string()
            } else {
                if let Some(e) = prop.breadth_error() {
                    return Err(format!("native SVA: {e}"));
                }
                let w = seq.window().unwrap() as i64;
                if w > 128 {
                    return Err(format!(
                        "native SVA: .triggered sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                    ));
                }
                let parts: Result<Vec<_>, _> = (0..=w)
                    .map(|k| {
                        sva_seq_end_formula(seq, d - k, d, window, by_leaf, kind)
                    })
                    .collect();
                format!("({})", parts?.join(" || "))
            }
        }
        Prop::FirstMatch(p) => {
            if p.admits_empty() {
                return Ok("1'b0".to_string());
            }
            let mut conj = vec![sva_seq_end_formula(p, d, end, window, by_leaf, kind)?];
            for j in d..end {
                conj.push(format!(
                    "(!{})",
                    sva_seq_end_formula(p, d, j, window, by_leaf, kind)?
                ));
            }
            format!("({})", conj.join(" && "))
        }
        Prop::NonConsecutiveUnbounded(p, lo, hi) => {
            if end < d {
                "1'b0".to_string()
            } else {
                let mut before: Vec<String> = Vec::new();
                let mut through: Vec<String> = Vec::new();
                for j in d..=end {
                    let term = format!(
                        "({} ? 32'd1 : 32'd0)",
                        prop_at(p, j, window, by_leaf, kind)?
                    );
                    through.push(term.clone());
                    if j < end {
                        before.push(term);
                    }
                }
                let before = if before.is_empty() {
                    "32'd0".to_string()
                } else {
                    format!("({})", before.join(" + "))
                };
                let through = format!("({})", through.join(" + "));
                match *hi {
                    Some(h) => format!(
                        "(({} >= 32'd{}) && ({} <= 32'd{}))",
                        before, lo, through, h
                    ),
                    None => format!("({} >= 32'd{})", before, lo),
                }
            }
        }
        Prop::Repeat(p, lo, hi) => {
            if end < d || *hi == Some(0) {
                "1'b0".to_string()
            } else if p.window() == Some(0) && !p.admits_empty() {
                let count = (end - d + 1) as u32;
                if count < *lo || hi.map(|h| count > h).unwrap_or(false) {
                    "1'b0".to_string()
                } else {
                    let mut conj = Vec::new();
                    for j in d..=end {
                        conj.push(prop_at(p, j, window, by_leaf, kind)?);
                    }
                    format!("({})", conj.join(" && "))
                }
            } else {
                let span = (end - d + 1) as usize;
                let k_max = hi
                    .unwrap_or(span as u32)
                    .min(span as u32)
                    .min(64);
                if *lo > k_max {
                    "1'b0".to_string()
                } else if (k_max as usize) * span * span > 262_144 {
                    return Err(
                        "native SVA: consecutive repetition match-end expansion exceeds the named cap 262144 (refused by name)"
                            .into(),
                    );
                } else {
                    fn exact(
                        p: &Prop,
                        k: u32,
                        s0: i64,
                        e0: i64,
                        window: i64,
                        by_leaf: &BTreeMap<&str, &BoundLeaf>,
                        kind: PropKind,
                        memo: &mut BTreeMap<(u32, i64, i64), String>,
                    ) -> Result<String, String> {
                        if k == 0 || e0 < s0 {
                            return Ok("1'b0".to_string());
                        }
                        if let Some(v) = memo.get(&(k, s0, e0)) {
                            return Ok(v.clone());
                        }
                        let v = if k == 1 {
                            sva_seq_end_formula(p, s0, e0, window, by_leaf, kind)?
                        } else {
                            let mut terms = Vec::new();
                            for mid in s0..e0 {
                                terms.push(format!(
                                    "({} && {})",
                                    sva_seq_end_formula(
                                        p, s0, mid, window, by_leaf, kind
                                    )?,
                                    exact(
                                        p,
                                        k - 1,
                                        mid + 1,
                                        e0,
                                        window,
                                        by_leaf,
                                        kind,
                                        memo,
                                    )?
                                ));
                            }
                            if terms.is_empty() {
                                "1'b0".to_string()
                            } else {
                                format!("({})", terms.join(" || "))
                            }
                        };
                        memo.insert((k, s0, e0), v.clone());
                        Ok(v)
                    }
                    let mut memo = BTreeMap::new();
                    let mut terms = Vec::new();
                    for k in (*lo).max(1)..=k_max {
                        terms.push(exact(
                            p, k, d, end, window, by_leaf, kind, &mut memo,
                        )?);
                    }
                    format!("({})", terms.join(" || "))
                }
            }
        }
        Prop::SeqAnd(a, b) => {
            if end < d {
                "1'b0".to_string()
            } else {
                let mut options_a: Vec<Option<i64>> =
                    (d..=end).map(Some).collect();
                if a.admits_empty() {
                    options_a.push(None);
                }
                let mut options_b: Vec<Option<i64>> =
                    (d..=end).map(Some).collect();
                if b.admits_empty() {
                    options_b.push(None);
                }
                let mut terms = Vec::new();
                for x in &options_a {
                    for y in &options_b {
                        let max_end = match (x, y) {
                            (Some(u), Some(v)) => Some((*u).max(*v)),
                            (Some(u), None) => Some(*u),
                            (None, Some(v)) => Some(*v),
                            (None, None) => None,
                        };
                        if max_end != Some(end) {
                            continue;
                        }
                        let ta = match x {
                            None => "1'b1".to_string(),
                            Some(u) => sva_seq_end_formula(
                                a, d, *u, window, by_leaf, kind,
                            )?,
                        };
                        let tb = match y {
                            None => "1'b1".to_string(),
                            Some(v) => sva_seq_end_formula(
                                b, d, *v, window, by_leaf, kind,
                            )?,
                        };
                        terms.push(format!("({ta} && {tb})"));
                    }
                }
                if terms.is_empty() {
                    "1'b0".to_string()
                } else {
                    format!("({})", terms.join(" || "))
                }
            }
        }
        Prop::SeqOr(a, b) => format!(
            "({} || {})",
            sva_seq_end_formula(a, d, end, window, by_leaf, kind)?,
            sva_seq_end_formula(b, d, end, window, by_leaf, kind)?
        ),
        Prop::Concat(a, lo, hi, b) => {
            if end < d {
                "1'b0".to_string()
            } else {
                let mut left_options: Vec<Option<i64>> =
                    (d..=end).map(Some).collect();
                if a.admits_empty() {
                    left_options.push(None);
                }
                let span = (end - d) as u32;
                let k_max = hi.unwrap_or(span + 2).min(span + 2);
                let mut terms = Vec::new();
                for left in &left_options {
                    let len_left = match left {
                        None => 0i64,
                        Some(e) => e - d + 1,
                    };
                    for k in *lo..=k_max.max(*lo) {
                        if len_left == 0 && k == 0 {
                            continue;
                        }
                        let s0 = d + len_left + k as i64 - 1;
                        let left_term = match left {
                            None => "1'b1".to_string(),
                            Some(e) => sva_seq_end_formula(
                                a, d, *e, window, by_leaf, kind,
                            )?,
                        };
                        if s0 <= end {
                            let total = len_left + k as i64
                                + (end - s0 + 1) - 1;
                            if d + total - 1 == end {
                                terms.push(format!(
                                    "({} && {})",
                                    left_term,
                                    sva_seq_end_formula(
                                        b, s0, end, window, by_leaf, kind
                                    )?
                                ));
                            }
                        }
                        if b.admits_empty() && k >= 1 {
                            let total = len_left + k as i64 - 1;
                            if total >= 1 && d + total - 1 == end {
                                terms.push(left_term);
                            }
                        }
                    }
                }
                if terms.is_empty() {
                    "1'b0".to_string()
                } else {
                    format!("({})", terms.join(" || "))
                }
            }
        }
        _ => {
            return Err(format!(
                "native SVA: property form {prop:?} is not a bounded sequence operand (named refusal; no match end)"
            ))
        }
    })
}

/// Native SVA sequence spelling, when one exists in
/// the fragment Verilator/external tools accept:
/// boolean expressions, delays, concatenation,
/// consecutive repetition with lo >= 1 ([*0] is
/// Verilator-unsupported, checked roadmap; bounded
/// zero-lo forms use the deciding-cycle expansion and
/// unbounded forms containing them refuse by name on
/// this route), sequence and/or, and boolean-operand
/// goto / occurrence-range / unbounded
/// non-consecutive repetition. Bounded
/// goto/intersect/throughout/within/first_match and
/// .triggered return None (deciding-cycle expansion).
fn sva_translate_seq(
    prop: &Prop,
    by_leaf: &BTreeMap<&str, &BoundLeaf>,
) -> Result<Option<String>, String> {
    if let Some(x) = sva_bool_expr(prop, by_leaf)? {
        return Ok(Some(x));
    }
    Ok(match prop {
        Prop::And(v) | Prop::Or(v) => {
            let joiner = if matches!(prop, Prop::And(_)) {
                " and "
            } else {
                " or "
            };
            let mut parts = Vec::new();
            for p in v {
                match sva_translate_seq(p, by_leaf)? {
                    Some(x) => parts.push(x),
                    None => return Ok(None),
                }
            }
            if parts.is_empty() {
                Some(if matches!(prop, Prop::And(_)) {
                    "1'b1".to_string()
                } else {
                    "1'b0".to_string()
                })
            } else {
                Some(format!("({})", parts.join(joiner)))
            }
        }
        Prop::Next(p) => match sva_translate_seq(p, by_leaf)? {
            Some(x) if !p.admits_empty() => Some(format!("(##1 {x})")),
            _ => None,
        },
        Prop::Delay(n, p) => match sva_translate_seq(p, by_leaf)? {
            Some(x) if !p.admits_empty() => {
                if *n == 0 {
                    Some(x)
                } else {
                    Some(format!("(##{n} {x})"))
                }
            }
            _ => None,
        },
        Prop::DelayRange(m, n, p) => match sva_translate_seq(p, by_leaf)? {
            Some(x) if !p.admits_empty() => Some(format!("(##[{m}:{n}] {x})")),
            _ => None,
        },
        Prop::Eventually(n, p) => {
            sva_translate_seq(&Prop::DelayRange(0, *n, p.clone()), by_leaf)?
        }
        Prop::Concat(a, lo, hi, b) => {
            match (
                sva_translate_seq(a, by_leaf)?,
                sva_translate_seq(b, by_leaf)?,
            ) {
                (Some(x), Some(y)) => {
                    let delay = match hi {
                        Some(h) if h == lo => format!("##{lo}"),
                        Some(h) => format!("##[{lo}:{h}]"),
                        None if *lo == 0 => "##[*]".to_string(),
                        None if *lo == 1 => "##[+]".to_string(),
                        None => format!("##[{lo}:$]"),
                    };
                    Some(format!("({x} {delay} {y})"))
                }
                _ => None,
            }
        }
        Prop::Repeat(p, lo, hi) => {
            if *lo == 0 {
                return Ok(None);
            }
            match sva_translate_seq(p, by_leaf)? {
                Some(x) => {
                    let rep = match hi {
                        Some(h) if h == lo => format!("[*{lo}]"),
                        Some(h) => format!("[*{lo}:{h}]"),
                        None if *lo == 1 => "[+]".to_string(),
                        None => format!("[*{lo}:$]"),
                    };
                    Some(format!("({x} {rep})"))
                }
                None => None,
            }
        }
        Prop::SeqAnd(a, b) | Prop::SeqOr(a, b) => {
            let joiner = if matches!(prop, Prop::SeqAnd(..)) {
                " and "
            } else {
                " or "
            };
            match (
                sva_translate_seq(a, by_leaf)?,
                sva_translate_seq(b, by_leaf)?,
            ) {
                (Some(x), Some(y)) => Some(format!("({x}{joiner}{y})")),
                _ => None,
            }
        }
        Prop::GotoUnbounded(p, count) => match sva_bool_expr(p, by_leaf)? {
            Some(x) => Some(format!("({x} [->{count}])")),
            None => None,
        },
        Prop::GotoRange(p, lo, hi) | Prop::NonConsecutiveRange(p, lo, hi) => {
            let arrow = if matches!(prop, Prop::GotoRange(..)) {
                "->"
            } else {
                "="
            };
            match sva_bool_expr(p, by_leaf)? {
                Some(x) => Some(format!("({x} [{arrow}{lo}:{hi}])")),
                None => None,
            }
        }
        Prop::NonConsecutiveUnbounded(p, lo, hi) => {
            match sva_bool_expr(p, by_leaf)? {
                Some(x) => Some(match hi {
                    Some(_) => format!("({x} [={lo}])"),
                    None => format!("({x} [={lo}:$])"),
                }),
                None => None,
            }
        }
        _ => None,
    })
}

/// Deciding-cycle pair formula: (decided true,
/// decided false) for `prop` starting at
/// attempt-relative offset `d`, as boolean formulas
/// evaluated at cycle attempt+`window` (leaves through
/// $past). Bounded forms only; liveness refuses by
/// name. Mirrors Prop::compile_decided.
fn sva_deciding_pair_formula(
    prop: &Prop,
    d: i64,
    window: i64,
    by_leaf: &BTreeMap<&str, &BoundLeaf>,
    kind: PropKind,
) -> Result<(String, String), String> {
    fn bool_at(
        prop: &Prop,
        d: i64,
        window: i64,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
    ) -> Result<Option<String>, String> {
        if prop.window() != Some(0) {
            return Ok(None);
        }
        match sva_bool_expr(prop, by_leaf)? {
            Some(x) => {
                let back = window - d;
                if back < 0 {
                    return Err(
                        "native SVA: deciding-cycle formula past the window (named refusal)"
                            .into(),
                    );
                }
                Ok(Some(if back == 0 {
                    x
                } else {
                    format!("$past({x}, {back})")
                }))
            }
            None => Ok(None),
        }
    }
    fn pair_and(terms: Vec<(String, String)>) -> (String, String) {
        let t: Vec<String> = terms.iter().map(|(a, _)| a.clone()).collect();
        let f: Vec<String> = terms.into_iter().map(|(_, b)| b).collect();
        (
            if t.is_empty() {
                "1'b1".into()
            } else {
                format!("({})", t.join(" && "))
            },
            if f.is_empty() {
                "1'b0".into()
            } else {
                format!("({})", f.join(" || "))
            },
        )
    }
    fn pair_or(terms: Vec<(String, String)>) -> (String, String) {
        let t: Vec<String> = terms.iter().map(|(a, _)| a.clone()).collect();
        let f: Vec<String> = terms.into_iter().map(|(_, b)| b).collect();
        (
            if t.is_empty() {
                "1'b0".into()
            } else {
                format!("({})", t.join(" || "))
            },
            if f.is_empty() {
                "1'b1".into()
            } else {
                format!("({})", f.join(" && "))
            },
        )
    }
    if let Some(x) = bool_at(prop, d, window, by_leaf)? {
        return Ok((x.clone(), format!("(!{x})")));
    }
    Ok(match prop {
        Prop::Not(p) => {
            let (a, b) = sva_deciding_pair_formula(p, d, window, by_leaf, kind)?;
            (b, a)
        }
        Prop::And(v) => {
            let mut terms = Vec::new();
            for p in v {
                terms.push(sva_deciding_pair_formula(p, d, window, by_leaf, kind)?);
            }
            pair_and(terms)
        }
        Prop::Or(v) => {
            let mut terms = Vec::new();
            for p in v {
                terms.push(sva_deciding_pair_formula(p, d, window, by_leaf, kind)?);
            }
            pair_or(terms)
        }
        Prop::Next(p) => {
            sva_deciding_pair_formula(p, d + 1, window, by_leaf, kind)?
        }
        Prop::Delay(n, p) => {
            if p.admits_empty() {
                return Err(
                    "native SVA: delay of an empty-match sequence (named refusal; spell the empty branch inside a ## concatenation)"
                        .into(),
                );
            }
            sva_deciding_pair_formula(p, d + *n as i64, window, by_leaf, kind)?
        }
        Prop::DelayRange(m, n, p) => {
            let mut terms = Vec::new();
            for k in *m..=*n {
                terms.push(sva_deciding_pair_formula(
                    &Prop::Delay(k, p.clone()),
                    d,
                    window,
                    by_leaf,
                    kind,
                )?);
            }
            pair_or(terms)
        }
        Prop::Eventually(n, p) => sva_deciding_pair_formula(
            &Prop::DelayRange(0, *n, p.clone()),
            d,
            window,
            by_leaf,
            kind,
        )?,
        Prop::Until(a, b, n) => {
            let mut true_terms = Vec::new();
            let mut false_terms = Vec::new();
            for k in 0..=*n {
                let (bt, bf) = sva_deciding_pair_formula(
                    b,
                    d + k as i64,
                    window,
                    by_leaf,
                    kind,
                )?;
                let mut conj = vec![bt];
                let mut block = vec![bf];
                for j in 0..k {
                    let (at, af) = sva_deciding_pair_formula(
                        a,
                        d + j as i64,
                        window,
                        by_leaf,
                        kind,
                    )?;
                    conj.push(at);
                    block.push(af);
                }
                true_terms.push(format!("({})", conj.join(" && ")));
                false_terms.push(format!("({})", block.join(" || ")));
            }
            (
                format!("({})", true_terms.join(" || ")),
                format!("({})", false_terms.join(" && ")),
            )
        }
        Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
            let shift = if matches!(prop, Prop::NonOverlap(..)) {
                1
            } else {
                0
            };
            if a.is_sequence_form() && a.window() != Some(0) {
                let w = a.window().ok_or_else(|| {
                    "native SVA: sequence implication antecedent is liveness with no deciding-cycle expansion (refused by name)"
                        .to_string()
                })? as i64;
                let mut true_terms = Vec::new();
                let mut false_terms = Vec::new();
                for o in 0..=w {
                    let end_f =
                        sva_seq_end_formula(a, d, d + o, window, by_leaf, kind)?;
                    let (bt, bf) = sva_deciding_pair_formula(
                        b,
                        d + o + shift,
                        window,
                        by_leaf,
                        kind,
                    )?;
                    true_terms.push(format!("(!{end_f} || {bt})"));
                    false_terms.push(format!("({end_f} && {bf})"));
                }
                (
                    format!("({})", true_terms.join(" && ")),
                    format!("({})", false_terms.join(" || ")),
                )
            } else {
                let (at, af) =
                    sva_deciding_pair_formula(a, d, window, by_leaf, kind)?;
                let (bt, bf) = sva_deciding_pair_formula(
                    b,
                    d + shift,
                    window,
                    by_leaf,
                    kind,
                )?;
                (
                    format!("({af} || ({at} && {bt}))"),
                    format!("({at} && {bf})"),
                )
            }
        }
        Prop::FollowedBy(overlap, a, b) => {
            // Existential dual of the implication pair
            // above, as a deciding-cycle formula.
            let shift = if *overlap { 0 } else { 1 };
            let w = a.window().ok_or_else(|| {
                "native SVA: followed-by sequence is liveness with no deciding-cycle expansion (refused by name)"
                    .to_string()
            })? as i64;
            let mut true_terms = Vec::new();
            let mut false_terms = Vec::new();
            for o in 0..=w {
                let end_f =
                    sva_seq_end_formula(a, d, d + o, window, by_leaf, kind)?;
                let (bt, bf) = sva_deciding_pair_formula(
                    b,
                    d + o + shift,
                    window,
                    by_leaf,
                    kind,
                )?;
                true_terms.push(format!("({end_f} && {bt})"));
                false_terms.push(format!("(!{end_f} || {bf})"));
            }
            (
                format!("({})", true_terms.join(" || ")),
                format!("({})", false_terms.join(" && ")),
            )
        }
        Prop::Past(p) => {
            sva_deciding_pair_formula(p, d - 1, window, by_leaf, kind)?
        }
        Prop::PastEnabled(..) => {
            // Boolean fragment: bool_at above handles it;
            // reaching here means a temporal operand.
            return Err(
                "native SVA: temporal $past refused by name (only $past of a boolean expression)".into(),
            );
        }
        Prop::Goto(..)
        | Prop::NonConsecutive(..)
        | Prop::Repeat(..)
        | Prop::SeqAnd(..)
        | Prop::SeqOr(..)
        | Prop::Concat(..)
        | Prop::Intersect(..)
        | Prop::Throughout(..)
        | Prop::Within(..)
        | Prop::FirstMatch(_) => {
            let w = prop.window().ok_or_else(|| {
                "native SVA: liveness sequence has no deciding-cycle expansion (refused by name; native sequence spelling or ranking discharge)"
                    .to_string()
            })? as i64;
            if w > 128 {
                return Err(format!(
                    "native SVA: sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                ));
            }
            let mut true_terms = Vec::new();
            let mut false_terms = Vec::new();
            for o in 0..=w {
                let f = sva_seq_end_formula(prop, d, d + o, window, by_leaf, kind)?;
                true_terms.push(f.clone());
                false_terms.push(format!("(!{f})"));
            }
            if prop.admits_empty() {
                true_terms.push("1'b1".to_string());
                (
                    format!("({})", true_terms.join(" || ")),
                    "1'b0".to_string(),
                )
            } else {
                (
                    format!("({})", true_terms.join(" || ")),
                    format!("({})", false_terms.join(" && ")),
                )
            }
        }
        Prop::Triggered(_) => {
            let f = sva_seq_end_formula(prop, d, d, window, by_leaf, kind)?;
            (f.clone(), format!("(!{f})"))
        }
        _ => {
            return Err(format!(
                "native SVA: property form {prop:?} has no deciding-cycle expansion (refused by name; liveness forms spell natively or discharge by ranking)"
            ))
        }
    })
}

fn sva_translate(
    prop: &Prop,
    by_leaf: &BTreeMap<&str, &BoundLeaf>,
    kind: PropKind,
) -> Result<SvaForm, String> {
    if let Some(x) = sva_bool_expr(prop, by_leaf)? {
        return Ok(SvaForm::Bool(x));
    }
    Ok(match prop {
        Prop::Not(p) => {
            let f = sva_translate(p, by_leaf, kind)?;
            SvaForm::Prop(format!("(not {})", f.text()))
        }
        Prop::And(v) => {
            let mut parts = Vec::new();
            for p in v {
                parts.push(sva_translate(p, by_leaf, kind)?.text().to_string());
            }
            SvaForm::Prop(format!("({})", parts.join(" and ")))
        }
        Prop::Or(v) => {
            // Bounded property-or decides at the window
            // as a deciding-cycle formula: native
            // `p or q` is weak in Verilator 5.055 (an
            // or of implications never fires its action
            // blocks, checked 2026-12-28), so the
            // spelling would silently not fail there.
            // Liveness or (no window) spells natively.
            if let Some(w) = prop.window() {
                if w > 0 && w <= 128 {
                    if let Ok((true_f, _false_f)) =
                        sva_deciding_pair_formula(
                            prop,
                            0,
                            w as i64,
                            by_leaf,
                            kind,
                        )
                    {
                        return Ok(SvaForm::Prop(format!(
                            "(##{w} {true_f})"
                        )));
                    }
                }
            }
            let mut parts = Vec::new();
            for p in v {
                parts.push(sva_translate(p, by_leaf, kind)?.text().to_string());
            }
            SvaForm::Prop(format!("({})", parts.join(" or ")))
        }
        Prop::Next(p) => sva_translate(&Prop::Delay(1, p.clone()), by_leaf, kind)?,
        Prop::Delay(n, p) => {
            if p.admits_empty() {
                return Err(
                    "native SVA: delay of an empty-match sequence (named refusal; spell the empty branch inside a ## concatenation, e.g. ##1 seq[*0:hi])"
                        .into(),
                );
            }
            let f = sva_translate(p, by_leaf, kind)?;
            if *n == 0 {
                f
            } else if f.is_seq() {
                SvaForm::Seq(format!("(##{n} {})", f.text()))
            } else {
                SvaForm::Prop(format!("(##{n} {})", f.text()))
            }
        }
        Prop::DelayRange(m, n, p) => sva_delay_range(*m, *n, p, by_leaf, kind)?,
        Prop::Eventually(n, p) => sva_delay_range(0, *n, p, by_leaf, kind)?,
        Prop::Until(a, b, n) => {
            // Bounded until, evaluator definition: b at
            // some k<=n and a on [0, k). Boolean sides
            // spell the deciding-cycle $past formula
            // `##n (b-at-0 or (a-at-0 and b-at-1) or ..)`
            // so failure/hit fires exactly at t+n, the
            // monitor deciding cycle (a bare sequence or
            // property `or` is weak in some simulators
            // and does not fail there; checked under
            // Verilator). Temporal sides expand the
            // definition as a property (named cap).
            let fa = sva_translate(a, by_leaf, kind)?;
            let fb = sva_translate(b, by_leaf, kind)?;
            if matches!(fa, SvaForm::Bool(_)) && matches!(fb, SvaForm::Bool(_)) {
                if *n > 32 {
                    return Err(format!(
                        "native SVA: bounded until width {n} exceeds the named expansion cap 32 (refused by name)"
                    ));
                }
                let at = |expr: &str, offset: u32| -> String {
                    let back = n - offset;
                    if back == 0 {
                        expr.to_string()
                    } else {
                        format!("$past({expr}, {back})")
                    }
                };
                let mut terms = Vec::new();
                for k in 0..=*n {
                    let mut conj = vec![at(fb.text(), k)];
                    for j in 0..k {
                        conj.push(at(fa.text(), j));
                    }
                    terms.push(format!("({})", conj.join(" && ")));
                }
                let formula = format!("({})", terms.join(" || "));
                if *n == 0 {
                    SvaForm::Bool(formula)
                } else {
                    SvaForm::Seq(format!("(##{n} {formula})"))
                }
            } else {
                if *n > 32 {
                    return Err(format!(
                        "native SVA: bounded until width {n} over a temporal property exceeds the named expansion cap 32 (refused by name)"
                    ));
                }
                let mut terms = Vec::new();
                for k in 0..=*n {
                    let mut conj = vec![Prop::Delay(k, b.clone())];
                    for j in 0..k {
                        conj.push(Prop::Delay(j, a.clone()));
                    }
                    terms.push(Prop::And(conj));
                }
                sva_translate(&Prop::Or(terms), by_leaf, kind)?
            }
        }
        Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
            let shift = if matches!(prop, Prop::NonOverlap(..)) {
                1
            } else {
                0
            };
            let op = if shift == 1 { "|=>" } else { "|->" };
            if a.is_sequence_form() && a.window() != Some(0) {
                if a.admits_empty() {
                    return Err(
                        "native SVA: implication antecedent admits the empty match (named refusal; IEEE 1800 antecedent sequences must not admit an empty match -- put [*0:hi] inside a concatenation)"
                            .into(),
                    );
                }
                match (a.window(), b.window()) {
                    (Some(aw), Some(bw)) => {
                        // Bounded antecedent + bounded
                        // consequent: deciding-cycle
                        // expansion, exact at
                        // attempt+aw+bw(+1). Native
                        // spelling would decide at the
                        // antecedent match end + consequent
                        // window, before the monitor cycle.
                        let w = aw as i64 + bw as i64 + shift;
                        if w > 128 {
                            return Err(format!(
                                "native SVA: sequence implication window {w} exceeds the named expansion cap 128 (refused by name)"
                            ));
                        }
                        let (true_f, _false_f) =
                            sva_deciding_pair_formula(prop, 0, w, by_leaf, kind)?;
                        if w == 0 {
                            SvaForm::Bool(true_f)
                        } else {
                            SvaForm::Prop(format!("(##{w} {true_f})"))
                        }
                    }
                    _ => {
                        // Liveness antecedent or consequent:
                        // native sequence spelling of the
                        // antecedent, consequent as-is.
                        match sva_translate_seq(a, by_leaf)? {
                            Some(x) => {
                                let fb = sva_translate(b, by_leaf, kind)?;
                                SvaForm::Prop(format!("({x} {op} {})", fb.text()))
                            }
                            None => {
                                return Err(
                                    "native SVA: sequence implication antecedent has no native sequence spelling (bounded goto/intersect/throughout/within/first_match or [*0:hi] repetition operand; named refusal -- evaluator/SMT/monitor are exact for bounded antecedents)"
                                        .into(),
                                )
                            }
                        }
                    }
                }
            } else {
                let fa = sva_translate(a, by_leaf, kind)?;
                if (fa.is_seq() && a.window() != Some(0))
                    || b.window() != Some(0)
                    || shift == 1
                {
                    // Temporal/liveness consequent: native
                    // implication spelling (property
                    // `or` over a sequence is weak and
                    // does not fail at the deciding
                    // cycle; over s_eventually/s_until it
                    // is Verilator-unsupported, checked).
                    let fb = sva_translate(b, by_leaf, kind)?;
                    SvaForm::Prop(format!("({} {op} {})", fa.text(), fb.text()))
                } else {
                    let fb = if shift == 1 {
                        sva_translate(&Prop::Delay(1, b.clone()), by_leaf, kind)?
                    } else {
                        sva_translate(b, by_leaf, kind)?
                    };
                    SvaForm::Prop(format!(
                        "((not {}) or {})",
                        fa.text(),
                        fb.text()
                    ))
                }
            }
        }
        Prop::FollowedBy(overlap, a, b) => {
            let shift = if *overlap { 0 } else { 1 };
            let op = if *overlap { "#-#" } else { "#=#" };
            if a.admits_empty() {
                return Err(format!(
                    "native SVA: followed-by {op} sequence admits the empty match (named refusal; IEEE 1800 followed-by sequences must not admit an empty match -- put [*0:hi] inside a concatenation)"
                ));
            }
            match (a.window(), b.window()) {
                (Some(aw), Some(bw)) => {
                    // Bounded sequence + bounded property:
                    // deciding-cycle expansion, exact at
                    // attempt+aw+shift+bw, like bounded
                    // sequence implication (native spelling
                    // would decide at the match end, and
                    // Verilator 5.055 rejects a sequence
                    // antecedent of followed-by, checked).
                    let w = aw as i64 + shift + bw as i64;
                    if w > 128 {
                        return Err(format!(
                            "native SVA: followed-by {op} window {w} exceeds the named expansion cap 128 (refused by name)"
                        ));
                    }
                    let (true_f, _false_f) =
                        sva_deciding_pair_formula(prop, 0, w, by_leaf, kind)?;
                    if w == 0 {
                        SvaForm::Bool(true_f)
                    } else {
                        SvaForm::Prop(format!("(##{w} {true_f})"))
                    }
                }
                _ => {
                    // Liveness sequence or property: native
                    // followed-by spelling of the sequence,
                    // property as-is.
                    match sva_translate_seq(a, by_leaf)? {
                        Some(x) => {
                            let fb = sva_translate(b, by_leaf, kind)?;
                            SvaForm::Prop(format!("({x} {op} {})", fb.text()))
                        }
                        None => {
                            return Err(format!(
                                "native SVA: followed-by {op} sequence has no native sequence spelling (bounded goto/intersect/throughout/within/first_match or [*0:hi] repetition operand; named refusal -- evaluator/SMT/monitor are exact for bounded sequences)"
                            ));
                        }
                    }
                }
            }
        }
        Prop::Implies(a, b) => {
            let fa = sva_translate(a, by_leaf, kind)?;
            let fb = sva_translate(b, by_leaf, kind)?;
            SvaForm::Prop(format!("({} implies {})", fa.text(), fb.text()))
        }
        Prop::Iff(a, b) => {
            let fa = sva_translate(a, by_leaf, kind)?;
            let fb = sva_translate(b, by_leaf, kind)?;
            SvaForm::Prop(format!("({} iff {})", fa.text(), fb.text()))
        }
        Prop::If(c, p, q) => {
            // Native IEEE spelling. Verilator 5.055
            // rejects temporal if/case with a pass
            // action (checked); external formal tools
            // take it. Evaluator/SMT/monitor are exact.
            let cond = sva_bool_expr(c, by_leaf)?.ok_or_else(|| {
                "native SVA: property if condition is not a boolean SVA expression (named refusal; evaluator/SMT/monitor accept the window-0 condition)"
                    .to_string()
            })?;
            let fp = sva_translate(p, by_leaf, kind)?;
            match q {
                Some(q) => {
                    let fq = sva_translate(q, by_leaf, kind)?;
                    SvaForm::Prop(format!(
                        "(if ({cond}) {} else {})",
                        fp.text(),
                        fq.text()
                    ))
                }
                None => SvaForm::Prop(format!(
                    "(if ({cond}) {})",
                    fp.text()
                )),
            }
        }
        Prop::Case(e, items, default) => {
            fn expr_text(
                e: &crate::prop::PropExpr,
                by_leaf: &BTreeMap<&str, &BoundLeaf>,
            ) -> Result<String, String> {
                use crate::prop::PropExpr;
                Ok(match e {
                    PropExpr::Leaf(name) => {
                        format!("leaf_{}", sanitize(name))
                    }
                    PropExpr::Const(v) => format!("{v}"),
                    PropExpr::Neg(x) => format!("(-{})", expr_text(x, by_leaf)?),
                    PropExpr::Typed(x, _, _) => expr_text(x, by_leaf)?,
                    PropExpr::Past(x, n) => {
                        format!("$past({}, {n})", expr_text(x, by_leaf)?)
                    }
                    PropExpr::PastEnabled(x, n, en) => {
                        let en_text = sva_bool_expr(en, by_leaf)?
                            .ok_or_else(|| {
                                "native SVA: $past enable is not a boolean expression (named refusal)".to_string()
                            })?;
                        format!("$past({}, {n}, {en_text})", expr_text(x, by_leaf)?)
                    }
                    PropExpr::CountOnes(x) => {
                        format!("$countones({})", expr_text(x, by_leaf)?)
                    }
                    PropExpr::SizedConst(v, w, signed) => {
                        let mask = if *w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << w) - 1
                        };
                        if *signed {
                            format!("{w}'sh{:x}", (*v as u128) & mask)
                        } else {
                            format!("{w}'h{:x}", (*v as u128) & mask)
                        }
                    }
                    PropExpr::BitNot(x) => format!("(~{})", expr_text(x, by_leaf)?),
                    PropExpr::Reduce(op, x) => {
                        format!("({op}{})", expr_text(x, by_leaf)?)
                    }
                    PropExpr::Ternary(c, a, b) => {
                        fn cond_text(p: &Prop, by_leaf: &BTreeMap<&str, &BoundLeaf>) -> Result<String, String> {
                            Ok(match p {
                                Prop::Leaf { name, op, value } => format!(
                                    "(leaf_{} {op} {value})",
                                    sanitize(name)
                                ),
                                Prop::ArithCmp { lhs, op, rhs } => format!(
                                    "({} {op} {})",
                                    expr_text(lhs, by_leaf)?,
                                    expr_text(rhs, by_leaf)?
                                ),
                                Prop::Not(p) => {
                                    format!("(!{})", cond_text(p, by_leaf)?)
                                }
                                Prop::And(v) => {
                                    let parts: Result<Vec<_>, _> =
                                        v.iter().map(|x| cond_text(x, by_leaf)).collect();
                                    format!("({})", parts?.join(" && "))
                                }
                                Prop::Or(v) => {
                                    let parts: Result<Vec<_>, _> =
                                        v.iter().map(|x| cond_text(x, by_leaf)).collect();
                                    format!("({})", parts?.join(" || "))
                                }
                                _ => {
                                    return Err(
                                        "native SVA: ternary ?: condition in property case expression is not boolean (named refusal)"
                                            .to_string(),
                                    )
                                }
                            })
                        }
                        format!(
                            "({} ? {} : {})",
                            cond_text(c, by_leaf)?,
                            expr_text(a, by_leaf)?,
                            expr_text(b, by_leaf)?
                        )
                    }
                    PropExpr::Select(base, lo, width) => {
                        let mask = if *width >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << width) - 1
                        };
                        format!(
                            "((($signed({lo}) < 0) ? ($unsigned({base}) << $unsigned(-({lo}))) : ($unsigned({base}) >> $unsigned({lo}))) & {width}'h{mask:x})",
                            base = expr_text(base, by_leaf)?,
                            lo = expr_text(lo, by_leaf)?
                        )
                    }
                    PropExpr::Concat(v) => {
                        let parts: Result<Vec<_>, _> =
                            v.iter().map(|x| expr_text(x, by_leaf)).collect();
                        format!("({{{}}})", parts?.join(", "))
                    }
                    PropExpr::StreamConcat(reverse, slice, v) => {
                        let parts: Result<Vec<_>, _> =
                            v.iter().map(|x| expr_text(x, by_leaf)).collect();
                        let op = if *reverse { "<<" } else { ">>" };
                        // Size cast when the width is
                        // static (streaming in an
                        // implicitly cast context is
                        // illegal, IEEE 1800 11.4.14).
                        let joined = parts?.join(", ");
                        match e.static_width() {
                            Some(total) => {
                                format!("({total}'({{{op}{slice}{{{joined}}}}}))")
                            }
                            None => {
                                format!("({{{op}{slice}{{{joined}}}}})")
                            }
                        }
                    }
                    PropExpr::Bin(op, a, b) => {
                        if matches!(*op, "/" | "%") {
                            return Err(
                                "native SVA: division/remainder in property case expression (named refusal)"
                                    .to_string(),
                            );
                        }
                        format!(
                            "({} {op} {})",
                            expr_text(a, by_leaf)?,
                            expr_text(b, by_leaf)?
                        )
                    }
                })
            }
            let mut text = format!("(case ({})", expr_text(e, by_leaf)?);
            for (values, p) in items {
                let vals: Result<Vec<_>, _> =
                    values.iter().map(|x| expr_text(x, by_leaf)).collect();
                let fp = sva_translate(p, by_leaf, kind)?;
                text.push_str(&format!(
                    " {}: {};",
                    vals?.join(", "),
                    fp.text()
                ));
            }
            if let Some(q) = default {
                let fq = sva_translate(q, by_leaf, kind)?;
                text.push_str(&format!(" default: {};", fq.text()));
            }
            text.push_str(" endcase)");
            SvaForm::Prop(text)
        }
        Prop::NextTime(n, strong, p) => {
            // Native IEEE spelling (weak/strong differ
            // only if time ends before the tick).
            // Verilator 5.055 rejects nexttime/s_nexttime
            // (checked); evaluator/SMT/monitor exact.
            let f = sva_translate(p, by_leaf, kind)?;
            let name = if *strong { "s_nexttime" } else { "nexttime" };
            if *n == 1 {
                SvaForm::Prop(format!("({name} {})", f.text()))
            } else {
                SvaForm::Prop(format!("({name} [{n}] {})", f.text()))
            }
        }
        Prop::UntilWith(a, b) | Prop::StrongUntilWith(a, b) => {
            let fa = sva_translate(a, by_leaf, kind)?;
            let fb = sva_translate(b, by_leaf, kind)?;
            let op = if matches!(prop, Prop::StrongUntilWith(..)) {
                "s_until_with"
            } else {
                "until_with"
            };
            SvaForm::Prop(format!("({} {op} {})", fa.text(), fb.text()))
        }
        Prop::Abort(akind, c, p) => {
            let cond = sva_bool_expr(c, by_leaf)?.ok_or_else(|| {
                format!(
                    "native SVA: {} condition is not a boolean SVA expression (named refusal; evaluator/SMT/monitor accept the window-0 condition)",
                    akind.name()
                )
            })?;
            let f = sva_translate(p, by_leaf, kind)?;
            SvaForm::Prop(format!("({} ({cond}) {})", akind.name(), f.text()))
        }
        Prop::SeqStrength(strong, seq) => {
            // Verilator 5.055 rejects strong(...) in
            // assert (checked); weak(...) it accepts.
            // Sequence and/or operands spell the SVA
            // sequence operators (match-end semantics
            // agree with And/Or here); a deciding-cycle
            // expansion operand (bounded goto etc.)
            // refuses by name -- its ##window formula
            // inside strong/weak would change the
            // end-of-time verdict.
            fn seq_text(
                seq: &Prop,
                by_leaf: &BTreeMap<&str, &BoundLeaf>,
                kind: PropKind,
            ) -> Result<String, String> {
                match seq {
                    Prop::And(v) | Prop::Or(v) => {
                        let op = if matches!(seq, Prop::And(_)) {
                            " and "
                        } else {
                            " or "
                        };
                        let parts: Result<Vec<_>, _> = v
                            .iter()
                            .map(|p| seq_text(p, by_leaf, kind))
                            .collect();
                        Ok(format!("({})", parts?.join(op)))
                    }
                    Prop::Goto(..)
                    | Prop::NonConsecutive(..)
                    | Prop::Intersect(..)
                    | Prop::Throughout(..)
                    | Prop::Within(..)
                    | Prop::FirstMatch(_) => Err(
                        "native SVA: strong/weak over a deciding-cycle expansion sequence (bounded goto/non-consecutive/intersect/throughout/within/first_match) refused by name (the ##window expansion inside strong/weak would change the end-of-time verdict; evaluator/SMT/monitor are exact)"
                            .to_string(),
                    ),
                    _ => {
                        let f = sva_translate(seq, by_leaf, kind)?;
                        if f.is_seq() || matches!(f, SvaForm::Bool(_)) {
                            Ok(f.text().to_string())
                        } else {
                            Err(
                                "native SVA: strong/weak(sequence) operand does not translate as a sequence (named refusal; evaluator/SMT/monitor accept the bounded sequence)"
                                    .to_string(),
                            )
                        }
                    }
                }
            }
            let text = seq_text(seq, by_leaf, kind)?;
            let name = if *strong { "strong" } else { "weak" };
            SvaForm::Prop(format!("({name}({text}))"))
        }
        Prop::RangedAlways(m, n, strong, p) => {
            let f = sva_translate(p, by_leaf, kind)?;
            let name = if *strong { "s_always" } else { "always" };
            match n {
                Some(n) => SvaForm::Prop(format!("({name} [{m}:{n}] {})", f.text())),
                None => SvaForm::Prop(format!("({name} [{m}:$] {})", f.text())),
            }
        }
        Prop::RangedEventually(m, n, strong, p) => {
            // Verilator 5.055 rejects eventually [..] /
            // s_eventually [..] (checked).
            let f = sva_translate(p, by_leaf, kind)?;
            let name = if *strong { "s_eventually" } else { "eventually" };
            match n {
                Some(n) => SvaForm::Prop(format!("({name} [{m}:{n}] {})", f.text())),
                None => SvaForm::Prop(format!("({name} [{m}:$] {})", f.text())),
            }
        }
        Prop::DisableIf(..) => {
            // Top-level disable is extracted by
            // emit_native_sva into the actual SVA
            // `disable iff`; reaching here means nested.
            return Err(
                "native SVA: nested disable iff refused by name (IEEE disable is a property_spec form; only a top-level disable, optionally under/over top-level always, spells native disable iff -- evaluator/SMT/monitor support the nested combinator)"
                    .to_string(),
            );
        }
        Prop::StrongEventually(p) => {
            let f = sva_translate(p, by_leaf, kind)?;
            SvaForm::Prop(format!("(s_eventually {})", f.text()))
        }
        Prop::StrongAlways(p) => {
            // Unbounded G spells SVA weak `always`; SVA
            // `s_always` requires a bounded range
            // (IEEE 1800 16.12.11, checked under
            // Verilator).
            let f = sva_translate(p, by_leaf, kind)?;
            SvaForm::Prop(format!("(always {})", f.text()))
        }
        Prop::StrongUntil(a, b) => {
            let fa = sva_translate(a, by_leaf, kind)?;
            let fb = sva_translate(b, by_leaf, kind)?;
            SvaForm::Prop(format!("({} s_until {})", fa.text(), fb.text()))
        }
        Prop::WeakUntil(a, b) => {
            let fa = sva_translate(a, by_leaf, kind)?;
            let fb = sva_translate(b, by_leaf, kind)?;
            SvaForm::Prop(format!("({} until {})", fa.text(), fb.text()))
        }
        Prop::GotoUnbounded(p, count) => {
            if let Some(e) = prop.breadth_error() {
                return Err(format!("native SVA: {e}"));
            }
            // Native spelling: SVA goto repetition takes
            // a boolean expression operand. A temporal
            // operand (evaluated per cycle by the
            // concrete evaluator) has no exact native
            // goto form and refuses by name.
            match sva_bool_expr(p, by_leaf)? {
                Some(x) => SvaForm::Seq(format!("({x} [->{count}])")),
                None => {
                    return Err(
                        "native SVA: unbounded goto [->n] operand is not a boolean expression (named refusal; SVA goto repetition takes a boolean operand -- cycle-bounded form spells [->n within bound] for the deciding-cycle expansion)"
                            .to_string(),
                    )
                }
            }
        }
        Prop::GotoRange(p, lo, hi) | Prop::NonConsecutiveRange(p, lo, hi) => {
            if let Some(e) = prop.breadth_error() {
                return Err(format!("native SVA: {e}"));
            }
            // Native IEEE spelling: occurrence range.
            let arrow = if matches!(prop, Prop::GotoRange(..)) {
                "->"
            } else {
                "="
            };
            match sva_bool_expr(p, by_leaf)? {
                Some(x) => SvaForm::Seq(format!("({x} [{arrow}{lo}:{hi}])")),
                None => {
                    return Err(
                        "native SVA: occurrence-range repetition [->lo:hi]/[=lo:hi] operand is not a boolean expression (named refusal; SVA repetition takes a boolean operand -- cycle-bounded form spells [->n within bound])"
                            .to_string(),
                    )
                }
            }
        }
        Prop::NonConsecutiveUnbounded(p, lo, hi) => {
            if let Some(e) = prop.breadth_error() {
                return Err(format!("native SVA: {e}"));
            }
            // Native IEEE spelling; boolean operand only.
            match sva_bool_expr(p, by_leaf)? {
                Some(x) => SvaForm::Seq(match hi {
                    Some(_) => format!("({x} [={lo}])"),
                    None => format!("({x} [={lo}:$])"),
                }),
                None => {
                    return Err(
                        "native SVA: unbounded non-consecutive [=n]/[=n:$] operand is not a boolean expression (named refusal; SVA repetition takes a boolean operand -- cycle-bounded form spells [=n within bound])"
                            .to_string(),
                    )
                }
            }
        }
        Prop::Repeat(..) | Prop::SeqAnd(..) | Prop::SeqOr(..)
        | Prop::Concat(..) => {
            if let Some(e) = prop.breadth_error() {
                return Err(format!("native SVA: {e}"));
            }
            match prop.window() {
                Some(w) => {
                    // Bounded: deciding-cycle expansion
                    // (exact at attempt+window; [*0:hi]
                    // empty branch included, which
                    // Verilator cannot spell natively).
                    if w > 128 {
                        return Err(format!(
                            "native SVA: sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                        ));
                    }
                    let mut terms = Vec::new();
                    for o in 0..=w {
                        terms.push(sva_seq_end_formula(
                            prop,
                            0,
                            o as i64,
                            w as i64,
                            by_leaf,
                            kind,
                        )?);
                    }
                    if prop.admits_empty() {
                        terms.push("1'b1".to_string());
                    }
                    let formula = format!("({})", terms.join(" || "));
                    if w == 0 {
                        SvaForm::Bool(formula)
                    } else {
                        SvaForm::Prop(format!("(##{w} {formula})"))
                    }
                }
                None => {
                    // Unbounded repetition/delay or
                    // sequence and/or over a liveness
                    // operand: native sequence spelling.
                    match sva_translate_seq(prop, by_leaf)? {
                        Some(x) => SvaForm::Seq(x),
                        None => {
                            return Err(
                                "native SVA: unbounded repetition/delay or sequence and/or operand has no native sequence spelling (bounded goto/intersect/throughout/within/first_match or [*0:hi] repetition inside; named refusal -- evaluator is exact, ranking discharge in crate::ltl)"
                                    .into(),
                            )
                        }
                    }
                }
            }
        }
        Prop::Goto(..)
        | Prop::NonConsecutive(..)
        | Prop::Intersect(..)
        | Prop::Throughout(..)
        | Prop::Within(..)
        | Prop::FirstMatch(_) => {
            // Bounded breadth expands to its deciding-cycle
            // $past formula (bounded-until precedent): the
            // idiomatic spelling needs variable-length
            // `intersect` to cap the match end, which
            // Verilator rejects (checked 5.055: "intersect
            // with this variable-length operand"), and a
            // variable end would decide before the monitor
            // window. The expansion is truth-exact and
            // decides at attempt+window.
            if let Some(e) = prop.breadth_error() {
                return Err(format!("native SVA: {e}"));
            }
            let w = prop.window().ok_or_else(|| {
                "native SVA: unbounded sequence window (refused by name)".to_string()
            })?;
            if w > 128 {
                return Err(format!(
                    "native SVA: sequence window {w} exceeds the named expansion cap 128 (refused by name)"
                ));
            }
            let mut terms = Vec::new();
            for o in 0..=w {
                terms.push(sva_seq_end_formula(prop, 0, o as i64, w as i64, by_leaf, kind)?);
            }
            if prop.admits_empty() {
                terms.push("1'b1".to_string());
            }
            let formula = format!("({})", terms.join(" || "));
            if w == 0 {
                SvaForm::Bool(formula)
            } else {
                SvaForm::Prop(format!("(##{w} {formula})"))
            }
        }
        Prop::Triggered(_) => {
            // Boolean $past formula at the attempt cycle
            // (window 0); the history guard disables
            // attempts before cycle past. Named/inline
            // `.triggered` spelling is Verilator-
            // unsupported (checked 5.055).
            let formula = sva_seq_end_formula(prop, 0, 0, 0, by_leaf, kind)?;
            SvaForm::Bool(formula)
        }
        Prop::Clocked(ev, p) => {
            // Multi-clock sequence/property: spell the
            // clocking event natively for the external
            // tool (authoring/native-only form).
            let f = sva_translate(p, by_leaf, kind)?;
            let text = format!("({} {})", ev.to_sv(), f.text());
            if f.is_seq() {
                SvaForm::Seq(text)
            } else {
                SvaForm::Prop(text)
            }
        }
        Prop::Matched(seq) => {
            let f = sva_translate(seq, by_leaf, kind)?;
            SvaForm::Bool(format!("({}).matched", f.text()))
        }
        Prop::InChecker(name, _) => {
            return Err(format!(
                "native SVA: checker `{name}` packaging nested inside a property (named refusal; checker statements are top-level only)"
            ));
        }
        Prop::Always(_) => {
            return Err(
                "native SVA: nested always refused by name (only a top-level always unwraps)"
                    .to_string(),
            )
        }
        Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::Past(_) | Prop::PastEnabled(..) | Prop::SysFn(..) => {
            unreachable!("boolean fragment handled above")
        }
    })
}

/// Emit a native-SVA checker module for one named
/// property. Leaf inputs are `in_<leaf>`, connected by
/// the instantiating wrapper / `bind` to the bound DUT
/// expressions, exactly as the monitor module. Report
/// action blocks are under `RATCHET_NATIVE_SVA_REPORT`
/// and display the deciding cycle. Multi-clock /
/// `.matched` / checker-packaged properties (authoring
/// only on every other route) spell natively here:
/// extra clock signals become input ports, a
/// checker-packaged statement spells a `checker`
/// declaration (named by the checker, not `module`).
pub fn emit_native_sva(
    module: &str,
    named: &NamedProp,
    bindings: &[BoundLeaf],
) -> Result<NativeSva, String> {
    let parts = emit_native_parts(module, named, bindings, &[])?;
    let end = if parts.checker.is_some() {
        "endchecker\n`default_nettype wire\n"
    } else {
        "endmodule\n`default_nettype wire\n"
    };
    Ok(NativeSva {
        sv: format!("{}{}{}", parts.header, parts.stmt, end),
        module: parts.module,
        window: parts.window,
        past: parts.past,
        liveness: parts.liveness,
        bindings: bindings.to_vec(),
        property: parts.property,
        checker: parts.checker,
        clocks: parts.clocks,
    })
}

/// Emit one native `checker` declaration grouping every
/// statement packaged in checker `name` (IEEE 1800 17).
/// Leaf/clock ports are the union over statements;
/// conflicting bindings for one leaf refuse by name.
/// A statement not packaged in `name` refuses by name.
pub fn emit_native_checker(
    name: &str,
    props: &[(NamedProp, Vec<BoundLeaf>)],
) -> Result<NativeSva, String> {
    if props.is_empty() {
        return Err(format!(
            "native SVA: checker `{name}` with no statements (refused by name)"
        ));
    }
    // Union bindings + clocks, first-use order.
    let mut bindings: Vec<BoundLeaf> = Vec::new();
    let mut clocks: Vec<String> = Vec::new();
    for (named, bs) in props {
        match &named.prop {
            Prop::InChecker(n, _) if n == name => {}
            _ => {
                return Err(format!(
                    "native SVA: statement {:?} is not packaged in checker `{name}` (refused by name)",
                    named.name
                ));
            }
        }
        for b in bs {
            match bindings.iter().find(|x| x.leaf == b.leaf) {
                Some(prev) => {
                    if prev.expr != b.expr
                        || prev.width != b.width
                        || prev.timing != b.timing
                        || prev.init != b.init
                    {
                        return Err(format!(
                            "native SVA: checker `{name}` leaf `{}` has conflicting bindings across statements (refused by name)",
                            b.leaf
                        ));
                    }
                }
                None => bindings.push(b.clone()),
            }
        }
        for c in named.prop.clock_signals() {
            if c != "clk" && !clocks.contains(&c) {
                clocks.push(c);
            }
        }
    }
    let mut header = String::new();
    let mut stmt = String::new();
    let mut window = 0u32;
    let mut past = 0u32;
    let mut liveness = false;
    let mut property = String::new();
    for (i, (named, _)) in props.iter().enumerate() {
        let parts = emit_native_parts(name, named, &bindings, &clocks)?;
        if i == 0 {
            header = parts.header;
        }
        stmt.push_str(&parts.stmt);
        window = window.max(parts.window);
        past = past.max(parts.past);
        liveness |= parts.liveness;
        if i > 0 {
            property.push_str("; ");
        }
        property.push_str(&parts.property);
    }
    Ok(NativeSva {
        sv: format!("{header}{stmt}endchecker\n`default_nettype wire\n"),
        module: name.to_string(),
        window,
        past,
        liveness,
        bindings,
        property,
        checker: Some(name.to_string()),
        clocks,
    })
}

struct NativeParts {
    header: String,
    stmt: String,
    module: String,
    window: u32,
    past: u32,
    liveness: bool,
    property: String,
    checker: Option<String>,
    clocks: Vec<String>,
}

fn emit_native_parts(
    module: &str,
    named: &NamedProp,
    bindings: &[BoundLeaf],
    extra_clocks: &[String],
) -> Result<NativeParts, String> {
    named
        .validate_form()
        .map_err(|e| format!("native SVA: {e}"))?;
    // IEEE expression sizing at this binding.
    let bound_named = named.bind_leaf_widths(&binding_widths(bindings));
    let named = &bound_named;
    // Checker packaging + statement clock unwrap
    // (authoring/native-only forms): `InChecker(name,
    // Clocked(ev, body))` spells `checker name (...);
    // label: assert property (@ev disable iff (..)
    // body); endchecker`. Nested checker / nested
    // statement clock refuse by name.
    fn valid_ident(name: &str) -> bool {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.chars().next().unwrap().is_ascii_digit()
    }
    let mut checker: Option<String> = None;
    let mut stmt_clock = crate::prop::ClockEvent::single_tick();
    let mut inner: &Prop = &named.prop;
    loop {
        match inner {
            Prop::InChecker(name, p) => {
                if checker.is_some() {
                    return Err(format!(
                        "native SVA: nested checker `{name}` packaging (named refusal; checker statements are top-level only)"
                    ));
                }
                if !valid_ident(name) {
                    return Err(format!(
                        "native SVA: checker name `{name}` is not an SV identifier (refused by name)"
                    ));
                }
                checker = Some(name.clone());
                inner = p;
            }
            Prop::Clocked(ev, p) => {
                if !stmt_clock.is_single_tick() {
                    return Err(format!(
                        "native SVA: nested statement clocking event {} under {} (named refusal; one statement clock, nested clocks spell inside the property)",
                        ev.to_sv(),
                        stmt_clock.to_sv()
                    ));
                }
                stmt_clock = ev.clone();
                inner = p;
            }
            _ => break,
        }
    }
    // Extra clock ports: every clock signal in the
    // property plus group-supplied clocks, minus clk.
    let mut clocks: Vec<String> = Vec::new();
    for c in named
        .prop
        .clock_signals()
        .into_iter()
        .chain(extra_clocks.iter().cloned())
    {
        if c == "clk" {
            continue;
        }
        if c == "rst" || !valid_ident(&c) {
            return Err(format!(
                "native SVA: clock signal `{c}` is not a usable SV clock port name (refused by name)"
            ));
        }
        if !clocks.contains(&c) {
            clocks.push(c);
        }
    }
    // Top-level disable extraction: `disable iff (c) p`,
    // `always disable_if(c, p)`, and
    // `disable_if(c, always p)` all unwrap to per-attempt
    // disable condition c over body p.
    let (disable_cond, effective): (Option<&Prop>, &Prop) = match inner {
        Prop::Always(inner) => match inner.as_ref() {
            Prop::DisableIf(c, p) => (Some(c.as_ref()), p.as_ref()),
            p => (None, p),
        },
        Prop::DisableIf(c, p) => match p.as_ref() {
            Prop::Always(inner) => (Some(c.as_ref()), inner.as_ref()),
            p => (Some(c.as_ref()), p),
        },
        // Abort over always stays a per-attempt abort
        // property: sva_translate spells it directly, so
        // no extraction; the Always inside is unwrapped
        // by contains_always refusal below unless the
        // abort is under a top-level always (handled by
        // the Always arm leaving Abort as effective).
        p => (None, p),
    };
    fn contains_always(prop: &Prop) -> bool {
        match prop {
            Prop::Always(_) => true,
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => false,
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p)
            | Prop::Past(p)
            | Prop::Goto(p, ..)
            | Prop::GotoRange(p, ..)
            | Prop::GotoUnbounded(p, ..)
            | Prop::NonConsecutive(p, ..)
            | Prop::NonConsecutiveRange(p, ..)
            | Prop::Repeat(p, ..)
            | Prop::NonConsecutiveUnbounded(p, ..)
            | Prop::FirstMatch(p)
            | Prop::Triggered(p)
            | Prop::Matched(p)
            | Prop::Clocked(_, p)
            | Prop::InChecker(_, p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::NextTime(_, _, p) => contains_always(p),
            Prop::And(v) | Prop::Or(v) => v.iter().any(contains_always),
            Prop::PastEnabled(a, _, b)
            | Prop::Until(a, b, _)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::FollowedBy(_, a, b)
            | Prop::DisableIf(a, b)
            | Prop::Abort(_, a, b)
            | Prop::Intersect(a, b)
            | Prop::Throughout(a, b)
            | Prop::Within(a, b)
            | Prop::SeqAnd(a, b)
            | Prop::SeqOr(a, b)
            | Prop::Concat(a, _, _, b) => contains_always(a) || contains_always(b),
            Prop::If(c, p, q) => {
                contains_always(c)
                    || contains_always(p)
                    || q.as_ref().is_some_and(|q| contains_always(q))
            }
            Prop::Case(_, items, default) => {
                items.iter().any(|(_, p)| contains_always(p))
                    || default
                        .as_ref()
                        .is_some_and(|q| contains_always(q))
            }
        }
    }
    if let Some(e) = named.prop.breadth_error() {
        return Err(format!("native SVA: {e}"));
    }
    if effective.contains_disable() {
        return Err(
            "native SVA: nested disable iff refused by name (IEEE disable is a property_spec form; only a top-level disable, optionally under/over top-level always, spells native disable iff -- evaluator/SMT/monitor support the nested combinator)"
                .to_string(),
        );
    }
    if contains_always(effective) {
        return Err(
            "native SVA: nested always refused by name (only a top-level always unwraps)"
                .to_string(),
        );
    }
    // Multi-clock / .matched / checker-packaged forms
    // have no deciding cycle on the single tick:
    // unbounded window, like liveness.
    let liveness = inner.is_liveness()
        || !stmt_clock.is_single_tick()
        || named.prop.native_only_error().is_some();
    let window = if liveness {
        u32::MAX
    } else {
        monitor_window(inner)?
    };
    let past = past_depth(inner);
    if past > 0 && !stmt_clock.is_single_tick() {
        return Err(format!(
            "native SVA: $past history guard under statement clock {} (named refusal; the history guard counts clk cycles, not the statement clock)",
            stmt_clock.to_sv()
        ));
    }
    let by_leaf: BTreeMap<&str, &BoundLeaf> =
        bindings.iter().map(|b| (b.leaf.as_str(), b)).collect();
    let mut leaves = std::collections::BTreeSet::new();
    named.leaves(&mut leaves);
    for leaf in &leaves {
        if !by_leaf.contains_key(leaf.as_str()) {
            return Err(format!(
                "native SVA {module}: leaf `{leaf}` has no binding (refused by name)"
            ));
        }
    }
    // A disable over a deciding-cycle $past expansion
    // body would abort in SVA after the logical decision
    // (attempt pending until attempt+window) but not in
    // the evaluator: refuse by name on this route.
    fn contains_deciding_expansion(
        prop: &Prop,
        by_leaf: &BTreeMap<&str, &BoundLeaf>,
    ) -> bool {
        match prop {
            Prop::Goto(..)
            | Prop::NonConsecutive(..)
            | Prop::Intersect(..)
            | Prop::Throughout(..)
            | Prop::Within(..)
            | Prop::FirstMatch(_) => true,
            Prop::Repeat(..) | Prop::SeqAnd(..) | Prop::SeqOr(..)
            | Prop::Concat(..) => {
                // Bounded forms expand to the deciding
                // cycle; unbounded forms spell natively
                // (operands may still expand).
                prop.window().is_some()
                    || match prop {
                        Prop::Repeat(p, ..) => {
                            contains_deciding_expansion(p, by_leaf)
                        }
                        Prop::SeqAnd(a, b)
                        | Prop::SeqOr(a, b)
                        | Prop::Concat(a, _, _, b) => {
                            contains_deciding_expansion(a, by_leaf)
                                || contains_deciding_expansion(b, by_leaf)
                        }
                        _ => unreachable!(),
                    }
            }
            Prop::Until(a, b, _) => {
                (matches!(sva_bool_expr(a, by_leaf), Ok(Some(_)))
                    && matches!(sva_bool_expr(b, by_leaf), Ok(Some(_))))
                    || contains_deciding_expansion(a, by_leaf)
                    || contains_deciding_expansion(b, by_leaf)
            }
            Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..) => false,
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Always(p)
            | Prop::StrongEventually(p)
            | Prop::StrongAlways(p)
            | Prop::Past(p)
            | Prop::GotoRange(p, ..)
            | Prop::GotoUnbounded(p, ..)
            | Prop::NonConsecutiveRange(p, ..)
            | Prop::NonConsecutiveUnbounded(p, ..)
            | Prop::NextTime(_, _, p)
            | Prop::SeqStrength(_, p)
            | Prop::RangedAlways(_, _, _, p)
            | Prop::RangedEventually(_, _, _, p)
            | Prop::Matched(p)
            | Prop::Clocked(_, p)
            | Prop::InChecker(_, p)
            | Prop::Triggered(p) => contains_deciding_expansion(p, by_leaf),
            Prop::Or(v) => {
                // Bounded property-or spells as a
                // deciding-cycle formula (see
                // sva_translate), so the attempt stays
                // pending until attempt+window.
                prop.window().is_some_and(|w| w > 0 && w <= 128)
                    || v.iter()
                        .any(|p| contains_deciding_expansion(p, by_leaf))
            }
            Prop::And(v) => {
                v.iter().any(|p| contains_deciding_expansion(p, by_leaf))
            }
            Prop::PastEnabled(a, _, b)
            | Prop::StrongUntil(a, b)
            | Prop::WeakUntil(a, b)
            | Prop::UntilWith(a, b)
            | Prop::StrongUntilWith(a, b)
            | Prop::Implies(a, b)
            | Prop::Iff(a, b)
            | Prop::DisableIf(a, b)
            | Prop::Abort(_, a, b) => {
                contains_deciding_expansion(a, by_leaf)
                    || contains_deciding_expansion(b, by_leaf)
            }
            Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
                // Bounded sequence antecedent + bounded
                // consequent expands to the deciding cycle.
                (a.is_sequence_form()
                    && a.window().is_some()
                    && a.window() != Some(0)
                    && b.window().is_some())
                    || contains_deciding_expansion(a, by_leaf)
                    || contains_deciding_expansion(b, by_leaf)
            }
            Prop::FollowedBy(_, a, b) => {
                // Bounded sequence + bounded property
                // expands to the deciding cycle (boolean
                // sequence included: the expansion is
                // ##window, pending past the logical
                // decision for the non-overlap form).
                (a.window().is_some() && b.window().is_some())
                    || contains_deciding_expansion(a, by_leaf)
                    || contains_deciding_expansion(b, by_leaf)
            }
            Prop::If(c, p, q) => {
                contains_deciding_expansion(c, by_leaf)
                    || contains_deciding_expansion(p, by_leaf)
                    || q.as_ref().is_some_and(|q| {
                        contains_deciding_expansion(q, by_leaf)
                    })
            }
            Prop::Case(_, items, default) => {
                items.iter().any(|(_, p)| {
                    contains_deciding_expansion(p, by_leaf)
                }) || default.as_ref().is_some_and(|q| {
                    contains_deciding_expansion(q, by_leaf)
                })
            }
        }
    }
    if effective.contains_abort() && contains_deciding_expansion(effective, &by_leaf) {
        return Err(
            "native SVA: abort operator (accept_on/reject_on/sync_*) over a deciding-cycle expansion body (bounded until with boolean sides, bounded goto/non-consecutive/intersect/throughout/within/first_match) refused by name (the SVA attempt stays pending until attempt+window, so an abort after the logical decision would change the verdict there but not in the evaluator; monitor/SMT/evaluator are exact for this body)"
                .to_string(),
        );
    }
    if disable_cond.is_some() && contains_deciding_expansion(effective, &by_leaf) {
        return Err(
            "native SVA: disable iff over a deciding-cycle expansion body (bounded until with boolean sides, bounded goto/non-consecutive/intersect/throughout/within/first_match, bounded repetition/concatenation/sequence and-or, bounded sequence implication) refused by name (the SVA attempt stays pending until attempt+window, so a disable after the logical decision would abort there but not in the evaluator; monitor/SMT/evaluator are exact for this body)"
                .to_string(),
        );
    }
    let disable_expr = match disable_cond {
        Some(c) => Some(sva_bool_expr(c, &by_leaf)?.ok_or_else(|| {
            "native SVA: disable iff condition is not a boolean SVA expression (named refusal; evaluator/SMT/monitor accept the window-0 condition)"
                .to_string()
        })?),
        None => None,
    };
    let property = sva_translate(effective, &by_leaf, named.kind)?.text().to_string();
    let kind_name = named.kind.name();
    let label = {
        let raw = named.name.as_deref().unwrap_or(module);
        let s = sanitize(raw);
        if s.is_empty() || s.chars().next().unwrap().is_ascii_digit() {
            format!("ratchet_sva_{s}")
        } else {
            s
        }
    };
    let mut sv = String::new();
    if let Some(name) = &checker {
        sv.push_str(&format!(
            "// ratchet-formal native SVA checker `{name}` (IEEE 1800 17):\n\
             // checker/multi-clock authoring, external formal/simulation\n\
             // tool text (evaluator/SMT/monitor refuse by name).\n"
        ));
    } else {
        sv.push_str(&format!(
            "// ratchet-formal native SVA (C3): {kind_name} property{}. Concurrent SVA;\n\
             // {}; report action blocks under\n\
             // RATCHET_NATIVE_SVA_REPORT display the deciding cycle.\n",
            if liveness {
                "liveness property, unbounded window (no deciding cycle)".to_string()
            } else {
                format!("attempt t is decided at cycle t+{window}")
            },
            named
                .name
                .as_ref()
                .map(|n| format!(" `{n}`"))
                .unwrap_or_default()
        ));
    }
    sv.push_str("`timescale 1ns/1ps\n`default_nettype none\n\n");
    let decl_name = checker.as_deref().unwrap_or(module);
    let decl_kind = if checker.is_some() { "checker" } else { "module" };
    sv.push_str(&format!(
        "{decl_kind} {decl_name} (\n    input logic clk,\n    input logic rst"
    ));
    for c in &clocks {
        sv.push_str(&format!(",\n    input logic {c}"));
    }
    for leaf in &leaves {
        let b = by_leaf[leaf.as_str()];
        sv.push_str(&format!(
            ",\n    input {} in_{}",
            logic_decl(b.width),
            sanitize(leaf)
        ));
    }
    sv.push_str("\n);\n");
    for leaf in &leaves {
        let b = by_leaf[leaf.as_str()];
        let name = sanitize(leaf);
        match b.timing {
            Timing::Comb => {
                sv.push_str(&format!(
                    "    {} leaf_{name};\n    assign leaf_{name} = in_{name};\n",
                    logic_decl(b.width)
                ));
            }
            Timing::Registered => {
                sv.push_str(&format!("    {} leaf_{name};\n", logic_decl(b.width)));
            }
        }
    }
    sv.push_str("    logic [31:0] cycle_count;\n");
    sv.push_str(
        "    always_ff @(posedge clk or posedge rst) begin\n        if (rst) begin\n            cycle_count <= 32'd0;\n",
    );
    for leaf in &leaves {
        let b = by_leaf[leaf.as_str()];
        if b.timing == Timing::Registered {
            sv.push_str(&format!(
                "            leaf_{} <= {}; // encoder init\n",
                sanitize(leaf),
                lit(b.init, b.width)
            ));
        }
    }
    sv.push_str("        end else begin\n            cycle_count <= cycle_count + 32'd1;\n");
    for leaf in &leaves {
        let b = by_leaf[leaf.as_str()];
        if b.timing == Timing::Registered {
            let name = sanitize(leaf);
            sv.push_str(&format!("            leaf_{name} <= in_{name};\n"));
        }
    }
    sv.push_str("        end\n    end\n");
    let header = sv;
    let mut sv = String::new();
    let stmt_clock_sv = stmt_clock.to_sv();
    let base_disable = if past > 0 {
        format!("rst || (cycle_count < 32'd{past})")
    } else {
        "rst".to_string()
    };
    let disable = match &disable_expr {
        Some(cond) => format!("{base_disable} || ({cond})"),
        None => base_disable,
    };
    // Action-block statements merged with the report
    // displays: pass block on decided-true/hit, fail
    // block on decided-false. Deferred immediate
    // actions are single subroutine calls (no
    // begin/end, IEEE 1800 16.4); pass+else deferred
    // is Verilator-5.055-unparseable (checked), the
    // text is for external tools there.
    let action_leaf_expr = |leaf: &str, _off: i64| {
        Ok(format!("leaf_{}", sanitize(leaf)))
    };
    let render_action_side =
        |stmts: &[crate::prop::ActionStmt]|
         -> Result<Vec<String>, String> {
            let mut lines = Vec::new();
            for stmt in stmts {
                let guard_text = match &stmt.guard {
                    Some(guard) => Some(
                        sva_bool_expr(guard, &by_leaf)?.ok_or_else(|| {
                            "native SVA: action block if/case guard is not a boolean SVA expression (named refusal)"
                                .to_string()
                        })?,
                    ),
                    None => None,
                };
                lines.push(action_stmt_sv(
                    stmt,
                    &by_leaf,
                    &action_leaf_expr,
                    0,
                    true,
                    guard_text,
                )?);
            }
            Ok(lines)
        };
    let pass_lines = match &named.action {
        Some(a) => render_action_side(&a.pass)?,
        None => Vec::new(),
    };
    let fail_lines = match &named.action {
        Some(a) => render_action_side(&a.fail)?,
        None => Vec::new(),
    };
    let user_pass = pass_lines
        .iter()
        .map(|line| format!("            {line};\n"))
        .collect::<String>();
    let user_fail = fail_lines
        .iter()
        .map(|line| format!("            {line};\n"))
        .collect::<String>();
    let pass_block = format!(
        "        begin\n`ifdef RATCHET_NATIVE_SVA_REPORT\n            $display(\"RATCHET_SVA_PASS {label} cyc=%0d\", cycle_count);\n`endif\n{user_pass}        end"
    );
    let hit_block = format!(
        "        begin\n`ifdef RATCHET_NATIVE_SVA_REPORT\n            $display(\"RATCHET_SVA_HIT {label} cyc=%0d\", cycle_count);\n`endif\n{user_pass}        end"
    );
    let fail_block = format!(
        "begin\n`ifdef RATCHET_NATIVE_SVA_REPORT\n            $display(\"RATCHET_SVA_FAIL {label} cyc=%0d\", cycle_count);\n`endif\n{user_fail}        end"
    );
    match (named.kind, named.form) {
        (PropKind::Restrict, _) => {
            // Formal-only directive, no action block.
            sv.push_str(&format!(
                "    {label}: restrict property ({stmt_clock_sv} disable iff ({disable}) {property});\n"
            ));
        }
        (PropKind::Expect, _) => {
            sv.push_str(&format!(
                "    initial begin\n        {label}: expect ({stmt_clock_sv} disable iff ({disable}) {property})\n{pass_block} else {fail_block};\n    end\n"
            ));
        }
        (PropKind::Cover, StmtForm::Sequence) => {
            // No disable iff in cover sequence form:
            // rst/history guard as a ##0 antecedent.
            // Bounded sequences spell the deciding-cycle
            // $past formula (hit at attempt+window, the
            // monitor convention): SVA sequence `and`
            // operand start semantics differ from the
            // evaluator And match-end semantics (checked
            // Verilator 5.055: `a and ##1 b` hits where
            // the evaluator does not), so the translated
            // sequence text is not exact here. Liveness
            // sequences (unbounded goto) spell natively
            // and hit at the match end.
            let guard = if past > 0 {
                format!("(!rst && (cycle_count >= 32'd{past}))")
            } else {
                "(!rst)".to_string()
            };
            let seq_text = if liveness {
                property.clone()
            } else {
                let w = window as i64;
                let mut terms = Vec::new();
                for o in 0..=w {
                    terms.push(sva_seq_end_formula(
                        effective, 0, o, w, &by_leaf, named.kind,
                    )?);
                }
                let formula = format!("({})", terms.join(" || "));
                if w == 0 {
                    formula
                } else {
                    format!("(##{w} {formula})")
                }
            };
            sv.push_str(&format!(
                "    {label}: cover sequence ({stmt_clock_sv} {guard} ##0 {seq_text})\n{hit_block};\n"
            ));
        }
        (_, f) if f.is_immediate() => {
            let deferred = match f {
                StmtForm::DeferredZero => " #0",
                StmtForm::DeferredFinal => " final",
                _ => "",
            };
            let guard = if past > 0 {
                format!("!rst && (cycle_count >= 32'd{past})")
            } else {
                "!rst".to_string()
            };
            if f == StmtForm::Immediate {
                match named.kind {
                    PropKind::Cover => {
                        sv.push_str(&format!(
                            "    always @(posedge clk) begin\n        if ({guard}) begin\n            {label}: cover ({property})\n{hit_block};\n        end\n    end\n"
                        ));
                    }
                    _ => {
                        sv.push_str(&format!(
                            "    always @(posedge clk) begin\n        if ({guard}) begin\n            {label}: {kind_name} ({property})\n{pass_block} else {fail_block};\n        end\n    end\n"
                        ));
                    }
                }
            } else {
                // Deferred: single-call actions only.
                let pass_call = pass_lines
                    .first()
                    .map(|line| format!(" {line}"))
                    .unwrap_or_default();
                let fail_call = fail_lines
                    .first()
                    .map(|line| format!(" else {line}"))
                    .unwrap_or_default();
                sv.push_str(&format!(
                    "    always @(posedge clk) begin\n        if ({guard}) begin\n            {label}: {kind_name}{deferred} ({property}){pass_call}{fail_call};\n        end\n    end\n"
                ));
            }
        }
        (PropKind::Cover, _) => {
            sv.push_str(&format!(
                "    {label}: cover property ({stmt_clock_sv} disable iff ({disable}) {property})\n{hit_block};\n"
            ));
        }
        _ => {
            sv.push_str(&format!(
                "    {label}: {kind_name} property ({stmt_clock_sv} disable iff ({disable}) {property})\n{pass_block} else {fail_block};\n"
            ));
        }
    }
    Ok(NativeParts {
        header,
        stmt: sv,
        module: checker.clone().unwrap_or_else(|| module.to_string()),
        window,
        past,
        liveness,
        property,
        checker,
        clocks,
    })
}

/// Append native SVA checkers to generated SV (opt-in).
/// Disabled config (default) or no properties returns
/// `dut_sv` byte-identical. Enabled appends one checker
/// module per property and a `bind` into `dut_module`
/// connecting each leaf input to its bound DUT expression
/// (observation port / port-group expression from
/// `bind_prop` over an `expose_versions` emission), so
/// the DUT text is a byte-identical prefix of the result.
pub fn append_native_sva(
    dut_sv: &str,
    dut_module: &str,
    props: &[(NamedProp, Vec<BoundLeaf>)],
    cfg: &NativeSvaConfig,
) -> Result<String, String> {
    if !cfg.enabled || props.is_empty() {
        return Ok(dut_sv.to_string());
    }
    if !dut_sv.contains(&format!("module {dut_module}")) {
        return Err(format!(
            "native SVA: DUT module `{dut_module}` not found in generated SV (refused by name)"
        ));
    }
    let mut out = dut_sv.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut emitted_checkers = std::collections::BTreeSet::new();
    for (named, bindings) in props {
        // Checker-packaged statements group into one
        // `checker` declaration + one bind, emitted at
        // the first statement of the checker.
        if let Prop::InChecker(name, _) = &named.prop {
            if !emitted_checkers.insert(name.clone()) {
                continue;
            }
            if !seen.insert(name.clone()) {
                return Err(format!(
                    "native SVA: duplicate checker `{name}` (refused by name)"
                ));
            }
            let group: Vec<(NamedProp, Vec<BoundLeaf>)> = props
                .iter()
                .filter(|(n, _)| {
                    matches!(&n.prop, Prop::InChecker(c, _) if c == name)
                })
                .cloned()
                .collect();
            let checker = emit_native_checker(name, &group)?;
            out.push_str(&checker.sv);
            out.push_str(&format!(
                "bind {dut_module} {name} u_ratchet_checker_{} (.clk(clk), .rst(rst)",
                sanitize(name)
            ));
            for c in &checker.clocks {
                out.push_str(&format!(", .{c}({c})"));
            }
            let mut leaves = std::collections::BTreeSet::new();
            for (n, _) in &group {
                n.leaves(&mut leaves);
            }
            let by_leaf: BTreeMap<&str, &BoundLeaf> = checker
                .bindings
                .iter()
                .map(|b| (b.leaf.as_str(), b))
                .collect();
            for leaf in &leaves {
                let b = by_leaf[leaf.as_str()];
                out.push_str(&format!(", .in_{}({})", sanitize(leaf), b.expr));
            }
            out.push_str(");\n");
            continue;
        }
        let label = sanitize(named.name.as_deref().unwrap_or("prop"));
        let module = format!("{}_sva_{label}", sanitize(dut_module));
        if !seen.insert(module.clone()) {
            return Err(format!(
                "native SVA: duplicate checker module `{module}` (refused by name)"
            ));
        }
        let checker = emit_native_sva(&module, named, bindings)?;
        out.push_str(&checker.sv);
        out.push_str(&format!(
            "bind {dut_module} {module} u_ratchet_sva_{label} (.clk(clk), .rst(rst)"
        ));
        for c in &checker.clocks {
            out.push_str(&format!(", .{c}({c})"));
        }
        let mut leaves = std::collections::BTreeSet::new();
        named.leaves(&mut leaves);
        let by_leaf: BTreeMap<&str, &BoundLeaf> =
            bindings.iter().map(|b| (b.leaf.as_str(), b)).collect();
        for leaf in &leaves {
            let b = by_leaf[leaf.as_str()];
            out.push_str(&format!(", .in_{}({})", sanitize(leaf), b.expr));
        }
        out.push_str(");\n");
    }
    Ok(out)
}

// ===================== Expr -> SV =====================

/// Translate a formal `Expr` to an SV expression. `vars`
/// resolves a variable name+sort to (expression, width).
/// Int-sorted subexpressions take the width of their context
/// (occupancy values are bounded; the caller supplies the
/// expected width for a top-level Int expression). Returns
/// (expression, width); Bool is width 1.
pub fn expr_to_sv(
    e: &Expr,
    vars: &dyn Fn(&str, Sort) -> Result<(String, u32), String>,
    expect: Option<u32>,
) -> Result<(String, u32), String> {
    match e {
        Expr::Bool(b) => Ok((if *b { "1'b1" } else { "1'b0" }.into(), 1)),
        Expr::Bv(v, 0) => {
            // Int literal (two's complement in u128).
            let w = expect.unwrap_or(32);
            Ok((lit(*v, w), w))
        }
        Expr::Bv(v, w) => Ok((lit(*v, *w), *w)),
        Expr::Var(name, sort) => vars(name, *sort),
        Expr::Not(a) => {
            let (s, _) = expr_to_sv(a, vars, Some(1))?;
            Ok((format!("(!{s})"), 1))
        }
        Expr::And(v) => {
            if v.is_empty() {
                return Ok(("1'b1".into(), 1));
            }
            let parts: Result<Vec<_>, _> =
                v.iter().map(|x| expr_to_sv(x, vars, Some(1))).collect();
            Ok((
                format!(
                    "({})",
                    parts?
                        .into_iter()
                        .map(|(s, _)| s)
                        .collect::<Vec<_>>()
                        .join(" && ")
                ),
                1,
            ))
        }
        Expr::Or(v) => {
            if v.is_empty() {
                return Ok(("1'b0".into(), 1));
            }
            let parts: Result<Vec<_>, _> =
                v.iter().map(|x| expr_to_sv(x, vars, Some(1))).collect();
            Ok((
                format!(
                    "({})",
                    parts?
                        .into_iter()
                        .map(|(s, _)| s)
                        .collect::<Vec<_>>()
                        .join(" || ")
                ),
                1,
            ))
        }
        Expr::Implies(a, b) => {
            let (sa, _) = expr_to_sv(a, vars, Some(1))?;
            let (sb, _) = expr_to_sv(b, vars, Some(1))?;
            Ok((format!("(!{sa} || {sb})"), 1))
        }
        Expr::Eq(a, b) => {
            let w = expect_width_of(a, vars).max(expect_width_of(b, vars));
            let (sa, wa) = expr_to_sv(a, vars, w)?;
            let (sb, wb) = expr_to_sv(b, vars, w)?;
            let w = wa.max(wb);
            Ok((
                format!(
                    "({} == {})",
                    width_adjust(&sa, wa, w),
                    width_adjust(&sb, wb, w)
                ),
                1,
            ))
        }
        Expr::Ite(c, a, b) => {
            let (sc, _) = expr_to_sv(c, vars, Some(1))?;
            let w = expect
                .or_else(|| expect_width_of(a, vars))
                .or_else(|| expect_width_of(b, vars));
            let (sa, wa) = expr_to_sv(a, vars, w)?;
            let (sb, wb) = expr_to_sv(b, vars, w)?;
            let w = wa.max(wb);
            Ok((
                format!(
                    "({sc} ? {} : {})",
                    width_adjust(&sa, wa, w),
                    width_adjust(&sb, wb, w)
                ),
                w,
            ))
        }
        Expr::BvBin(op, a, b) => {
            let w = expect
                .or_else(|| expect_width_of(a, vars))
                .or_else(|| expect_width_of(b, vars))
                .unwrap_or(32);
            let (sa, wa) = expr_to_sv(a, vars, Some(w))?;
            let (sb, wb) = expr_to_sv(b, vars, Some(w))?;
            let sa = width_adjust(&sa, wa, w);
            let sb = width_adjust(&sb, wb, w);
            let s = match *op {
                "bvadd" | "+" => format!("({sa} + {sb})"),
                "bvsub" | "-" => format!("({sa} - {sb})"),
                "bvmul" | "*" => format!("({sa} * {sb})"),
                // SMT-LIB div/rem by zero are total (all-ones /
                // dividend); SV / and % by zero are x. Guard to
                // the SMT semantics so the reference matches the
                // encoding exactly, fault obligations aside.
                "bvudiv" => format!("({sb} == {w}'b0 ? {} : ({sa} / {sb}))", lit(u128::MAX, w)),
                "bvurem" => format!("({sb} == {w}'b0 ? {sa} : ({sa} % {sb}))"),
                // $unsigned wrapper: SV signedness is
                // context-determined through ternary
                // branches, so a bare $signed(a)/$signed(b)
                // inlined under an unsigned ite branch
                // divides unsigned (measured: -2/2 gave
                // 0x7fffffff in the FpDivSqrtCL miter).
                // The cast must hug the operation itself:
                // wrapping the whole ternary still lets
                // context propagate through its branches.
                // Same for bvsrem/bvashr.
                "bvsdiv" => format!(
                    "({sb} == {w}'b0 ? ($signed({sa}) < 0 ? {w}'h1 : {}) : $unsigned($signed({sa}) / $signed({sb})))",
                    lit(u128::MAX, w)
                ),
                "bvsrem" => {
                    format!("({sb} == {w}'b0 ? {sa} : $unsigned($signed({sa}) % $signed({sb})))")
                }
                "bvand" => format!("({sa} & {sb})"),
                "bvor" => format!("({sa} | {sb})"),
                "bvxor" => format!("({sa} ^ {sb})"),
                "bvshl" => format!("({sa} << {sb})"),
                "bvlshr" => format!("({sa} >> {sb})"),
                "bvashr" => format!("$unsigned($signed({sa}) >>> {sb})"),
                other => return Err(format!("Expr op `{other}` has no SV form (refused by name)")),
            };
            Ok((s, w))
        }
        Expr::BvCmp(op, a, b) => {
            let w = expect_width_of(a, vars)
                .max(expect_width_of(b, vars))
                .unwrap_or(32);
            let (sa, wa) = expr_to_sv(a, vars, Some(w))?;
            let (sb, wb) = expr_to_sv(b, vars, Some(w))?;
            let sa = width_adjust(&sa, wa, w);
            let sb = width_adjust(&sb, wb, w);
            let s = match *op {
                "bvult" | "<" => format!("({sa} < {sb})"),
                "bvule" | "<=" => format!("({sa} <= {sb})"),
                "bvugt" | ">" => format!("({sa} > {sb})"),
                "bvuge" | ">=" => format!("({sa} >= {sb})"),
                "bvslt" => format!("($signed({sa}) < $signed({sb}))"),
                "bvsle" => format!("($signed({sa}) <= $signed({sb}))"),
                "bvsgt" => format!("($signed({sa}) > $signed({sb}))"),
                "bvsge" => format!("($signed({sa}) >= $signed({sb}))"),
                other => return Err(format!("Expr cmp `{other}` has no SV form (refused by name)")),
            };
            Ok((s, 1))
        }
        Expr::BvNot(a) => {
            let (s, w) = expr_to_sv(a, vars, expect)?;
            Ok((format!("(~{s})"), w))
        }
        Expr::BvNeg(a) => {
            let (s, w) = expr_to_sv(a, vars, expect)?;
            Ok((format!("(-{s})"), w))
        }
        Expr::ZExt(a, w) => {
            let (s, wa) = expr_to_sv(a, vars, None)?;
            Ok((width_adjust(&s, wa, *w), *w))
        }
        Expr::SExt(a, w) => {
            let (s, wa) = expr_to_sv(a, vars, None)?;
            if wa >= *w {
                Ok((width_adjust(&s, wa, *w), *w))
            } else {
                // s may be a slice; replication needs a simple
                // name for the sign bit. Materialize via a
                // concatenation select on a parenthesized form
                // is illegal, so use $signed resize through a
                // sized cast expression yosys/iverilog accept:
                // {{rep{s[hi]}}, s} requires s simple.
                if s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    Ok((
                        format!("{{{{{} {{{s}[{}]}}}}, {s}}}", w - wa, wa - 1),
                        *w,
                    ))
                } else {
                    // Compound operand: sign bit by
                    // shift-and-mask (part-select on a
                    // compound form is illegal), replicated
                    // over the operand. The replicated form
                    // must be 1-bit: the shift-and-mask
                    // is wa bits wide in SV, so replicating
                    // it made a rep*wa-bit concat whose
                    // truncation zero-filled the extension
                    // (MultiplierCL Mulw result, found by
                    // the Unknown-5 attack). The comparison
                    // form is 1-bit and value-exact.
                    Ok((
                        format!(
                            "{{{{{} {{((({s} >> {}) & 1'b1) == 1'b1)}}}}, {s}}}",
                            w - wa,
                            lit((wa - 1) as u128, 32)
                        ),
                        *w,
                    ))
                }
            }
        }
        Expr::Extract(a, hi, lo) => {
            let (s, wa) = expr_to_sv(a, vars, None)?;
            if s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                Ok((slice_expr_pub(&s, *hi, *lo, wa), hi - lo + 1))
            } else {
                // Shift-and-truncate form for compound operands.
                let w = hi - lo + 1;
                Ok((
                    width_adjust(&format!("({s} >> {})", lit(*lo as u128, 32)), wa, w),
                    w,
                ))
            }
        }
                Expr::App(name, _, _) => Err(format!(
            "spec application `{name}` in SV emission (refused by name; expand_apps first)"
        )),
        Expr::DataApp(name, _, _) => Err(format!(
            "datatype application `{name}` in SV emission (refused by name; spec datatypes have no SV form, SMT/Lean discharge only)"
        )),
        Expr::Forall(..) | Expr::Exists(..) => Err(
            "unbounded quantifier in SV emission (refused by name; no SV form, SMT/Lean discharge only)"
                .to_string(),
        ),
        Expr::Concat(a, b) => {
            let (sa, wa) = expr_to_sv(a, vars, None)?;
            let (sb, wb) = expr_to_sv(b, vars, None)?;
            Ok((format!("{{{sa}, {sb}}}"), wa + wb))
        }
    }
}

fn slice_expr_pub(signal: &str, hi: u32, lo: u32, total: u32) -> String {
    if lo == 0 && hi + 1 == total {
        signal.to_string()
    } else if hi == lo {
        format!("{signal}[{hi}]")
    } else {
        format!("{signal}[{hi}:{lo}]")
    }
}

fn expect_width_of(
    e: &Expr,
    vars: &dyn Fn(&str, Sort) -> Result<(String, u32), String>,
) -> Option<u32> {
    match e.sort() {
        Sort::Bool => Some(1),
        Sort::Bv(w) => Some(w),
        Sort::Data(_) => None,
        Sort::Int => match e {
            Expr::Var(name, sort) => vars(name, *sort).ok().map(|(_, w)| w),
            Expr::Ite(_, a, b) => expect_width_of(a, vars).or_else(|| expect_width_of(b, vars)),
            Expr::BvBin(_, a, b) => {
                expect_width_of(a, vars).or_else(|| expect_width_of(b, vars))
            }
            _ => None,
        },
    }
}

// ===================== tool runner =====================

/// Tool discovery mirroring the ratchet-sv discipline:
/// explicit env path, then PATH; absence is an explicit
/// skip-with-lines, or a failure under
/// `RATCHET_FORMAL_REQUIRE_TOOLS=1`.
pub fn find_tool(env_var: &str, prog: &str) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env_var) {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let p = PathBuf::from(dir).join(prog);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

pub fn require_tools() -> bool {
    std::env::var("RATCHET_FORMAL_REQUIRE_TOOLS")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// Minimum Verilator version the native-SVA differentials
/// were checked under. Older releases (e.g. Debian 5.020)
/// reject `##[m:n]`, `s_eventually`, `always`, and
/// `until`/`s_until` in property expressions, so presence
/// alone is not capability: below this version the gate
/// skips (or fails under `RATCHET_FORMAL_REQUIRE_TOOLS=1`)
/// instead of reporting UNSUPPORTED errors as test failures.
pub const MIN_VERILATOR_VERSION: (u32, u32) = (5, 55);

/// Parse `Verilator 5.055 2025-...` (also `5.020-1` distro
/// suffixes) into `(major, minor)`.
pub fn parse_verilator_version(text: &str) -> Option<(u32, u32)> {
    let rest = text.trim().strip_prefix("Verilator")?.trim_start();
    let (major, rest) = rest.split_once('.')?;
    let minor: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn verilator_version(path: &PathBuf) -> Option<(u32, u32)> {
    let out = std::process::Command::new(path)
        .arg("--version")
        .output()
        .ok()?;
    parse_verilator_version(&String::from_utf8_lossy(&out.stdout))
        .or_else(|| parse_verilator_version(&String::from_utf8_lossy(&out.stderr)))
}

/// Returns false (with a SKIP line) when the tool is absent
/// (or, for Verilator, older than `MIN_VERILATOR_VERSION`)
/// and not required; panics when required and absent/old.
pub fn tool_gate(test: &str, env_var: &str, prog: &str) -> Option<PathBuf> {
    match find_tool(env_var, prog) {
        Some(p) if prog == "verilator" => match verilator_version(&p) {
            Some(v) if v >= MIN_VERILATOR_VERSION => Some(p),
            other => {
                let found = match other {
                    Some((maj, min)) => format!("{maj}.{min:03}"),
                    None => "unparseable --version".to_string(),
                };
                let (maj, min) = MIN_VERILATOR_VERSION;
                if require_tools() {
                    panic!(
                        "{test}: verilator {found} at {} is below the checked minimum {maj}.{min:03} (set {env_var} to a newer verilator) and RATCHET_FORMAL_REQUIRE_TOOLS=1",
                        p.display()
                    );
                }
                println!(
                    "SKIP: {test}: verilator {found} at {} is below the checked minimum {maj}.{min:03} (set {env_var} to a newer verilator); check not run",
                    p.display()
                );
                None
            }
        },
        Some(p) => Some(p),
        None => {
            if require_tools() {
                panic!(
                    "{test}: {prog} not found (set {env_var} or PATH) and RATCHET_FORMAL_REQUIRE_TOOLS=1"
                );
            }
            println!(
                "SKIP: {test}: {prog} not found (set {env_var} or PATH); check not run"
            );
            None
        }
    }
}

pub struct ToolRun {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
    pub timed_out: bool,
}

/// Run a tool with a timeout; a timeout is `timed_out`
/// (Unknown), never a pass.
pub fn run_tool(
    program: &PathBuf,
    args: &[&str],
    cwd: &std::path::Path,
    timeout: Duration,
) -> ToolRun {
    run_tool_env(program, args, cwd, timeout, &[])
}

pub fn run_tool_env(
    program: &PathBuf,
    args: &[&str],
    cwd: &std::path::Path,
    timeout: Duration,
    env: &[(&str, String)],
) -> ToolRun {
    let start = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = match cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return ToolRun {
                success: false,
                stdout: String::new(),
                stderr: format!("spawn {}: {e}", program.display()),
                elapsed: start.elapsed(),
                timed_out: false,
            }
        }
    };
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let out = child.wait_with_output().ok();
                    return ToolRun {
                        success: false,
                        stdout: out
                            .as_ref()
                            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                            .unwrap_or_default(),
                        stderr: out
                            .as_ref()
                            .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
                            .unwrap_or_default(),
                        elapsed: start.elapsed(),
                        timed_out: true,
                    };
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                return ToolRun {
                    success: false,
                    stdout: String::new(),
                    stderr: format!("wait: {e}"),
                    elapsed: start.elapsed(),
                    timed_out: false,
                };
            }
        }
    }
    match child.wait_with_output() {
        Ok(out) => ToolRun {
            success: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            elapsed: start.elapsed(),
            timed_out: false,
        },
        Err(e) => ToolRun {
            success: false,
            stdout: String::new(),
            stderr: format!("output: {e}"),
            elapsed: start.elapsed(),
            timed_out: false,
        },
    }
}

// ===================== corpus specialization =====================

/// Translate an encoder specialization to the SV emitter's
/// specialization at the same parameters, so the formal
/// encoding and the emitted module describe the same
/// instance. Bool const generics become 0/1 consts;
/// `Bits::<W>::ZERO` config values become SV literals.
/// Other config values pass through as Rust expression text
/// (the emitter's config-literal form); a value it cannot
/// lower is its named error, never a silent substitution.
pub fn emit_config_for(cfg: &crate::encode::EncodeConfig) -> ratchet_sv::EmitConfig {
    let mut out = ratchet_sv::EmitConfig::new(&cfg.component);
    for (k, v) in &cfg.type_params {
        out = out.type_param(k, v);
    }
    for (k, v) in &cfg.const_params {
        out = out.const_param(k, *v);
    }
    for (k, v) in &cfg.bool_params {
        out = out.const_param(k, *v as i64);
    }
    for (k, v) in &cfg.field_lens {
        out = out.field_len(k, *v);
    }
    for (k, v) in &cfg.config_values {
        let value = if let Some(rest) = v.strip_prefix("Bits::<") {
            match rest.strip_suffix(">::ZERO") {
                Some(w) => format!("{w}'h0"),
                None => v.clone(),
            }
        } else {
            v.clone()
        };
        out = out.config_value(k, &value);
    }
    for (k, v) in &cfg.method_sites {
        out = out.method_sites(k, *v);
    }
    for (a, b) in &cfg.order_before {
        out = out.order_before(a, b);
    }
    out
}

#[cfg(test)]
mod packed_tests {
    use super::*;

    fn slice(suffix: &str, hi: u32, lo: u32, variants: u32) -> PortSlice {
        PortSlice {
            suffix: suffix.to_string(),
            hi,
            lo,
            enum_variants: variants,
        }
    }
    fn leaf(suffix: &str, expr: &str, width: u32) -> PackedLeaf {
        PackedLeaf {
            suffix: suffix.to_string(),
            expr: expr.to_string(),
            width,
        }
    }

    #[test]
    fn pack_struct_msb_first_with_truncation() {
        // Struct { clr: bool, en: bool, d: u8 } at 10 bits;
        // the census d leaf is wider and truncates.
        let slices = vec![
            slice(".clr", 9, 9, 0),
            slice(".en", 8, 8, 0),
            slice(".d", 7, 0, 0),
        ];
        let leaves = vec![
            leaf(".clr", "in_clr", 1),
            leaf(".en", "in_en", 1),
            leaf(".d", "in_d", 64),
        ];
        let packed = pack_leaves("t", &slices, 10, &leaves).unwrap();
        assert_eq!(packed.expr, "{in_clr, in_en, in_d[7:0]}");
        assert!(packed.assumptions.is_empty());
    }

    #[test]
    fn pack_array_element_zero_at_lsb() {
        let slices = vec![slice("[0]", 3, 0, 0), slice("[1]", 7, 4, 0)];
        let leaves = vec![leaf("[0]", "in_a0", 4), leaf("[1]", "in_a1", 4)];
        let packed = pack_leaves("t", &slices, 8, &leaves).unwrap();
        assert_eq!(packed.expr, "{in_a1, in_a0}");
    }

    #[test]
    fn pack_enum_payload_overlay_under_tag() {
        // Enum with 3 variants: tag [9:8], payload region
        // [7:0]; v0 payload 8 bits, v1 payload 4 bits
        // right-aligned, v2 unit.
        let slices = vec![
            slice(".tag", 9, 8, 3),
            slice(".v0.0", 7, 0, 0),
            slice(".v1.0", 3, 0, 0),
        ];
        let leaves = vec![
            leaf(".tag", "in_tag", 8),
            leaf(".v0.0", "in_v0", 8),
            leaf(".v1.0", "in_v1", 4),
        ];
        let packed = pack_leaves("t", &slices, 10, &leaves).unwrap();
        assert_eq!(packed.assumptions, vec!["(in_tag < 8'd3)".to_string()]);
        assert!(packed.expr.contains("(in_tag == 8'd0) ? in_v0[7]"), "{}", packed.expr);
        assert!(packed.expr.contains("(in_tag == 8'd1) ? in_v1[0]"), "{}", packed.expr);
        let clauses =
            slice_compare_clauses("t", "ret", &slices, 10, &leaves).unwrap();
        assert!(clauses.iter().any(|c| c.contains("ret[9:8]")), "{clauses:?}");
        assert!(
            clauses.iter().any(|c| c.contains("in_tag != 8'd0") && c.contains("ret[7:0]")),
            "{clauses:?}"
        );
        assert!(
            clauses.iter().any(|c| c.contains("in_tag != 8'd1") && c.contains("ret[3:0]")),
            "{clauses:?}"
        );
        // Property-leaf binding: tag binds, payload refuses.
        assert_eq!(
            packed_leaf_expr("t", "ret", &slices, 10, ".tag", 8).unwrap(),
            "{6'b0, ret[9:8]}"
        );
        let e = packed_leaf_expr("t", "ret", &slices, 10, ".v0.0", 8).unwrap_err();
        assert!(e.contains("exact only under its tag"), "{e}");
    }

    #[test]
    fn pack_single_variant_tag_leaf_assumed_zero() {
        let slices = vec![slice(".v0.0", 7, 0, 0)];
        let leaves = vec![leaf(".tag", "in_tag", 8), leaf(".v0.0", "in_v0", 8)];
        let packed = pack_leaves("t", &slices, 8, &leaves).unwrap();
        assert_eq!(packed.expr, "in_v0");
        assert_eq!(packed.assumptions, vec!["(in_tag == 8'd0)".to_string()]);
        assert_eq!(
            packed_leaf_expr("t", "ret", &slices, 8, ".tag", 8).unwrap(),
            "8'd0"
        );
    }

    #[test]
    fn sext_compound_operand_replicates_one_bit() {
        // Regression (Unknown-5 attack): SExt of a slice
        // (compound operand) replicated the wa-bit
        // shift-and-mask form, so the concat truncated and
        // zero-filled (MultiplierCL Mulw result). The
        // replicated form must be the 1-bit comparison.
        let e = Expr::SExt(
            Box::new(Expr::Extract(
                Box::new(Expr::bv_var("x", 64)),
                31,
                0,
            )),
            64,
        );
        let vars = |n: &str, _s: Sort| Ok((n.to_string(), 64));
        let (sv, w) = expr_to_sv(&e, &vars, None).unwrap();
        assert_eq!(w, 64);
        assert!(sv.contains("== 1"), "{sv}");
        assert!(sv.starts_with("{{32 {"), "{sv}");
    }

#[test]
    fn compare_option_value_guarded_by_is_some() {
        // Option<u8>: is_some [8], value [7:0]. The value
        // slice compares only while is_some is set; absent
        // bits are stale. A struct field spelled `value`
        // with no sibling is_some compares plainly.
        let slices = vec![slice(".is_some", 8, 8, 0), slice(".value", 7, 0, 0)];
        let leaves = vec![
            leaf(".is_some", "out_is_some", 1),
            leaf(".value", "out_value", 64),
        ];
        let clauses =
            slice_compare_clauses("t", "ret", &slices, 9, &leaves).unwrap();
        assert!(
            clauses
                .iter()
                .any(|c| c.contains("out_is_some == 1'b0") && c.contains("ret[7:0]")),
            "{clauses:?}"
        );
        assert!(
            clauses.iter().any(|c| c == "(ret[8] == out_is_some)"),
            "{clauses:?}"
        );
        let slices = vec![slice(".value", 7, 0, 0)];
        let leaves = vec![leaf(".value", "out_value", 8)];
        let clauses =
            slice_compare_clauses("t", "ret", &slices, 8, &leaves).unwrap();
        assert_eq!(clauses, vec!["(ret == out_value)".to_string()]);
    }

    #[test]
    fn pack_refusals_by_name() {
        // No slice table.
        let e = pack_leaves("t", &[], 8, &[leaf("", "in_x", 8)]).unwrap_err();
        assert!(e.contains("no slice table"), "{e}");
        // Leaf narrower than slice: extension sign unknown.
        let e = pack_leaves(
            "t",
            &[slice(".d", 7, 0, 0)],
            8,
            &[leaf(".d", "in_d", 4)],
        )
        .unwrap_err();
        assert!(e.contains("narrower"), "{e}");
        // Slice with no census leaf.
        let e = pack_leaves(
            "t",
            &[slice(".d", 7, 0, 0), slice(".e", 8, 8, 0)],
            9,
            &[leaf(".d", "in_d", 8)],
        )
        .unwrap_err();
        assert!(e.contains("no census leaf"), "{e}");
        // Census leaf with no slice (not a tag).
        let e = pack_leaves(
            "t",
            &[slice(".d", 7, 0, 0)],
            8,
            &[leaf(".d", "in_d", 8), leaf(".e", "in_e", 1)],
        )
        .unwrap_err();
        assert!(e.contains("no port slice"), "{e}");
    }
}
