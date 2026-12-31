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
//! Dataflow shapes follow Gemmini's systolic array
//! (UC Berkeley / Lawrence Berkeley National Laboratory),
//! specifically `PE.scala`, `Tile.scala`, and `Mesh.scala` at
//! commit `27e74cd9b676e24a904fd876fd841a81a9c9f429`.
//! `SystolicWsCL` follows the weight-stationary path;
//! `SystolicOsCL` follows the output-stationary operand
//! movement and stationary-accumulator path. Gemmini is
//! licensed under BSD-3-Clause:
//!
//! SPDX-License-Identifier: BSD-3-Clause
//! Copyright (c) 2018-2019, The Regents of the University of California
//! (Regents). All Rights Reserved.
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions are met:
//! 1. Redistributions of source code must retain the above copyright notice,
//!    this list of conditions and the following disclaimer.
//! 2. Redistributions in binary form must reproduce the above copyright notice,
//!    this list of conditions and the following disclaimer in the documentation
//!    and/or other materials provided with the distribution.
//! 3. Neither the name of the Regents nor the names of its contributors may be
//!    used to endorse or promote products derived from this software without
//!    specific prior written permission.
//! IN NO EVENT SHALL REGENTS BE LIABLE TO ANY PARTY FOR DIRECT, INDIRECT,
//! SPECIAL, INCIDENTAL, OR CONSEQUENTIAL DAMAGES, INCLUDING LOST PROFITS,
//! ARISING OUT OF THE USE OF THIS SOFTWARE AND ITS DOCUMENTATION, EVEN IF
//! REGENTS HAS BEEN ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//! REGENTS SPECIFICALLY DISCLAIMS ANY WARRANTIES, INCLUDING, BUT NOT LIMITED
//! TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
//! PURPOSE. THE SOFTWARE AND ACCOMPANYING DOCUMENTATION, IF ANY, PROVIDED
//! HEREUNDER IS PROVIDED "AS IS". REGENTS HAS NO OBLIGATION TO PROVIDE
//! MAINTENANCE, SUPPORT, UPDATES, ENHANCEMENTS, OR MODIFICATIONS.
//!
//! Ratchet modifications: these are cycle-level re-derivations
//! with explicit signed-int8 / i32 wrapping arithmetic and
//! Ratchet-specific valid-only interfaces. The OS tile narrows
//! Gemmini's dual-accumulator/propagate mechanism to one local
//! accumulator and one operation in flight. MX/FP/LUT modes,
//! transposer, DMA, accumulator memory, and accelerator
//! integration are not included. No full Gemmini equivalence
//! is claimed.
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

use ratchet::{cl_component, cl_impl, ClTrace, Pending};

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

/// One OS reduction-step pair: `a[r]` is the activation for output row `r`
/// and `b[c]` is the weight for output column `c`. The first and final
/// reduction steps carry `first` and `last` respectively.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct SystolicOsBeat<const ROWS: usize, const COLS: usize> {
    pub a: [i8; ROWS],
    pub b: [i8; COLS],
    pub first: bool,
    pub last: bool,
}

/// Output-stationary signed-int8 systolic matrix-multiply tile.
///
/// Each issue is one reduction step: for step `k`, `a[r]` supplies A[r,k]
/// and `b[c]` supplies B[k,c]. Activations flow right across each row and
/// weights flow down each column. Input-edge skew delays A row `r` by `r`
/// cycles and B column `c` by `c` cycles, so the same reduction step reaches
/// PE(r,c) on both paths together. Each PE retains its i32 partial sum until
/// the next `first` marker.
///
/// `first` clears the previous partial sum before including that step's
/// product; `last` marks the final reduction step. The completed matrix is
/// sampled with the one-cycle `out_valid` pulse. If the final issue call is
/// in cycle `t`, `out_valid` pulses in cycle `t + ROWS + COLS`. `out()` holds
/// the last completed matrix until a later operation completes. Calls to
/// `issue` are always accepted at most once per cycle; omitting a call is a
/// bubble that advances every path. There is no PE backpressure. Only one
/// operation may be in flight: a new `first` before the previous `out_valid`
/// pulse, a non-first step outside an operation, or a missing reduction
/// boundary is a protocol error (asserted when the beat is consumed).
///
/// Products are signed i8 × signed i8, accumulated with wrapping i32
/// addition and no saturation or requantization. Construct/reset clears the
/// mesh, partial sums, and framing state.
#[cl_component(synth)]
pub struct SystolicOsCL<const ROWS: usize, const COLS: usize> {
    /// Stationary output partial sums, one per PE.
    #[state(default = [[0; COLS]; ROWS])]
    pub acc_q: [[i32; COLS]; ROWS],
    /// Activation operand and its valid/first/last tags moving right.
    #[state(default = [[0; COLS]; ROWS])]
    pub a_q: [[i8; COLS]; ROWS],
    #[state(default = [[false; COLS]; ROWS])]
    pub a_valid_q: [[bool; COLS]; ROWS],
    #[state(default = [[false; COLS]; ROWS])]
    pub a_first_q: [[bool; COLS]; ROWS],
    #[state(default = [[false; COLS]; ROWS])]
    pub a_last_q: [[bool; COLS]; ROWS],
    /// Weight operand moving down.
    #[state(default = [[0; COLS]; ROWS])]
    pub b_q: [[i8; COLS]; ROWS],
    /// Left-edge A skew and top-edge B skew.
    #[state(default = [[0; ROWS]; ROWS])]
    pub a_skew_q: [[i8; ROWS]; ROWS],
    #[state(default = [[false; ROWS]; ROWS])]
    pub a_skew_valid_q: [[bool; ROWS]; ROWS],
    #[state(default = [[false; ROWS]; ROWS])]
    pub a_skew_first_q: [[bool; ROWS]; ROWS],
    #[state(default = [[false; ROWS]; ROWS])]
    pub a_skew_last_q: [[bool; ROWS]; ROWS],
    #[state(default = [[0; COLS]; COLS])]
    pub b_skew_q: [[i8; COLS]; COLS],
    /// Last completed output matrix and its one-cycle completion pulse.
    #[state(default = [[0; COLS]; ROWS])]
    pub out_q: [[i32; COLS]; ROWS],
    #[state(default = false)]
    pub out_valid_q: bool,
    /// Input framing remains active through bubbles; the operation remains
    /// in flight until its final token reaches the bottom-right PE.
    #[state(default = false)]
    pub input_active: bool,
    #[state(default = false)]
    pub op_in_flight: bool,
    #[pending(vis = bypass)]
    pub req: Pending<SystolicOsBeat<ROWS, COLS>>,
}

impl<const ROWS: usize, const COLS: usize> SystolicOsCL<ROWS, COLS> {
    pub fn construct() -> Self {
        assert!(ROWS >= 1, "SystolicOsCL: ROWS must be >= 1");
        assert!(COLS >= 1, "SystolicOsCL: COLS must be >= 1");
        Self::cl_new()
    }
}

#[cl_impl]
impl<const ROWS: usize, const COLS: usize> SystolicOsCL<ROWS, COLS> {
    /// Issue one A/B reduction-step pair. This is valid-only input; no call
    /// in a cycle inserts a bubble while the entire mesh still advances.
    #[callee(vis = bypass)]
    pub fn issue(&mut self, beat: SystolicOsBeat<ROWS, COLS>) {
        self.req.set(beat);
    }

    /// Last completed output matrix. Meaningful when `out_valid()` is high.
    #[callee]
    pub fn out(&self) -> [[i32; COLS]; ROWS] {
        self.out_q
    }

    /// One-cycle pulse when the final reduction token has reached the
    /// bottom-right PE and the full output matrix is ready.
    #[callee]
    pub fn out_valid(&self) -> bool {
        self.out_valid_q
    }

    /// Advance the complete OS mesh every cycle. The A-side tags establish
    /// paired-token validity at each PE; B follows the same edge/mesh delay.
    #[commit]
    pub fn up_grid(&mut self) {
        let (beat, beat_valid) = if self.req.valid() {
            (self.req.consume(), true)
        } else {
            (
                SystolicOsBeat {
                    a: [0i8; ROWS],
                    b: [0i8; COLS],
                    first: false,
                    last: false,
                },
                false,
            )
        };
        let a_values: [i8; ROWS] = beat.a;
        let b_values: [i8; COLS] = beat.b;

        if beat_valid {
            if beat.first {
                assert!(!self.input_active, "SystolicOsCL: nested first marker");
                assert!(!self.op_in_flight, "SystolicOsCL: overlapping operations");
                self.op_in_flight = true;
                self.input_active = !beat.last;
            } else {
                assert!(self.input_active, "SystolicOsCL: beat without first marker");
                if beat.last {
                    self.input_active = false;
                }
            }
        }

        let mut a_edge = [0i8; ROWS];
        let mut a_edge_valid = [false; ROWS];
        let mut a_edge_first = [false; ROWS];
        let mut a_edge_last = [false; ROWS];
        for r in 0..ROWS {
            if r == 0 {
                a_edge[r] = a_values[r];
                a_edge_valid[r] = beat_valid;
                a_edge_first[r] = beat_valid && beat.first;
                a_edge_last[r] = beat_valid && beat.last;
            } else {
                let skew_row: [i8; ROWS] = self.a_skew_q[r];
                let valid_row: [bool; ROWS] = self.a_skew_valid_q[r];
                let first_row: [bool; ROWS] = self.a_skew_first_q[r];
                let last_row: [bool; ROWS] = self.a_skew_last_q[r];
                a_edge[r] = skew_row[r - 1];
                a_edge_valid[r] = valid_row[r - 1];
                a_edge_first[r] = first_row[r - 1];
                a_edge_last[r] = last_row[r - 1];
            }
        }

        let mut b_edge = [0i8; COLS];
        for c in 0..COLS {
            if c == 0 {
                b_edge[c] = b_values[c];
            } else {
                let skew_row: [i8; COLS] = self.b_skew_q[c];
                b_edge[c] = skew_row[c - 1];
            }
        }

        let mut a_next = [[0i8; COLS]; ROWS];
        let mut a_valid_next = [[false; COLS]; ROWS];
        let mut a_first_next = [[false; COLS]; ROWS];
        let mut a_last_next = [[false; COLS]; ROWS];
        let mut b_next = [[0i8; COLS]; ROWS];
        let mut acc_next = self.acc_q;
        for r in 0..ROWS {
            let a_row: [i8; COLS] = self.a_q[r];
            let a_valid_row: [bool; COLS] = self.a_valid_q[r];
            let a_first_row: [bool; COLS] = self.a_first_q[r];
            let a_last_row: [bool; COLS] = self.a_last_q[r];
            let b_row: [i8; COLS] = self.b_q[r];
            let acc_row: [i32; COLS] = self.acc_q[r];
            let b_above_row: [i8; COLS] = if r > 0 { self.b_q[r - 1] } else { [0i8; COLS] };
            for c in 0..COLS {
                if c == 0 {
                    a_next[r][c] = a_edge[r];
                    a_valid_next[r][c] = a_edge_valid[r];
                    a_first_next[r][c] = a_edge_first[r];
                    a_last_next[r][c] = a_edge_last[r];
                } else {
                    a_next[r][c] = a_row[c - 1];
                    a_valid_next[r][c] = a_valid_row[c - 1];
                    a_first_next[r][c] = a_first_row[c - 1];
                    a_last_next[r][c] = a_last_row[c - 1];
                }
                if r == 0 {
                    b_next[r][c] = b_edge[c];
                } else {
                    b_next[r][c] = b_above_row[c];
                }
                if a_valid_row[c] {
                    let partial = if a_first_row[c] { 0 } else { acc_row[c] };
                    acc_next[r][c] =
                        partial.wrapping_add((a_row[c] as i32).wrapping_mul(b_row[c] as i32));
                }
            }
        }

        let mut a_skew_next = [[0i8; ROWS]; ROWS];
        let mut a_skew_valid_next = [[false; ROWS]; ROWS];
        let mut a_skew_first_next = [[false; ROWS]; ROWS];
        let mut a_skew_last_next = [[false; ROWS]; ROWS];
        for r in 0..ROWS {
            let skew_row: [i8; ROWS] = self.a_skew_q[r];
            let valid_row: [bool; ROWS] = self.a_skew_valid_q[r];
            let first_row: [bool; ROWS] = self.a_skew_first_q[r];
            let last_row: [bool; ROWS] = self.a_skew_last_q[r];
            a_skew_next[r][0] = a_values[r];
            a_skew_valid_next[r][0] = beat_valid;
            a_skew_first_next[r][0] = beat_valid && beat.first;
            a_skew_last_next[r][0] = beat_valid && beat.last;
            for j in 1..ROWS {
                a_skew_next[r][j] = skew_row[j - 1];
                a_skew_valid_next[r][j] = valid_row[j - 1];
                a_skew_first_next[r][j] = first_row[j - 1];
                a_skew_last_next[r][j] = last_row[j - 1];
            }
        }

        let mut b_skew_next = [[0i8; COLS]; COLS];
        for c in 0..COLS {
            let skew_row: [i8; COLS] = self.b_skew_q[c];
            b_skew_next[c][0] = b_values[c];
            for j in 1..COLS {
                b_skew_next[c][j] = skew_row[j - 1];
            }
        }

        let a_valid_last_row: [bool; COLS] = self.a_valid_q[ROWS - 1];
        let a_last_last_row: [bool; COLS] = self.a_last_q[ROWS - 1];
        let done = a_valid_last_row[COLS - 1] && a_last_last_row[COLS - 1];
        self.a_q = a_next;
        self.a_valid_q = a_valid_next;
        self.a_first_q = a_first_next;
        self.a_last_q = a_last_next;
        self.b_q = b_next;
        self.a_skew_q = a_skew_next;
        self.a_skew_valid_q = a_skew_valid_next;
        self.a_skew_first_q = a_skew_first_next;
        self.a_skew_last_q = a_skew_last_next;
        self.b_skew_q = b_skew_next;
        self.acc_q = acc_next;
        self.out_valid_q = false;

        if done {
            assert!(
                self.op_in_flight,
                "SystolicOsCL: last marker without active operation"
            );
            assert!(
                !self.input_active,
                "SystolicOsCL: last reached mesh before input frame ended"
            );
            self.out_q = acc_next;
            self.out_valid_q = true;
            self.op_in_flight = false;
        }
    }
}
