//! Büchi product for general LTL (2026-12-28).
//!
//! The ranking discharge in `crate::ltl` proves
//! eventually-shaped goals, but nested liveness under
//! fairness -- `always s_eventually grant` assuming
//! `always s_eventually en`, response under contention,
//! `G F` combinations ranking cannot shape -- needs the
//! standard construction: a Büchi automaton for the
//! counterexample language `¬φ ∧ fairness`, producted
//! with the transition system. An accepting product run
//! is exactly an infinite legal trace that satisfies
//! every fairness assumption and violates `φ`, so
//! product emptiness is the proof obligation and an
//! accepting lasso is a counterexample loop.
//!
//! Construction, all in this module, no new dependency:
//!
//! - `φ` and each fairness assumption translate to LTL
//!   over boolean atoms (window-0 leaf/arithmetic/
//!   `$onehot`-family propositions; history forms such as
//!   `$past`/`$rose`/`.triggered` and sequence forms such
//!   as goto/repetition/concatenation refuse by name --
//!   they have no one-tick atom meaning). Bounded
//!   temporal forms expand (`##[m:n]`, bounded
//!   eventually/until, ranged always/eventually);
//!   `s_eventually`/`always`/`s_until`/`until`/
//!   `until_with` nest unrestricted.
//! - The negated formula `¬φ ∧ fairness` goes to
//!   negation normal form over `X`/`U`/`R`, and a
//!   tableau (elementary-set) construction gives a
//!   generalized Büchi automaton: one acceptance set
//!   per `U` subformula, visited exactly when that
//!   eventuality is fulfilled or no longer pending.
//! - Degeneralization folds the acceptance sets into a
//!   phase counter. A transition *wraps* when it
//!   completes a full cycle through every acceptance
//!   set; a run is accepting iff it wraps infinitely
//!   often. With no `U` subformula (safety-shaped
//!   counterexample language) every transition wraps.
//! - Only tableau states reachable from an initial
//!   state are kept. Closure/state/transition caps
//!   refuse by name instead of exploding.
//!
//! Two discharge routes over the product:
//!
//! - `prove_ltl_buchi`: emptiness by acceptance
//!   ranking. The user supplies a product invariant
//!   `inv` and integer `rank`, both over transition-
//!   system state plus the automaton state variable
//!   `__buchi_state` (`BUCHI_STATE_VAR`). Obligations,
//!   each pair-required (both engines UNSAT):
//!   invariant base/step over product transitions,
//!   each rank component bounded below under the
//!   invariant, the rank tuple strictly decreases
//!   lexicographically on wrapping transitions, and
//!   does not increase lexicographically on
//!   non-wrapping transitions. An accepting run would
//!   wrap infinitely often and decrease the tuple
//!   infinitely often without ever increasing it --
//!   impossible over bounded-below integers. A tuple
//!   (rather than one integer) matters: a wrapping
//!   tick may be a waiting tick where the progress
//!   measure is static but the degeneralization phase
//!   resets, so `(progress, phase)` is the typical
//!   shape. Acceptance sets are ordered with
//!   atom eventualities (`U(true, en)` from a fairness
//!   assumption `G F en`) last, so the wrapping tick
//!   is gated on that atom when one is present. Fairness assumptions
//!   are named inputs, listed in the verdict; nothing
//!   here proves the environment fair. This is the
//!   general-formula analogue of the ranking discharge:
//!   the formula shape is unrestricted, the invariant
//!   and rank are still the user's proof burden.
//! - `find_lasso_counterexample`: bounded accepting-
//!   lasso search (prefix + loop, loop state repeats,
//!   a wrapping transition inside the loop). A SAT
//!   model is concretely replayed against the
//!   transition system and the automaton before it is
//!   reported, so a reported counterexample is verified
//!   regardless of which engine found it. Both engines
//!   UNSAT means no lasso within the bound -- that is
//!   not a proof, and the verdict says so by name.

use crate::ltl::{LivenessObligation, LivenessProof};
use crate::prop::{Prop, PropExpr, SysFn};
use crate::smt::{check_both, Expr, Query};
use crate::ts::TransitionSystem;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Name of the automaton-state variable in product
/// invariant/rank expressions.
pub const BUCHI_STATE_VAR: &str = "__buchi_state";

const MAX_CLOSURE: usize = 20;
const MAX_STATES: usize = 4096;
const MAX_TRANSITIONS: usize = 65536;

/// LTL in negation normal form over signed atoms.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ltl {
    True,
    False,
    Atom(usize, bool),
    And(Vec<Ltl>),
    Or(Vec<Ltl>),
    X(Box<Ltl>),
    U(Box<Ltl>, Box<Ltl>),
    R(Box<Ltl>, Box<Ltl>),
}

fn negate(f: &Ltl) -> Ltl {
    match f {
        Ltl::True => Ltl::False,
        Ltl::False => Ltl::True,
        Ltl::Atom(i, s) => Ltl::Atom(*i, !s),
        Ltl::And(v) => Ltl::Or(v.iter().map(negate).collect()),
        Ltl::Or(v) => Ltl::And(v.iter().map(negate).collect()),
        Ltl::X(p) => Ltl::X(Box::new(negate(p))),
        Ltl::U(a, b) => Ltl::R(Box::new(negate(a)), Box::new(negate(b))),
        Ltl::R(a, b) => Ltl::U(Box::new(negate(a)), Box::new(negate(b))),
    }
}

fn and_of(v: Vec<Ltl>) -> Ltl {
    let mut out = Vec::new();
    for f in v {
        match f {
            Ltl::True => {}
            Ltl::False => return Ltl::False,
            Ltl::And(inner) => out.extend(inner),
            f => out.push(f),
        }
    }
    match out.len() {
        0 => Ltl::True,
        1 => out.pop().unwrap(),
        _ => Ltl::And(out),
    }
}

fn or_of(v: Vec<Ltl>) -> Ltl {
    let mut out = Vec::new();
    for f in v {
        match f {
            Ltl::False => {}
            Ltl::True => return Ltl::True,
            Ltl::Or(inner) => out.extend(inner),
            f => out.push(f),
        }
    }
    match out.len() {
        0 => Ltl::False,
        1 => out.pop().unwrap(),
        _ => Ltl::Or(out),
    }
}

fn x_n(n: u32, f: Ltl) -> Ltl {
    let mut out = f;
    for _ in 0..n {
        out = Ltl::X(Box::new(out));
    }
    out
}

/// One-tick atom check for arithmetic expressions:
/// no `$past` history anywhere, ternary conditions
/// themselves one-tick.
fn expr_one_tick(e: &PropExpr) -> bool {
    match e {
        PropExpr::Leaf(_) | PropExpr::Const(_) | PropExpr::SizedConst(..) => true,
        PropExpr::Neg(a)
        | PropExpr::Typed(a, ..)
        | PropExpr::BitNot(a)
        | PropExpr::Reduce(_, a)
        | PropExpr::CountOnes(a) => expr_one_tick(a),
        PropExpr::Bin(_, a, b) => expr_one_tick(a) && expr_one_tick(b),
        PropExpr::Select(a, b, _) => expr_one_tick(a) && expr_one_tick(b),
        PropExpr::Concat(v) | PropExpr::StreamConcat(_, _, v) => v.iter().all(expr_one_tick),
        PropExpr::Ternary(c, a, b) => {
            matches!(
                &**c,
                Prop::Leaf { .. } | Prop::ArithCmp { .. } | Prop::SysFn(..)
            ) && expr_one_tick(a)
                && expr_one_tick(b)
        }
        PropExpr::Past(..) | PropExpr::PastEnabled(..) => false,
    }
}

struct Conv {
    atoms: Vec<Prop>,
}

impl Conv {
    fn atom(&mut self, p: &Prop, neg: bool) -> Ltl {
        let idx = match self.atoms.iter().position(|a| a == p) {
            Some(i) => i,
            None => {
                self.atoms.push(p.clone());
                self.atoms.len() - 1
            }
        };
        Ltl::Atom(idx, !neg)
    }

    fn refuse(&self, what: &str) -> String {
        format!(
            "Büchi product: {what} has no general-LTL atom/temporal meaning (refused by name; supported: boolean atoms, and/or/not/implies/iff/if/case, ##n/##[m:n], bounded eventually/until, ranged always/eventually, s_eventually/always/s_until/until/until_with nesting, |->/|=> over LTL operands)"
        )
    }

    /// Translate `p` (or its negation when `neg`) to NNF.
    fn conv(&mut self, p: &Prop, neg: bool) -> Result<Ltl, String> {
        let out = match p {
            Prop::Leaf { .. } => return Ok(self.atom(p, neg)),
            Prop::ArithCmp { lhs, rhs, .. } => {
                if expr_one_tick(lhs) && expr_one_tick(rhs) {
                    return Ok(self.atom(p, neg));
                }
                return Err(self.refuse("arithmetic comparison with $past history"));
            }
            Prop::SysFn(kind, e) => match kind {
                SysFn::OneHot | SysFn::OneHot0 | SysFn::IsUnknown => {
                    if expr_one_tick(e) {
                        return Ok(self.atom(p, neg));
                    }
                    return Err(self.refuse("system function with $past history operand"));
                }
                _ => {
                    return Err(
                        self.refuse(&format!("{} (sampled-value history function)", kind.name()))
                    )
                }
            },
            Prop::Not(q) => return self.conv(q, !neg),
            Prop::And(v) => {
                let parts: Result<Vec<Ltl>, String> =
                    v.iter().map(|q| self.conv(q, false)).collect();
                and_of(parts?)
            }
            Prop::Or(v) => {
                let parts: Result<Vec<Ltl>, String> =
                    v.iter().map(|q| self.conv(q, false)).collect();
                or_of(parts?)
            }
            Prop::Next(q) => Ltl::X(Box::new(self.conv(q, false)?)),
            Prop::Delay(n, q) => {
                if *n > 64 {
                    return Err(
                        self.refuse(&format!("delay ##{n} beyond the Büchi expansion cap 64"))
                    );
                }
                x_n(*n, self.conv(q, false)?)
            }
            Prop::DelayRange(m, n, q) => {
                if *n > 64 || n < m {
                    return Err(self.refuse(&format!(
                        "delay range ##[{m}:{n}] beyond the Büchi expansion cap 64"
                    )));
                }
                let base = self.conv(q, false)?;
                or_of((*m..=*n).map(|k| x_n(k, base.clone())).collect())
            }
            Prop::Eventually(n, q) => {
                if *n > 64 {
                    return Err(self.refuse(&format!(
                        "bounded eventually [{n}] beyond the Büchi expansion cap 64"
                    )));
                }
                let base = self.conv(q, false)?;
                or_of((0..=*n).map(|k| x_n(k, base.clone())).collect())
            }
            Prop::Until(a, b, n) => {
                if *n > 32 {
                    return Err(self.refuse(&format!(
                        "bounded until [{n}] beyond the Büchi expansion cap 32"
                    )));
                }
                let fa = self.conv(a, false)?;
                let fb = self.conv(b, false)?;
                or_of(
                    (0..=*n)
                        .map(|k| {
                            let mut parts: Vec<Ltl> = (0..k).map(|j| x_n(j, fa.clone())).collect();
                            parts.push(x_n(k, fb.clone()));
                            and_of(parts)
                        })
                        .collect(),
                )
            }
            Prop::Always(q) | Prop::StrongAlways(q) => {
                Ltl::R(Box::new(Ltl::False), Box::new(self.conv(q, false)?))
            }
            Prop::StrongEventually(q) => {
                Ltl::U(Box::new(Ltl::True), Box::new(self.conv(q, false)?))
            }
            Prop::StrongUntil(a, b) => Ltl::U(
                Box::new(self.conv(a, false)?),
                Box::new(self.conv(b, false)?),
            ),
            Prop::WeakUntil(a, b) => {
                let fa = self.conv(a, false)?;
                let fb = self.conv(b, false)?;
                or_of(vec![
                    Ltl::U(Box::new(fa.clone()), Box::new(fb)),
                    Ltl::R(Box::new(Ltl::False), Box::new(fa)),
                ])
            }
            Prop::UntilWith(a, b) => {
                let both = Prop::And(vec![(**a).clone(), (**b).clone()]);
                let weak = Prop::WeakUntil(a.clone(), Box::new(both));
                return self.conv(&weak, neg);
            }
            Prop::StrongUntilWith(a, b) => {
                let both = Prop::And(vec![(**a).clone(), (**b).clone()]);
                let strong = Prop::StrongUntil(a.clone(), Box::new(both));
                return self.conv(&strong, neg);
            }
            Prop::RangedAlways(m, hi, strong, q) => {
                let base = self.conv(q, false)?;
                match hi {
                    Some(n) => {
                        if *n > 64 || n < m {
                            return Err(self.refuse(&format!(
                                "ranged always [{m}:{n}] beyond the Büchi expansion cap 64"
                            )));
                        }
                        and_of((*m..=*n).map(|k| x_n(k, base.clone())).collect())
                    }
                    None => {
                        if *strong {
                            return Err(self.refuse(
                                "s_always [m:$] (IEEE-illegal unbounded strong ranged always)",
                            ));
                        }
                        x_n(*m, Ltl::R(Box::new(Ltl::False), Box::new(base)))
                    }
                }
            }
            Prop::RangedEventually(m, hi, strong, q) => {
                let base = self.conv(q, false)?;
                match hi {
                    Some(n) => {
                        if *n > 64 || n < m {
                            return Err(self.refuse(&format!(
                                "ranged eventually [{m}:{n}] beyond the Büchi expansion cap 64"
                            )));
                        }
                        or_of((*m..=*n).map(|k| x_n(k, base.clone())).collect())
                    }
                    None => {
                        if !*strong {
                            return Err(self.refuse(
                                "eventually [m:$] (IEEE-illegal unbounded weak ranged eventually)",
                            ));
                        }
                        x_n(*m, Ltl::U(Box::new(Ltl::True), Box::new(base)))
                    }
                }
            }
            Prop::NextTime(n, _, q) => {
                if *n > 64 {
                    return Err(
                        self.refuse(&format!("nexttime [{n}] beyond the Büchi expansion cap 64"))
                    );
                }
                x_n(*n, self.conv(q, false)?)
            }
            Prop::Overlap(a, b) => {
                let fa = self.conv(a, false)?;
                let fb = self.conv(b, false)?;
                or_of(vec![negate(&fa), fb])
            }
            Prop::NonOverlap(a, b) => {
                let fa = self.conv(a, false)?;
                let fb = self.conv(b, false)?;
                or_of(vec![negate(&fa), Ltl::X(Box::new(fb))])
            }
            Prop::Implies(a, b) => {
                let fa = self.conv(a, false)?;
                let fb = self.conv(b, false)?;
                or_of(vec![negate(&fa), fb])
            }
            Prop::Iff(a, b) => {
                let fa = self.conv(a, false)?;
                let fb = self.conv(b, false)?;
                and_of(vec![
                    or_of(vec![negate(&fa), fb.clone()]),
                    or_of(vec![negate(&fb), fa]),
                ])
            }
            Prop::If(c, p, q) => {
                let fc = self.conv(c, false)?;
                let fp = self.conv(p, false)?;
                let fq = match q {
                    Some(q) => self.conv(q, false)?,
                    None => Ltl::True,
                };
                and_of(vec![or_of(vec![negate(&fc), fp]), or_of(vec![fc, fq])])
            }
            Prop::Case(e, items, default) => {
                if !expr_one_tick(e) {
                    return Err(self.refuse("case scrutinee with $past history"));
                }
                let mut parts = Vec::new();
                let mut earlier: Vec<Ltl> = Vec::new();
                for (values, body) in items {
                    let mut matches = Vec::new();
                    for v in values {
                        if !expr_one_tick(v) {
                            return Err(self.refuse("case item value with $past history"));
                        }
                        let eq = Prop::ArithCmp {
                            lhs: e.clone(),
                            op: "==",
                            rhs: v.clone(),
                        };
                        matches.push(self.atom(&eq, false));
                    }
                    let m = or_of(matches);
                    let selected = and_of(
                        std::iter::once(m.clone())
                            .chain(earlier.iter().map(|x| negate(x)))
                            .collect(),
                    );
                    let fb = self.conv(body, false)?;
                    parts.push(or_of(vec![negate(&selected), fb]));
                    earlier.push(m);
                }
                if let Some(d) = default {
                    let none = and_of(earlier.iter().map(|x| negate(x)).collect());
                    let fd = self.conv(d, false)?;
                    parts.push(or_of(vec![negate(&none), fd]));
                }
                and_of(parts)
            }
            Prop::Clocked(ev, q) => {
                if ev.is_single_tick() {
                    return self.conv(q, neg);
                }
                return Err(self.refuse(&format!("multi-clock clocking event {}", ev.to_sv())));
            }
            Prop::FollowedBy(..) => return Err(self.refuse("followed-by #-#/#=# sequence form")),
            Prop::DisableIf(..) => return Err(self.refuse("disable iff abort form")),
            Prop::Abort(..) => return Err(self.refuse("accept_on/reject_on abort form")),
            Prop::SeqStrength(..) => return Err(self.refuse("strong/weak sequence form")),
            Prop::Past(_) | Prop::PastEnabled(..) => return Err(self.refuse("$past history form")),
            Prop::Goto(..)
            | Prop::GotoRange(..)
            | Prop::GotoUnbounded(..)
            | Prop::NonConsecutive(..)
            | Prop::NonConsecutiveRange(..)
            | Prop::NonConsecutiveUnbounded(..) => {
                return Err(self.refuse("goto/non-consecutive repetition sequence form"))
            }
            Prop::Intersect(..)
            | Prop::Throughout(..)
            | Prop::Within(..)
            | Prop::FirstMatch(..)
            | Prop::Repeat(..)
            | Prop::SeqAnd(..)
            | Prop::SeqOr(..)
            | Prop::Concat(..) => return Err(self.refuse("sequence-operator form")),
            Prop::Triggered(_) => return Err(self.refuse(".triggered history form")),
            Prop::Matched(_) => return Err(self.refuse(".matched multi-clock form")),
            Prop::InChecker(name, _) => {
                return Err(self.refuse(&format!("checker `{name}` packaging")))
            }
        };
        Ok(if neg { negate(&out) } else { out })
    }
}

fn render(f: &Ltl) -> String {
    match f {
        Ltl::True => "true".into(),
        Ltl::False => "false".into(),
        Ltl::Atom(i, true) => format!("atom{i}"),
        Ltl::Atom(i, false) => format!("!atom{i}"),
        Ltl::And(v) => format!(
            "({})",
            v.iter().map(render).collect::<Vec<_>>().join(" && ")
        ),
        Ltl::Or(v) => format!(
            "({})",
            v.iter().map(render).collect::<Vec<_>>().join(" || ")
        ),
        Ltl::X(p) => format!("X {}", render(p)),
        Ltl::U(a, b) => format!("({} U {})", render(a), render(b)),
        Ltl::R(a, b) => format!("({} R {})", render(a), render(b)),
    }
}

fn collect_closure(f: &Ltl, out: &mut BTreeSet<Ltl>) {
    if !out.insert(f.clone()) {
        return;
    }
    match f {
        Ltl::Atom(i, _) => {
            out.insert(Ltl::Atom(*i, true));
            out.insert(Ltl::Atom(*i, false));
        }
        Ltl::And(v) | Ltl::Or(v) => {
            for c in v {
                collect_closure(c, out);
            }
        }
        Ltl::X(p) => collect_closure(p, out),
        Ltl::U(a, b) | Ltl::R(a, b) => {
            collect_closure(a, out);
            collect_closure(b, out);
        }
        Ltl::True | Ltl::False => {}
    }
}

/// One degeneralized Büchi state.
#[derive(Clone, Debug)]
pub struct BuchiState {
    /// Degeneralization phase: index of the next
    /// acceptance set to visit.
    pub phase: usize,
    /// Atom valuation this state requires on its cycle,
    /// in `BuchiAutomaton::atoms` order.
    pub atom_values: Vec<bool>,
    /// Which generalized acceptance sets this state
    /// belongs to (one per `U` subformula).
    pub acceptance_sets: Vec<bool>,
    /// Tableau formulas true in this state, rendered.
    pub formulas: Vec<String>,
}

/// Büchi automaton accepting exactly the infinite
/// traces that violate the property and satisfy every
/// fairness assumption it was built from.
#[derive(Clone, Debug)]
pub struct BuchiAutomaton {
    pub atoms: Vec<Prop>,
    pub states: Vec<BuchiState>,
    pub initial: Vec<usize>,
    /// Successors per state.
    pub transitions: Vec<Vec<usize>>,
    /// Wrapping edges: completing a full cycle through
    /// every acceptance set. Accepting runs wrap
    /// infinitely often.
    pub wrap_edges: BTreeSet<(usize, usize)>,
    /// Number of generalized acceptance sets (one per
    /// `U` subformula of `¬φ ∧ fairness`).
    pub acceptance_count: usize,
}

impl BuchiAutomaton {
    pub fn summary(&self) -> String {
        format!(
            "Büchi automaton: {} states, {} initial, {} transitions, {} wrap edges, {} acceptance sets, {} atoms",
            self.states.len(),
            self.initial.len(),
            self.transitions.iter().map(|v| v.len()).sum::<usize>(),
            self.wrap_edges.len(),
            self.acceptance_count,
            self.atoms.len()
        )
    }

    /// Does this automaton accept the ultimately
    /// periodic trace `rows` (atom values per cycle,
    /// `atoms` order) whose loop repeats from
    /// `loop_start`? Exact run-existence check: a wrap
    /// edge on a reachable cycle of the
    /// automaton × position product.
    pub fn accepts_lasso(&self, rows: &[Vec<bool>], loop_start: usize) -> Result<bool, String> {
        if rows.is_empty() || loop_start >= rows.len() {
            return Err(format!(
                "Büchi lasso: loop_start {loop_start} outside {} cycles (refused by name)",
                rows.len()
            ));
        }
        for (t, row) in rows.iter().enumerate() {
            if row.len() != self.atoms.len() {
                return Err(format!(
                    "Büchi lasso: cycle {t} has {} atom values, automaton has {} atoms (refused by name)",
                    row.len(),
                    self.atoms.len()
                ));
            }
        }
        let n = rows.len();
        let nodes = self.states.len() * n;
        if nodes > 65536 {
            return Err(format!(
                "Büchi lasso: product {nodes} nodes exceeds cap 65536 (refused by name)"
            ));
        }
        let id = |s: usize, t: usize| s * n + t;
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nodes];
        let mut wrap: Vec<(usize, usize)> = Vec::new();
        for s in 0..self.states.len() {
            for t in 0..n {
                if self.states[s].atom_values != rows[t] {
                    continue;
                }
                let nt = if t + 1 < n { t + 1 } else { loop_start };
                for &s2 in &self.transitions[s] {
                    adj[id(s, t)].push(id(s2, nt));
                    if self.wrap_edges.contains(&(s, s2)) {
                        wrap.push((id(s, t), id(s2, nt)));
                    }
                }
            }
        }
        // Reachable from an initial state at cycle 0.
        let mut reach = vec![false; nodes];
        let mut queue = VecDeque::new();
        for &s in &self.initial {
            if self.states[s].atom_values == rows[0] && !reach[id(s, 0)] {
                reach[id(s, 0)] = true;
                queue.push_back(id(s, 0));
            }
        }
        while let Some(u) = queue.pop_front() {
            for &v in &adj[u] {
                if !reach[v] {
                    reach[v] = true;
                    queue.push_back(v);
                }
            }
        }
        // Accepting iff some reachable wrap edge lies on
        // a cycle: its head reaches its tail.
        for &(u, v) in &wrap {
            if !reach[u] {
                continue;
            }
            let mut seen = vec![false; nodes];
            let mut q = VecDeque::from([v]);
            seen[v] = true;
            while let Some(x) = q.pop_front() {
                if x == u {
                    return Ok(true);
                }
                for &y in &adj[x] {
                    if !seen[y] {
                        seen[y] = true;
                        q.push_back(y);
                    }
                }
            }
        }
        Ok(false)
    }

    /// `accepts_lasso` over leaf-value rows: atoms are
    /// evaluated concretely per cycle. An undecided atom
    /// refuses by name, never guesses.
    pub fn accepts_lasso_rows(
        &self,
        rows: &[BTreeMap<String, u128>],
        loop_start: usize,
    ) -> Result<bool, String> {
        let mut atom_rows = Vec::new();
        for t in 0..rows.len() {
            let mut row = Vec::new();
            for (i, atom) in self.atoms.iter().enumerate() {
                match atom.eval(rows, t) {
                    Some(v) => row.push(v),
                    None => {
                        return Err(format!(
                            "Büchi lasso: atom{i} undecided at cycle {t} (refused by name)"
                        ))
                    }
                }
            }
            atom_rows.push(row);
        }
        self.accepts_lasso(&atom_rows, loop_start)
    }
}

/// Build the Büchi automaton for `¬prop ∧ fairness`:
/// accepting traces are exactly the counterexamples to
/// `prop` that satisfy every fairness assumption.
pub fn buchi_automaton(prop: &Prop, fairness: &[(String, Prop)]) -> Result<BuchiAutomaton, String> {
    let mut conv = Conv { atoms: Vec::new() };
    let mut parts = vec![conv.conv(prop, true)?];
    for (_, fair) in fairness {
        parts.push(conv.conv(fair, false)?);
    }
    let root = and_of(parts);
    let atoms = conv.atoms;

    let mut closure_set = BTreeSet::new();
    collect_closure(&root, &mut closure_set);
    let closure: Vec<Ltl> = closure_set.into_iter().collect();
    if closure.len() > MAX_CLOSURE {
        return Err(format!(
            "Büchi tableau closure {} exceeds cap {MAX_CLOSURE} (refused by name; split the property or use ranking discharge)",
            closure.len()
        ));
    }
    let index: BTreeMap<Ltl, usize> = closure
        .iter()
        .enumerate()
        .map(|(i, f)| (f.clone(), i))
        .collect();
    let idx = |f: &Ltl| index[f];
    let root_idx = idx(&root);

    // Locally consistent elementary sets.
    let mut gba_states: Vec<u32> = Vec::new();
    for mask in 0..(1u32 << closure.len()) {
        let has = |f: &Ltl| mask & (1u32 << idx(f)) != 0;
        let mut ok = true;
        for f in &closure {
            let present = has(f);
            ok &= match f {
                Ltl::True => present,
                Ltl::False => !present,
                Ltl::Atom(i, true) => present != has(&Ltl::Atom(*i, false)),
                Ltl::Atom(_, false) => true,
                Ltl::And(v) => present == v.iter().all(|c| has(c)),
                Ltl::Or(v) => present == v.iter().any(|c| has(c)),
                Ltl::X(_) => true,
                Ltl::U(a, b) => (!has(b) || present) && (!present || has(a) || has(b)),
                Ltl::R(a, b) => (!present || has(b)) && (!(has(a) && has(b)) || present),
            };
            if !ok {
                break;
            }
        }
        if ok {
            gba_states.push(mask);
        }
    }
    if gba_states.len() > MAX_STATES {
        return Err(format!(
            "Büchi tableau {} elementary sets exceeds cap {MAX_STATES} (refused by name)",
            gba_states.len()
        ));
    }
    // GBA transitions by the expansion iff conditions.
    let mut gba_trans: Vec<Vec<usize>> = vec![Vec::new(); gba_states.len()];
    for (i, &mask) in gba_states.iter().enumerate() {
        for (j, &next) in gba_states.iter().enumerate() {
            let has = |f: &Ltl| mask & (1u32 << idx(f)) != 0;
            let has_next = |f: &Ltl| next & (1u32 << idx(f)) != 0;
            let mut ok = true;
            for f in &closure {
                ok &= match f {
                    Ltl::X(p) => has(f) == has_next(p),
                    Ltl::U(a, b) => has(f) == (has(b) || (has(a) && has_next(f))),
                    Ltl::R(a, b) => has(f) == (has(b) && (has(a) || has_next(f))),
                    _ => true,
                };
                if !ok {
                    break;
                }
            }
            if ok {
                gba_trans[i].push(j);
            }
        }
    }
    // Acceptance sets: one per U subformula, atom
    // eventualities last so the wrap tick is gated on
    // a fairness atom when one is present.
    let mut untils: Vec<&Ltl> = closure.iter().filter(|f| matches!(f, Ltl::U(..))).collect();
    untils.sort_by_key(|f| match f {
        Ltl::U(_, b) => matches!(&**b, Ltl::Atom(..)),
        _ => false,
    });
    let k = untils.len();
    let in_acceptance = |mask: u32, set: usize| -> bool {
        let Ltl::U(_, b) = untils[set] else {
            unreachable!()
        };
        mask & (1u32 << idx(b)) != 0 || mask & (1u32 << idx(untils[set])) == 0
    };
    // Degeneralize and keep reachable states only.
    let mut ids: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut states: Vec<BuchiState> = Vec::new();
    let mut transitions: Vec<Vec<usize>> = Vec::new();
    let mut wrap_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut initial: Vec<usize> = Vec::new();
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let intern = |gba: usize,
                  phase: usize,
                  ids: &mut BTreeMap<(usize, usize), usize>,
                  states: &mut Vec<BuchiState>,
                  transitions: &mut Vec<Vec<usize>>,
                  queue: &mut VecDeque<(usize, usize)>|
     -> usize {
        if let Some(&id) = ids.get(&(gba, phase)) {
            return id;
        }
        let id = states.len();
        ids.insert((gba, phase), id);
        let mask = gba_states[gba];
        states.push(BuchiState {
            phase,
            atom_values: (0..atoms.len())
                .map(|i| mask & (1u32 << idx(&Ltl::Atom(i, true))) != 0)
                .collect(),
            acceptance_sets: (0..k).map(|s| in_acceptance(mask, s)).collect(),
            formulas: closure
                .iter()
                .filter(|f| mask & (1u32 << idx(f)) != 0)
                .map(render)
                .collect(),
        });
        transitions.push(Vec::new());
        queue.push_back((gba, phase));
        id
    };
    for (i, &mask) in gba_states.iter().enumerate() {
        if mask & (1u32 << root_idx) != 0 {
            let id = intern(i, 0, &mut ids, &mut states, &mut transitions, &mut queue);
            initial.push(id);
        }
    }
    if initial.is_empty() {
        return Err(
            "Büchi tableau has no initial state: ¬φ ∧ fairness is unsatisfiable as a formula (refused by name; the property holds on every trace, no product needed)"
                .to_string(),
        );
    }
    let mut transition_count = 0usize;
    while let Some((gba, phase)) = queue.pop_front() {
        let from = ids[&(gba, phase)];
        let mask = gba_states[gba];
        let (next_phase, wrap) = if k == 0 {
            (0, true)
        } else if in_acceptance(mask, phase) {
            ((phase + 1) % k, phase + 1 == k)
        } else {
            (phase, false)
        };
        for &next_gba in &gba_trans[gba] {
            let to = intern(
                next_gba,
                next_phase,
                &mut ids,
                &mut states,
                &mut transitions,
                &mut queue,
            );
            if !transitions[from].contains(&to) {
                transitions[from].push(to);
                transition_count += 1;
                if transition_count > MAX_TRANSITIONS {
                    return Err(format!(
                        "Büchi automaton transitions exceed cap {MAX_TRANSITIONS} (refused by name)"
                    ));
                }
            }
            if wrap {
                wrap_edges.insert((from, to));
            }
        }
        if states.len() > MAX_STATES {
            return Err(format!(
                "Büchi automaton {} states exceeds cap {MAX_STATES} (refused by name)",
                states.len()
            ));
        }
    }
    Ok(BuchiAutomaton {
        atoms,
        states,
        initial,
        transitions,
        wrap_edges,
        acceptance_count: k,
    })
}

fn buchi_var(t: usize) -> Expr {
    Expr::int_var(format!("{BUCHI_STATE_VAR}@{t}"))
}

fn atom_exprs(
    ts: &TransitionSystem,
    aut: &BuchiAutomaton,
    t: usize,
    depth: usize,
) -> Result<Vec<Expr>, String> {
    aut.atoms
        .iter()
        .map(|atom| atom.compile_at(ts, t, depth))
        .collect()
}

fn literals_expr(aut: &BuchiAutomaton, state: usize, atom_exprs: &[Expr]) -> Expr {
    Expr::and(
        aut.states[state]
            .atom_values
            .iter()
            .zip(atom_exprs)
            .map(|(value, expr)| {
                if *value {
                    expr.clone()
                } else {
                    expr.clone().not()
                }
            })
            .collect(),
    )
}

/// Product transition constraint at tick `t`:
/// automaton state, its atom literals, and a successor.
pub(crate) fn transition_expr(
    ts: &TransitionSystem,
    aut: &BuchiAutomaton,
    t: usize,
    depth: usize,
) -> Result<Expr, String> {
    let atoms = atom_exprs(ts, aut, t, depth)?;
    let mut terms = Vec::new();
    for (s, succs) in aut.transitions.iter().enumerate() {
        if succs.is_empty() {
            continue;
        }
        terms.push(Expr::and(vec![
            Expr::eq(buchi_var(t), Expr::int(s as i128)),
            literals_expr(aut, s, &atoms),
            Expr::or(
                succs
                    .iter()
                    .map(|&s2| Expr::eq(buchi_var(t + 1), Expr::int(s2 as i128)))
                    .collect(),
            ),
        ]));
    }
    Ok(Expr::or(terms))
}

pub(crate) fn wrap_expr(aut: &BuchiAutomaton, t: usize) -> Expr {
    Expr::or(
        aut.wrap_edges
            .iter()
            .map(|&(s, s2)| {
                Expr::and(vec![
                    Expr::eq(buchi_var(t), Expr::int(s as i128)),
                    Expr::eq(buchi_var(t + 1), Expr::int(s2 as i128)),
                ])
            })
            .collect(),
    )
}

pub(crate) fn initial_expr(ts: &TransitionSystem, aut: &BuchiAutomaton, depth: usize) -> Result<Expr, String> {
    let atoms = atom_exprs(ts, aut, 0, depth)?;
    Ok(Expr::or(
        aut.initial
            .iter()
            .map(|&s| {
                Expr::and(vec![
                    Expr::eq(buchi_var(0), Expr::int(s as i128)),
                    literals_expr(aut, s, &atoms),
                ])
            })
            .collect(),
    ))
}

fn obligation(name: &'static str, build: impl Fn(&mut Query)) -> LivenessObligation {
    let mut q = Query::new();
    build(&mut q);
    LivenessObligation {
        name,
        result: check_both(&q),
    }
}

/// Lexicographic comparison of rank tuples at cycles
/// 1 vs 0: `strict` is tuple(1) < tuple(0), otherwise
/// tuple(1) > tuple(0).
fn lex_cmp(ts: &TransitionSystem, ranks: &[Expr], strict: bool) -> Expr {
    let mut terms = Vec::new();
    for i in 0..ranks.len() {
        let mut parts: Vec<Expr> = (0..i)
            .map(|j| Expr::eq(ts.at_cycle(&ranks[j], 1), ts.at_cycle(&ranks[j], 0)))
            .collect();
        parts.push(if strict {
            Expr::ult(ts.at_cycle(&ranks[i], 1), ts.at_cycle(&ranks[i], 0))
        } else {
            Expr::ugt(ts.at_cycle(&ranks[i], 1), ts.at_cycle(&ranks[i], 0))
        });
        terms.push(Expr::and(parts));
    }
    Expr::or(terms)
}

/// Prove `prop` under named LTL fairness assumptions by
/// Büchi product emptiness (acceptance ranking; see
/// module docs). `inv` and each `ranks` component are
/// expressions over transition-system state plus
/// `__buchi_state`; the tuple must decrease
/// lexicographically on wrapping transitions and not
/// increase on others. Every obligation is
/// pair-required.
pub fn prove_ltl_buchi(
    ts: &TransitionSystem,
    prop: &Prop,
    fairness: &[(String, Prop)],
    inv: &Expr,
    ranks: &[Expr],
) -> Result<LivenessProof, String> {
    if ranks.is_empty() {
        return Err(
            "Büchi acceptance ranking with no rank components (refused by name; supply at least one rank expression)"
                .to_string(),
        );
    }
    let aut = buchi_automaton(prop, fairness)?;
    let trans = transition_expr(ts, &aut, 0, 2)?;
    let init = initial_expr(ts, &aut, 2)?;
    let wrap = wrap_expr(&aut, 0);
    let mut obligations = Vec::new();
    obligations.push(obligation("buchi-invariant-base", |q| {
        for (name, expr) in &ts.init {
            let lhs = Expr::var(format!("{name}@0"), ts.state_sort(name).expect("init var"));
            q.assert(Expr::eq(lhs, expr.clone()));
        }
        ts.unroll_tick(q, 0);
        q.assert(init.clone());
        q.assert(ts.at_cycle(inv, 0).not());
    }));
    obligations.push(obligation("buchi-invariant-step", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.at_cycle(inv, 0));
        q.assert(trans.clone());
        q.assert(ts.at_cycle(inv, 1).not());
    }));
    let bounded: Vec<Expr> = ranks
        .iter()
        .map(|rank| Expr::ult(ts.at_cycle(rank, 0), Expr::int(0)))
        .collect();
    obligations.push(obligation("buchi-rank-bounded", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.at_cycle(inv, 0));
        q.assert(Expr::or(bounded.clone()));
    }));
    let lex_decreases = lex_cmp(ts, ranks, true);
    let lex_increases = lex_cmp(ts, ranks, false);
    obligations.push(obligation("buchi-rank-wrap-decreases", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.at_cycle(inv, 0));
        q.assert(trans.clone());
        q.assert(wrap.clone());
        q.assert(lex_decreases.clone().not());
    }));
    obligations.push(obligation("buchi-rank-nonwrap-nonincreasing", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.at_cycle(inv, 0));
        q.assert(trans.clone());
        q.assert(wrap.clone().not());
        q.assert(lex_increases.clone());
    }));
    Ok(LivenessProof {
        obligations,
        assumptions: fairness.iter().map(|(name, _)| name.clone()).collect(),
    })
}

/// One cycle of a verified lasso counterexample.
#[derive(Clone, Debug)]
pub struct LassoCycle {
    pub state: BTreeMap<String, u128>,
    pub inputs: BTreeMap<String, u128>,
    pub buchi_state: usize,
    pub atom_values: Vec<bool>,
}

/// A concretely replayed accepting lasso: cycles
/// `loop_start..` repeat forever, satisfying every
/// fairness assumption and violating the property.
#[derive(Clone, Debug)]
pub struct LassoCounterexample {
    pub loop_start: usize,
    pub cycles: Vec<LassoCycle>,
}

impl LassoCounterexample {
    pub fn summary(&self) -> String {
        format!(
            "counterexample lasso: {} cycles, loop from cycle {} (prefix {}, loop {})",
            self.cycles.len(),
            self.loop_start,
            self.loop_start,
            self.cycles.len() - self.loop_start
        )
    }
}

pub enum LassoVerdict {
    Counterexample(LassoCounterexample),
    /// Both engines UNSAT: no accepting lasso within
    /// the bound. Not a proof.
    NoLassoWithinBound,
    Unknown(String),
}

pub struct LassoResult {
    pub verdict: LassoVerdict,
    pub bound: usize,
    pub automaton: BuchiAutomaton,
}

impl LassoResult {
    pub fn summary(&self) -> String {
        match &self.verdict {
            LassoVerdict::Counterexample(cex) => cex.summary(),
            LassoVerdict::NoLassoWithinBound => format!(
                "no counterexample lasso within bound {} (not a proof)",
                self.bound
            ),
            LassoVerdict::Unknown(why) => {
                format!("lasso search unknown within bound {}: {why}", self.bound)
            }
        }
    }
}

/// Bounded accepting-lasso search over the Büchi
/// product. SAT models are concretely replayed before
/// being reported as counterexamples.
pub fn find_lasso_counterexample(
    ts: &TransitionSystem,
    prop: &Prop,
    fairness: &[(String, Prop)],
    bound: usize,
) -> Result<LassoResult, String> {
    if bound == 0 {
        return Err(
            "Büchi lasso bound 0 (refused by name; bound is total prefix+loop cycles, at least 1)"
                .to_string(),
        );
    }
    let aut = buchi_automaton(prop, fairness)?;
    let mut q = Query::new();
    ts.unroll(&mut q, bound);
    q.assert(initial_expr(ts, &aut, bound + 1)?);
    for t in 0..bound {
        q.assert(transition_expr(ts, &aut, t, bound + 1)?);
    }
    let mut loops = Vec::new();
    for l in 0..bound {
        let mut parts: Vec<Expr> = ts
            .state
            .iter()
            .map(|v| {
                Expr::eq(
                    Expr::var(format!("{}@{l}", v.name), v.sort),
                    Expr::var(format!("{}@{bound}", v.name), v.sort),
                )
            })
            .collect();
        parts.push(Expr::eq(buchi_var(l), buchi_var(bound)));
        parts.push(Expr::or((l..bound).map(|t| wrap_expr(&aut, t)).collect()));
        loops.push(Expr::and(parts));
    }
    q.assert(Expr::or(loops));
    let (r0, r1) = check_both(&q);
    let verdict = if r0.is_unsat() && r1.is_unsat() {
        LassoVerdict::NoLassoWithinBound
    } else if let Some(model) = r0.model().or_else(|| r1.model()) {
        match replay_lasso(ts, &aut, bound, model) {
            Ok(cex) => LassoVerdict::Counterexample(cex),
            Err(why) => LassoVerdict::Unknown(format!("SAT model failed concrete replay: {why}")),
        }
    } else {
        LassoVerdict::Unknown(format!(
            "engines {} / {} returned no definite verdict",
            r0.solver, r1.solver
        ))
    };
    Ok(LassoResult {
        verdict,
        bound,
        automaton: aut,
    })
}

fn replay_lasso(
    ts: &TransitionSystem,
    aut: &BuchiAutomaton,
    bound: usize,
    model: &BTreeMap<String, u128>,
) -> Result<LassoCounterexample, String> {
    let get =
        |name: &str, t: usize| -> u128 { model.get(&format!("{name}@{t}")).copied().unwrap_or(0) };
    let mut cycles = Vec::new();
    for t in 0..bound {
        let state: BTreeMap<String, u128> = ts
            .state
            .iter()
            .map(|v| (v.name.clone(), get(&v.name, t)))
            .collect();
        let inputs: BTreeMap<String, u128> = ts
            .inputs
            .iter()
            .map(|v| (v.name.clone(), get(&v.name, t)))
            .collect();
        let buchi_state = get(BUCHI_STATE_VAR, t) as usize;
        if buchi_state >= aut.states.len() {
            return Err(format!(
                "cycle {t} automaton state {buchi_state} out of range"
            ));
        }
        cycles.push(LassoCycle {
            state,
            inputs,
            buchi_state,
            atom_values: aut.states[buchi_state].atom_values.clone(),
        });
    }
    if !aut.initial.contains(&cycles[0].buchi_state) {
        return Err("cycle 0 automaton state is not initial".into());
    }
    // Concrete TS replay + atom agreement per cycle.
    for t in 0..bound {
        let (next, _outputs, leaves) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ts.step_concrete(&cycles[t].state, &cycles[t].inputs)
            }))
            .map_err(|_| format!("cycle {t} concrete step rejected the model inputs"))?;
        let expected_next = if t + 1 < bound {
            &cycles[t + 1].state
        } else {
            // Loop target is resolved below; check the
            // wrap-around state after loop_start is known.
            &next
        };
        if t + 1 < bound && &next != expected_next {
            return Err(format!(
                "cycle {t} concrete next state disagrees with the model"
            ));
        }
        let rows = vec![leaves];
        for (i, atom) in aut.atoms.iter().enumerate() {
            match atom.eval(&rows, 0) {
                Some(v) if v == cycles[t].atom_values[i] => {}
                Some(v) => {
                    return Err(format!(
                        "cycle {t} atom{i} concrete value {v} disagrees with automaton state"
                    ))
                }
                None => return Err(format!("cycle {t} atom{i} undecided concretely")),
            }
        }
        let next_buchi = if t + 1 < bound {
            cycles[t + 1].buchi_state
        } else {
            get(BUCHI_STATE_VAR, bound) as usize
        };
        if !aut.transitions[cycles[t].buchi_state].contains(&next_buchi) {
            return Err(format!(
                "cycle {t} automaton transition {} -> {next_buchi} does not exist",
                cycles[t].buchi_state
            ));
        }
        if t + 1 == bound {
            // Stash the concrete wrap-around next state
            // in the loop check below via re-stepping.
            let _ = next;
        }
    }
    // Loop start: state and automaton repeat, a wrap
    // edge inside the loop, concrete step from the
    // last cycle lands on the loop-start state.
    let last_next = {
        let t = bound - 1;
        let (next, _, _) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ts.step_concrete(&cycles[t].state, &cycles[t].inputs)
        }))
        .map_err(|_| "last cycle concrete step rejected".to_string())?;
        next
    };
    let end_buchi = get(BUCHI_STATE_VAR, bound) as usize;
    for l in 0..bound {
        if cycles[l].state != last_next || cycles[l].buchi_state != end_buchi {
            continue;
        }
        let wraps = (l..bound).any(|t| {
            let next_buchi = if t + 1 < bound {
                cycles[t + 1].buchi_state
            } else {
                end_buchi
            };
            aut.wrap_edges
                .contains(&(cycles[t].buchi_state, next_buchi))
        });
        if wraps {
            return Ok(LassoCounterexample {
                loop_start: l,
                cycles,
            });
        }
    }
    Err("no loop start repeats state+automaton with a wrap edge".into())
}
