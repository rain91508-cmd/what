//! Elaborator (§3–§5 checks + schedule construction) and tick simulator (§6).

use crate::design::{
    ActionSnapshot, CallerFieldSnapshot, ComponentSnapshot, DesignSnapshot, FieldSnapshot,
    InterfacePart, InterfaceSignal, InterfaceSnapshot, MethodSnapshot, ProbeSnapshot,
    ScheduleStep,
};
use crate::summary::{
    ActionKind, ActionRecord, CallForm, CallSite, CallerFieldRecord, CallerState,
    CompRecord, Elem, EmbeddedRef, FieldClass, FieldInfo, LatencyRecord, MethodRecord,
    Registrar, Shape,
    SlotRef, Summary, Vis,
};
use crate::trace::FieldTrace;
use crate::trace::{
    leaf_bool, leaf_x, trace_excluded, CallCapture, MethodTraceMeta, SharedCapture,
    TraceGate, TraceKind, TraceLeaf, TraceSignalDef,
};
use crate::sv::{ComponentLayout, CostReport, FieldLayout, SynthClass};
use crate::tap::{TapEvent, TapQueue, TapRecorder};
use crate::{Caller, ClActions, ClComponent, Const, ProbeHandle, TapReceiver, Target};
use crate::interface::ContractInfo;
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

/// Arena instance-storage entry behind a `CompHandle`
/// (batch 9d): raw prefix at fixed offsets (instance,
/// sim token, comp id, registration descriptor, epoch),
/// typed tail after. The entry value sits at
/// allocation+16 (RcInner counters; no RefCell
/// wrapper), so compiled borrow is
/// `load(load(handle) + 16)` for the instance pointer,
/// independent of the component's alignment.
#[repr(C)]
#[doc(hidden)]
pub struct CompEntry<T> {
    pub instance: u64,
    pub sim: u64,
    pub id: u64,
    pub descriptor: Cell<u64>,
    pub epoch: u64,
    pub rc: Rc<RefCell<T>>,
}

/// Handle to a registered component instance. Carries the identity
/// of the `Sim` that registered it: binding a caller to a handle
/// from another `Sim` is an elaboration error, not a silent
/// absence from tick. 16/8 `{entry, epoch}` (batch 9d),
/// the same handle shape as `Caller`.
#[repr(C)]
pub struct CompHandle<T> {
    entry: Rc<CompEntry<T>>,
    epoch: u64,
}

impl<T> Clone for CompHandle<T> {
    fn clone(&self) -> Self {
        CompHandle { entry: self.entry.clone(), epoch: self.epoch }
    }
}

impl<T> CompHandle<T> {
    pub fn id(&self) -> usize {
        self.entry.id as usize
    }
    #[doc(hidden)]
    pub fn __cl_sim_token(&self) -> u64 {
        self.entry.sim
    }
    #[doc(hidden)]
    pub fn __cl_raw_ptr(&self) -> *mut u8 {
        self.entry.instance as *mut u8
    }
    /// Stamp the table-driven registration descriptor
    /// address into the arena entry (stub add_named
    /// shim, batch 9c/9d).
    #[doc(hidden)]
    pub fn __cl_set_descriptor(&self, descriptor: u64) {
        self.entry.descriptor.set(descriptor);
    }
    #[doc(hidden)]
    pub fn __cl_descriptor(&self) -> u64 {
        self.entry.descriptor.get()
    }
    pub fn borrow(&self) -> Ref<'_, T> {
        self.entry.rc.borrow()
    }
    pub fn borrow_mut(&self) -> RefMut<'_, T> {
        self.entry.rc.borrow_mut()
    }
    #[doc(hidden)]
    pub fn rc(&self) -> Rc<RefCell<T>> {
        self.entry.rc.clone()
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

thread_local! {
    /// Raw latency ring states by (instance, method)
    /// (batch 11c): created at descriptor-only
    /// registration, looked up by raw bind_latency.
    static RAW_LATENCY_STATES: RefCell<std::collections::HashMap<(u64, String), u64>> =
        RefCell::new(std::collections::HashMap::new());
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

fn read_u64(addr: u64) -> u64 {
    // SAFETY: descriptor offsets into a live instance /
    // caller handle, per __cl_add_raw_named contract.
    unsafe { *(addr as *const u64) }
}

fn parse_field_class(s: &str) -> Result<FieldClass, String> {
    Ok(match s {
        "state" => FieldClass::State,
        "pending" => FieldClass::Pending,
        "next" => FieldClass::Next,
        "caller" => FieldClass::Caller,
        "plain" => FieldClass::Plain,
        "probe" => FieldClass::Probe,
        "ghost" => FieldClass::Ghost,
        "latency" => FieldClass::Latency,
        other => return Err(format!("unknown field class {other}")),
    })
}

fn parse_vis(v: Option<&str>) -> Result<Option<Vis>, String> {
    Ok(match v {
        None => None,
        Some("bypass") => Some(Vis::Bypass),
        Some("pipe") => Some(Vis::Pipe),
        Some(other) => return Err(format!("unknown vis {other}")),
    })
}

/// Decode descriptor summary refs (batch 9c encoding)
/// back into a `Summary` (batch 10d). `batch_check`
/// refs have no typed-Summary field and are dropped,
/// as typed registration drops them; `helper_call`
/// refs are unresolved by construction and are an
/// error — the frontend must charge helper ops into
/// the refs before raw registration can replace the
/// derive summary code.
fn decode_summary(refs: &[&str]) -> Result<Summary, String> {
    fn slot(s: &str) -> SlotRef {
        match s.rsplit_once('@') {
            Some((field, "family")) => SlotRef::new(field, Elem::Family),
            Some((field, idx)) => match idx.parse::<usize>() {
                Ok(i) => SlotRef::new(field, Elem::Index(i)),
                Err(_) => SlotRef::new(s, Elem::Whole),
            },
            None => SlotRef::new(s, Elem::Whole),
        }
    }
    let mut sm = Summary::default();
    for r in refs {
        let (kind, rest) = r
            .split_once(':')
            .ok_or_else(|| format!("bad summary ref {r}"))?;
        match kind {
            "valid_tests" => sm.valid_tests.push(slot(rest)),
            "peeks" => sm.peeks.push(slot(rest)),
            "consumed_tests" => sm.consumed_tests.push(slot(rest)),
            "control_tests" => sm.control_tests.push(slot(rest)),
            "batch_pushes" => sm.batch_pushes.push(slot(rest)),
            "set_writes" => sm.set_writes.push(slot(rest)),
            "consume_writes" => sm.consume_writes.push(slot(rest)),
            "payload_writes" => sm.payload_writes.push(slot(rest)),
            "takes" => sm.takes.push(slot(rest)),
            "gets" => sm.gets.push(slot(rest)),
            "consume_before_set" => sm.consume_before_set.push(slot(rest)),
            "helper_mut_fields" => sm.helper_mut_fields.push(slot(rest)),
            "helper_writes" => sm.helper_writes.push(slot(rest)),
            "field_reads" => sm.field_reads.push(rest.to_string()),
            "const_reads" => sm.const_reads.push(rest.to_string()),
            "field_writes" => sm.field_writes.push(rest.to_string()),
            "helper_mut" => sm.helper_mut.push(rest.to_string()),
            "helper_ref" => sm.helper_ref.push(rest.to_string()),
            "batch_check" => {}
            "helper_call" => {
                return Err(format!(
                    "unresolved helper_call summary ref {r}: frontend must charge helpers into descriptor refs"
                ))
            }
            "call" => {
                let (field, form) = rest
                    .rsplit_once(':')
                    .ok_or_else(|| format!("bad call summary ref {r}"))?;
                let sr = slot(field);
                sm.calls.push(CallSite {
                    caller_field: sr.field,
                    elem: sr.elem,
                    form: match form {
                        "Call" => CallForm::Call,
                        "TryCall" => CallForm::TryCall,
                        "Rdy" => CallForm::Rdy,
                        "RespValid" => CallForm::RespValid,
                        "Resp" => CallForm::Resp,
                        other => {
                            return Err(format!("unknown call form {other}"))
                        }
                    },
                });
            }
            other => return Err(format!("unknown summary ref kind {other}")),
        }
    }
    Ok(sm)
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
    let rc1 = comp.rc();
    let rc2 = comp.rc();
    let rdy_fn = m.rdy_fn.clone();
    let call_fn = m.call_fn.clone();
    let mut inner = caller.inner.borrow_mut();
    assert!(
        inner.taps.is_empty(),
        "bind: rebinding a tapped caller interface; drop the TapReceiver first \
         (a tap's event stream must never be silently retargeted)"
    );
    // Raw entry (batch 9a): bound flag, target ids,
    // generation, typed adapter trampolines. The stub
    // bind shim replaces the adapters with frontend
    // trampolines via `__cl_install_raw`.
    inner.__cl_raw_bind(comp.__cl_sim_token(), comp.id(), m.index);
    inner.raw.instance = comp.__cl_raw_ptr() as u64;
    inner.target = Some(Target {
        sim: comp.__cl_sim_token(),
        comp: comp.id(),
        method: m.name.clone(),
        index: m.index,
    });
    inner.rdy_fn = Some(Rc::new(move || rdy_fn(&rc1)));
    inner.call_fn = Some(Rc::new(move |a| call_fn(&rc2, a)));
    inner.declared = declared;
    inner.contract = contract;
    inner.trace_meta = Some(m.trace_meta);
    caller.epoch = inner.raw.epoch;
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

/// One dual-registered raw descriptor (batch 9c).
struct RawCompRecord {
    comp: usize,
    /// Instance pointer for tick-over-tables (9f).
    instance: u64,
    /// Layout descriptor pointer exec trampolines
    /// receive as `desc`.
    layouts: u64,
    desc: &'static crate::RawCompDesc,
}

pub struct Sim {
    /// Process-unique identity token; handles and bound targets
    /// carry it so cross-`Sim` wiring is an elaboration error.
    id: u64,
    /// Bound-caller registry generation last verified by
    /// elaboration/tick.
    bound_gen_checked: u64,
    reg: Registrar,
    /// Dual-registered table-driven descriptors (batch
    /// 9c); empty for purely typed registration.
    raw_comps: Vec<RawCompRecord>,
    /// Once/commit actions whose exec closure was
    /// replaced by a raw exec trampoline at elaborate.
    raw_exec_count: usize,
    /// Reset/auto-commit/clear hooks whose typed closure
    /// was replaced by a raw hook trampoline (batch 10a).
    raw_hook_count: usize,
    /// Probe/latency closures replaced by raw
    /// trampolines at elaborate (batch 10b).
    raw_probe_count: usize,
    raw_latency_count: usize,
    /// Trace sections differentially verified and
    /// substituted for typed sample closures (10c).
    raw_trace_count: usize,
    externals: Vec<Target>,
    external_states: Vec<Rc<dyn crate::CallerState>>,
    witnesses: Vec<(usize, String, usize, String)>,
    schedule: Option<Vec<SchedNode>>,
    node_names: Vec<String>,
    binding_snapshot: Vec<(usize, String, Option<usize>, Option<Target>)>,
    /// Settled composition edges recorded by ratchet-compose
    /// elaboration (§14); exported in the design snapshot.
    compose_edges: Vec<crate::design::ComposeEdgeSnapshot>,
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
    /// Declarative ROI windows `[start, stop)`; empty = unrestricted.
    /// Normalized (sorted, overlapping/adjacent merged) on set.
    trace_ranges: Vec<(u64, u64)>,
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
    resp_valid: bool,
    resp_valid_sample: Option<Rc<dyn Fn() -> bool>>,
    resp_sample: Option<Rc<dyn Fn(&mut Vec<TraceLeaf>)>>,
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
    resp_valid: bool,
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

/// Options for [`Sim::trace_fst_with_options`].
///
/// By default, all non-enum signals are dumped as 2-state FST variables
/// (`two_state_non_enum = true`), while `TraceKind::Enum` remains
/// `FstVarType::Enum`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FstTraceOptions {
    pub two_state_non_enum: bool,
}

impl Default for FstTraceOptions {
    fn default() -> Self {
        Self {
            two_state_non_enum: true,
        }
    }
}


/// Generic host `bind` entry (batch 11a): install a
/// descriptor method into the caller cell at `caller`
/// without a `Sim` handle (compiled `bind` has none);
/// identity comes from the target handle's arena entry
/// (instance/sim/comp/descriptor words) plus the host
/// layout descriptor. Same installation as
/// `Sim::__cl_bind_raw`.
#[doc(hidden)]
pub fn __cl_bind_raw_entry(
    caller: u64,
    instance: u64,
    layouts: u64,
    desc: &'static crate::RawCompDesc,
    sim_id: u64,
    comp: usize,
    method: &str,
    index: Option<usize>,
    arg_size: u64,
    ret_size: u64,
) -> Result<(), String> {
    let md = desc
        .methods
        .iter()
        .find(|m| m.name == method)
        .ok_or_else(|| {
            format!("bind_raw: {}.{method} not in descriptor", desc.mangled)
        })?;
    let (call, rdy) = match (md.call, md.rdy) {
        (Some(c), Some(r)) => (c, r),
        _ => {
            return Err(format!(
                "bind_raw: {}.{method} trampolines missing",
                desc.mangled
            ))
        }
    };
    let cell_word = read_u64(caller);
    if cell_word == 0 {
        return Err("bind_raw: caller cell not constructed".to_string());
    }
    // SAFETY: see __cl_add_raw_named caller cells.
    let cell = unsafe {
        Rc::increment_strong_count(
            (cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>,
        );
        Rc::from_raw((cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>)
    };
    register_bound_caller(&(cell.clone() as Rc<dyn CallerState>));
    {
        let mut inner = cell.borrow_mut();
        assert!(
            inner.taps.is_empty(),
            "bind: rebinding a tapped caller interface; drop the TapReceiver first"
        );
        let epoch = inner.raw.epoch + 1;
        inner.raw = crate::RawBinding {
            bound: 1,
            epoch,
            instance,
            call_trampoline: call as *const () as usize as u64,
            rdy_trampoline: rdy as *const () as usize as u64,
            desc: layouts,
            sim: sim_id,
            comp: comp as u64,
            index: index.map(|i| i as i64).unwrap_or(-1),
            arg_size,
            ret_size,
            descriptor: desc as *const crate::RawCompDesc as u64,
            flags: crate::RAW_FLAG_FRONTEND_TRAMPOLINE,
            ..crate::RawBinding::default()
        };
        inner.target = Some(Target {
            sim: sim_id,
            comp,
            method: method.to_string(),
            index,
        });
        // Trace rdy sampling reads rdy_fn (typed bind
        // installed the guard closure); raw bind backs
        // it with the rdy trampoline so interface rdy
        // leaves sample identically.
        let entry_addr = cell_word + 24;
        let index_word = index.map(|i| i as u64).unwrap_or(u64::MAX);
        inner.rdy_fn = Some(Rc::new(move || {
            let code = unsafe { rdy(instance, index_word, layouts, entry_addr) };
            if code < 0 {
                panic!("CL fault {} in raw rdy trampoline", -code);
            }
            code == 1
        }));
        inner.call_fn = None;
        inner.declared = None;
        inner.contract = None;
        // Trace metadata from the leaf tables
        // (batch 10c/10d): describe expands, sample
        // interprets over the value bytes.
        let arg_leaves = md.arg_leaves;
        let ret_leaves = md.ret_leaves;
        inner.trace_meta = Some(MethodTraceMeta {
            arg_describe: Rc::new(move |path, out| {
                crate::trace::raw_leaves_describe(arg_leaves, path, &[], out)
            }),
            ret_describe: Rc::new(move |path, out| {
                crate::trace::raw_leaves_describe(ret_leaves, path, &[], out)
            }),
            arg_sample: Rc::new(move |a: &(), out| {
                for leaf in arg_leaves {
                    crate::trace::raw_leaf_sample(
                        leaf,
                        a as *const () as u64,
                        out,
                    );
                }
            }),
            ret_sample: Rc::new(move |r: &(), out| {
                for leaf in ret_leaves {
                    crate::trace::raw_leaf_sample(
                        leaf,
                        r as *const () as u64,
                        out,
                    );
                }
            }),
        });
        inner.trace_hook_ctx = None;
        // Caller handle epoch word.
        unsafe {
            *((caller + 8) as *mut u64) = epoch;
        }
    }
    Ok(())
}



/// Batch 13d: record a declared summary on a raw-bound
/// caller cell from the frontend encoding
/// `set=a,b;consume=c;payload=d;reads=e` (the table
/// form of `bind_declared`; elaboration checks
/// declared \u{2287} derived exactly as typed).
#[doc(hidden)]
pub fn __cl_set_caller_declared(caller: u64, info: &str) {
    let mut declared = DeclaredSummary::default();
    for part in info.split(';') {
        let Some((key, list)) = part.split_once('=') else { continue };
        let names: Vec<String> = if list.is_empty() {
            Vec::new()
        } else {
            list.split(',').map(|n| n.to_string()).collect()
        };
        match key {
            "set" => declared.set_writes = names,
            "consume" => declared.consume_writes = names,
            "payload" => declared.payload_writes = names,
            "reads" => declared.reads = names,
            _ => {}
        }
    }
    let cell_word = read_u64(caller);
    assert!(cell_word != 0, "bind_declared: caller cell not constructed");
    // SAFETY: see __cl_bind_raw_entry caller cells.
    let cell = unsafe {
        Rc::increment_strong_count(
            (cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>,
        );
        Rc::from_raw((cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>)
    };
    cell.borrow_mut().declared = Some(declared);
}

/// Batch 13d: record an interface contract on a
/// raw-bound caller cell from the frontend encoding
/// `Interface|method|k=v,k=v` (the table form of
/// `bind_contract`). The method-name check runs here
/// (bind time, as typed); the summary-bound check
/// runs at elaboration against the registered
/// summary, as typed elaboration re-checks it.
#[doc(hidden)]
pub fn __cl_set_caller_contract(caller: u64, info: &str, method: &str) {
    let mut parts = info.splitn(3, '|');
    let interface = parts.next().unwrap_or("").to_string();
    let contract_method = parts.next().unwrap_or("").to_string();
    let bound_str = parts.next().unwrap_or("");
    assert_eq!(
        contract_method, method,
        "bind: contract caller for {interface}.{contract_method} bound to method `{method}` (contract method name must match) (\u{a7}3 API/impl)"
    );
    let mut bound = crate::MethodBound::default();
    for pair in bound_str.split(',') {
        let Some((key, value)) = pair.split_once('=') else { continue };
        let num = value.trim().parse::<usize>().ok();
        match key {
            "vis" => {
                bound.vis = match value.trim() {
                    "pipe" => Some(crate::summary::Vis::Pipe),
                    "bypass" => Some(crate::summary::Vis::Bypass),
                    _ => None,
                }
            }
            "sets" => bound.max_sets = num,
            "consumes" => bound.max_consumes = num,
            "payload" => bound.max_payload_writes = num,
            "valid" => bound.max_valid_tests = num,
            "peeks" => bound.max_peeks = num,
            "consumed" => bound.max_consumed_tests = num,
            "control" => bound.max_control_tests = num,
            "pushes" => bound.max_batch_pushes = num,
            "gets" => bound.max_gets = num,
            "takes" => bound.max_takes = num,
            "field_reads" => bound.max_field_reads = num,
            "field_writes" => bound.max_field_writes = num,
            "calls" => bound.max_calls = num,
            "reads" => bound.max_reads = num,
            "writes" => bound.max_writes = num,
            _ => {}
        }
    }
    let cell_word = read_u64(caller);
    assert!(cell_word != 0, "bind_contract: caller cell not constructed");
    // SAFETY: see __cl_bind_raw_entry caller cells.
    let cell = unsafe {
        Rc::increment_strong_count(
            (cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>,
        );
        Rc::from_raw((cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>)
    };
    cell.borrow_mut().contract = Some(ContractInfo {
        interface,
        method: contract_method,
        bound,
    });
}

/// Generic host `bind_latency` entry (batch 11c):
/// raw bind plus latency ring words in the entry
/// (latency_ctx = state; pre/post stay null hook
/// words) and resp trace
/// metadata from the leaf table + ring. Compiled
/// LatencyCaller dispatch reads these words; typed
/// `resp()` on a raw-bound caller is unsupported
/// (its resp state cell stays uninstalled).
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn __cl_bind_latency_raw_entry(
    caller: u64,
    instance: u64,
    layouts: u64,
    desc: &'static crate::RawCompDesc,
    sim_id: u64,
    comp: usize,
    method: &str,
    arg_size: u64,
    ret_size: u64,
) -> Result<(), String> {
    let md = desc
        .methods
        .iter()
        .find(|m| m.name == method)
        .ok_or_else(|| {
            format!("bind_latency_raw: {}.{method} not in descriptor", desc.mangled)
        })?;
    if md.latency_kind.is_none() {
        return Err(format!(
            "bind_latency_raw: {}.{method} is not a latency method",
            desc.mangled
        ));
    }
    let state = RAW_LATENCY_STATES.with(|reg| {
        reg.borrow().get(&(instance, method.to_string())).copied()
    });
    let Some(state) = state else {
        return Err(format!(
            "bind_latency_raw: {}.{method} has no raw latency state (component not raw-registered)",
            desc.mangled
        ));
    };
    __cl_bind_raw_entry(
        caller, instance, layouts, desc, sim_id, comp, method, None,
        arg_size, ret_size,
    )?;
    let cell_word = read_u64(caller);
    // SAFETY: see __cl_add_raw_named caller cells.
    let cell = unsafe {
        Rc::increment_strong_count(
            (cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>,
        );
        Rc::from_raw((cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>)
    };
    let resp_leaves = md.resp_leaves;
    let stride = md.entry_stride;
    let payload_off = md.payload_off;
    let mut inner = cell.borrow_mut();
    // latency_pre/post stay null: compiled dispatch
    // treats them as hook function words. Stride and
    // payload offset are derived from the resp type
    // layout in compiled code / captured here.
    inner.raw.latency_ctx = state;
    inner.latency_trace = Some(crate::LatencyTraceMeta {
        resp_valid_describe: Rc::new(|path, out| {
            let mut p = path.clone();
            p.push("resp_valid".to_string());
            out.push(crate::TraceSignalDef {
                path: p,
                width: 1,
                kind: crate::TraceKind::Bit,
                enum_names: None,
            });
        }),
        resp_describe: Rc::new(move |path, out| {
            crate::trace::raw_leaves_describe(resp_leaves, path, &[], out)
        }),
        resp_valid_sample: Rc::new(move || {
            let len = read_u64(state + 16);
            if len == 0 {
                return false;
            }
            let head = read_u64(state + 8);
            let entries = read_u64(state + 32);
            let countdown =
                unsafe { *((entries + head * stride) as *const u32) };
            countdown == 0
        }),
        resp_sample: Rc::new(move |out| {
            let len = read_u64(state + 16);
            let head = read_u64(state + 8);
            let entries = read_u64(state + 32);
            let valid = len > 0
                && unsafe { *((entries + head * stride) as *const u32) } == 0;
            if valid {
                let base = entries + head * stride + payload_off;
                for leaf in resp_leaves {
                    crate::trace::raw_leaf_sample(leaf, base, out);
                }
            } else {
                for leaf in resp_leaves {
                    out.push(crate::trace::leaf_x(leaf.width));
                }
            }
        }),
    });
    Ok(())
}

impl Sim {
    pub fn new() -> Self {
        static NEXT_SIM_ID: AtomicU64 = AtomicU64::new(1);
        Sim {
            id: NEXT_SIM_ID.fetch_add(1, Ordering::Relaxed),
            bound_gen_checked: 0,
            reg: Registrar::new(),
            raw_comps: Vec::new(),
            raw_exec_count: 0,
            raw_hook_count: 0,
            raw_probe_count: 0,
            raw_latency_count: 0,
            raw_trace_count: 0,
            externals: Vec::new(),
            external_states: Vec::new(),
            witnesses: Vec::new(),
            schedule: None,
            node_names: Vec::new(),
            binding_snapshot: Vec::new(),
            compose_edges: Vec::new(),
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
            trace_ranges: Vec::new(),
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
        let instance = unsafe { (*Rc::as_ptr(&rc)).as_ptr() as u64 };
        CompHandle {
            entry: Rc::new(CompEntry {
                instance,
                sim: self.id,
                id: id as u64,
                descriptor: Cell::new(0),
                epoch: 0,
                rc,
            }),
            epoch: 0,
        }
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
        {
            let mut inner = caller.inner.borrow_mut();
            inner.taps.push(recorder.clone());
            // Raw tap hook (batch 9a): compiled dispatch
            // records taps through the entry hook; the
            // typed path records through `begin_taps`.
            // Exactly one of the two runs per call.
            inner.raw.tap_pre = crate::raw_tap_pre::<A, R> as *const () as usize as u64;
            inner.raw.tap_post = crate::raw_tap_post::<A, R> as *const () as usize as u64;
            inner.raw.tap_ctx = 0;
        }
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

    /// Dual-register a table-driven descriptor beside the
    /// typed registrar (batch 9c, stub add_named shim).
    /// Elaborate differentially checks it against the
    /// typed record for `comp`.
    #[doc(hidden)]
    pub fn __cl_register_raw(
        &mut self,
        comp: usize,
        instance: u64,
        layouts: u64,
        desc: &'static crate::RawCompDesc,
    ) {
        self.raw_comps.push(RawCompRecord { comp, instance, layouts, desc });
    }

    /// Sim identity token (arena entry stamp).
    #[doc(hidden)]
    pub fn __cl_id(&self) -> u64 {
        self.id
    }

    /// Register a component purely from its descriptor
    /// table (batch 10d): the table form of derive
    /// `cl_register` + `cl_register_actions`. Fields,
    /// actions (exec trampolines + decoded summaries),
    /// methods, caller fields (cells read from the
    /// instance handles), hooks (trampolines), and
    /// trace fields (leaf tables) all come from the
    /// descriptor; no derive registration closure
    /// runs. Returns the component id. Unsupported
    /// descriptor content is a named error, never a
    /// partial registration: probes (no type/cell
    /// table yet), unresolved helper-call summary
    /// refs (frontend must charge helpers into the
    /// refs before the wiring flip), missing exec/hook
    /// trampolines.
    #[doc(hidden)]
    pub fn __cl_add_raw_named(
        &mut self,
        name: &str,
        instance: u64,
        layouts: u64,
        desc: &'static crate::RawCompDesc,
    ) -> Result<usize, String> {
        if self.schedule.is_some() {
            return Err("add_raw_named after elaborate()".to_string());
        }
        if !desc.probes.is_empty() {
            return Err(format!(
                "{}: probe registration has no descriptor table form yet",
                desc.mangled
            ));
        }
        for m in desc.methods {
            if m.latency_kind.is_some()
                && (m.advance_fn.is_none()
                    || m.clear_fn.is_none()
                    || m.call.is_none()
                    || m.rdy.is_none()
                    || m.entry_stride == 0)
            {
                return Err(format!(
                    "{}.{}: latency trampolines/geometry missing",
                    desc.mangled, m.name
                ));
            }
        }
        let comp_id = self.reg.comps.len();
        let wrap_exec = |f: crate::RawExecFn| {
            let fault_panic = desc.fault_panic;
            Rc::new(move || {
                let fault = unsafe { f(instance, layouts) };
                if fault != 0 {
                    match fault_panic {
                        Some(fp) => unsafe { fp(fault) },
                        None => panic!("CL fault {fault} in raw trampoline"),
                    }
                }
            }) as Rc<dyn Fn()>
        };
        let hook = |ops: &[crate::RawHookDesc],
                    f: Option<crate::RawExecFn>,
                    kind: &str|
         -> Result<Rc<dyn Fn()>, String> {
            match f {
                Some(f) => Ok(wrap_exec(f)),
                None if ops.is_empty() => Ok(Rc::new(|| {})),
                None => Err(format!(
                    "{}: {kind} hook trampoline missing",
                    desc.mangled
                )),
            }
        };
        let fields: Vec<FieldInfo> = desc
            .fields
            .iter()
            .map(|f| {
                Ok(FieldInfo {
                    name: f.name.to_string(),
                    class: parse_field_class(f.class)?,
                    vis: parse_vis(f.vis)?,
                    shape: match f.shape {
                        "single" => Shape::Single,
                        "array" => Shape::Array(f.shape_len as usize),
                        "vec" => Shape::Vec(f.shape_len as usize),
                        other => {
                            return Err(format!(
                                "{}: unknown field shape {other}",
                                desc.mangled
                            ))
                        }
                    },
                    paired_state: f.paired_state.map(|s| s.to_string()),
                    batch: f.batch,
                    embedded: Vec::new(),
                    handle: false,
                    layout: None,
                    probe_layer: None,
                    probe_target: None,
                    probe_state: false,
                })
            })
            .collect::<Result<_, String>>()?;
        // Trace fields from leaf sections, grouped by
        // field in descriptor order. Describe freezes
        // vec counts into the shared cell sample reads.
        let mut trace_fields: Vec<FieldTrace> = Vec::new();
        for f in desc.fields {
            let sections: Vec<&'static crate::RawTraceField> = desc
                .trace_fields
                .iter()
                .filter(|sec| sec.name == f.name)
                .collect();
            if sections.is_empty() {
                continue;
            }
            let frozen: Rc<RefCell<Vec<Vec<u64>>>> =
                Rc::new(RefCell::new(Vec::new()));
            let frozen_d = frozen.clone();
            let sections_d = sections.clone();
            let describe = Rc::new(
                move |path: &mut Vec<String>, out: &mut Vec<TraceSignalDef>| {
                    let mut counts = Vec::new();
                    for sec in &sections_d {
                        let c =
                            crate::trace::raw_section_counts(sec, instance);
                        crate::trace::raw_section_describe(sec, path, &c, out);
                        counts.push(c);
                    }
                    *frozen_d.borrow_mut() = counts;
                },
            );
            let sample = Rc::new(move |out: &mut Vec<TraceLeaf>| {
                let counts = frozen.borrow();
                for (sec, c) in sections.iter().zip(counts.iter()) {
                    crate::trace::raw_section_sample(sec, instance, c, out);
                }
            });
            trace_fields.push(FieldTrace {
                name: f.name.to_string(),
                class: parse_field_class(f.class)?,
                describe,
                sample,
            });
        }
        self.reg.comps.push(CompRecord {
            name: desc.name.to_string(),
            synth: match desc.synth {
                "synth" => SynthClass::Synth,
                "blackbox" => SynthClass::Blackbox,
                _ => SynthClass::None,
            },
            instance_name: Some(name.to_string()),
            interfaces: Vec::new(),
            fields,
            trace_fields,
            reset: hook(desc.reset, desc.reset_fn, "reset")?,
            auto_commit: hook(desc.auto_commit, desc.auto_commit_fn, "auto_commit")?,
            clear: hook(desc.clear, desc.clear_fn, "clear")?,
        });
        for a in desc.actions {
            let exec = a.exec.ok_or_else(|| {
                format!("{}.{}: exec trampoline missing", desc.mangled, a.name)
            })?;
            self.reg.actions.push(ActionRecord {
                comp: comp_id,
                name: a.name.to_string(),
                kind: match a.kind {
                    "once" => ActionKind::Once,
                    "commit" => ActionKind::Commit,
                    other => {
                        return Err(format!(
                            "{}.{}: unknown action kind {other}",
                            desc.mangled, a.name
                        ))
                    }
                },
                summary: decode_summary(a.summary)?,
                divmod: Vec::new(),
                sv_notes: Vec::new(),
                exec: wrap_exec(exec),
            });
        }
        for m in desc.methods {
            let latency = match m.latency_kind {
                Some(kind) => Some(crate::LatencyInfo {
                    cycles: m.latency_cycles as u32,
                    kind: if kind == "pipelined" {
                        crate::LatencyKind::Pipelined
                    } else {
                        crate::LatencyKind::Multicycle
                    },
                }),
                None => None,
            };
            self.reg.methods.push(MethodRecord {
                comp: comp_id,
                name: m.name.to_string(),
                latency,
                summary: decode_summary(m.summary)?,
                guard: decode_summary(m.guard_summary)?,
                vis: parse_vis(m.vis)?,
                family: m.family,
                divmod: Vec::new(),
                sv_notes: Vec::new(),
            });
            if let Some(info) = latency {
                // Synthetic queue-state field, mirroring
                // Registrar::latency_raw: method summaries
                // write/read `__latency_<method>`, and the
                // elaborator rejects summaries touching a
                // field the component does not declare.
                let field = crate::latency::LatencyInfo::state_field(m.name);
                if !self.reg.comps[comp_id]
                    .fields
                    .iter()
                    .any(|f| f.name == field)
                {
                    self.reg.comps[comp_id].fields.push(FieldInfo {
                        name: field,
                        class: FieldClass::Latency,
                        vis: None,
                        shape: Shape::Single,
                        paired_state: None,
                        batch: false,
                        embedded: Vec::new(),
                        handle: false,
                        layout: None,
                        probe_layer: None,
                        probe_target: None,
                        probe_state: false,
                    });
                }
                // Raw ring state (batch 11c): header
                // words info/head/len/cap/entries +
                // cap entries at the descriptor stride,
                // leaked arena storage like instances.
                let cap = info.capacity();
                let entries: &'static mut [u64] = Box::leak(
                    vec![0u64; (cap as u64 * m.entry_stride).div_ceil(8) as usize]
                        .into_boxed_slice(),
                );
                let header: &'static mut [u64; 5] =
                    Box::leak(Box::new([0u64; 5]));
                header[0] = (info.cycles as u64)
                    | ((info.kind as u32 as u64) << 32);
                header[3] = cap as u64;
                header[4] = entries.as_mut_ptr() as u64;
                let state = header.as_mut_ptr() as u64;
                RAW_LATENCY_STATES.with(|reg| {
                    reg.borrow_mut()
                        .insert((instance, m.name.to_string()), state);
                });
                let wrap_state = |f: crate::RawExecFn| {
                    let fault_panic = desc.fault_panic;
                    Rc::new(move || {
                        let fault = unsafe { f(state, layouts) };
                        if fault != 0 {
                            match fault_panic {
                                Some(fp) => unsafe { fp(fault) },
                                None => panic!(
                                    "CL fault {fault} in raw latency trampoline"
                                ),
                            }
                        }
                    }) as Rc<dyn Fn()>
                };
                self.reg.latencies.push(LatencyRecord {
                    comp: comp_id,
                    name: m.name.to_string(),
                    info,
                    advance: wrap_state(m.advance_fn.unwrap()),
                    clear: wrap_state(m.clear_fn.unwrap()),
                    state_ptr: state,
                });
            }
        }
        // Caller fields: cells already allocated by
        // construction (cl_new); read the handle words
        // from the instance and take a strong ref.
        for cf in desc.caller_fields {
            let (ptr, count) = if cf.elems == 0 {
                // Vec header {cap, ptr, len}.
                let data = read_u64(instance + cf.offset + 8);
                let len = read_u64(instance + cf.offset + 16);
                (data, len)
            } else {
                (instance + cf.offset, cf.elems)
            };
            for i in 0..count {
                let cell_word = read_u64(ptr + i * cf.stride);
                if cell_word == 0 {
                    return Err(format!(
                        "{}.{}: caller cell {i} not constructed",
                        desc.mangled, cf.name
                    ));
                }
                // SAFETY: cell_word is the Rc allocation
                // pointer construction wrote into the
                // handle; bump the strong count and
                // reconstruct one Rc. The entry type is
                // erased to ((), ()): raw bind/dispatch
                // and elaboration only touch the raw
                // prefix + target/declared/contract,
                // whose layout is A/R-independent.
                // Handle cell word is the Rc allocation
                // base; the RefCell data sits at +16
                // (strong/weak counters), entry at +24.
                let cell = unsafe {
                    Rc::increment_strong_count(
                        (cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>,
                    );
                    Rc::from_raw(
                        (cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>,
                    )
                };
                self.reg.caller_fields.push(CallerFieldRecord {
                    comp: comp_id,
                    name: cf.name.to_string(),
                    elem: if count == 1 && cf.elems == 1 {
                        None
                    } else {
                        Some(i as usize)
                    },
                    state: cell as Rc<dyn CallerState>,
                });
            }
        }
        self.raw_comps.push(RawCompRecord {
            comp: comp_id,
            instance,
            layouts,
            desc,
        });
        Ok(comp_id)
    }

    /// Bind a caller cell to a descriptor method
    /// (batch 10d): the table form of typed `bind`.
    /// `caller` points at the 16-byte caller handle;
    /// the target component must have been registered
    /// with `__cl_add_raw_named` (or dual-registered).
    /// Installs target, trampolines, descriptor, and
    /// arg/ret sizes into the binding entry and
    /// registers the cell for elaboration checks.
    /// Declared/contract binds have no table form yet.
    #[doc(hidden)]
    pub fn __cl_bind_raw(
        &mut self,
        caller: u64,
        comp: usize,
        method: &str,
        index: Option<usize>,
        arg_size: u64,
        ret_size: u64,
    ) -> Result<(), String> {
        let raw = self
            .raw_comps
            .iter()
            .find(|r| r.comp == comp)
            .ok_or_else(|| format!("bind_raw: comp {comp} has no descriptor"))?;
        let (instance, layouts, desc) = (raw.instance, raw.layouts, raw.desc);
        __cl_bind_raw_entry(
            caller, instance, layouts, desc, self.id, comp, method, index,
            arg_size, ret_size,
        )
    }

    /// Generic host `add_named` (batch 11a): copy the
    /// constructed canonical instance bytes at `comp`
    /// into arena storage of `desc.instance_size`,
    /// register descriptor-only, and write the 16-byte
    /// `{entry, epoch}` handle at `out`. The arena
    /// instance sits behind a fake `Rc<RefCell<T>>`
    /// header with a pinned strong count, so typed
    /// borrow returns the instance and typed drop
    /// never drops it as `T`; compiled borrow/clone
    /// touch only the raw prefix.
    #[doc(hidden)]
    pub fn __cl_add_raw_handle(
        &mut self,
        name: &str,
        comp: u64,
        layouts: u64,
        desc: &'static crate::RawCompDesc,
        out: u64,
    ) -> Result<(), String> {
        if desc.instance_size == 0 {
            return Err(format!(
                "{}: descriptor instance size uncovered",
                desc.mangled
            ));
        }
        // Arena layout: a fake Rc<RefCell<T>> header
        // (strong/weak counters + borrow flag) in front
        // of the instance bytes, so the entry's typed
        // tail `rc` can point at it: typed
        // `CompHandle<T>::borrow` then returns the arena
        // instance itself, and typed drop decrements a
        // pinned strong count that never reaches zero
        // (the instance is arena-owned, never dropped
        // as T). A plain dummy Rc<RefCell<()>> tail
        // segfaults on typed drop, which interprets it
        // as Rc<RefCell<T>> and drops a phantom T.
        let words = 3 + (desc.instance_size as usize).div_ceil(8);
        let arena: &'static mut [u64] =
            Box::leak(vec![0u64; words].into_boxed_slice());
        arena[0] = (usize::MAX / 4) as u64; // pinned strong
        arena[1] = 1; // weak
        arena[2] = 0; // RefCell borrow flag
        let instance = arena.as_mut_ptr() as u64 + 24;
        // SAFETY: comp points at the constructed
        // canonical instance value (compiled wiring);
        // arena tail is instance_size bytes, 8-aligned.
        unsafe {
            std::ptr::copy_nonoverlapping(
                comp as *const u8,
                instance as *mut u8,
                desc.instance_size as usize,
            );
        }
        let id = self.__cl_add_raw_named(name, instance, layouts, desc)?;
        // SAFETY: rc data pointer is arena+16 (the
        // RefCell word); counters at arena+0/+8 per Rc
        // layout. Strong count is pinned, so this Rc
        // (and typed reinterpretations of it) never
        // drops the instance.
        let rc = unsafe {
            Rc::from_raw((arena.as_mut_ptr() as u64 + 16) as *const RefCell<()>)
        };
        let handle = CompHandle::<()> {
            entry: Rc::new(CompEntry {
                instance,
                sim: self.id,
                id: id as u64,
                descriptor: Cell::new(
                    desc as *const crate::RawCompDesc as u64,
                ),
                epoch: 0,
                rc,
            }),
            epoch: 0,
        };
        // SAFETY: out is the compiled handle slot.
        unsafe {
            std::ptr::write(out as *mut CompHandle<()>, handle);
        }
        Ok(())
    }

    /// Generic host `declare_external` (batch 11a):
    /// table form over the caller handle address; the
    /// binding entry's typed target is the authority,
    /// exactly as typed `declare_external`.
    #[doc(hidden)]
    pub fn __cl_declare_external_raw(&mut self, caller: u64) {
        let cell_word = read_u64(caller);
        assert!(cell_word != 0, "declare_external: caller cell not constructed");
        // SAFETY: see __cl_add_raw_named caller cells.
        let cell = unsafe {
            Rc::increment_strong_count(
                (cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>,
            );
            Rc::from_raw((cell_word + 16) as *const RefCell<crate::CallerInner<(), ()>>)
        };
        let target = cell
            .borrow()
            .target
            .clone()
            .expect("declare_external on an unbound Caller; bind first");
        assert!(
            self.schedule.is_none(),
            "declare_external after elaborate()"
        );
        assert!(
            target.sim == self.id,
            "declare_external: caller bound in a different Sim"
        );
        if self.externals.iter().any(|t| t == &target) {
            return;
        }
        self.externals.push(target);
        self.external_states
            .push(cell as Rc<dyn crate::CallerState>);
    }

    /// Once/commit actions executing through raw exec
    /// trampolines after elaborate (batch 9f).
    #[doc(hidden)]
    pub fn __cl_raw_exec_count(&self) -> usize {
        self.raw_exec_count
    }

    /// Tick-over-tables, action half (batch 9f): for
    /// every dual-registered component, replace the
    /// typed exec closure of each once/commit action
    /// that has a frontend exec trampoline with a call
    /// through the descriptor table. Schedule, commit
    /// phase, and parallel batches consume the same
    /// closure slot, so ordering semantics are
    /// unchanged; the RefCell borrow check the typed
    /// closure performed is skipped, as compiled
    /// dispatch already skips it for callees. Faults
    /// report through the descriptor's fault_panic.
    fn install_raw_exec(&mut self) {
        let mut count = 0usize;
        for raw in &self.raw_comps {
            for action in raw.desc.actions {
                let Some(exec) = action.exec else { continue };
                let Some(rec) = self
                    .reg
                    .actions
                    .iter_mut()
                    .find(|a| a.comp == raw.comp && a.name == action.name)
                else {
                    continue;
                };
                let instance = raw.instance;
                let layouts = raw.layouts;
                let fault_panic = raw.desc.fault_panic;
                rec.exec = Rc::new(move || {
                    let fault = unsafe { exec(instance, layouts) };
                    if fault != 0 {
                        match fault_panic {
                            Some(f) => unsafe { f(fault) },
                            None => panic!("CL fault {fault} in raw exec trampoline"),
                        }
                    }
                });
                count += 1;
            }
        }
        self.raw_exec_count = count;
    }

    /// Hooks executing through raw hook trampolines
    /// after elaborate (batch 10a).
    #[doc(hidden)]
    pub fn __cl_raw_hook_count(&self) -> usize {
        self.raw_hook_count
    }

    /// Tick-over-tables, hook half (batch 10a): for
    /// every dual-registered component, replace the
    /// typed reset/auto-commit/clear closure with the
    /// descriptor's frontend-synthesized hook
    /// trampoline when present. Tick/reset consume the
    /// same closure slots, so phase ordering is
    /// unchanged; the RefCell borrow check the typed
    /// closure performed is skipped, as for raw exec.
    fn install_raw_hooks(&mut self) {
        let mut count = 0usize;
        for raw in &self.raw_comps {
            let Some(comp) = self.reg.comps.get_mut(raw.comp) else {
                continue;
            };
            for (slot, f) in [
                (&mut comp.reset, raw.desc.reset_fn),
                (&mut comp.auto_commit, raw.desc.auto_commit_fn),
                (&mut comp.clear, raw.desc.clear_fn),
            ] {
                let Some(f) = f else { continue };
                let instance = raw.instance;
                let layouts = raw.layouts;
                let fault_panic = raw.desc.fault_panic;
                *slot = Rc::new(move || {
                    let fault = unsafe { f(instance, layouts) };
                    if fault != 0 {
                        match fault_panic {
                            Some(fp) => unsafe { fp(fault) },
                            None => {
                                panic!("CL fault {fault} in raw hook trampoline")
                            }
                        }
                    }
                });
                count += 1;
            }
        }
        self.raw_hook_count = count;
    }

    /// Probe/latency closures executing through raw
    /// trampolines after elaborate (batch 10b).
    #[doc(hidden)]
    pub fn __cl_raw_probe_count(&self) -> usize {
        self.raw_probe_count
    }
    #[doc(hidden)]
    pub fn __cl_raw_latency_count(&self) -> usize {
        self.raw_latency_count
    }

    /// Tick-over-tables, probe/latency half (batch
    /// 10b): replace typed probe sample/apply/
    /// clear-force and latency advance/clear closures
    /// with descriptor trampolines. Probe trampolines
    /// run on the component instance (raw probe cells
    /// in the field); latency trampolines run on the
    /// raw `LatencyState` pointer the registrar
    /// captured. Phase points and layer gating are
    /// unchanged (the same closure slots).
    fn install_raw_probe_latency(&mut self) {
        let mut probes = 0usize;
        let mut latencies = 0usize;
        for raw in &self.raw_comps {
            for pd in raw.desc.probes {
                let Some(rec) = self
                    .reg
                    .probes
                    .iter_mut()
                    .find(|r| r.comp == raw.comp && r.name == pd.name)
                else {
                    continue;
                };
                let instance = raw.instance;
                let layouts = raw.layouts;
                let fault_panic = raw.desc.fault_panic;
                let wrap = |f: crate::RawExecFn| {
                    Rc::new(move || {
                        let fault = unsafe { f(instance, layouts) };
                        if fault != 0 {
                            match fault_panic {
                                Some(fp) => unsafe { fp(fault) },
                                None => panic!(
                                    "CL fault {fault} in raw probe trampoline"
                                ),
                            }
                        }
                    }) as Rc<dyn Fn()>
                };
                if let Some(f) = pd.sample_fn {
                    rec.sample = wrap(f);
                    probes += 1;
                }
                if let (Some(f), Some(_)) = (pd.apply_fn, &rec.apply) {
                    rec.apply = Some(wrap(f));
                    probes += 1;
                }
                if let Some(f) = pd.clear_force_fn {
                    rec.clear_force = wrap(f);
                    probes += 1;
                }
            }
            for md in raw.desc.methods {
                if md.advance_fn.is_none() && md.clear_fn.is_none() {
                    continue;
                }
                let Some(rec) = self
                    .reg
                    .latencies
                    .iter_mut()
                    .find(|r| r.comp == raw.comp && r.name == md.name)
                else {
                    continue;
                };
                if rec.state_ptr == 0 {
                    continue;
                }
                let state = rec.state_ptr;
                let layouts = raw.layouts;
                let fault_panic = raw.desc.fault_panic;
                let wrap = |f: crate::RawExecFn| {
                    Rc::new(move || {
                        let fault = unsafe { f(state, layouts) };
                        if fault != 0 {
                            match fault_panic {
                                Some(fp) => unsafe { fp(fault) },
                                None => panic!(
                                    "CL fault {fault} in raw latency trampoline"
                                ),
                            }
                        }
                    }) as Rc<dyn Fn()>
                };
                if let Some(f) = md.advance_fn {
                    rec.advance = wrap(f);
                    latencies += 1;
                }
                if let Some(f) = md.clear_fn {
                    rec.clear = wrap(f);
                    latencies += 1;
                }
            }
        }
        self.raw_probe_count = probes;
        self.raw_latency_count = latencies;
    }

    /// Trace sections substituted from descriptor
    /// tables after elaborate (batch 10c).
    #[doc(hidden)]
    pub fn __cl_raw_trace_count(&self) -> usize {
        self.raw_trace_count
    }

    /// Descriptor trace tables (batch 10c):
    /// differentially check each dual-registered
    /// component's field sections and each bound
    /// method's arg/ret/resp leaf tables against the
    /// typed describe closures (path, width, kind,
    /// enum names). `trace_layout` then describes and
    /// samples fields from the tables (vec counts
    /// frozen at trace start), and the raw trace hook
    /// captures arg/ret leaves from the tables. A
    /// mismatch is an elaboration error naming the
    /// first differing leaf.
    fn install_raw_trace(&mut self) -> Result<(), ElabError> {
        fn defs_eq(
            what: &str,
            typed: &[TraceSignalDef],
            table: &[TraceSignalDef],
        ) -> Result<(), ElabError> {
            if typed.len() != table.len() {
                eprintln!(
                    "raw trace differential: {what} typed {} leaves != table {} leaves",
                    typed.len(),
                    table.len()
                );
                return err(format!(
                    "raw trace differential: {what} typed {} leaves != table {} leaves",
                    typed.len(),
                    table.len()
                ));
            }
            for (t, r) in typed.iter().zip(table.iter()) {
                if t.path != r.path
                    || t.width != r.width
                    || t.kind != r.kind
                    || t.enum_names != r.enum_names
                {
                    eprintln!(
                        "raw trace differential: {what} typed {:?} w{} {:?} {:?} != table {:?} w{} {:?} {:?}",
                        t.path, t.width, t.kind, t.enum_names,
                        r.path, r.width, r.kind, r.enum_names
                    );
                    return err(format!(
                        "raw trace differential: {what} typed {:?} w{} {:?} {:?} != table {:?} w{} {:?} {:?}",
                        t.path, t.width, t.kind, t.enum_names,
                        r.path, r.width, r.kind, r.enum_names
                    ));
                }
            }
            Ok(())
        }
        let mut count = 0usize;
        for raw in &self.raw_comps {
            if raw.desc.trace_fields.is_empty() {
                continue;
            }
            let Some(comp) = self.reg.comps.get(raw.comp) else {
                continue;
            };
            // Typed field describe at empty scope.
            let mut typed: Vec<TraceSignalDef> = Vec::new();
            for f in &comp.trace_fields {
                (f.describe)(&mut Vec::new(), &mut typed);
            }
            let mut table: Vec<TraceSignalDef> = Vec::new();
            for sec in raw.desc.trace_fields {
                let counts =
                    crate::trace::raw_section_counts(sec, raw.instance);
                if counts.iter().any(|&c| c > 1_000_000) {
                    return err(format!(
                        "raw trace differential: {}.{} repeat counts {counts:?} implausible (vec header offset/layout divergence)",
                        raw.desc.mangled, sec.name
                    ));
                }
                crate::trace::raw_section_describe(sec, &[], &counts, &mut table);
            }
            defs_eq(
                &format!("{}.fields", raw.desc.mangled),
                &typed,
                &table,
            )?;
            count += raw.desc.trace_fields.len();
        }
        // Bound method arg/ret/resp tables.
        let mut cells: Vec<Rc<dyn CallerState>> = Vec::new();
        let mut seen: std::collections::HashSet<usize> = Default::default();
        for cf in &self.reg.caller_fields {
            if seen.insert(cf.state.cell_id()) {
                cells.push(cf.state.clone());
            }
        }
        for st in &self.external_states {
            if seen.insert(st.cell_id()) {
                cells.push(st.clone());
            }
        }
        for cell in &cells {
            let Some(target) = cell.target() else { continue };
            let Some(raw) = self.raw_comps.iter().find(|r| r.comp == target.comp)
            else {
                continue;
            };
            let Some(md) = raw.desc.methods.iter().find(|m| m.name == target.method)
            else {
                continue;
            };
            if let Some((arg_d, ret_d)) = cell.trace_describe() {
                if !md.arg_leaves.is_empty() {
                    let mut typed = Vec::new();
                    arg_d(&mut Vec::new(), &mut typed);
                    let mut table = Vec::new();
                    crate::trace::raw_leaves_describe(md.arg_leaves, &[], &[], &mut table);
                    defs_eq(
                        &format!("{}.{} arg", raw.desc.mangled, md.name),
                        &typed,
                        &table,
                    )?;
                }
                if !md.ret_leaves.is_empty() {
                    let mut typed = Vec::new();
                    ret_d(&mut Vec::new(), &mut typed);
                    let mut table = Vec::new();
                    crate::trace::raw_leaves_describe(md.ret_leaves, &[], &[], &mut table);
                    defs_eq(
                        &format!("{}.{} ret", raw.desc.mangled, md.name),
                        &typed,
                        &table,
                    )?;
                }
            }
            if !md.resp_leaves.is_empty() {
                if let Some(lt) = cell.latency_trace() {
                    let mut typed = Vec::new();
                    (lt.resp_describe)(&mut Vec::new(), &mut typed);
                    let mut table = Vec::new();
                    crate::trace::raw_leaves_describe(md.resp_leaves, &[], &[], &mut table);
                    defs_eq(
                        &format!("{}.{} resp", raw.desc.mangled, md.name),
                        &typed,
                        &table,
                    )?;
                }
            }
        }
        self.raw_trace_count = count;
        Ok(())
    }

    /// Number of dual-registered raw descriptors.
    #[doc(hidden)]
    pub fn __cl_raw_comp_count(&self) -> usize {
        self.raw_comps.len()
    }

    /// Differential check of dual-registered descriptors
    /// against the typed registrar (batch 9c). Structural
    /// fields compare exactly (descriptor fields/actions/
    /// methods are a subset of typed where the typed side
    /// adds synthetic latency fields); summary refs
    /// compare as subsets because the typed summary has
    /// helper charges merged in (full equality is the
    /// frontend summary differential's job).
    fn check_raw_registration(&self) -> Result<(), ElabError> {
        fn elem(e: &Elem) -> String {
            match e {
                Elem::Whole => String::new(),
                Elem::Index(i) => format!("@{i}"),
                Elem::Family => "@family".to_string(),
            }
        }
        fn summary_set(s: &Summary) -> HashSet<String> {
            let mut out = HashSet::new();
            for (kind, v) in [
                ("valid_tests", &s.valid_tests),
                ("peeks", &s.peeks),
                ("consumed_tests", &s.consumed_tests),
                ("control_tests", &s.control_tests),
                ("batch_pushes", &s.batch_pushes),
                ("set_writes", &s.set_writes),
                ("consume_writes", &s.consume_writes),
                ("payload_writes", &s.payload_writes),
                ("takes", &s.takes),
                ("gets", &s.gets),
                ("consume_before_set", &s.consume_before_set),
                ("helper_mut_fields", &s.helper_mut_fields),
                ("helper_writes", &s.helper_writes),
            ] {
                for r in v {
                    out.insert(format!("{kind}:{}{}", r.field, elem(&r.elem)));
                }
            }
            for (kind, v) in [
                ("field_reads", &s.field_reads),
                ("const_reads", &s.const_reads),
                ("field_writes", &s.field_writes),
                ("helper_mut", &s.helper_mut),
                ("helper_ref", &s.helper_ref),
            ] {
                for f in v {
                    out.insert(format!("{kind}:{f}"));
                }
            }
            for c in &s.calls {
                out.insert(format!(
                    "call:{}{}:{:?}",
                    c.caller_field,
                    elem(&c.elem),
                    c.form
                ));
            }
            out
        }
        fn check_summary(
            ctx: &str,
            desc_refs: &[&str],
            typed: &Summary,
        ) -> Result<(), ElabError> {
            let set = summary_set(typed);
            for r in desc_refs {
                if r.starts_with("batch_check:") {
                    continue;
                }
                if let Some(rest) = r.strip_prefix("helper_call:") {
                    // rest = field[@elem]:descriptor-path;
                    // typed side charged it into
                    // helper_mut_fields.
                    let field_elem = rest.split(':').next().unwrap_or("");
                    if !set.contains(&format!("helper_mut_fields:{field_elem}")) {
                        return err(format!(
                            "raw registrar differential: {ctx} helper call {field_elem} not charged in typed summary"
                        ));
                    }
                    continue;
                }
                if !set.contains(*r) {
                    return err(format!(
                        "raw registrar differential: {ctx} summary ref {r} absent from typed summary"
                    ));
                }
            }
            Ok(())
        }
        for raw in &self.raw_comps {
            let desc = raw.desc;
            let Some(comp) = self.reg.comps.get(raw.comp) else {
                return err(format!(
                    "raw registrar differential: descriptor {} for unknown comp {}",
                    desc.mangled, raw.comp
                ));
            };
            if comp.name != desc.name {
                return err(format!(
                    "raw registrar differential: comp {} typed name {} != descriptor {} ({})",
                    raw.comp, comp.name, desc.name, desc.mangled
                ));
            }
            let synth = match comp.synth {
                SynthClass::None => "none",
                SynthClass::Synth => "synth",
                SynthClass::Blackbox => "blackbox",
            };
            if synth != desc.synth {
                return err(format!(
                    "raw registrar differential: {} synth {synth} != descriptor {}",
                    desc.mangled, desc.synth
                ));
            }
            for f in desc.fields {
                let Some(tf) = comp.fields.iter().find(|x| x.name == f.name) else {
                    return err(format!(
                        "raw registrar differential: {} field {} absent from typed registrar",
                        desc.mangled, f.name
                    ));
                };
                let class = match tf.class {
                    FieldClass::State => "state",
                    FieldClass::Pending => "pending",
                    FieldClass::Next => "next",
                    FieldClass::Caller => "caller",
                    FieldClass::Plain => "plain",
                    FieldClass::Probe => "probe",
                    FieldClass::Latency => "latency",
                    FieldClass::Ghost => "ghost",
                };
                let (shape, shape_len) = match tf.shape {
                    crate::summary::Shape::Single => ("single", 1u64),
                    crate::summary::Shape::Array(n) => ("array", n as u64),
                    crate::summary::Shape::Vec(n) => ("vec", n as u64),
                };
                if class != f.class
                    || shape != f.shape
                    || (f.shape_len != 0 && f.shape_len != shape_len)
                    || tf.batch != f.batch
                    || tf.vis.map(|v| v.name()) != f.vis
                    || tf.paired_state.as_deref() != f.paired_state
                {
                    return err(format!(
                        "raw registrar differential: {}.{} typed {class}/{shape}[{shape_len}] batch={} vis={:?} paired={:?} != descriptor {}/{}[{}] batch={} vis={:?} paired={:?}",
                        desc.mangled, f.name, tf.batch, tf.vis.map(|v| v.name()),
                        tf.paired_state, f.class, f.shape, f.shape_len, f.batch,
                        f.vis, f.paired_state
                    ));
                }
            }
            for a in desc.actions {
                let Some(ta) = self
                    .reg
                    .actions
                    .iter()
                    .find(|x| x.comp == raw.comp && x.name == a.name)
                else {
                    return err(format!(
                        "raw registrar differential: {} action {} absent from typed registrar",
                        desc.mangled, a.name
                    ));
                };
                let kind = match ta.kind {
                    ActionKind::Once => "once",
                    ActionKind::Commit => "commit",
                };
                if kind != a.kind {
                    return err(format!(
                        "raw registrar differential: {}.{} kind {kind} != descriptor {}",
                        desc.mangled, a.name, a.kind
                    ));
                }
                check_summary(
                    &format!("{}.{}", desc.mangled, a.name),
                    a.summary,
                    &ta.summary,
                )?;
            }
            for m in desc.methods {
                let Some(tm) = self
                    .reg
                    .methods
                    .iter()
                    .find(|x| x.comp == raw.comp && x.name == m.name)
                else {
                    return err(format!(
                        "raw registrar differential: {} method {} absent from typed registrar",
                        desc.mangled, m.name
                    ));
                };
                if tm.family != m.family || tm.vis.map(|v| v.name()) != m.vis {
                    return err(format!(
                        "raw registrar differential: {}.{} family/vis mismatch",
                        desc.mangled, m.name
                    ));
                }
                match (&tm.latency, m.latency_kind) {
                    (None, None) => {}
                    (Some(info), Some(kind))
                        if info.cycles as u64 == m.latency_cycles
                            && info.kind.name() == kind => {}
                    _ => {
                        return err(format!(
                            "raw registrar differential: {}.{} latency mismatch",
                            desc.mangled, m.name
                        ));
                    }
                }
                check_summary(
                    &format!("{}.{}", desc.mangled, m.name),
                    m.summary,
                    &tm.summary,
                )?;
                check_summary(
                    &format!("{}.{} guard", desc.mangled, m.name),
                    m.guard_summary,
                    &tm.guard,
                )?;
            }
            for cf in desc.caller_fields {
                let count = self
                    .reg
                    .caller_fields
                    .iter()
                    .filter(|x| x.comp == raw.comp && x.name == cf.name)
                    .count() as u64;
                if count == 0 || (cf.elems != 0 && cf.elems != count) {
                    return err(format!(
                        "raw registrar differential: {}.{} caller elems typed {count} != descriptor {}",
                        desc.mangled, cf.name, cf.elems
                    ));
                }
            }
            let typed_probes: Vec<&str> = self
                .reg
                .probes
                .iter()
                .filter(|x| x.comp == raw.comp)
                .map(|x| x.name.as_str())
                .collect();
            let desc_probes: Vec<&str> =
                desc.probes.iter().map(|p| p.name).collect();
            if typed_probes.len() != desc_probes.len()
                || !desc_probes.iter().all(|p| typed_probes.contains(p))
            {
                return err(format!(
                    "raw registrar differential: {} probes typed {typed_probes:?} != descriptor {desc_probes:?}",
                    desc.mangled
                ));
            }
        }
        Ok(())
    }

    pub fn elaborate(&mut self) -> Result<(), ElabError> {
        if self.trace.is_some() {
            return err(
                "elaborate() while an FST trace is active; trace_finish() first".to_string(),
            );
        }
        self.check_raw_registration()?;
        self.install_raw_exec();
        self.install_raw_hooks();
        self.install_raw_probe_latency();
        self.install_raw_trace()?;
        self.check_bound_callers()?;
        self.bound_gen_checked = bound_caller_generation();
        self.sv_report = self.build_sv_report();
        self.binding_snapshot = self
            .reg
            .caller_fields
            .iter()
            .map(|cf| (cf.comp, cf.name.clone(), cf.elem, cf.state.target()))
            .collect();
        // Schedule ordering + elaboration checks are the
        // pure core in ratchet-derive::elab over summaries +
        // registration metadata (batch 5b/5c); this converts
        // the registrar/bindings into its input. The same
        // function runs in the frontend over model metadata,
        // so both schedules agree by construction.
        let input = self.elab_input();
        let out = ratchet_derive::elab::elaborate(&input).map_err(ElabError)?;
        self.node_names = out.node_names;
        self.parallel_plan = Some(Rc::new(
            out.parallel_plan
                .into_iter()
                .map(|s| match s {
                    ratchet_derive::elab::ElabPlanStep::Batch(b) => PlanStep::Batch(b),
                    ratchet_derive::elab::ElabPlanStep::External(i) => PlanStep::External(i),
                })
                .collect(),
        ));
        self.schedule = Some(
            out.order
                .into_iter()
                .map(|n| match n {
                    ratchet_derive::elab::ElabNode::Action(ai) => SchedNode::Action(ai),
                    ratchet_derive::elab::ElabNode::External(i) => SchedNode::External(i),
                })
                .collect(),
        );
        Ok(())
    }

    /// Convert registrar + bindings into the pure
    /// elaboration core's input.
    fn elab_input(&self) -> ratchet_derive::elab::ElabInput {
        use ratchet_derive::elab::*;
        fn summary(s: &Summary) -> ratchet_derive::DerivedSummary {
            let slot = |v: &[SlotRef]| -> Vec<ratchet_derive::SummarySlotRef> {
                v.iter()
                    .map(|r| ratchet_derive::SummarySlotRef {
                        field: r.field.clone(),
                        elem: match r.elem {
                            Elem::Whole => ratchet_derive::SummaryElem::Whole,
                            Elem::Index(i) => ratchet_derive::SummaryElem::Index(i),
                            Elem::Family => ratchet_derive::SummaryElem::Family,
                        },
                    })
                    .collect()
            };
            ratchet_derive::DerivedSummary {
                valid_tests: slot(&s.valid_tests),
                peeks: slot(&s.peeks),
                consumed_tests: slot(&s.consumed_tests),
                control_tests: slot(&s.control_tests),
                batch_pushes: slot(&s.batch_pushes),
                batch_checks: Vec::new(),
                set_writes: slot(&s.set_writes),
                consume_writes: slot(&s.consume_writes),
                payload_writes: slot(&s.payload_writes),
                takes: slot(&s.takes),
                gets: slot(&s.gets),
                field_reads: s.field_reads.clone(),
                const_reads: s.const_reads.clone(),
                field_writes: s.field_writes.clone(),
                helper_mut: s.helper_mut.clone(),
                helper_ref: s.helper_ref.clone(),
                helper_mut_fields: slot(&s.helper_mut_fields),
                helper_writes: slot(&s.helper_writes),
                helper_calls: Vec::new(),
                calls: s
                    .calls
                    .iter()
                    .map(|c| ratchet_derive::SummaryCallSite {
                        caller_field: c.caller_field.clone(),
                        elem: match c.elem {
                            Elem::Whole => ratchet_derive::SummaryElem::Whole,
                            Elem::Index(i) => ratchet_derive::SummaryElem::Index(i),
                            Elem::Family => ratchet_derive::SummaryElem::Family,
                        },
                        form: match c.form {
                            CallForm::Call => "Call".to_string(),
                            CallForm::TryCall => "TryCall".to_string(),
                            CallForm::Rdy => "Rdy".to_string(),
                            CallForm::RespValid => "RespValid".to_string(),
                            CallForm::Resp => "Resp".to_string(),
                        },
                    })
                    .collect(),
                consume_before_set: slot(&s.consume_before_set),
                ghost_updates: Vec::new(),
                probe_updates: Vec::new(),
            }
        }
        fn contract(c: &ContractInfo) -> ratchet_derive::ContractRegistration {
            let b = &c.bound;
            let mut bound: Vec<(String, String)> = Vec::new();
            if let Some(v) = b.vis {
                bound.push(("vis".to_string(), v.name().to_string()));
            }
            for (key, val) in [
                ("sets", b.max_sets),
                ("consumes", b.max_consumes),
                ("payload", b.max_payload_writes),
                ("valid", b.max_valid_tests),
                ("peeks", b.max_peeks),
                ("consumed", b.max_consumed_tests),
                ("control", b.max_control_tests),
                ("pushes", b.max_batch_pushes),
                ("gets", b.max_gets),
                ("takes", b.max_takes),
                ("field_reads", b.max_field_reads),
                ("field_writes", b.max_field_writes),
                ("calls", b.max_calls),
                ("reads", b.max_reads),
                ("writes", b.max_writes),
            ] {
                if let Some(v) = val {
                    bound.push((key.to_string(), v.to_string()));
                }
            }
            ratchet_derive::ContractRegistration {
                interface: c.interface.clone(),
                method: c.method.clone(),
                bound,
            }
        }
        fn declared(d: &DeclaredSummary) -> ElabDeclared {
            ElabDeclared {
                set_writes: d.set_writes.clone(),
                consume_writes: d.consume_writes.clone(),
                payload_writes: d.payload_writes.clone(),
                reads: d.reads.clone(),
            }
        }
        fn target(t: &Target) -> ElabTarget {
            ElabTarget {
                sim: t.sim,
                comp: t.comp,
                method: t.method.clone(),
                index: t.index,
            }
        }
        ElabInput {
            sim_id: self.id,
            comps: self
                .reg
                .comps
                .iter()
                .map(|c| ElabComp {
                    name: c.name.clone(),
                    synth: match c.synth {
                        SynthClass::None => "none".to_string(),
                        SynthClass::Synth => "synth".to_string(),
                        SynthClass::Blackbox => "blackbox".to_string(),
                    },
                    fields: c
                        .fields
                        .iter()
                        .map(|f| ElabField {
                            name: f.name.clone(),
                            class: match f.class {
                                FieldClass::State => "state",
                                FieldClass::Pending => "pending",
                                FieldClass::Next => "next",
                                FieldClass::Caller => "caller",
                                FieldClass::Plain => "plain",
                                FieldClass::Probe => "probe",
                                FieldClass::Ghost => "ghost",
                                FieldClass::Latency => "latency",
                            }
                            .to_string(),
                            vis: f.vis.map(|v| v.name().to_string()),
                            shape_len: f.shape.len(),
                            single: f.shape.is_single(),
                            batch: f.batch,
                            handle: f.handle,
                            embedded: f
                                .embedded
                                .iter()
                                .map(|e| match e {
                                    EmbeddedRef::Component(ty) => {
                                        ElabEmbedded::Component(ty.clone())
                                    }
                                    EmbeddedRef::Handle { sim, comp } => ElabEmbedded::Handle {
                                        sim: *sim,
                                        comp: *comp,
                                    },
                                })
                                .collect(),
                        })
                        .collect(),
                    interfaces: c.interfaces.iter().map(contract).collect(),
                })
                .collect(),
            actions: self
                .reg
                .actions
                .iter()
                .map(|a| ElabAction {
                    comp: a.comp,
                    name: a.name.clone(),
                    kind: match a.kind {
                        ActionKind::Once => "once".to_string(),
                        ActionKind::Commit => "commit".to_string(),
                    },
                    summary: summary(&a.summary),
                })
                .collect(),
            methods: self
                .reg
                .methods
                .iter()
                .map(|m| ElabMethod {
                    comp: m.comp,
                    name: m.name.clone(),
                    summary: summary(&m.summary),
                    guard: summary(&m.guard),
                    vis: m.vis.map(|v| v.name().to_string()),
                    family: m.family,
                    latency: m.latency.map(|l| (l.cycles, l.kind.name().to_string())),
                })
                .collect(),
            caller_fields: self
                .reg
                .caller_fields
                .iter()
                .map(|cf| ElabCallerField {
                    comp: cf.comp,
                    name: cf.name.clone(),
                    elem: cf.elem,
                    target: cf.state.target().as_ref().map(target),
                    declared: cf.state.declared().as_ref().map(declared),
                    contract: cf.state.contract().as_ref().map(contract),
                })
                .collect(),
            externals: self.externals.iter().map(target).collect(),
            external_declared: self
                .external_states
                .iter()
                .map(|s| s.declared().as_ref().map(declared))
                .collect(),
            witnesses: self.witnesses.clone(),
            seed: self.seed,
        }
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
        self.trace_refresh_gate();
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
        // Latency units advance at the tick boundary (end of
        // ONCE, serial, outside the DAG): an accept in cycle t
        // is resp_valid during cycle t + N.
        for rec in &self.reg.latencies {
            (rec.advance)();
        }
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
        self.trace_refresh_gate();
        // Reset clears every held probe force (Q7): error
        // injection does not persist across reinitialization;
        // re-force after reset if wanted.
        for rec in &self.reg.probes {
            (rec.clear_force)();
        }
        for rec in &self.reg.latencies {
            (rec.clear)();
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
            // Descriptor trace sections (batch 10c):
            // describe + sample from the table, vec
            // counts frozen here at trace start.
            let raw = self
                .raw_comps
                .iter()
                .find(|r| r.comp == ci && !r.desc.trace_fields.is_empty());
            let mut comp_field_defs = Vec::new();
            for f in &comp.trace_fields {
                let start = defs.len();
                match raw {
                    Some(raw) => {
                        let sections: Vec<&'static crate::RawTraceField> = raw
                            .desc
                            .trace_fields
                            .iter()
                            .filter(|sec| sec.name == f.name)
                            .collect();
                        let mut frozen: Vec<(&'static crate::RawTraceField, Vec<u64>)> =
                            Vec::new();
                        for sec in sections {
                            let counts = crate::trace::raw_section_counts(
                                sec,
                                raw.instance,
                            );
                            crate::trace::raw_section_describe(
                                sec,
                                &comp_paths[ci],
                                &counts,
                                &mut defs,
                            );
                            frozen.push((sec, counts));
                        }
                        let instance = raw.instance;
                        field_samples.push(Rc::new(move |out: &mut Vec<TraceLeaf>| {
                            for (sec, counts) in &frozen {
                                crate::trace::raw_section_sample(
                                    sec, instance, counts, out,
                                );
                            }
                        }));
                    }
                    None => {
                        let mut p = comp_paths[ci].clone();
                        (f.describe)(&mut p, &mut defs);
                        field_samples.push(f.sample.clone());
                    }
                }
                comp_field_defs.push((
                    f.name.clone(),
                    f.class,
                    defs[start..].to_vec(),
                ));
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
            // Descriptor method leaf tables (batch 10c)
            // describe arg/ret/resp when present.
            let md = self
                .raw_comps
                .iter()
                .find(|r| r.comp == t.comp)
                .and_then(|r| r.desc.methods.iter().find(|m| m.name == t.method));
            let (arg_widths, ret_widths) = match cell.and_then(|c| c.trace_describe()) {
                Some((arg_describe, ret_describe)) => {
                    let mut arg_defs = Vec::new();
                    match md.filter(|m| !m.arg_leaves.is_empty()) {
                        Some(m) => crate::trace::raw_leaves_describe(
                            m.arg_leaves,
                            &p,
                            &[],
                            &mut arg_defs,
                        ),
                        None => {
                            let mut ap = p.clone();
                            arg_describe(&mut ap, &mut arg_defs);
                        }
                    }
                    let arg_widths: Vec<u32> =
                        arg_defs.iter().map(|d| d.width).collect();
                    signals.extend(arg_defs.into_iter().map(|def| InterfaceSignal {
                        part: InterfacePart::Arg,
                        def,
                    }));
                    let mut ret_defs = Vec::new();
                    match md.filter(|m| !m.ret_leaves.is_empty()) {
                        Some(m) => crate::trace::raw_leaves_describe(
                            m.ret_leaves,
                            &p,
                            &[],
                            &mut ret_defs,
                        ),
                        None => {
                            let mut rp = p.clone();
                            ret_describe(&mut rp, &mut ret_defs);
                        }
                    }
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
            let mut resp_valid = false;
            if let Some(lt) = cell.and_then(|c| c.latency_trace()) {
                let mut rv_defs = Vec::new();
                let mut rp = p.clone();
                (lt.resp_valid_describe)(&mut rp, &mut rv_defs);
                resp_valid = true;
                signals.extend(rv_defs.into_iter().map(|def| InterfaceSignal {
                    part: InterfacePart::RespValid,
                    def,
                }));
                let mut resp_defs = Vec::new();
                match md.filter(|m| !m.resp_leaves.is_empty()) {
                    Some(m) => crate::trace::raw_leaves_describe(
                        m.resp_leaves,
                        &p,
                        &[],
                        &mut resp_defs,
                    ),
                    None => {
                        let mut rp = p.clone();
                        (lt.resp_describe)(&mut rp, &mut resp_defs);
                    }
                }
                signals.extend(resp_defs.into_iter().map(|def| InterfaceSignal {
                    part: InterfacePart::Resp,
                    def,
                }));
            }
            defs.extend(signals.iter().map(|sig| sig.def.clone()));
            interfaces.push(IfaceLayout {
                target: t.clone(),
                signals,
                arg_widths,
                ret_widths,
                resp_valid,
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

    /// Enable/disable one probe layer (§1). Layers are enabled
    /// by default; disabling stops end-of-tick sampling (the
    /// computed-expr evaluation cost; handle values stay stale)
    /// and skips stateful-probe `probe!(..)` updates whole
    /// (right-hand side not evaluated; the accumulator keeps
    /// its value). An undeclared layer name is a named error
    /// listing the registry — a typo must not silently disable
    /// nothing.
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
                    .downcast::<crate::probe::ProbeCell<T>>()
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
                    .downcast::<crate::probe::ProbeCell<T>>()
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
                    rec.state,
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
            // Stateful probes are not sampled: the accumulator
            // value is maintained by `probe!(..)` updates at
            // their program points (and reset to the default on
            // a reset tick), never overwritten end-of-tick.
            if !rec.state && *self.layers.get(&rec.layer).unwrap_or(&true) {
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
                    latency: m.latency,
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
                        state: rec.state,
                    }
                })
                .collect(),
            layers: self.layers(),
            compose_edges: self.compose_edges.clone(),
        }
    }

    /// Record one settled composition edge (§14) for the design
    /// snapshot / KDB listing. Called by ratchet-compose at
    /// elaborate time, once per settled bind/boundary; designs
    /// elaborated without composition record none.
    pub fn record_compose_edge(&mut self, edge: crate::design::ComposeEdgeSnapshot) {
        self.compose_edges.push(edge);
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
    /// Start dumping an FST waveform to `path` with explicit trace options.
    pub fn trace_fst_with_options(
        &mut self,
        path: impl AsRef<Path>,
        exclude: &[&str],
        options: FstTraceOptions,
    ) -> std::io::Result<()> {
        self.trace_fst_filtered_inner(path, exclude, options.two_state_non_enum)
    }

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
        self.trace_fst_filtered_inner(path, exclude, true)
    }

    fn trace_fst_filtered_inner(
        &mut self,
        path: impl AsRef<Path>,
        exclude: &[&str],
        two_state_non_enum: bool,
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

        let gate: TraceGate = Rc::new(Cell::new(self.trace_effective(self.cycle)));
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
            let lt = cell.and_then(|c| c.latency_trace());
            interfaces.push(IfaceTrace {
                capture,
                rdy_fn: cell.and_then(|c| c.rdy_fn()),
                arg_widths: iface.arg_widths.clone(),
                ret_widths: iface.ret_widths.clone(),
                resp_valid: iface.resp_valid,
                resp_valid_sample: lt.as_ref().map(|l| l.resp_valid_sample.clone()),
                resp_sample: lt.as_ref().map(|l| l.resp_sample.clone()),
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
                TraceKind::Enum => FstVarType::Enum,
                TraceKind::Bit => FstVarType::Bit,
                TraceKind::Signed => {
                    if two_state_non_enum {
                        FstVarType::Bit
                    } else {
                        FstVarType::LongInt
                    }
                }
                TraceKind::Logic => {
                    if two_state_non_enum {
                        FstVarType::Bit
                    } else {
                        FstVarType::Logic
                    }
                }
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
        self.trace_refresh_gate();
    }

    /// Declarative ROI: dump only cycles in `[start_cycle, stop_cycle)`
    /// (stop is the first cycle NOT dumped), composing with
    /// [`Sim::trace_enable`] as AND. May be set before `trace_fst` or
    /// changed mid-run (applies to cycles not yet ticked; timestamps
    /// jump across excluded spans, signals hold across the gap).
    /// Replaces any windows set earlier; [`Sim::trace_range_clear`]
    /// restores unrestricted dumping. Outside the window no samples
    /// are taken and no call strobes captured, so ROI dumping saves
    /// both file size and per-cycle sampling cost. (FST artifact: an
    /// initial all-x frame at the trace-start timestamp precedes the
    /// first ROI sample; no sampled values appear outside the ROI.)
    pub fn trace_range(&mut self, start_cycle: u64, stop_cycle: u64) {
        self.trace_set_ranges(&[(start_cycle, stop_cycle)]);
    }

    /// Multiple ROI windows, each `[start, stop)`; overlapping or
    /// adjacent windows merge. Empty slice = unrestricted.
    pub fn trace_set_ranges(&mut self, ranges: &[(u64, u64)]) {
        let mut rs: Vec<(u64, u64)> = ranges.to_vec();
        for &(start, stop) in &rs {
            assert!(
                start < stop,
                "trace_range: start_cycle {start} must be < stop_cycle {stop} \
                 (window is [start, stop); use trace_range_clear() for unrestricted)"
            );
        }
        rs.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(rs.len());
        for (start, stop) in rs {
            match merged.last_mut() {
                Some((_, last_stop)) if start <= *last_stop => {
                    *last_stop = (*last_stop).max(stop);
                }
                _ => merged.push((start, stop)),
            }
        }
        self.trace_ranges = merged;
        self.trace_refresh_gate();
    }

    /// Remove all ROI windows: dump every cycle (subject to
    /// [`Sim::trace_enable`]).
    pub fn trace_range_clear(&mut self) {
        self.trace_ranges.clear();
        self.trace_refresh_gate();
    }

    /// Current normalized ROI windows; empty = unrestricted.
    pub fn trace_ranges(&self) -> &[(u64, u64)] {
        &self.trace_ranges
    }

    /// Apply an ROI spec string: `start:stop[,start:stop...]`, each
    /// window `[start, stop)`; either bound may be omitted (`100:`
    /// to end of run, `:200` from cycle 0). Whitespace tolerated;
    /// overlapping windows merge. Empty spec clears the ROI.
    /// Returns a named error on malformed input, leaving the
    /// previous windows untouched.
    pub fn trace_ranges_from_spec(&mut self, spec: &str) -> Result<(), String> {
        let ranges = parse_trace_range_spec(spec)?;
        self.trace_set_ranges(&ranges);
        Ok(())
    }

    /// Apply `$RATCHET_TRACE_RANGE` (same syntax as
    /// [`Sim::trace_ranges_from_spec`]) if set. `Ok(true)` = applied,
    /// `Ok(false)` = variable unset. Call before or after `trace_fst`.
    pub fn trace_range_from_env(&mut self) -> Result<bool, String> {
        match std::env::var("RATCHET_TRACE_RANGE") {
            Ok(spec) => {
                self.trace_ranges_from_spec(&spec)
                    .map_err(|e| format!("RATCHET_TRACE_RANGE: {e}"))?;
                Ok(true)
            }
            Err(std::env::VarError::NotPresent) => Ok(false),
            Err(e) => Err(format!("RATCHET_TRACE_RANGE: {e}")),
        }
    }

    /// CLI helper: apply `--trace-range=SPEC` or `--trace-range SPEC`
    /// from `args` if present, else fall back to
    /// `$RATCHET_TRACE_RANGE`. `Ok(true)` = a range was applied.
    pub fn trace_range_from_env_or_args<I, S>(&mut self, args: I) -> Result<bool, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let arg = arg.as_ref();
            if let Some(spec) = arg.strip_prefix("--trace-range=") {
                self.trace_ranges_from_spec(spec)?;
                return Ok(true);
            }
            if arg == "--trace-range" {
                let spec = it
                    .next()
                    .ok_or_else(|| "--trace-range needs a SPEC argument".to_string())?;
                self.trace_ranges_from_spec(spec.as_ref())?;
                return Ok(true);
            }
        }
        self.trace_range_from_env()
    }

    /// Is `cycle` inside the ROI (or unrestricted)?
    fn trace_in_range(&self, cycle: u64) -> bool {
        self.trace_ranges.is_empty()
            || self
                .trace_ranges
                .iter()
                .any(|&(start, stop)| start <= cycle && cycle < stop)
    }

    /// Effective capture/sample gate for `cycle`: enable AND ROI.
    fn trace_effective(&self, cycle: u64) -> bool {
        self.trace_gate && self.trace_in_range(cycle)
    }

    /// Mirror the effective gate for the upcoming cycle into the
    /// active trace's call-capture gate. Refreshed at tick/reset
    /// start and whenever enable/range changes between ticks, so
    /// call strobes are captured exactly in dumped cycles.
    fn trace_refresh_gate(&self) {
        if let Some(ts) = &self.trace {
            ts.gate
                .set(ts.error.is_none() && self.trace_effective(self.cycle));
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
        let effective = self.trace_effective(cycle);
        let Some(ts) = &mut self.trace else {
            return;
        };
        if ts.error.is_some() || !effective {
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
            if iface.resp_valid {
                let v = iface.resp_valid_sample.as_ref().map(|f| f()).unwrap_or(false);
                leaves.push(leaf_bool(v));
            }
            if let Some(sample) = &iface.resp_sample {
                sample(&mut leaves);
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

/// Parse an ROI spec: `start:stop[,start:stop...]`, windows
/// `[start, stop)`, either bound omittable (`100:`, `:200`).
/// Empty spec parses to no windows (unrestricted).
pub fn parse_trace_range_spec(spec: &str) -> Result<Vec<(u64, u64)>, String> {
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (start_s, stop_s) = part
            .split_once(':')
            .ok_or_else(|| format!("trace range {part:?}: expected start:stop"))?;
        let parse_bound = |s: &str, default: u64| -> Result<u64, String> {
            let s = s.trim();
            if s.is_empty() {
                Ok(default)
            } else {
                s.parse::<u64>()
                    .map_err(|_| format!("trace range {part:?}: bad cycle number {s:?}"))
            }
        };
        let start = parse_bound(start_s, 0)?;
        let stop = parse_bound(stop_s, u64::MAX)?;
        if start >= stop {
            return Err(format!(
                "trace range {part:?}: start {start} must be < stop {stop} ([start, stop))"
            ));
        }
        ranges.push((start, stop));
    }
    Ok(ranges)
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

#[cfg(test)]
mod sim_size_tests {
    #[test]
    fn comp_handle_16_8_arena_entry() {
        assert_eq!(std::mem::size_of::<super::CompHandle<u64>>(), 16);
        assert_eq!(std::mem::align_of::<super::CompHandle<u64>>(), 8);
        assert_eq!(std::mem::offset_of!(super::CompEntry<u64>, instance), 0);
        assert_eq!(std::mem::offset_of!(super::CompEntry<u64>, sim), 8);
        assert_eq!(std::mem::offset_of!(super::CompEntry<u64>, id), 16);
        assert_eq!(std::mem::offset_of!(super::CompEntry<u64>, descriptor), 24);
        assert_eq!(std::mem::offset_of!(super::CompEntry<u64>, epoch), 32);
    }

    #[test]
    fn sim_size_within_frontend_approx() {
        assert!(
            std::mem::size_of::<super::Sim>() <= 2048,
            "Sim size {} exceeds frontend approx_size 2048",
            std::mem::size_of::<super::Sim>()
        );
    }
}
