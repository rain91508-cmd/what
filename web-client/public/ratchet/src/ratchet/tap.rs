//! Typed monitor taps on bound caller interfaces (ratchet-verify MVP
//! spec §9, grill G4).
//!
//! A tap records every completed call through a bound `Caller<A, R>`
//! — external or internal — as a `(cycle, args, ret)` event queued
//! for a [`TapReceiver`]. Recording only enqueues; delivery is the
//! receiver's business (the verification executor delivers
//! end-of-tick), so a tap cannot disturb scheduling, `rdy`, or
//! results. With no tap installed the call path is unchanged:
//! `Caller::call`/`try_call` check an empty tap list and proceed.
//!
//! Subscribe with [`crate::Sim::tap`]. Dropping the receiver
//! unsubscribes. Rebinding a tapped caller is a hard error (see
//! `bind`), never a silent retargeting of the event stream.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context, Poll, Waker};

use crate::CallerInner;

/// One completed interface call, as recorded by a tap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TapEvent<A, R> {
    /// Cycle in which the call fired (the tick being executed).
    pub cycle: u64,
    pub args: A,
    pub ret: R,
}

#[doc(hidden)]
pub struct TapQueue<A, R> {
    events: VecDeque<TapEvent<A, R>>,
    waker: Option<Waker>,
    high_water: usize,
    total: u64,
}

/// Recording half of a tap, installed by `Sim::tap` (where the
/// `A: Clone, R: Clone` bounds live): called with `&args` before the
/// transfer consumes them, returns a finisher called with `&ret`
/// after. Keeping the clones inside this closure is what lets
/// `Caller::call`/`try_call` stay bound-free, so non-`Clone`
/// argument types (e.g. `PendingBatch`, `Poison`) remain callable
/// untapped.
#[doc(hidden)]
pub type TapRecorder<A, R> = Rc<dyn Fn(&A) -> Box<dyn FnOnce(&R)>>;

impl<A, R> TapQueue<A, R> {
    pub(crate) fn new() -> Self {
        TapQueue {
            events: VecDeque::new(),
            waker: None,
            high_water: 0,
            total: 0,
        }
    }

    pub(crate) fn push(&mut self, ev: TapEvent<A, R>) {
        self.events.push_back(ev);
        self.total += 1;
        if self.events.len() > self.high_water {
            self.high_water = self.events.len();
        }
        if let Some(w) = self.waker.take() {
            w.wake();
        }
    }
}

/// Receiving end of a monitor tap. Dropping it unsubscribes: the
/// caller stops recording for this receiver.
pub struct TapReceiver<A, R> {
    name: String,
    queue: Rc<RefCell<TapQueue<A, R>>>,
    recorder: TapRecorder<A, R>,
    caller: Weak<RefCell<CallerInner<A, R>>>,
}

impl<A, R> TapReceiver<A, R> {
    pub(crate) fn new(
        name: String,
        queue: Rc<RefCell<TapQueue<A, R>>>,
        recorder: TapRecorder<A, R>,
        caller: Weak<RefCell<CallerInner<A, R>>>,
    ) -> Self {
        TapReceiver {
            name,
            queue,
            recorder,
            caller,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Next buffered event, if any. Never blocks.
    pub fn try_recv(&self) -> Option<TapEvent<A, R>> {
        self.queue.borrow_mut().events.pop_front()
    }

    /// All buffered events, in call order.
    pub fn drain(&self) -> Vec<TapEvent<A, R>> {
        self.queue.borrow_mut().events.drain(..).collect()
    }

    pub fn len(&self) -> usize {
        self.queue.borrow().events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Largest buffered-event count seen; a monitor that never
    /// drains is visible here.
    pub fn high_water(&self) -> usize {
        self.queue.borrow().high_water
    }

    /// Total events recorded since subscription.
    pub fn total(&self) -> u64 {
        self.queue.borrow().total
    }

    /// Poll for the next event, registering `cx`'s waker when empty.
    /// For executor integration (`ratchet-verify` monitor tasks).
    pub fn poll_recv(&self, cx: &mut Context<'_>) -> Poll<TapEvent<A, R>> {
        let mut q = self.queue.borrow_mut();
        if let Some(ev) = q.events.pop_front() {
            Poll::Ready(ev)
        } else {
            q.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }

    /// Future form of [`TapReceiver::poll_recv`].
    pub fn recv(&self) -> TapRecv<'_, A, R> {
        TapRecv { rx: self }
    }
}

impl<A, R> Drop for TapReceiver<A, R> {
    fn drop(&mut self) {
        if let Some(inner) = self.caller.upgrade() {
            // The caller cell may be borrowed if the receiver is
            // dropped from inside a call through that interface;
            // then leave the queue installed (it records into a
            // queue nobody reads) rather than panic in Drop.
            if let Ok(mut inner) = inner.try_borrow_mut() {
                inner.taps.retain(|q| !Rc::ptr_eq(q, &self.recorder));
                if inner.taps.is_empty() {
                    inner.raw.tap_ctx = 0;
                    inner.raw.tap_pre = 0;
                    inner.raw.tap_post = 0;
                }
            }
        }
    }
}

/// Future returned by [`TapReceiver::recv`].
pub struct TapRecv<'a, A, R> {
    rx: &'a TapReceiver<A, R>,
}

impl<A, R> Future for TapRecv<'_, A, R> {
    type Output = TapEvent<A, R>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.rx.poll_recv(cx)
    }
}
