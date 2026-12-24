//! In-order scoreboard (MVP spec §6). Out-of-order/tagged
//! matching is P1.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Debug;
use std::rc::Rc;

use crate::executor::{note_progress, Ctx};
use crate::tlm::Subscriber;

/// Compares expected items (from a reference model) against actual
/// items (from a monitor) in order. Mismatches are error reports
/// naming cycle, index, expected vs actual; checking continues.
/// Unmatched items at `check` are errors.
type MismatchCallback<T> = Box<dyn FnMut(&T, &T)>;

pub struct Scoreboard<T: Debug + PartialEq> {
    name: String,
    expected: VecDeque<(u64, T)>,
    actual: VecDeque<(u64, T)>,
    matched: u64,
    mismatched: u64,
    actual_seen: u64,
    expected_seen: u64,
    latency_min: u64,
    latency_max: u64,
    latency_sum: u64,
    on_match: crate::callbacks::CallbackList<T>,
    on_mismatch: Vec<MismatchCallback<T>>,
}

/// Expected-to-actual latency over matched pairs, in cycles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LatencyStats {
    pub count: u64,
    pub min: u64,
    pub max: u64,
    pub avg: f64,
}

impl<T: Debug + PartialEq> Scoreboard<T> {
    pub fn new(name: &str) -> Self {
        Scoreboard {
            name: name.to_string(),
            expected: VecDeque::new(),
            actual: VecDeque::new(),
            matched: 0,
            mismatched: 0,
            actual_seen: 0,
            expected_seen: 0,
            latency_min: u64::MAX,
            latency_max: 0,
            latency_sum: 0,
            on_match: crate::callbacks::CallbackList::new(),
            on_mismatch: Vec::new(),
        }
    }

    /// Callback invoked with each matched actual item.
    pub fn on_match(&mut self, callback: impl FnMut(&T) + 'static) {
        self.on_match.add(callback);
    }

    /// Callback invoked with (expected, actual) on each mismatch,
    /// after the error report.
    pub fn on_mismatch(&mut self, callback: impl FnMut(&T, &T) + 'static) {
        self.on_mismatch.push(Box::new(callback));
    }

    pub fn latency_stats(&self) -> Option<LatencyStats> {
        if self.matched == 0 {
            return None;
        }
        Some(LatencyStats {
            count: self.matched,
            min: self.latency_min,
            max: self.latency_max,
            avg: self.latency_sum as f64 / self.matched as f64,
        })
    }

    pub fn write_expected(&mut self, ctx: &Ctx, item: T) {
        self.expected_seen += 1;
        self.expected.push_back((ctx.cycle(), item));
        note_progress();
        self.try_match(ctx);
    }

    pub fn write_actual(&mut self, ctx: &Ctx, item: T) {
        self.actual_seen += 1;
        ctx.mark_progress();
        self.actual.push_back((ctx.cycle(), item));
        note_progress();
        self.try_match(ctx);
    }

    /// Match expected/actual pairs in order as both sides become
    /// available. Either side may arrive first (a bypass deq can
    /// be observed before the enq tap event is delivered), so both
    /// are buffered — UVM analysis-FIFO scoreboard behavior.
    fn try_match(&mut self, ctx: &Ctx) {
        while !self.expected.is_empty() && !self.actual.is_empty() {
            let (exp_cycle, exp) = self.expected.pop_front().expect("checked non-empty");
            let (act_cycle, act) = self.actual.pop_front().expect("checked non-empty");
            if exp == act {
                self.matched += 1;
                let latency = act_cycle.saturating_sub(exp_cycle);
                self.latency_min = self.latency_min.min(latency);
                self.latency_max = self.latency_max.max(latency);
                self.latency_sum += latency;
                self.on_match.invoke(&act);
            } else {
                self.mismatched += 1;
                ctx.error(format!(
                    "scoreboard {}: mismatch at pair #{}: expected {exp:?}, got {act:?}",
                    self.name,
                    self.matched + self.mismatched
                ));
                for callback in &mut self.on_mismatch {
                    callback(&exp, &act);
                }
            }
        }
    }

    pub fn matched(&self) -> u64 {
        self.matched
    }

    pub fn mismatched(&self) -> u64 {
        self.mismatched
    }

    pub fn pending_expected(&self) -> usize {
        self.expected.len()
    }

    /// End-of-test check: every expected item must have been matched.
    pub fn check(&self, ctx: &Ctx) {
        if !self.expected.is_empty() || !self.actual.is_empty() {
            ctx.error(format!(
                "scoreboard {}: {} expected item(s) never arrived (first: {:?}), \
                 {} unexpected actual item(s) (first: {:?}); matched {}, mismatched {}",
                self.name,
                self.expected.len(),
                self.expected.front().map(|(_, i)| i),
                self.actual.len(),
                self.actual.front().map(|(_, i)| i),
                self.matched,
                self.mismatched
            ));
        } else {
            let latency = match self.latency_stats() {
                Some(stats) => format!(
                    ", latency min {} max {} avg {:.1}",
                    stats.min, stats.max, stats.avg
                ),
                None => String::new(),
            };
            ctx.info(format!(
                "scoreboard {}: {} matched, {} mismatched{}",
                self.name, self.matched, self.mismatched, latency
            ));
        }
    }
}

/// Subscriber adapter: feed a scoreboard's expected side from an
/// analysis port.
pub struct ExpectedSubscriber<T: Debug + PartialEq + Clone> {
    pub board: Rc<RefCell<Scoreboard<T>>>,
    pub ctx: Ctx,
}

impl<T: Debug + PartialEq + Clone> Subscriber<T> for ExpectedSubscriber<T> {
    fn write(&mut self, item: &T) {
        self.board
            .borrow_mut()
            .write_expected(&self.ctx, item.clone());
    }
}

/// Subscriber adapter: feed a scoreboard's actual side from an
/// analysis port. Holds a `Ctx` for error reporting.
pub struct ActualSubscriber<T: Debug + PartialEq + Clone> {
    pub board: Rc<RefCell<Scoreboard<T>>>,
    pub ctx: Ctx,
}

impl<T: Debug + PartialEq + Clone> Subscriber<T> for ActualSubscriber<T> {
    fn write(&mut self, item: &T) {
        self.board
            .borrow_mut()
            .write_actual(&self.ctx, item.clone());
    }
}

/// Out-of-order scoreboard (P1): actual items match any pending
/// expected item with an equal key; order across keys is free,
/// order within a key is FIFO. For tagged protocols (AXI IDs,
/// reorder buffers, multi-source arbiters checked per source).
pub struct TaggedScoreboard<K, T>
where
    K: std::hash::Hash + Eq + Clone + Debug,
    T: Debug + PartialEq,
{
    name: String,
    expected: std::collections::HashMap<K, VecDeque<T>>,
    actual: std::collections::HashMap<K, VecDeque<T>>,
    matched: u64,
    mismatched: u64,
}

impl<K, T> TaggedScoreboard<K, T>
where
    K: std::hash::Hash + Eq + Clone + Debug,
    T: Debug + PartialEq,
{
    pub fn new(name: &str) -> Self {
        TaggedScoreboard {
            name: name.to_string(),
            expected: std::collections::HashMap::new(),
            actual: std::collections::HashMap::new(),
            matched: 0,
            mismatched: 0,
        }
    }

    pub fn write_expected(&mut self, ctx: &Ctx, key: K, item: T) {
        self.expected
            .entry(key.clone())
            .or_default()
            .push_back(item);
        note_progress();
        self.try_match(ctx, &key);
    }

    pub fn write_actual(&mut self, ctx: &Ctx, key: K, item: T) {
        ctx.mark_progress();
        self.actual.entry(key.clone()).or_default().push_back(item);
        note_progress();
        self.try_match(ctx, &key);
    }

    fn try_match(&mut self, ctx: &Ctx, key: &K) {
        loop {
            let exp = self.expected.get_mut(key).and_then(|q| {
                if q.is_empty() {
                    None
                } else {
                    q.pop_front()
                }
            });
            let act =
                self.actual
                    .get_mut(key)
                    .and_then(|q| if q.is_empty() { None } else { q.pop_front() });
            match (exp, act) {
                (Some(exp), Some(act)) => {
                    if exp == act {
                        self.matched += 1;
                    } else {
                        self.mismatched += 1;
                        ctx.error(format!(
                            "tagged scoreboard {}: mismatch for key {key:?}: \
                             expected {exp:?}, got {act:?}",
                            self.name
                        ));
                    }
                }
                (Some(exp), None) => {
                    self.expected
                        .get_mut(key)
                        .expect("queue exists")
                        .push_front(exp);
                    break;
                }
                (None, Some(act)) => {
                    self.actual
                        .get_mut(key)
                        .expect("queue exists")
                        .push_front(act);
                    break;
                }
                (None, None) => break,
            }
        }
    }

    pub fn matched(&self) -> u64 {
        self.matched
    }

    pub fn mismatched(&self) -> u64 {
        self.mismatched
    }

    pub fn pending(&self) -> (usize, usize) {
        (
            self.expected.values().map(|q| q.len()).sum(),
            self.actual.values().map(|q| q.len()).sum(),
        )
    }

    pub fn check(&self, ctx: &Ctx) {
        let (exp, act) = self.pending();
        if exp > 0 || act > 0 {
            ctx.error(format!(
                "tagged scoreboard {}: {exp} expected and {act} actual item(s) \
                 unmatched; matched {}, mismatched {}",
                self.name, self.matched, self.mismatched
            ));
        } else {
            ctx.info(format!(
                "tagged scoreboard {}: {} matched, {} mismatched",
                self.name, self.matched, self.mismatched
            ));
        }
    }
}
