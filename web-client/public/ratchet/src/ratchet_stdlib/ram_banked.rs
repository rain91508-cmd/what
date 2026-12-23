//! Banked / tiled / replicated RAM wrappers and macro blackbox
//! shells (RAM census tranche items 7-10).
//!
//! # Sources and attribution (file level)
//!
//! SPDX-License-Identifier: MIT OR Apache-2.0 (authored
//! composition; upstream constructions attributed below, no
//! upstream code transliterated).
//!
//! Authored CL compositions informed by the following upstream
//! constructions (semantics re-derived for the CL contract below;
//! no upstream code transliterated line for line):
//!
//! - Item 7a address-interleave banking: PULP `axi`
//!   `src/axi_to_mem_banked.sv` (ETH Zurich / University of
//!   Bologna, Solderpad Hardware License v0.51, Apache-2.0
//!   election per repo LICENSE): pow2 banks, bank bits are the
//!   low word-address bits above the byte offset, parallel
//!   accesses iff they hit different banks, same-bank accesses
//!   backpressured, response select delayed by the memory
//!   latency.
//! - Item 7b width-split banking: PULP common_cells
//!   `cc_mem_to_banks{,_detailed}` (SHL-0.51 as above): one
//!   logical port split over banks by data-width slicing, byte
//!   strobes sliced per bank, responses joined.
//! - Item 8 depth tiling: lowRISC OpenTitan `prim_ram_1p_adv`
//!   (Apache-2.0) `InstDepth` tiling: high address bits select
//!   the tile instance, the select is flopped and muxes the
//!   read data one cycle later.
//! - Item 9 replicated / LVT multi-port: CVA6
//!   `core/ariane_regfile_fpga.sv` (SHL-0.51 / Berkeley-SiFive
//!   notices in tree): one storage copy per write port plus a
//!   per-entry live-value selector recording which copy holds
//!   the current value; reads mux by the selector. (The census
//!   found no named LVT in open libraries; this is that shape.)
//! - Item 10 macro shell: OpenRAM / sky130 SRAM macro reality
//!   (BSD-3-Clause compiler; Apache-2.0 PDK macros) and the
//!   `tc_sram_blackbox` / prim `cfg` pattern (SHL-0.51 /
//!   Apache-2.0): physical macros are 1RW or 1RW+1R (not
//!   1R1W/2R1W), byte write granularity, functional array twin
//!   for simulation/formal, blackbox shell with an impl-key
//!   sideband for synthesis macro mapping.
//!
//! # Assumption (parallel stream A)
//!
//! The core RAM primitive (tranche items 1-6) is landing in a
//! parallel stream. These wrappers are therefore self-contained:
//! storage is a partitioned `#[state]` array inside each wrapper
//! (bank/tile/lane/copy partition is logical state layout, the
//! same partition a sub-RAM composition would have), not a
//! caller-interface composition over a primitive that does not
//! exist yet in this tree. Integration may re-express the
//! partitions as subcomponents without changing the contracts
//! below; the observable contract is the deliverable.
//!
//! # Common contract (items 7, 8, 10; item 9 differs, see below)
//!
//! - One request = `RamReq { addr, we, wdata, wmask }`, word
//!   addressed, 64-bit word, byte-enable mask (bit i gates byte
//!   lane i). `req` is a req/gnt callee: it returns `true` iff
//!   granted this cycle. Not granted (bank conflict, response
//!   slot occupied, second request on the same port in one
//!   cycle) = retry next cycle; nothing is queued internally.
//! - Latency 1: a request granted in cycle N produces its
//!   response in cycle N+1. `rsp(..) -> Option<u64>` peeks the
//!   response slot (`Some(data)` for a read, `Some(0)` as a
//!   write ack, `None` when empty); `rsp_take(..)` frees the
//!   slot at the cycle edge, so a new request may be granted in
//!   the take cycle and its response replaces the taken one.
//!   Responses hold until taken (no silent overwrite).
//! - Read-during-write is read-first (old data) everywhere,
//!   including cross-port same-address on the 1RW1R shell.
//!   Same-cycle write-write to one address is impossible by
//!   construction (bank conflict / single RW port), except
//!   item 9 where the higher write port wins (below).
//! - Addresses wrap modulo `DEPTH` (documented deviation from
//!   upstream asserts; callers pass in-range addresses).
//!   Contents reset to zero (explicit init choice; no Poison
//!   form in this tranche).
//! - Item 9 is a regfile shape: asynchronous (combinational)
//!   reads of registered state, synchronous writes. A write in
//!   cycle N is visible to reads from cycle N+1; a read in the
//!   write cycle returns the old value. Two write ports, each
//!   with its own storage copy; the per-entry selector flips to
//!   the writing port. Same-cycle same-address writes on both
//!   ports: port B (higher) wins, selector = B. `ZERO_REG`
//!   hardwires entry 0 to zero (writes ignored), CVA6/Ibex
//!   regfile style.
//!
//! # Judge
//!
//! Golden-model judge (recorded): directed tests for bank
//! conflict grant/deny, parallel different-bank access,
//! width-split lane masking, tile select across back-to-back
//! reads, LVT write visibility / selector flip / WW priority,
//! and macro shell vs synth twin trace equivalence, plus
//! seeded-randomized golden cross-checks for every component
//! (`tests/ram_banked.rs`). No SV replay: upstream forms are
//! bus adapters / FPGA regfile / macro shells whose wire
//! protocols do not map cycle-for-cycle onto the req/gnt +
//! response-slot contract; the census mapping notes are the
//! spec. Formal small-depth miter against a flat golden RAM is
//! the natural follow-up once stream A's primitive lands.

use ratchet::{cl_component, cl_impl, ClTrace, Pending};

/// One RAM request (word address, byte-enable mask).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct RamReq {
    pub addr: u32,
    pub we: bool,
    pub wdata: u64,
    pub wmask: u8,
}

impl RamReq {
    pub fn read(addr: u32) -> Self {
        RamReq {
            addr,
            we: false,
            wdata: 0,
            wmask: 0,
        }
    }
    pub fn write(addr: u32, wdata: u64, wmask: u8) -> Self {
        RamReq {
            addr,
            we: true,
            wdata,
            wmask,
        }
    }
}

/// Read-only port request (macro 1RW1R second port).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct RamReadReq {
    pub addr: u32,
}

#[ratchet::cl_pure]
pub mod pure {
    /// Byte-mask merge: lanes with mask bit set take `wdata`.
    pub fn merge_mask(old: u64, wdata: u64, wmask: u8) -> u64 {
        let mut out = old;
        let mut i = 0u32;
        while i < 8 {
            if wmask.wrapping_shr(i) & 1 == 1 {
                let sh = i * 8;
                out = (out & !0xffu64.wrapping_shl(sh)) | (wdata & 0xffu64.wrapping_shl(sh));
            }
            i += 1;
        }
        out
    }

    /// Interleave bank index: low word-address bits.
    pub fn bank_of(addr: u32, banks: u32) -> u32 {
        addr & (banks - 1)
    }

    /// Depth-tile index: high address bits.
    pub fn tile_of(addr: u32, tile_depth: u32) -> u32 {
        addr / tile_depth
    }
}

// ===================== item 7a: address-interleave banked =====================

/// Two RW ports over `BANKS` interleaved banks (bank = low
/// address bits). Parallel grants iff different banks; on a
/// same-bank conflict port 0 has fixed priority and port 1 is
/// not granted (`req` returns `false`, retry next cycle).
#[cl_component(synth)]
pub struct BankedRamCL<const BANKS: usize, const DEPTH: usize> {
    #[state(default = [0; DEPTH])]
    pub mem: [u64; DEPTH],
    #[pending(vis = bypass)]
    pub req_p: Vec<Pending<RamReq>>,
    #[pending(vis = bypass)]
    pub take_p: Vec<Pending<()>>,
    #[state(default = [false; 2])]
    pub rsp_valid: [bool; 2],
    #[state(default = [0; 2])]
    pub rsp_data: [u64; 2],
}

impl<const BANKS: usize, const DEPTH: usize> BankedRamCL<BANKS, DEPTH> {
    pub fn construct() -> Self {
        assert!(
            BANKS >= 2 && BANKS.is_power_of_two(),
            "BANKS must be a power of two >= 2"
        );
        assert!(
            DEPTH % BANKS == 0 && DEPTH >= BANKS,
            "DEPTH must be a multiple of BANKS"
        );
        let mut s = Self::cl_new();
        s.req_p = (0..2).map(|_| Pending::new()).collect();
        s.take_p = (0..2).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<const BANKS: usize, const DEPTH: usize> BankedRamCL<BANKS, DEPTH> {
    /// Req/gnt: `true` iff granted. Denied on same-bank conflict
    /// with the other port's grant this cycle, occupied response
    /// slot (not being taken), or a second request this cycle.
    #[callee(family, vis = bypass)]
    pub fn req(&mut self, idx: usize, r: RamReq) -> bool {
        if idx >= 2 || self.req_p[idx].valid() {
            return false;
        }
        if self.rsp_valid[idx] && !self.take_p[idx].valid() {
            return false;
        }
        // Fixed priority: port 0 wins a same-bank conflict.
        // Only port 1 inspects port 0 pending request, which
        // also gives the derived schedule its order (port 0
        // sequenced before port 1); a symmetric check would
        // be a combinational schedule cycle.
        if idx == 1
            && self.req_p[0].valid()
            && pure::bank_of(self.req_p[0].peek().addr, BANKS as u32)
                == pure::bank_of(r.addr, BANKS as u32)
        {
            return false;
        }
        self.req_p[idx].set(r);
        true
    }

    #[callee(family)]
    pub fn rsp(&self, idx: usize) -> Option<u64> {
        if idx < 2 && self.rsp_valid[idx] {
            Some(self.rsp_data[idx])
        } else {
            None
        }
    }

    #[callee(family, vis = bypass)]
    pub fn rsp_take(&mut self, idx: usize) {
        if idx < 2 && !self.take_p[idx].valid() {
            self.take_p[idx].set(());
        }
    }

    #[commit]
    pub fn up(&mut self) {
        // Capture reads before any write commits (read-first).
        let mut cap = [0u64; 2];
        let mut p = 0usize;
        while p < 2 {
            if self.take_p[p].valid() {
                self.take_p[p].consume();
                self.rsp_valid[p] = false;
            }
            if self.req_p[p].valid() && !self.req_p[p].peek().we {
                cap[p] = self.mem[(self.req_p[p].peek().addr as usize) % DEPTH];
            }
            p += 1;
        }
        let mut q = 0usize;
        while q < 2 {
            if self.req_p[q].valid() {
                let r = self.req_p[q].consume();
                let a = (r.addr as usize) % DEPTH;
                if r.we {
                    self.mem[a] = pure::merge_mask(self.mem[a], r.wdata, r.wmask);
                    self.rsp_data[q] = 0;
                } else {
                    self.rsp_data[q] = cap[q];
                }
                self.rsp_valid[q] = true;
            }
            q += 1;
        }
    }
}

// ===================== item 7b: width-split banked =====================

/// One RW port split by width over `LANES` byte-lane banks
/// (lane bank i holds byte i of every word; `LANES <= 8`, bytes
/// at or above `LANES` read zero and ignore writes). A write
/// touches exactly the lane banks whose mask bit is set; the
/// joined response is the reassembled word.
#[cl_component(synth)]
pub struct WidthSplitRamCL<const LANES: usize, const DEPTH: usize> {
    #[state(default = [[0; DEPTH]; LANES])]
    pub lanes: [[u8; DEPTH]; LANES],
    #[pending(vis = bypass)]
    pub req_p: Pending<RamReq>,
    #[pending(vis = bypass)]
    pub take_p: Pending<()>,
    #[state(default = false)]
    pub rsp_valid: bool,
    #[state(default = 0)]
    pub rsp_data: u64,
}

impl<const LANES: usize, const DEPTH: usize> WidthSplitRamCL<LANES, DEPTH> {
    pub fn construct() -> Self {
        assert!(LANES >= 1 && LANES <= 8, "LANES must be in 1..=8");
        assert!(DEPTH >= 1, "DEPTH must be >= 1");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const LANES: usize, const DEPTH: usize> WidthSplitRamCL<LANES, DEPTH> {
    #[callee(vis = bypass)]
    pub fn req(&mut self, r: RamReq) -> bool {
        if self.req_p.valid() || (self.rsp_valid && !self.take_p.valid()) {
            return false;
        }
        self.req_p.set(r);
        true
    }

    #[callee]
    pub fn rsp(&self) -> Option<u64> {
        if self.rsp_valid {
            Some(self.rsp_data)
        } else {
            None
        }
    }

    #[callee(vis = bypass)]
    pub fn rsp_take(&mut self) {
        if !self.take_p.valid() {
            self.take_p.set(());
        }
    }

    #[commit]
    pub fn up(&mut self) {
        if self.take_p.valid() {
            self.take_p.consume();
            self.rsp_valid = false;
        }
        if self.req_p.valid() {
            let r = self.req_p.consume();
            let a = (r.addr as usize) % DEPTH;
            if r.we {
                let mut i = 0usize;
                while i < LANES {
                    if r.wmask.wrapping_shr(i as u32) & 1 == 1 {
                        self.lanes[i][a] = r.wdata.wrapping_shr((i * 8) as u32) as u8;
                    }
                    i += 1;
                }
                self.rsp_data = 0;
            } else {
                let mut word = 0u64;
                let mut i = 0usize;
                while i < LANES {
                    word |= (self.lanes[i][a] as u64).wrapping_shl((i * 8) as u32);
                    i += 1;
                }
                self.rsp_data = word;
            }
            self.rsp_valid = true;
        }
    }
}

// ===================== item 8: depth-tiled =====================

/// One RW port over depth tiles of `TILE_DEPTH` words each
/// (tile = high address bits, prim_ram_1p_adv `InstDepth`
/// shape). The tile select is flopped with the response:
/// `rsp_tile()` reports which tile produced the current
/// response, so back-to-back reads of different tiles mux by
/// the registered select, never the live address.
#[cl_component(synth)]
pub struct TiledRamCL<const TILE_DEPTH: usize, const DEPTH: usize> {
    #[state(default = [0; DEPTH])]
    pub mem: [u64; DEPTH],
    #[pending(vis = bypass)]
    pub req_p: Pending<RamReq>,
    #[pending(vis = bypass)]
    pub take_p: Pending<()>,
    #[state(default = false)]
    pub rsp_valid: bool,
    #[state(default = 0)]
    pub rsp_data: u64,
    #[state(default = 0)]
    pub rsp_tile_q: u32,
}

impl<const TILE_DEPTH: usize, const DEPTH: usize> TiledRamCL<TILE_DEPTH, DEPTH> {
    pub fn construct() -> Self {
        assert!(
            TILE_DEPTH >= 1 && DEPTH % TILE_DEPTH == 0,
            "TILE_DEPTH must divide DEPTH"
        );
        assert!(DEPTH / TILE_DEPTH >= 2, "need at least two tiles");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const TILE_DEPTH: usize, const DEPTH: usize> TiledRamCL<TILE_DEPTH, DEPTH> {
    #[callee(vis = bypass)]
    pub fn req(&mut self, r: RamReq) -> bool {
        if self.req_p.valid() || (self.rsp_valid && !self.take_p.valid()) {
            return false;
        }
        self.req_p.set(r);
        true
    }

    #[callee]
    pub fn rsp(&self) -> Option<u64> {
        if self.rsp_valid {
            Some(self.rsp_data)
        } else {
            None
        }
    }

    /// Flopped tile select belonging to the current response.
    #[callee]
    pub fn rsp_tile(&self) -> u32 {
        self.rsp_tile_q
    }

    #[callee(vis = bypass)]
    pub fn rsp_take(&mut self) {
        if !self.take_p.valid() {
            self.take_p.set(());
        }
    }

    #[commit]
    pub fn up(&mut self) {
        if self.take_p.valid() {
            self.take_p.consume();
            self.rsp_valid = false;
        }
        if self.req_p.valid() {
            let r = self.req_p.consume();
            let a = (r.addr as usize) % DEPTH;
            // Select flops alongside the data it muxes.
            self.rsp_tile_q = pure::tile_of(a as u32, TILE_DEPTH as u32);
            if r.we {
                self.mem[a] = pure::merge_mask(self.mem[a], r.wdata, r.wmask);
                self.rsp_data = 0;
            } else {
                self.rsp_data = self.mem[a];
            }
            self.rsp_valid = true;
        }
    }
}

// ===================== item 9: replicated / LVT =====================

/// Replicated multi-port regfile RAM (CVA6 FPGA shape): one
/// storage copy per write port (A = 0, B = 1), per-entry
/// live-value selector `lvt` naming the copy that holds the
/// current value, two asynchronous read ports muxing by the
/// selector. Writes are full-word (regfile shape; no mask).
#[cl_component(synth)]
pub struct ReplicatedRamCL<const DEPTH: usize, const ZERO_REG: bool> {
    #[state(default = [0; DEPTH])]
    pub copy_a: [u64; DEPTH],
    #[state(default = [0; DEPTH])]
    pub copy_b: [u64; DEPTH],
    #[state(default = [0; DEPTH])]
    pub lvt: [u32; DEPTH],
    #[pending(vis = bypass)]
    pub wr_p: Vec<Pending<RamReq>>,
}

impl<const DEPTH: usize, const ZERO_REG: bool> ReplicatedRamCL<DEPTH, ZERO_REG> {
    pub fn construct() -> Self {
        assert!(DEPTH >= 2, "DEPTH must be >= 2");
        let mut s = Self::cl_new();
        s.wr_p = (0..2).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<const DEPTH: usize, const ZERO_REG: bool> ReplicatedRamCL<DEPTH, ZERO_REG> {
    /// Write port `idx` (0 = A, 1 = B). Returns `false` on a
    /// second write on the same port in one cycle. Entry 0
    /// writes are dropped when `ZERO_REG` (still granted).
    #[callee(family, vis = bypass)]
    pub fn write(&mut self, idx: usize, r: RamReq) -> bool {
        if idx >= 2 || self.wr_p[idx].valid() {
            return false;
        }
        // Full-word write; r.we/r.wmask ignored (regfile shape).
        self.wr_p[idx].set(RamReq {
            addr: r.addr,
            we: true,
            wdata: r.wdata,
            wmask: 0xff,
        });
        true
    }

    /// Async read port A: combinational on registered state;
    /// a same-cycle write is not visible (old data).
    #[callee]
    pub fn read_a(&self, addr: u32) -> u64 {
        let a = (addr as usize) % DEPTH;
        if ZERO_REG && a == 0 {
            0
        } else if self.lvt[a] == 0 {
            self.copy_a[a]
        } else {
            self.copy_b[a]
        }
    }

    /// Async read port B: same selector mux as port A.
    #[callee]
    pub fn read_b(&self, addr: u32) -> u64 {
        let a = (addr as usize) % DEPTH;
        if ZERO_REG && a == 0 {
            0
        } else if self.lvt[a] == 0 {
            self.copy_a[a]
        } else {
            self.copy_b[a]
        }
    }

    /// Which copy is live for `addr` (0 = A, 1 = B); exposed so
    /// tests/integrators can observe selector flips directly.
    #[callee]
    pub fn live_copy(&self, addr: u32) -> u32 {
        self.lvt[(addr as usize) % DEPTH]
    }

    #[commit]
    pub fn up(&mut self) {
        // Port order A then B: same-cycle same-address WW is
        // won by B, selector included (documented priority).
        let mut p = 0usize;
        while p < 2 {
            if self.wr_p[p].valid() {
                let r = self.wr_p[p].consume();
                let a = (r.addr as usize) % DEPTH;
                if !(ZERO_REG && a == 0) {
                    if p == 0 {
                        self.copy_a[a] = r.wdata;
                    } else {
                        self.copy_b[a] = r.wdata;
                    }
                    self.lvt[a] = p as u32;
                }
            }
            p += 1;
        }
    }
}

// ===================== item 10: macro blackbox shells =====================
//
// Port reality pinned to physical macros: 1RW and 1RW+1R only
// (sky130/OpenRAM shape), byte write granularity, latency 1,
// read-first. The blackbox body is the functional twin used in
// simulation; synthesis replaces it with the macro named by
// `impl_key` (tc_sram ImplKey / prim cfg sideband analogue).
// `MacroRam* TwinCL` is the identical contract as a synth
// component; tests prove shell/twin trace equivalence so the
// twin can stand in for the shell in formal/synth flows.

macro_rules! macro_ram_1rw {
    ($name:ident, $mark:ident) => {
        #[cl_component($mark)]
        pub struct $name<const DEPTH: usize> {
            #[state(default = [0; DEPTH])]
            pub mem: [u64; DEPTH],
            #[pending(vis = bypass)]
            pub req_p: Pending<RamReq>,
            #[pending(vis = bypass)]
            pub take_p: Pending<()>,
            #[state(default = false)]
            pub rsp_valid: bool,
            #[state(default = 0)]
            pub rsp_data: u64,
            /// Macro-mapping sideband (ImplKey analogue); opaque
            /// to the functional twin.
            pub impl_key: u32,
        }

        impl<const DEPTH: usize> $name<DEPTH> {
            pub fn construct(impl_key: u32) -> Self {
                assert!(DEPTH >= 1, "DEPTH must be >= 1");
                Self::cl_new(impl_key)
            }
        }

        #[cl_impl]
        impl<const DEPTH: usize> $name<DEPTH> {
            #[callee(vis = bypass)]
            pub fn req(&mut self, r: RamReq) -> bool {
                if self.req_p.valid() || (self.rsp_valid && !self.take_p.valid()) {
                    return false;
                }
                self.req_p.set(r);
                true
            }

            #[callee]
            pub fn rsp(&self) -> Option<u64> {
                if self.rsp_valid {
                    Some(self.rsp_data)
                } else {
                    None
                }
            }

            #[callee(vis = bypass)]
            pub fn rsp_take(&mut self) {
                if !self.take_p.valid() {
                    self.take_p.set(());
                }
            }

            #[commit]
            pub fn up(&mut self) {
                if self.take_p.valid() {
                    self.take_p.consume();
                    self.rsp_valid = false;
                }
                if self.req_p.valid() {
                    let r = self.req_p.consume();
                    let a = (r.addr as usize) % DEPTH;
                    if r.we {
                        self.mem[a] = pure::merge_mask(self.mem[a], r.wdata, r.wmask);
                        self.rsp_data = 0;
                    } else {
                        self.rsp_data = self.mem[a];
                    }
                    self.rsp_valid = true;
                }
            }
        }
    };
}

macro_ram_1rw!(MacroRam1rwCL, blackbox);
macro_ram_1rw!(MacroRam1rwTwinCL, synth);

macro_rules! macro_ram_1rw1r {
    ($name:ident, $mark:ident) => {
        #[cl_component($mark)]
        pub struct $name<const DEPTH: usize> {
            #[state(default = [0; DEPTH])]
            pub mem: [u64; DEPTH],
            #[pending(vis = bypass)]
            pub rw_p: Pending<RamReq>,
            #[pending(vis = bypass)]
            pub r_p: Pending<RamReadReq>,
            #[pending(vis = bypass)]
            pub take_p: Vec<Pending<()>>,
            #[state(default = [false; 2])]
            pub rsp_valid: [bool; 2],
            #[state(default = [0; 2])]
            pub rsp_data: [u64; 2],
            /// Macro-mapping sideband (ImplKey analogue).
            pub impl_key: u32,
        }

        impl<const DEPTH: usize> $name<DEPTH> {
            pub fn construct(impl_key: u32) -> Self {
                assert!(DEPTH >= 1, "DEPTH must be >= 1");
                let mut s = Self::cl_new(impl_key);
                s.take_p = (0..2).map(|_| Pending::new()).collect();
                s
            }
        }

        #[cl_impl]
        impl<const DEPTH: usize> $name<DEPTH> {
            /// RW port (response slot 0).
            #[callee(vis = bypass)]
            pub fn req_rw(&mut self, r: RamReq) -> bool {
                if self.rw_p.valid() || (self.rsp_valid[0] && !self.take_p[0].valid()) {
                    return false;
                }
                self.rw_p.set(r);
                true
            }

            /// Read-only port (response slot 1). Same-cycle
            /// same-address RW write: read returns old data.
            #[callee(vis = bypass)]
            pub fn req_r(&mut self, r: RamReadReq) -> bool {
                if self.r_p.valid() || (self.rsp_valid[1] && !self.take_p[1].valid()) {
                    return false;
                }
                self.r_p.set(r);
                true
            }

            #[callee(family)]
            pub fn rsp(&self, idx: usize) -> Option<u64> {
                if idx < 2 && self.rsp_valid[idx] {
                    Some(self.rsp_data[idx])
                } else {
                    None
                }
            }

            #[callee(family, vis = bypass)]
            pub fn rsp_take(&mut self, idx: usize) {
                if idx < 2 && !self.take_p[idx].valid() {
                    self.take_p[idx].set(());
                }
            }

            #[commit]
            pub fn up(&mut self) {
                let mut p = 0usize;
                while p < 2 {
                    if self.take_p[p].valid() {
                        self.take_p[p].consume();
                        self.rsp_valid[p] = false;
                    }
                    p += 1;
                }
                // Capture both reads before the write commits.
                let mut cap_rw = 0u64;
                let mut cap_r = 0u64;
                if self.rw_p.valid() && !self.rw_p.peek().we {
                    cap_rw = self.mem[(self.rw_p.peek().addr as usize) % DEPTH];
                }
                if self.r_p.valid() {
                    cap_r = self.mem[(self.r_p.peek().addr as usize) % DEPTH];
                }
                if self.rw_p.valid() {
                    let r = self.rw_p.consume();
                    let a = (r.addr as usize) % DEPTH;
                    if r.we {
                        self.mem[a] = pure::merge_mask(self.mem[a], r.wdata, r.wmask);
                        self.rsp_data[0] = 0;
                    } else {
                        self.rsp_data[0] = cap_rw;
                    }
                    self.rsp_valid[0] = true;
                }
                if self.r_p.valid() {
                    self.r_p.consume();
                    self.rsp_data[1] = cap_r;
                    self.rsp_valid[1] = true;
                }
            }
        }
    };
}

macro_ram_1rw1r!(MacroRam1rw1rCL, blackbox);
macro_ram_1rw1r!(MacroRam1rw1rTwinCL, synth);
