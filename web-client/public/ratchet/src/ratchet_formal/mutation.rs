//! Formal mutation score (2026-12-28): property-quality
//! signoff by single-point design mutation.
//! `MutationOptions::order` (default 1) widens generation
//! to higher-order mutants: combinations of that many
//! first-order mutations at distinct design sites,
//! discharged and classified exactly like first-order
//! mutants (a higher-order mutant that survives where
//! its constituents are killed is interaction the
//! properties miss; one killed only in combination is
//! the dual).
//!
//! The design (a transition system) is mutated one point at
//! a time -- operator replacement, operand swap, constant
//! perturbation, condition negation, negation/operand
//! removal, variable stuck-at-zero, whole-site stuck-at --
//! over the init, step, next-state, and output expressions.
//! Legality constraints, leaves, and obligations are not
//! mutated: constraints are the environment, leaves are the
//! observation definitions the properties speak about, and
//! obligations are kill criteria, not design. Each mutant is
//! discharged by bounded search for an assertion violation
//! (pair-required, modulo the block's assume/restrict
//! statements): SAT kills the mutant, UNSAT means it
//! survived within the bound. Survivors are then classified
//! by a bounded equivalence miter against the original
//! (shared inputs, leaves/outputs/state compared): a
//! survivor with no observable divergence within the bound
//! is equivalent-within-bound and leaves the adjusted-score
//! denominator; a survivor that does diverge is observable
//! property weakness. The baseline must not already violate
//! an assertion within the bound -- kill attribution is
//! meaningless then, so that refuses by name. Scores are
//! bounded verdicts, never unbounded mutation adequacy.

use crate::prop::{NamedProp, Prop, PropKind};
use crate::smt::{Expr, Query, SolverResult, Sort};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::TransitionSystem;
use crate::vacuity::{history_need, unwrap_always};
use std::collections::{BTreeMap, BTreeSet};

/// One single-point mutation operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MutationKind {
    /// Whole site expression replaced by zero.
    StuckAtZero,
    /// Whole site expression replaced by one.
    StuckAtOne,
    /// One variable occurrence replaced by zero.
    VariableStuckAtZero,
    /// Binary/boolean operator replaced (add->sub,
    /// and->or, ult->uge, ...).
    OperatorReplacement,
    /// Operands of a non-commutative operator swapped
    /// (sub, shift, comparison, implication, ite branches,
    /// equal-width concat).
    OperandSwap,
    /// One constant incremented (modulo its width).
    ConstantPerturbation,
    /// An ite condition or an equality negated.
    NegateCondition,
    /// A `not` / bitwise-not / negation removed.
    RemoveNegation,
    /// One conjunct/disjunct dropped, or an ite replaced
    /// by one branch.
    DropOperand,
}

impl MutationKind {
    pub fn name(self) -> &'static str {
        match self {
            MutationKind::StuckAtZero => "stuck-at-zero",
            MutationKind::StuckAtOne => "stuck-at-one",
            MutationKind::VariableStuckAtZero => "variable-stuck-at-zero",
            MutationKind::OperatorReplacement => "operator-replacement",
            MutationKind::OperandSwap => "operand-swap",
            MutationKind::ConstantPerturbation => "constant-perturbation",
            MutationKind::NegateCondition => "negate-condition",
            MutationKind::RemoveNegation => "remove-negation",
            MutationKind::DropOperand => "drop-operand",
        }
    }
    pub fn all() -> Vec<MutationKind> {
        vec![
            MutationKind::StuckAtZero,
            MutationKind::StuckAtOne,
            MutationKind::VariableStuckAtZero,
            MutationKind::OperatorReplacement,
            MutationKind::OperandSwap,
            MutationKind::ConstantPerturbation,
            MutationKind::NegateCondition,
            MutationKind::RemoveNegation,
            MutationKind::DropOperand,
        ]
    }
}

/// Which design expressions are mutation sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MutationSiteKind {
    Init,
    Step,
    NextState,
    Output,
}

impl MutationSiteKind {
    pub fn name(self) -> &'static str {
        match self {
            MutationSiteKind::Init => "init",
            MutationSiteKind::Step => "step",
            MutationSiteKind::NextState => "next",
            MutationSiteKind::Output => "output",
        }
    }
}

/// Mutation generation + discharge options. Empty `kinds` /
/// `sites` means all of them.
#[derive(Clone, Debug)]
pub struct MutationOptions {
    /// Cap on mutants discharged, in deterministic
    /// generation order; the report names the generated
    /// total and whether the cap truncated it. None = all.
    pub max_mutants: Option<usize>,
    pub kinds: Vec<MutationKind>,
    pub sites: Vec<MutationSiteKind>,
    /// Encoder obligations as additional kill criteria
    /// (named `obligation:<class>`), on top of the named
    /// assertions. Default off: the score then measures
    /// exactly the user's properties.
    pub include_obligations: bool,
    /// Classify survivors by bounded equivalence miter
    /// (equivalent-within-bound leaves the adjusted-score
    /// denominator). Default on.
    pub classify_survivors: bool,
    /// Mutant order: 1 (default) is the classic
    /// single-point mutant; 2 or 3 generates combinations
    /// of that many first-order mutations at distinct
    /// sites (same-site combinations are excluded -- two
    /// rewrites of one expression do not compose
    /// unambiguously). Kind/site filters apply to the
    /// constituents. Campaigns refuse values outside
    /// 1..=3 by name (the combination census grows
    /// combinatorially); generation clamps to that range.
    /// Pair with `max_mutants`: generation counts the
    /// full census but only constructs up to the cap.
    pub order: usize,
}

impl Default for MutationOptions {
    fn default() -> Self {
        MutationOptions {
            max_mutants: None,
            kinds: Vec::new(),
            sites: Vec::new(),
            include_obligations: false,
            classify_survivors: true,
            order: 1,
        }
    }
}

/// One generated mutant: the mutated transition system plus
/// its stable identity. Ids are
/// `<site>:<name>:<path>:<kind>:<detail>` with the expression path
/// dot-joined child indices (`root` for the whole site).
#[derive(Clone, Debug)]
pub struct Mutant {
    pub id: String,
    /// First constituent's kind (the only one at order 1).
    pub kind: MutationKind,
    /// First constituent's site.
    pub site: MutationSiteKind,
    pub site_name: String,
    pub description: String,
    /// Number of combined first-order mutations.
    pub order: usize,
    /// Constituent first-order mutant ids, in generation
    /// order (the mutant's own id at order 1).
    pub constituents: Vec<String>,
    pub ts: TransitionSystem,
}

fn zero_of(sort: Sort) -> Option<Expr> {
    match sort {
        Sort::Bool => Some(Expr::Bool(false)),
        Sort::Bv(w) => Some(Expr::bv(0, w)),
        Sort::Int => Some(Expr::int(0)),
        Sort::Data(_) => None,
    }
}

fn one_of(sort: Sort) -> Option<Expr> {
    match sort {
        Sort::Bool => Some(Expr::Bool(true)),
        Sort::Bv(w) => Some(Expr::bv(1, w)),
        Sort::Int => Some(Expr::int(1)),
        Sort::Data(_) => None,
    }
}

fn children(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => Vec::new(),
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, ..) => vec![a.as_ref()],
        Expr::And(v) | Expr::Or(v) => v.iter().collect(),
        Expr::Implies(a, b)
        | Expr::Eq(a, b)
        | Expr::BvBin(_, a, b)
        | Expr::BvCmp(_, a, b)
        | Expr::Concat(a, b) => vec![a.as_ref(), b.as_ref()],
        Expr::Ite(c, a, b) => vec![c.as_ref(), a.as_ref(), b.as_ref()],
        Expr::App(_, args, _) | Expr::DataApp(_, args, _) => args.iter().collect(),
        Expr::Forall(_, body) | Expr::Exists(_, body) => vec![body.as_ref()],
    }
}

fn rebuild(e: &Expr, mut kids: Vec<Expr>) -> Expr {
    match e {
        Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => e.clone(),
        Expr::Not(_) => Expr::Not(Box::new(kids.remove(0))),
        Expr::BvNot(_) => Expr::BvNot(Box::new(kids.remove(0))),
        Expr::BvNeg(_) => Expr::BvNeg(Box::new(kids.remove(0))),
        Expr::ZExt(_, w) => Expr::ZExt(Box::new(kids.remove(0)), *w),
        Expr::SExt(_, w) => Expr::SExt(Box::new(kids.remove(0)), *w),
        Expr::Extract(_, hi, lo) => Expr::Extract(Box::new(kids.remove(0)), *hi, *lo),
        Expr::And(_) => Expr::And(kids),
        Expr::Or(_) => Expr::Or(kids),
        Expr::Implies(..) => {
            let a = kids.remove(0);
            Expr::Implies(Box::new(a), Box::new(kids.remove(0)))
        }
        Expr::Eq(..) => {
            let a = kids.remove(0);
            Expr::Eq(Box::new(a), Box::new(kids.remove(0)))
        }
        Expr::BvBin(op, ..) => {
            let a = kids.remove(0);
            Expr::BvBin(op, Box::new(a), Box::new(kids.remove(0)))
        }
        Expr::BvCmp(op, ..) => {
            let a = kids.remove(0);
            Expr::BvCmp(op, Box::new(a), Box::new(kids.remove(0)))
        }
        Expr::Concat(..) => {
            let a = kids.remove(0);
            Expr::Concat(Box::new(a), Box::new(kids.remove(0)))
        }
        Expr::Ite(..) => {
            let c = kids.remove(0);
            let a = kids.remove(0);
            Expr::Ite(Box::new(c), Box::new(a), Box::new(kids.remove(0)))
        }
        Expr::App(name, _, s) => Expr::App(name.clone(), kids, *s),
        Expr::DataApp(name, _, s) => Expr::DataApp(name.clone(), kids, *s),
        Expr::Forall(binders, _) => Expr::Forall(binders.clone(), Box::new(kids.remove(0))),
        Expr::Exists(binders, _) => Expr::Exists(binders.clone(), Box::new(kids.remove(0))),
    }
}

fn replace_at(e: &Expr, path: &[usize], replacement: Expr) -> Expr {
    if path.is_empty() {
        return replacement;
    }
    let mut kids: Vec<Expr> = children(e).into_iter().cloned().collect();
    kids[path[0]] = replace_at(&kids[path[0]].clone(), &path[1..], replacement);
    rebuild(e, kids)
}

fn swapped_bin_op(op: &str) -> Option<&'static str> {
    Some(match op {
        "bvadd" => "bvsub",
        "bvsub" => "bvadd",
        "bvmul" => "bvadd",
        "bvudiv" => "bvurem",
        "bvurem" => "bvudiv",
        "bvsdiv" => "bvsrem",
        "bvsrem" => "bvsdiv",
        "bvand" => "bvor",
        "bvor" => "bvand",
        "bvxor" => "bvand",
        "bvshl" => "bvlshr",
        "bvlshr" => "bvshl",
        "bvashr" => "bvlshr",
        "+" => "-",
        "-" => "+",
        "*" => "+",
        "div" => "mod",
        "mod" => "div",
        _ => return None,
    })
}

fn inverted_cmp_op(op: &str) -> Option<&'static str> {
    Some(match op {
        "bvult" => "bvuge",
        "bvule" => "bvugt",
        "bvugt" => "bvule",
        "bvuge" => "bvult",
        "bvslt" => "bvsge",
        "bvsle" => "bvsgt",
        "bvsgt" => "bvsle",
        "bvsge" => "bvslt",
        "<" => ">=",
        "<=" => ">",
        ">" => "<=",
        ">=" => "<",
        _ => return None,
    })
}

fn reversed_cmp_op(op: &str) -> Option<&'static str> {
    Some(match op {
        "bvult" => "bvugt",
        "bvule" => "bvuge",
        "bvugt" => "bvult",
        "bvuge" => "bvule",
        "bvslt" => "bvsgt",
        "bvsle" => "bvsge",
        "bvsgt" => "bvslt",
        "bvsge" => "bvsle",
        "<" => ">",
        "<=" => ">=",
        ">" => "<",
        ">=" => "<=",
        _ => return None,
    })
}

/// Mutations of one expression node (not its children):
/// (kind, detail, replacement node).
fn node_mutations(e: &Expr) -> Vec<(MutationKind, String, Expr)> {
    let mut out: Vec<(MutationKind, String, Expr)> = Vec::new();
    let mut push = |kind: MutationKind, detail: String, repl: Expr| {
        if repl != *e {
            out.push((kind, detail, repl));
        }
    };
    match e {
        Expr::Bool(b) => push(
            MutationKind::ConstantPerturbation,
            format!("constant {b} -> {}", !b),
            Expr::Bool(!b),
        ),
        Expr::Bv(v, 0) => {
            let cur = *v as i128;
            push(
                MutationKind::ConstantPerturbation,
                format!("constant {cur} -> {}", cur + 1),
                Expr::int(cur + 1),
            );
        }
        Expr::Bv(v, w) => {
            let mask = if *w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            let nv = v.wrapping_add(1) & mask;
            push(
                MutationKind::ConstantPerturbation,
                format!("constant {v} -> {nv}"),
                Expr::bv(nv, *w),
            );
        }
        Expr::Var(name, sort) => {
            if let Some(z) = zero_of(*sort) {
                push(
                    MutationKind::VariableStuckAtZero,
                    format!("variable {name} stuck at zero"),
                    z,
                );
            }
        }
        Expr::Not(a) => push(
            MutationKind::RemoveNegation,
            "remove not".into(),
            (**a).clone(),
        ),
        Expr::BvNot(a) => push(
            MutationKind::RemoveNegation,
            "remove bitwise not".into(),
            (**a).clone(),
        ),
        Expr::BvNeg(a) => push(
            MutationKind::RemoveNegation,
            "remove negation".into(),
            (**a).clone(),
        ),
        Expr::And(v) => {
            push(
                MutationKind::OperatorReplacement,
                "and -> or".into(),
                Expr::Or(v.clone()),
            );
            if v.len() > 1 {
                for i in 0..v.len() {
                    let rest: Vec<Expr> = v
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, x)| x.clone())
                        .collect();
                    let repl = if rest.len() == 1 {
                        rest[0].clone()
                    } else {
                        Expr::And(rest)
                    };
                    push(
                        MutationKind::DropOperand,
                        format!("drop conjunct {i}"),
                        repl,
                    );
                }
            }
        }
        Expr::Or(v) => {
            push(
                MutationKind::OperatorReplacement,
                "or -> and".into(),
                Expr::And(v.clone()),
            );
            if v.len() > 1 {
                for i in 0..v.len() {
                    let rest: Vec<Expr> = v
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .map(|(_, x)| x.clone())
                        .collect();
                    let repl = if rest.len() == 1 {
                        rest[0].clone()
                    } else {
                        Expr::Or(rest)
                    };
                    push(
                        MutationKind::DropOperand,
                        format!("drop disjunct {i}"),
                        repl,
                    );
                }
            }
        }
        Expr::Implies(a, b) => {
            if a != b {
                push(
                    MutationKind::OperandSwap,
                    "swap implication operands".into(),
                    Expr::Implies(b.clone(), a.clone()),
                );
            }
            push(
                MutationKind::NegateCondition,
                "negate implication".into(),
                Expr::Not(Box::new(e.clone())),
            );
        }
        Expr::Eq(a, b) => {
            push(
                MutationKind::NegateCondition,
                "equality -> inequality".into(),
                Expr::Not(Box::new(Expr::Eq(a.clone(), b.clone()))),
            );
        }
        Expr::Ite(c, a, b) => {
            push(
                MutationKind::NegateCondition,
                "negate ite condition".into(),
                Expr::Ite(Box::new(Expr::Not(c.clone())), a.clone(), b.clone()),
            );
            if a != b {
                push(
                    MutationKind::OperandSwap,
                    "swap ite branches".into(),
                    Expr::Ite(c.clone(), b.clone(), a.clone()),
                );
            }
            push(
                MutationKind::DropOperand,
                "ite -> then branch".into(),
                (**a).clone(),
            );
            push(
                MutationKind::DropOperand,
                "ite -> else branch".into(),
                (**b).clone(),
            );
        }
        Expr::BvBin(op, a, b) => {
            if let Some(nop) = swapped_bin_op(op) {
                push(
                    MutationKind::OperatorReplacement,
                    format!("{op} -> {nop}"),
                    Expr::BvBin(nop, a.clone(), b.clone()),
                );
            }
            if matches!(
                *op,
                "bvsub"
                    | "bvudiv"
                    | "bvurem"
                    | "bvsdiv"
                    | "bvsrem"
                    | "bvshl"
                    | "bvlshr"
                    | "bvashr"
                    | "-"
                    | "div"
                    | "mod"
            ) && a != b
            {
                push(
                    MutationKind::OperandSwap,
                    format!("swap {op} operands"),
                    Expr::BvBin(op, b.clone(), a.clone()),
                );
            }
        }
        Expr::BvCmp(op, a, b) => {
            if let Some(nop) = inverted_cmp_op(op) {
                push(
                    MutationKind::OperatorReplacement,
                    format!("{op} -> {nop}"),
                    Expr::BvCmp(nop, a.clone(), b.clone()),
                );
            }
            if a != b {
                if let Some(rop) = reversed_cmp_op(op) {
                    push(
                        MutationKind::OperandSwap,
                        format!("reverse {op} comparison"),
                        Expr::BvCmp(rop, a.clone(), b.clone()),
                    );
                }
            }
        }
        Expr::Concat(a, b) => {
            if a.sort() == b.sort() && a != b {
                push(
                    MutationKind::OperandSwap,
                    "swap concat operands".into(),
                    Expr::Concat(b.clone(), a.clone()),
                );
            }
        }
        _ => {}
    }
    out
}

#[derive(Clone)]
struct Site {
    kind: MutationSiteKind,
    name: String,
    expr: Expr,
    sort: Sort,
}

fn sites_of(ts: &TransitionSystem, options: &MutationOptions) -> Vec<Site> {
    let want = |k: MutationSiteKind| options.sites.is_empty() || options.sites.contains(&k);
    let mut out = Vec::new();
    if want(MutationSiteKind::Init) {
        for (name, expr) in &ts.init {
            out.push(Site {
                kind: MutationSiteKind::Init,
                name: name.clone(),
                expr: expr.clone(),
                sort: ts.state_sort(name).unwrap_or_else(|| expr.sort()),
            });
        }
    }
    if want(MutationSiteKind::Step) {
        for a in &ts.step {
            out.push(Site {
                kind: MutationSiteKind::Step,
                name: a.target.clone(),
                expr: a.expr.clone(),
                sort: a.sort,
            });
        }
    }
    if want(MutationSiteKind::NextState) {
        for (name, expr) in &ts.next_state {
            out.push(Site {
                kind: MutationSiteKind::NextState,
                name: name.clone(),
                expr: expr.clone(),
                sort: ts.state_sort(name).unwrap_or_else(|| expr.sort()),
            });
        }
    }
    if want(MutationSiteKind::Output) {
        for (name, expr) in &ts.outputs {
            out.push(Site {
                kind: MutationSiteKind::Output,
                name: name.clone(),
                expr: expr.clone(),
                sort: expr.sort(),
            });
        }
    }
    out
}

fn apply_site_in_place(out: &mut TransitionSystem, site: &Site, mutated: Expr) {
    match site.kind {
        MutationSiteKind::Init => {
            for (name, expr) in out.init.iter_mut() {
                if *name == site.name {
                    *expr = mutated.clone();
                }
            }
        }
        MutationSiteKind::Step => {
            for a in out.step.iter_mut() {
                if a.target == site.name {
                    a.expr = mutated.clone();
                }
            }
        }
        MutationSiteKind::NextState => {
            for (name, expr) in out.next_state.iter_mut() {
                if *name == site.name {
                    *expr = mutated.clone();
                }
            }
        }
        MutationSiteKind::Output => {
            for (name, expr) in out.outputs.iter_mut() {
                if *name == site.name {
                    *expr = mutated.clone();
                }
            }
        }
    }
}

fn apply_site(ts: &TransitionSystem, site: &Site, mutated: Expr) -> TransitionSystem {
    let mut out = ts.clone();
    apply_site_in_place(&mut out, site, mutated);
    out
}

struct Candidate {
    id: String,
    kind: MutationKind,
    site: Site,
    description: String,
    mutated: Expr,
}

fn generate_candidates(ts: &TransitionSystem, options: &MutationOptions) -> Vec<Candidate> {
    let want_kind = |k: MutationKind| options.kinds.is_empty() || options.kinds.contains(&k);
    let mut out: Vec<Candidate> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for site in sites_of(ts, options) {
        // (path, kind, detail, mutated site expression)
        let mut candidates: Vec<(Vec<usize>, MutationKind, String, Expr)> = Vec::new();
        if want_kind(MutationKind::StuckAtZero) {
            if let Some(z) = zero_of(site.sort) {
                if z != site.expr {
                    candidates.push((
                        Vec::new(),
                        MutationKind::StuckAtZero,
                        "site stuck at zero".into(),
                        z,
                    ));
                }
            }
        }
        if want_kind(MutationKind::StuckAtOne) {
            if let Some(o) = one_of(site.sort) {
                if o != site.expr {
                    candidates.push((
                        Vec::new(),
                        MutationKind::StuckAtOne,
                        "site stuck at one".into(),
                        o,
                    ));
                }
            }
        }
        // Every node, preorder.
        let mut stack: Vec<(Vec<usize>, &Expr)> = vec![(Vec::new(), &site.expr)];
        let mut nodes: Vec<(Vec<usize>, Expr)> = Vec::new();
        while let Some((path, e)) = stack.pop() {
            nodes.push((path.clone(), e.clone()));
            for (i, kid) in children(e).into_iter().enumerate().rev() {
                let mut p = path.clone();
                p.push(i);
                stack.push((p, kid));
            }
        }
        for (path, node) in nodes {
            for (kind, detail, repl) in node_mutations(&node) {
                if !want_kind(kind) {
                    continue;
                }
                let mutated = replace_at(&site.expr, &path, repl);
                if mutated != site.expr {
                    candidates.push((path.clone(), kind, detail, mutated));
                }
            }
        }
        for (path, kind, detail, mutated) in candidates {
            // Syntactic dedup within the site: two mutation
            // points producing the identical site expression
            // are one mutant.
            let key = format!("{}:{}:{mutated:?}", site.kind.name(), site.name);
            if !seen.insert(key) {
                continue;
            }
            let path_s = if path.is_empty() {
                "root".to_string()
            } else {
                path.iter()
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join(".")
            };
            let slug: String = detail
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            out.push(Candidate {
                id: format!(
                    "{}:{}:{}:{}:{}",
                    site.kind.name(),
                    site.name,
                    path_s,
                    kind.name(),
                    slug.trim_matches('-')
                ),
                kind,
                description: format!("{} {}: {detail} (at {path_s})", site.kind.name(), site.name),
                site: site.clone(),
                mutated,
            });
        }
    }
    out
}

/// Generate mutants of the configured order, counting
/// the full census but constructing at most `limit`
/// transition systems (the combination census of a
/// higher-order campaign is counted, not built, past the
/// cap). Returns (mutants, generated total).
fn generate_all_capped(
    ts: &TransitionSystem,
    options: &MutationOptions,
    limit: Option<usize>,
) -> (Vec<Mutant>, usize) {
    let candidates = generate_candidates(ts, options);
    let order = options.order.clamp(1, 3);
    let mut out: Vec<Mutant> = Vec::new();
    let mut total = 0usize;
    if order == 1 {
        total = candidates.len();
        for c in candidates {
            if limit.is_some_and(|cap| out.len() >= cap) {
                break;
            }
            out.push(Mutant {
                constituents: vec![c.id.clone()],
                id: c.id,
                kind: c.kind,
                site: c.site.kind,
                site_name: c.site.name.clone(),
                description: c.description,
                order: 1,
                ts: apply_site(ts, &c.site, c.mutated),
            });
        }
        return (out, total);
    }
    // Higher order: combinations of `order` candidates at
    // distinct sites, lexicographic in generation order.
    fn combine(
        candidates: &[Candidate],
        order: usize,
        start: usize,
        cur: &mut Vec<usize>,
        visit: &mut dyn FnMut(&[usize]),
    ) {
        if cur.len() == order {
            visit(cur);
            return;
        }
        for i in start..candidates.len() {
            if candidates.len() - i < order - cur.len() {
                break;
            }
            let key = (candidates[i].site.kind, &candidates[i].site.name);
            if cur
                .iter()
                .any(|&j| (candidates[j].site.kind, &candidates[j].site.name) == key)
            {
                continue;
            }
            cur.push(i);
            combine(candidates, order, i + 1, cur, visit);
            cur.pop();
        }
    }
    let mut combos: Vec<Vec<usize>> = Vec::new();
    combine(&candidates, order, 0, &mut Vec::new(), &mut |idx| {
        total += 1;
        if limit.is_none_or(|cap| combos.len() < cap) {
            combos.push(idx.to_vec());
        }
    });
    for idx in combos {
        let parts: Vec<&Candidate> = idx.iter().map(|&i| &candidates[i]).collect();
        let mut mutated_ts = ts.clone();
        for c in &parts {
            apply_site_in_place(&mut mutated_ts, &c.site, c.mutated.clone());
        }
        mutated_ts.name = format!("{}+mutant", ts.name);
        out.push(Mutant {
            id: format!(
                "order{}:{}",
                order,
                parts
                    .iter()
                    .map(|c| c.id.as_str())
                    .collect::<Vec<_>>()
                    .join("+")
            ),
            kind: parts[0].kind,
            site: parts[0].site.kind,
            site_name: parts[0].site.name.clone(),
            description: format!(
                "order-{order} mutant: {}",
                parts
                    .iter()
                    .map(|c| c.description.as_str())
                    .collect::<Vec<_>>()
                    .join(" + ")
            ),
            order,
            constituents: parts.iter().map(|c| c.id.clone()).collect(),
            ts: mutated_ts,
        });
    }
    (out, total)
}

/// Generate the mutants of a design under `options`
/// (deterministic order, syntactically deduplicated per
/// site, capped by `options.max_mutants`; at order > 1
/// the cap bounds construction, not just discharge).
pub fn generate_mutants(ts: &TransitionSystem, options: &MutationOptions) -> Vec<Mutant> {
    generate_all_capped(ts, options, options.max_mutants).0
}

fn validate_mutation_options(options: &MutationOptions) -> Result<(), String> {
    if !(1..=3).contains(&options.order) {
        return Err(format!(
            "mutation: order {} outside 1..=3 (refused by name; the higher-order combination census grows combinatorially -- cap the mutant count instead)",
            options.order
        ));
    }
    Ok(())
}

/// Discharge status of one mutant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MutationStatus {
    /// An assertion (or included obligation) is violated
    /// on the mutant within the bound: pair-required SAT.
    /// `by` names the killing assertion when the witness
    /// replays concretely; `attempt` its attempt cycle.
    Killed {
        by: Option<String>,
        attempt: Option<usize>,
    },
    /// No violation within the bound, and the mutant does
    /// observably diverge from the original within the
    /// bound (or survivor classification is off): property
    /// weakness, or too small a bound.
    Survived,
    /// No violation and no observable divergence (leaves,
    /// outputs, state) within the bound: equivalent within
    /// the bound, excluded from the adjusted denominator.
    /// A bounded verdict only.
    EquivalentWithinBound,
    /// No counted verdict: Unknown legs or a single
    /// definite leg under pair-required.
    Unknown,
    /// This mutant cannot discharge on the SMT route,
    /// named; sibling mutants still ran.
    Refused(String),
}

impl MutationStatus {
    pub fn name(&self) -> &'static str {
        match self {
            MutationStatus::Killed { .. } => "killed",
            MutationStatus::Survived => "survived",
            MutationStatus::EquivalentWithinBound => "equivalent-within-bound",
            MutationStatus::Unknown => "unknown",
            MutationStatus::Refused(_) => "refused",
        }
    }
}

/// One discharged mutant (the mutated system itself is in
/// `generate_mutants`; the leg carries identity + verdict).
#[derive(Clone, Debug)]
pub struct MutationLeg {
    pub id: String,
    pub kind: MutationKind,
    pub site: MutationSiteKind,
    pub site_name: String,
    pub description: String,
    /// Mutant order (1 = single-point).
    pub order: usize,
    /// Constituent first-order mutant ids.
    pub constituents: Vec<String>,
    pub status: MutationStatus,
    pub results: Vec<SolverResult>,
    /// Survivor-classification miter results, when run.
    pub equivalence_results: Vec<SolverResult>,
}

/// Baseline verdict of the unmutated design.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MutationBaseline {
    /// No assertion violation within the bound
    /// (pair-required UNSAT).
    CleanWithinBound,
    /// No counted baseline verdict; the score is
    /// provisional and says so.
    Unknown,
}

impl MutationBaseline {
    pub fn name(&self) -> &'static str {
        match self {
            MutationBaseline::CleanWithinBound => "clean-within-bound",
            MutationBaseline::Unknown => "unknown",
        }
    }
}

/// Mutation-score report for one design + assertion block.
#[derive(Clone, Debug)]
pub struct MutationReport {
    pub name: String,
    pub depth: usize,
    pub baseline: MutationBaseline,
    pub baseline_results: Vec<SolverResult>,
    /// Named assumptions the search ran modulo.
    pub assumptions: Vec<String>,
    /// Cover statements in the block: not kill criteria,
    /// named here rather than silently dropped.
    pub ignored_covers: Vec<String>,
    /// Kill criteria: assertion names (plus
    /// `obligation:<class>` when included).
    pub criteria: Vec<String>,
    /// Mutants generated before the cap.
    pub generated: usize,
    /// The cap truncated the generated set.
    pub truncated: bool,
    pub legs: Vec<MutationLeg>,
}

impl MutationReport {
    pub fn killed(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| matches!(l.status, MutationStatus::Killed { .. }))
            .count()
    }
    pub fn survived(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| l.status == MutationStatus::Survived)
            .count()
    }
    pub fn equivalent(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| l.status == MutationStatus::EquivalentWithinBound)
            .count()
    }
    pub fn unknown(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| l.status == MutationStatus::Unknown)
            .count()
    }
    pub fn refused(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| matches!(l.status, MutationStatus::Refused(_)))
            .count()
    }
    /// Adjusted score: killed / (killed + survived).
    /// Equivalent-within-bound, unknown, and refused
    /// mutants leave the denominator; None when nothing
    /// was decided either way.
    pub fn score(&self) -> Option<f64> {
        let denom = self.killed() + self.survived();
        if denom == 0 {
            None
        } else {
            Some(self.killed() as f64 / denom as f64)
        }
    }
    /// Raw score: killed / discharged mutants, no
    /// exclusions.
    pub fn raw_score(&self) -> Option<f64> {
        if self.legs.is_empty() {
            None
        } else {
            Some(self.killed() as f64 / self.legs.len() as f64)
        }
    }
    pub fn summary(&self) -> String {
        format!(
            "{}: mutation score {} (killed {}, survived {}, equivalent-within-bound {}, unknown {}, refused {}; {} mutants{}; depth {}; baseline {})",
            self.name,
            match self.score() {
                Some(s) => format!("{:.1}%", s * 100.0),
                None => "n/a".to_string(),
            },
            self.killed(),
            self.survived(),
            self.equivalent(),
            self.unknown(),
            self.refused(),
            self.legs.len(),
            if self.truncated {
                format!(" of {} generated, capped", self.generated)
            } else {
                String::new()
            },
            self.depth,
            self.baseline.name(),
        )
    }
    pub fn render(&self) -> String {
        let mut s = self.summary();
        s.push('\n');
        for leg in &self.legs {
            s.push_str(&format!("  [{}] {}", leg.status.name(), leg.description));
            if let MutationStatus::Killed { by, attempt } = &leg.status {
                if let Some(by) = by {
                    s.push_str(&format!(" (killed by {by}"));
                    if let Some(t) = attempt {
                        s.push_str(&format!(", attempt {t}"));
                    }
                    s.push(')');
                }
            }
            if let MutationStatus::Refused(e) = &leg.status {
                s.push_str(&format!(" ({e})"));
            }
            s.push('\n');
        }
        s
    }
}

fn counted(cfg: &SolverConfig, results: &[SolverResult]) -> Option<bool> {
    let sat = results.iter().filter(|r| r.is_sat()).count();
    let unsat = results.iter().filter(|r| r.is_unsat()).count();
    let need = match cfg.policy {
        AgreementPolicy::PairRequired => 2,
        AgreementPolicy::SingleEngine => 1,
    };
    match (sat, unsat) {
        (n, 0) if n >= need => Some(true),
        (0, n) if n >= need => Some(false),
        _ => None,
    }
}

struct Criteria {
    /// (name, unwrapped prop, expect-form)
    asserts: Vec<(String, Prop, bool)>,
    assumptions: Vec<Prop>,
    assumption_names: Vec<String>,
    ignored_covers: Vec<String>,
}

fn split_block(props: &[NamedProp]) -> Result<Criteria, String> {
    let mut asserts = Vec::new();
    let mut assumptions = Vec::new();
    let mut assumption_names = Vec::new();
    let mut ignored_covers = Vec::new();
    for p in props {
        p.validate_form()?;
        let name = p.name.clone().unwrap_or_else(|| p.kind.name().to_string());
        match p.kind {
            PropKind::Assert => asserts.push((name, unwrap_always(&p.prop), false)),
            PropKind::Expect => asserts.push((name, unwrap_always(&p.prop), true)),
            PropKind::Assume | PropKind::Restrict => {
                assumption_names.push(name);
                assumptions.push(unwrap_always(&p.prop));
            }
            PropKind::Cover => ignored_covers.push(name),
        }
    }
    Ok(Criteria {
        asserts,
        assumptions,
        assumption_names,
        ignored_covers,
    })
}

/// Attempts of one criterion/assumption inside the depth,
/// refusing liveness and over-wide windows by name.
fn attempts_of(prop: &Prop, depth: usize, expect: bool, what: &str) -> Result<Vec<usize>, String> {
    let w = prop.window().ok_or_else(|| {
        format!(
            "mutation: {what} is liveness / has no finite SMT window (refused by name; bounded assertions only on this route, ranking/Büchi discharge liveness)"
        )
    })? as usize;
    if w >= depth {
        return Err(format!(
            "mutation: {what} window {w} does not fit unroll depth {depth} (refused by name; increase depth)"
        ));
    }
    let first = history_need(prop);
    if expect {
        if first == 0 {
            Ok(vec![0])
        } else {
            Err(format!(
                "mutation: {what} is an expect with history need {first} (refused by name; expect attempts start at cycle 0)"
            ))
        }
    } else if first < depth - w {
        Ok((first..depth - w).collect())
    } else {
        Err(format!(
            "mutation: {what} history need {first} leaves no attempt in depth {depth} (refused by name; increase depth)"
        ))
    }
}

fn assumption_exprs(
    ts: &TransitionSystem,
    criteria: &Criteria,
    depth: usize,
) -> Result<Vec<Expr>, String> {
    let mut out = Vec::new();
    for (name, a) in criteria
        .assumption_names
        .iter()
        .zip(criteria.assumptions.iter())
    {
        for t in attempts_of(a, depth, false, &format!("assumption {name}"))? {
            out.push(a.compile_at(ts, t, depth)?);
        }
    }
    Ok(out)
}

/// Bad expression: some assertion attempt decided false, or
/// an included obligation violated, within the depth.
fn bad_expr(
    ts: &TransitionSystem,
    criteria: &Criteria,
    depth: usize,
    include_obligations: bool,
) -> Result<Expr, String> {
    let mut bads = Vec::new();
    for (name, prop, expect) in &criteria.asserts {
        for t in attempts_of(prop, depth, *expect, &format!("assertion {name}"))? {
            bads.push(prop.compile_at(ts, t, depth)?.not());
        }
    }
    if include_obligations {
        for (_, e) in &ts.obligations {
            for t in 0..depth {
                bads.push(ts.at_cycle(e, t));
            }
        }
    }
    Ok(Expr::or(bads))
}

fn violation_query(
    ts: &TransitionSystem,
    criteria: &Criteria,
    depth: usize,
    include_obligations: bool,
) -> Result<Query, String> {
    let mut q = Query::new();
    ts.unroll(&mut q, depth);
    for e in assumption_exprs(ts, criteria, depth)? {
        q.assert(e);
    }
    q.assert(bad_expr(ts, criteria, depth, include_obligations)?);
    Ok(q)
}

/// Replay a SAT model on `ts`: which criterion is violated
/// at which attempt, concretely. None when the model does
/// not replay (don't-care omission / illegal default).
fn replay_violation(
    ts: &TransitionSystem,
    criteria: &Criteria,
    depth: usize,
    include_obligations: bool,
    model: &BTreeMap<String, u128>,
) -> Option<(String, usize)> {
    let inputs = ts.witness_inputs(model, depth);
    let mut state = ts.initial_state();
    let mut rows: Vec<BTreeMap<String, u128>> = Vec::new();
    let mut obligation_hit: Option<(String, usize)> = None;
    for t in 0..depth {
        let (env, next, _outputs, legal, violated) = ts.eval_tick(&state, &inputs[t]);
        if !legal {
            return None;
        }
        if include_obligations && obligation_hit.is_none() {
            if let Some(class) = violated.first() {
                obligation_hit = Some((format!("obligation:{class}"), t));
            }
        }
        rows.push(
            ts.leaves
                .iter()
                .map(|(n, e)| (n.clone(), e.eval(&env)))
                .collect(),
        );
        state = next;
    }
    let widths = Prop::ts_leaf_widths(ts);
    for (name, prop, expect) in &criteria.asserts {
        let bound = prop.bind_leaf_widths(&widths);
        let attempts = attempts_of(prop, depth, *expect, name).ok()?;
        for t in attempts {
            if bound.eval(&rows, t) == Some(false) {
                return Some((name.clone(), t));
            }
        }
    }
    obligation_hit
}

/// Unroll one side of the equivalence miter: variables
/// prefixed, inputs shared with the other side.
fn unroll_prefixed(q: &mut Query, ts: &TransitionSystem, depth: usize, prefix: &str) {
    let inputs: BTreeSet<&str> = ts.inputs.iter().map(|v| v.name.as_str()).collect();
    let rename_at = |prefix: &str, inputs: &BTreeSet<&str>, t: usize| {
        let prefix = prefix.to_string();
        let inputs: BTreeSet<String> = inputs.iter().map(|s| s.to_string()).collect();
        move |n: &str| {
            if inputs.contains(n) {
                format!("{n}@{t}")
            } else {
                format!("{prefix}{n}@{t}")
            }
        }
    };
    for (name, expr) in &ts.init {
        let lhs = Expr::var(
            format!("{prefix}{name}@0"),
            ts.state_sort(name).expect("init var"),
        );
        q.assert(Expr::eq(lhs, expr.rename(&rename_at(prefix, &inputs, 0))));
    }
    for t in 0..depth {
        let rename = rename_at(prefix, &inputs, t);
        for a in &ts.step {
            let lhs = Expr::var(format!("{prefix}{}@{t}", a.target), a.sort);
            q.assert(Expr::eq(lhs, a.expr.rename(&rename)));
        }
        for c in &ts.constraints {
            q.assert(c.rename(&rename));
        }
        for (name, expr) in &ts.next_state {
            let lhs = Expr::var(
                format!("{prefix}{name}@{}", t + 1),
                ts.state_sort(name).expect("next var"),
            );
            q.assert(Expr::eq(lhs, expr.rename(&rename)));
        }
    }
}

/// Bounded equivalence miter: shared inputs, assumptions on
/// the original side, divergence = any leaf, output, or
/// state value differs within the depth. SAT = observable
/// divergence; UNSAT = equivalent within the bound.
fn equivalence_query(
    original: &TransitionSystem,
    mutant: &TransitionSystem,
    criteria: &Criteria,
    depth: usize,
) -> Result<Query, String> {
    let mut q = Query::new();
    unroll_prefixed(&mut q, original, depth, "orig_");
    unroll_prefixed(&mut q, mutant, depth, "mut_");
    // Assumptions compiled on the original, renamed onto
    // the orig_ side (inputs stay shared).
    let inputs: BTreeSet<String> = original.inputs.iter().map(|v| v.name.clone()).collect();
    for e in assumption_exprs(original, criteria, depth)? {
        q.assert(e.rename(&|n: &str| match n.rsplit_once('@') {
            Some((base, t)) if !inputs.contains(base) => format!("orig_{base}@{t}"),
            _ => n.to_string(),
        }));
    }
    let mut divergences = Vec::new();
    let rename_side = |prefix: &str, ts: &TransitionSystem, t: usize| {
        let prefix = prefix.to_string();
        let inputs: BTreeSet<String> = ts.inputs.iter().map(|v| v.name.clone()).collect();
        move |n: &str| {
            if inputs.contains(n) {
                format!("{n}@{t}")
            } else {
                format!("{prefix}{n}@{t}")
            }
        }
    };
    for t in 0..=depth {
        for v in &original.state {
            divergences.push(
                Expr::eq(
                    Expr::var(format!("orig_{}@{t}", v.name), v.sort),
                    Expr::var(format!("mut_{}@{t}", v.name), v.sort),
                )
                .not(),
            );
        }
        if t < depth {
            for (_, e) in original.leaves.iter() {
                divergences.push(
                    Expr::eq(
                        e.rename(&rename_side("orig_", original, t)),
                        e.rename(&rename_side("mut_", mutant, t)),
                    )
                    .not(),
                );
            }
            for (name, e) in &original.outputs {
                let m = mutant
                    .outputs
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, e)| e)
                    .unwrap_or(e);
                divergences.push(
                    Expr::eq(
                        e.rename(&rename_side("orig_", original, t)),
                        m.rename(&rename_side("mut_", mutant, t)),
                    )
                    .not(),
                );
            }
        }
    }
    q.assert(Expr::or(divergences));
    Ok(q)
}

/// Bounded formal mutation score under an explicit solver
/// configuration. Assertions/expect are kill criteria,
/// assume/restrict are assumptions, covers are named as
/// ignored. Refuses by name when the baseline already
/// violates a criterion within the bound, when there is no
/// kill criterion, or when a criterion/assumption has no
/// finite window fitting the depth.
pub fn check_mutation_score_with(
    ts: &TransitionSystem,
    props: &[NamedProp],
    depth: usize,
    options: &MutationOptions,
    cfg: &SolverConfig,
) -> Result<MutationReport, String> {
    validate_mutation_options(options)?;
    if depth == 0 {
        return Err("mutation: unroll depth 0 (refused by name; depth >= 1)".into());
    }
    let criteria = split_block(props)?;
    let mut criteria_names: Vec<String> =
        criteria.asserts.iter().map(|(n, _, _)| n.clone()).collect();
    if options.include_obligations {
        criteria_names.extend(
            ts.obligation_classes()
                .iter()
                .map(|c| format!("obligation:{c}")),
        );
    }
    if criteria_names.is_empty() {
        return Err(
            "mutation: no kill criterion (refused by name; give at least one assert/expect statement, or include_obligations)"
                .into(),
        );
    }
    // Baseline first: a violated baseline makes kill
    // attribution meaningless.
    let baseline_query = violation_query(ts, &criteria, depth, options.include_obligations)?;
    let baseline_results = cfg.check(&baseline_query)?;
    let baseline = match counted(cfg, &baseline_results) {
        Some(true) => {
            let by = baseline_results
                .iter()
                .filter_map(|r| r.model())
                .find_map(|m| {
                    replay_violation(ts, &criteria, depth, options.include_obligations, m)
                })
                .map(|(name, t)| format!("{name} at attempt {t}"))
                .unwrap_or_else(|| "an assertion".to_string());
            return Err(format!(
                "mutation: baseline design already violates {by} within depth {depth} (refused by name; fix the design or the assertion before scoring mutants)"
            ));
        }
        Some(false) => MutationBaseline::CleanWithinBound,
        None => MutationBaseline::Unknown,
    };

    let (mutants, generated) = generate_all_capped(ts, options, options.max_mutants);
    let truncated = options.max_mutants.is_some_and(|cap| generated > cap);

    let mut legs = Vec::new();
    for mutant in &mutants {
        let leg = match violation_query(&mutant.ts, &criteria, depth, options.include_obligations) {
            Err(e) => MutationLeg {
                id: mutant.id.clone(),
                kind: mutant.kind,
                site: mutant.site,
                site_name: mutant.site_name.clone(),
                description: mutant.description.clone(),
                order: mutant.order,
                constituents: mutant.constituents.clone(),
                status: MutationStatus::Refused(e),
                results: Vec::new(),
                equivalence_results: Vec::new(),
            },
            Ok(q) => {
                let results = cfg.check(&q)?;
                let (status, equivalence_results) = match counted(cfg, &results) {
                    Some(true) => {
                        let hit = results.iter().filter_map(|r| r.model()).find_map(|m| {
                            replay_violation(
                                &mutant.ts,
                                &criteria,
                                depth,
                                options.include_obligations,
                                m,
                            )
                        });
                        (
                            MutationStatus::Killed {
                                by: hit.as_ref().map(|(n, _)| n.clone()),
                                attempt: hit.map(|(_, t)| t),
                            },
                            Vec::new(),
                        )
                    }
                    Some(false) => {
                        if options.classify_survivors {
                            match equivalence_query(ts, &mutant.ts, &criteria, depth) {
                                Ok(eq) => {
                                    let eq_results = cfg.check(&eq)?;
                                    let status = match counted(cfg, &eq_results) {
                                        Some(true) => MutationStatus::Survived,
                                        Some(false) => MutationStatus::EquivalentWithinBound,
                                        None => MutationStatus::Unknown,
                                    };
                                    (status, eq_results)
                                }
                                Err(e) => (MutationStatus::Refused(e), Vec::new()),
                            }
                        } else {
                            (MutationStatus::Survived, Vec::new())
                        }
                    }
                    None => (MutationStatus::Unknown, Vec::new()),
                };
                MutationLeg {
                    id: mutant.id.clone(),
                    kind: mutant.kind,
                    site: mutant.site,
                    site_name: mutant.site_name.clone(),
                    description: mutant.description.clone(),
                    order: mutant.order,
                    constituents: mutant.constituents.clone(),
                    status,
                    results,
                    equivalence_results,
                }
            }
        };
        legs.push(leg);
    }

    Ok(MutationReport {
        name: ts.name.clone(),
        depth,
        baseline,
        baseline_results,
        assumptions: criteria.assumption_names.clone(),
        ignored_covers: criteria.ignored_covers.clone(),
        criteria: criteria_names,
        generated,
        truncated,
        legs,
    })
}

/// Bounded formal mutation score under the environment
/// solver configuration, default options.
pub fn check_mutation_score(
    ts: &TransitionSystem,
    props: &[NamedProp],
    depth: usize,
) -> Result<MutationReport, String> {
    let cfg = SolverConfig::from_env()?;
    check_mutation_score_with(ts, props, depth, &MutationOptions::default(), &cfg)
}

// ---------------------------------------------------------------------------
// Unbounded (all-lengths) mutation score (2026-12-30).
//
// The bounded score above answers within a depth: survival
// may be a too-small bound and equivalence is
// equivalent-within-bound. The unbounded route discharges
// the same classification over every length by IC3 safety
// over a history-monitor augmentation
// (`crate::history_monitor`): each assertion attempt
// becomes a latched state event, assumptions become tick
// constraints, and `bad = kill latch` is proved
// unreachable (no violation at any cycle) or refuted by a
// concretely replayed counterexample prefix (killed, with
// the killing assertion/attempt named by replay).
// Survivors are classified by an unbounded divergence
// product against the original: divergence reachable is
// proven property weakness, divergence proven unreachable
// is equivalence over all lengths. IC3 caps / solver
// Unknowns report Unknown with the reason named -- never
// survival, never equivalence.
//
// Boundaries, named: liveness criteria refuse (ranking /
// Büchi discharge liveness); `expect` criteria refuse
// (a cycle-0 attempt is a finite check -- the bounded
// route discharges it exactly); the baseline must prove
// clean over all lengths for a non-provisional score, a
// baseline counterexample refuses by name, and a baseline
// Unknown makes the score provisional and says so.

use crate::history_monitor::{
    augment, compile_attempt, divergence_predicates, divergence_product, MonitorEvent,
};
use crate::ic3::{prove_safety_ic3_with, Ic3Options, Ic3Report, Ic3Verdict};

/// Discharge status of one mutant over all lengths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnboundedMutationStatus {
    /// An assertion (or included obligation) is violated
    /// at some cycle: IC3 counterexample, replayed
    /// concretely. `by`/`attempt` name the killing
    /// criterion when the witness replays.
    Killed {
        by: Option<String>,
        attempt: Option<usize>,
    },
    /// No violation at any cycle (IC3-proven), and the
    /// mutant observably diverges from the original at
    /// some cycle (divergence counterexample), or survivor
    /// classification is off: proven property weakness.
    Survived,
    /// No violation and no observable divergence (leaves,
    /// outputs, state) at any cycle, both IC3-proven:
    /// equivalent over all lengths, excluded from the
    /// adjusted denominator.
    Equivalent,
    /// No counted verdict: an IC3 leg was Unknown, reason
    /// named. Never survival or equivalence.
    Unknown(String),
    /// This mutant cannot discharge on the unbounded
    /// route, named; sibling mutants still ran.
    Refused(String),
}

impl UnboundedMutationStatus {
    pub fn name(&self) -> &'static str {
        match self {
            UnboundedMutationStatus::Killed { .. } => "killed",
            UnboundedMutationStatus::Survived => "survived",
            UnboundedMutationStatus::Equivalent => "equivalent",
            UnboundedMutationStatus::Unknown(_) => "unknown",
            UnboundedMutationStatus::Refused(_) => "refused",
        }
    }
}

/// One mutant discharged over all lengths.
#[derive(Clone, Debug)]
pub struct UnboundedMutationLeg {
    pub id: String,
    pub kind: MutationKind,
    pub site: MutationSiteKind,
    pub site_name: String,
    pub description: String,
    /// Mutant order (1 = single-point).
    pub order: usize,
    /// Constituent first-order mutant ids.
    pub constituents: Vec<String>,
    pub status: UnboundedMutationStatus,
    /// Final-verification solver legs of the IC3 proofs
    /// behind the verdict (empty for a pure
    /// counterexample kill).
    pub results: Vec<SolverResult>,
    /// IC3 verdict summaries behind the classification.
    pub notes: Vec<String>,
}

/// Baseline verdict of the unmutated design, all lengths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnboundedMutationBaseline {
    /// No assertion violation at any cycle (IC3-proven).
    CleanProven,
    /// No counted baseline verdict; the score is
    /// provisional and says so.
    Unknown,
}

impl UnboundedMutationBaseline {
    pub fn name(&self) -> &'static str {
        match self {
            UnboundedMutationBaseline::CleanProven => "clean-proven",
            UnboundedMutationBaseline::Unknown => "unknown",
        }
    }
}

/// Unbounded mutation-score report.
#[derive(Clone, Debug)]
pub struct UnboundedMutationReport {
    pub name: String,
    pub baseline: UnboundedMutationBaseline,
    pub baseline_notes: Vec<String>,
    pub assumptions: Vec<String>,
    pub ignored_covers: Vec<String>,
    pub criteria: Vec<String>,
    pub generated: usize,
    pub truncated: bool,
    pub legs: Vec<UnboundedMutationLeg>,
}

impl UnboundedMutationReport {
    pub fn killed(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| matches!(l.status, UnboundedMutationStatus::Killed { .. }))
            .count()
    }
    pub fn survived(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| l.status == UnboundedMutationStatus::Survived)
            .count()
    }
    pub fn equivalent(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| l.status == UnboundedMutationStatus::Equivalent)
            .count()
    }
    pub fn unknown(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| matches!(l.status, UnboundedMutationStatus::Unknown(_)))
            .count()
    }
    pub fn refused(&self) -> usize {
        self.legs
            .iter()
            .filter(|l| matches!(l.status, UnboundedMutationStatus::Refused(_)))
            .count()
    }
    /// Adjusted score: killed / (killed + survived).
    /// Equivalent, unknown, and refused mutants leave the
    /// denominator; None when nothing was decided.
    pub fn score(&self) -> Option<f64> {
        let denom = self.killed() + self.survived();
        if denom == 0 {
            None
        } else {
            Some(self.killed() as f64 / denom as f64)
        }
    }
    pub fn raw_score(&self) -> Option<f64> {
        if self.legs.is_empty() {
            None
        } else {
            Some(self.killed() as f64 / self.legs.len() as f64)
        }
    }
    pub fn summary(&self) -> String {
        format!(
            "{}: unbounded mutation score {} (killed {}, survived {}, equivalent {}, unknown {}, refused {}; {} mutants{}; baseline {})",
            self.name,
            match self.score() {
                Some(s) => format!("{:.1}%", s * 100.0),
                None => "n/a".to_string(),
            },
            self.killed(),
            self.survived(),
            self.equivalent(),
            self.unknown(),
            self.refused(),
            self.legs.len(),
            if self.truncated {
                format!(" of {} generated, capped", self.generated)
            } else {
                String::new()
            },
            self.baseline.name(),
        )
    }
    pub fn render(&self) -> String {
        let mut s = self.summary();
        s.push('\n');
        for leg in &self.legs {
            s.push_str(&format!("  [{}] {}", leg.status.name(), leg.description));
            match &leg.status {
                UnboundedMutationStatus::Killed {
                    by: Some(by),
                    attempt,
                } => {
                    s.push_str(&format!(" (killed by {by}"));
                    if let Some(t) = attempt {
                        s.push_str(&format!(", attempt {t}"));
                    }
                    s.push(')');
                }
                UnboundedMutationStatus::Unknown(e) | UnboundedMutationStatus::Refused(e) => {
                    s.push_str(&format!(" ({e})"));
                }
                _ => {}
            }
            s.push('\n');
        }
        s
    }
}

fn ic3_results(report: &Ic3Report) -> Vec<SolverResult> {
    report
        .final_obligations
        .iter()
        .flat_map(|o| o.results.iter().cloned())
        .collect()
}

/// Monitored kill query for one system: assumptions as
/// tick constraints, one latch per assertion attempt
/// decided false (plus one latch for included
/// obligations). Returns the monitored system and the
/// `bad` expression (any latch).
fn kill_monitor(
    ts: &TransitionSystem,
    criteria: &Criteria,
    include_obligations: bool,
) -> Result<(TransitionSystem, Expr), String> {
    let mut assumptions = Vec::new();
    for (name, a) in criteria
        .assumption_names
        .iter()
        .zip(criteria.assumptions.iter())
    {
        assumptions.push(compile_attempt(
            ts,
            a,
            false,
            &format!("mutation: assumption {name}"),
        )?);
    }
    let mut events = Vec::new();
    for (name, prop, expect) in &criteria.asserts {
        if *expect {
            return Err(format!(
                "mutation: assertion {name} is an expect (refused by name on the unbounded route; a cycle-0 attempt is finite -- use the bounded score)"
            ));
        }
        let mut attempt = compile_attempt(ts, prop, false, &format!("mutation: assertion {name}"))?;
        attempt.expr = attempt.expr.not();
        events.push(MonitorEvent::Attempt(attempt));
    }
    if include_obligations && !ts.obligations.is_empty() {
        events.push(MonitorEvent::OneTick(Expr::or(
            ts.obligations.iter().map(|(_, e)| e.clone()).collect(),
        )));
    }
    if events.is_empty() {
        return Err(
            "mutation: no kill criterion (refused by name; give at least one assert statement, or include_obligations)"
                .into(),
        );
    }
    let monitored = augment(ts, &assumptions, &events, "mutation")?;
    let bad = Expr::or(
        monitored
            .latches
            .iter()
            .map(|n| Expr::bool_var(n.clone()))
            .collect(),
    );
    Ok((monitored.ts, bad))
}

fn replay_ic3_violation(
    ts: &TransitionSystem,
    criteria: &Criteria,
    include_obligations: bool,
    report: &Ic3Report,
) -> Option<(String, usize)> {
    let Ic3Verdict::Counterexample(cex) = &report.verdict else {
        return None;
    };
    let depth = cex.inputs.len();
    if depth == 0 {
        return None;
    }
    let mut model = BTreeMap::new();
    for (t, row) in cex.inputs.iter().enumerate() {
        for (n, v) in row {
            model.insert(format!("{n}@{t}"), *v);
        }
    }
    replay_violation(ts, criteria, depth, include_obligations, &model)
}

/// Unbounded formal mutation score under explicit IC3
/// options (caps, predicates, solver policy). Assertions
/// are kill criteria, assume/restrict are assumptions,
/// covers are named as ignored. Refuses by name when the
/// baseline already violates a criterion at some cycle,
/// when there is no kill criterion, or when a
/// criterion/assumption is liveness or an `expect`.
pub fn check_mutation_score_unbounded_with(
    ts: &TransitionSystem,
    props: &[NamedProp],
    options: &MutationOptions,
    ic3: &Ic3Options,
) -> Result<UnboundedMutationReport, String> {
    validate_mutation_options(options)?;
    let criteria = split_block(props)?;
    let mut criteria_names: Vec<String> =
        criteria.asserts.iter().map(|(n, _, _)| n.clone()).collect();
    if options.include_obligations {
        criteria_names.extend(
            ts.obligation_classes()
                .iter()
                .map(|c| format!("obligation:{c}")),
        );
    }
    if criteria_names.is_empty() {
        return Err(
            "mutation: no kill criterion (refused by name; give at least one assert statement, or include_obligations)"
                .into(),
        );
    }
    // Baseline first: a violated baseline makes kill
    // attribution meaningless.
    let (baseline_ts, baseline_bad) = kill_monitor(ts, &criteria, options.include_obligations)?;
    let baseline_report = prove_safety_ic3_with(&baseline_ts, &baseline_bad, ic3)?;
    let baseline_notes = vec![format!("baseline: {}", baseline_report.summary())];
    let baseline = match &baseline_report.verdict {
        Ic3Verdict::Counterexample(_) => {
            let by =
                replay_ic3_violation(ts, &criteria, options.include_obligations, &baseline_report)
                    .map(|(name, t)| format!("{name} at attempt {t}"))
                    .unwrap_or_else(|| "an assertion".to_string());
            return Err(format!(
                "mutation: baseline design already violates {by} (refused by name; fix the design or the assertion before scoring mutants)"
            ));
        }
        Ic3Verdict::Proven => UnboundedMutationBaseline::CleanProven,
        Ic3Verdict::Unknown(_) => UnboundedMutationBaseline::Unknown,
    };

    let (mutants, generated) = generate_all_capped(ts, options, options.max_mutants);
    let truncated = options.max_mutants.is_some_and(|cap| generated > cap);

    // Assumptions compiled on the original, for the
    // divergence product (bounded route: same side).
    let product_assumptions: Result<Vec<_>, String> = criteria
        .assumption_names
        .iter()
        .zip(criteria.assumptions.iter())
        .map(|(name, a)| compile_attempt(ts, a, false, &format!("mutation: assumption {name}")))
        .collect();
    let product_assumptions = product_assumptions?;

    let mut legs = Vec::new();
    for mutant in &mutants {
        let mut leg = UnboundedMutationLeg {
            id: mutant.id.clone(),
            kind: mutant.kind,
            site: mutant.site,
            site_name: mutant.site_name.clone(),
            description: mutant.description.clone(),
            order: mutant.order,
            constituents: mutant.constituents.clone(),
            status: UnboundedMutationStatus::Unknown("not discharged".into()),
            results: Vec::new(),
            notes: Vec::new(),
        };
        match kill_monitor(&mutant.ts, &criteria, options.include_obligations) {
            Err(e) => leg.status = UnboundedMutationStatus::Refused(e),
            Ok((monitored_ts, bad)) => {
                let report = prove_safety_ic3_with(&monitored_ts, &bad, ic3)?;
                leg.results.extend(ic3_results(&report));
                leg.notes.push(format!("kill: {}", report.summary()));
                match &report.verdict {
                    Ic3Verdict::Counterexample(_) => {
                        let hit = replay_ic3_violation(
                            &mutant.ts,
                            &criteria,
                            options.include_obligations,
                            &report,
                        );
                        leg.status = UnboundedMutationStatus::Killed {
                            by: hit.as_ref().map(|(n, _)| n.clone()),
                            attempt: hit.map(|(_, t)| t),
                        };
                    }
                    Ic3Verdict::Unknown(reason) => {
                        leg.status = UnboundedMutationStatus::Unknown(format!(
                            "kill discharge unknown: {reason}"
                        ));
                    }
                    Ic3Verdict::Proven => {
                        if !options.classify_survivors {
                            leg.status = UnboundedMutationStatus::Survived;
                            leg.notes.push(
                                "survivor classification off: divergence unclassified".into(),
                            );
                        } else {
                            match divergence_product(
                                ts,
                                &mutant.ts,
                                "mut_",
                                &product_assumptions,
                                "mutation",
                            ) {
                                Err(e) => leg.status = UnboundedMutationStatus::Refused(e),
                                Ok(product) => {
                                    let bad = Expr::bool_var(product.latches[0].clone());
                                    let mut product_ic3 = ic3.clone();
                                    product_ic3
                                        .predicates
                                        .extend(divergence_predicates(ts, &mutant.ts, "mut_"));
                                    let report =
                                        prove_safety_ic3_with(&product.ts, &bad, &product_ic3)?;
                                    leg.results.extend(ic3_results(&report));
                                    leg.notes.push(format!("divergence: {}", report.summary()));
                                    leg.status = match &report.verdict {
                                        Ic3Verdict::Counterexample(_) => {
                                            UnboundedMutationStatus::Survived
                                        }
                                        Ic3Verdict::Proven => UnboundedMutationStatus::Equivalent,
                                        Ic3Verdict::Unknown(reason) => {
                                            UnboundedMutationStatus::Unknown(format!(
                                                "divergence discharge unknown: {reason}"
                                            ))
                                        }
                                    };
                                }
                            }
                        }
                    }
                }
            }
        }
        legs.push(leg);
    }

    Ok(UnboundedMutationReport {
        name: ts.name.clone(),
        baseline,
        baseline_notes,
        assumptions: criteria.assumption_names.clone(),
        ignored_covers: criteria.ignored_covers.clone(),
        criteria: criteria_names,
        generated,
        truncated,
        legs,
    })
}

/// Unbounded formal mutation score under the environment
/// solver configuration, default options.
pub fn check_mutation_score_unbounded(
    ts: &TransitionSystem,
    props: &[NamedProp],
) -> Result<UnboundedMutationReport, String> {
    let mut ic3 = Ic3Options::default();
    ic3.solver = SolverConfig::from_env()?;
    check_mutation_score_unbounded_with(ts, props, &MutationOptions::default(), &ic3)
}
