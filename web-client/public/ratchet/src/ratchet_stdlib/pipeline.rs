//! A small in-order 3-stage pipeline (fetch -> decode -> execute ->
//! retire sink) written as a hierarchy of CL components, as an
//! end-to-end modeling exercise for the MVP.
//!
//! Structure and flow:
//!
//! ```text
//!   FetchCL --enq(bypass)--> BypassQueueCL<FetchPkt,2> --deq--> DecodeCL
//!   DecodeCL --enq(pipe)--> NormalQueueCL<DecPkt,2> --deq--> ExecuteCL
//!   ExecuteCL --recv--> RetireSinkCL
//!   ExecuteCL --redirect(bypass)--> FetchCL
//! ```
//!
//! - Fetch holds the PC and a fixed-size instruction memory, issues one
//!   instruction per cycle while the fetch->decode queue accepts, and
//!   stalls (counted in `stall_cycles`) when it does not.
//! - Decode is a pass-through stage with a one-entry holding slot; it
//!   stalls under backpressure from the decode->execute queue.
//! - Execute completes most ops in the cycle it dequeues them. DIV
//!   occupies execute for `DIV_LATENCY` cycles total; while it does,
//!   execute does not dequeue, both queues fill, decode holds, and
//!   fetch stalls — backpressure propagates the whole way.
//! - A taken branch resolves in execute and calls fetch's `redirect`
//!   (vis = bypass, so fetch sees it the same cycle and issues no
//!   further wrong-path instruction). Younger instructions already in
//!   the queues are flushed at execute ingress: execute drops dequeued
//!   packets until the first packet fetched after the redirect, which
//!   fetch marks `fresh`. Dropped packets are counted in `dropped`.
//! - The register file lives in execute (`#[state]`), written through
//!   `regs_next` on completion, so a dependent instruction executing
//!   the next cycle reads the updated value after COMMIT.

use ratchet::{bind, Caller, CompHandle, Next, Pending, Sim};
use ratchet::{cl_component, cl_impl, ClTrace};

use crate::{BypassQueueCL, NormalQueueCL};

pub const PROG_LEN: usize = 16;
pub const DIV_LATENCY: u32 = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug, ClTrace)]
pub enum Op {
    Addi,
    Add,
    Sub,
    Div,
    Beq,
    Bne,
    Halt,
}

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct Instr {
    pub op: Op,
    pub rd: u8,
    pub rs1: u8,
    pub rs2: u8,
    pub imm: i64,
    pub target: u32,
}

const fn instr(op: Op, rd: u8, rs1: u8, rs2: u8, imm: i64, target: u32) -> Instr {
    Instr { op, rd, rs1, rs2, imm, target }
}
const fn addi(rd: u8, rs1: u8, imm: i64) -> Instr {
    instr(Op::Addi, rd, rs1, 0, imm, 0)
}
const fn add(rd: u8, rs1: u8, rs2: u8) -> Instr {
    instr(Op::Add, rd, rs1, rs2, 0, 0)
}
const fn sub(rd: u8, rs1: u8, rs2: u8) -> Instr {
    instr(Op::Sub, rd, rs1, rs2, 0, 0)
}
const fn div(rd: u8, rs1: u8, rs2: u8) -> Instr {
    instr(Op::Div, rd, rs1, rs2, 0, 0)
}
const fn beq(rs1: u8, rs2: u8, target: u32) -> Instr {
    instr(Op::Beq, 0, rs1, rs2, 0, target)
}
const fn bne(rs1: u8, rs2: u8, target: u32) -> Instr {
    instr(Op::Bne, 0, rs1, rs2, 0, target)
}
const fn halt(rs1: u8) -> Instr {
    instr(Op::Halt, 0, rs1, 0, 0, 0)
}

/// The demo program. Retired path: 0..=9, 12, 13, 14, 15.
/// pc 6 is a not-taken branch; pc 9 is taken to 12, flushing the
/// already-fetched pcs 10 and 11 (and any stale copies of 12+).
pub fn demo_program() -> [Instr; PROG_LEN] {
    [
        addi(1, 0, 6),    // 0:  r1 = 6
        addi(2, 0, 3),    // 1:  r2 = 3
        add(3, 1, 2),     // 2:  r3 = r1 + r2 = 9
        div(4, 3, 2),     // 3:  r4 = r3 / r2 = 3   (multi-cycle)
        addi(5, 4, 4),    // 4:  r5 = r4 + 4 = 7    (depends on DIV)
        add(6, 5, 5),     // 5:  r6 = r5 + r5 = 14
        beq(6, 1, 8),     // 6:  r6 == r1? 14 != 6, not taken
        addi(7, 6, 1),    // 7:  r7 = r6 + 1 = 15
        sub(7, 7, 2),     // 8:  r7 = r7 - r2 = 12
        bne(7, 0, 12),    // 9:  r7 != 0, taken -> 12
        addi(1, 0, 999),  // 10: flushed, must never retire
        addi(2, 0, 999),  // 11: flushed, must never retire
        addi(1, 7, 8),    // 12: r1 = r7 + 8 = 20
        add(2, 1, 4),     // 13: r2 = r1 + r4 = 23
        sub(3, 2, 6),     // 14: r3 = r2 - r6 = 9
        halt(3),          // 15: halt, result = r3 = 9
    ]
}

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct FetchPkt {
    pub pc: u32,
    pub instr: Instr,
    /// First instruction fetched after a redirect.
    pub fresh: bool,
}

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct DecPkt {
    pub pc: u32,
    pub instr: Instr,
    pub fresh: bool,
    pub latency: u32,
}

#[derive(Clone, Copy, Debug, ClTrace)]
pub struct RetirePkt {
    pub pc: u32,
    pub result: i64,
    pub halt: bool,
}

// ============================ fetch ============================

#[cl_component(synth)]
pub struct FetchCL {
    #[state(default = 0)]
    pub pc: u32,
    #[next]
    pub pc_next: Next<u32>,
    #[state(default = false)]
    pub halted: bool,
    #[next]
    pub halted_next: Next<bool>,
    #[state(default = false)]
    pub need_fresh: bool,
    #[next]
    pub need_fresh_next: Next<bool>,
    #[state(default = 0)]
    pub stall_cycles: u64,
    #[next]
    pub stall_cycles_next: Next<u64>,
    #[state(default = 0)]
    pub issued: u64,
    #[next]
    pub issued_next: Next<u64>,
    #[pending(vis = bypass)]
    pub redir: Pending<u32>,
    #[caller]
    pub send: Caller<FetchPkt, ()>,
    pub imem: [Instr; PROG_LEN],
}

impl FetchCL {
    pub fn construct(imem: [Instr; PROG_LEN]) -> Self {
        Self::cl_new(imem)
    }
}

#[cl_impl]
impl FetchCL {
    /// Redirect from execute. vis = bypass: the setting action
    /// (execute's completion) is sequenced before `up_fetch`, so fetch
    /// consumes the redirect in the same cycle the branch resolves and
    /// issues nothing wrong-path that cycle.
    #[callee(vis = bypass)]
    #[requires(true)]
    #[ensures(ok)]
    pub fn redirect(&mut self, target: u32) {
        self.redir.set(target);
    }

    #[once]
    pub fn up_fetch(&mut self) {
        if self.redir.valid() {
            let target = self.redir.consume();
            self.pc_next.set(target);
            self.need_fresh_next.set(true);
        } else if !self.halted {
            if self.pc as usize >= PROG_LEN {
                self.halted_next.set(true);
            } else {
                let instr = self.imem[self.pc as usize];
                let pkt = FetchPkt { pc: self.pc, instr, fresh: self.need_fresh };
                if self.send.try_call(pkt).is_some() {
                    self.pc_next.set(self.pc + 1);
                    self.issued_next.set(self.issued + 1);
                    if self.need_fresh {
                        self.need_fresh_next.set(false);
                    }
                    if instr.op == Op::Halt {
                        self.halted_next.set(true);
                    }
                } else {
                    // Fetch->decode queue full: backpressure reached fetch.
                    self.stall_cycles_next.set(self.stall_cycles + 1);
                }
            }
        }
    }
}

// ============================ decode ============================

#[cl_component(synth)]
pub struct DecodeCL {
    #[pending]
    pub held: Pending<DecPkt>,
    #[state(default = 0)]
    pub forwarded: u64,
    #[next]
    pub forwarded_next: Next<u64>,
    #[state(default = 0)]
    pub stall_cycles: u64,
    #[next]
    pub stall_cycles_next: Next<u64>,
    #[caller]
    pub deq_in: Caller<(), FetchPkt>,
    #[caller]
    pub send: Caller<DecPkt, ()>,
}

impl DecodeCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl DecodeCL {
    #[once]
    pub fn up_decode(&mut self) {
        // One packet in flight through decode: the held packet if any,
        // else a fresh dequeue from the bypass queue (same-cycle
        // visibility of fetch's enqueue). Forward it if the
        // decode->execute queue accepts; otherwise hold it.
        let mut fwd: Option<DecPkt> = None;
        let mut from_held = false;
        if self.held.valid() {
            fwd = Some(self.held.peek());
            from_held = true;
        } else {
            match self.deq_in.try_call(()) {
                Some(p) => {
                    let latency = match p.instr.op {
                        Op::Div => DIV_LATENCY,
                        _ => 1,
                    };
                    fwd = Some(DecPkt {
                        pc: p.pc,
                        instr: p.instr,
                        fresh: p.fresh,
                        latency,
                    });
                }
                None => {}
            }
        }
        match fwd {
            Some(d) => {
                if self.send.try_call(d).is_some() {
                    self.forwarded_next.set(self.forwarded + 1);
                    if from_held {
                        self.held.consume();
                    }
                } else if from_held {
                    self.stall_cycles_next.set(self.stall_cycles + 1);
                } else {
                    self.held.set(d);
                    self.stall_cycles_next.set(self.stall_cycles + 1);
                }
            }
            None => {}
        }
    }
}

// ============================ execute ============================

#[cl_component(synth)]
pub struct ExecuteCL {
    #[state(default = [0; 8])]
    pub regs: [i64; 8],
    #[next]
    pub regs_next: Next<[i64; 8]>,
    #[pending]
    pub cur: Pending<DecPkt>,
    #[state(default = 0)]
    pub div_rem: u32,
    #[next]
    pub div_rem_next: Next<u32>,
    #[state(default = false)]
    pub flushing: bool,
    #[next]
    pub flushing_next: Next<bool>,
    #[state(default = 0)]
    pub dropped: u64,
    #[next]
    pub dropped_next: Next<u64>,
    #[state(default = 0)]
    pub completed: u64,
    #[next]
    pub completed_next: Next<u64>,
    #[caller]
    pub deq_in: Caller<(), DecPkt>,
    #[caller]
    pub retire: Caller<RetirePkt, ()>,
    #[caller]
    pub redirect: Caller<u32, ()>,
}

impl ExecuteCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
}

#[cl_impl]
impl ExecuteCL {
    // Register-file writeback is the natural array pairing:
    // `regs_next: Next<[i64; 8]>` auto-commits into `regs: [i64; 8]`
    // in COMMIT (§1).
    #[once]
    pub fn up_exec(&mut self) {
        let mut complete: Option<DecPkt> = None;
        if self.cur.valid() {
            // Multi-cycle op in progress: execute does not dequeue,
            // so the decode->execute queue fills and backpressure
            // propagates to decode and fetch.
            if self.div_rem > 1 {
                self.div_rem_next.set(self.div_rem - 1);
            } else {
                complete = Some(self.cur.consume());
                self.div_rem_next.set(0);
            }
        } else {
            match self.deq_in.try_call(()) {
                Some(pkt) => {
                    if self.flushing && !pkt.fresh {
                        // Younger than a taken branch: flush.
                        self.dropped_next.set(self.dropped + 1);
                    } else {
                        if self.flushing && pkt.fresh {
                            self.flushing_next.set(false);
                        }
                        if pkt.latency > 1 {
                            self.cur.set(pkt);
                            self.div_rem_next.set(pkt.latency - 1);
                        } else {
                            complete = Some(pkt);
                        }
                    }
                }
                None => {}
            }
        }

        match complete {
            Some(pkt) => {
                let a = self.regs[pkt.instr.rs1 as usize];
                let b = self.regs[pkt.instr.rs2 as usize];
                let (result, write, taken) = match pkt.instr.op {
                    Op::Addi => (a + pkt.instr.imm, true, false),
                    Op::Add => (a + b, true, false),
                    Op::Sub => (a - b, true, false),
                    Op::Div => (a / b, true, false),
                    Op::Beq => (if a == b { 1 } else { 0 }, false, a == b),
                    Op::Bne => (if a != b { 1 } else { 0 }, false, a != b),
                    Op::Halt => (a, false, false),
                };
                if write {
                    let mut nr = self.regs;
                    nr[pkt.instr.rd as usize] = result;
                    self.regs_next.set(nr);
                }
                let rp = RetirePkt {
                    pc: pkt.pc,
                    result,
                    halt: pkt.instr.op == Op::Halt,
                };
                assert!(
                    self.retire.try_call(rp).is_some(),
                    "retire sink must always accept (its slot is consumed in COMMIT)"
                );
                self.completed_next.set(self.completed + 1);
                if taken {
                    assert!(
                        self.redirect.try_call(pkt.instr.target).is_some(),
                        "fetch redirect slot must be free when a branch resolves"
                    );
                    self.flushing_next.set(true);
                }
            }
            None => {}
        }
    }
}

// ============================ retire sink ============================

// Synth-marked (D1 decision 2026-12-25): the retire log is a
// fixed 64-entry register file and capacity is
// readiness-enforced (`count < 64`), so a full log backpressures
// execute (its always-accept assertion fires) instead of an
// out-of-bounds log write. TopPipelineCL below is synth-marked
// likewise, as TopCL is: pure wiring over synth children.
#[cl_component(synth)]
pub struct RetireSinkCL {
    #[pending]
    pub req: Pending<RetirePkt>,
    #[state(default = 0)]
    pub count: u64,
    #[state(default = false)]
    pub halted: bool,
    #[state(default = [0; 64])]
    pub log_pc: [u32; 64],
    #[state(default = [0; 64])]
    pub log_result: [i64; 64],
}

impl RetireSinkCL {
    pub fn construct() -> Self {
        Self::cl_new()
    }
    pub fn trace(&self) -> Vec<(u32, i64)> {
        (0..self.count as usize)
            .map(|i| (self.log_pc[i], self.log_result[i]))
            .collect()
    }
}

#[cl_impl]
impl RetireSinkCL {
    #[callee(rdy = self.count < 64)]
    #[requires(self.count < 64)]
    #[ensures(ok)]
    pub fn recv(&mut self, pkt: RetirePkt) {
        self.req.set(pkt);
    }

    /// Testbench status poll, exposed through the top.
    #[callee]
    pub fn retired_count(&self) -> u64 {
        self.count
    }

    #[commit]
    pub fn up_log(&mut self) {
        if self.req.valid() {
            let p = self.req.consume();
            self.log_pc[self.count as usize] = p.pc;
            self.log_result[self.count as usize] = p.result;
            self.count += 1;
            if p.halt {
                self.halted = true;
            }
        }
    }
}

// ============================ top ============================

/// Top: fetch -> BypassQueue -> decode -> NormalQueue -> execute ->
/// retire sink, with execute's redirect bound back to fetch.
/// Subcomponents are registered and bound in `construct`.
/// Synth-marked pure wiring over synth children (as TopCL).
#[cl_component(synth)]
pub struct TopPipelineCL {
    /// Forwarded testbench interface: poll the retired count.
    #[caller]
    pub status: Caller<(), u64>,
    pub fetch: CompHandle<FetchCL>,
    pub fd_queue: CompHandle<BypassQueueCL<FetchPkt, 2>>,
    pub decode: CompHandle<DecodeCL>,
    pub de_queue: CompHandle<NormalQueueCL<DecPkt, 2>>,
    pub execute: CompHandle<ExecuteCL>,
    pub sink: CompHandle<RetireSinkCL>,
}

impl TopPipelineCL {
    pub fn construct(sim: &mut Sim, imem: [Instr; PROG_LEN]) -> CompHandle<TopPipelineCL> {
        // Instance names are the waveform scope paths (§9.1).
        let fetch = sim.add_named("fetch", FetchCL::construct(imem));
        let fd_queue = sim.add_named("fd_queue", BypassQueueCL::<FetchPkt, 2>::construct());
        let decode = sim.add_named("decode", DecodeCL::construct());
        let de_queue = sim.add_named("de_queue", NormalQueueCL::<DecPkt, 2>::construct());
        let execute = sim.add_named("execute", ExecuteCL::construct());
        let sink = sim.add_named("sink", RetireSinkCL::construct());

        bind(&mut fetch.borrow_mut().send, &fd_queue, BypassQueueCL::enq_ref());
        bind(&mut decode.borrow_mut().deq_in, &fd_queue, BypassQueueCL::deq_ref());
        bind(&mut decode.borrow_mut().send, &de_queue, NormalQueueCL::enq_ref());
        bind(&mut execute.borrow_mut().deq_in, &de_queue, NormalQueueCL::deq_ref());
        bind(&mut execute.borrow_mut().retire, &sink, RetireSinkCL::recv_ref());
        bind(&mut execute.borrow_mut().redirect, &fetch, FetchCL::redirect_ref());

        let top = sim.add_named(
            "top",
            TopPipelineCL::cl_new(fetch, fd_queue, decode, de_queue, execute, sink.clone()),
        );
        bind(&mut top.borrow_mut().status, &sink, RetireSinkCL::retired_count_ref());
        top
    }
}

#[cl_impl]
impl TopPipelineCL {}
