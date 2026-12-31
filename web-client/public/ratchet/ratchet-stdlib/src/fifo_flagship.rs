//! Flagship synchronous FIFOs (library translation tranche item 7):
//! PULP `common_cells` `cc_fifo` / `cc_stream_fifo` and OpenTitan
//! `prim_fifo_sync`, translated to Ratchet CL.
//!
//! # Attribution / licensing (file level; not blanket MIT-OR-Apache)
//!
//! - `CcFifoCL`, `CcFifoFallThroughCL`, `CcStreamFifoCL`,
//!   `CcStreamFifoFallThroughCL` are translated from PULP
//!   `common_cells` (`src/cc_fifo.sv`, `src/cc_stream_fifo.sv`),
//!   revision `7bc4cf929b4140a340bc485cd39cb821e8fac9ed`.
//!   Copyright 2018/2020 ETH Zurich and University of Bologna.
//!   Licensed under the Solderpad Hardware License, Version 0.51
//!   (SHL-0.51); the license preamble elects Apache License 2.0
//!   terms, and this translation is redistributed under Apache-2.0
//!   with this notice retained. No MIT grant is claimed for it.
//! - `PrimFifoSyncCL`, `PrimFifoPassthroughCL` are translated from
//!   OpenTitan `prim_fifo_sync` (with `prim_fifo_sync_cnt`),
//!   revision `f23c56c786f4fa53ddcfa3e4bf976edbf3dcc7f7`.
//!   Copyright lowRISC contributors (OpenTitan project).
//!   SPDX-License-Identifier: Apache-2.0. No MIT grant is claimed.
//!
//! # Interface mapping
//!
//! One style, consistent with the stdlib queues: callee
//! `enq(msg)`, `deq() -> T`, `peek() -> T`, plus query callees for
//! the status outputs. A transfer happens iff the `try_call` is
//! `Some` that cycle. `peek` does not claim the head, so it still
//! returns the head in a cycle where `deq` also claims it (the RTL
//! `data_o`/`rdata_o` of that cycle), and is not ready exactly
//! when the output-valid signal is low. Payload `T` is opaque
//! (the SV `data_t`); `PrimFifoSyncCL` is width-parameterized
//! instead (`Bits<W>`, the SV `Width`) because
//! `OutputZeroIfEmpty` and the stale-storage `rdata_o` need a
//! concrete zero. Status queries read registered state (plus, in
//! the fall-through forms, this cycle's claimed push — see below),
//! so they return the RTL signal values at the caller's schedule
//! position for the whole cycle.
//!
//! The push staging is a `PendingBatch<T, 1>` (one push claim per
//! cycle, occupancy guard-readable); the commit drains it into
//! storage. Flush/clear is expressed through that batch: on a
//! flush/clear claim the commit drain-discards the batch (the
//! batch-clear effect — the same-cycle push is dropped, exactly
//! the RTL clear priority over the pointers/count) and resets
//! head/tail/count. A same-cycle pop still returns the head,
//! as in the RTL.
//!
//! # `cc_fifo` / `cc_stream_fifo` contract (E)
//!
//! `DEPTH >= 1` (upstream asserts `Depth > 0`; the `Depth == 0`
//! pass-through generate branch is therefore not translated —
//! instantiating `DEPTH == 0` here is a never-ready degenerate,
//! not a wire). Depth is arbitrary, not just power-of-two.
//!
//! - `full_o` / stream `ready_o`: `count == DEPTH` /
//!   `count < DEPTH`, registered state only. **No push-when-full,
//!   even with a same-cycle pop** — the pop frees the slot only
//!   from the next cycle. Simultaneous accepted push+pop (only
//!   strictly between empty and full, or fall-through below)
//!   leaves `usage_o` unchanged.
//! - Non-fall-through (`CcFifoCL`, `CcStreamFifoCL`, `enq` is
//!   `vis = pipe`): `empty_o = count == 0`, stream
//!   `valid_o = count > 0`; a push into an empty FIFO is readable
//!   the next cycle.
//! - Fall-through (`CcFifoFallThroughCL`,
//!   `CcStreamFifoFallThroughCL`, `enq` is `vis = bypass`):
//!   `empty_o = count == 0 && !push_i`, stream
//!   `valid_o = count > 0 || valid_i` — combinational in the
//!   push claim, so `empty()`/`valid()`/`peek()`/`deq()` are
//!   downstream-position observations: query them after the
//!   producer's attempt in the cycle (the derived schedule edge
//!   sequences consumer actions after the producer). A push into
//!   an empty FIFO popped the same cycle passes through and is
//!   not stored (`usage_o` stays 0); unpopped, it is stored.
//! - `usage_o` is the registered count (cycle-start value; a
//!   same-cycle push/pop does not move it until the next cycle).
//! - `flush()` (`flush_i`) and `clr()` (`clr_i`) are synchronous
//!   clear claims: pointers/count reset at the edge, same-cycle
//!   push discarded, same-cycle pop still returns the head.
//!   Upstream `clr_i` additionally zeroes the memory; that is
//!   unobservable under `empty_o` masking (`peek` is not ready
//!   while empty) and is not replicated for generic `T` —
//!   `clr()` and `flush()` are observably identical here.
//!   `cc_stream_fifo` is the ready/valid wrapper over the same
//!   core (`ready_o = !full_o`, `valid_o = !empty_o`); the two
//!   stream types carry those query names instead of
//!   `full()`/`empty()`.
//!
//! # `prim_fifo_sync` contract (E for `DEPTH >= 1`)
//!
//! `PrimFifoSyncCL<W, DEPTH, PASS, OUTPUT_ZERO, SECURE>` maps
//! upstream `Width` to `W`, `Depth` to `DEPTH`, `Pass` to
//! `PASS`, `OutputZeroIfEmpty` to `OUTPUT_ZERO`, and `Secure`
//! to `SECURE`. Note the declared order puts `DEPTH` before
//! `PASS`, unlike the upstream parameter order
//! (`Width/Pass/Depth/OutputZeroIfEmpty/Secure`).
//! `NeverClears` is not a parameter: it only asserts `clr_i`
//! stays low, so tying `clr()` unused is the same design.
//!
//! - `wready_o = count < DEPTH` (plus the under-reset gate
//!   below): **no push-when-full, even with a same-cycle pop**,
//!   in both the `Depth == 1` singleton and the general form.
//! - `PASS = true` is fall-through: `rvalid_o = count > 0 ||
//!   wvalid_i`, `rdata_o` presents `wdata_i` when empty and a
//!   push is claimed; a same-cycle pop consumes the beat without
//!   storing it. `PASS = false`: `rvalid_o = count > 0`, push
//!   readable next cycle. `enq` is `vis = bypass` in both forms
//!   (the fall-through form needs the producer-before-consumer
//!   edge); with `PASS = false` no output depends
//!   combinationally on the push, but the schedule edge remains —
//!   a timing-closure note, not an observable difference.
//! - `DEPTH >= 2` replicates the upstream **under-reset cycle**:
//!   in the first cycle after construction / `tick_reset`
//!   (`under_rst_q = 1`), `wready_o = rvalid_o = 0` and no
//!   transfer is accepted, whatever is attempted; normal
//!   operation starts the following cycle. `DEPTH == 1` has no
//!   under-reset cycle upstream and none here. This is the one
//!   place where construction state is not immediately usable,
//!   matching the RTL exactly.
//! - `clr()` is the synchronous clear: pointers/count reset at
//!   the edge, same-cycle push discarded from the queue (but
//!   still written to storage, as upstream, so the stale
//!   `rdata()` below matches), same-cycle pop still returns the
//!   head.
//! - `rdata()` is the unmasked `rdata_o` wire: head word, or the
//!   fall-through `wdata_i`, or — when empty — zero if
//!   `OUTPUT_ZERO`, else the stale storage word at the read
//!   pointer (zero before the first write; upstream storage is
//!   reset-less, so that word is `x` there and 0 here, masked by
//!   `rvalid_o = 0` either way). One masked exception: in the
//!   under-reset cycle with `PASS` and a push attempted,
//!   upstream `rdata_o` shows `wdata_i` combinationally while
//!   `rdata()` here shows zero/stale, because the rejected
//!   `enq` claim carries no data into the component;
//!   `rvalid_o = 0` masks it in both. `peek()` is the masked form:
//!   ready iff `rvalid_o`, returning `rdata_o`.
//! - `SECURE = true`: upstream duplicates the pointer counters
//!   (`prim_count`) / the singleton full bit inverted and
//!   registers a mismatch into `err_o`. Here a duplicated
//!   inverted occupancy shadow is maintained and `err()` is the
//!   registered mismatch, gated by `SECURE`. Without fault
//!   injection — for which CL has no port — `err()` is always
//!   false and behavior is identical; the fault-injection
//!   surface itself is the documented exclusion.
//! - `DEPTH == 0` upstream is a pure wire (`Pass` asserted 1,
//!   `rvalid_o = wvalid_i`, `wready_o = rready_i`, `full_o = 1`,
//!   `depth_o = 0`). A wire is not expressible as a passive CL
//!   component (acceptance would depend on a same-cycle
//!   downstream claim with nowhere to hold the beat; same ruling
//!   as the elastic registers). `PrimFifoPassthroughCL` is the
//!   **P-class** approximation, named as such: `enq` is always
//!   accepted and visible to a same-cycle `deq`/`peek`, but a
//!   beat not popped that cycle is dropped, and `wready()`
//!   cannot reflect `rready_i`. Prefer binding producer directly
//!   to consumer; use the passthrough type only where the drop
//!   semantics are intended. `PrimFifoSyncCL` with `DEPTH == 0`
//!   is a never-ready degenerate, not the wire.
//!
//! Reset is construction defaults / `Sim::tick_reset` (empty;
//! plus the under-reset cycle for `PrimFifoSyncCL` `DEPTH >= 2`);
//! the SV async active-low `rst_ni` has no separate port.
//!
//! # Equivalence judge
//!
//! Stimulus replay against the unmodified original SystemVerilog
//! (with its `cc_pkg` / `prim_*` dependencies), simulated with
//! Verilator 5.020 (`--binary --timing`; 2-state, so reset-less
//! storage reads 0 where an event simulator reads `x` — the
//! masked-`rdata` note above). 220 cycles per configuration,
//! directed fill/full-push-with-pop/drain/flush/clr phases plus
//! seeded-random phases; per-cycle stimulus and expected outputs
//! are embedded in `tests/fifo_flagship.rs` and replayed against
//! these components: `cc_fifo` FallThrough 0/1 Depth 4,
//! `cc_stream_fifo` FallThrough 0 Depth 2 / 1 Depth 4,
//! `prim_fifo_sync` Depth 4 Pass 1 OutputZero 1, Depth 4 Pass 0
//! OutputZero 0, Depth 1 Pass 1 OutputZero 1 Secure 1, Depth 1
//! Pass 0 OutputZero 0, Depth 2 Pass 1 OutputZero 0 Secure 1,
//! Depth 0 Pass 1 (passthrough, P-class checks only).
//! Directed + randomized golden-model runs and sched-seed
//! invariance in the same test file cover further depths and
//! payload types.
//!
//! Formal judge (stronger, where it closes): the component is
//! emitted to SystemVerilog with the in-tree `ratchet-sv`
//! single-component emitter and proved sequentially equivalent
//! to the unmodified original SV (read with the yosys-slang
//! frontend) by k-induction (SymbiYosys + Bitwuzla), with
//! state-correspondence invariants (count/head/tail, occupied-
//! slot data, empty claim slots) as induction hypotheses.
//! Proved: `cc_fifo` FallThrough 0/1 Depth 4; `prim_fifo_sync`
//! Depth 4 Pass 1 OutputZero 1, Depth 4 Pass 0 OutputZero 0,
//! Depth 2 Pass 1 OutputZero 0 Secure 1, Depth 1 Pass 0
//! OutputZero 0 (all Width 8). Miter caveats, exactly the
//! documented masked exceptions: stimulus is gated and
//! compares masked in the one cycle where the emitted SV's
//! under-reset window runs one cycle longer than the RTL
//! (commit-at-edge vs CL commit-first tick; the CL cycle
//! itself is replay-proved), and the unmasked `rdata_o`
//! compare excludes the under-reset fall-through word and,
//! with `OutputZeroIfEmpty = 0`, the stale word while empty
//! (reset-less storage). `cc_stream_fifo` is the same core
//! with ready/valid naming and is replay-proved; the Depth 0
//! passthrough is P-class and replay-checked only. Emission
//! note: `PrimFifoSyncCL` was emitted from a monomorphized
//! copy (`W = 8` literal) because the P1 emitter does not yet
//! specialize `Bits<W>` generic width; `CcFifoCL` emitted
//! directly. Result at landing: formal proofs pass, replay
//! and golden-model tests pass in debug and release.

use ratchet::{cl_component, cl_impl, spec, Bits, Pending, PendingBatch, Poison, TraceValue};

// Tier 1 spec helpers (formal contract reuse).
#[spec]
pub fn fifo_has_room(count: u32, cap: u32) -> bool {
    count < cap
}

#[spec]
pub fn batch_has_room(len: i64) -> bool {
    len < 1
}

#[spec]
pub fn batch_grew(pre_len: i64, post_len: i64) -> bool {
    post_len == pre_len + 1
}

/// PULP `cc_fifo` with `FallThrough = 0`. See module documentation.
#[cl_component(synth)]
pub struct CcFifoCL<T: Copy + TraceValue + 'static, const DEPTH: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; DEPTH],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub count: u32,
    #[pending]
    pub push_batch: PendingBatch<T, 1>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
    #[pending(vis = bypass)]
    pub flush_req: Pending<()>,
    #[pending(vis = bypass)]
    pub clr_req: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const DEPTH: usize> CcFifoCL<T, DEPTH> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const DEPTH: usize> CcFifoCL<T, DEPTH> {
    // Guard is registered state only: a pop claimed this cycle
    // does NOT make a full FIFO writable (upstream
    // `full_o = status_cnt_q == Depth`).
    #[callee(rdy = self.count < DEPTH as u32, vis = pipe)]
    #[total]
    #[requires(fifo_has_room(self.count, DEPTH as u32) && batch_has_room(self.push_batch.len()))]
    #[ensures(ok && batch_grew(self.push_batch.len(), post(self.push_batch.len())))]
    pub fn enq(&mut self, msg: T) {
        self.push_batch.push(msg);
    }

    #[callee(rdy = self.count > 0)]
    pub fn deq(&mut self) -> T {
        self.pop_req.set(());
        if self.count > 0 {
            self.data[self.head as usize].get()
        } else {
            // Fall-through beat (guard ensures the batch holds it).
            self.push_batch[0]
        }
    }

    /// Head presentation (`data_o` while not empty), no pop.
    #[callee(rdy = self.count > 0)]
    pub fn peek(&self) -> T {
        if self.count > 0 {
            self.data[self.head as usize].get()
        } else {
            self.push_batch[0]
        }
    }

    /// Synchronous flush claim (`flush_i`): queue cleared at the
    /// edge, same-cycle push discarded, same-cycle pop honored.
    #[callee]
    pub fn flush(&mut self) {
        self.flush_req.set(());
    }

    /// Synchronous clear claim (`clr_i`): observably identical
    /// to `flush()` (memory zeroing is masked by `empty_o`).
    #[callee]
    pub fn clr(&mut self) {
        self.clr_req.set(());
    }

    /// `usage_o`, registered count (cycle-start value).
    #[callee]
    pub fn usage(&self) -> u32 {
        self.count
    }

    /// `full_o`, registered state only.
    #[callee]
    pub fn full(&self) -> bool {
        self.count == DEPTH as u32
    }

    /// `empty_o`.
    #[callee]
    pub fn empty(&self) -> bool {
        self.count == 0
    }

    #[commit]
    pub fn up_state(&mut self) {
        let flushed = self.flush_req.try_consume().is_some();
        let cleared = self.clr_req.try_consume().is_some();
        let pop = self.pop_req.try_consume().is_some();
        let mut pushed: Option<T> = None;
        for v in self.push_batch.drain() {
            pushed = Some(v);
        }
        if flushed || cleared {
            // Batch-clear effect: the claimed push is discarded
            // from the queue. It is still written to storage, as
            // upstream `mem_n` does on flush, before the pointers
            // reset (unobservable under empty masking, kept for
            // fidelity). DEPTH >= 1 whenever a push was accepted.
            if let Some(v) = pushed {
                self.data[self.tail as usize].set(v);
            }
            self.head = 0;
            self.tail = 0;
            self.count = 0;
        } else {
            if pop {
                if self.count > 0 {
                    self.head = if self.head + 1 == DEPTH as u32 {
                        0
                    } else {
                        self.head + 1
                    };
                    self.count -= 1;
                } else {
                    // Fall-through pop: the beat passed through
                    // and is not stored.
                    pushed = None;
                }
            }
            if let Some(v) = pushed {
                self.data[self.tail as usize].set(v);
                self.tail = if self.tail + 1 == DEPTH as u32 {
                    0
                } else {
                    self.tail + 1
                };
                self.count += 1;
            }
        }
    }
}

/// PULP `cc_fifo` with `FallThrough = 1`. See module documentation.
#[cl_component(synth)]
pub struct CcFifoFallThroughCL<T: Copy + TraceValue + 'static, const DEPTH: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; DEPTH],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub count: u32,
    #[pending]
    pub push_batch: PendingBatch<T, 1>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
    #[pending(vis = bypass)]
    pub flush_req: Pending<()>,
    #[pending(vis = bypass)]
    pub clr_req: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const DEPTH: usize> CcFifoFallThroughCL<T, DEPTH> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const DEPTH: usize> CcFifoFallThroughCL<T, DEPTH> {
    // Guard is registered state only: a pop claimed this cycle
    // does NOT make a full FIFO writable (upstream
    // `full_o = status_cnt_q == Depth`).
    #[callee(rdy = self.count < DEPTH as u32, vis = bypass)]
    pub fn enq(&mut self, msg: T) {
        self.push_batch.push(msg);
    }

    #[callee(rdy = self.count > 0 || !self.push_batch.is_empty())]
    pub fn deq(&mut self) -> T {
        self.pop_req.set(());
        if self.count > 0 {
            self.data[self.head as usize].get()
        } else {
            // Fall-through beat (guard ensures the batch holds it).
            self.push_batch[0]
        }
    }

    /// Head presentation (`data_o` while not empty), no pop.
    #[callee(rdy = self.count > 0 || !self.push_batch.is_empty())]
    pub fn peek(&self) -> T {
        if self.count > 0 {
            self.data[self.head as usize].get()
        } else {
            self.push_batch[0]
        }
    }

    /// Synchronous flush claim (`flush_i`): queue cleared at the
    /// edge, same-cycle push discarded, same-cycle pop honored.
    #[callee]
    pub fn flush(&mut self) {
        self.flush_req.set(());
    }

    /// Synchronous clear claim (`clr_i`): observably identical
    /// to `flush()` (memory zeroing is masked by `empty_o`).
    #[callee]
    pub fn clr(&mut self) {
        self.clr_req.set(());
    }

    /// `usage_o`, registered count (cycle-start value).
    #[callee]
    pub fn usage(&self) -> u32 {
        self.count
    }

    /// `full_o`, registered state only.
    #[callee]
    pub fn full(&self) -> bool {
        self.count == DEPTH as u32
    }

    /// `empty_o`; combinational in the push claim when empty — query after the producer attempt.
    #[callee]
    pub fn empty(&self) -> bool {
        self.count == 0 && self.push_batch.is_empty()
    }

    #[commit]
    pub fn up_state(&mut self) {
        let flushed = self.flush_req.try_consume().is_some();
        let cleared = self.clr_req.try_consume().is_some();
        let pop = self.pop_req.try_consume().is_some();
        let mut pushed: Option<T> = None;
        for v in self.push_batch.drain() {
            pushed = Some(v);
        }
        if flushed || cleared {
            // Batch-clear effect: the claimed push is discarded
            // from the queue. It is still written to storage, as
            // upstream `mem_n` does on flush, before the pointers
            // reset (unobservable under empty masking, kept for
            // fidelity). DEPTH >= 1 whenever a push was accepted.
            if let Some(v) = pushed {
                self.data[self.tail as usize].set(v);
            }
            self.head = 0;
            self.tail = 0;
            self.count = 0;
        } else {
            if pop {
                if self.count > 0 {
                    self.head = if self.head + 1 == DEPTH as u32 {
                        0
                    } else {
                        self.head + 1
                    };
                    self.count -= 1;
                } else {
                    // Fall-through pop: the beat passed through
                    // and is not stored.
                    pushed = None;
                }
            }
            if let Some(v) = pushed {
                self.data[self.tail as usize].set(v);
                self.tail = if self.tail + 1 == DEPTH as u32 {
                    0
                } else {
                    self.tail + 1
                };
                self.count += 1;
            }
        }
    }
}

/// PULP `cc_stream_fifo` with `FallThrough = 0`. See module documentation.
#[cl_component(synth)]
pub struct CcStreamFifoCL<T: Copy + TraceValue + 'static, const DEPTH: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; DEPTH],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub count: u32,
    #[pending]
    pub push_batch: PendingBatch<T, 1>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
    #[pending(vis = bypass)]
    pub flush_req: Pending<()>,
    #[pending(vis = bypass)]
    pub clr_req: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const DEPTH: usize> CcStreamFifoCL<T, DEPTH> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const DEPTH: usize> CcStreamFifoCL<T, DEPTH> {
    // Guard is registered state only: a pop claimed this cycle
    // does NOT make a full FIFO writable (upstream
    // `full_o = status_cnt_q == Depth`).
    #[callee(rdy = self.count < DEPTH as u32, vis = pipe)]
    pub fn enq(&mut self, msg: T) {
        self.push_batch.push(msg);
    }

    #[callee(rdy = self.count > 0)]
    pub fn deq(&mut self) -> T {
        self.pop_req.set(());
        if self.count > 0 {
            self.data[self.head as usize].get()
        } else {
            // Fall-through beat (guard ensures the batch holds it).
            self.push_batch[0]
        }
    }

    /// Head presentation (`data_o` while not empty), no pop.
    #[callee(rdy = self.count > 0)]
    pub fn peek(&self) -> T {
        if self.count > 0 {
            self.data[self.head as usize].get()
        } else {
            self.push_batch[0]
        }
    }

    /// Synchronous flush claim (`flush_i`): queue cleared at the
    /// edge, same-cycle push discarded, same-cycle pop honored.
    #[callee]
    pub fn flush(&mut self) {
        self.flush_req.set(());
    }

    /// Synchronous clear claim (`clr_i`): observably identical
    /// to `flush()` (memory zeroing is masked by `empty_o`).
    #[callee]
    pub fn clr(&mut self) {
        self.clr_req.set(());
    }

    /// `usage_o`, registered count (cycle-start value).
    #[callee]
    pub fn usage(&self) -> u32 {
        self.count
    }

    /// `ready_o` (= `!full_o`), registered state only.
    #[callee]
    pub fn ready(&self) -> bool {
        self.count < DEPTH as u32
    }

    /// `valid_o` (= `!empty_o`).
    #[callee]
    pub fn valid(&self) -> bool {
        self.count > 0
    }

    #[commit]
    pub fn up_state(&mut self) {
        let flushed = self.flush_req.try_consume().is_some();
        let cleared = self.clr_req.try_consume().is_some();
        let pop = self.pop_req.try_consume().is_some();
        let mut pushed: Option<T> = None;
        for v in self.push_batch.drain() {
            pushed = Some(v);
        }
        if flushed || cleared {
            // Batch-clear effect: the claimed push is discarded
            // from the queue. It is still written to storage, as
            // upstream `mem_n` does on flush, before the pointers
            // reset (unobservable under empty masking, kept for
            // fidelity). DEPTH >= 1 whenever a push was accepted.
            if let Some(v) = pushed {
                self.data[self.tail as usize].set(v);
            }
            self.head = 0;
            self.tail = 0;
            self.count = 0;
        } else {
            if pop {
                if self.count > 0 {
                    self.head = if self.head + 1 == DEPTH as u32 {
                        0
                    } else {
                        self.head + 1
                    };
                    self.count -= 1;
                } else {
                    // Fall-through pop: the beat passed through
                    // and is not stored.
                    pushed = None;
                }
            }
            if let Some(v) = pushed {
                self.data[self.tail as usize].set(v);
                self.tail = if self.tail + 1 == DEPTH as u32 {
                    0
                } else {
                    self.tail + 1
                };
                self.count += 1;
            }
        }
    }
}

/// PULP `cc_stream_fifo` with `FallThrough = 1`. See module documentation.
#[cl_component(synth)]
pub struct CcStreamFifoFallThroughCL<T: Copy + TraceValue + 'static, const DEPTH: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; DEPTH],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub count: u32,
    #[pending]
    pub push_batch: PendingBatch<T, 1>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
    #[pending(vis = bypass)]
    pub flush_req: Pending<()>,
    #[pending(vis = bypass)]
    pub clr_req: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const DEPTH: usize> CcStreamFifoFallThroughCL<T, DEPTH> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const DEPTH: usize> CcStreamFifoFallThroughCL<T, DEPTH> {
    // Guard is registered state only: a pop claimed this cycle
    // does NOT make a full FIFO writable (upstream
    // `full_o = status_cnt_q == Depth`).
    #[callee(rdy = self.count < DEPTH as u32, vis = bypass)]
    pub fn enq(&mut self, msg: T) {
        self.push_batch.push(msg);
    }

    #[callee(rdy = self.count > 0 || !self.push_batch.is_empty())]
    pub fn deq(&mut self) -> T {
        self.pop_req.set(());
        if self.count > 0 {
            self.data[self.head as usize].get()
        } else {
            // Fall-through beat (guard ensures the batch holds it).
            self.push_batch[0]
        }
    }

    /// Head presentation (`data_o` while not empty), no pop.
    #[callee(rdy = self.count > 0 || !self.push_batch.is_empty())]
    pub fn peek(&self) -> T {
        if self.count > 0 {
            self.data[self.head as usize].get()
        } else {
            self.push_batch[0]
        }
    }

    /// Synchronous flush claim (`flush_i`): queue cleared at the
    /// edge, same-cycle push discarded, same-cycle pop honored.
    #[callee]
    pub fn flush(&mut self) {
        self.flush_req.set(());
    }

    /// Synchronous clear claim (`clr_i`): observably identical
    /// to `flush()` (memory zeroing is masked by `empty_o`).
    #[callee]
    pub fn clr(&mut self) {
        self.clr_req.set(());
    }

    /// `usage_o`, registered count (cycle-start value).
    #[callee]
    pub fn usage(&self) -> u32 {
        self.count
    }

    /// `ready_o` (= `!full_o`), registered state only.
    #[callee]
    pub fn ready(&self) -> bool {
        self.count < DEPTH as u32
    }

    /// `valid_o` (= `!empty_o`); combinational in the push claim when empty — query after the producer attempt.
    #[callee]
    pub fn valid(&self) -> bool {
        self.count > 0 || !self.push_batch.is_empty()
    }

    #[commit]
    pub fn up_state(&mut self) {
        let flushed = self.flush_req.try_consume().is_some();
        let cleared = self.clr_req.try_consume().is_some();
        let pop = self.pop_req.try_consume().is_some();
        let mut pushed: Option<T> = None;
        for v in self.push_batch.drain() {
            pushed = Some(v);
        }
        if flushed || cleared {
            // Batch-clear effect: the claimed push is discarded
            // from the queue. It is still written to storage, as
            // upstream `mem_n` does on flush, before the pointers
            // reset (unobservable under empty masking, kept for
            // fidelity). DEPTH >= 1 whenever a push was accepted.
            if let Some(v) = pushed {
                self.data[self.tail as usize].set(v);
            }
            self.head = 0;
            self.tail = 0;
            self.count = 0;
        } else {
            if pop {
                if self.count > 0 {
                    self.head = if self.head + 1 == DEPTH as u32 {
                        0
                    } else {
                        self.head + 1
                    };
                    self.count -= 1;
                } else {
                    // Fall-through pop: the beat passed through
                    // and is not stored.
                    pushed = None;
                }
            }
            if let Some(v) = pushed {
                self.data[self.tail as usize].set(v);
                self.tail = if self.tail + 1 == DEPTH as u32 {
                    0
                } else {
                    self.tail + 1
                };
                self.count += 1;
            }
        }
    }
}

/// OpenTitan `prim_fifo_sync` (`DEPTH >= 1` for the exact form;
/// see module documentation for `PASS` / `OUTPUT_ZERO` /
/// `SECURE`, the under-reset cycle, and the `DEPTH == 0` wire).
#[cl_component(synth)]
pub struct PrimFifoSyncCL<
    const W: usize,
    const DEPTH: usize,
    const PASS: bool,
    const OUTPUT_ZERO: bool,
    const SECURE: bool,
> {
    #[state(default = [Bits::<W>::ZERO; DEPTH])]
    pub data: [Bits<W>; DEPTH],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub count: u32,
    // Under-reset counter (DEPTH >= 2 upstream): the first
    // tick after construction / tick_reset is the under-reset
    // cycle. It counts 2 -> 1 -> 0 in commit because a tick
    // runs commit before the cycle actions, so the value the
    // first cycle observes is 1 (blocked) and the second
    // cycle observes 0. Guard terms gate it to DEPTH >= 2, so
    // the DEPTH == 1 singleton (no under-reset cycle
    // upstream) is unaffected.
    #[state(default = 2)]
    pub under_rst: u32,
    // SECURE duplicated inverted occupancy shadow and the
    // registered mismatch (`err_o`). Maintained regardless of
    // SECURE; `err()` gates on it. Always consistent without
    // fault injection, so `err()` is always false.
    #[state(default = 4294967295)]
    pub count_inv: u32,
    #[state(default = false)]
    pub err_q: bool,
    #[pending]
    pub push_batch: PendingBatch<Bits<W>, 1>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
    #[pending(vis = bypass)]
    pub clr_req: Pending<()>,
}

impl<
        const W: usize,
        const DEPTH: usize,
        const PASS: bool,
        const OUTPUT_ZERO: bool,
        const SECURE: bool,
    > PrimFifoSyncCL<W, DEPTH, PASS, OUTPUT_ZERO, SECURE>
{
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<
        const W: usize,
        const DEPTH: usize,
        const PASS: bool,
        const OUTPUT_ZERO: bool,
        const SECURE: bool,
    > PrimFifoSyncCL<W, DEPTH, PASS, OUTPUT_ZERO, SECURE>
{
    // `wready_o`: registered occupancy only (no push-when-full
    // even with a same-cycle pop), gated by the under-reset
    // cycle for DEPTH >= 2.
    #[callee(
        rdy = self.count < DEPTH as u32 && (DEPTH < 2 || self.under_rst == 0),
        vis = bypass
    )]
    pub fn enq(&mut self, msg: Bits<W>) {
        self.push_batch.push(msg);
    }

    // `rvalid_o` as the guard: stored head, or (PASS) this
    // cycle's claimed push falling through an empty FIFO.
    #[callee(
        rdy = (self.count > 0 || (PASS && !self.push_batch.is_empty()))
            && (DEPTH < 2 || self.under_rst == 0)
    )]
    pub fn deq(&mut self) -> Bits<W> {
        self.pop_req.set(());
        if self.count > 0 {
            self.data[self.head as usize]
        } else {
            self.push_batch[0]
        }
    }

    /// Masked head presentation: ready iff `rvalid_o`, returns
    /// `rdata_o`, does not pop.
    #[callee(
        rdy = (self.count > 0 || (PASS && !self.push_batch.is_empty()))
            && (DEPTH < 2 || self.under_rst == 0)
    )]
    pub fn peek(&self) -> Bits<W> {
        if self.count > 0 {
            self.data[self.head as usize]
        } else {
            self.push_batch[0]
        }
    }

    /// Synchronous clear claim (`clr_i`): queue cleared at the
    /// edge, same-cycle push discarded from the queue (still
    /// written to storage), same-cycle pop honored.
    #[callee]
    pub fn clr(&mut self) {
        self.clr_req.set(());
    }

    /// `wready_o` at the caller's schedule position.
    #[callee]
    pub fn wready(&self) -> bool {
        self.count < DEPTH as u32 && (DEPTH < 2 || self.under_rst == 0)
    }

    /// `rvalid_o`; with `PASS`, combinational in the push claim
    /// when empty — query after the producer attempt.
    #[callee]
    pub fn rvalid(&self) -> bool {
        (self.count > 0 || (PASS && !self.push_batch.is_empty())) && (DEPTH < 2 || self.under_rst == 0)
    }

    /// Unmasked `rdata_o` wire (see module documentation for
    /// the empty / stale-storage cases).
    #[callee]
    pub fn rdata(&self) -> Bits<W> {
        if self.count > 0 {
            self.data[self.head as usize]
        } else if PASS && !self.push_batch.is_empty() {
            self.push_batch[0]
        } else if OUTPUT_ZERO {
            Bits::<W>::ZERO
        } else if DEPTH > 0 {
            self.data[self.head as usize]
        } else {
            Bits::<W>::ZERO
        }
    }

    /// `full_o` (occupancy only; not gated by under-reset).
    #[callee]
    pub fn full(&self) -> bool {
        self.count == DEPTH as u32
    }

    /// `depth_o`, registered occupancy (cycle-start value).
    #[callee]
    pub fn depth(&self) -> u32 {
        self.count
    }

    /// `err_o`: registered SECURE mismatch; always false
    /// without fault injection (see module documentation).
    #[callee]
    pub fn err(&self) -> bool {
        self.err_q
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Registered err: mismatch of the pre-edge state.
        // (xor form, not `!self.count`: explicit bitwise complement.)
        self.err_q = SECURE && (self.count_inv != (self.count ^ 4294967295));
        let cleared = self.clr_req.try_consume().is_some();
        let pop = self.pop_req.try_consume().is_some();
        let mut pushed: Option<Bits<W>> = None;
        for v in self.push_batch.drain() {
            pushed = Some(v);
        }
        if cleared {
            // The claimed push is discarded from the queue but
            // still written to storage, as upstream, so the
            // stale `rdata()` word matches.
            if let Some(v) = pushed {
                self.data[self.tail as usize] = v;
            }
            self.head = 0;
            self.tail = 0;
            self.count = 0;
        } else {
            if pop {
                if self.count > 0 {
                    self.head = if self.head + 1 == DEPTH as u32 {
                        0
                    } else {
                        self.head + 1
                    };
                    self.count -= 1;
                } else if let Some(v) = pushed {
                    // Pass-through pop: upstream still writes
                    // storage and advances both pointers (count
                    // stays 0), which the stale `rdata()` word
                    // observes. Unlike cc_fifo fall-through,
                    // where the pointers hold.
                    self.data[self.tail as usize] = v;
                    self.head = if self.head + 1 == DEPTH as u32 {
                        0
                    } else {
                        self.head + 1
                    };
                    self.tail = if self.tail + 1 == DEPTH as u32 {
                        0
                    } else {
                        self.tail + 1
                    };
                    pushed = None;
                }
            }
            if let Some(v) = pushed {
                self.data[self.tail as usize] = v;
                self.tail = if self.tail + 1 == DEPTH as u32 {
                    0
                } else {
                    self.tail + 1
                };
                self.count += 1;
            }
        }
        self.count_inv = self.count ^ 4294967295;
        if self.under_rst > 0 {
            self.under_rst -= 1;
        }
    }
}

/// `prim_fifo_sync` `Depth == 0` pass-through wire, P-class
/// approximation (see module documentation): `enq` always
/// accepted and visible to a same-cycle `deq`/`peek`; a beat
/// not popped that cycle is dropped; `wready()` cannot reflect
/// `rready_i`. Prefer a direct producer-to-consumer binding.
#[cl_component(synth)]
pub struct PrimFifoPassthroughCL<const W: usize> {
    #[pending]
    pub push_batch: PendingBatch<Bits<W>, 1>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
}

impl<const W: usize> PrimFifoPassthroughCL<W> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<const W: usize> PrimFifoPassthroughCL<W> {
    #[callee(vis = bypass)]
    pub fn enq(&mut self, msg: Bits<W>) {
        self.push_batch.push(msg);
    }

    #[callee(rdy = !self.push_batch.is_empty())]
    pub fn deq(&mut self) -> Bits<W> {
        self.pop_req.set(());
        self.push_batch[0]
    }

    /// `rdata_o` while `rvalid_o`, no pop.
    #[callee(rdy = !self.push_batch.is_empty())]
    pub fn peek(&self) -> Bits<W> {
        self.push_batch[0]
    }

    /// P-class: always true; upstream `wready_o = rready_i` is
    /// not expressible here (see module documentation).
    #[callee]
    pub fn wready(&self) -> bool {
        true
    }

    /// `rvalid_o = wvalid_i`: true iff a push was claimed this
    /// cycle — query after the producer attempt.
    #[callee]
    pub fn rvalid(&self) -> bool {
        !self.push_batch.is_empty()
    }

    /// `full_o = 1` upstream.
    #[callee]
    pub fn full(&self) -> bool {
        true
    }

    /// `depth_o = 0` upstream.
    #[callee]
    pub fn depth(&self) -> u32 {
        0
    }

    /// `err_o = 0` upstream.
    #[callee]
    pub fn err(&self) -> bool {
        false
    }

    #[commit]
    pub fn up_state(&mut self) {
        let _ = self.pop_req.try_consume();
        // Drain-discard: an unpopped beat is dropped (P-class).
        for _v in self.push_batch.drain() {}
    }
}
