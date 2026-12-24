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
            Sort::Bv(x) if x < w => Expr::SExt(Box::new(self), w),
            s => panic!("sext from {s:?} to {w}"),
        }
    }
    pub fn zext(self, w: u32) -> Expr {
        match self.sort() {
            Sort::Bv(x) if x == w => self,
            Sort::Bv(x) if x < w => Expr::ZExt(Box::new(self), w),
            s => panic!("zext from {s:?} to {w}"),
        }
    }
    /// Rename variables through `f` (used for cycle unrolling).
    pub fn rename(&self, f: &dyn Fn(&str) -> String) -> Expr {
        match self {
            Expr::Var(n, s) => Expr::Var(f(n), *s),
            Expr::Bool(_) | Expr::Bv(..) => self.clone(),
            Expr::Not(a) => Expr::Not(Box::new(a.rename(f))),
            Expr::And(v) => Expr::And(v.iter().map(|e| e.rename(f)).collect()),
            Expr::Or(v) => Expr::Or(v.iter().map(|e| e.rename(f)).collect()),
            Expr::Implies(a, b) => {
                Expr::Implies(Box::new(a.rename(f)), Box::new(b.rename(f)))
            }
            Expr::Eq(a, b) => Expr::Eq(Box::new(a.rename(f)), Box::new(b.rename(f))),
            Expr::Ite(c, a, b) => Expr::Ite(
                Box::new(c.rename(f)),
                Box::new(a.rename(f)),
                Box::new(b.rename(f)),
            ),
            Expr::BvBin(op, a, b) => {
                Expr::BvBin(op, Box::new(a.rename(f)), Box::new(b.rename(f)))
            }
            Expr::BvCmp(op, a, b) => {
                Expr::BvCmp(op, Box::new(a.rename(f)), Box::new(b.rename(f)))
            }
            Expr::BvNot(a) => Expr::BvNot(Box::new(a.rename(f))),
            Expr::BvNeg(a) => Expr::BvNeg(Box::new(a.rename(f))),
            Expr::ZExt(a, w) => Expr::ZExt(Box::new(a.rename(f)), *w),
            Expr::SExt(a, w) => Expr::SExt(Box::new(a.rename(f)), *w),
            Expr::Extract(a, hi, lo) => Expr::Extract(Box::new(a.rename(f)), *hi, *lo),
            Expr::Concat(a, b) => {
                Expr::Concat(Box::new(a.rename(f)), Box::new(b.rename(f)))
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
            Expr::Extract(a, hi, lo) => {
                Expr::Extract(Box::new(a.subst(map)), *hi, *lo)
            }
            Expr::Concat(a, b) => {
                Expr::Concat(Box::new(a.subst(map)), Box::new(b.subst(map)))
            }
        }
    }
    pub fn free_vars(&self, out: &mut BTreeMap<String, Sort>) {
        match self {
            Expr::Var(n, s) => {
                out.insert(n.clone(), *s);
            }
            Expr::Bool(_) | Expr::Bv(..) => {}
            Expr::Not(a) | Expr::BvNot(a) | Expr::BvNeg(a) | Expr::ZExt(a, _) | Expr::SExt(a, _) => {
                a.free_vars(out)
            }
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
                out.push_str(&format!("{}", *v as i128));
            }
            Expr::Bv(v, w) => {
                let masked = if *w >= 128 { *v } else { v & ((1u128 << w) - 1) };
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
        && !n.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
    {
        n.to_string()
    } else {
        format!("|{n}|")
    }
}

/// One solver query: declarations are derived from the free
/// variables of the assertions.
#[derive(Clone, Debug, Default)]
pub struct Query {
    pub asserts: Vec<Expr>,
}

impl Query {
    pub fn new() -> Query {
        Query::default()
    }
    pub fn assert(&mut self, e: Expr) {
        assert_eq!(e.sort(), Sort::Bool);
        self.asserts.push(e);
    }
    pub fn to_smtlib(&self) -> String {
        let mut vars = BTreeMap::new();
        for a in &self.asserts {
            a.free_vars(&mut vars);
        }
        // Logic from every subterm sort, not only free
        // variables: a sliced query can carry BV literals
        // (e.g. (= (_ bv0 64) (_ bv0 64))) with no BV free
        // variable, and QF_LIA then rejects the query.
        fn scan(e: &Expr, has_int: &mut bool, has_bv: &mut bool) {
            match e.sort() {
                Sort::Int => *has_int = true,
                Sort::Bv(_) => *has_bv = true,
                Sort::Bool => {}
            }
            match e {
                Expr::Not(x)
                | Expr::BvNot(x)
                | Expr::BvNeg(x)
                | Expr::ZExt(x, _)
                | Expr::SExt(x, _)
                | Expr::Extract(x, _, _) => scan(x, has_int, has_bv),
                Expr::And(xs) | Expr::Or(xs) => {
                    for x in xs {
                        scan(x, has_int, has_bv);
                    }
                }
                Expr::Implies(x, y)
                | Expr::Eq(x, y)
                | Expr::BvBin(_, x, y)
                | Expr::BvCmp(_, x, y)
                | Expr::Concat(x, y) => {
                    scan(x, has_int, has_bv);
                    scan(y, has_int, has_bv);
                }
                Expr::Ite(c, x, y) => {
                    scan(c, has_int, has_bv);
                    scan(x, has_int, has_bv);
                    scan(y, has_int, has_bv);
                }
                Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => {}
            }
        }
        let (mut has_int, mut has_bv) = (false, false);
        for a in &self.asserts {
            scan(a, &mut has_int, &mut has_bv);
        }
        // Batch occupancy is Int-sorted (count-like state) while
        // payload/width state stays BV; mixed queries need the
        // combined logic (both solvers accept it).
        let logic = match (has_int, has_bv) {
            (true, true) => "QF_AUFBVLIA",
            (true, false) => "QF_LIA",
            _ => "QF_BV",
        };
        let mut s = format!("(set-logic {logic})\n");
        for (name, sort) in &vars {
            match sort {
                Sort::Bool => {
                    s.push_str(&format!("(declare-const {} Bool)\n", smt_name(name)))
                }
                Sort::Bv(w) => {
                    s.push_str(&format!(
                        "(declare-const {} (_ BitVec {w}))\n",
                        smt_name(name)
                    ))
                }
                Sort::Int => {
                    s.push_str(&format!("(declare-const {} Int)\n", smt_name(name)))
                }
            }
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
        if self.name != "z3" {
            return Err(format!(
                "{}: not available in the WHAT browser seed \
                 (single-solver z3 via env.smt_eval; no {} engine) \
                 -- named refusal, not a verdict",
                self.name, self.name
            ));
        }
        let input = q.to_smtlib();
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
        // smt_eval user in this guest (see host_smt_eval).
        let script = match input.split_once('\n') {
            Some((logic, rest)) => format!(
                "(reset)\n{logic}\n(set-option :timeout {})\n{rest}",
                timeout_secs * 1000
            ),
            None => format!("(reset)\n{input}"),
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
    let results = cfg
        .check(q)
        .unwrap_or_else(|e| panic!("{e}"));
    let mut it = results.into_iter();
    let first = it.next().expect("at least one configured engine");
    let second = it.next().unwrap_or_else(|| SolverResult {
        solver: "none (single-engine policy)".into(),
        verdict: Verdict::Unknown(
            "single-engine agreement policy: no second engine configured (explicit user configuration, not a pair verdict)"
                .into(),
        ),
        elapsed: Duration::ZERO,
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
            // value is toks[..j] tail: either single atom or
            // ( _ bvN W )
            if j >= 5 && toks[j - 4] == "(" && toks[j - 3] == "_" {
                if let Some(v) = toks[j - 2].strip_prefix("bv") {
                    if let Ok(n) = v.parse::<u128>() {
                        out.insert(name, n);
                    }
                }
            } else if j >= 1 {
                let v = &toks[j - 1];
                let parsed = match v.as_str() {
                    "true" => Some(1),
                    "false" => Some(0),
                    _ => parse_bv_atom(v).or_else(|| {
                        v.parse::<i128>().ok().map(|n| n as u128)
                    }),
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
