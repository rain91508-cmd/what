//! CEGAR slicing automation (2026-12-28).
//!
//! Cone-of-influence slicing and the Execute /
//! Multiplier / LRU decompositions were hand-built per
//! design: a human picked the state subset a property
//! actually depends on, sliced the step to that cone,
//! and widened the subset by hand when a sliced
//! counterexample turned out spurious. This module
//! automates that loop (counterexample-guided
//! abstraction refinement over state-variable tracking):
//!
//! - The abstraction tracks a subset of boundary state.
//!   Tracked variables keep their exact init and
//!   next-state expressions, cone-sliced through the
//!   step assignments; untracked state variables the
//!   slice reads become free inputs (havoc each tick),
//!   and legality constraints enter the abstraction
//!   only when refinement adds them. Every concrete
//!   trace projects to an abstract trace, so the
//!   abstraction over-approximates: abstract safety
//!   implies concrete safety, and an abstract
//!   counterexample is either real or spurious.
//! - The abstract system is discharged by IC3/PDR
//!   (`crate::ic3`). A proven abstract invariant is
//!   then re-verified on the *concrete* system
//!   (init / safety / step, pair-required by default)
//!   before `Proven` is reported -- the abstraction
//!   search is never its own proof.
//! - An abstract counterexample is replayed
//!   concretely with its original inputs. If bad is
//!   reached on a legal prefix, it is a real
//!   counterexample. Otherwise it is spurious and
//!   refinement is guided by the first divergence:
//!   untracked variables whose havoc value disagrees
//!   with the concrete value at the divergence tick
//!   become tracked, and legality constraints the
//!   concrete replay violates (or whose untracked
//!   cone explains the divergence) enter the
//!   abstraction. Every refinement adds at least one
//!   tracked variable or one constraint, so the loop
//!   terminates at the latest when the whole cone is
//!   tracked; caps report `Unknown` with the reason
//!   named, never a verdict.
//!
//! The initial tracked set is the variables `bad`
//! reads, plus any user `initial_tracked`, plus the
//! variables read by seed material / predicates /
//! a used auto-invariant (force-tracked, noted in
//! the report -- seed material is never silently
//! dropped to fit the slice). State outside the
//! cone of influence is never tracked: that is the
//! slicing win, and the report names the cone so a
//! caller can see exactly what was excluded.
//!
//! Boundaries, named rather than silent: `bad` must
//! be Bool over boundary state (same frame meaning
//! as IC3); datatype state, spec applications, and
//! quantifiers refuse by name; step-assignment
//! targets must not shadow state/input names (the
//! slice expansion would be ambiguous); every state
//! variable needs an init entry and a next-state
//! entry (concrete replay has no meaning otherwise).
//! Int/BV equality cubes in the abstract IC3 may
//! still not converge -- that reports `Unknown`
//! from the abstract search, not a verdict.

use crate::ic3::{prove_safety_ic3_with, Ic3Counterexample, Ic3Obligation, Ic3Options, Ic3Verdict};
use crate::smt::{Expr, Query, Sort};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::{TransitionSystem, Var};
use std::collections::{BTreeMap, BTreeSet};

/// CEGAR options. Defaults: track only the variables
/// `bad` reads (plus force-tracked seed material),
/// at most 16 refinements, IC3 defaults underneath.
#[derive(Clone, Debug)]
pub struct CegarOptions {
    /// Extra state variables to track from the start
    /// (the variables `bad` reads are always tracked).
    pub initial_tracked: Vec<String>,
    /// Refinement cap. Each refinement adds at least
    /// one tracked variable or one legality
    /// constraint; hitting the cap on a spurious
    /// counterexample reports `Unknown`, named.
    pub max_refinements: usize,
    /// Abstract-search options: predicates, seed
    /// material, IC3 caps, solver policy. Seed /
    /// predicate / used-auto-invariant variables are
    /// force-tracked so the material fits the slice.
    pub ic3: Ic3Options,
}

impl Default for CegarOptions {
    fn default() -> Self {
        CegarOptions {
            initial_tracked: Vec::new(),
            max_refinements: 16,
            ic3: Ic3Options::default(),
        }
    }
}

/// One abstraction-refinement iteration, recorded so
/// a caller can audit exactly how the slice grew.
#[derive(Clone, Debug)]
pub struct CegarIteration {
    /// Tracked state variables in this iteration
    /// (state-declaration order).
    pub tracked: Vec<String>,
    /// Legality-constraint indices included in the
    /// abstraction in this iteration.
    pub included_constraints: Vec<usize>,
    /// Step assignments surviving the cone slice.
    pub sliced_assignments: usize,
    /// Abstract inputs: original inputs the slice
    /// reads plus havoc'd untracked state variables.
    pub abstract_inputs: usize,
    /// Solver queries the abstract IC3 search spent.
    pub ic3_queries: usize,
    /// Abstract outcome: `proven`, `counterexample`,
    /// or `unknown: <reason>`.
    pub outcome: String,
    /// Variables refinement added after this
    /// iteration (empty on the final iteration).
    pub added_tracked: Vec<String>,
    /// Constraint indices refinement added after
    /// this iteration.
    pub added_constraints: Vec<usize>,
    /// Why refinement added what it added (first
    /// divergence / violated constraint), or why
    /// the loop stopped.
    pub note: String,
}

#[derive(Clone, Debug)]
pub enum CegarVerdict {
    /// Abstract invariant discharged init / safety /
    /// step on the concrete system under the
    /// agreement policy.
    Proven,
    /// Concretely replayed counterexample: legal
    /// ticks from init reaching `bad`.
    Counterexample(Ic3Counterexample),
    /// Cap, solver Unknown, abstract-search Unknown,
    /// or final-verification failure, reason named.
    /// Never a proof, never a counterexample.
    Unknown(String),
}

/// CEGAR result: verdict plus the cone, the final
/// tracked set, the invariant, and the full
/// refinement history.
#[derive(Clone, Debug)]
pub struct CegarReport {
    pub verdict: CegarVerdict,
    /// Discovered invariant over tracked state when
    /// the abstract search proved. Present but
    /// unproven when the verdict is `Unknown` from
    /// final verification.
    pub invariant: Option<Expr>,
    /// Cone of influence of `bad`: state variables
    /// that can influence it through next-state
    /// dependencies or through legality constraints
    /// guarding cone inputs. State outside the cone
    /// is never tracked.
    pub cone: Vec<String>,
    /// Final tracked set (state-declaration order).
    pub tracked: Vec<String>,
    pub iterations: Vec<CegarIteration>,
    pub refinements: usize,
    /// Named environment assumptions of the concrete
    /// system: the verdict is modulo exactly these.
    pub assumptions: Vec<String>,
    /// Force-tracking / auto-invariant notes.
    pub notes: Vec<String>,
    /// Concrete final-verification obligations
    /// (init / safety / step) when the abstract
    /// search proved.
    pub final_obligations: Vec<Ic3Obligation>,
    pub solver_description: String,
}

impl CegarReport {
    pub fn proven(&self) -> bool {
        matches!(self.verdict, CegarVerdict::Proven)
    }
    pub fn summary(&self) -> String {
        let head = match &self.verdict {
            CegarVerdict::Proven => format!(
                "CEGAR proven: tracked {}/{} cone variable(s) after {} refinement(s)",
                self.tracked.len(),
                self.cone.len(),
                self.refinements
            ),
            CegarVerdict::Counterexample(cex) => format!(
                "CEGAR {} after {} refinement(s)",
                cex.summary(),
                self.refinements
            ),
            CegarVerdict::Unknown(why) => format!("CEGAR unknown: {why}"),
        };
        format!("{head}; {}", self.solver_description)
    }
}

fn unsupported(e: &Expr) -> Option<&'static str> {
    match e {
        Expr::App(..) => Some("spec application"),
        Expr::DataApp(..) => Some("datatype application"),
        Expr::Forall(..) | Expr::Exists(..) => Some("quantifier"),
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

/// Validate the concrete system shape CEGAR relies
/// on, refusing by name. Mirrors the IC3 validation
/// (the abstract search re-validates its slice) plus
/// init coverage and step-target shadowing, which
/// concrete replay and slice expansion need.
fn validate_ts(ts: &TransitionSystem) -> Result<(), String> {
    if ts.state.is_empty() {
        return Err(
            "CEGAR: transition system has no boundary state (refused by name; use BMC/prove_safety)"
                .into(),
        );
    }
    let mut state_names = BTreeSet::new();
    for v in &ts.state {
        if !state_names.insert(v.name.clone()) {
            return Err(format!(
                "CEGAR: duplicate state variable `{}` (refused by name)",
                v.name
            ));
        }
        match v.sort {
            Sort::Bool | Sort::Int => {}
            Sort::Bv(w) if w > 0 => {}
            Sort::Bv(_) => {
                return Err(format!(
                    "CEGAR: state `{}` has zero-width bitvector sort (refused by name)",
                    v.name
                ));
            }
            Sort::Data(name) => {
                return Err(format!(
                    "CEGAR: state `{}` has datatype sort {name} (refused by name; cubes are scalar equalities)",
                    v.name
                ));
            }
        }
    }
    let input_names: BTreeSet<String> = ts.inputs.iter().map(|v| v.name.clone()).collect();
    if input_names.len() != ts.inputs.len() {
        return Err("CEGAR: duplicate input variable (refused by name)".into());
    }
    for name in &input_names {
        if state_names.contains(name) {
            return Err(format!(
                "CEGAR: input `{name}` shadows a state variable (refused by name; havoc inputs reuse untracked state names)"
            ));
        }
    }
    let mut next_names = BTreeSet::new();
    for (name, expr) in &ts.next_state {
        if !state_names.contains(name) || !next_names.insert(name.clone()) {
            return Err(format!(
                "CEGAR: next_state entry `{name}` is not a unique state variable (refused by name)"
            ));
        }
        if let Some(kind) = unsupported(expr) {
            return Err(format!(
                "CEGAR: next_state `{name}` contains a {kind} (refused by name)"
            ));
        }
    }
    if next_names.len() != ts.state.len() {
        return Err(
            "CEGAR: next_state does not cover every state variable (refused by name; an unconstrained next value has no concrete replay)"
                .into(),
        );
    }
    let mut init_names = BTreeSet::new();
    for (name, expr) in &ts.init {
        if !state_names.contains(name) || !init_names.insert(name.clone()) {
            return Err(format!(
                "CEGAR: init entry `{name}` is not a unique state variable (refused by name)"
            ));
        }
        let mut free = BTreeMap::new();
        expr.free_vars(&mut free);
        if !free.is_empty() || unsupported(expr).is_some() {
            return Err(format!(
                "CEGAR: init value for `{name}` is not a closed constant expression (refused by name)"
            ));
        }
    }
    if init_names.len() != ts.state.len() {
        let missing: Vec<&String> = state_names.difference(&init_names).collect();
        return Err(format!(
            "CEGAR: init does not cover state {missing:?} (refused by name; concrete replay needs a definite initial state)"
        ));
    }
    let mut targets = BTreeSet::new();
    for assign in &ts.step {
        if state_names.contains(&assign.target) || input_names.contains(&assign.target) {
            return Err(format!(
                "CEGAR: step assignment target `{}` shadows a state/input name (refused by name; slice expansion would be ambiguous)",
                assign.target
            ));
        }
        if !targets.insert(assign.target.clone()) {
            return Err(format!(
                "CEGAR: duplicate step assignment target `{}` (refused by name)",
                assign.target
            ));
        }
        if let Some(kind) = unsupported(&assign.expr) {
            return Err(format!(
                "CEGAR: step assignment `{}` contains a {kind} (refused by name)",
                assign.target
            ));
        }
    }
    for constraint in &ts.constraints {
        if let Some(kind) = unsupported(constraint) {
            return Err(format!(
                "CEGAR: legality constraint contains a {kind} (refused by name)"
            ));
        }
    }
    Ok(())
}

fn validate_state_bool(ts: &TransitionSystem, e: &Expr, what: &str) -> Result<(), String> {
    if e.sort() != Sort::Bool {
        return Err(format!(
            "CEGAR: {what} is not Bool-sorted (refused by name; safety/seed/predicate formulas are Bool over boundary state)"
        ));
    }
    if let Some(kind) = unsupported(e) {
        return Err(format!(
            "CEGAR: {what} contains a {kind} (refused by name; no definition rides on CEGAR queries)"
        ));
    }
    let mut free = BTreeMap::new();
    e.free_vars(&mut free);
    for (name, sort) in &free {
        match ts.state_sort(name) {
            None => {
                return Err(format!(
                    "CEGAR: {what} reads `{name}`, which is not boundary state (refused by name; input/internal-dependent obligations have no frame meaning -- encode a state flag or use BMC/prove_safety)"
                ));
            }
            Some(state_sort) if state_sort != *sort => {
                return Err(format!(
                    "CEGAR: {what} reads state `{name}` at sort {sort:?}, state sort is {state_sort:?} (refused by name)"
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Free variables of `e` after expanding step-assignment
/// targets transitively: the state/input variables a
/// one-tick expression actually reads.
fn expanded_free_vars(ts: &TransitionSystem, e: &Expr) -> BTreeMap<String, Sort> {
    let defs: BTreeMap<&str, &Expr> = ts
        .step
        .iter()
        .map(|a| (a.target.as_str(), &a.expr))
        .collect();
    let mut out: BTreeMap<String, Sort> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<Expr> = vec![e.clone()];
    while let Some(expr) = stack.pop() {
        let mut free = BTreeMap::new();
        expr.free_vars(&mut free);
        for (name, sort) in free {
            if let Some(def) = defs.get(name.as_str()) {
                if seen.insert(name) {
                    stack.push((*def).clone());
                }
            } else {
                out.insert(name, sort);
            }
        }
    }
    out
}

/// State variables the next value of `name` depends on
/// (through the step slice), in state order.
fn next_deps(ts: &TransitionSystem, name: &str) -> BTreeSet<String> {
    let (_, expr) = ts
        .next_state
        .iter()
        .find(|(n, _)| n == name)
        .expect("next_state covers every state variable (validated)");
    expanded_free_vars(ts, expr)
        .into_keys()
        .filter(|n| ts.state_sort(n).is_some())
        .collect()
}

/// Cone of influence of `bad`: the state variables
/// that can influence it, by next-state dependency
/// closure plus legality constraints guarding inputs
/// (or state) the cone transitions read. Returned in
/// state-declaration order. State outside the cone
/// cannot affect `bad` and is never tracked by
/// [`prove_safety_cegar_with`].
pub fn cone_of_influence(ts: &TransitionSystem, bad: &Expr) -> Result<Vec<String>, String> {
    validate_ts(ts)?;
    validate_state_bool(ts, bad, "bad predicate")?;
    let mut cone: BTreeSet<String> = BTreeSet::new();
    let mut free = BTreeMap::new();
    bad.free_vars(&mut free);
    cone.extend(free.into_keys());
    loop {
        let mut changed = false;
        // Next-state dependencies of cone variables,
        // and the inputs those transitions read.
        let mut cone_inputs: BTreeSet<String> = BTreeSet::new();
        for name in cone.clone() {
            for dep in next_deps(ts, &name) {
                changed |= cone.insert(dep);
            }
            let (_, expr) = ts
                .next_state
                .iter()
                .find(|(n, _)| n == &name)
                .expect("validated");
            for read in expanded_free_vars(ts, expr).into_keys() {
                if ts.state_sort(&read).is_none() {
                    cone_inputs.insert(read);
                }
            }
        }
        // Constraints guarding a cone input or reading
        // cone state restrict cone transitions: their
        // state variables are in the cone too.
        for constraint in &ts.constraints {
            let reads = expanded_free_vars(ts, constraint);
            let guards = reads
                .keys()
                .any(|n| cone_inputs.contains(n) || cone.contains(n));
            if guards {
                for read in reads.into_keys() {
                    if ts.state_sort(&read).is_some() {
                        changed |= cone.insert(read);
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    Ok(ts
        .state
        .iter()
        .map(|v| v.name.clone())
        .filter(|n| cone.contains(n))
        .collect())
}

/// Cone-sliced abstraction of `ts` tracking exactly
/// `tracked` state variables: tracked init/next are
/// exact, the step is backward-sliced to the tracked
/// next expressions plus the included legality
/// constraints, untracked state the slice reads
/// becomes a free (havoc) input under its own name,
/// and unincluded constraints are dropped. Every
/// concrete trace projects to a trace of the slice,
/// so the slice over-approximates the concrete
/// system projected to `tracked`.
pub fn slice_transition_system(
    ts: &TransitionSystem,
    tracked: &[String],
    included_constraints: &[usize],
) -> Result<TransitionSystem, String> {
    validate_ts(ts)?;
    let tracked_set: BTreeSet<String> = tracked.iter().cloned().collect();
    if tracked_set.len() != tracked.len() {
        return Err("CEGAR: duplicate tracked variable (refused by name)".into());
    }
    for name in &tracked_set {
        if ts.state_sort(name).is_none() {
            return Err(format!(
                "CEGAR: tracked variable `{name}` is not boundary state (refused by name)"
            ));
        }
    }
    if tracked_set.is_empty() {
        return Err("CEGAR: tracked set is empty (refused by name)".into());
    }
    let included: BTreeSet<usize> = included_constraints.iter().copied().collect();
    if included.len() != included_constraints.len() {
        return Err("CEGAR: duplicate included constraint index (refused by name)".into());
    }
    for &i in &included {
        if i >= ts.constraints.len() {
            return Err(format!(
                "CEGAR: included constraint index {i} out of range, {} constraint(s) (refused by name)",
                ts.constraints.len()
            ));
        }
    }

    // Backward slice: step assignments transitively
    // read by tracked next expressions or included
    // constraints.
    let defs: BTreeMap<&str, usize> = ts
        .step
        .iter()
        .enumerate()
        .map(|(i, a)| (a.target.as_str(), i))
        .collect();
    let mut roots: Vec<Expr> = Vec::new();
    for (name, expr) in &ts.next_state {
        if tracked_set.contains(name) {
            roots.push(expr.clone());
        }
    }
    for &i in &included {
        roots.push(ts.constraints[i].clone());
    }
    let mut needed: BTreeSet<String> = BTreeSet::new();
    let mut stack: Vec<String> = Vec::new();
    for root in &roots {
        let mut free = BTreeMap::new();
        root.free_vars(&mut free);
        stack.extend(free.into_keys());
    }
    while let Some(name) = stack.pop() {
        if defs.contains_key(name.as_str()) && needed.insert(name.clone()) {
            let mut free = BTreeMap::new();
            ts.step[defs[name.as_str()]].expr.free_vars(&mut free);
            stack.extend(free.into_keys());
        }
    }
    let step: Vec<_> = ts
        .step
        .iter()
        .filter(|a| needed.contains(&a.target))
        .cloned()
        .collect();

    // Abstract inputs: original inputs the slice
    // reads, then untracked state the slice reads
    // (havoc), each in declaration order. A read
    // that is neither state, input, nor a sliced
    // internal is an encoding bug, refused by name.
    let mut reads: BTreeSet<String> = BTreeSet::new();
    for root in &roots {
        reads.extend(expanded_free_vars(ts, root).into_keys());
    }
    for assign in &step {
        let mut free = BTreeMap::new();
        assign.expr.free_vars(&mut free);
        for name in free.into_keys() {
            if !needed.contains(&name) {
                reads.insert(name);
            }
        }
    }
    let mut inputs: Vec<Var> = Vec::new();
    for v in &ts.inputs {
        if reads.contains(&v.name) {
            inputs.push(v.clone());
        }
    }
    for v in &ts.state {
        if !tracked_set.contains(&v.name) && reads.contains(&v.name) {
            inputs.push(v.clone());
        }
    }
    for name in &reads {
        let known = ts.state_sort(name).is_some() || ts.inputs.iter().any(|v| &v.name == name);
        if !known {
            return Err(format!(
                "CEGAR: slice reads `{name}`, which is not state, input, or a step internal (refused by name; encoding bug)"
            ));
        }
    }

    let auto_invariant = ts.auto_invariant.clone().filter(|auto| {
        let mut free = BTreeMap::new();
        auto.free_vars(&mut free);
        free.keys().all(|n| tracked_set.contains(n))
    });
    Ok(TransitionSystem {
        name: format!("{}#slice", ts.name),
        state: ts
            .state
            .iter()
            .filter(|v| tracked_set.contains(&v.name))
            .cloned()
            .collect(),
        inputs,
        init: ts
            .init
            .iter()
            .filter(|(n, _)| tracked_set.contains(n))
            .cloned()
            .collect(),
        step,
        constraints: included
            .iter()
            .map(|&i| ts.constraints[i].clone())
            .collect(),
        next_state: ts
            .next_state
            .iter()
            .filter(|(n, _)| tracked_set.contains(n))
            .cloned()
            .collect(),
        post_commit: Vec::new(),
        outputs: Vec::new(),
        leaves: BTreeMap::new(),
        obligations: Vec::new(),
        auto_invariant,
        schedule: ts.schedule.clone(),
        assumptions: ts.assumptions.clone(),
        shapes: {
            let mut shapes = ts.shapes.clone();
            shapes.push("cegar-slice".into());
            shapes
        },
    })
}

fn normalize(sort: Sort, v: u128) -> u128 {
    match sort {
        Sort::Bool => (v != 0) as u128,
        Sort::Bv(w) if w < 128 => v & ((1u128 << w) - 1),
        _ => v,
    }
}

/// Concrete replay of an abstract counterexample.
/// Returns the real counterexample when `bad` is
/// reached on a legal prefix; otherwise the
/// refinement the first divergence dictates.
enum Replay {
    Real(Ic3Counterexample),
    Refine {
        added_tracked: BTreeSet<String>,
        added_constraints: BTreeSet<usize>,
        note: String,
    },
    Inconsistent(String),
}

fn replay_abstract(
    ts: &TransitionSystem,
    bad: &Expr,
    tracked: &BTreeSet<String>,
    included: &BTreeSet<usize>,
    cex: &Ic3Counterexample,
) -> Replay {
    let init_env = BTreeMap::new();
    let mut state: BTreeMap<String, u128> = ts
        .init
        .iter()
        .map(|(n, e)| {
            (
                n.clone(),
                normalize(ts.state_sort(n).expect("validated"), e.eval(&init_env)),
            )
        })
        .collect();
    let mut states = vec![state.clone()];
    let mut inputs_used: Vec<BTreeMap<String, u128>> = Vec::new();
    // Per-tick record for divergence analysis.
    struct Tick {
        legal: bool,
        violated: Vec<usize>,
        state_before: BTreeMap<String, u128>,
    }
    let mut ticks: Vec<Tick> = Vec::new();
    for abstract_inputs in &cex.inputs {
        let inputs: BTreeMap<String, u128> = ts
            .inputs
            .iter()
            .map(|v| {
                (
                    v.name.clone(),
                    normalize(v.sort, abstract_inputs.get(&v.name).copied().unwrap_or(0)),
                )
            })
            .collect();
        let (env, next, _out, legal, _violated) = ts.eval_tick(&state, &inputs);
        let violated: Vec<usize> = ts
            .constraints
            .iter()
            .enumerate()
            .filter(|(_, c)| c.eval(&env) == 0)
            .map(|(i, _)| i)
            .collect();
        ticks.push(Tick {
            legal,
            violated,
            state_before: state.clone(),
        });
        inputs_used.push(inputs);
        state = next
            .into_iter()
            .map(|(n, v)| {
                (
                    n.clone(),
                    normalize(ts.state_sort(&n).expect("validated"), v),
                )
            })
            .collect();
        states.push(state.clone());
    }

    // Real counterexample: bad on a legal prefix.
    for (k, concrete_state) in states.iter().enumerate() {
        if ticks[..k].iter().all(|t| t.legal) && bad.eval(concrete_state) != 0 {
            return Replay::Real(Ic3Counterexample {
                states: states[..=k].to_vec(),
                inputs: inputs_used[..k].to_vec(),
            });
        }
    }

    // Spurious. First illegal tick: the abstraction
    // dropped (or havoc'd the cone of) a constraint
    // the concrete replay violates.
    if let Some(i) = ticks.iter().position(|t| !t.legal) {
        let mut added_constraints = BTreeSet::new();
        let mut added_tracked = BTreeSet::new();
        for &ci in &ticks[i].violated {
            if !included.contains(&ci) {
                added_constraints.insert(ci);
            }
            for read in expanded_free_vars(ts, &ts.constraints[ci]).into_keys() {
                if ts.state_sort(&read).is_some() && !tracked.contains(&read) {
                    added_tracked.insert(read);
                }
            }
        }
        if !added_constraints.is_empty() || !added_tracked.is_empty() {
            return Replay::Refine {
                note: format!(
                    "spurious: concrete replay tick {i} violates legality constraint(s) {:?}; including them and tracking their state cone",
                    ticks[i].violated
                ),
                added_tracked,
                added_constraints,
            };
        }
    }

    // First tracked divergence: havoc values at the
    // previous tick disagreed with concrete state.
    for k in 0..states.len().min(cex.states.len()) {
        let diverged = tracked.iter().any(|name| {
            let concrete = states[k].get(name).copied().unwrap_or(0);
            let abstract_value = normalize(
                ts.state_sort(name).expect("validated"),
                cex.states[k].get(name).copied().unwrap_or(0),
            );
            concrete != abstract_value
        });
        if !diverged {
            continue;
        }
        if k == 0 {
            return Replay::Inconsistent(
                "abstract counterexample initial tracked state disagrees with concrete init (abstraction inconsistency, named; not a verdict)"
                    .into(),
            );
        }
        // Untracked dependencies of tracked next
        // expressions and included constraints.
        let mut deps: BTreeSet<String> = BTreeSet::new();
        for name in tracked {
            deps.extend(next_deps(ts, name));
        }
        for &ci in included {
            for read in expanded_free_vars(ts, &ts.constraints[ci]).into_keys() {
                if ts.state_sort(&read).is_some() {
                    deps.insert(read);
                }
            }
        }
        let untracked_deps: BTreeSet<String> = deps.difference(tracked).cloned().collect();
        let assumed = &cex.inputs[k - 1];
        let concrete_before = &ticks[k - 1].state_before;
        let mut added: BTreeSet<String> = untracked_deps
            .iter()
            .filter(|name| {
                let sort = ts.state_sort(name).expect("validated");
                normalize(sort, assumed.get(*name).copied().unwrap_or(0))
                    != concrete_before.get(*name).copied().unwrap_or(0)
            })
            .cloned()
            .collect();
        let note = if added.is_empty() {
            // No single havoc value explains the
            // divergence (e.g. the abstract trace
            // chose values the model omitted): widen
            // by the whole predecessor layer.
            added = untracked_deps;
            format!(
                "spurious: tracked state diverges at cycle {k} with no single havoc disagreement; tracking the whole predecessor layer"
            )
        } else {
            format!(
                "spurious: tracked state diverges at cycle {k}; havoc value(s) for {added:?} disagree with concrete state at cycle {}",
                k - 1
            )
        };
        if added.is_empty() {
            return Replay::Inconsistent(format!(
                "tracked state diverges at cycle {k} but the tracked set is dependency-closed and no constraint was violated (abstraction inconsistency, named; not a verdict)"
            ));
        }
        return Replay::Refine {
            added_tracked: added,
            added_constraints: BTreeSet::new(),
            note,
        };
    }

    Replay::Inconsistent(
        "abstract counterexample neither replays to bad nor diverges on tracked state (abstraction inconsistency, named; not a verdict)"
            .into(),
    )
}

/// [`prove_safety_cegar_with`] with default options
/// and the solver configuration from the environment.
pub fn prove_safety_cegar(ts: &TransitionSystem, bad: &Expr) -> Result<CegarReport, String> {
    let mut options = CegarOptions::default();
    options.ic3.solver = SolverConfig::from_env()?;
    prove_safety_cegar_with(ts, bad, &options)
}

/// Prove state safety `bad` by CEGAR slicing
/// automation: abstract to a tracked state subset,
/// discharge by IC3, replay abstract
/// counterexamples concretely, refine on spurious
/// ones, and re-verify a proven invariant on the
/// concrete system before reporting `Proven`.
pub fn prove_safety_cegar_with(
    ts: &TransitionSystem,
    bad: &Expr,
    options: &CegarOptions,
) -> Result<CegarReport, String> {
    validate_ts(ts)?;
    validate_state_bool(ts, bad, "bad predicate")?;
    options.ic3.solver.check_shape()?;
    for (i, pred) in options.ic3.predicates.iter().enumerate() {
        validate_state_bool(ts, pred, &format!("predicate[{i}]"))?;
    }
    for (i, clause) in options.ic3.seed_clauses.iter().enumerate() {
        validate_state_bool(ts, clause, &format!("seed clause[{i}]"))?;
    }
    if let Some(seed) = &options.ic3.seed_invariant {
        validate_state_bool(ts, seed, "seed invariant")?;
    }
    if options.ic3.use_auto_invariant {
        if let Some(auto) = &ts.auto_invariant {
            validate_state_bool(ts, auto, "auto-invariant")?;
        }
    }

    let cone = cone_of_influence(ts, bad)?;
    let mut notes: Vec<String> = Vec::new();
    let mut tracked: BTreeSet<String> = BTreeSet::new();
    let mut free = BTreeMap::new();
    bad.free_vars(&mut free);
    tracked.extend(free.into_keys());
    for name in &options.initial_tracked {
        if ts.state_sort(name).is_none() {
            return Err(format!(
                "CEGAR: initial tracked variable `{name}` is not boundary state (refused by name)"
            ));
        }
        tracked.insert(name.clone());
    }
    // Force-track seed material variables so nothing
    // is silently dropped to fit the slice.
    let force_track = |e: &Expr,
                       what: &str,
                       tracked: &mut BTreeSet<String>,
                       notes: &mut Vec<String>| {
        let mut free = BTreeMap::new();
        e.free_vars(&mut free);
        let added: Vec<String> = free
            .into_keys()
            .filter(|n| tracked.insert(n.clone()))
            .collect();
        if !added.is_empty() {
            notes.push(format!(
                "force-tracked {added:?} read by {what} (seed material is never dropped to fit the slice)"
            ));
        }
    };
    for pred in &options.ic3.predicates {
        force_track(pred, "a predicate", &mut tracked, &mut notes);
    }
    for clause in &options.ic3.seed_clauses {
        force_track(clause, "a seed clause", &mut tracked, &mut notes);
    }
    if let Some(seed) = &options.ic3.seed_invariant {
        force_track(seed, "the seed invariant", &mut tracked, &mut notes);
    }
    if options.ic3.use_auto_invariant {
        if let Some(auto) = &ts.auto_invariant {
            force_track(auto, "the auto-invariant", &mut tracked, &mut notes);
        }
    }
    let outside_cone = ts.state.len() - cone.len();
    if outside_cone > 0 {
        notes.push(format!(
            "{outside_cone} state variable(s) outside the cone of influence are never tracked"
        ));
    }

    let solver_description = options.ic3.solver.describe();
    let mut included: BTreeSet<usize> = BTreeSet::new();
    let mut iterations: Vec<CegarIteration> = Vec::new();
    let mut refinements = 0usize;

    let finish = |verdict: CegarVerdict,
                  invariant: Option<Expr>,
                  tracked: &BTreeSet<String>,
                  iterations: Vec<CegarIteration>,
                  refinements: usize,
                  notes: Vec<String>,
                  final_obligations: Vec<Ic3Obligation>| {
        CegarReport {
            verdict,
            invariant,
            cone: cone.clone(),
            tracked: ts
                .state
                .iter()
                .map(|v| v.name.clone())
                .filter(|n| tracked.contains(n))
                .collect(),
            iterations,
            refinements,
            assumptions: ts.assumptions.clone(),
            notes,
            final_obligations,
            solver_description: solver_description.clone(),
        }
    };

    loop {
        let tracked_list: Vec<String> = ts
            .state
            .iter()
            .map(|v| v.name.clone())
            .filter(|n| tracked.contains(n))
            .collect();
        let included_list: Vec<usize> = included.iter().copied().collect();
        let abstract_ts = slice_transition_system(ts, &tracked_list, &included_list)?;
        let mut ic3_options = options.ic3.clone();
        if ic3_options.use_auto_invariant && abstract_ts.auto_invariant.is_none() {
            ic3_options.use_auto_invariant = false;
        }
        let sliced_assignments = abstract_ts.step.len();
        let abstract_inputs = abstract_ts.inputs.len();
        let report = prove_safety_ic3_with(&abstract_ts, bad, &ic3_options)?;
        for note in &report.seed_notes {
            let note = format!("abstract IC3: {note}");
            if !notes.contains(&note) {
                notes.push(note);
            }
        }
        let mut iteration = CegarIteration {
            tracked: tracked_list,
            included_constraints: included_list,
            sliced_assignments,
            abstract_inputs,
            ic3_queries: report.queries,
            outcome: String::new(),
            added_tracked: Vec::new(),
            added_constraints: Vec::new(),
            note: String::new(),
        };
        match &report.verdict {
            Ic3Verdict::Proven => {
                iteration.outcome = "proven".into();
                let Some(invariant) = report.invariant.clone() else {
                    iteration.note =
                        "abstract IC3 proved without an invariant (named; not a proof)".into();
                    iterations.push(iteration);
                    return Ok(finish(
                        CegarVerdict::Unknown(
                            "abstract IC3 proved without an invariant (named; not a proof)".into(),
                        ),
                        None,
                        &tracked,
                        iterations,
                        refinements,
                        notes,
                        Vec::new(),
                    ));
                };
                // Re-verify on the concrete system: the
                // abstraction search is never its proof.
                let need = match options.ic3.solver.policy {
                    AgreementPolicy::PairRequired => 2,
                    AgreementPolicy::SingleEngine => 1,
                };
                let mut obligations: Vec<Ic3Obligation> = Vec::new();
                let mut legs: Vec<(&'static str, Query)> = Vec::new();
                let mut q = Query::new();
                for (name, expr) in &ts.init {
                    q.assert(Expr::eq(
                        Expr::var(format!("{name}@0"), ts.state_sort(name).expect("validated")),
                        expr.clone(),
                    ));
                }
                q.assert(ts.state_at(&invariant, 0).not());
                legs.push(("init", q));
                let mut q = Query::new();
                q.assert(ts.state_at(&invariant, 0));
                q.assert(ts.state_at(bad, 0));
                legs.push(("safety", q));
                let mut q = Query::new();
                ts.unroll_tick(&mut q, 0);
                q.assert(ts.state_at(&invariant, 0));
                q.assert(ts.state_at(&invariant, 1).not());
                legs.push(("step", q));
                let mut failed: Option<String> = None;
                for (name, q) in legs {
                    let results = options.ic3.solver.check(&q)?;
                    let unsat = results.iter().filter(|r| r.is_unsat()).count();
                    let sat = results.iter().filter(|r| r.is_sat()).count();
                    if !(unsat >= need && sat == 0) && failed.is_none() {
                        failed = Some(format!(
                            "concrete final verification leg `{name}` did not discharge under {} policy ({})",
                            options.ic3.solver.policy.name(),
                            results
                                .iter()
                                .map(|r| format!("{}={:?}", r.solver, r.verdict))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                    obligations.push(Ic3Obligation { name, results });
                }
                match failed {
                    None => {
                        iteration.note =
                            "abstract invariant re-verified on the concrete system (init/safety/step)"
                                .into();
                        iterations.push(iteration);
                        return Ok(finish(
                            CegarVerdict::Proven,
                            Some(invariant),
                            &tracked,
                            iterations,
                            refinements,
                            notes,
                            obligations,
                        ));
                    }
                    Some(why) => {
                        iteration.note = why.clone();
                        iterations.push(iteration);
                        return Ok(finish(
                            CegarVerdict::Unknown(why),
                            Some(invariant),
                            &tracked,
                            iterations,
                            refinements,
                            notes,
                            obligations,
                        ));
                    }
                }
            }
            Ic3Verdict::Counterexample(cex) => {
                iteration.outcome = "counterexample".into();
                match replay_abstract(ts, bad, &tracked, &included, cex) {
                    Replay::Real(real) => {
                        iteration.note =
                            "abstract counterexample replays concretely to bad on a legal prefix"
                                .into();
                        iterations.push(iteration);
                        return Ok(finish(
                            CegarVerdict::Counterexample(real),
                            None,
                            &tracked,
                            iterations,
                            refinements,
                            notes,
                            Vec::new(),
                        ));
                    }
                    Replay::Inconsistent(why) => {
                        iteration.note = why.clone();
                        iterations.push(iteration);
                        return Ok(finish(
                            CegarVerdict::Unknown(why),
                            None,
                            &tracked,
                            iterations,
                            refinements,
                            notes,
                            Vec::new(),
                        ));
                    }
                    Replay::Refine {
                        added_tracked,
                        added_constraints,
                        note,
                    } => {
                        iteration.added_tracked = added_tracked.iter().cloned().collect();
                        iteration.added_constraints = added_constraints.iter().copied().collect();
                        iteration.note = note;
                        iterations.push(iteration);
                        if refinements >= options.max_refinements {
                            return Ok(finish(
                                CegarVerdict::Unknown(format!(
                                    "refinement cap {} reached on a spurious counterexample (named cap; increase max_refinements)",
                                    options.max_refinements
                                )),
                                None,
                                &tracked,
                                iterations,
                                refinements,
                                notes,
                                Vec::new(),
                            ));
                        }
                        refinements += 1;
                        tracked.extend(added_tracked);
                        included.extend(added_constraints);
                    }
                }
            }
            Ic3Verdict::Unknown(why) => {
                iteration.outcome = format!("unknown: {why}");
                iteration.note =
                    "abstract search Unknown; refinement only widens the slice, so the loop stops here"
                        .into();
                iterations.push(iteration);
                return Ok(finish(
                    CegarVerdict::Unknown(format!(
                        "abstract IC3 unknown at tracked set {:?}: {why}",
                        tracked.iter().collect::<Vec<_>>()
                    )),
                    report.invariant.clone(),
                    &tracked,
                    iterations,
                    refinements,
                    notes,
                    Vec::new(),
                ));
            }
        }
    }
}
