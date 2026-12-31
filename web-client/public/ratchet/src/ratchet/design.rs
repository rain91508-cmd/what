//! Owned snapshot of an elaborated design (TODO 4 enabling export).
//!
//! [`Sim::design_snapshot`](crate::Sim::design_snapshot) copies the
//! live registration records — components, fields, actions, methods,
//! caller wiring, externals, schedule order, and the full waveform
//! trace signal list — into plain owned structs. Downstream design
//! database emitters (the `ratchet-kdb` crate) consume the snapshot
//! without reaching into `Sim` internals.
//!
//! Naming is the FST naming pass, shared with
//! [`Sim::trace_fst`](crate::Sim::trace_fst): component scope paths
//! carry the same instance names and the same `_0`/`_1`
//! disambiguation for duplicate paths, field/interface leaf paths
//! are built by the same construction, and
//! [`DesignSnapshot::trace_signals`] is in FST sample order (fields
//! in component order, then bound interfaces sorted by target).
//! A KDB (or any other database) built from the snapshot therefore
//! names signals exactly as the FST trace of the same `Sim` does.
//!
//! The snapshot is a point-in-time copy: later `add` / `name_comp` /
//! `bind` calls are not reflected. Take it after `elaborate()` so
//! bindings and the schedule are final; before elaboration the
//! schedule is empty and caller targets may still change.
//!
//! Source locations are not part of the live records (registration
//! carries no file/line), so the snapshot has none. Emitters that
//! need locations must synthesize a placeholder or wait for a
//! source-text layer.

use crate::interface::ContractInfo;
use crate::summary::{ActionKind, FieldInfo, Summary, Vis};
use crate::sv::SynthClass;
use crate::trace::TraceSignalDef;
use crate::Target;

/// One component field: its registration record joined with the
/// waveform leaf signals it contributes (full scope paths, in FST
/// order). Caller fields and subcomponent-handle fields contribute
/// no leaves — caller interfaces trace at the callee (see
/// [`InterfaceSnapshot`]), handle targets trace as their own scopes.
#[derive(Clone, Debug)]
pub struct FieldSnapshot {
    pub info: FieldInfo,
    pub trace_defs: Vec<TraceSignalDef>,
}

/// One registered component instance.
#[derive(Clone, Debug)]
pub struct ComponentSnapshot {
    /// Registration id (`CompHandle::id`); index into
    /// [`DesignSnapshot::components`].
    pub id: usize,
    /// Component type name (bare, no generic arguments), e.g.
    /// `FetchCL`. Distinct specializations of one generic type share
    /// this name; their field/trace shapes may differ.
    pub type_name: String,
    /// Synthesis class from `#[cl_component(synth|blackbox)]`.
    pub synth: SynthClass,
    /// Instance name from `add_named` / `name_comp`, if any.
    pub instance_name: Option<String>,
    /// Resolved waveform scope path: the instance name split on
    /// dots (or the type name when unnamed), with the FST `_0`/`_1`
    /// suffix applied when several components resolve to the same
    /// path. Field and interface leaf paths start with this path.
    pub scope_path: Vec<String>,
    /// Declared interface contracts (§3 API/impl), if any.
    pub interfaces: Vec<ContractInfo>,
    /// Fields in declaration order.
    pub fields: Vec<FieldSnapshot>,
}

/// One `#[once]` / `#[commit]` action with its derived summary.
#[derive(Clone, Debug)]
pub struct ActionSnapshot {
    /// Owning component id.
    pub comp: usize,
    pub name: String,
    pub kind: ActionKind,
    pub summary: Summary,
}

/// One `#[callee]` method with its derived summary and guard summary.
#[derive(Clone, Debug)]
pub struct MethodSnapshot {
    /// Owning component id.
    pub comp: usize,
    pub name: String,
    pub summary: Summary,
    pub guard: Summary,
    pub vis: Option<Vis>,
    /// Indexed family method (`method_ref(index)`); one method
    /// record serves every bound index.
    pub family: bool,
    /// Latency contract for a `#[latency(..)]` unit accept
    /// interface; `None` for ordinary callees.
    pub latency: Option<crate::latency::LatencyInfo>,
}

/// One registered `#[caller]` field (or one element of a caller
/// array) and the callee method instance it is bound to, if bound.
#[derive(Clone, Debug)]
pub struct CallerFieldSnapshot {
    /// Owning component id.
    pub comp: usize,
    pub name: String,
    /// Array element index; `None` for a single caller field.
    pub elem: Option<usize>,
    pub target: Option<Target>,
    /// Interface contract bound via `bind_contract`, if any.
    pub contract: Option<ContractInfo>,
}

/// Which part of a bound interface a trace leaf belongs to. The
/// interface scope is `<callee scope>.<method>` (or
/// `<method>[<index>]` for a family entry); leaves under it are the
/// `rdy` / `call` strobes, the argument leaves, the `ret` leaves,
/// and (for `#[latency(..)]` units) the `resp_valid` / `resp`
/// response leaves, in that order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InterfacePart {
    Rdy,
    Call,
    Arg,
    Ret,
    RespValid,
    Resp,
}

/// One trace leaf of a bound interface, tagged with its part.
#[derive(Clone, Debug)]
pub struct InterfaceSignal {
    pub part: InterfacePart,
    pub def: TraceSignalDef,
}

/// One bound callee method instance reached through a registered
/// caller field or a declared external — the same set, in the same
/// order, that `trace_fst` traces interface signals for.
#[derive(Clone, Debug)]
pub struct InterfaceSnapshot {
    pub target: Target,
    pub signals: Vec<InterfaceSignal>,
}

/// One step of the derived schedule, in execution order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleStep {
    /// Index into [`DesignSnapshot::actions`] (a `#[once]` action;
    /// `#[commit]` actions run in the COMMIT phase before the
    /// schedule and do not appear).
    Action(usize),
    /// Index into [`DesignSnapshot::externals`]: the testbench
    /// pseudo-action for that external interface.
    External(usize),
}

/// One declared probe (§1 probe layers) in the snapshot: full
/// dotted path, layer, and the value's trace leaves under the
/// probe scope (same leaf layout as FST field leaves, §9.1).
/// Probes are not FST signals by default; the leaves name what a
/// KDB emitter groups under the layer and what SV `ports`/`bind`
/// emission exposes.
#[derive(Clone, Debug)]
pub struct ProbeSnapshot {
    pub comp: usize,
    pub name: String,
    /// `<component scope>.<probe field>` dotted.
    pub path: String,
    pub layer: String,
    pub type_name: String,
    pub leaves: Vec<TraceSignalDef>,
    /// For an `rw` probe (force/release, Q7), full dotted path
    /// of the storage target it forces (`<scope>.<field>` /
    /// `<scope>.<field>[i]`); the forced value traces in FST
    /// under that target's own signal name. `None` for a
    /// read-only computed probe.
    pub target: Option<String>,
    /// Stateful accumulator probe (`#[probe(state, ..)]`
    /// `ProbeState<T>`): design-written through `probe!(..)`,
    /// no computed expression and no force target; the leaves
    /// name the accumulated value for layer grouping, never an
    /// FST/KDB signal.
    pub state: bool,
}

/// One settled composition edge (SPEC §14, ratchet-compose):
/// wrapper, bind (or boundary), protocol, interface contract, and
/// the settled edge value rendered by the protocol. Recorded into
/// the `Sim` at composition elaborate time; like probes, these are
/// listing records for traceability, not trace signals.
#[derive(Clone, Debug)]
pub struct ComposeEdgeSnapshot {
    pub wrapper: String,
    pub bind: String,
    pub protocol: String,
    pub contract: String,
    pub edge: String,
}

/// Owned copy of everything an emitter needs from a live `Sim`.
/// See the module docs for naming and lifetime rules.
#[derive(Clone, Debug)]
pub struct DesignSnapshot {
    pub components: Vec<ComponentSnapshot>,
    pub actions: Vec<ActionSnapshot>,
    pub methods: Vec<MethodSnapshot>,
    pub caller_fields: Vec<CallerFieldSnapshot>,
    /// Declared external interfaces, in declaration order.
    pub externals: Vec<Target>,
    /// Bound interface instances with their trace leaves, sorted by
    /// (component, method, index) as in the FST trace.
    pub interfaces: Vec<InterfaceSnapshot>,
    /// Derived schedule order; empty before `elaborate()`.
    pub schedule: Vec<ScheduleStep>,
    /// Every trace leaf signal in FST sample order: field leaves in
    /// component order, then interface leaves. This is the signal
    /// set an unfiltered `trace_fst` of the same `Sim` declares.
    pub trace_signals: Vec<TraceSignalDef>,
    /// Declared probes in registration order (§1 probe layers).
    pub probes: Vec<ProbeSnapshot>,
    /// Layer registry: every declared layer name, sorted (flat
    /// strings, Q9). Empty when the design declares no probes.
    pub layers: Vec<String>,
    /// Settled composition edges recorded by ratchet-compose
    /// elaboration (§14), in record order (frozen interiors record
    /// under their own wrapper name). Empty for designs elaborated
    /// without the composition layer.
    pub compose_edges: Vec<ComposeEdgeSnapshot>,
}
