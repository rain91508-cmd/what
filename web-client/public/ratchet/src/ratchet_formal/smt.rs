//! SMT expression AST, SMT-LIB emission, and solver discharge
//! through the WHAT host import `env.smt_eval` (vendored-seed
//! patch: single solver, z3, provided by the shell host; no
//! subprocess, no solver-binding crate, and no second-solver
//! agreement claim -- a verdict here is z3's alone).
//!
//! The expression language is the quantifier-free bitvector +
//! boolean fragment the CL transition encoding needs. Every
//! expression carries its sort; constructors check sorts eagerly
//! so an encoder bug fails in Rust, not as a solver parse error.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

/// Host solver bridge (vendored-seed patch): the WHAT shell
/// provides one synchronous host import,
/// `env.smt_eval(ptr, len, outPtr, outCap) -> len` (docs/z3.md),
/// backed by a single z3 context per guest run. The request is
/// UTF-8 SMT-LIB; the response is z3's verbatim output. A return
/// value larger in magnitude than `outCap` is the full response
/// (or, negative, host-error message) length, held by the host
/// and drained with `smt_eval(0, 0, outPtr, biggerCap)` without
/// re-evaluating. Requests/responses are capped at 1 MiB by the
/// host buffer; larger scripts are chunked here at command
/// boundaries (the context persists across calls, so chunking
/// between commands is safe) and the responses concatenated.
///
/// Isolation: the context is shared by every smt_eval user in
/// the guest, so callers here always start their script with
/// `(reset)` and replay their full declarations/assertions per
/// query (see crg::Session) -- no state leaks between a CRG
/// session, a formal discharge, and a capability probe, at the
/// cost of replaying the script per query.
#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    fn smt_eval(ptr: *const u8, len: i32, out_ptr: *mut u8, out_cap: i32) -> i32;
}

pub(crate) fn host_smt_eval(script: &str) -> Result<String, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = script;
        Err("env.smt_eval host import is only available in the \
             WHAT browser shell (wasm32, single-solver z3); this \
             native build of the vendored seed cannot discharge \
             SMT queries -- use upstream ratchet-formal natively"
            .to_string())
    }
    #[cfg(target_arch = "wasm32")]
    {
        if script.is_empty() {
            // An empty request is the host's drain call, not an
            // evaluation; never send one as a script.
            return Ok(String::new());
        }
        // Host buffer cap is 1 MiB (1_048_512 usable); stay under.
        // Chunk only at command boundaries (paren depth back to
        // zero at a newline): the host parses each call's text as
        // complete commands on the persistent context, so a
        // command split across calls is a parse error, while
        // declarations/assertions chunked between commands are
        // safe. A single command over the cap refuses by name.
        const CHUNK: usize = 1_000_000;
        let mut response = String::new();
        let mut rest = script;
        loop {
            let (chunk, tail) = if rest.len() <= CHUNK {
                (rest, "")
            } else {
                match command_boundary(rest, CHUNK) {
                    Some(cut) => rest.split_at(cut),
                    None => {
                        return Err(format!(
                            "env.smt_eval: single SMT-LIB command over \
                             the {CHUNK}-byte host request chunk cap; \
                             refused by name"
                        ));
                    }
                }
            };
            response.push_str(&host_smt_eval_once(chunk)?);
            if tail.is_empty() {
                return Ok(response);
            }
            rest = tail;
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn host_smt_eval_once(request: &str) -> Result<String, String> {
    let mut buf = vec![0u8; 64 * 1024];
    let n = unsafe {
        smt_eval(
            request.as_ptr(),
            request.len() as i32,
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    let full = n.unsigned_abs() as usize;
    if full > buf.len() {
        if full > 64 * 1024 * 1024 {
            return Err(format!(
                "env.smt_eval: host response length {full} over the \
                 64 MiB guest cap; refused by name"
            ));
        }
        buf.resize(full, 0);
        // Drain the held response; do not resend the request
        // (evaluation has side effects on the z3 context).
        let m = unsafe {
            smt_eval(core::ptr::null(), 0, buf.as_mut_ptr(), buf.len() as i32)
        };
        if m.unsigned_abs() as usize != full || (m < 0) != (n < 0) {
            return Err(format!(
                "env.smt_eval: drain returned {m}, expected {n}; \
                 host bridge protocol failure"
            ));
        }
    }
    let text = String::from_utf8_lossy(&buf[..full]).into_owned();
    if n < 0 {
        Err(format!("env.smt_eval host error: {text}"))
    } else {
        Ok(text)
    }
}

/// Last offset <= `cap` at which a complete SMT-LIB command has
/// just ended (paren depth zero at a newline), or None if the
/// first command alone exceeds `cap`. Quoted symbols |...| and
/// string literals "..." are skipped so parens inside them do
/// not count.
#[cfg(target_arch = "wasm32")]
fn command_boundary(script: &str, cap: usize) -> Option<usize> {
    let bytes = script.as_bytes();
    let mut depth: i64 = 0;
    let mut i = 0;
    let mut best = None;
    while i < bytes.len() && i <= cap {
        match bytes[i] {
            b'|' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'|' {
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'"' {
                        if bytes.get(i + 1) == Some(&b'"') {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'\n' if depth == 0 && i > 0 => best = Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    best.filter(|&cut| cut <= cap)
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Bool,
    Bv(u32),
    /// Mathematical integers (QF_LIA): count projections where
    /// bit-blasting subtraction chains explodes solver time.
    Int,
    /// Inductive datatype sort (spec datatypes), named by its
    /// SMT-LIB sort name. The definition rides on the query
    /// (`Query::define_datatype`, or a `FunDef` carrying it)
    /// and emits as `declare-datatypes`. `&'static str` keeps
    /// `Sort: Copy`; source-defined names are interned once
    /// at registry parse (bounded by the source set).
    Data(&'static str),
}

impl Sort {
    /// SMT-LIB spelling of this sort.
    pub fn smt(self) -> String {
        match self {
            Sort::Bool => "Bool".to_string(),
            Sort::Bv(w) => format!("(_ BitVec {w})"),
            Sort::Int => "Int".to_string(),
            Sort::Data(name) => smt_name(name),
        }
    }
    pub fn is_data(self) -> bool {
        matches!(self, Sort::Data(_))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Bool(bool),
    /// Bitvector literal, value modulo 2^width.
    Bv(u128, u32),
    Var(String, Sort),
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Implies(Box<Expr>, Box<Expr>),
    Eq(Box<Expr>, Box<Expr>),
    Ite(Box<Expr>, Box<Expr>, Box<Expr>),
    /// Binary BV op: add sub mul udiv urem and or xor shl lshr ashr
    BvBin(&'static str, Box<Expr>, Box<Expr>),
    /// BV comparison producing Bool: ult ule ugt uge slt sle sgt sge
    BvCmp(&'static str, Box<Expr>, Box<Expr>),
    BvNot(Box<Expr>),
    BvNeg(Box<Expr>),
    /// Zero-extend to width.
    ZExt(Box<Expr>, u32),
    /// Sign-extend to width.
    SExt(Box<Expr>, u32),
    /// Extract bits [hi:lo].
    Extract(Box<Expr>, u32, u32),
    Concat(Box<Expr>, Box<Expr>),
    /// Tier 2 named spec application: `spec__name__hash(args)`,
    /// carrying its return sort (Bool for predicate specs,
    /// BV/Int for value specs), defined by a `FunDef` carried
    /// on the query
    /// and emitted as SMT-LIB `define-fun`. The definition is
    /// closed (body free variables are exactly its parameters,
    /// plus nested spec applications); call-site leaves ride
    /// as arguments, so substitution/renaming/projection
    /// classification see them through the argument list.
    App(String, Vec<Expr>, Sort),
    /// Unbounded quantification: `(forall ((x Sort) ..) body)`.
    /// Body is Bool; bound variables shadow free variables of
    /// the same name inside the body (rename/subst/free_vars
    /// are binder-aware, subst is capture-avoiding).
    Forall(Vec<(String, Sort)>, Box<Expr>),
    /// Unbounded existential, same binder discipline.
    Exists(Vec<(String, Sort)>, Box<Expr>),
    /// Inductive-datatype application: constructor, selector,
    /// or tester head (tester spelled `(_ is Ctor)`), with
    /// its result sort. Distinct from `App` (spec definition
    /// application): the head is declared by the datatype
    /// definition on the query, never a `FunDef`.
    DataApp(String, Vec<Expr>, Sort),
}

/// One inductive datatype definition (spec datatype):
/// constructors with named selector fields, emitted as one
/// `declare-datatypes` group member. Field sorts may be
/// scalar/bool/Int or `Sort::Data` (self or a sibling in the
/// same query group: mutual datatypes). Selector names must
/// be unique across the whole query group (SMT-LIB rule);
/// source lowering mangles them `Type_Ctor_<i>`.
#[derive(Clone, Debug, PartialEq)]
pub struct DataTypeDef {
    pub name: &'static str,
    /// (constructor name, [(selector name, field sort)])
    pub ctors: Vec<(String, Vec<(String, Sort)>)>,
}

impl DataTypeDef {
    pub fn new(
        name: &'static str,
        ctors: Vec<(String, Vec<(String, Sort)>)>,
    ) -> Result<DataTypeDef, String> {
        if ctors.is_empty() {
            return Err(format!(
                "datatype `{name}` has no constructors (named refusal)"
            ));
        }
        let mut seen: Vec<&str> = Vec::new();
        for (ctor, fields) in &ctors {
            if seen.contains(&ctor.as_str()) {
                return Err(format!(
                    "datatype `{name}`: duplicate constructor `{ctor}` (named refusal)"
                ));
            }
            seen.push(ctor.as_str());
            for (sel, _) in fields {
                if seen.contains(&sel.as_str()) {
                    return Err(format!(
                        "datatype `{name}`: duplicate constructor/selector `{sel}` (named refusal)"
                    ));
                }
                seen.push(sel.as_str());
            }
        }
        Ok(DataTypeDef { name, ctors })
    }
    pub fn sort(&self) -> Sort {
        Sort::Data(self.name)
    }
    fn ctor(&self, ctor: &str) -> Result<&Vec<(String, Sort)>, String> {
        self.ctors
            .iter()
            .find(|(c, _)| c == ctor)
            .map(|(_, f)| f)
            .ok_or_else(|| {
                format!(
                    "datatype `{}` has no constructor `{ctor}` (named refusal)",
                    self.name
                )
            })
    }
    /// Constructor application, sort-checked against the
    /// declared field sorts.
    pub fn construct(&self, ctor: &str, args: Vec<Expr>) -> Result<Expr, String> {
        let fields = self.ctor(ctor)?;
        if args.len() != fields.len() {
            return Err(format!(
                "constructor `{ctor}` of datatype `{}` takes {} field(s), got {} (named refusal)",
                self.name,
                fields.len(),
                args.len()
            ));
        }
        for ((sel, sort), arg) in fields.iter().zip(args.iter()) {
            if arg.sort() != *sort {
                return Err(format!(
                    "constructor `{ctor}` field `{sel}`: argument sort {:?} != field sort {sort:?} (named refusal)",
                    arg.sort()
                ));
            }
        }
        Ok(Expr::DataApp(ctor.to_string(), args, self.sort()))
    }
    /// Constructor tester `((_ is Ctor) e)`, Bool-sorted.
    pub fn is_ctor(&self, ctor: &str, e: Expr) -> Result<Expr, String> {
        self.ctor(ctor)?;
        if e.sort() != self.sort() {
            return Err(format!(
                "tester for `{ctor}`: operand sort {:?} != datatype `{}` (named refusal)",
                e.sort(),
                self.name
            ));
        }
        Ok(Expr::DataApp(
            format!("(_ is {})", smt_name(ctor)),
            vec![e],
            Sort::Bool,
        ))
    }
    /// Selector application for field `idx` of `ctor`.
    pub fn select(&self, ctor: &str, idx: usize, e: Expr) -> Result<Expr, String> {
        let fields = self.ctor(ctor)?;
        let (sel, sort) = fields.get(idx).ok_or_else(|| {
            format!(
                "constructor `{ctor}` of datatype `{}` has no field {idx} (named refusal)",
                self.name
            )
        })?;
        if e.sort() != self.sort() {
            return Err(format!(
                "selector `{sel}`: operand sort {:?} != datatype `{}` (named refusal)",
                e.sort(),
                self.name
            ));
        }
        Ok(Expr::DataApp(sel.clone(), vec![e], *sort))
    }
}

/// One named spec definition (Tier 2 formal object): a
/// parameterized predicate/value function emitted as SMT-LIB
/// `define-fun`. `name` is the mangled definition name
/// (`spec__<source>__<body-hash>`), unique per body so two
/// same-named specs with different bodies (different
/// specializations) never collide in one query.
#[derive(Clone, Debug, PartialEq)]
pub struct FunDef {
    pub name: String,
    pub params: Vec<(String, Sort)>,
    pub body: Expr,
    /// Recursive definition: a self-recursive definition is
    /// emitted `define-fun-rec`; a mutually recursive group
    /// (a cycle of definitions, every member recursive) is
    /// emitted as one `define-funs-rec`. A cycle containing a
    /// non-recursive member refuses by name at emission.
    pub recursive: bool,
    /// Inductive datatypes this definition references
    /// (parameter/return/body sorts). Registering the
    /// definition on a query registers these too, so the
    /// datatype declaration always precedes its uses.
    pub datatypes: Vec<DataTypeDef>,
}

impl FunDef {
    /// Mangled definition name for a source spec name + body.
    pub fn mangled_name(source: &str, params: &[(String, Sort)], body: &Expr) -> String {
        // FNV-1a over the Debug form: deterministic across runs
        // and processes (unlike DefaultHasher), which verdict
        // reproducibility requires.
        let text = format!("{params:?}{body:?}");
        let mut h: u64 = 0xcbf29ce484222325;
        for b in text.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!("spec__{source}__{h:016x}")
    }

    /// Group identity hash for a mutually recursive spec
    /// group: FNV-1a over every member's (source name,
    /// params, placeholder-form body) in the given order
    /// (callers pass a canonical order). Every member's
    /// mangled name carries this hash, so the group is one
    /// identity: changing any member renames all of them.
    pub fn group_hash(members: &[(&str, &[(String, Sort)], &Expr)]) -> String {
        let mut h: u64 = 0xcbf29ce484222325;
        for (source, params, body) in members {
            let text = format!("{source}{params:?}{body:?}");
            for b in text.bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
        }
        format!("{h:016x}")
    }
}

/// Strongly connected components of the definition
/// dependency graph (edges = applications in bodies),
/// each component in definition order. Reachability-based;
/// definition counts are small.
pub fn def_sccs(defs: &[FunDef]) -> Vec<Vec<usize>> {
    let n = defs.len();
    let deps: Vec<Vec<usize>> = defs
        .iter()
        .map(|d| {
            let mut names = Vec::new();
            d.body.app_names(&mut names);
            names
                .iter()
                .filter_map(|name| defs.iter().position(|o| &o.name == name))
                .collect()
        })
        .collect();
    let mut reach = vec![vec![false; n]; n];
    for i in 0..n {
        let mut stack = vec![i];
        while let Some(u) = stack.pop() {
            if reach[i][u] {
                continue;
            }
            reach[i][u] = true;
            stack.extend(deps[u].iter().copied());
        }
    }
    let mut assigned = vec![false; n];
    let mut sccs = Vec::new();
    for i in 0..n {
        if assigned[i] {
            continue;
        }
        let comp: Vec<usize> = (0..n).filter(|&j| reach[i][j] && reach[j][i]).collect();
        for &j in &comp {
            assigned[j] = true;
        }
        sccs.push(comp);
    }
    sccs
}

/// Capture-avoiding substitution under a quantifier binder:
/// bound names are removed from the map, and a binder whose
/// name occurs free in a substituted value is alpha-renamed
/// to a fresh `name__q<N>` first.
fn subst_binder(
    binders: &[(String, Sort)],
    body: &Expr,
    map: &BTreeMap<String, Expr>,
) -> (Vec<(String, Sort)>, Expr) {
    let mut inner: BTreeMap<String, Expr> = map
        .iter()
        .filter(|(k, _)| !binders.iter().any(|(n, _)| n == *k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut value_free: BTreeMap<String, Sort> = BTreeMap::new();
    for v in inner.values() {
        v.free_vars(&mut value_free);
    }
    let mut body = body.clone();
    let mut out_binders = Vec::new();
    for (name, sort) in binders {
        if value_free.contains_key(name) {
            let mut k = 0usize;
            let fresh = loop {
                let cand = format!("{name}__q{k}");
                let mut bf = BTreeMap::new();
                body.free_vars(&mut bf);
                if !bf.contains_key(&cand)
                    && !value_free.contains_key(&cand)
                    && !binders.iter().any(|(n, _)| n == &cand)
                {
                    break cand;
                }
                k += 1;
            };
            let rename_map: BTreeMap<String, Expr> =
                [(name.clone(), Expr::var(fresh.clone(), *sort))].into();
            body = body.subst(&rename_map);
            out_binders.push((fresh, *sort));
        } else {
            out_binders.push((name.clone(), *sort));
        }
    }
    let _ = &mut inner;
    (out_binders, body.subst(&inner))
}

impl Expr {
    pub fn sort(&self) -> Sort {
        match self {
            Expr::Bool(_) => Sort::Bool,
            Expr::Bv(_, 0) => Sort::Int,
            Expr::Bv(_, w) => Sort::Bv(*w),
            Expr::Var(_, s) => *s,
            Expr::Not(_)
            | Expr::And(_)
            | Expr::Or(_)
            | Expr::Implies(..)
            | Expr::Eq(..)
            | Expr::BvCmp(..) => Sort::Bool,
            Expr::App(_, _, s) | Expr::DataApp(_, _, s) => *s,
            Expr::Forall(..) | Expr::Exists(..) => Sort::Bool,
            Expr::Ite(_, a, _) => a.sort(),
            Expr::BvBin(_, a, _) => a.sort(),
            Expr::BvNot(a) | Expr::BvNeg(a) => a.sort(),
            Expr::ZExt(_, w) | Expr::SExt(_, w) => Sort::Bv(*w),
            Expr::Extract(_, hi, lo) => Sort::Bv(hi - lo + 1),
            Expr::Concat(a, b) => match (a.sort(), b.sort()) {
                (Sort::Bv(x), Sort::Bv(y)) => Sort::Bv(x + y),
                _ => panic!("concat of non-BV"),
            },
        }
    }

    pub fn var(name: impl Into<String>, sort: Sort) -> Expr {
        Expr::Var(name.into(), sort)
    }
    pub fn bool_var(name: impl Into<String>) -> Expr {
        Expr::var(name, Sort::Bool)
    }
    pub fn bv_var(name: impl Into<String>, w: u32) -> Expr {
        Expr::var(name, Sort::Bv(w))
    }
    pub fn bv(v: u128, w: u32) -> Expr {
        Expr::Bv(v, w)
    }
    pub fn int(v: i128) -> Expr {
        Expr::Bv(v as u128, 0)
    }
    pub fn int_var(name: impl Into<String>) -> Expr {
        Expr::var(name, Sort::Int)
    }
    pub fn forall(binders: Vec<(String, Sort)>, body: Expr) -> Expr {
        assert_eq!(body.sort(), Sort::Bool, "forall body must be bool");
        assert!(!binders.is_empty(), "forall needs a binder");
        Expr::Forall(binders, Box::new(body))
    }
    pub fn exists(binders: Vec<(String, Sort)>, body: Expr) -> Expr {
        assert_eq!(body.sort(), Sort::Bool, "exists body must be bool");
        assert!(!binders.is_empty(), "exists needs a binder");
        Expr::Exists(binders, Box::new(body))
    }
    /// Does this expression contain an unbounded quantifier?
    pub fn has_quantifier(&self) -> bool {
        match self {
            Expr::Forall(..) | Expr::Exists(..) => true,
            Expr::Not(a)
            | Expr::BvNot(a)
            | Expr::BvNeg(a)
            | Expr::ZExt(a, _)
            | Expr::SExt(a, _)
            | Expr::Extract(a, ..) => a.has_quantifier(),
            Expr::And(v) | Expr::Or(v) => v.iter().any(|e| e.has_quantifier()),
            Expr::Implies(a, b)
            | Expr::Eq(a, b)
            | Expr::BvBin(_, a, b)
            | Expr::BvCmp(_, a, b)
            | Expr::Concat(a, b) => a.has_quantifier() || b.has_quantifier(),
            Expr::Ite(c, a, b) => c.has_quantifier() || a.has_quantifier() || b.has_quantifier(),
            Expr::App(_, args, _) | Expr::DataApp(_, args, _) => {
                args.iter().any(|e| e.has_quantifier())
            }
            Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => false,
        }
    }
    /// Does this expression contain a datatype application?
    pub fn has_data_app(&self) -> bool {
        match self {
            Expr::DataApp(..) => true,
            Expr::Not(a)
            | Expr::BvNot(a)
            | Expr::BvNeg(a)
            | Expr::ZExt(a, _)
            | Expr::SExt(a, _)
            | Expr::Extract(a, ..) => a.has_data_app(),
            Expr::And(v) | Expr::Or(v) => v.iter().any(|e| e.has_data_app()),
            Expr::Implies(a, b)
            | Expr::Eq(a, b)
            | Expr::BvBin(_, a, b)
            | Expr::BvCmp(_, a, b)
            | Expr::Concat(a, b) => a.has_data_app() || b.has_data_app(),
            Expr::Ite(c, a, b) => c.has_data_app() || a.has_data_app() || b.has_data_app(),
            Expr::App(_, args, _) => args.iter().any(|e| e.has_data_app()),
            Expr::Forall(_, body) | Expr::Exists(_, body) => body.has_data_app(),
            Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => false,
        }
    }
    pub fn not(self) -> Expr {
        assert_eq!(self.sort(), Sort::Bool);
        match self {
            Expr::Bool(b) => Expr::Bool(!b),
            e => Expr::Not(Box::new(e)),
        }
    }
    pub fn and(v: Vec<Expr>) -> Expr {
        let mut out = Vec::new();
        for e in v {
            assert_eq!(e.sort(), Sort::Bool);
            match e {
                Expr::Bool(true) => {}
                Expr::Bool(false) => return Expr::Bool(false),
                Expr::And(inner) => out.extend(inner),
                e => out.push(e),
            }
        }
        match out.len() {
            0 => Expr::Bool(true),
            1 => out.pop().unwrap(),
            _ => Expr::And(out),
        }
    }
    pub fn or(v: Vec<Expr>) -> Expr {
        let mut out = Vec::new();
        for e in v {
            assert_eq!(e.sort(), Sort::Bool);
            match e {
                Expr::Bool(false) => {}
                Expr::Bool(true) => return Expr::Bool(true),
                Expr::Or(inner) => out.extend(inner),
                e => out.push(e),
            }
        }
        match out.len() {
            0 => Expr::Bool(false),
            1 => out.pop().unwrap(),
            _ => Expr::Or(out),
        }
    }
    pub fn implies(a: Expr, b: Expr) -> Expr {
        Expr::or(vec![a.not(), b])
    }
    /// Width coercion for mixed-width BV pairs: literals
    /// resize to the other width; otherwise zero-extend the
    /// narrower side. (Signed widening is the encoder's job,
    /// done at cast sites; this only repairs literal widths.)
    fn coerce_pair(a: Expr, b: Expr) -> (Expr, Expr) {
        match (a.sort(), b.sort()) {
            (x, y) if x == y => (a, b),
            (Sort::Bv(w), Sort::Bv(v)) => {
                if let Expr::Bv(val, _) = a {
                    (Expr::bv(val, v), b)
                } else if let Expr::Bv(val, _) = b {
                    (a, Expr::bv(val, w))
                } else if w < v {
                    (a.zext(v), b)
                } else {
                    (a, b.zext(w))
                }
            }
            _ => (a, b),
        }
    }
    pub fn eq(a: Expr, b: Expr) -> Expr {
        let (a, b) = Self::coerce_pair(a, b);
        assert_eq!(a.sort(), b.sort(), "eq sort mismatch");
        Expr::Eq(Box::new(a), Box::new(b))
    }
    pub fn ite(c: Expr, a: Expr, b: Expr) -> Expr {
        assert_eq!(c.sort(), Sort::Bool);
        let (a, b) = Self::coerce_pair(a, b);
        assert_eq!(a.sort(), b.sort(), "ite sort mismatch");
        match c {
            Expr::Bool(true) => a,
            Expr::Bool(false) => b,
            c => Expr::Ite(Box::new(c), Box::new(a), Box::new(b)),
        }
    }
    fn bin(op: &'static str, a: Expr, b: Expr) -> Expr {
        let (a, b) = Self::coerce_pair(a, b);
        assert_eq!(a.sort(), b.sort(), "{op} sort mismatch");
        assert!(matches!(a.sort(), Sort::Bv(_) | Sort::Int));
        let op = if a.sort() == Sort::Int {
            match op {
                "bvadd" => "+",
                "bvsub" => "-",
                "bvmul" => "*",
                // SMT-LIB Int div/mod are Euclidean; Rust
                // truncation is built on top of these by
                // div_trunc/rem_trunc below, never spelled
                // directly for a Rust `/` or `%`.
                "bvudiv" | "bvsdiv" => "div",
                "bvurem" | "bvsrem" => "mod",
                other => panic!("Int op {other} not in fragment"),
            }
        } else {
            op
        };
        Expr::BvBin(op, Box::new(a), Box::new(b))
    }
    pub fn add(a: Expr, b: Expr) -> Expr {
        Self::bin("bvadd", a, b)
    }
    pub fn sub(a: Expr, b: Expr) -> Expr {
        Self::bin("bvsub", a, b)
    }
    pub fn mul(a: Expr, b: Expr) -> Expr {
        Self::bin("bvmul", a, b)
    }
    pub fn udiv(a: Expr, b: Expr) -> Expr {
        Self::bin("bvudiv", a, b)
    }
    pub fn urem(a: Expr, b: Expr) -> Expr {
        Self::bin("bvurem", a, b)
    }
    pub fn sdiv(a: Expr, b: Expr) -> Expr {
        Self::bin("bvsdiv", a, b)
    }
    pub fn srem(a: Expr, b: Expr) -> Expr {
        Self::bin("bvsrem", a, b)
    }
    /// Rust integer division (truncation toward zero) for
    /// contract/spec predicates. BV: `bvsdiv`/`bvudiv` already
    /// truncate (signed overflow INT_MIN/-1 wraps in BV; the
    /// contract layer raises a named obligation for that case
    /// instead of relying on the wrap, and likewise for a
    /// zero denominator). Int: SMT-LIB `div` is Euclidean, so
    /// truncation is encoded explicitly over absolute values:
    /// q = sign * (|a| div |b|) with Euclidean div on
    /// nonnegatives, where the two agree.
    pub fn div_trunc(a: Expr, b: Expr, signed: bool) -> Expr {
        match a.sort() {
            Sort::Int => {
                let abs = |e: &Expr| {
                    Expr::ite(
                        Expr::slt(e.clone(), Expr::int(0)),
                        Expr::sub(Expr::int(0), e.clone()),
                        e.clone(),
                    )
                };
                let q = Self::bin("bvudiv", abs(&a), abs(&b));
                let neg = Expr::or(vec![
                    Expr::and(vec![
                        Expr::slt(a.clone(), Expr::int(0)),
                        Expr::sge(b.clone(), Expr::int(0)),
                    ]),
                    Expr::and(vec![Expr::sge(a, Expr::int(0)), Expr::slt(b, Expr::int(0))]),
                ]);
                Expr::ite(neg, Expr::sub(Expr::int(0), q.clone()), q)
            }
            Sort::Bv(_) => {
                if signed {
                    Self::sdiv(a, b)
                } else {
                    Self::udiv(a, b)
                }
            }
            s => panic!("div_trunc on {s:?}"),
        }
    }
    /// Rust integer remainder (sign of the dividend):
    /// r = a - (a / b) * b with truncating division, in both
    /// sorts (BV `bvsrem`/`bvurem` already have this reading;
    /// the Int form is built from div_trunc so the Euclidean
    /// SMT `mod` never leaks into a Rust `%`).
    pub fn rem_trunc(a: Expr, b: Expr, signed: bool) -> Expr {
        match a.sort() {
            Sort::Int => {
                let q = Self::div_trunc(a.clone(), b.clone(), true);
                Expr::sub(a, Expr::mul(q, b))
            }
            Sort::Bv(_) => {
                if signed {
                    Self::srem(a, b)
                } else {
                    Self::urem(a, b)
                }
            }
            s => panic!("rem_trunc on {s:?}"),
        }
    }
    pub fn bvand(a: Expr, b: Expr) -> Expr {
        Self::bin("bvand", a, b)
    }
    pub fn bvor(a: Expr, b: Expr) -> Expr {
        Self::bin("bvor", a, b)
    }
    pub fn bvxor(a: Expr, b: Expr) -> Expr {
        Self::bin("bvxor", a, b)
    }
    pub fn shl(a: Expr, b: Expr) -> Expr {
        Self::bin("bvshl", a, b)
    }
    pub fn lshr(a: Expr, b: Expr) -> Expr {
        Self::bin("bvlshr", a, b)
    }
    pub fn ashr(a: Expr, b: Expr) -> Expr {
        Self::bin("bvashr", a, b)
    }
    fn cmp(op: &'static str, a: Expr, b: Expr) -> Expr {
        let (a, b) = Self::coerce_pair(a, b);
        assert_eq!(a.sort(), b.sort(), "{op} sort mismatch");
        let op = if a.sort() == Sort::Int {
            match op {
                "bvult" | "bvslt" => "<",
                "bvule" | "bvsle" => "<=",
                "bvugt" | "bvsgt" => ">",
                "bvuge" | "bvsge" => ">=",
                other => panic!("Int cmp {other}"),
            }
        } else {
            op
        };
        Expr::BvCmp(op, Box::new(a), Box::new(b))
    }
    pub fn ult(a: Expr, b: Expr) -> Expr {
        Self::cmp("bvult", a, b)
    }
    pub fn ule(a: Expr, b: Expr) -> Expr {
        Self::cmp("bvule", a, b)
    }
    pub fn ugt(a: Expr, b: Expr) -> Expr {
        Self::cmp("bvugt", a, b)
    }
    pub fn uge(a: Expr, b: Expr) -> Expr {
        Self::cmp("bvuge", a, b)
    }
    pub fn slt(a: Expr, b: Expr) -> Expr {
        Self::cmp("bvslt", a, b)
    }
    pub fn sle(a: Expr, b: Expr) -> Expr {
        Self::cmp("bvsle", a, b)
    }
    pub fn sgt(a: Expr, b: Expr) -> Expr {
        Self::cmp("bvsgt", a, b)
    }
    pub fn sge(a: Expr, b: Expr) -> Expr {
        Self::cmp("bvsge", a, b)
    }
    pub fn sext(self, w: u32) -> Expr {
        match self.sort() {
            Sort::Bv(x) if x == w => self,
            // Constant-fold literal extension: the signed
            // overflow lower bound is MIN sign-extended, and
            // an unfolded SExt of a literal has no SV form in
            // the refinement miter (refused by name there),
            // which silently reclassified ExecuteCL/SerDivCL
            // from solver-Unknown to miter-refused.
            Sort::Bv(x) if x < w && w <= 128 => match self {
                Expr::Bv(v, _) => {
                    let mask = if x >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << x) - 1
                    };
                    let v = v & mask;
                    let sign = x > 0 && (v >> (x - 1)) & 1 == 1;
                    let ext = if sign { v | !mask } else { v };
                    let wmask = if w >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << w) - 1
                    };
                    Expr::Bv(ext & wmask, w)
                }
                other => Expr::SExt(Box::new(other), w),
            },
            Sort::Bv(x) if x < w => Expr::SExt(Box::new(self), w),
            s => panic!("sext from {s:?} to {w}"),
        }
    }
    pub fn zext(self, w: u32) -> Expr {
        match self.sort() {
            Sort::Bv(x) if x == w => self,
            Sort::Bv(x) if x < w && w <= 128 => match self {
                Expr::Bv(v, _) => {
                    let mask = if x >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << x) - 1
                    };
                    Expr::Bv(v & mask, w)
                }
                other => Expr::ZExt(Box::new(other), w),
            },
            Sort::Bv(x) if x < w => Expr::ZExt(Box::new(self), w),
            s => panic!("zext from {s:?} to {w}"),
        }
    }
    /// Rename variables through `f` (used for cycle unrolling).
    pub fn rename(&self, f: &dyn Fn(&str) -> String) -> Expr {
        self.rename_bound(f, &[])
    }
    fn rename_bound(&self, f: &dyn Fn(&str) -> String, bound: &[String]) -> Expr {
        match self {
            Expr::Var(n, s) => {
                if bound.iter().any(|b| b == n) {
                    self.clone()
                } else {
                    Expr::Var(f(n), *s)
                }
            }
            Expr::Bool(_) | Expr::Bv(..) => self.clone(),
            Expr::Not(a) => Expr::Not(Box::new(a.rename_bound(f, bound))),
            Expr::And(v) => Expr::And(v.iter().map(|e| e.rename_bound(f, bound)).collect()),
            Expr::Or(v) => Expr::Or(v.iter().map(|e| e.rename_bound(f, bound)).collect()),
            Expr::Implies(a, b) => Expr::Implies(
                Box::new(a.rename_bound(f, bound)),
                Box::new(b.rename_bound(f, bound)),
            ),
            Expr::Eq(a, b) => Expr::Eq(
                Box::new(a.rename_bound(f, bound)),
                Box::new(b.rename_bound(f, bound)),
            ),
            Expr::Ite(c, a, b) => Expr::Ite(
                Box::new(c.rename_bound(f, bound)),
                Box::new(a.rename_bound(f, bound)),
                Box::new(b.rename_bound(f, bound)),
            ),
            Expr::BvBin(op, a, b) => Expr::BvBin(
                op,
                Box::new(a.rename_bound(f, bound)),
                Box::new(b.rename_bound(f, bound)),
            ),
            Expr::BvCmp(op, a, b) => Expr::BvCmp(
                op,
                Box::new(a.rename_bound(f, bound)),
                Box::new(b.rename_bound(f, bound)),
            ),
            Expr::BvNot(a) => Expr::BvNot(Box::new(a.rename_bound(f, bound))),
            Expr::BvNeg(a) => Expr::BvNeg(Box::new(a.rename_bound(f, bound))),
            Expr::ZExt(a, w) => Expr::ZExt(Box::new(a.rename_bound(f, bound)), *w),
            Expr::SExt(a, w) => Expr::SExt(Box::new(a.rename_bound(f, bound)), *w),
            Expr::Extract(a, hi, lo) => Expr::Extract(Box::new(a.rename_bound(f, bound)), *hi, *lo),
            Expr::Concat(a, b) => Expr::Concat(
                Box::new(a.rename_bound(f, bound)),
                Box::new(b.rename_bound(f, bound)),
            ),
            Expr::App(name, args, s) => Expr::App(
                name.clone(),
                args.iter().map(|a| a.rename_bound(f, bound)).collect(),
                *s,
            ),
            Expr::DataApp(name, args, s) => Expr::DataApp(
                name.clone(),
                args.iter().map(|a| a.rename_bound(f, bound)).collect(),
                *s,
            ),
            Expr::Forall(binders, body) => {
                let mut inner: Vec<String> = bound.to_vec();
                inner.extend(binders.iter().map(|(n, _)| n.clone()));
                Expr::Forall(binders.clone(), Box::new(body.rename_bound(f, &inner)))
            }
            Expr::Exists(binders, body) => {
                let mut inner: Vec<String> = bound.to_vec();
                inner.extend(binders.iter().map(|(n, _)| n.clone()));
                Expr::Exists(binders.clone(), Box::new(body.rename_bound(f, &inner)))
            }
        }
    }
    /// Substitute variables by expressions (SSA inlining).
    pub fn subst(&self, map: &BTreeMap<String, Expr>) -> Expr {
        match self {
            Expr::Var(n, _) => map.get(n).cloned().unwrap_or_else(|| self.clone()),
            Expr::Bool(_) | Expr::Bv(..) => self.clone(),
            Expr::Not(a) => a.subst(map).not(),
            Expr::And(v) => Expr::and(v.iter().map(|e| e.subst(map)).collect()),
            Expr::Or(v) => Expr::or(v.iter().map(|e| e.subst(map)).collect()),
            Expr::Implies(a, b) => Expr::implies(a.subst(map), b.subst(map)),
            Expr::Eq(a, b) => Expr::eq(a.subst(map), b.subst(map)),
            Expr::Ite(c, a, b) => Expr::ite(c.subst(map), a.subst(map), b.subst(map)),
            Expr::BvBin(op, a, b) => {
                Expr::BvBin(op, Box::new(a.subst(map)), Box::new(b.subst(map)))
            }
            Expr::BvCmp(op, a, b) => {
                Expr::BvCmp(op, Box::new(a.subst(map)), Box::new(b.subst(map)))
            }
            Expr::BvNot(a) => Expr::BvNot(Box::new(a.subst(map))),
            Expr::BvNeg(a) => Expr::BvNeg(Box::new(a.subst(map))),
            Expr::ZExt(a, w) => a.subst(map).zext(*w),
            Expr::SExt(a, w) => a.subst(map).sext(*w),
            Expr::Extract(a, hi, lo) => Expr::Extract(Box::new(a.subst(map)), *hi, *lo),
            Expr::Concat(a, b) => Expr::Concat(Box::new(a.subst(map)), Box::new(b.subst(map))),
            Expr::App(name, args, s) => Expr::App(
                name.clone(),
                args.iter().map(|a| a.subst(map)).collect(),
                *s,
            ),
            Expr::DataApp(name, args, s) => Expr::DataApp(
                name.clone(),
                args.iter().map(|a| a.subst(map)).collect(),
                *s,
            ),
            Expr::Forall(binders, body) => {
                let (binders, body) = subst_binder(binders, body, map);
                Expr::Forall(binders, Box::new(body))
            }
            Expr::Exists(binders, body) => {
                let (binders, body) = subst_binder(binders, body, map);
                Expr::Exists(binders, Box::new(body))
            }
        }
    }
    /// Substitute variables from `map` and constant-fold:
    /// boolean/BV/Int literals propagate through operators,
    /// `ite` with a constant condition or equal branches
    /// collapses, equality/comparison of equal or constant
    /// sides folds, and add/sub-by-zero identities apply.
    /// Semantics-preserving by construction (every fold is a
    /// literal evaluation or a syntactic identity); the
    /// differential gate is `sliced_step_proof_differential`.
    /// This is the constant-propagation half of sliced step
    /// proofs: case constants (e.g. pending-batch occupancies)
    /// substituted into a cone-of-influence slice collapse
    /// loop unrolls and mux trees that otherwise dominate
    /// solver cost on large encodings.
    pub fn simplify(&self, map: &BTreeMap<String, Expr>) -> Expr {
        fn const_val(e: &Expr) -> Option<u128> {
            match e {
                Expr::Bool(b) => Some(*b as u128),
                Expr::Bv(v, _) => Some(*v),
                _ => None,
            }
        }
        fn literal_like(e: &Expr, v: u128) -> Expr {
            match e.sort() {
                Sort::Bool => Expr::Bool(v != 0),
                Sort::Int => Expr::int(v as i128),
                Sort::Bv(w) => Expr::bv(v, w),
                Sort::Data(name) => {
                    panic!("simplify: literal of datatype sort `{name}` (encoder bug)")
                }
            }
        }
        match self {
            Expr::Var(n, _) => map.get(n).cloned().unwrap_or_else(|| self.clone()),
            Expr::Bool(_) | Expr::Bv(..) => self.clone(),
            Expr::Not(a) => a.simplify(map).not(),
            Expr::And(v) => Expr::and(v.iter().map(|e| e.simplify(map)).collect()),
            Expr::Or(v) => Expr::or(v.iter().map(|e| e.simplify(map)).collect()),
            Expr::Implies(a, b) => Expr::implies(a.simplify(map), b.simplify(map)),
            Expr::Eq(a, b) => {
                let (a, b) = (a.simplify(map), b.simplify(map));
                if a == b {
                    return Expr::Bool(true);
                }
                match (const_val(&a), const_val(&b)) {
                    (Some(x), Some(y)) => Expr::Bool(x == y),
                    _ => Expr::eq(a, b),
                }
            }
            Expr::Ite(c, a, b) => {
                let c = c.simplify(map);
                match c {
                    Expr::Bool(true) => a.simplify(map),
                    Expr::Bool(false) => b.simplify(map),
                    c => {
                        let (a, b) = (a.simplify(map), b.simplify(map));
                        if a == b {
                            a
                        } else {
                            Expr::ite(c, a, b)
                        }
                    }
                }
            }
            Expr::BvBin(op, a, b) => {
                let (a, b) = (a.simplify(map), b.simplify(map));
                if const_val(&a).is_some() && const_val(&b).is_some() {
                    let e = Expr::BvBin(op, Box::new(a), Box::new(b));
                    let v = e.eval(&BTreeMap::new());
                    return literal_like(&e, v);
                }
                match (*op, const_val(&a), const_val(&b)) {
                    ("bvadd" | "+", Some(0), _) => return b,
                    ("bvadd" | "+", _, Some(0)) => return a,
                    ("bvsub" | "-", _, Some(0)) => return a,
                    _ => {}
                }
                Expr::BvBin(op, Box::new(a), Box::new(b))
            }
            Expr::BvCmp(op, a, b) => {
                let (a, b) = (a.simplify(map), b.simplify(map));
                if a == b {
                    return Expr::Bool(matches!(
                        *op,
                        "bvule" | "bvuge" | "bvsle" | "bvsge" | "<=" | ">="
                    ));
                }
                if const_val(&a).is_some() && const_val(&b).is_some() {
                    let e = Expr::BvCmp(op, Box::new(a), Box::new(b));
                    return Expr::Bool(e.eval(&BTreeMap::new()) != 0);
                }
                Expr::BvCmp(op, Box::new(a), Box::new(b))
            }
            Expr::BvNot(a) => {
                let a = a.simplify(map);
                if const_val(&a).is_some() {
                    let e = Expr::BvNot(Box::new(a));
                    let v = e.eval(&BTreeMap::new());
                    return literal_like(&e, v);
                }
                Expr::BvNot(Box::new(a))
            }
            Expr::BvNeg(a) => {
                let a = a.simplify(map);
                if const_val(&a).is_some() {
                    let e = Expr::BvNeg(Box::new(a));
                    let v = e.eval(&BTreeMap::new());
                    return literal_like(&e, v);
                }
                Expr::BvNeg(Box::new(a))
            }
            Expr::ZExt(a, w) => {
                let a = a.simplify(map);
                match const_val(&a) {
                    Some(v) => Expr::bv(v, *w),
                    None => a.zext(*w),
                }
            }
            Expr::SExt(a, w) => {
                let a = a.simplify(map);
                if const_val(&a).is_some() {
                    let e = a.sext(*w);
                    return Expr::bv(e.eval(&BTreeMap::new()), *w);
                }
                a.sext(*w)
            }
            Expr::Extract(a, hi, lo) => {
                let a = a.simplify(map);
                match const_val(&a) {
                    Some(v) => Expr::bv((v >> lo) & ((1u128 << (hi - lo + 1)) - 1), hi - lo + 1),
                    None => Expr::Extract(Box::new(a), *hi, *lo),
                }
            }
            Expr::Concat(a, b) => {
                Expr::Concat(Box::new(a.simplify(map)), Box::new(b.simplify(map)))
            }
            Expr::App(name, args, s) => Expr::App(
                name.clone(),
                args.iter().map(|e| e.simplify(map)).collect(),
                *s,
            ),
            Expr::DataApp(name, args, s) => Expr::DataApp(
                name.clone(),
                args.iter().map(|e| e.simplify(map)).collect(),
                *s,
            ),
            Expr::Forall(binders, body) => {
                let inner: BTreeMap<String, Expr> = map
                    .iter()
                    .filter(|(k, _)| !binders.iter().any(|(n, _)| n == *k))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                Expr::Forall(binders.clone(), Box::new(body.simplify(&inner)))
            }
            Expr::Exists(binders, body) => {
                let inner: BTreeMap<String, Expr> = map
                    .iter()
                    .filter(|(k, _)| !binders.iter().any(|(n, _)| n == *k))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                Expr::Exists(binders.clone(), Box::new(body.simplify(&inner)))
            }
        }
    }
    /// Spec application names referenced by this expression.
    pub fn app_names(&self, out: &mut Vec<String>) {
        match self {
            Expr::App(name, args, _) => {
                if !out.contains(name) {
                    out.push(name.clone());
                }
                for a in args {
                    a.app_names(out);
                }
            }
            Expr::Not(a)
            | Expr::BvNot(a)
            | Expr::BvNeg(a)
            | Expr::ZExt(a, _)
            | Expr::SExt(a, _)
            | Expr::Extract(a, ..) => a.app_names(out),
            Expr::And(v) | Expr::Or(v) => v.iter().for_each(|e| e.app_names(out)),
            Expr::Implies(a, b)
            | Expr::Eq(a, b)
            | Expr::BvBin(_, a, b)
            | Expr::BvCmp(_, a, b)
            | Expr::Concat(a, b) => {
                a.app_names(out);
                b.app_names(out);
            }
            Expr::Ite(c, a, b) => {
                c.app_names(out);
                a.app_names(out);
                b.app_names(out);
            }
            Expr::Forall(_, body) | Expr::Exists(_, body) => body.app_names(out),
            Expr::DataApp(_, args, _) => args.iter().for_each(|e| e.app_names(out)),
            Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => {}
        }
    }
    /// Expand spec applications by substitution of their
    /// definitions (the Tier 1 form). Differential gate
    /// against the define-fun form; also the concrete-eval
    /// path. Definitions must be acyclic (validated at
    /// lowering); a missing definition is an encoder bug.
    pub fn expand_apps(&self, defs: &BTreeMap<String, FunDef>) -> Expr {
        match self {
            Expr::App(name, args, _) => {
                let def = defs
                    .get(name)
                    .unwrap_or_else(|| panic!("expand_apps: no definition for `{name}`"));
                assert!(
                    !def.recursive,
                    "expand_apps: recursive spec `{name}` has no finite expansion (named refusal; discharge via define-fun-rec/define-funs-rec)"
                );
                assert_eq!(
                    def.params.len(),
                    args.len(),
                    "expand_apps: arity mismatch for `{name}`"
                );
                let subst: BTreeMap<String, Expr> = def
                    .params
                    .iter()
                    .map(|(p, _)| p.clone())
                    .zip(args.iter().map(|a| a.expand_apps(defs)))
                    .collect();
                def.body.expand_apps(defs).subst(&subst)
            }
            Expr::Not(a) => a.expand_apps(defs).not(),
            Expr::And(v) => Expr::and(v.iter().map(|e| e.expand_apps(defs)).collect()),
            Expr::Or(v) => Expr::or(v.iter().map(|e| e.expand_apps(defs)).collect()),
            Expr::Implies(a, b) => Expr::implies(a.expand_apps(defs), b.expand_apps(defs)),
            Expr::Eq(a, b) => Expr::eq(a.expand_apps(defs), b.expand_apps(defs)),
            Expr::Ite(c, a, b) => Expr::ite(
                c.expand_apps(defs),
                a.expand_apps(defs),
                b.expand_apps(defs),
            ),
            Expr::BvBin(op, a, b) => Expr::BvBin(
                op,
                Box::new(a.expand_apps(defs)),
                Box::new(b.expand_apps(defs)),
            ),
            Expr::BvCmp(op, a, b) => Expr::BvCmp(
                op,
                Box::new(a.expand_apps(defs)),
                Box::new(b.expand_apps(defs)),
            ),
            Expr::BvNot(a) => Expr::BvNot(Box::new(a.expand_apps(defs))),
            Expr::BvNeg(a) => Expr::BvNeg(Box::new(a.expand_apps(defs))),
            Expr::ZExt(a, w) => a.expand_apps(defs).zext(*w),
            Expr::SExt(a, w) => a.expand_apps(defs).sext(*w),
            Expr::Extract(a, hi, lo) => Expr::Extract(Box::new(a.expand_apps(defs)), *hi, *lo),
            Expr::Concat(a, b) => {
                Expr::Concat(Box::new(a.expand_apps(defs)), Box::new(b.expand_apps(defs)))
            }
            Expr::DataApp(name, args, s) => Expr::DataApp(
                name.clone(),
                args.iter().map(|a| a.expand_apps(defs)).collect(),
                *s,
            ),
            Expr::Forall(binders, body) => {
                Expr::Forall(binders.clone(), Box::new(body.expand_apps(defs)))
            }
            Expr::Exists(binders, body) => {
                Expr::Exists(binders.clone(), Box::new(body.expand_apps(defs)))
            }
            Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => self.clone(),
        }
    }
    pub fn free_vars(&self, out: &mut BTreeMap<String, Sort>) {
        match self {
            Expr::Var(n, s) => {
                out.insert(n.clone(), *s);
            }
            Expr::Bool(_) | Expr::Bv(..) => {}
            Expr::Not(a)
            | Expr::BvNot(a)
            | Expr::BvNeg(a)
            | Expr::ZExt(a, _)
            | Expr::SExt(a, _) => a.free_vars(out),
            Expr::Extract(a, ..) => a.free_vars(out),
            Expr::And(v) | Expr::Or(v) => v.iter().for_each(|e| e.free_vars(out)),
            Expr::Implies(a, b)
            | Expr::Eq(a, b)
            | Expr::BvBin(_, a, b)
            | Expr::BvCmp(_, a, b)
            | Expr::Concat(a, b) => {
                a.free_vars(out);
                b.free_vars(out);
            }
            Expr::Ite(c, a, b) => {
                c.free_vars(out);
                a.free_vars(out);
                b.free_vars(out);
            }
            Expr::App(_, args, _) | Expr::DataApp(_, args, _) => {
                for a in args {
                    a.free_vars(out);
                }
            }
            Expr::Forall(binders, body) | Expr::Exists(binders, body) => {
                let mut inner = BTreeMap::new();
                body.free_vars(&mut inner);
                for (n, _) in binders {
                    inner.remove(n);
                }
                out.extend(inner);
            }
        }
    }
    /// Concrete evaluation. `env` maps variable names to values
    /// (booleans as 0/1). Returns the value modulo the sort width.
    pub fn eval(&self, env: &BTreeMap<String, u128>) -> u128 {
        let mask = |w: u32| -> u128 {
            if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            }
        };
        match self {
            Expr::Bool(b) => *b as u128,
            Expr::Bv(v, 0) => *v,
            Expr::Bv(v, w) => v & mask(*w),
            Expr::Var(n, _) => *env
                .get(n)
                .unwrap_or_else(|| panic!("eval: unbound variable {n}")),
            Expr::Not(a) => (a.eval(env) == 0) as u128,
            Expr::And(v) => v.iter().all(|e| e.eval(env) != 0) as u128,
            Expr::Or(v) => v.iter().any(|e| e.eval(env) != 0) as u128,
            Expr::Implies(a, b) => (a.eval(env) == 0 || b.eval(env) != 0) as u128,
            Expr::Eq(a, b) => (a.eval(env) == b.eval(env)) as u128,
            Expr::Ite(c, a, b) => {
                if c.eval(env) != 0 {
                    a.eval(env)
                } else {
                    b.eval(env)
                }
            }
            Expr::BvBin(op, a, b) => {
                if a.sort() == Sort::Int {
                    let (x, y) = (a.eval(env) as i128, b.eval(env) as i128);
                    return (match *op {
                        "+" => x + y,
                        "-" => x - y,
                        "*" => x * y,
                        // Euclidean, matching SMT-LIB div/mod.
                        // Division by zero is totalized by the
                        // solvers; the guard obligation (see
                        // contract lowering) excludes it, and
                        // concrete eval mirrors the common
                        // totalization (div x 0 = 0, mod x 0 = x
                        // for the Euclidean reading used here).
                        "div" => {
                            if y == 0 {
                                0
                            } else {
                                x.div_euclid(y)
                            }
                        }
                        "mod" => {
                            if y == 0 {
                                x
                            } else {
                                x.rem_euclid(y)
                            }
                        }
                        other => panic!("eval Int op {other}"),
                    }) as u128;
                }
                let w = match a.sort() {
                    Sort::Bv(w) => w,
                    _ => unreachable!(),
                };
                let (x, y) = (a.eval(env), b.eval(env));
                let m = mask(w);
                let signed = |v: u128| -> i128 {
                    if w < 128 && (v >> (w - 1)) & 1 == 1 {
                        (v as i128) - (1i128 << w)
                    } else {
                        v as i128
                    }
                };
                let r = match *op {
                    "bvadd" => x.wrapping_add(y),
                    "bvsub" => x.wrapping_sub(y),
                    "bvmul" => x.wrapping_mul(y),
                    "bvudiv" => {
                        if y == 0 {
                            m
                        } else {
                            x / y
                        }
                    }
                    "bvurem" => {
                        if y == 0 {
                            x
                        } else {
                            x % y
                        }
                    }
                    "bvsdiv" => {
                        let (sx, sy) = (signed(x), signed(y));
                        if sy == 0 {
                            if sx < 0 {
                                1
                            } else {
                                m
                            }
                        } else {
                            (sx / sy) as u128
                        }
                    }
                    "bvsrem" => {
                        let (sx, sy) = (signed(x), signed(y));
                        if sy == 0 {
                            x
                        } else {
                            (sx % sy) as u128
                        }
                    }
                    "bvand" => x & y,
                    "bvor" => x | y,
                    "bvxor" => x ^ y,
                    "bvshl" => {
                        if y >= w as u128 {
                            0
                        } else {
                            x << y
                        }
                    }
                    "bvlshr" => {
                        if y >= w as u128 {
                            0
                        } else {
                            x >> y
                        }
                    }
                    "bvashr" => {
                        if y >= w as u128 {
                            if signed(x) < 0 {
                                m
                            } else {
                                0
                            }
                        } else {
                            (signed(x) >> y) as u128
                        }
                    }
                    other => panic!("eval: unknown op {other}"),
                };
                r & m
            }
            Expr::BvCmp(op, a, b) => {
                if a.sort() == Sort::Int {
                    let (x, y) = (a.eval(env) as i128, b.eval(env) as i128);
                    return (match *op {
                        "<" => x < y,
                        "<=" => x <= y,
                        ">" => x > y,
                        ">=" => x >= y,
                        other => panic!("eval Int cmp {other}"),
                    }) as u128;
                }
                let w = match a.sort() {
                    Sort::Bv(w) => w,
                    _ => unreachable!(),
                };
                let (x, y) = (a.eval(env), b.eval(env));
                let signed = |v: u128| -> i128 {
                    if w < 128 && (v >> (w - 1)) & 1 == 1 {
                        (v as i128) - (1i128 << w)
                    } else {
                        v as i128
                    }
                };
                let r = match *op {
                    "bvult" => x < y,
                    "bvule" => x <= y,
                    "bvugt" => x > y,
                    "bvuge" => x >= y,
                    "bvslt" => signed(x) < signed(y),
                    "bvsle" => signed(x) <= signed(y),
                    "bvsgt" => signed(x) > signed(y),
                    "bvsge" => signed(x) >= signed(y),
                    other => panic!("eval: unknown cmp {other}"),
                };
                r as u128
            }
            Expr::BvNot(a) => {
                let w = match a.sort() {
                    Sort::Bv(w) => w,
                    _ => unreachable!(),
                };
                !a.eval(env) & mask(w)
            }
            Expr::BvNeg(a) => {
                let w = match a.sort() {
                    Sort::Bv(w) => w,
                    _ => unreachable!(),
                };
                (0u128.wrapping_sub(a.eval(env))) & mask(w)
            }
            Expr::ZExt(a, _) => a.eval(env),
            Expr::SExt(a, w) => {
                let from = match a.sort() {
                    Sort::Bv(x) => x,
                    _ => unreachable!(),
                };
                let v = a.eval(env);
                if from > 0 && (v >> (from - 1)) & 1 == 1 {
                    v | (mask(*w) ^ mask(from))
                } else {
                    v
                }
            }
            Expr::Extract(a, hi, lo) => (a.eval(env) >> lo) & mask(hi - lo + 1),
            Expr::App(name, _, _) => {
                panic!("eval: spec application `{name}` has no definition in concrete evaluation (expand_apps first)")
            }
            Expr::DataApp(name, _, _) => {
                panic!("eval: datatype application `{name}` is not concretely evaluable as a scalar (named refusal; SMT/Lean discharge only)")
            }
            Expr::Forall(..) | Expr::Exists(..) => {
                panic!("eval: unbounded quantifier is not concretely evaluable (named refusal; SMT/Lean discharge only)")
            }
            Expr::Concat(a, b) => {
                let bw = match b.sort() {
                    Sort::Bv(w) => w,
                    _ => unreachable!(),
                };
                (a.eval(env) << bw) | b.eval(env)
            }
        }
    }
    fn write_smt(&self, out: &mut String) {
        match self {
            Expr::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Expr::Bv(v, 0) => {
                // Negative Int literals are not SMT-LIB
                // numerals (cvc5 rejects `-7`); spell `(- 7)`.
                let v = *v as i128;
                if v < 0 {
                    out.push_str(&format!("(- {})", -v));
                } else {
                    out.push_str(&format!("{v}"));
                }
            }
            Expr::Bv(v, w) => {
                let masked = if *w >= 128 {
                    *v
                } else {
                    v & ((1u128 << w) - 1)
                };
                out.push_str(&format!("(_ bv{masked} {w})"));
            }
            Expr::Var(n, _) => out.push_str(&smt_name(n)),
            Expr::Not(a) => {
                out.push_str("(not ");
                a.write_smt(out);
                out.push(')');
            }
            Expr::And(v) => {
                out.push_str("(and");
                for e in v {
                    out.push(' ');
                    e.write_smt(out);
                }
                out.push(')');
            }
            Expr::Or(v) => {
                out.push_str("(or");
                for e in v {
                    out.push(' ');
                    e.write_smt(out);
                }
                out.push(')');
            }
            Expr::Implies(a, b) => {
                out.push_str("(=> ");
                a.write_smt(out);
                out.push(' ');
                b.write_smt(out);
                out.push(')');
            }
            Expr::Eq(a, b) => {
                out.push_str("(= ");
                a.write_smt(out);
                out.push(' ');
                b.write_smt(out);
                out.push(')');
            }
            Expr::Ite(c, a, b) => {
                out.push_str("(ite ");
                c.write_smt(out);
                out.push(' ');
                a.write_smt(out);
                out.push(' ');
                b.write_smt(out);
                out.push(')');
            }
            Expr::BvBin(op, a, b) | Expr::BvCmp(op, a, b) => {
                out.push('(');
                out.push_str(op);
                out.push(' ');
                a.write_smt(out);
                out.push(' ');
                b.write_smt(out);
                out.push(')');
            }
            Expr::BvNot(a) => {
                out.push_str("(bvnot ");
                a.write_smt(out);
                out.push(')');
            }
            Expr::BvNeg(a) => {
                out.push_str("(bvneg ");
                a.write_smt(out);
                out.push(')');
            }
            Expr::ZExt(a, w) => {
                let from = match a.sort() {
                    Sort::Bv(x) => x,
                    _ => unreachable!(),
                };
                out.push_str(&format!("((_ zero_extend {}) ", w - from));
                a.write_smt(out);
                out.push(')');
            }
            Expr::SExt(a, w) => {
                let from = match a.sort() {
                    Sort::Bv(x) => x,
                    _ => unreachable!(),
                };
                out.push_str(&format!("((_ sign_extend {}) ", w - from));
                a.write_smt(out);
                out.push(')');
            }
            Expr::Extract(a, hi, lo) => {
                out.push_str(&format!("((_ extract {hi} {lo}) "));
                a.write_smt(out);
                out.push(')');
            }
            Expr::App(name, args, _) => {
                if args.is_empty() {
                    out.push_str(&smt_name(name));
                } else {
                    out.push('(');
                    out.push_str(&smt_name(name));
                    for a in args {
                        out.push(' ');
                        a.write_smt(out);
                    }
                    out.push(')');
                }
            }
            Expr::DataApp(name, args, _) => {
                // Head is already SMT-spelled (constructor /
                // selector symbol, or `(_ is Ctor)` tester).
                if args.is_empty() {
                    out.push_str(name);
                } else {
                    out.push('(');
                    out.push_str(name);
                    for a in args {
                        out.push(' ');
                        a.write_smt(out);
                    }
                    out.push(')');
                }
            }
            Expr::Forall(binders, body) | Expr::Exists(binders, body) => {
                out.push_str(if matches!(self, Expr::Forall(..)) {
                    "(forall ("
                } else {
                    "(exists ("
                });
                for (i, (name, sort)) in binders.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    let sort_s = sort.smt();
                    out.push_str(&format!("({} {sort_s})", smt_name(name)));
                }
                out.push_str(") ");
                body.write_smt(out);
                out.push(')');
            }
            Expr::Concat(a, b) => {
                out.push_str("(concat ");
                a.write_smt(out);
                out.push(' ');
                b.write_smt(out);
                out.push(')');
            }
        }
    }
    pub fn to_smt(&self) -> String {
        let mut s = String::new();
        self.write_smt(&mut s);
        s
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_smt())
    }
}

/// SMT-LIB symbol encoding: internal names carry `@` (cycle),
/// `#` (SSA version), `.` and `[]` (field paths), none of which
/// are plain SMT-LIB symbols. Quote with `|...|`.
pub fn smt_name(n: &str) -> String {
    if n.chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
        && !n
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
    {
        n.to_string()
    } else {
        format!("|{n}|")
    }
}

/// One solver query: declarations are derived from the free
/// variables of the assertions. Tier 2 spec definitions ride
/// on the query and emit as `define-fun` before the asserts.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub asserts: Vec<Expr>,
    pub defs: Vec<FunDef>,
    /// Inductive datatype definitions, emitted as one
    /// `declare-datatypes` group (mutual datatypes in one
    /// group) before variables and definitions.
    pub datatypes: Vec<DataTypeDef>,
}

impl Query {
    pub fn new() -> Query {
        Query::default()
    }
    pub fn assert(&mut self, e: Expr) {
        assert_eq!(e.sort(), Sort::Bool);
        self.asserts.push(e);
    }
    /// Register a spec definition. Re-registering the identical
    /// definition is a no-op; the same mangled name with a
    /// different body is an encoder bug (the name carries a
    /// body hash, so this cannot arise from lowering).
    /// Register an inductive datatype definition.
    /// Re-registering the identical definition is a no-op;
    /// the same sort name with a different definition is a
    /// named assertion (source lowering hashes the
    /// definition into the sort name, so this is an encoder
    /// bug or a hand-built clash).
    pub fn define_datatype(&mut self, dt: DataTypeDef) {
        if let Some(existing) = self.datatypes.iter().find(|d| d.name == dt.name) {
            assert_eq!(
                existing, &dt,
                "define_datatype: conflicting definitions for datatype `{}` (named refusal)",
                dt.name
            );
            return;
        }
        self.datatypes.push(dt);
    }
    pub fn define_datatypes(&mut self, dts: &[DataTypeDef]) {
        for dt in dts {
            self.define_datatype(dt.clone());
        }
    }
    pub fn define(&mut self, def: FunDef) {
        self.define_datatypes(&def.datatypes.clone());
        if let Some(existing) = self.defs.iter().find(|d| d.name == def.name) {
            assert_eq!(
                existing, &def,
                "define: conflicting definitions for `{}`",
                def.name
            );
            return;
        }
        self.defs.push(def);
    }
    /// True when the definitions contain a mutually
    /// recursive group (an SCC of size > 1), emitted as
    /// `define-funs-rec`; capability-probed per engine
    /// (some engines accept define-fun-rec but not the
    /// mutual form).
    pub fn has_mutual_recursion(&self) -> bool {
        def_sccs(&self.defs).iter().any(|c| c.len() > 1)
    }
    pub fn define_all(&mut self, defs: &[FunDef]) {
        for d in defs {
            self.define(d.clone());
        }
    }
    pub fn to_smtlib(&self) -> String {
        // Every spec application must have its definition on
        // the query; a missing one is an encoder bug, named.
        let mut used = Vec::new();
        for a in &self.asserts {
            a.app_names(&mut used);
        }
        for d in &self.defs {
            d.body.app_names(&mut used);
        }
        for name in &used {
            assert!(
                self.defs.iter().any(|d| &d.name == name),
                "query: spec application `{name}` has no definition on the query (encoder bug)"
            );
        }
        let mut vars = BTreeMap::new();
        for a in &self.asserts {
            a.free_vars(&mut vars);
        }
        for d in &self.defs {
            let mut body_vars = BTreeMap::new();
            d.body.free_vars(&mut body_vars);
            for (pname, _) in &d.params {
                body_vars.remove(pname);
            }
            vars.extend(body_vars);
        }
        // Logic from every subterm sort, not only free
        // variables: a sliced query can carry BV literals
        // (e.g. (= (_ bv0 64) (_ bv0 64))) with no BV free
        // variable, and QF_LIA then rejects the query.
        fn scan(e: &Expr, has_int: &mut bool, has_bv: &mut bool, nonlin: &mut bool) {
            match e.sort() {
                Sort::Int => *has_int = true,
                Sort::Bv(_) => *has_bv = true,
                Sort::Bool | Sort::Data(_) => {}
            }
            // Int division/remainder (the Euclidean substrate
            // of div_trunc/rem_trunc) and variable-variable
            // multiplication are nonlinear: QF_LIA rejects
            // them outright, so the logic must upgrade.
            if let Expr::BvBin(op, x, y) = e {
                if e.sort() == Sort::Int {
                    let is_const = |e: &Expr| matches!(e, Expr::Bv(..));
                    match *op {
                        "div" | "mod" if !is_const(y) => *nonlin = true,
                        "*" if !is_const(x) && !is_const(y) => *nonlin = true,
                        _ => {}
                    }
                }
            }
            match e {
                Expr::Not(x)
                | Expr::BvNot(x)
                | Expr::BvNeg(x)
                | Expr::ZExt(x, _)
                | Expr::SExt(x, _)
                | Expr::Extract(x, _, _) => scan(x, has_int, has_bv, nonlin),
                Expr::And(xs) | Expr::Or(xs) => {
                    for x in xs {
                        scan(x, has_int, has_bv, nonlin);
                    }
                }
                Expr::Implies(x, y)
                | Expr::Eq(x, y)
                | Expr::BvBin(_, x, y)
                | Expr::BvCmp(_, x, y)
                | Expr::Concat(x, y) => {
                    scan(x, has_int, has_bv, nonlin);
                    scan(y, has_int, has_bv, nonlin);
                }
                Expr::Ite(c, x, y) => {
                    scan(c, has_int, has_bv, nonlin);
                    scan(x, has_int, has_bv, nonlin);
                    scan(y, has_int, has_bv, nonlin);
                }
                Expr::App(_, args, _) | Expr::DataApp(_, args, _) => {
                    for a in args {
                        scan(a, has_int, has_bv, nonlin);
                    }
                }
                Expr::Forall(binders, body) | Expr::Exists(binders, body) => {
                    for (_, sort) in binders {
                        match sort {
                            Sort::Int => *has_int = true,
                            Sort::Bv(_) => *has_bv = true,
                            Sort::Bool | Sort::Data(_) => {}
                        }
                    }
                    scan(body, has_int, has_bv, nonlin);
                }
                Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => {}
            }
        }
        let (mut has_int, mut has_bv, mut nonlin) = (false, false, false);
        for a in &self.asserts {
            scan(a, &mut has_int, &mut has_bv, &mut nonlin);
        }
        for d in &self.defs {
            for (_, sort) in &d.params {
                match sort {
                    Sort::Int => has_int = true,
                    Sort::Bv(_) => has_bv = true,
                    Sort::Bool | Sort::Data(_) => {}
                }
            }
            scan(&d.body, &mut has_int, &mut has_bv, &mut nonlin);
        }
        // Batch occupancy is Int-sorted (count-like state) while
        // payload/width state stays BV; mixed queries need the
        // combined logic (both solvers accept it).
        let quantified = !self.datatypes.is_empty()
            || self.asserts.iter().any(|a| a.has_quantifier())
            || self
                .defs
                .iter()
                .any(|d| d.recursive || d.body.has_quantifier());
        // Unbounded quantification / recursive definitions
        // leave the QF logics; ALL is the honest name (both
        // pair engines accept it; capability probe gates
        // engines that do not).
        let logic = if quantified {
            "ALL"
        } else {
            match (has_int, has_bv, nonlin) {
                (true, true, true) => "QF_AUFBVNIA",
                (true, true, false) => "QF_AUFBVLIA",
                (true, false, true) => "QF_NIA",
                (true, false, false) => "QF_LIA",
                _ => "QF_BV",
            }
        };
        // Every datatype sort referenced by a variable,
        // definition parameter/body, or datatype field must
        // be declared on the query; a missing one is an
        // encoder bug, named (never a solver parse error).
        {
            let mut referenced: Vec<&str> = Vec::new();
            let note = |sort: Sort, referenced: &mut Vec<&str>| {
                if let Sort::Data(name) = sort {
                    if !referenced.contains(&name) {
                        referenced.push(name);
                    }
                }
            };
            for sort in vars.values() {
                note(*sort, &mut referenced);
            }
            for d in &self.defs {
                for (_, sort) in &d.params {
                    note(*sort, &mut referenced);
                }
                note(d.body.sort(), &mut referenced);
            }
            for dt in &self.datatypes {
                for (_, fields) in &dt.ctors {
                    for (_, sort) in fields {
                        note(*sort, &mut referenced);
                    }
                }
            }
            for name in referenced {
                assert!(
                    self.datatypes.iter().any(|d| d.name == name),
                    "query: datatype sort `{name}` has no definition on the query (encoder bug; register it with define_datatype)"
                );
            }
            // Constructor/selector uniqueness across the
            // group (SMT-LIB): a clash is named here.
            let mut symbols: Vec<&str> = Vec::new();
            for dt in &self.datatypes {
                for (ctor, fields) in &dt.ctors {
                    for sym in std::iter::once(ctor.as_str())
                        .chain(fields.iter().map(|(sel, _)| sel.as_str()))
                    {
                        assert!(
                            !symbols.contains(&sym),
                            "query: datatype symbol `{sym}` declared twice in the group (named refusal; mangle constructor/selector names per datatype)"
                        );
                        symbols.push(sym);
                    }
                }
            }
        }
        let mut s = format!("(set-logic {logic})\n");
        if !self.datatypes.is_empty() {
            let sorts: Vec<String> = self
                .datatypes
                .iter()
                .map(|d| format!("({} 0)", smt_name(d.name)))
                .collect();
            let bodies: Vec<String> = self
                .datatypes
                .iter()
                .map(|d| {
                    let ctors: Vec<String> = d
                        .ctors
                        .iter()
                        .map(|(ctor, fields)| {
                            if fields.is_empty() {
                                format!("({})", smt_name(ctor))
                            } else {
                                let fs: Vec<String> = fields
                                    .iter()
                                    .map(|(sel, sort)| {
                                        format!("({} {})", smt_name(sel), sort.smt())
                                    })
                                    .collect();
                                format!("({} {})", smt_name(ctor), fs.join(" "))
                            }
                        })
                        .collect();
                    format!("({})", ctors.join(" "))
                })
                .collect();
            s.push_str(&format!(
                "(declare-datatypes ({}) ({}))\n",
                sorts.join(" "),
                bodies.join(" ")
            ));
        }
        for (name, sort) in &vars {
            s.push_str(&format!(
                "(declare-const {} {})\n",
                smt_name(name),
                sort.smt()
            ));
        }
        // Definitions in dependency order over SCCs: an
        // acyclic definition is `define-fun` (or
        // `define-fun-rec` when recursive), a mutually
        // recursive SCC is one `define-funs-rec` (signatures
        // first, then bodies). A cycle containing a
        // non-recursive member refuses by name: mutual
        // recursion needs every member marked recursive.
        let sccs = def_sccs(&self.defs);
        let comp_of = |idx: usize| sccs.iter().position(|c| c.contains(&idx)).unwrap();
        let mut emitted = vec![false; sccs.len()];
        let mut remaining = sccs.len();
        while remaining > 0 {
            let mut progressed = false;
            for (ci, comp) in sccs.iter().enumerate() {
                if emitted[ci] {
                    continue;
                }
                let ready = comp.iter().all(|&idx| {
                    let mut names = Vec::new();
                    self.defs[idx].body.app_names(&mut names);
                    names.iter().all(|name| {
                        let dep = self
                            .defs
                            .iter()
                            .position(|o| &o.name == name)
                            .expect("missing definition asserted above");
                        comp_of(dep) == ci || emitted[comp_of(dep)]
                    })
                });
                if !ready {
                    continue;
                }
                let cyclic = comp.len() > 1
                    || comp.iter().any(|&idx| {
                        let mut names = Vec::new();
                        self.defs[idx].body.app_names(&mut names);
                        names.iter().any(|n| n == &self.defs[idx].name)
                    });
                if cyclic {
                    for &idx in comp {
                        assert!(
                            self.defs[idx].recursive,
                            "query: cyclic spec definitions {:?} include non-recursive `{}` (mutual recursion requires #[spec(recursive)] on every cycle member; named refusal)",
                            comp.iter().map(|&i| &self.defs[i].name).collect::<Vec<_>>(),
                            self.defs[idx].name
                        );
                    }
                }
                let sig = |d: &FunDef| -> (String, String) {
                    let params: Vec<String> = d
                        .params
                        .iter()
                        .map(|(pname, sort)| format!("({} {})", smt_name(pname), sort.smt()))
                        .collect();
                    let ret_s = d.body.sort().smt();
                    (params.join(" "), ret_s)
                };
                if comp.len() > 1 {
                    let sigs: Vec<String> = comp
                        .iter()
                        .map(|&idx| {
                            let d = &self.defs[idx];
                            let (params, ret_s) = sig(d);
                            format!("({} ({params}) {ret_s})", smt_name(&d.name))
                        })
                        .collect();
                    let bodies: Vec<String> = comp
                        .iter()
                        .map(|&idx| self.defs[idx].body.to_smt())
                        .collect();
                    s.push_str(&format!(
                        "(define-funs-rec ({}) ({}))\n",
                        sigs.join(" "),
                        bodies.join(" ")
                    ));
                } else {
                    let d = &self.defs[comp[0]];
                    let (params, ret_s) = sig(d);
                    s.push_str(&format!(
                        "({} {} ({params}) {ret_s} {})\n",
                        if d.recursive {
                            "define-fun-rec"
                        } else {
                            "define-fun"
                        },
                        smt_name(&d.name),
                        d.body.to_smt()
                    ));
                }
                emitted[ci] = true;
                remaining -= 1;
                progressed = true;
            }
            assert!(
                progressed,
                "query: cyclic spec definitions cannot be ordered (encoder bug)"
            );
        }
        for a in &self.asserts {
            s.push_str("(assert ");
            a.write_smt(&mut s);
            s.push_str(")\n");
        }
        s.push_str("(check-sat)\n(get-model)\n");
        s
    }
}

#[derive(Clone, Debug)]
pub enum Verdict {
    Sat(BTreeMap<String, u128>),
    Unsat,
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct SolverResult {
    pub solver: String,
    pub verdict: Verdict,
    pub elapsed: Duration,
    /// True when this leg was answered by the proof cache
    /// (see crate::proof_cache) rather than a fresh solver
    /// subprocess. The verdict counts exactly as a fresh
    /// leg; the flag names its provenance.
    pub cached: bool,
}

impl SolverResult {
    pub fn is_sat(&self) -> bool {
        matches!(self.verdict, Verdict::Sat(_))
    }
    pub fn is_unsat(&self) -> bool {
        matches!(self.verdict, Verdict::Unsat)
    }
    pub fn model(&self) -> Option<&BTreeMap<String, u128>> {
        match &self.verdict {
            Verdict::Sat(m) => Some(m),
            _ => None,
        }
    }
}

/// A solver engine: SMT-LIB discharge through the host
/// bridge (vendored-seed patch). Only z3 exists in the
/// browser; `program`/`args` are retained for API
/// compatibility and unused, and non-z3 engines refuse
/// by name at discharge.
#[derive(Clone, Debug)]
pub struct Solver {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    /// Engine kind when built from a SolverConfig; None for
    /// ad-hoc solvers. See crate::solver (Gate S).
    pub kind: Option<crate::solver::EngineKind>,
    /// Per-query timeout override; None reads
    /// RATCHET_FORMAL_SOLVER_TIMEOUT_SECS (default 120 s).
    pub timeout: Option<Duration>,
}

impl Solver {
    pub fn z3() -> Solver {
        crate::solver::EngineConfig::new(crate::solver::EngineKind::Z3)
            .solver(Duration::from_secs(120))
            .with_env_timeout()
    }
    pub fn cvc5() -> Solver {
        crate::solver::EngineConfig::new(crate::solver::EngineKind::Cvc5)
            .solver(Duration::from_secs(120))
            .with_env_timeout()
    }
    pub fn bitwuzla() -> Solver {
        crate::solver::EngineConfig::new(crate::solver::EngineKind::Bitwuzla)
            .solver(Duration::from_secs(120))
            .with_env_timeout()
    }
    pub fn yices() -> Solver {
        crate::solver::EngineConfig::new(crate::solver::EngineKind::Yices)
            .solver(Duration::from_secs(120))
            .with_env_timeout()
    }
    fn with_env_timeout(mut self) -> Solver {
        // Legacy constructors keep the env timeout discipline;
        // SolverConfig-built solvers carry an explicit one.
        self.timeout = None;
        self
    }
    pub fn available(&self) -> bool {
        // Vendored-seed patch: the only engine is the host z3
        // behind env.smt_eval, present exactly when this code
        // runs as a wasm32 guest in the WHAT shell. A missing
        // bridge surfaces as a named host error at discharge /
        // probe time, never as a fabricated verdict.
        self.name == "z3" && cfg!(target_arch = "wasm32")
    }
    pub fn check(&self, q: &Query) -> Result<SolverResult, String> {
        self.check_smtlib(&q.to_smtlib())
    }

    /// Discharge a pre-emitted SMT-LIB query text through the
    /// host bridge (vendored-seed patch; upstream spawns the
    /// engine subprocess). The text must carry its own
    /// `(set-logic ...)`, declarations, `(check-sat)` and
    /// `(get-model)`, exactly as upstream.
    pub fn check_smtlib(&self, input: &str) -> Result<SolverResult, String> {
        if self.name != "z3" {
            return Err(format!(
                "{}: not available in the WHAT browser seed \
                 (single-solver z3 via env.smt_eval; no {} engine) \
                 -- named refusal, not a verdict",
                self.name, self.name
            ));
        }
        let input = input.to_string();
        if let Ok(path) = std::env::var("RATCHET_FORMAL_DUMP_QUERY") {
            let _ = std::fs::write(&path, &input);
        }
        // Per-query timeout (env, default 120s) as an SMT-LIB
        // option: the host call is synchronous and cannot be
        // interrupted from the guest, so z3 itself enforces the
        // bound and reports `unknown` past it.
        let timeout_secs: u64 = match self.timeout {
            Some(d) => d.as_secs().max(1),
            None => std::env::var("RATCHET_FORMAL_SOLVER_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(120),
        };
        // (reset) first: the host z3 context is shared by every
        // smt_eval user in this guest (see host_smt_eval). The
        // timeout option goes after the text's own (set-logic)
        // line when it leads with one (Query::to_smtlib does),
        // else right after (reset), before the text.
        let script = match input.split_once('\n') {
            Some((logic, rest)) if logic.trim_start().starts_with("(set-logic") => {
                format!(
                    "(reset)\n{logic}\n(set-option :timeout {})\n{rest}",
                    timeout_secs * 1000
                )
            }
            _ => format!(
                "(reset)\n(set-option :timeout {})\n{input}",
                timeout_secs * 1000
            ),
        };
        let t0 = Instant::now();
        let stdout =
            host_smt_eval(&script).map_err(|e| format!("{}: {e}", self.name))?;
        let elapsed = t0.elapsed();
        let verdict = parse_verdict(&stdout)
            .ok_or_else(|| format!("{}: unparseable output: {stdout}", self.name))?;
        Ok(SolverResult {
            solver: self.name.clone(),
            verdict,
            elapsed,
            cached: false,
        })
    }
}

/// Solver-absent discipline (vendored-seed patch): the
/// single host z3 is absent exactly when this code is not
/// a wasm32 guest in the WHAT shell; absence prints
/// explicit SKIP lines (never a silent pass);
/// `RATCHET_FORMAL_REQUIRE_SOLVERS=1` makes absence a
/// failure for callers that check `require_solvers()`.
pub fn solvers_available() -> bool {
    match crate::solver::SolverConfig::from_env() {
        Ok(cfg) => cfg.available(),
        Err(e) => {
            eprintln!("SKIP: solver configuration invalid: {e}");
            false
        }
    }
}

pub fn require_solvers() -> bool {
    std::env::var("RATCHET_FORMAL_REQUIRE_SOLVERS").is_ok_and(|v| v == "1")
}

/// Gate for solver tests: true = run discharge; false = skip
/// with lines already printed. Panics only when solvers are
/// required but absent.
pub fn solver_gate(test: &str) -> bool {
    if solvers_available() {
        return true;
    }
    assert!(
        !require_solvers(),
        "RATCHET_FORMAL_REQUIRE_SOLVERS=1 but a solver is absent ({test})"
    );
    eprintln!("SKIP {test}: solver absent; formal discharge not run");
    false
}

#[allow(dead_code)]
fn absent_result(solver: &Solver) -> SolverResult {
    SolverResult {
        solver: solver.name.clone(),
        verdict: Verdict::Unknown(format!(
            "solver absent: {} (SKIP, not a verdict; single-solver z3 via env.smt_eval)",
            solver.program
        )),
        elapsed: Duration::ZERO,
        cached: false,
    }
}

/// Discharge through the configured engines (vendored-seed
/// patch: exactly one, the host z3; the second slot is
/// the named no-second-engine Unknown). The name is
/// retained for upstream callers; no agreement between
/// solvers is checked or claimed in the browser.
pub fn check_both(q: &Query) -> (SolverResult, SolverResult) {
    let cfg = crate::solver::SolverConfig::from_env()
        .unwrap_or_else(|e| panic!("solver configuration: {e}"));
    let results = cfg.check(q).unwrap_or_else(|e| panic!("{e}"));
    let mut it = results.into_iter();
    let first = it.next().expect("at least one configured engine");
    let second = it.next().unwrap_or_else(|| SolverResult {
        solver: "none (single-engine policy)".into(),
        verdict: Verdict::Unknown(
            "single-engine agreement policy: no second engine configured (explicit user configuration, not a pair verdict)"
                .into(),
        ),
        elapsed: Duration::ZERO,
        cached: false,
    });
    (first, second)
}

#[allow(dead_code)]
fn check_both_strict(q: &Query) -> (SolverResult, SolverResult) {
    // Vendored-seed patch: single-solver z3; the second slot is
    // the named no-second-engine Unknown, as in check_both.
    let z = Solver::z3().check(q).expect("z3 host discharge");
    assert!(
        z.is_sat() || z.is_unsat(),
        "z3 returned unknown: {:?}",
        z.verdict
    );
    let none = SolverResult {
        solver: "none (single-engine policy)".into(),
        verdict: Verdict::Unknown(
            "single-engine agreement policy: no second engine configured (explicit user configuration, not a pair verdict)"
                .into(),
        ),
        elapsed: Duration::ZERO,
        cached: false,
    };
    (z, none)
}

fn parse_verdict(stdout: &str) -> Option<Verdict> {
    let mut lines = stdout.lines();
    let first = lines.next()?.trim();
    match first {
        "unsat" => Some(Verdict::Unsat),
        "unknown" => Some(Verdict::Unknown(stdout.to_string())),
        "sat" => {
            let rest: String = lines.collect::<Vec<_>>().join("\n");
            Some(Verdict::Sat(parse_model(&rest)))
        }
        _ => None,
    }
}

/// Parse `(define-fun name () Sort value)` entries. Values are
/// `true`/`false`, `(_ bvN W)`, or `#x..`/`#b..`.
fn parse_model(s: &str) -> BTreeMap<String, u128> {
    let toks = tokenize(s);
    let mut out = BTreeMap::new();
    let mut i = 0;
    while i < toks.len() {
        if toks[i] == "define-fun" && i + 1 < toks.len() {
            let name = toks[i + 1]
                .trim_start_matches('|')
                .trim_end_matches('|')
                .to_string();
            // Skip to the value: last token before the closing
            // paren at this define-fun's depth. The value forms we
            // emit queries for are atoms or (_ bvN W).
            let mut depth = 1i32;
            let mut j = i + 1;
            let mut value_toks: Vec<String> = Vec::new();
            // Find matching close: depth starts at the '(' before
            // define-fun, already consumed conceptually.
            while j < toks.len() {
                match toks[j].as_str() {
                    "(" => depth += 1,
                    ")" => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            // value is toks[..j] tail: single atom,
            // ( _ bvN W ), an FP literal ( fp #bS #bE #bF ),
            // or an FP special ( _ NaN/+oo/-oo/+zero/-zero
            // eb sb ) -- FP values enter the model map as
            // their bit pattern (crate::float replay).
            if j >= 7 && toks[j - 6] == "(" && toks[j - 5] == "fp" {
                // Solvers spell FP literal fields in binary
                // (cvc5) or hex (z3 exponent field): accept
                // both, width from the digit count.
                let part = |t: &str| {
                    if let Some(b) = t.strip_prefix("#b") {
                        u128::from_str_radix(b, 2)
                            .ok()
                            .map(|v| (v, b.len() as u32))
                    } else if let Some(h) = t.strip_prefix("#x") {
                        u128::from_str_radix(h, 16)
                            .ok()
                            .map(|v| (v, (h.len() * 4) as u32))
                    } else {
                        None
                    }
                };
                if let (Some((sign, _)), Some((exp, eb)), Some((frac, fb))) = (
                    part(&toks[j - 4]),
                    part(&toks[j - 3]),
                    part(&toks[j - 2]),
                ) {
                    let bits = (sign << (eb + fb)) | (exp << fb) | frac;
                    out.insert(name, bits);
                }
            } else if j >= 7
                && toks[j - 6] == "("
                && toks[j - 5] == "_"
                && matches!(
                    toks[j - 4].as_str(),
                    "NaN" | "+oo" | "-oo" | "+zero" | "-zero"
                )
            {
                if let (Ok(eb), Ok(sb)) =
                    (toks[j - 3].parse::<u32>(), toks[j - 2].parse::<u32>())
                {
                    if eb >= 2 && sb >= 2 && eb + sb <= 128 {
                        let sign = 1u128 << (eb + sb - 1);
                        let exp = ((1u128 << eb) - 1) << (sb - 1);
                        let bits = match toks[j - 4].as_str() {
                            "NaN" => exp | (1u128 << (sb - 2)),
                            "+oo" => exp,
                            "-oo" => sign | exp,
                            "-zero" => sign,
                            _ => 0,
                        };
                        out.insert(name, bits);
                    }
                }
            } else if j >= 5 && toks[j - 5] == "(" && toks[j - 4] == "_" {
                if let Some(v) = toks[j - 3].strip_prefix("bv") {
                    if let Ok(n) = v.parse::<u128>() {
                        out.insert(name, n);
                    }
                }
            } else if j >= 4
                && toks[j - 4] == "("
                && toks[j - 3] == "-"
                && toks[j - 1] == ")"
            {
                // Negative Int value: (- n)
                if let Ok(n) = toks[j - 2].parse::<i128>() {
                    out.insert(name, (-n) as u128);
                }
            } else if j >= 1 {
                let v = &toks[j - 1];
                let parsed = match v.as_str() {
                    "true" => Some(1),
                    "false" => Some(0),
                    _ => parse_bv_atom(v).or_else(|| v.parse::<i128>().ok().map(|n| n as u128)),
                };
                if let Some(n) = parsed {
                    out.insert(name, n);
                }
            }
            let _ = &mut value_toks;
            i = j + 1;
        } else {
            i += 1;
        }
    }
    out
}

fn parse_bv_atom(v: &str) -> Option<u128> {
    if let Some(hex) = v.strip_prefix("#x") {
        u128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = v.strip_prefix("#b") {
        u128::from_str_radix(bin, 2).ok()
    } else {
        None
    }
}

fn tokenize(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '(' | ')' => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                out.push(ch.to_string());
            }
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}
