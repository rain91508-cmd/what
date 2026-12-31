//! Ranking-function synthesis (2026-12-28).
//!
//! The liveness discharges in `crate::ltl` and
//! `crate::buchi` take a user-supplied ranking
//! expression: the proof burden automation had not
//! removed. This module synthesizes that expression
//! for the common shape -- a *linear* combination of
//! state features -- by counterexample-guided inductive
//! synthesis (CEGIS):
//!
//! - Basis features are derived from boundary state:
//!   Int variables as themselves, BV variables by exact
//!   unsigned bit decomposition (width <= 64), Bool
//!   variables as indicators, and Bool-gated numeric
//!   features `ite(b, f, 0)` (phase-gated countdowns).
//!   With `nonlinear_basis`, quadratic monomials of the
//!   numeric features join the basis -- squares `f * f`,
//!   cross products `f * g`, and Bool-gated squares
//!   `ite(b, f * f, 0)` -- so ranks no linear form can
//!   spell (an unbounded reload `x := y` under a `y`
//!   countdown needs `y * y`) are inside the template.
//!   It is opt-in: nonlinear arithmetic can turn solver
//!   legs Unknown where the linear template discharges,
//!   and the wider basis changes which simple rank is
//!   found first. The user may also add basis
//!   expressions or replace the state basis entirely.
//! - The template is `rank = c0 + sum c_i * f_i` with
//!   bounded integer coefficients. Coefficient bounds
//!   escalate (1, 2, 4, ...) up to the configured cap,
//!   so simple ranks are found before weighted ones.
//! - Each candidate is checked against the negated
//!   rank obligations (bounded below; strictly
//!   decreasing, or for Büchi: decreasing on wrapping
//!   transitions and nonincreasing on others). A SAT
//!   model is a concrete transition the candidate
//!   mishandles; its feature values become a linear
//!   constraint on the coefficients, and the loop
//!   repeats. Samples are validated concretely against
//!   the current candidate before they constrain the
//!   search, so a solver/model parsing artifact can
//!   waste iterations but never manufacture a proof.
//! - A candidate that survives is minimized (constant
//!   lowered by binary search, coefficients stepped
//!   toward zero while the obligations still hold) and
//!   then discharged by the existing pair-required
//!   provers (`prove_eventually_ranked` /
//!   `prove_ltl_buchi`), invariant legs included. The
//!   search is never its own proof: `Proven` means the
//!   standing two-engine discharge passed with the
//!   synthesized rank.
//!
//! Verdicts are named and bounded, never silent:
//! `NoRankWithinTemplate` means the accumulated samples
//! prove no coefficient vector inside the configured
//! bounds satisfies the rank obligations -- it is a
//! statement about the template, not about the
//! property (a higher-degree rank, a wider
//! coefficient, `nonlinear_basis`, a lexicographic
//! tuple, or a user basis feature may still exist). `Unknown` names the
//! cap or solver
//! result that stopped the search. A synthesized rank
//! whose invariant legs do not discharge is returned
//! with the failed proof and an `Unknown` verdict
//! naming the invariant, never as proven.
//!
//! Lexicographic synthesis
//! (`synthesize_eventually_rank_lexicographic` /
//! `synthesize_buchi_rank_lexicographic`) searches a
//! tuple of linear components over the same basis by
//! the same CEGIS loop: a decrease sample constrains
//! the coefficient matrix by the lexicographic
//! condition itself (earlier components equal up to
//! the first that strictly decreases), so nested
//! countdowns whose inner reload is unbounded --
//! where no scalar linear rank exists at any weight,
//! only a quadratic or a tuple -- are inside the
//! template. The coefficient solve prefers sparse
//! nonnegative tuples (total-coefficient budget
//! escalating on UNSAT, unrestricted fallback when
//! the samples prove the preference dead), which is
//! what makes the search converge on canonical
//! tuples instead of wandering. Discharge is
//! pair-required through
//! `prove_eventually_ranked_lexicographic` /
//! `prove_ltl_buchi`'s tuple legs; the search is
//! never its own proof, and `NoRankWithinTemplate`
//! is the same bounded-template statement, now over
//! tuples of the requested length.
//!
//! Büchi synthesis (`synthesize_buchi_rank`) uses a
//! piecewise-linear product potential: features are
//! gated per automaton state (`ite(__buchi_state == s,
//! f, 0)` plus a per-state indicator), so the
//! constant-before-commitment / countdown-after shape
//! is inside the template. Feature count is
//! `states * (basis + 1)` and capped by name.
//!
//! Boundaries: BV features are unsigned (a signed
//! countdown needs a user basis feature); datatype
//! state and BV width > 64 contribute no feature, and
//! BV width > 16 no automatic nonlinear feature (the
//! squared bit decomposition is solver-hostile; both
//! omissions are noted in the report, and a user basis
//! can cover them); Bool-gated cross products and
//! degree > 2 monomials are user-basis territory;
//! basis expressions with spec
//! applications, quantifiers, datatype applications,
//! or division/modulo refuse by name (concrete sample
//! evaluation must agree with solver semantics).

use crate::buchi::{buchi_automaton, prove_ltl_buchi, BuchiAutomaton, BUCHI_STATE_VAR};
use crate::ltl::{
    prove_eventually_ranked, prove_eventually_ranked_lexicographic, LivenessProof,
};
use crate::prop::Prop;
use crate::smt::{check_both, Expr, Query, Sort};
use crate::ts::TransitionSystem;
use std::collections::{BTreeMap, BTreeSet};

/// Synthesis options. Defaults: 200 CEGIS iterations,
/// coefficients within +-16 (escalating from 1),
/// constant within +-256, state basis included,
/// nonlinear basis off, at most 160 features.
#[derive(Clone, Debug)]
pub struct RankOptions {
    pub max_iterations: usize,
    pub coeff_bound: i128,
    pub constant_bound: i128,
    /// Extra (or replacement) basis features: name and
    /// Int expression over boundary state (plus
    /// `__buchi_state` for Büchi synthesis).
    pub basis: Vec<(String, Expr)>,
    pub include_state_basis: bool,
    /// Add quadratic monomials of the numeric state
    /// features (squares, cross products, Bool-gated
    /// squares) to the basis. Opt-in: nonlinear solver
    /// legs can report Unknown where linear ones
    /// discharge. No effect without the state basis.
    pub nonlinear_basis: bool,
    pub max_features: usize,
}

impl Default for RankOptions {
    fn default() -> Self {
        RankOptions {
            max_iterations: 200,
            coeff_bound: 16,
            constant_bound: 256,
            basis: Vec::new(),
            include_state_basis: true,
            nonlinear_basis: false,
            max_features: 160,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RankVerdict {
    /// Synthesized rank discharged pair-required by
    /// the existing prover, invariant legs included.
    Proven,
    /// Samples prove no rank inside the template
    /// bounds satisfies the rank obligations.
    NoRankWithinTemplate,
    /// Cap, solver Unknown, or invariant legs stopped
    /// the search; reason named in the report.
    Unknown,
}

/// Outcome of a synthesis call.
pub struct RankSynthesis {
    pub verdict: RankVerdict,
    /// The synthesized rank expression, when one was
    /// found (also returned when only the invariant
    /// legs failed).
    pub rank: Option<Expr>,
    /// Nonzero coefficients by feature name.
    pub coefficients: Vec<(String, i128)>,
    pub constant: i128,
    /// Pair-required discharge with the synthesized
    /// rank, when a candidate survived the search.
    pub proof: Option<LivenessProof>,
    pub iterations: usize,
    pub samples: usize,
    pub notes: Vec<String>,
    pub reason: Option<String>,
}

impl std::fmt::Debug for RankSynthesis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.summary())
    }
}

impl RankSynthesis {
    pub fn proven(&self) -> bool {
        self.verdict == RankVerdict::Proven && self.proof.as_ref().is_some_and(|p| p.proven())
    }
    pub fn summary(&self) -> String {
        let rank = if self.coefficients.is_empty() && self.rank.is_none() {
            "no rank".to_string()
        } else {
            let mut terms: Vec<String> = self
                .coefficients
                .iter()
                .map(|(n, c)| {
                    if *c == 1 {
                        n.clone()
                    } else if *c == -1 {
                        format!("-{n}")
                    } else {
                        format!("{c}*{n}")
                    }
                })
                .collect();
            if self.constant != 0 || terms.is_empty() {
                terms.push(self.constant.to_string());
            }
            format!("rank = {}", terms.join(" + ").replace("+ -", "- "))
        };
        let verdict = match self.verdict {
            RankVerdict::Proven => "PROVEN",
            RankVerdict::NoRankWithinTemplate => "NO RANK WITHIN TEMPLATE",
            RankVerdict::Unknown => "UNKNOWN",
        };
        let mut s = format!(
            "{verdict}: {rank} ({} iterations, {} samples)",
            self.iterations, self.samples
        );
        if let Some(p) = &self.proof {
            s.push_str(&format!("; {}", p.summary()));
        }
        if let Some(r) = &self.reason {
            s.push_str(&format!("; {r}"));
        }
        s
    }
}

struct Feature {
    name: String,
    expr: Expr,
}

/// One concrete constraint on coefficients, from a
/// transition (or state) the previous candidate
/// mishandled.
enum Sample {
    /// sum c_i f_i + c0 >= 0 at these feature values.
    Bounded(Vec<i128>),
    /// sum c_i (to_i - from_i) <= -1 (strict) or <= 0.
    Decrease {
        from: Vec<i128>,
        to: Vec<i128>,
        strict: bool,
    },
}

impl Sample {
    /// Does this coefficient vector violate the sample
    /// constraint? (Concrete validation of solver
    /// models before they constrain the search.)
    fn violated_by(&self, coeffs: &[i128], constant: i128) -> bool {
        match self {
            Sample::Bounded(f) => {
                coeffs.iter().zip(f).map(|(c, v)| c * v).sum::<i128>() + constant < 0
            }
            Sample::Decrease { from, to, strict } => {
                let delta: i128 = coeffs
                    .iter()
                    .zip(from.iter().zip(to))
                    .map(|(c, (a, b))| c * (b - a))
                    .sum();
                if *strict {
                    delta >= 0
                } else {
                    delta > 0
                }
            }
        }
    }
}

enum Check<S> {
    Holds,
    Violated(S),
    Unknown(String),
}

type CandidateCheck = Check<Sample>;

fn validate_options(opts: &RankOptions) -> Result<(), String> {
    if opts.max_iterations == 0 {
        return Err("rank synthesis max_iterations is 0 (refused by name)".into());
    }
    if opts.coeff_bound <= 0 {
        return Err(format!(
            "rank synthesis coeff_bound {} is not positive (refused by name)",
            opts.coeff_bound
        ));
    }
    if opts.constant_bound < 0 {
        return Err(format!(
            "rank synthesis constant_bound {} is negative (refused by name)",
            opts.constant_bound
        ));
    }
    if opts.max_features == 0 {
        return Err("rank synthesis max_features is 0 (refused by name)".into());
    }
    Ok(())
}

/// Refuse basis expressions whose concrete evaluation
/// could disagree with solver semantics.
fn check_basis_expr(name: &str, e: &Expr) -> Result<(), String> {
    match e {
        Expr::App(..) => Err(format!(
            "rank basis `{name}` contains a spec application (refused by name; expand it into state arithmetic)"
        )),
        Expr::DataApp(..) => Err(format!(
            "rank basis `{name}` contains a datatype application (refused by name)"
        )),
        Expr::Forall(..) | Expr::Exists(..) => Err(format!(
            "rank basis `{name}` contains a quantifier (refused by name)"
        )),
        Expr::BvBin(op, a, b) => {
            if matches!(*op, "bvudiv" | "bvurem" | "bvsdiv" | "bvsrem" | "div" | "mod") {
                return Err(format!(
                    "rank basis `{name}` contains division/modulo (refused by name; sample evaluation totalizes differently)"
                ));
            }
            check_basis_expr(name, a)?;
            check_basis_expr(name, b)
        }
        Expr::Not(a) | Expr::BvNot(a) | Expr::BvNeg(a) | Expr::ZExt(a, _)
        | Expr::SExt(a, _) | Expr::Extract(a, ..) => check_basis_expr(name, a),
        Expr::And(v) | Expr::Or(v) => {
            for x in v {
                check_basis_expr(name, x)?;
            }
            Ok(())
        }
        Expr::Implies(a, b) | Expr::Eq(a, b) | Expr::BvCmp(_, a, b) | Expr::Concat(a, b) => {
            check_basis_expr(name, a)?;
            check_basis_expr(name, b)
        }
        Expr::Ite(c, a, b) => {
            check_basis_expr(name, c)?;
            check_basis_expr(name, a)?;
            check_basis_expr(name, b)
        }
        Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => Ok(()),
    }
}

/// Exact unsigned BV-to-Int by bit decomposition.
fn bv_to_int_exact(e: &Expr, width: u32) -> Expr {
    let mut acc = Expr::int(0);
    for i in 0..width {
        let bit = Expr::Extract(Box::new(e.clone()), i, i);
        acc = Expr::add(
            acc,
            Expr::ite(
                Expr::eq(bit, Expr::bv(1, 1)),
                Expr::int(1i128 << i),
                Expr::int(0),
            ),
        );
    }
    acc
}

/// State-derived basis features plus user basis.
/// `extra_allowed` names additional free variables a
/// user basis may read (`__buchi_state`).
fn build_basis(
    ts: &TransitionSystem,
    opts: &RankOptions,
    extra_allowed: &[&str],
    notes: &mut Vec<String>,
) -> Result<Vec<Feature>, String> {
    let mut features: Vec<Feature> = Vec::new();
    // Numeric features with BV width (`None` = Int):
    // the width gates automatic nonlinear monomials.
    let mut numeric: Vec<(Feature, Option<u32>)> = Vec::new();
    let mut bools: Vec<(String, Expr)> = Vec::new();
    if opts.include_state_basis {
        for v in &ts.state {
            match v.sort {
                Sort::Int => numeric.push((
                    Feature {
                        name: v.name.clone(),
                        expr: Expr::int_var(v.name.clone()),
                    },
                    None,
                )),
                Sort::Bv(w) if w <= 64 => numeric.push((
                    Feature {
                        name: v.name.clone(),
                        expr: bv_to_int_exact(&Expr::bv_var(v.name.clone(), w), w),
                    },
                    Some(w),
                )),
                Sort::Bv(w) => notes.push(format!(
                    "state `{}` is BV{w} (> 64): no automatic feature (supply a basis feature)",
                    v.name
                )),
                Sort::Bool => bools.push((v.name.clone(), Expr::bool_var(v.name.clone()))),
                Sort::Data(_) => notes.push(format!(
                    "state `{}` is datatype-sorted: no automatic feature (supply a basis feature)",
                    v.name
                )),
            }
        }
    }
    for (name, expr) in &bools {
        features.push(Feature {
            name: format!("ite({name},1,0)"),
            expr: Expr::ite(expr.clone(), Expr::int(1), Expr::int(0)),
        });
    }
    // Bool-gated numeric features: phase-gated
    // countdowns. ite(!b, f, 0) = f - ite(b, f, 0) is
    // already in the linear span.
    let mut gated: Vec<Feature> = Vec::new();
    for (bname, bexpr) in &bools {
        for (f, _) in &numeric {
            gated.push(Feature {
                name: format!("ite({bname},{},0)", f.name),
                expr: Expr::ite(bexpr.clone(), f.expr.clone(), Expr::int(0)),
            });
        }
    }
    // Quadratic monomials, opt-in. Squares first, then
    // cross products, then Bool-gated squares, so a
    // feature-cap refusal names a basis whose useful
    // head the caller can reproduce with a user basis.
    let mut nonlinear: Vec<Feature> = Vec::new();
    if opts.nonlinear_basis {
        let quad: Vec<&Feature> = numeric
            .iter()
            .filter_map(|(f, w)| match w {
                Some(w) if *w > 16 => {
                    notes.push(format!(
                        "state `{}` is BV{w} (> 16): no automatic nonlinear feature (supply a basis feature)",
                        f.name
                    ));
                    None
                }
                _ => Some(f),
            })
            .collect();
        for f in &quad {
            nonlinear.push(Feature {
                name: format!("{}*{}", f.name, f.name),
                expr: Expr::mul(f.expr.clone(), f.expr.clone()),
            });
        }
        for (i, f) in quad.iter().enumerate() {
            for g in &quad[i + 1..] {
                nonlinear.push(Feature {
                    name: format!("{}*{}", f.name, g.name),
                    expr: Expr::mul(f.expr.clone(), g.expr.clone()),
                });
            }
        }
        for (bname, bexpr) in &bools {
            for f in &quad {
                nonlinear.push(Feature {
                    name: format!("ite({bname},{}*{},0)", f.name, f.name),
                    expr: Expr::ite(
                        bexpr.clone(),
                        Expr::mul(f.expr.clone(), f.expr.clone()),
                        Expr::int(0),
                    ),
                });
            }
        }
        if nonlinear.is_empty() {
            notes.push(
                "nonlinear_basis requested but no numeric state feature can carry a monomial"
                    .to_string(),
            );
        }
    }
    features.extend(numeric.into_iter().map(|(f, _)| f));
    features.extend(gated);
    features.extend(nonlinear);

    let allowed: BTreeSet<String> = ts
        .state
        .iter()
        .map(|v| v.name.clone())
        .chain(extra_allowed.iter().map(|s| s.to_string()))
        .collect();
    for (name, expr) in &opts.basis {
        if expr.sort() != Sort::Int {
            return Err(format!(
                "rank basis `{name}` has sort {:?}, not Int (refused by name)",
                expr.sort()
            ));
        }
        check_basis_expr(name, expr)?;
        let mut fv = BTreeMap::new();
        expr.free_vars(&mut fv);
        for var in fv.keys() {
            if !allowed.contains(var) {
                return Err(format!(
                    "rank basis `{name}` reads `{var}`, which is not boundary state{} (refused by name)",
                    if extra_allowed.is_empty() {
                        ""
                    } else {
                        " or the Büchi state"
                    }
                ));
            }
        }
        features.push(Feature {
            name: name.clone(),
            expr: expr.clone(),
        });
    }
    // Dedupe by name, first wins.
    let mut seen = BTreeSet::new();
    features.retain(|f| seen.insert(f.name.clone()));
    if features.is_empty() {
        return Err(
            "rank synthesis has no basis features (no Int/BV/Bool state and no user basis; refused by name)"
                .into(),
        );
    }
    if features.len() > opts.max_features {
        return Err(format!(
            "rank synthesis basis has {} features, over max_features {} (refused by name; raise the cap or supply a smaller basis with include_state_basis = false)",
            features.len(),
            opts.max_features
        ));
    }
    Ok(features)
}

fn rank_expr(features: &[Feature], coeffs: &[i128], constant: i128) -> Expr {
    let mut acc = Expr::int(constant);
    for (f, c) in features.iter().zip(coeffs) {
        if *c != 0 {
            acc = Expr::add(acc, Expr::mul(Expr::int(*c), f.expr.clone()));
        }
    }
    acc
}

/// Solve for coefficients satisfying every sample
/// constraint within bounds. Coefficient variables are
/// offset (`c = d - bound`, `d >= 0`) so solver models
/// parse as nonnegative integers. Returns Ok(None)
/// when both engines prove no coefficient vector in
/// bounds satisfies the samples.
fn solve_coeffs(
    n: usize,
    samples: &[Sample],
    coeff_bound: i128,
    constant_bound: i128,
) -> Result<Option<(Vec<i128>, i128)>, String> {
    let mut q = Query::new();
    let d = |i: usize| Expr::int_var(format!("__rank_d{i}"));
    let e = Expr::int_var("__rank_e");
    for i in 0..n {
        q.assert(Expr::uge(d(i), Expr::int(0)));
        q.assert(Expr::ule(d(i), Expr::int(2 * coeff_bound)));
    }
    q.assert(Expr::uge(e.clone(), Expr::int(0)));
    q.assert(Expr::ule(e.clone(), Expr::int(2 * constant_bound)));
    // Linear form sum d_i * a_i (+ e when with_e).
    let lin = |a: &[i128], with_e: bool| -> Expr {
        let mut acc = if with_e { e.clone() } else { Expr::int(0) };
        for (i, ai) in a.iter().enumerate() {
            if *ai != 0 {
                acc = Expr::add(acc, Expr::mul(d(i), Expr::int(*ai)));
            }
        }
        acc
    };
    for s in samples {
        match s {
            Sample::Bounded(f) => {
                // sum (d_i-B) f_i + (e-C) >= 0
                let rhs = coeff_bound * f.iter().sum::<i128>() + constant_bound;
                q.assert(Expr::uge(lin(f, true), Expr::int(rhs)));
            }
            Sample::Decrease { from, to, strict } => {
                let delta: Vec<i128> = from.iter().zip(to).map(|(a, b)| b - a).collect();
                // sum (d_i-B) delta_i <= -strict
                let rhs = coeff_bound * delta.iter().sum::<i128>() - if *strict { 1 } else { 0 };
                q.assert(Expr::ule(lin(&delta, false), Expr::int(rhs)));
            }
        }
    }
    let (r0, r1) = check_both(&q);
    for r in [&r0, &r1] {
        if let Some(model) = r.model() {
            let coeffs: Vec<i128> = (0..n)
                .map(|i| {
                    model.get(&format!("__rank_d{i}")).copied().unwrap_or(0) as i128 - coeff_bound
                })
                .collect();
            let constant = model.get("__rank_e").copied().unwrap_or(0) as i128 - constant_bound;
            // Validate concretely: a model that does not
            // satisfy the samples (parse artifact) must
            // not drive the search.
            if samples.iter().all(|s| !s.violated_by(&coeffs, constant)) {
                return Ok(Some((coeffs, constant)));
            }
        }
    }
    if r0.is_unsat() && r1.is_unsat() {
        return Ok(None);
    }
    Err(format!(
        "coefficient search inconclusive: {} / {}",
        r0.solver, r1.solver
    ))
}

fn contains_mul(e: &Expr) -> bool {
    match e {
        Expr::BvBin(op, a, b) => *op == "*" || *op == "bvmul" || contains_mul(a) || contains_mul(b),
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, ..) => contains_mul(a),
        Expr::And(v) | Expr::Or(v) => v.iter().any(contains_mul),
        Expr::Implies(a, b) | Expr::Eq(a, b) | Expr::BvCmp(_, a, b) | Expr::Concat(a, b) => {
            contains_mul(a) || contains_mul(b)
        }
        Expr::Ite(c, a, b) => contains_mul(c) || contains_mul(a) || contains_mul(b),
        Expr::App(_, args, _) | Expr::DataApp(_, args, _) => args.iter().any(contains_mul),
        Expr::Forall(_, body) | Expr::Exists(_, body) => contains_mul(body),
        Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => false,
    }
}

/// Feature values at a cycle from a solver model.
/// Missing variables are named, never defaulted: a
/// defaulted sample could over-constrain the search.
fn feature_values(
    ts: &TransitionSystem,
    features: &[Feature],
    model: &BTreeMap<String, u128>,
    cycle: usize,
) -> Result<Vec<i128>, String> {
    let mut out = Vec::with_capacity(features.len());
    for f in features {
        let renamed = ts.at_cycle(&f.expr, cycle);
        let mut fv = BTreeMap::new();
        renamed.free_vars(&mut fv);
        for var in fv.keys() {
            if !model.contains_key(var) {
                return Err(format!(
                    "solver model omits `{var}` needed for feature `{}` (sample unusable; negative Int state is a known model-parse boundary)",
                    f.name
                ));
            }
            // A quadratic feature evaluated concretely at
            // a huge model value overflows i128 sample
            // arithmetic; name the sample unusable rather
            // than wrap or panic.
            if contains_mul(&renamed) && (model[var] as i128).unsigned_abs() > (1u128 << 40) {
                return Err(format!(
                    "solver model value for `{var}` is too large to evaluate nonlinear feature `{}` concretely (sample unusable)",
                    f.name
                ));
            }
        }
        out.push(renamed.eval(model) as i128);
    }
    Ok(out)
}

/// Run one negated rank-obligation query pair. SAT on
/// either engine yields a sample (validated by the
/// caller); UNSAT on both means the leg holds.
fn check_leg<S>(
    build: impl Fn(&mut Query),
    sample: impl Fn(&BTreeMap<String, u128>) -> Result<S, String>,
) -> Check<S> {
    let mut q = Query::new();
    build(&mut q);
    let (r0, r1) = check_both(&q);
    for r in [&r0, &r1] {
        if let Some(model) = r.model() {
            return match sample(model) {
                Ok(s) => Check::Violated(s),
                Err(why) => Check::Unknown(why),
            };
        }
    }
    if r0.is_unsat() && r1.is_unsat() {
        Check::Holds
    } else {
        Check::Unknown(format!(
            "rank obligation inconclusive: {} / {}",
            r0.solver, r1.solver
        ))
    }
}

struct SearchOutcome {
    coeffs: Vec<i128>,
    constant: i128,
    iterations: usize,
    samples: usize,
}

/// CEGIS loop over coefficient-bound stages.
/// `check` maps a candidate rank expression to its
/// obligation verdict. Err carries (verdict, reason,
/// iterations, samples) for non-success exits.
fn search(
    features: &[Feature],
    opts: &RankOptions,
    check: &dyn Fn(&Expr) -> CandidateCheck,
) -> Result<SearchOutcome, (RankVerdict, String, usize, usize)> {
    let mut samples: Vec<Sample> = Vec::new();
    let mut iterations = 0usize;
    let mut stages: Vec<i128> = Vec::new();
    let mut b = 1i128;
    while b < opts.coeff_bound {
        stages.push(b);
        b *= 2;
    }
    stages.push(opts.coeff_bound);
    for bound in stages {
        loop {
            if iterations >= opts.max_iterations {
                return Err((
                    RankVerdict::Unknown,
                    format!(
                        "rank synthesis iteration cap {} reached ({} samples); raise max_iterations or widen the basis",
                        opts.max_iterations,
                        samples.len()
                    ),
                    iterations,
                    samples.len(),
                ));
            }
            iterations += 1;
            let (coeffs, constant) =
                match solve_coeffs(features.len(), &samples, bound, opts.constant_bound) {
                    Ok(Some(v)) => v,
                    Ok(None) => break, // escalate bound
                    Err(why) => return Err((RankVerdict::Unknown, why, iterations, samples.len())),
                };
            let rank = rank_expr(features, &coeffs, constant);
            match check(&rank) {
                CandidateCheck::Holds => {
                    // Minimize: lower the constant by
                    // binary search (decrease legs are
                    // constant-invariant, bounded leg is
                    // monotone), then step coefficients
                    // toward zero while obligations hold.
                    let (coeffs, constant) = minimize(features, coeffs, constant, opts, check);
                    return Ok(SearchOutcome {
                        coeffs,
                        constant,
                        iterations,
                        samples: samples.len(),
                    });
                }
                CandidateCheck::Violated(sample) => {
                    if !sample.violated_by(&coeffs, constant) {
                        return Err((
                            RankVerdict::Unknown,
                            "solver sample does not concretely violate the candidate rank (model/sample mismatch; search stopped rather than over-constrain)"
                                .into(),
                            iterations,
                            samples.len(),
                        ));
                    }
                    samples.push(sample);
                }
                CandidateCheck::Unknown(why) => {
                    return Err((RankVerdict::Unknown, why, iterations, samples.len()))
                }
            }
        }
    }
    Err((
        RankVerdict::NoRankWithinTemplate,
        format!(
            "no rank over {} features with coefficients within +-{}/constant within +-{} satisfies the rank obligations ({} samples prove it); widen bounds, enable nonlinear_basis, or add basis features",
            features.len(),
            opts.coeff_bound,
            opts.constant_bound,
            samples.len()
        ),
        iterations,
        samples.len(),
    ))
}

fn minimize(
    features: &[Feature],
    mut coeffs: Vec<i128>,
    mut constant: i128,
    opts: &RankOptions,
    check: &dyn Fn(&Expr) -> CandidateCheck,
) -> (Vec<i128>, i128) {
    let holds =
        |c: &[i128], k: i128| matches!(check(&rank_expr(features, c, k)), CandidateCheck::Holds);
    // Binary-search the smallest constant that holds.
    let (mut lo, mut hi) = (-opts.constant_bound, constant);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if holds(&coeffs, mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    constant = lo;
    // Step each nonzero coefficient toward zero.
    for i in 0..coeffs.len() {
        while coeffs[i] != 0 {
            let mut trial = coeffs.clone();
            trial[i] -= trial[i].signum();
            if holds(&trial, constant) {
                coeffs = trial;
            } else {
                break;
            }
        }
    }
    // Coefficients may have freed constant headroom.
    let (mut lo, mut hi) = (-opts.constant_bound, constant);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if holds(&coeffs, mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    constant = lo;
    (coeffs, constant)
}

fn finish(
    features: &[Feature],
    outcome: Result<SearchOutcome, (RankVerdict, String, usize, usize)>,
    notes: Vec<String>,
    prove: impl Fn(&Expr) -> Result<LivenessProof, String>,
) -> Result<RankSynthesis, String> {
    match outcome {
        Err((verdict, reason, iterations, samples)) => Ok(RankSynthesis {
            verdict,
            rank: None,
            coefficients: Vec::new(),
            constant: 0,
            proof: None,
            iterations,
            samples,
            notes,
            reason: Some(reason),
        }),
        Ok(found) => {
            let rank = rank_expr(features, &found.coeffs, found.constant);
            let proof = prove(&rank)?;
            let coefficients: Vec<(String, i128)> = features
                .iter()
                .zip(&found.coeffs)
                .filter(|(_, c)| **c != 0)
                .map(|(f, c)| (f.name.clone(), *c))
                .collect();
            if proof.proven() {
                Ok(RankSynthesis {
                    verdict: RankVerdict::Proven,
                    rank: Some(rank),
                    coefficients,
                    constant: found.constant,
                    proof: Some(proof),
                    iterations: found.iterations,
                    samples: found.samples,
                    notes,
                    reason: None,
                })
            } else {
                let failed: Vec<&str> = proof
                    .obligations
                    .iter()
                    .filter(|o| !o.proven())
                    .map(|o| o.name)
                    .collect();
                Ok(RankSynthesis {
                    verdict: RankVerdict::Unknown,
                    rank: Some(rank),
                    coefficients,
                    constant: found.constant,
                    proof: Some(proof),
                    iterations: found.iterations,
                    samples: found.samples,
                    notes,
                    reason: Some(format!(
                        "rank synthesized but discharge legs failed: {} (invariant legs are the usual cause; the rank itself satisfies the rank obligations)",
                        failed.join(", ")
                    )),
                })
            }
        }
    }
}

/// Synthesize a ranking function for
/// `s_eventually(goal)` from every `inv` state under
/// named one-tick fairness `fair`, and discharge it
/// pair-required via `prove_eventually_ranked`. The
/// synthesized rank also feeds
/// `prove_strong_until_ranked` / `prove_goto_ranked` /
/// `prove_nonconsecutive_ranked` directly.
pub fn synthesize_eventually_rank(
    ts: &TransitionSystem,
    inv: &Expr,
    goal: &Expr,
    fair: &Expr,
    fair_name: Option<&str>,
    opts: &RankOptions,
) -> Result<RankSynthesis, String> {
    validate_options(opts)?;
    for (what, e) in [("invariant", inv), ("goal", goal), ("fairness", fair)] {
        if e.sort() != Sort::Bool {
            return Err(format!(
                "rank synthesis {what} has sort {:?}, not Bool (refused by name)",
                e.sort()
            ));
        }
    }
    let mut notes = Vec::new();
    let features = build_basis(ts, opts, &[], &mut notes)?;
    let check = |rank: &Expr| -> CandidateCheck {
        // Decrease leg first: it constrains coefficients
        // most; bounded leg then fixes the constant.
        let dec = check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                ts.unroll_tick(q, 1);
                q.assert(ts.state_at(inv, 0));
                q.assert(ts.at_cycle(fair, 0));
                q.assert(ts.at_cycle(goal, 0).not());
                q.assert(ts.at_cycle(goal, 1).not());
                q.assert(Expr::uge(ts.state_at(rank, 1), ts.state_at(rank, 0)));
            },
            |model| {
                Ok(Sample::Decrease {
                    from: feature_values(ts, &features, model, 0)?,
                    to: feature_values(ts, &features, model, 1)?,
                    strict: true,
                })
            },
        );
        if !matches!(dec, CandidateCheck::Holds) {
            return dec;
        }
        check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                q.assert(ts.state_at(inv, 0));
                q.assert(ts.at_cycle(goal, 0).not());
                q.assert(Expr::ult(ts.state_at(rank, 0), Expr::int(0)));
            },
            |model| Ok(Sample::Bounded(feature_values(ts, &features, model, 0)?)),
        )
    };
    let outcome = search(&features, opts, &check);
    finish(&features, outcome, notes, |rank| {
        Ok(prove_eventually_ranked(
            ts, inv, goal, rank, fair, fair_name,
        ))
    })
}

/// Piecewise-linear Büchi product basis: every base
/// feature gated per automaton state, plus a per-state
/// indicator (per-state constant). User basis features
/// that already read `__buchi_state` are kept ungated.
fn buchi_features(
    ts: &TransitionSystem,
    aut: &BuchiAutomaton,
    opts: &RankOptions,
    notes: &mut Vec<String>,
) -> Result<Vec<Feature>, String> {
    let base = build_basis(ts, opts, &[BUCHI_STATE_VAR], notes)?;
    // Piecewise-linear potential: gate every feature
    // per automaton state, plus a per-state indicator
    // (per-state constant). User basis features that
    // already read __buchi_state are kept ungated.
    let mut features: Vec<Feature> = Vec::new();
    for (name, expr) in &opts.basis {
        let mut fv = BTreeMap::new();
        expr.free_vars(&mut fv);
        if fv.contains_key(BUCHI_STATE_VAR) {
            features.push(Feature {
                name: name.clone(),
                expr: expr.clone(),
            });
        }
    }
    let plain: Vec<&Feature> = base
        .iter()
        .filter(|f| {
            let mut fv = BTreeMap::new();
            f.expr.free_vars(&mut fv);
            !fv.contains_key(BUCHI_STATE_VAR)
        })
        .collect();
    for s in 0..aut.states.len() {
        let here = Expr::eq(Expr::int_var(BUCHI_STATE_VAR), Expr::int(s as i128));
        features.push(Feature {
            name: format!("ite(bs=={s},1,0)"),
            expr: Expr::ite(here.clone(), Expr::int(1), Expr::int(0)),
        });
        for f in &plain {
            features.push(Feature {
                name: format!("ite(bs=={s},{},0)", f.name),
                expr: Expr::ite(here.clone(), f.expr.clone(), Expr::int(0)),
            });
        }
    }
    if features.len() > opts.max_features {
        return Err(format!(
            "Büchi rank synthesis basis has {} features ({} states x ({} basis + 1)), over max_features {} (refused by name; raise the cap or supply a smaller basis)",
            features.len(),
            aut.states.len(),
            plain.len(),
            opts.max_features
        ));
    }
    Ok(features)
}

/// Synthesize a Büchi product potential for `prop`
/// under named LTL fairness assumptions, and discharge
/// it pair-required via `prove_ltl_buchi`. `inv` is
/// over transition-system state plus `__buchi_state`,
/// exactly as in `prove_ltl_buchi`; only the rank is
/// synthesized.
pub fn synthesize_buchi_rank(
    ts: &TransitionSystem,
    prop: &Prop,
    fairness: &[(String, Prop)],
    inv: &Expr,
    opts: &RankOptions,
) -> Result<RankSynthesis, String> {
    validate_options(opts)?;
    if inv.sort() != Sort::Bool {
        return Err(format!(
            "rank synthesis invariant has sort {:?}, not Bool (refused by name)",
            inv.sort()
        ));
    }
    let aut = buchi_automaton(prop, fairness)?;
    let trans = crate::buchi::transition_expr(ts, &aut, 0, 2)?;
    let wrap = crate::buchi::wrap_expr(&aut, 0);
    let mut notes = vec![format!(
        "Büchi automaton: {} states, {} wrap edges",
        aut.states.len(),
        aut.wrap_edges.len()
    )];
    let features = buchi_features(ts, &aut, opts, &mut notes)?;
    let check = |rank: &Expr| -> CandidateCheck {
        let wrap_leg = check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                q.assert(ts.at_cycle(inv, 0));
                q.assert(trans.clone());
                q.assert(wrap.clone());
                q.assert(Expr::uge(ts.at_cycle(rank, 1), ts.at_cycle(rank, 0)));
            },
            |model| {
                Ok(Sample::Decrease {
                    from: feature_values(ts, &features, model, 0)?,
                    to: feature_values(ts, &features, model, 1)?,
                    strict: true,
                })
            },
        );
        if !matches!(wrap_leg, CandidateCheck::Holds) {
            return wrap_leg;
        }
        let nonwrap_leg = check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                q.assert(ts.at_cycle(inv, 0));
                q.assert(trans.clone());
                q.assert(wrap.clone().not());
                q.assert(Expr::ugt(ts.at_cycle(rank, 1), ts.at_cycle(rank, 0)));
            },
            |model| {
                Ok(Sample::Decrease {
                    from: feature_values(ts, &features, model, 0)?,
                    to: feature_values(ts, &features, model, 1)?,
                    strict: false,
                })
            },
        );
        if !matches!(nonwrap_leg, CandidateCheck::Holds) {
            return nonwrap_leg;
        }
        check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                q.assert(ts.at_cycle(inv, 0));
                q.assert(Expr::ult(ts.at_cycle(rank, 0), Expr::int(0)));
            },
            |model| Ok(Sample::Bounded(feature_values(ts, &features, model, 0)?)),
        )
    };
    let outcome = search(&features, opts, &check);
    finish(&features, outcome, notes, |rank| {
        prove_ltl_buchi(ts, prop, fairness, inv, std::slice::from_ref(rank))
    })
}

/// Longest lexicographic rank tuple synthesis will
/// search. Longer tuples refuse by name.
pub const LEX_RANK_MAX_COMPONENTS: usize = 8;

/// Outcome of a lexicographic synthesis call: a tuple
/// of linear components over the same basis the scalar
/// route searches, discharged pair-required by the
/// tuple provers.
pub struct LexRankSynthesis {
    pub verdict: RankVerdict,
    /// The synthesized rank tuple, when one was found
    /// (also returned when only the invariant legs
    /// failed). Empty when no candidate survived.
    pub ranks: Vec<Expr>,
    /// Nonzero coefficients by feature name, per
    /// component.
    pub coefficients: Vec<Vec<(String, i128)>>,
    /// Constant term per component.
    pub constants: Vec<i128>,
    /// Pair-required discharge with the synthesized
    /// tuple, when a candidate survived the search.
    pub proof: Option<LivenessProof>,
    pub iterations: usize,
    pub samples: usize,
    pub notes: Vec<String>,
    pub reason: Option<String>,
}

impl std::fmt::Debug for LexRankSynthesis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.summary())
    }
}

fn format_component(coefficients: &[(String, i128)], constant: i128) -> String {
    let mut terms: Vec<String> = coefficients
        .iter()
        .map(|(n, c)| {
            if *c == 1 {
                n.clone()
            } else if *c == -1 {
                format!("-{n}")
            } else {
                format!("{c}*{n}")
            }
        })
        .collect();
    if constant != 0 || terms.is_empty() {
        terms.push(constant.to_string());
    }
    terms.join(" + ").replace("+ -", "- ")
}

impl LexRankSynthesis {
    pub fn proven(&self) -> bool {
        self.verdict == RankVerdict::Proven && self.proof.as_ref().is_some_and(|p| p.proven())
    }
    pub fn summary(&self) -> String {
        let rank = if self.ranks.is_empty() {
            "no rank".to_string()
        } else {
            let comps: Vec<String> = self
                .coefficients
                .iter()
                .zip(&self.constants)
                .map(|(c, k)| format_component(c, *k))
                .collect();
            format!("rank = ({})", comps.join(", "))
        };
        let verdict = match self.verdict {
            RankVerdict::Proven => "PROVEN",
            RankVerdict::NoRankWithinTemplate => "NO RANK WITHIN TEMPLATE",
            RankVerdict::Unknown => "UNKNOWN",
        };
        let mut s = format!(
            "{verdict}: {rank} ({} iterations, {} samples)",
            self.iterations, self.samples
        );
        if let Some(p) = &self.proof {
            s.push_str(&format!("; {}", p.summary()));
        }
        if let Some(r) = &self.reason {
            s.push_str(&format!("; {r}"));
        }
        s
    }
}

/// One concrete constraint on a coefficient matrix,
/// from a transition (or state) the previous tuple
/// mishandled.
enum LexSample {
    /// Component `component` is >= 0 at these feature
    /// values.
    Bounded {
        component: usize,
        features: Vec<i128>,
    },
    /// The tuple strictly decreases lexicographically
    /// (`strict`) or does not increase lexicographically
    /// on this transition.
    Decrease {
        from: Vec<i128>,
        to: Vec<i128>,
        strict: bool,
    },
}

fn lex_deltas(coeffs: &[Vec<i128>], from: &[i128], to: &[i128]) -> Vec<i128> {
    coeffs
        .iter()
        .map(|row| {
            row.iter()
                .zip(from.iter().zip(to))
                .map(|(c, (a, b))| c * (b - a))
                .sum()
        })
        .collect()
}

/// First nonzero delta is negative.
fn lex_strictly_decreases(deltas: &[i128]) -> bool {
    deltas.iter().find(|d| **d != 0).is_some_and(|d| *d < 0)
}

/// First nonzero delta is positive.
fn lex_increases(deltas: &[i128]) -> bool {
    deltas.iter().find(|d| **d != 0).is_some_and(|d| *d > 0)
}

impl LexSample {
    fn violated_by(&self, coeffs: &[Vec<i128>], constants: &[i128]) -> bool {
        match self {
            LexSample::Bounded {
                component,
                features,
            } => {
                coeffs[*component]
                    .iter()
                    .zip(features)
                    .map(|(c, v)| c * v)
                    .sum::<i128>()
                    + constants[*component]
                    < 0
            }
            LexSample::Decrease { from, to, strict } => {
                let deltas = lex_deltas(coeffs, from, to);
                if *strict {
                    !lex_strictly_decreases(&deltas)
                } else {
                    lex_increases(&deltas)
                }
            }
        }
    }
}

type LexCandidateCheck = Check<LexSample>;

fn validate_components(components: usize) -> Result<(), String> {
    if components == 0 || components > LEX_RANK_MAX_COMPONENTS {
        return Err(format!(
            "lexicographic rank synthesis components {components} is outside 1..={LEX_RANK_MAX_COMPONENTS} (refused by name)"
        ));
    }
    Ok(())
}

fn lex_rank_exprs(features: &[Feature], coeffs: &[Vec<i128>], constants: &[i128]) -> Vec<Expr> {
    coeffs
        .iter()
        .zip(constants)
        .map(|(row, k)| rank_expr(features, row, *k))
        .collect()
}

/// Lexicographic tuple comparison at cycles 1 vs 0
/// over `at` (state_at for eventually, at_cycle for
/// Büchi): `strict` is tuple(1) < tuple(0), otherwise
/// tuple(1) > tuple(0).
fn lex_cmp_expr(ranks: &[Expr], at: &dyn Fn(&Expr, usize) -> Expr, strict: bool) -> Expr {
    let mut terms = Vec::new();
    for i in 0..ranks.len() {
        let mut parts: Vec<Expr> = (0..i)
            .map(|j| Expr::eq(at(&ranks[j], 1), at(&ranks[j], 0)))
            .collect();
        parts.push(if strict {
            Expr::ult(at(&ranks[i], 1), at(&ranks[i], 0))
        } else {
            Expr::ugt(at(&ranks[i], 1), at(&ranks[i], 0))
        });
        terms.push(Expr::and(parts));
    }
    Expr::or(terms)
}

/// Solve for a coefficient matrix satisfying every
/// sample within bounds. A decrease sample encodes
/// the lexicographic condition directly: for each
/// component, if every earlier component's delta is
/// zero then this delta is <= 0 (no lex increase),
/// and for strict samples some component's delta is
/// <= -1. Coefficient variables are offset like the
/// scalar search so models parse nonnegative.
fn solve_coeffs_lex(
    n: usize,
    components: usize,
    samples: &[LexSample],
    coeff_bound: i128,
    constant_bound: i128,
    prefer_budget: Option<i128>,
) -> Result<Option<(Vec<Vec<i128>>, Vec<i128>, Option<i128>)>, String> {
    // Preference tier: nonnegative coefficients and
    // constants, every component nonzero, and a total
    // coefficient budget that escalates (doubling)
    // whenever the samples prove it too tight.
    // Canonical tuples (nested countdowns, gated
    // potentials) are sparse and nonnegative, and the
    // restriction makes CEGIS converge instead of
    // wandering arbitrary tuples that satisfy the
    // samples without generalizing. It is a
    // preference, never a restriction: when the
    // budget reaches the nonnegative maximum and the
    // tier is still dead, the unrestricted search
    // takes over and the returned budget is `None`
    // (samples only accumulate, so the tier stays
    // dead at this bound).
    if let Some(mut budget) = prefer_budget {
        let max_budget = components as i128 * n as i128 * coeff_bound;
        loop {
            let mut q = build_lex_coeff_query(n, components, samples, coeff_bound, constant_bound);
            let mut total = Expr::int(0);
            for c in 0..components {
                let mut sum = Expr::int(0);
                for i in 0..n {
                    q.assert(Expr::uge(
                        Expr::int_var(format!("__lex_d{c}_{i}")),
                        Expr::int(coeff_bound),
                    ));
                    sum = Expr::add(sum, Expr::int_var(format!("__lex_d{c}_{i}")));
                    total = Expr::add(total, Expr::int_var(format!("__lex_d{c}_{i}")));
                }
                q.assert(Expr::uge(
                    Expr::int_var(format!("__lex_e{c}")),
                    Expr::int(constant_bound),
                ));
                // sum_i c_i >= 1, in offset variables.
                q.assert(Expr::uge(sum, Expr::int(coeff_bound * n as i128 + 1)));
            }
            // sum of all coefficients <= budget, in
            // offset variables.
            q.assert(Expr::ule(
                total,
                Expr::int(coeff_bound * (components * n) as i128 + budget),
            ));
            let (r0, r1) = check_both(&q);
            for r in [&r0, &r1] {
                if let Some(model) = r.model() {
                    let (coeffs, constants) =
                        lex_coeffs_from_model(model, n, components, coeff_bound, constant_bound);
                    if samples.iter().all(|s| !s.violated_by(&coeffs, &constants)) {
                        return Ok(Some((coeffs, constants, Some(budget))));
                    }
                }
            }
            if r0.is_unsat() && r1.is_unsat() {
                if budget >= max_budget {
                    return solve_coeffs_lex_unrestricted(
                        n,
                        components,
                        samples,
                        coeff_bound,
                        constant_bound,
                        None,
                    );
                }
                budget = (budget * 2).min(max_budget);
                continue;
            }
            // Inconclusive tier: fall through to the
            // unrestricted solve, keep the budget for
            // the next iteration.
            return solve_coeffs_lex_unrestricted(
                n,
                components,
                samples,
                coeff_bound,
                constant_bound,
                Some(budget),
            );
        }
    }
    solve_coeffs_lex_unrestricted(n, components, samples, coeff_bound, constant_bound, None)
}

fn lex_coeffs_from_model(
    model: &BTreeMap<String, u128>,
    n: usize,
    components: usize,
    coeff_bound: i128,
    constant_bound: i128,
) -> (Vec<Vec<i128>>, Vec<i128>) {
    let coeffs: Vec<Vec<i128>> = (0..components)
        .map(|c| {
            (0..n)
                .map(|i| {
                    model.get(&format!("__lex_d{c}_{i}")).copied().unwrap_or(0) as i128
                        - coeff_bound
                })
                .collect()
        })
        .collect();
    let constants: Vec<i128> = (0..components)
        .map(|c| model.get(&format!("__lex_e{c}")).copied().unwrap_or(0) as i128 - constant_bound)
        .collect();
    (coeffs, constants)
}

fn solve_coeffs_lex_unrestricted(
    n: usize,
    components: usize,
    samples: &[LexSample],
    coeff_bound: i128,
    constant_bound: i128,
    prefer_budget: Option<i128>,
) -> Result<Option<(Vec<Vec<i128>>, Vec<i128>, Option<i128>)>, String> {
    let q = build_lex_coeff_query(n, components, samples, coeff_bound, constant_bound);
    let (r0, r1) = check_both(&q);
    for r in [&r0, &r1] {
        if let Some(model) = r.model() {
            let (coeffs, constants) =
                lex_coeffs_from_model(model, n, components, coeff_bound, constant_bound);
            if samples.iter().all(|s| !s.violated_by(&coeffs, &constants)) {
                return Ok(Some((coeffs, constants, prefer_budget)));
            }
        }
    }
    if r0.is_unsat() && r1.is_unsat() {
        return Ok(None);
    }
    Err(format!(
        "lexicographic coefficient search inconclusive: {} / {}",
        r0.solver, r1.solver
    ))
}

fn build_lex_coeff_query(
    n: usize,
    components: usize,
    samples: &[LexSample],
    coeff_bound: i128,
    constant_bound: i128,
) -> Query {
    let mut q = Query::new();
    let d = |c: usize, i: usize| Expr::int_var(format!("__lex_d{c}_{i}"));
    let e = |c: usize| Expr::int_var(format!("__lex_e{c}"));
    for c in 0..components {
        for i in 0..n {
            q.assert(Expr::uge(d(c, i), Expr::int(0)));
            q.assert(Expr::ule(d(c, i), Expr::int(2 * coeff_bound)));
        }
        q.assert(Expr::uge(e(c), Expr::int(0)));
        q.assert(Expr::ule(e(c), Expr::int(2 * constant_bound)));
    }
    // Linear form sum d_ci * a_i (+ e_c when with_e).
    // The actual form is this minus coeff_bound *
    // sum(a) (minus constant_bound when with_e).
    let lin = |c: usize, a: &[i128], with_e: bool| -> Expr {
        let mut acc = if with_e { e(c) } else { Expr::int(0) };
        for (i, ai) in a.iter().enumerate() {
            if *ai != 0 {
                acc = Expr::add(acc, Expr::mul(d(c, i), Expr::int(*ai)));
            }
        }
        acc
    };
    for s in samples {
        match s {
            LexSample::Bounded {
                component,
                features,
            } => {
                let rhs = coeff_bound * features.iter().sum::<i128>() + constant_bound;
                q.assert(Expr::uge(lin(*component, features, true), Expr::int(rhs)));
            }
            LexSample::Decrease { from, to, strict } => {
                let delta: Vec<i128> = from.iter().zip(to).map(|(a, b)| b - a).collect();
                let offset = coeff_bound * delta.iter().sum::<i128>();
                for c in 0..components {
                    let earlier_zero: Vec<Expr> = (0..c)
                        .map(|j| Expr::eq(lin(j, &delta, false), Expr::int(offset)))
                        .collect();
                    q.assert(Expr::implies(
                        Expr::and(earlier_zero),
                        Expr::ule(lin(c, &delta, false), Expr::int(offset)),
                    ));
                }
                if *strict {
                    let some_decrease: Vec<Expr> = (0..components)
                        .map(|c| Expr::ule(lin(c, &delta, false), Expr::int(offset - 1)))
                        .collect();
                    q.assert(Expr::or(some_decrease));
                }
            }
        }
    }
    q
}

struct LexSearchOutcome {
    coeffs: Vec<Vec<i128>>,
    constants: Vec<i128>,
    iterations: usize,
    samples: usize,
}

type LexCheck<'a> = dyn Fn(&[Expr], &[Vec<i128>], &[i128]) -> LexCandidateCheck + 'a;

/// CEGIS loop over coefficient-bound stages for a
/// rank tuple. Same verdict discipline as the scalar
/// search.
fn search_lex(
    features: &[Feature],
    components: usize,
    opts: &RankOptions,
    check: &LexCheck<'_>,
) -> Result<LexSearchOutcome, (RankVerdict, String, usize, usize)> {
    let mut samples: Vec<LexSample> = Vec::new();
    let mut iterations = 0usize;
    let mut stages: Vec<i128> = Vec::new();
    let mut b = 1i128;
    while b < opts.coeff_bound {
        stages.push(b);
        b *= 2;
    }
    stages.push(opts.coeff_bound);
    for bound in stages {
        // Sparse nonnegative preference, budget
        // escalating inside the coefficient solve.
        let mut prefer_budget: Option<i128> = Some(components as i128);
        loop {
            if iterations >= opts.max_iterations {
                return Err((
                    RankVerdict::Unknown,
                    format!(
                        "lexicographic rank synthesis iteration cap {} reached ({} samples); raise max_iterations or widen the basis",
                        opts.max_iterations,
                        samples.len()
                    ),
                    iterations,
                    samples.len(),
                ));
            }
            iterations += 1;
            let (coeffs, constants) = match solve_coeffs_lex(
                features.len(),
                components,
                &samples,
                bound,
                opts.constant_bound,
                prefer_budget,
            ) {
                Ok(Some((coeffs, constants, budget))) => {
                    prefer_budget = budget;
                    (coeffs, constants)
                }
                Ok(None) => break,
                Err(why) => return Err((RankVerdict::Unknown, why, iterations, samples.len())),
            };
            let ranks = lex_rank_exprs(features, &coeffs, &constants);
            match check(&ranks, &coeffs, &constants) {
                Check::Holds => {
                    let (coeffs, constants) =
                        minimize_lex(features, coeffs, constants, opts, check);
                    return Ok(LexSearchOutcome {
                        coeffs,
                        constants,
                        iterations,
                        samples: samples.len(),
                    });
                }
                Check::Violated(sample) => {
                    if !sample.violated_by(&coeffs, &constants) {
                        return Err((
                            RankVerdict::Unknown,
                            "solver sample does not concretely violate the candidate rank tuple (model/sample mismatch; search stopped rather than over-constrain)"
                                .into(),
                            iterations,
                            samples.len(),
                        ));
                    }
                    samples.push(sample);
                }
                Check::Unknown(why) => {
                    return Err((RankVerdict::Unknown, why, iterations, samples.len()))
                }
            }
        }
    }
    Err((
        RankVerdict::NoRankWithinTemplate,
        format!(
            "no lexicographic rank tuple of {components} components over {} features with coefficients within +-{}/constants within +-{} satisfies the rank obligations ({} samples prove it); widen bounds, add components, enable nonlinear_basis, or add basis features",
            features.len(),
            opts.coeff_bound,
            opts.constant_bound,
            samples.len()
        ),
        iterations,
        samples.len(),
    ))
}

fn minimize_lex(
    features: &[Feature],
    mut coeffs: Vec<Vec<i128>>,
    mut constants: Vec<i128>,
    opts: &RankOptions,
    check: &LexCheck<'_>,
) -> (Vec<Vec<i128>>, Vec<i128>) {
    let holds = |c: &[Vec<i128>], k: &[i128]| {
        matches!(check(&lex_rank_exprs(features, c, k), c, k), Check::Holds)
    };
    // Lower each constant by binary search (decrease
    // legs are constant-invariant, the bounded leg is
    // monotone per component).
    for comp in 0..constants.len() {
        let (mut lo, mut hi) = (-opts.constant_bound, constants[comp]);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut trial = constants.clone();
            trial[comp] = mid;
            if holds(&coeffs, &trial) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        constants[comp] = lo;
    }
    // Step each nonzero coefficient toward zero.
    for comp in 0..coeffs.len() {
        for i in 0..coeffs[comp].len() {
            while coeffs[comp][i] != 0 {
                let mut trial = coeffs.clone();
                trial[comp][i] -= trial[comp][i].signum();
                if holds(&trial, &constants) {
                    coeffs = trial;
                } else {
                    break;
                }
            }
        }
    }
    // Coefficients may have freed constant headroom.
    for comp in 0..constants.len() {
        let (mut lo, mut hi) = (-opts.constant_bound, constants[comp]);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mut trial = constants.clone();
            trial[comp] = mid;
            if holds(&coeffs, &trial) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        constants[comp] = lo;
    }
    (coeffs, constants)
}

fn finish_lex(
    features: &[Feature],
    outcome: Result<LexSearchOutcome, (RankVerdict, String, usize, usize)>,
    notes: Vec<String>,
    prove: impl Fn(&[Expr]) -> Result<LivenessProof, String>,
) -> Result<LexRankSynthesis, String> {
    match outcome {
        Err((verdict, reason, iterations, samples)) => Ok(LexRankSynthesis {
            verdict,
            ranks: Vec::new(),
            coefficients: Vec::new(),
            constants: Vec::new(),
            proof: None,
            iterations,
            samples,
            notes,
            reason: Some(reason),
        }),
        Ok(found) => {
            let ranks = lex_rank_exprs(features, &found.coeffs, &found.constants);
            let proof = prove(&ranks)?;
            let coefficients: Vec<Vec<(String, i128)>> = found
                .coeffs
                .iter()
                .map(|row| {
                    features
                        .iter()
                        .zip(row)
                        .filter(|(_, c)| **c != 0)
                        .map(|(f, c)| (f.name.clone(), *c))
                        .collect()
                })
                .collect();
            if proof.proven() {
                Ok(LexRankSynthesis {
                    verdict: RankVerdict::Proven,
                    ranks,
                    coefficients,
                    constants: found.constants,
                    proof: Some(proof),
                    iterations: found.iterations,
                    samples: found.samples,
                    notes,
                    reason: None,
                })
            } else {
                let failed: Vec<&str> = proof
                    .obligations
                    .iter()
                    .filter(|o| !o.proven())
                    .map(|o| o.name)
                    .collect();
                Ok(LexRankSynthesis {
                    verdict: RankVerdict::Unknown,
                    ranks,
                    coefficients,
                    constants: found.constants,
                    proof: Some(proof),
                    iterations: found.iterations,
                    samples: found.samples,
                    notes,
                    reason: Some(format!(
                        "lexicographic rank tuple synthesized but discharge legs failed: {} (invariant legs are the usual cause; the tuple itself satisfies the rank obligations)",
                        failed.join(", ")
                    )),
                })
            }
        }
    }
}

/// Bounded-leg sample: the first component the
/// candidate makes negative at the model state.
fn bounded_lex_sample(
    features: &[Feature],
    coeffs: &[Vec<i128>],
    constants: &[i128],
    values: Vec<i128>,
) -> Result<LexSample, String> {
    for (component, row) in coeffs.iter().enumerate() {
        let v: i128 =
            row.iter().zip(&values).map(|(c, f)| c * f).sum::<i128>() + constants[component];
        if v < 0 {
            return Ok(LexSample::Bounded {
                component,
                features: values,
            });
        }
    }
    let _ = features;
    Err(
        "bounded-leg model makes no rank component negative (model/sample mismatch; search stopped rather than over-constrain)"
            .into(),
    )
}

/// Synthesize a lexicographic ranking tuple of
/// `components` linear components for
/// `s_eventually(goal)` from every `inv` state under
/// named one-tick fairness `fair`, discharged
/// pair-required via
/// `prove_eventually_ranked_lexicographic`. This is
/// the route for nested countdowns whose inner reload
/// is unbounded, where no scalar linear rank exists.
pub fn synthesize_eventually_rank_lexicographic(
    ts: &TransitionSystem,
    inv: &Expr,
    goal: &Expr,
    fair: &Expr,
    fair_name: Option<&str>,
    components: usize,
    opts: &RankOptions,
) -> Result<LexRankSynthesis, String> {
    validate_options(opts)?;
    validate_components(components)?;
    for (what, e) in [("invariant", inv), ("goal", goal), ("fairness", fair)] {
        if e.sort() != Sort::Bool {
            return Err(format!(
                "rank synthesis {what} has sort {:?}, not Bool (refused by name)",
                e.sort()
            ));
        }
    }
    let mut notes = Vec::new();
    let features = build_basis(ts, opts, &[], &mut notes)?;
    let check = |ranks: &[Expr], coeffs: &[Vec<i128>], constants: &[i128]| -> LexCandidateCheck {
        let dec = check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                ts.unroll_tick(q, 1);
                q.assert(ts.state_at(inv, 0));
                q.assert(ts.at_cycle(fair, 0));
                q.assert(ts.at_cycle(goal, 0).not());
                q.assert(ts.at_cycle(goal, 1).not());
                q.assert(lex_cmp_expr(ranks, &|e, c| ts.state_at(e, c), true).not());
            },
            |model| {
                Ok(LexSample::Decrease {
                    from: feature_values(ts, &features, model, 0)?,
                    to: feature_values(ts, &features, model, 1)?,
                    strict: true,
                })
            },
        );
        if !matches!(dec, Check::Holds) {
            return dec;
        }
        check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                q.assert(ts.state_at(inv, 0));
                q.assert(ts.at_cycle(goal, 0).not());
                q.assert(Expr::or(
                    ranks
                        .iter()
                        .map(|r| Expr::ult(ts.state_at(r, 0), Expr::int(0)))
                        .collect(),
                ));
            },
            |model| {
                bounded_lex_sample(
                    &features,
                    coeffs,
                    constants,
                    feature_values(ts, &features, model, 0)?,
                )
            },
        )
    };
    let outcome = search_lex(&features, components, opts, &check);
    finish_lex(&features, outcome, notes, |ranks| {
        Ok(prove_eventually_ranked_lexicographic(
            ts, inv, goal, ranks, fair, fair_name,
        ))
    })
}

/// Synthesize a lexicographic Büchi product potential
/// tuple of `components` piecewise-linear components
/// for `prop` under named LTL fairness assumptions,
/// discharged pair-required via `prove_ltl_buchi`'s
/// tuple legs (strict lex decrease on wrapping
/// transitions, lex nonincrease otherwise, every
/// component bounded below). `inv` is over
/// transition-system state plus `__buchi_state`,
/// exactly as in `prove_ltl_buchi`.
pub fn synthesize_buchi_rank_lexicographic(
    ts: &TransitionSystem,
    prop: &Prop,
    fairness: &[(String, Prop)],
    inv: &Expr,
    components: usize,
    opts: &RankOptions,
) -> Result<LexRankSynthesis, String> {
    validate_options(opts)?;
    validate_components(components)?;
    if inv.sort() != Sort::Bool {
        return Err(format!(
            "rank synthesis invariant has sort {:?}, not Bool (refused by name)",
            inv.sort()
        ));
    }
    let aut = buchi_automaton(prop, fairness)?;
    let trans = crate::buchi::transition_expr(ts, &aut, 0, 2)?;
    let wrap = crate::buchi::wrap_expr(&aut, 0);
    let mut notes = vec![format!(
        "Büchi automaton: {} states, {} wrap edges",
        aut.states.len(),
        aut.wrap_edges.len()
    )];
    let features = buchi_features(ts, &aut, opts, &mut notes)?;
    let check = |ranks: &[Expr], coeffs: &[Vec<i128>], constants: &[i128]| -> LexCandidateCheck {
        let wrap_leg = check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                q.assert(ts.at_cycle(inv, 0));
                q.assert(trans.clone());
                q.assert(wrap.clone());
                q.assert(lex_cmp_expr(ranks, &|e, c| ts.at_cycle(e, c), true).not());
            },
            |model| {
                Ok(LexSample::Decrease {
                    from: feature_values(ts, &features, model, 0)?,
                    to: feature_values(ts, &features, model, 1)?,
                    strict: true,
                })
            },
        );
        if !matches!(wrap_leg, Check::Holds) {
            return wrap_leg;
        }
        let nonwrap_leg = check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                q.assert(ts.at_cycle(inv, 0));
                q.assert(trans.clone());
                q.assert(wrap.clone().not());
                q.assert(lex_cmp_expr(ranks, &|e, c| ts.at_cycle(e, c), false));
            },
            |model| {
                Ok(LexSample::Decrease {
                    from: feature_values(ts, &features, model, 0)?,
                    to: feature_values(ts, &features, model, 1)?,
                    strict: false,
                })
            },
        );
        if !matches!(nonwrap_leg, Check::Holds) {
            return nonwrap_leg;
        }
        check_leg(
            |q| {
                ts.unroll_tick(q, 0);
                q.assert(ts.at_cycle(inv, 0));
                q.assert(Expr::or(
                    ranks
                        .iter()
                        .map(|r| Expr::ult(ts.at_cycle(r, 0), Expr::int(0)))
                        .collect(),
                ));
            },
            |model| {
                bounded_lex_sample(
                    &features,
                    coeffs,
                    constants,
                    feature_values(ts, &features, model, 0)?,
                )
            },
        )
    };
    let outcome = search_lex(&features, components, opts, &check);
    finish_lex(&features, outcome, notes, |ranks| {
        prove_ltl_buchi(ts, prop, fairness, inv, ranks)
    })
}
