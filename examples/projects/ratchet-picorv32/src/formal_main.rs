//! Formal discharge demo (`make formal`): small PicoRV32-shaped
//! properties proved by negation -- assert the property's
//! negation, and UNSAT is the proof -- through ratchet-formal's
//! SMT discharge.
//!
//! Solver: single-solver z3 through the WHAT host import
//! `env.smt_eval` (docs/z3.md). There is no cvc5 in the browser,
//! so these are z3-only verdicts: no two-solver agreement is
//! claimed, and the summary line says so. An `unknown` verdict
//! (timeout, missing bridge) is a failure here, never a proof.
//!
//! Properties (all quantified over every bit pattern, not
//! sampled):
//!   1. Byte-lane write strobe: for every address, the PicoRV32
//!      `mem_wstrb = 1 << addr[1:0]` is one-hot (nonzero, and
//!      `wstrb & (wstrb - 1) == 0`).
//!   2. Wrapping add/sub inverse: for all a, b, `(a + b) - b == a`
//!      in BV32 -- the ALU add/sub path's modular arithmetic.
//!   3. Shift-amount legality: a legal SLLI/SRLI immediate field
//!      (imm[11:5] = 0) always has shamt = imm[4:0] < 32, the
//!      constraint `make crg` samples under.
//! Plus one SAT sanity query with a printed model, so a bridge
//! that only ever answered UNSAT could not pass this demo.

use ratchet_formal::smt::{Expr, Query, Verdict};
use ratchet_formal::solver::{EngineKind, SolverConfig};

fn prove(config: &SolverConfig, name: &str, negated: Query) {
    let results = match config.check(&negated) {
        Ok(results) => results,
        Err(e) => {
            eprintln!("formal: {name}: discharge refused: {e}");
            std::process::exit(1);
        }
    };
    assert_eq!(results.len(), 1, "single-engine config");
    let r = &results[0];
    match &r.verdict {
        Verdict::Unsat => println!(
            "PROVED {name} (negation UNSAT, {} {:.3}s, single-solver)",
            r.solver,
            r.elapsed.as_secs_f64()
        ),
        Verdict::Sat(model) => {
            eprintln!("formal: {name}: DISPROVED, counterexample {model:?}");
            std::process::exit(1);
        }
        Verdict::Unknown(why) => {
            eprintln!("formal: {name}: UNKNOWN ({why}); not a proof");
            std::process::exit(1);
        }
    }
}

fn main() {
    // Explicit single-engine configuration: the summary names
    // it, so the verdicts below cannot be read as cross-checked.
    let config = SolverConfig::single(EngineKind::Z3);
    println!("formal discharge: {}", config.describe());
    println!("(single-solver z3 via env.smt_eval; no pair agreement)");

    // 1. mem_wstrb one-hot for every addr[1:0].
    let lane = Expr::bv_var("lane", 2);
    let wstrb = Expr::shl(Expr::bv(1, 4), lane.zext(4));
    let one_hot = Expr::and(vec![
        Expr::eq(wstrb.clone(), Expr::bv(0, 4)).not(),
        Expr::eq(
            Expr::bvand(wstrb.clone(), Expr::sub(wstrb, Expr::bv(1, 4))),
            Expr::bv(0, 4),
        ),
    ]);
    let mut q = Query::new();
    q.assert(one_hot.not());
    prove(&config, "mem_wstrb = 1 << addr[1:0] is one-hot", q);

    // 2. (a + b) - b == a in BV32.
    let a = Expr::bv_var("a", 32);
    let b = Expr::bv_var("b", 32);
    let mut q = Query::new();
    q.assert(Expr::eq(Expr::sub(Expr::add(a.clone(), b.clone()), b), a).not());
    prove(&config, "(a + b) - b == a (BV32 wrapping)", q);

    // 3. Legal shift immediate => shamt < 32. imm is BV12;
    // imm[11:5] = 0 is imm < 32 as an unsigned 12-bit value, and
    // shamt is imm zero-extended -- stated with extract so the
    // field slicing itself is what is proved.
    let imm = Expr::bv_var("imm", 12);
    let legal = Expr::eq(Expr::Extract(Box::new(imm.clone()), 11, 5), Expr::bv(0, 7));
    let shamt = Expr::Extract(Box::new(imm), 4, 0).zext(12);
    let mut q = Query::new();
    q.assert(legal);
    q.assert(Expr::ult(shamt, Expr::bv(32, 12)).not());
    prove(&config, "legal shift imm[11:5]=0 => shamt < 32", q);

    // SAT sanity + model: some rd/rs1/imm the CRG demo could
    // legally generate (rd, rs1 nonzero and distinct, small imm).
    let rd = Expr::bv_var("rd", 5);
    let rs1 = Expr::bv_var("rs1", 5);
    let imm = Expr::bv_var("imm", 12);
    let mut q = Query::new();
    q.assert(Expr::ugt(rd.clone(), Expr::bv(0, 5)));
    q.assert(Expr::ugt(rs1.clone(), Expr::bv(0, 5)));
    q.assert(Expr::eq(rd, rs1).not());
    q.assert(Expr::ule(imm, Expr::bv(63, 12)));
    match config.check(&q) {
        Ok(results) => match &results[0].verdict {
            Verdict::Sat(model) => {
                println!("SAT sanity model: {model:?}");
                assert!(model["rd"] >= 1 && model["rs1"] >= 1);
                assert_ne!(model["rd"], model["rs1"]);
                assert!(model["imm"] <= 63);
            }
            other => {
                eprintln!("formal: SAT sanity query returned {other:?}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("formal: SAT sanity discharge refused: {e}");
            std::process::exit(1);
        }
    }
    println!("formal demo done: 3 properties proved, 1 model checked (z3 only)");
}
