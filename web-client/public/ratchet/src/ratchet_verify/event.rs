//! Synchronization primitives: named event (uvm_event) and
//! barrier (uvm_barrier). Poll-based like every other await here:
//! waiters wake on the next executor pass after the trigger.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use crate::executor::note_progress;

/// Level-triggered event: `wait()` completes immediately once set,
/// until `reset()`.
#[derive(Clone)]
pub struct Event {
    inner: Rc<RefCell<EventInner>>,
}

struct EventInner {
    name: String,
    set: bool,
    triggers: u64,
}

impl Event {
    pub fn new(name: &str) -> Event {
        Event {
            inner: Rc::new(RefCell::new(EventInner {
                name: name.to_string(),
                set: false,
                triggers: 0,
            })),
        }
    }

    pub fn name(&self) -> String {
        self.inner.borrow().name.clone()
    }

    pub fn trigger(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.set = true;
        inner.triggers += 1;
        note_progress();
    }

    pub fn reset(&self) {
        self.inner.borrow_mut().set = false;
    }

    pub fn is_set(&self) -> bool {
        self.inner.borrow().set
    }

    pub fn triggers(&self) -> u64 {
        self.inner.borrow().triggers
    }

    pub fn wait(&self) -> EventWait {
        EventWait {
            event: self.clone(),
        }
    }
}

pub struct EventWait {
    event: Event,
}

impl Future for EventWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if self.event.is_set() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

/// Barrier: `wait()` blocks until `parties` waiters have arrived,
/// then all proceed and the barrier re-arms for the next round.
#[derive(Clone)]
pub struct Barrier {
    inner: Rc<RefCell<BarrierInner>>,
}

struct BarrierInner {
    name: String,
    parties: usize,
    arrived: usize,
    generation: u64,
}

impl Barrier {
    pub fn new(name: &str, parties: usize) -> Barrier {
        assert!(parties > 0, "barrier {name}: parties must be > 0");
        Barrier {
            inner: Rc::new(RefCell::new(BarrierInner {
                name: name.to_string(),
                parties,
                arrived: 0,
                generation: 0,
            })),
        }
    }

    pub fn name(&self) -> String {
        self.inner.borrow().name.clone()
    }

    pub fn wait(&self) -> BarrierWait {
        BarrierWait {
            barrier: self.clone(),
            generation: None,
        }
    }
}

pub struct BarrierWait {
    barrier: Barrier,
    generation: Option<u64>,
}

impl Future for BarrierWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        let mut inner = this.barrier.inner.borrow_mut();
        match this.generation {
            None => {
                this.generation = Some(inner.generation);
                inner.arrived += 1;
                note_progress();
                if inner.arrived >= inner.parties {
                    inner.arrived = 0;
                    inner.generation += 1;
                    return Poll::Ready(());
                }
                Poll::Pending
            }
            Some(gen) => {
                if inner.generation > gen {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }
        }
    }
}
