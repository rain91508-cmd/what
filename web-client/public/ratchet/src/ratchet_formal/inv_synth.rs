//! Invariant synthesis for Büchi product and parametric
//! (`∀N`) proofs (2026-12-29).
//!
//! Rank synthesis (`crate::rank`) removed the rank from
//! the Büchi proof burden but left the product invariant
//! user-supplied; parametric safety
//! (`crate::parametric`) likewise takes a user invariant
//! over state and parameters. This module synthesizes
//! that invariant by Houdini: predicate abstraction over
//! an auto-derived candidate pool, computing the
//! greatest inductive subset.
//!
//! Candidate pool, derived from the system itself, never
//! hand-listed by default:
//!
//! - atoms and negated atoms of `bad` / domain /
//!   auto-invariant / seed formulas (parametric), and of
//!   the auto-invariant / seed (Büchi);
//! - Bool state (and parameter) variables, both signs;
//! - comparisons (`<=`, `>=`, `==`) between numeric
//!   state/parameter variables of one sort, and between
//!   a numeric variable and the constants the system
//!   itself spells (init / next-state / step /
//!   constraints / leaves / source formulas, each also
//!   shifted by one), plus `0` and `1`;
//! - guarded implications `guard => comparison`, guards
//!   being Bool variables of either sign and, for Büchi,
//!   `__buchi_state == s` per automaton state -- the
//!   phase-conditional bounds (`phase => count <= 1`)
//!   an unconditional pool cannot spell;
//! - with `nonlinear_predicates`, polynomial
//!   comparisons over Int variables: sums and
//!   differences `x + y` / `x - y`, squares `x * x`,
//!   cross products `x * y`, and sums of squares
//!   `x * x + y * y`, each `<=` / `>=` a variable or a
//!   spelled constant -- the token-conservation bound
//!   `x + y <= N` and its nonlinear kin. Opt-in:
//!   nonlinear Houdini queries can report Unknown where
//!   the comparison pool discharges. Nonlinear
//!   candidates are unguarded (a guarded polynomial is
//!   a user predicate) and append after the guarded
//!   implications, truncated at the pool cap with a
//!   note; BV variables contribute none (their
//!   arithmetic wraps), noted in the report;
//! - user `predicates` and the conjuncts of a user
//!   `seed` invariant, validated in scope. Seed material
//!   is a candidate, never assumed: a non-inductive seed
//!   conjunct is dropped like any other candidate, and
//!   the drop is counted in the report.
//!
//! Houdini iteration: a candidate survives only if it
//! holds at init (parametric: for every parameter in the
//! domain; Büchi: at every initial product state) and is
//! preserved by one tick assuming the whole surviving
//! set (parametric step also assumes `!bad`, matching
//! the parametric step leg). Dropping every failing
//! candidate each round converges to the greatest
//! inductive subset of the pool, so the result is the
//! strongest invariant this pool can spell: if the
//! final discharge still fails, no subset of the pool
//! would have discharged either, and the verdict says
//! `NoInvariantWithinPool` -- a statement about the
//! pool, not about the property. Widen it with user
//! predicates or a seed.
//!
//! The search is never its own proof. Parametric
//! synthesis finishes by discharging the synthesized
//! invariant through `prove_safety_parametric_with`
//! (domain / base / safety / step, pair-required);
//! Büchi synthesis feeds the invariant to
//! `synthesize_buchi_rank`, whose rank is discharged
//! through `prove_ltl_buchi`. `Proven` means that
//! standing discharge passed. A candidate whose Houdini
//! query is solver-Unknown is dropped and counted; if
//! the final discharge then fails, the verdict is
//! `Unknown` naming the undecided drops, never
//! `NoInvariantWithinPool` (the pool statement would be
//! unproven).
//!
//! Boundaries, named rather than silent: without
//! `nonlinear_predicates` the pool is comparisons and
//! guarded comparisons; with it, degree <= 2 polynomial
//! comparisons against a variable or constant -- a
//! relational invariant outside that shape (a
//! polynomial against another polynomial, degree > 2, a
//! guarded polynomial) needs a user predicate or seed
//! conjunct, which then participates in Houdini like
//! any candidate. Datatype state,
//! quantifiers, and spec/datatype applications in user
//! predicates or the seed refuse by name. Pool and
//! query caps refuse / report `Unknown` by name.

use crate::buchi::{buchi_automaton, BUCHI_STATE_VAR};
use crate::parametric::{
    prove_safety_parametric_with, ParametricOptions, ParametricReport, ParametricSystem,
    ParametricVerdict,
};
use crate::prop::Prop;
use crate::rank::{synthesize_buchi_rank, RankOptions, RankSynthesis, RankVerdict};
use crate::smt::{Expr, Query, Sort};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::{TransitionSystem, Var};
use std::collections::BTreeMap;

/// Synthesis options. Defaults: pool cap 512
/// predicates, 20000 Houdini queries, nonlinear
/// predicates off, standing z3+cvc5 pair for the
/// search queries (the final discharge keeps its own
/// standing policy).
#[derive(Clone, Debug)]
pub struct InvariantSynthOptions {
    /// Extra candidate predicates (Bool, over state and
    /// parameters / `__buchi_state`).
    pub predicates: Vec<Expr>,
    /// Candidate invariant whose conjuncts join the
    /// pool. Never assumed; non-inductive conjuncts drop.
    pub seed: Option<Expr>,
    /// Add polynomial comparisons (sums/differences,
    /// squares, cross products, sums of squares against
    /// a variable or spelled constant) over Int
    /// variables to the pool. Opt-in: nonlinear
    /// Houdini queries can report Unknown where the
    /// comparison pool discharges.
    pub nonlinear_predicates: bool,
    pub max_predicates: usize,
    pub max_queries: usize,
    pub solver: SolverConfig,
    /// Rank template options for Büchi synthesis.
    pub rank: RankOptions,
}

impl Default for InvariantSynthOptions {
    fn default() -> Self {
        InvariantSynthOptions {
            predicates: Vec::new(),
            seed: None,
            nonlinear_predicates: false,
            max_predicates: 512,
            max_queries: 20_000,
            solver: SolverConfig::default_pair(),
            rank: RankOptions::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvariantSynthVerdict {
    /// Synthesized invariant discharged by the standing
    /// prover (parametric legs / Büchi rank proof).
    Proven,
    /// The greatest inductive subset of the pool does
    /// not discharge; no subset of this pool would.
    /// A statement about the pool, not the property.
    NoInvariantWithinPool,
    /// Cap, solver Unknown, or vacuous domain; reason
    /// named in the report. Never a proof.
    Unknown,
}

/// Parametric invariant synthesis outcome.
pub struct ParametricInvariantSynthesis {
    pub verdict: InvariantSynthVerdict,
    /// Synthesized invariant over state and parameters
    /// (conjunction of `kept`; `true` when empty).
    pub invariant: Expr,
    pub kept: Vec<Expr>,
    pub pool_size: usize,
    pub dropped: usize,
    pub unknown_dropped: usize,
    pub queries: usize,
    /// Final pair-required discharge, when run.
    pub proof: Option<ParametricReport>,
    pub notes: Vec<String>,
    pub reason: Option<String>,
}

impl std::fmt::Debug for ParametricInvariantSynthesis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.summary())
    }
}

impl ParametricInvariantSynthesis {
    pub fn proven(&self) -> bool {
        self.verdict == InvariantSynthVerdict::Proven
            && self.proof.as_ref().is_some_and(|p| p.proven())
    }
    pub fn summary(&self) -> String {
        let verdict = match self.verdict {
            InvariantSynthVerdict::Proven => "PROVEN",
            InvariantSynthVerdict::NoInvariantWithinPool => "NO INVARIANT WITHIN POOL",
            InvariantSynthVerdict::Unknown => "UNKNOWN",
        };
        let mut s = format!(
            "{verdict}: invariant with {} of {} candidate predicate(s) kept ({} dropped, {} queries)",
            self.kept.len(),
            self.pool_size,
            self.dropped,
            self.queries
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

/// Büchi invariant (+ rank) synthesis outcome.
pub struct BuchiInvariantSynthesis {
    pub verdict: InvariantSynthVerdict,
    /// Synthesized product invariant over system state
    /// plus `__buchi_state`.
    pub invariant: Expr,
    pub kept: Vec<Expr>,
    pub pool_size: usize,
    pub dropped: usize,
    pub unknown_dropped: usize,
    pub queries: usize,
    /// Rank synthesis + discharge under the invariant.
    pub rank: Option<RankSynthesis>,
    pub notes: Vec<String>,
    pub reason: Option<String>,
}

impl std::fmt::Debug for BuchiInvariantSynthesis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.summary())
    }
}

impl BuchiInvariantSynthesis {
    pub fn proven(&self) -> bool {
        self.verdict == InvariantSynthVerdict::Proven
            && self.rank.as_ref().is_some_and(|r| r.proven())
    }
    pub fn summary(&self) -> String {
        let verdict = match self.verdict {
            InvariantSynthVerdict::Proven => "PROVEN",
            InvariantSynthVerdict::NoInvariantWithinPool => "NO INVARIANT WITHIN POOL",
            InvariantSynthVerdict::Unknown => "UNKNOWN",
        };
        let mut s = format!(
            "{verdict}: product invariant with {} of {} candidate predicate(s) kept ({} dropped, {} queries)",
            self.kept.len(),
            self.pool_size,
            self.dropped,
            self.queries
        );
        if let Some(r) = &self.rank {
            s.push_str(&format!("; {}", r.summary()));
        }
        if let Some(r) = &self.reason {
            s.push_str(&format!("; {r}"));
        }
        s
    }
}

fn refuse(msg: String) -> String {
    format!("invariant synthesis: {msg} (refused by name)")
}

fn unsupported(e: &Expr) -> Option<&'static str> {
    match e {
        Expr::Forall(..) | Expr::Exists(..) => Some("quantifier"),
        Expr::App(..) => Some("spec application"),
        Expr::DataApp(..) => Some("datatype application"),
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

fn validate_candidate(e: &Expr, scope: &BTreeMap<String, Sort>, what: &str) -> Result<(), String> {
    if e.sort() != Sort::Bool {
        return Err(refuse(format!(
            "{what} has sort {:?}, not Bool; candidates are Bool over state",
            e.sort()
        )));
    }
    if let Some(kind) = unsupported(e) {
        return Err(refuse(format!(
            "{what} contains a {kind}; no definition rides on synthesis queries"
        )));
    }
    let mut free = BTreeMap::new();
    e.free_vars(&mut free);
    for (name, sort) in &free {
        match scope.get(name) {
            None => {
                return Err(refuse(format!(
                    "{what} reads `{name}`, which is not state/parameter in scope there"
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

fn conjuncts(e: &Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::And(v) => {
            for x in v {
                conjuncts(x, out);
            }
        }
        _ => out.push(e.clone()),
    }
}

fn collect_atoms(e: &Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::And(v) | Expr::Or(v) => {
            for x in v {
                collect_atoms(x, out);
            }
        }
        Expr::Implies(a, b) => {
            collect_atoms(a, out);
            collect_atoms(b, out);
        }
        Expr::Not(a) => collect_atoms(a, out),
        Expr::Eq(..) | Expr::BvCmp(..) => out.push(e.clone()),
        Expr::Var(_, Sort::Bool) => out.push(e.clone()),
        Expr::Ite(c, a, b) => {
            collect_atoms(c, out);
            collect_atoms(a, out);
            collect_atoms(b, out);
        }
        _ => {}
    }
}

/// Constants spelled by an expression, by sort.
fn collect_consts(e: &Expr, out: &mut Vec<(Sort, i128)>) {
    match e {
        Expr::Bv(v, 0) => out.push((Sort::Int, *v as i128)),
        Expr::Bv(v, w) => out.push((Sort::Bv(*w), *v as i128)),
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, ..) => collect_consts(a, out),
        Expr::And(v) | Expr::Or(v) => {
            for x in v {
                collect_consts(x, out);
            }
        }
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => {
            collect_consts(a, out);
            collect_consts(b, out);
        }
        Expr::Ite(c, a, b) => {
            collect_consts(c, out);
            collect_consts(a, out);
            collect_consts(b, out);
        }
        Expr::App(_, args, _) | Expr::DataApp(_, args, _) => {
            for x in args {
                collect_consts(x, out);
            }
        }
        Expr::Forall(_, body) | Expr::Exists(_, body) => collect_consts(body, out),
        Expr::Bool(_) | Expr::Var(..) => {}
    }
}

struct Pool {
    preds: Vec<Expr>,
    seen: std::collections::BTreeSet<String>,
}

impl Pool {
    fn new() -> Pool {
        Pool {
            preds: Vec::new(),
            seen: Default::default(),
        }
    }
    fn push(&mut self, e: Expr) {
        if e == Expr::Bool(true) || e == Expr::Bool(false) {
            return;
        }
        if self.seen.insert(e.to_smt()) {
            self.preds.push(e);
        }
    }
}

/// Build the candidate pool over `vars` (state plus
/// parameters / `__buchi_state`). `sources` contribute
/// atoms and constants; `const_sources` constants only;
/// `guards` extra implication guards (Büchi state
/// equalities). Returns (pool, notes).
fn build_pool(
    vars: &[Var],
    sources: &[Expr],
    const_sources: &[Expr],
    guards: &[Expr],
    opts: &InvariantSynthOptions,
) -> Result<(Vec<Expr>, Vec<String>), String> {
    let mut scope: BTreeMap<String, Sort> = BTreeMap::new();
    for v in vars {
        if let Sort::Data(name) = v.sort {
            return Err(refuse(format!(
                "state variable `{}` has datatype sort `{name}`; synthesis pool is scalar",
                v.name
            )));
        }
        scope.insert(v.name.clone(), v.sort);
    }
    let mut notes = Vec::new();
    let mut pool = Pool::new();

    // User predicates and seed conjuncts first: they are
    // the caller's widening of the pool and are never
    // truncated away.
    for (i, p) in opts.predicates.iter().enumerate() {
        validate_candidate(p, &scope, &format!("predicate[{i}]"))?;
        pool.push(p.clone());
    }
    if let Some(seed) = &opts.seed {
        validate_candidate(seed, &scope, "seed invariant")?;
        let mut parts = Vec::new();
        conjuncts(seed, &mut parts);
        for p in parts {
            pool.push(p);
        }
    }
    // Atoms of source formulas, both signs, when in scope.
    for src in sources {
        if unsupported(src).is_some() {
            continue;
        }
        let mut atoms = Vec::new();
        collect_atoms(src, &mut atoms);
        for atom in atoms {
            if validate_candidate(&atom, &scope, "atom").is_ok() {
                pool.push(atom.clone().not());
                pool.push(atom);
            }
        }
    }
    // Bool variables, both signs; they are also guards.
    let mut all_guards: Vec<Expr> = guards.to_vec();
    for v in vars {
        if v.sort == Sort::Bool {
            let e = Expr::bool_var(&v.name);
            pool.push(e.clone());
            pool.push(e.clone().not());
            all_guards.push(e.clone());
            all_guards.push(e.not());
        }
    }
    // Comparisons.
    let mut consts: Vec<(Sort, i128)> = Vec::new();
    for src in sources.iter().chain(const_sources) {
        collect_consts(src, &mut consts);
    }
    let numeric: Vec<&Var> = vars.iter().filter(|v| v.sort != Sort::Bool).collect();
    let mut comparisons: Vec<Expr> = Vec::new();
    let mut cmp_pool = Pool::new();
    for v in &numeric {
        let x = Expr::var(&v.name, v.sort);
        let mut values: Vec<i128> = vec![0, 1];
        for (sort, c) in &consts {
            if *sort == v.sort {
                values.extend([c - 1, *c, c + 1]);
            }
        }
        values.sort_unstable();
        values.dedup();
        for c in values {
            let lit = match v.sort {
                Sort::Int => Expr::int(c),
                Sort::Bv(w) => {
                    if c < 0 || (w < 128 && c >= (1i128 << w.min(127))) {
                        continue;
                    }
                    Expr::bv(c as u128, w)
                }
                _ => unreachable!(),
            };
            for e in [
                Expr::ule(x.clone(), lit.clone()),
                Expr::uge(x.clone(), lit.clone()),
                Expr::eq(x.clone(), lit),
            ] {
                cmp_pool.push(e);
            }
        }
        for u in &numeric {
            if u.name <= v.name || u.sort != v.sort {
                continue;
            }
            let y = Expr::var(&u.name, u.sort);
            for e in [
                Expr::ule(x.clone(), y.clone()),
                Expr::uge(x.clone(), y.clone()),
                Expr::eq(x.clone(), y),
            ] {
                cmp_pool.push(e);
            }
        }
    }
    comparisons.extend(cmp_pool.preds);
    for e in &comparisons {
        pool.push(e.clone());
    }
    if pool.preds.len() > opts.max_predicates {
        return Err(refuse(format!(
            "candidate pool has {} predicates before guarded implications, over max_predicates {}; raise the cap or narrow the system",
            pool.preds.len(),
            opts.max_predicates
        )));
    }
    // Guarded implications, truncated at the cap with a
    // note (guards in order, comparisons in order).
    let mut truncated = 0usize;
    for g in &all_guards {
        for c in &comparisons {
            if pool.preds.len() >= opts.max_predicates {
                truncated += 1;
                continue;
            }
            pool.push(Expr::implies(g.clone(), c.clone()));
        }
    }
    if truncated > 0 {
        notes.push(format!(
            "guarded-implication pool truncated at max_predicates {} ({truncated} candidate(s) not generated)",
            opts.max_predicates
        ));
    }
    if opts.nonlinear_predicates {
        append_nonlinear(&mut pool, vars, &consts, opts, &mut notes);
    }
    Ok((pool.preds, notes))
}

/// Polynomial candidate comparisons, opt-in. Priority
/// order so cap truncation keeps the useful head:
/// sums/differences against variables, then against
/// constants, then degree-2 terms against variables,
/// then against constants. `<=` and `>=` only --
/// equality is the conjunction of the pair, which
/// Houdini can keep separately. Int variables only:
/// BV arithmetic wraps, so a BV polynomial candidate
/// would spell a different fact than it reads as.
fn append_nonlinear(
    pool: &mut Pool,
    vars: &[Var],
    consts: &[(Sort, i128)],
    opts: &InvariantSynthOptions,
    notes: &mut Vec<String>,
) {
    let ints: Vec<&Var> = vars.iter().filter(|v| v.sort == Sort::Int).collect();
    let bv: Vec<&Var> = vars
        .iter()
        .filter(|v| matches!(v.sort, Sort::Bv(_)))
        .collect();
    if !bv.is_empty() {
        notes.push(format!(
            "nonlinear_predicates: BV variable(s) {} contribute no polynomial candidate (BV arithmetic wraps)",
            bv.iter().map(|v| v.name.as_str()).collect::<Vec<_>>().join(", ")
        ));
    }
    if ints.is_empty() {
        notes.push(
            "nonlinear_predicates requested but no Int variable can carry a polynomial candidate"
                .to_string(),
        );
        return;
    }
    let x = |v: &Var| Expr::int_var(&v.name);
    let mut linear_terms: Vec<Expr> = Vec::new();
    for (i, a) in ints.iter().enumerate() {
        for b in &ints[i + 1..] {
            linear_terms.push(Expr::add(x(a), x(b)));
        }
    }
    for a in &ints {
        for b in &ints {
            if a.name != b.name {
                linear_terms.push(Expr::sub(x(a), x(b)));
            }
        }
    }
    let mut quad_terms: Vec<Expr> = Vec::new();
    for a in &ints {
        quad_terms.push(Expr::mul(x(a), x(a)));
    }
    for (i, a) in ints.iter().enumerate() {
        for b in &ints[i + 1..] {
            quad_terms.push(Expr::mul(x(a), x(b)));
            quad_terms.push(Expr::add(Expr::mul(x(a), x(a)), Expr::mul(x(b), x(b))));
        }
    }
    let var_rhs: Vec<Expr> = ints.iter().map(|v| x(v)).collect();
    let mut values: Vec<i128> = vec![0, 1];
    for (sort, c) in consts {
        if *sort == Sort::Int {
            values.extend([c - 1, *c, c + 1]);
        }
    }
    values.sort_unstable();
    values.dedup();
    let const_rhs: Vec<Expr> = values.into_iter().map(Expr::int).collect();
    let mut truncated = 0usize;
    let mut generated = 0usize;
    for (terms, rhs) in [
        (&linear_terms, &var_rhs),
        (&linear_terms, &const_rhs),
        (&quad_terms, &var_rhs),
        (&quad_terms, &const_rhs),
    ] {
        for term in terms {
            for r in rhs {
                for e in [
                    Expr::ule(term.clone(), r.clone()),
                    Expr::uge(term.clone(), r.clone()),
                ] {
                    if pool.preds.len() >= opts.max_predicates {
                        truncated += 1;
                        continue;
                    }
                    let before = pool.preds.len();
                    pool.push(e);
                    generated += pool.preds.len() - before;
                }
            }
        }
    }
    notes.push(format!(
        "nonlinear_predicates: {generated} polynomial candidate(s) appended"
    ));
    if truncated > 0 {
        notes.push(format!(
            "nonlinear pool truncated at max_predicates {} ({truncated} candidate(s) not generated; raise the cap)",
            opts.max_predicates
        ));
    }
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

enum Outcome {
    Sat(BTreeMap<String, u128>),
    Unsat,
    Unknown,
}

struct Houdini<'a> {
    opts: &'a InvariantSynthOptions,
    queries: usize,
    unknown_dropped: usize,
}

impl Houdini<'_> {
    fn need(&self) -> usize {
        match self.opts.solver.policy {
            AgreementPolicy::PairRequired => 2,
            AgreementPolicy::SingleEngine => 1,
        }
    }
    fn discharge(&mut self, q: &Query) -> Result<Outcome, String> {
        if self.queries >= self.opts.max_queries {
            return Err(refuse(format!(
                "Houdini query cap {} reached; raise max_queries",
                self.opts.max_queries
            )));
        }
        self.queries += 1;
        let results = self.opts.solver.check(q)?;
        let sat = results.iter().filter(|r| r.is_sat()).count();
        let unsat = results.iter().filter(|r| r.is_unsat()).count();
        let need = self.need();
        Ok(if sat >= need && unsat == 0 {
            Outcome::Sat(
                results
                    .iter()
                    .filter_map(|r| r.model().cloned())
                    .next()
                    .unwrap_or_default(),
            )
        } else if unsat >= need && sat == 0 {
            Outcome::Unsat
        } else {
            Outcome::Unknown
        })
    }

    /// Greatest inductive subset, model-guided: one
    /// query per round (`init /\ !/\kept`, then
    /// `/\kept /\ tick /\ !/\kept'`); a SAT model drops
    /// every candidate it concretely falsifies. This is
    /// the standard Houdini iteration and converges to
    /// the same greatest inductive subset as dropping
    /// per-candidate. `eval_at(p, model)` evaluates a
    /// candidate in the model at the relevant cycle,
    /// `None` when the model omits a variable it reads.
    fn run(
        &mut self,
        pool: Vec<Expr>,
        base: &dyn Fn(&[Expr]) -> Query,
        step: &dyn Fn(&[Expr]) -> Query,
        base_eval: &dyn Fn(&Expr, &BTreeMap<String, u128>) -> Option<bool>,
        step_eval: &dyn Fn(&Expr, &BTreeMap<String, u128>) -> Option<bool>,
    ) -> Result<Vec<Expr>, String> {
        let mut kept = pool;
        for (build, eval) in [(base, base_eval), (step, step_eval)] {
            loop {
                if kept.is_empty() {
                    break;
                }
                match self.discharge(&build(&kept))? {
                    Outcome::Unsat => break,
                    Outcome::Unknown => {
                        // Keep the set; final discharge
                        // decides, and a failure then
                        // reports Unknown, not a pool
                        // statement.
                        self.unknown_dropped += 1;
                        break;
                    }
                    Outcome::Sat(model) => {
                        let before = kept.len();
                        kept.retain(|p| eval(p, &model) != Some(false));
                        if kept.len() == before {
                            // Model falsifies the
                            // conjunction but no candidate
                            // could be identified (omitted
                            // variables): named Unknown,
                            // keep the set for discharge.
                            self.unknown_dropped += 1;
                            break;
                        }
                    }
                }
            }
        }
        Ok(kept)
    }
}

/// Evaluate a candidate in a solver model whose keys
/// are `name@cycle` (parameters keep their name).
fn eval_in_model(p: &Expr, model: &BTreeMap<String, u128>, cycle: usize) -> Option<bool> {
    let mut free = BTreeMap::new();
    p.free_vars(&mut free);
    let mut env: BTreeMap<String, u128> = BTreeMap::new();
    for name in free.keys() {
        let value = model
            .get(&format!("{name}@{cycle}"))
            .or_else(|| model.get(name))?;
        // A polynomial candidate evaluated concretely at
        // a huge model value overflows i128 arithmetic;
        // report unevaluable (the candidate survives the
        // round) rather than wrap or panic.
        if contains_mul(p) && (*value as i128).unsigned_abs() > (1u128 << 40) {
            return None;
        }
        env.insert(name.clone(), *value);
    }
    Some(p.eval(&env) != 0)
}

fn validate_options(opts: &InvariantSynthOptions) -> Result<(), String> {
    if opts.max_predicates == 0 {
        return Err(refuse("max_predicates is 0".into()));
    }
    if opts.max_queries == 0 {
        return Err(refuse("max_queries is 0".into()));
    }
    opts.solver.check_shape()
}

/// Synthesize a parametric invariant for `sys` / `bad`
/// and discharge it pair-required. See module docs.
pub fn synthesize_parametric_invariant(
    sys: &ParametricSystem,
    bad: &Expr,
    opts: &InvariantSynthOptions,
) -> Result<ParametricInvariantSynthesis, String> {
    validate_options(opts)?;
    sys.validate()?;
    sys.validate_bad(bad)?;
    let mut vars: Vec<Var> = sys.ts.state.clone();
    vars.extend(sys.params.iter().cloned());
    let mut sources: Vec<Expr> = vec![bad.clone(), sys.domain.clone()];
    if let Some(auto) = &sys.ts.auto_invariant {
        sources.push(auto.clone());
    }
    if let Some(seed) = &opts.seed {
        sources.push(seed.clone());
    }
    let mut const_sources: Vec<Expr> = Vec::new();
    const_sources.extend(sys.ts.init.iter().map(|(_, e)| e.clone()));
    const_sources.extend(sys.ts.next_state.iter().map(|(_, e)| e.clone()));
    const_sources.extend(sys.ts.step.iter().map(|a| a.expr.clone()));
    const_sources.extend(sys.ts.constraints.iter().cloned());
    const_sources.extend(sys.ts.leaves.values().cloned());
    let (pool, mut notes) = build_pool(&vars, &sources, &const_sources, &[], opts)?;
    let pool_size = pool.len();
    let mut houdini = Houdini {
        opts,
        queries: 0,
        unknown_dropped: 0,
    };
    let base = |kept: &[Expr]| {
        let mut q = Query::new();
        q.assert(sys.domain.clone());
        sys.assert_init(&mut q);
        q.assert(sys.at_cycle(&Expr::and(kept.to_vec()), 0).not());
        q
    };
    let step = |kept: &[Expr]| {
        let mut q = Query::new();
        q.assert(sys.domain.clone());
        for k in kept {
            q.assert(sys.at_cycle(k, 0));
        }
        sys.assert_tick(&mut q, 0);
        q.assert(sys.at_cycle(bad, 0).not());
        q.assert(sys.at_cycle(&Expr::and(kept.to_vec()), 1).not());
        q
    };
    let kept = houdini.run(
        pool,
        &base,
        &step,
        &|p, m| eval_in_model(p, m, 0),
        &|p, m| eval_in_model(p, m, 1),
    )?;
    let invariant = Expr::and(kept.clone());
    let proof = prove_safety_parametric_with(
        sys,
        &invariant,
        bad,
        &ParametricOptions {
            solver: opts.solver.clone(),
        },
    )?;
    let (verdict, reason) = match &proof.verdict {
        ParametricVerdict::Proven => (InvariantSynthVerdict::Proven, None),
        ParametricVerdict::VacuousDomain => (
            InvariantSynthVerdict::Unknown,
            Some("parametric domain is empty: nothing proved".to_string()),
        ),
        ParametricVerdict::Unknown(why) => {
            (InvariantSynthVerdict::Unknown, Some(why.clone()))
        }
        ParametricVerdict::NotProven(_) if houdini.unknown_dropped > 0 => (
            InvariantSynthVerdict::Unknown,
            Some(format!(
                "{} candidate(s) dropped on solver-Unknown Houdini queries; pool statement unproven",
                houdini.unknown_dropped
            )),
        ),
        ParametricVerdict::NotProven(_) => (
            InvariantSynthVerdict::NoInvariantWithinPool,
            Some(
                "greatest inductive subset of the pool does not discharge; widen with predicates/seed"
                    .to_string(),
            ),
        ),
    };
    if houdini.unknown_dropped > 0 {
        notes.push(format!(
            "{} candidate(s) dropped on solver-Unknown Houdini queries",
            houdini.unknown_dropped
        ));
    }
    Ok(ParametricInvariantSynthesis {
        verdict,
        invariant,
        dropped: pool_size - kept.len(),
        kept,
        pool_size,
        unknown_dropped: houdini.unknown_dropped,
        queries: houdini.queries,
        proof: Some(proof),
        notes,
        reason,
    })
}

/// Synthesize a Büchi product invariant for `prop`
/// under named fairness, then synthesize and discharge
/// the acceptance rank under it. Neither invariant nor
/// rank is user-supplied. See module docs.
pub fn synthesize_buchi_invariant(
    ts: &TransitionSystem,
    prop: &Prop,
    fairness: &[(String, Prop)],
    opts: &InvariantSynthOptions,
) -> Result<BuchiInvariantSynthesis, String> {
    validate_options(opts)?;
    if ts.state.iter().any(|v| v.name == BUCHI_STATE_VAR) {
        return Err(refuse(format!(
            "state variable `{BUCHI_STATE_VAR}` collides with the Büchi automaton state"
        )));
    }
    let aut = buchi_automaton(prop, fairness)?;
    let trans = crate::buchi::transition_expr(ts, &aut, 0, 2)?;
    let init = crate::buchi::initial_expr(ts, &aut, 2)?;
    let mut vars: Vec<Var> = ts.state.clone();
    vars.push(Var {
        name: BUCHI_STATE_VAR.to_string(),
        sort: Sort::Int,
    });
    let mut sources: Vec<Expr> = Vec::new();
    if let Some(auto) = &ts.auto_invariant {
        sources.push(auto.clone());
    }
    if let Some(seed) = &opts.seed {
        sources.push(seed.clone());
    }
    // Automaton-state range atoms join as sources so the
    // pool spells 0 <= __buchi_state < states.
    sources.push(Expr::uge(Expr::int_var(BUCHI_STATE_VAR), Expr::int(0)));
    sources.push(Expr::ult(
        Expr::int_var(BUCHI_STATE_VAR),
        Expr::int(aut.states.len() as i128),
    ));
    let mut const_sources: Vec<Expr> = Vec::new();
    const_sources.extend(ts.init.iter().map(|(_, e)| e.clone()));
    const_sources.extend(ts.next_state.iter().map(|(_, e)| e.clone()));
    const_sources.extend(ts.step.iter().map(|a| a.expr.clone()));
    const_sources.extend(ts.constraints.iter().cloned());
    const_sources.extend(ts.leaves.values().cloned());
    let guards: Vec<Expr> = (0..aut.states.len())
        .map(|s| Expr::eq(Expr::int_var(BUCHI_STATE_VAR), Expr::int(s as i128)))
        .collect();
    let (pool, mut notes) = build_pool(&vars, &sources, &const_sources, &guards, opts)?;
    notes.push(format!("Büchi automaton: {}", aut.summary()));
    let pool_size = pool.len();
    let mut houdini = Houdini {
        opts,
        queries: 0,
        unknown_dropped: 0,
    };
    let base = |kept: &[Expr]| {
        let mut q = Query::new();
        for (name, expr) in &ts.init {
            let lhs = Expr::var(format!("{name}@0"), ts.state_sort(name).expect("init var"));
            q.assert(Expr::eq(lhs, expr.clone()));
        }
        ts.unroll_tick(&mut q, 0);
        q.assert(init.clone());
        q.assert(ts.at_cycle(&Expr::and(kept.to_vec()), 0).not());
        q
    };
    let step = |kept: &[Expr]| {
        let mut q = Query::new();
        ts.unroll_tick(&mut q, 0);
        for k in kept {
            q.assert(ts.at_cycle(k, 0));
        }
        q.assert(trans.clone());
        q.assert(ts.at_cycle(&Expr::and(kept.to_vec()), 1).not());
        q
    };
    let kept = houdini.run(
        pool,
        &base,
        &step,
        &|p, m| eval_in_model(p, m, 0),
        &|p, m| eval_in_model(p, m, 1),
    )?;
    let invariant = Expr::and(kept.clone());
    let rank = synthesize_buchi_rank(ts, prop, fairness, &invariant, &opts.rank)?;
    let (verdict, reason) = match rank.verdict {
        RankVerdict::Proven => (InvariantSynthVerdict::Proven, None),
        RankVerdict::Unknown => (
            InvariantSynthVerdict::Unknown,
            Some(
                rank.reason
                    .clone()
                    .unwrap_or_else(|| "rank synthesis unknown".to_string()),
            ),
        ),
        RankVerdict::NoRankWithinTemplate if houdini.unknown_dropped > 0 => (
            InvariantSynthVerdict::Unknown,
            Some(format!(
                "{} candidate(s) dropped on solver-Unknown Houdini queries; pool statement unproven",
                houdini.unknown_dropped
            )),
        ),
        RankVerdict::NoRankWithinTemplate => (
            InvariantSynthVerdict::NoInvariantWithinPool,
            Some(
                "no rank in template under the strongest pool invariant; widen pool (predicates/seed) or rank basis"
                    .to_string(),
            ),
        ),
    };
    if houdini.unknown_dropped > 0 {
        notes.push(format!(
            "{} candidate(s) dropped on solver-Unknown Houdini queries",
            houdini.unknown_dropped
        ));
    }
    Ok(BuchiInvariantSynthesis {
        verdict,
        invariant,
        dropped: pool_size - kept.len(),
        kept,
        pool_size,
        unknown_dropped: houdini.unknown_dropped,
        queries: houdini.queries,
        rank: Some(rank),
        notes,
        reason,
    })
}
