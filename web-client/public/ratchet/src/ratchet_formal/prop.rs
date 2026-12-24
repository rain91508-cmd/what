//! SVA-style property surface: AST, concrete evaluator over
//! simulation traces, and monitor compilation to SMT bad-state
//! expressions over an unrolled transition system.
//!
//! Surface (function combinators over leaf comparisons, parsed
//! from attribute tokens or built programmatically):
//!   leaf comparisons: `count > 0`, `pop_accepted`, `!reset`
//!   boolean: `&&`, `||`, `!`
//!   temporal: `next(p)`, `delay(n, p)`, `delay_range(m, n, p)`,
//!     `eventually(n, p)`, `until(a, b, n)`
//!   implication: `overlap(a, b)` (|->), `nonoverlap(a, b)` (|=>)
//!   `disable_if(c, p)`, `always(p)` (bounded by the trace /
//!     unroll depth)
//! Refused loudly: unbounded ranges, goto/non-consecutive
//! repetition, true liveness — there is no spelling for them,
//! and unknown combinators are parse errors, never dropped.
//!
//! Leaves are census-validated when a property is bound to a
//! transition system (and at macro time by the attribute
//! expanders in ratchet-derive): an unknown leaf is a hard
//! error naming the leaf.

use crate::smt::Expr;
use crate::ts::TransitionSystem;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq)]
pub enum Prop {
    /// Leaf comparison: leaf <op> const, op in ==,!=,<,<=,>,>=;
    /// bare leaf is `leaf != 0`, `!leaf` is `leaf == 0`.
    Leaf { name: String, op: &'static str, value: i128 },
    Not(Box<Prop>),
    And(Vec<Prop>),
    Or(Vec<Prop>),
    Next(Box<Prop>),
    Delay(u32, Box<Prop>),
    DelayRange(u32, u32, Box<Prop>),
    Eventually(u32, Box<Prop>),
    Until(Box<Prop>, Box<Prop>, u32),
    /// a |-> b : a at t implies b at t.
    Overlap(Box<Prop>, Box<Prop>),
    /// a |=> b : a at t implies b at t+1.
    NonOverlap(Box<Prop>, Box<Prop>),
    DisableIf(Box<Prop>, Box<Prop>),
    Always(Box<Prop>),
    /// $past(p): p at the previous cycle. Attempt cycles in
    /// BMC/monitor compilation must start at >= 1 when present.
    Past(Box<Prop>),
}

impl Prop {
    pub fn leaf(name: &str) -> Prop {
        Prop::Leaf {
            name: name.into(),
            op: "!=",
            value: 0,
        }
    }
    pub fn cmp(name: &str, op: &'static str, value: i128) -> Prop {
        Prop::Leaf {
            name: name.into(),
            op,
            value,
        }
    }
    pub fn leaves(&self, out: &mut BTreeSet<String>) {
        match self {
            Prop::Leaf { name, .. } => {
                out.insert(name.clone());
            }
            Prop::Not(p)
            | Prop::Next(p)
            | Prop::Delay(_, p)
            | Prop::DelayRange(_, _, p)
            | Prop::Eventually(_, p)
            | Prop::Always(p)
            | Prop::Past(p) => p.leaves(out),
            Prop::And(v) | Prop::Or(v) => v.iter().for_each(|p| p.leaves(out)),
            Prop::Until(a, b, _)
            | Prop::Overlap(a, b)
            | Prop::NonOverlap(a, b)
            | Prop::DisableIf(a, b) => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }
    /// Decision window: cycles beyond the attempt cycle the
    /// property may inspect. `always` is unbounded (None).
    pub fn window(&self) -> Option<u32> {
        match self {
            Prop::Leaf { .. } => Some(0),
            Prop::Not(p) => p.window(),
            Prop::And(v) | Prop::Or(v) => {
                let mut m = 0;
                for p in v {
                    m = m.max(p.window()?);
                }
                Some(m)
            }
            Prop::Next(p) => p.window().map(|w| w + 1),
            Prop::Delay(n, p) => p.window().map(|w| w + n),
            Prop::DelayRange(_, n, p) => p.window().map(|w| w + n),
            Prop::Eventually(n, p) => p.window().map(|w| w + n),
            Prop::Until(a, b, n) => Some(a.window()?.max(b.window()?) + n),
            Prop::Overlap(a, b) => Some(a.window()?.max(b.window()?)),
            Prop::NonOverlap(a, b) => Some(a.window()?.max(b.window()? + 1)),
            Prop::DisableIf(c, p) => Some(c.window()?.max(p.window()?)),
            Prop::Always(_) => None,
            Prop::Past(p) => p.window(),
        }
    }

    /// Concrete evaluation at cycle `t` over trace rows (leaf
    /// values per cycle). None = undecided within the trace
    /// (attempt still in flight at trace end; never a pass).
    pub fn eval(&self, rows: &[BTreeMap<String, u128>], t: usize) -> Option<bool> {
        match self {
            Prop::Leaf { name, op, value } => {
                let row = rows.get(t)?;
                let v = *row.get(name)? as i128;
                Some(match *op {
                    "==" => v == *value,
                    "!=" => v != *value,
                    "<" => v < *value,
                    "<=" => v <= *value,
                    ">" => v > *value,
                    ">=" => v >= *value,
                    _ => unreachable!(),
                })
            }
            Prop::Not(p) => p.eval(rows, t).map(|b| !b),
            Prop::And(v) => {
                let mut undecided = false;
                for p in v {
                    match p.eval(rows, t) {
                        Some(false) => return Some(false),
                        None => undecided = true,
                        Some(true) => {}
                    }
                }
                if undecided {
                    None
                } else {
                    Some(true)
                }
            }
            Prop::Or(v) => {
                let mut undecided = false;
                for p in v {
                    match p.eval(rows, t) {
                        Some(true) => return Some(true),
                        None => undecided = true,
                        Some(false) => {}
                    }
                }
                if undecided {
                    None
                } else {
                    Some(false)
                }
            }
            Prop::Next(p) => p.eval(rows, t + 1),
            Prop::Delay(n, p) => p.eval(rows, t + *n as usize),
            Prop::DelayRange(m, n, p) => {
                let mut undecided = false;
                for k in *m..=*n {
                    match p.eval(rows, t + k as usize) {
                        Some(true) => return Some(true),
                        None => undecided = true,
                        Some(false) => {}
                    }
                }
                if undecided {
                    None
                } else {
                    Some(false)
                }
            }
            Prop::Eventually(n, p) => {
                Prop::DelayRange(0, *n, p.clone()).eval(rows, t)
            }
            Prop::Until(a, b, n) => {
                for k in 0..=*n {
                    match b.eval(rows, t + k as usize) {
                        Some(true) => return Some(true),
                        None => return None,
                        Some(false) => match a.eval(rows, t + k as usize) {
                            Some(true) => {}
                            Some(false) => return Some(false),
                            None => return None,
                        },
                    }
                }
                Some(false)
            }
            Prop::Overlap(a, b) => match a.eval(rows, t) {
                Some(false) => Some(true),
                Some(true) => b.eval(rows, t),
                None => None,
            },
            Prop::NonOverlap(a, b) => match a.eval(rows, t) {
                Some(false) => Some(true),
                Some(true) => b.eval(rows, t + 1),
                None => None,
            },
            Prop::DisableIf(c, p) => match c.eval(rows, t) {
                Some(true) => Some(true), // aborted attempt
                Some(false) => p.eval(rows, t),
                None => None,
            },
            Prop::Past(p) => {
                if t == 0 {
                    None
                } else {
                    p.eval(rows, t - 1)
                }
            }
            Prop::Always(p) => {
                let mut undecided = false;
                for tt in t..rows.len() {
                    match p.eval(rows, tt) {
                        Some(false) => return Some(false),
                        None => undecided = true,
                        Some(true) => {}
                    }
                }
                if undecided {
                    None
                } else {
                    Some(true)
                }
            }
        }
    }

    /// Evaluate over a whole trace: first violating attempt
    /// cycle, if any. Attempts whose window runs past the trace
    /// end are undecided, not passes (reported separately by
    /// `undecided_attempts`).
    pub fn check_trace(&self, rows: &[BTreeMap<String, u128>]) -> Option<usize> {
        for t in 0..rows.len() {
            if self.eval(rows, t) == Some(false) {
                return Some(t);
            }
        }
        None
    }
    pub fn undecided_attempts(&self, rows: &[BTreeMap<String, u128>]) -> usize {
        (0..rows.len())
            .filter(|&t| self.eval(rows, t).is_none())
            .count()
    }

    /// Census validation against a transition system's leaves.
    pub fn validate(&self, ts: &TransitionSystem) -> Result<(), String> {
        let mut leaves = BTreeSet::new();
        self.leaves(&mut leaves);
        for leaf in leaves {
            if !ts.leaves.contains_key(&leaf) {
                return Err(format!(
                    "property leaf `{leaf}` is not in the census of {} (leaves: {})",
                    ts.name,
                    ts.leaves.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        Ok(())
    }

    /// Monitor compilation: boolean SMT expression meaning
    /// "property holds for the attempt starting at cycle t",
    /// over the unrolled transition system. `always` compiles
    /// to the conjunction over attempts t..depth-window.
    pub fn compile_at(
        &self,
        ts: &TransitionSystem,
        t: usize,
        depth: usize,
    ) -> Result<Expr, String> {
        self.validate(ts)?;
        self.compile_inner(ts, t, depth)
    }

    fn compile_inner(
        &self,
        ts: &TransitionSystem,
        t: usize,
        depth: usize,
    ) -> Result<Expr, String> {
        let leaf_expr = |name: &str, op: &str, value: i128, tt: usize| -> Expr {
            let e = ts.at_cycle(&ts.leaves[name], tt);
            match e.sort() {
                crate::smt::Sort::Bool => {
                    // Bool leaf as 0/1 compared against value:
                    // a bare leaf compiles from leaf != 0, and
                    // its negation from leaf == 0.
                    match (op, value) {
                        ("==", 0) | ("!=", 1) | ("<", 1) | ("<=", 0) => e.not(),
                        ("==", 1) | ("!=", 0) | (">", 0) | (">=", 1) => e,
                        ("!=", _) | ("<=", _) if value > 1 => Expr::Bool(true),
                        (">=", 0) => Expr::Bool(true),
                        ("<", _) if value > 1 => Expr::Bool(true),
                        _ => Expr::Bool(false),
                    }
                }
                crate::smt::Sort::Int => {
                    let c = Expr::int(value);
                    match op {
                        "==" => Expr::eq(e, c),
                        "!=" => Expr::eq(e, c).not(),
                        "<" => Expr::ult(e, c),
                        "<=" => Expr::ule(e, c),
                        ">" => Expr::ugt(e, c),
                        ">=" => Expr::uge(e, c),
                        _ => unreachable!(),
                    }
                }
                crate::smt::Sort::Bv(w) => {
                    let c = Expr::bv(value as u128, w);
                    match op {
                        "==" => Expr::eq(e, c),
                        "!=" => Expr::eq(e, c).not(),
                        "<" => Expr::ult(e, c),
                        "<=" => Expr::ule(e, c),
                        ">" => Expr::ugt(e, c),
                        ">=" => Expr::uge(e, c),
                        _ => unreachable!(),
                    }
                }
            }
        };
        Ok(match self {
            Prop::Leaf { name, op, value } => leaf_expr(name, op, *value, t),
            Prop::Not(p) => p.compile_inner(ts, t, depth)?.not(),
            Prop::And(v) => Expr::and(
                v.iter()
                    .map(|p| p.compile_inner(ts, t, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Or(v) => Expr::or(
                v.iter()
                    .map(|p| p.compile_inner(ts, t, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Next(p) => p.compile_inner(ts, t + 1, depth)?,
            Prop::Delay(n, p) => p.compile_inner(ts, t + *n as usize, depth)?,
            Prop::DelayRange(m, n, p) => Expr::or(
                (*m..=*n)
                    .map(|k| p.compile_inner(ts, t + k as usize, depth))
                    .collect::<Result<_, _>>()?,
            ),
            Prop::Eventually(n, p) => {
                Prop::DelayRange(0, *n, p.clone()).compile_inner(ts, t, depth)?
            }
            Prop::Until(a, b, n) => {
                // exists k<=n: b@t+k and a on [t, t+k)
                let mut terms = Vec::new();
                for k in 0..=*n {
                    let mut conj = vec![b.compile_inner(ts, t + k as usize, depth)?];
                    for j in 0..k {
                        conj.push(a.compile_inner(ts, t + j as usize, depth)?);
                    }
                    terms.push(Expr::and(conj));
                }
                Expr::or(terms)
            }
            Prop::Overlap(a, b) => Expr::implies(
                a.compile_inner(ts, t, depth)?,
                b.compile_inner(ts, t, depth)?,
            ),
            Prop::NonOverlap(a, b) => Expr::implies(
                a.compile_inner(ts, t, depth)?,
                b.compile_inner(ts, t + 1, depth)?,
            ),
            Prop::DisableIf(c, p) => Expr::or(vec![
                c.compile_inner(ts, t, depth)?,
                p.compile_inner(ts, t, depth)?,
            ]),
            Prop::Past(p) => {
                if t == 0 {
                    return Err("$past at attempt cycle 0 has no history".into());
                }
                p.compile_inner(ts, t - 1, depth)?
            }
            Prop::Always(p) => {
                let w = p.window().unwrap_or(0) as usize;
                if depth <= w {
                    return Err("always: unroll depth within property window".into());
                }
                Expr::and(
                    (t..depth - w)
                        .map(|tt| p.compile_inner(ts, tt, depth))
                        .collect::<Result<_, _>>()?,
                )
            }
        })
    }
}

/// Parse a property from a syn expression (attribute tokens).
pub fn parse_prop(e: &syn::Expr) -> Result<Prop, String> {
    match e {
        syn::Expr::Paren(p) => parse_prop(&p.expr),
        syn::Expr::Group(g) => parse_prop(&g.expr),
        syn::Expr::Path(p) => {
            let id = p.path.segments.last().unwrap().ident.to_string();
            Ok(Prop::leaf(&id))
        }
        syn::Expr::Field(f) => {
            // self.count / count.valid style leaf names: join path
            fn path_of(e: &syn::Expr) -> Option<String> {
                match e {
                    syn::Expr::Path(p) => {
                        Some(p.path.segments.last().unwrap().ident.to_string())
                    }
                    syn::Expr::Field(f) => {
                        let base = path_of(&f.base)?;
                        if let syn::Member::Named(id) = &f.member {
                            Some(format!("{base}.{}", id))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            let name = path_of(e).ok_or("leaf path form")?;
            let name = name.strip_prefix("self.").unwrap_or(&name).to_string();
            Ok(Prop::leaf(&name))
        }
        syn::Expr::Unary(u) => {
            let inner = parse_prop(&u.expr)?;
            match u.op {
                syn::UnOp::Not(_) => Ok(Prop::Not(Box::new(inner))),
                _ => Err("unary op in property".into()),
            }
        }
        syn::Expr::Binary(b) => {
            use syn::BinOp::*;
            match b.op {
                And(_) => Ok(Prop::And(vec![parse_prop(&b.left)?, parse_prop(&b.right)?])),
                Or(_) => Ok(Prop::Or(vec![parse_prop(&b.left)?, parse_prop(&b.right)?])),
                Eq(_) | Ne(_) | Lt(_) | Le(_) | Gt(_) | Ge(_) => {
                    let op = match b.op {
                        Eq(_) => "==",
                        Ne(_) => "!=",
                        Lt(_) => "<",
                        Le(_) => "<=",
                        Gt(_) => ">",
                        _ => ">=",
                    };
                    let leaf = parse_prop(&b.left)?;
                    let name = match leaf {
                        Prop::Leaf { name, .. } => name,
                        _ => return Err("comparison LHS must be a leaf".into()),
                    };
                    let value = const_int(&b.right)?;
                    Ok(Prop::cmp(&name, op, value))
                }
                other => Err("binary op in property".to_string()),
            }
        }
        syn::Expr::Call(c) => {
            let fname = match &*c.func {
                syn::Expr::Path(p) => {
                    p.path.segments.last().unwrap().ident.to_string()
                }
                _ => return Err("property combinator form".into()),
            };
            let args: Vec<&syn::Expr> = c.args.iter().collect();
            let prop_arg = |i: usize| -> Result<Box<Prop>, String> {
                Ok(Box::new(parse_prop(
                    args.get(i).ok_or("combinator arity")?,
                )?))
            };
            let int_arg = |i: usize| -> Result<u32, String> {
                Ok(const_int(args.get(i).ok_or("combinator arity")?)? as u32)
            };
            match fname.as_str() {
                "next" => Ok(Prop::Next(prop_arg(0)?)),
                "delay" => Ok(Prop::Delay(int_arg(0)?, prop_arg(1)?)),
                "delay_range" => {
                    Ok(Prop::DelayRange(int_arg(0)?, int_arg(1)?, prop_arg(2)?))
                }
                "eventually" => Ok(Prop::Eventually(int_arg(0)?, prop_arg(1)?)),
                "until" => Ok(Prop::Until(prop_arg(0)?, prop_arg(1)?, int_arg(2)?)),
                "overlap" => Ok(Prop::Overlap(prop_arg(0)?, prop_arg(1)?)),
                "nonoverlap" => Ok(Prop::NonOverlap(prop_arg(0)?, prop_arg(1)?)),
                "disable_if" => Ok(Prop::DisableIf(prop_arg(0)?, prop_arg(1)?)),
                "always" => Ok(Prop::Always(prop_arg(0)?)),
                other => Err(format!(
                    "unknown property combinator `{other}` (refused, never dropped)"
                )),
            }
        }
        other => Err(format!(
            "property form outside surface: {}",
            quote::ToTokens::to_token_stream(other)
        )),
    }
}

fn const_int(e: &syn::Expr) -> Result<i128, String> {
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => i.base10_parse::<i128>().map_err(|e| e.to_string()),
            syn::Lit::Bool(b) => Ok(b.value as i128),
            _ => Err("const form in property".into()),
        },
        syn::Expr::Unary(u) => Ok(-const_int(&u.expr)?),
        syn::Expr::Paren(p) => const_int(&p.expr),
        _ => Err("expected constant in property".into()),
    }
}

/// `#[invariant(<prop>)]`
pub fn parse_prop_attr(a: &syn::Attribute) -> Result<Prop, String> {
    let expr: syn::Expr = a
        .parse_args()
        .map_err(|e| format!("invariant attribute: {e}"))?;
    parse_prop(&expr)
}

/// `#[assert_prop(name, <prop>)]` — also accepts an
/// `events(a, b)` declaration between name and property,
/// naming interface-event leaves for census purposes.
pub fn parse_named_prop_attr(a: &syn::Attribute) -> Result<(String, Prop), String> {
    let args: syn::punctuated::Punctuated<syn::Expr, syn::Token![,]> = a
        .parse_args_with(syn::punctuated::Punctuated::parse_terminated)
        .map_err(|e| format!("property attribute: {e}"))?;
    let args: Vec<syn::Expr> = args.into_iter().collect();
    if args.len() < 2 {
        return Err("property attribute needs (name, property)".into());
    }
    let name = match &args[0] {
        syn::Expr::Path(p) => p.path.segments.last().unwrap().ident.to_string(),
        _ => return Err("property name must be an identifier".into()),
    };
    let prop = parse_prop(args.last().unwrap())?;
    Ok((name, prop))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropKind {
    Assert,
    Assume,
    Cover,
}

/// One named property from the `sva!` surface (or built
/// programmatically through the combinator API).
#[derive(Clone, Debug)]
pub struct NamedProp {
    pub kind: PropKind,
    pub name: Option<String>,
    pub prop: Prop,
}
