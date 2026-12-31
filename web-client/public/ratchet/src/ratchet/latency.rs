//! Latency-annotated callees (spec §3 latency): a pure compute
//! function declared `#[latency(N, pipelined|multicycle)]` inside
//! `#[cl_impl]` becomes a ready/valid unit. Accept (`call` /
//! `try_call` through a [`LatencyCaller`]) evaluates the pure
//! function at the accept cycle and enqueues the result; the
//! result is `resp_valid` exactly `N` cycles later and held until
//! `resp()` consumes it. `pipelined` accepts one request per
//! cycle (in-order results, capacity `N + 1` including the held
//! response); `multicycle` is busy from accept until the response
//! is consumed. Advance happens at the tick boundary (end of
//! ONCE, serial, outside the schedule DAG — the probe-force
//! point), so latency is exact regardless of schedule position.

use crate::trace::{
    leaf_x, LatencyTraceMeta, TraceKind, TraceLeaf, TraceSignalDef,
};
use crate::{Caller, ClOpt, CompHandle, MethodRef, Summary, Vis};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Throughput class of a latency unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum LatencyKind {
    /// Accept every cycle; results in order.
    Pipelined,
    /// One request in flight; busy until response consumed.
    Multicycle,
}

impl LatencyKind {
    pub fn name(&self) -> &'static str {
        match self {
            LatencyKind::Pipelined => "pipelined",
            LatencyKind::Multicycle => "multicycle",
        }
    }
}

/// Declared latency contract of a `#[latency(..)]` method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct LatencyInfo {
    pub cycles: u32,
    pub kind: LatencyKind,
}

impl LatencyInfo {
    pub fn capacity(&self) -> usize {
        match self.kind {
            LatencyKind::Pipelined => self.cycles as usize + 1,
            LatencyKind::Multicycle => 1,
        }
    }
    /// Synthetic summary field naming this unit's queue state.
    pub fn state_field(method: &str) -> String {
        format!("__latency_{method}")
    }
}

/// One queued latency response (batch 10b raw state):
/// countdown at offset 0, payload at the repr(C)
/// offset `align_up(4, align_of::<R>())`, stride
/// `size_of::<LatencyEntry<R>>()`. Frontend-synthesized
/// advance/clear trampolines walk the ring with the
/// canonical stride baked in.
#[repr(C)]
pub struct LatencyEntry<R> {
    pub countdown: u32,
    pub payload: std::mem::MaybeUninit<R>,
}

/// Queue state of one latency unit instance. `countdown` is
/// cycles remaining until `resp_valid`; tick-boundary `advance`
/// decrements, so an accept in cycle `t` (countdown `N`) is
/// valid during cycle `t + N`.
///
/// Raw ring layout (batch 10b), replacing the VecDeque:
/// `info` at 0, `head` 8, `len` 16, `cap` 24, `entries`
/// 32 (a `cap`-entry `LatencyEntry<R>` allocation).
/// Compiled advance/clear trampolines read/write these
/// words directly; the typed methods below are the same
/// operations. Payloads are CL values (`Copy` in every
/// model); `clear`/drop still drop live payloads on the
/// typed path.
#[repr(C)]
pub struct LatencyState<R> {
    pub info: LatencyInfo,
    pub head: usize,
    pub len: usize,
    pub cap: usize,
    pub entries: *mut LatencyEntry<R>,
}

impl<R> LatencyState<R> {
    pub fn new(info: LatencyInfo) -> Self {
        assert!(info.cycles >= 1, "latency cycles must be >= 1");
        let cap = info.capacity();
        let mut v: Vec<LatencyEntry<R>> = Vec::with_capacity(cap);
        for _ in 0..cap {
            v.push(LatencyEntry {
                countdown: 0,
                payload: std::mem::MaybeUninit::uninit(),
            });
        }
        let entries = v.as_mut_ptr();
        std::mem::forget(v);
        LatencyState { info, head: 0, len: 0, cap, entries }
    }
    fn entry(&self, i: usize) -> &LatencyEntry<R> {
        // SAFETY: i < len <= cap; entries is the cap-entry
        // allocation from new().
        unsafe { &*self.entries.add((self.head + i) % self.cap) }
    }
    fn entry_mut(&mut self, i: usize) -> &mut LatencyEntry<R> {
        let idx = (self.head + i) % self.cap;
        // SAFETY: see entry().
        unsafe { &mut *self.entries.add(idx) }
    }
    pub fn rdy(&self) -> bool {
        self.len < self.info.capacity()
    }
    pub fn accept(&mut self, result: R) {
        assert!(
            self.rdy(),
            "CL hard error: latency accept with rdy() == false ({} unit, capacity {})",
            self.info.kind.name(),
            self.info.capacity()
        );
        let i = self.len;
        let cycles = self.info.cycles;
        let e = self.entry_mut(i);
        e.countdown = cycles;
        e.payload.write(result);
        self.len += 1;
    }
    pub fn resp_valid(&self) -> bool {
        self.len > 0 && self.entry(0).countdown == 0
    }
    /// Non-destructive view of the held response, if valid.
    pub fn resp_peek(&self) -> Option<&R> {
        if self.resp_valid() {
            // SAFETY: countdown 0 entry was written by accept.
            Some(unsafe { self.entry(0).payload.assume_init_ref() })
        } else {
            None
        }
    }
    pub fn resp(&mut self) -> R {
        assert!(
            self.resp_valid(),
            "CL hard error: latency resp() with resp_valid() == false"
        );
        // SAFETY: resp_valid means the head payload is live.
        let v = unsafe { self.entry(0).payload.assume_init_read() };
        self.head = (self.head + 1) % self.cap;
        self.len -= 1;
        v
    }
    pub fn try_resp(&mut self) -> Option<R> {
        if self.resp_valid() {
            Some(self.resp())
        } else {
            None
        }
    }
    pub fn advance(&mut self) {
        for i in 0..self.len {
            let e = self.entry_mut(i);
            e.countdown = e.countdown.saturating_sub(1);
        }
    }
    pub fn clear(&mut self) {
        for i in 0..self.len {
            // SAFETY: live entries hold initialized payloads.
            unsafe { self.entry_mut(i).payload.assume_init_drop() };
        }
        self.head = 0;
        self.len = 0;
    }
    pub fn in_flight(&self) -> usize {
        self.len
    }
}

impl<R> Drop for LatencyState<R> {
    fn drop(&mut self) {
        self.clear();
        // SAFETY: entries came from a cap-entry Vec in
        // new(); payloads are dropped above, entries are
        // plain countdown/MaybeUninit storage.
        unsafe {
            let _ = Vec::from_raw_parts(self.entries, self.cap, self.cap);
        }
    }
}

thread_local! {
    /// Per-instance latency state, keyed by (component address,
    /// method). Registration (`Sim::add`) creates the state and
    /// the tick-boundary advance/clear closures; generated
    /// `method_ref` / inherent accept/resp methods look it up.
    /// The component address is stable (Rc allocation) for the
    /// registered lifetime.
    static LATENCY_STATES: RefCell<HashMap<(usize, String), Rc<dyn std::any::Any>>> =
        RefCell::new(HashMap::new());
}

#[doc(hidden)]
pub fn latency_register<R: 'static>(
    comp_addr: usize,
    method: &str,
    state: Rc<RefCell<LatencyState<R>>>,
) {
    LATENCY_STATES.with(|m| {
        m.borrow_mut().insert(
            (comp_addr, method.to_string()),
            state as Rc<dyn std::any::Any>,
        );
    });
}

#[doc(hidden)]
pub fn latency_state<R: 'static>(comp_addr: usize, method: &str) -> Rc<RefCell<LatencyState<R>>> {
    let found = LATENCY_STATES.with(|m| m.borrow().get(&(comp_addr, method.to_string())).cloned());
    match found {
        Some(any) => any
            .downcast::<RefCell<LatencyState<R>>>()
            .unwrap_or_else(|_| {
                panic!("CL hard error: latency unit `{method}` state type mismatch")
            }),
        None => panic!(
            "CL hard error: latency unit `{method}` used before its component \
             was registered with Sim::add (no queue state exists)"
        ),
    }
}

/// Caller interface to a latency unit: `rdy`/`call`/`try_call`
/// accept, `resp_valid`/`resp` collect. Declared as a
/// `#[caller]` field; bound with [`bind_latency`].
///
/// Layout is the frontend canonical ABI layout: exactly the
/// inner `Caller<A, ()>` (binding handle + epoch, 16 bytes).
/// The response state and binding info live in the inner
/// caller's `CallerInner` (type-erased there, since the inner
/// caller does not name `R`), so clones share them exactly as
/// they share the binding.
#[repr(C)]
pub struct LatencyCaller<A, R> {
    #[doc(hidden)]
    pub inner: Caller<A, ()>,
    #[doc(hidden)]
    pub marker: std::marker::PhantomData<fn() -> R>,
}

impl<A, R> Clone for LatencyCaller<A, R> {
    fn clone(&self) -> Self {
        LatencyCaller {
            inner: self.inner.clone(),
            marker: std::marker::PhantomData,
        }
    }
}

impl<A, R> LatencyCaller<A, R> {
    pub fn unbound() -> Self
    where
        R: 'static,
    {
        let inner = Caller::unbound();
        {
            let mut ci = inner.inner.borrow_mut();
            ci.latency_resp_state = Some(
                Rc::new(RefCell::new(None::<Rc<RefCell<LatencyState<R>>>>))
                    as Rc<dyn std::any::Any>,
            );
            ci.latency_info = Some(Rc::new(RefCell::new(None)));
        }
        LatencyCaller {
            inner,
            marker: std::marker::PhantomData,
        }
    }
    pub fn is_bound(&self) -> bool {
        self.inner.is_bound()
    }
    pub fn info(&self) -> Option<LatencyInfo> {
        let cell = self.inner.inner.borrow().latency_info.clone()?;
        let info = *cell.borrow();
        info
    }
    /// Accept ready: pipelined = queue not full, multicycle = idle.
    pub fn rdy(&self) -> bool {
        self.inner.rdy()
    }
    /// Accept a request. Faults if `rdy()` is false.
    pub fn call(&self, args: A) {
        self.inner.call(args)
    }
    /// Atomic accept: `Some(())` iff accepted.
    pub fn try_call(&self, args: A) -> Option<()> {
        self.inner.try_call(args)
    }
    pub fn try_call_canon(&self, args: A) -> ClOpt<()> {
        self.try_call(args).into()
    }
}

impl<A, R: 'static> LatencyCaller<A, R> {
    fn state(&self) -> Rc<RefCell<LatencyState<R>>> {
        let cell = self
            .inner
            .inner
            .borrow()
            .latency_resp_state
            .clone()
            .expect("CL hard error: resp on an unbound LatencyCaller interface")
            .downcast::<RefCell<Option<Rc<RefCell<LatencyState<R>>>>>>()
            .unwrap_or_else(|_| {
                panic!("CL hard error: latency response state type mismatch")
            });
        let state = cell.borrow().clone();
        state.expect("CL hard error: resp on an unbound LatencyCaller interface")
    }
    pub fn resp_valid(&self) -> bool {
        self.state().borrow().resp_valid()
    }
    /// Consume the held response. Faults if not `resp_valid()`.
    pub fn resp(&self) -> R {
        self.state().borrow_mut().resp()
    }
    pub fn try_resp(&self) -> Option<R> {
        self.state().borrow_mut().try_resp()
    }
    pub fn try_resp_canon(&self) -> ClOpt<R> {
        self.try_resp().into()
    }
}

/// Reference to a latency method, produced by macro-generated
/// `Type::method_ref()`.
pub struct LatencyMethodRef<T, A, R> {
    pub name: String,
    pub info: LatencyInfo,
    pub summary: Summary,
    pub rdy_fn: Rc<dyn Fn(&Rc<RefCell<T>>) -> bool>,
    pub accept_fn: Rc<dyn Fn(&Rc<RefCell<T>>, A)>,
    pub state_fn: Rc<dyn Fn(&Rc<RefCell<T>>) -> Rc<RefCell<LatencyState<R>>>>,
    pub resp_describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    pub resp_sample: Rc<dyn Fn(&R, &mut Vec<TraceLeaf>)>,
}

impl<T, A, R> LatencyMethodRef<T, A, R> {
    #[doc(hidden)]
    pub fn new(
        name: &str,
        info: LatencyInfo,
        summary: Summary,
        rdy_fn: Rc<dyn Fn(&Rc<RefCell<T>>) -> bool>,
        accept_fn: Rc<dyn Fn(&Rc<RefCell<T>>, A)>,
        state_fn: Rc<dyn Fn(&Rc<RefCell<T>>) -> Rc<RefCell<LatencyState<R>>>>,
        resp_describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
        resp_sample: Rc<dyn Fn(&R, &mut Vec<TraceLeaf>)>,
    ) -> Self {
        LatencyMethodRef {
            name: name.to_string(),
            info,
            summary,
            rdy_fn,
            accept_fn,
            state_fn,
            resp_describe,
            resp_sample,
        }
    }
}

/// Connect a [`LatencyCaller`] to a latency method.
pub fn bind_latency<T: 'static, A: 'static, R: 'static>(
    caller: &mut LatencyCaller<A, R>,
    comp: &CompHandle<T>,
    m: LatencyMethodRef<T, A, R>,
) {
    let state = (m.state_fn)(&comp.rc());
    {
        // Install through the existing cells when present so
        // clones made before binding observe the binding, as
        // they did when the cells were fields.
        let mut ci = caller.inner.inner.borrow_mut();
        match &ci.latency_resp_state {
            Some(any) => {
                let cell = any
                    .clone()
                    .downcast::<RefCell<Option<Rc<RefCell<LatencyState<R>>>>>>()
                    .unwrap_or_else(|_| {
                        panic!("CL hard error: latency response state type mismatch")
                    });
                *cell.borrow_mut() = Some(state.clone());
            }
            None => {
                ci.latency_resp_state = Some(
                    Rc::new(RefCell::new(Some(state.clone()))) as Rc<dyn std::any::Any>
                );
            }
        }
        match &ci.latency_info {
            Some(cell) => *cell.borrow_mut() = Some(m.info),
            None => ci.latency_info = Some(Rc::new(RefCell::new(Some(m.info)))),
        }
    }

    let resp_valid_describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)> =
        Rc::new(|path, out| {
            let mut p = path.clone();
            p.push("resp_valid".to_string());
            out.push(TraceSignalDef {
                path: p,
                width: 1,
                kind: TraceKind::Bit,
                enum_names: None,
            });
        });
    let resp_describe = m.resp_describe.clone();
    let mut resp_defs = Vec::new();
    let mut resp_path = Vec::new();
    resp_describe(&mut resp_path, &mut resp_defs);
    let resp_widths: Vec<u32> = resp_defs.iter().map(|d| d.width).collect();
    let resp_valid_sample: Rc<dyn Fn() -> bool> = {
        let state = state.clone();
        Rc::new(move || state.borrow().resp_valid())
    };
    let resp_sample: Rc<dyn Fn(&mut Vec<TraceLeaf>)> = {
        let state = state.clone();
        let inner = m.resp_sample.clone();
        Rc::new(move |out| {
            let s = state.borrow();
            if let Some(v) = s.resp_peek() {
                inner(v, out);
            } else {
                for w in &resp_widths {
                    out.push(leaf_x(*w));
                }
            }
        })
    };
    caller.inner.inner.borrow_mut().latency_trace = Some(LatencyTraceMeta {
        resp_valid_describe,
        resp_describe,
        resp_valid_sample,
        resp_sample,
    });

    let accept = m.accept_fn.clone();
    let method_ref = MethodRef::<T, A, ()>::new(
        &m.name,
        None,
        m.summary.clone(),
        Some(Vis::Pipe),
        m.rdy_fn.clone(),
        Rc::new(move |rc, a| accept(rc, a)),
        crate::trace::MethodTraceMeta::empty(),
    );
    crate::sim::bind(&mut caller.inner, comp, method_ref);
}
