//! Full-LTL liveness discharge by ranking function
//! (2026-12-25). Strong eventually / strong until /
//! fairness (`G F p`) have no finite monitor window, so
//! they are not BMC/induction properties; they are
//! discharged here by the standard well-founded argument:
//!
//! Given a boundary invariant `inv` (inductive, discharged
//! here, never assumed), a one-tick goal expression
//! `goal`, a state-only integer ranking expression `rank`,
//! and a named one-tick fairness/environment assumption
//! `fair` (recorded in the verdict, assumed per tick):
//!
//! - `inv` holds at init and is preserved by every legal
//!   fair tick;
//! - `rank >= 0` whenever `inv` holds and `goal` does not;
//! - every legal fair tick from an `inv` state where
//!   `goal` does not hold either reaches a state where
//!   `goal` holds on the next tick, or strictly decreases
//!   `rank`.
//!
//! Then `goal` occurs within finitely many ticks from any
//! `inv` state: otherwise `rank` would decrease forever
//! over the naturals. That is `s_eventually(goal)` from
//! every reachable state, hence also fairness
//! `s_always(s_eventually(goal))` when `inv` is the
//! reachable invariant, and the response form
//! `req |-> s_eventually(grant)` when `inv` encodes the
//! pending-request phase (ghost state) and `goal` is
//! `grant`. Strong until adds the safety leg
//! `inv /\ !goal => hold`. Weak until is safety only:
//! `inv /\ !goal => hold` with a phase-aware `inv`
//! (the invariant must encode "goal not yet seen", e.g.
//! via ghost state; without that phase the leg is simply
//! stronger than the property and may fail, never unsound).
//!
//! Every obligation is a one-tick SMT query discharged
//! pair-required: both configured engines must return
//! UNSAT (negated obligation). A single-engine PASS never
//! counts proven. Fairness assumptions are named inputs,
//! listed in the verdict; nothing here proves the
//! environment fair.
//!
//! Unbounded goto `occurrence[->count]` (2026-12-26)
//! discharges by the same legs with `goal =
//! occurrence`: occurrence eventually from every `inv`
//! state, and `inv` is preserved by every fair tick, so
//! after each occurrence the argument restarts from an
//! `inv` state -- by induction `count` occurrences
//! eventually happen, i.e. the goto match ends. The
//! invariant need not encode match progress; `rank`
//! may reset upward on an occurrence tick (the
//! decrease leg only constrains non-occurrence ticks),
//! which is exactly a per-occurrence countdown.
//!
//! Unbounded non-consecutive `occurrence[=count]` /
//! `occurrence[=count:$]` (2026-12-27) discharges by
//! the same legs (`prove_nonconsecutive_ranked`):
//! `count` occurrences eventually happen, and the
//! match may end at the count-th occurrence cycle
//! (exactly-count form) or any cycle at/after it
//! (at-least form), so the match ends. Unbounded
//! delay `##[*] goal` / `##[+] goal` is the
//! eventually form over the goal sequence's match
//! start and discharges through
//! `prove_eventually_ranked` when the goal is a
//! one-tick expression; unbounded consecutive
//! repetition `p[+]` / `p[*m:$]` has no ranking
//! discharge here (it can decide false early, and
//! its match-end existence is the bounded `p[*m]`
//! question) -- native SVA emission is its route.
//!
//! Lexicographic ranking tuples
//! (`prove_eventually_ranked_lexicographic`) cover
//! the nested-countdown shape whose inner reload is
//! unbounded, where no scalar linear rank exists;
//! synthesis is `crate::rank`'s lexicographic route.

use crate::smt::{check_both, Expr, Query, SolverResult};
use crate::ts::TransitionSystem;

/// One discharged (or failed) liveness obligation.
pub struct LivenessObligation {
    pub name: &'static str,
    pub result: (SolverResult, SolverResult),
}

impl LivenessObligation {
    /// Pair-required: both engines UNSAT.
    pub fn proven(&self) -> bool {
        self.result.0.is_unsat() && self.result.1.is_unsat()
    }
    pub fn summary(&self) -> String {
        let v = |r: &SolverResult| {
            if r.is_unsat() {
                "UNSAT"
            } else if r.is_sat() {
                "SAT"
            } else {
                "UNKNOWN"
            }
        };
        format!(
            "{}: {} {} / {} {}",
            self.name,
            self.result.0.solver,
            v(&self.result.0),
            self.result.1.solver,
            v(&self.result.1)
        )
    }
}

/// Verdict of a ranking discharge. `assumptions` names
/// every fairness/environment assumption the proof is
/// modulo; empty means unconditional (modulo the
/// transition system's own named assumptions).
pub struct LivenessProof {
    pub obligations: Vec<LivenessObligation>,
    pub assumptions: Vec<String>,
}

impl LivenessProof {
    pub fn proven(&self) -> bool {
        !self.obligations.is_empty() && self.obligations.iter().all(|o| o.proven())
    }
    pub fn summary(&self) -> String {
        let legs: Vec<String> = self.obligations.iter().map(|o| o.summary()).collect();
        format!(
            "{} [{}] assumptions: {}",
            if self.proven() { "PROVEN" } else { "NOT PROVEN" },
            legs.join("; "),
            if self.assumptions.is_empty() {
                "none".to_string()
            } else {
                self.assumptions.join(", ")
            }
        )
    }
}

fn obligation(
    name: &'static str,
    build: impl Fn(&mut Query),
) -> LivenessObligation {
    let mut q = Query::new();
    build(&mut q);
    LivenessObligation {
        name,
        result: check_both(&q),
    }
}

/// Shared legs: invariant base/step under fairness.
fn invariant_legs(
    ts: &TransitionSystem,
    inv: &Expr,
    fair: &Expr,
    out: &mut Vec<LivenessObligation>,
) {
    out.push(obligation("invariant-base", |q| {
        for (name, expr) in &ts.init {
            let lhs = Expr::var(
                format!("{name}@0"),
                ts.state_sort(name).expect("init var"),
            );
            q.assert(Expr::eq(lhs, expr.clone()));
        }
        q.assert(ts.state_at(inv, 0).not());
    }));
    out.push(obligation("invariant-step", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.state_at(inv, 0));
        q.assert(ts.at_cycle(fair, 0));
        q.assert(ts.state_at(inv, 1).not());
    }));
}

/// Discharge `s_eventually(goal)` from every `inv` state
/// (hence fairness `s_always(s_eventually(goal))` over
/// reachable states, and response
/// `req |-> s_eventually(grant)` with a pending-phase
/// invariant) by ranking function. `rank` is a state-only
/// integer expression; `goal` and `fair` are one-tick
/// expressions. `fair_name` names the fairness assumption
/// in the verdict (pass `None` with `fair = true` for an
/// unconditional proof).
pub fn prove_eventually_ranked(
    ts: &TransitionSystem,
    inv: &Expr,
    goal: &Expr,
    rank: &Expr,
    fair: &Expr,
    fair_name: Option<&str>,
) -> LivenessProof {
    let mut obligations = Vec::new();
    invariant_legs(ts, inv, fair, &mut obligations);
    // rank bounded below while goal has not occurred.
    obligations.push(obligation("rank-bounded", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.state_at(inv, 0));
        q.assert(ts.at_cycle(goal, 0).not());
        q.assert(Expr::ult(ts.state_at(rank, 0), Expr::int(0)));
    }));
    // Every fair tick without goal: goal next tick, or
    // rank strictly decreases. Negated obligation asserts
    // neither.
    obligations.push(obligation("rank-decreases", |q| {
        ts.unroll_tick(q, 0);
        ts.unroll_tick(q, 1);
        q.assert(ts.state_at(inv, 0));
        q.assert(ts.at_cycle(fair, 0));
        q.assert(ts.at_cycle(goal, 0).not());
        q.assert(ts.at_cycle(goal, 1).not());
        q.assert(Expr::uge(
            ts.state_at(rank, 1),
            ts.state_at(rank, 0),
        ));
    }));
    LivenessProof {
        obligations,
        assumptions: fair_name.map(|n| vec![n.to_string()]).unwrap_or_default(),
    }
}

/// Lexicographic tuple comparison at cycles 1 vs 0:
/// `strict` is tuple(1) < tuple(0) lexicographically
/// (first differing component decreases), otherwise
/// tuple(1) > tuple(0). Components are state-only
/// integer expressions, read through `state_at`.
fn lex_cmp_state(ts: &TransitionSystem, ranks: &[Expr], strict: bool) -> Expr {
    let mut terms = Vec::new();
    for i in 0..ranks.len() {
        let mut parts: Vec<Expr> = (0..i)
            .map(|j| Expr::eq(ts.state_at(&ranks[j], 1), ts.state_at(&ranks[j], 0)))
            .collect();
        parts.push(if strict {
            Expr::ult(ts.state_at(&ranks[i], 1), ts.state_at(&ranks[i], 0))
        } else {
            Expr::ugt(ts.state_at(&ranks[i], 1), ts.state_at(&ranks[i], 0))
        });
        terms.push(Expr::and(parts));
    }
    Expr::or(terms)
}

/// Discharge `s_eventually(goal)` from every `inv`
/// state by a lexicographic ranking tuple: every
/// component is bounded below while `goal` has not
/// occurred, and every legal fair tick without `goal`
/// either reaches `goal` on the next tick or strictly
/// decreases the tuple lexicographically (the first
/// component that changes decreases; later components
/// may reset upward without bound -- the nested
/// countdown shape no scalar linear rank spells when
/// the reload is unbounded). Soundness is the
/// well-foundedness of lexicographic order on tuples
/// of naturals, componentwise bounded below. An empty
/// tuple is a named not-proven leg, never a vacuous
/// proof. Every obligation is pair-required.
pub fn prove_eventually_ranked_lexicographic(
    ts: &TransitionSystem,
    inv: &Expr,
    goal: &Expr,
    ranks: &[Expr],
    fair: &Expr,
    fair_name: Option<&str>,
) -> LivenessProof {
    let mut obligations = Vec::new();
    invariant_legs(ts, inv, fair, &mut obligations);
    if ranks.is_empty() {
        obligations.push(obligation("lexicographic-rank-nonempty", |q| {
            q.assert(Expr::Bool(true));
        }));
        return LivenessProof {
            obligations,
            assumptions: fair_name.map(|n| vec![n.to_string()]).unwrap_or_default(),
        };
    }
    let bounded: Vec<Expr> = ranks
        .iter()
        .map(|rank| Expr::ult(ts.state_at(rank, 0), Expr::int(0)))
        .collect();
    obligations.push(obligation("rank-bounded", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.state_at(inv, 0));
        q.assert(ts.at_cycle(goal, 0).not());
        q.assert(Expr::or(bounded.clone()));
    }));
    let lex_decreases = lex_cmp_state(ts, ranks, true);
    obligations.push(obligation("rank-decreases", |q| {
        ts.unroll_tick(q, 0);
        ts.unroll_tick(q, 1);
        q.assert(ts.state_at(inv, 0));
        q.assert(ts.at_cycle(fair, 0));
        q.assert(ts.at_cycle(goal, 0).not());
        q.assert(ts.at_cycle(goal, 1).not());
        q.assert(lex_decreases.clone().not());
    }));
    LivenessProof {
        obligations,
        assumptions: fair_name.map(|n| vec![n.to_string()]).unwrap_or_default(),
    }
}

/// Discharge `hold s_until goal` from every `inv` state:
/// the ranking legs of `prove_eventually_ranked` plus the
/// safety leg `inv /\ !goal => hold`.
pub fn prove_strong_until_ranked(
    ts: &TransitionSystem,
    inv: &Expr,
    hold: &Expr,
    goal: &Expr,
    rank: &Expr,
    fair: &Expr,
    fair_name: Option<&str>,
) -> LivenessProof {
    let mut proof = prove_eventually_ranked(ts, inv, goal, rank, fair, fair_name);
    proof.obligations.push(obligation("until-holds", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.state_at(inv, 0));
        q.assert(ts.at_cycle(goal, 0).not());
        q.assert(ts.at_cycle(hold, 0).not());
    }));
    proof
}

/// Discharge `hold until goal` (weak) from every `inv`
/// state: safety only, no ranking. `inv` must be
/// phase-aware (encode "goal not yet seen"); see module
/// docs. No fairness assumption is needed or taken.
pub fn prove_weak_until(
    ts: &TransitionSystem,
    inv: &Expr,
    hold: &Expr,
    goal: &Expr,
) -> LivenessProof {
    let mut obligations = Vec::new();
    invariant_legs(ts, inv, &Expr::Bool(true), &mut obligations);
    obligations.push(obligation("until-holds", |q| {
        ts.unroll_tick(q, 0);
        q.assert(ts.state_at(inv, 0));
        q.assert(ts.at_cycle(goal, 0).not());
        q.assert(ts.at_cycle(hold, 0).not());
    }));
    LivenessProof {
        obligations,
        assumptions: Vec::new(),
    }
}

/// Discharge unbounded goto `occurrence[->count]` from
/// every `inv` state by ranking function: the
/// `prove_eventually_ranked` legs with `goal =
/// occurrence`, plus a named count leg. Soundness is
/// the induction in the module docs: occurrence
/// eventually from every `inv` state and `inv`
/// preserved by every fair tick gives `count`
/// occurrences eventually, so the goto match ends.
/// `rank` is a per-occurrence countdown: it must
/// decrease on fair ticks that do not reach an
/// occurrence and may reset on occurrence ticks.
/// `count == 0` is a named not-proven leg, never a
/// vacuous proof.
pub fn prove_goto_ranked(
    ts: &TransitionSystem,
    inv: &Expr,
    occurrence: &Expr,
    count: u32,
    rank: &Expr,
    fair: &Expr,
    fair_name: Option<&str>,
) -> LivenessProof {
    let mut proof =
        prove_eventually_ranked(ts, inv, occurrence, rank, fair, fair_name);
    if count == 0 {
        // Negated obligation is trivially SAT on both
        // engines: count 0 refuses by name in the
        // verdict instead of proving vacuously.
        proof.obligations.push(obligation("goto-count-positive", |q| {
            q.assert(Expr::Bool(true));
        }));
    }
    proof
}

/// Discharge unbounded non-consecutive
/// `occurrence[=count]` (exactly count occurrences,
/// match may end at/after the count-th and before any
/// further occurrence) or `occurrence[=count:$]`
/// (at least count) from every `inv` state by ranking
/// function: the `prove_goto_ranked` legs. Soundness:
/// `count` occurrences eventually happen from every
/// `inv` state, so a match ending at the count-th
/// occurrence cycle exists in both forms. `count ==
/// 0` is a named not-proven leg, never vacuous.
pub fn prove_nonconsecutive_ranked(
    ts: &TransitionSystem,
    inv: &Expr,
    occurrence: &Expr,
    count: u32,
    rank: &Expr,
    fair: &Expr,
    fair_name: Option<&str>,
) -> LivenessProof {
    let mut proof =
        prove_eventually_ranked(ts, inv, occurrence, rank, fair, fair_name);
    if count == 0 {
        proof.obligations.push(obligation(
            "nonconsecutive-count-positive",
            |q| {
                q.assert(Expr::Bool(true));
            },
        ));
    }
    proof
}
