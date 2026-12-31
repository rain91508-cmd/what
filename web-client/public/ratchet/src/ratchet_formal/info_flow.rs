//! Information-flow / noninterference (2026-12-28).
//!
//! Two copies of one transition system run in lockstep
//! (self-composition): public inputs are equal every cycle,
//! secret inputs and secret initial state may differ, and
//! every named observable must agree every cycle. A bounded
//! check unrolls `depth` cycles and searches for an
//! observable difference; the inductive unwinding check
//! proves one step from equal public state (observables
//! agree and public next-state agrees), which composes to
//! all lengths. Timing is observable exactly when the
//! timing signal (valid/ready/grant) is named observable.
//!
//! Classification is a census, never a default: every input
//! and state variable is secret or public (explicit public
//! lists must partition; `None` means the complement), every
//! observable resolves to exactly one output/leaf/state
//! expression, and declassification is named data -- an
//! observable difference is permitted only on cycles where
//! a named declassification condition holds in both copies.
//! Assumptions and invariants are named in the report;
//! invariants are discharged (init + step) before use, and
//! a vacuous assumption set refuses by name instead of
//! proving noninterference over no traces. Counterexamples
//! are replayed concretely on both copies before a leak is
//! reported. A one-tick taint cone (explicit vs implicit
//! through `ite` conditions) is reported alongside, as a
//! syntactic potential-flow list -- the SMT verdict decides.

use crate::smt::{Expr, Query, SolverResult, Sort};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::TransitionSystem;
use std::collections::{BTreeMap, BTreeSet};

/// Named declassification: an observable difference is
/// permitted on a cycle where `condition` (one-tick Bool
/// expression) holds in both copies. `observable: None`
/// declassifies every observable under the condition.
#[derive(Clone, Debug)]
pub struct Declassification {
    pub name: String,
    pub observable: Option<String>,
    pub condition: Expr,
}

/// Secret/public classification + observables.
#[derive(Clone, Debug, Default)]
pub struct InfoFlowPolicy {
    pub secret_inputs: Vec<String>,
    /// Explicit public inputs; `None` = complement of secret.
    /// `Some` must partition the input census exactly.
    pub public_inputs: Option<Vec<String>>,
    pub secret_state: Vec<String>,
    /// Explicit public state; `None` = complement of secret.
    pub public_state: Option<Vec<String>>,
    /// Observable names: output, leaf, or state names, or
    /// qualified `output:<n>` / `leaf:<n>` / `state:<n>`.
    pub observables: Vec<String>,
    pub declassifications: Vec<Declassification>,
}

impl InfoFlowPolicy {
    pub fn new(secret_inputs: Vec<String>, observables: Vec<String>) -> InfoFlowPolicy {
        InfoFlowPolicy {
            secret_inputs,
            observables,
            ..Default::default()
        }
    }
    pub fn with_secret_state(mut self, secret_state: Vec<String>) -> InfoFlowPolicy {
        self.secret_state = secret_state;
        self
    }
}

#[derive(Clone, Debug)]
pub struct InfoFlowOptions {
    /// Bounded unroll depth (1..=128). Ignored by the
    /// inductive step check.
    pub depth: usize,
    pub solver: SolverConfig,
    /// Named one-tick Bool assumptions, asserted on both
    /// copies every cycle, named in the report.
    pub assumptions: Vec<(String, Expr)>,
    /// Candidate state invariant: discharged (init + step,
    /// pair-required) before use, never assumed silently.
    /// Asserted on both copies; it also restricts the
    /// initial secret state to invariant states, named in
    /// the report notes.
    pub invariant: Option<Expr>,
    /// Also use the encoder auto-invariant (same discharge).
    pub use_auto_invariant: bool,
}

impl Default for InfoFlowOptions {
    fn default() -> Self {
        InfoFlowOptions {
            depth: 8,
            solver: SolverConfig::default_pair(),
            assumptions: Vec::new(),
            invariant: None,
            use_auto_invariant: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InfoFlowVerdict {
    /// No leak within the bounded depth (pair-required UNSAT).
    ProvenBounded,
    /// Unwinding step proven: noninterference all lengths,
    /// modulo the named assumptions/declassifications.
    ProvenInductive,
    /// Replay-verified observable difference.
    Leak,
    /// Solver Unknown / invariant not discharged.
    Unknown,
}

#[derive(Clone, Debug)]
pub struct InfoFlowLeg {
    pub name: String,
    pub results: Vec<SolverResult>,
    /// Counted verdict: Some(true)=SAT, Some(false)=UNSAT.
    pub agreed: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct InfoFlowCounterexample {
    pub cycle: usize,
    /// Observable that differed, or `next:<state>` for a
    /// public next-state difference in the step check.
    pub observable: String,
    pub a_value: u128,
    pub b_value: u128,
    pub a_inputs: Vec<BTreeMap<String, u128>>,
    pub b_inputs: Vec<BTreeMap<String, u128>>,
    pub a_initial_state: BTreeMap<String, u128>,
    pub b_initial_state: BTreeMap<String, u128>,
    pub replay_verified: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaintKind {
    Explicit,
    /// Reaches the sink only through an `ite` condition
    /// (control/implicit flow).
    Implicit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaintFlow {
    pub source: String,
    pub sink: String,
    pub kind: TaintKind,
}

#[derive(Clone, Debug)]
pub struct InfoFlowReport {
    pub verdict: InfoFlowVerdict,
    pub depth: Option<usize>,
    pub legs: Vec<InfoFlowLeg>,
    pub counterexample: Option<InfoFlowCounterexample>,
    pub taint: Vec<TaintFlow>,
    pub assumptions: Vec<String>,
    pub declassifications: Vec<String>,
    pub notes: Vec<String>,
    pub solver: String,
}

impl InfoFlowReport {
    pub fn proven(&self) -> bool {
        matches!(
            self.verdict,
            InfoFlowVerdict::ProvenBounded | InfoFlowVerdict::ProvenInductive
        )
    }
    pub fn summary(&self) -> String {
        let mut s = match self.verdict {
            InfoFlowVerdict::ProvenBounded => format!(
                "info-flow: noninterference proven within depth {}",
                self.depth.unwrap_or(0)
            ),
            InfoFlowVerdict::ProvenInductive => {
                "info-flow: noninterference proven (unwinding step, all lengths)".to_string()
            }
            InfoFlowVerdict::Leak => match &self.counterexample {
                Some(c) => format!(
                    "info-flow: LEAK of {} at cycle {} (a={} b={}, replay-verified={})",
                    c.observable, c.cycle, c.a_value, c.b_value, c.replay_verified
                ),
                None => "info-flow: LEAK".to_string(),
            },
            InfoFlowVerdict::Unknown => "info-flow: unknown".to_string(),
        };
        if !self.assumptions.is_empty() {
            s.push_str(&format!(
                " modulo assumptions [{}]",
                self.assumptions.join(", ")
            ));
        }
        if !self.declassifications.is_empty() {
            s.push_str(&format!(
                " with declassification [{}]",
                self.declassifications.join(", ")
            ));
        }
        s.push_str(&format!("; {}", self.solver));
        s
    }
}

// ---------- validation ----------

struct Resolved {
    public_inputs: Vec<String>,
    public_state: Vec<String>,
    observables: Vec<(String, Expr)>,
}

fn dup_check(names: &[String], what: &str) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for n in names {
        if !seen.insert(n.clone()) {
            return Err(format!(
                "info-flow: duplicate {what} `{n}` (refused by name)"
            ));
        }
    }
    Ok(())
}

fn partition(
    census: &[String],
    secret: &[String],
    public: &Option<Vec<String>>,
    what: &str,
) -> Result<Vec<String>, String> {
    dup_check(secret, &format!("secret {what}"))?;
    for n in secret {
        if !census.contains(n) {
            return Err(format!(
                "info-flow: secret {what} `{n}` is not a {what} of the design (refused by name)"
            ));
        }
    }
    match public {
        None => Ok(census
            .iter()
            .filter(|n| !secret.contains(n))
            .cloned()
            .collect()),
        Some(public) => {
            dup_check(public, &format!("public {what}"))?;
            for n in public {
                if !census.contains(n) {
                    return Err(format!(
                        "info-flow: public {what} `{n}` is not a {what} of the design (refused by name)"
                    ));
                }
                if secret.contains(n) {
                    return Err(format!(
                        "info-flow: {what} `{n}` classified both secret and public (refused by name)"
                    ));
                }
            }
            for n in census {
                if !secret.contains(n) && !public.contains(n) {
                    return Err(format!(
                        "info-flow: {what} `{n}` unclassified (secret/public lists must partition the census; refused by name)"
                    ));
                }
            }
            Ok(public.clone())
        }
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

fn tick_vars(ts: &TransitionSystem) -> BTreeMap<String, Sort> {
    let mut m = BTreeMap::new();
    for v in ts.state.iter().chain(ts.inputs.iter()) {
        m.insert(v.name.clone(), v.sort);
    }
    for a in &ts.step {
        m.insert(a.target.clone(), a.sort);
    }
    m
}

fn validate_bool(e: &Expr, allowed: &BTreeMap<String, Sort>, what: &str) -> Result<(), String> {
    if e.sort() != Sort::Bool {
        return Err(format!("info-flow: {what} is not Bool (refused by name)"));
    }
    if let Some(kind) = unsupported(e) {
        return Err(format!(
            "info-flow: {what} contains a {kind} (refused by name; scalar one-tick expressions only)"
        ));
    }
    let mut free = BTreeMap::new();
    e.free_vars(&mut free);
    for (n, s) in &free {
        match allowed.get(n) {
            None => {
                return Err(format!(
                    "info-flow: {what} reads unknown variable `{n}` (refused by name)"
                ))
            }
            Some(want) if want != s => {
                return Err(format!(
                    "info-flow: {what} reads `{n}` at sort {s:?}, census sort {want:?} (refused by name)"
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

fn resolve(ts: &TransitionSystem, policy: &InfoFlowPolicy) -> Result<Resolved, String> {
    // Census shape: complete init/next, no shadowing, scalar.
    let state_names: Vec<String> = ts.state.iter().map(|v| v.name.clone()).collect();
    let input_names: Vec<String> = ts.inputs.iter().map(|v| v.name.clone()).collect();
    dup_check(&state_names, "state variable")?;
    dup_check(&input_names, "input")?;
    for v in ts.state.iter().chain(ts.inputs.iter()) {
        if v.sort.is_data() {
            return Err(format!(
                "info-flow: variable `{}` has datatype sort (refused by name)",
                v.name
            ));
        }
    }
    for (what, entries) in [("init", &ts.init), ("next-state", &ts.next_state)] {
        let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
        dup_check(&names, what)?;
        for n in &state_names {
            if !names.contains(n) {
                return Err(format!(
                    "info-flow: state `{n}` has no {what} entry (refused by name)"
                ));
            }
        }
        for n in &names {
            if !state_names.contains(n) {
                return Err(format!(
                    "info-flow: {what} entry `{n}` is not state (refused by name)"
                ));
            }
        }
    }
    for a in &ts.step {
        if state_names.contains(&a.target) || input_names.contains(&a.target) {
            return Err(format!(
                "info-flow: step target `{}` shadows a state/input name (refused by name)",
                a.target
            ));
        }
    }
    let public_inputs = partition(
        &input_names,
        &policy.secret_inputs,
        &policy.public_inputs,
        "input",
    )?;
    let public_state = partition(
        &state_names,
        &policy.secret_state,
        &policy.public_state,
        "state",
    )?;
    if policy.observables.is_empty() {
        return Err(
            "info-flow: no observables named (noninterference over nothing; refused by name)"
                .into(),
        );
    }
    dup_check(&policy.observables, "observable")?;
    let mut observables = Vec::new();
    for name in &policy.observables {
        let (kind, bare) = match name.split_once(':') {
            Some((k @ ("output" | "leaf" | "state"), b)) => (Some(k), b),
            Some((k, _)) => {
                return Err(format!(
                    "info-flow: observable `{name}` has unknown qualifier `{k}:` (output:/leaf:/state:; refused by name)"
                ))
            }
            None => (None, name.as_str()),
        };
        let mut found: Vec<(&str, Expr)> = Vec::new();
        if kind.is_none() || kind == Some("output") {
            if let Some((_, e)) = ts.outputs.iter().find(|(n, _)| n == bare) {
                found.push(("output", e.clone()));
            }
        }
        if kind.is_none() || kind == Some("leaf") {
            if let Some(e) = ts.leaves.get(bare) {
                found.push(("leaf", e.clone()));
            }
        }
        if kind.is_none() || kind == Some("state") {
            if let Some(v) = ts.state.iter().find(|v| v.name == bare) {
                found.push(("state", Expr::var(v.name.clone(), v.sort)));
            }
        }
        match found.len() {
            0 => {
                return Err(format!(
                    "info-flow: observable `{name}` does not resolve to an output/leaf/state (refused by name)"
                ))
            }
            1 => {
                let e = found.into_iter().next().unwrap().1;
                if e.sort().is_data() || unsupported(&e).is_some() {
                    return Err(format!(
                        "info-flow: observable `{name}` is not a scalar expression (refused by name)"
                    ));
                }
                observables.push((name.clone(), e));
            }
            _ => {
                return Err(format!(
                    "info-flow: observable `{name}` is ambiguous ({}); qualify output:/leaf:/state: (refused by name)",
                    found.iter().map(|(k, _)| *k).collect::<Vec<_>>().join("/")
                ))
            }
        }
    }
    // Declassifications: named, unique, condition valid,
    // observable (if named) among the observables.
    let tick = tick_vars(ts);
    let mut dnames = Vec::new();
    for d in &policy.declassifications {
        if d.name.is_empty() {
            return Err("info-flow: declassification with empty name (refused by name)".into());
        }
        dnames.push(d.name.clone());
        if let Some(o) = &d.observable {
            if !policy.observables.contains(o) {
                return Err(format!(
                    "info-flow: declassification `{}` names observable `{o}` which is not observable (refused by name)",
                    d.name
                ));
            }
        }
        validate_bool(
            &d.condition,
            &tick,
            &format!("declassification `{}` condition", d.name),
        )?;
    }
    dup_check(&dnames, "declassification")?;
    Ok(Resolved {
        public_inputs,
        public_state,
        observables,
    })
}

fn validate_options(
    ts: &TransitionSystem,
    options: &InfoFlowOptions,
    bounded: bool,
) -> Result<Option<Expr>, String> {
    if bounded && (options.depth == 0 || options.depth > 128) {
        return Err(format!(
            "info-flow: depth {} outside 1..=128 (refused by name)",
            options.depth
        ));
    }
    let tick = tick_vars(ts);
    let mut names = Vec::new();
    for (name, e) in &options.assumptions {
        names.push(name.clone());
        validate_bool(e, &tick, &format!("assumption `{name}`"))?;
    }
    dup_check(&names, "assumption")?;
    let mut invs: Vec<Expr> = Vec::new();
    if let Some(inv) = &options.invariant {
        invs.push(inv.clone());
    }
    if options.use_auto_invariant {
        match &ts.auto_invariant {
            Some(inv) => invs.push(inv.clone()),
            None => {
                return Err(
                    "info-flow: use_auto_invariant set but the design carries no auto-invariant (refused by name)"
                        .into(),
                )
            }
        }
    }
    let state_only: BTreeMap<String, Sort> =
        ts.state.iter().map(|v| (v.name.clone(), v.sort)).collect();
    for inv in &invs {
        validate_bool(inv, &state_only, "invariant")?;
    }
    Ok(if invs.is_empty() {
        None
    } else {
        Some(Expr::and(invs))
    })
}

// ---------- taint ----------

fn expr_taint(
    e: &Expr,
    taint: &BTreeMap<String, BTreeSet<String>>,
    explicit_only: bool,
) -> BTreeSet<String> {
    match e {
        Expr::Var(n, _) => taint.get(n).cloned().unwrap_or_default(),
        Expr::Bool(_) | Expr::Bv(..) => BTreeSet::new(),
        Expr::Ite(c, a, b) => {
            let mut s = expr_taint(a, taint, explicit_only);
            s.extend(expr_taint(b, taint, explicit_only));
            if !explicit_only {
                s.extend(expr_taint(c, taint, explicit_only));
            }
            s
        }
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, ..) => expr_taint(a, taint, explicit_only),
        Expr::And(v) | Expr::Or(v) => v
            .iter()
            .flat_map(|x| expr_taint(x, taint, explicit_only))
            .collect(),
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => {
            let mut s = expr_taint(a, taint, explicit_only);
            s.extend(expr_taint(b, taint, explicit_only));
            s
        }
        Expr::App(_, args, _) | Expr::DataApp(_, args, _) => args
            .iter()
            .flat_map(|x| expr_taint(x, taint, explicit_only))
            .collect(),
        Expr::Forall(_, b) | Expr::Exists(_, b) => expr_taint(b, taint, explicit_only),
    }
}

/// One-tick syntactic taint: secret inputs/state to each
/// observable and each public next-state variable.
pub fn taint_report(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
) -> Result<Vec<TaintFlow>, String> {
    let resolved = resolve(ts, policy)?;
    let mut full: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut explicit: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for n in policy
        .secret_inputs
        .iter()
        .chain(policy.secret_state.iter())
    {
        full.insert(n.clone(), [n.clone()].into_iter().collect());
        explicit.insert(n.clone(), [n.clone()].into_iter().collect());
    }
    for a in &ts.step {
        full.insert(a.target.clone(), expr_taint(&a.expr, &full, false));
        explicit.insert(a.target.clone(), expr_taint(&a.expr, &explicit, true));
    }
    let mut sinks: Vec<(String, Expr)> = resolved.observables.clone();
    for n in &resolved.public_state {
        if let Some((_, e)) = ts.next_state.iter().find(|(x, _)| x == n) {
            sinks.push((format!("next:{n}"), e.clone()));
        }
    }
    let mut flows = Vec::new();
    for (sink, e) in &sinks {
        let f = expr_taint(e, &full, false);
        let x = expr_taint(e, &explicit, true);
        for source in &f {
            flows.push(TaintFlow {
                source: source.clone(),
                sink: sink.clone(),
                kind: if x.contains(source) {
                    TaintKind::Explicit
                } else {
                    TaintKind::Implicit
                },
            });
        }
    }
    Ok(flows)
}

// ---------- discharge ----------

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

fn leg(cfg: &SolverConfig, name: &str, q: &Query) -> Result<InfoFlowLeg, String> {
    let results = cfg.check(q)?;
    let agreed = counted(cfg, &results);
    Ok(InfoFlowLeg {
        name: name.to_string(),
        results,
        agreed,
    })
}

fn renamed(e: &Expr, copy: &str, t: usize) -> Expr {
    e.rename(&|n| format!("if{copy}__{n}@{t}"))
}

fn var_at(ts: &TransitionSystem, copy: &str, name: &str, t: usize) -> Expr {
    let sort = ts
        .state
        .iter()
        .chain(ts.inputs.iter())
        .find(|v| v.name == name)
        .map(|v| v.sort)
        .expect("census var");
    Expr::var(format!("if{copy}__{name}@{t}"), sort)
}

/// Assert one tick of one copy (step + constraints + next
/// link), plus named assumptions.
fn assert_tick(
    ts: &TransitionSystem,
    q: &mut Query,
    copy: &str,
    t: usize,
    assumptions: &[(String, Expr)],
) {
    for a in &ts.step {
        q.assert(Expr::eq(
            Expr::var(format!("if{copy}__{}@{t}", a.target), a.sort),
            renamed(&a.expr, copy, t),
        ));
    }
    for c in &ts.constraints {
        q.assert(renamed(c, copy, t));
    }
    for (_, e) in assumptions {
        q.assert(renamed(e, copy, t));
    }
    for (name, e) in &ts.next_state {
        q.assert(Expr::eq(var_at(ts, copy, name, t + 1), renamed(e, copy, t)));
    }
}

fn assert_init(ts: &TransitionSystem, q: &mut Query, copy: &str, secret_state: &[String]) {
    for (name, e) in &ts.init {
        if secret_state.contains(name) {
            continue; // secret initial state may differ
        }
        q.assert(Expr::eq(var_at(ts, copy, name, 0), renamed(e, copy, 0)));
    }
}

fn declass_allowed(policy: &InfoFlowPolicy, observable: &str, t: usize) -> Option<Expr> {
    let conds: Vec<Expr> = policy
        .declassifications
        .iter()
        .filter(|d| d.observable.is_none() || d.observable.as_deref() == Some(observable))
        .map(|d| {
            Expr::and(vec![
                renamed(&d.condition, "a", t),
                renamed(&d.condition, "b", t),
            ])
        })
        .collect();
    if conds.is_empty() {
        None
    } else {
        Some(Expr::or(conds))
    }
}

fn leak_term(policy: &InfoFlowPolicy, observable: &str, expr: &Expr, t: usize) -> Expr {
    let diff = Expr::eq(renamed(expr, "a", t), renamed(expr, "b", t)).not();
    match declass_allowed(policy, observable, t) {
        None => diff,
        Some(allowed) => Expr::and(vec![diff, allowed.not()]),
    }
}

struct Ctx {
    resolved: Resolved,
    invariant: Option<Expr>,
    taint: Vec<TaintFlow>,
}

fn prepare(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
    options: &InfoFlowOptions,
    bounded: bool,
) -> Result<Ctx, String> {
    let resolved = resolve(ts, policy)?;
    let invariant = validate_options(ts, options, bounded)?;
    let taint = taint_report(ts, policy)?;
    Ok(Ctx {
        resolved,
        invariant,
        taint,
    })
}

fn base_report(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
    options: &InfoFlowOptions,
    ctx: &Ctx,
    depth: Option<usize>,
) -> InfoFlowReport {
    let mut assumptions: Vec<String> = ts.assumptions.clone();
    assumptions.extend(options.assumptions.iter().map(|(n, _)| n.clone()));
    let mut notes = vec![
        "timing is observable only through named observables (valid/ready/grant)".to_string(),
        "taint is a one-tick syntactic potential-flow list; the SMT verdict decides".to_string(),
    ];
    if ctx.invariant.is_some() {
        notes.push(
            "invariant discharged init+step before use; it restricts initial secret state to invariant states"
                .to_string(),
        );
    }
    InfoFlowReport {
        verdict: InfoFlowVerdict::Unknown,
        depth,
        legs: Vec::new(),
        counterexample: None,
        taint: ctx.taint.clone(),
        assumptions,
        declassifications: policy
            .declassifications
            .iter()
            .map(|d| d.name.clone())
            .collect(),
        notes,
        solver: options.solver.describe(),
    }
}

/// Discharge the invariant (if any) and check the assumption
/// set is satisfiable on one copy. Returns Ok(false) when a
/// leg is not counted as required (report stays Unknown).
fn prelegs(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
    options: &InfoFlowOptions,
    ctx: &Ctx,
    report: &mut InfoFlowReport,
    depth: usize,
) -> Result<bool, String> {
    if let Some(inv) = &ctx.invariant {
        // base: deterministic init => inv
        let mut q = Query::new();
        assert_init(ts, &mut q, "a", &[]);
        q.assert(renamed(inv, "a", 0).not());
        let l = leg(&options.solver, "invariant-base", &q)?;
        let ok = l.agreed == Some(false);
        report.legs.push(l);
        if !ok {
            report.notes.push("invariant base not discharged".into());
            return Ok(false);
        }
        // step: inv ∧ tick => inv'
        let mut q = Query::new();
        assert_tick(ts, &mut q, "a", 0, &options.assumptions);
        q.assert(renamed(inv, "a", 0));
        q.assert(renamed(inv, "a", 1).not());
        let l = leg(&options.solver, "invariant-step", &q)?;
        let ok = l.agreed == Some(false);
        report.legs.push(l);
        if !ok {
            report.notes.push("invariant step not discharged".into());
            return Ok(false);
        }
    }
    // Vacuity: one legal trace of the depth under the
    // assumptions (and invariant) must exist.
    let mut q = Query::new();
    assert_init(ts, &mut q, "a", &policy.secret_state);
    for t in 0..depth {
        assert_tick(ts, &mut q, "a", t, &options.assumptions);
        if let Some(inv) = &ctx.invariant {
            q.assert(renamed(inv, "a", t));
        }
    }
    if let Some(inv) = &ctx.invariant {
        q.assert(renamed(inv, "a", depth));
    }
    let l = leg(&options.solver, "assumptions-satisfiable", &q)?;
    match l.agreed {
        Some(true) => {
            report.legs.push(l);
            Ok(true)
        }
        Some(false) => Err(
            "info-flow: assumption set admits no legal trace of this depth (vacuous noninterference refused by name)"
                .into(),
        ),
        None => {
            report.legs.push(l);
            report
                .notes
                .push("assumption satisfiability unknown".into());
            Ok(false)
        }
    }
}

fn model_of(leg: &InfoFlowLeg) -> Option<BTreeMap<String, u128>> {
    leg.results.iter().find_map(|r| r.model().cloned())
}

fn replay(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
    ctx: &Ctx,
    options: &InfoFlowOptions,
    model: &BTreeMap<String, u128>,
    depth: usize,
    step_mode: bool,
) -> InfoFlowCounterexample {
    let init_eval = ts.initial_state();
    let mut states: [BTreeMap<String, u128>; 2] = [BTreeMap::new(), BTreeMap::new()];
    for (i, copy) in ["a", "b"].iter().enumerate() {
        for v in &ts.state {
            let from_model = model.get(&format!("if{copy}__{}@0", v.name)).copied();
            let val = if step_mode || policy.secret_state.contains(&v.name) {
                from_model.unwrap_or_else(|| init_eval[&v.name])
            } else {
                init_eval[&v.name]
            };
            states[i].insert(v.name.clone(), val);
        }
    }
    let initial = states.clone();
    let mut inputs: [Vec<BTreeMap<String, u128>>; 2] = [Vec::new(), Vec::new()];
    for t in 0..depth {
        for (i, copy) in ["a", "b"].iter().enumerate() {
            inputs[i].push(
                ts.inputs
                    .iter()
                    .map(|v| {
                        (
                            v.name.clone(),
                            model
                                .get(&format!("if{copy}__{}@{t}", v.name))
                                .copied()
                                .unwrap_or(0),
                        )
                    })
                    .collect(),
            );
        }
    }
    let mut found: Option<(usize, String, u128, u128)> = None;
    for t in 0..depth {
        let mut envs = Vec::new();
        let mut nexts = Vec::new();
        let mut legal = true;
        for i in 0..2 {
            let (env, next, _outs, ok, _viol) = ts.eval_tick(&states[i], &inputs[i][t]);
            legal &= ok;
            envs.push(env);
            nexts.push(next);
        }
        if legal && found.is_none() {
            for (name, e) in &ctx.resolved.observables {
                let (va, vb) = (e.eval(&envs[0]), e.eval(&envs[1]));
                if va != vb {
                    let allowed = policy.declassifications.iter().any(|d| {
                        (d.observable.is_none() || d.observable.as_deref() == Some(name.as_str()))
                            && d.condition.eval(&envs[0]) != 0
                            && d.condition.eval(&envs[1]) != 0
                    });
                    if !allowed {
                        found = Some((t, name.clone(), va, vb));
                        break;
                    }
                }
            }
            if found.is_none() && step_mode {
                for n in &ctx.resolved.public_state {
                    if nexts[0][n] != nexts[1][n] {
                        found = Some((t, format!("next:{n}"), nexts[0][n], nexts[1][n]));
                        break;
                    }
                }
            }
        }
        states = [nexts[0].clone(), nexts[1].clone()];
        if found.is_some() {
            break;
        }
    }
    let (cycle, observable, a_value, b_value) =
        found.clone().unwrap_or((0, "<unreplayed>".into(), 0, 0));
    let _ = options;
    InfoFlowCounterexample {
        cycle,
        observable,
        a_value,
        b_value,
        a_inputs: inputs[0].clone(),
        b_inputs: inputs[1].clone(),
        a_initial_state: initial[0].clone(),
        b_initial_state: initial[1].clone(),
        replay_verified: found.is_some(),
    }
}

/// Bounded noninterference by self-composition.
pub fn check_info_flow(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
    depth: usize,
) -> Result<InfoFlowReport, String> {
    let mut options = InfoFlowOptions::default();
    options.depth = depth;
    options.solver = SolverConfig::from_env()?;
    check_info_flow_with(ts, policy, &options)
}

pub fn check_info_flow_with(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
    options: &InfoFlowOptions,
) -> Result<InfoFlowReport, String> {
    let ctx = prepare(ts, policy, options, true)?;
    let mut report = base_report(ts, policy, options, &ctx, Some(options.depth));
    if !prelegs(ts, policy, options, &ctx, &mut report, options.depth)? {
        return Ok(report);
    }
    let mut q = Query::new();
    for copy in ["a", "b"] {
        assert_init(ts, &mut q, copy, &policy.secret_state);
        for t in 0..options.depth {
            assert_tick(ts, &mut q, copy, t, &options.assumptions);
            if let Some(inv) = &ctx.invariant {
                q.assert(renamed(inv, copy, t));
            }
        }
        if let Some(inv) = &ctx.invariant {
            q.assert(renamed(inv, copy, options.depth));
        }
    }
    for t in 0..options.depth {
        for n in &ctx.resolved.public_inputs {
            q.assert(Expr::eq(var_at(ts, "a", n, t), var_at(ts, "b", n, t)));
        }
    }
    let leaks: Vec<Expr> = (0..options.depth)
        .flat_map(|t| {
            ctx.resolved
                .observables
                .iter()
                .map(move |(name, e)| leak_term(policy, name, e, t))
        })
        .collect();
    q.assert(Expr::or(leaks));
    let l = leg(&options.solver, "noninterference-bounded", &q)?;
    match l.agreed {
        Some(false) => report.verdict = InfoFlowVerdict::ProvenBounded,
        Some(true) => {
            if let Some(model) = model_of(&l) {
                let cex = replay(ts, policy, &ctx, options, &model, options.depth, false);
                if cex.replay_verified {
                    report.verdict = InfoFlowVerdict::Leak;
                } else {
                    report.notes.push(
                        "solver leak witness did not replay concretely; not counted as a leak"
                            .into(),
                    );
                }
                report.counterexample = Some(cex);
            }
        }
        None => {}
    }
    report.legs.push(l);
    Ok(report)
}

/// Inductive unwinding: from equal public state and equal
/// public inputs, observables agree (modulo declassification)
/// and public next-state agrees. Composes to all lengths.
pub fn prove_info_flow_step(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
) -> Result<InfoFlowReport, String> {
    let mut options = InfoFlowOptions::default();
    options.solver = SolverConfig::from_env()?;
    prove_info_flow_step_with(ts, policy, &options)
}

pub fn prove_info_flow_step_with(
    ts: &TransitionSystem,
    policy: &InfoFlowPolicy,
    options: &InfoFlowOptions,
) -> Result<InfoFlowReport, String> {
    let ctx = prepare(ts, policy, options, false)?;
    let mut report = base_report(ts, policy, options, &ctx, None);
    if !prelegs(ts, policy, options, &ctx, &mut report, 1)? {
        return Ok(report);
    }
    let mut q = Query::new();
    for copy in ["a", "b"] {
        assert_tick(ts, &mut q, copy, 0, &options.assumptions);
        if let Some(inv) = &ctx.invariant {
            q.assert(renamed(inv, copy, 0));
        }
    }
    for n in &ctx.resolved.public_state {
        q.assert(Expr::eq(var_at(ts, "a", n, 0), var_at(ts, "b", n, 0)));
    }
    for n in &ctx.resolved.public_inputs {
        q.assert(Expr::eq(var_at(ts, "a", n, 0), var_at(ts, "b", n, 0)));
    }
    let mut leaks: Vec<Expr> = ctx
        .resolved
        .observables
        .iter()
        .map(|(name, e)| leak_term(policy, name, e, 0))
        .collect();
    for n in &ctx.resolved.public_state {
        leaks.push(Expr::eq(var_at(ts, "a", n, 1), var_at(ts, "b", n, 1)).not());
    }
    q.assert(Expr::or(leaks));
    let l = leg(&options.solver, "noninterference-unwinding", &q)?;
    match l.agreed {
        Some(false) => report.verdict = InfoFlowVerdict::ProvenInductive,
        Some(true) => {
            if let Some(model) = model_of(&l) {
                let cex = replay(ts, policy, &ctx, options, &model, 1, true);
                if cex.replay_verified {
                    report.verdict = InfoFlowVerdict::Leak;
                } else {
                    report.notes.push(
                        "solver leak witness did not replay concretely; not counted as a leak"
                            .into(),
                    );
                }
                report.counterexample = Some(cex);
            }
        }
        None => {}
    }
    report.legs.push(l);
    Ok(report)
}
