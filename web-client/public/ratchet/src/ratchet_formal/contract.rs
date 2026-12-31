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

use crate::encode::{ActionFaults, CallerSite, Encoded, MethodSummary};
use crate::smt::{check_both, DataTypeDef, Expr, FunDef, Query, SolverResult, Sort, Verdict};
use crate::spec::{expr_roots, RefinedUse, SpecParamTy, SpecRegistry, MAX_SPEC_DEPTH};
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
    /// Tier 2 spec definitions referenced by the predicates
    /// (define-fun form). Empty for combinator contracts that
    /// use no specs, and for captured-leaf specs, which keep
    /// the Tier 1 expansion form.
    pub spec_defs: Vec<FunDef>,
    /// Inductive datatype definitions referenced by the
    /// predicates (spec datatypes), declared on every
    /// discharge query.
    pub datatypes: Vec<DataTypeDef>,
    /// Source `#[spec]` names used by the predicates, in
    /// first-use order (spec identity in verdicts).
    pub specs_used: Vec<String>,
    /// Ghost-state leaf names (Tier 2 ghost state): conjuncts
    /// mentioning `pre:`/`post:` ghost leaves are callee-
    /// private — a caller cannot assume ghost ensures, and a
    /// ghost requires is a named residue, never projected.
    pub ghost_leaves: Vec<String>,
    /// Division-guard obligations from `requires` (Tier 2
    /// guarded division): denominator-nonzero (and signed
    /// INT_MIN/-1) predicates over abstract leaves that no
    /// syntactic guard in the predicate discharges. The
    /// caller discharges the arg-only part at the site; the
    /// state part is named residue. Callee-side discharge
    /// assumes them (they are part of the precondition's
    /// well-definedness).
    pub requires_div_guards: Vec<Expr>,
    /// Division-guard obligations from `ensures`: discharged
    /// callee-side from invariant + requires + called (an
    /// obligation leg per guard), never assumed.
    pub ensures_div_guards: Vec<Expr>,
    /// Method kind: "callee" | "once" | "commit".
    /// Contracts (requires/ensures/axiom) are callee-only;
    /// never_panics/total also mark once/commit actions.
    pub kind: String,
    /// Whether source carried a requires/ensures predicate
    /// (combinator contracts always do). An action-only
    /// never_panics/total marker has no predicate legs.
    pub has_contract_predicate: bool,
    /// Tier 2 totality: `#[never_panics]` — no fault
    /// (div-zero, overflow, slot/batch lifecycle,
    /// readiness/call fault, assert, and every other
    /// obligation class the action raises) under requires
    /// + invariant, discharged as a contract verdict leg.
    pub never_panics: bool,
    /// Tier 2 totality: `#[total]` — never_panics plus a
    /// bounded-loop census over the action body (including
    /// inlined helpers/bound callees). Loops bounded by
    /// construction only; this is not a general
    /// termination prover, and an unbounded/data-dependent
    /// loop in a total body refuses by name.
    pub total: bool,
    /// `#[total(variant = <expr>)]` termination variant
    /// text, when spelled. Data-dependent loops then carry
    /// per-iteration decrease + bounded-below obligations
    /// (`termination-variant` fault class) discharged
    /// pair-required alongside the loop-bound obligation;
    /// a declared variant that no loop consumed refuses
    /// at discharge by name.
    pub total_variant: Option<String>,
    /// Tier 2 axiom: listing name of the assumed ensures,
    /// when `#[axiom]` marks this contract. The ensures is
    /// assumed without discharge (opt-in only, default
    /// off); every verdict depending on it lists this name.
    pub axiom: Option<String>,
    /// Whether the axiom name was spelled explicitly
    /// (`#[axiom(name = "...")]`) rather than defaulted to
    /// `<component>.<method>` (hierarchy renaming).
    pub axiom_explicit: bool,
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
            spec_defs: Vec::new(),
            datatypes: Vec::new(),
            specs_used: Vec::new(),
            ghost_leaves: Vec::new(),
            requires_div_guards: Vec::new(),
            ensures_div_guards: Vec::new(),
            kind: "callee".to_string(),
            has_contract_predicate: true,
            never_panics: false,
            total: false,
            total_variant: None,
            axiom: None,
            axiom_explicit: false,
        }
    }
    pub fn name(&self) -> String {
        format!("{}.{}", self.component, self.method)
    }
    /// Combinator form of `#[never_panics]`.
    pub fn never_panics(mut self) -> Contract {
        self.never_panics = true;
        self
    }
    /// Combinator form of `#[total]` (implies never_panics).
    pub fn total(mut self) -> Contract {
        self.total = true;
        self.never_panics = true;
        self
    }
    /// Combinator form of `#[total(variant = <expr>)]`:
    /// names the variant the encoding's
    /// `termination-variant` obligations were generated
    /// from (the obligations themselves come from the
    /// source annotation at encode time).
    pub fn total_variant(mut self, variant: &str) -> Contract {
        self.total = true;
        self.never_panics = true;
        self.total_variant = Some(variant.to_string());
        self
    }
    /// Combinator form of `#[axiom(name = "...")]`: the
    /// ensures is assumed without discharge and every
    /// dependent verdict lists `name`.
    pub fn axiom(mut self, name: &str) -> Contract {
        self.axiom = Some(name.to_string());
        self.axiom_explicit = true;
        self
    }
    /// Register the SMT `define-fun` form of a Lean spec
    /// reference (Tier 3 step 4), generated from the same
    /// Lean definition by `leanspec::lean_spec_smt_form`
    /// or supplied as a Tier 2 equivalent. The form's name
    /// must be the reference's application name; without
    /// it, SMT discharge refuses by name.
    /// Register inductive datatype definitions the
    /// predicates reference (combinator form).
    pub fn with_datatypes(mut self, datatypes: Vec<DataTypeDef>) -> Contract {
        for dt in datatypes {
            if !self.datatypes.iter().any(|d| d.name == dt.name) {
                self.datatypes.push(dt);
            }
        }
        self
    }
    pub fn with_lean_spec_smt_form(mut self, form: FunDef) -> Contract {
        if !self.spec_defs.iter().any(|d| d.name == form.name) {
            self.spec_defs.push(form);
        }
        self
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

fn mentions_ghost(e: &Expr, ghost_leaves: &[String]) -> bool {
    free_var_names(e).iter().any(|n| {
        let leaf = n
            .strip_prefix("pre:")
            .or_else(|| n.strip_prefix("post:"))
            .unwrap_or(n);
        ghost_leaves.iter().any(|g| g == leaf)
    })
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
    /// Source spec names the contract predicates reference.
    pub specs_used: Vec<String>,
    /// Ensures division-guard obligation legs (Tier 2):
    /// `I ∧ auto ∧ called ∧ R ∧ ¬guard` per summary per
    /// guard. UNSAT = guard discharged callee-side.
    pub div_guard_legs: Vec<(String, Leg)>,
    /// Tier 2 totality legs: per action,
    /// `I ∧ auto ∧ called ∧ R ∧ fault(action)` where fault
    /// is every obligation class the action raises plus
    /// call-fault, with the action's own call legality
    /// excluded. UNSAT = never_panics discharged. Empty
    /// when the contract carries no totality marker.
    pub never_panics_legs: Vec<(String, Leg)>,
    /// Termination-variant legs: per action, the
    /// `termination-variant` obligations alone under the
    /// never-panics context. UNSAT pair-required =
    /// decrease + bounded-below discharged. Empty when no
    /// variant loop lowered into the action.
    pub variant_legs: Vec<(String, Leg)>,
    /// Loop-invariant legs: per action, the
    /// `loop-invariant` entry+preservation obligations
    /// alone. UNSAT pair-required = invariant established
    /// and preserved. Empty when no annotated loop.
    pub loop_invariant_legs: Vec<(String, Leg)>,
    /// Assumption cut applied: loop-invariant head facts
    /// (`iter_cond => invariant`) were asserted as
    /// assumptions in ensures / div-guard / never-panics /
    /// variant legs. Only ever true when the corresponding
    /// entry+preservation leg proved pair-required first;
    /// an unproven invariant assumes nothing, and the
    /// summary names the cut whenever it was applied.
    pub loop_invariant_cut_applied: bool,
    /// Variant text from the contract, or recovered from
    /// the loop census (helper-marked variant).
    pub total_variant: Option<String>,
    /// Whether the contract is `#[total]` (never_panics
    /// plus the bounded-loop census in `loop_census`).
    pub total: bool,
    /// Bounded-loop census entries for the action(s).
    pub loop_census: Vec<String>,
    /// Axiom listing names this verdict depends on: the
    /// contract's own `#[axiom]` plus any axiom contract
    /// assumed at a caller site inside the action. Always
    /// listed in the summary (empty = no axiom dependency);
    /// a verdict that silently depends on an axiom is a
    /// defect.
    pub axioms_used: Vec<String>,
    /// Ensures assumed under an axiom, not discharged.
    pub ensures_assumed: bool,
    /// Named legs not run, with reasons (axiom ensures /
    /// div-guards assumed; predicate legs of an action-only
    /// totality marker).
    pub not_run: Vec<String>,
    /// Caller-site requires residue the never-panics legs
    /// are conditional on (state conjuncts the caller
    /// cannot discharge), named exactly.
    pub requires_residue: Vec<String>,
    /// Callee never_panics/total contracts assumed at
    /// caller sites inside the action, conditional on
    /// their requires (arg part discharged as an
    /// obligation in the leg; state part in
    /// `requires_residue`).
    pub never_panics_assumed: Vec<String>,
    /// Caller-site contracts assumed in the never-panics
    /// legs (proven and axiom alike, both listed).
    pub contracts_used: Vec<String>,
}

impl ContractProof {
    /// Ensures discharged (not assumed): legs present and
    /// all UNSAT, div-guards discharged.
    pub fn ensures_proven(&self) -> bool {
        !self.ensures_assumed
            && !self.ensures_legs.is_empty()
            && self.ensures_legs.iter().all(|(_, l)| leg_unsat(l))
            && self.div_guard_legs.iter().all(|(_, l)| leg_unsat(l))
    }
    /// Never-panics discharged: legs present and all UNSAT.
    pub fn never_panics_proven(&self) -> bool {
        !self.never_panics_legs.is_empty()
            && self.never_panics_legs.iter().all(|(_, l)| leg_unsat(l))
    }
    /// Variant decrease + bounded-below discharged
    /// pair-required (vacuously true with no variant legs;
    /// a declared-but-unconsumed variant refuses at
    /// discharge, so emptiness here is never a silent
    /// pass for a spelled variant).
    pub fn variant_proven(&self) -> bool {
        self.variant_legs.iter().all(|(_, l)| leg_unsat(l))
    }
    pub fn loop_invariant_proven(&self) -> bool {
        self.loop_invariant_legs.iter().all(|(_, l)| leg_unsat(l))
    }
    /// Fully proven with no axiom dependency. An
    /// axiom-assumed ensures is never `proven`, however
    /// the other legs (never_panics, a second proven
    /// contract) discharge.
    pub fn proven(&self) -> bool {
        self.axioms_used.is_empty()
            && !self.ensures_assumed
            && (self.ensures_proven()
                || (self.ensures_legs.is_empty() && self.never_panics_proven()))
            && self.never_panics_legs.iter().all(|(_, l)| leg_unsat(l))
            && self.variant_proven()
            && self.loop_invariant_proven()
            && self.div_guard_legs.iter().all(|(_, l)| leg_unsat(l))
    }
    /// One-line verdict naming assumption vs proof.
    pub fn verdict(&self) -> String {
        if self.ensures_assumed {
            let mut v = format!(
                "assumed (axiom [{}]; ensures not discharged)",
                self.axioms_used.join(", ")
            );
            if self.never_panics_proven() {
                v.push_str("; never-panics proven");
            }
            v
        } else if self.proven() {
            if self.never_panics_proven() && self.total {
                match &self.total_variant {
                    Some(v) => format!(
                        "proven (total: never-panics + variant `{v}` decrease/bounded-below + loop-bound)"
                    ),
                    None => {
                        "proven (total: never-panics + bounded-loop census)"
                            .to_string()
                    }
                }
            } else if self.never_panics_proven() {
                "proven (incl. never-panics)".to_string()
            } else {
                "proven".to_string()
            }
        } else {
            "not proven".to_string()
        }
    }
    pub fn non_vacuous(&self) -> bool {
        // Cover + nontrivial are the vacuity legs. The
        // violable leg distinguishes a restrictive
        // precondition (SAT) from one implied by the
        // invariant (UNSAT, e.g. requires(true)); neither
        // is vacuous by itself. An action-only totality
        // marker has no predicate: its nontrivial leg is
        // named not-run and cover (action reachable under
        // the invariant) is the vacuity leg that runs.
        let nontrivial_ok = leg_sat(&self.ensures_nontrivial)
            || self
                .not_run
                .iter()
                .any(|n| n.starts_with("ensures-nontrivial:"));
        leg_sat(&self.cover) && nontrivial_ok
    }
    pub fn summary(&self) -> String {
        let legs: Vec<String> = self
            .ensures_legs
            .iter()
            .map(|(n, l)| format!("{n} {}", leg_summary(l)))
            .collect();
        let specs = if self.specs_used.is_empty() {
            String::new()
        } else {
            format!(" specs [{}]", self.specs_used.join(", "))
        };
        let guards = if self.div_guard_legs.is_empty() {
            String::new()
        } else {
            format!(
                " div-guards [{}]",
                self.div_guard_legs
                    .iter()
                    .map(|(n, l)| format!("{n} {}", leg_summary(l)))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        };
        let never = if self.never_panics_legs.is_empty() {
            String::new()
        } else {
            format!(
                " never-panics [{}]",
                self.never_panics_legs
                    .iter()
                    .map(|(n, l)| format!("{n} {}", leg_summary(l)))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        };
        let variant = if self.variant_legs.is_empty() {
            String::new()
        } else {
            format!(
                " variant [{}]",
                self.variant_legs
                    .iter()
                    .map(|(n, l)| format!("{n} {}", leg_summary(l)))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        };
        let loop_inv = if self.loop_invariant_legs.is_empty() {
            String::new()
        } else {
            format!(
                " loop-invariant [{}]",
                self.loop_invariant_legs
                    .iter()
                    .map(|(n, l)| format!("{n} {}", leg_summary(l)))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        };
        let loop_cut = if self.loop_invariant_cut_applied {
            " loop-invariant-cut"
        } else {
            ""
        };
        let loops = if self.total {
            format!(
                " total loops [{}]",
                if self.loop_census.is_empty() {
                    "none".to_string()
                } else {
                    self.loop_census.join("; ")
                }
            )
        } else {
            String::new()
        };
        let assumed = if self.ensures_assumed {
            " ensures-assumed"
        } else {
            ""
        };
        let not_run = if self.not_run.is_empty() {
            String::new()
        } else {
            format!(" not-run [{}]", self.not_run.join("; "))
        };
        let residue = if self.requires_residue.is_empty() {
            String::new()
        } else {
            format!(" residue [{}]", self.requires_residue.join("; "))
        };
        let contracts_used = if self.contracts_used.is_empty() {
            String::new()
        } else {
            format!(" contracts [{}]", self.contracts_used.join(", "))
        };
        let np_assumed = if self.never_panics_assumed.is_empty() {
            String::new()
        } else {
            format!(
                " never-panics-assumed [{}]",
                self.never_panics_assumed.join(", ")
            )
        };
        // Axiom listing is unconditional: every verdict
        // summary names its axiom dependencies, empty or not.
        format!(
            "ensures [{}] cover {} violable {} nontrivial {}{specs}{guards}{never}{variant}{loop_inv}{loop_cut}{loops}{assumed} axioms [{}]{contracts_used}{not_run}{residue}{np_assumed}",
            legs.join("; "),
            leg_summary(&self.cover),
            leg_summary(&self.requires_violable),
            leg_summary(&self.ensures_nontrivial),
            self.axioms_used.join(", ")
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
    discharge_contract_with_sites(enc, contract, invariant, &[])
}

/// Discharge with caller-site contracts for sites inside
/// the action: their ensures projections are assumed in
/// the never-panics legs only (so a call fault can be
/// discharged by a downstream `ensures(ok)`), their
/// requires arg parts are obligations in those legs, and
/// their state residue / axiom / never-panics assumptions
/// are listed in the proof. The ensures leg itself does
/// not assume site contracts, so it carries no site
/// dependency.
pub fn discharge_contract_with_sites(
    enc: &Encoded,
    contract: &Contract,
    invariant: Option<&Expr>,
    sites: &[SiteContract],
) -> Result<ContractProof, String> {
    // Tier 3 step 4: a Lean spec reference with no SMT
    // form (no define-fun registered under its
    // application name, from `leanspec::lean_spec_smt_form`
    // or a Tier 2 equivalent) refuses SMT discharge by
    // name. The Lean path discharges it; nothing is
    // silently abstracted on the SMT side.
    for qualified in crate::leanspec::lean_spec_refs(&contract.requires)
        .into_iter()
        .chain(crate::leanspec::lean_spec_refs(&contract.ensures))
    {
        let app = crate::leanspec::lean_spec_app_name(&qualified);
        if !contract.spec_defs.iter().any(|d| d.name == app) {
            return Err(format!(
                "contract {}: lean spec `{qualified}` has no SMT form \
                 (named refusal; discharge via the Lean path, or register \
                 a define-fun form from leanspec::lean_spec_smt_form / a \
                 Tier 2 equivalent)",
                contract.name()
            ));
        }
    }
    // Coerce Lean spec application arguments to their
    // SMT forms' parameter sorts (surface literals are
    // BV64; Nat/Int form parameters are SMT Int).
    let contract_owned;
    let contract = if crate::leanspec::lean_spec_refs(&contract.requires).is_empty()
        && crate::leanspec::lean_spec_refs(&contract.ensures).is_empty()
    {
        contract
    } else {
        let mut c = contract.clone();
        c.requires = crate::leanspec::coerce_lean_spec_args(&c.requires, &c.spec_defs)?;
        c.ensures = crate::leanspec::coerce_lean_spec_args(&c.ensures, &c.spec_defs)?;
        contract_owned = c;
        &contract_owned
    };
    let summaries: Vec<&MethodSummary> = enc
        .methods
        .iter()
        .filter(|m| m.name == contract.method)
        .collect();
    let records: Vec<&ActionFaults> = enc
        .action_faults
        .iter()
        .filter(|r| r.method == contract.method)
        .collect();
    if summaries.is_empty() && records.is_empty() {
        return Err(format!(
            "contract {}: no callee method `{}` in encoding of {} (named refusal)",
            contract.name(),
            contract.method,
            enc.ts.name
        ));
    }
    if summaries.is_empty() && (contract.has_contract_predicate || contract.axiom.is_some()) {
        return Err(format!(
            "contract {}: no callee method `{}` in encoding of {} (predicate/axiom contracts are callee-only; named refusal)",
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
    let mut not_run: Vec<String> = Vec::new();
    let ensures_assumed = contract.axiom.is_some();
    // Loop-invariant legs first (assumption cut): entry +
    // preservation discharge pair-required BEFORE any head
    // fact is assumed anywhere. Only bases whose leg
    // proves UNSAT may assert their `iter_cond =>
    // invariant` cuts in the ensures / div-guard /
    // never-panics / variant legs below; an unproven
    // invariant assumes nothing. The leg context here is
    // the never-panics context (own call legality
    // excluded, site ensures assumed); the ensures /
    // div-guard legs additionally require no sites, so a
    // cut proved using a site contract never imports that
    // dependency into the ensures leg.
    let has_loop_inv = records
        .iter()
        .any(|r| r.faults.iter().any(|(c, _)| c == "loop-invariant"));
    let mut loop_invariant_legs: Vec<(String, Leg)> = Vec::new();
    let mut loop_census: Vec<String> = Vec::new();
    let mut leg_records: Vec<&ActionFaults> = Vec::new();
    let mut cut_proven_bases: Vec<String> = Vec::new();
    let mut loop_invariant_cut_applied = false;
    if contract.never_panics || contract.total || has_loop_inv {
        leg_records = if summaries.is_empty() {
            records.clone()
        } else {
            let mut v = Vec::new();
            for summary in &summaries {
                let rec = records
                    .iter()
                    .find(|r| r.base == summary.base)
                    .ok_or_else(|| {
                        format!(
                            "contract {}: no action fault record for `{}` in encoding of {} (named refusal)",
                            contract.name(),
                            summary.base,
                            enc.ts.name
                        )
                    })?;
                v.push(*rec);
            }
            v
        };
        for rec in &leg_records {
            for l in &rec.loops {
                if contract.total && l.starts_with("unbounded:") {
                    return Err(format!(
                        "contract {}: #[total] body contains {l}: unbounded/data-dependent loop refuses by name (bounded-loop census only; #[total] is not a general termination prover; named refusal)",
                        contract.name()
                    ));
                }
                if !loop_census.contains(l) {
                    loop_census.push(l.clone());
                }
            }
        }
        for rec in &leg_records {
            let inv_bad: Vec<Expr> = rec
                .faults
                .iter()
                .filter(|(c, _)| c == "loop-invariant")
                .map(|(_, e)| e.clone())
                .collect();
            if inv_bad.is_empty() {
                continue;
            }
            let mut q = Query::new();
            q.define_datatypes(&contract.datatypes);
            q.define_all(&contract.spec_defs);
            for site in sites {
                q.define_datatypes(&site.datatypes);
                q.define_all(&site.spec_defs);
            }
            unroll_tick_excluding(ts, &mut q, &rec.call_constraints);
            inv_at(&mut q, 0);
            if let Some(summary) = summaries.iter().find(|m| m.base == rec.base) {
                let subst = callee_subst(summary, contract)?;
                q.assert(Expr::bool_var(format!("{}@0", summary.called_input)));
                for other in &enc.methods {
                    if other.called_input != summary.called_input {
                        q.assert(Expr::bool_var(format!("{}@0", other.called_input)).not());
                    }
                }
                if contract.has_contract_predicate {
                    q.assert(ts.at_cycle(&contract.requires.subst(&subst), 0));
                    for g in &contract.requires_div_guards {
                        q.assert(ts.at_cycle(&g.subst(&subst), 0));
                    }
                }
            }
            for site in sites {
                q.assert(ts.at_cycle(&site.ensures_assumption, 0));
            }
            q.assert(ts.at_cycle(&Expr::or(inv_bad), 0));
            let leg = check_both(&q);
            if leg_unsat(&leg) && !rec.loop_inv_cuts.is_empty() {
                cut_proven_bases.push(rec.base.clone());
            }
            loop_invariant_legs.push((format!("{} loop-invariant", rec.base), leg));
        }
    }
    // Ensures legs: discharged, unless this is an axiom
    // contract (assumed, named not-run) or an action-only
    // totality marker (no predicate).
    let mut ensures_legs = Vec::new();
    if ensures_assumed {
        not_run.push(format!(
            "ensures: assumed under axiom {} (not discharged)",
            contract.axiom.as_deref().unwrap_or("?")
        ));
    } else if !contract.has_contract_predicate {
        not_run.push("ensures: action-only totality marker, no contract predicate".to_string());
    } else {
        for summary in &summaries {
            let subst = callee_subst(summary, contract)?;
            let mut q = Query::new();
            q.define_datatypes(&contract.datatypes);
            q.define_all(&contract.spec_defs);
            ts.unroll_tick(&mut q, 0);
            inv_at(&mut q, 0);
            q.assert(Expr::bool_var(format!("{}@0", summary.called_input)));
            for other in &enc.methods {
                if other.called_input != summary.called_input {
                    q.assert(Expr::bool_var(format!("{}@0", other.called_input)).not());
                }
            }
            q.assert(ts.at_cycle(&contract.requires.subst(&subst), 0));
            // Requires division guards are precondition
            // well-definedness: assumed callee-side, discharged
            // by the caller at the site (or named residue).
            for g in &contract.requires_div_guards {
                q.assert(ts.at_cycle(&g.subst(&subst), 0));
            }
            if sites.is_empty() && cut_proven_bases.contains(&summary.base) {
                if let Some(rec) = records.iter().find(|r| r.base == summary.base) {
                    for cut in &rec.loop_inv_cuts {
                        q.assert(ts.at_cycle(cut, 0));
                        loop_invariant_cut_applied = true;
                    }
                }
            }
            q.assert(ts.at_cycle(&contract.ensures.subst(&subst), 0).not());
            ensures_legs.push((summary.base.clone(), check_both(&q)));
        }
    }
    // Ensures division guards: obligation legs, proved from
    // invariant + requires (+ its guards) + called, per
    // summary. A guard that does not discharge is a SAT leg
    // naming the denominator predicate, never assumed --
    // except under an axiom, where the guard is part of
    // the assumed ensures and named not-run.
    let mut div_guard_legs = Vec::new();
    if ensures_assumed && !contract.ensures_div_guards.is_empty() {
        not_run.push(format!(
            "ensures div-guards ({}): assumed with the axiom ensures (not discharged)",
            contract.ensures_div_guards.len()
        ));
    } else {
        for summary in &summaries {
            let subst = callee_subst(summary, contract)?;
            for (gi, g) in contract.ensures_div_guards.iter().enumerate() {
                let mut q = Query::new();
                q.define_datatypes(&contract.datatypes);
                q.define_all(&contract.spec_defs);
                ts.unroll_tick(&mut q, 0);
                inv_at(&mut q, 0);
                q.assert(Expr::bool_var(format!("{}@0", summary.called_input)));
                for other in &enc.methods {
                    if other.called_input != summary.called_input {
                        q.assert(Expr::bool_var(format!("{}@0", other.called_input)).not());
                    }
                }
                q.assert(ts.at_cycle(&contract.requires.subst(&subst), 0));
                for rg in &contract.requires_div_guards {
                    q.assert(ts.at_cycle(&rg.subst(&subst), 0));
                }
                if sites.is_empty() && cut_proven_bases.contains(&summary.base) {
                    if let Some(rec) = records.iter().find(|r| r.base == summary.base) {
                        for cut in &rec.loop_inv_cuts {
                            q.assert(ts.at_cycle(cut, 0));
                            loop_invariant_cut_applied = true;
                        }
                    }
                }
                q.assert(ts.at_cycle(&g.subst(&subst), 0).not());
                div_guard_legs.push((format!("{} guard{gi} {g}", summary.base), check_both(&q)));
            }
        }
    }
    // Never-panics legs (Tier 2 totality): per action, no
    // fault term the action raises -- every obligation
    // class plus call-fault -- under invariant + auto +
    // requires, with the action's own call legality
    // excluded so readiness is proved, not assumed.
    // Callee context is called-once (legality called => ok
    // stands: being called while not ready is the caller's
    // fault, the body does not run); once/commit actions
    // run unconditionally in the tick.
    let mut never_panics_legs = Vec::new();
    let mut variant_legs: Vec<(String, Leg)> = Vec::new();
    if contract.never_panics || contract.total || has_loop_inv {
        for rec in &leg_records {
            let mut q = Query::new();
            q.define_datatypes(&contract.datatypes);
            q.define_all(&contract.spec_defs);
            for site in sites {
                q.define_datatypes(&site.datatypes);
                q.define_all(&site.spec_defs);
            }
            unroll_tick_excluding(ts, &mut q, &rec.call_constraints);
            inv_at(&mut q, 0);
            if let Some(summary) = summaries.iter().find(|m| m.base == rec.base) {
                let subst = callee_subst(summary, contract)?;
                q.assert(Expr::bool_var(format!("{}@0", summary.called_input)));
                for other in &enc.methods {
                    if other.called_input != summary.called_input {
                        q.assert(Expr::bool_var(format!("{}@0", other.called_input)).not());
                    }
                }
                if contract.has_contract_predicate {
                    q.assert(ts.at_cycle(&contract.requires.subst(&subst), 0));
                    for g in &contract.requires_div_guards {
                        q.assert(ts.at_cycle(&g.subst(&subst), 0));
                    }
                }
            }
            for site in sites {
                q.assert(ts.at_cycle(&site.ensures_assumption, 0));
            }
            // Assumption cut: head facts asserted only
            // because this action's entry+preservation leg
            // already proved pair-required above.
            if cut_proven_bases.contains(&rec.base) {
                for cut in &rec.loop_inv_cuts {
                    q.assert(ts.at_cycle(cut, 0));
                    loop_invariant_cut_applied = true;
                }
            }
            // Termination-variant leg: same context, the
            // variant obligations alone, so the verdict
            // names decrease/bounded-below separately from
            // the loop-bound and fault classes.
            let variant_bad: Vec<Expr> = rec
                .faults
                .iter()
                .filter(|(c, _)| c == "termination-variant")
                .map(|(_, e)| e.clone())
                .collect();
            if !variant_bad.is_empty() {
                let mut vq = q.clone();
                vq.assert(ts.at_cycle(&Expr::or(variant_bad), 0));
                variant_legs.push((format!("{} termination-variant", rec.base), check_both(&vq)));
            }
            // Variant obligations discharge in their own
            // leg above; never-panics keeps every other
            // fault class, loop-bound included.
            let mut bad: Vec<Expr> = rec
                .faults
                .iter()
                .filter(|(c, _)| c != "termination-variant" && c != "loop-invariant")
                .map(|(_, e)| e.clone())
                .collect();
            for site in sites {
                bad.push(site.requires_obligation.clone().not());
            }
            if !(contract.never_panics || contract.total) {
                continue;
            }
            q.assert(ts.at_cycle(&Expr::or(bad), 0));
            let mut classes: Vec<String> = Vec::new();
            for (class, _) in rec
                .faults
                .iter()
                .filter(|(c, _)| c != "termination-variant" && c != "loop-invariant")
            {
                if !classes.contains(class) {
                    classes.push(class.clone());
                }
            }
            never_panics_legs.push((
                format!(
                    "{} fault-classes [{}]",
                    rec.base,
                    if classes.is_empty() {
                        "none".to_string()
                    } else {
                        classes.join(", ")
                    }
                ),
                check_both(&q),
            ));
        }
    }
    // Cover + non-vacuity. Predicate contracts: cover is
    // requires reachable with the method called within a
    // bounded unroll from init; violable/nontrivial over
    // abstract leaves. These legs run under an axiom too
    // (they do not assume the ensures). Action-only
    // totality markers: cover is the action tick reachable
    // under the invariant; violable/nontrivial are named
    // not-run (no predicate to be vacuous).
    let not_run_leg = |why: &str| -> Leg {
        let mk = || SolverResult {
            solver: "not-run".to_string(),
            verdict: Verdict::Unknown(format!("not run: {why}")),
            elapsed: std::time::Duration::ZERO,
            cached: false,
        };
        (mk(), mk())
    };
    let (cover, requires_violable, ensures_nontrivial) = if contract.has_contract_predicate {
        let summary = summaries[0];
        let subst = callee_subst(summary, contract)?;
        // Adaptive cover depth: most preconditions are
        // reachable in 1-2 ticks; the full 4-tick unroll
        // is only needed when shallower covers are
        // definitely UNSAT.
        let mut cover = None;
        for depth in [1usize, 2, 4] {
            let mut q = Query::new();
            q.define_datatypes(&contract.datatypes);
            q.define_all(&contract.spec_defs);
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
        let abstract_inv = invariant.map(|inv| {
            let map: BTreeMap<String, Expr> = ts
                .state
                .iter()
                .map(|v| (v.name.clone(), Expr::var(format!("pre:{}", v.name), v.sort)))
                .collect();
            inv.subst(&map)
        });
        let mut q = Query::new();
        q.define_datatypes(&contract.datatypes);
        q.define_all(&contract.spec_defs);
        if let Some(inv) = &abstract_inv {
            q.assert(inv.clone());
        }
        q.assert(contract.requires.clone().not());
        let requires_violable = check_both(&q);
        let mut q = Query::new();
        q.define_datatypes(&contract.datatypes);
        q.define_all(&contract.spec_defs);
        if let Some(inv) = &abstract_inv {
            q.assert(inv.clone());
        }
        q.assert(contract.requires.clone());
        q.assert(contract.ensures.clone().not());
        let ensures_nontrivial = check_both(&q);
        (cover, requires_violable, ensures_nontrivial)
    } else {
        let mut q = Query::new();
        q.define_datatypes(&contract.datatypes);
        q.define_all(&contract.spec_defs);
        ts.unroll_tick(&mut q, 0);
        inv_at(&mut q, 0);
        let cover = check_both(&q);
        not_run.push(
            "requires-violable: action-only totality marker, no requires predicate".to_string(),
        );
        not_run.push(
            "ensures-nontrivial: action-only totality marker, no ensures predicate".to_string(),
        );
        (
            cover,
            not_run_leg("action-only totality marker"),
            not_run_leg("action-only totality marker"),
        )
    };
    // Axiom / residue / assumption listing: own axiom plus
    // every site dependency the never-panics legs assumed.
    let mut axioms_used: Vec<String> = Vec::new();
    if let Some(name) = &contract.axiom {
        axioms_used.push(name.clone());
    }
    let mut requires_residue: Vec<String> = Vec::new();
    let mut never_panics_assumed: Vec<String> = Vec::new();
    let mut contracts_used: Vec<String> = Vec::new();
    for site in sites {
        if !contracts_used.contains(&site.contract_name) {
            contracts_used.push(site.contract_name.clone());
        }
        for name in &site.axioms_used {
            if !axioms_used.contains(name) {
                axioms_used.push(name.clone());
            }
        }
        for r in &site.requires_residue {
            if !requires_residue.contains(r) {
                requires_residue.push(r.clone());
            }
        }
        if let Some(name) = &site.never_panics_assumed {
            if !never_panics_assumed.contains(name) {
                never_panics_assumed.push(name.clone());
            }
        }
    }
    // A spelled variant that no data-dependent loop
    // consumed is a named refusal, never a silent pass.
    let census_variant = loop_census
        .iter()
        .find(|l| l.starts_with("variant:"))
        .and_then(|l| {
            l.split("variant `")
                .nth(1)
                .and_then(|rest| rest.split('`').next())
                .map(|v| v.to_string())
        });
    if let Some(v) = &contract.total_variant {
        if census_variant.is_none() {
            return Err(format!(
                "contract {}: #[total(variant = {v})] declared but no data-dependent loop consumed it (named refusal)",
                contract.name()
            ));
        }
    }
    let total_variant = contract.total_variant.clone().or(census_variant);
    Ok(ContractProof {
        ensures_legs,
        cover,
        requires_violable,
        ensures_nontrivial,
        specs_used: contract.specs_used.clone(),
        div_guard_legs,
        never_panics_legs,
        variant_legs,
        loop_invariant_legs,
        loop_invariant_cut_applied,
        total_variant,
        total: contract.total,
        loop_census,
        axioms_used,
        ensures_assumed,
        not_run,
        requires_residue,
        never_panics_assumed,
        contracts_used,
    })
}

/// One tick at cycle 0 with named legality constraints
/// excluded (one occurrence each): the never-panics query
/// shape, where the action's own `attempt => ok` call
/// constraints must not assume the readiness being proved.
fn unroll_tick_excluding(ts: &crate::ts::TransitionSystem, q: &mut Query, exclude: &[Expr]) {
    for a in &ts.step {
        let lhs = Expr::var(format!("{}@0", a.target), a.sort);
        q.assert(Expr::eq(lhs, ts.at_cycle(&a.expr, 0)));
    }
    let mut excluded: Vec<Expr> = exclude.to_vec();
    for c in &ts.constraints {
        if let Some(pos) = excluded.iter().position(|e| e == c) {
            excluded.remove(pos);
            continue;
        }
        q.assert(ts.at_cycle(c, 0));
    }
    for (name, expr) in &ts.next_state {
        let lhs = Expr::var(format!("{name}@1"), ts.state_sort(name).expect("next var"));
        q.assert(Expr::eq(lhs, ts.at_cycle(expr, 0)));
    }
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
    /// Tier 2 spec definitions the projected predicates
    /// reference; registered on the caller query.
    pub spec_defs: Vec<FunDef>,
    pub datatypes: Vec<DataTypeDef>,
    /// Source spec names used by the contract.
    pub specs_used: Vec<String>,
    /// Contract identity (`Component.method`) assumed at
    /// this site.
    pub contract_name: String,
    /// Axiom listing names this site's assumption depends
    /// on (the contract's `#[axiom]`, if any). Every
    /// caller verdict built from this site lists them.
    pub axioms_used: Vec<String>,
    /// Callee never_panics/total contract assumed at this
    /// site, conditional on its requires: the arg part is
    /// discharged as `requires_obligation`, the state part
    /// is named in `requires_residue`. The assumption does
    /// not by itself make a `call` ready -- readiness is
    /// the ensures projection's `ok` content.
    pub never_panics_assumed: Option<String>,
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
    if contract.kind != "callee" || !contract.has_contract_predicate {
        return Err(format!(
            "contract {} at site {}.{}: action-only totality marker has no caller-site contract (named refusal)",
            contract.name(),
            site.field,
            site.site
        ));
    }
    if let (Some(arg_shape), Some(ret_shape)) = (&contract.arg_shape, &contract.ret_shape) {
        // Leaf order differs by construction (declaration
        // order vs sorted map order); compare as sets.
        let mut site_arg: Vec<(String, Sort)> = site
            .arg_leaves
            .iter()
            .map(|(suffix, e)| (suffix.clone(), e.sort()))
            .collect();
        site_arg.sort_by(|a, b| a.0.cmp(&b.0));
        let mut site_ret: Vec<(String, Sort)> = site
            .ret_inputs
            .iter()
            .map(|(suffix, _, sort)| (suffix.clone(), *sort))
            .collect();
        site_ret.sort_by(|a, b| a.0.cmp(&b.0));
        let mut arg_shape = arg_shape.clone();
        arg_shape.sort_by(|a, b| a.0.cmp(&b.0));
        let mut ret_shape = ret_shape.clone();
        ret_shape.sort_by(|a, b| a.0.cmp(&b.0));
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
            if mentions_ghost(&c, &contract.ghost_leaves) {
                residue.push(format!("ghost-private requires: {c}"));
            } else {
                residue.push(format!("{c}"));
            }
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
    // Requires division guards (Tier 2): arg/ret/ok-only
    // guards are caller obligations at the site; state (or
    // ghost) guards are named residue.
    for g in &contract.requires_div_guards {
        if mentions_state(g) {
            let kind = if mentions_ghost(g, &contract.ghost_leaves) {
                "ghost-private division guard"
            } else {
                "division guard"
            };
            residue.push(format!("{kind}: {g}"));
        } else {
            for name in free_var_names(g) {
                if !subst.contains_key(&name) {
                    return Err(format!(
                        "contract {} at site {}.{}: division guard leaf `{name}` does not match the site argument/return shape (wrong contract at site; named refusal)",
                        contract.name(),
                        site.field,
                        site.site
                    ));
                }
            }
            req_parts.push(g.subst(&subst));
        }
    }
    let mut ens_parts = Vec::new();
    let mut dropped = Vec::new();
    for c in conjuncts(&contract.ensures) {
        if mentions_state(&c) {
            if mentions_ghost(&c, &contract.ghost_leaves) {
                dropped.push(format!("ghost-private ensures: {c}"));
            } else {
                dropped.push(format!("{c}"));
            }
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
        spec_defs: contract.spec_defs.clone(),
        datatypes: contract.datatypes.clone(),
        specs_used: contract.specs_used.clone(),
        contract_name: contract.name(),
        axioms_used: contract.axiom.iter().cloned().collect(),
        never_panics_assumed: if contract.never_panics || contract.total {
            Some(contract.name())
        } else {
            None
        },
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
    for s in sites {
        q.define_datatypes(&s.datatypes);
        q.define_all(&s.spec_defs);
    }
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

/// Caller-side verdict with its full dependency listing:
/// axiom names, never-panics assumptions, and requires
/// residue are always named (empty lists explicit), so a
/// caller verdict cannot silently depend on an axiom or
/// an undischarged precondition.
pub struct CallerProof {
    pub leg: Leg,
    pub contracts_used: Vec<String>,
    pub axioms_used: Vec<String>,
    pub never_panics_assumed: Vec<String>,
    pub requires_residue: Vec<String>,
    pub ensures_dropped: Vec<String>,
    pub specs_used: Vec<String>,
}

impl CallerProof {
    pub fn proven(&self) -> bool {
        leg_unsat(&self.leg) && self.axioms_used.is_empty()
    }
    pub fn verdict(&self) -> String {
        if leg_unsat(&self.leg) && !self.axioms_used.is_empty() {
            format!(
                "assumed (axiom [{}]; ensures not discharged)",
                self.axioms_used.join(", ")
            )
        } else if leg_unsat(&self.leg) {
            "proven".to_string()
        } else {
            "not proven".to_string()
        }
    }
    pub fn summary(&self) -> String {
        format!(
            "caller discharge {} contracts [{}] axioms [{}] never-panics-assumed [{}] residue [{}] dropped [{}] specs [{}]",
            leg_summary(&self.leg),
            self.contracts_used.join(", "),
            self.axioms_used.join(", "),
            self.never_panics_assumed.join(", "),
            self.requires_residue.join("; "),
            self.ensures_dropped.join("; "),
            self.specs_used.join(", ")
        )
    }
}

fn caller_proof(leg: Leg, sites: &[SiteContract]) -> CallerProof {
    let mut proof = CallerProof {
        leg,
        contracts_used: Vec::new(),
        axioms_used: Vec::new(),
        never_panics_assumed: Vec::new(),
        requires_residue: Vec::new(),
        ensures_dropped: Vec::new(),
        specs_used: Vec::new(),
    };
    for site in sites {
        if !proof.contracts_used.contains(&site.contract_name) {
            proof.contracts_used.push(site.contract_name.clone());
        }
        for name in &site.axioms_used {
            if !proof.axioms_used.contains(name) {
                proof.axioms_used.push(name.clone());
            }
        }
        if let Some(name) = &site.never_panics_assumed {
            if !proof.never_panics_assumed.contains(name) {
                proof.never_panics_assumed.push(name.clone());
            }
        }
        for r in &site.requires_residue {
            if !proof.requires_residue.contains(r) {
                proof.requires_residue.push(r.clone());
            }
        }
        for d in &site.ensures_dropped {
            if !proof.ensures_dropped.contains(d) {
                proof.ensures_dropped.push(d.clone());
            }
        }
        for n in &site.specs_used {
            if !proof.specs_used.contains(n) {
                proof.specs_used.push(n.clone());
            }
        }
    }
    proof
}

/// `caller_discharge` with the dependency listing.
pub fn caller_discharge_proof(
    enc: &Encoded,
    invariant: Option<&Expr>,
    sites: &[SiteContract],
) -> CallerProof {
    caller_proof(caller_discharge(enc, invariant, sites), sites)
}

/// `caller_discharge_bad` with the dependency listing.
pub fn caller_discharge_bad_proof(
    enc: &Encoded,
    invariant: Option<&Expr>,
    sites: &[SiteContract],
    bad_pred: &Expr,
) -> CallerProof {
    caller_proof(caller_discharge_bad(enc, invariant, sites, bad_pred), sites)
}

/// Leaf census for contract-expression lowering, built by
/// the encoder from the component specialization. Signedness
/// rides along because comparisons are sign-aware.
#[derive(Clone, Default)]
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
    /// Ghost-state leaf names in the census (Tier 2): state
    /// leaves that are callee-private at composition.
    pub ghost_leaves: Vec<String>,
    /// Tier 1 `#[spec]` predicate helpers visible at this
    /// contract site, expanded during lowering.
    pub specs: SpecRegistry,
    /// Read-probe derived leaves (probe-in-assertion):
    /// probe field name -> its `expr = ...` source. The
    /// probe name is in `state` (scalar leaf); contract
    /// lowering substitutes `pre:`/`post:` probe variables
    /// with the expression lowered at that phase, so a
    /// contract may read `self.<probe>` / `post(self.<probe>)`
    /// while design code still may not.
    pub probes: BTreeMap<String, syn::Expr>,
    /// `rw` probe field names: force/release is a testbench
    /// action, never a derived leaf; reading one in a
    /// contract refuses by name.
    pub rw_probes: std::collections::BTreeSet<String>,
    /// Stateful probe field names: the accumulator is
    /// CL-sim observation history, excluded from the formal
    /// encoding (no derived leaf — there is no expression to
    /// derive one from); reading one in a contract refuses
    /// by name. Use a `#[ghost]` field for formal history.
    pub state_probes: std::collections::BTreeSet<String>,
}

#[derive(Clone)]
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

/// Lowering state threaded through contract-expression
/// lowering: spec expansion stack (cycle/depth), Tier 2 spec
/// definitions registered by closed spec calls, source spec
/// names used, and bound quantification variables in scope.
#[derive(Default)]
struct LowerState {
    stack: Vec<String>,
    defs: Vec<FunDef>,
    used: Vec<String>,
    bound: Vec<String>,
    /// Denominator expressions known nonzero from syntactic
    /// guards in the enclosing predicate (`d != 0 && ..`,
    /// `d == 0 || ..`): division by one of these needs no
    /// obligation.
    guards: Vec<Expr>,
    /// Division-guard obligations accumulated while lowering
    /// (denominator-nonzero / INT_MIN/-1 predicates over
    /// abstract leaves), in first-use order, deduplicated.
    obligations: Vec<Expr>,
    /// Recursive-spec self-call context stack:
    /// (spec name, self placeholder, return sort) for each
    /// `#[spec(recursive)]` body currently lowering.
    rec_self: Vec<(String, String, Sort)>,
    /// Mutually recursive group currently lowering (member
    /// source names): a call to any member is a placeholder
    /// application, rewritten to the group-mangled name
    /// once every member body has lowered.
    rec_group: Vec<String>,
    /// Completed mutually recursive group members:
    /// source name -> group-mangled definition name.
    rec_done: BTreeMap<String, String>,
    /// Dependent-type invariants assumed while lowering a
    /// spec body (its refined parameters): an obligation
    /// identical to an assumption is discharged by the type,
    /// not re-obligated.
    assumed_invariants: Vec<Expr>,
}

impl LowerState {
    fn note_used(&mut self, name: &str) {
        if !self.used.iter().any(|n| n == name) {
            self.used.push(name.to_string());
        }
    }
    fn register(&mut self, def: FunDef) {
        if !self.defs.iter().any(|d| d.name == def.name) {
            self.defs.push(def);
        }
    }
    fn obligate(&mut self, guard: Expr) {
        if !self.obligations.contains(&guard)
            && !self.assumed_invariants.contains(&guard)
        {
            self.obligations.push(guard);
        }
    }
}

/// Maximum bounded-quantification range size (named cap).
pub const MAX_QUANT_RANGE: i128 = 1024;

/// Lower one `#[requires]`/`#[ensures]` expression to the
/// abstract-leaf predicate. Fragment: literals, arg/ret/ok
/// leaves, `self.` state/ghost leaves (bare = pre,
/// `old(..)` = pre, `post(..)` = post), slot
/// `valid()`/`consumed()`, batch `len()`, family
/// `self.f[idx].valid()`, casts to integer types, `!`/`-`,
/// `&&`/`||`, comparisons, `+`/`-`/`*`, guarded division
/// `/`/`%` (Tier 2: const divisor, syntactically guarded
/// denominator, or a named guard obligation returned to the
/// caller; Rust truncation semantics), `#[spec]` predicate
/// and value calls (Tier 2: closed specs become named
/// define-fun applications, captured-leaf specs keep Tier 1
/// expansion), and bounded quantification
/// `forall(i, lo..hi, pred)` / `exists(i, lo..hi, pred)`
/// unrolled over a const range. Everything else refuses by
/// name. Returns the predicate, the spec definitions it
/// references, the source spec names used, and the
/// division-guard obligations it raised.
pub fn lower_contract_expr(
    e: &syn::Expr,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
) -> Result<(Expr, Vec<FunDef>, Vec<String>, Vec<Expr>, Vec<DataTypeDef>), String> {
    let mut state = LowerState::default();
    collect_guards(e, census, allow_ok, ctx, None, &BTreeMap::new(), &mut state);
    let out = lower_expr(e, census, allow_ok, ctx, None, &BTreeMap::new(), &mut state)?;
    if out.expr.sort() != Sort::Bool {
        return Err(format!(
            "{ctx}: contract predicate must be bool, got {:?} (named refusal)",
            out.expr.sort()
        ));
    }
    Ok((
        out.expr,
        state.defs,
        state.used,
        state.obligations,
        census.specs.datatype_defs(),
    ))
}

/// Lower a probe `expr = ...` value at one phase
/// (`pre:`/`post:` self leaves) in the contract fragment.
/// Used to substitute derived probe leaves; the result is
/// a value expression, not required bool. Argument/ret
/// leaves are cleared: a probe expression reads `self`
/// state and consts only.
pub fn lower_probe_expr(
    e: &syn::Expr,
    census: &ContractCensus,
    phase: &str,
    ctx: &str,
) -> Result<(Expr, Vec<FunDef>, Vec<String>, Vec<Expr>, Vec<DataTypeDef>), String> {
    let mut census = census.clone();
    census.args.clear();
    census.ret.clear();
    census.family_param = None;
    let mut state = LowerState::default();
    collect_guards(
        e,
        &census,
        false,
        ctx,
        Some(phase),
        &BTreeMap::new(),
        &mut state,
    );
    let out = lower_expr(
        e,
        &census,
        false,
        ctx,
        Some(phase),
        &BTreeMap::new(),
        &mut state,
    )?;
    Ok((
        out.expr,
        state.defs,
        state.used,
        state.obligations,
        census.specs.datatype_defs(),
    ))
}

/// Lower `lean_spec("Qualified.Name", args..)` (Tier 3
/// step 4): a reference to a named Lean spec definition.
/// The first argument is the qualified name as a string
/// literal; remaining arguments lower as contract
/// expressions, plus the reserved state-snapshot leaves
/// `pre_state` / `post_state` (bound by the VC-generation
/// leaf binding table to the semantics snapshot terms;
/// no SMT leaf form). Predicate position only: a value
/// Lean spec is spelled through its Tier 2 `#[spec]`
/// equivalent. Census validation of the name/signature
/// against `formal-lean` happens in
/// `leanspec::LeanSpecRegistry::validate` at binding
/// time; lowering records `lean:<qualified>` in
/// `specs_used` for verdict identity.
#[allow(clippy::too_many_arguments)]
fn lower_lean_spec_call(
    c: &syn::ExprCall,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,
    env: &BTreeMap<String, Lowered>,
    state: &mut LowerState,
) -> Result<Lowered, String> {
    let qualified = match c.args.first() {
        Some(syn::Expr::Lit(l)) => match &l.lit {
            syn::Lit::Str(s) => s.value(),
            _ => {
                return Err(format!(
                    "{ctx}: lean_spec first argument must be a qualified-name \
                     string literal (named refusal)"
                ))
            }
        },
        _ => {
            return Err(format!(
                "{ctx}: lean_spec first argument must be a qualified-name \
                 string literal (named refusal)"
            ))
        }
    };
    if qualified.is_empty()
        || !qualified
            .chars()
            .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '.' || ch == '\'')
    {
        return Err(format!(
            "{ctx}: lean_spec name `{qualified}` is not a qualified Lean \
             identifier (named refusal)"
        ));
    }
    let mut args = Vec::new();
    for arg in c.args.iter().skip(1) {
        if let syn::Expr::Path(p) = arg {
            if p.path.segments.len() == 1 {
                let id = p.path.segments[0].ident.to_string();
                if id == "pre_state" || id == "post_state" {
                    let leaf = if id == "pre_state" {
                        "pre:state"
                    } else {
                        "post:state"
                    };
                    args.push(Expr::Var(leaf.to_string(), Sort::Int));
                    continue;
                }
            }
        }
        args.push(lower_expr(arg, census, allow_ok, ctx, phase, env, state)?.expr);
    }
    state.note_used(&format!("lean:{qualified}"));
    Ok(Lowered {
        expr: Expr::App(
            crate::leanspec::lean_spec_app_name(&qualified),
            args,
            Sort::Bool,
        ),
        signed: false,
    })
}

/// Collect syntactic division guards from a predicate: a
/// nonzero test (`d != 0`, `!(d == 0)`, `d > 0`, `0 < d`,
/// `d >= 1`, `1 <= d`) as a conjunct of an `&&` guards
/// divisions in the sibling conjuncts, and a zero test
/// (`d == 0`, `!(d != 0)`, `d <= 0` for unsigned reading is
/// not used) as a disjunct of an `||` guards divisions in
/// the sibling disjuncts — in both cases the division
/// subterm's totalized value at `d == 0` is masked by the
/// guard, so no obligation is owed. Guards are denominator
/// expressions lowered in the current census/env/phase;
/// a guard denominator containing division itself is not
/// collected (its own obligation stands).
#[allow(clippy::too_many_arguments)]
fn collect_guards(
    e: &syn::Expr,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,
    env: &BTreeMap<String, Lowered>,
    state: &mut LowerState,
) {
    fn contains_div(e: &syn::Expr) -> bool {
        match e {
            syn::Expr::Binary(b) => {
                matches!(b.op, syn::BinOp::Div(_) | syn::BinOp::Rem(_))
                    || contains_div(&b.left)
                    || contains_div(&b.right)
            }
            syn::Expr::Unary(u) => contains_div(&u.expr),
            syn::Expr::Paren(p) => contains_div(&p.expr),
            syn::Expr::Group(g) => contains_div(&g.expr),
            syn::Expr::Cast(c) => contains_div(&c.expr),
            syn::Expr::Call(c) => c.args.iter().any(contains_div),
            syn::Expr::MethodCall(mc) => {
                contains_div(&mc.receiver) || mc.args.iter().any(contains_div)
            }
            _ => false,
        }
    }
    fn is_zero(e: &syn::Expr) -> bool {
        match e {
            syn::Expr::Lit(l) => matches!(&l.lit, syn::Lit::Int(i) if i.base10_digits() == "0"),
            syn::Expr::Paren(p) => is_zero(&p.expr),
            syn::Expr::Group(g) => is_zero(&g.expr),
            syn::Expr::Cast(c) => is_zero(&c.expr),
            _ => false,
        }
    }
    fn is_one(e: &syn::Expr) -> bool {
        match e {
            syn::Expr::Lit(l) => matches!(&l.lit, syn::Lit::Int(i) if i.base10_digits() == "1"),
            syn::Expr::Paren(p) => is_one(&p.expr),
            syn::Expr::Group(g) => is_one(&g.expr),
            syn::Expr::Cast(c) => is_one(&c.expr),
            _ => false,
        }
    }
    // Denominator expression a test proves nonzero (for
    // `&&`) or zero (for `||`), if it is such a test.
    fn test_denom(e: &syn::Expr, nonzero: bool) -> Option<syn::Expr> {
        match e {
            syn::Expr::Paren(p) => test_denom(&p.expr, nonzero),
            syn::Expr::Group(g) => test_denom(&g.expr, nonzero),
            syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Not(_)) => {
                test_denom(&u.expr, !nonzero)
            }
            syn::Expr::Binary(b) => {
                use syn::BinOp::*;
                match (b.op, nonzero) {
                    (Ne(_), true) | (Eq(_), false) => {
                        if is_zero(&b.right) {
                            Some((*b.left).clone())
                        } else if is_zero(&b.left) {
                            Some((*b.right).clone())
                        } else {
                            None
                        }
                    }
                    (Gt(_), true) if is_zero(&b.right) => Some((*b.left).clone()),
                    (Lt(_), true) if is_zero(&b.left) => Some((*b.right).clone()),
                    (Ge(_), true) if is_one(&b.right) => Some((*b.left).clone()),
                    (Le(_), true) if is_one(&b.left) => Some((*b.right).clone()),
                    _ => None,
                }
            }
            _ => None,
        }
    }
    match e {
        syn::Expr::Paren(p) => collect_guards(&p.expr, census, allow_ok, ctx, phase, env, state),
        syn::Expr::Group(g) => collect_guards(&g.expr, census, allow_ok, ctx, phase, env, state),
        syn::Expr::Unary(u) => collect_guards(&u.expr, census, allow_ok, ctx, phase, env, state),
        syn::Expr::Binary(b) => {
            let nonzero = match b.op {
                syn::BinOp::And(_) => Some(true),
                syn::BinOp::Or(_) => Some(false),
                _ => None,
            };
            if let Some(nonzero) = nonzero {
                for side in [&b.left, &b.right] {
                    if let Some(denom) = test_denom(side, nonzero) {
                        if !contains_div(&denom) {
                            // Lower in a scratch state so guard
                            // collection itself raises no
                            // obligations/definitions.
                            let mut scratch = LowerState {
                                stack: state.stack.clone(),
                                ..Default::default()
                            };
                            if let Ok(lowered) =
                                lower_expr(&denom, census, allow_ok, ctx, phase, env, &mut scratch)
                            {
                                if !state.guards.contains(&lowered.expr) {
                                    state.guards.push(lowered.expr);
                                }
                            }
                        }
                    }
                }
            }
            collect_guards(&b.left, census, allow_ok, ctx, phase, env, state);
            collect_guards(&b.right, census, allow_ok, ctx, phase, env, state);
        }
        syn::Expr::Call(c) => {
            // old(..)/post(..) phase wrappers: guards inside
            // bind at that phase.
            let fname = match &*c.func {
                syn::Expr::Path(p) => p
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let inner_phase = match fname.as_str() {
                "old" => Some("pre:"),
                "post" => Some("post:"),
                _ => phase,
            };
            for a in &c.args {
                collect_guards(a, census, allow_ok, ctx, inner_phase, env, state);
            }
        }
        _ => {}
    }
}

fn lower_expr(
    e: &syn::Expr,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,             // "pre:" / "post:" for self leaves
    env: &BTreeMap<String, Lowered>, // spec parameters
    state: &mut LowerState,
) -> Result<Lowered, String> {
    match e {
        syn::Expr::Paren(p) => lower_expr(&p.expr, census, allow_ok, ctx, phase, env, state),
        syn::Expr::Group(g) => lower_expr(&g.expr, census, allow_ok, ctx, phase, env, state),
        syn::Expr::Block(b) => match b.block.stmts.as_slice() {
            [syn::Stmt::Expr(e, None)] => lower_expr(e, census, allow_ok, ctx, phase, env, state),
            _ => Err(format!(
                "{ctx}: block must be a single expression (named refusal)"
            )),
        },
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => {
                let v: i128 = i
                    .base10_digits()
                    .parse()
                    .map_err(|_| format!("{ctx}: bad integer literal"))?;
                // A typed suffix fixes width/signedness
                // (`2147483648i32` is BV32, so INT_MIN / -1
                // is recognized); unsuffixed literals keep
                // the BV64 default and coerce to context.
                let (w, signed) = match i.suffix() {
                    "i8" => (8, true),
                    "i16" => (16, true),
                    "i32" => (32, true),
                    "i64" | "isize" => (64, true),
                    "u8" => (8, false),
                    "u16" => (16, false),
                    "u32" => (32, false),
                    "u64" | "usize" => (64, false),
                    _ => return Ok(lit_expr(v)),
                };
                Ok(Lowered {
                    expr: Expr::bv(v as u128, w),
                    signed,
                })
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
            if p.path.segments.len() == 2 {
                let ty = p.path.segments[0].ident.to_string();
                if let Some(dt) = census.specs.datatype(&ty) {
                    let ctor = format!("{ty}_{name}");
                    return dt
                        .construct(&ctor, Vec::new())
                        .map(|expr| Lowered {
                            expr,
                            signed: false,
                        })
                        .map_err(|e| format!("{ctx}: {e}"));
                }
            }
            if p.path.segments.len() != 1 {
                return Err(format!(
                    "{ctx}: path `{name}` outside contract fragment (named refusal)"
                ));
            }
            if let Some(v) = env.get(&name) {
                return Ok(v.clone());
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
        syn::Expr::Field(_) | syn::Expr::Index(_) => {
            lower_place(e, census, allow_ok, ctx, phase, env)
        }
        syn::Expr::MethodCall(mc) => {
            let mname = mc.method.to_string();
            // wrapping_add/sub/mul: BV arithmetic already
            // wraps; no overflow obligation (probe exprs
            // commonly spell these).
            if matches!(
                mname.as_str(),
                "wrapping_add" | "wrapping_sub" | "wrapping_mul"
            ) && mc.args.len() == 1
            {
                let l = lower_expr(&mc.receiver, census, allow_ok, ctx, phase, env, state)?;
                let r = lower_expr(&mc.args[0], census, allow_ok, ctx, phase, env, state)?;
                let signed = l.signed || r.signed;
                let expr = match mname.as_str() {
                    "wrapping_add" => Expr::add(l.expr, r.expr),
                    "wrapping_sub" => Expr::sub(l.expr, r.expr),
                    _ => Expr::mul(l.expr, r.expr),
                };
                return Ok(Lowered { expr, signed });
            }
            // self.<slot>.valid() / consumed(), self.<batch>.len()
            if let Some((field, elem)) = self_field_place(&mc.receiver, census, env) {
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
            // Indexed self place with an unbound index names
            // the dynamic index, not the method.
            if let syn::Expr::Index(ix) = &*mc.receiver {
                if let syn::Expr::Path(p) = &*ix.index {
                    if p.path.segments.len() == 1 {
                        let id = p.path.segments[0].ident.to_string();
                        if Some(&id) != census.family_param.as_ref()
                            && !matches!(env.get(&id).map(|l| &l.expr), Some(Expr::Bv(_, 64)))
                        {
                            return Err(format!(
                                "{ctx}: dynamic index `{id}` in contract leaf (only the family index or a bound quantification variable; named refusal)"
                            ));
                        }
                    }
                }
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
            // Datatype constructor `List::Cons(..)` and the
            // transparent `Box::new(..)` indirection.
            if let syn::Expr::Path(p) = &*c.func {
                if p.path.segments.len() == 2 {
                    let ty = p.path.segments[0].ident.to_string();
                    if ty == "Box" && fname == "new" && c.args.len() == 1 {
                        return lower_expr(&c.args[0], census, allow_ok, ctx, phase, env, state);
                    }
                    if let Some(dt) = census.specs.datatype(&ty).cloned() {
                        let ctor = format!("{ty}_{fname}");
                        let fields = dt
                            .ctors
                            .iter()
                            .find(|(n, _)| n == &ctor)
                            .map(|(_, f)| f.clone());
                        let Some(fields) = fields else {
                            return Err(format!(
                                "{ctx}: datatype `{ty}` has no constructor `{fname}` (named refusal)"
                            ));
                        };
                        if c.args.len() != fields.len() {
                            return Err(format!(
                                "{ctx}: constructor `{ty}::{fname}` takes {} field(s), got {} (named refusal)",
                                fields.len(),
                                c.args.len()
                            ));
                        }
                        let mut arg_exprs = Vec::new();
                        for ((_, fsort), arg) in fields.iter().zip(c.args.iter()) {
                            let lowered =
                                lower_expr(arg, census, allow_ok, ctx, phase, env, state)?;
                            let expr = match (&lowered.expr, fsort) {
                                (Expr::Bv(v, 64), Sort::Bv(w)) if *w != 64 => Expr::bv(*v, *w),
                                _ => lowered.expr,
                            };
                            arg_exprs.push(expr);
                        }
                        return dt
                            .construct(&ctor, arg_exprs)
                            .map(|expr| Lowered {
                                expr,
                                signed: false,
                            })
                            .map_err(|e| format!("{ctx}: {e}"));
                    }
                }
            }
            match fname.as_str() {
                "old" | "post" if c.args.len() == 1 => {
                    let ph = if fname == "old" { "pre:" } else { "post:" };
                    lower_expr(&c.args[0], census, allow_ok, ctx, Some(ph), env, state)
                }
                "forall" | "exists" => {
                    lower_quantifier(&fname, c, census, allow_ok, ctx, phase, env, state)
                }
                "lean_spec" => {
                    lower_lean_spec_call(c, census, allow_ok, ctx, phase, env, state)
                }
                _ if census.specs.get(&fname).is_some() => {
                    lower_spec_call(&fname, c, census, allow_ok, ctx, phase, env, state)
                }
                _ => Err(format!(
                    "{ctx}: call `{fname}` outside contract fragment (only old(..)/post(..), forall/exists, #[spec] predicates, and lean_spec(..); named refusal)"
                )),
            }
        }
        syn::Expr::Unary(u) => {
            let v = lower_expr(&u.expr, census, allow_ok, ctx, phase, env, state)?;
            match u.op {
                syn::UnOp::Deref(_) => Ok(v),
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
            let l = lower_expr(&b.left, census, allow_ok, ctx, phase, env, state)?;
            let r = lower_expr(&b.right, census, allow_ok, ctx, phase, env, state)?;
            let l = coerce_lit(l, &r);
            let r = coerce_lit(r, &l);
            let signed = l.signed || r.signed;
            let bool_out = |expr: Expr| Lowered {
                expr,
                signed: false,
            };
            // Sort discipline by name (a value spec in a
            // bool position, or a predicate spec in an
            // arithmetic position, refuses here rather than
            // panicking in an Expr constructor).
            let bool_op = matches!(b.op, And(_) | Or(_));
            if bool_op && (l.expr.sort() != Sort::Bool || r.expr.sort() != Sort::Bool) {
                return Err(format!(
                    "{ctx}: boolean operator on non-bool operand(s) {:?}/{:?} (a value spec is not a predicate; named refusal)",
                    l.expr.sort(),
                    r.expr.sort()
                ));
            }
            let arith_op = matches!(
                b.op,
                Add(_)
                    | Sub(_)
                    | Mul(_)
                    | Div(_)
                    | Rem(_)
                    | Lt(_)
                    | Le(_)
                    | Gt(_)
                    | Ge(_)
                    | Eq(_)
                    | Ne(_)
            );
            if arith_op
                && !matches!(b.op, Eq(_) | Ne(_))
                && (l.expr.sort() == Sort::Bool || r.expr.sort() == Sort::Bool)
            {
                return Err(format!(
                    "{ctx}: arithmetic/comparison operator on bool operand(s) (a predicate spec is not a value; named refusal)"
                ));
            }
            if arith_op
                && !matches!(b.op, Eq(_) | Ne(_))
                && (l.expr.sort().is_data() || r.expr.sort().is_data())
            {
                return Err(format!(
                    "{ctx}: arithmetic/comparison operator on datatype operand(s) {:?}/{:?} (only ==/!=; named refusal)",
                    l.expr.sort(),
                    r.expr.sort()
                ));
            }
            if matches!(b.op, Eq(_) | Ne(_)) && l.expr.sort() != r.expr.sort() {
                if l.expr.sort().is_data() || r.expr.sort().is_data() {
                    return Err(format!(
                        "{ctx}: equality between datatype and non-datatype operand(s) {:?}/{:?} (named refusal)",
                        l.expr.sort(),
                        r.expr.sort()
                    ));
                }
                // Literal-width repair is coerce_pair's job
                // inside Expr::eq; a Bool vs integer equality
                // is a sort error by name.
                if l.expr.sort() == Sort::Bool || r.expr.sort() == Sort::Bool {
                    return Err(format!(
                        "{ctx}: equality between bool and integer operand(s) (named refusal)"
                    ));
                }
            }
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
                Div(_) | Rem(_) => {
                    // Guarded division (Tier 2): Rust
                    // truncation semantics (toward zero, %
                    // sign of dividend). Admission: const
                    // nonzero divisor, denominator guarded
                    // nonzero by the enclosing predicate, or
                    // a named guard obligation returned with
                    // the predicate (discharged at the use
                    // site or named residue). A const zero
                    // divisor refuses by name. Signed
                    // INT_MIN / -1 (Rust overflow panic) is
                    // a second obligation unless the divisor
                    // is a const other than -1.
                    let is_div = matches!(b.op, Div(_));
                    // Const divisor: a closed denominator
                    // (literal / const-parameter arithmetic)
                    // evaluates concretely. App nodes are not
                    // closed for this purpose (eval refuses
                    // them), so a spec-valued denominator
                    // takes the obligation path.
                    let closed_const = |e: &Expr| -> Option<u128> {
                        let mut vars = BTreeMap::new();
                        e.free_vars(&mut vars);
                        let mut apps = Vec::new();
                        e.app_names(&mut apps);
                        if vars.is_empty() && apps.is_empty() && !e.has_data_app() {
                            Some(e.eval(&BTreeMap::new()))
                        } else {
                            None
                        }
                    };
                    let denom_const: Option<i128> = closed_const(&r.expr).map(|v| v as i128);
                    if denom_const == Some(0) {
                        return Err(format!(
                            "{ctx}: division by const zero in contract/spec predicate (named refusal)"
                        ));
                    }
                    if denom_const.is_none() && !state.guards.contains(&r.expr) {
                        let zero = match r.expr.sort() {
                            Sort::Int => Expr::int(0),
                            Sort::Bv(w) => Expr::bv(0, w),
                            Sort::Bool => {
                                return Err(format!(
                                    "{ctx}: division by bool operand (named refusal)"
                                ))
                            }
                            Sort::Data(name) => {
                                return Err(format!(
                                    "{ctx}: division by datatype `{name}` operand (named refusal)"
                                ))
                            }
                        };
                        state.obligate(Expr::eq(r.expr.clone(), zero).not());
                    }
                    if signed {
                        if let Sort::Bv(w) = l.expr.sort() {
                            // Const values compare modulo the
                            // operand width: an unsuffixed -1
                            // literal lowers at BV64 and
                            // coerces into the division width.
                            let mask = (1u128 << w) - 1;
                            let denom_may_be_minus_one = match denom_const {
                                Some(v) => (v as u128) & mask == mask,
                                None => true,
                            };
                            if denom_may_be_minus_one && w >= 2 {
                                let min = Expr::bv(1u128 << (w - 1), w);
                                let minus_one = Expr::bv((1u128 << w) - 1, w);
                                // Only obligate when the
                                // numerator is not a const
                                // other than INT_MIN.
                                let numer_const = closed_const(&l.expr).map(|v| v & mask);
                                if numer_const != Some(1u128 << (w - 1)) && numer_const.is_none() {
                                    state.obligate(
                                        Expr::and(vec![
                                            Expr::eq(l.expr.clone(), min),
                                            Expr::eq(r.expr.clone(), minus_one),
                                        ])
                                        .not(),
                                    );
                                } else if numer_const == Some(1u128 << (w - 1))
                                    && denom_const.is_some()
                                {
                                    return Err(format!(
                                        "{ctx}: INT_MIN / -1 division overflow in contract/spec predicate (named refusal)"
                                    ));
                                }
                            }
                        }
                    }
                    Ok(Lowered {
                        expr: if is_div {
                            Expr::div_trunc(l.expr, r.expr, signed)
                        } else {
                            Expr::rem_trunc(l.expr, r.expr, signed)
                        },
                        signed,
                    })
                }
                _ => Err(format!(
                    "{ctx}: binary op outside contract fragment (named refusal)"
                )),
            }
        }
        syn::Expr::If(i) => {
            // Conditional expression (recursive-spec base
            // case): `if cond { a } else { b }`, single tail
            // expression per branch, else required.
            let cond = lower_expr(&i.cond, census, allow_ok, ctx, phase, env, state)?;
            if cond.expr.sort() != Sort::Bool {
                return Err(format!("{ctx}: if condition must be bool (named refusal)"));
            }
            fn tail<'a>(block: &'a syn::Block, ctx: &str) -> Result<&'a syn::Expr, String> {
                match block.stmts.as_slice() {
                    [syn::Stmt::Expr(e, None)] => Ok(e),
                    _ => Err(format!(
                        "{ctx}: if branch must be a single expression (named refusal)"
                    )),
                }
            };
            let then = lower_expr(
                tail(&i.then_branch, ctx)?,
                census,
                allow_ok,
                ctx,
                phase,
                env,
                state,
            )?;
            let else_expr = match &i.else_branch {
                Some((_, e)) => e,
                None => {
                    return Err(format!(
                        "{ctx}: if without else in contract/spec predicate (named refusal)"
                    ))
                }
            };
            let els = lower_expr(else_expr, census, allow_ok, ctx, phase, env, state)?;
            let then = coerce_lit(then, &els);
            let els = coerce_lit(els, &then);
            // Unsuffixed literal branch (BV64) resizes to
            // the other branch width.
            let resize_lit = |a: Lowered, b: &Lowered| -> Lowered {
                if let (Expr::Bv(v, 64), Sort::Bv(w)) = (&a.expr, b.expr.sort()) {
                    if w != 64 {
                        return Lowered {
                            expr: Expr::bv(*v, w),
                            signed: a.signed,
                        };
                    }
                }
                a
            };
            let then = resize_lit(then, &els);
            let els = resize_lit(els, &then);
            if then.expr.sort() != els.expr.sort() {
                return Err(format!(
                    "{ctx}: if branches sort {:?} vs {:?} (named refusal)",
                    then.expr.sort(),
                    els.expr.sort()
                ));
            }
            Ok(Lowered {
                signed: then.signed || els.signed,
                expr: Expr::ite(cond.expr, then.expr, els.expr),
            })
        }
        syn::Expr::Reference(r) => lower_expr(&r.expr, census, allow_ok, ctx, phase, env, state),
        syn::Expr::Match(m) => lower_match(m, census, allow_ok, ctx, phase, env, state),
        syn::Expr::Cast(c) => {
            let v = lower_expr(&c.expr, census, allow_ok, ctx, phase, env, state)?;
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
    if census.rw_probes.contains(leaf) {
        return Err(format!(
            "{ctx}: `self.{leaf}` is an rw probe (force/release): it has no derived leaf and cannot be read in a contract/assertion (named refusal; read probes only)"
        ));
    }
    if census.state_probes.contains(leaf) {
        return Err(format!(
            "{ctx}: `self.{leaf}` is a stateful probe accumulator: it is excluded from the formal encoding and cannot be read in a contract/assertion (named refusal; use a #[ghost] field for formal history)"
        ));
    }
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
fn self_field_place(
    e: &syn::Expr,
    census: &ContractCensus,
    env: &BTreeMap<String, Lowered>,
) -> Option<(String, String)> {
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
            let (field, _) = self_field_place(&ix.expr, census, env)?;
            let elem = match &*ix.index {
                syn::Expr::Lit(l) => match &l.lit {
                    syn::Lit::Int(i) => format!("[{}]", i.base10_digits()),
                    _ => return None,
                },
                syn::Expr::Path(p) => {
                    let id = p.path.segments.last()?.ident.to_string();
                    if Some(&id) == census.family_param.as_ref() {
                        "[idx]".to_string()
                    } else if let Some(Expr::Bv(v, 64)) = env.get(&id).map(|l| &l.expr) {
                        // Bound quantification variable (or a
                        // spec parameter bound to a literal):
                        // the index is this unrolled element.
                        format!("[{v}]")
                    } else {
                        return None;
                    }
                }
                _ => return None,
            };
            Some((field, elem))
        }
        syn::Expr::Paren(p) => self_field_place(&p.expr, census, env),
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
    env: &BTreeMap<String, Lowered>,
) -> Result<Lowered, String> {
    // Flatten to root + suffix path.
    fn flatten(
        e: &syn::Expr,
        census: &ContractCensus,
        ctx: &str,
        env: &BTreeMap<String, Lowered>,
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
                let (root, suffix) = flatten(&f.base, census, ctx, env)?;
                let member = match &f.member {
                    syn::Member::Named(id) => format!(".{id}"),
                    syn::Member::Unnamed(i) => format!(".{}", i.index),
                };
                Ok((root, format!("{suffix}{member}")))
            }
            syn::Expr::Index(ix) => {
                let (root, suffix) = flatten(&ix.expr, census, ctx, env)?;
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
                        } else if let Some(Expr::Bv(v, 64)) = env.get(&id).map(|l| &l.expr) {
                            format!("[{v}]")
                        } else {
                            return Err(format!(
                                "{ctx}: dynamic index `{id}` in contract leaf (only the family index or a bound quantification variable; named refusal)"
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
            syn::Expr::Paren(p) => flatten(&p.expr, census, ctx, env),
            _ => Err(format!(
                "{ctx}: leaf place outside contract fragment (named refusal)"
            )),
        }
    }
    let (root, suffix) = flatten(e, census, ctx, env)?;
    if let Some(v) = env.get(&root) {
        if suffix.is_empty() {
            return Ok(v.clone());
        }
        return Err(format!(
            "{ctx}: spec parameter `{root}{suffix}` is a scalar leaf (named refusal)"
        ));
    }
    match root.as_str() {
        "self" => {
            let leaf = suffix.trim_start_matches('.').to_string();
            if leaf.is_empty() {
                return Err(format!("{ctx}: bare `self` in contract (named refusal)"));
            }
            // Config-specialized plain field (`self.base`):
            // a const in probe/contract expressions.
            if let Some(v) = census.consts.get(&leaf) {
                if !census.state.contains_key(&leaf) {
                    return Ok(Lowered {
                        expr: Expr::bv(*v as u128, 64),
                        signed: *v < 0,
                    });
                }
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

/// Const-evaluate a quantification range bound: integer
/// literal, const parameter, cast, negation, or `+`/`-`/`*`
/// of const bounds. Anything else (argument, state leaf,
/// call) is a dynamic range and refuses by name.
fn const_bound(e: &syn::Expr, census: &ContractCensus, ctx: &str) -> Result<i128, String> {
    let dynamic = |what: &str| {
        format!(
            "{ctx}: dynamic quantification range bound `{what}` (only literals and const parameters; named refusal)"
        )
    };
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => i
                .base10_digits()
                .parse::<i128>()
                .map_err(|_| dynamic("literal")),
            _ => Err(dynamic("literal")),
        },
        syn::Expr::Path(p) if p.path.segments.len() == 1 => {
            let name = p.path.segments[0].ident.to_string();
            census
                .consts
                .get(&name)
                .map(|v| *v as i128)
                .ok_or_else(|| dynamic(&name))
        }
        syn::Expr::Cast(c) => const_bound(&c.expr, census, ctx),
        syn::Expr::Paren(p) => const_bound(&p.expr, census, ctx),
        syn::Expr::Group(g) => const_bound(&g.expr, census, ctx),
        syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => {
            Ok(-const_bound(&u.expr, census, ctx)?)
        }
        syn::Expr::Binary(b) => {
            let l = const_bound(&b.left, census, ctx)?;
            let r = const_bound(&b.right, census, ctx)?;
            match b.op {
                syn::BinOp::Add(_) => Ok(l + r),
                syn::BinOp::Sub(_) => Ok(l - r),
                syn::BinOp::Mul(_) => Ok(l * r),
                _ => Err(dynamic("operator")),
            }
        }
        _ => Err(dynamic("expression")),
    }
}

/// Bounded quantification (Tier 2): `forall(i, lo..hi, pred)`
/// / `exists(i, lo..hi, pred)`, also `lo..=hi`. The range is
/// const (literals / const parameters), known at census, and
/// unrolls to a conjunction/disjunction over the elements —
/// encoding stays in the QF logics. The bound variable is an
/// unsigned integer literal per unrolled element; it may
/// index family leaves (`self.req[i].valid()`) and appear in
/// comparisons. Hygiene: the bound variable may not shadow a
/// spec parameter, an enclosing bound variable, a method
/// argument, the family index, a const parameter, or a
/// contract leaf root (`self`/`ok`/`ret`/`result`/`old`/
/// `post`); shadowing refuses by name. An empty range is
/// `true` for forall, `false` for exists.

/// Lower a datatype `match`: scrutinee of datatype sort,
/// flat constructor patterns with binder/wildcard fields
/// (nested patterns refuse by name), optional guards, and
/// a wildcard arm. Exhaustiveness is checked: every
/// constructor covered or a wildcard present, duplicates
/// refuse. Semantics: ite chain over constructor testers,
/// binders bound to selector applications (selectors are
/// total in SMT-LIB; the tester guard makes the taken arm
/// the only one whose selectors are meaningful).
#[allow(clippy::too_many_arguments)]
fn lower_match(
    m: &syn::ExprMatch,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,
    env: &BTreeMap<String, Lowered>,
    state: &mut LowerState,
) -> Result<Lowered, String> {
    let scrut = lower_expr(&m.expr, census, allow_ok, ctx, phase, env, state)?;
    let Sort::Data(sort_name) = scrut.expr.sort() else {
        return Err(format!(
            "{ctx}: match scrutinee sort {:?} is not a datatype (named refusal)",
            scrut.expr.sort()
        ));
    };
    let dt = census
        .specs
        .datatypes
        .values()
        .find(|d| d.name == sort_name)
        .cloned()
        .ok_or_else(|| {
            format!("{ctx}: datatype sort `{sort_name}` not in census (named refusal)")
        })?;
    // Source type name: constructor SMT names are
    // `Type_Ctor`; recover Type from any constructor.
    let mut covered: Vec<String> = Vec::new();
    let mut has_wildcard = false;
    let mut arms: Vec<(Option<Expr>, Lowered)> = Vec::new();
    for arm in &m.arms {
        let mut arm_env = env.clone();
        let cond: Option<Expr> = match &arm.pat {
            syn::Pat::Wild(_) => {
                has_wildcard = true;
                None
            }
            syn::Pat::Ident(p) if p.subpat.is_none() => {
                // Bare binder: binds the whole scrutinee.
                has_wildcard = true;
                arm_env.insert(p.ident.to_string(), scrut.clone());
                None
            }
            syn::Pat::Path(p) if p.path.segments.len() == 2 => {
                let ty = p.path.segments[0].ident.to_string();
                let ctor_src = p.path.segments[1].ident.to_string();
                let ctor = format!("{ty}_{ctor_src}");
                if covered.contains(&ctor) {
                    return Err(format!(
                        "{ctx}: duplicate match arm for constructor `{ty}::{ctor_src}` (named refusal)"
                    ));
                }
                covered.push(ctor.clone());
                Some(
                    dt.is_ctor(&ctor, scrut.expr.clone())
                        .map_err(|e| format!("{ctx}: {e}"))?,
                )
            }
            syn::Pat::TupleStruct(t) if t.path.segments.len() == 2 => {
                let ty = t.path.segments[0].ident.to_string();
                let ctor_src = t.path.segments[1].ident.to_string();
                let ctor = format!("{ty}_{ctor_src}");
                if covered.contains(&ctor) {
                    return Err(format!(
                        "{ctx}: duplicate match arm for constructor `{ty}::{ctor_src}` (named refusal)"
                    ));
                }
                covered.push(ctor.clone());
                let fields = dt
                    .ctors
                    .iter()
                    .find(|(n, _)| n == &ctor)
                    .map(|(_, f)| f.clone())
                    .ok_or_else(|| {
                        format!(
                            "{ctx}: datatype `{ty}` has no constructor `{ctor_src}` (named refusal)"
                        )
                    })?;
                if t.elems.len() != fields.len() {
                    return Err(format!(
                        "{ctx}: match pattern `{ty}::{ctor_src}` binds {} field(s), constructor has {} (named refusal)",
                        t.elems.len(),
                        fields.len()
                    ));
                }
                for (i, elem) in t.elems.iter().enumerate() {
                    match elem {
                        syn::Pat::Wild(_) => {}
                        syn::Pat::Ident(p) if p.subpat.is_none() => {
                            let sel = dt
                                .select(&ctor, i, scrut.expr.clone())
                                .map_err(|e| format!("{ctx}: {e}"))?;
                            arm_env.insert(
                                p.ident.to_string(),
                                Lowered { expr: sel, signed: false },
                            );
                        }
                        syn::Pat::Reference(r) => match &*r.pat {
                            syn::Pat::Ident(p) if p.subpat.is_none() => {
                                let sel = dt
                                    .select(&ctor, i, scrut.expr.clone())
                                    .map_err(|e| format!("{ctx}: {e}"))?;
                                arm_env.insert(
                                    p.ident.to_string(),
                                    Lowered { expr: sel, signed: false },
                                );
                            }
                            _ => {
                                return Err(format!(
                                    "{ctx}: nested match pattern field (flat binder/wildcard only; named refusal)"
                                ))
                            }
                        },
                        _ => {
                            return Err(format!(
                                "{ctx}: nested match pattern field (flat binder/wildcard only; named refusal)"
                            ))
                        }
                    }
                }
                Some(
                    dt.is_ctor(&ctor, scrut.expr.clone())
                        .map_err(|e| format!("{ctx}: {e}"))?,
                )
            }
            _ => {
                return Err(format!(
                    "{ctx}: match pattern outside datatype fragment (constructor/wildcard/binder only; named refusal)"
                ))
            }
        };
        let cond = match (&arm.guard, cond) {
            (Some((_, guard)), Some(c)) => {
                let g = lower_expr(guard, census, allow_ok, ctx, phase, &arm_env, state)?;
                if g.expr.sort() != Sort::Bool {
                    return Err(format!("{ctx}: match guard must be bool (named refusal)"));
                }
                Some(Expr::and(vec![c, g.expr]))
            }
            (Some((_, guard)), None) => {
                let g = lower_expr(guard, census, allow_ok, ctx, phase, &arm_env, state)?;
                if g.expr.sort() != Sort::Bool {
                    return Err(format!("{ctx}: match guard must be bool (named refusal)"));
                }
                Some(g.expr)
            }
            (None, c) => c,
        };
        let body = lower_expr(&arm.body, census, allow_ok, ctx, phase, &arm_env, state)?;
        arms.push((cond, body));
    }
    if !has_wildcard {
        for (ctor, _) in &dt.ctors {
            if !covered.contains(ctor) {
                return Err(format!(
                    "{ctx}: non-exhaustive datatype match: constructor `{ctor}` not covered and no wildcard arm (named refusal)"
                ));
            }
        }
    }
    if arms.is_empty() {
        return Err(format!("{ctx}: empty datatype match (named refusal)"));
    }
    // Ite chain from the last arm; a conditional last arm
    // (exhaustive constructors, no wildcard) still needs a
    // fallback value: reuse its body (unreachable when the
    // earlier testers are all false, by exhaustiveness).
    let mut iter = arms.into_iter().rev();
    let (_, mut acc) = iter.next().unwrap();
    for (cond, body) in iter {
        let cond = cond.unwrap_or(Expr::Bool(true));
        let resize = |a: Lowered, b: &Lowered| -> Lowered {
            if let (Expr::Bv(v, 64), Sort::Bv(w)) = (&a.expr, b.expr.sort()) {
                if w != 64 {
                    return Lowered {
                        expr: Expr::bv(*v, w),
                        signed: a.signed,
                    };
                }
            }
            a
        };
        let body = resize(body, &acc);
        let acc_r = resize(acc.clone(), &body);
        if body.expr.sort() != acc_r.expr.sort() {
            return Err(format!(
                "{ctx}: match arm sorts {:?} vs {:?} (named refusal)",
                body.expr.sort(),
                acc_r.expr.sort()
            ));
        }
        acc = Lowered {
            signed: body.signed || acc_r.signed,
            expr: Expr::ite(cond, body.expr, acc_r.expr),
        };
    }
    Ok(acc)
}

#[allow(clippy::too_many_arguments)]
fn lower_quantifier(
    kind: &str,
    c: &syn::ExprCall,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,
    env: &BTreeMap<String, Lowered>,
    state: &mut LowerState,
) -> Result<Lowered, String> {
    // Unbounded form: `forall(i, u32, pred)` /
    // `exists(i, u32, pred)` — a typed binder with no range.
    // Lowers to a real SMT quantifier (non-QF logic); the
    // bounded form below stays QF by unrolling.
    let unbounded: Option<(String, crate::spec::SpecParamTy, &syn::Expr)> = if c.args.len() == 3 {
        match (&c.args[0], &c.args[1]) {
            (syn::Expr::Path(v), syn::Expr::Path(t))
                if v.path.segments.len() == 1 && t.path.segments.len() == 1 =>
            {
                let ty_name = t.path.segments[0].ident.to_string();
                if matches!(
                    ty_name.as_str(),
                    "bool"
                        | "u8"
                        | "i8"
                        | "u16"
                        | "i16"
                        | "u32"
                        | "i32"
                        | "u64"
                        | "i64"
                        | "usize"
                        | "isize"
                        | "u128"
                        | "i128"
                ) || census.specs.datatype(&ty_name).is_some()
                {
                    let ty: syn::Type = syn::parse_str(&ty_name).map_err(|_| {
                        format!("{ctx}: {kind} binder type `{ty_name}` (named refusal)")
                    })?;
                    Some((
                        v.path.segments[0].ident.to_string(),
                        crate::spec::SpecParamTy::parse_with(&ty, ctx, &census.specs.datatypes)?,
                        &c.args[2],
                    ))
                } else {
                    None
                }
            }
            _ => None,
        }
    } else {
        None
    };
    if let Some((var, ty, pred)) = unbounded {
        let shadowed = env.contains_key(&var)
            || state.bound.contains(&var)
            || census.args.contains_key(&var)
            || Some(&var) == census.family_param.as_ref()
            || census.consts.contains_key(&var)
            || census.specs.get(&var).is_some()
            || matches!(
                var.as_str(),
                "self" | "ok" | "ret" | "result" | "old" | "post" | "forall" | "exists"
            );
        if shadowed {
            return Err(format!(
                "{ctx}: {kind} bound variable `{var}` shadows an existing binding (named refusal)"
            ));
        }
        let sort = ty.sort();
        let mut body_env = env.clone();
        body_env.insert(
            var.clone(),
            Lowered {
                expr: Expr::var(var.clone(), sort),
                signed: ty.signed(),
            },
        );
        let oblig_snapshot = state.obligations.len();
        collect_guards(pred, census, allow_ok, ctx, phase, &body_env, state);
        state.bound.push(var.clone());
        let out = lower_expr(pred, census, allow_ok, ctx, phase, &body_env, state);
        state.bound.pop();
        let out = out?;
        if out.expr.sort() != Sort::Bool {
            return Err(format!(
                "{ctx}: {kind} body must be bool, got {:?} (named refusal)",
                out.expr.sort()
            ));
        }
        // A division obligation mentioning the bound variable
        // cannot escape the binder scope.
        for o in &state.obligations[oblig_snapshot..] {
            let mut free = BTreeMap::new();
            o.free_vars(&mut free);
            if free.contains_key(&var) {
                return Err(format!(
                    "{ctx}: division obligation inside unbounded {kind} mentions bound variable `{var}` (guard the denominator inside the predicate; named refusal)"
                ));
            }
        }
        let binders = vec![(var, sort)];
        return Ok(Lowered {
            expr: if kind == "forall" {
                Expr::forall(binders, out.expr)
            } else {
                Expr::exists(binders, out.expr)
            },
            signed: false,
        });
    }
    if c.args.len() == 2 {
        return Err(format!(
            "{ctx}: {kind}(var, type, pred) unbounded form needs a typed binder (named refusal)"
        ));
    }
    if c.args.len() != 3 {
        return Err(format!(
            "{ctx}: {kind}(var, lo..hi, pred) takes 3 arguments, got {} (named refusal)",
            c.args.len()
        ));
    }
    let var = match &c.args[0] {
        syn::Expr::Path(p) if p.path.segments.len() == 1 => p.path.segments[0].ident.to_string(),
        _ => {
            return Err(format!(
                "{ctx}: {kind} bound variable must be an identifier (named refusal)"
            ))
        }
    };
    let shadowed = env.contains_key(&var)
        || state.bound.contains(&var)
        || census.args.contains_key(&var)
        || Some(&var) == census.family_param.as_ref()
        || census.consts.contains_key(&var)
        || census.specs.get(&var).is_some()
        || matches!(
            var.as_str(),
            "self" | "ok" | "ret" | "result" | "old" | "post" | "forall" | "exists"
        );
    if shadowed {
        return Err(format!(
            "{ctx}: {kind} bound variable `{var}` shadows an existing binding (named refusal)"
        ));
    }
    let (lo, hi) = match &c.args[1] {
        syn::Expr::Range(r) => {
            let lo = match &r.start {
                Some(e) => const_bound(e, census, ctx)?,
                None => 0,
            };
            let end = match &r.end {
                Some(e) => const_bound(e, census, ctx)?,
                None => {
                    return Err(format!(
                        "{ctx}: {kind} range needs a const end bound (named refusal)"
                    ))
                }
            };
            let hi = match r.limits {
                syn::RangeLimits::HalfOpen(_) => end,
                syn::RangeLimits::Closed(_) => end + 1,
            };
            (lo, hi)
        }
        _ => {
            return Err(format!(
                "{ctx}: {kind} range must be lo..hi or lo..=hi with const bounds (named refusal)"
            ))
        }
    };
    if hi - lo > MAX_QUANT_RANGE {
        return Err(format!(
            "{ctx}: {kind} range size {} exceeds the named cap {MAX_QUANT_RANGE} (named refusal)",
            hi - lo
        ));
    }
    let mut terms = Vec::new();
    for k in lo..hi {
        let mut body_env = env.clone();
        body_env.insert(var.clone(), lit_expr(k));
        collect_guards(&c.args[2], census, allow_ok, ctx, phase, &body_env, state);
        state.bound.push(var.clone());
        let out = lower_expr(&c.args[2], census, allow_ok, ctx, phase, &body_env, state);
        state.bound.pop();
        let out = out?;
        if out.expr.sort() != Sort::Bool {
            return Err(format!(
                "{ctx}: {kind} body must be bool, got {:?} (named refusal)",
                out.expr.sort()
            ));
        }
        terms.push(out.expr);
    }
    Ok(Lowered {
        expr: if kind == "forall" {
            Expr::and(terms)
        } else {
            Expr::or(terms)
        },
        signed: false,
    })
}

/// Expected body sort for a spec return type, given the
/// lowered body sort: a 64-bit integer return over an
/// Int-sorted body (batch-occupancy binding) is Int-sorted;
/// a literal body resizes to the return width.
fn spec_ret_sort(def_ret: SpecParamTy, body: &Expr) -> Option<Sort> {
    match def_ret {
        SpecParamTy::Bool => {
            if body.sort() == Sort::Bool {
                Some(Sort::Bool)
            } else {
                None
            }
        }
        SpecParamTy::Int { width, .. } => match body.sort() {
            Sort::Int if width == 64 => Some(Sort::Int),
            Sort::Bv(w) if w == width => Some(Sort::Bv(width)),
            Sort::Bv(64) if matches!(body, Expr::Bv(..)) => Some(Sort::Bv(width)),
            _ => None,
        },
        SpecParamTy::Data { sort, .. } => {
            if body.sort() == Sort::Data(sort) {
                Some(Sort::Data(sort))
            } else {
                None
            }
        }
    }
}

fn check_spec_body_sort(
    body_ctx: &str,
    def: &crate::spec::SpecDef,
    out: Lowered,
) -> Result<Lowered, String> {
    match spec_ret_sort(def.ret, &out.expr) {
        Some(sort) => {
            let expr = match (&out.expr, sort) {
                (Expr::Bv(v, _), Sort::Bv(w)) => Expr::bv(*v, w),
                _ => out.expr,
            };
            Ok(Lowered {
                expr,
                signed: def.ret.signed(),
            })
        }
        None => Err(format!(
            "{body_ctx}: spec body sort {:?} does not match declared return type {:?} (named refusal)",
            out.expr.sort(),
            def.ret
        )),
    }
}

/// Drop division obligations whose denominator is guarded
/// nonzero in the outer predicate. Obligation form is
/// `!(denom == 0)`; the INT_MIN/-1 form always stands.
fn retain_unguarded(obligations: Vec<Expr>, guards: &[Expr]) -> Vec<Expr> {
    obligations
        .into_iter()
        .filter(|o| match o {
            Expr::Not(inner) => match &**inner {
                Expr::Eq(denom, zero) if matches!(&**zero, Expr::Bv(0, _)) => {
                    !guards.contains(denom)
                }
                _ => true,
            },
            _ => true,
        })
        .collect()
}

/// Lower one `#[spec]` predicate/value call at a contract site.
///
/// Tier 2: a *closed* spec — body roots are only its
/// parameters, other specs, and const parameters — becomes a
/// named formal object: the body lowers once over parameter
/// variables, registers as a `FunDef` (emitted `define-fun`),
/// and the call site is an `Expr::App` over the argument
/// expressions. A spec whose body captures call-site leaves
/// (`self.`/`ok`/`ret`/`old(..)`/`post(..)`, or an enclosing
/// bound variable) keeps the Tier 1 expansion form:
/// arguments lower in the call-site census/phase/`ok`
/// permission and bind to parameters (sort-checked), free
/// leaves in the body bind at the call site. Recursion and
/// depth overflow refuse by name in both forms; a body
/// capturing a method argument by name refuses by name.
#[allow(clippy::too_many_arguments)]

/// Mutually recursive group containing `fname`: the SCC
/// (size > 1) of recursive specs reachable from it, in
/// canonical name order; empty when `fname` is not in a
/// mutual cycle (self-recursion / acyclic recursive calls
/// keep the define-fun-rec path).
fn mutual_group(census: &ContractCensus, fname: &str) -> Vec<String> {
    let edges = |name: &str| -> Vec<String> {
        let Some(def) = census.specs.get(name) else {
            return Vec::new();
        };
        let mut roots = Vec::new();
        expr_roots(&def.body, &mut roots);
        roots
            .into_iter()
            .filter(|r| {
                !def.params.iter().any(|(n, _)| n == r)
                    && census.specs.get(r).is_some_and(|d| d.recursive)
            })
            .collect()
    };
    let reach = |from: &str| -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        let mut stack = vec![from.to_string()];
        while let Some(u) = stack.pop() {
            if seen.contains(&u) {
                continue;
            }
            seen.push(u.clone());
            stack.extend(edges(&u));
        }
        seen
    };
    let forward = reach(fname);
    let mut group: Vec<String> = forward
        .into_iter()
        .filter(|n| n != fname && reach(n).iter().any(|m| m == fname))
        .collect();
    if group.is_empty() {
        return Vec::new();
    }
    group.push(fname.to_string());
    group.sort();
    group.dedup();
    group
}

/// Lower a mutually recursive spec group as one formal
/// object: every member body lowers over its parameter
/// variables with intra-group calls as placeholder
/// applications, group identity is one hash over all
/// placeholder-form bodies, placeholders rewrite to the
/// group-mangled names, and the query emits the group as
/// `define-funs-rec`. Closed recursive members only;
/// division obligations inside a group refuse by name
/// (their guard would need substitution through every
/// recursive unfold, not just the entry call).
#[allow(clippy::too_many_arguments)]
fn lower_mutual_group(
    fname: &str,
    group: &[String],
    arg_exprs: Vec<Expr>,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,
    state: &mut LowerState,
) -> Result<Lowered, String> {
    let def = census.specs.get(fname).expect("group member checked");
    if let Some(mangled) = state.rec_done.get(fname).cloned() {
        return Ok(Lowered {
            expr: Expr::App(mangled, arg_exprs, def.ret.sort()),
            signed: def.ret.signed(),
        });
    }
    if arg_exprs.iter().any(|a| a.sort() == Sort::Int) {
        return Err(format!(
            "{ctx}: mutually recursive spec `{fname}` bound to an Int-sorted leaf (group parameters keep declared sorts; named refusal)"
        ));
    }
    for member in group {
        let mdef = census.specs.get(member).expect("group member");
        let mut roots = Vec::new();
        expr_roots(&mdef.body, &mut roots);
        for root in &roots {
            let is_param = mdef.params.iter().any(|(n, _)| n == root);
            if !is_param && census.args.contains_key(root) {
                return Err(format!(
                    "{ctx}: spec `{member}` captures method argument `{root}` by name (pass it as a parameter; named refusal)"
                ));
            }
        }
        let closed = roots.iter().all(|root| {
            mdef.params.iter().any(|(n, _)| n == root)
                || census.specs.get(root).is_some()
                || census.specs.datatype(root).is_some()
                || root == "Box"
                || census.consts.contains_key(root)
        });
        if !closed {
            return Err(format!(
                "{ctx}: mutually recursive spec `{member}` captures call-site leaves (closed specs only; named refusal)"
            ));
        }
    }
    let outer_guards = state.guards.clone();
    let oblig_snapshot = state.obligations.len();
    let outer_group = std::mem::replace(&mut state.rec_group, group.to_vec());
    for member in group {
        let mdef = census.specs.get(member).expect("group member");
        state.rec_self.push((
            member.clone(),
            format!("spec__{member}__self"),
            mdef.ret.sort(),
        ));
    }
    let mut lowered: Vec<(String, Vec<(String, Sort)>, Expr)> = Vec::new();
    let mut result: Result<(), String> = Ok(());
    for member in group {
        let mdef = census.specs.get(member).expect("group member");
        let params: Vec<(String, Sort)> = mdef
            .params
            .iter()
            .map(|(n, ty)| (n.clone(), ty.sort()))
            .collect();
        let body_env: BTreeMap<String, Lowered> = mdef
            .params
            .iter()
            .map(|(pname, pty)| {
                (
                    pname.clone(),
                    Lowered {
                        expr: Expr::var(pname.clone(), pty.sort()),
                        signed: pty.signed(),
                    },
                )
            })
            .collect();
        let body_ctx = format!("{ctx} (in spec `{member}`)");
        collect_guards(
            &mdef.body, census, allow_ok, &body_ctx, phase, &body_env, state,
        );
        state.stack.push(member.clone());
        let out = lower_expr(
            &mdef.body, census, allow_ok, &body_ctx, phase, &body_env, state,
        );
        state.stack.pop();
        state.guards = outer_guards.clone();
        match out.and_then(|o| check_spec_body_sort(&body_ctx, mdef, o)) {
            Ok(out) => {
                let mut free = BTreeMap::new();
                out.expr.free_vars(&mut free);
                if let Some(name) = free.keys().find(|n| !params.iter().any(|(pn, _)| pn == *n)) {
                    result = Err(format!(
                        "{body_ctx}: closed spec body references free leaf `{name}` (named refusal)"
                    ));
                    break;
                }
                lowered.push((member.clone(), params, out.expr));
            }
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    for _ in group {
        state.rec_self.pop();
    }
    state.rec_group = outer_group;
    state.guards = outer_guards;
    result?;
    if state.obligations.len() > oblig_snapshot {
        state.obligations.truncate(oblig_snapshot);
        return Err(format!(
            "{ctx}: division obligation inside mutually recursive spec group {group:?} (named refusal; guard the denominator syntactically in every member body)"
        ));
    }
    let members: Vec<(&str, &[(String, Sort)], &Expr)> = lowered
        .iter()
        .map(|(name, params, body)| (name.as_str(), params.as_slice(), body))
        .collect();
    let hash = FunDef::group_hash(&members);
    for (name, params, body) in &lowered {
        let mut body = body.clone();
        for member in group {
            body = crate::spec::rewrite_app_name(
                &body,
                &format!("spec__{member}__self"),
                &format!("spec__{member}__{hash}"),
            );
        }
        state.register(FunDef {
            name: format!("spec__{name}__{hash}"),
            params: params.clone(),
            body,
            recursive: true,
            datatypes: census.specs.datatype_defs(),
        });
        state
            .rec_done
            .insert(name.clone(), format!("spec__{name}__{hash}"));
        state.note_used(name);
    }
    Ok(Lowered {
        expr: Expr::App(format!("spec__{fname}__{hash}"), arg_exprs, def.ret.sort()),
        signed: def.ret.signed(),
    })
}

/// Default value of a sort, for the ill-typed branch of a
/// refined-parameter spec body (`ite(invariant, body,
/// default)`): a value outside its dependent type has no
/// specified result, and the call-site obligation is what
/// forces the caller to prove it never happens.
fn default_expr(sort: Sort, census: &ContractCensus, depth: usize) -> Option<Expr> {
    match sort {
        Sort::Bool => Some(Expr::Bool(false)),
        Sort::Int => Some(Expr::int(0)),
        Sort::Bv(w) => Some(Expr::bv(0, w)),
        Sort::Data(name) => {
            if depth >= 8 {
                return None;
            }
            let dt = census
                .specs
                .datatypes
                .values()
                .find(|d| d.name == name)?;
            for (ctor, fields) in &dt.ctors {
                let mut args = Vec::new();
                let mut ok = true;
                for (_, fsort) in fields {
                    match default_expr(*fsort, census, depth + 1) {
                        Some(e) => args.push(e),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    if let Ok(e) = dt.construct(ctor, args) {
                        return Some(e);
                    }
                }
            }
            None
        }
    }
}

/// Lower a dependent-type invariant for `value` at the
/// index spelled in `refinement` (index expression lowered
/// in `index_env`, where the spec's parameters bind).
#[allow(clippy::too_many_arguments)]
fn lower_invariant(
    refinement: &RefinedUse,
    value: Lowered,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,
    index_env: &BTreeMap<String, Lowered>,
    state: &mut LowerState,
) -> Result<Expr, String> {
    let def = census
        .specs
        .refined_type(&refinement.type_name)
        .ok_or_else(|| {
            format!(
                "{ctx}: dependent type `{}` not in census (named refusal)",
                refinement.type_name
            )
        })?
        .clone();
    let mut env = index_env.clone();
    env.insert("self".to_string(), value);
    if let (Some(iname), Some(index)) = (&def.index_name, &refinement.index) {
        let lowered = lower_expr(index, census, allow_ok, ctx, phase, index_env, state)?;
        env.insert(iname.clone(), lowered);
    }
    let ictx = format!("{ctx} (dependent type `{}` invariant)", def.name);
    collect_guards(&def.invariant, census, allow_ok, &ictx, phase, &env, state);
    let out = lower_expr(&def.invariant, census, allow_ok, &ictx, phase, &env, state)?;
    if out.expr.sort() != Sort::Bool {
        return Err(format!(
            "{ictx}: invariant must be bool, got {:?} (named refusal)",
            out.expr.sort()
        ));
    }
    Ok(out.expr)
}

/// True when `arg` is a direct call to a spec returning
/// exactly the refined type (and index, after parameter
/// substitution) the parameter requires: the value enters
/// the type by construction, and the callee's return
/// obligation (generated at that call) is the check.
fn refined_by_construction(
    arg: &syn::Expr,
    refinement: &RefinedUse,
    param_subst: &BTreeMap<String, syn::Expr>,
    census: &ContractCensus,
) -> bool {
    let syn::Expr::Call(call) = arg else {
        return false;
    };
    let syn::Expr::Path(p) = &*call.func else {
        return false;
    };
    if p.path.segments.len() != 1 {
        return false;
    }
    let fname = p.path.segments[0].ident.to_string();
    let Some(callee) = census.specs.get(&fname) else {
        return false;
    };
    let Some(ret) = &callee.ret_refinement else {
        return false;
    };
    if ret.type_name != refinement.type_name {
        return false;
    }
    let callee_subst: BTreeMap<String, syn::Expr> = callee
        .params
        .iter()
        .map(|(n, _)| n.clone())
        .zip(call.args.iter().cloned())
        .collect();
    fn const_eval(e: &syn::Expr) -> Option<i128> {
        match e {
            syn::Expr::Lit(l) => match &l.lit {
                syn::Lit::Int(i) => i.base10_parse::<i128>().ok(),
                _ => None,
            },
            syn::Expr::Paren(p) => const_eval(&p.expr),
            syn::Expr::Group(g) => const_eval(&g.expr),
            syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => {
                const_eval(&u.expr).map(|v| -v)
            }
            syn::Expr::Binary(b) => {
                let l = const_eval(&b.left)?;
                let r = const_eval(&b.right)?;
                match b.op {
                    syn::BinOp::Add(_) => l.checked_add(r),
                    syn::BinOp::Sub(_) => l.checked_sub(r),
                    syn::BinOp::Mul(_) => l.checked_mul(r),
                    _ => None,
                }
            }
            _ => None,
        }
    }
    let norm = |index: &Option<syn::Expr>, subst: &BTreeMap<String, syn::Expr>| {
        index.as_ref().map(|e| {
            let e = crate::spec::substitute_params(e, subst);
            match const_eval(&e) {
                Some(v) => format!("const:{v}"),
                None => quote::ToTokens::to_token_stream(&e).to_string(),
            }
        })
    };
    norm(&ret.index, &callee_subst) == norm(&refinement.index, param_subst)
}

fn lower_spec_call(
    fname: &str,
    c: &syn::ExprCall,
    census: &ContractCensus,
    allow_ok: bool,
    ctx: &str,
    phase: Option<&str>,
    env: &BTreeMap<String, Lowered>,
    state: &mut LowerState,
) -> Result<Lowered, String> {
    let def = census.specs.get(fname).expect("spec checked by caller");
    // Self-call inside a #[spec(recursive)] body, or a call
    // to any member of the mutually recursive group
    // currently lowering: a named application of the
    // definition being lowered (placeholder rewritten to
    // the mangled / group-mangled name at registration).
    if def.recursive
        && (state.stack.last().is_some_and(|n| n == fname)
            || state.rec_group.iter().any(|n| n == fname))
    {
        if let Some((_, placeholder, ret_sort)) = state
            .rec_self
            .iter()
            .rev()
            .find(|(n, _, _)| n == fname)
            .cloned()
        {
            if c.args.len() != def.params.len() {
                return Err(format!(
                    "{ctx}: spec `{fname}` takes {} argument(s), got {} (named refusal)",
                    def.params.len(),
                    c.args.len()
                ));
            }
            let mut arg_exprs = Vec::new();
            for ((pname, pty), arg) in def.params.iter().zip(c.args.iter()) {
                let lowered = lower_expr(arg, census, allow_ok, ctx, phase, env, state)?;
                arg_exprs.push(check_spec_arg(fname, pname, *pty, lowered, ctx)?.expr);
            }
            return Ok(Lowered {
                expr: Expr::App(placeholder, arg_exprs, ret_sort),
                signed: def.ret.signed(),
            });
        }
    }
    if state.stack.iter().any(|n| n == fname) {
        return Err(format!(
            "{ctx}: recursive spec `{fname}` (expansion cycle {} -> {fname}; recursion needs #[spec(recursive)] on every cycle member, closed specs only; named refusal)",
            state.stack.join(" -> ")
        ));
    }
    if state.stack.len() >= MAX_SPEC_DEPTH {
        return Err(format!(
            "{ctx}: spec expansion depth cap {MAX_SPEC_DEPTH} exceeded at `{fname}` (named refusal)"
        ));
    }
    if c.args.len() != def.params.len() {
        return Err(format!(
            "{ctx}: spec `{fname}` takes {} argument(s), got {} (named refusal)",
            def.params.len(),
            c.args.len()
        ));
    }
    // Capture check: a method-argument root in the body that
    // is not a parameter is capture and refuses; contract
    // leaves (self/ok/ret/result/old/post), const parameters,
    // and other spec names bind at the call site.
    let mut roots = Vec::new();
    expr_roots(&def.body, &mut roots);
    for root in &roots {
        let is_param = def.params.iter().any(|(n, _)| n == root);
        if !is_param && census.args.contains_key(root) {
            return Err(format!(
                "{ctx}: spec `{fname}` captures method argument `{root}` by name (pass it as a parameter; named refusal)"
            ));
        }
    }
    // Arguments lower in the call-site context either way.
    let mut arg_exprs: Vec<Expr> = Vec::new();
    let mut checked_args: Vec<Lowered> = Vec::new();
    for ((pname, pty), arg) in def.params.iter().zip(c.args.iter()) {
        let lowered = lower_expr(arg, census, allow_ok, ctx, phase, env, state)?;
        let checked = check_spec_arg(fname, pname, *pty, lowered, ctx)?;
        arg_exprs.push(checked.expr.clone());
        checked_args.push(checked);
    }
    state.note_used(fname);
    // Dependent-type parameter obligations: a base value
    // entering a refined parameter must prove the type
    // invariant at the spelled index, unless it was
    // produced by a spec returning exactly that type/index
    // (checked by that spec's return obligation) or the
    // invariant is already assumed (enclosing refined
    // parameter). Obligations ride the guard-obligation
    // channel: discharged, never assumed, in ensures;
    // caller obligations from requires.
    let param_subst: BTreeMap<String, syn::Expr> = def
        .params
        .iter()
        .map(|(n, _)| n.clone())
        .zip(c.args.iter().cloned())
        .collect();
    let mut call_env = env.clone();
    for ((pname, _), arg) in def.params.iter().zip(checked_args.iter()) {
        call_env.insert(pname.clone(), arg.clone());
    }
    for (i, refinement) in def.param_refinements.iter().enumerate() {
        if let Some(refinement) = refinement {
            if !refined_by_construction(&c.args[i], refinement, &param_subst, census) {
                let inv = lower_invariant(
                    refinement,
                    checked_args[i].clone(),
                    census,
                    allow_ok,
                    ctx,
                    phase,
                    &call_env,
                    state,
                )?;
                state.obligate(inv);
            }
        }
    }
    let closed = roots.iter().all(|root| {
        def.params.iter().any(|(n, _)| n == root)
            || census.specs.get(root).is_some()
            || census.specs.datatype(root).is_some()
            || root == "Box"
            || census.consts.contains_key(root)
    });
    if def.recursive && !closed {
        return Err(format!(
            "{ctx}: recursive spec `{fname}` captures call-site leaves (closed specs only; named refusal)"
        ));
    }
    if def.recursive {
        let group = mutual_group(census, fname);
        if group.len() > 1 {
            return lower_mutual_group(
                fname, &group, arg_exprs, census, allow_ok, ctx, phase, state,
            );
        }
    }
    let body_ctx = format!("{ctx} (in spec `{fname}`)");
    if closed {
        // Parameter sorts for the definition: the declared
        // sort, except an Int-sorted argument (batch
        // occupancy) binds a 64-bit integer parameter as Int,
        // matching the expansion form. Different bindings are
        // different definitions (body hash in the name).
        let params: Vec<(String, Sort)> = def
            .params
            .iter()
            .zip(checked_args.iter())
            .map(|((pname, pty), arg)| {
                let sort = match (pty, arg.expr.sort()) {
                    (SpecParamTy::Int { width: 64, .. }, Sort::Int) => Sort::Int,
                    _ => pty.sort(),
                };
                (pname.clone(), sort)
            })
            .collect();
        let body_env: BTreeMap<String, Lowered> = def
            .params
            .iter()
            .zip(params.iter())
            .map(|((pname, pty), (_, sort))| {
                (
                    pname.clone(),
                    Lowered {
                        expr: Expr::var(pname.clone(), *sort),
                        signed: pty.signed(),
                    },
                )
            })
            .collect();
        let outer_guards = state.guards.clone();
        let oblig_snapshot = state.obligations.len();
        // Dependent-type parameter invariants over the
        // parameter variables: assumed inside the body and
        // encoded in the definition as
        // `ite(invariants, body, default)`, so a caller that
        // has not discharged the call-site obligation gets
        // no specified result.
        state.stack.push(fname.to_string());
        let mut param_invariants: Vec<Expr> = Vec::new();
        let mut invariant_result: Result<(), String> = Ok(());
        for (i, refinement) in def.param_refinements.iter().enumerate() {
            if let Some(refinement) = refinement {
                let value = body_env[&def.params[i].0].clone();
                match lower_invariant(
                    refinement,
                    value,
                    census,
                    allow_ok,
                    &body_ctx,
                    phase,
                    &body_env,
                    state,
                ) {
                    Ok(inv) => param_invariants.push(inv),
                    Err(e) => {
                        invariant_result = Err(e);
                        break;
                    }
                }
            }
        }
        state.stack.pop();
        invariant_result?;
        let assumed_snapshot = state.assumed_invariants.len();
        state
            .assumed_invariants
            .extend(param_invariants.iter().cloned());
        collect_guards(
            &def.body, census, allow_ok, &body_ctx, phase, &body_env, state,
        );
        state.stack.push(fname.to_string());
        if def.recursive {
            let ret_sort = def.ret.sort();
            state
                .rec_self
                .push((fname.to_string(), format!("spec__{fname}__self"), ret_sort));
        }
        let out = lower_expr(
            &def.body, census, allow_ok, &body_ctx, phase, &body_env, state,
        );
        if def.recursive {
            state.rec_self.pop();
        }
        state.stack.pop();
        state.assumed_invariants.truncate(assumed_snapshot);
        state.guards = outer_guards.clone();
        let out = check_spec_body_sort(&body_ctx, def, out?)?;
        let out = if param_invariants.is_empty() {
            out
        } else {
            let default = default_expr(out.expr.sort(), census, 0).ok_or_else(|| {
                format!(
                    "{body_ctx}: no default value of sort {:?} for the ill-typed branch of a dependent-type parameter (named refusal)",
                    out.expr.sort()
                )
            })?;
            Lowered {
                expr: Expr::ite(Expr::and(param_invariants.clone()), out.expr, default),
                signed: out.signed,
            }
        };
        // Division obligations raised in the body are over
        // parameter variables; substitute the call arguments
        // and drop any the call-site predicate guards.
        let body_obligations: Vec<Expr> = state.obligations.drain(oblig_snapshot..).collect();
        let subst: BTreeMap<String, Expr> = def
            .params
            .iter()
            .map(|(pname, _)| pname.clone())
            .zip(arg_exprs.iter().cloned())
            .collect();
        let mangled_early = FunDef::mangled_name(fname, &params, &out.expr);
        for o in retain_unguarded(
            body_obligations.iter().map(|o| o.subst(&subst)).collect(),
            &outer_guards,
        ) {
            let o = if def.recursive {
                crate::spec::rewrite_app_name(&o, &format!("spec__{fname}__self"), &mangled_early)
            } else {
                o
            };
            state.obligate(o);
        }
        // Closedness audit: body free variables are exactly
        // the parameters (nested spec applications carry
        // theirs as arguments). Anything else is a lowering
        // bug, named rather than silently captured.
        let mut free = BTreeMap::new();
        out.expr.free_vars(&mut free);
        for name in free.keys() {
            if !params.iter().any(|(p, _)| p == name) {
                return Err(format!(
                    "{body_ctx}: closed spec body references free leaf `{name}` (named refusal)"
                ));
            }
        }
        // Recursive identity: hash the placeholder body,
        // then rewrite self-applications to the mangled name.
        let mangled = FunDef::mangled_name(fname, &params, &out.expr);
        let ret_sort = out.expr.sort();
        let body = if def.recursive {
            crate::spec::rewrite_app_name(&out.expr, &format!("spec__{fname}__self"), &mangled)
        } else {
            out.expr
        };
        state.register(FunDef {
            name: mangled.clone(),
            params: params.clone(),
            body,
            recursive: def.recursive,
            datatypes: census.specs.datatype_defs(),
        });
        // Dependent-type return obligation: for all
        // parameters satisfying their invariants, the result
        // satisfies the return invariant at the spelled
        // index. Generated once per call-site lowering
        // (deduplicated as an obligation); this is the
        // well-typedness check of the spec definition, and
        // what `refined_by_construction` relies on.
        if let Some(refinement) = &def.ret_refinement {
            let result = Lowered {
                expr: Expr::App(
                    mangled.clone(),
                    params
                        .iter()
                        .map(|(n, sort)| Expr::var(n.clone(), *sort))
                        .collect(),
                    ret_sort,
                ),
                signed: def.ret.signed(),
            };
            let snap = state.obligations.len();
            state.stack.push(fname.to_string());
            let inv = lower_invariant(
                refinement,
                result,
                census,
                allow_ok,
                &body_ctx,
                phase,
                &body_env,
                state,
            );
            state.stack.pop();
            let inv = inv?;
            let antecedent = Expr::and(param_invariants.clone());
            let mut extra: Vec<Expr> = state.obligations.drain(snap..).collect();
            extra.push(inv);
            for o in extra {
                let obligation = Expr::implies(antecedent.clone(), o);
                state.obligate(if params.is_empty() {
                    obligation
                } else {
                    Expr::forall(params.clone(), obligation)
                });
            }
        }
        return Ok(Lowered {
            expr: Expr::App(mangled, arg_exprs, ret_sort),
            signed: def.ret.signed(),
        });
    }
    // Tier 1 expansion form for captured-leaf specs.
    if def.ret_refinement.is_some() {
        return Err(format!(
            "{ctx}: spec `{fname}` returns a dependent type but captures call-site leaves (closed specs only; named refusal)"
        ));
    }
    let body_env: BTreeMap<String, Lowered> = def
        .params
        .iter()
        .map(|(pname, _)| pname.clone())
        .zip(checked_args.iter().cloned())
        .collect();
    let outer_guards = state.guards.clone();
    let oblig_snapshot = state.obligations.len();
    let mut param_invariants: Vec<Expr> = Vec::new();
    for (i, refinement) in def.param_refinements.iter().enumerate() {
        if let Some(refinement) = refinement {
            param_invariants.push(lower_invariant(
                refinement,
                checked_args[i].clone(),
                census,
                allow_ok,
                &body_ctx,
                phase,
                &call_env,
                state,
            )?);
        }
    }
    let assumed_snapshot = state.assumed_invariants.len();
    state
        .assumed_invariants
        .extend(param_invariants.iter().cloned());
    collect_guards(
        &def.body, census, allow_ok, &body_ctx, phase, &body_env, state,
    );
    state.stack.push(fname.to_string());
    let out = lower_expr(
        &def.body, census, allow_ok, &body_ctx, phase, &body_env, state,
    );
    state.stack.pop();
    state.assumed_invariants.truncate(assumed_snapshot);
    state.guards = outer_guards.clone();
    let out = check_spec_body_sort(&body_ctx, def, out?)?;
    let out = if param_invariants.is_empty() {
        out
    } else {
        let default = default_expr(out.expr.sort(), census, 0).ok_or_else(|| {
            format!(
                "{body_ctx}: no default value of sort {:?} for the ill-typed branch of a dependent-type parameter (named refusal)",
                out.expr.sort()
            )
        })?;
        Lowered {
            expr: Expr::ite(Expr::and(param_invariants), out.expr, default),
            signed: out.signed,
        }
    };
    let body_obligations: Vec<Expr> = state.obligations.drain(oblig_snapshot..).collect();
    for o in retain_unguarded(body_obligations, &outer_guards) {
        state.obligate(o);
    }
    Ok(out)
}

fn check_spec_arg(
    fname: &str,
    pname: &str,
    pty: SpecParamTy,
    arg: Lowered,
    ctx: &str,
) -> Result<Lowered, String> {
    let ok = match (pty, arg.expr.sort()) {
        (SpecParamTy::Bool, Sort::Bool) => true,
        (SpecParamTy::Int { width, .. }, Sort::Bv(w)) => {
            w == width || matches!(arg.expr, Expr::Bv(_, 64))
        }
        // Int-sorted leaves (batch occupancy) bind to 64-bit
        // integer parameters.
        (SpecParamTy::Int { width: 64, .. }, Sort::Int) => true,
        (SpecParamTy::Data { sort, .. }, Sort::Data(s)) => sort == s,
        _ => false,
    };
    if !ok {
        return Err(format!(
            "{ctx}: spec `{fname}` parameter `{pname}`: argument sort {:?} does not match parameter type {pty:?} (named refusal)",
            arg.expr.sort()
        ));
    }
    // Literal arguments resize to the parameter width, as
    // they would against a leaf of that width inline. A
    // non-literal 64-bit argument to a narrower parameter
    // was accepted above only when literal; guard here.
    let expr = match (pty, &arg.expr) {
        (SpecParamTy::Int { width, .. }, Expr::Bv(v, 64)) if width != 64 => Expr::bv(*v, width),
        (SpecParamTy::Int { width, .. }, e) if width != 64 && e.sort() == Sort::Bv(64) => {
            return Err(format!(
                "{ctx}: spec `{fname}` parameter `{pname}`: 64-bit argument does not match parameter width {width} (named refusal)"
            ));
        }
        _ => arg.expr,
    };
    Ok(Lowered {
        expr,
        signed: pty.signed(),
    })
}
