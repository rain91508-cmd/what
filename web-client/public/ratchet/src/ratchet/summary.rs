//! Derived summaries (§4) and registration data structures.
//!
//! Summaries are syntactic: macro-derived operation lists over field
//! names. The elaborator resolves them against each component's field
//! table (field classes are known there, not in the impl macro).

use crate::trace::{
    FieldTrace, SharedCapture, TraceGate, TraceLeaf, TraceSignalDef,
};
use crate::sv::{DivModSite, SynthClass, TypeLayout};
use crate::interface::ContractInfo;
use crate::{CallerInner, ClActions, ClComponent, CompHandle, DeclaredSummary, Target};
use std::cell::RefCell;
use std::rc::Rc;

/// Visibility class of a pending slot (§1, §5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vis {
    Bypass,
    Pipe,
}

impl Vis {
    pub fn name(&self) -> &'static str {
        match self {
            Vis::Bypass => "bypass",
            Vis::Pipe => "pipe",
        }
    }
}

/// Which element(s) of a field an access touches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elem {
    /// Whole field: a single slot, or a widened indexed access (§4 —
    /// dynamic index widens to the whole field; no index reasoning).
    Whole,
    /// A literal-index element.
    Index(usize),
    /// The indexed-family parameter (§3): refined to a concrete index
    /// per bound family entry at elaboration.
    Family,
}

/// A syntactic reference to a field (pending slot, next field, or other),
/// with element refinement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotRef {
    pub field: String,
    pub elem: Elem,
}

impl SlotRef {
    pub fn new(field: &str, elem: Elem) -> Self {
        SlotRef { field: field.to_string(), elem }
    }
}

/// Call form at a call site (§3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallForm {
    Call,
    TryCall,
    Rdy,
}

/// A call site inside an action body, through a `#[caller]` field.
#[derive(Clone, Debug)]
pub struct CallSite {
    pub caller_field: String,
    /// `Whole` = single caller field or dynamically-indexed caller array;
    /// `Index(i)` = literal element; `Family` never occurs here.
    pub elem: Elem,
    pub form: CallForm,
}

/// One operation kind a checked `#[cl_pure]` helper applies through its
/// single `&mut` parameter (§2 single-field form, audit fix A(a)). The
/// `#[cl_pure]` macro derives these from the helper's checked body and
/// emits a summary-descriptor function beside it; generated summary
/// code at a call site `pure::f(&mut self.field, ...)` invokes the
/// descriptor to charge exactly these parts to the calling action for
/// the named field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperOp {
    ValidTest,
    Peek,
    ConsumedTest,
    Set,
    Consume,
    PayloadWrite,
    Take,
    Get,
    /// Plain read of the field value.
    Read,
    /// Whole-value write through the parameter (`*out = v`, field
    /// assignment rooted at the parameter).
    Write,
    /// A dominating `try_consume()` before the set (§3): the slot is
    /// freed on every path, excluded from derived `rdy`.
    ConsumeBeforeSet,
    /// `push()` on a `PendingBatch` (§1 ruling A): charged as a
    /// set-write plus one batch-push site (derived `rdy` capacity
    /// conjunct counts sites, §3). Emitted once per push site.
    Push,
    /// `drain()` / `clear()` on a `PendingBatch`: charged as a
    /// consume-write (unique consumer, §1).
    Drain,
    /// `len()` / `is_empty()` / `is_full()` / `capacity()` on a
    /// `PendingBatch`: a control read (§4), guard-legal.
    ControlTest,
    /// Unclassifiable use of the parameter: charged conservatively
    /// with all parts for the field.
    All,
}

/// A derived summary (§4): six parts plus syntactic field reads/writes
/// and call sites. Reads are split by kind (valid-test / peek /
/// consumed-test) because §5's observable pairs are stated over kinds.
#[derive(Clone, Debug, Default)]
pub struct Summary {
    pub valid_tests: Vec<SlotRef>,
    pub peeks: Vec<SlotRef>,
    pub consumed_tests: Vec<SlotRef>,
    /// Batch occupancy reads (`len()`/`is_empty()`/`is_full()`/
    /// `capacity()`, §1 ruling A): control reads, the valid-test
    /// analogue for `PendingBatch`. Guard-legal; entries stay payload.
    pub control_tests: Vec<SlotRef>,
    /// One entry per `push()` site on a batch (not deduplicated):
    /// derived `rdy` requires room for this many entries (§3).
    /// Each push also appears once in `set_writes`.
    pub batch_pushes: Vec<SlotRef>,
    pub set_writes: Vec<SlotRef>,
    pub consume_writes: Vec<SlotRef>,
    pub payload_writes: Vec<SlotRef>,
    /// `take()` operations (resolved against field class later).
    pub takes: Vec<SlotRef>,
    /// `get()` operations (Poison state reads).
    pub gets: Vec<SlotRef>,
    /// Plain `self.field` reads not otherwise classified.
    pub field_reads: Vec<String>,
    /// `self.cfg_<field>()` const reads (§1 `Const<T>`): reads of a
    /// plain (config) field through the generated accessor. A const
    /// read is non-touching — no schedule edge, no parallel
    /// touch-set entry, no field-read charge (§4) — because the
    /// value is fixed at elaboration. Elaboration rejects a const
    /// read naming a non-plain field by name.
    pub const_reads: Vec<String>,
    /// Plain assignments `self.field = ..` / `self.field[i] = ..`.
    pub field_writes: Vec<String>,
    /// `&mut self.field` passed to a helper whose use of the parameter
    /// was unclassifiable (§2 single-field form): charged
    /// conservatively with all parts for that field.
    pub helper_mut: Vec<String>,
    /// Fields named by a `&mut self.field` checked-helper call (§2):
    /// recorded even when the helper's derived ops are empty, so phase
    /// writability of the named field is checked at elaboration.
    pub helper_mut_fields: Vec<SlotRef>,
    /// Whole-value writes through a helper's `&mut` parameter.
    pub helper_writes: Vec<SlotRef>,
    /// `&self.field` passed to a helper: charged reads.
    pub helper_ref: Vec<String>,
    pub calls: Vec<CallSite>,
    /// Slots freed on every path before each set (§3): excluded from
    /// derived `rdy`.
    pub consume_before_set: Vec<SlotRef>,
}

impl Summary {
    pub fn new() -> Self {
        Self::default()
    }

    /// Charge a checked helper's derived summary (§2 single-field
    /// form) to this action for the field named at the call site.
    /// Called by macro-generated summary code through the descriptor
    /// function `#[cl_pure]` emits beside each checked helper.
    pub fn charge_helper(&mut self, field: &str, elem: Elem, ops: &[HelperOp]) {
        let r = SlotRef::new(field, elem);
        if !self.helper_mut_fields.contains(&r) {
            self.helper_mut_fields.push(r.clone());
        }
        for op in ops {
            match op {
                HelperOp::ValidTest => self.valid_tests.push(r.clone()),
                HelperOp::Peek => self.peeks.push(r.clone()),
                HelperOp::ConsumedTest => self.consumed_tests.push(r.clone()),
                HelperOp::Set => self.set_writes.push(r.clone()),
                HelperOp::Consume => self.consume_writes.push(r.clone()),
                HelperOp::PayloadWrite => self.payload_writes.push(r.clone()),
                HelperOp::Take => self.takes.push(r.clone()),
                HelperOp::Get => self.gets.push(r.clone()),
                HelperOp::Read => self.field_reads.push(field.to_string()),
                HelperOp::Write => self.helper_writes.push(r.clone()),
                HelperOp::ConsumeBeforeSet => self.consume_before_set.push(r.clone()),
                HelperOp::Push => {
                    if !self.set_writes.contains(&r) {
                        self.set_writes.push(r.clone());
                    }
                    self.batch_pushes.push(r.clone());
                }
                HelperOp::Drain => {
                    if !self.consume_writes.contains(&r) {
                        self.consume_writes.push(r.clone());
                    }
                }
                HelperOp::ControlTest => {
                    if !self.control_tests.contains(&r) {
                        self.control_tests.push(r.clone());
                    }
                }
                HelperOp::All => self.helper_mut.push(field.to_string()),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldClass {
    State,
    Pending,
    Next,
    Caller,
    Plain,
    /// Declared probe field (§1 probe layers, ruled Q6): computed
    /// expression sampled end-of-tick when its layer is enabled.
    /// Never read by checked code, never schedule state.
    Probe,
}

impl FieldClass {
    pub fn name(&self) -> &'static str {
        match self {
            FieldClass::State => "#[state]",
            FieldClass::Pending => "#[pending]",
            FieldClass::Next => "#[next]",
            FieldClass::Caller => "#[caller]",
            FieldClass::Plain => "plain",
            FieldClass::Probe => "#[probe]",
        }
    }
}

/// Field shape: single value, fixed array (length known at registration),
/// or vec frozen at construct (cfg-sized; §1 fixed-size encoding).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Single,
    Array(usize),
    Vec(usize),
}

impl Shape {
    pub fn len(&self) -> usize {
        match self {
            Shape::Single => 1,
            Shape::Array(n) | Shape::Vec(n) => *n,
        }
    }
    pub fn is_single(&self) -> bool {
        matches!(self, Shape::Single)
    }
}

/// A subcomponent reference found in a component field at
/// registration: either a component embedded by value (its actions
/// would never tick — registration is explicit, `Sim::add`) or a
/// handle to a registered component (validated at elaboration to
/// belong to the same `Sim`).
#[derive(Clone, Debug)]
pub enum EmbeddedRef {
    Component(String),
    Handle { sim: u64, comp: usize },
}

/// Autoref dispatch detecting embedded components / handles in a
/// field value, mirroring the trace dispatch. The wrapper type
/// distinguishes the specific impls (`EmbeddedProbe<T>` for a
/// component / handle) from the fallback one autoref level deeper
/// (`&EmbeddedProbe<T>`), which plain `&T` impls cannot express
/// without coherence conflicts. Macro-generated registration code
/// calls this per field, peeling array/`Vec`/`Option`/tuple
/// containers syntactically and probing elementwise where the
/// element type is concrete (a generic container impl here would
/// resolve element dispatch to the empty fallback); elaboration
/// rejects `Component` refs and foreign-`Sim` handles. A component
/// or handle nested inside a plain struct field is not seen here —
/// the rustc driver storage/place walk rejects that form,
/// foreign-crate components included.
#[doc(hidden)]
pub struct EmbeddedProbe<'a, T>(pub &'a T);

#[doc(hidden)]
pub trait EmbeddedDispatch {
    fn __cl_embedded(self) -> Vec<EmbeddedRef>;
}

impl<T> EmbeddedDispatch for &EmbeddedProbe<'_, T> {
    fn __cl_embedded(self) -> Vec<EmbeddedRef> {
        Vec::new()
    }
}

impl<T: ClComponent + ClActions> EmbeddedDispatch for EmbeddedProbe<'_, T> {
    fn __cl_embedded(self) -> Vec<EmbeddedRef> {
        vec![EmbeddedRef::Component(
            std::any::type_name::<T>().to_string(),
        )]
    }
}

impl<T> EmbeddedDispatch for EmbeddedProbe<'_, CompHandle<T>> {
    fn __cl_embedded(self) -> Vec<EmbeddedRef> {
        vec![EmbeddedRef::Handle {
            sim: self.0.__cl_sim_token(),
            comp: self.0.id(),
        }]
    }
}

#[derive(Clone, Debug)]
pub struct FieldInfo {
    pub name: String,
    pub class: FieldClass,
    pub vis: Option<Vis>,
    pub shape: Shape,
    /// For a `#[next]` field `x_next`, the paired `#[state]` field `x`
    /// if it exists.
    pub paired_state: Option<String>,
    /// This `#[pending]` field holds `PendingBatch` storage (§1
    /// ruling A), not two-bit slots: push is not set (two pushers
    /// sequenced by vis/witness are a valid lifecycle, §5), and
    /// occupancy is control state.
    pub batch: bool,
    /// Embedded component / handle references in this field, found
    /// by [`EmbeddedDispatch`] at registration; validated at
    /// elaboration (embedded-by-value and foreign-`Sim` handles
    /// are elaboration errors: the component would be absent from
    /// tick).
    pub embedded: Vec<EmbeddedRef>,
    /// This field holds a subcomponent handle / embedded component
    /// reference (directly or in a container), per the registration
    /// probe — including behind a type alias, which the macro layer
    /// cannot classify. Interface-only access (§3): an action
    /// summary touching such a field is an elaboration error; the
    /// child is reached through a `#[caller]` interface. A handle
    /// nested inside a plain struct, or absent at registration
    /// (`Option`/`Vec` empty), is not seen here — the macro class
    /// assertion and the driver resolved-type walk cover those.
    pub handle: bool,
    /// Packed SV layout of the field type (P0, `ratchet::sv`), when
    /// computable in the registration context; `None` for generic
    /// payloads and wiring fields (driver layout pass resolves).
    pub layout: Option<TypeLayout>,
    /// For a `#[probe]` field, its layer name (§1 probe layers,
    /// flat strings Q9); `None` for every other class.
    pub probe_layer: Option<String>,
    /// For a `#[probe(rw, ...)]` field, the storage target as
    /// written (`pc`, `regs[3]`); `None` for read probes and
    /// every other class (probe force/release, spec probe Q7).
    pub probe_target: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Once,
    Commit,
}

/// Type-erased view of a caller field's binding state, for
/// elaboration and for waveform tracing (§9.1).
pub trait CallerState {
    fn target(&self) -> Option<Target>;
    fn declared(&self) -> Option<DeclaredSummary>;
    /// Interface contract bound via `bind_contract` (§3 API/impl).
    fn contract(&self) -> Option<ContractInfo> {
        None
    }
    /// Argument/return describe closures from the bound method's
    /// trace metadata, if bound.
    fn trace_describe(
        &self,
    ) -> Option<(
        Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
        Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    )>;
    /// The bound callee's derived-`rdy` function, if bound.
    fn rdy_fn(&self) -> Option<Rc<dyn Fn() -> bool>>;
    /// Install the trace call wrapper: captures argument/return
    /// leaves and the fired strobe into `capture` whenever `gate`
    /// is on. The original call function is restored by
    /// `uninstall_trace`.
    fn install_trace(&self, capture: SharedCapture, gate: TraceGate);
    fn uninstall_trace(&self);
    /// Identity of the underlying caller cell, for deduplication
    /// (forwarding aliases share one cell).
    fn cell_id(&self) -> usize;
}

impl<A: 'static, R: 'static> CallerState for RefCell<CallerInner<A, R>> {
    fn target(&self) -> Option<Target> {
        self.borrow().target.clone()
    }
    fn declared(&self) -> Option<DeclaredSummary> {
        self.borrow().declared.clone()
    }
    fn contract(&self) -> Option<ContractInfo> {
        self.borrow().contract.clone()
    }
    fn trace_describe(
        &self,
    ) -> Option<(
        Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
        Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    )> {
        self.borrow()
            .trace_meta
            .as_ref()
            .map(|m| (m.arg_describe.clone(), m.ret_describe.clone()))
    }
    fn rdy_fn(&self) -> Option<Rc<dyn Fn() -> bool>> {
        self.borrow().rdy_fn.clone()
    }
    fn install_trace(&self, capture: SharedCapture, gate: TraceGate) {
        let mut inner = self.borrow_mut();
        if inner.trace_orig_call_fn.is_some() {
            return; // already installed (alias reached twice)
        }
        let Some(orig) = inner.call_fn.clone() else {
            return;
        };
        let meta = inner.trace_meta.as_ref().map(|m| {
            (m.arg_sample.clone(), m.ret_sample.clone())
        });
        inner.trace_orig_call_fn = Some(orig.clone());
        inner.call_fn = Some(Rc::new(move |a: A| {
            if gate.get() {
                if let Some((arg_sample, _)) = &meta {
                    let mut leaves: Vec<TraceLeaf> = Vec::new();
                    arg_sample(&a, &mut leaves);
                    capture.borrow_mut().arg = leaves;
                }
            }
            let r = orig(a);
            if gate.get() {
                let mut c = capture.borrow_mut();
                if let Some((_, ret_sample)) = &meta {
                    let mut leaves: Vec<TraceLeaf> = Vec::new();
                    ret_sample(&r, &mut leaves);
                    c.ret = leaves;
                }
                c.fired = true;
            }
            r
        }));
    }
    fn uninstall_trace(&self) {
        let mut inner = self.borrow_mut();
        if let Some(orig) = inner.trace_orig_call_fn.take() {
            inner.call_fn = Some(orig);
        }
    }
    fn cell_id(&self) -> usize {
        self as *const Self as usize
    }
}

pub struct CompRecord {
    /// Component type name (the FST scope's component annotation).
    pub name: String,
    /// Synthesis class from `#[cl_component(synth|blackbox)]`
    /// (D1/D8); elaboration checks closure for `Synth`.
    pub synth: SynthClass,
    /// Instance name for tracing hierarchy, set by
    /// `Sim::add_named` / `Sim::name_comp`; `None` traces under the
    /// type name.
    pub instance_name: Option<String>,
    /// Interface contracts declared via
    /// `#[cl_component(implements = Ifc<..>)]` (§3 API/impl):
    /// elaboration checks each named method exists and its derived
    /// summary refines the per-method bound.
    pub interfaces: Vec<ContractInfo>,
    pub fields: Vec<FieldInfo>,
    /// Per-field trace metadata (§9.1), in field order; caller
    /// fields and `CompHandle` plain fields contribute none.
    pub trace_fields: Vec<FieldTrace>,
    pub reset: Rc<dyn Fn()>,
    pub auto_commit: Rc<dyn Fn()>,
    pub clear: Rc<dyn Fn()>,
}

pub struct ActionRecord {
    pub comp: usize,
    pub name: String,
    pub kind: ActionKind,
    pub summary: Summary,
    /// Div/mod sites in the body (D4 cost report), macro-collected.
    pub divmod: Vec<DivModSite>,
    /// Subset notes for the SV report (e.g. side-effecting assert).
    pub sv_notes: Vec<String>,
    pub exec: Rc<dyn Fn()>,
}

pub struct MethodRecord {
    pub comp: usize,
    pub name: String,
    pub summary: Summary,
    pub guard: Summary,
    pub vis: Option<Vis>,
    pub family: bool,
    /// Div/mod sites in body+guard (D4 cost report), macro-collected.
    pub divmod: Vec<DivModSite>,
    /// Subset notes for the SV report (e.g. side-effecting assert).
    pub sv_notes: Vec<String>,
}

/// One declared probe field (§1 probe layers): the registry entry
/// the elaborator/simulator sample end-of-tick and the design
/// snapshot exports. `sample` evaluates the computed expression
/// against the live component and stores into the probe cell;
/// `cell` is the same cell, type-erased for `Sim::probe::<T>`
/// downcasting; `describe` yields the probe value's trace leaves
/// under a path (snapshot/KDB naming, §9.1 leaf layout).
pub struct ProbeRecord {
    pub comp: usize,
    pub name: String,
    pub layer: String,
    pub sample: Rc<dyn Fn()>,
    pub cell: Rc<dyn std::any::Any>,
    pub type_name: String,
    pub describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
    /// `rw` probe storage target as written (`pc`, `regs[3]`);
    /// `None` for a read-only computed probe (Q7).
    pub target: Option<String>,
    /// Writes the held force value into the target (no-op when
    /// released); `None` for read probes.
    pub apply: Option<Rc<dyn Fn()>>,
    /// Tick-boundary apply point: end of ONCE for `#[next]`
    /// targets, after COMMIT before ONCE otherwise.
    pub apply_at_end: bool,
    /// Held-force cell, type-erased for handle downcasting.
    pub forced_cell: Rc<dyn std::any::Any>,
    pub is_forced: Rc<dyn Fn() -> bool>,
    pub clear_force: Rc<dyn Fn()>,
    /// Shared sampling toggle driven by `Sim::set_layer`.
    pub layer_on: std::rc::Rc<std::cell::Cell<bool>>,
}

pub struct CallerFieldRecord {
    pub comp: usize,
    pub name: String,
    pub elem: Option<usize>,
    pub state: Rc<dyn CallerState>,
}

/// Collects component/action/method registrations during `Sim::add`.
/// Macro-generated code calls these methods.
pub struct Registrar {
    pub comps: Vec<CompRecord>,
    pub actions: Vec<ActionRecord>,
    pub methods: Vec<MethodRecord>,
    pub caller_fields: Vec<CallerFieldRecord>,
    pub probes: Vec<ProbeRecord>,
}

impl Registrar {
    pub fn new() -> Self {
        Registrar {
            comps: Vec::new(),
            actions: Vec::new(),
            methods: Vec::new(),
            caller_fields: Vec::new(),
            probes: Vec::new(),
        }
    }

    pub fn comp(
        &mut self,
        name: &str,
        synth: SynthClass,
        fields: Vec<FieldInfo>,
        trace_fields: Vec<FieldTrace>,
        reset: Rc<dyn Fn()>,
        auto_commit: Rc<dyn Fn()>,
        clear: Rc<dyn Fn()>,
    ) -> usize {
        let id = self.comps.len();
        self.comps.push(CompRecord {
            name: name.to_string(),
            synth,
            instance_name: None,
            interfaces: Vec::new(),
            fields,
            trace_fields,
            reset,
            auto_commit,
            clear,
        });
        id
    }

    /// Record declared interface contracts for a component
    /// (§3 API/impl); called by macro-generated registration when
    /// `implements = ..` is present.
    pub fn interfaces(&mut self, comp: usize, contracts: Vec<ContractInfo>) {
        self.comps[comp].interfaces.extend(contracts);
    }

    pub fn action(
        &mut self,
        comp: usize,
        name: &str,
        kind: ActionKind,
        summary: Summary,
        divmod: Vec<DivModSite>,
        sv_notes: Vec<String>,
        exec: Rc<dyn Fn()>,
    ) {
        self.actions.push(ActionRecord {
            comp,
            name: name.to_string(),
            kind,
            summary,
            divmod,
            sv_notes,
            exec,
        });
    }

    pub fn method(
        &mut self,
        comp: usize,
        name: &str,
        summary: Summary,
        guard: Summary,
        vis: Option<Vis>,
        family: bool,
        divmod: Vec<DivModSite>,
        sv_notes: Vec<String>,
    ) {
        self.methods.push(MethodRecord {
            comp,
            name: name.to_string(),
            summary,
            guard,
            vis,
            family,
            divmod,
            sv_notes,
        });
    }

    pub fn caller_field(
        &mut self,
        comp: usize,
        name: &str,
        elem: Option<usize>,
        state: Rc<dyn CallerState>,
    ) {
        self.caller_fields.push(CallerFieldRecord {
            comp,
            name: name.to_string(),
            elem,
            state,
        });
    }
    #[allow(clippy::too_many_arguments)]
    pub fn probe(
        &mut self,
        comp: usize,
        name: &str,
        layer: &str,
        sample: Rc<dyn Fn()>,
        cell: Rc<dyn std::any::Any>,
        type_name: String,
        describe: Rc<dyn Fn(&mut Vec<String>, &mut Vec<TraceSignalDef>)>,
        target: Option<String>,
        apply: Option<Rc<dyn Fn()>>,
        apply_at_end: bool,
        forced_cell: Rc<dyn std::any::Any>,
        is_forced: Rc<dyn Fn() -> bool>,
        clear_force: Rc<dyn Fn()>,
    ) {
        self.probes.push(ProbeRecord {
            comp,
            name: name.to_string(),
            layer: layer.to_string(),
            sample,
            cell,
            type_name,
            describe,
            target,
            apply,
            apply_at_end,
            forced_cell,
            is_forced,
            clear_force,
            layer_on: std::rc::Rc::new(std::cell::Cell::new(true)),
        });
    }
}
