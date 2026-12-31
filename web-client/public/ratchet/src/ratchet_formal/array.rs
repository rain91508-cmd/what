//! Array-theory formal surface (SMT-LIB arrays:
//! `QF_AX` / `QF_ABV` / `QF_ALIA` / `QF_AUFBVLIA`, `ALL`
//! when quantified).
//!
//! The transition-system encoder unrolls fixed-size arrays
//! into per-element leaves, which is exact for a known
//! capacity and useless for the unbounded statement: "this
//! memory, at every address, …" -- a cache/tag RAM, a
//! register file, a page table -- where the index is a
//! symbolic address and the capacity is not part of the
//! theorem. This module is that spelling: a typed
//! select/store/const array AST over scalar index/element
//! sorts (Bool / Int / bitvector, elements may themselves
//! be arrays for banked memories), extensional array
//! equality, quantified predicates over indices, and
//! pair-required discharge through the same solver
//! configuration / capability gate / proof cache as every
//! other formal query. An engine with no array theory is
//! refused by name at the capability gate, never as a
//! silent `Unknown` mid-proof.
//!
//! Semantics are SMT-LIB arrays: `select(store(a, i, v), i)
//! = v`, `select(store(a, i, v), j) = select(a, j)` for
//! `i != j`, `select(const(v), i) = v`, and array equality
//! is extensional (equal at every index). There is no
//! `map`/`lambda` operator in the portable fragment
//! (z3/cvc5 extensions differ), so elementwise transforms
//! are stated as quantified select equations -- that
//! boundary is stated, not papered over. A family
//! length that unrolls slots is the proof in
//! [`crate::structural`] (which uses this array
//! encoding for index-dependent templates); this
//! surface quantifies over addresses, not over shapes.
//!
//! Concrete evaluation ([`ScalarExpr::eval`],
//! [`ArrExpr::eval`], [`ArrPred::eval`]) is exact over a
//! finite-map array value (a default element plus stored
//! entries), so it is the differential/replay oracle for
//! the solver surface on finite domains. Quantified
//! predicates refuse by name in the evaluator -- unbounded
//! quantification is solver-only, never approximated by
//! sampling. Counterexample models carry scalar
//! assignments; array-valued assignments have no portable
//! model spelling, so replay is `None` when a predicate
//! needs an array variable's value, stated in the report.

use crate::smt::{smt_name, SolverResult};
use crate::solver::{QueryNeeds, SolverConfig};
use std::collections::BTreeMap;

/// A scalar (non-array) sort: array index or element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScalarSort {
    Bool,
    Int,
    Bv(u32),
}

impl ScalarSort {
    pub fn smt(self) -> String {
        match self {
            ScalarSort::Bool => "Bool".into(),
            ScalarSort::Int => "Int".into(),
            ScalarSort::Bv(w) => format!("(_ BitVec {w})"),
        }
    }
    pub fn name(self) -> String {
        match self {
            ScalarSort::Bool => "Bool".into(),
            ScalarSort::Int => "Int".into(),
            ScalarSort::Bv(w) => format!("BitVec {w}"),
        }
    }
    fn validate(self) -> Result<(), String> {
        if let ScalarSort::Bv(w) = self {
            if w == 0 || w > 128 {
                return Err(format!(
                    "array scalar sort BitVec {w}: width must be 1..=128 (named refusal)"
                ));
            }
        }
        Ok(())
    }
}

/// Element sort of an array: scalar, or a nested array
/// (banked memory: outer index selects a bank).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ElemSort {
    Scalar(ScalarSort),
    Array(Box<ArrSort>),
}

impl ElemSort {
    pub fn smt(&self) -> String {
        match self {
            ElemSort::Scalar(s) => s.smt(),
            ElemSort::Array(a) => a.smt(),
        }
    }
    pub fn name(&self) -> String {
        match self {
            ElemSort::Scalar(s) => s.name(),
            ElemSort::Array(a) => a.name(),
        }
    }
    fn validate(&self) -> Result<(), String> {
        match self {
            ElemSort::Scalar(s) => s.validate(),
            ElemSort::Array(a) => a.validate(),
        }
    }
}

/// An array sort `(Array index elem)`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ArrSort {
    pub index: ScalarSort,
    pub elem: ElemSort,
}

impl ArrSort {
    /// Array of scalars, e.g. memory `BitVec 32 -> BitVec 8`.
    pub fn new(index: ScalarSort, elem: ScalarSort) -> ArrSort {
        ArrSort {
            index,
            elem: ElemSort::Scalar(elem),
        }
    }
    /// Array of arrays (banked memory).
    pub fn nested(index: ScalarSort, elem: ArrSort) -> ArrSort {
        ArrSort {
            index,
            elem: ElemSort::Array(Box::new(elem)),
        }
    }
    pub fn smt(&self) -> String {
        format!("(Array {} {})", self.index.smt(), self.elem.smt())
    }
    pub fn name(&self) -> String {
        format!("Array {} {}", self.index.name(), self.elem.name())
    }
    fn validate(&self) -> Result<(), String> {
        self.index.validate()?;
        self.elem.validate()
    }
}

/// A value: scalar, or a finite-map array (default element
/// plus stored entries). The evaluator's value domain.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i128),
    Bv(u128, u32),
    Array(ArrValue),
}

/// Finite-map array value: every index not in `entries`
/// reads `default`. This is exactly the set of array
/// values reachable by `const` + finitely many `store`s.
#[derive(Clone, Debug, PartialEq)]
pub struct ArrValue {
    pub default: Box<Value>,
    pub entries: BTreeMap<String, Value>,
}

impl ArrValue {
    pub fn constant(default: Value) -> ArrValue {
        ArrValue {
            default: Box::new(default),
            entries: BTreeMap::new(),
        }
    }
    pub fn store(mut self, index: &Value, value: Value) -> ArrValue {
        self.entries.insert(index.key(), value);
        self
    }
    pub fn select(&self, index: &Value) -> Value {
        self.entries
            .get(&index.key())
            .cloned()
            .unwrap_or_else(|| (*self.default).clone())
    }
    /// Extensional equality over the finite representation:
    /// defaults equal and every stored entry of either side
    /// reads equal on the other.
    pub fn ext_eq(&self, other: &ArrValue) -> bool {
        if self.default != other.default {
            // Defaults may still agree everywhere if entries
            // cover the difference -- impossible finitely
            // over an unbounded index sort, and over a finite
            // one only if every index is stored; the entry
            // checks below plus default inequality decide:
            // an unstored index exists unless entries cover
            // the whole index sort, which the caller cannot
            // promise here, so differing defaults with any
            // uncovered index are unequal. Conservatively
            // require equal defaults after entry agreement
            // when either side stores nothing extra.
            let covered = self
                .entries
                .keys()
                .chain(other.entries.keys())
                .collect::<std::collections::BTreeSet<_>>();
            // Without index-sort cardinality this cannot
            // prove coverage; treat as unequal. Evaluator
            // equality is therefore exact for const/store
            // values sharing a default, the reachable shape.
            let _ = covered;
            return false;
        }
        self.entries.iter().all(|(k, v)| {
            other
                .entries
                .get(k)
                .map(|w| values_eq(v, w))
                .unwrap_or_else(|| values_eq(v, &other.default))
        }) && other.entries.iter().all(|(k, v)| {
            self.entries
                .get(k)
                .map(|w| values_eq(v, w))
                .unwrap_or_else(|| values_eq(v, &self.default))
        })
    }
}

fn values_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => x.ext_eq(y),
        _ => a == b,
    }
}

impl Value {
    fn key(&self) -> String {
        match self {
            Value::Bool(b) => format!("b{b}"),
            Value::Int(i) => format!("i{i}"),
            Value::Bv(v, w) => format!("v{w}:{v}"),
            Value::Array(_) => "array".into(),
        }
    }
    fn sort_name(&self) -> String {
        match self {
            Value::Bool(_) => "Bool".into(),
            Value::Int(_) => "Int".into(),
            Value::Bv(_, w) => format!("BitVec {w}"),
            Value::Array(_) => "Array".into(),
        }
    }
}

/// An element expression: scalar or nested array.
#[derive(Clone, Debug, PartialEq)]
pub enum ElemExpr {
    Scalar(ScalarExpr),
    Arr(ArrExpr),
}

impl From<ScalarExpr> for ElemExpr {
    fn from(e: ScalarExpr) -> ElemExpr {
        ElemExpr::Scalar(e)
    }
}
impl From<ArrExpr> for ElemExpr {
    fn from(e: ArrExpr) -> ElemExpr {
        ElemExpr::Arr(e)
    }
}

impl ElemExpr {
    fn elem_sort(&self) -> Result<ElemSort, String> {
        match self {
            ElemExpr::Scalar(e) => Ok(ElemSort::Scalar(e.sort()?)),
            ElemExpr::Arr(e) => Ok(ElemSort::Array(Box::new(e.sort()?))),
        }
    }
    fn emit(&self) -> String {
        match self {
            ElemExpr::Scalar(e) => e.emit(),
            ElemExpr::Arr(e) => e.emit(),
        }
    }
    fn eval(&self, env: &BTreeMap<String, Value>) -> Result<Value, String> {
        match self {
            ElemExpr::Scalar(e) => e.eval(env),
            ElemExpr::Arr(e) => e.eval(env),
        }
    }
    fn free_vars(
        &self,
        scalars: &mut BTreeMap<String, ScalarSort>,
        arrays: &mut BTreeMap<String, ArrSort>,
        bound: &[String],
    ) -> Result<(), String> {
        match self {
            ElemExpr::Scalar(e) => e.free_vars(scalars, arrays, bound),
            ElemExpr::Arr(e) => e.free_vars(scalars, arrays, bound),
        }
    }
    fn uses(&self, u: &mut Uses) {
        match self {
            ElemExpr::Scalar(e) => e.uses(u),
            ElemExpr::Arr(e) => e.uses(u),
        }
    }
}

#[derive(Default)]
struct Uses {
    bv: bool,
    int: bool,
    quantified: bool,
}

impl Uses {
    fn sort(&mut self, s: ScalarSort) {
        match s {
            ScalarSort::Bv(_) => self.bv = true,
            ScalarSort::Int => self.int = true,
            ScalarSort::Bool => {}
        }
    }
    fn elem(&mut self, e: &ElemSort) {
        match e {
            ElemSort::Scalar(s) => self.sort(*s),
            ElemSort::Array(a) => self.arr(a),
        }
    }
    fn arr(&mut self, a: &ArrSort) {
        self.sort(a.index);
        self.elem(&a.elem);
    }
}

/// A scalar expression, possibly reading an array.
#[derive(Clone, Debug, PartialEq)]
pub enum ScalarExpr {
    Var(String, ScalarSort),
    Bool(bool),
    Int(i128),
    Bv(u128, u32),
    /// `select(array, index)` with scalar element sort.
    Select(Box<ArrExpr>, Box<ScalarExpr>),
    Ite(Box<ArrPred>, Box<ScalarExpr>, Box<ScalarExpr>),
    /// `add`/`sub`/`mul`: Int arithmetic, or BV wrapping
    /// arithmetic at the operand width.
    Bin(&'static str, Box<ScalarExpr>, Box<ScalarExpr>),
    Neg(Box<ScalarExpr>),
}

impl ScalarExpr {
    pub fn var(name: &str, sort: ScalarSort) -> ScalarExpr {
        ScalarExpr::Var(name.into(), sort)
    }
    pub fn bool(v: bool) -> ScalarExpr {
        ScalarExpr::Bool(v)
    }
    pub fn int(v: i128) -> ScalarExpr {
        ScalarExpr::Int(v)
    }
    pub fn bv(v: u128, width: u32) -> ScalarExpr {
        ScalarExpr::Bv(v, width)
    }
    pub fn select(array: ArrExpr, index: ScalarExpr) -> ScalarExpr {
        ScalarExpr::Select(Box::new(array), Box::new(index))
    }
    pub fn ite(cond: ArrPred, then: ScalarExpr, els: ScalarExpr) -> ScalarExpr {
        ScalarExpr::Ite(Box::new(cond), Box::new(then), Box::new(els))
    }
    pub fn add(a: ScalarExpr, b: ScalarExpr) -> ScalarExpr {
        ScalarExpr::Bin("add", Box::new(a), Box::new(b))
    }
    pub fn sub(a: ScalarExpr, b: ScalarExpr) -> ScalarExpr {
        ScalarExpr::Bin("sub", Box::new(a), Box::new(b))
    }
    pub fn mul(a: ScalarExpr, b: ScalarExpr) -> ScalarExpr {
        ScalarExpr::Bin("mul", Box::new(a), Box::new(b))
    }
    pub fn neg(a: ScalarExpr) -> ScalarExpr {
        ScalarExpr::Neg(Box::new(a))
    }

    pub fn sort(&self) -> Result<ScalarSort, String> {
        match self {
            ScalarExpr::Var(_, s) => {
                s.validate()?;
                Ok(*s)
            }
            ScalarExpr::Bool(_) => Ok(ScalarSort::Bool),
            ScalarExpr::Int(_) => Ok(ScalarSort::Int),
            ScalarExpr::Bv(_, w) => {
                ScalarSort::Bv(*w).validate()?;
                Ok(ScalarSort::Bv(*w))
            }
            ScalarExpr::Select(a, i) => {
                let asort = a.sort()?;
                let isort = i.sort()?;
                if isort != asort.index {
                    return Err(format!(
                        "array select index sort {} does not match array index sort {} (named refusal)",
                        isort.name(),
                        asort.index.name()
                    ));
                }
                match &asort.elem {
                    ElemSort::Scalar(s) => Ok(*s),
                    ElemSort::Array(_) => Err(
                        "array select of a nested array is an array, not a scalar; use ArrExpr::select (named refusal)"
                            .into(),
                    ),
                }
            }
            ScalarExpr::Ite(c, t, e) => {
                c.validate()?;
                let (ts, es) = (t.sort()?, e.sort()?);
                if ts != es {
                    return Err(format!(
                        "array ite branches have sorts {} and {} (named refusal)",
                        ts.name(),
                        es.name()
                    ));
                }
                Ok(ts)
            }
            ScalarExpr::Bin(op, a, b) => {
                let (asort, bsort) = (a.sort()?, b.sort()?);
                if asort != bsort {
                    return Err(format!(
                        "array {op} operands have sorts {} and {} (named refusal)",
                        asort.name(),
                        bsort.name()
                    ));
                }
                match asort {
                    ScalarSort::Int | ScalarSort::Bv(_) => Ok(asort),
                    ScalarSort::Bool => Err(format!("array {op} on Bool operands (named refusal)")),
                }
            }
            ScalarExpr::Neg(a) => match a.sort()? {
                s @ (ScalarSort::Int | ScalarSort::Bv(_)) => Ok(s),
                ScalarSort::Bool => Err("array neg on a Bool operand (named refusal)".into()),
            },
        }
    }

    fn emit(&self) -> String {
        match self {
            ScalarExpr::Var(name, _) => smt_name(name),
            ScalarExpr::Bool(b) => b.to_string(),
            ScalarExpr::Int(i) => {
                if *i < 0 {
                    format!("(- {})", i.unsigned_abs())
                } else {
                    i.to_string()
                }
            }
            ScalarExpr::Bv(v, w) => {
                let mask = if *w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                format!("(_ bv{} {})", v & mask, w)
            }
            ScalarExpr::Select(a, i) => format!("(select {} {})", a.emit(), i.emit()),
            ScalarExpr::Ite(c, t, e) => {
                format!("(ite {} {} {})", c.emit(), t.emit(), e.emit())
            }
            ScalarExpr::Bin(op, a, b) => {
                let head = match (op, a.sort()) {
                    (&"add", Ok(ScalarSort::Bv(_))) => "bvadd",
                    (&"sub", Ok(ScalarSort::Bv(_))) => "bvsub",
                    (&"mul", Ok(ScalarSort::Bv(_))) => "bvmul",
                    (&"add", _) => "+",
                    (&"sub", _) => "-",
                    _ => "*",
                };
                format!("({head} {} {})", a.emit(), b.emit())
            }
            ScalarExpr::Neg(a) => match a.sort() {
                Ok(ScalarSort::Bv(_)) => format!("(bvneg {})", a.emit()),
                _ => format!("(- {})", a.emit()),
            },
        }
    }

    pub fn eval(&self, env: &BTreeMap<String, Value>) -> Result<Value, String> {
        match self {
            ScalarExpr::Var(name, sort) => {
                let v = env.get(name).ok_or_else(|| {
                    format!("array evaluator: no value for `{name}` (named refusal)")
                })?;
                let ok = matches!(
                    (sort, v),
                    (ScalarSort::Bool, Value::Bool(_))
                        | (ScalarSort::Int, Value::Int(_))
                        | (ScalarSort::Bv(_), Value::Bv(_, _))
                );
                if !ok {
                    return Err(format!(
                        "array evaluator: `{name}` is {}, expected {} (named refusal)",
                        v.sort_name(),
                        sort.name()
                    ));
                }
                Ok(v.clone())
            }
            ScalarExpr::Bool(b) => Ok(Value::Bool(*b)),
            ScalarExpr::Int(i) => Ok(Value::Int(*i)),
            ScalarExpr::Bv(v, w) => {
                let mask = if *w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                Ok(Value::Bv(v & mask, *w))
            }
            ScalarExpr::Select(a, i) => {
                let av = a.eval(env)?;
                let iv = i.eval(env)?;
                match av {
                    Value::Array(arr) => Ok(arr.select(&iv)),
                    other => Err(format!(
                        "array evaluator: select of {} (named refusal)",
                        other.sort_name()
                    )),
                }
            }
            ScalarExpr::Ite(c, t, e) => {
                if c.eval(env)? {
                    t.eval(env)
                } else {
                    e.eval(env)
                }
            }
            ScalarExpr::Bin(op, a, b) => {
                let (av, bv) = (a.eval(env)?, b.eval(env)?);
                match (av, bv) {
                    (Value::Int(x), Value::Int(y)) => Ok(Value::Int(match *op {
                        "add" => x.wrapping_add(y),
                        "sub" => x.wrapping_sub(y),
                        _ => x.wrapping_mul(y),
                    })),
                    (Value::Bv(x, w), Value::Bv(y, _)) => {
                        let mask = if w >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << w) - 1
                        };
                        Ok(Value::Bv(
                            match *op {
                                "add" => x.wrapping_add(y),
                                "sub" => x.wrapping_sub(y),
                                _ => x.wrapping_mul(y),
                            } & mask,
                            w,
                        ))
                    }
                    _ => Err("array evaluator: arithmetic sort mismatch (named refusal)".into()),
                }
            }
            ScalarExpr::Neg(a) => match a.eval(env)? {
                Value::Int(x) => Ok(Value::Int(x.wrapping_neg())),
                Value::Bv(x, w) => {
                    let mask = if w >= 128 {
                        u128::MAX
                    } else {
                        (1u128 << w) - 1
                    };
                    Ok(Value::Bv(x.wrapping_neg() & mask, w))
                }
                other => Err(format!(
                    "array evaluator: neg of {} (named refusal)",
                    other.sort_name()
                )),
            },
        }
    }

    fn free_vars(
        &self,
        scalars: &mut BTreeMap<String, ScalarSort>,
        arrays: &mut BTreeMap<String, ArrSort>,
        bound: &[String],
    ) -> Result<(), String> {
        match self {
            ScalarExpr::Var(name, sort) => {
                if bound.iter().any(|b| b == name) {
                    return Ok(());
                }
                match scalars.get(name) {
                    Some(s) if s != sort => Err(format!(
                        "array variable `{name}` used at sorts {} and {} (named refusal)",
                        s.name(),
                        sort.name()
                    )),
                    _ => {
                        scalars.insert(name.clone(), *sort);
                        Ok(())
                    }
                }
            }
            ScalarExpr::Select(a, i) => {
                a.free_vars(scalars, arrays, bound)?;
                i.free_vars(scalars, arrays, bound)
            }
            ScalarExpr::Ite(c, t, e) => {
                c.free_vars(scalars, arrays, bound)?;
                t.free_vars(scalars, arrays, bound)?;
                e.free_vars(scalars, arrays, bound)
            }
            ScalarExpr::Bin(_, a, b) => {
                a.free_vars(scalars, arrays, bound)?;
                b.free_vars(scalars, arrays, bound)
            }
            ScalarExpr::Neg(a) => a.free_vars(scalars, arrays, bound),
            _ => Ok(()),
        }
    }

    fn uses(&self, u: &mut Uses) {
        match self {
            ScalarExpr::Var(_, s) => u.sort(*s),
            ScalarExpr::Bv(_, _) => u.bv = true,
            ScalarExpr::Int(_) => u.int = true,
            ScalarExpr::Select(a, i) => {
                a.uses(u);
                i.uses(u);
            }
            ScalarExpr::Ite(c, t, e) => {
                c.uses(u);
                t.uses(u);
                e.uses(u);
            }
            ScalarExpr::Bin(_, a, b) => {
                a.uses(u);
                b.uses(u);
            }
            ScalarExpr::Neg(a) => a.uses(u),
            ScalarExpr::Bool(_) => {}
        }
    }
}

/// An array expression.
#[derive(Clone, Debug, PartialEq)]
pub enum ArrExpr {
    Var(String, ArrSort),
    /// `((as const (Array I E)) v)`: every index reads `v`.
    Const(ArrSort, Box<ElemExpr>),
    /// `store(array, index, value)`.
    Store(Box<ArrExpr>, Box<ScalarExpr>, Box<ElemExpr>),
    /// `select(array, index)` with nested-array element.
    Select(Box<ArrExpr>, Box<ScalarExpr>),
    Ite(Box<ArrPred>, Box<ArrExpr>, Box<ArrExpr>),
}

impl ArrExpr {
    pub fn var(name: &str, sort: ArrSort) -> ArrExpr {
        ArrExpr::Var(name.into(), sort)
    }
    pub fn constant(sort: ArrSort, value: impl Into<ElemExpr>) -> ArrExpr {
        ArrExpr::Const(sort, Box::new(value.into()))
    }
    pub fn store(array: ArrExpr, index: ScalarExpr, value: impl Into<ElemExpr>) -> ArrExpr {
        ArrExpr::Store(Box::new(array), Box::new(index), Box::new(value.into()))
    }
    pub fn select(array: ArrExpr, index: ScalarExpr) -> ArrExpr {
        ArrExpr::Select(Box::new(array), Box::new(index))
    }
    pub fn ite(cond: ArrPred, then: ArrExpr, els: ArrExpr) -> ArrExpr {
        ArrExpr::Ite(Box::new(cond), Box::new(then), Box::new(els))
    }

    pub fn sort(&self) -> Result<ArrSort, String> {
        match self {
            ArrExpr::Var(_, s) => {
                s.validate()?;
                Ok(s.clone())
            }
            ArrExpr::Const(s, v) => {
                s.validate()?;
                let vs = v.elem_sort()?;
                if vs != s.elem {
                    return Err(format!(
                        "array const element sort {} does not match array element sort {} (named refusal)",
                        vs.name(),
                        s.elem.name()
                    ));
                }
                Ok(s.clone())
            }
            ArrExpr::Store(a, i, v) => {
                let asort = a.sort()?;
                let isort = i.sort()?;
                if isort != asort.index {
                    return Err(format!(
                        "array store index sort {} does not match array index sort {} (named refusal)",
                        isort.name(),
                        asort.index.name()
                    ));
                }
                let vs = v.elem_sort()?;
                if vs != asort.elem {
                    return Err(format!(
                        "array store value sort {} does not match array element sort {} (named refusal)",
                        vs.name(),
                        asort.elem.name()
                    ));
                }
                Ok(asort)
            }
            ArrExpr::Select(a, i) => {
                let asort = a.sort()?;
                let isort = i.sort()?;
                if isort != asort.index {
                    return Err(format!(
                        "array select index sort {} does not match array index sort {} (named refusal)",
                        isort.name(),
                        asort.index.name()
                    ));
                }
                match &asort.elem {
                    ElemSort::Array(inner) => Ok((**inner).clone()),
                    ElemSort::Scalar(_) => Err(
                        "array select of a scalar-element array is a scalar; use ScalarExpr::select (named refusal)"
                            .into(),
                    ),
                }
            }
            ArrExpr::Ite(c, t, e) => {
                c.validate()?;
                let (ts, es) = (t.sort()?, e.sort()?);
                if ts != es {
                    return Err(format!(
                        "array ite branches have sorts {} and {} (named refusal)",
                        ts.name(),
                        es.name()
                    ));
                }
                Ok(ts)
            }
        }
    }

    fn emit(&self) -> String {
        match self {
            ArrExpr::Var(name, _) => smt_name(name),
            ArrExpr::Const(s, v) => {
                format!("((as const {}) {})", s.smt(), v.emit())
            }
            ArrExpr::Store(a, i, v) => {
                format!("(store {} {} {})", a.emit(), i.emit(), v.emit())
            }
            ArrExpr::Select(a, i) => format!("(select {} {})", a.emit(), i.emit()),
            ArrExpr::Ite(c, t, e) => {
                format!("(ite {} {} {})", c.emit(), t.emit(), e.emit())
            }
        }
    }

    pub fn eval(&self, env: &BTreeMap<String, Value>) -> Result<Value, String> {
        match self {
            ArrExpr::Var(name, _) => match env.get(name) {
                Some(v @ Value::Array(_)) => Ok(v.clone()),
                Some(other) => Err(format!(
                    "array evaluator: `{name}` is {}, expected Array (named refusal)",
                    other.sort_name()
                )),
                None => Err(format!(
                    "array evaluator: no value for array `{name}` (named refusal)"
                )),
            },
            ArrExpr::Const(_, v) => Ok(Value::Array(ArrValue::constant(v.eval(env)?))),
            ArrExpr::Store(a, i, v) => {
                let av = a.eval(env)?;
                let iv = i.eval(env)?;
                let vv = v.eval(env)?;
                match av {
                    Value::Array(arr) => Ok(Value::Array(arr.store(&iv, vv))),
                    other => Err(format!(
                        "array evaluator: store into {} (named refusal)",
                        other.sort_name()
                    )),
                }
            }
            ArrExpr::Select(a, i) => {
                let av = a.eval(env)?;
                let iv = i.eval(env)?;
                match av {
                    Value::Array(arr) => Ok(arr.select(&iv)),
                    other => Err(format!(
                        "array evaluator: select of {} (named refusal)",
                        other.sort_name()
                    )),
                }
            }
            ArrExpr::Ite(c, t, e) => {
                if c.eval(env)? {
                    t.eval(env)
                } else {
                    e.eval(env)
                }
            }
        }
    }

    fn free_vars(
        &self,
        scalars: &mut BTreeMap<String, ScalarSort>,
        arrays: &mut BTreeMap<String, ArrSort>,
        bound: &[String],
    ) -> Result<(), String> {
        match self {
            ArrExpr::Var(name, sort) => {
                if bound.iter().any(|b| b == name) {
                    return Ok(());
                }
                match arrays.get(name) {
                    Some(s) if s != sort => Err(format!(
                        "array variable `{name}` used at sorts {} and {} (named refusal)",
                        s.name(),
                        sort.name()
                    )),
                    _ => {
                        arrays.insert(name.clone(), sort.clone());
                        Ok(())
                    }
                }
            }
            ArrExpr::Const(_, v) => v.free_vars(scalars, arrays, bound),
            ArrExpr::Store(a, i, v) => {
                a.free_vars(scalars, arrays, bound)?;
                i.free_vars(scalars, arrays, bound)?;
                v.free_vars(scalars, arrays, bound)
            }
            ArrExpr::Select(a, i) => {
                a.free_vars(scalars, arrays, bound)?;
                i.free_vars(scalars, arrays, bound)
            }
            ArrExpr::Ite(c, t, e) => {
                c.free_vars(scalars, arrays, bound)?;
                t.free_vars(scalars, arrays, bound)?;
                e.free_vars(scalars, arrays, bound)
            }
        }
    }

    fn uses(&self, u: &mut Uses) {
        match self {
            ArrExpr::Var(_, s) => u.arr(s),
            ArrExpr::Const(s, v) => {
                u.arr(s);
                v.uses(u);
            }
            ArrExpr::Store(a, i, v) => {
                a.uses(u);
                i.uses(u);
                v.uses(u);
            }
            ArrExpr::Select(a, i) => {
                a.uses(u);
                i.uses(u);
            }
            ArrExpr::Ite(c, t, e) => {
                c.uses(u);
                t.uses(u);
                e.uses(u);
            }
        }
    }
}

/// A quantified binder sort.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindSort {
    Scalar(ScalarSort),
    Array(ArrSort),
}

impl BindSort {
    fn smt(&self) -> String {
        match self {
            BindSort::Scalar(s) => s.smt(),
            BindSort::Array(a) => a.smt(),
        }
    }
    fn validate(&self) -> Result<(), String> {
        match self {
            BindSort::Scalar(s) => s.validate(),
            BindSort::Array(a) => a.validate(),
        }
    }
}

/// An array-theory predicate.
#[derive(Clone, Debug, PartialEq)]
pub enum ArrPred {
    Bool(bool),
    /// Scalar equality (SMT `=`).
    Eq(ScalarExpr, ScalarExpr),
    /// `lt`/`le`/`gt`/`ge`: Int order, or unsigned BV order.
    Cmp(&'static str, ScalarExpr, ScalarExpr),
    /// Extensional array equality (SMT `=` on arrays).
    ArrEq(ArrExpr, ArrExpr),
    And(Vec<ArrPred>),
    Or(Vec<ArrPred>),
    Not(Box<ArrPred>),
    Implies(Box<ArrPred>, Box<ArrPred>),
    Forall(Vec<(String, BindSort)>, Box<ArrPred>),
    Exists(Vec<(String, BindSort)>, Box<ArrPred>),
}

impl ArrPred {
    pub fn bool(v: bool) -> ArrPred {
        ArrPred::Bool(v)
    }
    pub fn eq(a: ScalarExpr, b: ScalarExpr) -> ArrPred {
        ArrPred::Eq(a, b)
    }
    pub fn ne(a: ScalarExpr, b: ScalarExpr) -> ArrPred {
        ArrPred::Not(Box::new(ArrPred::Eq(a, b)))
    }
    pub fn lt(a: ScalarExpr, b: ScalarExpr) -> ArrPred {
        ArrPred::Cmp("lt", a, b)
    }
    pub fn le(a: ScalarExpr, b: ScalarExpr) -> ArrPred {
        ArrPred::Cmp("le", a, b)
    }
    pub fn gt(a: ScalarExpr, b: ScalarExpr) -> ArrPred {
        ArrPred::Cmp("gt", a, b)
    }
    pub fn ge(a: ScalarExpr, b: ScalarExpr) -> ArrPred {
        ArrPred::Cmp("ge", a, b)
    }
    pub fn arr_eq(a: ArrExpr, b: ArrExpr) -> ArrPred {
        ArrPred::ArrEq(a, b)
    }
    pub fn and(parts: Vec<ArrPred>) -> ArrPred {
        ArrPred::And(parts)
    }
    pub fn or(parts: Vec<ArrPred>) -> ArrPred {
        ArrPred::Or(parts)
    }
    pub fn not(p: ArrPred) -> ArrPred {
        ArrPred::Not(Box::new(p))
    }
    pub fn implies(a: ArrPred, b: ArrPred) -> ArrPred {
        ArrPred::Implies(Box::new(a), Box::new(b))
    }
    pub fn forall(binders: Vec<(String, BindSort)>, body: ArrPred) -> ArrPred {
        ArrPred::Forall(binders, Box::new(body))
    }
    pub fn exists(binders: Vec<(String, BindSort)>, body: ArrPred) -> ArrPred {
        ArrPred::Exists(binders, Box::new(body))
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            ArrPred::Bool(_) => Ok(()),
            ArrPred::Eq(a, b) => {
                let (asort, bsort) = (a.sort()?, b.sort()?);
                if asort != bsort {
                    return Err(format!(
                        "array equality operands have sorts {} and {} (named refusal)",
                        asort.name(),
                        bsort.name()
                    ));
                }
                Ok(())
            }
            ArrPred::Cmp(op, a, b) => {
                let (asort, bsort) = (a.sort()?, b.sort()?);
                if asort != bsort {
                    return Err(format!(
                        "array {op} operands have sorts {} and {} (named refusal)",
                        asort.name(),
                        bsort.name()
                    ));
                }
                match asort {
                    ScalarSort::Int | ScalarSort::Bv(_) => Ok(()),
                    ScalarSort::Bool => Err(format!("array {op} on Bool operands (named refusal)")),
                }
            }
            ArrPred::ArrEq(a, b) => {
                let (asort, bsort) = (a.sort()?, b.sort()?);
                if asort != bsort {
                    return Err(format!(
                        "array equality operands have sorts {} and {} (named refusal)",
                        asort.name(),
                        bsort.name()
                    ));
                }
                Ok(())
            }
            ArrPred::And(parts) | ArrPred::Or(parts) => {
                for p in parts {
                    p.validate()?;
                }
                Ok(())
            }
            ArrPred::Not(p) => p.validate(),
            ArrPred::Implies(a, b) => {
                a.validate()?;
                b.validate()
            }
            ArrPred::Forall(binders, body) | ArrPred::Exists(binders, body) => {
                if binders.is_empty() {
                    return Err("array quantifier with no binders (named refusal)".into());
                }
                let mut seen: Vec<&str> = Vec::new();
                for (name, sort) in binders {
                    sort.validate()?;
                    if seen.contains(&name.as_str()) {
                        return Err(format!(
                            "array quantifier binder `{name}` repeated (named refusal)"
                        ));
                    }
                    seen.push(name);
                }
                body.validate()
            }
        }
    }

    fn emit(&self) -> String {
        match self {
            ArrPred::Bool(b) => b.to_string(),
            ArrPred::Eq(a, b) => format!("(= {} {})", a.emit(), b.emit()),
            ArrPred::Cmp(op, a, b) => {
                let head = match (op, a.sort()) {
                    (&"lt", Ok(ScalarSort::Bv(_))) => "bvult",
                    (&"le", Ok(ScalarSort::Bv(_))) => "bvule",
                    (&"gt", Ok(ScalarSort::Bv(_))) => "bvugt",
                    (&"ge", Ok(ScalarSort::Bv(_))) => "bvuge",
                    (&"lt", _) => "<",
                    (&"le", _) => "<=",
                    (&"gt", _) => ">",
                    _ => ">=",
                };
                format!("({head} {} {})", a.emit(), b.emit())
            }
            ArrPred::ArrEq(a, b) => format!("(= {} {})", a.emit(), b.emit()),
            ArrPred::And(parts) => {
                if parts.is_empty() {
                    "true".into()
                } else {
                    format!(
                        "(and {})",
                        parts.iter().map(|p| p.emit()).collect::<Vec<_>>().join(" ")
                    )
                }
            }
            ArrPred::Or(parts) => {
                if parts.is_empty() {
                    "false".into()
                } else {
                    format!(
                        "(or {})",
                        parts.iter().map(|p| p.emit()).collect::<Vec<_>>().join(" ")
                    )
                }
            }
            ArrPred::Not(p) => format!("(not {})", p.emit()),
            ArrPred::Implies(a, b) => {
                format!("(=> {} {})", a.emit(), b.emit())
            }
            ArrPred::Forall(binders, body) => format!(
                "(forall ({}) {})",
                binders
                    .iter()
                    .map(|(n, s)| format!("({} {})", smt_name(n), s.smt()))
                    .collect::<Vec<_>>()
                    .join(" "),
                body.emit()
            ),
            ArrPred::Exists(binders, body) => format!(
                "(exists ({}) {})",
                binders
                    .iter()
                    .map(|(n, s)| format!("({} {})", smt_name(n), s.smt()))
                    .collect::<Vec<_>>()
                    .join(" "),
                body.emit()
            ),
        }
    }

    /// SMT-LIB spelling, validated.
    pub fn to_smt(&self) -> Result<String, String> {
        self.validate()?;
        Ok(self.emit())
    }

    pub fn eval(&self, env: &BTreeMap<String, Value>) -> Result<bool, String> {
        match self {
            ArrPred::Bool(b) => Ok(*b),
            ArrPred::Eq(a, b) => Ok(values_eq(&a.eval(env)?, &b.eval(env)?)),
            ArrPred::Cmp(op, a, b) => {
                let (av, bv) = (a.eval(env)?, b.eval(env)?);
                let ord = match (&av, &bv) {
                    (Value::Int(x), Value::Int(y)) => x.cmp(y),
                    (Value::Bv(x, _), Value::Bv(y, _)) => x.cmp(y),
                    _ => {
                        return Err(
                            "array evaluator: comparison sort mismatch (named refusal)"
                                .into(),
                        )
                    }
                };
                Ok(match *op {
                    "lt" => ord == std::cmp::Ordering::Less,
                    "le" => ord != std::cmp::Ordering::Greater,
                    "gt" => ord == std::cmp::Ordering::Greater,
                    _ => ord != std::cmp::Ordering::Less,
                })
            }
            ArrPred::ArrEq(a, b) => Ok(values_eq(&a.eval(env)?, &b.eval(env)?)),
            ArrPred::And(parts) => {
                for p in parts {
                    if !p.eval(env)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            ArrPred::Or(parts) => {
                for p in parts {
                    if p.eval(env)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            ArrPred::Not(p) => Ok(!p.eval(env)?),
            ArrPred::Implies(a, b) => Ok(!a.eval(env)? || b.eval(env)?),
            ArrPred::Forall(..) | ArrPred::Exists(..) => Err(
                "array evaluator: quantified predicate is solver-only, never sampled (named refusal)"
                    .into(),
            ),
        }
    }

    fn free_vars(
        &self,
        scalars: &mut BTreeMap<String, ScalarSort>,
        arrays: &mut BTreeMap<String, ArrSort>,
        bound: &[String],
    ) -> Result<(), String> {
        match self {
            ArrPred::Bool(_) => Ok(()),
            ArrPred::Eq(a, b) | ArrPred::Cmp(_, a, b) => {
                a.free_vars(scalars, arrays, bound)?;
                b.free_vars(scalars, arrays, bound)
            }
            ArrPred::ArrEq(a, b) => {
                a.free_vars(scalars, arrays, bound)?;
                b.free_vars(scalars, arrays, bound)
            }
            ArrPred::And(parts) | ArrPred::Or(parts) => {
                for p in parts {
                    p.free_vars(scalars, arrays, bound)?;
                }
                Ok(())
            }
            ArrPred::Not(p) => p.free_vars(scalars, arrays, bound),
            ArrPred::Implies(a, b) => {
                a.free_vars(scalars, arrays, bound)?;
                b.free_vars(scalars, arrays, bound)
            }
            ArrPred::Forall(binders, body) | ArrPred::Exists(binders, body) => {
                let mut inner = bound.to_vec();
                for (name, _) in binders {
                    inner.push(name.clone());
                }
                body.free_vars(scalars, arrays, &inner)
            }
        }
    }

    fn uses(&self, u: &mut Uses) {
        match self {
            ArrPred::Bool(_) => {}
            ArrPred::Eq(a, b) | ArrPred::Cmp(_, a, b) => {
                a.uses(u);
                b.uses(u);
            }
            ArrPred::ArrEq(a, b) => {
                a.uses(u);
                b.uses(u);
            }
            ArrPred::And(parts) | ArrPred::Or(parts) => {
                for p in parts {
                    p.uses(u);
                }
            }
            ArrPred::Not(p) => p.uses(u),
            ArrPred::Implies(a, b) => {
                a.uses(u);
                b.uses(u);
            }
            ArrPred::Forall(binders, body) | ArrPred::Exists(binders, body) => {
                u.quantified = true;
                for (_, s) in binders {
                    match s {
                        BindSort::Scalar(s) => u.sort(*s),
                        BindSort::Array(a) => u.arr(a),
                    }
                }
                body.uses(u);
            }
        }
    }
}

/// Verdict of an array discharge.
#[derive(Clone, Debug, PartialEq)]
pub enum ArrVerdict {
    /// Goal holds under the assumptions (negation UNSAT,
    /// pair-required).
    Proven,
    /// Satisfiable: for `prove_arr` a counterexample to the
    /// goal, for `check_arr_sat` a witness. Assignments are
    /// the scalar variables of the model (array-valued
    /// assignments have no portable model spelling).
    Sat(BTreeMap<String, u128>),
    /// No counted verdict: Unknown legs, absent engines, a
    /// single definite leg under pair-required, or (for
    /// `check_arr_sat`) pair-required UNSAT.
    Unknown(String),
}

#[derive(Clone, Debug)]
pub struct ArrReport {
    pub verdict: ArrVerdict,
    /// SMT-LIB logic the query was discharged under.
    pub logic: &'static str,
    /// Assumption predicates as written (named in the
    /// verdict; a proof is modulo exactly these).
    pub assumptions: Vec<String>,
    pub legs: Vec<SolverResult>,
    pub solver: String,
    /// Concrete replay of a SAT model against the asserted
    /// predicates, when the scalar model suffices:
    /// `Some(true)` the model checks out, `Some(false)` it
    /// does not (a solver/model defect, surfaced), `None`
    /// not replayable (needs an array value, or quantified)
    /// or not SAT.
    pub replay: Option<bool>,
}

impl ArrReport {
    pub fn proven(&self) -> bool {
        matches!(self.verdict, ArrVerdict::Proven)
    }
    pub fn summary(&self) -> String {
        let legs: Vec<String> = self
            .legs
            .iter()
            .map(|l| {
                format!(
                    "{}={}{}",
                    l.solver,
                    match &l.verdict {
                        crate::smt::Verdict::Sat(_) => "sat",
                        crate::smt::Verdict::Unsat => "unsat",
                        crate::smt::Verdict::Unknown(_) => "unknown",
                    },
                    if l.cached { "(cached)" } else { "" }
                )
            })
            .collect();
        format!(
            "array {} [{}] legs [{}] assumptions [{}] ({})",
            match &self.verdict {
                ArrVerdict::Proven => "PROVEN".to_string(),
                ArrVerdict::Sat(m) => format!("SAT ({} assignments)", m.len()),
                ArrVerdict::Unknown(why) => format!("UNKNOWN ({why})"),
            },
            self.logic,
            legs.join(", "),
            self.assumptions.join("; "),
            self.solver
        )
    }
}

fn build_query(
    assumptions: &[ArrPred],
    asserts: &[ArrPred],
) -> Result<
    (
        String,
        QueryNeeds,
        &'static str,
        BTreeMap<String, ScalarSort>,
    ),
    String,
> {
    let mut scalars: BTreeMap<String, ScalarSort> = BTreeMap::new();
    let mut arrays: BTreeMap<String, ArrSort> = BTreeMap::new();
    let mut uses = Uses::default();
    for p in assumptions.iter().chain(asserts.iter()) {
        p.validate()?;
        p.free_vars(&mut scalars, &mut arrays, &[])?;
        p.uses(&mut uses);
    }
    for name in scalars.keys() {
        if arrays.contains_key(name) {
            return Err(format!(
                "array variable `{name}` also used as a scalar variable in the same query (named refusal)"
            ));
        }
    }
    let logic = if uses.quantified {
        "ALL"
    } else if uses.bv && uses.int {
        "QF_AUFBVLIA"
    } else if uses.bv {
        "QF_ABV"
    } else if uses.int {
        "QF_ALIA"
    } else {
        "QF_AX"
    };
    let mut text = format!("(set-logic {logic})\n");
    for (name, sort) in &arrays {
        text.push_str(&format!(
            "(declare-const {} {})\n",
            smt_name(name),
            sort.smt()
        ));
    }
    for (name, sort) in &scalars {
        text.push_str(&format!(
            "(declare-const {} {})\n",
            smt_name(name),
            sort.smt()
        ));
    }
    for p in assumptions.iter().chain(asserts.iter()) {
        text.push_str(&format!("(assert {})\n", p.emit()));
    }
    text.push_str("(check-sat)\n(get-model)\n");
    Ok((
        text,
        QueryNeeds {
            lia: uses.int,
            bv: uses.bv,
            quantified: uses.quantified,
            mutual_rec: false,
            datatypes: false,
            fp: false,
            arrays: true,
        },
        logic,
        scalars,
    ))
}

fn discharge(
    cfg: &SolverConfig,
    assumptions: &[ArrPred],
    asserts: &[ArrPred],
    prove: bool,
) -> Result<ArrReport, String> {
    let (text, needs, logic, scalars) = build_query(assumptions, asserts)?;
    let legs = cfg.check_smtlib(&text, needs)?;
    let assumption_names: Vec<String> = assumptions
        .iter()
        .map(|p| p.to_smt().unwrap_or_else(|_| "<invalid>".into()))
        .collect();
    let verdict = match SolverConfig::agreed_verdict(&legs) {
        Some(false) if prove => ArrVerdict::Proven,
        Some(true) => {
            let model = legs
                .iter()
                .find_map(|l| l.model().cloned())
                .unwrap_or_default();
            ArrVerdict::Sat(model)
        }
        Some(false) => ArrVerdict::Unknown(
            "assertions are unsatisfiable under the assumptions (pair-required UNSAT)".into(),
        ),
        None => ArrVerdict::Unknown(
            "no pair-required definite verdict (Unknown/absent/single leg)".into(),
        ),
    };
    let replay = match &verdict {
        ArrVerdict::Sat(model) => {
            let mut env: BTreeMap<String, Value> = BTreeMap::new();
            for (name, sort) in &scalars {
                if let Some(v) = model.get(name) {
                    env.insert(
                        name.clone(),
                        match sort {
                            ScalarSort::Bool => Value::Bool(*v != 0),
                            ScalarSort::Int => Value::Int(*v as i128),
                            ScalarSort::Bv(w) => Value::Bv(*v, *w),
                        },
                    );
                }
            }
            let mut ok = true;
            let mut replayable = true;
            for p in assumptions.iter().chain(asserts.iter()) {
                match p.eval(&env) {
                    Ok(true) => {}
                    Ok(false) => {
                        ok = false;
                        break;
                    }
                    Err(_) => {
                        replayable = false;
                        break;
                    }
                }
            }
            if replayable {
                Some(ok)
            } else {
                None
            }
        }
        _ => None,
    };
    Ok(ArrReport {
        verdict,
        logic,
        assumptions: assumption_names,
        legs,
        solver: cfg.describe(),
        replay,
    })
}

/// Prove `goal` under `assumptions`, pair-required, default
/// solver configuration (environment-selected engines).
pub fn prove_arr(assumptions: &[ArrPred], goal: &ArrPred) -> Result<ArrReport, String> {
    let cfg = SolverConfig::from_env()?;
    prove_arr_with(&cfg, assumptions, goal)
}

/// Prove `goal` under `assumptions` with an explicit solver
/// configuration. The negation is discharged; `Proven`
/// requires pair-required UNSAT. A SAT verdict is a
/// counterexample (scalar assignments, replay-checked when
/// the scalar model suffices).
pub fn prove_arr_with(
    cfg: &SolverConfig,
    assumptions: &[ArrPred],
    goal: &ArrPred,
) -> Result<ArrReport, String> {
    discharge(cfg, assumptions, &[ArrPred::not(goal.clone())], true)
}

/// Check satisfiability of `asserts` under `assumptions`,
/// pair-required. UNSAT is reported as `Unknown` with the
/// reason named; SAT carries the witness model.
pub fn check_arr_sat(assumptions: &[ArrPred], asserts: &[ArrPred]) -> Result<ArrReport, String> {
    let cfg = SolverConfig::from_env()?;
    check_arr_sat_with(&cfg, assumptions, asserts)
}

pub fn check_arr_sat_with(
    cfg: &SolverConfig,
    assumptions: &[ArrPred],
    asserts: &[ArrPred],
) -> Result<ArrReport, String> {
    discharge(cfg, assumptions, asserts, false)
}
