//! Combinational helper pack: population count (with threshold
//! forms), priority encoding, one-hot encode/decode/check, and
//! one-hot / priority multiplexers, as `#[cl_pure]` pure helpers.
//!
//! # Attribution / license
//!
//! Translated from Chisel `chisel3.util` (`Bitwise.scala`:
//! `PopCount`; `OneHot.scala`: `OHToUInt`, `PriorityEncoder`,
//! `PriorityEncoderOH`, `UIntToOH`; `Mux.scala`: `Mux1H`,
//! `PriorityMux`; `SeqUtils.scala`: the count / priority-mux /
//! one-hot-mux trees behind them), Apache-2.0:
//!
//! Licensed under the Apache License, Version 2.0 (the "License");
//! you may not use this file except in compliance with the License.
//! You may obtain a copy of the License at
//! http://www.apache.org/licenses/LICENSE-2.0 — Unless required by
//! applicable law or agreed to in writing, software distributed
//! under the License is distributed on an "AS IS" BASIS, WITHOUT
//! WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//! See the License for the specific language governing permissions
//! and limitations under the License.
//!
//! Two defined-extension variants follow other sources, noted at
//! each function: `priority_encode_valid` follows Migen
//! `genlib.coding.PriorityEncoder` (BSD-2-Clause, Copyright (c)
//! 2013-2015 M-Labs Limited and contributors; redistribution
//! conditions as in the BSD-2-Clause text reproduced in
//! `sync_fifo.rs`), and `is_onehot0` follows OpenTitan
//! `prim_onehot_check`'s one-hot0 convention (Apache-2.0).
//! This file therefore stays Apache-2.0 / BSD-2-Clause at file
//! level; it is not covered by a blanket MIT grant.
//!
//! # Use from CL bodies
//!
//! Helpers live in the `pure` submodule so checked bodies spell
//! calls `pure::pop_count(x)` after `use
//! ratchet_stdlib::helpers::pure;`. Plain (unchecked) Rust may call
//! them through the re-exports at this module's top level.
//!
//! # Defined behaviour where upstream is unspecified
//!
//! Chisel leaves several cases undefined; where the upstream
//! *circuit* nevertheless defines them, this translation matches
//! the circuit exactly, which is stronger than the contract:
//!
//! * `oh_to_uint`: multi-hot returns the bitwise OR of the set-bit
//!   indices (the recursive split tree computes exactly that);
//!   zero-hot returns 0.
//! * `mux1h_bits`: OR of the masked inputs — multi-hot returns the
//!   bitwise OR of the selected words, zero-hot returns 0. This is
//!   the upstream AND/OR tree verbatim. The generic `mux1h` cannot
//!   OR an arbitrary payload, so it is defined as lowest-set-bit
//!   wins with a caller-supplied default for zero-hot; it agrees
//!   with upstream under the one-hot precondition.
//! * `priority_encoder`: zero-hot returns `N - 1` (it is
//!   `PriorityMux` over the indices, whose fall-through is the last
//!   input). Prefer `priority_encode_valid` when zero-hot is
//!   possible: it returns `(0, false)`, Migen-style.
//! * `priority_mux`: zero-hot returns the last input (upstream
//!   fall-through); `priority_mux_or` takes an explicit default.
//! * `uint_to_oh`: the index is truncated to `ceil(log2(N))` bits
//!   before shifting, exactly as upstream `UIntToOH(in, width)`;
//!   an in-range-after-truncation index `>= N` (non-power-of-two
//!   `N`) yields 0, and `N == 1` always yields `1`. Callers who
//!   want range checking should mask/compare before calling.
//!
//! Result widths: Chisel sizes `PopCount` / encoder outputs to the
//! minimum width; Ratchet helpers return `u32` (a sized integer,
//! synth-legal) with the exact value. `N` is a const generic
//! (`Bits<N>`, `1..=512`); array forms take `[T; N]` / `[bool; N]`.
//!
//! # Equivalence judge
//!
//! Combinational spec formulas, exhaustive over all inputs at
//! small widths (see `tests/helpers.rs`): every `Bits<N>` input
//! for `N` in 1..=8 (popcount + thresholds against
//! `count_ones`, encoders against index formulas), every select
//! pattern for the muxes at `N` in 1..=6, every index (including
//! out-of-range) for `uint_to_oh`, plus a CL component exercising
//! the helpers through `pure::` calls in a `#[once]` body.
//! Result at landing: exhaustive tests pass in debug and release.

pub use pure::{
    is_onehot, is_onehot0, mux1h, mux1h_bits, oh_to_uint, pop_count, pop_count_at_least,
    pop_count_bools, pop_count_equal_to, pop_count_greater_than, priority_encode_valid,
    priority_encoder, priority_encoder_oh, priority_mux, priority_mux_or, uint_to_oh,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Chisel `PopCount(x)`: number of set bits.
    pub fn pop_count<const N: usize>(x: Bits<N>) -> u32 {
        let mut count = 0u32;
        let mut i = 0usize;
        while i < N {
            if x.get(i) {
                count += 1;
            }
            i += 1;
        }
        count
    }

    /// Chisel `PopCount(Seq[Bool])`: number of true entries.
    pub fn pop_count_bools<const N: usize>(x: [bool; N]) -> u32 {
        let mut count = 0u32;
        let mut i = 0usize;
        while i < N {
            if x[i] {
                count += 1;
            }
            i += 1;
        }
        count
    }

    /// Chisel `PopCount.atLeast(n, x)`: `pop_count(x) >= n`, with
    /// the upstream shallow special cases (n = 0, 1, 2, N-1, N).
    pub fn pop_count_at_least<const N: usize>(n: u32, x: Bits<N>) -> bool {
        if n == 0 {
            true
        } else if n == 1 {
            !x.is_zero()
        } else if n == 2 {
            // At least two bits set iff clearing the lowest set bit
            // leaves a nonzero word.
            !(x & (x - Bits::<N>::from_u64(1))).is_zero()
        } else if n > N as u32 {
            false
        } else if n == N as u32 {
            x == Bits::<N>::ONES
        } else if n + 1 == N as u32 {
            // All but at most one bit set.
            x == Bits::<N>::ONES || pop_count(!x) == 1
        } else {
            pop_count(x) >= n
        }
    }

    /// Chisel `PopCount.greaterThan(n, x)`: `pop_count(x) > n`.
    pub fn pop_count_greater_than<const N: usize>(n: u32, x: Bits<N>) -> bool {
        if n >= N as u32 {
            false
        } else {
            pop_count_at_least(n + 1, x)
        }
    }

    /// Chisel `PopCount.equalTo(n, x)`: `pop_count(x) == n`, with
    /// the upstream complement trick near full width.
    pub fn pop_count_equal_to<const N: usize>(n: u32, x: Bits<N>) -> bool {
        if n > N as u32 {
            false
        } else if n <= 1 {
            pop_count_at_least(n, x) && !pop_count_greater_than(n, x)
        } else if n + 1 >= N as u32 {
            // n == N-1 or n == N: count the clear bits instead.
            pop_count(!x) == N as u32 - n
        } else {
            pop_count(x) == n
        }
    }

    /// Chisel `PriorityEncoder(x)`: index of the least-significant
    /// set bit. Zero-hot returns `N - 1` (upstream circuit
    /// fall-through; contractually undefined upstream — see module
    /// documentation). Requires `N >= 1`, which `Bits<N>` enforces.
    pub fn priority_encoder<const N: usize>(x: Bits<N>) -> u32 {
        let mut result = (N - 1) as u32;
        let mut i = N;
        while i > 0 {
            i -= 1;
            if x.get(i) {
                result = i as u32;
            }
        }
        result
    }

    /// Migen `coding.PriorityEncoder` form: `(index, any)` where
    /// `index` is the least-significant set bit and `any` is false
    /// (with `index == 0`) when no bit is set.
    pub fn priority_encode_valid<const N: usize>(x: Bits<N>) -> (u32, bool) {
        let mut result = 0u32;
        let mut any = false;
        let mut i = N;
        while i > 0 {
            i -= 1;
            if x.get(i) {
                result = i as u32;
                any = true;
            }
        }
        (result, any)
    }

    /// Chisel `PriorityEncoderOH(x)`: only the least-significant
    /// set bit of `x` remains set; zero-hot returns 0.
    pub fn priority_encoder_oh<const N: usize>(x: Bits<N>) -> Bits<N> {
        let mut result = Bits::<N>::ZERO;
        let mut i = N;
        while i > 0 {
            i -= 1;
            if x.get(i) {
                result = Bits::<N>::ZERO;
                result.set(i, true);
            }
        }
        result
    }

    /// Chisel `OHToUInt(x)`: index of the sole set bit. Defined
    /// extension matching the upstream circuit: multi-hot returns
    /// the bitwise OR of set-bit indices, zero-hot returns 0.
    pub fn oh_to_uint<const N: usize>(x: Bits<N>) -> u32 {
        let mut result = 0u32;
        let mut i = 0usize;
        while i < N {
            if x.get(i) {
                result |= i as u32;
            }
            i += 1;
        }
        result
    }

    /// Chisel `UIntToOH(idx, N)`: one-hot word with bit `idx` set,
    /// with upstream index truncation to `ceil(log2(N))` bits
    /// (`N == 1` always yields `1`; a truncated index `>= N`
    /// yields 0). See module documentation.
    pub fn uint_to_oh<const N: usize>(idx: u32) -> Bits<N> {
        if N == 1 {
            Bits::<N>::ONES
        } else {
            // ceil(log2(N)) for N >= 2.
            let mut shift_bits = 0u32;
            let mut covered = 1usize;
            while covered < N {
                covered *= 2;
                shift_bits += 1;
            }
            let truncated = idx & 1u32.wrapping_shl(shift_bits).wrapping_sub(1);
            if (truncated as usize) < N {
                let mut result = Bits::<N>::ZERO;
                result.set(truncated as usize, true);
                result
            } else {
                Bits::<N>::ZERO
            }
        }
    }

    /// Exactly one bit set (one-hot check; `pop_count(x) == 1`,
    /// spelled with the clear-lowest-bit trick).
    pub fn is_onehot<const N: usize>(x: Bits<N>) -> bool {
        !x.is_zero() && (x & (x - Bits::<N>::from_u64(1))).is_zero()
    }

    /// At most one bit set (OpenTitan `prim_onehot_check`
    /// one-hot0 convention).
    pub fn is_onehot0<const N: usize>(x: Bits<N>) -> bool {
        (x & (x - Bits::<N>::from_u64(1))).is_zero()
    }

    /// Chisel `Mux1H(sel, inputs)` for bit-vector payloads: OR of
    /// the masked inputs, exact for every select pattern
    /// (multi-hot ORs, zero-hot yields 0).
    pub fn mux1h_bits<const N: usize, const W: usize>(
        sel: Bits<N>,
        inputs: [Bits<W>; N],
    ) -> Bits<W> {
        let mut result = Bits::<W>::ZERO;
        let mut i = 0usize;
        while i < N {
            if sel.get(i) {
                result = result | inputs[i];
            }
            i += 1;
        }
        result
    }

    /// Chisel `Mux1H(sel, inputs)` for arbitrary payloads, defined
    /// extension: lowest set select bit wins, `default` on
    /// zero-hot. Agrees with upstream under the one-hot
    /// precondition; use `mux1h_bits` for the exact OR-tree form.
    pub fn mux1h<T: Copy, const N: usize>(sel: Bits<N>, inputs: [T; N], default: T) -> T {
        let mut result = default;
        let mut i = N;
        while i > 0 {
            i -= 1;
            if sel.get(i) {
                result = inputs[i];
            }
        }
        result
    }

    /// Chisel `PriorityMux(sel, inputs)`: first (lowest-index)
    /// true select wins; zero-hot returns the last input
    /// (upstream fall-through). Requires `N >= 1`.
    pub fn priority_mux<T: Copy, const N: usize>(sel: Bits<N>, inputs: [T; N]) -> T {
        // N >= 1 because Bits<N> requires N >= 1.
        let mut result = inputs[N - 1];
        let mut i = N;
        while i > 0 {
            i -= 1;
            if sel.get(i) {
                result = inputs[i];
            }
        }
        result
    }

    /// `PriorityMux` with an explicit zero-hot default
    /// (`MuxCase`-style fall-through).
    pub fn priority_mux_or<T: Copy, const N: usize>(sel: Bits<N>, inputs: [T; N], default: T) -> T {
        mux1h(sel, inputs, default)
    }
}
