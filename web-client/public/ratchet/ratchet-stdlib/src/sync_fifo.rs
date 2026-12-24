//! Synchronous FIFOs translated from Amaranth's `amaranth.lib.fifo`
//! (`SyncFIFO` and `SyncFIFOBuffered`).
//!
//! # Attribution / license
//!
//! Translated from Amaranth HDL, `amaranth/lib/fifo.py` (classes
//! `SyncFIFO`, `SyncFIFOBuffered`), BSD-2-Clause:
//!
//! Copyright (C) 2019-2023 Amaranth HDL contributors
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions
//! are met: (1) Redistributions of source code must retain the above
//! copyright notice, this list of conditions and the following
//! disclaimer. (2) Redistributions in binary form must reproduce the
//! above copyright notice, this list of conditions and the following
//! disclaimer in the documentation and/or other materials provided
//! with the distribution. THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT
//! HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED
//! WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES
//! OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
//! DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS
//! BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
//! EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
//! TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
//! DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON
//! ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
//! OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
//! OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
//! POSSIBILITY OF SUCH DAMAGE.
//!
//! This file therefore stays BSD-2-Clause at file level; it is not
//! covered by a blanket MIT grant.
//!
//! # Interface mapping (Amaranth signal -> Ratchet callee)
//!
//! | Amaranth | Ratchet | Meaning |
//! |---|---|---|
//! | `w_en` + `w_data`, gated by `w_rdy` | `enq(msg)` via `try_call` | `Some` iff the write is accepted this cycle |
//! | `r_en`, gated by `r_rdy`, `r_data` | `deq() -> T` via `try_call` | `Some(head)` iff the read is accepted this cycle |
//! | `r_data` while `r_rdy` (FWFT presentation) | `peek() -> T` via `try_call` | head word, no pop; `None` iff `!r_rdy` |
//! | `w_rdy` | `writable() -> bool` query callee | cycle-start registered value (see below) |
//! | `r_rdy` | `readable() -> bool` query callee | cycle-start registered value |
//! | `level` (= `w_level` = `r_level`) | `level() -> u32` query callee | unread entries, cycle-start value |
//!
//! `DEPTH` is any depth, including non-power-of-two and the
//! degenerate `DEPTH == 0` (never writable, never readable, level 0),
//! matching Amaranth. The payload is generic `T` where Amaranth has a
//! `width`-bit word; instantiate `T = Bits<W>` for the literal form.
//!
//! # Exact ready semantics (the point of this translation)
//!
//! Both FIFOs are registered-state-only on both sides; there is **no
//! same-cycle refill in either direction**:
//!
//! * `SyncFifoCL`: `writable = level != DEPTH`,
//!   `readable = level != 0`. A write to an empty FIFO is readable
//!   the *next* cycle, not the write cycle. A read from a full FIFO
//!   does not make it writable until the next cycle. Simultaneous
//!   accepted read+write (only possible strictly between empty and
//!   full) leaves `level` unchanged. This is FWFT: the head word is
//!   presented combinationally from storage (`peek`/`deq` return it
//!   in the call cycle) once `readable` is asserted.
//! * `SyncFifoBufferedCL`: an inner FIFO of depth `DEPTH - 1` with a
//!   synchronous read port feeding a registered output word
//!   (`r_rdy` is itself a register). A write to an empty FIFO is
//!   readable *two* cycles later (`DEPTH >= 2`); sustained
//!   throughput is still one word per cycle in each direction.
//!   `writable` is `inner_level != DEPTH - 1` — a function of the
//!   *inner* occupancy only, exactly as upstream. Consequence: in
//!   the cycle after a write fills the inner FIFO while the output
//!   register is still empty, `writable` is low even though
//!   `level < DEPTH`; the prefetch into the output register frees
//!   the inner slot for the following cycle. A same-cycle pop does
//!   not refill writability either. `DEPTH == 1` is the upstream
//!   special case (a single register): write in cycle N, readable
//!   in N+1, writable again in N+2 if popped in N+1.
//!   `level = inner_level + readable` in all cases.
//!
//! # Ready-timing contract difference (Ratchet encoding)
//!
//! Amaranth `w_rdy`/`r_rdy` are signals that stay asserted for the
//! whole cycle in which `w_en`/`r_en` is asserted. Ratchet encodes
//! one transfer per cycle per interface with a pending slot, so the
//! *caller-side* readiness of `enq`/`deq` (`Caller::rdy()`, and a
//! second `try_call` in the same cycle) falls after a successful
//! transfer in that cycle. That is the one-transfer-per-cycle
//! encoding, **not** `w_rdy`/`r_rdy`. The `writable()` /
//! `readable()` / `level()` / `peek()` query callees preserve the
//! Amaranth signal values for the whole cycle: they read registered
//! state only, so calling them before or after an accepted
//! `enq`/`deq` in the same cycle returns the same (cycle-start)
//! value, and `peek()` after `deq()` still returns the word just
//! popped, as `r_data` does during the `r_en` cycle. Acceptance is
//! always decided by `try_call` itself.
//!
//! Reset: construction state is the reset state (empty, level 0);
//! `tick_reset()` restores it. Storage contents are poison/uninit
//! and are only read under `readable`, matching the upstream
//! reset-less `r_data` masking rule.
//!
//! # Equivalence judge
//!
//! Stimulus replay against the original Amaranth design generated to
//! Verilog (`amaranth.back.verilog.convert` over the census clone,
//! width 8, depths 1/4/5 sync and 1/2/4/5 buffered), simulated with
//! Icarus Verilog; per-cycle stimulus and expected
//! `w_rdy`/`r_rdy`/`level`/`r_data` (masked when `!r_rdy`) are
//! embedded in `tests/sync_fifo.rs` and replayed against these
//! components. Directed + randomized runs against an independent
//! golden model in the same test file cover further depths
//! (including 0, 2, 3) and payload types. Result at landing:
//! replay and golden-model tests pass in debug and release.

use ratchet::{cl_component, cl_impl, Pending, Poison, TraceValue};

/// Amaranth `SyncFIFO`: FWFT synchronous FIFO, combinational head
/// read, registered `level`, no same-cycle refill either way.
/// See the module documentation for the exact contract.
#[cl_component(synth)]
pub struct SyncFifoCL<T: Copy + TraceValue + 'static, const DEPTH: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; DEPTH],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    #[state(default = 0)]
    pub level_state: u32,
    #[pending]
    pub push_req: Pending<T>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const DEPTH: usize> SyncFifoCL<T, DEPTH> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const DEPTH: usize> SyncFifoCL<T, DEPTH> {
    // Guard is registered state only: a pop claimed this cycle does
    // NOT make a full FIFO writable (upstream `w_rdy = level !=
    // depth`). vis = pipe: the written word is visible next cycle.
    #[callee(rdy = self.level_state < DEPTH as u32, vis = pipe)]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    // Guard is registered state only: a push claimed this cycle does
    // NOT make an empty FIFO readable (upstream `r_rdy = level != 0`).
    #[callee(rdy = self.level_state > 0)]
    pub fn deq(&mut self) -> T {
        self.pop_req.set(());
        self.data[self.head as usize].get()
    }

    /// FWFT head presentation (`r_data` while `r_rdy`), no pop.
    #[callee(rdy = self.level_state > 0)]
    pub fn peek(&self) -> T {
        self.data[self.head as usize].get()
    }

    /// `level` (= `w_level` = `r_level`), cycle-start value.
    #[callee]
    pub fn level(&self) -> u32 {
        self.level_state
    }

    /// `w_rdy`, cycle-start value; see the module-level contract
    /// note on caller-side readiness after a transfer.
    #[callee]
    pub fn writable(&self) -> bool {
        self.level_state < DEPTH as u32
    }

    /// `r_rdy`, cycle-start value.
    #[callee]
    pub fn readable(&self) -> bool {
        self.level_state > 0
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Pop and push claims from the previous cycle apply at this
        // edge. Both may be present only strictly between empty and
        // full, where head != tail, so the order is unobservable;
        // level arithmetic nets out.
        if self.pop_req.valid() {
            self.pop_req.consume();
            self.head = if self.head + 1 == DEPTH as u32 {
                0
            } else {
                self.head + 1
            };
            self.level_state -= 1;
        }
        if self.push_req.valid() {
            let v = self.push_req.consume();
            self.data[self.tail as usize].set(v);
            self.tail = if self.tail + 1 == DEPTH as u32 {
                0
            } else {
                self.tail + 1
            };
            self.level_state += 1;
        }
    }
}

/// Amaranth `SyncFIFOBuffered`: synchronous-read inner FIFO of depth
/// `DEPTH - 1` plus a registered output word; `writable` depends on
/// inner occupancy only. `DEPTH == 1` degenerates to the upstream
/// single-register special case, `DEPTH == 0` to never-ready.
/// See the module documentation for the exact contract.
///
/// Storage is sized `DEPTH` (the last slot is unused for
/// `DEPTH >= 2`, all slots unused for `DEPTH <= 1`) because a
/// `DEPTH - 1` array length is not expressible for `DEPTH == 0`
/// without generic const expressions; the unused slots are never
/// read or written.
#[cl_component(synth)]
pub struct SyncFifoBufferedCL<T: Copy + TraceValue + 'static, const DEPTH: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; DEPTH],
    #[state(default = 0)]
    pub head: u32,
    #[state(default = 0)]
    pub tail: u32,
    /// Inner FIFO occupancy (upstream `inner_level`); total level
    /// is `inner_level + out_valid`.
    #[state(default = 0)]
    pub inner_level: u32,
    /// Registered output-valid (upstream `r_rdy` register).
    #[state(default = false)]
    pub out_valid: bool,
    #[state(uninit)]
    pub out_data: Poison<T>,
    #[pending]
    pub push_req: Pending<T>,
    #[pending(vis = bypass)]
    pub pop_req: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const DEPTH: usize> SyncFifoBufferedCL<T, DEPTH> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const DEPTH: usize> SyncFifoBufferedCL<T, DEPTH> {
    // Upstream `w_rdy = inner_level != DEPTH - 1` (DEPTH >= 2),
    // spelled `inner_level + 1 < DEPTH` so DEPTH == 0/1 need no
    // subtraction; DEPTH == 1 is `level == 0`, i.e. `!out_valid`.
    // A pop claimed this cycle does not refill writability.
    #[callee(
        rdy = self.inner_level + 1 < DEPTH as u32 || (DEPTH == 1 && !self.out_valid),
        vis = pipe
    )]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    #[callee(rdy = self.out_valid)]
    pub fn deq(&mut self) -> T {
        self.pop_req.set(());
        self.out_data.get()
    }

    /// Registered head presentation (`r_data` while `r_rdy`), no pop.
    #[callee(rdy = self.out_valid)]
    pub fn peek(&self) -> T {
        self.out_data.get()
    }

    /// `level` (= `w_level` = `r_level`) = inner + output register,
    /// cycle-start value.
    #[callee]
    pub fn level(&self) -> u32 {
        self.inner_level + self.out_valid as u32
    }

    /// `w_rdy`, cycle-start value (inner occupancy only for
    /// `DEPTH >= 2`; see module documentation).
    #[callee]
    pub fn writable(&self) -> bool {
        self.inner_level + 1 < DEPTH as u32 || (DEPTH == 1 && !self.out_valid)
    }

    /// `r_rdy`, cycle-start value.
    #[callee]
    pub fn readable(&self) -> bool {
        self.out_valid
    }

    #[commit]
    pub fn up_state(&mut self) {
        if DEPTH == 1 {
            // Single register: enq and deq guards are mutually
            // exclusive (`!out_valid` vs `out_valid`), so at most
            // one claim is present.
            if self.pop_req.valid() {
                self.pop_req.consume();
                self.out_valid = false;
            }
            if self.push_req.valid() {
                let v = self.push_req.consume();
                self.out_data.set(v);
                self.out_valid = true;
            }
        } else if DEPTH >= 2 {
            // Prefetch decision was combinational during the
            // previous cycle from registered state plus the pop
            // claim: upstream `do_inner_read = inner_r_rdy &
            // (~r_rdy | r_en)`; a pop claim implies `r_rdy`, so
            // `pop_req.valid()` stands in for `r_rdy & r_en`.
            let do_inner_read = self.inner_level > 0 && (!self.out_valid || self.pop_req.valid());
            if do_inner_read {
                // Synchronous read port: output register loads the
                // inner head at this edge.
                let v = self.data[self.head as usize].get();
                self.out_data.set(v);
                self.head = if self.head + 1 == (DEPTH - 1) as u32 {
                    0
                } else {
                    self.head + 1
                };
                self.inner_level -= 1;
                self.out_valid = true;
            } else if self.pop_req.valid() {
                // Popped with nothing to prefetch: output empties.
                self.out_valid = false;
            }
            if self.pop_req.valid() {
                self.pop_req.consume();
            }
            if self.push_req.valid() {
                // Write claim was gated on inner-not-full during
                // the previous cycle; head != tail here whenever
                // an inner read also fires (inner strictly between
                // empty and full), so read-before-write order is
                // unobservable.
                let v = self.push_req.consume();
                self.data[self.tail as usize].set(v);
                self.tail = if self.tail + 1 == (DEPTH - 1) as u32 {
                    0
                } else {
                    self.tail + 1
                };
                self.inner_level += 1;
            }
        }
        // DEPTH == 0: no claim can ever be present; never ready.
    }
}
