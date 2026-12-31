//! Parametric (`∀N`) safety proofs (2026-12-28).
//!
//! A design family is usually proved one instantiation at
//! a time: capacity 4, then capacity 8, then capacity 16,
//! with no theorem about the family. This module lifts a
//! transition system to a *template*: named parameters
//! (capacity, threshold, limit -- scalar `Int` / `BV` /
//! `Bool` values) stay symbolic in the init, step,
//! constraints, next-state, invariant, and bad
//! expressions, under a domain predicate over the
//! parameters alone (`1 <= N`, `N <= M`, `limit <= 200`).
//! The parameter is the same value at every cycle: tick
//! unrolling renames state / inputs / step internals per
//! cycle and never renames a parameter.
//!
//! [`prove_safety_parametric`] discharges, pair-required
//! by default, the induction that proves safety for
//! *every* parameter value in the domain at once:
//!
//! - `domain`: the domain is satisfiable. An empty
//!   domain proves nothing; it reports
//!   `VacuousDomain`, never `Proven`.
//! - `base`: `domain /\ init(N) => invariant(N)`.
//! - `safety`: `domain /\ invariant(N) /\ tick(N)
//!   => !bad(N)` on a legal tick.
//! - `step`: `domain /\ invariant(N) /\ tick(N) /\
//!   !bad(N) => invariant'(N)`.
//!
//! A SAT leg is an *induction witness*, not a reachable
//! counterexample: it names a parameter value and a
//! state/input pair breaking that leg (a weak invariant
//! fails `safety` on a state no instantiation reaches).
//! The witness is replayed concretely against the
//! instantiated system before `NotProven` is reported; a
//! witness that does not replay reports `Unknown` with
//! the reason named. Solver Unknowns likewise report
//! `Unknown`, never a proof.
//!
//! [`check_parametric_bmc`] is the bounded companion:
//! `domain /\ unroll(depth) /\ bad@t` for some tick `t`.
//! UNSAT proves no bad tick within the depth for any
//! parameter in the domain (`NoBadWithinBound`, a
//! bounded verdict, not unbounded safety); SAT returns
//! a counterexample -- parameter values plus a trace --
//! replayed concretely (init, legality, next-state
//! agreement with the model, bad at the named cycle)
//! before it counts.
//!
//! [`ParametricSystem::instantiate`] substitutes concrete
//! parameter values (refusing values outside the domain)
//! to recover an ordinary transition system, so a
//! template differential-checks against its instances
//! and each instance keeps every existing discharge
//! route.
//!
//! Boundaries, named rather than silent: parameters are
//! *values* in expressions. A parameter that changes the
//! shape of the system is structural and is not a
//! parametric proof here: a family length (the state
//! census, a batch capacity that unrolls slots) is the
//! proof in [`crate::structural`], and a bit width (a
//! sort) remains encoder specialization, proved per
//! instantiation. Quantifiers, spec applications,
//! and datatype applications in the template, domain,
//! invariant, or bad refuse by name (no definition
//! environment rides on these queries). The invariant
//! is over boundary state and parameters; `bad` may
//! also read inputs and step internals of its tick.

use crate::smt::{Expr, Query, SolverResult, Sort};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::{TransitionSystem, Var};
use std::collections::{BTreeMap, BTreeSet};

/// A transition-system template with symbolic parameters
/// under a domain predicate. Construct with
/// [`ParametricSystem::new`], which validates the whole
/// census; the fields stay public for inspection, and
/// every discharge re-validates, so a hand-assembled
/// value cannot smuggle an unvalidated template past a
/// proof.
#[derive(Clone, Debug)]
pub struct ParametricSystem {
    pub ts: TransitionSystem,
    pub params: Vec<Var>,
    /// Bool predicate over the parameters alone.
    pub domain: Expr,
}

/// Discharge options: solver configuration only. The
/// default is the standing z3+cvc5 pair; the
/// convenience entry points read the environment.
#[derive(Clone, Debug)]
pub struct ParametricOptions {
    pub solver: SolverConfig,
}

impl Default for ParametricOptions {
    fn default() -> Self {
        ParametricOptions {
            solver: SolverConfig::default_pair(),
        }
    }
}

/// One discharged leg (`domain` / `base` / `safety` /
/// `step` / `bmc`) with its solver results.
#[derive(Clone, Debug)]
pub struct ParametricObligation {
    pub name: &'static str,
    pub results: Vec<SolverResult>,
}

/// A concretely replayed induction witness: parameter
/// values in the domain and a model breaking `leg`.
/// This is not a reachable counterexample -- see the
/// module docs.
#[derive(Clone, Debug)]
pub struct ParametricWitness {
    pub leg: &'static str,
    pub parameters: BTreeMap<String, u128>,
    pub model: BTreeMap<String, u128>,
}

impl ParametricWitness {
    pub fn summary(&self) -> String {
        let params = self
            .parameters
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "induction witness on leg `{}` at {params} (not a reachable counterexample)",
            self.leg
        )
    }
}

#[derive(Clone, Debug)]
pub enum ParametricVerdict {
    /// Base / safety / step discharged for every
    /// parameter value in a satisfiable domain.
    Proven,
    NotProven(ParametricWitness),
    /// The domain has no parameter value: nothing was
    /// proved, and the report says so instead of
    /// claiming a vacuous proof.
    VacuousDomain,
    /// Solver Unknown, or a SAT witness that did not
    /// replay; reason named. Never a proof.
    Unknown(String),
}

/// Parametric safety result: verdict, every discharged
/// leg, and the assumptions the verdict is modulo.
#[derive(Clone, Debug)]
pub struct ParametricReport {
    pub verdict: ParametricVerdict,
    pub parameters: Vec<Var>,
    pub obligations: Vec<ParametricObligation>,
    pub assumptions: Vec<String>,
    pub solver_description: String,
}

impl ParametricReport {
    pub fn proven(&self) -> bool {
        matches!(self.verdict, ParametricVerdict::Proven)
    }
    pub fn summary(&self) -> String {
        let params = self
            .parameters
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let head = match &self.verdict {
            ParametricVerdict::Proven => {
                format!("parametric safety proven for all {params} in domain")
            }
            ParametricVerdict::NotProven(w) => {
                format!("parametric safety not proven: {}", w.summary())
            }
            ParametricVerdict::VacuousDomain => {
                format!("parametric domain over {params} is empty: nothing proven")
            }
            ParametricVerdict::Unknown(why) => {
                format!("parametric safety unknown: {why}")
            }
        };
        format!("{head}; {}", self.solver_description)
    }
}

/// A concretely replayed bounded counterexample:
/// parameter values in the domain, `states[0]` is the
/// instantiated init, each `inputs[i]` legally steps
/// `states[i]` to `states[i + 1]`, and `bad` first
/// holds on tick `bad_cycle`.
#[derive(Clone, Debug)]
pub struct ParametricCounterexample {
    pub parameters: BTreeMap<String, u128>,
    pub states: Vec<BTreeMap<String, u128>>,
    pub inputs: Vec<BTreeMap<String, u128>>,
    pub bad_cycle: usize,
}

impl ParametricCounterexample {
    pub fn summary(&self) -> String {
        let params = self
            .parameters
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "counterexample at {params}: bad on tick {} of {}",
            self.bad_cycle,
            self.inputs.len()
        )
    }
}

#[derive(Clone, Debug)]
pub enum ParametricBmcVerdict {
    /// No bad tick within the depth, for any parameter
    /// value in the domain. Bounded, not unbounded
    /// safety.
    NoBadWithinBound,
    Counterexample(ParametricCounterexample),
    VacuousDomain,
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct ParametricBmcReport {
    pub verdict: ParametricBmcVerdict,
    pub depth: usize,
    pub parameters: Vec<Var>,
    pub obligations: Vec<ParametricObligation>,
    pub assumptions: Vec<String>,
    pub solver_description: String,
}

impl ParametricBmcReport {
    pub fn summary(&self) -> String {
        let head = match &self.verdict {
            ParametricBmcVerdict::NoBadWithinBound => format!(
                "parametric BMC: no bad tick within {} ticks for any parameter in domain",
                self.depth
            ),
            ParametricBmcVerdict::Counterexample(cex) => {
                format!("parametric BMC {}", cex.summary())
            }
            ParametricBmcVerdict::VacuousDomain => {
                "parametric BMC: domain is empty: nothing checked".to_string()
            }
            ParametricBmcVerdict::Unknown(why) => {
                format!("parametric BMC unknown: {why}")
            }
        };
        format!("{head}; {}", self.solver_description)
    }
}

fn refuse(msg: String) -> String {
    format!("parametric: {msg} (refused by name)")
}

fn scalar_sort(sort: Sort, what: &str) -> Result<(), String> {
    match sort {
        Sort::Bool | Sort::Int => Ok(()),
        Sort::Bv(w) if (1..=128).contains(&w) => Ok(()),
        Sort::Bv(w) => Err(refuse(format!("{what} has bit width {w} outside 1..=128"))),
        Sort::Data(name) => Err(refuse(format!(
            "{what} has datatype sort `{name}`; parameters and template state are scalar"
        ))),
    }
}

/// Free variables with a sort-conflict check: the same
/// name at two sorts is an encoder bug, named here
/// rather than left to a solver parse error.
fn collect_vars(e: &Expr, out: &mut BTreeMap<String, Sort>) -> Result<(), String> {
    match e {
        Expr::Bool(_) | Expr::Bv(..) => Ok(()),
        Expr::Var(n, s) => match out.get(n) {
            Some(prev) if prev != s => Err(refuse(format!(
                "variable `{n}` used at sorts {prev:?} and {s:?}"
            ))),
            _ => {
                out.insert(n.clone(), *s);
                Ok(())
            }
        },
        Expr::Not(a) | Expr::BvNot(a) | Expr::BvNeg(a) | Expr::ZExt(a, _)
        | Expr::SExt(a, _) | Expr::Extract(a, ..) => collect_vars(a, out),
        Expr::And(v) | Expr::Or(v) => v.iter().try_for_each(|e| collect_vars(e, out)),
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => {
            collect_vars(a, out)?;
            collect_vars(b, out)
        }
        Expr::Ite(c, a, b) => {
            collect_vars(c, out)?;
            collect_vars(a, out)?;
            collect_vars(b, out)
        }
        Expr::App(name, _, _) => Err(refuse(format!(
            "spec application `{name}` in a parametric template; \
             no definition environment rides on these queries"
        ))),
        Expr::DataApp(name, _, _) => Err(refuse(format!(
            "datatype application `{name}` in a parametric template"
        ))),
        Expr::Forall(..) | Expr::Exists(..) => Err(refuse(
            "quantifier in a parametric template, domain, invariant, or bad".into(),
        )),
    }
}

fn validate_expr(
    e: &Expr,
    allowed: &BTreeMap<String, Sort>,
    what: &str,
    expected: Option<Sort>,
) -> Result<(), String> {
    if let Some(sort) = expected {
        if e.sort() != sort {
            return Err(refuse(format!(
                "{what} has sort {:?}, expected {sort:?}",
                e.sort()
            )));
        }
    }
    scalar_sort(e.sort(), what)?;
    let mut vars = BTreeMap::new();
    collect_vars(e, &mut vars).map_err(|msg| format!("{what}: {msg}"))?;
    for (name, sort) in &vars {
        match allowed.get(name) {
            None => {
                return Err(refuse(format!(
                    "{what} reads `{name}`, which is not in scope there"
                )))
            }
            Some(want) if want != sort => {
                return Err(refuse(format!(
                    "{what} reads `{name}` at sort {sort:?}, declared {want:?}"
                )))
            }
            _ => {}
        }
    }
    Ok(())
}

struct Census {
    params: BTreeMap<String, Sort>,
    state: BTreeMap<String, Sort>,
    inputs: BTreeMap<String, Sort>,
    step: BTreeMap<String, Sort>,
}

impl ParametricSystem {
    /// Validate the template census and build the system.
    pub fn new(
        ts: TransitionSystem,
        params: Vec<Var>,
        domain: Expr,
    ) -> Result<ParametricSystem, String> {
        let sys = ParametricSystem { ts, params, domain };
        sys.validate()?;
        Ok(sys)
    }

    pub fn parameter_names(&self) -> Vec<&str> {
        self.params.iter().map(|p| p.name.as_str()).collect()
    }

    fn census(&self) -> Result<Census, String> {
        if self.params.is_empty() {
            return Err(refuse(
                "no parameters; a parametric proof needs at least one".into(),
            ));
        }
        let mut params = BTreeMap::new();
        for p in &self.params {
            if p.name.is_empty() || p.name.contains('@') || p.name.contains('#') {
                return Err(refuse(format!(
                    "parameter name `{}` is empty or carries a cycle/SSA marker",
                    p.name
                )));
            }
            scalar_sort(p.sort, &format!("parameter `{}`", p.name))?;
            if params.insert(p.name.clone(), p.sort).is_some() {
                return Err(refuse(format!("duplicate parameter `{}`", p.name)));
            }
        }
        let mut state = BTreeMap::new();
        for v in &self.ts.state {
            if v.name.contains('@') {
                return Err(refuse(format!(
                    "state variable `{}` carries a cycle marker",
                    v.name
                )));
            }
            scalar_sort(v.sort, &format!("state variable `{}`", v.name))?;
            if params.contains_key(&v.name) {
                return Err(refuse(format!(
                    "state variable `{}` collides with a parameter of the same name",
                    v.name
                )));
            }
            if state.insert(v.name.clone(), v.sort).is_some() {
                return Err(refuse(format!("duplicate state variable `{}`", v.name)));
            }
        }
        let mut inputs = BTreeMap::new();
        for v in &self.ts.inputs {
            if v.name.contains('@') {
                return Err(refuse(format!(
                    "input variable `{}` carries a cycle marker",
                    v.name
                )));
            }
            scalar_sort(v.sort, &format!("input variable `{}`", v.name))?;
            if params.contains_key(&v.name) || state.contains_key(&v.name) {
                return Err(refuse(format!(
                    "input variable `{}` collides with a parameter or state variable",
                    v.name
                )));
            }
            if inputs.insert(v.name.clone(), v.sort).is_some() {
                return Err(refuse(format!("duplicate input variable `{}`", v.name)));
            }
        }
        let mut step = BTreeMap::new();
        for a in &self.ts.step {
            if a.target.contains('@') {
                return Err(refuse(format!(
                    "step target `{}` carries a cycle marker",
                    a.target
                )));
            }
            scalar_sort(a.sort, &format!("step target `{}`", a.target))?;
            if params.contains_key(&a.target)
                || state.contains_key(&a.target)
                || inputs.contains_key(&a.target)
            {
                return Err(refuse(format!(
                    "step target `{}` collides with a parameter, state, or input variable",
                    a.target
                )));
            }
            if step.insert(a.target.clone(), a.sort).is_some() {
                return Err(refuse(format!("duplicate step target `{}`", a.target)));
            }
        }
        Ok(Census {
            params,
            state,
            inputs,
            step,
        })
    }

    /// Whole-template validation: census, scoping, and
    /// sorts of every expression the discharge touches.
    pub fn validate(&self) -> Result<(), String> {
        let census = self.census()?;
        validate_expr(&self.domain, &census.params, "domain", Some(Sort::Bool))?;

        let mut tick_scope = census.params.clone();
        tick_scope.extend(census.state.iter().map(|(n, s)| (n.clone(), *s)));
        tick_scope.extend(census.inputs.iter().map(|(n, s)| (n.clone(), *s)));

        // Init: exactly the state census, over parameters
        // alone (a parameter-dependent reset value is the
        // point; a state-dependent one is not an init).
        let mut seen = BTreeSet::new();
        for (name, expr) in &self.ts.init {
            let sort = census.state.get(name).ok_or_else(|| {
                refuse(format!("init entry `{name}` is not a state variable"))
            })?;
            if !seen.insert(name.clone()) {
                return Err(refuse(format!("duplicate init entry `{name}`")));
            }
            validate_expr(expr, &census.params, &format!("init of `{name}`"), Some(*sort))?;
        }
        if seen.len() != census.state.len() {
            let missing: Vec<&str> = census
                .state
                .keys()
                .filter(|n| !seen.contains(*n))
                .map(|n| n.as_str())
                .collect();
            return Err(refuse(format!(
                "init is missing state variable(s) {}",
                missing.join(", ")
            )));
        }

        // Step SSA: each assignment reads parameters,
        // state, inputs, and earlier targets only.
        let mut scope = tick_scope.clone();
        for a in &self.ts.step {
            validate_expr(
                &a.expr,
                &scope,
                &format!("step assignment `{}`", a.target),
                Some(a.sort),
            )?;
            scope.insert(a.target.clone(), a.sort);
        }
        for (i, c) in self.ts.constraints.iter().enumerate() {
            validate_expr(c, &scope, &format!("constraint[{i}]"), Some(Sort::Bool))?;
        }

        // Next state: exactly the state census, over the
        // tick scope.
        let mut seen = BTreeSet::new();
        for (name, expr) in &self.ts.next_state {
            let sort = census.state.get(name).ok_or_else(|| {
                refuse(format!("next-state entry `{name}` is not a state variable"))
            })?;
            if !seen.insert(name.clone()) {
                return Err(refuse(format!("duplicate next-state entry `{name}`")));
            }
            validate_expr(
                expr,
                &scope,
                &format!("next state of `{name}`"),
                Some(*sort),
            )?;
        }
        if seen.len() != census.state.len() {
            let missing: Vec<&str> = census
                .state
                .keys()
                .filter(|n| !seen.contains(*n))
                .map(|n| n.as_str())
                .collect();
            return Err(refuse(format!(
                "next state is missing state variable(s) {}",
                missing.join(", ")
            )));
        }

        if !self.ts.post_commit.is_empty() {
            let mut seen = BTreeSet::new();
            for (name, expr) in &self.ts.post_commit {
                let sort = census.state.get(name).ok_or_else(|| {
                    refuse(format!("post-commit entry `{name}` is not a state variable"))
                })?;
                if !seen.insert(name.clone()) {
                    return Err(refuse(format!("duplicate post-commit entry `{name}`")));
                }
                validate_expr(
                    expr,
                    &scope,
                    &format!("post-commit value of `{name}`"),
                    Some(*sort),
                )?;
            }
            if seen.len() != census.state.len() {
                return Err(refuse(
                    "post-commit entries do not cover the whole state census".into(),
                ));
            }
        }
        for (name, expr) in &self.ts.outputs {
            validate_expr(expr, &scope, &format!("output `{name}`"), None)?;
        }
        for (name, expr) in &self.ts.leaves {
            validate_expr(expr, &scope, &format!("leaf `{name}`"), None)?;
        }
        for (class, expr) in &self.ts.obligations {
            validate_expr(
                expr,
                &scope,
                &format!("obligation `{class}`"),
                Some(Sort::Bool),
            )?;
        }
        if let Some(inv) = &self.ts.auto_invariant {
            let mut inv_scope = census.params.clone();
            inv_scope.extend(census.state.iter().map(|(n, s)| (n.clone(), *s)));
            validate_expr(inv, &inv_scope, "auto-invariant", Some(Sort::Bool))?;
        }
        Ok(())
    }

    fn tick_scope(&self, census: &Census) -> BTreeMap<String, Sort> {
        let mut scope = census.params.clone();
        scope.extend(census.state.iter().map(|(n, s)| (n.clone(), *s)));
        scope.extend(census.inputs.iter().map(|(n, s)| (n.clone(), *s)));
        scope.extend(census.step.iter().map(|(n, s)| (n.clone(), *s)));
        scope
    }

    fn validate_invariant_bad(&self, invariant: &Expr, bad: &Expr) -> Result<(), String> {
        let census = self.census()?;
        let mut inv_scope = census.params.clone();
        inv_scope.extend(census.state.iter().map(|(n, s)| (n.clone(), *s)));
        validate_expr(invariant, &inv_scope, "invariant", Some(Sort::Bool))?;
        validate_expr(bad, &self.tick_scope(&census), "bad", Some(Sort::Bool))
    }

    pub(crate) fn validate_bad(&self, bad: &Expr) -> Result<(), String> {
        let census = self.census()?;
        validate_expr(bad, &self.tick_scope(&census), "bad", Some(Sort::Bool))
    }

    /// Substitute concrete parameter values, recovering
    /// an ordinary transition system. Values must cover
    /// exactly the parameters, fit their sorts, and lie
    /// in the domain; anything else refuses by name.
    pub fn instantiate(
        &self,
        values: &BTreeMap<String, u128>,
    ) -> Result<TransitionSystem, String> {
        self.validate()?;
        for name in values.keys() {
            if !self.params.iter().any(|p| &p.name == name) {
                return Err(refuse(format!(
                    "instantiation value for `{name}`, which is not a parameter"
                )));
            }
        }
        let mut map: BTreeMap<String, Expr> = BTreeMap::new();
        for p in &self.params {
            let value = values.get(&p.name).copied().ok_or_else(|| {
                refuse(format!("instantiation is missing parameter `{}`", p.name))
            })?;
            let literal = match p.sort {
                Sort::Bool => {
                    if value > 1 {
                        return Err(refuse(format!(
                            "parameter `{}` is Bool, value {value} does not fit",
                            p.name
                        )));
                    }
                    Expr::Bool(value != 0)
                }
                Sort::Int => Expr::int(value as i128),
                Sort::Bv(w) => {
                    if w < 128 && value >= (1u128 << w) {
                        return Err(refuse(format!(
                            "parameter `{}` is {w}-bit, value {value} does not fit",
                            p.name
                        )));
                    }
                    Expr::bv(value, w)
                }
                Sort::Data(name) => {
                    return Err(refuse(format!(
                        "parameter `{}` has datatype sort `{name}`",
                        p.name
                    )))
                }
            };
            map.insert(p.name.clone(), literal);
        }
        if self.domain.eval(values) == 0 {
            let shown = self
                .params
                .iter()
                .map(|p| format!("{}={}", p.name, values[&p.name]))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(refuse(format!(
                "instantiation {shown} lies outside the domain"
            )));
        }
        let sub = |e: &Expr| e.subst(&map);
        let pairs = |v: &[(String, Expr)]| -> Vec<(String, Expr)> {
            v.iter().map(|(n, e)| (n.clone(), sub(e))).collect()
        };
        let shown = self
            .params
            .iter()
            .map(|p| {
                let v = values[&p.name];
                if p.sort == Sort::Int {
                    format!("{}={}", p.name, v as i128)
                } else {
                    format!("{}={v}", p.name)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut assumptions = self.ts.assumptions.clone();
        assumptions.push(format!("parametric instantiation {shown}"));
        let mut shapes = self.ts.shapes.clone();
        shapes.push("parametric-instance".to_string());
        Ok(TransitionSystem {
            name: format!("{}[{shown}]", self.ts.name),
            state: self.ts.state.clone(),
            inputs: self.ts.inputs.clone(),
            init: pairs(&self.ts.init),
            step: self
                .ts
                .step
                .iter()
                .map(|a| crate::ts::Assign {
                    target: a.target.clone(),
                    sort: a.sort,
                    expr: sub(&a.expr),
                })
                .collect(),
            constraints: self.ts.constraints.iter().map(&sub).collect(),
            next_state: pairs(&self.ts.next_state),
            post_commit: pairs(&self.ts.post_commit),
            outputs: pairs(&self.ts.outputs),
            leaves: self
                .ts
                .leaves
                .iter()
                .map(|(n, e)| (n.clone(), sub(e)))
                .collect(),
            obligations: pairs(&self.ts.obligations),
            auto_invariant: self.ts.auto_invariant.as_ref().map(&sub),
            schedule: self.ts.schedule.clone(),
            assumptions,
            shapes,
        })
    }

    /// Rename a one-tick expression to cycle `t`:
    /// state / inputs / step internals gain `@t`,
    /// parameters keep their name (same value every
    /// cycle -- the whole point).
    pub(crate) fn at_cycle(&self, e: &Expr, t: usize) -> Expr {
        let params: BTreeSet<&str> = self.params.iter().map(|p| p.name.as_str()).collect();
        e.rename(&|n| {
            if params.contains(n) {
                n.to_string()
            } else {
                format!("{n}@{t}")
            }
        })
    }

    pub(crate) fn assert_init(&self, q: &mut Query) {
        for (name, expr) in &self.ts.init {
            let sort = self
                .ts
                .state
                .iter()
                .find(|v| &v.name == name)
                .expect("validated init")
                .sort;
            q.assert(Expr::eq(Expr::var(format!("{name}@0"), sort), expr.clone()));
        }
    }

    pub(crate) fn assert_tick(&self, q: &mut Query, t: usize) {
        for a in &self.ts.step {
            q.assert(Expr::eq(
                Expr::var(format!("{}@{t}", a.target), a.sort),
                self.at_cycle(&a.expr, t),
            ));
        }
        for c in &self.ts.constraints {
            q.assert(self.at_cycle(c, t));
        }
        for (name, expr) in &self.ts.next_state {
            let sort = self
                .ts
                .state
                .iter()
                .find(|v| &v.name == name)
                .expect("validated next state")
                .sort;
            q.assert(Expr::eq(
                Expr::var(format!("{name}@{}", t + 1), sort),
                self.at_cycle(expr, t),
            ));
        }
    }

    fn parameters_from_model(&self, model: &BTreeMap<String, u128>) -> BTreeMap<String, u128> {
        // A parameter the leg query never mentions (or a
        // don't-care the solver omits) takes 0; the
        // concrete replay then decides whether the
        // witness is real, domain included.
        self.params
            .iter()
            .map(|p| (p.name.clone(), model.get(&p.name).copied().unwrap_or(0)))
            .collect()
    }
}

enum Discharge {
    Sat(BTreeMap<String, u128>),
    Unsat,
    Unknown,
}

fn discharge(
    options: &ParametricOptions,
    obligations: &mut Vec<ParametricObligation>,
    name: &'static str,
    q: &Query,
) -> Result<Discharge, String> {
    let results = options.solver.check(q)?;
    let need = match options.solver.policy {
        AgreementPolicy::PairRequired => 2,
        AgreementPolicy::SingleEngine => 1,
    };
    let sat = results.iter().filter(|r| r.is_sat()).count();
    let unsat = results.iter().filter(|r| r.is_unsat()).count();
    let outcome = if sat >= need && unsat == 0 {
        Discharge::Sat(
            results
                .iter()
                .filter_map(|r| r.model().cloned())
                .next()
                .unwrap_or_default(),
        )
    } else if unsat >= need && sat == 0 {
        Discharge::Unsat
    } else {
        Discharge::Unknown
    };
    obligations.push(ParametricObligation { name, results });
    Ok(outcome)
}

/// Domain leg shared by both routes. `Ok(true)` =
/// satisfiable, proceed; `Ok(false)` = empty domain.
fn domain_leg(
    sys: &ParametricSystem,
    options: &ParametricOptions,
    obligations: &mut Vec<ParametricObligation>,
) -> Result<Option<bool>, String> {
    let mut q = Query::new();
    q.assert(sys.domain.clone());
    match discharge(options, obligations, "domain", &q)? {
        Discharge::Sat(_) => Ok(Some(true)),
        Discharge::Unsat => Ok(Some(false)),
        Discharge::Unknown => Ok(None),
    }
}

fn eval_with_params(
    e: &Expr,
    params: &BTreeMap<String, u128>,
    env: &BTreeMap<String, u128>,
) -> u128 {
    let mut full = params.clone();
    full.extend(env.iter().map(|(n, v)| (n.clone(), *v)));
    e.eval(&full)
}

/// Replay an induction witness concretely. Returns the
/// witness on success, or the replay failure reason.
fn replay_witness(
    sys: &ParametricSystem,
    leg: &'static str,
    invariant: &Expr,
    bad: &Expr,
    model: &BTreeMap<String, u128>,
) -> Result<ParametricWitness, String> {
    let parameters = sys.parameters_from_model(model);
    let inst = sys
        .instantiate(&parameters)
        .map_err(|e| format!("witness parameters do not instantiate: {e}"))?;
    let witness = ParametricWitness {
        leg,
        parameters: parameters.clone(),
        model: model.clone(),
    };
    if leg == "base" {
        let init = inst.initial_state();
        if eval_with_params(invariant, &parameters, &init) != 0 {
            return Err("base witness init state satisfies the invariant".into());
        }
        return Ok(witness);
    }
    let state: BTreeMap<String, u128> = sys
        .ts
        .state
        .iter()
        .map(|v| {
            (
                v.name.clone(),
                model.get(&format!("{}@0", v.name)).copied().unwrap_or(0),
            )
        })
        .collect();
    let inputs: BTreeMap<String, u128> = sys
        .ts
        .inputs
        .iter()
        .map(|v| {
            (
                v.name.clone(),
                model.get(&format!("{}@0", v.name)).copied().unwrap_or(0),
            )
        })
        .collect();
    let (env, next, _outputs, legal, _violated) = inst.eval_tick(&state, &inputs);
    if !legal {
        return Err("witness tick violates a legality constraint".into());
    }
    if eval_with_params(invariant, &parameters, &state) == 0 {
        return Err("witness state does not satisfy the invariant".into());
    }
    let bad_holds = eval_with_params(bad, &parameters, &env) != 0;
    match leg {
        "safety" => {
            if !bad_holds {
                return Err("safety witness tick is not bad".into());
            }
        }
        "step" => {
            if bad_holds {
                return Err("step witness tick is bad".into());
            }
            if eval_with_params(invariant, &parameters, &next) != 0 {
                return Err("step witness next state satisfies the invariant".into());
            }
        }
        other => return Err(format!("unknown leg `{other}`")),
    }
    Ok(witness)
}

/// Prove safety for every parameter value in the domain
/// by induction. Solver configuration from the
/// environment; see [`prove_safety_parametric_with`].
pub fn prove_safety_parametric(
    sys: &ParametricSystem,
    invariant: &Expr,
    bad: &Expr,
) -> Result<ParametricReport, String> {
    let mut options = ParametricOptions::default();
    options.solver = SolverConfig::from_env()?;
    prove_safety_parametric_with(sys, invariant, bad, &options)
}

/// [`prove_safety_parametric`] with explicit options.
pub fn prove_safety_parametric_with(
    sys: &ParametricSystem,
    invariant: &Expr,
    bad: &Expr,
    options: &ParametricOptions,
) -> Result<ParametricReport, String> {
    options.solver.check_shape()?;
    sys.validate()?;
    sys.validate_invariant_bad(invariant, bad)?;
    let mut obligations = Vec::new();
    let report = |verdict: ParametricVerdict, obligations: Vec<ParametricObligation>| {
        ParametricReport {
            verdict,
            parameters: sys.params.clone(),
            obligations,
            assumptions: sys.ts.assumptions.clone(),
            solver_description: options.solver.describe(),
        }
    };
    match domain_leg(sys, options, &mut obligations)? {
        Some(true) => {}
        Some(false) => return Ok(report(ParametricVerdict::VacuousDomain, obligations)),
        None => {
            return Ok(report(
                ParametricVerdict::Unknown(
                    "domain leg undecided under the agreement policy".into(),
                ),
                obligations,
            ))
        }
    }
    // base: domain /\ init(N) /\ !invariant(N)
    let mut q = Query::new();
    q.assert(sys.domain.clone());
    sys.assert_init(&mut q);
    q.assert(sys.at_cycle(invariant, 0).not());
    match discharge(options, &mut obligations, "base", &q)? {
        Discharge::Unsat => {}
        Discharge::Sat(model) => {
            let verdict = match replay_witness(sys, "base", invariant, bad, &model) {
                Ok(w) => ParametricVerdict::NotProven(w),
                Err(why) => ParametricVerdict::Unknown(format!(
                    "base leg SAT but witness did not replay: {why}"
                )),
            };
            return Ok(report(verdict, obligations));
        }
        Discharge::Unknown => {
            return Ok(report(
                ParametricVerdict::Unknown(
                    "base leg undecided under the agreement policy".into(),
                ),
                obligations,
            ))
        }
    }
    // safety: domain /\ invariant(N) /\ tick(N) /\ bad(N)
    let mut q = Query::new();
    q.assert(sys.domain.clone());
    q.assert(sys.at_cycle(invariant, 0));
    sys.assert_tick(&mut q, 0);
    q.assert(sys.at_cycle(bad, 0));
    match discharge(options, &mut obligations, "safety", &q)? {
        Discharge::Unsat => {}
        Discharge::Sat(model) => {
            let verdict = match replay_witness(sys, "safety", invariant, bad, &model) {
                Ok(w) => ParametricVerdict::NotProven(w),
                Err(why) => ParametricVerdict::Unknown(format!(
                    "safety leg SAT but witness did not replay: {why}"
                )),
            };
            return Ok(report(verdict, obligations));
        }
        Discharge::Unknown => {
            return Ok(report(
                ParametricVerdict::Unknown(
                    "safety leg undecided under the agreement policy".into(),
                ),
                obligations,
            ))
        }
    }
    // step: domain /\ invariant(N) /\ tick(N) /\ !bad(N)
    //       /\ !invariant'(N)
    let mut q = Query::new();
    q.assert(sys.domain.clone());
    q.assert(sys.at_cycle(invariant, 0));
    sys.assert_tick(&mut q, 0);
    q.assert(sys.at_cycle(bad, 0).not());
    q.assert(sys.at_cycle(invariant, 1).not());
    match discharge(options, &mut obligations, "step", &q)? {
        Discharge::Unsat => Ok(report(ParametricVerdict::Proven, obligations)),
        Discharge::Sat(model) => {
            let verdict = match replay_witness(sys, "step", invariant, bad, &model) {
                Ok(w) => ParametricVerdict::NotProven(w),
                Err(why) => ParametricVerdict::Unknown(format!(
                    "step leg SAT but witness did not replay: {why}"
                )),
            };
            Ok(report(verdict, obligations))
        }
        Discharge::Unknown => Ok(report(
            ParametricVerdict::Unknown(
                "step leg undecided under the agreement policy".into(),
            ),
            obligations,
        )),
    }
}

/// Bounded parametric check: no bad tick within `depth`
/// ticks for any parameter in the domain, or a replayed
/// counterexample naming the parameter values. Solver
/// configuration from the environment.
pub fn check_parametric_bmc(
    sys: &ParametricSystem,
    depth: usize,
    bad: &Expr,
) -> Result<ParametricBmcReport, String> {
    let mut options = ParametricOptions::default();
    options.solver = SolverConfig::from_env()?;
    check_parametric_bmc_with(sys, depth, bad, &options)
}

/// [`check_parametric_bmc`] with explicit options.
pub fn check_parametric_bmc_with(
    sys: &ParametricSystem,
    depth: usize,
    bad: &Expr,
    options: &ParametricOptions,
) -> Result<ParametricBmcReport, String> {
    if depth == 0 || depth > 128 {
        return Err(refuse(format!("BMC depth {depth} outside 1..=128")));
    }
    options.solver.check_shape()?;
    sys.validate()?;
    sys.validate_bad(bad)?;
    let mut obligations = Vec::new();
    let report = |verdict: ParametricBmcVerdict, obligations: Vec<ParametricObligation>| {
        ParametricBmcReport {
            verdict,
            depth,
            parameters: sys.params.clone(),
            obligations,
            assumptions: sys.ts.assumptions.clone(),
            solver_description: options.solver.describe(),
        }
    };
    match domain_leg(sys, options, &mut obligations)? {
        Some(true) => {}
        Some(false) => {
            return Ok(report(ParametricBmcVerdict::VacuousDomain, obligations))
        }
        None => {
            return Ok(report(
                ParametricBmcVerdict::Unknown(
                    "domain leg undecided under the agreement policy".into(),
                ),
                obligations,
            ))
        }
    }
    let mut q = Query::new();
    q.assert(sys.domain.clone());
    sys.assert_init(&mut q);
    for t in 0..depth {
        sys.assert_tick(&mut q, t);
    }
    q.assert(Expr::or(
        (0..depth).map(|t| sys.at_cycle(bad, t)).collect(),
    ));
    match discharge(options, &mut obligations, "bmc", &q)? {
        Discharge::Unsat => Ok(report(
            ParametricBmcVerdict::NoBadWithinBound,
            obligations,
        )),
        Discharge::Unknown => Ok(report(
            ParametricBmcVerdict::Unknown(
                "BMC leg undecided under the agreement policy".into(),
            ),
            obligations,
        )),
        Discharge::Sat(model) => {
            let verdict = match replay_counterexample(sys, depth, bad, &model) {
                Ok(cex) => ParametricBmcVerdict::Counterexample(cex),
                Err(why) => ParametricBmcVerdict::Unknown(format!(
                    "BMC leg SAT but counterexample did not replay: {why}"
                )),
            };
            Ok(report(verdict, obligations))
        }
    }
}

fn replay_counterexample(
    sys: &ParametricSystem,
    depth: usize,
    bad: &Expr,
    model: &BTreeMap<String, u128>,
) -> Result<ParametricCounterexample, String> {
    let parameters = sys.parameters_from_model(model);
    let inst = sys
        .instantiate(&parameters)
        .map_err(|e| format!("counterexample parameters do not instantiate: {e}"))?;
    let mut state = inst.initial_state();
    // Model state at cycle 0 must agree with init where
    // the solver reported it.
    for v in &sys.ts.state {
        if let Some(reported) = model.get(&format!("{}@0", v.name)) {
            if state.get(&v.name) != Some(reported) {
                return Err(format!(
                    "model init state `{}` disagrees with instantiated init",
                    v.name
                ));
            }
        }
    }
    let mut states = vec![state.clone()];
    let mut inputs = Vec::new();
    let mut bad_cycle = None;
    for t in 0..depth {
        let tick_inputs: BTreeMap<String, u128> = sys
            .ts
            .inputs
            .iter()
            .map(|v| {
                (
                    v.name.clone(),
                    model.get(&format!("{}@{t}", v.name)).copied().unwrap_or(0),
                )
            })
            .collect();
        let (env, next, _outputs, legal, _violated) = inst.eval_tick(&state, &tick_inputs);
        if !legal {
            return Err(format!("counterexample tick {t} violates a legality constraint"));
        }
        if bad_cycle.is_none() && eval_with_params(bad, &parameters, &env) != 0 {
            bad_cycle = Some(t);
        }
        for v in &sys.ts.state {
            if let Some(reported) = model.get(&format!("{}@{}", v.name, t + 1)) {
                if next.get(&v.name) != Some(reported) {
                    return Err(format!(
                        "model state `{}` at cycle {} disagrees with concrete next state",
                        v.name,
                        t + 1
                    ));
                }
            }
        }
        inputs.push(tick_inputs);
        states.push(next.clone());
        state = next;
    }
    let bad_cycle = bad_cycle.ok_or_else(|| {
        "counterexample trace is not bad on any tick".to_string()
    })?;
    Ok(ParametricCounterexample {
        parameters,
        states,
        inputs,
        bad_cycle,
    })
}
