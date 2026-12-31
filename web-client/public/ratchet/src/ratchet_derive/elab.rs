//! Pure elaboration core (batch 5b/5c): schedule ordering
//! and elaboration checks as a function over summaries +
//! registration metadata, with no runtime state. This is
//! the elaborator `Sim::elaborate` delegates to (converting
//! its registrar/bindings into `ElabInput`), and the same
//! function the frontend runs over model metadata + an
//! explicit instance/binding graph — so the schedule the
//! frontend emits without rustc is the schedule the typed
//! runtime computes, by construction. Error strings are
//! the elaboration errors verbatim.
//!
//! Summaries in the input are *charged* summaries (checked
//! helper calls already folded in via
//! `DerivedSummary::charge_helper`, as registration does).

use crate::{ContractRegistration, DerivedSummary, SummaryElem, SummarySlotRef};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElabEmbedded {
    Component(String),
    Handle { sim: u64, comp: usize },
}

#[derive(Clone, Debug)]
pub struct ElabField {
    pub name: String,
    /// `state` / `pending` / `next` / `caller` / `plain` /
    /// `probe` / `ghost` / `latency` (synthetic queue state).
    pub class: String,
    pub vis: Option<String>,
    /// Element count for array/vec shapes (1 for single).
    pub shape_len: usize,
    pub single: bool,
    pub batch: bool,
    /// Holds a subcomponent handle / embedded component.
    pub handle: bool,
    pub embedded: Vec<ElabEmbedded>,
}

#[derive(Clone, Debug)]
pub struct ElabComp {
    pub name: String,
    /// `none` / `synth` / `blackbox`.
    pub synth: String,
    pub fields: Vec<ElabField>,
    pub interfaces: Vec<ContractRegistration>,
}

#[derive(Clone, Debug)]
pub struct ElabAction {
    pub comp: usize,
    pub name: String,
    /// `once` / `commit`.
    pub kind: String,
    pub summary: DerivedSummary,
}

#[derive(Clone, Debug)]
pub struct ElabMethod {
    pub comp: usize,
    pub name: String,
    pub summary: DerivedSummary,
    pub guard: DerivedSummary,
    pub vis: Option<String>,
    pub family: bool,
    /// `(cycles, variant)` for a `#[latency(..)]` unit.
    pub latency: Option<(u32, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ElabTarget {
    pub sim: u64,
    pub comp: usize,
    pub method: String,
    pub index: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct ElabDeclared {
    pub set_writes: Vec<String>,
    pub consume_writes: Vec<String>,
    pub payload_writes: Vec<String>,
    pub reads: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ElabCallerField {
    pub comp: usize,
    pub name: String,
    pub elem: Option<usize>,
    pub target: Option<ElabTarget>,
    pub declared: Option<ElabDeclared>,
    pub contract: Option<ContractRegistration>,
}

#[derive(Clone, Debug, Default)]
pub struct ElabInput {
    pub sim_id: u64,
    pub comps: Vec<ElabComp>,
    pub actions: Vec<ElabAction>,
    pub methods: Vec<ElabMethod>,
    pub caller_fields: Vec<ElabCallerField>,
    /// External (testbench) interfaces, one pseudo-action
    /// each, in declaration order.
    pub externals: Vec<ElabTarget>,
    /// Declared summaries parallel to `externals`.
    pub external_declared: Vec<Option<ElabDeclared>>,
    /// Order witnesses `(a_comp, a_name, b_comp, b_name)`.
    pub witnesses: Vec<(usize, String, usize, String)>,
    pub seed: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElabNode {
    Action(usize),
    External(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElabPlanStep {
    Batch(Vec<usize>),
    External(usize),
}

#[derive(Clone, Debug)]
pub struct ElabOutput {
    /// Schedule order (once actions + external
    /// pseudo-actions).
    pub order: Vec<ElabNode>,
    /// Node display names in schedule order
    /// (`schedule_listing` lines without numbering).
    pub node_names: Vec<String>,
    /// Parallel plan: DAG levels in schedule order,
    /// partitioned into component-disjoint batches;
    /// externals are serial steps.
    pub parallel_plan: Vec<ElabPlanStep>,
    /// Physical component touch set per action (own comp +
    /// callee target comps named by call sites).
    pub action_touch: Vec<Vec<usize>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    State,
    Pending,
    Next,
    Caller,
    Plain,
    Probe,
    Ghost,
    Latency,
}

impl Class {
    fn display(&self) -> &'static str {
        match self {
            Class::State => "#[state]",
            Class::Pending => "#[pending]",
            Class::Next => "#[next]",
            Class::Caller => "#[caller]",
            Class::Plain => "plain",
            Class::Probe => "#[probe]",
            Class::Ghost => "#[ghost]",
            Class::Latency => "#[latency]",
        }
    }
}

fn class_static(class: &str) -> Class {
    match class {
        "state" => Class::State,
        "pending" => Class::Pending,
        "next" => Class::Next,
        "caller" => Class::Caller,
        "probe" => Class::Probe,
        "ghost" => Class::Ghost,
        "latency" => Class::Latency,
        _ => Class::Plain,
    }
}

fn class_display(class: &str) -> &'static str {
    match class {
        "state" => "#[state]",
        "pending" => "#[pending]",
        "next" => "#[next]",
        "caller" => "#[caller]",
        "probe" => "#[probe]",
        "ghost" => "#[ghost]",
        "latency" => "#[latency]",
        _ => "plain",
    }
}

fn latency_state_field(method: &str) -> String {
    format!("__latency_{method}")
}

fn comp_name(input: &ElabInput, comp: usize) -> &str {
    &input.comps[comp].name
}

fn action_display(input: &ElabInput, action_idx: usize) -> String {
    let a = &input.actions[action_idx];
    format!("{}.{}", comp_name(input, a.comp), a.name)
}

/// Interface contract bound check (§3 API/impl): the impl
/// method's derived summary (+ declared vis) against the
/// per-method bound. `display` names the impl method.
fn check_contract(
    info: &ContractRegistration,
    display: &str,
    summary: &DerivedSummary,
    vis: Option<&str>,
) -> Result<(), String> {
    let bound = |key: &str| -> Option<&str> {
        info.bound
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    if bound("vis") == Some("pipe") && vis == Some("bypass") {
        return Err(format!(
            "bind: {display} summary exceeds {} contract (vis=bypass, contract allows pipe) (§3 API/impl)",
            info.interface
        ));
    }
    let reads = summary.valid_tests.len()
        + summary.peeks.len()
        + summary.consumed_tests.len()
        + summary.control_tests.len()
        + summary.gets.len()
        + summary.field_reads.len();
    let writes = summary.set_writes.len()
        + summary.consume_writes.len()
        + summary.payload_writes.len()
        + summary.field_writes.len();
    let parts: [(&str, usize, &str); 15] = [
        ("set-writes", summary.set_writes.len(), "sets"),
        ("consume-writes", summary.consume_writes.len(), "consumes"),
        ("payload-writes", summary.payload_writes.len(), "payload"),
        ("valid-tests", summary.valid_tests.len(), "valid"),
        ("peeks", summary.peeks.len(), "peeks"),
        ("consumed-tests", summary.consumed_tests.len(), "consumed"),
        ("control-tests", summary.control_tests.len(), "control"),
        ("batch-pushes", summary.batch_pushes.len(), "pushes"),
        ("gets", summary.gets.len(), "gets"),
        ("takes", summary.takes.len(), "takes"),
        ("field-reads", summary.field_reads.len(), "field_reads"),
        ("field-writes", summary.field_writes.len(), "field_writes"),
        ("calls", summary.calls.len(), "calls"),
        ("reads", reads, "reads"),
        ("writes", writes, "writes"),
    ];
    for (what, got, key) in parts {
        if let Some(max) = bound(key).and_then(|v| v.trim().parse::<usize>().ok()) {
            if got > max {
                return Err(format!(
                    "bind: {display} summary exceeds {}.{} contract ({what}={got}, contract allows {max}) (§3 API/impl)",
                    info.interface, info.method
                ));
            }
        }
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct SlotKey {
    comp: usize,
    field: String,
    elem: Option<usize>, // None = whole field / widened
}

impl SlotKey {
    fn overlaps(&self, o: &SlotKey) -> bool {
        self.comp == o.comp
            && self.field == o.field
            && (self.elem.is_none() || o.elem.is_none() || self.elem == o.elem)
    }
    fn display(&self, input: &ElabInput) -> String {
        match self.elem {
            Some(i) => format!("{}.{}[{}]", input.comps[self.comp].name, self.field, i),
            None => format!("{}.{}", input.comps[self.comp].name, self.field),
        }
    }
}

#[derive(Clone, Default)]
struct RSum {
    valid_tests: Vec<SlotKey>,
    peeks: Vec<SlotKey>,
    consumed_tests: Vec<SlotKey>,
    control_tests: Vec<SlotKey>,
    set_writes: Vec<SlotKey>,
    consume_writes: Vec<SlotKey>,
    payload_writes: Vec<SlotKey>,
    next_writes: Vec<SlotKey>,
    next_reads: Vec<SlotKey>,
    next_takes: Vec<SlotKey>,
    state_reads: Vec<(usize, String)>,
    state_writes: Vec<(usize, String)>,
    plain_writes: Vec<(usize, String)>,
    consume_before_set: Vec<SlotKey>,
    /// Fields named by a `&mut self.field` checked-helper call (§2):
    /// phase writability is checked even if the helper's ops are empty.
    helper_mut: Vec<SlotKey>,
}

impl RSum {
    fn extend(&mut self, o: &RSum) {
        self.valid_tests.extend(o.valid_tests.iter().cloned());
        self.peeks.extend(o.peeks.iter().cloned());
        self.consumed_tests.extend(o.consumed_tests.iter().cloned());
        self.control_tests.extend(o.control_tests.iter().cloned());
        self.set_writes.extend(o.set_writes.iter().cloned());
        self.consume_writes.extend(o.consume_writes.iter().cloned());
        self.payload_writes.extend(o.payload_writes.iter().cloned());
        self.next_writes.extend(o.next_writes.iter().cloned());
        self.next_reads.extend(o.next_reads.iter().cloned());
        self.next_takes.extend(o.next_takes.iter().cloned());
        self.state_reads.extend(o.state_reads.iter().cloned());
        self.state_writes.extend(o.state_writes.iter().cloned());
        self.plain_writes.extend(o.plain_writes.iter().cloned());
        self.consume_before_set
            .extend(o.consume_before_set.iter().cloned());
        self.helper_mut.extend(o.helper_mut.iter().cloned());
    }

    /// All (slot, op-kind) touches on pending slots, for §5 pair checks.
    fn slot_touches(&self) -> Vec<(SlotKey, OpKind)> {
        let mut v = Vec::new();
        for s in &self.set_writes {
            v.push((s.clone(), OpKind::Set));
        }
        for s in &self.consume_writes {
            v.push((s.clone(), OpKind::Consume));
        }
        for s in &self.payload_writes {
            v.push((s.clone(), OpKind::Payload));
        }
        for s in &self.valid_tests {
            v.push((s.clone(), OpKind::ValidTest));
        }
        for s in &self.peeks {
            v.push((s.clone(), OpKind::Peek));
        }
        for s in &self.consumed_tests {
            v.push((s.clone(), OpKind::ConsumedTest));
        }
        for s in &self.control_tests {
            v.push((s.clone(), OpKind::ControlTest));
        }
        v
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpKind {
    Set,
    Consume,
    Payload,
    ValidTest,
    Peek,
    ConsumedTest,
    /// Batch occupancy read (`len()` etc., §1 ruling A).
    ControlTest,
}

impl OpKind {
    fn name(&self) -> &'static str {
        match self {
            OpKind::Set => "set",
            OpKind::Consume => "consume",
            OpKind::Payload => "payload-write",
            OpKind::ValidTest => "valid-test",
            OpKind::Peek => "peek",
            OpKind::ConsumedTest => "consumed-test",
            OpKind::ControlTest => "len-test",
        }
    }
}

/// §5 observable pairs, stated over read kinds. On a slot,
/// valid-tests and peeks are unobservable against consume and
/// against each other: consume leaves valid+payload readable. A
/// batch differs in two pairs, because drain/clear (the
/// consume-write analogue) empties it: len-test vs consume is
/// observable (occupancy changes, as push vs len-test already is
/// via the set rule), and entry peek vs consume is observable (an
/// entry reader sees the entries or nothing).
fn observable(a: OpKind, b: OpKind, is_batch: bool) -> bool {
    use OpKind::*;
    match (a, b) {
        (Set, _) | (_, Set) => true,
        (Payload, Peek) | (Peek, Payload) => true,
        (Payload, Payload) => true,
        (Payload, Consume) | (Consume, Payload) => true,
        (Consume, ConsumedTest) | (ConsumedTest, Consume) => true,
        (Consume, ControlTest) | (ControlTest, Consume) => true,
        (Consume, Peek) | (Peek, Consume) if is_batch => true,
        _ => false,
    }
}

/// Is this field `PendingBatch` storage (§1 ruling A)?
fn field_is_batch(input: &ElabInput, comp: usize, field: &str) -> bool {
    input.comps[comp]
        .fields
        .iter()
        .any(|f| f.name == field && f.batch)
}

fn field_class(input: &ElabInput, comp: usize, field: &str) -> Option<Class> {
    input.comps[comp]
        .fields
        .iter()
        .find(|f| f.name == field)
        .map(|f| class_static(&f.class))
}

fn resolve_ref(
    input: &ElabInput,
    comp: usize,
    r: &SummarySlotRef,
    family_index: Option<usize>,
) -> SlotKey {
    let _ = input;
    let elem = match r.elem {
        SummaryElem::Whole => None,
        SummaryElem::Index(i) => Some(i),
        SummaryElem::Family => family_index,
    };
    SlotKey {
        comp,
        field: r.field.clone(),
        elem,
    }
}

/// Resolve a syntactic summary against the component's field table.
fn resolve(
    input: &ElabInput,
    comp: usize,
    s: &DerivedSummary,
    family_index: Option<usize>,
    ctx: &str,
) -> Result<RSum, String> {
    let mut out = RSum::default();
    let class_of = |field: &str| -> Result<Class, String> {
        field_class(input, comp, field).ok_or_else(|| {
            format!(
                "{ctx}: access to unknown field `{field}` of {}",
                input.comps[comp].name
            )
        })
    };
    let key = |r: &SummarySlotRef| resolve_ref(input, comp, r, family_index);

    // Interface-only access (§3), elaboration backstop: an action,
    // callee, or guard summary may not touch a handle-containing
    // field at all (read, write, slot op, helper reference, shape
    // read), and may touch a #[caller] field only through the call
    // forms resolved separately — plus occupancy/shape reads of a
    // caller array, which are elaboration-time shape. The macro
    // layer asserts the spelled forms at compile time; this catches
    // alias-hidden handle fields (the registration probe sees the
    // handle value whatever its type spelling) and any summary that
    // reaches elaboration without the assertion evaluating (generic
    // component never instantiated). Nested-in-plain-struct handles
    // are the driver's resolved-type walk.
    {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Form {
            Touch,
            Control,
        }
        let mut touches: Vec<(String, Form)> = Vec::new();
        macro_rules! push {
            ($field:expr, $form:expr) => {
                if !touches.iter().any(|(f, k)| f == $field && *k == $form) {
                    touches.push(($field.to_string(), $form));
                }
            };
        }
        for r in s
            .valid_tests
            .iter()
            .chain(&s.peeks)
            .chain(&s.consumed_tests)
            .chain(&s.batch_pushes)
            .chain(&s.set_writes)
            .chain(&s.consume_writes)
            .chain(&s.payload_writes)
            .chain(&s.takes)
            .chain(&s.gets)
            .chain(&s.helper_writes)
            .chain(&s.helper_mut_fields)
            .chain(&s.consume_before_set)
        {
            push!(&r.field, Form::Touch);
        }
        for r in &s.control_tests {
            push!(&r.field, Form::Control);
        }
        for f in s
            .field_reads
            .iter()
            .chain(&s.field_writes)
            .chain(&s.helper_mut)
            .chain(&s.helper_ref)
            .chain(&s.const_reads)
        {
            push!(f, Form::Touch);
        }
        for (field, form) in &touches {
            let Some(info) = input.comps[comp].fields.iter().find(|f| &f.name == field) else {
                continue; // unknown field: class_of below names it
            };
            if info.handle {
                return Err(format!(
                    "{ctx}: interface-only access (§3): action touches subcomponent \
                     handle field `{field}` of {} directly; a component reaches \
                     subcomponents only through a #[caller] interface \
                     (call/try_call/rdy) — for observability add a query #[callee] \
                     on the child and call it through a caller field, or read the \
                     child from testbench code via borrow()",
                    input.comps[comp].name
                ));
            }
            if info.class.as_str() == "probe" {
                return Err(format!(
                    "{ctx}: probe layers (§1): checked code touches #[probe] \
                     field `{field}` of {}; probes are observation only and \
                     never feed design logic — read the sampled value from \
                     testbench code via Sim::probe::<T>(...) \
                     ProbeHandle::sample()",
                    input.comps[comp].name
                ));
            }
            if info.class.as_str() == "caller" && *form == Form::Touch {
                return Err(format!(
                    "{ctx}: interface-only access (§3): action touches #[caller] \
                     field `{field}` of {} other than through call/try_call/rdy \
                     (or a caller-array shape read); the caller interface itself \
                     is construct-time wiring, not action data",
                    input.comps[comp].name
                ));
            }
        }
    }

    for r in &s.set_writes {
        match class_of(&r.field)? {
            Class::Pending => out.set_writes.push(key(r)),
            Class::Next => out.next_writes.push(key(r)),
            Class::State => out.state_writes.push((comp, r.field.clone())),
            c => {
                return Err(format!(
                    "{ctx}: set() on {} field `{}`",
                    c.display(),
                    r.field
                ))
            }
        }
    }
    for r in &s.consume_writes {
        match class_of(&r.field)? {
            Class::Pending => out.consume_writes.push(key(r)),
            c => {
                return Err(format!(
                    "{ctx}: consume() on {} field `{}` (only #[pending] slots are consumed)",
                    c.display(),
                    r.field
                ))
            }
        }
    }
    for r in &s.payload_writes {
        match class_of(&r.field)? {
            Class::Pending => out.payload_writes.push(key(r)),
            c => {
                return Err(format!(
                    "{ctx}: peek_mut() on {} field `{}`",
                    c.display(),
                    r.field
                ))
            }
        }
    }
    for r in &s.valid_tests {
        match class_of(&r.field)? {
            Class::Pending => out.valid_tests.push(key(r)),
            Class::Next => out.next_reads.push(key(r)),
            c => {
                return Err(format!(
                    "{ctx}: valid() on {} field `{}`",
                    c.display(),
                    r.field
                ))
            }
        }
    }
    for r in &s.peeks {
        match class_of(&r.field)? {
            Class::Pending => out.peeks.push(key(r)),
            Class::Next => out.next_reads.push(key(r)),
            c => {
                return Err(format!(
                    "{ctx}: peek() on {} field `{}`",
                    c.display(),
                    r.field
                ))
            }
        }
    }
    for r in &s.consumed_tests {
        match class_of(&r.field)? {
            Class::Pending => out.consumed_tests.push(key(r)),
            c => {
                return Err(format!(
                    "{ctx}: consumed() on {} field `{}`",
                    c.display(),
                    r.field
                ))
            }
        }
    }
    for r in &s.control_tests {
        match class_of(&r.field)? {
            Class::Pending => out.control_tests.push(key(r)),
            Class::Next => out.next_reads.push(key(r)),
            // len()/is_empty() on a #[state] array is a state read;
            // on plain/caller arrays it is elaboration-time shape.
            Class::State | Class::Latency => {
                out.state_reads.push((comp, r.field.clone()))
            }
            Class::Caller | Class::Plain => {}
            Class::Probe => {
                return Err(format!(
                    "{ctx}: probe layers (§1): control read of #[probe] field `{}`; probes are observation only",
                    r.field
                ))
            }
            Class::Ghost => {
                return Err(format!(
                    "{ctx}: Tier 2 ghost state: control read of #[ghost] field `{}` in model code; ghost state is formal-only history, readable in contracts/invariants/sva! and the test harness",
                    r.field
                ))
            }
        }
    }
    for r in &s.takes {
        match class_of(&r.field)? {
            Class::Next => out.next_takes.push(key(r)),
            c => {
                return Err(format!(
                    "{ctx}: take() on {} field `{}` (only #[next] fields are taken)",
                    c.display(),
                    r.field
                ))
            }
        }
    }
    for r in &s.gets {
        match class_of(&r.field)? {
            Class::State => out.state_reads.push((comp, r.field.clone())),
            // `get()` on a plain (config) field — a `Const<T>`
            // config value extracted with `.get()` (§1), or a
            // frozen config container lookup — is a const read:
            // non-touching, like every plain-field read. (A
            // handle-containing plain field is already rejected
            // by the interface-only touch check above.)
            Class::Plain => {}
            c => {
                return Err(format!(
                    "{ctx}: get() on {} field `{}`",
                    c.display(),
                    r.field
                ))
            }
        }
    }
    // Const reads (§1 `Const<T>`): `self.cfg_<field>()` mints a
    // `Const<T>` from a plain (config) field. Non-touching by
    // construction — nothing is charged to the resolved summary,
    // so no schedule edge, no parallel touch-set entry, and no
    // field-read charge can arise from a const read. Naming a
    // non-plain field is a named elaboration error (the macro
    // layer asserts the same at compile time from the field-class
    // constants; this is the backstop for alias-hidden forms).
    for f in &s.const_reads {
        match class_of(f)? {
            Class::Plain => {}
            c => {
                return Err(format!(
                    "{ctx}: const read `self.cfg_{f}()` names {} field `{f}`; \
                     Const<T> is minted only from plain (config) fields, \
                     const generics, and literals (spec §1) — a {} field \
                     holds simulation-time data and cannot be an \
                     elaboration constant",
                    c.display(),
                    c.display()
                ))
            }
        }
    }
    for f in &s.field_reads {
        match class_of(f)? {
            Class::State | Class::Latency => out.state_reads.push((comp, f.clone())),
            Class::Pending => {
                // Whole-slot read (e.g. shared-ref helper): charge all
                // read kinds conservatively.
                let k = SlotKey { comp, field: f.clone(), elem: None };
                out.valid_tests.push(k.clone());
                out.peeks.push(k.clone());
                out.consumed_tests.push(k);
            }
            Class::Next => out.next_reads.push(SlotKey {
                comp,
                field: f.clone(),
                elem: None,
            }),
            Class::Caller | Class::Plain => {}
            Class::Probe => {
                return Err(format!(
                    "{ctx}: probe layers (§1): read of #[probe] field `{f}` in checked code; probes are observation only and never feed design logic",
                ))
            }
            Class::Ghost => {
                return Err(format!(
                    "{ctx}: Tier 2 ghost state: read of #[ghost] field `{f}` in model code; ghost state is formal-only history and must not feed design logic (readable in contracts/invariants/sva! and the test harness)",
                ))
            }
        }
    }
    for f in &s.field_writes {
        match class_of(f)? {
            Class::State | Class::Latency => out.state_writes.push((comp, f.clone())),
            Class::Next => out.next_writes.push(SlotKey {
                comp,
                field: f.clone(),
                elem: None,
            }),
            Class::Pending => {
                return Err(format!(
                    "{ctx}: direct assignment to #[pending] field `{f}`; use set()"
                ))
            }
            Class::Caller => {
                return Err(format!(
                    "{ctx}: assignment to #[caller] field `{f}` outside construct"
                ))
            }
            Class::Plain => out.plain_writes.push((comp, f.clone())),
            Class::Probe => {
                return Err(format!(
                    "{ctx}: probe layers (§1): assignment to #[probe] field `{f}`; computed probe values come from the declared expr sampled end-of-tick, and a #[probe(state, ...)] accumulator is written only through probe!(self.{f} += ..)"
                ))
            }
            Class::Ghost => {
                return Err(format!(
                    "{ctx}: Tier 2 ghost state: direct assignment to #[ghost] field `{f}`; ghost fields are written only through ghost!(self.{f} = ..)"
                ))
            }
        }
    }
    for f in &s.helper_ref {
        match class_of(f)? {
            Class::State | Class::Latency => out.state_reads.push((comp, f.clone())),
            Class::Pending => {
                let k = SlotKey { comp, field: f.clone(), elem: None };
                out.valid_tests.push(k.clone());
                out.peeks.push(k.clone());
                out.consumed_tests.push(k);
            }
            Class::Next => out.next_reads.push(SlotKey {
                comp,
                field: f.clone(),
                elem: None,
            }),
            Class::Caller | Class::Plain => {}
            Class::Probe => {
                return Err(format!(
                    "{ctx}: probe layers (§1): read of #[probe] field `{f}` in checked code; probes are observation only and never feed design logic",
                ))
            }
            Class::Ghost => {
                return Err(format!(
                    "{ctx}: Tier 2 ghost state: read of #[ghost] field `{f}` in model code; ghost state is formal-only history and must not feed design logic",
                ))
            }
        }
    }
    for f in &s.helper_mut {
        // Single-field &mut helper (§2): charged conservatively with all
        // parts for that field.
        match class_of(f)? {
            Class::State | Class::Latency => {
                out.state_reads.push((comp, f.clone()));
                out.state_writes.push((comp, f.clone()));
            }
            Class::Pending => {
                let k = SlotKey { comp, field: f.clone(), elem: None };
                out.valid_tests.push(k.clone());
                out.peeks.push(k.clone());
                out.consumed_tests.push(k.clone());
                out.set_writes.push(k.clone());
                out.consume_writes.push(k.clone());
                out.payload_writes.push(k);
            }
            Class::Next => {
                let k = SlotKey { comp, field: f.clone(), elem: None };
                out.next_reads.push(k.clone());
                out.next_writes.push(k.clone());
                out.next_takes.push(k);
            }
            Class::Caller | Class::Plain => {
                out.plain_writes.push((comp, f.clone()))
            }
            Class::Probe => {
                return Err(format!(
                    "{ctx}: probe layers (§1): &mut helper reference to #[probe] field `{f}` in checked code; probes are observation only"
                ))
            }
            Class::Ghost => {
                return Err(format!(
                    "{ctx}: Tier 2 ghost state: &mut helper reference to #[ghost] field `{f}` in model code; ghost fields are written only through ghost!(..)"
                ))
            }
        }
    }
    for r in &s.helper_writes {
        // Whole-value write through a helper's &mut parameter (§2).
        match class_of(&r.field)? {
            Class::State | Class::Latency => {
                out.state_reads.push((comp, r.field.clone()));
                out.state_writes.push((comp, r.field.clone()));
            }
            Class::Pending => {
                // Replacing the whole slot: a new lifecycle.
                out.set_writes.push(key(r));
                out.consume_writes.push(key(r));
            }
            Class::Next => out.next_writes.push(key(r)),
            Class::Caller => {
                return Err(format!(
                    "{ctx}: &mut helper write to #[caller] field `{}`",
                    r.field
                ))
            }
            Class::Plain => out.plain_writes.push((comp, r.field.clone())),
            Class::Probe => {
                return Err(format!(
                    "{ctx}: probe layers (§1): &mut helper write to #[probe] field `{}` in checked code; probes are observation only",
                    r.field
                ))
            }
            Class::Ghost => {
                return Err(format!(
                    "{ctx}: Tier 2 ghost state: &mut helper write to #[ghost] field `{}` in model code; ghost fields are written only through ghost!(..)",
                    r.field
                ))
            }
        }
    }
    for r in &s.helper_mut_fields {
        class_of(&r.field)?;
        out.helper_mut.push(key(r));
    }
    for f in &s.helper_mut {
        out.helper_mut.push(SlotKey {
            comp,
            field: f.clone(),
            elem: None,
        });
    }
    for r in &s.consume_before_set {
        out.consume_before_set.push(key(r));
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Callee,
    Once,
    Commit,
}

fn phase_check(
    input: &ElabInput,
    phase: Phase,
    s: &DerivedSummary,
    r: &RSum,
    ctx: &str,
) -> Result<(), String> {
    let bad = |what: &str, field: &str| -> String {
        format!("{ctx}: phase violation (§2): {what} `{field}`")
    };
    // §2 single-field form: the field named by `&mut self.field` must
    // be writable in the caller's phase, exactly as a direct write is
    // — even if the helper's derived ops happen to be read-only.
    for k in &r.helper_mut {
        let class = field_class(input, k.comp, &k.field);
        let writable = match phase {
            Phase::Callee => class == Some(Class::Pending),
            Phase::Once => matches!(class, Some(Class::Pending | Class::Next)),
            Phase::Commit => matches!(class, Some(Class::State | Class::Pending)),
        };
        if !writable {
            let phase_name = match phase {
                Phase::Callee => "#[callee]",
                Phase::Once => "#[once]",
                Phase::Commit => "#[commit]",
            };
            return Err(bad(
                &format!(
                    "&mut helper argument names a field not writable in the {phase_name} phase:"
                ),
                &k.field,
            ));
        }
    }
    match phase {
        Phase::Callee => {
            if !s.calls.is_empty() {
                return Err(format!(
                    "{ctx}: phase violation (§2): #[callee] bodies make no interface calls"
                ));
            }
            if let Some((c, f)) = r
                .state_writes
                .iter()
                .find(|(c, f)| field_class(input, *c, f) != Some(Class::Latency))
            {
                let _ = c;
                return Err(bad("#[callee] may not write #[state] field", f));
            }
            if let Some(k) = r.next_writes.first() {
                return Err(bad("#[callee] may not write #[next] field", &k.field));
            }
            if let Some(k) = r.next_takes.first() {
                return Err(bad("#[callee] may not take #[next] field", &k.field));
            }
            if let Some((_, f)) = r.plain_writes.first() {
                return Err(bad("#[callee] may not write plain field", f));
            }
        }
        Phase::Once => {
            if let Some((_, f)) = r.state_writes.first() {
                return Err(bad(
                    "#[once] may not write #[state] field (state changes in #[commit] / via #[next])",
                    f,
                ));
            }
            if let Some((_, f)) = r.plain_writes.first() {
                return Err(bad("#[once] may not write plain field", f));
            }
        }
        Phase::Commit => {
            if !s.calls.is_empty() {
                return Err(format!(
                    "{ctx}: phase violation (§2): #[commit] has no caller interfaces to call"
                ));
            }
            if let Some(k) = r.set_writes.first() {
                return Err(bad(
                    "#[commit] may only consume #[pending] slots / drain batches, not set/push",
                    &k.field,
                ));
            }
            if let Some(k) = r.payload_writes.first() {
                return Err(bad(
                    "#[commit] may only consume #[pending] slots, not payload-write",
                    &k.field,
                ));
            }
            if let Some(k) = r.next_writes.first() {
                return Err(bad("#[commit] may not write #[next] field", &k.field));
            }
            if let Some(k) = r.next_takes.first() {
                return Err(bad("#[commit] may not take #[next] field", &k.field));
            }
            if let Some((_, f)) = r.plain_writes.first() {
                return Err(bad("#[commit] may not write plain field", f));
            }
        }
    }
    let _ = input;
    Ok(())
}

struct MethodInst {
    target: ElabTarget,
    rsum: RSum,
    guard_rsum: RSum,
    vis: Option<String>,
    display: String,
    latency: Option<(u32, String)>,
}

impl MethodInst {
    /// §4 rdy read set: guard reads ∪ validity+consumed state of every
    /// set-write slot not freed on every path before its set. For a
    /// batch the derived conjunct reads occupancy instead (§3 ruling
    /// A): a control test, ordered against pushes and drains (§5).
    fn rdy_reads(&self, input: &ElabInput) -> RSum {
        let mut out = RSum::default();
        out.valid_tests
            .extend(self.guard_rsum.valid_tests.iter().cloned());
        out.consumed_tests
            .extend(self.guard_rsum.consumed_tests.iter().cloned());
        out.control_tests
            .extend(self.guard_rsum.control_tests.iter().cloned());
        out.state_reads
            .extend(self.guard_rsum.state_reads.iter().cloned());
        for s in &self.rsum.set_writes {
            if self.rsum.consume_before_set.iter().any(|c| c.overlaps(s)) {
                continue;
            }
            if field_is_batch(input, s.comp, &s.field) {
                out.control_tests.push(s.clone());
            } else {
                out.valid_tests.push(s.clone());
                out.consumed_tests.push(s.clone());
            }
        }
        out
    }
}

/// Elaborate: registration identity, synth closure,
/// bindings, declared/contract checks, resolve + phase,
/// unique call site / consumer, next-writer, commit
/// discipline, vis resolution, schedule graph with
/// ambiguity rejection, deterministic (or seeded)
/// topological order, parallel plan.
pub fn elaborate(input: &ElabInput) -> Result<ElabOutput, String> {
    // ---- registration identity ----
    // A component absent from this Sim must be an elaboration
    // error, never a silent absence from tick: embedded-by-value
    // subcomponents, handle fields pointing at another Sim, and
    // bindings whose target was registered in another Sim.
    for (ci, comp) in input.comps.iter().enumerate() {
        for f in &comp.fields {
            for e in &f.embedded {
                match e {
                    ElabEmbedded::Component(ty) => {
                        return Err(format!(
                            "{}.{} embeds component `{ty}` by value: registration is \
                             explicit, so the embedded instance would never tick; \
                             add it with sim.add(...) and reach it through interfaces",
                            comp.name, f.name
                        ));
                    }
                    ElabEmbedded::Handle { sim, comp: hc } => {
                        if *sim != input.sim_id || *hc >= input.comps.len() {
                            return Err(format!(
                                "{}.{} holds a handle to a component registered in a \
                                 different Sim (not registered in this Sim); add the \
                                 component to this Sim and store that handle",
                                comp.name, f.name
                            ));
                        }
                        let _ = ci;
                    }
                }
            }
        }
    }
    for cf in &input.caller_fields {
        if let Some(t) = cf.target.clone() {
            if t.sim != input.sim_id {
                return Err(format!(
                    "#[caller] field {}.{} is bound to method `{}` on a component \
                     registered in a different Sim (not registered in this Sim); \
                     add the target component to this Sim and bind to its handle",
                    comp_name(input, cf.comp),
                    cf.name,
                    t.method
                ));
            }
            if t.comp >= input.comps.len() {
                return Err(format!(
                    "#[caller] field {}.{} is bound to method `{}` on unregistered \
                     component id {}",
                    comp_name(input, cf.comp),
                    cf.name,
                    t.method,
                    t.comp
                ));
            }
        }
    }

    // ---- synth closure (D1) ----
    // A synth component's handle-held children must themselves
    // be synth or blackbox; a non-synth child is an elaboration
    // error naming the path. Caller interfaces bound to
    // non-synth components are external interfaces, not
    // children, and do not break closure (a synth stage may
    // retire into a testbench sink). Blackbox children are
    // leaves: their own children are external SV's business.
    {
        let child_of_synth: HashSet<usize> = input
            .comps
            .iter()
            .filter(|c| c.synth.as_str() == "synth")
            .flat_map(|c| c.fields.iter())
            .flat_map(|f| f.embedded.iter())
            .filter_map(|e| match e {
                ElabEmbedded::Handle { comp, .. } => Some(*comp),
                ElabEmbedded::Component(_) => None,
            })
            .collect();
        fn walk(
            input: &ElabInput,
            comp: usize,
            path: &str,
            visited: &mut HashSet<usize>,
        ) -> Result<(), String> {
            if !visited.insert(comp) {
                return Ok(());
            }
            for f in &input.comps[comp].fields {
                for e in &f.embedded {
                    if let ElabEmbedded::Handle { comp: child, .. } = e {
                        let child_rec = &input.comps[*child];
                        let child_path = format!("{path}.{} -> {}", f.name, child_rec.name);
                        match child_rec.synth.as_str() {
                            "synth" => walk(input, *child, &child_path, visited)?,
                            "blackbox" => {}
                            _ => {
                                return Err(format!(
                                    "synth closure (D1): {child_path} is not marked                                          #[cl_component(synth)] or #[cl_component(blackbox)];                                          a synth component's children must be in the                                          synthesizable subset or declared blackbox — mark                                          {} synth, declare it blackbox, or move it outside                                          the synth hierarchy (a caller interface bound to                                          it would be an external interface, not a child)",
                                    child_rec.name
                                ));
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        let mut visited: HashSet<usize> = HashSet::new();
        for (ci, comp) in input.comps.iter().enumerate() {
            if comp.synth.as_str() == "synth" && !child_of_synth.contains(&ci) {
                walk(input, ci, &comp.name.clone(), &mut visited)?;
            }
        }
        // Synth components reachable only through a handle cycle
        // have no root above; check them too.
        for (ci, comp) in input.comps.iter().enumerate() {
            if comp.synth.as_str() == "synth" && !visited.contains(&ci) {
                walk(input, ci, &comp.name.clone(), &mut visited)?;
            }
        }
    }

    // ---- bindings ----
    // (comp, field, elem) -> target ; also collect declared summaries.
    let mut bindings: HashMap<(usize, String, Option<usize>), ElabTarget> = HashMap::new();
    let mut declared_map: HashMap<(usize, String, Option<usize>), ElabDeclared> = HashMap::new();
    let mut contract_map: HashMap<(usize, String, Option<usize>), ContractRegistration> =
        HashMap::new();
    for cf in &input.caller_fields {
        match cf.target.clone() {
            Some(t) => {
                bindings.insert((cf.comp, cf.name.clone(), cf.elem), t);
                if let Some(d) = cf.declared.clone() {
                    declared_map.insert((cf.comp, cf.name.clone(), cf.elem), d);
                }
                if let Some(c) = cf.contract.clone() {
                    contract_map.insert((cf.comp, cf.name.clone(), cf.elem), c);
                }
            }
            None => {
                return Err(format!(
                    "unbound #[caller] field {}.{}{}: every caller interface must be bound before elaboration",
                    comp_name(input, cf.comp),
                    cf.name,
                    cf.elem.map(|i| format!("[{i}]")).unwrap_or_default()
                ));
            }
        }
    }

    // ---- method instances ----
    let method_def = |t: &ElabTarget| -> Result<usize, String> {
        input
            .methods
            .iter()
            .position(|m| m.comp == t.comp && m.name == t.method)
            .ok_or_else(|| {
                format!(
                    "bound target {}.{} is not a #[callee] method of that component",
                    comp_name(input, t.comp),
                    t.method
                )
            })
    };
    let mut inst_targets: Vec<ElabTarget> = Vec::new();
    for t in bindings.values().chain(input.externals.iter()) {
        if !inst_targets.contains(t) {
            inst_targets.push(t.clone());
        }
    }
    // Unbound non-family methods still count for phase/unique-consumer.
    for m in &input.methods {
        if !m.family {
            let t = ElabTarget {
                sim: input.sim_id,
                comp: m.comp,
                method: m.name.clone(),
                index: None,
            };
            if !inst_targets.contains(&t) {
                inst_targets.push(t);
            }
        }
    }
    let mut insts: Vec<MethodInst> = Vec::new();
    for t in &inst_targets {
        let def = &input.methods[method_def(t)?];
        if def.family && t.index.is_none() {
            return Err(format!(
                "indexed callee family {}.{} bound without a bind-time index",
                comp_name(input, t.comp),
                t.method
            ));
        }
        if !def.family && t.index.is_some() {
            return Err(format!(
                "{}.{} is not an indexed family but was bound with an index",
                comp_name(input, t.comp),
                t.method
            ));
        }
        let display = match t.index {
            Some(i) => format!("{}.{}[{}]", comp_name(input, t.comp), t.method, i),
            None => format!("{}.{}", comp_name(input, t.comp), t.method),
        };
        let rsum = resolve(input, t.comp, &def.summary, t.index, &display)?;
        phase_check(input, Phase::Callee, &def.summary, &rsum, &display)?;
        let guard_rsum = resolve(input, t.comp, &def.guard, t.index, &display)?;
        if let Some(k) = guard_rsum.peeks.first() {
            return Err(format!(
                "{display}: explicit guard may test pending validity/consumed and batch occupancy (len()/is_empty()/is_full()) but never payload values or batch entries (§3); guard peeks {}",
                k.display(input)
            ));
        }
        if !def.guard.calls.is_empty() {
            return Err(format!(
                "{display}: explicit guard must be a pure test over #[state], pending validity/consumed, and batch occupancy (§3); guards make no interface calls, not even rdy() through a #[caller] field"
            ));
        }
        if !guard_rsum.set_writes.is_empty()
            || !guard_rsum.consume_writes.is_empty()
            || !guard_rsum.payload_writes.is_empty()
            || !guard_rsum.next_writes.is_empty()
            || !guard_rsum.helper_mut.is_empty()
        {
            return Err(format!(
                "{display}: explicit guard must be a pure test over #[state], pending validity/consumed, and batch occupancy (§3)"
            ));
        }
        insts.push(MethodInst {
            target: t.clone(),
            rsum,
            guard_rsum,
            vis: def.vis.clone(),
            display,
            latency: def.latency.clone(),
        });
    }
    let inst_of = |t: &ElabTarget| -> &MethodInst {
        insts
            .iter()
            .find(|i| &i.target == t)
            .expect("instance exists")
    };

    // ---- declared ⊇ derived (§3) ----
    for (key, declared) in &declared_map {
        let t = &bindings[key];
        let inst = inst_of(t);
        let check = |what: &str, derived: &[SlotKey], declared: &[String]| -> Result<(), String> {
            for k in derived {
                if !declared.contains(&k.field) {
                    return Err(format!(
                        "bind check failed: declared interface summary for {} does not cover derived {what} of field `{}` (declared must be a superset of derived, §3)",
                        inst.display, k.field
                    ));
                }
            }
            Ok(())
        };
        check("set-write", &inst.rsum.set_writes, &declared.set_writes)?;
        check(
            "consume-write",
            &inst.rsum.consume_writes,
            &declared.consume_writes,
        )?;
        check(
            "payload-write",
            &inst.rsum.payload_writes,
            &declared.payload_writes,
        )?;
        let mut reads: Vec<SlotKey> = Vec::new();
        reads.extend(inst.rsum.valid_tests.iter().cloned());
        reads.extend(inst.rsum.peeks.iter().cloned());
        reads.extend(inst.rsum.consumed_tests.iter().cloned());
        reads.extend(inst.rsum.control_tests.iter().cloned());
        check("read", &reads, &declared.reads)?;
    }

    // ---- interface contracts (§3 API/impl, ruled Q2) ----
    // Caller side: bound method summary refines the per-method
    // bound. Impl side: every declared interface method exists
    // on the component and refines its bound, bound or not.
    for (key, contract) in &contract_map {
        let t = &bindings[key];
        let def = &input.methods[method_def(t)?];
        if def.name != contract.method {
            return Err(format!(
                "bind: contract caller {}.{} for {}.{} bound to method `{}` (contract method name must match) (§3 API/impl)",
                comp_name(input, key.0), key.1, contract.interface, contract.method, def.name
            ));
        }
        let display = format!("{}.{}", comp_name(input, t.comp), def.name);
        if let Err(e) = check_contract(contract, &display, &def.summary, def.vis.as_deref()) {
            return Err(e);
        }
    }
    for (ci, comp) in input.comps.iter().enumerate() {
        for contract in &comp.interfaces {
            let Some(def) = input
                .methods
                .iter()
                .find(|m| m.comp == ci && m.name == contract.method)
            else {
                return Err(format!(
                    "implements: {}.{} declares interface {} but has no #[callee] method `{}` (§3 API/impl)",
                    comp.name, contract.method, contract.interface, contract.method
                ));
            };
            let display = format!("{}.{}", comp.name, def.name);
            if let Err(e) = check_contract(contract, &display, &def.summary, def.vis.as_deref()) {
                return Err(e);
            }
        }
    }

    for (t, declared) in input.externals.iter().zip(input.external_declared.iter()) {
        if let Some(declared) = declared {
            let inst = inst_of(t);
            for k in &inst.rsum.set_writes {
                if !declared.set_writes.contains(&k.field) {
                    return Err(format!(
                        "bind check failed: declared interface summary for {} does not cover derived set-write of field `{}` (declared must be a superset of derived, §3)",
                        inst.display, k.field
                    ));
                }
            }
            for k in &inst.rsum.consume_writes {
                if !declared.consume_writes.contains(&k.field) {
                    return Err(format!(
                        "bind check failed: declared interface summary for {} does not cover derived consume-write of field `{}` (declared must be a superset of derived, §3)",
                        inst.display, k.field
                    ));
                }
            }
            for k in &inst.rsum.payload_writes {
                if !declared.payload_writes.contains(&k.field) {
                    return Err(format!(
                        "bind check failed: declared interface summary for {} does not cover derived payload-write of field `{}` (declared must be a superset of derived, §3)",
                        inst.display, k.field
                    ));
                }
            }
        }
    }

    // ---- resolve actions; unique call site ----
    // calling action identity: Some(action_idx) or None = testbench.
    let mut calling: HashMap<ElabTarget, Vec<Option<usize>>> = HashMap::new();
    for t in &input.externals {
        calling.entry(t.clone()).or_default().push(None);
    }
    let mut own_rsum: Vec<RSum> = Vec::new();
    let mut merged_rsum: Vec<RSum> = Vec::new();
    // Physical touch set per action (TODO 3): own component
    // plus every callee target component named by a call site
    // (rdy included — the guard evaluation borrows the target).
    // Callee bodies make no interface calls (§2), so this does
    // not grow transitively.
    let mut action_touch: Vec<Vec<usize>> = Vec::new();
    for (ai, a) in input.actions.iter().enumerate() {
        let display = action_display(input, ai);
        let own = resolve(input, a.comp, &a.summary, None, &display)?;
        let phase = if a.kind == "once" {
            Phase::Once
        } else {
            Phase::Commit
        };
        phase_check(input, phase, &a.summary, &own, &display)?;
        let mut merged = own.clone();
        let mut touch: Vec<usize> = vec![a.comp];
        if a.kind == "once" {
            for site in &a.summary.calls {
                // Resolve call-site targets through bindings.
                let field_info = input.comps[a.comp]
                    .fields
                    .iter()
                    .find(|f| f.name == site.caller_field)
                    .ok_or_else(|| {
                        format!(
                            "{display}: call through unknown field `{}`",
                            site.caller_field
                        )
                    })?;
                if field_info.class.as_str() != "caller" {
                    return Err(format!(
                        "{display}: call/try_call/rdy through {} field `{}` (only #[caller] fields are interfaces)",
                        class_display(&field_info.class),
                        site.caller_field
                    ));
                }
                let targets: Vec<ElabTarget> = match site.elem {
                    SummaryElem::Index(i) => {
                        vec![bindings
                            .get(&(a.comp, site.caller_field.clone(), Some(i)))
                            .cloned()
                            .ok_or_else(|| {
                                format!(
                                    "{display}: unbound caller element {}.{}[{}]",
                                    comp_name(input, a.comp),
                                    site.caller_field,
                                    i
                                )
                            })?]
                    }
                    _ => {
                        if field_info.single {
                            vec![bindings
                                .get(&(a.comp, site.caller_field.clone(), None))
                                .cloned()
                                .ok_or_else(|| {
                                    format!(
                                        "{display}: unbound #[caller] field {}.{}",
                                        comp_name(input, a.comp),
                                        site.caller_field
                                    )
                                })?]
                        } else {
                            (0..field_info.shape_len)
                                .filter_map(|i| {
                                    bindings
                                        .get(&(a.comp, site.caller_field.clone(), Some(i)))
                                        .cloned()
                                })
                                .collect()
                        }
                    }
                };
                for t in targets {
                    if t.comp == a.comp && inst_of(&t).latency.is_none() {
                        return Err(format!(
                            "{display}: self-call through caller field `{}` bound to its own component {}; the callee would re-borrow the component already borrowed by the calling action (combinational self-loop) — use a pending/next boundary inside the component or a separate component",
                            site.caller_field,
                            comp_name(input, a.comp)
                        ));
                    }
                    if !touch.contains(&t.comp) {
                        touch.push(t.comp);
                    }
                    let inst = inst_of(&t);
                    merged.extend(&inst.rdy_reads(input));
                    match site.form.as_str() {
                        "Rdy" => {}
                        "RespValid" | "Resp" => {
                            // Latency response interface: reads
                            // (resp: also writes) the synthetic
                            // queue-state field. Not a calling
                            // action for unique-call-site: the
                            // accept action owns the unit, the
                            // collect action may differ.
                            if inst.latency.is_none() {
                                return Err(format!(
                                    "{display}: resp_valid()/resp() through `{}` bound to {}, which is not a #[latency(..)] unit",
                                    site.caller_field, inst.display
                                ));
                            }
                            let field = latency_state_field(&t.method);
                            merged.state_reads.push((t.comp, field.clone()));
                            if site.form == "Resp" {
                                merged.state_writes.push((t.comp, field));
                            }
                        }
                        _ => {
                            merged.extend(&inst.rsum);
                            let entry = calling.entry(t.clone()).or_default();
                            if !entry.contains(&Some(ai)) {
                                entry.push(Some(ai));
                            }
                        }
                    }
                }
            }
        }
        own_rsum.push(own);
        merged_rsum.push(merged);
        action_touch.push(touch);
    }
    for (t, callers) in &calling {
        if callers.len() > 1 {
            let names: Vec<String> = callers
                .iter()
                .map(|c| match c {
                    Some(ai) => action_display(input, *ai),
                    None => "testbench".to_string(),
                })
                .collect();
            return Err(format!(
                "unique call site violated (§3): callee method {} has {} calling actions ({}); each method has exactly one calling action — insert an explicit arbiter component",
                inst_of(t).display,
                callers.len(),
                names.join(", ")
            ));
        }
    }

    // ---- unique consumer (§1) ----
    // Consumer identity: display name; node mapping for schedule checks.
    struct ConsumerEntry {
        display: String,
        slot: SlotKey,
        node: Option<usize>, // schedule node index, filled later
        action: Option<usize>,
        target: Option<ElabTarget>,
    }
    let mut consumers: Vec<ConsumerEntry> = Vec::new();
    for (ai, a) in input.actions.iter().enumerate() {
        for s in &own_rsum[ai].consume_writes {
            consumers.push(ConsumerEntry {
                display: action_display(input, ai),
                slot: s.clone(),
                node: None,
                action: Some(ai),
                target: None,
            });
            let _ = a;
        }
    }
    for inst in &insts {
        for s in &inst.rsum.consume_writes {
            consumers.push(ConsumerEntry {
                display: inst.display.clone(),
                slot: s.clone(),
                node: None,
                action: None,
                target: Some(inst.target.clone()),
            });
        }
    }
    for i in 0..consumers.len() {
        for j in (i + 1)..consumers.len() {
            let (x, y) = (&consumers[i], &consumers[j]);
            if x.display != y.display && x.slot.overlaps(&y.slot) {
                return Err(format!(
                    "unique consumer violated (§1): slot {} is consumed by both {} and {}; at most one consume (or batch drain/clear) action per slot/batch per component — everyone else reads with peek()/as_slice()",
                    x.slot.display(input),
                    x.display,
                    y.display
                ));
            }
        }
    }

    // ---- single #[next] writer / take (§1, §5) ----
    let mut next_writers: HashMap<SlotKey, Vec<usize>> = HashMap::new();
    let mut next_takes: HashMap<SlotKey, Vec<usize>> = HashMap::new();
    for (ai, a) in input.actions.iter().enumerate() {
        if a.kind != "once" {
            continue;
        }
        for k in &merged_rsum[ai].next_writes {
            let e = next_writers.entry(k.clone()).or_default();
            if !e.contains(&ai) {
                e.push(ai);
            }
        }
        for k in &merged_rsum[ai].next_takes {
            let e = next_takes.entry(k.clone()).or_default();
            if !e.contains(&ai) {
                e.push(ai);
            }
        }
    }
    for (k, writers) in &next_writers {
        if writers.len() > 1 {
            let names: Vec<String> = writers
                .iter()
                .map(|ai| action_display(input, *ai))
                .collect();
            return Err(format!(
                "single-writer #[next] violated (§1): {} is written by {} #[once] blocks ({}); write the override as if/else inside one writer block",
                k.display(input),
                writers.len(),
                names.join(", ")
            ));
        }
    }
    for (k, takes) in &next_takes {
        if takes.len() > 1 {
            let names: Vec<String> = takes.iter().map(|ai| action_display(input, *ai)).collect();
            return Err(format!(
                "at most one take() per #[next] field per cycle (§5): {} is taken by {}",
                k.display(input),
                names.join(", ")
            ));
        }
    }

    // ---- commit discipline (§6) ----
    for comp in 0..input.comps.len() {
        let commits: Vec<usize> = input
            .actions
            .iter()
            .enumerate()
            .filter(|(_, a)| a.comp == comp && a.kind == "commit")
            .map(|(i, _)| i)
            .collect();
        for &x in &commits {
            for &y in &commits {
                if x == y {
                    continue;
                }
                for (_, f) in &own_rsum[x].state_writes {
                    if own_rsum[y].state_writes.iter().any(|(_, g)| g == f) {
                        return Err(format!(
                            "commit discipline violated (§6): #[state] field {}.{} is written by both {} and {}; commit blocks write disjoint state",
                            comp_name(input, comp),
                            f,
                            action_display(input, x),
                            action_display(input, y)
                        ));
                    }
                    if own_rsum[y].state_reads.iter().any(|(_, g)| g == f) {
                        return Err(format!(
                            "commit discipline violated (§6): {} reads #[state] field {}.{} written by {}; declaration order must not decide old-vs-new",
                            action_display(input, y),
                            comp_name(input, comp),
                            f,
                            action_display(input, x)
                        ));
                    }
                }
            }
        }
    }

    // ---- vis resolution (§1, §3) ----
    let mut slot_vis: HashMap<(usize, String), String> = HashMap::new();
    for (ci, comp) in input.comps.iter().enumerate() {
        for f in &comp.fields {
            if let Some(v) = &f.vis {
                slot_vis.insert((ci, f.name.clone()), v.clone());
            }
        }
    }
    for inst in &insts {
        if let Some(v) = &inst.vis {
            for s in &inst.rsum.set_writes {
                match slot_vis.get(&(s.comp, s.field.clone())) {
                    Some(existing) if existing != v => {
                        return Err(format!(
                            "conflicting vis classes for slot {}: {} vs {} (declared on field / setting method {})",
                            s.display(input),
                            existing.as_str(),
                            v.as_str(),
                            inst.display
                        ));
                    }
                    _ => {
                        slot_vis.insert((s.comp, s.field.clone()), v.clone());
                    }
                }
            }
        }
    }

    // ---- schedule graph (§5) ----
    let once_actions: Vec<usize> = input
        .actions
        .iter()
        .enumerate()
        .filter(|(_, a)| a.kind == "once")
        .map(|(i, _)| i)
        .collect();
    // One pseudo-action per external interface (§9): a hierarchy
    // driven at both ends (send in + deq out) no longer cycles the
    // DAG through a single union testbench node.
    let n_nodes = once_actions.len() + input.externals.len();
    let external_node_of = |t: &ElabTarget| -> Option<usize> {
        input
            .externals
            .iter()
            .position(|x| x == t)
            .map(|i| once_actions.len() + i)
    };
    let node_of_action: HashMap<usize, usize> = once_actions
        .iter()
        .enumerate()
        .map(|(n, ai)| (*ai, n))
        .collect();
    let mut node_rsum: Vec<RSum> = once_actions
        .iter()
        .map(|ai| merged_rsum[*ai].clone())
        .collect();
    let mut node_display: Vec<String> = once_actions
        .iter()
        .map(|ai| action_display(input, *ai))
        .collect();
    for t in &input.externals {
        let inst = inst_of(t);
        let mut r = RSum::default();
        r.extend(&inst.rsum);
        r.extend(&inst.rdy_reads(input));
        if inst.latency.is_some() {
            let field = latency_state_field(&t.method);
            r.state_reads.push((t.comp, field.clone()));
            r.state_writes.push((t.comp, field));
        }
        node_rsum.push(r);
        node_display.push(format!("testbench({})", inst.display));
    }
    // Consumer node mapping (for two-sets lifecycle check).
    for c in &mut consumers {
        c.node = if let Some(ai) = c.action {
            node_of_action.get(&ai).copied()
        } else if let Some(t) = &c.target {
            match calling.get(t).and_then(|v| v.first()) {
                Some(Some(ai)) => node_of_action.get(ai).copied(),
                Some(None) => external_node_of(t),
                _ => None,
            }
        } else {
            None
        };
    }

    let mut edges: HashSet<(usize, usize)> = HashSet::new();
    let add_edge = |edges: &mut HashSet<(usize, usize)>, a: usize, b: usize| {
        if a != b {
            edges.insert((a, b));
        }
    };

    // Next RAW edges: writer -> readers -> take.
    for (k, writers) in &next_writers {
        let w = node_of_action[&writers[0]];
        for (n, r) in node_rsum.iter().enumerate() {
            if r.next_reads.iter().any(|x| x.overlaps(k)) {
                add_edge(&mut edges, w, n);
            }
            if r.next_takes.iter().any(|x| x.overlaps(k)) {
                add_edge(&mut edges, w, n);
            }
        }
    }
    for (k, takes) in &next_takes {
        let t = node_of_action[&takes[0]];
        for (n, r) in node_rsum.iter().enumerate() {
            if r.next_reads.iter().any(|x| x.overlaps(k)) {
                add_edge(&mut edges, n, t);
            }
        }
    }

    // vis-generated edges: setter vs every other touching action.
    let node_touches: Vec<Vec<(SlotKey, OpKind)>> =
        node_rsum.iter().map(|r| r.slot_touches()).collect();
    for ((comp, field), vis) in &slot_vis {
        for s_node in 0..n_nodes {
            let setter_refs: Vec<&SlotKey> = node_rsum[s_node]
                .set_writes
                .iter()
                .filter(|k| k.comp == *comp && &k.field == field)
                .collect();
            if setter_refs.is_empty() {
                continue;
            }
            for o_node in 0..n_nodes {
                if o_node == s_node {
                    continue;
                }
                let touches = node_touches[o_node].iter().any(|(k, _)| {
                    k.comp == *comp
                        && &k.field == field
                        && setter_refs.iter().any(|s| s.overlaps(k))
                });
                if touches {
                    match vis.as_str() {
                        "bypass" => add_edge(&mut edges, s_node, o_node),
                        _ => add_edge(&mut edges, o_node, s_node),
                    }
                }
            }
        }
    }

    // Witness assertions.
    let resolve_witness = |comp: usize, name: &str| -> Result<usize, String> {
        for (ai, a) in input.actions.iter().enumerate() {
            if a.comp == comp && a.name == name && a.kind == "once" {
                return Ok(node_of_action[&ai]);
            }
        }
        // M(x): x's unique calling action.
        let targets: Vec<&ElabTarget> = inst_targets
            .iter()
            .filter(|t| t.comp == comp && t.method == name)
            .collect();
        if targets.len() == 1 {
            match calling.get(targets[0]).and_then(|v| v.first()) {
                Some(Some(ai)) => return Ok(node_of_action[ai]),
                Some(None) => {
                    if let Some(n) = external_node_of(targets[0]) {
                        return Ok(n);
                    }
                }
                _ => {}
            }
            return Err(format!(
                "order witness: method {}.{} has no calling action to sequence",
                comp_name(input, comp),
                name
            ));
        }
        Err(format!(
            "order witness: no #[once] block or uniquely-called #[callee] method named `{}` in {}",
            name,
            comp_name(input, comp)
        ))
    };
    for (ac, an, bc, bn) in &input.witnesses {
        let a = resolve_witness(*ac, an)?;
        let b = resolve_witness(*bc, bn)?;
        add_edge(&mut edges, a, b);
    }

    // Cycle detection with path.
    let adj: Vec<Vec<usize>> = {
        let mut adj = vec![Vec::new(); n_nodes];
        for (a, b) in &edges {
            adj[*a].push(*b);
        }
        for v in &mut adj {
            v.sort_unstable();
        }
        adj
    };
    {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            White,
            Gray,
            Black,
        }
        fn dfs(
            u: usize,
            adj: &[Vec<usize>],
            mark: &mut [Mark],
            stack: &mut Vec<usize>,
        ) -> Option<Vec<usize>> {
            mark[u] = Mark::Gray;
            stack.push(u);
            for &v in &adj[u] {
                match mark[v] {
                    Mark::Gray => {
                        let pos = stack.iter().position(|x| *x == v).unwrap();
                        let mut cyc = stack[pos..].to_vec();
                        cyc.push(v);
                        return Some(cyc);
                    }
                    Mark::White => {
                        if let Some(c) = dfs(v, adj, mark, stack) {
                            return Some(c);
                        }
                    }
                    Mark::Black => {}
                }
            }
            stack.pop();
            mark[u] = Mark::Black;
            None
        }
        let mut mark = vec![Mark::White; n_nodes];
        let mut stack = Vec::new();
        for u in 0..n_nodes {
            if mark[u] == Mark::White {
                if let Some(cyc) = dfs(u, &adj, &mut mark, &mut stack) {
                    let names: Vec<String> = cyc.iter().map(|n| node_display[*n].clone()).collect();
                    return Err(format!(
                        "schedule cycle (§5): {} — a combinational loop through #[once] blocks; break it with a Pending/COMMIT boundary (a register)",
                        names.join(" -> ")
                    ));
                }
            }
        }
    }

    // Reachability (transitive closure).
    let mut reach = vec![vec![false; n_nodes]; n_nodes];
    for (a, b) in &edges {
        reach[*a][*b] = true;
    }
    for k in 0..n_nodes {
        for i in 0..n_nodes {
            if reach[i][k] {
                for j in 0..n_nodes {
                    if reach[k][j] {
                        reach[i][j] = true;
                    }
                }
            }
        }
    }

    // Observable-pair ambiguity rejection (§5).
    for i in 0..n_nodes {
        for j in (i + 1)..n_nodes {
            if reach[i][j] || reach[j][i] {
                continue;
            }
            for (ka, opa) in &node_touches[i] {
                for (kb, opb) in &node_touches[j] {
                    if ka.overlaps(kb)
                        && observable(*opa, *opb, field_is_batch(input, ka.comp, &ka.field))
                    {
                        return Err(format!(
                            "ambiguous ordering (§5): slot {} — {} performs {} and {} performs {}, and nothing sequences them (no vis class on the slot/setting method, no derived edge, no order witness). Declare vis = bypass|pipe or add an order witness; ambiguity is rejected, not scheduled",
                            ka.display(input),
                            node_display[i],
                            opa.name(),
                            node_display[j],
                            opb.name()
                        ));
                    }
                }
            }
        }
    }

    // Two sets with no consume sequenced between them (§5).
    {
        // Group setter nodes per (comp, field).
        let mut setters: HashMap<(usize, String), Vec<(usize, SlotKey)>> = HashMap::new();
        for (n, r) in node_rsum.iter().enumerate() {
            for k in &r.set_writes {
                setters
                    .entry((k.comp, k.field.clone()))
                    .or_default()
                    .push((n, k.clone()));
            }
        }
        for ((comp, field), entries) in &setters {
            // Batches (§1 ruling A): push -> push is a valid
            // lifecycle (occupancy accumulates); the observable-
            // pair check above already requires the pushers to be
            // sequenced (vis/witness), which is what entry order
            // and len() readers need. No consume-between rule.
            if field_is_batch(input, *comp, field) {
                continue;
            }
            // Distinct setter nodes with overlapping elements.
            let mut nodes: Vec<usize> = Vec::new();
            for (n, _) in entries {
                if !nodes.contains(n) {
                    nodes.push(*n);
                }
            }
            if nodes.len() < 2 {
                continue;
            }
            // Only consider node pairs whose set refs overlap.
            let overlapping_pairs: Vec<(usize, usize)> = {
                let mut v = Vec::new();
                for &a in &nodes {
                    for &b in &nodes {
                        if a < b {
                            let ov = entries.iter().filter(|(n, _)| *n == a).any(|(_, ka)| {
                                entries
                                    .iter()
                                    .filter(|(n, _)| *n == b)
                                    .any(|(_, kb)| ka.overlaps(kb))
                            });
                            if ov {
                                v.push((a, b));
                            }
                        }
                    }
                }
                v
            };
            if overlapping_pairs.is_empty() {
                continue;
            }
            // Order setter nodes by reachability (pair check already
            // ensured observable pairs are ordered).
            let mut ordered = nodes.clone();
            ordered.sort_by(|a, b| {
                if reach[*a][*b] {
                    std::cmp::Ordering::Less
                } else if reach[*b][*a] {
                    std::cmp::Ordering::Greater
                } else {
                    a.cmp(b)
                }
            });
            let consumer_node = consumers
                .iter()
                .find(|c| c.slot.comp == *comp && &c.slot.field == field)
                .and_then(|c| c.node);
            for w in ordered.windows(2) {
                let (s1, s2) = (w[0], w[1]);
                if !overlapping_pairs
                    .iter()
                    .any(|(a, b)| (*a == s1 && *b == s2) || (*a == s2 && *b == s1))
                {
                    continue;
                }
                let ok = match consumer_node {
                    Some(c) if c == s2 => node_rsum[s2]
                        .consume_writes
                        .iter()
                        .any(|k| k.comp == *comp && &k.field == field),
                    Some(c) => (c == s1 || reach[s1][c]) && (c == s2 || reach[c][s2]) && c != s1,
                    None => false,
                };
                if !ok {
                    return Err(format!(
                        "ambiguous slot lifecycle (§5): slot {}.{} is set by both {} and {} with no consume sequenced between them; the lifecycle machine has no set->set path",
                        comp_name(input, *comp),
                        field,
                        node_display[s1],
                        node_display[s2]
                    ));
                }
            }
        }
    }

    // Topological order: deterministic tie-break (hierarchy path =
    // component registration order, then block name), or seeded
    // permutation of ready nodes (§5.4 hook).
    let order = {
        let mut indeg = vec![0usize; n_nodes];
        for (_, b) in &edges {
            indeg[*b] += 1;
        }
        let mut ready: Vec<usize> = (0..n_nodes).filter(|n| indeg[*n] == 0).collect();
        let mut out: Vec<usize> = Vec::new();
        let mut rng_state = input.seed.unwrap_or(0).wrapping_add(0x9E3779B97F4A7C15);
        let mut next_rand = move || {
            // xorshift64*
            let mut x = rng_state;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            rng_state = x;
            x.wrapping_mul(0x2545F4914F6CDD1D)
        };
        while !ready.is_empty() {
            let pick = if input.seed.is_some() {
                (next_rand() % ready.len() as u64) as usize
            } else {
                // Deterministic: smallest (node_display) — component
                // name then block name; testbench sorts by name too.
                let mut best = 0;
                for i in 1..ready.len() {
                    if node_display[ready[i]] < node_display[ready[best]] {
                        best = i;
                    }
                }
                best
            };
            let n = ready.remove(pick);
            out.push(n);
            for &m in &adj[n] {
                indeg[m] -= 1;
                if indeg[m] == 0 {
                    ready.push(m);
                }
            }
        }
        out
    };

    let node_names: Vec<String> = order.iter().map(|n| node_display[*n].clone()).collect();

    // Parallel plan (TODO 3): longest-path DAG levels; within
    // a level, schedule order, interval batches with pairwise
    // disjoint touch sets; externals are serial steps. Same
    // level => incomparable in the DAG => effects commute by
    // ambiguity rejection (§5); disjoint touch sets => no two
    // concurrent actions borrow the same component.
    let parallel_plan: Vec<ElabPlanStep> = {
        let mut depth = vec![0usize; n_nodes];
        for &n in &order {
            for &m in &adj[n] {
                depth[m] = depth[m].max(depth[n] + 1);
            }
        }
        let max_depth = depth.iter().max().copied().unwrap_or(0);
        let mut plan: Vec<ElabPlanStep> = Vec::new();
        for d in 0..=max_depth {
            let mut batch: Vec<usize> = Vec::new();
            let mut batch_touch: Vec<usize> = Vec::new();
            for &n in &order {
                if depth[n] != d {
                    continue;
                }
                if n >= once_actions.len() {
                    if !batch.is_empty() {
                        plan.push(ElabPlanStep::Batch(std::mem::take(&mut batch)));
                        batch_touch.clear();
                    }
                    plan.push(ElabPlanStep::External(n - once_actions.len()));
                    continue;
                }
                let ai = once_actions[n];
                let touch = &action_touch[ai];
                if touch.iter().any(|c| batch_touch.contains(c)) {
                    plan.push(ElabPlanStep::Batch(std::mem::take(&mut batch)));
                    batch_touch.clear();
                }
                batch_touch.extend(touch.iter().copied());
                batch.push(ai);
            }
            if !batch.is_empty() {
                plan.push(ElabPlanStep::Batch(batch));
            }
        }
        plan
    };

    Ok(ElabOutput {
        order: order
            .iter()
            .map(|n| {
                if *n >= once_actions.len() {
                    ElabNode::External(n - once_actions.len())
                } else {
                    ElabNode::Action(once_actions[*n])
                }
            })
            .collect(),
        node_names,
        parallel_plan,
        action_touch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, class: &str) -> ElabField {
        ElabField {
            name: name.to_string(),
            class: class.to_string(),
            vis: None,
            shape_len: 1,
            single: true,
            batch: false,
            handle: false,
            embedded: Vec::new(),
        }
    }

    fn comp(fields: Vec<ElabField>) -> ElabComp {
        ElabComp {
            name: "C".to_string(),
            synth: "none".to_string(),
            fields,
            interfaces: Vec::new(),
        }
    }

    fn slot(field: &str) -> SummarySlotRef {
        SummarySlotRef {
            field: field.to_string(),
            elem: SummaryElem::Whole,
        }
    }

    #[test]
    fn phase_error_once_writes_state() {
        // A `once` action whose summary set-writes a state
        // field: the macro rejects this in source, so the
        // phase check is exercised here on the pure core
        // directly (the frontend consumes summaries, not
        // source, and must reject the same shape).
        let mut summary = DerivedSummary::default();
        summary.set_writes.push(slot("count"));
        let input = ElabInput {
            sim_id: 1,
            comps: vec![comp(vec![field("count", "state")])],
            actions: vec![ElabAction {
                comp: 0,
                name: "up".to_string(),
                kind: "once".to_string(),
                summary,
            }],
            ..Default::default()
        };
        let err = elaborate(&input).unwrap_err();
        assert!(err.contains("phase"), "unexpected error: {err}");
    }

    #[test]
    fn cycle_error_names_path() {
        // Two actions each consuming the other's set with
        // bypass vis both ways: a schedule cycle.
        let mut a = DerivedSummary::default();
        a.valid_tests.push(slot("y"));
        a.consume_writes.push(slot("y"));
        a.set_writes.push(slot("x"));
        let mut b = DerivedSummary::default();
        b.valid_tests.push(slot("x"));
        b.consume_writes.push(slot("x"));
        b.set_writes.push(slot("y"));
        let mut fx = field("x", "pending");
        fx.vis = Some("bypass".to_string());
        let mut fy = field("y", "pending");
        fy.vis = Some("bypass".to_string());
        let input = ElabInput {
            sim_id: 1,
            comps: vec![comp(vec![fx, fy])],
            actions: vec![
                ElabAction {
                    comp: 0,
                    name: "a".to_string(),
                    kind: "once".to_string(),
                    summary: a,
                },
                ElabAction {
                    comp: 0,
                    name: "b".to_string(),
                    kind: "once".to_string(),
                    summary: b,
                },
            ],
            ..Default::default()
        };
        let err = elaborate(&input).unwrap_err();
        assert!(
            err.contains("cycle") || err.contains("C.a") || err.contains("C.b"),
            "unexpected error: {err}"
        );
    }
}
