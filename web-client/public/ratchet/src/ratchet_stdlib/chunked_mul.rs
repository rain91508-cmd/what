//! Chunked partial-product multiply: pure helpers that split
//! both operands into `C`-bit chunks, form every chunk-pair
//! partial product, and reduce them with a balanced
//! (binary-counter) adder tree, in full-width and exact
//! truncated (`keep_from`) forms; plus a digit-serial
//! multiplier component that retires a const-generic number
//! of chunk partials per cycle.
//!
//! # Attribution / license
//!
//! Clean-room authored implementation. The *shapes* are the
//! ones censused from SpinalHDL (`SIntMath.mul` chunked
//! signed multiply with a `keepFrom` truncation point, and
//! the `MulExtension` 16x16-partials idea for wide
//! multiplies): split into fixed-width chunks so a wide
//! multiply maps onto narrow multiplier blocks, and drop
//! the low product bits below a keep-from point when the
//! consumer (fixed-point datapaths) does not need them.
//! SpinalHDL core is LGPL; no Spinal code was read for this
//! file beyond the census shape notes, and nothing here is
//! a translation of it. The decomposition, the exact
//! truncation construction, and the digit-serial component
//! are authored for this library.
//!
//! SPDX-License-Identifier: MIT OR Apache-2.0
//!
//! # Chunk decomposition
//!
//! Operand `a` (`NA` bits) is split into `ceil(NA / C)`
//! chunks of `C` bits (the top chunk may be narrower);
//! likewise `b` (`NB` bits). Every chunk is an unsigned
//! value except, in the signed forms, each operand's top
//! chunk, which carries the operand's sign: e.g. a signed
//! `a` equals `sum_{i < top} a_i * 2^(i*C) + a_top *
//! 2^(top*C)` with `a_top` read as a signed
//! `NA - top*C`-bit value. The product is the sum over all
//! chunk pairs of `a_i * b_j * 2^((i+j)*C)`, so each
//! partial is a `C x C` multiply (narrower at the edges)
//! regardless of operand width: `C = 16` is the
//! 16x16-partials configuration for 32/64-bit operands.
//! Partials are reduced by binary-counter insertion (each
//! partial merges into a level array exactly like a binary
//! increment), so every partial passes through at most
//! `ceil(log2(partials)) + 1` adders and the final pairwise
//! sum adds at most 5 more levels: adder depth is
//! logarithmic in the partial count, not linear. At most
//! 65,536 partials are supported (asserted; that is
//! `C = 1` at 256x256, far past any sane chunking).
//!
//! # Forms
//!
//! - `mul_chunked_u` / `mul_chunked_s` / `mul_chunked_su`:
//!   full product in `R` bits (`R >= NA + NB`, asserted;
//!   the `R` scratch-width parameter follows the
//!   `bitmanip::clmul` / `saturating::sat_mul_*`
//!   precedent). `_s` is signed x signed, `_su` is
//!   signed `a` x unsigned `b` (the `MULHSU` shape).
//! - `mul_chunked_trunc_u` / `_s` / `_su`: exact truncated
//!   product keeping bits `[NA + NB - 1 : K]` of the full
//!   product, returned in `R >= NA + NB - K` bits
//!   (sign-extended for the signed forms, zero-extended
//!   for `_u`), where `K` is the keep-from point
//!   (`1 <= K < NA + NB`, asserted; use the full form for
//!   `K = 0`). `W >= max(NA + NB, R)` is the scratch width
//!   for straddling partials. Exactness is the contract:
//!   the result is bit-identical to slicing the full
//!   product, including the carry out of the dropped low
//!   bits. The construction keeps that carry honest
//!   without a full-width low reduction: a nonnegative
//!   partial lying entirely below `K` feeds only a `K`-bit
//!   remainder accumulator (its low-`K` residue, computed
//!   in `K` bits; a negative one also feeds its `-1` floor
//!   term to the main sum), a partial at or above `K` feeds
//!   only the `R`-bit main reduction, and a straddling
//!   partial feeds both (its floor-shifted main part and
//!   its residue). The remainder accumulator's carry count
//!   is added into the main sum at the end, which is
//!   exactly `floor(sum of residues / 2^K)`. What
//!   truncation saves here is main-reduction width (`R` instead of
//!   `NA + NB`) and the high bits of low partials; what it
//!   cannot save, if exactness is required, is the low
//!   carry itself.
//!
//! # Digit-serial component: `DigitSerialMulCL`
//!
//! `DigitSerialMulCL<NA, NB, C, CPC, R, IDW>` retires
//! `CPC` chunk partials per cycle (row-major over chunk
//! pairs), accumulating into an `R`-bit register
//! (`R >= NA + NB`). Interface follows the `m_unit`
//! pending idiom (`MultiplierCL` / `SerDivCL`):
//!
//! - `issue(ChunkedMulReq { sign_a, sign_b, a, b, id })`
//!   is ready exactly when idle. The accept cycle's commit
//!   already retires the first `CPC` partials, so latency
//!   to `out_valid()` is exactly
//!   `ceil(ceil(NA/C) * ceil(NB/C) / CPC)` cycles after
//!   the accept cycle (`chunked_mul_latency` computes it;
//!   minimum 1, when one cycle covers every partial —
//!   the throughput-1 `MultiplierCL` shape at
//!   `CPC >= partials`, except that the result is then
//!   held until taken rather than presented for one
//!   cycle). Latency is data-independent: sign flags and
//!   operand values do not change it.
//! - `out_valid()` / `result()` / `id_out()` present the
//!   full `R`-bit product and id, held stable under
//!   backpressure until `take_result()` (ready exactly
//!   when `out_valid()`). Taking returns the unit to idle
//!   the next cycle, so minimum issue-to-issue spacing is
//!   latency + 1, as with `SerDivCL`. `issue` while busy
//!   or while a result is held is not ready and has no
//!   effect; there is no flush.
//! - `in_ready()` is exactly the idle state.
//!
//! Reset is construction defaults / `Sim::tick_reset`
//! (idle, accumulator and id zero).
//!
//! # Equivalence judge
//!
//! - Exhaustive `i128`/`u128` goldens at small widths
//!   (every operand pair at 4x4 and 6x6 across chunk
//!   widths including non-divisors and `C` wider than the
//!   operand, every pair at 8x8 for representative
//!   configurations; full and every keep-from point),
//!   truncation checked both against the golden slice and
//!   against the full form's slice, deterministic
//!   randomized goldens at 32/64 (including asymmetric
//!   64x32 / 32x64 and non-divisor chunk widths), and
//!   component cycle tests for exact latency,
//!   backpressure hold, busy/held issue rejection, and
//!   sched-seed invariance (see `tests/chunked_mul.rs`).
//! - Formal SAT of an authored SystemVerilog twin of the
//!   chunked algorithm (full unsigned, full signed with a
//!   non-divisor chunk width, signed truncated, and
//!   signed x unsigned truncated) against behavioral
//!   `*` / slice semantics at small widths, yosys `sat
//!   -prove-asserts` (see `tests/chunked_mul_formal/`).
//!
//! Result at landing: tests pass in debug and release,
//! formal proofs pass, driver clean.

use ratchet::{cl_component, cl_impl, Bits, ClTrace, Pending};

/// One digit-serial multiplier issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct ChunkedMulReq<const NA: usize, const NB: usize, const IDW: usize> {
    /// Treat `a` as signed (its top chunk carries the sign).
    pub sign_a: bool,
    /// Treat `b` as signed (its top chunk carries the sign).
    pub sign_b: bool,
    pub a: Bits<NA>,
    pub b: Bits<NB>,
    pub id: Bits<IDW>,
}

/// Digit-serial multiplier FSM state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub enum ChunkedMulState {
    Idle,
    Busy,
    Done,
}

/// Number of chunk-pair partials for `na` x `nb` operands
/// split into `c`-bit chunks: `ceil(na/c) * ceil(nb/c)`.
pub const fn chunked_mul_partials(na: usize, nb: usize, c: usize) -> u32 {
    (((na + c - 1) / c) * ((nb + c - 1) / c)) as u32
}

/// Exact `DigitSerialMulCL` latency in cycles from the
/// accept cycle to the first `out_valid()` cycle:
/// `ceil(partials / cpc)`, minimum 1.
pub const fn chunked_mul_latency(na: usize, nb: usize, c: usize, cpc: usize) -> u32 {
    let partials = chunked_mul_partials(na, nb, c);
    (partials + cpc as u32 - 1) / cpc as u32
}

pub use pure::{
    mul_chunked_s, mul_chunked_su, mul_chunked_trunc_s, mul_chunked_trunc_su, mul_chunked_trunc_u,
    mul_chunked_u, partial_batch_sum, partial_contrib,
};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Binary-counter levels: 17 levels hold up to 2^16
    /// inserted partials.
    const LEVELS: usize = 17;

    fn chunk_count<const N: usize, const C: usize>() -> usize {
        (N + C - 1) / C
    }

    fn chunk_width<const N: usize, const C: usize>(i: usize) -> usize {
        if i + 1 < chunk_count::<N, C>() {
            C
        } else {
            N - i * C
        }
    }

    fn chunk_is_zero<const N: usize, const C: usize>(x: Bits<N>, i: usize) -> bool {
        let wi = chunk_width::<N, C>(i);
        let mut zero = true;
        let mut t = 0usize;
        while t < wi {
            if x.get(i * C + t) {
                zero = false;
            }
            t += 1;
        }
        zero
    }

    /// Chunk `i` of `x` as a `W`-bit value: unsigned, except
    /// the top chunk of a signed operand, which is
    /// sign-extended from its actual width. Truncates modulo
    /// `2^W` when `W` is narrower than the chunk.
    fn chunk_value<const N: usize, const C: usize, const W: usize>(
        signed: bool,
        x: Bits<N>,
        i: usize,
    ) -> Bits<W> {
        let wi = chunk_width::<N, C>(i);
        let neg = signed && i + 1 == chunk_count::<N, C>() && x.get(N - 1);
        let mut result = Bits::<W>::ZERO;
        let mut t = 0usize;
        while t < wi && t < W {
            if x.get(i * C + t) {
                result.set(t, true);
            }
            t += 1;
        }
        if neg {
            let mut t = wi;
            while t < W {
                result.set(t, true);
                t += 1;
            }
        }
        result
    }

    /// Insert one partial into the binary-counter levels:
    /// merge upward while the target level is occupied,
    /// exactly like a binary increment. Each inserted value
    /// is merged at most `LEVELS` times, so reduction depth
    /// is logarithmic in the partial count.
    fn insert_level<const R: usize>(
        levels_in: [Bits<R>; LEVELS],
        occupied_in: [bool; LEVELS],
        value: Bits<R>,
    ) -> ([Bits<R>; LEVELS], [bool; LEVELS]) {
        let mut levels = levels_in;
        let mut occupied = occupied_in;
        let mut carry = value;
        let mut active = true;
        let mut level = 0usize;
        while level < LEVELS {
            if active {
                if occupied[level] {
                    carry = carry + levels[level];
                    levels[level] = Bits::<R>::ZERO;
                    occupied[level] = false;
                } else {
                    levels[level] = carry;
                    occupied[level] = true;
                    active = false;
                }
            }
            level += 1;
        }
        (levels, occupied)
    }

    /// Pairwise (balanced) sum of the level array; empty
    /// levels hold zero and contribute nothing.
    fn pairwise_sum<const R: usize>(levels: [Bits<R>; LEVELS]) -> Bits<R> {
        let mut acc = levels;
        let mut stride = 1usize;
        while stride < LEVELS {
            let mut i = 0usize;
            while i + stride < LEVELS {
                acc[i] = acc[i] + acc[i + stride];
                i += 2 * stride;
            }
            stride *= 2;
        }
        acc[0]
    }

    /// One chunk-pair partial contribution to the full
    /// product: `a_i * b_j * 2^((i+j)*C)` in `R` bits,
    /// where chunk `i` of `a` is signed iff `sign_a` and
    /// `i` is `a`'s top chunk, likewise `b`. Exact modulo
    /// `2^R`; with `R >= NA + NB` the sum of all
    /// contributions is the exact full product.
    pub fn partial_contrib<const NA: usize, const NB: usize, const C: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<NA>,
        b: Bits<NB>,
        i: usize,
        j: usize,
    ) -> Bits<R> {
        assert!(C >= 1);
        let va = chunk_value::<NA, C, R>(sign_a, a, i);
        let vb = chunk_value::<NB, C, R>(sign_b, b, j);
        (va * vb) << ((i + j) * C)
    }

    /// Sum of the partial contributions with row-major
    /// indices in `[start, start + count)` (clamped to the
    /// partial count), reduced with the balanced
    /// binary-counter tree. This is one digit-serial cycle's
    /// work when `count` is the chunks-per-cycle rate.
    pub fn partial_batch_sum<const NA: usize, const NB: usize, const C: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<NA>,
        b: Bits<NB>,
        start: u32,
        count: u32,
    ) -> Bits<R> {
        assert!(C >= 1);
        assert!(count <= 65536);
        let ncb = chunk_count::<NB, C>();
        let total = (chunk_count::<NA, C>() * ncb) as u32;
        let mut levels = [Bits::<R>::ZERO; LEVELS];
        let mut occupied = [false; LEVELS];
        let mut k = 0u32;
        while k < count {
            let idx = start + k;
            if idx < total {
                let i = (idx as usize) / ncb;
                let j = (idx as usize) % ncb;
                let part = partial_contrib::<NA, NB, C, R>(sign_a, sign_b, a, b, i, j);
                (levels, occupied) = insert_level(levels, occupied, part);
            }
            k += 1;
        }
        pairwise_sum(levels)
    }

    fn mul_full<const NA: usize, const NB: usize, const C: usize, const R: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<NA>,
        b: Bits<NB>,
    ) -> Bits<R> {
        assert!(C >= 1);
        assert!(R >= NA + NB);
        let total = chunk_count::<NA, C>() * chunk_count::<NB, C>();
        assert!(total <= 65536);
        partial_batch_sum::<NA, NB, C, R>(sign_a, sign_b, a, b, 0, total as u32)
    }

    /// Full unsigned chunked product in `R >= NA + NB` bits.
    pub fn mul_chunked_u<const NA: usize, const NB: usize, const C: usize, const R: usize>(
        a: Bits<NA>,
        b: Bits<NB>,
    ) -> Bits<R> {
        mul_full::<NA, NB, C, R>(false, false, a, b)
    }

    /// Full signed x signed chunked product in
    /// `R >= NA + NB` bits (two's complement; the result is
    /// the exact product, sign-extended past `NA + NB`).
    pub fn mul_chunked_s<const NA: usize, const NB: usize, const C: usize, const R: usize>(
        a: Bits<NA>,
        b: Bits<NB>,
    ) -> Bits<R> {
        mul_full::<NA, NB, C, R>(true, true, a, b)
    }

    /// Full signed `a` x unsigned `b` chunked product in
    /// `R >= NA + NB` bits (the `MULHSU` shape).
    pub fn mul_chunked_su<const NA: usize, const NB: usize, const C: usize, const R: usize>(
        a: Bits<NA>,
        b: Bits<NB>,
    ) -> Bits<R> {
        mul_full::<NA, NB, C, R>(true, false, a, b)
    }

    fn mul_trunc<
        const NA: usize,
        const NB: usize,
        const C: usize,
        const K: usize,
        const R: usize,
        const W: usize,
    >(
        sign_a: bool,
        sign_b: bool,
        a: Bits<NA>,
        b: Bits<NB>,
    ) -> Bits<R> {
        assert!(C >= 1);
        assert!(K >= 1 && K < NA + NB);
        assert!(R >= NA + NB - K);
        assert!(W >= NA + NB && W >= R);
        let nca = chunk_count::<NA, C>();
        let ncb = chunk_count::<NB, C>();
        assert!(nca * ncb <= 65536);
        let mut levels = [Bits::<R>::ZERO; LEVELS];
        let mut occupied = [false; LEVELS];
        // Residue accumulator: sum of the dropped low-K
        // residues modulo 2^K, with the carry count that
        // must be added back into the main sum.
        let mut rem_acc = Bits::<K>::ZERO;
        let mut rem_carry = 0u32;
        let mut i = 0usize;
        while i < nca {
            let mut j = 0usize;
            while j < ncb {
                let s = (i + j) * C;
                // Residue path, computed entirely in K bits:
                // ((a_i * b_j) << s) mod 2^K.
                let va_k = chunk_value::<NA, C, K>(sign_a, a, i);
                let vb_k = chunk_value::<NB, C, K>(sign_b, b, j);
                let rem = (va_k * vb_k) << s;
                let new_rem = rem_acc + rem;
                if new_rem < rem_acc {
                    rem_carry += 1;
                }
                rem_acc = new_rem;
                // Main path, for partials reaching bit K and
                // for negative partials below K (whose floor
                // term is -1, not 0): floor((a_i * b_j *
                // 2^s) / 2^K). A partial is negative iff
                // exactly one chunk is a negative signed top
                // chunk.
                let neg_a = sign_a && i + 1 == nca && a.get(NA - 1);
                let neg_b = sign_b && j + 1 == ncb && b.get(NB - 1);
                // A zero chunk makes the partial zero, not
                // negative, whatever the other chunk's sign.
                let neg = neg_a != neg_b
                    && !chunk_is_zero::<NA, C>(a, i)
                    && !chunk_is_zero::<NB, C>(b, j);
                if s + chunk_width::<NA, C>(i) + chunk_width::<NB, C>(j) > K || neg {
                    let va = chunk_value::<NA, C, W>(sign_a, a, i);
                    let vb = chunk_value::<NB, C, W>(sign_b, b, j);
                    let shifted = (va * vb) << s;
                    let mut q = shifted >> K;
                    if neg {
                        q = q | (Bits::<W>::ONES << (W - K));
                    }
                    (levels, occupied) = insert_level(levels, occupied, q.slice::<R>(0));
                }
                j += 1;
            }
            i += 1;
        }
        pairwise_sum(levels) + Bits::<R>::from_u64(rem_carry as u64)
    }

    /// Exact truncated unsigned chunked product: bits
    /// `[NA + NB - 1 : K]` of the full product in
    /// `R >= NA + NB - K` bits (zero-extended past the
    /// slice). `W >= max(NA + NB, R)` is scratch width.
    pub fn mul_chunked_trunc_u<
        const NA: usize,
        const NB: usize,
        const C: usize,
        const K: usize,
        const R: usize,
        const W: usize,
    >(
        a: Bits<NA>,
        b: Bits<NB>,
    ) -> Bits<R> {
        mul_trunc::<NA, NB, C, K, R, W>(false, false, a, b)
    }

    /// Exact truncated signed x signed chunked product:
    /// bits `[NA + NB - 1 : K]` of the full product in
    /// `R >= NA + NB - K` bits (sign-extended past the
    /// slice). `W >= max(NA + NB, R)` is scratch width.
    pub fn mul_chunked_trunc_s<
        const NA: usize,
        const NB: usize,
        const C: usize,
        const K: usize,
        const R: usize,
        const W: usize,
    >(
        a: Bits<NA>,
        b: Bits<NB>,
    ) -> Bits<R> {
        mul_trunc::<NA, NB, C, K, R, W>(true, true, a, b)
    }

    /// Exact truncated signed `a` x unsigned `b` chunked
    /// product: bits `[NA + NB - 1 : K]` of the full
    /// product in `R >= NA + NB - K` bits (sign-extended
    /// past the slice). `W >= max(NA + NB, R)` is scratch
    /// width.
    pub fn mul_chunked_trunc_su<
        const NA: usize,
        const NB: usize,
        const C: usize,
        const K: usize,
        const R: usize,
        const W: usize,
    >(
        a: Bits<NA>,
        b: Bits<NB>,
    ) -> Bits<R> {
        mul_trunc::<NA, NB, C, K, R, W>(true, false, a, b)
    }
}

/// Digit-serial chunked multiplier: retires `CPC` chunk
/// partials per cycle into an `R`-bit accumulator. See
/// module docs for the exact latency / handshake contract.
#[cl_component(synth)]
pub struct DigitSerialMulCL<
    const NA: usize,
    const NB: usize,
    const C: usize,
    const CPC: usize,
    const R: usize,
    const IDW: usize,
> {
    #[state(default = ChunkedMulState::Idle)]
    pub state: ChunkedMulState,
    #[state(default = Bits::<NA>::ZERO)]
    pub a_q: Bits<NA>,
    #[state(default = Bits::<NB>::ZERO)]
    pub b_q: Bits<NB>,
    #[state(default = false)]
    pub sign_a_q: bool,
    #[state(default = false)]
    pub sign_b_q: bool,
    #[state(default = Bits::<R>::ZERO)]
    pub acc_q: Bits<R>,
    #[state(default = 0)]
    pub idx_q: u32,
    #[state(default = Bits::<IDW>::ZERO)]
    pub id_q: Bits<IDW>,
    #[pending(vis = bypass)]
    pub req: Pending<ChunkedMulReq<NA, NB, IDW>>,
    #[pending(vis = bypass)]
    pub take_req: Pending<()>,
}

impl<
        const NA: usize,
        const NB: usize,
        const C: usize,
        const CPC: usize,
        const R: usize,
        const IDW: usize,
    > DigitSerialMulCL<NA, NB, C, CPC, R, IDW>
{
    pub fn construct() -> Self {
        assert!(C >= 1, "DigitSerialMulCL: C must be >= 1");
        assert!(CPC >= 1, "DigitSerialMulCL: CPC must be >= 1");
        assert!(R >= NA + NB, "DigitSerialMulCL: R must be >= NA + NB");
        assert!(IDW >= 1, "DigitSerialMulCL: IDW must be >= 1");
        assert!(
            chunked_mul_partials(NA, NB, C) <= 65536,
            "DigitSerialMulCL: at most 65536 partials"
        );
        Self::cl_new()
    }
}

#[cl_impl]
impl<
        const NA: usize,
        const NB: usize,
        const C: usize,
        const CPC: usize,
        const R: usize,
        const IDW: usize,
    > DigitSerialMulCL<NA, NB, C, CPC, R, IDW>
{
    /// Present a multiply; ready exactly when idle. The
    /// accept cycle retires the first `CPC` partials.
    #[callee(rdy = self.state == ChunkedMulState::Idle, vis = bypass)]
    pub fn issue(&mut self, req: ChunkedMulReq<NA, NB, IDW>) {
        self.req.set(req);
    }

    /// Take the held result; ready exactly when
    /// `out_valid()`. The unit returns to idle next cycle.
    #[callee(rdy = self.state == ChunkedMulState::Done, vis = bypass)]
    pub fn take_result(&mut self) {
        self.take_req.set(());
    }

    /// Issue readiness: exactly the idle state.
    #[callee]
    pub fn in_ready(&self) -> bool {
        self.state == ChunkedMulState::Idle
    }

    /// Result valid (held until taken).
    #[callee]
    pub fn out_valid(&self) -> bool {
        self.state == ChunkedMulState::Done
    }

    /// Full `R`-bit product. Meaningful when `out_valid()`;
    /// held stable until taken.
    #[callee]
    pub fn result(&self) -> Bits<R> {
        self.acc_q
    }

    /// Id of the held result.
    #[callee]
    pub fn id_out(&self) -> Bits<IDW> {
        self.id_q
    }

    /// One FSM cycle. In `Idle`, an accepted issue loads
    /// the operands and retires the first `CPC` partials
    /// in the same commit; in `Busy`, each commit retires
    /// the next `CPC`; in `Done`, a take returns to `Idle`.
    #[commit]
    pub fn up_fsm(&mut self) {
        let total = (((NA + C - 1) / C) * ((NB + C - 1) / C)) as u32;
        match self.state {
            ChunkedMulState::Idle => {
                if let Some(req) = self.req.try_consume() {
                    self.a_q = req.a;
                    self.b_q = req.b;
                    self.sign_a_q = req.sign_a;
                    self.sign_b_q = req.sign_b;
                    self.id_q = req.id;
                    self.acc_q = pure::partial_batch_sum::<NA, NB, C, R>(
                        req.sign_a, req.sign_b, req.a, req.b, 0, CPC as u32,
                    );
                    self.idx_q = CPC as u32;
                    self.state = if CPC as u32 >= total {
                        ChunkedMulState::Done
                    } else {
                        ChunkedMulState::Busy
                    };
                }
            }
            ChunkedMulState::Busy => {
                let batch = pure::partial_batch_sum::<NA, NB, C, R>(
                    self.sign_a_q,
                    self.sign_b_q,
                    self.a_q,
                    self.b_q,
                    self.idx_q,
                    CPC as u32,
                );
                self.acc_q = self.acc_q + batch;
                self.idx_q = self.idx_q + CPC as u32;
                if self.idx_q >= total {
                    self.state = ChunkedMulState::Done;
                }
            }
            ChunkedMulState::Done => {
                if self.take_req.try_consume().is_some() {
                    self.state = ChunkedMulState::Idle;
                }
            }
        }
    }
}
