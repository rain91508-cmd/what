//! CVA6 integer M unit (library translation tranche 13, stream B):
//! pipelined multiplier (`multiplier.sv`, including Zbc CLMUL),
//! serial divider (`serdiv.sv`), and the word-operation operand
//! preparation / result sign-extension of the `mult.sv` wrapper,
//! translated to Ratchet CL. Census item 5 (flagship integer M
//! unit); the CVA6 pair was chosen over rocket `MulDiv` because
//! the pipelined throughput-1 multiplier and CLMUL are
//! library-shaped and the serdiv judge is formal (judgment call,
//! recorded here per the census recommendation).
//!
//! # Attribution / licensing (file level; not blanket MIT-OR-Apache)
//!
//! Translated from CVA6 `core/multiplier.sv` (Florian Zaruba) and
//! `core/serdiv.sv` (Michael Schaffner, Andreas Traber), revision
//! `bc70d82`, plus the DIVW/REMW operand/result preparation of
//! `core/mult.sv` (that file carries no license header of its
//! own; the repository `LICENSE` applies).
//! Copyright 2018 ETH Zurich and University of Bologna.
//! SPDX-License-Identifier: SHL-0.51. The Solderpad Hardware
//! License 0.51 permits the licensee, at its option, to treat
//! the work as licensed under the Apache License Version 2.0;
//! that election is made for this file. No MIT grant is claimed.
//!
//! # Multiplier: `MultiplierCL<XLEN, IDW>`
//!
//! `XLEN` is 32 or 64 (`CVA6Cfg.XLEN`; `IS_XLEN64 = XLEN == 64`),
//! `IDW` is `TRANS_ID_BITS`. `RVB` is taken as on (CLMUL always
//! implemented; with `RVB` off upstream ties the clmul registers
//! to zero). One pipeline register, exactly as upstream:
//!
//! - `issue(MulReq { op, a, b, id })` is `mult_valid_i` with
//!   `operation_i` / `operand_a_i` / `operand_b_i` / `trans_id_i`
//!   in the issue cycle. It is always ready (throughput 1, no
//!   backpressure, as upstream has no ready output); a second
//!   `issue` in the same cycle is not ready, mirroring one wire
//!   value per cycle. The request rides a `vis = bypass` pending
//!   slot into the single `#[commit]` block, which is the
//!   pipeline register load.
//! - Latency exactly 1 cycle: `valid()` (`mult_valid_o`),
//!   `result()` (`result_o`) and `trans_id()`
//!   (`mult_trans_id_o`) present the issued operation in the
//!   cycle after `issue`, for exactly that one cycle (a new
//!   issue in that cycle replaces it the next). Queries read
//!   registered state, so a query in the issue cycle returns the
//!   previous operation's outputs, as the RTL registers do.
//! - Ops: `Mul`, `Mulh`, `Mulhsu`, `Mulhu`, `Mulw`, `Clmul`,
//!   `Clmulh`, `Clmulr`. The product register holds the full
//!   2*XLEN product of the sign-selected operands
//!   (`sign_a`/`sign_b` mux exactly as upstream: both signed for
//!   `Mulh`, only `a` for `Mulhsu`, neither otherwise, including
//!   `Mulw`); the result mux selects high half / low half /
//!   sign-extended low 32 bits (`Mulw`, identity at XLEN=32) /
//!   clmul registers, as upstream `p_selmux`.
//! - Contract difference, confined to don't-care cycles: on a
//!   cycle with no `issue`, upstream still loads its registers
//!   from whatever the input wires carry (only `mult_valid_q`
//!   falls); here the datapath registers hold. `result()` /
//!   `trans_id()` therefore differ from `result_o` /
//!   `mult_trans_id_o` in cycles where `valid()` is false, where
//!   upstream's outputs are likewise meaningless. Class: **E**
//!   on the valid-qualified contract (acceptance, latency,
//!   valid, result, id exact).
//!
//! # CLMUL pure helpers
//!
//! `pure::{clmul, clmulh, clmulr, clmul_full}` are the Zbc
//! carry-less multiply by definition: `clmul_full` returns the
//! (high, low) XLEN halves of the 2*XLEN carry-less product,
//! `clmul` the low half, `clmulh` the high half, `clmulr` bits
//! `[2*XLEN-2 : XLEN-1]`. Upstream computes these by bit-
//! reversing both operands, running the same XOR-AND array, and
//! reversing back (`clmulr_q`, with `Clmulh = clmulr_q >> 1`);
//! the multiplier stores `clmul_q = clmul(a, b)` and
//! `clmulr_q = clmulr(a, b)`, which the equivalence judge
//! checks against the unmodified reversal datapath. Class: **E**.
//!
//! # Serial divider: `SerDivCL<WIDTH, IDW>`
//!
//! `WIDTH` is 32 or 64 (CVA6 instantiates `WIDTH = XLEN`), `IDW`
//! is `TRANS_ID_BITS`. The FSM (`Idle`/`Divide`/`Finish`), the
//! LZC operand alignment, the compare/subtract iteration, the
//! early-out flags and every register `_d` equation are
//! translated as written, including the `res_q` shift that still
//! happens on a flush cycle in `Divide` (upstream `flush_i`
//! clears `a_reg_en`/`b_reg_en`/`load_en` but not `res_reg_en`;
//! unobservable, replicated anyway) and the free-running
//! `cnt_q` decrement outside `Divide`.
//!
//! - `issue(DivReq { op, a, b, id })` is `in_vld_i` with
//!   `opcode_i`/`op_a_i`/`op_b_i`/`id_i`. Ready exactly when
//!   `Idle` and no `flush()` was already presented this cycle
//!   (see flush below). Ops: `Div`, `Divu`, `Rem`, `Remu` and
//!   the word forms `Divw`, `Divuw`, `Remw`, `Remuw`, which do
//!   the `mult.sv` preparation internally: operands are the low
//!   32 bits sign-extended (signed ops) or zero-extended
//!   (unsigned ops) to `WIDTH`, the division runs the full
//!   `WIDTH` iteration on the extended operands (so word-op
//!   latency is the 64-bit latency of the extended values, not
//!   a 32-bit divider's), and the result is the low 32 bits
//!   sign-extended to `WIDTH` (identity at `WIDTH = 32`).
//! - Latency, exact and data-dependent. Let `div_shift` be the
//!   upstream alignment count (`lzc_b - shift_a` on the
//!   sign-adjusted LZC inputs; `serdiv_latency` computes it).
//!   Early-out — divisor zero, divisor -1 (signed), or
//!   `|divisor| > |dividend|` (`div_res_zero`) — asserts
//!   `out_valid()` 1 cycle after the accept cycle. Otherwise
//!   `out_valid()` first asserts `div_shift + 2` cycles after
//!   the accept cycle (`div_shift + 1` `Divide` cycles, then
//!   `Finish`). Range at WIDTH=64: 1..=65 cycles (65 when
//!   `div_shift = 63`, e.g. `INT_MIN / 1` signed or
//!   `2^63 / 1` unsigned). `result()` (`res_o`) and `id_out()`
//!   (`id_o`) are the combinational output mux over the
//!   registers, valid whenever `out_valid()` is; the result is
//!   held stable until taken.
//! - `take_result()` presents `out_rdy_i = 1` for the cycle;
//!   ready exactly when `out_valid()`. Taking in the first
//!   `out_valid` cycle returns the unit to `Idle` the next
//!   cycle, so the next `issue` can be accepted then (minimum
//!   issue-to-issue spacing = latency + 1). Not taking holds
//!   `out_valid()` asserted (`Finish`, or `Divide` early-out
//!   falling through to `Finish`) with a stable result, as
//!   upstream. Contract difference: upstream `out_rdy_i` may be
//!   high in any cycle and is ignored outside the output
//!   states; here `take_result()` is not ready then — present
//!   it only when `out_valid()`.
//! - `flush()` is `flush_i` for the cycle: the FSM returns to
//!   `Idle` at the cycle edge, an in-flight division is
//!   abandoned (no result is ever presented for it), and an
//!   `issue` in the same cycle does not load. `out_valid()` in
//!   the flush cycle itself is unaffected, as upstream
//!   (`flush_i` does not gate `out_vld_o` combinationally).
//!   Ordering contract: call `flush()` before `issue()` in a
//!   cycle; then `issue` is not ready and must be re-presented.
//!   If `issue` was already accepted earlier in the cycle, the
//!   flush drops it (re-present it next cycle).
//! - RISC-V edge semantics are upstream's algorithm, directed-
//!   tested: division by zero gives quotient all-ones and
//!   remainder = dividend (both signs, word forms included);
//!   signed overflow `INT_MIN / -1` gives `INT_MIN`, remainder
//!   0 (word form `INT_MIN32 / -1` likewise sign-extended).
//! - Ready waveform: upstream `in_rdy_o` with the CVA6 default
//!   `STABLE_HANDSHAKE = 0` falls in the accept cycle itself
//!   (and is high in `Idle` even under `flush_i`, though the
//!   load is suppressed). Here `in_ready()` / `issue` readiness
//!   is exactly `Idle` (and no flush already presented), which
//!   is upstream's `STABLE_HANDSHAKE = 1` waveform. Class: **P**
//!   (pending-slot acceptance; latency, `out_valid`, result and
//!   id exact, ready waveform differs from the CVA6-default
//!   configuration as stated).
//! - One upstream wrapper quirk is not replicated: `mult.sv`
//!   updates `word_op_q` whenever a division op is *presented*
//!   (`mult_valid_i`), even if the divider is busy or flushing,
//!   which would corrupt an in-flight result's sign-extension.
//!   Here a non-accepted presentation has no effect; `word_op`
//!   loads only with an accepted issue. (In CVA6 the issue
//!   stage never presents while `mult_ready_o` is low, so the
//!   quirk is unreachable there.)
//!
//! # What is not translated
//!
//! The `mult.sv` output arbitration (multiplier result takes
//! precedence, divider stalls via `out_rdy_i = !mul_valid`) and
//! its input decode are core integration, not library blocks:
//! compose `MultiplierCL` and `SerDivCL` and arbitrate at the
//! consumer, presenting `take_result()` only in cycles the
//! divider result is consumed. `flush_i` does not flush the
//! multiplier upstream either (it only gates `mul_valid_op` in
//! the wrapper); do not `issue` a flushed multiplier op.
//!
//! Reset is construction defaults / `Sim::tick_reset` (all
//! registers zero, `valid`/`out_valid` low, divider `Idle`); the
//! SV async active-low `rst_ni` has no separate port. The LZC
//! empty count is `WIDTH - 1`, as `cc_lzc` (the `lzc` instance
//! upstream); it only reaches unobservable registers on
//! early-out paths.
//!
//! # Equivalence judge
//!
//! - Formal (original SV vs independent RISC-V golden, yosys
//!   slang frontend + SymbiYosys + Bitwuzla, harness stubs only
//!   for the `config_pkg`/`ariane_pkg` types and the `lzc` leaf;
//!   the `multiplier.sv`/`serdiv.sv` files unmodified):
//!   multiplier at XLEN=32, BMC depth 8 over all ops (every
//!   valid result/id checked against golden M/Zbc semantics;
//!   XLEN < 32 does not elaborate upstream, the `MULW` `[31:0]`
//!   slice), plus k-induction proof restricted to the CLMUL
//!   ops (the bit-reversal datapath vs the Zbc definition,
//!   unbounded); serdiv at WIDTH=8, BMC depth 24 (past maximum
//!   latency), every `out_vld_o` result/id checked against
//!   golden DIV/REM semantics and the exact latency formula
//!   above, under arbitrary `out_rdy_i`/`flush_i`/`in_vld_i`.
//!   Full k-induction over the 32-bit product ops did not close
//!   (solver-bound, not a counterexample); the product datapath
//!   is covered by the BMC, the replay below, and the golden
//!   tests at 32/64.
//! - Stimulus replay against the unmodified original SV under
//!   Verilator: `mult` wrapper at XLEN=64 (2,338 cycles:
//!   back-to-back multiplier issues all ops, divider all ops
//!   incl. word forms, multiplier/divider output collision
//!   stall, flush mid-divide / flush-with-issue / flush in
//!   result cycle), `serdiv` direct at WIDTH=64 (1,735 cycles)
//!   and 32 (1,000 cycles; out-ready stalls, issue-while-busy,
//!   flush variants), `multiplier` direct at XLEN=32 (178
//!   cycles). Directed corners + seeded random throughout;
//!   per-cycle stimulus and expected valid/ready/result/id
//!   embedded in `tests/m_unit.rs` (idle waits run-length
//!   compressed).
//! - Directed + randomized golden-model tests in the same file
//!   (independent i128/u128 M-extension semantics, exact cycle
//!   counting for every latency class, throughput, flush,
//!   backpressure hold, sched-seed invariance).
//!
//! Result at landing: formal proofs pass, replay and
//! golden-model tests pass in debug and release, driver clean.

use ratchet::{cl_component, cl_impl, Bits, ClTrace, Pending};

/// Multiplier operation (`fu_op` subset routed to `multiplier`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub enum MulOp {
    Mul,
    Mulh,
    Mulhsu,
    Mulhu,
    Mulw,
    Clmul,
    Clmulh,
    Clmulr,
}

/// One multiplier issue (`mult_valid_i` cycle).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct MulReq<const XLEN: usize, const IDW: usize> {
    pub op: MulOp,
    pub a: Bits<XLEN>,
    pub b: Bits<XLEN>,
    pub id: Bits<IDW>,
}

/// Divider operation (`fu_op` subset routed to `serdiv`, word
/// forms included; `opcode_i = {rem, signed}` upstream).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub enum DivOp {
    Div,
    Divu,
    Rem,
    Remu,
    Divw,
    Divuw,
    Remw,
    Remuw,
}

/// One divider issue (`in_vld_i` cycle).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct DivReq<const WIDTH: usize, const IDW: usize> {
    pub op: DivOp,
    pub a: Bits<WIDTH>,
    pub b: Bits<WIDTH>,
    pub id: Bits<IDW>,
}

/// Serdiv FSM state (upstream `state_q` encoding order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub enum DivState {
    Idle,
    Divide,
    Finish,
}

pub use pure::{clmul, clmul_full, clmulh, clmulr};

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Carry-less (GF(2)) product of `a` and `b`, returned as
    /// (high, low) `W`-bit halves of the 2*W-bit result.
    /// `W <= 64`. The XOR-AND array upstream computes by
    /// bit-reversal; this is the definition it is checked
    /// against.
    pub fn clmul_full<const W: usize>(a: Bits<W>, b: Bits<W>) -> (Bits<W>, Bits<W>) {
        let mut acc = Bits::<128>::ZERO;
        let a_wide = a.zext::<128>();
        let mut i = 0usize;
        while i < W {
            if b.get(i) {
                acc = acc ^ (a_wide << i);
            }
            i += 1;
        }
        (acc.slice::<W>(W), acc.slice::<W>(0))
    }

    /// Zbc `CLMUL`: low `W` bits of the carry-less product.
    pub fn clmul<const W: usize>(a: Bits<W>, b: Bits<W>) -> Bits<W> {
        let (_hi, lo) = clmul_full(a, b);
        lo
    }

    /// Zbc `CLMULH`: high `W` bits of the carry-less product.
    pub fn clmulh<const W: usize>(a: Bits<W>, b: Bits<W>) -> Bits<W> {
        let (hi, _lo) = clmul_full(a, b);
        hi
    }

    /// Zbc `CLMULR`: bits `[2*W-2 : W-1]` of the carry-less
    /// product (upstream `clmulr_q`; `CLMULH` is this `>> 1`,
    /// the product's top bit being always zero).
    pub fn clmulr<const W: usize>(a: Bits<W>, b: Bits<W>) -> Bits<W> {
        let mut acc = Bits::<128>::ZERO;
        let a_wide = a.zext::<128>();
        let mut i = 0usize;
        while i < W {
            if b.get(i) {
                acc = acc ^ (a_wide << i);
            }
            i += 1;
        }
        acc.slice::<W>(W - 1)
    }

    /// Full 2*W-bit product of the sign-selected operands,
    /// returned as (high, low) `W`-bit halves: operand `a` is
    /// treated as signed iff `sign_a` (upstream extension bit
    /// `{a[W-1] & sign_a, a}`), likewise `b`. `W <= 64`.
    pub fn mul_product<const W: usize>(
        sign_a: bool,
        sign_b: bool,
        a: Bits<W>,
        b: Bits<W>,
    ) -> (Bits<W>, Bits<W>) {
        let a_wide = a.zext::<128>();
        let b_wide = b.zext::<128>();
        let mut acc = a_wide * b_wide;
        // Signed value = unsigned value - 2^W when the sign bit
        // is set and the operand is treated as signed; the
        // both-negative 2^(2W) term vanishes in the low 2W bits.
        if sign_a && a.get(W - 1) {
            acc = acc - (b_wide << W);
        }
        if sign_b && b.get(W - 1) {
            acc = acc - (a_wide << W);
        }
        (acc.slice::<W>(W), acc.slice::<W>(0))
    }

    /// Leading-zero count and empty flag (`lzc` MODE=1): count
    /// is `W - 1` for an all-zero input, as `cc_lzc`.
    pub fn leading_zeros<const W: usize>(x: Bits<W>) -> (u32, bool) {
        let mut i = 0usize;
        while i < W {
            if x.get(W - 1 - i) {
                return (i as u32, false);
            }
            i += 1;
        }
        ((W - 1) as u32, true)
    }
}

/// Exact serdiv latency in cycles from the accept cycle to the
/// first `out_valid()` cycle, for an accepted `op` on operands
/// `a`/`b` as presented to `issue` (word-form preparation
/// included). 1 on early-out (divisor zero / -1, or
/// `|divisor| > |dividend|`), else `div_shift + 2`.
pub fn serdiv_latency<const WIDTH: usize>(op: DivOp, a: Bits<WIDTH>, b: Bits<WIDTH>) -> u32 {
    let (signed, _rem, word) = div_decode(op);
    let (a_in, b_in) = div_prepare::<WIDTH>(signed, word, a, b);
    let a_sign = a_in.get(WIDTH - 1);
    let b_sign = b_in.get(WIDTH - 1);
    let lzc_a_in = if signed && a_sign {
        // {~a[WIDTH-2:0], 1'b1}
        ((!a_in) << 1usize) | Bits::<WIDTH>::from_u64(1)
    } else {
        a_in
    };
    let lzc_b_in = if signed && b_sign { !b_in } else { b_in };
    let (lzc_a, a_empty) = pure::leading_zeros(lzc_a_in);
    let (lzc_b, b_empty) = pure::leading_zeros(lzc_b_in);
    let op_b_zero = b_empty && !b_sign;
    let op_b_neg_one = b_empty && b_sign;
    let shift_a = if a_empty { WIDTH as i32 } else { lzc_a as i32 };
    let div_shift = lzc_b as i32 - shift_a;
    if div_shift < 0 || op_b_zero || op_b_neg_one {
        1
    } else {
        div_shift as u32 + 2
    }
}

/// `opcode_i` decode: (signed, rem, word).
fn div_decode(op: DivOp) -> (bool, bool, bool) {
    match op {
        DivOp::Div => (true, false, false),
        DivOp::Divu => (false, false, false),
        DivOp::Rem => (true, true, false),
        DivOp::Remu => (false, true, false),
        DivOp::Divw => (true, false, true),
        DivOp::Divuw => (false, false, true),
        DivOp::Remw => (true, true, true),
        DivOp::Remuw => (false, true, true),
    }
}

/// `mult.sv` word-operation operand preparation.
fn div_prepare<const WIDTH: usize>(
    signed: bool,
    word: bool,
    a: Bits<WIDTH>,
    b: Bits<WIDTH>,
) -> (Bits<WIDTH>, Bits<WIDTH>) {
    if word {
        if signed {
            (
                a.slice::<32>(0).sext::<WIDTH>(),
                b.slice::<32>(0).sext::<WIDTH>(),
            )
        } else {
            (
                a.slice::<32>(0).zext::<WIDTH>(),
                b.slice::<32>(0).zext::<WIDTH>(),
            )
        }
    } else {
        (a, b)
    }
}

// ============================ multiplier ============================

/// CVA6 `multiplier`: one pipeline register, throughput 1,
/// latency 1. See module docs for the exact contract.
#[cl_component(synth)]
pub struct MultiplierCL<const XLEN: usize, const IDW: usize> {
    #[state(default = false)]
    pub valid_q: bool,
    #[state(default = MulOp::Mul)]
    pub op_q: MulOp,
    #[state(default = Bits::<IDW>::ZERO)]
    pub id_q: Bits<IDW>,
    #[state(default = Bits::<XLEN>::ZERO)]
    pub prod_hi_q: Bits<XLEN>,
    #[state(default = Bits::<XLEN>::ZERO)]
    pub prod_lo_q: Bits<XLEN>,
    #[state(default = Bits::<XLEN>::ZERO)]
    pub clmul_q: Bits<XLEN>,
    #[state(default = Bits::<XLEN>::ZERO)]
    pub clmulr_q: Bits<XLEN>,
    #[pending(vis = bypass)]
    pub req: Pending<MulReq<XLEN, IDW>>,
}

impl<const XLEN: usize, const IDW: usize> MultiplierCL<XLEN, IDW> {
    pub fn construct() -> Self {
        assert!(
            XLEN == 32 || XLEN == 64,
            "MultiplierCL: XLEN must be 32 or 64"
        );
        assert!(IDW >= 1, "MultiplierCL: IDW must be >= 1");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const XLEN: usize, const IDW: usize> MultiplierCL<XLEN, IDW> {
    /// Present an operation (`mult_valid_i`); always ready,
    /// one per cycle. Result is presented next cycle.
    #[callee(vis = bypass)]
    pub fn issue(&mut self, req: MulReq<XLEN, IDW>) {
        self.req.set(req);
    }

    /// `mult_valid_o`.
    #[callee]
    pub fn valid(&self) -> bool {
        self.valid_q
    }

    /// `mult_trans_id_o`.
    #[callee]
    pub fn trans_id(&self) -> Bits<IDW> {
        self.id_q
    }

    /// `result_o`: the upstream `p_selmux` over the pipeline
    /// registers. Meaningful when `valid()`.
    #[callee]
    pub fn result(&self) -> Bits<XLEN> {
        match self.op_q {
            MulOp::Mulh | MulOp::Mulhu | MulOp::Mulhsu => self.prod_hi_q,
            MulOp::Clmul => self.clmul_q,
            MulOp::Clmulh => self.clmulr_q >> 1usize,
            MulOp::Clmulr => self.clmulr_q,
            MulOp::Mulw => self.prod_lo_q.slice::<32>(0).sext::<XLEN>(),
            MulOp::Mul => self.prod_lo_q,
        }
    }

    /// The pipeline register load. On an idle cycle only
    /// `valid_q` falls; the datapath registers hold (upstream
    /// reloads them from the input wires — don't-care while
    /// `valid()` is low, see module docs).
    #[commit]
    pub fn up_pipe(&mut self) {
        if self.req.valid() {
            let req = self.req.consume();
            // Sign Select MUX, as upstream.
            let (sign_a, sign_b) = match req.op {
                MulOp::Mulh => (true, true),
                MulOp::Mulhsu => (true, false),
                _ => (false, false),
            };
            let (hi, lo) = pure::mul_product::<XLEN>(sign_a, sign_b, req.a, req.b);
            self.prod_hi_q = hi;
            self.prod_lo_q = lo;
            self.clmul_q = pure::clmul::<XLEN>(req.a, req.b);
            self.clmulr_q = pure::clmulr::<XLEN>(req.a, req.b);
            self.op_q = req.op;
            self.id_q = req.id;
            self.valid_q = true;
        } else {
            self.valid_q = false;
        }
    }
}

// ============================ serdiv ============================

/// CVA6 `serdiv` (+ `mult.sv` word-op preparation): iterative
/// bit-serial divider, data-dependent latency. See module docs
/// for the exact contract.
#[cl_component(synth)]
pub struct SerDivCL<const WIDTH: usize, const IDW: usize> {
    #[state(default = DivState::Idle)]
    pub state: DivState,
    #[state(default = Bits::<WIDTH>::ZERO)]
    pub op_a_q: Bits<WIDTH>,
    #[state(default = Bits::<WIDTH>::ZERO)]
    pub op_b_q: Bits<WIDTH>,
    #[state(default = Bits::<WIDTH>::ZERO)]
    pub res_q: Bits<WIDTH>,
    #[state(default = 0)]
    pub cnt_q: u32,
    #[state(default = Bits::<IDW>::ZERO)]
    pub id_q: Bits<IDW>,
    #[state(default = false)]
    pub rem_sel_q: bool,
    #[state(default = false)]
    pub comp_inv_q: bool,
    #[state(default = false)]
    pub res_inv_q: bool,
    #[state(default = false)]
    pub op_b_zero_q: bool,
    #[state(default = false)]
    pub op_b_neg_one_q: bool,
    #[state(default = false)]
    pub div_res_zero_q: bool,
    #[state(default = false)]
    pub word_op_q: bool,
    #[pending(vis = bypass)]
    pub req: Pending<DivReq<WIDTH, IDW>>,
    #[pending(vis = bypass)]
    pub flush_req: Pending<()>,
    #[pending(vis = bypass)]
    pub take_req: Pending<()>,
}

impl<const WIDTH: usize, const IDW: usize> SerDivCL<WIDTH, IDW> {
    pub fn construct() -> Self {
        assert!(
            WIDTH == 32 || WIDTH == 64,
            "SerDivCL: WIDTH must be 32 or 64"
        );
        assert!(IDW >= 1, "SerDivCL: IDW must be >= 1");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const WIDTH: usize, const IDW: usize> SerDivCL<WIDTH, IDW> {
    /// Present a division (`in_vld_i`); ready exactly when
    /// `Idle` and no `flush()` was presented earlier this cycle.
    #[callee(
        rdy = self.state == DivState::Idle && !self.flush_req.valid(),
        vis = bypass
    )]
    pub fn issue(&mut self, req: DivReq<WIDTH, IDW>) {
        self.req.set(req);
    }

    /// Present `flush_i` for this cycle: abandon any in-flight
    /// division, return to `Idle` at the edge, suppress a
    /// same-cycle issue load. Call before `issue()` in a cycle.
    #[callee(vis = bypass)]
    pub fn flush(&mut self) {
        self.flush_req.set(());
    }

    /// Present `out_rdy_i = 1` for this cycle; ready exactly
    /// when `out_valid()`. The unit returns to `Idle` next
    /// cycle.
    #[callee(
        rdy = self.state == DivState::Finish
            || (self.state == DivState::Divide
                && (self.div_res_zero_q || self.op_b_zero_q || self.op_b_neg_one_q)),
        vis = bypass
    )]
    pub fn take_result(&mut self) {
        self.take_req.set(());
    }

    /// Issue readiness (`in_rdy_o` under `STABLE_HANDSHAKE = 1`;
    /// see module docs for the CVA6-default waveform difference).
    #[callee]
    pub fn in_ready(&self) -> bool {
        self.state == DivState::Idle && !self.flush_req.valid()
    }

    /// `out_vld_o`.
    #[callee]
    pub fn out_valid(&self) -> bool {
        self.state == DivState::Finish
            || (self.state == DivState::Divide
                && (self.div_res_zero_q || self.op_b_zero_q || self.op_b_neg_one_q))
    }

    /// `id_o`.
    #[callee]
    pub fn id_out(&self) -> Bits<IDW> {
        self.id_q
    }

    /// `res_o`: the upstream output mux over the registers,
    /// with `mult.sv` word-result sign-extension. Meaningful
    /// when `out_valid()`; held stable until taken.
    #[callee]
    pub fn result(&self) -> Bits<WIDTH> {
        let out_mux = if self.rem_sel_q {
            if self.op_b_neg_one_q {
                Bits::<WIDTH>::ZERO
            } else {
                self.op_a_q
            }
        } else if self.op_b_zero_q {
            Bits::<WIDTH>::ONES
        } else if self.op_b_neg_one_q {
            self.op_a_q
        } else {
            self.res_q
        };
        let res = if self.res_inv_q {
            out_mux.wrapping_neg()
        } else {
            out_mux
        };
        if self.word_op_q {
            res.slice::<32>(0).sext::<WIDTH>()
        } else {
            res
        }
    }

    /// One FSM cycle: every upstream `_d` equation, evaluated
    /// from the registered state and this cycle's presented
    /// wires (`req` = `in_vld_i` + operands, `flush_req` =
    /// `flush_i`, `take_req` = `out_rdy_i`).
    #[commit]
    pub fn up_fsm(&mut self) {
        let flushed = self.flush_req.try_consume().is_some();
        let take = self.take_req.try_consume().is_some();
        let (req_valid, req) = match self.req.try_consume() {
            Some(req) => (true, req),
            None => (
                false,
                DivReq {
                    op: DivOp::Divu,
                    a: Bits::<WIDTH>::ZERO,
                    b: Bits::<WIDTH>::ZERO,
                    id: Bits::<IDW>::ZERO,
                },
            ),
        };
        // opcode_i decode + mult.sv operand preparation.
        let (signed, rem, word) = match req.op {
            DivOp::Div => (true, false, false),
            DivOp::Divu => (false, false, false),
            DivOp::Rem => (true, true, false),
            DivOp::Remu => (false, true, false),
            DivOp::Divw => (true, false, true),
            DivOp::Divuw => (false, false, true),
            DivOp::Remw => (true, true, true),
            DivOp::Remuw => (false, true, true),
        };
        let (a_in, b_in) = if word {
            if signed {
                (
                    req.a.slice::<32>(0).sext::<WIDTH>(),
                    req.b.slice::<32>(0).sext::<WIDTH>(),
                )
            } else {
                (
                    req.a.slice::<32>(0).zext::<WIDTH>(),
                    req.b.slice::<32>(0).zext::<WIDTH>(),
                )
            }
        } else {
            (req.a, req.b)
        };

        // Align the input operands for faster division.
        let a_sign = a_in.get(WIDTH - 1);
        let b_sign = b_in.get(WIDTH - 1);
        let lzc_a_in = if signed && a_sign {
            // {~a[WIDTH-2:0], 1'b1}
            ((!a_in) << 1usize) | Bits::<WIDTH>::from_u64(1)
        } else {
            a_in
        };
        let lzc_b_in = if signed && b_sign { !b_in } else { b_in };
        let (lzc_a, lzc_a_empty) = pure::leading_zeros::<WIDTH>(lzc_a_in);
        let (lzc_b, lzc_b_empty) = pure::leading_zeros::<WIDTH>(lzc_b_in);
        let op_b_zero = lzc_b_empty && !b_sign;
        let op_b_neg_one = lzc_b_empty && b_sign;
        let shift_a = if lzc_a_empty {
            WIDTH as i32
        } else {
            lzc_a as i32
        };
        let div_shift = lzc_b as i32 - shift_a;

        // FSM (p_fsm), with flush override.
        let early = self.div_res_zero_q || self.op_b_zero_q || self.op_b_neg_one_q;
        let mut state_d = self.state;
        let mut load_en = false;
        let mut a_reg_en = false;
        let mut b_reg_en = false;
        let mut res_reg_en = false;
        match self.state {
            DivState::Idle => {
                if req_valid {
                    a_reg_en = true;
                    b_reg_en = true;
                    load_en = true;
                    state_d = DivState::Divide;
                }
            }
            DivState::Divide => {
                if !early {
                    // a_reg_en = ab_comp, filled in below.
                    b_reg_en = true;
                    res_reg_en = true;
                }
                if early {
                    state_d = if take {
                        DivState::Idle
                    } else {
                        DivState::Finish
                    };
                } else if self.cnt_q == 0 {
                    state_d = DivState::Finish;
                }
            }
            DivState::Finish => {
                if take {
                    state_d = DivState::Idle;
                }
            }
        }
        if flushed {
            a_reg_en = false;
            b_reg_en = false;
            load_en = false;
            state_d = DivState::Idle;
            // res_reg_en deliberately not cleared: upstream
            // flush_i does not clear it (unobservable res_q
            // shift on a flush cycle in Divide).
        }

        // Datapath muxes / comparator / adder.
        let pm_sel = load_en && !(signed && (a_sign ^ b_sign));
        let add_mux = if load_en { a_in } else { self.op_b_q };
        let b_mux = if load_en {
            if div_shift < 0 {
                // op_b_i <<< div_shift with the negative count
                // read as a huge unsigned shift: zero.
                Bits::<WIDTH>::ZERO
            } else {
                b_in << (div_shift as usize)
            }
        } else if self.comp_inv_q {
            // {comp_inv_q, op_b_q[WIDTH-1:1]}
            (self.op_b_q >> 1usize) | (Bits::<WIDTH>::from_u64(1) << (WIDTH - 1))
        } else {
            self.op_b_q >> 1usize
        };
        let ab_comp = ((self.op_a_q == self.op_b_q)
            || ((self.op_a_q > self.op_b_q) ^ self.comp_inv_q))
            && (!self.op_a_q.is_zero() || self.op_b_zero_q);
        if self.state == DivState::Divide && !early && !flushed {
            a_reg_en = ab_comp;
        }
        let add_tmp = if load_en {
            Bits::<WIDTH>::ZERO
        } else {
            self.op_a_q
        };
        let add_out = if pm_sel {
            add_tmp + add_mux
        } else {
            add_tmp - add_mux
        };

        // Registers, flags (p_regs).
        if a_reg_en {
            self.op_a_q = add_out;
        }
        if b_reg_en {
            self.op_b_q = b_mux;
        }
        if load_en {
            self.res_q = Bits::<WIDTH>::ZERO;
        } else if res_reg_en {
            self.res_q =
                (self.res_q << 1usize) | Bits::<WIDTH>::from_u64(if ab_comp { 1 } else { 0 });
        }
        self.cnt_q = if load_en {
            // div_shift[$clog2(WIDTH)-1:0]; WIDTH is 32 or 64.
            (div_shift as u32) & (WIDTH as u32 - 1)
        } else if self.cnt_q != 0 {
            self.cnt_q - 1
        } else {
            self.cnt_q
        };
        if load_en {
            self.rem_sel_q = rem;
            self.comp_inv_q = signed && b_sign;
            self.op_b_zero_q = op_b_zero;
            self.op_b_neg_one_q = op_b_neg_one;
            self.div_res_zero_q = div_shift < 0;
            self.res_inv_q = (!op_b_zero || rem) && signed && (a_sign ^ b_sign ^ op_b_neg_one);
            self.id_q = req.id;
            self.word_op_q = word;
        }
        self.state = state_d;
    }
}
