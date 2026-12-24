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
    counter: usize,
}

impl Env {
    pub fn new() -> Env {
        Env::default()
    }
    pub fn define(&mut self, name: &str, e: Expr) {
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
