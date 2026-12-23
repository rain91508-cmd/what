//! Carry-save reduction (3:2 / 4:2 compressors, Wallace and
//! Dadda trees, multi-operand adder) and parallel-prefix adders
//! (Kogge-Stone, Brent-Kung, Han-Carlson, Sklansky), as
//! `#[cl_pure]` pure helpers width-generic over `Bits<N>`.
//!
//! # Attribution / license
//!
//! The carry-save tree semantics follow Chisel
//! `chisel3.util.CarrySaveAdder` (`CircuitMath.scala`:
//! `sumCarry` reduces a sequence of terms to a redundant
//! sum/carry pair with a Wallace-style grouped-by-three
//! recursion; `apply` finishes with a carry-propagate add),
//! Apache-2.0. The Brent-Kung interface contract (operands
//! plus carry-in to sum plus carry-out, group generate /
//! propagate prefix network) follows the Zaozi stdlib
//! `BrentKungAdder` / `PrefixAdderCommon` generators
//! (SPDX-FileCopyrightText: 2026 xinpian-tech), Apache-2.0;
//! the network here is the textbook binary Brent-Kung
//! up/down sweep, not Zaozi's radix-parameterized tree.
//! Kogge-Stone, Han-Carlson, Sklansky, Wallace, and Dadda
//! networks are textbook structures authored for this file.
//! File-level license: Apache-2.0; not covered by a blanket
//! MIT grant.
//!
//! Licensed under the Apache License, Version 2.0 (the
//! "License"); you may not use this file except in compliance
//! with the License. You may obtain a copy of the License at
//! http://www.apache.org/licenses/LICENSE-2.0 — Unless required
//! by applicable law or agreed to in writing, software
//! distributed under the License is distributed on an "AS IS"
//! BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either
//! express or implied. See the License for the specific
//! language governing permissions and limitations under the
//! License.
//!
//! # Contract choices
//!
//! Compressor carry convention: `compress_3_2` returns the
//! carry row *unshifted* (per-bit majority), so the value
//! identity is `a + b + c == sum + 2 * carry` in integers.
//! Chisel's `sumCarry` returns the carry already shifted
//! left by one; here the shift is applied by the reduction
//! tree when it widens rows to the result width, so no bit
//! is ever truncated by a compressor. `compress_4_2` is the
//! classic two-full-adder cell: `cout[i]` feeds the carry-in
//! of column `i + 1` internally (and is independent of the
//! column carry-in, which is the point of the cell), the
//! returned `carry` row is unshifted, and the identity is
//! `a + b + c + d + cin == sum + 2 * carry + cout[N-1] *
//! 2^N`. Only the top `cout` bit leaves the word; the full
//! `cout` word is returned so callers can chain slices or
//! check the independence property.
//!
//! Tree widths: `csa_reduce_*` / `multi_operand_add_*` take
//! `K` operands of width `N` and produce width `R`, which
//! must satisfy `R >= csa_result_width(N, K)` (asserted,
//! never silently truncated), i.e. `R >= N + ceil(log2(K))`
//! for `K >= 2` and `R >= N` for `K <= 1`. With that bound
//! the redundant pair satisfies `sum + carry == total`
//! exactly in integers (no wrap), and the multi-operand
//! adder's carry-out is then always false unless the caller
//! also drives `cin` into a maximal total; it is returned
//! anyway so the final carry-propagate stage is a complete
//! adder. `K == 0` reduces to `(0, 0)`, `K == 1` to
//! `(operand, 0)`, `K == 2` to the two operands widened
//! (already redundant form). Chisel's single-bit "hole"
//! terms are not replicated: add a bit as an operand, or
//! drive `cin` of the multi-operand form.
//!
//! Schedules: Wallace reduces maximally every stage (every
//! triple of rows becomes two). Dadda reduces only enough
//! to reach the next lower Dadda number
//! (2, 3, 4, 6, 9, 13, 19, 28, 42, ...), deferring
//! compressors to later stages. Both achieve the same
//! (minimal) stage count for a given row count — see
//! `wallace_levels` / `dadda_levels` — and use the same
//! total number of 3:2 compressors (`K - 2`); they differ
//! in how compressors are distributed across stages. This
//! is the uniform-width row-count specialization of
//! Dadda's per-column dot-diagram schedule: all operands
//! share width `N`, so column heights start uniform.
//!
//! Prefix adders compute `a + b + cin -> (sum, cout)` with
//! xor-propagate (`p = a ^ b`, `g = a & b`, group combine
//! `(g, p) o (g', p') = (g | (p & g'), p & p')`); Zaozi's
//! Brent-Kung uses or-propagate, which is the same network
//! semantics with a different half-sum spelling. Each
//! network is built as explicit generate/propagate stage
//! arrays (one snapshot per stage), so the topology — not
//! a spelled-out `+` — is what synthesis sees. All four
//! networks accept any `N` in `1..=512`, not only powers
//! of two. The multi-operand adder's final
//! carry-propagate stage is Kogge-Stone; callers who want
//! a different final stage can call `csa_reduce_*` and
//! finish with any prefix adder themselves.
//!
//! # Equivalence judge
//!
//! Directed and deterministic-randomized goldens against
//! exact integer arithmetic (test-side big-integer sum, so
//! widths past 128 are checked exactly, not against
//! another helper): exhaustive prefix adders at every
//! width 1..=8 (all operand pairs and carry-in, all four
//! networks), exhaustive 3:2 / 4:2 compressors at small
//! widths including the `cout`-independence property,
//! exhaustive CSA trees at small `K`/`N`, randomized
//! prefix adders at widths 8..=256 (including
//! non-powers of two) and randomized CSA / multi-operand
//! sums over `K` in 0..=32 at widths up to 256, plus a
//! synth CL component exercising every helper through
//! `pure::` calls in a `#[once]` body (see
//! `tests/csa_prefix.rs`). Formal: hand-written structural
//! SystemVerilog miters mirroring the stage structure
//! (`tests/csa_prefix_formal/`, generated by
//! `gen_miter.py`) checked against behavioral addition
//! with yosys `sat -prove-asserts` (oss-cad-suite yosys
//! 0.72+30): all 13 miters PASS — the four prefix
//! networks at N=64 and N=37, Wallace K=6/N=16 and
//! K=5/N=8, Dadda K=6/N=8 and K=9/N=4 (larger trees
//! such as K=8/N=16 are SAT-hard for yosys/minisat and
//! rest on the Rust goldens), and the 4:2 compressor at
//! N=16 including `cout` independence. Exact
//! configurations are recorded in that directory's
//! `run.sh` header. Result at landing: 8/8 tests pass
//! in debug and release, no warnings in this file or
//! its tests, and the rustc driver check passes over a
//! scratch synth model calling every helper family.

pub use pure::{
    compress_3_2, compress_4_2, csa_reduce_dadda, csa_reduce_wallace, csa_result_width,
    dadda_levels, dadda_target, full_adder, half_adder, multi_operand_add_dadda,
    multi_operand_add_wallace, prefix_add_brent_kung, prefix_add_han_carlson,
    prefix_add_kogge_stone, prefix_add_sklansky, wallace_levels,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// One-bit half adder: `(sum, carry)`.
    pub fn half_adder(a: bool, b: bool) -> (bool, bool) {
        (a ^ b, a & b)
    }

    /// One-bit full adder: `(sum, carry_out)`.
    pub fn full_adder(a: bool, b: bool, cin: bool) -> (bool, bool) {
        let sum = a ^ b ^ cin;
        let cout = (a & b) | (a & cin) | (b & cin);
        (sum, cout)
    }

    /// Word-level 3:2 compressor (carry-save adder cell):
    /// `(sum, carry)` with `sum = a ^ b ^ c` and `carry` the
    /// per-bit majority, returned *unshifted*, so
    /// `a + b + c == sum + 2 * carry` exactly.
    pub fn compress_3_2<const N: usize>(a: Bits<N>, b: Bits<N>, c: Bits<N>) -> (Bits<N>, Bits<N>) {
        let sum = a ^ b ^ c;
        let carry = (a & b) | (a & c) | (b & c);
        (sum, carry)
    }

    /// Word-level 4:2 compressor: two full adders per column.
    /// The first compresses `a, b, c` and its carry-out
    /// `cout[i]` feeds column `i + 1`'s carry-in (so `cout`
    /// is independent of `cin`); the second compresses that
    /// partial sum with `d` and the chained carry-in.
    /// Returns `(sum, carry, cout)` with `carry` unshifted;
    /// `a + b + c + d + cin == sum + 2 * carry +
    /// cout[N-1] * 2^N` exactly.
    pub fn compress_4_2<const N: usize>(
        a: Bits<N>,
        b: Bits<N>,
        c: Bits<N>,
        d: Bits<N>,
        cin: bool,
    ) -> (Bits<N>, Bits<N>, Bits<N>) {
        let mut sum = Bits::<N>::ZERO;
        let mut carry = Bits::<N>::ZERO;
        let mut cout = Bits::<N>::ZERO;
        let mut chained = cin;
        let mut i = 0usize;
        while i < N {
            let (partial, co) = full_adder(a.get(i), b.get(i), c.get(i));
            let (s, cy) = full_adder(partial, d.get(i), chained);
            sum.set(i, s);
            carry.set(i, cy);
            cout.set(i, co);
            chained = co;
            i += 1;
        }
        (sum, carry, cout)
    }

    /// Smallest result width `R` for which a `K`-operand
    /// width-`N` carry-save reduction is exact:
    /// `N + ceil(log2(K))` for `K >= 2`, else `N`.
    pub fn csa_result_width(n: u32, k: u32) -> u32 {
        if k <= 1 {
            n
        } else {
            let mut extra = 0u32;
            let mut capacity = 1u64;
            while capacity < k as u64 {
                capacity *= 2;
                extra += 1;
            }
            n + extra
        }
    }

    /// Largest Dadda number strictly below `k` (the row
    /// count a Dadda stage reduces `k` rows to). For
    /// `k <= 2` no reduction is needed and `k` is returned.
    pub fn dadda_target(k: u32) -> u32 {
        if k <= 2 {
            k
        } else {
            let mut d = 2u64;
            loop {
                let next = d + (d >> 1);
                if next >= k as u64 {
                    return d as u32;
                }
                d = next;
            }
        }
    }

    /// Number of Wallace reduction stages to bring `k` rows
    /// down to the redundant pair (0 for `k <= 2`).
    pub fn wallace_levels(k: u32) -> u32 {
        let mut count = k;
        let mut levels = 0u32;
        while count > 2 {
            count = 2 * (count / 3) + count % 3;
            levels += 1;
        }
        levels
    }

    /// Number of Dadda reduction stages to bring `k` rows
    /// down to the redundant pair (0 for `k <= 2`). Equals
    /// `wallace_levels(k)`: Dadda defers compressors across
    /// stages without adding depth.
    pub fn dadda_levels(k: u32) -> u32 {
        let mut count = k;
        let mut levels = 0u32;
        while count > 2 {
            count = dadda_target(count);
            levels += 1;
        }
        levels
    }

    /// Shared reduction tree. Rows are widened to `R` up
    /// front and each stage replaces triples of rows with
    /// `(sum, carry << 1)` compressor outputs; with
    /// `R >= csa_result_width(N, K)` the row values always
    /// sum to the exact total, so the carry shift never
    /// truncates a set bit.
    fn csa_reduce<const N: usize, const K: usize, const R: usize, const DADDA: bool>(
        ops: [Bits<N>; K],
    ) -> (Bits<R>, Bits<R>) {
        assert!(R >= csa_result_width(N as u32, K as u32) as usize);
        let mut rows = [Bits::<R>::ZERO; K];
        let mut i = 0usize;
        while i < K {
            rows[i] = ops[i].zext::<R>();
            i += 1;
        }
        let mut count = K;
        while count > 2 {
            // Wallace compresses every triple; Dadda only
            // enough triples to reach the next Dadda number.
            let triples = if DADDA {
                count - dadda_target(count as u32) as usize
            } else {
                count / 3
            };
            let mut next = [Bits::<R>::ZERO; K];
            let mut out = 0usize;
            let mut t = 0usize;
            while t < triples {
                let (sum, carry) = compress_3_2(rows[3 * t], rows[3 * t + 1], rows[3 * t + 2]);
                next[out] = sum;
                next[out + 1] = carry << 1usize;
                out += 2;
                t += 1;
            }
            let mut j = 3 * triples;
            while j < count {
                next[out] = rows[j];
                out += 1;
                j += 1;
            }
            rows = next;
            count = out;
        }
        if count == 0 {
            (Bits::<R>::ZERO, Bits::<R>::ZERO)
        } else if count == 1 {
            (rows[0], Bits::<R>::ZERO)
        } else {
            (rows[0], rows[1])
        }
    }

    /// Wallace-tree carry-save reduction of `K` width-`N`
    /// operands to a redundant `(sum, carry)` pair of width
    /// `R` with `sum + carry` equal to the exact total.
    /// Requires `R >= csa_result_width(N, K)` (asserted).
    /// Chisel `CarrySaveAdder.sumCarry` semantics, except
    /// the carry row here is one of two width-`R` rows
    /// rather than a separately sized shifted vector.
    pub fn csa_reduce_wallace<const N: usize, const K: usize, const R: usize>(
        ops: [Bits<N>; K],
    ) -> (Bits<R>, Bits<R>) {
        csa_reduce::<N, K, R, false>(ops)
    }

    /// Dadda-tree carry-save reduction: same contract as
    /// `csa_reduce_wallace`, with each stage reducing only
    /// to the next lower Dadda number.
    pub fn csa_reduce_dadda<const N: usize, const K: usize, const R: usize>(
        ops: [Bits<N>; K],
    ) -> (Bits<R>, Bits<R>) {
        csa_reduce::<N, K, R, true>(ops)
    }

    /// Multi-operand adder: Wallace reduction followed by a
    /// Kogge-Stone carry-propagate stage. Returns
    /// `(sum, cout)` for `total + cin` at width `R`;
    /// requires `R >= csa_result_width(N, K)` (asserted).
    pub fn multi_operand_add_wallace<const N: usize, const K: usize, const R: usize>(
        ops: [Bits<N>; K],
        cin: bool,
    ) -> (Bits<R>, bool) {
        let (sum, carry) = csa_reduce_wallace::<N, K, R>(ops);
        prefix_add_kogge_stone(sum, carry, cin)
    }

    /// Multi-operand adder with a Dadda reduction tree;
    /// same contract as `multi_operand_add_wallace`.
    pub fn multi_operand_add_dadda<const N: usize, const K: usize, const R: usize>(
        ops: [Bits<N>; K],
        cin: bool,
    ) -> (Bits<R>, bool) {
        let (sum, carry) = csa_reduce_dadda::<N, K, R>(ops);
        prefix_add_kogge_stone(sum, carry, cin)
    }

    /// Leaf generate/propagate arrays plus the xor-propagate
    /// copy kept for the final sum bits.
    fn prefix_init<const N: usize>(a: Bits<N>, b: Bits<N>) -> ([bool; N], [bool; N], [bool; N]) {
        let mut g = [false; N];
        let mut p = [false; N];
        let mut i = 0usize;
        while i < N {
            g[i] = a.get(i) & b.get(i);
            p[i] = a.get(i) ^ b.get(i);
            i += 1;
        }
        (g, p, p)
    }

    /// Prefix combine: group `(g, p)` of the high segment
    /// composed over the low segment `(g_lo, p_lo)`.
    fn prefix_combine(g: bool, p: bool, g_lo: bool, p_lo: bool) -> (bool, bool) {
        (g | (p & g_lo), p & p_lo)
    }

    /// Final sum/carry-out from completed prefix arrays:
    /// carry into bit `i` is the group generate/propagate
    /// of bits `i-1..=0` applied to `cin`.
    fn prefix_finish<const N: usize>(
        g: [bool; N],
        p: [bool; N],
        px: [bool; N],
        cin: bool,
    ) -> (Bits<N>, bool) {
        let mut sum = Bits::<N>::ZERO;
        let mut i = 0usize;
        while i < N {
            let carry_in = if i == 0 {
                cin
            } else {
                g[i - 1] | (p[i - 1] & cin)
            };
            sum.set(i, px[i] ^ carry_in);
            i += 1;
        }
        let cout = g[N - 1] | (p[N - 1] & cin);
        (sum, cout)
    }

    /// Kogge-Stone prefix adder: `a + b + cin -> (sum,
    /// cout)`. Every stage doubles the span and combines
    /// every position with the group `span` below it —
    /// minimal depth, maximal wiring/fanout.
    pub fn prefix_add_kogge_stone<const N: usize>(
        a: Bits<N>,
        b: Bits<N>,
        cin: bool,
    ) -> (Bits<N>, bool) {
        let (mut g, mut p, px) = prefix_init(a, b);
        let mut span = 1usize;
        while span < N {
            let prev_g = g;
            let prev_p = p;
            let mut i = span;
            while i < N {
                let (gi, pi) =
                    prefix_combine(prev_g[i], prev_p[i], prev_g[i - span], prev_p[i - span]);
                g[i] = gi;
                p[i] = pi;
                i += 1;
            }
            span *= 2;
        }
        prefix_finish(g, p, px, cin)
    }

    /// Sklansky prefix adder: `a + b + cin -> (sum, cout)`.
    /// Each stage broadcasts the group at each block's
    /// midpoint to the block's upper half — Kogge-Stone
    /// depth with roughly half the cells, at high fanout
    /// on the broadcast groups.
    pub fn prefix_add_sklansky<const N: usize>(
        a: Bits<N>,
        b: Bits<N>,
        cin: bool,
    ) -> (Bits<N>, bool) {
        let (mut g, mut p, px) = prefix_init(a, b);
        let mut span = 1usize;
        while span < N {
            let prev_g = g;
            let prev_p = p;
            let block = 2 * span;
            let mut base = 0usize;
            while base < N {
                let mid = base + span - 1;
                if mid < N {
                    let mut i = base + span;
                    while i < N && i < base + block {
                        let (gi, pi) =
                            prefix_combine(prev_g[i], prev_p[i], prev_g[mid], prev_p[mid]);
                        g[i] = gi;
                        p[i] = pi;
                        i += 1;
                    }
                }
                base += block;
            }
            span *= 2;
        }
        prefix_finish(g, p, px, cin)
    }

    /// Brent-Kung prefix adder: `a + b + cin -> (sum,
    /// cout)`. Up-sweep builds group generate/propagate at
    /// block ends (positions `2*span - 1`), down-sweep
    /// fills the remaining positions — minimal cell count,
    /// roughly twice Kogge-Stone depth. Binary form of the
    /// network family Zaozi's `BrentKungAdder` generates
    /// with a radix parameter.
    pub fn prefix_add_brent_kung<const N: usize>(
        a: Bits<N>,
        b: Bits<N>,
        cin: bool,
    ) -> (Bits<N>, bool) {
        let (mut g, mut p, px) = prefix_init(a, b);
        // Up-sweep.
        let mut span = 1usize;
        while span < N {
            let prev_g = g;
            let prev_p = p;
            let mut i = 2 * span - 1;
            while i < N {
                let (gi, pi) =
                    prefix_combine(prev_g[i], prev_p[i], prev_g[i - span], prev_p[i - span]);
                g[i] = gi;
                p[i] = pi;
                i += 2 * span;
            }
            span *= 2;
        }
        // Down-sweep: span is the first power of two >= N;
        // the largest up-sweep span was span / 2, so filling
        // starts at span / 4.
        span >>= 2;
        while span >= 1 {
            let prev_g = g;
            let prev_p = p;
            let mut i = 3 * span - 1;
            while i < N {
                let (gi, pi) =
                    prefix_combine(prev_g[i], prev_p[i], prev_g[i - span], prev_p[i - span]);
                g[i] = gi;
                p[i] = pi;
                i += 2 * span;
            }
            if span == 1 {
                break;
            }
            span >>= 1;
        }
        prefix_finish(g, p, px, cin)
    }

    /// Han-Carlson prefix adder: `a + b + cin -> (sum,
    /// cout)`. One Brent-Kung-style pairing stage on odd
    /// positions, a Kogge-Stone network over the odd
    /// positions only, then a final stage filling the even
    /// positions — Kogge-Stone depth plus one stage, with
    /// about half its cells and bounded fanout.
    pub fn prefix_add_han_carlson<const N: usize>(
        a: Bits<N>,
        b: Bits<N>,
        cin: bool,
    ) -> (Bits<N>, bool) {
        let (mut g, mut p, px) = prefix_init(a, b);
        // Pairing stage: odd positions absorb the bit below.
        {
            let prev_g = g;
            let prev_p = p;
            let mut i = 1usize;
            while i < N {
                let (gi, pi) = prefix_combine(prev_g[i], prev_p[i], prev_g[i - 1], prev_p[i - 1]);
                g[i] = gi;
                p[i] = pi;
                i += 2;
            }
        }
        // Kogge-Stone over odd positions, spans 2, 4, 8, ...
        let mut span = 2usize;
        while span < N {
            let prev_g = g;
            let prev_p = p;
            let mut i = 1usize;
            while i < N {
                if i >= span {
                    let (gi, pi) =
                        prefix_combine(prev_g[i], prev_p[i], prev_g[i - span], prev_p[i - span]);
                    g[i] = gi;
                    p[i] = pi;
                }
                i += 2;
            }
            span *= 2;
        }
        // Fill stage: even positions above bit 0 absorb the
        // completed odd group below them.
        {
            let prev_g = g;
            let prev_p = p;
            let mut i = 2usize;
            while i < N {
                let (gi, pi) = prefix_combine(prev_g[i], prev_p[i], prev_g[i - 1], prev_p[i - 1]);
                g[i] = gi;
                p[i] = pi;
                i += 2;
            }
        }
        prefix_finish(g, p, px, cin)
    }
}
