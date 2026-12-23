//! CL (cycle-level) hardware modeling in plain Rust.
//!
//! Implements the Ratchet CL spec (docs/SPEC.md v0.17, §12 Rust base):
//! phase discipline checked at elaboration, `Pending<T>` two-bit slots
//! and `PendingBatch<T, N>` occupancy-as-control batches (ruling A),
//! `Next<T>` valid-bit fields with auto-commit, derived callee `rdy`,
//! unique call site, derived schedule (RAW + `vis`-generated + witness
//! edges) with ambiguity rejection, and a tick simulator
//! (COMMIT then ONCE).
//!
//! Surface syntax: `#[cl_component]` on the struct, `#[cl_impl]` on the
//! impl block containing `#[callee]` / `#[once]` / `#[commit]` methods.
//! Summaries are derived syntactically by the macros (§2 call restriction
//! makes every effect a syntactic field path or an interface call).

pub use ratchet_macros::{
    assert_prop, assume_prop, cl_component, cl_impl, cl_interface, cl_pure, cover_prop, ensures,
    invariant, requires, sva, ClTrace,
};

mod bits;
mod const_val;
pub mod interface;
pub mod design;
mod probe;
mod sim;
mod tap;
pub mod sv;
mod summary;
pub mod trace;

pub use bits::{Bits, MAX_BITS};
pub use const_val::Const;
pub use probe::{Probe, ProbeHandle};
pub use interface::{bind_contract, check_contract, ContractCaller, ContractInfo, MethodBound, MethodContract};
pub use sim::{
    bind, bind_declared, bind_if, present_if, CompHandle, DeclaredSummary, ElabError,
    ExternalId, MethodRef, Sim,
};
pub use tap::{TapEvent, TapReceiver, TapRecv};
#[doc(hidden)]
pub use tap::{TapQueue, TapRecorder};
pub use summary::{
    ActionKind, CallForm, CallSite, CallerState, Elem, EmbeddedRef, FieldClass, FieldInfo,
    HelperOp, Registrar, Shape, SlotRef, Summary, Vis,
};
pub use sv::{CostReport, DivModOp, DivModSite, SynthClass, SvLayout, TypeLayout};
#[doc(hidden)]
pub use summary::{EmbeddedDispatch, EmbeddedProbe};
pub use trace::{
    leaf_bool, leaf_x, FieldTrace, MethodTraceMeta, TraceKind, TraceLeaf, TraceSignalDef,
    TraceValue,
};
#[doc(hidden)]
pub use trace::{TraceDescribeDispatch, TraceSampleDispatch};

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

/// A pending slot (§1): two independent bits, *valid* and *consumed*.
/// Consume is a claim, not a clear; invalidation happens at end of COMMIT.
/// The payload of the last set is retained after invalidation (stale)
/// so waveform tracing can show it alongside the valid bit (§9.1);
/// only reset drops it.
pub struct Pending<T: Copy> {
    payload: Option<T>,
    valid: bool,
    consumed: bool,
}

impl<T: Copy> Pending<T> {
    pub fn new() -> Self {
        Pending { payload: None, valid: false, consumed: false }
    }

    /// Requires `!valid() || consumed()`. Set on a valid unconsumed slot
    /// is a hard error (the R20 lost-request class).
    pub fn set(&mut self, v: T) {
        if self.valid && !self.consumed {
            panic!(
                "CL hard error: set() on a valid unconsumed Pending slot \
                 (request would be silently overwritten)"
            );
        }
        self.payload = Some(v);
        self.valid = true;
        self.consumed = false;
    }

    pub fn valid(&self) -> bool {
        self.valid
    }

    pub fn consumed(&self) -> bool {
        self.consumed
    }

    /// Read the value. Any number of readers, before or after consume.
    /// Peek on an invalid slot is a hard error.
    pub fn peek(&self) -> T {
        if self.valid {
            self.payload.unwrap()
        } else {
            panic!("CL hard error: peek() on an invalid Pending slot")
        }
    }

    /// Payload update: requires valid and not consumed; preserves both bits.
    pub fn peek_mut(&mut self) -> &mut T {
        if !self.valid {
            panic!("CL hard error: peek_mut() on an invalid Pending slot");
        }
        if self.consumed {
            panic!("CL hard error: peek_mut() on a consumed Pending slot");
        }
        self.payload.as_mut().unwrap()
    }

    /// Claim the value; sets consumed, does NOT clear valid.
    /// A second consume of the same lifecycle, or consume on invalid,
    /// is a hard error.
    pub fn consume(&mut self) -> T {
        if !self.valid {
            panic!("CL hard error: consume() on an invalid Pending slot");
        }
        if self.consumed {
            panic!(
                "CL hard error: second consume() of the same Pending \
                 lifecycle (exactly one consume per set)"
            );
        }
        self.consumed = true;
        self.payload.unwrap()
    }

    /// Consume iff valid; on an invalid slot, no-op returning `None`.
    /// After it, the slot is invalid-or-consumed on every path (§3).
    pub fn try_consume(&mut self) -> Option<T> {
        if !self.valid {
            None
        } else if self.consumed {
            panic!(
                "CL hard error: try_consume() on an already-consumed \
                 Pending slot (second consume of one lifecycle)"
            );
        } else {
            self.consumed = true;
            self.payload
        }
    }

    /// End-of-COMMIT clearing: a consumed slot is invalidated. The
    /// payload is retained stale for tracing (§9.1).
    #[doc(hidden)]
    pub fn __cl_clear_consumed(&mut self) {
        if self.consumed {
            self.valid = false;
            self.consumed = false;
        }
    }

    /// Generated-reset invalidation (§1): payload dropped, so the
    /// reset cycle traces payload as x. Model code never calls this.
    #[doc(hidden)]
    pub fn __cl_invalidate(&mut self) {
        self.payload = None;
        self.valid = false;
        self.consumed = false;
    }

    /// Raw payload for tracing: the last set value, stale when
    /// invalid; `None` only before the first set / after reset.
    #[doc(hidden)]
    pub fn __cl_trace_payload(&self) -> Option<&T> {
        self.payload.as_ref()
    }

    /// Probe force (spec probe layers Q7): overwrite payload, set
    /// valid, clear consumed -- bypassing the
    /// set-on-valid-unconsumed fault, because a held force
    /// re-injects every tick by design. Only generated
    /// probe-apply code calls this.
    #[doc(hidden)]
    pub fn __cl_force_set(&mut self, v: T) {
        self.payload = Some(v);
        self.valid = true;
        self.consumed = false;
    }
}

impl<T: Copy> Default for Pending<T> {
    fn default() -> Self {
        Self::new()
    }
}


/// A pending batch (§1, ruling A): a fixed-capacity FIFO of pending
/// entries whose *occupancy* is control state, like a slot's valid /
/// consumed bits. `len()` / `is_empty()` / `is_full()` are guard-readable
/// control reads; the entries themselves are payload and stay sealed
/// from guards. This is what makes a per-cycle cap and free-capacity
/// readiness expressible in derived `rdy` / explicit guards: a callee
/// that pushes derives the conjunct `len() < N` (§3), so a caller
/// trusting `rdy()` can never panic inside the call on a full batch.
///
/// Lifecycle: the generalization of the two-bit slot, with the count
/// replacing valid/consumed. Entries persist across cycles until the
/// unique consumer drains (or clears) them — there is no end-of-COMMIT
/// clearing and no epoch flip; a per-cycle batch is one whose consumer
/// drains it in every `#[commit]`, which is the model's stated choice,
/// not a second lifecycle rule. Reset empties the batch and drops the
/// stale entries (they trace as x, §9.1); drain/clear retain the last
/// entries stale for tracing, beyond the new `len()`.
pub struct PendingBatch<T: Copy, const N: usize> {
    entries: [std::mem::MaybeUninit<T>; N],
    len: usize,
    /// High-water mark of `len` since reset: entries below it have
    /// been written at least once and trace stale beyond `len()`.
    written: usize,
}

impl<T: Copy, const N: usize> PendingBatch<T, N> {
    pub fn new() -> Self {
        PendingBatch {
            entries: [const { std::mem::MaybeUninit::uninit() }; N],
            len: 0,
            written: 0,
        }
    }

    /// Append an entry. Push on a full batch is a hard error, like
    /// `set()` on a valid unconsumed slot: derived `rdy` (§3)
    /// includes the capacity conjunct, so a caller that established
    /// readiness never reaches this.
    pub fn push(&mut self, v: T) {
        if self.len >= N {
            panic!(
                "CL hard error: push() on a full PendingBatch \
                 (len == capacity == {N}; entry would be lost)"
            );
        }
        self.entries[self.len].write(v);
        self.len += 1;
        if self.len > self.written {
            self.written = self.len;
        }
    }

    /// Occupancy: control state, guard-readable (§3).
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_full(&self) -> bool {
        self.len >= N
    }

    pub fn capacity(&self) -> usize {
        N
    }

    /// The live entries, oldest first. Payload: bodies only, never
    /// guards (§3). Charged as a payload read in the summary (§4).
    pub fn as_slice(&self) -> &[T] {
        // SAFETY: entries[..len] are initialized by push; T: Copy, so
        // no drop or aliasing hazard beyond the shared borrow.
        unsafe {
            std::slice::from_raw_parts(
                self.entries.as_ptr() as *const T,
                self.len,
            )
        }
    }

    /// Iterate the live entries, oldest first (payload read, as
    /// `as_slice`).
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.as_slice().iter()
    }

    /// Claim every entry, oldest first, and empty the batch. The
    /// returned iterator owns a copy of the entries, so a `#[commit]`
    /// block can apply them while writing state:
    /// `for req in self.batch.drain() { .. }`. Draining an empty
    /// batch is a no-op yielding nothing (the `try_consume`
    /// analogue: after it, the batch is empty on every path, §3).
    /// At most one drain/clear action per batch (unique consumer,
    /// §1), elaboration-checked like slot consume.
    pub fn drain(&mut self) -> BatchDrain<T, N> {
        let mut out = BatchDrain {
            entries: [const { std::mem::MaybeUninit::uninit() }; N],
            pos: 0,
            len: self.len,
        };
        for i in 0..self.len {
            // SAFETY: entries[..len] initialized; T: Copy.
            out.entries[i].write(unsafe { self.entries[i].assume_init_read() });
        }
        self.len = 0;
        out
    }

    /// Discard every entry without reading it: the explicit drop,
    /// never a silent clear. Same unique-consumer rule as `drain`.
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// End-of-COMMIT clearing hook: deliberately a no-op. Unlike a
    /// consumed slot, a batch's entries persist until drained (see
    /// the type doc); COMMIT does not clear occupancy.
    #[doc(hidden)]
    pub fn __cl_clear_consumed(&mut self) {}

    /// Generated-reset clearing (§1): occupancy zeroed and stale
    /// entries dropped, so the reset cycle traces entries as x.
    /// Model code never calls this.
    #[doc(hidden)]
    pub fn __cl_invalidate(&mut self) {
        self.len = 0;
        self.written = 0;
    }

    /// Raw entry for tracing: the last written value at `i`, stale
    /// when `i >= len()`; `None` only if never written / after reset.
    #[doc(hidden)]
    pub fn __cl_trace_entry(&self, i: usize) -> Option<&T> {
        if i < self.written {
            // SAFETY: entries[..written] have been written since reset.
            Some(unsafe { self.entries[i].assume_init_ref() })
        } else {
            None
        }
    }
}

impl<T: Copy, const N: usize> Default for PendingBatch<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy, const N: usize> std::ops::Index<usize> for PendingBatch<T, N> {
    type Output = T;
    /// Entry access is payload: bodies only, never guards (§3).
    /// Panics at or beyond `len()`, like slice indexing.
    fn index(&self, i: usize) -> &T {
        &self.as_slice()[i]
    }
}

/// Owning iterator over a drained batch's entries, oldest first.
/// Fixed-size plain data (a temporary a checked body may hold, §2).
pub struct BatchDrain<T: Copy, const N: usize> {
    entries: [std::mem::MaybeUninit<T>; N],
    pos: usize,
    len: usize,
}

impl<T: Copy, const N: usize> Iterator for BatchDrain<T, N> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        if self.pos >= self.len {
            None
        } else {
            // SAFETY: entries[..len] initialized by drain; T: Copy.
            let v = unsafe { self.entries[self.pos].assume_init_read() };
            self.pos += 1;
            Some(v)
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.len - self.pos;
        (left, Some(left))
    }
}

impl<T: Copy, const N: usize> ExactSizeIterator for BatchDrain<T, N> {}

/// A `#[next]` field (§1): value plus valid bit. Auto-commits into the
/// paired `#[state]` field at the edge iff valid. The last written
/// value is retained after the valid bit clears (stale, for tracing
/// §9.1); only reset drops it.
pub struct Next<T: Copy> {
    payload: Option<T>,
    valid: bool,
}

impl<T: Copy> Next<T> {
    pub fn new() -> Self {
        Next { payload: None, valid: false }
    }

    /// Write: sets the value and the valid bit. (Spec sugar `x_next = v`
    /// is not expressible in Rust; `set` is the encoding.)
    pub fn set(&mut self, v: T) {
        self.payload = Some(v);
        self.valid = true;
    }

    pub fn valid(&self) -> bool {
        self.valid
    }

    pub fn peek(&self) -> T {
        if self.valid {
            self.payload.unwrap()
        } else {
            panic!("CL hard error: peek() on an invalid Next field")
        }
    }

    /// The value, and clear the valid bit (suppresses auto-commit).
    /// On an invalid field it is a hard error, as peek() is.
    pub fn take(&mut self) -> T {
        if self.valid {
            self.valid = false;
            self.payload.unwrap()
        } else {
            panic!("CL hard error: take() on an invalid Next field")
        }
    }

    /// End-of-COMMIT valid-bit clearing; value retained stale.
    #[doc(hidden)]
    pub fn __cl_clear(&mut self) {
        self.valid = false;
    }

    /// Generated-reset clearing: value dropped (traces as x).
    #[doc(hidden)]
    pub fn __cl_invalidate(&mut self) {
        self.payload = None;
        self.valid = false;
    }

    /// Raw value for tracing: last written, stale when invalid.
    #[doc(hidden)]
    pub fn __cl_trace_payload(&self) -> Option<&T> {
        self.payload.as_ref()
    }
}

impl<T: Copy> Default for Next<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Poison cell for `#[state] .. = uninit` storage (§1): reading before a
/// write is a simulation error. The value domain stays two-valued
/// (ruled: poison, not X-propagation).
pub struct Poison<T: Copy> {
    payload: Option<T>,
    init: bool,
}

impl<T: Copy> Poison<T> {
    pub fn uninit() -> Self {
        Poison { payload: None, init: false }
    }

    pub fn set(&mut self, v: T) {
        self.payload = Some(v);
        self.init = true;
    }

    pub fn get(&self) -> T {
        if self.init {
            self.payload.unwrap()
        } else {
            panic!("CL hard error: read of uninit state before any write (poison)")
        }
    }

    pub fn is_init(&self) -> bool {
        self.init
    }

    #[doc(hidden)]
    pub fn __cl_clear(&mut self) {
        self.payload = None;
        self.init = false;
    }

    /// Raw value for tracing: `None` while uninit (traces as x with
    /// the init bit alongside, §9.1).
    #[doc(hidden)]
    pub fn __cl_trace_payload(&self) -> Option<&T> {
        if self.init {
            self.payload.as_ref()
        } else {
            None
        }
    }
}

/// Helper trait used by macro-generated derived-`rdy` code: is every slot
/// in this field invalid-or-consumed? Implemented for single slots,
/// arrays and vecs of slots; trivially true for non-slot fields (phase
/// violations on those are caught at elaboration).
#[doc(hidden)]
pub trait SlotCheck {
    fn __cl_all_free(&self) -> bool;
    /// Room for `n` batch pushes (§3 ruling A): `len() + n <= N` for a
    /// batch; for a slot, the one-set check. `n` counts push sites in
    /// the callee body (one in the usual shape: `len() < N`).
    fn __cl_has_room(&self, _n: usize) -> bool {
        self.__cl_all_free()
    }
    /// Capacity for `n` pushes after a dominating drain emptied the
    /// batch on every path (§3); trivially true for slots.
    fn __cl_capacity_at_least(&self, _n: usize) -> bool {
        true
    }
}

impl<T: Copy> SlotCheck for Pending<T> {
    fn __cl_all_free(&self) -> bool {
        !self.valid() || self.consumed()
    }
}

impl<T: Copy, const N: usize> SlotCheck for [Pending<T>; N] {
    fn __cl_all_free(&self) -> bool {
        self.iter().all(|s| s.__cl_all_free())
    }
}

impl<T: Copy> SlotCheck for Vec<Pending<T>> {
    fn __cl_all_free(&self) -> bool {
        self.iter().all(|s| s.__cl_all_free())
    }
}

impl<T: Copy, const N: usize> SlotCheck for PendingBatch<T, N> {
    fn __cl_all_free(&self) -> bool {
        !self.is_full()
    }
    fn __cl_has_room(&self, n: usize) -> bool {
        self.len + n <= N
    }
    fn __cl_capacity_at_least(&self, n: usize) -> bool {
        N >= n
    }
}

impl<T: Copy, const N: usize, const M: usize> SlotCheck for [PendingBatch<T, N>; M] {
    fn __cl_all_free(&self) -> bool {
        self.iter().all(|s| s.__cl_all_free())
    }
    fn __cl_has_room(&self, n: usize) -> bool {
        self.iter().all(|s| s.__cl_has_room(n))
    }
    fn __cl_capacity_at_least(&self, n: usize) -> bool {
        self.iter().all(|s| s.__cl_capacity_at_least(n))
    }
}

impl<T: Copy, const N: usize> SlotCheck for Vec<PendingBatch<T, N>> {
    fn __cl_all_free(&self) -> bool {
        self.iter().all(|s| s.__cl_all_free())
    }
    fn __cl_has_room(&self, n: usize) -> bool {
        self.iter().all(|s| s.__cl_has_room(n))
    }
    fn __cl_capacity_at_least(&self, n: usize) -> bool {
        self.iter().all(|s| s.__cl_capacity_at_least(n))
    }
}

impl<T: Copy> SlotCheck for Next<T> {
    fn __cl_all_free(&self) -> bool {
        true
    }
}

impl<T: Copy> SlotCheck for Poison<T> {
    fn __cl_all_free(&self) -> bool {
        true
    }
}

impl SlotCheck for bool {
    fn __cl_all_free(&self) -> bool {
        true
    }
}

impl SlotCheck for u32 {
    fn __cl_all_free(&self) -> bool {
        true
    }
}

impl SlotCheck for u64 {
    fn __cl_all_free(&self) -> bool {
        true
    }
}

impl SlotCheck for usize {
    fn __cl_all_free(&self) -> bool {
        true
    }
}

/// Identity of a bound callee method instance.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    /// Identity token of the `Sim` that registered the target
    /// component. Elaboration rejects a binding whose target was
    /// registered in a different `Sim` (or never registered in
    /// this one): such a component is absent from this tick,
    /// silently.
    pub sim: u64,
    pub comp: usize,
    pub method: String,
    pub index: Option<usize>,
}

#[doc(hidden)]
pub struct CallerInner<A, R> {
    pub target: Option<Target>,
    pub rdy_fn: Option<Rc<dyn Fn() -> bool>>,
    pub call_fn: Option<Rc<dyn Fn(A) -> R>>,
    pub declared: Option<DeclaredSummary>,
    /// Interface contract this caller was bound under (§3 API/impl),
    /// via `bind_contract`; elaboration re-checks the bound against
    /// the registered method summary.
    pub contract: Option<ContractInfo>,
    /// Argument/return trace metadata from the bound `MethodRef`
    /// (§9.1); `None` until bound.
    pub trace_meta: Option<MethodTraceMeta<A, R>>,
    /// Original `call_fn` while a trace wrapper is installed;
    /// restored by `trace_finish`, so the untraced call path is
    /// literally the pre-tracing one.
    pub trace_orig_call_fn: Option<Rc<dyn Fn(A) -> R>>,
    /// Monitor tap queues (ratchet-verify MVP §9); empty = untapped,
    /// call path unchanged. Installed by `Sim::tap`, removed when
    /// the `TapReceiver` drops.
    pub taps: Vec<TapRecorder<A, R>>,
}

/// A caller interface field (§3): holds the callee interface of another
/// component, connected with `bind`. Cloneable: a clone is the same
/// interface (forwarding / testbench exposure); clones share binding
/// state. `A` is the argument type (`()` for none), `R` the return type.
pub struct Caller<A, R> {
    #[doc(hidden)]
    pub inner: Rc<RefCell<CallerInner<A, R>>>,
}

impl<A, R> Clone for Caller<A, R> {
    fn clone(&self) -> Self {
        Caller { inner: self.inner.clone() }
    }
}

impl<A, R> Caller<A, R> {
    pub fn unbound() -> Self {
        Caller {
            inner: Rc::new(RefCell::new(CallerInner {
                target: None,
                rdy_fn: None,
                call_fn: None,
                declared: None,
                contract: None,
                trace_meta: None,
                trace_orig_call_fn: None,
                taps: Vec::new(),
            })),
        }
    }

    pub fn is_bound(&self) -> bool {
        self.inner.borrow().target.is_some()
    }

    /// Pure query: would a call now be accepted? No side effects.
    pub fn rdy(&self) -> bool {
        let inner = self.inner.borrow();
        match &inner.rdy_fn {
            Some(f) => f(),
            None => panic!("CL hard error: rdy() on an unbound Caller interface"),
        }
    }

    /// Begin recording a call to any installed monitor taps:
    /// each recorder clones the args now (before the transfer
    /// consumes them) and returns a finisher for the return value.
    /// Empty when untapped (one empty-vec check), so the untapped
    /// call path is unchanged and bound-free.
    fn begin_taps(&self, args: &A) -> Vec<Box<dyn FnOnce(&R)>> {
        let inner = self.inner.borrow();
        inner.taps.iter().map(|t| t(args)).collect()
    }

    /// The transfer. Requires `rdy()` true at the call point; faults in
    /// simulation if it is false (§3).
    pub fn call(&self, args: A) -> R {
        if !self.rdy() {
            let name = self
                .inner
                .borrow()
                .target
                .as_ref()
                .map(|t| t.method.clone())
                .unwrap_or_else(|| "<unbound>".to_string());
            panic!(
                "CL hard error: call() to `{name}` with rdy() == false \
                 (guard violation; use try_call or establish readiness)"
            );
        }
        let f = self
            .inner
            .borrow()
            .call_fn
            .clone()
            .expect("bound caller has a call_fn");
        let finishers = self.begin_taps(&args);
        let ret = f(args);
        for finish in finishers {
            finish(&ret);
        }
        ret
    }

    /// Atomic test-and-transfer: if `rdy()`, execute and return
    /// `Some(retval)`; otherwise no side effects and `None`.
    /// (Spec: `bool` for unit methods, `Option<Ret>` otherwise;
    /// this encoding returns `Option<R>` uniformly.)
    pub fn try_call(&self, args: A) -> Option<R> {
        if self.rdy() {
            let f = self
                .inner
                .borrow()
                .call_fn
                .clone()
                .expect("bound caller has a call_fn");
            let finishers = self.begin_taps(&args);
            let ret = f(args);
            for finish in finishers {
                finish(&ret);
            }
            Some(ret)
        } else {
            None
        }
    }
}

/// Trait implemented by `#[cl_component]` structs: registration of the
/// field table, caller fields, and generated hooks (reset / auto-commit /
/// clearing).
pub trait ClComponent: Sized {
    fn cl_register(rc: Rc<RefCell<Self>>, reg: &mut Registrar) -> usize;
}

/// Trait implemented by `#[cl_impl]` impl blocks: registration of
/// `#[once]` / `#[commit]` actions and `#[callee]` methods with their
/// derived summaries.
pub trait ClActions {
    fn cl_register_actions(rc: Rc<RefCell<Self>>, reg: &mut Registrar, comp: usize)
    where
        Self: Sized;
}

/// Convenience alias for borrowing a component handle.
pub type CompRef<'a, T> = Ref<'a, T>;
pub type CompRefMut<'a, T> = RefMut<'a, T>;
