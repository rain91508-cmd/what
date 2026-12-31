//! Throughput bound proof (2026-12-30).
//!
//! Latency (`protocol::latency_bound`) bounds one
//! request's wait; throughput bounds the *rate*: in
//! every window of `window` consecutive cycles in which
//! demand holds throughout, the event (grant, transfer,
//! completion) fires at least `count` times
//! (`AtLeast`, the sustained-service guarantee: at
//! least 1 completion every 4 cycles while work is
//! pending is `count = 1, window = 4`), or at most
//! `count` times (`AtMost`, the bandwidth cap: no
//! burst above the rate in any window). A window bound
//! is stronger than a long-run average: it bounds
//! burst and starvation at the window scale, and the
//! sustained rate it certifies is `count / window`
//! events per cycle.
//!
//! Routes, mirroring the standing verdict discipline:
//! - `prove_throughput`: unbounded (all lengths). A
//!   bounded witness search first (depth `window + 16`
//!   by default) refutes most violations and witnesses
//!   most demand windows in two solver legs; only a
//!   bound with no bounded witness goes to IC3. The
//!   violating window is a finite formula over the last
//!   `window` cycles, so a history-monitor augmentation
//!   (`crate::history_monitor`) latches it into state
//!   and IC3 discharges the latch unreachable
//!   (pair-required final verification) or returns a
//!   counterexample prefix, replayed concretely on the
//!   original system with the violating window named
//!   (start/end cycles and the event cycles inside).
//! - `check_throughput_bmc`: bounded unroll to `depth`
//!   cycles, pair-required; a SAT witness replays to
//!   the same named window. Bounded only, never folded
//!   into the unbounded verdict.
//! - `ThroughputBound::trace_violation`: the concrete
//!   window predicate over per-cycle environment rows,
//!   the differential oracle for both solver routes.
//!
//! Vacuity is checked, not assumed away: a lower bound
//! over a demand that never holds for a whole window
//! proves nothing about service. When the main verdict
//! is proven, a second discharge asks whether a
//! demand-complete window is reachable at all (under
//! the same assumptions); proven unreachable reports
//! `Vacuous` (signoff: Unknown, never Proven), a
//! reachable window is named in the notes, and an
//! Unknown vacuity leg is named as such. A
//! counterexample is its own non-vacuity witness.
//!
//! Assumptions are `assume`/`restrict` statements,
//! named in the report; covers are named as ignored;
//! assert/expect statements refuse by name (they are
//! obligations, not environment). Boundaries, named:
//! the event is a one-tick Bool expression (a
//! multi-beat transfer counts once per cycle it
//! fires; wider beats are separate events or a wider
//! window), `window` is capped at 128 like every
//! other window in the crate, trivial bounds
//! (`count = 0` at-least, `count >= window` at-most,
//! `count > window` at-least for a Bool event) refuse
//! by name instead of proving vacuously, and
//! spec-application / quantified / datatype event or
//! demand expressions refuse by name. Long-run
//! average-rate (liminf) statements are not this
//! route: a window bound at the scale of interest is
//! the checkable form, and fairness-shaped averages
//! belong to ranking/Büchi.

use crate::history_monitor::{augment, compile_attempt, CompiledAttempt, MonitorEvent};
use crate::ic3::{prove_safety_ic3_with, Ic3Options, Ic3Report, Ic3Verdict};
use crate::prop::{NamedProp, Prop, PropKind};
use crate::smt::{Expr, Query, SolverResult, Sort};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::TransitionSystem;
use crate::vacuity::{history_need, unwrap_always};
use std::collections::{BTreeMap, BTreeSet};

/// Window cap, aligned with the crate's other window
/// caps (SVA window, latency bound, BMC depth).
pub const THROUGHPUT_WINDOW_CAP: u32 = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThroughputKind {
    /// At least `count` events in every
    /// demand-complete window (sustained service).
    AtLeast,
    /// At most `count` events in every
    /// demand-complete window (bandwidth cap). With no
    /// demand, every window counts.
    AtMost,
}

impl ThroughputKind {
    pub fn name(&self) -> &'static str {
        match self {
            ThroughputKind::AtLeast => "at-least",
            ThroughputKind::AtMost => "at-most",
        }
    }
}

/// One throughput bound: a one-tick Bool `event`
/// expression, an optional one-tick Bool `demand`
/// expression that must hold on every cycle of the
/// window for the bound to apply, and the
/// `count`-per-`window` rate.
#[derive(Clone, Debug)]
pub struct ThroughputBound {
    pub name: String,
    pub event: Expr,
    pub demand: Option<Expr>,
    pub kind: ThroughputKind,
    pub count: u32,
    pub window: u32,
}

impl ThroughputBound {
    pub fn at_least(
        name: &str,
        event: Expr,
        demand: Option<Expr>,
        count: u32,
        window: u32,
    ) -> ThroughputBound {
        ThroughputBound {
            name: name.to_string(),
            event,
            demand,
            kind: ThroughputKind::AtLeast,
            count,
            window,
        }
    }
    pub fn at_most(
        name: &str,
        event: Expr,
        demand: Option<Expr>,
        count: u32,
        window: u32,
    ) -> ThroughputBound {
        ThroughputBound {
            name: name.to_string(),
            event,
            demand,
            kind: ThroughputKind::AtMost,
            count,
            window,
        }
    }
    /// At-least bound over census leaf / output / Bool
    /// state / Bool input names (see
    /// [`throughput_leaf`]).
    pub fn at_least_leaf(
        ts: &TransitionSystem,
        name: &str,
        event: &str,
        demand: Option<&str>,
        count: u32,
        window: u32,
    ) -> Result<ThroughputBound, String> {
        Ok(ThroughputBound::at_least(
            name,
            throughput_leaf(ts, event)?,
            demand.map(|d| throughput_leaf(ts, d)).transpose()?,
            count,
            window,
        ))
    }
    /// At-most bound over census names.
    pub fn at_most_leaf(
        ts: &TransitionSystem,
        name: &str,
        event: &str,
        demand: Option<&str>,
        count: u32,
        window: u32,
    ) -> Result<ThroughputBound, String> {
        Ok(ThroughputBound::at_most(
            name,
            throughput_leaf(ts, event)?,
            demand.map(|d| throughput_leaf(ts, d)).transpose()?,
            count,
            window,
        ))
    }

    pub fn describe(&self) -> String {
        let demand = if self.demand.is_some() {
            " with demand held throughout"
        } else {
            ""
        };
        format!(
            "{} {} event(s) in every {}-cycle window{} (rate {}/{})",
            self.kind.name(),
            self.count,
            self.window,
            demand,
            self.count,
            self.window
        )
    }

    /// Shape + census validation against `ts`. Every
    /// refusal names the construct.
    pub fn validate(&self, ts: &TransitionSystem) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("throughput: bound name is empty (refused by name)".into());
        }
        if self.window == 0 || self.window > THROUGHPUT_WINDOW_CAP {
            return Err(format!(
                "throughput {}: window {} outside 1..={} (refused by name)",
                self.name, self.window, THROUGHPUT_WINDOW_CAP
            ));
        }
        match self.kind {
            ThroughputKind::AtLeast if self.count == 0 => {
                return Err(format!(
                    "throughput {}: at-least count 0 is trivially true (refused by name; a service guarantee counts at least 1)",
                    self.name
                ));
            }
            ThroughputKind::AtLeast if self.count > self.window => {
                return Err(format!(
                    "throughput {}: at-least count {} exceeds window {} for a Bool event (refused by name; at most one event fires per cycle -- widen the window or split the event)",
                    self.name, self.count, self.window
                ));
            }
            ThroughputKind::AtMost if self.count >= self.window => {
                return Err(format!(
                    "throughput {}: at-most count {} in a {}-cycle window is trivially true for a Bool event (refused by name)",
                    self.name, self.count, self.window
                ));
            }
            _ => {}
        }
        validate_one_tick(ts, &self.event, &format!("throughput {}: event", self.name))?;
        if let Some(demand) = &self.demand {
            validate_one_tick(ts, demand, &format!("throughput {}: demand", self.name))?;
        }
        Ok(())
    }

    fn at_offset(e: &Expr, k: usize) -> Expr {
        e.rename(&|n: &str| format!("{n}@{k}"))
    }

    /// Demand held on every cycle of the window
    /// starting at cycle 0 (`name@k` variables,
    /// `k < window`); `true` with no demand.
    pub fn demand_window_expr(&self) -> Expr {
        match &self.demand {
            None => Expr::Bool(true),
            Some(demand) => Expr::and(
                (0..self.window as usize)
                    .map(|k| Self::at_offset(demand, k))
                    .collect(),
            ),
        }
    }

    /// The violating-window formula over `name@k`
    /// variables (`k < window`): demand complete and
    /// the event count on the wrong side of the bound.
    pub fn violation_expr(&self) -> Expr {
        let mut sum = Expr::int(0);
        for k in 0..self.window as usize {
            sum = Expr::add(
                sum,
                Expr::ite(Self::at_offset(&self.event, k), Expr::int(1), Expr::int(0)),
            );
        }
        let count_bad = match self.kind {
            ThroughputKind::AtLeast => Expr::slt(sum, Expr::int(self.count as i128)),
            ThroughputKind::AtMost => Expr::sgt(sum, Expr::int(self.count as i128)),
        };
        Expr::and(vec![self.demand_window_expr(), count_bad])
    }

    fn row_value(e: &Expr, row: &BTreeMap<String, u128>) -> bool {
        // Missing variables read 0, the `eval_tick`
        // convention; never panic on a sparse row.
        let mut free = BTreeMap::new();
        e.free_vars(&mut free);
        if free.keys().all(|n| row.contains_key(n)) {
            return e.eval(row) != 0;
        }
        let mut filled = row.clone();
        for n in free.keys() {
            filled.entry(n.clone()).or_insert(0);
        }
        e.eval(&filled) != 0
    }

    fn window_at(&self, rows: &[BTreeMap<String, u128>], start: usize) -> Option<ThroughputWindow> {
        let w = self.window as usize;
        if start + w > rows.len() {
            return None;
        }
        if let Some(demand) = &self.demand {
            if !(start..start + w).all(|t| Self::row_value(demand, &rows[t])) {
                return None;
            }
        }
        let event_cycles: Vec<usize> = (start..start + w)
            .filter(|&t| Self::row_value(&self.event, &rows[t]))
            .collect();
        Some(ThroughputWindow {
            start,
            end: start + w - 1,
            count: event_cycles.len(),
            event_cycles,
        })
    }

    /// First demand-complete window in concrete
    /// per-cycle environment rows, if any. The
    /// non-vacuity witness shape.
    pub fn trace_demand_window(
        &self,
        rows: &[BTreeMap<String, u128>],
    ) -> Option<ThroughputWindow> {
        let w = self.window as usize;
        if rows.len() < w {
            return None;
        }
        (0..=rows.len() - w).find_map(|start| self.window_at(rows, start))
    }

    /// First violating window in concrete per-cycle
    /// environment rows, if any: demand complete and
    /// the event count breaks the bound. This is the
    /// concrete predicate both solver routes replay
    /// against.
    pub fn trace_violation(&self, rows: &[BTreeMap<String, u128>]) -> Option<ThroughputWindow> {
        let w = self.window as usize;
        if rows.len() < w {
            return None;
        }
        (0..=rows.len() - w).find_map(|start| {
            let win = self.window_at(rows, start)?;
            let bad = match self.kind {
                ThroughputKind::AtLeast => (win.count as u32) < self.count,
                ThroughputKind::AtMost => (win.count as u32) > self.count,
            };
            bad.then_some(win)
        })
    }
}

/// Resolve a census name to its one-tick Bool
/// expression: a property leaf, an output, a Bool
/// state variable, or a Bool input. A name resolving
/// to more than one of those refuses by name
/// (ambiguous), as does a non-Bool state/input (spell
/// the comparison as an `Expr` instead) and an
/// unknown name.
pub fn throughput_leaf(ts: &TransitionSystem, name: &str) -> Result<Expr, String> {
    let mut candidates: Vec<(&'static str, Expr)> = Vec::new();
    if let Some(e) = ts.leaves.get(name) {
        candidates.push(("leaf", e.clone()));
    }
    if let Some((_, e)) = ts.outputs.iter().find(|(n, _)| n == name) {
        candidates.push(("output", e.clone()));
    }
    for (kind, vars) in [("state", &ts.state), ("input", &ts.inputs)] {
        if let Some(v) = vars.iter().find(|v| v.name == name) {
            if v.sort != Sort::Bool {
                return Err(format!(
                    "throughput: {kind} `{name}` of {} is not Bool-sorted (refused by name; spell the event comparison as an Expr)",
                    ts.name
                ));
            }
            candidates.push((kind, Expr::bool_var(name)));
        }
    }
    match candidates.len() {
        0 => Err(format!(
            "throughput: `{name}` is not a leaf, output, state, or input of {} (refused by name)",
            ts.name
        )),
        1 => Ok(candidates.pop().unwrap().1),
        _ => Err(format!(
            "throughput: `{name}` of {} is ambiguous ({}) (refused by name; build the Expr from the intended source)",
            ts.name,
            candidates
                .iter()
                .map(|(k, _)| *k)
                .collect::<Vec<_>>()
                .join(" + ")
        )),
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

fn validate_one_tick(ts: &TransitionSystem, e: &Expr, what: &str) -> Result<(), String> {
    if e.sort() != Sort::Bool {
        return Err(format!(
            "{what} is not Bool-sorted (refused by name; the event/demand is a one-tick Bool expression)"
        ));
    }
    if let Some(kind) = unsupported(e) {
        return Err(format!(
            "{what} contains a {kind} (refused by name; no definition rides on throughput queries)"
        ));
    }
    let mut census: BTreeMap<String, Sort> = BTreeMap::new();
    for v in ts.state.iter().chain(ts.inputs.iter()) {
        census.insert(v.name.clone(), v.sort);
    }
    for a in &ts.step {
        census.entry(a.target.clone()).or_insert(a.sort);
    }
    let mut free = BTreeMap::new();
    e.free_vars(&mut free);
    for (name, sort) in &free {
        match census.get(name) {
            None => {
                return Err(format!(
                    "{what} reads `{name}`, which is not state/input/step of {} (refused by name)",
                    ts.name
                ));
            }
            Some(declared) if declared != sort => {
                return Err(format!(
                    "{what} reads `{name}` at sort {sort:?}, declared sort is {declared:?} (refused by name)"
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// One demand-complete window in a concrete trace:
/// cycles `start..=end`, the event cycles inside it,
/// and their count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThroughputWindow {
    pub start: usize,
    pub end: usize,
    pub event_cycles: Vec<usize>,
    pub count: usize,
}

impl ThroughputWindow {
    pub fn summary(&self) -> String {
        format!(
            "window cycles {}..={}: {} event(s) at {:?}",
            self.start, self.end, self.count, self.event_cycles
        )
    }
}

/// A replay-verified violating trace: the violating
/// window plus the input rows and boundary states
/// (state before each tick, plus the final state)
/// that produce it on the original system.
#[derive(Clone, Debug)]
pub struct ThroughputCounterexample {
    pub window: ThroughputWindow,
    pub inputs: Vec<BTreeMap<String, u128>>,
    pub states: Vec<BTreeMap<String, u128>>,
}

impl ThroughputCounterexample {
    pub fn summary(&self) -> String {
        format!(
            "counterexample: violating {} over {} tick(s)",
            self.window.summary(),
            self.inputs.len()
        )
    }
}

/// Throughput discharge options. `ic3` carries the
/// caps, predicates, and solver policy for the
/// unbounded route; its solver configuration also
/// discharges the bounded route. Assumptions are
/// `assume`/`restrict` statements (covers named as
/// ignored, assert/expect refused by name).
#[derive(Clone, Debug)]
pub struct ThroughputOptions {
    pub assumptions: Vec<NamedProp>,
    pub ic3: Ic3Options,
    /// Discharge the demand-window reachability leg
    /// behind a proven verdict (default on). Off
    /// reports the proof with vacuity named as
    /// unchecked, never as non-vacuous.
    pub check_vacuity: bool,
    /// Bounded witness-search depth before the IC3
    /// legs (violation counterexample, demand-window
    /// witness). 0 = `window + 16` capped at 128.
    /// A bounded witness is exact (replayed); no
    /// witness within the depth proves nothing and
    /// the IC3 leg decides.
    pub witness_depth: usize,
}

impl Default for ThroughputOptions {
    fn default() -> Self {
        ThroughputOptions {
            assumptions: Vec::new(),
            ic3: Ic3Options::default(),
            check_vacuity: true,
            witness_depth: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ThroughputVerdict {
    /// No violating window at any cycle (IC3-proven),
    /// and a demand-complete window is reachable (or
    /// vacuity checking was explicitly off / its leg
    /// Unknown, both named in the notes).
    Proven,
    /// The bound holds, but no demand-complete window
    /// is reachable under the assumptions: the proof
    /// is over no windows and certifies no service.
    Vacuous,
    /// Replay-verified violating window.
    Counterexample(ThroughputCounterexample),
    /// IC3 cap / solver Unknown / replay failure,
    /// reason named. Never a proof.
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct ThroughputReport {
    pub name: String,
    pub description: String,
    pub kind: ThroughputKind,
    pub count: u32,
    pub window: u32,
    pub verdict: ThroughputVerdict,
    /// `Some(true)` demand window proven unreachable,
    /// `Some(false)` reachable (or a counterexample
    /// witnesses one), `None` unchecked / Unknown.
    pub vacuous: Option<bool>,
    /// Named assumptions the verdict is modulo: the
    /// assumption statements plus the transition
    /// system's own named assumptions.
    pub assumptions: Vec<String>,
    pub ignored_covers: Vec<String>,
    pub notes: Vec<String>,
    /// Final-verification solver legs behind the
    /// verdict (empty for a pure counterexample).
    pub results: Vec<SolverResult>,
    pub solver_description: String,
}

impl ThroughputReport {
    pub fn proven(&self) -> bool {
        matches!(self.verdict, ThroughputVerdict::Proven)
    }
    pub fn summary(&self) -> String {
        let head = match &self.verdict {
            ThroughputVerdict::Proven => format!("throughput proven: {}", self.description),
            ThroughputVerdict::Vacuous => format!(
                "throughput vacuous: {} -- no demand-complete window is reachable under the assumptions, so no service is certified",
                self.description
            ),
            ThroughputVerdict::Counterexample(cex) => {
                format!("throughput violated: {}; {}", self.description, cex.summary())
            }
            ThroughputVerdict::Unknown(why) => {
                format!("throughput unknown: {}; {why}", self.description)
            }
        };
        format!("{head}; {}", self.solver_description)
    }
}

#[derive(Clone, Debug)]
pub enum ThroughputBmcVerdict {
    /// No violating window within the depth
    /// (pair-required UNSAT), demand window reachable
    /// within the depth (or vacuity off/Unknown, named).
    NoViolationWithinBound,
    /// No violating window and no demand-complete
    /// window within the depth under the assumptions.
    VacuousWithinBound,
    Counterexample(ThroughputCounterexample),
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct ThroughputBmcReport {
    pub name: String,
    pub description: String,
    pub kind: ThroughputKind,
    pub count: u32,
    pub window: u32,
    pub depth: usize,
    pub verdict: ThroughputBmcVerdict,
    pub vacuous: Option<bool>,
    pub assumptions: Vec<String>,
    pub ignored_covers: Vec<String>,
    pub notes: Vec<String>,
    pub results: Vec<SolverResult>,
    pub solver_description: String,
}

impl ThroughputBmcReport {
    pub fn summary(&self) -> String {
        let head = match &self.verdict {
            ThroughputBmcVerdict::NoViolationWithinBound => format!(
                "throughput bounded-clean: {} within {} cycle(s)",
                self.description, self.depth
            ),
            ThroughputBmcVerdict::VacuousWithinBound => format!(
                "throughput vacuous within bound: {} -- no demand-complete window within {} cycle(s) under the assumptions",
                self.description, self.depth
            ),
            ThroughputBmcVerdict::Counterexample(cex) => {
                format!("throughput violated: {}; {}", self.description, cex.summary())
            }
            ThroughputBmcVerdict::Unknown(why) => {
                format!("throughput unknown: {}; {why}", self.description)
            }
        };
        format!("{head}; {}", self.solver_description)
    }
}

struct SplitAssumptions {
    props: Vec<(String, Prop)>,
    ignored_covers: Vec<String>,
}

fn split_assumptions(props: &[NamedProp]) -> Result<SplitAssumptions, String> {
    let mut out = SplitAssumptions {
        props: Vec::new(),
        ignored_covers: Vec::new(),
    };
    let mut seen = BTreeSet::new();
    for p in props {
        p.validate_form()?;
        let name = p.name.clone().unwrap_or_else(|| p.kind.name().to_string());
        match p.kind {
            PropKind::Assume | PropKind::Restrict => {
                if !seen.insert(name.clone()) {
                    return Err(format!(
                        "throughput: duplicate assumption name {name} (refused by name)"
                    ));
                }
                out.props.push((name, unwrap_always(&p.prop)));
            }
            PropKind::Cover => out.ignored_covers.push(name),
            PropKind::Assert | PropKind::Expect => {
                return Err(format!(
                    "throughput: statement {name} is an {} (refused by name; throughput options carry environment assumptions only -- discharge assertions on their own route)",
                    p.kind.name()
                ));
            }
        }
    }
    Ok(out)
}

fn report_assumptions(ts: &TransitionSystem, split: &SplitAssumptions) -> Vec<String> {
    let mut out: Vec<String> = split.props.iter().map(|(n, _)| n.clone()).collect();
    for a in &ts.assumptions {
        if !out.contains(a) {
            out.push(a.clone());
        }
    }
    out
}

fn ic3_results(report: &Ic3Report) -> Vec<SolverResult> {
    report
        .final_obligations
        .iter()
        .flat_map(|o| o.results.iter().cloned())
        .collect()
}

/// Simulate `inputs` on the original system; every
/// tick must be legal. Returns (states, env rows).
fn simulate(
    ts: &TransitionSystem,
    inputs: &[BTreeMap<String, u128>],
) -> Option<(Vec<BTreeMap<String, u128>>, Vec<BTreeMap<String, u128>>)> {
    let mut state = ts.initial_state();
    let mut states = vec![state.clone()];
    let mut rows = Vec::new();
    for input in inputs {
        let (env, next, _outputs, legal, _violated) = ts.eval_tick(&state, input);
        if !legal {
            return None;
        }
        rows.push(env);
        state = next;
        states.push(state.clone());
    }
    Some((states, rows))
}

fn replay_violation(
    ts: &TransitionSystem,
    bound: &ThroughputBound,
    inputs: &[BTreeMap<String, u128>],
) -> Option<ThroughputCounterexample> {
    let (states, rows) = simulate(ts, inputs)?;
    let window = bound.trace_violation(&rows)?;
    Some(ThroughputCounterexample {
        window,
        inputs: inputs.to_vec(),
        states,
    })
}

fn replay_demand_window(
    ts: &TransitionSystem,
    bound: &ThroughputBound,
    inputs: &[BTreeMap<String, u128>],
) -> Option<ThroughputWindow> {
    let (_states, rows) = simulate(ts, inputs)?;
    bound.trace_demand_window(&rows)
}

/// Monitored latch query for one window formula
/// (violation or demand-complete): assumptions as
/// tick constraints, the formula as a latched event
/// ending at cycle `window - 1`.
fn monitored(
    ts: &TransitionSystem,
    bound: &ThroughputBound,
    split: &SplitAssumptions,
    formula: Expr,
) -> Result<(TransitionSystem, Expr), String> {
    let mut assumptions = Vec::new();
    for (name, prop) in &split.props {
        assumptions.push(compile_attempt(
            ts,
            prop,
            false,
            &format!("throughput: assumption {name}"),
        )?);
    }
    let attempt = CompiledAttempt {
        expr: formula,
        end: (bound.window - 1) as usize,
    };
    let monitored = augment(ts, &assumptions, &[MonitorEvent::Attempt(attempt)], "throughput")?;
    let bad = Expr::bool_var(monitored.latches[0].clone());
    Ok((monitored.ts, bad))
}

fn witness_depth(bound: &ThroughputBound, options: &ThroughputOptions) -> Result<usize, String> {
    if options.witness_depth == 0 {
        Ok(((bound.window as usize) + 16).min(THROUGHPUT_WINDOW_CAP as usize))
    } else if options.witness_depth < bound.window as usize
        || options.witness_depth > THROUGHPUT_WINDOW_CAP as usize
    {
        Err(format!(
            "throughput {}: witness_depth {} outside {}..={} (refused by name; 0 selects window + 16)",
            bound.name, options.witness_depth, bound.window, THROUGHPUT_WINDOW_CAP
        ))
    } else {
        Ok(options.witness_depth)
    }
}

fn bounded_assumption_exprs(
    ts: &TransitionSystem,
    split: &SplitAssumptions,
    depth: usize,
) -> Result<Vec<Expr>, String> {
    let mut out = Vec::new();
    for (name, prop) in &split.props {
        let w = prop.window().ok_or_else(|| {
            format!(
                "throughput: assumption {name} is liveness / has no finite SMT window (refused by name; bounded assumptions only on the BMC route)"
            )
        })? as usize;
        let first = history_need(prop);
        if first + w >= depth {
            return Err(format!(
                "throughput: assumption {name} (history {first}, window {w}) leaves no attempt in depth {depth} (refused by name; increase depth)"
            ));
        }
        for t in first..depth - w {
            out.push(prop.compile_at(ts, t, depth)?);
        }
    }
    Ok(out)
}

/// Discharge `formula` (over `name@k`, `k < window`)
/// at some window start inside a `depth`-cycle unroll,
/// under the assumptions. Shared by the BMC route and
/// the bounded witness searches.
fn bounded_discharge(
    ts: &TransitionSystem,
    bound: &ThroughputBound,
    split: &SplitAssumptions,
    formula: &Expr,
    depth: usize,
    solver: &SolverConfig,
) -> Result<Vec<SolverResult>, String> {
    let assumption_exprs = bounded_assumption_exprs(ts, split, depth)?;
    let shifted = |start: usize| -> Expr {
        formula.rename(&|n: &str| match n.rsplit_once('@') {
            Some((base, k)) if !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) => {
                format!("{}@{}", base, k.parse::<usize>().unwrap() + start)
            }
            _ => n.to_string(),
        })
    };
    let mut q = Query::new();
    ts.unroll(&mut q, depth);
    for e in &assumption_exprs {
        q.assert(e.clone());
    }
    q.assert(Expr::or(
        (0..=depth - bound.window as usize).map(shifted).collect(),
    ));
    solver.check(&q)
}

/// Prove a throughput bound over all lengths, solver
/// configuration from the environment.
pub fn prove_throughput(
    ts: &TransitionSystem,
    bound: &ThroughputBound,
) -> Result<ThroughputReport, String> {
    let mut options = ThroughputOptions::default();
    options.ic3.solver = SolverConfig::from_env()?;
    prove_throughput_with(ts, bound, &options)
}

/// [`prove_throughput`] with explicit options
/// (assumptions, IC3 caps/predicates/solver policy,
/// vacuity leg).
pub fn prove_throughput_with(
    ts: &TransitionSystem,
    bound: &ThroughputBound,
    options: &ThroughputOptions,
) -> Result<ThroughputReport, String> {
    bound.validate(ts)?;
    let split = split_assumptions(&options.assumptions)?;
    let depth = witness_depth(bound, options)?;
    let mut notes = Vec::new();
    let mut results = Vec::new();

    // Bounded witness search first: a replayed
    // violating window refutes the bound exactly, in
    // two solver legs instead of an IC3 search. No
    // witness within the depth proves nothing; the
    // IC3 leg below decides.
    match bounded_discharge(
        ts,
        bound,
        &split,
        &bound.violation_expr(),
        depth,
        &options.ic3.solver,
    ) {
        Ok(legs) => {
            notes.push(format!(
                "bounded witness search within {depth} cycle(s): {}",
                legs_summary(&legs)
            ));
            if counted(&options.ic3.solver, &legs) == Some(true) {
                let model = legs
                    .iter()
                    .find_map(|r| r.model())
                    .cloned()
                    .unwrap_or_default();
                let inputs = ts.witness_inputs(&model, depth);
                if let Some(replayed) = replay_violation(ts, bound, &inputs) {
                    notes.push(
                        "bounded witness replayed; IC3 leg not run".into(),
                    );
                    return Ok(ThroughputReport {
                        name: bound.name.clone(),
                        description: bound.describe(),
                        kind: bound.kind,
                        count: bound.count,
                        window: bound.window,
                        verdict: ThroughputVerdict::Counterexample(replayed),
                        vacuous: Some(false),
                        assumptions: report_assumptions(ts, &split),
                        ignored_covers: split.ignored_covers,
                        notes,
                        results: legs,
                        solver_description: options.ic3.solver.describe(),
                    });
                }
                notes.push(
                    "bounded witness did not replay to a violating window (named; IC3 leg decides)"
                        .into(),
                );
            }
            results.extend(legs);
        }
        Err(e) => notes.push(format!(
            "bounded witness search refused ({e}); IC3 leg decides"
        )),
    }

    let (monitored_ts, bad) = monitored(ts, bound, &split, bound.violation_expr())?;
    let report = prove_safety_ic3_with(&monitored_ts, &bad, &options.ic3)?;
    notes.push(format!("violation latch: {}", report.summary()));
    results.extend(ic3_results(&report));
    let (verdict, vacuous) = match &report.verdict {
        Ic3Verdict::Counterexample(cex) => match replay_violation(ts, bound, &cex.inputs) {
            Some(replayed) => (ThroughputVerdict::Counterexample(replayed), Some(false)),
            None => (
                ThroughputVerdict::Unknown(
                    "IC3 counterexample did not replay to a violating window on the original system (named; never reported as a violation)"
                        .into(),
                ),
                None,
            ),
        },
        Ic3Verdict::Unknown(reason) => (
            ThroughputVerdict::Unknown(format!("violation latch discharge unknown: {reason}")),
            None,
        ),
        Ic3Verdict::Proven => {
            if !options.check_vacuity {
                notes.push(
                    "vacuity not checked (check_vacuity off): a demand that never completes a window would make this proof certify no service"
                        .into(),
                );
                (ThroughputVerdict::Proven, None)
            } else {
                // Bounded demand-window witness first;
                // only no witness within the depth goes
                // to the IC3 reachability leg, which
                // decides vacuous vs reachable later.
                let mut bounded_witness = None;
                match bounded_discharge(
                    ts,
                    bound,
                    &split,
                    &bound.demand_window_expr(),
                    depth,
                    &options.ic3.solver,
                ) {
                    Ok(legs) => {
                        notes.push(format!(
                            "bounded demand-window search within {depth} cycle(s): {}",
                            legs_summary(&legs)
                        ));
                        if counted(&options.ic3.solver, &legs) == Some(true) {
                            let model = legs
                                .iter()
                                .find_map(|r| r.model())
                                .cloned()
                                .unwrap_or_default();
                            let inputs = ts.witness_inputs(&model, depth);
                            bounded_witness = replay_demand_window(ts, bound, &inputs);
                            if bounded_witness.is_none() {
                                notes.push(
                                    "bounded demand witness did not replay (named; IC3 leg decides)"
                                        .into(),
                                );
                            }
                        }
                        results.extend(legs);
                    }
                    Err(e) => notes.push(format!(
                        "bounded demand-window search refused ({e}); IC3 leg decides"
                    )),
                }
                match bounded_witness {
                    Some(win) => {
                        notes.push(format!(
                            "non-vacuous: demand-complete {} is reachable",
                            win.summary()
                        ));
                        (ThroughputVerdict::Proven, Some(false))
                    }
                    None => {
                        let (demand_ts, demand_bad) =
                            monitored(ts, bound, &split, bound.demand_window_expr())?;
                        let demand_report =
                            prove_safety_ic3_with(&demand_ts, &demand_bad, &options.ic3)?;
                        notes.push(format!(
                            "demand-window reachability: {}",
                            demand_report.summary()
                        ));
                        results.extend(ic3_results(&demand_report));
                        match &demand_report.verdict {
                            Ic3Verdict::Counterexample(cex) => {
                                match replay_demand_window(ts, bound, &cex.inputs) {
                                    Some(win) => {
                                        notes.push(format!(
                                            "non-vacuous: demand-complete {} is reachable",
                                            win.summary()
                                        ));
                                        (ThroughputVerdict::Proven, Some(false))
                                    }
                                    None => {
                                        notes.push(
                                            "vacuity leg counterexample did not replay to a demand-complete window (named; vacuity undecided)"
                                                .into(),
                                        );
                                        (ThroughputVerdict::Proven, None)
                                    }
                                }
                            }
                            Ic3Verdict::Proven => (ThroughputVerdict::Vacuous, Some(true)),
                            Ic3Verdict::Unknown(reason) => {
                                notes.push(format!(
                                    "vacuity undecided: demand-window reachability unknown: {reason}"
                                ));
                                (ThroughputVerdict::Proven, None)
                            }
                        }
                    }
                }
            }
        }
    };
    Ok(ThroughputReport {
        name: bound.name.clone(),
        description: bound.describe(),
        kind: bound.kind,
        count: bound.count,
        window: bound.window,
        verdict,
        vacuous,
        assumptions: report_assumptions(ts, &split),
        ignored_covers: split.ignored_covers,
        notes,
        results,
        solver_description: options.ic3.solver.describe(),
    })
}

fn counted(cfg: &SolverConfig, results: &[SolverResult]) -> Option<bool> {
    let sat = results.iter().filter(|r| r.is_sat()).count();
    let unsat = results.iter().filter(|r| r.is_unsat()).count();
    let need = match cfg.policy {
        AgreementPolicy::PairRequired => 2,
        AgreementPolicy::SingleEngine => 1,
    };
    match (sat, unsat) {
        (n, 0) if n >= need => Some(true),
        (0, n) if n >= need => Some(false),
        _ => None,
    }
}

fn legs_summary(results: &[SolverResult]) -> String {
    results
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r.solver,
                if r.is_sat() {
                    "SAT"
                } else if r.is_unsat() {
                    "UNSAT"
                } else {
                    "UNKNOWN"
                }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Bounded throughput check to `depth` cycles, solver
/// configuration from the environment. The depth must
/// fit at least one whole window.
pub fn check_throughput_bmc(
    ts: &TransitionSystem,
    bound: &ThroughputBound,
    depth: usize,
) -> Result<ThroughputBmcReport, String> {
    let mut options = ThroughputOptions::default();
    options.ic3.solver = SolverConfig::from_env()?;
    check_throughput_bmc_with(ts, bound, depth, &options)
}

/// [`check_throughput_bmc`] with explicit options.
/// Assumptions compile per attempt inside the depth;
/// a liveness assumption, or one whose window leaves
/// no attempt inside the depth, refuses by name.
pub fn check_throughput_bmc_with(
    ts: &TransitionSystem,
    bound: &ThroughputBound,
    depth: usize,
    options: &ThroughputOptions,
) -> Result<ThroughputBmcReport, String> {
    bound.validate(ts)?;
    if depth < bound.window as usize {
        return Err(format!(
            "throughput {}: BMC depth {depth} fits no whole {}-cycle window (refused by name; increase depth)",
            bound.name, bound.window
        ));
    }
    if depth > THROUGHPUT_WINDOW_CAP as usize {
        return Err(format!(
            "throughput {}: BMC depth {depth} exceeds cap {} (refused by name)",
            bound.name, THROUGHPUT_WINDOW_CAP
        ));
    }
    let split = split_assumptions(&options.assumptions)?;
    let discharge = |formula: &Expr| -> Result<Vec<SolverResult>, String> {
        bounded_discharge(ts, bound, &split, formula, depth, &options.ic3.solver)
    };

    let mut notes = Vec::new();
    let violation_legs = discharge(&bound.violation_expr())?;
    notes.push(format!(
        "violation query within {depth} cycle(s): {}",
        legs_summary(&violation_legs)
    ));
    let mut results = violation_legs.clone();
    let (verdict, vacuous) = match counted(&options.ic3.solver, &violation_legs) {
        Some(true) => {
            let model = violation_legs
                .iter()
                .find_map(|r| r.model())
                .cloned()
                .unwrap_or_default();
            let inputs = ts.witness_inputs(&model, depth);
            match replay_violation(ts, bound, &inputs) {
                Some(replayed) => (
                    ThroughputBmcVerdict::Counterexample(replayed),
                    Some(false),
                ),
                None => (
                    ThroughputBmcVerdict::Unknown(
                        "BMC SAT witness did not replay to a violating window on the original system (named; never reported as a violation)"
                            .into(),
                    ),
                    None,
                ),
            }
        }
        Some(false) => {
            if !options.check_vacuity {
                notes.push(
                    "vacuity not checked (check_vacuity off): no demand-complete window within the depth would make this bounded-clean verdict certify no service"
                        .into(),
                );
                (ThroughputBmcVerdict::NoViolationWithinBound, None)
            } else {
                let demand_legs = discharge(&bound.demand_window_expr())?;
                notes.push(format!(
                    "demand-window query within {depth} cycle(s): {}",
                    legs_summary(&demand_legs)
                ));
                results.extend(demand_legs.iter().cloned());
                match counted(&options.ic3.solver, &demand_legs) {
                    Some(true) => {
                        let model = demand_legs
                            .iter()
                            .find_map(|r| r.model())
                            .cloned()
                            .unwrap_or_default();
                        let inputs = ts.witness_inputs(&model, depth);
                        match replay_demand_window(ts, bound, &inputs) {
                            Some(win) => {
                                notes.push(format!(
                                    "non-vacuous within bound: demand-complete {} is reachable",
                                    win.summary()
                                ));
                                (
                                    ThroughputBmcVerdict::NoViolationWithinBound,
                                    Some(false),
                                )
                            }
                            None => {
                                notes.push(
                                    "vacuity leg SAT witness did not replay to a demand-complete window (named; vacuity undecided)"
                                        .into(),
                                );
                                (ThroughputBmcVerdict::NoViolationWithinBound, None)
                            }
                        }
                    }
                    Some(false) => (ThroughputBmcVerdict::VacuousWithinBound, Some(true)),
                    None => {
                        notes.push(format!(
                            "vacuity undecided within bound: demand-window legs {}",
                            legs_summary(&demand_legs)
                        ));
                        (ThroughputBmcVerdict::NoViolationWithinBound, None)
                    }
                }
            }
        }
        None => (
            ThroughputBmcVerdict::Unknown(format!(
                "violation query not decided under the agreement policy: {}",
                legs_summary(&violation_legs)
            )),
            None,
        ),
    };
    Ok(ThroughputBmcReport {
        name: bound.name.clone(),
        description: bound.describe(),
        kind: bound.kind,
        count: bound.count,
        window: bound.window,
        depth,
        verdict,
        vacuous,
        assumptions: report_assumptions(ts, &split),
        ignored_covers: split.ignored_covers,
        notes,
        results,
        solver_description: options.ic3.solver.describe(),
    })
}
