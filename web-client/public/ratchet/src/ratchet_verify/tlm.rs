//! TLM and sequences (MVP spec §5): analysis ports, TLM FIFOs,
//! sequencer/sequence/driver rendezvous. Arbitration: priority
//! (default) or weighted-random among requesting sequences;
//! grab/lock exclusivity on top of either. Sequences started via
//! `Ctx::start_sequence_killable` / `start_sequence_with` return
//! a [`SeqHandle`] supporting cooperative kill. `Ctx::send_one`
//! sends a single item on any sequencer from any task and awaits
//! its response, without a one-item sub-sequence.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use crate::executor::{note_progress, Ctx, ObjectionGuard};
use crate::stimulus::Rng;

// ---------- analysis port ----------

pub trait Subscriber<T> {
    fn write(&mut self, item: &T);
}

/// Broadcast port: `write(&item)` calls every subscriber in
/// registration order, synchronously. A subscriber that needs to
/// block buffers into its own [`TlmFifo`] — analysis writes never
/// suspend the writer.
type SubscriberFn<T> = Rc<dyn Fn(&T)>;

pub struct AnalysisPort<T> {
    subs: Rc<RefCell<Vec<SubscriberFn<T>>>>,
}

impl<T> Clone for AnalysisPort<T> {
    fn clone(&self) -> Self {
        AnalysisPort {
            subs: self.subs.clone(),
        }
    }
}

impl<T> Default for AnalysisPort<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> AnalysisPort<T> {
    pub fn new() -> Self {
        AnalysisPort {
            subs: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn subscribe(&self, f: impl Fn(&T) + 'static) {
        self.subs.borrow_mut().push(Rc::new(f));
    }

    pub fn subscribe_subscriber<S: Subscriber<T> + 'static>(&self, sub: Rc<RefCell<S>>) {
        self.subscribe(move |item| sub.borrow_mut().write(item));
    }

    pub fn write(&self, item: &T) {
        note_progress();
        let subs = self.subs.borrow().clone();
        for s in subs {
            s(item);
        }
    }

    pub fn subscriber_count(&self) -> usize {
        self.subs.borrow().len()
    }
}

// ---------- TLM FIFO ----------

struct FifoInner<T> {
    queue: VecDeque<T>,
    capacity: Option<usize>,
}

/// Bounded or unbounded FIFO with async put/get.
pub struct TlmFifo<T> {
    inner: Rc<RefCell<FifoInner<T>>>,
    name: String,
}

impl<T> Clone for TlmFifo<T> {
    fn clone(&self) -> Self {
        TlmFifo {
            inner: self.inner.clone(),
            name: self.name.clone(),
        }
    }
}

impl<T> TlmFifo<T> {
    pub fn new(name: &str) -> Self {
        TlmFifo {
            inner: Rc::new(RefCell::new(FifoInner {
                queue: VecDeque::new(),
                capacity: None,
            })),
            name: name.to_string(),
        }
    }

    pub fn bounded(name: &str, capacity: usize) -> Self {
        assert!(capacity > 0, "TlmFifo::bounded capacity 0");
        TlmFifo {
            inner: Rc::new(RefCell::new(FifoInner {
                queue: VecDeque::new(),
                capacity: Some(capacity),
            })),
            name: name.to_string(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn len(&self) -> usize {
        self.inner.borrow().queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_full(&self) -> bool {
        let inner = self.inner.borrow();
        inner
            .capacity
            .map(|c| inner.queue.len() >= c)
            .unwrap_or(false)
    }

    /// Non-blocking put; returns the item back if full.
    pub fn try_put(&self, item: T) -> Result<(), T> {
        let mut inner = self.inner.borrow_mut();
        if inner
            .capacity
            .map(|c| inner.queue.len() >= c)
            .unwrap_or(false)
        {
            Err(item)
        } else {
            inner.queue.push_back(item);
            note_progress();
            Ok(())
        }
    }

    pub fn try_get(&self) -> Option<T> {
        self.inner.borrow_mut().queue.pop_front()
    }

    pub fn peek(&self) -> Option<T>
    where
        T: Clone,
    {
        self.inner.borrow().queue.front().cloned()
    }

    pub fn put(&self, item: T) -> FifoPut<T> {
        FifoPut {
            fifo: self.clone(),
            item: Some(item),
        }
    }

    pub fn get(&self) -> FifoGet<T> {
        FifoGet { fifo: self.clone() }
    }
}

pub struct FifoPut<T> {
    fifo: TlmFifo<T>,
    item: Option<T>,
}

impl<T> Future for FifoPut<T> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        // SAFETY: item is taken/replaced in place, never moved out
        // while pinned in a way that invalidates the future.
        let this = unsafe { self.get_unchecked_mut() };
        let item = this.item.take().expect("FifoPut polled after completion");
        match this.fifo.try_put(item) {
            Ok(()) => Poll::Ready(()),
            Err(item) => {
                this.item = Some(item);
                Poll::Pending
            }
        }
    }
}

pub struct FifoGet<T> {
    fifo: TlmFifo<T>,
}

impl<T> Future for FifoGet<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<T> {
        match self.fifo.try_get() {
            Some(v) => Poll::Ready(v),
            None => Poll::Pending,
        }
    }
}

// ---------- sequencer / sequence ----------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArbKind {
    Grab,
    Lock,
}

struct QueuedItem<Req> {
    id: u64,
    owner: u64,
    priority: i32,
    req: Req,
}

/// Sequencer arbitration mode for choosing among queued items
/// (grab/lock exclusivity applies on top of either mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeqArbMode {
    /// Highest priority first, FIFO within a priority (default;
    /// the original behaviour).
    Priority,
    /// Weighted-random among the *requesting sequences* (owners
    /// with queued items), weights per sequence (see
    /// [`SeqCtx::set_weight`], default 1); FIFO within the chosen
    /// sequence. Item priority is ignored in this mode. Draws come
    /// from the sequencer's own seeded [`Rng`], so a seed plus a
    /// queueing order reproduces the grant order exactly. A
    /// zero-weight sequence never wins contention against a
    /// positive-weight one, but is still granted when it is the
    /// only requester (otherwise it could only deadlock); if every
    /// requester has weight 0, grants fall back to FIFO.
    Weighted,
}

struct SequencerInner<Req, Rsp> {
    items: VecDeque<QueuedItem<Req>>,
    responses: VecDeque<(u64, Rsp)>,
    next_id: u64,
    next_owner: u64,
    outstanding: Option<u64>,
    /// Owner of the outstanding item, for kill cleanup.
    outstanding_owner: Option<u64>,
    /// Owners killed while their item was outstanding: the
    /// driver's `item_done` response for them is dropped instead
    /// of queued for a sequence that no longer exists.
    dead_owners: Vec<u64>,
    /// Sequence owner currently holding grab/lock, if any. While
    /// held, only that owner's items are pulled.
    holder: Option<u64>,
    arb_queue: VecDeque<(u64, ArbKind)>,
    arb_mode: SeqArbMode,
    arb_rng: Rng,
    /// Per-sequence arbitration weights by owner (default 1).
    weights: Vec<(u64, u64)>,
}

/// Sequencer: sequences push items, the driver pulls them through
/// a [`SeqItemPort`]. Arbitration: [`SeqArbMode::Priority`] by
/// default (highest priority first, FIFO within a priority) or
/// [`SeqArbMode::Weighted`]; a grab/lock holder's items are pulled
/// exclusively until it releases (UVM grab jumps queued lock
/// requests, lock grants in request order).
pub struct Sequencer<Req, Rsp = Req> {
    inner: Rc<RefCell<SequencerInner<Req, Rsp>>>,
    name: String,
}

impl<Req, Rsp> Clone for Sequencer<Req, Rsp> {
    fn clone(&self) -> Self {
        Sequencer {
            inner: self.inner.clone(),
            name: self.name.clone(),
        }
    }
}

impl<Req, Rsp> Sequencer<Req, Rsp> {
    pub fn new(name: &str) -> Self {
        Sequencer {
            inner: Rc::new(RefCell::new(SequencerInner {
                items: VecDeque::new(),
                responses: VecDeque::new(),
                next_id: 0,
                next_owner: 1,
                outstanding: None,
                outstanding_owner: None,
                dead_owners: Vec::new(),
                holder: None,
                arb_queue: VecDeque::new(),
                arb_mode: SeqArbMode::Priority,
                arb_rng: Rng::new(0),
                weights: Vec::new(),
            })),
            name: name.to_string(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn port(&self) -> SeqItemPort<Req, Rsp> {
        SeqItemPort { seq: self.clone() }
    }

    pub fn queued(&self) -> usize {
        self.inner.borrow().items.len()
    }

    pub fn arb_mode(&self) -> SeqArbMode {
        self.inner.borrow().arb_mode
    }

    /// Priority arbitration (the default): highest priority
    /// first, FIFO within a priority.
    pub fn set_arb_mode_priority(&self) {
        self.inner.borrow_mut().arb_mode = SeqArbMode::Priority;
    }

    /// Weighted arbitration with a fresh RNG stream seeded by
    /// `seed`: same seed + same queueing order ⇒ same grants.
    /// Re-seeding resets the stream.
    pub fn set_arb_mode_weighted(&self, seed: u64) {
        self.set_arb_mode_weighted_rng(Rng::new(seed));
    }

    /// Weighted arbitration drawing from `rng` (e.g. a fork of
    /// the test's master stream, `ctx.rng("seqr-arb")`).
    pub fn set_arb_mode_weighted_rng(&self, rng: Rng) {
        let mut inner = self.inner.borrow_mut();
        inner.arb_mode = SeqArbMode::Weighted;
        inner.arb_rng = rng;
    }

    /// Arbitration weight registered for sequence `owner`
    /// (1 if never set). See [`SeqCtx::set_weight`].
    pub fn weight_of(&self, owner: u64) -> u64 {
        self.inner
            .borrow()
            .weights
            .iter()
            .find(|(o, _)| *o == owner)
            .map(|(_, w)| *w)
            .unwrap_or(1)
    }

    fn set_owner_weight(&self, owner: u64, weight: u64) {
        let mut inner = self.inner.borrow_mut();
        match inner.weights.iter_mut().find(|(o, _)| *o == owner) {
            Some(entry) => entry.1 = weight,
            None => inner.weights.push((owner, weight)),
        }
    }

    /// Kill cleanup for `owner`: withdraw its queued (not yet
    /// granted) items, drop its queued grab/lock requests,
    /// release the grab/lock if it holds it, and forget its
    /// weight. An item already granted to the driver cannot be
    /// withdrawn; its eventual response is dropped in
    /// `item_done`. Returns how many queued items were withdrawn.
    fn kill_owner(&self, owner: u64) -> usize {
        let mut inner = self.inner.borrow_mut();
        let before = inner.items.len();
        inner.items.retain(|item| item.owner != owner);
        let withdrawn = before - inner.items.len();
        inner.arb_queue.retain(|(o, _)| *o != owner);
        if inner.holder == Some(owner) {
            inner.holder = None;
        }
        inner.weights.retain(|(o, _)| *o != owner);
        if inner.outstanding_owner == Some(owner) && !inner.dead_owners.contains(&owner) {
            inner.dead_owners.push(owner);
        }
        note_progress();
        withdrawn
    }

    /// Forget a finished sequence's weight registration — unless
    /// it still has queued items, whose grants must keep using
    /// its weight; `try_next_item` forgets it once the last
    /// queued item is granted. (A live sequence re-registers its
    /// weight on every `finish_item`, so forgetting is always
    /// safe for it.)
    fn forget_owner(&self, owner: u64) {
        let mut inner = self.inner.borrow_mut();
        if !inner.items.iter().any(|item| item.owner == owner) {
            inner.weights.retain(|(o, _)| *o != owner);
        }
    }

    fn next_owner(&self) -> u64 {
        let mut inner = self.inner.borrow_mut();
        let owner = inner.next_owner;
        inner.next_owner += 1;
        owner
    }

    fn push_item(&self, owner: u64, priority: i32, weight: u64, req: Req) -> u64 {
        let mut inner = self.inner.borrow_mut();
        // (Re-)register the submitting sequence's weight, so a
        // registration forgotten while its queue was empty (or
        // after a previous burst drained) comes back.
        match inner.weights.iter_mut().find(|(o, _)| *o == owner) {
            Some(entry) => entry.1 = weight,
            None => inner.weights.push((owner, weight)),
        }
        let id = inner.next_id;
        inner.next_id += 1;
        inner.items.push_back(QueuedItem {
            id,
            owner,
            priority,
            req,
        });
        note_progress();
        id
    }
}

/// One item handed to a driver.
#[derive(Debug)]
pub struct Item<Req> {
    pub id: u64,
    pub req: Req,
}

/// Driver side of a sequencer.
pub struct SeqItemPort<Req, Rsp = Req> {
    seq: Sequencer<Req, Rsp>,
}

impl<Req, Rsp> Clone for SeqItemPort<Req, Rsp> {
    fn clone(&self) -> Self {
        SeqItemPort {
            seq: self.seq.clone(),
        }
    }
}

impl<Req, Rsp> SeqItemPort<Req, Rsp> {
    /// Non-blocking pull. Errors if a previous item is still
    /// outstanding (pulled but `item_done` not called) — the UVM
    /// rule that keeps driver/sequence rendezvous honest.
    pub fn try_next_item(&self) -> Result<Option<Item<Req>>, String> {
        let mut inner = self.seq.inner.borrow_mut();
        if let Some(id) = inner.outstanding {
            return Err(format!(
                "sequencer {}: try_next_item with item {id} still outstanding \
                 (call item_done first)",
                self.seq.name
            ));
        }
        // A grab/lock holder's items exclusively; otherwise the
        // arbitration mode picks among the queued items.
        let holder = inner.holder;
        let eligible = |owner: u64| holder.map(|h| owner == h).unwrap_or(true);
        let best: Option<usize> = match inner.arb_mode {
            SeqArbMode::Priority => {
                // Highest priority first, FIFO within priority.
                let mut best: Option<usize> = None;
                for (idx, item) in inner.items.iter().enumerate() {
                    if !eligible(item.owner) {
                        continue;
                    }
                    match best {
                        None => best = Some(idx),
                        Some(b) if item.priority > inner.items[b].priority => best = Some(idx),
                        _ => {}
                    }
                }
                best
            }
            SeqArbMode::Weighted => {
                // Distinct requesting sequences, in first-queued
                // order (deterministic; no hash iteration).
                let mut owners: Vec<u64> = Vec::new();
                for item in inner.items.iter() {
                    if eligible(item.owner) && !owners.contains(&item.owner) {
                        owners.push(item.owner);
                    }
                }
                match owners.len() {
                    0 => None,
                    // No contention: grant without drawing, so
                    // uncontended grants do not advance the stream.
                    1 => inner.items.iter().position(|item| item.owner == owners[0]),
                    _ => {
                        let weights: Vec<(u64, u64)> = owners
                            .iter()
                            .map(|o| {
                                let w = inner
                                    .weights
                                    .iter()
                                    .find(|(wo, _)| wo == o)
                                    .map(|(_, w)| *w)
                                    .unwrap_or(1);
                                (w, *o)
                            })
                            .collect();
                        if weights.iter().map(|(w, _)| *w).sum::<u64>() == 0 {
                            // All zero: FIFO fallback (see SeqArbMode).
                            inner.items.iter().position(|item| eligible(item.owner))
                        } else {
                            let chosen = inner.arb_rng.dist(&weights);
                            inner.items.iter().position(|item| item.owner == chosen)
                        }
                    }
                }
            }
        };
        match best.and_then(|idx| inner.items.remove(idx)) {
            Some(item) => {
                inner.outstanding = Some(item.id);
                inner.outstanding_owner = Some(item.owner);
                if !inner.items.iter().any(|queued| queued.owner == item.owner) {
                    // Last queued item granted: forget the weight
                    // (a live sequence re-registers on its next
                    // finish_item; a finished one must not leak
                    // its registration).
                    inner.weights.retain(|(o, _)| *o != item.owner);
                }
                Ok(Some(Item {
                    id: item.id,
                    req: item.req,
                }))
            }
            None => Ok(None),
        }
    }

    /// Blocking pull: suspends until an item is queued.
    pub fn get_next_item(&self) -> GetNextItem<Req, Rsp> {
        GetNextItem { port: self.clone() }
    }

    pub fn item_done(&self, id: u64, rsp: Rsp) {
        let mut inner = self.seq.inner.borrow_mut();
        assert_eq!(
            inner.outstanding,
            Some(id),
            "sequencer {}: item_done({id}) but outstanding is {:?}",
            self.seq.name,
            inner.outstanding
        );
        inner.outstanding = None;
        let owner = inner.outstanding_owner.take();
        if let Some(owner) = owner {
            if let Some(pos) = inner.dead_owners.iter().position(|o| *o == owner) {
                // Sequence was killed with this item outstanding:
                // nobody will read the response; drop it.
                inner.dead_owners.remove(pos);
                note_progress();
                return;
            }
        }
        inner.responses.push_back((id, rsp));
        note_progress();
    }

    /// `item_done` with the request echoed as the response
    /// (common when `Rsp = Req`).
    pub fn item_done_echo(&self, item: &Item<Req>)
    where
        Req: Clone,
        Rsp: From<Req>,
    {
        self.item_done(item.id, Rsp::from(item.req.clone()));
    }
}

pub struct GetNextItem<Req, Rsp> {
    port: SeqItemPort<Req, Rsp>,
}

impl<Req, Rsp> Future for GetNextItem<Req, Rsp> {
    type Output = Item<Req>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Item<Req>> {
        match self.port.try_next_item() {
            Ok(Some(item)) => Poll::Ready(item),
            Ok(None) => Poll::Pending,
            Err(e) => panic!("{e}"),
        }
    }
}

/// Sequence-side context: item submission, responses, RNG stream,
/// reporting. A virtual sequence is a sequence holding several
/// sequencers and starting sub-sequences on each.
pub struct SeqCtx<Req, Rsp = Req> {
    pub ctx: Ctx,
    sequencer: Sequencer<Req, Rsp>,
    pub rng: Rng,
    owner: u64,
    priority: i32,
    weight: u64,
    state: Rc<RefCell<SeqState>>,
}

/// Lifecycle status of a sequence started with a [`SeqHandle`]
/// (sequences started without one run the same machinery, but
/// nobody can observe or kill them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeqStatus {
    Running,
    /// `kill()` was called; the body is dropped at its next poll
    /// (the next await point / item boundary the executor reaches,
    /// at most a cycle later while the test is running).
    KillRequested,
    /// Body dropped after a kill; objection and grab/lock
    /// released, queued items withdrawn.
    Killed,
    /// Body ran to completion.
    Completed,
}

impl SeqStatus {
    pub fn name(&self) -> &'static str {
        match self {
            SeqStatus::Running => "running",
            SeqStatus::KillRequested => "kill-requested",
            SeqStatus::Killed => "killed",
            SeqStatus::Completed => "completed",
        }
    }

    pub fn is_done(&self) -> bool {
        matches!(self, SeqStatus::Killed | SeqStatus::Completed)
    }
}

struct SeqState {
    status: SeqStatus,
}

impl SeqState {
    fn new() -> Rc<RefCell<SeqState>> {
        Rc::new(RefCell::new(SeqState {
            status: SeqStatus::Running,
        }))
    }
    fn kill_requested(state: &Rc<RefCell<SeqState>>) -> bool {
        matches!(
            state.borrow().status,
            SeqStatus::KillRequested | SeqStatus::Killed
        )
    }
}

/// Handle/token for a running sequence: observe its status, wait
/// for it to finish, or kill it. Cloneable; killing through any
/// clone kills the sequence (including inline sub-sequences,
/// which share the owner). Dropping the handle does *not* kill
/// the sequence.
pub struct SeqHandle<Req, Rsp = Req> {
    name: String,
    owner: u64,
    sequencer: Sequencer<Req, Rsp>,
    state: Rc<RefCell<SeqState>>,
}

impl<Req, Rsp> Clone for SeqHandle<Req, Rsp> {
    fn clone(&self) -> Self {
        SeqHandle {
            name: self.name.clone(),
            owner: self.owner,
            sequencer: self.sequencer.clone(),
            state: self.state.clone(),
        }
    }
}

impl<Req, Rsp> SeqHandle<Req, Rsp> {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Sequencer owner id of this sequence.
    pub fn owner(&self) -> u64 {
        self.owner
    }

    pub fn status(&self) -> SeqStatus {
        self.state.borrow().status
    }

    pub fn is_running(&self) -> bool {
        self.status() == SeqStatus::Running
    }

    /// Kill the sequence cooperatively. Synchronous part, done
    /// immediately: its queued (not yet granted) items are
    /// withdrawn, its queued grab/lock requests are dropped, a
    /// held grab/lock is released, and its arbitration weight is
    /// forgotten. The body itself is dropped at its next poll —
    /// the next await point / item boundary — which releases its
    /// objection; until then the status is
    /// [`SeqStatus::KillRequested`], then [`SeqStatus::Killed`].
    /// An item already granted to the driver cannot be withdrawn;
    /// the driver finishes it and its response is dropped.
    /// Returns `true` if this call requested the kill, `false`
    /// if the sequence was already done or already being killed.
    pub fn kill(&self) -> bool {
        {
            let mut state = self.state.borrow_mut();
            if state.status != SeqStatus::Running {
                return false;
            }
            state.status = SeqStatus::KillRequested;
        }
        self.sequencer.kill_owner(self.owner);
        note_progress();
        true
    }

    /// Suspend until the sequence completes or is killed;
    /// resolves to the final status.
    pub fn wait_done(&self) -> SeqDone {
        SeqDone {
            state: self.state.clone(),
        }
    }
}

/// Future returned by [`SeqHandle::wait_done`].
pub struct SeqDone {
    state: Rc<RefCell<SeqState>>,
}

impl Future for SeqDone {
    type Output = SeqStatus;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<SeqStatus> {
        let status = self.state.borrow().status;
        if status.is_done() {
            Poll::Ready(status)
        } else {
            Poll::Pending
        }
    }
}

/// Options for [`Ctx::start_sequence_with`].
#[derive(Clone, Copy, Debug)]
pub struct SeqOptions {
    /// Arbitration weight in [`SeqArbMode::Weighted`] mode.
    pub weight: u64,
    /// Hold an objection for the sequence's lifetime (the
    /// `start_sequence` behaviour). `false` is the reactive
    /// behaviour: the sequence does not own test lifetime.
    pub objection: bool,
}

impl Default for SeqOptions {
    fn default() -> Self {
        SeqOptions {
            weight: 1,
            objection: true,
        }
    }
}

impl SeqOptions {
    pub fn weighted(weight: u64) -> Self {
        SeqOptions {
            weight,
            ..Default::default()
        }
    }

    pub fn reactive() -> Self {
        SeqOptions {
            objection: false,
            ..Default::default()
        }
    }
}

impl<Req, Rsp> SeqCtx<Req, Rsp> {
    /// Submit an item; returns its id. Non-blocking: the item is
    /// queued for the driver (late generation is the sequence's
    /// choice — generate just before calling this). If the
    /// sequence has been killed (kill requested, body not yet
    /// dropped — e.g. it killed itself through a captured
    /// handle), the item is *not* queued and `u64::MAX` is
    /// returned as a sentinel id; the body is dropped at the
    /// next await point regardless.
    pub fn finish_item(&mut self, req: Req) -> u64 {
        if SeqState::kill_requested(&self.state) {
            return u64::MAX;
        }
        self.ctx.mark_progress();
        self.sequencer
            .push_item(self.owner, self.priority, self.weight, req)
    }

    /// Sequencer owner id of this sequence (shared with inline
    /// sub-sequences).
    pub fn owner(&self) -> u64 {
        self.owner
    }

    /// True once a kill has been requested for this sequence.
    /// Long synchronous stretches between await points can poll
    /// this at item boundaries to stop early; await points
    /// (`get_response`, `grab`/`lock`, cycle waits) are cut off
    /// by the kill machinery without cooperation.
    pub fn kill_requested(&self) -> bool {
        SeqState::kill_requested(&self.state)
    }

    pub fn status(&self) -> SeqStatus {
        self.state.borrow().status
    }

    /// Arbitration weight for this sequence in
    /// [`SeqArbMode::Weighted`] mode (default 1, registered with
    /// the sequencer immediately; owner-scoped, so an inline
    /// sub-sequence setting it affects the parent too).
    pub fn set_weight(&mut self, weight: u64) {
        self.weight = weight;
        self.sequencer.set_owner_weight(self.owner, weight);
    }

    pub fn weight(&self) -> u64 {
        self.weight
    }

    /// Priority for subsequently submitted items (higher pulled
    /// first, FIFO within a priority). Default 0.
    pub fn set_priority(&mut self, priority: i32) {
        self.priority = priority;
    }

    pub fn priority(&self) -> i32 {
        self.priority
    }

    /// Grab the sequencer: granted ahead of queued lock requests.
    /// While the guard lives, only this sequence's items are
    /// pulled. Dropping the guard releases.
    pub fn grab(&self) -> ArbFuture<Req, Rsp> {
        ArbFuture {
            seq: self.sequencer.clone(),
            owner: self.owner,
            kind: ArbKind::Grab,
            registered: false,
            state: self.state.clone(),
        }
    }

    /// Lock the sequencer: granted in request order among lock
    /// requests (grab requests jump ahead).
    pub fn lock(&self) -> ArbFuture<Req, Rsp> {
        ArbFuture {
            seq: self.sequencer.clone(),
            owner: self.owner,
            kind: ArbKind::Lock,
            registered: false,
            state: self.state.clone(),
        }
    }

    /// Wait for the driver's response to item `id`.
    pub fn get_response(&self, id: u64) -> GetResponse<Req, Rsp> {
        GetResponse {
            seq: self.sequencer.clone(),
            id,
            state: self.state.clone(),
        }
    }

    /// Child context for a sub-sequence: same sequencer, owner and
    /// priority, RNG stream forked by name.
    pub fn fork_ctx(&mut self, name: &str) -> SeqCtx<Req, Rsp> {
        SeqCtx {
            ctx: self.ctx.clone(),
            sequencer: self.sequencer.clone(),
            rng: self.rng.fork(name),
            owner: self.owner,
            priority: self.priority,
            weight: self.weight,
            state: self.state.clone(),
        }
    }

    pub fn sequencer(&self) -> &Sequencer<Req, Rsp> {
        &self.sequencer
    }

    /// Send one item on *another* sequencer and await its
    /// response (virtual-sequence cross-sequencer poke): no
    /// one-item sub-sequence, no poll loop. See [`Ctx::send_one`].
    /// The item arbitrates as its own owner on that sequencer, so
    /// grab/lock held there by another sequence delays it exactly
    /// as a sub-sequence's item would be delayed.
    pub fn send_one<Req2: 'static, Rsp2: 'static>(
        &self,
        sequencer: &Sequencer<Req2, Rsp2>,
        item: Req2,
    ) -> SendOne<Req2, Rsp2> {
        self.ctx.send_one(sequencer, item)
    }
}

pub struct GetResponse<Req, Rsp> {
    seq: Sequencer<Req, Rsp>,
    id: u64,
    state: Rc<RefCell<SeqState>>,
}

impl<Req, Rsp> Future for GetResponse<Req, Rsp> {
    type Output = Rsp;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Rsp> {
        // Killed: never resolve (no response can be fabricated);
        // the kill machinery drops the body at this await point.
        if SeqState::kill_requested(&self.state) {
            return Poll::Pending;
        }
        let mut inner = self.seq.inner.borrow_mut();
        if let Some(pos) = inner.responses.iter().position(|(id, _)| *id == self.id) {
            let (_, rsp) = inner.responses.remove(pos).expect("position checked");
            Poll::Ready(rsp)
        } else {
            Poll::Pending
        }
    }
}

/// Future returned by [`SeqCtx::grab`] / [`SeqCtx::lock`].
pub struct ArbFuture<Req, Rsp> {
    seq: Sequencer<Req, Rsp>,
    owner: u64,
    kind: ArbKind,
    registered: bool,
    state: Rc<RefCell<SeqState>>,
}

impl<Req, Rsp> Future for ArbFuture<Req, Rsp> {
    type Output = ArbGuard<Req, Rsp>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        // Killed: never register or grant; the body is dropped
        // at this await point. (kill() also purges any request
        // registered before the kill.)
        if SeqState::kill_requested(&this.state) {
            return Poll::Pending;
        }
        let mut inner = this.seq.inner.borrow_mut();
        if !this.registered {
            inner.arb_queue.push_back((this.owner, this.kind));
            this.registered = true;
            note_progress();
        }
        if inner.holder.is_some() {
            return Poll::Pending;
        }
        // Grant rule: first grab request wins; otherwise first
        // lock request. (UVM: grab jumps the lock queue.)
        let grant_idx = inner
            .arb_queue
            .iter()
            .position(|(_, k)| *k == ArbKind::Grab)
            .or_else(|| {
                if inner.arb_queue.is_empty() {
                    None
                } else {
                    Some(0)
                }
            });
        match grant_idx {
            Some(idx) if inner.arb_queue[idx].0 == this.owner => {
                inner.arb_queue.remove(idx);
                inner.holder = Some(this.owner);
                note_progress();
                Poll::Ready(ArbGuard {
                    seq: this.seq.clone(),
                    owner: this.owner,
                })
            }
            _ => Poll::Pending,
        }
    }
}

/// Grab/lock guard: dropping it releases the sequencer.
pub struct ArbGuard<Req, Rsp> {
    seq: Sequencer<Req, Rsp>,
    owner: u64,
}

impl<Req, Rsp> Drop for ArbGuard<Req, Rsp> {
    fn drop(&mut self) {
        let mut inner = self.seq.inner.borrow_mut();
        if inner.holder == Some(self.owner) {
            inner.holder = None;
            note_progress();
        }
    }
}

/// A sequence: not a component, no phases. `body` runs as a free
/// task holding an objection for its duration.
pub trait Sequence<Req, Rsp = Req> {
    fn body(self: Box<Self>, ctx: SeqCtx<Req, Rsp>) -> Pin<Box<dyn Future<Output = ()>>>;

    /// Run this sequence inline inside another sequence
    /// (sub-sequence composition; use `SeqCtx::fork_ctx`).
    fn body_boxed(self, ctx: SeqCtx<Req, Rsp>) -> Pin<Box<dyn Future<Output = ()>>>
    where
        Self: Sized,
    {
        Box::new(self).body(ctx)
    }
}

/// Closure-backed sequence, for small stimulus programs.
pub struct FnSequence<F> {
    f: F,
}

pub fn seq_fn<Req, Rsp, F, Fut>(f: F) -> FnSequence<F>
where
    F: FnOnce(SeqCtx<Req, Rsp>) -> Fut,
    Fut: Future<Output = ()> + 'static,
{
    FnSequence { f }
}

impl<Req, Rsp, F, Fut> Sequence<Req, Rsp> for FnSequence<F>
where
    F: FnOnce(SeqCtx<Req, Rsp>) -> Fut + 'static,
    Fut: Future<Output = ()> + 'static,
{
    fn body(self: Box<Self>, ctx: SeqCtx<Req, Rsp>) -> Pin<Box<dyn Future<Output = ()>>> {
        Box::pin((self.f)(ctx))
    }
}

/// Wrapper future for a handle-started sequence: owns the body,
/// its objection (if any), and the kill check. On kill the body
/// is dropped at the next poll — releasing any grab/lock guard it
/// holds and abandoning whatever await point it was parked on —
/// then sequencer cleanup runs again (idempotent) and the
/// objection drops. No executor support needed: the executor
/// polls free tasks every cycle, and `kill()` notes progress so
/// the body is re-polled in the same quiescence round.
struct KillableBody<Req, Rsp> {
    body: Option<Pin<Box<dyn Future<Output = ()>>>>,
    state: Rc<RefCell<SeqState>>,
    sequencer: Sequencer<Req, Rsp>,
    owner: u64,
    objection: Option<ObjectionGuard>,
}

impl<Req, Rsp> Future for KillableBody<Req, Rsp> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if SeqState::kill_requested(&this.state) {
            // Drop the body first (releases ArbGuard etc.), then
            // clean the sequencer, then the objection.
            this.body = None;
            this.sequencer.kill_owner(this.owner);
            this.state.borrow_mut().status = SeqStatus::Killed;
            this.objection = None;
            note_progress();
            return Poll::Ready(());
        }
        let body = this
            .body
            .as_mut()
            .expect("KillableBody polled after completion");
        match body.as_mut().poll(cx) {
            Poll::Ready(()) => {
                this.body = None;
                this.sequencer.forget_owner(this.owner);
                this.state.borrow_mut().status = SeqStatus::Completed;
                this.objection = None;
                note_progress();
                Poll::Ready(())
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Ctx {
    /// Start a sequence on a sequencer as a free task holding an
    /// objection until it completes. The sequence's RNG stream is
    /// path-scoped (`<ctx.path>/<name>`), so same-named sequences
    /// in different sub-envs draw independent stimulus.
    pub fn start_sequence<Req: 'static, Rsp: 'static>(
        &self,
        name: &str,
        seq: impl Sequence<Req, Rsp> + 'static,
        sequencer: Sequencer<Req, Rsp>,
    ) {
        let ctx = self.clone();
        let rng = self.rng_scoped(name);
        let owner = sequencer.next_owner();
        let seq_ctx = SeqCtx {
            ctx: ctx.clone(),
            sequencer,
            rng,
            owner,
            priority: 0,
            weight: 1,
            state: SeqState::new(),
        };
        let body = Box::new(seq).body(seq_ctx);
        self.spawn(name, async move {
            let _guard = ctx.raise_objection("sequence running");
            body.await;
        });
    }

    /// Start a reactive sequence (e.g. slave response
    /// sequence) without an objection: it does not own test
    /// lifetime and is cancelled at end of test.
    pub fn start_reactive_sequence<Req: 'static, Rsp: 'static>(
        &self,
        name: &str,
        seq: impl Sequence<Req, Rsp> + 'static,
        sequencer: Sequencer<Req, Rsp>,
    ) {
        let rng = self.rng_scoped(name);
        let owner = sequencer.next_owner();
        let seq_ctx = SeqCtx {
            ctx: self.clone(),
            sequencer,
            rng,
            owner,
            priority: 0,
            weight: 1,
            state: SeqState::new(),
        };
        let body = Box::new(seq).body(seq_ctx);
        self.spawn(name, async move {
            body.await;
        });
    }

    /// Start a sequence with options, returning its
    /// [`SeqHandle`] for status / `wait_done` / `kill`. With
    /// `options.objection` (the default) the objection is raised
    /// at start and released when the sequence completes *or is
    /// killed*, whichever comes first. `options.weight` is
    /// registered before the body first runs.
    pub fn start_sequence_with<Req: 'static, Rsp: 'static>(
        &self,
        name: &str,
        seq: impl Sequence<Req, Rsp> + 'static,
        sequencer: Sequencer<Req, Rsp>,
        options: SeqOptions,
    ) -> SeqHandle<Req, Rsp> {
        let rng = self.rng_scoped(name);
        let owner = sequencer.next_owner();
        sequencer.set_owner_weight(owner, options.weight);
        let state = SeqState::new();
        let seq_ctx = SeqCtx {
            ctx: self.clone(),
            sequencer: sequencer.clone(),
            rng,
            owner,
            priority: 0,
            weight: options.weight,
            state: state.clone(),
        };
        let body = Box::new(seq).body(seq_ctx);
        let objection = if options.objection {
            Some(self.raise_objection("sequence running"))
        } else {
            None
        };
        let handle = SeqHandle {
            name: name.to_string(),
            owner,
            sequencer: sequencer.clone(),
            state: state.clone(),
        };
        self.spawn(
            name,
            KillableBody {
                body: Some(body),
                state,
                sequencer,
                owner,
                objection,
            },
        );
        handle
    }

    /// [`Ctx::start_sequence`] plus a [`SeqHandle`]: the sequence
    /// can be killed mid-run (see [`SeqHandle::kill`]).
    pub fn start_sequence_killable<Req: 'static, Rsp: 'static>(
        &self,
        name: &str,
        seq: impl Sequence<Req, Rsp> + 'static,
        sequencer: Sequencer<Req, Rsp>,
    ) -> SeqHandle<Req, Rsp> {
        self.start_sequence_with(name, seq, sequencer, SeqOptions::default())
    }

    /// [`Ctx::start_reactive_sequence`] plus a [`SeqHandle`].
    /// Without an objection the test may end before a kill is
    /// delivered; the status then stays `KillRequested`.
    pub fn start_reactive_sequence_killable<Req: 'static, Rsp: 'static>(
        &self,
        name: &str,
        seq: impl Sequence<Req, Rsp> + 'static,
        sequencer: Sequencer<Req, Rsp>,
    ) -> SeqHandle<Req, Rsp> {
        self.start_sequence_with(name, seq, sequencer, SeqOptions::reactive())
    }
}

// ---------- send_one ----------

/// Options for [`Ctx::send_one_with`].
#[derive(Clone, Copy, Debug)]
pub struct SendOneOptions {
    /// Item priority (higher pulled first, FIFO within priority).
    pub priority: i32,
    /// Arbitration weight in [`SeqArbMode::Weighted`] mode.
    pub weight: u64,
    /// Hold an objection until the response arrives (default), so
    /// a bare task awaiting `send_one` owns test lifetime.
    /// `false` for reactive pokes that must not extend the test.
    pub objection: bool,
}

impl Default for SendOneOptions {
    fn default() -> Self {
        SendOneOptions {
            priority: 0,
            weight: 1,
            objection: true,
        }
    }
}

/// Future returned by [`Ctx::send_one`]: queues the item on first
/// poll (as its own sequencer owner, arbitrating against running
/// sequences), then suspends until the driver's `item_done`
/// response for it arrives. Dropping it before the response
/// withdraws the item if still queued; if already granted, the
/// driver finishes it and the response is dropped.
pub struct SendOne<Req, Rsp> {
    sequencer: Sequencer<Req, Rsp>,
    item: Option<Req>,
    owner: u64,
    id: Option<u64>,
    priority: i32,
    weight: u64,
    objection: Option<ObjectionGuard>,
    done: bool,
}

impl<Req, Rsp> Future for SendOne<Req, Rsp> {
    type Output = Rsp;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Rsp> {
        // SAFETY: fields are taken/replaced in place, never moved
        // out while pinned in a way that invalidates the future.
        let this = unsafe { self.get_unchecked_mut() };
        if let Some(item) = this.item.take() {
            this.id = Some(
                this.sequencer
                    .push_item(this.owner, this.priority, this.weight, item),
            );
        }
        let id = this.id.expect("item queued on first poll");
        let mut inner = this.sequencer.inner.borrow_mut();
        if let Some(pos) = inner.responses.iter().position(|(rid, _)| *rid == id) {
            let (_, rsp) = inner.responses.remove(pos).expect("position checked");
            this.done = true;
            this.objection = None;
            note_progress();
            Poll::Ready(rsp)
        } else {
            Poll::Pending
        }
    }
}

impl<Req, Rsp> Drop for SendOne<Req, Rsp> {
    fn drop(&mut self) {
        if !self.done && self.id.is_some() {
            // Withdraw if queued; if granted, kill_owner marks the
            // owner dead so the eventual response is dropped.
            self.sequencer.kill_owner(self.owner);
        }
    }
}

impl Ctx {
    /// Send one item on `sequencer` from any task (including
    /// inside a sequence body, via [`SeqCtx::send_one`]) while
    /// other sequences keep running, and await the driver's
    /// response: `let rsp = ctx.send_one(&seqr, item).await;`
    /// Holds an objection until the response arrives.
    pub fn send_one<Req: 'static, Rsp: 'static>(
        &self,
        sequencer: &Sequencer<Req, Rsp>,
        item: Req,
    ) -> SendOne<Req, Rsp> {
        self.send_one_with(sequencer, item, SendOneOptions::default())
    }

    /// [`Ctx::send_one`] with priority / weight / objection options.
    pub fn send_one_with<Req: 'static, Rsp: 'static>(
        &self,
        sequencer: &Sequencer<Req, Rsp>,
        item: Req,
        options: SendOneOptions,
    ) -> SendOne<Req, Rsp> {
        SendOne {
            sequencer: sequencer.clone(),
            item: Some(item),
            owner: sequencer.next_owner(),
            id: None,
            priority: options.priority,
            weight: options.weight,
            objection: if options.objection {
                Some(self.raise_objection("send_one awaiting response"))
            } else {
                None
            },
            done: false,
        }
    }
}

// ---------- blocking transport ----------

struct TransportInner<Req, Rsp> {
    request: Option<(u64, Req)>,
    response: Option<(u64, Rsp)>,
    next_id: u64,
    /// A request has been issued and its response not yet taken.
    /// Gates issuing so one transport is in flight at a time;
    /// without it, a second caller queues while the first handler
    /// runs and its (possibly instant) response can overwrite the
    /// first caller's response slot before that caller polls.
    in_flight: bool,
}

/// Blocking transport port (TLM1 `transport`): one request at a
/// time, caller suspends until the provider responds. For
/// register-style frontdoors and other request/response protocols
/// where a sequencer is overkill.
pub struct TransportPort<Req, Rsp> {
    inner: Rc<RefCell<TransportInner<Req, Rsp>>>,
    name: String,
}

impl<Req, Rsp> Clone for TransportPort<Req, Rsp> {
    fn clone(&self) -> Self {
        TransportPort {
            inner: self.inner.clone(),
            name: self.name.clone(),
        }
    }
}

impl<Req, Rsp> TransportPort<Req, Rsp> {
    pub fn new(name: &str) -> Self {
        TransportPort {
            inner: Rc::new(RefCell::new(TransportInner {
                request: None,
                response: None,
                next_id: 0,
                in_flight: false,
            })),
            name: name.to_string(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Issue a request and suspend until the provider responds.
    pub fn transport(&self, req: Req) -> TransportFuture<Req, Rsp> {
        TransportFuture {
            port: self.clone(),
            req: Some(req),
            id: None,
        }
    }
}

pub struct TransportFuture<Req, Rsp> {
    port: TransportPort<Req, Rsp>,
    req: Option<Req>,
    id: Option<u64>,
}

impl<Req, Rsp> Future for TransportFuture<Req, Rsp> {
    type Output = Rsp;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Rsp> {
        // SAFETY: fields are taken/replaced in place, never moved
        // out while pinned in a way that invalidates the future.
        let this = unsafe { self.get_unchecked_mut() };
        let mut inner = this.port.inner.borrow_mut();
        if let Some(id) = this.id {
            if let Some((rid, _)) = &inner.response {
                if *rid == id {
                    let (_, rsp) = inner.response.take().expect("response present");
                    inner.in_flight = false;
                    note_progress();
                    return Poll::Ready(rsp);
                }
            }
            return Poll::Pending;
        }
        if inner.in_flight {
            // Another transport in flight: wait our turn.
            return Poll::Pending;
        }
        inner.in_flight = true;
        let id = inner.next_id;
        inner.next_id += 1;
        inner.request = Some((id, this.req.take().expect("request present")));
        this.id = Some(id);
        note_progress();
        Poll::Pending
    }
}

/// Spawn the provider side of a transport port: repeatedly take a
/// request, run the async handler, deliver the response.
pub fn spawn_transport_provider<Req, Rsp, F, Fut>(
    ctx: &Ctx,
    name: &str,
    port: TransportPort<Req, Rsp>,
    mut handler: F,
) where
    Req: 'static,
    Rsp: 'static,
    F: FnMut(Req) -> Fut + 'static,
    Fut: Future<Output = Rsp> + 'static,
{
    let task_ctx = ctx.clone();
    ctx.clone().spawn(name, async move {
        loop {
            // Wait for a request.
            let (id, req) = loop {
                let taken = port.inner.borrow_mut().request.take();
                match taken {
                    Some(pair) => break pair,
                    None => task_ctx.next_cycle().await,
                }
            };
            task_ctx.mark_progress();
            let rsp = handler(req).await;
            port.inner.borrow_mut().response = Some((id, rsp));
            note_progress();
        }
    });
}
