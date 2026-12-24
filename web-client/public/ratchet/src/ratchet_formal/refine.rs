//! CL↔SV inductive refinement (C3 G2).
//!
//! The emitted SV module (ratchet-sv, `expose_versions`) is
//! refined against the formal transition encoding by a
//! miter: a reference module generated from the transition
//! system (boundary-state registers, combinational tick,
//! next-state / post-COMMIT / output / readiness /
//! caller-attempt wires) instantiated beside the DUT, with
//! correspondence assertions and legality assumptions.
//! Discharge is SymbiYosys `prove` (k-induction, smtbmc
//! engines; upstream z3 and cvc5 runs must agree) plus a
//! BMC base check from reset. Vendored-seed patch: that
//! SV-tool leg has no browser equivalent (no yosys/sby
//! subprocesses in WHAT) and skips/refuses by name here;
//! no refinement verdict is claimed from a browser run.
//!
//! Correspondence proved, exactly:
//! - State: at each cycle start, DUT registers (`q` phase)
//!   equal the reference post-COMMIT boundary values, per
//!   leaf class: equality for state / Poison-init /
//!   slot-valid / batch-len leaves; slot payload only while
//!   valid, Poison payload only while init, batch entry
//!   `j` only while `j < len` (stale payload registers are
//!   not reset, D5). Slot-consumed and `#[next]` leaves
//!   have no register; their correspondence is the
//!   end-of-ONCE (`v`) phase against the reference
//!   next-boundary values, asserted every cycle for every
//!   leaf (with the same payload conditionals). Plain
//!   uninit state leaves refuse by name (no init tracking
//!   exists to condition on).
//! - Inputs: callee `valid` is the TS `called` input and
//!   `arg` the packed TS argument leaves (packed-slice
//!   binding over the emitter's slice table; scalar is the
//!   one-slice case); caller `ready` / `ret` inputs are
//!   the TS caller-environment ok input and the packed
//!   ret leaves per site. Environment enum tags are
//!   assumed representable (below the variant count; a
//!   single-variant tag leaf is 0), as CL values are by
//!   construction. Unbound child callees exposed at a
//!   hierarchy top are tied valid=0, matching the encoder
//!   assumption that they are not callable.
//! - Outputs: callee `ready` equals the encoder readiness
//!   formula at the schedule point, each `ret` slice
//!   equals the corresponding TS output leaf under the
//!   fire condition (ret/arg are 0-driven when not
//!   firing/attempting, glitch-free port assign; enum
//!   payload slices compare only under their tag, padding
//!   bits are unchecked), caller `valid` equals the TS
//!   caller-site attempt expression and each `arg` slice
//!   the argument leaf expression under the attempt. A DUT
//!   caller group with no TS site refuses by name.
//! - Reset/init: BMC base from edge-aligned async reset
//!   (rst held one cycle) establishes the correspondence;
//!   the inductive step assumes it at `$initstate`.
//!   Async-reset caveat (SV P1 D9(b)): equivalence is
//!   stated under edge-aligned reset; mid-cycle reset
//!   assertion is outside the correspondence.
//! - Environment: TS legality constraints (called ⇒
//!   readiness at schedule point, call ⇒ downstream ok)
//!   and no CL fault obligation violated that tick;
//!   auto-invariant (and a supplied component invariant)
//!   assumed at `$initstate`, asserted thereafter.
//!
//! Trusted: the encoder (tick semantics, post-COMMIT
//! snapshot, readiness formulas — differentially gated in
//! C1/C2), the emitter's version-signal table (leaf →
//! phase signal slicing, differentially gated in G1),
//! yosys/sby translation, and (upstream) solver-pair
//! agreement. The
//! reference module is generated from the same `Expr` AST
//! the SMT discharge uses; `expr_to_sv` div/rem-by-zero
//! guards reproduce SMT-LIB total semantics exactly.

use crate::encode::Encoded;
use crate::smt::{Expr, Sort};
use crate::sv::{expr_to_sv, pack_leaves, sanitize, slice_compare_clauses, PackedLeaf};
use ratchet_sv::{LeafClass, PortGroup, PortKind, VersionSignal};
use std::collections::BTreeMap;

pub struct Miter {
    pub sv: String,
    pub top: String,
    pub notes: Vec<String>,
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

/// Reference wire carrying one caller-site argument leaf.
fn arg_leaf_wire(ok_input: &str, suffix: &str) -> String {
    format!("arg_{}{}", sanitize(ok_input), sanitize(suffix))
}

fn sort_width(sort: Sort) -> Option<u32> {
    match sort {
        Sort::Bool => Some(1),
        Sort::Bv(w) => Some(w),
        Sort::Int => None,
    }
}

/// Leaf width: declared sort width, or the version signal's
/// `v` width for Int-sorted occupancy leaves.
fn leaf_width(
    enc: &Encoded,
    signals: &[VersionSignal],
    leaf: &str,
    sort: Sort,
) -> Result<u32, String> {
    if let Some(w) = sort_width(sort) {
        return Ok(w);
    }
    signals
        .iter()
        .find(|s| s.leaf == leaf)
        .and_then(|s| s.v.as_ref().map(|v| v.width))
        .ok_or_else(|| {
            format!(
                "{}: Int-sorted leaf `{leaf}` has no version signal to take a width from (refused by name)",
                enc.ts.name
            )
        })
}

struct RefGen<'a> {
    enc: &'a Encoded,
    signals: &'a [VersionSignal],
    widths: BTreeMap<String, u32>,
}

impl<'a> RefGen<'a> {
    fn var_expr(&self, name: &str, sort: Sort) -> Result<(String, u32), String> {
        let ts = &self.enc.ts;
        if let Some(v) = ts.state.iter().find(|v| v.name == name) {
            let w = leaf_width(self.enc, self.signals, name, v.sort)?;
            return Ok((format!("st_{}", sanitize(name)), w));
        }
        if let Some(v) = ts.inputs.iter().find(|v| v.name == name) {
            let w = sort_width(v.sort).ok_or_else(|| {
                format!("{}: Int-sorted input `{name}` (refused by name)", ts.name)
            })?;
            return Ok((format!("in_{}", sanitize(name)), w));
        }
        if let Some(w) = self.widths.get(name) {
            return Ok((format!("w_{}", sanitize(name)), *w));
        }
        Err(format!(
            "{}: reference variable `{name}` ({sort:?}) is not state/input/step (refused by name)",
            ts.name
        ))
    }

    fn expr(&self, e: &Expr, expect: Option<u32>) -> Result<(String, u32), String> {
        expr_to_sv(e, &|n, s| self.var_expr(n, s), expect)
    }
}

/// Generate the reference module + miter top for one encoded
/// component and its exposed SV emission.
pub fn emit_miter(
    enc: &Encoded,
    dut_sv: &str,
    dut_module: &str,
    ports: &[PortGroup],
    signals: &[VersionSignal],
    invariant: Option<&Expr>,
) -> Result<Miter, String> {
    let ts = &enc.ts;
    if ts.post_commit.is_empty() {
        return Err(format!(
            "{}: transition system has no post-COMMIT snapshot (refused by name)",
            ts.name
        ));
    }
    let mut notes: Vec<String> = Vec::new();
    // Step wire widths (Int targets take the leaf's v width).
    let mut widths: BTreeMap<String, u32> = BTreeMap::new();
    for a in &ts.step {
        let w = match sort_width(a.sort) {
            Some(w) => w,
            None => {
                let base = a.target.rsplit_once('#').map(|(b, _)| b).unwrap_or(&a.target);
                leaf_width(enc, signals, base, a.sort)?
            }
        };
        widths.insert(a.target.clone(), w);
    }
    let gen = RefGen {
        enc,
        signals,
        widths,
    };
    let ref_module = format!("ref_{}", sanitize(&ts.name));
    // ---- reference module ----
    let mut sv = String::new();
    sv.push_str(&format!(
        "// ratchet-formal reference module for {} (C3 G2): generated from the\n\
         // formal transition encoding; boundary registers + combinational tick.\n",
        ts.name
    ));
    sv.push_str("`timescale 1ns/1ps\n`default_nettype none\n\n");
    sv.push_str(&format!(
        "module {ref_module} (\n    input logic clk,\n    input logic rst"
    ));
    for v in &ts.inputs {
        let w = sort_width(v.sort).ok_or_else(|| {
            format!("{}: Int-sorted input `{}` (refused by name)", ts.name, v.name)
        })?;
        sv.push_str(&format!(
            ",\n    input {} in_{}",
            logic_decl(w),
            sanitize(&v.name)
        ));
    }
    // Outputs: TS outputs, legal, obligations, auto/inv,
    // ready per method, caller attempt/arg, post/next leaves.
    let mut out_decls: Vec<String> = Vec::new();
    for (name, e) in &ts.outputs {
        let w = sort_width(e.sort()).ok_or_else(|| {
            format!("{}: Int-sorted output `{name}` (refused by name)", ts.name)
        })?;
        out_decls.push(format!(
            "    output {} out_{}",
            logic_decl(w),
            sanitize(name)
        ));
    }
    out_decls.push("    output logic legal".into());
    out_decls.push("    output logic obligations_bad".into());
    out_decls.push("    output logic auto_inv".into());
    if invariant.is_some() {
        out_decls.push("    output logic inv".into());
    }
    for m in &enc.methods {
        let prefix = m
            .called_input
            .strip_suffix("_called")
            .unwrap_or(&m.called_input);
        out_decls.push(format!("    output logic rdy_{}", sanitize(prefix)));
    }
    for site in &enc.caller_sites {
        if site.op != "rdy" {
            out_decls.push(format!(
                "    output logic attempt_{}",
                sanitize(&site.ok_input)
            ));
            for (suffix, e) in &site.arg_leaves {
                let w = sort_width(e.sort()).ok_or_else(|| {
                    format!(
                        "{}: Int caller argument leaf `{suffix}` at {} site {} (refused by name)",
                        ts.name, site.field, site.site
                    )
                })?;
                out_decls.push(format!(
                    "    output {} {}",
                    logic_decl(w),
                    arg_leaf_wire(&site.ok_input, suffix)
                ));
            }
        }
    }
    for v in &ts.state {
        let w = leaf_width(enc, signals, &v.name, v.sort)?;
        out_decls.push(format!(
            "    output {} post_{}",
            logic_decl(w),
            sanitize(&v.name)
        ));
        out_decls.push(format!(
            "    output {} next_{}",
            logic_decl(w),
            sanitize(&v.name)
        ));
    }
    for d in &out_decls {
        sv.push_str(",\n");
        sv.push_str(d);
    }
    sv.push_str("\n);\n");
    for v in &ts.state {
        let w = leaf_width(enc, signals, &v.name, v.sort)?;
        sv.push_str(&format!(
            "    {} st_{};\n    {} nx_{};\n",
            logic_decl(w),
            sanitize(&v.name),
            logic_decl(w),
            sanitize(&v.name)
        ));
    }
    for a in &ts.step {
        let w = gen.widths[&a.target];
        sv.push_str(&format!(
            "    {} w_{};\n",
            logic_decl(w),
            sanitize(&a.target)
        ));
    }
    for a in &ts.step {
        let w = gen.widths[&a.target];
        let (e, ew) = gen.expr(&a.expr, Some(w))?;
        sv.push_str(&format!(
            "    assign w_{} = {};\n",
            sanitize(&a.target),
            width_adjust(&e, ew, w)
        ));
    }
    let legal = if ts.constraints.is_empty() {
        "1'b1".to_string()
    } else {
        let parts: Result<Vec<_>, _> = ts
            .constraints
            .iter()
            .map(|c| gen.expr(c, Some(1)).map(|(s, _)| s))
            .collect();
        format!("({})", parts?.join(" && "))
    };
    sv.push_str(&format!("    assign legal = {legal};\n"));
    let obligations = if ts.obligations.is_empty() {
        "1'b0".to_string()
    } else {
        let parts: Result<Vec<_>, _> = ts
            .obligations
            .iter()
            .map(|(_, e)| gen.expr(e, Some(1)).map(|(s, _)| s))
            .collect();
        format!("({})", parts?.join(" || "))
    };
    sv.push_str(&format!(
        "    assign obligations_bad = {obligations};\n"
    ));
    let auto_inv = match &ts.auto_invariant {
        Some(e) => gen.expr(e, Some(1))?.0,
        None => "1'b1".to_string(),
    };
    sv.push_str(&format!("    assign auto_inv = {auto_inv};\n"));
    if let Some(inv) = invariant {
        let (e, _) = gen.expr(inv, Some(1))?;
        sv.push_str(&format!("    assign inv = {e};\n"));
    }
    for (name, e) in &ts.outputs {
        let w = sort_width(e.sort()).unwrap();
        let (s, sw) = gen.expr(e, Some(w))?;
        sv.push_str(&format!(
            "    assign out_{} = {};\n",
            sanitize(name),
            width_adjust(&s, sw, w)
        ));
    }
    for m in &enc.methods {
        let prefix = m
            .called_input
            .strip_suffix("_called")
            .unwrap_or(&m.called_input);
        let (s, _) = gen.expr(&m.rdy, Some(1))?;
        sv.push_str(&format!(
            "    assign rdy_{} = {s};\n",
            sanitize(prefix)
        ));
    }
    for site in &enc.caller_sites {
        if site.op == "rdy" {
            continue;
        }
        let (s, _) = gen.expr(&site.attempt, Some(1))?;
        sv.push_str(&format!(
            "    assign attempt_{} = {s};\n",
            sanitize(&site.ok_input)
        ));
        for (suffix, e) in &site.arg_leaves {
            let w = sort_width(e.sort()).unwrap();
            let (s, sw) = gen.expr(e, Some(w))?;
            sv.push_str(&format!(
                "    assign {} = {};\n",
                arg_leaf_wire(&site.ok_input, suffix),
                width_adjust(&s, sw, w)
            ));
        }
    }
    for (name, e) in &ts.post_commit {
        let sort = ts.state_sort(name).unwrap();
        let w = leaf_width(enc, signals, name, sort)?;
        let (s, sw) = gen.expr(e, Some(w))?;
        sv.push_str(&format!(
            "    assign post_{} = {};\n",
            sanitize(name),
            width_adjust(&s, sw, w)
        ));
    }
    for (name, e) in &ts.next_state {
        let sort = ts.state_sort(name).unwrap();
        let w = leaf_width(enc, signals, name, sort)?;
        let (s, sw) = gen.expr(e, Some(w))?;
        sv.push_str(&format!(
            "    assign nx_{} = {};\n",
            sanitize(name),
            width_adjust(&s, sw, w)
        ));
        sv.push_str(&format!(
            "    assign next_{} = nx_{};\n",
            sanitize(name),
            sanitize(name)
        ));
    }
    sv.push_str("    always_ff @(posedge clk or posedge rst) begin\n        if (rst) begin\n");
    for (name, e) in &ts.init {
        let sort = ts.state_sort(name).unwrap();
        let w = leaf_width(enc, signals, name, sort)?;
        let v = e.eval(&BTreeMap::new());
        sv.push_str(&format!(
            "            st_{} <= {};\n",
            sanitize(name),
            lit(v, w)
        ));
    }
    sv.push_str("        end else begin\n");
    for v in &ts.state {
        sv.push_str(&format!(
            "            st_{} <= nx_{};\n",
            sanitize(&v.name),
            sanitize(&v.name)
        ));
    }
    sv.push_str("        end\n    end\nendmodule\n\n");

    // ---- correspondence clauses ----
    let sig_of = |leaf: &str| signals.iter().find(|s| s.leaf == leaf);
    let obs_of = |leaf: &str, phase: &str| -> Result<(String, u32), String> {
        let sig = sig_of(leaf).ok_or_else(|| {
            format!(
                "{}: state leaf `{leaf}` has no version signal (refused by name)",
                ts.name
            )
        })?;
        let ps = sig.phase(phase).ok_or_else(|| {
            format!(
                "{}: leaf `{leaf}` has no {phase}-phase signal (refused by name)",
                ts.name
            )
        })?;
        let obs = ps.obs.clone().ok_or_else(|| {
            format!(
                "{}: leaf `{leaf}` emission without expose_versions (refused by name)",
                ts.name
            )
        })?;
        Ok((obs, ps.width))
    };
    // Conditional guard for payload leaves at a phase.
    let guard = |sig: &VersionSignal, phase: &str| -> Result<Option<String>, String> {
        match sig.class {
            LeafClass::SlotPayload => {
                let prefix = sig
                    .leaf
                    .split(".payload")
                    .next()
                    .unwrap_or(&sig.leaf)
                    .to_string();
                let (obs, _) = obs_of(&format!("{prefix}.valid"), phase)?;
                Ok(Some(format!("({obs} == 1'b0)")))
            }
            LeafClass::NextValue => {
                let prefix = sig
                    .leaf
                    .split(".value")
                    .next()
                    .unwrap_or(&sig.leaf)
                    .to_string();
                let (obs, _) = obs_of(&format!("{prefix}.valid"), phase)?;
                Ok(Some(format!("({obs} == 1'b0)")))
            }
            LeafClass::BatchEntry => {
                // leaf: <prefix>.entry[<j>]<suffix>
                let (prefix, rest) = sig
                    .leaf
                    .split_once(".entry[")
                    .ok_or_else(|| format!("batch entry leaf `{}`", sig.leaf))?;
                let j: u128 = rest
                    .split(']')
                    .next()
                    .unwrap_or("0")
                    .parse()
                    .map_err(|_| format!("batch entry leaf `{}`", sig.leaf))?;
                let (obs, w) = obs_of(&format!("{prefix}.len"), phase)?;
                Ok(Some(format!(
                    "({} <= {})",
                    width_adjust(&obs, w, 32),
                    lit(j, 32)
                )))
            }
            LeafClass::State if sig.uninit => {
                // Poison payload: guard on the init leaf.
                let init_leaf = if let Some((base, idx)) = sig.leaf.rsplit_once('[') {
                    format!("{base}.init[{idx}")
                } else {
                    format!("{}.init", sig.leaf)
                };
                if sig_of(&init_leaf).is_some() {
                    let (obs, _) = obs_of(&init_leaf, phase)?;
                    Ok(Some(format!("({obs} == 1'b0)")))
                } else {
                    Err(format!(
                        "{}: plain uninit state leaf `{}` has no init tracking to condition correspondence on (refused by name)",
                        ts.name, sig.leaf
                    ))
                }
            }
            _ => Ok(None),
        }
    };
    let mut r_clauses: Vec<String> = Vec::new();
    let mut rnext_clauses: Vec<String> = Vec::new();
    for v in &ts.state {
        let sig = sig_of(&v.name).ok_or_else(|| {
            format!(
                "{}: state leaf `{}` has no version signal (refused by name)",
                ts.name, v.name
            )
        })?;
        let w = leaf_width(enc, signals, &v.name, v.sort)?;
        // R: q phase vs post-COMMIT (where a register exists).
        if sig.q.is_some() {
            let (obs, ow) = obs_of(&v.name, "q")?;
            let eq = format!(
                "({} == post_{})",
                width_adjust(&obs, ow, w),
                sanitize(&v.name)
            );
            match guard(sig, "q")? {
                Some(g) => r_clauses.push(format!("({g} || {eq})")),
                None => r_clauses.push(eq),
            }
        }
        // Rnext: v phase vs next boundary.
        if sig.v.is_some() {
            let (obs, ow) = obs_of(&v.name, "v")?;
            let eq = format!(
                "({} == next_{})",
                width_adjust(&obs, ow, w),
                sanitize(&v.name)
            );
            match guard(sig, "v")? {
                Some(g) => rnext_clauses.push(format!("({g} || {eq})")),
                None => rnext_clauses.push(eq),
            }
        }
    }
    // Ready / ret / caller clauses + DUT drive mapping.
    // Packed drives: port prefix -> packed expression from
    // environment leaves; representability assumptions on
    // those leaves (enum tags) are assumed beside `legal`.
    let mut io_clauses: Vec<String> = Vec::new();
    let mut arg_drives: BTreeMap<String, String> = BTreeMap::new();
    let mut ret_drives: BTreeMap<String, String> = BTreeMap::new();
    let mut assume_clauses: Vec<String> = Vec::new();
    for m in &enc.methods {
        let prefix = m
            .called_input
            .strip_suffix("_called")
            .unwrap_or(&m.called_input)
            .to_string();
        let group = ports
            .iter()
            .find(|g| g.kind == PortKind::Callee && g.prefix == prefix)
            .ok_or_else(|| {
                format!(
                    "{}: method `{}` has no callee port group `{prefix}` (refused by name)",
                    ts.name, m.name
                )
            })?;
        io_clauses.push(format!(
            "({prefix}_ready == rdy_{})",
            sanitize(&prefix)
        ));
        // Argument: pack the census leaves into the port.
        // A multi-argument callee packs as a tuple, so leaf
        // suffixes carry the argument index.
        if group.arg_width > 0 {
            if m.arg_inputs.is_empty() {
                return Err(format!(
                    "{}: method `{}` port takes an argument the encoding does not (refused by name)",
                    ts.name, m.name
                ));
            }
            let multi = m.arg_inputs.len() > 1;
            let mut leaves: Vec<PackedLeaf> = Vec::new();
            for (arg_i, (_arg_name, arg_leaves)) in m.arg_inputs.iter().enumerate() {
                for (suffix, input) in arg_leaves {
                    let sort = m.input_sorts.get(input).copied().unwrap_or(Sort::Bool);
                    let w = sort_width(sort).ok_or_else(|| {
                        format!("{}: Int argument `{input}` (refused by name)", ts.name)
                    })?;
                    leaves.push(PackedLeaf {
                        suffix: if multi {
                            format!(".{arg_i}{suffix}")
                        } else {
                            suffix.clone()
                        },
                        expr: format!("in_{}", sanitize(input)),
                        width: w,
                    });
                }
            }
            let packed = pack_leaves(
                &format!("{}: argument of method `{}`", ts.name, m.name),
                &group.arg_slices,
                group.arg_width,
                &leaves,
            )?;
            assume_clauses.extend(packed.assumptions);
            arg_drives.insert(group.prefix.clone(), packed.expr);
        } else if m.arg_inputs.iter().any(|(_, l)| !l.is_empty()) {
            return Err(format!(
                "{}: method `{}` encoding takes an argument the port does not (refused by name)",
                ts.name, m.name
            ));
        }
        // Ret: TS output leaves `<prefix>_ret<suffix>`,
        // compared per packed slice under the fire
        // condition (ret is 0-driven when not firing).
        let ret_name = format!("{prefix}_ret");
        let ret_leaves: Vec<PackedLeaf> = ts
            .outputs
            .iter()
            .filter_map(|(n, e)| {
                let suffix = n.strip_prefix(&ret_name)?;
                if suffix.is_empty() || suffix.starts_with('.') || suffix.starts_with('[') {
                    Some((suffix.to_string(), n.clone(), e.sort()))
                } else {
                    None
                }
            })
            .map(|(suffix, n, sort)| {
                let w = sort_width(sort).ok_or_else(|| {
                    format!("{}: Int return leaf `{n}` (refused by name)", ts.name)
                })?;
                Ok(PackedLeaf {
                    suffix,
                    expr: format!("out_{}", sanitize(&n)),
                    width: w,
                })
            })
            .collect::<Result<_, String>>()?;
        if group.ret_width > 0 {
            if ret_leaves.is_empty() {
                notes.push(format!(
                    "method {} ret port unchecked (no TS output {ret_name})",
                    m.name
                ));
            } else {
                let clauses = slice_compare_clauses(
                    &format!("{}: return of method `{}`", ts.name, m.name),
                    &format!("{prefix}_ret"),
                    &group.ret_slices,
                    group.ret_width,
                    &ret_leaves,
                )?;
                for clause in clauses {
                    io_clauses.push(format!(
                        "(in_{} == 1'b0 || {clause})",
                        sanitize(&m.called_input)
                    ));
                }
            }
        } else if !ret_leaves.is_empty() {
            return Err(format!(
                "{}: method `{}` encoding returns leaves the port does not (refused by name)",
                ts.name, m.name
            ));
        }
    }
    // Caller sites.
    let mut caller_group_used: Vec<String> = Vec::new();
    for site in &enc.caller_sites {
        let groups: Vec<&PortGroup> = ports
            .iter()
            .filter(|g| {
                g.kind == PortKind::Caller
                    && g.name == site.field
                    && g.caller_index == site.elem
            })
            .collect();
        let group = groups
            .iter()
            .find(|g| g.site_index == Some(site.site))
            .or_else(|| {
                if groups.len() == 1 && site.site == 0 {
                    groups.first()
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                format!(
                    "{}: caller site {} of field `{}` has no SV port group ({} group(s) for the field; site-count correspondence refused by name)",
                    ts.name,
                    site.site,
                    site.field,
                    groups.len()
                )
            })?;
        caller_group_used.push(group.prefix.clone());
        if site.op != "rdy" {
            if group.rdy_only {
                return Err(format!(
                    "{}: caller site {} of `{}` is {} in the encoding but rdy-only in SV (refused by name)",
                    ts.name, site.site, site.field, site.op
                ));
            }
            io_clauses.push(format!(
                "({}_valid == attempt_{})",
                group.prefix,
                sanitize(&site.ok_input)
            ));
            // Arg slices vs argument leaf expressions under
            // the attempt (arg is 0-driven otherwise).
            if group.arg_width > 0 {
                if site.arg_leaves.is_empty() {
                    return Err(format!(
                        "{}: caller port {} takes an argument the encoding does not (refused by name)",
                        ts.name, group.prefix
                    ));
                }
                let leaves: Vec<PackedLeaf> = site
                    .arg_leaves
                    .iter()
                    .map(|(suffix, e)| PackedLeaf {
                        suffix: suffix.clone(),
                        expr: arg_leaf_wire(&site.ok_input, suffix),
                        width: sort_width(e.sort()).unwrap(),
                    })
                    .collect();
                let clauses = slice_compare_clauses(
                    &format!(
                        "{}: caller argument at {} site {}",
                        ts.name, site.field, site.site
                    ),
                    &format!("{}_arg", group.prefix),
                    &group.arg_slices,
                    group.arg_width,
                    &leaves,
                )?;
                for clause in clauses {
                    io_clauses.push(format!(
                        "(attempt_{} == 1'b0 || {clause})",
                        sanitize(&site.ok_input)
                    ));
                }
            } else if !site.arg_leaves.is_empty() {
                return Err(format!(
                    "{}: caller site {} of `{}` encoding passes an argument the port does not (refused by name)",
                    ts.name, site.site, site.field
                ));
            }
            // Ret drive: pack the environment ret leaves.
            if group.ret_width > 0 && !group.rdy_only {
                if site.ret_inputs.is_empty() {
                    return Err(format!(
                        "{}: caller port {} returns a value the encoding does not (refused by name)",
                        ts.name, group.prefix
                    ));
                }
                let mut leaves: Vec<PackedLeaf> = Vec::new();
                for (suffix, input, sort) in &site.ret_inputs {
                    let w = sort_width(*sort).ok_or_else(|| {
                        format!(
                            "{}: Int caller return leaf `{input}` (refused by name)",
                            ts.name
                        )
                    })?;
                    leaves.push(PackedLeaf {
                        suffix: suffix.clone(),
                        expr: format!("in_{}", sanitize(input)),
                        width: w,
                    });
                }
                let packed = pack_leaves(
                    &format!(
                        "{}: caller return at {} site {}",
                        ts.name, site.field, site.site
                    ),
                    &group.ret_slices,
                    group.ret_width,
                    &leaves,
                )?;
                assume_clauses.extend(packed.assumptions);
                ret_drives.insert(group.prefix.clone(), packed.expr);
            }
        }
    }
    for g in ports.iter().filter(|g| g.kind == PortKind::Caller) {
        if !caller_group_used.contains(&g.prefix) {
            return Err(format!(
                "{}: DUT caller group `{}` (field {}) has no TS caller site (refused by name)",
                ts.name, g.prefix, g.name
            ));
        }
    }
    for g in ports.iter().filter(|g| g.kind == PortKind::Callee) {
        if !enc
            .methods
            .iter()
            .any(|m| m.called_input == format!("{}_called", g.prefix))
        {
            notes.push(format!(
                "callee group {} tied valid=0 (unbound child callee, not callable in the encoding)",
                g.prefix
            ));
        }
    }

    // ---- miter top ----
    let top = "refine_top".to_string();
    let mut m = String::new();
    m.push_str(&format!(
        "// ratchet-formal refinement miter for {} (C3 G2).\n",
        ts.name
    ));
    m.push_str("`timescale 1ns/1ps\n`default_nettype none\n\n");
    m.push_str(&format!(
        "module {top} (\n    input logic clk,\n    input logic rst"
    ));
    for v in &ts.inputs {
        let w = sort_width(v.sort).unwrap();
        m.push_str(&format!(
            ",\n    input {} in_{}",
            logic_decl(w),
            sanitize(&v.name)
        ));
    }
    m.push_str("\n);\n");
    // DUT port wires.
    for g in ports {
        match g.kind {
            PortKind::Callee => {
                m.push_str(&format!("    logic {}_valid;\n", g.prefix));
                m.push_str(&format!("    logic {}_ready;\n", g.prefix));
                if g.arg_width > 0 {
                    m.push_str(&format!(
                        "    logic [{}:0] {}_arg;\n",
                        g.arg_width - 1,
                        g.prefix
                    ));
                }
                if g.ret_width > 0 {
                    m.push_str(&format!(
                        "    logic [{}:0] {}_ret;\n",
                        g.ret_width - 1,
                        g.prefix
                    ));
                }
            }
            PortKind::Caller => {
                if !g.rdy_only {
                    m.push_str(&format!("    logic {}_valid;\n", g.prefix));
                    if g.arg_width > 0 {
                        m.push_str(&format!(
                            "    logic [{}:0] {}_arg;\n",
                            g.arg_width - 1,
                            g.prefix
                        ));
                    }
                }
                m.push_str(&format!("    logic {}_ready;\n", g.prefix));
                if g.ret_width > 0 && !g.rdy_only {
                    m.push_str(&format!(
                        "    logic [{}:0] {}_ret;\n",
                        g.ret_width - 1,
                        g.prefix
                    ));
                }
            }
        }
    }
    for sig in signals {
        for slot in [&sig.q, &sig.v, &sig.c, &sig.d] {
            if let Some(ps) = slot {
                if let Some(obs) = &ps.obs {
                    m.push_str(&format!(
                        "    {} {obs};\n",
                        logic_decl(ps.width)
                    ));
                }
            }
        }
    }
    // Reference output wires.
    m.push_str("    logic legal, obligations_bad, auto_inv");
    if invariant.is_some() {
        m.push_str(", inv");
    }
    m.push_str(";\n");
    for (name, e) in &ts.outputs {
        let w = sort_width(e.sort()).unwrap();
        m.push_str(&format!(
            "    {} out_{};\n",
            logic_decl(w),
            sanitize(name)
        ));
    }
    for meth in &enc.methods {
        let prefix = meth
            .called_input
            .strip_suffix("_called")
            .unwrap_or(&meth.called_input);
        m.push_str(&format!("    logic rdy_{};\n", sanitize(prefix)));
    }
    for site in &enc.caller_sites {
        if site.op != "rdy" {
            m.push_str(&format!(
                "    logic attempt_{};\n",
                sanitize(&site.ok_input)
            ));
            for (suffix, e) in &site.arg_leaves {
                let w = sort_width(e.sort()).unwrap();
                m.push_str(&format!(
                    "    {} {};\n",
                    logic_decl(w),
                    arg_leaf_wire(&site.ok_input, suffix)
                ));
            }
        }
    }
    for v in &ts.state {
        let w = leaf_width(enc, signals, &v.name, v.sort)?;
        m.push_str(&format!(
            "    {} post_{};\n    {} next_{};\n",
            logic_decl(w),
            sanitize(&v.name),
            logic_decl(w),
            sanitize(&v.name)
        ));
    }
    // DUT drives.
    for g in ports {
        match g.kind {
            PortKind::Callee => {
                let called = format!("{}_called", g.prefix);
                if ts.inputs.iter().any(|v| v.name == called) {
                    m.push_str(&format!(
                        "    assign {}_valid = in_{};\n",
                        g.prefix,
                        sanitize(&called)
                    ));
                } else {
                    m.push_str(&format!("    assign {}_valid = 1'b0;\n", g.prefix));
                }
                if g.arg_width > 0 {
                    match arg_drives.get(&g.prefix) {
                        Some(expr) => {
                            m.push_str(&format!(
                                "    assign {}_arg = {expr};\n",
                                g.prefix
                            ));
                        }
                        // Unbound child callee: valid tied 0
                        // above, arg tied 0 with it.
                        None => {
                            m.push_str(&format!(
                                "    assign {}_arg = {}'b0;\n",
                                g.prefix, g.arg_width
                            ));
                        }
                    }
                }
            }
            PortKind::Caller => {
                // Drive ready/ret from the matching site inputs.
                let site = enc.caller_sites.iter().find(|s| {
                    s.field == g.name
                        && s.elem == g.caller_index
                        && (g.site_index == Some(s.site)
                            || (g.site_index.is_none() && s.site == 0))
                });
                match site {
                    Some(site) => {
                        m.push_str(&format!(
                            "    assign {}_ready = in_{};\n",
                            g.prefix,
                            sanitize(&site.ok_input)
                        ));
                        if g.ret_width > 0 && !g.rdy_only {
                            match ret_drives.get(&g.prefix) {
                                Some(expr) => {
                                    m.push_str(&format!(
                                        "    assign {}_ret = {expr};\n",
                                        g.prefix
                                    ));
                                }
                                None => {
                                    m.push_str(&format!(
                                        "    assign {}_ret = {}'b0;\n",
                                        g.prefix, g.ret_width
                                    ));
                                }
                            }
                        }
                    }
                    None => {
                        m.push_str(&format!(
                            "    assign {}_ready = 1'b0;\n",
                            g.prefix
                        ));
                        if g.ret_width > 0 && !g.rdy_only {
                            m.push_str(&format!(
                                "    assign {}_ret = {}'b0;\n",
                                g.prefix, g.ret_width
                            ));
                        }
                    }
                }
            }
        }
    }
    // DUT instance.
    m.push_str(&format!(
        "    {dut_module} dut (.clk(clk), .rst(rst)"
    ));
    for g in ports {
        m.push_str(&format!(", .{}_valid({}_valid)", g.prefix, g.prefix));
        m.push_str(&format!(", .{}_ready({}_ready)", g.prefix, g.prefix));
        if g.arg_width > 0 {
            m.push_str(&format!(", .{}_arg({}_arg)", g.prefix, g.prefix));
        }
        if g.ret_width > 0 && !g.rdy_only {
            m.push_str(&format!(", .{}_ret({}_ret)", g.prefix, g.prefix));
        }
    }
    for sig in signals {
        for slot in [&sig.q, &sig.v, &sig.c, &sig.d] {
            if let Some(ps) = slot {
                if let Some(obs) = &ps.obs {
                    m.push_str(&format!(", .{obs}({obs})"));
                }
            }
        }
    }
    m.push_str(");\n");
    // Reference instance.
    m.push_str(&format!(
        "    {ref_module} refm (.clk(clk), .rst(rst)"
    ));
    for v in &ts.inputs {
        m.push_str(&format!(
            ", .in_{}(in_{})",
            sanitize(&v.name),
            sanitize(&v.name)
        ));
    }
    for (name, _) in &ts.outputs {
        m.push_str(&format!(
            ", .out_{}(out_{})",
            sanitize(name),
            sanitize(name)
        ));
    }
    m.push_str(", .legal(legal), .obligations_bad(obligations_bad), .auto_inv(auto_inv)");
    if invariant.is_some() {
        m.push_str(", .inv(inv)");
    }
    for meth in &enc.methods {
        let prefix = meth
            .called_input
            .strip_suffix("_called")
            .unwrap_or(&meth.called_input);
        m.push_str(&format!(
            ", .rdy_{}(rdy_{})",
            sanitize(prefix),
            sanitize(prefix)
        ));
    }
    for site in &enc.caller_sites {
        if site.op != "rdy" {
            m.push_str(&format!(
                ", .attempt_{}(attempt_{})",
                sanitize(&site.ok_input),
                sanitize(&site.ok_input)
            ));
            for (suffix, _) in &site.arg_leaves {
                let wire = arg_leaf_wire(&site.ok_input, suffix);
                m.push_str(&format!(", .{wire}({wire})"));
            }
        }
    }
    for v in &ts.state {
        m.push_str(&format!(
            ", .post_{}(post_{}), .next_{}(next_{})",
            sanitize(&v.name),
            sanitize(&v.name),
            sanitize(&v.name),
            sanitize(&v.name)
        ));
    }
    m.push_str(");\n");
    let r_expr = if r_clauses.is_empty() {
        "1'b1".to_string()
    } else {
        format!("({})", r_clauses.join(" && "))
    };
    let rnext_expr = if rnext_clauses.is_empty() {
        "1'b1".to_string()
    } else {
        format!("({})", rnext_clauses.join(" && "))
    };
    let io_expr = if io_clauses.is_empty() {
        "1'b1".to_string()
    } else {
        format!("({})", io_clauses.join(" && "))
    };
    m.push_str(&format!("    wire corr_r = {r_expr};\n"));
    m.push_str(&format!("    wire corr_rnext = {rnext_expr};\n"));
    m.push_str(&format!("    wire corr_io = {io_expr};\n"));
    let assume_expr = if assume_clauses.is_empty() {
        "1'b1".to_string()
    } else {
        notes.push(format!(
            "packed-slice representability assumed on environment leaves: {}",
            assume_clauses.join(" && ")
        ));
        format!("({})", assume_clauses.join(" && "))
    };
    m.push_str(&format!("    wire packed_assume = {assume_expr};\n"));
    m.push_str(
        "`ifdef RATCHET_FORMAL_ASSERT\n    reg past_valid = 0;\n    always @(posedge clk) past_valid <= 1;\n    always @(posedge clk) begin\n        if (!past_valid) assume (rst); else assume (!rst);\n",
    );
    m.push_str(
        "`ifdef RATCHET_FORMAL_PROVE\n        if ($initstate) begin\n            assume (corr_r);\n            assume (auto_inv);\n",
    );
    if invariant.is_some() {
        m.push_str("            assume (inv);\n");
    }
    m.push_str("        end\n`endif\n");
    m.push_str("        if (past_valid) begin\n            assert (corr_r);\n            assert (auto_inv);\n");
    if invariant.is_some() {
        m.push_str("            assert (inv);\n");
    }
    m.push_str(
        "        end\n        if (!rst) begin\n            assume (legal);\n            assume (packed_assume);\n            assume (!obligations_bad);\n            assert (corr_io);\n            assert (corr_rnext);\n        end\n    end\n`endif\n",
    );
    m.push_str("endmodule\n`default_nettype wire\n");
    Ok(Miter {
        sv: format!("{dut_sv}\n{sv}{m}"),
        top,
        notes,
    })
}
