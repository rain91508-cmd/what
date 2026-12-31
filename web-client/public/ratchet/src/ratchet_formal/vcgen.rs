//! Tier 3 step 3: VC generation machinery.
//!
//! Generates a Lean verification condition from a C2
//! contract (`#[requires]` / `#[ensures]`, as parsed into
//! [`Contract`] by the encoder census) plus a census leaf
//! binding table that maps each abstract contract leaf
//! (`pre:<leaf>`, `post:<leaf>`, `arg:<name>`, `ret`, `ok`)
//! to a Lean term over the general CL semantics
//! (`formal-lean/RatchetFormalLean/ClSemantics.lean` and its
//! component instantiations).
//!
//! The generated VC is in the C2 composition form
//!
//! ```text
//! I(pre) ∧ R(pre, arg) ∧ called ∧ step = post
//!   ⇒ E(pre, post, arg, ret, ok) [∧ tick invariant]
//! ```
//!
//! where `pre`/`post` are the callee's schedule-point
//! snapshots (the binding table says which Lean terms those
//! are), `ok` is derived readiness at the call point, and
//! spec definitions are referenced by name (either an
//! existing Lean definition, or one generated from the
//! contract's Tier 2 `FunDef` by [`spec_def_to_lean`]).
//! Composition projection mirrors `contract_at_site`: the
//! caller-dischargeable part of `requires` is its
//! non-state conjuncts, the state part is named residue;
//! the caller-visible part of `ensures` is its non-state
//! conjuncts, state/ghost conjuncts are named dropped.
//!
//! Fragment discipline: the input is exactly the C2
//! contract fragment (the encoder refuses out-of-fragment
//! surface syntax by name before a `Contract` exists).
//! This generator additionally refuses, by name, constructs
//! the Lean semantics abstraction cannot state faithfully:
//! unbound leaves, unknown spec applications, signed
//! comparisons / arithmetic shift / negation on a `Nat`
//! abstraction of a bitvector leaf, width-changing
//! operations (`zext`/`sext`/`extract`/`concat`) on a
//! `Nat`/`Int` abstraction, bitwise ops on `Int`, and
//! axiom/action-only contracts (assumed or marker-only,
//! never a VC). Payload widths are abstracted exactly as
//! in the semantics instantiations (`Nat`/`Int` leaves);
//! a leaf bound as `BitVec w` keeps full bitvector
//! semantics. Nothing is silently abstracted: every
//! refusal names the construct and the leaf/op involved.
//!
//! Trusted base: this generator (contract predicate →
//! Lean proposition translation + leaf binding table,
//! which is reviewed configuration), the Lean kernel, and
//! the semantics encoding (differentially gated). The
//! differential gate against the SMT side is: the same
//! `Contract` object feeds `discharge_contract`
//! (pair-required SMT) and this generator; generated
//! statements compile in `formal-lean`, and representative
//! VCs are discharged by Lean proof. See
//! `docs/FORMAL_TIER3_VCGEN.md`.

use crate::contract::{conjuncts, Contract};
use crate::smt::{DataTypeDef, Expr, FunDef, Sort};
use std::collections::BTreeMap;

/// Lean type class of a bound leaf / spec result. This is
/// the semantics abstraction chosen for the leaf: `Nat`
/// for count/index leaves (wrap unreachable under the
/// invariant, as in the instantiations), `Int` for ghost
/// history and batch occupancy, `Bool` for slot validity
/// and `ok`, `Prop` for spec predicates, `BitVec w` when
/// width semantics must be kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeanTy {
    Prop,
    Bool,
    Nat,
    Int,
    BitVec(u32),
    /// A named Lean type outside the leaf classes
    /// (e.g. a semantics State), for Lean spec
    /// parameters bound to snapshot terms (step 4).
    Custom(String),
}

impl LeanTy {
    pub fn lean_name(&self) -> String {
        match self {
            LeanTy::Prop => "Prop".into(),
            LeanTy::Bool => "Bool".into(),
            LeanTy::Nat => "Nat".into(),
            LeanTy::Int => "Int".into(),
            LeanTy::BitVec(w) => format!("BitVec {w}"),
            LeanTy::Custom(t) => t.clone(),
        }
    }
}

/// One census leaf binding: abstract leaf name → Lean term
/// over the semantics instantiation, with its type class.
#[derive(Clone, Debug)]
pub struct LeafBinding {
    pub term: String,
    pub ty: LeanTy,
}

impl LeafBinding {
    pub fn new(term: impl Into<String>, ty: LeanTy) -> LeafBinding {
        LeafBinding {
            term: term.into(),
            ty,
        }
    }
    pub fn nat(term: impl Into<String>) -> LeafBinding {
        LeafBinding::new(term, LeanTy::Nat)
    }
    pub fn int(term: impl Into<String>) -> LeafBinding {
        LeafBinding::new(term, LeanTy::Int)
    }
    pub fn bool_(term: impl Into<String>) -> LeafBinding {
        LeafBinding::new(term, LeanTy::Bool)
    }
    pub fn prop(term: impl Into<String>) -> LeafBinding {
        LeafBinding::new(term, LeanTy::Prop)
    }
    pub fn bitvec(term: impl Into<String>, w: u32) -> LeafBinding {
        LeafBinding::new(term, LeanTy::BitVec(w))
    }
    pub fn custom(term: impl Into<String>, ty: impl Into<String>) -> LeafBinding {
        LeafBinding::new(term, LeanTy::Custom(ty.into()))
    }
}

/// Binding for a Tier 2 spec application: the Lean
/// definition referenced by name, its result type class,
/// and parameter type classes (for literal coercion;
/// empty = infer from arguments).
#[derive(Clone, Debug)]
pub struct SpecBinding {
    pub lean_name: String,
    pub return_ty: LeanTy,
    pub param_tys: Vec<LeanTy>,
}

impl SpecBinding {
    pub fn new(lean_name: impl Into<String>, return_ty: LeanTy) -> SpecBinding {
        SpecBinding {
            lean_name: lean_name.into(),
            return_ty,
            param_tys: Vec::new(),
        }
    }
    pub fn params(mut self, param_tys: Vec<LeanTy>) -> SpecBinding {
        self.param_tys = param_tys;
        self
    }
}

/// Binding for a Lean spec reference (step 4): the
/// census-validated signature and verdict identity
/// (`<qualified name>@<definition hash>`, from
/// `leanspec::LeanSpecRegistry::validate`). VC generation
/// emits the reference by qualified name; the identity is
/// recorded on the generated VC so a mutated definition
/// invalidates the verdict by name.
#[derive(Clone, Debug)]
pub struct LeanSpecBinding {
    pub param_tys: Vec<LeanTy>,
    pub return_ty: LeanTy,
    pub identity: String,
}

/// Whether the generated VC is a theorem (proof supplied)
/// or a proposition definition (statement only, for
/// contracts whose Lean proof is not yet written; the
/// statement still compiles and is differential-checked).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VcForm {
    Theorem,
    PropDef,
}

/// VC generation configuration: the reviewed binding
/// between one contract and one semantics instantiation.
#[derive(Clone, Debug)]
pub struct VcConfig {
    /// Lean declaration name for the generated VC.
    pub name: String,
    pub form: VcForm,
    /// Binder list, e.g. `(s : State) (inp : Input)`.
    pub binders: String,
    /// Invariant proposition `I(pre)` as a Lean term.
    pub invariant: Option<String>,
    /// `called` proposition (the attempt is present).
    pub called: String,
    /// Step equation hypothesis (`step = post` shape), if
    /// the post snapshot is not already definitionally the
    /// phase term in the bindings.
    pub step_eq: Option<String>,
    /// Tick-end invariant conjunct appended to `E`, so the
    /// VC composes with the tick invariant theorem.
    pub tick_invariant: Option<String>,
    /// Census leaf bindings by abstract leaf name.
    pub bindings: BTreeMap<String, LeafBinding>,
    /// Spec bindings by mangled name or source name.
    pub specs: BTreeMap<String, SpecBinding>,
    /// Lean spec bindings by qualified name (step 4).
    pub lean_specs: BTreeMap<String, LeanSpecBinding>,
    /// Inductive datatype definitions referenced by the
    /// predicates (spec datatypes): emitted as Lean
    /// `inductive` declarations ahead of the VC, with
    /// total selector definitions. `generate_vc` also
    /// merges the contract's own datatype definitions.
    pub datatypes: Vec<DataTypeDef>,
    /// Proof script (tactic block, without `by`) for
    /// `VcForm::Theorem`.
    pub proof: Option<String>,
}

impl VcConfig {
    pub fn new(name: impl Into<String>, binders: impl Into<String>) -> VcConfig {
        VcConfig {
            name: name.into(),
            form: VcForm::PropDef,
            binders: binders.into(),
            invariant: None,
            called: "True".into(),
            step_eq: None,
            tick_invariant: None,
            bindings: BTreeMap::new(),
            specs: BTreeMap::new(),
            lean_specs: BTreeMap::new(),
            datatypes: Vec::new(),
            proof: None,
        }
    }
    pub fn bind(mut self, leaf: &str, binding: LeafBinding) -> VcConfig {
        self.bindings.insert(leaf.to_string(), binding);
        self
    }
    pub fn spec(mut self, source: &str, binding: SpecBinding) -> VcConfig {
        self.specs.insert(source.to_string(), binding);
        self
    }
    pub fn datatype(mut self, dt: DataTypeDef) -> VcConfig {
        if !self.datatypes.iter().any(|d| d.name == dt.name) {
            self.datatypes.push(dt);
        }
        self
    }
    pub fn lean_spec(mut self, qualified: &str, binding: LeanSpecBinding) -> VcConfig {
        self.lean_specs.insert(qualified.to_string(), binding);
        self
    }
}

/// One generated VC plus its composition projection.
#[derive(Clone, Debug)]
pub struct GeneratedVc {
    /// Full Lean declaration (theorem or Prop def).
    pub lean: String,
    /// `R(pre, arg)` as a Lean proposition.
    pub requires_lean: String,
    /// `E(pre, post, arg, ret, ok)` as a Lean proposition
    /// (without the tick-invariant conjunct).
    pub ensures_lean: String,
    /// Caller-dischargeable requires part (non-state
    /// conjuncts) as a Lean proposition, `True` if empty.
    pub caller_requires_lean: String,
    /// State/ghost requires conjuncts the caller cannot
    /// discharge, named (mirrors `contract_at_site`).
    pub requires_residue: Vec<String>,
    /// Caller-visible ensures projection (non-state
    /// conjuncts) as a Lean proposition, `True` if empty.
    pub caller_ensures_lean: String,
    /// State/ghost ensures conjuncts dropped from the
    /// caller projection, named.
    pub ensures_dropped: Vec<String>,
    /// Lean spec verdict identities referenced by the
    /// contract predicates (`<qualified>@<hash>`, step 4),
    /// first-use order.
    pub lean_specs_used: Vec<String>,
}

fn free_var_names(e: &Expr) -> Vec<String> {
    let mut vars = BTreeMap::new();
    e.free_vars(&mut vars);
    vars.keys().cloned().collect()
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

/// Source spec name from a mangled `spec__<source>__<hash>`
/// application name, if it has that shape.
fn spec_source_name(mangled: &str) -> Option<&str> {
    let rest = mangled.strip_prefix("spec__")?;
    let (source, hash) = rest.rsplit_once("__")?;
    if hash.len() == 16 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(source)
    } else {
        None
    }
}

/// Lean type for a datatype field / binder sort.
fn sort_lean_ty(sort: Sort) -> LeanTy {
    match sort {
        Sort::Bool => LeanTy::Bool,
        Sort::Int => LeanTy::Int,
        Sort::Bv(w) => LeanTy::BitVec(w),
        Sort::Data(name) => LeanTy::Custom(name.to_string()),
    }
}

/// Lean `inductive` declaration for one spec datatype,
/// plus total selector definitions (SMT-LIB selectors are
/// total; the Lean form matches the constructor and falls
/// back to `default` elsewhere, which the tester-guarded
/// match lowering never observes). Constructors keep
/// their SMT names (`List_Cons`), so one name serves both
/// discharge routes.
pub fn datatype_to_lean(dt: &DataTypeDef) -> String {
    let mut out = format!("inductive {} where\n", dt.name);
    for (ctor, fields) in &dt.ctors {
        if fields.is_empty() {
            out.push_str(&format!("  | {ctor}\n"));
        } else {
            let tys: Vec<String> = fields
                .iter()
                .map(|(_, sort)| sort_lean_ty(*sort).lean_name())
                .collect();
            out.push_str(&format!("  | {ctor} : {} → {}\n", tys.join(" → "), dt.name));
        }
    }
    out.push_str("deriving DecidableEq, Inhabited\n");
    // Constructors live in the inductive's namespace in
    // Lean; export them so SMT constructor names work
    // unqualified in generated statements/selectors.
    let ctor_names: Vec<&str> = dt.ctors.iter().map(|(c, _)| c.as_str()).collect();
    out.push_str(&format!("export {} ({})\n", dt.name, ctor_names.join(" ")));
    for (ctor, fields) in &dt.ctors {
        for (i, (sel, sort)) in fields.iter().enumerate() {
            let pats: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(j, _)| {
                    if j == i {
                        "x".to_string()
                    } else {
                        "_".to_string()
                    }
                })
                .collect();
            out.push_str(&format!(
                "def {sel} : {} → {} := fun v => match v with | {ctor} {} => x | _ => default\n",
                dt.name,
                sort_lean_ty(*sort).lean_name(),
                pats.join(" ")
            ));
        }
    }
    out
}

/// Lean subtype declaration for one dependent
/// (refinement) type: `def Queue (N : BitVec 32) :=
/// { self : List__.. // len self = N }`. The invariant
/// `Expr` is over the variables `self` and the index
/// binder, exactly the combinator `InvariantType` form;
/// a value of the Lean subtype carries its invariant
/// proof, mirroring the SMT obligation discipline.
pub fn refined_to_lean(
    name: &str,
    base: Sort,
    index: Option<(&str, Sort)>,
    invariant: &Expr,
    cfg: &VcConfig,
) -> Result<String, String> {
    let mut locals = BTreeMap::new();
    locals.insert(
        "self".to_string(),
        LeafBinding::new("self", sort_lean_ty(base)),
    );
    if let Some((iname, isort)) = index {
        locals.insert(
            iname.to_string(),
            LeafBinding::new(iname, sort_lean_ty(isort)),
        );
    }
    let pred = Emitter { cfg, locals }.prop(invariant)?;
    Ok(match index {
        Some((iname, isort)) => format!(
            "def {name} ({iname} : {}) := {{ self : {} // {pred} }}\n",
            sort_lean_ty(isort).lean_name(),
            sort_lean_ty(base).lean_name()
        ),
        None => format!(
            "def {name} := {{ self : {} // {pred} }}\n",
            sort_lean_ty(base).lean_name()
        ),
    })
}

struct Emitter<'a> {
    cfg: &'a VcConfig,
    /// Extra leaf bindings (spec definition parameters).
    locals: BTreeMap<String, LeafBinding>,
}

impl<'a> Emitter<'a> {
    fn lookup_leaf(&self, name: &str) -> Option<&LeafBinding> {
        self.locals
            .get(name)
            .or_else(|| self.cfg.bindings.get(name))
    }

    fn lookup_spec(&self, name: &str) -> Option<&SpecBinding> {
        self.cfg
            .specs
            .get(name)
            .or_else(|| spec_source_name(name).and_then(|s| self.cfg.specs.get(s)))
    }

    /// Emit `e` as a Lean proposition. Bool-sorted leaves
    /// become `term = true`; spec predicates stay Prop.
    fn prop(&self, e: &Expr) -> Result<String, String> {
        let (text, ty) = self.emit(e, Some(LeanTy::Prop))?;
        match ty {
            LeanTy::Prop => Ok(text),
            LeanTy::Bool => Ok(format!("({text} = true)")),
            other => Err(format!(
                "vcgen: predicate position has {} type, expected Prop/Bool (named refusal)",
                other.lean_name()
            )),
        }
    }

    /// Emit `e`, returning text and type class. `expected`
    /// guides literal coercion only.
    fn emit(&self, e: &Expr, expected: Option<LeanTy>) -> Result<(String, LeanTy), String> {
        match e {
            Expr::Bool(b) => match expected {
                Some(LeanTy::Bool) => Ok((b.to_string(), LeanTy::Bool)),
                _ => Ok((
                    if *b { "True".into() } else { "False".into() },
                    LeanTy::Prop,
                )),
            },
            Expr::Bv(v, 0) => {
                // Int literal (value stored as two's-complement bits).
                let n = *v as i128;
                match expected {
                    Some(LeanTy::Nat) if n >= 0 => Ok((format!("({n} : Nat)"), LeanTy::Nat)),
                    _ => Ok((format!("({n} : Int)"), LeanTy::Int)),
                }
            }
            Expr::Bv(v, w) => match expected {
                Some(LeanTy::Nat) => Ok((format!("({v} : Nat)"), LeanTy::Nat)),
                Some(LeanTy::Int) => Ok((format!("({v} : Int)"), LeanTy::Int)),
                Some(LeanTy::BitVec(w2)) => {
                    Ok((format!("({v} : BitVec {w2})"), LeanTy::BitVec(w2)))
                }
                _ => Ok((format!("({v} : BitVec {w})"), LeanTy::BitVec(*w))),
            },
            Expr::Var(name, sort) => {
                let b = self.lookup_leaf(name).ok_or_else(|| {
                    format!(
                        "vcgen: unbound leaf `{name}` in census leaf binding table (named refusal)"
                    )
                })?;
                let ok = matches!(
                    (sort, &b.ty),
                    (Sort::Bool, LeanTy::Bool | LeanTy::Prop)
                        | (Sort::Int, LeanTy::Int | LeanTy::Nat | LeanTy::Custom(_))
                        | (Sort::Bv(_), LeanTy::Nat | LeanTy::Int | LeanTy::BitVec(_))
                        | (Sort::Data(_), LeanTy::Custom(_))
                );
                if !ok {
                    return Err(format!(
                        "vcgen: leaf `{name}` sort {sort:?} bound as {} (named refusal)",
                        b.ty.lean_name()
                    ));
                }
                Ok((format!("({})", b.term), b.ty.clone()))
            }
            Expr::Not(a) => Ok((format!("(¬ {})", self.prop(a)?), LeanTy::Prop)),
            Expr::And(v) => {
                if v.is_empty() {
                    return Ok(("True".into(), LeanTy::Prop));
                }
                let parts: Result<Vec<String>, String> = v.iter().map(|c| self.prop(c)).collect();
                Ok((format!("({})", parts?.join(" ∧ ")), LeanTy::Prop))
            }
            Expr::Or(v) => {
                if v.is_empty() {
                    return Ok(("False".into(), LeanTy::Prop));
                }
                let parts: Result<Vec<String>, String> = v.iter().map(|c| self.prop(c)).collect();
                Ok((format!("({})", parts?.join(" ∨ ")), LeanTy::Prop))
            }
            Expr::Implies(a, b) => Ok((
                format!("({} → {})", self.prop(a)?, self.prop(b)?),
                LeanTy::Prop,
            )),
            Expr::Eq(a, b) => self.emit_eq(a, b),
            Expr::Ite(c, a, b) => {
                let cond = self.prop(c)?;
                let (ta, tya) = self.emit(a, expected.clone())?;
                let (tb, tyb) = self.emit(b, Some(tya.clone()).or(expected))?;
                if tya != tyb {
                    // Literal branch may need re-coercion.
                    let (ta, tya) = self.emit(a, Some(tyb.clone()))?;
                    if tya != tyb {
                        return Err(format!(
                            "vcgen: ite branch type mismatch {} vs {} (named refusal)",
                            tya.lean_name(),
                            tyb.lean_name()
                        ));
                    }
                    return Ok((format!("(if {cond} then {ta} else {tb})"), tya));
                }
                Ok((format!("(if {cond} then {ta} else {tb})"), tya))
            }
            Expr::BvBin(op, a, b) => self.emit_bin(op, a, b, expected),
            Expr::BvCmp(op, a, b) => self.emit_cmp(op, a, b),
            Expr::BvNot(a) => {
                let (ta, tya) = self.emit(a, expected)?;
                match tya {
                    LeanTy::BitVec(_) => Ok((format!("(~~~{ta})"), tya)),
                    other => Err(format!(
                        "vcgen: bitwise not on {} abstraction (named refusal)",
                        other.lean_name()
                    )),
                }
            }
            Expr::BvNeg(a) => {
                let (ta, tya) = self.emit(a, expected)?;
                match tya {
                    LeanTy::Int | LeanTy::BitVec(_) => Ok((format!("(-{ta})"), tya)),
                    other => Err(format!(
                        "vcgen: negation on {} abstraction (named refusal)",
                        other.lean_name()
                    )),
                }
            }
            Expr::ZExt(a, w) => {
                let (ta, tya) = self.emit(a, None)?;
                match tya {
                    LeanTy::BitVec(_) => {
                        Ok((format!("(BitVec.zeroExtend {w} {ta})"), LeanTy::BitVec(*w)))
                    }
                    other => Err(format!(
                        "vcgen: zext to {w} on {} abstraction: width change not modeled (named refusal)",
                        other.lean_name()
                    )),
                }
            }
            Expr::SExt(a, w) => {
                let (ta, tya) = self.emit(a, None)?;
                match tya {
                    LeanTy::BitVec(_) => {
                        Ok((format!("(BitVec.signExtend {w} {ta})"), LeanTy::BitVec(*w)))
                    }
                    other => Err(format!(
                        "vcgen: sext to {w} on {} abstraction: width change not modeled (named refusal)",
                        other.lean_name()
                    )),
                }
            }
            Expr::Extract(a, hi, lo) => {
                let (ta, tya) = self.emit(a, None)?;
                match tya {
                    LeanTy::BitVec(_) => Ok((
                        format!("(BitVec.extractLsb' {lo} {} {ta})", hi - lo + 1),
                        LeanTy::BitVec(hi - lo + 1),
                    )),
                    other => Err(format!(
                        "vcgen: extract [{hi}:{lo}] on {} abstraction: width change not modeled (named refusal)",
                        other.lean_name()
                    )),
                }
            }
            Expr::Concat(a, b) => {
                let (ta, tya) = self.emit(a, None)?;
                let (tb, tyb) = self.emit(b, None)?;
                match (&tya, &tyb) {
                    (LeanTy::BitVec(x), LeanTy::BitVec(y)) => Ok((
                        format!("(BitVec.append {ta} {tb})"),
                        LeanTy::BitVec(x + y),
                    )),
                    _ => Err(format!(
                        "vcgen: concat on {}/{} abstraction: width change not modeled (named refusal)",
                        tya.lean_name(),
                        tyb.lean_name()
                    )),
                }
            }
            Expr::Forall(binders, body) | Expr::Exists(binders, body) => {
                let mut locals = self.locals.clone();
                let mut binder_text = Vec::new();
                for (name, sort) in binders {
                    let ty = sort_lean_ty(*sort);
                    binder_text.push(format!("({name} : {})", ty.lean_name()));
                    locals.insert(
                        name.clone(),
                        LeafBinding {
                            term: name.clone(),
                            ty,
                        },
                    );
                }
                let inner = Emitter {
                    cfg: self.cfg,
                    locals,
                };
                let symbol = if matches!(e, Expr::Forall(..)) {
                    "\u{2200}"
                } else {
                    "\u{2203}"
                };
                Ok((
                    format!(
                        "({symbol} {}, {})",
                        binder_text.join(" "),
                        inner.prop(body)?
                    ),
                    LeanTy::Prop,
                ))
            }
            Expr::DataApp(name, args, sort) => {
                // Constructor / selector / tester of a spec
                // datatype declared on the config.
                if let Some(ctor) = name
                    .strip_prefix("(_ is ")
                    .and_then(|r| r.strip_suffix(')'))
                {
                    if args.len() != 1 {
                        return Err(format!(
                            "vcgen: datatype tester `{name}` arity {} (named refusal)",
                            args.len()
                        ));
                    }
                    let (ta, _) = self.emit(&args[0], None)?;
                    let dt = self
                        .cfg
                        .datatypes
                        .iter()
                        .find(|d| d.ctors.iter().any(|(c, _)| c == ctor))
                        .ok_or_else(|| {
                            format!(
                                "vcgen: datatype constructor `{ctor}` not declared on VcConfig (named refusal; add cfg.datatype(..))"
                            )
                        })?;
                    let pats: Vec<&str> = dt
                        .ctors
                        .iter()
                        .find(|(c, _)| c == ctor)
                        .map(|(_, f)| f.iter().map(|_| "_").collect())
                        .unwrap_or_default();
                    let pat = if pats.is_empty() {
                        ctor.to_string()
                    } else {
                        format!("{ctor} {}", pats.join(" "))
                    };
                    return Ok((
                        format!("(match {ta} with | {pat} => true | _ => false)"),
                        LeanTy::Bool,
                    ));
                }
                for dt in &self.cfg.datatypes {
                    if let Some((_, fields)) = dt.ctors.iter().find(|(c, _)| c == name) {
                        if args.len() != fields.len() {
                            return Err(format!(
                                "vcgen: constructor `{name}` arity {} vs {} (named refusal)",
                                args.len(),
                                fields.len()
                            ));
                        }
                        let mut parts = vec![name.clone()];
                        for (arg, (_, fsort)) in args.iter().zip(fields.iter()) {
                            let (ta, _) = self.emit(arg, Some(sort_lean_ty(*fsort)))?;
                            parts.push(ta);
                        }
                        return Ok((
                            format!("({})", parts.join(" ")),
                            LeanTy::Custom(dt.name.to_string()),
                        ));
                    }
                    for (_, fields) in &dt.ctors {
                        if let Some((_, fsort)) = fields.iter().find(|(sel, _)| sel == name) {
                            if args.len() != 1 {
                                return Err(format!(
                                    "vcgen: selector `{name}` arity {} (named refusal)",
                                    args.len()
                                ));
                            }
                            let (ta, _) = self.emit(&args[0], None)?;
                            return Ok((format!("({name} {ta})"), sort_lean_ty(*fsort)));
                        }
                    }
                }
                Err(format!(
                    "vcgen: datatype application `{name}` (sort {sort:?}) not declared on VcConfig (named refusal; add cfg.datatype(..))"
                ))
            }
            Expr::App(name, args, _sort) => {
                if let Some(qualified) = crate::leanspec::lean_spec_qualified(name) {
                    let binding = self.cfg.lean_specs.get(&qualified).ok_or_else(|| {
                        format!(
                            "vcgen: lean spec `{qualified}` has no census-validated \
                             binding in VcConfig (named refusal)"
                        )
                    })?;
                    if binding.param_tys.len() != args.len() {
                        return Err(format!(
                            "vcgen: lean spec `{qualified}` arity {} vs binding {} \
                             (named refusal)",
                            args.len(),
                            binding.param_tys.len()
                        ));
                    }
                    let mut parts = vec![qualified.clone()];
                    for (i, arg) in args.iter().enumerate() {
                        let exp = binding.param_tys[i].clone();
                        let (text, ty) = self.emit(arg, Some(exp.clone()))?;
                        if ty != exp {
                            return Err(format!(
                                "vcgen: lean spec `{qualified}` argument {i} type {} \
                                 vs binding {} (named refusal)",
                                ty.lean_name(),
                                exp.lean_name()
                            ));
                        }
                        parts.push(text);
                    }
                    return Ok((format!("({})", parts.join(" ")), binding.return_ty.clone()));
                }
                let spec = self.lookup_spec(name).ok_or_else(|| {
                    format!(
                        "vcgen: spec application `{name}` has no Lean spec binding (named refusal)"
                    )
                })?;
                if !spec.param_tys.is_empty() && spec.param_tys.len() != args.len() {
                    return Err(format!(
                        "vcgen: spec `{name}` arity {} vs binding {} (named refusal)",
                        args.len(),
                        spec.param_tys.len()
                    ));
                }
                let mut parts = vec![spec.lean_name.clone()];
                for (i, arg) in args.iter().enumerate() {
                    let exp = spec.param_tys.get(i).cloned();
                    let (text, ty) = self.emit(arg, exp.clone())?;
                    if let Some(exp) = exp {
                        if ty != exp {
                            return Err(format!(
                                "vcgen: spec `{name}` argument {i} type {} vs binding {} (named refusal)",
                                ty.lean_name(),
                                exp.lean_name()
                            ));
                        }
                    }
                    parts.push(text);
                }
                Ok((format!("({})", parts.join(" ")), spec.return_ty.clone()))
            }
        }
    }

    fn emit_eq(&self, a: &Expr, b: &Expr) -> Result<(String, LeanTy), String> {
        // Bool literal against Prop spec: `spec = true` shape
        // collapses to the proposition itself.
        for (x, y) in [(a, b), (b, a)] {
            if let Expr::Bool(lit) = y {
                let (tx, tyx) = self.emit(x, Some(LeanTy::Prop))?;
                if tyx == LeanTy::Prop {
                    return Ok((if *lit { tx } else { format!("(¬ {tx})") }, LeanTy::Prop));
                }
            }
        }
        let (ta, tya) = self.emit(a, None)?;
        let (tb, tyb) = self.emit(b, Some(tya.clone()))?;
        // Bool leaf equality against a proposition
        // (ok == (count > 0) readiness contracts):
        // the Lean form is the iff between bool = true and
        // the proposition, never a type-mismatch refusal
        // for this shape and never a silent coercion.
        match (&tya, &tyb) {
            (LeanTy::Bool, LeanTy::Prop) => {
                return Ok((format!("(({ta} = true) ↔ {tb})"), LeanTy::Prop));
            }
            (LeanTy::Prop, LeanTy::Bool) => {
                return Ok((format!("({ta} ↔ ({tb} = true))"), LeanTy::Prop));
            }
            _ => {}
        }
        if tya != tyb {
            let (ta, tya) = self.emit(a, Some(tyb.clone()))?;
            if tya != tyb {
                return Err(format!(
                    "vcgen: equality type mismatch {} vs {} (named refusal)",
                    tya.lean_name(),
                    tyb.lean_name()
                ));
            }
            return Ok((format!("({ta} = {tb})"), LeanTy::Prop));
        }
        if tya == LeanTy::Prop {
            return Err("vcgen: equality of propositions (named refusal)".into());
        }
        Ok((format!("({ta} = {tb})"), LeanTy::Prop))
    }

    fn emit_bin(
        &self,
        op: &str,
        a: &Expr,
        b: &Expr,
        expected: Option<LeanTy>,
    ) -> Result<(String, LeanTy), String> {
        let (ta, tya) = self.emit(a, expected)?;
        let (tb, tyb) = self.emit(b, Some(tya.clone()))?;
        let (ta, tb, ty) = if tya != tyb {
            let (ta, tya) = self.emit(a, Some(tyb.clone()))?;
            if tya != tyb {
                return Err(format!(
                    "vcgen: `{op}` operand type mismatch {} vs {} (named refusal)",
                    tya.lean_name(),
                    tyb.lean_name()
                ));
            }
            (ta, tb, tya)
        } else {
            (ta, tb, tya)
        };
        let infix = |sym: &str| Ok((format!("({ta} {sym} {tb})"), ty.clone()));
        match (&ty, op) {
            (_, "bvadd" | "+") => infix("+"),
            (_, "bvsub" | "-") => infix("-"),
            (_, "bvmul" | "*") => infix("*"),
            (LeanTy::Nat, "bvand") => infix("&&&"),
            (LeanTy::Nat, "bvor") => infix("|||"),
            (LeanTy::Nat, "bvxor") => infix("^^^"),
            (LeanTy::Nat, "bvshl") => infix("<<<"),
            (LeanTy::Nat, "bvlshr") => infix(">>>"),
            (LeanTy::Nat, "bvudiv") => infix("/"),
            (LeanTy::Nat, "bvurem") => infix("%"),
            (LeanTy::Int, "div") => Ok((format!("(Int.ediv {ta} {tb})"), LeanTy::Int)),
            (LeanTy::Int, "mod") => Ok((format!("(Int.emod {ta} {tb})"), LeanTy::Int)),
            (LeanTy::BitVec(_), "bvand") => infix("&&&"),
            (LeanTy::BitVec(_), "bvor") => infix("|||"),
            (LeanTy::BitVec(_), "bvxor") => infix("^^^"),
            (LeanTy::BitVec(_), "bvshl") => {
                Ok((format!("(BitVec.shiftLeft {ta} {tb}.toNat)"), ty.clone()))
            }
            (LeanTy::BitVec(_), "bvlshr") => {
                Ok((format!("(BitVec.ushiftRight {ta} {tb}.toNat)"), ty.clone()))
            }
            (LeanTy::BitVec(_), "bvashr") => {
                Ok((format!("(BitVec.sshiftRight {ta} {tb}.toNat)"), ty.clone()))
            }
            (LeanTy::BitVec(_), "bvudiv") => Ok((format!("(BitVec.udiv {ta} {tb})"), ty.clone())),
            (LeanTy::BitVec(_), "bvurem") => Ok((format!("(BitVec.umod {ta} {tb})"), ty.clone())),
            (LeanTy::BitVec(_), "bvsdiv") => Ok((format!("(BitVec.sdiv {ta} {tb})"), ty.clone())),
            (LeanTy::BitVec(_), "bvsrem") => Ok((format!("(BitVec.srem {ta} {tb})"), ty.clone())),
            _ => Err(format!(
                "vcgen: `{op}` on {} abstraction (named refusal)",
                ty.lean_name()
            )),
        }
    }

    fn emit_cmp(&self, op: &str, a: &Expr, b: &Expr) -> Result<(String, LeanTy), String> {
        let (ta, tya) = self.emit(a, None)?;
        let (tb, tyb) = self.emit(b, Some(tya.clone()))?;
        let (ta, tb, ty) = if tya != tyb {
            let (ta, tya) = self.emit(a, Some(tyb.clone()))?;
            if tya != tyb {
                return Err(format!(
                    "vcgen: `{op}` operand type mismatch {} vs {} (named refusal)",
                    tya.lean_name(),
                    tyb.lean_name()
                ));
            }
            (ta, tb, tya)
        } else {
            (ta, tb, tya)
        };
        let signed = matches!(op, "bvslt" | "bvsle" | "bvsgt" | "bvsge");
        if signed && ty == LeanTy::Nat {
            return Err(format!(
                "vcgen: signed comparison `{op}` on Nat abstraction (named refusal)"
            ));
        }
        if let LeanTy::BitVec(_) = ty {
            if signed {
                let f = match op {
                    "bvslt" => "BitVec.slt",
                    "bvsle" => "BitVec.sle",
                    "bvsgt" => "BitVec.sgt",
                    _ => "BitVec.sge",
                };
                return Ok((format!("({f} {ta} {tb} = true)"), LeanTy::Prop));
            }
            let f = match op {
                "bvult" => "BitVec.ult",
                "bvule" => "BitVec.ule",
                "bvugt" => "BitVec.ugt",
                "bvuge" => "BitVec.uge",
                _ => return Err(format!("vcgen: comparison `{op}` (named refusal)")),
            };
            return Ok((format!("({f} {ta} {tb} = true)"), LeanTy::Prop));
        }
        let sym = match op {
            "bvult" | "bvslt" | "<" => "<",
            "bvule" | "bvsle" | "<=" => "≤",
            "bvugt" | "bvsgt" | ">" => ">",
            "bvuge" | "bvsge" | ">=" => "≥",
            _ => return Err(format!("vcgen: comparison `{op}` (named refusal)")),
        };
        Ok((format!("({ta} {sym} {tb})"), LeanTy::Prop))
    }
}

/// Translate one contract predicate expression to a Lean
/// proposition under `cfg`'s bindings.
pub fn expr_to_lean(e: &Expr, cfg: &VcConfig) -> Result<String, String> {
    Emitter {
        cfg,
        locals: BTreeMap::new(),
    }
    .prop(e)
}

/// Generate a Lean spec definition from a Tier 2 `FunDef`,
/// so the spec referenced by name in a VC is the same
/// formal object the SMT side emits as `define-fun`.
/// `param_tys` gives the semantics abstraction per
/// parameter; `return_ty` the result class.
pub fn spec_def_to_lean(
    def: &FunDef,
    lean_name: &str,
    param_tys: &[LeanTy],
    return_ty: LeanTy,
    cfg: &VcConfig,
) -> Result<String, String> {
    if def.recursive {
        return Err(format!(
            "vcgen: recursive spec `{}` has no generated Lean definition (named refusal; reference a hand-written Lean definition via lean_spec(..), SMT side discharges via define-fun-rec/define-funs-rec)",
            def.name
        ));
    }
    if param_tys.len() != def.params.len() {
        return Err(format!(
            "vcgen: spec `{}` arity {} vs param types {} (named refusal)",
            def.name,
            def.params.len(),
            param_tys.len()
        ));
    }
    let mut locals = BTreeMap::new();
    let mut binders = Vec::new();
    for ((pname, _sort), ty) in def.params.iter().zip(param_tys) {
        // Parameter names in FunDef bodies are the source
        // parameter names; bind them to themselves.
        locals.insert(pname.clone(), LeafBinding::new(pname.clone(), ty.clone()));
        binders.push(format!("({pname} : {})", ty.lean_name()));
    }
    let mut cfg_owned = cfg.clone();
    for dt in &def.datatypes {
        if !cfg_owned.datatypes.iter().any(|d| d.name == dt.name) {
            cfg_owned.datatypes.push(dt.clone());
        }
    }
    let em = Emitter {
        cfg: &cfg_owned,
        locals,
    };
    let body = match return_ty {
        LeanTy::Prop => em.prop(&def.body)?,
        _ => {
            let (text, ty) = em.emit(&def.body, Some(return_ty.clone()))?;
            if ty != return_ty {
                return Err(format!(
                    "vcgen: spec `{}` body type {} vs return {} (named refusal)",
                    def.name,
                    ty.lean_name(),
                    return_ty.lean_name()
                ));
            }
            text
        }
    };
    let decls: String = def
        .datatypes
        .iter()
        .filter(|dt| !cfg.datatypes.iter().any(|d| d.name == dt.name))
        .map(datatype_to_lean)
        .collect::<Vec<_>>()
        .join("\n");
    let def_text = format!(
        "def {lean_name} {} : {} :=\n  {body}",
        binders.join(" "),
        return_ty.lean_name()
    );
    Ok(if decls.is_empty() {
        def_text
    } else {
        format!("{decls}\n{def_text}")
    })
}

fn conjunct_lean(parts: &[Expr], cfg: &VcConfig) -> Result<String, String> {
    if parts.is_empty() {
        return Ok("True".into());
    }
    let texts: Result<Vec<String>, String> = parts.iter().map(|c| expr_to_lean(c, cfg)).collect();
    Ok(format!("({})", texts?.join(" ∧ ")))
}

fn collect_lean_specs(e: &Expr, cfg: &VcConfig, out: &mut Vec<String>) -> Result<(), String> {
    match e {
        Expr::App(name, args, _) => {
            if let Some(qualified) = crate::leanspec::lean_spec_qualified(name) {
                let binding = cfg.lean_specs.get(&qualified).ok_or_else(|| {
                    format!(
                        "vcgen: lean spec `{qualified}` has no census-validated \
                         binding in VcConfig (named refusal)"
                    )
                })?;
                if !out.contains(&binding.identity) {
                    out.push(binding.identity.clone());
                }
            }
            for a in args {
                collect_lean_specs(a, cfg, out)?;
            }
            Ok(())
        }
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, _, _) => collect_lean_specs(a, cfg, out),
        Expr::And(v) | Expr::Or(v) => {
            for c in v {
                collect_lean_specs(c, cfg, out)?;
            }
            Ok(())
        }
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => {
            collect_lean_specs(a, cfg, out)?;
            collect_lean_specs(b, cfg, out)
        }
        Expr::Ite(c, a, b) => {
            collect_lean_specs(c, cfg, out)?;
            collect_lean_specs(a, cfg, out)?;
            collect_lean_specs(b, cfg, out)
        }
        Expr::Forall(_, body) | Expr::Exists(_, body) => collect_lean_specs(body, cfg, out),
        Expr::DataApp(_, args, _) => {
            for a in args {
                collect_lean_specs(a, cfg, out)?;
            }
            Ok(())
        }
        Expr::Bool(_) | Expr::Bv(_, _) | Expr::Var(_, _) => Ok(()),
    }
}

/// Generate the VC for one contract under `cfg`, with the
/// composition projection. Refuses by name: axiom
/// contracts (assumed, not discharged), action-only
/// totality markers, non-callee kinds, and any construct
/// [`expr_to_lean`] refuses.
pub fn generate_vc(contract: &Contract, cfg: &VcConfig) -> Result<GeneratedVc, String> {
    if contract.kind != "callee" || !contract.has_contract_predicate {
        return Err(format!(
            "vcgen: contract {} kind `{}` has no callee VC (named refusal)",
            contract.name(),
            contract.kind
        ));
    }
    if let Some(ax) = &contract.axiom {
        return Err(format!(
            "vcgen: contract {} is #[axiom] `{ax}`: assumed, no VC generated (named refusal)",
            contract.name()
        ));
    }
    let mut cfg_owned = cfg.clone();
    for dt in &contract.datatypes {
        if !cfg_owned.datatypes.iter().any(|d| d.name == dt.name) {
            cfg_owned.datatypes.push(dt.clone());
        }
    }
    let cfg = &cfg_owned;
    let requires_lean = expr_to_lean(&contract.requires, cfg)?;
    let ensures_lean = expr_to_lean(&contract.ensures, cfg)?;

    // Composition projection, mirroring contract_at_site.
    let mut caller_req = Vec::new();
    let mut residue = Vec::new();
    for c in conjuncts(&contract.requires) {
        if mentions_state(&c) {
            if mentions_ghost(&c, &contract.ghost_leaves) {
                residue.push(format!("ghost-private requires: {c}"));
            } else {
                residue.push(format!("{c}"));
            }
        } else {
            caller_req.push(c);
        }
    }
    for g in &contract.requires_div_guards {
        if mentions_state(g) {
            let kind = if mentions_ghost(g, &contract.ghost_leaves) {
                "ghost-private division guard"
            } else {
                "division guard"
            };
            residue.push(format!("{kind}: {g}"));
        } else {
            caller_req.push(g.clone());
        }
    }
    let mut caller_ens = Vec::new();
    let mut dropped = Vec::new();
    for c in conjuncts(&contract.ensures) {
        if mentions_state(&c) {
            if mentions_ghost(&c, &contract.ghost_leaves) {
                dropped.push(format!("ghost-private ensures: {c}"));
            } else {
                dropped.push(format!("{c}"));
            }
        } else {
            caller_ens.push(c);
        }
    }

    // VC statement: I ∧ R ∧ called ∧ step = post ⇒ E.
    let mut hyps: Vec<String> = Vec::new();
    if let Some(inv) = &cfg.invariant {
        hyps.push(format!("({inv})"));
    }
    hyps.push(requires_lean.clone());
    hyps.push(format!("({})", cfg.called));
    if let Some(step_eq) = &cfg.step_eq {
        hyps.push(format!("({step_eq})"));
    }
    let conclusion = match &cfg.tick_invariant {
        Some(tick) => format!("({ensures_lean} ∧ ({tick}))"),
        None => ensures_lean.clone(),
    };
    let statement = format!("{} → {conclusion}", hyps.join(" → "));
    let datatype_decls: String = cfg
        .datatypes
        .iter()
        .map(datatype_to_lean)
        .collect::<Vec<_>>()
        .join("\n");
    let lean = match cfg.form {
        VcForm::PropDef => format!("def {} {} : Prop :=\n  {statement}", cfg.name, cfg.binders),
        VcForm::Theorem => {
            let proof = cfg.proof.as_deref().ok_or_else(|| {
                format!(
                    "vcgen: VC `{}` theorem form without proof script (named refusal)",
                    cfg.name
                )
            })?;
            format!(
                "theorem {} {} :\n    {statement} := by\n{}",
                cfg.name, cfg.binders, proof
            )
        }
    };

    let lean = if datatype_decls.is_empty() {
        lean
    } else {
        format!("{datatype_decls}\n{lean}")
    };
    let mut lean_specs_used: Vec<String> = Vec::new();
    for e in [&contract.requires, &contract.ensures] {
        collect_lean_specs(e, cfg, &mut lean_specs_used)?;
    }
    Ok(GeneratedVc {
        lean,
        requires_lean,
        ensures_lean,
        caller_requires_lean: conjunct_lean(&caller_req, cfg)?,
        requires_residue: residue,
        caller_ensures_lean: conjunct_lean(&caller_ens, cfg)?,
        ensures_dropped: dropped,
        lean_specs_used,
    })
}
