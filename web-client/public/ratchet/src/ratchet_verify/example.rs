//! Worked example (MVP spec §10, grill G5): `ArbiterCL<Msg, 4>`
//! feeding `BypassQueueCL<Msg, 4>`, four source agents contending,
//! a consumer agent with randomized backpressure, an internal
//! monitor tap feeding the scoreboard's expected side, and
//! grant×occupancy coverage. This is the template a user copies
//! for a real DUT.
//!
//! Payload `Msg = u64` encodes `source << 56 | seq`. Checks:
//! queue FIFO integrity (tap vs deq scoreboard), per-source order
//! preservation, completeness (every sent item dequeued exactly
//! once, via scoreboard check + consumer count).

use std::cell::RefCell;
use std::rc::Rc;

use ratchet::{bind, Caller, ExternalId, Sim, TapReceiver};
use ratchet_stdlib::{ArbPolicy, ArbiterCL, BypassQueueCL};

use crate::coverage::{Coverpoint, Cross};
use crate::executor::{run_test, Children, Component, Ctx, RunConfig, TestResult};
use crate::report::Knobs;
use crate::scoreboard::Scoreboard;
use crate::tlm::{seq_fn, AnalysisPort, Sequencer};

pub const SOURCES: usize = 4;
pub const QUEUE_DEPTH: usize = 4;

fn encode(src: u64, seq: u64) -> u64 {
    (src << 56) | seq
}
fn src_of(msg: u64) -> u64 {
    msg >> 56
}
fn seq_of(msg: u64) -> u64 {
    msg & ((1u64 << 56) - 1)
}

/// Mutation hooks for verification-of-the-verification tests.
/// Not part of the template a user copies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sabotage {
    None,
    /// Deq monitor silently drops the first observed item: the
    /// scoreboard must report an unmatched expected item.
    DropFirstActual,
}

struct CoverageState {
    grant: Coverpoint<u64>,
    occ: Coverpoint<u64>,
    cross: Cross<u64, u64>,
}

impl CoverageState {
    fn new() -> Self {
        let grant = Coverpoint::new("grant_src").bins_for_values(&[0, 1, 2, 3]);
        let occ = Coverpoint::new("queue_occ")
            .bin("low", |v: &u64| *v <= 1)
            .bin("some", |v: &u64| *v >= 2 && *v < QUEUE_DEPTH as u64)
            .bin("full", |v: &u64| *v >= QUEUE_DEPTH as u64);
        let cross = Cross::new("grant_x_occ", &grant, &occ);
        CoverageState { grant, occ, cross }
    }
}

struct Shared {
    board: Rc<RefCell<Scoreboard<u64>>>,
    coverage: Rc<RefCell<CoverageState>>,
    received: Rc<RefCell<Vec<u64>>>,
    sabotage: Sabotage,
}

struct SourceAgent {
    idx: usize,
    ext: ExternalId,
    caller: Caller<u64, ()>,
    sequencer: Sequencer<u64>,
    items: u64,
}

impl Component for SourceAgent {
    fn run(&mut self, ctx: &Ctx) {
        let caller = self.caller.clone();
        let port = self.sequencer.port();
        let drv_ctx = ctx.clone();
        ctx.spawn_interface("driver", self.ext, async move {
            loop {
                let item = drv_ctx.labeled("get_next_item", port.get_next_item()).await;
                while !caller.rdy() {
                    drv_ctx.next_cycle().await;
                }
                caller.call(item.req);
                port.item_done(item.id, item.req);
                drv_ctx.mark_progress();
            }
        });
        let idx = self.idx as u64;
        let items = self.items;
        ctx.start_sequence(
            "seq",
            seq_fn(move |mut sctx| async move {
                for seq in 0..items {
                    // Random inter-item idle, weighted toward bursts.
                    let idle = sctx.rng.dist(&[(6, 0u64), (3, 1), (1, 3)]);
                    for _ in 0..idle {
                        sctx.ctx.next_cycle().await;
                    }
                    sctx.finish_item(encode(idx, seq));
                }
            }),
            self.sequencer.clone(),
        );
    }
}

struct ConsumerAgent {
    ext: ExternalId,
    caller: Caller<(), u64>,
    total: u64,
    backpressure_pct: u64,
    shared: Rc<Shared>,
    analysis: AnalysisPort<u64>,
}

impl Component for ConsumerAgent {
    fn run(&mut self, ctx: &Ctx) {
        let caller = self.caller.clone();
        let total = self.total;
        let bp = self.backpressure_pct;
        let shared = self.shared.clone();
        let analysis = self.analysis.clone();
        let mut rng = ctx.rng("consumer");
        let task_ctx = ctx.clone();
        ctx.spawn_interface("driver", self.ext, async move {
            let _guard = task_ctx.raise_objection("consumer draining");
            let mut got = 0u64;
            let mut dropped = false;
            while got < total {
                if rng.bool_pct(bp) {
                    task_ctx.next_cycle().await;
                    continue;
                }
                if caller.rdy() {
                    let msg = caller.call(());
                    got += 1;
                    task_ctx.mark_progress();
                    if shared.sabotage == Sabotage::DropFirstActual && !dropped {
                        dropped = true;
                        continue;
                    }
                    analysis.write(&msg);
                } else {
                    task_ctx.next_cycle().await;
                }
            }
        });
    }
}

struct Monitor {
    tap: Option<TapReceiver<u64, ()>>,
    queue: ratchet::CompHandle<BypassQueueCL<u64, QUEUE_DEPTH>>,
    shared: Rc<Shared>,
}

impl Component for Monitor {
    fn run(&mut self, ctx: &Ctx) {
        let tap = self.tap.take().expect("monitor run once");
        let queue = self.queue.clone();
        let shared = self.shared.clone();
        let task_ctx = ctx.clone();
        ctx.spawn("tap_monitor", async move {
            loop {
                let ev = task_ctx.labeled("tap arb.send", tap.recv()).await;
                task_ctx.mark_progress();
                shared.board.borrow_mut().write_expected(&task_ctx, ev.args);
                // Effective occupancy: committed count plus the
                // in-flight enq (count increments at next COMMIT).
                let occ = {
                    let q = queue.borrow();
                    q.count as u64 + q.push_req.valid() as u64
                };
                let mut cov = shared.coverage.borrow_mut();
                let src = src_of(ev.args);
                let al = cov.grant.classify(&src);
                let bl = cov.occ.classify(&occ);
                let _ = cov.grant.sample(&src);
                let _ = cov.occ.sample(&occ);
                if let (Some(al), Some(bl)) = (al, bl) {
                    cov.cross.sample_labels(&al, &bl);
                }
            }
        });
    }
}

struct Env {
    sources: Vec<SourceAgent>,
    consumer: Option<ConsumerAgent>,
    monitor: Option<Monitor>,
    shared: Rc<Shared>,
    items_per_source: u64,
}

impl Component for Env {
    fn build(&mut self, _ctx: &Ctx, children: &mut Children) {
        for (i, agent) in self.sources.drain(..).enumerate() {
            children.add(&format!("src{i}"), agent);
        }
        if let Some(c) = self.consumer.take() {
            children.add("consumer", c);
        }
        if let Some(m) = self.monitor.take() {
            children.add("monitor", m);
        }
    }

    fn check(&mut self, ctx: &Ctx) {
        self.shared.board.borrow().check(ctx);
        // Per-source order preservation + completeness.
        let received = self.shared.received.borrow();
        for src in 0..SOURCES as u64 {
            let seqs: Vec<u64> = received
                .iter()
                .filter(|m| src_of(**m) == src)
                .map(|m| seq_of(*m))
                .collect();
            let expected: Vec<u64> = (0..self.items_per_source).collect();
            if seqs != expected {
                ctx.error(format!(
                    "source {src}: received seqs {seqs:?}, expected {expected:?}"
                ));
            }
        }
    }

    fn report(&mut self, ctx: &Ctx) {
        let cov = self.shared.coverage.borrow();
        ctx.info(cov.grant.report_line());
        ctx.info(cov.occ.report_line());
        ctx.info(cov.cross.report_line());
    }
}

pub fn run_arbiter_queue(seed: u64, knobs: Knobs) -> TestResult {
    run_arbiter_queue_sabotage(seed, knobs, Sabotage::None)
}

pub fn run_arbiter_queue_sabotage(seed: u64, mut knobs: Knobs, sabotage: Sabotage) -> TestResult {
    let items_per_source = knobs.get_u64("items_per_source", 25).unwrap_or(25);
    let backpressure_pct = knobs.get_u64("backpressure_pct", 30).unwrap_or(30);
    let policy_name = knobs
        .get_str("policy", "rr")
        .unwrap_or_else(|_| "rr".to_string());
    let policy = match policy_name.as_str() {
        "fixed" => ArbPolicy::FixedPriority,
        _ => ArbPolicy::RoundRobin,
    };

    let mut sim = Sim::new();
    let arb = sim.add_named("arb", ArbiterCL::<u64, SOURCES>::construct(policy));
    let queue = sim.add_named("queue", BypassQueueCL::<u64, QUEUE_DEPTH>::construct());
    bind(&mut arb.borrow_mut().send, &queue, BypassQueueCL::enq_ref());
    let arb_send = arb.borrow().send.clone();
    let tap = sim.tap(&arb_send, "arb.send");

    let shared = Rc::new(Shared {
        board: Rc::new(RefCell::new(Scoreboard::new("queue_fifo"))),
        coverage: Rc::new(RefCell::new(CoverageState::new())),
        received: Rc::new(RefCell::new(Vec::new())),
        sabotage,
    });

    // Deq analysis: scoreboard actual side + received log.
    let analysis = AnalysisPort::<u64>::new();
    {
        let shared = shared.clone();
        analysis.subscribe(move |msg: &u64| {
            shared.received.borrow_mut().push(*msg);
        });
    }
    // Scoreboard actual needs a Ctx for error reporting; wire it in
    // Env::run time via a second subscription created there. Here we
    // subscribe a forwarder into a FIFO drained by a monitor task.
    let actual_fifo = crate::tlm::TlmFifo::<u64>::new("actual");
    {
        let fifo = actual_fifo.clone();
        analysis.subscribe(move |msg: &u64| {
            let _ = fifo.try_put(*msg);
        });
    }

    let mut sources = Vec::new();
    for i in 0..SOURCES {
        let mut caller = Caller::unbound();
        bind(&mut caller, &arb, ArbiterCL::recv_ref(i));
        let ext = sim.declare_external(&caller);
        sources.push(SourceAgent {
            idx: i,
            ext,
            caller,
            sequencer: Sequencer::new(&format!("seqr{i}")),
            items: items_per_source,
        });
    }
    let mut deq = Caller::unbound();
    bind(&mut deq, &queue, BypassQueueCL::deq_ref());
    let deq_ext = sim.declare_external(&deq);

    sim.elaborate().expect("arbiter->queue elaborates");

    let env = Env {
        sources,
        consumer: Some(ConsumerAgent {
            ext: deq_ext,
            caller: deq,
            total: items_per_source * SOURCES as u64,
            backpressure_pct,
            shared: shared.clone(),
            analysis,
        }),
        monitor: Some(Monitor {
            tap: Some(tap),
            queue: queue.clone(),
            shared: shared.clone(),
        }),
        shared: shared.clone(),
        items_per_source,
    };

    // Scoreboard-actual drainer is spawned by a wrapper component
    // so it gets a Ctx.
    struct Root {
        env: Option<Env>,
        actual_fifo: crate::tlm::TlmFifo<u64>,
        shared: Rc<Shared>,
    }
    impl Component for Root {
        fn build(&mut self, _ctx: &Ctx, children: &mut Children) {
            if let Some(env) = self.env.take() {
                children.add("env", env);
            }
        }
        fn run(&mut self, ctx: &Ctx) {
            let fifo = self.actual_fifo.clone();
            let shared = self.shared.clone();
            let task_ctx = ctx.clone();
            ctx.spawn("scoreboard_actual", async move {
                loop {
                    let msg = task_ctx.labeled("actual fifo", fifo.get()).await;
                    shared.board.borrow_mut().write_actual(&task_ctx, msg);
                }
            });
        }
    }

    let root = Root {
        env: Some(env),
        actual_fifo,
        shared,
    };
    run_test(
        "arbiter_queue",
        &mut sim,
        root,
        RunConfig {
            seed,
            knobs,
            drain_cycles: 20,
            ..Default::default()
        },
    )
}

// ---------- second example: TopPipelineCL (P1) ----------

use ratchet_stdlib::pipeline::{demo_program, Op, RetirePkt, TopPipelineCL};

use crate::agent::spawn_tap_monitor;
use crate::temporal::{assert_eventually_within, assert_implies_within};

/// Expected retire trace of `demo_program` (pc, result).
pub const PIPELINE_EXPECTED: &[(u32, i64)] = &[
    (0, 6),
    (1, 3),
    (2, 9),
    (3, 3),
    (4, 7),
    (5, 14),
    (6, 0),
    (7, 15),
    (8, 12),
    (9, 1),
    (12, 20),
    (13, 23),
    (14, 9),
    (15, 9),
];

struct PipelineEnv {
    status_ext: ExternalId,
    status: Caller<(), u64>,
    sink: ratchet::CompHandle<ratchet_stdlib::pipeline::RetireSinkCL>,
    tap: Option<TapReceiver<RetirePkt, ()>>,
    board: Rc<RefCell<Scoreboard<(u32, i64)>>>,
    opcode_cov: Rc<RefCell<Coverpoint<String>>>,
    retired: Rc<RefCell<Vec<(u64, u32)>>>, // (cycle, pc)
}

impl Component for PipelineEnv {
    fn run(&mut self, ctx: &Ctx) {
        // Expected side: reference retire trace.
        for item in PIPELINE_EXPECTED {
            self.board.borrow_mut().write_expected(ctx, *item);
        }
        // Monitor: internal retire tap -> analysis -> scoreboard.
        let analysis = AnalysisPort::<(u32, i64)>::new();
        {
            let board = self.board.clone();
            let cov = self.opcode_cov.clone();
            let retired = self.retired.clone();
            let prog = demo_program();
            let sub_ctx = ctx.clone();
            analysis.subscribe(move |item: &(u32, i64)| {
                board.borrow_mut().write_actual(&sub_ctx, *item);
                let op = format!("{:?}", prog[item.0 as usize].op);
                let _ = cov.borrow_mut().sample(&op);
                retired.borrow_mut().push((sub_ctx.cycle(), item.0));
            });
        }
        let tap = self.tap.take().expect("pipeline env run once");
        spawn_tap_monitor(ctx, "retire_monitor", tap, analysis, |ev| {
            Some((ev.args.pc, ev.args.result))
        });

        // Temporal assertions: halt eventually; DIV retire (pc 3)
        // is followed by its dependent (pc 4) within 3 cycles.
        let sink = self.sink.clone();
        assert_eventually_within(ctx, "halt_eventually", 100, move |_| sink.borrow().halted);
        let retired = self.retired.clone();
        let retired2 = self.retired.clone();
        assert_implies_within(
            ctx,
            "div_dependent_retires",
            3,
            move |cycle| {
                retired
                    .borrow()
                    .iter()
                    .any(|(c, pc)| *c == cycle && *pc == 3)
            },
            move |cycle| {
                retired2
                    .borrow()
                    .iter()
                    .any(|(c, pc)| *c <= cycle && *pc == 4)
            },
        );

        // Driver: poll status each cycle until halted.
        let status = self.status.clone();
        let sink = self.sink.clone();
        let task_ctx = ctx.clone();
        ctx.spawn_interface("status_driver", self.status_ext, async move {
            let _guard = task_ctx.raise_objection("pipeline running");
            loop {
                let _ = status.try_call(());
                if sink.borrow().halted {
                    return;
                }
                task_ctx.next_cycle().await;
            }
        });
    }

    fn check(&mut self, ctx: &Ctx) {
        self.board.borrow().check(ctx);
        let pcs: Vec<u32> = self.retired.borrow().iter().map(|(_, pc)| *pc).collect();
        if pcs.contains(&10) || pcs.contains(&11) {
            ctx.error(format!("flushed pc retired: {pcs:?}"));
        }
    }

    fn report(&mut self, ctx: &Ctx) {
        ctx.info(self.opcode_cov.borrow().report_line());
    }
}

/// Run the pipeline example: demo program, retire-tap scoreboard
/// against the reference trace, opcode coverage, temporal checks.
pub fn run_pipeline(seed: u64, knobs: Knobs) -> TestResult {
    let mut sim = Sim::new();
    let top = TopPipelineCL::construct(&mut sim, demo_program());
    let status = top.borrow().status.clone();
    let status_ext = sim.declare_external(&status);
    let retire = top.borrow().execute.borrow().retire.clone();
    let tap = sim.tap(&retire, "execute.retire");
    let sink = top.borrow().sink.clone();
    sim.elaborate().expect("pipeline elaborates");

    let opcode_cov = Coverpoint::new("opcode").bins_for_values(&[
        format!("{:?}", Op::Addi),
        format!("{:?}", Op::Add),
        format!("{:?}", Op::Sub),
        format!("{:?}", Op::Div),
        format!("{:?}", Op::Beq),
        format!("{:?}", Op::Bne),
        format!("{:?}", Op::Halt),
    ]);
    let env = PipelineEnv {
        status_ext,
        status,
        sink,
        tap: Some(tap),
        board: Rc::new(RefCell::new(Scoreboard::new("retire_trace"))),
        opcode_cov: Rc::new(RefCell::new(opcode_cov)),
        retired: Rc::new(RefCell::new(Vec::new())),
    };
    run_test(
        "pipeline",
        &mut sim,
        env,
        RunConfig {
            seed,
            knobs,
            drain_cycles: 5,
            ..Default::default()
        },
    )
}

// ---------- RAL demo: register-mapped peripheral ----------

use ratchet::{cl_component, cl_impl, Pending};

use crate::ral::{
    Access, BitBashSeq, BusAccess, BusRsp, Field, IdentityAdapter, MirrorCheckSeq, RalPredictor,
    RegBlock, Register, ResetCheckSeq, UpdateSeq,
};
use crate::tlm::Sequence;

pub const RAL_ID_VALUE: u64 = 0x5241_5443; // "RATC"

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DemoBusReq {
    pub addr: u64,
    pub write: bool,
    pub data: u64,
}

/// Demo register-mapped peripheral (RAL first consumer):
/// CTRL 0x00 enable[0] RW, mode[2:1] RW, busy[3] RO;
/// STATUS 0x04 irq[0] W1C (hw sets at count==10);
/// COUNT 0x08 RO counter while enabled;
/// SCRATCH 0x0c RW 32-bit; ID 0x10 RO constant.
#[cl_component]
pub struct RegPeripheralCL {
    #[pending]
    pub req: Pending<DemoBusReq>,
    #[state(default = false)]
    pub enable: bool,
    #[state(default = 0)]
    pub mode: u64,
    #[state(default = false)]
    pub busy: bool,
    #[state(default = false)]
    pub irq: bool,
    #[state(default = 0)]
    pub count: u64,
    #[state(default = 0)]
    pub scratch: u64,
}

impl RegPeripheralCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }

    pub fn peek(&self, addr: u64) -> u64 {
        match addr {
            0x00 => (self.enable as u64) | (self.mode << 1) | ((self.busy as u64) << 3),
            0x04 => self.irq as u64,
            0x08 => self.count,
            0x0c => self.scratch,
            0x10 => RAL_ID_VALUE,
            _ => 0,
        }
    }
}

#[cl_impl]
impl RegPeripheralCL {
    #[callee]
    pub fn bus(&mut self, req: DemoBusReq) -> u64 {
        let rsp = if req.write {
            0
        } else {
            match req.addr {
                0x00 => (self.enable as u64) | (self.mode << 1) | ((self.busy as u64) << 3),
                0x04 => self.irq as u64,
                0x08 => self.count,
                0x0c => self.scratch,
                0x10 => RAL_ID_VALUE,
                _ => 0,
            }
        };
        self.req.set(req);
        rsp
    }

    #[commit]
    pub fn up_regs(&mut self) {
        if self.req.valid() {
            let req = self.req.consume();
            if req.write {
                match req.addr {
                    0x00 => {
                        self.enable = req.data & 1 != 0;
                        self.mode = (req.data >> 1) & 0x3;
                    }
                    0x04 => {
                        if req.data & 1 != 0 {
                            self.irq = false;
                        }
                    }
                    0x0c => self.scratch = req.data & 0xffff_ffff,
                    _ => {}
                }
            }
        }
        if self.enable {
            self.count += 1;
            if self.count == 10 {
                self.irq = true;
            }
        }
        self.busy = self.enable;
    }
}

pub fn demo_reg_block() -> RegBlock {
    RegBlock::new("demo", 0)
        .reg(Register::new(
            "CTRL",
            0x00,
            vec![
                Field::new("enable", 0, 1, Access::Rw, 0),
                Field::new("mode", 1, 2, Access::Rw, 0),
                Field::new("busy", 3, 1, Access::Ro, 0),
            ],
        ))
        .reg(Register::new(
            "STATUS",
            0x04,
            vec![Field::new("irq", 0, 1, Access::W1c, 0).no_check()],
        ))
        .reg(Register::new(
            "COUNT",
            0x08,
            vec![Field::new("count", 0, 32, Access::Ro, 0)],
        ))
        .reg(Register::new(
            "SCRATCH",
            0x0c,
            vec![Field::new("data", 0, 32, Access::Rw, 0)],
        ))
        .reg(Register::new(
            "ID",
            0x10,
            vec![Field::new("id", 0, 32, Access::Ro, RAL_ID_VALUE)],
        ))
}

struct RalEnv {
    ext: ExternalId,
    bus: Caller<DemoBusReq, u64>,
    tap: Option<ratchet::TapReceiver<DemoBusReq, u64>>,
    block: Rc<RefCell<RegBlock>>,
    dut: ratchet::CompHandle<RegPeripheralCL>,
}

impl Component for RalEnv {
    fn run(&mut self, ctx: &Ctx) {
        let seqr = Sequencer::<BusAccess, BusRsp>::new("bus_seqr");
        let observed = AnalysisPort::<(BusAccess, BusRsp)>::new();
        let predictor = Rc::new(RefCell::new(RalPredictor::new(self.block.clone())));
        RalPredictor::attach(&predictor, ctx, &observed);

        // Driver: sequencer -> bus interface, one access/cycle.
        let port = seqr.port();
        let bus = self.bus.clone();
        let ctx_d = ctx.clone();
        ctx.clone()
            .spawn_interface("bus_driver", self.ext, async move {
                loop {
                    let item = port.get_next_item().await;
                    let req = DemoBusReq {
                        addr: item.req.addr,
                        write: item.req.write,
                        data: item.req.data,
                    };
                    while !bus.rdy() {
                        ctx_d.next_cycle().await;
                    }
                    let data = bus.call(req);
                    port.item_done(item.id, BusRsp::ok(data));
                    ctx_d.next_cycle().await;
                }
            });

        // Monitor: tap -> analysis -> predictor.
        if let Some(tap) = self.tap.take() {
            let observed = observed.clone();
            ctx.clone().spawn("bus_monitor", async move {
                loop {
                    let ev = tap.recv().await;
                    observed.write(&(
                        BusAccess {
                            addr: ev.args.addr,
                            write: ev.args.write,
                            data: ev.args.data,
                            byte_en: 0xff,
                        },
                        BusRsp::ok(ev.ret),
                    ));
                }
            });
        }

        let block = self.block.clone();
        ctx.start_sequence(
            "ral_demo",
            seq_fn(
                move |mut seq: crate::tlm::SeqCtx<BusAccess, BusRsp>| async move {
                    let ctx = seq.ctx.clone();
                    // Reset values.
                    ResetCheckSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("reset_check"))
                    .await;
                    // Enable + mode via desired/update.
                    block
                        .borrow_mut()
                        .find_mut("CTRL")
                        .expect("CTRL")
                        .0
                        .set_field("enable", 1);
                    block
                        .borrow_mut()
                        .find_mut("CTRL")
                        .expect("CTRL")
                        .0
                        .set_field("mode", 2);
                    UpdateSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("update_ctrl"))
                    .await;
                    // Let COUNT run past the irq threshold.
                    ctx.wait_cycles(16).await;
                    // Read STATUS (irq hw-set, no_check), then W1C clear.
                    for (write, data) in [(false, 0), (true, 1), (false, 0)] {
                        let id = seq.finish_item(BusAccess {
                            addr: 0x04,
                            write,
                            data,
                            byte_en: 0xff,
                        });
                        let rsp = seq.get_response(id).await;
                        if !write && data == 0 {
                            ctx.info(format!("STATUS read {:#x}", rsp.data));
                        }
                    }
                    // Bit-bash RW fields, randomize + update, mirror check.
                    BitBashSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("bit_bash"))
                    .await;
                    block.borrow_mut().randomize_desired(&mut seq.rng);
                    // Keep COUNT stopped for the final checks.
                    block
                        .borrow_mut()
                        .find_mut("CTRL")
                        .expect("CTRL")
                        .0
                        .set_field("enable", 0);
                    UpdateSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("update_rand"))
                    .await;
                    ctx.wait_cycles(3).await;
                    MirrorCheckSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("mirror_check"))
                    .await;
                },
            ),
            seqr,
        );
    }

    fn check(&mut self, ctx: &Ctx) {
        // Backdoor: mirrored vs hardware peek (COUNT stopped).
        let dut = self.dut.clone();
        let errors = self
            .block
            .borrow()
            .check_backdoor(ctx, &mut |addr| dut.borrow().peek(addr));
        if errors == 0 {
            ctx.info("ral backdoor check clean".to_string());
        }
    }
}

pub fn run_ral_example(seed: u64) -> TestResult {
    let mut sim = Sim::new();
    let dut = sim.add_named("peripheral", RegPeripheralCL::construct());
    let mut bus = Caller::unbound();
    bind(&mut bus, &dut, RegPeripheralCL::bus_ref());
    let ext = sim.declare_external(&bus);
    let tap = sim.tap(&bus, "bus");
    sim.elaborate().expect("elaborate");
    run_test(
        "ral_demo",
        &mut sim,
        RalEnv {
            ext,
            bus,
            tap: Some(tap),
            block: Rc::new(RefCell::new(demo_reg_block())),
            dut,
        },
        RunConfig {
            seed,
            drain_cycles: 5,
            ..Default::default()
        },
    )
}

// ---------- UVM codec example port ----------
//
// Port of the UVM 1.2 integrated `codec` example (Accellera
// uvm-1.2 kit, Apache-2.0): full-duplex parallel-to-serial
// codec DUT, APB agent + RAL model, serial VIP agent,
// ingress/egress symbol scoreboards. Adaptations: one tick =
// one serial bit (APB access completes in one tick), phases
// collapse into one test sequence, config_db/factory become
// typed construction (G2). DUT spec: SYNC 0xB2 every 7 symbols,
// IDLE 0x81, ESC 0xE7 escaping IDLE/ESC data, 32-deep FIFOs,
// alignment acquired after 3 SYNC frames.

pub const CODEC_SYNC: u8 = 0xb2;
pub const CODEC_ESC: u8 = 0xe7;
pub const CODEC_IDLE: u8 = 0x81;

#[cl_component]
pub struct CodecCL {
    #[pending]
    pub bus_req: Pending<DemoBusReq>,
    #[pending]
    pub step_req: Pending<bool>,
    #[state(default = false)]
    pub tx_en: bool,
    #[state(default = false)]
    pub rx_en: bool,
    #[state(default = 8)]
    pub tx_lwm: u64,
    #[state(default = 16)]
    pub rx_hwm: u64,
    #[state(default = 0)]
    pub int_mask: u64,
    #[state(default = false)]
    pub sa: bool,
    #[state(default = false)]
    pub aligned: bool,
    #[state(default = [0; 32])]
    pub tx_fifo: [u8; 32],
    #[state(default = 0)]
    pub tx_head: u64,
    #[state(default = 0)]
    pub tx_tail: u64,
    #[state(default = 0)]
    pub tx_count: u64,
    #[state(default = [0; 32])]
    pub rx_fifo: [u8; 32],
    #[state(default = 0)]
    pub rx_head: u64,
    #[state(default = 0)]
    pub rx_tail: u64,
    #[state(default = 0)]
    pub rx_count: u64,
    #[state(default = 0)]
    pub tx_byte: u8,
    #[state(default = false)]
    pub tx_valid: bool,
    #[state(default = false)]
    pub tx_esc_pending: bool,
    #[state(default = 0x81)]
    pub tx_symbol: u8,
    #[state(default = 8)]
    pub tx_bits: u64,
    #[state(default = 0)]
    pub tx_pos: u64,
    #[state(default = 0)]
    pub rx_state: u64,
    #[state(default = 0)]
    pub rx_shift: u8,
    #[state(default = 0)]
    pub rx_bits: u64,
    #[state(default = 0)]
    pub rx_sym_count: u64,
    #[state(default = 0)]
    pub rx_verify_left: u64,
    #[state(default = false)]
    pub rx_escaped: bool,
}

impl CodecCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }

    pub fn int_src(&self) -> u64 {
        (self.tx_count == 0) as u64
            | ((self.tx_count <= self.tx_lwm) as u64) << 1
            | ((self.tx_count >= 32) as u64) << 2
            | ((self.rx_count == 0) as u64) << 4
            | ((self.rx_count >= self.rx_hwm) as u64) << 5
            | ((self.rx_count >= 32) as u64) << 6
            | (self.sa as u64) << 8
    }

    pub fn peek(&self, addr: u64) -> u64 {
        match addr {
            0x0000 => self.int_src(),
            0x0004 => self.int_mask,
            0x0010 => self.tx_en as u64,
            0x0014 => self.tx_lwm,
            0x0020 => (self.rx_en as u64) | ((self.aligned as u64) << 1),
            0x0024 => self.rx_hwm,
            0x0100 if self.rx_count > 0 => self.rx_fifo[self.rx_head as usize] as u64,
            _ => 0,
        }
    }
}

#[cl_impl]
impl CodecCL {
    #[callee]
    pub fn bus(&mut self, req: DemoBusReq) -> u64 {
        let rsp = if req.write {
            0
        } else {
            match req.addr {
                0x0000 => {
                    (self.tx_count == 0) as u64
                        | ((self.tx_count <= self.tx_lwm) as u64) << 1
                        | ((self.tx_count >= 32) as u64) << 2
                        | ((self.rx_count == 0) as u64) << 4
                        | ((self.rx_count >= self.rx_hwm) as u64) << 5
                        | ((self.rx_count >= 32) as u64) << 6
                        | (self.sa as u64) << 8
                }
                0x0004 => self.int_mask,
                0x0010 => self.tx_en as u64,
                0x0014 => self.tx_lwm,
                0x0020 => (self.rx_en as u64) | ((self.aligned as u64) << 1),
                0x0024 => self.rx_hwm,
                0x0100 => {
                    if self.rx_count > 0 {
                        self.rx_fifo[self.rx_head as usize] as u64
                    } else {
                        0
                    }
                }
                _ => 0,
            }
        };
        self.bus_req.set(req);
        rsp
    }

    /// One serial bit time: drive rx, observe tx.
    #[callee]
    pub fn step(&mut self, rx: bool) -> bool {
        let tx = if self.tx_en && self.tx_bits < 8 {
            (self.tx_symbol >> (7 - self.tx_bits)) & 1 != 0
        } else {
            true
        };
        self.step_req.set(rx);
        tx
    }

    #[commit]
    pub fn up_codec(&mut self) {
        if self.bus_req.valid() {
            let req = self.bus_req.consume();
            if req.write {
                match req.addr {
                    0x0000 => {
                        if req.data & 0x100 != 0 {
                            self.sa = false;
                        }
                    }
                    0x0004 => self.int_mask = req.data & 0x1ff,
                    0x0010 => self.tx_en = req.data & 1 != 0,
                    0x0014 => self.tx_lwm = req.data & 0x1f,
                    0x0020 => self.rx_en = req.data & 1 != 0,
                    0x0024 => self.rx_hwm = req.data & 0x1f,
                    0x0100 if self.tx_count < 32 => {
                        self.tx_fifo[self.tx_tail as usize] = req.data as u8;
                        self.tx_tail = (self.tx_tail + 1) % 32;
                        self.tx_count += 1;
                    }
                    _ => {}
                }
            } else if req.addr == 0x0100 && self.rx_count > 0 {
                self.rx_head = (self.rx_head + 1) % 32;
                self.rx_count -= 1;
            }
        }
        // Tx byte load
        if !self.tx_valid && self.tx_count > 0 {
            self.tx_byte = self.tx_fifo[self.tx_head as usize];
            self.tx_head = (self.tx_head + 1) % 32;
            self.tx_count -= 1;
            self.tx_valid = true;
        }
        // Tx symbol/bit advance
        if self.tx_en {
            if self.tx_bits >= 8 {
                self.tx_bits = 0;
            } else {
                self.tx_bits += 1;
            }
            if self.tx_bits >= 8 {
                self.tx_bits = 0;
                if self.tx_pos == 0 {
                    self.tx_symbol = CODEC_SYNC;
                } else if self.tx_esc_pending {
                    self.tx_symbol = self.tx_byte;
                    self.tx_esc_pending = false;
                    self.tx_valid = false;
                } else if self.tx_valid && (self.tx_byte == CODEC_IDLE || self.tx_byte == CODEC_ESC)
                {
                    self.tx_symbol = CODEC_ESC;
                    self.tx_esc_pending = true;
                } else if self.tx_valid {
                    self.tx_symbol = self.tx_byte;
                    self.tx_valid = false;
                } else {
                    self.tx_symbol = CODEC_IDLE;
                }
                self.tx_pos = (self.tx_pos + 1) % 7;
            }
        }
        // Rx bit process
        if self.step_req.valid() {
            let rx = self.step_req.consume();
            if !self.rx_en {
                self.rx_state = 0;
                self.aligned = false;
                self.rx_shift = 0;
                self.rx_bits = 0;
            } else if self.rx_state == 0 {
                self.rx_shift = (self.rx_shift << 1) | (rx as u8);
                if self.rx_shift == CODEC_SYNC {
                    self.rx_state = 1;
                    self.rx_verify_left = 3;
                    self.rx_sym_count = 0;
                    self.rx_bits = 0;
                }
            } else {
                self.rx_shift = (self.rx_shift << 1) | (rx as u8);
                self.rx_bits += 1;
                if self.rx_bits >= 8 {
                    self.rx_bits = 0;
                    self.rx_sym_count += 1;
                    let symbol = self.rx_shift;
                    if self.rx_sym_count % 7 == 0 {
                        if symbol != CODEC_SYNC {
                            self.rx_state = 0;
                            self.aligned = false;
                            self.sa = true;
                        } else if self.rx_state == 1 {
                            self.rx_verify_left -= 1;
                            if self.rx_verify_left == 0 {
                                self.rx_state = 2;
                                self.aligned = true;
                                self.sa = true;
                                self.rx_sym_count = 0;
                                self.rx_escaped = false;
                            }
                        } else {
                            self.rx_sym_count = 0;
                        }
                    } else if self.rx_state == 2 {
                        if self.rx_escaped || (symbol != CODEC_IDLE && symbol != CODEC_ESC) {
                            if self.rx_count < 32 {
                                self.rx_fifo[self.rx_tail as usize] = symbol;
                                self.rx_tail = (self.rx_tail + 1) % 32;
                                self.rx_count += 1;
                            }
                            self.rx_escaped = false;
                        } else if symbol == CODEC_ESC {
                            self.rx_escaped = true;
                        }
                    }
                }
            }
        }
    }
}

pub fn codec_reg_block() -> RegBlock {
    RegBlock::new("codec", 0)
        .reg(Register::new(
            "IntSrc",
            0x0000,
            vec![
                Field::new("TxEmpty", 0, 1, Access::Ro, 1),
                Field::new("TxLow", 1, 1, Access::Ro, 1),
                Field::new("TxFull", 2, 1, Access::Ro, 0),
                Field::new("RxEmpty", 4, 1, Access::Ro, 1),
                Field::new("RxHigh", 5, 1, Access::Ro, 0),
                Field::new("RxFull", 6, 1, Access::Ro, 0),
                Field::new("SA", 8, 1, Access::W1c, 0).no_check(),
            ],
        ))
        .reg(Register::new(
            "IntMask",
            0x0004,
            vec![Field::new("mask", 0, 9, Access::Rw, 0)],
        ))
        .reg(Register::new(
            "TxStatus",
            0x0010,
            vec![Field::new("TxEn", 0, 1, Access::Rw, 0)],
        ))
        .reg(Register::new(
            "TxLWM",
            0x0014,
            vec![Field::new("TxLWM", 0, 5, Access::Rw, 8)],
        ))
        .reg(Register::new(
            "RxStatus",
            0x0020,
            vec![
                Field::new("RxEn", 0, 1, Access::Rw, 0),
                Field::new("ALIGN", 1, 1, Access::Ro, 0),
            ],
        ))
        .reg(Register::new(
            "RxHWM",
            0x0024,
            vec![Field::new("RxHWM", 0, 5, Access::Rw, 16)],
        ))
        .reg(Register::new(
            "TxRx",
            0x0100,
            vec![
                Field::new("TxData", 0, 8, Access::Wo, 0),
                Field::new("RxData", 0, 8, Access::Ro, 0),
            ],
        ))
}

pub const CODEC_EGRESS_SENTENCE: &[u8] = b"Codec\x81\xe7\xb2!";
pub const CODEC_INGRESS_SENTENCE: &[u8] = b"Vip\xe7\x81\xb2?";

struct CodecEnv {
    bus_ext: ExternalId,
    bus: Caller<DemoBusReq, u64>,
    bus_tap: Option<ratchet::TapReceiver<DemoBusReq, u64>>,
    step_ext: ExternalId,
    step: Caller<bool, bool>,
    block: Rc<RefCell<RegBlock>>,
    ingress: Rc<RefCell<Scoreboard<u8>>>,
    egress: Rc<RefCell<Scoreboard<u8>>>,
}

impl Component for CodecEnv {
    fn run(&mut self, ctx: &Ctx) {
        let apb_seqr = Sequencer::<BusAccess, BusRsp>::new("apb_seqr");
        let vip_seqr = Sequencer::<u8>::new("vip_seqr");
        let observed = AnalysisPort::<(BusAccess, BusRsp)>::new();
        let predictor = Rc::new(RefCell::new(RalPredictor::new(self.block.clone())));
        RalPredictor::attach(&predictor, ctx, &observed);

        // apb2txrx adaptor: TxRx writes -> egress expected,
        // TxRx reads -> ingress observed.
        {
            let egress = self.egress.clone();
            let ingress = self.ingress.clone();
            let ctx_a = ctx.clone();
            observed.subscribe(move |(access, rsp): &(BusAccess, BusRsp)| {
                if access.addr == 0x0100 && access.write {
                    egress
                        .borrow_mut()
                        .write_expected(&ctx_a, access.data as u8);
                } else if access.addr == 0x0100 && !access.write {
                    ingress.borrow_mut().write_actual(&ctx_a, rsp.data as u8);
                }
            });
        }

        // APB driver.
        let port = apb_seqr.port();
        let bus = self.bus.clone();
        let ctx_d = ctx.clone();
        ctx.clone()
            .spawn_interface("apb_driver", self.bus_ext, async move {
                loop {
                    let item = port.get_next_item().await;
                    while !bus.rdy() {
                        ctx_d.next_cycle().await;
                    }
                    let data = bus.call(DemoBusReq {
                        addr: item.req.addr,
                        write: item.req.write,
                        data: item.req.data,
                    });
                    port.item_done(item.id, BusRsp::ok(data));
                    ctx_d.next_cycle().await;
                }
            });

        // APB monitor (tap -> analysis).
        if let Some(tap) = self.bus_tap.take() {
            let observed = observed.clone();
            ctx.clone().spawn("apb_monitor", async move {
                loop {
                    let ev = tap.recv().await;
                    observed.write(&(
                        BusAccess {
                            addr: ev.args.addr,
                            write: ev.args.write,
                            data: ev.args.data,
                            byte_en: 0xff,
                        },
                        BusRsp::ok(ev.ret),
                    ));
                }
            });
        }

        // Serial VIP agent: driver frames sequencer bytes
        // (SYNC + 6 symbols, ESC escaping, IDLE padding);
        // monitor hunts SYNC on DUT tx and publishes decoded
        // bytes to egress observed. Ingress expected is the
        // sequencer byte stream itself.
        let vip_port = vip_seqr.port();
        let step = self.step.clone();
        let egress = self.egress.clone();
        let ingress = self.ingress.clone();
        let ctx_v = ctx.clone();
        ctx.clone()
            .spawn_interface("vip_agent", self.step_ext, async move {
                // TX framing state
                let mut tx_pos = 0u64;
                let mut tx_symbol = CODEC_SYNC;
                let mut tx_bits = 8u64;
                let mut tx_byte = 0u8;
                let mut tx_valid = false;
                let mut tx_esc = false;
                // RX decode state
                let mut rx_shift = 0u8;
                let mut rx_aligned = false;
                let mut rx_bits = 0u64;
                let mut rx_pos = 0u64;
                let mut rx_escaped = false;
                loop {
                    if tx_bits >= 8 {
                        tx_bits = 0;
                        if tx_pos == 0 {
                            tx_symbol = CODEC_SYNC;
                        } else if tx_esc {
                            tx_symbol = tx_byte;
                            tx_esc = false;
                            tx_valid = false;
                        } else {
                            if !tx_valid {
                                if let Ok(Some(item)) = vip_port.try_next_item() {
                                    tx_byte = item.req;
                                    tx_valid = true;
                                    ingress.borrow_mut().write_expected(&ctx_v, tx_byte);
                                    vip_port.item_done(item.id, tx_byte);
                                }
                            }
                            if tx_valid && (tx_byte == CODEC_IDLE || tx_byte == CODEC_ESC) {
                                tx_symbol = CODEC_ESC;
                                tx_esc = true;
                            } else if tx_valid {
                                tx_symbol = tx_byte;
                                tx_valid = false;
                            } else {
                                tx_symbol = CODEC_IDLE;
                            }
                        }
                        tx_pos = (tx_pos + 1) % 7;
                    }
                    let bit_out = (tx_symbol >> (7 - tx_bits)) & 1 != 0;
                    tx_bits += 1;
                    while !step.rdy() {
                        ctx_v.next_cycle().await;
                    }
                    let bit_in = step.call(bit_out);
                    // RX monitor
                    rx_shift = (rx_shift << 1) | (bit_in as u8);
                    if !rx_aligned {
                        if rx_shift == CODEC_SYNC {
                            rx_aligned = true;
                            rx_bits = 0;
                            rx_pos = 0;
                            rx_escaped = false;
                        }
                    } else {
                        rx_bits += 1;
                        if rx_bits >= 8 {
                            rx_bits = 0;
                            rx_pos += 1;
                            let symbol = rx_shift;
                            if rx_pos.is_multiple_of(7) {
                                if symbol != CODEC_SYNC {
                                    rx_aligned = false;
                                }
                            } else if rx_escaped || (symbol != CODEC_IDLE && symbol != CODEC_ESC) {
                                egress.borrow_mut().write_actual(&ctx_v, symbol);
                                rx_escaped = false;
                            } else if symbol == CODEC_ESC {
                                rx_escaped = true;
                            }
                        }
                    }
                    ctx_v.next_cycle().await;
                }
            });

        // Test sequence (configure -> sync -> egress -> ingress
        // -> mirror check), after tb_env phases.
        let block = self.block.clone();
        let ingress = self.ingress.clone();
        let egress = self.egress.clone();
        let vip_seqr2 = vip_seqr.clone();
        ctx.start_sequence(
            "codec_test",
            seq_fn(
                move |mut seq: crate::tlm::SeqCtx<BusAccess, BusRsp>| async move {
                    let ctx = seq.ctx.clone();
                    ResetCheckSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("reset_check"))
                    .await;
                    {
                        let mut b = block.borrow_mut();
                        b.find_mut("IntMask").unwrap().0.set_field("mask", 0x100);
                        b.find_mut("TxStatus").unwrap().0.set_field("TxEn", 1);
                        b.find_mut("RxStatus").unwrap().0.set_field("RxEn", 1);
                    }
                    UpdateSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("configure"))
                    .await;
                    // Wait for alignment (poll RxStatus.ALIGN).
                    let mut aligned = false;
                    for _ in 0..400 {
                        let id = seq.finish_item(BusAccess::read(0x0020));
                        let rsp = seq.get_response(id).await;
                        if rsp.data & 0x2 != 0 {
                            aligned = true;
                            break;
                        }
                        ctx.wait_cycles(8).await;
                    }
                    if !aligned {
                        ctx.error("codec: alignment not acquired".to_string());
                        return;
                    }
                    ctx.info("codec: alignment acquired".to_string());
                    // Mask SA interrupt, clear IntSrc (W1C).
                    for (addr, data) in [(0x0004u64, 0u64), (0x0000, 0x1ff)] {
                        let id = seq.finish_item(BusAccess::write(addr, data));
                        let _ = seq.get_response(id).await;
                    }
                    // Egress: APB writes -> DUT tx -> VIP monitor.
                    for &byte in CODEC_EGRESS_SENTENCE {
                        let id = seq.finish_item(BusAccess::write(0x0100, byte as u64));
                        let _ = seq.get_response(id).await;
                    }
                    // Ingress: VIP sentence -> DUT rx -> APB reads.
                    ctx.start_sequence(
                        "vip_sentence",
                        crate::seqlib::items_seq::<u8, u8>(CODEC_INGRESS_SENTENCE.to_vec()),
                        vip_seqr2.clone(),
                    );
                    let mut received = 0usize;
                    for _ in 0..2000 {
                        if received >= CODEC_INGRESS_SENTENCE.len()
                            && egress.borrow().matched() >= CODEC_EGRESS_SENTENCE.len() as u64
                        {
                            break;
                        }
                        let id = seq.finish_item(BusAccess::read(0x0000));
                        let rsp = seq.get_response(id).await;
                        if rsp.data & 0x10 == 0 && received < CODEC_INGRESS_SENTENCE.len() {
                            let id = seq.finish_item(BusAccess::read(0x0100));
                            let _ = seq.get_response(id).await;
                            received += 1;
                        } else {
                            ctx.wait_cycles(8).await;
                        }
                    }
                    if received < CODEC_INGRESS_SENTENCE.len() {
                        ctx.error(format!(
                            "codec: ingress received {received}/{}",
                            CODEC_INGRESS_SENTENCE.len()
                        ));
                    }
                    if egress.borrow().matched() < CODEC_EGRESS_SENTENCE.len() as u64 {
                        ctx.error(format!(
                            "codec: egress matched {}/{}",
                            egress.borrow().matched(),
                            CODEC_EGRESS_SENTENCE.len()
                        ));
                    }
                    let _ = ingress;
                    // Mirror check on config registers (predictor
                    // checks every read; TxRx/IntSrc are dynamic).
                    for path in ["IntMask", "TxStatus", "TxLWM", "RxStatus", "RxHWM"] {
                        crate::ral::RegReadSeq {
                            block: block.clone(),
                            path: path.to_string(),
                            check: false,
                            adapter: IdentityAdapter,
                        }
                        .body_boxed(seq.fork_ctx("mirror"))
                        .await;
                    }
                },
            ),
            apb_seqr,
        );
    }

    fn check(&mut self, ctx: &Ctx) {
        self.ingress.borrow().check(ctx);
        self.egress.borrow().check(ctx);
    }
}

pub fn run_codec_example(seed: u64) -> TestResult {
    let mut sim = Sim::new();
    let dut = sim.add_named("codec", CodecCL::construct());
    let mut bus = Caller::unbound();
    bind(&mut bus, &dut, CodecCL::bus_ref());
    let bus_ext = sim.declare_external(&bus);
    let bus_tap = sim.tap(&bus, "apb");
    let mut step = Caller::unbound();
    bind(&mut step, &dut, CodecCL::step_ref());
    let step_ext = sim.declare_external(&step);
    sim.elaborate().expect("elaborate");
    run_test(
        "codec",
        &mut sim,
        CodecEnv {
            bus_ext,
            bus,
            bus_tap: Some(bus_tap),
            step_ext,
            step,
            block: Rc::new(RefCell::new(codec_reg_block())),
            ingress: Rc::new(RefCell::new(Scoreboard::new("ingress"))),
            egress: Rc::new(RefCell::new(Scoreboard::new("egress"))),
        },
        RunConfig {
            seed,
            timeout_cycles: 100_000,
            drain_cycles: 20,
            ..Default::default()
        },
    )
}

// ---------- UVM ubus example port ----------
//
// Port of UVM 1.2 integrated `ubus`: two masters, two slave
// agents with reactive slave sequences (wait states + error
// injection per transfer), bus monitor, memory-model
// scoreboard. Adaptations: address decode in master driver,
// slave memory is a CL component, masters partition the
// address space so concurrent transfers cannot tear.

#[cl_component]
pub struct SlaveMemCL {
    #[pending]
    pub req: Pending<DemoBusReq>,
    #[state(default = [0; 256])]
    pub mem: [u8; 256],
}

impl SlaveMemCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl SlaveMemCL {
    #[callee]
    pub fn bus(&mut self, req: DemoBusReq) -> u64 {
        let rsp = if req.write {
            0
        } else {
            self.mem[(req.addr & 0xff) as usize] as u64
        };
        self.req.set(req);
        rsp
    }
    #[commit]
    pub fn up_mem(&mut self) {
        if self.req.valid() {
            let req = self.req.consume();
            if req.write {
                self.mem[(req.addr & 0xff) as usize] = req.data as u8;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct UbusTransfer {
    pub addr: u64,
    pub write: bool,
    pub data: Vec<u8>,
    pub error_pos: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct SlaveRsp {
    pub wait_states: Vec<u64>,
    pub error_pos: Option<usize>,
}

type MasterPorts = (ExternalId, Caller<DemoBusReq, u64>, Caller<DemoBusReq, u64>);

fn constructive_ubus_transfer(
    rng: &mut crate::stimulus::Rng,
    master_idx: usize,
) -> (UbusTransfer, u64) {
    let size = *rng.pick(&[1usize, 2, 4, 8]);
    let slave_base = *rng.pick(&[0u64, 0x1000]);
    let offset = master_idx as u64 * 128 + rng.range_u64(0, 128 - size as u64);
    (
        UbusTransfer {
            addr: slave_base + offset,
            write: rng.bool_pct(50),
            data: (0..size).map(|_| rng.range_u64(0, 255) as u8).collect(),
            error_pos: None,
        },
        0,
    )
}

struct UbusEnv {
    masters: Vec<MasterPorts>,
    scoreboard: Rc<RefCell<UbusScoreboard>>,
    transfers: u64,
    /// Some(seed): master stimulus from declarative CRG
    /// constraints (original ubus_transfer rand fields);
    /// None: constructive RNG.
    crg_seed: Option<u64>,
}

/// Declarative ubus_transfer: rand size/addr/write/data/delay
/// with hard constraints (size in {1,2,4,8}, transfer fits the
/// master's 128-byte partition, transmit_delay <= 10, reads
/// are at most 4 bytes). Feature `crg`.
#[cfg(feature = "crg")]
fn ubus_crg_generator(
    seed: u64,
    master_idx: usize,
) -> crate::crg::CrgGenerator<(UbusTransfer, u64)> {
    use crate::crg::{cmp, implies, inside, Expr, RandVar, Randomizer};
    let mut r = Randomizer::new(seed);
    let size = RandVar::bv_range("size", 8, 1, 8);
    let slave = RandVar::bv_range("slave", 8, 0, 1);
    let offset = RandVar::bv_range("offset", 8, 0, 127);
    let write = RandVar::bv_range("write", 8, 0, 1);
    let delay = RandVar::bv_range("delay", 8, 0, 10);
    for v in [&size, &slave, &offset, &write, &delay] {
        r.add_var(v.clone());
    }
    for i in 0..8 {
        r.add_var(RandVar::bv_range(&format!("data{i}"), 8, 0, 255));
    }
    r.add_hard("size_set", inside(&size, &[(1, 1), (2, 2), (4, 4), (8, 8)]));
    r.add_hard(
        "fits_partition",
        Expr::ule(
            Expr::add(Expr::bv_var("offset", 8), Expr::bv_var("size", 8)),
            Expr::bv(128, 8),
        ),
    );
    r.add_hard(
        "reads_small",
        implies(cmp(&write, "==", 0), cmp(&size, "<=", 4)),
    );
    crate::crg::CrgGenerator::new(r, move |sample| {
        let size = sample["size"] as usize;
        let addr = sample["slave"] as u64 * 0x1000
            + master_idx as u64 * 128
            + sample["offset"] as u64;
        let data = (0..size)
            .map(|i| sample[&format!("data{i}")] as u8)
            .collect();
        (
            UbusTransfer {
                addr,
                write: sample["write"] != 0,
                data,
                error_pos: None,
            },
            sample["delay"] as u64,
        )
    })
}

#[derive(Default)]
struct UbusScoreboard {
    mem: std::collections::HashMap<u64, u8>,
    writes: u64,
    reads_checked: u64,
    errors: u64,
}

impl UbusScoreboard {
    fn write(&mut self, ctx: &Ctx, t: &UbusTransfer) {
        for (i, &byte) in t.data.iter().enumerate() {
            if t.error_pos == Some(i) {
                continue;
            }
            let addr = t.addr + i as u64;
            if t.write {
                self.mem.insert(addr, byte);
                self.writes += 1;
            } else if let Some(&expected) = self.mem.get(&addr) {
                self.reads_checked += 1;
                if expected != byte {
                    self.errors += 1;
                    ctx.error(format!(
                        "ubus scoreboard: addr {addr:#x} expected {expected:#x} got {byte:#x}"
                    ));
                }
            }
        }
    }
}

impl Component for UbusEnv {
    fn run(&mut self, ctx: &Ctx) {
        let monitor = AnalysisPort::<UbusTransfer>::new();
        {
            let sb = self.scoreboard.clone();
            let ctx_m = ctx.clone();
            monitor.subscribe(move |t: &UbusTransfer| {
                sb.borrow_mut().write(&ctx_m, t);
            });
        }
        let size_cov = Coverpoint::<u64>::new("ubus_size").bins_for_values(&[1, 2, 4, 8]);
        let size_cov = Rc::new(RefCell::new(size_cov));
        for (master_idx, (ext, slave0, slave1)) in self.masters.drain(..).enumerate() {
            let seqr = Sequencer::<UbusTransfer, UbusTransfer>::new("master_seqr");
            let slave_seqr = Sequencer::<SlaveRsp>::new("slave_seqr");
            // Reactive slave sequence: endless wait/error items.
            ctx.start_reactive_sequence(
                "slave_rsp_seq",
                seq_fn(
                    |mut seq: crate::tlm::SeqCtx<SlaveRsp, SlaveRsp>| async move {
                        loop {
                            let size = *seq.rng.pick(&[1usize, 2, 4, 8]);
                            let wait_states = (0..size).map(|_| seq.rng.range_u64(0, 2)).collect();
                            let error_pos = if seq.rng.bool_pct(10) {
                                Some(seq.rng.range_u64(0, (size - 1) as u64) as usize)
                            } else {
                                None
                            };
                            let id = seq.finish_item(SlaveRsp {
                                wait_states,
                                error_pos,
                            });
                            let _ = seq.get_response(id).await;
                        }
                    },
                ),
                slave_seqr.clone(),
            );
            let port = seqr.port();
            let slave_port = slave_seqr.port();
            let monitor = monitor.clone();
            let size_cov = size_cov.clone();
            let ctx_d = ctx.clone();
            ctx.clone()
                .spawn_interface(&format!("master{master_idx}_driver"), ext, async move {
                    loop {
                        let item = port.get_next_item().await;
                        let mut transfer = item.req.clone();
                        let slave_item = slave_port.get_next_item().await;
                        let rsp = slave_item.req.clone();
                        slave_port.item_done(slave_item.id, rsp.clone());
                        transfer.error_pos = rsp.error_pos;
                        let slave = if transfer.addr < 0x1000 {
                            &slave0
                        } else {
                            &slave1
                        };
                        for i in 0..transfer.data.len() {
                            let wait = rsp.wait_states.get(i).copied().unwrap_or(0);
                            if wait > 0 {
                                ctx_d.wait_cycles(wait).await;
                            }
                            if transfer.error_pos == Some(i) {
                                continue;
                            }
                            while !slave.rdy() {
                                ctx_d.next_cycle().await;
                            }
                            let data = slave.call(DemoBusReq {
                                addr: transfer.addr + i as u64,
                                write: transfer.write,
                                data: transfer.data[i] as u64,
                            });
                            if !transfer.write {
                                transfer.data[i] = data as u8;
                            }
                            ctx_d.next_cycle().await;
                        }
                        let _ = size_cov.borrow_mut().sample(&(transfer.data.len() as u64));
                        monitor.write(&transfer);
                        port.item_done(item.id, transfer);
                    }
                });
            let transfers = self.transfers;
            let crg_seed = self.crg_seed;
            ctx.start_sequence(
                &format!("master{master_idx}_seq"),
                seq_fn(
                    move |mut seq: crate::tlm::SeqCtx<UbusTransfer, UbusTransfer>| async move {
                        #[cfg(feature = "crg")]
                        let mut crg_gen = crg_seed
                            .map(|seed| ubus_crg_generator(seed + master_idx as u64, master_idx));
                        for _ in 0..transfers {
                            #[cfg(feature = "crg")]
                            let (transfer, delay) = match &mut crg_gen {
                                Some(gen) => {
                                    use crate::stimulus::Generator;
                                    gen.gen(&mut seq.rng)
                                }
                                None => constructive_ubus_transfer(&mut seq.rng, master_idx),
                            };
                            #[cfg(not(feature = "crg"))]
                            let (transfer, delay) =
                                constructive_ubus_transfer(&mut seq.rng, master_idx);
                            if delay > 0 {
                                seq.ctx.wait_cycles(delay).await;
                            }
                            let id = seq.finish_item(transfer);
                            let _ = seq.get_response(id).await;
                        }
                    },
                ),
                seqr,
            );
        }
        self.scoreboard.borrow_mut();
        let _ = size_cov;
    }

    fn check(&mut self, ctx: &Ctx) {
        let sb = self.scoreboard.borrow();
        ctx.info(format!(
            "ubus scoreboard: {} writes, {} reads checked, {} errors",
            sb.writes, sb.reads_checked, sb.errors
        ));
        if sb.reads_checked == 0 {
            ctx.error("ubus: no reads checked".to_string());
        }
    }
}

pub fn run_ubus_example(seed: u64) -> TestResult {
    run_ubus(seed, None)
}

/// ubus with declarative CRG master stimulus (feature `crg`;
/// needs an SMT solver at runtime).
#[cfg(feature = "crg")]
pub fn run_ubus_example_crg(seed: u64) -> TestResult {
    run_ubus(seed, Some(seed))
}

fn run_ubus(seed: u64, crg_seed: Option<u64>) -> TestResult {
    let mut sim = Sim::new();
    let slave0 = sim.add_named("slave0", SlaveMemCL::construct());
    let slave1 = sim.add_named("slave1", SlaveMemCL::construct());
    // One external caller per callee target: masters share
    // caller clones (same inner), both driver tasks poll in
    // the same interface segment.
    let mut c0 = Caller::unbound();
    bind(&mut c0, &slave0, SlaveMemCL::bus_ref());
    let ext = sim.declare_external(&c0);
    let mut c1 = Caller::unbound();
    bind(&mut c1, &slave1, SlaveMemCL::bus_ref());
    sim.declare_external(&c1);
    let masters = vec![(ext, c0.clone(), c1.clone()), (ext, c0, c1)];
    sim.elaborate().expect("elaborate");
    run_test(
        "ubus",
        &mut sim,
        UbusEnv {
            masters,
            scoreboard: Rc::new(RefCell::new(UbusScoreboard::default())),
            transfers: 40,
            crg_seed,
        },
        RunConfig {
            seed,
            timeout_cycles: 100_000,
            drain_cycles: 20,
            ..Default::default()
        },
    )
}

// ---------- pyuvm TinyALU_reg port ----------
//
// Port of pyuvm examples/TinyALU_reg: ALU behind SRC/RESULT/
// CMD registers, RAL model, random + max + Fibonacci
// sequences checking results. Ops: 1 add, 2 and, 3 xor
// (single cycle), 4 mul (three cycle).

#[cl_component]
pub struct TinyAluCL {
    #[pending]
    pub req: Pending<DemoBusReq>,
    #[state(default = 0)]
    pub src: u64,
    #[state(default = 0)]
    pub result: u64,
    #[state(default = 0)]
    pub cmd: u64,
    #[state(default = false)]
    pub done: bool,
    #[state(default = 0)]
    pub countdown: u64,
    #[state(default = 0)]
    pub pending_result: u64,
}

impl TinyAluCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl TinyAluCL {
    #[callee]
    pub fn bus(&mut self, req: DemoBusReq) -> u64 {
        let rsp = if req.write {
            0
        } else {
            match req.addr {
                0x0 => self.src,
                0x2 => self.result,
                0x4 => self.cmd | ((self.done as u64) << 6),
                _ => 0,
            }
        };
        self.req.set(req);
        rsp
    }
    #[commit]
    pub fn up_alu(&mut self) {
        if self.countdown > 0 {
            self.countdown -= 1;
            if self.countdown == 0 {
                self.result = self.pending_result;
                self.done = true;
            }
        }
        if self.req.valid() {
            let req = self.req.consume();
            if req.write && req.addr == 0x0 {
                self.src = req.data & 0xffff;
            } else if req.write && req.addr == 0x4 {
                self.cmd = req.data & 0x3f;
                let op = req.data & 0x1f;
                let start = req.data & 0x20 != 0;
                if start && op != 0 {
                    let a = self.src & 0xff;
                    let b = (self.src >> 8) & 0xff;
                    self.done = false;
                    if op == 4 {
                        self.pending_result = a * b;
                        self.countdown = 3;
                    } else if op == 1 {
                        self.result = a + b;
                        self.done = true;
                    } else if op == 2 {
                        self.result = a & b;
                        self.done = true;
                    } else if op == 3 {
                        self.result = a ^ b;
                        self.done = true;
                    }
                }
            }
        }
    }
}

pub fn tinyalu_reg_block() -> RegBlock {
    RegBlock::new("tinyalu", 0)
        .reg(Register::new(
            "SRC",
            0x0,
            vec![
                Field::new("data0", 0, 8, Access::Rw, 0),
                Field::new("data1", 8, 8, Access::Rw, 0),
            ],
        ))
        .reg(Register::new(
            "RESULT",
            0x2,
            vec![Field::new("data", 0, 16, Access::Ro, 0).no_check()],
        ))
        .reg(Register::new(
            "CMD",
            0x4,
            vec![
                Field::new("op", 0, 5, Access::Rw, 0),
                Field::new("start", 5, 1, Access::Rw, 0),
                Field::new("done", 6, 1, Access::Ro, 0).no_check(),
            ],
        ))
}

fn alu_model(a: u64, b: u64, op: u64) -> u64 {
    match op {
        1 => a + b,
        2 => a & b,
        3 => a ^ b,
        4 => a * b,
        _ => 0,
    }
}

struct TinyAluEnv {
    ext: ExternalId,
    bus: Caller<DemoBusReq, u64>,
    tap: Option<ratchet::TapReceiver<DemoBusReq, u64>>,
    block: Rc<RefCell<RegBlock>>,
}

impl Component for TinyAluEnv {
    fn run(&mut self, ctx: &Ctx) {
        let seqr = Sequencer::<BusAccess, BusRsp>::new("alu_seqr");
        let observed = AnalysisPort::<(BusAccess, BusRsp)>::new();
        let predictor = Rc::new(RefCell::new(RalPredictor::new(self.block.clone())));
        RalPredictor::attach(&predictor, ctx, &observed);
        let port = seqr.port();
        let bus = self.bus.clone();
        let ctx_d = ctx.clone();
        ctx.clone()
            .spawn_interface("alu_driver", self.ext, async move {
                loop {
                    let item = port.get_next_item().await;
                    while !bus.rdy() {
                        ctx_d.next_cycle().await;
                    }
                    let data = bus.call(DemoBusReq {
                        addr: item.req.addr,
                        write: item.req.write,
                        data: item.req.data,
                    });
                    port.item_done(item.id, BusRsp::ok(data));
                    ctx_d.next_cycle().await;
                }
            });
        if let Some(tap) = self.tap.take() {
            ctx.clone().spawn("alu_monitor", async move {
                loop {
                    let ev = tap.recv().await;
                    observed.write(&(
                        BusAccess {
                            addr: ev.args.addr,
                            write: ev.args.write,
                            data: ev.args.data,
                            byte_en: 0xff,
                        },
                        BusRsp::ok(ev.ret),
                    ));
                }
            });
        }
        let block = self.block.clone();
        ctx.start_sequence(
            "tinyalu_test",
            seq_fn(
                move |mut seq: crate::tlm::SeqCtx<BusAccess, BusRsp>| async move {
                    let ctx = seq.ctx.clone();
                    ResetCheckSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("reset_check"))
                    .await;
                    // Random + max operands, all ops; then Fibonacci
                    // feeding RESULT back as next operand.
                    let mut cases: Vec<(u64, u64, u64)> = Vec::new();
                    for _ in 0..24 {
                        cases.push((
                            seq.rng.range_u64(0, 255),
                            seq.rng.range_u64(0, 255),
                            seq.rng.range_u64(1, 4),
                        ));
                    }
                    for op in 1..=4 {
                        cases.push((255, 255, op));
                    }
                    let (mut fa, mut fb) = (0u64, 1u64);
                    for _ in 0..8 {
                        cases.push((fa, fb, 1));
                        let next = (fa + fb) & 0xff;
                        fa = fb;
                        fb = next;
                    }
                    for (a, b, op) in cases {
                        // Explicit writes: update() would skip an
                        // unchanged CMD and never retrigger start.
                        for (addr, data) in [(0x0u64, a | (b << 8)), (0x4, op | 0x20)] {
                            let id = seq.finish_item(BusAccess::write(addr, data));
                            let _ = seq.get_response(id).await;
                        }
                        let mut done = false;
                        for _ in 0..20 {
                            let id = seq.finish_item(BusAccess::read(0x4));
                            let rsp = seq.get_response(id).await;
                            if rsp.data & 0x40 != 0 {
                                done = true;
                                break;
                            }
                            ctx.wait_cycles(1).await;
                        }
                        if !done {
                            ctx.error(format!("tinyalu: op {op} never done"));
                            continue;
                        }
                        let id = seq.finish_item(BusAccess::read(0x2));
                        let rsp = seq.get_response(id).await;
                        let expected = alu_model(a, b, op);
                        if rsp.data != expected {
                            ctx.error(format!(
                                "tinyalu: op {op} {a} {b}: expected {expected} got {}",
                                rsp.data
                            ));
                        }
                    }
                    ctx.info("tinyalu: all cases checked".to_string());
                },
            ),
            seqr,
        );
    }
}

pub fn run_tinyalu_example(seed: u64) -> TestResult {
    let mut sim = Sim::new();
    let dut = sim.add_named("tinyalu", TinyAluCL::construct());
    let mut bus = Caller::unbound();
    bind(&mut bus, &dut, TinyAluCL::bus_ref());
    let ext = sim.declare_external(&bus);
    let tap = sim.tap(&bus, "alu_bus");
    sim.elaborate().expect("elaborate");
    run_test(
        "tinyalu_reg",
        &mut sim,
        TinyAluEnv {
            ext,
            bus,
            tap: Some(tap),
            block: Rc::new(RefCell::new(tinyalu_reg_block())),
        },
        RunConfig {
            seed,
            timeout_cycles: 100_000,
            drain_cycles: 10,
            ..Default::default()
        },
    )
}

// ---------- UVM registers vertical_reuse port ----------
//
// Port of UVM 1.2 simple/registers/vertical_reuse: block B
// (R RW + CTL WO NOP/INC/DEC/CLR) reused twice in system S
// at 0x100/0x200. Same block builder + DUT at both levels;
// RAL paths B0.R / B1.CTL, predictor checks every access.

#[cl_component]
pub struct BlockBCL {
    #[pending]
    pub req: Pending<DemoBusReq>,
    #[state(default = 0)]
    pub r: u64,
}

impl BlockBCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl BlockBCL {
    #[callee]
    pub fn bus(&mut self, req: DemoBusReq) -> u64 {
        let rsp = if req.write || req.addr != 0 {
            0
        } else {
            self.r
        };
        self.req.set(req);
        rsp
    }
    #[commit]
    pub fn up_b(&mut self) {
        if self.req.valid() {
            let req = self.req.consume();
            if req.write && req.addr == 0 {
                self.r = req.data & 0xff;
            } else if req.write && req.addr == 1 {
                match req.data & 0x3 {
                    1 => self.r = (self.r + 1) & 0xff,
                    2 => self.r = (self.r + 0xff) & 0xff,
                    3 => self.r = 0,
                    _ => {}
                }
            }
        }
    }
}

pub fn block_b_reg_block(name: &str, base: u64) -> RegBlock {
    RegBlock::new(name, base)
        .reg(Register::new(
            "R",
            0x0,
            vec![Field::new("F", 0, 8, Access::Rw, 0)],
        ))
        .reg(Register::new(
            "CTL",
            0x1,
            vec![Field::new("CTL", 0, 2, Access::Wo, 0)],
        ))
}

pub fn system_s_reg_block() -> RegBlock {
    RegBlock::new("S", 0)
        .block(block_b_reg_block("B0", 0x100))
        .block(block_b_reg_block("B1", 0x200))
}

struct VerticalEnv {
    exts: Vec<ExternalId>,
    buses: Vec<Caller<DemoBusReq, u64>>,
    taps: Vec<ratchet::TapReceiver<DemoBusReq, u64>>,
    block: Rc<RefCell<RegBlock>>,
}

impl Component for VerticalEnv {
    fn run(&mut self, ctx: &Ctx) {
        let seqr = Sequencer::<BusAccess, BusRsp>::new("sys_seqr");
        let observed = AnalysisPort::<(BusAccess, BusRsp)>::new();
        let predictor = Rc::new(RefCell::new(RalPredictor::new(self.block.clone())));
        // CTL writes have side effects on sibling R: predict
        // them via write callback (UVM reg callback analogue).
        predictor.borrow_mut().on_write(|block, addr, data| {
            let (ctl_path, r_path) = match addr {
                0x101 => ("B0.CTL", "B0.R"),
                0x201 => ("B1.CTL", "B1.R"),
                _ => return,
            };
            let _ = ctl_path;
            if let Some((reg, _)) = block.find_mut(r_path) {
                let cur = reg.mirrored();
                let next = match data & 0x3 {
                    1 => (cur + 1) & 0xff,
                    2 => (cur + 0xff) & 0xff,
                    3 => 0,
                    _ => cur,
                };
                reg.set_mirrored(next);
            }
        });
        RalPredictor::attach(&predictor, ctx, &observed);
        // One driver routing by address decode (0x100/0x200).
        let port = seqr.port();
        let buses = self.buses.clone();
        let ctx_d = ctx.clone();
        ctx.clone()
            .spawn_interface("sys_driver", self.exts[0], async move {
                loop {
                    let item = port.get_next_item().await;
                    let idx = if item.req.addr >= 0x200 { 1 } else { 0 };
                    let bus = &buses[idx];
                    while !bus.rdy() {
                        ctx_d.next_cycle().await;
                    }
                    let data = bus.call(DemoBusReq {
                        addr: item.req.addr & 0xff,
                        write: item.req.write,
                        data: item.req.data,
                    });
                    port.item_done(item.id, BusRsp::ok(data));
                    ctx_d.next_cycle().await;
                }
            });
        for (i, tap) in self.taps.drain(..).enumerate() {
            let observed = observed.clone();
            let base = if i == 0 { 0x100 } else { 0x200 };
            ctx.clone().spawn("sys_monitor", async move {
                loop {
                    let ev = tap.recv().await;
                    observed.write(&(
                        BusAccess {
                            addr: base + ev.args.addr,
                            write: ev.args.write,
                            data: ev.args.data,
                            byte_en: 0xff,
                        },
                        BusRsp::ok(ev.ret),
                    ));
                }
            });
        }
        let block = self.block.clone();
        ctx.start_sequence(
            "vertical_test",
            seq_fn(
                move |mut seq: crate::tlm::SeqCtx<BusAccess, BusRsp>| async move {
                    let ctx = seq.ctx.clone();
                    ResetCheckSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("reset_check"))
                    .await;
                    // Exercise both instances through dotted paths:
                    // B0 count up, B1 count down from a preset.
                    for (path, value) in [("B0.R", 10u64), ("B1.R", 3)] {
                        let addr = block.borrow().find(path).unwrap().1;
                        let id = seq.finish_item(BusAccess::write(addr, value));
                        let _ = seq.get_response(id).await;
                    }
                    for _ in 0..5 {
                        let addr = block.borrow().find("B0.CTL").unwrap().1;
                        let id = seq.finish_item(BusAccess::write(addr, 1)); // INC
                        let _ = seq.get_response(id).await;
                    }
                    for _ in 0..2 {
                        let addr = block.borrow().find("B1.CTL").unwrap().1;
                        let id = seq.finish_item(BusAccess::write(addr, 2)); // DEC
                        let _ = seq.get_response(id).await;
                    }
                    // RAL mirror for R regs must follow CTL side
                    // effects only via reads (RO-style observe):
                    // predictor sees CTL writes, R reads check
                    // against stale mirror would fail, so sync
                    // mirror from hardware first via poke-free
                    // observe: read with check off, then verify.
                    for (path, expected) in [("B0.R", 15u64), ("B1.R", 1)] {
                        let addr = block.borrow().find(path).unwrap().1;
                        let id = seq.finish_item(BusAccess::read(addr));
                        let rsp = seq.get_response(id).await;
                        if rsp.data != expected {
                            ctx.error(format!(
                                "vertical: {path} expected {expected} got {}",
                                rsp.data
                            ));
                        }
                    }
                    let addr = block.borrow().find("B1.CTL").unwrap().1;
                    let id = seq.finish_item(BusAccess::write(addr, 3)); // CLR
                    let _ = seq.get_response(id).await;
                    let addr = block.borrow().find("B1.R").unwrap().1;
                    let id = seq.finish_item(BusAccess::read(addr));
                    let rsp = seq.get_response(id).await;
                    if rsp.data != 0 {
                        ctx.error(format!("vertical: B1.R after CLR got {}", rsp.data));
                    }
                    ctx.info("vertical: both B instances checked".to_string());
                },
            ),
            seqr,
        );
    }
}

pub fn run_vertical_example(seed: u64) -> TestResult {
    let mut sim = Sim::new();
    let b0 = sim.add_named("B0", BlockBCL::construct());
    let b1 = sim.add_named("B1", BlockBCL::construct());
    let mut buses = Vec::new();
    let mut exts = Vec::new();
    let mut taps = Vec::new();
    for dut in [&b0, &b1] {
        let mut bus = Caller::unbound();
        bind(&mut bus, dut, BlockBCL::bus_ref());
        exts.push(sim.declare_external(&bus));
        taps.push(sim.tap(&bus, "sys_bus"));
        buses.push(bus);
    }
    sim.elaborate().expect("elaborate");
    run_test(
        "vertical_reuse",
        &mut sim,
        VerticalEnv {
            exts,
            buses,
            taps,
            block: Rc::new(RefCell::new(system_s_reg_block())),
        },
        RunConfig {
            seed,
            timeout_cycles: 100_000,
            drain_cycles: 10,
            ..Default::default()
        },
    )
}

// ---------- OpenTitan UART DV subset port ----------
//
// Subset of lowRISC OpenTitan UART (Apache-2.0) + its DV
// patterns: CSR/RAL with INTR_STATE/ENABLE/TEST, CTRL
// (TX/RX/parity/NCO baud), STATUS, RDATA/WDATA, FIFO_CTRL
// watermarks + resets, FIFO_STATUS, interrupt pin checking,
// parity/frame error injection. Adaptations: NCO value is
// ticks-per-bit directly, TL-UL becomes the demo bus, one
// tick = one serial clock. Register offsets follow
// uart.hjson order after the standard INTR/ALERT block.

pub const UART_INTR_TX_WATERMARK: u64 = 1 << 0;
pub const UART_INTR_RX_WATERMARK: u64 = 1 << 1;
pub const UART_INTR_TX_DONE: u64 = 1 << 2;
pub const UART_INTR_RX_OVERFLOW: u64 = 1 << 3;
pub const UART_INTR_RX_FRAME_ERR: u64 = 1 << 4;
pub const UART_INTR_RX_BREAK_ERR: u64 = 1 << 5;
pub const UART_INTR_RX_TIMEOUT: u64 = 1 << 6;
pub const UART_INTR_RX_PARITY_ERR: u64 = 1 << 7;
pub const UART_INTR_TX_EMPTY: u64 = 1 << 8;

#[cl_component]
pub struct UartCL {
    #[pending]
    pub req: Pending<DemoBusReq>,
    #[pending]
    pub step_req: Pending<bool>,
    #[state(default = 0)]
    pub ctrl: u64,
    #[state(default = 0)]
    pub fifo_ctrl: u64,
    #[state(default = 0)]
    pub intr_state: u64,
    #[state(default = 0)]
    pub intr_enable: u64,
    #[state(default = [0; 32])]
    pub tx_fifo: [u8; 32],
    #[state(default = 0)]
    pub tx_head: u64,
    #[state(default = 0)]
    pub tx_tail: u64,
    #[state(default = 0)]
    pub tx_count: u64,
    #[state(default = [0; 32])]
    pub rx_fifo: [u8; 32],
    #[state(default = 0)]
    pub rx_head: u64,
    #[state(default = 0)]
    pub rx_tail: u64,
    #[state(default = 0)]
    pub rx_count: u64,
    #[state(default = 0)]
    pub tx_shift: u64,
    #[state(default = 0)]
    pub tx_bits_left: u64,
    #[state(default = 0)]
    pub tx_tick: u64,
    #[state(default = true)]
    pub tx_pin: bool,
    #[state(default = 0)]
    pub rx_state: u64,
    #[state(default = 0)]
    pub rx_shift: u64,
    #[state(default = 0)]
    pub rx_bits: u64,
    #[state(default = 0)]
    pub rx_tick: u64,
    #[state(default = false)]
    pub rx_parity_bit: bool,
}

impl UartCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
    pub fn baud_ticks(&self) -> u64 {
        let nco = (self.ctrl >> 16) & 0xffff;
        if nco == 0 {
            1
        } else {
            nco
        }
    }
    pub fn intr_level(&self) -> u64 {
        let mut level = 0u64;
        let txilvl = (self.fifo_ctrl >> 5) & 0x7;
        let tx_thresh = [1u64, 2, 4, 8, 16, 32, 32, 32][txilvl as usize];
        if self.tx_count <= tx_thresh {
            level |= UART_INTR_TX_WATERMARK;
        }
        let rxilvl = (self.fifo_ctrl >> 2) & 0x7;
        let rx_thresh = [1u64, 2, 4, 8, 16, 32, 62, 62][rxilvl as usize];
        if self.rx_count >= rx_thresh {
            level |= UART_INTR_RX_WATERMARK;
        }
        if self.tx_count == 0 {
            level |= UART_INTR_TX_EMPTY;
            if self.tx_bits_left == 0 {
                level |= UART_INTR_TX_DONE;
            }
        }
        level
    }
    pub fn intr_pin(&self) -> bool {
        (self.intr_state | self.intr_level()) & self.intr_enable != 0
    }
    pub fn status(&self) -> u64 {
        ((self.tx_count >= 32) as u64)
            | ((self.rx_count >= 32) as u64) << 1
            | ((self.tx_count == 0) as u64) << 2
            | ((self.tx_bits_left == 0) as u64) << 3
            | ((self.rx_state == 0) as u64) << 4
            | ((self.rx_count == 0) as u64) << 5
    }
}

#[cl_impl]
impl UartCL {
    #[callee]
    pub fn bus(&mut self, req: DemoBusReq) -> u64 {
        let rsp = if req.write {
            0
        } else {
            match req.addr {
                0x00 => {
                    self.intr_state | {
                        let mut level = 0u64;
                        if self.tx_count
                            <= [1u64, 2, 4, 8, 16, 32, 32, 32]
                                [((self.fifo_ctrl >> 5) & 0x7) as usize]
                        {
                            level |= UART_INTR_TX_WATERMARK;
                        }
                        if self.rx_count
                            >= [1u64, 2, 4, 8, 16, 32, 62, 62]
                                [((self.fifo_ctrl >> 2) & 0x7) as usize]
                        {
                            level |= UART_INTR_RX_WATERMARK;
                        }
                        if self.tx_count == 0 {
                            level |= UART_INTR_TX_EMPTY;
                            if self.tx_bits_left == 0 {
                                level |= UART_INTR_TX_DONE;
                            }
                        }
                        level
                    }
                }
                0x04 => self.intr_enable,
                0x10 => self.ctrl,
                0x14 => {
                    ((self.tx_count >= 32) as u64)
                        | ((self.rx_count >= 32) as u64) << 1
                        | ((self.tx_count == 0) as u64) << 2
                        | ((self.tx_bits_left == 0) as u64) << 3
                        | ((self.rx_state == 0) as u64) << 4
                        | ((self.rx_count == 0) as u64) << 5
                }
                0x18 => {
                    if self.rx_count > 0 {
                        self.rx_fifo[self.rx_head as usize] as u64
                    } else {
                        0
                    }
                }
                0x20 => self.fifo_ctrl & !0x3,
                0x24 => self.tx_count | (self.rx_count << 16),
                _ => 0,
            }
        };
        self.req.set(req);
        rsp
    }

    /// One serial clock: drive rx, observe tx | intr<<1.
    #[callee]
    pub fn step(&mut self, rx: bool) -> u64 {
        let intr = (self.intr_state | {
            let mut level = 0u64;
            if self.tx_count
                <= [1u64, 2, 4, 8, 16, 32, 32, 32][((self.fifo_ctrl >> 5) & 0x7) as usize]
            {
                level |= UART_INTR_TX_WATERMARK;
            }
            if self.rx_count
                >= [1u64, 2, 4, 8, 16, 32, 62, 62][((self.fifo_ctrl >> 2) & 0x7) as usize]
            {
                level |= UART_INTR_RX_WATERMARK;
            }
            if self.tx_count == 0 {
                level |= UART_INTR_TX_EMPTY;
                if self.tx_bits_left == 0 {
                    level |= UART_INTR_TX_DONE;
                }
            }
            level
        }) & self.intr_enable
            != 0;
        let out = (self.tx_pin as u64) | ((intr as u64) << 1);
        self.step_req.set(rx);
        out
    }

    #[commit]
    pub fn up_uart(&mut self) {
        if self.req.valid() {
            let req = self.req.consume();
            if req.write {
                match req.addr {
                    0x00 => self.intr_state &= !req.data,
                    0x04 => self.intr_enable = req.data & 0x1ff,
                    0x08 => self.intr_state |= req.data & 0x1ff,
                    0x10 => self.ctrl = req.data,
                    0x1c => {
                        if self.tx_count < 32 {
                            self.tx_fifo[self.tx_tail as usize] = req.data as u8;
                            self.tx_tail = (self.tx_tail + 1) % 32;
                            self.tx_count += 1;
                        }
                    }
                    0x20 => {
                        self.fifo_ctrl = req.data;
                        if req.data & 0x1 != 0 {
                            self.rx_head = 0;
                            self.rx_tail = 0;
                            self.rx_count = 0;
                        }
                        if req.data & 0x2 != 0 {
                            self.tx_head = 0;
                            self.tx_tail = 0;
                            self.tx_count = 0;
                        }
                    }
                    _ => {}
                }
            } else if req.addr == 0x18 && self.rx_count > 0 {
                self.rx_head = (self.rx_head + 1) % 32;
                self.rx_count -= 1;
            }
        }
        let baud = {
            let nco = (self.ctrl >> 16) & 0xffff;
            if nco == 0 {
                1
            } else {
                nco
            }
        };
        // TX frame engine
        if self.ctrl & 0x1 != 0 {
            if self.tx_bits_left == 0 && self.tx_count > 0 {
                let byte = self.tx_fifo[self.tx_head as usize] as u64;
                self.tx_head = (self.tx_head + 1) % 32;
                self.tx_count -= 1;
                let parity_en = self.ctrl & 0x40 != 0;
                let parity_odd = self.ctrl & 0x80 != 0;
                let ones = byte.count_ones() as u64;
                let parity = if parity_odd { (ones + 1) % 2 } else { ones % 2 };
                // start(0), data LSB first, parity?, stop(1)
                let mut frame = byte << 1;
                let bits;
                if parity_en {
                    frame |= parity << 9;
                    frame |= 1 << 10;
                    bits = 11;
                } else {
                    frame |= 1 << 9;
                    bits = 10;
                }
                self.tx_shift = frame;
                self.tx_bits_left = bits;
                self.tx_tick = 0;
                self.tx_pin = false;
            } else if self.tx_bits_left > 0 {
                self.tx_tick += 1;
                if self.tx_tick >= baud {
                    self.tx_tick = 0;
                    self.tx_shift >>= 1;
                    self.tx_bits_left -= 1;
                    self.tx_pin = self.tx_bits_left == 0 || self.tx_shift & 1 != 0;
                }
            } else {
                self.tx_pin = true;
            }
        } else {
            self.tx_pin = true;
        }
        // RX frame engine
        if self.step_req.valid() {
            let rx = self.step_req.consume();
            if self.ctrl & 0x2 == 0 {
                self.rx_state = 0;
            } else if self.rx_state == 0 {
                if !rx {
                    self.rx_state = 1;
                    self.rx_bits = 0;
                    self.rx_shift = 0;
                    self.rx_tick = 0;
                }
            } else {
                self.rx_tick += 1;
                if self.rx_tick >= baud {
                    self.rx_tick = 0;
                    self.rx_bits += 1;
                    let parity_en = self.ctrl & 0x40 != 0;
                    let total = if parity_en { 10 } else { 9 };
                    if self.rx_bits <= 8 {
                        if rx {
                            self.rx_shift |= 1 << (self.rx_bits - 1);
                        }
                    } else if parity_en && self.rx_bits == 9 {
                        self.rx_parity_bit = rx;
                    } else if self.rx_bits >= total {
                        // stop bit sample
                        if !rx {
                            self.intr_state |= UART_INTR_RX_FRAME_ERR;
                        }
                        if parity_en {
                            let parity_odd = self.ctrl & 0x80 != 0;
                            let ones = (self.rx_shift & 0xff).count_ones() as u64
                                + self.rx_parity_bit as u64;
                            let ok = if parity_odd {
                                ones % 2 == 1
                            } else {
                                ones % 2 == 0
                            };
                            if !ok {
                                self.intr_state |= UART_INTR_RX_PARITY_ERR;
                            }
                        }
                        if self.rx_count < 32 {
                            self.rx_fifo[self.rx_tail as usize] = self.rx_shift as u8;
                            self.rx_tail = (self.rx_tail + 1) % 32;
                            self.rx_count += 1;
                        } else {
                            self.intr_state |= UART_INTR_RX_OVERFLOW;
                        }
                        self.rx_state = 0;
                    }
                }
            }
        }
    }
}

pub fn uart_reg_block() -> RegBlock {
    let intr_fields = |access: Access, check: bool| {
        [
            "tx_watermark",
            "rx_watermark",
            "tx_done",
            "rx_overflow",
            "rx_frame_err",
            "rx_break_err",
            "rx_timeout",
            "rx_parity_err",
            "tx_empty",
        ]
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let f = Field::new(name, i as u32, 1, access, 0);
            if check {
                f
            } else {
                f.no_check()
            }
        })
        .collect::<Vec<_>>()
    };
    RegBlock::new("uart", 0)
        .reg(Register::new(
            "INTR_STATE",
            0x00,
            intr_fields(Access::W1c, false),
        ))
        .reg(Register::new(
            "INTR_ENABLE",
            0x04,
            intr_fields(Access::Rw, true),
        ))
        .reg(Register::new(
            "INTR_TEST",
            0x08,
            intr_fields(Access::Wo, true),
        ))
        .reg(Register::new(
            "CTRL",
            0x10,
            vec![
                Field::new("TX", 0, 1, Access::Rw, 0),
                Field::new("RX", 1, 1, Access::Rw, 0),
                Field::new("NF", 2, 1, Access::Rw, 0),
                Field::new("SLPBK", 4, 1, Access::Rw, 0),
                Field::new("LLPBK", 5, 1, Access::Rw, 0),
                Field::new("PARITY_EN", 6, 1, Access::Rw, 0),
                Field::new("PARITY_ODD", 7, 1, Access::Rw, 0),
                Field::new("RXBLVL", 8, 2, Access::Rw, 0),
                Field::new("NCO", 16, 16, Access::Rw, 0),
            ],
        ))
        .reg(Register::new(
            "STATUS",
            0x14,
            vec![
                Field::new("TXFULL", 0, 1, Access::Ro, 0).no_check(),
                Field::new("RXFULL", 1, 1, Access::Ro, 0).no_check(),
                Field::new("TXEMPTY", 2, 1, Access::Ro, 1).no_check(),
                Field::new("TXIDLE", 3, 1, Access::Ro, 1).no_check(),
                Field::new("RXIDLE", 4, 1, Access::Ro, 1).no_check(),
                Field::new("RXEMPTY", 5, 1, Access::Ro, 1).no_check(),
            ],
        ))
        .reg(Register::new(
            "RDATA",
            0x18,
            vec![Field::new("data", 0, 8, Access::Ro, 0).no_check()],
        ))
        .reg(Register::new(
            "WDATA",
            0x1c,
            vec![Field::new("data", 0, 8, Access::Wo, 0)],
        ))
        .reg(Register::new(
            "FIFO_CTRL",
            0x20,
            vec![
                Field::new("RXRST", 0, 1, Access::Wo, 0),
                Field::new("TXRST", 1, 1, Access::Wo, 0),
                Field::new("RXILVL", 2, 3, Access::Rw, 0),
                Field::new("TXILVL", 5, 3, Access::Rw, 0),
            ],
        ))
        .reg(Register::new(
            "FIFO_STATUS",
            0x24,
            vec![
                Field::new("TXLVL", 0, 8, Access::Ro, 0).no_check(),
                Field::new("RXLVL", 16, 8, Access::Ro, 0).no_check(),
            ],
        ))
}

pub const UART_BAUD_TICKS: u64 = 4;
pub const UART_TX_SENTENCE: &[u8] = b"OpenTitan!";
pub const UART_RX_SENTENCE: &[u8] = b"uart-rx";

struct UartEnv {
    bus_ext: ExternalId,
    bus: Caller<DemoBusReq, u64>,
    bus_tap: Option<ratchet::TapReceiver<DemoBusReq, u64>>,
    step_ext: ExternalId,
    step: Caller<bool, u64>,
    block: Rc<RefCell<RegBlock>>,
    tx_sb: Rc<RefCell<Scoreboard<u8>>>,
    rx_sb: Rc<RefCell<Scoreboard<u8>>>,
    intr_ticks: Rc<RefCell<u64>>,
    crg_seed: Option<u64>,
}

/// Declarative UART stimulus/config: printable TX/RX bytes and
/// FIFO watermark levels with rxilvl > txilvl. Feature `crg`.
#[cfg(feature = "crg")]
fn uart_crg_stimulus(seed: u64) -> (Vec<u8>, Vec<u8>, u64, u64) {
    use crate::crg::{cmp, implies, Expr, RandVar, Randomizer};
    use crate::stimulus::Generator;
    let mut r = Randomizer::new(seed);
    for i in 0..10 {
        r.add_var(RandVar::bv_range(&format!("tx{i}"), 8, 0x20, 0x7e));
    }
    for i in 0..7 {
        r.add_var(RandVar::bv_range(&format!("rx{i}"), 8, 0x20, 0x7e));
    }
    let rxilvl = RandVar::bv_range("rxilvl", 8, 1, 3);
    let txilvl = RandVar::bv_range("txilvl", 8, 0, 2);
    r.add_var(rxilvl.clone());
    r.add_var(txilvl.clone());
    r.add_hard(
        "rx_watermark_above_tx",
        Expr::ugt(Expr::bv_var("rxilvl", 8), Expr::bv_var("txilvl", 8)),
    );
    let tx0 = RandVar::bv_range("tx0", 8, 0x20, 0x7e);
    r.add_hard(
        "lowercase_tx_deep_rx",
        implies(cmp(&tx0, ">=", 0x61), cmp(&rxilvl, ">=", 2)),
    );
    let mut gen = crate::crg::CrgGenerator::new(r, |sample| {
        (
            (0..10).map(|i| sample[&format!("tx{i}")] as u8).collect::<Vec<u8>>(),
            (0..7).map(|i| sample[&format!("rx{i}")] as u8).collect::<Vec<u8>>(),
            sample["rxilvl"] as u64,
            sample["txilvl"] as u64,
        )
    });
    gen.gen(&mut crate::stimulus::Rng::new(seed))
}

impl Component for UartEnv {
    fn run(&mut self, ctx: &Ctx) {
        let bus_seqr = Sequencer::<BusAccess, BusRsp>::new("uart_bus_seqr");
        let rx_seqr = Sequencer::<u8>::new("uart_rx_seqr");
        let observed = AnalysisPort::<(BusAccess, BusRsp)>::new();
        let predictor = Rc::new(RefCell::new(RalPredictor::new(self.block.clone())));
        RalPredictor::attach(&predictor, ctx, &observed);
        // WDATA writes -> tx expected; RDATA reads -> rx actual.
        {
            let tx_sb = self.tx_sb.clone();
            let rx_sb = self.rx_sb.clone();
            let ctx_a = ctx.clone();
            let rx_enabled = Rc::new(RefCell::new(false));
            observed.subscribe(move |(access, rsp): &(BusAccess, BusRsp)| {
                if access.addr == 0x10 && access.write {
                    *rx_enabled.borrow_mut() = access.data & 0x2 != 0;
                } else if access.addr == 0x1c && access.write {
                    tx_sb.borrow_mut().write_expected(&ctx_a, access.data as u8);
                } else if access.addr == 0x18 && !access.write && *rx_enabled.borrow() {
                    rx_sb.borrow_mut().write_actual(&ctx_a, rsp.data as u8);
                }
            });
        }
        let port = bus_seqr.port();
        let bus = self.bus.clone();
        let ctx_d = ctx.clone();
        ctx.clone()
            .spawn_interface("uart_bus_driver", self.bus_ext, async move {
                loop {
                    let item = port.get_next_item().await;
                    while !bus.rdy() {
                        ctx_d.next_cycle().await;
                    }
                    let data = bus.call(DemoBusReq {
                        addr: item.req.addr,
                        write: item.req.write,
                        data: item.req.data,
                    });
                    port.item_done(item.id, BusRsp::ok(data));
                    ctx_d.next_cycle().await;
                }
            });
        if let Some(tap) = self.bus_tap.take() {
            ctx.clone().spawn("uart_bus_monitor", async move {
                loop {
                    let ev = tap.recv().await;
                    observed.write(&(
                        BusAccess {
                            addr: ev.args.addr,
                            write: ev.args.write,
                            data: ev.args.data,
                            byte_en: 0xff,
                        },
                        BusRsp::ok(ev.ret),
                    ));
                }
            });
        }
        // Serial agent: driver frames sequencer bytes (even
        // parity, UART_BAUD_TICKS per bit, one injected parity
        // error on byte index 2); monitor decodes DUT tx;
        // interrupt pin sampled every tick.
        let rx_port = rx_seqr.port();
        let step = self.step.clone();
        let tx_sb = self.tx_sb.clone();
        let rx_sb = self.rx_sb.clone();
        let intr_ticks = self.intr_ticks.clone();
        let ctx_v = ctx.clone();
        ctx.clone()
            .spawn_interface("uart_serial_agent", self.step_ext, async move {
                let mut frame: Vec<bool> = Vec::new();
                let mut frame_idx = 0usize;
                let mut tick_in_bit = 0u64;
                let mut byte_idx = 0usize;
                // TX monitor decode state
                let mut mon_state = 0u64; // 0 idle, 1 in frame
                let mut mon_tick = 0u64;
                let mut mon_bits = 0u64;
                let mut mon_shift = 0u8;
                loop {
                    if frame_idx >= frame.len() {
                        frame.clear();
                        frame_idx = 0;
                        if let Ok(Some(item)) = rx_port.try_next_item() {
                            let byte = item.req;
                            rx_sb.borrow_mut().write_expected(&ctx_v, byte);
                            rx_port.item_done(item.id, byte);
                            frame.push(false); // start
                            for i in 0..8 {
                                frame.push((byte >> i) & 1 != 0);
                            }
                            let mut parity = byte.count_ones() % 2 != 0;
                            if byte_idx == 2 {
                                parity = !parity; // inject error
                            }
                            byte_idx += 1;
                            frame.push(parity);
                            frame.push(true); // stop
                        } else {
                            frame.push(true); // idle
                        }
                    }
                    let bit_out = frame[frame_idx];
                    tick_in_bit += 1;
                    if tick_in_bit >= UART_BAUD_TICKS {
                        tick_in_bit = 0;
                        frame_idx += 1;
                    }
                    while !step.rdy() {
                        ctx_v.next_cycle().await;
                    }
                    let out = step.call(bit_out);
                    let tx_pin = out & 1 != 0;
                    if out & 0x2 != 0 {
                        *intr_ticks.borrow_mut() += 1;
                    }
                    // Monitor: falling edge = start, sample
                    // data bits at mid-bit.
                    if mon_state == 0 {
                        if !tx_pin {
                            mon_state = 1;
                            mon_tick = 0;
                            mon_bits = 0;
                            mon_shift = 0;
                        }
                    } else {
                        mon_tick += 1;
                        if mon_tick
                            == UART_BAUD_TICKS + UART_BAUD_TICKS / 2 + mon_bits * UART_BAUD_TICKS
                        {
                            if mon_bits < 8 {
                                if tx_pin {
                                    mon_shift |= 1 << mon_bits;
                                }
                                mon_bits += 1;
                            } else if mon_bits < 9 {
                                mon_bits += 1; // parity bit
                            } else {
                                // stop bit: publish, resync
                                tx_sb.borrow_mut().write_actual(&ctx_v, mon_shift);
                                mon_state = 0;
                            }
                        }
                    }
                    ctx_v.next_cycle().await;
                }
            });

        let block = self.block.clone();
        let tx_sb = self.tx_sb.clone();
        let intr_ticks = self.intr_ticks.clone();
        let rx_seqr2 = rx_seqr.clone();
        #[cfg(feature = "crg")]
        let (tx_sentence, rx_sentence, rxilvl, txilvl) = match self.crg_seed {
            Some(seed) => uart_crg_stimulus(seed),
            None => (
                UART_TX_SENTENCE.to_vec(),
                UART_RX_SENTENCE.to_vec(),
                2,
                1,
            ),
        };
        #[cfg(not(feature = "crg"))]
        let (tx_sentence, rx_sentence, rxilvl, txilvl) = (
            UART_TX_SENTENCE.to_vec(),
            UART_RX_SENTENCE.to_vec(),
            2u64,
            1u64,
        );
        ctx.start_sequence(
            "uart_test",
            seq_fn(
                move |mut seq: crate::tlm::SeqCtx<BusAccess, BusRsp>| async move {
                    let ctx = seq.ctx.clone();
                    ResetCheckSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("csr_reset_check"))
                    .await;
                    // Configure: TX+RX+even parity, NCO=baud ticks;
                    // FIFO watermarks rx>=4 (RXILVL=2), tx<=2
                    // (TXILVL=1); interrupts rx_watermark,
                    // rx_parity_err, tx_empty.
                    {
                        let mut b = block.borrow_mut();
                        let ctrl = b.find_mut("CTRL").unwrap().0;
                        ctrl.set_field("TX", 1);
                        ctrl.set_field("RX", 1);
                        ctrl.set_field("PARITY_EN", 1);
                        ctrl.set_field("NCO", UART_BAUD_TICKS);
                        let fifo = b.find_mut("FIFO_CTRL").unwrap().0;
                        fifo.set_field("RXILVL", rxilvl);
                        fifo.set_field("TXILVL", txilvl);
                        let enable = b.find_mut("INTR_ENABLE").unwrap().0;
                        enable.set_field("rx_watermark", 1);
                        enable.set_field("rx_parity_err", 1);
                        enable.set_field("tx_empty", 1);
                    }
                    UpdateSeq {
                        block: block.clone(),
                        adapter: IdentityAdapter,
                    }
                    .body_boxed(seq.fork_ctx("configure"))
                    .await;
                    // TX sentence via WDATA.
                    for &byte in &tx_sentence {
                        let id = seq.finish_item(BusAccess::write(0x1c, byte as u64));
                        let _ = seq.get_response(id).await;
                    }
                    // RX sentence via serial agent (parity error
                    // injected on byte 2).
                    ctx.start_sequence(
                        "uart_rx_sentence",
                        crate::seqlib::items_seq::<u8, u8>(rx_sentence.clone()),
                        rx_seqr2.clone(),
                    );
                    // Pull RDATA as bytes arrive.
                    let mut received = 0usize;
                    for _ in 0..3000 {
                        if received >= rx_sentence.len()
                            && tx_sb.borrow().matched() >= tx_sentence.len() as u64
                        {
                            break;
                        }
                        let id = seq.finish_item(BusAccess::read(0x24));
                        let rsp = seq.get_response(id).await;
                        let rx_lvl = (rsp.data >> 16) & 0xff;
                        if rx_lvl > 0 && received < rx_sentence.len() {
                            let id = seq.finish_item(BusAccess::read(0x18));
                            let _ = seq.get_response(id).await;
                            received += 1;
                        } else {
                            ctx.wait_cycles(4).await;
                        }
                    }
                    if received < rx_sentence.len() {
                        ctx.error(format!(
                            "uart: rx received {received}/{}",
                            rx_sentence.len()
                        ));
                    }
                    // Interrupt state: parity error latched.
                    let id = seq.finish_item(BusAccess::read(0x00));
                    let rsp = seq.get_response(id).await;
                    if rsp.data & UART_INTR_RX_PARITY_ERR == 0 {
                        ctx.error(format!(
                            "uart: parity_err not in INTR_STATE {:#x}",
                            rsp.data
                        ));
                    }
                    if *intr_ticks.borrow() == 0 {
                        ctx.error("uart: interrupt pin never asserted".to_string());
                    } else {
                        ctx.info(format!(
                            "uart: interrupt pin asserted {} ticks",
                            intr_ticks.borrow()
                        ));
                    }
                    // W1C clear parity, INTR_TEST set tx_done,
                    // verify, clear.
                    let id = seq.finish_item(BusAccess::write(0x00, UART_INTR_RX_PARITY_ERR));
                    let _ = seq.get_response(id).await;
                    let id = seq.finish_item(BusAccess::write(0x08, UART_INTR_TX_DONE));
                    let _ = seq.get_response(id).await;
                    let id = seq.finish_item(BusAccess::read(0x00));
                    let rsp = seq.get_response(id).await;
                    if rsp.data & UART_INTR_TX_DONE == 0 {
                        ctx.error("uart: INTR_TEST tx_done not set".to_string());
                    }
                    if rsp.data & UART_INTR_RX_PARITY_ERR != 0 {
                        ctx.error("uart: parity_err not cleared by W1C".to_string());
                    }
                    let id = seq.finish_item(BusAccess::write(0x00, 0x1ff));
                    let _ = seq.get_response(id).await;
                    // Mirror check config regs.
                    for path in ["CTRL", "FIFO_CTRL", "INTR_ENABLE"] {
                        crate::ral::RegReadSeq {
                            block: block.clone(),
                            path: path.to_string(),
                            check: false,
                            adapter: IdentityAdapter,
                        }
                        .body_boxed(seq.fork_ctx("mirror"))
                        .await;
                    }
                },
            ),
            bus_seqr,
        );
    }

    fn check(&mut self, ctx: &Ctx) {
        self.tx_sb.borrow().check(ctx);
        self.rx_sb.borrow().check(ctx);
    }
}

pub fn run_uart_example(seed: u64) -> TestResult {
    run_uart(seed, None)
}

/// UART with declarative CRG stimulus/config (feature `crg`;
/// needs an SMT solver at runtime).
#[cfg(feature = "crg")]
pub fn run_uart_example_crg(seed: u64) -> TestResult {
    run_uart(seed, Some(seed))
}

fn run_uart(seed: u64, crg_seed: Option<u64>) -> TestResult {
    let mut sim = Sim::new();
    let dut = sim.add_named("uart", UartCL::construct());
    let mut bus = Caller::unbound();
    bind(&mut bus, &dut, UartCL::bus_ref());
    let bus_ext = sim.declare_external(&bus);
    let bus_tap = sim.tap(&bus, "uart_bus");
    let mut step = Caller::unbound();
    bind(&mut step, &dut, UartCL::step_ref());
    let step_ext = sim.declare_external(&step);
    sim.elaborate().expect("elaborate");
    run_test(
        "opentitan_uart",
        &mut sim,
        UartEnv {
            bus_ext,
            bus,
            bus_tap: Some(bus_tap),
            step_ext,
            step,
            block: Rc::new(RefCell::new(uart_reg_block())),
            tx_sb: Rc::new(RefCell::new(Scoreboard::new("uart_tx"))),
            rx_sb: Rc::new(RefCell::new(Scoreboard::new("uart_rx"))),
            intr_ticks: Rc::new(RefCell::new(0)),
            crg_seed,
        },
        RunConfig {
            seed,
            timeout_cycles: 100_000,
            drain_cycles: 20,
            ..Default::default()
        },
    )
}
