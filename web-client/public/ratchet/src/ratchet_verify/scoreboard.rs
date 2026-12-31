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

/// Outcome of an epoch flush: how many pending entries were
/// dropped as stale on each side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlushReport {
    /// Epoch the board was in when the flush was requested.
    pub flushed_epoch: u64,
    /// Epoch the board is in after the flush (unchanged for
    /// `flush_stale`, incremented for `flush_epoch`).
    pub new_epoch: u64,
    pub dropped_expected: usize,
    pub dropped_actual: usize,
}

struct CmpEntry<T> {
    cycle: u64,
    epoch: u64,
    item: T,
}

/// Out-of-order scoreboard (P1): actual items match any pending
/// expected item with an equal key; order across keys is free,
/// order within a key is FIFO. For tagged protocols (AXI IDs,
/// reorder buffers, multi-source arbiters checked per source).
///
/// Epochs and timeout mirror [`CmpScoreboard`]: every entry is
/// tagged with the board's current epoch (or an explicit one via
/// `write_*_in_epoch`); [`flush_epoch`](Self::flush_epoch) drops
/// all pending entries across every key and advances the epoch —
/// the fence/reset kill for queued expectations. A same-key pair
/// whose tags differ is a named cross-epoch mismatch; the
/// older-tagged (stale) entry is dropped and the newer kept, so
/// checking recovers per key. With `with_timeout_cycles(n)`, an
/// expected entry still unmatched when its age reaches `n` cycles
/// expires and is reported missing with key and age (silent-drop
/// checking); expiry is evaluated on
/// [`tick`](Self::tick) / [`advance_to`](Self::advance_to) /
/// [`expire`](Self::expire) / [`check`](Self::check), time folded
/// in from `ctx.cycle()` on every write.
pub struct TaggedScoreboard<K, T>
where
    K: std::hash::Hash + Eq + Clone + Debug,
    T: Debug + PartialEq,
{
    name: String,
    expected: std::collections::HashMap<K, VecDeque<CmpEntry<T>>>,
    actual: std::collections::HashMap<K, VecDeque<CmpEntry<T>>>,
    epoch: u64,
    now: u64,
    timeout_cycles: Option<u64>,
    matched: u64,
    mismatched: u64,
    expired: u64,
    cross_epoch: u64,
    stale_dropped: u64,
    flushed_expected: u64,
    flushed_actual: u64,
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
            epoch: 0,
            now: 0,
            timeout_cycles: None,
            matched: 0,
            mismatched: 0,
            expired: 0,
            cross_epoch: 0,
            stale_dropped: 0,
            flushed_expected: 0,
            flushed_actual: 0,
        }
    }

    /// Builder: expected entries expire after `cycles` cycles.
    pub fn with_timeout_cycles(mut self, cycles: u64) -> Self {
        self.timeout_cycles = Some(cycles);
        self
    }

    pub fn set_timeout_cycles(&mut self, cycles: Option<u64>) {
        self.timeout_cycles = cycles;
    }

    pub fn timeout_cycles(&self) -> Option<u64> {
        self.timeout_cycles
    }

    pub fn matched(&self) -> u64 {
        self.matched
    }

    pub fn mismatched(&self) -> u64 {
        self.mismatched
    }

    /// Expected entries reported missing by timeout so far.
    pub fn expired(&self) -> u64 {
        self.expired
    }

    /// Cross-epoch pairs seen so far (each also drops one stale entry).
    pub fn cross_epoch(&self) -> u64 {
        self.cross_epoch
    }

    /// Stale entries dropped by cross-epoch recovery so far.
    pub fn stale_dropped(&self) -> u64 {
        self.stale_dropped
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The board's clock: max of `ctx.cycle()` seen so far and
    /// cycles supplied through `tick`/`advance_to`.
    pub fn now(&self) -> u64 {
        self.now
    }

    fn stamp(&mut self, ctx: &Ctx) -> u64 {
        self.now = self.now.max(ctx.cycle());
        self.now
    }

    pub fn write_expected(&mut self, ctx: &Ctx, key: K, item: T) {
        let epoch = self.epoch;
        self.write_expected_in_epoch(ctx, epoch, key, item);
    }

    pub fn write_actual(&mut self, ctx: &Ctx, key: K, item: T) {
        let epoch = self.epoch;
        self.write_actual_in_epoch(ctx, epoch, key, item);
    }

    /// Write an expected entry tagged with an explicit epoch, for
    /// a producer that lags a fence/reset.
    pub fn write_expected_in_epoch(&mut self, ctx: &Ctx, epoch: u64, key: K, item: T) {
        let cycle = self.stamp(ctx);
        self.expected
            .entry(key.clone())
            .or_default()
            .push_back(CmpEntry { cycle, epoch, item });
        note_progress();
        self.try_match(ctx, &key);
    }

    pub fn write_actual_in_epoch(&mut self, ctx: &Ctx, epoch: u64, key: K, item: T) {
        let cycle = self.stamp(ctx);
        ctx.mark_progress();
        self.actual
            .entry(key.clone())
            .or_default()
            .push_back(CmpEntry { cycle, epoch, item });
        note_progress();
        self.try_match(ctx, &key);
    }

    fn try_match(&mut self, ctx: &Ctx, key: &K) {
        loop {
            let exp_epoch = self
                .expected
                .get(key)
                .and_then(|q| q.front())
                .map(|e| e.epoch);
            let act_epoch = self
                .actual
                .get(key)
                .and_then(|q| q.front())
                .map(|e| e.epoch);
            let (Some(exp_epoch), Some(act_epoch)) = (exp_epoch, act_epoch) else {
                break;
            };
            if exp_epoch != act_epoch {
                self.cross_epoch += 1;
                self.stale_dropped += 1;
                let dropped = if exp_epoch < act_epoch {
                    "expected"
                } else {
                    "actual"
                };
                let exp_item = &self.expected[key].front().expect("checked").item;
                let act_item = &self.actual[key].front().expect("checked").item;
                ctx.error(format!(
                    "tagged scoreboard {}: cross-epoch mismatch for key {key:?}: \
                     expected item {exp_item:?} tagged epoch {exp_epoch}, \
                     actual item {act_item:?} tagged epoch {act_epoch} \
                     (current epoch {}); dropping stale {dropped} item",
                    self.name, self.epoch
                ));
                if exp_epoch < act_epoch {
                    self.expected.get_mut(key).expect("queue").pop_front();
                } else {
                    self.actual.get_mut(key).expect("queue").pop_front();
                }
                continue;
            }
            let exp = self
                .expected
                .get_mut(key)
                .expect("queue")
                .pop_front()
                .expect("checked");
            let act = self
                .actual
                .get_mut(key)
                .expect("queue")
                .pop_front()
                .expect("checked");
            if exp.item == act.item {
                self.matched += 1;
            } else {
                self.mismatched += 1;
                ctx.error(format!(
                    "tagged scoreboard {}: mismatch for key {key:?}: \
                     expected {:?}, got {:?}",
                    self.name, exp.item, act.item
                ));
            }
        }
    }

    /// Advance the epoch without dropping anything: pending
    /// entries become stale until flushed or met by a
    /// newer-epoch counterpart under the same key.
    pub fn advance_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    /// Fence/reset boundary: drop every pending expected/actual
    /// entry across all keys (counted in the returned report and
    /// logged), then advance the epoch so late arrivals from
    /// before the flush are recognisably stale.
    pub fn flush_epoch(&mut self, ctx: &Ctx) -> FlushReport {
        let (exp, act) = self.pending();
        let report = FlushReport {
            flushed_epoch: self.epoch,
            new_epoch: self.epoch + 1,
            dropped_expected: exp,
            dropped_actual: act,
        };
        self.flushed_expected += exp as u64;
        self.flushed_actual += act as u64;
        self.expected.clear();
        self.actual.clear();
        self.epoch += 1;
        ctx.info(format!(
            "tagged scoreboard {}: epoch flush {} -> {}: dropped {} stale \
             expected, {} stale actual",
            self.name, report.flushed_epoch, report.new_epoch, exp, act
        ));
        report
    }

    /// Alias for [`flush_epoch`](Self::flush_epoch).
    pub fn reset_epoch(&mut self, ctx: &Ctx) -> FlushReport {
        self.flush_epoch(ctx)
    }

    /// Drop only pending entries tagged with an epoch older than
    /// the current one, keeping current-epoch entries.
    pub fn flush_stale(&mut self, ctx: &Ctx) -> FlushReport {
        let epoch = self.epoch;
        let before = self.pending();
        for q in self.expected.values_mut() {
            q.retain(|e| e.epoch >= epoch);
        }
        for q in self.actual.values_mut() {
            q.retain(|e| e.epoch >= epoch);
        }
        let after = self.pending();
        let report = FlushReport {
            flushed_epoch: epoch,
            new_epoch: epoch,
            dropped_expected: before.0 - after.0,
            dropped_actual: before.1 - after.1,
        };
        self.flushed_expected += report.dropped_expected as u64;
        self.flushed_actual += report.dropped_actual as u64;
        ctx.info(format!(
            "tagged scoreboard {}: flush stale (epoch < {epoch}): dropped {} \
             stale expected, {} stale actual",
            self.name, report.dropped_expected, report.dropped_actual
        ));
        let keys: Vec<K> = self.expected.keys().cloned().collect();
        for key in &keys {
            self.try_match(ctx, key);
        }
        report
    }

    /// Advance the board clock by `cycles` and expire timed-out
    /// expected entries; returns how many expired on this tick.
    pub fn tick(&mut self, ctx: &Ctx, cycles: u64) -> usize {
        self.now = self.now.saturating_add(cycles).max(ctx.cycle());
        self.expire(ctx)
    }

    /// Advance the board clock to absolute `cycle` (never
    /// backwards) and expire timed-out expected entries.
    pub fn advance_to(&mut self, ctx: &Ctx, cycle: u64) -> usize {
        self.now = self.now.max(cycle).max(ctx.cycle());
        self.expire(ctx)
    }

    /// Expire every expected entry whose age has reached the
    /// timeout, reporting each as missing with key and age.
    /// No-op without a configured timeout. Actual entries never
    /// expire. Iteration order is sorted by key debug form so
    /// reports are deterministic despite hash storage.
    pub fn expire(&mut self, ctx: &Ctx) -> usize {
        self.stamp(ctx);
        let Some(timeout) = self.timeout_cycles else {
            return 0;
        };
        let now = self.now;
        let mut keys: Vec<K> = self.expected.keys().cloned().collect();
        keys.sort_by_key(|k| format!("{k:?}"));
        let mut expired_now = 0usize;
        for key in &keys {
            let queue = self.expected.get_mut(key).expect("key listed");
            let mut kept: VecDeque<CmpEntry<T>> = VecDeque::new();
            while let Some(entry) = queue.pop_front() {
                let age = now.saturating_sub(entry.cycle);
                if age >= timeout {
                    expired_now += 1;
                    self.expired += 1;
                    ctx.error(format!(
                        "tagged scoreboard {}: timeout: expected item {:?} \
                         for key {key:?} missing after age {age} cycles \
                         (timeout {timeout} cycles, enqueued cycle {}, \
                         now {now}, epoch {})",
                        self.name, entry.item, entry.cycle, entry.epoch
                    ));
                } else {
                    kept.push_back(entry);
                }
            }
            *queue = kept;
        }
        expired_now
    }

    pub fn pending(&self) -> (usize, usize) {
        (
            self.expected.values().map(|q| q.len()).sum(),
            self.actual.values().map(|q| q.len()).sum(),
        )
    }

    /// End-of-test check: expire timed-out expected entries, then
    /// every remaining pending entry is an error.
    pub fn check(&mut self, ctx: &Ctx) {
        self.expire(ctx);
        let (exp, act) = self.pending();
        if exp > 0 || act > 0 {
            ctx.error(format!(
                "tagged scoreboard {}: {exp} expected and {act} actual item(s) \
                 unmatched; matched {}, mismatched {}, expired {}",
                self.name, self.matched, self.mismatched, self.expired
            ));
        } else {
            ctx.info(format!(
                "tagged scoreboard {}: {} matched, {} mismatched, {} expired, \
                 {} stale dropped, flushed {}/{} expected/actual, epoch {}",
                self.name,
                self.matched,
                self.mismatched,
                self.expired,
                self.stale_dropped,
                self.flushed_expected,
                self.flushed_actual,
                self.epoch
            ));
        }
    }
}

// ---------- custom comparator / mask / epoch / timeout ----------

/// Custom comparison for [`CmpScoreboard`] / [`MultiPortScoreboard`]:
/// `Ok(())` is a match, `Err(reason)` is a mismatch whose reason is
/// named in the error report. Replaces the `PartialEq` requirement
/// of [`Scoreboard`]: the item type needs only `Debug`, so
/// approximate (float), field-selective, or stateful (`FnMut`)
/// comparison is expressible.
pub type Comparator<T> = Box<dyn FnMut(&T, &T) -> Result<(), String>>;

/// The plain equality comparator, for item types that do implement
/// `PartialEq`.
pub fn eq_comparator<T: Debug + PartialEq>() -> Comparator<T> {
    Box::new(|expected, actual| {
        if expected == actual {
            Ok(())
        } else {
            Err(format!("expected {expected:?}, got {actual:?}"))
        }
    })
}

/// A named bit field of an integer item, for masked comparison.
/// `mask` is normally contiguous (see [`FieldMask::bits`]); the
/// field value shown in mismatch reports is `(item & mask)`
/// shifted down by the mask's trailing zeros.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldMask {
    pub name: String,
    pub mask: u64,
}

impl FieldMask {
    pub fn new(name: &str, mask: u64) -> Self {
        FieldMask {
            name: name.to_string(),
            mask,
        }
    }

    /// Contiguous field `hi:lo` (inclusive), e.g. `bits("addr", 15, 4)`.
    pub fn bits(name: &str, hi: u32, lo: u32) -> Self {
        assert!(lo <= hi && hi < 64, "field {name}: bad bit range {hi}:{lo}");
        let width = hi - lo + 1;
        let mask = if width >= 64 {
            u64::MAX
        } else {
            ((1u64 << width) - 1) << lo
        };
        FieldMask::new(name, mask)
    }

    fn value(&self, item: u64) -> u64 {
        (item & self.mask) >> self.mask.trailing_zeros()
    }
}

/// The masked bits on which `expected` and `actual` differ, or
/// `None` when they agree on every masked bit. Bits outside `mask`
/// are don't-care.
pub fn mask_mismatch(expected: u64, actual: u64, mask: u64) -> Option<u64> {
    let differing = (expected ^ actual) & mask;
    if differing == 0 {
        None
    } else {
        Some(differing)
    }
}

fn bit_positions(bits: u64) -> Vec<u32> {
    (0..64).filter(|b| bits & (1u64 << b) != 0).collect()
}

/// Masked integer comparison as a comparator verdict: the `Err`
/// names the differing masked bits and their positions.
pub fn mask_compare(expected: u64, actual: u64, mask: u64) -> Result<(), String> {
    match mask_mismatch(expected, actual, mask) {
        None => Ok(()),
        Some(differing) => Err(format!(
            "masked mismatch: expected {expected:#x}, got {actual:#x}, \
             mask {mask:#x}, differing bits {differing:#x} \
             (bit positions {:?})",
            bit_positions(differing)
        )),
    }
}

/// Field-masked integer comparison: only the named fields are
/// compared (bits in no field are don't-care); the `Err` names
/// each mismatching field with its expected/actual field values
/// and differing bits.
pub fn field_mask_compare(expected: u64, actual: u64, fields: &[FieldMask]) -> Result<(), String> {
    let mut bad: Vec<String> = Vec::new();
    for field in fields {
        if let Some(differing) = mask_mismatch(expected, actual, field.mask) {
            bad.push(format!(
                "field {}: expected {:#x}, got {:#x}, differing bits {:#x} \
                 (bit positions {:?})",
                field.name,
                field.value(expected),
                field.value(actual),
                differing,
                bit_positions(differing)
            ));
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "field mismatch: expected {expected:#x}, got {actual:#x}; {}",
            bad.join("; ")
        ))
    }
}

/// Comparator comparing `u64` items under `mask` (see [`mask_compare`]).
pub fn masked_comparator(mask: u64) -> Comparator<u64> {
    Box::new(move |expected, actual| mask_compare(*expected, *actual, mask))
}

/// Comparator comparing `u64` items field by field (see
/// [`field_mask_compare`]).
pub fn field_masked_comparator(fields: Vec<FieldMask>) -> Comparator<u64> {
    Box::new(move |expected, actual| field_mask_compare(*expected, *actual, &fields))
}

/// In-order scoreboard with a custom [`Comparator`] instead of
/// `PartialEq`, plus epoch tagging/flush and expected-item
/// timeout. Additive sibling of [`Scoreboard`], whose API is
/// unchanged; either side may arrive first and both are buffered,
/// as there.
///
/// Epochs model reset/flush boundaries: every entry is tagged
/// with the board's current epoch (or an explicit one), and
/// [`flush_epoch`](Self::flush_epoch) drops all pending entries
/// and advances the epoch. A pair whose tags differ is a named
/// cross-epoch mismatch; the older-tagged (stale) entry is
/// dropped and the newer one kept, so checking recovers.
///
/// Timeout: with `with_timeout_cycles(n)`, an expected entry that
/// is still unmatched when its age reaches `n` cycles expires and
/// is reported missing with its age. Expiry is evaluated on
/// [`tick`](Self::tick) / [`advance_to`](Self::advance_to) /
/// [`expire`](Self::expire) / [`check`](Self::check) — the caller
/// supplies time, either from `ctx.cycle()` (folded in on every
/// write/tick) or by ticking the board's own clock.
pub struct CmpScoreboard<T: Debug> {
    name: String,
    compare: Comparator<T>,
    expected: VecDeque<CmpEntry<T>>,
    actual: VecDeque<CmpEntry<T>>,
    epoch: u64,
    now: u64,
    timeout_cycles: Option<u64>,
    matched: u64,
    mismatched: u64,
    expired: u64,
    cross_epoch: u64,
    stale_dropped: u64,
    flushed_expected: u64,
    flushed_actual: u64,
    on_match: crate::callbacks::CallbackList<T>,
    on_mismatch: Vec<MismatchCallback<T>>,
}

impl<T: Debug> CmpScoreboard<T> {
    pub fn new(name: &str, compare: impl FnMut(&T, &T) -> Result<(), String> + 'static) -> Self {
        CmpScoreboard {
            name: name.to_string(),
            compare: Box::new(compare),
            expected: VecDeque::new(),
            actual: VecDeque::new(),
            epoch: 0,
            now: 0,
            timeout_cycles: None,
            matched: 0,
            mismatched: 0,
            expired: 0,
            cross_epoch: 0,
            stale_dropped: 0,
            flushed_expected: 0,
            flushed_actual: 0,
            on_match: crate::callbacks::CallbackList::new(),
            on_mismatch: Vec::new(),
        }
    }

    /// Builder: expected entries expire after `cycles` cycles.
    pub fn with_timeout_cycles(mut self, cycles: u64) -> Self {
        self.timeout_cycles = Some(cycles);
        self
    }

    pub fn set_timeout_cycles(&mut self, cycles: Option<u64>) {
        self.timeout_cycles = cycles;
    }

    pub fn timeout_cycles(&self) -> Option<u64> {
        self.timeout_cycles
    }

    /// Callback invoked with each matched actual item.
    pub fn on_match(&mut self, callback: impl FnMut(&T) + 'static) {
        self.on_match.add(callback);
    }

    /// Callback invoked with (expected, actual) on each comparator
    /// mismatch, after the error report.
    pub fn on_mismatch(&mut self, callback: impl FnMut(&T, &T) + 'static) {
        self.on_mismatch.push(Box::new(callback));
    }

    pub fn matched(&self) -> u64 {
        self.matched
    }

    pub fn mismatched(&self) -> u64 {
        self.mismatched
    }

    /// Expected entries reported missing by timeout so far.
    pub fn expired(&self) -> u64 {
        self.expired
    }

    /// Cross-epoch pairs seen so far (each also drops one stale entry).
    pub fn cross_epoch(&self) -> u64 {
        self.cross_epoch
    }

    /// Stale entries dropped by cross-epoch recovery so far.
    pub fn stale_dropped(&self) -> u64 {
        self.stale_dropped
    }

    pub fn pending_expected(&self) -> usize {
        self.expected.len()
    }

    pub fn pending_actual(&self) -> usize {
        self.actual.len()
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The board's clock: max of `ctx.cycle()` seen so far and
    /// cycles supplied through `tick`/`advance_to`.
    pub fn now(&self) -> u64 {
        self.now
    }

    fn stamp(&mut self, ctx: &Ctx) -> u64 {
        self.now = self.now.max(ctx.cycle());
        self.now
    }

    pub fn write_expected(&mut self, ctx: &Ctx, item: T) {
        let epoch = self.epoch;
        self.write_expected_in_epoch(ctx, epoch, item);
    }

    pub fn write_actual(&mut self, ctx: &Ctx, item: T) {
        let epoch = self.epoch;
        self.write_actual_in_epoch(ctx, epoch, item);
    }

    /// Write an expected entry tagged with an explicit epoch, for
    /// a producer that lags a reset (its tag then differs from the
    /// board's current epoch and is named at match/flush time).
    pub fn write_expected_in_epoch(&mut self, ctx: &Ctx, epoch: u64, item: T) {
        let cycle = self.stamp(ctx);
        self.expected.push_back(CmpEntry { cycle, epoch, item });
        note_progress();
        self.try_match(ctx);
    }

    pub fn write_actual_in_epoch(&mut self, ctx: &Ctx, epoch: u64, item: T) {
        let cycle = self.stamp(ctx);
        ctx.mark_progress();
        self.actual.push_back(CmpEntry { cycle, epoch, item });
        note_progress();
        self.try_match(ctx);
    }

    fn try_match(&mut self, ctx: &Ctx) {
        while !self.expected.is_empty() && !self.actual.is_empty() {
            let exp_epoch = self.expected.front().expect("checked").epoch;
            let act_epoch = self.actual.front().expect("checked").epoch;
            if exp_epoch != act_epoch {
                self.cross_epoch += 1;
                self.stale_dropped += 1;
                // Drop the older-tagged side, keep the newer entry
                // to match its own epoch's counterpart.
                let dropped = if exp_epoch < act_epoch {
                    "expected"
                } else {
                    "actual"
                };
                let exp_item = &self.expected.front().expect("checked").item;
                let act_item = &self.actual.front().expect("checked").item;
                ctx.error(format!(
                    "scoreboard {}: cross-epoch mismatch: expected item {exp_item:?} \
                     tagged epoch {exp_epoch}, actual item {act_item:?} tagged \
                     epoch {act_epoch} (current epoch {}); dropping stale {dropped} item",
                    self.name, self.epoch
                ));
                if exp_epoch < act_epoch {
                    self.expected.pop_front();
                } else {
                    self.actual.pop_front();
                }
                continue;
            }
            let exp = self.expected.pop_front().expect("checked non-empty");
            let act = self.actual.pop_front().expect("checked non-empty");
            match (self.compare)(&exp.item, &act.item) {
                Ok(()) => {
                    self.matched += 1;
                    self.on_match.invoke(&act.item);
                }
                Err(reason) => {
                    self.mismatched += 1;
                    ctx.error(format!(
                        "scoreboard {}: mismatch at pair #{}: expected {:?}, \
                         got {:?}: {reason}",
                        self.name,
                        self.matched + self.mismatched,
                        exp.item,
                        act.item
                    ));
                    for callback in &mut self.on_mismatch {
                        callback(&exp.item, &act.item);
                    }
                }
            }
        }
    }

    /// Advance the epoch without dropping anything: pending
    /// entries become stale (tagged with an older epoch) until
    /// flushed or met by a newer-epoch counterpart.
    pub fn advance_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    /// Reset boundary: drop every pending expected/actual entry
    /// (counted in the returned report and logged), then advance
    /// the epoch so late arrivals from before the flush are
    /// recognisably stale.
    pub fn flush_epoch(&mut self, ctx: &Ctx) -> FlushReport {
        let report = FlushReport {
            flushed_epoch: self.epoch,
            new_epoch: self.epoch + 1,
            dropped_expected: self.expected.len(),
            dropped_actual: self.actual.len(),
        };
        self.flushed_expected += report.dropped_expected as u64;
        self.flushed_actual += report.dropped_actual as u64;
        self.expected.clear();
        self.actual.clear();
        self.epoch += 1;
        ctx.info(format!(
            "scoreboard {}: epoch flush {} -> {}: dropped {} stale expected, \
             {} stale actual",
            self.name,
            report.flushed_epoch,
            report.new_epoch,
            report.dropped_expected,
            report.dropped_actual
        ));
        report
    }

    /// Alias for [`flush_epoch`](Self::flush_epoch).
    pub fn reset_epoch(&mut self, ctx: &Ctx) -> FlushReport {
        self.flush_epoch(ctx)
    }

    /// Drop only pending entries tagged with an epoch older than
    /// the current one, keeping current-epoch entries.
    pub fn flush_stale(&mut self, ctx: &Ctx) -> FlushReport {
        let epoch = self.epoch;
        let before = (self.expected.len(), self.actual.len());
        self.expected.retain(|e| e.epoch >= epoch);
        self.actual.retain(|e| e.epoch >= epoch);
        let report = FlushReport {
            flushed_epoch: epoch,
            new_epoch: epoch,
            dropped_expected: before.0 - self.expected.len(),
            dropped_actual: before.1 - self.actual.len(),
        };
        self.flushed_expected += report.dropped_expected as u64;
        self.flushed_actual += report.dropped_actual as u64;
        ctx.info(format!(
            "scoreboard {}: flush stale (epoch < {epoch}): dropped {} stale \
             expected, {} stale actual",
            self.name, report.dropped_expected, report.dropped_actual
        ));
        self.try_match(ctx);
        report
    }

    /// Advance the board clock by `cycles` and expire timed-out
    /// expected entries; returns how many expired on this tick.
    pub fn tick(&mut self, ctx: &Ctx, cycles: u64) -> usize {
        self.now = self.now.saturating_add(cycles).max(ctx.cycle());
        self.expire(ctx)
    }

    /// Advance the board clock to absolute `cycle` (never
    /// backwards) and expire timed-out expected entries.
    pub fn advance_to(&mut self, ctx: &Ctx, cycle: u64) -> usize {
        self.now = self.now.max(cycle).max(ctx.cycle());
        self.expire(ctx)
    }

    /// Expire every expected entry whose age has reached the
    /// timeout, reporting each as missing with its age. No-op
    /// without a configured timeout. Actual entries never expire.
    pub fn expire(&mut self, ctx: &Ctx) -> usize {
        self.stamp(ctx);
        let Some(timeout) = self.timeout_cycles else {
            return 0;
        };
        let now = self.now;
        let mut kept: VecDeque<CmpEntry<T>> = VecDeque::new();
        let mut expired_now = 0usize;
        while let Some(entry) = self.expected.pop_front() {
            let age = now.saturating_sub(entry.cycle);
            if age >= timeout {
                expired_now += 1;
                self.expired += 1;
                ctx.error(format!(
                    "scoreboard {}: timeout: expected item {:?} missing after \
                     age {age} cycles (timeout {timeout} cycles, enqueued \
                     cycle {}, now {now}, epoch {})",
                    self.name, entry.item, entry.cycle, entry.epoch
                ));
            } else {
                kept.push_back(entry);
            }
        }
        self.expected = kept;
        expired_now
    }

    /// End-of-test check: expire timed-out expected entries, then
    /// every remaining pending entry is an error (named with its
    /// epoch and age).
    pub fn check(&mut self, ctx: &Ctx) {
        self.expire(ctx);
        if !self.expected.is_empty() || !self.actual.is_empty() {
            let first_exp = self.expected.front().map(|e| {
                format!(
                    "{:?} (epoch {}, age {} cycles)",
                    e.item,
                    e.epoch,
                    self.now.saturating_sub(e.cycle)
                )
            });
            let first_act = self.actual.front().map(|e| {
                format!(
                    "{:?} (epoch {}, age {} cycles)",
                    e.item,
                    e.epoch,
                    self.now.saturating_sub(e.cycle)
                )
            });
            ctx.error(format!(
                "scoreboard {}: {} expected item(s) never arrived (first: {}), \
                 {} unexpected actual item(s) (first: {}); matched {}, \
                 mismatched {}, expired {}",
                self.name,
                self.expected.len(),
                first_exp.as_deref().unwrap_or("none"),
                self.actual.len(),
                first_act.as_deref().unwrap_or("none"),
                self.matched,
                self.mismatched,
                self.expired
            ));
        } else {
            ctx.info(format!(
                "scoreboard {}: {} matched, {} mismatched, {} expired, \
                 {} stale dropped, flushed {}/{} expected/actual, epoch {}",
                self.name,
                self.matched,
                self.mismatched,
                self.expired,
                self.stale_dropped,
                self.flushed_expected,
                self.flushed_actual,
                self.epoch
            ));
        }
    }
}

impl<T: Debug + PartialEq + 'static> CmpScoreboard<T> {
    /// Equality-comparator board (epoch/timeout still available).
    pub fn eq(name: &str) -> Self {
        CmpScoreboard::new(name, eq_comparator::<T>())
    }
}

impl CmpScoreboard<u64> {
    /// Board comparing `u64` items under `mask`.
    pub fn masked(name: &str, mask: u64) -> Self {
        CmpScoreboard::new(name, masked_comparator(mask))
    }

    /// Board comparing `u64` items field by field.
    pub fn field_masked(name: &str, fields: Vec<FieldMask>) -> Self {
        CmpScoreboard::new(name, field_masked_comparator(fields))
    }
}

// ---------- cross-port ordering ----------

/// Ordering discipline of a [`MultiPortScoreboard`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortOrdering {
    /// One global expected sequence of `(port, item)`: an actual
    /// from any port must match the head of that sequence, port
    /// included. An actual arriving ahead of its turn is a named
    /// cross-port out-of-order error and is dropped (not buffered
    /// for reordering — that would defeat the check).
    Global,
    /// In-order within each port, free order across ports (the
    /// per-source discipline of [`TaggedScoreboard`], with a
    /// custom comparator).
    PerPort,
}

struct PortQueues<P, T> {
    port: P,
    expected: VecDeque<T>,
    actual: VecDeque<T>,
}

/// Multi-port scoreboard with a custom [`Comparator`]: expected
/// items are pushed per port, actuals arrive from any port, and
/// [`PortOrdering`] decides whether the ports share one global
/// order or are checked independently. Either side may arrive
/// first and is buffered, as in [`Scoreboard`].
pub struct MultiPortScoreboard<P, T>
where
    P: Debug + PartialEq + Clone,
    T: Debug,
{
    name: String,
    ordering: PortOrdering,
    compare: Comparator<T>,
    global_expected: VecDeque<(P, T)>,
    global_actual: VecDeque<(P, T)>,
    ports: Vec<PortQueues<P, T>>,
    matched: u64,
    mismatched: u64,
    out_of_order: u64,
}

impl<P, T> MultiPortScoreboard<P, T>
where
    P: Debug + PartialEq + Clone,
    T: Debug,
{
    pub fn new(
        name: &str,
        ordering: PortOrdering,
        compare: impl FnMut(&T, &T) -> Result<(), String> + 'static,
    ) -> Self {
        MultiPortScoreboard {
            name: name.to_string(),
            ordering,
            compare: Box::new(compare),
            global_expected: VecDeque::new(),
            global_actual: VecDeque::new(),
            ports: Vec::new(),
            matched: 0,
            mismatched: 0,
            out_of_order: 0,
        }
    }

    pub fn new_global(
        name: &str,
        compare: impl FnMut(&T, &T) -> Result<(), String> + 'static,
    ) -> Self {
        Self::new(name, PortOrdering::Global, compare)
    }

    pub fn new_per_port(
        name: &str,
        compare: impl FnMut(&T, &T) -> Result<(), String> + 'static,
    ) -> Self {
        Self::new(name, PortOrdering::PerPort, compare)
    }

    pub fn ordering(&self) -> PortOrdering {
        self.ordering
    }

    pub fn matched(&self) -> u64 {
        self.matched
    }

    pub fn mismatched(&self) -> u64 {
        self.mismatched
    }

    /// Actuals dropped for arriving ahead of their global turn.
    pub fn out_of_order(&self) -> u64 {
        self.out_of_order
    }

    /// `(pending expected, pending actual)` across all ports.
    pub fn pending(&self) -> (usize, usize) {
        match self.ordering {
            PortOrdering::Global => (self.global_expected.len(), self.global_actual.len()),
            PortOrdering::PerPort => (
                self.ports.iter().map(|q| q.expected.len()).sum(),
                self.ports.iter().map(|q| q.actual.len()).sum(),
            ),
        }
    }

    pub fn pending_on_port(&self, port: &P) -> (usize, usize) {
        match self.ordering {
            PortOrdering::Global => (
                self.global_expected
                    .iter()
                    .filter(|(p, _)| p == port)
                    .count(),
                self.global_actual.iter().filter(|(p, _)| p == port).count(),
            ),
            PortOrdering::PerPort => self
                .ports
                .iter()
                .find(|q| &q.port == port)
                .map(|q| (q.expected.len(), q.actual.len()))
                .unwrap_or((0, 0)),
        }
    }

    fn port_index(&mut self, port: &P) -> usize {
        if let Some(idx) = self.ports.iter().position(|q| &q.port == port) {
            idx
        } else {
            self.ports.push(PortQueues {
                port: port.clone(),
                expected: VecDeque::new(),
                actual: VecDeque::new(),
            });
            self.ports.len() - 1
        }
    }

    pub fn write_expected(&mut self, ctx: &Ctx, port: P, item: T) {
        note_progress();
        match self.ordering {
            PortOrdering::Global => {
                self.global_expected.push_back((port, item));
                self.try_match_global(ctx);
            }
            PortOrdering::PerPort => {
                let idx = self.port_index(&port);
                self.ports[idx].expected.push_back(item);
                self.try_match_port(ctx, idx);
            }
        }
    }

    pub fn write_actual(&mut self, ctx: &Ctx, port: P, item: T) {
        ctx.mark_progress();
        note_progress();
        match self.ordering {
            PortOrdering::Global => {
                self.global_actual.push_back((port, item));
                self.try_match_global(ctx);
            }
            PortOrdering::PerPort => {
                let idx = self.port_index(&port);
                self.ports[idx].actual.push_back(item);
                self.try_match_port(ctx, idx);
            }
        }
    }

    fn compare_pair(&mut self, ctx: &Ctx, port: &P, exp: &T, act: &T) {
        match (self.compare)(exp, act) {
            Ok(()) => self.matched += 1,
            Err(reason) => {
                self.mismatched += 1;
                ctx.error(format!(
                    "multi-port scoreboard {}: mismatch on port {port:?}: \
                     expected {exp:?}, got {act:?}: {reason}",
                    self.name
                ));
            }
        }
    }

    fn try_match_global(&mut self, ctx: &Ctx) {
        while !self.global_expected.is_empty() && !self.global_actual.is_empty() {
            let (exp_port, exp_item) = self.global_expected.front().expect("checked");
            let (act_port, act_item) = self.global_actual.front().expect("checked");
            if exp_port != act_port {
                self.out_of_order += 1;
                ctx.error(format!(
                    "multi-port scoreboard {}: cross-port out-of-order: \
                     expected head is port {exp_port:?} item {exp_item:?}, \
                     got actual from port {act_port:?} item {act_item:?}; \
                     actual dropped",
                    self.name
                ));
                self.global_actual.pop_front();
                continue;
            }
            let (port, exp) = self.global_expected.pop_front().expect("checked");
            let (_, act) = self.global_actual.pop_front().expect("checked");
            self.compare_pair(ctx, &port, &exp, &act);
        }
    }

    fn try_match_port(&mut self, ctx: &Ctx, idx: usize) {
        while !self.ports[idx].expected.is_empty() && !self.ports[idx].actual.is_empty() {
            let exp = self.ports[idx].expected.pop_front().expect("checked");
            let act = self.ports[idx].actual.pop_front().expect("checked");
            let port = self.ports[idx].port.clone();
            self.compare_pair(ctx, &port, &exp, &act);
        }
    }

    pub fn check(&self, ctx: &Ctx) {
        let (exp, act) = self.pending();
        if exp > 0 || act > 0 {
            let detail = match self.ordering {
                PortOrdering::Global => format!(
                    "first expected {:?}, first actual {:?}",
                    self.global_expected.front(),
                    self.global_actual.front()
                ),
                PortOrdering::PerPort => self
                    .ports
                    .iter()
                    .filter(|q| !q.expected.is_empty() || !q.actual.is_empty())
                    .map(|q| {
                        format!(
                            "port {:?}: {} expected, {} actual",
                            q.port,
                            q.expected.len(),
                            q.actual.len()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            };
            ctx.error(format!(
                "multi-port scoreboard {}: {exp} expected and {act} actual \
                 item(s) unmatched ({detail}); matched {}, mismatched {}, \
                 out-of-order {}",
                self.name, self.matched, self.mismatched, self.out_of_order
            ));
        } else {
            ctx.info(format!(
                "multi-port scoreboard {}: {} matched, {} mismatched, \
                 {} out-of-order",
                self.name, self.matched, self.mismatched, self.out_of_order
            ));
        }
    }
}

impl<P, T> MultiPortScoreboard<P, T>
where
    P: Debug + PartialEq + Clone,
    T: Debug + PartialEq + 'static,
{
    /// Global-order board with the equality comparator.
    pub fn global_eq(name: &str) -> Self {
        Self::new_global(name, eq_comparator::<T>())
    }

    /// Per-port-order board with the equality comparator.
    pub fn per_port_eq(name: &str) -> Self {
        Self::new_per_port(name, eq_comparator::<T>())
    }
}
