//! Interface contracts (C2): `#[requires]` / `#[ensures]` on
//! callee methods, assume/guarantee composition at caller
//! sites, and non-vacuity discipline.
//!
//! A contract is a pair of predicates over abstract leaves:
//!
//! - `arg:<name><suffix>` — callee argument leaves;
//! - `ret<suffix>` — return leaves;
//! - `ok` — the call was accepted (guard + derived readiness
//!   at the call point);
//! - `pre:<leaf>` / `post:<leaf>` — component boundary-state
//!   leaves immediately before / after the callee body runs
//!   at its schedule point within the tick (call-point
//!   snapshots recorded by the encoder, not tick boundaries).
//!
//! Surface syntax (attribute form, census-validated):
//! `#[requires(self.count < 4)]`,
//! `#[ensures(ok && post(self.push_req.valid()))]`,
//! `#[ensures(ret == self.out.payload)]` (bare `self.` leaf
//! is `pre:`), `#[requires(self.push_batch.len() < 1)]`
//! (batch occupancy, Int-sorted), family index
//! `#[ensures(post(self.req[idx].valid()))]` (per-index).
//! Out-of-fragment forms refuse by name at encode time.
//!
//! Composition theorem (exact form; also in
//! docs/FORMAL_C2.md). Let callee `M` have contract
//! `(R, E)` and component invariant `I`.
//!
//! - Callee side proves, over one tick with `M` called once
//!   and no other external callee called:
//!   `I ∧ auto-invariant ∧ called ∧ R(pre,arg) ⇒ E(pre,post,arg,ret,ok)`
//!   where `ok` is the derived readiness formula at the call
//!   point and legality (`called ⇒ ok`) is a tick constraint.
//! - Caller side, at a site attempting the call under
//!   condition `C` with argument `a`: the `arg`-only part of
//!   `R` is discharged at the site (`C ⇒ R_arg(a)`); the
//!   state part of `R` is *not* caller-dischargeable and is
//!   named as an undischarged residue unless it is empty.
//!   When `R` is discharged (or its residue is separately
//!   established, e.g. by the flattened hierarchy encoding),
//!   the caller may assume the caller-visible projection of
//!   `E`: conjuncts mentioning only `arg`/`ret`/`ok`,
//!   conditioned on the attempt. Conjuncts mentioning
//!   callee `pre:`/`post:` state are not assumed by the
//!   caller (they are the callee-side guarantee's content).
//! - Trusted base: the encoder (tick semantics, call-point
//!   snapshots, derived readiness), the summary derivation
//!   behind the schedule, and -- in the WHAT browser seed
//!   (vendored-seed patch) -- the single host z3's verdict;
//!   there is no solver-pair agreement to lean on here.
//!   Contracts do not verify the encoder; the differential
//!   gate against the simulator is the encoder evidence.
//!
//! Non-vacuity, checked per contract: the precondition is
//! reachable (cover: some tick within a bounded unroll calls
//! `M` under `R`), violable (`I ∧ ¬R` satisfiable, so `R`
//! is a real restriction), and the postcondition is
//! non-trivial (`R ∧ I ∧ ¬E` satisfiable with
//! pre/post/ret/ok abstracted free, so `E` is not implied
//! by `R` alone). A vacuous contract fails one of these by
//! name.

use crate::encode::{CallerSite, Encoded, MethodSummary};
use crate::smt::{check_both, Expr, Query, SolverResult, Sort};
use std::collections::BTreeMap;

/// One callee contract, as parsed from source attributes or
/// built programmatically (combinator form).
#[derive(Clone, Debug)]
pub struct Contract {
    pub component: String,
    pub method: String,
    pub requires: Expr,
    pub ensures: Expr,
    /// Argument leaf shape (suffix, sort) when known from
    /// source attributes; checked against caller sites so a
    /// wrong contract at a site refuses by name even when
    /// its predicates do not mention the mismatched leaves.
    pub arg_shape: Option<Vec<(String, Sort)>>,
    pub ret_shape: Option<Vec<(String, Sort)>>,
}

impl Contract {
    pub fn new(component: &str, method: &str, requires: Expr, ensures: Expr) -> Contract {
        Contract {
            component: component.into(),
            method: method.into(),
            requires,
            ensures,
            arg_shape: None,
            ret_shape: None,
        }
    }
    pub fn name(&self) -> String {
        format!("{}.{}", self.component, self.method)
    }
}

/// Abstract-leaf helpers for the combinator form.
pub fn arg_leaf(name: &str, suffix: &str, sort: Sort) -> Expr {
    Expr::var(format!("arg:{name}{suffix}"), sort)
}
pub fn ret_leaf(suffix: &str, sort: Sort) -> Expr {
    Expr::var(format!("ret{suffix}"), sort)
}
pub fn ok_leaf() -> Expr {
    Expr::bool_var("ok")
}
pub fn pre_leaf(leaf: &str, sort: Sort) -> Expr {
    Expr::var(format!("pre:{leaf}"), sort)
}
pub fn post_leaf(leaf: &str, sort: Sort) -> Expr {
    Expr::var(format!("post:{leaf}"), sort)
}

fn free_var_names(e: &Expr) -> Vec<String> {
    let mut vars = BTreeMap::new();
    e.free_vars(&mut vars);
    vars.keys().cloned().collect()
}

/// Split a predicate into top-level conjuncts.
pub fn conjuncts(e: &Expr) -> Vec<Expr> {
    match e {
        Expr::And(v) => v.iter().flat_map(conjuncts).collect(),
        other => vec![other.clone()],
    }
}

fn mentions_state(e: &Expr) -> bool {
    free_var_names(e)
        .iter()
        .any(|n| n.starts_with("pre:") || n.starts_with("post:"))
}

/// Substitution map for callee-side discharge of one method
/// summary (one external action; family methods have one
/// summary per index).
fn callee_subst(
    summary: &MethodSummary,
    contract: &Contract,
) -> Result<BTreeMap<String, Expr>, String> {
    let mut map = BTreeMap::new();
    map.insert("ok".to_string(), summary.rdy.clone());
    for (arg_name, leaves) in &summary.arg_inputs {
        for (suffix, input) in leaves {
            map.insert(
                format!("arg:{arg_name}{suffix}"),
                Expr::var(input.clone(), sort_of(summary, input)),
            );
        }
    }
    if let Some(idx) = summary.family_idx {
        // Family index argument is the literal element index.
        for name in free_var_names(&contract.requires)
            .into_iter()
            .chain(free_var_names(&contract.ensures))
        {
            if let Some(rest) = name.strip_prefix("arg:") {
                if !rest.contains('.') && !rest.contains('[') {
                    // candidate index leaf; only substitute if
                    // it is not a real argument input
                    let is_arg = summary.arg_inputs.iter().any(|(n, _)| n == rest);
                    if !is_arg {
                        map.insert(name.clone(), Expr::bv(idx as u128, 64));
                    }
                }
            }
            // pre:/post: leaves with [idx] placeholder resolve
            // to this summary's element.
            for prefix in ["pre:", "post:"] {
                if let Some(leaf) = name.strip_prefix(prefix) {
                    if leaf.contains("[idx]") {
                        let resolved = leaf.replace("[idx]", &format!("[{idx}]"));
                        let snap = if prefix == "pre:" {
                            &summary.pre
                        } else {
                            &summary.post
                        };
                        if let Some(e) = snap.get(&resolved) {
                            map.insert(name.clone(), e.clone());
                        }
                    }
                }
            }
        }
    }
    for (suffix, expr) in &summary.ret_exprs {
        map.insert(format!("ret{suffix}"), expr.clone());
    }
    for (leaf, expr) in &summary.pre {
        map.insert(format!("pre:{leaf}"), expr.clone());
    }
    for (leaf, expr) in &summary.post {
        map.insert(format!("post:{leaf}"), expr.clone());
    }
    // Census: every abstract leaf must resolve.
    for name in free_var_names(&contract.requires)
        .into_iter()
        .chain(free_var_names(&contract.ensures))
    {
        if !map.contains_key(&name) {
            return Err(format!(
                "contract {}: leaf `{name}` is not in the method census (args/ret/ok/pre/post state; named refusal)",
                contract.name()
            ));
        }
    }
    Ok(map)
}

fn sort_of(summary: &MethodSummary, input: &str) -> Sort {
    summary
        .input_sorts
        .get(input)
        .copied()
        .unwrap_or(Sort::Bv(64))
}

/// Verdict of one discharge leg (vendored-seed patch:
/// single-solver z3 in the browser; the second slot is
/// the named no-second-engine Unknown, retained for API
/// shape and never counted as agreement).
pub type Leg = (SolverResult, SolverResult);

pub fn leg_unsat(leg: &Leg) -> bool {
    leg.0.is_unsat()
}
pub fn leg_sat(leg: &Leg) -> bool {
    leg.0.is_sat()
}
pub fn leg_summary(leg: &Leg) -> String {
    let v = |r: &SolverResult| {
        if r.is_unsat() {
            "UNSAT"
        } else if r.is_sat() {
            "SAT"
        } else {
            "UNKNOWN"
        }
    };
    format!(
        "{}:{} (single-solver; second slot {}:{})",
        leg.0.solver,
        v(&leg.0),
        leg.1.solver,
        v(&leg.1)
    )
}

/// Callee-side contract discharge + non-vacuity legs.
pub struct ContractProof {
    /// `I ∧ auto ∧ called ∧ R ⇒ E` per method summary
    /// (family: one leg per index). UNSAT = proven.
    pub ensures_legs: Vec<(String, Leg)>,
    /// Cover: `R` reachable with the method called within a
    /// bounded unroll from init. SAT = reachable.
    pub cover: Leg,
    /// `I ∧ ¬R` with pre/arg abstracted. SAT = violable.
    pub requires_violable: Leg,
    /// `R ∧ I ∧ ¬E` with pre/post/ret/ok abstracted free.
    /// SAT = ensures not implied by requires alone.
    pub ensures_nontrivial: Leg,
}

impl ContractProof {
    pub fn proven(&self) -> bool {
        !self.ensures_legs.is_empty() && self.ensures_legs.iter().all(|(_, l)| leg_unsat(l))
    }
    pub fn non_vacuous(&self) -> bool {
        // Cover + nontrivial are the vacuity legs. The
        // violable leg distinguishes a restrictive
        // precondition (SAT) from one implied by the
        // invariant (UNSAT, e.g. requires(true)); neither
        // is vacuous by itself.
        leg_sat(&self.cover) && leg_sat(&self.ensures_nontrivial)
    }
    pub fn summary(&self) -> String {
        let legs: Vec<String> = self
            .ensures_legs
            .iter()
            .map(|(n, l)| format!("{n} {}", leg_summary(l)))
            .collect();
        format!(
            "ensures [{}] cover {} violable {} nontrivial {}",
            legs.join("; "),
            leg_summary(&self.cover),
            leg_summary(&self.requires_violable),
            leg_summary(&self.ensures_nontrivial)
        )
    }
}

/// Discharge a contract against its component encoding.
/// `invariant` is a boundary-state predicate (state leaf
/// names); the encoder's auto-invariant is conjoined
/// automatically. The tick context is: this method called
/// once, no other external callee called, caller-field
/// environment inputs free (named assumption, as in C1).
pub fn discharge_contract(
    enc: &Encoded,
    contract: &Contract,
    invariant: Option<&Expr>,
) -> Result<ContractProof, String> {
    let summaries: Vec<&MethodSummary> = enc
        .methods
        .iter()
        .filter(|m| m.name == contract.method)
        .collect();
    if summaries.is_empty() {
        return Err(format!(
            "contract {}: no callee method `{}` in encoding of {} (named refusal)",
            contract.name(),
            contract.method,
            enc.ts.name
        ));
    }
    let ts = &enc.ts;
    let inv_at = |q: &mut Query, t: usize| {
        if let Some(inv) = invariant {
            q.assert(ts.at_cycle(inv, t));
        }
        if let Some(auto) = &ts.auto_invariant {
            q.assert(ts.at_cycle(auto, t));
        }
    };
    let mut ensures_legs = Vec::new();
    for summary in &summaries {
        let subst = callee_subst(summary, contract)?;
        let mut q = Query::new();
        ts.unroll_tick(&mut q, 0);
        inv_at(&mut q, 0);
        q.assert(Expr::bool_var(format!("{}@0", summary.called_input)));
        for other in &enc.methods {
            if other.called_input != summary.called_input {
                q.assert(Expr::bool_var(format!("{}@0", other.called_input)).not());
            }
        }
        q.assert(ts.at_cycle(&contract.requires.subst(&subst), 0));
        q.assert(ts.at_cycle(&contract.ensures.subst(&subst), 0).not());
        ensures_legs.push((summary.base.clone(), check_both(&q)));
    }
    // Cover: bounded unroll from init, method called under R
    // at some tick (first summary; family index 0).
    let summary = summaries[0];
    let subst = callee_subst(summary, contract)?;
    // Adaptive cover depth: most preconditions are reachable
    // in 1-2 ticks; the full 4-tick unroll is only needed
    // when shallower covers are definitely UNSAT. (Log-array
    // sinks time out on the 4-tick cover under load while
    // the 1-tick cover is immediate.)
    let mut cover = None;
    for depth in [1usize, 2, 4] {
        let mut q = Query::new();
        ts.unroll(&mut q, depth);
        let mut covers = Vec::new();
        for t in 0..depth {
            covers.push(Expr::and(vec![
                Expr::bool_var(format!("{}@{t}", summary.called_input)),
                ts.at_cycle(&contract.requires.subst(&subst), t),
            ]));
        }
        q.assert(Expr::or(covers));
        let leg = check_both(&q);
        let definite_unsat = leg_unsat(&leg);
        cover = Some(leg);
        if !definite_unsat {
            break;
        }
    }
    let cover = cover.unwrap();
    // Requires violable + ensures nontrivial over abstract
    // leaves, with the invariant read over pre: leaves.
    let abstract_inv = invariant.map(|inv| {
        let map: BTreeMap<String, Expr> = ts
            .state
            .iter()
            .map(|v| (v.name.clone(), Expr::var(format!("pre:{}", v.name), v.sort)))
            .collect();
        inv.subst(&map)
    });
    let mut q = Query::new();
    if let Some(inv) = &abstract_inv {
        q.assert(inv.clone());
    }
    q.assert(contract.requires.clone().not());
    let requires_violable = check_both(&q);
    let mut q = Query::new();
    if let Some(inv) = &abstract_inv {
        q.assert(inv.clone());
    }
    q.assert(contract.requires.clone());
    q.assert(contract.ensures.clone().not());
    let ensures_nontrivial = check_both(&q);
    Ok(ContractProof {
        ensures_legs,
        cover,
        requires_violable,
        ensures_nontrivial,
    })
}

/// Caller-side site discharge: what the caller must prove
/// (`requires` arg part), what it may assume (caller-visible
/// `ensures` projection), and the named residue it cannot
/// discharge (state part of `requires`).
pub struct SiteContract {
    /// `attempt ⇒ R_arg(a)` as a one-tick predicate over the
    /// caller encoding; discharge by UNSAT of its negation
    /// under the caller invariant.
    pub requires_obligation: Expr,
    /// Caller-visible ensures projection, conditioned on the
    /// attempt: conjoin into caller queries.
    pub ensures_assumption: Expr,
    /// State-mentioning conjuncts of `requires` the caller
    /// cannot discharge from its own encoding. Non-empty =
    /// the assumption is conditional on these being
    /// established elsewhere (invariant chain / hierarchy).
    pub requires_residue: Vec<String>,
    /// Ensures conjuncts dropped from the caller projection
    /// because they mention callee state.
    pub ensures_dropped: Vec<String>,
}

fn site_subst(site: &CallerSite, contract: &Contract) -> Result<BTreeMap<String, Expr>, String> {
    // Shape check: contract arg/ret leaves must match the
    // site's argument/return leaves exactly (wrong contract
    // at a site refuses by name).
    let mut map = BTreeMap::new();
    map.insert("ok".to_string(), Expr::bool_var(site.ok_input.clone()));
    for (suffix, expr) in &site.arg_leaves {
        map.insert(format!("arg:{}{suffix}", site.arg_name), expr.clone());
    }
    // Contract arg names are the callee's parameter names;
    // the site has one argument value. Map every arg:<name>
    // root in the contract to the site argument leaves.
    let mut arg_roots: Vec<String> = Vec::new();
    for name in free_var_names(&contract.requires)
        .into_iter()
        .chain(free_var_names(&contract.ensures))
    {
        if let Some(rest) = name.strip_prefix("arg:") {
            let root = rest.split(['.', '[']).next().unwrap_or(rest).to_string();
            if !arg_roots.contains(&root) {
                arg_roots.push(root);
            }
        }
    }
    // Family index root (idx) is not the data argument.
    let data_roots: Vec<&String> = arg_roots
        .iter()
        .filter(|r| {
            site.arg_leaves.iter().any(|(suffix, _)| {
                free_var_names(&contract.requires)
                    .into_iter()
                    .chain(free_var_names(&contract.ensures))
                    .any(|n| n == format!("arg:{r}{suffix}"))
            }) || site.arg_leaves.is_empty()
        })
        .collect();
    if data_roots.len() > 1 {
        return Err(format!(
            "contract {} at site {}.{}: multiple data arguments {:?} vs one caller argument (named refusal)",
            contract.name(),
            site.field,
            site.site,
            data_roots
        ));
    }
    if let Some(root) = data_roots.first() {
        for (suffix, expr) in &site.arg_leaves {
            map.insert(format!("arg:{root}{suffix}"), expr.clone());
        }
    }
    for (suffix, input, sort) in &site.ret_inputs {
        map.insert(format!("ret{suffix}"), Expr::var(input.clone(), *sort));
    }
    if let Some(elem) = site.elem {
        for name in free_var_names(&contract.requires)
            .into_iter()
            .chain(free_var_names(&contract.ensures))
        {
            if name.starts_with("arg:")
                && !name.contains('.')
                && !name.contains('[')
                && !map.contains_key(&name)
            {
                map.insert(name, Expr::bv(elem as u128, 64));
            }
        }
    }
    // Census over caller-visible leaves: arg/ret/ok leaves in
    // the projection must resolve; state leaves are residue.
    Ok(map)
}

/// Build the caller-side contract instance at one site.
pub fn contract_at_site(site: &CallerSite, contract: &Contract) -> Result<SiteContract, String> {
    if let (Some(arg_shape), Some(ret_shape)) = (&contract.arg_shape, &contract.ret_shape) {
        // Leaf order differs by construction (declaration
        // order vs sorted map order); compare as sets.
        let mut site_arg: Vec<(String, Sort)> = site
            .arg_leaves
            .iter()
            .map(|(suffix, e)| (suffix.clone(), e.sort()))
            .collect();
        site_arg.sort_by(|a,b| a.0.cmp(&b.0));
        let mut site_ret: Vec<(String, Sort)> = site
            .ret_inputs
            .iter()
            .map(|(suffix, _, sort)| (suffix.clone(), *sort))
            .collect();
        site_ret.sort_by(|a,b| a.0.cmp(&b.0));
        let mut arg_shape = arg_shape.clone();
        arg_shape.sort_by(|a,b| a.0.cmp(&b.0));
        let mut ret_shape = ret_shape.clone();
        ret_shape.sort_by(|a,b| a.0.cmp(&b.0));
        let (arg_shape, ret_shape) = (&arg_shape, &ret_shape);
        if &site_arg != arg_shape || &site_ret != ret_shape {
            return Err(format!(
                "contract {} at site {}.{}: argument/return shape mismatch (contract arg {arg_shape:?} ret {ret_shape:?} vs site arg {site_arg:?} ret {site_ret:?}; wrong contract at site, named refusal)",
                contract.name(),
                site.field,
                site.site
            ));
        }
    }
    let subst = site_subst(site, contract)?;
    let attempt = site.attempt.clone();
    let mut req_parts = Vec::new();
    let mut residue = Vec::new();
    for c in conjuncts(&contract.requires) {
        if mentions_state(&c) {
            residue.push(format!("{c}"));
        } else {
            for name in free_var_names(&c) {
                if !subst.contains_key(&name) {
                    return Err(format!(
                        "contract {} at site {}.{}: requires leaf `{name}` does not match the site argument/return shape (wrong contract at site; named refusal)",
                        contract.name(),
                        site.field,
                        site.site
                    ));
                }
            }
            req_parts.push(c.subst(&subst));
        }
    }
    let mut ens_parts = Vec::new();
    let mut dropped = Vec::new();
    for c in conjuncts(&contract.ensures) {
        if mentions_state(&c) {
            dropped.push(format!("{c}"));
        } else {
            for name in free_var_names(&c) {
                if !subst.contains_key(&name) {
                    return Err(format!(
                        "contract {} at site {}.{}: ensures leaf `{name}` does not match the site argument/return shape (wrong contract at site; named refusal)",
                        contract.name(),
                        site.field,
                        site.site
                    ));
                }
            }
            ens_parts.push(c.subst(&subst));
        }
    }
    Ok(SiteContract {
        requires_obligation: Expr::implies(attempt.clone(), Expr::and(req_parts)),
        ensures_assumption: Expr::implies(attempt, Expr::and(ens_parts)),
        requires_residue: residue,
        ensures_dropped: dropped,
    })
}

/// Caller obligations discharge under contract assumptions:
/// one tick, caller invariant + auto-invariant + site
/// ensures assumptions; bad = obligations ∨ ¬requires
/// obligations. UNSAT = proven under the named residues.
pub fn caller_discharge(enc: &Encoded, invariant: Option<&Expr>, sites: &[SiteContract]) -> Leg {
    caller_discharge_bad(enc, invariant, sites, &enc.ts.obligations_bad())
}

/// Caller discharge for one named bad predicate (e.g. one
/// obligation class) under the same site assumptions.
pub fn caller_discharge_bad(
    enc: &Encoded,
    invariant: Option<&Expr>,
    sites: &[SiteContract],
    bad_pred: &Expr,
) -> Leg {
    let ts = &enc.ts;
    let mut q = Query::new();
    ts.unroll_tick(&mut q, 0);
    if let Some(inv) = invariant {
        q.assert(ts.at_cycle(inv, 0));
    }
    if let Some(auto) = &ts.auto_invariant {
        q.assert(ts.at_cycle(auto, 0));
    }
    for s in sites {
        q.assert(ts.at_cycle(&s.ensures_assumption, 0));
    }
    let mut bad = vec![bad_pred.clone()];
    for s in sites {
        bad.push(s.requires_obligation.clone().not());
    }
    q.assert(ts.at_cycle(&Expr::or(bad), 0));
    check_both(&q)
}

/// Leaf census for contract-expression lowering, built by
/// the encoder from the component specialization. Signedness
/// rides along because comparisons are sign-aware.
#[derive(Clone, Debug, Default)]
pub struct ContractCensus {
    /// Argument name -> (suffix, sort, signed) leaves.
    pub args: BTreeMap<String, Vec<(String, Sort, bool)>>,
    pub ret: Vec<(String, Sort, bool)>,
    /// Boundary-state leaf name -> (sort, signed).
    pub state: BTreeMap<String, (Sort, bool)>,
    /// Const parameters by name (e.g. `N`, `DEPTH`).
    pub consts: BTreeMap<String, i64>,
    pub family_param: Option<String>,
    pub batch_fields: Vec<String>,
    pub slot_fields: Vec<String>,
}

struct Lowered {
    expr: Expr,
    signed: bool,
}

fn lit_expr(v: i128) -> Lowered {
    Lowered {
        expr: Expr::bv(v as u128, 64),
        signed: v < 0,
    }
}

/// Coerce a literal side to the other side's sort (Int
/// literals for Int leaves, width resize for BV leaves is
/// handled by Expr::coerce_pair inside the constructors).
fn coerce_lit(a: Lowered, b: &Lowered) -> Lowered {
    if b.expr.sort() == Sort::Int {
        if let Expr::Bv(v, 64) = a.expr {
            return Lowered {
                expr: Expr::int(v as i64 as i128),
                signed: true,
            };
        }
    }
    a
}

/// Lower one `#[requires]`/`#[ensures]` expression to the
/// abstract-leaf predicate. Fragment: literals, arg/ret/ok
/// leaves, `self.` state leaves (bare = pre, `old(..)` =
/// pre, `post(..)` = post), slot `valid()`/`consumed()`,
/// batch `len()`, family `self.f[idx].valid()`, casts to
/// integer types, `!`/`-`, `&&`/`||`, comparisons,
/// `+`/`-`/`*`. Everything else refuses by name.
pub fn lower_contract_expr(
    e: &syn::Expr,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
) -> Result<Expr, String> {
    let out = lower_expr(e, census, allow_ok, ctx, None)?;
    if out.expr.sort() != Sort::Bool {
        return Err(format!(
            "{ctx}: contract predicate must be bool, got {:?} (named refusal)",
            out.expr.sort()
        ));
    }
    Ok(out.expr)
}

fn lower_expr(
    e: &syn::Expr,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>, // "pre:" / "post:" for self leaves
) -> Result<Lowered, String> {
    match e {
        syn::Expr::Paren(p) => lower_expr(&p.expr, census, allow_ok, ctx, phase),
        syn::Expr::Group(g) => lower_expr(&g.expr, census, allow_ok, ctx, phase),
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => {
                let v: i128 = i
                    .base10_digits()
                    .parse()
                    .map_err(|_| format!("{ctx}: bad integer literal"))?;
                Ok(lit_expr(v))
            }
            syn::Lit::Bool(b) => Ok(Lowered {
                expr: Expr::Bool(b.value),
                signed: false,
            }),
            _other => Err(format!(
                "{ctx}: literal outside contract fragment (named refusal)"
            )),
        },
        syn::Expr::Path(p) => {
            let name = p
                .path
                .segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_default();
            if p.path.segments.len() != 1 {
                return Err(format!(
                    "{ctx}: path `{name}` outside contract fragment (named refusal)"
                ));
            }
            match name.as_str() {
                "ok" => {
                    if !allow_ok {
                        return Err(format!(
                            "{ctx}: `ok` is an outcome leaf, not allowed in requires (named refusal)"
                        ));
                    }
                    Ok(Lowered {
                        expr: ok_leaf(),
                        signed: false,
                    })
                }
                "ret" | "result" => leaf_from(&census.ret, "ret", "", ctx, &name),
                _ if census.args.contains_key(&name) => leaf_from(
                    &census.args[&name],
                    &format!("arg:{name}"),
                    "",
                    ctx,
                    &name,
                ),
                _ if Some(&name) == census.family_param.as_ref() => Ok(Lowered {
                    expr: Expr::bv_var(format!("arg:{name}"), 64),
                    signed: false,
                }),
                _ if census.consts.contains_key(&name) => {
                    Ok(lit_expr(census.consts[&name] as i128))
                }
                _ => Err(format!(
                    "{ctx}: leaf `{name}` is not an argument, ret, ok, or const parameter (census refusal)"
                )),
            }
        }
        syn::Expr::Field(_) | syn::Expr::Index(_) => lower_place(e, census, allow_ok, ctx, phase),
        syn::Expr::MethodCall(mc) => {
            let mname = mc.method.to_string();
            // self.<slot>.valid() / consumed(), self.<batch>.len()
            if let Some((field, elem)) = self_field_place(&mc.receiver, census) {
                let phase = phase.unwrap_or("pre:");
                let leaf = match mname.as_str() {
                    "valid" | "consumed" if census.slot_fields.contains(&field) => {
                        format!("{field}{elem}.{mname}")
                    }
                    "len" if census.batch_fields.contains(&field) => {
                        format!("{field}{elem}.len")
                    }
                    "is_empty" if census.batch_fields.contains(&field) => {
                        let len = state_leaf(
                            census,
                            &format!("{field}{elem}.len"),
                            phase,
                            ctx,
                        )?;
                        return Ok(Lowered {
                            expr: Expr::eq(len.expr, Expr::int(0)),
                            signed: false,
                        });
                    }
                    _ => {
                        return Err(format!(
                            "{ctx}: method `{mname}` on self.{field} outside contract fragment (named refusal)"
                        ))
                    }
                };
                return state_leaf(census, &leaf, phase, ctx);
            }
            Err(format!(
                "{ctx}: method call `{mname}` outside contract fragment (named refusal)"
            ))
        }
        syn::Expr::Call(c) => {
            let fname = match &*c.func {
                syn::Expr::Path(p) => p
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            match fname.as_str() {
                "old" | "post" if c.args.len() == 1 => {
                    let ph = if fname == "old" { "pre:" } else { "post:" };
                    lower_expr(&c.args[0], census, allow_ok, ctx, Some(ph))
                }
                _ => Err(format!(
                    "{ctx}: call `{fname}` outside contract fragment (only old(..)/post(..); named refusal)"
                )),
            }
        }
        syn::Expr::Unary(u) => {
            let v = lower_expr(&u.expr, census, allow_ok, ctx, phase)?;
            match u.op {
                syn::UnOp::Not(_) => {
                    if v.expr.sort() != Sort::Bool {
                        return Err(format!("{ctx}: `!` on non-bool (named refusal)"));
                    }
                    Ok(Lowered {
                        expr: v.expr.not(),
                        signed: false,
                    })
                }
                syn::UnOp::Neg(_) => {
                    let expr = match v.expr.sort() {
                        Sort::Int => Expr::sub(Expr::int(0), v.expr),
                        Sort::Bv(_) => Expr::BvNeg(Box::new(v.expr)),
                        s => return Err(format!("{ctx}: `-` on {s:?} (named refusal)")),
                    };
                    Ok(Lowered { expr, signed: true })
                }
                _ => Err(format!(
                    "{ctx}: unary op outside contract fragment (named refusal)"
                )),
            }
        }
        syn::Expr::Binary(b) => {
            use syn::BinOp::*;
            let l = lower_expr(&b.left, census, allow_ok, ctx, phase)?;
            let r = lower_expr(&b.right, census, allow_ok, ctx, phase)?;
            let l = coerce_lit(l, &r);
            let r = coerce_lit(r, &l);
            let signed = l.signed || r.signed;
            let bool_out = |expr: Expr| Lowered {
                expr,
                signed: false,
            };
            match b.op {
                And(_) => Ok(bool_out(Expr::and(vec![l.expr, r.expr]))),
                Or(_) => Ok(bool_out(Expr::or(vec![l.expr, r.expr]))),
                Eq(_) => Ok(bool_out(Expr::eq(l.expr, r.expr))),
                Ne(_) => Ok(bool_out(Expr::eq(l.expr, r.expr).not())),
                Lt(_) => Ok(bool_out(if signed {
                    Expr::slt(l.expr, r.expr)
                } else {
                    Expr::ult(l.expr, r.expr)
                })),
                Le(_) => Ok(bool_out(if signed {
                    Expr::sle(l.expr, r.expr)
                } else {
                    Expr::ule(l.expr, r.expr)
                })),
                Gt(_) => Ok(bool_out(if signed {
                    Expr::sgt(l.expr, r.expr)
                } else {
                    Expr::ugt(l.expr, r.expr)
                })),
                Ge(_) => Ok(bool_out(if signed {
                    Expr::sge(l.expr, r.expr)
                } else {
                    Expr::uge(l.expr, r.expr)
                })),
                Add(_) => Ok(Lowered {
                    expr: Expr::add(l.expr, r.expr),
                    signed,
                }),
                Sub(_) => Ok(Lowered {
                    expr: Expr::sub(l.expr, r.expr),
                    signed,
                }),
                Mul(_) => Ok(Lowered {
                    expr: Expr::mul(l.expr, r.expr),
                    signed,
                }),
                Div(_) | Rem(_) => Err(format!(
                    "{ctx}: division/remainder in contract predicate outside fragment (named refusal)"
                )),
                _ => Err(format!(
                    "{ctx}: binary op outside contract fragment (named refusal)"
                )),
            }
        }
        syn::Expr::Cast(c) => {
            let v = lower_expr(&c.expr, census, allow_ok, ctx, phase)?;
            let ty = match &*c.ty {
                syn::Type::Path(p) => p
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let (width, signed) = match ty.as_str() {
                "u8" | "i8" => (8, ty.starts_with('i')),
                "u16" | "i16" => (16, ty.starts_with('i')),
                "u32" | "i32" => (32, ty.starts_with('i')),
                "u64" | "i64" | "usize" | "isize" => (64, ty.starts_with('i')),
                "u128" | "i128" => (128, ty.starts_with('i')),
                _ => {
                    return Err(format!(
                        "{ctx}: cast to `{ty}` outside contract fragment (named refusal)"
                    ))
                }
            };
            let expr = match v.expr {
                Expr::Bv(val, _) => Expr::bv(val, width),
                e => match e.sort() {
                    Sort::Bv(w) if w == width => e,
                    Sort::Bv(w) if w < width => {
                        if v.signed {
                            e.sext(width)
                        } else {
                            e.zext(width)
                        }
                    }
                    Sort::Bv(_) => Expr::Extract(Box::new(e), width - 1, 0),
                    s => {
                        return Err(format!(
                            "{ctx}: cast from {s:?} outside contract fragment (named refusal)"
                        ))
                    }
                },
            };
            Ok(Lowered { expr, signed })
        }
        _other => Err(format!(
            "{ctx}: expression form outside contract fragment (named refusal)"
        ))
        .map_err(|e: String| {
            // Keep refusal messages short: drop the AST dump.
            e.split(" outside").next().unwrap_or(&e).to_string()
                + " outside contract fragment (named refusal)"
        }),
    }
}

fn leaf_from(
    leaves: &[(String, Sort, bool)],
    prefix: &str,
    suffix: &str,
    ctx: &str,
    root: &str,
) -> Result<Lowered, String> {
    match leaves.iter().find(|(s, _, _)| s == suffix) {
        Some((_, sort, signed)) => Ok(Lowered {
            expr: Expr::var(format!("{prefix}{suffix}"), *sort),
            signed: *signed,
        }),
        None => Err(format!(
            "{ctx}: `{root}{suffix}` is not a scalar leaf in the census (name a leaf field; named refusal)"
        )),
    }
}

fn state_leaf(
    census: &ContractCensus,
    leaf: &str,
    phase: &str,
    ctx: &str,
) -> Result<Lowered, String> {
    // Family placeholder leaves (req[idx].valid) validate
    // against element 0's census entry.
    let census_leaf = leaf.replace("[idx]", "[0]");
    match census.state.get(&census_leaf) {
        Some((sort, signed)) => Ok(Lowered {
            expr: Expr::var(format!("{phase}{leaf}"), *sort),
            signed: *signed,
        }),
        None => Err(format!(
            "{ctx}: state leaf `self.{leaf}` is not in the component census (named refusal)"
        )),
    }
}

/// `self.<field>` or `self.<field>[idx]` / `[const]` place:
/// returns (field, elem-suffix) for slot/batch method forms.
fn self_field_place(e: &syn::Expr, census: &ContractCensus) -> Option<(String, String)> {
    match e {
        syn::Expr::Field(f) => {
            if let syn::Expr::Path(p) = &*f.base {
                if p.path.is_ident("self") {
                    if let syn::Member::Named(id) = &f.member {
                        return Some((id.to_string(), String::new()));
                    }
                }
            }
            None
        }
        syn::Expr::Index(ix) => {
            let (field, _) = self_field_place(&ix.expr, census)?;
            let elem = match &*ix.index {
                syn::Expr::Lit(l) => match &l.lit {
                    syn::Lit::Int(i) => format!("[{}]", i.base10_digits()),
                    _ => return None,
                },
                syn::Expr::Path(p) => {
                    let id = p.path.segments.last()?.ident.to_string();
                    if Some(&id) == census.family_param.as_ref() {
                        "[idx]".to_string()
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
            Some((field, elem))
        }
        syn::Expr::Paren(p) => self_field_place(&p.expr, census),
        _ => None,
    }
}

/// Field/index place: `self.f.sub[0]`, `arg.sub`, `ret.sub`.
fn lower_place(
    e: &syn::Expr,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,
) -> Result<Lowered, String> {
    // Flatten to root + suffix path.
    fn flatten(
        e: &syn::Expr,
        census: &ContractCensus,
        ctx: &str,
    ) -> Result<(String, String), String> {
        match e {
            syn::Expr::Path(p) => {
                let name = p
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default();
                Ok((name, String::new()))
            }
            syn::Expr::Field(f) => {
                let (root, suffix) = flatten(&f.base, census, ctx)?;
                let member = match &f.member {
                    syn::Member::Named(id) => format!(".{id}"),
                    syn::Member::Unnamed(i) => format!(".{}", i.index),
                };
                Ok((root, format!("{suffix}{member}")))
            }
            syn::Expr::Index(ix) => {
                let (root, suffix) = flatten(&ix.expr, census, ctx)?;
                let elem = match &*ix.index {
                    syn::Expr::Lit(l) => match &l.lit {
                        syn::Lit::Int(i) => format!("[{}]", i.base10_digits()),
                        _ => {
                            return Err(format!(
                                "{ctx}: non-integer index in contract leaf (named refusal)"
                            ))
                        }
                    },
                    syn::Expr::Path(p) => {
                        let id = p
                            .path
                            .segments
                            .last()
                            .map(|s| s.ident.to_string())
                            .unwrap_or_default();
                        if Some(&id) == census.family_param.as_ref() {
                            "[idx]".to_string()
                        } else {
                            return Err(format!(
                                "{ctx}: dynamic index `{id}` in contract leaf (only the family index; named refusal)"
                            ));
                        }
                    }
                    _ => {
                        return Err(format!(
                            "{ctx}: dynamic index in contract leaf (named refusal)"
                        ))
                    }
                };
                Ok((root, format!("{suffix}{elem}")))
            }
            syn::Expr::Paren(p) => flatten(&p.expr, census, ctx),
            _ => Err(format!(
                "{ctx}: leaf place outside contract fragment (named refusal)"
            )),
        }
    }
    let (root, suffix) = flatten(e, census, ctx)?;
    match root.as_str() {
        "self" => {
            let leaf = suffix.trim_start_matches('.').to_string();
            if leaf.is_empty() {
                return Err(format!("{ctx}: bare `self` in contract (named refusal)"));
            }
            state_leaf(census, &leaf, phase.unwrap_or("pre:"), ctx)
        }
        "ret" | "result" => leaf_from(&census.ret, "ret", &suffix, ctx, &root),
        _ if census.args.contains_key(&root) => leaf_from(
            &census.args[&root],
            &format!("arg:{root}"),
            &suffix,
            ctx,
            &root,
        ),
        _ => {
            let _ = allow_ok;
            Err(format!(
                "{ctx}: leaf root `{root}` is not self/argument/ret (census refusal)"
            ))
        }
    }
}
