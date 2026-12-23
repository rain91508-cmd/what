//! Core RAM primitives (RAM tranche items 1-3): async-read RAM,
//! synchronous 1RW RAM, 2R1W / 3R2W register files, and
//! synchronous 1R1W / 2RW RAMs with per-read-port transparency.
//!
//! # Attribution and licensing (file level; not blanket MIT-OR-Apache)
//!
//! Authored CL components; the port contracts, collision rules and
//! parameter shapes are adapted from the censused originals below.
//! No source text is translated line by line. This file is
//! redistributed under Apache License 2.0 with these notices
//! retained; no MIT grant is claimed for it.
//!
//! - `SyncRam1rwCL`, `Ram1r1wCL`, `Ram2rwCL`: OpenTitan
//!   `prim_ram_1p` / `prim_ram_1r1w` / `prim_ram_2p`
//!   (`hw/ip/prim_generic/rtl/`), revision
//!   `f23c56c786f4fa53ddcfa3e4bf976edbf3dcc7f7`. Copyright lowRISC
//!   contributors (OpenTitan project). SPDX-License-Identifier:
//!   Apache-2.0. And PULP `tc_sram`
//!   (`tech_cells_generic/src/rtl/tc_sram.sv`), revision
//!   `55cb54513e2d426be5992d311cb9d5dbcad10c78`. Copyright 2020 ETH
//!   Zurich and University of Bologna. Licensed under the Solderpad
//!   Hardware License, Version 0.51 (SHL-0.51); the license preamble
//!   elects Apache License 2.0 terms.
//! - `AsyncRamCL` transparency, and the per-read-port transparency
//!   reading of `Rdw::New` / `Rdw::Old`: Amaranth `lib.memory`
//!   (`transparent_for` write-port set per read port), revision
//!   `90449f1e6d5abdfb8cac7519ac7b34d83a9f42b7`. Copyright Amaranth
//!   contributors. SPDX-License-Identifier: BSD-2-Clause; that
//!   notice is retained here.
//! - `RegFile2r1wCL`, `RegFile3r2wCL`: cv32e40p
//!   `cv32e40p_register_file_ff` (3R2W, write port B priority, zero
//!   register), revision `b353438ff469c030c89f6804f3b24a2852880e8b`,
//!   SHL-0.51 with Apache-2.0 election (ETH Zurich / University of
//!   Bologna); Ibex register file (2R1W, `x0` hardwired), revision
//!   `85b41d552f14f17c3ef7e45d49f92fa216289785`, Apache-2.0
//!   (lowRISC contributors).
//! - `Rdw` naming follows Chisel `SyncReadMem` ReadUnderWrite
//!   (ReadFirst / WriteFirst / no-change), with the `Undefined`
//!   option deliberately not offered: the choice is explicit and
//!   defaults to `Rdw::Old`.
//!
//! # Contract summary
//!
//! All blocks are single-clock, always-accept (no backpressure; a
//! claim is a call in that cycle, one claim per port per cycle),
//! synth-marked, and parameterized by word width `W`, `DEPTH`
//! (arbitrary, not just power-of-two; an out-of-range address is a
//! loud panic, never a wrap), and write-mask lanes `LANES`
//! (`W % LANES == 0`; lane width `W / LANES`, byte enables are
//! `LANES = W / 8`). Addresses are `u32` word indices.
//!
//! | Block | Ports | Read timing | Collision config |
//! |---|---|---|---|
//! | `AsyncRamCL<W, DEPTH, LANES>` | 1W + async R | combinational query, pre-write state | `Rdw::Old` (default) / `New` |
//! | `SyncRam1rwCL<W, DEPTH, LANES, LATENCY>` | 1RW | `rvalid`/`resp` `LATENCY` cycles after a read access | `Old` / `NoChange` (see below) |
//! | `RegFile2r1wCL<W, DEPTH, ZERO_REG>` | 2 async R + 1W | combinational query | `Old` (default) / `New` |
//! | `RegFile3r2wCL<W, DEPTH, ZERO_REG>` | 3 async R + 2W | combinational query | `Old` / `New`, `Ww` priority |
//! | `Ram1r1wCL<W, DEPTH, LANES, LATENCY>` | 1R + 1W sync | response `LATENCY` cycles after read claim | per-read-port `Rdw` |
//! | `Ram2rwCL<W, DEPTH, LANES, LATENCY>` | 2RW sync | per-port response `LATENCY` cycles after read access | `Rdw` per port, `Ww` |
//!
//! Read-during-write (`Rdw`, explicit, default `Old`, no
//! `Undefined`): `Old` = read-first, the pre-write word (prim /
//! tc_sram same-clock, Amaranth empty transparency set);
//! `New` = write-first, the same-cycle write forwarded with mask
//! merge (Amaranth transparency set containing that write port;
//! prim_ram_1p_scr forwarding); `NoChange` = a write claim in the
//! read cycle suppresses the read response and `rdata()` holds
//! (Migen `NO_CHANGE` / Spinal `dontRead`, generalized cross-port:
//! any write claim that cycle suppresses, regardless of address).
//! Restrictions, asserted in `construct`, never silent:
//! `SyncRam1rwCL` has no second port to collide with, so `New` is
//! rejected there (`Old` and `NoChange` coincide observably: a
//! write access produces no `rvalid` and `rdata()` holds, exactly
//! prim_ram_1p / tc_sram); the async-read blocks (`AsyncRamCL`,
//! register files) have no read register to hold, so `NoChange`
//! is rejected there.
//!
//! Write-write (`Ww`, explicit, default `HighWins`): same-address
//! dual writes merge per mask lane with the higher-indexed port
//! winning each lane it enables (tc_sram; cv32e40p port B over A).
//! `LowWins` inverts the priority. `AssertNever` panics on any
//! same-address dual write claim, even with disjoint masks
//! (prim_ram_2p `ASSERT_NEVER` contract).
//!
//! Synchronous responses ride a registered chain of `LATENCY`
//! response slots (prim-style registered `rdata`): a read
//! claimed in cycle N is sampled that cycle by a `#[once]`
//! advance block (against pre-write state, plus `New`
//! forwarding; write claims stage to `#[commit]` and apply at
//! the edge), staged through a `vis = pipe` pending sample slot
//! into the chain, shifted one slot per commit, and presented
//! by `rvalid()` / `resp()` in cycle N + `LATENCY` for exactly
//! one cycle, back-to-back reads pipelined. `rdata()` is the held
//! last response word (prim_ram_1p hold behavior), masked by
//! `rvalid()`; tc_sram's idle re-read of the last read address is
//! deliberately not replicated. `LATENCY >= 1`; latency 0 is
//! `AsyncRamCL` / the register files.
//!
//! Initialization (`RamInit`, explicit): `Zero`, `Ones`, `Const`
//! (via `construct_const`, exact array), or `Poison`. RAM
//! `construct()` defaults to `Rdw::Old` + `Poison`; register-file
//! `construct()` defaults to `Rdw::Old` + `Zero` (FF regfile
//! reset). Poison is per mask lane: a read of a lane never
//! written (and not covered by a forwarded `New` write) panics,
//! the CL-honest form of X. Caveat, as with `PrimLfsrCL` custom
//! seeds: init applies at construction; `Sim::tick_reset`
//! restores the state defaults (zero data, all lanes poison), not
//! the init flavor — state defaults are const expressions and
//! cannot capture a construct argument. There is no reset-contents
//! promise beyond that; model validity explicitly (tag valid bits)
//! where correctness depends on it.
//!
//! Register files: full-word writes (no mask), async reads see
//! pre-write state under `Old` (cv32e40p / Ibex FF behavior).
//! `ZERO_REG = true` hardwires entry 0: reads return zero (even
//! under `Poison` init and same-cycle write forwarding), writes
//! to it are dropped, and dropped zero-register writes do not
//! trigger the `Ww::AssertNever` panic.
//!
//! # Equivalence judge
//!
//! Formal miter (yosys `sat`, bounded sequential) of behavioral SV
//! twins of `SyncRam1rwCL` / `Ram2rwCL` semantics against the
//! unmodified originals at W=8, DEPTH=4, LANES=2: prim_ram_1p and
//! tc_sram (NumPorts=1, Latency=1, SimInit="zeros") for 1RW, and
//! tc_sram (NumPorts=2, Latency=1) for 2RW (covering the 1R1W
//! read/write pattern, cross-port RDW-old, and WW high-port-wins
//! per byte lane). Contents are equalized by a forced write-all
//! prefix, so init/X differences are out of scope; tc_sram rdata
//! is compared only on response-valid cycles (idle re-read quirk
//! masked, documented above), prim rdata on every cycle (hold
//! behavior included). Harness: `tests/ram_formal/` (miter +
//! runner; originals are read from a checkout, not vendored).
//! Result (2026-12-22): PASS both miters (bounded seq-20, no
//! model found); a write-first mutated twin FAILs as a negative
//! control. Detail in `docs/library/ram.md`. The CL blocks
//! themselves are judged by directed tests plus randomized tests
//! against an independent golden model in `tests/ram.rs`
//! (collisions, byte masks, init flavors, latency pipeline,
//! poison), which pins the CL semantics to the same contract the
//! SV twins formalize.

use ratchet::{Bits, Pending};
use ratchet::{cl_component, cl_impl, ClTrace};

/// Read-during-write collision rule, per read port. Explicit
/// choice, default `Old`; there is no `Undefined` variant.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub enum Rdw {
    /// Read-first: the pre-write word.
    Old,
    /// Write-first: same-cycle write forwarded, mask-merged
    /// (the write port is in this read port's transparency set).
    New,
    /// A write claim in the read cycle suppresses the response;
    /// `rdata()` holds. Synchronous-read blocks only.
    NoChange,
}

impl Default for Rdw {
    fn default() -> Self {
        Rdw::Old
    }
}

/// Write-write same-address collision rule. Default `HighWins`
/// (tc_sram / cv32e40p port-B priority).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub enum Ww {
    /// Higher-indexed write port wins each lane it enables.
    HighWins,
    /// Lower-indexed write port wins each lane it enables.
    LowWins,
    /// Same-address dual write is a contract violation (panic),
    /// even with disjoint masks (prim_ram_2p).
    AssertNever,
}

impl Default for Ww {
    fn default() -> Self {
        Ww::HighWins
    }
}

/// Construction-time contents. `Const` is only reachable through
/// `construct_const` (it needs the array); passing it to
/// `construct_with` panics.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub enum RamInit {
    Zero,
    Ones,
    Const,
    /// Unwritten lanes are poison: reading one panics.
    Poison,
}

impl Default for RamInit {
    fn default() -> Self {
        RamInit::Poison
    }
}

/// One masked write claim: word address, data, per-lane enables.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub struct RamWrite<const W: usize, const LANES: usize> {
    pub addr: u32,
    pub data: Bits<W>,
    pub mask: Bits<LANES>,
}

impl<const W: usize, const LANES: usize> RamWrite<W, LANES> {
    /// Full-mask write.
    pub fn full(addr: u32, data: Bits<W>) -> Self {
        RamWrite {
            addr,
            data,
            mask: Bits::<LANES>::ONES,
        }
    }
}

/// One read-or-write access claim on a synchronous RW port.
/// `data` / `mask` are ignored when `write` is false.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub struct RamAccess<const W: usize, const LANES: usize> {
    pub addr: u32,
    pub write: bool,
    pub data: Bits<W>,
    pub mask: Bits<LANES>,
}

impl<const W: usize, const LANES: usize> RamAccess<W, LANES> {
    pub fn read(addr: u32) -> Self {
        RamAccess {
            addr,
            write: false,
            data: Bits::<W>::ZERO,
            mask: Bits::<LANES>::ZERO,
        }
    }

    pub fn write(addr: u32, data: Bits<W>, mask: Bits<LANES>) -> Self {
        RamAccess {
            addr,
            write: true,
            data,
            mask,
        }
    }
}

/// One register-file write claim (full word, no mask).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub struct RegFileWrite<const W: usize> {
    pub addr: u32,
    pub data: Bits<W>,
}

/// Pure helpers shared by the RAM blocks (callable from checked
/// bodies).
#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    /// Mask-merge `data` into `old` per enabled lane
    /// (lane width `W / LANES`).
    pub fn merge<const W: usize, const LANES: usize>(
        old: Bits<W>,
        data: Bits<W>,
        mask: Bits<LANES>,
    ) -> Bits<W> {
        let lane_w = W / LANES;
        let mut out = old;
        let mut lane = 0usize;
        while lane < LANES {
            if mask.get(lane) {
                let mut b = 0usize;
                while b < lane_w {
                    let i = lane * lane_w + b;
                    out.set(i, data.get(i));
                    b += 1;
                }
            }
            lane += 1;
        }
        out
    }

    /// Every lane is either already valid or covered by `mask`
    /// (a forwarded write): the read is not poison.
    pub fn covered<const LANES: usize>(valid: [bool; LANES], mask: Bits<LANES>) -> bool {
        let mut lane = 0usize;
        let mut ok = true;
        while lane < LANES {
            if !valid[lane] && !mask.get(lane) {
                ok = false;
            }
            lane += 1;
        }
        ok
    }
}

fn check_geom<const W: usize, const DEPTH: usize, const LANES: usize>() {
    assert!(DEPTH >= 1, "RAM DEPTH must be >= 1");
    assert!(LANES >= 1, "RAM LANES must be >= 1");
    assert!(
        W % LANES == 0,
        "RAM width W must be divisible by LANES (lane width W / LANES)"
    );
}

// ============================ AsyncRamCL ============================

/// Async-read RAM: combinational `read(addr)` query over
/// registered state, one masked write claim per cycle committing
/// at the edge. `Rdw::Old` (default): a same-cycle write is not
/// visible to `read`. `Rdw::New`: the write claim is forwarded
/// into `read` with mask merge (transparency). The write callee
/// is `vis = bypass`, sequencing the write claim before read
/// queries in the cycle so forwarding is well-defined; under
/// `Old` the data is still the pre-write word.
#[cl_component(synth)]
pub struct AsyncRamCL<const W: usize, const DEPTH: usize, const LANES: usize> {
    #[state(default = [Bits::<W>::ZERO; DEPTH])]
    pub mem: [Bits<W>; DEPTH],
    #[state(default = [[false; LANES]; DEPTH])]
    pub lane_valid: [[bool; LANES]; DEPTH],
    #[pending(vis = bypass)]
    pub write_req: Pending<RamWrite<W, LANES>>,
    pub rdw: Rdw,
    pub init: RamInit,
}

impl<const W: usize, const DEPTH: usize, const LANES: usize> AsyncRamCL<W, DEPTH, LANES> {
    /// `Rdw::Old` + `RamInit::Poison`.
    pub fn construct() -> Self {
        Self::construct_with(Rdw::Old, RamInit::Poison)
    }

    pub fn construct_with(rdw: Rdw, init: RamInit) -> Self {
        check_geom::<W, DEPTH, LANES>();
        assert!(
            rdw != Rdw::NoChange,
            "AsyncRamCL: NoChange needs a read register; use a synchronous RAM"
        );
        assert!(
            init != RamInit::Const,
            "AsyncRamCL: RamInit::Const requires construct_const"
        );
        let mut s = Self::cl_new(rdw, init);
        match init {
            RamInit::Zero => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.lane_valid[i] = [true; LANES];
                    i += 1;
                }
            }
            RamInit::Ones => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.mem[i] = Bits::<W>::ONES;
                    s.lane_valid[i] = [true; LANES];
                    i += 1;
                }
            }
            RamInit::Poison | RamInit::Const => {}
        }
        s
    }

    pub fn construct_const(rdw: Rdw, contents: [Bits<W>; DEPTH]) -> Self {
        let mut s = Self::construct_with(rdw, RamInit::Zero);
        s.init = RamInit::Const;
        let mut i = 0usize;
        while i < DEPTH {
            s.mem[i] = contents[i];
            i += 1;
        }
        s
    }
}

#[cl_impl]
impl<const W: usize, const DEPTH: usize, const LANES: usize> AsyncRamCL<W, DEPTH, LANES> {
    /// Write claim (`we` + addr/data/be in the originals).
    #[callee(vis = bypass)]
    pub fn write(&mut self, req: RamWrite<W, LANES>) {
        assert!(
            (req.addr as usize) < DEPTH,
            "AsyncRamCL write address out of range"
        );
        self.write_req.set(req);
    }

    /// Combinational read query. Panics on a poison lane not
    /// covered by a forwarded `Rdw::New` write.
    #[callee]
    pub fn read(&self, addr: u32) -> Bits<W> {
        assert!((addr as usize) < DEPTH, "AsyncRamCL read address out of range");
        let mut out = self.mem[addr as usize];
        let mut fmask = Bits::<LANES>::ZERO;
        if self.rdw == Rdw::New && self.write_req.valid() {
            let w = self.write_req.peek();
            if w.addr == addr {
                out = pure::merge(out, w.data, w.mask);
                fmask = w.mask;
            }
        }
        assert!(
            pure::covered(self.lane_valid[addr as usize], fmask),
            "AsyncRamCL read of unwritten (poison) location"
        );
        out
    }

    #[commit]
    pub fn up_state(&mut self) {
        if let Some(w) = self.write_req.try_consume() {
            let a = w.addr as usize;
            self.mem[a] = pure::merge(self.mem[a], w.data, w.mask);
            let mut lane = 0usize;
            while lane < LANES {
                if w.mask.get(lane) {
                    self.lane_valid[a][lane] = true;
                }
                lane += 1;
            }
        }
    }
}

// ============================ SyncRam1rwCL ============================

/// Synchronous single-port (1RW) RAM, prim_ram_1p / tc_sram
/// Latency=`LATENCY` shape: one read-or-write access claim per
/// cycle, read response `LATENCY` cycles later on `rvalid()` /
/// `resp()`, `rdata()` holds the last response. A write access
/// produces no response. `Rdw::New` is rejected (no second
/// port); `Old` and `NoChange` coincide here.
///
/// Implementation: the claim is `vis = bypass` into the
/// `#[once]` advance block, which samples the read and shifts a
/// chain of `LATENCY + 1` pending response slots (the tail slot
/// is the response presented that cycle, expired by the next
/// advance); write claims are staged to `#[commit]`, which
/// applies them to the array at the cycle edge.
#[cl_component(synth)]
pub struct SyncRam1rwCL<
    const W: usize,
    const DEPTH: usize,
    const LANES: usize,
    const LATENCY: usize,
> {
    #[state(default = [Bits::<W>::ZERO; DEPTH])]
    pub mem: [Bits<W>; DEPTH],
    #[state(default = [[false; LANES]; DEPTH])]
    pub lane_valid: [[bool; LANES]; DEPTH],
    #[pending(vis = bypass)]
    pub req: Pending<RamAccess<W, LANES>>,
    #[pending(vis = bypass)]
    pub apply: Pending<RamWrite<W, LANES>>,
    #[state(default = [Bits::<W>::ZERO; LATENCY])]
    pub resp_data: [Bits<W>; LATENCY],
    #[state(default = [false; LATENCY])]
    pub resp_valid: [bool; LATENCY],
    #[state(default = Bits::<W>::ZERO)]
    pub last_hold: Bits<W>,
    #[pending(vis = pipe)]
    pub sample: Pending<Bits<W>>,
    pub rdw: Rdw,
    pub init: RamInit,
}

impl<const W: usize, const DEPTH: usize, const LANES: usize, const LATENCY: usize>
    SyncRam1rwCL<W, DEPTH, LANES, LATENCY>
{
    /// `Rdw::Old` + `RamInit::Poison`.
    pub fn construct() -> Self {
        Self::construct_with(Rdw::Old, RamInit::Poison)
    }

    pub fn construct_with(rdw: Rdw, init: RamInit) -> Self {
        check_geom::<W, DEPTH, LANES>();
        assert!(LATENCY >= 1, "SyncRam1rwCL LATENCY must be >= 1; latency 0 is AsyncRamCL");
        assert!(
            rdw != Rdw::New,
            "SyncRam1rwCL: New needs a second port; use Ram1r1wCL / Ram2rwCL transparency"
        );
        assert!(
            init != RamInit::Const,
            "SyncRam1rwCL: RamInit::Const requires construct_const"
        );
        let mut s = Self::cl_new(rdw, init);
        match init {
            RamInit::Zero => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.lane_valid[i] = [true; LANES];
                    i += 1;
                }
            }
            RamInit::Ones => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.mem[i] = Bits::<W>::ONES;
                    s.lane_valid[i] = [true; LANES];
                    i += 1;
                }
            }
            RamInit::Poison | RamInit::Const => {}
        }
        s
    }

    pub fn construct_const(rdw: Rdw, contents: [Bits<W>; DEPTH]) -> Self {
        let mut s = Self::construct_with(rdw, RamInit::Zero);
        s.init = RamInit::Const;
        let mut i = 0usize;
        while i < DEPTH {
            s.mem[i] = contents[i];
            i += 1;
        }
        s
    }
}

#[cl_impl]
impl<const W: usize, const DEPTH: usize, const LANES: usize, const LATENCY: usize>
    SyncRam1rwCL<W, DEPTH, LANES, LATENCY>
{
    /// The one access claim for this cycle (read or write).
    #[callee(vis = bypass)]
    pub fn access(&mut self, req: RamAccess<W, LANES>) {
        assert!(
            (req.addr as usize) < DEPTH,
            "SyncRam1rwCL access address out of range"
        );
        self.req.set(req);
    }

    /// Response valid this cycle (a read claimed `LATENCY`
    /// cycles ago).
    #[callee]
    pub fn rvalid(&self) -> bool {
        self.resp_valid[LATENCY - 1]
    }

    /// Held last response word; meaningful when `rvalid()`.
    #[callee]
    pub fn rdata(&self) -> Bits<W> {
        self.last_hold
    }

    /// Response word, ready exactly when `rvalid()`.
    #[callee(rdy = self.resp_valid[LATENCY - 1])]
    pub fn resp(&self) -> Bits<W> {
        self.resp_data[LATENCY - 1]
    }

    #[once]
    pub fn advance(&mut self) {
        let mut sample: Option<Bits<W>> = None;
        if let Some(a) = self.req.try_consume() {
            if a.write {
                self.apply.set(RamWrite {
                    addr: a.addr,
                    data: a.data,
                    mask: a.mask,
                });
            } else {
                assert!(
                    pure::covered(self.lane_valid[a.addr as usize], Bits::<LANES>::ZERO),
                    "SyncRam1rwCL read of unwritten (poison) location"
                );
                sample = Some(self.mem[a.addr as usize]);
            }
        }
        if let Some(d) = sample {
            self.sample.set(d);
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Shift the registered response chain; the tail slot
        // is presented this cycle, expiring at the next shift.
        let sampled = self.sample.try_consume();
        let mut i = LATENCY - 1;
        while i > 0 {
            self.resp_data[i] = self.resp_data[i - 1];
            self.resp_valid[i] = self.resp_valid[i - 1];
            if i == LATENCY - 1 && self.resp_valid[i] {
                self.last_hold = self.resp_data[i];
            }
            i -= 1;
        }
        if let Some(d) = sampled {
            self.resp_data[0] = d;
            self.resp_valid[0] = true;
            if LATENCY == 1 {
                self.last_hold = d;
            }
        } else {
            self.resp_valid[0] = false;
        }
        if let Some(w) = self.apply.try_consume() {
            let a = w.addr as usize;
            self.mem[a] = pure::merge(self.mem[a], w.data, w.mask);
            let mut lane = 0usize;
            while lane < LANES {
                if w.mask.get(lane) {
                    self.lane_valid[a][lane] = true;
                }
                lane += 1;
            }
        }
    }
}

// ============================ RegFile2r1wCL ============================

/// 2-read / 1-write async-read register file (Ibex shape).
/// Reads are combinational queries; `Rdw::Old` (default) sees
/// pre-write state, `Rdw::New` forwards the write claim.
/// `ZERO_REG = true` hardwires entry 0 to zero.
#[cl_component(synth)]
pub struct RegFile2r1wCL<const W: usize, const DEPTH: usize, const ZERO_REG: bool> {
    #[state(default = [Bits::<W>::ZERO; DEPTH])]
    pub mem: [Bits<W>; DEPTH],
    #[state(default = [false; DEPTH])]
    pub valid: [bool; DEPTH],
    #[pending(vis = bypass)]
    pub write_req: Pending<RegFileWrite<W>>,
    pub rdw: Rdw,
    pub init: RamInit,
}

impl<const W: usize, const DEPTH: usize, const ZERO_REG: bool> RegFile2r1wCL<W, DEPTH, ZERO_REG> {
    /// `Rdw::Old` + `RamInit::Zero`.
    pub fn construct() -> Self {
        Self::construct_with(Rdw::Old, RamInit::Zero)
    }

    pub fn construct_with(rdw: Rdw, init: RamInit) -> Self {
        assert!(DEPTH >= 1, "RegFile2r1wCL DEPTH must be >= 1");
        assert!(
            rdw != Rdw::NoChange,
            "RegFile2r1wCL: NoChange needs a read register; async reads are Old/New"
        );
        assert!(
            init != RamInit::Const,
            "RegFile2r1wCL: RamInit::Const requires construct_const"
        );
        let mut s = Self::cl_new(rdw, init);
        match init {
            RamInit::Zero => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.valid[i] = true;
                    i += 1;
                }
            }
            RamInit::Ones => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.mem[i] = Bits::<W>::ONES;
                    s.valid[i] = true;
                    i += 1;
                }
            }
            RamInit::Poison | RamInit::Const => {}
        }
        s
    }

    pub fn construct_const(rdw: Rdw, contents: [Bits<W>; DEPTH]) -> Self {
        let mut s = Self::construct_with(rdw, RamInit::Zero);
        s.init = RamInit::Const;
        let mut i = 0usize;
        while i < DEPTH {
            s.mem[i] = contents[i];
            i += 1;
        }
        s
    }
}

#[cl_impl]
impl<const W: usize, const DEPTH: usize, const ZERO_REG: bool> RegFile2r1wCL<W, DEPTH, ZERO_REG> {
    #[callee(vis = bypass)]
    pub fn write(&mut self, req: RegFileWrite<W>) {
        assert!(
            (req.addr as usize) < DEPTH,
            "RegFile2r1wCL write address out of range"
        );
        self.write_req.set(req);
    }

    #[callee]
    pub fn read0(&self, addr: u32) -> Bits<W> {
        assert!((addr as usize) < DEPTH, "RegFile2r1wCL read0 address out of range");
        if ZERO_REG && addr == 0 {
            Bits::<W>::ZERO
        } else if self.rdw == Rdw::New
            && self.write_req.valid()
            && self.write_req.peek().addr == addr
        {
            self.write_req.peek().data
        } else {
            assert!(
                self.valid[addr as usize],
                "RegFile2r1wCL read of unwritten (poison) register"
            );
            self.mem[addr as usize]
        }
    }

    #[callee]
    pub fn read1(&self, addr: u32) -> Bits<W> {
        assert!((addr as usize) < DEPTH, "RegFile2r1wCL read1 address out of range");
        if ZERO_REG && addr == 0 {
            Bits::<W>::ZERO
        } else if self.rdw == Rdw::New
            && self.write_req.valid()
            && self.write_req.peek().addr == addr
        {
            self.write_req.peek().data
        } else {
            assert!(
                self.valid[addr as usize],
                "RegFile2r1wCL read of unwritten (poison) register"
            );
            self.mem[addr as usize]
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        if let Some(w) = self.write_req.try_consume() {
            if !(ZERO_REG && w.addr == 0) {
                self.mem[w.addr as usize] = w.data;
                self.valid[w.addr as usize] = true;
            }
        }
    }
}

// ============================ RegFile3r2wCL ============================

/// 3-read / 2-write async-read register file (cv32e40p FF
/// shape: write port 1 is port B, winning same-address dual
/// writes under the default `Ww::HighWins`). `ZERO_REG = true`
/// hardwires entry 0 to zero.
#[cl_component(synth)]
pub struct RegFile3r2wCL<const W: usize, const DEPTH: usize, const ZERO_REG: bool> {
    #[state(default = [Bits::<W>::ZERO; DEPTH])]
    pub mem: [Bits<W>; DEPTH],
    #[state(default = [false; DEPTH])]
    pub valid: [bool; DEPTH],
    #[pending(vis = bypass)]
    pub write0_req: Pending<RegFileWrite<W>>,
    #[pending(vis = bypass)]
    pub write1_req: Pending<RegFileWrite<W>>,
    pub rdw: Rdw,
    pub ww: Ww,
    pub init: RamInit,
}

impl<const W: usize, const DEPTH: usize, const ZERO_REG: bool> RegFile3r2wCL<W, DEPTH, ZERO_REG> {
    /// `Rdw::Old` + `Ww::HighWins` + `RamInit::Zero`.
    pub fn construct() -> Self {
        Self::construct_with(Rdw::Old, Ww::HighWins, RamInit::Zero)
    }

    pub fn construct_with(rdw: Rdw, ww: Ww, init: RamInit) -> Self {
        assert!(DEPTH >= 1, "RegFile3r2wCL DEPTH must be >= 1");
        assert!(
            rdw != Rdw::NoChange,
            "RegFile3r2wCL: NoChange needs a read register; async reads are Old/New"
        );
        assert!(
            init != RamInit::Const,
            "RegFile3r2wCL: RamInit::Const requires construct_const"
        );
        let mut s = Self::cl_new(rdw, ww, init);
        match init {
            RamInit::Zero => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.valid[i] = true;
                    i += 1;
                }
            }
            RamInit::Ones => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.mem[i] = Bits::<W>::ONES;
                    s.valid[i] = true;
                    i += 1;
                }
            }
            RamInit::Poison | RamInit::Const => {}
        }
        s
    }

    pub fn construct_const(rdw: Rdw, ww: Ww, contents: [Bits<W>; DEPTH]) -> Self {
        let mut s = Self::construct_with(rdw, ww, RamInit::Zero);
        s.init = RamInit::Const;
        let mut i = 0usize;
        while i < DEPTH {
            s.mem[i] = contents[i];
            i += 1;
        }
        s
    }
}

#[cl_impl]
impl<const W: usize, const DEPTH: usize, const ZERO_REG: bool> RegFile3r2wCL<W, DEPTH, ZERO_REG> {
    #[callee(vis = bypass)]
    pub fn write0(&mut self, req: RegFileWrite<W>) {
        assert!(
            (req.addr as usize) < DEPTH,
            "RegFile3r2wCL write0 address out of range"
        );
        self.write0_req.set(req);
    }

    #[callee(vis = bypass)]
    pub fn write1(&mut self, req: RegFileWrite<W>) {
        assert!(
            (req.addr as usize) < DEPTH,
            "RegFile3r2wCL write1 address out of range"
        );
        self.write1_req.set(req);
    }

    #[callee]
    pub fn read0(&self, addr: u32) -> Bits<W> {
        assert!((addr as usize) < DEPTH, "RegFile3r2wCL read0 address out of range");
        if ZERO_REG && addr == 0 {
            Bits::<W>::ZERO
        } else if self.rdw == Rdw::New
            && self.ww == Ww::LowWins
            && self.write0_req.valid()
            && self.write0_req.peek().addr == addr
        {
            self.write0_req.peek().data
        } else if self.rdw == Rdw::New
            && self.ww != Ww::LowWins
            && self.write1_req.valid()
            && self.write1_req.peek().addr == addr
        {
            self.write1_req.peek().data
        } else if self.rdw == Rdw::New
            && self.write0_req.valid()
            && self.write0_req.peek().addr == addr
        {
            self.write0_req.peek().data
        } else if self.rdw == Rdw::New
            && self.write1_req.valid()
            && self.write1_req.peek().addr == addr
        {
            self.write1_req.peek().data
        } else {
            assert!(
                self.valid[addr as usize],
                "RegFile3r2wCL read of unwritten (poison) register"
            );
            self.mem[addr as usize]
        }
    }

    #[callee]
    pub fn read1(&self, addr: u32) -> Bits<W> {
        assert!((addr as usize) < DEPTH, "RegFile3r2wCL read1 address out of range");
        if ZERO_REG && addr == 0 {
            Bits::<W>::ZERO
        } else if self.rdw == Rdw::New
            && self.ww == Ww::LowWins
            && self.write0_req.valid()
            && self.write0_req.peek().addr == addr
        {
            self.write0_req.peek().data
        } else if self.rdw == Rdw::New
            && self.ww != Ww::LowWins
            && self.write1_req.valid()
            && self.write1_req.peek().addr == addr
        {
            self.write1_req.peek().data
        } else if self.rdw == Rdw::New
            && self.write0_req.valid()
            && self.write0_req.peek().addr == addr
        {
            self.write0_req.peek().data
        } else if self.rdw == Rdw::New
            && self.write1_req.valid()
            && self.write1_req.peek().addr == addr
        {
            self.write1_req.peek().data
        } else {
            assert!(
                self.valid[addr as usize],
                "RegFile3r2wCL read of unwritten (poison) register"
            );
            self.mem[addr as usize]
        }
    }

    #[callee]
    pub fn read2(&self, addr: u32) -> Bits<W> {
        assert!((addr as usize) < DEPTH, "RegFile3r2wCL read2 address out of range");
        if ZERO_REG && addr == 0 {
            Bits::<W>::ZERO
        } else if self.rdw == Rdw::New
            && self.ww == Ww::LowWins
            && self.write0_req.valid()
            && self.write0_req.peek().addr == addr
        {
            self.write0_req.peek().data
        } else if self.rdw == Rdw::New
            && self.ww != Ww::LowWins
            && self.write1_req.valid()
            && self.write1_req.peek().addr == addr
        {
            self.write1_req.peek().data
        } else if self.rdw == Rdw::New
            && self.write0_req.valid()
            && self.write0_req.peek().addr == addr
        {
            self.write0_req.peek().data
        } else if self.rdw == Rdw::New
            && self.write1_req.valid()
            && self.write1_req.peek().addr == addr
        {
            self.write1_req.peek().data
        } else {
            assert!(
                self.valid[addr as usize],
                "RegFile3r2wCL read of unwritten (poison) register"
            );
            self.mem[addr as usize]
        }
    }

    /// Same-cycle `Ww::AssertNever` check (the commit assert
    /// below is a backstop; this fires in the claim cycle).
    #[once]
    pub fn check_collisions(&mut self) {
        if self.ww == Ww::AssertNever
            && self.write0_req.valid()
            && self.write1_req.valid()
        {
            let a = self.write0_req.peek();
            let b = self.write1_req.peek();
            assert!(
                a.addr != b.addr || (ZERO_REG && a.addr == 0),
                "RegFile3r2wCL same-address dual write under Ww::AssertNever"
            );
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        let w0 = self.write0_req.try_consume();
        let w1 = self.write1_req.try_consume();
        if self.ww == Ww::AssertNever {
            if let (Some(a), Some(b)) = (w0, w1) {
                assert!(
                    a.addr != b.addr || (ZERO_REG && a.addr == 0),
                    "RegFile3r2wCL same-address dual write under Ww::AssertNever"
                );
            }
        }
        // Apply the losing port first; the winner overwrites.
        let (first, second) = if self.ww == Ww::LowWins {
            (w1, w0)
        } else {
            (w0, w1)
        };
        if let Some(w) = first {
            if !(ZERO_REG && w.addr == 0) {
                self.mem[w.addr as usize] = w.data;
                self.valid[w.addr as usize] = true;
            }
        }
        if let Some(w) = second {
            if !(ZERO_REG && w.addr == 0) {
                self.mem[w.addr as usize] = w.data;
                self.valid[w.addr as usize] = true;
            }
        }
    }
}

// ============================ Ram1r1wCL ============================

/// Synchronous simple dual-port RAM (prim_ram_1r1w same-clock
/// shape): one read claim and one masked write claim per cycle,
/// response `LATENCY` cycles after the read claim. The read
/// port's transparency is its `Rdw`: `Old` (default, prim /
/// Amaranth empty set), `New` (write forwarded, mask-merged),
/// `NoChange` (any write claim that cycle suppresses the
/// response, `rdata()` holds). Response chain and write staging
/// as in `SyncRam1rwCL`.
#[cl_component(synth)]
pub struct Ram1r1wCL<const W: usize, const DEPTH: usize, const LANES: usize, const LATENCY: usize> {
    #[state(default = [Bits::<W>::ZERO; DEPTH])]
    pub mem: [Bits<W>; DEPTH],
    #[state(default = [[false; LANES]; DEPTH])]
    pub lane_valid: [[bool; LANES]; DEPTH],
    #[pending(vis = bypass)]
    pub read_req: Pending<u32>,
    #[pending(vis = bypass)]
    pub write_req: Pending<RamWrite<W, LANES>>,
    #[pending(vis = bypass)]
    pub apply: Pending<RamWrite<W, LANES>>,
    #[state(default = [Bits::<W>::ZERO; LATENCY])]
    pub resp_data: [Bits<W>; LATENCY],
    #[state(default = [false; LATENCY])]
    pub resp_valid: [bool; LATENCY],
    #[state(default = Bits::<W>::ZERO)]
    pub last_hold: Bits<W>,
    #[pending(vis = pipe)]
    pub sample: Pending<Bits<W>>,
    pub rdw: Rdw,
    pub init: RamInit,
}

impl<const W: usize, const DEPTH: usize, const LANES: usize, const LATENCY: usize>
    Ram1r1wCL<W, DEPTH, LANES, LATENCY>
{
    /// `Rdw::Old` + `RamInit::Poison`.
    pub fn construct() -> Self {
        Self::construct_with(Rdw::Old, RamInit::Poison)
    }

    pub fn construct_with(rdw: Rdw, init: RamInit) -> Self {
        check_geom::<W, DEPTH, LANES>();
        assert!(LATENCY >= 1, "Ram1r1wCL LATENCY must be >= 1");
        assert!(
            init != RamInit::Const,
            "Ram1r1wCL: RamInit::Const requires construct_const"
        );
        let mut s = Self::cl_new(rdw, init);
        match init {
            RamInit::Zero => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.lane_valid[i] = [true; LANES];
                    i += 1;
                }
            }
            RamInit::Ones => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.mem[i] = Bits::<W>::ONES;
                    s.lane_valid[i] = [true; LANES];
                    i += 1;
                }
            }
            RamInit::Poison | RamInit::Const => {}
        }
        s
    }

    pub fn construct_const(rdw: Rdw, contents: [Bits<W>; DEPTH]) -> Self {
        let mut s = Self::construct_with(rdw, RamInit::Zero);
        s.init = RamInit::Const;
        let mut i = 0usize;
        while i < DEPTH {
            s.mem[i] = contents[i];
            i += 1;
        }
        s
    }
}

#[cl_impl]
impl<const W: usize, const DEPTH: usize, const LANES: usize, const LATENCY: usize>
    Ram1r1wCL<W, DEPTH, LANES, LATENCY>
{
    /// Read claim for this cycle (address only).
    #[callee(vis = bypass)]
    pub fn read(&mut self, addr: u32) {
        assert!((addr as usize) < DEPTH, "Ram1r1wCL read address out of range");
        self.read_req.set(addr);
    }

    /// Masked write claim for this cycle.
    #[callee(vis = bypass)]
    pub fn write(&mut self, req: RamWrite<W, LANES>) {
        assert!(
            (req.addr as usize) < DEPTH,
            "Ram1r1wCL write address out of range"
        );
        self.write_req.set(req);
    }

    #[callee]
    pub fn rvalid(&self) -> bool {
        self.resp_valid[LATENCY - 1]
    }

    /// Held last response word; meaningful when `rvalid()`.
    #[callee]
    pub fn rdata(&self) -> Bits<W> {
        self.last_hold
    }

    #[callee(rdy = self.resp_valid[LATENCY - 1])]
    pub fn resp(&self) -> Bits<W> {
        self.resp_data[LATENCY - 1]
    }

    #[once]
    pub fn advance(&mut self) {
        let rd = self.read_req.try_consume();
        let wr = self.write_req.try_consume();
        let mut sample: Option<Bits<W>> = None;
        if let Some(addr) = rd {
            if self.rdw == Rdw::NoChange && wr.is_some() {
                // Response suppressed; rdata() holds.
            } else {
                let mut out = self.mem[addr as usize];
                let mut fmask = Bits::<LANES>::ZERO;
                if self.rdw == Rdw::New {
                    if let Some(w) = wr {
                        if w.addr == addr {
                            out = pure::merge(out, w.data, w.mask);
                            fmask = w.mask;
                        }
                    }
                }
                assert!(
                    pure::covered(self.lane_valid[addr as usize], fmask),
                    "Ram1r1wCL read of unwritten (poison) location"
                );
                sample = Some(out);
            }
        }
        if let Some(w) = wr {
            self.apply.set(w);
        }
        if let Some(d) = sample {
            self.sample.set(d);
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Shift the registered response chain; the tail slot
        // is presented this cycle, expiring at the next shift.
        let sampled = self.sample.try_consume();
        let mut i = LATENCY - 1;
        while i > 0 {
            self.resp_data[i] = self.resp_data[i - 1];
            self.resp_valid[i] = self.resp_valid[i - 1];
            if i == LATENCY - 1 && self.resp_valid[i] {
                self.last_hold = self.resp_data[i];
            }
            i -= 1;
        }
        if let Some(d) = sampled {
            self.resp_data[0] = d;
            self.resp_valid[0] = true;
            if LATENCY == 1 {
                self.last_hold = d;
            }
        } else {
            self.resp_valid[0] = false;
        }
        if let Some(w) = self.apply.try_consume() {
            let a = w.addr as usize;
            self.mem[a] = pure::merge(self.mem[a], w.data, w.mask);
            let mut lane = 0usize;
            while lane < LANES {
                if w.mask.get(lane) {
                    self.lane_valid[a][lane] = true;
                }
                lane += 1;
            }
        }
    }
}

// ============================ Ram2rwCL ============================

/// Synchronous true dual-port RAM (prim_ram_2p same-clock /
/// tc_sram NumPorts=2 shape): two read-or-write access claims
/// per cycle, per-port response `LATENCY` cycles after a read
/// access. Transparency is per read port (`rdw0` governs port
/// 0's read against port 1's write, `rdw1` vice versa; a port
/// never reads and writes in the same cycle). Same-address dual
/// writes follow `ww` (default `HighWins`, tc_sram per-lane;
/// `AssertNever` is the prim_ram_2p contract, checked in the
/// advance block the cycle the claims are made). Response
/// chains and write staging as in `SyncRam1rwCL`.
#[cl_component(synth)]
pub struct Ram2rwCL<const W: usize, const DEPTH: usize, const LANES: usize, const LATENCY: usize> {
    #[state(default = [Bits::<W>::ZERO; DEPTH])]
    pub mem: [Bits<W>; DEPTH],
    #[state(default = [[false; LANES]; DEPTH])]
    pub lane_valid: [[bool; LANES]; DEPTH],
    #[pending(vis = bypass)]
    pub req0: Pending<RamAccess<W, LANES>>,
    #[pending(vis = bypass)]
    pub req1: Pending<RamAccess<W, LANES>>,
    #[pending(vis = bypass)]
    pub apply0: Pending<RamWrite<W, LANES>>,
    #[pending(vis = bypass)]
    pub apply1: Pending<RamWrite<W, LANES>>,
    #[state(default = [Bits::<W>::ZERO; LATENCY])]
    pub resp0_data: [Bits<W>; LATENCY],
    #[state(default = [false; LATENCY])]
    pub resp0_valid: [bool; LATENCY],
    #[state(default = Bits::<W>::ZERO)]
    pub last_hold0: Bits<W>,
    #[pending(vis = pipe)]
    pub sample0: Pending<Bits<W>>,
    #[state(default = [Bits::<W>::ZERO; LATENCY])]
    pub resp1_data: [Bits<W>; LATENCY],
    #[state(default = [false; LATENCY])]
    pub resp1_valid: [bool; LATENCY],
    #[state(default = Bits::<W>::ZERO)]
    pub last_hold1: Bits<W>,
    #[pending(vis = pipe)]
    pub sample1: Pending<Bits<W>>,
    pub rdw0: Rdw,
    pub rdw1: Rdw,
    pub ww: Ww,
    pub init: RamInit,
}

impl<const W: usize, const DEPTH: usize, const LANES: usize, const LATENCY: usize>
    Ram2rwCL<W, DEPTH, LANES, LATENCY>
{
    /// `Rdw::Old` both ports + `Ww::HighWins` + `RamInit::Poison`.
    pub fn construct() -> Self {
        Self::construct_with(Rdw::Old, Rdw::Old, Ww::HighWins, RamInit::Poison)
    }

    pub fn construct_with(rdw0: Rdw, rdw1: Rdw, ww: Ww, init: RamInit) -> Self {
        check_geom::<W, DEPTH, LANES>();
        assert!(LATENCY >= 1, "Ram2rwCL LATENCY must be >= 1");
        assert!(
            init != RamInit::Const,
            "Ram2rwCL: RamInit::Const requires construct_const"
        );
        let mut s = Self::cl_new(rdw0, rdw1, ww, init);
        match init {
            RamInit::Zero => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.lane_valid[i] = [true; LANES];
                    i += 1;
                }
            }
            RamInit::Ones => {
                let mut i = 0usize;
                while i < DEPTH {
                    s.mem[i] = Bits::<W>::ONES;
                    s.lane_valid[i] = [true; LANES];
                    i += 1;
                }
            }
            RamInit::Poison | RamInit::Const => {}
        }
        s
    }

    pub fn construct_const(
        rdw0: Rdw,
        rdw1: Rdw,
        ww: Ww,
        contents: [Bits<W>; DEPTH],
    ) -> Self {
        let mut s = Self::construct_with(rdw0, rdw1, ww, RamInit::Zero);
        s.init = RamInit::Const;
        let mut i = 0usize;
        while i < DEPTH {
            s.mem[i] = contents[i];
            i += 1;
        }
        s
    }
}

#[cl_impl]
impl<const W: usize, const DEPTH: usize, const LANES: usize, const LATENCY: usize>
    Ram2rwCL<W, DEPTH, LANES, LATENCY>
{
    #[callee(vis = bypass)]
    pub fn access0(&mut self, req: RamAccess<W, LANES>) {
        assert!(
            (req.addr as usize) < DEPTH,
            "Ram2rwCL access0 address out of range"
        );
        self.req0.set(req);
    }

    #[callee(vis = bypass)]
    pub fn access1(&mut self, req: RamAccess<W, LANES>) {
        assert!(
            (req.addr as usize) < DEPTH,
            "Ram2rwCL access1 address out of range"
        );
        self.req1.set(req);
    }

    #[callee]
    pub fn rvalid0(&self) -> bool {
        self.resp0_valid[LATENCY - 1]
    }

    /// Held last port-0 response; meaningful when `rvalid0()`.
    #[callee]
    pub fn rdata0(&self) -> Bits<W> {
        self.last_hold0
    }

    #[callee(rdy = self.resp0_valid[LATENCY - 1])]
    pub fn resp0(&self) -> Bits<W> {
        self.resp0_data[LATENCY - 1]
    }

    #[callee]
    pub fn rvalid1(&self) -> bool {
        self.resp1_valid[LATENCY - 1]
    }

    /// Held last port-1 response; meaningful when `rvalid1()`.
    #[callee]
    pub fn rdata1(&self) -> Bits<W> {
        self.last_hold1
    }

    #[callee(rdy = self.resp1_valid[LATENCY - 1])]
    pub fn resp1(&self) -> Bits<W> {
        self.resp1_data[LATENCY - 1]
    }

    #[once]
    pub fn advance(&mut self) {
        let a0 = self.req0.try_consume();
        let a1 = self.req1.try_consume();
        if self.ww == Ww::AssertNever {
            if let (Some(x), Some(y)) = (a0, a1) {
                assert!(
                    !(x.write && y.write && x.addr == y.addr),
                    "Ram2rwCL same-address dual write under Ww::AssertNever"
                );
            }
        }
        // Sample both reads against pre-write state (plus New
        // forwarding from the other port's write claim).
        let mut sample0: Option<Bits<W>> = None;
        if let Some(a) = a0 {
            if a.write {
                self.apply0.set(RamWrite {
                    addr: a.addr,
                    data: a.data,
                    mask: a.mask,
                });
            } else {
                let other_write = match a1 {
                    Some(b) => b.write,
                    None => false,
                };
                if self.rdw0 == Rdw::NoChange && other_write {
                    // Response suppressed; rdata0() holds.
                } else {
                    let mut out = self.mem[a.addr as usize];
                    let mut fmask = Bits::<LANES>::ZERO;
                    if self.rdw0 == Rdw::New {
                        if let Some(b) = a1 {
                            if b.write && b.addr == a.addr {
                                out = pure::merge(out, b.data, b.mask);
                                fmask = b.mask;
                            }
                        }
                    }
                    assert!(
                        pure::covered(self.lane_valid[a.addr as usize], fmask),
                        "Ram2rwCL port0 read of unwritten (poison) location"
                    );
                    sample0 = Some(out);
                }
            }
        }
        let mut sample1: Option<Bits<W>> = None;
        if let Some(a) = a1 {
            if a.write {
                self.apply1.set(RamWrite {
                    addr: a.addr,
                    data: a.data,
                    mask: a.mask,
                });
            } else {
                let other_write = match a0 {
                    Some(b) => b.write,
                    None => false,
                };
                if self.rdw1 == Rdw::NoChange && other_write {
                    // Response suppressed; rdata1() holds.
                } else {
                    let mut out = self.mem[a.addr as usize];
                    let mut fmask = Bits::<LANES>::ZERO;
                    if self.rdw1 == Rdw::New {
                        if let Some(b) = a0 {
                            if b.write && b.addr == a.addr {
                                out = pure::merge(out, b.data, b.mask);
                                fmask = b.mask;
                            }
                        }
                    }
                    assert!(
                        pure::covered(self.lane_valid[a.addr as usize], fmask),
                        "Ram2rwCL port1 read of unwritten (poison) location"
                    );
                    sample1 = Some(out);
                }
            }
        }
        if let Some(d) = sample0 {
            self.sample0.set(d);
        }
        if let Some(d) = sample1 {
            self.sample1.set(d);
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        // Shift the registered response chain; the tail slot
        // is presented this cycle, expiring at the next shift.
        let sampled = self.sample0.try_consume();
        let mut i = LATENCY - 1;
        while i > 0 {
            self.resp0_data[i] = self.resp0_data[i - 1];
            self.resp0_valid[i] = self.resp0_valid[i - 1];
            if i == LATENCY - 1 && self.resp0_valid[i] {
                self.last_hold0 = self.resp0_data[i];
            }
            i -= 1;
        }
        if let Some(d) = sampled {
            self.resp0_data[0] = d;
            self.resp0_valid[0] = true;
            if LATENCY == 1 {
                self.last_hold0 = d;
            }
        } else {
            self.resp0_valid[0] = false;
        }
        // Shift the registered response chain; the tail slot
        // is presented this cycle, expiring at the next shift.
        let sampled1 = self.sample1.try_consume();
        let mut i = LATENCY - 1;
        while i > 0 {
            self.resp1_data[i] = self.resp1_data[i - 1];
            self.resp1_valid[i] = self.resp1_valid[i - 1];
            if i == LATENCY - 1 && self.resp1_valid[i] {
                self.last_hold1 = self.resp1_data[i];
            }
            i -= 1;
        }
        if let Some(d) = sampled1 {
            self.resp1_data[0] = d;
            self.resp1_valid[0] = true;
            if LATENCY == 1 {
                self.last_hold1 = d;
            }
        } else {
            self.resp1_valid[0] = false;
        }
        let w0 = self.apply0.try_consume();
        let w1 = self.apply1.try_consume();
        // Apply the losing port first so the winner's lanes
        // overwrite (per-lane merge).
        let (first, second) = if self.ww == Ww::LowWins {
            (w1, w0)
        } else {
            (w0, w1)
        };
        if let Some(w) = first {
            let a = w.addr as usize;
            self.mem[a] = pure::merge(self.mem[a], w.data, w.mask);
            let mut lane = 0usize;
            while lane < LANES {
                if w.mask.get(lane) {
                    self.lane_valid[a][lane] = true;
                }
                lane += 1;
            }
        }
        if let Some(w) = second {
            let a = w.addr as usize;
            self.mem[a] = pure::merge(self.mem[a], w.data, w.mask);
            let mut lane = 0usize;
            while lane < LANES {
                if w.mask.get(lane) {
                    self.lane_valid[a][lane] = true;
                }
                lane += 1;
            }
        }
    }
}
