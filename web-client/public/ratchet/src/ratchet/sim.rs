//! Elaborator (§3–§5 checks + schedule construction) and tick simulator (§6).

use crate::design::{
    ActionSnapshot, CallerFieldSnapshot, ComponentSnapshot, DesignSnapshot, FieldSnapshot,
    InterfacePart, InterfaceSignal, InterfaceSnapshot, MethodSnapshot, ProbeSnapshot,
    ScheduleStep,
};
use crate::summary::{
    ActionKind, CallForm, CallerState, Elem, EmbeddedRef, FieldClass, Registrar, SlotRef,
    Summary, Vis,
};
use crate::trace::{
    leaf_bool, leaf_x, trace_excluded, CallCapture, MethodTraceMeta, SharedCapture,
    TraceGate, TraceKind, TraceLeaf, TraceSignalDef,
};
use crate::sv::{ComponentLayout, CostReport, FieldLayout, SynthClass};
use crate::tap::{TapEvent, TapQueue, TapRecorder};
use crate::{Caller, ClActions, ClComponent, Const, ProbeHandle, TapReceiver, Target};
use crate::interface::{check_contract, ContractInfo};
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Debug)]
pub struct ElabError(pub String);

impl fmt::Display for ElabError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "elaboration error: {}", self.0)
    }
}
impl std::error::Error for ElabError {}

fn err<T>(msg: String) -> Result<T, ElabError> {
    Err(ElabError(msg))
}

/// Declared interface effect summary (§3): the abstract shape an interface
/// declaration carries. `bind_declared` checks declared ⊇ derived.
#[derive(Clone, Debug, Default)]
pub struct DeclaredSummary {
    pub set_writes: Vec<String>,
    pub consume_writes: Vec<String>,
    pub payload_writes: Vec<String>,
    pub reads: Vec<String>,
}

impl DeclaredSummary {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_writes(mut self, v: &[&str]) -> Self {
        self.set_writes = v.iter().map(|s| s.to_string()).collect();
        self
    }
    pub fn consume_writes(mut self, v: &[&str]) -> Self {
        self.consume_writes = v.iter().map(|s| s.to_string()).collect();
        self
    }
    pub fn payload_writes(mut self, v: &[&str]) -> Self {
        self.payload_writes = v.iter().map(|s| s.to_string()).collect();
        self
    }
    pub fn reads(mut self, v: &[&str]) -> Self {
        self.reads = v.iter().map(|s| s.to_string()).collect();
        self
    }
}

/// A reference to a callee method, produced by macro-generated
/// `Type::method_ref()` / `Type::method_ref(index)` functions.
pub struct MethodRef<T, A, R> {
    pub name: String,
    pub index: Option<usize>,
    pub summary: Summary,
    pub vis: Option<Vis>,
    pub rdy_fn: Rc<dyn Fn(&Rc<RefCell<T>>) -> bool>,
    pub call_fn: Rc<dyn Fn(&Rc<RefCell<T>>, A) -> R>,
    /// Argument/return waveform-trace metadata (§9.1).
    pub trace_meta: MethodTraceMeta<A, R>,
}

impl<T, A, R> MethodRef<T, A, R> {
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: &str,
        index: Option<usize>,
        summary: Summary,
        vis: Option<Vis>,
        rdy_fn: Rc<dyn Fn(&Rc<RefCell<T>>) -> bool>,
        call_fn: Rc<dyn Fn(&Rc<RefCell<T>>, A) -> R>,
        trace_meta: MethodTraceMeta<A, R>,
    ) -> Self {
        MethodRef {
            name: name.to_string(),
            index,
            summary,
            vis,
            rdy_fn,
            call_fn,
            trace_meta,
        }
    }
}

/// Handle to a registered component instance. Carries the identity
/// of the `Sim` that registered it: binding a caller to a handle
/// from another `Sim` is an elaboration error, not a silent
/// absence from tick.
pub struct CompHandle<T> {
    sim: u64,
    id: usize,
    rc: Rc<RefCell<T>>,
}

impl<T> Clone for CompHandle<T> {
    fn clone(&self) -> Self {
        CompHandle { sim: self.sim, id: self.id, rc: self.rc.clone() }
    }
}

impl<T> CompHandle<T> {
    pub fn id(&self) -> usize {
        self.id
    }
    #[doc(hidden)]
    pub fn __cl_sim_token(&self) -> u64 {
        self.sim
    }
    pub fn borrow(&self) -> Ref<'_, T> {
        self.rc.borrow()
    }
    pub fn borrow_mut(&self) -> RefMut<'_, T> {
        self.rc.borrow_mut()
    }
    #[doc(hidden)]
    pub fn rc(&self) -> Rc<RefCell<T>> {
        self.rc.clone()
    }
}

/// Connect a caller interface to a callee method (§3 `bind`).
pub fn bind<T: 'static, A: 'static, R: 'static>(caller: &mut Caller<A, R>, comp: &CompHandle<T>, m: MethodRef<T, A, R>) {
    bind_inner(caller, comp, m, None, None);
}

/// `bind` under an interface contract (§3 API/impl); called by
/// `bind_contract` after its bind-time bound check.
pub(crate) fn bind_contract_inner<T: 'static, A: 'static, R: 'static>(
    caller: &mut Caller<A, R>,
    comp: &CompHandle<T>,
    m: MethodRef<T, A, R>,
    contract: ContractInfo,
) {
    bind_inner(caller, comp, m, None, Some(contract));
}

/// Conditional wiring (§3 topology is config, §1 `Const<T>`):
/// run the wiring closure iff the elaboration-constant condition
/// holds. The condition is a `Const<bool>`, so a data-dependent
/// wiring condition is a rustc type error at this site; only the
/// taken branch is elaborated, exactly as the `if` spelling.
///
/// ```ignore
/// let en = top.borrow().cfg_enable();
/// bind_if(en, || {
///     bind(&mut top.borrow_mut().out, &sink, Sink::recv_ref());
/// });
/// ```
///
/// Bind the condition to a local first when it is read through a
/// handle borrow: a `top.borrow()` temporary in argument position
/// lives across the call and collides with the closure's
/// `borrow_mut`.
pub fn bind_if(cond: Const<bool>, wiring: impl FnOnce()) {
    if cond.get() {
        wiring();
    }
}

/// Optional-child presence (§3 topology is config, §1 `Const<T>`):
/// `Some(handle)` iff the elaboration-constant condition holds,
/// else `None` — the absent child does not exist in the design.
/// The creating closure runs only in the present config, so the
/// absent config creates no instance at all.
///
/// ```ignore
/// let sink: Option<CompHandle<Sink>> =
///     present_if(const_lit!(ENABLE != 0), || sim.add(Sink::construct()));
/// ```
pub fn present_if<T>(
    cond: Const<bool>,
    make: impl FnOnce() -> CompHandle<T>,
) -> Option<CompHandle<T>> {
    if cond.get() {
        Some(make())
    } else {
        None
    }
}

/// `bind` with a declared interface summary; elaboration checks
/// declared ⊇ derived (§3).
pub fn bind_declared<T: 'static, A: 'static, R: 'static>(
    caller: &mut Caller<A, R>,
    comp: &CompHandle<T>,
    m: MethodRef<T, A, R>,
    declared: DeclaredSummary,
) {
    bind_inner(caller, comp, m, Some(declared), None);
}

thread_local! {
    /// Every caller cell ever bound on this thread (weak refs;
    /// dead cells pruned at check time), plus a generation counter
    /// bumped on each bind. Elaboration (and tick, when the
    /// generation moved) verifies that every live bound caller
    /// targeting this `Sim` is a registered `#[caller]` field or a
    /// declared external — otherwise its owning component was
    /// constructed and bound but never `Sim::add`-ed, and would be
    /// silently absent from tick.
    static BOUND_CALLERS: RefCell<(u64, Vec<Weak<dyn CallerState>>)> =
        const { RefCell::new((0, Vec::new())) };
}

fn register_bound_caller(cell: &Rc<dyn CallerState>) {
    BOUND_CALLERS.with(|reg| {
        let mut reg = reg.borrow_mut();
        reg.0 += 1;
        let weak = Rc::downgrade(cell);
        if !reg.1.iter().any(|w| Weak::ptr_eq(w, &weak)) {
            reg.1.push(weak);
        }
    });
}

fn bound_caller_generation() -> u64 {
    BOUND_CALLERS.with(|reg| reg.borrow().0)
}

fn bind_inner<T: 'static, A: 'static, R: 'static>(
    caller: &mut Caller<A, R>,
    comp: &CompHandle<T>,
    m: MethodRef<T, A, R>,
    declared: Option<DeclaredSummary>,
    contract: Option<ContractInfo>,
) {
    register_bound_caller(
        &(caller.inner.clone() as Rc<dyn CallerState>),
    );
    let rc1 = comp.rc.clone();
    let rc2 = comp.rc.clone();
    let rdy_fn = m.rdy_fn.clone();
    let call_fn = m.call_fn.clone();
    let mut inner = caller.inner.borrow_mut();
    assert!(
        inner.taps.is_empty(),
        "bind: rebinding a tapped caller interface; drop the TapReceiver first \
         (a tap's event stream must never be silently retargeted)"
    );
    inner.target = Some(Target {
        sim: comp.sim,
        comp: comp.id,
        method: m.name.clone(),
        index: m.index,
    });
    inner.rdy_fn = Some(Rc::new(move || rdy_fn(&rc1)));
    inner.call_fn = Some(Rc::new(move |a| call_fn(&rc2, a)));
    inner.declared = declared;
    inner.contract = contract;
    inner.trace_meta = Some(m.trace_meta);
}

// ---------- resolved summaries ----------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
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
    fn display(&self, reg: &Registrar) -> String {
        match self.elem {
            Some(i) => format!("{}.{}[{}]", reg.comps[self.comp].name, self.field, i),
            None => format!("{}.{}", reg.comps[self.comp].name, self.field),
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
fn field_is_batch(reg: &Registrar, comp: usize, field: &str) -> bool {
    reg.comps[comp]
        .fields
        .iter()
        .any(|f| f.name == field && f.batch)
}

fn field_class(reg: &Registrar, comp: usize, field: &str) -> Option<FieldClass> {
    reg.comps[comp]
        .fields
        .iter()
        .find(|f| f.name == field)
        .map(|f| f.class)
}

fn resolve_ref(
    reg: &Registrar,
    comp: usize,
    r: &SlotRef,
    family_index: Option<usize>,
) -> SlotKey {
    let _ = reg;
    let elem = match r.elem {
        Elem::Whole => None,
        Elem::Index(i) => Some(i),
        Elem::Family => family_index,
    };
    SlotKey { comp, field: r.field.clone(), elem }
}

/// Resolve a syntactic summary against the component's field table.
fn resolve(
    reg: &Registrar,
    comp: usize,
    s: &Summary,
    family_index: Option<usize>,
    ctx: &str,
) -> Result<RSum, ElabError> {
    let mut out = RSum::default();
    let class_of = |field: &str| -> Result<FieldClass, ElabError> {
        field_class(reg, comp, field).ok_or_else(|| {
            ElabError(format!(
                "{ctx}: access to unknown field `{field}` of {}",
                reg.comps[comp].name
            ))
        })
    };
    let key = |r: &SlotRef| resolve_ref(reg, comp, r, family_index);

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
            let Some(info) = reg.comps[comp].fields.iter().find(|f| &f.name == field)
            else {
                continue; // unknown field: class_of below names it
            };
            if info.handle {
                return err(format!(
                    "{ctx}: interface-only access (§3): action touches subcomponent \
                     handle field `{field}` of {} directly; a component reaches \
                     subcomponents only through a #[caller] interface \
                     (call/try_call/rdy) — for observability add a query #[callee] \
                     on the child and call it through a caller field, or read the \
                     child from testbench code via borrow()",
                    reg.comps[comp].name
                ));
            }
            if info.class == FieldClass::Probe {
                return err(format!(
                    "{ctx}: probe layers (§1): checked code touches #[probe] \
                     field `{field}` of {}; probes are observation only and \
                     never feed design logic — read the sampled value from \
                     testbench code via Sim::probe::<T>(...) \
                     ProbeHandle::sample()",
                    reg.comps[comp].name
                ));
            }
            if info.class == FieldClass::Caller && *form == Form::Touch {
                return err(format!(
                    "{ctx}: interface-only access (§3): action touches #[caller] \
                     field `{field}` of {} other than through call/try_call/rdy \
                     (or a caller-array shape read); the caller interface itself \
                     is construct-time wiring, not action data",
                    reg.comps[comp].name
                ));
            }
        }
    }

    for r in &s.set_writes {
        match class_of(&r.field)? {
            FieldClass::Pending => out.set_writes.push(key(r)),
            FieldClass::Next => out.next_writes.push(key(r)),
            FieldClass::State => out.state_writes.push((comp, r.field.clone())),
            c => {
                return err(format!(
                    "{ctx}: set() on {} field `{}`",
                    c.name(),
                    r.field
                ))
            }
        }
    }
    for r in &s.consume_writes {
        match class_of(&r.field)? {
            FieldClass::Pending => out.consume_writes.push(key(r)),
            c => {
                return err(format!(
                    "{ctx}: consume() on {} field `{}` (only #[pending] slots are consumed)",
                    c.name(),
                    r.field
                ))
            }
        }
    }
    for r in &s.payload_writes {
        match class_of(&r.field)? {
            FieldClass::Pending => out.payload_writes.push(key(r)),
            c => {
                return err(format!(
                    "{ctx}: peek_mut() on {} field `{}`",
                    c.name(),
                    r.field
                ))
            }
        }
    }
    for r in &s.valid_tests {
        match class_of(&r.field)? {
            FieldClass::Pending => out.valid_tests.push(key(r)),
            FieldClass::Next => out.next_reads.push(key(r)),
            c => {
                return err(format!(
                    "{ctx}: valid() on {} field `{}`",
                    c.name(),
                    r.field
                ))
            }
        }
    }
    for r in &s.peeks {
        match class_of(&r.field)? {
            FieldClass::Pending => out.peeks.push(key(r)),
            FieldClass::Next => out.next_reads.push(key(r)),
            c => {
                return err(format!(
                    "{ctx}: peek() on {} field `{}`",
                    c.name(),
                    r.field
                ))
            }
        }
    }
    for r in &s.consumed_tests {
        match class_of(&r.field)? {
            FieldClass::Pending => out.consumed_tests.push(key(r)),
            c => {
                return err(format!(
                    "{ctx}: consumed() on {} field `{}`",
                    c.name(),
                    r.field
                ))
            }
        }
    }
    for r in &s.control_tests {
        match class_of(&r.field)? {
            FieldClass::Pending => out.control_tests.push(key(r)),
            FieldClass::Next => out.next_reads.push(key(r)),
            // len()/is_empty() on a #[state] array is a state read;
            // on plain/caller arrays it is elaboration-time shape.
            FieldClass::State => out.state_reads.push((comp, r.field.clone())),
            FieldClass::Caller | FieldClass::Plain => {}
            FieldClass::Probe => {
                return err(format!(
                    "{ctx}: probe layers (§1): control read of #[probe] field `{}`; probes are observation only",
                    r.field
                ))
            }
        }
    }
    for r in &s.takes {
        match class_of(&r.field)? {
            FieldClass::Next => out.next_takes.push(key(r)),
            c => {
                return err(format!(
                    "{ctx}: take() on {} field `{}` (only #[next] fields are taken)",
                    c.name(),
                    r.field
                ))
            }
        }
    }
    for r in &s.gets {
        match class_of(&r.field)? {
            FieldClass::State => out.state_reads.push((comp, r.field.clone())),
            // `get()` on a plain (config) field — a `Const<T>`
            // config value extracted with `.get()` (§1), or a
            // frozen config container lookup — is a const read:
            // non-touching, like every plain-field read. (A
            // handle-containing plain field is already rejected
            // by the interface-only touch check above.)
            FieldClass::Plain => {}
            c => {
                return err(format!(
                    "{ctx}: get() on {} field `{}`",
                    c.name(),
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
            FieldClass::Plain => {}
            c => {
                return err(format!(
                    "{ctx}: const read `self.cfg_{f}()` names {} field `{f}`; \
                     Const<T> is minted only from plain (config) fields, \
                     const generics, and literals (spec §1) — a {} field \
                     holds simulation-time data and cannot be an \
                     elaboration constant",
                    c.name(),
                    c.name()
                ))
            }
        }
    }
    for f in &s.field_reads {
        match class_of(f)? {
            FieldClass::State => out.state_reads.push((comp, f.clone())),
            FieldClass::Pending => {
                // Whole-slot read (e.g. shared-ref helper): charge all
                // read kinds conservatively.
                let k = SlotKey { comp, field: f.clone(), elem: None };
                out.valid_tests.push(k.clone());
                out.peeks.push(k.clone());
                out.consumed_tests.push(k);
            }
            FieldClass::Next => out.next_reads.push(SlotKey {
                comp,
                field: f.clone(),
                elem: None,
            }),
            FieldClass::Caller | FieldClass::Plain => {}
            FieldClass::Probe => {
                return err(format!(
                    "{ctx}: probe layers (§1): read of #[probe] field `{f}` in checked code; probes are observation only and never feed design logic",
                ))
            }
        }
    }
    for f in &s.field_writes {
        match class_of(f)? {
            FieldClass::State => out.state_writes.push((comp, f.clone())),
            FieldClass::Next => out.next_writes.push(SlotKey {
                comp,
                field: f.clone(),
                elem: None,
            }),
            FieldClass::Pending => {
                return err(format!(
                    "{ctx}: direct assignment to #[pending] field `{f}`; use set()"
                ))
            }
            FieldClass::Caller => {
                return err(format!(
                    "{ctx}: assignment to #[caller] field `{f}` outside construct"
                ))
            }
            FieldClass::Plain => out.plain_writes.push((comp, f.clone())),
            FieldClass::Probe => {
                return err(format!(
                    "{ctx}: probe layers (§1): assignment to #[probe] field `{f}`; probe values are computed by the declared expr, sampled end-of-tick"
                ))
            }
        }
    }
    for f in &s.helper_ref {
        match class_of(f)? {
            FieldClass::State => out.state_reads.push((comp, f.clone())),
            FieldClass::Pending => {
                let k = SlotKey { comp, field: f.clone(), elem: None };
                out.valid_tests.push(k.clone());
                out.peeks.push(k.clone());
                out.consumed_tests.push(k);
            }
            FieldClass::Next => out.next_reads.push(SlotKey {
                comp,
                field: f.clone(),
                elem: None,
            }),
            FieldClass::Caller | FieldClass::Plain => {}
            FieldClass::Probe => {
                return err(format!(
                    "{ctx}: probe layers (§1): read of #[probe] field `{f}` in checked code; probes are observation only and never feed design logic",
                ))
            }
        }
    }
    for f in &s.helper_mut {
        // Single-field &mut helper (§2): charged conservatively with all
        // parts for that field.
        match class_of(f)? {
            FieldClass::State => {
                out.state_reads.push((comp, f.clone()));
                out.state_writes.push((comp, f.clone()));
            }
            FieldClass::Pending => {
                let k = SlotKey { comp, field: f.clone(), elem: None };
                out.valid_tests.push(k.clone());
                out.peeks.push(k.clone());
                out.consumed_tests.push(k.clone());
                out.set_writes.push(k.clone());
                out.consume_writes.push(k.clone());
                out.payload_writes.push(k);
            }
            FieldClass::Next => {
                let k = SlotKey { comp, field: f.clone(), elem: None };
                out.next_reads.push(k.clone());
                out.next_writes.push(k.clone());
                out.next_takes.push(k);
            }
            FieldClass::Caller | FieldClass::Plain => {
                out.plain_writes.push((comp, f.clone()))
            }
            FieldClass::Probe => {
                return err(format!(
                    "{ctx}: probe layers (§1): &mut helper reference to #[probe] field `{f}` in checked code; probes are observation only"
                ))
            }
        }
    }
    for r in &s.helper_writes {
        // Whole-value write through a helper's &mut parameter (§2).
        match class_of(&r.field)? {
            FieldClass::State => {
                out.state_reads.push((comp, r.field.clone()));
                out.state_writes.push((comp, r.field.clone()));
            }
            FieldClass::Pending => {
                // Replacing the whole slot: a new lifecycle.
                out.set_writes.push(key(r));
                out.consume_writes.push(key(r));
            }
            FieldClass::Next => out.next_writes.push(key(r)),
            FieldClass::Caller => {
                return err(format!(
                    "{ctx}: &mut helper write to #[caller] field `{}`",
                    r.field
                ))
            }
            FieldClass::Plain => out.plain_writes.push((comp, r.field.clone())),
            FieldClass::Probe => {
                return err(format!(
                    "{ctx}: probe layers (§1): &mut helper write to #[probe] field `{}` in checked code; probes are observation only",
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
        out.helper_mut.push(SlotKey { comp, field: f.clone(), elem: None });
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
    reg: &Registrar,
    phase: Phase,
    s: &Summary,
    r: &RSum,
    ctx: &str,
) -> Result<(), ElabError> {
    let bad = |what: &str, field: &str| -> ElabError {
        ElabError(format!("{ctx}: phase violation (§2): {what} `{field}`"))
    };
    // §2 single-field form: the field named by `&mut self.field` must
    // be writable in the caller's phase, exactly as a direct write is
    // — even if the helper's derived ops happen to be read-only.
    for k in &r.helper_mut {
        let class = field_class(reg, k.comp, &k.field);
        let writable = match phase {
            Phase::Callee => class == Some(FieldClass::Pending),
            Phase::Once => matches!(class, Some(FieldClass::Pending | FieldClass::Next)),
            Phase::Commit => matches!(class, Some(FieldClass::State | FieldClass::Pending)),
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
                return err(format!(
                    "{ctx}: phase violation (§2): #[callee] bodies make no interface calls"
                ));
            }
            if let Some((_, f)) = r.state_writes.first() {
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
                return err(format!(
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
    let _ = reg;
    Ok(())
}

struct MethodInst {
    target: Target,
    rsum: RSum,
    guard_rsum: RSum,
    vis: Option<Vis>,
    display: String,
}

impl MethodInst {
    /// §4 rdy read set: guard reads ∪ validity+consumed state of every
    /// set-write slot not freed on every path before its set. For a
    /// batch the derived conjunct reads occupancy instead (§3 ruling
    /// A): a control test, ordered against pushes and drains (§5).
    fn rdy_reads(&self, reg: &Registrar) -> RSum {
        let mut out = RSum::default();
        out.valid_tests.extend(self.guard_rsum.valid_tests.iter().cloned());
        out.consumed_tests
            .extend(self.guard_rsum.consumed_tests.iter().cloned());
        out.control_tests
            .extend(self.guard_rsum.control_tests.iter().cloned());
        out.state_reads.extend(self.guard_rsum.state_reads.iter().cloned());
        for s in &self.rsum.set_writes {
            if self
                .rsum
                .consume_before_set
                .iter()
                .any(|c| c.overlaps(s))
            {
                continue;
            }
            if field_is_batch(reg, s.comp, &s.field) {
                out.control_tests.push(s.clone());
            } else {
                out.valid_tests.push(s.clone());
                out.consumed_tests.push(s.clone());
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug)]
enum SchedNode {
    Action(usize),   // index into reg.actions
    External(usize), // index into externals: one pseudo-action per
                     // external interface (§9, corrected 2026-12-21)
}

/// One step of the parallel execution plan (TODO 3), precomputed at
/// elaboration: DAG levels in ascending depth, nodes within a level
/// in schedule order, partitioned into interval batches whose
/// physical component touch sets are pairwise disjoint. External
/// pseudo-actions are serial steps (testbench closures are arbitrary
/// code and run on the calling thread at their schedule position).
#[derive(Clone, Debug)]
enum PlanStep {
    Batch(Vec<usize>), // action indices, schedule order
    External(usize),
}

/// Pointer to an action's exec closure, sent to pool workers.
///
/// # Soundness (TODO 3)
/// `Rc<RefCell<T>>` component storage is neither `Send` nor `Sync`,
/// so parallel execution rests on the elaborator's proofs, not on
/// the type system:
///
/// - Actions in one batch are pairwise incomparable in the schedule
///   DAG (same longest-path level), so by ambiguity rejection (§5)
///   every observable pair between them is already sequenced or
///   unobservable: their effects commute and neither can observe
///   the other's writes. This is the same invariance `sched_seed`
///   permutation relies on.
/// - Their physical touch sets (own component + every callee target
///   component named by a call site, `rdy` included) are pairwise
///   disjoint by plan construction, so no two concurrent actions
///   `borrow_mut` the same component, call through the same caller
///   cell (unique calling action, §3), or write the same trace
///   capture cell (one per interface, unique caller). Callee bodies
///   make no interface calls (§2), so touch sets do not grow
///   transitively.
/// - Checked bodies contain no statics, thread-locals, `unsafe`, or
///   interior-mutability types (macro + driver), and storage holds
///   no `Rc`/`RefCell` user data (driver storage walk), so the only
///   shared mutable locations an action can reach are its touch
///   set's components and caller cells. The trace gate `Cell` is
///   read-only during a tick (written only between ticks).
/// - The pointer is dereferenced only inside the batch barrier:
///   `tick` holds `&mut Sim`, the registrar outlives the batch, and
///   no batch action runs after the barrier releases. Component
///   handles are `!Send`/`!Sync` (`Rc`), so safe user code cannot
///   touch a component from another thread concurrently either.
#[derive(Clone, Copy)]
struct ExecPtr(*const Rc<dyn Fn()>);

// SAFETY: see the soundness argument on `ExecPtr`. Concurrent calls
// through distinct pointers touch disjoint components; the same
// pointer is claimed by exactly one thread via the batch work
// counter.
unsafe impl Send for ExecPtr {}
unsafe impl Sync for ExecPtr {}

impl ExecPtr {
    /// # Safety
    /// Caller must uphold the batch discipline documented on
    /// `ExecPtr`: disjoint touch sets, barrier-bounded lifetime.
    unsafe fn call(&self) {
        // SAFETY: per the type-level argument; the registrar record
        // this points into is alive for the whole batch.
        unsafe { (*self.0)() }
    }
}

/// One batch of independent actions shared with pool workers.
/// Workers and the calling thread claim actions by atomic index
/// (work stealing for uneven action costs); results are collected
/// per schedule position so fault reporting is deterministic.
struct BatchWork {
    execs: Vec<ExecPtr>,
    next: AtomicUsize,
    // One slot per action, written only by the thread that claimed
    // that index and read only after `remaining` reaches zero
    // (acquire), so no per-slot lock is needed.
    results: Vec<ResultSlot>,
    remaining: AtomicUsize,
    done: (Mutex<()>, Condvar),
}

struct ResultSlot(std::cell::UnsafeCell<Option<Result<(), Box<dyn std::any::Any + Send>>>>);

// SAFETY: slot i is written by exactly one thread (the claim
// winner for index i) and read after the batch barrier, which
// happens-after every write via the `remaining` atomic.
unsafe impl Sync for ResultSlot {}

impl BatchWork {
    fn run(&self) {
        loop {
            let i = self.next.fetch_add(1, Ordering::Relaxed);
            if i >= self.execs.len() {
                return;
            }
            let exec = self.execs[i];
            // SAFETY: batch discipline, see `ExecPtr`.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                exec.call()
            }));
            // SAFETY: this thread claimed index i; no other thread
            // writes slot i, and readers wait for the barrier.
            unsafe { *self.results[i].0.get() = Some(r) };
            if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
                let (lock, cv) = &self.done;
                let _guard = lock.lock().unwrap();
                cv.notify_all();
            }
        }
    }

    fn wait(&self) {
        // Spin briefly (the common case: peers finish within
        // microseconds), then park on the condvar the last
        // finisher signals.
        for _ in 0..4000 {
            if self.remaining.load(Ordering::Acquire) == 0 {
                return;
            }
            std::hint::spin_loop();
        }
        let (lock, cv) = &self.done;
        let mut guard = lock.lock().unwrap();
        while self.remaining.load(Ordering::Acquire) > 0 {
            guard = cv.wait(guard).unwrap();
        }
    }
}

/// Persistent worker pool for parallel ONCE execution (TODO 3).
/// `threads - 1` workers; the calling thread participates as the
/// remaining thread, so a batch of one never leaves the caller.
/// Wakeup is a generation broadcast: workers spin briefly on the
/// generation counter (batch cadence in a running simulation is
/// microseconds; a condvar wake costs more than a light batch),
/// then park. One lock + `notify_all` per batch regardless.
struct Pool {
    shared: Arc<PoolShared>,
    handles: Vec<std::thread::JoinHandle<()>>,
}

struct PoolShared {
    generation: AtomicU64,
    state: Mutex<PoolState>,
    cv: Condvar,
}

struct PoolState {
    work: Option<Arc<BatchWork>>,
    shutdown: bool,
}

impl Pool {
    fn new(threads: usize) -> Pool {
        let workers = threads.saturating_sub(1);
        let shared = Arc::new(PoolShared {
            generation: AtomicU64::new(0),
            state: Mutex::new(PoolState { work: None, shutdown: false }),
            cv: Condvar::new(),
        });
        let mut handles = Vec::new();
        for w in 0..workers {
            let shared = shared.clone();
            handles.push(
                std::thread::Builder::new()
                    .name(format!("ratchet-worker-{w}"))
                    .spawn(move || {
                        let mut seen = 0u64;
                        loop {
                            // Spin, then yield, then park: the
                            // next batch usually arrives within
                            // one COMMIT phase.
                            let mut spins = 0u32;
                            while shared.generation.load(Ordering::Acquire) == seen {
                                spins += 1;
                                if spins < 20_000 {
                                    std::hint::spin_loop();
                                } else if spins < 20_100 {
                                    std::thread::yield_now();
                                } else {
                                    let state = shared.state.lock().unwrap();
                                    if state.shutdown {
                                        return;
                                    }
                                    if shared.generation.load(Ordering::Acquire) == seen {
                                        drop(shared.cv.wait(state).unwrap());
                                    }
                                    spins = 0;
                                }
                            }
                            let (work, shutdown) = {
                                let state = shared.state.lock().unwrap();
                                (state.work.clone(), state.shutdown)
                            };
                            if shutdown {
                                return;
                            }
                            seen = shared.generation.load(Ordering::Acquire);
                            if let Some(work) = work {
                                work.run();
                            }
                        }
                    })
                    .expect("spawn ratchet worker thread"),
            );
        }
        Pool { shared, handles }
    }

    /// Run one batch: broadcast to workers, participate, barrier,
    /// then re-raise the earliest fault in schedule order, if
    /// any. Later batches/levels do not run after a fault;
    /// same-batch peers run to completion (no rollback exists for
    /// component state), the cycle is not sampled and does not
    /// advance.
    fn run_batch(&self, execs: Vec<ExecPtr>) {
        let n = execs.len();
        let work = Arc::new(BatchWork {
            execs,
            next: AtomicUsize::new(0),
            results: (0..n).map(|_| ResultSlot(std::cell::UnsafeCell::new(None))).collect(),
            remaining: AtomicUsize::new(n),
            done: (Mutex::new(()), Condvar::new()),
        });
        {
            let mut state = self.shared.state.lock().unwrap();
            state.work = Some(work.clone());
            self.shared.generation.fetch_add(1, Ordering::AcqRel);
            self.shared.cv.notify_all();
        }
        work.run();
        work.wait();
        for slot in &work.results {
            // SAFETY: barrier passed; every slot was written by
            // its claim winner before `remaining` reached zero.
            let r = unsafe { (*slot.0.get()).take() };
            if let Some(Err(payload)) = r {
                std::panic::resume_unwind(payload);
            }
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        {
            let mut state = self.shared.state.lock().unwrap();
            state.shutdown = true;
            self.shared.generation.fetch_add(1, Ordering::AcqRel);
            self.shared.cv.notify_all();
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

/// Handle for one declared external (testbench) interface, returned by
/// `declare_external`. Used with `tick_parts` to run each interface's
/// calls at its own pseudo-action position in the schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExternalId {
    sim: u64,
    idx: usize,
}

pub struct Sim {
    /// Process-unique identity token; handles and bound targets
    /// carry it so cross-`Sim` wiring is an elaboration error.
    id: u64,
    /// Bound-caller registry generation last verified by
    /// elaboration/tick.
    bound_gen_checked: u64,
    reg: Registrar,
    externals: Vec<Target>,
    external_states: Vec<Rc<dyn crate::CallerState>>,
    witnesses: Vec<(usize, String, usize, String)>,
    schedule: Option<Vec<SchedNode>>,
    node_names: Vec<String>,
    binding_snapshot: Vec<(usize, String, Option<usize>, Option<Target>)>,
    /// Rendered SV P0 report (layout + div/mod cost + notes), built
    /// at elaboration when any component is synth/blackbox.
    sv_report: Option<String>,
    seed: Option<u64>,
    /// Parallel ONCE execution (TODO 3): total threads including
    /// the caller; 0 = off (default, serial path unchanged).
    parallel_threads: usize,
    /// Granularity gate: below this many `#[once]` actions a tick
    /// stays serial even when parallel mode is on.
    parallel_min_actions: usize,
    /// Worker pool, spawned lazily at the first parallel batch so
    /// toggling on costs nothing for models under the gate.
    pool: Option<Pool>,
    /// Precomputed level/batch plan; `None` until elaborated.
    parallel_plan: Option<Rc<Vec<PlanStep>>>,
    cycle: u64,
    /// Shared view of `cycle` for monitor taps (set at tick start so
    /// recorded events carry the cycle in which the call fired).
    cycle_cell: Rc<Cell<u64>>,
    /// Active FST trace (§9.1); `None` = tracing off, zero cost.
    trace: Option<TraceState>,
    /// Gate applied to a trace started later / mirrored into the
    /// active trace's call-capture gate.
    trace_gate: bool,
    /// Probe layer toggles (§1 probe layers, Q9 flat registry):
    /// layer name -> sampling enabled. Absent = enabled (default);
    /// `set_layer` validates against the declared registry.
    layers: HashMap<String, bool>,
    /// True while a tick/reset is executing: probe force/release
    /// (Q7) are serial testbench actions between ticks and panic
    /// while this is set (shared with every `ProbeHandle`).
    ticking: Rc<Cell<bool>>,
}

/// One bound callee method instance's trace signals:
/// `<comp>.<method>.rdy`, `.call`, argument leaves, `ret` leaves.
struct IfaceTrace {
    capture: SharedCapture,
    rdy_fn: Option<Rc<dyn Fn() -> bool>>,
    arg_widths: Vec<u32>,
    ret_widths: Vec<u32>,
}

/// Output of the shared naming/layout pass (`Sim::trace_layout`):
/// everything FST tracing and the design snapshot need, built once
/// so both name signals identically.
struct TraceLayout {
    comp_paths: Vec<Vec<String>>,
    scope_component: HashMap<Vec<String>, String>,
    /// All leaf definitions in FST sample order (fields, then
    /// interfaces).
    defs: Vec<TraceSignalDef>,
    /// Per component, per traced field: (field name, class, leaves).
    field_defs: Vec<Vec<(String, FieldClass, Vec<TraceSignalDef>)>>,
    field_samples: Vec<Rc<dyn Fn(&mut Vec<TraceLeaf>)>>,
    /// Distinct bound caller cells (registered fields + externals).
    cells: Vec<Rc<dyn CallerState>>,
    interfaces: Vec<IfaceLayout>,
}

/// One bound interface's layout: target plus part-tagged leaves.
struct IfaceLayout {
    target: Target,
    signals: Vec<InterfaceSignal>,
    arg_widths: Vec<u32>,
    ret_widths: Vec<u32>,
}

struct TraceState {
    writer: fst_writer::FstBodyWriter<std::io::BufWriter<std::fs::File>>,
    path: PathBuf,
    /// All signal definitions in sample order (fields, then
    /// interfaces), before filtering.
    defs: Vec<TraceSignalDef>,
    /// Per-def FST signal id; `None` = excluded by the filter.
    ids: Vec<Option<fst_writer::FstSignalId>>,
    field_samples: Vec<Rc<dyn Fn(&mut Vec<TraceLeaf>)>>,
    interfaces: Vec<IfaceTrace>,
    /// Caller cells with an installed trace wrapper (uninstall at
    /// finish, restoring the original call functions).
    installed: Vec<Rc<dyn CallerState>>,
    gate: TraceGate,
    samples_since_flush: u64,
    /// First sampling/write error, surfaced by `trace_finish`.
    /// Sampling stops after an error; simulation continues.
    error: Option<String>,
}

enum TickClosure<'a> {
    None,
    Single(&'a mut dyn FnMut()),
    Parts(&'a mut [(ExternalId, &'a mut dyn FnMut())]),
}

impl TickClosure<'_> {
    fn is_present(&self) -> bool {
        !matches!(self, TickClosure::None)
    }
}

/// Run the testbench closure(s) for one external interface at its
/// schedule position (§9). Always on the calling thread, serial
/// and parallel modes alike.
fn run_external(closure: &mut TickClosure<'_>, i: usize, single_ran: &mut bool) {
    match closure {
        TickClosure::None => {}
        TickClosure::Single(f) => {
            if !*single_ran {
                f();
                *single_ran = true;
            }
        }
        TickClosure::Parts(parts) => {
            for (id, f) in parts.iter_mut() {
                if id.idx == i {
                    f();
                }
            }
        }
    }
}

/// Sets `Sim::ticking` for one tick/reset, clearing on drop
/// (including panic unwind) so probe force/release (Q7) can
/// reject calls made during a tick.
struct TickingGuard(Rc<Cell<bool>>);

impl TickingGuard {
    fn new(cell: &Rc<Cell<bool>>) -> Self {
        cell.set(true);
        TickingGuard(cell.clone())
    }
}

impl Drop for TickingGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl Sim {
    pub fn new() -> Self {
        static NEXT_SIM_ID: AtomicU64 = AtomicU64::new(1);
        Sim {
            id: NEXT_SIM_ID.fetch_add(1, Ordering::Relaxed),
            bound_gen_checked: 0,
            reg: Registrar::new(),
            externals: Vec::new(),
            external_states: Vec::new(),
            witnesses: Vec::new(),
            schedule: None,
            node_names: Vec::new(),
            binding_snapshot: Vec::new(),
            sv_report: None,
            seed: None,
            parallel_threads: 0,
            parallel_min_actions: 32,
            pool: None,
            parallel_plan: None,
            cycle: 0,
            cycle_cell: Rc::new(Cell::new(0)),
            trace: None,
            trace_gate: true,
            layers: HashMap::new(),
            ticking: Rc::new(Cell::new(false)),
        }
    }

    /// Register a component instance. Subcomponents are added explicitly
    /// (hierarchy registration is explicit in this encoding); bind caller
    /// fields afterwards, then `elaborate`.
    pub fn add<T: ClComponent + ClActions>(&mut self, comp: T) -> CompHandle<T> {
        assert!(
            self.schedule.is_none(),
            "Sim::add after elaborate(); add all components before elaborating"
        );
        let rc = Rc::new(RefCell::new(comp));
        let id = T::cl_register(rc.clone(), &mut self.reg);
        T::cl_register_actions(rc.clone(), &mut self.reg, id);
        CompHandle { sim: self.id, id, rc }
    }

    /// Register a component instance under an instance name. The
    /// name is the component's scope path in waveform traces (§9.1);
    /// dots nest scopes (`"top.fetch"` traces under `top` > `fetch`).
    /// Unnamed components trace under their type name.
    pub fn add_named<T: ClComponent + ClActions>(
        &mut self,
        name: &str,
        comp: T,
    ) -> CompHandle<T> {
        let handle = self.add(comp);
        self.name_comp(handle.id(), name);
        handle
    }

    /// Conditionally register a component instance (§3 topology
    /// is config, §1 `Const<T>`): the instance exists iff the
    /// elaboration-constant condition holds. The creating closure
    /// runs only in the present config, so the absent config
    /// creates and registers nothing; the result is the
    /// `Option<CompHandle<T>>` optional-child value directly.
    pub fn add_if<T: ClComponent + ClActions>(
        &mut self,
        cond: Const<bool>,
        make: impl FnOnce() -> T,
    ) -> Option<CompHandle<T>> {
        if cond.get() {
            Some(self.add(make()))
        } else {
            None
        }
    }

    /// `add_if` under an instance name (see `add_named`).
    pub fn add_named_if<T: ClComponent + ClActions>(
        &mut self,
        name: &str,
        cond: Const<bool>,
        make: impl FnOnce() -> T,
    ) -> Option<CompHandle<T>> {
        if cond.get() {
            Some(self.add_named(name, make()))
        } else {
            None
        }
    }

    /// Register `count` instances of a component (§3 topology is
    /// config, §1 `Const<T>`): the replication count is an
    /// elaboration constant (`Const<usize>`), never a
    /// simulation-time value. `make` receives the instance index.
    pub fn add_count<T: ClComponent + ClActions>(
        &mut self,
        count: Const<usize>,
        mut make: impl FnMut(usize) -> T,
    ) -> Vec<CompHandle<T>> {
        (0..count.get()).map(|i| self.add(make(i))).collect()
    }

    /// Name (or rename) a registered component for tracing. Must be
    /// called before `trace_fst`.
    pub fn name_comp(&mut self, comp: usize, name: &str) {
        assert!(self.trace.is_none(), "name_comp after trace_fst()");
        assert!(
            comp < self.reg.comps.len(),
            "name_comp: component id {comp} out of range"
        );
        self.reg.comps[comp].instance_name = Some(name.to_string());
    }

    /// Declare that the testbench calls through this (bound) caller
    /// interface: the testbench becomes its unique calling action (§3),
    /// and the interface gets its own pseudo-action in the schedule DAG
    /// (§9). Returns the interface's handle for `tick_parts`.
    pub fn declare_external<A: 'static, R: 'static>(
        &mut self,
        caller: &Caller<A, R>,
    ) -> ExternalId {
        assert!(
            self.schedule.is_none(),
            "declare_external after elaborate()"
        );
        let target = caller
            .inner
            .borrow()
            .target
            .clone()
            .expect("declare_external on an unbound Caller; bind first");
        assert!(
            target.sim == self.id,
            "declare_external: caller is bound to {}.{} on a component \
             registered in a different Sim; add the component to this \
             Sim and bind to its handle",
            target.comp,
            target.method
        );
        if let Some(i) = self.externals.iter().position(|t| t == &target) {
            return ExternalId { sim: self.id, idx: i };
        }
        self.externals.push(target);
        self.external_states
            .push(caller.inner.clone() as Rc<dyn crate::CallerState>);
        ExternalId { sim: self.id, idx: self.externals.len() - 1 }
    }

    /// Subscribe a typed monitor tap to a bound caller interface
    /// (ratchet-verify MVP §9, grill G4): every completed call
    /// through `caller` — external or internal — is recorded as a
    /// `(cycle, args, ret)` event on the returned receiver.
    /// Recording only enqueues, so a tap cannot disturb scheduling
    /// or results; dropping the receiver unsubscribes. The caller
    /// must be bound to a component registered in this `Sim`;
    /// tapping an unbound or foreign caller is a hard error, never
    /// a silent empty stream.
    pub fn tap<A: Clone + 'static, R: Clone + 'static>(
        &mut self,
        caller: &Caller<A, R>,
        name: &str,
    ) -> TapReceiver<A, R> {
        let target = caller
            .inner
            .borrow()
            .target
            .clone()
            .expect("Sim::tap on an unbound Caller; bind first");
        assert!(
            target.sim == self.id,
            "Sim::tap: caller is bound to {}.{} on a component registered \
             in a different Sim",
            target.comp,
            target.method
        );
        let queue = Rc::new(RefCell::new(TapQueue::new()));
        // The clones tap recording needs live in this closure, so
        // `Caller::call`/`try_call` carry no `Clone` bounds and
        // non-`Clone` argument types stay callable untapped.
        let recorder: TapRecorder<A, R> = {
            let queue = queue.clone();
            let cycle_cell = self.cycle_cell.clone();
            Rc::new(move |args: &A| {
                let args = args.clone();
                let cycle = cycle_cell.get();
                let queue = queue.clone();
                Box::new(move |ret: &R| {
                    queue.borrow_mut().push(TapEvent {
                        cycle,
                        args,
                        ret: ret.clone(),
                    });
                }) as Box<dyn FnOnce(&R)>
            })
        };
        caller.inner.borrow_mut().taps.push(recorder.clone());
        TapReceiver::new(
            name.to_string(),
            queue,
            recorder,
            Rc::downgrade(&caller.inner),
        )
    }

    /// `order` witness assertion (§5): action/method `a` is sequenced
    /// before `b`. Names are `#[once]` block names or `#[callee]` method
    /// names (M(x) = x's unique calling action) within the given
    /// components.
    pub fn order_before(
        &mut self,
        a_comp: usize,
        a_name: &str,
        b_comp: usize,
        b_name: &str,
    ) {
        assert!(self.schedule.is_none(), "order_before after elaborate()");
        self.witnesses
            .push((a_comp, a_name.to_string(), b_comp, b_name.to_string()));
    }

    /// Schedule-permutation test hook (§5.4): select another linear
    /// extension of the schedule DAG. Conforming models are invariant.
    pub fn set_sched_seed(&mut self, seed: u64) {
        assert!(self.trace.is_none(), "set_sched_seed while tracing; trace_finish() first");
        self.seed = Some(seed);
        self.schedule = None;
        self.parallel_plan = None;
    }

    /// Parallel execution of independent `#[once]` actions
    /// (TODO 3, spec §6): `threads` is the total thread count
    /// including the calling thread; 0 or 1 turns the mode off.
    /// Default off; the serial path is unchanged when off.
    /// Toggleable at any time between ticks (before or after
    /// `elaborate()`); turning off joins the worker pool.
    ///
    /// Semantics are observably identical to serial execution:
    /// actions run in DAG-level batches of pairwise-independent,
    /// component-disjoint actions (§5 invariance), external
    /// testbench closures run serially at their schedule position,
    /// trace sampling is unchanged, and a faulting batch reports
    /// the earliest fault in schedule order with no later batch
    /// or level run and the cycle neither sampled nor advanced.
    pub fn set_parallel_threads(&mut self, threads: usize) {
        if threads <= 1 {
            self.parallel_threads = 0;
            self.pool = None;
        } else {
            if self.parallel_threads != threads {
                // Respawn lazily at the new size on next batch.
                self.pool = None;
            }
            self.parallel_threads = threads;
        }
    }

    /// Turn parallel execution on (thread count =
    /// `available_parallelism`) or off. See
    /// [`Sim::set_parallel_threads`].
    pub fn set_parallel(&mut self, on: bool) {
        if on {
            let n = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1);
            self.set_parallel_threads(n.max(2));
        } else {
            self.set_parallel_threads(0);
        }
    }

    /// Current parallel thread count; 0 = off.
    pub fn parallel_threads(&self) -> usize {
        self.parallel_threads
    }

    /// Granularity gate for parallel execution: ticks with fewer
    /// than `n` `#[once]` actions stay serial even when the mode
    /// is on (default 32), so small models pay no synchronization.
    /// Set to 1 to force parallel batches on a small model (tests).
    pub fn set_parallel_min_actions(&mut self, n: usize) {
        self.parallel_min_actions = n;
    }

    pub fn cycle(&self) -> u64 {
        self.cycle
    }

    pub fn schedule_listing(&self) -> String {
        match &self.schedule {
            None => "<not elaborated>".to_string(),
            Some(_) => self
                .node_names
                .iter()
                .enumerate()
                .map(|(i, n)| format!("{}. {}", i + 1, n))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    /// Packed-layout facts for every synth/blackbox component
    /// (P0 layout API for the P1 emitter; generic-payload fields
    /// whose layout is unresolved at registration carry `None` —
    /// the driver layout pass resolves those from types).
    pub fn sv_layouts(&self) -> Vec<ComponentLayout> {
        self.reg
            .comps
            .iter()
            .filter(|c| c.synth.is_marked())
            .map(|c| ComponentLayout {
                component: c.name.clone(),
                class: c.synth,
                fields: c
                    .fields
                    .iter()
                    .map(|f| FieldLayout {
                        name: f.name.clone(),
                        class: f.class,
                        layout: f.layout.clone(),
                    })
                    .collect(),
            })
            .collect()
    }

    /// Mandatory div/mod cost report (D4) over synth components'
    /// actions and callee methods, macro-collected at registration.
    /// Operand widths are filled by the driver census; divisor
    /// constness here is syntactic.
    pub fn sv_cost_report(&self) -> CostReport {
        let mut sites = Vec::new();
        for a in &self.reg.actions {
            if self.reg.comps[a.comp].synth == SynthClass::Synth {
                sites.extend(a.divmod.iter().cloned());
            }
        }
        for m in &self.reg.methods {
            if self.reg.comps[m.comp].synth == SynthClass::Synth {
                sites.extend(m.divmod.iter().cloned());
            }
        }
        CostReport { sites }
    }

    /// Rendered SV P0 report (layout + cost + subset notes), built
    /// at elaboration. `Some` iff the design contains a
    /// synth/blackbox component — the report is mandatory when
    /// synth is present (D4), so its absence means no synth, never
    /// an unasked question.
    pub fn sv_report(&self) -> Option<&str> {
        self.sv_report.as_deref()
    }

    fn build_sv_report(&self) -> Option<String> {
        if !self.reg.comps.iter().any(|c| c.synth.is_marked()) {
            return None;
        }
        let mut out = String::from("ratchet SV P0 report (subset + layout, no emitter)\n");
        for layout in self.sv_layouts() {
            out.push_str(&layout.to_string());
        }
        out.push_str(&self.sv_cost_report().to_string());
        for a in &self.reg.actions {
            if self.reg.comps[a.comp].synth == SynthClass::Synth {
                for note in &a.sv_notes {
                    out.push_str(&format!("note: {}.{}: {note}\n", self.comp_name(a.comp), a.name));
                }
            }
        }
        for m in &self.reg.methods {
            if self.reg.comps[m.comp].synth == SynthClass::Synth {
                for note in &m.sv_notes {
                    out.push_str(&format!("note: {}.{}: {note}\n", self.comp_name(m.comp), m.name));
                }
            }
        }
        Some(out)
    }

    fn comp_name(&self, comp: usize) -> &str {
        &self.reg.comps[comp].name
    }

    fn action_display(&self, action_idx: usize) -> String {
        let a = &self.reg.actions[action_idx];
        format!("{}.{}", self.comp_name(a.comp), a.name)
    }

    pub fn elaborate(&mut self) -> Result<(), ElabError> {
        if self.trace.is_some() {
            return err(
                "elaborate() while an FST trace is active; trace_finish() first".to_string(),
            );
        }
        // ---- registration identity ----
        // A component absent from this Sim must be an elaboration
        // error, never a silent absence from tick: embedded-by-value
        // subcomponents, handle fields pointing at another Sim, and
        // bindings whose target was registered in another Sim.
        for (ci, comp) in self.reg.comps.iter().enumerate() {
            for f in &comp.fields {
                for e in &f.embedded {
                    match e {
                        EmbeddedRef::Component(ty) => {
                            return err(format!(
                                "{}.{} embeds component `{ty}` by value: registration is \
                                 explicit, so the embedded instance would never tick; \
                                 add it with sim.add(...) and reach it through interfaces",
                                comp.name, f.name
                            ));
                        }
                        EmbeddedRef::Handle { sim, comp: hc } => {
                            if *sim != self.id || *hc >= self.reg.comps.len() {
                                return err(format!(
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
        for cf in &self.reg.caller_fields {
            if let Some(t) = cf.state.target() {
                if t.sim != self.id {
                    return err(format!(
                        "#[caller] field {}.{} is bound to method `{}` on a component \
                         registered in a different Sim (not registered in this Sim); \
                         add the target component to this Sim and bind to its handle",
                        self.comp_name(cf.comp),
                        cf.name,
                        t.method
                    ));
                }
                if t.comp >= self.reg.comps.len() {
                    return err(format!(
                        "#[caller] field {}.{} is bound to method `{}` on unregistered \
                         component id {}",
                        self.comp_name(cf.comp),
                        cf.name,
                        t.method,
                        t.comp
                    ));
                }
            }
        }
        self.check_bound_callers()?;
        self.bound_gen_checked = bound_caller_generation();

        // ---- synth closure (D1) ----
        // A synth component's handle-held children must themselves
        // be synth or blackbox; a non-synth child is an elaboration
        // error naming the path. Caller interfaces bound to
        // non-synth components are external interfaces, not
        // children, and do not break closure (a synth stage may
        // retire into a testbench sink). Blackbox children are
        // leaves: their own children are external SV's business.
        {
            let child_of_synth: HashSet<usize> = self
                .reg
                .comps
                .iter()
                .filter(|c| c.synth == SynthClass::Synth)
                .flat_map(|c| c.fields.iter())
                .flat_map(|f| f.embedded.iter())
                .filter_map(|e| match e {
                    EmbeddedRef::Handle { comp, .. } => Some(*comp),
                    EmbeddedRef::Component(_) => None,
                })
                .collect();
            fn walk(
                sim: &Sim,
                comp: usize,
                path: &str,
                visited: &mut HashSet<usize>,
            ) -> Result<(), ElabError> {
                if !visited.insert(comp) {
                    return Ok(());
                }
                for f in &sim.reg.comps[comp].fields {
                    for e in &f.embedded {
                        if let EmbeddedRef::Handle { comp: child, .. } = e {
                            let child_rec = &sim.reg.comps[*child];
                            let child_path =
                                format!("{path}.{} -> {}", f.name, child_rec.name);
                            match child_rec.synth {
                                SynthClass::Synth => {
                                    walk(sim, *child, &child_path, visited)?
                                }
                                SynthClass::Blackbox => {}
                                SynthClass::None => {
                                    return err(format!(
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
            for (ci, comp) in self.reg.comps.iter().enumerate() {
                if comp.synth == SynthClass::Synth && !child_of_synth.contains(&ci) {
                    walk(self, ci, &comp.name.clone(), &mut visited)?;
                }
            }
            // Synth components reachable only through a handle cycle
            // have no root above; check them too.
            for (ci, comp) in self.reg.comps.iter().enumerate() {
                if comp.synth == SynthClass::Synth && !visited.contains(&ci) {
                    walk(self, ci, &comp.name.clone(), &mut visited)?;
                }
            }
        }
        self.sv_report = self.build_sv_report();

        let reg = &self.reg;

        // ---- bindings ----
        // (comp, field, elem) -> target ; also collect declared summaries.
        let mut bindings: HashMap<(usize, String, Option<usize>), Target> = HashMap::new();
        let mut declared_map: HashMap<(usize, String, Option<usize>), DeclaredSummary> =
            HashMap::new();
        let mut contract_map: HashMap<(usize, String, Option<usize>), ContractInfo> =
            HashMap::new();
        for cf in &reg.caller_fields {
            match cf.state.target() {
                Some(t) => {
                    bindings.insert((cf.comp, cf.name.clone(), cf.elem), t);
                    if let Some(d) = cf.state.declared() {
                        declared_map.insert((cf.comp, cf.name.clone(), cf.elem), d);
                    }
                    if let Some(c) = cf.state.contract() {
                        contract_map.insert((cf.comp, cf.name.clone(), cf.elem), c);
                    }
                }
                None => {
                    return err(format!(
                        "unbound #[caller] field {}.{}{}: every caller interface must be bound before elaboration",
                        self.comp_name(cf.comp),
                        cf.name,
                        cf.elem.map(|i| format!("[{i}]")).unwrap_or_default()
                    ));
                }
            }
        }
        self.binding_snapshot = reg
            .caller_fields
            .iter()
            .map(|cf| (cf.comp, cf.name.clone(), cf.elem, cf.state.target()))
            .collect();

        // ---- method instances ----
        let method_def = |t: &Target| -> Result<usize, ElabError> {
            reg.methods
                .iter()
                .position(|m| m.comp == t.comp && m.name == t.method)
                .ok_or_else(|| {
                    ElabError(format!(
                        "bound target {}.{} is not a #[callee] method of that component",
                        self.comp_name(t.comp),
                        t.method
                    ))
                })
        };
        let mut inst_targets: Vec<Target> = Vec::new();
        for t in bindings.values().chain(self.externals.iter()) {
            if !inst_targets.contains(t) {
                inst_targets.push(t.clone());
            }
        }
        // Unbound non-family methods still count for phase/unique-consumer.
        for m in &reg.methods {
            if !m.family {
                let t = Target { sim: self.id, comp: m.comp, method: m.name.clone(), index: None };
                if !inst_targets.contains(&t) {
                    inst_targets.push(t);
                }
            }
        }
        let mut insts: Vec<MethodInst> = Vec::new();
        for t in &inst_targets {
            let def = &reg.methods[method_def(t)?];
            if def.family && t.index.is_none() {
                return err(format!(
                    "indexed callee family {}.{} bound without a bind-time index",
                    self.comp_name(t.comp),
                    t.method
                ));
            }
            if !def.family && t.index.is_some() {
                return err(format!(
                    "{}.{} is not an indexed family but was bound with an index",
                    self.comp_name(t.comp),
                    t.method
                ));
            }
            let display = match t.index {
                Some(i) => format!("{}.{}[{}]", self.comp_name(t.comp), t.method, i),
                None => format!("{}.{}", self.comp_name(t.comp), t.method),
            };
            let rsum = resolve(reg, t.comp, &def.summary, t.index, &display)?;
            phase_check(reg, Phase::Callee, &def.summary, &rsum, &display)?;
            let guard_rsum = resolve(reg, t.comp, &def.guard, t.index, &display)?;
            if let Some(k) = guard_rsum.peeks.first() {
                return err(format!(
                    "{display}: explicit guard may test pending validity/consumed and batch occupancy (len()/is_empty()/is_full()) but never payload values or batch entries (§3); guard peeks {}",
                    k.display(reg)
                ));
            }
            if !def.guard.calls.is_empty() {
                return err(format!(
                    "{display}: explicit guard must be a pure test over #[state], pending validity/consumed, and batch occupancy (§3); guards make no interface calls, not even rdy() through a #[caller] field"
                ));
            }
            if !guard_rsum.set_writes.is_empty()
                || !guard_rsum.consume_writes.is_empty()
                || !guard_rsum.payload_writes.is_empty()
                || !guard_rsum.next_writes.is_empty()
                || !guard_rsum.helper_mut.is_empty()
            {
                return err(format!(
                    "{display}: explicit guard must be a pure test over #[state], pending validity/consumed, and batch occupancy (§3)"
                ));
            }
            insts.push(MethodInst {
                target: t.clone(),
                rsum,
                guard_rsum,
                vis: def.vis,
                display,
            });
        }
        let inst_of = |t: &Target| -> &MethodInst {
            insts.iter().find(|i| &i.target == t).expect("instance exists")
        };

        // ---- declared ⊇ derived (§3) ----
        for (key, declared) in &declared_map {
            let t = &bindings[key];
            let inst = inst_of(t);
            let check = |what: &str,
                         derived: &[SlotKey],
                         declared: &[String]|
             -> Result<(), ElabError> {
                for k in derived {
                    if !declared.contains(&k.field) {
                        return err(format!(
                            "bind check failed: declared interface summary for {} does not cover derived {what} of field `{}` (declared must be a superset of derived, §3)",
                            inst.display, k.field
                        ));
                    }
                }
                Ok(())
            };
            check("set-write", &inst.rsum.set_writes, &declared.set_writes)?;
            check("consume-write", &inst.rsum.consume_writes, &declared.consume_writes)?;
            check("payload-write", &inst.rsum.payload_writes, &declared.payload_writes)?;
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
            let def = &reg.methods[method_def(t)?];
            if def.name != contract.method {
                return err(format!(
                    "bind: contract caller {}.{} for {}.{} bound to method `{}` (contract method name must match) (§3 API/impl)",
                    self.comp_name(key.0), key.1, contract.interface, contract.method, def.name
                ));
            }
            let display = format!("{}.{}", self.comp_name(t.comp), def.name);
            if let Err(e) = check_contract(contract, &display, &def.summary, def.vis) {
                return err(e);
            }
        }
        for (ci, comp) in reg.comps.iter().enumerate() {
            for contract in &comp.interfaces {
                let Some(def) = reg
                    .methods
                    .iter()
                    .find(|m| m.comp == ci && m.name == contract.method)
                else {
                    return err(format!(
                        "implements: {}.{} declares interface {} but has no #[callee] method `{}` (§3 API/impl)",
                        comp.name, contract.method, contract.interface, contract.method
                    ));
                };
                let display = format!("{}.{}", comp.name, def.name);
                if let Err(e) = check_contract(contract, &display, &def.summary, def.vis) {
                    return err(e);
                }
            }
        }

        for state in &self.external_states {
            if let (Some(t), Some(declared)) = (state.target(), state.declared()) {
                let inst = inst_of(&t);
                for k in &inst.rsum.set_writes {
                    if !declared.set_writes.contains(&k.field) {
                        return err(format!(
                            "bind check failed: declared interface summary for {} does not cover derived set-write of field `{}` (declared must be a superset of derived, §3)",
                            inst.display, k.field
                        ));
                    }
                }
                for k in &inst.rsum.consume_writes {
                    if !declared.consume_writes.contains(&k.field) {
                        return err(format!(
                            "bind check failed: declared interface summary for {} does not cover derived consume-write of field `{}` (declared must be a superset of derived, §3)",
                            inst.display, k.field
                        ));
                    }
                }
                for k in &inst.rsum.payload_writes {
                    if !declared.payload_writes.contains(&k.field) {
                        return err(format!(
                            "bind check failed: declared interface summary for {} does not cover derived payload-write of field `{}` (declared must be a superset of derived, §3)",
                            inst.display, k.field
                        ));
                    }
                }
            }
        }

        // ---- resolve actions; unique call site ----
        // calling action identity: Some(action_idx) or None = testbench.
        let mut calling: HashMap<Target, Vec<Option<usize>>> = HashMap::new();
        for t in &self.externals {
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
        for (ai, a) in reg.actions.iter().enumerate() {
            let display = self.action_display(ai);
            let own = resolve(reg, a.comp, &a.summary, None, &display)?;
            let phase = match a.kind {
                ActionKind::Once => Phase::Once,
                ActionKind::Commit => Phase::Commit,
            };
            phase_check(reg, phase, &a.summary, &own, &display)?;
            let mut merged = own.clone();
            let mut touch: Vec<usize> = vec![a.comp];
            if a.kind == ActionKind::Once {
                for site in &a.summary.calls {
                    // Resolve call-site targets through bindings.
                    let field_info = reg.comps[a.comp]
                        .fields
                        .iter()
                        .find(|f| f.name == site.caller_field)
                        .ok_or_else(|| {
                            ElabError(format!(
                                "{display}: call through unknown field `{}`",
                                site.caller_field
                            ))
                        })?;
                    if field_info.class != FieldClass::Caller {
                        return err(format!(
                            "{display}: call/try_call/rdy through {} field `{}` (only #[caller] fields are interfaces)",
                            field_info.class.name(),
                            site.caller_field
                        ));
                    }
                    let targets: Vec<Target> = match site.elem {
                        Elem::Index(i) => {
                            vec![bindings
                                .get(&(a.comp, site.caller_field.clone(), Some(i)))
                                .cloned()
                                .ok_or_else(|| {
                                    ElabError(format!(
                                        "{display}: unbound caller element {}.{}[{}]",
                                        self.comp_name(a.comp),
                                        site.caller_field,
                                        i
                                    ))
                                })?]
                        }
                        _ => {
                            if field_info.shape.is_single() {
                                vec![bindings
                                    .get(&(a.comp, site.caller_field.clone(), None))
                                    .cloned()
                                    .ok_or_else(|| {
                                        ElabError(format!(
                                            "{display}: unbound #[caller] field {}.{}",
                                            self.comp_name(a.comp),
                                            site.caller_field
                                        ))
                                    })?]
                            } else {
                                (0..field_info.shape.len())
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
                        if !touch.contains(&t.comp) {
                            touch.push(t.comp);
                        }
                        let inst = inst_of(&t);
                        merged.extend(&inst.rdy_reads(reg));
                        if site.form != CallForm::Rdy {
                            merged.extend(&inst.rsum);
                            let entry = calling.entry(t.clone()).or_default();
                            if !entry.contains(&Some(ai)) {
                                entry.push(Some(ai));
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
                        Some(ai) => self.action_display(*ai),
                        None => "testbench".to_string(),
                    })
                    .collect();
                return err(format!(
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
            target: Option<Target>,
        }
        let mut consumers: Vec<ConsumerEntry> = Vec::new();
        for (ai, a) in reg.actions.iter().enumerate() {
            for s in &own_rsum[ai].consume_writes {
                consumers.push(ConsumerEntry {
                    display: self.action_display(ai),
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
                    return err(format!(
                        "unique consumer violated (§1): slot {} is consumed by both {} and {}; at most one consume (or batch drain/clear) action per slot/batch per component — everyone else reads with peek()/as_slice()",
                        x.slot.display(reg),
                        x.display,
                        y.display
                    ));
                }
            }
        }

        // ---- single #[next] writer / take (§1, §5) ----
        let mut next_writers: HashMap<SlotKey, Vec<usize>> = HashMap::new();
        let mut next_takes: HashMap<SlotKey, Vec<usize>> = HashMap::new();
        for (ai, a) in reg.actions.iter().enumerate() {
            if a.kind != ActionKind::Once {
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
                let names: Vec<String> =
                    writers.iter().map(|ai| self.action_display(*ai)).collect();
                return err(format!(
                    "single-writer #[next] violated (§1): {} is written by {} #[once] blocks ({}); write the override as if/else inside one writer block",
                    k.display(reg),
                    writers.len(),
                    names.join(", ")
                ));
            }
        }
        for (k, takes) in &next_takes {
            if takes.len() > 1 {
                let names: Vec<String> =
                    takes.iter().map(|ai| self.action_display(*ai)).collect();
                return err(format!(
                    "at most one take() per #[next] field per cycle (§5): {} is taken by {}",
                    k.display(reg),
                    names.join(", ")
                ));
            }
        }

        // ---- commit discipline (§6) ----
        for comp in 0..reg.comps.len() {
            let commits: Vec<usize> = reg
                .actions
                .iter()
                .enumerate()
                .filter(|(_, a)| a.comp == comp && a.kind == ActionKind::Commit)
                .map(|(i, _)| i)
                .collect();
            for &x in &commits {
                for &y in &commits {
                    if x == y {
                        continue;
                    }
                    for (_, f) in &own_rsum[x].state_writes {
                        if own_rsum[y].state_writes.iter().any(|(_, g)| g == f) {
                            return err(format!(
                                "commit discipline violated (§6): #[state] field {}.{} is written by both {} and {}; commit blocks write disjoint state",
                                self.comp_name(comp),
                                f,
                                self.action_display(x),
                                self.action_display(y)
                            ));
                        }
                        if own_rsum[y].state_reads.iter().any(|(_, g)| g == f) {
                            return err(format!(
                                "commit discipline violated (§6): {} reads #[state] field {}.{} written by {}; declaration order must not decide old-vs-new",
                                self.action_display(y),
                                self.comp_name(comp),
                                f,
                                self.action_display(x)
                            ));
                        }
                    }
                }
            }
        }

        // ---- vis resolution (§1, §3) ----
        let mut slot_vis: HashMap<(usize, String), Vis> = HashMap::new();
        for (ci, comp) in reg.comps.iter().enumerate() {
            for f in &comp.fields {
                if let Some(v) = f.vis {
                    slot_vis.insert((ci, f.name.clone()), v);
                }
            }
        }
        for inst in &insts {
            if let Some(v) = inst.vis {
                for s in &inst.rsum.set_writes {
                    match slot_vis.get(&(s.comp, s.field.clone())) {
                        Some(existing) if *existing != v => {
                            return err(format!(
                                "conflicting vis classes for slot {}: {} vs {} (declared on field / setting method {})",
                                s.display(reg),
                                existing.name(),
                                v.name(),
                                inst.display
                            ));
                        }
                        _ => {
                            slot_vis.insert((s.comp, s.field.clone()), v);
                        }
                    }
                }
            }
        }

        // ---- schedule graph (§5) ----
        let once_actions: Vec<usize> = reg
            .actions
            .iter()
            .enumerate()
            .filter(|(_, a)| a.kind == ActionKind::Once)
            .map(|(i, _)| i)
            .collect();
        // One pseudo-action per external interface (§9): a hierarchy
        // driven at both ends (send in + deq out) no longer cycles the
        // DAG through a single union testbench node.
        let n_nodes = once_actions.len() + self.externals.len();
        let external_node_of = |t: &Target| -> Option<usize> {
            self.externals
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
            .map(|ai| self.action_display(*ai))
            .collect();
        for t in &self.externals {
            let inst = inst_of(t);
            let mut r = RSum::default();
            r.extend(&inst.rsum);
            r.extend(&inst.rdy_reads(reg));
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
                        match vis {
                            Vis::Bypass => add_edge(&mut edges, s_node, o_node),
                            Vis::Pipe => add_edge(&mut edges, o_node, s_node),
                        }
                    }
                }
            }
        }

        // Witness assertions.
        let resolve_witness = |comp: usize, name: &str| -> Result<usize, ElabError> {
            for (ai, a) in reg.actions.iter().enumerate() {
                if a.comp == comp && a.name == name && a.kind == ActionKind::Once {
                    return Ok(node_of_action[&ai]);
                }
            }
            // M(x): x's unique calling action.
            let targets: Vec<&Target> = inst_targets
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
                return err(format!(
                    "order witness: method {}.{} has no calling action to sequence",
                    self.comp_name(comp),
                    name
                ));
            }
            err(format!(
                "order witness: no #[once] block or uniquely-called #[callee] method named `{}` in {}",
                name,
                self.comp_name(comp)
            ))
        };
        for (ac, an, bc, bn) in &self.witnesses {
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
                        let names: Vec<String> =
                            cyc.iter().map(|n| node_display[*n].clone()).collect();
                        return err(format!(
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
                            && observable(
                                *opa,
                                *opb,
                                field_is_batch(reg, ka.comp, &ka.field),
                            )
                        {
                            return err(format!(
                                "ambiguous ordering (§5): slot {} — {} performs {} and {} performs {}, and nothing sequences them (no vis class on the slot/setting method, no derived edge, no order witness). Declare vis = bypass|pipe or add an order witness; ambiguity is rejected, not scheduled",
                                ka.display(reg),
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
                if field_is_batch(reg, *comp, field) {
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
                                let ov = entries
                                    .iter()
                                    .filter(|(n, _)| *n == a)
                                    .any(|(_, ka)| {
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
                        Some(c) => {
                            (c == s1 || reach[s1][c]) && (c == s2 || reach[c][s2]) && c != s1
                        }
                        None => false,
                    };
                    if !ok {
                        return err(format!(
                            "ambiguous slot lifecycle (§5): slot {}.{} is set by both {} and {} with no consume sequenced between them; the lifecycle machine has no set->set path",
                            self.comp_name(*comp),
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
            let mut rng_state = self.seed.unwrap_or(0).wrapping_add(0x9E3779B97F4A7C15);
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
                let pick = if self.seed.is_some() {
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

        self.node_names = order.iter().map(|n| node_display[*n].clone()).collect();

        // Parallel plan (TODO 3): longest-path DAG levels; within
        // a level, schedule order, interval batches with pairwise
        // disjoint touch sets; externals are serial steps. Same
        // level => incomparable in the DAG => effects commute by
        // ambiguity rejection (§5); disjoint touch sets => no two
        // concurrent actions borrow the same component.
        {
            let mut depth = vec![0usize; n_nodes];
            for &n in &order {
                for &m in &adj[n] {
                    depth[m] = depth[m].max(depth[n] + 1);
                }
            }
            let max_depth = depth.iter().max().copied().unwrap_or(0);
            let mut plan: Vec<PlanStep> = Vec::new();
            for d in 0..=max_depth {
                let mut batch: Vec<usize> = Vec::new();
                let mut batch_touch: Vec<usize> = Vec::new();
                for &n in &order {
                    if depth[n] != d {
                        continue;
                    }
                    if n >= once_actions.len() {
                        if !batch.is_empty() {
                            plan.push(PlanStep::Batch(std::mem::take(&mut batch)));
                            batch_touch.clear();
                        }
                        plan.push(PlanStep::External(n - once_actions.len()));
                        continue;
                    }
                    let ai = once_actions[n];
                    let touch = &action_touch[ai];
                    if touch.iter().any(|c| batch_touch.contains(c)) {
                        plan.push(PlanStep::Batch(std::mem::take(&mut batch)));
                        batch_touch.clear();
                    }
                    batch_touch.extend(touch.iter().copied());
                    batch.push(ai);
                }
                if !batch.is_empty() {
                    plan.push(PlanStep::Batch(batch));
                }
            }
            self.parallel_plan = Some(Rc::new(plan));
        }

        self.schedule = Some(
            order
                .iter()
                .map(|n| {
                    if *n >= once_actions.len() {
                        SchedNode::External(n - once_actions.len())
                    } else {
                        SchedNode::Action(once_actions[*n])
                    }
                })
                .collect(),
        );
        Ok(())
    }

    /// Every live bound caller targeting this `Sim` must be a
    /// registered `#[caller]` field or a declared external.
    /// Anything else is a caller whose owning component was
    /// constructed and bound but never `Sim::add`-ed (or a plain
    /// `Caller` field): the owner would be silently absent from
    /// tick.
    fn check_bound_callers(&self) -> Result<(), ElabError> {
        let mut known: HashSet<usize> = HashSet::new();
        for cf in &self.reg.caller_fields {
            known.insert(cf.state.cell_id());
        }
        for st in &self.external_states {
            known.insert(st.cell_id());
        }
        let mut failure: Option<String> = None;
        BOUND_CALLERS.with(|reg| {
            let mut reg = reg.borrow_mut();
            reg.1.retain(|w| w.upgrade().is_some());
            for w in &reg.1 {
                let Some(cell) = w.upgrade() else { continue };
                let Some(t) = cell.target() else { continue };
                if t.sim != self.id || known.contains(&cell.cell_id()) {
                    continue;
                }
                let target_name = if t.comp < self.reg.comps.len() {
                    format!("{}.{}", self.comp_name(t.comp), t.method)
                } else {
                    format!("component#{}.{}", t.comp, t.method)
                };
                failure = Some(format!(
                    "a bound Caller interface to {target_name} is not a #[caller] field \
                     of any component registered in this Sim and was not declared \
                     external: its owning component was constructed and bound but \
                     never added with sim.add(...), so it would be silently absent \
                     from tick (or the Caller is a plain field, not #[caller])"
                ));
                break;
            }
        });
        match failure {
            Some(m) => err(m),
            None => Ok(()),
        }
    }

    fn check_bindings_unchanged(&mut self) {
        for (i, cf) in self.reg.caller_fields.iter().enumerate() {
            let (_, _, _, snap) = &self.binding_snapshot[i];
            if &cf.state.target() != snap {
                panic!(
                    "CL hard error: caller field {}.{} was rebound after elaborate(); re-elaborate",
                    self.comp_name(cf.comp),
                    cf.name
                );
            }
        }
        if bound_caller_generation() != self.bound_gen_checked {
            // A bind happened after elaboration: re-verify that no
            // bound caller belongs to an unregistered component.
            if let Err(e) = self.check_bound_callers() {
                panic!("CL hard error: {e}");
            }
            self.bound_gen_checked = bound_caller_generation();
        }
    }

    /// One tick (§6): COMMIT (auto-commit, commit blocks, clear consumed
    /// slots + next valid bits), then ONCE in derived schedule order.
    pub fn tick(&mut self) {
        self.tick_inner(TickClosure::None);
    }

    /// One tick with a single testbench closure (§9). The closure is
    /// one contiguous block and runs at the first external interface's
    /// pseudo-action position in the schedule; calls through other
    /// interfaces inside it therefore execute at that position, not at
    /// their own. When a tick drives several interfaces whose relative
    /// order against internal actions matters (e.g. send into a stage
    /// and deq from a downstream queue in the same cycle), use
    /// `tick_parts` so each interface's calls run at its own position.
    pub fn tick_with(&mut self, mut f: impl FnMut()) {
        self.tick_inner(TickClosure::Single(&mut f));
    }

    /// One tick with per-interface testbench closures (§9): each part
    /// runs contiguously at its interface's pseudo-action position in
    /// the derived schedule, ordered against internal actions only by
    /// DAG edges. Interfaces with no part make no call this tick. The
    /// testbench remains one calling action for unique-call-site (§3)
    /// regardless of how many parts a tick supplies.
    pub fn tick_parts<'a>(&mut self, parts: &'a mut [(ExternalId, &'a mut dyn FnMut())]) {
        self.tick_inner(TickClosure::Parts(parts));
    }

    /// Run one parallel batch (TODO 3). A singleton batch runs
    /// inline on the caller (no synchronization, panic propagates
    /// exactly as serial). Larger batches go to the pool, spawned
    /// lazily here so toggling the mode on costs nothing until a
    /// batch actually parallelizes.
    fn run_batch(&mut self, actions: &[usize]) {
        if actions.len() == 1 {
            (self.reg.actions[actions[0]].exec)();
            return;
        }
        if self.pool.is_none() {
            self.pool = Some(Pool::new(self.parallel_threads));
        }
        let execs: Vec<ExecPtr> = actions
            .iter()
            .map(|ai| ExecPtr(&self.reg.actions[*ai].exec))
            .collect();
        self.pool.as_ref().expect("pool just ensured").run_batch(execs);
    }

    fn tick_inner(&mut self, mut closure: TickClosure<'_>) {
        let _ticking = TickingGuard::new(&self.ticking);
        let schedule = self
            .schedule
            .clone()
            .expect("Sim::tick before elaborate()");
        if closure.is_present() && self.externals.is_empty() {
            panic!(
                "CL hard error: testbench closure but no external interface declared; \
                 call declare_external() for each testbench-called interface"
            );
        }
        if let TickClosure::Parts(parts) = &closure {
            let mut seen: Vec<usize> = Vec::new();
            for (id, _) in parts.iter() {
                assert!(
                    id.sim == self.id && id.idx < self.externals.len(),
                    "CL hard error: tick_parts ExternalId not from this Sim's declare_external"
                );
                assert!(
                    !seen.contains(&id.idx),
                    "CL hard error: tick_parts supplies two closures for one external interface; \
                     calls through one interface are contiguous in one part"
                );
                seen.push(id.idx);
            }
        }
        self.check_bindings_unchanged();
        self.cycle_cell.set(self.cycle);
        // COMMIT
        for comp in &self.reg.comps {
            (comp.auto_commit)();
        }
        for a in &self.reg.actions {
            if a.kind == ActionKind::Commit {
                (a.exec)();
            }
        }
        for comp in &self.reg.comps {
            (comp.clear)();
        }
        // Held probe forces (Q7), state/pending targets: applied
        // after COMMIT (auto-commit/commit blocks/clear) and
        // before ONCE, serially, so ONCE reads the forced value
        // and no schedule/RAW edge is created -- the force is a
        // testbench write at the tick boundary, outside the DAG
        // and every parallel touch set.
        self.apply_probe_forces(false);
        // ONCE. Parallel mode (TODO 3) runs the precomputed
        // level/batch plan when on and over the granularity gate;
        // otherwise the serial schedule loop below, unchanged.
        let once_count = schedule
            .iter()
            .filter(|n| matches!(n, SchedNode::Action(_)))
            .count();
        let use_parallel = self.parallel_threads > 1
            && once_count >= self.parallel_min_actions
            && self.parallel_plan.as_ref().is_some_and(|plan| {
                plan.iter()
                    .any(|step| matches!(step, PlanStep::Batch(b) if b.len() > 1))
            });
        let mut single_ran = false;
        if use_parallel {
            let plan = self.parallel_plan.clone().expect("plan checked above");
            for step in plan.iter() {
                match step {
                    PlanStep::Batch(actions) => self.run_batch(actions),
                    PlanStep::External(i) => {
                        run_external(&mut closure, *i, &mut single_ran)
                    }
                }
            }
        } else {
            for node in &schedule {
                match node {
                    SchedNode::Action(ai) => (self.reg.actions[*ai].exec)(),
                    SchedNode::External(i) => {
                        run_external(&mut closure, *i, &mut single_ran)
                    }
                }
            }
        }
        // Held probe forces (Q7), `#[next]` targets: applied at
        // end of ONCE, overriding the design's next write, so
        // the forced value is what auto-commits next tick.
        self.apply_probe_forces(true);
        // End-of-tick probe sampling (§1): computed exprs against
        // the settled component, enabled layers only. Probes are
        // sinks — no schedule edge, no touch-set entry.
        self.sample_probes();
        // End-of-tick trace sample (§9.1): after COMMIT + ONCE settle.
        let cycle = self.cycle;
        self.trace_sample(cycle);
        self.cycle += 1;
    }

    /// Reapply every held `rw` probe force at one tick-boundary
    /// point (Q7): `at_end=false` after COMMIT before ONCE
    /// (state/pending targets), `at_end=true` at end of ONCE
    /// (`#[next]` targets). Serial, outside the schedule DAG
    /// and parallel batches; a released probe's apply is a no-op.
    fn apply_probe_forces(&self, at_end: bool) {
        for rec in &self.reg.probes {
            if rec.apply_at_end == at_end && rec.layer_on.get() {
                if let Some(apply) = &rec.apply {
                    apply();
                }
            }
        }
    }

    /// Reset tick (§1, §6): generated reset runs instead of COMMIT/ONCE;
    /// reset consumes the cycle. Traced as that cycle with default
    /// values (payloads x) when tracing is on (§9.1).
    pub fn tick_reset(&mut self) {
        assert!(self.schedule.is_some(), "Sim::tick_reset before elaborate()");
        let _ticking = TickingGuard::new(&self.ticking);
        self.check_bindings_unchanged();
        self.cycle_cell.set(self.cycle);
        // Reset clears every held probe force (Q7): error
        // injection does not persist across reinitialization;
        // re-force after reset if wanted.
        for rec in &self.reg.probes {
            (rec.clear_force)();
        }
        for comp in &self.reg.comps {
            (comp.reset)();
        }
        self.sample_probes();
        let cycle = self.cycle;
        self.trace_sample(cycle);
        self.cycle += 1;
    }


    /// Shared naming/layout pass for FST tracing and the design
    /// snapshot (TODO 4): component scope paths (instance names,
    /// `_0`/`_1` dedup), field leaf definitions joined to field
    /// names, and bound-interface leaf definitions tagged by part,
    /// all in FST sample order. `trace_fst_filtered` and
    /// `design_snapshot` both consume this, so a design database
    /// built from the snapshot names signals exactly as the FST
    /// trace of the same `Sim` does.
    fn trace_layout(&self) -> TraceLayout {
        // Component scope paths: instance name (dots nest) or type
        // name; duplicate paths are disambiguated with _0/_1 suffixes.
        let base_paths: Vec<Vec<String>> = self
            .reg
            .comps
            .iter()
            .map(|c| {
                let name = c.instance_name.as_deref().unwrap_or(&c.name);
                name.split('.').map(|s| s.to_string()).collect::<Vec<_>>()
            })
            .collect();
        let mut path_counts: HashMap<Vec<String>, usize> = HashMap::new();
        for p in &base_paths {
            *path_counts.entry(p.clone()).or_default() += 1;
        }
        let mut seen: HashMap<Vec<String>, usize> = HashMap::new();
        let comp_paths: Vec<Vec<String>> = base_paths
            .iter()
            .map(|p| {
                if path_counts[p] > 1 {
                    let i = seen.entry(p.clone()).or_default();
                    let mut q = p.clone();
                    if let Some(last) = q.last_mut() {
                        *last = format!("{last}_{i}");
                    }
                    *i += 1;
                    q
                } else {
                    p.clone()
                }
            })
            .collect();
        // Scope-path -> component type annotation for the header.
        let mut scope_component: HashMap<Vec<String>, String> = HashMap::new();
        for (c, p) in self.reg.comps.iter().zip(&comp_paths) {
            scope_component.insert(p.clone(), c.name.clone());
        }

        // Signal definitions in sample order: fields, then interfaces.
        let mut defs: Vec<TraceSignalDef> = Vec::new();
        let mut field_samples: Vec<Rc<dyn Fn(&mut Vec<TraceLeaf>)>> = Vec::new();
        let mut field_defs: Vec<Vec<(String, FieldClass, Vec<TraceSignalDef>)>> =
            Vec::new();
        for (ci, comp) in self.reg.comps.iter().enumerate() {
            let mut comp_field_defs = Vec::new();
            for f in &comp.trace_fields {
                let mut p = comp_paths[ci].clone();
                let start = defs.len();
                (f.describe)(&mut p, &mut defs);
                comp_field_defs.push((
                    f.name.clone(),
                    f.class,
                    defs[start..].to_vec(),
                ));
                field_samples.push(f.sample.clone());
            }
            field_defs.push(comp_field_defs);
        }

        // Bound callee method instances: distinct targets reached
        // through registered caller fields or declared externals.
        let mut cells: Vec<Rc<dyn CallerState>> = Vec::new();
        let mut cell_ids: HashSet<usize> = HashSet::new();
        for cf in &self.reg.caller_fields {
            if cell_ids.insert(cf.state.cell_id()) {
                cells.push(cf.state.clone());
            }
        }
        for st in &self.external_states {
            if cell_ids.insert(st.cell_id()) {
                cells.push(st.clone());
            }
        }
        let mut targets: Vec<Target> = Vec::new();
        for cell in &cells {
            if let Some(t) = cell.target() {
                if !targets.contains(&t) {
                    targets.push(t);
                }
            }
        }
        targets.sort_by(|a, b| {
            (a.comp, &a.method, a.index).cmp(&(b.comp, &b.method, b.index))
        });

        let mut interfaces: Vec<IfaceLayout> = Vec::new();
        for t in &targets {
            let mut p = comp_paths[t.comp].clone();
            p.push(match t.index {
                Some(i) => format!("{}[{}]", t.method, i),
                None => t.method.clone(),
            });
            let mut signals: Vec<InterfaceSignal> = Vec::new();
            let mut rdy_def = TraceSignalDef::new(
                [p.clone(), vec!["rdy".to_string()]].concat(),
                1,
            );
            rdy_def.kind = TraceKind::Bit;
            signals.push(InterfaceSignal { part: InterfacePart::Rdy, def: rdy_def });
            let mut call_def = TraceSignalDef::new(
                [p.clone(), vec!["call".to_string()]].concat(),
                1,
            );
            call_def.kind = TraceKind::Bit;
            signals.push(InterfaceSignal { part: InterfacePart::Call, def: call_def });
            let cell = cells.iter().find(|c| c.target().as_ref() == Some(t));
            let (arg_widths, ret_widths) = match cell.and_then(|c| c.trace_describe()) {
                Some((arg_describe, ret_describe)) => {
                    let mut arg_defs = Vec::new();
                    let mut ap = p.clone();
                    arg_describe(&mut ap, &mut arg_defs);
                    let arg_widths: Vec<u32> =
                        arg_defs.iter().map(|d| d.width).collect();
                    signals.extend(arg_defs.into_iter().map(|def| InterfaceSignal {
                        part: InterfacePart::Arg,
                        def,
                    }));
                    let mut ret_defs = Vec::new();
                    let mut rp = p.clone();
                    ret_describe(&mut rp, &mut ret_defs);
                    let ret_widths: Vec<u32> =
                        ret_defs.iter().map(|d| d.width).collect();
                    signals.extend(ret_defs.into_iter().map(|def| InterfaceSignal {
                        part: InterfacePart::Ret,
                        def,
                    }));
                    (arg_widths, ret_widths)
                }
                None => (Vec::new(), Vec::new()),
            };
            defs.extend(signals.iter().map(|sig| sig.def.clone()));
            interfaces.push(IfaceLayout {
                target: t.clone(),
                signals,
                arg_widths,
                ret_widths,
            });
        }

        TraceLayout {
            comp_paths,
            scope_component,
            defs,
            field_defs,
            field_samples,
            cells,
            interfaces,
        }
    }

    /// Declared probe layers (§1, Q9 flat registry): every layer
    /// name declared by a `#[probe]` field in this design, sorted.
    pub fn layers(&self) -> Vec<String> {
        let mut out: Vec<String> = self.reg.probes.iter().map(|p| p.layer.clone()).collect();
        out.sort();
        out.dedup();
        out
    }

    /// Enable/disable end-of-tick sampling for one probe layer
    /// (§1). Layers are enabled by default; disabling stops the
    /// computed-expr evaluation cost and leaves handle values
    /// stale. An undeclared layer name is a named error listing
    /// the registry — a typo must not silently disable nothing.
    pub fn set_layer(&mut self, layer: &str, on: bool) {
        let known = self.layers();
        assert!(
            known.iter().any(|l| l == layer),
            "CL hard error: set_layer(\"{layer}\") names no declared probe layer; declared layers: [{}] (probe layers, spec §1 Q9)",
            known.join(", ")
        );
        if !on {
            // A held force must not go silently stale behind a
            // disabled layer (Q7): release first.
            let held: Vec<&str> = self
                .reg
                .probes
                .iter()
                .filter(|r| r.layer == layer && (r.is_forced)())
                .map(|r| r.name.as_str())
                .collect();
            assert!(
                held.is_empty(),
                "CL hard error: set_layer(\"{layer}\", false) with held probe force(s) [{}]: release them first (probe force/release, spec §1 Q7)",
                held.join(", ")
            );
        }
        self.layers.insert(layer.to_string(), on);
        for rec in &self.reg.probes {
            if rec.layer == layer {
                rec.layer_on.set(on);
            }
        }
    }

    /// Whether a probe layer's sampling is enabled (default true;
    /// undeclared layers report false).
    pub fn layer_enabled(&self, layer: &str) -> bool {
        self.reg.probes.iter().any(|p| p.layer == layer)
            && *self.layers.get(layer).unwrap_or(&true)
    }

    /// Typed handle to a declared probe by full dotted path
    /// `<component scope>.<probe field>` (§1). The scope is the
    /// FST/snapshot scope path (instance name, `_0` dedup). A
    /// missing path or a type mismatch is a named error listing
    /// the declared probes. Handles sample the last end-of-tick
    /// value; obtaining one never disturbs scheduling.
    pub fn probe<T: Copy + 'static>(&self, path: &str) -> ProbeHandle<T> {
        let layout = self.trace_layout();
        let mut declared: Vec<String> = Vec::new();
        for rec in &self.reg.probes {
            let full = format!("{}.{}", layout.comp_paths[rec.comp].join("."), rec.name);
            if full == path {
                let cell = rec
                    .cell
                    .clone()
                    .downcast::<Cell<Option<T>>>()
                    .unwrap_or_else(|_| {
                        panic!(
                            "CL hard error: probe `{path}` has type {}, not {} (probe layers, spec §1)",
                            rec.type_name,
                            std::any::type_name::<T>()
                        )
                    });
                let forced = rec
                    .forced_cell
                    .clone()
                    .downcast::<Cell<Option<T>>>()
                    .unwrap_or_else(|_| {
                        panic!(
                            "CL hard error: probe `{path}` has type {}, not {} (probe layers, spec §1)",
                            rec.type_name,
                            std::any::type_name::<T>()
                        )
                    });
                let target = rec.target.as_ref().map(|t| {
                    format!("{}.{}", layout.comp_paths[rec.comp].join("."), t)
                });
                return ProbeHandle::__cl_new(
                    full,
                    rec.layer.clone(),
                    cell,
                    forced,
                    target,
                    rec.apply.clone(),
                    rec.layer_on.clone(),
                    self.ticking.clone(),
                );
            }
            declared.push(full);
        }
        panic!(
            "CL hard error: no probe at `{path}`; declared probes: [{}] (probe layers, spec §1)",
            declared.join(", ")
        );
    }

    fn sample_probes(&self) {
        for rec in &self.reg.probes {
            if *self.layers.get(&rec.layer).unwrap_or(&true) {
                (rec.sample)();
            }
        }
    }

    /// Owned snapshot of the elaborated design (TODO 4): components
    /// with resolved scope paths and per-field trace leaves, actions
    /// and methods with derived summaries, caller wiring, externals,
    /// schedule order, and the full trace signal list — the input
    /// design-database emitters (e.g. `ratchet-kdb`) consume. Naming
    /// is the shared FST naming pass, so snapshot paths match an
    /// FST trace of this `Sim` exactly. Take after `elaborate()`;
    /// see [`crate::design`] for the contract.
    pub fn design_snapshot(&self) -> DesignSnapshot {
        let layout = self.trace_layout();
        let components = self
            .reg
            .comps
            .iter()
            .enumerate()
            .map(|(ci, comp)| ComponentSnapshot {
                id: ci,
                type_name: comp.name.clone(),
                synth: comp.synth,
                instance_name: comp.instance_name.clone(),
                scope_path: layout.comp_paths[ci].clone(),
                interfaces: comp.interfaces.clone(),
                fields: comp
                    .fields
                    .iter()
                    .map(|info| FieldSnapshot {
                        trace_defs: layout.field_defs[ci]
                            .iter()
                            .find(|(name, _, _)| name == &info.name)
                            .map(|(_, _, defs)| defs.clone())
                            .unwrap_or_default(),
                        info: info.clone(),
                    })
                    .collect(),
            })
            .collect();
        DesignSnapshot {
            components,
            actions: self
                .reg
                .actions
                .iter()
                .map(|a| ActionSnapshot {
                    comp: a.comp,
                    name: a.name.clone(),
                    kind: a.kind,
                    summary: a.summary.clone(),
                })
                .collect(),
            methods: self
                .reg
                .methods
                .iter()
                .map(|m| MethodSnapshot {
                    comp: m.comp,
                    name: m.name.clone(),
                    summary: m.summary.clone(),
                    guard: m.guard.clone(),
                    vis: m.vis,
                    family: m.family,
                })
                .collect(),
            caller_fields: self
                .reg
                .caller_fields
                .iter()
                .map(|cf| CallerFieldSnapshot {
                    comp: cf.comp,
                    name: cf.name.clone(),
                    elem: cf.elem,
                    target: cf.state.target(),
                    contract: cf.state.contract(),
                })
                .collect(),
            externals: self.externals.clone(),
            interfaces: layout
                .interfaces
                .iter()
                .map(|iface| InterfaceSnapshot {
                    target: iface.target.clone(),
                    signals: iface.signals.clone(),
                })
                .collect(),
            schedule: self
                .schedule
                .as_ref()
                .map(|nodes| {
                    nodes
                        .iter()
                        .map(|n| match n {
                            SchedNode::Action(ai) => ScheduleStep::Action(*ai),
                            SchedNode::External(i) => ScheduleStep::External(*i),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            trace_signals: layout.defs.clone(),
            probes: self
                .reg
                .probes
                .iter()
                .map(|rec| {
                    let mut path = layout.comp_paths[rec.comp].clone();
                    path.push(rec.name.clone());
                    let mut leaves = Vec::new();
                    (rec.describe)(&mut path.clone(), &mut leaves);
                    ProbeSnapshot {
                        comp: rec.comp,
                        name: rec.name.clone(),
                        path: path.join("."),
                        layer: rec.layer.clone(),
                        type_name: rec.type_name.clone(),
                        leaves,
                        target: rec.target.as_ref().map(|t| {
                            format!(
                                "{}.{}",
                                layout.comp_paths[rec.comp].join("."),
                                t
                            )
                        }),
                    }
                })
                .collect(),
            layers: self.layers(),
        }
    }

    // ---------- FST waveform tracing (§9.1) ----------

    /// Start dumping an FST waveform to `path`: every registered
    /// component, every field, and every bound callee interface
    /// (`rdy` / `call` strobe / argument / return), sampled once per
    /// tick at end of tick with timestamp = cycle (1 ns timescale).
    ///
    /// Call after `elaborate()` and before ticking (a following
    /// `tick_reset()` dumps as cycle 0 with default values). Tracing
    /// is off until this is called and costs nothing while off; the
    /// file is written incrementally and flushed periodically, and
    /// closed cleanly by [`Sim::trace_finish`] or on drop.
    pub fn trace_fst(&mut self, path: impl AsRef<Path>) -> std::io::Result<()> {
        self.trace_fst_filtered(path, &[])
    }

    /// [`Sim::trace_fst`] with an exclude filter: each pattern is a
    /// glob over the dotted signal path if it contains `*`
    /// (`"*.imem*"`), otherwise a scope/element prefix
    /// (`"fetch.imem"` excludes `fetch.imem[3].op`).
    pub fn trace_fst_filtered(
        &mut self,
        path: impl AsRef<Path>,
        exclude: &[&str],
    ) -> std::io::Result<()> {
        use fst_writer::{
            FstFileType, FstInfo, FstScopeType, FstSignalType, FstVarDirection, FstVarType,
        };
        let path = path.as_ref().to_path_buf();
        if self.trace.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "trace_fst: a trace is already active; trace_finish() first",
            ));
        }
        if self.schedule.is_none() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "trace_fst before elaborate(); elaborate first so bindings are known",
            ));
        }
        let patterns: Vec<String> = exclude.iter().map(|s| s.to_string()).collect();

        // Shared naming/layout pass (also feeds design_snapshot).
        let layout = self.trace_layout();
        let TraceLayout { scope_component, defs, field_samples, cells, interfaces: iface_layouts, .. } =
            layout;

        let gate: TraceGate = Rc::new(Cell::new(self.trace_gate));
        let mut interfaces: Vec<IfaceTrace> = Vec::new();
        let mut installed: Vec<Rc<dyn CallerState>> = Vec::new();
        for iface in &iface_layouts {
            let t = &iface.target;
            let cell = cells.iter().find(|c| c.target().as_ref() == Some(t));
            let capture: SharedCapture = Rc::new(RefCell::new(CallCapture {
                arg: iface.arg_widths.iter().map(|w| leaf_x(*w)).collect(),
                ret: iface.ret_widths.iter().map(|w| leaf_x(*w)).collect(),
                fired: false,
            }));
            for cell in cells.iter().filter(|c| c.target().as_ref() == Some(t)) {
                cell.install_trace(capture.clone(), gate.clone());
                installed.push(cell.clone());
            }
            interfaces.push(IfaceTrace {
                capture,
                rdy_fn: cell.and_then(|c| c.rdy_fn()),
                arg_widths: iface.arg_widths.clone(),
                ret_widths: iface.ret_widths.clone(),
            });
        }

        // Open the file and write the header: selected signals in
        // scope-sorted order so scopes nest properly.
        let date = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| format!("{}s since epoch", d.as_secs()))
            .unwrap_or_default();
        let info = FstInfo {
            start_time: self.cycle,
            timescale_exponent: -9, // 1 ns per cycle
            version: concat!("ratchet ", env!("CARGO_PKG_VERSION")).to_string(),
            date,
            file_type: FstFileType::Verilog,
        };
        let to_io = |e: fst_writer::FstWriteError| {
            std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
        };
        let mut header = fst_writer::open_fst(&path, &info).map_err(to_io)?;
        let mut selected: Vec<usize> = (0..defs.len())
            .filter(|&i| !trace_excluded(&patterns, &defs[i].dotted()))
            .collect();
        selected.sort_by(|&a, &b| defs[a].path.cmp(&defs[b].path));
        let mut ids: Vec<Option<fst_writer::FstSignalId>> = vec![None; defs.len()];
        let mut scope_stack: Vec<String> = Vec::new();
        for &i in &selected {
            let def = &defs[i];
            let (var_name, scope_path) = def.path.split_last().expect("signal path non-empty");
            let mut common = 0;
            while common < scope_stack.len()
                && common < scope_path.len()
                && scope_stack[common] == scope_path[common]
            {
                common += 1;
            }
            while scope_stack.len() > common {
                header.up_scope().map_err(to_io)?;
                scope_stack.pop();
            }
            while scope_stack.len() < scope_path.len() {
                let seg = scope_path[scope_stack.len()].clone();
                scope_stack.push(seg.clone());
                let component = scope_component
                    .get(&scope_stack)
                    .cloned()
                    .unwrap_or_default();
                let scope_type = if component.is_empty() {
                    FstScopeType::Struct
                } else {
                    FstScopeType::Module
                };
                header.scope(&seg, &component, scope_type).map_err(to_io)?;
            }
            let var_type = match def.kind {
                TraceKind::Bit => FstVarType::Bit,
                TraceKind::Signed => FstVarType::LongInt,
                TraceKind::Enum => FstVarType::Enum,
                TraceKind::Logic => FstVarType::Logic,
            };
            // WHAT/KDB waveform-name contract: the constructed name
            // is path + "[msb:lsb]" iff msb != lsb, so a width>1
            // leaf carries its range in the FST variable name
            // (Icarus convention); scalars stay bare.
            let fst_name = if def.width > 1 {
                format!("{var_name}[{}:0]", def.width - 1)
            } else {
                var_name.clone()
            };
            let id = header
                .var(
                    &fst_name,
                    FstSignalType::bit_vec(def.width),
                    var_type,
                    FstVarDirection::Implicit,
                    None,
                )
                .map_err(to_io)?;
            ids[i] = Some(id);
        }
        while !scope_stack.is_empty() {
            header.up_scope().map_err(to_io)?;
            scope_stack.pop();
        }
        let writer = header.finish().map_err(to_io)?;
        self.trace = Some(TraceState {
            writer,
            path,
            defs,
            ids,
            field_samples,
            interfaces,
            installed,
            gate,
            samples_since_flush: 0,
            error: None,
        });
        Ok(())
    }

    /// Gate trace sampling for a window mid-run: while off, ticks
    /// produce no samples (timestamps jump; signals hold their last
    /// dumped values across the gap in a viewer) and call strobes
    /// are not captured. May be called before `trace_fst` to start
    /// gated off.
    pub fn trace_enable(&mut self, on: bool) {
        self.trace_gate = on;
        if let Some(ts) = &self.trace {
            ts.gate.set(on);
        }
    }

    /// Number of signals in the active trace (after filtering), if
    /// a trace is active.
    pub fn trace_signal_count(&self) -> Option<usize> {
        self.trace
            .as_ref()
            .map(|ts| ts.ids.iter().filter(|i| i.is_some()).count())
    }

    /// Path of the active trace file, if any.
    pub fn trace_path(&self) -> Option<&Path> {
        self.trace.as_ref().map(|ts| ts.path.as_path())
    }

    /// Finish the active trace: flush and close the file cleanly,
    /// restore original call functions. Returns the first sampling
    /// or write error encountered, if any. Also runs on drop
    /// (best-effort, errors ignored there).
    pub fn trace_finish(&mut self) -> std::io::Result<()> {
        let Some(mut ts) = self.trace.take() else {
            return Ok(());
        };
        ts.gate.set(false);
        for cell in &ts.installed {
            cell.uninstall_trace();
        }
        let stored = ts.error.take();
        let finish_result = ts
            .writer
            .finish()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
            .and_then(|mut out| out.flush());
        match stored {
            Some(msg) => Err(std::io::Error::new(std::io::ErrorKind::Other, msg)),
            None => finish_result,
        }
    }

    /// End-of-tick sample. No-op when tracing is off or gated off
    /// (call strobes are still cleared so they cannot leak into a
    /// later enabled sample).
    fn trace_sample(&mut self, cycle: u64) {
        let Some(ts) = &mut self.trace else {
            return;
        };
        if ts.error.is_some() || !ts.gate.get() {
            for iface in &ts.interfaces {
                iface.capture.borrow_mut().fired = false;
            }
            return;
        }
        let mut leaves: Vec<TraceLeaf> = Vec::with_capacity(ts.defs.len());
        for sample in &ts.field_samples {
            sample(&mut leaves);
        }
        for iface in &ts.interfaces {
            // rdy sampled at end of tick (post-ONCE readiness). A
            // guard that faults here (e.g. poison state) dumps x
            // rather than disturbing the simulation.
            let rdy_leaf = match &iface.rdy_fn {
                Some(f) => {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f())) {
                        Ok(v) => leaf_bool(v),
                        Err(_) => leaf_x(1),
                    }
                }
                None => leaf_x(1),
            };
            leaves.push(rdy_leaf);
            let mut capture = iface.capture.borrow_mut();
            leaves.push(leaf_bool(capture.fired));
            capture.fired = false;
            for (i, w) in iface.arg_widths.iter().enumerate() {
                leaves.push(
                    capture
                        .arg
                        .get(i)
                        .filter(|l| l.len() == *w as usize)
                        .cloned()
                        .unwrap_or_else(|| leaf_x(*w)),
                );
            }
            for (i, w) in iface.ret_widths.iter().enumerate() {
                leaves.push(
                    capture
                        .ret
                        .get(i)
                        .filter(|l| l.len() == *w as usize)
                        .cloned()
                        .unwrap_or_else(|| leaf_x(*w)),
                );
            }
        }
        if leaves.len() != ts.defs.len() {
            ts.error = Some(format!(
                "trace: sampled {} leaves for {} signals (a frozen vec field changed length?)",
                leaves.len(),
                ts.defs.len()
            ));
            ts.gate.set(false);
            return;
        }
        let write_result = (|| -> Result<(), fst_writer::FstWriteError> {
            ts.writer.time_change(cycle)?;
            for (leaf, id) in leaves.iter().zip(ts.ids.iter()) {
                if let Some(id) = id {
                    ts.writer.signal_change(*id, leaf)?;
                }
            }
            Ok(())
        })();
        if let Err(e) = write_result {
            ts.error = Some(format!("trace: FST write failed at cycle {cycle}: {e}"));
            ts.gate.set(false);
            return;
        }
        ts.samples_since_flush += 1;
        // Incremental flush: bounded memory, and value-change
        // sections reach disk periodically (crash safety). Flush
        // only ever happens right before the next sample's
        // time_change, as fst-writer requires.
        if ts.samples_since_flush >= 1024 || ts.writer.size() > 8 * 1024 * 1024 {
            match ts.writer.flush() {
                Ok(()) => ts.samples_since_flush = 0,
                Err(e) => {
                    ts.error =
                        Some(format!("trace: FST flush failed at cycle {cycle}: {e}"));
                    ts.gate.set(false);
                }
            }
        }
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        let _ = self.trace_finish();
    }
}

impl Default for Sim {
    fn default() -> Self {
        Self::new()
    }
}
