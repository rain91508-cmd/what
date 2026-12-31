//! Structural induction over spec inductive datatypes,
//! discharged by SMT.
//!
//! Plain SMT discharge does not do induction: a quantified
//! recursive equation unfolds one step, so a theorem like
//! the append/length homomorphism
//! `len(append(xs, ys)) == len(xs) + len(ys)` for all `xs`
//! is `Unknown` as a single query (the Lean route states
//! and proves it with a proof term). This module is the
//! SMT route: the caller supplies a *motive* -- a Bool
//! expression over an induction variable of datatype sort,
//! possibly with other free parameters -- and the module
//! generates the structural-induction obligations, one per
//! constructor:
//!
//! ```text
//! for each constructor C(f0, ..., fn) of the datatype:
//!     (induction hypotheses for every field whose sort
//!      carries a motive)  =>  motive[C(fields) / var]
//! ```
//!
//! Each obligation is discharged pair-required (negation
//! UNSAT on any two independent engines) with the spec
//! definitions (`define-fun-rec` recursive specs over the
//! datatype) on the query, so the recursive definitions
//! unfold exactly one constructor step -- which is all a
//! structural step needs. All obligations discharged is a
//! proof of `forall var, motive` (parameters universally
//! quantified): the induction principle itself is the
//! meta-theorem, the solver only checks the cases.
//!
//! Mutual datatypes take one motive per sort
//! ([`prove_by_mutual_induction`]); a field whose sort
//! carries a motive contributes that motive at the field
//! as its induction hypothesis.
//!
//! Nested recursion through another datatype
//! (`Rose = Node(List<Rose>)`, here the monomorphic
//! `ListRose = Nil | Cons(Rose, ListRose)`) is handled by
//! synthesizing a lifted motive for every container sort
//! that is reachable from a motive sort and can reach one
//! back through constructor fields. The lifted motive
//! `Q_D(x)` for a container sort `D` is a recursive
//! definition: in each constructor case it conjoins the
//! motive (or lifted motive) of every field, and, for
//! every embedding context that places `x` inside a
//! motive-sort value (a simple path of constructor fields
//! from `D` up to a motive sort, other fields universally
//! quantified), the motive at that embedded value. For
//! `ListRose` that is `Q(Nil) = P(Node(Nil))` and
//! `Q(Cons(r, xs)) = P(r) /\ Q(xs) /\ P(Node(Cons(r, xs)))`:
//! every element satisfies `P`, and so does the rose
//! built from the whole list. The synthesized motives
//! join the mutual induction, so the `Node` case assumes
//! `Q(xs)` and the `Cons` case proves `Q(Cons(r, xs))`
//! from `P(r)` and `Q(xs)` -- each obligation still
//! unfolds definitions one constructor step. The report
//! names the synthesized sorts (`nested`); the recursive
//! definitions ride on the discharge query and are also
//! available from [`nested_induction_definitions`] for
//! callers discharging [`induction_obligations`]
//! themselves. A container sort with a user motive uses
//! that motive instead (supply one when the lifted form
//! is not the summary the step needs); an uninhabited
//! container sort, a motive-parameter sort conflict, and
//! an embedding-context explosion refuse by name.
//!
//! Parameters other than the induction variable are fixed
//! across the step (the hypothesis is the motive at the
//! recursive field with the same parameters). When the
//! step needs the hypothesis at different parameter
//! values, generalize: put the parameter quantifier inside
//! the motive (`forall(ys, List, P(xs, ys))`), so the
//! hypothesis is the generalized statement.
//!
//! Named assumptions may be supplied; they must not
//! mention an induction variable, they are named in the
//! report, and a satisfiability leg runs first so
//! contradictory assumptions report
//! [`InductionVerdict::VacuousAssumptions`], never a
//! vacuous proof. A SAT obligation leg is a genuine
//! refutation of that case (constructor fields range over
//! all values of their sorts), reported
//! [`InductionVerdict::NotProven`] with the leg named;
//! scalar model assignments ride along when the solver
//! returns them (datatype-valued assignments have no
//! portable model spelling). Measured boundary: cvc5 is
//! incomplete on SAT recursive-datatype queries (returns
//! Unknown where z3 refutes), and bitwuzla has no
//! datatype theory, so a false case commonly reports
//! Unknown naming the case with a SAT leg present --
//! never Proven. Proof (UNSAT) legs discharge on both
//! engines.

use crate::smt::{DataTypeDef, Expr, FunDef, Query, SolverResult, Sort};
use crate::solver::SolverConfig;
use std::collections::BTreeMap;

/// One induction motive: `motive` is a Bool expression
/// whose free variable `var` has sort `Data(datatype)`.
/// Other free variables are parameters, fixed across the
/// step and universally quantified in the theorem.
#[derive(Clone, Debug)]
pub struct InductionMotive {
    pub var: String,
    pub datatype: &'static str,
    pub motive: Expr,
}

impl InductionMotive {
    pub fn new(var: impl Into<String>, datatype: &'static str, motive: Expr) -> InductionMotive {
        InductionMotive {
            var: var.into(),
            datatype,
            motive,
        }
    }
}

/// One generated structural-induction obligation: prove
/// `goal` assuming `hypotheses` (the induction hypotheses
/// for recursive fields; empty for a base constructor).
/// Field variables are fresh (`__ind_<ctor>_<i>`), free in
/// both, and universally quantified by the discharge.
#[derive(Clone, Debug)]
pub struct InductionObligation {
    /// `<datatype>.<ctor>` (the case name).
    pub name: String,
    pub datatype: &'static str,
    pub ctor: String,
    /// (field variable, sort) in constructor order.
    pub fields: Vec<(String, Sort)>,
    pub hypotheses: Vec<Expr>,
    pub goal: Expr,
}

/// Per-obligation discharge record.
#[derive(Clone, Debug)]
pub struct InductionLeg {
    pub name: String,
    /// `Proven` / `Refuted` / `Unknown` for this case.
    pub status: &'static str,
    pub legs: Vec<SolverResult>,
    /// Scalar model assignments on a refuted leg.
    pub model: BTreeMap<String, u128>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InductionVerdict {
    /// Every case discharged pair-required: the motive
    /// holds for every value of the datatype (modulo the
    /// named assumptions).
    Proven,
    /// A case obligation is false (pair-required SAT on
    /// its negation); the leg is named.
    NotProven(String),
    /// No pair-required definite verdict on some leg.
    Unknown(String),
    /// The named assumptions are unsatisfiable
    /// (pair-required): no vacuous proof is reported.
    VacuousAssumptions,
}

#[derive(Clone, Debug)]
pub struct InductionReport {
    pub verdict: InductionVerdict,
    pub legs: Vec<InductionLeg>,
    /// Named assumptions the proof is modulo.
    pub assumptions: Vec<String>,
    /// Container datatype sorts whose lifted motive was
    /// synthesized for nested recursion (empty when every
    /// recursive field already carried a user motive).
    pub nested: Vec<&'static str>,
    pub solver: String,
}

impl InductionReport {
    pub fn proven(&self) -> bool {
        self.verdict == InductionVerdict::Proven
    }
    pub fn summary(&self) -> String {
        let legs = self
            .legs
            .iter()
            .map(|l| format!("{}:{}", l.name, l.status))
            .collect::<Vec<_>>()
            .join(", ");
        let nested = if self.nested.is_empty() {
            String::new()
        } else {
            format!(" nested-lifted [{}]", self.nested.join(", "))
        };
        format!(
            "datatype induction {:?} [{}] modulo assumptions [{}]{} ({})",
            self.verdict,
            legs,
            self.assumptions.join("; "),
            nested,
            self.solver
        )
    }
}

/// Inhabited datatype sorts (least fixed point): a datatype
/// with no base constructor (`Loop(Loop)`) has no values to
/// induct over.
fn inhabited_sorts(datatypes: &[DataTypeDef]) -> Vec<&'static str> {
    let mut inhabited: Vec<&'static str> = Vec::new();
    loop {
        let mut grew = false;
        for dt in datatypes {
            if inhabited.contains(&dt.name) {
                continue;
            }
            let ok = dt.ctors.iter().any(|(_, fields)| {
                fields.iter().all(|(_, s)| match s {
                    Sort::Data(f) => inhabited.contains(f),
                    _ => true,
                })
            });
            if ok {
                inhabited.push(dt.name);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    inhabited
}

fn validate(
    datatypes: &[DataTypeDef],
    motives: &[InductionMotive],
    assumptions: &[(String, Expr)],
) -> Result<(), String> {
    if datatypes.is_empty() {
        return Err("datatype induction: no datatype definitions (named refusal)".into());
    }
    if motives.is_empty() {
        return Err("datatype induction: no motive (named refusal)".into());
    }
    let mut names: Vec<&str> = Vec::new();
    for dt in datatypes {
        if names.contains(&dt.name) {
            return Err(format!(
                "datatype induction: duplicate datatype definition `{}` (named refusal)",
                dt.name
            ));
        }
        names.push(dt.name);
        // Every field datatype must be in the group, so the
        // declare-datatypes emission is closed.
        for (ctor, fields) in &dt.ctors {
            for (sel, sort) in fields {
                if let Sort::Data(f) = sort {
                    if !datatypes.iter().any(|d| d.name == *f) {
                        return Err(format!(
                            "datatype induction: field `{sel}` of `{ctor}` has datatype sort `{f}` with no definition in the group (named refusal)"
                        ));
                    }
                }
            }
        }
    }
    let inhabited = inhabited_sorts(datatypes);
    let mut motive_sorts: Vec<&str> = Vec::new();
    for m in motives {
        let dt = datatypes
            .iter()
            .find(|d| d.name == m.datatype)
            .ok_or_else(|| {
                format!(
                    "datatype induction: motive datatype `{}` has no definition in the group (named refusal)",
                    m.datatype
                )
            })?;
        if motive_sorts.contains(&m.datatype) {
            return Err(format!(
                "datatype induction: two motives for datatype `{}` (named refusal; conjoin them into one motive)",
                m.datatype
            ));
        }
        motive_sorts.push(m.datatype);
        if !inhabited.contains(&dt.name) {
            return Err(format!(
                "datatype induction: datatype `{}` has no base constructor (uninhabited; named refusal)",
                dt.name
            ));
        }
        if m.var.is_empty() {
            return Err("datatype induction: empty induction variable name (named refusal)".into());
        }
        if m.motive.sort() != Sort::Bool {
            return Err(format!(
                "datatype induction: motive over `{}` is {:?}-sorted, not Bool (named refusal)",
                m.var,
                m.motive.sort()
            ));
        }
        let mut free = BTreeMap::new();
        m.motive.free_vars(&mut free);
        match free.get(&m.var) {
            None => {
                return Err(format!(
                    "datatype induction: motive does not mention induction variable `{}` (named refusal)",
                    m.var
                ))
            }
            Some(s) if *s != dt.sort() => {
                return Err(format!(
                    "datatype induction: induction variable `{}` has sort {s:?} in the motive, datatype `{}` is {:?} (named refusal)",
                    m.var,
                    dt.name,
                    dt.sort()
                ))
            }
            _ => {}
        }
    }
    for (name, a) in assumptions {
        if name.is_empty() {
            return Err("datatype induction: unnamed assumption (named refusal)".into());
        }
        if a.sort() != Sort::Bool {
            return Err(format!(
                "datatype induction: assumption `{name}` is {:?}-sorted, not Bool (named refusal)",
                a.sort()
            ));
        }
        let mut free = BTreeMap::new();
        a.free_vars(&mut free);
        for m in motives {
            if free.contains_key(&m.var) {
                return Err(format!(
                    "datatype induction: assumption `{name}` mentions induction variable `{}` (named refusal; assumptions are parameter facts, fixed across the step)",
                    m.var
                ));
            }
        }
    }
    Ok(())
}

/// One embedding-context step: constructor `ctor` of sort
/// `dt` has the current sort at field `field`.
#[derive(Clone)]
struct ContextStep {
    dt: &'static str,
    ctor: String,
    field: usize,
}

/// The full induction plan: user motives plus synthesized
/// lifted motives for nested container sorts, and the
/// recursive definitions those lifted motives apply.
struct InductionPlan {
    motives: Vec<InductionMotive>,
    defs: Vec<FunDef>,
    nested: Vec<&'static str>,
    /// Motive parameters riding on every lifted definition
    /// (before the container value parameter).
    parameters: Vec<(String, Sort)>,
    info: Vec<NestedInfo>,
}

/// Per-container-sort synthesis record, for discharge:
/// the lifted definition's constructor branches (goal
/// unfolding) and embedding contexts (context lemmas).
struct NestedInfo {
    def_name: String,
    /// Definition parameters: motive parameters, then the
    /// container value.
    params: Vec<(String, Sort)>,
    /// (constructor, branch body over `params`).
    branches: Vec<(String, Expr)>,
    contexts: Vec<Vec<ContextStep>>,
}

/// Embedding contexts for a nested container sort: every
/// simple path of constructor fields from `start` up to a
/// motive sort (intermediate sorts are nested containers).
/// Each path, read in order, embeds a `start` value into a
/// motive-sort value; the other fields of each constructor
/// on the path become universally quantified in the lifted
/// motive. Capped: a context explosion refuses by name
/// rather than silently dropping the nested hypotheses.
fn embedding_contexts(
    datatypes: &[DataTypeDef],
    motive_sorts: &[&'static str],
    nested: &[&'static str],
    start: &'static str,
) -> Result<Vec<Vec<ContextStep>>, String> {
    const CAP: usize = 64;
    fn dfs(
        datatypes: &[DataTypeDef],
        motive_sorts: &[&'static str],
        nested: &[&'static str],
        cur: &'static str,
        visited: &mut Vec<&'static str>,
        path: &mut Vec<ContextStep>,
        out: &mut Vec<Vec<ContextStep>>,
    ) -> Result<(), String> {
        for dt in datatypes {
            for (ctor, fields) in &dt.ctors {
                for (i, (_, sort)) in fields.iter().enumerate() {
                    if *sort != Sort::Data(cur) {
                        continue;
                    }
                    path.push(ContextStep {
                        dt: dt.name,
                        ctor: ctor.clone(),
                        field: i,
                    });
                    if motive_sorts.contains(&dt.name) {
                        out.push(
                            path.iter()
                                .map(|st| ContextStep {
                                    dt: st.dt,
                                    ctor: st.ctor.clone(),
                                    field: st.field,
                                })
                                .collect(),
                        );
                        if out.len() > CAP {
                            return Err(format!(
                                "datatype induction: nested container sort has more than {CAP} embedding contexts into motive sorts (named refusal; supply a motive for the container sort instead)"
                            ));
                        }
                    } else if nested.contains(&dt.name) && !visited.contains(&dt.name) {
                        visited.push(dt.name);
                        dfs(datatypes, motive_sorts, nested, dt.name, visited, path, out)?;
                        visited.pop();
                    }
                    path.pop();
                }
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    let mut visited = vec![start];
    let mut path = Vec::new();
    dfs(
        datatypes,
        motive_sorts,
        nested,
        start,
        &mut visited,
        &mut path,
        &mut out,
    )?;
    Ok(out)
}

/// Build the induction plan, synthesizing lifted motives
/// for nested container sorts: datatype sorts without a
/// user motive that are reachable from a motive sort
/// through constructor fields and can reach a motive sort
/// back (they contain motive-sort elements, as `ListRose`
/// contains `Rose`). An uninhabited container sort is
/// skipped (its constructor cases are vacuous; it
/// contributes no hypothesis, as before nested synthesis).
fn induction_plan(
    datatypes: &[DataTypeDef],
    motives: &[InductionMotive],
    assumptions: &[(String, Expr)],
) -> Result<InductionPlan, String> {
    validate(datatypes, motives, assumptions)?;
    let motive_sorts: Vec<&'static str> = motives.iter().map(|m| m.datatype).collect();
    // Sorts reachable from a motive sort through fields
    // (subterm sorts), and sorts that can reach a motive
    // sort through fields (they contain motive elements).
    let mut reachable: Vec<&'static str> = motive_sorts.clone();
    loop {
        let mut grew = false;
        for dt in datatypes {
            if !reachable.contains(&dt.name) {
                continue;
            }
            for (_, fields) in &dt.ctors {
                for (_, sort) in fields {
                    if let Sort::Data(f) = sort {
                        if !reachable.contains(f) {
                            reachable.push(f);
                            grew = true;
                        }
                    }
                }
            }
        }
        if !grew {
            break;
        }
    }
    let mut can_reach: Vec<&'static str> = motive_sorts.clone();
    loop {
        let mut grew = false;
        for dt in datatypes {
            if can_reach.contains(&dt.name) {
                continue;
            }
            let ok = dt.ctors.iter().any(|(_, fields)| {
                fields.iter().any(|(_, s)| match s {
                    Sort::Data(f) => can_reach.contains(f),
                    _ => false,
                })
            });
            if ok {
                can_reach.push(dt.name);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    let inhabited = inhabited_sorts(datatypes);
    let nested: Vec<&'static str> = datatypes
        .iter()
        .map(|d| d.name)
        .filter(|name| {
            !motive_sorts.contains(name)
                && reachable.contains(name)
                && can_reach.contains(name)
                && inhabited.contains(name)
        })
        .collect();
    if nested.is_empty() {
        return Ok(InductionPlan {
            motives: motives.to_vec(),
            defs: Vec::new(),
            nested,
            parameters: Vec::new(),
            info: Vec::new(),
        });
    }
    // Motive parameters (free variables other than each
    // motive's induction variable) ride as parameters of
    // every lifted definition, so the lifted motive speaks
    // about elements at the same parameter values.
    let mut parameters: BTreeMap<String, Sort> = BTreeMap::new();
    for m in motives {
        let mut free = BTreeMap::new();
        m.motive.free_vars(&mut free);
        for (name, sort) in free {
            if name == m.var {
                continue;
            }
            match parameters.get(&name) {
                Some(s) if *s != sort => {
                    return Err(format!(
                        "datatype induction: motive parameter `{name}` has conflicting sorts {s:?} and {sort:?} across motives; nested lifted motives cannot share it (named refusal)"
                    ));
                }
                _ => {
                    parameters.insert(name, sort);
                }
            }
        }
    }
    // Deterministic definition names: a hash of the datatype
    // group and motives, so different theorems never share
    // a lifted definition name in one query.
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut mix = |text: &str| {
        for b in text.bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    mix(&format!("{datatypes:?}"));
    for m in motives {
        mix(&format!("{}|{}|{:?}", m.var, m.datatype, m.motive));
    }
    let def_name = |sort: &'static str| format!("__ind_all_{sort}__{hash:016x}");
    let param_vars: Vec<Expr> = parameters
        .iter()
        .map(|(name, sort)| Expr::var(name.clone(), *sort))
        .collect();
    let mut reserved: Vec<String> = parameters.keys().cloned().collect();
    reserved.extend(motives.iter().map(|m| m.var.clone()));
    let fresh = |base: String, reserved: &mut Vec<String>| -> String {
        let mut cand = base.clone();
        let mut k = 0usize;
        while reserved.contains(&cand) {
            k += 1;
            cand = format!("{base}_{k}");
        }
        reserved.push(cand.clone());
        cand
    };
    let mut defs: Vec<FunDef> = Vec::new();
    let mut synthesized: Vec<InductionMotive> = Vec::new();
    let mut info: Vec<NestedInfo> = Vec::new();
    for sort in &nested {
        let dt = datatypes.iter().find(|d| d.name == *sort).unwrap();
        let contexts = embedding_contexts(datatypes, &motive_sorts, &nested, sort)?;
        let mut local_reserved = reserved.clone();
        let x = fresh("__ind_nested_x".to_string(), &mut local_reserved);
        let x_expr = Expr::var(x.clone(), dt.sort());
        let mut branches: Vec<Expr> = Vec::new();
        for (ctor, fields) in &dt.ctors {
            let mut conjuncts: Vec<Expr> = Vec::new();
            for (i, (_, field_sort)) in fields.iter().enumerate() {
                if let Sort::Data(f) = field_sort {
                    let term = dt.select(ctor, i, x_expr.clone())?;
                    if let Some(fm) = motives.iter().find(|m| m.datatype == *f) {
                        conjuncts.push(
                            fm.motive
                                .subst(&[(fm.var.clone(), term)].into_iter().collect()),
                        );
                    } else if nested.contains(f) {
                        let mut args = param_vars.clone();
                        args.push(term);
                        conjuncts.push(Expr::App(def_name(f), args, Sort::Bool));
                    }
                }
            }
            for (ci, context) in contexts.iter().enumerate() {
                // Embed `x` along the context path; other
                // constructor fields are universally
                // quantified binders.
                let mut hole = x_expr.clone();
                let mut binders: Vec<(String, Sort)> = Vec::new();
                for (si, step) in context.iter().enumerate() {
                    let sdt = datatypes.iter().find(|d| d.name == step.dt).unwrap();
                    let sfields = &sdt.ctors.iter().find(|(c, _)| c == &step.ctor).unwrap().1;
                    let mut args: Vec<Expr> = Vec::new();
                    for (j, (_, fsort)) in sfields.iter().enumerate() {
                        if j == step.field {
                            args.push(hole.clone());
                        } else {
                            let name =
                                fresh(format!("__ind_ctx_{ci}_{si}_{j}"), &mut local_reserved);
                            binders.push((name.clone(), *fsort));
                            args.push(Expr::var(name, *fsort));
                        }
                    }
                    hole = sdt.construct(&step.ctor, args)?;
                }
                let top = context.last().unwrap().dt;
                let tm = motives.iter().find(|m| m.datatype == top).unwrap();
                let conjunct = tm
                    .motive
                    .subst(&[(tm.var.clone(), hole)].into_iter().collect());
                conjuncts.push(if binders.is_empty() {
                    conjunct
                } else {
                    Expr::forall(binders, conjunct)
                });
            }
            branches.push(Expr::and(conjuncts));
        }
        let branches_by_ctor: Vec<(String, Expr)> = dt
            .ctors
            .iter()
            .map(|(ctor, _)| ctor.clone())
            .zip(branches.iter().cloned())
            .collect();
        // Constructor case split, last branch as the else
        // (datatype values are one of the constructors).
        let mut body = branches.pop().unwrap();
        for ((ctor, _), branch) in dt.ctors.iter().zip(branches).rev() {
            body = Expr::ite(dt.is_ctor(ctor, x_expr.clone())?, branch, body);
        }
        let mut params: Vec<(String, Sort)> =
            parameters.iter().map(|(n, s)| (n.clone(), *s)).collect();
        params.push((x, dt.sort()));
        // Recursive only when the body applies a lifted
        // definition (self or mutual container); an acyclic
        // lifted definition emits as a plain define-fun.
        let mut apps = Vec::new();
        body.app_names(&mut apps);
        let recursive = apps
            .iter()
            .any(|name| nested.iter().any(|s| def_name(s) == *name));
        info.push(NestedInfo {
            def_name: def_name(sort),
            params: params.clone(),
            branches: branches_by_ctor,
            contexts,
        });
        defs.push(FunDef {
            name: def_name(sort),
            params,
            body,
            recursive,
            datatypes: datatypes.to_vec(),
        });
        let var = fresh(format!("__ind_nested_{sort}"), &mut reserved.clone());
        let mut args = param_vars.clone();
        args.push(Expr::var(var.clone(), dt.sort()));
        synthesized.push(InductionMotive::new(
            var,
            sort,
            Expr::App(def_name(sort), args, Sort::Bool),
        ));
    }
    let mut all_motives = motives.to_vec();
    all_motives.extend(synthesized);
    Ok(InductionPlan {
        motives: all_motives,
        defs,
        nested,
        parameters: parameters.into_iter().collect(),
        info,
    })
}

/// The recursive lifted-motive definitions synthesized for
/// nested container sorts (empty when no container sort
/// needs one). The `prove_*` entry points add these to the
/// discharge query themselves; callers discharging
/// [`induction_obligations`] manually must add them to
/// their query (the obligations apply them).
pub fn nested_induction_definitions(
    datatypes: &[DataTypeDef],
    motives: &[InductionMotive],
    assumptions: &[(String, Expr)],
) -> Result<Vec<FunDef>, String> {
    Ok(induction_plan(datatypes, motives, assumptions)?.defs)
}

/// Generate the structural-induction obligations for the
/// motives over the datatype group, including the cases
/// of any synthesized nested lifted motives. Pure: no
/// discharge. Field variables are fresh against every
/// free variable of the motives and assumptions. The
/// obligations apply the lifted definitions from
/// [`nested_induction_definitions`]; a manual discharge
/// must add those to its query.
pub fn induction_obligations(
    datatypes: &[DataTypeDef],
    motives: &[InductionMotive],
    assumptions: &[(String, Expr)],
) -> Result<Vec<InductionObligation>, String> {
    let plan = induction_plan(datatypes, motives, assumptions)?;
    obligations_for(datatypes, &plan.motives, assumptions)
}

fn obligations_for(
    datatypes: &[DataTypeDef],
    motives: &[InductionMotive],
    assumptions: &[(String, Expr)],
) -> Result<Vec<InductionObligation>, String> {
    let mut taken: Vec<String> = Vec::new();
    for m in motives {
        let mut free = BTreeMap::new();
        m.motive.free_vars(&mut free);
        taken.extend(free.into_keys());
    }
    for (_, a) in assumptions {
        let mut free = BTreeMap::new();
        a.free_vars(&mut free);
        taken.extend(free.into_keys());
    }
    let fresh = |base: String, taken: &mut Vec<String>| -> String {
        let mut cand = base.clone();
        let mut k = 0usize;
        while taken.contains(&cand) {
            k += 1;
            cand = format!("{base}_{k}");
        }
        taken.push(cand.clone());
        cand
    };
    let mut out = Vec::new();
    for m in motives {
        let dt = datatypes.iter().find(|d| d.name == m.datatype).unwrap();
        for (ctor, fields) in &dt.ctors {
            let mut field_vars: Vec<(String, Sort)> = Vec::new();
            let mut args: Vec<Expr> = Vec::new();
            for (i, (_, sort)) in fields.iter().enumerate() {
                let name = fresh(format!("__ind_{ctor}_{i}"), &mut taken);
                args.push(Expr::var(name.clone(), *sort));
                field_vars.push((name, *sort));
            }
            let value = dt.construct(ctor, args.clone())?;
            let goal = m
                .motive
                .subst(&[(m.var.clone(), value)].into_iter().collect());
            let mut hypotheses = Vec::new();
            for (arg, (_, sort)) in args.iter().zip(fields.iter()) {
                if let Sort::Data(f) = sort {
                    if let Some(fm) = motives.iter().find(|x| x.datatype == *f) {
                        hypotheses.push(
                            fm.motive
                                .subst(&[(fm.var.clone(), arg.clone())].into_iter().collect()),
                        );
                    }
                }
            }
            out.push(InductionObligation {
                name: format!("{}.{}", dt.name, ctor),
                datatype: dt.name,
                ctor: ctor.clone(),
                fields: field_vars,
                hypotheses,
                goal,
            });
        }
    }
    Ok(out)
}

fn discharge(
    cfg: &SolverConfig,
    datatypes: &[DataTypeDef],
    defs: &[FunDef],
    motives: &[InductionMotive],
    assumptions: &[(String, Expr)],
) -> Result<InductionReport, String> {
    let plan = induction_plan(datatypes, motives, assumptions)?;
    // A caller definition or application carrying a lifted
    // definition's name would silently change what the
    // synthesized motive means; refuse by name.
    for lifted in &plan.defs {
        let mut caller_apps: Vec<String> = Vec::new();
        for m in motives {
            m.motive.app_names(&mut caller_apps);
        }
        for (_, a) in assumptions {
            a.app_names(&mut caller_apps);
        }
        for d in defs {
            d.body.app_names(&mut caller_apps);
        }
        if defs.iter().any(|d| d.name == lifted.name) || caller_apps.contains(&lifted.name) {
            return Err(format!(
                "datatype induction: nested lifted definition `{}` collides with a caller definition or application (named refusal; the prove_* entry points add the lifted definitions themselves)",
                lifted.name
            ));
        }
    }
    let obligations = obligations_for(datatypes, &plan.motives, assumptions)?;
    let assumption_names: Vec<String> = assumptions.iter().map(|(n, _)| n.clone()).collect();
    let base_query = |extra: &[Expr]| -> Query {
        let mut q = Query::new();
        q.define_datatypes(datatypes);
        q.define_all(defs);
        q.define_all(&plan.defs);
        for (_, a) in assumptions {
            q.assert(a.clone());
        }
        for e in extra {
            q.assert(e.clone());
        }
        q
    };
    // Assumption satisfiability first: contradictory
    // assumptions must not vacuously prove every case.
    if !assumptions.is_empty() {
        let legs = cfg.check(&base_query(&[]))?;
        match SolverConfig::agreed_verdict(&legs) {
            Some(true) => {}
            Some(false) => {
                return Ok(InductionReport {
                    verdict: InductionVerdict::VacuousAssumptions,
                    legs: Vec::new(),
                    assumptions: assumption_names,
                    nested: plan.nested.clone(),
                    solver: cfg.describe(),
                })
            }
            None => {
                return Ok(InductionReport {
                    verdict: InductionVerdict::Unknown(
                        "assumption satisfiability: no pair-required definite verdict".into(),
                    ),
                    legs: Vec::new(),
                    assumptions: assumption_names,
                    nested: plan.nested.clone(),
                    solver: cfg.describe(),
                })
            }
        }
    }
    let mut legs_out: Vec<InductionLeg> = Vec::new();
    let mut verdict = InductionVerdict::Proven;
    for ob in &obligations {
        let mut extra: Vec<Expr> = Vec::new();
        // Skolemize a leading forall in the goal: the
        // obligation `hyps => forall ys, body` is
        // discharged as `hyps /\ not body[ys := fresh]`,
        // which is the same UNSAT question with the
        // quantifier the solver would otherwise have to
        // instantiate against a quantified hypothesis
        // (measured: the generalized append/length motive
        // times out unskolemized, discharges at once
        // skolemized). Fresh names avoid every free
        // variable of hypotheses, goal, and assumptions.
        let mut goal = ob.goal.clone();
        let mut taken: Vec<String> = Vec::new();
        for e in ob.hypotheses.iter().chain([&ob.goal]) {
            let mut free = BTreeMap::new();
            e.free_vars(&mut free);
            taken.extend(free.into_keys());
        }
        for (_, a) in assumptions {
            let mut free = BTreeMap::new();
            a.free_vars(&mut free);
            taken.extend(free.into_keys());
        }
        while let Expr::Forall(binders, body) = goal {
            let mut map: BTreeMap<String, Expr> = BTreeMap::new();
            for (name, sort) in &binders {
                let mut cand = format!("__ind_goal_{name}");
                let mut k = 0usize;
                while taken.contains(&cand) {
                    k += 1;
                    cand = format!("__ind_goal_{name}_{k}");
                }
                taken.push(cand.clone());
                map.insert(name.clone(), Expr::var(cand, *sort));
            }
            goal = body.subst(&map);
        }
        // Unfold a lifted-motive goal at a constructor
        // value one step (the branch body), and skolemize
        // universally quantified embedding-context
        // conjuncts: `A /\ forall label, B(label)` is
        // discharged as `A /\ B(fresh)`, the same UNSAT
        // question, without asking the solver to instantiate
        // the context quantifier inside a recursive
        // definition (measured: the Rose Cons case is
        // Unknown on one engine without this).
        if let Expr::App(name, args, _) = &goal {
            if let Some(info) = plan.info.iter().find(|i| i.def_name == *name) {
                if let Some(Expr::DataApp(ctor, _, _)) = args.last() {
                    if let Some((_, branch)) = info.branches.iter().find(|(c, _)| c == ctor) {
                        let map: BTreeMap<String, Expr> = info
                            .params
                            .iter()
                            .map(|(n, _)| n.clone())
                            .zip(args.iter().cloned())
                            .collect();
                        goal = branch.subst(&map);
                    }
                }
            }
        }
        {
            let skolemize = |e: Expr, taken: &mut Vec<String>| -> Expr {
                if let Expr::Forall(binders, body) = e {
                    let mut map: BTreeMap<String, Expr> = BTreeMap::new();
                    for (name, sort) in &binders {
                        let mut cand = format!("__ind_ctx_goal_{name}");
                        let mut k = 0usize;
                        while taken.contains(&cand) {
                            k += 1;
                            cand = format!("__ind_ctx_goal_{name}_{k}");
                        }
                        taken.push(cand.clone());
                        map.insert(name.clone(), Expr::var(cand, *sort));
                    }
                    body.subst(&map)
                } else {
                    e
                }
            };
            goal = match goal {
                Expr::And(conjuncts) => Expr::and(
                    conjuncts
                        .into_iter()
                        .map(|c| skolemize(c, &mut taken))
                        .collect(),
                ),
                other => skolemize(other, &mut taken),
            };
        }
        // Instantiate quantified hypotheses at the terms
        // the goal mentions (skolem variables, fields,
        // parameters): a generalized motive's hypothesis
        // is `forall ys, P(tail, ys)` and solvers do not
        // reliably instantiate it at the goal's `ys`
        // themselves (measured timeout). Instances are
        // logical consequences of the hypothesis, so this
        // only strengthens the solver's view, never the
        // obligation. Capped per hypothesis.
        {
            let mut candidates: Vec<(String, Sort)> = Vec::new();
            let mut free = BTreeMap::new();
            goal.free_vars(&mut free);
            candidates.extend(free.into_iter());
            for f in &ob.fields {
                if !candidates.contains(f) {
                    candidates.push(f.clone());
                }
            }
            let mut instances: Vec<Expr> = Vec::new();
            for hyp in &ob.hypotheses {
                let mut work = vec![hyp.clone()];
                while let Some(h) = work.pop() {
                    if let Expr::Forall(binders, body) = h {
                        let mut combos: Vec<BTreeMap<String, Expr>> = vec![BTreeMap::new()];
                        for (name, sort) in &binders {
                            let terms: Vec<Expr> = candidates
                                .iter()
                                .filter(|(_, s)| s == sort)
                                .map(|(n, s)| Expr::var(n.clone(), *s))
                                .collect();
                            if terms.is_empty() {
                                combos.clear();
                                break;
                            }
                            let mut next = Vec::new();
                            for base in &combos {
                                for t in &terms {
                                    let mut m = base.clone();
                                    m.insert(name.clone(), t.clone());
                                    next.push(m);
                                    if next.len() >= 64 {
                                        break;
                                    }
                                }
                                if next.len() >= 64 {
                                    break;
                                }
                            }
                            combos = next;
                        }
                        for m in combos {
                            work.push(body.subst(&m));
                        }
                    } else if h != *hyp {
                        instances.push(h);
                    }
                    if instances.len() >= 256 {
                        break;
                    }
                }
            }
            // Non-quantified hypotheses ride as-is;
            // quantified ones are replaced by their
            // instances when any were generated (kept
            // only when no candidate term exists).
            for hyp in &ob.hypotheses {
                if !matches!(hyp, Expr::Forall(..)) || instances.is_empty() {
                    extra.push(hyp.clone());
                }
            }
            extra.extend(instances);
        }
        // Context lemmas for lifted-motive hypotheses:
        // `Q_D(t)` definitionally implies the motive at
        // every embedding of `t` into a motive-sort value
        // (each constructor branch of the lifted definition
        // carries that conjunct, universally quantified
        // over the other embedding fields). Assert the
        // instances at the goal's terms so the solver does
        // not have to case-split `t` and instantiate the
        // context quantifier itself. Instances are logical
        // consequences of the definition, so this only
        // strengthens the solver's view.
        if !plan.info.is_empty() {
            let mut candidates: Vec<(String, Sort)> = Vec::new();
            let mut free = BTreeMap::new();
            goal.free_vars(&mut free);
            candidates.extend(free.into_iter());
            for f in &ob.fields {
                if !candidates.contains(f) {
                    candidates.push(f.clone());
                }
            }
            for hyp in &ob.hypotheses {
                let Expr::App(name, args, _) = hyp else {
                    continue;
                };
                let Some(info) = plan.info.iter().find(|i| i.def_name == *name) else {
                    continue;
                };
                let Some(term) = args.last() else {
                    continue;
                };
                for context in &info.contexts {
                    // Other-field sorts along the embedding
                    // path, in order.
                    let mut other_sorts: Vec<Sort> = Vec::new();
                    for step in context {
                        let sdt = datatypes.iter().find(|d| d.name == step.dt).unwrap();
                        let sfields = &sdt.ctors.iter().find(|(c, _)| c == &step.ctor).unwrap().1;
                        for (j, (_, fsort)) in sfields.iter().enumerate() {
                            if j != step.field {
                                other_sorts.push(*fsort);
                            }
                        }
                    }
                    let mut combos: Vec<Vec<Expr>> = vec![Vec::new()];
                    for sort in &other_sorts {
                        let terms: Vec<Expr> = candidates
                            .iter()
                            .filter(|(_, s)| s == sort)
                            .map(|(n, s)| Expr::var(n.clone(), *s))
                            .collect();
                        if terms.is_empty() {
                            combos.clear();
                            break;
                        }
                        let mut next = Vec::new();
                        for base in &combos {
                            for t in &terms {
                                let mut combo = base.clone();
                                combo.push(t.clone());
                                next.push(combo);
                                if next.len() >= 64 {
                                    break;
                                }
                            }
                            if next.len() >= 64 {
                                break;
                            }
                        }
                        combos = next;
                    }
                    let top = context.last().unwrap().dt;
                    let tm = motives.iter().find(|m| m.datatype == top).unwrap();
                    for combo in combos {
                        let mut hole = term.clone();
                        let mut combo_iter = combo.into_iter();
                        for step in context {
                            let sdt = datatypes.iter().find(|d| d.name == step.dt).unwrap();
                            let sfields =
                                &sdt.ctors.iter().find(|(c, _)| c == &step.ctor).unwrap().1;
                            let mut cargs: Vec<Expr> = Vec::new();
                            for j in 0..sfields.len() {
                                if j == step.field {
                                    cargs.push(hole.clone());
                                } else {
                                    cargs.push(combo_iter.next().unwrap());
                                }
                            }
                            hole = sdt.construct(&step.ctor, cargs)?;
                        }
                        let mut map: BTreeMap<String, Expr> = BTreeMap::new();
                        for ((pname, _), arg) in plan.parameters.iter().zip(args.iter()) {
                            map.insert(pname.clone(), arg.clone());
                        }
                        map.insert(tm.var.clone(), hole);
                        let instance = tm.motive.subst(&map);
                        if instance != Expr::Bool(true) {
                            extra.push(Expr::implies(hyp.clone(), instance));
                        }
                    }
                }
            }
        }
        extra.push(goal.not());
        let legs = cfg.check(&base_query(&extra))?;
        let (status, model) = match SolverConfig::agreed_verdict(&legs) {
            Some(false) => ("Proven", BTreeMap::new()),
            Some(true) => (
                "Refuted",
                legs.iter()
                    .find_map(|l| l.model().cloned())
                    .unwrap_or_default(),
            ),
            None => ("Unknown", BTreeMap::new()),
        };
        match status {
            "Refuted" if verdict == InductionVerdict::Proven => {
                verdict = InductionVerdict::NotProven(ob.name.clone());
            }
            "Unknown" if verdict == InductionVerdict::Proven => {
                verdict = InductionVerdict::Unknown(format!(
                    "case {}: no pair-required definite verdict",
                    ob.name
                ));
            }
            _ => {}
        }
        legs_out.push(InductionLeg {
            name: ob.name.clone(),
            status,
            legs,
            model,
        });
    }
    Ok(InductionReport {
        verdict,
        legs: legs_out,
        assumptions: assumption_names,
        nested: plan.nested.clone(),
        solver: cfg.describe(),
    })
}

/// Prove `forall var, motive` by structural induction
/// over one datatype, pair-required, default solver
/// configuration. `defs` are the spec definitions the
/// motive references (recursive specs over the datatype
/// unfold one constructor step per case).
pub fn prove_by_induction(
    datatypes: &[DataTypeDef],
    defs: &[FunDef],
    motive: InductionMotive,
) -> Result<InductionReport, String> {
    let cfg = SolverConfig::from_env()?;
    prove_by_induction_with(&cfg, datatypes, defs, motive, &[])
}

/// [`prove_by_induction`] with an explicit solver
/// configuration and named parameter assumptions.
pub fn prove_by_induction_with(
    cfg: &SolverConfig,
    datatypes: &[DataTypeDef],
    defs: &[FunDef],
    motive: InductionMotive,
    assumptions: &[(String, Expr)],
) -> Result<InductionReport, String> {
    discharge(cfg, datatypes, defs, &[motive], assumptions)
}

/// Mutual structural induction: one motive per datatype
/// sort in the group; every case of every motive is an
/// obligation, and a field whose sort carries a motive
/// contributes that motive as its induction hypothesis.
/// Proves the conjunction of the motives.
pub fn prove_by_mutual_induction(
    datatypes: &[DataTypeDef],
    defs: &[FunDef],
    motives: &[InductionMotive],
) -> Result<InductionReport, String> {
    let cfg = SolverConfig::from_env()?;
    prove_by_mutual_induction_with(&cfg, datatypes, defs, motives, &[])
}

/// [`prove_by_mutual_induction`] with an explicit solver
/// configuration and named parameter assumptions.
pub fn prove_by_mutual_induction_with(
    cfg: &SolverConfig,
    datatypes: &[DataTypeDef],
    defs: &[FunDef],
    motives: &[InductionMotive],
    assumptions: &[(String, Expr)],
) -> Result<InductionReport, String> {
    discharge(cfg, datatypes, defs, motives, assumptions)
}

/// Prove a universally quantified theorem by induction on
/// one named binder: `theorem` is `forall (.., var, ..),
/// body` (nested single-binder quantifiers flatten); the
/// other binders become fixed parameters of the motive.
/// When the step needs the hypothesis at other parameter
/// values this form is too weak by construction -- state
/// the motive directly with the parameter quantifier
/// inside it ([`prove_by_induction`]).
pub fn prove_forall_by_induction(
    datatypes: &[DataTypeDef],
    defs: &[FunDef],
    theorem: &Expr,
    var: &str,
) -> Result<InductionReport, String> {
    let cfg = SolverConfig::from_env()?;
    prove_forall_by_induction_with(&cfg, datatypes, defs, theorem, var, &[])
}

/// [`prove_forall_by_induction`] with an explicit solver
/// configuration and named parameter assumptions.
pub fn prove_forall_by_induction_with(
    cfg: &SolverConfig,
    datatypes: &[DataTypeDef],
    defs: &[FunDef],
    theorem: &Expr,
    var: &str,
    assumptions: &[(String, Expr)],
) -> Result<InductionReport, String> {
    let mut binders: Vec<(String, Sort)> = Vec::new();
    let mut body = theorem;
    while let Expr::Forall(bs, inner) = body {
        binders.extend(bs.iter().cloned());
        body = inner;
    }
    let (name, sort) = binders.iter().find(|(n, _)| n == var).ok_or_else(|| {
        format!(
            "datatype induction: theorem has no forall binder `{var}` to induct on (named refusal)"
        )
    })?;
    let datatype = match sort {
        Sort::Data(d) => *d,
        s => {
            return Err(format!(
                "datatype induction: binder `{name}` has sort {s:?}, not a datatype (named refusal)"
            ))
        }
    };
    // Parameters shadowed by a later binder of the same
    // name are not the induction variable; a duplicate
    // binder name makes the motive ambiguous.
    if binders.iter().filter(|(n, _)| n == var).count() > 1 {
        return Err(format!(
            "datatype induction: duplicate forall binder `{var}` (named refusal)"
        ));
    }
    discharge(
        cfg,
        datatypes,
        defs,
        &[InductionMotive::new(var, datatype, body.clone())],
        assumptions,
    )
}
