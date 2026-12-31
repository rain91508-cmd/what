//! Standard CL components (§7) and the §8 worked example, written with
//! the `cl` macros. Users write no `order` blocks for them: orderings
//! come from derived edges and `vis` classes.

use ratchet::{bind, Caller, ClTrace, CompHandle, Next, Pending, Poison, Sim, TraceValue};

pub mod arbiters;
pub mod bcd_complex;
pub mod bitmanip;
pub mod booth;
pub mod chunked_mul;
pub mod const_arith;
pub mod cshake_kmac;
pub mod cordic;
pub mod counters;
pub mod crc_ecc;
pub mod crypto_rounds;
pub mod crypto_cores;
pub mod csa_prefix;
pub mod dotprod;
pub mod elastic;
pub mod fifo_flagship;
pub mod fir;
pub mod fp_addmul;
pub mod fp_divsqrt;
pub mod fp_foundation;
pub mod gearbox;
pub mod gf;
pub mod helpers;
pub mod keccak;
pub mod lfsr;
pub mod lowprec_fp;
pub mod m_unit;
pub mod ntt;
pub mod packet;
pub mod pipeline;
pub mod posit;
pub mod ram;
pub mod ram_banked;
pub mod ram_rom_ecc;
pub mod replacement;
pub mod rocket_alu;
pub mod rs;
pub mod saturating;
pub mod sync_fifo;
pub mod systolic;
pub mod latency_fpu;
use ratchet::{cl_component, cl_impl, cl_interface, ghost, spec};

// Tier 1 spec helpers (formal contract reuse): pure predicate
// definitions expanded at census time into contract predicates.
#[spec]
pub fn queue_has_room(count: u32, cap: u32) -> bool {
    count < cap
}

#[spec]
pub fn queue_nonempty(count: u32) -> bool {
    count > 0
}

// Tier 2 value spec: remaining capacity as an integer value,
// callable in contract/invariant/property arithmetic.
#[spec]
pub fn queue_room(count: u32, cap: u32) -> u32 {
    cap - count
}

#[spec]
pub fn index_in_range(idx: usize, n: usize) -> bool {
    idx < n
}

#[spec]
pub fn slot_free(valid: bool, consumed: bool) -> bool {
    !valid || consumed
}

// ============================ queue interface (§3 API/impl) ============================
//
// Named contract both queue impls below declare. Per-method summary
// bounds (ruled Q2): enq sets exactly one pending slot and makes no
// interface calls; deq may set one of two markers (pop/bypassed);
// peek is pure. vis = bypass on enq admits both the bypass impl
// (same-cycle deq) and the pipe impl (registered) — a caller that
// needs pipe timing declares its own interface with vis = pipe and
// only PipeQueueCL can implement it.
#[cl_interface]
pub trait QueueIfc<T> {
    #[callee(vis = bypass, sets = 1, consumes = 0, calls = 0, writes = 1)]
    fn enq(&mut self, msg: T);
    #[callee(sets = 2, consumes = 0, calls = 0)]
    fn deq(&mut self) -> T;
    #[callee(sets = 0, consumes = 0, calls = 0, writes = 0)]
    fn peek(&self) -> T;
}

// ============================ bus + address-map interfaces (§14) ============================
//
// Contracts for the ratchet-compose stdlib protocols (P3): the
// protocol (Down/Up/Edge negotiation) lives in ratchet-compose,
// the boundary definition lives here with the components, as
// QueueIfc does. Bounds: access stages exactly one claim and
// makes no calls (callee rule, §2); resp/resp_valid are pure. AddressMapIfc is the decode side of address-map
// allocation: pure queries over the assigned region (a device that
// does not decode its own base simply does not implement it; the
// interconnect decodes).

/// One bus access claim: byte address, write data, direction.
/// Callee bodies make no interface calls (§2), so a bus responder
/// (leaf or forwarding interconnect) stages the claim in a pending
/// slot and completes it in `#[commit]` / `#[once]`; the response
/// is polled via `resp_valid` / `resp` (SyncRam shape). A write
/// access also raises `resp_valid` as an ack (resp data unused).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub struct BusAccess<T> {
    pub addr: u64,
    pub data: T,
    pub write: bool,
}

#[cl_interface]
pub trait BusIfc<T> {
    #[callee(sets = 1, consumes = 0, calls = 0, writes = 1)]
    fn access(&mut self, req: BusAccess<T>);
    #[callee(sets = 0, consumes = 0, calls = 0, writes = 0)]
    fn resp(&self) -> T;
    #[callee(sets = 0, consumes = 0, calls = 0, writes = 0)]
    fn resp_valid(&self) -> bool;
}

#[cl_interface]
pub trait AddressMapIfc {
    #[callee(sets = 0, consumes = 0, calls = 0, writes = 0)]
    fn base(&self) -> u64;
    #[callee(sets = 0, consumes = 0, calls = 0, writes = 0)]
    fn contains(&self, addr: u64) -> bool;
}

/// Backend selection is elaboration-time cfg (ruled Q1): construct
/// picks the impl component; the elaborated design contains exactly
/// the chosen one. No post-elaboration selection exists.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QueueBackend {
    Bypass,
    Pipe,
}

// ============================ queues (§7) ============================
//
// One implementation; Pipe/Bypass differ only in `push_req`'s visibility
// class, as §7 states. Count/head/tail are maintained in `#[commit]`
// (the sole consumer of push/pop/marker), so no `#[once]` block reads
// push/pop validity — a `vis = pipe` class would otherwise sequence such
// a reader before the setter and lose the same-cycle count update.
// Double-deq is prevented by derived rdy: `deq` set-writes `pop_req`
// (state path) or `bypassed` (bypass path), so a second `deq` in the
// same cycle finds a set-write slot valid-unconsumed and is not ready.

#[cl_component(synth)]
pub struct BypassQueueCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; N],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub count: u32,
    #[pending]
    pub push_req: Pending<T>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
    #[pending(vis = bypass)]
    pub bypassed: Pending<()>,
    /// Tier 2 ghost history: accepted enq minus accepted
    /// deq. Formal-only: not in SV/FST/KDB, never read by
    /// model code; the boundary invariant is
    /// hist == count + pending-enq - pending-deq (accepted
    /// but uncommitted operations adjust occupancy).
    #[ghost(default = 0)]
    pub hist: i64,
}

impl<T: Copy + TraceValue + 'static, const N: usize> BypassQueueCL<T, N> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl(implements = QueueIfc<T>)]
impl<T: Copy + TraceValue + 'static, const N: usize> BypassQueueCL<T, N> {
    #[callee(rdy = self.count < N as u32, vis = bypass)]
    #[total]
    #[requires(queue_has_room(self.count, N as u32))]
    #[ensures(ok && post(self.push_req.valid()) && post(self.hist) == self.hist + 1 && queue_room(self.count, N as u32) >= 1)]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
        ghost!(self.hist += 1);
    }

    #[callee(rdy = self.count > 0 || (self.push_req.valid() && !self.bypassed.valid()))]
    #[total]
    #[requires(queue_nonempty(self.count))]
    #[ensures(ok && post(self.pop_req.valid()) && post(self.hist) == self.hist - 1)]
    pub fn deq(&mut self) -> T {
        ghost!(self.hist -= 1);
        if self.count == 0 {
            self.bypassed.set(());
            self.push_req.peek()
        } else {
            self.pop_req.set(());
            self.data[self.head as usize].get()
        }
    }

    #[callee(rdy = self.count > 0 || (self.push_req.valid() && !self.bypassed.valid()))]
    pub fn peek(&self) -> T {
        if self.count == 0 {
            self.push_req.peek()
        } else {
            self.data[self.head as usize].get()
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.pop_req.valid() {
            self.pop_req.consume();
            self.head = (self.head + 1) % N as u32;
            self.count -= 1;
        }
        if self.push_req.valid() {
            let v = self.push_req.consume();
            if self.bypassed.valid() {
                // Bypassed value never enters #[state].
                self.bypassed.consume();
            } else {
                self.data[self.tail as usize].set(v);
                self.tail = (self.tail + 1) % N as u32;
                self.count += 1;
            }
        }
    }
}

#[cl_component(synth)]
pub struct PipeQueueCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; N],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub count: u32,
    #[pending]
    pub push_req: Pending<T>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
    #[pending(vis = bypass)]
    pub bypassed: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize> PipeQueueCL<T, N> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl(implements = QueueIfc<T>)]
impl<T: Copy + TraceValue + 'static, const N: usize> PipeQueueCL<T, N> {
    #[callee(rdy = self.count < N as u32, vis = pipe)]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    #[callee(rdy = self.count > 0)]
    #[requires(true)]
    #[ensures(ok == (self.count > 0))]
    pub fn deq(&mut self) -> T {
        self.pop_req.set(());
        self.data[self.head as usize].get()
    }

    #[callee(rdy = self.count > 0)]
    pub fn peek(&self) -> T {
        self.data[self.head as usize].get()
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.pop_req.valid() {
            self.pop_req.consume();
            self.head = (self.head + 1) % N as u32;
            self.count -= 1;
        }
        if self.push_req.valid() {
            let v = self.push_req.consume();
            if self.bypassed.valid() {
                // Bypassed value never enters #[state].
                self.bypassed.consume();
            } else {
                self.data[self.tail as usize].set(v);
                self.tail = (self.tail + 1) % N as u32;
                self.count += 1;
            }
        }
    }
}

// NormalQueueCL: pipe data path, but enq's guard is a non-trivial
// state+pending expression — a full queue still accepts when a pop is
// pending this cycle. rdy is §3's derived formula evaluated at the call
// point; there is no separately computed rdy.

#[cl_component(synth)]
pub struct NormalQueueCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; N],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub count: u32,
    #[pending]
    pub push_req: Pending<T>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
    #[pending(vis = bypass)]
    pub bypassed: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize> NormalQueueCL<T, N> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> NormalQueueCL<T, N> {
    #[callee(rdy = self.count < N as u32 || self.pop_req.valid(), vis = pipe)]
    #[requires(true)]
    #[ensures(ok == (self.count < N as u32 || self.pop_req.valid()))]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    #[callee(rdy = self.count > 0)]
    #[requires(true)]
    #[ensures(ok == (self.count > 0))]
    pub fn deq(&mut self) -> T {
        self.pop_req.set(());
        self.data[self.head as usize].get()
    }

    #[callee(rdy = self.count > 0)]
    pub fn peek(&self) -> T {
        self.data[self.head as usize].get()
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.pop_req.valid() {
            self.pop_req.consume();
            self.head = (self.head + 1) % N as u32;
            self.count -= 1;
        }
        if self.push_req.valid() {
            let v = self.push_req.consume();
            if self.bypassed.valid() {
                // Bypassed value never enters #[state].
                self.bypassed.consume();
            } else {
                self.data[self.tail as usize].set(v);
                self.tail = (self.tail + 1) % N as u32;
                self.count += 1;
            }
        }
    }
}

// ============================ IncrStage (§8) ============================

#[cl_component(synth)]
pub struct IncrStage {
    #[state(default = 0)]
    pub val: u64,
    #[pending]
    pub req: Pending<u64>,
    #[pending(vis = bypass)]
    pub out: Pending<u64>,
    #[next]
    pub val_next: Next<u64>,
    #[caller]
    pub send: Caller<u64, ()>,
}

impl IncrStage {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl IncrStage {
    // rdy derived: req invalid-or-consumed (§3). vis = bypass sequences
    // the producer before up_process: processed this cycle.
    #[callee(vis = bypass)]
    #[requires(true)]
    #[ensures(ok == (!self.req.valid() || self.req.consumed()))]
    pub fn recv_req(&mut self, msg: u64) {
        self.req.set(msg);
    }

    #[once]
    pub fn up_process(&mut self) {
        if self.req.valid() && !self.out.valid() {
            let v = self.req.consume() + 1;
            self.out.set(v);
            self.val_next.set(v);
        }
        // else: req holds the request; recv_req's derived rdy falls.
    }

    #[once]
    pub fn up_send(&mut self) {
        if self.out.valid() && self.send.try_call(self.out.peek()).is_some() {
            self.out.consume();
        }
        // else: held in `out` for a later cycle; nothing is lost.
    }
    // No #[commit] needed: val := val_next auto-commits (§1).
}

// ============================ delay pipes (§7) ============================
//
// Chain: push_req (vis = pipe) -> slots[0] -> ... -> slots[D-1] (tail).
// One advance block moves values tail-to-head; it is the unique consumer
// of every slot. deq peeks the tail and sets a `taken` marker; advance
// consumes tail+marker at the start of the next cycle, then refills the
// tail in the same cycle — no bubble. Latency enq(cycle N) ->
// deq-ready(cycle N+D). (The spec's "chain of D pending slots" with
// head pipe / tail bypass gives D-1 by this count; the push_req slot
// plus D chain slots gives exactly D. See README spec notes.)

#[cl_component(synth)]
pub struct DelayPipeDeqCL<T: Copy + TraceValue + 'static, const D: usize> {
    #[pending(vis = pipe)]
    pub push_req: Pending<T>,
    #[pending(vis = bypass)]
    pub slots: Vec<Pending<T>>,
    #[pending(vis = pipe)]
    pub taken: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const D: usize> DelayPipeDeqCL<T, D> {
    pub fn construct() -> Self {
        assert!(
            D >= 1,
            "DelayPipeDeqCL requires D >= 1; use DelayPipeDeq0CL for D = 0"
        );
        let mut s = Self::cl_new();
        s.slots = (0..D).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const D: usize> DelayPipeDeqCL<T, D> {
    #[callee]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    #[callee(rdy = self.slots[D - 1].valid() && !self.taken.valid())]
    pub fn deq(&mut self) -> T {
        self.taken.set(());
        self.slots[D - 1].peek()
    }

    #[callee(rdy = self.slots[D - 1].valid() && !self.taken.valid())]
    pub fn peek(&self) -> T {
        self.slots[D - 1].peek()
    }

    #[once]
    pub fn advance(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
            self.slots[D - 1].consume();
        }
        let mut i = D - 1;
        while i > 0 {
            i -= 1;
            if self.slots[i].valid() && !self.slots[i + 1].valid() {
                let v = self.slots[i].consume();
                self.slots[i + 1].set(v);
            }
        }
        if self.push_req.valid() && !self.slots[0].valid() {
            let v = self.push_req.consume();
            self.slots[0].set(v);
        }
    }
}

/// D = 0: the bypass read, as BypassQueueCL (§7). Same-cycle enq->deq;
/// the marker and slot are consumed in #[commit], as in the queue, so
/// refill is ready the next cycle.
#[cl_component(synth)]
pub struct DelayPipeDeq0CL<T: Copy + TraceValue + 'static> {
    #[pending(vis = bypass)]
    pub push_req: Pending<T>,
    #[pending(vis = pipe)]
    pub taken: Pending<()>,
}

impl<T: Copy + TraceValue + 'static> DelayPipeDeq0CL<T> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static> DelayPipeDeq0CL<T> {
    #[callee]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    #[callee(rdy = self.push_req.valid() && !self.taken.valid())]
    pub fn deq(&mut self) -> T {
        self.taken.set(());
        self.push_req.peek()
    }

    #[callee(rdy = self.push_req.valid() && !self.taken.valid())]
    pub fn peek(&self) -> T {
        self.push_req.peek()
    }

    #[commit]
    pub fn up_clear(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
            self.push_req.consume();
        }
    }
}

#[cl_component(synth)]
pub struct DelayPipeSendCL<T: Copy + TraceValue + 'static, const D: usize> {
    #[pending(vis = pipe)]
    pub push_req: Pending<T>,
    #[pending(vis = bypass)]
    pub slots: Vec<Pending<T>>,
    #[pending(vis = pipe)]
    pub taken: Pending<()>,
    #[caller]
    pub send: Caller<T, ()>,
}

impl<T: Copy + TraceValue + 'static, const D: usize> DelayPipeSendCL<T, D> {
    pub fn construct() -> Self {
        assert!(
            D >= 1,
            "DelayPipeSendCL requires D >= 1; use DelayPipeSend0CL for D = 0"
        );
        let mut s = Self::cl_new();
        s.slots = (0..D).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const D: usize> DelayPipeSendCL<T, D> {
    #[callee]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    #[once]
    pub fn advance(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
            self.slots[D - 1].consume();
        }
        let mut i = D - 1;
        while i > 0 {
            i -= 1;
            if self.slots[i].valid() && !self.slots[i + 1].valid() {
                let v = self.slots[i].consume();
                self.slots[i + 1].set(v);
            }
        }
        if self.push_req.valid() && !self.slots[0].valid() {
            let v = self.push_req.consume();
            self.slots[0].set(v);
        }
    }

    #[once]
    pub fn forward(&mut self) {
        if self.slots[D - 1].valid() && !self.taken.valid() {
            if self.send.try_call(self.slots[D - 1].peek()).is_some() {
                self.taken.set(());
            }
            // else downstream not ready: tail holds, chain backs up.
        }
    }
}

/// D = 0 send pipe: forward in the enq cycle itself.
#[cl_component(synth)]
pub struct DelayPipeSend0CL<T: Copy + TraceValue + 'static> {
    #[pending(vis = bypass)]
    pub push_req: Pending<T>,
    #[pending(vis = pipe)]
    pub taken: Pending<()>,
    #[caller]
    pub send: Caller<T, ()>,
}

impl<T: Copy + TraceValue + 'static> DelayPipeSend0CL<T> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static> DelayPipeSend0CL<T> {
    #[callee]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    #[commit]
    pub fn up_clear(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
            self.push_req.consume();
        }
    }

    #[once]
    pub fn forward(&mut self) {
        if self.push_req.valid() && !self.taken.valid() {
            if self.send.try_call(self.push_req.peek()).is_some() {
                self.taken.set(());
            }
        }
    }
}

// ============================ ArbiterCL (§3) ============================

#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub enum ArbPolicy {
    FixedPriority,
    RoundRobin,
}

/// Explicit arbitration: one callee entry `recv[i]` per requester (each
/// uniquely called by its requester), one `#[once]` block selecting a
/// requester and making the single downstream call. The policy is
/// ordinary code; round-robin state is a `#[state]` field.
#[cl_component(synth)]
pub struct ArbiterCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[pending]
    pub req: Vec<Pending<T>>,
    #[state(default = 0)]
    pub rr_ptr: u32,
    #[next]
    pub rr_ptr_next: Next<u32>,
    #[caller]
    pub send: Caller<T, ()>,
    pub policy: ArbPolicy,
}

impl<T: Copy + TraceValue + 'static, const N: usize> ArbiterCL<T, N> {
    pub fn construct(policy: ArbPolicy) -> Self {
        let mut s = Self::cl_new(policy);
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> ArbiterCL<T, N> {
    #[callee(family, vis = bypass)]
    #[requires(index_in_range(idx, N as usize) && slot_free(self.req[idx].valid(), self.req[idx].consumed()))]
    // Tier 2 quantified frame: every other request slot is
    // unchanged by recv (valid/consumed), for all i in 0..N.
    #[ensures(ok && post(self.req[idx].valid()) && forall(i, 0..N, i == idx || (post(self.req[i].valid()) == self.req[i].valid() && post(self.req[i].consumed()) == self.req[i].consumed())))]
    pub fn recv(&mut self, idx: usize, msg: T) {
        self.req[idx].set(msg);
    }

    #[once]
    pub fn arbitrate(&mut self) {
        let start = match self.policy {
            ArbPolicy::FixedPriority => 0,
            ArbPolicy::RoundRobin => self.rr_ptr,
        };
        let mut k = 0u32;
        while (k as usize) < N {
            let i = ((start + k) as usize) % N;
            if self.req[i].valid() {
                if self.send.try_call(self.req[i].peek()).is_some() {
                    self.req[i].consume();
                    self.rr_ptr_next.set(((i + 1) % N) as u32);
                }
                // Selected requester holds until downstream accepts;
                // rr_ptr does not advance on a failed send.
                break;
            }
            k += 1;
        }
    }
}

// ============================ test helpers ============================

/// Sink recording received values in order. `ready` is a state field the
/// testbench may poke to model downstream backpressure.
/// Synth-marked (D1 decision 2026-12-25): the capture log is a
/// fixed 64-entry register file and capacity is readiness-enforced
/// (`count < 64`), so overflow is backpressure, never an
/// out-of-bounds log write. In SV `ready` is a reset-true register
/// (the CL poke is a testbench affordance, as with SourceCL config).
#[cl_component(synth)]
pub struct SinkCL {
    #[pending]
    pub req: Pending<u64>,
    #[state(default = true)]
    pub ready: bool,
    #[state(default = 0)]
    pub count: u64,
    #[state(default = 0)]
    pub last: u64,
    #[state(default = 0)]
    pub sum: u64,
    #[state(default = [0; 64])]
    pub log: [u64; 64],
}

impl SinkCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
    pub fn received(&self) -> Vec<u64> {
        self.log[..self.count as usize].to_vec()
    }
}

#[cl_impl]
impl SinkCL {
    #[callee(rdy = self.ready && self.count < 64)]
    #[requires(self.count < 64)]
    #[ensures(ok)]
    pub fn recv(&mut self, msg: u64) {
        self.req.set(msg);
    }

    #[commit]
    pub fn up_log(&mut self) {
        if self.req.valid() {
            let v = self.req.consume();
            self.log[self.count as usize] = v;
            self.count += 1;
            self.last = v;
            self.sum += v;
        }
    }
}

/// Source sending `base + 0, base + 1, ...` up to `limit` values,
/// retrying each until accepted.
#[cl_component(synth)]
pub struct SourceCL {
    #[state(default = 0)]
    pub cur: u64,
    #[next]
    pub cur_next: Next<u64>,
    #[caller]
    pub out: Caller<u64, ()>,
    pub base: u64,
    pub limit: u64,
}

impl SourceCL {
    pub fn construct(base: u64, limit: u64) -> Self {
        Self::cl_new(base, limit)
    }
}

#[cl_impl]
impl SourceCL {
    #[once]
    pub fn send_once(&mut self) {
        if self.cur < self.limit {
            if self.out.try_call(self.base + self.cur).is_some() {
                self.cur_next.set(self.cur + 1);
            }
        }
    }
}

// ============================ hierarchy example ============================

/// Top: SourceCL -> IncrStage -> BypassQueueCL, with the queue's deq
/// exposed to the testbench as `send`. Subcomponents are registered and
/// bound in `construct`; the exposed caller field is a forwarded
/// interface (§3 bind alias).
#[cl_component(synth)]
pub struct TopCL {
    #[caller]
    pub send: Caller<(), u64>,
    pub source: CompHandle<SourceCL>,
    pub stage: CompHandle<IncrStage>,
    pub queue: CompHandle<BypassQueueCL<u64, 4>>,
}

impl TopCL {
    pub fn construct(sim: &mut Sim, base: u64, limit: u64) -> CompHandle<TopCL> {
        let source = sim.add_named("source", SourceCL::construct(base, limit));
        let stage = sim.add_named("stage", IncrStage::construct());
        let queue = sim.add_named("queue", BypassQueueCL::<u64, 4>::construct());
        bind(
            &mut source.borrow_mut().out,
            &stage,
            IncrStage::recv_req_ref(),
        );
        bind(
            &mut stage.borrow_mut().send,
            &queue,
            BypassQueueCL::enq_ref(),
        );
        let top = sim.add_named(
            "top",
            TopCL::cl_new(source.clone(), stage.clone(), queue.clone()),
        );
        bind(&mut top.borrow_mut().send, &queue, BypassQueueCL::deq_ref());
        top
    }
}

#[cl_impl]
impl TopCL {}

pub mod param_regfile;
