//! SystemVerilog generation from synth-marked Ratchet CL components
//! (SV P1; `docs/SV_EXPLORATION.md` §3/§10, decisions D1–D10 ruled
//! 2026-12-22, spec §11 item 1).
//!
//! # How the emitter obtains component definitions (D10 route)
//!
//! The emitter is a syn-AST lowering over *source text*: the caller
//! passes the Rust source files that define the component (and any
//! payload structs/enums, `#[cl_pure]` helpers, and constants it
//! uses) plus an [`EmitConfig`] specialization. This works for the
//! stdlib corpus (pass `crates/ratchet-stdlib/src/lib.rs` /
//! `pipeline.rs` text) and for a user crate (pass that crate's model
//! source, e.g. `include_str!` of the model file) without a
//! proc-macro metadata channel or a nightly driver. Specialization
//! is per instance (D6): generic type parameters, const generics,
//! frozen-`Vec` field lengths, and plain config-field values are
//! supplied in the config, because a single-component emitter has no
//! elaborated design to read them from. Packed type layout follows
//! `ratchet::sv` exactly (MSB-first struct packing, enum
//! `{tag, payload}` right-aligned, `Option` `{valid, value}`);
//! [`Ty::layout`] converts to the P0 [`TypeLayout`] so callers can
//! cross-check against `Sim::sv_layouts` / the driver layout pass.
//!
//! # Lowering shape
//!
//! One component becomes one module with `clk` + async active-high
//! `rst` (D9(b)). The derived schedule (§5) is recomputed from the
//! parsed summaries and `vis` classes; callee methods and `#[once]`
//! blocks are lowered in schedule order into one `always_comb`
//! (the ONCE phase), `#[commit]` blocks into a second `always_comb`
//! computing next-state from the final ONCE versions (the edge
//! ending cycle N is COMMIT of tick N+1), and state/slot/batch
//! registers update in `always_ff @(posedge clk or posedge rst)`.
//! CL runs COMMIT before the first ONCE, so when commit blocks
//! exist they are lowered a third time over reset inputs (state
//! defaults, empty slots/batches, invalid next fields) into a
//! reset-phase `always_comb`; the async-reset branch loads those
//! commit-transformed defaults (`*_rd`) for state a commit block
//! writes, so a pure-state commit transform (a commit-block
//! counter) aligns from cycle 0. All reset-comb inputs are
//! constant, so the reset values constant-fold for synthesis.
//! Pending slots, batches, and `#[next]` fields are *version
//! variables* threaded through the procedural blocks in schedule +
//! program order — that is the §3.1 versioning principle made
//! literal: every reader wires to the version at its schedule
//! point because it literally reads the variable as of that point.
//! Consequences that fall out rather than being special-cased:
//! `vis = bypass` readers see the post-set version, `vis = pipe`
//! readers the pre-set version, the bypass refill bubble (derived
//! `ready` evaluated before the consumer's claim exists), pipe
//! refill (`ready` sees the claim), and the slot next-state
//! equation `valid_d = final_valid && !final_consumed` over the
//! end-of-ONCE-plus-COMMIT final version.
//!
//! Interfaces are ready/valid port groups: one per callee method
//! (per family index; per caller instance when the caller
//! evaluates several instances against one method, via
//! `method_sites` in the config — instances chain in program
//! order inside the callee), and one per statically bounded
//! `call`/`try_call`/`rdy` instance on each `#[caller]` field: a
//! textual site repeated by a bounded loop unroll, a helper
//! inline instance, or a callee family/site instance gets one
//! group per instance. Only a blackbox external body keeps
//! textual groups, with a mutual-exclusion obligation for
//! repeated evaluations (its instance count is not static).
//! Multi-call form: one `#[once]` action calling the same callee
//! several times per cycle (bounded loop or sequential calls)
//! expands to a flattened port array `<field>_s0.._sN` in
//! execution order — no caller syntax selects the index — with
//! the callee body cloned per site and chained in program order,
//! so each site ready sees prior sites batch-room/slot effects
//! (partial acceptance falls out). A `rdy()` check is its own
//! ready-only site before its `call` site. Flattened scalar
//! names (not SV unpacked arrays) keep VPP defsl/PPIO parity.
//! Unbounded repetition is a named refusal.
//! Div/mod sites are collected into the mandatory cost report
//! (D4), including compound-assign and wrapping/checked forms.
//!
//! # Fault assertions (D3/D5)
//!
//! Every CL fault site (plain-integer overflow including unsigned
//! negation, shift amount, div/mod by zero and MIN/-1, OOB index,
//! slot/batch/next contract violations, Poison init, `call` with
//! `rdy` false, `assert!` family,
//! `panic!` family, `unwrap`/`expect` on `None`, `clamp` with
//! lo > hi, match fallthrough) drives a bool temp named
//! `a_<class>_<action>_<n>` holding the pass condition at its
//! program point (default pass, so untaken branches and
//! not-fired callees do not fire; guard faults are gated by the
//! callee `valid`). Define `RATCHET_SV_ASSERT` for simulation or
//! formal: a sampling block at the end of each module asserts
//! every temp at the posedge, grouped by fault class, with the
//! `$fatal` label naming `[<class>]` and the site; reset-phase
//! temps (initial-COMMIT faults) sample while `rst` is held.
//! Each `assert` is paired with an `if (!temp) $fatal` so
//! simulation fires without a tool assertion-enable flag
//! (Verilator ignores immediate assertions unless built with
//! `--assert`). Without the define there is no sampling block:
//! the temps are dead combinational logic synthesis prunes, and
//! arithmetic wraps/truncates. The audit table (every fault
//! class vs assertion presence, including the legal no-assert
//! forms: Next double-set within the single writer, batch
//! drain/clear of an empty batch, Bits wrapping arithmetic) is
//! in `docs/SV_P1_LEDGER.md` §Fault assertions; negative tests
//! are `crates/ratchet-sv/tests/assertions.rs`.
//! 
//! A declared blackbox component (D8) emits the same port groups
//! as a shell with stub assigns: callee groups per method/family/
//! site, caller groups per textual site in CL schedule + program
//! order (`rdy` sites ready-only), and no group for a zero-site
//! caller field, which is a forwarded interface. The external
//! body owes the guard/vis semantics: callee `ready` is the guard
//! conjoined with the derived slot/batch-free condition at the
//! callee's schedule point, and `ret` is meaningful when a site
//! fires (synth modules drive `ret = 0` when not firing).
//!
//! [`emit`] is single-component; [`emit_design`] (P2) elaborates a
//! hierarchy: `CompHandle` child fields (scalar, array, frozen
//! `Vec`) become instances in one flattened top wrapper module,
//! `bind` wiring is parsed from `construct` code (loop-unrolled
//! where bounds are elaboration constants) or supplied explicitly
//! as [`BindSpec`]s, forwarded caller interfaces become top-level
//! callee port groups, caller arrays / callee families wire
//! element-to-index, and blackbox children instantiate their
//! shell. CL `bind` is elaboration-time wiring, not module
//! encapsulation — an ancestor may bind a descendant's caller —
//! so the wrapper is flattened (instance names keep the field
//! path) rather than plumbing ports through intermediate
//! wrappers whose interface would depend on the ancestor. Leaf
//! and mixed-component core modules are shared per
//! specialization. Every unlowerable shape is a named error,
//! never a silent skip. The shape-coverage ledger is
//! `docs/SV_P1_LEDGER.md`; each emission also returns the set of
//! lowering shapes it exercised.

pub mod fuzz;
mod hier;
mod lower;
mod parse;
mod ty;

pub use ty::Ty;

use ratchet::sv::CostReport;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// One Rust source file handed to the emitter.
#[derive(Clone, Debug)]
pub struct SourceFile {
    pub name: String,
    pub text: String,
}

impl SourceFile {
    pub fn new(name: &str, text: &str) -> Self {
        SourceFile {
            name: name.to_string(),
            text: text.to_string(),
        }
    }
}

/// Deliberate emitter mutations for the P1 gate's mutation checks:
/// each breaks one named mechanism and the equivalence fixture must
/// catch it. All false in production use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mutations {
    /// Swap every `vis` class (bypass <-> pipe) in schedule
    /// derivation: bypass readers wire to the pre-set version.
    pub break_vis: bool,
    /// Derived `ready` for a slot set-write uses the end-of-cycle
    /// consumed claim (`!valid_q || consumed_final`) instead of the
    /// claim version at the callee's schedule point: invents
    /// same-cycle refill under bypass (removes the bubble).
    pub break_refill_bubble: bool,
    /// Slot next-state `valid_d = final_valid`, ignoring
    /// `final_consumed`: set-then-consume resurrects the slot.
    pub break_slot_equation: bool,
    /// Async reset loads the state defaults themselves instead
    /// of the commit transform of the defaults (no reset-phase
    /// comb): a pure-state commit transform diverges by the
    /// initial CL COMMIT.
    pub break_reset_commit: bool,
}

/// Output dialect for one emission. `Sv` is the default
/// SystemVerilog form. `Vpp` emits VPP-preprocessor Verilog
/// (`.vpp`): port groups / hierarchy wires / instances become
/// `defsl` + `PPIO` / `PPWIRE` / `PPINST` (explicit `sig_map`),
/// declarations and blocks are plain Verilog-2001, and widths /
/// topology are baked per specialization (re-emit to
/// reconfigure; the generated `.vpp` is not hand-edited).
/// Semantics, schedule, and port names are identical; probe
/// `Bind` policy degrades to `Ports` (no Verilog bind
/// equivalent), named in the emission notes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Dialect {
    #[default]
    Sv,
    Vpp,
}

/// SV emission policy for one probe layer (spec §1 probe
/// layers, ruled Q8): chosen per layer at emission, never in
/// the component. `Strip` is the default for every layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProbePolicy {
    /// Probes emit nothing: no port, no logic, synthesis output
    /// identical to the same component without probes.
    #[default]
    Strip,
    /// Observation output ports `probe_<field>` on the module,
    /// driven combinationally by the computed expression (read
    /// probe) or the target's settled payload version (`rw`
    /// probe; force itself emits no SV input, Q7).
    Ports,
    /// A separate bind module `<module>_probe_<layer>` bound to
    /// the component module, exposing the same observation
    /// signals as bind ports driven from the module's internal
    /// settled versions via the bind connection.
    Bind,
}

/// Per-instance specialization (D6) and emission options.
#[derive(Clone, Debug, Default)]
pub struct EmitConfig {
    /// Component struct name to emit (must be `synth` or `blackbox`
    /// marked, D1/D8; a plain component with float `#[latency]`
    /// methods also emits under [`EmitConfig::latency_sim_model`]).
    pub component: String,
    /// Module name; defaults to the component name.
    pub module_name: Option<String>,
    /// Generic type parameter -> concrete type text, e.g.
    /// `T -> "u64"` or `T -> "FetchPkt"`.
    pub type_params: BTreeMap<String, String>,
    /// Const generic / const parameter -> value, e.g. `N -> 4`.
    pub const_params: BTreeMap<String, i64>,
    /// Frozen-`Vec` field -> elaborated length, e.g.
    /// `slots -> 3` for `Vec<Pending<T>>`.
    pub field_lengths: BTreeMap<String, usize>,
    /// Plain config field -> value: a Rust constant expression
    /// (`"ArbPolicy::RoundRobin"`, `"0"`, `"true"`) or a raw SV
    /// packed literal containing `'` (for ROM/array config such as
    /// `imem`, packed MSB-first per the layout rules).
    pub config_values: BTreeMap<String, String>,
    /// Callee method -> number of caller instances evaluated
    /// against it in its unique calling action (default 1):
    /// textual sites plus bounded-loop/helper repetitions of a
    /// site. Each instance gets its own port group, chained in
    /// program order. Hierarchy emission derives this from the
    /// caller component's expanded instance count.
    pub method_sites: BTreeMap<String, usize>,
    /// Schedule witness assertions (`order_before` pairs of action
    /// names), for observable pairs no `vis` class witnesses
    /// (e.g. two batch pushers). Mirrors `Sim::order_before`.
    pub order_before: Vec<(String, String)>,
    pub mutations: Mutations,
    /// Formal-observation mode (C3): expose every schedule
    /// version signal in [`Emitted::signals`] as an extra
    /// output port (`obs_<leaf>_<phase>`), so an external
    /// monitor / refinement miter can bind property leaves to
    /// versioned signals without hierarchical references
    /// (which yosys silently misbinds). Default off; emission
    /// is otherwise unchanged.
    pub expose_versions: bool,
    /// Probe layer -> emission policy (Q8). Layers absent here
    /// strip (the default).
    pub probe_policy: BTreeMap<String, ProbePolicy>,
    /// Output dialect (default [`Dialect::Sv`]).
    pub dialect: Dialect,
    /// Float-latency simulation model opt-in (default off).
    ///
    /// Ruling: a `#[latency]` float function whose contract
    /// matches a stdlib unit exactly is substituted through
    /// the autosynth registry (`FpDivSqrtCL`: f32 div/sqrt 28
    /// cycles multicycle, f64 div/sqrt 57 cycles multicycle);
    /// a contract no stdlib unit meets (e.g. `FpuLatencyCL`
    /// div 10 pipelined / sqrt 20 multicycle) emits a
    /// simulation model with the same cycle contract and
    /// function instead of refusing. This flag is that
    /// fallback, explicitly opted into because the result is
    /// NON-SYNTHESIZABLE: the queue/countdown, accept/resp
    /// handshake, and cycle count are emitted exactly as for
    /// a synth latency unit, the value is computed at accept
    /// with Verilog real arithmetic
    /// (`$realtobits($bitstoreal(a) / $bitstoreal(b))`,
    /// `$sqrt`, ...), and the module header/notes flag it.
    /// An exact-contract div/sqrt under this flag is a named
    /// error pointing at the registry path, never a silent
    /// sim-model substitution for a unit that exists.
    ///
    /// Under the opt-in a plain (`#[cl_component]`, D1)
    /// component with float latency methods may emit, and
    /// `f64` storage/ports are packed 64-bit IEEE patterns.
    /// Supported f64 compute: `+ - * /`, comparisons,
    /// unary `-`, `sqrt`/`abs`/`min`/`max`/`floor`/`ceil`/
    /// `trunc`/`recip`/`signum`/`copysign`, classify
    /// (`is_nan`/`is_infinite`/`is_finite`/`is_normal`/
    /// `is_sign_positive`/`is_sign_negative`), `to_bits`/
    /// `from_bits`, literals and associated constants, and
    /// integer -> f64 casts. Everything else float (`%`,
    /// `mul_add`, transcendentals, float -> int and
    /// f32 <-> f64 casts, ...) is a named refusal. `f32`
    /// storage/ports/classify/`to_bits`/`abs`/negation carry
    /// as packed 32-bit patterns; f32 arithmetic,
    /// comparison, `sqrt`, and casts are named refusals
    /// (Verilog-2001 `real` is double: an f32 sim model
    /// would double-round or need SV `shortreal`, which the
    /// VPP dialect cannot emit). NaN payload/sign produced
    /// by real arithmetic is simulator-defined, and
    /// min/max of opposite-signed zeros follows the first
    /// operand (Rust leaves that sign unspecified).
    ///
    /// Default off preserves D1/synth honesty: float types
    /// and plain components refuse by name as before.
    pub latency_sim_model: bool,
}

impl EmitConfig {
    pub fn new(component: &str) -> Self {
        EmitConfig {
            component: component.to_string(),
            ..Default::default()
        }
    }
    pub fn module(mut self, name: &str) -> Self {
        self.module_name = Some(name.to_string());
        self
    }
    pub fn type_param(mut self, name: &str, ty: &str) -> Self {
        self.type_params.insert(name.to_string(), ty.to_string());
        self
    }
    pub fn const_param(mut self, name: &str, v: i64) -> Self {
        self.const_params.insert(name.to_string(), v);
        self
    }
    pub fn field_len(mut self, name: &str, n: usize) -> Self {
        self.field_lengths.insert(name.to_string(), n);
        self
    }
    pub fn config_value(mut self, name: &str, v: &str) -> Self {
        self.config_values.insert(name.to_string(), v.to_string());
        self
    }
    pub fn method_sites(mut self, name: &str, n: usize) -> Self {
        self.method_sites.insert(name.to_string(), n);
        self
    }
    pub fn order_before(mut self, a: &str, b: &str) -> Self {
        self.order_before.push((a.to_string(), b.to_string()));
        self
    }
    pub fn expose_versions(mut self) -> Self {
        self.expose_versions = true;
        self
    }
    /// Set the SV emission policy for one probe layer (Q8:
    /// strip default, ports/bind per layer).
    pub fn probe_layer(mut self, layer: &str, policy: ProbePolicy) -> Self {
        self.probe_policy.insert(layer.to_string(), policy);
        self
    }
    pub fn dialect(mut self, dialect: Dialect) -> Self {
        self.dialect = dialect;
        self
    }
    /// Opt into (or out of) the NON-SYNTHESIZABLE float
    /// latency simulation model; see
    /// [`EmitConfig::latency_sim_model`].
    pub fn latency_sim_model(mut self, on: bool) -> Self {
        self.latency_sim_model = on;
        self
    }
}

/// Which boundary-state leaf class a version signal carries.
/// The class decides the correspondence discipline a formal
/// consumer may assume (e.g. a slot payload register is only
/// meaningful while its valid bit is set; a Poison payload
/// only while its init bit is set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeafClass {
    State,
    PoisonInit,
    SlotValid,
    SlotConsumed,
    SlotPayload,
    BatchLen,
    BatchEntry,
    NextValid,
    NextValue,
}

/// One schedule phase of a version signal: the SV expression
/// inside the module, its width, and — when
/// `expose_versions` was set — the observation output port
/// carrying it at the module boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhaseSignal {
    pub expr: String,
    pub width: u32,
    pub obs: Option<String>,
}

/// Leaf-binding table entry (C3): one boundary-state leaf
/// (spelled as the formal encoder spells it: `count`,
/// `push_req.valid`, `data[0]`, `data.init[0]`,
/// `push_batch.len`, `req[0].payload`, `val_next.value`)
/// bound to its schedule-versioned SV signals.
///
/// Phases, for a tick/cycle N:
/// - `q`: register value during cycle N = boundary state
///   after COMMIT of tick N (state, slot valid/payload,
///   batch count/entries, Poison init). Absent for slot
///   consumed (no register; consumed starts each cycle
///   clear) and for `#[next]` fields (no register).
/// - `v`: end-of-ONCE version of cycle N = boundary state
///   of tick N+1. For state fields this is the `q` signal
///   itself (ONCE does not write state).
/// - `c`: end-of-COMMIT version computed in cycle N's
///   commit comb, before the slot-clearing equation
///   (`valid_d = valid_c & ~consumed_c`).
/// - `d`: next register value loaded at the edge ending
///   cycle N (= `q` of cycle N+1). Absent where there is
///   no register.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionSignal {
    pub leaf: String,
    pub class: LeafClass,
    /// The register is not reset-loaded (uninit state, or a
    /// Poison payload): its value before the first write is
    /// arbitrary in SV, whatever the CL boundary abstraction
    /// says. Formal consumers must condition on the init
    /// leaf (Poison) or refuse the leaf (plain uninit).
    pub uninit: bool,
    pub q: Option<PhaseSignal>,
    pub v: Option<PhaseSignal>,
    pub c: Option<PhaseSignal>,
    pub d: Option<PhaseSignal>,
}

impl VersionSignal {
    pub fn phase(&self, phase: &str) -> Option<&PhaseSignal> {
        match phase {
            "q" => self.q.as_ref(),
            "v" => self.v.as_ref(),
            "c" => self.c.as_ref(),
            "d" => self.d.as_ref(),
            _ => None,
        }
    }
}

/// Whether a port group is a callee method (valid/arg in,
/// ready/ret out) or a caller site (valid/arg out, ready/ret in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortKind {
    Callee,
    Caller,
}

/// One leaf slice of a packed port value (C3 packed-slice
/// binding): the leaf suffix spelled as the formal encoder
/// spells it (`` for a scalar, `.field`, `.0`, `[i]`,
/// `.is_some` / `.value...`, `.tag` / `.v<variant>.<j>...`)
/// and the inclusive bit range it occupies in the packed
/// port. Struct/tuple/option fields pack MSB-first in
/// declaration order, array element 0 sits at the LSB end,
/// and enum variant payloads overlay right-aligned below
/// the tag, so payload slices of different variants overlap.
/// The tag slice width is the SV tag width (the formal
/// census carries an 8-bit tag leaf, which truncates to
/// it); a single-variant enum has no tag bits and no tag
/// slice. `enum_variants` is the variant count on a tag
/// slice (0 on every other slice), so a consumer can state
/// the representable tag range exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortSlice {
    pub suffix: String,
    pub hi: u32,
    pub lo: u32,
    pub enum_variants: u32,
}

impl PortSlice {
    pub fn width(&self) -> u32 {
        self.hi + 1 - self.lo
    }
}

/// One ready/valid port group on the emitted module. Port names are
/// `<prefix>_valid`, `<prefix>_ready`, and `<prefix>_arg` /
/// `<prefix>_ret` when the corresponding width is nonzero. A
/// caller `rdy` site has only `<prefix>_ready` (input).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortGroup {
    pub prefix: String,
    pub kind: PortKind,
    /// Callee method name, or caller field name.
    pub name: String,
    /// Family index for indexed callee families.
    pub family_index: Option<usize>,
    /// Caller-array element index for caller port groups.
    pub caller_index: Option<usize>,
    /// Textual site index when a method/field has several sites.
    pub site_index: Option<usize>,
    pub arg_width: u32,
    pub ret_width: u32,
    pub arg_type: String,
    pub ret_type: String,
    /// Caller `rdy`-only site: only the ready input exists.
    pub rdy_only: bool,
    /// Leaf slices of the packed `arg` / `ret` ports
    /// (packed-slice binding substrate). Populated only
    /// when `expose_versions` was set for the emission
    /// (additive, default off, like the observation ports);
    /// empty otherwise, and empty for a unit arg/ret.
    /// A multi-argument callee packs its arguments as a
    /// tuple, so leaf suffixes carry the argument index
    /// (`.0...`, `.1...`).
    pub arg_slices: Vec<PortSlice>,
    pub ret_slices: Vec<PortSlice>,
}

/// One emitted probe observation point (Q8 ports/bind policy;
/// stripped probes do not appear).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbePort {
    /// Port/wire name: `probe_<field>`.
    pub name: String,
    pub field: String,
    pub layer: String,
    pub width: u32,
    pub policy: ProbePolicy,
    /// `rw` probe (force/release Q7): observation port only --
    /// force is a CL-sim testbench action with no SV force
    /// input (named exclusion, spec probe layers).
    pub rw: bool,
    /// Storage target as written (`pc`, `regs[3]`) for `rw`.
    pub target: Option<String>,
}

/// The result of one emission.
#[derive(Clone, Debug)]
pub struct Emitted {
    /// Emitted text: SystemVerilog for [`Dialect::Sv`], VPP
    /// source (`.vpp`) for [`Dialect::Vpp`].
    pub sv: String,
    pub dialect: Dialect,
    pub module_name: String,
    pub component: String,
    pub ports: Vec<PortGroup>,
    /// Mandatory div/mod cost report (D4).
    pub cost_report: CostReport,
    /// Lowering shapes exercised by this emission (ledger tags,
    /// see `docs/SV_P1_LEDGER.md`).
    pub shapes: BTreeSet<String>,
    /// Derived schedule order (callee methods and once blocks).
    pub schedule: Vec<String>,
    pub notes: Vec<String>,
    /// Leaf-binding table: boundary-state leaf -> schedule
    /// version signals (C3). Empty for blackbox shells (the
    /// body, and its state, is external).
    pub signals: Vec<VersionSignal>,
    /// Probe observation points emitted under ports/bind policy.
    pub probe_ports: Vec<ProbePort>,
}

/// Emission failure. Every unlowerable shape is a named hole in the
/// message, never a silent skip.
#[derive(Clone, Debug)]
pub struct EmitError(pub String);

impl fmt::Display for EmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ratchet-sv: {}", self.0)
    }
}
impl std::error::Error for EmitError {}

pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T, EmitError> {
    Err(EmitError(msg.into()))
}

/// Emit one synth/blackbox component from source text.
pub fn emit(sources: &[SourceFile], cfg: &EmitConfig) -> Result<Emitted, EmitError> {
    let world = parse::World::parse(sources)?;
    lower::emit_component(&world, cfg)
}

/// One explicit `bind` for [`emit_design`], supplementing (or, when
/// `construct` wiring is not in the supplied sources, replacing)
/// the binds parsed from `construct` code.
///
/// Endpoint syntax: `[instance_path.]name` or
/// `[instance_path.]name[index]`, where `instance_path` is the
/// dot-separated child-field path from the top (`fetch`,
/// `parent.child`, `children[0]`); an empty path denotes the top
/// component itself. `caller` names a `#[caller]` field (element),
/// `callee` a callee method (family index).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindSpec {
    pub caller: String,
    pub callee: String,
}

impl BindSpec {
    pub fn new(caller: &str, callee: &str) -> Self {
        BindSpec {
            caller: caller.to_string(),
            callee: callee.to_string(),
        }
    }
}

/// Hierarchy emission configuration (P2).
///
/// Child specializations are inferred from the `CompHandle<..>`
/// field type (generic arguments, with the parent's specialization
/// substituted) and frozen-`Vec` lengths from `construct`
/// assignments where they are elaboration constants;
/// `instances[path]` overrides merge over the inference
/// (`config_values` for plain config fields such as Fetch `imem`
/// or Source `base`/`limit`, `field_lengths`, `order_before`,
/// `module_name` for that instance's module). The `component`
/// field of an override is ignored — the field type names it.
///
/// A top (or intermediate) component with children but no own
/// logic needs no synth mark: it is pure wiring. A component with
/// own logic plus children emits a `<Component>_core` module for
/// the logic and must be synth-marked (D1); its caller sites wire
/// to the bound child callees. An unmarked child is a named error
/// unless its instance path is in `externalize`: an externalized
/// instance is not instantiated and every bind touching it
/// becomes top-level port groups (see [`emit_design`]).
#[derive(Clone, Debug, Default)]
pub struct DesignConfig {
    /// Top component specialization; `module_name` names the
    /// flattened wrapper module.
    pub top: EmitConfig,
    /// Per-instance specialization overrides by instance path.
    pub instances: BTreeMap<String, EmitConfig>,
    /// Instance paths to externalize (not instantiate).
    pub externalize: BTreeSet<String>,
    /// Explicit binds, in addition to `construct`-parsed binds.
    pub binds: Vec<BindSpec>,
    /// Formal-observation mode (C3): expose every instance's
    /// version signals as wrapper output ports
    /// (`obs_<instance>_<leaf>_<phase>`); see
    /// [`EmitConfig::expose_versions`].
    pub expose_versions: bool,
    /// Probe layer -> emission policy for every instance (Q8);
    /// per-instance overrides merge over this.
    pub probe_policy: BTreeMap<String, ProbePolicy>,
}

impl DesignConfig {
    pub fn new(top_component: &str) -> Self {
        DesignConfig {
            top: EmitConfig::new(top_component),
            ..Default::default()
        }
    }
    pub fn module(mut self, name: &str) -> Self {
        self.top.module_name = Some(name.to_string());
        self
    }
    pub fn instance(mut self, path: &str, cfg: EmitConfig) -> Self {
        self.instances.insert(path.to_string(), cfg);
        self
    }
    pub fn externalize(mut self, path: &str) -> Self {
        self.externalize.insert(path.to_string());
        self
    }
    pub fn bind(mut self, caller: &str, callee: &str) -> Self {
        self.binds.push(BindSpec::new(caller, callee));
        self
    }
    pub fn expose_versions(mut self) -> Self {
        self.expose_versions = true;
        self
    }
    pub fn probe_layer(mut self, layer: &str, policy: ProbePolicy) -> Self {
        self.probe_policy.insert(layer.to_string(), policy);
        self
    }
    /// Output dialect for the whole design (delegates to
    /// `top.dialect`; per-instance overrides do not change it).
    pub fn dialect(mut self, dialect: Dialect) -> Self {
        self.top.dialect = dialect;
        self
    }
    /// Float-latency simulation model for the whole design
    /// (delegates to `top.latency_sim_model`, inherited by
    /// child instances; a per-instance override may also set
    /// it). See [`EmitConfig::latency_sim_model`].
    pub fn latency_sim_model(mut self, on: bool) -> Self {
        self.top.latency_sim_model = on;
        self
    }
}

/// One instantiated child (or core) inside an emitted design.
#[derive(Clone, Debug)]
pub struct InstanceInfo {
    /// Dot-separated field path from the top ("" for the top core).
    pub path: String,
    /// SV instance name in the wrapper (path with `_` separators).
    pub instance_name: String,
    pub component: String,
    /// Core/leaf module name; empty for pure-wiring or
    /// externalized instances (the top reports the wrapper).
    pub module_name: String,
    /// Externalized: not instantiated; binds became top ports.
    pub external: bool,
}

/// The result of one hierarchy emission: all modules in one SV
/// text (leaf/core modules first, flattened top wrapper last).
#[derive(Clone, Debug)]
pub struct EmittedDesign {
    /// Emitted text (see [`Emitted::sv`]).
    pub sv: String,
    pub dialect: Dialect,
    pub top_module: String,
    pub component: String,
    /// Top wrapper port groups. Unbound child callees and
    /// forwarded caller interfaces are `Callee` groups (external
    /// caller drives valid/arg); unbound caller sites and binds
    /// into externalized instances are `Caller` groups (the design
    /// drives valid/arg, external callee returns ready/ret).
    pub ports: Vec<PortGroup>,
    pub instances: Vec<InstanceInfo>,
    /// Leaf/core module names, in emission order.
    pub modules: Vec<String>,
    /// Mandatory div/mod cost report (D4), aggregated over modules.
    pub cost_report: CostReport,
    pub shapes: BTreeSet<String>,
    pub notes: Vec<String>,
    /// Leaf-binding table for the whole design (C3): leaves
    /// are instance-path prefixed (`pipe_valid.out.valid`;
    /// the top core's own leaves are unprefixed), matching
    /// the formal encoder's flattened hierarchy spelling.
    /// `obs` ports are wrapper outputs when
    /// `expose_versions` was set.
    pub signals: Vec<VersionSignal>,
}

/// Emit a multi-component design from source text (P2 hierarchy).
///
/// Wiring semantics:
///
/// - Each `sim.add`/`add_named` instance is instantiated once in
///   the flattened top wrapper under its field-path name, even
///   when several handle fields alias it (shared instance).
/// - A `bind(caller, callee)` wires the caller field's instance
///   port groups to the callee's site port groups in program
///   order: the callee module is specialized with `method_sites`
///   equal to the caller field's expanded instance count
///   (textual sites plus bounded repetitions; derived by
///   emission, iterated to a fixpoint when a caller's own
///   callee-site count expands its caller instances), so
///   multi-instance chaining inside the callee evaluates in the
///   caller's program order. A blackbox caller keeps textual
///   groups (external body, mutual-exclusion obligation). A `rdy`-only site chains as a site with `valid` tied
///   low, so its `ready` is the callee ready at that chain point.
///   Caller-array element `i` wires to its bound callee (family
///   index or distinct instance); a dynamic-index site asserts
///   `valid` only on the selected element.
/// - A caller field with no site in its owner's actions, bound to
///   a child callee, is a forwarded interface: it becomes a
///   top-level `Callee` port group named after the field (the
///   external caller is its unique calling action, one site).
/// - Unbound callee methods (per family index) become top-level
///   `Callee` groups named `<instance>_<method>`; unbound caller
///   sites become top-level `Caller` groups named
///   `<instance>_<field>` (site/element suffixes preserved).
/// - Binds into an externalized instance become top-level
///   `Caller` groups named after the caller endpoint
///   (`<instance>_<field>`); a forwarded interface whose target
///   is externalized becomes a feedthrough pair
///   `<field>_req` (`Callee`, external caller side) wired to
///   `<field>_ext` (`Caller`, external callee side), preserving
///   exact ready/valid semantics for any callee.
/// - Two caller endpoints bound to one callee (method, family
///   index) violate the unique-calling-action rule and are a
///   named error; use a family or an arbiter component.
pub fn emit_design(sources: &[SourceFile], cfg: &DesignConfig) -> Result<EmittedDesign, EmitError> {
    let world = parse::World::parse(sources)?;
    hier::emit_design(&world, cfg)
}
