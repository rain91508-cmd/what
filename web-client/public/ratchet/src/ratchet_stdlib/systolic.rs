//! Weight-stationary systolic tile: an `ROWS x COLS` grid
//! of int8 processing elements (PEs) computing, per issued
//! activation row `a[0..ROWS]`, the matrix-vector product
//! `out[c] = sum_r a[r] * W[r][c]` against a stationary
//! weight tile `W` — one row beat per cycle, throughput 1,
//! outputs staggered one cycle per column. Synth-marked
//! component; `ROWS`/`COLS` are const parameters (>= 1).
//!
//! # Attribution / license
//!
//! Dataflow shape follows the Gemmini systolic array
//! (UC Berkeley / Lawrence Berkeley National Laboratory):
//! `PE.scala` / `Tile.scala` / `Mesh.scala` in the
//! weight-stationary configuration — weight held in the PE,
//! activations flowing across rows, partial sums flowing
//! down columns, skew delays at the mesh edge, valid-only
//! flow with no ready back into the array. Gemmini is
//! licensed under the BSD 3-Clause License:
//!
//! Copyright (c) 2019, The Regents of the University of
//! California (Regents). All Rights Reserved. Redistribution
//! and use in source and binary forms, with or without
//! modification, are permitted provided that the following
//! conditions are met: (1) Redistributions of source code
//! must retain the above copyright notice, this list of
//! conditions and the following disclaimer. (2)
//! Redistributions in binary form must reproduce the above
//! copyright notice, this list of conditions and the
//! following disclaimer in the documentation and/or other
//! materials provided with the distribution. (3) Neither
//! the name of the Regents nor the names of its
//! contributors may be used to endorse or promote products
//! derived from this software without specific prior
//! written permission. THIS SOFTWARE IS PROVIDED BY THE
//! COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY
//! EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
//! LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY
//! AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED.
//!
//! This is a re-derivation, not a transliteration: Chisel's
//! implicit port-width truncation is replaced by the stated
//! widths below, the OS/WS double-buffer propagate flip is
//! reduced to the WS-only load contract below, and the
//! MX/FP/LUT modes of current upstream are out of scope.
//! The classic int8 tile is the priced shape (arithmetic
//! census 3, item 10).
//!
//! # Dataflow and the valid-only lock-step invariant
//!
//! PE(r, c) holds stationary weight `W[r][c]` (int8). Each
//! cycle, every PE registers its activation to the right
//! neighbour and `psum_in + a * W[r][c]` to the PE below;
//! partial sums enter row 0 as zero and exit below row
//! `ROWS - 1` as `out[c]`. Activation row `r` is skewed by
//! `r` cycles at the left edge (internal skew registers),
//! so the contributions of one issued beat meet their
//! partial sum in lock-step down each column, and column
//! `c`'s result for a beat issued in cycle `t` is presented
//! with `out_valid()[c]` in cycle `t + ROWS + c + 1`
//! exactly. Back-to-back issues (one per cycle) produce
//! back-to-back valids per column, staggered by column.
//!
//! INVARIANT (the contract that makes this a systolic tile
//! and not an elastic pipeline): the grid advances EVERY
//! cycle, unconditionally. There is no ready/backpressure
//! into the array and no per-PE or per-column pending
//! handshake — a stall anywhere would break the skew
//! alignment of every in-flight beat. Consequences the
//! consumer must honour:
//!
//! * `issue` is always ready (at most one beat per cycle);
//!   a cycle with no `issue` is a bubble beat that still
//!   advances the grid (dataflow-visible, exactly as a
//!   `valid = 0` beat in Gemmini) — bubbles neither stall
//!   nor corrupt neighbouring beats, and their column
//!   outputs are marked invalid.
//! * `out()[c]` must be sampled in the cycle
//!   `out_valid()[c]` is high; it is overwritten by the
//!   next pipeline slot the following cycle, and a missed
//!   valid is lost, never replayed. A consumer that
//!   cannot take every cycle must buffer downstream or
//!   freeze the whole tile atomically from outside (not
//!   provided here); it must not expect the tile to wait.
//!
//! # Weight load, arithmetic, reset
//!
//! Weights start zero. `load_weights(W)` (always ready, at
//! most one per cycle) takes effect for PE computations
//! from the cycle after the load cycle: beats whose
//! contributions have not yet reached a PE see the new
//! weight there, partial sums already accumulated keep
//! their old contributions. The intended use is load while
//! drained (before streaming, or after the last beat's
//! final column valid), which gives a clean tile swap;
//! mid-stream reload is defined by the rule above but
//! mixes tiles within a beat and is not a supported
//! streaming pattern. There is no double buffer: loading
//! is not overlapped with compute on the same tile.
//!
//! Arithmetic: signed int8 x signed int8 products are
//! exact; partial sums accumulate in `i32` with wrapping
//! (mod 2^32) overflow and no saturation — exact for any
//! `ROWS <= 131072` at full-range operands, so wrapping is
//! unreachable at tile sizes this component targets, and
//! stated rather than implicit. No rounding-shift /
//! requantize epilogue is included; compose
//! `saturating` helpers downstream if a narrowing output
//! is needed (Gemmini likewise saturates only on
//! clip-out). Unsigned activations/weights are out of
//! scope (signed tile; bias-correct upstream if needed).
//!
//! # Equivalence judge
//!
//! `tests/systolic.rs`: cycle-accurate golden — naive
//! matmul values checked against the exact valid-cycle
//! schedule (`t + ROWS + c + 1` per column, valid mask
//! exact every cycle, no spurious or missing valids) for
//! (ROWS, COLS) in {(1,1), (2,2), (4,4), (3,5), (5,3),
//! (8,2)} with asymmetric random weights/activations,
//! bubble patterns, back-to-back streaming, weight reload
//! after drain, zero-weight initial state, and full-range
//! (-128) extremes; scheduler seeds varied. Result at
//! landing: tests pass in debug and release.

use ratchet::{cl_component, cl_impl, Pending};

/// Weight-stationary int8 systolic tile (see module docs
/// for the valid-only lock-step contract and the exact
/// output schedule).
#[cl_component(synth)]
pub struct SystolicWsCL<const ROWS: usize, const COLS: usize> {
    /// Stationary weights `W[r][c]`.
    #[state(default = [[0; COLS]; ROWS])]
    pub weights: [[i8; COLS]; ROWS],
    /// Activation register at each PE (flows right).
    #[state(default = [[0; COLS]; ROWS])]
    pub a_q: [[i8; COLS]; ROWS],
    /// Valid tag travelling with `a_q`.
    #[state(default = [[false; COLS]; ROWS])]
    pub v_q: [[bool; COLS]; ROWS],
    /// Partial sum entering each PE from above.
    #[state(default = [[0; COLS]; ROWS])]
    pub p_q: [[i32; COLS]; ROWS],
    /// Left-edge skew chain: `skew_q[r][j]` delays row `r`
    /// by `j + 1` cycles (only `j < r` is used).
    #[state(default = [[0; ROWS]; ROWS])]
    pub skew_q: [[i8; ROWS]; ROWS],
    #[state(default = [[false; ROWS]; ROWS])]
    pub skew_v_q: [[bool; ROWS]; ROWS],
    /// Registered column outputs and their valids.
    #[state(default = [0; COLS])]
    pub out_q: [i32; COLS],
    #[state(default = [false; COLS])]
    pub out_valid_q: [bool; COLS],
    #[pending(vis = bypass)]
    pub req: Pending<[i8; ROWS]>,
    #[pending(vis = bypass)]
    pub load_req: Pending<[[i8; COLS]; ROWS]>,
}

impl<const ROWS: usize, const COLS: usize> SystolicWsCL<ROWS, COLS> {
    pub fn construct() -> Self {
        assert!(ROWS >= 1, "SystolicWsCL: ROWS must be >= 1");
        assert!(COLS >= 1, "SystolicWsCL: COLS must be >= 1");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const ROWS: usize, const COLS: usize> SystolicWsCL<ROWS, COLS> {
    /// Issue one activation row beat. Always ready (valid-
    /// only lock-step: at most one beat per cycle, bubbles
    /// are cycles with no issue). Column `c` of this beat
    /// is valid `ROWS + c + 1` cycles later.
    #[callee(vis = bypass)]
    pub fn issue(&mut self, a: [i8; ROWS]) {
        self.req.set(a);
    }

    /// Load the stationary weight tile; effective for PE
    /// computations from the next cycle (load while drained
    /// for a clean tile swap — see module docs).
    #[callee(vis = bypass)]
    pub fn load_weights(&mut self, w: [[i8; COLS]; ROWS]) {
        self.load_req.set(w);
    }

    /// Column outputs. Meaningful per column only in the
    /// cycle its `out_valid` bit is high; overwritten by
    /// the next pipeline slot the following cycle.
    #[callee]
    pub fn out(&self) -> [i32; COLS] {
        self.out_q
    }

    /// Per-column output valids, exact schedule per module
    /// docs.
    #[callee]
    pub fn out_valid(&self) -> [bool; COLS] {
        self.out_valid_q
    }

    /// One lock-step grid advance: every PE registers its
    /// activation rightward and its accumulated partial sum
    /// downward, the skew chains shift, and a pending load
    /// (if any) replaces the weights for subsequent cycles.
    /// Runs every cycle whether or not a beat was issued.
    #[commit]
    pub fn up_grid(&mut self) {
        let (beat, beat_valid) = if self.req.valid() {
            (self.req.consume(), true)
        } else {
            ([0i8; ROWS], false)
        };
        // Next PE registers, computed from current state
        // only (all PEs advance simultaneously).
        let mut a_next = [[0i8; COLS]; ROWS];
        let mut v_next = [[false; COLS]; ROWS];
        let mut p_next = [[0i32; COLS]; ROWS];
        let mut out_next = [0i32; COLS];
        let mut out_valid_next = [false; COLS];
        let mut r = 0usize;
        while r < ROWS {
            // Activation entering PE(r, 0) next cycle: row 0
            // directly from the beat, row r from its skew
            // chain (delay r).
            let (a_in, v_in) = if r == 0 {
                (beat[0], beat_valid)
            } else {
                (self.skew_q[r][r - 1], self.skew_v_q[r][r - 1])
            };
            let mut c = 0usize;
            while c < COLS {
                if c == 0 {
                    a_next[r][c] = a_in;
                    v_next[r][c] = v_in;
                } else {
                    a_next[r][c] = self.a_q[r][c - 1];
                    v_next[r][c] = self.v_q[r][c - 1];
                }
                // Partial sum leaving PE(r, c) downward.
                let psum = self.p_q[r][c]
                    .wrapping_add((self.a_q[r][c] as i32).wrapping_mul(self.weights[r][c] as i32));
                if r + 1 < ROWS {
                    p_next[r + 1][c] = psum;
                } else {
                    out_next[c] = psum;
                    out_valid_next[c] = self.v_q[r][c];
                }
                c += 1;
            }
            r += 1;
        }
        // Skew chains shift toward higher delay; the beat
        // enters stage 0 of every row's chain.
        let mut skew_next = [[0i8; ROWS]; ROWS];
        let mut skew_v_next = [[false; ROWS]; ROWS];
        let mut r = 0usize;
        while r < ROWS {
            skew_next[r][0] = beat[r];
            skew_v_next[r][0] = beat_valid;
            let mut j = 1usize;
            while j < ROWS {
                skew_next[r][j] = self.skew_q[r][j - 1];
                skew_v_next[r][j] = self.skew_v_q[r][j - 1];
                j += 1;
            }
            r += 1;
        }
        self.a_q = a_next;
        self.v_q = v_next;
        self.p_q = p_next;
        self.skew_q = skew_next;
        self.skew_v_q = skew_v_next;
        self.out_q = out_next;
        self.out_valid_q = out_valid_next;
        if self.load_req.valid() {
            self.weights = self.load_req.consume();
        }
    }
}
