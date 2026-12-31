//! Async tick executor, component phases, objections (MVP spec
//! §3–§4, grill G1/G2).
//!
//! Tasks are futures polled cooperatively on one thread. Free tasks
//! (sequences, monitors, consumers) poll between ticks in spawn
//! order. Interface tasks (drivers) poll only inside their
//! interface's `tick_parts` closure, at its schedule position, so
//! `rdy`/`call`/`try_call` keep same-cycle semantics. When every
//! free task is blocked, the executor advances one tick. Wake order
//! depends only on spawn order and cycle count: runs are
//! deterministic and seed-reproducible.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use ratchet::{ExternalId, Sim};

use crate::report::{Knobs, Report, Severity};
use crate::stimulus::Rng;

thread_local! {
    /// Monotonic progress counter for executor quiescence: bumped
    /// by TLM/scoreboard/spawn/objection primitives whenever state
    /// another task might be waiting on changes. Single-threaded
    /// executor, so a thread-local is exact.
    static PROGRESS_SEQ: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn note_progress() {
    PROGRESS_SEQ.with(|c| c.set(c.get() + 1));
}

fn progress_seq() -> u64 {
    PROGRESS_SEQ.with(|c| c.get())
}

/// UVM runtime sub-phases, in order. Each phase ends when the
/// objections raised *in that phase* drain; `Component::run`
/// is the Main phase. Long-lived drivers/monitors should spawn
/// in an early phase (e.g. PreReset) so sequences in Configure
/// can use them; drivers spawned in `run` exist from Main on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RuntimePhase {
    PreReset,
    Reset,
    PostReset,
    PreConfigure,
    Configure,
    PostConfigure,
    PreMain,
    Main,
    PostMain,
    PreShutdown,
    Shutdown,
    PostShutdown,
}

impl RuntimePhase {
    pub const ALL: [RuntimePhase; 12] = [
        RuntimePhase::PreReset,
        RuntimePhase::Reset,
        RuntimePhase::PostReset,
        RuntimePhase::PreConfigure,
        RuntimePhase::Configure,
        RuntimePhase::PostConfigure,
        RuntimePhase::PreMain,
        RuntimePhase::Main,
        RuntimePhase::PostMain,
        RuntimePhase::PreShutdown,
        RuntimePhase::Shutdown,
        RuntimePhase::PostShutdown,
    ];

    pub fn name(&self) -> &'static str {
        match self {
            RuntimePhase::PreReset => "pre_reset",
            RuntimePhase::Reset => "reset",
            RuntimePhase::PostReset => "post_reset",
            RuntimePhase::PreConfigure => "pre_configure",
            RuntimePhase::Configure => "configure",
            RuntimePhase::PostConfigure => "post_configure",
            RuntimePhase::PreMain => "pre_main",
            RuntimePhase::Main => "main",
            RuntimePhase::PostMain => "post_main",
            RuntimePhase::PreShutdown => "pre_shutdown",
            RuntimePhase::Shutdown => "shutdown",
            RuntimePhase::PostShutdown => "post_shutdown",
        }
    }

    fn index(&self) -> usize {
        RuntimePhase::ALL.iter().position(|p| p == self).unwrap()
    }
}

// ---------- objections ----------

struct ObjectionState {
    next_id: usize,
    holders: Vec<(usize, String, String, u64, RuntimePhase)>, // id, path, why, since, phase
    trace: Vec<String>,
}

/// RAII objection guard: dropping it drops the objection, so an
/// objection cannot be leaked by forgetting a matching drop call.
pub struct ObjectionGuard {
    inner: Rc<CtxInner>,
    id: usize,
    path: String,
    why: String,
}

impl Drop for ObjectionGuard {
    fn drop(&mut self) {
        let cycle = self.inner.cycle.get();
        let mut obj = self.inner.objections.borrow_mut();
        obj.holders.retain(|(id, _, _, _, _)| *id != self.id);
        let left = obj.holders.len();
        obj.trace.push(format!(
            "[{cycle:>8}] drop  [{}] {} ({left} left)",
            self.path, self.why
        ));
    }
}

// ---------- tasks ----------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Home {
    Free,
    Interface(ExternalId),
}

struct Task {
    id: usize,
    name: String,
    home: Home,
    fut: Option<Pin<Box<dyn Future<Output = ()>>>>,
    done: bool,
}

/// Report catcher action (uvm_report_catcher): applied to the
/// first registered pattern matching the message substring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatchAction {
    Suppress,
    Downgrade,
    Upgrade,
    SetSeverity(Severity),
}

pub(crate) struct CtxInner {
    report: RefCell<Report>,
    catchers: RefCell<Vec<(String, CatchAction)>>,
    knobs: RefCell<Knobs>,
    objections: RefCell<ObjectionState>,
    cycle: Cell<u64>,
    tasks: RefCell<Vec<Task>>,
    next_task: Cell<usize>,
    current_task: Cell<Option<usize>>,
    waits: RefCell<HashMap<usize, String>>,
    last_progress_cycle: Cell<u64>,
    seed: u64,
    phase: Cell<RuntimePhase>,
    jump: Cell<Option<RuntimePhase>>,
}

/// Testbench context handle: reporting, knobs, objections, spawning,
/// cycle waits. Cheap to clone; each clone carries a component path
/// used in reports. Single-threaded (`Rc`), matching `Sim`.
#[derive(Clone)]
pub struct Ctx {
    inner: Rc<CtxInner>,
    path: String,
}

impl Ctx {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn with_path(&self, path: &str) -> Ctx {
        Ctx {
            inner: self.inner.clone(),
            path: path.to_string(),
        }
    }

    pub fn child(&self, name: &str) -> Ctx {
        let path = if self.path.is_empty() {
            name.to_string()
        } else {
            format!("{}.{}", self.path, name)
        };
        Ctx {
            inner: self.inner.clone(),
            path,
        }
    }

    pub fn cycle(&self) -> u64 {
        self.inner.cycle.get()
    }

    pub fn seed(&self) -> u64 {
        self.inner.seed
    }

    /// Current runtime sub-phase.
    pub fn phase(&self) -> RuntimePhase {
        self.inner.phase.get()
    }

    /// Jump to `phase` (uvm_phase::jump): all live tasks are
    /// cancelled, all objections cleared, and execution re-enters
    /// at the target phase, calling `runtime_phase` (and `run`
    /// at Main) again. Components must therefore be restartable:
    /// spawn drivers/monitors per phase entry, not once. The
    /// classic use is hw_reset_test: Main jumps back to Reset.
    /// Jumps are capped by `RunConfig::max_phase_jumps`.
    pub fn jump_to(&self, phase: RuntimePhase) {
        self.info(format!(
            "phase jump: {} -> {}",
            self.phase().name(),
            phase.name()
        ));
        self.inner.jump.set(Some(phase));
        note_progress();
    }

    /// Named RNG stream forked from the master seed. Unscoped:
    /// two components asking for the same stream name get the
    /// identical stream. Prefer [`Ctx::rng_scoped`] inside
    /// composed sub-envs.
    pub fn rng(&self, stream: &str) -> Rng {
        Rng::new(self.inner.seed).fork(stream)
    }

    /// Path-scoped RNG stream: forked by `<ctx.path>/<stream>`,
    /// so same-named agents/sequences in different sub-envs draw
    /// independent stimulus from the one master seed, and adding
    /// a sibling sub-env does not reshuffle existing streams.
    /// Sequence and agent helpers use this form.
    pub fn rng_scoped(&self, stream: &str) -> Rng {
        Rng::new(self.inner.seed).fork(&format!("{}/{stream}", self.path))
    }

    // ----- reporting -----

    /// Register a report catcher: messages containing `pattern`
    /// get `action` applied (first matching catcher wins).
    /// Downgrading a known-benign error to a warning is the
    /// classic use; suppressions are counted in the report.
    pub fn catch_report(&self, pattern: &str, action: CatchAction) {
        self.inner
            .catchers
            .borrow_mut()
            .push((pattern.to_string(), action));
    }

    fn record(&self, severity: Severity, level: u8, msg: String) {
        let action = self
            .inner
            .catchers
            .borrow()
            .iter()
            .find(|(pattern, _)| msg.contains(pattern.as_str()))
            .map(|(_, action)| *action);
        let severity = match action {
            None => severity,
            Some(CatchAction::Suppress) => {
                self.inner.report.borrow_mut().note_suppressed();
                return;
            }
            Some(CatchAction::Downgrade) => match severity {
                Severity::Fatal => Severity::Error,
                Severity::Error => Severity::Warning,
                Severity::Warning => Severity::Info,
                Severity::Info => Severity::Info,
            },
            Some(CatchAction::Upgrade) => match severity {
                Severity::Info => Severity::Warning,
                Severity::Warning => Severity::Error,
                Severity::Error => Severity::Fatal,
                Severity::Fatal => Severity::Fatal,
            },
            Some(CatchAction::SetSeverity(s)) => s,
        };
        self.inner
            .report
            .borrow_mut()
            .record(self.cycle(), severity, level, &self.path, msg);
    }

    pub fn info(&self, msg: impl Into<String>) {
        self.record(Severity::Info, 1, msg.into());
    }

    pub fn info_v(&self, level: u8, msg: impl Into<String>) {
        self.record(Severity::Info, level, msg.into());
    }

    pub fn warning(&self, msg: impl Into<String>) {
        self.record(Severity::Warning, 0, msg.into());
    }

    pub fn error(&self, msg: impl Into<String>) {
        self.record(Severity::Error, 0, msg.into());
    }

    pub fn fatal(&self, msg: impl Into<String>) {
        self.record(Severity::Fatal, 0, msg.into());
    }

    // ----- knobs -----

    pub fn knob_u64(&self, name: &str, default: u64) -> u64 {
        match self.inner.knobs.borrow_mut().get_u64(name, default) {
            Ok(v) => v,
            Err(e) => {
                self.error(e);
                default
            }
        }
    }

    pub fn knob_i64(&self, name: &str, default: i64) -> i64 {
        match self.inner.knobs.borrow_mut().get_i64(name, default) {
            Ok(v) => v,
            Err(e) => {
                self.error(e);
                default
            }
        }
    }

    pub fn knob_bool(&self, name: &str, default: bool) -> bool {
        match self.inner.knobs.borrow_mut().get_bool(name, default) {
            Ok(v) => v,
            Err(e) => {
                self.error(e);
                default
            }
        }
    }

    pub fn knob_str(&self, name: &str, default: &str) -> String {
        match self.inner.knobs.borrow_mut().get_str(name, default) {
            Ok(v) => v,
            Err(e) => {
                self.error(e);
                default.to_string()
            }
        }
    }

    fn scoped_name(&self, name: &str) -> String {
        if self.path.is_empty() {
            return name.to_string();
        }
        let scoped = format!("{}.{}", self.path, name);
        if self.inner.knobs.borrow().is_set(&scoped) {
            scoped
        } else {
            name.to_string()
        }
    }

    /// Knob lookup preferring `<component.path>.<name>` over the
    /// flat `<name>`: per-instance override without config_db.
    pub fn knob_u64_scoped(&self, name: &str, default: u64) -> u64 {
        self.knob_u64(&self.scoped_name(name), default)
    }

    pub fn knob_bool_scoped(&self, name: &str, default: bool) -> bool {
        self.knob_bool(&self.scoped_name(name), default)
    }

    pub fn knob_str_scoped(&self, name: &str, default: &str) -> String {
        self.knob_str(&self.scoped_name(name), default)
    }

    // ----- objections -----

    pub fn raise_objection(&self, why: &str) -> ObjectionGuard {
        let mut obj = self.inner.objections.borrow_mut();
        let id = obj.next_id;
        obj.next_id += 1;
        obj.holders.push((
            id,
            self.path.clone(),
            why.to_string(),
            self.cycle(),
            self.inner.phase.get(),
        ));
        let held = obj.holders.len();
        obj.trace.push(format!(
            "[{:>8}] raise [{}] {} ({held} held)",
            self.cycle(),
            self.path,
            why
        ));
        ObjectionGuard {
            inner: self.inner.clone(),
            id,
            path: self.path.clone(),
            why: why.to_string(),
        }
    }

    pub fn objection_count(&self) -> usize {
        self.inner.objections.borrow().holders.len()
    }

    /// Raise/drop history, for debugging why a test ended (or
    /// did not). Also appended to the final report.
    pub fn objection_trace(&self) -> Vec<String> {
        self.inner.objections.borrow().trace.clone()
    }

    // ----- spawning -----

    fn spawn_inner(&self, name: &str, home: Home, fut: Pin<Box<dyn Future<Output = ()>>>) {
        let id = self.inner.next_task.get();
        self.inner.next_task.set(id + 1);
        let full = if self.path.is_empty() {
            name.to_string()
        } else {
            format!("{}.{}", self.path, name)
        };
        note_progress();
        self.inner.tasks.borrow_mut().push(Task {
            id,
            name: full,
            home,
            fut: Some(fut),
            done: false,
        });
    }

    /// Spawn a free task (sequence, monitor, consumer): polled
    /// between ticks in spawn order.
    pub fn spawn(&self, name: &str, fut: impl Future<Output = ()> + 'static) {
        self.spawn_inner(name, Home::Free, Box::pin(fut));
    }

    /// Spawn an interface task (driver): polled only inside the
    /// given external interface's `tick_parts` part, once per tick.
    pub fn spawn_interface(
        &self,
        name: &str,
        ext: ExternalId,
        fut: impl Future<Output = ()> + 'static,
    ) {
        self.spawn_inner(name, Home::Interface(ext), Box::pin(fut));
    }

    // ----- waits -----

    /// Suspend until the task's next polling point in a later cycle.
    pub fn next_cycle(&self) -> NextCycle {
        NextCycle {
            inner: self.inner.clone(),
            target: self.cycle() + 1,
        }
    }

    pub fn wait_cycles(&self, n: u64) -> NextCycle {
        NextCycle {
            inner: self.inner.clone(),
            target: self.cycle() + n.max(1),
        }
    }

    /// Wrap a future with a wait label for the deadlock report.
    pub fn labeled<F: Future>(&self, label: impl Into<String>, fut: F) -> Labeled<F> {
        Labeled {
            inner: self.inner.clone(),
            label: label.into(),
            fut,
        }
    }

    /// Record forward progress (item handoff, tap event consumed);
    /// the deadlock report names the last progress cycle.
    pub fn mark_progress(&self) {
        self.inner.last_progress_cycle.set(self.cycle());
        note_progress();
    }
}

/// Future returned by [`Ctx::next_cycle`] / [`Ctx::wait_cycles`].
pub struct NextCycle {
    inner: Rc<CtxInner>,
    target: u64,
}

impl Future for NextCycle {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if self.inner.cycle.get() >= self.target {
            Poll::Ready(())
        } else {
            if let Some(id) = self.inner.current_task.get() {
                self.inner
                    .waits
                    .borrow_mut()
                    .insert(id, format!("next_cycle (until cycle {})", self.target));
            }
            Poll::Pending
        }
    }
}

/// Future wrapper recording a wait label while pending.
pub struct Labeled<F> {
    inner: Rc<CtxInner>,
    label: String,
    fut: F,
}

impl<F: Future> Future for Labeled<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        // SAFETY: fut is structurally pinned; we never move it out.
        let this = unsafe { self.get_unchecked_mut() };
        match unsafe { Pin::new_unchecked(&mut this.fut) }.poll(cx) {
            Poll::Ready(v) => Poll::Ready(v),
            Poll::Pending => {
                if let Some(id) = this.inner.current_task.get() {
                    this.inner.waits.borrow_mut().insert(id, this.label.clone());
                }
                Poll::Pending
            }
        }
    }
}

// ---------- components & phases ----------

/// Child registration during `build`.
pub struct Children {
    items: Vec<(String, Box<dyn Component>)>,
}

impl Children {
    pub fn add(&mut self, name: &str, comp: impl Component + 'static) {
        self.items.push((name.to_string(), Box::new(comp)));
    }

    pub fn add_boxed(&mut self, name: &str, comp: Box<dyn Component>) {
        self.items.push((name.to_string(), comp));
    }
}

/// A testbench component. All phases default to no-op; write only
/// what you use. `run` spawns the component's async tasks through
/// `ctx` (drivers via `spawn_interface`, sequences/monitors via
/// `spawn`); the executor then runs them to objection drain.
/// Variation points are generic parameters or `Box<dyn …>` slots
/// declared by the env author (G2) — there is no factory.
pub trait Component {
    fn build(&mut self, _ctx: &Ctx, _children: &mut Children) {}
    fn connect(&mut self, _ctx: &Ctx) {}
    /// Runtime sub-phase entry (all except Main, which is
    /// `run`). Spawn this phase's sequences here; the phase ends
    /// when objections raised in it drain.
    fn runtime_phase(&mut self, _ctx: &Ctx, _phase: RuntimePhase) {}
    fn run(&mut self, _ctx: &Ctx) {}
    fn extract(&mut self, _ctx: &Ctx) {}
    fn check(&mut self, _ctx: &Ctx) {}
    fn report(&mut self, _ctx: &Ctx) {}
}

struct Node {
    name: String,
    comp: Box<dyn Component>,
    children: Vec<Node>,
}

impl Node {
    fn build(&mut self, ctx: &Ctx) {
        let mut children = Children { items: Vec::new() };
        self.comp.build(ctx, &mut children);
        let mut seen: Vec<String> = Vec::new();
        for (name, comp) in children.items {
            // Duplicate/empty/dotted names make path attribution
            // (knobs, scoped RNG, reports) ambiguous: named
            // error, child skipped, never silent aliasing.
            if name.is_empty() || name.contains('.') {
                ctx.error(format!(
                    "child name {name:?} under {}: names must be non-empty and dot-free",
                    ctx.path()
                ));
                continue;
            }
            if seen.contains(&name) {
                ctx.error(format!(
                    "duplicate child name {name:?} under {}: second registration skipped",
                    ctx.path()
                ));
                continue;
            }
            seen.push(name.clone());
            let mut node = Node {
                name: name.clone(),
                comp,
                children: Vec::new(),
            };
            node.build(&ctx.child(&name));
            self.children.push(node);
        }
    }

    fn connect(&mut self, ctx: &Ctx) {
        for child in &mut self.children {
            child.connect(&ctx.child(&child.name.clone()));
        }
        self.comp.connect(ctx);
    }

    fn runtime_phase(&mut self, ctx: &Ctx, phase: RuntimePhase) {
        if phase == RuntimePhase::Main {
            self.comp.run(ctx);
        } else {
            self.comp.runtime_phase(ctx, phase);
        }
        for child in &mut self.children {
            child.runtime_phase(&ctx.child(&child.name.clone()), phase);
        }
    }

    fn run(&mut self, ctx: &Ctx) {
        self.comp.run(ctx);
        for child in &mut self.children {
            child.run(&ctx.child(&child.name.clone()));
        }
    }

    fn extract(&mut self, ctx: &Ctx) {
        for child in &mut self.children {
            child.extract(&ctx.child(&child.name.clone()));
        }
        self.comp.extract(ctx);
    }

    fn check(&mut self, ctx: &Ctx) {
        for child in &mut self.children {
            child.check(&ctx.child(&child.name.clone()));
        }
        self.comp.check(ctx);
    }

    fn report(&mut self, ctx: &Ctx) {
        for child in &mut self.children {
            child.report(&ctx.child(&child.name.clone()));
        }
        self.comp.report(ctx);
    }
}

// ---------- runner ----------

#[derive(Clone)]
pub struct RunConfig {
    pub seed: u64,
    pub timeout_cycles: u64,
    pub drain_cycles: u64,
    pub verbosity: u8,
    pub knobs: Knobs,
    /// Tick a reset cycle before the run loop (default true).
    pub reset_first: bool,
    /// Cap on phase jumps before the test errors (default 16).
    pub max_phase_jumps: usize,
}

impl Default for RunConfig {
    fn default() -> Self {
        RunConfig {
            seed: 1,
            timeout_cycles: 100_000,
            drain_cycles: 0,
            verbosity: 1,
            knobs: Knobs::new(),
            reset_first: true,
            max_phase_jumps: 16,
        }
    }
}

impl RunConfig {
    /// Builder-style config (typed builder, G2).
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    pub fn timeout_cycles(mut self, cycles: u64) -> Self {
        self.timeout_cycles = cycles;
        self
    }

    pub fn drain_cycles(mut self, cycles: u64) -> Self {
        self.drain_cycles = cycles;
        self
    }

    pub fn verbosity(mut self, verbosity: u8) -> Self {
        self.verbosity = verbosity;
        self
    }

    pub fn reset_first(mut self, reset_first: bool) -> Self {
        self.reset_first = reset_first;
        self
    }

    pub fn max_phase_jumps(mut self, jumps: usize) -> Self {
        self.max_phase_jumps = jumps;
        self
    }

    pub fn knob_int(mut self, name: &str, value: i64) -> Self {
        self.knobs.set_int(name, value);
        self
    }

    pub fn knob_bool(mut self, name: &str, value: bool) -> Self {
        self.knobs.set_bool(name, value);
        self
    }

    pub fn knob_str(mut self, name: &str, value: &str) -> Self {
        self.knobs.set_str(name, value);
        self
    }

    /// Apply the `RATCHET_VERIFY_SEED` environment override if
    /// set: a failing seed from a regression report replays
    /// without editing the test. Malformed values are a named
    /// error, never a silent fallback to the configured seed.
    pub fn seed_from_env(mut self) -> Result<Self, String> {
        match seed_override_from_env()? {
            Some(seed) => {
                self.seed = seed;
                Ok(self)
            }
            None => Ok(self),
        }
    }

    /// Apply a `--seed N` / `--seed=N` CLI override if present
    /// (see [`parse_seed_cli`]).
    pub fn seed_from_cli(mut self, args: &[String]) -> Result<Self, String> {
        match parse_seed_cli(args)? {
            Some(seed) => {
                self.seed = seed;
                Ok(self)
            }
            None => Ok(self),
        }
    }
}

/// `RATCHET_VERIFY_SEED` override, if set. Decimal or `0x` hex.
pub fn seed_override_from_env() -> Result<Option<u64>, String> {
    match std::env::var("RATCHET_VERIFY_SEED") {
        Ok(v) => parse_seed_value(&v).map(Some),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(format!("RATCHET_VERIFY_SEED: {e}")),
    }
}

/// Parse `--seed N` / `--seed=N` from an argument list; other
/// arguments are ignored (knob parsing owns the rest). Decimal
/// or `0x` hex; malformed or repeated seeds are named errors.
pub fn parse_seed_cli(args: &[String]) -> Result<Option<u64>, String> {
    let mut seed: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        let value = if args[i] == "--seed" {
            i += 1;
            Some(
                args.get(i)
                    .ok_or_else(|| "--seed without a value".to_string())?
                    .clone(),
            )
        } else if let Some(v) = args[i].strip_prefix("--seed=") {
            Some(v.to_string())
        } else {
            None
        };
        if let Some(v) = value {
            if seed.is_some() {
                return Err("--seed given more than once".to_string());
            }
            seed = Some(parse_seed_value(&v)?);
        }
        i += 1;
    }
    Ok(seed)
}

fn parse_seed_value(v: &str) -> Result<u64, String> {
    let v = v.trim();
    let parsed = match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => v.parse::<u64>(),
    };
    parsed.map_err(|_| format!("seed {v:?}: expected u64 (decimal or 0x hex)"))
}

pub struct TestResult {
    pub passed: bool,
    /// Master seed this run used (the reproduction key).
    pub seed: u64,
    pub cycles: u64,
    pub errors: usize,
    pub warnings: usize,
    pub report: String,
    pub deadlock: Option<String>,
}

fn noop_waker() -> Waker {
    fn clone(_: *const ()) -> RawWaker {
        RawWaker::new(std::ptr::null(), &VTABLE)
    }
    fn wake(_: *const ()) {}
    fn wake_by_ref(_: *const ()) {}
    fn drop(_: *const ()) {}
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, wake, wake_by_ref, drop);
    // SAFETY: all vtable functions ignore the data pointer.
    unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) }
}

/// Poll one task segment. Returns true if it completed.
fn poll_task(inner: &Rc<CtxInner>, idx: usize, ctx: &Ctx) -> bool {
    let (id, name, mut fut) = {
        let mut tasks = inner.tasks.borrow_mut();
        let task = &mut tasks[idx];
        if task.done {
            return true;
        }
        (task.id, task.name.clone(), task.fut.take())
    };
    let Some(mut fut) = fut.take() else {
        return false;
    };
    inner.current_task.set(Some(id));
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    let result = catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(&mut cx)));
    inner.current_task.set(None);
    let done = match result {
        Ok(Poll::Ready(())) => true,
        Ok(Poll::Pending) => false,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_string()
            };
            ctx.with_path(&name).error(format!("task panicked: {msg}"));
            true
        }
    };
    let mut tasks = inner.tasks.borrow_mut();
    if idx < tasks.len() && tasks[idx].id == id {
        tasks[idx].done = done;
        if !done {
            tasks[idx].fut = Some(fut);
        }
        tasks[idx].done
    } else {
        done
    }
}

/// One pass over live free tasks in spawn order.
fn poll_free(inner: &Rc<CtxInner>, ctx: &Ctx) {
    let count = inner.tasks.borrow().len();
    for idx in 0..count {
        let (home, done) = {
            let tasks = inner.tasks.borrow();
            if idx >= tasks.len() {
                break;
            }
            (tasks[idx].home, tasks[idx].done)
        };
        if home == Home::Free && !done {
            poll_task(inner, idx, ctx);
        }
    }
}

/// Poll free tasks until a full pass changes nothing: no task
/// completed, none spawned, and no progress-noting primitive fired
/// (item queued, FIFO put, analysis write, objection change).
/// Remaining tasks then wait on cycles or on interface tasks, and
/// only a tick can move them. Bounded; livelock is a named error.
fn poll_free_until_quiescent(inner: &Rc<CtxInner>, ctx: &Ctx) {
    const MAX_PASSES: usize = 10_000;
    for _ in 0..MAX_PASSES {
        let before = {
            let tasks = inner.tasks.borrow();
            (
                tasks.len(),
                tasks
                    .iter()
                    .filter(|t| t.home == Home::Free && t.done)
                    .count(),
                progress_seq(),
            )
        };
        poll_free(inner, ctx);
        let after = {
            let tasks = inner.tasks.borrow();
            (
                tasks.len(),
                tasks
                    .iter()
                    .filter(|t| t.home == Home::Free && t.done)
                    .count(),
                progress_seq(),
            )
        };
        if before == after {
            return;
        }
    }
    ctx.error("executor: free tasks did not quiesce (livelock?)");
}

fn poll_interface(inner: &Rc<CtxInner>, ctx: &Ctx, ext: ExternalId) {
    let count = inner.tasks.borrow().len();
    for idx in 0..count {
        let (home, done) = {
            let tasks = inner.tasks.borrow();
            if idx >= tasks.len() {
                break;
            }
            (tasks[idx].home, tasks[idx].done)
        };
        if home == Home::Interface(ext) && !done {
            poll_task(inner, idx, ctx);
        }
    }
}

fn deadlock_report(inner: &Rc<CtxInner>, cycle: u64) -> String {
    let mut out = format!(
        "deadlock/timeout at cycle {cycle}; last progress at cycle {}\n",
        inner.last_progress_cycle.get()
    );
    let tasks = inner.tasks.borrow();
    let waits = inner.waits.borrow();
    for t in tasks.iter().filter(|t| !t.done) {
        let home = match t.home {
            Home::Free => "free".to_string(),
            Home::Interface(_) => "interface".to_string(),
        };
        out.push_str(&format!(
            "  task {} ({}) waiting on: {}\n",
            t.name,
            home,
            waits
                .get(&t.id)
                .cloned()
                .unwrap_or_else(|| "<unknown>".to_string())
        ));
    }
    let obj = inner.objections.borrow();
    if obj.holders.is_empty() {
        out.push_str("  objections: none held\n");
    } else {
        for (_, path, why, since, phase) in &obj.holders {
            out.push_str(&format!(
                "  objection held by {path}: {why} (since cycle {since}, phase {})\n",
                phase.name()
            ));
        }
    }
    out
}

/// Run one test: phases, then the executor loop over `sim` until
/// objections drain or the cycle timeout fires.
pub fn run_test(
    name: &str,
    sim: &mut Sim,
    root: impl Component + 'static,
    config: RunConfig,
) -> TestResult {
    let inner = Rc::new(CtxInner {
        report: RefCell::new(Report::new(config.verbosity)),
        catchers: RefCell::new(Vec::new()),
        knobs: RefCell::new(config.knobs.clone()),
        objections: RefCell::new(ObjectionState {
            next_id: 0,
            holders: Vec::new(),
            trace: Vec::new(),
        }),
        cycle: Cell::new(sim.cycle()),
        tasks: RefCell::new(Vec::new()),
        next_task: Cell::new(0),
        current_task: Cell::new(None),
        waits: RefCell::new(HashMap::new()),
        last_progress_cycle: Cell::new(sim.cycle()),
        seed: config.seed,
        phase: Cell::new(RuntimePhase::PreReset),
        jump: Cell::new(None),
    });
    let ctx = Ctx {
        inner: inner.clone(),
        path: name.to_string(),
    };
    let mut root = Node {
        name: name.to_string(),
        comp: Box::new(root),
        children: Vec::new(),
    };

    root.build(&ctx);
    root.connect(&ctx);

    if config.reset_first {
        sim.tick_reset();
        inner.cycle.set(sim.cycle());
    }

    let mut deadlock: Option<String> = None;
    let mut drain_deadline: Option<u64> = None;
    let mut phase_idx = 0usize;
    let mut jumps = 0usize;
    'phases: while phase_idx < RuntimePhase::ALL.len() {
        let phase = RuntimePhase::ALL[phase_idx];
        inner.phase.set(phase);
        ctx.info_v(2, format!("phase {}", phase.name()));
        root.runtime_phase(&ctx, phase);
        drain_deadline = None;
        loop {
        poll_free_until_quiescent(&inner, &ctx);
        if let Some(target) = inner.jump.take() {
            jumps += 1;
            if jumps > config.max_phase_jumps {
                ctx.error(format!(
                    "phase jump limit exceeded ({} jumps, max {})",
                    jumps, config.max_phase_jumps
                ));
                deadlock = Some("phase jump limit exceeded".to_string());
                break 'phases;
            }
            // Cancel every live task and clear objections; the
            // target phase re-spawns what it needs.
            {
                let mut tasks = inner.tasks.borrow_mut();
                for t in tasks.iter_mut() {
                    t.fut = None;
                    t.done = true;
                }
            }
            inner.objections.borrow_mut().holders.clear();
            phase_idx = target.index();
            continue 'phases;
        }
        let objections = inner
            .objections
            .borrow()
            .holders
            .iter()
            .filter(|h| h.4 == phase)
            .count();
        if objections == 0 {
            let drain = if phase == RuntimePhase::Main {
                config.drain_cycles
            } else {
                0
            };
            let deadline = *drain_deadline.get_or_insert(sim.cycle() + drain);
            if sim.cycle() >= deadline {
                break;
            }
        } else {
            drain_deadline = None;
        }
        if sim.cycle() >= config.timeout_cycles {
            let report = deadlock_report(&inner, sim.cycle());
            ctx.error(format!("test timed out\n{report}"));
            deadlock = Some(report);
            break 'phases;
        }
        // One tick, with interface tasks polled inside their parts.
        inner.cycle.set(sim.cycle());
        let exts: Vec<ExternalId> = {
            let tasks = inner.tasks.borrow();
            let mut v: Vec<ExternalId> = Vec::new();
            for t in tasks.iter().filter(|t| !t.done) {
                if let Home::Interface(ext) = t.home {
                    if !v.contains(&ext) {
                        v.push(ext);
                    }
                }
            }
            v
        };
        if exts.is_empty() {
            // No interface tasks: plain tick. Panics from the DUT
            // (CL hard errors) fail the test, named by cycle.
            let cycle = sim.cycle();
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| sim.tick())) {
                ctx.error(format!(
                    "DUT fault at cycle {cycle}: {}",
                    panic_msg(&payload)
                ));
                deadlock = Some(format!("DUT fault at cycle {cycle}"));
                break 'phases;
            }
        } else {
            let mut closures: Vec<Box<dyn FnMut()>> = exts
                .iter()
                .map(|ext| {
                    let inner = inner.clone();
                    let ctx = ctx.clone();
                    let ext = *ext;
                    Box::new(move || poll_interface(&inner, &ctx, ext)) as Box<dyn FnMut()>
                })
                .collect();
            let mut parts: Vec<(ExternalId, &mut dyn FnMut())> = exts
                .iter()
                .copied()
                .zip(closures.iter_mut().map(|c| c.as_mut() as &mut dyn FnMut()))
                .collect();
            let cycle = sim.cycle();
            // SAFETY: single-threaded; sim and parts outlive the
            // call. Raw pointers only to catch DUT panics across
            // tick_parts' invariant &mut dyn FnMut slice; on panic
            // the run stops, so no inconsistent state is reused.
            let sim_ptr = sim as *mut Sim;
            let parts_ptr = &mut parts as *mut Vec<(ExternalId, &mut dyn FnMut())>;
            let tick_result = catch_unwind(AssertUnwindSafe(move || unsafe {
                (*sim_ptr).tick_parts(&mut *parts_ptr)
            }));
            if let Err(payload) = tick_result {
                ctx.error(format!(
                    "DUT fault at cycle {cycle}: {}",
                    panic_msg(&payload)
                ));
                deadlock = Some(format!("DUT fault at cycle {cycle}"));
                break 'phases;
            }
        }
        inner.cycle.set(sim.cycle());
        }
        phase_idx += 1;
    }

    // Cancel live tasks (drop futures) and name them.
    {
        let mut tasks = inner.tasks.borrow_mut();
        let live: Vec<String> = tasks
            .iter()
            .filter(|t| !t.done)
            .map(|t| t.name.clone())
            .collect();
        if !live.is_empty() && deadlock.is_none() {
            ctx.info(format!(
                "cancelling {} live task(s) at end of test: {}",
                live.len(),
                live.join(", ")
            ));
        }
        for t in tasks.iter_mut() {
            t.fut = None;
            t.done = true;
        }
    }

    root.extract(&ctx);
    root.check(&ctx);
    root.report(&ctx);

    // Unread CLI knobs are errors (typo protection).
    let unread = inner.knobs.borrow().unread_cli_knobs();
    for name in &unread {
        ctx.error(format!("knob {name} set from CLI but never read"));
    }

    let report = inner.report.borrow();
    let passed = report.errors == 0 && deadlock.is_none();
    let mut text = String::new();
    text.push_str(&format!(
        "=== test {name}: {} ===\nseed {}\nreplay: RATCHET_VERIFY_SEED={} (or --seed {}) with the knobs below\ncycles {}\nerrors {} warnings {} suppressed {}\n{}\n",
        if passed { "PASS" } else { "FAIL" },
        config.seed,
        config.seed,
        config.seed,
        sim.cycle(),
        report.errors,
        report.warnings,
        report.suppressed,
        inner.knobs.borrow().dump(),
    ));
    text.push_str(&report.render_entries());
    let trace = inner.objections.borrow().trace.clone();
    if !trace.is_empty() {
        text.push_str("objection trace:\n");
        for line in &trace {
            text.push_str(line);
            text.push('\n');
        }
    }
    if let Some(d) = &deadlock {
        text.push_str(d);
    }
    TestResult {
        passed,
        seed: config.seed,
        cycles: sim.cycle(),
        errors: report.errors,
        warnings: report.warnings,
        report: text,
        deadlock,
    }
}

fn panic_msg(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}
