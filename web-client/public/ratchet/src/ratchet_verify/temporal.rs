//! Temporal assertion cycle observers (P1).
//!
//! SVA-shaped properties sampled once per cycle by free tasks:
//! `always`, `eventually within N`, and implication
//! `trigger |-> ##[0:N] response`. Sample closures read whatever
//! state they capture (tap counters, `borrow()`ed internals,
//! analysis-fed flags). Violations are error reports naming the
//! assertion and cycle; observers hold no objection, so they never
//! keep a test alive by themselves.

use crate::executor::Ctx;

/// `assert always (cond)`: error on the first cycle `sample`
/// returns false, then keep observing (each false cycle errors).
pub fn assert_always(ctx: &Ctx, name: &str, mut sample: impl FnMut(u64) -> bool + 'static) {
    let task_ctx = ctx.clone();
    let name = name.to_string();
    ctx.clone().spawn(&format!("assert_{name}"), async move {
        loop {
            let cycle = task_ctx.cycle();
            if !sample(cycle) {
                task_ctx.error(format!(
                    "temporal assertion {name}: violated at cycle {cycle}"
                ));
            }
            task_ctx.next_cycle().await;
        }
    });
}

/// `assert eventually within N (cond)`: error if `sample` has not
/// returned true within `window` cycles of now. Holds an objection
/// until satisfied or violated, so the test cannot end first.
pub fn assert_eventually_within(
    ctx: &Ctx,
    name: &str,
    window: u64,
    mut sample: impl FnMut(u64) -> bool + 'static,
) {
    let task_ctx = ctx.clone();
    let name = name.to_string();
    ctx.clone().spawn(&format!("assert_{name}"), async move {
        let _guard = task_ctx.raise_objection("temporal assertion pending");
        let start = task_ctx.cycle();
        loop {
            let cycle = task_ctx.cycle();
            if sample(cycle) {
                return;
            }
            if cycle >= start + window {
                task_ctx.error(format!(
                    "temporal assertion {name}: not satisfied within {window} cycles \
                     (started cycle {start})"
                ));
                return;
            }
            task_ctx.next_cycle().await;
        }
    });
}

/// `trigger |-> ##[0:N] response`: every cycle `trigger` samples
/// true, `response` must sample true within the next `window`
/// cycles (same cycle counts). Overlapping triggers are tracked
/// independently; each expiry is an error naming the trigger cycle.
pub fn assert_implies_within(
    ctx: &Ctx,
    name: &str,
    window: u64,
    mut trigger: impl FnMut(u64) -> bool + 'static,
    mut response: impl FnMut(u64) -> bool + 'static,
) {
    let task_ctx = ctx.clone();
    let name = name.to_string();
    ctx.clone().spawn(&format!("assert_{name}"), async move {
        let mut pending: Vec<u64> = Vec::new(); // trigger cycles awaiting response
        loop {
            let cycle = task_ctx.cycle();
            if trigger(cycle) {
                pending.push(cycle);
            }
            if response(cycle) {
                pending.retain(|t| cycle > t + window);
            }
            let expired: Vec<u64> = pending
                .iter()
                .copied()
                .filter(|t| cycle > t + window)
                .collect();
            for t in &expired {
                task_ctx.error(format!(
                    "temporal assertion {name}: trigger at cycle {t} had no response \
                     within {window} cycles"
                ));
            }
            pending.retain(|t| cycle <= t + window);
            task_ctx.next_cycle().await;
        }
    });
}

/// Heartbeat watchdog (uvm_heartbeat): error if the progress
/// counter sampled by `progress` does not change for `window`
/// consecutive cycles. Catches a hung-but-objecting test long
/// before the global timeout, naming the stall. Holds no
/// objection; fires once per stall, then re-arms.
pub fn spawn_heartbeat(
    ctx: &Ctx,
    name: &str,
    window: u64,
    mut progress: impl FnMut() -> u64 + 'static,
) {
    let task_ctx = ctx.clone();
    let name = name.to_string();
    ctx.clone().spawn(&format!("heartbeat_{name}"), async move {
        let mut last_value = progress();
        let mut last_change = task_ctx.cycle();
        let mut fired = false;
        loop {
            task_ctx.next_cycle().await;
            let value = progress();
            let cycle = task_ctx.cycle();
            if value != last_value {
                last_value = value;
                last_change = cycle;
                fired = false;
            } else if !fired && cycle >= last_change + window {
                task_ctx.error(format!(
                    "heartbeat {name}: no progress for {window} cycles \
                     (last progress cycle {last_change}, counter {last_value})"
                ));
                fired = true;
            }
        }
    });
}
