//! Ground theory step checking for proof certificates:
//! decide whether premise clauses entail a conclusion
//! clause over Int (linear arithmetic), arrays,
//! datatypes, floating point (classification/comparison/
//! equality over bit patterns), equality with
//! uninterpreted functions, and quantified formulas
//! (instantiation + skolem witnesses), independently of
//! the solver that produced the proof.
//!
//! Method: lazy SMT. The entailment (premises true,
//! conclusion false) is Tseitin-encoded over theory
//! atoms and decided by the in-tree CDCL solver; each
//! propositional model is checked by a theory oracle
//! (congruence closure with datatype/array/Bool
//! propagation and branching, an exact rational simplex
//! with integer branching for linear Int arithmetic, and
//! FP bit-pattern circuits bit-blasted to CNF). A theory
//! conflict adds a blocking clause and the loop repeats.
//!
//! Soundness discipline mirrors the BV checker:
//! `Ok(true)` only when the entailment is proven,
//! `Ok(false)` only when a genuine counterexample model
//! exists in a fragment the oracle decides completely,
//! and `Err(reason)` -- unchecked, named -- when the
//! step is abstracted (nonlinear Int monomials, FP
//! arithmetic, BV arithmetic mixed with other theories,
//! Real/String arithmetic, undeclared names, recursive
//! definitions), over a cap, or otherwise outside the
//! decided fragment. Abstraction can still prove a step
//! (an abstract UNSAT is a real UNSAT); it can never
//! fail one.

use crate::cert::{
    cdcl_solve_model, normalize, parse_sexprs, subst_atom, Blaster, DeclSort, Sexpr,
};
use std::collections::{BTreeMap, BTreeSet};

// ---------- declarations ----------

#[derive(Clone, Debug)]
struct CtorDecl {
    name: String,
    fields: Vec<(String, Sexpr)>,
}

#[derive(Clone, Debug)]
struct DatatypeDecl {
    name: String,
    params: Vec<String>,
    ctors: Vec<CtorDecl>,
}

#[derive(Clone, Debug)]
struct DefineDecl {
    params: Vec<(String, Sexpr)>,
    ret: Sexpr,
    body: Sexpr,
    recursive: bool,
}

/// Declarations a theory step may reference: variables,
/// uninterpreted functions, datatypes, and definitions,
/// parsed from the query text (proof-local declarations
/// are added as the checker walks the proof).
#[derive(Clone, Default)]
pub(crate) struct TheoryDecls {
    vars: BTreeMap<String, Sexpr>,
    funs: BTreeMap<String, (Vec<Sexpr>, Sexpr)>,
    datatypes: Vec<DatatypeDecl>,
    defines: BTreeMap<String, DefineDecl>,
}

impl TheoryDecls {
    pub(crate) fn from_query_text(text: &str) -> TheoryDecls {
        let mut decls = TheoryDecls::default();
        if let Ok(forms) = parse_sexprs(text) {
            for form in &forms {
                decls.add_form(form);
            }
        }
        decls
    }

    pub(crate) fn add_var(&mut self, name: &str, sort: Sexpr) {
        self.vars.entry(name.to_string()).or_insert(sort);
    }

    pub(crate) fn add_form(&mut self, form: &Sexpr) {
        let items = form.items();
        match form.head() {
            Some("declare-const") if items.len() == 3 => {
                if let Some(name) = items[1].atom() {
                    self.vars.insert(name.to_string(), items[2].clone());
                }
            }
            Some("declare-fun") if items.len() == 4 => {
                if let Some(name) = items[1].atom() {
                    let params: Vec<Sexpr> = items[2].items().to_vec();
                    if params.is_empty() {
                        self.vars.insert(name.to_string(), items[3].clone());
                    } else {
                        self.funs
                            .insert(name.to_string(), (params, items[3].clone()));
                    }
                }
            }
            Some("declare-datatype") if items.len() == 3 => {
                if let Some(name) = items[1].atom() {
                    let (params, ctors) = parse_ctor_list(&items[2]);
                    self.datatypes.push(DatatypeDecl {
                        name: name.to_string(),
                        params,
                        ctors,
                    });
                }
            }
            Some("declare-datatypes") if items.len() == 3 => {
                // ((Name arity) ...) (((ctor ...) ...) ...)
                let names = items[1].items();
                let bodies = items[2].items();
                for (name_form, body) in names.iter().zip(bodies.iter()) {
                    let name = match name_form.items().first().and_then(|e| e.atom()) {
                        Some(n) => n.to_string(),
                        None => continue,
                    };
                    let (params, ctors) = parse_ctor_list(body);
                    self.datatypes.push(DatatypeDecl {
                        name,
                        params,
                        ctors,
                    });
                }
            }
            Some("define-fun") | Some("define-fun-rec") if items.len() == 5 => {
                if let Some(name) = items[1].atom() {
                    let params = parse_binders(&items[2]);
                    self.defines.insert(
                        name.to_string(),
                        DefineDecl {
                            params,
                            ret: items[3].clone(),
                            body: items[4].clone(),
                            recursive: form.head() == Some("define-fun-rec"),
                        },
                    );
                }
            }
            Some("define-funs-rec") if items.len() == 3 => {
                // ((name (params) ret) ...) (body ...)
                let sigs = items[1].items();
                let bodies = items[2].items();
                for (sig, body) in sigs.iter().zip(bodies.iter()) {
                    let parts = sig.items();
                    if parts.len() == 3 {
                        if let Some(name) = parts[0].atom() {
                            self.defines.insert(
                                name.to_string(),
                                DefineDecl {
                                    params: parse_binders(&parts[1]),
                                    ret: parts[2].clone(),
                                    body: body.clone(),
                                    recursive: true,
                                },
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn datatype(&self, name: &str) -> Option<&DatatypeDecl> {
        self.datatypes.iter().find(|d| d.name == name)
    }

    /// Datatypes declaring a constructor of this name.
    fn ctor_owners(&self, ctor: &str) -> Vec<&DatatypeDecl> {
        self.datatypes
            .iter()
            .filter(|d| d.ctors.iter().any(|c| c.name == ctor))
            .collect()
    }

    /// (datatype, ctor, field index) for a selector name.
    fn selector_owners(&self, sel: &str) -> Vec<(&DatatypeDecl, &CtorDecl, usize)> {
        let mut out = Vec::new();
        for dt in &self.datatypes {
            for ctor in &dt.ctors {
                for (i, (field, _)) in ctor.fields.iter().enumerate() {
                    if field == sel {
                        out.push((dt, ctor, i));
                    }
                }
            }
        }
        out
    }
}

/// Parse a constructor list, with optional `(par (T ...)
/// (...))` wrapper for parametric datatypes.
fn parse_ctor_list(body: &Sexpr) -> (Vec<String>, Vec<CtorDecl>) {
    let (params, list) = if body.head() == Some("par") && body.items().len() == 3 {
        let params: Vec<String> = body.items()[1]
            .items()
            .iter()
            .filter_map(|e| e.atom().map(str::to_string))
            .collect();
        (params, body.items()[2].items().to_vec())
    } else {
        (Vec::new(), body.items().to_vec())
    };
    let mut ctors = Vec::new();
    for ctor_form in &list {
        let parts = ctor_form.items();
        let Some(name) = parts.first().and_then(|e| e.atom()) else {
            continue;
        };
        let mut fields = Vec::new();
        for field in &parts[1..] {
            let fp = field.items();
            if fp.len() == 2 {
                if let Some(fname) = fp[0].atom() {
                    fields.push((fname.to_string(), fp[1].clone()));
                }
            }
        }
        ctors.push(CtorDecl {
            name: name.to_string(),
            fields,
        });
    }
    (params, ctors)
}

fn parse_binders(form: &Sexpr) -> Vec<(String, Sexpr)> {
    form.items()
        .iter()
        .filter_map(|b| {
            let parts = b.items();
            if parts.len() == 2 {
                parts[0]
                    .atom()
                    .map(|name| (name.to_string(), parts[1].clone()))
            } else {
                None
            }
        })
        .collect()
}

// ---------- sorts ----------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Sort {
    Bool,
    Int,
    Bv(usize),
    Fp(usize, usize),
    Array(Box<Sort>, Box<Sort>),
    Data(String, Vec<Sort>),
    RoundingMode,
    Other(String),
}

fn parse_sort(e: &Sexpr, subst: &BTreeMap<String, Sort>) -> Sort {
    match e {
        Sexpr::Atom(a) => match a.as_str() {
            "Bool" => Sort::Bool,
            "Int" => Sort::Int,
            "RoundingMode" => Sort::RoundingMode,
            _ => subst
                .get(a)
                .cloned()
                .unwrap_or_else(|| Sort::Data(a.clone(), Vec::new())),
        },
        Sexpr::List(items) => {
            if items.len() == 3 && items[0].is_atom("_") && items[1].is_atom("BitVec") {
                if let Some(w) = items[2].atom().and_then(|t| t.parse::<usize>().ok()) {
                    return Sort::Bv(w);
                }
            }
            if items.len() == 4 && items[0].is_atom("_") && items[1].is_atom("FloatingPoint") {
                let eb = items[2].atom().and_then(|t| t.parse::<usize>().ok());
                let sb = items[3].atom().and_then(|t| t.parse::<usize>().ok());
                if let (Some(eb), Some(sb)) = (eb, sb) {
                    return Sort::Fp(eb, sb);
                }
            }
            if items.len() == 3 && items[0].is_atom("Array") {
                return Sort::Array(
                    Box::new(parse_sort(&items[1], subst)),
                    Box::new(parse_sort(&items[2], subst)),
                );
            }
            if let Some(name) = items.first().and_then(|e| e.atom()) {
                let args: Vec<Sort> = items[1..].iter().map(|a| parse_sort(a, subst)).collect();
                return Sort::Data(name.to_string(), args);
            }
            Sort::Other(e.print())
        }
    }
}

fn is_numeral(a: &str) -> bool {
    // SMT-LIB numerals are unsigned, but solver proofs
    // also spell negative constants as `-3` atoms.
    let digits = a.strip_prefix('-').unwrap_or(a);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn numeral_value(a: &str) -> Option<i128> {
    a.parse::<i128>().ok()
}

const ROUNDING_MODES: &[&str] = &[
    "roundNearestTiesToEven",
    "roundNearestTiesToAway",
    "roundTowardPositive",
    "roundTowardNegative",
    "roundTowardZero",
    "RNE",
    "RNA",
    "RTP",
    "RTN",
    "RTZ",
];

/// Best-effort sort of a ground term. `None` when the
/// sort cannot be determined from declarations and
/// operator shapes (undeclared names, ambiguous
/// overloads); callers treat that as abstraction, never
/// as a guess that could fail a step.
fn sort_of(e: &Sexpr, decls: &TheoryDecls) -> Option<Sort> {
    let empty = BTreeMap::new();
    match e {
        Sexpr::Atom(a) => match a.as_str() {
            "true" | "false" => Some(Sort::Bool),
            _ if is_numeral(a) => Some(Sort::Int),
            _ if a.starts_with("#b") && a.len() > 2 => Some(Sort::Bv(a.len() - 2)),
            _ if a.starts_with("#x") && a.len() > 2 => Some(Sort::Bv((a.len() - 2) * 4)),
            _ if ROUNDING_MODES.contains(&a.as_str()) => Some(Sort::RoundingMode),
            _ => {
                if let Some(sort) = decls.vars.get(a) {
                    return Some(parse_sort(sort, &empty));
                }
                if let Some(def) = decls.defines.get(a) {
                    if def.params.is_empty() {
                        return Some(parse_sort(&def.ret, &empty));
                    }
                }
                let owners = decls.ctor_owners(a);
                if owners.len() == 1 {
                    let dt = owners[0];
                    if dt.params.is_empty() {
                        return Some(Sort::Data(dt.name.clone(), Vec::new()));
                    }
                }
                None
            }
        },
        Sexpr::List(items) => {
            // ((_ is ctor) x), ((_ extract hi lo) x),
            // ((_ to_fp eb sb) ...), ((_ bitOf i) x), ...
            if items.len() >= 2 && items[0].head() == Some("_") {
                let op = items[0].items().get(1).and_then(|e| e.atom()).unwrap_or("");
                return match op {
                    "is" | "bitOf" => Some(Sort::Bool),
                    "extract" => {
                        let hi = items[0].items().get(2)?.atom()?.parse::<usize>().ok()?;
                        let lo = items[0].items().get(3)?.atom()?.parse::<usize>().ok()?;
                        if hi >= lo {
                            Some(Sort::Bv(hi - lo + 1))
                        } else {
                            None
                        }
                    }
                    "zero_extend" | "sign_extend" => {
                        let n = items[0].items().get(2)?.atom()?.parse::<usize>().ok()?;
                        match sort_of(&items[1], decls)? {
                            Sort::Bv(w) => Some(Sort::Bv(w + n)),
                            _ => None,
                        }
                    }
                    "repeat" => {
                        let n = items[0].items().get(2)?.atom()?.parse::<usize>().ok()?;
                        match sort_of(&items[1], decls)? {
                            Sort::Bv(w) => Some(Sort::Bv(w * n)),
                            _ => None,
                        }
                    }
                    "rotate_left" | "rotate_right" => sort_of(&items[1], decls),
                    "to_fp" => {
                        let eb = items[0].items().get(2)?.atom()?.parse::<usize>().ok()?;
                        let sb = items[0].items().get(3)?.atom()?.parse::<usize>().ok()?;
                        Some(Sort::Fp(eb, sb))
                    }
                    "to_fp_unsigned" => {
                        let eb = items[0].items().get(2)?.atom()?.parse::<usize>().ok()?;
                        let sb = items[0].items().get(3)?.atom()?.parse::<usize>().ok()?;
                        Some(Sort::Fp(eb, sb))
                    }
                    _ => None,
                };
            }
            // ((as const (Array I E)) v)
            if items.len() == 2 && items[0].head() == Some("as") {
                let parts = items[0].items();
                if parts.len() == 3 && parts[1].is_atom("const") {
                    return Some(parse_sort(&parts[2], &empty));
                }
            }
            // (_ +zero eb sb) and friends; (fp s e f)
            if items.len() == 4 && items[0].is_atom("_") {
                let eb = items[2].atom().and_then(|t| t.parse::<usize>().ok());
                let sb = items[3].atom().and_then(|t| t.parse::<usize>().ok());
                if let (Some(eb), Some(sb)) = (eb, sb) {
                    return Some(Sort::Fp(eb, sb));
                }
            }
            if items.len() == 4 && items[0].is_atom("fp") {
                let exp = items[2].atom()?;
                let frac = items[3].atom()?;
                let eb = exp.strip_prefix("#b")?.len();
                let sb = frac.strip_prefix("#b")?.len() + 1;
                return Some(Sort::Fp(eb, sb));
            }
            let head = e.head()?;
            let args = &items[1..];
            match head {
                "and" | "or" | "not" | "=>" | "xor" | "=" | "distinct" | "<" | "<=" | ">"
                | ">=" | "bvult" | "bvule" | "bvugt" | "bvuge" | "bvslt" | "bvsle" | "bvsgt"
                | "bvsge" | "forall" | "exists" => Some(Sort::Bool),
                "+" | "-" | "*" | "div" | "mod" | "abs" | "bv2nat" => Some(Sort::Int),
                "select" if args.len() == 2 => match sort_of(&args[0], decls)? {
                    Sort::Array(_, elem) => Some(*elem),
                    _ => None,
                },
                "store" if args.len() == 3 => sort_of(&args[0], decls),
                "ite" if args.len() == 3 => {
                    sort_of(&args[1], decls).or_else(|| sort_of(&args[2], decls))
                }
                "concat" if args.len() == 2 => {
                    match (sort_of(&args[0], decls)?, sort_of(&args[1], decls)?) {
                        (Sort::Bv(a), Sort::Bv(b)) => Some(Sort::Bv(a + b)),
                        _ => None,
                    }
                }
                "int2bv" => None,
                _ if head.starts_with("fp.is")
                    || matches!(head, "fp.eq" | "fp.lt" | "fp.leq" | "fp.gt" | "fp.geq") =>
                {
                    Some(Sort::Bool)
                }
                "fp.abs" | "fp.neg" | "fp.add" | "fp.sub" | "fp.mul" | "fp.div" | "fp.fma"
                | "fp.sqrt" | "fp.rem" | "fp.roundToIntegral" | "fp.min" | "fp.max" => {
                    // The FP operand: last argument for
                    // rounding-mode forms, first otherwise.
                    args.iter()
                        .filter_map(|a| sort_of(a, decls))
                        .find(|s| matches!(s, Sort::Fp(_, _)))
                }
                "fp.to_ieee_bv" if args.len() == 1 => match sort_of(&args[0], decls)? {
                    Sort::Fp(eb, sb) => Some(Sort::Bv(eb + sb)),
                    _ => None,
                },
                "fp.to_real" => Some(Sort::Other("Real".into())),
                _ if head.starts_with("bv") => {
                    // BV arithmetic/logic: width of first BV operand.
                    args.iter()
                        .filter_map(|a| sort_of(a, decls))
                        .find(|s| matches!(s, Sort::Bv(_)))
                }
                _ => {
                    if let Some((_, ret)) = decls.funs.get(head) {
                        return Some(parse_sort(ret, &empty));
                    }
                    if let Some(def) = decls.defines.get(head) {
                        return Some(parse_sort(&def.ret, &empty));
                    }
                    let owners = decls.ctor_owners(head);
                    if owners.len() == 1 && owners[0].params.is_empty() {
                        return Some(Sort::Data(owners[0].name.clone(), Vec::new()));
                    }
                    let sels = decls.selector_owners(head);
                    if sels.len() == 1 {
                        let (dt, ctor, idx) = sels[0];
                        if dt.params.is_empty() {
                            return Some(parse_sort(&ctor.fields[idx].1, &empty));
                        }
                    }
                    None
                }
            }
        }
    }
}

// ---------- entailment encoding (Tseitin over atoms) ----------

const MAX_ATOMS: usize = 48;
const MAX_CLAUSES: usize = 8192;
const MAX_LAZY_ROUNDS: usize = 2048;

struct Builder {
    decls: TheoryDecls,
    /// Atom formulas; `None` is a Tseitin auxiliary.
    /// Index 0 is the constant `true` atom.
    atoms: Vec<Option<Sexpr>>,
    atom_index: BTreeMap<String, usize>,
    clauses: Vec<Vec<i32>>,
    abstracted: BTreeSet<String>,
    quantifier_queue: Vec<(i32, Sexpr, usize)>,
    ground_terms: Vec<(Sexpr, Sort)>,
    fresh: usize,
    nodes: usize,
}

fn sexpr_list(items: Vec<Sexpr>) -> Sexpr {
    Sexpr::List(items)
}
fn sexpr_atom(a: &str) -> Sexpr {
    Sexpr::Atom(a.to_string())
}

impl Builder {
    fn new(decls: &TheoryDecls, premises: &[Vec<Sexpr>], conclusion: &[Sexpr]) -> Builder {
        let mut ground_terms = Vec::new();
        for clause in premises.iter().chain(std::iter::once(&conclusion.to_vec())) {
            for lit in clause {
                collect_ground_terms(lit, decls, None, &mut ground_terms);
            }
        }
        ground_terms.sort_by_key(|(e, _)| e.print());
        ground_terms.dedup_by(|a, b| a.0.print() == b.0.print() && a.1 == b.1);
        ground_terms.truncate(256);
        let mut builder = Builder {
            decls: decls.clone(),
            atoms: vec![Some(sexpr_atom("true"))],
            atom_index: BTreeMap::new(),
            clauses: vec![vec![1]],
            abstracted: BTreeSet::new(),
            quantifier_queue: Vec::new(),
            ground_terms,
            fresh: 0,
            nodes: 0,
        };
        builder.atom_index.insert("true".to_string(), 0);
        builder
    }

    fn atom_lit(&mut self, formula: &Sexpr) -> Result<i32, String> {
        let key = formula.print();
        if let Some(&idx) = self.atom_index.get(&key) {
            return Ok(idx as i32 + 1);
        }
        if self.atoms.len() >= MAX_ATOMS {
            return Err(format!(
                "theory step exceeds the {MAX_ATOMS}-atom ground-theory cap (named boundary)"
            ));
        }
        let idx = self.atoms.len();
        self.atoms.push(Some(formula.clone()));
        self.atom_index.insert(key, idx);
        if matches!(formula.head(), Some("forall") | Some("exists")) {
            self.quantifier_queue
                .push((idx as i32 + 1, formula.clone(), 0));
        }
        Ok(idx as i32 + 1)
    }

    fn aux_lit(&mut self) -> Result<i32, String> {
        if self.atoms.len() >= MAX_ATOMS {
            return Err(format!(
                "theory step exceeds the {MAX_ATOMS}-atom ground-theory cap (named boundary)"
            ));
        }
        let idx = self.atoms.len();
        self.atoms.push(None);
        Ok(idx as i32 + 1)
    }

    fn clause(&mut self, lits: Vec<i32>) -> Result<(), String> {
        if self.clauses.len() >= MAX_CLAUSES {
            return Err(format!(
                "theory step exceeds the {MAX_CLAUSES}-clause ground-theory cap (named boundary)"
            ));
        }
        self.clauses.push(lits);
        Ok(())
    }

    /// Tseitin-convert a Bool formula to a literal over
    /// theory atoms. Connectives become auxiliary atoms
    /// with definition clauses; theory atoms (equalities,
    /// comparisons, testers, FP predicates, quantified
    /// formulas, Bool-sorted applications) stay leaves
    /// for the oracle.
    fn convert(&mut self, formula: &Sexpr, depth: usize) -> Result<i32, String> {
        self.nodes += 1;
        if self.nodes > 100_000 || depth > 64 {
            return Err(
                "theory step exceeds the ground-theory formula-size cap (named boundary)".into(),
            );
        }
        let formula = normalize(formula);
        match &formula {
            Sexpr::Atom(a) => match a.as_str() {
                "true" => Ok(1),
                "false" => Ok(-1),
                _ => {
                    // Nullary definition expansion.
                    if let Some(def) = self.decls.defines.get(a).cloned() {
                        if def.params.is_empty() && !def.recursive {
                            return self.convert(&def.body, depth + 1);
                        }
                        if def.recursive {
                            self.abstracted.insert(format!(
                                "recursive definition `{a}` abstracted as an uninterpreted constant"
                            ));
                        }
                    }
                    self.atom_lit(&formula)
                }
            },
            Sexpr::List(items) => {
                let head = formula.head().unwrap_or("");
                let args = &items[1..];
                match head {
                    "not" if args.len() == 1 => Ok(-self.convert(&args[0], depth + 1)?),
                    "and" | "or" if !args.is_empty() => {
                        let mut lits = Vec::new();
                        for arg in args {
                            lits.push(self.convert(arg, depth + 1)?);
                        }
                        let aux = self.aux_lit()?;
                        if head == "and" {
                            for &lit in &lits {
                                self.clause(vec![-aux, lit])?;
                            }
                            let mut big = vec![aux];
                            big.extend(lits.iter().map(|l| -l));
                            self.clause(big)?;
                        } else {
                            for &lit in &lits {
                                self.clause(vec![aux, -lit])?;
                            }
                            let mut big = vec![-aux];
                            big.extend(lits.iter().copied());
                            self.clause(big)?;
                        }
                        Ok(aux)
                    }
                    "=>" if args.len() == 2 => {
                        let a = self.convert(&args[0], depth + 1)?;
                        let b = self.convert(&args[1], depth + 1)?;
                        let aux = self.aux_lit()?;
                        self.clause(vec![-aux, -a, b])?;
                        self.clause(vec![aux, a])?;
                        self.clause(vec![aux, -b])?;
                        Ok(aux)
                    }
                    "xor" if args.len() == 2 => {
                        let a = self.convert(&args[0], depth + 1)?;
                        let b = self.convert(&args[1], depth + 1)?;
                        let aux = self.aux_lit()?;
                        self.clause(vec![-aux, a, b])?;
                        self.clause(vec![-aux, -a, -b])?;
                        self.clause(vec![aux, a, -b])?;
                        self.clause(vec![aux, -a, b])?;
                        Ok(aux)
                    }
                    "ite"
                        if args.len() == 3
                            && sort_of(&args[1], &self.decls) == Some(Sort::Bool) =>
                    {
                        let c = self.convert(&args[0], depth + 1)?;
                        let t = self.convert(&args[1], depth + 1)?;
                        let e = self.convert(&args[2], depth + 1)?;
                        let aux = self.aux_lit()?;
                        self.clause(vec![-aux, -c, t])?;
                        self.clause(vec![-aux, c, e])?;
                        self.clause(vec![aux, -c, -t])?;
                        self.clause(vec![aux, c, -e])?;
                        Ok(aux)
                    }
                    "=" if args.len() >= 2 => {
                        // Chained equality is a conjunction
                        // of pairwise equalities; equality
                        // between Bool formulas is iff.
                        if args.len() > 2 {
                            let mut parts = Vec::new();
                            for pair in args.windows(2) {
                                parts.push(sexpr_list(vec![
                                    sexpr_atom("="),
                                    pair[0].clone(),
                                    pair[1].clone(),
                                ]));
                            }
                            let conj = sexpr_list(
                                std::iter::once(sexpr_atom("and")).chain(parts).collect(),
                            );
                            return self.convert(&conj, depth + 1);
                        }
                        let bool_eq = sort_of(&args[0], &self.decls) == Some(Sort::Bool)
                            && sort_of(&args[1], &self.decls) == Some(Sort::Bool);
                        if bool_eq {
                            let a = self.convert(&args[0], depth + 1)?;
                            let b = self.convert(&args[1], depth + 1)?;
                            let aux = self.aux_lit()?;
                            self.clause(vec![-aux, -a, b])?;
                            self.clause(vec![-aux, a, -b])?;
                            self.clause(vec![aux, -a, -b])?;
                            self.clause(vec![aux, a, b])?;
                            Ok(aux)
                        } else {
                            self.atom_lit(&formula)
                        }
                    }
                    "distinct" if args.len() >= 2 => {
                        let mut parts = Vec::new();
                        for i in 0..args.len() {
                            for j in i + 1..args.len() {
                                parts.push(sexpr_list(vec![
                                    sexpr_atom("not"),
                                    sexpr_list(vec![
                                        sexpr_atom("="),
                                        args[i].clone(),
                                        args[j].clone(),
                                    ]),
                                ]));
                            }
                        }
                        let conj =
                            sexpr_list(std::iter::once(sexpr_atom("and")).chain(parts).collect());
                        self.convert(&conj, depth + 1)
                    }
                    "<" | "<=" | ">" | ">=" if args.len() > 2 => {
                        let mut parts = Vec::new();
                        for pair in args.windows(2) {
                            parts.push(sexpr_list(vec![
                                sexpr_atom(head),
                                pair[0].clone(),
                                pair[1].clone(),
                            ]));
                        }
                        let conj =
                            sexpr_list(std::iter::once(sexpr_atom("and")).chain(parts).collect());
                        self.convert(&conj, depth + 1)
                    }
                    _ => {
                        // Non-recursive definition expansion.
                        if let Some(def) = self.decls.defines.get(head).cloned() {
                            if def.recursive {
                                self.abstracted.insert(format!(
                                    "recursive definition `{head}` abstracted as an uninterpreted function"
                                ));
                            } else if def.params.len() == args.len() {
                                let mut body = def.body.clone();
                                for ((param, _), arg) in def.params.iter().zip(args.iter()) {
                                    body = subst_atom(&body, param, arg);
                                }
                                return self.convert(&body, depth + 1);
                            }
                        }
                        self.atom_lit(&formula)
                    }
                }
            }
        }
    }

    /// Quantifier expansion clauses: a true `forall` /
    /// false `exists` instantiates at ground terms of the
    /// binder sorts appearing in the step; a false
    /// `forall` / true `exists` gets a fresh skolem
    /// witness. Instance-only directions are incomplete,
    /// so their presence is recorded as abstraction (a
    /// satisfying assignment is then not a genuine
    /// counterexample); the skolem directions are exact.
    fn expand_quantifiers(&mut self) -> Result<(), String> {
        let mut processed = 0usize;
        while processed < self.quantifier_queue.len() {
            let (lit, formula, depth) = self.quantifier_queue[processed].clone();
            processed += 1;
            if depth > 3 {
                self.abstracted
                    .insert("quantifier nesting beyond depth 3 abstracted".into());
                continue;
            }
            let items = formula.items();
            if items.len() != 3 {
                self.abstracted
                    .insert("malformed quantifier abstracted".into());
                continue;
            }
            let is_forall = formula.head() == Some("forall");
            let binders = parse_binders(&items[1]);
            let body = &items[2];
            self.abstracted.insert(
                "quantified formula checked by ground instantiation and skolem witnesses".into(),
            );
            // Skolem witness body.
            let mut skolem_body = body.clone();
            for (name, sort) in &binders {
                self.fresh += 1;
                let skolem = format!("__cert_skolem_{}_{}", self.fresh, name);
                self.decls.add_var(&skolem, sort.clone());
                skolem_body = subst_atom(&skolem_body, name, &sexpr_atom(&skolem));
            }
            let skolem_lit = self.convert(&normalize(&skolem_body), depth + 1)?;
            if is_forall {
                // not forall -> body false at witness.
                self.clause(vec![lit, -skolem_lit])?;
            } else {
                // exists -> body true at witness.
                self.clause(vec![-lit, skolem_lit])?;
            }
            // Ground instances (cartesian, capped).
            let empty = BTreeMap::new();
            let mut choices: Vec<Vec<Sexpr>> = vec![Vec::new()];
            for (_, sort_form) in &binders {
                let want = parse_sort(sort_form, &empty);
                let mut terms: Vec<Sexpr> = self
                    .ground_terms
                    .iter()
                    .filter(|(_, sort)| *sort == want)
                    .take(8)
                    .map(|(t, _)| t.clone())
                    .collect();
                if terms.is_empty() {
                    match want {
                        Sort::Int => terms.push(sexpr_atom("0")),
                        Sort::Bool => terms.push(sexpr_atom("true")),
                        _ => {}
                    }
                }
                let mut next = Vec::new();
                for prefix in &choices {
                    for term in &terms {
                        let mut extended = prefix.clone();
                        extended.push(term.clone());
                        next.push(extended);
                    }
                }
                choices = next;
                if choices.len() > 32 {
                    choices.truncate(32);
                }
                if choices.is_empty() {
                    break;
                }
            }
            for choice in choices {
                let mut instance = body.clone();
                for ((name, _), term) in binders.iter().zip(choice.iter()) {
                    instance = subst_atom(&instance, name, term);
                }
                let instance_lit = self.convert(&normalize(&instance), depth + 1)?;
                if is_forall {
                    self.clause(vec![-lit, instance_lit])?;
                } else {
                    self.clause(vec![lit, -instance_lit])?;
                }
            }
            // Nested quantifiers queued by convert get
            // their depth bumped.
            for entry in self.quantifier_queue.iter_mut().skip(processed) {
                if entry.2 == 0 {
                    entry.2 = depth + 1;
                }
            }
        }
        Ok(())
    }

    fn build(mut self, premises: &[Vec<Sexpr>], conclusion: &[Sexpr]) -> Result<Builder, String> {
        for premise in premises {
            let mut lits = Vec::new();
            for lit in premise {
                lits.push(self.convert(lit, 0)?);
            }
            self.clause(lits)?;
        }
        for lit in conclusion {
            let converted = self.convert(lit, 0)?;
            self.clause(vec![-converted])?;
        }
        self.expand_quantifiers()?;
        Ok(self)
    }
}

/// Ground subterms of a formula (no bound variables, no
/// quantifier bodies), for quantifier instantiation.
/// Each term carries its sort: declared/inferred where
/// possible, otherwise the sort its position expects
/// (a proof skolem constant appearing only as a select
/// index is an index-sort ground term).
fn collect_ground_terms(
    e: &Sexpr,
    decls: &TheoryDecls,
    expected: Option<Sort>,
    out: &mut Vec<(Sexpr, Sort)>,
) {
    match e {
        Sexpr::Atom(a) => {
            if let Some(sort) = sort_of(e, decls).or(expected) {
                if sort != Sort::Bool || decls.vars.contains_key(a) || a == "true" || a == "false" {
                    out.push((e.clone(), sort));
                }
            }
        }
        Sexpr::List(items) => {
            if matches!(e.head(), Some("forall") | Some("exists")) {
                return;
            }
            if let Some(sort) = sort_of(e, decls).or_else(|| expected.clone()) {
                if !matches!(e.head(), Some("and" | "or" | "not" | "=>" | "xor")) {
                    out.push((e.clone(), sort));
                }
            }
            let head = e.head().unwrap_or("");
            for (i, item) in items.iter().enumerate().skip(1) {
                let child_expected = match head {
                    "select" | "store" if i == 2 => match sort_of(&items[1], decls) {
                        Some(Sort::Array(idx, _)) => Some(*idx),
                        _ => None,
                    },
                    "store" if i == 3 => match sort_of(&items[1], decls) {
                        Some(Sort::Array(_, elem)) => Some(*elem),
                        _ => None,
                    },
                    "+" | "-" | "*" | "div" | "mod" | "abs" | "<" | "<=" | ">" | ">="
                    | "to_int" => Some(Sort::Int),
                    "and" | "or" | "not" | "=>" | "xor" => Some(Sort::Bool),
                    "ite" if i == 1 => Some(Sort::Bool),
                    "ite" => expected.clone(),
                    "=" | "distinct" => items
                        .iter()
                        .skip(1)
                        .filter(|other| !std::ptr::eq(*other, item))
                        .find_map(|other| sort_of(other, decls)),
                    _ => None,
                };
                collect_ground_terms(item, decls, child_expected, out);
            }
        }
    }
}

/// Propositional entailment: premises entail conclusion
/// with theory atoms abstracted. `Some(true)` entailed,
/// `Some(false)` not propositionally entailed, `None`
/// over cap/budget. Sound for checking a step whatever
/// rule name it carries.
pub(crate) fn prop_entails(
    premises: &[Vec<Sexpr>],
    conclusion: &[Sexpr],
    conflict_budget: &mut usize,
) -> Option<bool> {
    // Declarations are irrelevant to the propositional
    // shape except Bool-equality detection; an empty
    // declaration set keeps atoms abstract.
    let decls = TheoryDecls::default();
    let builder = Builder::new(&decls, premises, conclusion)
        .build(premises, conclusion)
        .ok()?;
    let nvars = builder.atoms.len() as i32;
    match cdcl_solve_model(&builder.clauses, nvars, conflict_budget) {
        Some(None) => Some(true),
        Some(Some(_)) => Some(false),
        None => None,
    }
}

/// Decide one theory step over the ground fragment:
/// `Ok(true)` entailed, `Ok(false)` genuine
/// counterexample, `Err(reason)` unchecked named.
pub(crate) fn check_ground_theory_step(
    decls: &TheoryDecls,
    premises: &[Vec<Sexpr>],
    conclusion: &[Sexpr],
    conflict_budget: &mut usize,
) -> Result<bool, String> {
    let builder = Builder::new(decls, premises, conclusion).build(premises, conclusion)?;
    let mut clauses = builder.clauses.clone();
    let nvars = builder.atoms.len() as i32;
    for _round in 0..MAX_LAZY_ROUNDS {
        let model = match cdcl_solve_model(&clauses, nvars, conflict_budget) {
            Some(None) => return Ok(true),
            Some(Some(model)) => model,
            None => {
                return Err(
                    "ground theory step exceeds the SAT conflict budget for this certificate (named boundary)"
                        .into(),
                )
            }
        };
        // Signed theory atoms under the model.
        let mut signed: Vec<(Sexpr, bool)> = Vec::new();
        let mut blocking: Vec<i32> = Vec::new();
        for (idx, atom) in builder.atoms.iter().enumerate() {
            let Some(formula) = atom else { continue };
            if idx == 0 {
                continue;
            }
            let value = model.get(idx + 1).copied().unwrap_or(false);
            signed.push((formula.clone(), value));
            blocking.push(if value {
                -(idx as i32 + 1)
            } else {
                idx as i32 + 1
            });
        }
        let mut oracle = Oracle::new(&builder.decls, builder.abstracted.clone());
        match oracle.solve(&signed, conflict_budget) {
            OracleOutcome::Unsat => {
                if blocking.is_empty() {
                    return Ok(true);
                }
                clauses.push(blocking);
            }
            OracleOutcome::Sat(flags) => {
                if flags.is_empty() {
                    return Ok(false);
                }
                return Err(format!(
                    "ground theory step is abstracted ({}), so a satisfying assignment is not a genuine counterexample (named boundary)",
                    flags
                        .iter()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("; ")
                ));
            }
            OracleOutcome::Unknown(reason) => return Err(reason),
        }
    }
    Err(format!(
        "ground theory step exceeds the {MAX_LAZY_ROUNDS}-round lazy-SMT cap (named boundary)"
    ))
}

// ---------- theory oracle ----------

enum OracleOutcome {
    Unsat,
    /// Satisfying assignment exists; carries abstraction
    /// reasons collected on that branch (empty means the
    /// counterexample is genuine).
    Sat(BTreeSet<String>),
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Head {
    Var,
    Lit,
    App(String),
    Ctor(String, String),
    Selector(String, String),
    Tester(String, String),
    Select,
    Store,
    ConstArray,
    Ite,
    BoolOp(String),
    Eq,
    Distinct,
    Compare(String),
    FpAtom(String),
    BvCompare(String),
    FpOp(String),
    IntOp(String),
    BvOp(String),
}

impl Head {
    fn key(&self) -> Option<String> {
        match self {
            Head::Var | Head::Lit => None,
            Head::App(n) => Some(format!("app:{n}")),
            Head::Ctor(dt, n) => Some(format!("ctor:{dt}:{n}")),
            Head::Selector(dt, n) => Some(format!("sel:{dt}:{n}")),
            Head::Tester(dt, n) => Some(format!("is:{dt}:{n}")),
            Head::Select => Some("select".into()),
            Head::Store => Some("store".into()),
            Head::ConstArray => Some("const-array".into()),
            Head::Ite => Some("ite".into()),
            Head::BoolOp(n) => Some(format!("bool:{n}")),
            Head::Eq => Some("eq".into()),
            Head::Distinct => Some("distinct".into()),
            Head::Compare(n) => Some(format!("cmp:{n}")),
            Head::FpAtom(n) => Some(format!("fpatom:{n}")),
            Head::BvCompare(n) => Some(format!("bvcmp:{n}")),
            Head::FpOp(n) => Some(format!("fpop:{n}")),
            Head::IntOp(n) => Some(format!("intop:{n}")),
            Head::BvOp(n) => Some(format!("bvop:{n}")),
        }
    }
}

#[derive(Clone, Debug)]
struct TermInfo {
    expr: Sexpr,
    head: Head,
    args: Vec<usize>,
    sort: Sort,
}

const MAX_TERMS: usize = 4096;
const MAX_BRANCH_NODES: usize = 1024;

#[derive(Clone)]
struct Oracle {
    decls: TheoryDecls,
    terms: Vec<TermInfo>,
    index: BTreeMap<String, usize>,
    parent: Vec<usize>,
    diseq: BTreeSet<(usize, usize)>,
    forbidden: BTreeMap<usize, BTreeSet<String>>,
    ext_done: BTreeSet<(usize, usize)>,
    abstracted: BTreeSet<String>,
    true_id: usize,
    false_id: usize,
    fresh: usize,
    branch_nodes: usize,
}

impl Oracle {
    fn new(decls: &TheoryDecls, abstracted: BTreeSet<String>) -> Oracle {
        let mut oracle = Oracle {
            decls: decls.clone(),
            terms: Vec::new(),
            index: BTreeMap::new(),
            parent: Vec::new(),
            diseq: BTreeSet::new(),
            forbidden: BTreeMap::new(),
            ext_done: BTreeSet::new(),
            abstracted,
            true_id: 0,
            false_id: 0,
            fresh: 0,
            branch_nodes: 0,
        };
        oracle.true_id = oracle.register(&sexpr_atom("true"), Some(Sort::Bool), 0);
        oracle.false_id = oracle.register(&sexpr_atom("false"), Some(Sort::Bool), 0);
        oracle.add_diseq(oracle.true_id, oracle.false_id);
        oracle
    }

    fn solve(&mut self, signed: &[(Sexpr, bool)], conflict_budget: &mut usize) -> OracleOutcome {
        for (formula, value) in signed {
            let id = self.register(formula, Some(Sort::Bool), 0);
            let target = if *value { self.true_id } else { self.false_id };
            self.union(id, target);
        }
        if self.terms.len() > MAX_TERMS {
            return OracleOutcome::Unknown(format!(
                "ground theory step exceeds the {MAX_TERMS}-term oracle cap (named boundary)"
            ));
        }
        self.search(conflict_budget, 0)
    }

    // ----- union-find -----

    fn find(&mut self, mut id: usize) -> usize {
        let mut root = id;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        while self.parent[id] != root {
            let next = self.parent[id];
            self.parent[id] = root;
            id = next;
        }
        root
    }

    fn root(&self, mut id: usize) -> usize {
        while self.parent[id] != id {
            id = self.parent[id];
        }
        id
    }

    fn union(&mut self, a: usize, b: usize) -> bool {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return false;
        }
        self.parent[rb] = ra;
        true
    }

    fn same(&self, a: usize, b: usize) -> bool {
        self.root(a) == self.root(b)
    }

    fn add_diseq(&mut self, a: usize, b: usize) -> bool {
        if a == b {
            // Recorded as a self-pair; conflict check
            // catches it.
            return self.diseq.insert((a, a));
        }
        let pair = if a < b { (a, b) } else { (b, a) };
        self.diseq.insert(pair)
    }

    fn diseq_known(&self, a: usize, b: usize) -> bool {
        self.diseq
            .iter()
            .any(|&(x, y)| self.same(x, a) && self.same(y, b) || self.same(x, b) && self.same(y, a))
    }

    fn class_map(&self) -> BTreeMap<usize, Vec<usize>> {
        let mut out: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for id in 0..self.terms.len() {
            out.entry(self.root(id)).or_default().push(id);
        }
        out
    }

    fn truth(&self, id: usize) -> Option<bool> {
        if self.same(id, self.true_id) {
            Some(true)
        } else if self.same(id, self.false_id) {
            Some(false)
        } else {
            None
        }
    }

    // ----- term registration -----

    fn register(&mut self, expr: &Sexpr, expected: Option<Sort>, depth: usize) -> usize {
        let expr = normalize(expr);
        // Non-recursive definition expansion.
        if depth <= 16 {
            if let Some(head) = expr.head() {
                if let Some(def) = self.decls.defines.get(head).cloned() {
                    if !def.recursive && def.params.len() == expr.items().len() - 1 {
                        let mut body = def.body.clone();
                        for ((param, _), arg) in def.params.iter().zip(expr.items()[1..].iter()) {
                            body = subst_atom(&body, param, arg);
                        }
                        return self.register(&body, expected, depth + 1);
                    }
                    if def.recursive {
                        self.abstracted.insert(format!(
                            "recursive definition `{head}` abstracted as an uninterpreted function"
                        ));
                    }
                }
            }
            if let Some(name) = expr.atom() {
                if let Some(def) = self.decls.defines.get(name).cloned() {
                    if def.params.is_empty() && !def.recursive {
                        return self.register(&def.body, expected, depth + 1);
                    }
                }
            }
        }
        let sort = self.infer_sort(&expr, expected.clone());
        let key = format!("{}|{:?}", expr.print(), sort);
        if let Some(&id) = self.index.get(&key) {
            return id;
        }
        if self.terms.len() >= MAX_TERMS {
            self.abstracted
                .insert("oracle term cap reached; further terms abstracted".into());
            // Reuse the true term as a sink; the cap flag
            // makes any satisfying assignment unchecked.
            return self.true_id;
        }
        let id = self.terms.len();
        self.terms.push(TermInfo {
            expr: expr.clone(),
            head: Head::Var,
            args: Vec::new(),
            sort: sort.clone(),
        });
        self.parent.push(id);
        self.index.insert(key, id);
        let (head, arg_exprs, arg_expected) = self.head_and_args(&expr, &sort);
        let mut args = Vec::new();
        for (arg_expr, arg_sort) in arg_exprs.iter().zip(arg_expected.iter()) {
            args.push(self.register(arg_expr, arg_sort.clone(), depth + 1));
        }
        self.terms[id].head = head;
        self.terms[id].args = args;
        id
    }

    fn infer_sort(&mut self, expr: &Sexpr, expected: Option<Sort>) -> Sort {
        if let Some(sort) = sort_of(expr, &self.decls) {
            // An expected datatype sort refines a bare
            // constructor/selector result.
            if let (Sort::Data(name, args), Some(Sort::Data(ename, eargs))) = (&sort, &expected) {
                if name == ename && args.is_empty() && !eargs.is_empty() {
                    return expected.unwrap();
                }
            }
            return sort;
        }
        if let Some(sort) = expected {
            return sort;
        }
        match expr.head() {
            Some("select") => Sort::Other("select-elem".into()),
            Some("store") => Sort::Other("array".into()),
            _ => Sort::Other(expr.print()),
        }
    }

    /// Head classification plus argument expressions with
    /// expected sorts for registration.
    fn head_and_args(
        &mut self,
        expr: &Sexpr,
        sort: &Sort,
    ) -> (Head, Vec<Sexpr>, Vec<Option<Sort>>) {
        let empty = BTreeMap::new();
        match expr {
            Sexpr::Atom(a) => {
                let head = match a.as_str() {
                    "true" | "false" => Head::Lit,
                    _ if is_numeral(a) || a.starts_with("#b") || a.starts_with("#x") => Head::Lit,
                    _ if ROUNDING_MODES.contains(&a.as_str()) => Head::Lit,
                    _ => {
                        let owners = self.decls.ctor_owners(a);
                        if owners.len() == 1
                            && owners[0]
                                .ctors
                                .iter()
                                .any(|c| c.name == *a && c.fields.is_empty())
                        {
                            Head::Ctor(owners[0].name.clone(), a.clone())
                        } else {
                            if !self.decls.vars.contains_key(a)
                                && !a.starts_with("__cert_skolem")
                                && !a.starts_with("__cert_fresh")
                            {
                                self.abstracted.insert(format!(
                                    "undeclared name `{a}` treated as a fresh constant"
                                ));
                            }
                            Head::Var
                        }
                    }
                };
                (head, Vec::new(), Vec::new())
            }
            Sexpr::List(items) => {
                // Indexed operators.
                if items.len() >= 2 && items[0].head() == Some("_") {
                    let op = items[0]
                        .items()
                        .get(1)
                        .and_then(|e| e.atom())
                        .unwrap_or("")
                        .to_string();
                    let arg = items[1].clone();
                    return match op.as_str() {
                        "is" => {
                            let ctor = items[0]
                                .items()
                                .get(2)
                                .and_then(|e| e.atom())
                                .unwrap_or("")
                                .to_string();
                            let dt = match sort_of(&arg, &self.decls) {
                                Some(Sort::Data(name, _)) => name,
                                _ => {
                                    let owners = self.decls.ctor_owners(&ctor);
                                    if owners.len() == 1 {
                                        owners[0].name.clone()
                                    } else {
                                        self.abstracted.insert(format!(
                                            "tester for constructor `{ctor}` has an ambiguous datatype"
                                        ));
                                        String::new()
                                    }
                                }
                            };
                            (
                                Head::Tester(dt.clone(), ctor),
                                vec![arg],
                                vec![Some(Sort::Data(dt, Vec::new()))],
                            )
                        }
                        "to_fp" | "to_fp_unsigned" => {
                            let mut expected: Vec<Option<Sort>> =
                                items[1..].iter().map(|_| None).collect();
                            if items.len() == 3 {
                                // ((_ to_fp eb sb) bits)
                                if let Sort::Fp(eb, sb) = sort {
                                    expected[0] = Some(Sort::Bv(eb + sb));
                                }
                            }
                            (Head::FpOp(op), items[1..].to_vec(), expected)
                        }
                        "bitOf" => {
                            let width = sort_of(&arg, &self.decls);
                            (Head::BvCompare(op), vec![arg], vec![width])
                        }
                        _ => {
                            let width = sort_of(&arg, &self.decls);
                            (Head::BvOp(op), vec![arg], vec![width])
                        }
                    };
                }
                // ((as const (Array I E)) v)
                if items.len() == 2 && items[0].head() == Some("as") {
                    let elem = match sort {
                        Sort::Array(_, elem) => Some((**elem).clone()),
                        _ => None,
                    };
                    return (Head::ConstArray, vec![items[1].clone()], vec![elem]);
                }
                // (_ +zero eb sb), (fp s e f)
                if (items.len() == 4 && items[0].is_atom("_"))
                    || (items.len() == 4 && items[0].is_atom("fp"))
                {
                    return (Head::Lit, Vec::new(), Vec::new());
                }
                let head_name = expr.head().unwrap_or("").to_string();
                let args: Vec<Sexpr> = items[1..].to_vec();
                let arg_sorts: Vec<Option<Sort>> =
                    args.iter().map(|a| sort_of(a, &self.decls)).collect();
                let none_expected = |n: usize| vec![None; n];
                match head_name.as_str() {
                    "select" if args.len() == 2 => {
                        let arr_sort = arg_sorts[0].clone();
                        let idx_sort = match &arr_sort {
                            Some(Sort::Array(idx, _)) => Some((**idx).clone()),
                            _ => arg_sorts[1].clone(),
                        };
                        let arr_expected = match (&idx_sort, sort) {
                            (Some(idx), elem) => {
                                Some(Sort::Array(Box::new(idx.clone()), Box::new(elem.clone())))
                            }
                            _ => arr_sort,
                        };
                        (Head::Select, args, vec![arr_expected, idx_sort])
                    }
                    "store" if args.len() == 3 => {
                        let (idx_sort, elem_sort) = match sort {
                            Sort::Array(idx, elem) => {
                                (Some((**idx).clone()), Some((**elem).clone()))
                            }
                            _ => (arg_sorts[1].clone(), arg_sorts[2].clone()),
                        };
                        (
                            Head::Store,
                            args,
                            vec![Some(sort.clone()), idx_sort, elem_sort],
                        )
                    }
                    "ite" if args.len() == 3 => (
                        Head::Ite,
                        args,
                        vec![Some(Sort::Bool), Some(sort.clone()), Some(sort.clone())],
                    ),
                    "and" | "or" | "not" | "=>" | "xor" => (
                        Head::BoolOp(head_name),
                        args.clone(),
                        vec![Some(Sort::Bool); args.len()],
                    ),
                    "=" => {
                        let shared = arg_sorts.iter().find_map(|s| s.clone());
                        (Head::Eq, args.clone(), vec![shared; args.len()])
                    }
                    "distinct" => {
                        let shared = arg_sorts.iter().find_map(|s| s.clone());
                        (Head::Distinct, args.clone(), vec![shared; args.len()])
                    }
                    "<" | "<=" | ">" | ">=" => (
                        Head::Compare(head_name),
                        args.clone(),
                        vec![Some(Sort::Int); args.len()],
                    ),
                    _ if head_name.starts_with("fp.is")
                        || matches!(
                            head_name.as_str(),
                            "fp.eq" | "fp.lt" | "fp.leq" | "fp.gt" | "fp.geq"
                        ) =>
                    {
                        let fp_sort = arg_sorts
                            .iter()
                            .find(|s| matches!(s, Some(Sort::Fp(_, _))))
                            .cloned()
                            .flatten();
                        (
                            Head::FpAtom(head_name),
                            args.clone(),
                            vec![fp_sort; args.len()],
                        )
                    }
                    "bvult" | "bvule" | "bvugt" | "bvuge" | "bvslt" | "bvsle" | "bvsgt"
                    | "bvsge" => {
                        let shared = arg_sorts.iter().find_map(|s| s.clone());
                        (
                            Head::BvCompare(head_name),
                            args.clone(),
                            vec![shared; args.len()],
                        )
                    }
                    "fp.abs" | "fp.neg" | "fp.min" | "fp.max" => (
                        Head::FpOp(head_name),
                        args.clone(),
                        vec![Some(sort.clone()); args.len()],
                    ),
                    "fp.add" | "fp.sub" | "fp.mul" | "fp.div" | "fp.fma" | "fp.sqrt" | "fp.rem"
                    | "fp.roundToIntegral" => {
                        self.abstracted.insert(format!(
                            "floating-point arithmetic `{head_name}` abstracted as a fresh value"
                        ));
                        let expected: Vec<Option<Sort>> = args
                            .iter()
                            .map(|a| {
                                if a.atom()
                                    .map(|t| ROUNDING_MODES.contains(&t))
                                    .unwrap_or(false)
                                {
                                    Some(Sort::RoundingMode)
                                } else {
                                    Some(sort.clone())
                                }
                            })
                            .collect();
                        (Head::FpOp(head_name), args, expected)
                    }
                    "fp.to_ieee_bv" => {
                        let fp_sort = arg_sorts[0].clone();
                        (Head::FpOp(head_name), args, vec![fp_sort])
                    }
                    "fp.to_sbv" | "fp.to_ubv" | "fp.to_real" => {
                        self.abstracted.insert(format!(
                            "floating-point conversion `{head_name}` abstracted as a fresh value"
                        ));
                        (
                            Head::FpOp(head_name),
                            args.clone(),
                            none_expected(args.len()),
                        )
                    }
                    "+" | "-" | "*" | "div" | "mod" | "abs" => (
                        Head::IntOp(head_name),
                        args.clone(),
                        vec![Some(Sort::Int); args.len()],
                    ),
                    "bv2nat" => {
                        self.abstracted
                            .insert("`bv2nat` abstracted as a fresh integer".into());
                        (
                            Head::IntOp(head_name),
                            args.clone(),
                            none_expected(args.len()),
                        )
                    }
                    _ if head_name.starts_with("bv") || head_name == "concat" => {
                        let expected: Vec<Option<Sort>> = arg_sorts.clone();
                        (Head::BvOp(head_name), args, expected)
                    }
                    "forall" | "exists" => {
                        self.abstracted.insert(
                            "quantified subterm abstracted as an uninterpreted boolean".into(),
                        );
                        (Head::BoolOp(head_name), Vec::new(), Vec::new())
                    }
                    _ => {
                        // Constructor / selector / function.
                        let ctor_owners = self.decls.ctor_owners(&head_name);
                        let dt_hint = match sort {
                            Sort::Data(name, _) => Some(name.clone()),
                            _ => None,
                        };
                        if let Some(dt) = ctor_owners.iter().find(|dt| {
                            dt_hint.as_deref() == Some(dt.name.as_str()) || ctor_owners.len() == 1
                        }) {
                            let ctor = dt
                                .ctors
                                .iter()
                                .find(|c| c.name == head_name)
                                .expect("owner has ctor");
                            let subst: BTreeMap<String, Sort> = match sort {
                                Sort::Data(_, params) => dt
                                    .params
                                    .iter()
                                    .cloned()
                                    .zip(params.iter().cloned())
                                    .collect(),
                                _ => BTreeMap::new(),
                            };
                            let expected: Vec<Option<Sort>> = ctor
                                .fields
                                .iter()
                                .map(|(_, field_sort)| Some(parse_sort(field_sort, &subst)))
                                .collect();
                            return (Head::Ctor(dt.name.clone(), head_name), args, expected);
                        }
                        let sel_owners = self.decls.selector_owners(&head_name);
                        if !sel_owners.is_empty() && args.len() == 1 {
                            let arg_dt = match &arg_sorts[0] {
                                Some(Sort::Data(name, _)) => Some(name.clone()),
                                _ => None,
                            };
                            if let Some((dt, _, _)) = sel_owners.iter().find(|(dt, _, _)| {
                                arg_dt.as_deref() == Some(dt.name.as_str()) || sel_owners.len() == 1
                            }) {
                                return (
                                    Head::Selector(dt.name.clone(), head_name),
                                    args,
                                    vec![Some(Sort::Data(dt.name.clone(), Vec::new()))],
                                );
                            }
                            self.abstracted.insert(format!(
                                "selector `{head_name}` has an ambiguous datatype"
                            ));
                        }
                        if let Some((params, _)) = self.decls.funs.get(&head_name).cloned() {
                            let expected: Vec<Option<Sort>> =
                                params.iter().map(|p| Some(parse_sort(p, &empty))).collect();
                            return (Head::App(head_name), args, expected);
                        }
                        if self.decls.defines.contains_key(&head_name) {
                            // Recursive or arity-mismatched
                            // definition: uninterpreted.
                            return (
                                Head::App(head_name),
                                args.clone(),
                                none_expected(args.len()),
                            );
                        }
                        self.abstracted.insert(format!(
                            "undeclared function `{head_name}` treated as uninterpreted"
                        ));
                        (
                            Head::App(head_name),
                            args.clone(),
                            none_expected(args.len()),
                        )
                    }
                }
            }
        }
    }
}

impl Oracle {
    /// Congruence closure + theory propagation to a
    /// fixpoint. `Err(())` is a conflict (the signed
    /// atoms are unsatisfiable).
    fn fixpoint(&mut self) -> Result<(), ()> {
        for _iteration in 0..500 {
            let mut changed = false;
            // Congruence: same head, merged arguments.
            let mut signatures: BTreeMap<(String, Vec<usize>), usize> = BTreeMap::new();
            for id in 0..self.terms.len() {
                let Some(key) = self.terms[id].head.key() else {
                    continue;
                };
                let arg_roots: Vec<usize> =
                    self.terms[id].args.iter().map(|&a| self.root(a)).collect();
                match signatures.get(&(key.clone(), arg_roots.clone())) {
                    Some(&other) => {
                        if self.union(id, other) {
                            changed = true;
                        }
                    }
                    None => {
                        signatures.insert((key, arg_roots), id);
                    }
                }
            }
            let classes = self.class_map();
            let mut id = 0;
            while id < self.terms.len() {
                let term = self.terms[id].clone();
                match &term.head {
                    Head::BoolOp(op) => {
                        changed |= self.propagate_bool_op(id, op, &term.args);
                    }
                    Head::Eq if term.args.len() == 2 => {
                        let (a, b) = (term.args[0], term.args[1]);
                        match self.truth(id) {
                            Some(true) => changed |= self.union(a, b),
                            Some(false) => changed |= self.add_diseq(a, b),
                            None => {
                                if self.same(a, b) {
                                    changed |= self.union(id, self.true_id);
                                } else if self.diseq_known(a, b) {
                                    changed |= self.union(id, self.false_id);
                                }
                            }
                        }
                    }
                    Head::Distinct => {
                        let mut pairs: Vec<(usize, usize)> = Vec::new();
                        for i in 0..term.args.len() {
                            for j in i + 1..term.args.len() {
                                pairs.push((term.args[i], term.args[j]));
                            }
                        }
                        match self.truth(id) {
                            Some(true) => {
                                for (a, b) in pairs {
                                    changed |= self.add_diseq(a, b);
                                }
                            }
                            _ => {
                                if pairs.iter().any(|&(a, b)| self.same(a, b)) {
                                    changed |= self.union(id, self.false_id);
                                } else if self.truth(id).is_none()
                                    && pairs.iter().all(|&(a, b)| self.diseq_known(a, b))
                                {
                                    changed |= self.union(id, self.true_id);
                                }
                            }
                        }
                    }
                    Head::Tester(dt, ctor) if term.args.len() == 1 => {
                        let arg = term.args[0];
                        let class_ctors: Vec<String> = classes
                            .get(&self.root(arg))
                            .map(|members| {
                                members
                                    .iter()
                                    .filter_map(|&m| match &self.terms[m].head {
                                        Head::Ctor(cdt, name) if cdt == dt => Some(name.clone()),
                                        _ => None,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if let Some(found) = class_ctors.first() {
                            let target = if found == ctor {
                                self.true_id
                            } else {
                                self.false_id
                            };
                            changed |= self.union(id, target);
                        }
                        match self.truth(id) {
                            Some(true) => {
                                changed |= self.eta_merge(arg, dt, ctor);
                            }
                            Some(false) => {
                                changed |=
                                    self.forbidden.entry(arg).or_default().insert(ctor.clone());
                            }
                            None => {}
                        }
                    }
                    Head::Selector(dt, sel) if term.args.len() == 1 => {
                        let arg = term.args[0];
                        if let Some(members) = classes.get(&self.root(arg)) {
                            for &member in members.clone().iter() {
                                if let Head::Ctor(cdt, ctor_name) = self.terms[member].head.clone()
                                {
                                    if cdt != *dt {
                                        continue;
                                    }
                                    if let Some(decl) = self.decls.datatype(dt) {
                                        if let Some(ctor) =
                                            decl.ctors.iter().find(|c| c.name == ctor_name)
                                        {
                                            if let Some(field_idx) =
                                                ctor.fields.iter().position(|(f, _)| f == sel)
                                            {
                                                let field_arg = self.terms[member].args[field_idx];
                                                changed |= self.union(id, field_arg);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Head::Ctor(dt, ctor_name) => {
                        // Distinct constructors in one class
                        // conflict; same constructor fields
                        // are injective.
                        if let Some(members) = classes.get(&self.root(id)) {
                            for &member in members.clone().iter() {
                                if member == id {
                                    continue;
                                }
                                if let Head::Ctor(mdt, mctor) = self.terms[member].head.clone() {
                                    if mdt == *dt && mctor != *ctor_name {
                                        return Err(());
                                    }
                                    if mdt == *dt && mctor == *ctor_name {
                                        let other_args = self.terms[member].args.clone();
                                        for (a, b) in term.args.iter().zip(other_args.iter()) {
                                            changed |= self.union(*a, *b);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Head::Select if term.args.len() == 2 => {
                        let (arr, idx) = (term.args[0], term.args[1]);
                        if let Some(members) = classes.get(&self.root(arr)) {
                            for &member in members.clone().iter() {
                                match self.terms[member].head.clone() {
                                    Head::ConstArray => {
                                        let value = self.terms[member].args[0];
                                        changed |= self.union(id, value);
                                    }
                                    Head::Store => {
                                        let (base, store_idx, value) = (
                                            self.terms[member].args[0],
                                            self.terms[member].args[1],
                                            self.terms[member].args[2],
                                        );
                                        if self.same(idx, store_idx) {
                                            changed |= self.union(id, value);
                                        } else if self.diseq_known(idx, store_idx) {
                                            let base_select = self.register(
                                                &sexpr_list(vec![
                                                    sexpr_atom("select"),
                                                    self.terms[base].expr.clone(),
                                                    self.terms[idx].expr.clone(),
                                                ]),
                                                Some(term.sort.clone()),
                                                0,
                                            );
                                            changed |= self.union(id, base_select);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Head::Ite if term.args.len() == 3 => match self.truth(term.args[0]) {
                        Some(true) => changed |= self.union(id, term.args[1]),
                        Some(false) => changed |= self.union(id, term.args[2]),
                        None => {}
                    },
                    _ => {}
                }
                id += 1;
            }
            // Disequal Bool terms take opposite truths.
            for id in 0..self.terms.len() {
                if self.terms[id].sort != Sort::Bool {
                    continue;
                }
                if let Some(v) = self.truth(id) {
                    let partners: Vec<usize> = self
                        .diseq
                        .iter()
                        .filter_map(|&(a, b)| {
                            if self.same(a, id) {
                                Some(b)
                            } else if self.same(b, id) {
                                Some(a)
                            } else {
                                None
                            }
                        })
                        .collect();
                    for partner in partners {
                        if self.terms[partner].sort == Sort::Bool {
                            let target = if v { self.false_id } else { self.true_id };
                            changed |= self.union(partner, target);
                        }
                    }
                }
            }
            // Forbidden constructors + exhaustiveness.
            let forbidden_snapshot: Vec<(usize, BTreeSet<String>)> = self
                .forbidden
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect();
            for (arg, ctors) in forbidden_snapshot {
                let Sort::Data(dt, _) = self.terms[arg].sort.clone() else {
                    continue;
                };
                let Some(decl) = self.decls.datatype(&dt).cloned() else {
                    continue;
                };
                // Conflict: class holds a forbidden ctor.
                if let Some(members) = classes.get(&self.root(arg)) {
                    for &member in members {
                        if let Head::Ctor(cdt, name) = &self.terms[member].head {
                            if *cdt == dt && ctors.contains(name) {
                                return Err(());
                            }
                        }
                    }
                }
                let remaining: Vec<&CtorDecl> = decl
                    .ctors
                    .iter()
                    .filter(|c| !ctors.contains(&c.name))
                    .collect();
                if remaining.is_empty() {
                    return Err(());
                }
                if remaining.len() == 1 {
                    let ctor_name = remaining[0].name.clone();
                    changed |= self.eta_merge(arg, &dt, &ctor_name);
                }
            }
            // Disequality conflicts, literal conflicts,
            // acyclicity.
            if self.same(self.true_id, self.false_id) {
                return Err(());
            }
            for &(a, b) in &self.diseq.clone() {
                if self.same(a, b) {
                    // Array extensionality disequalities
                    // were already materialized when the
                    // pair was added (see add_array_diseq
                    // callers); a merged disequal pair is
                    // a plain conflict.
                    return Err(());
                }
            }
            for members in classes.values() {
                let mut int_lits: BTreeSet<i128> = BTreeSet::new();
                let mut bv_lits: BTreeSet<String> = BTreeSet::new();
                for &member in members {
                    let term = &self.terms[member];
                    if term.head == Head::Lit {
                        if let Some(atom) = term.expr.atom() {
                            if is_numeral(atom) {
                                if let Some(v) = numeral_value(atom) {
                                    int_lits.insert(v);
                                }
                            } else if atom.starts_with("#b") || atom.starts_with("#x") {
                                bv_lits.insert(format!("{:?}:{}", term.sort, atom));
                            }
                        }
                    }
                }
                if int_lits.len() > 1 {
                    return Err(());
                }
                // Distinct BV literals of the same width.
                let mut by_width: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
                for lit in bv_lits {
                    if let Some((sort, value)) = lit.split_once(':') {
                        by_width
                            .entry(sort.len())
                            .or_default()
                            .insert(value.to_string());
                    }
                }
                // Width is in the sort debug; compare
                // values within identical sort strings.
                let mut seen: BTreeMap<String, String> = BTreeMap::new();
                for &member in members {
                    let term = &self.terms[member];
                    if term.head == Head::Lit {
                        if let Some(atom) = term.expr.atom() {
                            if atom.starts_with("#b") || atom.starts_with("#x") {
                                let key = format!("{:?}", term.sort);
                                match seen.get(&key) {
                                    Some(prev) if prev != atom => return Err(()),
                                    _ => {
                                        seen.insert(key, atom.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                let _ = by_width;
            }
            if self.has_ctor_cycle(&classes) {
                return Err(());
            }
            if !changed {
                return Ok(());
            }
        }
        self.abstracted
            .insert("oracle propagation iteration cap reached".into());
        Ok(())
    }

    fn propagate_bool_op(&mut self, id: usize, op: &str, args: &[usize]) -> bool {
        let mut changed = false;
        let node = self.truth(id);
        match op {
            "not" if args.len() == 1 => {
                if let Some(v) = self.truth(args[0]) {
                    let target = if v { self.false_id } else { self.true_id };
                    changed |= self.union(id, target);
                }
                if let Some(v) = node {
                    let target = if v { self.false_id } else { self.true_id };
                    changed |= self.union(args[0], target);
                }
            }
            "and" => {
                if node == Some(true) {
                    for &arg in args {
                        changed |= self.union(arg, self.true_id);
                    }
                }
                if args.iter().any(|&a| self.truth(a) == Some(false)) {
                    changed |= self.union(id, self.false_id);
                }
                if !args.is_empty() && args.iter().all(|&a| self.truth(a) == Some(true)) {
                    changed |= self.union(id, self.true_id);
                }
            }
            "or" => {
                if node == Some(false) {
                    for &arg in args {
                        changed |= self.union(arg, self.false_id);
                    }
                }
                if args.iter().any(|&a| self.truth(a) == Some(true)) {
                    changed |= self.union(id, self.true_id);
                }
                if !args.is_empty() && args.iter().all(|&a| self.truth(a) == Some(false)) {
                    changed |= self.union(id, self.false_id);
                }
            }
            "=>" if args.len() == 2 => {
                let (a, b) = (self.truth(args[0]), self.truth(args[1]));
                if a == Some(false) || b == Some(true) {
                    changed |= self.union(id, self.true_id);
                }
                if a == Some(true) && b == Some(false) {
                    changed |= self.union(id, self.false_id);
                }
                if node == Some(false) {
                    changed |= self.union(args[0], self.true_id);
                    changed |= self.union(args[1], self.false_id);
                }
                if node == Some(true) && a == Some(true) {
                    changed |= self.union(args[1], self.true_id);
                }
                if node == Some(true) && b == Some(false) {
                    changed |= self.union(args[0], self.false_id);
                }
            }
            "xor" if args.len() == 2 => {
                let (a, b) = (self.truth(args[0]), self.truth(args[1]));
                if let (Some(x), Some(y)) = (a, b) {
                    let target = if x != y { self.true_id } else { self.false_id };
                    changed |= self.union(id, target);
                }
                if let (Some(n), Some(x)) = (node, a) {
                    let target = if n != x { self.true_id } else { self.false_id };
                    changed |= self.union(args[1], target);
                }
                if let (Some(n), Some(y)) = (node, b) {
                    let target = if n != y { self.true_id } else { self.false_id };
                    changed |= self.union(args[0], target);
                }
            }
            _ => {}
        }
        // Disequal Bool terms take opposite truths.
        if self.terms[id].sort == Sort::Bool {
            if let Some(v) = self.truth(id) {
                let partners: Vec<usize> = self
                    .diseq
                    .iter()
                    .filter_map(|&(a, b)| {
                        if self.same(a, id) {
                            Some(b)
                        } else if self.same(b, id) {
                            Some(a)
                        } else {
                            None
                        }
                    })
                    .collect();
                for partner in partners {
                    if self.terms[partner].sort == Sort::Bool {
                        let target = if v { self.false_id } else { self.true_id };
                        changed |= self.union(partner, target);
                    }
                }
            }
        }
        changed
    }

    /// `arg = ctor(selector_1(arg), ...)` when a tester
    /// (or exhaustiveness) fixes the constructor.
    fn eta_merge(&mut self, arg: usize, dt: &str, ctor_name: &str) -> bool {
        let Some(decl) = self.decls.datatype(dt).cloned() else {
            return false;
        };
        let Some(ctor) = decl.ctors.iter().find(|c| c.name == ctor_name) else {
            return false;
        };
        let arg_expr = self.terms[arg].expr.clone();
        let arg_sort = self.terms[arg].sort.clone();
        let ctor_expr = if ctor.fields.is_empty() {
            sexpr_atom(ctor_name)
        } else {
            let mut items = vec![sexpr_atom(ctor_name)];
            for (field, _) in &ctor.fields {
                items.push(sexpr_list(vec![sexpr_atom(field), arg_expr.clone()]));
            }
            sexpr_list(items)
        };
        let ctor_id = self.register(&ctor_expr, Some(arg_sort), 0);
        self.union(arg, ctor_id)
    }

    fn has_ctor_cycle(&self, classes: &BTreeMap<usize, Vec<usize>>) -> bool {
        // Edge class -> field class for constructor terms;
        // a cycle is a finite datatype value containing
        // itself, which does not exist.
        let mut edges: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (root, members) in classes {
            for &member in members {
                if let Head::Ctor(_, _) = self.terms[member].head {
                    for &arg in &self.terms[member].args {
                        if matches!(self.terms[arg].sort, Sort::Data(_, _)) {
                            edges.entry(*root).or_default().push(self.root(arg));
                        }
                    }
                }
            }
        }
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            Visiting,
            Done,
        }
        fn visit(
            node: usize,
            edges: &BTreeMap<usize, Vec<usize>>,
            marks: &mut BTreeMap<usize, Mark>,
        ) -> bool {
            match marks.get(&node) {
                Some(Mark::Visiting) => return true,
                Some(Mark::Done) => return false,
                None => {}
            }
            marks.insert(node, Mark::Visiting);
            if let Some(next) = edges.get(&node) {
                for &n in next {
                    if visit(n, edges, marks) {
                        return true;
                    }
                }
            }
            marks.insert(node, Mark::Done);
            false
        }
        let mut marks = BTreeMap::new();
        edges.keys().any(|&node| visit(node, &edges, &mut marks))
    }

    /// Materialize array extensionality for every
    /// disequal array pair: a fresh index where the
    /// selects differ. Returns true when new terms or
    /// disequalities were added.
    fn materialize_extensionality(&mut self) -> bool {
        let mut changed = false;
        let pairs: Vec<(usize, usize)> = self.diseq.iter().copied().collect();
        for (a, b) in pairs {
            let (Sort::Array(idx_sort, elem_sort), Sort::Array(_, _)) =
                (self.terms[a].sort.clone(), self.terms[b].sort.clone())
            else {
                continue;
            };
            let key = if a < b { (a, b) } else { (b, a) };
            if !self.ext_done.insert(key) {
                continue;
            }
            // A proof skolem constant that appears in
            // this step only as the index of selects of
            // the two disequal arrays is the
            // extensionality witness the proof is using:
            // identify it as such instead of inventing a
            // second witness. Any other occurrence
            // (a constraining premise, another array)
            // disqualifies it, and a declared or literal
            // index never qualifies.
            let mut witness_name: Option<String> = None;
            for id in 0..self.terms.len() {
                let term = &self.terms[id];
                if term.head != Head::Var || term.sort != *idx_sort {
                    continue;
                }
                let Some(name) = term.expr.atom() else {
                    continue;
                };
                if self.decls.vars.contains_key(name) {
                    continue;
                }
                let mut selects_a = false;
                let mut selects_b = false;
                let mut disqualified = false;
                for parent in &self.terms {
                    if !parent.args.contains(&id) {
                        continue;
                    }
                    if parent.head == Head::Select && parent.args.len() == 2 {
                        if self.same(parent.args[0], a) {
                            selects_a = true;
                            continue;
                        }
                        if self.same(parent.args[0], b) {
                            selects_b = true;
                            continue;
                        }
                    }
                    disqualified = true;
                    break;
                }
                if selects_a && selects_b && !disqualified {
                    witness_name = Some(name.to_string());
                    break;
                }
            }
            let index_name = match witness_name {
                Some(name) => {
                    self.abstracted.remove(&format!(
                        "undeclared name `{name}` treated as a fresh constant"
                    ));
                    name
                }
                None => {
                    self.fresh += 1;
                    format!("__cert_fresh_ext_{}", self.fresh)
                }
            };
            // Declare the skolem with a sort expression
            // reconstructed from the index sort when it is
            // a plain sort; registration expected-sort
            // carries the rest.
            if let Some(sort_expr) = sort_expr_of(&idx_sort) {
                self.decls.add_var(&index_name, sort_expr);
            }
            let index = self.register(&sexpr_atom(&index_name), Some(*idx_sort), 0);
            let select_a = self.register(
                &sexpr_list(vec![
                    sexpr_atom("select"),
                    self.terms[a].expr.clone(),
                    sexpr_atom(&index_name),
                ]),
                Some((*elem_sort).clone()),
                0,
            );
            let select_b = self.register(
                &sexpr_list(vec![
                    sexpr_atom("select"),
                    self.terms[b].expr.clone(),
                    sexpr_atom(&index_name),
                ]),
                Some(*elem_sort),
                0,
            );
            let _ = index;
            changed |= self.add_diseq(select_a, select_b);
        }
        changed
    }

    fn search(&mut self, conflict_budget: &mut usize, depth: usize) -> OracleOutcome {
        self.branch_nodes += 1;
        if self.branch_nodes > MAX_BRANCH_NODES || depth > 128 {
            return OracleOutcome::Unknown(format!(
                "ground theory step exceeds the {MAX_BRANCH_NODES}-node oracle branching cap (named boundary)"
            ));
        }
        loop {
            if self.fixpoint().is_err() {
                return OracleOutcome::Unsat;
            }
            if self.materialize_extensionality() {
                continue;
            }
            break;
        }
        // Structural branches.
        if let Some(branches) = self.pending_branch() {
            let mut unknown: Option<String> = None;
            for apply in branches {
                let mut child = self.clone();
                child.branch_nodes = self.branch_nodes;
                apply(&mut child);
                match child.search(conflict_budget, depth + 1) {
                    OracleOutcome::Sat(flags) => return OracleOutcome::Sat(flags),
                    OracleOutcome::Unsat => {}
                    OracleOutcome::Unknown(reason) => unknown = Some(reason),
                }
                self.branch_nodes = child.branch_nodes;
            }
            return match unknown {
                Some(reason) => OracleOutcome::Unknown(reason),
                None => OracleOutcome::Unsat,
            };
        }
        // Equality sharing with Int/FP/BV theories, and
        // merge/disequal branching for other sorts, over
        // argument pairs whose parents must differ.
        match self.sharing_step(conflict_budget) {
            SharingStep::Merged => return self.search(conflict_budget, depth + 1),
            SharingStep::Branch(branches) => {
                let mut unknown: Option<String> = None;
                for apply in branches {
                    let mut child = self.clone();
                    child.branch_nodes = self.branch_nodes;
                    apply(&mut child);
                    match child.search(conflict_budget, depth + 1) {
                        OracleOutcome::Sat(flags) => return OracleOutcome::Sat(flags),
                        OracleOutcome::Unsat => {}
                        OracleOutcome::Unknown(reason) => unknown = Some(reason),
                    }
                    self.branch_nodes = child.branch_nodes;
                }
                return match unknown {
                    Some(reason) => OracleOutcome::Unknown(reason),
                    None => OracleOutcome::Unsat,
                };
            }
            SharingStep::Unknown(reason) => return OracleOutcome::Unknown(reason),
            SharingStep::None => {}
        }
        // Leaf: linear Int arithmetic and FP/BV circuits.
        let lia = self.lia_check(&[]);
        if matches!(lia, TheoryCheck::Unsat) {
            return OracleOutcome::Unsat;
        }
        let circuit = self.circuit_check(None, conflict_budget);
        if matches!(circuit, TheoryCheck::Unsat) {
            return OracleOutcome::Unsat;
        }
        match (lia, circuit) {
            (TheoryCheck::Unknown(reason), _) | (_, TheoryCheck::Unknown(reason)) => {
                OracleOutcome::Unknown(reason)
            }
            _ => OracleOutcome::Sat(self.abstracted.clone()),
        }
    }

    /// One pending structural branch, as a list of
    /// exhaustive alternatives to apply to a cloned
    /// oracle.
    fn pending_branch(&mut self) -> Option<Vec<Box<dyn Fn(&mut Oracle)>>> {
        let classes = self.class_map();
        // Read-over-write with unknown index equality.
        for id in 0..self.terms.len() {
            if self.terms[id].head != Head::Select || self.terms[id].args.len() != 2 {
                continue;
            }
            let (arr, idx) = (self.terms[id].args[0], self.terms[id].args[1]);
            if let Some(members) = classes.get(&self.root(arr)) {
                for &member in members {
                    if self.terms[member].head == Head::Store {
                        let store_idx = self.terms[member].args[1];
                        if !self.same(idx, store_idx) && !self.diseq_known(idx, store_idx) {
                            return Some(vec![
                                Box::new(move |o: &mut Oracle| {
                                    o.union(idx, store_idx);
                                }),
                                Box::new(move |o: &mut Oracle| {
                                    o.add_diseq(idx, store_idx);
                                }),
                            ]);
                        }
                    }
                }
            }
        }
        // Bool connectives with a decided node and
        // undecided arguments.
        for id in 0..self.terms.len() {
            let term = self.terms[id].clone();
            match &term.head {
                Head::BoolOp(op) if op == "and" && self.truth(id) == Some(false) => {
                    if let Some(&arg) = term.args.iter().find(|&&a| self.truth(a).is_none()) {
                        let (t, f) = (self.true_id, self.false_id);
                        return Some(vec![
                            Box::new(move |o: &mut Oracle| {
                                o.union(arg, f);
                            }),
                            Box::new(move |o: &mut Oracle| {
                                o.union(arg, t);
                            }),
                        ]);
                    }
                }
                Head::BoolOp(op) if op == "or" && self.truth(id) == Some(true) => {
                    if let Some(&arg) = term.args.iter().find(|&&a| self.truth(a).is_none()) {
                        let (t, f) = (self.true_id, self.false_id);
                        return Some(vec![
                            Box::new(move |o: &mut Oracle| {
                                o.union(arg, t);
                            }),
                            Box::new(move |o: &mut Oracle| {
                                o.union(arg, f);
                            }),
                        ]);
                    }
                }
                Head::Eq if term.args.len() == 2 && self.truth(id).is_some() => {
                    // Bool equality decided, arguments not:
                    // branch on the first argument's truth.
                    let (a, b) = (term.args[0], term.args[1]);
                    if self.terms[a].sort == Sort::Bool
                        && self.truth(a).is_none()
                        && self.truth(b).is_none()
                    {
                        let (t, f) = (self.true_id, self.false_id);
                        return Some(vec![
                            Box::new(move |o: &mut Oracle| {
                                o.union(a, t);
                            }),
                            Box::new(move |o: &mut Oracle| {
                                o.union(a, f);
                            }),
                        ]);
                    }
                }
                Head::Distinct if self.truth(id) == Some(false) => {
                    for i in 0..term.args.len() {
                        for j in i + 1..term.args.len() {
                            let (a, b) = (term.args[i], term.args[j]);
                            if !self.same(a, b) && !self.diseq_known(a, b) {
                                return Some(vec![
                                    Box::new(move |o: &mut Oracle| {
                                        o.union(a, b);
                                    }),
                                    Box::new(move |o: &mut Oracle| {
                                        o.add_diseq(a, b);
                                    }),
                                ]);
                            }
                        }
                    }
                }
                Head::Ite if term.args.len() == 3 && self.truth(term.args[0]).is_none() => {
                    let cond = term.args[0];
                    let (t, f) = (self.true_id, self.false_id);
                    return Some(vec![
                        Box::new(move |o: &mut Oracle| {
                            o.union(cond, t);
                        }),
                        Box::new(move |o: &mut Oracle| {
                            o.union(cond, f);
                        }),
                    ]);
                }
                _ => {}
            }
        }
        None
    }
}

enum SharingStep {
    None,
    Merged,
    Branch(Vec<Box<dyn Fn(&mut Oracle)>>),
    Unknown(String),
}

fn sort_expr_of(sort: &Sort) -> Option<Sexpr> {
    match sort {
        Sort::Bool => Some(sexpr_atom("Bool")),
        Sort::Int => Some(sexpr_atom("Int")),
        Sort::Bv(w) => Some(sexpr_list(vec![
            sexpr_atom("_"),
            sexpr_atom("BitVec"),
            sexpr_atom(&w.to_string()),
        ])),
        Sort::Fp(eb, sb) => Some(sexpr_list(vec![
            sexpr_atom("_"),
            sexpr_atom("FloatingPoint"),
            sexpr_atom(&eb.to_string()),
            sexpr_atom(&sb.to_string()),
        ])),
        Sort::Array(idx, elem) => Some(sexpr_list(vec![
            sexpr_atom("Array"),
            sort_expr_of(idx)?,
            sort_expr_of(elem)?,
        ])),
        Sort::Data(name, args) if args.is_empty() => Some(sexpr_atom(name)),
        _ => None,
    }
}

enum TheoryCheck {
    Sat,
    Unsat,
    Unknown(String),
}

impl Oracle {
    /// Argument pairs whose parents must take different
    /// values: if the arguments are forced equal by
    /// Int/FP/BV theory, congruence must merge the
    /// parents (and likely conflict); for other sorts,
    /// branch merge/disequal exhaustively.
    fn sharing_step(&mut self, conflict_budget: &mut usize) -> SharingStep {
        let mut candidates: Vec<(usize, usize)> = Vec::new();
        let mut parent_pairs: Vec<(usize, usize)> = self.diseq.iter().copied().collect();
        // Bool parents with opposite truths.
        let bool_terms: Vec<usize> = (0..self.terms.len())
            .filter(|&id| self.terms[id].sort == Sort::Bool && self.truth(id).is_some())
            .collect();
        for &a in &bool_terms {
            for &b in &bool_terms {
                if a < b && self.truth(a) != self.truth(b) {
                    parent_pairs.push((a, b));
                }
            }
        }
        for (p, q) in parent_pairs {
            let (tp, tq) = (self.terms[p].clone(), self.terms[q].clone());
            if tp.head.key().is_none() || tp.head.key() != tq.head.key() {
                continue;
            }
            if tp.args.len() != tq.args.len() || tp.args.is_empty() {
                continue;
            }
            for i in 0..tp.args.len() {
                let others_equal = (0..tp.args.len())
                    .filter(|&j| j != i)
                    .all(|j| self.same(tp.args[j], tq.args[j]));
                if !others_equal {
                    continue;
                }
                let (a, b) = (tp.args[i], tq.args[i]);
                if !self.same(a, b) && !self.diseq_known(a, b) {
                    candidates.push((a, b));
                }
            }
        }
        candidates.sort();
        candidates.dedup();
        if candidates.len() > 64 {
            return SharingStep::Unknown(
                "ground theory step exceeds the equality-sharing candidate cap (named boundary)"
                    .into(),
            );
        }
        for (a, b) in candidates {
            match self.terms[a].sort.clone() {
                Sort::Int => {
                    // Implied equality: both strict
                    // directions infeasible.
                    let diff_ab = self.int_expr_diff(a, b);
                    let lt = self.lia_check(&[LinConstraint::Le(diff_ab, -1)]);
                    let diff_ba = self.int_expr_diff(b, a);
                    let gt = self.lia_check(&[LinConstraint::Le(diff_ba, -1)]);
                    match (lt, gt) {
                        (TheoryCheck::Unsat, TheoryCheck::Unsat) => {
                            self.union(a, b);
                            return SharingStep::Merged;
                        }
                        (TheoryCheck::Unknown(reason), _) | (_, TheoryCheck::Unknown(reason)) => {
                            return SharingStep::Unknown(reason);
                        }
                        _ => {}
                    }
                }
                Sort::Fp(_, _) | Sort::Bv(_) => {
                    // Implied equality: circuit plus
                    // disequality is UNSAT.
                    let diseq_formula = self.term_diseq_formula(a, b);
                    match self.circuit_check(Some(&diseq_formula), conflict_budget) {
                        TheoryCheck::Unsat => {
                            self.union(a, b);
                            return SharingStep::Merged;
                        }
                        TheoryCheck::Unknown(reason) => {
                            return SharingStep::Unknown(reason);
                        }
                        TheoryCheck::Sat => {}
                    }
                }
                Sort::Bool => {
                    if self.truth(a).is_none() {
                        let (t, f) = (self.true_id, self.false_id);
                        return SharingStep::Branch(vec![
                            Box::new(move |o: &mut Oracle| {
                                o.union(a, t);
                            }),
                            Box::new(move |o: &mut Oracle| {
                                o.union(a, f);
                            }),
                        ]);
                    }
                }
                _ => {
                    return SharingStep::Branch(vec![
                        Box::new(move |o: &mut Oracle| {
                            o.union(a, b);
                        }),
                        Box::new(move |o: &mut Oracle| {
                            o.add_diseq(a, b);
                        }),
                    ]);
                }
            }
        }
        SharingStep::None
    }

    /// Bool formula `a != b` over FP bit patterns / BV
    /// terms, for circuit encoding.
    fn term_diseq_formula(&mut self, a: usize, b: usize) -> Sexpr {
        let eq = self.term_eq_formula(a, b);
        sexpr_list(vec![sexpr_atom("not"), eq])
    }

    fn term_eq_formula(&mut self, a: usize, b: usize) -> Sexpr {
        match self.terms[a].sort.clone() {
            Sort::Bool => {
                let ea = self.bool_expr(a);
                let eb = self.bool_expr(b);
                sexpr_list(vec![sexpr_atom("="), ea, eb])
            }
            Sort::Fp(eb, sb) => {
                let pa = self.fp_pattern(a);
                let pb = self.fp_pattern(b);
                fp_eq_formula(&pa, &pb, eb, sb)
            }
            _ => {
                let ba = self.bv_expr(a);
                let bb = self.bv_expr(b);
                sexpr_list(vec![sexpr_atom("="), ba, bb])
            }
        }
    }
}

// ---------- linear Int arithmetic ----------

/// Linear expression over oracle term ids (base Int
/// terms and fresh variables keyed by synthetic ids
/// above the term range) plus a constant.
#[derive(Clone, Debug, Default)]
struct LinExpr {
    coeffs: BTreeMap<usize, i128>,
    constant: i128,
}

impl LinExpr {
    fn constant(c: i128) -> LinExpr {
        LinExpr {
            coeffs: BTreeMap::new(),
            constant: c,
        }
    }
    fn var(id: usize) -> LinExpr {
        LinExpr {
            coeffs: BTreeMap::from([(id, 1)]),
            constant: 0,
        }
    }
    fn add(&self, other: &LinExpr, scale: i128) -> Option<LinExpr> {
        let mut out = self.clone();
        out.constant = out
            .constant
            .checked_add(other.constant.checked_mul(scale)?)?;
        for (var, coeff) in &other.coeffs {
            let entry = out.coeffs.entry(*var).or_insert(0);
            *entry = entry.checked_add(coeff.checked_mul(scale)?)?;
            if *entry == 0 {
                out.coeffs.remove(var);
            }
        }
        Some(out)
    }
    fn scale(&self, factor: i128) -> Option<LinExpr> {
        LinExpr::constant(0).add(self, factor)
    }
    fn is_constant(&self) -> bool {
        self.coeffs.is_empty()
    }
}

#[derive(Clone, Debug)]
enum LinConstraint {
    /// expr <= bound
    Le(LinExpr, i128),
    /// expr != bound
    Ne(LinExpr, i128),
    /// var == |expr| (branching constraint)
    Abs(usize, LinExpr),
}

impl Oracle {
    /// Linear expression for an Int term. Nonlinear
    /// monomials, non-constant div/mod, and `bv2nat`
    /// become fresh variables and record abstraction;
    /// div/mod by a constant and `abs` get exact linking
    /// constraints in `lia_constraints`.
    fn int_expr(&mut self, id: usize) -> LinExpr {
        let term = self.terms[id].clone();
        match &term.head {
            Head::Lit => {
                if let Some(v) = term.expr.atom().and_then(numeral_value) {
                    return LinExpr::constant(v);
                }
                LinExpr::var(id)
            }
            Head::IntOp(op) => match op.as_str() {
                "+" => {
                    let mut acc = LinExpr::constant(0);
                    for &arg in &term.args {
                        let expr = self.int_expr(arg);
                        match acc.add(&expr, 1) {
                            Some(next) => acc = next,
                            None => {
                                self.abstracted.insert(
                                    "integer coefficient overflow in linear expression".into(),
                                );
                                return LinExpr::var(id);
                            }
                        }
                    }
                    acc
                }
                "-" if term.args.len() == 1 => {
                    let expr = self.int_expr(term.args[0]);
                    expr.scale(-1).unwrap_or_else(|| LinExpr::var(id))
                }
                "-" if term.args.len() >= 2 => {
                    let mut acc = self.int_expr(term.args[0]);
                    for &arg in &term.args[1..] {
                        let expr = self.int_expr(arg);
                        match acc.add(&expr, -1) {
                            Some(next) => acc = next,
                            None => return LinExpr::var(id),
                        }
                    }
                    acc
                }
                "*" => {
                    // Constant factor times linear, else a
                    // fresh monomial variable.
                    let mut factor: i128 = 1;
                    let mut linear: Option<LinExpr> = None;
                    for &arg in &term.args {
                        let expr = self.int_expr(arg);
                        if expr.is_constant() {
                            match factor.checked_mul(expr.constant) {
                                Some(next) => factor = next,
                                None => {
                                    self.abstracted
                                        .insert("integer coefficient overflow in product".into());
                                    return LinExpr::var(id);
                                }
                            }
                        } else if linear.is_none() {
                            linear = Some(expr);
                        } else {
                            self.abstracted.insert(
                                "nonlinear integer product abstracted as a fresh variable".into(),
                            );
                            return LinExpr::var(id);
                        }
                    }
                    match linear {
                        None => LinExpr::constant(factor),
                        Some(expr) => expr.scale(factor).unwrap_or_else(|| LinExpr::var(id)),
                    }
                }
                _ => LinExpr::var(id),
            },
            _ => LinExpr::var(id),
        }
    }

    fn int_expr_diff(&mut self, a: usize, b: usize) -> LinExpr {
        let ea = self.int_expr(a);
        let eb = self.int_expr(b);
        ea.add(&eb, -1).unwrap_or_else(|| LinExpr::var(a))
    }

    fn lia_constraints(&mut self, extra: &[LinConstraint]) -> Vec<LinConstraint> {
        let mut out: Vec<LinConstraint> = extra.to_vec();
        // Decided comparison nodes.
        for id in 0..self.terms.len() {
            let term = self.terms[id].clone();
            if let Head::Compare(op) = &term.head {
                if term.args.len() != 2 {
                    continue;
                }
                let Some(value) = self.truth(id) else {
                    continue;
                };
                let diff = self.int_expr_diff(term.args[0], term.args[1]);
                // diff < 0, <= 0, > 0, >= 0 with sign.
                let (expr, bound) = match (op.as_str(), value) {
                    ("<", true) | (">=", false) => (diff, -1),
                    ("<=", true) | (">", false) => (diff, 0),
                    (">", true) | ("<=", false) => (diff.scale(-1).unwrap_or(diff), -1),
                    (">=", true) | ("<", false) => (diff.scale(-1).unwrap_or(diff), 0),
                    _ => continue,
                };
                out.push(LinConstraint::Le(expr, bound));
            }
        }
        // Merged Int terms are equal; disequal Int terms
        // differ.
        let classes = self.class_map();
        for members in classes.values() {
            let int_terms: Vec<usize> = members
                .iter()
                .copied()
                .filter(|&m| self.terms[m].sort == Sort::Int)
                .collect();
            for pair in int_terms.windows(2) {
                let diff = self.int_expr_diff(pair[0], pair[1]);
                if !diff.is_constant() || diff.constant != 0 {
                    out.push(LinConstraint::Le(diff.clone(), 0));
                    if let Some(neg) = diff.scale(-1) {
                        out.push(LinConstraint::Le(neg, 0));
                    }
                }
            }
        }
        for &(a, b) in &self.diseq.clone() {
            if self.terms[a].sort == Sort::Int && self.terms[b].sort == Sort::Int {
                let diff = self.int_expr_diff(a, b);
                out.push(LinConstraint::Ne(diff, 0));
            }
        }
        // div/mod by constant and abs linking.
        for id in 0..self.terms.len() {
            let term = self.terms[id].clone();
            if let Head::IntOp(op) = &term.head {
                match op.as_str() {
                    "div" | "mod" if term.args.len() == 2 => {
                        let divisor = self.int_expr(term.args[1]);
                        if divisor.is_constant() && divisor.constant != 0 {
                            let c = divisor.constant;
                            let dividend = self.int_expr(term.args[0]);
                            // Pair q/r variables keyed by the
                            // dividend term and divisor, so
                            // div and mod of the same pair
                            // share the linking equation.
                            let q = self.fresh_var_id(&format!("div:{}:{}", term.args[0], c));
                            let r = self.fresh_var_id(&format!("mod:{}:{}", term.args[0], c));
                            // dividend = c*q + r, 0 <= r < |c|
                            let mut equation = dividend.clone();
                            if let Some(next) = equation.add(&LinExpr::var(q), -c) {
                                equation = next;
                            }
                            if let Some(next) = equation.add(&LinExpr::var(r), -1) {
                                equation = next;
                            }
                            out.push(LinConstraint::Le(equation.clone(), 0));
                            if let Some(neg) = equation.scale(-1) {
                                out.push(LinConstraint::Le(neg, 0));
                            }
                            out.push(LinConstraint::Le(
                                LinExpr::var(r).scale(-1).unwrap_or_default(),
                                0,
                            ));
                            out.push(LinConstraint::Le(
                                LinExpr::var(r),
                                c.unsigned_abs() as i128 - 1,
                            ));
                            let mine = if op == "div" { q } else { r };
                            let diff = LinExpr::var(id)
                                .add(&LinExpr::var(mine), -1)
                                .unwrap_or_default();
                            out.push(LinConstraint::Le(diff.clone(), 0));
                            if let Some(neg) = diff.scale(-1) {
                                out.push(LinConstraint::Le(neg, 0));
                            }
                        } else {
                            self.abstracted.insert(
                                "integer div/mod by a non-constant or zero abstracted as a fresh variable"
                                    .into(),
                            );
                        }
                    }
                    "abs" if term.args.len() == 1 => {
                        let inner = self.int_expr(term.args[0]);
                        out.push(LinConstraint::Abs(id, inner));
                    }
                    _ => {}
                }
            }
        }
        out
    }

    fn fresh_var_id(&mut self, key: &str) -> usize {
        // Synthetic LIA variables live above the term id
        // range in a side table keyed by name; encode as
        // a large offset plus a hash-free counter stored
        // in the index map under a reserved prefix.
        let map_key = format!("\u{1}lia:{key}");
        if let Some(&id) = self.index.get(&map_key) {
            return id;
        }
        self.fresh += 1;
        let id = usize::MAX / 2 + self.fresh;
        self.index.insert(map_key, id);
        id
    }

    fn lia_check(&mut self, extra: &[LinConstraint]) -> TheoryCheck {
        let constraints = self.lia_constraints(extra);
        lia_feasible(&constraints)
    }
}

// ----- exact rational simplex + integer branching -----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fraction {
    num: i128,
    den: i128,
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    a = a.unsigned_abs() as i128;
    b = b.unsigned_abs() as i128;
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    if a == 0 {
        1
    } else {
        a
    }
}

impl Fraction {
    fn new(num: i128, den: i128) -> Option<Fraction> {
        if den == 0 {
            return None;
        }
        let (num, den) = if den < 0 {
            (num.checked_neg()?, den.checked_neg()?)
        } else {
            (num, den)
        };
        let g = gcd(num, den);
        Some(Fraction {
            num: num / g,
            den: den / g,
        })
    }
    fn int(v: i128) -> Fraction {
        Fraction { num: v, den: 1 }
    }
    fn zero() -> Fraction {
        Fraction::int(0)
    }
    fn is_zero(&self) -> bool {
        self.num == 0
    }
    fn is_integer(&self) -> bool {
        self.den == 1
    }
    fn add(&self, other: Fraction) -> Option<Fraction> {
        Fraction::new(
            self.num
                .checked_mul(other.den)?
                .checked_add(other.num.checked_mul(self.den)?)?,
            self.den.checked_mul(other.den)?,
        )
    }
    fn sub(&self, other: Fraction) -> Option<Fraction> {
        self.add(Fraction {
            num: other.num.checked_neg()?,
            den: other.den,
        })
    }
    fn mul(&self, other: Fraction) -> Option<Fraction> {
        Fraction::new(
            self.num.checked_mul(other.num)?,
            self.den.checked_mul(other.den)?,
        )
    }
    fn div(&self, other: Fraction) -> Option<Fraction> {
        if other.num == 0 {
            return None;
        }
        Fraction::new(
            self.num.checked_mul(other.den)?,
            self.den.checked_mul(other.num)?,
        )
    }
    fn neg(&self) -> Option<Fraction> {
        Some(Fraction {
            num: self.num.checked_neg()?,
            den: self.den,
        })
    }
    fn floor(&self) -> i128 {
        self.num.div_euclid(self.den)
    }
}

/// Feasibility of linear integer constraints. Exact:
/// rational simplex (phase I, Bland's rule) plus
/// branch-and-bound on fractional variables,
/// disequalities, and abs. Caps and coefficient
/// overflow are `Unknown`, never a verdict.
fn lia_feasible(constraints: &[LinConstraint]) -> TheoryCheck {
    // Collect variables.
    let mut vars: Vec<usize> = Vec::new();
    let collect = |expr: &LinExpr, vars: &mut Vec<usize>| {
        for var in expr.coeffs.keys() {
            if !vars.contains(var) {
                vars.push(*var);
            }
        }
    };
    for constraint in constraints {
        match constraint {
            LinConstraint::Le(expr, _) | LinConstraint::Ne(expr, _) => collect(expr, &mut vars),
            LinConstraint::Abs(var, expr) => {
                if !vars.contains(var) {
                    vars.push(*var);
                }
                collect(expr, &mut vars);
            }
        }
    }
    if vars.len() > 40 || constraints.len() > 192 {
        return TheoryCheck::Unknown(format!(
            "linear integer step exceeds the ground-theory cap ({} variables / {} constraints; named boundary)",
            vars.len(),
            constraints.len()
        ));
    }
    let mut nodes = 0usize;
    lia_search(constraints, &vars, &mut nodes)
}

fn lia_search(constraints: &[LinConstraint], vars: &[usize], nodes: &mut usize) -> TheoryCheck {
    *nodes += 1;
    if *nodes > 1024 {
        return TheoryCheck::Unknown(
            "linear integer step exceeds the branch-and-bound node cap (named boundary)".into(),
        );
    }
    // Disequality / abs branching first: each branch
    // replaces the constraint with linear ones.
    for (i, constraint) in constraints.iter().enumerate() {
        match constraint {
            LinConstraint::Ne(expr, bound) => {
                let mut low: Vec<LinConstraint> = constraints.to_vec();
                low[i] = LinConstraint::Le(expr.clone(), bound - 1);
                match lia_search(&low, vars, nodes) {
                    TheoryCheck::Sat => return TheoryCheck::Sat,
                    TheoryCheck::Unknown(reason) => return TheoryCheck::Unknown(reason),
                    TheoryCheck::Unsat => {}
                }
                let mut high: Vec<LinConstraint> = constraints.to_vec();
                let neg = match expr.scale(-1) {
                    Some(neg) => neg,
                    None => return TheoryCheck::Unknown(
                        "integer coefficient overflow in disequality branching (named boundary)"
                            .into(),
                    ),
                };
                high[i] = LinConstraint::Le(neg, -(bound + 1));
                return lia_search(&high, vars, nodes);
            }
            LinConstraint::Abs(var, expr) => {
                // var = expr or var = -expr, with
                // var >= expr and var >= -expr in both.
                for sign in [1i128, -1] {
                    let mut next: Vec<LinConstraint> = constraints.to_vec();
                    next.remove(i);
                    let diff =
                        match LinExpr::var(*var).add(expr, -sign) {
                            Some(diff) => diff,
                            None => return TheoryCheck::Unknown(
                                "integer coefficient overflow in abs branching (named boundary)"
                                    .into(),
                            ),
                        };
                    next.push(LinConstraint::Le(diff.clone(), 0));
                    if let Some(neg) = diff.scale(-1) {
                        next.push(LinConstraint::Le(neg, 0));
                    }
                    match lia_search(&next, vars, nodes) {
                        TheoryCheck::Sat => return TheoryCheck::Sat,
                        TheoryCheck::Unknown(reason) => return TheoryCheck::Unknown(reason),
                        TheoryCheck::Unsat => {}
                    }
                }
                return TheoryCheck::Unsat;
            }
            LinConstraint::Le(_, _) => {}
        }
    }
    let le: Vec<(&LinExpr, i128)> = constraints
        .iter()
        .filter_map(|c| match c {
            LinConstraint::Le(expr, bound) => Some((expr, *bound)),
            _ => None,
        })
        .collect();
    let solution = match simplex_feasible(&le, vars) {
        Ok(solution) => solution,
        Err(reason) => return TheoryCheck::Unknown(reason),
    };
    let Some(solution) = solution else {
        return TheoryCheck::Unsat;
    };
    // Integer branching on a fractional variable.
    for (var, value) in vars.iter().zip(solution.iter()) {
        if !value.is_integer() {
            let floor = value.floor();
            let mut low: Vec<LinConstraint> = constraints.to_vec();
            low.push(LinConstraint::Le(LinExpr::var(*var), floor));
            match lia_search(&low, vars, nodes) {
                TheoryCheck::Sat => return TheoryCheck::Sat,
                TheoryCheck::Unknown(reason) => return TheoryCheck::Unknown(reason),
                TheoryCheck::Unsat => {}
            }
            let mut high: Vec<LinConstraint> = constraints.to_vec();
            high.push(LinConstraint::Le(
                LinExpr::var(*var).scale(-1).unwrap_or_default(),
                -(floor + 1),
            ));
            return lia_search(&high, vars, nodes);
        }
    }
    TheoryCheck::Sat
}

/// Rational feasibility of `expr <= bound` constraints
/// over free variables, by phase-I simplex with exact
/// fractions. `Ok(Some(values))` aligned with `vars`,
/// `Ok(None)` infeasible, `Err` overflow/cap.
fn simplex_feasible(
    constraints: &[(&LinExpr, i128)],
    vars: &[usize],
) -> Result<Option<Vec<Fraction>>, String> {
    let n = vars.len();
    let var_index: BTreeMap<usize, usize> = vars.iter().enumerate().map(|(i, v)| (*v, i)).collect();
    // Rows: sum coeff_i x_i <= bound - constant.
    // x_i = u_i - v_i, u,v >= 0; slack s >= 0.
    // Variables: u (n), v (n), slack (m), artificial (m).
    let m = constraints.len();
    let total = 2 * n + 2 * m;
    let mut tableau: Vec<Vec<Fraction>> = Vec::new();
    let mut rhs: Vec<Fraction> = Vec::new();
    let mut basis: Vec<usize> = Vec::new();
    for (row, (expr, bound)) in constraints.iter().enumerate() {
        let mut coeffs = vec![Fraction::zero(); total];
        for (var, coeff) in &expr.coeffs {
            let Some(&i) = var_index.get(var) else {
                continue;
            };
            coeffs[i] = Fraction::int(*coeff);
            coeffs[n + i] = Fraction::int(-coeff);
        }
        coeffs[2 * n + row] = Fraction::int(1);
        let mut b = bound
            .checked_sub(expr.constant)
            .ok_or("integer overflow in simplex setup (named boundary)")?;
        if b < 0 {
            for coeff in coeffs.iter_mut() {
                *coeff = coeff
                    .neg()
                    .ok_or("integer overflow in simplex setup (named boundary)")?;
            }
            b = -b;
        }
        coeffs[2 * n + m + row] = Fraction::int(1);
        tableau.push(coeffs);
        rhs.push(Fraction::int(b));
        basis.push(2 * n + m + row);
    }
    // Phase I: maximize -sum(artificials).
    let mut cost = vec![Fraction::zero(); total];
    for row in 0..m {
        cost[2 * n + m + row] = Fraction::int(-1);
    }
    let optimum = simplex_maximize(&mut tableau, &mut rhs, &mut basis, &cost)?;
    if optimum.num < 0 {
        return Ok(None);
    }
    // Read off u - v.
    let mut values = vec![Fraction::zero(); total];
    for (row, &basic) in basis.iter().enumerate() {
        values[basic] = rhs[row];
    }
    let mut out = Vec::new();
    for i in 0..n {
        out.push(
            values[i]
                .sub(values[n + i])
                .ok_or("integer overflow reading simplex solution (named boundary)")?,
        );
    }
    Ok(Some(out))
}

/// Primal simplex (Bland's rule) maximizing `cost`
/// subject to tableau rows `x_basis + T x_nonbasic =
/// rhs`, all variables >= 0, starting from a feasible
/// basis. Returns the optimum value.
fn simplex_maximize(
    tableau: &mut [Vec<Fraction>],
    rhs: &mut [Fraction],
    basis: &mut [usize],
    cost: &[Fraction],
) -> Result<Fraction, String> {
    let m = tableau.len();
    let total = cost.len();
    let overflow = || "integer overflow in simplex pivoting (named boundary)".to_string();
    for _iteration in 0..100_000 {
        // Objective row: z + sum obj[j] x_j = obj_rhs.
        let mut obj = vec![Fraction::zero(); total];
        let mut obj_rhs = Fraction::zero();
        for j in 0..total {
            if basis.contains(&j) {
                continue;
            }
            let mut coeff = cost[j].neg().ok_or_else(overflow)?;
            for row in 0..m {
                let cb = cost[basis[row]];
                if !cb.is_zero() && !tableau[row][j].is_zero() {
                    coeff = coeff
                        .add(cb.mul(tableau[row][j]).ok_or_else(overflow)?)
                        .ok_or_else(overflow)?;
                }
            }
            obj[j] = coeff;
        }
        for row in 0..m {
            let cb = cost[basis[row]];
            if !cb.is_zero() {
                obj_rhs = obj_rhs
                    .add(cb.mul(rhs[row]).ok_or_else(overflow)?)
                    .ok_or_else(overflow)?;
            }
        }
        // Bland entering: smallest index with obj < 0.
        let entering = (0..total).find(|&j| !basis.contains(&j) && obj[j].num < 0);
        let Some(entering) = entering else {
            return Ok(obj_rhs);
        };
        // Leaving: minimum ratio, Bland tie-break on
        // smallest basis variable.
        let mut leaving: Option<usize> = None;
        let mut best_ratio: Option<Fraction> = None;
        for row in 0..m {
            let coeff = tableau[row][entering];
            if coeff.num > 0 {
                let ratio = rhs[row].div(coeff).ok_or_else(overflow)?;
                let better = match best_ratio {
                    None => true,
                    Some(best) => {
                        ratio.sub(best).map(|d| d.num < 0).unwrap_or(false)
                            || (ratio == best && basis[row] < basis[leaving.unwrap_or(row)])
                    }
                };
                if better {
                    best_ratio = Some(ratio);
                    leaving = Some(row);
                }
            }
        }
        let Some(leaving) = leaving else {
            // Unbounded; phase I objective is bounded
            // above by 0, so this is an internal error
            // treated as unknown.
            return Err("simplex objective unbounded in phase I (named boundary)".into());
        };
        // Pivot.
        let pivot = tableau[leaving][entering];
        for j in 0..total {
            tableau[leaving][j] = tableau[leaving][j].div(pivot).ok_or_else(overflow)?;
        }
        rhs[leaving] = rhs[leaving].div(pivot).ok_or_else(overflow)?;
        for row in 0..m {
            if row == leaving {
                continue;
            }
            let factor = tableau[row][entering];
            if factor.is_zero() {
                continue;
            }
            for j in 0..total {
                let delta = factor.mul(tableau[leaving][j]).ok_or_else(overflow)?;
                tableau[row][j] = tableau[row][j].sub(delta).ok_or_else(overflow)?;
            }
            let delta = factor.mul(rhs[leaving]).ok_or_else(overflow)?;
            rhs[row] = rhs[row].sub(delta).ok_or_else(overflow)?;
        }
        basis[leaving] = entering;
    }
    Err("simplex iteration cap reached (named boundary)".into())
}

// ---------- FP bit-pattern / BV circuits ----------

fn bv_lit(value: u128, width: usize) -> Sexpr {
    sexpr_atom(&format!("#b{value:0width$b}"))
}

fn extract_expr(p: &Sexpr, hi: usize, lo: usize) -> Sexpr {
    sexpr_list(vec![
        sexpr_list(vec![
            sexpr_atom("_"),
            sexpr_atom("extract"),
            sexpr_atom(&hi.to_string()),
            sexpr_atom(&lo.to_string()),
        ]),
        p.clone(),
    ])
}

fn op_expr(op: &str, args: Vec<Sexpr>) -> Sexpr {
    sexpr_list(std::iter::once(sexpr_atom(op)).chain(args).collect())
}

fn fp_sign(p: &Sexpr, eb: usize, sb: usize) -> Sexpr {
    extract_expr(p, eb + sb - 1, eb + sb - 1)
}
fn fp_exp(p: &Sexpr, eb: usize, sb: usize) -> Sexpr {
    extract_expr(p, eb + sb - 2, sb - 1)
}
fn fp_frac(p: &Sexpr, sb: usize) -> Sexpr {
    extract_expr(p, sb - 2, 0)
}
fn fp_is_nan(p: &Sexpr, eb: usize, sb: usize) -> Sexpr {
    op_expr(
        "and",
        vec![
            op_expr("=", vec![fp_exp(p, eb, sb), bv_lit((1u128 << eb) - 1, eb)]),
            op_expr(
                "not",
                vec![op_expr("=", vec![fp_frac(p, sb), bv_lit(0, sb - 1)])],
            ),
        ],
    )
}
fn fp_is_zero(p: &Sexpr, eb: usize, sb: usize) -> Sexpr {
    op_expr(
        "and",
        vec![
            op_expr("=", vec![fp_exp(p, eb, sb), bv_lit(0, eb)]),
            op_expr("=", vec![fp_frac(p, sb), bv_lit(0, sb - 1)]),
        ],
    )
}

/// SMT-LIB FP equality over bit patterns: all NaNs are
/// equal, `+0` and `-0` differ.
fn fp_eq_formula(pa: &Sexpr, pb: &Sexpr, eb: usize, sb: usize) -> Sexpr {
    op_expr(
        "or",
        vec![
            op_expr("and", vec![fp_is_nan(pa, eb, sb), fp_is_nan(pb, eb, sb)]),
            op_expr("=", vec![pa.clone(), pb.clone()]),
        ],
    )
}

/// `fp.eq`: NaN unequal to everything, zeros equal.
fn fp_eq_atom_formula(pa: &Sexpr, pb: &Sexpr, eb: usize, sb: usize) -> Sexpr {
    op_expr(
        "and",
        vec![
            op_expr("not", vec![fp_is_nan(pa, eb, sb)]),
            op_expr("not", vec![fp_is_nan(pb, eb, sb)]),
            op_expr(
                "or",
                vec![
                    op_expr("=", vec![pa.clone(), pb.clone()]),
                    op_expr("and", vec![fp_is_zero(pa, eb, sb), fp_is_zero(pb, eb, sb)]),
                ],
            ),
        ],
    )
}

fn fp_lt_formula(pa: &Sexpr, pb: &Sexpr, eb: usize, sb: usize) -> Sexpr {
    let w = eb + sb;
    let sign_a = op_expr("=", vec![fp_sign(pa, eb, sb), bv_lit(1, 1)]);
    let sign_b = op_expr("=", vec![fp_sign(pb, eb, sb), bv_lit(1, 1)]);
    let mag_a = extract_expr(pa, w - 2, 0);
    let mag_b = extract_expr(pb, w - 2, 0);
    op_expr(
        "and",
        vec![
            op_expr("not", vec![fp_is_nan(pa, eb, sb)]),
            op_expr("not", vec![fp_is_nan(pb, eb, sb)]),
            op_expr(
                "or",
                vec![
                    op_expr(
                        "and",
                        vec![
                            sign_a.clone(),
                            op_expr("not", vec![sign_b.clone()]),
                            op_expr(
                                "not",
                                vec![op_expr(
                                    "and",
                                    vec![fp_is_zero(pa, eb, sb), fp_is_zero(pb, eb, sb)],
                                )],
                            ),
                        ],
                    ),
                    op_expr(
                        "and",
                        vec![
                            op_expr("not", vec![sign_a.clone()]),
                            op_expr("not", vec![sign_b.clone()]),
                            op_expr("bvult", vec![mag_a.clone(), mag_b.clone()]),
                        ],
                    ),
                    op_expr(
                        "and",
                        vec![sign_a, sign_b, op_expr("bvult", vec![mag_b, mag_a])],
                    ),
                ],
            ),
        ],
    )
}

impl Oracle {
    /// Bit-pattern expression for an FP term. Exact for
    /// variables, literals, abs/neg/min/max, and
    /// `to_fp` from bits; arithmetic and other
    /// conversions are fresh patterns (abstraction was
    /// recorded at registration).
    fn fp_pattern(&mut self, id: usize) -> Sexpr {
        let term = self.terms[id].clone();
        let Sort::Fp(eb, sb) = term.sort else {
            return sexpr_atom(&format!("__cert_fp_{id}"));
        };
        let w = eb + sb;
        match &term.head {
            Head::Lit => {
                let items = term.expr.items();
                if items.len() == 4 && items[0].is_atom("fp") {
                    // (fp #bs #be #bf)
                    let bits: String = items[1..]
                        .iter()
                        .filter_map(|e| e.atom())
                        .filter_map(|a| a.strip_prefix("#b"))
                        .collect();
                    if bits.len() == w {
                        return sexpr_atom(&format!("#b{bits}"));
                    }
                }
                if items.len() == 4 && items[0].is_atom("_") {
                    let name = items[1].atom().unwrap_or("");
                    let sign = if name.starts_with('-') { 1u128 } else { 0 };
                    let value = match name {
                        "+zero" | "-zero" => Some(sign << (w - 1)),
                        "+oo" | "-oo" => {
                            Some((sign << (w - 1)) | (((1u128 << eb) - 1) << (sb - 1)))
                        }
                        _ => None,
                    };
                    if let Some(value) = value {
                        return bv_lit(value, w);
                    }
                    // NaN constant: fresh pattern,
                    // constrained isNaN in circuit_check.
                }
                sexpr_atom(&format!("__cert_fp_{id}"))
            }
            Head::FpOp(op) if op == "fp.abs" && term.args.len() == 1 => {
                let p = self.fp_pattern(term.args[0]);
                op_expr("bvand", vec![p, bv_lit((1u128 << (w - 1)) - 1, w)])
            }
            Head::FpOp(op) if op == "fp.neg" && term.args.len() == 1 => {
                let p = self.fp_pattern(term.args[0]);
                op_expr("bvxor", vec![p, bv_lit(1u128 << (w - 1), w)])
            }
            Head::FpOp(op) if (op == "fp.min" || op == "fp.max") && term.args.len() == 2 => {
                let pa = self.fp_pattern(term.args[0]);
                let pb = self.fp_pattern(term.args[1]);
                let lt_ab = fp_lt_formula(&pa, &pb, eb, sb);
                let lt_ba = fp_lt_formula(&pb, &pa, eb, sb);
                let sign_a = op_expr("=", vec![fp_sign(&pa, eb, sb), bv_lit(1, 1)]);
                let equal_case = if op == "fp.min" {
                    // min(+0, -0) = -0.
                    op_expr("ite", vec![sign_a, pa.clone(), pb.clone()])
                } else {
                    // max(+0, -0) = +0.
                    op_expr("ite", vec![sign_a, pb.clone(), pa.clone()])
                };
                let (lt_case, gt_case) = if op == "fp.min" {
                    (pa.clone(), pb.clone())
                } else {
                    (pb.clone(), pa.clone())
                };
                op_expr(
                    "ite",
                    vec![
                        fp_is_nan(&pa, eb, sb),
                        pb.clone(),
                        op_expr(
                            "ite",
                            vec![
                                fp_is_nan(&pb, eb, sb),
                                pa.clone(),
                                op_expr(
                                    "ite",
                                    vec![
                                        lt_ab,
                                        lt_case,
                                        op_expr("ite", vec![lt_ba, gt_case, equal_case]),
                                    ],
                                ),
                            ],
                        ),
                    ],
                )
            }
            Head::FpOp(op) if op == "to_fp" && term.args.len() == 1 => self.bv_expr(term.args[0]),
            Head::Ite if term.args.len() == 3 => match self.truth(term.args[0]) {
                Some(true) => self.fp_pattern(term.args[1]),
                Some(false) => self.fp_pattern(term.args[2]),
                None => {
                    let cond = self.bool_expr(term.args[0]);
                    let then_p = self.fp_pattern(term.args[1]);
                    let else_p = self.fp_pattern(term.args[2]);
                    op_expr("ite", vec![cond, then_p, else_p])
                }
            },
            _ => sexpr_atom(&format!("__cert_fp_{id}")),
        }
    }

    /// BV expression for a BV term, exact for literals,
    /// declared variables, BV operators the blaster
    /// supports, and `fp.to_ieee_bv`; other terms are
    /// fresh variables linked by merged-class equalities.
    fn bv_expr(&mut self, id: usize) -> Sexpr {
        let term = self.terms[id].clone();
        match &term.head {
            Head::Lit => term.expr.clone(),
            Head::Var => {
                if let Some(name) = term.expr.atom() {
                    if self.decls.vars.contains_key(name) {
                        return sexpr_atom(name);
                    }
                }
                sexpr_atom(&format!("__cert_bv_{id}"))
            }
            Head::FpOp(op) if op == "fp.to_ieee_bv" && term.args.len() == 1 => {
                self.fp_pattern(term.args[0])
            }
            Head::Ite if term.args.len() == 3 => match self.truth(term.args[0]) {
                Some(true) => self.bv_expr(term.args[1]),
                Some(false) => self.bv_expr(term.args[2]),
                None => {
                    let cond = self.bool_expr(term.args[0]);
                    let then_b = self.bv_expr(term.args[1]);
                    let else_b = self.bv_expr(term.args[2]);
                    op_expr("ite", vec![cond, then_b, else_b])
                }
            },
            Head::BvOp(op) => {
                let items = term.expr.items();
                if items.len() >= 2 && items[0].head() == Some("_") {
                    // Indexed operator: ((_ extract hi lo) x)
                    let arg = self.bv_expr(term.args[0]);
                    return sexpr_list(vec![items[0].clone(), arg]);
                }
                let _ = op;
                let args: Vec<Sexpr> = term.args.iter().map(|&a| self.bv_expr(a)).collect();
                op_expr(term.expr.head().unwrap_or("bvand"), args)
            }
            _ => sexpr_atom(&format!("__cert_bv_{id}")),
        }
    }

    /// Bool formula for a Bool term, for circuit
    /// encoding. Theory atoms that the circuit cannot
    /// express (Int comparisons, testers) become fresh
    /// Bool variables and record abstraction when their
    /// truth is not already decided by the oracle.
    fn bool_expr(&mut self, id: usize) -> Sexpr {
        let term = self.terms[id].clone();
        match &term.head {
            Head::Lit => term.expr.clone(),
            Head::Var => {
                if let Some(name) = term.expr.atom() {
                    if self.decls.vars.contains_key(name) {
                        return sexpr_atom(name);
                    }
                }
                sexpr_atom(&format!("__cert_bool_{id}"))
            }
            Head::BoolOp(op) if matches!(op.as_str(), "and" | "or" | "not" | "=>" | "xor") => {
                let args: Vec<Sexpr> = term.args.iter().map(|&a| self.bool_expr(a)).collect();
                op_expr(op, args)
            }
            Head::Eq if term.args.len() == 2 => {
                match self.terms[term.args[0]].sort {
                    Sort::Bool => {
                        let a = self.bool_expr(term.args[0]);
                        let b = self.bool_expr(term.args[1]);
                        op_expr("=", vec![a, b])
                    }
                    Sort::Fp(_, _) | Sort::Bv(_) => {
                        self.term_eq_formula(term.args[0], term.args[1])
                    }
                    // Int/array/datatype equality is the
                    // oracle's, not the circuit's: fresh
                    // Bool variable linked by decided-node
                    // unit formulas.
                    _ => sexpr_atom(&format!("__cert_bool_{id}")),
                }
            }
            Head::FpAtom(_) => self.fp_atom_formula(id),
            Head::BvCompare(op) => {
                if op == "bitOf" {
                    let items = term.expr.items();
                    let arg = self.bv_expr(term.args[0]);
                    sexpr_list(vec![items[0].clone(), arg])
                } else {
                    let a = self.bv_expr(term.args[0]);
                    let b = self.bv_expr(term.args[1]);
                    op_expr(op, vec![a, b])
                }
            }
            Head::Ite if term.args.len() == 3 => {
                let cond = self.bool_expr(term.args[0]);
                let then_b = self.bool_expr(term.args[1]);
                let else_b = self.bool_expr(term.args[2]);
                op_expr("ite", vec![cond, then_b, else_b])
            }
            _ => {
                // Fresh Bool variable for the node's
                // truth; oracle propagation/branching and
                // decided-node unit formulas link it to
                // the node's theory meaning.
                sexpr_atom(&format!("__cert_bool_{id}"))
            }
        }
    }

    fn fp_atom_formula(&mut self, id: usize) -> Sexpr {
        let term = self.terms[id].clone();
        let Head::FpAtom(op) = &term.head else {
            return sexpr_atom(&format!("__cert_bool_{id}"));
        };
        let Some(Sort::Fp(eb, sb)) = term.args.first().map(|&a| self.terms[a].sort.clone()) else {
            self.abstracted.insert(format!(
                "FP predicate `{op}` with unknown format abstracted"
            ));
            return sexpr_atom(&format!("__cert_bool_{id}"));
        };
        if sb < 2 || eb == 0 || eb + sb > 256 {
            self.abstracted
                .insert(format!("FP format {eb}/{sb} outside circuit encoding"));
            return sexpr_atom(&format!("__cert_bool_{id}"));
        }
        let pa = self.fp_pattern(term.args[0]);
        match op.as_str() {
            "fp.isNaN" => fp_is_nan(&pa, eb, sb),
            "fp.isInfinite" => op_expr(
                "and",
                vec![
                    op_expr(
                        "=",
                        vec![fp_exp(&pa, eb, sb), bv_lit((1u128 << eb) - 1, eb)],
                    ),
                    op_expr("=", vec![fp_frac(&pa, sb), bv_lit(0, sb - 1)]),
                ],
            ),
            "fp.isZero" => fp_is_zero(&pa, eb, sb),
            "fp.isSubnormal" => op_expr(
                "and",
                vec![
                    op_expr("=", vec![fp_exp(&pa, eb, sb), bv_lit(0, eb)]),
                    op_expr(
                        "not",
                        vec![op_expr("=", vec![fp_frac(&pa, sb), bv_lit(0, sb - 1)])],
                    ),
                ],
            ),
            "fp.isNormal" => op_expr(
                "and",
                vec![
                    op_expr(
                        "not",
                        vec![op_expr("=", vec![fp_exp(&pa, eb, sb), bv_lit(0, eb)])],
                    ),
                    op_expr(
                        "not",
                        vec![op_expr(
                            "=",
                            vec![fp_exp(&pa, eb, sb), bv_lit((1u128 << eb) - 1, eb)],
                        )],
                    ),
                ],
            ),
            "fp.isPositive" => op_expr(
                "and",
                vec![
                    op_expr("=", vec![fp_sign(&pa, eb, sb), bv_lit(0, 1)]),
                    op_expr("not", vec![fp_is_nan(&pa, eb, sb)]),
                ],
            ),
            "fp.isNegative" => op_expr(
                "and",
                vec![
                    op_expr("=", vec![fp_sign(&pa, eb, sb), bv_lit(1, 1)]),
                    op_expr("not", vec![fp_is_nan(&pa, eb, sb)]),
                ],
            ),
            "fp.eq" | "fp.lt" | "fp.leq" | "fp.gt" | "fp.geq" if term.args.len() == 2 => {
                let pb = self.fp_pattern(term.args[1]);
                match op.as_str() {
                    "fp.eq" => fp_eq_atom_formula(&pa, &pb, eb, sb),
                    "fp.lt" => fp_lt_formula(&pa, &pb, eb, sb),
                    "fp.gt" => fp_lt_formula(&pb, &pa, eb, sb),
                    "fp.leq" => op_expr(
                        "or",
                        vec![
                            fp_lt_formula(&pa, &pb, eb, sb),
                            fp_eq_atom_formula(&pa, &pb, eb, sb),
                        ],
                    ),
                    _ => op_expr(
                        "or",
                        vec![
                            fp_lt_formula(&pb, &pa, eb, sb),
                            fp_eq_atom_formula(&pa, &pb, eb, sb),
                        ],
                    ),
                }
            }
            _ => {
                self.abstracted.insert(format!(
                    "FP predicate `{op}` abstracted in circuit encoding"
                ));
                sexpr_atom(&format!("__cert_bool_{id}"))
            }
        }
    }

    /// FP/BV circuit consistency: decided FP/BV atoms,
    /// merged-class equalities, and disequalities,
    /// bit-blasted and decided by CDCL.
    fn circuit_check(&mut self, extra: Option<&Sexpr>, conflict_budget: &mut usize) -> TheoryCheck {
        // Blaster declarations: declared Bool/BV vars,
        // per-term pattern/fresh variables.
        let empty = BTreeMap::new();
        let mut decls: BTreeMap<String, DeclSort> = BTreeMap::new();
        for (name, sort_form) in &self.decls.vars {
            match parse_sort(sort_form, &empty) {
                Sort::Bool => {
                    decls.insert(name.clone(), DeclSort::Bool);
                }
                Sort::Bv(w) => {
                    decls.insert(name.clone(), DeclSort::Bv(w));
                }
                _ => {}
            }
        }
        for id in 0..self.terms.len() {
            // Variable terms appear in formulas under
            // their own names; other terms under
            // per-term fresh pattern variables.
            let var_name = if self.terms[id].head == Head::Var {
                self.terms[id].expr.atom().map(str::to_string)
            } else {
                None
            };
            match self.terms[id].sort {
                Sort::Fp(eb, sb) => {
                    decls.insert(format!("__cert_fp_{id}"), DeclSort::Bv(eb + sb));
                    if let Some(name) = var_name {
                        decls.insert(name, DeclSort::Bv(eb + sb));
                    }
                }
                Sort::Bv(w) => {
                    decls.insert(format!("__cert_bv_{id}"), DeclSort::Bv(w));
                    if let Some(name) = var_name {
                        decls.insert(name, DeclSort::Bv(w));
                    }
                }
                Sort::Bool => {
                    decls.insert(format!("__cert_bool_{id}"), DeclSort::Bool);
                    if let Some(name) = var_name {
                        decls.insert(name, DeclSort::Bool);
                    }
                }
                _ => {}
            }
        }
        let mut formulas: Vec<Sexpr> = Vec::new();
        // Decided atoms and Bool nodes.
        for id in 0..self.terms.len() {
            let term = self.terms[id].clone();
            let Some(value) = self.truth(id) else {
                continue;
            };
            let formula = match &term.head {
                Head::FpAtom(_) => Some(self.fp_atom_formula(id)),
                Head::BvCompare(_) => Some(self.bool_expr(id)),
                Head::Eq if term.args.len() == 2 => match self.terms[term.args[0]].sort {
                    Sort::Fp(_, _) | Sort::Bv(_) | Sort::Bool => Some(self.bool_expr(id)),
                    _ => None,
                },
                Head::Distinct
                    if term
                        .args
                        .first()
                        .map(|&a| {
                            matches!(
                                self.terms[a].sort,
                                Sort::Fp(_, _) | Sort::Bv(_) | Sort::Bool
                            )
                        })
                        .unwrap_or(false) =>
                {
                    let mut eqs = Vec::new();
                    for i in 0..term.args.len() {
                        for j in i + 1..term.args.len() {
                            eqs.push(self.term_eq_formula(term.args[i], term.args[j]));
                        }
                    }
                    if value {
                        Some(op_expr(
                            "and",
                            eqs.into_iter().map(|eq| op_expr("not", vec![eq])).collect(),
                        ))
                    } else {
                        Some(op_expr("or", eqs))
                    }
                }
                Head::BoolOp(_)
                | Head::Var
                | Head::Select
                | Head::Selector(_, _)
                | Head::App(_)
                    if term.sort == Sort::Bool =>
                {
                    Some(self.bool_expr(id))
                }
                _ => None,
            };
            if let Some(formula) = formula {
                formulas.push(if value {
                    formula
                } else {
                    op_expr("not", vec![formula])
                });
            }
        }
        // NaN constant patterns are constrained NaN.
        for id in 0..self.terms.len() {
            let term = self.terms[id].clone();
            if term.head == Head::Lit {
                let items = term.expr.items();
                if items.len() == 4 && items[0].is_atom("_") && items[1].atom() == Some("NaN") {
                    if let Sort::Fp(eb, sb) = term.sort {
                        let pattern = self.fp_pattern(id);
                        formulas.push(fp_is_nan(&pattern, eb, sb));
                    }
                }
            }
        }
        // Merged-class equalities (FP/BV/Bool).
        let classes = self.class_map();
        for members in classes.values() {
            let relevant: Vec<usize> = members
                .iter()
                .copied()
                .filter(|&m| {
                    matches!(
                        self.terms[m].sort,
                        Sort::Fp(_, _) | Sort::Bv(_) | Sort::Bool
                    )
                })
                .collect();
            for pair in relevant.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if self.terms[a].sort != self.terms[b].sort {
                    continue;
                }
                let formula = if self.terms[a].sort == Sort::Bool {
                    let ea = self.bool_expr(a);
                    let eb = self.bool_expr(b);
                    op_expr("=", vec![ea, eb])
                } else {
                    self.term_eq_formula(a, b)
                };
                formulas.push(formula);
            }
        }
        // Disequalities (FP/BV/Bool).
        for &(a, b) in &self.diseq.clone() {
            if self.terms[a].sort != self.terms[b].sort {
                continue;
            }
            let formula = match self.terms[a].sort {
                Sort::Fp(_, _) | Sort::Bv(_) => Some(self.term_diseq_formula(a, b)),
                Sort::Bool => {
                    let ea = self.bool_expr(a);
                    let eb = self.bool_expr(b);
                    Some(op_expr("not", vec![op_expr("=", vec![ea, eb])]))
                }
                _ => None,
            };
            if let Some(formula) = formula {
                formulas.push(formula);
            }
        }
        if let Some(extra) = extra {
            formulas.push(extra.clone());
        }
        if formulas.is_empty() {
            return TheoryCheck::Sat;
        }
        let mut blaster = Blaster::new(&decls);
        for formula in &formulas {
            match blaster.eval_bool(formula) {
                Ok(lit) => blaster.clause(&[lit]),
                Err(reason) => return TheoryCheck::Unknown(reason),
            }
        }
        if blaster.overflow {
            return TheoryCheck::Unknown(
                "FP/BV circuit exceeds the encoding cap (named boundary)".into(),
            );
        }
        match cdcl_solve_model(&blaster.clauses, blaster.nvars, conflict_budget) {
            Some(None) => TheoryCheck::Unsat,
            Some(Some(_)) => TheoryCheck::Sat,
            None => TheoryCheck::Unknown(
                "FP/BV circuit exceeds the SAT conflict budget for this certificate (named boundary)"
                    .into(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clause(text: &str) -> Vec<Sexpr> {
        parse_sexprs(text)
            .expect("parse")
            .into_iter()
            .map(|e| normalize(&e))
            .collect()
    }

    fn entails(decls_text: &str, premises: &[&str], conclusion: &str) -> Result<bool, String> {
        let decls = TheoryDecls::from_query_text(decls_text);
        let premises: Vec<Vec<Sexpr>> = premises.iter().map(|p| clause(p)).collect();
        let mut budget = 1_000_000usize;
        check_ground_theory_step(&decls, &premises, &clause(conclusion), &mut budget)
    }

    const INT_DECLS: &str = "(declare-const x Int) (declare-const y Int) \
        (declare-fun f (Int) Int)";
    const ARRAY_DECLS: &str = "(declare-const a (Array Int Int)) \
        (declare-const b (Array Int Int)) (declare-const i Int) \
        (declare-const j Int) (declare-const k Int)";
    const FP_DECLS: &str = "(declare-const x (_ FloatingPoint 8 24)) \
        (declare-const y (_ FloatingPoint 8 24)) \
        (declare-fun g ((_ FloatingPoint 8 24)) Int)";
    const DT_DECLS: &str = "(declare-datatypes ((Lst 0)) \
        (((nil) (cons (head Int) (tail Lst))))) \
        (declare-const xs Lst) (declare-const ys Lst)";

    #[test]
    fn int_lemmas_check_and_mutations_fail() {
        // Valid, then mutated twin that must not entail.
        let cases: &[(&[&str], &str, &str)] = &[
            (&["(> x 3)", "(<= x y)"], "(> y 3)", "(> y 4)"),
            (&[], "(not (<= y 3)) (< y 4)", "(not (<= y 3)) (< y 3)"),
            (&["(= (* 2 x) 4)"], "(= x 2)", "(= x 3)"),
            (
                // Parity: no integer x with 2x = 3, stated
                // as a clause so the mutation is meaningful.
                &[],
                "(not (= (* 2 x) 3))",
                "(not (= (* 2 x) 4))",
            ),
            (
                &["(= (div x 2) 3)", "(= (mod x 2) 1)"],
                "(= x 7)",
                "(= x 8)",
            ),
            (&["(= (abs x) 3)", "(< x 0)"], "(= x (- 3))", "(= x 3)"),
            (
                // Equality sharing: x = y forced by
                // arithmetic, so f x = f y.
                &["(<= x y)", "(>= x y)"],
                "(= (f x) (f y))",
                "(= x 0)",
            ),
            (&["(distinct x y 3)"], "(not (= x y))", "(= x 3)"),
        ];
        for (premises, valid, mutated) in cases {
            assert_eq!(
                entails(INT_DECLS, premises, valid),
                Ok(true),
                "valid Int lemma must check: {valid}"
            );
            assert_eq!(
                entails(INT_DECLS, premises, mutated),
                Ok(false),
                "mutated Int lemma must not entail: {mutated}"
            );
        }
        // Nonlinear: abstracted, unchecked named -- never
        // a verdict either way.
        let err =
            entails(INT_DECLS, &["(= (* x x) 2)"], "false").expect_err("nonlinear abstracted");
        assert!(err.contains("nonlinear"), "{err}");
    }

    #[test]
    fn array_lemmas_check_and_mutations_fail() {
        let cases: &[(&[&str], &str, &str)] = &[
            (
                &["(distinct i j)"],
                "(= (select (store a i 1) j) (select a j))",
                "(= (select (store a i 1) j) 1)",
            ),
            (
                &[],
                "(= (select (store a i 1) i) 1)",
                "(= (select (store a i 1) i) 2)",
            ),
            (
                &["(= a b)"],
                "(= (select a 3) (select b 3))",
                "(not (= (select a 3) (select b 3)))",
            ),
            (
                &[],
                "(= (select ((as const (Array Int Int)) 5) i) 5)",
                "(= (select ((as const (Array Int Int)) 5) i) 6)",
            ),
            (
                // Extensionality does not pin a named index.
                &["(not (= a b))"],
                "(not (= a b))",
                "(not (= (select a k) (select b k)))",
            ),
            (
                &["(forall ((t Int)) (= (select a t) (select b t)))"],
                "(= (select a 3) (select b 3))",
                "(not (= (select a 3) (select b 3)))",
            ),
        ];
        for (premises, valid, mutated) in cases {
            assert_eq!(
                entails(ARRAY_DECLS, premises, valid),
                Ok(true),
                "valid array lemma must check: {valid}"
            );
            // The quantified mutated case is abstracted
            // (instantiation is incomplete), so it is
            // unchecked rather than a genuine failure.
            let got = entails(ARRAY_DECLS, premises, mutated);
            assert!(
                got == Ok(false) || got.is_err(),
                "mutated array lemma must not entail: {mutated}: {got:?}"
            );
        }
    }

    #[test]
    fn datatype_lemmas_check_and_mutations_fail() {
        let cases: &[(&[&str], &str, &str)] = &[
            (&["((_ is cons) xs)"], "(not ((_ is nil) xs))", "(= xs nil)"),
            (&[], "(= (head (cons 3 xs)) 3)", "(= (head (cons 3 xs)) 4)"),
            (
                &["((_ is cons) xs)"],
                "(= xs (cons (head xs) (tail xs)))",
                "(= xs nil)",
            ),
            (
                // Acyclicity: no finite list is its own tail.
                &[],
                "(not (= xs (cons 1 xs)))",
                "(not (= xs (cons 1 ys)))",
            ),
            (
                // Injectivity of constructor fields.
                &["(= (cons 1 xs) (cons 1 ys))"],
                "(= xs ys)",
                "(= xs nil)",
            ),
            (
                &["(= xs (cons 1 nil))"],
                "(= (tail xs) nil)",
                "(= (tail xs) xs)",
            ),
        ];
        for (premises, valid, mutated) in cases {
            assert_eq!(
                entails(DT_DECLS, premises, valid),
                Ok(true),
                "valid datatype lemma must check: {valid}"
            );
            assert_eq!(
                entails(DT_DECLS, premises, mutated),
                Ok(false),
                "mutated datatype lemma must not entail: {mutated}"
            );
        }
    }

    #[test]
    fn fp_lemmas_check_and_mutations_fail() {
        let cases: &[(&[&str], &str, &str)] = &[
            (&["(fp.isNaN x)"], "(not (fp.eq x x))", "(fp.eq x x)"),
            (&[], "(not (fp.lt x x))", "(fp.lt x x)"),
            (
                &[],
                "(fp.eq (_ +zero 8 24) (_ -zero 8 24))",
                "(= (_ +zero 8 24) (_ -zero 8 24))",
            ),
            (
                &[],
                "(= (_ NaN 8 24) (_ NaN 8 24))",
                "(fp.eq (_ NaN 8 24) (_ NaN 8 24))",
            ),
            (
                &[],
                "(= (fp.abs (fp.neg x)) (fp.abs x))",
                "(= (fp.neg x) x)",
            ),
            (
                &["(fp.isNaN x)"],
                "(= (fp.min x y) y)",
                "(= (fp.min x y) x)",
            ),
            (
                // Equality sharing through classification:
                // x and y are both +0, so g x = g y.
                &[
                    "(fp.isZero x)",
                    "(fp.isPositive x)",
                    "(fp.isZero y)",
                    "(fp.isPositive y)",
                ],
                "(= (g x) (g y))",
                "(fp.isNaN x)",
            ),
            (&["(fp.lt x y)"], "(not (fp.lt y x))", "(fp.eq x y)"),
        ];
        for (premises, valid, mutated) in cases {
            assert_eq!(
                entails(FP_DECLS, premises, valid),
                Ok(true),
                "valid FP lemma must check: {valid}"
            );
            assert_eq!(
                entails(FP_DECLS, premises, mutated),
                Ok(false),
                "mutated FP lemma must not entail: {mutated}"
            );
        }
        // FP arithmetic is abstracted: unchecked named.
        let err = entails(
            FP_DECLS,
            &["(fp.isNaN (fp.mul roundNearestTiesToEven x y))"],
            "(fp.isNaN x)",
        )
        .expect_err("fp arithmetic abstracted");
        assert!(err.contains("abstracted"), "{err}");
    }

    #[test]
    fn lia_matches_brute_force_on_small_systems() {
        // Random small LIA systems over x, y in a bounded
        // box: oracle verdict vs exhaustive enumeration.
        // Constraints are generated as premise atoms; the
        // conclusion is false, so entailment = UNSAT.
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as i64
        };
        for trial in 0..200 {
            let mut premises: Vec<String> = vec![
                "(>= x (- 3))".into(),
                "(<= x 3)".into(),
                "(>= y (- 3))".into(),
                "(<= y 3)".into(),
            ];
            let mut constraints: Vec<(i64, i64, i64, bool)> = Vec::new();
            for _ in 0..3 {
                let a = next() % 5 - 2;
                let b = next() % 5 - 2;
                let c = next() % 9 - 4;
                let strict = next() % 2 == 0;
                // a*x + b*y <= c (or < c)
                premises.push(format!(
                    "({} (+ (* {} x) (* {} y)) {})",
                    if strict { "<" } else { "<=" },
                    a,
                    b,
                    c
                ));
                constraints.push((a, b, c, strict));
            }
            let brute_sat = (-3..=3).any(|x| {
                (-3..=3).any(|y| {
                    constraints.iter().all(|&(a, b, c, strict)| {
                        let lhs = a * x + b * y;
                        if strict {
                            lhs < c
                        } else {
                            lhs <= c
                        }
                    })
                })
            });
            let premise_refs: Vec<&str> = premises.iter().map(String::as_str).collect();
            let got = entails(INT_DECLS, &premise_refs, "false");
            assert_eq!(
                got,
                Ok(!brute_sat),
                "trial {trial}: {premises:?} brute_sat={brute_sat}"
            );
        }
    }
}
