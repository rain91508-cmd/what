//! Ground theory step checking for proof certificates:
//! decide whether premise clauses entail a conclusion
//! clause over Int (linear and nonlinear polynomial
//! arithmetic), arrays, datatypes, floating point
//! (classification/comparison/equality and exact
//! arithmetic/conversion circuits over bit patterns),
//! equality with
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
//! step is abstracted (nonlinear Int beyond the
//! polynomial relaxation / enumeration fragment, FP
//! arithmetic outside the exact circuit fragment, BV
//! arithmetic mixed with other theories, Real/String
//! arithmetic, undeclared names, recursive
//! definitions), over a cap, or otherwise outside the
//! decided fragment. Abstraction can still prove a step
//! (an abstract UNSAT is a real UNSAT); it can never
//! fail one.

use crate::cert::{
    cdcl_solve_model, expanded_size_capped, normalize, parse_sexprs, subst_atom, Blaster, DeclSort,
    Sexpr, ShiftKind, BV_FALSE, BV_TRUE, MAX_EXPANDED_NODES,
};
use std::collections::{BTreeMap, BTreeSet};

// Gate/circuit constructors take `&mut Blaster` and are
// routinely nested (`gate_and(blaster, a, gate_or(blaster,
// b, c))`), which the borrow checker rejects when the
// outer receiver borrow starts before the inner call.
// These macros evaluate every argument into a local
// before the outer call, so nesting composes.
macro_rules! gate_and {
    ($b:expr, $x:expr, $y:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        $b.gate_and(x, y)
    }};
}
macro_rules! gate_or {
    ($b:expr, $x:expr, $y:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        $b.gate_or(x, y)
    }};
}
macro_rules! gate_xor {
    ($b:expr, $x:expr, $y:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        $b.gate_xor(x, y)
    }};
}
macro_rules! gate_ite {
    ($b:expr, $c:expr, $x:expr, $y:expr $(,)?) => {{
        let c = $c;
        let x = $x;
        let y = $y;
        $b.gate_ite(c, x, y)
    }};
}
macro_rules! bits_ite {
    ($b:expr, $c:expr, $x:expr, $y:expr $(,)?) => {{
        let c = $c;
        let x = $x;
        let y = $y;
        bits_ite($b, c, x, y)
    }};
}
macro_rules! bits_and {
    ($b:expr, $x:expr, $y:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        bits_and($b, x, y)
    }};
}
macro_rules! bits_add {
    ($b:expr, $x:expr, $y:expr, $w:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        let w = $w;
        bits_add($b, x, y, w)
    }};
}
macro_rules! bits_sub {
    ($b:expr, $x:expr, $y:expr, $w:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        let w = $w;
        bits_sub($b, x, y, w)
    }};
}
macro_rules! exp_add {
    ($b:expr, $x:expr, $y:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        exp_add($b, x, y)
    }};
}
macro_rules! exp_sub {
    ($b:expr, $x:expr, $y:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        exp_sub($b, x, y)
    }};
}
macro_rules! exp_max {
    ($b:expr, $x:expr, $y:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        exp_max($b, x, y)
    }};
}
macro_rules! bits_align {
    ($b:expr, $x:expr, $y:expr, $w:expr $(,)?) => {{
        let x = $x;
        let y = $y;
        let w = $w;
        bits_align($b, x, y, w)
    }};
}
macro_rules! fp_round_pack {
    ($b:expr, $sign:expr, $m:expr, $e:expr, $sticky:expr, $rm:expr, $eb:expr, $sb:expr $(,)?) => {{
        let sign = $sign;
        let m = $m;
        let e = $e;
        let sticky = $sticky;
        let rm = $rm;
        let eb = $eb;
        let sb = $sb;
        fp_round_pack($b, sign, m, e, sticky, rm, eb, sb)
    }};
}
macro_rules! fp_add_finite {
    ($b:expr, $sa:expr, $ma:expr, $ea:expr, $sb_:expr, $mb:expr, $eb_:expr, $zs:expr, $rm:expr, $eb:expr, $sb:expr $(,)?) => {{
        let sa = $sa;
        let ma = $ma;
        let ea = $ea;
        let sb_ = $sb_;
        let mb = $mb;
        let eb_ = $eb_;
        let zs = $zs;
        let rm = $rm;
        let eb = $eb;
        let sb = $sb;
        fp_add_finite($b, sa, ma, ea, sb_, mb, eb_, zs, rm, eb, sb)
    }};
}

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
                    "fp.to_sbv" | "fp.to_ubv" => {
                        let n = items[0].items().get(2)?.atom()?.parse::<usize>().ok()?;
                        Some(Sort::Bv(n))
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
                // cvc5's internal FP bit-blast vocabulary in
                // Alethe proofs: 1-bit classification/sign
                // predicates over an FP operand, significand
                // and exponent extractions, and BV if-then-else
                // / comparison returning one bit.
                "NAN" | "INF" | "ZERO" | "SIGN" if args.len() == 1 => {
                    match sort_of(&args[0], decls)? {
                        Sort::Fp(_, _) => Some(Sort::Bv(1)),
                        _ => None,
                    }
                }
                "SIGNIFICAND" if args.len() == 1 => match sort_of(&args[0], decls)? {
                    Sort::Fp(_, sb) => Some(Sort::Bv(sb)),
                    _ => None,
                },
                "EXPONENT" if args.len() == 1 => match sort_of(&args[0], decls)? {
                    Sort::Fp(eb, _) => Some(Sort::Bv(eb + 1)),
                    _ => None,
                },
                "BITVECTOR_ITE" if args.len() == 3 => {
                    sort_of(&args[1], decls).or_else(|| sort_of(&args[2], decls))
                }
                "BITVECTOR_SLTBV" | "BITVECTOR_ULTBV" if args.len() == 2 => Some(Sort::Bv(1)),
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
        if expanded_size_capped(formula, MAX_EXPANDED_NODES) > MAX_EXPANDED_NODES {
            return Err(format!(
                "theory step exceeds the {MAX_EXPANDED_NODES}-node let-expansion cap (named boundary)"
            ));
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
    // Budget for conflict-core minimization oracle solves
    // (below): bounded, so a hard step still ends in the
    // named lazy-round cap rather than running forever.
    let mut core_budget = 1024usize;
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
        let mut signed: Vec<(usize, Sexpr, bool)> = Vec::new();
        for (idx, atom) in builder.atoms.iter().enumerate() {
            let Some(formula) = atom else { continue };
            if idx == 0 {
                continue;
            }
            let value = model.get(idx + 1).copied().unwrap_or(false);
            signed.push((idx, formula.clone(), value));
        }
        let signed_pairs: Vec<(Sexpr, bool)> =
            signed.iter().map(|(_, f, v)| (f.clone(), *v)).collect();
        let mut oracle = Oracle::new(&builder.decls, builder.abstracted.clone());
        match oracle.solve(&signed_pairs, conflict_budget) {
            OracleOutcome::Unsat => {
                // Minimize the conflict core by deletion:
                // blocking only a core subset prunes every
                // assignment extending it, instead of one
                // full assignment per lazy round (nonlinear
                // solver lemmas otherwise need thousands of
                // rounds). A removal is kept only when the
                // oracle still proves Unsat without it.
                let mut core: Vec<usize> = (0..signed.len()).collect();
                if signed.len() > 1 && signed.len() <= 40 {
                    let mut i = 0;
                    while i < core.len() && core_budget > 0 {
                        core_budget -= 1;
                        let trial: Vec<(Sexpr, bool)> = core
                            .iter()
                            .filter(|&&j| j != core[i])
                            .map(|&j| (signed[j].1.clone(), signed[j].2))
                            .collect();
                        let mut trial_oracle =
                            Oracle::new(&builder.decls, builder.abstracted.clone());
                        if matches!(
                            trial_oracle.solve(&trial, conflict_budget),
                            OracleOutcome::Unsat
                        ) {
                            core.remove(i);
                        } else {
                            i += 1;
                        }
                    }
                }
                if core.is_empty() {
                    return Ok(true);
                }
                let blocking: Vec<i32> = core
                    .iter()
                    .map(|&j| {
                        let (idx, _, value) = &signed[j];
                        if *value {
                            -(*idx as i32 + 1)
                        } else {
                            *idx as i32 + 1
                        }
                    })
                    .collect();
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
    poly_cache: BTreeMap<usize, Option<Poly>>,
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
            poly_cache: BTreeMap::new(),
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
                            } else if items.len() == 4 {
                                // ((_ to_fp eb sb) rm operand):
                                // operand is FP, BV, or Real;
                                // its own sort decides.
                                expected[0] = Some(Sort::RoundingMode);
                                expected[1] = sort_of(&items[2], &self.decls);
                                let operand_ok =
                                    matches!(expected[1], Some(Sort::Fp(_, _)) | Some(Sort::Bv(_)));
                                if !operand_ok {
                                    self.abstracted.insert(format!(
                                        "floating-point conversion `{op}` from a non-FP/BV operand abstracted as a fresh value"
                                    ));
                                }
                            }
                            (Head::FpOp(op), items[1..].to_vec(), expected)
                        }
                        "fp.to_sbv" | "fp.to_ubv" => {
                            let fp_sort = items.get(2).and_then(|e| sort_of(e, &self.decls));
                            let expected = vec![Some(Sort::RoundingMode), fp_sort];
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
                        // Exact bit-pattern circuit in
                        // `fp_arith_bits`; abstraction only
                        // outside its fragment (format cap,
                        // fp.rem exponent width, bad rounding
                        // mode), named.
                        let supported = match sort {
                            Sort::Fp(eb, sb) => {
                                fp_format_supported(*eb, *sb) && (head_name != "fp.rem" || *eb <= 8)
                            }
                            _ => false,
                        };
                        let rm_ok = head_name == "fp.rem"
                            || args
                                .first()
                                .and_then(|a| a.atom())
                                .map(|t| ROUNDING_MODES.contains(&t))
                                .unwrap_or(false);
                        if !supported || !rm_ok {
                            self.abstracted.insert(format!(
                                "floating-point arithmetic `{head_name}` outside the exact circuit fragment abstracted as a fresh value"
                            ));
                        }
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
                    "fp.to_real" => {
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
                    "NAN" | "INF" | "ZERO" | "SIGN" if args.len() == 1 => {
                        (Head::FpOp(head_name), args.clone(), arg_sorts.clone())
                    }
                    "BITVECTOR_ITE" if args.len() == 3 => {
                        (Head::BvOp(head_name), args.clone(), arg_sorts.clone())
                    }
                    "BITVECTOR_SLTBV" | "BITVECTOR_ULTBV" if args.len() == 2 => {
                        (Head::BvCompare(head_name), args.clone(), arg_sorts.clone())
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
            _ => {
                if let Some(outcome) = self.nonlinear_leaf() {
                    return outcome;
                }
                if self.abstracted.contains(NONLINEAR_REASON) {
                    if let Some(branches) = self.nonlinear_sign_branch() {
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
                }
                OracleOutcome::Sat(self.abstracted.clone())
            }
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
    /// Linear relaxation of an Int term: polynomial
    /// normal form with monomials as fresh variables
    /// (see the nonlinear section). Non-polynomial
    /// subterms are base atoms; div/mod by a constant
    /// and `abs` get exact linking constraints in
    /// `lia_constraints`.
    fn int_expr(&mut self, id: usize) -> LinExpr {
        match self.poly_expr(id) {
            Some(poly) => self.poly_to_lin(&poly),
            None => LinExpr::var(id),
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
                            self.abstracted.insert(DIVMOD_REASON.into());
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
        out.extend(self.nonlinear_lemmas());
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
    if vars.len() > 56 || constraints.len() > 256 {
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
    /// `to_fp` from bits; arithmetic and conversions are
    /// fresh pattern variables linked to their exact
    /// circuit by `circuit_check`.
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
            Head::FpOp(op)
                if matches!(op.as_str(), "NAN" | "INF" | "ZERO" | "SIGN")
                    && term.args.len() == 1 =>
            {
                // cvc5 internal 1-bit FP predicates.
                let arg_sort = self.terms[term.args[0]].sort.clone();
                let Sort::Fp(eb, sb) = arg_sort else {
                    return sexpr_atom(&format!("__cert_bv_{id}"));
                };
                let p = self.fp_pattern(term.args[0]);
                let cond = match op.as_str() {
                    "NAN" => fp_is_nan(&p, eb, sb),
                    "ZERO" => fp_is_zero(&p, eb, sb),
                    "SIGN" => op_expr("=", vec![fp_sign(&p, eb, sb), bv_lit(1, 1)]),
                    _ => op_expr(
                        "and",
                        vec![
                            op_expr("=", vec![fp_exp(&p, eb, sb), bv_lit((1u128 << eb) - 1, eb)]),
                            op_expr("=", vec![fp_frac(&p, sb), bv_lit(0, sb - 1)]),
                        ],
                    ),
                };
                op_expr("ite", vec![cond, bv_lit(1, 1), bv_lit(0, 1)])
            }
            Head::BvOp(op) if op == "BITVECTOR_ITE" && term.args.len() == 3 => {
                let cond = self.bv_expr(term.args[0]);
                let then_b = self.bv_expr(term.args[1]);
                let else_b = self.bv_expr(term.args[2]);
                op_expr(
                    "ite",
                    vec![op_expr("=", vec![cond, bv_lit(1, 1)]), then_b, else_b],
                )
            }
            Head::BvCompare(op)
                if matches!(op.as_str(), "BITVECTOR_SLTBV" | "BITVECTOR_ULTBV")
                    && term.args.len() == 2 =>
            {
                let a = self.bv_expr(term.args[0]);
                let b = self.bv_expr(term.args[1]);
                let cmp = if op == "BITVECTOR_SLTBV" {
                    "bvslt"
                } else {
                    "bvult"
                };
                op_expr(
                    "ite",
                    vec![op_expr(cmp, vec![a, b]), bv_lit(1, 1), bv_lit(0, 1)],
                )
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
                Head::BvCompare(_) if term.sort == Sort::Bool => Some(self.bool_expr(id)),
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
        let mut blaster = Blaster::new(&decls);
        for formula in &formulas {
            match blaster.eval_bool(formula) {
                Ok(lit) => blaster.clause(&[lit]),
                Err(reason) => return TheoryCheck::Unknown(reason),
            }
        }
        // Link FP arithmetic / conversion pattern
        // variables to their exact circuits, and
        // fp.to_sbv/to_ubv results under representability.
        for id in 0..self.terms.len() {
            let term = self.terms[id].clone();
            let Head::FpOp(op) = &term.head else {
                continue;
            };
            match op.as_str() {
                "fp.add" | "fp.sub" | "fp.mul" | "fp.div" | "fp.fma" | "fp.sqrt" | "fp.rem"
                | "fp.roundToIntegral" | "to_fp" | "to_fp_unsigned"
                    if !(matches!(op.as_str(), "to_fp" | "to_fp_unsigned")
                        && term.args.len() == 1) =>
                {
                    let Sort::Fp(eb, sb) = term.sort else {
                        continue;
                    };
                    match self.fp_arith_bits(&mut blaster, id) {
                        Some((nan_case, computed)) => {
                            let fresh = match blaster
                                .bits_of_bv_expr(&sexpr_atom(&format!("__cert_fp_{id}")))
                            {
                                Ok(bits) => bits,
                                Err(reason) => return TheoryCheck::Unknown(reason),
                            };
                            let fresh_nan = {
                                let exp = &fresh[sb - 1..sb - 1 + eb];
                                let frac = &fresh[..sb - 1];
                                let exp_ones = bits_is_zero(&mut blaster, &bits_not(exp));
                                let frac_nonzero = bits_nonzero(&mut blaster, frac);
                                gate_and!(blaster, exp_ones, frac_nonzero)
                            };
                            let eq = blaster.eq_bits(&fresh, &computed);
                            let link = gate_or!(
                                blaster,
                                gate_and!(blaster, nan_case, fresh_nan),
                                gate_and!(blaster, -nan_case, eq),
                            );
                            blaster.clause(&[link]);
                        }
                        None => {
                            self.abstracted.insert(format!(
                                "floating-point arithmetic `{op}` outside the exact circuit fragment abstracted as a fresh value"
                            ));
                        }
                    }
                }
                "fp.to_sbv" | "fp.to_ubv" => match self.fp_to_bv_bits(&mut blaster, id) {
                    Some((representable, computed)) => {
                        let fresh = match blaster
                            .bits_of_bv_expr(&sexpr_atom(&format!("__cert_bv_{id}")))
                        {
                            Ok(bits) => bits,
                            Err(reason) => return TheoryCheck::Unknown(reason),
                        };
                        let eq = blaster.eq_bits(&fresh, &computed);
                        let link = gate_or!(blaster, -representable, eq);
                        blaster.clause(&[link]);
                    }
                    None => {
                        self.abstracted.insert(format!(
                                "floating-point conversion `{op}` outside the exact circuit fragment abstracted as a fresh value"
                            ));
                    }
                },
                _ => {}
            }
        }
        if formulas.is_empty() && blaster.clauses.len() <= 1 {
            return TheoryCheck::Sat;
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

// ---------- nonlinear Int polynomials ----------
//
// Int terms normalize to multivariate polynomials over
// base atoms (variables and non-polynomial subterms).
// The linear relaxation treats each monomial as a fresh
// variable and adds valid nonlinear lemmas: squares are
// nonnegative with tangent lower bounds, even monomials
// are nonnegative, `(x +/- y - a)^2 >= 0`, and product
// monotonicity from known factor bounds. That decides
// ring identities and most solver sign/monotonicity
// lemmas by relaxation alone. When the relaxation is
// satisfiable, bounded enumeration over the base atoms
// (bounds proven by the relaxation) can still prove
// unsatisfiability, and a concrete assignment satisfying
// every decided atom exactly is a genuine counterexample.
// Anything else stays abstracted and unchecked by name:
// ground nonlinear Int is undecidable in general, so the
// checker is sound and incomplete, never guessing.

const NONLINEAR_REASON: &str = "nonlinear integer product abstracted as a fresh variable";
const DIVMOD_REASON: &str =
    "integer div/mod by a non-constant or zero abstracted as a fresh variable";
const MAX_POLY_DEGREE: usize = 6;
const MAX_POLY_TERMS: usize = 256;
const MAX_ENUM_COMBOS: usize = 262_144;

#[derive(Clone, Debug, Default)]
struct Poly {
    /// Monomial (sorted base-atom ids, with repetition)
    /// to coefficient. Degree-1 monomials are linear
    /// variables; the empty monomial is not stored
    /// (see `constant`).
    coeffs: BTreeMap<Vec<usize>, i128>,
    constant: i128,
}

impl Poly {
    fn constant(c: i128) -> Poly {
        Poly {
            coeffs: BTreeMap::new(),
            constant: c,
        }
    }

    fn var(id: usize) -> Poly {
        Poly {
            coeffs: BTreeMap::from([(vec![id], 1)]),
            constant: 0,
        }
    }

    fn add(&self, other: &Poly, scale: i128) -> Option<Poly> {
        let mut out = self.clone();
        out.constant = out
            .constant
            .checked_add(other.constant.checked_mul(scale)?)?;
        for (monomial, coeff) in &other.coeffs {
            let entry = out.coeffs.entry(monomial.clone()).or_insert(0);
            *entry = entry.checked_add(coeff.checked_mul(scale)?)?;
            if *entry == 0 {
                out.coeffs.remove(monomial);
            }
        }
        if out.coeffs.len() > MAX_POLY_TERMS {
            return None;
        }
        Some(out)
    }

    fn scale(&self, factor: i128) -> Option<Poly> {
        Poly::constant(0).add(self, factor)
    }

    fn mul(&self, other: &Poly) -> Option<Poly> {
        // constant * other terms + self terms * constant
        // (constant counted twice, corrected once) +
        // term * term below.
        let mut out = Poly::constant(0);
        out = out.add(&other.scale(self.constant)?, 1)?;
        out = out.add(&self.scale(other.constant)?, 1)?;
        out.constant = out
            .constant
            .checked_sub(self.constant.checked_mul(other.constant)?)?;
        for (m1, c1) in &self.coeffs {
            for (m2, c2) in &other.coeffs {
                if m1.len() + m2.len() > MAX_POLY_DEGREE {
                    return None;
                }
                let mut monomial: Vec<usize> = m1.clone();
                monomial.extend(m2.iter().copied());
                monomial.sort_unstable();
                let coeff = c1.checked_mul(*c2)?;
                let entry = out.coeffs.entry(monomial.clone()).or_insert(0);
                *entry = entry.checked_add(coeff)?;
                if *entry == 0 {
                    out.coeffs.remove(&monomial);
                }
                if out.coeffs.len() > MAX_POLY_TERMS {
                    return None;
                }
            }
        }
        Some(out)
    }

    fn is_constant(&self) -> bool {
        self.coeffs.is_empty()
    }

    fn base_vars(&self) -> BTreeSet<usize> {
        self.coeffs.keys().flatten().copied().collect()
    }

    fn has_nonlinear(&self) -> bool {
        self.coeffs.keys().any(|m| m.len() >= 2)
    }

    fn eval(&self, assignment: &BTreeMap<usize, i128>) -> Option<i128> {
        let mut acc = self.constant;
        for (monomial, coeff) in &self.coeffs {
            let mut term = *coeff;
            for var in monomial {
                term = term.checked_mul(*assignment.get(var)?)?;
            }
            acc = acc.checked_add(term)?;
        }
        Some(acc)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PolyCmp {
    Le,
    Lt,
    Eq,
    Ne,
}

impl PolyCmp {
    fn holds(&self, value: i128) -> bool {
        match self {
            PolyCmp::Le => value <= 0,
            PolyCmp::Lt => value < 0,
            PolyCmp::Eq => value == 0,
            PolyCmp::Ne => value != 0,
        }
    }
}

impl Oracle {
    /// Polynomial normal form of an Int term, or `None`
    /// over the degree/term/coefficient caps (abstraction
    /// recorded). Non-polynomial subterms (div/mod/abs,
    /// applications, selects, ite) are base atoms.
    fn poly_expr(&mut self, id: usize) -> Option<Poly> {
        if let Some(cached) = self.poly_cache.get(&id) {
            return cached.clone();
        }
        // Guard against pathological recursion through
        // shared subterms: term ids increase along any
        // registration path only for fresh terms, so use
        // an explicit depth cap via a sentinel entry.
        self.poly_cache.insert(id, None);
        let term = self.terms[id].clone();
        let result = match &term.head {
            Head::Lit => term
                .expr
                .atom()
                .and_then(numeral_value)
                .map(Poly::constant)
                .or_else(|| Some(Poly::var(id))),
            Head::IntOp(op) => match op.as_str() {
                "+" => {
                    let mut acc = Poly::constant(0);
                    let mut ok = true;
                    for &arg in &term.args {
                        match self.poly_expr(arg).and_then(|p| acc.add(&p, 1)) {
                            Some(next) => acc = next,
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        Some(acc)
                    } else {
                        None
                    }
                }
                "-" if term.args.len() == 1 => {
                    self.poly_expr(term.args[0]).and_then(|p| p.scale(-1))
                }
                "-" if term.args.len() >= 2 => {
                    let mut acc = self.poly_expr(term.args[0]);
                    for &arg in &term.args[1..] {
                        acc = match (acc, self.poly_expr(arg)) {
                            (Some(a), Some(p)) => a.add(&p, -1),
                            _ => None,
                        };
                    }
                    acc
                }
                "*" => {
                    let mut acc = Poly::constant(1);
                    let mut ok = true;
                    for &arg in &term.args {
                        match self.poly_expr(arg).and_then(|p| acc.mul(&p)) {
                            Some(next) => acc = next,
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        Some(acc)
                    } else {
                        None
                    }
                }
                _ => Some(Poly::var(id)),
            },
            _ => Some(Poly::var(id)),
        };
        if result.is_none() {
            self.abstracted.insert(format!(
                "nonlinear integer polynomial exceeds the degree {MAX_POLY_DEGREE} / term {MAX_POLY_TERMS} cap abstracted as a fresh variable"
            ));
        }
        self.poly_cache.insert(id, result.clone());
        result
    }

    fn monomial_var_id(&mut self, monomial: &[usize]) -> usize {
        let key = monomial
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join(",");
        self.fresh_var_id(&format!("monomial:{key}"))
    }

    /// Linear relaxation of a polynomial: monomials of
    /// degree >= 2 become fresh variables (abstraction
    /// recorded; the nonlinear lemmas and enumeration
    /// decide whether that abstraction is discharged).
    fn poly_to_lin(&mut self, poly: &Poly) -> LinExpr {
        let mut out = LinExpr::constant(poly.constant);
        for (monomial, coeff) in &poly.coeffs {
            let var = match monomial.len() {
                1 => monomial[0],
                _ => {
                    self.abstracted.insert(NONLINEAR_REASON.into());
                    self.monomial_var_id(monomial)
                }
            };
            match out.add(&LinExpr::var(var), *coeff) {
                Some(next) => out = next,
                None => {
                    self.abstracted
                        .insert("integer coefficient overflow in polynomial relaxation".into());
                }
            }
        }
        out
    }

    /// Known constant bounds on base atoms from decided
    /// comparisons and equalities: var -> (lo, hi).
    fn base_bounds(&mut self) -> BTreeMap<usize, (Option<i128>, Option<i128>)> {
        let mut bounds: BTreeMap<usize, (Option<i128>, Option<i128>)> = BTreeMap::new();
        let mut note = |bounds: &mut BTreeMap<usize, (Option<i128>, Option<i128>)>,
                        var: usize,
                        lo: Option<i128>,
                        hi: Option<i128>| {
            let entry = bounds.entry(var).or_insert((None, None));
            if let Some(lo) = lo {
                entry.0 = Some(entry.0.map_or(lo, |old: i128| old.max(lo)));
            }
            if let Some(hi) = hi {
                entry.1 = Some(entry.1.map_or(hi, |old: i128| old.min(hi)));
            }
        };
        for id in 0..self.terms.len() {
            let term = self.terms[id].clone();
            let Some(value) = self.truth(id) else {
                continue;
            };
            // (poly, cmp) with poly cmp 0.
            let constraint = match &term.head {
                Head::Compare(op) if term.args.len() == 2 => {
                    let a = self.poly_expr(term.args[0]);
                    let b = self.poly_expr(term.args[1]);
                    match (a, b) {
                        (Some(a), Some(b)) => a.add(&b, -1).map(|diff| {
                            let cmp = match (op.as_str(), value) {
                                ("<", true) | (">=", false) => PolyCmp::Lt,
                                ("<=", true) | (">", false) => PolyCmp::Le,
                                (">", true) | ("<=", false) => PolyCmp::Lt,
                                _ => PolyCmp::Le,
                            };
                            let flip = matches!(
                                (op.as_str(), value),
                                (">", true) | ("<=", false) | (">=", true) | ("<", false)
                            );
                            if flip {
                                (diff.scale(-1).unwrap_or(diff), cmp)
                            } else {
                                (diff, cmp)
                            }
                        }),
                        _ => None,
                    }
                }
                Head::Eq if term.args.len() == 2 && value => {
                    let a = self.poly_expr(term.args[0]);
                    let b = self.poly_expr(term.args[1]);
                    match (a, b) {
                        (Some(a), Some(b)) => a.add(&b, -1).map(|diff| (diff, PolyCmp::Eq)),
                        _ => None,
                    }
                }
                _ => None,
            };
            let Some((poly, cmp)) = constraint else {
                continue;
            };
            if poly.coeffs.len() != 1 {
                continue;
            }
            let (monomial, coeff) = poly.coeffs.iter().next().expect("one term");
            if monomial.len() != 1 || !matches!(*coeff, 1 | -1) {
                continue;
            }
            let var = monomial[0];
            if *coeff == 1 {
                // var + constant cmp 0.
                match cmp {
                    PolyCmp::Le => note(&mut bounds, var, None, Some(-poly.constant)),
                    PolyCmp::Lt => note(&mut bounds, var, None, Some(-poly.constant - 1)),
                    PolyCmp::Eq => {
                        note(&mut bounds, var, Some(-poly.constant), Some(-poly.constant))
                    }
                    PolyCmp::Ne => {}
                }
            } else {
                // -var + constant cmp 0: a lower bound.
                match cmp {
                    PolyCmp::Le => note(&mut bounds, var, Some(poly.constant), None),
                    PolyCmp::Lt => note(&mut bounds, var, Some(poly.constant + 1), None),
                    PolyCmp::Eq => note(&mut bounds, var, Some(poly.constant), Some(poly.constant)),
                    PolyCmp::Ne => {}
                }
            }
        }
        bounds
    }

    /// Valid nonlinear lemmas as linear constraints over
    /// monomial variables, for every monomial occurring
    /// in an Int term of the step.
    fn nonlinear_lemmas(&mut self) -> Vec<LinConstraint> {
        let mut monomials: BTreeSet<Vec<usize>> = BTreeSet::new();
        for id in 0..self.terms.len() {
            if self.terms[id].sort != Sort::Int {
                continue;
            }
            if let Some(poly) = self.poly_expr(id) {
                for monomial in poly.coeffs.keys() {
                    if monomial.len() >= 2 {
                        monomials.insert(monomial.clone());
                    }
                }
            }
        }
        if monomials.is_empty() {
            return Vec::new();
        }
        // Tangent points: small constants plus numerals
        // occurring in the step.
        let mut candidates: BTreeSet<i128> = [-2, -1, 0, 1, 2].into_iter().collect();
        for term in &self.terms {
            if let Some(v) = term.expr.atom().and_then(numeral_value) {
                if v.abs() <= 16 {
                    candidates.insert(v);
                }
            }
        }
        let candidates: Vec<i128> = candidates.into_iter().take(9).collect();
        let bounds = self.base_bounds();
        let mut out: Vec<LinConstraint> = Vec::new();
        let mut push_le = |out: &mut Vec<LinConstraint>, poly: &Poly| {
            // poly >= 0  as  -poly <= 0 in relaxation.
            if let Some(neg) = poly.scale(-1) {
                let lin = self.poly_to_lin(&neg);
                out.push(LinConstraint::Le(lin, 0));
            }
        };
        for monomial in &monomials {
            let m_poly = Poly {
                coeffs: BTreeMap::from([(monomial.clone(), 1)]),
                constant: 0,
            };
            // Even monomials are nonnegative.
            let mut exponents: BTreeMap<usize, usize> = BTreeMap::new();
            for var in monomial {
                *exponents.entry(*var).or_insert(0) += 1;
            }
            if exponents.values().all(|e| e % 2 == 0) {
                push_le(&mut out, &m_poly);
            }
            // Monomial with a single odd-exponent factor
            // y (the rest is a square): sign follows y,
            // and (y - a) * rest >= 0 for any proven
            // lower bound a of y (dually upper).
            {
                let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
                for &v in monomial {
                    *counts.entry(v).or_insert(0) += 1;
                }
                let odd: Vec<usize> = counts
                    .iter()
                    .filter(|(_, &e)| e % 2 == 1)
                    .map(|(&v, _)| v)
                    .collect();
                if odd.len() == 1 {
                    let y = odd[0];
                    let mut rest = monomial.clone();
                    if let Some(pos) = rest.iter().position(|&v| v == y) {
                        rest.remove(pos);
                    }
                    if !rest.is_empty() {
                        let (lo, hi) = bounds.get(&y).copied().unwrap_or((None, None));
                        if let Some(a) = lo {
                            // (y - a) * rest >= 0: m - a*rest >= 0.
                            let lemma = Poly {
                                coeffs: BTreeMap::from([(monomial.clone(), 1), (rest.clone(), -a)]),
                                constant: 0,
                            };
                            push_le(&mut out, &lemma);
                        }
                        if let Some(a) = hi {
                            // (a - y) * rest >= 0: a*rest - m >= 0.
                            let lemma = Poly {
                                coeffs: BTreeMap::from([(rest.clone(), a), (monomial.clone(), -1)]),
                                constant: 0,
                            };
                            push_le(&mut out, &lemma);
                        }
                    }
                }
            }
            if monomial.len() == 2 {
                let (x, y) = (monomial[0], monomial[1]);
                if x == y {
                    // (x - a)^2 >= 0: x^2 - 2a x + a^2 >= 0.
                    for &a in &candidates {
                        let lemma = Poly {
                            coeffs: BTreeMap::from([(vec![x, x], 1), (vec![x], -2 * a)]),
                            constant: a * a,
                        };
                        push_le(&mut out, &lemma);
                    }
                } else {
                    // (x - y - a)^2 >= 0 and (x + y - a)^2 >= 0.
                    for &a in &[-1i128, 0, 1] {
                        for sign in [-1i128, 1] {
                            let lemma = Poly {
                                coeffs: BTreeMap::from([
                                    (vec![x, x], 1),
                                    (vec![x, y], 2 * sign),
                                    (vec![y, y], 1),
                                    (vec![x], -2 * a),
                                    (vec![y], -2 * sign * a),
                                ]),
                                constant: a * a,
                            };
                            push_le(&mut out, &lemma);
                        }
                    }
                    // Product monotonicity from factor
                    // bounds: (x - a)(y - b) has a known
                    // sign when both factors do.
                    let x_bounds = bounds.get(&x).copied().unwrap_or((None, None));
                    let y_bounds = bounds.get(&y).copied().unwrap_or((None, None));
                    let x_factors: Vec<(i128, i128)> =
                        [x_bounds.0.map(|lo| (lo, 1)), x_bounds.1.map(|hi| (hi, -1))]
                            .into_iter()
                            .flatten()
                            .collect();
                    let y_factors: Vec<(i128, i128)> =
                        [y_bounds.0.map(|lo| (lo, 1)), y_bounds.1.map(|hi| (hi, -1))]
                            .into_iter()
                            .flatten()
                            .collect();
                    for &(a, sx) in &x_factors {
                        for &(b, sy) in &y_factors {
                            // sx*(x-a) >= 0, sy*(y-b) >= 0, so
                            // sx*sy*(x-a)(y-b) >= 0.
                            let s = sx * sy;
                            let lemma = Poly {
                                coeffs: BTreeMap::from([
                                    (vec![x, y], s),
                                    (vec![x], -s * b),
                                    (vec![y], -s * a),
                                ]),
                                constant: s * a * b,
                            };
                            push_le(&mut out, &lemma);
                        }
                    }
                }
            }
            if out.len() > 160 {
                break;
            }
        }
        out
    }

    /// Polynomial constraints from decided atoms, merged
    /// classes, and disequalities (a subset of the step's
    /// constraints; unsatisfiability of the subset is
    /// unsatisfiability of the step).
    fn poly_constraints(&mut self) -> Vec<(Poly, PolyCmp)> {
        let mut out: Vec<(Poly, PolyCmp)> = Vec::new();
        for id in 0..self.terms.len() {
            let term = self.terms[id].clone();
            let Some(value) = self.truth(id) else {
                continue;
            };
            match &term.head {
                Head::Compare(op) if term.args.len() == 2 => {
                    if let (Some(a), Some(b)) =
                        (self.poly_expr(term.args[0]), self.poly_expr(term.args[1]))
                    {
                        if let Some(diff) = a.add(&b, -1) {
                            let (poly, cmp) = match (op.as_str(), value) {
                                ("<", true) | (">=", false) => (diff, PolyCmp::Lt),
                                ("<=", true) | (">", false) => (diff, PolyCmp::Le),
                                (">", true) | ("<=", false) => {
                                    (diff.scale(-1).unwrap_or(diff), PolyCmp::Lt)
                                }
                                _ => (diff.scale(-1).unwrap_or(diff), PolyCmp::Le),
                            };
                            out.push((poly, cmp));
                        }
                    }
                }
                Head::Eq if term.args.len() >= 2 => {
                    if self.terms[term.args[0]].sort != Sort::Int {
                        continue;
                    }
                    for pair in term.args.windows(2) {
                        if let (Some(a), Some(b)) =
                            (self.poly_expr(pair[0]), self.poly_expr(pair[1]))
                        {
                            if let Some(diff) = a.add(&b, -1) {
                                out.push((diff, if value { PolyCmp::Eq } else { PolyCmp::Ne }));
                            }
                        }
                    }
                }
                Head::Distinct if value && term.args.len() >= 2 => {
                    if self.terms[term.args[0]].sort != Sort::Int {
                        continue;
                    }
                    for i in 0..term.args.len() {
                        for j in i + 1..term.args.len() {
                            if let (Some(a), Some(b)) =
                                (self.poly_expr(term.args[i]), self.poly_expr(term.args[j]))
                            {
                                if let Some(diff) = a.add(&b, -1) {
                                    out.push((diff, PolyCmp::Ne));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        let classes = self.class_map();
        for members in classes.values() {
            let int_terms: Vec<usize> = members
                .iter()
                .copied()
                .filter(|&m| self.terms[m].sort == Sort::Int)
                .collect();
            for pair in int_terms.windows(2) {
                if let (Some(a), Some(b)) = (self.poly_expr(pair[0]), self.poly_expr(pair[1])) {
                    if let Some(diff) = a.add(&b, -1) {
                        if !diff.is_constant() || diff.constant != 0 {
                            out.push((diff, PolyCmp::Eq));
                        }
                    }
                }
            }
        }
        for &(a, b) in &self.diseq.clone() {
            if self.terms[a].sort == Sort::Int && self.terms[b].sort == Sort::Int {
                if let (Some(pa), Some(pb)) = (self.poly_expr(a), self.poly_expr(b)) {
                    if let Some(diff) = pa.add(&pb, -1) {
                        out.push((diff, PolyCmp::Ne));
                    }
                }
            }
        }
        out
    }

    /// Exact evaluation of an Int term under a base-atom
    /// assignment. `None` when a value is missing or a
    /// div/mod by zero is unspecified.
    fn eval_int_term(
        &self,
        id: usize,
        assignment: &BTreeMap<usize, i128>,
        depth: usize,
    ) -> Option<i128> {
        if depth > 64 {
            return None;
        }
        let term = &self.terms[id];
        match &term.head {
            Head::Lit => term.expr.atom().and_then(numeral_value),
            Head::IntOp(op) => match op.as_str() {
                "+" => {
                    let mut acc: i128 = 0;
                    for &arg in &term.args {
                        acc = acc.checked_add(self.eval_int_term(arg, assignment, depth + 1)?)?;
                    }
                    Some(acc)
                }
                "-" if term.args.len() == 1 => self
                    .eval_int_term(term.args[0], assignment, depth + 1)?
                    .checked_neg(),
                "-" if term.args.len() >= 2 => {
                    let mut acc = self.eval_int_term(term.args[0], assignment, depth + 1)?;
                    for &arg in &term.args[1..] {
                        acc = acc.checked_sub(self.eval_int_term(arg, assignment, depth + 1)?)?;
                    }
                    Some(acc)
                }
                "*" => {
                    let mut acc: i128 = 1;
                    for &arg in &term.args {
                        acc = acc.checked_mul(self.eval_int_term(arg, assignment, depth + 1)?)?;
                    }
                    Some(acc)
                }
                "div" if term.args.len() == 2 => {
                    let a = self.eval_int_term(term.args[0], assignment, depth + 1)?;
                    let b = self.eval_int_term(term.args[1], assignment, depth + 1)?;
                    if b == 0 {
                        None
                    } else {
                        Some(a.div_euclid(b))
                    }
                }
                "mod" if term.args.len() == 2 => {
                    let a = self.eval_int_term(term.args[0], assignment, depth + 1)?;
                    let b = self.eval_int_term(term.args[1], assignment, depth + 1)?;
                    if b == 0 {
                        None
                    } else {
                        Some(a.rem_euclid(b))
                    }
                }
                "abs" if term.args.len() == 1 => self
                    .eval_int_term(term.args[0], assignment, depth + 1)?
                    .checked_abs(),
                _ => assignment.get(&id).copied(),
            },
            Head::Ite if term.args.len() == 3 => {
                let cond = self.eval_bool_term(term.args[0], assignment, depth + 1)?;
                self.eval_int_term(
                    if cond { term.args[1] } else { term.args[2] },
                    assignment,
                    depth + 1,
                )
            }
            _ => assignment.get(&id).copied(),
        }
    }

    fn eval_bool_term(
        &self,
        id: usize,
        assignment: &BTreeMap<usize, i128>,
        depth: usize,
    ) -> Option<bool> {
        if depth > 64 {
            return None;
        }
        if let Some(value) = self.truth(id) {
            // Decided Bool variables and literals; compound
            // nodes are evaluated structurally below so a
            // candidate cannot hide behind the oracle's
            // own assignment.
            match &self.terms[id].head {
                Head::Var | Head::Lit => return Some(value),
                _ => {}
            }
        }
        let term = &self.terms[id];
        match &term.head {
            Head::Lit => match term.expr.atom() {
                Some("true") => Some(true),
                Some("false") => Some(false),
                _ => None,
            },
            Head::BoolOp(op) => match op.as_str() {
                "and" => {
                    let mut acc = true;
                    for &arg in &term.args {
                        acc &= self.eval_bool_term(arg, assignment, depth + 1)?;
                    }
                    Some(acc)
                }
                "or" => {
                    let mut acc = false;
                    for &arg in &term.args {
                        acc |= self.eval_bool_term(arg, assignment, depth + 1)?;
                    }
                    Some(acc)
                }
                "not" if term.args.len() == 1 => {
                    Some(!self.eval_bool_term(term.args[0], assignment, depth + 1)?)
                }
                "=>" if term.args.len() == 2 => {
                    let a = self.eval_bool_term(term.args[0], assignment, depth + 1)?;
                    let b = self.eval_bool_term(term.args[1], assignment, depth + 1)?;
                    Some(!a || b)
                }
                "xor" => {
                    let mut acc = false;
                    for &arg in &term.args {
                        acc ^= self.eval_bool_term(arg, assignment, depth + 1)?;
                    }
                    Some(acc)
                }
                _ => None,
            },
            Head::Compare(op) if term.args.len() == 2 => {
                let a = self.eval_int_term(term.args[0], assignment, depth + 1)?;
                let b = self.eval_int_term(term.args[1], assignment, depth + 1)?;
                Some(match op.as_str() {
                    "<" => a < b,
                    "<=" => a <= b,
                    ">" => a > b,
                    ">=" => a >= b,
                    _ => return None,
                })
            }
            Head::Eq if term.args.len() >= 2 => {
                if self.terms[term.args[0]].sort == Sort::Int {
                    let first = self.eval_int_term(term.args[0], assignment, depth + 1)?;
                    for &arg in &term.args[1..] {
                        if self.eval_int_term(arg, assignment, depth + 1)? != first {
                            return Some(false);
                        }
                    }
                    Some(true)
                } else if self.terms[term.args[0]].sort == Sort::Bool {
                    let first = self.eval_bool_term(term.args[0], assignment, depth + 1)?;
                    for &arg in &term.args[1..] {
                        if self.eval_bool_term(arg, assignment, depth + 1)? != first {
                            return Some(false);
                        }
                    }
                    Some(true)
                } else {
                    None
                }
            }
            Head::Distinct if term.args.len() >= 2 => {
                if self.terms[term.args[0]].sort != Sort::Int {
                    return None;
                }
                let mut values = Vec::new();
                for &arg in &term.args {
                    values.push(self.eval_int_term(arg, assignment, depth + 1)?);
                }
                for i in 0..values.len() {
                    for j in i + 1..values.len() {
                        if values[i] == values[j] {
                            return Some(false);
                        }
                    }
                }
                Some(true)
            }
            Head::Ite if term.args.len() == 3 => {
                let cond = self.eval_bool_term(term.args[0], assignment, depth + 1)?;
                self.eval_bool_term(
                    if cond { term.args[1] } else { term.args[2] },
                    assignment,
                    depth + 1,
                )
            }
            _ => None,
        }
    }

    /// A candidate assignment is a genuine model of this
    /// oracle branch only for a pure Int/Bool step where
    /// every decided Bool term evaluates to its truth,
    /// merged classes agree, disequalities hold, and
    /// uninterpreted applications are congruent.
    fn validate_int_model(&self, assignment: &BTreeMap<usize, i128>) -> bool {
        if self
            .terms
            .iter()
            .any(|t| !matches!(t.sort, Sort::Int | Sort::Bool))
        {
            return false;
        }
        for id in 0..self.terms.len() {
            if self.terms[id].sort == Sort::Bool {
                if let Some(value) = self.truth(id) {
                    if self.eval_bool_term(id, assignment, 0) != Some(value) {
                        return false;
                    }
                }
            }
        }
        let classes = self.class_map();
        for members in classes.values() {
            let mut int_value: Option<i128> = None;
            for &member in members {
                if self.terms[member].sort == Sort::Int {
                    match self.eval_int_term(member, assignment, 0) {
                        Some(value) => match int_value {
                            Some(old) if old != value => return false,
                            _ => int_value = Some(value),
                        },
                        None => return false,
                    }
                }
            }
        }
        for &(a, b) in &self.diseq {
            if self.terms[a].sort == Sort::Int && self.terms[b].sort == Sort::Int {
                match (
                    self.eval_int_term(a, assignment, 0),
                    self.eval_int_term(b, assignment, 0),
                ) {
                    (Some(x), Some(y)) if x != y => {}
                    _ => return false,
                }
            }
        }
        // Congruence for uninterpreted applications and
        // other base atoms with arguments.
        for i in 0..self.terms.len() {
            for j in i + 1..self.terms.len() {
                let (a, b) = (&self.terms[i], &self.terms[j]);
                if a.head.key().is_none() || a.head.key() != b.head.key() {
                    continue;
                }
                if a.args.len() != b.args.len() || a.args.is_empty() {
                    continue;
                }
                let args_equal = a.args.iter().zip(b.args.iter()).all(|(&x, &y)| {
                    match (
                        self.eval_int_term(x, assignment, 0),
                        self.eval_int_term(y, assignment, 0),
                    ) {
                        (Some(u), Some(v)) => u == v,
                        _ => self
                            .eval_bool_term(x, assignment, 0)
                            .zip(self.eval_bool_term(y, assignment, 0))
                            .map(|(u, v)| u == v)
                            .unwrap_or(false),
                    }
                });
                if args_equal && a.sort == Sort::Int {
                    match (
                        self.eval_int_term(i, assignment, 0),
                        self.eval_int_term(j, assignment, 0),
                    ) {
                        (Some(u), Some(v)) if u == v => {}
                        _ => return false,
                    }
                }
            }
        }
        true
    }

    /// Bound on a base atom proven by the relaxation, or
    /// `None` when unbounded beyond the search cap or the
    /// relaxation cannot decide.
    fn relaxation_bound(
        &self,
        constraints: &[LinConstraint],
        var: usize,
        upper: bool,
    ) -> Option<i128> {
        // `valid(k)`: k is a proven bound -- for upper,
        // `var >= k + 1` is infeasible; for lower,
        // `var <= k - 1` is infeasible.
        let valid = |k: i128| -> Option<bool> {
            let mut trial = constraints.to_vec();
            if upper {
                trial.push(LinConstraint::Le(
                    LinExpr::var(var).scale(-1).unwrap_or_default(),
                    -(k + 1),
                ));
            } else {
                trial.push(LinConstraint::Le(LinExpr::var(var), k - 1));
            }
            match lia_feasible(&trial) {
                TheoryCheck::Unsat => Some(true),
                TheoryCheck::Sat => Some(false),
                TheoryCheck::Unknown(_) => None,
            }
        };
        let mut magnitude: i128 = 1;
        loop {
            let k = if upper { magnitude } else { -magnitude };
            if valid(k)? {
                break;
            }
            if magnitude >= 4096 {
                return None;
            }
            magnitude *= 2;
        }
        let (mut lo, mut hi) = (-magnitude, magnitude);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if valid(mid)? {
                if upper {
                    hi = mid;
                } else {
                    lo = mid;
                }
            } else if upper {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Some(if upper { hi } else { lo })
    }

    /// Nonlinear leaf decision after the relaxation and
    /// circuit both report satisfiable. Returns an
    /// outcome when enumeration proves unsatisfiability
    /// or a concrete assignment is a genuine model;
    /// `None` leaves the step abstracted.
    fn nonlinear_leaf(&mut self) -> Option<OracleOutcome> {
        let constraints = self.poly_constraints();
        // Ring identities cancel the nonlinear terms out
        // of the constraint difference, so also trigger
        // when any Int term of the step is nonlinear.
        let term_nonlinear = (0..self.terms.len()).any(|id| {
            self.terms[id].sort == Sort::Int
                && self
                    .poly_expr(id)
                    .map(|p| p.has_nonlinear())
                    .unwrap_or(false)
        });
        if !term_nonlinear && !constraints.iter().any(|(p, _)| p.has_nonlinear()) {
            return None;
        }
        let mut var_set: BTreeSet<usize> = constraints
            .iter()
            .flat_map(|(p, _)| p.base_vars())
            .collect();
        if var_set.len() <= 8 {
            // Constant-difference constraints name no
            // variable, but a genuine model still assigns
            // the step's base atoms.
            for id in 0..self.terms.len() {
                if self.terms[id].sort == Sort::Int {
                    if let Some(poly) = self.poly_expr(id) {
                        var_set.extend(poly.base_vars());
                    }
                }
            }
        }
        let base_vars: Vec<usize> = var_set.into_iter().collect();
        if base_vars.is_empty() || base_vars.len() > 8 {
            return None;
        }
        let satisfies = |assignment: &BTreeMap<usize, i128>| -> bool {
            constraints.iter().all(|(poly, cmp)| {
                poly.eval(assignment)
                    .map(|value| cmp.holds(value))
                    .unwrap_or(true)
            })
        };
        // Bounded enumeration with relaxation-proven
        // bounds: no assignment in the box satisfies the
        // polynomial constraints, so the branch is unsat.
        let relaxation = self.lia_constraints(&[]);
        let mut ranges: Vec<(i128, i128)> = Vec::new();
        let mut bounded = true;
        for &var in &base_vars {
            match (
                self.relaxation_bound(&relaxation, var, false),
                self.relaxation_bound(&relaxation, var, true),
            ) {
                (Some(lo), Some(hi)) if lo <= hi => ranges.push((lo, hi)),
                _ => {
                    bounded = false;
                    break;
                }
            }
        }
        if bounded {
            let combos: Option<usize> = ranges.iter().try_fold(1usize, |acc, (lo, hi)| {
                let span = usize::try_from(hi - lo + 1).ok()?;
                acc.checked_mul(span)
            });
            if let Some(combos) = combos.filter(|c| *c <= MAX_ENUM_COMBOS) {
                let _ = combos;
                let mut indices = vec![0usize; base_vars.len()];
                loop {
                    let assignment: BTreeMap<usize, i128> = base_vars
                        .iter()
                        .zip(ranges.iter())
                        .zip(indices.iter())
                        .map(|((&var, &(lo, _)), &idx)| (var, lo + idx as i128))
                        .collect();
                    if satisfies(&assignment) {
                        if self.validate_int_model(&assignment) {
                            let mut flags = self.abstracted.clone();
                            flags.remove(NONLINEAR_REASON);
                            flags.remove(DIVMOD_REASON);
                            return Some(OracleOutcome::Sat(flags));
                        }
                        return None;
                    }
                    // Odometer increment.
                    let mut pos = 0;
                    loop {
                        if pos >= base_vars.len() {
                            return Some(OracleOutcome::Unsat);
                        }
                        indices[pos] += 1;
                        let span = (ranges[pos].1 - ranges[pos].0 + 1) as usize;
                        if indices[pos] < span {
                            break;
                        }
                        indices[pos] = 0;
                        pos += 1;
                    }
                }
            }
        }
        // Small-value candidate search for a genuine
        // counterexample when enumeration cannot prove
        // unsatisfiability.
        let mut values: BTreeSet<i128> = (-4..=4).collect();
        for term in &self.terms {
            if let Some(v) = term.expr.atom().and_then(numeral_value) {
                if v.abs() <= 64 {
                    values.insert(v - 1);
                    values.insert(v);
                    values.insert(v + 1);
                }
            }
        }
        let values: Vec<i128> = values.into_iter().take(17).collect();
        let combos = values
            .len()
            .checked_pow(base_vars.len() as u32)
            .unwrap_or(usize::MAX);
        if combos > MAX_ENUM_COMBOS {
            return None;
        }
        let mut indices = vec![0usize; base_vars.len()];
        loop {
            let assignment: BTreeMap<usize, i128> = base_vars
                .iter()
                .zip(indices.iter())
                .map(|(&var, &idx)| (var, values[idx]))
                .collect();
            if satisfies(&assignment) && self.validate_int_model(&assignment) {
                let mut flags = self.abstracted.clone();
                flags.remove(NONLINEAR_REASON);
                flags.remove(DIVMOD_REASON);
                return Some(OracleOutcome::Sat(flags));
            }
            let mut pos = 0;
            loop {
                if pos >= base_vars.len() {
                    return None;
                }
                indices[pos] += 1;
                if indices[pos] < values.len() {
                    break;
                }
                indices[pos] = 0;
                pos += 1;
            }
        }
    }

    /// One sign branch on a monomial base atom whose sign
    /// is undecided, or `None`. Product monotonicity
    /// lemmas use the decided sign in each branch.
    fn nonlinear_sign_branch(&mut self) -> Option<Vec<Box<dyn Fn(&mut Oracle)>>> {
        let constraints = self.poly_constraints();
        let mut vars: BTreeSet<usize> = BTreeSet::new();
        for (poly, _) in &constraints {
            for monomial in poly.coeffs.keys() {
                if monomial.len() >= 2 {
                    vars.extend(monomial.iter().copied());
                }
            }
        }
        for var in vars {
            if var >= self.terms.len() {
                continue;
            }
            let expr = sexpr_list(vec![
                sexpr_atom(">="),
                self.terms[var].expr.clone(),
                sexpr_atom("0"),
            ]);
            // Already decided?
            let key = format!("{}|{:?}", expr.print(), Sort::Bool);
            if let Some(&id) = self.index.get(&key) {
                if self.truth(id).is_some() {
                    continue;
                }
            }
            return Some(vec![
                Box::new(move |o: &mut Oracle| {
                    let id = o.register(&expr, Some(Sort::Bool), 0);
                    let target = o.true_id;
                    o.union(id, target);
                }),
                Box::new(move |o: &mut Oracle| {
                    let expr = sexpr_list(vec![
                        sexpr_atom(">="),
                        o.terms[var].expr.clone(),
                        sexpr_atom("0"),
                    ]);
                    let id = o.register(&expr, Some(Sort::Bool), 0);
                    let target = o.false_id;
                    o.union(id, target);
                }),
            ]);
        }
        None
    }
}

// ---------- FP arithmetic circuits ----------
//
// Exact IEEE arithmetic over bit patterns, built as
// gate circuits in the BV blaster. The arithmetic term
// itself registers as a fresh pattern variable; the
// circuit check adds a linking constraint: either the
// operation's NaN case holds and the pattern is an
// arbitrary NaN (SMT-LIB has one NaN value, its bit
// pattern is not specified), or the pattern equals the
// computed result. Rounding is exact for all five
// modes: producers hand `fp_round_pack` a magnitude
// integer `m`, a scale exponent, and a sticky bit
// meaning the true magnitude lies in `[m, m+1)` units
// of the scale (strictly above `m` when sticky is set).
// Producers guarantee sticky implies `m` has at least
// `sb + 1` significant bits, so the sticky fraction is
// always below the rounding position.

type Bits = Vec<i32>;

fn bits_const(value: u128, width: usize) -> Bits {
    (0..width)
        .map(|i| {
            if i < 128 && (value >> i) & 1 == 1 {
                BV_TRUE
            } else {
                BV_FALSE
            }
        })
        .collect()
}

fn bits_extend(bits: &[i32], width: usize, sign: bool) -> Bits {
    let fill = if sign {
        *bits.last().unwrap_or(&BV_FALSE)
    } else {
        BV_FALSE
    };
    (0..width)
        .map(|i| bits.get(i).copied().unwrap_or(fill))
        .collect()
}

fn bits_ite(blaster: &mut Blaster, cond: i32, a: &[i32], b: &[i32]) -> Bits {
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| gate_ite!(blaster, cond, x, y))
        .collect()
}

fn bits_and(blaster: &mut Blaster, a: &[i32], b: &[i32]) -> Bits {
    a.iter()
        .zip(b.iter())
        .map(|(&x, &y)| gate_and!(blaster, x, y))
        .collect()
}

fn bits_not(bits: &[i32]) -> Bits {
    bits.iter().map(|b| -b).collect()
}

fn bits_is_zero(blaster: &mut Blaster, bits: &[i32]) -> i32 {
    let mut acc = BV_TRUE;
    for &bit in bits {
        acc = gate_and!(blaster, acc, -bit);
    }
    acc
}

fn bits_nonzero(blaster: &mut Blaster, bits: &[i32]) -> i32 {
    -bits_is_zero(blaster, bits)
}

fn bits_ult(blaster: &mut Blaster, a: &[i32], b: &[i32]) -> i32 {
    let width = a.len().max(b.len());
    let a = bits_extend(a, width, false);
    let b = bits_extend(b, width, false);
    blaster.ult_bits(&a, &b)
}

fn bits_ule(blaster: &mut Blaster, a: &[i32], b: &[i32]) -> i32 {
    -bits_ult(blaster, b, a)
}

fn bits_slt(blaster: &mut Blaster, a: &[i32], b: &[i32]) -> i32 {
    let width = a.len().max(b.len());
    let mut a = bits_extend(a, width, true);
    let mut b = bits_extend(b, width, true);
    if let Some(msb) = a.last_mut() {
        *msb = -*msb;
    }
    if let Some(msb) = b.last_mut() {
        *msb = -*msb;
    }
    blaster.ult_bits(&a, &b)
}

fn bits_sle(blaster: &mut Blaster, a: &[i32], b: &[i32]) -> i32 {
    -bits_slt(blaster, b, a)
}

fn bits_add(blaster: &mut Blaster, a: &[i32], b: &[i32], width: usize) -> Bits {
    let a = bits_extend(a, width, false);
    let b = bits_extend(b, width, false);
    blaster.add_bits(&a, &b, BV_FALSE).0
}

fn bits_sub(blaster: &mut Blaster, a: &[i32], b: &[i32], width: usize) -> Bits {
    let a = bits_extend(a, width, false);
    let b = bits_extend(b, width, false);
    blaster.sub_bits(&a, &b)
}

/// Signed exponent arithmetic at a fixed width.
fn exp_const(value: i128, width: usize) -> Bits {
    bits_const(value as u128, width)
}

fn exp_add(blaster: &mut Blaster, a: &[i32], b: &[i32]) -> Bits {
    let width = a.len();
    let b = bits_extend(b, width, true);
    blaster.add_bits(a, &b, BV_FALSE).0
}

fn exp_sub(blaster: &mut Blaster, a: &[i32], b: &[i32]) -> Bits {
    let width = a.len();
    let b = bits_extend(b, width, true);
    blaster.sub_bits(a, &b)
}

fn exp_max(blaster: &mut Blaster, a: &[i32], b: &[i32]) -> Bits {
    let lt = bits_slt(blaster, a, b);
    bits_ite!(blaster, lt, b, a)
}

/// Position of the highest set bit (0 for zero), as a
/// 16-bit unsigned value.
fn bits_bitlen(blaster: &mut Blaster, bits: &[i32]) -> Bits {
    let mut pos = bits_const(0, 16);
    for (i, &bit) in bits.iter().enumerate() {
        let candidate = bits_const(i as u128, 16);
        pos = bits_ite!(blaster, bit, &candidate, &pos);
    }
    pos
}

/// Shift right by a signed amount (amount <= 0 shifts
/// nothing), returning the shifted value at the same
/// width and a sticky bit for dropped nonzero bits.
fn bits_shift_right_sticky(blaster: &mut Blaster, bits: &[i32], amount: &[i32]) -> (Bits, i32) {
    let width = bits.len();
    let ew = amount.len();
    let cap = exp_const(width as i128 + 1, ew);
    let over = bits_slt(blaster, &cap, amount);
    let capped = bits_ite!(blaster, over, &cap, amount);
    let nonpos = bits_sle(blaster, amount, &exp_const(0, ew));
    let amt = bits_ite!(blaster, nonpos, &exp_const(0, ew), &capped);
    let amt_ext = bits_extend(&amt, width.max(ew), false);
    let shifted = blaster.shift_bits(bits, &amt_ext, ShiftKind::RightLogical);
    // Dropped bits: bits below the shift amount.
    let one = bits_const(1, width + 1);
    let amt_wide = bits_extend(&amt, width + 1, false);
    let shifted_one = blaster.shift_bits(&one, &amt_wide, ShiftKind::Left);
    let mask = bits_sub!(blaster, &shifted_one, &bits_const(1, width + 1), width + 1);
    let dropped = bits_and!(blaster, &bits_extend(bits, width + 1, false), &mask);
    let sticky = bits_nonzero(blaster, &dropped);
    (shifted, sticky)
}

/// Align a magnitude integer to a target scale:
/// `shift_right` is the signed amount to shift right
/// (negative shifts left into the output width; the
/// caller guarantees the value fits). Returns the
/// aligned value and the sticky bit for dropped bits.
fn bits_align(
    blaster: &mut Blaster,
    bits: &[i32],
    shift_right: &[i32],
    out_width: usize,
) -> (Bits, i32) {
    let ew = shift_right.len();
    // Shift right at the input width first: truncating
    // to the output width before shifting would drop
    // the high bits the shift is meant to keep. The
    // caller guarantees the shifted value fits.
    let (right_full, sticky) = bits_shift_right_sticky(blaster, bits, shift_right);
    let right = bits_extend(&right_full, out_width, false);
    let extended = bits_extend(bits, out_width, false);
    let neg_amount = blaster.neg_bits(shift_right);
    let left_amount = bits_extend(&neg_amount, out_width.max(ew), false);
    let left = blaster.shift_bits(&extended, &left_amount, ShiftKind::Left);
    let go_right = bits_sle(blaster, &exp_const(0, ew), shift_right);
    let aligned = bits_ite!(blaster, go_right, &right, &left);
    let sticky = gate_and!(blaster, sticky, go_right);
    (aligned, sticky)
}

struct FpUnpack {
    sign: i32,
    #[allow(dead_code)]
    exp_field: Bits,
    #[allow(dead_code)]
    frac: Bits,
    sig: Bits,
    /// Effective biased exponent (1 for subnormal/zero).
    e_eff: Bits,
    /// Normalized significand (top bit set) and its
    /// biased exponent; meaningful for finite nonzero.
    sig_norm: Bits,
    e_norm: Bits,
    is_nan: i32,
    is_inf: i32,
    is_zero: i32,
    ew: usize,
}

fn fp_unpack(blaster: &mut Blaster, pattern: &[i32], eb: usize, sb: usize) -> FpUnpack {
    let ew = (eb + 6).max(16);
    let frac: Bits = pattern[..sb - 1].to_vec();
    let exp_field: Bits = pattern[sb - 1..sb - 1 + eb].to_vec();
    let sign = pattern[eb + sb - 1];
    let exp_zero = bits_is_zero(blaster, &exp_field);
    let exp_ones = bits_is_zero(blaster, &bits_not(&exp_field));
    let frac_zero = bits_is_zero(blaster, &frac);
    let is_nan = gate_and!(blaster, exp_ones, -frac_zero);
    let is_inf = gate_and!(blaster, exp_ones, frac_zero);
    let is_zero = gate_and!(blaster, exp_zero, frac_zero);
    let hidden = -exp_zero;
    let mut sig = frac.clone();
    sig.push(hidden);
    let e_eff = bits_ite!(
        blaster,
        exp_zero,
        &exp_const(1, ew),
        &bits_extend(&exp_field, ew, false),
    );
    // Normalize the significand for mul/div/sqrt.
    let pos = bits_bitlen(blaster, &sig);
    let shift = exp_sub!(
        blaster,
        &exp_const(sb as i128 - 1, ew),
        &bits_extend(&pos, ew, false),
    );
    let (sig_norm, _) = bits_align!(blaster, &sig, &blaster.neg_bits(&shift), sb);
    let e_norm = exp_sub!(blaster, &e_eff, &shift);
    FpUnpack {
        sign,
        exp_field,
        frac,
        sig,
        e_eff,
        sig_norm,
        e_norm,
        is_nan,
        is_inf,
        is_zero,
        ew,
    }
}

fn fp_pattern_const(sign: i32, exp_field: u128, frac: u128, eb: usize, sb: usize) -> Bits {
    let mut out = bits_const(frac, sb - 1);
    out.extend(bits_const(exp_field, eb));
    out.push(sign);
    out
}

fn fp_zero_pattern(sign: i32, eb: usize, sb: usize) -> Bits {
    fp_pattern_const(sign, 0, 0, eb, sb)
}

fn fp_inf_pattern(sign: i32, eb: usize, sb: usize) -> Bits {
    fp_pattern_const(sign, (1u128 << eb) - 1, 0, eb, sb)
}

fn fp_max_pattern(sign: i32, eb: usize, sb: usize) -> Bits {
    fp_pattern_const(sign, (1u128 << eb) - 2, (1u128 << (sb - 1)) - 1, eb, sb)
}

/// Rounding increment decision from guard/round/sticky
/// fraction bits below the target ulp.
fn fp_round_increment(
    blaster: &mut Blaster,
    rm: &str,
    sign: i32,
    guard: i32,
    round: i32,
    sticky: i32,
    lsb: i32,
) -> i32 {
    let any = gate_or!(blaster, guard, gate_or!(blaster, round, sticky));
    match rm {
        "roundNearestTiesToEven" | "RNE" => {
            let rest = gate_or!(blaster, round, gate_or!(blaster, sticky, lsb));
            gate_and!(blaster, guard, rest)
        }
        "roundNearestTiesToAway" | "RNA" => guard,
        "roundTowardPositive" | "RTP" => gate_and!(blaster, -sign, any),
        "roundTowardNegative" | "RTN" => gate_and!(blaster, sign, any),
        _ => BV_FALSE, // roundTowardZero
    }
}

/// Round a magnitude `m * 2^e_lsb` (plus sticky fraction
/// below one unit of `m`) to the format, with the given
/// sign. Exact for every rounding mode, subnormals,
/// underflow to signed zero, and overflow to infinity
/// or max-finite per the mode.
fn fp_round_pack(
    blaster: &mut Blaster,
    sign: i32,
    m: &[i32],
    e_lsb: &[i32],
    sticky: i32,
    rm: &str,
    eb: usize,
    sb: usize,
) -> Bits {
    let ew = e_lsb.len();
    let bias: i128 = (1i128 << (eb - 1)) - 1;
    let emin = 1 - bias;
    let emax = bias;
    let pos = bits_bitlen(blaster, m);
    let e_norm = exp_add!(blaster, e_lsb, &bits_extend(&pos, ew, false));
    let e_base = exp_max!(blaster, &e_norm, &exp_const(emin, ew));
    // Shift so the kept field is significand + guard +
    // round bits.
    let shift = exp_sub!(
        blaster,
        &exp_sub!(blaster, &e_base, &exp_const(sb as i128 - 1, ew)),
        &exp_add!(blaster, e_lsb, &exp_const(2, ew)),
    );
    let (aligned, dropped) = bits_align!(blaster, m, &shift, sb + 3);
    let sticky_total = gate_or!(blaster, sticky, dropped);
    let increment = fp_round_increment(
        blaster,
        rm,
        sign,
        aligned[1],
        aligned[0],
        sticky_total,
        aligned[2],
    );
    let inc_bits = {
        let mut v = bits_const(0, sb + 3);
        v[2] = increment;
        v
    };
    let rounded = bits_add!(blaster, &aligned, &inc_bits, sb + 3);
    let s: Bits = rounded[2..].to_vec(); // sb + 1 bits
    let overflow_sig = s[sb];
    let s_shifted: Bits = {
        let mut v = s[1..].to_vec();
        v.push(BV_FALSE);
        v
    };
    let s_final = bits_ite!(blaster, overflow_sig, &s_shifted, &s);
    let e_final = exp_add!(blaster, &e_norm, &bits_extend(&[overflow_sig], ew, false));
    let is_zero = bits_is_zero(blaster, &s_final);
    let overflow = gate_and!(
        blaster,
        bits_slt(blaster, &exp_const(emax, ew), &e_final),
        -is_zero
    );
    // Normal / subnormal pack.
    let e_pack = exp_max!(blaster, &e_final, &exp_const(emin, ew));
    let exp_field_full = exp_add!(blaster, &e_pack, &exp_const(bias, ew));
    let is_sub = bits_ult(blaster, &s_final, &bits_const(1u128 << (sb - 1), sb + 1));
    let exp_bits = bits_ite!(
        blaster,
        is_sub,
        &bits_const(0, eb),
        &exp_field_full[..eb].to_vec(),
    );
    let mut pattern: Bits = s_final[..sb - 1].to_vec();
    pattern.extend(exp_bits);
    pattern.push(sign);
    // Overflow result per rounding mode and sign.
    let to_inf = match rm {
        "roundTowardZero" | "RTZ" => BV_FALSE,
        "roundTowardPositive" | "RTP" => -sign,
        "roundTowardNegative" | "RTN" => sign,
        _ => BV_TRUE,
    };
    let overflow_pattern = bits_ite!(
        blaster,
        to_inf,
        &fp_inf_pattern(sign, eb, sb),
        &fp_max_pattern(sign, eb, sb),
    );
    let nonzero = bits_ite!(blaster, overflow, &overflow_pattern, &pattern);
    bits_ite!(blaster, is_zero, &fp_zero_pattern(sign, eb, sb), &nonzero)
}

/// Add two exact finite magnitudes with signs:
/// `sign_a * m_a * 2^e_a + sign_b * m_b * 2^e_b`,
/// rounded. `zero_sign` is the sign of an exact zero
/// result (the caller applies the IEEE zero-sign rule).
#[allow(clippy::too_many_arguments)]
fn fp_add_finite(
    blaster: &mut Blaster,
    sign_a: i32,
    m_a: &[i32],
    e_a: &[i32],
    sign_b: i32,
    m_b: &[i32],
    e_b: &[i32],
    zero_sign: i32,
    rm: &str,
    eb: usize,
    sb: usize,
) -> Bits {
    let ew = e_a.len();
    let max_w = m_a.len().max(m_b.len());
    let out_w = max_w + 5;
    let top_a = exp_add!(blaster, e_a, &exp_const(m_a.len() as i128, ew));
    let top_b = exp_add!(blaster, e_b, &exp_const(m_b.len() as i128, ew));
    let top = exp_max!(blaster, &top_a, &top_b);
    let scale = exp_sub!(blaster, &top, &exp_const(out_w as i128 - 1, ew));
    let shift_a = exp_sub!(blaster, &scale, e_a);
    let shift_b = exp_sub!(blaster, &scale, e_b);
    let (aligned_a, sticky_a) = bits_align!(blaster, m_a, &shift_a, out_w);
    let (aligned_b, sticky_b) = bits_align!(blaster, m_b, &shift_b, out_w);
    let same_sign = -gate_xor!(blaster, sign_a, sign_b);
    // Same sign: magnitude sum.
    let sum = bits_add!(blaster, &aligned_a, &aligned_b, out_w + 1);
    let sum_sticky = gate_or!(blaster, sticky_a, sticky_b);
    // Different signs: magnitude difference. The sticky
    // tail makes the aligned value a strict lower bound,
    // so magnitude comparison is lexicographic on
    // (aligned, sticky).
    let a_gt = {
        let gt = bits_ult(blaster, &aligned_b, &aligned_a);
        let eq = blaster.eq_bits(&aligned_a, &aligned_b);
        let sticky_gt = gate_and!(blaster, sticky_a, -sticky_b);
        gate_or!(blaster, gt, gate_and!(blaster, eq, sticky_gt))
    };
    let larger = bits_ite!(blaster, a_gt, &aligned_a, &aligned_b);
    let smaller = bits_ite!(blaster, a_gt, &aligned_b, &aligned_a);
    let smaller_sticky = gate_ite!(blaster, a_gt, sticky_b, sticky_a);
    let diff = bits_sub!(blaster, &larger, &smaller, out_w + 1);
    // diff - delta, delta in (0,1): represent as
    // (diff - 1) + (1 - delta), a sticky fraction.
    let diff_minus_one = bits_sub!(blaster, &diff, &bits_const(1, out_w + 1), out_w + 1);
    let diff_m = bits_ite!(blaster, smaller_sticky, &diff_minus_one, &diff);
    let diff_sign = gate_ite!(blaster, a_gt, sign_a, sign_b);
    let m = bits_ite!(blaster, same_sign, &sum, &diff_m);
    let sticky = gate_ite!(blaster, same_sign, sum_sticky, smaller_sticky);
    let sign = gate_ite!(blaster, same_sign, sign_a, diff_sign);
    let is_zero = gate_and!(blaster, bits_is_zero(blaster, &m), -sticky);
    let packed = fp_round_pack!(blaster, sign, &m, &scale, sticky, rm, eb, sb);
    bits_ite!(
        blaster,
        is_zero,
        &fp_zero_pattern(zero_sign, eb, sb),
        &packed,
    )
}

fn fp_rm_of(term: &TermInfo) -> Option<String> {
    term.expr
        .items()
        .get(1)
        .and_then(|e| e.atom())
        .filter(|a| ROUNDING_MODES.contains(a))
        .map(str::to_string)
}

fn fp_format_supported(eb: usize, sb: usize) -> bool {
    (2..=32).contains(&eb) && (2..=256).contains(&sb) && eb + sb <= 256
}

impl Oracle {
    fn fp_pattern_bits(&mut self, blaster: &mut Blaster, id: usize) -> Option<Bits> {
        let pattern = self.fp_pattern(id);
        blaster.bits_of_bv_expr(&pattern).ok()
    }

    /// Exact circuit for an FP arithmetic / conversion
    /// term: `(nan_case, computed_pattern)`. `None` is
    /// outside the supported fragment (the caller records
    /// abstraction; the pattern stays a fresh variable).
    fn fp_arith_bits(&mut self, blaster: &mut Blaster, id: usize) -> Option<(i32, Bits)> {
        let term = self.terms[id].clone();
        let Sort::Fp(eb, sb) = term.sort else {
            return None;
        };
        if !fp_format_supported(eb, sb) {
            return None;
        }
        let Head::FpOp(op) = &term.head else {
            return None;
        };
        let bias: i128 = (1i128 << (eb - 1)) - 1;
        match op.as_str() {
            "fp.add" | "fp.sub" if term.args.len() == 3 => {
                let rm = fp_rm_of(&term)?;
                let mut pa = self.fp_pattern_bits(blaster, term.args[1])?;
                let mut pb = self.fp_pattern_bits(blaster, term.args[2])?;
                if op == "fp.add" {
                    let items = term.expr.items();
                    if items.len() == 4 && items[2].print() > items[3].print() {
                        std::mem::swap(&mut pa, &mut pb);
                    }
                }
                let a = fp_unpack(blaster, &pa, eb, sb);
                let b = fp_unpack(blaster, &pb, eb, sb);
                let ew = a.ew;
                let sign_b = if op == "fp.sub" { -b.sign } else { b.sign };
                let inf_conflict = gate_and!(
                    blaster,
                    a.is_inf,
                    gate_and!(blaster, b.is_inf, gate_xor!(blaster, a.sign, sign_b)),
                );
                let nan_case =
                    gate_or!(blaster, gate_or!(blaster, a.is_nan, b.is_nan), inf_conflict);
                let inf_case = gate_or!(blaster, a.is_inf, b.is_inf);
                let inf_sign = gate_ite!(blaster, a.is_inf, a.sign, sign_b);
                let e_a = exp_sub!(blaster, &a.e_eff, &exp_const(bias + sb as i128 - 1, ew));
                let e_b = exp_sub!(blaster, &b.e_eff, &exp_const(bias + sb as i128 - 1, ew));
                let zero_sign = {
                    let same = -gate_xor!(blaster, a.sign, sign_b);
                    let rtn = if matches!(rm.as_str(), "roundTowardNegative" | "RTN") {
                        BV_TRUE
                    } else {
                        BV_FALSE
                    };
                    gate_ite!(blaster, same, a.sign, rtn)
                };
                let finite = fp_add_finite!(
                    blaster, a.sign, &a.sig, &e_a, sign_b, &b.sig, &e_b, zero_sign, &rm, eb, sb,
                );
                let computed = bits_ite!(
                    blaster,
                    inf_case,
                    &fp_inf_pattern(inf_sign, eb, sb),
                    &finite,
                );
                Some((nan_case, computed))
            }
            "fp.mul" if term.args.len() == 3 => {
                let rm = fp_rm_of(&term)?;
                let mut pa = self.fp_pattern_bits(blaster, term.args[1])?;
                let mut pb = self.fp_pattern_bits(blaster, term.args[2])?;
                {
                    let items = term.expr.items();
                    if items.len() == 4 && items[2].print() > items[3].print() {
                        std::mem::swap(&mut pa, &mut pb);
                    }
                }
                let a = fp_unpack(blaster, &pa, eb, sb);
                let b = fp_unpack(blaster, &pb, eb, sb);
                let ew = a.ew;
                let sign = gate_xor!(blaster, a.sign, b.sign);
                let inf_zero = gate_or!(
                    blaster,
                    gate_and!(blaster, a.is_inf, b.is_zero),
                    gate_and!(blaster, b.is_inf, a.is_zero),
                );
                let nan_case = gate_or!(blaster, gate_or!(blaster, a.is_nan, b.is_nan), inf_zero);
                let inf_case = gate_or!(blaster, a.is_inf, b.is_inf);
                let zero_case = gate_or!(blaster, a.is_zero, b.is_zero);
                let m = {
                    let ae = bits_extend(&a.sig, 2 * sb, false);
                    let be = bits_extend(&b.sig, 2 * sb, false);
                    blaster.mul_bits(&ae, &be)
                };
                let e = exp_sub!(
                    blaster,
                    &exp_add!(blaster, &a.e_eff, &b.e_eff),
                    &exp_const(2 * bias + 2 * (sb as i128 - 1), ew),
                );
                let finite = fp_round_pack!(blaster, sign, &m, &e, BV_FALSE, &rm, eb, sb);
                let computed = bits_ite!(
                    blaster,
                    inf_case,
                    &fp_inf_pattern(sign, eb, sb),
                    &bits_ite!(blaster, zero_case, &fp_zero_pattern(sign, eb, sb), &finite),
                );
                Some((nan_case, computed))
            }
            "fp.div" if term.args.len() == 3 => {
                let rm = fp_rm_of(&term)?;
                let pa = self.fp_pattern_bits(blaster, term.args[1])?;
                let pb = self.fp_pattern_bits(blaster, term.args[2])?;
                let a = fp_unpack(blaster, &pa, eb, sb);
                let b = fp_unpack(blaster, &pb, eb, sb);
                let ew = a.ew;
                let sign = gate_xor!(blaster, a.sign, b.sign);
                let nan_case = gate_or!(
                    blaster,
                    gate_or!(blaster, a.is_nan, b.is_nan),
                    gate_or!(
                        blaster,
                        gate_and!(blaster, a.is_inf, b.is_inf),
                        gate_and!(blaster, a.is_zero, b.is_zero),
                    ),
                );
                let inf_case =
                    gate_or!(blaster, a.is_inf, gate_and!(blaster, -a.is_zero, b.is_zero));
                let zero_case = gate_or!(blaster, a.is_zero, b.is_inf);
                let width = 2 * sb + 2;
                let numerator = {
                    let mut v = bits_const(0, sb + 2);
                    v.extend(a.sig_norm.iter().copied());
                    bits_extend(&v, width, false)
                };
                let divisor = bits_extend(&b.sig_norm, width, false);
                let (quot, rem) = blaster.divmod_unsigned(&numerator, &divisor);
                let sticky = bits_nonzero(blaster, &rem);
                let e = exp_sub!(
                    blaster,
                    &exp_sub!(blaster, &a.e_norm, &b.e_norm),
                    &exp_const(sb as i128 + 2, ew),
                );
                let finite = fp_round_pack!(blaster, sign, &quot, &e, sticky, &rm, eb, sb);
                let computed = bits_ite!(
                    blaster,
                    inf_case,
                    &fp_inf_pattern(sign, eb, sb),
                    &bits_ite!(blaster, zero_case, &fp_zero_pattern(sign, eb, sb), &finite),
                );
                Some((nan_case, computed))
            }
            "fp.fma" if term.args.len() == 4 => {
                let rm = fp_rm_of(&term)?;
                let pa = self.fp_pattern_bits(blaster, term.args[1])?;
                let pb = self.fp_pattern_bits(blaster, term.args[2])?;
                let pc = self.fp_pattern_bits(blaster, term.args[3])?;
                let a = fp_unpack(blaster, &pa, eb, sb);
                let b = fp_unpack(blaster, &pb, eb, sb);
                let c = fp_unpack(blaster, &pc, eb, sb);
                let ew = a.ew;
                let prod_sign = gate_xor!(blaster, a.sign, b.sign);
                let prod_nan = gate_or!(
                    blaster,
                    gate_and!(blaster, a.is_inf, b.is_zero),
                    gate_and!(blaster, b.is_inf, a.is_zero),
                );
                let prod_inf = gate_or!(blaster, a.is_inf, b.is_inf);
                let inf_conflict = gate_and!(
                    blaster,
                    prod_inf,
                    gate_and!(blaster, c.is_inf, gate_xor!(blaster, prod_sign, c.sign)),
                );
                let nan_case = gate_or!(
                    blaster,
                    gate_or!(blaster, a.is_nan, gate_or!(blaster, b.is_nan, c.is_nan)),
                    gate_or!(blaster, prod_nan, inf_conflict),
                );
                let inf_case = gate_or!(blaster, prod_inf, c.is_inf);
                let inf_sign = gate_ite!(blaster, prod_inf, prod_sign, c.sign);
                let m_prod = {
                    let ae = bits_extend(&a.sig, 2 * sb, false);
                    let be = bits_extend(&b.sig, 2 * sb, false);
                    blaster.mul_bits(&ae, &be)
                };
                let e_prod = exp_sub!(
                    blaster,
                    &exp_add!(blaster, &a.e_eff, &b.e_eff),
                    &exp_const(2 * bias + 2 * (sb as i128 - 1), ew),
                );
                let e_c = exp_sub!(blaster, &c.e_eff, &exp_const(bias + sb as i128 - 1, ew));
                let zero_sign = {
                    let same = -gate_xor!(blaster, prod_sign, c.sign);
                    let rtn = if matches!(rm.as_str(), "roundTowardNegative" | "RTN") {
                        BV_TRUE
                    } else {
                        BV_FALSE
                    };
                    gate_ite!(blaster, same, prod_sign, rtn)
                };
                let finite = fp_add_finite!(
                    blaster, prod_sign, &m_prod, &e_prod, c.sign, &c.sig, &e_c, zero_sign, &rm, eb,
                    sb,
                );
                let computed = bits_ite!(
                    blaster,
                    inf_case,
                    &fp_inf_pattern(inf_sign, eb, sb),
                    &finite,
                );
                Some((nan_case, computed))
            }
            "fp.sqrt" if term.args.len() == 2 => {
                let rm = fp_rm_of(&term)?;
                let pa = self.fp_pattern_bits(blaster, term.args[1])?;
                let a = fp_unpack(blaster, &pa, eb, sb);
                let ew = a.ew;
                let negative = gate_and!(blaster, a.sign, -a.is_zero);
                let nan_case = gate_or!(blaster, a.is_nan, negative);
                // Parity adjustment: make the unbiased
                // exponent even.
                let e_unbiased = exp_sub!(blaster, &a.e_norm, &exp_const(bias, ew));
                let odd = e_unbiased[0];
                let sig_adj = {
                    let shifted: Bits = {
                        let mut v = vec![BV_FALSE];
                        v.extend(a.sig_norm.iter().copied());
                        v
                    };
                    bits_ite!(
                        blaster,
                        odd,
                        &shifted,
                        &bits_extend(&a.sig_norm, sb + 1, false),
                    )
                };
                let e_adj = exp_sub!(blaster, &e_unbiased, &bits_extend(&[odd], ew, false));
                // Radicand sig_adj << (sb + 3), root has
                // sb + 2 bits.
                let n = sb + 2;
                let radicand = {
                    let mut v = bits_const(0, sb + 3);
                    v.extend(sig_adj.iter().copied());
                    bits_extend(&v, 2 * n, false)
                };
                let mut rem = bits_const(0, 2 * n + 2);
                let mut root = bits_const(0, n);
                for i in (0..n).rev() {
                    let mut next_rem: Bits = vec![radicand[2 * i], radicand[2 * i + 1]];
                    next_rem.extend(rem[..2 * n].iter().copied());
                    rem = next_rem;
                    let mut trial: Bits = vec![BV_TRUE, BV_FALSE];
                    trial.extend(root.iter().copied());
                    trial = bits_extend(&trial, 2 * n + 2, false);
                    let ge = -bits_ult(blaster, &rem, &trial);
                    let diff = bits_sub!(blaster, &rem, &trial, 2 * n + 2);
                    rem = bits_ite!(blaster, ge, &diff, &rem);
                    let mut next_root: Bits = vec![ge];
                    next_root.extend(root[..n - 1].iter().copied());
                    root = next_root;
                }
                let sticky = bits_nonzero(blaster, &rem);
                let e = {
                    let numerator = exp_sub!(blaster, &e_adj, &exp_const(2 * sb as i128 + 2, ew));
                    // e_adj is even; arithmetic shift by 1.
                    let mut v: Bits = numerator[1..].to_vec();
                    v.push(*numerator.last().unwrap_or(&BV_FALSE));
                    v
                };
                let finite = fp_round_pack!(blaster, BV_FALSE, &root, &e, sticky, &rm, eb, sb);
                let computed = bits_ite!(
                    blaster,
                    a.is_inf,
                    &fp_inf_pattern(BV_FALSE, eb, sb),
                    &bits_ite!(
                        blaster,
                        a.is_zero,
                        &fp_zero_pattern(a.sign, eb, sb),
                        &finite,
                    ),
                );
                Some((nan_case, computed))
            }
            "fp.rem" if term.args.len() == 2 && eb <= 8 => {
                let pa = self.fp_pattern_bits(blaster, term.args[0])?;
                let pb = self.fp_pattern_bits(blaster, term.args[1])?;
                let a = fp_unpack(blaster, &pa, eb, sb);
                let b = fp_unpack(blaster, &pb, eb, sb);
                let ew = a.ew;
                let nan_case = gate_or!(
                    blaster,
                    gate_or!(blaster, a.is_nan, b.is_nan),
                    gate_or!(blaster, a.is_inf, b.is_zero),
                );
                let d = exp_sub!(blaster, &a.e_eff, &b.e_eff);
                let ka = exp_sub!(blaster, &a.e_eff, &exp_const(bias + sb as i128 - 1, ew));
                let kb = exp_sub!(blaster, &b.e_eff, &exp_const(bias + sb as i128 - 1, ew));
                // d >= 0: long division of sig_a << d by
                // sig_b, quotient parity from the last
                // quotient bit.
                let d_max = (1usize << eb) - 2;
                let num_width = sb + d_max;
                let numerator = {
                    let extended = bits_extend(&a.sig, num_width, false);
                    let amount = bits_extend(&d, num_width.max(ew), false);
                    blaster.shift_bits(&extended, &amount, ShiftKind::Left)
                };
                let divisor = bits_extend(&b.sig, sb + 1, false);
                let mut rem = bits_const(0, sb + 1);
                let mut q_odd = BV_FALSE;
                for i in (0..num_width).rev() {
                    let mut next_rem: Bits = vec![numerator[i]];
                    next_rem.extend(rem[..sb].iter().copied());
                    rem = next_rem;
                    let ge = -bits_ult(blaster, &rem, &divisor);
                    let diff = bits_sub!(blaster, &rem, &divisor, sb + 1);
                    rem = bits_ite!(blaster, ge, &diff, &rem);
                    q_odd = ge;
                }
                let r_pos: Bits = rem[..sb].to_vec();
                let twice_r = {
                    let mut v = vec![BV_FALSE];
                    v.extend(r_pos.iter().copied());
                    v
                };
                let b_ext = bits_extend(&b.sig, sb + 1, false);
                let adjust_pos = {
                    let gt = bits_ult(blaster, &b_ext, &twice_r);
                    let eq = blaster.eq_bits(&twice_r, &b_ext);
                    gate_or!(blaster, gt, gate_and!(blaster, eq, q_odd))
                };
                let m_pos = bits_ite!(
                    blaster,
                    adjust_pos,
                    &bits_sub!(blaster, &b.sig, &r_pos, sb + 1),
                    &bits_extend(&r_pos, sb + 1, false),
                );
                // d < 0: fixed-point division at width
                // 2sb + 2 (exact while d >= -(sb + 1);
                // below that the dividend is the result).
                let width = 2 * sb + 2;
                let t = blaster.neg_bits(&d);
                let big_b = {
                    let extended = bits_extend(&b.sig, width, false);
                    let amount = bits_extend(&t, width.max(ew), false);
                    blaster.shift_bits(&extended, &amount, ShiftKind::Left)
                };
                let big_a = bits_extend(&a.sig, width, false);
                let (quot, big_r) = blaster.divmod_unsigned(&big_a, &big_b);
                let twice_big_r = {
                    let mut v = vec![BV_FALSE];
                    v.extend(big_r.iter().copied());
                    bits_extend(&v, width + 1, false)
                };
                let adjust_neg = {
                    let gt = bits_ult(
                        blaster,
                        &bits_extend(&big_b, width + 1, false),
                        &twice_big_r,
                    );
                    let eq = blaster.eq_bits(&twice_big_r, &bits_extend(&big_b, width + 1, false));
                    gate_or!(blaster, gt, gate_and!(blaster, eq, quot[0]))
                };
                let m_neg = bits_ite!(
                    blaster,
                    adjust_neg,
                    &bits_sub!(blaster, &big_b, &big_r, width),
                    &big_r,
                );
                let d_nonneg = bits_sle(blaster, &exp_const(0, ew), &d);
                let adjust = gate_ite!(blaster, d_nonneg, adjust_pos, adjust_neg);
                let m = bits_ite!(
                    blaster,
                    d_nonneg,
                    &bits_extend(&m_pos, width, false),
                    &m_neg,
                );
                let e = bits_ite!(blaster, d_nonneg, &kb, &ka);
                let sign = gate_xor!(blaster, a.sign, adjust);
                let packed = fp_round_pack!(
                    blaster,
                    sign,
                    &m,
                    &e,
                    BV_FALSE,
                    "roundNearestTiesToEven",
                    eb,
                    sb,
                );
                let tiny = bits_slt(blaster, &d, &exp_const(-(sb as i128) - 1, ew));
                let computed = bits_ite!(
                    blaster,
                    b.is_inf,
                    &pa,
                    &bits_ite!(
                        blaster,
                        a.is_zero,
                        &fp_zero_pattern(a.sign, eb, sb),
                        &bits_ite!(blaster, tiny, &pa, &packed),
                    ),
                );
                Some((nan_case, computed))
            }
            "fp.roundToIntegral" if term.args.len() == 2 => {
                let rm = fp_rm_of(&term)?;
                let pa = self.fp_pattern_bits(blaster, term.args[1])?;
                let a = fp_unpack(blaster, &pa, eb, sb);
                let ew = a.ew;
                let e_unbiased = exp_sub!(blaster, &a.e_eff, &exp_const(bias, ew));
                let shift = exp_sub!(blaster, &exp_const(sb as i128 - 1, ew), &e_unbiased);
                let sig_ext = {
                    let mut v = bits_const(0, 2);
                    v.extend(a.sig.iter().copied());
                    v
                };
                let (aligned, dropped) = bits_shift_right_sticky(blaster, &sig_ext, &shift);
                let integer: Bits = aligned[2..].to_vec();
                let increment = fp_round_increment(
                    blaster, &rm, a.sign, aligned[1], aligned[0], dropped, integer[0],
                );
                let m = bits_add!(
                    blaster,
                    &integer,
                    &bits_extend(&[increment], sb, false),
                    sb + 1,
                );
                let packed = fp_round_pack!(
                    blaster,
                    a.sign,
                    &m,
                    &exp_const(0, ew),
                    BV_FALSE,
                    "roundNearestTiesToEven",
                    eb,
                    sb,
                );
                let already = bits_sle(blaster, &shift, &exp_const(0, ew));
                let computed = bits_ite!(
                    blaster,
                    a.is_inf,
                    &fp_inf_pattern(a.sign, eb, sb),
                    &bits_ite!(blaster, already, &pa, &packed),
                );
                Some((a.is_nan, computed))
            }
            "to_fp" | "to_fp_unsigned" if term.args.len() == 2 => {
                let rm = fp_rm_of(&term)?;
                let operand = term.args[1];
                let operand_sort = self.terms[operand].sort.clone();
                match operand_sort {
                    Sort::Fp(eb2, sb2) if op == "to_fp" && fp_format_supported(eb2, sb2) => {
                        let pa = self.fp_pattern_bits(blaster, operand)?;
                        let a = fp_unpack(blaster, &pa, eb2, sb2);
                        let ew = a.ew.max((eb + 6).max(16));
                        let bias2: i128 = (1i128 << (eb2 - 1)) - 1;
                        let e = exp_sub!(
                            blaster,
                            &bits_extend(&a.e_eff, ew, true),
                            &exp_const(bias2 + sb2 as i128 - 1, ew),
                        );
                        let finite =
                            fp_round_pack!(blaster, a.sign, &a.sig, &e, BV_FALSE, &rm, eb, sb);
                        let computed = bits_ite!(
                            blaster,
                            a.is_inf,
                            &fp_inf_pattern(a.sign, eb, sb),
                            &bits_ite!(
                                blaster,
                                a.is_zero,
                                &fp_zero_pattern(a.sign, eb, sb),
                                &finite,
                            ),
                        );
                        Some((a.is_nan, computed))
                    }
                    Sort::Bv(width) if width <= 256 => {
                        let bv_expr = self.bv_expr(operand);
                        let bits = blaster.bits_of_bv_expr(&bv_expr).ok()?;
                        let bits = bits_extend(&bits, width, false);
                        let ew = (eb + 6).max(16);
                        let (sign, magnitude) = if op == "to_fp" {
                            let sign = *bits.last().unwrap_or(&BV_FALSE);
                            let neg = blaster.neg_bits(&bits);
                            let magnitude = bits_ite!(blaster, sign, &neg, &bits);
                            (sign, magnitude)
                        } else {
                            (BV_FALSE, bits)
                        };
                        let computed = fp_round_pack!(
                            blaster,
                            sign,
                            &magnitude,
                            &exp_const(0, ew),
                            BV_FALSE,
                            &rm,
                            eb,
                            sb,
                        );
                        Some((BV_FALSE, computed))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `fp.to_sbv` / `fp.to_ubv`: `(representable,
    /// result_bits)`. When not representable (NaN,
    /// infinity, out of range) SMT-LIB leaves the result
    /// unspecified, so the caller links the fresh result
    /// variable only under `representable`.
    fn fp_to_bv_bits(&mut self, blaster: &mut Blaster, id: usize) -> Option<(i32, Bits)> {
        let term = self.terms[id].clone();
        let Sort::Bv(width) = term.sort else {
            return None;
        };
        if width == 0 || width > 256 || term.args.len() != 2 {
            return None;
        }
        let Head::FpOp(op) = &term.head else {
            return None;
        };
        let signed = op == "fp.to_sbv";
        let rm = fp_rm_of(&term)?;
        let operand = term.args[1];
        let Sort::Fp(eb, sb) = self.terms[operand].sort else {
            return None;
        };
        if !fp_format_supported(eb, sb) {
            return None;
        }
        let pa = self.fp_pattern_bits(blaster, operand)?;
        let a = fp_unpack(blaster, &pa, eb, sb);
        let ew = a.ew;
        let bias: i128 = (1i128 << (eb - 1)) - 1;
        let e_unbiased = exp_sub!(blaster, &a.e_eff, &exp_const(bias, ew));
        // Magnitude integer, rounded per rm, at width
        // width + sb + 3 (enough to see overflow).
        let out_w = width + sb + 3;
        let shift_left = exp_sub!(blaster, &e_unbiased, &exp_const(sb as i128 - 1, ew));
        let (aligned, dropped) =
            bits_align!(blaster, &a.sig, &blaster.neg_bits(&shift_left), out_w);
        // Rounding fraction exists only when shifting
        // right (shift_left < 0): guard/round bits are
        // the top dropped bits. Recompute them from a
        // sig << 2 alignment.
        let sig_ext = {
            let mut v = bits_const(0, 2);
            v.extend(a.sig.iter().copied());
            v
        };
        let shift_right = exp_sub!(blaster, &exp_const(sb as i128 - 1, ew), &e_unbiased);
        let (aligned_ext, dropped_ext) = bits_shift_right_sticky(blaster, &sig_ext, &shift_right);
        let integer_part: Bits = aligned_ext[2..].to_vec();
        let increment = fp_round_increment(
            blaster,
            &rm,
            a.sign,
            aligned_ext[1],
            aligned_ext[0],
            dropped_ext,
            integer_part[0],
        );
        let rounded_small = bits_add!(
            blaster,
            &integer_part,
            &bits_extend(&[increment], sb, false),
            out_w,
        );
        let exact_big = bits_sle(blaster, &exp_const(0, ew), &shift_left);
        let magnitude = bits_ite!(blaster, exact_big, &aligned, &rounded_small);
        let _ = dropped;
        // Range check.
        let limit: u128 = if signed {
            // Positive limit 2^(width-1)-1, negative
            // magnitude limit 2^(width-1); handled by
            // comparing against the sign-dependent limit
            // below as a bit pattern.
            0
        } else {
            if width >= 128 {
                u128::MAX
            } else {
                (1u128 << width) - 1
            }
        };
        let in_range = if signed {
            let pos_limit = {
                let mut v = bits_const(0, out_w);
                for bit in v.iter_mut().take(width - 1) {
                    *bit = BV_TRUE;
                }
                v
            };
            let neg_limit = {
                let mut v = bits_const(0, out_w);
                v[width - 1] = BV_TRUE;
                v
            };
            let limit_bits = bits_ite!(blaster, a.sign, &neg_limit, &pos_limit);
            bits_ule(blaster, &magnitude, &limit_bits)
        } else {
            let limit_bits = bits_const(limit, out_w);
            let mag_ok = if width >= 128 {
                // Magnitude width may exceed the limit
                // pattern; compare high bits to zero.
                let high_zero = bits_is_zero(blaster, &magnitude[width..]);
                let low_ok = bits_ule(
                    blaster,
                    &magnitude[..width.min(out_w)],
                    &bits_const(u128::MAX, width.min(out_w)),
                );
                gate_and!(blaster, high_zero, low_ok)
            } else {
                bits_ule(blaster, &magnitude, &limit_bits)
            };
            let sign_ok = gate_or!(blaster, -a.sign, bits_is_zero(blaster, &magnitude));
            gate_and!(blaster, mag_ok, sign_ok)
        };
        let finite = -gate_or!(blaster, a.is_nan, a.is_inf);
        // A left shift beyond the magnitude width would
        // saturate to zero in the alignment; that is out
        // of range, never a small result.
        let huge = gate_and!(
            blaster,
            bits_slt(blaster, &exp_const(out_w as i128, ew), &shift_left),
            -a.is_zero,
        );
        let representable = gate_and!(blaster, finite, gate_and!(blaster, in_range, -huge));
        let magnitude_trunc: Bits = magnitude[..width].to_vec();
        let negated = blaster.neg_bits(&magnitude_trunc);
        let result = if signed {
            bits_ite!(blaster, a.sign, &negated, &magnitude_trunc)
        } else {
            magnitude_trunc
        };
        Some((representable, result))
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
        // Nonlinear polynomial lemmas: ring identities,
        // square nonnegativity/tangents, product
        // monotonicity, and bounded enumeration decide
        // these; mutated twins fail with a concrete
        // counterexample, never an abstraction.
        let nonlinear: &[(&[&str], &str, &str)] = &[
            (&[], "(= (* x y) (* y x))", "(= (* x y) x)"),
            (&[], "(>= (* x x) 0)", "(> (* x x) 0)"),
            (&["(= (* x x) 2)"], "false", "false"),
            (
                &[],
                "(= (* (+ x 1) (+ x 1)) (+ (* x x) (* 2 x) 1))",
                "(= (* (+ x 1) (+ x 1)) (+ (* x x) (* 2 x) 2))",
            ),
            (&["> x 1", "> y 1"], "(> (* x y) x)", "(>= (* x y) (* x x))"),
            (&[">= x 0"], "(>= (* x (* x x)) 0)", "(> (* x (* x x)) 0)"),
            (
                &["(= (* x y) 6)", "(> x 1)", "(< x 3)"],
                "(= y 3)",
                "(= y 2)",
            ),
        ];
        for (premises, valid, mutated) in nonlinear {
            // The x*x = 2 case is stated as premises with
            // a false conclusion; its mutation is the
            // satisfiable x*x = 4, handled below.
            if *valid == "false" {
                continue;
            }
            let premises: Vec<String> = premises
                .iter()
                .map(|p| {
                    if p.starts_with('(') {
                        p.to_string()
                    } else {
                        format!("({p})")
                    }
                })
                .collect();
            let premise_refs: Vec<&str> = premises.iter().map(String::as_str).collect();
            assert_eq!(
                entails(INT_DECLS, &premise_refs, valid),
                Ok(true),
                "valid nonlinear lemma must check: {valid}"
            );
            assert_eq!(
                entails(INT_DECLS, &premise_refs, mutated),
                Ok(false),
                "mutated nonlinear lemma must not entail: {mutated}"
            );
        }
        assert_eq!(
            entails(INT_DECLS, &["(= (* x x) 2)"], "false"),
            Ok(true),
            "no integer square is 2 (enumeration over relaxation bounds)"
        );
        assert_eq!(
            entails(INT_DECLS, &["(= (* x x) 4)"], "false"),
            Ok(false),
            "x = 2 is a genuine counterexample"
        );
        // Beyond the fragment: x^2 = y^2 does not decide
        // x = y or x = -y by relaxation/enumeration
        // (unbounded), so it stays unchecked by name --
        // never a verdict either way.
        let err = entails(
            INT_DECLS,
            &[
                "(= (* x x) (* y y))",
                "(distinct x y)",
                "(distinct x (- y))",
            ],
            "false",
        )
        .expect_err("unbounded nonlinear stays abstracted");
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
        // FP arithmetic: exact bit-pattern circuits.
        // NaN propagation, identities, commutativity,
        // sqrt/rem/fma/division, rounding modes,
        // subnormals, overflow, and conversions decide;
        // mutated twins fail with a counterexample.
        let one = "(fp #b0 #b01111111 #b00000000000000000000000)";
        let two = "(fp #b0 #b10000000 #b00000000000000000000000)";
        let three = "(fp #b0 #b10000000 #b10000000000000000000000)";
        let seven = "(fp #b0 #b10000001 #b11000000000000000000000)";
        let arith: Vec<(Vec<String>, String, String)> = vec![
            (
                vec!["(fp.isNaN x)".into()],
                "(fp.isNaN (fp.mul roundNearestTiesToEven x y))".into(),
                "(fp.isNaN y)".into(),
            ),
            (
                vec![
                    "(not (fp.isNaN x))".into(),
                    "(not (fp.isInfinite x))".into(),
                ],
                "(not (fp.isNaN (fp.mul roundNearestTiesToEven x (_ +zero 8 24))))"
                    .into(),
                "(fp.isNaN (fp.mul roundNearestTiesToEven x (_ +zero 8 24)))"
                    .into(),
            ),
            (
                vec![],
                "(= (fp.add roundNearestTiesToEven x y) (fp.add roundNearestTiesToEven y x))"
                    .into(),
                "(= (fp.add roundNearestTiesToEven x y) (fp.sub roundNearestTiesToEven x y))"
                    .into(),
            ),
            (
                vec!["(not (fp.isNaN x))".into()],
                format!("(= (fp.mul roundNearestTiesToEven x {one}) x)"),
                format!("(= (fp.mul roundNearestTiesToEven x {one}) (fp.neg x))"),
            ),
            (
                vec![format!("(fp.lt x (_ +zero 8 24))")],
                "(fp.isNaN (fp.sqrt roundNearestTiesToEven x))".into(),
                "(not (fp.isNaN (fp.sqrt roundNearestTiesToEven x)))".into(),
            ),
            (
                vec![],
                format!("(= (fp.fma roundNearestTiesToEven {two} {three} {one}) {seven})"),
                format!("(= (fp.fma roundNearestTiesToEven {two} {three} {one}) {three})"),
            ),
            (
                vec![],
                // 1/3 in binary32 is 0x3EAAAAAB.
                format!(
                    "(= (fp.div roundNearestTiesToEven {one} {three}) (fp #b0 #b01111101 #b01010101010101010101011))"
                ),
                format!(
                    "(= (fp.div roundNearestTiesToEven {one} {three}) (fp #b0 #b01111101 #b01010101010101010101010))"
                ),
            ),
            (
                vec![],
                // rem(5, 2) = 1 exactly.
                format!(
                    "(= (fp.rem (fp #b0 #b10000001 #b01000000000000000000000) {two}) {one})"
                ),
                format!(
                    "(= (fp.rem (fp #b0 #b10000001 #b01000000000000000000000) {two}) {two})"
                ),
            ),
            (
                vec![],
                // roundToIntegral RTZ(1.5) = 1.
                format!(
                    "(= (fp.roundToIntegral roundTowardZero (fp #b0 #b01111111 #b10000000000000000000000)) {one})"
                ),
                format!(
                    "(= (fp.roundToIntegral roundTowardZero (fp #b0 #b01111111 #b10000000000000000000000)) {two})"
                ),
            ),
            (
                vec![],
                // Smallest subnormal doubled.
                "(= (fp.add roundNearestTiesToEven (fp #b0 #b00000000 #b00000000000000000000001) (fp #b0 #b00000000 #b00000000000000000000001)) (fp #b0 #b00000000 #b00000000000000000000010))"
                    .into(),
                "(= (fp.add roundNearestTiesToEven (fp #b0 #b00000000 #b00000000000000000000001) (fp #b0 #b00000000 #b00000000000000000000001)) (_ +zero 8 24))"
                    .into(),
            ),
            (
                vec![],
                // Overflow: RNE max+max = inf, RTZ = max.
                "(= (fp.add roundNearestTiesToEven (fp #b0 #b11111110 #b11111111111111111111111) (fp #b0 #b11111110 #b11111111111111111111111)) (_ +oo 8 24))"
                    .into(),
                "(= (fp.add roundTowardZero (fp #b0 #b11111110 #b11111111111111111111111) (fp #b0 #b11111110 #b11111111111111111111111)) (_ +oo 8 24))"
                    .into(),
            ),
            (
                vec![],
                format!("(= ((_ to_fp 8 24) roundNearestTiesToEven #x00000003) {three})"),
                format!("(= ((_ to_fp 8 24) roundNearestTiesToEven #x00000003) {two})"),
            ),
            (
                vec![],
                // to_sbv RTZ(3.5) = 3.
                "(= ((_ fp.to_sbv 8) roundTowardZero (fp #b0 #b10000000 #b11000000000000000000000)) #x03)"
                    .into(),
                "(= ((_ fp.to_sbv 8) roundTowardZero (fp #b0 #b10000000 #b11000000000000000000000)) #x04)"
                    .into(),
            ),
            (
                vec![],
                // cvc5 internal vocabulary: NAN/INF/ZERO
                // classification bits of a product.
                "(= (fp.isNaN (fp.mul roundNearestTiesToEven x y)) (= (bvor (NAN x) (bvor (NAN y) (bvor (bvand (INF x) (ZERO y)) (bvand (ZERO x) (INF y))))) #b1))"
                    .into(),
                "(= (fp.isNaN (fp.mul roundNearestTiesToEven x y)) (= (bvor (NAN x) (NAN y)) #b1))"
                    .into(),
            ),
        ];
        for (premises, valid, mutated) in &arith {
            let premise_refs: Vec<&str> = premises.iter().map(String::as_str).collect();
            assert_eq!(
                entails(FP_DECLS, &premise_refs, valid),
                Ok(true),
                "valid FP arithmetic lemma must check: {valid}"
            );
            assert_eq!(
                entails(FP_DECLS, &premise_refs, mutated),
                Ok(false),
                "mutated FP arithmetic lemma must not entail: {mutated}"
            );
        }
    }

    #[test]
    fn fp_arithmetic_matches_host_binary32() {
        // Differential: random binary32 operand patterns,
        // host f32 arithmetic (correctly rounded RNE) as
        // the oracle; the circuit must entail the exact
        // result pattern, and a flipped result bit must
        // not entail (NaN results check isNaN instead,
        // since the SMT NaN pattern is unspecified).
        fn pattern(bits: u32) -> String {
            format!(
                "(fp #b{} #b{:08b} #b{:023b})",
                bits >> 31,
                (bits >> 23) & 0xff,
                bits & 0x7f_ffff
            )
        }
        let mut state = 0x2545f4914f6cdd1du64;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 32) as u32
        };
        for trial in 0..24 {
            // Finite-ish operands: exponent in a moderate
            // range so results exercise normal/subnormal
            // rounding without every case overflowing.
            let mk = |next: &mut dyn FnMut() -> u32| -> u32 {
                let sign = (next() & 1) << 31;
                let exp = 100 + (next() % 60);
                let frac = next() & 0x7f_ffff;
                sign | (exp << 23) | frac
            };
            let a_bits = mk(&mut next);
            let b_bits = mk(&mut next);
            let a = f32::from_bits(a_bits);
            let b = f32::from_bits(b_bits);
            let (op, result) = match trial % 4 {
                0 => ("fp.add", a + b),
                1 => ("fp.mul", a * b),
                2 => ("fp.div", a / b),
                _ => ("fp.sub", a - b),
            };
            let expr = format!(
                "({op} roundNearestTiesToEven {} {})",
                pattern(a_bits),
                pattern(b_bits)
            );
            if result.is_nan() {
                assert_eq!(
                    entails(FP_DECLS, &[], &format!("(fp.isNaN {expr})")),
                    Ok(true),
                    "trial {trial}: {expr} is NaN"
                );
            } else {
                let want = pattern(result.to_bits());
                assert_eq!(
                    entails(FP_DECLS, &[], &format!("(= {expr} {want})")),
                    Ok(true),
                    "trial {trial}: {expr} = {want}"
                );
                let flipped = pattern(result.to_bits() ^ 1);
                assert_eq!(
                    entails(FP_DECLS, &[], &format!("(= {expr} {flipped})")),
                    Ok(false),
                    "trial {trial}: {expr} != {flipped}"
                );
            }
        }
        // sqrt differential on positive operands.
        for trial in 0..8 {
            let exp = 110 + (next() % 40);
            let a_bits = (exp << 23) | (next() & 0x7f_ffff);
            let result = f32::from_bits(a_bits).sqrt();
            let expr = format!("(fp.sqrt roundNearestTiesToEven {})", pattern(a_bits));
            assert_eq!(
                entails(
                    FP_DECLS,
                    &[],
                    &format!("(= {expr} {})", pattern(result.to_bits()))
                ),
                Ok(true),
                "sqrt trial {trial}: {expr}"
            );
        }
    }

    #[test]
    fn nonlinear_matches_brute_force_on_small_systems() {
        // Random quadratic constraints over a bounded box:
        // oracle verdict vs exhaustive enumeration.
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as i64
        };
        for trial in 0..60 {
            let mut premises: Vec<String> = vec![
                "(>= x (- 3))".into(),
                "(<= x 3)".into(),
                "(>= y (- 3))".into(),
                "(<= y 3)".into(),
            ];
            let mut constraints: Vec<(i64, i64, i64, i64, bool)> = Vec::new();
            for _ in 0..2 {
                let a = next() % 3 - 1;
                let b = next() % 3 - 1;
                let c = next() % 5 - 2;
                let d = next() % 13 - 6;
                let strict = next() % 2 == 0;
                // a*x*x + b*x*y + c*y <= d (or < d)
                premises.push(format!(
                    "({} (+ (* {} (* x x)) (+ (* {} (* x y)) (* {} y))) {})",
                    if strict { "<" } else { "<=" },
                    a,
                    b,
                    c,
                    d
                ));
                constraints.push((a, b, c, d, strict));
            }
            let brute_sat = (-3..=3).any(|x| {
                (-3..=3).any(|y| {
                    constraints.iter().all(|&(a, b, c, d, strict)| {
                        let lhs = a * x * x + b * x * y + c * y;
                        if strict {
                            lhs < d
                        } else {
                            lhs <= d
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
