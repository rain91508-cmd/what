//! Cache replacement policies and the tagged reorder queue
//! translated from Rocket Chip `freechips.rocketchip.util`
//! (library translation tranche item 12): `PseudoLRU`,
//! `TrueLRU`, the set-indexed `SeqPLRU` and `SetAssocLRU`
//! wrappers, and the CAM form of `ReorderQueue`.
//!
//! # Attribution and licensing (file level; not blanket MIT-OR-Apache)
//!
//! Translated from Rocket Chip
//! `src/main/scala/util/Replacement.scala` (`PseudoLRU`,
//! `TrueLRU`, `SeqPLRU`, `SetAssocLRU`) and
//! `src/main/scala/util/ReorderQueue.scala`
//! (CAM branch), revision
//! `052ab7b5bfc43d21022399bdb3561874286a3eaa` (both files carry
//! `See LICENSE.Berkeley for license details` and
//! `See LICENSE.SiFive for license details`). The Berkeley
//! license is BSD-3-Clause style: Copyright (c) 2012-2014, The
//! Regents of the University of California (Regents). All Rights
//! Reserved. Redistribution and use in source and binary forms,
//! with or without modification, are permitted provided that
//! the following conditions are met: (1) Redistributions of
//! source code must retain the above copyright notice, this
//! list of conditions and the following disclaimer. (2)
//! Redistributions in binary form must reproduce the above
//! copyright notice, this list of conditions and the following
//! disclaimer in the documentation and/or other materials
//! provided with the distribution. (3) Neither the name of the
//! University nor the names of its contributors may be used to
//! endorse or promote products derived from this software
//! without specific prior written permission. THIS SOFTWARE IS
//! PROVIDED BY THE REGENTS AND CONTRIBUTORS "AS IS" AND ANY
//! EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO,
//! THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
//! PARTICULAR PURPOSE ARE DISCLAIMED. The SiFive license is
//! Apache-2.0. This translation retains both notices and is
//! redistributed under those terms; no MIT grant is claimed.
//!
//! # Replacement policies: interface mapping
//!
//! Upstream the policies are inline logic in a containing
//! module, not modules: a state register, combinational
//! `way`/`get_replace_way(state)` and
//! `get_next_state(state, touch_way)`, and `access(touch_way)`
//! assigning the register. The translation keeps that shape:
//!
//! - `pure::plru_way::<WAYS>(state)`,
//!   `pure::plru_next::<WAYS>(state, touch)`,
//!   `pure::lru_way::<WAYS>(state)`,
//!   `pure::lru_next::<WAYS>(state, touch)` are the combinational
//!   functions, for embedding in a parent component (one state
//!   field per set, as upstream `SetAssocLRU` does). State is
//!   the upstream packed bit vector in a `Bits<32>` container:
//!   PLRU `ways - 1` bits (tree bits, root at the top), TrueLRU
//!   `ways * (ways - 1) / 2` bits (triangular matrix, bit for
//!   pair `(i, j)`, `i < j`, set when `j` is more recent than
//!   `i`, packed by ascending `i` then `j`). Bits above the
//!   packed width are masked off on input and zero on output.
//! - `PseudoLruCL<WAYS>` / `TrueLruCL<WAYS>` are the
//!   single-set component forms: `access(touch)` callee (one
//!   call site; a second call in the same cycle is not ready,
//!   where upstream several `access` call sites would be
//!   last-assignment-wins), `way()` and `state_read()` query
//!   callees reading the registered state. An `access` in cycle
//!   N is visible to `way()` from cycle N+1, the upstream
//!   register timing; `way()` in the access cycle returns the
//!   pre-access victim. Upstream `miss` is `access(way)`:
//!   call `access(way())` from one parent action. The
//!   multi-touch `access(Seq[Valid[UInt]])` form is the fold
//!   of `pure::*_next` over the valid touches in order, as
//!   upstream `get_next_state(state, touch_ways)` defines it.
//!   Ready class E under this mapping: no ready signal
//!   upstream to mask — `access` is always accepted once per
//!   cycle and `way()`/`state_read()` read registered state,
//!   cycle-exact.
//! - `touch` is truncated to `ceil(log2(ways))` bits, as
//!   upstream (`get_next_state` pads/extracts to that width).
//!   Out-of-range touches (`ways <= touch < 2^ceil(log2(ways))`,
//!   non-power-of-two ways) therefore behave as the upstream
//!   circuit does, not as a no-op: the PLRU tree walk and the
//!   TrueLRU matrix update are transliterated so those cases
//!   match bit for bit (exhaustively checked, see below).
//!   Callers should still only touch real ways.
//! - Reset state is all-zero (upstream `RegInit(0)`): PLRU
//!   victim is way 0; TrueLRU victim is the highest way
//!   (no pair marked more-recent, so the highest index is the
//!   one every other way is vacuously/not more recent than
//!   under the matrix decode).
//! - Caps from the `Bits<32>` state container: PLRU `ways <= 32`,
//!   TrueLRU `ways <= 8` (28 state bits); `construct` asserts.
//!   `ways = 1` is degenerate (zero state bits, victim always
//!   0, access is a no-op), matching upstream.
//! - Not translated: `RandomReplacement` / `SeqRandom`
//!   (LFSR policies).
//!
//! # Set-indexed wrappers: `SeqPlruCL` and `SetAssocLruCL`
//!
//! `SeqPlruCL<SETS, WAYS>` is upstream `SeqPLRU(n_sets,
//! n_ways)`: per-set PLRU state in a synchronous-read memory,
//! one read port and one write port, E-class under the
//! mapping below (ready is one call per callee per cycle;
//! there is no other ready upstream).
//!
//! - `access(set)` presents the read address in cycle N;
//!   the read data (`current_state()`, upstream
//!   `current_state`) and `way()` (upstream `way`, the PLRU
//!   victim of `current_state`) are valid from cycle N+1
//!   and hold until the next `access` lands. `way()` in
//!   the access cycle still reflects the previous read.
//!   Before any `access`, `current_state` is zero.
//! - `update(SeqPlruUpdate { valid, hit, set, way })` is
//!   upstream `update(valid, hit, set, way)`: when `valid`,
//!   `state[set] := plru_next(current_state, hit ? way :
//!   way())` at the cycle edge. Note the next state is
//!   computed from `current_state` (the last read), not
//!   from `state[set]` re-read: the caller is expected to
//!   `access(set)` in an earlier cycle and `update` for
//!   that set while `current_state` holds its state, as
//!   upstream. `valid = false` writes nothing (the call
//!   still occupies the cycle's one update slot).
//! - Read-under-write hazard, preserved not fixed: an
//!   `access(set)` in the same cycle as an `update` writing
//!   the same set captures the *pre-write* state
//!   (`SyncReadMem` read-under-write = old; no bypass), so
//!   back-to-back same-set accesses see stale state and a
//!   second update computed from it overwrites (loses) the
//!   first update. This is upstream semantics; a parent
//!   that needs the fresh state must space same-set
//!   accesses or bypass itself.
//! - Reset refinement: upstream the state memory is
//!   uninitialized (contents undefined until each set's
//!   first update). Here every set resets to zero, the
//!   `RegInit(0)` value of the single-set and `SetAssocLRU`
//!   forms; equivalence is stated under that refinement.
//! - `set` must be `< SETS` (asserted; for `update`, only
//!   when `valid`). Upstream the address is
//!   `ceil(log2(n_sets))` bits and out-of-range values are
//!   a decode don't-care. `WAYS` caps as `PseudoLruCL`.
//!
//! `SetAssocLruCL<SETS, WAYS, PLRU, LANES>` is upstream
//! `SetAssocLRU(n_sets, n_ways, policy)`: per-set state in
//! a register vector (reset zero, as upstream `RegInit`),
//! `PLRU = true` for `"plru"`, `false` for `"lru"`
//! (`TrueLRU`, so `WAYS <= 8` then; `WAYS <= 32` for PLRU).
//! E-class under the mapping below.
//!
//! - `way(set)` is combinational from the registered
//!   per-set state (upstream `way(set)`): an access in
//!   cycle N is visible to `way(set)` from cycle N+1, and
//!   `way(set)` in the access cycle returns the pre-access
//!   victim. `state_read(set)` exposes the packed per-set
//!   state (observation query; upstream has no such port).
//! - `access(SetAssocAccess { set, touch_way })` is the
//!   single-touch form (upstream `access(set, touch_way)`).
//! - `access_lane(idx, Option<SetAssocAccess>)`, a family
//!   of `LANES` callees, is the simultaneous form
//!   (upstream `access(sets, touch_ways)` with
//!   `LANES = sets.size`): lane `idx` presents
//!   `Some({set, touch_way})` for a valid touch or `None`
//!   for an invalid lane. Per set, the valid touches
//!   targeting it fold in lane order over that set's state
//!   (upstream per-set `get_next_state(state, set_touch_ways)`
//!   fold); sets with no valid touch are unchanged, and
//!   several lanes may target the same set in one cycle.
//! - The two access forms are alternatives upstream; if
//!   both are presented in one cycle here, the pinned
//!   order is single access first, then the lane fold
//!   (upstream order would depend on parent call order).
//!   One `access` and one call per lane per cycle; a
//!   second call is not ready. `set < SETS` asserted.
//!
//! # ReorderQueue CAM: interface mapping and pinned order
//!
//! `ReorderQueueCamCL<T, N>` is the CAM branch upstream selects
//! when `2^tagWidth > size` (`N` here is `size`): `N` slots,
//! each with data, tag, and a free bit (all free at reset).
//! The direct-mapped branch (`size >= 2^tagWidth`, slot index
//! is the tag) is not translated.
//!
//! - `enq(ReorderEnq { tag, data })` callee: `enq.ready` is
//!   "any slot free", evaluated on registered state only. A
//!   same-cycle `deq` freeing a slot does not make `enq`
//!   ready, and an `enq` accepted this cycle is not visible to
//!   a same-cycle `deq`/`query` (registered arrays upstream).
//!   The entry lands in the lowest-index free slot
//!   (`PriorityEncoder(roq_free)`), visible from the next
//!   cycle. There is no tag-uniqueness check: duplicate tags
//!   occupy distinct slots if space allows.
//! - `query(tag) -> Option<T>` callee: the combinational
//!   `deq.data`/`deq.matches` pair without freeing. `Some(data)`
//!   iff an occupied slot carries `tag`; with duplicate tags
//!   the lowest-index matching slot wins
//!   (`PriorityEncoderOH(roq_matches)`). Data is masked
//!   (`None`) when there is no match (upstream `Mux1H` of a
//!   zero-hot select is 0).
//! - `deq(tag) -> Option<T>` callee: `query` plus the upstream
//!   `deq.valid` free, applied at the cycle edge. The freed
//!   slot is the lowest-index matching slot. Pinned upstream
//!   quirk: a `deq` with no match frees slot 0 anyway
//!   (`roq_free(OHToUInt(roq_deq_onehot))` with a zero-hot
//!   one-hot decodes to index 0), discarding whatever entry
//!   slot 0 held. This translation reproduces the quirk
//!   exactly; it is directed-tested and called out here rather
//!   than silently fixed, because a parent that relies on
//!   deq-only-when-matched never observes it and a parent that
//!   does not must see upstream behaviour.
//! - Enq-versus-deq slot reuse, pinned: within a cycle the
//!   upstream assignment order is enq write first, deq free
//!   second (last assignment wins per slot). The only slot
//!   both can touch is slot 0 via the no-match free when slot 0
//!   was the lowest free slot: the enq data/tag are written
//!   but the slot ends the cycle free, so the entry is lost.
//!   In all other cases the enq slot (free) and the deq slot
//!   (occupied, or slot 0) are distinct and both updates land.
//!   The commit block below applies the updates in that order.
//! - Tags are full `u32` here; upstream tags are `tagWidth`
//!   bits. Mask tags to the upstream width in the parent if
//!   wrap-around aliasing matters. One `enq` and one `deq` per
//!   cycle (unique call sites); a second call is not ready,
//!   mirroring one wire value per cycle upstream.
//!
//! # Equivalence judge
//!
//! - LRU/PLRU: SystemVerilog generated by firtool 1.166.1 from
//!   Chisel 7.17.0 elaborating the upstream
//!   `Replacement.scala` source itself (copied unmodified into
//!   the generator project; only the `cover`/`UnitTest`/
//!   `Random` leaves and the `util` package implicits it
//!   references were stubbed, none of which the two policies
//!   use), wrapped two ways: stateful (`access`/`way`/`state`,
//!   ways = 4, 80-cycle directed+seeded-random touch sequence)
//!   and combinational (`get_next_state`/`get_replace_way`
//!   over every state and every truncated touch value: PLRU
//!   ways = 3, 4, 5; TrueLRU ways = 3, 4). Traces captured under Verilator 5.020 (C++
//!   harness) and embedded in `tests/replacement.rs`; the CL
//!   components and pure helpers must match every entry.
//!   Exhaustive small-ways checks against an independent
//!   recursive transliteration of the Scala in the test file
//!   cover ways 1..=9 (PLRU) and 1..=8 (TrueLRU) beyond the
//!   firtool fixtures.
//! - ReorderQueue CAM: same firtool flow elaborating upstream
//!   `ReorderQueue.scala` (`tagWidth = 4`, `size = 3`, data 8
//!   bits), 81-cycle stimulus (directed prefix pinning
//!   duplicate tags, full-queue enq, no-match deq slot-0 free,
//!   same-cycle enq+deq, then seeded random), per-cycle
//!   (`enq.ready`, `deq.matches`, `deq.data` masked on
//!   no-match) trace embedded in `tests/replacement.rs` and
//!   replayed exactly, ready included (this block is E class
//!   under the mapping above). Randomized tests cross-check a
//!   golden slot model in the test file, quirk included.
//! - Set-indexed wrappers: directed tests pin the
//!   `SeqPLRU` read latency, hold, hit/miss update, and
//!   same-set read-under-write stale hazard (including the
//!   lost first update), and the `SetAssocLRU` pre-access
//!   victim, same-set lane fold order, and invalid lanes,
//!   for both policies; randomized tests cross-check
//!   independent golden models of the contracts above
//!   (built on the SV-verified pure helpers) over
//!   non-power-of-two set/way counts, with schedule-seed
//!   invariance. No separate firtool fixture: the wrappers
//!   add only the memory/register-vector timing stated
//!   above around the already-replayed policy functions.
//! - Formal (2026-12-22, yosys 0.72 / sby / smtbmc+bitwuzla):
//!   the CL components emitted to SV by ratchet-sv were
//!   mitered against the firtool SV above (reset held two
//!   cycles, inputs idle) and proved by k-induction:
//!   `PseudoLruCL<4>` and `TrueLruCL<4>` (`way` and packed
//!   `state` exact every cycle, 2-bit touch), and
//!   `ReorderQueueCamCL<u8, 3>` against `tagWidth = 4`
//!   (`enq.ready`, query and dequeue match/data exact, with a
//!   state-correspondence invariant asserted through
//!   formal-only debug ports on copies of both sides).

use ratchet::{cl_component, cl_impl, Bits, ClTrace, Pending, Poison, TraceValue};

/// `SeqPlruCL` update beat (upstream
/// `update(valid, hit, set, way)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct SeqPlruUpdate {
    pub valid: bool,
    pub hit: bool,
    pub set: u32,
    pub way: u32,
}

/// `SetAssocLruCL` access beat (upstream
/// `access(set, touch_way)`; one lane of the simultaneous
/// form is `Option<SetAssocAccess>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct SetAssocAccess {
    pub set: u32,
    pub touch_way: u32,
}

/// `ReorderQueueCamCL` enqueue beat (upstream
/// `ReorderQueueWrite { data, tag }`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct ReorderEnq<T: Copy + TraceValue + 'static> {
    pub tag: u32,
    pub data: T,
}

// Plain-integer arithmetic in the helpers is spelled
// wrapping_*: the driver cannot prove the plain forms cannot
// overflow; every value is bounded by construction (ways <= 32)
// and wrapping never actually wraps. Packed state is
// `Bits<32>`; the way count is a const generic and every loop
// has a static unroll bound for the SV emitter (the tree walks
// run a fixed number of iterations with the descent guarded).
#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Packed state width of `PseudoLRU(ways)`: `ways - 1` bits
    /// (0 for `ways <= 1`).
    pub fn plru_nbits(ways: u32) -> u32 {
        if ways <= 1 {
            0
        } else {
            ways.wrapping_sub(1)
        }
    }

    /// Packed state width of `TrueLRU(ways)`:
    /// `ways * (ways - 1) / 2` bits.
    pub fn lru_nbits(ways: u32) -> u32 {
        ways.wrapping_mul(ways.wrapping_sub(1)) / 2
    }

    fn mask(nbits: u32) -> Bits<32> {
        let mut result: Bits<32> = Bits::ZERO;
        let mut i = 0u32;
        while i < 32 {
            if i < nbits {
                result.set(i as usize, true);
            }
            i = i.wrapping_add(1);
        }
        result
    }

    fn ceil_log2(x: u32) -> u32 {
        let mut bits = 0u32;
        let mut covered = 1u32;
        let mut iter = 0usize;
        while iter < 6 {
            if covered < x {
                covered = covered.wrapping_mul(2);
                bits = bits.wrapping_add(1);
            }
            iter = iter.wrapping_add(1);
        }
        bits
    }

    /// Largest power of two strictly below `tree` (tree >= 3):
    /// the lower (right) subtree way count.
    fn right_ways(tree: u32) -> u32 {
        let mut right = 1u32;
        let mut k = 1u32;
        while k < 6 {
            if k < ceil_log2(tree) {
                right = right.wrapping_mul(2);
            }
            k = k.wrapping_add(1);
        }
        right
    }

    /// Truncate `touch` to `ceil(log2(ways))` bits, as upstream
    /// `get_next_state` pads/extracts to that width.
    fn trunc_touch(touch: u32, ways: u32) -> u32 {
        let mut result = 0u32;
        let mut bit = 1u32;
        let mut i = 0u32;
        while i < 6 {
            if i < ceil_log2(ways) && touch & bit != 0 {
                result |= bit;
            }
            bit = bit.wrapping_mul(2);
            i = i.wrapping_add(1);
        }
        result
    }

    /// `PseudoLRU.get_replace_way(state)`: descend the tree;
    /// the root bit (top of the packed state) says whether the
    /// upper subtree (ways `right..WAYS`, where `right` is the
    /// largest power of two below `WAYS`) is older. State bits
    /// above `WAYS - 1` are masked off.
    pub fn plru_way<const WAYS: usize>(state: Bits<32>) -> u32 {
        let ways = WAYS as u32;
        if ways <= 1 {
            return 0;
        }
        let mut segment = state & mask(ways.wrapping_sub(1));
        let mut tree = ways;
        let mut offset = 0u32;
        let mut iter = 0usize;
        while iter < 6 {
            if tree > 2 {
                let right = right_ways(tree);
                let left_older = segment.get(tree.wrapping_sub(2) as usize);
                if left_older {
                    offset = offset.wrapping_add(right);
                    // Upper subtree segment: source bits
                    // [right - 1, tree - 2), rebased to 0.
                    let mut next_segment: Bits<32> = Bits::ZERO;
                    let mut src = 0u32;
                    while src < 32 {
                        if src >= right.wrapping_sub(1)
                            && src < tree.wrapping_sub(2)
                            && segment.get(src as usize)
                        {
                            next_segment
                                .set(src.wrapping_sub(right.wrapping_sub(1)) as usize, true);
                        }
                        src = src.wrapping_add(1);
                    }
                    segment = next_segment;
                    tree = tree.wrapping_sub(right);
                } else {
                    segment &= mask(right.wrapping_sub(1));
                    tree = right;
                }
            }
            iter = iter.wrapping_add(1);
        }
        if tree == 2 && segment.get(0) {
            offset = offset.wrapping_add(1);
        }
        offset
    }

    /// `PseudoLRU.get_next_state(state, touch)`: every tree node
    /// on the touched way's path records the opposite subtree
    /// as older; off-path subtrees are unchanged. `touch` is
    /// truncated to `ceil(log2(WAYS))` bits first, as upstream.
    pub fn plru_next<const WAYS: usize>(state: Bits<32>, touch: u32) -> Bits<32> {
        let ways = WAYS as u32;
        if ways <= 1 {
            return Bits::ZERO;
        }
        let mut result = state & mask(ways.wrapping_sub(1));
        // Walk the touch path: (tree ways, segment base bit,
        // touch value local to the subtree). The segment for a
        // tree of `tree` ways occupies bits
        // [base, base + tree - 2], root at the top; the lower
        // (right) subtree segment starts at `base`, the upper
        // (left) subtree segment at `base + right - 1`.
        let mut tree = ways;
        let mut base = 0u32;
        let mut local = trunc_touch(touch, ways);
        let mut iter = 0usize;
        while iter < 6 {
            if tree > 2 {
                let right = right_ways(tree);
                // Root bit: upper subtree older iff the touch is
                // in the lower subtree (local < right).
                let root = base.wrapping_add(tree).wrapping_sub(2) as usize;
                if local < right {
                    result.set(root, true);
                    tree = right;
                } else {
                    result.set(root, false);
                    base = base.wrapping_add(right.wrapping_sub(1));
                    local = local.wrapping_sub(right);
                    tree = tree.wrapping_sub(right);
                }
            }
            iter = iter.wrapping_add(1);
        }
        if tree == 2 {
            result.set(base as usize, local & 1 == 0);
        }
        result & mask(ways.wrapping_sub(1))
    }

    /// Bit index of pair `(i, j)`, `i < j`, in the packed
    /// TrueLRU matrix: segments by ascending `i`, within a
    /// segment by ascending `j`.
    fn lru_pair_bit(ways: u32, i: u32, j: u32) -> u32 {
        let mut base = 0u32;
        let mut k = 0u32;
        while k < 32 {
            if k < i {
                base = base.wrapping_add(ways.wrapping_sub(1).wrapping_sub(k));
            }
            k = k.wrapping_add(1);
        }
        base.wrapping_add(j.wrapping_sub(i).wrapping_sub(1))
    }

    /// `TrueLRU.get_replace_way(state)`: the way every other
    /// way is more recent than. For an inconsistent state (no
    /// such way, or several) the upstream `OHToUInt` decode
    /// returns the bitwise OR of the candidate indices (0 when
    /// none); that fall-through is reproduced.
    pub fn lru_way<const WAYS: usize>(state: Bits<32>) -> u32 {
        let ways = WAYS as u32;
        if ways <= 1 {
            return 0;
        }
        let state = state & mask(lru_nbits(ways));
        let mut result = 0u32;
        let mut i = 0usize;
        while i < WAYS {
            let mut is_lru = true;
            let mut j = 0usize;
            while j < WAYS {
                if j > i {
                    // j more recent than i?
                    if !state.get(lru_pair_bit(ways, i as u32, j as u32) as usize) {
                        is_lru = false;
                    }
                } else if j < i {
                    // i more recent than j would disqualify i.
                    if state.get(lru_pair_bit(ways, j as u32, i as u32) as usize) {
                        is_lru = false;
                    }
                }
                j = j.wrapping_add(1);
            }
            if is_lru {
                result |= i as u32;
            }
            i = i.wrapping_add(1);
        }
        result
    }

    /// `TrueLRU.get_next_state(state, touch)`: the touched way
    /// becomes more recent than every other way; pairs not
    /// involving it are unchanged. `touch` is truncated to
    /// `ceil(log2(WAYS))` bits; an out-of-range touch sets no
    /// pair (upstream `UIntToOH` drops the bit) and the state
    /// is unchanged.
    pub fn lru_next<const WAYS: usize>(state: Bits<32>, touch: u32) -> Bits<32> {
        let ways = WAYS as u32;
        if ways <= 1 {
            return Bits::ZERO;
        }
        let state = state & mask(lru_nbits(ways));
        let touch = trunc_touch(touch, ways);
        if touch >= ways {
            return state;
        }
        // Pair (i, j) records "j more recent than i": touching
        // `touch` clears its row (no higher way is more recent
        // than it now) and sets pair (j, touch) for every lower
        // j (touch is more recent than each of them).
        let mut result = state;
        let mut j = 0usize;
        while j < WAYS {
            if j as u32 > touch {
                result.set(lru_pair_bit(ways, touch, j as u32) as usize, false);
            } else if (j as u32) < touch {
                result.set(lru_pair_bit(ways, j as u32, touch) as usize, true);
            }
            j = j.wrapping_add(1);
        }
        result
    }
}

// ============================ PseudoLRU / TrueLRU components ============================

/// Single-set `PseudoLRU(WAYS)`: `access(touch)` updates the
/// tree state at the cycle edge; `way()` is the combinational
/// victim from the registered state.
#[cl_component(synth)]
pub struct PseudoLruCL<const WAYS: usize> {
    #[state(default = Bits::<32>::ZERO)]
    pub state: Bits<32>,
    #[pending]
    pub req: Pending<u32>,
}

impl<const WAYS: usize> PseudoLruCL<WAYS> {
    pub fn construct() -> Self {
        assert!(WAYS >= 1 && WAYS <= 32, "PseudoLruCL requires 1 <= WAYS <= 32");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const WAYS: usize> PseudoLruCL<WAYS> {
    /// Present this cycle's touched way; the state update lands
    /// at the cycle edge (upstream `access`).
    #[callee]
    pub fn access(&mut self, touch: u32) {
        self.req.set(touch);
    }

    /// Current victim way (upstream `way`).
    #[callee]
    pub fn way(&self) -> u32 {
        pure::plru_way::<WAYS>(self.state)
    }

    /// Packed tree state (upstream `state_read`).
    #[callee]
    pub fn state_read(&self) -> Bits<32> {
        self.state
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.req.valid() {
            let touch = self.req.consume();
            self.state = pure::plru_next::<WAYS>(self.state, touch);
        }
    }
}

/// Single-set `TrueLRU(WAYS)`: `access(touch)` updates the
/// triangular matrix at the cycle edge; `way()` is the
/// combinational victim from the registered state.
#[cl_component(synth)]
pub struct TrueLruCL<const WAYS: usize> {
    #[state(default = Bits::<32>::ZERO)]
    pub state: Bits<32>,
    #[pending]
    pub req: Pending<u32>,
}

impl<const WAYS: usize> TrueLruCL<WAYS> {
    pub fn construct() -> Self {
        assert!(WAYS >= 1 && WAYS <= 8, "TrueLruCL requires 1 <= WAYS <= 8");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const WAYS: usize> TrueLruCL<WAYS> {
    /// Present this cycle's touched way; the state update lands
    /// at the cycle edge (upstream `access`).
    #[callee]
    pub fn access(&mut self, touch: u32) {
        self.req.set(touch);
    }

    /// Current victim way (upstream `way`).
    #[callee]
    pub fn way(&self) -> u32 {
        pure::lru_way::<WAYS>(self.state)
    }

    /// Packed matrix state (upstream `state_read`).
    #[callee]
    pub fn state_read(&self) -> Bits<32> {
        self.state
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.req.valid() {
            let touch = self.req.consume();
            self.state = pure::lru_next::<WAYS>(self.state, touch);
        }
    }
}

// ============================ SeqPLRU / SetAssocLRU ============================

/// Rocket Chip `SeqPLRU(SETS, WAYS)`: per-set PLRU state in
/// a synchronous-read memory. `access(set)` in cycle N makes
/// `current_state()` / `way()` reflect that set from cycle
/// N+1; `update(..)` writes `plru_next(current_state, ..)`
/// back. Same-set read-under-write returns the pre-write
/// state (stale hazard preserved). E-class under the
/// module-doc mapping, zero reset refinement included.
#[cl_component(synth)]
pub struct SeqPlruCL<const SETS: usize, const WAYS: usize> {
    #[state(default = [Bits::<32>::ZERO; SETS])]
    pub state: [Bits<32>; SETS],
    /// Registered read data (upstream `current_state`).
    #[state(default = Bits::<32>::ZERO)]
    pub cur_state: Bits<32>,
    #[pending]
    pub access_req: Pending<u32>,
    #[pending]
    pub update_req: Pending<SeqPlruUpdate>,
}

impl<const SETS: usize, const WAYS: usize> SeqPlruCL<SETS, WAYS> {
    pub fn construct() -> Self {
        assert!(SETS >= 1, "SeqPlruCL requires SETS >= 1");
        assert!(
            WAYS >= 1 && WAYS <= 32,
            "SeqPlruCL requires 1 <= WAYS <= 32"
        );
        Self::cl_new()
    }
}

#[cl_impl]
impl<const SETS: usize, const WAYS: usize> SeqPlruCL<SETS, WAYS> {
    /// Present the read set (upstream `access(set)`); the
    /// state lands in `current_state()` at the cycle edge.
    #[callee]
    pub fn access(&mut self, set: u32) {
        assert!((set as usize) < SETS, "SeqPlruCL access set out of range");
        self.access_req.set(set);
    }

    /// Write back the updated state (upstream
    /// `update(valid, hit, set, way)`): on `valid`,
    /// `state[set] := plru_next(current_state, hit ? way :
    /// way())` at the cycle edge.
    #[callee]
    pub fn update(&mut self, msg: SeqPlruUpdate) {
        if msg.valid {
            assert!(
                (msg.set as usize) < SETS,
                "SeqPlruCL update set out of range"
            );
        }
        self.update_req.set(msg);
    }

    /// Victim way of the last-read state (upstream `way`).
    #[callee]
    pub fn way(&self) -> u32 {
        pure::plru_way::<WAYS>(self.cur_state)
    }

    /// Last-read packed state (upstream `current_state`).
    #[callee]
    pub fn current_state(&self) -> Bits<32> {
        self.cur_state
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Capture the read data from the pre-edge memory
        // first: a same-cycle update writing the read set
        // is not bypassed (read-under-write = old), the
        // upstream SyncReadMem hazard.
        let mut captured: Option<Bits<32>> = None;
        if self.access_req.valid() {
            let set = self.access_req.consume();
            captured = Some(self.state[set as usize]);
        }
        if self.update_req.valid() {
            let msg = self.update_req.consume();
            if msg.valid {
                let touch = if msg.hit {
                    msg.way
                } else {
                    pure::plru_way::<WAYS>(self.cur_state)
                };
                self.state[msg.set as usize] = pure::plru_next::<WAYS>(self.cur_state, touch);
            }
        }
        if let Some(v) = captured {
            self.cur_state = v;
        }
    }
}

/// Rocket Chip `SetAssocLRU(SETS, WAYS, policy)`: per-set
/// state in a register vector, combinational `way(set)`,
/// single access plus a `LANES`-wide simultaneous access
/// family (per-set fold in lane order). `PLRU = true` is
/// `"plru"`, `false` is `"lru"` (TrueLRU). E-class under
/// the module-doc mapping.
#[cl_component(synth)]
pub struct SetAssocLruCL<const SETS: usize, const WAYS: usize, const PLRU: bool, const LANES: usize>
{
    #[state(default = [Bits::<32>::ZERO; SETS])]
    pub state: [Bits<32>; SETS],
    #[pending]
    pub access_req: Pending<SetAssocAccess>,
    #[pending(vis = bypass)]
    pub lane_req: Vec<Pending<Option<SetAssocAccess>>>,
}

impl<const SETS: usize, const WAYS: usize, const PLRU: bool, const LANES: usize>
    SetAssocLruCL<SETS, WAYS, PLRU, LANES>
{
    pub fn construct() -> Self {
        assert!(SETS >= 1, "SetAssocLruCL requires SETS >= 1");
        assert!(LANES >= 1, "SetAssocLruCL requires LANES >= 1");
        assert!(
            WAYS >= 1 && (if PLRU { WAYS <= 32 } else { WAYS <= 8 }),
            "SetAssocLruCL requires 1 <= WAYS <= 32 (plru) / 8 (lru)"
        );
        let mut s = Self::cl_new();
        s.lane_req = (0..LANES).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<const SETS: usize, const WAYS: usize, const PLRU: bool, const LANES: usize>
    SetAssocLruCL<SETS, WAYS, PLRU, LANES>
{
    /// Single touch (upstream `access(set, touch_way)`);
    /// lands at the cycle edge.
    #[callee]
    pub fn access(&mut self, msg: SetAssocAccess) {
        assert!(
            (msg.set as usize) < SETS,
            "SetAssocLruCL access set out of range"
        );
        self.access_req.set(msg);
    }

    /// One lane of the simultaneous access (upstream
    /// `access(sets, touch_ways)`): `Some` is a valid
    /// touch, `None` an invalid lane. Per set, valid
    /// touches fold in lane order at the cycle edge.
    #[callee(family, vis = bypass)]
    pub fn access_lane(&mut self, idx: usize, msg: Option<SetAssocAccess>) {
        if let Some(m) = msg {
            assert!(
                (m.set as usize) < SETS,
                "SetAssocLruCL access_lane set out of range"
            );
        }
        self.lane_req[idx].set(msg);
    }

    /// Combinational victim of `set` (upstream `way(set)`).
    #[callee]
    pub fn way(&self, set: u32) -> u32 {
        assert!((set as usize) < SETS, "SetAssocLruCL way set out of range");
        if PLRU {
            pure::plru_way::<WAYS>(self.state[set as usize])
        } else {
            pure::lru_way::<WAYS>(self.state[set as usize])
        }
    }

    /// Packed state of `set` (observation query).
    #[callee]
    pub fn state_read(&self, set: u32) -> Bits<32> {
        assert!(
            (set as usize) < SETS,
            "SetAssocLruCL state_read set out of range"
        );
        self.state[set as usize]
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Per set: fold the single access (pinned first,
        // see module docs), then the valid lane touches
        // targeting the set in lane order, over the
        // pre-edge state; untouched sets keep their state.
        let mut s = 0usize;
        while s < SETS {
            let mut next = self.state[s];
            if self.access_req.valid() {
                let msg = self.access_req.peek();
                if msg.set as usize == s {
                    next = if PLRU {
                        pure::plru_next::<WAYS>(next, msg.touch_way)
                    } else {
                        pure::lru_next::<WAYS>(next, msg.touch_way)
                    };
                }
            }
            let mut lane = 0usize;
            while lane < LANES {
                if self.lane_req[lane].valid() {
                    if let Some(msg) = self.lane_req[lane].peek() {
                        if msg.set as usize == s {
                            next = if PLRU {
                                pure::plru_next::<WAYS>(next, msg.touch_way)
                            } else {
                                pure::lru_next::<WAYS>(next, msg.touch_way)
                            };
                        }
                    }
                }
                lane = lane.wrapping_add(1);
            }
            self.state[s] = next;
            s = s.wrapping_add(1);
        }
        if self.access_req.valid() {
            self.access_req.consume();
        }
        let mut lane = 0usize;
        while lane < LANES {
            if self.lane_req[lane].valid() {
                self.lane_req[lane].consume();
            }
            lane = lane.wrapping_add(1);
        }
    }
}

// ============================ ReorderQueue CAM ============================

/// Rocket Chip `ReorderQueue` CAM form (`2^tagWidth > size`,
/// `N = size`): tagged slots, lowest free slot on enqueue,
/// lowest matching slot on dequeue, no-match dequeue frees
/// slot 0 (pinned upstream quirk; see module docs). E class
/// under the module-doc mapping, `enq.ready` included.
#[cl_component(synth)]
pub struct ReorderQueueCamCL<T: Copy + TraceValue + 'static, const N: usize> {
    #[state(uninit)]
    pub data: [Poison<T>; N],
    #[state(default = [0; N])]
    pub tags: [u32; N],
    #[state(default = [true; N])]
    pub free: [bool; N],
    #[pending]
    pub enq_req: Pending<ReorderEnq<T>>,
    #[pending]
    pub deq_req: Pending<u32>,
}

impl<T: Copy + TraceValue + 'static, const N: usize> ReorderQueueCamCL<T, N> {
    pub fn construct() -> Self {
        assert!(N >= 1, "ReorderQueueCamCL requires N >= 1");
        Self::cl_new()
    }
}

#[cl_impl]
impl<T: Copy + TraceValue + 'static, const N: usize> ReorderQueueCamCL<T, N> {
    /// Enqueue `{tag, data}` into the lowest free slot at the
    /// cycle edge. Ready iff any slot is free (registered
    /// state only; a same-cycle dequeue does not refill).
    #[callee(rdy = {
        let mut any_free = false;
        let mut i = 0usize;
        while i < N {
            if self.free[i] {
                any_free = true;
            }
            i = i.wrapping_add(1);
        }
        any_free
    })]
    pub fn enq(&mut self, msg: ReorderEnq<T>) {
        self.enq_req.set(msg);
    }

    /// Combinational tag lookup (upstream `deq.data` /
    /// `deq.matches`) without freeing: lowest matching slot
    /// wins, `None` on no match.
    #[callee]
    pub fn query(&self, tag: u32) -> Option<T> {
        let mut result: Option<T> = None;
        let mut i = N;
        while i > 0 {
            i = i.wrapping_sub(1);
            if !self.free[i] && self.tags[i] == tag {
                result = Some(self.data[i].get());
            }
        }
        result
    }

    /// Tag lookup plus free at the cycle edge (upstream
    /// `deq.valid`). A no-match dequeue frees slot 0 (pinned
    /// quirk, see module docs).
    #[callee]
    pub fn deq(&mut self, tag: u32) -> Option<T> {
        self.deq_req.set(tag);
        let mut result: Option<T> = None;
        let mut i = N;
        while i > 0 {
            i = i.wrapping_sub(1);
            if !self.free[i] && self.tags[i] == tag {
                result = Some(self.data[i].get());
            }
        }
        result
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Both addresses are computed from the pre-edge state
        // (upstream combinational PriorityEncoder /
        // PriorityEncoderOH over the registers); the updates
        // then land in upstream assignment order: enq write
        // first, deq free second (last assignment wins per
        // slot). The only overlap is the no-match free of
        // slot 0 when slot 0 was the enqueue target; the entry
        // is then lost.
        let mut enq_addr = 0usize;
        let mut enq_found = false;
        let mut i = N;
        while i > 0 {
            i = i.wrapping_sub(1);
            if self.free[i] {
                enq_addr = i;
                enq_found = true;
            }
        }
        // Lowest matching slot, or slot 0 on no match
        // (OHToUInt of a zero-hot one-hot).
        let mut deq_addr = 0usize;
        if self.deq_req.valid() {
            let tag = self.deq_req.peek();
            let mut j = N;
            while j > 0 {
                j = j.wrapping_sub(1);
                if !self.free[j] && self.tags[j] == tag {
                    deq_addr = j;
                }
            }
        }
        if self.enq_req.valid() {
            let msg = self.enq_req.consume();
            if enq_found {
                self.data[enq_addr].set(msg.data);
                self.tags[enq_addr] = msg.tag;
                self.free[enq_addr] = false;
            }
        }
        if self.deq_req.valid() {
            self.deq_req.consume();
            self.free[deq_addr] = true;
        }
    }
}
