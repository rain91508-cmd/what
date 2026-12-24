//! TLM and sequences (MVP spec §5): analysis ports, TLM FIFOs,
//! sequencer/sequence/driver rendezvous. FIFO arbitration only;
//! priority/grab/lock and sequence libraries are P1.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use crate::executor::{note_progress, Ctx};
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

struct SequencerInner<Req, Rsp> {
    items: VecDeque<QueuedItem<Req>>,
    responses: VecDeque<(u64, Rsp)>,
    next_id: u64,
    next_owner: u64,
    outstanding: Option<u64>,
    /// Sequence owner currently holding grab/lock, if any. While
    /// held, only that owner's items are pulled.
    holder: Option<u64>,
    arb_queue: VecDeque<(u64, ArbKind)>,
}

/// Sequencer: sequences push items, the driver pulls them through
/// a [`SeqItemPort`]. Arbitration: highest priority first, FIFO
/// within a priority; a grab/lock holder's items are pulled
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
                holder: None,
                arb_queue: VecDeque::new(),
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

    fn next_owner(&self) -> u64 {
        let mut inner = self.inner.borrow_mut();
        let owner = inner.next_owner;
        inner.next_owner += 1;
        owner
    }

    fn push_item(&self, owner: u64, priority: i32, req: Req) -> u64 {
        let mut inner = self.inner.borrow_mut();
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
        // Highest priority first, FIFO within priority; a
        // grab/lock holder's items exclusively.
        let holder = inner.holder;
        let mut best: Option<usize> = None;
        for (idx, item) in inner.items.iter().enumerate() {
            if let Some(h) = holder {
                if item.owner != h {
                    continue;
                }
            }
            match best {
                None => best = Some(idx),
                Some(b) if item.priority > inner.items[b].priority => best = Some(idx),
                _ => {}
            }
        }
        match best.and_then(|idx| inner.items.remove(idx)) {
            Some(item) => {
                inner.outstanding = Some(item.id);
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
}

impl<Req, Rsp> SeqCtx<Req, Rsp> {
    /// Submit an item; returns its id. Non-blocking: the item is
    /// queued for the driver (late generation is the sequence's
    /// choice — generate just before calling this).
    pub fn finish_item(&mut self, req: Req) -> u64 {
        self.ctx.mark_progress();
        self.sequencer.push_item(self.owner, self.priority, req)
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
        }
    }

    /// Wait for the driver's response to item `id`.
    pub fn get_response(&self, id: u64) -> GetResponse<Req, Rsp> {
        GetResponse {
            seq: self.sequencer.clone(),
            id,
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
        }
    }

    pub fn sequencer(&self) -> &Sequencer<Req, Rsp> {
        &self.sequencer
    }
}

pub struct GetResponse<Req, Rsp> {
    seq: Sequencer<Req, Rsp>,
    id: u64,
}

impl<Req, Rsp> Future for GetResponse<Req, Rsp> {
    type Output = Rsp;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Rsp> {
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
}

impl<Req, Rsp> Future for ArbFuture<Req, Rsp> {
    type Output = ArbGuard<Req, Rsp>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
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

impl Ctx {
    /// Start a sequence on a sequencer as a free task holding an
    /// objection until it completes. The sequence's RNG stream is
    /// forked from the master seed by task name.
    pub fn start_sequence<Req: 'static, Rsp: 'static>(
        &self,
        name: &str,
        seq: impl Sequence<Req, Rsp> + 'static,
        sequencer: Sequencer<Req, Rsp>,
    ) {
        let ctx = self.clone();
        let rng = self.rng(name);
        let owner = sequencer.next_owner();
        let seq_ctx = SeqCtx {
            ctx: ctx.clone(),
            sequencer,
            rng,
            owner,
            priority: 0,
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
        let rng = self.rng(name);
        let owner = sequencer.next_owner();
        let seq_ctx = SeqCtx {
            ctx: self.clone(),
            sequencer,
            rng,
            owner,
            priority: 0,
        };
        let body = Box::new(seq).body(seq_ctx);
        self.spawn(name, async move {
            body.await;
        });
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
