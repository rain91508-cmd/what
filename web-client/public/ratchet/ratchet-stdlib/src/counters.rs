//! Counter family (library translation tranche item 5).
//!
//! Sources and attribution:
//! - `DeltaCounterCL` / `CounterCL`: translated from PULP common_cells
//!   `cc_delta_counter` / `cc_counter` (ETH Zurich / University of
//!   Bologna, Solderpad Hardware License v0.51; `cc_counter` is
//!   `cc_delta_counter` with delta tied to 1). Semantics preserved:
//!   priority clear > load > enable; the count register is Width+1 bits
//!   internally, so the transient overflow output is the extra bit
//!   (asserted from the wrap/underflow crossing until the accumulator
//!   crosses back); the sticky overflow flag is set when an enabled
//!   step crosses the Width-bit boundary, holds until clear or load,
//!   and clear/load win over a same-cycle set.
//! - `WrapCounterCL` and `pure::range_counter_next`: translated from
//!   Chisel `chisel3.util.Counter` (Apache-2.0). Semantics preserved:
//!   value starts at the range head, `inc` returns the combinational
//!   wrap indication (value == range last) for the cycle it is called,
//!   the incremented/wrapped value is visible the next cycle, reset
//!   beats enable (Range `apply` form), and a length-1 counter is a
//!   constant whose inc always reports wrap.
//! - `TripCounterCL` and its pure helpers: translated from PULP
//!   common_cells `cc_trip_counter` (ETH Zurich and University of
//!   Bologna, Copyright 2025, Solderpad Hardware License v0.51 with
//!   Apache-2.0 election; author Luca Colagrande). Modified for Ratchet:
//!   translated to Rust CL with a cycle-level interface and assertion;
//!   exact-bound trip and clear behavior are preserved.
//!
//! Equivalence judge: `cc_counter`/`cc_delta_counter` original
//! SystemVerilog simulated under Icarus Verilog with a directed +
//! seeded-random stimulus (239 cycles, Width=4, sticky and transient
//! instances in parallel, plus `cc_counter`); stimulus and expected
//! post-edge outputs are embedded in `tests/counters.rs` and replayed
//! cycle by cycle. Result: exact match on q/overflow for all three
//! instances. Chisel `Counter` has no Scala toolchain available here;
//! it was translated from a source read of `Counter.scala` and is
//! checked against directed cases derived from that source (stated
//! as source-read spec, not simulation equivalence).
//!
//! Contract differences from the originals:
//! - Inputs arrive as one `step` callee call per cycle (a second call
//!   in the same cycle is not ready, mirroring one wire value per
//!   cycle); outputs are query callees reading registered state, so a
//!   query in the step cycle returns the pre-step value and the new
//!   value is visible from the next cycle — the same edge timing as
//!   the SV/Chisel registers. No `step` call in a cycle = hold
//!   (enable low), except `WrapCounterCL` where it also means the
//!   wrap return is simply not observed that cycle. Ready class E under
//!   this mapping: no ready signal upstream to mask — `step` is always
//!   accepted once per cycle and outputs are registered, cycle-exact
//!   (replay-exact for the cc forms; source-read spec for `WrapCounterCL`).
//! - Reset is the CL state default (all-zero / range head), applied
//!   synchronously under edge-aligned reset (synth D9); the SV async
//!   active-low `rst_ni` has no separate port.
//! - Both overflow bits (extra accumulator bit and sticky flag) are
//!   maintained regardless of `STICKY`; the SV generates only the
//!   selected one. Observable behavior is identical; the unselected
//!   bit is dead state a synthesis pass can drop.
//! - `WrapCounterCL` covers the `Counter(n)` / `Counter(cond, n)`
//!   form (0..n-1, step 1) as a component; the general Range form
//!   (non-zero head, step != 1, down-counting) is provided as the
//!   pure next-state helper `pure::range_counter_next` for embedding
//!   in a parent component, since Chisel's Counter is inline logic in
//!   the containing module rather than a module itself. Chisel allows
//!   several `inc()` call sites (last assignment wins); the CL form
//!   has one `step` call site, so the parent computes one enable.

use ratchet::{cl_component, cl_impl, Bits, ClTrace, Pending};

/// Inputs for one `DeltaCounterCL` cycle (the SV input wires).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct DeltaCounterInputs<const W: usize> {
    pub clr: bool,
    pub en: bool,
    pub load: bool,
    pub down: bool,
    pub delta: Bits<W>,
    pub d: Bits<W>,
}

/// Inputs for one `CounterCL` cycle (delta tied to 1, as in SV).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct CounterInputs<const W: usize> {
    pub clr: bool,
    pub en: bool,
    pub load: bool,
    pub down: bool,
    pub d: Bits<W>,
}

/// Inputs for one `WrapCounterCL` cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct WrapCounterInputs {
    pub enable: bool,
    pub reset: bool,
}

/// Inputs for one `TripCounterCL` cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct TripCounterInputs<const W: usize> {
    pub clr: bool,
    pub en: bool,
    pub delta: Bits<W>,
    pub bound: Bits<W>,
}

/// Combinational status returned by `TripCounterCL::step` for this cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ClTrace)]
pub struct TripCounterOutputs {
    pub last: bool,
    pub trip: bool,
}

#[ratchet::cl_pure]
pub mod pure {
    use ratchet::Bits;

    pub use super::{CounterInputs, DeltaCounterInputs, TripCounterInputs};

    /// Full counter state: the Width-bit count, the extra accumulator
    /// bit (transient overflow), and the sticky overflow flag.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CounterState<const W: usize> {
        pub q: Bits<W>,
        pub ext: bool,
        pub sticky: bool,
    }

    /// `cc_delta_counter` next state. Priority clear > load > enable.
    /// The accumulator is Width+1 bits: `ext` toggles exactly when an
    /// enabled step carries/borrows out of the Width-bit count.
    pub fn delta_counter_next<const W: usize>(
        state: CounterState<W>,
        inp: DeltaCounterInputs<W>,
    ) -> CounterState<W> {
        if inp.clr {
            return CounterState {
                q: Bits::<W>::ZERO,
                ext: false,
                sticky: false,
            };
        }
        if inp.load {
            return CounterState {
                q: inp.d,
                ext: false,
                sticky: false,
            };
        }
        if !inp.en {
            return state;
        }
        // Sticky set condition, from the SV: down-step larger than the
        // count, or up-step past the all-ones maximum. Once set it
        // holds (clear/load handled above win over the set).
        let crosses = if inp.down {
            inp.delta > state.q
        } else {
            state.q > Bits::<W>::ONES - inp.delta
        };
        let sticky = state.sticky || crosses;
        if inp.down {
            CounterState {
                q: state.q - inp.delta,
                ext: state.ext != crosses,
                sticky,
            }
        } else {
            CounterState {
                q: state.q + inp.delta,
                ext: state.ext != crosses,
                sticky,
            }
        }
    }

    /// `cc_counter` next state: delta tied to 1.
    pub fn counter_next<const W: usize>(
        state: CounterState<W>,
        inp: CounterInputs<W>,
    ) -> CounterState<W> {
        delta_counter_next(
            state,
            DeltaCounterInputs {
                clr: inp.clr,
                en: inp.en,
                load: inp.load,
                down: inp.down,
                delta: Bits::<W>::from_u64(1),
                d: inp.d,
            },
        )
    }

    /// Chisel `Counter` Range-form next state, returning
    /// `(next_value, wrap)`. `wrap` is the combinational indication
    /// Chisel's `inc()` returns: true in a cycle where enable is set,
    /// reset is clear, and the current value is the range last (or
    /// the range has length 1, where inc always wraps). Reset beats
    /// enable and suppresses wrap, matching the Range `apply` form.
    /// `step` is the absolute step; `down` selects a decreasing range
    /// (head > last). The caller guarantees head/last/step describe a
    /// valid Chisel range (last reachable from head by step).
    pub fn range_counter_next(
        value: u32,
        head: u32,
        last: u32,
        step: u32,
        down: bool,
        enable: bool,
        reset: bool,
    ) -> (u32, bool) {
        if reset {
            return (head, false);
        }
        if !enable {
            return (value, false);
        }
        if value == last {
            (head, true)
        } else if down {
            (value - step, false)
        } else {
            (value + step, false)
        }
    }

    /// `cc_trip_counter` status outputs for the current registered count.
    /// `last` compares the current count to the current bound; `trip` is
    /// `last && en` and is not suppressed by `clr`.
    pub fn trip_counter_outputs<const W: usize>(
        q: Bits<W>,
        inp: TripCounterInputs<W>,
    ) -> super::TripCounterOutputs {
        let last = q == inp.bound;
        super::TripCounterOutputs {
            last,
            trip: last && inp.en,
        }
    }

    /// Next `cc_trip_counter` count. Synchronous clear and a trip both
    /// reset the count; otherwise an enabled step adds `delta` modulo
    /// 2^W. The caller separately checks the upstream exact-bound
    /// assertion with [`trip_counter_exceeds_bound`].
    pub fn trip_counter_next<const W: usize>(q: Bits<W>, inp: TripCounterInputs<W>) -> Bits<W> {
        if inp.clr || (q == inp.bound && inp.en) {
            Bits::<W>::ZERO
        } else if inp.en {
            q + inp.delta
        } else {
            q
        }
    }

    /// Whether the widened upstream sum `{0,q} + {0,delta}` exceeds
    /// `{0,bound}`. This avoids a W+1-bit intermediate, so it also works
    /// at Ratchet's maximum supported `Bits<512>` width.
    pub fn trip_counter_exceeds_bound<const W: usize>(
        q: Bits<W>,
        delta: Bits<W>,
        bound: Bits<W>,
    ) -> bool {
        if q > bound {
            true
        } else {
            delta > bound - q
        }
    }
}

/// PULP `cc_delta_counter`: up/down counter with variable delta.
/// `STICKY` selects the overflow output form (SV `StickyOverflow`).
#[cl_component(synth)]
pub struct DeltaCounterCL<const W: usize, const STICKY: bool> {
    #[state(default = Bits::<W>::ZERO)]
    pub q: Bits<W>,
    #[state(default = false)]
    pub ext: bool,
    #[state(default = false)]
    pub sticky: bool,
    #[pending]
    pub req: Pending<DeltaCounterInputs<W>>,
}

impl<const W: usize, const STICKY: bool> DeltaCounterCL<W, STICKY> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<const W: usize, const STICKY: bool> DeltaCounterCL<W, STICKY> {
    /// Present this cycle's input wires; the state update lands at
    /// the cycle edge (commit), as in the SV register.
    #[callee]
    pub fn step(&mut self, inp: DeltaCounterInputs<W>) {
        self.req.set(inp);
    }

    /// Current count (SV `q_o`, combinational read of the register).
    #[callee]
    pub fn q(&self) -> Bits<W> {
        self.q
    }

    /// Current overflow output (SV `overflow_o`).
    #[callee]
    pub fn overflow(&self) -> bool {
        if STICKY {
            self.sticky
        } else {
            self.ext
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.req.valid() {
            let inp = self.req.consume();
            let next = pure::delta_counter_next(
                pure::CounterState {
                    q: self.q,
                    ext: self.ext,
                    sticky: self.sticky,
                },
                inp,
            );
            self.q = next.q;
            self.ext = next.ext;
            self.sticky = next.sticky;
        }
    }
}

/// PULP `cc_counter`: up/down counter, delta tied to 1.
#[cl_component(synth)]
pub struct CounterCL<const W: usize, const STICKY: bool> {
    #[state(default = Bits::<W>::ZERO)]
    pub q: Bits<W>,
    #[state(default = false)]
    pub ext: bool,
    #[state(default = false)]
    pub sticky: bool,
    #[pending]
    pub req: Pending<CounterInputs<W>>,
}

impl<const W: usize, const STICKY: bool> CounterCL<W, STICKY> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<const W: usize, const STICKY: bool> CounterCL<W, STICKY> {
    #[callee]
    pub fn step(&mut self, inp: CounterInputs<W>) {
        self.req.set(inp);
    }

    #[callee]
    pub fn q(&self) -> Bits<W> {
        self.q
    }

    #[callee]
    pub fn overflow(&self) -> bool {
        if STICKY {
            self.sticky
        } else {
            self.ext
        }
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.req.valid() {
            let inp = self.req.consume();
            let next = pure::counter_next(
                pure::CounterState {
                    q: self.q,
                    ext: self.ext,
                    sticky: self.sticky,
                },
                inp,
            );
            self.q = next.q;
            self.ext = next.ext;
            self.sticky = next.sticky;
        }
    }
}

/// Chisel `Counter(n)` / `Counter(cond, n)`: counts 0..N-1, wrapping
/// to 0. `N` must be at least 1; N=1 is the constant-0 counter whose
/// step always reports wrap when enabled (Chisel length-1 form).
#[cl_component(synth)]
pub struct WrapCounterCL<const N: usize> {
    #[state(default = 0)]
    pub value: u32,
    #[pending]
    pub req: Pending<WrapCounterInputs>,
}

impl<const N: usize> WrapCounterCL<N> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<const N: usize> WrapCounterCL<N> {
    /// One Chisel cycle: `enable` is the `apply(cond, n)` gate (or
    /// the Range form's enable), `reset` the Range form's reset
    /// (beats enable). Returns the combinational wrap indication for
    /// this cycle, as `inc()` does; the new value is visible from
    /// the next cycle.
    #[callee]
    pub fn step(&mut self, inp: WrapCounterInputs) -> bool {
        self.req.set(inp);
        let last = if N <= 1 { 0 } else { (N - 1) as u32 };
        let (_, wrap) =
            pure::range_counter_next(self.value, 0, last, 1, false, inp.enable, inp.reset);
        wrap
    }

    /// Current count (Chisel `value`).
    #[callee]
    pub fn value(&self) -> u32 {
        self.value
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.req.valid() {
            let inp = self.req.consume();
            let last = if N <= 1 { 0 } else { (N - 1) as u32 };
            let (next, _) =
                pure::range_counter_next(self.value, 0, last, 1, false, inp.enable, inp.reset);
            self.value = next;
        }
    }
}

/// PULP `cc_trip_counter`: adds a programmable delta while counting and
/// clears automatically on the enabled cycle where the current count is
/// exactly equal to the programmable bound. `W` is the count width.
///
/// The source requires exact landing: an enabled non-trip step must not
/// exceed the bound. This component asserts that contract unless `clr`
/// is asserted. `step` returns the combinational `last`/`trip` flags from
/// the pre-edge count; the new count is visible from the next cycle.
#[cl_component(synth)]
pub struct TripCounterCL<const W: usize> {
    #[state(default = Bits::<W>::ZERO)]
    pub q: Bits<W>,
    #[pending]
    pub req: Pending<TripCounterInputs<W>>,
}

impl<const W: usize> TripCounterCL<W> {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl<const W: usize> TripCounterCL<W> {
    /// Present this cycle's inputs and return its combinational status.
    /// The returned flags use the current registered count; state updates
    /// at the cycle edge. Only one call is accepted per cycle.
    #[callee]
    pub fn step(&mut self, inp: TripCounterInputs<W>) -> TripCounterOutputs {
        let status = pure::trip_counter_outputs(self.q, inp);
        if inp.en && !status.last && !inp.clr {
            assert!(
                !pure::trip_counter_exceeds_bound(self.q, inp.delta, inp.bound),
                "TripCounterCL enabled increment exceeds bound without landing exactly"
            );
        }
        self.req.set(inp);
        status
    }

    /// Current registered count (`q_o`).
    #[callee]
    pub fn q(&self) -> Bits<W> {
        self.q
    }

    #[commit]
    pub fn up_state(&mut self) {
        if self.req.valid() {
            let inp = self.req.consume();
            self.q = pure::trip_counter_next(self.q, inp);
        }
    }
}
