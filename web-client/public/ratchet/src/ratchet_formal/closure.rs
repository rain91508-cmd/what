//! Coverage closure proof (2026-12-28).
//!
//! Cover-directed generation closes bins by construction
//! when it can reach them; the missing signoff question is
//! the bin it cannot close. This module classifies every
//! regular bin / cross combination and every illegal bin /
//! combination of a covergroup against a transition
//! system:
//!
//! - `Hit`: already sampled (count > 0 in the report);
//! - `Reachable`: unhit, but a legal trace within the
//!   unroll depth hits it (pair-required SAT, witness
//!   replayed concretely when the model replays);
//! - `ProvenUnreachable`: no legal trace at any length
//!   hits it, discharged by an invariant proof (one-tick,
//!   user/auto invariant, or direct induction) or by
//!   IC3/PDR when the target is state-only;
//! - `UnreachableWithinBound`: no witness within the
//!   depth and no unbounded proof -- explicitly not
//!   closure;
//! - `Unknown` / `Refused`: solver Unknown, or a named
//!   per-leg refusal (datatype leaf, out-of-domain bin,
//!   unsupported leaf expression).
//!
//! Temporal sequence bins/crosses discharge boundedly
//! first: the hit condition is the sequence attempted at
//! every fitting cycle (`Prop::compile_hit_at`; a
//! temporal cross additionally requires the value bin
//! classified at the attempt-start cycle, exactly as
//! sampling counts it). SAT is `Reachable` with a
//! replay-verified witness. When no bounded witness
//! exists, unbounded temporal unreachability discharges
//! by invariant + window: a candidate invariant
//! (one-tick / user / auto, or a Houdini-synthesized
//! conjunction over boundary state) is discharged
//! (init + preservation, never assumed), then one
//! window unroll of `history + window + 1` ticks from
//! any invariant state must show no attempt hit. Every
//! real attempt starts in an invariant state with its
//! history ticks invariant too, so the window verdict
//! covers all lengths. A bounded UNSAT whose invariant
//! routes all fail stays `UnreachableWithinBound` --
//! never closure.
//!
//! A report is `closed()` when every regular leg is hit
//! or proven unreachable and every illegal leg is proven
//! unreachable (and no illegal hit was ever sampled).
//! Reachable-but-unhit is `closable()`, not closed: the
//! witness still has to be sampled. Ignore bins/combos
//! are outside the goal by definition and are counted as
//! excluded, never discharged.
//!
//! Target expressions spell sampling classification
//! exactly, including precedence: a regular bin counts
//! only when no illegal bin (checked first) and no ignore
//! bin (checked second) of the same coverpoint contains
//! the value; a cross combination counts only when every
//! point classifies into its bin. An illegal cross
//! combination likewise requires every point to classify
//! into its regular bin (a point-level illegal hit errors
//! before the cross is examined).
//!
//! Assumptions are one-tick expressions asserted on every
//! tick, on top of the transition system's legality
//! constraints; the verdict is modulo exactly those plus
//! `ts.assumptions`. An assumption set with no legal
//! trace of the unroll depth refuses by name: vacuous
//! assumptions must never close coverage. Invariant
//! candidates are discharged, never assumed; the
//! auto-invariant is rejected with a note when it does
//! not discharge.

use crate::coverage::{stable_id, Bin, Covergroup, Coverpoint};
use crate::ic3::{prove_safety_ic3_with, Ic3Options, Ic3Verdict};
use crate::prop::Prop;
use crate::smt::{Expr, Query, SolverResult, Sort};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::TransitionSystem;
use std::collections::{BTreeMap, BTreeSet};

/// What a closure leg discharges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosureKind {
    Bin,
    Cross,
    IllegalBin,
    IllegalCross,
    TemporalBin,
    IllegalTemporalBin,
    TemporalCross,
    IllegalTemporalCross,
}

impl ClosureKind {
    pub fn name(self) -> &'static str {
        match self {
            ClosureKind::Bin => "bin",
            ClosureKind::Cross => "cross",
            ClosureKind::IllegalBin => "illegal-bin",
            ClosureKind::IllegalCross => "illegal-cross",
            ClosureKind::TemporalBin => "temporal-bin",
            ClosureKind::IllegalTemporalBin => "illegal-temporal-bin",
            ClosureKind::TemporalCross => "temporal-cross",
            ClosureKind::IllegalTemporalCross => "illegal-temporal-cross",
        }
    }
    pub fn is_illegal(self) -> bool {
        matches!(
            self,
            ClosureKind::IllegalBin
                | ClosureKind::IllegalCross
                | ClosureKind::IllegalTemporalBin
                | ClosureKind::IllegalTemporalCross
        )
    }
}

/// Per-leg closure verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClosureStatus {
    /// Already sampled at least once.
    Hit,
    /// Unhit but reachable within the depth (or by an
    /// IC3 counterexample trace); closable, not closed.
    Reachable,
    /// Unreachable at any length, proof discharged.
    ProvenUnreachable,
    /// No witness within the depth, no unbounded proof.
    /// Never closure.
    UnreachableWithinBound,
    Unknown,
    Refused(String),
}

impl ClosureStatus {
    pub fn name(&self) -> &'static str {
        match self {
            ClosureStatus::Hit => "hit",
            ClosureStatus::Reachable => "reachable",
            ClosureStatus::ProvenUnreachable => "proven-unreachable",
            ClosureStatus::UnreachableWithinBound => "unreachable-within-bound",
            ClosureStatus::Unknown => "unknown",
            ClosureStatus::Refused(_) => "refused",
        }
    }
}

/// A replay-verified witness trace for a reachable leg:
/// `inputs` drives the transition system from init,
/// every tick is legal and satisfies the assumptions,
/// and the target classification holds at `cycle`.
/// `rows` are the covergroup leaf rows per cycle, ready
/// to feed `Covergroup::sample_trace` to actually close
/// the bin.
#[derive(Clone, Debug)]
pub struct ClosureWitness {
    pub cycle: usize,
    pub inputs: Vec<BTreeMap<String, u128>>,
    pub rows: Vec<BTreeMap<String, u128>>,
}

/// One discharged proof obligation with its engine
/// results (pair-required unless single-engine was
/// explicitly configured).
#[derive(Clone, Debug)]
pub struct ClosureObligation {
    pub name: String,
    pub results: Vec<SolverResult>,
}

/// The unbounded unreachability proof for a leg.
#[derive(Clone, Debug)]
pub struct ClosureProof {
    /// `one-tick`, `invariant`, `auto-invariant`,
    /// `direct-induction`, or `ic3`.
    pub route: String,
    /// The invariant the proof discharged (for IC3, the
    /// discovered strengthening).
    pub invariant: Option<Expr>,
    pub obligations: Vec<ClosureObligation>,
    pub notes: Vec<String>,
}

/// One bin/combination leg of a closure report.
#[derive(Clone, Debug)]
pub struct ClosureLeg {
    /// Stable hierarchical id, as in the coverage report.
    pub id: String,
    pub path: Vec<String>,
    /// `point.bin` or `cross[bin,bin]`.
    pub label: String,
    pub kind: ClosureKind,
    /// Sampled count from the covergroup report (illegal
    /// legs are never counted, so 0 by construction).
    pub count: u64,
    /// Exact classification expression over one tick, when
    /// it could be spelled.
    pub expr: Option<Expr>,
    pub status: ClosureStatus,
    /// Bounded-search engine results (empty for hit /
    /// refused legs).
    pub bounded_results: Vec<SolverResult>,
    pub witness: Option<ClosureWitness>,
    pub proof: Option<ClosureProof>,
    pub notes: Vec<String>,
}

/// Closure discharge options.
#[derive(Clone, Debug)]
pub struct ClosureOptions {
    /// Bounded-search unroll depth in ticks (1..=128).
    pub depth: usize,
    /// One-tick environment assumptions, asserted every
    /// tick on top of legality constraints.
    pub assumptions: Vec<Expr>,
    /// Candidate invariant (Bool, boundary state only),
    /// discharged before use, never assumed.
    pub invariant: Option<Expr>,
    /// Try `ts.auto_invariant` as a candidate (rejected
    /// with a note when it does not discharge) and as an
    /// IC3 seed.
    pub use_auto_invariant: bool,
    /// Try IC3/PDR for state-only targets that no
    /// invariant candidate closes.
    pub use_ic3: bool,
    /// Synthesize a Houdini invariant candidate for
    /// temporal legs whose named candidates do not
    /// discharge the window proof.
    pub synthesize_temporal_invariant: bool,
    /// IC3 caps/predicates/seeds. Its solver field is
    /// overridden by `solver` below so one configuration
    /// governs every leg.
    pub ic3: Ic3Options,
    pub solver: SolverConfig,
}

impl Default for ClosureOptions {
    fn default() -> Self {
        ClosureOptions {
            depth: 8,
            assumptions: Vec::new(),
            invariant: None,
            use_auto_invariant: true,
            use_ic3: true,
            synthesize_temporal_invariant: true,
            ic3: Ic3Options::default(),
            solver: SolverConfig::default_pair(),
        }
    }
}

/// Whole-covergroup closure verdict.
#[derive(Clone, Debug)]
pub struct ClosureReport {
    pub group: String,
    /// Design instance when closure ran on one instance
    /// of a per-instance covergroup (leg ids/paths/labels
    /// carry it as first component).
    pub instance: Option<String>,
    pub depth: usize,
    /// Named assumptions the verdict is modulo:
    /// `ts.assumptions` plus the closure assumptions.
    pub assumptions: Vec<String>,
    pub legs: Vec<ClosureLeg>,
    /// Ignore bins + ignore combinations, outside the
    /// goal by definition.
    pub excluded_ignore: usize,
    pub samples: u64,
    pub illegal_hits: u64,
    pub enabled: bool,
    pub solver_description: String,
}

impl ClosureReport {
    pub fn count_status(&self, status: &ClosureStatus) -> usize {
        self.legs.iter().filter(|l| &l.status == status).count()
    }
    pub fn hit(&self) -> usize {
        self.count_status(&ClosureStatus::Hit)
    }
    pub fn reachable(&self) -> usize {
        self.count_status(&ClosureStatus::Reachable)
    }
    pub fn proven_unreachable(&self) -> usize {
        self.count_status(&ClosureStatus::ProvenUnreachable)
    }
    /// Every regular leg hit or proven unreachable, every
    /// illegal leg proven unreachable, no illegal hit
    /// ever sampled. Reachable-but-unhit is not closed.
    pub fn closed(&self) -> bool {
        self.illegal_hits == 0
            && self.legs.iter().all(|l| match l.status {
                ClosureStatus::Hit => !l.kind.is_illegal(),
                ClosureStatus::ProvenUnreachable => true,
                _ => false,
            })
    }
    /// Closed, or every remaining regular leg has a
    /// reachable witness to sample. An illegal leg that
    /// is merely reachable is never closable.
    pub fn closable(&self) -> bool {
        self.illegal_hits == 0
            && self.legs.iter().all(|l| match l.status {
                ClosureStatus::Hit => !l.kind.is_illegal(),
                ClosureStatus::Reachable => !l.kind.is_illegal(),
                ClosureStatus::ProvenUnreachable => true,
                _ => false,
            })
    }
    pub fn summary(&self) -> String {
        let mut s = format!(
            "coverage closure {}: {} hit, {} reachable, {} proven-unreachable, {} unreachable-within-bound, {} unknown, {} refused ({} legs, {} ignore excluded, depth {}); {}; {}",
            self.group,
            self.hit(),
            self.reachable(),
            self.proven_unreachable(),
            self.count_status(&ClosureStatus::UnreachableWithinBound),
            self.legs
                .iter()
                .filter(|l| l.status == ClosureStatus::Unknown)
                .count(),
            self.legs
                .iter()
                .filter(|l| matches!(l.status, ClosureStatus::Refused(_)))
                .count(),
            self.legs.len(),
            self.excluded_ignore,
            self.depth,
            if self.closed() {
                "CLOSED"
            } else if self.closable() {
                "closable (reachable legs still to sample)"
            } else {
                "not closed"
            },
            self.solver_description,
        );
        for leg in &self.legs {
            s.push_str(&format!(
                "\n  [{}] {} {}",
                leg.status.name(),
                leg.kind.name(),
                leg.label
            ));
            if let ClosureStatus::Refused(e) = &leg.status {
                s.push_str(&format!(" ({e})"));
            }
            if let Some(w) = &leg.witness {
                s.push_str(&format!(" (witness cycle {}, replay-verified)", w.cycle));
            }
            if let Some(p) = &leg.proof {
                s.push_str(&format!(" (proof: {})", p.route));
            }
        }
        s
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Counted {
    Sat,
    Unsat,
    Unknown,
}

fn counted(cfg: &SolverConfig, results: &[SolverResult]) -> Counted {
    let sat = results.iter().filter(|r| r.is_sat()).count();
    let unsat = results.iter().filter(|r| r.is_unsat()).count();
    let need = match cfg.policy {
        AgreementPolicy::PairRequired => 2,
        AgreementPolicy::SingleEngine => 1,
    };
    match (sat, unsat) {
        (n, 0) if n >= need => Counted::Sat,
        (0, n) if n >= need => Counted::Unsat,
        _ => Counted::Unknown,
    }
}

fn unsupported(e: &Expr) -> Option<&'static str> {
    match e {
        Expr::App(..) => Some("spec application"),
        Expr::DataApp(..) => Some("datatype application"),
        Expr::Forall(..) | Expr::Exists(..) => Some("unbounded quantifier"),
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, ..) => unsupported(a),
        Expr::And(v) | Expr::Or(v) => v.iter().find_map(unsupported),
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => unsupported(a).or_else(|| unsupported(b)),
        Expr::Ite(c, a, b) => unsupported(c)
            .or_else(|| unsupported(a))
            .or_else(|| unsupported(b)),
        Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => None,
    }
}

/// Bool expression over exactly the allowed variables
/// (name -> sort), in the concrete-evaluable fragment.
fn validate_bool(e: &Expr, allowed: &BTreeMap<String, Sort>, what: &str) -> Result<(), String> {
    if e.sort() != Sort::Bool {
        return Err(format!("closure: {what} is not Bool (refused by name)"));
    }
    if let Some(kind) = unsupported(e) {
        return Err(format!(
            "closure: {what} contains a {kind} (refused by name; closure targets/assumptions are scalar one-tick expressions)"
        ));
    }
    let mut free = BTreeMap::new();
    e.free_vars(&mut free);
    for (name, sort) in &free {
        match allowed.get(name) {
            None => {
                return Err(format!(
                    "closure: {what} reads `{name}`, which is not a state/input/step variable of the transition system (refused by name)"
                ))
            }
            Some(want) if want != sort => {
                return Err(format!(
                    "closure: {what} reads `{name}` at sort {sort:?}, census sort is {want:?} (refused by name)"
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

fn range_expr(ts: &TransitionSystem, point: &Coverpoint, bin: &Bin) -> Result<Expr, String> {
    if bin.lo > bin.hi {
        return Err(format!(
            "bin `{}.{}` has empty range {}..={} (refused by name)",
            point.name, bin.name, bin.lo, bin.hi
        ));
    }
    let leaf = ts.leaves.get(&point.leaf).ok_or_else(|| {
        format!(
            "coverpoint `{}` leaf `{}` is not in the census of {} (refused by name)",
            point.name, point.leaf, ts.name
        )
    })?;
    let lit = |v: u128| -> Result<Expr, String> {
        Ok(match leaf.sort() {
            Sort::Bool => {
                if v > 1 {
                    return Err(format!(
                        "bin `{}.{}` bound {v} is outside the Bool leaf `{}` domain 0..=1 (refused by name)",
                        point.name, bin.name, point.leaf
                    ));
                }
                Expr::Bool(v != 0)
            }
            Sort::Bv(w) => {
                if w < 128 && v >= (1u128 << w) {
                    return Err(format!(
                        "bin `{}.{}` bound {v} is outside the {w}-bit leaf `{}` domain (refused by name; a wrapped literal would spell a different bin)",
                        point.name, bin.name, point.leaf
                    ));
                }
                Expr::bv(v, w)
            }
            Sort::Int => {
                if v > i128::MAX as u128 {
                    return Err(format!(
                        "bin `{}.{}` bound {v} exceeds the Int leaf `{}` sample domain (refused by name)",
                        point.name, bin.name, point.leaf
                    ));
                }
                Expr::int(v as i128)
            }
            Sort::Data(name) => {
                return Err(format!(
                    "coverpoint `{}` leaf `{}` has datatype sort {name} (refused by name; bins are scalar)",
                    point.name, point.leaf
                ))
            }
        })
    };
    if bin.lo == bin.hi {
        Ok(Expr::eq(leaf.clone(), lit(bin.lo)?))
    } else {
        Ok(Expr::and(vec![
            Expr::uge(leaf.clone(), lit(bin.lo)?),
            Expr::ule(leaf.clone(), lit(bin.hi)?),
        ]))
    }
}

/// Exact sampling classification into a regular bin:
/// in range, and in no illegal bin (checked first) and
/// no ignore bin (checked second) of the same point.
fn classified_expr(ts: &TransitionSystem, point: &Coverpoint, bin: &Bin) -> Result<Expr, String> {
    let mut parts = vec![range_expr(ts, point, bin)?];
    for other in point.illegal_bins.iter().chain(point.ignore_bins.iter()) {
        parts.push(range_expr(ts, point, other)?.not());
    }
    Ok(Expr::and(parts))
}

struct TemporalTarget {
    prop: Prop,
    description: String,
    /// Temporal cross: value classification required at
    /// the attempt-start cycle (the target `expr`).
    cross_value: bool,
}

struct Target {
    id: String,
    path: Vec<String>,
    label: String,
    kind: ClosureKind,
    count: u64,
    expr: Result<Expr, String>,
    temporal: Option<TemporalTarget>,
}

fn enumerate_targets(
    ts: &TransitionSystem,
    group: &Covergroup,
) -> Result<(Vec<Target>, usize), String> {
    if group.points().is_empty() && group.temporal_points().is_empty() {
        return Err(format!(
            "closure: covergroup `{}` has no coverpoints (refused by name; closure of nothing proves nothing)",
            group.name
        ));
    }
    let mut names = BTreeSet::new();
    for p in group.points() {
        if !names.insert(p.name.clone()) {
            return Err(format!(
                "closure: duplicate coverpoint `{}` (refused by name)",
                p.name
            ));
        }
        let mut bins = BTreeSet::new();
        for b in p
            .bins
            .iter()
            .chain(p.ignore_bins.iter())
            .chain(p.illegal_bins.iter())
        {
            if !bins.insert(b.name.clone()) {
                return Err(format!(
                    "closure: coverpoint `{}` declares bin `{}` more than once across regular/ignore/illegal (refused by name; sampled counts would alias)",
                    p.name, b.name
                ));
            }
        }
    }
    for c in group.crosses() {
        if !names.insert(c.name.clone()) {
            return Err(format!(
                "closure: cross `{}` name collides with a coverpoint or another cross (refused by name; report paths would alias)",
                c.name
            ));
        }
        let mut seen_points = BTreeSet::new();
        for name in &c.points {
            if !seen_points.insert(name.clone()) {
                return Err(format!(
                    "closure: cross `{}` lists coverpoint `{name}` twice (refused by name; degenerate cross)",
                    c.name
                ));
            }
        }
        let mut combos = BTreeSet::new();
        for combo in c.ignore_combos.iter().chain(c.illegal_combos.iter()) {
            if !combos.insert(combo.clone()) {
                return Err(format!(
                    "closure: cross `{}` declares combination {combo:?} more than once across ignore/illegal (refused by name)",
                    c.name
                ));
            }
        }
    }

    for p in group.temporal_points() {
        if !names.insert(p.name.clone()) {
            return Err(format!(
                "closure: temporal coverpoint `{}` name collides with a coverpoint/cross (refused by name; report paths would alias)",
                p.name
            ));
        }
        let mut bins = BTreeSet::new();
        for b in p
            .bins
            .iter()
            .chain(p.ignore_bins.iter())
            .chain(p.illegal_bins.iter())
        {
            if !bins.insert(b.name.clone()) {
                return Err(format!(
                    "closure: temporal coverpoint `{}` declares sequence bin `{}` more than once across regular/ignore/illegal (refused by name; sampled counts would alias)",
                    p.name, b.name
                ));
            }
        }
    }
    for c in group.temporal_crosses() {
        if !names.insert(c.name.clone()) {
            return Err(format!(
                "closure: temporal cross `{}` name collides with a coverpoint/cross (refused by name; report paths would alias)",
                c.name
            ));
        }
        let mut combos = BTreeSet::new();
        for combo in c.ignore_combos.iter().chain(c.illegal_combos.iter()) {
            if !combos.insert(combo.clone()) {
                return Err(format!(
                    "closure: temporal cross `{}` declares combination {combo:?} more than once across ignore/illegal (refused by name)",
                    c.name
                ));
            }
        }
    }

    let report = group.report();
    let prefix = report.path.clone();
    let label_prefix = match &report.instance {
        Some(instance) => format!("{instance}:"),
        None => String::new(),
    };
    let mut targets = Vec::new();
    let mut excluded_ignore = 0usize;
    for point in group.points() {
        excluded_ignore += point.ignore_bins.len();
        let detail = report
            .point_details
            .iter()
            .find(|d| d.name == point.name)
            .expect("point detail");
        for bin in &point.bins {
            let count = detail
                .bins
                .iter()
                .find(|b| b.name == bin.name)
                .map(|b| b.count)
                .unwrap_or(0);
            targets.push(Target {
                id: stable_id(
                    &[prefix.clone(), vec![point.name.clone(), bin.name.clone()]]
                        .concat()
                        .iter()
                        .map(|x| x.as_str())
                        .collect::<Vec<_>>(),
                ),
                path: [prefix.clone(), vec![point.name.clone(), bin.name.clone()]].concat(),
                label: format!("{}{}.{}", label_prefix, point.name, bin.name),
                kind: ClosureKind::Bin,
                count,
                expr: classified_expr(ts, point, bin),
                temporal: None,
            });
        }
        for bin in &point.illegal_bins {
            targets.push(Target {
                id: stable_id(
                    &[prefix.clone(), vec![point.name.clone(), bin.name.clone()]]
                        .concat()
                        .iter()
                        .map(|x| x.as_str())
                        .collect::<Vec<_>>(),
                ),
                path: [prefix.clone(), vec![point.name.clone(), bin.name.clone()]].concat(),
                label: format!("{}{}.{}", label_prefix, point.name, bin.name),
                kind: ClosureKind::IllegalBin,
                count: 0,
                expr: range_expr(ts, point, bin),
                temporal: None,
            });
        }
    }
    for cross in group.crosses() {
        excluded_ignore += cross.ignore_combos.len();
        let detail = report
            .cross_details
            .iter()
            .find(|d| d.name == cross.name)
            .expect("cross detail");
        let point_bins: Vec<(&Coverpoint, Vec<&Bin>)> = cross
            .points
            .iter()
            .map(|name| {
                let point = group
                    .points()
                    .iter()
                    .find(|p| &p.name == name)
                    .expect("cross point validated at add_cross");
                (point, point.bins.iter().collect())
            })
            .collect();
        let mut combos: Vec<Vec<&Bin>> = vec![Vec::new()];
        for (_, bins) in &point_bins {
            let mut next = Vec::new();
            for prefix in &combos {
                for bin in bins {
                    let mut combo = prefix.clone();
                    combo.push(bin);
                    next.push(combo);
                }
            }
            combos = next;
        }
        for combo in combos {
            let bin_names: Vec<String> = combo.iter().map(|b| b.name.clone()).collect();
            let illegal = cross.illegal_combos.contains(&bin_names);
            if cross.ignore_combos.contains(&bin_names) {
                continue;
            }
            let expr = (|| -> Result<Expr, String> {
                let mut parts = Vec::new();
                for ((point, _), bin) in point_bins.iter().zip(combo.iter()) {
                    parts.push(classified_expr(ts, point, bin)?);
                }
                Ok(Expr::and(parts))
            })();
            let count = if illegal {
                0
            } else {
                detail
                    .combos
                    .iter()
                    .find(|c| c.bins == bin_names)
                    .map(|c| c.count)
                    .unwrap_or(0)
            };
            let mut path = prefix.clone();
            path.push(cross.name.clone());
            path.extend(bin_names.iter().cloned());
            targets.push(Target {
                id: stable_id(&path.iter().map(|x| x.as_str()).collect::<Vec<_>>()),
                path,
                label: format!("{}{}[{}]", label_prefix, cross.name, bin_names.join(",")),
                kind: if illegal {
                    ClosureKind::IllegalCross
                } else {
                    ClosureKind::Cross
                },
                count,
                expr,
                temporal: None,
            });
        }
    }
    for point in group.temporal_points() {
        excluded_ignore += point.ignore_bins.len();
        let detail = report
            .temporal_point_details
            .iter()
            .find(|d| d.name == point.name)
            .expect("temporal point detail");
        for bin in &point.bins {
            let count = detail
                .bins
                .iter()
                .find(|b| b.name == bin.name)
                .map(|b| b.count)
                .unwrap_or(0);
            targets.push(Target {
                id: stable_id(
                    &[prefix.clone(), vec![point.name.clone(), bin.name.clone()]]
                        .concat()
                        .iter()
                        .map(|x| x.as_str())
                        .collect::<Vec<_>>(),
                ),
                path: [prefix.clone(), vec![point.name.clone(), bin.name.clone()]].concat(),
                label: format!("{}{}.{}", label_prefix, point.name, bin.name),
                kind: ClosureKind::TemporalBin,
                count,
                expr: Ok(Expr::Bool(true)),
                temporal: Some(TemporalTarget {
                    prop: bin.prop.clone(),
                    description: bin.description.clone(),
                    cross_value: false,
                }),
            });
        }
        for bin in &point.illegal_bins {
            targets.push(Target {
                id: stable_id(
                    &[prefix.clone(), vec![point.name.clone(), bin.name.clone()]]
                        .concat()
                        .iter()
                        .map(|x| x.as_str())
                        .collect::<Vec<_>>(),
                ),
                path: [prefix.clone(), vec![point.name.clone(), bin.name.clone()]].concat(),
                label: format!("{}{}.{}", label_prefix, point.name, bin.name),
                kind: ClosureKind::IllegalTemporalBin,
                count: 0,
                expr: Ok(Expr::Bool(true)),
                temporal: Some(TemporalTarget {
                    prop: bin.prop.clone(),
                    description: bin.description.clone(),
                    cross_value: false,
                }),
            });
        }
    }
    for cross in group.temporal_crosses() {
        excluded_ignore += cross.ignore_combos.len();
        let detail = report
            .temporal_cross_details
            .iter()
            .find(|d| d.name == cross.name)
            .expect("temporal cross detail");
        let tpoint = group
            .temporal_points()
            .iter()
            .find(|p| p.name == cross.temporal_point)
            .expect("temporal cross point validated at add");
        let point = group
            .points()
            .iter()
            .find(|p| p.name == cross.point)
            .expect("temporal cross value point validated at add");
        for sb in &tpoint.bins {
            for vb in &point.bins {
                let bin_names = vec![sb.name.clone(), vb.name.clone()];
                let illegal = cross.illegal_combos.contains(&bin_names);
                if cross.ignore_combos.contains(&bin_names) {
                    continue;
                }
                let count = if illegal {
                    0
                } else {
                    detail
                        .combos
                        .iter()
                        .find(|c| c.bins == bin_names)
                        .map(|c| c.count)
                        .unwrap_or(0)
                };
                let mut path = prefix.clone();
                path.push(cross.name.clone());
                path.extend(bin_names.iter().cloned());
                targets.push(Target {
                    id: stable_id(&path.iter().map(|x| x.as_str()).collect::<Vec<_>>()),
                    path,
                    label: format!("{}{}[{}]", label_prefix, cross.name, bin_names.join(",")),
                    kind: if illegal {
                        ClosureKind::IllegalTemporalCross
                    } else {
                        ClosureKind::TemporalCross
                    },
                    count,
                    expr: classified_expr(ts, point, vb),
                    temporal: Some(TemporalTarget {
                        prop: sb.prop.clone(),
                        description: sb.description.clone(),
                        cross_value: true,
                    }),
                });
            }
        }
    }
    Ok((targets, excluded_ignore))
}

fn validate_ts(ts: &TransitionSystem) -> Result<BTreeMap<String, Sort>, String> {
    let mut vars: BTreeMap<String, Sort> = BTreeMap::new();
    for v in ts.state.iter().chain(ts.inputs.iter()) {
        if vars.insert(v.name.clone(), v.sort).is_some() {
            return Err(format!(
                "closure: transition system `{}` declares variable `{}` twice across state/inputs (refused by name)",
                ts.name, v.name
            ));
        }
    }
    for a in &ts.step {
        if vars.insert(a.target.clone(), a.sort).is_some() {
            return Err(format!(
                "closure: transition system `{}` step target `{}` collides with a state/input/step variable (refused by name)",
                ts.name, a.target
            ));
        }
    }
    let state_names: BTreeSet<&str> = ts.state.iter().map(|v| v.name.as_str()).collect();
    let init_names: BTreeSet<&str> = ts.init.iter().map(|(n, _)| n.as_str()).collect();
    if init_names != state_names || ts.init.len() != ts.state.len() {
        return Err(format!(
            "closure: transition system `{}` init does not cover exactly its boundary state (refused by name; an unconstrained initial value would invent reachability)",
            ts.name
        ));
    }
    for (name, expr) in &ts.init {
        let mut free = BTreeMap::new();
        expr.free_vars(&mut free);
        if !free.is_empty() || unsupported(expr).is_some() {
            return Err(format!(
                "closure: init value for `{name}` is not a closed constant expression (refused by name)"
            ));
        }
    }
    let next_names: BTreeSet<&str> = ts.next_state.iter().map(|(n, _)| n.as_str()).collect();
    if next_names != state_names || ts.next_state.len() != ts.state.len() {
        return Err(format!(
            "closure: transition system `{}` next_state does not cover exactly its boundary state (refused by name; witnesses could not replay)",
            ts.name
        ));
    }
    Ok(vars)
}

fn assert_init(ts: &TransitionSystem, q: &mut Query) {
    for (name, expr) in &ts.init {
        let lhs = Expr::var(
            format!("{name}@0"),
            ts.state_sort(name).expect("init var validated"),
        );
        q.assert(Expr::eq(lhs, expr.clone()));
    }
}

/// Replay concrete inputs from init; the first cycle the
/// target classification holds, with leaf rows. Every
/// tick must be legal and satisfy the assumptions.
fn replay(
    ts: &TransitionSystem,
    group: &Covergroup,
    target: &Expr,
    assumptions: &[Expr],
    inputs: &[BTreeMap<String, u128>],
) -> Option<ClosureWitness> {
    let mut state = ts.initial_state();
    let mut rows = Vec::new();
    for (t, tick_inputs) in inputs.iter().enumerate() {
        let (env, next, _outputs, legal, _violated) = ts.eval_tick(&state, tick_inputs);
        if !legal || assumptions.iter().any(|a| a.eval(&env) == 0) {
            return None;
        }
        rows.push(
            group
                .points()
                .iter()
                .map(|p| (p.leaf.clone(), ts.leaves[&p.leaf].eval(&env)))
                .collect::<BTreeMap<_, _>>(),
        );
        if target.eval(&env) != 0 {
            return Some(ClosureWitness {
                cycle: t,
                inputs: inputs[..=t].to_vec(),
                rows,
            });
        }
        state = next;
    }
    None
}

/// Replay concrete inputs for a temporal target: the
/// first attempt whose sequence matches (and, for a
/// temporal cross, whose attempt-start cycle classifies
/// into the value bin), with leaf rows for every census
/// leaf ready to feed `sample_trace`.
fn replay_temporal(
    ts: &TransitionSystem,
    temporal: &TemporalTarget,
    value_expr: Option<&Expr>,
    assumptions: &[Expr],
    inputs: &[BTreeMap<String, u128>],
) -> Option<ClosureWitness> {
    let mut state = ts.initial_state();
    let mut rows = Vec::new();
    let mut envs = Vec::new();
    for tick_inputs in inputs {
        let (env, next, _outputs, legal, _violated) = ts.eval_tick(&state, tick_inputs);
        if !legal || assumptions.iter().any(|a| a.eval(&env) == 0) {
            return None;
        }
        rows.push(
            ts.leaves
                .iter()
                .map(|(n, e)| (n.clone(), e.eval(&env)))
                .collect::<BTreeMap<_, _>>(),
        );
        envs.push(env);
        state = next;
    }
    let bound = temporal.prop.bind_leaf_widths(&Prop::ts_leaf_widths(ts));
    for t in 0..rows.len() {
        if bound.eval(&rows, t) != Some(true) {
            continue;
        }
        if let Some(expr) = value_expr {
            if expr.eval(&envs[t]) == 0 {
                continue;
            }
        }
        let cycle = bound.decision_cycle(&rows, t).map(|(d, _)| d).unwrap_or(t);
        return Some(ClosureWitness {
            cycle,
            inputs: inputs[..=cycle].to_vec(),
            rows: rows[..=cycle].to_vec(),
        });
    }
    None
}

/// Invariant proof that `target` never holds on a legal
/// tick modulo the assumptions: init => inv, inv /\ tick
/// /\ assumptions /\ !target => inv', inv /\ tick /\
/// assumptions => !target. The step may assume !target
/// because the safety leg excludes it at that cycle;
/// jointly this is induction over cycles. Returns the
/// proof when every leg discharges UNSAT under the
/// agreement policy, else the obligation outcomes.
fn invariant_proof(
    ts: &TransitionSystem,
    target: &Expr,
    invariant: &Expr,
    assumptions: &[Expr],
    cfg: &SolverConfig,
) -> Result<Vec<ClosureObligation>, String> {
    let mut obligations = Vec::new();
    let mut q = Query::new();
    assert_init(ts, &mut q);
    q.assert(ts.state_at(invariant, 0).not());
    obligations.push(ClosureObligation {
        name: "init".into(),
        results: cfg.check(&q)?,
    });

    let mut q = Query::new();
    ts.unroll_tick(&mut q, 0);
    q.assert(ts.state_at(invariant, 0));
    for a in assumptions {
        q.assert(ts.at_cycle(a, 0));
    }
    q.assert(ts.at_cycle(target, 0).not());
    q.assert(ts.state_at(invariant, 1).not());
    obligations.push(ClosureObligation {
        name: "step".into(),
        results: cfg.check(&q)?,
    });

    let mut q = Query::new();
    ts.unroll_tick(&mut q, 0);
    q.assert(ts.state_at(invariant, 0));
    for a in assumptions {
        q.assert(ts.at_cycle(a, 0));
    }
    q.assert(ts.at_cycle(target, 0));
    obligations.push(ClosureObligation {
        name: "safety".into(),
        results: cfg.check(&q)?,
    });
    Ok(obligations)
}

fn obligations_proven(cfg: &SolverConfig, obligations: &[ClosureObligation]) -> bool {
    obligations
        .iter()
        .all(|o| counted(cfg, &o.results) == Counted::Unsat)
}

/// Discharge `invariant` itself: init => inv and
/// inv /\ tick /\ assumptions => inv'. Never assumed.
fn invariant_discharge(
    ts: &TransitionSystem,
    invariant: &Expr,
    assumptions: &[Expr],
    cfg: &SolverConfig,
) -> Result<Vec<ClosureObligation>, String> {
    let mut obligations = Vec::new();
    let mut q = Query::new();
    assert_init(ts, &mut q);
    q.assert(ts.state_at(invariant, 0).not());
    obligations.push(ClosureObligation {
        name: "invariant-init".into(),
        results: cfg.check(&q)?,
    });
    let mut q = Query::new();
    ts.unroll_tick(&mut q, 0);
    q.assert(ts.state_at(invariant, 0));
    for a in assumptions {
        q.assert(ts.at_cycle(a, 0));
    }
    q.assert(ts.state_at(invariant, 1).not());
    obligations.push(ClosureObligation {
        name: "invariant-step".into(),
        results: cfg.check(&q)?,
    });
    Ok(obligations)
}

/// Unbounded temporal unreachability by invariant +
/// window. Obligations: invariant init/step (discharged
/// here, never assumed) and the window query -- any
/// `history + window + 1` legal ticks whose tick-start
/// states all satisfy the invariant (justified for real
/// traces by the first two obligations) contain no hit
/// for the attempt starting at cycle `history`, with
/// the temporal-cross value classification at that
/// cycle. Every sampled attempt has exactly this shape,
/// so UNSAT on all three is unreachability at any
/// length.
fn temporal_window_proof(
    ts: &TransitionSystem,
    temporal: &TemporalTarget,
    value_expr: Option<&Expr>,
    invariant: &Expr,
    assumptions: &[Expr],
    cfg: &SolverConfig,
    window: usize,
    history: usize,
) -> Result<Vec<ClosureObligation>, String> {
    let mut obligations = invariant_discharge(ts, invariant, assumptions, cfg)?;
    let depth = history + window + 1;
    let mut q = Query::new();
    for t in 0..depth {
        ts.unroll_tick(&mut q, t);
        q.assert(ts.state_at(invariant, t));
        for a in assumptions {
            q.assert(ts.at_cycle(a, t));
        }
    }
    let hit = temporal.prop.compile_hit_at(ts, history, depth)?;
    q.assert(match value_expr {
        Some(e) => Expr::and(vec![hit, ts.at_cycle(e, history)]),
        None => hit,
    });
    obligations.push(ClosureObligation {
        name: "temporal-window".into(),
        results: cfg.check(&q)?,
    });
    Ok(obligations)
}

fn collect_constants(e: &Expr, out: &mut BTreeSet<i128>) {
    match e {
        Expr::Bv(v, 0) => {
            out.insert(*v as i128);
        }
        Expr::Bv(v, w) if *w <= 64 => {
            out.insert(*v as i128);
        }
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, ..) => collect_constants(a, out),
        Expr::And(v) | Expr::Or(v) => {
            for a in v {
                collect_constants(a, out);
            }
        }
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => {
            collect_constants(a, out);
            collect_constants(b, out);
        }
        Expr::Ite(c, a, b) => {
            collect_constants(c, out);
            collect_constants(a, out);
            collect_constants(b, out);
        }
        _ => {}
    }
}

/// Houdini greatest-inductive-subset synthesis over a
/// boundary-state candidate pool: Bool state variables
/// and negations, numeric comparisons against constants
/// the system spells (each +/-1), and Bool-guarded
/// comparisons. Model-guided rounds drop candidates
/// falsified at init or by one tick from the surviving
/// conjunction; the result is inductive by construction
/// of the final round, and is still discharged by
/// `temporal_window_proof` before it proves anything.
/// Returns None when the pool is empty, a round is
/// solver-Unknown, or the round cap is hit -- synthesis
/// failure is a note, never a verdict.
fn synthesize_temporal_invariant(
    ts: &TransitionSystem,
    value_expr: Option<&Expr>,
    assumptions: &[Expr],
    cfg: &SolverConfig,
) -> Result<Option<(Expr, Vec<String>)>, String> {
    let mut constants = BTreeSet::from([0i128, 1]);
    for (_, e) in ts.init.iter().chain(ts.next_state.iter()) {
        collect_constants(e, &mut constants);
    }
    for e in ts.constraints.iter().chain(assumptions.iter()) {
        collect_constants(e, &mut constants);
    }
    if let Some(e) = value_expr {
        collect_constants(e, &mut constants);
    }
    if let Some(e) = &ts.auto_invariant {
        collect_constants(e, &mut constants);
    }
    let constants: Vec<i128> = constants
        .iter()
        .flat_map(|c| [*c - 1, *c, *c + 1])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|c| *c >= -1 && *c <= 1_000_000)
        .collect();
    let mut pool: Vec<Expr> = Vec::new();
    let mut comparisons: Vec<Expr> = Vec::new();
    for v in &ts.state {
        match v.sort {
            Sort::Bool => {
                pool.push(Expr::bool_var(&v.name));
                pool.push(Expr::bool_var(&v.name).not());
            }
            Sort::Int => {
                for c in &constants {
                    comparisons.push(Expr::ule(Expr::int_var(&v.name), Expr::int(*c)));
                    comparisons.push(Expr::uge(Expr::int_var(&v.name), Expr::int(*c)));
                }
            }
            Sort::Bv(w) => {
                for c in &constants {
                    if *c < 0 || (*c as u128) >= (1u128 << w.min(127)) {
                        continue;
                    }
                    comparisons.push(Expr::ule(Expr::bv_var(&v.name, w), Expr::bv(*c as u128, w)));
                    comparisons.push(Expr::uge(Expr::bv_var(&v.name, w), Expr::bv(*c as u128, w)));
                }
            }
            Sort::Data(_) => {}
        }
    }
    for c in &comparisons {
        pool.push(c.clone());
    }
    for v in &ts.state {
        if v.sort == Sort::Bool {
            for c in &comparisons {
                pool.push(Expr::implies(Expr::bool_var(&v.name), c.clone()));
                pool.push(Expr::implies(Expr::bool_var(&v.name).not(), c.clone()));
            }
        }
    }
    // Deduplicate by spelling, cap the pool (named in
    // the returned notes when truncated).
    let mut seen = BTreeSet::new();
    pool.retain(|e| seen.insert(format!("{e}")));
    let mut notes = Vec::new();
    if pool.len() > 512 {
        notes.push(format!(
            "houdini pool truncated {} -> 512 candidates",
            pool.len()
        ));
        pool.truncate(512);
    }
    if pool.is_empty() {
        return Ok(None);
    }
    let mut alive: Vec<bool> = vec![true; pool.len()];
    // Init round: drop candidates false at init. One
    // query per candidate would be exact; instead query
    // the disjunction of negations under init and drop
    // every candidate the model falsifies, repeating.
    for round in 0..64 {
        let conj: Vec<Expr> = pool
            .iter()
            .zip(alive.iter())
            .filter(|(_, a)| **a)
            .map(|(e, _)| e.clone())
            .collect();
        if conj.is_empty() {
            return Ok(None);
        }
        let mut q = Query::new();
        if round == 0 {
            assert_init(ts, &mut q);
            q.assert(Expr::or(
                conj.iter().map(|e| ts.state_at(e, 0).not()).collect(),
            ));
        } else {
            ts.unroll_tick(&mut q, 0);
            for e in &conj {
                q.assert(ts.state_at(e, 0));
            }
            for a in assumptions {
                q.assert(ts.at_cycle(a, 0));
            }
            q.assert(Expr::or(
                conj.iter().map(|e| ts.state_at(e, 1).not()).collect(),
            ));
        }
        let results = cfg.check(&q)?;
        match counted(cfg, &results) {
            Counted::Unsat => {
                if round == 0 {
                    // All candidates hold at init; move to
                    // step rounds with a sentinel round by
                    // re-entering: emulate by continuing
                    // with round>=1 semantics next pass.
                    // (Handled by the loop: next round is a
                    // step round.)
                    continue;
                }
                let kept: Vec<Expr> = conj;
                notes.push(format!(
                    "houdini kept {}/{} candidates",
                    kept.len(),
                    pool.len()
                ));
                return Ok(Some((Expr::and(kept), notes)));
            }
            Counted::Sat => {
                let model = results.iter().filter_map(|r| r.model()).next();
                let Some(model) = model else {
                    return Ok(None);
                };
                let cycle = if round == 0 { 0 } else { 1 };
                let mut dropped = 0;
                for (i, e) in pool.iter().enumerate() {
                    if !alive[i] {
                        continue;
                    }
                    // Evaluate the candidate at the model
                    // state: rename vars to name@cycle and
                    // evaluate over the model map.
                    let renamed = ts.state_at(e, cycle);
                    let mut fv = BTreeMap::new();
                    renamed.free_vars(&mut fv);
                    let env: BTreeMap<String, u128> = fv
                        .keys()
                        .map(|n| (n.clone(), model.get(n).copied().unwrap_or(0)))
                        .collect();
                    if renamed.eval(&env) == 0 {
                        alive[i] = false;
                        dropped += 1;
                    }
                }
                if dropped == 0 {
                    return Ok(None);
                }
            }
            Counted::Unknown => return Ok(None),
        }
    }
    Ok(None)
}

/// Closure discharge with explicit options.
pub fn check_coverage_closure_with(
    ts: &TransitionSystem,
    group: &Covergroup,
    options: &ClosureOptions,
) -> Result<ClosureReport, String> {
    if options.depth == 0 || options.depth > 128 {
        return Err(format!(
            "closure: depth {} outside 1..=128 (refused by name)",
            options.depth
        ));
    }
    options.solver.check_shape()?;
    let vars = validate_ts(ts)?;
    let state_vars: BTreeMap<String, Sort> =
        ts.state.iter().map(|v| (v.name.clone(), v.sort)).collect();
    for (i, a) in options.assumptions.iter().enumerate() {
        validate_bool(a, &vars, &format!("assumption[{i}]"))?;
    }
    if let Some(inv) = &options.invariant {
        validate_bool(inv, &state_vars, "invariant")?;
    }
    group.validate(ts).map_err(|e| format!("closure: {e}"))?;
    let (targets, excluded_ignore) = enumerate_targets(ts, group)?;
    let report = group.report();

    // Assumption consistency: vacuous assumptions must
    // never close coverage. Skipped only when every leg
    // is already hit (no discharge happens at all).
    let needs_discharge = targets.iter().any(|t| t.count == 0 && t.expr.is_ok());
    if needs_discharge {
        let mut q = Query::new();
        ts.unroll(&mut q, options.depth);
        for t in 0..options.depth {
            for a in &options.assumptions {
                q.assert(ts.at_cycle(a, t));
            }
        }
        let results = options.solver.check(&q)?;
        match counted(&options.solver, &results) {
            Counted::Sat => {}
            Counted::Unsat => {
                return Err(format!(
                    "closure: assumptions have no legal trace of depth {} modulo legality constraints (refused by name; vacuous assumptions never close coverage)",
                    options.depth
                ))
            }
            Counted::Unknown => {
                return Err(
                    "closure: assumption consistency is Unknown under the agreement policy (refused by name; closure modulo possibly-vacuous assumptions is not claimed)"
                        .into(),
                )
            }
        }
    }

    let mut legs = Vec::new();
    for target in targets {
        let mut leg = ClosureLeg {
            id: target.id,
            path: target.path,
            label: target.label,
            kind: target.kind,
            count: target.count,
            expr: None,
            status: ClosureStatus::Unknown,
            bounded_results: Vec::new(),
            witness: None,
            proof: None,
            notes: Vec::new(),
        };
        if target.count > 0 && !target.kind.is_illegal() {
            leg.status = ClosureStatus::Hit;
            leg.expr = if target.temporal.is_some() {
                None
            } else {
                target.expr.ok()
            };
            if let Some(t) = &target.temporal {
                leg.notes.push(format!("sequence: {}", t.description));
            }
            legs.push(leg);
            continue;
        }
        if let Some(temporal) = &target.temporal {
            leg.notes
                .push(format!("sequence: {}", temporal.description));
            let value_expr = if temporal.cross_value {
                match &target.expr {
                    Ok(e) => {
                        if let Err(e) = validate_bool(e, &vars, &format!("target `{}`", leg.label))
                        {
                            leg.status = ClosureStatus::Refused(e);
                            legs.push(leg);
                            continue;
                        }
                        leg.expr = Some(e.clone());
                        Some(e.clone())
                    }
                    Err(e) => {
                        leg.status = ClosureStatus::Refused(e.clone());
                        legs.push(leg);
                        continue;
                    }
                }
            } else {
                None
            };
            let window = match temporal.prop.window() {
                Some(w) => w as usize,
                None => {
                    leg.status = ClosureStatus::Refused(
                        "temporal sequence is liveness/unbounded (refused by name)".into(),
                    );
                    legs.push(leg);
                    continue;
                }
            };
            let first = crate::vacuity::history_need(&temporal.prop);
            if window >= options.depth || first >= options.depth - window {
                leg.status = ClosureStatus::Refused(format!(
                    "temporal sequence window {window} (history need {first}) does not fit unroll depth {} (refused by name; increase depth)",
                    options.depth
                ));
                legs.push(leg);
                continue;
            }
            let hits: Result<Vec<Expr>, String> = (first..options.depth - window)
                .map(|t| {
                    let hit = temporal.prop.compile_hit_at(ts, t, options.depth)?;
                    Ok(match &value_expr {
                        Some(e) => Expr::and(vec![hit, ts.at_cycle(e, t)]),
                        None => hit,
                    })
                })
                .collect();
            let hits = match hits {
                Ok(h) => h,
                Err(e) => {
                    leg.status = ClosureStatus::Refused(e);
                    legs.push(leg);
                    continue;
                }
            };
            let mut q = Query::new();
            ts.unroll(&mut q, options.depth);
            for t in 0..options.depth {
                for a in &options.assumptions {
                    q.assert(ts.at_cycle(a, t));
                }
            }
            q.assert(Expr::or(hits));
            let results = options.solver.check(&q)?;
            let bounded = counted(&options.solver, &results);
            leg.bounded_results = results;
            leg.status = match bounded {
                Counted::Sat => ClosureStatus::Reachable,
                Counted::Unsat => ClosureStatus::UnreachableWithinBound,
                Counted::Unknown => ClosureStatus::Unknown,
            };
            if bounded == Counted::Sat {
                leg.witness = leg
                    .bounded_results
                    .iter()
                    .filter_map(|r| r.model())
                    .find_map(|m| {
                        replay_temporal(
                            ts,
                            temporal,
                            value_expr.as_ref(),
                            &options.assumptions,
                            &ts.witness_inputs(m, options.depth),
                        )
                    });
                if leg.witness.is_none() {
                    leg.notes.push(
                        "bounded SAT witness did not replay concretely (don't-care model); reachable verdict stands, no verified witness claimed"
                            .into(),
                    );
                }
            } else {
                // Unbounded temporal unreachability:
                // invariant + window over candidate
                // invariants, then a Houdini-synthesized
                // candidate. Each candidate is discharged,
                // never assumed; failure is a note and the
                // bounded verdict stands.
                let mut candidates: Vec<(String, Expr)> =
                    vec![("temporal-one-tick".into(), Expr::Bool(true))];
                if let Some(inv) = &options.invariant {
                    candidates.push(("temporal-invariant".into(), inv.clone()));
                }
                if options.use_auto_invariant {
                    if let Some(auto) = &ts.auto_invariant {
                        match validate_bool(auto, &state_vars, "auto-invariant") {
                            Ok(()) => {
                                candidates.push(("temporal-auto-invariant".into(), auto.clone()))
                            }
                            Err(e) => leg.notes.push(format!("{e}; candidate skipped")),
                        }
                    }
                }
                let mut seen_candidates = BTreeSet::new();
                for (route, invariant) in candidates {
                    if !seen_candidates.insert(format!("{invariant}")) {
                        continue;
                    }
                    match temporal_window_proof(
                        ts,
                        temporal,
                        value_expr.as_ref(),
                        &invariant,
                        &options.assumptions,
                        &options.solver,
                        window,
                        first,
                    ) {
                        Ok(obligations) => {
                            if obligations_proven(&options.solver, &obligations) {
                                leg.status = ClosureStatus::ProvenUnreachable;
                                leg.proof = Some(ClosureProof {
                                    route,
                                    invariant: Some(invariant),
                                    obligations,
                                    notes: Vec::new(),
                                });
                                break;
                            }
                            leg.notes.push(format!(
                                "{route} candidate did not discharge ({}); never assumed",
                                obligations
                                    .iter()
                                    .map(|o| format!(
                                        "{}={}",
                                        o.name,
                                        match counted(&options.solver, &o.results) {
                                            Counted::Sat => "sat",
                                            Counted::Unsat => "unsat",
                                            Counted::Unknown => "unknown",
                                        }
                                    ))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ));
                        }
                        Err(e) => leg.notes.push(format!("{route} refused: {e}")),
                    }
                }
                if leg.status != ClosureStatus::ProvenUnreachable
                    && options.synthesize_temporal_invariant
                {
                    match synthesize_temporal_invariant(
                        ts,
                        value_expr.as_ref(),
                        &options.assumptions,
                        &options.solver,
                    ) {
                        Ok(Some((invariant, synth_notes))) => {
                            match temporal_window_proof(
                                ts,
                                temporal,
                                value_expr.as_ref(),
                                &invariant,
                                &options.assumptions,
                                &options.solver,
                                window,
                                first,
                            ) {
                                Ok(obligations) => {
                                    if obligations_proven(&options.solver, &obligations) {
                                        leg.status = ClosureStatus::ProvenUnreachable;
                                        leg.proof = Some(ClosureProof {
                                            route: "temporal-synthesized-invariant".into(),
                                            invariant: Some(invariant),
                                            obligations,
                                            notes: synth_notes,
                                        });
                                    } else {
                                        leg.notes.push(format!(
                                            "temporal-synthesized-invariant candidate did not discharge ({}); {}",
                                            obligations
                                                .iter()
                                                .map(|o| format!(
                                                    "{}={}",
                                                    o.name,
                                                    match counted(&options.solver, &o.results) {
                                                        Counted::Sat => "sat",
                                                        Counted::Unsat => "unsat",
                                                        Counted::Unknown => "unknown",
                                                    }
                                                ))
                                                .collect::<Vec<_>>()
                                                .join(", "),
                                            synth_notes.join("; ")
                                        ));
                                    }
                                }
                                Err(e) => leg
                                    .notes
                                    .push(format!("temporal-synthesized-invariant refused: {e}")),
                            }
                        }
                        Ok(None) => leg.notes.push(
                            "houdini invariant synthesis found no inductive candidate (pool/round/unknown boundary); bounded verdict is not closure"
                                .into(),
                        ),
                        Err(e) => {
                            leg.notes.push(format!("houdini invariant synthesis refused: {e}"))
                        }
                    }
                }
                if leg.status != ClosureStatus::ProvenUnreachable && bounded == Counted::Unsat {
                    leg.notes.push(
                        "bounded UNSAT with no discharging invariant candidate; bounded verdict is not closure"
                            .into(),
                    );
                }
            }
            legs.push(leg);
            continue;
        }
        let expr = match target.expr {
            Ok(e) => e,
            Err(e) => {
                leg.status = ClosureStatus::Refused(e);
                legs.push(leg);
                continue;
            }
        };
        if let Err(e) = validate_bool(&expr, &vars, &format!("target `{}`", leg.label)) {
            leg.status = ClosureStatus::Refused(e);
            legs.push(leg);
            continue;
        }
        leg.expr = Some(expr.clone());

        // Bounded reachability.
        let mut q = Query::new();
        ts.unroll(&mut q, options.depth);
        for t in 0..options.depth {
            for a in &options.assumptions {
                q.assert(ts.at_cycle(a, t));
            }
        }
        q.assert(Expr::or(
            (0..options.depth).map(|t| ts.at_cycle(&expr, t)).collect(),
        ));
        let results = options.solver.check(&q)?;
        let bounded = counted(&options.solver, &results);
        leg.bounded_results = results;
        if bounded == Counted::Sat {
            leg.status = ClosureStatus::Reachable;
            leg.witness = leg
                .bounded_results
                .iter()
                .filter_map(|r| r.model())
                .find_map(|m| {
                    replay(
                        ts,
                        group,
                        &expr,
                        &options.assumptions,
                        &ts.witness_inputs(m, options.depth),
                    )
                });
            if leg.witness.is_none() {
                leg.notes.push(
                    "bounded SAT witness did not replay concretely (don't-care model); reachable verdict stands, no verified witness claimed"
                        .into(),
                );
            }
            legs.push(leg);
            continue;
        }

        // Unbounded unreachability: invariant candidates
        // first, then IC3 for state-only targets.
        let state_only = {
            let mut free = BTreeMap::new();
            expr.free_vars(&mut free);
            free.keys().all(|n| state_vars.contains_key(n))
        };
        let mut candidates: Vec<(String, Expr)> = vec![("one-tick".into(), Expr::Bool(true))];
        if let Some(inv) = &options.invariant {
            candidates.push(("invariant".into(), inv.clone()));
        }
        if options.use_auto_invariant {
            if let Some(auto) = &ts.auto_invariant {
                match validate_bool(auto, &state_vars, "auto-invariant") {
                    Ok(()) => candidates.push(("auto-invariant".into(), auto.clone())),
                    Err(e) => leg.notes.push(format!("{e}; candidate skipped")),
                }
            }
        }
        if state_only {
            candidates.push(("direct-induction".into(), expr.clone().not()));
        }
        let mut seen_candidates = BTreeSet::new();
        for (route, invariant) in candidates {
            if !seen_candidates.insert(format!("{invariant}")) {
                continue;
            }
            let obligations =
                invariant_proof(ts, &expr, &invariant, &options.assumptions, &options.solver)?;
            if obligations_proven(&options.solver, &obligations) {
                leg.status = ClosureStatus::ProvenUnreachable;
                leg.proof = Some(ClosureProof {
                    route,
                    invariant: Some(invariant),
                    obligations,
                    notes: Vec::new(),
                });
                break;
            }
            leg.notes.push(format!(
                "{route} candidate did not discharge ({}); never assumed",
                obligations
                    .iter()
                    .map(|o| format!(
                        "{}={}",
                        o.name,
                        match counted(&options.solver, &o.results) {
                            Counted::Sat => "sat",
                            Counted::Unsat => "unsat",
                            Counted::Unknown => "unknown",
                        }
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if leg.status == ClosureStatus::ProvenUnreachable {
            legs.push(leg);
            continue;
        }
        if options.use_ic3 && state_only {
            let mut ic3_ts = ts.clone();
            ic3_ts
                .constraints
                .extend(options.assumptions.iter().cloned());
            let mut ic3_options = options.ic3.clone();
            ic3_options.solver = options.solver.clone();
            ic3_options.use_auto_invariant = options.use_auto_invariant;
            if let Some(inv) = &options.invariant {
                if !ic3_options.predicates.iter().any(|p| p == inv) {
                    ic3_options.predicates.push(inv.clone());
                }
            }
            match prove_safety_ic3_with(&ic3_ts, &expr, &ic3_options) {
                Ok(ic3_report) => match &ic3_report.verdict {
                    Ic3Verdict::Proven => {
                        leg.status = ClosureStatus::ProvenUnreachable;
                        leg.proof = Some(ClosureProof {
                            route: "ic3".into(),
                            invariant: ic3_report.invariant.clone(),
                            obligations: ic3_report
                                .final_obligations
                                .iter()
                                .map(|o| ClosureObligation {
                                    name: o.name.to_string(),
                                    results: o.results.clone(),
                                })
                                .collect(),
                            notes: vec![ic3_report.summary()],
                        });
                    }
                    Ic3Verdict::Counterexample(cex) => {
                        // The target holds at the last
                        // state; it is sampled only if a
                        // tick starts there. Earlier states
                        // already have their tick.
                        let mut witness =
                            replay(ts, group, &expr, &options.assumptions, &cex.inputs);
                        if witness.is_none() {
                            // Extend one tick from the last
                            // state, if a legal
                            // assumption-satisfying tick
                            // exists there.
                            let last = cex.states.last().expect("cex states");
                            let mut q = Query::new();
                            ts.unroll_tick(&mut q, 0);
                            for v in &ts.state {
                                let value = last.get(&v.name).copied().unwrap_or(0);
                                let lit = match v.sort {
                                    Sort::Bool => Expr::Bool(value != 0),
                                    Sort::Bv(w) => Expr::bv(value, w),
                                    Sort::Int => Expr::int(value as i128),
                                    Sort::Data(_) => Expr::Bool(false),
                                };
                                q.assert(Expr::eq(Expr::var(format!("{}@0", v.name), v.sort), lit));
                            }
                            for a in &options.assumptions {
                                q.assert(ts.at_cycle(a, 0));
                            }
                            q.assert(ts.at_cycle(&expr, 0));
                            let ext_results = options.solver.check(&q)?;
                            match counted(&options.solver, &ext_results) {
                                Counted::Sat => {
                                    witness = ext_results
                                        .iter()
                                        .filter_map(|r| r.model())
                                        .find_map(|m| {
                                            let mut inputs = cex.inputs.clone();
                                            inputs.extend(ts.witness_inputs(m, 1));
                                            replay(
                                                ts,
                                                group,
                                                &expr,
                                                &options.assumptions,
                                                &inputs,
                                            )
                                        });
                                    if witness.is_none() {
                                        leg.notes.push(
                                            "IC3 counterexample extension SAT but did not replay concretely; no verified witness claimed"
                                                .into(),
                                        );
                                    }
                                }
                                Counted::Unsat => leg.notes.push(
                                    "IC3 reached the target state, but no legal assumption-satisfying tick starts there (dead-end state); sampled unreachability is not proven by this route"
                                        .into(),
                                ),
                                Counted::Unknown => leg.notes.push(
                                    "IC3 reached the target state; one-tick extension from it is Unknown"
                                        .into(),
                                ),
                            }
                        }
                        if witness.is_some() {
                            leg.status = ClosureStatus::Reachable;
                            leg.witness = witness;
                        }
                    }
                    Ic3Verdict::Unknown(why) => {
                        leg.notes.push(format!("ic3 unknown: {why}"));
                    }
                },
                Err(e) => leg.notes.push(format!("ic3 refused: {e}")),
            }
        }
        if leg.status == ClosureStatus::Unknown {
            leg.status = match bounded {
                Counted::Unsat => ClosureStatus::UnreachableWithinBound,
                _ => ClosureStatus::Unknown,
            };
        }
        legs.push(leg);
    }

    let mut assumptions = ts.assumptions.clone();
    for (i, a) in options.assumptions.iter().enumerate() {
        assumptions.push(format!("closure assumption[{i}]: {a}"));
    }
    Ok(ClosureReport {
        group: group.name.clone(),
        instance: group.instance().map(|i| i.to_string()),
        depth: options.depth,
        assumptions,
        legs,
        excluded_ignore,
        samples: report.samples,
        illegal_hits: report.illegal_hits,
        enabled: report.enabled,
        solver_description: options.solver.describe(),
    })
}

/// Closure discharge at `depth`, solver configuration
/// from the environment, default options otherwise.
pub fn check_coverage_closure(
    ts: &TransitionSystem,
    group: &Covergroup,
    depth: usize,
) -> Result<ClosureReport, String> {
    let mut options = ClosureOptions {
        depth,
        ..ClosureOptions::default()
    };
    options.solver = SolverConfig::from_env()?;
    check_coverage_closure_with(ts, group, &options)
}
