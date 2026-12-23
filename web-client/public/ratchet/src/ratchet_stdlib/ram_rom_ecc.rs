//! ROM, SECDED/parity ECC RAM, and N:1 SRAM arbiter (RAM tranche
//! items 4-6), translated from OpenTitan `prim`.
//!
//! # Attribution and licensing (file level; not blanket MIT-OR-Apache)
//!
//! - `RomSyncCL` is translated from OpenTitan
//!   `hw/ip/prim_generic/rtl/prim_rom.sv`; `EccRamCL` and
//!   `ParityRamCL` from `hw/ip/prim/rtl/prim_ram_1p_adv.sv` (over
//!   `prim_generic/rtl/prim_ram_1p.sv`); `SramArbiterCL` from
//!   `hw/ip/prim/rtl/prim_sram_arbiter.sv` with the `PPC` arbiter
//!   (`prim_arbiter_ppc.sv` / `prim_leading_one_ppc.sv`), revision
//!   `f23c56c786f4fa53ddcfa3e4bf976edbf3dcc7f7`. The files carry
//!   `Copyright lowRISC contributors (OpenTitan project). Licensed
//!   under the Apache License, Version 2.0`.
//!   SPDX-License-Identifier: Apache-2.0; redistributed under
//!   Apache-2.0 with this notice retained. No MIT grant claimed.
//! - `RomAsyncCL` is the combinational-read ROM form (census item
//!   4 async variant; Chisel `VecInit` / Amaranth init-memory
//!   shape), authored here under the same file-level Apache-2.0
//!   notice for uniformity.
//! - The SECDED encode/decode itself is **not** re-translated
//!   here: it reuses `crc_ecc::pure::ecc_encode` / `ecc_decode`
//!   (PULP `common_cells` `cc_ecc_*`, SHL-0.51 with Apache-2.0
//!   election; see that module's header). This is a stored-
//!   encoding deviation from prim, stated below.
//!
//! # Assumption: core RAM primitive (stream A) not composed
//!
//! The plain sync/async RAM primitive is a parallel stream. These
//! blocks are therefore **self-contained**: each owns its storage
//! array and access pipeline, and `SramArbiterCL` composes with a
//! downstream RAM only through the generic caller interface
//! (`sram_req: Caller<RamReq<W>, ()>` +
//! `sram_rsp: Caller<(), RamRsp<W>>`), which `EccRamCL` /
//! `ParityRamCL` here satisfy directly and a stream-A RAM can
//! satisfy by exposing the same req/rsp callee pair. No stream-A
//! type is named.
//!
//! # Shared req/rsp contract (`RamReq` / `RamRsp`)
//!
//! One request per cycle, always accepted when presented (prim
//! has no `gnt` on the RAM port; the CL encoding accepts one
//! `req` call per cycle, a second same-cycle call is not ready).
//! `write = false` is a read; `wmask` is the full-width bit mask
//! (prim `wmask_i`). A read response is a **one-cycle pulse**
//! `1 + IN_PIPE + OUT_PIPE` cycles after the request cycle
//! (prim input/output pipeline registers; latency 1..=3,
//! back-to-back requests pipeline at one per cycle, no
//! backpressure). Writes produce no response. The response is
//! consumed with `rsp()` in its pulse cycle or it expires
//! (prim `rvalid_o` pulse); `rvalid()` / `rdata()` / `rerror()`
//! query callees expose the prim output signals for the whole
//! pulse cycle, including after `rsp()` has taken the response.
//! `rerror` is prim's 2-bit encoding: bit 1 uncorrectable,
//! bit 0 correctable. Out-of-range addresses (`addr >= DEPTH`)
//! fault by assertion (prim address width wraps / reads X for
//! non-power-of-two depths; neither is offered).
//!
//! Reset is construction state (Ratchet reset tick): pipeline
//! and response registers clear, and ECC/parity storage returns
//! to its zero-initialised contents (see below). Prim reset
//! does not clear SRAM contents; contents surviving reset is
//! **not** promised here. ROM contents are a plain construct
//! field and do survive reset, as in prim.
//!
//! # Item 4: ROM (`RomAsyncCL`, `RomSyncCL`)
//!
//! Contents are fixed at construct (`construct(contents)`), the
//! CL form of prim `MemInitFile` / `$readmemh`; there is no file
//! loading and no write port. `RomSyncCL` is `prim_rom` exactly:
//! `req(addr)` in cycle T, `rvalid` pulse with `rdata =
//! contents[addr]` in cycle T+1, back-to-back requests
//! pipeline, `rdata` **holds** its last value while `!rvalid`
//! (prim updates `rdata_o` only on `req_i`; reset value zero
//! here, X in prim before the first request — masked by
//! `!rvalid`). `cfg_i`/`cfg_o` macro-config sideband is dropped
//! (generic prim ignores it). `RomAsyncCL::read(addr)` is the
//! combinational form: contents visible in the call cycle, no
//! valid signal.
//!
//! # Item 5: ECC / parity RAM (`EccRamCL`, `ParityRamCL`)
//!
//! `prim_ram_1p_adv` with `EnableECC` resp. `EnableParity`,
//! single tile (`InstDepth = Depth`; tiling is census item 8,
//! not here), mubi/alert hardening dropped (no invalid-control
//! encoding in CL; `alert_o` has no counterpart).
//!
//! - **Width quirk (preserved):** the prim header claims ECC
//!   for "32b and 64b wide memories", but the code asserts
//!   `Width inside {16, 32}` (`SecDecWidth_A`) and instantiates
//!   only the 22_16 / 39_32 SECDED codecs. `EccRamCL::construct`
//!   asserts `W == 16 || W == 32` to match the code, not the
//!   header. The underlying `crc_ecc` helpers are width-generic;
//!   lifting the assert is a one-line, deliberate deviation if a
//!   64-bit ECC RAM is ever wanted (stored width then 72).
//! - **Stored encoding deviation:** prim stores inverted Hsiao
//!   SECDED (`prim_secded_inv_*`, check bits above data). Here
//!   the stored word is the `cc_ecc` form flattened as
//!   `{parity, code_word}` (overall parity MSB, Hamming parity
//!   interleaved). Stored widths coincide (22 for W=16, 39 for
//!   W=32) and the functional contract is identical — single-bit
//!   error corrected with `rerror = 2'b01`, overall-parity-bit
//!   error also `2'b01` (prim folds it into correctable),
//!   double-bit error detected uncorrectable `2'b10` with data
//!   passed through the cc correction rule (syndrome flip
//!   applied also under double error; see `crc_ecc`) — but
//!   stored bit patterns differ, so no bit-exact stored-word or
//!   init-file compatibility with prim is claimed. Correction
//!   is read-path only; no scrub/writeback (as prim).
//! - **Mask rules:** ECC writes assert `wmask` all-ones (prim
//!   `OnlyWordWritePossibleWithEccPort_A`); the stored word is
//!   replaced whole. Parity writes are byte-granular: each
//!   byte mask must be `8'h00` or `8'hFF` (prim asserts
//!   `DataBitsPerMask == 8` at the adv interface and the inner
//!   `prim_ram_1p` mask-uniformity assert over 9-bit groups
//!   then forbids partial-byte masks), and a written byte's
//!   odd-parity bit is stored with it (9-bit groups,
//!   `wdata_d[i*9+8] = ~(^byte)`); unwritten bytes keep data
//!   and parity. Parity read errors are always uncorrectable
//!   (`rerror = 2'b10`, data passthrough), per prim.
//! - **Idle outputs:** while `!rvalid`, `rdata` and `rerror`
//!   read zero here. Prim muxes `rdata_sram` to zero with no
//!   tile valid and gates `rerror_q` by `rvalid_d`, so prim
//!   `rerror_o` is zero while idle but prim `rdata_o` is the
//!   decode of the zero word — `32'h40` for W=32 Hsiao ECC
//!   (verified by replay), zero for parity. The difference is
//!   masked by `!rvalid`. (The 2p/1r1w_adv forms hold `rdata`
//!   instead and are not translated here.)
//! - **Init:** storage zero-initialises (all-zero stored word =
//!   data zero, no error, for both ECC and parity — parity of a
//!   zero byte is stored 1 in prim form, so a zero-initialised
//!   parity word here reads back with `rerror = 2'b10` until
//!   written; see `ParityRamCL`). `construct_with(contents)`
//!   preloads data words (encoded on construct), the CL form
//!   of `MemInitFile` without prim's encoded-word file format.
//!   Prim without an init file reads X; X contents are not
//!   offered (census INIT Zero form).
//!
//! # Item 6: SRAM arbiter (`SramArbiterCL`)
//!
//! `prim_sram_arbiter` with `ArbiterImpl = "PPC"` (the upstream
//! default; `"BINTREE"` grant order under contention differs
//! and is not translated). N requesters, one downstream SRAM
//! port, round-robin by the PPC mask register: choice is the
//! lowest requesting index inside the mask, else the lowest
//! requesting index; on a grant the mask becomes "indices
//! above the winner", on a downstream stall it becomes
//! "indices at-or-above the winner", locking the winner
//! against later arrivals (prim `mask_next` / stall branch).
//! Read grants push the winner index into the response-steering
//! FIFO; the downstream response pulse is steered to that
//! requester (`rsp(idx)`, plus broadcast `rsp_rvalid()` /
//! `rsp_rdata()` / `rsp_error()` queries mirroring prim's
//! per-port `rsp_rvalid_o` steer mask and broadcast
//! `rsp_rdata_o` / `rsp_error_o`). Writes get no response.
//! `EN_MASK = false` forces the forwarded `wmask` all-ones
//! (prim `EnMask = 0`).
//!
//! Contract differences, stated as class:
//!
//! - **P class (masked ready), as the other arbiters in this
//!   crate.** Prim `gnt_o` is combinational in the request
//!   cycle. Here `recv[idx](req)` acceptance is hand-off into
//!   a one-deep holding slot per requester (visible to
//!   arbitration the same cycle, `vis = bypass`); the grant
//!   itself is the downstream `sram_req` transfer in that or a
//!   later cycle. A requester may present its next request the
//!   cycle after its slot is granted; while its slot is
//!   occupied `recv` is not ready even in a cycle prim would
//!   grant it. `grant_idx()` / `sram_valid()` queries expose
//!   the presented winner / any-request combinationally for
//!   the whole cycle (winner recomputed from slots + mask,
//!   stable before/after the arbitration block runs); they are
//!   presentation, not the `gnt_o` waveform — in particular
//!   they do not include downstream ready. Under valid-hold
//!   producers the grant sequence and response steering match
//!   prim cycle-for-cycle, including winner lock under
//!   downstream stall.
//! - **Steering FIFO overflow is fixed, not replicated.** Prim
//!   hard-codes depth 4 with `wready_o` unconnected
//!   (`// TODO: Generate Error`): more than 4 outstanding reads
//!   silently corrupts steering. Here `STEER_DEPTH` is a
//!   parameter (default-form 4 via the type alias) and a read
//!   grant is **backpressured** while the FIFO is full
//!   (head-of-line: no later request is granted ahead of the
//!   blocked winner, preserving prim grant order up to the
//!   point prim would corrupt). The full check uses the
//!   cycle-start occupancy, so it is conservative by the
//!   response captured in the grant cycle itself.
//! - The downstream response is **polled** every cycle through
//!   `sram_rsp` (bound to the RAM's `rsp()` callee); the
//!   steered response is a one-cycle pulse in the downstream
//!   pulse cycle, consumed via `rsp(idx)` or expired, as prim.
//!   A downstream response with no outstanding read faults by
//!   assertion (prim leaves this as a TODO).
//!
//! # Equivalence judge
//!
//! Stimulus replay against the original prim SV under
//! Verilator (oss-cad-suite build on the host), plus directed +
//! seeded-randomized golden-model tests in
//! `tests/ram_rom_ecc.rs` as the regression form. A formal
//! miter was not run: these components have no SV-corpus form
//! yet, and the stored ECC encoding deliberately differs.
//!
//! - `prim_rom` (Depth 6, Width 32, 200 randomized cycles):
//!   PASS, exact `rvalid`/`rdata` including hold-while-idle.
//! - `prim_sram_arbiter` PPC (N=4, latency-1 mock SRAM, 200
//!   cycles, staggered beat queues): PASS, exact grant
//!   sequence, SRAM port, steered response mask/data. One
//!   prim quirk observed and **not** replicated: a read
//!   granted in the first cycle after reset release loses its
//!   steering entry (response never steered); with one idle
//!   cycle after reset the replay is exact. The CL arbiter
//!   steers correctly from the first cycle.
//! - `prim_ram_1p_adv` ECC/parity: replay against the
//!   unpatched upstream at `f23c56c` **fails** — upstream bug:
//!   `inst_rdata` is declared `[Width-1:0]` (line 115) while
//!   the inner RAM is `TotalWidth` wide, truncating ECC check
//!   bits / upper parity groups on the read path (Verilator
//!   WIDTHEXPAND at the `rdata_o` connection; clean ECC reads
//!   report spurious correctable/uncorrectable errors and
//!   occasional data flips, parity top byte is mangled). No
//!   DV covers `prim_ram_*_adv` upstream (census), consistent
//!   with the bug surviving. With that one declaration patched
//!   to `[TotalWidth-1:0]` in a scratch copy, replay PASSes
//!   for ECC and parity at input/output pipeline (0,0) and
//!   (1,1): 300 randomized cycles each (exact `rvalid`,
//!   `rdata`, `rerror`, idle form as above), every single-bit
//!   stored flip (39 ECC / 36 parity positions) and 27 sampled
//!   ECC double-bit flips. This translation implements the
//!   intended (patched) semantics, not the truncation bug.
//! - Golden tests: independent cycle models of the same
//!   contracts, ECC flip injection at every stored position
//!   (W=16 singles+pairs, W=32 singles + sampled pairs),
//!   arbiter contention/fairness/stall-lock/overflow cases.
//!   Result at landing: 18/18 pass debug and release, full
//!   stdlib suite green both profiles, driver check clean.

use ratchet::{cl_component, cl_impl, Bits, Caller, ClTrace, Next, Pending};

/// One RAM request (prim `req_i`/`write_i`/`addr_i`/`wdata_i`/
/// `wmask_i` bundled; CL callees take one argument).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct RamReq<const W: usize> {
    pub write: bool,
    pub addr: u32,
    pub wdata: Bits<W>,
    pub wmask: Bits<W>,
}

/// One RAM read response (prim `rdata_o` + `rerror_o`;
/// `rerror` bit 1 = uncorrectable, bit 0 = correctable).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct RamRsp<const W: usize> {
    pub rdata: Bits<W>,
    pub rerror: Bits<2>,
}

/// Grant record handed from the arbiter's arbitration block to
/// its commit block (steering FIFO push).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct GrantInfo {
    pub idx: u32,
    pub write: bool,
}

// Plain-integer arithmetic in the helpers is spelled wrapping_*
// for the driver, as in crc_ecc/arbiters; all values are bounded
// by construction (N <= 64, widths <= 64) and wrapping never
// actually wraps.
#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    use crate::crc_ecc::EccEncoded;

    /// Flatten a `cc_ecc` encoded word to the stored form
    /// `{parity, code_word}` (parity is the MSB, bit `CW`).
    /// Requires `TW = CW + 1`.
    pub fn ecc_pack<const CW: usize, const TW: usize>(enc: EccEncoded<CW>) -> Bits<TW> {
        assert!(TW == CW + 1);
        let mut out = Bits::<TW>::ZERO;
        let mut i = 0usize;
        while i < CW {
            out.set(i, enc.code_word.get(i));
            i = i.wrapping_add(1);
        }
        out.set(CW, enc.parity);
        out
    }

    /// Inverse of `ecc_pack`.
    pub fn ecc_unpack<const CW: usize, const TW: usize>(stored: Bits<TW>) -> EccEncoded<CW> {
        assert!(TW == CW + 1);
        let mut code_word = Bits::<CW>::ZERO;
        let mut i = 0usize;
        while i < CW {
            code_word.set(i, stored.get(i));
            i = i.wrapping_add(1);
        }
        EccEncoded {
            parity: stored.get(CW),
            code_word,
        }
    }

    /// Encode + pack one data word for storage.
    pub fn ecc_store<const W: usize, const PW: usize, const CW: usize, const TW: usize>(
        data: Bits<W>,
    ) -> Bits<TW> {
        ecc_pack::<CW, TW>(crate::crc_ecc::pure::ecc_encode::<W, PW, CW>(data))
    }

    /// Decode one stored word: `(data, rerror)` with prim
    /// `rerror_o` encoding. Single-bit and parity-bit errors are
    /// correctable (`2'b01`); double-bit is uncorrectable
    /// (`2'b10`).
    pub fn ecc_load<const W: usize, const PW: usize, const CW: usize, const TW: usize>(
        stored: Bits<TW>,
    ) -> (Bits<W>, Bits<2>) {
        let dec = crate::crc_ecc::pure::ecc_decode::<W, PW, CW>(ecc_unpack::<CW, TW>(stored));
        let mut rerror = Bits::<2>::ZERO;
        if dec.single_error || dec.parity_error {
            rerror.set(0, true);
        }
        if dec.double_error {
            rerror.set(1, true);
        }
        (dec.data, rerror)
    }

    /// Byte-parity pack (prim `gen_byte_parity` write side):
    /// 9-bit groups, odd parity bit above each byte.
    /// Requires `W % 8 == 0`, `TW = W + W/8`.
    pub fn parity_pack<const W: usize, const TW: usize>(data: Bits<W>) -> Bits<TW> {
        assert!(W % 8 == 0 && TW == W + W / 8);
        let mut out = Bits::<TW>::ZERO;
        let mut b = 0usize;
        while b < W / 8 {
            let mut x = false;
            let mut j = 0usize;
            while j < 8 {
                let bit = data.get(b.wrapping_mul(8).wrapping_add(j));
                out.set(b.wrapping_mul(9).wrapping_add(j), bit);
                x = x != bit;
                j = j.wrapping_add(1);
            }
            out.set(b.wrapping_mul(9).wrapping_add(8), !x);
            b = b.wrapping_add(1);
        }
        out
    }

    /// Byte-parity unpack (prim read side): `(data, rerror)`;
    /// any byte whose 9-bit group has even parity is an
    /// uncorrectable error (`2'b10`), data passthrough.
    pub fn parity_unpack<const W: usize, const TW: usize>(stored: Bits<TW>) -> (Bits<W>, Bits<2>) {
        assert!(W % 8 == 0 && TW == W + W / 8);
        let mut data = Bits::<W>::ZERO;
        let mut bad = false;
        let mut b = 0usize;
        while b < W / 8 {
            let mut x = false;
            let mut j = 0usize;
            while j < 9 {
                let bit = stored.get(b.wrapping_mul(9).wrapping_add(j));
                if j < 8 {
                    data.set(b.wrapping_mul(8).wrapping_add(j), bit);
                }
                x = x != bit;
                j = j.wrapping_add(1);
            }
            // Odd parity: group xor must be 1.
            if !x {
                bad = true;
            }
            b = b.wrapping_add(1);
        }
        let mut rerror = Bits::<2>::ZERO;
        if bad {
            rerror.set(1, true);
        }
        (data, rerror)
    }

    /// Byte-granular parity write merge: bytes whose mask is
    /// `8'hFF` are replaced (data + parity) from `wdata`; bytes
    /// whose mask is `8'h00` keep the stored group. Any other
    /// byte mask faults (see module docs).
    pub fn parity_merge<const W: usize, const TW: usize>(
        stored: Bits<TW>,
        wdata: Bits<W>,
        wmask: Bits<W>,
    ) -> Bits<TW> {
        assert!(W % 8 == 0 && TW == W + W / 8);
        let packed = parity_pack::<W, TW>(wdata);
        let mut out = stored;
        let mut b = 0usize;
        while b < W / 8 {
            let mut m = 0u32;
            let mut j = 0usize;
            while j < 8 {
                if wmask.get(b.wrapping_mul(8).wrapping_add(j)) {
                    m = m.wrapping_add(1);
                }
                j = j.wrapping_add(1);
            }
            assert!(m == 0 || m == 8, "parity RAM byte mask must be 00 or FF");
            if m == 8 {
                let mut k = 0usize;
                while k < 9 {
                    let pos = b.wrapping_mul(9).wrapping_add(k);
                    out.set(pos, packed.get(pos));
                    k = k.wrapping_add(1);
                }
            }
            b = b.wrapping_add(1);
        }
        out
    }

    /// PPC arbiter choice: lowest requesting index inside
    /// `mask`, else lowest requesting index. Returns
    /// `(winner, any)`.
    pub fn ppc_choice<const N: usize>(mask: Bits<64>, valid: Bits<64>) -> (u32, bool) {
        let mut masked_any = false;
        let mut i = 0usize;
        while i < N {
            if mask.get(i) && valid.get(i) {
                masked_any = true;
            }
            i = i.wrapping_add(1);
        }
        let mut winner = 0u32;
        let mut any = false;
        let mut k = 0usize;
        while k < N {
            let eligible = valid.get(k) && (!masked_any || mask.get(k));
            if eligible && !any {
                winner = k as u32;
                any = true;
            }
            k = k.wrapping_add(1);
        }
        (winner, any)
    }

    /// PPC mask after a grant to `winner`: indices above it
    /// (prim `mask_next = {ppc_out[N-2:0], 1'b0}`).
    pub fn ppc_mask_above<const N: usize>(winner: u32) -> Bits<64> {
        let mut mask = Bits::<64>::ZERO;
        let mut i = 0usize;
        while i < N {
            if i as u32 > winner {
                mask.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        mask
    }

    /// PPC mask on a downstream stall at `winner`: indices
    /// at-or-above it (prim stall branch `mask <= ppc_out`),
    /// locking the winner against later arrivals.
    pub fn ppc_mask_at_or_above<const N: usize>(winner: u32) -> Bits<64> {
        let mut mask = Bits::<64>::ZERO;
        let mut i = 0usize;
        while i < N {
            if i as u32 >= winner {
                mask.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        mask
    }
}

// ============================ Item 4: ROM ============================

/// Combinational-read ROM: contents fixed at construct,
/// `read(addr)` returns `contents[addr]` in the call cycle.
/// Out-of-range addresses fault by assertion.
#[cl_component(synth)]
pub struct RomAsyncCL<const W: usize, const DEPTH: usize> {
    pub contents: [Bits<W>; DEPTH],
}

impl<const W: usize, const DEPTH: usize> RomAsyncCL<W, DEPTH> {
    pub fn construct(contents: [Bits<W>; DEPTH]) -> Self {
        assert!(DEPTH >= 1, "RomAsyncCL requires DEPTH >= 1");
        Self::cl_new(contents)
    }
}

#[cl_impl]
impl<const W: usize, const DEPTH: usize> RomAsyncCL<W, DEPTH> {
    #[callee]
    pub fn read(&self, addr: u32) -> Bits<W> {
        assert!((addr as usize) < DEPTH, "ROM address out of range");
        self.contents[addr as usize]
    }
}

/// Synchronous ROM (`prim_rom`): `req(addr)` in cycle T,
/// response pulse in cycle T+1 (`rsp()` / `rvalid()` /
/// `rdata()`), `rdata` holds while `!rvalid`. Contents fixed
/// at construct and survive reset.
#[cl_component(synth)]
pub struct RomSyncCL<const W: usize, const DEPTH: usize> {
    pub contents: [Bits<W>; DEPTH],
    #[state(default = Bits::<W>::ZERO)]
    pub rdata_reg: Bits<W>,
    #[state(default = false)]
    pub rvalid_reg: bool,
    #[pending(vis = bypass)]
    pub req_slot: Pending<u32>,
    #[pending(vis = pipe)]
    pub taken: Pending<()>,
}

impl<const W: usize, const DEPTH: usize> RomSyncCL<W, DEPTH> {
    pub fn construct(contents: [Bits<W>; DEPTH]) -> Self {
        assert!(DEPTH >= 1, "RomSyncCL requires DEPTH >= 1");
        Self::cl_new(contents)
    }
}

#[cl_impl]
impl<const W: usize, const DEPTH: usize> RomSyncCL<W, DEPTH> {
    /// Present a read request this cycle (prim `req_i` +
    /// `addr_i`); always accepted, one per cycle.
    #[callee(vis = bypass)]
    pub fn req(&mut self, addr: u32) {
        assert!((addr as usize) < DEPTH, "ROM address out of range");
        self.req_slot.set(addr);
    }

    /// Take the response in its pulse cycle. Not ready while
    /// `!rvalid` or after the response was taken this cycle.
    #[callee(rdy = self.rvalid_reg && !self.taken.valid())]
    pub fn rsp(&mut self) -> Bits<W> {
        self.taken.set(());
        self.rdata_reg
    }

    /// Prim `rvalid_o` for this cycle (whole-cycle signal,
    /// unaffected by `rsp()`).
    #[callee]
    pub fn rvalid(&self) -> bool {
        self.rvalid_reg
    }

    /// Prim `rdata_o` for this cycle (holds while `!rvalid`).
    #[callee]
    pub fn rdata(&self) -> Bits<W> {
        self.rdata_reg
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
        }
        if self.req_slot.valid() {
            let addr = self.req_slot.consume();
            self.rdata_reg = self.contents[addr as usize];
            self.rvalid_reg = true;
        } else {
            self.rvalid_reg = false;
        }
    }
}

// ====================== Item 5: ECC / parity RAM ======================
//
// Pipeline registers are field-wise state (no Option<struct>
// state precedent in the crate): in_* is the prim input
// pipeline register, mid_* the output pipeline register,
// rsp_* the response output register. The commit block is the
// sole consumer of req_slot/taken and the sole writer of mem.

/// SECDED ECC RAM (`prim_ram_1p_adv`, `EnableECC`): see module
/// docs for the width assert quirk, stored-encoding deviation,
/// mask rule, and idle-output form. `PW`/`CW`/`TW` are the
/// `crc_ecc` parity/codeword/stored widths (`CW = W + PW`,
/// `TW = CW + 1`); use the `EccRam16CL` / `EccRam32CL` aliases
/// for the prim-supported widths. Latency `1 + IN_PIPE +
/// OUT_PIPE`.
#[cl_component(synth)]
pub struct EccRamCL<
    const W: usize,
    const PW: usize,
    const CW: usize,
    const TW: usize,
    const DEPTH: usize,
    const IN_PIPE: bool,
    const OUT_PIPE: bool,
> {
    #[state(default = [Bits::<TW>::ZERO; DEPTH])]
    pub mem: [Bits<TW>; DEPTH],
    #[state(default = false)]
    pub in_valid: bool,
    #[state(default = false)]
    pub in_write: bool,
    #[state(default = 0)]
    pub in_addr: u32,
    #[state(default = Bits::<W>::ZERO)]
    pub in_wdata: Bits<W>,
    #[state(default = Bits::<W>::ZERO)]
    pub in_wmask: Bits<W>,
    #[state(default = false)]
    pub mid_valid: bool,
    #[state(default = Bits::<W>::ZERO)]
    pub mid_rdata: Bits<W>,
    #[state(default = Bits::<2>::ZERO)]
    pub mid_rerror: Bits<2>,
    #[state(default = false)]
    pub rvalid_reg: bool,
    #[state(default = Bits::<W>::ZERO)]
    pub rdata_reg: Bits<W>,
    #[state(default = Bits::<2>::ZERO)]
    pub rerror_reg: Bits<2>,
    #[pending(vis = bypass)]
    pub req_slot: Pending<RamReq<W>>,
    #[pending(vis = pipe)]
    pub taken: Pending<()>,
}

impl<
        const W: usize,
        const PW: usize,
        const CW: usize,
        const TW: usize,
        const DEPTH: usize,
        const IN_PIPE: bool,
        const OUT_PIPE: bool,
    > EccRamCL<W, PW, CW, TW, DEPTH, IN_PIPE, OUT_PIPE>
{
    /// Zero-initialised storage (reads return data zero, no
    /// error). Asserts the prim ECC width restriction
    /// `W in {16, 32}` (see module docs).
    pub fn construct() -> Self {
        Self::check_params();
        Self::cl_new()
    }

    /// Preload data words (encoded on construct), the CL form
    /// of `MemInitFile`. Lost on reset tick (construction state
    /// is the zero form).
    pub fn construct_with(contents: [Bits<W>; DEPTH]) -> Self {
        Self::check_params();
        let mut s = Self::cl_new();
        let mut i = 0usize;
        while i < DEPTH {
            s.mem[i] = pure::ecc_store::<W, PW, CW, TW>(contents[i]);
            i += 1;
        }
        s
    }

    fn check_params() {
        assert!(
            W == 16 || W == 32,
            "EccRamCL: prim_ram_1p_adv asserts ECC Width in {{16, 32}} \
             despite its header claiming 64; see module docs"
        );
        assert!(CW == W + PW && TW == CW + 1, "EccRamCL width relations");
        assert!(DEPTH >= 1, "EccRamCL requires DEPTH >= 1");
    }
}

#[cl_impl]
impl<
        const W: usize,
        const PW: usize,
        const CW: usize,
        const TW: usize,
        const DEPTH: usize,
        const IN_PIPE: bool,
        const OUT_PIPE: bool,
    > EccRamCL<W, PW, CW, TW, DEPTH, IN_PIPE, OUT_PIPE>
{
    /// Present one request this cycle; always accepted, one
    /// per cycle, pipelined with no backpressure.
    #[callee(vis = bypass)]
    pub fn req(&mut self, r: RamReq<W>) {
        assert!((r.addr as usize) < DEPTH, "ECC RAM address out of range");
        if r.write {
            assert!(
                r.wmask == Bits::<W>::ONES,
                "ECC RAM write mask must be all-ones (prim assert)"
            );
        }
        self.req_slot.set(r);
    }

    /// Take the read response in its pulse cycle.
    #[callee(rdy = self.rvalid_reg && !self.taken.valid())]
    pub fn rsp(&mut self) -> RamRsp<W> {
        self.taken.set(());
        RamRsp {
            rdata: self.rdata_reg,
            rerror: self.rerror_reg,
        }
    }

    /// Prim `rvalid_o` for this cycle.
    #[callee]
    pub fn rvalid(&self) -> bool {
        self.rvalid_reg
    }

    /// Prim `rdata_o` for this cycle (zero while `!rvalid`).
    #[callee]
    pub fn rdata(&self) -> Bits<W> {
        self.rdata_reg
    }

    /// Prim `rerror_o` for this cycle (zero while `!rvalid`).
    #[callee]
    pub fn rerror(&self) -> Bits<2> {
        self.rerror_reg
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
        }
        // Access request for this cycle: the input pipeline
        // register, or the request presented this cycle.
        let mut acc_valid = false;
        let mut acc_write = false;
        let mut acc_addr = 0u32;
        let mut acc_wdata = Bits::<W>::ZERO;
        if IN_PIPE {
            acc_valid = self.in_valid;
            acc_write = self.in_write;
            acc_addr = self.in_addr;
            acc_wdata = self.in_wdata;
            if self.req_slot.valid() {
                let r = self.req_slot.consume();
                self.in_valid = true;
                self.in_write = r.write;
                self.in_addr = r.addr;
                self.in_wdata = r.wdata;
                self.in_wmask = r.wmask;
            } else {
                self.in_valid = false;
            }
        } else if self.req_slot.valid() {
            let r = self.req_slot.consume();
            acc_valid = true;
            acc_write = r.write;
            acc_addr = r.addr;
            acc_wdata = r.wdata;
        }
        // Access: write replaces the stored word whole; read
        // decodes (correction is read-path only, no writeback).
        let mut res_valid = false;
        let mut res_rdata = Bits::<W>::ZERO;
        let mut res_rerror = Bits::<2>::ZERO;
        if acc_valid {
            if acc_write {
                self.mem[acc_addr as usize] = pure::ecc_store::<W, PW, CW, TW>(acc_wdata);
            } else {
                let (data, err) = pure::ecc_load::<W, PW, CW, TW>(self.mem[acc_addr as usize]);
                res_valid = true;
                res_rdata = data;
                res_rerror = err;
            }
        }
        // Output stage: optional pipeline register, then the
        // response register (zeroed while invalid, prim 1p_adv).
        if OUT_PIPE {
            self.rvalid_reg = self.mid_valid;
            self.rdata_reg = self.mid_rdata;
            self.rerror_reg = self.mid_rerror;
            self.mid_valid = res_valid;
            self.mid_rdata = res_rdata;
            self.mid_rerror = res_rerror;
        } else {
            self.rvalid_reg = res_valid;
            self.rdata_reg = res_rdata;
            self.rerror_reg = res_rerror;
        }
    }
}

/// Prim-supported 16-bit ECC RAM (stored width 22).
pub type EccRam16CL<const DEPTH: usize, const IN_PIPE: bool, const OUT_PIPE: bool> =
    EccRamCL<16, 5, 21, 22, DEPTH, IN_PIPE, OUT_PIPE>;
/// Prim-supported 32-bit ECC RAM (stored width 39).
pub type EccRam32CL<const DEPTH: usize, const IN_PIPE: bool, const OUT_PIPE: bool> =
    EccRamCL<32, 6, 38, 39, DEPTH, IN_PIPE, OUT_PIPE>;

/// Byte-parity RAM (`prim_ram_1p_adv`, `EnableParity`): see
/// module docs for the byte-mask rule and error form. `W` must
/// be a multiple of 8, `TW = W + W/8`. Latency `1 + IN_PIPE +
/// OUT_PIPE`. Note the zero-initialised stored word has even
/// parity per byte, so unwritten locations read back data zero
/// with `rerror = 2'b10` until first written (prim reads X
/// there without an init file; the error flag is the honest
/// form of "never written" for parity).
#[cl_component(synth)]
pub struct ParityRamCL<
    const W: usize,
    const TW: usize,
    const DEPTH: usize,
    const IN_PIPE: bool,
    const OUT_PIPE: bool,
> {
    #[state(default = [Bits::<TW>::ZERO; DEPTH])]
    pub mem: [Bits<TW>; DEPTH],
    #[state(default = false)]
    pub in_valid: bool,
    #[state(default = false)]
    pub in_write: bool,
    #[state(default = 0)]
    pub in_addr: u32,
    #[state(default = Bits::<W>::ZERO)]
    pub in_wdata: Bits<W>,
    #[state(default = Bits::<W>::ZERO)]
    pub in_wmask: Bits<W>,
    #[state(default = false)]
    pub mid_valid: bool,
    #[state(default = Bits::<W>::ZERO)]
    pub mid_rdata: Bits<W>,
    #[state(default = Bits::<2>::ZERO)]
    pub mid_rerror: Bits<2>,
    #[state(default = false)]
    pub rvalid_reg: bool,
    #[state(default = Bits::<W>::ZERO)]
    pub rdata_reg: Bits<W>,
    #[state(default = Bits::<2>::ZERO)]
    pub rerror_reg: Bits<2>,
    #[pending(vis = bypass)]
    pub req_slot: Pending<RamReq<W>>,
    #[pending(vis = pipe)]
    pub taken: Pending<()>,
}

impl<
        const W: usize,
        const TW: usize,
        const DEPTH: usize,
        const IN_PIPE: bool,
        const OUT_PIPE: bool,
    > ParityRamCL<W, TW, DEPTH, IN_PIPE, OUT_PIPE>
{
    pub fn construct() -> Self {
        Self::check_params();
        Self::cl_new()
    }

    /// Preload data words (parity packed on construct). Lost
    /// on reset tick.
    pub fn construct_with(contents: [Bits<W>; DEPTH]) -> Self {
        Self::check_params();
        let mut s = Self::cl_new();
        let mut i = 0usize;
        while i < DEPTH {
            s.mem[i] = pure::parity_pack::<W, TW>(contents[i]);
            i += 1;
        }
        s
    }

    fn check_params() {
        assert!(
            W % 8 == 0 && TW == W + W / 8,
            "ParityRamCL: W multiple of 8, TW = W + W/8 (prim asserts)"
        );
        assert!(DEPTH >= 1, "ParityRamCL requires DEPTH >= 1");
    }
}

#[cl_impl]
impl<
        const W: usize,
        const TW: usize,
        const DEPTH: usize,
        const IN_PIPE: bool,
        const OUT_PIPE: bool,
    > ParityRamCL<W, TW, DEPTH, IN_PIPE, OUT_PIPE>
{
    /// Present one request this cycle; always accepted, one
    /// per cycle. Write byte masks must be `00`/`FF`.
    #[callee(vis = bypass)]
    pub fn req(&mut self, r: RamReq<W>) {
        assert!((r.addr as usize) < DEPTH, "parity RAM address out of range");
        self.req_slot.set(r);
    }

    /// Take the read response in its pulse cycle.
    #[callee(rdy = self.rvalid_reg && !self.taken.valid())]
    pub fn rsp(&mut self) -> RamRsp<W> {
        self.taken.set(());
        RamRsp {
            rdata: self.rdata_reg,
            rerror: self.rerror_reg,
        }
    }

    /// Prim `rvalid_o` for this cycle.
    #[callee]
    pub fn rvalid(&self) -> bool {
        self.rvalid_reg
    }

    /// Prim `rdata_o` for this cycle (zero while `!rvalid`).
    #[callee]
    pub fn rdata(&self) -> Bits<W> {
        self.rdata_reg
    }

    /// Prim `rerror_o` for this cycle (zero while `!rvalid`).
    #[callee]
    pub fn rerror(&self) -> Bits<2> {
        self.rerror_reg
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.taken.valid() {
            self.taken.consume();
        }
        let mut acc_valid = false;
        let mut acc_write = false;
        let mut acc_addr = 0u32;
        let mut acc_wdata = Bits::<W>::ZERO;
        let mut acc_wmask = Bits::<W>::ZERO;
        if IN_PIPE {
            acc_valid = self.in_valid;
            acc_write = self.in_write;
            acc_addr = self.in_addr;
            acc_wdata = self.in_wdata;
            acc_wmask = self.in_wmask;
            if self.req_slot.valid() {
                let r = self.req_slot.consume();
                self.in_valid = true;
                self.in_write = r.write;
                self.in_addr = r.addr;
                self.in_wdata = r.wdata;
                self.in_wmask = r.wmask;
            } else {
                self.in_valid = false;
            }
        } else if self.req_slot.valid() {
            let r = self.req_slot.consume();
            acc_valid = true;
            acc_write = r.write;
            acc_addr = r.addr;
            acc_wdata = r.wdata;
            acc_wmask = r.wmask;
        }
        let mut res_valid = false;
        let mut res_rdata = Bits::<W>::ZERO;
        let mut res_rerror = Bits::<2>::ZERO;
        if acc_valid {
            if acc_write {
                let stored = self.mem[acc_addr as usize];
                self.mem[acc_addr as usize] =
                    pure::parity_merge::<W, TW>(stored, acc_wdata, acc_wmask);
            } else {
                let (data, err) = pure::parity_unpack::<W, TW>(self.mem[acc_addr as usize]);
                res_valid = true;
                res_rdata = data;
                res_rerror = err;
            }
        }
        if OUT_PIPE {
            self.rvalid_reg = self.mid_valid;
            self.rdata_reg = self.mid_rdata;
            self.rerror_reg = self.mid_rerror;
            self.mid_valid = res_valid;
            self.mid_rdata = res_rdata;
            self.mid_rerror = res_rerror;
        } else {
            self.rvalid_reg = res_valid;
            self.rdata_reg = res_rdata;
            self.rerror_reg = res_rerror;
        }
    }
}

/// 32-bit byte-parity RAM (stored width 36).
pub type ParityRam32CL<const DEPTH: usize, const IN_PIPE: bool, const OUT_PIPE: bool> =
    ParityRamCL<32, 36, DEPTH, IN_PIPE, OUT_PIPE>;

// ====================== Item 6: SRAM arbiter ======================

/// N:1 SRAM arbiter (`prim_sram_arbiter`, PPC): see module
/// docs for the P-class grant/ready contract and the steering
/// overflow fix. Bind `sram_req` to the downstream RAM's
/// `req` callee and `sram_rsp` to its `rsp` callee.
#[cl_component(synth)]
pub struct SramArbiterCL<
    const W: usize,
    const N: usize,
    const STEER_DEPTH: usize,
    const EN_MASK: bool,
> {
    #[pending(vis = bypass)]
    pub req: Vec<Pending<RamReq<W>>>,
    #[state(default = Bits::<64>::ZERO)]
    pub mask: Bits<64>,
    #[next]
    pub mask_next: Next<Bits<64>>,
    #[state(default = [0; STEER_DEPTH])]
    pub steer_mem: [u32; STEER_DEPTH],
    #[state(default = 0)]
    pub steer_head: u32,
    #[state(default = 0)]
    pub steer_tail: u32,
    #[state(default = 0)]
    pub steer_count: u32,
    #[pending(vis = bypass)]
    pub rsp_out: Vec<Pending<RamRsp<W>>>,
    #[pending(vis = pipe)]
    pub taken: Vec<Pending<()>>,
    #[pending(vis = pipe)]
    pub grant_pend: Pending<GrantInfo>,
    #[pending(vis = pipe)]
    pub rsp_pop_pend: Pending<()>,
    #[caller]
    pub sram_req: Caller<RamReq<W>, ()>,
    #[caller]
    pub sram_rsp: Caller<(), RamRsp<W>>,
}

impl<const W: usize, const N: usize, const STEER_DEPTH: usize, const EN_MASK: bool>
    SramArbiterCL<W, N, STEER_DEPTH, EN_MASK>
{
    pub fn construct() -> Self {
        assert!(N >= 1 && N <= 64, "SramArbiterCL requires 1 <= N <= 64");
        assert!(STEER_DEPTH >= 1, "SramArbiterCL requires STEER_DEPTH >= 1");
        let mut s = Self::cl_new();
        s.req = (0..N).map(|_| Pending::new()).collect();
        s.rsp_out = (0..N).map(|_| Pending::new()).collect();
        s.taken = (0..N).map(|_| Pending::new()).collect();
        s
    }
}

#[cl_impl]
impl<const W: usize, const N: usize, const STEER_DEPTH: usize, const EN_MASK: bool>
    SramArbiterCL<W, N, STEER_DEPTH, EN_MASK>
{
    /// Present requester `idx`'s request (prim `req_i[idx]` +
    /// payload). Acceptance is hand-off into the holding slot,
    /// not the grant (P class; see module docs).
    #[callee(family, vis = bypass)]
    pub fn recv(&mut self, idx: usize, msg: RamReq<W>) {
        self.req[idx].set(msg);
    }

    /// Take the steered response for requester `idx` in its
    /// pulse cycle. Not ready for other indices, while no
    /// response is pulsing, or after it was taken.
    #[callee(family, rdy = self.rsp_out[idx].valid() && !self.taken[idx].valid())]
    pub fn rsp(&mut self, idx: usize) -> RamRsp<W> {
        self.taken[idx].set(());
        self.rsp_out[idx].peek()
    }

    /// Presented winner this cycle (`None` = no requester
    /// presenting). Presentation, not the `gnt_o` waveform:
    /// downstream ready and steering-full backpressure are not
    /// included (P class).
    #[callee]
    pub fn grant_idx(&self) -> Option<u32> {
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (winner, any) = pure::ppc_choice::<N>(self.mask, valid);
        if any {
            Some(winner)
        } else {
            None
        }
    }

    /// Any requester presenting (prim arbiter `valid_o` /
    /// `sram_req_o` presentation, before downstream ready).
    #[callee]
    pub fn sram_valid(&self) -> bool {
        let mut any = false;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                any = true;
            }
            i = i.wrapping_add(1);
        }
        any
    }

    /// Prim `rsp_rvalid_o` steer mask for this cycle.
    #[callee]
    pub fn rsp_rvalid(&self) -> Bits<64> {
        let mut out: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.rsp_out[i].valid() {
                out.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        out
    }

    /// Prim broadcast `rsp_rdata_o` for this cycle (zero while
    /// no response pulses; prim broadcasts the SRAM data
    /// regardless of steer).
    #[callee]
    pub fn rsp_rdata(&self) -> Bits<W> {
        let mut out = Bits::<W>::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.rsp_out[i].valid() {
                out = self.rsp_out[i].peek().rdata;
            }
            i = i.wrapping_add(1);
        }
        out
    }

    /// Prim broadcast `rsp_error_o` for this cycle.
    #[callee]
    pub fn rsp_error(&self) -> Bits<2> {
        let mut out = Bits::<2>::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.rsp_out[i].valid() {
                out = self.rsp_out[i].peek().rerror;
            }
            i = i.wrapping_add(1);
        }
        out
    }

    /// Outstanding steered reads (steering FIFO occupancy at
    /// cycle start; prim `depth_o` is unconnected there).
    #[callee]
    pub fn steer_occupancy(&self) -> u32 {
        self.steer_count
    }

    #[once]
    pub fn arbitrate(&mut self) {
        // Response capture: poll the downstream pulse and steer
        // it to the oldest outstanding reader, same cycle.
        if let Some(r) = self.sram_rsp.try_call(()) {
            assert!(
                self.steer_count > 0,
                "SRAM response with no outstanding read (prim TODO case)"
            );
            let idx = self.steer_mem[self.steer_head as usize];
            self.rsp_out[idx as usize].set(r);
            self.rsp_pop_pend.set(());
        }
        // Grant: PPC choice over presenting requesters.
        let mut valid: Bits<64> = Bits::ZERO;
        let mut i = 0usize;
        while i < N {
            if self.req[i].valid() {
                valid.set(i, true);
            }
            i = i.wrapping_add(1);
        }
        let (winner, any) = pure::ppc_choice::<N>(self.mask, valid);
        if any {
            let mut msg = self.req[winner as usize].peek();
            if !EN_MASK {
                msg.wmask = Bits::<W>::ONES;
            }
            if msg.write || self.steer_count < STEER_DEPTH as u32 {
                if self.sram_req.try_call(msg).is_some() {
                    self.req[winner as usize].consume();
                    self.mask_next.set(pure::ppc_mask_above::<N>(winner));
                    self.grant_pend.set(GrantInfo {
                        idx: winner,
                        write: msg.write,
                    });
                } else {
                    // Downstream stall: lock the winner (prim
                    // mask <= ppc_out branch).
                    self.mask_next.set(pure::ppc_mask_at_or_above::<N>(winner));
                }
            } else {
                // Steering FIFO full: backpressure the read
                // grant (prim corrupts steering here) and lock
                // the winner, preserving grant order.
                self.mask_next.set(pure::ppc_mask_at_or_above::<N>(winner));
            }
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        let mut i = 0usize;
        while i < N {
            if self.taken[i].valid() {
                self.taken[i].consume();
            }
            if self.rsp_out[i].valid() {
                // Response pulse expiry (taken or not).
                self.rsp_out[i].consume();
            }
            i = i.wrapping_add(1);
        }
        if self.rsp_pop_pend.valid() {
            self.rsp_pop_pend.consume();
            self.steer_head = (self.steer_head + 1) % STEER_DEPTH as u32;
            self.steer_count -= 1;
        }
        if self.grant_pend.valid() {
            let g = self.grant_pend.consume();
            if !g.write {
                assert!(
                    self.steer_count < STEER_DEPTH as u32,
                    "steering FIFO overflow"
                );
                self.steer_mem[self.steer_tail as usize] = g.idx;
                self.steer_tail = (self.steer_tail + 1) % STEER_DEPTH as u32;
                self.steer_count += 1;
            }
        }
    }
}

/// Prim-default form: steering depth 4, mask enabled.
pub type SramArbiterPrimCL<const W: usize, const N: usize> = SramArbiterCL<W, N, 4, true>;
