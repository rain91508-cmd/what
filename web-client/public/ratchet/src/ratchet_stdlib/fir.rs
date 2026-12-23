//! Finite impulse response (FIR) filter: exact dot product,
//! rounding/saturating output scaling as `#[cl_pure]` pure
//! helpers over `i32` samples/coefficients with an exact
//! `i64` accumulator, plus two synth components — a
//! sequential one-tap-per-cycle MAC (`FirSeqCL`) and a
//! fully parallel throughput-1 form (`FirParallelCL`).
//!
//! # Attribution / license
//!
//! Authored clean-room implementation of the textbook FIR
//! convolution `y[n] = sum_k coeffs[k] * x[n-k]` (standard
//! DSP texts, e.g. Oppenheim & Schafer, *Discrete-Time
//! Signal Processing*). No RTL or other source was
//! translated. File-level license: MIT OR Apache-2.0, at
//! the licensee's option (the crate's dual license).
//!
//! # Contract: ordering, accumulator bound, scaling
//!
//! Tap ordering: `coeffs[0]` multiplies the newest sample.
//! In the pure helpers `samples[k]` is `x[n-k]`, so
//! `fir_dot(samples, coeffs) = sum_k samples[k] * coeffs[k]`
//! is the (unscaled) output for the window ending at `n`.
//! The components maintain that window as a delay line
//! (`delay[0]` newest), shifting on each accepted sample;
//! the delay line starts zeroed, so early outputs are the
//! convolution against zero history.
//!
//! Accumulator: each product is exact in `i64`
//! (`|x * c| <= 2^62`), and `fir_dot` sums exactly (via an
//! `i128` intermediate) and returns the exact `i64` sum.
//! The caller bound is `sum_k |samples[k] * coeffs[k]| <=
//! i64::MAX`; under it every partial sum also fits, which
//! is what the sequential MAC relies on. Violating it is
//! loud, never wrapping: `fir_dot` asserts the exact sum
//! fits `i64`, and the sequential accumulator faults on
//! overflow. The bound is generous for fixed-point use:
//! Q1.15 samples/coefficients (`|x|, |c| <= 2^15`) give
//! terms `<= 2^30`, exact for `K <= 2^33`; even full-range
//! `i32` operands are exact for `K = 1`, and `K <= 64`
//! needs only `|x|, |c| <= 2^28`.
//!
//! Scaling: `fir_round_sat(acc, shift)` divides by
//! `2^shift` with round-half-away-from-zero (symmetric
//! about zero, magnitude rounding) and saturates to the
//! `i32` range. Every `shift` is defined: `shift = 0` is
//! a plain saturating resize; `shift >= 65` yields 0, and
//! `shift = 64` yields `-1` for `acc = i64::MIN`, else 0
//! (the discarded fraction reaches half only there).
//! `fir_parallel(samples, coeffs, shift)` is the composed
//! `fir_round_sat(fir_dot(samples, coeffs), shift)`.
//! Coefficients and shift are construct-time configuration
//! (plain fields) on both components; there is no
//! coefficient reload port.
//!
//! # Components and timing
//!
//! `FirParallelCL<K>`: throughput 1, latency exactly 1
//! cycle. `issue(sample)` is always ready (one per cycle);
//! the next cycle `valid()` is high and `out()` presents
//! `fir_parallel` over the delay line including the new
//! sample, for exactly that one cycle. On an idle cycle
//! only `valid()` falls; `out()` and the delay line hold.
//!
//! `FirSeqCL<K>`: sequential MAC, one tap per cycle.
//! `issue(sample)` is ready exactly when idle
//! (`in_ready()`; the callee `rdy` is the same condition),
//! and the accept cycle shifts the delay line and retires
//! tap 0. Taps `1..K` retire on the following cycles, so
//! `valid()` pulses for exactly one cycle at latency
//! exactly `K` cycles after the issue cycle (issue in
//! cycle `t`, `valid()` in cycle `t + K`; `K = 1` is
//! latency 1, throughput 1), with `out()` holding the
//! result thereafter until the next completion. The unit
//! is idle again in the `valid()` cycle, so back-to-back
//! issues have initiation interval exactly `K` cycles;
//! while busy `issue` is not ready (backpressure, no
//! sample is accepted or dropped silently — a `try_call`
//! returns `None`). Both components require `K >= 1`
//! (asserted in `construct`) and are synth-marked.
//!
//! # Equivalence judge
//!
//! `tests/fir.rs`: exact-integer golden convolution
//! (independent `i128` naive model) over deterministic
//! random sequences, rounding/saturation corners
//! exhaustive over small accumulators/shifts plus directed
//! `i64` extremes at every shift `0..=70` and `u32::MAX`,
//! impulse and step responses, sequential vs parallel vs
//! pure equality on shared sequences, latency /
//! throughput / backpressure cycle checks, and the `K = 1`
//! edge. Formal: a hand-written SystemVerilog twin of
//! `fir_dot` at `K = 4`, 8-bit operands in
//! `tests/fir_formal/` is checked by yosys SAT against the
//! behavioral signed sum: PASS (see that directory's
//! `run.sh` for the recorded run). Result at landing:
//! tests pass in debug and release, formal miter passes.

use ratchet::{cl_component, cl_impl, Pending};

pub use pure::{fir_dot, fir_parallel, fir_round_sat};

#[ratchet::cl_pure]
pub mod pure {
    /// Exact FIR dot product `sum_k samples[k] * coeffs[k]`
    /// (`samples[0]` / `coeffs[0]` newest; see module docs).
    /// Asserts the exact sum fits `i64` — the documented
    /// caller bound is `sum_k |samples[k] * coeffs[k]| <=
    /// i64::MAX`, under which this never fires. `K = 0`
    /// yields 0.
    pub fn fir_dot<const K: usize>(samples: [i32; K], coeffs: [i32; K]) -> i64 {
        let mut acc = 0i128;
        let mut k = 0usize;
        while k < K {
            acc += (samples[k] as i128) * (coeffs[k] as i128);
            k += 1;
        }
        assert!(
            acc >= -9223372036854775808i128 && acc <= 9223372036854775807i128,
            "fir_dot: exact sum exceeds i64 accumulator bound"
        );
        acc as i64
    }

    /// Divide `acc` by `2^shift`, round-half-away-from-zero,
    /// then saturate to `i32`. Defined for every `shift`
    /// (see module docs for `shift >= 63`).
    pub fn fir_round_sat(acc: i64, shift: u32) -> i32 {
        let mag = acc.unsigned_abs() as i128;
        let rounded_mag = if shift == 0 {
            mag
        } else if shift >= 65 {
            0
        } else {
            // Add half an ulp of the result, then drop
            // `shift` bits: magnitude rounding, so ties go
            // away from zero once the sign is reapplied.
            // shift <= 64 keeps both terms inside i128.
            (mag + (1i128).wrapping_shl(shift - 1)).wrapping_shr(shift)
        };
        let rounded = if acc < 0 {
            rounded_mag.wrapping_neg()
        } else {
            rounded_mag
        };
        if rounded > 2147483647i128 {
            2147483647
        } else if rounded < -2147483648i128 {
            -2147483648
        } else {
            rounded as i32
        }
    }

    /// One parallel FIR output:
    /// `fir_round_sat(fir_dot(samples, coeffs), shift)`.
    pub fn fir_parallel<const K: usize>(samples: [i32; K], coeffs: [i32; K], shift: u32) -> i32 {
        fir_round_sat(fir_dot(samples, coeffs), shift)
    }
}

/// Fully parallel FIR: throughput 1, latency exactly 1
/// cycle (see module docs). Coefficients and output
/// `shift` are construct-time configuration.
#[cl_component(synth)]
pub struct FirParallelCL<const K: usize> {
    #[state(default = [0; K])]
    pub delay: [i32; K],
    #[state(default = false)]
    pub valid_q: bool,
    #[state(default = 0)]
    pub out_q: i32,
    #[pending(vis = bypass)]
    pub req: Pending<i32>,
    pub coeffs: [i32; K],
    pub shift: u32,
}

impl<const K: usize> FirParallelCL<K> {
    pub fn construct(coeffs: [i32; K], shift: u32) -> Self {
        assert!(K >= 1, "FirParallelCL: K must be >= 1");
        Self::cl_new(coeffs, shift)
    }
}

#[cl_impl]
impl<const K: usize> FirParallelCL<K> {
    /// Present one sample; always ready, one per cycle.
    /// The output including this sample is presented next
    /// cycle.
    #[callee(vis = bypass)]
    pub fn issue(&mut self, sample: i32) {
        self.req.set(sample);
    }

    /// Result valid (the cycle after `issue`).
    #[callee]
    pub fn valid(&self) -> bool {
        self.valid_q
    }

    /// Scaled FIR output. Meaningful when `valid()`; holds
    /// its value on idle cycles.
    #[callee]
    pub fn out(&self) -> i32 {
        self.out_q
    }

    /// Shift the delay line on an accepted sample and
    /// register the parallel dot of the new window. On an
    /// idle cycle only `valid_q` falls.
    #[commit]
    pub fn up_pipe(&mut self) {
        if self.req.valid() {
            let sample = self.req.consume();
            let mut window = [0i32; K];
            window[0] = sample;
            let mut k = 1usize;
            while k < K {
                window[k] = self.delay[k - 1];
                k += 1;
            }
            self.delay = window;
            self.out_q = pure::fir_parallel(window, self.coeffs, self.shift);
            self.valid_q = true;
        } else {
            self.valid_q = false;
        }
    }
}

/// Sequential-MAC FIR: one tap per cycle, latency exactly
/// `K` cycles, initiation interval exactly `K` cycles
/// (see module docs). Coefficients and output `shift` are
/// construct-time configuration.
#[cl_component(synth)]
pub struct FirSeqCL<const K: usize> {
    #[state(default = [0; K])]
    pub delay: [i32; K],
    #[state(default = false)]
    pub busy: bool,
    #[state(default = 0)]
    pub idx_q: u32,
    #[state(default = 0)]
    pub acc_q: i64,
    #[state(default = false)]
    pub valid_q: bool,
    #[state(default = 0)]
    pub out_q: i32,
    #[pending(vis = bypass)]
    pub req: Pending<i32>,
    pub coeffs: [i32; K],
    pub shift: u32,
}

impl<const K: usize> FirSeqCL<K> {
    pub fn construct(coeffs: [i32; K], shift: u32) -> Self {
        assert!(K >= 1, "FirSeqCL: K must be >= 1");
        Self::cl_new(coeffs, shift)
    }
}

#[cl_impl]
impl<const K: usize> FirSeqCL<K> {
    /// Present one sample; ready exactly when idle. The
    /// accept cycle shifts the delay line and retires
    /// tap 0; `valid()` pulses `K` cycles later.
    #[callee(rdy = !self.busy, vis = bypass)]
    pub fn issue(&mut self, sample: i32) {
        self.req.set(sample);
    }

    /// Issue readiness: exactly the idle state.
    #[callee]
    pub fn in_ready(&self) -> bool {
        !self.busy
    }

    /// Result valid: one-cycle pulse `K` cycles after the
    /// issue cycle.
    #[callee]
    pub fn valid(&self) -> bool {
        self.valid_q
    }

    /// Scaled FIR output. Meaningful when `valid()`; holds
    /// its value until the next completion.
    #[callee]
    pub fn out(&self) -> i32 {
        self.out_q
    }

    /// One MAC cycle. Idle with an accepted issue: shift
    /// the delay line, accumulate tap 0 (completing at
    /// once when `K = 1`). Busy: accumulate tap `idx_q`;
    /// the last tap registers the scaled output, pulses
    /// `valid_q`, and returns to idle. Otherwise only
    /// `valid_q` falls.
    #[commit]
    pub fn up_mac(&mut self) {
        if self.busy {
            let idx = self.idx_q as usize;
            let acc = self.acc_q + (self.delay[idx] as i64) * (self.coeffs[idx] as i64);
            self.acc_q = acc;
            if idx + 1 >= K {
                self.out_q = pure::fir_round_sat(acc, self.shift);
                self.valid_q = true;
                self.busy = false;
                self.idx_q = 0;
            } else {
                self.idx_q = self.idx_q + 1;
                self.valid_q = false;
            }
        } else if self.req.valid() {
            let sample = self.req.consume();
            let mut window = [0i32; K];
            window[0] = sample;
            let mut k = 1usize;
            while k < K {
                window[k] = self.delay[k - 1];
                k += 1;
            }
            self.delay = window;
            let acc = (sample as i64) * (self.coeffs[0] as i64);
            self.acc_q = acc;
            if K == 1 {
                self.out_q = pure::fir_round_sat(acc, self.shift);
                self.valid_q = true;
                self.idx_q = 0;
            } else {
                self.idx_q = 1;
                self.busy = true;
                self.valid_q = false;
            }
        } else {
            self.valid_q = false;
        }
    }
}
