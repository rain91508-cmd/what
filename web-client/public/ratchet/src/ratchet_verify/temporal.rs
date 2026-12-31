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

// ---------- captured-data assertions ----------

/// Verdict of a captured-data consequent for one outstanding
/// capture on one cycle. `Fail` is definitive for that capture:
/// it retires the capture and records one error. A response that
/// belongs to a *different* outstanding capture is not a failure
/// of this one — return `Pending` for it (key `Fail` on a tag/id
/// match, or use it only when any response must belong to this
/// capture, e.g. a single-outstanding protocol); a capture whose
/// response never satisfies the consequent is caught by expiry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapturedCheck {
    /// Not satisfied yet; keep checking on later cycles in window.
    Pending,
    /// Satisfied; retire this capture.
    Pass,
    /// Definitively violated; retire this capture and error with
    /// this detail (the report adds name, captured value, cycles,
    /// window, and expiry).
    Fail(String),
}

impl CapturedCheck {
    /// `Fail` with a detail message naming what was observed.
    pub fn fail(detail: impl Into<String>) -> Self {
        CapturedCheck::Fail(detail.into())
    }
}

struct PendingCapture<T> {
    captured: T,
    start: u64,
    earliest: u64,
    deadline: u64,
}

/// SVA-like captured-data assertion, no disable condition: see
/// [`spawn_assert_captured_disable_if`].
pub fn spawn_assert_captured<T, A, C>(
    ctx: &Ctx,
    name: &str,
    window: std::ops::RangeInclusive<u64>,
    antecedent: A,
    consequent: C,
) where
    T: std::fmt::Debug + 'static,
    A: FnMut(u64) -> Option<T> + 'static,
    C: FnMut(u64, &T) -> CapturedCheck + 'static,
{
    spawn_assert_captured_disable_if(ctx, name, window, |_| false, antecedent, consequent)
}

/// `disable iff (disable) (antecedent, captured) |-> ##[min:max]
/// consequent(captured)`: every cycle `antecedent` returns
/// `Some(value)`, that value is captured and `consequent` is
/// sampled once per cycle for it from `min` to `max` cycles after
/// the capture cycle (both bounds inclusive; `0` includes the
/// capture cycle itself) until it returns `Pass` or `Fail`.
/// Overlapping antecedents are tracked independently in capture
/// order, so several captures may be outstanding at once; each
/// `Pass`/`Fail`/expiry retires only its own capture.
///
/// Example shape (request address must echo on the response):
/// `antecedent` returns `Some(req_addr)` on a request handshake,
/// `consequent` returns `Pass` when a response samples with
/// `rsp_addr == *captured`, `Fail(..)` when a response known to
/// belong to this capture carries a different address, and
/// `Pending` while no such response has sampled. The consequent
/// is not sampled before `min`, so a response pulse earlier than
/// the window does not satisfy the capture.
///
/// On any cycle `disable` samples true (reset), all outstanding
/// captures are aborted without error, the antecedent is not
/// sampled, and checking re-arms on later cycles — SVA
/// `disable iff` semantics. Errors name the assertion, the
/// captured value (`Debug`), the capture cycle, the failing or
/// expiry cycle, the window, and the expiry cycle.
///
/// Like the other observers this holds no objection while idle,
/// so it never keeps a test alive waiting for an antecedent; it
/// does hold one while captures are outstanding, so a test cannot
/// end silently before a capture passes, fails, or expires. An
/// empty window (`min > max`) is an error naming the assertion,
/// and no observer is spawned.
pub fn spawn_assert_captured_disable_if<T, A, C, D>(
    ctx: &Ctx,
    name: &str,
    window: std::ops::RangeInclusive<u64>,
    mut disable: D,
    mut antecedent: A,
    mut consequent: C,
) where
    T: std::fmt::Debug + 'static,
    A: FnMut(u64) -> Option<T> + 'static,
    C: FnMut(u64, &T) -> CapturedCheck + 'static,
    D: FnMut(u64) -> bool + 'static,
{
    let (min, max) = (*window.start(), *window.end());
    if min > max {
        ctx.error(format!(
            "temporal assertion {name}: invalid captured-data window [{min},{max}] \
             (min > max); assertion not spawned"
        ));
        return;
    }
    let task_ctx = ctx.clone();
    let name = name.to_string();
    ctx.clone().spawn(&format!("assert_{name}"), async move {
        let mut pending: Vec<PendingCapture<T>> = Vec::new();
        // Held only while captures are outstanding (see doc).
        let mut guard = None;
        loop {
            let cycle = task_ctx.cycle();
            if disable(cycle) {
                pending.clear();
                guard = None;
            } else {
                if let Some(captured) = antecedent(cycle) {
                    pending.push(PendingCapture {
                        captured,
                        start: cycle,
                        earliest: cycle.saturating_add(min),
                        deadline: cycle.saturating_add(max),
                    });
                    if guard.is_none() {
                        guard = Some(task_ctx.raise_objection("captured-data assertion pending"));
                    }
                }
                let mut retained: Vec<PendingCapture<T>> = Vec::new();
                for capture in pending.drain(..) {
                    if cycle < capture.earliest {
                        retained.push(capture);
                        continue;
                    }
                    match consequent(cycle, &capture.captured) {
                        CapturedCheck::Pass => {}
                        CapturedCheck::Fail(detail) => {
                            task_ctx.error(format!(
                                "temporal assertion {name}: captured {:?} at cycle {} \
                                 failed at cycle {cycle} within window [{min},{max}] \
                                 (expiry cycle {}): {detail}",
                                capture.captured, capture.start, capture.deadline
                            ));
                        }
                        CapturedCheck::Pending if cycle >= capture.deadline => {
                            task_ctx.error(format!(
                                "temporal assertion {name}: captured {:?} at cycle {} \
                                 expired at cycle {cycle}: no satisfying response \
                                 within window [{min},{max}] (expiry cycle {})",
                                capture.captured, capture.start, capture.deadline
                            ));
                        }
                        CapturedCheck::Pending => retained.push(capture),
                    }
                }
                pending = retained;
                if pending.is_empty() {
                    guard = None;
                }
            }
            task_ctx.next_cycle().await;
        }
    });
}
