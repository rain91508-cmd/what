//! Constrained-random generation demo (`make crg`): declarative
//! OP-IMM instruction stimulus for the PicoRV32 model, sampled
//! with ratchet-verify's CRG adapter over ratchet-formal's
//! Randomizer. Constraints are the SV `rand`/`constraint` shape:
//! hard legality (nonzero rd/rs1, rd != rs1, shift immediates are
//! shamts, other immediates small signed), a `dist` over funct3,
//! a soft constraint, and `solve funct3 before imm`.
//!
//! Solver: single-solver z3 through the WHAT host import
//! `env.smt_eval` (docs/z3.md) -- there is no cvc5 in the
//! browser and no two-solver agreement claim. Each sample is
//! re-checked against every hard constraint in plain Rust before
//! it is printed (the CRG legality self-check already did this
//! inside the sampler; the asserts here are the demo's own).
//! Fixed seed: same seed + constraints + z3 replays the campaign.

use ratchet_verify::crg::{cmp, implies, inside, CrgGenerator, Dist, Expr, RandVar, Randomizer};
use ratchet_verify::stimulus::{Generator, Rng};

#[derive(Clone, Copy, Debug)]
struct OpImm {
    funct3: u128,
    rs1: u128,
    rd: u128,
    imm: u128, // raw 12-bit field
}

impl OpImm {
    fn encode(&self) -> u32 {
        ((self.imm as u32) << 20)
            | ((self.rs1 as u32) << 15)
            | ((self.funct3 as u32) << 12)
            | ((self.rd as u32) << 7)
            | 0b001_0011 // OP-IMM
    }
    fn mnemonic(&self) -> &'static str {
        match self.funct3 {
            0 => "addi",
            1 => "slli",
            2 => "slti",
            3 => "sltiu",
            4 => "xori",
            5 => "srli", // imm[11:5] = 0 by the shift constraint
            6 => "ori",
            _ => "andi",
        }
    }
    fn imm_signed(&self) -> i32 {
        let v = self.imm as i32;
        if v & 0x800 != 0 {
            v - 0x1000
        } else {
            v
        }
    }
    fn check(&self) {
        assert!((1..=31).contains(&self.rd), "rd must be nonzero: {self:?}");
        assert!((1..=31).contains(&self.rs1), "rs1 nonzero: {self:?}");
        assert_ne!(self.rd, self.rs1, "rd != rs1: {self:?}");
        assert!(
            self.funct3 <= 7 && self.imm <= 0xfff,
            "field widths: {self:?}"
        );
        if self.funct3 == 1 || self.funct3 == 5 {
            assert!(self.imm < 32, "shift shamt < 32: {self:?}");
        } else {
            assert!(
                (-64..=63).contains(&self.imm_signed()),
                "non-shift imm in -64..=63: {self:?}"
            );
        }
        // The encoded word decodes back to the same fields.
        let w = self.encode();
        assert_eq!(w & 0x7f, 0b001_0011);
        assert_eq!((w >> 7) & 0x1f, self.rd as u32);
        assert_eq!((w >> 12) & 0x7, self.funct3 as u32);
        assert_eq!((w >> 15) & 0x1f, self.rs1 as u32);
        assert_eq!(w >> 20, self.imm as u32);
    }
}

fn main() {
    let seed: u64 = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(0xc0ffee);
    let count: usize = std::env::args()
        .nth(2)
        .and_then(|a| a.parse().ok())
        .unwrap_or(32);

    let funct3 = RandVar::bv_range("funct3", 3, 0, 7);
    let rs1 = RandVar::bv_range("rs1", 5, 1, 31);
    let rd = RandVar::bv_range("rd", 5, 1, 31);
    let imm = RandVar::bv("imm", 12);

    let mut randomizer = Randomizer::new(seed);
    randomizer.add_var(funct3.clone());
    randomizer.add_var(rs1.clone());
    randomizer.add_var(rd.clone());
    randomizer.add_var(imm.clone());
    // Hard legality.
    randomizer.add_hard(
        "rd_ne_rs1",
        Expr::eq(Expr::bv_var("rd", 5), Expr::bv_var("rs1", 5)).not(),
    );
    let is_shift = Expr::or(vec![cmp(&funct3, "==", 1), cmp(&funct3, "==", 5)]);
    randomizer.add_hard("shift_shamt", implies(is_shift.clone(), cmp(&imm, "<", 32)));
    randomizer.add_hard(
        "small_signed_imm",
        implies(
            is_shift.not(),
            inside(&imm, &[(0, 63), (0xfc0, 0xfff)]), // -64..=63
        ),
    );
    // Weighted funct3 proposal (arithmetic/shift heavy), a soft
    // preference for small immediates, and solve-before ordering.
    randomizer.add_dist(
        Dist::new("funct3")
            .per_value(0, 0, 4)
            .per_value(1, 1, 2)
            .per_value(5, 5, 2)
            .split(2, 4, 6)
            .split(6, 7, 4),
    );
    // Proposal distribution aligned with the legal space: a
    // uniform 12-bit imm proposal would almost always be illegal,
    // its pin dropped, and z3 would corner-fill imm=0 every
    // sample (CRG sampling is not uniform over the legal space;
    // proposal shape is the stimulus author's job).
    randomizer.add_dist(
        Dist::new("imm")
            .split(0, 31, 60)
            .split(32, 63, 20)
            .split(0xfc0, 0xfff, 20),
    );
    // Soft: prefer a nonzero immediate. (A soft constraint that
    // routinely conflicts with proposals would sacrifice the imm
    // pin -- pins drop before softs -- and z3 would corner-fill
    // the value; soft constraints here stay near-implied.)
    randomizer.add_soft("prefer_nonzero_imm", cmp(&imm, "!=", 0), 1);
    randomizer.solve_before("funct3", "imm");

    let mut gen = CrgGenerator::new(randomizer, |sample| OpImm {
        funct3: sample["funct3"],
        rs1: sample["rs1"],
        rd: sample["rd"],
        imm: sample["imm"],
    });

    println!(
        "CRG OP-IMM stimulus: seed {seed:#x}, {count} samples, \
         single-solver z3 via env.smt_eval"
    );
    let mut rng = Rng::new(seed);
    let mut funct3_seen = [0u32; 8];
    for i in 0..count {
        // try_gen, not the infallible Generator::gen: solver
        // absence / UNSAT is a named error, printed as such.
        let insn = match gen.try_gen() {
            Ok(insn) => insn,
            Err(e) => {
                eprintln!("CRG failed at sample {i}: {e}");
                std::process::exit(1);
            }
        };
        insn.check();
        funct3_seen[insn.funct3 as usize] += 1;
        println!(
            "{i:2}: {:08x}  {} x{}, x{}, {}",
            insn.encode(),
            insn.mnemonic(),
            insn.rd,
            insn.rs1,
            if insn.funct3 == 1 || insn.funct3 == 5 {
                insn.imm as i32
            } else {
                insn.imm_signed()
            }
        );
        // The Generator slot consumes the same campaign (the
        // sequence RNG is not the sampler's; see CrgGenerator).
        let _ = &mut rng;
    }
    let stats = gen.stats();
    println!(
        "all {count} samples legal; funct3 coverage {funct3_seen:?}; \
         solves/sample {:.2}, pins dropped {}, soft dropped {}",
        stats.solves as f64 / count.max(1) as f64,
        stats.pins_dropped,
        stats.soft_dropped
    );
    // Keep the Generator trait visibly the consumption shape:
    // one more draw through gen() must also be legal.
    let extra: OpImm = gen.gen(&mut rng);
    extra.check();
    println!(
        "generator-slot draw also legal: {:08x} {}",
        extra.encode(),
        extra.mnemonic()
    );
}
