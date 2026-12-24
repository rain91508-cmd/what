//! Elastic ready/valid register contracts: PULP `common_cells`
//! spill/stream/fall-through registers and LiteX `PipeValid` /
//! `PipeReady` / `Buffer` / `Delay`, translated to Ratchet CL.
//!
//! # Attribution and licensing (file level; not blanket MIT-OR-Apache)
//!
//! - `SpillRegisterCL`, `StreamRegisterCL`, `FallThroughRegisterCL`
//!   are translated from PULP `common_cells`
//!   (`src/cc_spill_register.sv`, `src/cc_spill_register_flushable.sv`,
//!   `src/cc_stream_register.sv`, `src/cc_fall_through_register.sv`
//!   over `src/cc_fifo.sv` Depth=1 FallThrough=1), revision
//!   `7bc4cf929b4140a340bc485cd39cb821e8fac9ed`.
//!   Copyright 2018-2022 ETH Zurich and University of Bologna.
//!   Licensed under the Solderpad Hardware License, Version 0.51
//!   (SHL-0.51); the license preamble elects Apache License 2.0
//!   terms, and this translation is redistributed under Apache-2.0
//!   with this notice retained. No MIT grant is claimed for it.
//! - `PipeValidCL`, `PipeReadyCL`, `BufferCL`,
//!   `BufferValidReadyCL`, `DelayCL` are translated from LiteX
//!   `litex/soc/interconnect/stream.py` (`PipeValid`, `PipeReady`,
//!   `Buffer`, `Delay`), revision
//!   `0795032fce382837c6c8b27ab08e0ea2bf26ecea`.
//!   Copyright (c) 2015 Sebastien Bourdeauducq, 2015-2020 Florent
//!   Kermarrec, 2018 Tim 'mithro' Ansell; LiteX copyright
//!   Enjoy-Digital & LiteX developers. SPDX-License-Identifier:
//!   BSD-2-Clause; this translation retains that notice and is
//!   redistributed under BSD-2-Clause. No MIT grant is claimed.
//!
//! # Interface mapping (all blocks)
//!
//! One style, consistent with the stdlib queues: callee
//! `enq(msg)`, `deq() -> T`, `peek() -> T`. The ready/valid
//! signals of the originals map onto call attempts in a cycle:
//!
//! - `valid_i` = the producer attempts `enq` that cycle;
//!   `ready_o` = that attempt is accepted (`try_call` is `Some`,
//!   equivalently `rdy()` at the producer's schedule position).
//! - `valid_o`/`data_o` = `peek()` is ready / returns the head
//!   beat; `peek` does not claim it, so it still returns the head
//!   in a cycle where `deq` also claims it (the RTL `data_o` of
//!   that cycle). `peek` is not ready exactly when `valid_o = 0`.
//! - `ready_i` = the consumer attempts `deq` that cycle; the
//!   transfer happens iff `deq` returns `Some`.
//!
//! Payload `T` is opaque: a LiteX endpoint's `first`/`last`/
//! payload/param fields ride inside `T` (a struct), exactly as
//! `data_t` does for the PULP blocks. Data is masked (peek not
//! ready) whenever `valid_o = 0`, matching the reset-less payload
//! discipline of the originals.
//!
//! The visibility class of `enq` is the latency/ready contract,
//! and it fixes the within-cycle schedule edge between producer
//! and consumer actions:
//!
//! - `vis = pipe` (stream register, `PipeValid`, spill, `Delay`):
//!   consumer `deq`/`peek` actions are sequenced before the
//!   producer `enq` action. The arriving beat is not visible
//!   downstream that cycle (latency >= 1), and a same-cycle drain
//!   is already known when `ready_o` is evaluated (refill ready).
//! - `vis = bypass` (fall-through register, `PipeReady`): the
//!   producer action is sequenced before consumer actions, so an
//!   arriving beat is visible downstream the same cycle when the
//!   register is empty (latency 0), and `ready_o` is evaluated
//!   before any same-cycle drain (state-only ready).
//!
//! # Per-block contract, E/P class
//!
//! E = cycle-exact against the original under the mapping above,
//! `ready_o` waveform included. P = data/framing exact but the
//! `ready_o` waveform differs. Every block here is E under the
//! mapping; the one combinational-ready case is called out
//! explicitly rather than silently sold as registered:
//!
//! | Block | Capacity | Latency | `ready_o` | Class |
//! |---|---|---|---|---|
//! | `SpillRegisterCL` | 2 | 1 | occupancy < 2 (state only) | E |
//! | `StreamRegisterCL` | 1 | 1 | `!valid_o \|\| ready_i` (combinational refill) | E, comb ready |
//! | `FallThroughRegisterCL` | 1 | 0 empty / stored on stall | `!occupied` (state only) | E |
//! | `PipeValidCL` | 1 | 1 | `!valid_o \|\| ready_i` (combinational refill) | E, comb ready |
//! | `PipeReadyCL` | 1 skid | 0 bypass / stored on stall | `!skid_occupied` (state only) | E |
//! | `BufferCL` (= `PipeValidCL`) | 1 | 1 | as `PipeValidCL` | E, comb ready |
//! | `BufferValidReadyCL` | 2 | 1 | occupancy < 2 (state only) | E |
//! | `DelayCL<T, N>` (N >= 2) | N | N | any stage empty `\|\| ready_i` (refill chain) | E, comb ready |
//!
//! "Comb ready" means the original has a combinational
//! `ready_i -> ready_o` path and the CL schedule carries the
//! corresponding consumer-before-producer edge; it does not cut
//! ready timing. Use spill/`BufferValidReadyCL` (or fall-through/
//! `PipeReadyCL`) when a registered `ready_o` is the point.
//! Throughput is 1 beat/cycle for every block. Under backpressure
//! beats are held in order, never dropped or overwritten; a
//! producer whose `enq` is not accepted retries next cycle
//! (valid-hold), exactly the ready/valid protocol.
//!
//! Isomorphisms, verified on the equivalence trace below:
//! `StreamRegisterCL` == `PipeValidCL` == `BufferCL` ==
//! LiteX `Delay(1)`; `FallThroughRegisterCL` == `PipeReadyCL`;
//! `SpillRegisterCL` == `BufferValidReadyCL` (LiteX
//! `Buffer(pipe_valid=true, pipe_ready=true)`). They are kept as
//! separately named types because each is a distinct translation
//! target with its own attribution, even where the CL bodies
//! coincide.
//!
//! # What is not translated, explicitly
//!
//! - `clr_i` (PULP synchronous clear) and the flushable spill
//!   register's `flush_i`: not provided, matching the stdlib
//!   queues (no flush; tag and drop at the consumer). Reset is
//!   construction defaults / `Sim::tick_reset`, which clears all
//!   occupancy. The spill wrapper translated here ties
//!   `flush_i = 0`, as upstream `cc_spill_register` does.
//! - `Bypass = 1` spill register, LiteX `Buffer(false, false)`,
//!   and LiteX `Delay(0)` are wires (`valid_o = valid_i`,
//!   `ready_o = ready_i`, capacity 0). A wire is not expressible
//!   as a passive CL component (acceptance would have to depend
//!   on a same-cycle downstream claim with nowhere to hold the
//!   beat); bind producer directly to consumer instead. No type
//!   here silently substitutes a skid buffer for the wire.
//! - LiteX `Buffer(false, true)` is `PipeReadyCL` and
//!   `Buffer(true, false)` (the default) is `BufferCL` /
//!   `PipeValidCL`; the four configurations are distinct types
//!   because the visibility class is static per method.
//! - `DelayCL<T, 1>` is `PipeValidCL<T>`; `DelayCL` requires
//!   `N >= 2` (asserted in `construct`).
//!
//! # Equivalence judge
//!
//! Stimulus replay against the originals, embedded as a fixture
//! in `tests/elastic.rs`: one 70-cycle stimulus
//! (`valid_i`, `ready_i`, distinct `data_i` per cycle; directed
//! fill/stall/drain/refill prefix, seeded-random middle, drain
//! tail) was run on the unmodified originals and the per-cycle
//! (`ready_o`, `valid_o`, `data_o` masked when `!valid_o`) trace
//! captured. PULP blocks: the SystemVerilog sources above
//! (assertions disabled via `COMMON_CELLS_ASSERTS_OFF` /
//! `ASSERTS_OFF`, `clr_i = 0`, `Bypass = 0`) simulated with
//! Verilator 5.020 (`--binary --timing`); Icarus Verilog could
//! not parse `cc_pkg.sv`, so Verilator is the judge simulator.
//! LiteX blocks: Verilog generated by Migen
//! `migen.fhdl.verilog.convert()` (Migen revision
//! `e19524c963a8342952840983047557707fbe0b6a`, payload layout
//! `[("data", 8)]`, `first`/`last` tied 0) in the same
//! testbench, same stimulus, sampled before each clock edge
//! after reset. The CL replay must match every cycle of every
//! block, `ready_o` included (no masked-ready P-class waiver is
//! needed or taken). Result (2026-12-22): PASS — all 70 cycles
//! of all 9 traces (spill, stream, fall-through, PipeValid,
//! PipeReady, Buffer default, Buffer valid+ready, Delay(1),
//! Delay(3)) match the CL replay exactly, `ready_o` included
//! (`rtl_replay_fixture` in `tests/elastic.rs`). Directed tests
//! plus randomized tests against an independent golden queue
//! model in the test file (10 configurations x 4 seeds x 408
//! cycles) cover the same contracts beyond the fixture.

use ratchet::{bind, Caller, CompHandle, Pending, Poison, Sim, TraceValue};
use ratchet::{cl_component, cl_impl};

// ============================ PULP common_cells ============================
// Apache-2.0 via SHL-0.51 election; see file header.

/// `cc_spill_register` (`Bypass = 0`): 2-entry skid buffer,
/// fully registered. Latency 1, capacity 2, `ready_o` depends
/// only on occupancy (deasserts only when both entries are
/// full; a same-cycle drain does not refill), `valid_o`/`data_o`
/// registered. E-class.
///
/// Storage is two state registers (head `a`, spill `b`) updated
/// in `#[commit]` from the `in_req`/`taken` markers, as in the
/// stdlib queues; `enq`'s guard is the occupancy test, so no
/// schedule edge between producer and consumer is needed.
#[cl_component(synth)]
pub struct SpillRegisterCL<T: Copy + TraceValue + 'static> {
    #[state(uninit)]
    pub a_data: Poison<T>,
    #[state(default = false)]
    pub a_valid: bool,
    #[state(uninit)]
    pub b_data: Poison<T>,
    #[state(default = false)]
    pub b_valid: bool,
    #[pending(vis = pipe)]
    pub in_req: Pending<T>,
    #[pending]
    pub taken: Pending<()>,
}

impl<T: Copy + TraceValue + 'static> SpillRegisterCL<T> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static> SpillRegisterCL<T> {
    #[callee(rdy = !self.a_valid || !self.b_valid, vis = pipe)]
    pub fn enq(&mut self, msg: T) {
        self.in_req.set(msg);
    }

    #[callee(rdy = self.a_valid && !self.taken.valid())]
    pub fn deq(&mut self) -> T {
        self.taken.set(());
        self.a_data.get()
    }

    #[callee(rdy = self.a_valid)]
    pub fn peek(&self) -> T {
        self.a_data.get()
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
            if self.b_valid {
                self.a_data.set(self.b_data.get());
                self.b_valid = false;
            } else {
                self.a_valid = false;
            }
        }
        if self.in_req.valid() {
            let v = self.in_req.consume();
            if !self.a_valid {
                self.a_data.set(v);
                self.a_valid = true;
            } else {
                self.b_data.set(v);
                self.b_valid = true;
            }
        }
    }
}

/// `cc_stream_register`: 1-entry ready/valid register. Latency
/// 1, capacity 1, `ready_o = ready_i || !valid_o` — the
/// combinational ready path this block deliberately does not
/// cut (use `SpillRegisterCL` for a full cut). E-class under
/// the interface mapping, with the consumer-before-producer
/// schedule edge (`vis = pipe`) carrying the refill ready.
///
/// The single pending slot is the register: `deq` consumes it,
/// and derived `rdy` (slot invalid-or-consumed) is exactly
/// `!valid_o || ready_i` at the producer's schedule position.
#[cl_component(synth)]
pub struct StreamRegisterCL<T: Copy + TraceValue + 'static> {
    #[pending]
    pub out: Pending<T>,
}

impl<T: Copy + TraceValue + 'static> StreamRegisterCL<T> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static> StreamRegisterCL<T> {
    #[callee(vis = pipe)]
    pub fn enq(&mut self, msg: T) {
        self.out.set(msg);
    }

    #[callee(rdy = self.out.valid() && !self.out.consumed())]
    pub fn deq(&mut self) -> T {
        self.out.consume()
    }

    #[callee(rdy = self.out.valid())]
    pub fn peek(&self) -> T {
        self.out.peek()
    }
}

/// `cc_fall_through_register`: depth-1 fall-through register,
/// "default ready". `ready_o = !occupied` (state only, high
/// when empty regardless of `ready_i`; a same-cycle drain of a
/// stored beat does not refill), `valid_o` combinational from
/// `valid_i` when empty: latency 0 when empty, the beat is
/// stored when downstream stalls. Capacity 1. E-class.
///
/// The single pending slot with `vis = bypass` is the register:
/// derived `rdy` evaluated before the consumer action is
/// exactly `!occupied`.
#[cl_component(synth)]
pub struct FallThroughRegisterCL<T: Copy + TraceValue + 'static> {
    #[pending]
    pub out: Pending<T>,
}

impl<T: Copy + TraceValue + 'static> FallThroughRegisterCL<T> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static> FallThroughRegisterCL<T> {
    #[callee(vis = bypass)]
    pub fn enq(&mut self, msg: T) {
        self.out.set(msg);
    }

    #[callee(rdy = self.out.valid() && !self.out.consumed())]
    pub fn deq(&mut self) -> T {
        self.out.consume()
    }

    #[callee(rdy = self.out.valid())]
    pub fn peek(&self) -> T {
        self.out.peek()
    }
}

// ============================ LiteX stream ============================
// BSD-2-Clause; see file header.

/// LiteX `PipeValid`: 1-deep elastic register piping
/// valid/payload. Latency 1, capacity 1, no bubble:
/// `sink.ready = !source.valid || source.ready`, refill in the
/// drain cycle. E-class with combinational (refill) ready, as
/// `StreamRegisterCL`, to which it is isomorphic.
#[cl_component(synth)]
pub struct PipeValidCL<T: Copy + TraceValue + 'static> {
    #[pending]
    pub out: Pending<T>,
}

impl<T: Copy + TraceValue + 'static> PipeValidCL<T> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static> PipeValidCL<T> {
    #[callee(vis = pipe)]
    #[requires(!self.out.valid() || self.out.consumed())]
    #[ensures(ok && post(self.out.valid()))]
    pub fn enq(&mut self, msg: T) {
        self.out.set(msg);
    }

    #[callee(rdy = self.out.valid() && !self.out.consumed())]
    #[requires(self.out.valid() && !self.out.consumed())]
    #[ensures(ok && ret == self.out.payload)]
    pub fn deq(&mut self) -> T {
        self.out.consume()
    }

    #[callee(rdy = self.out.valid())]
    pub fn peek(&self) -> T {
        self.out.peek()
    }
}

/// LiteX `PipeReady`: skid buffer piping ready. Latency 0
/// bypass when empty, stored when downstream stalls;
/// `sink.ready = !skid_occupied` (registered),
/// `source.valid = skid_occupied || sink.valid`. Capacity 1.
/// E-class, isomorphic to `FallThroughRegisterCL`.
#[cl_component(synth)]
pub struct PipeReadyCL<T: Copy + TraceValue + 'static> {
    #[pending]
    pub out: Pending<T>,
}

impl<T: Copy + TraceValue + 'static> PipeReadyCL<T> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static> PipeReadyCL<T> {
    #[callee(vis = bypass)]
    #[requires(!self.out.valid() || self.out.consumed())]
    #[ensures(ok && post(self.out.valid()))]
    pub fn enq(&mut self, msg: T) {
        self.out.set(msg);
    }

    #[callee(rdy = self.out.valid() && !self.out.consumed())]
    #[requires(self.out.valid() && !self.out.consumed())]
    #[ensures(ok && ret == self.out.payload)]
    pub fn deq(&mut self) -> T {
        self.out.consume()
    }

    #[callee(rdy = self.out.valid())]
    pub fn peek(&self) -> T {
        self.out.peek()
    }
}

/// LiteX `Buffer` with its default configuration
/// (`pipe_valid = true`, `pipe_ready = false`): a `PipeValidCL`.
/// `Buffer(false, true)` is `PipeReadyCL`,
/// `Buffer(true, true)` is `BufferValidReadyCL`, and
/// `Buffer(false, false)` is a wire — bind directly, see the
/// module docs.
pub type BufferCL<T> = PipeValidCL<T>;

/// LiteX `Buffer(pipe_valid = true, pipe_ready = true)`: the
/// composition `PipeValid -> PipeReady`, a 2-deep skid buffer.
/// Latency 1, capacity 2, `ready_o` state-only (occupancy < 2;
/// no same-cycle refill when full), `valid_o` registered.
/// E-class, isomorphic to `SpillRegisterCL`.
///
/// Unlike the single-slot blocks this is a composition: it is
/// constructed with a `Sim`, registers both stages, and exposes
/// forwarded `enq`/`deq`/`peek` caller fields (clone them and
/// `declare_external`, or bind a producer/consumer to them, as
/// with `TopCL`'s forwarded interface). The `forward` block
/// moves a beat from the `PipeValid` stage into the `PipeReady`
/// stage whenever the skid slot is free; it is sequenced before
/// both the producer action (pipe visibility of the first
/// stage's `enq`) and the consumer actions (bypass visibility
/// of the second stage's `enq`), which is what makes the
/// observable ready/valid state-only.
#[cl_component(synth)]
pub struct BufferValidReadyCL<T: Copy + TraceValue + 'static> {
    #[caller]
    pub enq: Caller<T, ()>,
    #[caller]
    pub deq: Caller<(), T>,
    #[caller]
    pub peek: Caller<(), T>,
    #[caller]
    pub pv_deq: Caller<(), T>,
    #[caller]
    pub pr_enq: Caller<T, ()>,
    pub pipe_valid: CompHandle<PipeValidCL<T>>,
    pub pipe_ready: CompHandle<PipeReadyCL<T>>,
}

impl<T: Copy + TraceValue + 'static> BufferValidReadyCL<T> {
    pub fn construct(sim: &mut Sim) -> CompHandle<BufferValidReadyCL<T>> {
        let pipe_valid = sim.add(PipeValidCL::<T>::construct());
        let pipe_ready = sim.add(PipeReadyCL::<T>::construct());
        let top = sim.add(BufferValidReadyCL::cl_new(
            pipe_valid.clone(),
            pipe_ready.clone(),
        ));
        bind(
            &mut top.borrow_mut().enq,
            &pipe_valid,
            PipeValidCL::enq_ref(),
        );
        bind(
            &mut top.borrow_mut().pv_deq,
            &pipe_valid,
            PipeValidCL::deq_ref(),
        );
        bind(
            &mut top.borrow_mut().pr_enq,
            &pipe_ready,
            PipeReadyCL::enq_ref(),
        );
        bind(
            &mut top.borrow_mut().deq,
            &pipe_ready,
            PipeReadyCL::deq_ref(),
        );
        bind(
            &mut top.borrow_mut().peek,
            &pipe_ready,
            PipeReadyCL::peek_ref(),
        );
        top
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static> BufferValidReadyCL<T> {
    #[once]
    pub fn forward(&mut self) {
        if self.pr_enq.rdy() {
            if let Some(v) = self.pv_deq.try_call(()) {
                self.pr_enq.call(v);
            }
        }
        // else skid occupied: the beat holds in the PipeValid
        // stage and backpressures the producer through its
        // derived rdy once both stages are full.
    }
}

/// LiteX `Delay(layout, n)`: `n` `PipeValid` stages in series.
/// Latency `N`, capacity `N`, throughput 1; elastic, so under
/// backpressure beats back up stage by stage in order and the
/// effective latency grows, exactly as the stage chain.
/// `ready_o` is the refill chain: any stage empty, or the tail
/// draining this cycle (combinational ready through the chain,
/// carried by the consumer-before-producer schedule edge).
/// E-class. `N >= 2`; `Delay(1)` is `PipeValidCL`, `Delay(0)`
/// is a wire (bind directly).
///
/// Implemented as one component (stage 0 is the `push_req`
/// slot, stages `1..N` are `slots`) rather than `N`
/// subcomponents; the observable contract is the stage chain's.
/// `advance` is the unique consumer of every slot: it claims a
/// `deq`-taken tail, shifts tail-to-head into vacated stages,
/// then moves `push_req` into stage 1 — all in the drain cycle,
/// so no bubble is introduced. Schedule order is
/// `deq`/`peek` -> `advance` -> `enq`.
#[cl_component(synth)]
pub struct DelayCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[pending(vis = pipe)]
    pub push_req: Pending<T>,
    #[pending(vis = pipe)]
    pub slots: Vec<Pending<T>>,
    #[pending(vis = bypass)]
    pub taken: Pending<()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize> DelayCL<T, N> {
    pub fn construct() -> Self {
        assert!(
            N >= 2,
            "DelayCL requires N >= 2; Delay(1) is PipeValidCL, Delay(0) is a direct bind"
        );
        let mut s = Self::cl_new();
        s.slots = (0..N - 1).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> DelayCL<T, N> {
    #[callee]
    pub fn enq(&mut self, msg: T) {
        self.push_req.set(msg);
    }

    #[callee(rdy = self.slots[N - 2].valid() && !self.taken.valid())]
    pub fn deq(&mut self) -> T {
        self.taken.set(());
        self.slots[N - 2].peek()
    }

    #[callee(rdy = self.slots[N - 2].valid())]
    pub fn peek(&self) -> T {
        self.slots[N - 2].peek()
    }

    #[once]
    pub fn advance(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
            self.slots[N - 2].consume();
        }
        let mut i = N - 2;
        while i > 0 {
            if self.slots[i - 1].valid()
                && !self.slots[i - 1].consumed()
                && (!self.slots[i].valid() || self.slots[i].consumed())
            {
                let v = self.slots[i - 1].consume();
                self.slots[i].set(v);
            }
            i -= 1;
        }
        if self.push_req.valid()
            && !self.push_req.consumed()
            && (!self.slots[0].valid() || self.slots[0].consumed())
        {
            let v = self.push_req.consume();
            self.slots[0].set(v);
        }
    }
}
