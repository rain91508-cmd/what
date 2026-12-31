//! Agent/driver/monitor helpers (MVP spec §6). Conventions, not
//! base classes: a driver is an interface task consuming a
//! [`SeqItemPort`], a monitor is a free task consuming tap events
//! and writing an [`AnalysisPort`]. These helpers are the skeletons
//! most agents need; anything stranger is hand-written async.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::{Rc, Weak};

use ratchet::{Caller, ExternalId, TapEvent, TapReceiver};

use crate::executor::{Ctx, ObjectionGuard};
use crate::stimulus::Rng;
use crate::tlm::{AnalysisPort, SeqItemPort, TlmFifo};

/// Whether an agent drives (active) or only monitors (passive).
/// Typically a knob: `ctx.knob_str("mode", "active")`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentMode {
    Active,
    Passive,
}

impl AgentMode {
    pub fn from_knob(ctx: &Ctx, name: &str) -> AgentMode {
        match ctx.knob_str(name, "active").as_str() {
            "passive" => AgentMode::Passive,
            "active" => AgentMode::Active,
            other => {
                ctx.error(format!("knob {name}: unknown agent mode {other:?}"));
                AgentMode::Active
            }
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, AgentMode::Active)
    }
}

/// Ready/valid driver loop: pull item, wait for `rdy`, call, report
/// response via `respond(req, ret)`. Runs as an interface task on
/// `ext`, so calls keep same-cycle schedule-position semantics.
pub fn spawn_ready_valid_driver<Req, Rsp, Ret>(
    ctx: &Ctx,
    name: &str,
    ext: ExternalId,
    caller: Caller<Req, Ret>,
    port: SeqItemPort<Req, Rsp>,
    respond: impl Fn(&Req, &Ret) -> Rsp + 'static,
) where
    Req: Clone + 'static,
    Rsp: 'static,
    Ret: Clone + 'static,
{
    let task_ctx = ctx.clone();
    ctx.spawn_interface(name, ext, async move {
        loop {
            let item = task_ctx
                .labeled("get_next_item", port.get_next_item())
                .await;
            while !caller.rdy() {
                task_ctx.next_cycle().await;
            }
            let ret = caller.call(item.req.clone());
            let rsp = respond(&item.req, &ret);
            port.item_done(item.id, rsp);
            task_ctx.mark_progress();
        }
    });
}

/// Tap-to-analysis monitor: forward every tap event through `map`
/// into an analysis port. `map` returning `None` filters the event.
pub fn spawn_tap_monitor<A, R, T>(
    ctx: &Ctx,
    name: &str,
    tap: TapReceiver<A, R>,
    analysis: AnalysisPort<T>,
    map: impl Fn(TapEvent<A, R>) -> Option<T> + 'static,
) where
    A: 'static,
    R: 'static,
    T: 'static,
{
    let task_ctx = ctx.clone();
    let label = format!("tap {}", tap.name());
    ctx.clone().spawn(name, async move {
        loop {
            let ev = task_ctx.labeled(label.clone(), tap.recv()).await;
            task_ctx.mark_progress();
            if let Some(item) = map(ev) {
                analysis.write(&item);
            }
        }
    });
}

// ---------- delay / stall patterns ----------

/// Per-item delay in cycles, sampled once per accepted item.
/// Shared by the reactive responder (ready delay before a request
/// is accepted) and the backpressure sink (stall before an item is
/// accepted): one pattern vocabulary for both sides of a
/// ready/valid channel. Random variants draw from the caller's
/// [`Rng`] stream, so a seed replays the same delays.
///
/// Construct via the named constructors; they validate their
/// arguments (empty pattern, empty range, zero total weight panic
/// with a named message, like the rest of the testbench layer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DelayPattern {
    /// The same delay before every item. `Fixed(0)` never stalls.
    Fixed(u64),
    /// Delays cycled in order, wrapping. The index advances once
    /// per sampled item, whether or not the delay is zero.
    Pattern { delays: Vec<u64>, idx: usize },
    /// Uniform random delay in `[lo, hi]` cycles, inclusive.
    Range { lo: u64, hi: u64 },
    /// Weighted distribution over delays: `(weight, delay)` pairs,
    /// chosen with probability proportional to weight (SV `dist`
    /// `:=` semantics, via [`Rng::dist`]). Zero-weight delays are
    /// never chosen.
    Weighted(Vec<(u64, u64)>),
}

/// Stall-pattern spelling of [`DelayPattern`] for sink call sites.
pub type StallPattern = DelayPattern;

impl DelayPattern {
    /// Never stall: every item is accepted immediately.
    pub fn none() -> DelayPattern {
        DelayPattern::Fixed(0)
    }

    /// Stall `cycles` before every item.
    pub fn fixed(cycles: u64) -> DelayPattern {
        DelayPattern::Fixed(cycles)
    }

    /// Cycle through `delays` in order. Panics if empty.
    pub fn pattern(delays: Vec<u64>) -> DelayPattern {
        assert!(!delays.is_empty(), "DelayPattern::pattern: empty delays");
        DelayPattern::Pattern { delays, idx: 0 }
    }

    /// Uniform random delay in `[lo, hi]` inclusive.
    /// Panics if `lo > hi`.
    pub fn range(lo: u64, hi: u64) -> DelayPattern {
        assert!(lo <= hi, "DelayPattern::range: empty range {lo}..={hi}");
        DelayPattern::Range { lo, hi }
    }

    /// Weighted delay distribution: `(weight, delay)` pairs.
    /// Panics if empty or the weights sum to zero.
    pub fn weighted(entries: Vec<(u64, u64)>) -> DelayPattern {
        assert!(!entries.is_empty(), "DelayPattern::weighted: empty entries");
        assert!(
            entries.iter().map(|(w, _)| *w).sum::<u64>() > 0,
            "DelayPattern::weighted: zero total weight"
        );
        DelayPattern::Weighted(entries)
    }

    /// Stall `stall` cycles before every `n`-th item (items
    /// `n, 2n, …`); all other items are accepted immediately.
    /// `every_n(1, k)` stalls before every item. Panics if
    /// `n == 0`.
    pub fn every_n(n: usize, stall: u64) -> DelayPattern {
        assert!(n > 0, "DelayPattern::every_n: n must be > 0");
        let mut delays = vec![0; n - 1];
        delays.push(stall);
        DelayPattern::pattern(delays)
    }

    /// Accept `accept` items back-to-back, then stall `stall`
    /// cycles before the next item, repeating: bursts of `accept`
    /// separated by `stall`-cycle gaps. Panics if `accept == 0`.
    pub fn burst(accept: usize, stall: u64) -> DelayPattern {
        assert!(accept > 0, "DelayPattern::burst: accept must be > 0");
        let mut delays = vec![0; accept];
        delays.push(stall);
        DelayPattern::pattern(delays)
    }

    /// Sample the delay for the next item, advancing pattern
    /// state / drawing from `rng` as needed.
    pub fn next_delay(&mut self, rng: &mut Rng) -> u64 {
        match self {
            DelayPattern::Fixed(cycles) => *cycles,
            DelayPattern::Pattern { delays, idx } => {
                let delay = delays[*idx % delays.len()];
                *idx = idx.wrapping_add(1);
                delay
            }
            DelayPattern::Range { lo, hi } => rng.range_u64(*lo, *hi),
            DelayPattern::Weighted(entries) => rng.dist(entries),
        }
    }
}

// ---------- reactive responder ----------

#[derive(Default)]
struct ResponderCounts {
    received: u64,
    responded: u64,
    ready_delay_cycles: u64,
    rdy_stall_cycles: u64,
}

/// Live counters for a spawned reactive responder. Cheap to clone;
/// every clone reads the same counters.
#[derive(Clone, Default)]
pub struct ResponderStats {
    counts: Rc<RefCell<ResponderCounts>>,
}

impl ResponderStats {
    /// Requests consumed from the request FIFO.
    pub fn received(&self) -> u64 {
        self.counts.borrow().received
    }

    /// Responses driven on the caller (ready/valid handshake done).
    pub fn responded(&self) -> u64 {
        self.counts.borrow().responded
    }

    /// Sum of sampled ready delays, in cycles.
    pub fn ready_delay_cycles(&self) -> u64 {
        self.counts.borrow().ready_delay_cycles
    }

    /// Cycles spent waiting for the response caller's `rdy`.
    pub fn rdy_stall_cycles(&self) -> u64 {
        self.counts.borrow().rdy_stall_cycles
    }
}

/// Reactive (slave) responder: wait for a request, hold ready low
/// for a sampled [`DelayPattern`] delay, consume the request,
/// compute the response with `respond`, then drive it ready/valid
/// style — wait for `caller.rdy()`, then `call` — exactly like
/// [`spawn_ready_valid_driver`] drives requests. Runs as an
/// interface task on `ext`, so response calls keep same-cycle
/// schedule-position semantics.
///
/// Requests arrive on a [`TlmFifo`]: a monitor (or the sequence
/// modelling the DUT side) puts each DUT request there. The delay
/// is sampled only once a request is present and elapses *before*
/// the request is consumed, so with a bounded FIFO the producer
/// feels real backpressure while ready is low (an unbounded FIFO
/// absorbs it). `respond` is `FnMut`, so the closure can carry
/// slave state (a memory array, a counter, …).
///
/// Like `Ctx::start_reactive_sequence`, the responder holds **no**
/// objection: it does not own test lifetime and is cancelled when
/// the phase ends. Pair it with a [`QuiescenceTracker`] counter
/// (increment where requests are issued, decrement where responses
/// are observed) or a sequence objection if the phase must wait
/// for responses to drain. Random delays draw from
/// `ctx.rng_scoped(name)`, so the master seed replays them.
pub fn spawn_reactive_responder<Req, Rsp, Ret>(
    ctx: &Ctx,
    name: &str,
    ext: ExternalId,
    requests: TlmFifo<Req>,
    caller: Caller<Rsp, Ret>,
    mut delay: DelayPattern,
    mut respond: impl FnMut(&Req) -> Rsp + 'static,
) -> ResponderStats
where
    Req: 'static,
    Rsp: 'static,
    Ret: 'static,
{
    let stats = ResponderStats::default();
    let task_stats = stats.clone();
    let task_ctx = ctx.clone();
    let mut rng = ctx.rng_scoped(name);
    ctx.spawn_interface(name, ext, async move {
        loop {
            // Wait for a request to be present; the ready delay
            // below then holds it unconsumed (ready low).
            while requests.is_empty() {
                task_ctx.next_cycle().await;
            }
            let wait = delay.next_delay(&mut rng);
            task_stats.counts.borrow_mut().ready_delay_cycles += wait;
            if wait > 0 {
                task_ctx.wait_cycles(wait).await;
            }
            // Single-consumer FIFO by contract; `None` means
            // another consumer took it during the delay — re-wait
            // rather than respond to a request we do not hold.
            let Some(req) = requests.try_get() else {
                continue;
            };
            task_stats.counts.borrow_mut().received += 1;
            task_ctx.mark_progress();
            let rsp = respond(&req);
            while !caller.rdy() {
                task_stats.counts.borrow_mut().rdy_stall_cycles += 1;
                task_ctx.next_cycle().await;
            }
            let _ret = caller.call(rsp);
            task_stats.counts.borrow_mut().responded += 1;
            task_ctx.mark_progress();
        }
    });
    stats
}

// ---------- backpressure sink ----------

#[derive(Default)]
struct SinkCounts {
    accepted: u64,
    stalled_items: u64,
    stall_cycles: u64,
}

/// Live counters for a spawned backpressure sink. Cheap to clone;
/// every clone reads the same counters.
#[derive(Clone, Default)]
pub struct SinkStats {
    counts: Rc<RefCell<SinkCounts>>,
}

impl SinkStats {
    /// Items accepted (handed to the `on_accept` callback).
    pub fn accepted(&self) -> u64 {
        self.counts.borrow().accepted
    }

    /// Items whose sampled stall was non-zero.
    pub fn stalled_items(&self) -> u64 {
        self.counts.borrow().stalled_items
    }

    /// Sum of sampled stalls, in cycles.
    pub fn stall_cycles(&self) -> u64 {
        self.counts.borrow().stall_cycles
    }
}

/// Backpressure sink: accept items from a [`TlmFifo`], stalling
/// before each accept per a [`StallPattern`] (`every_n`, `burst`,
/// `range`/`weighted` random via the seeded RNG, …), and hand each
/// accepted item to `on_accept` (record it, forward it to an
/// analysis port / scoreboard, decrement a quiescence counter, …).
///
/// The stall elapses *before* the item is consumed, so with a
/// bounded FIFO the producer blocks while the sink stalls — that
/// is the backpressure. With an unbounded FIFO the stall only
/// delays `on_accept`. Runs as a free task and, like a monitor,
/// holds **no** objection; pair it with a producer/sequence
/// objection or a [`QuiescenceTracker`] if the phase must wait
/// for the sink to drain. Random stalls draw from `ctx.rng_scoped(name)`.
pub fn spawn_backpressure_sink<T>(
    ctx: &Ctx,
    name: &str,
    input: TlmFifo<T>,
    mut stall: StallPattern,
    mut on_accept: impl FnMut(&T) + 'static,
) -> SinkStats
where
    T: 'static,
{
    let stats = SinkStats::default();
    let task_stats = stats.clone();
    let task_ctx = ctx.clone();
    let mut rng = ctx.rng_scoped(name);
    ctx.clone().spawn(name, async move {
        loop {
            while input.is_empty() {
                task_ctx.next_cycle().await;
            }
            let wait = stall.next_delay(&mut rng);
            {
                let mut counts = task_stats.counts.borrow_mut();
                counts.stall_cycles += wait;
                if wait > 0 {
                    counts.stalled_items += 1;
                }
            }
            if wait > 0 {
                task_ctx.wait_cycles(wait).await;
            }
            // Single-consumer FIFO by contract; see the responder.
            let Some(item) = input.try_get() else {
                continue;
            };
            on_accept(&item);
            task_stats.counts.borrow_mut().accepted += 1;
            task_ctx.mark_progress();
        }
    });
    stats
}

// ---------- quiescence ----------

struct TrackerInner {
    name: String,
    counters: RefCell<Vec<OutstandingCounter>>,
    ctx: RefCell<Option<Ctx>>,
    objection: RefCell<Option<ObjectionGuard>>,
}

/// One named outstanding-work counter registered with a
/// [`QuiescenceTracker`]. Cheap to clone; clones share the count.
/// Increment where work is issued, decrement where it completes.
#[derive(Clone)]
pub struct OutstandingCounter {
    name: String,
    count: Rc<Cell<i64>>,
    // Weak: the tracker owns its counters, so a strong back-pointer
    // would leak the whole tracker (and its objection) per test.
    tracker: Weak<TrackerInner>,
}

impl OutstandingCounter {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn get(&self) -> i64 {
        self.count.get()
    }

    pub fn inc(&self) {
        self.add(1);
    }

    /// Decrement by one. Panics on underflow: completing work that
    /// was never issued is a testbench bug and must be loud.
    pub fn dec(&self) {
        self.sub(1);
    }

    pub fn add(&self, n: i64) {
        assert!(n >= 0, "counter {}: add({n}) is negative", self.name);
        if n == 0 {
            return;
        }
        let tracker = self.tracker.upgrade();
        let before = tracker.as_ref().map(|t| t.total()).unwrap_or(0);
        self.count.set(self.count.get() + n);
        if let Some(tracker) = tracker {
            tracker.sync_objection(before);
        }
    }

    /// Subtract `n`. Panics if the count would go negative.
    pub fn sub(&self, n: i64) {
        assert!(n >= 0, "counter {}: sub({n}) is negative", self.name);
        assert!(
            self.count.get() >= n,
            "counter {}: decrement by {n} underflows outstanding {}",
            self.name,
            self.count.get()
        );
        if n == 0 {
            return;
        }
        let tracker = self.tracker.upgrade();
        let before = tracker.as_ref().map(|t| t.total()).unwrap_or(0);
        self.count.set(self.count.get() - n);
        if let Some(tracker) = tracker {
            tracker.sync_objection(before);
        }
    }
}

impl TrackerInner {
    fn total(&self) -> i64 {
        self.counters.borrow().iter().map(|c| c.count.get()).sum()
    }

    fn blockers(&self) -> Vec<(String, i64)> {
        self.counters
            .borrow()
            .iter()
            .filter(|c| c.count.get() != 0)
            .map(|c| (c.name.clone(), c.count.get()))
            .collect()
    }

    /// Keep the phase objection in step with the total: raise on
    /// the 0 → positive transition, drop (release) on return to
    /// zero. No-op until a `Ctx` is attached.
    fn sync_objection(&self, before: i64) {
        let after = self.total();
        if before == 0 && after > 0 {
            let ctx = self.ctx.borrow().clone();
            if let Some(ctx) = ctx {
                let guard =
                    ctx.raise_objection(&format!("quiescence {}: outstanding work", self.name));
                *self.objection.borrow_mut() = Some(guard);
            }
        } else if before > 0 && after == 0 {
            // Dropping the guard releases the objection; do it
            // outside the borrow so the drop cannot re-enter us.
            let guard = self.objection.borrow_mut().take();
            drop(guard);
        }
    }
}

/// Quiescence tracker: a set of named outstanding-work counters
/// plus the phase objection that keeps the phase alive while any
/// of them is non-zero.
///
/// Typical wiring: register one counter per agent/channel
/// (`tracker.counter("mem_rsp")`), increment where requests are
/// issued, decrement where responses are observed (a sink's
/// `on_accept`, a monitor, a scoreboard hook). While the total is
/// positive the tracker holds a `Ctx` objection, so the phase
/// cannot end with work outstanding; the objection is released
/// the moment the total returns to zero. [`Self::wait_quiescent`]
/// additionally lets a sequence block until drain, with a cycle
/// timeout that names the blocking counters.
///
/// Create the tracker anywhere, but [`Self::attach`] it (or use
/// [`Self::with_objection`]) from `run` / a runtime phase, not
/// from `build`: an objection is tagged with the phase in which
/// it is raised, and only holds that phase.
#[derive(Clone)]
pub struct QuiescenceTracker {
    inner: Rc<TrackerInner>,
}

impl QuiescenceTracker {
    /// A detached tracker: counters and `wait_quiescent` work, but
    /// no objection is held until [`Self::attach`] is called.
    pub fn new(name: &str) -> QuiescenceTracker {
        QuiescenceTracker {
            inner: Rc::new(TrackerInner {
                name: name.to_string(),
                counters: RefCell::new(Vec::new()),
                ctx: RefCell::new(None),
                objection: RefCell::new(None),
            }),
        }
    }

    /// A tracker already attached to `ctx`: the objection is
    /// raised/released as the outstanding total leaves/returns to
    /// zero. Call from `run` / a runtime phase (see type docs).
    pub fn with_objection(ctx: &Ctx, name: &str) -> QuiescenceTracker {
        let tracker = QuiescenceTracker::new(name);
        tracker.attach(ctx);
        tracker
    }

    /// Attach to `ctx` so the tracker holds a phase objection
    /// while outstanding work is non-zero. If work is already
    /// outstanding, the objection is raised immediately.
    /// Re-attaching replaces the context (e.g. after a phase jump
    /// re-enters `run`); any objection held under the old context
    /// is released first.
    pub fn attach(&self, ctx: &Ctx) {
        let old = self.inner.objection.borrow_mut().take();
        drop(old);
        *self.inner.ctx.borrow_mut() = Some(ctx.clone());
        if self.inner.total() > 0 {
            let guard =
                ctx.raise_objection(&format!("quiescence {}: outstanding work", self.inner.name));
            *self.inner.objection.borrow_mut() = Some(guard);
        }
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// Register (or fetch) the named counter. Registering the same
    /// name twice returns the same counter, so re-entering `run`
    /// after a phase jump reuses it instead of splitting the count.
    /// Hand the returned clone to whichever agent issues/completes
    /// that work.
    pub fn counter(&self, name: &str) -> OutstandingCounter {
        if let Some(existing) = self.inner.counters.borrow().iter().find(|c| c.name == name) {
            return existing.clone();
        }
        let counter = OutstandingCounter {
            name: name.to_string(),
            count: Rc::new(Cell::new(0)),
            tracker: Rc::downgrade(&self.inner),
        };
        self.inner.counters.borrow_mut().push(counter.clone());
        counter
    }

    /// Sum of all registered counters.
    pub fn total(&self) -> i64 {
        self.inner.total()
    }

    pub fn is_quiescent(&self) -> bool {
        self.total() == 0
    }

    /// Non-zero counters as `(name, outstanding)`, in registration
    /// order: who is blocking quiescence, and by how much.
    pub fn blockers(&self) -> Vec<(String, i64)> {
        self.inner.blockers()
    }

    /// One-line summary: `"quiescent"`, or `"mem_rsp=3, dma=1"`.
    pub fn summary(&self) -> String {
        let blockers = self.blockers();
        if blockers.is_empty() {
            "quiescent".to_string()
        } else {
            blockers
                .iter()
                .map(|(name, n)| format!("{name}={n}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    /// Block until every counter reaches zero. Returns the cycles
    /// waited. On timeout, returns a [`QuiescenceTimeout`] naming
    /// the counters still outstanding; the tracker (and its
    /// objection, if attached) is left untouched, so the caller
    /// decides whether to error, keep waiting, or force-drain.
    /// `timeout_cycles == 0` checks once without waiting.
    pub async fn wait_quiescent(
        &self,
        ctx: &Ctx,
        timeout_cycles: u64,
    ) -> Result<u64, QuiescenceTimeout> {
        let start = ctx.cycle();
        loop {
            if self.is_quiescent() {
                return Ok(ctx.cycle() - start);
            }
            if ctx.cycle() - start >= timeout_cycles {
                return Err(QuiescenceTimeout {
                    tracker: self.inner.name.clone(),
                    timeout_cycles,
                    blockers: self.blockers(),
                });
            }
            ctx.labeled(
                format!("wait_quiescent {} ({})", self.inner.name, self.summary()),
                ctx.next_cycle(),
            )
            .await;
        }
    }

    /// [`Self::wait_quiescent`] that reports a timeout as a test
    /// error naming the blockers. Returns `true` iff quiescent.
    pub async fn wait_quiescent_or_error(&self, ctx: &Ctx, timeout_cycles: u64) -> bool {
        match self.wait_quiescent(ctx, timeout_cycles).await {
            Ok(_) => true,
            Err(timeout) => {
                ctx.error(timeout.to_string());
                false
            }
        }
    }
}

/// [`QuiescenceTracker::wait_quiescent`] timed out; `blockers`
/// names every counter still outstanding at the deadline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuiescenceTimeout {
    pub tracker: String,
    pub timeout_cycles: u64,
    pub blockers: Vec<(String, i64)>,
}

impl fmt::Display for QuiescenceTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let blockers = self
            .blockers
            .iter()
            .map(|(name, n)| format!("{name}={n}"))
            .collect::<Vec<_>>()
            .join(", ");
        write!(
            f,
            "quiescence {}: not quiescent after {} cycles; blockers: {}",
            self.tracker, self.timeout_cycles, blockers
        )
    }
}

impl std::error::Error for QuiescenceTimeout {}

// ---------- capped sink (truncation monitor) ----------

/// What a [`CappedSink`] does when an item arrives at capacity.
/// Every policy counts the overflow; none truncates silently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverflowPolicy {
    /// Drop the new item and report a named error at first
    /// overflow (default): a capped collection in a checker is
    /// almost always a bound the test author expected to hold.
    Error,
    /// Drop the new item, count it, warn in `check`.
    DropNewest,
    /// Evict the oldest item, count it, warn in `check`
    /// (ring-buffer semantics, still never silent).
    DropOldest,
}

struct CappedInner<T> {
    items: std::collections::VecDeque<T>,
    seen: u64,
    dropped: u64,
    reported: bool,
    ctx: Option<Ctx>,
}

/// A capacity-capped collection sink with a truncation monitor:
/// the `if vec.len() < cap { vec.push(x) }` checker pattern,
/// except overflow is named and counted instead of silently
/// dropping the tail of the evidence. Cheap to clone; clones
/// share the collection, so a monitor closure can push while
/// the env checks.
///
/// Bind a [`Ctx`] (`bind_ctx`, or [`spawn_capped_sink`]) to get
/// the named error at the moment of first overflow under
/// [`OverflowPolicy::Error`]; without one, `check(ctx)` reports
/// it at end of test. Either way the report names the sink, the
/// cap, and how many items were dropped.
pub struct CappedSink<T> {
    name: String,
    cap: usize,
    policy: OverflowPolicy,
    inner: Rc<RefCell<CappedInner<T>>>,
}

impl<T> Clone for CappedSink<T> {
    fn clone(&self) -> Self {
        CappedSink {
            name: self.name.clone(),
            cap: self.cap,
            policy: self.policy,
            inner: self.inner.clone(),
        }
    }
}

impl<T> CappedSink<T> {
    /// Cap must be > 0; policy defaults to
    /// [`OverflowPolicy::Error`].
    pub fn new(name: &str, cap: usize) -> CappedSink<T> {
        assert!(cap > 0, "CappedSink({name}): cap must be > 0");
        CappedSink {
            name: name.to_string(),
            cap,
            policy: OverflowPolicy::Error,
            inner: Rc::new(RefCell::new(CappedInner {
                items: std::collections::VecDeque::new(),
                seen: 0,
                dropped: 0,
                reported: false,
                ctx: None,
            })),
        }
    }

    pub fn with_policy(mut self, policy: OverflowPolicy) -> CappedSink<T> {
        self.policy = policy;
        self
    }

    /// Bind the reporting context (usually the owning env's
    /// `ctx` in `build`/`run`): first overflow under
    /// `OverflowPolicy::Error` errors immediately, named with
    /// the component path. Overflow that already happened
    /// before binding is reported on bind.
    pub fn bind_ctx(&self, ctx: &Ctx) {
        let mut inner = self.inner.borrow_mut();
        inner.ctx = Some(ctx.clone());
        if inner.dropped > 0 && !inner.reported && self.policy == OverflowPolicy::Error {
            inner.reported = true;
            let (seen, dropped) = (inner.seen, inner.dropped);
            drop(inner);
            ctx.error(format!(
                "capped sink {} overflow: cap {} exceeded ({} seen, {} dropped)",
                self.name, self.cap, seen, dropped
            ));
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn len(&self) -> usize {
        self.inner.borrow().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_full(&self) -> bool {
        self.len() >= self.cap
    }

    /// Items offered, accepted or not.
    pub fn seen(&self) -> u64 {
        self.inner.borrow().seen
    }

    /// Items lost to the cap (dropped new or evicted old).
    pub fn dropped(&self) -> u64 {
        self.inner.borrow().dropped
    }

    pub fn overflowed(&self) -> bool {
        self.dropped() > 0
    }

    /// Push one item. Returns `false` iff the item itself was
    /// dropped (`Error`/`DropNewest` at capacity); `DropOldest`
    /// accepts and evicts. Overflow is always counted and,
    /// under `Error` with a bound ctx, named at first overflow.
    pub fn push(&self, item: T) -> bool {
        let (accepted, first_overflow, seen, dropped, ctx) = {
            let mut inner = self.inner.borrow_mut();
            inner.seen += 1;
            if inner.items.len() < self.cap {
                inner.items.push_back(item);
                return true;
            }
            inner.dropped += 1;
            let accepted = match self.policy {
                OverflowPolicy::DropOldest => {
                    inner.items.pop_front();
                    inner.items.push_back(item);
                    true
                }
                OverflowPolicy::Error | OverflowPolicy::DropNewest => false,
            };
            let first = !inner.reported;
            if first && self.policy == OverflowPolicy::Error && inner.ctx.is_some() {
                inner.reported = true;
            }
            (accepted, first, inner.seen, inner.dropped, inner.ctx.clone())
        };
        if first_overflow && self.policy == OverflowPolicy::Error {
            if let Some(ctx) = ctx {
                ctx.error(format!(
                    "capped sink {} overflow: cap {} exceeded at item #{seen} ({dropped} dropped)",
                    self.name, self.cap
                ));
            }
        }
        accepted
    }

    /// Subscribe to an analysis port: every written item is
    /// pushed (overflow monitored as above).
    pub fn attach(&self, port: &AnalysisPort<T>)
    where
        T: Clone + 'static,
    {
        let sink = self.clone();
        port.subscribe(move |item| {
            sink.push(item.clone());
        });
    }

    /// Snapshot of retained items, oldest first.
    pub fn items(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.inner.borrow().items.iter().cloned().collect()
    }

    /// Take retained items out (counters keep running).
    pub fn drain(&self) -> Vec<T> {
        self.inner.borrow_mut().items.drain(..).collect()
    }

    /// End-of-test truncation check, for env `check`: named
    /// error under `Error` if not already reported, named
    /// warning under drop policies. Silent only if nothing was
    /// ever dropped.
    pub fn check(&self, ctx: &Ctx) {
        let (seen, dropped, reported) = {
            let inner = self.inner.borrow();
            (inner.seen, inner.dropped, inner.reported)
        };
        if dropped == 0 {
            ctx.info(format!(
                "capped sink {}: {seen} seen, cap {} not reached",
                self.name, self.cap
            ));
            return;
        }
        let msg = format!(
            "capped sink {} truncated: cap {}, {seen} seen, {dropped} dropped",
            self.name, self.cap
        );
        match self.policy {
            OverflowPolicy::Error => {
                if reported {
                    ctx.info(msg);
                } else {
                    ctx.error(msg);
                }
            }
            OverflowPolicy::DropNewest | OverflowPolicy::DropOldest => ctx.warning(msg),
        }
    }
}

/// Backpressure sink into a [`CappedSink`]: stall before accept
/// per `stall`, retain up to `cap`, overflow named/counted —
/// the capped variant of [`spawn_backpressure_sink`] for
/// collectors whose bound is part of the check.
pub fn spawn_capped_sink<T>(
    ctx: &Ctx,
    name: &str,
    input: TlmFifo<T>,
    stall: StallPattern,
    cap: usize,
) -> (SinkStats, CappedSink<T>)
where
    T: Clone + 'static,
{
    let sink = CappedSink::new(name, cap);
    sink.bind_ctx(ctx);
    let push_sink = sink.clone();
    let stats = spawn_backpressure_sink(ctx, name, input, stall, move |item| {
        push_sink.push(item.clone());
    });
    (stats, sink)
}
