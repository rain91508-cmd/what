//! SVA vacuity / antecedent reachability (2026-12-28).
//!
//! A proven implication whose antecedent never matches is
//! vacuous: it says nothing about the consequent. Contract
//! non-vacuity already existed (`crate::contract`); this
//! module is the SVA counterpart. It extracts every
//! antecedent / branch / abort obligation from a property
//! automatically, spells each as a cover property, and
//! discharges reachability against a transition system by
//! bounded search: is there a legal trace (modulo named
//! assumptions) on which the antecedent matches, the branch
//! is taken, or the body decides without being aborted?
//!
//! Verdict discipline is the standing one: pair-required
//! (any two independent engines agreeing on a definite
//! verdict), single-engine only under explicit
//! configuration, definite disagreement a hard failure
//! (from `SolverConfig::check`). `UnreachableWithinBound`
//! is exactly that -- no witness within the unroll depth --
//! never an unbounded unreachability proof. A SAT witness
//! is replayed concretely against the transition system
//! and the evaluator before it is reported as verified.
//!
//! Nested antecedents are contextual: the cover for an
//! antecedent inside a consequent requires the outer
//! antecedent to match first (`seq #-# inner`), a branch
//! condition to hold (`cond && inner`), and no
//! disable/abort before the inner cover decides. A flat
//! antecedent cover that fires only outside its context
//! therefore does not mask vacuity.
//!
//! Boundaries, named per leg rather than silently dropped:
//! liveness antecedents (unbounded goto/repetition/delay,
//! `$past` with enable), multi-clock / `.matched` /
//! checker-packaged forms, and covers whose window does
//! not fit the unroll depth refuse by name in that leg;
//! other legs still discharge. Followed-by (`#-#`/`#=#`)
//! carries no antecedent obligation: no sequence match is
//! false there, never vacuous.

use crate::prop::{ClockEvent, NamedProp, Prop, PropExpr, PropKind, StmtForm};
use crate::smt::{Expr, Query, SolverResult};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::TransitionSystem;
use std::collections::BTreeMap;

/// What kind of vacuity obligation a leg checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VacuityKind {
    /// `seq |-> p` / `seq |=> p` / `a implies b`
    /// antecedent must match / hold.
    Antecedent,
    /// `if`/`case`/`iff` branch or side must be taken.
    Branch,
    /// `disable iff (c) p` body must decide on some
    /// attempt without `c` aborting it first.
    Disable,
    /// Abort family body must decide on some attempt
    /// without the abort condition firing first.
    Abort,
    /// Until left operand must be exercised before the
    /// release (`a && !b` reachable).
    UntilLeft,
    /// Until release must be reachable.
    UntilRelease,
    /// A `cover` statement itself must hit.
    CoverHit,
}

impl VacuityKind {
    pub fn name(self) -> &'static str {
        match self {
            VacuityKind::Antecedent => "antecedent",
            VacuityKind::Branch => "branch",
            VacuityKind::Disable => "disable",
            VacuityKind::Abort => "abort",
            VacuityKind::UntilLeft => "until-left",
            VacuityKind::UntilRelease => "until-release",
            VacuityKind::CoverHit => "cover-hit",
        }
    }
}

/// One automatically extracted vacuity obligation: a cover
/// property that must be reachable for the statement to
/// say anything at that point.
#[derive(Clone, Debug)]
pub struct VacuityObligation {
    /// Structural path, e.g.
    /// `overlap.consequent.implies.antecedent`.
    pub path: String,
    pub kind: VacuityKind,
    /// Human-readable statement of what must happen.
    pub description: String,
    /// Cover property: decided-true on some attempt iff
    /// the obligation is exercised (context included).
    pub cover: Prop,
}

/// Per-attempt form: top-level `always` / `strong always`
/// (and disable/abort over them) unwrap, as in
/// monitor/native emission and `NamedProp` attempt
/// evaluation. Expect does not unwrap.
fn attempt_prop(named: &NamedProp) -> Prop {
    if named.kind == PropKind::Expect {
        return named.prop.clone();
    }
    unwrap_always(&named.prop)
}

pub(crate) fn unwrap_always(p: &Prop) -> Prop {
    match p {
        Prop::Always(inner) | Prop::StrongAlways(inner) => (**inner).clone(),
        Prop::DisableIf(c, inner) => match inner.as_ref() {
            Prop::Always(b) | Prop::StrongAlways(b) => Prop::DisableIf(c.clone(), b.clone()),
            _ => p.clone(),
        },
        Prop::Abort(kind, c, inner) => match inner.as_ref() {
            Prop::Always(b) | Prop::StrongAlways(b) => Prop::Abort(*kind, c.clone(), b.clone()),
            _ => p.clone(),
        },
        Prop::Clocked(ev, inner) if ev.is_single_tick() => {
            Prop::Clocked(ev.clone(), Box::new(unwrap_always(inner)))
        }
        _ => p.clone(),
    }
}

/// Context a nested obligation must be exercised in.
#[derive(Clone, Debug)]
enum Context {
    /// After an antecedent match: overlap = consequent
    /// starts at the match end, else the cycle after.
    After {
        seq: Prop,
        overlap: bool,
    },
    /// Same attempt, condition holds.
    AndCond(Prop),
    /// No disable/abort condition through the cover's
    /// deciding cycle.
    NoAbort(Prop),
    /// Cover starts `lo..=hi` cycles after the attempt.
    ShiftRange(u32, u32),
    Clocked(ClockEvent),
    InChecker(String),
}

fn apply_context(ctx: &Context, cover: Prop) -> Prop {
    match ctx {
        Context::After { seq, overlap } => {
            if seq.is_sequence_form() {
                Prop::FollowedBy(*overlap, Box::new(seq.clone()), Box::new(cover))
            } else if *overlap {
                Prop::And(vec![seq.clone(), cover])
            } else {
                Prop::And(vec![seq.clone(), Prop::Next(Box::new(cover))])
            }
        }
        Context::AndCond(c) => Prop::And(vec![c.clone(), cover]),
        Context::NoAbort(c) => Prop::DisableIf(Box::new(c.clone()), Box::new(cover)),
        Context::Clocked(ev) => Prop::Clocked(ev.clone(), Box::new(cover)),
        Context::InChecker(name) => Prop::InChecker(name.clone(), Box::new(cover)),
        Context::ShiftRange(lo, hi) => {
            if *lo == 0 && *hi == 0 {
                cover
            } else if lo == hi {
                Prop::Delay(*lo, Box::new(cover))
            } else {
                Prop::DelayRange(*lo, *hi, Box::new(cover))
            }
        }
    }
}

fn emit(
    out: &mut Vec<VacuityObligation>,
    ctx: &[Context],
    path: String,
    kind: VacuityKind,
    description: String,
    cover: Prop,
) {
    let mut cover = cover;
    for c in ctx.iter().rev() {
        cover = apply_context(c, cover);
    }
    out.push(VacuityObligation {
        path,
        kind,
        description,
        cover,
    });
}

fn decided_cover(c: &Prop, p: &Prop) -> Prop {
    // Body decides (either verdict) with no abort through
    // the deciding cycle: `disable iff (c) (p or not p)`
    // hits exactly then, in evaluator, SMT hit
    // compilation, monitor, and native SVA alike.
    Prop::DisableIf(
        Box::new(c.clone()),
        Box::new(Prop::Or(vec![p.clone(), Prop::Not(Box::new(p.clone()))])),
    )
}

fn walk_expr(e: &PropExpr, path: &str, ctx: &[Context], out: &mut Vec<VacuityObligation>) {
    match e {
        PropExpr::Leaf(_) | PropExpr::Const(_) | PropExpr::SizedConst(..) => {}
        PropExpr::Neg(x)
        | PropExpr::Typed(x, ..)
        | PropExpr::BitNot(x)
        | PropExpr::Reduce(_, x)
        | PropExpr::CountOnes(x)
        | PropExpr::Past(x, _) => walk_expr(x, path, ctx, out),
        PropExpr::Bin(_, a, b) | PropExpr::Select(a, b, _) => {
            walk_expr(a, path, ctx, out);
            walk_expr(b, path, ctx, out);
        }
        PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => {
            for x in v {
                walk_expr(x, path, ctx, out);
            }
        }
        PropExpr::Ternary(c, a, b) => {
            walk(c, &format!("{path}.ternary-cond"), ctx, out);
            walk_expr(a, path, ctx, out);
            walk_expr(b, path, ctx, out);
        }
        PropExpr::PastEnabled(x, _, en) => {
            walk_expr(x, path, ctx, out);
            walk(en, &format!("{path}.past-enable"), ctx, out);
        }
    }
}

fn walk(p: &Prop, path: &str, ctx: &[Context], out: &mut Vec<VacuityObligation>) {
    let with = |c: Context| {
        let mut v = ctx.to_vec();
        v.push(c);
        v
    };
    match p {
        Prop::Leaf { .. } => {}
        Prop::ArithCmp { lhs, rhs, .. } => {
            walk_expr(lhs, path, ctx, out);
            walk_expr(rhs, path, ctx, out);
        }
        Prop::SysFn(_, e) => walk_expr(e, path, ctx, out),
        Prop::Overlap(a, b) | Prop::NonOverlap(a, b) => {
            let overlap = matches!(p, Prop::Overlap(..));
            let op = if overlap { "|->" } else { "|=>" };
            emit(
                out,
                ctx,
                format!("{path}.antecedent"),
                VacuityKind::Antecedent,
                format!("antecedent of {op} matches"),
                (**a).clone(),
            );
            walk(a, &format!("{path}.antecedent"), ctx, out);
            let inner = with(Context::After {
                seq: (**a).clone(),
                overlap,
            });
            walk(b, &format!("{path}.consequent"), &inner, out);
        }
        Prop::FollowedBy(overlap, a, b) => {
            // Existential: no match is false, never
            // vacuous -- no antecedent obligation. Nested
            // obligations in the consequent still carry
            // the match context.
            walk(a, &format!("{path}.sequence"), ctx, out);
            let inner = with(Context::After {
                seq: (**a).clone(),
                overlap: *overlap,
            });
            walk(b, &format!("{path}.consequent"), &inner, out);
        }
        Prop::Implies(a, b) => {
            emit(
                out,
                ctx,
                format!("{path}.antecedent"),
                VacuityKind::Antecedent,
                "antecedent of implies holds".into(),
                (**a).clone(),
            );
            walk(a, &format!("{path}.antecedent"), ctx, out);
            let inner = with(Context::AndCond((**a).clone()));
            walk(b, &format!("{path}.consequent"), &inner, out);
        }
        Prop::Iff(a, b) => {
            emit(
                out,
                ctx,
                format!("{path}.lhs-true"),
                VacuityKind::Branch,
                "iff left side holds".into(),
                (**a).clone(),
            );
            emit(
                out,
                ctx,
                format!("{path}.lhs-false"),
                VacuityKind::Branch,
                "iff left side does not hold".into(),
                Prop::Not(a.clone()),
            );
            walk(a, &format!("{path}.lhs"), ctx, out);
            let inner = with(Context::AndCond((**a).clone()));
            walk(b, &format!("{path}.rhs"), &inner, out);
        }
        Prop::If(c, then, els) => {
            emit(
                out,
                ctx,
                format!("{path}.then-branch"),
                VacuityKind::Branch,
                "if condition holds (then branch taken)".into(),
                (**c).clone(),
            );
            if els.is_some() {
                emit(
                    out,
                    ctx,
                    format!("{path}.else-branch"),
                    VacuityKind::Branch,
                    "if condition does not hold (else branch taken)".into(),
                    Prop::Not(c.clone()),
                );
            }
            walk(c, &format!("{path}.condition"), ctx, out);
            let inner = with(Context::AndCond((**c).clone()));
            walk(then, &format!("{path}.then"), &inner, out);
            if let Some(q) = els {
                let inner = with(Context::AndCond(Prop::Not(c.clone())));
                walk(q, &format!("{path}.else"), &inner, out);
            }
        }
        Prop::Case(e, items, default) => {
            walk_expr(e, &format!("{path}.selector"), ctx, out);
            let eq = |v: &PropExpr| Prop::ArithCmp {
                lhs: e.clone(),
                op: "==",
                rhs: v.clone(),
            };
            let mut all: Vec<Prop> = Vec::new();
            for (i, (values, body)) in items.iter().enumerate() {
                let cond = if values.len() == 1 {
                    eq(&values[0])
                } else {
                    Prop::Or(values.iter().map(&eq).collect())
                };
                all.extend(values.iter().map(&eq));
                emit(
                    out,
                    ctx,
                    format!("{path}.item[{i}]"),
                    VacuityKind::Branch,
                    format!("case item {i} selected"),
                    cond.clone(),
                );
                let inner = with(Context::AndCond(cond));
                walk(body, &format!("{path}.item[{i}]"), &inner, out);
            }
            let no_match = if all.is_empty() {
                Prop::ArithCmp {
                    lhs: PropExpr::Const(1),
                    op: "==",
                    rhs: PropExpr::Const(1),
                }
            } else if all.len() == 1 {
                Prop::Not(Box::new(all[0].clone()))
            } else {
                Prop::Not(Box::new(Prop::Or(all)))
            };
            emit(
                out,
                ctx,
                format!("{path}.default"),
                VacuityKind::Branch,
                if default.is_some() {
                    "case default selected".into()
                } else {
                    "case selector matches no item (vacuous arm)".into()
                },
                no_match.clone(),
            );
            if let Some(body) = default {
                let inner = with(Context::AndCond(no_match));
                walk(body, &format!("{path}.default"), &inner, out);
            }
        }
        Prop::DisableIf(c, body) => {
            emit(
                out,
                ctx,
                format!("{path}.not-aborted"),
                VacuityKind::Disable,
                "disable iff body decides without abort".into(),
                decided_cover(c, body),
            );
            walk(c, &format!("{path}.condition"), ctx, out);
            let inner = with(Context::NoAbort((**c).clone()));
            walk(body, &format!("{path}.body"), &inner, out);
        }
        Prop::Abort(kind, c, body) => {
            emit(
                out,
                ctx,
                format!("{path}.not-aborted"),
                VacuityKind::Abort,
                format!("{} body decides without abort", kind.name()),
                decided_cover(c, body),
            );
            walk(c, &format!("{path}.condition"), ctx, out);
            let inner = with(Context::NoAbort((**c).clone()));
            walk(body, &format!("{path}.body"), &inner, out);
        }
        Prop::Until(a, b, n) => {
            emit(
                out,
                ctx,
                format!("{path}.left"),
                VacuityKind::UntilLeft,
                "until left operand holds before release".into(),
                Prop::And(vec![(**a).clone(), Prop::Not(b.clone())]),
            );
            emit(
                out,
                ctx,
                format!("{path}.release"),
                VacuityKind::UntilRelease,
                "until release reachable within bound".into(),
                Prop::DelayRange(0, *n, b.clone()),
            );
            let inner = with(Context::ShiftRange(0, *n));
            walk(a, &format!("{path}.left"), &inner, out);
            walk(b, &format!("{path}.release"), &inner, out);
        }
        Prop::StrongUntil(a, b)
        | Prop::WeakUntil(a, b)
        | Prop::UntilWith(a, b)
        | Prop::StrongUntilWith(a, b) => {
            emit(
                out,
                ctx,
                format!("{path}.left"),
                VacuityKind::UntilLeft,
                "until left operand holds before release".into(),
                Prop::And(vec![(**a).clone(), Prop::Not(b.clone())]),
            );
            emit(
                out,
                ctx,
                format!("{path}.release"),
                VacuityKind::UntilRelease,
                "until release reachable".into(),
                (**b).clone(),
            );
            walk(a, &format!("{path}.left"), ctx, out);
            walk(b, &format!("{path}.release"), ctx, out);
        }
        Prop::And(v) | Prop::Or(v) => {
            let tag = if matches!(p, Prop::And(_)) {
                "and"
            } else {
                "or"
            };
            for (i, q) in v.iter().enumerate() {
                walk(q, &format!("{path}.{tag}[{i}]"), ctx, out);
            }
        }
        Prop::Not(q)
        | Prop::Always(q)
        | Prop::StrongAlways(q)
        | Prop::StrongEventually(q)
        | Prop::Past(q)
        | Prop::FirstMatch(q)
        | Prop::Triggered(q)
        | Prop::Matched(q)
        | Prop::SeqStrength(_, q)
        | Prop::RangedAlways(_, _, _, q)
        | Prop::RangedEventually(_, _, _, q)
        | Prop::Eventually(_, q)
        | Prop::Goto(q, ..)
        | Prop::GotoRange(q, ..)
        | Prop::GotoUnbounded(q, ..)
        | Prop::NonConsecutive(q, ..)
        | Prop::NonConsecutiveRange(q, ..)
        | Prop::Repeat(q, ..)
        | Prop::NonConsecutiveUnbounded(q, ..) => {
            walk(q, path, ctx, out);
        }
        Prop::Clocked(ev, q) => {
            if ev.is_single_tick() {
                walk(q, path, ctx, out);
            } else {
                let inner = with(Context::Clocked(ev.clone()));
                walk(q, path, &inner, out);
            }
        }
        Prop::InChecker(name, q) => {
            let inner = with(Context::InChecker(name.clone()));
            walk(q, path, &inner, out);
        }
        Prop::Next(q) => {
            let inner = with(Context::ShiftRange(1, 1));
            walk(q, path, &inner, out);
        }
        Prop::Delay(n, q) | Prop::NextTime(n, _, q) => {
            let inner = with(Context::ShiftRange(*n, *n));
            walk(q, path, &inner, out);
        }
        Prop::DelayRange(lo, hi, q) => {
            let inner = with(Context::ShiftRange(*lo, *hi));
            walk(q, path, &inner, out);
        }
        Prop::PastEnabled(q, _, en) => {
            walk(q, path, ctx, out);
            walk(en, &format!("{path}.past-enable"), ctx, out);
        }
        Prop::Intersect(a, b) | Prop::SeqAnd(a, b) | Prop::SeqOr(a, b) | Prop::Within(a, b) => {
            walk(a, &format!("{path}.lhs"), ctx, out);
            walk(b, &format!("{path}.rhs"), ctx, out);
        }
        Prop::Throughout(e, seq) => {
            walk(e, &format!("{path}.throughout"), ctx, out);
            walk(seq, &format!("{path}.sequence"), ctx, out);
        }
        Prop::Concat(a, lo, hi, b) => {
            walk(a, &format!("{path}.lhs"), ctx, out);
            // Right operand starts after a left match; the
            // shift range is the delay bound (left match
            // length itself is attempt-search slack).
            let inner = match hi {
                Some(hi) => with(Context::ShiftRange(*lo, *hi)),
                None => ctx.to_vec(),
            };
            walk(b, &format!("{path}.rhs"), &inner, out);
        }
    }
}

/// Every vacuity obligation of a property, in structural
/// order. A property with no antecedent/branch/abort/until
/// form has none: it cannot pass vacuously in this sense.
pub fn vacuity_obligations(prop: &Prop) -> Vec<VacuityObligation> {
    let mut out = Vec::new();
    walk(prop, "prop", &[], &mut out);
    out
}

/// Obligations of a named statement. A `cover` statement
/// additionally owes its own hit; top-level `always`
/// unwraps per attempt.
pub fn named_vacuity_obligations(named: &NamedProp) -> Vec<VacuityObligation> {
    let prop = attempt_prop(named);
    let mut out = Vec::new();
    if named.kind.is_cover() {
        out.push(VacuityObligation {
            path: "cover".into(),
            kind: VacuityKind::CoverHit,
            description: "cover statement hits".into(),
            cover: prop.clone(),
        });
    }
    walk(&prop, "prop", &[], &mut out);
    out
}

/// Automatic antecedent covers as named cover statements,
/// for monitor/native emission or a cover campaign:
/// `<name>.vacuity.<path>` per obligation.
pub fn vacuity_covers(named: &NamedProp) -> Vec<NamedProp> {
    let base = named.name.clone().unwrap_or_else(|| "prop".into());
    named_vacuity_obligations(named)
        .into_iter()
        .map(|o| NamedProp {
            kind: PropKind::Cover,
            form: StmtForm::Property,
            name: Some(format!("{base}.vacuity.{}", o.path)),
            prop: o.cover,
            action: None,
        })
        .collect()
}

/// Discharge status of one vacuity leg.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VacuityStatus {
    /// Witness trace exists within the bound
    /// (pair-required SAT, or single-engine under
    /// explicit configuration).
    Reachable,
    /// No witness within the unroll depth
    /// (pair-required UNSAT). Bounded verdict only.
    UnreachableWithinBound,
    /// No counted verdict: Unknown legs, absent solvers,
    /// or a single definite leg under pair-required.
    Unknown,
    /// This leg cannot discharge on the SMT route,
    /// named; other legs still ran.
    Refused(String),
}

impl VacuityStatus {
    pub fn name(&self) -> &'static str {
        match self {
            VacuityStatus::Reachable => "reachable",
            VacuityStatus::UnreachableWithinBound => "unreachable-within-bound",
            VacuityStatus::Unknown => "unknown",
            VacuityStatus::Refused(_) => "refused",
        }
    }
}

/// One discharged vacuity leg.
#[derive(Clone, Debug)]
pub struct VacuityLeg {
    pub obligation: VacuityObligation,
    pub status: VacuityStatus,
    pub results: Vec<SolverResult>,
    /// Attempt cycle of the replay-verified witness.
    pub witness_attempt: Option<usize>,
    /// Leaf rows of the replay-verified witness trace.
    pub witness_rows: Option<Vec<BTreeMap<String, u128>>>,
}

/// Vacuity report for one named statement.
#[derive(Clone, Debug)]
pub struct VacuityReport {
    pub name: String,
    pub kind: PropKind,
    pub depth: usize,
    /// Named assumptions the search ran modulo.
    pub assumptions: Vec<String>,
    /// Satisfiability of the assumption set itself over
    /// the bound, when assumptions were given: an
    /// unsatisfiable assumption set makes every leg
    /// unreachable and the statement vacuous by
    /// assumption, which this names separately.
    pub assumption_status: Option<VacuityStatus>,
    pub legs: Vec<VacuityLeg>,
}

impl VacuityReport {
    /// Every obligation reachable (and assumptions
    /// satisfiable). A statement with no obligations is
    /// non-vacuous in this sense by construction.
    pub fn non_vacuous(&self) -> bool {
        self.assumption_status
            .as_ref()
            .is_none_or(|s| *s == VacuityStatus::Reachable)
            && self
                .legs
                .iter()
                .all(|l| l.status == VacuityStatus::Reachable)
    }
    /// Some obligation unreachable within the bound, or
    /// the assumption set unsatisfiable within it.
    pub fn vacuous(&self) -> bool {
        self.assumption_status
            .as_ref()
            .is_some_and(|s| *s == VacuityStatus::UnreachableWithinBound)
            || self
                .legs
                .iter()
                .any(|l| l.status == VacuityStatus::UnreachableWithinBound)
    }
    pub fn summary(&self) -> String {
        let reachable = self
            .legs
            .iter()
            .filter(|l| l.status == VacuityStatus::Reachable)
            .count();
        format!(
            "{} ({}): vacuity {}/{} reachable within depth {}{}{}",
            self.name,
            self.kind.name(),
            reachable,
            self.legs.len(),
            self.depth,
            if self.legs.is_empty() {
                " (no antecedent/branch obligations)"
            } else {
                ""
            },
            match &self.assumption_status {
                Some(s) => format!("; assumptions {}", s.name()),
                None => String::new(),
            }
        )
    }
    pub fn render(&self) -> String {
        let mut s = self.summary();
        s.push('\n');
        for leg in &self.legs {
            s.push_str(&format!(
                "  [{}] {} {}: {}",
                leg.status.name(),
                leg.obligation.kind.name(),
                leg.obligation.path,
                leg.obligation.description
            ));
            if let VacuityStatus::Refused(e) = &leg.status {
                s.push_str(&format!(" ({e})"));
            }
            if let Some(t) = leg.witness_attempt {
                s.push_str(&format!(" (witness attempt {t}, replay-verified)"));
            }
            s.push('\n');
        }
        s
    }
}

/// Minimum attempt cycle at which a cover/assumption can
/// decide: `$past` and history system functions need
/// cycles before the attempt, `.triggered` needs its
/// sequence window. Attempts before this are undecided,
/// never hits, so the search starts here instead of
/// refusing the whole leg on a cycle-0 history error.
pub(crate) fn history_need(p: &Prop) -> usize {
    use crate::prop::SysFn;
    match p {
        Prop::Leaf { .. } => 0,
        Prop::ArithCmp { lhs, rhs, .. } => lhs.past_depth().max(rhs.past_depth()) as usize,
        Prop::SysFn(kind, e) => {
            let hist = match kind {
                SysFn::Rose | SysFn::Fell | SysFn::Stable | SysFn::Changed => 1,
                _ => 0,
            };
            hist + e.past_depth() as usize
        }
        Prop::Past(q) => 1 + history_need(q),
        Prop::Triggered(q) => q.window().unwrap_or(0) as usize,
        Prop::Next(q) => history_need(q).saturating_sub(1),
        Prop::Delay(n, q) | Prop::NextTime(n, _, q) => history_need(q).saturating_sub(*n as usize),
        Prop::DelayRange(lo, _, q) => history_need(q).saturating_sub(*lo as usize),
        Prop::And(v) | Prop::Or(v) => v.iter().map(history_need).max().unwrap_or(0),
        Prop::Not(q)
        | Prop::Always(q)
        | Prop::StrongAlways(q)
        | Prop::StrongEventually(q)
        | Prop::FirstMatch(q)
        | Prop::Matched(q)
        | Prop::SeqStrength(_, q)
        | Prop::RangedAlways(_, _, _, q)
        | Prop::RangedEventually(_, _, _, q)
        | Prop::Eventually(_, q)
        | Prop::Goto(q, ..)
        | Prop::GotoRange(q, ..)
        | Prop::GotoUnbounded(q, ..)
        | Prop::NonConsecutive(q, ..)
        | Prop::NonConsecutiveRange(q, ..)
        | Prop::Repeat(q, ..)
        | Prop::NonConsecutiveUnbounded(q, ..)
        | Prop::Clocked(_, q)
        | Prop::InChecker(_, q) => history_need(q),
        Prop::PastEnabled(q, n, en) => {
            // At least n cycles before the attempt for
            // n enabled ticks to exist, plus operand
            // history at the selected tick.
            *n as usize + history_need(q).max(history_need(en))
        }
        Prop::Overlap(a, b)
        | Prop::NonOverlap(a, b)
        | Prop::FollowedBy(_, a, b)
        | Prop::Implies(a, b)
        | Prop::Iff(a, b)
        | Prop::DisableIf(a, b)
        | Prop::Abort(_, a, b)
        | Prop::Until(a, b, _)
        | Prop::StrongUntil(a, b)
        | Prop::WeakUntil(a, b)
        | Prop::UntilWith(a, b)
        | Prop::StrongUntilWith(a, b)
        | Prop::Intersect(a, b)
        | Prop::Throughout(a, b)
        | Prop::Within(a, b)
        | Prop::SeqAnd(a, b)
        | Prop::SeqOr(a, b)
        | Prop::Concat(a, _, _, b) => history_need(a).max(history_need(b)),
        Prop::If(c, then, els) => history_need(c)
            .max(history_need(then))
            .max(els.as_ref().map_or(0, |q| history_need(q))),
        Prop::Case(e, items, default) => {
            let mut m = e.past_depth() as usize;
            for (values, body) in items {
                for v in values {
                    m = m.max(v.past_depth() as usize);
                }
                m = m.max(history_need(body));
            }
            if let Some(body) = default {
                m = m.max(history_need(body));
            }
            m
        }
    }
}

fn counted_status(cfg: &SolverConfig, results: &[SolverResult]) -> VacuityStatus {
    let sat = results.iter().filter(|r| r.is_sat()).count();
    let unsat = results.iter().filter(|r| r.is_unsat()).count();
    let need = match cfg.policy {
        AgreementPolicy::PairRequired => 2,
        AgreementPolicy::SingleEngine => 1,
    };
    match (sat, unsat) {
        (n, 0) if n >= need => VacuityStatus::Reachable,
        (0, n) if n >= need => VacuityStatus::UnreachableWithinBound,
        _ => VacuityStatus::Unknown,
    }
}

/// Assumption expressions over the unroll: each assumption
/// asserted at every attempt whose window fits the depth
/// (top-level always unwraps per attempt first).
fn assumption_exprs(
    ts: &TransitionSystem,
    assumptions: &[Prop],
    depth: usize,
) -> Result<Vec<Expr>, String> {
    let mut out = Vec::new();
    for a in assumptions {
        let a = unwrap_always(a);
        let w = a.window().ok_or_else(|| {
            "vacuity: liveness assumption has no finite SMT window (refused by name; bounded assumptions only on this route)"
                .to_string()
        })? as usize;
        if w >= depth {
            return Err(format!(
                "vacuity: assumption window {w} does not fit unroll depth {depth} (refused by name; increase depth)"
            ));
        }
        for t in history_need(&a)..depth - w {
            out.push(a.compile_at(ts, t, depth)?);
        }
    }
    Ok(out)
}

/// Replay a SAT model concretely: leaf rows per cycle,
/// legality checked, cover hit searched. None when the
/// model does not replay to a hit (don't-care omission),
/// in which case the leg keeps its solver verdict but no
/// verified witness is claimed.
fn replay_witness(
    ts: &TransitionSystem,
    cover: &Prop,
    depth: usize,
    model: &BTreeMap<String, u128>,
) -> Option<(usize, Vec<BTreeMap<String, u128>>)> {
    let inputs = ts.witness_inputs(model, depth);
    let mut state = ts.initial_state();
    let mut rows = Vec::new();
    for t in 0..depth {
        let (env, next, _outputs, legal, _violated) = ts.eval_tick(&state, &inputs[t]);
        if !legal {
            return None;
        }
        rows.push(
            ts.leaves
                .iter()
                .map(|(n, e)| (n.clone(), e.eval(&env)))
                .collect::<BTreeMap<_, _>>(),
        );
        state = next;
    }
    let bound = cover.bind_leaf_widths(&Prop::ts_leaf_widths(ts));
    for t in 0..depth {
        if bound.eval(&rows, t) == Some(true) {
            return Some((t, rows));
        }
    }
    None
}

/// Bounded vacuity discharge for one named statement,
/// modulo `assumptions` (asserted at every fitting
/// attempt), under an explicit solver configuration.
pub fn check_vacuity_with(
    ts: &TransitionSystem,
    named: &NamedProp,
    depth: usize,
    assumptions: &[Prop],
    cfg: &SolverConfig,
) -> Result<VacuityReport, String> {
    if depth == 0 {
        return Err("vacuity: unroll depth 0 (refused by name; depth >= 1)".into());
    }
    named.validate_form()?;
    let assume_exprs = assumption_exprs(ts, assumptions, depth)?;
    let assumption_status = if assumptions.is_empty() {
        None
    } else {
        let mut q = Query::new();
        ts.unroll(&mut q, depth);
        for e in &assume_exprs {
            q.assert(e.clone());
        }
        let results = cfg.check(&q)?;
        Some(counted_status(cfg, &results))
    };
    let obligations = named_vacuity_obligations(named);
    let mut legs = Vec::new();
    for obligation in obligations {
        let cover = &obligation.cover;
        let leg = match cover.window() {
            None => VacuityLeg {
                status: VacuityStatus::Refused(
                    cover.compile_hit_at(ts, 0, depth).err().unwrap_or_else(|| {
                        "liveness cover has no finite window (refused by name)".into()
                    }),
                ),
                obligation,
                results: Vec::new(),
                witness_attempt: None,
                witness_rows: None,
            },
            Some(w) => {
                let w = w as usize;
                let first = history_need(cover);
                let attempts: Vec<usize> = if named.kind == PropKind::Expect {
                    if w < depth && first == 0 {
                        vec![0]
                    } else {
                        Vec::new()
                    }
                } else if w < depth && first < depth - w {
                    (first..depth - w).collect()
                } else {
                    Vec::new()
                };
                if attempts.is_empty() {
                    VacuityLeg {
                        status: VacuityStatus::Refused(format!(
                            "cover window {w} does not fit unroll depth {depth} (refused by name; increase depth)"
                        )),
                        obligation,
                        results: Vec::new(),
                        witness_attempt: None,
                        witness_rows: None,
                    }
                } else {
                    let hits: Result<Vec<Expr>, String> = attempts
                        .iter()
                        .map(|t| cover.compile_hit_at(ts, *t, depth))
                        .collect();
                    match hits {
                        Err(e) => VacuityLeg {
                            status: VacuityStatus::Refused(e),
                            obligation,
                            results: Vec::new(),
                            witness_attempt: None,
                            witness_rows: None,
                        },
                        Ok(hits) => {
                            let mut q = Query::new();
                            ts.unroll(&mut q, depth);
                            for e in &assume_exprs {
                                q.assert(e.clone());
                            }
                            q.assert(Expr::or(hits));
                            let results = cfg.check(&q)?;
                            let status = counted_status(cfg, &results);
                            let (witness_attempt, witness_rows) =
                                if status == VacuityStatus::Reachable {
                                    results
                                        .iter()
                                        .filter_map(|r| r.model())
                                        .find_map(|m| replay_witness(ts, cover, depth, m))
                                        .map(|(t, rows)| (Some(t), Some(rows)))
                                        .unwrap_or((None, None))
                                } else {
                                    (None, None)
                                };
                            VacuityLeg {
                                obligation,
                                status,
                                results,
                                witness_attempt,
                                witness_rows,
                            }
                        }
                    }
                }
            }
        };
        legs.push(leg);
    }
    Ok(VacuityReport {
        name: named.name.clone().unwrap_or_else(|| "prop".into()),
        kind: named.kind,
        depth,
        assumptions: (0..assumptions.len())
            .map(|i| format!("assumption[{i}]"))
            .collect(),
        assumption_status,
        legs,
    })
}

/// Bounded vacuity discharge under the environment solver
/// configuration, no assumptions.
pub fn check_vacuity(
    ts: &TransitionSystem,
    named: &NamedProp,
    depth: usize,
) -> Result<VacuityReport, String> {
    let cfg = SolverConfig::from_env()?;
    check_vacuity_with(ts, named, depth, &[], &cfg)
}

/// Whole `sva!` block: every statement checked modulo the
/// block's other `assume`/`restrict` statements.
pub fn check_vacuity_block(
    ts: &TransitionSystem,
    props: &[NamedProp],
    depth: usize,
) -> Result<Vec<VacuityReport>, String> {
    let cfg = SolverConfig::from_env()?;
    let mut out = Vec::new();
    for (i, named) in props.iter().enumerate() {
        let assumptions: Vec<Prop> = props
            .iter()
            .enumerate()
            .filter(|(j, p)| *j != i && matches!(p.kind, PropKind::Assume | PropKind::Restrict))
            .map(|(_, p)| p.prop.clone())
            .collect();
        let mut report = check_vacuity_with(ts, named, depth, &assumptions, &cfg)?;
        report.assumptions = props
            .iter()
            .enumerate()
            .filter(|(j, p)| *j != i && matches!(p.kind, PropKind::Assume | PropKind::Restrict))
            .map(|(_, p)| p.name.clone().unwrap_or_else(|| p.kind.name().to_string()))
            .collect();
        out.push(report);
    }
    Ok(out)
}

/// Concrete-trace vacuity: per obligation, attempts and
/// cover hits over leaf rows. Zero hits is vacuous *on
/// this trace* (the formal route above decides
/// reachability); the differential gate between the two
/// is the replay-verified witness.
#[derive(Clone, Debug)]
pub struct TraceVacuityLeg {
    pub obligation: VacuityObligation,
    pub attempts: usize,
    pub hits: usize,
}

#[derive(Clone, Debug)]
pub struct TraceVacuityReport {
    pub name: String,
    pub legs: Vec<TraceVacuityLeg>,
}

impl TraceVacuityReport {
    pub fn vacuous_on_trace(&self) -> bool {
        self.legs.iter().any(|l| l.hits == 0)
    }
    pub fn summary(&self) -> String {
        let hit = self.legs.iter().filter(|l| l.hits > 0).count();
        format!(
            "{}: trace vacuity {}/{} obligations hit",
            self.name,
            hit,
            self.legs.len()
        )
    }
}

pub fn trace_vacuity(named: &NamedProp, rows: &[BTreeMap<String, u128>]) -> TraceVacuityReport {
    let attempts: Vec<usize> = if named.kind == PropKind::Expect {
        if rows.is_empty() {
            Vec::new()
        } else {
            vec![0]
        }
    } else {
        (0..rows.len()).collect()
    };
    let legs = named_vacuity_obligations(named)
        .into_iter()
        .map(|obligation| {
            let hits = attempts
                .iter()
                .filter(|t| obligation.cover.eval(rows, **t) == Some(true))
                .count();
            TraceVacuityLeg {
                obligation,
                attempts: attempts.len(),
                hits,
            }
        })
        .collect();
    TraceVacuityReport {
        name: named.name.clone().unwrap_or_else(|| "prop".into()),
        legs,
    }
}
