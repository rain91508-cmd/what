//! Connectivity / structural checks (2026-12-30): the
//! application pack formal connectivity tools run over a
//! netlist, spelled over a transition system and its
//! census leaves:
//!
//! - **Port connection**: a sink signal equals a source
//!   signal every legal tick, optionally delayed by a
//!   fixed number of cycles (a pipeline/register stage),
//!   optionally inverted, optionally only while a named
//!   condition holds (a mux select / enable).
//! - **Tie-off**: a sink equals a constant (optionally
//!   conditional).
//! - **One-hot group**: a set of boolean signals is
//!   exactly-one (`exactly`) or at-most-one every tick —
//!   arbiter grants, decoder outputs, FSM state bits.
//! - **Dead state**: a named state variable never takes
//!   a named value on any reachable tick (an unreachable
//!   FSM encoding). Its complement **reachable state**
//!   asks for a concretely replayed witness within a
//!   stated depth; no witness within the bound is a
//!   bounded verdict, never a dead-state proof.
//! - **Structural census** (`connectivity_census`, no
//!   solver): unconnected inputs (never read), dead
//!   state (read by nothing but its own next-state),
//!   undriven state (no init and/or no next-state),
//!   constant outputs, duplicate drivers, and leaves /
//!   outputs reading unknown variables.
//!
//! Discharge: connection / tie-off / one-hot /
//! dead-state are unbounded safety. The one-tick
//! violation expression (over state, inputs, and step
//! internals — exactly where a mis-wired port shows)
//! is latched into an augmented transition system
//! (plus a shift register + age counter for delayed
//! connections, so the first `delay` ticks, which have
//! no source history, are exempt by construction) and
//! the latch is proven unreachable by IC3 under the
//! configured agreement policy (pair-required by
//! default). A counterexample is replayed concretely
//! on the *original* system and the first violating
//! cycle with the endpoint values is named; a latch
//! counterexample that does not replay to a violation
//! reports `Unknown`, never `Failed`.
//!
//! Conditional checks carry a vacuity guard: the
//! condition's reachability is itself discharged
//! (latched + IC3). A condition proven unreachable
//! makes the check vacuous and reports `Unknown`
//! naming that — a conditional connection that never
//! engages proves nothing about the wiring. A
//! condition whose reachability is itself `Unknown`
//! is noted on the leg, never silently assumed live.
//!
//! Endpoints resolve by name against leaves, outputs,
//! state, and inputs; a name in more than one census
//! class is ambiguous and refuses unless qualified
//! (`leaf:` / `output:` / `state:` / `input:`).
//! Sort/width mismatch between sink and source,
//! non-boolean condition / one-hot member, identical
//! sink and source, unknown or ambiguous names,
//! datatype endpoints, spec/quantifier endpoint
//! expressions, and delays over the cap all refuse
//! by name. Multi-driver resolution, tri-state /
//! wired logic, and sub-cycle (combinational-loop /
//! glitch) connectivity are outside the cycle model
//! and are not claimed.

use crate::ic3::{prove_safety_ic3_with, Ic3Options, Ic3Verdict};
use crate::smt::{Expr, Query, SolverResult, Sort, Verdict};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::{TransitionSystem, Var};
use std::collections::{BTreeMap, BTreeSet};

/// Cap on a connection delay, in cycles.
pub const CONNECTIVITY_MAX_DELAY: usize = 128;
/// Cap on one-hot group size (pairwise exclusion is
/// quadratic in the group).
pub const CONNECTIVITY_MAX_ONE_HOT: usize = 256;

#[derive(Clone, Debug)]
pub enum ConnectivityCheck {
    /// `sink(t) == source(t - delay)` (inverted when
    /// `invert`), on ticks where `when` holds (every
    /// tick when `None`). Ticks before the source
    /// history exists (`t < delay`) are exempt.
    Connected {
        name: String,
        sink: String,
        source: String,
        delay: usize,
        invert: bool,
        when: Option<String>,
    },
    /// `sink == value` on ticks where `when` holds.
    TieOff {
        name: String,
        sink: String,
        value: u128,
        when: Option<String>,
    },
    /// Exactly-one (`exactly: true`) or at-most-one
    /// boolean signals asserted every tick.
    OneHot {
        name: String,
        signals: Vec<String>,
        exactly: bool,
    },
    /// `state` never equals `value` on a reachable tick.
    DeadState {
        name: String,
        state: String,
        value: u128,
    },
    /// `state` equals `value` on some tick within
    /// `depth` ticks of init, witnessed concretely.
    ReachableState {
        name: String,
        state: String,
        value: u128,
        depth: usize,
    },
}

impl ConnectivityCheck {
    pub fn name(&self) -> &str {
        match self {
            ConnectivityCheck::Connected { name, .. }
            | ConnectivityCheck::TieOff { name, .. }
            | ConnectivityCheck::OneHot { name, .. }
            | ConnectivityCheck::DeadState { name, .. }
            | ConnectivityCheck::ReachableState { name, .. } => name,
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            ConnectivityCheck::Connected { .. } => "connected",
            ConnectivityCheck::TieOff { .. } => "tie-off",
            ConnectivityCheck::OneHot { .. } => "one-hot",
            ConnectivityCheck::DeadState { .. } => "dead-state",
            ConnectivityCheck::ReachableState { .. } => "reachable-state",
        }
    }
    /// Convenience constructor: same-cycle connection.
    pub fn connected(name: &str, sink: &str, source: &str) -> ConnectivityCheck {
        ConnectivityCheck::Connected {
            name: name.into(),
            sink: sink.into(),
            source: source.into(),
            delay: 0,
            invert: false,
            when: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConnectivityOptions {
    pub solver: SolverConfig,
    /// IC3 caps for the unbounded legs.
    pub max_frames: usize,
    pub max_clauses: usize,
    pub max_queries: usize,
}

impl Default for ConnectivityOptions {
    fn default() -> Self {
        ConnectivityOptions {
            solver: SolverConfig::default_pair(),
            max_frames: 32,
            max_clauses: 1024,
            max_queries: 10_000,
        }
    }
}

/// A concretely replayed violation: the first cycle
/// the check fails, with the endpoint values there.
#[derive(Clone, Debug)]
pub struct ConnectivityCounterexample {
    pub cycle: usize,
    /// (signal, value) at the violating cycle; for a
    /// delayed connection the source value is the one
    /// from `cycle - delay`.
    pub values: Vec<(String, u128)>,
    pub states: Vec<BTreeMap<String, u128>>,
    pub inputs: Vec<BTreeMap<String, u128>>,
}

#[derive(Clone, Debug)]
pub enum ConnectivityVerdict {
    /// Unbounded: holds on every reachable tick.
    Proven,
    /// Reachable-state witness, concretely replayed.
    Witness(ConnectivityCounterexample),
    /// Reachable-state: no witness within the stated
    /// depth. Bounded only; never a dead-state proof.
    NoWitnessWithinBound {
        depth: usize,
    },
    Failed(ConnectivityCounterexample),
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct ConnectivityLeg {
    pub name: String,
    pub kind: &'static str,
    pub verdict: ConnectivityVerdict,
    pub detail: String,
    /// Engine legs behind the verdict (IC3 final
    /// obligations, or the BMC discharge).
    pub results: Vec<SolverResult>,
}

impl ConnectivityLeg {
    pub fn summary(&self) -> String {
        let head = match &self.verdict {
            ConnectivityVerdict::Proven => "proven".to_string(),
            ConnectivityVerdict::Witness(w) => {
                format!("witnessed at cycle {}", w.cycle)
            }
            ConnectivityVerdict::NoWitnessWithinBound { depth } => {
                format!("no witness within depth {depth} (bounded only)")
            }
            ConnectivityVerdict::Failed(c) => {
                let vals: Vec<String> = c.values.iter().map(|(n, v)| format!("{n}={v}")).collect();
                format!("FAILED at cycle {}: {}", c.cycle, vals.join(", "))
            }
            ConnectivityVerdict::Unknown(why) => format!("unknown: {why}"),
        };
        format!("{} [{}]: {head}; {}", self.name, self.kind, self.detail)
    }
}

#[derive(Clone, Debug)]
pub struct ConnectivityReport {
    pub name: String,
    pub legs: Vec<ConnectivityLeg>,
    pub assumptions: Vec<String>,
    pub solver_description: String,
}

impl ConnectivityReport {
    pub fn proven(&self) -> bool {
        !self.legs.is_empty()
            && self
                .legs
                .iter()
                .all(|l| matches!(l.verdict, ConnectivityVerdict::Proven))
    }
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = self.legs.iter().map(|l| l.summary()).collect();
        parts.push(self.solver_description.clone());
        parts.join("\n")
    }
}

/// Structural census findings (no solver): the wiring
/// defects visible from the census alone.
#[derive(Clone, Debug, Default)]
pub struct ConnectivityCensus {
    /// Inputs read by nothing (step, constraints,
    /// next-state, outputs, leaves, obligations).
    pub unconnected_inputs: Vec<String>,
    /// State read by nothing except (possibly) its own
    /// next-state expression: it cannot affect any
    /// output, leaf, obligation, or other state.
    pub dead_state: Vec<String>,
    /// State with no init entry and/or no next-state
    /// entry (`name (no init)` / `name (no next)`).
    pub undriven_state: Vec<String>,
    /// Outputs whose expression reads no variable.
    pub constant_outputs: Vec<String>,
    /// Names driven more than once (init / next-state /
    /// outputs / state / inputs declarations).
    pub duplicate_drivers: Vec<String>,
    /// Leaves/outputs reading a variable that is not
    /// state, input, or a step target (`leaf -> var`).
    pub unknown_reads: Vec<String>,
}

impl ConnectivityCensus {
    pub fn clean(&self) -> bool {
        self.unconnected_inputs.is_empty()
            && self.dead_state.is_empty()
            && self.undriven_state.is_empty()
            && self.constant_outputs.is_empty()
            && self.duplicate_drivers.is_empty()
            && self.unknown_reads.is_empty()
    }
    pub fn findings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for n in &self.unconnected_inputs {
            out.push(format!("unconnected input {n}"));
        }
        for n in &self.dead_state {
            out.push(format!("dead state {n}"));
        }
        for n in &self.undriven_state {
            out.push(format!("undriven state {n}"));
        }
        for n in &self.constant_outputs {
            out.push(format!("constant output {n}"));
        }
        for n in &self.duplicate_drivers {
            out.push(format!("duplicate driver {n}"));
        }
        for n in &self.unknown_reads {
            out.push(format!("unknown read {n}"));
        }
        out
    }
    pub fn summary(&self) -> String {
        if self.clean() {
            "connectivity census clean".to_string()
        } else {
            format!(
                "connectivity census: {} finding(s): {}",
                self.findings().len(),
                self.findings().join("; ")
            )
        }
    }
}

fn free_var_names(e: &Expr) -> BTreeSet<String> {
    let mut map = BTreeMap::new();
    e.free_vars(&mut map);
    map.into_keys().collect()
}

/// Structural census over the transition system.
/// Pure census arithmetic: no solver, no verdict —
/// findings are named for the caller to disposition
/// (an unconnected input may be a deliberate spare;
/// it is never silently dropped).
pub fn connectivity_census(ts: &TransitionSystem) -> ConnectivityCensus {
    let mut census = ConnectivityCensus::default();
    let state_names: BTreeSet<&str> = ts.state.iter().map(|v| v.name.as_str()).collect();
    let input_names: BTreeSet<&str> = ts.inputs.iter().map(|v| v.name.as_str()).collect();
    let step_targets: BTreeSet<&str> = ts.step.iter().map(|a| a.target.as_str()).collect();

    // Duplicate drivers / declarations.
    let mut dup = |label: &str, names: Vec<&str>, out: &mut Vec<String>| {
        let mut seen = BTreeSet::new();
        for n in names {
            if !seen.insert(n) {
                out.push(format!("{label}:{n}"));
            }
        }
    };
    dup(
        "state",
        ts.state.iter().map(|v| v.name.as_str()).collect(),
        &mut census.duplicate_drivers,
    );
    dup(
        "input",
        ts.inputs.iter().map(|v| v.name.as_str()).collect(),
        &mut census.duplicate_drivers,
    );
    dup(
        "init",
        ts.init.iter().map(|(n, _)| n.as_str()).collect(),
        &mut census.duplicate_drivers,
    );
    dup(
        "next",
        ts.next_state.iter().map(|(n, _)| n.as_str()).collect(),
        &mut census.duplicate_drivers,
    );
    dup(
        "output",
        ts.outputs.iter().map(|(n, _)| n.as_str()).collect(),
        &mut census.duplicate_drivers,
    );

    // Reads, by consumer class. A state variable's own
    // next-state read does not make it live.
    let mut reads: BTreeSet<String> = BTreeSet::new();
    let mut collect = |e: &Expr, reads: &mut BTreeSet<String>| {
        reads.extend(free_var_names(e));
    };
    for a in &ts.step {
        collect(&a.expr, &mut reads);
    }
    for c in &ts.constraints {
        collect(c, &mut reads);
    }
    for (_, e) in &ts.outputs {
        collect(e, &mut reads);
    }
    for e in ts.leaves.values() {
        collect(e, &mut reads);
    }
    for (_, e) in &ts.obligations {
        collect(e, &mut reads);
    }
    if let Some(inv) = &ts.auto_invariant {
        collect(inv, &mut reads);
    }
    for (_n, e) in &ts.next_state {
        reads.extend(free_var_names(e));
    }

    for v in &ts.inputs {
        if !reads.contains(&v.name) {
            census.unconnected_inputs.push(v.name.clone());
        }
    }
    let init_names: BTreeSet<&str> = ts.init.iter().map(|(n, _)| n.as_str()).collect();
    let next_names: BTreeSet<&str> = ts.next_state.iter().map(|(n, _)| n.as_str()).collect();
    for v in &ts.state {
        if !init_names.contains(v.name.as_str()) {
            census.undriven_state.push(format!("{} (no init)", v.name));
        }
        if !next_names.contains(v.name.as_str()) {
            census.undriven_state.push(format!("{} (no next)", v.name));
        }
        // Live iff read outside its own next-state.
        let mut live = reads.contains(&v.name);
        if live {
            // Subtract: is the only read its own next?
            let mut elsewhere = false;
            let mut probe = |e: &Expr| {
                if free_var_names(e).contains(&v.name) {
                    elsewhere = true;
                }
            };
            for a in &ts.step {
                probe(&a.expr);
            }
            for c in &ts.constraints {
                probe(c);
            }
            for (_, e) in &ts.outputs {
                probe(e);
            }
            for e in ts.leaves.values() {
                probe(e);
            }
            for (_, e) in &ts.obligations {
                probe(e);
            }
            if let Some(inv) = &ts.auto_invariant {
                probe(inv);
            }
            for (n, e) in &ts.next_state {
                if n != &v.name {
                    probe(e);
                }
            }
            live = elsewhere;
        }
        if !live {
            census.dead_state.push(v.name.clone());
        }
    }
    for (n, e) in &ts.outputs {
        if free_var_names(e).is_empty() {
            census.constant_outputs.push(n.clone());
        }
    }
    let known: BTreeSet<&str> = state_names
        .union(&input_names)
        .copied()
        .collect::<BTreeSet<_>>()
        .union(&step_targets)
        .copied()
        .collect();
    for (n, e) in ts
        .leaves
        .iter()
        .map(|(n, e)| (n, e))
        .chain(ts.outputs.iter().map(|(n, e)| (n, e)))
    {
        for r in free_var_names(e) {
            if !known.contains(r.as_str()) {
                census.unknown_reads.push(format!("{n} -> {r}"));
            }
        }
    }
    census
}

/// Resolve an endpoint name to its one-tick expression.
/// Qualified `leaf:`/`output:`/`state:`/`input:`
/// prefixes disambiguate; an unqualified name present
/// in several census classes refuses by name.
fn resolve(ts: &TransitionSystem, check: &str, role: &str, name: &str) -> Result<Expr, String> {
    let (qualifier, bare) = match name.split_once(':') {
        Some((q, rest)) if matches!(q, "leaf" | "output" | "state" | "input") => (Some(q), rest),
        _ => (None, name),
    };
    let mut found: Vec<(&str, Expr)> = Vec::new();
    if qualifier.is_none() || qualifier == Some("leaf") {
        if let Some(e) = ts.leaves.get(bare) {
            found.push(("leaf", e.clone()));
        }
    }
    if qualifier.is_none() || qualifier == Some("output") {
        if let Some((_, e)) = ts.outputs.iter().find(|(n, _)| n == bare) {
            found.push(("output", e.clone()));
        }
    }
    if qualifier.is_none() || qualifier == Some("state") {
        if let Some(v) = ts.state.iter().find(|v| v.name == bare) {
            found.push(("state", Expr::var(bare, v.sort)));
        }
    }
    if qualifier.is_none() || qualifier == Some("input") {
        if let Some(v) = ts.inputs.iter().find(|v| v.name == bare) {
            found.push(("input", Expr::var(bare, v.sort)));
        }
    }
    match found.len() {
        0 => Err(format!(
            "connectivity check {check}: {role} signal `{name}` is not a leaf, output, state, or input (refused by name)"
        )),
        1 => {
            let e = found.into_iter().next().unwrap().1;
            validate_endpoint(ts, check, role, name, &e)?;
            Ok(e)
        }
        _ => Err(format!(
            "connectivity check {check}: {role} signal `{name}` is ambiguous across census classes ({}); qualify as leaf:/output:/state:/input: (refused by name)",
            found.iter().map(|(c, _)| *c).collect::<Vec<_>>().join(", ")
        )),
    }
}

fn validate_endpoint(
    ts: &TransitionSystem,
    check: &str,
    role: &str,
    name: &str,
    e: &Expr,
) -> Result<(), String> {
    if e.sort().is_data() {
        return Err(format!(
            "connectivity check {check}: {role} signal `{name}` has a datatype sort (refused by name; connectivity is over Bool/BV/Int signals)"
        ));
    }
    if e.has_quantifier() || e.has_data_app() {
        return Err(format!(
            "connectivity check {check}: {role} signal `{name}` expression carries a quantifier/datatype application (refused by name)"
        ));
    }
    let mut apps = Vec::new();
    e.app_names(&mut apps);
    if !apps.is_empty() {
        return Err(format!(
            "connectivity check {check}: {role} signal `{name}` expression carries spec application(s) {} (refused by name; expose a plain leaf)",
            apps.join(", ")
        ));
    }
    let known: BTreeSet<String> = ts
        .state
        .iter()
        .map(|v| v.name.clone())
        .chain(ts.inputs.iter().map(|v| v.name.clone()))
        .chain(ts.step.iter().map(|a| a.target.clone()))
        .collect();
    for r in free_var_names(e) {
        if !known.contains(&r) {
            return Err(format!(
                "connectivity check {check}: {role} signal `{name}` reads unknown variable `{r}` (refused by name)"
            ));
        }
    }
    Ok(())
}

fn literal(sort: Sort, value: u128, check: &str, role: &str) -> Result<Expr, String> {
    match sort {
        Sort::Bool => {
            if value > 1 {
                return Err(format!(
                    "connectivity check {check}: {role} value {value} does not fit Bool (refused by name)"
                ));
            }
            Ok(Expr::Bool(value == 1))
        }
        Sort::Bv(w) => {
            if w < 128 && value >= (1u128 << w) {
                return Err(format!(
                    "connectivity check {check}: {role} value {value} does not fit BitVec {w} (refused by name)"
                ));
            }
            Ok(Expr::bv(value, w))
        }
        Sort::Int => {
            if value > i128::MAX as u128 {
                return Err(format!(
                    "connectivity check {check}: {role} value {value} does not fit Int literal (refused by name)"
                ));
            }
            Ok(Expr::int(value as i128))
        }
        Sort::Data(_) => Err(format!(
            "connectivity check {check}: {role} has a datatype sort (refused by name)"
        )),
    }
}

fn sort_name(s: Sort) -> String {
    match s {
        Sort::Bool => "Bool".into(),
        Sort::Bv(w) => format!("BitVec {w}"),
        Sort::Int => "Int".into(),
        Sort::Data(n) => format!("datatype {n}"),
    }
}

/// One prepared unbounded leg: the augmented system,
/// the latch name, and how to replay a violation on
/// the original system.
struct Prepared {
    aug: TransitionSystem,
    latch: String,
    /// Violation predicate over one tick of the
    /// original system plus history values: evaluated
    /// during replay with `history` = endpoint values
    /// of past cycles (oldest first).
    detail: String,
}

fn fresh_name(ts: &TransitionSystem, base: &str) -> String {
    let taken: BTreeSet<&str> = ts
        .state
        .iter()
        .map(|v| v.name.as_str())
        .chain(ts.inputs.iter().map(|v| v.name.as_str()))
        .chain(ts.step.iter().map(|a| a.target.as_str()))
        .collect();
    let mut name = base.to_string();
    while taken.contains(name.as_str()) {
        name.push('_');
    }
    name
}

/// Augment `ts` with a violation latch (and, for a
/// delayed connection, a source shift register + age
/// counter). `bad_tick` is over the original tick
/// variables plus the history registers named in
/// `history` (oldest last: `history[delay-1]` holds
/// the source value from `delay` cycles ago once the
/// age counter reaches `delay`).
fn augment(
    ts: &TransitionSystem,
    tag: &str,
    bad_tick: Expr,
    history: Vec<(String, Sort, Expr)>,
    age: Option<(String, usize)>,
) -> Prepared {
    let mut aug = ts.clone();
    let latch = fresh_name(ts, &format!("__conn_bad_{tag}"));
    aug.state.push(Var {
        name: latch.clone(),
        sort: Sort::Bool,
    });
    aug.init.push((latch.clone(), Expr::Bool(false)));
    aug.next_state.push((
        latch.clone(),
        Expr::or(vec![Expr::bool_var(&latch), bad_tick]),
    ));
    for (name, sort, next) in history {
        aug.state.push(Var {
            name: name.clone(),
            sort,
        });
        let zero = match sort {
            Sort::Bool => Expr::Bool(false),
            Sort::Bv(w) => Expr::bv(0, w),
            _ => Expr::int(0),
        };
        aug.init.push((name.clone(), zero));
        aug.next_state.push((name, next));
    }
    if let Some((name, cap)) = age {
        aug.state.push(Var {
            name: name.clone(),
            sort: Sort::Int,
        });
        aug.init.push((name.clone(), Expr::int(0)));
        aug.next_state.push((
            name.clone(),
            Expr::ite(
                Expr::uge(Expr::int_var(&name), Expr::int(cap as i128)),
                Expr::int(cap as i128),
                Expr::add(Expr::int_var(&name), Expr::int(1)),
            ),
        ));
    }
    Prepared {
        aug,
        latch,
        detail: String::new(),
    }
}

fn ic3_options(options: &ConnectivityOptions) -> Ic3Options {
    Ic3Options {
        max_frames: options.max_frames,
        max_clauses: options.max_clauses,
        max_queries: options.max_queries,
        solver: options.solver.clone(),
        ..Ic3Options::default()
    }
}

/// Replay an IC3 counterexample (over the augmented
/// system) on the original system, returning the
/// first cycle where `violates` holds. `violates`
/// receives (cycle, env of that tick, history of
/// endpoint envs) and returns the named values.
fn replay_violation(
    ts: &TransitionSystem,
    states: &[BTreeMap<String, u128>],
    inputs: &[BTreeMap<String, u128>],
    mut violates: impl FnMut(
        usize,
        &BTreeMap<String, u128>,
        &[BTreeMap<String, u128>],
    ) -> Option<Vec<(String, u128)>>,
) -> Option<ConnectivityCounterexample> {
    let mut state = ts.initial_state();
    let mut envs: Vec<BTreeMap<String, u128>> = Vec::new();
    for (cycle, inp) in inputs.iter().enumerate() {
        // The augmented states must agree with the
        // original replay on the original state vars.
        if let Some(expected) = states.get(cycle) {
            for v in &ts.state {
                if let Some(want) = expected.get(&v.name) {
                    if state.get(&v.name) != Some(want) {
                        return None;
                    }
                }
            }
        }
        let (env, next, _outputs, legal, _violated) = ts.eval_tick(&state, inp);
        if !legal {
            return None;
        }
        if let Some(values) = violates(cycle, &env, &envs) {
            return Some(ConnectivityCounterexample {
                cycle,
                values,
                states: states.to_vec(),
                inputs: inputs.to_vec(),
            });
        }
        envs.push(env);
        state = next;
    }
    None
}

fn eval_in(e: &Expr, env: &BTreeMap<String, u128>) -> u128 {
    e.eval(env)
}

/// Discharge one unbounded leg through latch + IC3.
fn discharge_unbounded(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    prepared: Prepared,
    options: &ConnectivityOptions,
    violates: impl FnMut(
        usize,
        &BTreeMap<String, u128>,
        &[BTreeMap<String, u128>],
    ) -> Option<Vec<(String, u128)>>,
) -> Result<ConnectivityLeg, String> {
    let bad = Expr::bool_var(&prepared.latch);
    let report = prove_safety_ic3_with(&prepared.aug, &bad, &ic3_options(options))
        .map_err(|e| format!("connectivity check {}: {e}", check.name()))?;
    let results: Vec<SolverResult> = report
        .final_obligations
        .iter()
        .flat_map(|o| o.results.iter().cloned())
        .collect();
    let detail = format!("{}; {}", prepared.detail, report.summary());
    let verdict = match &report.verdict {
        Ic3Verdict::Proven => ConnectivityVerdict::Proven,
        Ic3Verdict::Counterexample(cex) => {
            match replay_violation(ts, &cex.states, &cex.inputs, violates) {
                Some(c) => ConnectivityVerdict::Failed(c),
                None => ConnectivityVerdict::Unknown(
                    "latch counterexample did not replay to a violation on the original system (not counted as failed)"
                        .into(),
                ),
            }
        }
        Ic3Verdict::Unknown(why) => ConnectivityVerdict::Unknown(why.clone()),
    };
    Ok(ConnectivityLeg {
        name: check.name().into(),
        kind: check.kind(),
        verdict,
        detail,
        results,
    })
}

/// Vacuity guard for a conditional check: is the
/// condition ever true on a reachable tick?
/// `Ok(true)` witnessed, `Ok(false)` proven never,
/// `Err(note)` reachability unknown.
fn condition_reachable(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    cond: &Expr,
    options: &ConnectivityOptions,
) -> Result<bool, String> {
    let tag = format!("{}_cond", sanitize(check.name()));
    let prepared = augment(ts, &tag, cond.clone(), Vec::new(), None);
    let bad = Expr::bool_var(&prepared.latch);
    let report =
        prove_safety_ic3_with(&prepared.aug, &bad, &ic3_options(options)).map_err(|e| {
            format!(
                "connectivity check {}: condition reachability: {e}",
                check.name()
            )
        })?;
    match &report.verdict {
        // Latch unreachable: condition never holds.
        Ic3Verdict::Proven => Ok(false),
        Ic3Verdict::Counterexample(cex) => {
            let cond = cond.clone();
            let hit = replay_violation(ts, &cex.states, &cex.inputs, |cycle, env, _| {
                if eval_in(&cond, env) != 0 {
                    Some(vec![("condition".into(), 1)])
                } else {
                    let _ = cycle;
                    None
                }
            });
            match hit {
                Some(_) => Ok(true),
                None => Err(
                    "condition-reachability counterexample did not replay (reachability unknown)"
                        .into(),
                ),
            }
        }
        Ic3Verdict::Unknown(why) => Err(format!("condition reachability unknown: {why}")),
    }
}

fn sanitize(name: &str) -> String {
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

fn when_expr(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    when: &Option<String>,
) -> Result<Option<Expr>, String> {
    match when {
        None => Ok(None),
        Some(name) => {
            let e = resolve(ts, check.name(), "condition", name)?;
            if e.sort() != Sort::Bool {
                return Err(format!(
                    "connectivity check {}: condition signal `{name}` has sort {}, not Bool (refused by name)",
                    check.name(),
                    sort_name(e.sort())
                ));
            }
            Ok(Some(e))
        }
    }
}

/// Apply the vacuity guard to a finished conditional
/// leg: proven-unreachable condition turns a Proven
/// into a named vacuous Unknown.
fn apply_vacuity(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    cond: &Option<Expr>,
    options: &ConnectivityOptions,
    leg: &mut ConnectivityLeg,
) -> Result<(), String> {
    if let Some(cond) = cond {
        match condition_reachable(ts, check, cond, options) {
            Ok(true) => {
                leg.detail.push_str("; condition witnessed reachable");
            }
            Ok(false) => {
                if matches!(leg.verdict, ConnectivityVerdict::Proven) {
                    leg.verdict = ConnectivityVerdict::Unknown(
                        "vacuous: condition proven unreachable, so the conditional connection never engages"
                            .into(),
                    );
                }
                leg.detail
                    .push_str("; condition proven unreachable (vacuous)");
            }
            Err(note) => {
                if note.starts_with("connectivity check") {
                    return Err(note);
                }
                leg.detail.push_str(&format!("; {note}"));
            }
        }
    }
    Ok(())
}

fn check_connected(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    sink: &str,
    source: &str,
    delay: usize,
    invert: bool,
    when: &Option<String>,
    options: &ConnectivityOptions,
) -> Result<ConnectivityLeg, String> {
    if sink == source {
        return Err(format!(
            "connectivity check {}: sink and source are the same signal `{sink}` (refused by name; a signal is trivially connected to itself)",
            check.name()
        ));
    }
    if delay > CONNECTIVITY_MAX_DELAY {
        return Err(format!(
            "connectivity check {}: delay {delay} over cap {CONNECTIVITY_MAX_DELAY} (refused by name)",
            check.name()
        ));
    }
    let sink_e = resolve(ts, check.name(), "sink", sink)?;
    let source_e = resolve(ts, check.name(), "source", source)?;
    if sink_e.sort() != source_e.sort() {
        return Err(format!(
            "connectivity check {}: sink `{sink}` sort {} != source `{source}` sort {} (width mismatch refused by name)",
            check.name(),
            sort_name(sink_e.sort()),
            sort_name(source_e.sort())
        ));
    }
    if invert && sink_e.sort() == Sort::Int {
        return Err(format!(
            "connectivity check {}: inverted connection over Int signal `{sink}` (refused by name; inversion is Bool/BV)",
            check.name()
        ));
    }
    let cond = when_expr(ts, check, when)?;
    let invert_expr = |e: Expr| match e.sort() {
        Sort::Bool => e.not(),
        _ => Expr::BvNot(Box::new(e)),
    };
    let tag = sanitize(check.name());
    let (bad_tick, history, age) = if delay == 0 {
        let want = if invert {
            invert_expr(source_e.clone())
        } else {
            source_e.clone()
        };
        let mut bad = Expr::eq(sink_e.clone(), want).not();
        if let Some(c) = &cond {
            bad = Expr::and(vec![c.clone(), bad]);
        }
        (bad, Vec::new(), None)
    } else {
        let hist_names: Vec<String> = (0..delay)
            .map(|k| fresh_name(ts, &format!("__conn_hist_{tag}_{k}")))
            .collect();
        let age_name = fresh_name(ts, &format!("__conn_age_{tag}"));
        let delayed = Expr::var(&hist_names[delay - 1], source_e.sort());
        let want = if invert {
            invert_expr(delayed)
        } else {
            delayed
        };
        let mut bad = Expr::and(vec![
            Expr::uge(Expr::int_var(&age_name), Expr::int(delay as i128)),
            Expr::eq(sink_e.clone(), want).not(),
        ]);
        if let Some(c) = &cond {
            bad = Expr::and(vec![c.clone(), bad]);
        }
        let history: Vec<(String, Sort, Expr)> = hist_names
            .iter()
            .enumerate()
            .map(|(k, n)| {
                let next = if k == 0 {
                    source_e.clone()
                } else {
                    Expr::var(&hist_names[k - 1], source_e.sort())
                };
                (n.clone(), source_e.sort(), next)
            })
            .collect();
        (bad, history, Some((age_name, delay)))
    };
    let mut prepared = augment(ts, &tag, bad_tick, history, age);
    prepared.detail = format!(
        "{sink} == {}{source}{} {}",
        if invert { "~" } else { "" },
        if delay > 0 {
            format!(" delayed {delay} cycle(s)")
        } else {
            String::new()
        },
        match when {
            Some(w) => format!("when {w}"),
            None => "every tick".into(),
        }
    );
    let sink_name = sink.to_string();
    let source_name = source.to_string();
    let cond_r = cond.clone();
    let mut leg = discharge_unbounded(ts, check, prepared, options, move |cycle, env, envs| {
        if cycle < delay {
            return None;
        }
        if let Some(c) = &cond_r {
            if eval_in(c, env) == 0 {
                return None;
            }
        }
        let sink_v = eval_in(&sink_e, env);
        let source_env = if delay == 0 {
            env
        } else {
            &envs[cycle - delay]
        };
        let mut source_v = eval_in(&source_e, source_env);
        if invert {
            source_v = match sink_e.sort() {
                Sort::Bool => 1 - source_v,
                Sort::Bv(w) if w < 128 => (!source_v) & ((1u128 << w) - 1),
                _ => !source_v,
            };
        }
        if sink_v != source_v {
            Some(vec![
                (sink_name.clone(), sink_v),
                (source_name.clone(), source_v),
            ])
        } else {
            None
        }
    })?;
    apply_vacuity(ts, check, &cond, options, &mut leg)?;
    Ok(leg)
}

fn check_tie_off(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    sink: &str,
    value: u128,
    when: &Option<String>,
    options: &ConnectivityOptions,
) -> Result<ConnectivityLeg, String> {
    let sink_e = resolve(ts, check.name(), "sink", sink)?;
    let lit = literal(sink_e.sort(), value, check.name(), "tie-off")?;
    let cond = when_expr(ts, check, when)?;
    let mut bad = Expr::eq(sink_e.clone(), lit).not();
    if let Some(c) = &cond {
        bad = Expr::and(vec![c.clone(), bad]);
    }
    let mut prepared = augment(ts, &sanitize(check.name()), bad, Vec::new(), None);
    prepared.detail = format!(
        "{sink} tied to {value} {}",
        match when {
            Some(w) => format!("when {w}"),
            None => "every tick".into(),
        }
    );
    let sink_name = sink.to_string();
    let cond_r = cond.clone();
    let mut leg = discharge_unbounded(ts, check, prepared, options, move |_cycle, env, _| {
        if let Some(c) = &cond_r {
            if eval_in(c, env) == 0 {
                return None;
            }
        }
        let v = eval_in(&sink_e, env);
        if v != value {
            Some(vec![(sink_name.clone(), v), ("tie-off".into(), value)])
        } else {
            None
        }
    })?;
    apply_vacuity(ts, check, &cond, options, &mut leg)?;
    Ok(leg)
}

fn check_one_hot(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    signals: &[String],
    exactly: bool,
    options: &ConnectivityOptions,
) -> Result<ConnectivityLeg, String> {
    if signals.len() < 2 {
        return Err(format!(
            "connectivity check {}: one-hot group has {} signal(s), need at least 2 (refused by name)",
            check.name(),
            signals.len()
        ));
    }
    if signals.len() > CONNECTIVITY_MAX_ONE_HOT {
        return Err(format!(
            "connectivity check {}: one-hot group of {} over cap {CONNECTIVITY_MAX_ONE_HOT} (refused by name)",
            check.name(),
            signals.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for s in signals {
        if !seen.insert(s.clone()) {
            return Err(format!(
                "connectivity check {}: one-hot signal `{s}` listed twice (refused by name)",
                check.name()
            ));
        }
    }
    let mut exprs = Vec::new();
    for s in signals {
        let e = resolve(ts, check.name(), "one-hot member", s)?;
        let b = match e.sort() {
            Sort::Bool => e,
            Sort::Bv(1) => Expr::eq(e, Expr::bv(1, 1)),
            other => {
                return Err(format!(
                    "connectivity check {}: one-hot member `{s}` has sort {}, not Bool/BitVec 1 (refused by name)",
                    check.name(),
                    sort_name(other)
                ))
            }
        };
        exprs.push(b);
    }
    let mut violations = Vec::new();
    for i in 0..exprs.len() {
        for j in (i + 1)..exprs.len() {
            violations.push(Expr::and(vec![exprs[i].clone(), exprs[j].clone()]));
        }
    }
    if exactly {
        violations.push(Expr::or(exprs.clone()).not());
    }
    let bad = Expr::or(violations);
    let mut prepared = augment(ts, &sanitize(check.name()), bad, Vec::new(), None);
    prepared.detail = format!(
        "{} of [{}] every tick",
        if exactly {
            "exactly-one"
        } else {
            "at-most-one"
        },
        signals.join(", ")
    );
    let names: Vec<String> = signals.to_vec();
    discharge_unbounded(ts, check, prepared, options, move |_cycle, env, _| {
        let vals: Vec<(String, u128)> = names
            .iter()
            .zip(exprs.iter())
            .map(|(n, e)| (n.clone(), eval_in(e, env)))
            .collect();
        let count = vals.iter().filter(|(_, v)| *v != 0).count();
        if count > 1 || (exactly && count == 0) {
            Some(vals)
        } else {
            None
        }
    })
}

fn state_var<'a>(
    ts: &'a TransitionSystem,
    check: &ConnectivityCheck,
    state: &str,
) -> Result<&'a Var, String> {
    ts.state
        .iter()
        .find(|v| v.name == state)
        .ok_or_else(|| {
            format!(
                "connectivity check {}: `{state}` is not a state variable (refused by name; dead/reachable-state checks name boundary state)",
                check.name()
            )
        })
}

fn check_dead_state(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    state: &str,
    value: u128,
    options: &ConnectivityOptions,
) -> Result<ConnectivityLeg, String> {
    let var = state_var(ts, check, state)?;
    let lit = literal(var.sort, value, check.name(), "dead-state")?;
    let bad = Expr::eq(Expr::var(state, var.sort), lit);
    let mut prepared = augment(ts, &sanitize(check.name()), bad, Vec::new(), None);
    prepared.detail = format!("state {state} never equals {value}");
    let state_name = state.to_string();
    discharge_unbounded(ts, check, prepared, options, move |_cycle, env, _| {
        let v = env.get(&state_name).copied().unwrap_or(0);
        if v == value {
            Some(vec![(state_name.clone(), v)])
        } else {
            None
        }
    })
}

fn check_reachable_state(
    ts: &TransitionSystem,
    check: &ConnectivityCheck,
    state: &str,
    value: u128,
    depth: usize,
    options: &ConnectivityOptions,
) -> Result<ConnectivityLeg, String> {
    if depth == 0 || depth > 1024 {
        return Err(format!(
            "connectivity check {}: reachable-state depth {depth} outside 1..=1024 (refused by name)",
            check.name()
        ));
    }
    let var = state_var(ts, check, state)?;
    let lit = literal(var.sort, value, check.name(), "reachable-state")?;
    let mut q = Query::new();
    ts.unroll(&mut q, depth);
    let hits: Vec<Expr> = (0..=depth)
        .map(|t| Expr::eq(Expr::var(format!("{state}@{t}"), var.sort), lit.clone()))
        .collect();
    q.assert(Expr::or(hits));
    let results = options
        .solver
        .check(&q)
        .map_err(|e| format!("connectivity check {}: {e}", check.name()))?;
    let need = match options.solver.policy {
        AgreementPolicy::PairRequired => 2,
        AgreementPolicy::SingleEngine => 1,
    };
    let sat = results.iter().filter(|r| r.is_sat()).count();
    let unsat = results.iter().filter(|r| r.is_unsat()).count();
    let detail = format!("state {state} == {value} within depth {depth}");
    let verdict = if sat >= need && unsat == 0 {
        // Replay the first SAT model concretely.
        let model = results
            .iter()
            .find_map(|r| match &r.verdict {
                Verdict::Sat(m) => Some(m.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let inputs = ts.witness_inputs(&model, depth);
        let mut state_now = ts.initial_state();
        let mut witness = None;
        for cycle in 0..=depth {
            if state_now.get(state).copied().unwrap_or(0) == value {
                witness = Some(ConnectivityCounterexample {
                    cycle,
                    values: vec![(state.to_string(), value)],
                    states: vec![state_now.clone()],
                    inputs: inputs[..cycle].to_vec(),
                });
                break;
            }
            if cycle == depth {
                break;
            }
            let (_env, next, _o, legal, _v) = ts.eval_tick(&state_now, &inputs[cycle]);
            if !legal {
                break;
            }
            state_now = next;
        }
        match witness {
            Some(w) => ConnectivityVerdict::Witness(w),
            None => ConnectivityVerdict::Unknown(
                "SAT witness did not replay to the named state value (not counted as witnessed)"
                    .into(),
            ),
        }
    } else if unsat >= need && sat == 0 {
        ConnectivityVerdict::NoWitnessWithinBound { depth }
    } else {
        ConnectivityVerdict::Unknown(format!(
            "bounded discharge inconclusive under the agreement policy ({sat} SAT / {unsat} UNSAT leg(s))"
        ))
    };
    Ok(ConnectivityLeg {
        name: check.name().into(),
        kind: check.kind(),
        verdict,
        detail,
        results,
    })
}

/// Run connectivity checks over a transition system.
/// `check_connectivity` reads the solver configuration
/// from the environment; `_with` takes it explicitly.
pub fn check_connectivity(
    ts: &TransitionSystem,
    checks: &[ConnectivityCheck],
) -> Result<ConnectivityReport, String> {
    let mut options = ConnectivityOptions::default();
    options.solver = SolverConfig::from_env()?;
    check_connectivity_with(ts, checks, &options)
}

pub fn check_connectivity_with(
    ts: &TransitionSystem,
    checks: &[ConnectivityCheck],
    options: &ConnectivityOptions,
) -> Result<ConnectivityReport, String> {
    if checks.is_empty() {
        return Err(
            "connectivity: no checks supplied (refused by name; an empty check list signs off nothing)"
                .into(),
        );
    }
    let mut seen = BTreeSet::new();
    for c in checks {
        if c.name().trim().is_empty() {
            return Err("connectivity: check with empty name (refused by name)".into());
        }
        if !seen.insert(c.name().to_string()) {
            return Err(format!(
                "connectivity: duplicate check name `{}` (refused by name)",
                c.name()
            ));
        }
    }
    let mut legs = Vec::new();
    for check in checks {
        let leg = match check {
            ConnectivityCheck::Connected {
                sink,
                source,
                delay,
                invert,
                when,
                ..
            } => check_connected(ts, check, sink, source, *delay, *invert, when, options)?,
            ConnectivityCheck::TieOff {
                sink, value, when, ..
            } => check_tie_off(ts, check, sink, *value, when, options)?,
            ConnectivityCheck::OneHot {
                signals, exactly, ..
            } => check_one_hot(ts, check, signals, *exactly, options)?,
            ConnectivityCheck::DeadState { state, value, .. } => {
                check_dead_state(ts, check, state, *value, options)?
            }
            ConnectivityCheck::ReachableState {
                state,
                value,
                depth,
                ..
            } => check_reachable_state(ts, check, state, *value, *depth, options)?,
        };
        legs.push(leg);
    }
    Ok(ConnectivityReport {
        name: ts.name.clone(),
        legs,
        assumptions: ts.assumptions.clone(),
        solver_description: options.solver.describe(),
    })
}
