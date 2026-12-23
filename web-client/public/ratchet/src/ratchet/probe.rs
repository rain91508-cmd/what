//! Probe layers (spec §1, ruled 2026-12-22 Q6–Q9; force/release
//! Q7 follow-up): declared, typed observation points, plus
//! testbench force/release on `rw` probes.
//!
//! A read probe is a separate component field
//! `#[probe(layer = "debug", expr = <expr>)] name: Probe<T>` whose
//! computed expression is evaluated end-of-tick (after COMMIT +
//! ONCE settle, like waveform sampling) when its layer is enabled.
//! `Probe<T>` is deliberately not `T`: no arithmetic, no `Deref`,
//! no extraction in checked code — reading a probe field inside
//! an action/callee/guard/pure body is a named error at the macro,
//! elaboration, and driver layers, so observation can never feed
//! design logic. Testbench code reads the last sampled value
//! through a typed [`ProbeHandle`] from `Sim::probe` (or
//! `Probe::sample` on a borrowed component).
//!
//! An `rw` probe names one storage field instead of a computed
//! expression: `#[probe(rw, layer = "debug", target = self.pc)]
//! pc_force: Probe<u64>`. A computed expression is not invertible,
//! so force is only defined on a direct storage target
//! (`#[state]` / `#[pending]` slot / `#[next]`, or a literal-index
//! element of an array of those). `ProbeHandle::force(v)` is a
//! serial testbench action between ticks: it writes the target
//! immediately and the force is *held* — reapplied at every tick
//! boundary while held (state/pending targets after COMMIT,
//! before ONCE; `#[next]` targets at end of ONCE, overriding the
//! design's next write) — until `release()`, which stops
//! reapplying and leaves the target at its last forced value
//! (no restore). A reset tick clears every held force. Forcing a
//! read-only probe, forcing while the probe's layer is disabled,
//! and forcing during a tick are named errors.
//!
//! Layers are flat strings (Q9) collected in a design-level
//! registry; `Sim::set_layer` toggles sampling per layer and
//! refuses to disable a layer with a held force.

use std::cell::Cell;
use std::rc::Rc;

/// A declared probe field's storage: the last end-of-tick sampled
/// value plus the held force value (`rw` probes), shared with
/// every [`ProbeHandle`] for this probe. Constructed by `cl_new`;
/// never a `cl_new` parameter.
pub struct Probe<T: Copy> {
    cell: Rc<Cell<Option<T>>>,
    forced: Rc<Cell<Option<T>>>,
}

impl<T: Copy> Probe<T> {
    #[doc(hidden)]
    pub fn __cl_new() -> Self {
        Probe {
            cell: Rc::new(Cell::new(None)),
            forced: Rc::new(Cell::new(None)),
        }
    }

    /// Last sampled value; `None` before the first tick (or reset
    /// tick) with this probe's layer enabled, and for an `rw`
    /// probe whose target was invalid/uninit at the last sample.
    /// Testbench/monitor context only — checked bodies may not
    /// touch probe fields.
    pub fn sample(&self) -> Option<T> {
        self.cell.get()
    }

    /// Held force value for an `rw` probe (`None` when released
    /// or read-only). Testbench context only; force/release go
    /// through [`ProbeHandle`], which also applies the write.
    pub fn forced(&self) -> Option<T> {
        self.forced.get()
    }

    #[doc(hidden)]
    pub fn __cl_cell(&self) -> Rc<Cell<Option<T>>> {
        self.cell.clone()
    }

    #[doc(hidden)]
    pub fn __cl_forced_cell(&self) -> Rc<Cell<Option<T>>> {
        self.forced.clone()
    }

    #[doc(hidden)]
    pub fn __cl_store(&self, v: T) {
        self.cell.set(Some(v));
    }

    #[doc(hidden)]
    pub fn __cl_store_opt(&self, v: Option<T>) {
        self.cell.set(v);
    }
}

/// Typed testbench handle to one declared probe, from
/// `Sim::probe::<T>("scope.name")`. Cloneable; sampling is a cell
/// read, so a handle never disturbs scheduling. `rw` handles
/// additionally force/release the probe's storage target
/// (between ticks only; see module docs).
#[derive(Clone)]
pub struct ProbeHandle<T: Copy> {
    path: String,
    layer: String,
    cell: Rc<Cell<Option<T>>>,
    forced: Rc<Cell<Option<T>>>,
    /// `Some(target path)` iff this is an `rw` probe.
    target: Option<String>,
    /// Immediate-apply closure for `rw` probes: writes the held
    /// force value into the target storage field.
    apply: Option<Rc<dyn Fn()>>,
    layer_on: Rc<Cell<bool>>,
    ticking: Rc<Cell<bool>>,
}

impl<T: Copy> ProbeHandle<T> {
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn __cl_new(
        path: String,
        layer: String,
        cell: Rc<Cell<Option<T>>>,
        forced: Rc<Cell<Option<T>>>,
        target: Option<String>,
        apply: Option<Rc<dyn Fn()>>,
        layer_on: Rc<Cell<bool>>,
        ticking: Rc<Cell<bool>>,
    ) -> Self {
        ProbeHandle {
            path,
            layer,
            cell,
            forced,
            target,
            apply,
            layer_on,
            ticking,
        }
    }

    /// Last end-of-tick sampled value; `None` until the first tick
    /// with the layer enabled (for `rw`, also while the target is
    /// invalid/uninit). While the layer is disabled the value is
    /// stale (not re-sampled), never cleared. A held force shows
    /// immediately: `force(v)` updates the sampled value to `v`.
    pub fn sample(&self) -> Option<T> {
        self.cell.get()
    }

    /// Full dotted path: `<component scope>.<probe field>`.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The probe's layer name.
    pub fn layer(&self) -> &str {
        &self.layer
    }

    /// Whether this probe was declared `rw` (forceable).
    pub fn is_rw(&self) -> bool {
        self.target.is_some()
    }

    /// Full dotted path of the storage field an `rw` probe
    /// forces (`<scope>.<field>` / `<scope>.<field>[i]`); `None`
    /// for a read-only computed probe.
    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    /// Held force value, if any.
    pub fn forced(&self) -> Option<T> {
        self.forced.get()
    }

    /// Force the `rw` target to `v` (error injection, spec §1
    /// Q7): writes the target storage immediately and holds the
    /// force — reapplied at every tick boundary (state/pending
    /// after COMMIT before ONCE; `#[next]` at end of ONCE) —
    /// until [`ProbeHandle::release`]. Re-forcing replaces the
    /// held value. Named errors: read-only probe, layer
    /// disabled, or called during a tick (force is a serial
    /// testbench action between ticks, never inside an action or
    /// a tick closure).
    pub fn force(&self, v: T) {
        let Some(target) = &self.target else {
            panic!(
                "CL hard error: force on read-only probe `{}` (layer {}): \
                 a computed probe expression is not invertible; declare \
                 #[probe(rw, layer = \"{}\", target = self.<field>)] on a \
                 storage field to force it (probe force/release, spec §1 Q7)",
                self.path, self.layer, self.layer
            );
        };
        assert!(
            !self.ticking.get(),
            "CL hard error: force on probe `{}` (target `{target}`) during a tick: \
             force/release are serial testbench actions between ticks, never \
             inside an action or tick closure (probe force/release, spec §1 Q7)",
            self.path
        );
        assert!(
            self.layer_on.get(),
            "CL hard error: force on probe `{}` (target `{target}`) while layer \
             \"{}\" is disabled: enable it with Sim::set_layer(\"{}\", true) first \
             (probe force/release, spec §1 Q7)",
            self.path, self.layer, self.layer
        );
        self.forced.set(Some(v));
        self.cell.set(Some(v));
        if let Some(apply) = &self.apply {
            apply();
        }
    }

    /// Release a held force: the target keeps its last forced
    /// value (no restore) and design writes proceed from the
    /// next tick. Releasing an unforced `rw` probe is a no-op.
    /// Named errors: read-only probe, or called during a tick.
    pub fn release(&self) {
        let Some(target) = &self.target else {
            panic!(
                "CL hard error: release on read-only probe `{}` (layer {}): \
                 only #[probe(rw, ...)] probes can be forced/released \
                 (probe force/release, spec §1 Q7)",
                self.path, self.layer
            );
        };
        assert!(
            !self.ticking.get(),
            "CL hard error: release on probe `{}` (target `{target}`) during a tick: \
             force/release are serial testbench actions between ticks, never \
             inside an action or tick closure (probe force/release, spec §1 Q7)",
            self.path
        );
        self.forced.set(None);
    }
}
