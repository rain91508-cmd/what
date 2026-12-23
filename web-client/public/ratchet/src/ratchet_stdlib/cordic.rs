//! CORDIC (COordinate Rotation DIgital Computer) in fixed
//! point: rotation mode (rotate a vector by an angle; sine /
//! cosine as the unit-vector special case) and vectoring mode
//! (magnitude and angle of a vector), as `#[cl_pure]` pure
//! helpers over `i32`, plus an iterative component
//! (`CordicIterCL`, one iteration per cycle) and a fully
//! pipelined component (`CordicPipeCL`, throughput 1).
//!
//! # Attribution / license
//!
//! Authored clean-room implementation of the textbook CORDIC
//! algorithm (Volder 1959; Walther 1971; as in standard
//! computer-arithmetic texts, e.g. Parhami, *Computer
//! Arithmetic*, and Ercegovac & Lang, *Digital Arithmetic*).
//! No RTL or other source was translated. File-level license:
//! MIT OR Apache-2.0, at the licensee's option (the crate's
//! dual license).
//!
//! # Formats and contract
//!
//! Angles are radians in Q2.30: an `i32` whose real value is
//! `v / 2^30`, range `[-2, 2)`. The vector components `x` /
//! `y` are plain `i32` in whatever scale the caller chooses
//! (Q1.30 unit vectors, `1.0 == 1 << 30`, are the canonical
//! case); the algorithm is scale-invariant except for
//! rounding. Each iteration grows the vector magnitude by
//! `sqrt(1 + 2^-2i)`; over 24 iterations the total gain is
//! `K = 1.6467602581...`. Headroom is the caller's contract:
//! the input magnitude must satisfy
//! `sqrt(x^2 + y^2) <= i32::MAX / K` (about `1.30e9`;
//! `i32::MAX / 2` is a safe sufficient bound) so no
//! intermediate overflows. Arithmetic is spelled
//! `wrapping_*` (the driver cannot prove the bounds), so a
//! contract violation wraps two's-complement, hardware-style,
//! rather than faulting.
//!
//! Iteration `i` (`0 <= i < iters`, `1 <= iters <= 24`,
//! asserted) is the pseudo-rotation by `sigma * atan(2^-i)`
//! with `sigma = +/-1`:
//! `x' = x - sigma * (y >> i)`, `y' = y + sigma * (x >> i)`,
//! `z' = z - sigma * atan(2^-i)`, where `>>` is the
//! arithmetic shift (floor division by `2^i`, so negative
//! components round toward negative infinity, a bias of at
//! most 1 ulp per iteration). The angle table
//! `atan(2^-i)` in Q2.30 and the inverse-gain table
//! `1 / prod_{i<iters} sqrt(1 + 2^-2i)` in Q30
//! (`cordic_gain_inv_q30`, value `v / 2^30`) are precomputed
//! constants, correctly rounded.
//!
//! Rotation mode (`cordic_rotate`) drives `z` to zero; it
//! converges for `|z| <= sum_i atan(2^-i) = 1.7432865...`
//! rad (about 99.88 degrees) at 24 iterations, slightly less
//! for fewer. Outside that range the residual `z` does not
//! reach zero and the result is the rotation by the clamped
//! angle, not the requested one; the returned residual makes
//! this observable. `cordic_rotate` returns the raw vector
//! (gain `K` included) and the residual angle;
//! `cordic_rotate_compensated` additionally multiplies both
//! components by `1 / K` (`cordic_gain_comp`: an `i64`
//! multiply by the Q30 inverse gain, arithmetic-shifted
//! right 30, i.e. floor rounding), so the output magnitude
//! equals the input magnitude up to rounding.
//! `cordic_sincos(z, iters)` is the compensated rotation of
//! the Q1.30 unit vector, returning `(cos, sin)` in Q1.30.
//!
//! Vectoring mode (`cordic_vector`) drives `y` to zero and
//! returns `(magnitude, angle, y_residual)`: the magnitude
//! is gain-compensated (same scale as the input), the angle
//! is Q2.30 radians. A vector with `x < 0` is pre-rotated by
//! pi (`(x, y) -> (-x, -y)`) with the angle accumulator
//! seeded at `+pi` (`y >= 0`) or `-pi` (`y < 0`). Pi itself
//! is outside Q2.30's `[-2, 2)` range, so the accumulator is
//! seeded with pi wrapped modulo 4 rad
//! (`cordic_pi_wrapped_q30() == round((pi - 4) * 2^30)`)
//! and the returned angle is the true angle modulo 4 rad,
//! mapped into `[-2, 2)`: true angles in `[2, pi]` come
//! back as `angle - 4` (in `[-2, -0.858)`), and true angles
//! in `[-pi, -2)` come back as `angle + 4`. A caller that
//! knows the input quadrant (equivalently, the sign of `x`
//! and `y`) can unwrap; angles with `|angle| < 2` rad
//! (about 114.6 degrees) are returned exactly as-is. The
//! zero vector returns magnitude 0 and an angle driven by
//! the iteration signs (meaningless); `y_residual` is the
//! uncompensated final `y`, near zero.
//!
//! Accuracy: the residual angle after `iters` iterations is
//! at most about `atan(2^-(iters-1))`, which dominates the
//! error; shift-floor rounding adds a few ulp. Measured
//! against `f64` over the full convergence range (unit
//! vector, `tests/cordic.rs`): at 20 iterations the
//! compensated component error and the vectoring angle
//! error are both below `2^-18` (measured max about
//! `1.9e-6`, i.e. `2^-19`), and the vectoring magnitude
//! error is below `1e-7` at unit scale; at 24 iterations
//! the component/angle errors are below `2^-21` (measured
//! about `1.2e-7` / `2.3e-7`). More iterations past about
//! 24 buy nothing at `i32` width: the shifts reach the ulp
//! floor, which is why `iters` is capped at 24.
//!
//! # Components
//!
//! Both components take `CordicReq { x, y, z, mode }` on
//! `issue` and present `(out_x, out_y, out_z)` under a
//! one-cycle `valid()` pulse, with the pure helpers'
//! compensated semantics: rotation mode presents the
//! gain-compensated rotated vector and the residual angle;
//! vectoring mode presents `(magnitude, y_residual, angle)`
//! in `(out_x, out_y, out_z)` and ignores `req.z`. Results
//! are bit-identical to `cordic_rotate_compensated` /
//! `cordic_vector` at the same iteration count (the
//! compensation is applied when the final iteration's
//! result is registered).
//!
//! `CordicIterCL<ITERS>`: iterative, one iteration per
//! cycle. `issue` is ready only while `!busy()` (a second
//! `issue` in the same cycle, or while busy, is not ready);
//! iteration 0 executes in the issue cycle's commit, so
//! `valid()` pulses exactly `ITERS` cycles after the issue
//! cycle. A new `issue` is accepted in the `valid()` cycle
//! itself (back-to-back period `ITERS`). The output
//! registers hold their values while idle and while the
//! next operation computes, until the next result lands.
//!
//! `CordicPipeCL<ITERS>`: fully pipelined, throughput 1
//! (`issue` always ready, one per cycle; a second `issue`
//! in the same cycle is not ready), latency exactly
//! `ITERS` cycles. Stage `k` is a register bank holding the
//! vector after iteration `k`; bubbles propagate as
//! `valid() == false` cycles. Outputs are meaningful only
//! when `valid()`; unlike the iterative component they do
//! not hold across bubbles (the output stage shifts every
//! cycle). Both components assert `1 <= ITERS <= 24` in
//! `construct` and are synth-marked.
//!
//! # Equivalence judge
//!
//! `tests/cordic.rs`: angle/gain tables against `f64`
//! recomputation, rotation of the unit vector and of
//! general vectors against `f64` over the convergence range
//! (error bounds asserted at 16/20/24 iterations, residual
//! bound), `cordic_sincos` against `f64` sin/cos,
//! vectoring magnitude/angle (with the modulo-4 unwrap)
//! against `f64` over all quadrants, raw-vs-compensated
//! gain relation, directed corners (zero vector, axes,
//! `x < 0` pre-rotation, range-edge angles, headroom-edge
//! magnitudes), deterministic randomized vectors,
//! `CordicIterCL` latency/busy/back-to-back/hold checks and
//! `CordicPipeCL` latency/throughput/bubble checks, both
//! bit-compared against the pure helpers in both modes.
//! Formal: a hand-written SystemVerilog twin of one
//! iteration step in `tests/cordic_formal/` is checked by
//! yosys SAT against an independently written behavioral
//! form: step16 and step32 PASS. The gain-compensation
//! multiply miter is solver-bound even at 12 bits (>5 min,
//! killed; recorded in `run.sh`), so gain compensation
//! rests on the f64/i128 goldens above. Result at landing:
//! tests pass in debug and release.

use ratchet::{cl_component, cl_impl, ClTrace, Pending};

pub use pure::{
    cordic_angle, cordic_gain_comp, cordic_gain_inv_q30, cordic_pi_wrapped_q30, cordic_rotate,
    cordic_rotate_compensated, cordic_sincos, cordic_step, cordic_vector, cordic_vector_init,
};

/// Maximum supported iteration count (the angle table has
/// entries `0..24`; past this the shifts reach the `i32`
/// ulp floor).
pub const CORDIC_MAX_ITERS: u32 = 24;

/// Convergence range limit at 24 iterations,
/// `sum_{i=0}^{23} atan(2^-i)` in Q2.30 (about
/// 1.7432865 rad). Rotation inputs with `|z|` beyond this
/// do not fully converge; see the module documentation.
pub const CORDIC_RANGE_Q30: i32 = 1_871_839_629;

#[ratchet::cl_pure]
pub mod pure {
    /// `atan(2^-i)` in Q2.30 radians, correctly rounded,
    /// for `i` in `0..24` (asserted). Entries from `i = 10`
    /// on are exact powers of two at this precision
    /// (`atan(2^-i)` differs from `2^-i` by less than half
    /// an ulp of Q2.30).
    pub fn cordic_angle(i: u32) -> i32 {
        assert!(i < 24);
        match i {
            0 => 843_314_857,
            1 => 497_837_829,
            2 => 263_043_837,
            3 => 133_525_159,
            4 => 67_021_687,
            5 => 33_543_516,
            6 => 16_775_851,
            7 => 8_388_437,
            8 => 4_194_283,
            9 => 2_097_149,
            10 => 1_048_576,
            11 => 524_288,
            12 => 262_144,
            13 => 131_072,
            14 => 65_536,
            15 => 32_768,
            16 => 16_384,
            17 => 8_192,
            18 => 4_096,
            19 => 2_048,
            20 => 1_024,
            21 => 512,
            22 => 256,
            _ => 128,
        }
    }

    /// Inverse CORDIC gain `1 / prod_{i<iters} sqrt(1 +
    /// 2^-2i)` in Q30 (real value `v / 2^30`), correctly
    /// rounded, for `iters` in `1..=24` (asserted). At 24
    /// iterations this is `652032874 / 2^30 = 0.6072529350...`.
    pub fn cordic_gain_inv_q30(iters: u32) -> i32 {
        assert!(iters >= 1 && iters <= 24);
        match iters {
            1 => 759_250_125,
            2 => 679_093_957,
            3 => 658_817_909,
            4 => 653_730_436,
            5 => 652_457_347,
            6 => 652_138_997,
            7 => 652_059_405,
            8 => 652_039_507,
            9 => 652_034_532,
            10 => 652_033_289,
            11 => 652_032_978,
            12 => 652_032_900,
            13 => 652_032_881,
            14 => 652_032_876,
            _ => 652_032_874,
        }
    }

    /// Pi wrapped modulo 4 rad into Q2.30's `[-2, 2)` range:
    /// `round((pi - 4) * 2^30) = -921707870` (about
    /// -0.8584073 rad). The vectoring angle accumulator is
    /// seeded with this (for `+pi`) or its negation (for
    /// `-pi`); see the module documentation on the
    /// modulo-4 angle convention.
    pub fn cordic_pi_wrapped_q30() -> i32 {
        -921_707_870
    }

    /// One CORDIC iteration (pseudo-rotation by
    /// `sigma * atan(2^-i)`): rotation mode
    /// (`vector == false`) picks `sigma = sign(z)` to drive
    /// `z` toward zero; vectoring mode (`vector == true`)
    /// picks `sigma = -sign(y)` to drive `y` toward zero
    /// (with `y == 0` taking `sigma = -1`). Shifts are
    /// arithmetic (floor). Requires `i < 24` (asserted via
    /// `cordic_angle`).
    pub fn cordic_step(x: i32, y: i32, z: i32, i: u32, vector: bool) -> (i32, i32, i32) {
        let sigma_pos = if vector { y < 0 } else { z >= 0 };
        let ang = cordic_angle(i);
        if sigma_pos {
            (
                x.wrapping_sub(y.wrapping_shr(i)),
                y.wrapping_add(x.wrapping_shr(i)),
                z.wrapping_sub(ang),
            )
        } else {
            (
                x.wrapping_add(y.wrapping_shr(i)),
                y.wrapping_sub(x.wrapping_shr(i)),
                z.wrapping_add(ang),
            )
        }
    }

    /// Gain compensation: `floor(v * (1 / K) )` for the
    /// `iters`-iteration gain, computed as an `i64` multiply
    /// by the Q30 inverse gain arithmetic-shifted right 30
    /// (floor rounding, bias at most 1 ulp).
    pub fn cordic_gain_comp(v: i32, iters: u32) -> i32 {
        let prod = (v as i64).wrapping_mul(cordic_gain_inv_q30(iters) as i64);
        prod.wrapping_shr(30) as i32
    }

    /// Raw rotation: rotate `(x, y)` by angle `z` (Q2.30
    /// radians) over `iters` iterations (`1..=24`,
    /// asserted). Returns `(x', y', z_residual)` with the
    /// CORDIC gain `K` included in `(x', y')`. Converges
    /// for `|z| <= 1.7432865...` rad; see the module
    /// documentation for headroom and accuracy.
    pub fn cordic_rotate(x: i32, y: i32, z: i32, iters: u32) -> (i32, i32, i32) {
        assert!(iters >= 1 && iters <= 24);
        let mut x = x;
        let mut y = y;
        let mut z = z;
        let mut i = 0u32;
        while i < iters {
            let step = cordic_step(x, y, z, i, false);
            x = step.0;
            y = step.1;
            z = step.2;
            i = i.wrapping_add(1);
        }
        (x, y, z)
    }

    /// Gain-compensated rotation: as `cordic_rotate`, but
    /// both output components are multiplied by `1 / K`, so
    /// the output magnitude equals the input magnitude up to
    /// rounding. Returns `(x', y', z_residual)`.
    pub fn cordic_rotate_compensated(x: i32, y: i32, z: i32, iters: u32) -> (i32, i32, i32) {
        let raw = cordic_rotate(x, y, z, iters);
        (
            cordic_gain_comp(raw.0, iters),
            cordic_gain_comp(raw.1, iters),
            raw.2,
        )
    }

    /// Sine/cosine: `(cos(z), sin(z))` in Q1.30
    /// (`1.0 == 1 << 30`) for `z` in Q2.30 radians within
    /// the convergence range, via the compensated rotation
    /// of the unit vector.
    pub fn cordic_sincos(z: i32, iters: u32) -> (i32, i32) {
        let r = cordic_rotate_compensated(1 << 30, 0, z, iters);
        (r.0, r.1)
    }

    /// Vectoring initialization: if `x < 0`, pre-rotate by
    /// pi, `(x, y) -> (-x, -y)`, and seed the angle
    /// accumulator at `+pi` (`y >= 0`) or `-pi` (`y < 0`),
    /// each wrapped modulo 4 rad into Q2.30; otherwise the
    /// vector is unchanged and the seed is 0. Returns
    /// `(x0, y0, z0)` ready for `cordic_step(.., true)`.
    pub fn cordic_vector_init(x: i32, y: i32) -> (i32, i32, i32) {
        if x < 0 {
            let seed = if y >= 0 {
                cordic_pi_wrapped_q30()
            } else {
                cordic_pi_wrapped_q30().wrapping_neg()
            };
            (x.wrapping_neg(), y.wrapping_neg(), seed)
        } else {
            (x, y, 0)
        }
    }

    /// Vectoring: magnitude and angle of `(x, y)` over
    /// `iters` iterations (`1..=24`, asserted). Returns
    /// `(magnitude, angle, y_residual)`: the magnitude is
    /// gain-compensated and in the input's scale, the angle
    /// is Q2.30 radians modulo 4 mapped into `[-2, 2)` (see
    /// the module documentation), and `y_residual` is the
    /// uncompensated final `y`, near zero.
    pub fn cordic_vector(x: i32, y: i32, iters: u32) -> (i32, i32, i32) {
        assert!(iters >= 1 && iters <= 24);
        let init = cordic_vector_init(x, y);
        let mut x = init.0;
        let mut y = init.1;
        let mut z = init.2;
        let mut i = 0u32;
        while i < iters {
            let step = cordic_step(x, y, z, i, true);
            x = step.0;
            y = step.1;
            z = step.2;
            i = i.wrapping_add(1);
        }
        (cordic_gain_comp(x, iters), z, y)
    }
}

/// CORDIC operating mode for `CordicReq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub enum CordicMode {
    /// Rotate `(x, y)` by `z`; present the compensated
    /// vector and the residual angle.
    Rotate,
    /// Magnitude/angle of `(x, y)` (`z` ignored); present
    /// `(magnitude, y_residual, angle)`.
    Vector,
}

/// One CORDIC operation issue: vector `(x, y)`, angle `z`
/// (Q2.30 radians, rotation mode only), and mode. See the
/// module documentation for formats and headroom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct CordicReq {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub mode: CordicMode,
}

/// Iterative CORDIC: one iteration per cycle, latency
/// exactly `ITERS` cycles from the issue cycle to the
/// `valid()` pulse (see module documentation).
#[cl_component(synth)]
pub struct CordicIterCL<const ITERS: usize> {
    #[state(default = 0)]
    pub x_q: i32,
    #[state(default = 0)]
    pub y_q: i32,
    #[state(default = 0)]
    pub z_q: i32,
    #[state(default = 0)]
    pub idx_q: u32,
    #[state(default = false)]
    pub busy_q: bool,
    #[state(default = false)]
    pub vec_q: bool,
    #[state(default = false)]
    pub valid_q: bool,
    #[state(default = 0)]
    pub out_x_q: i32,
    #[state(default = 0)]
    pub out_y_q: i32,
    #[state(default = 0)]
    pub out_z_q: i32,
    #[pending(vis = bypass)]
    pub req: Pending<CordicReq>,
}

impl<const ITERS: usize> CordicIterCL<ITERS> {
    pub fn construct() -> Self {
        assert!(
            ITERS >= 1 && ITERS <= 24,
            "CordicIterCL: ITERS must be in 1..=24"
        );
        Self::cl_new()
    }
}

#[cl_impl]
impl<const ITERS: usize> CordicIterCL<ITERS> {
    /// Present an operation; ready only while `!busy()`
    /// (including the `valid()` cycle of the previous
    /// operation). Iteration 0 executes in this cycle's
    /// commit.
    #[callee(rdy = !self.busy_q, vis = bypass)]
    pub fn issue(&mut self, req: CordicReq) {
        self.req.set(req);
    }

    /// An operation is computing (issue not ready).
    #[callee]
    pub fn busy(&self) -> bool {
        self.busy_q
    }

    /// Result valid: pulses for exactly one cycle, `ITERS`
    /// cycles after the issue cycle.
    #[callee]
    pub fn valid(&self) -> bool {
        self.valid_q
    }

    /// Result x: compensated rotated x (rotation) or
    /// magnitude (vectoring). Holds until the next result.
    #[callee]
    pub fn out_x(&self) -> i32 {
        self.out_x_q
    }

    /// Result y: compensated rotated y (rotation) or
    /// `y` residual (vectoring). Holds until the next
    /// result.
    #[callee]
    pub fn out_y(&self) -> i32 {
        self.out_y_q
    }

    /// Result z: residual angle (rotation) or vector angle
    /// modulo 4 rad in Q2.30 (vectoring). Holds until the
    /// next result.
    #[callee]
    pub fn out_z(&self) -> i32 {
        self.out_z_q
    }

    /// The iteration engine: on issue, initialize (with
    /// vectoring pre-rotation) and execute iteration 0; on
    /// later busy cycles execute one iteration per commit;
    /// the final iteration's result is gain-compensated
    /// into the output registers and pulses `valid_q` for
    /// the following cycle. Idle commits only drop
    /// `valid_q`; outputs hold.
    #[commit]
    pub fn up_iter(&mut self) {
        if self.req.valid() {
            let req = self.req.consume();
            let vec = req.mode == CordicMode::Vector;
            let init = if vec {
                pure::cordic_vector_init(req.x, req.y)
            } else {
                (req.x, req.y, req.z)
            };
            let step = pure::cordic_step(init.0, init.1, init.2, 0, vec);
            self.vec_q = vec;
            self.valid_q = false;
            if ITERS == 1 {
                self.out_x_q = pure::cordic_gain_comp(step.0, 1);
                self.out_y_q = if vec {
                    step.1
                } else {
                    pure::cordic_gain_comp(step.1, 1)
                };
                self.out_z_q = step.2;
                self.valid_q = true;
                self.busy_q = false;
            } else {
                self.x_q = step.0;
                self.y_q = step.1;
                self.z_q = step.2;
                self.idx_q = 1;
                self.busy_q = true;
            }
        } else if self.busy_q {
            let step = pure::cordic_step(self.x_q, self.y_q, self.z_q, self.idx_q, self.vec_q);
            if self.idx_q == (ITERS - 1) as u32 {
                self.out_x_q = pure::cordic_gain_comp(step.0, ITERS as u32);
                self.out_y_q = if self.vec_q {
                    step.1
                } else {
                    pure::cordic_gain_comp(step.1, ITERS as u32)
                };
                self.out_z_q = step.2;
                self.valid_q = true;
                self.busy_q = false;
            } else {
                self.x_q = step.0;
                self.y_q = step.1;
                self.z_q = step.2;
                self.idx_q = self.idx_q.wrapping_add(1);
            }
        } else {
            self.valid_q = false;
        }
    }
}

/// Fully pipelined CORDIC: throughput 1, latency exactly
/// `ITERS` cycles (see module documentation). Stage `k`
/// registers hold the vector after iteration `k`.
#[cl_component(synth)]
pub struct CordicPipeCL<const ITERS: usize> {
    #[state(default = [0; ITERS])]
    pub x_q: [i32; ITERS],
    #[state(default = [0; ITERS])]
    pub y_q: [i32; ITERS],
    #[state(default = [0; ITERS])]
    pub z_q: [i32; ITERS],
    #[state(default = [false; ITERS])]
    pub valid_q: [bool; ITERS],
    #[state(default = [false; ITERS])]
    pub vec_q: [bool; ITERS],
    #[pending(vis = bypass)]
    pub req: Pending<CordicReq>,
}

impl<const ITERS: usize> CordicPipeCL<ITERS> {
    pub fn construct() -> Self {
        assert!(
            ITERS >= 1 && ITERS <= 24,
            "CordicPipeCL: ITERS must be in 1..=24"
        );
        Self::cl_new()
    }
}

#[cl_impl]
impl<const ITERS: usize> CordicPipeCL<ITERS> {
    /// Present an operation; always ready, one per cycle.
    /// The result is presented `ITERS` cycles later.
    #[callee(vis = bypass)]
    pub fn issue(&mut self, req: CordicReq) {
        self.req.set(req);
    }

    /// Result valid (the cycle `ITERS` after an issue).
    #[callee]
    pub fn valid(&self) -> bool {
        self.valid_q[ITERS - 1]
    }

    /// Result x (see `CordicIterCL::out_x`). Meaningful
    /// only when `valid()`; does not hold across bubbles.
    #[callee]
    pub fn out_x(&self) -> i32 {
        self.x_q[ITERS - 1]
    }

    /// Result y (see `CordicIterCL::out_y`). Meaningful
    /// only when `valid()`.
    #[callee]
    pub fn out_y(&self) -> i32 {
        self.y_q[ITERS - 1]
    }

    /// Result z (see `CordicIterCL::out_z`). Meaningful
    /// only when `valid()`.
    #[callee]
    pub fn out_z(&self) -> i32 {
        self.z_q[ITERS - 1]
    }

    /// The pipeline shift: stages advance tail-to-head (so
    /// each stage reads its predecessor's old value),
    /// executing iteration `k` into stage `k`; the final
    /// stage load applies gain compensation. Stage 0 loads
    /// from the issued request (with vectoring
    /// pre-rotation), or a bubble when no issue.
    #[commit]
    pub fn up_pipe(&mut self) {
        let mut k = ITERS - 1;
        while k > 0 {
            let step = pure::cordic_step(
                self.x_q[k - 1],
                self.y_q[k - 1],
                self.z_q[k - 1],
                k as u32,
                self.vec_q[k - 1],
            );
            if k == ITERS - 1 {
                self.x_q[k] = pure::cordic_gain_comp(step.0, ITERS as u32);
                self.y_q[k] = if self.vec_q[k - 1] {
                    step.1
                } else {
                    pure::cordic_gain_comp(step.1, ITERS as u32)
                };
            } else {
                self.x_q[k] = step.0;
                self.y_q[k] = step.1;
            }
            self.z_q[k] = step.2;
            self.valid_q[k] = self.valid_q[k - 1];
            self.vec_q[k] = self.vec_q[k - 1];
            k = k.wrapping_sub(1);
        }
        if self.req.valid() {
            let req = self.req.consume();
            let vec = req.mode == CordicMode::Vector;
            let init = if vec {
                pure::cordic_vector_init(req.x, req.y)
            } else {
                (req.x, req.y, req.z)
            };
            let step = pure::cordic_step(init.0, init.1, init.2, 0, vec);
            if ITERS == 1 {
                self.x_q[0] = pure::cordic_gain_comp(step.0, 1);
                self.y_q[0] = if vec {
                    step.1
                } else {
                    pure::cordic_gain_comp(step.1, 1)
                };
            } else {
                self.x_q[0] = step.0;
                self.y_q[0] = step.1;
            }
            self.z_q[0] = step.2;
            self.valid_q[0] = true;
            self.vec_q[0] = vec;
        } else {
            self.valid_q[0] = false;
        }
    }
}
