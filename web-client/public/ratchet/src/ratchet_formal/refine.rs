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
//! engines; upstream pair-required, any two independent
//! engines agreeing) plus a BMC base check from reset.
//! Vendored-seed patch: that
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

/// SymbiYosys config for a refinement miter run.
///
/// The script flattens the miter hierarchy and runs
/// `opt -full` across module boundaries before `prep`:
/// without it, `prep` optimizes DUT and reference
/// separately and the correspondence cone stays
/// duplicated (measured 2026-12-24: CrcProcessorCL
/// `corr_r` prove cvc5 Unknown at the 60 s cap with
/// plain `prep`, PASS ~4 s flattened+optimized, z3
/// PASS both ways; FpDivSqrtCL remains Unknown both
/// ways). Flattening/opt are semantics-preserving
/// yosys passes over the same assertions/assumptions;
/// the differential control is a mutated miter that
/// must still FAIL under this script (unknowns_sliced
/// `unknowns_c3_crc_opt_proven`).
pub fn sby_config(top: &str, mode: &str, depth: u32, engine: &str) -> String {
    let defines = if mode == "prove" {
        "verilog_defines -D RATCHET_FORMAL_ASSERT -D RATCHET_FORMAL_PROVE"
    } else {
        "verilog_defines -D RATCHET_FORMAL_ASSERT"
    };
    format!(
        "[options]\nmode {mode}\ndepth {depth}\n\n[engines]\nsmtbmc {engine}\n\n[script]\n{defines}\nread -sv design.sv\nhierarchy -top {top}\nflatten\nproc\nopt -full\nmemory -nomap\nopt -full\nprep -top {top}\n\n[files]\ndesign.sv\n"
    )
}

/// Slang-frontend variant of `sby_config`: `read_slang`
/// elaborates the miter directly to word-level netlist,
/// avoiding the yosys AST frontend `proc_mux` decision-tree
/// explosion on large inlined-helper processes (measured
/// 2026-12-25: FpDivSqrtCL miter yosys script 113 s plain
/// `prep` / 146 s flattened+opt, of which `proc_mux` 92 s,
/// vs ~19 s slang+flatten+`opt -fast` (~28 s with the full-opt pipeline the landed script uses, which cvc5 needs on CrcProcessorCL); the 60 s/engine cap
/// was consumed before the solver started, so the recorded
/// Unknown was a frontend timeout, not a solver verdict).
/// The script is otherwise the same assertions/assumptions;
/// differential control is a component proven under both
/// frontends plus a mutated miter that must FAIL under slang
/// (unknowns_sliced `unknowns_c3_slang_differential`).
/// Requires the yosys slang plugin (`read_slang`); tool
/// absence is skip-with-lines at the harness gate.
pub fn sby_config_slang(top: &str, mode: &str, depth: u32, engine: &str) -> String {
    let defines = if mode == "prove" {
        "-D RATCHET_FORMAL_ASSERT -D RATCHET_FORMAL_PROVE"
    } else {
        "-D RATCHET_FORMAL_ASSERT"
    };
    format!(
        "[options]\nmode {mode}\ndepth {depth}\n\n[engines]\nsmtbmc {engine}\n\n[script]\nread_slang --top {top} --empty-blackboxes {defines} design.sv\nhierarchy -top {top}\nflatten\nproc\nopt -full\nmemory -nomap\nopt -full\nprep -top {top}\n\n[files]\ndesign.sv\n"
    )
}

/// Lean slang script: `proc -noopt` + `memory -nomap` +
/// `opt_clean`, no `opt -full`/`prep`. Measured
/// 2026-12-25 on the LRU miters: `opt -full` + `prep`
/// cost ~33 s of the 60 s/engine cap on top of ~30 s
/// `read_slang` elaboration of the DUT text, so the
/// solver never started; the lean script leaves the
/// assertion/assumption set unchanged (proc/memory/
/// opt_clean are semantics-preserving yosys transforms)
/// and PseudoLruCL/TrueLruCL prove in 47 s/16 s total
/// under bitwuzla. Differential control: the
/// negated-`corr_io` mutant must still FAIL BMC under
/// this script (`unknowns_c3_lru_slang_min`).
pub fn sby_config_slang_min(top: &str, mode: &str, depth: u32, engine: &str) -> String {
    let defines = if mode == "prove" {
        "-D RATCHET_FORMAL_ASSERT -D RATCHET_FORMAL_PROVE"
    } else {
        "-D RATCHET_FORMAL_ASSERT"
    };
    format!(
        "[options]\nmode {mode}\ndepth {depth}\n\n[engines]\nsmtbmc {engine}\n\n[script]\nread_slang --top {top} --empty-blackboxes {defines} design.sv\nhierarchy -top {top}\nflatten\nproc -noopt\nmemory -nomap\nopt_clean\n\n[files]\ndesign.sv\n"
    )
}

/// Slang frontend with `opt -fast` instead of the full
/// opt/prep pipeline: constant folding across the
/// DUT/reference boundary (the slang script's win on
/// invariant-strengthened miters) at a fraction of the
/// frontend cost, leaving more of the 60 s/engine cap to
/// the solver. Assertion/assumption set unchanged;
/// differential control is the negated-`corr_io` mutant
/// under the same script.
pub fn sby_config_slang_fast(top: &str, mode: &str, depth: u32, engine: &str) -> String {
    let defines = if mode == "prove" {
        "-D RATCHET_FORMAL_ASSERT -D RATCHET_FORMAL_PROVE"
    } else {
        "-D RATCHET_FORMAL_ASSERT"
    };
    format!(
        "[options]\nmode {mode}\ndepth {depth}\n\n[engines]\nsmtbmc {engine}\n\n[script]\nread_slang --top {top} --empty-blackboxes {defines} design.sv\nhierarchy -top {top}\nflatten\nproc\nmemory -nomap\nopt -fast\nopt_clean\n\n[files]\ndesign.sv\n"
    )
}

/// Slang frontend with `opt -full` but no `prep`:
/// full optimization across the DUT/reference boundary
/// without the prep pipeline cost. Measured 2026-12-26
/// on TopPipelineCL: boolector prove PASS where
/// `opt -fast`, lean-min, and full slang (opt -full +
/// prep) all Unknown at the 60 s/engine cap -- prep
/// transforms hurt this cone, opt -full alone shrinks
/// it enough for a second engine. Assertion/assumption
/// set unchanged; differential control is the
/// negated-`corr_io` mutant under the same script.
pub fn sby_config_slang_optfull(top: &str, mode: &str, depth: u32, engine: &str) -> String {
    let defines = if mode == "prove" {
        "-D RATCHET_FORMAL_ASSERT -D RATCHET_FORMAL_PROVE"
    } else {
        "-D RATCHET_FORMAL_ASSERT"
    };
    format!(
        "[options]
mode {mode}
depth {depth}

[engines]
smtbmc {engine}

[script]
read_slang --top {top} --empty-blackboxes {defines} design.sv
hierarchy -top {top}
flatten
proc
memory -nomap
opt -full
opt_clean

[files]
design.sv
"
    )
}

/// Slang frontend with `opt -full` then ABC AIG
/// rewriting (`abc -g AND,XOR,MUX`): structural
/// rewriting of the DUT/reference datapath cones.
/// Measured 2026-12-26 on the MultiplierCL prod
/// decomposed slices: prove Unknown bitwuzla+boolector
/// at the 60 s/engine cap, BMC-6 Unknown, negated-
/// clause mutant FAIL -- ABC rewriting does not close
/// 64-bit multiply equivalence at cap either, and the
/// script is retained as a measured option for
/// datapath cones. Assertion/assumption set unchanged
/// (ABC is a semantics-preserving yosys transform);
/// differential control is the negated-clause mutant
/// under the same script.
pub fn sby_config_slang_abc(top: &str, mode: &str, depth: u32, engine: &str) -> String {
    let defines = if mode == "prove" {
        "-D RATCHET_FORMAL_ASSERT -D RATCHET_FORMAL_PROVE"
    } else {
        "-D RATCHET_FORMAL_ASSERT"
    };
    format!(
        "[options]\nmode {mode}\ndepth {depth}\n\n[engines]\nsmtbmc {engine}\n\n[script]\nread_slang --top {top} --empty-blackboxes {defines} design.sv\nhierarchy -top {top}\nflatten\nproc\nmemory -nomap\nopt -full\nabc -g AND,XOR,MUX\nopt_clean\n\n[files]\ndesign.sv\n"
    )
}

/// Miter SV spelled for the slang frontend, which does not
/// know the yosys `$initstate` system name: the initial-state
/// assumption gate becomes an init-1 flop cleared after the
/// first clock (same `past_valid` pattern the miter already
/// uses). Basecase semantics are identical (gate true only
/// at step 0); in induction the gate flop is anyinit like
/// `past_valid`, and the induction hypothesis is carried by
/// the asserted correspondence/invariant, exactly as with
/// `$initstate` (which is also false at induction start).
pub fn slang_compatible_sv(sv: &str) -> String {
    sv.replace(
        "reg past_valid = 0;",
        "reg past_valid = 0; reg initstate_r = 1; always @(posedge clk) initstate_r <= 0;",
    )
    .replace("$initstate", "initstate_r")
}

/// Slang script for SSA-transformed miters (see
/// `ssa_comb_sv`): no `proc`/`memory` (the DUT
/// combinational processes are already continuous
/// assigns; slang lowers the remaining flops), then
/// `opt_muxtree` + `opt_clean`. Measured 2026-12-26
/// on SetAssocLruCL state slice (SSA + invariant
/// assumed, prove depth 2): boolector PASS 56 s at
/// the 60 s/engine cap, vs 61 s `opt_clean` only and
/// 69 s with an added `opt_expr`; the untransformed
/// miter did not finish elaboration at cap under any
/// landed script. Assertion/assumption set unchanged;
/// differential control is the negated-clause mutant
/// under the same script.
pub fn sby_config_slang_ssa(top: &str, mode: &str, depth: u32, engine: &str) -> String {
    let defines = if mode == "prove" {
        "-D RATCHET_FORMAL_ASSERT -D RATCHET_FORMAL_PROVE"
    } else {
        "-D RATCHET_FORMAL_ASSERT"
    };
    format!(
        "[options]\nmode {mode}\ndepth {depth}\n\n[engines]\nsmtbmc {engine}\n\n[script]\nread_slang --top {top} --empty-blackboxes {defines} design.sv\nhierarchy -top {top}\nflatten\nopt_muxtree\nopt_clean\n\n[files]\ndesign.sv\n"
    )
}

struct SsaVersion {
    name: String,
    width: u32,
    expr: String,
}

struct SsaFrame {
    cond: String,
    is_else: bool,
    saved: BTreeMap<String, String>,
    then_versions: BTreeMap<String, String>,
}

struct SsaTx {
    widths: BTreeMap<String, u32>,
    versions: Vec<SsaVersion>,
    counter: u64,
}

fn ssa_subst(expr: &str, versions: &BTreeMap<String, String>) -> String {
    let bytes = expr.as_bytes();
    let mut out = String::with_capacity(expr.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_ascii_alphabetic() || c == '_' {
            let prev_ok = i == 0 || {
                let p = bytes[i - 1] as char;
                !(p.is_ascii_alphanumeric() || p == '_' || p == '.' || p == '\'')
            };
            let start = i;
            while i < bytes.len() {
                let d = bytes[i] as char;
                if d.is_ascii_alphanumeric() || d == '_' {
                    i += 1;
                } else {
                    break;
                }
            }
            let ident = &expr[start..i];
            if prev_ok {
                if let Some(v) = versions.get(ident) {
                    out.push_str(v);
                    continue;
                }
            }
            out.push_str(ident);
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

impl SsaTx {
    fn fresh(&mut self, _prefix: &str) -> String {
        // Short names: version text is megabytes and
        // name length is frontend parse time (measured
        // 2026-12-26 SetAssocLruCL base 15.5 s -> 13 s).
        self.counter += 1;
        format!("__ssa_{}", self.counter)
    }

    fn emit(
        &mut self,
        versions: &mut BTreeMap<String, String>,
        assigned: &mut Vec<String>,
        var: &str,
        expr: String,
    ) -> Result<(), String> {
        let width = *self
            .widths
            .get(var)
            .ok_or_else(|| format!("ssa_comb_sv: no declared width for `{var}` (refused by name)"))?;
        let name = self.fresh(var);
        self.versions.push(SsaVersion {
            name: name.clone(),
            width,
            expr: format!("({expr})"),
        });
        if !versions.contains_key(var) && !assigned.iter().any(|a| a == var) {
            assigned.push(var.to_string());
        }
        versions.insert(var.to_string(), name);
        Ok(())
    }

    fn do_assign(
        &mut self,
        versions: &mut BTreeMap<String, String>,
        assigned: &mut Vec<String>,
        lhs: &str,
        rhs: &str,
    ) -> Result<(), String> {
        let rhs_s = ssa_subst(rhs, versions);
        let lhs = lhs.trim();
        let (var, sel) = match lhs.find('[') {
            Some(open) if lhs.ends_with(']') => (&lhs[..open], Some(&lhs[open + 1..lhs.len() - 1])),
            _ => (lhs, None),
        };
        if var.starts_with("a_") {
            // Assert-temp assignments are dropped: the
            // sampling block is `ifdef RATCHET_SV_ASSERT`,
            // never defined in formal miter scripts.
            return Ok(());
        }
        let Some(sel) = sel else {
            return self.emit(versions, assigned, var, rhs_s);
        };
        let prev = versions.get(var).cloned().unwrap_or_else(|| var.to_string());
        let w = *self
            .widths
            .get(var)
            .ok_or_else(|| format!("ssa_comb_sv: no declared width for `{var}` (refused by name)"))?;
        if let Ok(b) = sel.trim().parse::<u32>() {
            let mut parts: Vec<String> = Vec::new();
            if b + 1 < w {
                parts.push(format!("{prev}[{}:{}]", w - 1, b + 1));
            }
            parts.push(format!("({rhs_s})"));
            if b > 0 {
                parts.push(format!("{prev}[{}:0]", b - 1));
            }
            let expr = if parts.len() > 1 {
                format!("{{{}}}", parts.join(", "))
            } else {
                parts.remove(0)
            };
            return self.emit(versions, assigned, var, expr);
        }
        if let Some((hi, lo)) = sel.split_once(':') {
            if let (Ok(hi), Ok(lo)) = (hi.trim().parse::<u32>(), lo.trim().parse::<u32>()) {
                let mut parts: Vec<String> = Vec::new();
                if hi + 1 < w {
                    parts.push(format!("{prev}[{}:{}]", w - 1, hi + 1));
                }
                parts.push(format!("({rhs_s})"));
                if lo > 0 {
                    parts.push(format!("{prev}[{}:0]", lo - 1));
                }
                let expr = if parts.len() > 1 {
                    format!("{{{}}}", parts.join(", "))
                } else {
                    parts.remove(0)
                };
                return self.emit(versions, assigned, var, expr);
            }
        }
        if let Some((idx, wid)) = sel.split_once("+:") {
            let idx_s = ssa_subst(idx.trim(), versions);
            let pw: u32 = wid
                .trim()
                .parse()
                .map_err(|_| format!("ssa_comb_sv: unparsed part-select `{lhs}` (refused by name)"))?;
            let mask = format!("({w}'h{:x} << ({idx_s}))", (1u128 << pw) - 1);
            let expr = format!("(({prev} & ~{mask}) | (({rhs_s}) << ({idx_s})))");
            return self.emit(versions, assigned, var, expr);
        }
        let sel_s = ssa_subst(sel, versions);
        let expr = format!("(({prev} & ~({w}'b1 << ({sel_s}))) | (({rhs_s}) << ({sel_s})))");
        self.emit(versions, assigned, var, expr)
    }

    fn merge_branch(
        &mut self,
        versions: &mut BTreeMap<String, String>,
        assigned: &mut Vec<String>,
        frame: SsaFrame,
    ) -> Result<(), String> {
        if frame.is_else {
            let mut keys: Vec<String> = frame.then_versions.keys().cloned().collect();
            for k in versions.keys() {
                if !keys.contains(k) {
                    keys.push(k.clone());
                }
            }
            let else_versions = std::mem::replace(versions, frame.saved.clone());
            for var in keys {
                let tv = frame
                    .then_versions
                    .get(&var)
                    .cloned()
                    .unwrap_or_else(|| frame.saved.get(&var).cloned().unwrap_or_else(|| var.clone()));
                let ev = else_versions
                    .get(&var)
                    .cloned()
                    .unwrap_or_else(|| frame.saved.get(&var).cloned().unwrap_or_else(|| var.clone()));
                if tv == ev {
                    if frame.then_versions.contains_key(&var) || else_versions.contains_key(&var) {
                        if !assigned.contains(&var) {
                            assigned.push(var.clone());
                        }
                        versions.insert(var, tv);
                    }
                    continue;
                }
                if !frame.saved.contains_key(&var)
                    && (!frame.then_versions.contains_key(&var) || !else_versions.contains_key(&var))
                {
                    return Err(format!(
                        "ssa_comb_sv: latch-risk variable `{var}` assigned on one branch with no prior version (refused by name)"
                    ));
                }
                let cond = frame.cond.clone();
                self.emit(versions, assigned, &var, format!("(({cond}) ? ({tv}) : ({ev}))"))?;
            }
        } else {
            let branch_versions = std::mem::replace(versions, frame.saved.clone());
            for (var, nv) in branch_versions {
                if frame.saved.get(&var) == Some(&nv) {
                    versions.insert(var, nv);
                    continue;
                }
                let Some(prev) = frame.saved.get(&var).cloned() else {
                    return Err(format!(
                        "ssa_comb_sv: latch-risk variable `{var}` assigned conditionally with no prior version (refused by name)"
                    ));
                };
                let cond = frame.cond.clone();
                self.emit(versions, assigned, &var, format!("(({cond}) ? ({nv}) : ({prev}))"))?;
            }
        }
        Ok(())
    }
}

fn ssa_is_literal(expr: &str) -> bool {
    let e = expr.trim().trim_start_matches('(').trim_end_matches(')').trim();
    if e == "'0" || e == "'1" {
        return true;
    }
    if let Some((width, rest)) = e.split_once('\'') {
        if !width.is_empty() && width.chars().all(|c| c.is_ascii_digit()) {
            let mut chars = rest.chars();
            if let Some(base) = chars.next() {
                return matches!(base, 'b' | 'h' | 'd')
                    && chars.all(|c| c.is_ascii_hexdigit() || c == '_');
            }
        }
    }
    false
}

fn ssa_count_refs(text: &str, refs: &mut BTreeMap<String, usize>, select_refs: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if text[i..].starts_with("__ssa_") {
            let start = i;
            i += 6;
            while i < bytes.len() {
                let d = bytes[i] as char;
                if d.is_ascii_alphanumeric() || d == '_' {
                    i += 1;
                } else {
                    break;
                }
            }
            let name = &text[start..i];
            *refs.entry(name.to_string()).or_insert(0) += 1;
            if i < bytes.len() && bytes[i] == b'[' && !select_refs.iter().any(|s| s == name) {
                select_refs.push(name.to_string());
            }
        } else {
            i += 1;
        }
    }
}

fn ssa_subst_versions(text: &str, inline: &BTreeMap<String, String>) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if text[i..].starts_with("__ssa_") {
            let start = i;
            i += 6;
            while i < bytes.len() {
                let d = bytes[i] as char;
                if d.is_ascii_alphanumeric() || d == '_' {
                    i += 1;
                } else {
                    break;
                }
            }
            let name = &text[start..i];
            match inline.get(name) {
                Some(expr) => out.push_str(expr),
                None => out.push_str(name),
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

/// Rewrite DUT `always_comb` processes into SSA
/// continuous assigns, then inline literal / single-use
/// / dead versions to a fixpoint and drop dead final
/// temp assigns. The emitter's combinational phases
/// (once/commit/reset, helper bodies inlined as
/// decision trees) make yosys `proc_mux` -- and slang's
/// internal equivalent -- the elaboration wall on large
/// components (measured 2026-12-26: SeqPlruCL miter
/// frontend ~95 s of which `proc_mux` ~60 s;
/// SetAssocLruCL ~34 s; SSA text elaborates in ~12 s /
/// ~14 s under `sby_config_slang_ssa`). Semantics are
/// the process semantics exactly: each assignment is a
/// fresh version, branch merges are muxes on the branch
/// condition wire, partial assignments are concat /
/// mask-insert over the previous version. Refused by
/// name: unparsed combinational line, missing declared
/// width, latch-risk variable (assigned conditionally
/// with no prior version). Assert-temp (`a_*`)
/// assignments are dropped, so the result must not be
/// used with `RATCHET_SV_ASSERT` defined (formal miter
/// scripts never define it). Differential control:
/// negated-clause mutant FAIL plus proven slices under
/// the transformed text (unknowns_sliced decomposed
/// LRU legs); small-component verdict equality is
/// checked in `unknowns_c3_ssa_differential`.
pub fn ssa_comb_sv(sv: &str) -> Result<String, String> {
    let mut widths: BTreeMap<String, u32> = BTreeMap::new();
    for line in sv.lines() {
        let t = line.trim();
        let t = t
            .strip_prefix("input ")
            .or_else(|| t.strip_prefix("output "))
            .or_else(|| t.strip_prefix("inout "))
            .unwrap_or(t);
        let Some(rest) = t.strip_prefix("logic ") else { continue };
        let (width, rest) = if let Some(r) = rest.strip_prefix('[') {
            let Some((hi, r)) = r.split_once(":0]") else { continue };
            let Ok(hi) = hi.trim().parse::<u32>() else { continue };
            (hi + 1, r.trim())
        } else {
            (1, rest.trim())
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let tail = rest[name.len()..].trim();
        if !name.is_empty() && (tail == "," || tail == ";") {
            widths.entry(name).or_insert(width);
        }
    }
    let lines: Vec<&str> = sv.lines().collect();
    let mut tx = SsaTx { widths, versions: Vec::new(), counter: 0 };
    let mut out: Vec<String> = Vec::new();
    let mut final_assigns: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim();
        let is_comb = t.starts_with("always_comb begin : ")
            && t["always_comb begin : ".len()..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !is_comb {
            out.push(line.to_string());
            i += 1;
            continue;
        }
        i += 1;
        let mut versions: BTreeMap<String, String> = BTreeMap::new();
        let mut assigned: Vec<String> = Vec::new();
        let mut stack: Vec<SsaFrame> = Vec::new();
        loop {
            if i >= lines.len() {
                return Err("ssa_comb_sv: unterminated always_comb block (refused by name)".to_string());
            }
            let t = lines[i].trim().to_string();
            i += 1;
            if t == "end" && stack.is_empty() {
                break;
            }
            if t.is_empty() || t.starts_with("//") {
                continue;
            }
            if let Some(cond) = t.strip_prefix("if (").and_then(|r| r.strip_suffix(") begin")) {
                let cond_s = ssa_subst(cond, &versions);
                let cw = tx.fresh("cond");
                tx.versions.push(SsaVersion {
                    name: cw.clone(),
                    width: 1,
                    expr: format!("({cond_s})"),
                });
                stack.push(SsaFrame {
                    cond: cw,
                    is_else: false,
                    saved: versions.clone(),
                    then_versions: BTreeMap::new(),
                });
                continue;
            }
            if t == "end else begin" {
                let frame = stack.pop().ok_or_else(|| {
                    "ssa_comb_sv: `end else begin` without if (refused by name)".to_string()
                })?;
                let then_versions = std::mem::replace(&mut versions, frame.saved.clone());
                stack.push(SsaFrame {
                    cond: frame.cond,
                    is_else: true,
                    saved: frame.saved,
                    then_versions,
                });
                continue;
            }
            if t == "end" {
                let frame = stack.pop().ok_or_else(|| {
                    "ssa_comb_sv: unmatched `end` (refused by name)".to_string()
                })?;
                tx.merge_branch(&mut versions, &mut assigned, frame)?;
                continue;
            }
            // Single-line `if (cond) lhs = rhs;`
            let mut handled = false;
            if let Some(rest) = t.strip_prefix("if (") {
                if let Some(close) = rest.rfind(") ") {
                    let (cond, stmt) = (&rest[..close], &rest[close + 2..]);
                    if let Some(stmt) = stmt.strip_suffix(';') {
                        if let Some((lhs, rhs)) = stmt.split_once(" = ") {
                            let cond_s = ssa_subst(cond, &versions);
                            let cw = tx.fresh("cond");
                            tx.versions.push(SsaVersion {
                                name: cw.clone(),
                                width: 1,
                                expr: format!("({cond_s})"),
                            });
                            let frame = SsaFrame {
                                cond: cw,
                                is_else: false,
                                saved: versions.clone(),
                                then_versions: BTreeMap::new(),
                            };
                            tx.do_assign(&mut versions, &mut assigned, lhs, rhs)?;
                            tx.merge_branch(&mut versions, &mut assigned, frame)?;
                            handled = true;
                        }
                    }
                }
            }
            if handled {
                continue;
            }
            if let Some(stmt) = t.strip_suffix(';') {
                if let Some((lhs, rhs)) = stmt.split_once(" = ") {
                    let lhs_ok = lhs
                        .trim()
                        .chars()
                        .next()
                        .map(|c| c.is_ascii_alphabetic() || c == '_')
                        .unwrap_or(false);
                    if lhs_ok {
                        tx.do_assign(&mut versions, &mut assigned, lhs, rhs)?;
                        continue;
                    }
                }
            }
            return Err(format!("ssa_comb_sv: unparsed comb line `{t}` (refused by name)"));
        }
        for var in &assigned {
            if let Some(v) = versions.get(var) {
                final_assigns.push(format!("    assign {var} = {v};"));
            }
        }
    }
    // Drop dead final temp assigns (temp read nowhere else).
    let mut token_counts: BTreeMap<String, usize> = BTreeMap::new();
    for line in out.iter().chain(final_assigns.iter()) {
        for tok in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|t| !t.is_empty()) {
            *token_counts.entry(tok.to_string()).or_insert(0) += 1;
        }
    }
    final_assigns.retain(|line| {
        let Some(rest) = line.trim().strip_prefix("assign ") else { return true };
        let Some((var, _)) = rest.split_once(" = ") else { return true };
        let temp = var
            .rsplit('_')
            .next()
            .map(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or(false);
        if !temp {
            return true;
        }
        token_counts.get(var).copied().unwrap_or(0) > 2
    });
    // Inline literal / single-use / dead versions to fixpoint.
    for _ in 0..8 {
        let mut refs: BTreeMap<String, usize> = BTreeMap::new();
        let mut select_refs: Vec<String> = Vec::new();
        for v in &tx.versions {
            ssa_count_refs(&v.expr, &mut refs, &mut select_refs);
        }
        for line in final_assigns.iter().chain(out.iter()) {
            ssa_count_refs(line, &mut refs, &mut select_refs);
        }
        let mut inline: BTreeMap<String, String> = BTreeMap::new();
        for v in &tx.versions {
            let n = refs.get(&v.name).copied().unwrap_or(0);
            if n == 0 {
                inline.insert(v.name.clone(), "1'b0".to_string());
            } else if (ssa_is_literal(&v.expr) || n <= 1) && !select_refs.contains(&v.name) {
                inline.insert(v.name.clone(), format!("({})", v.expr));
            }
        }
        if inline.is_empty() {
            break;
        }
        // Resolve nested inlines in version order:
        // a version only references earlier versions,
        // so one ascending pass resolves every entry.
        for v in &tx.versions {
            if let Some(expr) = inline.get(&v.name).cloned() {
                let resolved = ssa_subst_versions(&expr, &inline);
                inline.insert(v.name.clone(), resolved);
            }
        }
        tx.versions.retain(|v| !inline.contains_key(&v.name));
        for v in &mut tx.versions {
            v.expr = ssa_subst_versions(&v.expr, &inline);
        }
        for line in final_assigns.iter_mut().chain(out.iter_mut()) {
            *line = ssa_subst_versions(line, &inline);
        }
    }
    // Grouped declarations at the first module head,
    // assigns + final assigns before its `endmodule`.
    let mut by_width: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for v in &tx.versions {
        by_width.entry(v.width).or_default().push(v.name.clone());
    }
    let mut decl_lines: Vec<String> = Vec::new();
    for (width, names) in &by_width {
        for chunk in names.chunks(50) {
            if *width > 1 {
                decl_lines.push(format!("    logic [{}:0] {};", width - 1, chunk.join(",")));
            } else {
                decl_lines.push(format!("    logic {};", chunk.join(",")));
            }
        }
    }
    let mut assign_lines: Vec<String> = tx
        .versions
        .iter()
        .map(|v| format!("    assign {} = {};", v.name, v.expr))
        .collect();
    assign_lines.extend(final_assigns);
    let mut result: Vec<String> = Vec::new();
    let mut in_first_module = false;
    let mut decls_inserted = false;
    let mut assigns_inserted = false;
    for line in out {
        if !in_first_module && line.trim_start().starts_with("module ") {
            in_first_module = true;
        }
        if in_first_module && !assigns_inserted && line.trim() == "endmodule" {
            result.extend(assign_lines.iter().cloned());
            assigns_inserted = true;
        }
        result.push(line.clone());
        if in_first_module && !decls_inserted && line.trim() == ");" {
            result.extend(decl_lines.iter().cloned());
            decls_inserted = true;
        }
    }
    if !decls_inserted || !assigns_inserted {
        return Err("ssa_comb_sv: no module head/endmodule found (refused by name)".to_string());
    }
    Ok(result.join("\n") + "\n")
}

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
        Sort::Int | Sort::Data(_) => None,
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
    emit_miter_inner(enc, dut_sv, dut_module, ports, signals, invariant, None)
}

/// Sliced miter: decompose the asserted conjunction by
/// correspondence group (`corr_r`, `corr_rnext`,
/// `corr_io`, `auto_inv`, `inv`) or by clause within a
/// group (`corr_r[<i>]`, `corr_rnext[<i>]`, `corr_io[<i>]`,
/// clause order as generated). Assumptions are identical
/// to the full miter (legality, packed representability,
/// no obligation, and in prove mode full `corr_r` +
/// invariants at `$initstate`). The state-correspondence
/// and invariant assertions (`corr_r`, `auto_inv`, `inv`)
/// are asserted in every slice: they are the k-induction
/// hypothesis, and dropping them makes slice FAILs
/// spurious (measured: CrcProcessorCL `corr_io`-only
/// prove FAILs z3 from an unreachable state while the
/// full miter passes). A `corr_r[<i>]` slice asserts that
/// clause plus `auto_inv`/`inv` instead of full `corr_r`.
/// Conjunction of slice PASS verdicts (prove + BMC base
/// per slice) is exactly the full-miter PASS; a slice
/// FAIL is an induction failure of that slice, tabled
/// like a full-miter prove FAIL, never a reachable
/// counterexample by itself. Unknown slice names refuse
/// by name. This is the C3 analogue of the SM sliced
/// proving decomposition.
///
/// Multi-term decomposition: terms joined by `+`, e.g.
/// `corr_r[7]+corr_r[8]+corr_rnext[3]`. When any
/// `corr_r[<i>]` term is present (and no bare `corr_r`
/// term), the induction hypothesis is exactly those
/// `corr_r` clauses plus `auto_inv`/`inv` -- not full
/// `corr_r` -- and the `corr_rnext`/`corr_io` terms are
/// asserted now. This is the cone decomposition for
/// datapath-heavy miters (ExecuteCL/MultiplierCL): a
/// group slice still asserts full `corr_r`, so its cone
/// is the full cone. Soundness is simultaneous
/// induction: each decomposed slice proves its clauses
/// from a hypothesis subset of full `corr_r`, so the
/// conjunction of slices covering every `corr_r`,
/// `corr_rnext`, and `corr_io` clause implies the
/// full-miter one-step implication, and each slice
/// basecase covers its clauses from reset. A slice
/// whose hypothesis subset is too small FAILs
/// spuriously (induction failure), never unsoundly.
/// `assume:corr_r[<i>]` (or `assume:corr_r`) terms are
/// hypothesis-only: assumed at every past cycle, never
/// asserted, so an output slice does not re-prove
/// datapath-register preservation. `assume:corr_rnext[<i>]`
/// and `assume:corr_io[<i>]` are likewise assumed now,
/// never asserted (e.g. register-preservation from a
/// proven next-boundary correspondence slice).
/// Composition then requires every assumed clause to be
/// asserted as a plain term in some slice of the
/// decomposition; an assumed clause asserted nowhere
/// is an unproven hypothesis, and the conjunction
/// proves nothing about it.
pub fn emit_miter_sliced(
    enc: &Encoded,
    dut_sv: &str,
    dut_module: &str,
    ports: &[PortGroup],
    signals: &[VersionSignal],
    invariant: Option<&Expr>,
    slice: &str,
) -> Result<Miter, String> {
    emit_miter_inner(
        enc,
        dut_sv,
        dut_module,
        ports,
        signals,
        invariant,
        Some(slice),
    )
}

fn emit_miter_inner(
    enc: &Encoded,
    dut_sv: &str,
    dut_module: &str,
    ports: &[PortGroup],
    signals: &[VersionSignal],
    invariant: Option<&Expr>,
    slice: Option<&str>,
) -> Result<Miter, String> {
    // Ghost state (Tier 2) has no SV counterpart: the miter
    // refines observable behavior only, so ghost leaves and
    // their update assignments are excluded from the
    // reference module (named note). Model code cannot read
    // ghost, so no observable expression mentions it; an
    // invariant that does refuses by name, like monitor
    // binding.
    let mentions_ghost = |e: &Expr| -> bool {
        if enc.ghost_leaves.is_empty() {
            return false;
        }
        let mut vars = BTreeMap::new();
        e.free_vars(&mut vars);
        vars.keys().any(|n| {
            let base = n.split(['#', '@']).next().unwrap_or(n);
            enc.ghost_leaves.iter().any(|g| g == base)
        })
    };
    if let Some(inv) = invariant {
        if mentions_ghost(inv) {
            return Err(format!(
                "{}: invariant mentions ghost leaf (refused by name; ghost has no SV counterpart)",
                enc.ts.name
            ));
        }
    }
    let mut filtered = enc.ts.clone();
    let mut ghost_notes: Vec<String> = Vec::new();
    if !enc.ghost_leaves.is_empty() {
        let is_ghost = |name: &str| {
            let base = name.split('#').next().unwrap_or(name);
            enc.ghost_leaves.iter().any(|g| g == base)
        };
        filtered.state.retain(|v| !is_ghost(&v.name));
        filtered.init.retain(|(n, _)| !is_ghost(n));
        filtered.next_state.retain(|(n, _)| !is_ghost(n));
        filtered.post_commit.retain(|(n, _)| !is_ghost(n));
        filtered.step.retain(|a| !is_ghost(&a.target));
        filtered.leaves.retain(|n, _| !is_ghost(n));
        let before = filtered.constraints.len();
        filtered.constraints.retain(|c| !mentions_ghost(c));
        let dropped_c = before - filtered.constraints.len();
        let before = filtered.obligations.len();
        filtered.obligations.retain(|(_, e)| !mentions_ghost(e));
        let dropped_o = before - filtered.obligations.len();
        if filtered
            .auto_invariant
            .as_ref()
            .is_some_and(|e| mentions_ghost(e))
        {
            filtered.auto_invariant = None;
        }
        ghost_notes.push(format!(
            "ghost leaves {:?} excluded from refinement (no SV counterpart); {} ghost constraints, {} ghost obligations dropped",
            enc.ghost_leaves, dropped_c, dropped_o
        ));
    }
    let ts = &filtered;
    if ts.post_commit.is_empty() {
        return Err(format!(
            "{}: transition system has no post-COMMIT snapshot (refused by name)",
            ts.name
        ));
    }
    let mut notes: Vec<String> = ghost_notes;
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
    // Constant step targets (config-derived helper locals
    // such as `ways = 4`): substituting them into the
    // spelled expressions collapses fault path conditions
    // that are constant-false. Without this the
    // obligations disjunction inlines every fault term
    // with its full path condition (measured 2026-12-25:
    // PseudoLruCL `obligations_bad` was a single
    // 398k-char line; the yosys/slang frontend alone
    // exceeded the 60 s/engine cap and the solver never
    // started -- the LRU Unknown class). `simplify` is
    // semantics-preserving by construction; the
    // differential gate is the C3 suite (proven miters
    // stay proven, negated-corr_io mutants still FAIL).
    let mut const_map: BTreeMap<String, Expr> = BTreeMap::new();
    for _ in 0..ts.step.len().max(1) {
        let mut grew = false;
        for a in &ts.step {
            if const_map.contains_key(&a.target) {
                continue;
            }
            let e = a.expr.simplify(&const_map);
            if matches!(e, Expr::Bool(_) | Expr::Bv(..)) {
                const_map.insert(a.target.clone(), e);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    let simp = |e: &Expr| e.simplify(&const_map);
    // Obligation terms, simplified, one wire per term so
    // no spelled line inlines the whole disjunction.
    let obl_terms: Vec<(String, Vec<Expr>)> = ts
        .obligations
        .iter()
        .map(|(class, e)| {
            let e = simp(e);
            let terms = match e {
                Expr::Or(v) => v,
                Expr::Bool(false) => Vec::new(),
                other => vec![other],
            };
            (class.clone(), terms)
        })
        .collect();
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
    for (class, terms) in &obl_terms {
        for i in 0..terms.len() {
            sv.push_str(&format!(
                "    logic obl_{}_{i};\n",
                sanitize(class)
            ));
        }
    }
    for a in &ts.step {
        let w = gen.widths[&a.target];
        let (e, ew) = gen.expr(&simp(&a.expr), Some(w))?;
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
            .map(|c| gen.expr(&simp(c), Some(1)).map(|(s, _)| s))
            .collect();
        format!("({})", parts?.join(" && "))
    };
    sv.push_str(&format!("    assign legal = {legal};\n"));
    let mut obl_wires: Vec<String> = Vec::new();
    for (class, terms) in &obl_terms {
        for (i, t) in terms.iter().enumerate() {
            let (e, _) = gen.expr(t, Some(1))?;
            let wire = format!("obl_{}_{i}", sanitize(class));
            sv.push_str(&format!("    assign {wire} = {e};\n"));
            obl_wires.push(wire);
        }
    }
    let obligations = if obl_wires.is_empty() {
        "1'b0".to_string()
    } else {
        format!("({})", obl_wires.join(" || "))
    };
    sv.push_str(&format!(
        "    assign obligations_bad = {obligations};\n"
    ));
    let auto_inv = match &ts.auto_invariant {
        Some(e) => gen.expr(&simp(e), Some(1))?.0,
        None => "1'b1".to_string(),
    };
    sv.push_str(&format!("    assign auto_inv = {auto_inv};\n"));
    if let Some(inv) = invariant {
        let (e, _) = gen.expr(&simp(inv), Some(1))?;
        sv.push_str(&format!("    assign inv = {e};\n"));
    }
    for (name, e) in &ts.outputs {
        let w = sort_width(e.sort()).unwrap();
        let (s, sw) = gen.expr(&simp(e), Some(w))?;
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
        let (s, _) = gen.expr(&simp(&m.rdy), Some(1))?;
        sv.push_str(&format!(
            "    assign rdy_{} = {s};\n",
            sanitize(prefix)
        ));
    }
    for site in &enc.caller_sites {
        if site.op == "rdy" {
            continue;
        }
        let (s, _) = gen.expr(&simp(&site.attempt), Some(1))?;
        sv.push_str(&format!(
            "    assign attempt_{} = {s};\n",
            sanitize(&site.ok_input)
        ));
        for (suffix, e) in &site.arg_leaves {
            let w = sort_width(e.sort()).unwrap();
            let (s, sw) = gen.expr(&simp(e), Some(w))?;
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
        let (s, sw) = gen.expr(&simp(e), Some(w))?;
        sv.push_str(&format!(
            "    assign post_{} = {};\n",
            sanitize(name),
            width_adjust(&s, sw, w)
        ));
    }
    for (name, e) in &ts.next_state {
        let sort = ts.state_sort(name).unwrap();
        let w = leaf_width(enc, signals, name, sort)?;
        let (s, sw) = gen.expr(&simp(e), Some(w))?;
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
                // The init leaf names the Poison field, not
                // the payload sub-leaf: `pay_data[0].first`
                // guards on `pay_data.init[0]`,
                // `pay_out_data.first` on `pay_out_data.init`,
                // scalar `param_data[0]` on
                // `param_data.init[0]`. Candidates are
                // structural prefixes of the leaf; the first
                // that exists as a version signal is the
                // field's init tracking.
                let mut candidates: Vec<String> = Vec::new();
                if let Some((base, rest)) = sig.leaf.split_once('[') {
                    if let Some((idx, _)) = rest.split_once(']') {
                        candidates.push(format!("{base}.init[{idx}]"));
                    }
                }
                let mut prefix = sig.leaf.as_str();
                loop {
                    candidates.push(format!("{prefix}.init"));
                    match prefix.rsplit_once('.') {
                        Some((head, _)) => prefix = head,
                        None => break,
                    }
                }
                let init_leaf = candidates
                    .into_iter()
                    .find(|c| sig_of(c).is_some())
                    .unwrap_or_default();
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
    // Sliced assertion selection: resolve the slice name to
    // the asserted wire(s); full miter asserts every group.
    let groups: [(&str, &[String]); 3] = [
        ("corr_r", &r_clauses),
        ("corr_rnext", &rnext_clauses),
        ("corr_io", &io_clauses),
    ];
    let mut assert_past: Vec<String> = Vec::new();
    let mut assume_past: Vec<String> = Vec::new();
    let mut assume_now: Vec<String> = Vec::new();
    let mut assert_now: Vec<String> = Vec::new();
    match slice {
        None => {
            assert_past.push("corr_r".to_string());
            assert_past.push("auto_inv".to_string());
            if invariant.is_some() {
                assert_past.push("inv".to_string());
            }
            assert_now.push("corr_io".to_string());
            assert_now.push("corr_rnext".to_string());
        }
        Some(name) => {
            // Induction hypothesis in every slice (see
            // emit_miter_sliced doc). Multi-term slices
            // (`a+b+...`) with `corr_r[<i>]` terms carry
            // exactly those clauses as hypothesis.
            let terms: Vec<&str> = name.split('+').collect();
            if terms.iter().any(|t| t.is_empty()) {
                return Err(format!(
                    "{}: miter slice `{name}` has an empty term (refused by name)",
                    ts.name
                ));
            }
            fn bare<'a>(t: &'a str) -> &'a str { t.strip_prefix("assume:").unwrap_or(t) }
            let has_corr_r_clause = terms.iter().any(|t| bare(t).starts_with("corr_r["));
            let has_corr_r_group = terms.iter().any(|t| bare(t) == "corr_r");
            let assert_corr_r_group = terms.iter().any(|t| *t == "corr_r");
            if assert_corr_r_group || (!has_corr_r_clause && !has_corr_r_group) {
                assert_past.push("corr_r".to_string());
            }
            assert_past.push("auto_inv".to_string());
            // `assume:inv`: the supplied invariant is an
            // induction hypothesis instead of an asserted
            // past wire. Sound only composed with a
            // separately discharged invariant init +
            // preservation proof (the counted LRU legs
            // cite the pair-required preservation gate);
            // asserting it in every slice re-proves
            // preservation inside each slice cone, which
            // was the solver wall on SetAssocLruCL
            // (measured 2026-12-26: induction Unknown at
            // cap asserted, PASS ~20 s solver assumed).
            let assume_inv = terms.iter().any(|t| *t == "assume:inv");
            if assume_inv && invariant.is_none() {
                return Err(format!(
                    "{}: miter slice `assume:inv` with no supplied invariant (refused by name)",
                    ts.name
                ));
            }
            if invariant.is_some() {
                if assume_inv {
                    assume_past.push("inv".to_string());
                } else {
                    assert_past.push("inv".to_string());
                }
            }
            let mut defined: Vec<String> = Vec::new();
            for term in &terms {
                let assume_only = term.starts_with("assume:");
                let term = bare(term);
                if assume_only && term == "inv" {
                    continue;
                }
                if assume_only
                    && !(term == "corr_r"
                        || term.starts_with("corr_r[")
                        || term.starts_with("corr_rnext[")
                        || term.starts_with("corr_io["))
                {
                    return Err(format!(
                        "{}: miter slice `assume:{term}` is not a clause hypothesis term (refused by name)",
                        ts.name
                    ));
                }
                let mut resolved = false;
                for (gname, clauses) in &groups {
                    if term == *gname {
                        if *gname == "corr_r" && assume_only {
                            if !assume_past.iter().any(|w| w == term) {
                                assume_past.push(term.to_string());
                            }
                        } else if *gname != "corr_r" && !assert_now.iter().any(|w| w == term) {
                            assert_now.push(term.to_string());
                        }
                        resolved = true;
                    } else if let Some(idx) = term
                        .strip_prefix(gname)
                        .and_then(|r| r.strip_prefix('['))
                        .and_then(|r| r.strip_suffix(']'))
                    {
                        let i: usize = idx.parse().map_err(|_| {
                            format!(
                                "{}: miter slice `{term}` has a non-numeric clause index (refused by name)",
                                ts.name
                            )
                        })?;
                        let clause = clauses.get(i).ok_or_else(|| {
                            format!(
                                "{}: miter slice `{term}` out of range, {gname} has {} clauses (refused by name)",
                                ts.name,
                                clauses.len()
                            )
                        })?;
                        let wire = format!("{gname}_{i}");
                        if !defined.contains(&wire) {
                            m.push_str(&format!("    wire {wire} = {clause};\n"));
                            defined.push(wire.clone());
                        }
                        if *gname == "corr_r" && assume_only {
                            if !assume_past.contains(&wire) {
                                assume_past.push(wire);
                            }
                        } else if assume_only {
                            if !assume_now.contains(&wire) {
                                assume_now.push(wire);
                            }
                        } else if *gname == "corr_r" {
                            if !assert_past.contains(&wire) {
                                assert_past.push(wire);
                            }
                        } else if !assert_now.contains(&wire) {
                            assert_now.push(wire);
                        }
                        resolved = true;
                    }
                }
                if term == "auto_inv" || (term == "inv" && invariant.is_some()) {
                    resolved = true;
                }
                if !resolved {
                    return Err(format!(
                        "{}: unknown miter slice `{term}` (refused by name; groups corr_r/corr_rnext/corr_io/auto_inv/inv, clauses corr_r[i]/corr_rnext[i]/corr_io[i], multi-term a+b)",
                        ts.name
                    ));
                }
            }
            notes.push(format!("sliced miter: asserting only `{name}`"));
        }
    }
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
    // Initstate assumption mirrors the slice hypothesis:
    // full `corr_r` for the full/group miter, exactly the
    // named `corr_r` clauses for a decomposed slice, so
    // the assumption cone is the hypothesis cone.
    let mut init_assume = String::from(
        "`ifdef RATCHET_FORMAL_PROVE\n        if ($initstate) begin\n",
    );
    for w in assert_past
        .iter()
        .chain(assume_past.iter())
        .filter(|w| w.starts_with("corr_r"))
    {
        init_assume.push_str(&format!("            assume ({w});\n"));
    }
    init_assume.push_str("            assume (auto_inv);\n");
    m.push_str(&init_assume);
    if invariant.is_some() {
        m.push_str("            assume (inv);\n");
    }
    m.push_str("        end\n`endif\n");
    m.push_str("        if (past_valid) begin\n");
    for w in &assert_past {
        m.push_str(&format!("            assert ({w});\n"));
    }
    for w in &assume_past {
        m.push_str(&format!("            assume ({w});\n"));
    }
    m.push_str(
        "        end\n        if (!rst) begin\n            assume (legal);\n            assume (packed_assume);\n            assume (!obligations_bad);\n",
    );
    for w in &assume_now {
        m.push_str(&format!("            assume ({w});\n"));
    }
    for w in &assert_now {
        m.push_str(&format!("            assert ({w});\n"));
    }
    m.push_str("        end\n    end\n`endif\n");
    m.push_str("endmodule\n`default_nettype wire\n");
    Ok(Miter {
        sv: format!("{dut_sv}\n{sv}{m}"),
        top,
        notes,
    })
}
