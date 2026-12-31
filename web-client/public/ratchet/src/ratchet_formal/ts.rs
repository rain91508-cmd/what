//! Transition-system IR: the C0 formal CL semantics target.
//!
//! A component encodes to a deterministic transition system over
//! boundary state (committed `#[state]` fields plus carried
//! `#[pending]` slot bits/payloads): one tick = COMMIT (apply
//! last cycle's pendings) then ONCE (callee calls in derived
//! schedule order), per spec §6. The step is a list of SSA
//! assignments over versioned internal variables, which gives
//! three consumers from one artifact:
//!   - SMT unrolling (BMC / induction) by renaming per cycle;
//!   - concrete stepping by evaluation (the differential gate
//!     against the simulator);
//!   - counterexample rendering from a solver model.

use crate::smt::{check_both, Expr, Query, SolverResult, Sort};
use crate::solver::SolverConfig;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct Var {
    pub name: String,
    pub sort: Sort,
}

#[derive(Clone, Debug)]
pub struct Assign {
    pub target: String,
    pub sort: Sort,
    pub expr: Expr,
}

/// Source location of one encoded site: index into the
/// `sources` slice passed to `encode` (named by
/// `SourceMap::source_names`), 1-based lines, 0-based
/// columns (proc-macro2 `span-locations` convention).
/// Recorded by the encoder while lowering the statement /
/// expression that produced an SSA assignment; synthetic
/// encoder assignments outside any source statement carry
/// `None`, never a fabricated location.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceSpan {
    pub source: usize,
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

impl SourceSpan {
    /// `name:line:col` (end appended when it differs).
    pub fn render(&self, source_name: &str) -> String {
        if self.end_line == self.start_line {
            format!(
                "{source_name}:{}:{}-{}",
                self.start_line, self.start_col, self.end_col
            )
        } else {
            format!(
                "{source_name}:{}:{}-{}:{}",
                self.start_line, self.start_col, self.end_line, self.end_col
            )
        }
    }
}

/// Encoder source map for one transition system: the
/// source-span sidecar `Encoded::source_map` carries next
/// to `Encoded::ts` (the transition system itself stays
/// span-free so hand-built systems and every existing
/// consumer are untouched). Span vectors are parallel to
/// `ts.step` / `ts.next_state` / `ts.outputs`; a consumer
/// validating against a transition system refuses by name
/// on length drift instead of misattributing lines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceMap {
    /// Label per `sources` index (`EncodeConfig::source_names`,
    /// defaulting to `source#<i>`).
    pub source_names: Vec<String>,
    pub step_spans: Vec<Option<SourceSpan>>,
    pub next_state_spans: Vec<Option<SourceSpan>>,
    pub output_spans: Vec<Option<SourceSpan>>,
}

impl SourceMap {
    pub fn source_name(&self, source: usize) -> String {
        self.source_names
            .get(source)
            .cloned()
            .unwrap_or_else(|| format!("source#{source}"))
    }
    /// (spanned, total) over step assignments.
    pub fn step_coverage(&self) -> (usize, usize) {
        (
            self.step_spans.iter().filter(|s| s.is_some()).count(),
            self.step_spans.len(),
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct TransitionSystem {
    pub name: String,
    pub state: Vec<Var>,
    pub inputs: Vec<Var>,
    /// Initial value per state variable (constant expressions).
    pub init: Vec<(String, Expr)>,
    /// SSA assignments of one tick, in execution order. Targets
    /// are versioned internal names (`count#3`); expressions read
    /// state variables, input variables, and earlier targets.
    pub step: Vec<Assign>,
    /// Legality constraints of one tick (guard/readiness: a call
    /// input may be asserted only when its guard holds at its
    /// schedule point).
    pub constraints: Vec<Expr>,
    /// Next boundary value per state variable.
    pub next_state: Vec<(String, Expr)>,
    /// Boundary value per state variable after the COMMIT
    /// phase of the tick (auto-commit, commit blocks,
    /// consumed-slot clearing), before ONCE. This is the
    /// value the SV register (`*_q`) holds during the cycle
    /// (C3 correspondence); expressions are over the tick's
    /// boundary state and step internals. Empty for
    /// hand-built systems that do not record it.
    pub post_commit: Vec<(String, Expr)>,
    /// Named observations of one tick (callee returns, counts).
    pub outputs: Vec<(String, Expr)>,
    /// Property leaves: name -> expression over one tick's
    /// state/inputs/internals. Census-validated at bind time.
    pub leaves: BTreeMap<String, Expr>,
    /// Safety obligations collected during encoding: (class,
    /// bad) where bad is a one-tick expression that must never
    /// hold on a legal tick (overflow, OOB, slot lifecycle,
    /// batch-full push, poison read, assert, ...). Classes are
    /// merged by name with `or`.
    pub obligations: Vec<(String, Expr)>,
    /// Encoder-derived boundary invariant (slot lifecycle,
    /// batch occupancy bounds): inductive by construction of
    /// the lifecycle equations, still discharged, never assumed.
    pub auto_invariant: Option<Expr>,
    /// ONCE action order the encoder used (derived schedule:
    /// callee + once actions in topological order).
    pub schedule: Vec<String>,
    /// Named environment assumptions (caller-field downstream
    /// readiness, external call order): every proof over this
    /// system is modulo exactly these.
    pub assumptions: Vec<String>,
    /// Encoding shapes exercised (shape ledger vocabulary).
    pub shapes: Vec<String>,
}

impl TransitionSystem {
    pub fn state_sort(&self, name: &str) -> Option<Sort> {
        self.state.iter().find(|v| v.name == name).map(|v| v.sort)
    }

    fn cycle_suffix(t: usize) -> String {
        format!("@{t}")
    }

    /// Assert init + `depth` ticks into the query. State at cycle
    /// t is `name@t`; inputs `name@t`; internals `name#v@t`.
    pub fn unroll(&self, q: &mut Query, depth: usize) {
        // init
        for (name, expr) in &self.init {
            let lhs = Expr::var(
                format!("{name}{}", Self::cycle_suffix(0)),
                self.state_sort(name).expect("init var"),
            );
            q.assert(Expr::eq(lhs, expr.clone()));
        }
        for t in 0..depth {
            let sfx = Self::cycle_suffix(t);
            let rename = |n: &str| format!("{n}{sfx}");
            for a in &self.step {
                let lhs = Expr::var(format!("{}{sfx}", a.target), a.sort);
                q.assert(Expr::eq(lhs, a.expr.rename(&rename)));
            }
            for c in &self.constraints {
                q.assert(c.rename(&rename));
            }
            let nsfx = Self::cycle_suffix(t + 1);
            for (name, expr) in &self.next_state {
                let lhs = Expr::var(
                    format!("{name}{nsfx}"),
                    self.state_sort(name).expect("next var"),
                );
                q.assert(Expr::eq(lhs, expr.rename(&rename)));
            }
        }
    }

    /// Expression over cycle-`t` variables from a one-tick
    /// expression (state/inputs/internals of that tick).
    pub fn at_cycle(&self, e: &Expr, t: usize) -> Expr {
        let sfx = Self::cycle_suffix(t);
        e.rename(&|n| format!("{n}{sfx}"))
    }

    /// State-only expression (invariant) at cycle `t`.
    pub fn state_at(&self, e: &Expr, t: usize) -> Expr {
        self.at_cycle(e, t)
    }

    /// Bounded model checking: is `bad` (one-tick expression)
    /// reachable within `depth` ticks from init?
    /// Single-solver z3 in the browser seed (vendored-seed
    /// patch; second slot is the no-second-engine Unknown).
    pub fn bmc(&self, depth: usize, bad: &Expr) -> (SolverResult, SolverResult) {
        let mut q = Query::new();
        self.unroll(&mut q, depth);
        let bads: Vec<Expr> = (0..depth).map(|t| self.at_cycle(bad, t)).collect();
        q.assert(Expr::or(bads));
        check_both(&q)
    }

    /// One-step induction of invariant `inv` (state expression):
    /// init => inv, and inv ∧ tick => inv'. Returns
    /// (base, step) discharge legs (single-solver z3 in the
    /// browser seed).
    pub fn prove_invariant(
        &self,
        inv: &Expr,
    ) -> ((SolverResult, SolverResult), (SolverResult, SolverResult)) {
        // base: init ∧ ¬inv
        let mut q = Query::new();
        for (name, expr) in &self.init {
            let lhs = Expr::var(
                format!("{name}@0"),
                self.state_sort(name).expect("init var"),
            );
            q.assert(Expr::eq(lhs, expr.clone()));
        }
        q.assert(self.state_at(inv, 0).not());
        let base = check_both(&q);
        // step: inv@0 ∧ tick@0 ∧ ¬inv@1
        let mut q = Query::new();
        // state@0 unconstrained except inv; declare via unroll of
        // 1 tick but without init: emulate by asserting tick only.
        self.unroll_tick(&mut q, 0);
        q.assert(self.state_at(inv, 0));
        q.assert(self.state_at(inv, 1).not());
        let step = check_both(&q);
        (base, step)
    }

    /// Assert one tick (assignments + constraints + next-state
    /// link) at cycle t, without init.
    pub fn unroll_tick(&self, q: &mut Query, t: usize) {
        let sfx = Self::cycle_suffix(t);
        let rename = |n: &str| format!("{n}{sfx}");
        for a in &self.step {
            let lhs = Expr::var(format!("{}{sfx}", a.target), a.sort);
            q.assert(Expr::eq(lhs, a.expr.rename(&rename)));
        }
        for c in &self.constraints {
            q.assert(c.rename(&rename));
        }
        let nsfx = Self::cycle_suffix(t + 1);
        for (name, expr) in &self.next_state {
            let lhs = Expr::var(
                format!("{name}{nsfx}"),
                self.state_sort(name).expect("next var"),
            );
            q.assert(Expr::eq(lhs, expr.rename(&rename)));
        }
    }

    /// Invariant + safety, by mutual induction: init => inv,
    /// inv => ¬bad every tick, and inv ∧ ¬bad ∧ tick => inv'.
    /// The step assumes ¬bad because obligation-violating
    /// transitions (e.g. consume of an invalid slot) may
    /// leave the invariant; those states are exactly what
    /// the safety leg excludes. Jointly sound: by induction
    /// inv holds and bad never fires.
    pub fn prove_safety(
        &self,
        inv: &Expr,
        bad: &Expr,
    ) -> SafetyProof {
        let (base, _) = self.prove_invariant(inv);
        let mut q = Query::new();
        self.unroll_tick(&mut q, 0);
        q.assert(self.state_at(inv, 0));
        q.assert(self.at_cycle(bad, 0).not());
        q.assert(self.state_at(inv, 1).not());
        let step = check_both(&q);
        let mut q = Query::new();
        self.unroll_tick(&mut q, 0);
        q.assert(self.state_at(inv, 0));
        q.assert(self.at_cycle(bad, 0));
        let safety = check_both(&q);
        SafetyProof {
            base,
            step,
            safety,
        }
    }

    /// Concrete initial state.
    pub fn initial_state(&self) -> BTreeMap<String, u128> {
        let env = BTreeMap::new();
        self.init
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&env)))
            .collect()
    }

    /// One concrete tick. `inputs` must cover every input
    /// variable. Returns (next_state, outputs, leaf_values).
    /// Panics if a legality constraint is violated — the
    /// differential gate drives only legal stimulus, so a
    /// violation is an encoding/stimulus bug, never silent.
    pub fn step_concrete(
        &self,
        state: &BTreeMap<String, u128>,
        inputs: &BTreeMap<String, u128>,
    ) -> (
        BTreeMap<String, u128>,
        BTreeMap<String, u128>,
        BTreeMap<String, u128>,
    ) {
        let mut env: BTreeMap<String, u128> = BTreeMap::new();
        for v in &self.state {
            env.insert(
                v.name.clone(),
                *state
                    .get(&v.name)
                    .unwrap_or_else(|| panic!("step_concrete: missing state {}", v.name)),
            );
        }
        for v in &self.inputs {
            env.insert(
                v.name.clone(),
                *inputs
                    .get(&v.name)
                    .unwrap_or_else(|| panic!("step_concrete: missing input {}", v.name)),
            );
        }
        for a in &self.step {
            let val = a.expr.eval(&env);
            env.insert(a.target.clone(), val);
        }
        for c in &self.constraints {
            assert!(
                c.eval(&env) != 0,
                "{}: legality constraint violated concretely: {c}",
                self.name
            );
        }
        let next: BTreeMap<String, u128> = self
            .next_state
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&env)))
            .collect();
        let outputs: BTreeMap<String, u128> = self
            .outputs
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&env)))
            .collect();
        let leaves: BTreeMap<String, u128> = self
            .leaves
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&env)))
            .collect();
        (next, outputs, leaves)
    }

    /// Evaluate one tick without asserting legality: returns
    /// (full env, next state, outputs, legality holds,
    /// obligation classes violated this tick). Missing
    /// state/input values default to 0.
    pub fn eval_tick(
        &self,
        state: &BTreeMap<String, u128>,
        inputs: &BTreeMap<String, u128>,
    ) -> (
        BTreeMap<String, u128>,
        BTreeMap<String, u128>,
        BTreeMap<String, u128>,
        bool,
        Vec<String>,
    ) {
        let mut env: BTreeMap<String, u128> = BTreeMap::new();
        for v in &self.state {
            env.insert(v.name.clone(), state.get(&v.name).copied().unwrap_or(0));
        }
        for v in &self.inputs {
            env.insert(v.name.clone(), inputs.get(&v.name).copied().unwrap_or(0));
        }
        for a in &self.step {
            let val = a.expr.eval(&env);
            env.insert(a.target.clone(), val);
        }
        let legal = self.constraints.iter().all(|c| c.eval(&env) != 0);
        let violated: Vec<String> = self
            .obligations
            .iter()
            .filter(|(_, e)| e.eval(&env) != 0)
            .map(|(n, _)| n.clone())
            .collect();
        let next: BTreeMap<String, u128> = self
            .next_state
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&env)))
            .collect();
        let outputs: BTreeMap<String, u128> = self
            .outputs
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&env)))
            .collect();
        (env, next, outputs, legal, violated)
    }

    /// Combined bad expression over all obligation classes.
    pub fn obligations_bad(&self) -> Expr {
        Expr::or(self.obligations.iter().map(|(_, e)| e.clone()).collect())
    }

    pub fn obligation_classes(&self) -> Vec<String> {
        self.obligations.iter().map(|(n, _)| n.clone()).collect()
    }

    /// Witness inputs per cycle from a solver model (missing
    /// variables default to 0, as solvers may omit don't-cares).
    pub fn witness_inputs(
        &self,
        model: &BTreeMap<String, u128>,
        depth: usize,
    ) -> Vec<BTreeMap<String, u128>> {
        (0..depth)
            .map(|t| {
                self.inputs
                    .iter()
                    .map(|v| {
                        (
                            v.name.clone(),
                            model
                                .get(&format!("{}@{t}", v.name))
                                .copied()
                                .unwrap_or(0),
                        )
                    })
                    .collect()
            })
            .collect()
    }

    /// Render a solver model as a CL cycle trace: per cycle, the
    /// boundary state, inputs, and outputs present in the model.
    pub fn render_trace(&self, model: &BTreeMap<String, u128>, depth: usize) -> String {
        let mut s = format!("counterexample trace for {} ({depth} cycles)\n", self.name);
        for t in 0..=depth {
            s.push_str(&format!("cycle {t}:\n"));
            let mut row = |label: &str, vars: &[Var]| {
                let parts: Vec<String> = vars
                    .iter()
                    .filter_map(|v| {
                        model
                            .get(&format!("{}@{t}", v.name))
                            .map(|val| format!("{}={val}", v.name))
                    })
                    .collect();
                if !parts.is_empty() {
                    s.push_str(&format!("  {label}: {}\n", parts.join(" ")));
                }
            };
            row("state", &self.state);
            if t < depth {
                row("inputs", &self.inputs);
                let outs: Vec<String> = self
                    .outputs
                    .iter()
                    .filter_map(|(n, _)| {
                        model
                            .get(&format!("{n}@{t}"))
                            .map(|val| format!("{n}={val}"))
                    })
                    .collect();
                if !outs.is_empty() {
                    s.push_str(&format!("  outputs: {}\n", outs.join(" ")));
                }
            }
        }
        s
    }
}

/// Result of a sliced one-tick proof query: how many step
/// assignments survived cone-of-influence slicing plus
/// constant propagation, and the two-solver verdict pair.
/// Proven means UNSAT on both solvers (pair-required).
pub struct SlicedProof {
    pub assignments: usize,
    pub result: (SolverResult, SolverResult),
}

impl SlicedProof {
    pub fn proven(&self) -> bool {
        self.result.0.is_unsat() && self.result.1.is_unsat()
    }
    pub fn summary(&self) -> String {
        let verdict = if self.proven() {
            "UNSAT"
        } else if self.result.0.is_sat() || self.result.1.is_sat() {
            "SAT"
        } else {
            "UNKNOWN"
        };
        format!(
            "{verdict} ({} assignments, {} {:.3}s, {} {:.3}s)",
            self.assignments,
            self.result.0.solver,
            self.result.0.elapsed.as_secs_f64(),
            self.result.1.solver,
            self.result.1.elapsed.as_secs_f64()
        )
    }
}

impl TransitionSystem {
    /// Cone-of-influence slice of the step for `roots`
    /// (one-tick expressions), with `consts` substituted and
    /// constant propagation in assignment order: assignments
    /// that simplify to a literal or a bare variable are
    /// substituted downstream instead of asserted. Returns the
    /// surviving assignments and the substitution map (case
    /// constants plus collapsed assignments), for simplifying
    /// assume/constraint/goal expressions consistently.
    fn sliced_assignments(
        &self,
        roots: &[Expr],
        consts: &BTreeMap<String, Expr>,
        include_constraints: bool,
    ) -> (Vec<(String, Sort, Expr)>, BTreeMap<String, Expr>) {
        // Backward slice from roots (+ legality constraints
        // unless the caller proves unconditionally).
        let defs: BTreeMap<String, usize> = self
            .step
            .iter()
            .enumerate()
            .map(|(i, a)| (a.target.clone(), i))
            .collect();
        let mut needed: std::collections::BTreeSet<String> = Default::default();
        let mut stack: Vec<String> = Vec::new();
        let constraint_roots: &[Expr] = if include_constraints {
            &self.constraints
        } else {
            &[]
        };
        for r in roots.iter().chain(constraint_roots.iter()) {
            let mut fv = BTreeMap::new();
            r.free_vars(&mut fv);
            stack.extend(fv.into_keys());
        }
        while let Some(v) = stack.pop() {
            if needed.insert(v.clone()) {
                if let Some(&i) = defs.get(&v) {
                    let mut fv = BTreeMap::new();
                    self.step[i].expr.free_vars(&mut fv);
                    stack.extend(fv.into_keys());
                }
            }
        }
        // Constant propagation over the slice in order.
        let mut subst = consts.clone();
        let mut assigns: Vec<(String, Sort, Expr)> = Vec::new();
        for a in &self.step {
            if !needed.contains(&a.target) {
                continue;
            }
            let e = a.expr.simplify(&subst);
            match &e {
                Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => {
                    subst.insert(a.target.clone(), e);
                }
                _ => assigns.push((a.target.clone(), a.sort, e)),
            }
        }
        // Second slice: only assignments the simplified roots
        // and constraints still reference.
        let mut need2: std::collections::BTreeSet<String> = Default::default();
        for r in roots.iter().chain(constraint_roots.iter()) {
            let mut fv = BTreeMap::new();
            r.simplify(&subst).free_vars(&mut fv);
            need2.extend(fv.into_keys());
        }
        loop {
            let mut changed = false;
            for (t, _, e) in &assigns {
                if need2.contains(t) {
                    let mut fv = BTreeMap::new();
                    e.free_vars(&mut fv);
                    for k in fv.into_keys() {
                        if need2.insert(k) {
                            changed = true;
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        assigns.retain(|(t, _, _)| need2.contains(t));
        (assigns, subst)
    }

    /// Assert the sliced tick (assignments + legality
    /// constraints) at cycle 0, the `assume` state clauses at
    /// cycle 0, and the `env` environment assumptions.
    /// Environment expressions name call inputs by their plain
    /// input name and next-boundary state leaves as
    /// `name@1`; those next leaves are defined from the
    /// sliced next-state expressions.
    fn assert_sliced_tick(
        &self,
        q: &mut Query,
        assigns: &[(String, Sort, Expr)],
        subst: &BTreeMap<String, Expr>,
        assume: &[Expr],
        env: &[Expr],
        include_constraints: bool,
    ) {
        for (t, s, e) in assigns {
            q.assert(Expr::eq(
                Expr::var(format!("{t}@0"), *s),
                e.rename(&|x: &str| format!("{x}@0")),
            ));
        }
        for a in assume {
            q.assert(self.state_at(&a.simplify(subst), 0));
        }
        if include_constraints {
            for c in &self.constraints {
                q.assert(self.at_cycle(&c.simplify(subst), 0));
            }
        }
        let input_names: std::collections::BTreeSet<String> =
            self.inputs.iter().map(|v| v.name.clone()).collect();
        let mut env_next: std::collections::BTreeSet<String> = Default::default();
        for e in env {
            let mut fv = BTreeMap::new();
            e.free_vars(&mut fv);
            for k in fv.into_keys() {
                if let Some(name) = k.strip_suffix("@1") {
                    env_next.insert(name.to_string());
                }
            }
            q.assert(e.rename(&|x: &str| {
                if input_names.contains(x) {
                    format!("{x}@0")
                } else {
                    x.to_string()
                }
            }));
        }
        for (name, e) in &self.next_state {
            if env_next.contains(name) {
                q.assert(Expr::eq(
                    Expr::var(
                        format!("{name}@1"),
                        self.state_sort(name).expect("next var"),
                    ),
                    e.simplify(subst).rename(&|x: &str| format!("{x}@0")),
                ));
            }
        }
    }

    /// One-tick clause-preservation proof by decomposition:
    /// `assume` state clauses at the boundary, `env`
    /// environment assumptions, legality constraints, and no
    /// obligation violation this tick imply the `goal` state
    /// clauses at the next boundary. `consts` are case
    /// constants over boundary state leaves (e.g. a pending
    /// occupancy case split); the caller is responsible for
    /// the cases covering the assume clauses. The query is
    /// cone-of-influence sliced to the goal leaves and
    /// constant-propagated, which is what makes large
    /// encodings (thousands of step assignments) discharge
    /// where the full unrolled step query times out.
    /// Soundness: slicing keeps every assignment the goal,
    /// constraints, and environment next-leaves transitively
    /// reference; simplification folds only literals and
    /// syntactic identities.
    pub fn prove_step_sliced(
        &self,
        consts: &BTreeMap<String, Expr>,
        assume: &[Expr],
        env: &[Expr],
        goal: &[Expr],
    ) -> SlicedProof {
        self.prove_step_sliced_inner(consts, assume, env, goal, true, None)
    }

    /// One-tick clause-preservation proof with no
    /// no-fault assumption and no legality constraints:
    /// `assume` + `env` alone imply `goal` at the next
    /// boundary, even on ticks where an obligation
    /// fires or a call is illegal. The slice is the goal
    /// cone only -- neither `obligations_bad` nor the
    /// legality constraints are roots or asserted -- so
    /// this discharges where those cones (helper unrolls
    /// behind every callee) make the conditional query
    /// Unknown. Stronger than `prove_step_sliced` for
    /// the same assume/env, so callers typically widen
    /// `env` with the caller precondition the safety
    /// legs already use; safety itself remains a
    /// separate `prove_safety_sliced` obligation and is
    /// not implied by this proof. Dropping assumptions
    /// is sound for preservation: UNSAT here implies
    /// the conditional preservation.
    pub fn prove_step_sliced_unconditional(
        &self,
        consts: &BTreeMap<String, Expr>,
        assume: &[Expr],
        env: &[Expr],
        goal: &[Expr],
    ) -> SlicedProof {
        self.prove_step_sliced_inner(consts, assume, env, goal, false, None)
    }

    /// Unconditional preservation under an explicit
    /// solver configuration (any two independent engines
    /// pair-required, per the standing ruling): for
    /// cones where the default pair's second engine is
    /// Unknown at cap but another independent engine
    /// discharges. The configuration's timeout is the
    /// per-query cap; exactly two engines are required
    /// so the verdict pair is never single-engine.
    pub fn prove_step_sliced_unconditional_with_config(
        &self,
        consts: &BTreeMap<String, Expr>,
        assume: &[Expr],
        env: &[Expr],
        goal: &[Expr],
        cfg: &SolverConfig,
    ) -> SlicedProof {
        assert_eq!(
            cfg.engines.len(),
            2,
            "sliced preservation pair needs exactly two engines"
        );
        self.prove_step_sliced_inner(consts, assume, env, goal, false, Some(cfg))
    }

    fn prove_step_sliced_inner(
        &self,
        consts: &BTreeMap<String, Expr>,
        assume: &[Expr],
        env: &[Expr],
        goal: &[Expr],
        assume_no_fault: bool,
        cfg: Option<&SolverConfig>,
    ) -> SlicedProof {
        let mut goal_vars: std::collections::BTreeSet<String> = Default::default();
        for g in goal {
            let mut fv = BTreeMap::new();
            g.free_vars(&mut fv);
            goal_vars.extend(fv.into_keys());
        }
        let mut roots: Vec<Expr> = Vec::new();
        for (name, e) in &self.next_state {
            if goal_vars.contains(name) {
                roots.push(e.clone());
            }
        }
        // Environment next-leaves are roots too: their
        // definitions must be in the slice.
        for e in env {
            let mut fv = BTreeMap::new();
            e.free_vars(&mut fv);
            for k in fv.into_keys() {
                if let Some(name) = k.strip_suffix("@1") {
                    if let Some((_, ne)) =
                        self.next_state.iter().find(|(n, _)| n == name)
                    {
                        roots.push(ne.clone());
                    }
                }
            }
        }
        if assume_no_fault {
            roots.push(self.obligations_bad());
        }
        let (assigns, subst) =
            self.sliced_assignments(&roots, consts, assume_no_fault);
        let mut q = Query::new();
        self.assert_sliced_tick(
            &mut q,
            &assigns,
            &subst,
            assume,
            env,
            assume_no_fault,
        );
        if assume_no_fault {
            q.assert(
                self.at_cycle(&self.obligations_bad().simplify(&subst), 0)
                    .not(),
            );
        }
        for (name, e) in &self.next_state {
            if goal_vars.contains(name) {
                q.assert(Expr::eq(
                    Expr::var(
                        format!("{name}@1"),
                        self.state_sort(name).expect("next var"),
                    ),
                    e.simplify(&subst).rename(&|x: &str| format!("{x}@0")),
                ));
            }
        }
        let goal_next: Vec<Expr> = goal
            .iter()
            .map(|g| g.rename(&|x: &str| format!("{x}@1")))
            .collect();
        q.assert(Expr::and(goal_next).not());
        let result = match cfg {
            Some(cfg) => {
                let mut it = cfg
                    .check(&q)
                    .unwrap_or_else(|e| panic!("solver configuration: {e}"))
                    .into_iter();
                (
                    it.next().expect("first engine result"),
                    it.next().expect("second engine result"),
                )
            }
            None => check_both(&q),
        };
        SlicedProof {
            assignments: assigns.len(),
            result,
        }
    }

    /// One-tick safety proof by decomposition: `assume`
    /// state clauses, `env` environment assumptions, and
    /// legality constraints imply the obligation expression
    /// `bad` (one obligation class, or `obligations_bad()`
    /// for all) does not fire this tick. Sliced and
    /// constant-propagated like `prove_step_sliced`.
    pub fn prove_safety_sliced(
        &self,
        consts: &BTreeMap<String, Expr>,
        assume: &[Expr],
        env: &[Expr],
        bad: &Expr,
    ) -> SlicedProof {
        let mut roots = vec![bad.clone()];
        for e in env {
            let mut fv = BTreeMap::new();
            e.free_vars(&mut fv);
            for k in fv.into_keys() {
                if let Some(name) = k.strip_suffix("@1") {
                    if let Some((_, ne)) =
                        self.next_state.iter().find(|(n, _)| n == name)
                    {
                        roots.push(ne.clone());
                    }
                }
            }
        }
        let (assigns, subst) = self.sliced_assignments(&roots, consts, true);
        let mut q = Query::new();
        self.assert_sliced_tick(&mut q, &assigns, &subst, assume, env, true);
        q.assert(self.at_cycle(&bad.simplify(&subst), 0));
        SlicedProof {
            assignments: assigns.len(),
            result: check_both(&q),
        }
    }

    /// BMC by cone-of-influence slicing across cycles: same
    /// query as `bmc(depth, bad)` (init, `depth` legal ticks,
    /// `bad` at some tick), but only assignments/next-state
    /// links transitively referenced by `bad` or the legality
    /// constraints at some tick are asserted, with per-cycle
    /// constant propagation (assignments simplifying to a
    /// literal or bare variable are substituted downstream
    /// within the cycle). Soundness: every asserted
    /// expression of the unsliced query that can influence
    /// `bad`/constraints is kept with its transitive
    /// dependencies; dropped assignments define variables no
    /// kept expression reads, so satisfiability is unchanged.
    /// Differentially gated against `bmc` in the unknowns
    /// sliced test (SAT and UNSAT shapes).
    pub fn bmc_sliced(&self, depth: usize, bad: &Expr) -> SlicedProof {
        self.bmc_sliced_inner(depth, bad, None)
    }

    /// Sliced BMC with a boundary invariant asserted at
    /// every cycle. Sound when the caller has discharged
    /// init => inv and inv /\ tick /\ !bad => inv' (the
    /// mutual-induction legs of `prove_safety`): if `bad`
    /// first fired at cycle k, inv held at every cycle
    /// <= k, so UNSAT here still means unreachable. The
    /// invariant prunes solver search over unreachable
    /// boundary states the plain BMC cone admits.
    pub fn bmc_sliced_with_invariant(
        &self,
        depth: usize,
        bad: &Expr,
        inv: &Expr,
    ) -> SlicedProof {
        self.bmc_sliced_inner(depth, bad, Some(inv))
    }

    fn bmc_sliced_inner(
        &self,
        depth: usize,
        bad: &Expr,
        inv: Option<&Expr>,
    ) -> SlicedProof {
        use std::collections::BTreeSet;
        let defs: BTreeMap<String, usize> = self
            .step
            .iter()
            .enumerate()
            .map(|(i, a)| (a.target.clone(), i))
            .collect();
        let next_map: BTreeMap<&str, &Expr> = self
            .next_state
            .iter()
            .map(|(n, e)| (n.as_str(), e))
            .collect();
        // needed[t]: one-tick variable names read at tick t
        // (state/inputs/internals); needed[depth] is boundary
        // state after the last tick (only via next links).
        let mut needed: Vec<BTreeSet<String>> = vec![BTreeSet::new(); depth + 1];
        for t in 0..depth {
            for r in std::iter::once(bad).chain(self.constraints.iter()) {
                let mut fv = BTreeMap::new();
                r.free_vars(&mut fv);
                needed[t].extend(fv.into_keys());
            }
            if let Some(inv) = inv {
                let mut fv = BTreeMap::new();
                inv.free_vars(&mut fv);
                needed[t].extend(fv.into_keys());
            }
        }
        // Backward closure: state needed at t+1 pulls its
        // next-state expression at t; internals needed at t
        // pull their defining assignment's reads at t.
        for t in (0..depth).rev() {
            let next_needed: Vec<String> = needed[t + 1].iter().cloned().collect();
            for name in next_needed {
                if let Some(e) = next_map.get(name.as_str()) {
                    let mut fv = BTreeMap::new();
                    e.free_vars(&mut fv);
                    needed[t].extend(fv.into_keys());
                }
            }
            let mut stack: Vec<String> = needed[t].iter().cloned().collect();
            while let Some(v) = stack.pop() {
                if let Some(&i) = defs.get(&v) {
                    let mut fv = BTreeMap::new();
                    self.step[i].expr.free_vars(&mut fv);
                    for k in fv.into_keys() {
                        if needed[t].insert(k.clone()) {
                            stack.push(k);
                        }
                    }
                }
            }
        }
        let mut q = Query::new();
        // Init for boundary state read at tick 0.
        for (name, expr) in &self.init {
            if needed[0].contains(name) {
                q.assert(Expr::eq(
                    Expr::var(format!("{name}@0"), self.state_sort(name).expect("init var")),
                    expr.clone(),
                ));
            }
        }
        let mut asserted = 0usize;
        let mut bads: Vec<Expr> = Vec::new();
        for t in 0..depth {
            let rename = |n: &str| format!("{n}@{t}");
            let mut subst: BTreeMap<String, Expr> = BTreeMap::new();
            for a in &self.step {
                if !needed[t].contains(&a.target) {
                    continue;
                }
                let e = a.expr.simplify(&subst);
                match &e {
                    Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => {
                        subst.insert(a.target.clone(), e);
                    }
                    _ => {
                        asserted += 1;
                        q.assert(Expr::eq(
                            Expr::var(format!("{}@{t}", a.target), a.sort),
                            e.rename(&rename),
                        ));
                    }
                }
            }
            for c in &self.constraints {
                q.assert(c.simplify(&subst).rename(&rename));
            }
            for (name, e) in &self.next_state {
                if needed[t + 1].contains(name) {
                    q.assert(Expr::eq(
                        Expr::var(
                            format!("{name}@{}", t + 1),
                            self.state_sort(name).expect("next var"),
                        ),
                        e.simplify(&subst).rename(&rename),
                    ));
                }
            }
            if let Some(inv) = inv {
                q.assert(inv.rename(&rename));
            }
            bads.push(bad.simplify(&subst).rename(&rename));
        }
        q.assert(Expr::or(bads));
        SlicedProof {
            assignments: asserted,
            result: check_both(&q),
        }
    }
}

pub struct SafetyProof {
    pub base: (SolverResult, SolverResult),
    pub step: (SolverResult, SolverResult),
    pub safety: (SolverResult, SolverResult),
}

impl SafetyProof {
    pub fn proven(&self) -> bool {
        self.base.0.is_unsat() && self.step.0.is_unsat() && self.safety.0.is_unsat()
    }
    pub fn summary(&self) -> String {
        let f = |p: &(SolverResult, SolverResult)| {
            format!(
                "{:?} ({} {:.3}s, {} {:.3}s)",
                if p.0.is_unsat() {
                    "UNSAT"
                } else if p.0.is_sat() {
                    "SAT"
                } else {
                    "UNKNOWN"
                },
                p.0.solver,
                p.0.elapsed.as_secs_f64(),
                p.1.solver,
                p.1.elapsed.as_secs_f64()
            )
        };
        format!(
            "base {} | step {} | safety {}",
            f(&self.base),
            f(&self.step),
            f(&self.safety)
        )
    }
}

/// SSA builder environment for encoders: current version of each
/// named quantity, assignments appended in execution order.
#[derive(Default)]
pub struct Env {
    pub cur: BTreeMap<String, Expr>,
    pub assigns: Vec<Assign>,
    /// Span of the source statement/expression currently
    /// lowering, set by the encoder; stamped onto every
    /// assignment created under it.
    pub cur_span: Option<SourceSpan>,
    /// Parallel to `assigns`: span stamped at creation.
    pub assign_spans: Vec<Option<SourceSpan>>,
    /// Last-write span per named quantity, for attributing
    /// next-state / output sites to the statement that last
    /// wrote the value they carry.
    pub cur_spans: BTreeMap<String, SourceSpan>,
    counter: usize,
}

impl Env {
    pub fn new() -> Env {
        Env::default()
    }
    pub fn define(&mut self, name: &str, e: Expr) {
        if let Some(span) = self.cur_span {
            self.cur_spans.insert(name.to_string(), span);
        }
        self.cur.insert(name.to_string(), e);
    }
    pub fn read(&self, name: &str) -> Expr {
        self.cur
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("Env: read of undefined {name}"))
    }
    /// Assign a new version of `name`; returns the version expr.
    pub fn assign(&mut self, name: &str, e: Expr) -> Expr {
        self.counter += 1;
        let target = format!("{name}#{}", self.counter);
        let sort = e.sort();
        self.assigns.push(Assign {
            target: target.clone(),
            sort,
            expr: e,
        });
        self.assign_spans.push(self.cur_span);
        if let Some(span) = self.cur_span {
            self.cur_spans.insert(name.to_string(), span);
        }
        let v = Expr::var(target, sort);
        self.cur.insert(name.to_string(), v.clone());
        v
    }
    /// Conditional assign: name := ite(cond, e, current).
    pub fn assign_if(&mut self, name: &str, cond: Expr, e: Expr) -> Expr {
        let cur = self.read(name);
        let merged = Expr::ite(cond, e, cur);
        self.assign(name, merged)
    }
}
