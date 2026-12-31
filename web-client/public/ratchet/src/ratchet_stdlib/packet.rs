//! Packet-stream arbitration, dispatch, and packet FIFO:
//! LiteX `packet.Arbiter`, `packet.Dispatcher`, and
//! `packet.PacketFIFO` (over `stream.SyncFIFO` / Migen
//! `genlib.fifo`), translated to Ratchet CL.
//!
//! # Attribution and licensing (file level; not blanket MIT)
//!
//! Translated from LiteX `litex/soc/interconnect/packet.py`
//! (`Status`, `Arbiter`, `Dispatcher`, `PacketFIFO`, `Packetizer`,
//! `Depacketizer`) and
//! `litex/soc/interconnect/stream.py` (`SyncFIFO` wrapper),
//! revision `0795032fce382837c6c8b27ab08e0ea2bf26ecea`, and
//! Migen `migen/genlib/roundrobin.py` (`RoundRobin`,
//! `SP_WITHDRAW`) and `migen/genlib/fifo.py` (`SyncFIFO`,
//! `SyncFIFOBuffered`), revision
//! `e19524c963a8342952840983047557707fbe0b6a`.
//! Copyright (c) 2015-2024 Florent Kermarrec, 2019 Vamsi K
//! Vytla (packet.py); 2015 Sebastien Bourdeauducq, 2015-2020
//! Florent Kermarrec, 2018 Tim 'mithro' Ansell (stream.py);
//! Migen copyright M-Labs Limited and contributors.
//! SPDX-License-Identifier: BSD-2-Clause; this translation
//! retains that notice and is redistributed under
//! BSD-2-Clause. No MIT grant is claimed for it.
//!
//! # Beat type and interface mapping
//!
//! A LiteX endpoint beat is the explicit struct
//! [`PacketBeat`]`{ first, last, payload, param }`: `first` /
//! `last` are the endpoint framing signals, `payload` is the
//! payload layout as one generic value `T` (a struct /
//! `Bits<W>` for a multi-field layout), and `param` is the
//! param layout as one generic value `P` (`P = ()` when the
//! layout has no params; upstream substitutes a 1-bit dummy
//! param in `PacketFIFO`, which is behaviourally identical).
//! `valid` / `ready` map onto call attempts as in
//! [`crate::elastic`]: `valid` = the producer attempts `enq`
//! that cycle, `ready` = the attempt is accepted;
//! `valid_o` / data = `peek()` is ready / returns the head
//! beat (still returned in a cycle where `deq` also claims
//! it); downstream `ready` = the consumer attempts `deq`.
//!
//! Framing is *not* validated, exactly as upstream:
//! `Arbiter` / `Dispatcher` derive packet state from
//! accepted beats (`Status`: `ongoing` / `first` registers),
//! never from the presented `first` field, which is carried
//! through untouched. A beat with `last = 1` ends a packet
//! wherever it occurs; a packet with no `last` beat locks
//! the arbiter/dispatcher (and never becomes readable in
//! `PacketFifoCL`) indefinitely, as in the originals.
//!
//! # `PacketArbiterCL<T, P, N>` — P-class
//!
//! Packet-locked round-robin mux of `N >= 1` masters onto
//! one output. The grant is a register (reset 0): it holds
//! while the granted master is `ongoing` — presenting a
//! beat, or mid-packet with `valid` dropped between beats —
//! and otherwise moves at the clock edge to the next
//! requesting master in cyclic order after the current
//! grant (Migen `RoundRobin` `SP_WITHDRAW`; the current
//! grant is not re-selected while idle). Request is
//! `Status.ongoing = (valid | ongoing_q) & ~last_accepted`,
//! so the grant can switch at the edge ending a packet to a
//! master that was requesting during that last-beat cycle,
//! and a newly requesting master is granted from the next
//! cycle (arbitration latency 1 on a switch; the reset
//! grant 0 can transfer in cycle 0). Only the granted
//! master's beat is presented (`peek`/`deq`); other masters
//! see `ready = 0` upstream.
//!
//! P-class, combinational ready through: upstream
//! `master.ready = slave.ready` for the granted master is a
//! wire, which a passive CL component cannot reproduce
//! (acceptance would have to depend on a same-cycle
//! downstream claim with nowhere to hold the beat; cf. the
//! wire exclusion in [`crate::elastic`]). Each master
//! therefore has a 1-deep holding slot: `enq[i]` is
//! accepted whenever slot `i` is free, regardless of grant
//! or downstream ready, and the beat is then committed
//! (it cannot be withdrawn, where upstream a master may
//! drop `valid` before grant). Under the ready/valid
//! valid-hold protocol — a master holds its beat until
//! transfer — the presented beat, grant sequence, and
//! transfer cycles are cycle-exact against upstream; only
//! the per-master `ready` waveform differs (asserted
//! earlier, into the slot). The equivalence replay masks
//! master `ready` and compares grant / output valid /
//! data / framing / transfer cycles. `N = 1` upstream is a
//! direct wire; here it is the same 1-deep slot (P-class),
//! not a wire. `N = 0` upstream connects nothing and is
//! not provided (`construct` asserts `N >= 1`).
//!
//! # `PacketDispatcherCL<T, P, N, ONE_HOT>` — P-class
//!
//! Packet-locked demux of one input onto `N >= 1` outputs.
//! `sel` is presented each cycle with `set_sel(sel)`
//! (binary index, or one-hot when `ONE_HOT`, matching
//! upstream `one_hot`). The route is the live `sel` until
//! the first beat of a packet is presented: at that edge
//! the route locks (`sel_ongoing` / `sel_locked`) and is
//! held until the `last` beat is accepted, ignoring `sel`
//! changes mid-packet and while the first beat stalls
//! downstream. A single-beat packet (`last` accepted on
//! the first beat) never locks. Locking keys on the
//! derived `Status.first` register, not the presented
//! `first` field.
//!
//! Invalid `sel` (binary `>= N`, one-hot zero/multi-hot/
//! out-of-range) routes to upstream's `default` case:
//! `master.ready = 1` with no slave valid — the packet is
//! *sunk* (accepted and dropped, beat by beat, route
//! locked for the whole packet), not blocked. This is the
//! source behaviour at the pinned revision; it is
//! replicated exactly and covered by the replay fixture.
//! (The one exception is `N = 1` binary, where upstream
//! connects master to the single slave and ignores `sel`
//! entirely; `set_sel` likewise ignores its argument.)
//! `N = 0` upstream leaves `master.ready` undriven-low and
//! is not provided.
//!
//! P-class for the same combinational-ready reason as the
//! arbiter: upstream `master.ready` is the selected
//! slave's `ready` (or 1 for invalid `sel`) combinationally.
//! Here `enq` deposits into a 1-deep holding slot whenever
//! it is free; `deq[i]` / `peek[i]` present the held beat
//! only on the routed output, and an invalid-route beat is
//! sunk by an internal `#[once]` block in the cycle it is
//! presented. Under valid-hold, presented beats per
//! output, route locking, sink cycles, and transfer cycles
//! are cycle-exact; only input `ready` differs (masked in
//! replay). Contract difference: `set_sel` must be called
//! in every cycle a beat is presented unlocked (upstream
//! `sel` is a wire, always driven); if it is omitted the
//! beat blocks unlocked until a `sel` is presented, rather
//! than routing by a stale value. While locked, `set_sel`
//! may be omitted or present anything; it is ignored.
//!
//! # `PacketFifoCL<T, P, PAYLOAD_DEPTH, PARAM_DEPTH, BUFFERED>` — E-class
//!
//! Payload FIFO plus param FIFO. Every accepted beat
//! enqueues its payload beat (`first`/`last`/`payload`);
//! the param is enqueued only on the accepted `last` beat,
//! so the output presents a packet's beats only once the
//! whole packet (and its param) has arrived: output
//! `valid` is the param FIFO's readable, the param head is
//! presented with every beat of the packet, and the param
//! pops on the `last` beat's transfer. `PARAM_DEPTH` is
//! the upstream `param_depth` argument (default upstream:
//! `payload_depth`; here explicit); the internal param
//! FIFO depth is `PARAM_DEPTH + 1`, upstream's `+1` to
//! allow dequeuing the current param while enqueuing the
//! next. Sink `ready` requires *both* FIFOs writable even
//! on non-`last` beats. The phantom-packet gating is
//! replicated: the param enqueue is qualified by payload
//! writable and the payload enqueue by param writable, so
//! a `last` beat stalled on a full payload FIFO does not
//! re-enqueue its param every cycle (and symmetrically a
//! beat stalled on a full param FIFO does not enter the
//! payload FIFO); in CL form both writes happen only on
//! an accepted `enq`, which is exactly that conjunction.
//!
//! The inner FIFOs are LiteX `stream.SyncFIFO` semantics,
//! which differ from the Amaranth FIFOs in
//! [`crate::sync_fifo`] in the buffered/depth-1 cases, so
//! they are implemented here rather than composed:
//!
//! - depth >= 2, `BUFFERED = false`: Migen `SyncFIFO`
//!   (FWFT): writable = `level < depth`, readable =
//!   `level > 0`, registered state only, no same-cycle
//!   refill either way; write readable next cycle.
//! - depth >= 2, `BUFFERED = true`: Migen
//!   `SyncFIFOBuffered`: inner FIFO of the *full* depth
//!   (not depth-1 as Amaranth) plus a registered output
//!   word; writable = `inner_level < depth`, readable is
//!   the output register, prefetch on
//!   `inner_readable & (!readable | re)`; total capacity
//!   depth+1, write readable two cycles later when empty.
//! - depth == 1 (either `BUFFERED`): LiteX wrapper
//!   substitutes `Buffer` (`PipeValid`): capacity 1,
//!   writable = `!valid | re` (combinational refill),
//!   readable = `valid`, latency 1. This applies to the
//!   payload FIFO when `PAYLOAD_DEPTH == 1` and to the
//!   param FIFO when `PARAM_DEPTH == 0`.
//! - `PAYLOAD_DEPTH == 0`: the payload FIFO is upstream's
//!   depth-0 wire (`sink.connect(source)`), but inside
//!   `PacketFIFO` that wire is gated by the param FIFO, so
//!   the composed block is degenerate, not a passthrough.
//!   Upstream equations: `source.valid` is the param FIFO's
//!   readable; `payload_fifo.sink.ready` (the wire's ready)
//!   is `source.valid & source.ready`; `sink.ready` is
//!   `param_fifo.sink.ready & payload_fifo.sink.ready`; and
//!   the param enqueue is `sink.valid & sink.last &
//!   payload_fifo.sink.ready`. The param FIFO resets empty,
//!   so `source.valid = 0`, hence the payload wire is never
//!   ready, `sink.ready` never asserts, and the param
//!   enqueue (qualified by the wire's ready, the
//!   phantom-packet gating) can never fire to make
//!   `source.valid` assert: by induction the param FIFO
//!   stays empty and no beat ever transfers, for every
//!   `PARAM_DEPTH` and `BUFFERED` (the wire ignores
//!   `buffered`; the param FIFO is never written). This
//!   translation reproduces that exactly, E-class:
//!   `enq` is never ready, `peek`/`deq` are never ready,
//!   and both levels stay 0. (Upstream `source` data /
//!   framing combinationally mirror the presented sink
//!   beat while `valid = 0`; that is masked data, as
//!   elsewhere.) A parent that wants a depth-0 packet
//!   passthrough should bind producer to consumer
//!   directly, not use `PacketFIFO` at depth 0.
//! - `BUFFERED = true` with `PAYLOAD_DEPTH >= 2` and
//!   `PARAM_DEPTH == 0` is excluded: the param FIFO is
//!   then the depth-1 `Buffer` (latency 1) while the
//!   payload FIFO is buffered (latency 2), so upstream
//!   `source.valid` (param readable) asserts a cycle
//!   before the payload data is valid and presents the
//!   stale output register. That valid-before-data
//!   waveform is not representable under the masked-data
//!   discipline; `construct` asserts against it. All
//!   other depth/buffered combinations have param
//!   latency >= payload latency.
//!
//! E-class: sink `ready` (including the depth-1 refill
//! ready, carried by the consumer-before-producer schedule
//! edge), output `valid`/data/framing/param, and transfer
//! cycles are cycle-exact, `ready` included in replay.
//! `peek`/`deq` readiness is param-readable *and*
//! payload-readable; upstream output `valid` is
//! param-readable alone, and the two coincide on every
//! reachable state (payload beats enqueued >= params
//! enqueued, payload pops only under param-readable, param
//! pops a subset of payload pops, and buffered prefetch
//! keeps the payload output word ahead of the param one),
//! including malformed framing. `payload_level()` /
//! `param_level_query()` queries expose the inner FIFO levels
//! (upstream `payload_fifo.level` / `param_fifo.level`).
//!
//! Reset is construction defaults / `Sim::tick_reset`:
//! grant 0, no lock, `first = 1`, FIFOs empty. No flush,
//! matching the stdlib queues.
//!
//! # Equivalence judge
//!
//! Stimulus replay against the originals, embedded as
//! fixtures in `tests/packet.rs`: LiteX Verilog generated
//! by Migen `migen.fhdl.verilog.convert()` at the pinned
//! revisions (payload `data[7:0]`, param `tag[3:0]`; arbiter
//! and dispatcher 3 ports, dispatcher binary and one-hot;
//! PacketFIFO depths (4,2) unbuffered/buffered and (1,0)),
//! simulated with Icarus Verilog under valid-hold packet
//! stimulus with directed + seeded-random ready/`sel`
//! patterns, sampled before each clock edge after reset.
//! Arbiter/dispatcher replay masks input `ready` (P-class)
//! and compares everything else cycle by cycle; PacketFIFO
//! replay compares `ready` too (E-class). Directed tests
//! plus randomized tests against independent golden models
//! in the test file cover the same contracts beyond the
//! fixtures. Results are recorded in `tests/packet.rs`.
//!
//! `PAYLOAD_DEPTH == 0` has no replay fixture: its judge
//! is the upstream-equation invariant above (never ready /
//! never valid, levels 0), checked by directed and
//! randomized tests over `PARAM_DEPTH` and `BUFFERED`.
//!
//! Formal sequential equivalence (yosys `equiv_induct`
//! of ratchet-sv-emitted SV against the LiteX Verilog)
//! was attempted for the E-class `PacketFifoCL` and is
//! blocked in the base emitter: emission of
//! `PacketFifoCL<Bits<8>, Bits<4>, 4, 2, false>` fails
//! with a named type-inference limit on the payload
//! `Poison` storage. Replay is therefore the judge here;
//! formal equivalence is a follow-up once the emitter
//! covers that shape. The P-class arbiter/dispatcher
//! keep masked-ready replay by construction.
//!
//! # `PacketizerCL` / `DepacketizerCL` — header insertion and removal
//!
//! These components translate LiteX `packet.Packetizer` and
//! `packet.Depacketizer` from the same pinned `packet.py` revision. Each
//! component takes one `PacketHeaderCycle` per cycle and returns the
//! combinational `PacketHeaderResult` before the next edge commits accepted
//! transfers. The cycle carries the endpoint beat, valid/ready, and an ordered
//! array of `PacketHeaderField` descriptors. Keep that descriptor array
//! constant for a design; each field names its header-bit range and parameter
//! bit range, with optional byte swapping. The ordered layout is the explicit
//! substitute for LiteX's elaboration-time named field dictionary.
//!
//! `PacketizerCL` prepends header bits from the sink parameter, supports
//! aligned and unaligned headers, and preserves the original saved-tail
//! behavior. `WITH_KEEP` and `WITH_ERROR` enable low-byte-first masks that
//! shift with payload bytes; `WITH_FIRST` drops beats outside packets. With
//! keep enabled, a last beat with zero keep represents a header-only packet.
//! Aligned payload beats retain their upstream framing and parameter fields,
//! including the source's possible `first` assertion after the header word(s).
//! `DepacketizerCL` captures header bits back into the output parameter and
//! removes those bytes from the stream; it supports the same keep/error
//! shifting for unaligned headers and drops header-only packets. When keep is
//! absent, both blocks operate on whole words.
//!
//! Directed and seeded-random independent goldens are in
//! `tests/packet_header.rs` (header lengths 3/4/5, keep and no-keep,
//! truncation, header-only packets, stalls, and byte/error masks). The
//! synth-marked components are also compared cycle-by-cycle with emitted SV
//! in `ratchet-sv/tests/corpus_tranche.rs`: 64 cycles each for an unaligned
//! 3-byte header, using both Verilator and Icarus. This validates CL against
//! emitted SV for those configurations; no LiteX RTL replay or formal proof
//! is claimed for these two components.

use ratchet::{cl_component, cl_impl, ClTrace, Pending, Poison, TraceValue};

/// One packet-stream beat: endpoint `first`/`last` framing,
/// `payload`, and `param`. See the module documentation for
/// the layout mapping. `P = ()` for a param-less layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct PacketBeat<T, P = ()> {
    pub first: bool,
    pub last: bool,
    pub payload: T,
    pub param: P,
}

impl<T, P> PacketBeat<T, P> {
    pub fn new(first: bool, last: bool, payload: T, param: P) -> Self {
        PacketBeat {
            first,
            last,
            payload,
            param,
        }
    }
}

impl<T> PacketBeat<T, ()> {
    /// Beat for a param-less layout.
    pub fn no_param(first: bool, last: bool, payload: T) -> Self {
        PacketBeat {
            first,
            last,
            payload,
            param: (),
        }
    }
}

// ============================ Arbiter ============================

/// LiteX `packet.Arbiter`: packet-locked round-robin mux.
/// P-class (1-deep holding slot per master, input `ready`
/// waveform differs; grant/presentation/transfer exact
/// under valid-hold). See the module documentation.
#[cl_component(synth)]
pub struct PacketArbiterCL<
    T: Copy + TraceValue + 'static,
    P: Copy + TraceValue + 'static,
    const N: usize,
> {
    /// Per-master holding slots (the P-class buffering).
    #[pending]
    pub req: Vec<Pending<PacketBeat<T, P>>>,
    /// `Status.ongoing` register per master.
    #[state(default = [false; N])]
    pub ongoing: [bool; N],
    /// Round-robin grant register (reset 0).
    #[state(default = 0)]
    pub grant_state: u32,
    /// Transfer claim marker, set by `deq` with the beat.
    #[pending(vis = bypass)]
    pub taken: Pending<PacketBeat<T, P>>,
}

impl<T: Copy + TraceValue + 'static, P: Copy + TraceValue + 'static, const N: usize>
    PacketArbiterCL<T, P, N>
{
    pub fn construct() -> Self {
        assert!(
            N >= 1,
            "PacketArbiterCL requires N >= 1; N = 0 connects nothing upstream"
        );
        let mut s = Self::cl_new();
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, P: Copy + TraceValue + 'static, const N: usize>
    PacketArbiterCL<T, P, N>
{
    /// Master `idx` presents a beat. Accepted iff its holding
    /// slot is free (P-class ready; upstream ready is
    /// grant-and-downstream-ready combinationally).
    #[callee(family, vis = bypass)]
    pub fn enq(&mut self, idx: usize, msg: PacketBeat<T, P>) {
        self.req[idx].set(msg);
    }

    /// Claim the granted master's presented beat, if any.
    #[callee(rdy = self.req[self.grant_state as usize].valid() && !self.taken.valid())]
    pub fn deq(&mut self) -> PacketBeat<T, P> {
        let beat = self.req[self.grant_state as usize].peek();
        self.taken.set(beat);
        beat
    }

    /// Granted master's presented beat (`slave.valid`/data),
    /// no claim. Still returns the beat in a cycle where
    /// `deq` claims it.
    #[callee(rdy = self.req[self.grant_state as usize].valid())]
    pub fn peek(&self) -> PacketBeat<T, P> {
        self.req[self.grant_state as usize].peek()
    }

    /// Current grant register (upstream `grant` signal).
    #[callee]
    pub fn grant(&self) -> u32 {
        self.grant_state
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Request = Status.ongoing combinational value:
        // (presented | ongoing_q) & ~last_accepted, where
        // presented is the holding slot being occupied at any
        // point this cycle (deposited earlier or this cycle).
        let mut request = [false; N];
        let mut i = 0usize;
        while i < N {
            let last_accepted =
                self.taken.valid() && self.grant_state as usize == i && self.taken.peek().last;
            request[i] = (self.req[i].valid() || self.ongoing[i]) && !last_accepted;
            i += 1;
        }
        // Ongoing registers load the combinational ongoing.
        let mut j = 0usize;
        while j < N {
            self.ongoing[j] = request[j];
            j += 1;
        }
        // RoundRobin SP_WITHDRAW: hold while the granted
        // master requests; else grant the next requesting
        // master in cyclic order after the current grant.
        let g = self.grant_state as usize;
        if !request[g] {
            let mut k = 1usize;
            while k < N {
                let t = (g + k) % N;
                if request[t] {
                    self.grant_state = t as u32;
                    break;
                }
                k += 1;
            }
        }
        // The transferred beat leaves its holding slot.
        if self.taken.valid() {
            self.taken.consume();
            self.req[g].consume();
        }
    }
}

// ============================ Dispatcher ============================

/// LiteX `packet.Dispatcher`: packet-locked demux with
/// `sel` presented via `set_sel` each cycle. P-class
/// (1-deep holding slot, input `ready` waveform differs;
/// routing/locking/sinking/transfer exact under
/// valid-hold). Invalid `sel` sinks the packet, as
/// upstream. See the module documentation.
#[cl_component(synth)]
pub struct PacketDispatcherCL<
    T: Copy + TraceValue + 'static,
    P: Copy + TraceValue + 'static,
    const N: usize,
    const ONE_HOT: bool,
> {
    /// Input holding slot (the P-class buffering).
    #[pending(vis = bypass)]
    pub in_req: Pending<PacketBeat<T, P>>,
    /// One marker per output, set by `set_sel` for the
    /// decoded route. Slot validity is control state, so
    /// the route is readable in `deq`/`peek` guards (a
    /// pending payload value would not be).
    #[pending(vis = bypass)]
    pub sel_mark: Vec<Pending<()>>,
    /// Marker set by `set_sel` for an invalid `sel`.
    #[pending(vis = bypass)]
    pub sel_invalid: Pending<()>,
    /// `Status.first` register (reset 1).
    #[state(default = true)]
    pub first_state: bool,
    /// Locked route (`sel_ongoing`); `N` encodes the
    /// invalid-route sink.
    #[state(default = 0)]
    pub sel_ongoing: u32,
    #[state(default = false)]
    pub sel_locked: bool,
    /// Per-output transfer claim markers, set by
    /// `deq[idx]` with the beat. Per-output slots (not one
    /// shared marker) so family entries do not form a
    /// schedule cycle through derived readiness.
    #[pending(vis = bypass)]
    pub taken: Vec<Pending<PacketBeat<T, P>>>,
    /// Invalid-route sink claim marker, set by the sink
    /// block with the beat. Separate from `taken` so the
    /// setters do not form a schedule cycle.
    #[pending(vis = bypass)]
    pub sunk: Pending<PacketBeat<T, P>>,
}

impl<
        T: Copy + TraceValue + 'static,
        P: Copy + TraceValue + 'static,
        const N: usize,
        const ONE_HOT: bool,
    > PacketDispatcherCL<T, P, N, ONE_HOT>
{
    pub fn construct() -> Self {
        assert!(
            N >= 1,
            "PacketDispatcherCL requires N >= 1; N = 0 connects nothing upstream"
        );
        assert!(
            !ONE_HOT || N <= 32,
            "PacketDispatcherCL one-hot sel is a u32: N <= 32"
        );
        let mut s = Self::cl_new();
        s.sel_mark = (0..N).map(|_| Pending::new()).collect();
        s.taken = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<
        T: Copy + TraceValue + 'static,
        P: Copy + TraceValue + 'static,
        const N: usize,
        const ONE_HOT: bool,
    > PacketDispatcherCL<T, P, N, ONE_HOT>
{
    /// Present this cycle's `sel` wire value. Call once per
    /// cycle in which a beat is presented unlocked; ignored
    /// (but accepted) while locked. A second call in one
    /// cycle is not ready, mirroring one wire value.
    #[callee(vis = bypass)]
    pub fn set_sel(&mut self, sel: u32) {
        if N == 1 && !ONE_HOT {
            // Upstream connects the single slave directly and
            // ignores sel entirely.
            self.sel_mark[0].set(());
        } else if ONE_HOT {
            let mut found = false;
            let mut i = 0usize;
            while i < N {
                if sel == 1u32.wrapping_shl(i as u32) {
                    self.sel_mark[i].set(());
                    found = true;
                }
                i += 1;
            }
            if !found {
                self.sel_invalid.set(());
            }
        } else if (sel as usize) < N {
            self.sel_mark[sel as usize].set(());
        } else {
            self.sel_invalid.set(());
        }
    }

    /// Present an input beat. Accepted iff the holding slot
    /// is free (P-class ready).
    #[callee(vis = bypass)]
    pub fn enq(&mut self, msg: PacketBeat<T, P>) {
        self.in_req.set(msg);
    }

    /// Claim the held beat on output `idx`, iff `idx` is the
    /// current (live or locked) route.
    #[callee(family, rdy = self.in_req.valid() && !self.sunk.valid() && ((self.sel_locked && self.sel_ongoing == idx as u32) || (!self.sel_locked && self.sel_mark[idx].valid())))]
    pub fn deq(&mut self, idx: usize) -> PacketBeat<T, P> {
        let beat = self.in_req.peek();
        self.taken[idx].set(beat);
        beat
    }

    /// Held beat as presented on output `idx`
    /// (`slave[idx].valid`/data), no claim.
    #[callee(family, rdy = self.in_req.valid() && ((self.sel_locked && self.sel_ongoing == _idx as u32) || (!self.sel_locked && self.sel_mark[_idx].valid())))]
    pub fn peek(&self, _idx: usize) -> PacketBeat<T, P> {
        self.in_req.peek()
    }

    /// Current route: output index, or `N` for the
    /// invalid-route sink / no `sel` presented this cycle
    /// while unlocked.
    #[callee]
    pub fn route(&self) -> u32 {
        if self.sel_locked {
            self.sel_ongoing
        } else {
            let mut r = N as u32;
            let mut i = 0usize;
            while i < N {
                if self.sel_mark[i].valid() {
                    r = i as u32;
                }
                i += 1;
            }
            r
        }
    }

    /// Invalid-route sink: upstream `default` case drives
    /// `master.ready = 1` with no slave valid, so a beat
    /// presented on an invalid route is accepted and
    /// dropped in that cycle.
    #[once]
    pub fn sink_invalid(&mut self) {
        let invalid_route = (self.sel_locked && self.sel_ongoing as usize >= N)
            || (!self.sel_locked && self.sel_invalid.valid());
        if invalid_route && self.in_req.valid() {
            let beat = self.in_req.peek();
            self.sunk.set(beat);
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        let presented = self.in_req.valid();
        let mut accepted = self.sunk.valid();
        let mut last_accepted = self.sunk.valid() && self.sunk.peek().last;
        let mut t = 0usize;
        while t < N {
            if self.taken[t].valid() {
                accepted = true;
                last_accepted = self.taken[t].peek().last;
            }
            t += 1;
        }
        // Route presented this cycle (locked route wins).
        let mut route = N as u32;
        let mut sel_presented = self.sel_invalid.valid();
        let mut i = 0usize;
        while i < N {
            if self.sel_mark[i].valid() {
                route = i as u32;
                sel_presented = true;
            }
            i += 1;
        }
        if self.sel_locked {
            route = self.sel_ongoing;
            sel_presented = true;
        }
        // Status.first register (cycle-start value decides
        // locking below).
        let first_start = self.first_state;
        if last_accepted {
            self.first_state = true;
        } else if accepted {
            self.first_state = false;
        }
        // Route lock: last-accepted unlocks (priority);
        // else first beat presented while unlocked locks
        // the presented route, accepted or stalled.
        if last_accepted {
            self.sel_locked = false;
        } else if first_start && presented && !self.sel_locked && sel_presented {
            self.sel_ongoing = route;
            self.sel_locked = true;
        }
        // Consume this cycle's markers and claimed beat.
        let mut j = 0usize;
        while j < N {
            if self.sel_mark[j].valid() {
                self.sel_mark[j].consume();
            }
            j += 1;
        }
        if self.sel_invalid.valid() {
            self.sel_invalid.consume();
        }
        let mut u = 0usize;
        while u < N {
            if self.taken[u].valid() {
                self.taken[u].consume();
            }
            u += 1;
        }
        if self.sunk.valid() {
            self.sunk.consume();
        }
        if accepted {
            self.in_req.consume();
        }
    }
}

// ============================ PacketFIFO ============================

/// LiteX `packet.PacketFIFO`: payload FIFO + param FIFO,
/// param enqueued on the accepted `last` beat, output
/// valid gated on param presence. E-class. See the module
/// documentation for inner-FIFO semantics per depth /
/// `BUFFERED`, the phantom-packet gating, and the
/// degenerate `PAYLOAD_DEPTH == 0` case (never ready /
/// never valid, exactly as upstream).
#[cl_component(synth)]
pub struct PacketFifoCL<
    T: Copy + TraceValue + 'static,
    P: Copy + TraceValue + 'static,
    const PAYLOAD_DEPTH: usize,
    const PARAM_DEPTH: usize,
    const BUFFERED: bool,
> {
    /// Payload FIFO storage (depth >= 2 path; unused slots
    /// in the depth-1 / buffered-output paths are never
    /// read before being written).
    #[state(uninit)]
    pub pay_data: [Poison<PacketBeat<T, ()>>; PAYLOAD_DEPTH],
    #[state(default = 0)]
    pub pay_head: u32,
    #[state(default = 0)]
    pub pay_tail: u32,
    /// Payload level: total occupancy unbuffered, inner
    /// occupancy buffered (depth >= 2).
    #[state(default = 0)]
    pub pay_level: u32,
    /// Registered output word/valid: depth-1 `Buffer` path
    /// and buffered prefetch register.
    #[state(uninit)]
    pub pay_out_data: Poison<PacketBeat<T, ()>>,
    #[state(default = false)]
    pub pay_out_valid: bool,
    /// Param FIFO storage: `PARAM_DEPTH` array entries
    /// plus `param_extra`, together the upstream
    /// `PARAM_DEPTH + 1` depth (`PARAM_DEPTH + 1` is not
    /// a stable const-generic array length, and a `Vec`
    /// of state is not sanctioned component storage).
    /// Index `PARAM_DEPTH` is `param_extra`.
    #[state(uninit)]
    pub param_data: [Poison<P>; PARAM_DEPTH],
    #[state(uninit)]
    pub param_extra: Poison<P>,
    #[state(default = 0)]
    pub param_head: u32,
    #[state(default = 0)]
    pub param_tail: u32,
    #[state(default = 0)]
    pub param_level: u32,
    #[state(uninit)]
    pub param_out_data: Poison<P>,
    #[state(default = false)]
    pub param_out_valid: bool,
    /// Accepted sink beat claim.
    #[pending(vis = pipe)]
    pub in_req: Pending<PacketBeat<T, P>>,
    /// Output transfer claim (`source.valid & source.ready`).
    #[pending(vis = bypass)]
    pub taken: Pending<()>,
    /// Transfer claim on a `last` beat (param pop / param
    /// depth-1 refill ready). A separate control marker
    /// because guards cannot read pending payload.
    #[pending(vis = bypass)]
    pub taken_last: Pending<()>,
}

impl<
        T: Copy + TraceValue + 'static,
        P: Copy + TraceValue + 'static,
        const PAYLOAD_DEPTH: usize,
        const PARAM_DEPTH: usize,
        const BUFFERED: bool,
    > PacketFifoCL<T, P, PAYLOAD_DEPTH, PARAM_DEPTH, BUFFERED>
{
    pub fn construct() -> Self {
        // PAYLOAD_DEPTH == 0 is allowed: it is the
        // degenerate never-ready/never-valid upstream
        // composition (see module docs), not a passthrough.
        assert!(
            !(BUFFERED && PAYLOAD_DEPTH >= 2 && PARAM_DEPTH == 0),
            "PacketFifoCL buffered payload with depth-1 param FIFO asserts valid before data upstream; excluded, see module docs"
        );
        Self::cl_new()
    }
}

#[cl_impl]
impl<
        T: Copy + TraceValue + 'static,
        P: Copy + TraceValue + 'static,
        const PAYLOAD_DEPTH: usize,
        const PARAM_DEPTH: usize,
        const BUFFERED: bool,
    > PacketFifoCL<T, P, PAYLOAD_DEPTH, PARAM_DEPTH, BUFFERED>
{
    // Sink ready = payload writable & param writable.
    // PAYLOAD_DEPTH == 0 satisfies neither payload
    // disjunct, so enq is never ready (module docs).
    // Depth-1 FIFOs have combinational refill ready
    // (`!valid | re`); `re` is the same-cycle transfer
    // claim, sequenced before the producer by `vis = pipe`.
    // Depth >= 2 writable is registered level only (no
    // same-cycle refill), buffered on the inner level.
    #[callee(
        rdy = ((PAYLOAD_DEPTH == 1 && (!self.pay_out_valid || self.taken.valid()))
            || (PAYLOAD_DEPTH >= 2 && self.pay_level < PAYLOAD_DEPTH as u32))
            && ((PARAM_DEPTH == 0 && (!self.param_out_valid || self.taken_last.valid()))
                || (PARAM_DEPTH >= 1 && self.param_level < (PARAM_DEPTH + 1) as u32)),
        vis = pipe
    )]
    pub fn enq(&mut self, msg: PacketBeat<T, P>) {
        self.in_req.set(msg);
    }

    // Output valid = param readable (and, on every
    // reachable state equivalently, payload readable; see
    // module docs).
    #[callee(rdy = ((self.param_out_valid && (BUFFERED || PARAM_DEPTH == 0))
        || (!BUFFERED && PARAM_DEPTH >= 1 && self.param_level > 0))
        && ((self.pay_out_valid && (BUFFERED || PAYLOAD_DEPTH == 1))
            || (!BUFFERED && PAYLOAD_DEPTH >= 2 && self.pay_level > 0))
        && !self.taken.valid())]
    pub fn deq(&mut self) -> PacketBeat<T, P> {
        let pay = if BUFFERED || PAYLOAD_DEPTH <= 1 {
            self.pay_out_data.get()
        } else {
            self.pay_data[self.pay_head as usize].get()
        };
        let param = if BUFFERED || PARAM_DEPTH == 0 {
            self.param_out_data.get()
        } else if (self.param_head as usize) < PARAM_DEPTH {
            self.param_data[self.param_head as usize].get()
        } else {
            self.param_extra.get()
        };
        let beat = PacketBeat {
            first: pay.first,
            last: pay.last,
            payload: pay.payload,
            param,
        };
        self.taken.set(());
        if beat.last {
            self.taken_last.set(());
        }
        beat
    }

    /// Output head beat (`source.valid`/data/param), no
    /// claim. Still returns the beat in a cycle where
    /// `deq` claims it.
    #[callee(rdy = ((self.param_out_valid && (BUFFERED || PARAM_DEPTH == 0))
        || (!BUFFERED && PARAM_DEPTH >= 1 && self.param_level > 0))
        && ((self.pay_out_valid && (BUFFERED || PAYLOAD_DEPTH == 1))
            || (!BUFFERED && PAYLOAD_DEPTH >= 2 && self.pay_level > 0)))]
    pub fn peek(&self) -> PacketBeat<T, P> {
        let pay = if BUFFERED || PAYLOAD_DEPTH <= 1 {
            self.pay_out_data.get()
        } else {
            self.pay_data[self.pay_head as usize].get()
        };
        let param = if BUFFERED || PARAM_DEPTH == 0 {
            self.param_out_data.get()
        } else if (self.param_head as usize) < PARAM_DEPTH {
            self.param_data[self.param_head as usize].get()
        } else {
            self.param_extra.get()
        };
        let beat = PacketBeat {
            first: pay.first,
            last: pay.last,
            payload: pay.payload,
            param,
        };
        beat
    }

    /// Payload FIFO level (upstream `payload_fifo.level`).
    #[callee]
    pub fn payload_level(&self) -> u32 {
        if PAYLOAD_DEPTH == 0 {
            0
        } else if PAYLOAD_DEPTH == 1 {
            self.pay_out_valid as u32
        } else if BUFFERED {
            self.pay_level + self.pay_out_valid as u32
        } else {
            self.pay_level
        }
    }

    /// Param FIFO level (upstream `param_fifo.level`),
    /// counting the internal `PARAM_DEPTH + 1` depth.
    #[callee]
    pub fn param_level_query(&self) -> u32 {
        if PARAM_DEPTH == 0 {
            self.param_out_valid as u32
        } else if BUFFERED {
            self.param_level + self.param_out_valid as u32
        } else {
            self.param_level
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        let pay_re = self.taken.valid();
        let param_re = self.taken_last.valid();
        if pay_re {
            self.taken.consume();
        }
        if param_re {
            self.taken_last.consume();
        }
        // Writes happen only on an accepted enq: payload
        // every beat, param only on `last`. This is the
        // phantom-packet gating (see module docs).
        let mut pay_we = false;
        let mut param_we = false;
        let mut pay_in: Option<PacketBeat<T, ()>> = None;
        let mut param_in: Option<P> = None;
        if self.in_req.valid() {
            let beat = self.in_req.consume();
            pay_we = true;
            pay_in = Some(PacketBeat {
                first: beat.first,
                last: beat.last,
                payload: beat.payload,
                param: (),
            });
            param_we = beat.last;
            param_in = Some(beat.param);
        }
        // ---- payload FIFO ----
        if PAYLOAD_DEPTH == 0 {
            // Wire upstream, gated dead by the param FIFO:
            // pay_we/pay_re can never fire (enq/deq never
            // ready), so there is nothing to update.
        } else if PAYLOAD_DEPTH == 1 {
            // Buffer (PipeValid): load on !valid | re.
            if !self.pay_out_valid || pay_re {
                self.pay_out_valid = pay_we;
                if pay_we {
                    self.pay_out_data.set(pay_in.unwrap());
                }
            }
        } else if BUFFERED {
            // Prefetch inner head into the output register.
            let prefetch = self.pay_level > 0 && (!self.pay_out_valid || pay_re);
            if prefetch {
                let v = self.pay_data[self.pay_head as usize].get();
                self.pay_out_data.set(v);
                self.pay_head = if self.pay_head + 1 == PAYLOAD_DEPTH as u32 {
                    0
                } else {
                    self.pay_head + 1
                };
                self.pay_level -= 1;
                self.pay_out_valid = true;
            } else if pay_re {
                self.pay_out_valid = false;
            }
            if pay_we {
                self.pay_data[self.pay_tail as usize].set(pay_in.unwrap());
                self.pay_tail = if self.pay_tail + 1 == PAYLOAD_DEPTH as u32 {
                    0
                } else {
                    self.pay_tail + 1
                };
                self.pay_level += 1;
            }
        } else {
            if pay_re {
                self.pay_head = if self.pay_head + 1 == PAYLOAD_DEPTH as u32 {
                    0
                } else {
                    self.pay_head + 1
                };
                self.pay_level -= 1;
            }
            if pay_we {
                self.pay_data[self.pay_tail as usize].set(pay_in.unwrap());
                self.pay_tail = if self.pay_tail + 1 == PAYLOAD_DEPTH as u32 {
                    0
                } else {
                    self.pay_tail + 1
                };
                self.pay_level += 1;
            }
        }
        // ---- param FIFO (internal depth PARAM_DEPTH + 1) ----
        let param_depth = (PARAM_DEPTH + 1) as u32;
        if PARAM_DEPTH == 0 {
            if !self.param_out_valid || param_re {
                self.param_out_valid = param_we;
                if param_we {
                    self.param_out_data.set(param_in.unwrap());
                }
            }
        } else if BUFFERED {
            let prefetch = self.param_level > 0 && (!self.param_out_valid || param_re);
            if prefetch {
                let v = if (self.param_head as usize) < PARAM_DEPTH {
                    self.param_data[self.param_head as usize].get()
                } else {
                    self.param_extra.get()
                };
                self.param_out_data.set(v);
                self.param_head = if self.param_head + 1 == param_depth {
                    0
                } else {
                    self.param_head + 1
                };
                self.param_level -= 1;
                self.param_out_valid = true;
            } else if param_re {
                self.param_out_valid = false;
            }
            if param_we {
                if (self.param_tail as usize) < PARAM_DEPTH {
                    self.param_data[self.param_tail as usize].set(param_in.unwrap());
                } else {
                    self.param_extra.set(param_in.unwrap());
                }
                self.param_tail = if self.param_tail + 1 == param_depth {
                    0
                } else {
                    self.param_tail + 1
                };
                self.param_level += 1;
            }
        } else {
            if param_re {
                self.param_head = if self.param_head + 1 == param_depth {
                    0
                } else {
                    self.param_head + 1
                };
                self.param_level -= 1;
            }
            if param_we {
                if (self.param_tail as usize) < PARAM_DEPTH {
                    self.param_data[self.param_tail as usize].set(param_in.unwrap());
                } else {
                    self.param_extra.set(param_in.unwrap());
                }
                self.param_tail = if self.param_tail + 1 == param_depth {
                    0
                } else {
                    self.param_tail + 1
                };
                self.param_level += 1;
            }
        }
    }
}

// ============================ Header insertion/removal ============================
//
// This section translates LiteX Packetizer/Depacketizer from
// litex/soc/interconnect/packet.py at 0795032fce382837c6c8b27ab08e0ea2bf26ecea.
// Copyright (c) 2015-2024 Florent Kermarrec; 2019 Vamsi K Vytla.
// SPDX-License-Identifier: BSD-2-Clause. Modified by Ratchet contributors:
// the endpoint's named parameter fields are represented here by an ordered
// packed-bit layout, and each block is exposed as a cycle-level step callee.
// The original BSD-2-Clause conditions and disclaimer apply; no MIT grant is
// claimed for these translated components.

use ratchet::Bits;

/// One field in LiteX `Header.fields`, expressed as packed-bit offsets.
/// `header_bit_offset` is `byte * 8 + offset`; `param_bit_offset` selects
/// the field in the packed endpoint parameter. Keep descriptors in the same
/// lexical order as LiteX's `sorted(fields.items())`. When
/// `swap_field_bytes` is true, `width_bits` must be a multiple of eight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct PacketHeaderField {
    pub header_bit_offset: u32,
    pub param_bit_offset: u32,
    pub width_bits: u32,
    pub swap_field_bytes: bool,
}

impl PacketHeaderField {
    pub const fn new(
        header_bit_offset: u32,
        param_bit_offset: u32,
        width_bits: u32,
        swap_field_bytes: bool,
    ) -> Self {
        Self {
            header_bit_offset,
            param_bit_offset,
            width_bits,
            swap_field_bytes,
        }
    }
}

/// Packed data/parameter representation of a LiteX stream endpoint beat.
/// `keep` and `error` are low-lane-first byte masks; set the corresponding
/// component const flag false when that endpoint signal is absent. `param`
/// is the packed source/destination parameter bus used by `PacketHeaderField`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct PacketHeaderBeat<const DATA_BITS: usize, const PARAM_BITS: usize> {
    pub first: bool,
    pub last: bool,
    pub data: Bits<DATA_BITS>,
    pub keep: u64,
    pub param: Bits<PARAM_BITS>,
    pub error: u64,
}

impl<const DATA_BITS: usize, const PARAM_BITS: usize> PacketHeaderBeat<DATA_BITS, PARAM_BITS> {
    pub fn new(
        first: bool,
        last: bool,
        data: Bits<DATA_BITS>,
        keep: u64,
        param: Bits<PARAM_BITS>,
        error: u64,
    ) -> Self {
        Self {
            first,
            last,
            data,
            keep,
            param,
            error,
        }
    }
}

/// Inputs for one stream cycle. `fields` is an elaboration-static layout in
/// LiteX; it is explicit on this step port so the single-component SV emitter
/// can specialize either block without hidden constructor configuration. Keep
/// it unchanged for all cycles of a packet (and normally for the whole design).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct PacketHeaderCycle<const DATA_BITS: usize, const PARAM_BITS: usize, const FIELDS: usize> {
    pub sink_valid: bool,
    pub sink: PacketHeaderBeat<DATA_BITS, PARAM_BITS>,
    pub source_ready: bool,
    pub fields: [PacketHeaderField; FIELDS],
}

/// Stream signals observed for one cycle. `source` is meaningful when
/// `source_valid` is true; `sink_ready` and `source_valid` are the cycle's
/// ready/valid signals, not transfer events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct PacketHeaderResult<const DATA_BITS: usize, const PARAM_BITS: usize> {
    pub sink_ready: bool,
    pub source_valid: bool,
    pub source: PacketHeaderBeat<DATA_BITS, PARAM_BITS>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct PacketHeaderTxn<const DATA_BITS: usize, const PARAM_BITS: usize> {
    sink_valid: bool,
    sink: PacketHeaderBeat<DATA_BITS, PARAM_BITS>,
    source_ready: bool,
    result: PacketHeaderResult<DATA_BITS, PARAM_BITS>,
}

#[ratchet::cl_pure]
pub mod pure {
    use super::{Bits, PacketHeaderBeat, PacketHeaderField, PacketHeaderResult};

    pub fn low_mask(width: u32) -> u64 {
        if width == 0 {
            0
        } else if width >= 64 {
            !0u64
        } else {
            (!0u64).wrapping_shr(64u32.wrapping_sub(width))
        }
    }

    pub fn field_param_bit(field: PacketHeaderField, bit: u32) -> u32 {
        if field.swap_field_bytes {
            let byte = bit / 8;
            let bit_in_byte = bit % 8;
            field.param_bit_offset + (field.width_bits / 8 - 1 - byte) * 8 + bit_in_byte
        } else {
            field.param_bit_offset + bit
        }
    }

    pub fn validate_fields<
        const HEADER_BYTES: usize,
        const PARAM_BITS: usize,
        const FIELDS: usize,
    >(
        fields: [PacketHeaderField; FIELDS],
    ) {
        for i in 0..FIELDS {
            let f = fields[i];
            let header_end = f.header_bit_offset.checked_add(f.width_bits);
            let param_end = f.param_bit_offset.checked_add(f.width_bits);
            assert!(f.width_bits > 0, "PacketHeaderField width must be nonzero");
            assert!(
                header_end.is_some() && header_end.unwrap() <= (HEADER_BYTES as u32) * 8,
                "PacketHeaderField exceeds header width"
            );
            assert!(
                param_end.is_some() && param_end.unwrap() <= PARAM_BITS as u32,
                "PacketHeaderField exceeds parameter width"
            );
            assert!(
                !f.swap_field_bytes || f.width_bits % 8 == 0,
                "byte-swapped PacketHeaderField width must be byte-aligned"
            );
        }
    }

    pub fn insert_header_range<
        const DATA_BITS: usize,
        const PARAM_BITS: usize,
        const FIELDS: usize,
    >(
        param: Bits<PARAM_BITS>,
        fields: [PacketHeaderField; FIELDS],
        range_start: u32,
        range_bits: u32,
        data: &mut Bits<DATA_BITS>,
    ) {
        let range_end = range_start + range_bits;
        for fidx in 0..FIELDS {
            let field = fields[fidx];
            for bit in 0..PARAM_BITS {
                let bit_u32 = bit as u32;
                if bit_u32 < field.width_bits {
                    let header_bit = field.header_bit_offset + bit_u32;
                    if header_bit >= range_start && header_bit < range_end {
                        let dest_bit = header_bit - range_start;
                        let src_bit = field_param_bit(field, bit_u32);
                        data.set(dest_bit as usize, param.get(src_bit as usize));
                    }
                }
            }
        }
    }

    pub fn capture_header_bytes<const DATA_BITS: usize, const HEADER_BYTES: usize>(
        header: &mut [u8; HEADER_BYTES],
        data: Bits<DATA_BITS>,
        header_offset: u32,
        bytes: u32,
    ) {
        for byte in 0..HEADER_BYTES {
            if (byte as u32) < bytes && header_offset + (byte as u32) < HEADER_BYTES as u32 {
                let mut value = 0u8;
                for bit in 0..8 {
                    if data.get(byte * 8 + bit) {
                        value |= 1u8.wrapping_shl(bit as u32);
                    }
                }
                header[(header_offset + byte as u32) as usize] = value;
            }
        }
    }

    pub fn decode_header<
        const PARAM_BITS: usize,
        const HEADER_BYTES: usize,
        const FIELDS: usize,
    >(
        header: [u8; HEADER_BYTES],
        fields: [PacketHeaderField; FIELDS],
    ) -> Bits<PARAM_BITS> {
        let mut param = Bits::<PARAM_BITS>::ZERO;
        for fidx in 0..FIELDS {
            let field = fields[fidx];
            for bit in 0..PARAM_BITS {
                let bit_u32 = bit as u32;
                if bit_u32 < field.width_bits {
                    let header_bit = field.header_bit_offset + bit_u32;
                    let byte = (header_bit / 8) as usize;
                    let bit_in_byte = header_bit % 8;
                    let value = header[byte].wrapping_shr(bit_in_byte) & 1 != 0;
                    let param_bit = field_param_bit(field, bit_u32);
                    param.set(param_bit as usize, value);
                }
            }
        }
        param
    }

    pub fn data_byte<const DATA_BITS: usize>(data: Bits<DATA_BITS>, byte: u32) -> u8 {
        let mut value = 0u8;
        for bit in 0..8 {
            if data.get((byte * 8 + bit) as usize) {
                value |= 1u8.wrapping_shl(bit as u32);
            }
        }
        value
    }

    pub fn put_byte<const DATA_BITS: usize>(data: &mut Bits<DATA_BITS>, byte: u32, value: u8) {
        for bit in 0..8 {
            data.set(
                (byte * 8 + bit) as usize,
                value.wrapping_shr(bit as u32) & 1 != 0,
            );
        }
    }

    pub fn packetizer_eval<
        const DATA_BITS: usize,
        const PARAM_BITS: usize,
        const HEADER_BYTES: usize,
        const FIELDS: usize,
        const WITH_KEEP: bool,
        const WITH_FIRST: bool,
        const WITH_ERROR: bool,
    >(
        state: u32,
        count: u32,
        tail_data: Bits<DATA_BITS>,
        tail_keep: u64,
        tail_error: u64,
        flush: bool,
        cycle: super::PacketHeaderCycle<DATA_BITS, PARAM_BITS, FIELDS>,
    ) -> PacketHeaderResult<DATA_BITS, PARAM_BITS> {
        assert!(
            DATA_BITS >= 8 && DATA_BITS <= 512 && DATA_BITS % 8 == 0,
            "PacketizerCL DATA_BITS must be byte-aligned in 8..=512"
        );
        assert!(
            HEADER_BYTES > 0 && HEADER_BYTES <= 512,
            "PacketizerCL HEADER_BYTES must be in 1..=512"
        );
        assert!(
            PARAM_BITS > 0 && PARAM_BITS <= 512,
            "PacketizerCL PARAM_BITS must be in 1..=512"
        );
        validate_fields::<HEADER_BYTES, PARAM_BITS, FIELDS>(cycle.fields);
        let data_bytes = (DATA_BITS / 8) as u32;
        let full_keep = low_mask(data_bytes);
        let header_words = (HEADER_BYTES as u32) / data_bytes;
        let header_leftover = (HEADER_BYTES as u32) % data_bytes;
        let aligned = header_leftover == 0;
        let header_beats = header_words + if aligned { 0 } else { 1 };
        let last_header = count == header_beats - 1;
        let mut result = PacketHeaderResult {
            sink_ready: false,
            source_valid: false,
            source: PacketHeaderBeat {
                first: false,
                last: false,
                data: Bits::<DATA_BITS>::ZERO,
                keep: full_keep,
                param: Bits::<PARAM_BITS>::ZERO,
                error: 0,
            },
        };

        if state == 0 {
            result.sink_ready = count == 0;
            let outside_packet = WITH_FIRST && cycle.sink_valid && count == 0 && !cycle.sink.first;
            if cycle.sink_valid && !outside_packet {
                result.source_valid = true;
                result.source.first = count == 0;
                let empty = WITH_KEEP && cycle.sink.last && cycle.sink.keep == 0;
                let wrap = if aligned {
                    false
                } else if WITH_KEEP {
                    cycle
                        .sink
                        .keep
                        .wrapping_shr(data_bytes.wrapping_sub(header_leftover))
                        != 0
                } else {
                    true
                };
                let header_last = if aligned {
                    empty
                } else if WITH_KEEP {
                    cycle.sink.last && !wrap
                } else {
                    false
                };
                result.source.last = last_header && header_last;
                if aligned {
                    let mut output_data = Bits::<DATA_BITS>::ZERO;
                    insert_header_range::<DATA_BITS, PARAM_BITS, FIELDS>(
                        cycle.sink.param,
                        cycle.fields,
                        count * DATA_BITS as u32,
                        DATA_BITS as u32,
                        &mut output_data,
                    );
                    result.source.data = output_data;
                    result.source.keep = full_keep;
                } else if last_header {
                    let header_bits = header_leftover * 8;
                    let tail_bytes = data_bytes - header_leftover;
                    let mut output_data = Bits::<DATA_BITS>::ZERO;
                    insert_header_range::<DATA_BITS, PARAM_BITS, FIELDS>(
                        cycle.sink.param,
                        cycle.fields,
                        count * DATA_BITS as u32,
                        header_bits,
                        &mut output_data,
                    );
                    for bit in 0..DATA_BITS {
                        let bit_u32 = bit as u32;
                        if bit_u32 < tail_bytes * 8 {
                            output_data
                                .set((header_bits + bit_u32) as usize, cycle.sink.data.get(bit));
                        }
                    }
                    result.source.data = output_data;
                    if WITH_KEEP {
                        result.source.keep = low_mask(header_leftover)
                            | ((cycle.sink.keep & low_mask(tail_bytes))
                                .wrapping_shl(header_leftover));
                    }
                    if WITH_ERROR {
                        result.source.error = (cycle.sink.error & low_mask(tail_bytes))
                            .wrapping_shl(header_leftover);
                    }
                } else {
                    let mut output_data = Bits::<DATA_BITS>::ZERO;
                    insert_header_range::<DATA_BITS, PARAM_BITS, FIELDS>(
                        cycle.sink.param,
                        cycle.fields,
                        count * DATA_BITS as u32,
                        DATA_BITS as u32,
                        &mut output_data,
                    );
                    result.source.data = output_data;
                    result.source.keep = full_keep;
                }
                let header_ready = if aligned { empty } else { true };
                result.sink_ready = last_header && header_ready && cycle.source_ready;
            }
        } else if aligned {
            result.sink_ready = cycle.source_ready;
            result.source_valid = cycle.sink_valid;
            result.source = PacketHeaderBeat {
                first: cycle.sink.first,
                last: cycle.sink.last,
                data: cycle.sink.data,
                keep: if WITH_KEEP {
                    cycle.sink.keep
                } else {
                    full_keep
                },
                param: cycle.sink.param,
                error: if WITH_ERROR { cycle.sink.error } else { 0 },
            };
        } else {
            let tail_bytes = data_bytes - header_leftover;
            let tail_bits = tail_bytes * 8;
            let leftover_bits = header_leftover * 8;
            let wrap = if WITH_KEEP {
                cycle.sink.keep.wrapping_shr(tail_bytes) != 0
            } else {
                true
            };
            result.source_valid = cycle.sink_valid || flush;
            result.source.last = if WITH_KEEP {
                flush || (cycle.sink.last && !wrap)
            } else {
                flush
            };
            for bit in 0..DATA_BITS {
                let bit_u32 = bit as u32;
                if bit_u32 < leftover_bits {
                    result
                        .source
                        .data
                        .set(bit, tail_data.get((tail_bits + bit_u32) as usize));
                }
            }
            for bit in 0..DATA_BITS {
                let bit_u32 = bit as u32;
                if bit_u32 < tail_bits && !flush {
                    result
                        .source
                        .data
                        .set((leftover_bits + bit_u32) as usize, cycle.sink.data.get(bit));
                }
            }
            if WITH_KEEP {
                result.source.keep = (tail_keep.wrapping_shr(tail_bytes)
                    & low_mask(header_leftover))
                    | (if flush {
                        0
                    } else {
                        (cycle.sink.keep & low_mask(tail_bytes)).wrapping_shl(header_leftover)
                    });
            }
            if WITH_ERROR {
                result.source.error = (tail_error.wrapping_shr(tail_bytes)
                    & low_mask(header_leftover))
                    | (if flush {
                        0
                    } else {
                        (cycle.sink.error & low_mask(tail_bytes)).wrapping_shl(header_leftover)
                    });
            }
            result.sink_ready = result.source_valid && cycle.source_ready && !flush;
        }
        result
    }

    pub fn depacketizer_eval<
        const DATA_BITS: usize,
        const PARAM_BITS: usize,
        const HEADER_BYTES: usize,
        const FIELDS: usize,
        const WITH_KEEP: bool,
        const WITH_ERROR: bool,
    >(
        state: u32,
        fsm_from_idle: bool,
        data_copy_first: bool,
        header: [u8; HEADER_BYTES],
        saved_data: Bits<DATA_BITS>,
        saved_keep: u64,
        saved_error: u64,
        flush: bool,
        cycle: super::PacketHeaderCycle<DATA_BITS, PARAM_BITS, FIELDS>,
    ) -> PacketHeaderResult<DATA_BITS, PARAM_BITS> {
        assert!(
            DATA_BITS >= 8 && DATA_BITS <= 512 && DATA_BITS % 8 == 0,
            "DepacketizerCL DATA_BITS must be byte-aligned in 8..=512"
        );
        assert!(
            HEADER_BYTES > 0 && HEADER_BYTES <= 512,
            "DepacketizerCL HEADER_BYTES must be in 1..=512"
        );
        assert!(
            PARAM_BITS > 0 && PARAM_BITS <= 512,
            "DepacketizerCL PARAM_BITS must be in 1..=512"
        );
        validate_fields::<HEADER_BYTES, PARAM_BITS, FIELDS>(cycle.fields);
        let data_bytes = (DATA_BITS / 8) as u32;
        let full_keep = low_mask(data_bytes);
        let header_leftover = (HEADER_BYTES as u32) % data_bytes;
        let header_param = decode_header::<PARAM_BITS, HEADER_BYTES, FIELDS>(header, cycle.fields);
        let mut result = PacketHeaderResult {
            sink_ready: false,
            source_valid: false,
            source: PacketHeaderBeat {
                first: false,
                last: false,
                data: Bits::<DATA_BITS>::ZERO,
                keep: full_keep,
                param: header_param,
                error: 0,
            },
        };
        if state == 0 || state == 1 {
            result.sink_ready = true;
        } else if state == 2 {
            result.sink_ready = cycle.source_ready;
            result.source_valid = cycle.sink_valid;
            result.source.first = data_copy_first;
            result.source.last = cycle.sink.last;
            result.source.data = cycle.sink.data;
            result.source.keep = if WITH_KEEP {
                cycle.sink.keep
            } else {
                full_keep
            };
            result.source.error = if WITH_ERROR { cycle.sink.error } else { 0 };
        } else {
            let tail_bytes = data_bytes - header_leftover;
            let tail_bits = tail_bytes * 8;
            let leftover_bits = header_leftover * 8;
            let flush_needed = if WITH_KEEP {
                cycle.sink.keep.wrapping_shr(header_leftover) != 0
            } else {
                fsm_from_idle
            };
            if fsm_from_idle {
                result.sink_ready = true;
                result.source_valid = false;
            } else {
                result.source_valid = cycle.sink_valid || flush;
                result.sink_ready = result.source_valid && cycle.source_ready && !flush;
            }
            result.source.first = data_copy_first && result.source_valid;
            result.source.last = flush || (cycle.sink.last && !flush_needed);
            for bit in 0..DATA_BITS {
                let bit_u32 = bit as u32;
                if bit_u32 < tail_bits {
                    result
                        .source
                        .data
                        .set(bit, saved_data.get((leftover_bits + bit_u32) as usize));
                }
            }
            for bit in 0..DATA_BITS {
                let bit_u32 = bit as u32;
                if bit_u32 < leftover_bits && !flush {
                    result
                        .source
                        .data
                        .set((tail_bits + bit_u32) as usize, cycle.sink.data.get(bit));
                }
            }
            if WITH_KEEP {
                result.source.keep = (saved_keep.wrapping_shr(header_leftover)
                    & low_mask(tail_bytes))
                    | (if flush {
                        0
                    } else {
                        (cycle.sink.keep & low_mask(header_leftover)).wrapping_shl(tail_bytes)
                    });
            }
            if WITH_ERROR {
                result.source.error = (saved_error.wrapping_shr(header_leftover)
                    & low_mask(tail_bytes))
                    | (if flush {
                        0
                    } else {
                        (cycle.sink.error & low_mask(header_leftover)).wrapping_shl(tail_bytes)
                    });
            }
        }
        result
    }
}

/// LiteX `packet.Packetizer`: prepend a packed header, with the original
/// IDLE/COPY control and a saved tail for unaligned headers. A final zero
/// `keep` on `last` represents a header-only packet when `WITH_KEEP` is true.
/// `WITH_FIRST` drops beats outside packets. The cycle-step contract follows
/// LiteX's combinational ready/valid outputs; `step` may be called once/cycle.
/// Its input is a complete proposed sink beat, and it returns that cycle's
/// sink/source wires before the next edge commits accepted transfers.
#[cl_component(synth)]
pub struct PacketizerCL<
    const DATA_BITS: usize,
    const PARAM_BITS: usize,
    const HEADER_BYTES: usize,
    const FIELDS: usize,
    const WITH_KEEP: bool,
    const WITH_FIRST: bool,
    const WITH_ERROR: bool,
> {
    #[state(default = 0)]
    pub state: u32,
    #[state(default = 0)]
    pub count: u32,
    #[state(default = Bits::<DATA_BITS>::ZERO)]
    pub tail_data: Bits<DATA_BITS>,
    #[state(default = 0)]
    pub tail_keep: u64,
    #[state(default = 0)]
    pub tail_error: u64,
    #[state(default = false)]
    pub flush: bool,
    #[pending(vis = bypass)]
    pub cycle_req: Pending<PacketHeaderTxn<DATA_BITS, PARAM_BITS>>,
}

impl<
        const DATA_BITS: usize,
        const PARAM_BITS: usize,
        const HEADER_BYTES: usize,
        const FIELDS: usize,
        const WITH_KEEP: bool,
        const WITH_FIRST: bool,
        const WITH_ERROR: bool,
    > PacketizerCL<DATA_BITS, PARAM_BITS, HEADER_BYTES, FIELDS, WITH_KEEP, WITH_FIRST, WITH_ERROR>
{
    pub fn construct() -> Self {
        assert!(
            DATA_BITS >= 8 && DATA_BITS <= 512 && DATA_BITS % 8 == 0,
            "PacketizerCL DATA_BITS must be byte-aligned in 8..=512"
        );
        assert!(
            HEADER_BYTES > 0 && HEADER_BYTES <= 512,
            "PacketizerCL HEADER_BYTES must be in 1..=512"
        );
        assert!(
            PARAM_BITS > 0 && PARAM_BITS <= 512,
            "PacketizerCL PARAM_BITS must be in 1..=512"
        );
        assert!(
            (DATA_BITS / 8) <= 64,
            "PacketizerCL byte masks support at most 64 lanes"
        );
        Self::cl_new()
    }
}

#[cl_impl]
impl<
        const DATA_BITS: usize,
        const PARAM_BITS: usize,
        const HEADER_BYTES: usize,
        const FIELDS: usize,
        const WITH_KEEP: bool,
        const WITH_FIRST: bool,
        const WITH_ERROR: bool,
    > PacketizerCL<DATA_BITS, PARAM_BITS, HEADER_BYTES, FIELDS, WITH_KEEP, WITH_FIRST, WITH_ERROR>
{
    #[callee(vis = bypass)]
    pub fn step(
        &mut self,
        cycle: PacketHeaderCycle<DATA_BITS, PARAM_BITS, FIELDS>,
    ) -> PacketHeaderResult<DATA_BITS, PARAM_BITS> {
        let result = pure::packetizer_eval::<
            DATA_BITS,
            PARAM_BITS,
            HEADER_BYTES,
            FIELDS,
            WITH_KEEP,
            WITH_FIRST,
            WITH_ERROR,
        >(
            self.state,
            self.count,
            self.tail_data,
            self.tail_keep,
            self.tail_error,
            self.flush,
            cycle,
        );
        self.cycle_req.set(PacketHeaderTxn {
            sink_valid: cycle.sink_valid,
            sink: cycle.sink,
            source_ready: cycle.source_ready,
            result,
        });
        result
    }

    #[commit]
    pub fn apply(&mut self) {
        if self.cycle_req.valid() {
            let txn = self.cycle_req.consume();
            let sink_fire = txn.sink_valid && txn.result.sink_ready;
            let source_fire = txn.result.source_valid && txn.source_ready;
            let data_bytes = (DATA_BITS / 8) as u32;
            let header_leftover = (HEADER_BYTES as u32) % data_bytes;
            let aligned = header_leftover == 0;
            if self.state == 0 {
                let outside_packet =
                    WITH_FIRST && txn.sink_valid && self.count == 0 && !txn.sink.first;
                if !outside_packet && source_fire {
                    let header_words = (HEADER_BYTES as u32) / data_bytes;
                    let header_beats = header_words + if aligned { 0 } else { 1 };
                    if self.count == header_beats - 1 {
                        self.count = 0;
                        if txn.result.source.last {
                            self.state = 0;
                        } else {
                            self.state = 1;
                        }
                    } else {
                        self.count += 1;
                    }
                }
                if sink_fire && !outside_packet && !aligned {
                    self.tail_data = txn.sink.data;
                    self.tail_keep = if WITH_KEEP {
                        txn.sink.keep
                    } else {
                        pure::low_mask(data_bytes)
                    };
                    self.tail_error = if WITH_ERROR { txn.sink.error } else { 0 };
                    let tail_bytes = data_bytes - header_leftover;
                    let wrap = if WITH_KEEP {
                        txn.sink.keep.wrapping_shr(tail_bytes) != 0
                    } else {
                        true
                    };
                    self.flush = txn.sink.last && wrap;
                }
            } else if aligned {
                if sink_fire && source_fire && txn.sink.last {
                    self.state = 0;
                    self.count = 0;
                }
            } else if self.flush {
                if source_fire && txn.result.source.last {
                    self.flush = false;
                    self.state = 0;
                    self.count = 0;
                }
            } else if sink_fire {
                self.tail_data = txn.sink.data;
                self.tail_keep = if WITH_KEEP {
                    txn.sink.keep
                } else {
                    pure::low_mask(data_bytes)
                };
                self.tail_error = if WITH_ERROR { txn.sink.error } else { 0 };
                let tail_bytes = data_bytes - header_leftover;
                let wrap = if WITH_KEEP {
                    txn.sink.keep.wrapping_shr(tail_bytes) != 0
                } else {
                    true
                };
                self.flush = txn.sink.last && wrap;
                if source_fire && txn.result.source.last {
                    self.state = 0;
                    self.count = 0;
                }
            }
        }
    }
}

/// LiteX `packet.Depacketizer`: strip a header, decode the packed parameter
/// fields, shift unaligned payload words, and drop packets that end inside the
/// header. With `WITH_KEEP`, a final extra word is emitted only when valid
/// bytes remain in the saved tail; without it, the tail is dropped except when
/// a packet's entire payload is in the first payload-bearing word.
#[cl_component(synth)]
pub struct DepacketizerCL<
    const DATA_BITS: usize,
    const PARAM_BITS: usize,
    const HEADER_BYTES: usize,
    const FIELDS: usize,
    const WITH_KEEP: bool,
    const WITH_ERROR: bool,
> {
    #[state(default = 0)]
    pub state: u32,
    #[state(default = 0)]
    pub count: u32,
    #[state(default = false)]
    pub fsm_from_idle: bool,
    #[state(default = false)]
    pub data_copy_first: bool,
    #[state(default = [0; HEADER_BYTES])]
    pub header: [u8; HEADER_BYTES],
    #[state(default = Bits::<DATA_BITS>::ZERO)]
    pub saved_data: Bits<DATA_BITS>,
    #[state(default = 0)]
    pub saved_keep: u64,
    #[state(default = 0)]
    pub saved_error: u64,
    #[state(default = false)]
    pub flush: bool,
    #[pending(vis = bypass)]
    pub cycle_req: Pending<PacketHeaderTxn<DATA_BITS, PARAM_BITS>>,
}

impl<
        const DATA_BITS: usize,
        const PARAM_BITS: usize,
        const HEADER_BYTES: usize,
        const FIELDS: usize,
        const WITH_KEEP: bool,
        const WITH_ERROR: bool,
    > DepacketizerCL<DATA_BITS, PARAM_BITS, HEADER_BYTES, FIELDS, WITH_KEEP, WITH_ERROR>
{
    pub fn construct() -> Self {
        assert!(
            DATA_BITS >= 8 && DATA_BITS <= 512 && DATA_BITS % 8 == 0,
            "DepacketizerCL DATA_BITS must be byte-aligned in 8..=512"
        );
        assert!(
            HEADER_BYTES > 0 && HEADER_BYTES <= 512,
            "DepacketizerCL HEADER_BYTES must be in 1..=512"
        );
        assert!(
            PARAM_BITS > 0 && PARAM_BITS <= 512,
            "DepacketizerCL PARAM_BITS must be in 1..=512"
        );
        assert!(
            (DATA_BITS / 8) <= 64,
            "DepacketizerCL byte masks support at most 64 lanes"
        );
        Self::cl_new()
    }
}

#[cl_impl]
impl<
        const DATA_BITS: usize,
        const PARAM_BITS: usize,
        const HEADER_BYTES: usize,
        const FIELDS: usize,
        const WITH_KEEP: bool,
        const WITH_ERROR: bool,
    > DepacketizerCL<DATA_BITS, PARAM_BITS, HEADER_BYTES, FIELDS, WITH_KEEP, WITH_ERROR>
{
    #[callee(vis = bypass)]
    pub fn step(
        &mut self,
        cycle: PacketHeaderCycle<DATA_BITS, PARAM_BITS, FIELDS>,
    ) -> PacketHeaderResult<DATA_BITS, PARAM_BITS> {
        let result = pure::depacketizer_eval::<
            DATA_BITS,
            PARAM_BITS,
            HEADER_BYTES,
            FIELDS,
            WITH_KEEP,
            WITH_ERROR,
        >(
            self.state,
            self.fsm_from_idle,
            self.data_copy_first,
            self.header,
            self.saved_data,
            self.saved_keep,
            self.saved_error,
            self.flush,
            cycle,
        );
        self.cycle_req.set(PacketHeaderTxn {
            sink_valid: cycle.sink_valid,
            sink: cycle.sink,
            source_ready: cycle.source_ready,
            result,
        });
        result
    }

    #[commit]
    pub fn apply(&mut self) {
        if self.cycle_req.valid() {
            let txn = self.cycle_req.consume();
            let sink_fire = txn.sink_valid && txn.result.sink_ready;
            let source_fire = txn.result.source_valid && txn.source_ready;
            let data_bytes = (DATA_BITS / 8) as u32;
            let header_words = (HEADER_BYTES as u32) / data_bytes;
            let header_leftover = (HEADER_BYTES as u32) % data_bytes;
            let aligned = header_leftover == 0;
            if self.state == 0 {
                if sink_fire {
                    pure::capture_header_bytes::<DATA_BITS, HEADER_BYTES>(
                        &mut self.header,
                        txn.sink.data,
                        0,
                        if (HEADER_BYTES as u32) < data_bytes {
                            HEADER_BYTES as u32
                        } else {
                            data_bytes
                        },
                    );
                    let first_has_payload = if header_words != 0 {
                        false
                    } else if WITH_KEEP {
                        txn.sink.keep.wrapping_shr(header_leftover) != 0
                    } else {
                        true
                    };
                    self.data_copy_first = true;
                    self.fsm_from_idle = header_words != 0;
                    self.count = 1;
                    if txn.sink.last && !first_has_payload {
                        self.state = 0;
                    } else if header_words > 1 {
                        self.state = 1;
                    } else if aligned {
                        self.state = 2;
                    } else {
                        self.state = 3;
                        if WITH_KEEP || header_words == 0 {
                            self.saved_data = txn.sink.data;
                            self.saved_keep = if WITH_KEEP {
                                txn.sink.keep
                            } else {
                                pure::low_mask(data_bytes)
                            };
                            self.saved_error = if WITH_ERROR { txn.sink.error } else { 0 };
                            let flush_needed = if WITH_KEEP {
                                txn.sink.keep.wrapping_shr(header_leftover) != 0
                            } else {
                                true
                            };
                            self.flush = txn.sink.last && flush_needed;
                        }
                    }
                }
            } else if self.state == 1 {
                if sink_fire {
                    let offset = self.count * data_bytes;
                    let remaining = HEADER_BYTES as u32 - offset;
                    let copy_bytes = if remaining < data_bytes {
                        remaining
                    } else {
                        data_bytes
                    };
                    pure::capture_header_bytes::<DATA_BITS, HEADER_BYTES>(
                        &mut self.header,
                        txn.sink.data,
                        offset,
                        copy_bytes,
                    );
                    if txn.sink.last {
                        self.state = 0;
                    } else if self.count == header_words - 1 {
                        self.count += 1;
                        self.state = if aligned { 2 } else { 3 };
                        self.data_copy_first = true;
                        self.fsm_from_idle = !aligned;
                    } else {
                        self.count += 1;
                    }
                }
            } else if self.state == 2 {
                if sink_fire && source_fire {
                    self.data_copy_first = false;
                    self.fsm_from_idle = false;
                    if txn.sink.last {
                        self.state = 0;
                        self.count = 0;
                    }
                }
            } else if aligned {
                self.state = 0;
            } else if self.fsm_from_idle {
                if sink_fire {
                    let payload_start = header_words * data_bytes;
                    pure::capture_header_bytes::<DATA_BITS, HEADER_BYTES>(
                        &mut self.header,
                        txn.sink.data,
                        payload_start,
                        header_leftover,
                    );
                    self.saved_data = txn.sink.data;
                    self.saved_keep = if WITH_KEEP {
                        txn.sink.keep
                    } else {
                        pure::low_mask(data_bytes)
                    };
                    self.saved_error = if WITH_ERROR { txn.sink.error } else { 0 };
                    let flush_needed = if WITH_KEEP {
                        txn.sink.keep.wrapping_shr(header_leftover) != 0
                    } else {
                        true
                    };
                    self.flush = txn.sink.last && flush_needed;
                    self.fsm_from_idle = false;
                    if txn.sink.last && !flush_needed {
                        self.state = 0;
                    }
                }
            } else {
                if self.flush {
                    if source_fire && txn.result.source.last {
                        self.flush = false;
                        self.state = 0;
                        self.count = 0;
                        self.data_copy_first = false;
                    }
                } else if sink_fire {
                    self.saved_data = txn.sink.data;
                    self.saved_keep = if WITH_KEEP {
                        txn.sink.keep
                    } else {
                        pure::low_mask(data_bytes)
                    };
                    self.saved_error = if WITH_ERROR { txn.sink.error } else { 0 };
                    let flush_needed = if WITH_KEEP {
                        txn.sink.keep.wrapping_shr(header_leftover) != 0
                    } else {
                        false
                    };
                    self.flush = txn.sink.last && flush_needed;
                    if source_fire {
                        self.data_copy_first = false;
                        if txn.result.source.last {
                            self.state = 0;
                            self.count = 0;
                        }
                    }
                }
            }
        }
    }
}
