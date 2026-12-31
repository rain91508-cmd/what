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
    assert_prop, assume_prop, axiom, cl_component, cl_impl, cl_interface, cl_pure, cover_prop,
    ensures, ghost, invariant, latency, loop_invariant, never_panics, probe, requires, spec, sva,
    total, ClTrace,
};

mod bits;
pub mod canon;
pub mod latency;
mod const_val;
pub mod interface;
pub mod design;
pub mod diagram;
mod probe;
mod sim;
mod tap;
pub mod sv;
mod summary;
pub mod trace;

pub use bits::{Bits, MAX_BITS};
pub use canon::{
    ClEntry, ClHashMap, ClHasher, ClOccupiedEntry, ClOpt, ClRes, ClTuple1, ClTuple2, ClTuple3,
    ClTuple4, ClTuple5, ClTuple6, ClTuple7, ClTuple8, ClVacantEntry, ClVecDeque,
};
pub use latency::{
    bind_latency, LatencyCaller, LatencyInfo, LatencyKind, LatencyMethodRef, LatencyState,
};
pub use const_val::Const;
pub use probe::{Probe, ProbeCell, ProbeHandle, ProbeState, ProbeVal};
pub use interface::{bind_contract, check_contract, ContractCaller, ContractInfo, MethodBound, MethodContract};
pub use sim::{
    bind, bind_declared, bind_if, present_if, CompHandle, DeclaredSummary, ElabError,
    parse_trace_range_spec, ExternalId, MethodRef, Sim,
};
#[doc(hidden)]
pub use sim::{
    __cl_bind_latency_raw_entry, __cl_bind_raw_entry, __cl_set_caller_contract,
    __cl_set_caller_declared,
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
    leaf_bool, leaf_x, FieldTrace, LatencyTraceMeta, MethodTraceMeta, TraceKind, TraceLeaf,
    TraceSignalDef, TraceValue,
};
#[doc(hidden)]
pub use trace::{TraceDescribeDispatch, TraceSampleDispatch};

/// Dispatch a runtime value to a declared specialization set
/// (spec \u{00a7}1): each declared value binds the named const
/// generic parameter for the block, so `Comp::<WIDTH>::construct()`
/// monomorphizes exactly the declared set. A value outside the set
/// is a named elaboration fault \u{2014} never silent widening to a
/// maximum. Declared sets are capped at 32 values (compile-time
/// guard); split the sweep or propagate the parameter generically
/// beyond that. Parameterization is const generics individually
/// plus plain config fields; there is no cfg record (retired
/// v0.22).
///
/// ```ignore
/// let fifo = ratchet::specialize!(depth in [4, 8, 16] => DEPTH {
///     FifoCL::<DEPTH>::construct()
/// });
/// ```
#[macro_export]
macro_rules! specialize {
    ($value:tt in [$($v:literal),+ $(,)?] => $param:ident $block:block) => {{
        const __CL_SPEC_SET: &[usize] = &[$($v),+];
        const _: () = assert!(
            __CL_SPEC_SET.len() <= 32,
            "specialization: declared set exceeds 32 values (compile-time guard, spec \u{00a7}1); split the sweep or propagate the const generic parameter"
        );
        match $value as usize {
            $($v => {
                const $param: usize = $v;
                $block
            })+
            __cl_other => panic!(
                "specialization: value {} not in declared specialization set {:?} (spec \u{00a7}1); add it to the declared set or fix the value \u{2014} never silent widening",
                __cl_other, __CL_SPEC_SET
            ),
        }
    }};
}

use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

/// A pending slot (§1): two independent bits, *valid* and *consumed*.
/// Consume is a claim, not a clear; invalidation happens at end of COMMIT.
/// The payload of the last set is retained after invalidation (stale)
/// so waveform tracing can show it alongside the valid bit (§9.1);
/// only reset drops it.
///
/// Layout is the frontend canonical ABI layout
/// (docs/FRONTEND_RUNTIME_EMIT.md): payload at offset 0 (always
/// materialized, stale value retained), then the `valid` byte
/// at `size_of::<T>()` and the `consumed` byte after it. The
/// valid byte is 1 when valid, 0 when invalid with a stale
/// payload retained for tracing, and 2 when invalid with no
/// payload to trace (fresh / after reset: payload traces as
/// x). Compiled code and typed code read the same bytes.
#[repr(C)]
pub struct Pending<T: Copy> {
    payload: std::mem::MaybeUninit<T>,
    valid: u8,
    consumed: bool,
}

impl<T: Copy> Pending<T> {
    pub fn new() -> Self {
        Pending {
            payload: std::mem::MaybeUninit::uninit(),
            valid: 2,
            consumed: false,
        }
    }

    /// Requires `!valid() || consumed()`. Set on a valid unconsumed slot
    /// is a hard error (the R20 lost-request class).
    pub fn set(&mut self, v: T) {
        if self.valid == 1 && !self.consumed {
            panic!(
                "CL hard error: set() on a valid unconsumed Pending slot \
                 (request would be silently overwritten)"
            );
        }
        self.payload.write(v);
        self.valid = 1;
        self.consumed = false;
    }

    pub fn valid(&self) -> bool {
        self.valid == 1
    }

    pub fn consumed(&self) -> bool {
        self.consumed
    }

    /// Read the value. Any number of readers, before or after consume.
    /// Peek on an invalid slot is a hard error.
    pub fn peek(&self) -> T {
        if self.valid == 1 {
            // SAFETY: valid == 1 means set() materialized the payload.
            unsafe { self.payload.assume_init_read() }
        } else {
            panic!("CL hard error: peek() on an invalid Pending slot")
        }
    }

    /// Payload update: requires valid and not consumed; preserves both bits.
    pub fn peek_mut(&mut self) -> &mut T {
        if self.valid != 1 {
            panic!("CL hard error: peek_mut() on an invalid Pending slot");
        }
        if self.consumed {
            panic!("CL hard error: peek_mut() on a consumed Pending slot");
        }
        // SAFETY: valid == 1 means set() materialized the payload.
        unsafe { self.payload.assume_init_mut() }
    }

    /// Claim the value; sets consumed, does NOT clear valid.
    /// A second consume of the same lifecycle, or consume on invalid,
    /// is a hard error.
    pub fn consume(&mut self) -> T {
        if self.valid != 1 {
            panic!("CL hard error: consume() on an invalid Pending slot");
        }
        if self.consumed {
            panic!(
                "CL hard error: second consume() of the same Pending \
                 lifecycle (exactly one consume per set)"
            );
        }
        self.consumed = true;
        // SAFETY: valid == 1 means set() materialized the payload.
        unsafe { self.payload.assume_init_read() }
    }

    /// Consume iff valid; on an invalid slot, no-op returning `None`.
    /// After it, the slot is invalid-or-consumed on every path (§3).
    /// Canonical-layout variant used by frontend stub bodies
    /// (batch 4): same semantics, `ClOpt` result.
    pub fn try_consume_canon(&mut self) -> ClOpt<T> {
        self.try_consume().into()
    }

    pub fn try_consume(&mut self) -> Option<T> {
        if self.valid != 1 {
            None
        } else if self.consumed {
            panic!(
                "CL hard error: try_consume() on an already-consumed \
                 Pending slot (second consume of one lifecycle)"
            );
        } else {
            self.consumed = true;
            // SAFETY: valid == 1 means set() materialized the payload.
            Some(unsafe { self.payload.assume_init_read() })
        }
    }

    /// End-of-COMMIT clearing: a consumed slot is invalidated. The
    /// payload is retained stale for tracing (§9.1).
    #[doc(hidden)]
    pub fn __cl_clear_consumed(&mut self) {
        if self.consumed {
            // Invalid, stale payload retained for tracing.
            self.valid = 0;
            self.consumed = false;
        }
    }

    /// Generated-reset invalidation (§1): payload dropped, so the
    /// reset cycle traces payload as x. Model code never calls this.
    #[doc(hidden)]
    pub fn __cl_invalidate(&mut self) {
        // Invalid with no payload to trace (traces as x).
        self.valid = 2;
        self.consumed = false;
    }

    /// Raw payload for tracing: the last set value, stale when
    /// invalid; `None` only before the first set / after reset.
    #[doc(hidden)]
    pub fn __cl_trace_payload(&self) -> Option<&T> {
        if self.valid == 2 {
            None
        } else {
            // SAFETY: valid != 2 means set() materialized the
            // payload (stale retention included).
            Some(unsafe { self.payload.assume_init_ref() })
        }
    }

    /// Probe force (spec probe layers Q7): overwrite payload, set
    /// valid, clear consumed -- bypassing the
    /// set-on-valid-unconsumed fault, because a held force
    /// re-injects every tick by design. Only generated
    /// probe-apply code calls this.
    #[doc(hidden)]
    pub fn __cl_force_set(&mut self, v: T) {
        self.payload.write(v);
        self.valid = 1;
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
/// Layout is the frontend canonical ABI layout: entries at
/// offset 0, then `len` and `written` as u64 words at
/// `align_up(N * size_of::<T>(), 8)` and +8.
#[repr(C)]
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

    /// Raw field offsets for the C ABI facade: `(entries, len, written)`.
    /// The facade copies elements by `size_of::<T>()` and uses these
    /// offsets instead of re-declaring the generic layout.
    #[doc(hidden)]
    pub const fn __cl_raw_layout() -> (usize, usize, usize) {
        (
            std::mem::offset_of!(Self, entries),
            std::mem::offset_of!(Self, len),
            std::mem::offset_of!(Self, written),
        )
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
#[repr(C)]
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
///
/// Layout is the frontend canonical ABI layout: payload at
/// offset 0, valid byte at `size_of::<T>()` (1 = valid, 0 =
/// invalid with stale payload retained, 2 = invalid with no
/// payload to trace, as on `Pending`).
#[repr(C)]
pub struct Next<T: Copy> {
    payload: std::mem::MaybeUninit<T>,
    valid: u8,
}

impl<T: Copy> Next<T> {
    pub fn new() -> Self {
        Next { payload: std::mem::MaybeUninit::uninit(), valid: 2 }
    }

    /// Write: sets the value and the valid bit. (Spec sugar `x_next = v`
    /// is not expressible in Rust; `set` is the encoding.)
    pub fn set(&mut self, v: T) {
        self.payload.write(v);
        self.valid = 1;
    }

    pub fn valid(&self) -> bool {
        self.valid == 1
    }

    pub fn peek(&self) -> T {
        if self.valid == 1 {
            // SAFETY: valid == 1 means set() materialized the payload.
            unsafe { self.payload.assume_init_read() }
        } else {
            panic!("CL hard error: peek() on an invalid Next field")
        }
    }

    /// The value, and clear the valid bit (suppresses auto-commit).
    /// On an invalid field it is a hard error, as peek() is.
    pub fn take(&mut self) -> T {
        if self.valid == 1 {
            self.valid = 0;
            // SAFETY: valid was 1, payload materialized.
            unsafe { self.payload.assume_init_read() }
        } else {
            panic!("CL hard error: take() on an invalid Next field")
        }
    }

    /// End-of-COMMIT valid-bit clearing; value retained stale.
    #[doc(hidden)]
    pub fn __cl_clear(&mut self) {
        if self.valid == 1 {
            self.valid = 0;
        }
    }

    /// Generated-reset clearing: value dropped (traces as x).
    #[doc(hidden)]
    pub fn __cl_invalidate(&mut self) {
        self.valid = 2;
    }

    /// Raw value for tracing: last written, stale when invalid;
    /// `None` only before the first set / after reset.
    #[doc(hidden)]
    pub fn __cl_trace_payload(&self) -> Option<&T> {
        if self.valid == 2 {
            None
        } else {
            // SAFETY: valid != 2 means set() materialized the payload.
            Some(unsafe { self.payload.assume_init_ref() })
        }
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
///
/// Layout is the frontend canonical ABI layout: payload at
/// offset 0, init byte at `size_of::<T>()`.
#[repr(C)]
pub struct Poison<T: Copy> {
    payload: std::mem::MaybeUninit<T>,
    init: bool,
}

impl<T: Copy> Poison<T> {
    pub fn uninit() -> Self {
        Poison { payload: std::mem::MaybeUninit::uninit(), init: false }
    }

    pub fn set(&mut self, v: T) {
        self.payload.write(v);
        self.init = true;
    }

    pub fn get(&self) -> T {
        if self.init {
            // SAFETY: init means set() materialized the payload.
            unsafe { self.payload.assume_init_read() }
        } else {
            panic!("CL hard error: read of uninit state before any write (poison)")
        }
    }

    pub fn is_init(&self) -> bool {
        self.init
    }

    #[doc(hidden)]
    pub fn __cl_clear(&mut self) {
        self.init = false;
    }

    /// Raw value for tracing: `None` while uninit (traces as x with
    /// the init bit alongside, §9.1).
    #[doc(hidden)]
    pub fn __cl_trace_payload(&self) -> Option<&T> {
        if self.init {
            // SAFETY: init means set() materialized the payload.
            Some(unsafe { self.payload.assume_init_ref() })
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

/// Raw dispatch fields of a binding entry (batch 9a,
/// docs/FRONTEND_RUNTIME_EMIT.md §8d step (a)): the
/// frontend-compiled dispatch path reads these words at
/// fixed offsets, so the layout is part of the ABI and
/// must not change without a codegen cache-version bump.
/// All words are u64 (pointers/function addresses are
/// zero-extended on wasm32, where a trampoline word is a
/// table index). Offsets: bound 0, epoch 8, instance 16,
/// call_trampoline 24, rdy_trampoline 32, desc 40,
/// sim 48, comp 56, index 64 (i64, -1 = none),
/// arg_size 72, ret_size 80, trace ctx/pre/post 88/96/104,
/// tap ctx/pre/post 112/120/128, latency ctx/pre/post
/// 136/144/152, descriptor 160, flags 168. Size 176/8.
///
/// A compiled `Caller` value is `{cell, epoch}` (16/8):
/// `cell` is the `Rc<RefCell<BindingEntry>>` allocation
/// pointer (strong count at +0, as clone already bumps),
/// and the entry itself sits at cell+24 (RcInner counters
/// 16 bytes + the RefCell borrow cell 8 bytes, entry
/// align 8) — the same Rc/RefCell layout computation the
/// CompHandle borrow inline already relies on.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawBinding {
    /// 1 once bound (typed `target` is the elaboration
    /// authority; this is the compiled dispatch check).
    pub bound: u64,
    /// Binding generation, bumped on every (re)bind.
    pub epoch: u64,
    /// Target component instance pointer.
    pub instance: u64,
    /// `RawCallTrampoline` address / wasm table index.
    pub call_trampoline: u64,
    /// `RawRdyTrampoline` address / wasm table index.
    pub rdy_trampoline: u64,
    /// Layout descriptor pointer the trampoline passes
    /// to the compiled action/rdy.
    pub desc: u64,
    /// Target `Sim` identity token (see `Target::sim`).
    pub sim: u64,
    /// Target component registration id.
    pub comp: u64,
    /// Family index, or -1 for a non-family callee.
    pub index: i64,
    /// Canonical argument-tuple size in bytes.
    pub arg_size: u64,
    /// Canonical return size in bytes (0 for unit).
    pub ret_size: u64,
    /// Trace hook (installed by `Sim::trace_fst` when the
    /// trampoline is frontend-emitted; the typed trace
    /// wrapper covers adapter trampolines). Pre samples
    /// the argument leaves, post the return leaves and
    /// the fired strobe. Null = no hook.
    pub trace_ctx: u64,
    pub trace_pre: u64,
    pub trace_post: u64,
    /// Monitor-tap hook (installed by `Sim::tap` while
    /// any tap is subscribed). Pre clones the args into
    /// per-tap finishers (returned as the hook state),
    /// post records the return value.
    pub tap_ctx: u64,
    pub tap_pre: u64,
    pub tap_post: u64,
    /// Latency hook slot: reserved for the latency
    /// accept/resp raw path (`bind_latency` currently
    /// installs the typed adapter trampoline, so these
    /// stay null and resp state stays typed).
    pub latency_ctx: u64,
    pub latency_pre: u64,
    pub latency_post: u64,
    /// Registration descriptor pointer for the target
    /// component (table-driven registrar, §8d step (c));
    /// null until a registrar table is installed.
    pub descriptor: u64,
    /// Bit 0 (`RAW_FLAG_FRONTEND_TRAMPOLINE`): the
    /// trampolines are frontend-emitted synthetic jobs,
    /// not the typed adapter closures. Trace capture
    /// then goes through the raw trace hook instead of
    /// the `call_fn` wrapper.
    pub flags: u64,
}

pub const RAW_FLAG_FRONTEND_TRAMPOLINE: u64 = 1;
/// Byte offset of the binding entry inside the caller
/// cell allocation (see `RawBinding`).
pub const BINDING_ENTRY_OFFSET: usize = 24;

/// Call trampoline ABI: unpack the caller argument tuple
/// at `args` into the callee action's split-argument
/// ABI and call it on `instance` (family callees also
/// receive `index`). `args` and `out` are always
/// valid pointers (unit values use a dummy slot).
/// Returns the action's fault code (0 = ok). `entry` is
/// the `BindingEntry` address (raw fields at +0).
pub type RawCallTrampoline = unsafe extern "C" fn(
    instance: u64,
    index: u64,
    args: u64,
    out: u64,
    desc: u64,
    entry: u64,
) -> i32;
/// Rdy trampoline ABI: 1 = ready, 0 = not ready,
/// negative = fault code negated.
pub type RawRdyTrampoline =
    unsafe extern "C" fn(instance: u64, index: u64, desc: u64, entry: u64) -> i32;
/// Dispatch hook pre-call: returns an opaque state word
/// handed to the matching post hook.
pub type RawHookPre =
    unsafe extern "C" fn(ctx: u64, entry: u64, args: u64) -> u64;
/// Dispatch hook post-call.
pub type RawHookPost =
    unsafe extern "C" fn(ctx: u64, entry: u64, state: u64, ret: u64);

/// Exec trampoline ABI for once/commit actions (batch
/// 9c): run the action on `instance`, return its fault
/// code. Uniform across actions so tick over descriptor
/// tables needs no per-action signature knowledge.
pub type RawExecFn = unsafe extern "C" fn(instance: u64, desc: u64) -> i32;

/// One field in a table-driven registration descriptor
/// (batch 9c). `offset`/`size` are canonical-layout
/// values (`u64::MAX`/`0` when the frontend could not
/// cover the type); `shape_len` is 0 when the length is
/// a registration-time value (vec shapes).
#[doc(hidden)]
pub struct RawFieldDesc {
    pub name: &'static str,
    pub class: &'static str,
    pub vis: Option<&'static str>,
    pub shape: &'static str,
    pub shape_len: u64,
    pub offset: u64,
    pub size: u64,
    pub batch: bool,
    pub paired_state: Option<&'static str>,
}

/// One once/commit action in a registration descriptor.
/// `summary` entries are encoded slot/string refs
/// (`set_writes:field@3`, `field_reads:name`,
/// `helper_call:field:descriptor-path`, ...), the
/// frontend-derived summary before helper charging.
#[doc(hidden)]
pub struct RawActionDesc {
    pub name: &'static str,
    pub kind: &'static str,
    pub exec: Option<RawExecFn>,
    pub summary: &'static [&'static str],
}

/// One callee/latency method in a registration
/// descriptor. Trampolines are null when the frontend
/// trampoline did not compile (typed adapter serves).
#[doc(hidden)]
pub struct RawMethodDesc {
    pub name: &'static str,
    pub family: bool,
    pub vis: Option<&'static str>,
    pub latency_cycles: u64,
    pub latency_kind: Option<&'static str>,
    pub call: Option<RawCallTrampoline>,
    pub rdy: Option<RawRdyTrampoline>,
    /// Latency advance/clear trampolines (batch 10b):
    /// uniform ABI with the raw `LatencyState` pointer
    /// in the instance slot. `None` for non-latency
    /// methods and when synthesis did not compile.
    pub advance_fn: Option<RawExecFn>,
    pub clear_fn: Option<RawExecFn>,
    /// Latency response geometry (batch 11c): canonical
    /// resp size/align, ring entry stride, payload
    /// offset within an entry. Zero for non-latency
    /// methods / uncovered resp layout.
    pub resp_size: u64,
    pub resp_align: u64,
    pub entry_stride: u64,
    pub payload_off: u64,
    /// Trace leaf tables (batch 10c): argument leaves
    /// (path relative to the method scope, offsets
    /// relative to the argument tuple), return leaves
    /// (path under `ret`, offsets relative to the
    /// return value), and latency response leaves
    /// (path under `resp`, offsets relative to the
    /// response value; empty for non-latency methods).
    /// Empty when the frontend could not cover a type
    /// (typed trace metadata then serves).
    pub arg_leaves: &'static [RawTraceLeaf],
    pub ret_leaves: &'static [RawTraceLeaf],
    pub resp_leaves: &'static [RawTraceLeaf],
    pub summary: &'static [&'static str],
    pub guard_summary: &'static [&'static str],
}

/// One `#[caller]` field in a registration descriptor.
/// `elems` is 0 for vec shapes (registration-time
/// length); `stride` is the caller handle size (16).
#[doc(hidden)]
pub struct RawCallerFieldDesc {
    pub name: &'static str,
    pub offset: u64,
    pub elems: u64,
    pub stride: u64,
}

/// One reset/auto-commit/clear hook operation in a
/// registration descriptor, in registration order.
#[doc(hidden)]
pub struct RawHookDesc {
    pub op: &'static str,
    pub field: &'static str,
    pub shape: &'static str,
    pub paired: Option<&'static str>,
}

/// One probe in a registration descriptor (batch
/// 10b). Trampolines are the uniform exec ABI on the
/// component instance: sample evaluates the probe
/// expression/target and stores into the raw probe
/// cell; apply writes a held force into the target
/// (rw only, null otherwise); clear_force drops the
/// held force. Null when synthesis did not compile
/// (typed closures serve).
#[doc(hidden)]
pub struct RawProbeDesc {
    pub name: &'static str,
    pub layer: &'static str,
    pub rw: bool,
    pub apply_at_end: bool,
    pub sample_fn: Option<RawExecFn>,
    pub apply_fn: Option<RawExecFn>,
    pub clear_force_fn: Option<RawExecFn>,
}

/// One trace leaf in a descriptor trace table (batch
/// 10c): the data form of derive `describe_dispatch` /
/// `sample_dispatch` for one flattened signal.
/// `path` is dot-joined segments relative to the
/// section/method scope, with `{0}`/`{1}`/... repeat
/// placeholders substituted per element (empty path =
/// the scope itself). `offset`/`byte_len` locate the
/// value bytes relative to the element/value base.
/// `mode`: 0 = little-endian integer bits (low
/// `width` bits), 1 = big-endian byte image (opaque
/// fallback, MSB byte first), 2 = enum tag mapped
/// through `tag_map` (discriminants in declaration
/// order; sample is the variant index), 3 = flag byte
/// == 1, 4 = flag byte != 0, 5 = constant x,
/// 6 = conditional little-endian, 7 = conditional
/// big-endian. Conditional leaves x-fill unless every
/// condition in `conds` holds: `(offset, value, kind)`
/// with kind 0 = byte == value, 1 = byte != value,
/// 2 = u32 tag == value, 3 = u64 word > value
/// (batch written count vs entry index). `kind`:
/// 0 Logic, 1 Bit,
/// 2 Signed, 3 Enum (`enum_names` in declaration
/// order).
#[doc(hidden)]
pub struct RawTraceLeaf {
    pub path: &'static str,
    pub width: u32,
    pub kind: u8,
    pub enum_names: &'static [&'static str],
    pub offset: u64,
    pub byte_len: u64,
    pub mode: u8,
    pub conds: &'static [(u64, i64, u8)],
    pub tag_map: &'static [i64],
}

/// One repeat dimension of a trace section: `count`
/// elements at `stride` bytes; the path placeholder
/// is the dimension index. `count == u64::MAX` marks
/// the vec dimension (count frozen from the live vec
/// length at trace start).
#[doc(hidden)]
pub struct RawTraceRepeat {
    pub count: u64,
    pub stride: u64,
}

/// One traced-field section in a descriptor (batch
/// 10c). `repeat_kind`: 0 = single (element base =
/// instance + `base_offset`), 1 = fixed repeats
/// (element base adds sum of index*stride), 2 = vec
/// (element base = vec data pointer read at instance
/// + `base_offset` + 8, length word at +16; count
/// frozen at trace start, later shrink x-fills,
/// growth is ignored), 3 = pending batch entries
/// (fixed repeats; entry leaves x-fill unless the
/// written word at instance + `aux_offset` exceeds
/// the entry index).
#[doc(hidden)]
pub struct RawTraceField {
    pub name: &'static str,
    pub class: &'static str,
    pub repeat_kind: u8,
    pub base_offset: u64,
    pub aux_offset: u64,
    pub repeats: &'static [RawTraceRepeat],
    pub leaves: &'static [RawTraceLeaf],
}

/// Arena Sim header (batch 10d): the repr(C) layout a
/// host driver (JS wasm / C-ld native) constructs and
/// ticks without the typed `Sim` facade. All words
/// u64. `comps` points at `comp_count` `RawArenaComp`
/// rows; `schedule` at `schedule_len` action indices
/// (into the concatenated descriptor action tables,
/// in registration order) for the serial tick;
/// `cycle` is the tick counter. Elaborate (schedule
/// construction + checks) runs in the frontend over
/// the same descriptor tables (pure elab core), so
/// the host only executes: reset hooks, then per
/// cycle the scheduled exec trampolines with
/// auto-commit/clear phases, probe/latency
/// trampolines at their phase points, and trace
/// sampling from the leaf tables.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct RawSimHeader {
    pub magic: u64,
    pub version: u64,
    pub cycle: u64,
    pub comp_count: u64,
    pub comps: u64,
    pub schedule_len: u64,
    pub schedule: u64,
    pub seed: u64,
}

/// One arena component row: instance pointer,
/// descriptor pointer, layout descriptor pointer,
/// instance-name string (ptr/len).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct RawArenaComp {
    pub instance: u64,
    pub descriptor: u64,
    pub layouts: u64,
    pub name_ptr: u64,
    pub name_len: u64,
}

pub const RAW_SIM_MAGIC: u64 = 0x5241_5443_4845_5401; // "RATCHET\x01"
pub const RAW_SIM_VERSION: u64 = 1;

/// Table-driven registration descriptor for one
/// component (batch 9c): the frontend-metadata form of
/// what derive-generated `cl_register` /
/// `cl_register_actions` register as typed closures.
/// Dual-registered beside the typed registrar and
/// differentially checked at elaboration; tick /
/// elaborate over tables consume it in later batches.
/// `name` is the base type name (typed registrar name);
/// `mangled` is the frontend specialization name.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct RawCompDesc {
    pub name: &'static str,
    pub mangled: &'static str,
    pub synth: &'static str,
    /// Canonical instance size in bytes (batch 10f:
    /// generic add_named copies the constructed value
    /// into arena storage of this size; 0 = uncovered,
    /// per-component shim serves).
    pub instance_size: u64,
    pub fields: &'static [RawFieldDesc],
    pub actions: &'static [RawActionDesc],
    pub methods: &'static [RawMethodDesc],
    pub caller_fields: &'static [RawCallerFieldDesc],
    pub reset: &'static [RawHookDesc],
    pub auto_commit: &'static [RawHookDesc],
    pub clear: &'static [RawHookDesc],
    /// Frontend-synthesized hook trampolines (batch
    /// 10a), same uniform ABI as exec trampolines:
    /// `__cl_hooktramp_<Comp>_reset` / `_auto_commit` /
    /// `_clear`, synthesized from the HookOp lists
    /// above. `None` when synthesis did not compile
    /// (the typed hook closure then serves).
    pub reset_fn: Option<RawExecFn>,
    pub auto_commit_fn: Option<RawExecFn>,
    pub clear_fn: Option<RawExecFn>,
    pub probes: &'static [RawProbeDesc],
    /// Trace leaf sections (batch 10c): one section
    /// per traced field part (vec/batch fields get a
    /// repeat section; a batch also gets its `len`
    /// section), differentially checked against the
    /// typed describe at elaboration and interpreted
    /// for sampling in place of the typed sample
    /// closures. Empty when uncovered.
    pub trace_fields: &'static [RawTraceField],
    /// Stub fault reporter (`__cl_fault_panic`): raw
    /// exec trampolines return fault codes; tick
    /// reports them through here so messages match the
    /// typed path. `None` in hand-built descriptors.
    pub fault_panic: Option<unsafe extern "C-unwind" fn(i32) -> !>,
}

/// One binding entry: raw dispatch fields first (fixed
/// ABI offsets), then the typed fields elaboration,
/// tracing, taps, and latency still consume. `repr(C)`
/// pins the raw prefix; the typed tail layout is
/// Rust-internal.
#[repr(C)]
#[doc(hidden)]
pub struct BindingEntry<A, R> {
    pub raw: RawBinding,
    pub target: Option<Target>,
    pub rdy_fn: Option<Rc<dyn Fn() -> bool>>,
    pub call_fn: Option<Rc<dyn Fn(A) -> R>>,
    /// Type-erased call path for the C ABI facade. `None` for callers
    /// bound through the typed `bind` path; `call_raw` requires this
    /// path and panics when it is absent.
    pub raw_call_fn: Option<Rc<dyn Fn(*const u8, *mut u8)>>,
    pub declared: Option<DeclaredSummary>,
    /// Interface contract this caller was bound under (§3 API/impl),
    /// via `bind_contract`; elaboration re-checks the bound against
    /// the registered method summary.
    pub contract: Option<ContractInfo>,
    /// Argument/return trace metadata from the bound `MethodRef`
    /// (§9.1); `None` until bound.
    pub trace_meta: Option<MethodTraceMeta<A, R>>,
    /// Latency response trace metadata (`resp_valid`/`resp`) for a
    /// bound `LatencyCaller`; `None` for ordinary callers.
    pub latency_trace: Option<LatencyTraceMeta>,
    /// Original `call_fn` while a trace wrapper is installed;
    /// restored by `trace_finish`, so the untraced call path is
    /// literally the pre-tracing one.
    pub trace_orig_call_fn: Option<Rc<dyn Fn(A) -> R>>,
    /// Boxed raw trace-hook context (capture/gate/sample
    /// closures) while the raw trace hook is installed;
    /// keeps `raw.trace_ctx` alive.
    pub trace_hook_ctx: Option<Rc<dyn std::any::Any>>,
    /// Monitor tap queues (ratchet-verify MVP §9); empty = untapped,
    /// call path unchanged. Installed by `Sim::tap`, removed when
    /// the `TapReceiver` drops.
    pub taps: Vec<TapRecorder<A, R>>,
    /// Latency response state for a bound `LatencyCaller<A, R>`
    /// (type-erased: the inner caller is `Caller<A, ()>`, which
    /// does not name the response type). Installed by
    /// `bind_latency`; `None` for ordinary callers.
    pub latency_resp_state: Option<Rc<dyn std::any::Any>>,
    /// Latency binding info for a bound `LatencyCaller`;
    /// installed by `bind_latency`, `None` otherwise.
    pub latency_info: Option<Rc<RefCell<Option<crate::latency::LatencyInfo>>>>,
}

/// Historical name for the binding entry.
#[doc(hidden)]
pub type CallerInner<A, R> = BindingEntry<A, R>;

impl<A, R> BindingEntry<A, R> {
    pub fn unbound() -> Self {
        BindingEntry {
            raw: RawBinding { index: -1, ..RawBinding::default() },
            target: None,
            rdy_fn: None,
            call_fn: None,
            raw_call_fn: None,
            declared: None,
            contract: None,
            trace_meta: None,
            latency_trace: None,
            trace_orig_call_fn: None,
            trace_hook_ctx: None,
            taps: Vec::new(),
            latency_resp_state: None,
            latency_info: None,
        }
    }

    /// Record a (re)bind in the raw fields: bound flag,
    /// target ids, generation bump, and the typed
    /// adapter trampolines (frontend trampolines replace
    /// them via `Caller::__cl_install_raw`). Stale hook
    /// and descriptor words from a previous binding are
    /// cleared; taps are asserted empty by the caller.
    pub fn __cl_raw_bind(&mut self, sim: u64, comp: usize, index: Option<usize>)
    where
        A: 'static,
        R: 'static,
    {
        let epoch = self.raw.epoch + 1;
        self.raw = RawBinding {
            bound: 1,
            epoch,
            index: index.map(|i| i as i64).unwrap_or(-1),
            sim,
            comp: comp as u64,
            arg_size: std::mem::size_of::<A>() as u64,
            ret_size: std::mem::size_of::<R>() as u64,
            call_trampoline: raw_call_adapter::<A, R> as *const () as usize as u64,
            rdy_trampoline: raw_rdy_adapter::<A, R> as *const () as usize as u64,
            ..RawBinding::default()
        };
        self.trace_hook_ctx = None;
    }
}

/// Typed adapter call trampoline: a caller bound only
/// through the typed path still dispatches through the
/// raw entry, invoking the typed `call_fn` (which the
/// trace wrapper may wrap — hence no raw trace hook on
/// this path). Taps are recorded by the raw tap hook
/// around it, exactly once.
unsafe extern "C" fn raw_call_adapter<A, R>(
    _instance: u64,
    _index: u64,
    args: u64,
    out: u64,
    _desc: u64,
    entry: u64,
) -> i32 {
    // SAFETY: entry is the BindingEntry<A, R> address the
    // dispatching caller read its raw fields from; no
    // RefCell borrow of the cell is held across dispatch.
    let e = unsafe { &*(entry as *const BindingEntry<A, R>) };
    let f = e
        .call_fn
        .clone()
        .expect("raw dispatch on a caller without a call_fn");
    // SAFETY: args points at a canonical-layout A (the
    // compiled dispatch contract); the temp is not
    // dropped by compiled code, so the move is exact.
    let a = unsafe { std::ptr::read(args as *const A) };
    let r = f(a);
    if out != 0 {
        // SAFETY: out points at ret_size writable bytes.
        unsafe { std::ptr::write(out as *mut R, r) };
    }
    0
}

unsafe extern "C" fn raw_rdy_adapter<A, R>(
    _instance: u64,
    _index: u64,
    _desc: u64,
    entry: u64,
) -> i32 {
    // SAFETY: see raw_call_adapter.
    let e = unsafe { &*(entry as *const BindingEntry<A, R>) };
    match &e.rdy_fn {
        Some(f) => {
            if f() {
                1
            } else {
                0
            }
        }
        None => -10,
    }
}

/// Raw tap hook pre: clone args into every tap's
/// finisher. State is a boxed `Vec` of finishers.
#[doc(hidden)]
pub unsafe extern "C" fn raw_tap_pre<A, R>(ctx: u64, entry: u64, args: u64) -> u64 {
    let _ = ctx;
    // SAFETY: entry/args per the dispatch contract.
    let e = unsafe { &*(entry as *const BindingEntry<A, R>) };
    let a = unsafe { &*(args as *const A) };
    let finishers: Vec<Box<dyn FnOnce(&R)>> = e.taps.iter().map(|t| t(a)).collect();
    Box::into_raw(Box::new(finishers)) as u64
}

#[doc(hidden)]
pub unsafe extern "C" fn raw_tap_post<A, R>(ctx: u64, entry: u64, state: u64, ret: u64) {
    let _ = (ctx, entry);
    if state == 0 {
        return;
    }
    // SAFETY: state came from raw_tap_pre; ret points at
    // the canonical-layout return value (unit returns
    // pass a valid dummy pointer from dispatch).
    type Finishers<R> = Vec<Box<dyn FnOnce(&R)>>;
    let finishers = unsafe { Box::from_raw(state as *mut Finishers<R>) };
    let r = unsafe { &*(ret as *const R) };
    for finish in *finishers {
        finish(r);
    }
}

/// A caller interface field (§3): holds the callee interface of another
/// component, connected with `bind`. Cloneable: a clone is the same
/// interface (forwarding / testbench exposure); clones share binding
/// state. `A` is the argument type (`()` for none), `R` the return type.
///
/// Layout is the frontend canonical ABI layout: the binding
/// entry cell pointer at offset 0 and an epoch word at
/// offset 8 (16 bytes total, batch 9a). `bind` stamps the
/// epoch word with the entry generation; clones made before
/// binding keep the older word and share the entry, so
/// dispatch reads the generation from the entry, not here.
#[repr(C)]
pub struct Caller<A, R> {
    #[doc(hidden)]
    pub inner: Rc<RefCell<CallerInner<A, R>>>,
    #[doc(hidden)]
    pub epoch: u64,
}

impl<A, R> Clone for Caller<A, R> {
    fn clone(&self) -> Self {
        Caller { inner: self.inner.clone(), epoch: self.epoch }
    }
}

impl<A, R> Caller<A, R> {
    pub fn unbound() -> Self {
        Caller {
            inner: Rc::new(RefCell::new(BindingEntry::unbound())),
            epoch: 0,
        }
    }

    pub fn is_bound(&self) -> bool {
        self.inner.borrow().target.is_some()
    }

    /// Address of this caller's binding entry (raw fields
    /// at +0). Compiled dispatch computes the same
    /// address as cell + `BINDING_ENTRY_OFFSET`.
    #[doc(hidden)]
    pub fn __cl_entry_ptr(&self) -> *mut u8 {
        // SAFETY: Rc::as_ptr addresses the live cell.
        unsafe { (*Rc::as_ptr(&self.inner)).as_ptr() as *mut u8 }
    }

    /// Snapshot of the raw dispatch fields.
    #[doc(hidden)]
    pub fn __cl_raw(&self) -> RawBinding {
        self.inner.borrow().raw
    }

    /// Install frontend-emitted trampolines into the raw
    /// entry (stub bind shim, batch 9b): instance
    /// pointer, call/rdy trampoline addresses (wasm
    /// table indices), layout descriptor, canonical
    /// arg/ret sizes, and the target registration
    /// descriptor (0 until the registrar table lands).
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn __cl_install_raw(
        &self,
        instance: u64,
        call_trampoline: u64,
        rdy_trampoline: u64,
        desc: u64,
        arg_size: u64,
        ret_size: u64,
        descriptor: u64,
    ) {
        let mut inner = self.inner.borrow_mut();
        inner.raw.instance = instance;
        inner.raw.call_trampoline = call_trampoline;
        inner.raw.rdy_trampoline = rdy_trampoline;
        inner.raw.desc = desc;
        inner.raw.arg_size = arg_size;
        inner.raw.ret_size = ret_size;
        inner.raw.descriptor = descriptor;
        inner.raw.flags |= RAW_FLAG_FRONTEND_TRAMPOLINE;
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

    /// Type-erased transfer used by the C ABI facade. The caller must
    /// pass pointers to values of the bound argument/return types; the
    /// binding owns the copy/move semantics. Panics if the caller was
    /// not bound through the raw path.
    pub fn call_raw(&self, args: *const u8, ret: *mut u8) {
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
            .raw_call_fn
            .clone()
            .expect("call_raw on a caller without a raw binding");
        f(args, ret);
    }

    /// Atomic test-and-transfer: if `rdy()`, execute and return
    /// `Some(retval)`; otherwise no side effects and `None`.
    /// (Spec: `bool` for unit methods, `Option<Ret>` otherwise;
    /// this encoding returns `Option<R>` uniformly.)
    /// Canonical-layout variant used by frontend stub bodies.
    pub fn try_call_canon(&self, args: A) -> ClOpt<R> {
        self.try_call(args).into()
    }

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

#[cfg(test)]
mod canonical_layout_tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    /// The frontend canonical ABI layout
    /// (docs/FRONTEND_RUNTIME_EMIT.md): slot payload at 0,
    /// flags after it; caller/handle words as documented.
    #[test]
    fn slot_layouts() {
        assert_eq!(size_of::<Pending<u64>>(), 16);
        assert_eq!(offset_of!(Pending<u64>, valid), 8);
        assert_eq!(offset_of!(Pending<u64>, consumed), 9);
        assert_eq!(size_of::<Pending<u8>>(), 3);
        assert_eq!(align_of::<Pending<u8>>(), 1);
        assert_eq!(offset_of!(Pending<u8>, valid), 1);
        assert_eq!(size_of::<Next<u64>>(), 16);
        assert_eq!(offset_of!(Next<u64>, valid), 8);
        assert_eq!(size_of::<Poison<u32>>(), 8);
        assert_eq!(offset_of!(Poison<u32>, init), 4);
        // Batch: entries, then len/written at align_up(end, 8).
        assert_eq!(size_of::<PendingBatch<u8, 3>>(), 24);
        assert_eq!(offset_of!(PendingBatch<u8, 3>, len), 8);
        assert_eq!(offset_of!(PendingBatch<u8, 3>, written), 16);
        assert_eq!(size_of::<PendingBatch<u64, 4>>(), 48);
        assert_eq!(offset_of!(PendingBatch<u64, 4>, len), 32);
        assert_eq!(align_of::<PendingBatch<u8, 3>>(), 8);
    }

    #[test]
    fn handle_layouts() {
        assert_eq!(size_of::<Caller<u64, u64>>(), 16);
        assert_eq!(offset_of!(Caller<u64, u64>, epoch), 8);
        assert_eq!(size_of::<crate::latency::LatencyCaller<u64, u64>>(), 16);
        assert_eq!(size_of::<crate::probe::Probe<u64>>(), 16);
    }

    #[test]
    fn slot_valid_byte_encoding() {
        // 2 = invalid, no payload to trace; 0 = invalid with
        // stale payload; 1 = valid.
        let mut p = Pending::<u64>::new();
        assert!(!p.valid());
        assert!(p.__cl_trace_payload().is_none());
        p.set(7);
        assert!(p.valid());
        assert_eq!(p.consume(), 7);
        p.__cl_clear_consumed();
        assert!(!p.valid());
        assert_eq!(p.__cl_trace_payload(), Some(&7));
        p.__cl_invalidate();
        assert!(p.__cl_trace_payload().is_none());
        let mut n = Next::<u64>::new();
        assert!(n.__cl_trace_payload().is_none());
        n.set(3);
        n.__cl_clear();
        assert!(!n.valid());
        assert_eq!(n.__cl_trace_payload(), Some(&3));
        n.__cl_invalidate();
        assert!(n.__cl_trace_payload().is_none());
    }
    #[test]
    fn binding_entry_layout_and_adapter_dispatch() {
        // RawBinding ABI offsets (batch 9a).
        assert_eq!(size_of::<RawBinding>(), 176);
        assert_eq!(align_of::<RawBinding>(), 8);
        assert_eq!(offset_of!(RawBinding, bound), 0);
        assert_eq!(offset_of!(RawBinding, epoch), 8);
        assert_eq!(offset_of!(RawBinding, instance), 16);
        assert_eq!(offset_of!(RawBinding, call_trampoline), 24);
        assert_eq!(offset_of!(RawBinding, rdy_trampoline), 32);
        assert_eq!(offset_of!(RawBinding, desc), 40);
        assert_eq!(offset_of!(RawBinding, sim), 48);
        assert_eq!(offset_of!(RawBinding, comp), 56);
        assert_eq!(offset_of!(RawBinding, index), 64);
        assert_eq!(offset_of!(RawBinding, arg_size), 72);
        assert_eq!(offset_of!(RawBinding, ret_size), 80);
        assert_eq!(offset_of!(RawBinding, trace_ctx), 88);
        assert_eq!(offset_of!(RawBinding, tap_ctx), 112);
        assert_eq!(offset_of!(RawBinding, latency_ctx), 136);
        assert_eq!(offset_of!(RawBinding, descriptor), 160);
        assert_eq!(offset_of!(RawBinding, flags), 168);
        assert_eq!(offset_of!(BindingEntry<u64, u64>, raw), 0);

        // Entry address = cell allocation + 24, the
        // offset compiled dispatch computes.
        let caller = Caller::<u64, u64>::unbound();
        // The stored Rc word addresses the RcInner
        // allocation base (counters first), not the
        // RefCell value Rc::as_ptr returns.
        let cell = unsafe { *(&caller as *const Caller<u64, u64> as *const usize) };
        assert_eq!(caller.__cl_entry_ptr() as usize, cell + BINDING_ENTRY_OFFSET);
        assert_eq!(caller.__cl_raw().bound, 0);
        assert_eq!(caller.__cl_raw().index, -1);

        // Typed bind installs raw fields + adapter
        // trampolines; dispatch through the raw words
        // alone reaches the typed call_fn.
        {
            let mut inner = caller.inner.borrow_mut();
            inner.__cl_raw_bind(7, 3, Some(2));
            inner.rdy_fn = Some(Rc::new(|| true));
            inner.call_fn = Some(Rc::new(|a: u64| a + 1));
        }
        let raw = caller.__cl_raw();
        assert_eq!((raw.bound, raw.epoch, raw.sim, raw.comp, raw.index), (1, 1, 7, 3, 2));
        assert_eq!((raw.arg_size, raw.ret_size), (8, 8));
        assert_eq!(raw.flags & RAW_FLAG_FRONTEND_TRAMPOLINE, 0);
        let entry = caller.__cl_entry_ptr() as u64;
        let rdy: RawRdyTrampoline =
            unsafe { std::mem::transmute(raw.rdy_trampoline as usize) };
        assert_eq!(unsafe { rdy(raw.instance, 2, raw.desc, entry) }, 1);
        let call: RawCallTrampoline =
            unsafe { std::mem::transmute(raw.call_trampoline as usize) };
        let arg = 41u64;
        let mut out = 0u64;
        let code = unsafe {
            call(
                raw.instance,
                2,
                &arg as *const u64 as u64,
                &mut out as *mut u64 as u64,
                raw.desc,
                entry,
            )
        };
        assert_eq!((code, out), (0, 42));

        // Frontend install replaces trampolines and sets
        // the flag; a rebind clears both back to adapter.
        caller.__cl_install_raw(0x1000, 0x2000, 0x3000, 0x4000, 8, 8, 0x5000);
        let raw = caller.__cl_raw();
        assert_eq!(raw.instance, 0x1000);
        assert_eq!(raw.call_trampoline, 0x2000);
        assert_eq!(raw.descriptor, 0x5000);
        assert_ne!(raw.flags & RAW_FLAG_FRONTEND_TRAMPOLINE, 0);
        caller.inner.borrow_mut().__cl_raw_bind(7, 4, None);
        let raw = caller.__cl_raw();
        assert_eq!((raw.epoch, raw.comp, raw.index), (2, 4, -1));
        assert_eq!(raw.descriptor, 0);
        assert_eq!(raw.flags & RAW_FLAG_FRONTEND_TRAMPOLINE, 0);
    }
}
