//! Arbiters translated from Chisel `chisel3.util`, PULP
//! `common_cells` `cc_stream_arbiter`, and OpenTitan
//! `prim_arbiter_fixed` (library translation tranche item 8).
//!
//! # Attribution and licensing (file level; not blanket MIT-OR-Apache)
//!
//! - `ChiselArbiterCL`, `ChiselRrArbiterCL`,
//!   `ChiselLockingArbiterCL`, `ChiselLockingRrArbiterCL`,
//!   `ChiselLockUntilReleaseRrArbiterCL` and the `pure::chisel_*`
//!   choice helpers are translated from Chisel
//!   `src/main/scala/chisel3/util/Arbiter.scala`, revision
//!   `329bb89863ddec5b6df25dc556132a7ab20fbf56`.
//!   SPDX-License-Identifier: Apache-2.0. Licensed under the
//!   Apache License, Version 2.0; this translation is
//!   redistributed under Apache-2.0 with this notice retained.
//!   No MIT grant is claimed for it.
//! - `CcStreamArbiterCL` and the `pure::cc_*` helpers are
//!   translated from PULP `common_cells`
//!   (`src/cc_stream_arbiter.sv` over `src/cc_rr_arb_tree.sv`,
//!   `AxiVldRdy = 1`; `ARB_RR` is `ExtPrio = 0, LockIn = 1`,
//!   `ARB_PRIO` is `ExtPrio = 1` with `rr_i = 0, LockIn = 0`;
//!   `FairArb` takes its upstream default 1), revision
//!   `7bc4cf929b4140a340bc485cd39cb821e8fac9ed`.
//!   Copyright 2018-2019 ETH Zurich and University of Bologna.
//!   Licensed under the Solderpad Hardware License, Version 0.51
//!   (SHL-0.51); the license preamble elects Apache License 2.0
//!   terms, and this translation is redistributed under Apache-2.0
//!   with this notice retained. No MIT grant is claimed for it.
//! - `PrimArbiterFixedCL` is translated from OpenTitan
//!   `hw/ip/prim/rtl/prim_arbiter_fixed.sv` (`EnDataPort = 1`),
//!   revision
//!   `f23c56c786f4fa53ddcfa3e4bf976edbf3dcc7f7` (the file carries `Copyright lowRISC contributors (OpenTitan
//!   project). Licensed under the Apache License, Version 2.0`).
//!   SPDX-License-Identifier: Apache-2.0; redistributed under
//!   Apache-2.0 with this notice retained. No MIT grant claimed.
//!
//! # Relation to the existing `ArbiterCL` (crate root, section 3)
//!
//! `ArbiterCL<T, N>` is the generic CL arbiter: fixed-priority or
//! round-robin by `ArbPolicy`, payload-only downstream, round-robin
//! pointer starts at input 0 and advances to `chosen + 1` on a
//! transfer. The blocks here are the named upstream contracts and
//! differ where upstream differs; they do not replace it:
//!
//! | Block | Choice | Initial state | Downstream |
//! |---|---|---|---|
//! | `ArbiterCL` RR | first valid at/after pointer | pointer 0 (input 0 first) | `T` |
//! | `ChiselRrArbiterCL` | lowest valid `> lastGrant`, else lowest valid | `lastGrant = 0` (`initLastGrant = true`; inputs 1.. first) | `ArbOut<T>` |
//! | `CcStreamArbiterCL` RR | tree order: minimum `index XOR rr_q` | `rr_q = 0`, fair next-state, lock-in on stall | `ArbOut<T>` |
//! | `PrimArbiterFixedCL` | lowest valid (index 0 highest) | combinational, no state | `ArbOut<T>` |
//!
//! # Interface mapping (all blocks)
//!
//! One style, forced by the unique-call-site rule: `N` input
//! holding slots, one `#[once]` arbitration block, one downstream
//! `try_call` site.
//!
//! - `recv[idx](msg)` is a callee family, `vis = bypass`: each
//!   requester uniquely calls its own index. `valid_i` is the
//!   requester presenting a beat; the beat lands in slot `idx`
//!   the cycle it is accepted and is visible to arbitration that
//!   same cycle (combinational `valid_o`/`data_o`/`chosen` in the
//!   originals). A second beat from the same requester is not
//!   accepted while its slot is occupied, so each input has
//!   exactly one beat of buffering the originals do not have.
//! - `send` is the single downstream caller. It carries
//!   `ArbOut { data, idx }`: the originals' `out.bits`/`oup_data_o`/
//!   `data_o` plus `chosen`/`idx_o` (unconnected in
//!   `cc_stream_arbiter`, where `idx` is nevertheless the tree
//!   index of the presented beat). A transfer (`out.fire`,
//!   `oup_valid_o && oup_ready_i`, `valid_o && ready_i`) is a
//!   `send.try_call` returning `Some`.
//! - `chosen()`, `out_valid()`, `out_data()` are query callees
//!   recomputing the combinational outputs from the slots and
//!   registered state. They deliberately test slot validity
//!   without the consumed flag: a beat transferred this cycle is
//!   still the presented beat this cycle, so the queries return
//!   the cycle's `chosen`/`valid_o`/`data_o` whether the caller
//!   is scheduled before or after the arbitration block.
//!   `out_data()` returns `None` exactly when `valid_o = 0`
//!   (data masked, as in `elastic`); `chosen()` returns the
//!   upstream fall-through value when no input is valid (Chisel:
//!   `N - 1`, or the locked grant for
//!   `ChiselLockUntilReleaseRrArbiterCL`; prim: `N - 1` for
//!   power-of-two `N`, else 0 (rightmost padded-tree leaf);
//!   cc: the tree
//!   fall-through, `2^ceil(log2(N)) - 1`, which can be `>= N`).
//!
//! # P class: masked ready (the contract difference)
//!
//! Every block here is P class: grant, data, and `valid_o` are
//! cycle-exact under the beat-queue producer model below, but
//! the per-input `ready`/`gnt` waveform is not. The originals
//! assert ready combinationally from grant and downstream ready
//! (including to inputs that are not valid and, in the Chisel
//! round-robin grant logic, to invalid inputs above `lastGrant`;
//! `cc_rr_arb_tree` with `AxiVldRdy = 1` grants the selected leaf
//! whether or not it requested). The CL form asserts acceptance
//! when a beat lands in its holding slot, which can be cycles
//! before the beat is granted, and deasserts while the slot is
//! occupied even in a cycle where the original would grant that
//! input's next beat. Consequences a user must accept:
//!
//! - A producer must treat `recv` acceptance as hand-off into
//!   the arbiter, not as the downstream transfer. It may present
//!   its next beat the following cycle; that beat waits outside
//!   the slot until the held beat transfers.
//! - Ready must not be used combinationally by the producer to
//!   decide validity in the same cycle (the AXI valid-must-not-
//!   depend-on-ready rule the cc block already assumes).
//!
//! Under valid-hold producers (a beat is presented until
//! accepted, data stable) the presented beat, its index, and
//! `valid_o` match the original every cycle, including arrival
//! of a higher-priority beat during a downstream stall (the
//! non-locking blocks switch choice, as upstream does) and
//! lock retention (the locking blocks and the cc lock-in do
//! not switch). The equivalence harness in `tests/arbiters.rs`
//! is built on exactly this: beat-queue producers and a shared
//! downstream-ready sequence drive both sides, `valid_o`,
//! `data_o`, and `chosen` are compared exactly every cycle, and
//! the ready mask is recorded but masked (compared only in the
//! directed tests that pin the difference).
//!
//! # Per-block contract notes
//!
//! - `ChiselArbiterCL`: lowest-index valid wins; choice is
//!   recomputed every cycle, so a stalled output can switch to a
//!   newly valid lower index (upstream behaviour; use a locking
//!   form for packet atomicity).
//! - `ChiselRrArbiterCL`: `initLastGrant = true` semantics only.
//!   `lastGrant` resets to 0, so the first grant prefers inputs
//!   `1, 2, ..., N-1, 0`; it updates to `chosen` on a transfer
//!   and only then. The `initLastGrant = false` form leaves
//!   `lastGrant` uninitialized upstream and is not translated:
//!   there is no deterministic CL state to give it.
//! - `ChiselLockingArbiterCL` / `ChiselLockingRrArbiterCL`:
//!   `count = COUNT`. After a transfer whose beat wants the lock,
//!   choice is pinned to that input until `COUNT` lock-wanting
//!   transfers have completed in total (the upstream
//!   `Counter(count)` wraps to zero on the `COUNT`-th). A
//!   transfer whose beat does not want the lock neither starts
//!   nor advances the lock; if that happens while locked, the
//!   lock persists until a lock-wanting transfer from the locked
//!   input advances it, exactly as upstream (a locked input that
//!   runs out of lock-wanting beats therefore holds the lock
//!   indefinitely). `needsLock` is a per-beat attribute here:
//!   `LockBeat { data, wants_lock }`, evaluated by the producer
//!   (for `needsLock = None`, set `wants_lock = true` on every
//!   beat). `COUNT <= 1` degenerates to the non-locking choice,
//!   as upstream. The round-robin form also carries
//!   `lastGrant` (reset 0, updated on every transfer, locked or
//!   not).
//! - `ChiselLockUntilReleaseRrArbiterCL`: inner round-robin
//!   (`initLastGrant = true`) with inputs masked to the locked
//!   grant while locked. `release` is a per-beat attribute
//!   (`ReleaseBeat { data, release }`, the last-beat/tail-flit
//!   indicator) sampled only on a transfer: the lock engages
//!   after a transfer with `release = false` and clears after a
//!   transfer with `release = true`. While locked to an input
//!   with no beat presented, `valid_o = 0` and `chosen` is the
//!   locked grant. `N = 1` is a pass-through upstream; here it
//!   is the same slot-plus-arbitrate shape with choice fixed at
//!   0 (ready still masked).
//! - `CcStreamArbiterCL`: `CcArbMode::RoundRobin` is `ARB_RR`
//!   (tree choice by minimum `index XOR rr_q`, fair `rr_q`
//!   next-state from the request vector of the transfer cycle,
//!   lock-in: a choice presented while downstream is not ready
//!   is pinned until it transfers, so `oup_data_o` is invariant
//!   under stall as the upstream header promises);
//!   `CcArbMode::Priority` is `ARB_PRIO` (`rr_i = 0`, lowest
//!   index, no lock-in, choice can switch during a stall).
//!   `clr_i` is not provided (reset only), matching `elastic`.
//!   `NumInp = 1` pass-through upstream becomes the same
//!   slot-plus-arbitrate shape here.
//! - `PrimArbiterFixedCL`: lowest-index request wins; with no
//!   request `chosen` is the tree fall-through (`N - 1` for
//!   power-of-two `N`, else 0) and data is masked. The
//!   `EnDataPort = 0` form (`data_o` tied to all-ones) is not
//!   translated; the data port is always enabled. There is no
//!   state and no lock: choice switches during a stall when a
//!   lower index requests.
//!
//! `N` is capped at 64 (the choice helpers take a `Bits<64>`
//! valid mask); `construct` asserts `1 <= N <= 64`. Payload `T` is
//! opaque, as in `elastic`.
//!
//! # Equivalence judge
//!
//! Masked-ready stimulus replay against the originals, embedded
//! as fixtures in `tests/arbiters.rs`: one beat-queue stimulus
//! (16 beats per input with start delays, distinct data
//! encoding the input index, `release` on every fourth beat,
//! `wants_lock` from the data MSB, clear only on beat 4 of
//! each input, 170-cycle downstream ready sequence with
//! directed stalls then seeded random) was
//! run on each original and the per-cycle (`valid_o`, `data_o`,
//! `chosen`, ready mask) trace captured. Chisel blocks:
//! SystemVerilog generated by firtool 1.166.1 from Chisel
//! 7.17.0 (mill 1.0.6-jvm, Scala 2.13.18, OpenJDK 21) wrapping
//! the upstream modules at `N = 4`, data 8 bits, locking
//! `count = 3`, `needsLock = bits[7]`; the census source above
//! is newer than the 7.17.0 release, and the `Arbiter.scala`
//! semantics translated here were read from the census source
//! and are the ones the generated SV implements (choice,
//! grant, and lock equations checked against the source).
//! PULP/OpenTitan blocks: the original SystemVerilog simulated
//! as-is (assertions disabled for `common_cells` via
//! `COMMON_CELLS_ASSERTS_OFF`/`ASSERTS_OFF`, `clr_i = 0`).
//! Simulator: Verilator 5.020, C++ harness driving the producer
//! model above. The CL replay must match `valid_o`/`data_o`/
//! `chosen` every cycle of every block; the ready mask is
//! masked (P class). Directed tests pin the choice orders,
//! lock counting, release, lock-in, and the masked-ready
//! difference itself; randomized tests cross-check against an
//! independent golden model in the test file.
//!
//! Formal masked-ready miter (2026-12-22, yosys 0.72 / sby /
//! smtbmc+bitwuzla): the CL components were emitted to SV by
//! ratchet-sv (`T = u8`, `N = 4`) and mitered against the
//! originals (PULP/OpenTitan SV as-is via the slang frontend;
//! Chisel firtool SV) under valid-hold producers with respect
//! to the original ready, reset held two cycles with inputs
//! idle, asserting `valid_o`/`data_o`/`chosen` exact every
//! cycle and masking ready (for cc, whose `idx_o` is
//! unconnected upstream, `chosen` is checked for consistency
//! with the sent index and the no-valid fall-through).
//! Bounded proof (BMC depth 40) passes for
//! `PrimArbiterFixedCL`, `ChiselArbiterCL`,
//! `ChiselRrArbiterCL`, and `CcStreamArbiterCL` in both modes.
//! Unbounded induction was attempted for prim/Chisel/cc-PRIO
//! and returned UNKNOWN (no slot-occupancy invariant was
//! supplied); no unbounded claim is made for this P-class
//! family, and replay remains the judge of record. The
//! locking/release forms were not formal-checked; replay is
//! their judge. The miter caught one real bug before landing:
//! the prim no-request `chosen` fall-through is the rightmost
//! padded-tree leaf, not 0 at `N = 4`.

use ratchet::{Bits, Caller, ClTrace, Next, Pending, TraceValue};
use ratchet::{cl_component, cl_impl};

/// Downstream beat: the originals' output data plus the chosen
/// input index (`chosen` / `idx_o`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct ArbOut<T: Copy + TraceValue + 'static> {
    pub data: T,
    pub idx: u32,
}

/// Input beat for the locking arbiters: `wants_lock` is the
/// upstream `needsLock(bits)` predicate evaluated by the
/// producer (`true` on every beat for `needsLock = None`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct LockBeat<T: Copy + TraceValue + 'static> {
    pub data: T,
    pub wants_lock: bool,
}

/// Input beat for `ChiselLockUntilReleaseRrArbiterCL`:
/// `release` is the upstream per-input release signal for this
/// beat (last-beat / tail-flit indicator), sampled only when
/// the beat transfers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct ReleaseBeat<T: Copy + TraceValue + 'static> {
    pub data: T,
    pub release: bool,
}

/// `cc_stream_arbiter` `ArbMode` parameter.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub enum CcArbMode {
    /// `ARB_RR`: round-robin tree, fair next-state, lock-in.
    RoundRobin,
    /// `ARB_PRIO`: fixed priority, index 0 highest, no lock-in.
    Priority,
}

// Plain-integer arithmetic in the helpers is spelled
// wrapping_*: the driver cannot prove the plain forms cannot
// overflow; every value is bounded by construction (N <= 64)
// and wrapping never actually wraps. Valid masks are
// `Bits<64>`; the input count is a const generic so every loop
// has a static unroll bound for the SV emitter.
#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Lowest set bit of `valid` below `N`, or `N - 1` when none
    /// (the Chisel `choice` fall-through). Returns `(index, any)`.
    pub fn priority_choice<const N: usize>(valid: Bits<64>) -> (u32, bool) {
        let mut result = (N as u32).wrapping_sub(1);
        let mut any = false;
        let mut i = 0usize;
        while i < N {
            if valid.get(i) && !any {
                result = i as u32;
                any = true;
            }
            i = i.wrapping_add(1);
        }
        (result, any)
    }

    /// Chisel round-robin choice: lowest valid index strictly
    /// greater than `last_grant`, else lowest valid, else
    /// `N - 1`. Returns `(index, any)`.
    pub fn chisel_rr_choice<const N: usize>(valid: Bits<64>, last_grant: u32) -> (u32, bool) {
        let mut above: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if i as u32 > last_grant && valid.get(i) {
                above.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        if !above.is_zero() {
            priority_choice::<N>(above)
        } else {
            priority_choice::<N>(valid)
        }
    }

    /// `cc_rr_arb_tree` tree choice: among valid inputs, the one
    /// minimizing `index XOR rr_q` (the recursive tree `sel`
    /// equations compute exactly this order; verified exhaustive
    /// against the tree form in the tests). When none is valid
    /// the tree fall-through is `2^ceil(log2(N)) - 1`, which can
    /// be `>= N`. Returns `(index, any)`.
    pub fn cc_rr_choice<const N: usize>(valid: Bits<64>, rr_q: u32) -> (u32, bool) {
        let mut best = 0u32;
        let mut best_key = 0u32;
        let mut any = false;
        let mut i = 0usize;
        while i < N {
            if valid.get(i) {
                let key = i as u32 ^ rr_q;
                if !any || key < best_key {
                    best = i as u32;
                    best_key = key;
                    any = true;
                }
            }
            i = i.wrapping_add(1);
        }
        if any {
            (best, true)
        } else {
            // Tree fall-through: sel = !req_left at every node
            // picks the rightmost leaf of the padded tree.
            let mut size = 1u32;
            let mut iter = 0usize;
            while iter < 7 {
                if size < N as u32 {
                    size = size.wrapping_mul(2);
                }
                iter = iter.wrapping_add(1);
            }
            (size.wrapping_sub(1), false)
        }
    }

    /// `cc_rr_arb_tree` fair next-state (`FairArb = 1`): on a
    /// transfer, `rr_q` becomes the lowest requesting index
    /// greater than the current `rr_q`, else the lowest
    /// requesting index at or below it. `valid` is the request
    /// vector of the transfer cycle (the locked vector when
    /// lock-in was engaged). Caller guarantees a request exists.
    pub fn cc_fair_next<const N: usize>(valid: Bits<64>, rr_q: u32) -> u32 {
        let mut above: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if i as u32 > rr_q && valid.get(i) {
                above.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        if !above.is_zero() {
            priority_choice::<N>(above).0
        } else {
            priority_choice::<N>(valid).0
        }
    }
}

// ============================ Chisel Arbiter ============================

/// Chisel `Arbiter`: fixed priority, lowest index wins, choice
/// recomputed every cycle (a stalled output can switch to a
/// newly valid lower index). P class (masked ready; see module
/// docs).
#[cl_component(synth)]
pub struct ChiselArbiterCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[pending]
    pub req: Vec<Pending<T>>,
    #[caller]
    pub send: Caller<ArbOut<T>, ()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize> ChiselArbiterCL<T, N> {
    pub fn construct() -> Self {
        assert!(N >= 1 && N <= 64, "ChiselArbiterCL requires 1 <= N <= 64");
        let mut s = Self::cl_new();
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> ChiselArbiterCL<T, N> {
    #[callee(family, vis = bypass)]
    pub fn recv(&mut self, idx: usize, msg: T) {
        self.req[idx].set(msg);
    }

    /// Combinational `chosen` for this cycle (`N - 1` when no
    /// input presents a beat).
    #[callee]
    pub fn chosen(&self) -> u32 {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        pure::priority_choice::<N>(valid).0
    }

    /// Combinational `out.valid` for this cycle.
    #[callee]
    pub fn out_valid(&self) -> bool {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        pure::priority_choice::<N>(valid).1
    }

    /// Combinational `out.bits` for this cycle, masked (`None`)
    /// when `out.valid = 0`.
    #[callee]
    pub fn out_data(&self) -> Option<T> {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any) = pure::priority_choice::<N>(valid);
        if any {
            Some(self.req[idx as usize].peek())
        } else {
            None
        }
    }

    #[once]
    pub fn arbitrate(&mut self) {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any) = pure::priority_choice::<N>(valid);
        if any {
            let out = ArbOut {
                data: self.req[idx as usize].peek(),
                idx,
            };
            if self.send.try_call(out).is_some() {
                self.req[idx as usize].consume();
            }
        }
    }
}

// ============================ Chisel RRArbiter ============================

/// Chisel `RRArbiter` with `initLastGrant = true`: `lastGrant`
/// resets to 0 (first grant prefers inputs `1..N-1, 0`), updates
/// to `chosen` on a transfer only. P class (masked ready).
#[cl_component(synth)]
pub struct ChiselRrArbiterCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[pending]
    pub req: Vec<Pending<T>>,
    #[state(default = 0)]
    pub last_grant: u32,
    #[next]
    pub last_grant_next: Next<u32>,
    #[caller]
    pub send: Caller<ArbOut<T>, ()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize> ChiselRrArbiterCL<T, N> {
    pub fn construct() -> Self {
        assert!(N >= 1 && N <= 64, "ChiselRrArbiterCL requires 1 <= N <= 64");
        let mut s = Self::cl_new();
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> ChiselRrArbiterCL<T, N> {
    #[callee(family, vis = bypass)]
    pub fn recv(&mut self, idx: usize, msg: T) {
        self.req[idx].set(msg);
    }

    #[callee]
    pub fn chosen(&self) -> u32 {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        pure::chisel_rr_choice::<N>(valid, self.last_grant).0
    }

    #[callee]
    pub fn out_valid(&self) -> bool {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        pure::chisel_rr_choice::<N>(valid, self.last_grant).1
    }

    #[callee]
    pub fn out_data(&self) -> Option<T> {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any) = pure::chisel_rr_choice::<N>(valid, self.last_grant);
        if any {
            Some(self.req[idx as usize].peek())
        } else {
            None
        }
    }

    #[once]
    pub fn arbitrate(&mut self) {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any) = pure::chisel_rr_choice::<N>(valid, self.last_grant);
        if any {
            let out = ArbOut {
                data: self.req[idx as usize].peek(),
                idx,
            };
            if self.send.try_call(out).is_some() {
                self.req[idx as usize].consume();
                self.last_grant_next.set(idx);
            }
        }
    }
}

// ============================ Chisel LockingArbiter ============================

/// Chisel `LockingArbiter` with `count = COUNT`: fixed-priority
/// choice, pinned to the transferring input until `COUNT`
/// lock-wanting transfers complete. `COUNT <= 1` is the
/// non-locking choice. P class (masked ready).
#[cl_component(synth)]
pub struct ChiselLockingArbiterCL<T: Copy + TraceValue + 'static, const N: usize, const COUNT: usize> {
    #[pending]
    pub req: Vec<Pending<LockBeat<T>>>,
    #[state(default = 0)]
    pub lock_count: u32,
    #[next]
    pub lock_count_next: Next<u32>,
    #[state(default = 0)]
    pub lock_idx: u32,
    #[next]
    pub lock_idx_next: Next<u32>,
    #[caller]
    pub send: Caller<ArbOut<T>, ()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize, const COUNT: usize>
    ChiselLockingArbiterCL<T, N, COUNT>
{
    pub fn construct() -> Self {
        assert!(N >= 1 && N <= 64, "ChiselLockingArbiterCL requires 1 <= N <= 64");
        assert!(COUNT >= 1, "ChiselLockingArbiterCL requires COUNT >= 1");
        let mut s = Self::cl_new();
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize, const COUNT: usize>
    ChiselLockingArbiterCL<T, N, COUNT>
{
    #[callee(family, vis = bypass)]
    pub fn recv(&mut self, idx: usize, msg: LockBeat<T>) {
        self.req[idx].set(msg);
    }

    #[callee]
    pub fn chosen(&self) -> u32 {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        if COUNT > 1 && self.lock_count != 0 {
            self.lock_idx
        } else {
            pure::priority_choice::<N>(valid).0
        }
    }

    #[callee]
    pub fn out_valid(&self) -> bool {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        if COUNT > 1 && self.lock_count != 0 {
            valid.get(self.lock_idx as usize)
        } else {
            pure::priority_choice::<N>(valid).1
        }
    }

    #[callee]
    pub fn out_data(&self) -> Option<T> {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let idx = if COUNT > 1 && self.lock_count != 0 {
            self.lock_idx
        } else {
            pure::priority_choice::<N>(valid).0
        };
        if valid.get(idx as usize) {
            Some(self.req[idx as usize].peek().data)
        } else {
            None
        }
    }

    #[once]
    pub fn arbitrate(&mut self) {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let idx = if COUNT > 1 && self.lock_count != 0 {
            self.lock_idx
        } else {
            pure::priority_choice::<N>(valid).0
        };
        if valid.get(idx as usize) {
            let beat = self.req[idx as usize].peek();
            let out = ArbOut {
                data: beat.data,
                idx,
            };
            if self.send.try_call(out).is_some() {
                self.req[idx as usize].consume();
                if COUNT > 1 && beat.wants_lock {
                    self.lock_idx_next.set(idx);
                    self.lock_count_next
                        .set((self.lock_count.wrapping_add(1)) % COUNT as u32);
                }
            }
        }
    }
}

// ============================ Chisel LockingRRArbiter ============================

/// Chisel `LockingRRArbiter` with `count = COUNT` and
/// `initLastGrant = true`: round-robin choice pinned by the
/// lock counter as in `ChiselLockingArbiterCL`; `lastGrant`
/// updates on every transfer. P class (masked ready).
#[cl_component(synth)]
pub struct ChiselLockingRrArbiterCL<
    T: Copy + TraceValue + 'static,
    const N: usize,
    const COUNT: usize,
> {
    #[pending]
    pub req: Vec<Pending<LockBeat<T>>>,
    #[state(default = 0)]
    pub last_grant: u32,
    #[next]
    pub last_grant_next: Next<u32>,
    #[state(default = 0)]
    pub lock_count: u32,
    #[next]
    pub lock_count_next: Next<u32>,
    #[state(default = 0)]
    pub lock_idx: u32,
    #[next]
    pub lock_idx_next: Next<u32>,
    #[caller]
    pub send: Caller<ArbOut<T>, ()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize, const COUNT: usize>
    ChiselLockingRrArbiterCL<T, N, COUNT>
{
    pub fn construct() -> Self {
        assert!(
            N >= 1 && N <= 64,
            "ChiselLockingRrArbiterCL requires 1 <= N <= 64"
        );
        assert!(COUNT >= 1, "ChiselLockingRrArbiterCL requires COUNT >= 1");
        let mut s = Self::cl_new();
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize, const COUNT: usize>
    ChiselLockingRrArbiterCL<T, N, COUNT>
{
    #[callee(family, vis = bypass)]
    pub fn recv(&mut self, idx: usize, msg: LockBeat<T>) {
        self.req[idx].set(msg);
    }

    #[callee]
    pub fn chosen(&self) -> u32 {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        if COUNT > 1 && self.lock_count != 0 {
            self.lock_idx
        } else {
            pure::chisel_rr_choice::<N>(valid, self.last_grant).0
        }
    }

    #[callee]
    pub fn out_valid(&self) -> bool {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        if COUNT > 1 && self.lock_count != 0 {
            valid.get(self.lock_idx as usize)
        } else {
            pure::chisel_rr_choice::<N>(valid, self.last_grant).1
        }
    }

    #[callee]
    pub fn out_data(&self) -> Option<T> {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let idx = if COUNT > 1 && self.lock_count != 0 {
            self.lock_idx
        } else {
            pure::chisel_rr_choice::<N>(valid, self.last_grant).0
        };
        if valid.get(idx as usize) {
            Some(self.req[idx as usize].peek().data)
        } else {
            None
        }
    }

    #[once]
    pub fn arbitrate(&mut self) {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let idx = if COUNT > 1 && self.lock_count != 0 {
            self.lock_idx
        } else {
            pure::chisel_rr_choice::<N>(valid, self.last_grant).0
        };
        if valid.get(idx as usize) {
            let beat = self.req[idx as usize].peek();
            let out = ArbOut {
                data: beat.data,
                idx,
            };
            if self.send.try_call(out).is_some() {
                self.req[idx as usize].consume();
                self.last_grant_next.set(idx);
                if COUNT > 1 && beat.wants_lock {
                    self.lock_idx_next.set(idx);
                    self.lock_count_next
                        .set((self.lock_count.wrapping_add(1)) % COUNT as u32);
                }
            }
        }
    }
}

// ============================ Chisel LockUntilReleaseRRArbiter ============================

/// Chisel `LockUntilReleaseRRArbiter`: round-robin choice
/// (`initLastGrant = true` inner arbiter) retained until a
/// transferring beat carries `release = true`. P class (masked
/// ready).
#[cl_component(synth)]
pub struct ChiselLockUntilReleaseRrArbiterCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[pending]
    pub req: Vec<Pending<ReleaseBeat<T>>>,
    #[state(default = 0)]
    pub last_grant: u32,
    #[next]
    pub last_grant_next: Next<u32>,
    #[state(default = false)]
    pub locked: bool,
    #[next]
    pub locked_next: Next<bool>,
    #[state(default = 0)]
    pub locked_grant: u32,
    #[next]
    pub locked_grant_next: Next<u32>,
    #[caller]
    pub send: Caller<ArbOut<T>, ()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize> ChiselLockUntilReleaseRrArbiterCL<T, N> {
    pub fn construct() -> Self {
        assert!(
            N >= 1 && N <= 64,
            "ChiselLockUntilReleaseRrArbiterCL requires 1 <= N <= 64"
        );
        let mut s = Self::cl_new();
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> ChiselLockUntilReleaseRrArbiterCL<T, N> {
    #[callee(family, vis = bypass)]
    pub fn recv(&mut self, idx: usize, msg: ReleaseBeat<T>) {
        self.req[idx].set(msg);
    }

    #[callee]
    pub fn chosen(&self) -> u32 {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() && (!self.locked || self.locked_grant == i as u32) {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        if self.locked {
            self.locked_grant
        } else {
            pure::chisel_rr_choice::<N>(valid, self.last_grant).0
        }
    }

    #[callee]
    pub fn out_valid(&self) -> bool {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() && (!self.locked || self.locked_grant == i as u32) {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        pure::chisel_rr_choice::<N>(valid, self.last_grant).1
    }

    #[callee]
    pub fn out_data(&self) -> Option<T> {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() && (!self.locked || self.locked_grant == i as u32) {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any) = pure::chisel_rr_choice::<N>(valid, self.last_grant);
        if any {
            Some(self.req[idx as usize].peek().data)
        } else {
            None
        }
    }

    #[once]
    pub fn arbitrate(&mut self) {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() && (!self.locked || self.locked_grant == i as u32) {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any) = pure::chisel_rr_choice::<N>(valid, self.last_grant);
        if any {
            let beat = self.req[idx as usize].peek();
            let out = ArbOut {
                data: beat.data,
                idx,
            };
            if self.send.try_call(out).is_some() {
                self.req[idx as usize].consume();
                self.last_grant_next.set(idx);
                self.locked_next.set(!beat.release);
                self.locked_grant_next.set(idx);
            }
        }
    }
}

// ============================ PULP cc_stream_arbiter ============================

/// PULP `cc_stream_arbiter` (`AxiVldRdy = 1`, `FairArb = 1`):
/// `CcArbMode::RoundRobin` is `ARB_RR` (tree choice, fair
/// next-state, lock-in under downstream stall);
/// `CcArbMode::Priority` is `ARB_PRIO` (lowest index, no
/// lock-in). No `clr_i` (reset only). P class (masked ready).
#[cl_component(synth)]
pub struct CcStreamArbiterCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[pending]
    pub req: Vec<Pending<T>>,
    #[state(default = 0)]
    pub rr_q: u32,
    #[next]
    pub rr_q_next: Next<u32>,
    #[state(default = false)]
    pub lock_q: bool,
    #[next]
    pub lock_q_next: Next<bool>,
    #[state(default = 0)]
    pub lock_idx: u32,
    #[next]
    pub lock_idx_next: Next<u32>,
    /// Frozen request vector while lock-in is engaged (upstream
    /// `req_q`); the fair next-state is computed from it, not
    /// from requests that arrived during the stall.
    #[state(default = Bits::<64>::ZERO)]
    pub lock_req: Bits<64>,
    #[next]
    pub lock_req_next: Next<Bits<64>>,
    #[caller]
    pub send: Caller<ArbOut<T>, ()>,
    pub mode: CcArbMode,
}

impl<T: Copy + TraceValue + 'static, const N: usize> CcStreamArbiterCL<T, N> {
    pub fn construct(mode: CcArbMode) -> Self {
        assert!(N >= 1 && N <= 64, "CcStreamArbiterCL requires 1 <= N <= 64");
        let mut s = Self::cl_new(mode);
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> CcStreamArbiterCL<T, N> {
    #[callee(family, vis = bypass)]
    pub fn recv(&mut self, idx: usize, msg: T) {
        self.req[idx].set(msg);
    }

    #[callee]
    pub fn chosen(&self) -> u32 {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        match self.mode {
            CcArbMode::RoundRobin => {
                if self.lock_q {
                    self.lock_idx
                } else {
                    pure::cc_rr_choice::<N>(valid, self.rr_q).0
                }
            }
            CcArbMode::Priority => pure::cc_rr_choice::<N>(valid, 0).0,
        }
    }

    #[callee]
    pub fn out_valid(&self) -> bool {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        !valid.is_zero()
    }

    #[callee]
    pub fn out_data(&self) -> Option<T> {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any): (u32, bool) = match self.mode {
            CcArbMode::RoundRobin => {
                if self.lock_q {
                    (self.lock_idx, valid.get(self.lock_idx as usize))
                } else {
                    pure::cc_rr_choice::<N>(valid, self.rr_q)
                }
            }
            CcArbMode::Priority => pure::cc_rr_choice::<N>(valid, 0),
        };
        if any {
            Some(self.req[idx as usize].peek())
        } else {
            None
        }
    }

    #[once]
    pub fn arbitrate(&mut self) {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any): (u32, bool) = match self.mode {
            CcArbMode::RoundRobin => {
                if self.lock_q {
                    (self.lock_idx, valid.get(self.lock_idx as usize))
                } else {
                    pure::cc_rr_choice::<N>(valid, self.rr_q)
                }
            }
            CcArbMode::Priority => pure::cc_rr_choice::<N>(valid, 0),
        };
        if any {
            let out = ArbOut {
                data: self.req[idx as usize].peek(),
                idx,
            };
            if self.send.try_call(out).is_some() {
                self.req[idx as usize].consume();
                if self.mode == CcArbMode::RoundRobin {
                    // Fair next-state from the request vector of
                    // the transfer cycle: the frozen locked
                    // vector when lock-in was engaged.
                    let req_vec = if self.lock_q { self.lock_req } else { valid };
                    self.rr_q_next
                        .set(pure::cc_fair_next::<N>(req_vec, self.rr_q));
                    self.lock_q_next.set(false);
                }
            } else if self.mode == CcArbMode::RoundRobin && !self.lock_q {
                // Lock-in: pin this choice and freeze the request
                // vector until the transfer completes.
                self.lock_q_next.set(true);
                self.lock_idx_next.set(idx);
                self.lock_req_next.set(valid);
            }
        }
    }
}

// ============================ OpenTitan prim_arbiter_fixed ============================

/// OpenTitan `prim_arbiter_fixed` (`EnDataPort = 1`): fixed
/// priority, index 0 highest, combinational (no state, choice
/// switches during a stall when a lower index requests),
/// tree fall-through `chosen` when no request (`N - 1` for
/// power-of-two `N`, else 0). P class (masked ready: the
/// upstream grant asserts only on a transfer, slot acceptance
/// here can precede it).
#[cl_component(synth)]
pub struct PrimArbiterFixedCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[pending]
    pub req: Vec<Pending<T>>,
    #[caller]
    pub send: Caller<ArbOut<T>, ()>,
}

impl<T: Copy + TraceValue + 'static, const N: usize> PrimArbiterFixedCL<T, N> {
    pub fn construct() -> Self {
        assert!(N >= 1 && N <= 64, "PrimArbiterFixedCL requires 1 <= N <= 64");
        let mut s = Self::cl_new();
        s.req = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> PrimArbiterFixedCL<T, N> {
    #[callee(family, vis = bypass)]
    pub fn recv(&mut self, idx: usize, msg: T) {
        self.req[idx].set(msg);
    }

    #[callee]
    pub fn chosen(&self) -> u32 {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        // Upstream tree fall-through with no request: `sel =
        // !req_left` at every node walks to the rightmost leaf
        // of the power-of-two-padded tree. For power-of-two `N`
        // that leaf is index `N - 1`; otherwise it is a tied-off
        // leaf whose index is tied to 0.
        let (idx, any) = pure::priority_choice::<N>(valid);
        if any {
            idx
        } else if N & N.wrapping_sub(1) == 0 {
            (N as u32).wrapping_sub(1)
        } else {
            0
        }
    }

    #[callee]
    pub fn out_valid(&self) -> bool {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        !valid.is_zero()
    }

    #[callee]
    pub fn out_data(&self) -> Option<T> {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any) = pure::priority_choice::<N>(valid);
        if any {
            Some(self.req[idx as usize].peek())
        } else {
            None
        }
    }

    #[once]
    pub fn arbitrate(&mut self) {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (idx, any) = pure::priority_choice::<N>(valid);
        if any {
            let out = ArbOut {
                data: self.req[idx as usize].peek(),
                idx,
            };
            if self.send.try_call(out).is_some() {
                self.req[idx as usize].consume();
            }
        }
    }
}
