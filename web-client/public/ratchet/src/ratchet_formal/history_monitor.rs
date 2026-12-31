//! History-monitor augmentation for unbounded (all-lengths)
//! mutation / fault discharge (2026-12-30).
//!
//! A bounded-window property attempt is a finite formula
//! over cycles `t-h ..= t+w` (history need `h`, window
//! `w`). Compiling one attempt at a fixed offset gives an
//! expression over `name@k` variables; this module turns
//! that into a *state* predicate of an augmented transition
//! system so IC3 can discharge it over all lengths:
//!
//! - shift-register history state for every base variable
//!   (state / input / step internal) a compiled attempt
//!   reads at a past cycle: `hist[v, d]` in the state
//!   before tick `t` is `v`'s value at cycle `t-1-d`;
//! - a saturating age counter, so attempts are only
//!   evaluated once their history exists (attempt start
//!   `>= h`, exactly the bounded route's first attempt);
//! - one Bool latch per event: the latch in the state
//!   after tick `t` records whether the event (attempt
//!   decided-false / decided-true, or a one-tick
//!   obligation expression) fired at any cycle `<= t`.
//!   `bad = latch` is then a state-only safety predicate
//!   whose IC3 counterexample is a finite witness prefix
//!   and whose IC3 proof covers every length.
//! - assumptions become tick constraints: at every tick
//!   whose attempt history exists, the attempt ending at
//!   that tick must not be decided false (the
//!   `compile_at` not-false form). Attempts are the same
//!   set the bounded route assumes, extended to all
//!   cycles.
//!
//! Boundaries, named: liveness properties have no finite
//! window and refuse in the callers before compilation;
//! `expect` attempts (cycle 0 only) are finite and handled
//! by the callers, never here; a compiled attempt reading
//! a variable that is not state/input/step of the system
//! refuses by name; datatype-sorted history refuses by
//! name (no zero value to initialize the register with).

use crate::prop::Prop;
use crate::smt::{Expr, Sort};
use crate::ts::{TransitionSystem, Var};
use crate::vacuity::history_need;
use std::collections::{BTreeMap, BTreeSet};

/// One compiled bounded attempt: `expr` over `name@k`
/// variables with `k <= end`, the attempt ending at cycle
/// `end` when compiled at its canonical offset (attempt
/// start `end - window`, history need `end - window`).
#[derive(Clone, Debug)]
pub(crate) struct CompiledAttempt {
    pub expr: Expr,
    pub end: usize,
}

/// Compile `prop`'s attempt at its canonical offset.
/// `hit = false` gives the not-false form (`compile_at`:
/// bad is its negation); `hit = true` gives the
/// decided-true form (`compile_hit_at`). Liveness (no
/// finite window) refuses by name.
pub(crate) fn compile_attempt(
    ts: &TransitionSystem,
    prop: &Prop,
    hit: bool,
    what: &str,
) -> Result<CompiledAttempt, String> {
    let w = prop.window().ok_or_else(|| {
        format!(
            "{what} is liveness / has no finite SMT window (refused by name; unbounded route discharges bounded-window safety, ranking/Büchi discharge liveness)"
        )
    })? as usize;
    if w > 128 {
        return Err(format!(
            "{what} window {w} exceeds the named cap 128 (refused by name)"
        ));
    }
    let h = history_need(prop);
    let end = h + w;
    let expr = if hit {
        prop.compile_hit_at(ts, h, end + 1)?
    } else {
        prop.compile_at(ts, h, end + 1)?
    };
    Ok(CompiledAttempt { expr, end })
}

/// An event whose firing is latched into monitor state.
#[derive(Clone, Debug)]
pub(crate) enum MonitorEvent {
    /// Compiled attempt form (already negated by the
    /// caller when the event is "attempt decided false").
    Attempt(CompiledAttempt),
    /// One-tick expression over state/inputs/internals:
    /// fires on a tick where it holds.
    OneTick(Expr),
}

/// Augmented system plus the latch variable per event, in
/// event order. `bad = Expr::bool_var(latch[i])`.
pub(crate) struct Monitored {
    pub ts: TransitionSystem,
    pub latches: Vec<String>,
}

fn zero_of(sort: Sort) -> Option<Expr> {
    match sort {
        Sort::Bool => Some(Expr::Bool(false)),
        Sort::Bv(w) => Some(Expr::bv(0, w)),
        Sort::Int => Some(Expr::int(0)),
        Sort::Data(_) => None,
    }
}

fn base_sorts(ts: &TransitionSystem) -> BTreeMap<String, Sort> {
    let mut out = BTreeMap::new();
    for v in ts.state.iter().chain(ts.inputs.iter()) {
        out.insert(v.name.clone(), v.sort);
    }
    for a in &ts.step {
        out.insert(a.target.clone(), a.sort);
    }
    out
}

/// Split a compiled variable name `base@k`. Base names may
/// themselves contain `@` only if the encoder made them;
/// the cycle suffix is the last `@<digits>`.
fn split_cycle(name: &str) -> Option<(&str, usize)> {
    let (base, k) = name.rsplit_once('@')?;
    if k.is_empty() || !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((base, k.parse().ok()?))
}

/// Augment `ts` with history registers, an age counter,
/// assumption constraints, and one latch per event.
pub(crate) fn augment(
    ts: &TransitionSystem,
    assumptions: &[CompiledAttempt],
    events: &[MonitorEvent],
    what: &str,
) -> Result<Monitored, String> {
    let sorts = base_sorts(ts);
    // History depth needed per base variable: a read of
    // `base@k` in an attempt ending at `end` is, at the
    // tick the attempt ends, `end-k` cycles in the past;
    // the register index is `end-k-1` (k == end reads the
    // current tick directly).
    let mut depth_of: BTreeMap<String, usize> = BTreeMap::new();
    let mut note_attempt = |a: &CompiledAttempt| -> Result<(), String> {
        let mut vars = BTreeMap::new();
        a.expr.free_vars(&mut vars);
        for name in vars.keys() {
            let (base, k) = split_cycle(name).ok_or_else(|| {
                format!(
                    "{what}: compiled attempt reads `{name}`, not a cycle variable (refused by name)"
                )
            })?;
            if k > a.end {
                return Err(format!(
                    "{what}: compiled attempt reads `{name}` past its ending cycle {} (refused by name)",
                    a.end
                ));
            }
            if !sorts.contains_key(base) {
                return Err(format!(
                    "{what}: compiled attempt reads `{base}`, not state/input/step of {} (refused by name)",
                    ts.name
                ));
            }
            if k < a.end {
                let d = a.end - k;
                let e = depth_of.entry(base.to_string()).or_insert(0);
                *e = (*e).max(d);
            }
        }
        Ok(())
    };
    for a in assumptions {
        note_attempt(a)?;
    }
    for e in events {
        if let MonitorEvent::Attempt(a) = e {
            note_attempt(a)?;
        }
    }

    // Collision-free monitor prefix.
    let taken: BTreeSet<String> = sorts.keys().cloned().collect();
    let mut prefix = "__mon_".to_string();
    while taken.iter().any(|n| n.starts_with(&prefix)) {
        prefix.push('_');
    }
    let age_name = format!("{prefix}age");
    let hist_name = |base: &str, d: usize| format!("{prefix}hist_{d}_{base}");
    let latch_name = |i: usize| format!("{prefix}event_{i}");

    let max_end = assumptions
        .iter()
        .map(|a| a.end)
        .chain(events.iter().filter_map(|e| match e {
            MonitorEvent::Attempt(a) => Some(a.end),
            MonitorEvent::OneTick(_) => None,
        }))
        .max()
        .unwrap_or(0);

    // Rename a compiled attempt to the tick it ends at:
    // `base@end` is the current tick's variable,
    // `base@k` (k < end) is history register `end-k-1`.
    let rename_attempt = |a: &CompiledAttempt| -> Expr {
        a.expr.rename(&|n: &str| match split_cycle(n) {
            Some((base, k)) if k < a.end => hist_name(base, a.end - k - 1),
            Some((base, _)) => base.to_string(),
            None => n.to_string(),
        })
    };

    let mut out = ts.clone();
    // Age counter (saturates at max_end; only `age >= end`
    // comparisons read it).
    out.state.push(Var {
        name: age_name.clone(),
        sort: Sort::Int,
    });
    out.init.push((age_name.clone(), Expr::int(0)));
    out.next_state.push((
        age_name.clone(),
        Expr::ite(
            Expr::slt(Expr::int_var(age_name.clone()), Expr::int(max_end as i128)),
            Expr::add(Expr::int_var(age_name.clone()), Expr::int(1)),
            Expr::int_var(age_name.clone()),
        ),
    ));
    // History shift registers.
    for (base, depth) in &depth_of {
        let sort = sorts[base];
        let zero = zero_of(sort).ok_or_else(|| {
            format!(
                "{what}: history register for `{base}` has datatype sort (refused by name; no zero value to initialize it)"
            )
        })?;
        for d in 0..*depth {
            let name = hist_name(base, d);
            out.state.push(Var {
                name: name.clone(),
                sort,
            });
            out.init.push((name.clone(), zero.clone()));
            let next = if d == 0 {
                Expr::var(base.clone(), sort)
            } else {
                Expr::var(hist_name(base, d - 1), sort)
            };
            out.next_state.push((name, next));
        }
    }
    // Assumption constraints: attempt ending this tick is
    // not decided false, once its history exists.
    for a in assumptions {
        let renamed = rename_attempt(a);
        out.constraints.push(Expr::or(vec![
            Expr::slt(Expr::int_var(age_name.clone()), Expr::int(a.end as i128)),
            renamed,
        ]));
    }
    // Event latches.
    let mut latches = Vec::new();
    for (i, e) in events.iter().enumerate() {
        let name = latch_name(i);
        latches.push(name.clone());
        out.state.push(Var {
            name: name.clone(),
            sort: Sort::Bool,
        });
        out.init.push((name.clone(), Expr::Bool(false)));
        let fire = match e {
            MonitorEvent::Attempt(a) => Expr::and(vec![
                Expr::sge(Expr::int_var(age_name.clone()), Expr::int(a.end as i128)),
                rename_attempt(a),
            ]),
            MonitorEvent::OneTick(expr) => expr.clone(),
        };
        out.next_state
            .push((name.clone(), Expr::or(vec![Expr::bool_var(name), fire])));
    }
    // The auto-invariant speaks about original state only;
    // it stays valid on the augmented system.
    Ok(Monitored { ts: out, latches })
}

/// Product of two systems sharing the original's inputs
/// (the other side may carry extra inputs, e.g. a fault
/// injection selector, and extra state), with a divergence
/// latch: fires on any tick where original state, leaves,
/// or outputs differ between the sides. Assumptions are
/// compiled on the original and constrain the product.
/// Returns the monitored product and the divergence latch
/// name; `bad = latch` reachable is observable divergence
/// at some cycle, proven unreachable is equivalence over
/// all lengths (modulo the assumptions).
pub(crate) fn divergence_product(
    original: &TransitionSystem,
    other: &TransitionSystem,
    other_prefix: &str,
    assumptions: &[CompiledAttempt],
    what: &str,
) -> Result<Monitored, String> {
    let shared_inputs: BTreeSet<String> = original.inputs.iter().map(|v| v.name.clone()).collect();
    let rename_side = |prefix: &str, ts: &TransitionSystem| {
        let prefix = prefix.to_string();
        let shared = shared_inputs.clone();
        let locals: BTreeSet<String> = ts
            .state
            .iter()
            .map(|v| v.name.clone())
            .chain(ts.step.iter().map(|a| a.target.clone()))
            .collect();
        move |n: &str| {
            if shared.contains(n) {
                n.to_string()
            } else if locals.contains(n) {
                format!("{prefix}{n}")
            } else {
                // Extra input of the other side (or a name
                // neither side declares): keep as-is.
                n.to_string()
            }
        }
    };
    let orig_rename = rename_side("orig_", original);
    let other_rename = rename_side(other_prefix, other);

    let mut product = TransitionSystem {
        name: format!("{}~{}", original.name, other.name),
        ..Default::default()
    };
    // Inputs: shared original inputs plus the other side's
    // extra inputs.
    product.inputs = original.inputs.clone();
    for v in &other.inputs {
        if !shared_inputs.contains(&v.name) {
            product.inputs.push(v.clone());
        }
    }
    for (ts, rename) in [(original, &orig_rename), (other, &other_rename)] {
        for v in &ts.state {
            product.state.push(Var {
                name: rename(&v.name),
                sort: v.sort,
            });
        }
        for (n, e) in &ts.init {
            product.init.push((rename(n), e.rename(rename)));
        }
        for a in &ts.step {
            product.step.push(crate::ts::Assign {
                target: rename(&a.target),
                sort: a.sort,
                expr: a.expr.rename(rename),
            });
        }
        for c in &ts.constraints {
            product.constraints.push(c.rename(rename));
        }
        for (n, e) in &ts.next_state {
            product.next_state.push((rename(n), e.rename(rename)));
        }
    }
    // Leaves/outputs of the original side, for census
    // completeness of the product.
    for (n, e) in &original.leaves {
        product.leaves.insert(n.clone(), e.rename(&orig_rename));
    }
    for (n, e) in &original.outputs {
        product.outputs.push((n.clone(), e.rename(&orig_rename)));
    }
    // Divergence on this tick: state, leaves, outputs.
    let mut divergences = Vec::new();
    for v in &original.state {
        if other.state.iter().any(|o| o.name == v.name) {
            divergences.push(
                Expr::eq(
                    Expr::var(format!("orig_{}", v.name), v.sort),
                    Expr::var(format!("{other_prefix}{}", v.name), v.sort),
                )
                .not(),
            );
        }
    }
    for (n, e) in &original.leaves {
        let other_e = other.leaves.get(n).unwrap_or(e);
        divergences.push(Expr::eq(e.rename(&orig_rename), other_e.rename(&other_rename)).not());
    }
    for (n, e) in &original.outputs {
        let other_e = other
            .outputs
            .iter()
            .find(|(m, _)| m == n)
            .map(|(_, e)| e)
            .unwrap_or(e);
        divergences.push(Expr::eq(e.rename(&orig_rename), other_e.rename(&other_rename)).not());
    }
    // Assumptions compiled on the original, renamed onto
    // the orig_ side (shared inputs stay shared).
    let product_assumptions: Vec<CompiledAttempt> = assumptions
        .iter()
        .map(|a| CompiledAttempt {
            expr: a.expr.rename(&|n: &str| match split_cycle(n) {
                Some((base, k)) if !shared_inputs.contains(base) => {
                    format!("orig_{base}@{k}")
                }
                _ => n.to_string(),
            }),
            end: a.end,
        })
        .collect();
    augment(
        &product,
        &product_assumptions,
        &[MonitorEvent::OneTick(Expr::or(divergences))],
        what,
    )
}

/// Equality predicates between corresponding original /
/// other state variables, for IC3 vocabulary on a
/// divergence product: equivalence invariants are
/// conjunctions of these, and supplying them keeps the
/// search from rediscovering correspondence one exact
/// value at a time.
pub(crate) fn divergence_predicates(
    original: &TransitionSystem,
    other: &TransitionSystem,
    other_prefix: &str,
) -> Vec<Expr> {
    original
        .state
        .iter()
        .filter(|v| {
            other
                .state
                .iter()
                .any(|o| o.name == v.name && o.sort == v.sort)
        })
        .map(|v| {
            Expr::eq(
                Expr::var(format!("orig_{}", v.name), v.sort),
                Expr::var(format!("{other_prefix}{}", v.name), v.sort),
            )
        })
        .collect()
}
