//! Model fuzzer (SV P1 gate): random in-subset components,
//! CL-vs-SV cycle equivalence.
//!
//! The generator produces a random synth-subset component as Rust
//! source text from a template family whose schedule is
//! ambiguity-free by construction (unique consumer / call site,
//! `vis` classes witnessing every observable pair, one
//! `order_before` witness for the optional payload-write callee).
//! The identical source text feeds both sides: a scratch crate
//! compiles it against `ratchet` for the CL run, and
//! [`crate::emit`] lowers it to SystemVerilog. Seeded random
//! stimulus (ready/valid toggling with a directed stall prefix)
//! drives both; per cycle the harness compares callee
//! ready/return, caller fired transfers, and internal
//! register/slot-version probes, exactly as the directed
//! equivalence harness in `tests/equivalence.rs` does.
//!
//! Fault discipline: generated arithmetic is wrapping /
//! saturating / checked / masked-plain, shifts are by small
//! constants, divisors are nonzero constants or a nonzero config
//! field, and slot sets are guarded by valid/consumed tests, so
//! a CL fault or a generated SV assertion firing is a generator
//! bug and is classified as such, never silently dropped.
//! Elaboration or emission rejection is likewise recorded with
//! its reason (reject-and-continue with statistics); the
//! generator is designed to make both rare.
//!
//! Failures (divergence, CL fault, SV assertion, tool failure)
//! save a repro artifact — model source, emitted SV, stimulus,
//! first mismatch — under `target/fuzz-failures/` (override with
//! `RATCHET_SV_FUZZ_FAILURES`), never silent.
//!
//! Tool discovery matches the equivalence harness:
//! `RATCHET_SV_VERILATOR` / `PATH`, `RATCHET_SV_IVERILOG` /
//! `PATH`; absent tools print an explicit SKIP line and
//! `RATCHET_SV_REQUIRE_TOOLS=1` makes absence an error.

use crate::{emit, EmitConfig, Emitted, PortKind, SourceFile};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

// ------------------------------ RNG ------------------------------

/// Deterministic xorshift64* (same generator as the directed
/// harness); every model and stimulus derives from its seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn bit(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
    fn range(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.range(xs.len() as u64) as usize]
    }
}

// --------------------------- model shape ---------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Payload {
    U64,
    U32,
    I32,
    Bits12,
    Pair,
    Msg,
    OptU32,
    ArrayU16,
    Tuple,
}

impl Payload {
    fn ty(self) -> &'static str {
        match self {
            Payload::U64 => "u64",
            Payload::U32 => "u32",
            Payload::I32 => "i32",
            Payload::Bits12 => "Bits<12>",
            Payload::Pair => "Pair",
            Payload::Msg => "Msg",
            Payload::OptU32 => "Option<u32>",
            Payload::ArrayU16 => "[u16; 3]",
            Payload::Tuple => "(u32, bool)",
        }
    }
    /// `let v: u64 = <extract>;` from payload local `m`.
    fn extract(self) -> &'static str {
        match self {
            Payload::U64 => "m",
            Payload::U32 => "m as u64",
            Payload::I32 => "m as i64 as u64",
            Payload::Bits12 => "m.to_u64()",
            Payload::Pair => "(m.x as u64) ^ ((m.flag as u64) << 17)",
            Payload::Msg => {
                "match m { Msg::Data(d) => d, Msg::Pair(a, b) => (a as u64) ^ ((b as u64) << 9), Msg::Idle => 0x1d1e }"
            }
            Payload::OptU32 => "(m.unwrap_or(0) as u64) ^ ((m.is_some() as u64) << 21)",
            Payload::ArrayU16 => {
                "(m[0] as u64) ^ ((m[1] as u64) << 5) ^ ((m[2] as u64) << 11)"
            }
            Payload::Tuple => "(m.0 as u64) ^ ((m.1 as u64) << 13)",
        }
    }
    /// Scratch-driver constructor from the packed stimulus value.
    fn arg_of(self) -> String {
        let body: String = match self {
            Payload::U64 => "x as u64".into(),
            Payload::U32 => "x as u32".into(),
            Payload::I32 => "x as u32 as i32".into(),
            Payload::Bits12 => "Bits::<12>::from_u64(x as u64)".into(),
            Payload::Pair => "Pair { x: (x >> 1) as u32, flag: x & 1 == 1 }".into(),
            Payload::Msg => "match (x >> 64) as u64 { 0 => Msg::Data(x as u64), \
                             1 => Msg::Pair((x >> 32) as u32, x as u32), _ => Msg::Idle }"
                .into(),
            Payload::OptU32 => "if x >> 32 == 1 { Some(x as u32) } else { None }".into(),
            Payload::ArrayU16 => "[x as u16, (x >> 16) as u16, (x >> 32) as u16]".into(),
            Payload::Tuple => "((x >> 1) as u32, x & 1 == 1)".into(),
        };
        format!("fn arg_of(x: u128) -> {} {{ {body} }}", self.ty())
    }
    /// Random packed stimulus value (mostly small, sometimes wide).
    fn stim_value(self, rng: &mut Rng) -> u128 {
        let small = rng.range(2000) as u128;
        match self {
            Payload::U64 => {
                if rng.bit(20) {
                    rng.next() as u128
                } else {
                    small
                }
            }
            Payload::U32 | Payload::I32 => {
                if rng.bit(20) {
                    rng.next() as u32 as u128
                } else {
                    small
                }
            }
            Payload::Bits12 => rng.range(4096) as u128,
            Payload::Pair | Payload::Tuple => (small << 1) | rng.range(2) as u128,
            Payload::Msg => match rng.range(3) {
                0 => small,
                1 => (1u128 << 64) | (rng.range(500) as u128) << 32 | small,
                _ => 2u128 << 64,
            },
            Payload::OptU32 => {
                if rng.bit(70) {
                    (1u128 << 32) | small
                } else {
                    0
                }
            }
            Payload::ArrayU16 => {
                (rng.range(300) as u128) << 32
                    | (rng.range(300) as u128) << 16
                    | rng.range(300) as u128
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Forward {
    TryCall,
    RdyCall,
    MultiSite,
}

/// One generated model: source text, specialization, stimulus,
/// probes, and the scratch-driver code that runs it on the CL
/// side. The same source text feeds the emitter.
pub struct FuzzModel {
    pub seed: u64,
    pub source: String,
    pub config: EmitConfig,
    /// Per-cycle SV stimulus: input port name -> hex value.
    pub stim: Vec<BTreeMap<String, String>>,
    /// Internal probes: (observation key, SV expression, width).
    pub probes: Vec<(String, String, u32)>,
    /// Feature tags chosen by the generator (for coverage stats).
    pub features: Vec<String>,
    driver: String,
}

struct Feat {
    payload: Payload,
    recv_guard: bool,
    recv_sites: usize,
    batch: Option<usize>, // capacity
    batch_guard: bool,
    batch_clear: bool,
    batch_entry: bool,
    bump: bool,
    query: bool,
    bonus: bool,
    aux: bool,
    forward: Forward,
    hist: bool,
    flag: bool,
    mode: bool,
    divisor: Option<u64>,
    process_variant: usize, // 0 valid+consume, 1 try_consume, 2 peek
    accumulate_helper: bool,
    /// Counter advances in the commit block (pure-state commit
    /// transform) instead of through a Next field.
    commit_cnt: bool,
    cnt_default: u32,
    cnt_step: u32,
}

fn expr(rng: &mut Rng, depth: usize, f: &Feat) -> String {
    if depth == 0 || rng.bit(30) {
        let mut atoms = vec![
            "v".to_string(),
            "self.acc".to_string(),
            "(self.cnt as u64)".to_string(),
            format!("{}u64", rng.range(251) + 1),
            "pure::mix(v, self.cnt as u64)".to_string(),
        ];
        if f.batch.is_some() {
            atoms.push("(self.batch.len() as u64)".to_string());
        }
        if f.mode {
            atoms.push("((self.mode as u64) << 7)".to_string());
        }
        return rng.pick(&atoms).clone();
    }
    let a = expr(rng, depth - 1, f);
    let b = expr(rng, depth - 1, f);
    match rng.range(14) {
        0 => format!("({a}).wrapping_add({b})"),
        1 => format!("({a}).wrapping_sub({b})"),
        2 => format!("({a}).wrapping_mul({})", rng.range(15) + 2),
        3 => format!("(({a}) ^ ({b}))"),
        4 => format!("(({a}) & ({b}))"),
        5 => format!("(({a}) | ({b}))"),
        6 => format!("(({a}) << {})", rng.range(9) + 1),
        7 => format!("(({a}) >> {})", rng.range(9) + 1),
        8 => format!("(({a}) / {})", rng.range(97) + 2),
        9 => match f.divisor {
            Some(_) if rng.bit(50) => format!("(({a}) % self.divisor)"),
            _ => format!("(({a}) % {})", rng.range(251) + 2),
        },
        10 => format!("({a}).saturating_add({b})"),
        11 => format!("(({a}) & 0xffff).checked_add(7).unwrap()"),
        12 => format!("((({a}) & 0xffffff) + (({b}) & 0xff))"),
        _ => format!("(((({a}) & 0xffff) as u32) as u64)"),
    }
}

fn generate(seed: u64, cycles: usize) -> FuzzModel {
    let mut rng = Rng::new(seed);
    // Rotate the big axes by seed so a campaign covers them
    // evenly; the rest is rng.
    let payloads = [
        Payload::U64,
        Payload::U32,
        Payload::I32,
        Payload::Bits12,
        Payload::Pair,
        Payload::Msg,
        Payload::OptU32,
        Payload::ArrayU16,
        Payload::Tuple,
    ];
    let payload = payloads[(seed as usize) % payloads.len()];
    let (req_vis, out_vis) = match seed % 4 {
        0 => ("bypass", "bypass"),
        1 => ("pipe", "bypass"),
        2 => ("bypass", "pipe"),
        _ => ("pipe", "pipe"),
    };
    let batch = if rng.bit(65) {
        Some(2 + rng.range(3) as usize)
    } else {
        None
    };
    let f = Feat {
        payload,
        recv_guard: rng.bit(35),
        recv_sites: if rng.bit(25) { 2 } else { 1 },
        batch,
        batch_guard: batch.is_some() && rng.bit(40),
        batch_clear: batch.is_some() && rng.bit(35),
        batch_entry: batch.is_some() && rng.bit(45),
        bump: matches!(
            payload,
            Payload::U64 | Payload::U32 | Payload::I32 | Payload::Bits12
        ) && rng.bit(45),
        query: rng.bit(50),
        bonus: rng.bit(35),
        aux: rng.bit(45),
        forward: *rng.pick(&[
            Forward::TryCall,
            Forward::TryCall,
            Forward::RdyCall,
            Forward::MultiSite,
        ]),
        hist: rng.bit(40),
        flag: rng.bit(40),
        mode: rng.bit(35),
        divisor: if rng.bit(40) {
            Some(rng.range(90) + 3)
        } else {
            None
        },
        process_variant: rng.range(3) as usize,
        accumulate_helper: rng.bit(40),
        // Rotate by seed so a campaign covers both counter forms
        // evenly; the nonzero step (and usually nonzero default)
        // makes the initial-commit transform observable at cycle 0.
        commit_cnt: seed % 2 == 0,
        cnt_default: if seed % 2 == 0 { (seed % 5) as u32 } else { 0 },
        cnt_step: 1 + (seed % 3) as u32,
    };

    let mut features = vec![
        format!("payload={payload:?}"),
        format!("req_vis={req_vis}"),
        format!("out_vis={out_vis}"),
        format!("forward={:?}", f.forward),
        format!("process={}", f.process_variant),
    ];
    for (on, name) in [
        (f.recv_guard, "recv_guard"),
        (f.recv_sites == 2, "recv_multi_site"),
        (f.batch.is_some(), "batch"),
        (f.batch_guard, "batch_guard"),
        (f.batch_clear, "batch_clear"),
        (f.batch_entry, "batch_entry"),
        (f.bump, "bump_peek_mut"),
        (f.query, "query"),
        (f.bonus, "bonus_next"),
        (f.aux, "aux_caller"),
        (f.hist, "hist"),
        (f.flag, "flag_next"),
        (f.mode, "mode_next"),
        (f.divisor.is_some(), "divisor_config"),
        (f.accumulate_helper, "accumulate_helper"),
        (f.commit_cnt, "commit_counter"),
    ] {
        if on {
            features.push(name.to_string());
        }
    }

    // ---- source text ----
    let mut s = String::new();
    s.push_str(&format!(
        "// Generated by the ratchet-sv model fuzzer, seed {seed}.\n"
    ));
    s.push_str(
        "use ratchet::{cl_component, cl_impl, cl_pure, Bits, Caller, Next, Pending, PendingBatch};\n\n",
    );
    s.push_str(
        "#[derive(Clone, Copy, PartialEq, Eq, Debug)]\npub struct Pair { pub x: u32, pub flag: bool }\n\n",
    );
    s.push_str(
        "#[derive(Clone, Copy, PartialEq, Eq, Debug)]\npub enum Msg { Data(u64), Pair(u32, u32), Idle }\n\n",
    );
    s.push_str("#[derive(Clone, Copy, PartialEq, Eq, Debug)]\npub enum Mode { A, B, C }\n\n");
    s.push_str("#[cl_pure]\npub mod pure {\n    use super::{Next, PendingBatch};\n\n");
    s.push_str(&format!(
        "    pub fn mix(a: u64, b: u64) -> u64 {{\n        if a == 0 {{\n            return b ^ {};\n        }}\n        a.wrapping_mul(31).wrapping_add(b) ^ (a >> 3)\n    }}\n\n",
        rng.range(0xffff) + 1
    ));
    s.push_str(
        "    pub fn accumulate(next: &mut Next<u64>, cur: u64, d: u64) {\n        next.set(cur.wrapping_add(d));\n    }\n\n",
    );
    s.push_str(
        "    pub fn push_req(batch: &mut PendingBatch<u64, 4>, v: u64) {\n        batch.push(v);\n    }\n}\n\n",
    );

    s.push_str("#[cl_component(synth)]\npub struct FuzzDut {\n");
    s.push_str("    #[state(default = 0)]\n    pub acc: u64,\n");
    s.push_str("    #[next]\n    pub acc_next: Next<u64>,\n");
    s.push_str(&format!(
        "    #[state(default = {})]\n    pub cnt: u32,\n",
        f.cnt_default
    ));
    if !f.commit_cnt {
        s.push_str("    #[next]\n    pub cnt_next: Next<u32>,\n");
    }
    if f.hist {
        s.push_str("    #[state(default = [0u64; 4])]\n    pub hist: [u64; 4],\n");
        s.push_str("    #[next]\n    pub hist_next: Next<[u64; 4]>,\n");
    }
    if f.flag {
        s.push_str("    #[state(default = false)]\n    pub flag: bool,\n");
        s.push_str("    #[next]\n    pub flag_next: Next<bool>,\n");
    }
    if f.mode {
        s.push_str("    #[state(default = Mode::A)]\n    pub mode: Mode,\n");
        s.push_str("    #[next]\n    pub mode_next: Next<Mode>,\n");
    }
    s.push_str(&format!(
        "    #[pending(vis = {req_vis})]\n    pub req: Pending<{}>,\n",
        payload.ty()
    ));
    s.push_str(&format!(
        "    #[pending(vis = {out_vis})]\n    pub out: Pending<u64>,\n"
    ));
    if let Some(k) = f.batch {
        s.push_str(&format!(
            "    #[pending(vis = bypass)]\n    pub batch: PendingBatch<u64, {k}>,\n"
        ));
    }
    if f.bonus {
        s.push_str("    #[pending(vis = bypass)]\n    pub bonus_req: Pending<u64>,\n");
        s.push_str("    #[next]\n    pub bonus: Next<u64>,\n");
    }
    s.push_str("    #[caller]\n    pub send: Caller<u64, ()>,\n");
    if f.aux {
        s.push_str("    #[caller]\n    pub aux: Caller<u64, u64>,\n");
    }
    if f.divisor.is_some() {
        s.push_str("    pub divisor: u64,\n");
    }
    s.push_str("}\n\nimpl FuzzDut {\n");
    if f.divisor.is_some() {
        s.push_str(
            "    pub fn construct(divisor: u64) -> Self {\n        Self::cl_new(divisor)\n    }\n",
        );
    } else {
        s.push_str("    pub fn construct() -> Self {\n        Self::cl_new()\n    }\n");
    }
    s.push_str("}\n\n#[cl_impl]\nimpl FuzzDut {\n");

    // recv callee
    let guard = if f.recv_guard {
        "rdy = self.cnt % 4 != 3, "
    } else {
        ""
    };
    s.push_str(&format!(
        "    #[callee({guard}vis = {req_vis})]\n    pub fn recv(&mut self, m: {}) {{\n",
        payload.ty()
    ));
    s.push_str(
        "        self.req.set(m);
",
    );
    s.push_str("    }\n\n");

    if let Some(k) = f.batch {
        let g = if f.batch_guard {
            format!("rdy = self.batch.len() < {}, ", k - 1)
        } else {
            String::new()
        };
        s.push_str(&format!(
            "    #[callee({g}vis = bypass)]\n    pub fn alloc(&mut self, v: u64) {{\n"
        ));
        if k == 4 && rng.bit(50) {
            s.push_str("        pure::push_req(&mut self.batch, v);\n");
        } else {
            s.push_str("        self.batch.push(v);\n");
        }
        s.push_str("    }\n\n");
    }

    if f.bump {
        let body = match payload {
            Payload::U64 => "*self.req.peek_mut() = self.req.peek().wrapping_add(10);",
            Payload::U32 => "*self.req.peek_mut() = self.req.peek().wrapping_add(10);",
            Payload::I32 => "*self.req.peek_mut() = self.req.peek().wrapping_add(10);",
            Payload::Bits12 => {
                "*self.req.peek_mut() = self.req.peek().wrapping_add(Bits::<12>::from_u64(10));"
            }
            _ => unreachable!(),
        };
        s.push_str(&format!(
            "    #[callee(rdy = self.req.valid())]\n    pub fn bump(&mut self) {{\n        {body}\n    }}\n\n"
        ));
    }

    if f.bonus {
        s.push_str(
            "    #[callee(vis = bypass)]\n    pub fn set_bonus(&mut self, v: u64) {\n        self.bonus_req.set(v);\n    }\n\n",
        );
        s.push_str(
            "    #[once]\n    pub fn latch_bonus(&mut self) {\n        if self.bonus_req.valid() {\n            let v = self.bonus_req.consume();\n            self.bonus.set(v);\n        }\n    }\n\n",
        );
    }

    if f.query {
        s.push_str(
            "    #[callee(rdy = self.cnt % 3 != 2)]\n    pub fn query(&self) -> u64 {\n        self.acc ^ (self.cnt as u64)\n    }\n\n",
        );
    }

    // process once
    s.push_str("    #[once]\n    pub fn process(&mut self) {\n");
    match f.process_variant {
        0 => {
            s.push_str(
                &format!("        if !self.req.valid() || (self.out.valid() && !self.out.consumed()) {{\n            return;\n        }}\n        let m: {} = self.req.consume();\n", payload.ty()),
            );
        }
        1 => {
            s.push_str(
                &format!("        if !self.req.valid() || (self.out.valid() && !self.out.consumed()) {{\n            return;\n        }}\n        let m: {} = self.req.try_consume().unwrap();\n", payload.ty()),
            );
        }
        _ => {
            s.push_str(
                &format!("        if !self.req.valid() || (self.out.valid() && !self.out.consumed()) {{\n            return;\n        }}\n        let m: {} = self.req.peek();\n", payload.ty()),
            );
        }
    }
    s.push_str(&format!("        let v: u64 = {};\n", payload.extract()));
    if f.process_variant == 2 {
        s.push_str("        let _ = self.req.consume();\n");
    }
    if rng.bit(40) {
        s.push_str(
            "        if self.req.consumed() {\n            // consumed-test in the consuming action\n        }\n",
        );
    }
    let e = expr(&mut rng, 3, &f);
    s.push_str(&format!("        let mut t: u64 = {e};\n"));
    // 1-2 body-shape blocks
    let blocks = 1 + rng.range(2);
    for _ in 0..blocks {
        match rng.range(8) {
            0 => s.push_str(&format!(
                "        for i in 0..{} {{\n            t = t.wrapping_add((i as u64) ^ (v & 0xff));\n        }}\n",
                rng.range(3) + 2
            )),
            1 => s.push_str(
                "        let mut n: u64 = 3;\n        while n > 0 {\n            t = t.wrapping_mul(3).wrapping_add(n);\n            n -= 1;\n        }\n",
            ),
            2 => s.push_str(
                "        for k in [3u64, 5, 7] {\n            t = t.wrapping_add(k ^ (v & 0xf));\n        }\n",
            ),
            3 => s.push_str(
                "        t = match self.cnt % 3 {\n            0 => t.wrapping_add(1),\n            1 => t ^ 0x5a5a,\n            _ => t.wrapping_mul(3),\n        };\n",
            ),
            4 => s.push_str(
                "        t = if v > 100 && self.cnt % 2 == 0 {\n            t.wrapping_add(9)\n        } else {\n            t ^ 0x33\n        };\n",
            ),
            5 => s.push_str(
                "        let pr: (u64, u64) = (t, v);\n        let ks: [u64; 3] = [3, 5, 7];\n        t = pr.0 ^ pr.1 ^ ks[(self.cnt % 3) as usize];\n",
            ),
            7 => s.push_str(
                "        let sc: i32 = (v >> 3) as i32;\n        t ^= sc.checked_sub(2000000000).unwrap_or(sc) as i64 as u64;\n        t ^= sc.checked_add(2000000000).unwrap_or(0) as i64 as u64;\n        t ^= sc.saturating_sub(2000000000) as i64 as u64;\n        t ^= sc.saturating_add(2000000000) as i64 as u64;\n",
            ),
            _ => s.push_str(
                "        let mut bb: Bits<12> = Bits::<12>::from_u64(t);\n        bb.set(1, t & 1 == 1);\n        let lo: Bits<6> = bb.slice::<6>(0);\n        let hi: Bits<6> = bb.slice::<6>(6);\n        let rj: Bits<12> = hi.concat::<6, 12>(lo);\n        t = t.wrapping_add(rj.zext::<64>().to_u64());\n        if bb.get(3) {\n            t ^= 0x77;\n        }\n",
            ),
        }
    }
    if f.batch_entry {
        s.push_str(
            "        if self.batch.len() > 0 {\n            t ^= self.batch[0];\n        }\n",
        );
    }
    if f.bonus {
        s.push_str(
            "        let b = if self.bonus.valid() {\n            self.bonus.take()\n        } else {\n            0\n        };\n        t = t.wrapping_add(b);\n",
        );
    } else if rng.bit(30) {
        // standalone Next peek form via acc_next is not valid
        // (single writer); use an Option local instead.
        s.push_str(
            "        let opt: Option<u64> = if v > 10 { Some(t) } else { None };\n        t = opt.unwrap_or(t ^ 0x55);\n",
        );
    }
    if f.aux {
        s.push_str(
            "        if let Some(r) = self.aux.try_call(t) {\n            t = t.wrapping_add(r);\n        }\n",
        );
    }
    if f.accumulate_helper {
        s.push_str("        pure::accumulate(&mut self.acc_next, self.acc, t);\n");
    } else {
        s.push_str("        self.acc_next.set(self.acc.wrapping_add(t));\n");
    }
    if f.flag {
        s.push_str("        self.flag_next.set(t & 1 == 1);\n");
    }
    if f.mode {
        s.push_str(
            "        self.mode_next.set(match self.cnt % 3 {\n            0 => Mode::A,\n            1 => Mode::B,\n            _ => Mode::C,\n        });\n",
        );
    }
    if f.hist {
        s.push_str(
            "        let mut h: [u64; 4] = self.hist;\n        h[(self.cnt % 4) as usize] = t;\n        self.hist_next.set(h);\n",
        );
    }
    s.push_str(&format!(
        "        self.out.set(t ^ {});
",
        rng.range(0xffff)
    ));
    s.push_str("    }\n\n");

    // forward once
    s.push_str("    #[once]\n    pub fn forward(&mut self) {\n");
    match f.forward {
        Forward::TryCall => s.push_str(
            "        if self.out.valid() {\n            let v = self.out.peek();\n            if self.send.try_call(v).is_some() {\n                self.out.consume();\n            }\n        }\n",
        ),
        Forward::RdyCall => s.push_str(
            "        if self.out.valid() && self.send.rdy() {\n            let v = self.out.peek();\n            self.send.call(v);\n            self.out.consume();\n        }\n",
        ),
        Forward::MultiSite => s.push_str(
            "        if self.out.valid() {\n            let v = self.out.peek();\n            if self.send.try_call(v).is_some() {\n                self.out.consume();\n            } else if self.send.try_call(v.wrapping_add(1000)).is_some() {\n                self.out.consume();\n            }\n        }\n",
        ),
    }
    s.push_str("    }\n\n");

    if !f.commit_cnt {
        // tick_cnt once: cnt advances through Next; CL ONCE N and
        // SV cycle N both read cnt == N.
        s.push_str(
            "    #[once]\n    pub fn tick_cnt(&mut self) {\n        self.cnt_next.set(self.cnt.wrapping_add(1));\n    }\n\n",
        );
    }

    // Commit: batch drain (input is the final ONCE version of
    // the previous tick) and/or the pure-state commit counter
    // (CL ONCE N reads cnt == default + step * (N + 1) because
    // COMMIT runs before the first ONCE; the SV reset comb
    // loads the commit transform of the default).
    if f.batch.is_some() || f.commit_cnt {
        s.push_str("    #[commit]\n    pub fn up(&mut self) {\n");
        if f.commit_cnt {
            s.push_str(&format!(
                "        self.cnt = self.cnt.wrapping_add({});\n",
                f.cnt_step
            ));
        }
        if f.batch_clear {
            s.push_str(&format!(
                "        if self.batch.len() >= {} {{\n            self.batch.clear();\n        }} else {{\n            for x in self.batch.drain() {{\n                self.acc = self.acc.wrapping_add(x);\n            }}\n        }}\n",
                f.batch.unwrap()
            ));
        } else if f.batch.is_some() {
            s.push_str(
                "        for x in self.batch.drain() {\n            self.acc = self.acc.wrapping_add(x);\n        }\n",
            );
        }
        s.push_str("    }\n");
    }
    s.push_str("}\n");

    // ---- stimulus ----
    // Per cycle: (recv_valid_mask, recv_arg0, recv_arg1,
    // alloc_valid, alloc_arg, bump_valid, query_valid,
    // bonus_valid, bonus_arg, send_ready, aux_ready, aux_ret)
    let mut stim_rows: Vec<(
        u64,
        u128,
        u128,
        bool,
        u64,
        bool,
        bool,
        bool,
        u64,
        bool,
        bool,
        u64,
    )> = Vec::new();
    let mut stim: Vec<BTreeMap<String, String>> = Vec::new();
    for cycle in 0..cycles {
        let mut recv_mask = 0u64;
        let mut recv_args = [0u128; 2];
        for site in 0..f.recv_sites {
            let valid = rng.bit(65);
            if valid {
                recv_mask |= 1 << site;
            }
            recv_args[site] = payload.stim_value(&mut rng);
        }
        let mut alloc_valid = rng.bit(55);
        let alloc_arg = rng.range(500);
        let mut bump_valid = rng.bit(35);
        let query_valid = rng.bit(40);
        let bonus_valid = rng.bit(35);
        let bonus_arg = rng.range(200);
        let mut send_ready = rng.bit(60);
        let aux_ready = rng.bit(60);
        let aux_ret = rng.range(1000);
        // Directed prefix: fill + stall + drain + refill.
        match cycle {
            0 => {
                recv_mask = (1 << f.recv_sites) - 1;
                send_ready = false;
            }
            1 => {
                recv_mask = 1;
                send_ready = false;
            }
            2 => {
                recv_mask = 0;
                send_ready = true;
            }
            3 => {
                recv_mask = 1;
                send_ready = true;
                alloc_valid = true;
                bump_valid = true;
            }
            4 => {
                recv_mask = (1 << f.recv_sites) - 1;
                send_ready = true;
                alloc_valid = true;
            }
            5 => {
                recv_mask = 0;
                send_ready = true;
            }
            _ => {}
        }
        stim_rows.push((
            recv_mask,
            recv_args[0],
            recv_args[1],
            alloc_valid,
            alloc_arg,
            bump_valid,
            query_valid,
            bonus_valid,
            bonus_arg,
            send_ready,
            aux_ready,
            aux_ret,
        ));
        let mut cyc = BTreeMap::new();
        for site in 0..f.recv_sites {
            let p = if f.recv_sites == 1 {
                "recv".to_string()
            } else {
                format!("recv_s{site}")
            };
            cyc.insert(
                format!("{p}_valid"),
                format!("{:x}", (recv_mask >> site) & 1),
            );
            cyc.insert(format!("{p}_arg"), format!("{:x}", recv_args[site]));
        }
        if f.batch.is_some() {
            cyc.insert("alloc_valid".into(), format!("{:x}", alloc_valid as u64));
            cyc.insert("alloc_arg".into(), format!("{alloc_arg:x}"));
        }
        if f.bump {
            cyc.insert("bump_valid".into(), format!("{:x}", bump_valid as u64));
        }
        if f.query {
            cyc.insert("query_valid".into(), format!("{:x}", query_valid as u64));
        }
        if f.bonus {
            cyc.insert(
                "set_bonus_valid".into(),
                format!("{:x}", bonus_valid as u64),
            );
            cyc.insert("set_bonus_arg".into(), format!("{bonus_arg:x}"));
        }
        let send_sites = match f.forward {
            Forward::TryCall => 1,
            _ => 2,
        };
        for site in 0..send_sites {
            let p = if send_sites == 1 {
                "send".to_string()
            } else {
                format!("send_s{site}")
            };
            cyc.insert(format!("{p}_ready"), format!("{:x}", send_ready as u64));
        }
        if f.aux {
            cyc.insert("aux_ready".into(), format!("{:x}", aux_ready as u64));
            cyc.insert("aux_ret".into(), format!("{aux_ret:x}"));
        }
        stim.push(cyc);
    }

    // ---- probes ----
    let mut probes = vec![
        ("acc_q".into(), "dut.acc_q".into(), 64),
        ("cnt_q".into(), "dut.cnt_q".into(), 32),
        ("req_valid_v".into(), "dut.req_valid_v".into(), 1),
        ("out_valid_v".into(), "dut.out_valid_v".into(), 1),
        ("out_payload_v".into(), "dut.out_payload_v".into(), 64),
    ];
    if f.batch.is_some() {
        let cap = f.batch.unwrap();
        let cw = (usize::BITS - cap.leading_zeros()) + 1;
        probes.push(("batch_count_v".into(), "dut.batch_count_v".into(), cw));
    }
    if f.hist {
        probes.push(("hist_q".into(), "dut.hist_q".into(), 256));
    }
    if f.flag {
        probes.push(("flag_q".into(), "dut.flag_q".into(), 1));
    }
    if f.mode {
        probes.push(("mode_q".into(), "dut.mode_q".into(), 2));
    }

    // ---- config ----
    let mut config = EmitConfig::new("FuzzDut");
    if f.recv_sites == 2 {
        config = config.method_sites("recv", 2);
    }
    if f.bump {
        config = config.order_before("bump", "process");
    }
    if let Some(d) = f.divisor {
        config = config.config_value("divisor", &d.to_string());
    }

    let driver = driver_code(seed, &f, &stim_rows);
    FuzzModel {
        seed,
        source: s,
        config,
        stim,
        probes,
        features,
        driver,
    }
}

/// Scratch-crate driver for one model: builds the CL design
/// (DUT + sink/source stubs), runs the stimulus, prints
/// `OBS <seed> <cycle> k=v ...` lines and a final
/// `STATUS <seed> ok|reject|fault <cycle> <msg>` line.
/// Elaboration and tick panics are caught and classified.
fn driver_code(
    seed: u64,
    f: &Feat,
    rows: &[(
        u64,
        u128,
        u128,
        bool,
        u64,
        bool,
        bool,
        bool,
        u64,
        bool,
        bool,
        u64,
    )],
) -> String {
    let mut d = String::new();
    d.push_str(&f.payload.arg_of());
    d.push('\n');
    d.push_str("pub fn run() {\n");
    d.push_str(&format!(
        "    let rows: &[(u64, u128, u128, bool, u64, bool, bool, bool, u64, bool, bool, u64)] = &{:?};\n",
        rows
    ));
    d.push_str(
        "    let result = std::panic::catch_unwind(|| {\n        let mut sim = Sim::new();\n",
    );
    if let Some(div) = f.divisor {
        d.push_str(&format!(
            "        let comp = sim.add(FuzzDut::construct({div}));\n"
        ));
    } else {
        d.push_str("        let comp = sim.add(FuzzDut::construct());\n");
    }
    d.push_str(
        "        let sink = sim.add(U64Sink::construct());\n        bind(&mut comp.borrow_mut().send, &sink, U64Sink::recv_ref());\n",
    );
    if f.aux {
        d.push_str(
            "        let aux_stub = sim.add(AuxStub::construct());\n        bind(&mut comp.borrow_mut().aux, &aux_stub, AuxStub::get_ref());\n",
        );
    }
    d.push_str(
        "        let mut prod = Caller::unbound();\n        bind(&mut prod, &comp, FuzzDut::recv_ref());\n        let prod_id = sim.declare_external(&prod);\n",
    );
    if f.batch.is_some() {
        d.push_str(
            "        let mut alloc = Caller::unbound();\n        bind(&mut alloc, &comp, FuzzDut::alloc_ref());\n        let alloc_id = sim.declare_external(&alloc);\n",
        );
    }
    if f.bump {
        d.push_str(
            "        let mut bump = Caller::unbound();\n        bind(&mut bump, &comp, FuzzDut::bump_ref());\n        let bump_id = sim.declare_external(&bump);\n",
        );
    }
    if f.query {
        d.push_str(
            "        let mut query = Caller::unbound();\n        bind(&mut query, &comp, FuzzDut::query_ref());\n        let query_id = sim.declare_external(&query);\n",
        );
    }
    if f.bonus {
        d.push_str(
            "        let mut bonus = Caller::unbound();\n        bind(&mut bonus, &comp, FuzzDut::set_bonus_ref());\n        let bonus_id = sim.declare_external(&bonus);\n",
        );
    }
    if f.bump {
        d.push_str("        sim.order_before(comp.id(), \"bump\", comp.id(), \"process\");\n");
    }
    d.push_str(
        "        if let Err(e) = sim.elaborate() {\n            println!(\"STATUS SEED reject 0 {}\", format!(\"{e:?}\").replace(' ', \"_\"));\n            return;\n        }\n",
    );
    d.push_str("        for (cycle, row) in rows.iter().enumerate() {\n");
    d.push_str(
        "            let (recv_mask, arg0, arg1, alloc_valid, alloc_arg, bump_valid, query_valid, bonus_valid, bonus_arg, send_ready, aux_ready, aux_ret) = *row;\n",
    );
    d.push_str("            sink.borrow_mut().ready = send_ready;\n");
    if f.aux {
        d.push_str(
            "            aux_stub.borrow_mut().ready = aux_ready;\n            aux_stub.borrow_mut().ret_val = aux_ret;\n",
        );
    }
    d.push_str(
        "            let obs = std::rc::Rc::new(std::cell::RefCell::new(std::collections::BTreeMap::new()));\n",
    );
    // external closures
    let mut parts: Vec<String> = Vec::new();
    {
        let mut c = String::new();
        c.push_str("            let o = obs.clone();\n            let mut p_recv = || {\n                let mut o = o.borrow_mut();\n");
        for site in 0..f.recv_sites {
            let key = if f.recv_sites == 1 {
                "recv_ready".to_string()
            } else {
                format!("recv_s{site}_ready")
            };
            let arg = if site == 0 { "arg0" } else { "arg1" };
            c.push_str(&format!(
                "                o.insert(\"{key}\".to_string(), format!(\"{{:x}}\", prod.rdy() as u64));\n                if (recv_mask >> {site}) & 1 == 1 {{\n                    prod.try_call(arg_of({arg}));\n                }}\n"
            ));
        }
        c.push_str("            };\n");
        d.push_str(&c);
        parts.push("(prod_id, &mut p_recv as &mut dyn FnMut())".into());
    }
    if f.batch.is_some() {
        d.push_str(
            "            let o = obs.clone();\n            let mut p_alloc = || {\n                let mut o = o.borrow_mut();\n                o.insert(\"alloc_ready\".to_string(), format!(\"{:x}\", alloc.rdy() as u64));\n                if alloc_valid {\n                    alloc.try_call(alloc_arg);\n                }\n            };\n",
        );
        parts.push("(alloc_id, &mut p_alloc as &mut dyn FnMut())".into());
    }
    if f.bump {
        d.push_str(
            "            let o = obs.clone();\n            let mut p_bump = || {\n                let mut o = o.borrow_mut();\n                o.insert(\"bump_ready\".to_string(), format!(\"{:x}\", bump.rdy() as u64));\n                if bump_valid {\n                    bump.try_call(());\n                }\n            };\n",
        );
        parts.push("(bump_id, &mut p_bump as &mut dyn FnMut())".into());
    }
    if f.query {
        d.push_str(
            "            let o = obs.clone();\n            let mut p_query = || {\n                let mut o = o.borrow_mut();\n                o.insert(\"query_ready\".to_string(), format!(\"{:x}\", query.rdy() as u64));\n                if query_valid {\n                    if let Some(r) = query.try_call(()) {\n                        o.insert(\"query_ret\".to_string(), format!(\"{r:x}\"));\n                    }\n                }\n            };\n",
        );
        parts.push("(query_id, &mut p_query as &mut dyn FnMut())".into());
    }
    if f.bonus {
        d.push_str(
            "            let o = obs.clone();\n            let mut p_bonus = || {\n                let mut o = o.borrow_mut();\n                o.insert(\"set_bonus_ready\".to_string(), format!(\"{:x}\", bonus.rdy() as u64));\n                if bonus_valid {\n                    bonus.try_call(bonus_arg);\n                }\n            };\n",
        );
        parts.push("(bonus_id, &mut p_bonus as &mut dyn FnMut())".into());
    }
    d.push_str(&format!(
        "            let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {{\n                sim.tick_parts(&mut [{}]);\n            }}));\n",
        parts.join(", ")
    ));
    d.push_str(
        "            if let Err(e) = tick {\n                let msg = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_else(|| \"panic\".to_string());\n                println!(\"STATUS SEED fault {cycle} {}\", msg.replace(' ', \"_\"));\n                return;\n            }\n",
    );
    // post-tick observations
    d.push_str("            let mut o = obs.borrow().clone();\n");
    d.push_str(
        "            if send_ready {\n                let fired = sink.borrow().req.valid();\n                o.insert(\"send_valid\".to_string(), format!(\"{:x}\", fired as u64));\n                if fired {\n                    o.insert(\"send_arg\".to_string(), format!(\"{:x}\", sink.borrow().req.peek()));\n                }\n            }\n",
    );
    if f.aux {
        d.push_str(
            "            if aux_ready {\n                let fired = aux_stub.borrow().req.valid();\n                o.insert(\"aux_valid\".to_string(), format!(\"{:x}\", fired as u64));\n                if fired {\n                    o.insert(\"aux_arg\".to_string(), format!(\"{:x}\", aux_stub.borrow().req.peek()));\n                }\n            }\n",
        );
    }
    d.push_str(
        "            o.insert(\"acc_q\".to_string(), format!(\"{:x}\", comp.borrow().acc));\n            o.insert(\"cnt_q\".to_string(), format!(\"{:x}\", comp.borrow().cnt));\n            o.insert(\"req_valid_v\".to_string(), format!(\"{:x}\", comp.borrow().req.valid() as u64));\n            o.insert(\"out_valid_v\".to_string(), format!(\"{:x}\", comp.borrow().out.valid() as u64));\n            if comp.borrow().out.valid() {\n                o.insert(\"out_payload_v\".to_string(), format!(\"{:x}\", comp.borrow().out.peek()));\n            }\n",
    );
    if f.batch.is_some() {
        d.push_str(
            "            o.insert(\"batch_count_v\".to_string(), format!(\"{:x}\", comp.borrow().batch.len()));\n",
        );
    }
    if f.hist {
        d.push_str(
            "            let hist = comp.borrow().hist;\n            o.insert(\"hist_q\".to_string(), format!(\"{:x}{:016x}{:016x}{:016x}\", hist[3], hist[2], hist[1], hist[0]));\n",
        );
    }
    if f.flag {
        d.push_str(
            "            o.insert(\"flag_q\".to_string(), format!(\"{:x}\", comp.borrow().flag as u64));\n",
        );
    }
    if f.mode {
        d.push_str(
            "            o.insert(\"mode_q\".to_string(), format!(\"{:x}\", comp.borrow().mode as u64));\n",
        );
    }
    d.push_str(
        "            let mut line = format!(\"OBS SEED {cycle}\");\n            for (k, v) in &o {\n                line.push_str(&format!(\" {k}={v}\"));\n            }\n            println!(\"{line}\");\n        }\n        println!(\"STATUS SEED ok 0 -\");\n    });\n",
    );
    d.push_str(
        "    if let Err(e) = result {\n        let msg = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_else(|| \"panic\".to_string());\n        println!(\"STATUS SEED fault 0 {}\", msg.replace(' ', \"_\"));\n    }\n}\n",
    );
    d.replace("SEED", &seed.to_string())
}

// ------------------------- campaign runner -------------------------

pub struct FuzzConfig {
    pub seed_start: u64,
    pub models: usize,
    pub cycles: usize,
    /// Parallel Verilator/Icarus jobs.
    pub jobs: usize,
    /// Run Icarus on every Nth model (0 = never).
    pub icarus_every: usize,
}

impl Default for FuzzConfig {
    fn default() -> Self {
        FuzzConfig {
            seed_start: 1,
            models: 8,
            cycles: 120,
            jobs: 8,
            icarus_every: 4,
        }
    }
}

#[derive(Debug)]
pub struct FuzzFailure {
    pub seed: u64,
    pub kind: String,
    pub detail: String,
    pub artifact: PathBuf,
}

#[derive(Default, Debug)]
pub struct FuzzReport {
    pub models: usize,
    pub cycles: usize,
    /// Models elaborated + emitted + compared.
    pub compared: usize,
    pub verilator_models: usize,
    pub icarus_models: usize,
    pub cycles_compared: usize,
    /// (seed, reason) elaboration/emission rejections.
    pub rejected: Vec<(u64, String)>,
    pub failures: Vec<FuzzFailure>,
    /// Union of emitter shape tags exercised.
    pub shapes: BTreeSet<String>,
    /// Feature-tag counts across generated models.
    pub feature_counts: BTreeMap<String, usize>,
    /// Set when tools were absent and the SV side did not run.
    pub skipped: Option<String>,
}

fn repo_root() -> PathBuf {
    // Vendored-seed patch: no cargo manifest dir in the
    // browser build (env!("CARGO_MANIFEST_DIR") is
    // unavailable to the shell rustc); SV fuzz tool
    // discovery falls back to the project root, where the
    // tools are absent and the fuzz legs skip/refuse by
    // name as upstream.
    match option_env!("CARGO_MANIFEST_DIR") {
        Some(dir) => PathBuf::from(dir)
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".")),
        None => PathBuf::from("."),
    }
}

fn find_tool(env_var: &str, prog: &str) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env_var) {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
        eprintln!("SKIP: {env_var}={} does not exist", p.display());
        return None;
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(prog);
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

fn require_tools() -> bool {
    std::env::var("RATCHET_SV_REQUIRE_TOOLS").is_ok_and(|v| v == "1")
}

fn norm_hex(s: &str) -> String {
    let t = s.trim().to_lowercase();
    let t = t.trim_start_matches('0');
    if t.is_empty() {
        "0".to_string()
    } else {
        t.to_string()
    }
}

type Obs = BTreeMap<String, String>;

fn gen_tb(emitted: &Emitted, model: &FuzzModel) -> String {
    let mut tb = String::new();
    tb.push_str("`timescale 1ns/1ps\nmodule tb;\n    logic clk;\n    logic rst;\n");
    for g in &emitted.ports {
        let p = &g.prefix;
        match g.kind {
            PortKind::Callee => {
                tb.push_str(&format!("    logic {p}_valid;\n    logic {p}_ready;\n"));
                if g.arg_width > 0 {
                    tb.push_str(&format!("    logic [{}:0] {p}_arg;\n", g.arg_width - 1));
                }
                if g.ret_width > 0 {
                    tb.push_str(&format!("    logic [{}:0] {p}_ret;\n", g.ret_width - 1));
                }
            }
            PortKind::Caller => {
                if g.rdy_only {
                    tb.push_str(&format!("    logic {p}_ready;\n"));
                } else {
                    tb.push_str(&format!("    logic {p}_valid;\n    logic {p}_ready;\n"));
                    if g.arg_width > 0 {
                        tb.push_str(&format!("    logic [{}:0] {p}_arg;\n", g.arg_width - 1));
                    }
                    if g.ret_width > 0 {
                        tb.push_str(&format!("    logic [{}:0] {p}_ret;\n", g.ret_width - 1));
                    }
                }
            }
        }
    }
    for (i, (_, expr, w)) in model.probes.iter().enumerate() {
        if *w > 1 {
            tb.push_str(&format!("    logic [{}:0] probe_{i};\n", w - 1));
        } else {
            tb.push_str(&format!("    logic probe_{i};\n"));
        }
        tb.push_str(&format!("    assign probe_{i} = {expr};\n"));
    }
    tb.push_str(&format!(
        "    {} dut (\n        .clk(clk),\n        .rst(rst)",
        emitted.module_name
    ));
    for g in &emitted.ports {
        let p = &g.prefix;
        match g.kind {
            PortKind::Callee => {
                tb.push_str(&format!(
                    ",\n        .{p}_valid({p}_valid),\n        .{p}_ready({p}_ready)"
                ));
                if g.arg_width > 0 {
                    tb.push_str(&format!(",\n        .{p}_arg({p}_arg)"));
                }
                if g.ret_width > 0 {
                    tb.push_str(&format!(",\n        .{p}_ret({p}_ret)"));
                }
            }
            PortKind::Caller => {
                if g.rdy_only {
                    tb.push_str(&format!(",\n        .{p}_ready({p}_ready)"));
                } else {
                    tb.push_str(&format!(
                        ",\n        .{p}_valid({p}_valid),\n        .{p}_ready({p}_ready)"
                    ));
                    if g.arg_width > 0 {
                        tb.push_str(&format!(",\n        .{p}_arg({p}_arg)"));
                    }
                    if g.ret_width > 0 {
                        tb.push_str(&format!(",\n        .{p}_ret({p}_ret)"));
                    }
                }
            }
        }
    }
    tb.push_str("\n    );\n");
    let mut disp: Vec<(String, String)> = Vec::new();
    for g in &emitted.ports {
        let p = &g.prefix;
        match g.kind {
            PortKind::Callee => {
                disp.push((format!("{p}_ready"), format!("{p}_ready")));
                if g.ret_width > 0 {
                    disp.push((format!("{p}_ret"), format!("{p}_ret")));
                }
            }
            PortKind::Caller => {
                if !g.rdy_only {
                    disp.push((format!("{p}_valid"), format!("{p}_valid")));
                    if g.arg_width > 0 {
                        disp.push((format!("{p}_arg"), format!("{p}_arg")));
                    }
                }
            }
        }
    }
    for (i, (key, _, _)) in model.probes.iter().enumerate() {
        disp.push((key.clone(), format!("probe_{i}")));
    }
    let fmt = disp
        .iter()
        .map(|(k, _)| format!("{k}=%h"))
        .collect::<Vec<_>>()
        .join(" ");
    let args = disp
        .iter()
        .map(|(_, v)| v.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let mut inputs: Vec<(String, u32)> = Vec::new();
    for g in &emitted.ports {
        let p = &g.prefix;
        match g.kind {
            PortKind::Callee => {
                inputs.push((format!("{p}_valid"), 1));
                if g.arg_width > 0 {
                    inputs.push((format!("{p}_arg"), g.arg_width));
                }
            }
            PortKind::Caller => {
                inputs.push((format!("{p}_ready"), 1));
                if !g.rdy_only && g.ret_width > 0 {
                    inputs.push((format!("{p}_ret"), g.ret_width));
                }
            }
        }
    }
    tb.push_str("    initial begin\n");
    tb.push_str("        clk = 1'b0;\n        rst = 1'b1;\n");
    for (name, _) in &inputs {
        tb.push_str(&format!("        {name} = '0;\n"));
    }
    // Edge-aligned reset (D9(b)): rst through the first posedge.
    tb.push_str("        #5 clk = 1'b1;\n        #5 clk = 1'b0;\n        rst = 1'b0;\n");
    for (cycle, cyc_stim) in model.stim.iter().enumerate() {
        for (name, w) in &inputs {
            let v = cyc_stim.get(name).map(|s| s.as_str()).unwrap_or("0");
            tb.push_str(&format!("        {name} = {w}'h{v};\n"));
        }
        tb.push_str(&format!(
            "        #4 $display(\"CYC {cycle} {fmt}\", {args});\n"
        ));
        tb.push_str("        #1 clk = 1'b1;\n        #5 clk = 1'b0;\n");
    }
    tb.push_str("        $finish;\n    end\nendmodule\n");
    tb
}

fn parse_sv_obs(stdout: &str) -> Vec<Obs> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        if let Some(rest) = line.trim().strip_prefix("CYC ") {
            let mut obs = Obs::new();
            for tok in rest.split_whitespace().skip(1) {
                if let Some((k, v)) = tok.split_once('=') {
                    obs.insert(k.to_string(), norm_hex(v));
                }
            }
            out.push(obs);
        }
    }
    out
}

/// Compare CL observations to SV. CL `send_*`/`aux_*` keys are
/// remapped to the actual caller port-group prefixes; a
/// two-site `send` (multi-site try_call) fires on either site.
fn compare(model: &FuzzModel, emitted: &Emitted, cl: &[Obs], sv: &[Obs]) -> Result<(), String> {
    if cl.len() != sv.len() {
        return Err(format!("cycle count CL {} vs SV {}", cl.len(), sv.len()));
    }
    let caller_prefixes = |name: &str| -> Vec<String> {
        emitted
            .ports
            .iter()
            .filter(|g| g.kind == PortKind::Caller && g.name == name && !g.rdy_only)
            .map(|g| g.prefix.clone())
            .collect()
    };
    let send_prefixes = caller_prefixes("send");
    let aux_prefixes = caller_prefixes("aux");
    for (cycle, (c, s)) in cl.iter().zip(sv.iter()).enumerate() {
        for (k, v) in c {
            // Remapped caller keys handled below.
            if k == "send_valid" || k == "send_arg" || k == "aux_valid" || k == "aux_arg" {
                continue;
            }
            match s.get(k) {
                Some(sv_v) if norm_hex(sv_v) == norm_hex(v) => {}
                Some(sv_v) => {
                    return Err(format!(
                        "divergence cycle {cycle} signal {k}: CL={} SV={}",
                        norm_hex(v),
                        norm_hex(sv_v)
                    ))
                }
                None => {
                    return Err(format!(
                        "divergence cycle {cycle} signal {k}: CL={} SV=<missing>",
                        norm_hex(v)
                    ))
                }
            }
        }
        for (key, prefixes) in [("send", &send_prefixes), ("aux", &aux_prefixes)] {
            let Some(cl_valid) = c.get(&format!("{key}_valid")) else {
                continue;
            };
            let sv_valid = prefixes.iter().any(|p| {
                s.get(&format!("{p}_valid"))
                    .is_some_and(|x| norm_hex(x) == "1")
            });
            if (norm_hex(cl_valid) == "1") != sv_valid {
                return Err(format!(
                    "divergence cycle {cycle} signal {key}_valid: CL={} SV={}",
                    norm_hex(cl_valid),
                    sv_valid as u64
                ));
            }
            if let Some(cl_arg) = c.get(&format!("{key}_arg")) {
                let ok = prefixes.iter().any(|p| {
                    s.get(&format!("{p}_valid"))
                        .is_some_and(|x| norm_hex(x) == "1")
                        && s.get(&format!("{p}_arg"))
                            .is_some_and(|x| norm_hex(x) == norm_hex(cl_arg))
                });
                if !ok {
                    let sv_args: Vec<String> = prefixes
                        .iter()
                        .map(|p| {
                            format!(
                                "{p}_arg={}",
                                s.get(&format!("{p}_arg")).cloned().unwrap_or_default()
                            )
                        })
                        .collect();
                    return Err(format!(
                        "divergence cycle {cycle} signal {key}_arg: CL={} SV={}",
                        norm_hex(cl_arg),
                        sv_args.join(" ")
                    ));
                }
            }
        }
    }
    let _ = model;
    Ok(())
}

fn write_artifact(
    dir: &Path,
    model: &FuzzModel,
    emitted: Option<&Emitted>,
    kind: &str,
    detail: &str,
) -> PathBuf {
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join(format!("seed-{}.txt", model.seed));
    let mut text = format!(
        "ratchet-sv fuzz failure\nseed: {}\nkind: {kind}\ndetail: {detail}\nfeatures: {:?}\n\n=== model source ===\n{}\n",
        model.seed, model.features, model.source
    );
    if let Some(e) = emitted {
        text.push_str(&format!("\n=== emitted SV ===\n{}\n", e.sv));
    }
    text.push_str("\n=== stimulus (SV inputs per cycle) ===\n");
    for (i, cyc) in model.stim.iter().enumerate() {
        text.push_str(&format!("{i}: {cyc:?}\n"));
    }
    let _ = std::fs::write(&path, text);
    path
}

struct SvOutcome {
    seed: u64,
    verilator: Result<Vec<Obs>, String>,
    icarus: Option<Result<Vec<Obs>, String>>,
}

fn run_sv(
    model: &FuzzModel,
    emitted: &Emitted,
    verilator: &Path,
    iverilog: Option<&Path>,
    work_root: &Path,
) -> SvOutcome {
    let dir = work_root.join(format!("seed-{}", model.seed));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("dut.sv"), &emitted.sv);
    let _ = std::fs::write(dir.join("tb.sv"), gen_tb(emitted, model));
    let verilator_res = (|| -> Result<Vec<Obs>, String> {
        let mut cmd = Command::new(verilator);
        if let Ok(root) = std::env::var("VERILATOR_ROOT") {
            cmd.env("VERILATOR_ROOT", root);
        }
        let out = cmd
            .current_dir(&dir)
            .args([
                "--binary",
                "--timing",
                "-DRATCHET_SV_ASSERT",
                "--top-module",
                "tb",
                "-Mdir",
                "obj",
                "dut.sv",
                "tb.sv",
            ])
            .output()
            .map_err(|e| format!("run verilator: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "verilator build failed:\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let run = Command::new(dir.join("obj/Vtb"))
            .current_dir(&dir)
            .output()
            .map_err(|e| format!("run verilated tb: {e}"))?;
        if !run.status.success() {
            return Err(format!(
                "verilated tb failed (SV assertion?):\n{}\n{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            ));
        }
        let obs = parse_sv_obs(&String::from_utf8_lossy(&run.stdout));
        if obs.len() != model.stim.len() {
            return Err(format!(
                "SV cycle count {} vs stimulus {}",
                obs.len(),
                model.stim.len()
            ));
        }
        Ok(obs)
    })();
    let icarus_res = iverilog.map(|iverilog| -> Result<Vec<Obs>, String> {
        let out = Command::new(iverilog)
            .current_dir(&dir)
            .args([
                "-g2012",
                "-DRATCHET_SV_ASSERT",
                "-o",
                "tb.vvp",
                "-s",
                "tb",
                "dut.sv",
                "tb.sv",
            ])
            .output()
            .map_err(|e| format!("run iverilog: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "iverilog failed:\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let vvp = iverilog.with_file_name("vvp");
        let run = Command::new(&vvp)
            .current_dir(&dir)
            .arg("tb.vvp")
            .output()
            .map_err(|e| format!("run vvp: {e}"))?;
        if !run.status.success() {
            return Err(format!(
                "vvp failed (SV assertion?):\n{}\n{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            ));
        }
        let obs = parse_sv_obs(&String::from_utf8_lossy(&run.stdout));
        if obs.len() != model.stim.len() {
            return Err(format!(
                "Icarus cycle count {} vs stimulus {}",
                obs.len(),
                model.stim.len()
            ));
        }
        Ok(obs)
    });
    SvOutcome {
        seed: model.seed,
        verilator: verilator_res,
        icarus: icarus_res,
    }
}

/// Build the scratch CL crate containing every model and run it.
/// Returns per-seed (status, observations).
fn run_cl(
    models: &[FuzzModel],
    work_root: &Path,
) -> Result<BTreeMap<u64, (String, Vec<Obs>)>, String> {
    let dir = work_root.join("cl-scratch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).map_err(|e| e.to_string())?;
    let ratchet_path = repo_root().join("crates/ratchet");
    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"ratchet-sv-fuzz-scratch\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nratchet = {{ path = {:?} }}\n\n[workspace]\n",
            ratchet_path.to_string_lossy()
        ),
    )
    .map_err(|e| e.to_string())?;
    let mut main = String::new();
    main.push_str("#![allow(dead_code, unused_imports, unused_variables, unexpected_cfgs)]\n");
    main.push_str("use ratchet::{bind, cl_component, cl_impl, Caller, Pending, Sim};\n\n");
    // Sink / source stubs shared by all models.
    main.push_str(
        "#[cl_component]\npub struct U64Sink {\n    #[pending]\n    pub req: Pending<u64>,\n    #[state(default = true)]\n    pub ready: bool,\n    #[state(default = 0)]\n    pub count: u64,\n}\nimpl U64Sink {\n    pub fn construct() -> Self { Self::cl_new() }\n}\n#[cl_impl]\nimpl U64Sink {\n    #[callee(rdy = self.ready)]\n    pub fn recv(&mut self, msg: u64) { self.req.set(msg); }\n    #[commit]\n    pub fn up(&mut self) {\n        if self.req.valid() {\n            self.req.consume();\n            self.count += 1;\n        }\n    }\n}\n\n",
    );
    main.push_str(
        "#[cl_component]\npub struct AuxStub {\n    #[pending]\n    pub req: Pending<u64>,\n    #[state(default = true)]\n    pub ready: bool,\n    #[state(default = 0)]\n    pub ret_val: u64,\n}\nimpl AuxStub {\n    pub fn construct() -> Self { Self::cl_new() }\n}\n#[cl_impl]\nimpl AuxStub {\n    #[callee(rdy = self.ready)]\n    pub fn get(&mut self, msg: u64) -> u64 {\n        self.req.set(msg);\n        self.ret_val\n    }\n    #[commit]\n    pub fn up(&mut self) {\n        if self.req.valid() {\n            self.req.consume();\n        }\n    }\n}\n\n",
    );
    for m in models {
        main.push_str(&format!("mod m{} {{\n", m.seed));
        main.push_str("    use super::{AuxStub, U64Sink};\n");
        main.push_str("    use ratchet::{bind, Sim};\n");
        // Indent model source + driver into the module.
        for line in m.source.lines() {
            main.push_str("    ");
            main.push_str(line);
            main.push('\n');
        }
        for line in m.driver.lines() {
            main.push_str("    ");
            main.push_str(line);
            main.push('\n');
        }
        main.push_str("}\n\n");
    }
    main.push_str("fn main() {\n    std::panic::set_hook(Box::new(|_| {}));\n");
    for m in models {
        main.push_str(&format!("    m{}::run();\n", m.seed));
    }
    main.push_str("}\n");
    std::fs::write(dir.join("src/main.rs"), &main).map_err(|e| e.to_string())?;

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let build = Command::new(&cargo)
        .current_dir(&dir)
        .args(["build", "--offline", "--quiet"])
        .env("CARGO_TARGET_DIR", work_root.join("cl-target"))
        .output()
        .map_err(|e| format!("run cargo for CL scratch crate: {e}"))?;
    if !build.status.success() {
        return Err(format!(
            "CL scratch crate build failed (generator bug):\n{}\n{}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        ));
    }
    let run = Command::new(work_root.join("cl-target/debug/ratchet-sv-fuzz-scratch"))
        .output()
        .map_err(|e| format!("run CL scratch binary: {e}"))?;
    if !run.status.success() {
        return Err(format!(
            "CL scratch binary failed:\n{}\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        ));
    }
    let mut out: BTreeMap<u64, (String, Vec<Obs>)> = BTreeMap::new();
    for line in String::from_utf8_lossy(&run.stdout).lines() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("OBS") => {
                let seed: u64 = it.next().unwrap_or("0").parse().unwrap_or(0);
                let _cycle = it.next();
                let mut obs = Obs::new();
                for tok in it {
                    if let Some((k, v)) = tok.split_once('=') {
                        obs.insert(k.to_string(), norm_hex(v));
                    }
                }
                out.entry(seed).or_default().1.push(obs);
            }
            Some("STATUS") => {
                let seed: u64 = it.next().unwrap_or("0").parse().unwrap_or(0);
                let status = it.collect::<Vec<_>>().join(" ");
                out.entry(seed).or_default().0 = status;
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Run a fuzz campaign. See module docs for classification and
/// artifact rules.
pub fn run_campaign(cfg: &FuzzConfig) -> Result<FuzzReport, String> {
    let mut report = FuzzReport {
        models: cfg.models,
        cycles: cfg.cycles,
        ..Default::default()
    };
    let models: Vec<FuzzModel> = (0..cfg.models)
        .map(|i| generate(cfg.seed_start + i as u64, cfg.cycles))
        .collect();
    for m in &models {
        for feat in &m.features {
            *report.feature_counts.entry(feat.clone()).or_default() += 1;
        }
    }

    // Emission first: rejection is recorded, model excluded.
    let mut emitted: BTreeMap<u64, Emitted> = BTreeMap::new();
    for m in &models {
        let sources = [SourceFile::new("fuzz_model.rs", &m.source)];
        match emit(&sources, &m.config) {
            Ok(e) => {
                report.shapes.extend(e.shapes.iter().cloned());
                emitted.insert(m.seed, e);
            }
            Err(e) => report
                .rejected
                .push((m.seed, format!("emission rejected: {e}"))),
        }
    }

    let verilator = find_tool("RATCHET_SV_VERILATOR", "verilator");
    let iverilog = find_tool("RATCHET_SV_IVERILOG", "iverilog");
    let Some(verilator) = verilator else {
        eprintln!(
            "SKIP fuzz campaign: Verilator not found (set RATCHET_SV_VERILATOR or PATH); SV equivalence not run"
        );
        if require_tools() {
            return Err("RATCHET_SV_REQUIRE_TOOLS=1 but Verilator absent".into());
        }
        report.skipped = Some("verilator absent".into());
        return Ok(report);
    };
    if iverilog.is_none() {
        eprintln!("SKIP fuzz icarus subset: Icarus not found (set RATCHET_SV_IVERILOG or PATH)");
        if require_tools() {
            return Err("RATCHET_SV_REQUIRE_TOOLS=1 but Icarus absent".into());
        }
    }

    let work_root = std::env::var_os("RATCHET_SV_FUZZ_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("ratchet-sv-fuzz-{}", std::process::id()))
        });
    let _ = std::fs::create_dir_all(&work_root);
    let failures_dir = std::env::var_os("RATCHET_SV_FUZZ_FAILURES")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target/fuzz-failures"));

    // CL side for every emitted model.
    let live: Vec<&FuzzModel> = models
        .iter()
        .filter(|m| emitted.contains_key(&m.seed))
        .collect();
    let live_owned: Vec<FuzzModel> = live.iter().map(|m| generate(m.seed, cfg.cycles)).collect();
    let cl = run_cl(&live_owned, &work_root)?;

    // Classify CL outcomes; collect models to compare on SV.
    let mut to_compare: Vec<&FuzzModel> = Vec::new();
    for m in &live {
        let (status, obs) = cl.get(&m.seed).cloned().unwrap_or_default();
        if status.starts_with("ok") && obs.len() == cfg.cycles {
            to_compare.push(m);
        } else if status.starts_with("reject") {
            report
                .rejected
                .push((m.seed, format!("elaboration rejected: {status}")));
        } else {
            let detail = format!("CL fault (generator bug): {status}");
            let artifact =
                write_artifact(&failures_dir, m, emitted.get(&m.seed), "cl-fault", &detail);
            report.failures.push(FuzzFailure {
                seed: m.seed,
                kind: "cl-fault".into(),
                detail,
                artifact,
            });
        }
    }

    // SV side, parallel over models.
    let jobs = cfg.jobs.max(1);
    let outcomes: Vec<SvOutcome> = std::thread::scope(|scope| {
        let chunks: Vec<Vec<&FuzzModel>> = (0..jobs)
            .map(|j| {
                to_compare
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % jobs == j)
                    .map(|(_, m)| *m)
                    .collect()
            })
            .collect();
        let handles: Vec<_> = chunks
            .into_iter()
            .enumerate()
            .map(|(j, chunk)| {
                let emitted = &emitted;
                let verilator = &verilator;
                let iverilog = &iverilog;
                let work_root = &work_root;
                scope.spawn(move || {
                    chunk
                        .iter()
                        .enumerate()
                        .map(|(i, m)| {
                            let use_icarus =
                                cfg.icarus_every > 0 && (i * jobs + j) % cfg.icarus_every == 0;
                            run_sv(
                                m,
                                &emitted[&m.seed],
                                verilator,
                                if use_icarus {
                                    iverilog.as_deref()
                                } else {
                                    None
                                },
                                work_root,
                            )
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });

    for outcome in outcomes {
        let m = models.iter().find(|m| m.seed == outcome.seed).unwrap();
        let e = &emitted[&outcome.seed];
        let (_, cl_obs) = cl.get(&outcome.seed).cloned().unwrap_or_default();
        let mut compared = false;
        match &outcome.verilator {
            Ok(sv_obs) => {
                report.verilator_models += 1;
                match compare(m, e, &cl_obs, sv_obs) {
                    Ok(()) => compared = true,
                    Err(detail) => {
                        let artifact =
                            write_artifact(&failures_dir, m, Some(e), "divergence", &detail);
                        report.failures.push(FuzzFailure {
                            seed: m.seed,
                            kind: "divergence".into(),
                            detail,
                            artifact,
                        });
                    }
                }
            }
            Err(detail) => {
                let artifact = write_artifact(&failures_dir, m, Some(e), "sv-tool", detail);
                report.failures.push(FuzzFailure {
                    seed: m.seed,
                    kind: "sv-tool".into(),
                    detail: detail.clone(),
                    artifact,
                });
            }
        }
        if let Some(icarus_res) = &outcome.icarus {
            match icarus_res {
                Ok(sv_obs) => {
                    report.icarus_models += 1;
                    if let Err(detail) = compare(m, e, &cl_obs, sv_obs) {
                        let detail = format!("icarus: {detail}");
                        let artifact =
                            write_artifact(&failures_dir, m, Some(e), "divergence", &detail);
                        report.failures.push(FuzzFailure {
                            seed: m.seed,
                            kind: "divergence".into(),
                            detail,
                            artifact,
                        });
                    }
                }
                Err(detail) => {
                    let artifact = write_artifact(&failures_dir, m, Some(e), "sv-tool", detail);
                    report.failures.push(FuzzFailure {
                        seed: m.seed,
                        kind: "sv-tool".into(),
                        detail: detail.clone(),
                        artifact,
                    });
                }
            }
        }
        if compared {
            report.compared += 1;
            report.cycles_compared += cfg.cycles;
        }
    }
    Ok(report)
}
