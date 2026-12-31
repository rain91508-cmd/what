//! Spike corpus encodings that are not source-derived:
//! the StorageManager projection abstraction.
//!
//! StorageManager (Nova) is outside the single-slot encoder
//! subset (PendingBatch, Option links, list walks). For the
//! spike it is encoded as a *projection abstraction* over the
//! quantities the free-count invariant and P1/P2 mention:
//! committed `free_count`/`count` (FTQ mode, one thread) plus
//! pending batch occupancies. The abstraction is differentially
//! gated against the simulator (tests/spike.rs) — it is an
//! intermediate model in the TheoremV sense, not a claim of
//! full-component encoding. Batch occupancy enters as bounded
//! counts, which is exactly the kill-criterion surface
//! (solver times on batch occupancy).

use crate::prop::Prop;
use crate::smt::{Expr, Sort};
use crate::ts::{Env, TransitionSystem, Var};

pub const SM_DEPTH: u128 = 4;
// Count projection in Int (QF_LIA): BV subtraction chains
// bit-blast explosively at BMC depth (measured, spike G3).

fn bv(v: u128) -> Expr {
    Expr::int(v as i128)
}
fn var(n: &str) -> Expr {
    Expr::int_var(n)
}

/// StorageManager projection: DEPTH=4, 1 thread, FTQ mode,
/// caps alloc/push 2, pop/release/clear/reset 1 per cycle.
/// Tick = COMMIT applies last cycle's batches in source order
/// (alloc, push, release, pop, clear, reset), then ONCE issues
/// new requests under the source guards
/// (`free_count > reservations` for alloc/push).
pub fn storage_manager_projection() -> TransitionSystem {
    let mut ts = TransitionSystem {
        name: "StorageManagerProjection".into(),
        ..Default::default()
    };
    let state_names = ["free", "cnt", "pa", "pp", "ppop", "prel", "pclear", "preset"];
    for n in state_names {
        ts.state.push(Var {
            name: n.into(),
            sort: Sort::Int,
        });
    }
    ts.init = vec![
        ("free".into(), bv(SM_DEPTH)),
        ("cnt".into(), bv(0)),
        ("pa".into(), bv(0)),
        ("pp".into(), bv(0)),
        ("ppop".into(), bv(0)),
        ("prel".into(), bv(0)),
        ("pclear".into(), bv(0)),
        ("preset".into(), bv(0)),
    ];
    let input_names = ["i_alloc", "i_push", "i_pop", "i_rel", "i_clear", "i_reset"];
    for n in input_names {
        ts.inputs.push(Var {
            name: n.into(),
            sort: Sort::Int,
        });
    }
    let mut env = Env::new();
    for n in state_names {
        env.define(n, var(n));
    }
    // COMMIT: alloc + push apply.
    let applied = Expr::add(env.read("pa"), env.read("pp"));
    env.assign("free", Expr::sub(env.read("free"), applied.clone()));
    env.assign("cnt", Expr::add(env.read("cnt"), applied));
    // release: free min(prel, cnt)
    let freed_rel = Expr::ite(
        Expr::ult(env.read("prel"), env.read("cnt")),
        env.read("prel"),
        env.read("cnt"),
    );
    env.assign("free", Expr::add(env.read("free"), freed_rel.clone()));
    env.assign("cnt", Expr::sub(env.read("cnt"), freed_rel));
    // pop: count at pop application point is a property leaf.
    let cnt_at_pop = env.assign("cnt_at_pop", env.read("cnt"));
    let freed_pop = Expr::ite(
        Expr::ult(env.read("ppop"), env.read("cnt")),
        env.read("ppop"),
        env.read("cnt"),
    );
    let pop_accepted = env.assign(
        "pop_accepted",
        Expr::ite(Expr::ugt(freed_pop.clone(), bv(0)), bv(1), bv(0)),
    );
    env.assign("free", Expr::add(env.read("free"), freed_pop.clone()));
    env.assign("cnt", Expr::sub(env.read("cnt"), freed_pop));
    // clear, then reset: free whole list.
    for p in ["pclear", "preset"] {
        let active = Expr::ugt(env.read(p), bv(0));
        let freed = Expr::ite(active, env.read("cnt"), bv(0));
        env.assign("free", Expr::add(env.read("free"), freed.clone()));
        env.assign("cnt", Expr::sub(env.read("cnt"), freed));
    }
    let free_after_commit = env.read("free");
    // ONCE legality: caps + alloc/push guard
    // (free_count > reservations at each call => total <= free).
    let mut constraints = vec![
        Expr::ule(bv(0), var("i_alloc")),
        Expr::ule(bv(0), var("i_push")),
        Expr::ule(bv(0), var("i_pop")),
        Expr::ule(bv(0), var("i_rel")),
        Expr::ule(bv(0), var("i_clear")),
        Expr::ule(bv(0), var("i_reset")),
        Expr::ule(var("i_alloc"), bv(2)),
        Expr::ule(var("i_push"), bv(2)),
        Expr::ule(var("i_pop"), bv(1)),
        Expr::ule(var("i_rel"), bv(1)),
        Expr::ule(var("i_clear"), bv(1)),
        Expr::ule(var("i_reset"), bv(1)),
        Expr::ule(
            Expr::add(var("i_alloc"), var("i_push")),
            free_after_commit,
        ),
    ];
    ts.constraints.append(&mut constraints);
    // Next boundary: free/cnt after commit; pendings = issued.
    ts.next_state = vec![
        ("free".into(), env.read("free")),
        ("cnt".into(), env.read("cnt")),
        ("pa".into(), var("i_alloc")),
        ("pp".into(), var("i_push")),
        ("ppop".into(), var("i_pop")),
        ("prel".into(), var("i_rel")),
        ("pclear".into(), var("i_clear")),
        ("preset".into(), var("i_reset")),
    ];
    ts.step = env.assigns;
    ts.leaves.insert("count".into(), var("cnt"));
    ts.leaves.insert("free_count".into(), var("free"));
    ts.leaves.insert("count_at_pop".into(), cnt_at_pop);
    ts.leaves.insert("pop_accepted".into(), pop_accepted);
    ts.leaves.insert(
        "reset".into(),
        Expr::ite(Expr::ugt(var("preset"), bv(0)), bv(1), bv(0)),
    );
    ts.outputs.push(("count".into(), var("cnt")));
    ts.outputs.push(("free_count".into(), var("free")));
    ts
}

/// Free-count invariant: free + count == DEPTH at every
/// boundary (alloc/push/pop/release/clear/reset all conserve
/// the sum), with each term in range.
pub fn sm_invariant() -> Expr {
    Expr::and(vec![
        Expr::eq(Expr::add(var("free"), var("cnt")), bv(SM_DEPTH)),
        Expr::ule(var("cnt"), bv(SM_DEPTH)),
        Expr::ule(var("free"), bv(SM_DEPTH)),
        Expr::ule(Expr::add(var("pa"), var("pp")), var("free")),
        Expr::ule(var("pa"), bv(2)),
        Expr::ule(var("pp"), bv(2)),
        Expr::ule(var("ppop"), bv(1)),
        Expr::ule(var("prel"), bv(1)),
        Expr::ule(var("pclear"), bv(1)),
        Expr::ule(var("preset"), bv(1)),
    ])
}

/// P1: pop accepted (applied, frees an entry) => count at the
/// pop application point > 0. (Nova's pop_front has no rdy
/// guard — a pop on an empty list is dropped at COMMIT — so
/// "accepted" is the freeing application, named in the spike
/// report as a judgment call.)
pub fn sm_p1() -> Prop {
    Prop::Overlap(
        Box::new(Prop::leaf("pop_accepted")),
        Box::new(Prop::cmp("count_at_pop", ">", 0)),
    )
}

/// Planted false variant: count > 1.
pub fn sm_p1_planted() -> Prop {
    Prop::Overlap(
        Box::new(Prop::leaf("pop_accepted")),
        Box::new(Prop::cmp("count_at_pop", ">", 1)),
    )
}

/// P2: reset applied this cycle => next boundary count == 0.
pub fn sm_p2() -> Prop {
    Prop::NonOverlap(
        Box::new(Prop::leaf("reset")),
        Box::new(Prop::cmp("count", "==", 0)),
    )
}

/// BypassQueueCL invariant over the encoded boundary state.
pub fn bypass_queue_invariant(n: u128) -> Expr {
    let count = Expr::bv_var("count", 32);
    let head = Expr::bv_var("head", 32);
    let tail = Expr::bv_var("tail", 32);
    Expr::and(vec![
        Expr::ule(count.clone(), Expr::bv(n, 32)),
        Expr::ult(head.clone(), Expr::bv(n, 32)),
        Expr::ult(tail.clone(), Expr::bv(n, 32)),
        Expr::eq(
            tail,
            Expr::urem(Expr::add(head, count.clone()), Expr::bv(n, 32)),
        ),
        // pending lifecycle at the boundary
        Expr::implies(
            Expr::bool_var("push_req.valid"),
            Expr::ult(count.clone(), Expr::bv(n, 32)),
        ),
        Expr::implies(
            Expr::bool_var("pop_req.valid"),
            Expr::ugt(count.clone(), Expr::bv(0, 32)),
        ),
        Expr::implies(
            Expr::bool_var("bypassed.valid"),
            Expr::and(vec![
                Expr::eq(count, Expr::bv(0, 32)),
                Expr::bool_var("push_req.valid"),
            ]),
        ),
    ])
}

/// BypassQueueCL invariant strengthened for #[total]
/// discharge (Tier 2 totality): the queue invariant plus
/// occupied-entry initialization (deq poison) and the
/// ghost history equation (bounds `hist`, so the ghost
/// +/-1 updates cannot overflow). The extra conjuncts are
/// the proven ghost/occupancy invariants; the plain queue
/// invariant alone leaves `hist` abstractly unbounded and
/// enq/deq never_panics genuinely SAT under it.
pub fn bypass_queue_totality_invariant(n: u128) -> Expr {
    let head = Expr::bv_var("head", 32);
    let count = Expr::bv_var("count", 32);
    let mut parts = vec![bypass_queue_invariant(n)];
    for i in 0..n {
        let off = Expr::urem(
            Expr::sub(Expr::bv(i, 32), head.clone()),
            Expr::bv(n, 32),
        );
        parts.push(Expr::implies(
            Expr::ult(off, count.clone()),
            Expr::bool_var(format!("data.init[{i}]")),
        ));
    }
    let push_adj = Expr::ite(
        Expr::and(vec![
            Expr::bool_var("push_req.valid"),
            Expr::bool_var("bypassed.valid").not(),
        ]),
        Expr::bv(1, 64),
        Expr::bv(0, 64),
    );
    let pop_adj = Expr::ite(
        Expr::bool_var("pop_req.valid"),
        Expr::bv(1, 64),
        Expr::bv(0, 64),
    );
    parts.push(Expr::eq(
        Expr::bv_var("hist", 64),
        Expr::sub(Expr::add(count.zext(64), push_adj), pop_adj),
    ));
    Expr::and(parts)
}

// ---------- C1 stdlib corpus ----------

use crate::encode::{encode, EncodeConfig, Encoded};

/// One stdlib component in the C1 corpus: source file(s) and
/// the small-parameter specialization the encoder runs at.
/// Proofs are about exactly this specialization.
pub struct CorpusEntry {
    pub name: &'static str,
    pub file: &'static str,
}

pub fn stdlib_sources(file: &str) -> Vec<&'static str> {
    let helpers = include_str!("../../ratchet-stdlib/src/helpers.rs");
    let packet = include_str!("../../ratchet-stdlib/src/packet.rs");
    let main = match file {
        "lib" => include_str!("../../ratchet-stdlib/src/lib.rs"),
        "elastic" => include_str!("../../ratchet-stdlib/src/elastic.rs"),
        "counters" => include_str!("../../ratchet-stdlib/src/counters.rs"),
        "crc_ecc" => include_str!("../../ratchet-stdlib/src/crc_ecc.rs"),
        "fifo_flagship" => include_str!("../../ratchet-stdlib/src/fifo_flagship.rs"),
        "gearbox" => include_str!("../../ratchet-stdlib/src/gearbox.rs"),
        "lfsr" => include_str!("../../ratchet-stdlib/src/lfsr.rs"),
        "arbiters" => include_str!("../../ratchet-stdlib/src/arbiters.rs"),
        "packet" => packet,
        "pipeline" => include_str!("../../ratchet-stdlib/src/pipeline.rs"),
        "replacement" => include_str!("../../ratchet-stdlib/src/replacement.rs"),
        "sync_fifo" => include_str!("../../ratchet-stdlib/src/sync_fifo.rs"),
        "m_unit" => include_str!("../../ratchet-stdlib/src/m_unit.rs"),
        "fp_divsqrt" => include_str!("../../ratchet-stdlib/src/fp_divsqrt.rs"),
        other => panic!("unknown corpus file {other}"),
    };
    if file == "packet" {
        vec![main, helpers]
    } else if file == "pipeline" {
        // TopPipelineCL subcomponents include the lib queues.
        vec![
            main,
            include_str!("../../ratchet-stdlib/src/lib.rs"),
            packet,
            helpers,
        ]
    } else {
        // PacketBeat payload definitions live in packet.rs;
        // gearbox/packet-shaped payloads resolve from there.
        vec![main, packet, helpers]
    }
}

/// Small-parameter specialization shared across the corpus:
/// payload u64, depths 2-4, widths 8, families of 4.
pub fn corpus_config(name: &str) -> EncodeConfig {
    let mut c = EncodeConfig::new(name)
        .type_param("T", "u64")
        .type_param("P", "u64");
    // M-unit components assume 32/64-bit datapaths in their
    // slice forms; specialize at those widths (proofs are
    // about exactly this specialization).
    let (xlen, width) = match name {
        "MultiplierCL" => (64, 32),
        "SerDivCL" => (8, 32),
        _ => (8, 8),
    };
    for (k, v) in [
        ("N", 4), ("DEPTH", 4), ("D", 2), ("W", 8), ("COUNT", 2),
        ("ENTROPY_W", 4), ("OUT_W", 4), ("I_DW", 8), ("O_DW", 16),
        ("LCM", 32), ("FROM", 8), ("TO", 16), ("RATIO", 2),
        ("PAYLOAD_DEPTH", 4), ("PARAM_DEPTH", 2), ("WAYS", 4),
        ("POLY", 0x07), ("INIT", 0), ("XOROUT", 0), ("XOR_OUT", 0),
        ("RESIDUE", 0), ("XLEN", xlen), ("WIDTH", width), ("IDW", 2),
        ("EXP", 4), ("MAN", 3),
    ] {
        c = c.const_param(k, v);
    }
    for k in [
        "STICKY", "MSB_FIRST", "FIB", "PASS", "BUFFERED",
        "REFLECT_IN", "REFLECT_OUT", "SECURE", "REVERSE",
        "EN_DATA", "FALL_THROUGH", "OUTPUT_ZERO", "ONE_HOT", "PERM",
    ] {
        c = c.bool_param(k, false);
    }
    for (k, v) in [("req", 4), ("slots", 3), ("sel_mark", 4), ("taken", 4)] {
        c = c.field_len(k, v);
    }
    let c = c.config_value("policy", "ArbPolicy::FixedPriority")
        .config_value("base", "0")
        .config_value("limit", "16")
        .config_value("param", "0")
        .config_value("mode", "CcArbMode::RoundRobin")
        // GearboxCL LCM=32 = gearbox_lcm(8, 16) and
        // PrimLfsrCL seed=1 / coeffs=table_coeffs::<8>()=0xb8 /
        // identity perm: constructible corpus points
        // (re-specialized 2026-12-24; prior LCM=16 and zero
        // seed/coeffs were refused by construct asserts).
        // PrimLfsrCL SBox output config: corpus width W=8,
        // nonlinear_out requires W>=16 power-of-two, so
        // false is the only legal specialization here.
        .config_value("nonlinear_out", "false")
        .config_value("default_seed", "Bits::<8>::from_u64(1)")
        .config_value("coeffs", "Bits::<8>::from_u64(0xb8)")
        .config_value("perm", "[0u16, 1, 2, 3]")
        .config_value(
            "imem",
            "[Instr { op: Op::Halt, rd: 0, rs1: 0, rs2: 0, imm: 0, target: 0 }; 16]",
        );
    // Corpus admission 4 (2026-12-24): per-component
    // specializations for the stdlib leftovers. DownConverterCL
    // mirrors UpConverterCL (8 -> 16, RATIO=2) in the down
    // direction (FROM = TO * RATIO); UnpackCL rides the corpus
    // defaults (T = P = u64, N = 4, REVERSE = false, the PackCL
    // family size); SeqPlruCL matches the stdlib directed test
    // (SETS = 4, WAYS = 4); SetAssocLruCL matches the stdlib
    // directed test shape (SETS = 2, WAYS = 4, LANES = 3) at
    // PLRU = false, the corpus bool-parameter convention (the
    // TrueLRU fold; PLRU policy is covered by SeqPlruCL /
    // PseudoLruCL). Proofs are about exactly these
    // specializations. Overrides are per-name so no existing
    // corpus encoding gains parameters it does not declare.
    match name {
        // Family callees deq/peek present per output
        // (N = 4): the SV emitter cannot derive a family
        // callee length from the const parameter, so the
        // elaboration lengths are part of the corpus
        // specialization (encoder family length comes from
        // the pending fields, already sized; encoding
        // unchanged).
        "PacketDispatcherCL" => c.field_len("deq", 4).field_len("peek", 4),
        "DownConverterCL" => c.const_param("FROM", 16).const_param("TO", 8),
        "SeqPlruCL" => c.const_param("SETS", 4),
        "SetAssocLruCL" => c
            .const_param("SETS", 2)
            .const_param("LANES", 3)
            .bool_param("PLRU", false)
            .field_len("lane_req", 3),
        _ => c,
    }
}

pub const STDLIB_CORPUS: &[CorpusEntry] = &[
    CorpusEntry { name: "BypassQueueCL", file: "lib" },
    CorpusEntry { name: "PipeQueueCL", file: "lib" },
    CorpusEntry { name: "NormalQueueCL", file: "lib" },
    CorpusEntry { name: "IncrStage", file: "lib" },
    CorpusEntry { name: "DelayPipeDeqCL", file: "lib" },
    CorpusEntry { name: "DelayPipeDeq0CL", file: "lib" },
    CorpusEntry { name: "DelayPipeSendCL", file: "lib" },
    CorpusEntry { name: "DelayPipeSend0CL", file: "lib" },
    CorpusEntry { name: "ArbiterCL", file: "lib" },
    CorpusEntry { name: "SinkCL", file: "lib" },
    CorpusEntry { name: "SourceCL", file: "lib" },
    CorpusEntry { name: "TopCL", file: "lib" },
    CorpusEntry { name: "SpillRegisterCL", file: "elastic" },
    CorpusEntry { name: "StreamRegisterCL", file: "elastic" },
    CorpusEntry { name: "FallThroughRegisterCL", file: "elastic" },
    CorpusEntry { name: "PipeValidCL", file: "elastic" },
    CorpusEntry { name: "PipeReadyCL", file: "elastic" },
    CorpusEntry { name: "BufferValidReadyCL", file: "elastic" },
    CorpusEntry { name: "DelayCL", file: "elastic" },
    CorpusEntry { name: "DeltaCounterCL", file: "counters" },
    CorpusEntry { name: "CounterCL", file: "counters" },
    CorpusEntry { name: "WrapCounterCL", file: "counters" },
    CorpusEntry { name: "CrcProcessorCL", file: "crc_ecc" },
    CorpusEntry { name: "CcFifoCL", file: "fifo_flagship" },
    CorpusEntry { name: "CcFifoFallThroughCL", file: "fifo_flagship" },
    CorpusEntry { name: "CcStreamFifoCL", file: "fifo_flagship" },
    CorpusEntry { name: "CcStreamFifoFallThroughCL", file: "fifo_flagship" },
    CorpusEntry { name: "PrimFifoSyncCL", file: "fifo_flagship" },
    CorpusEntry { name: "PrimFifoPassthroughCL", file: "fifo_flagship" },
    CorpusEntry { name: "GearboxCL", file: "gearbox" },
    CorpusEntry { name: "PackCL", file: "gearbox" },
    CorpusEntry { name: "UpConverterCL", file: "gearbox" },
    CorpusEntry { name: "DownConverterCL", file: "gearbox" },
    CorpusEntry { name: "UnpackCL", file: "gearbox" },
    CorpusEntry { name: "PrimLfsrCL", file: "lfsr" },
    CorpusEntry { name: "ChiselArbiterCL", file: "arbiters" },
    CorpusEntry { name: "ChiselRrArbiterCL", file: "arbiters" },
    CorpusEntry { name: "ChiselLockingArbiterCL", file: "arbiters" },
    CorpusEntry { name: "ChiselLockingRrArbiterCL", file: "arbiters" },
    CorpusEntry { name: "ChiselLockUntilReleaseRrArbiterCL", file: "arbiters" },
    CorpusEntry { name: "CcStreamArbiterCL", file: "arbiters" },
    CorpusEntry { name: "PrimArbiterFixedCL", file: "arbiters" },
    CorpusEntry { name: "PacketArbiterCL", file: "packet" },
    CorpusEntry { name: "PacketDispatcherCL", file: "packet" },
    CorpusEntry { name: "PacketFifoCL", file: "packet" },
    CorpusEntry { name: "FetchCL", file: "pipeline" },
    CorpusEntry { name: "DecodeCL", file: "pipeline" },
    CorpusEntry { name: "ExecuteCL", file: "pipeline" },
    CorpusEntry { name: "RetireSinkCL", file: "pipeline" },
    CorpusEntry { name: "TopPipelineCL", file: "pipeline" },
    CorpusEntry { name: "PseudoLruCL", file: "replacement" },
    CorpusEntry { name: "TrueLruCL", file: "replacement" },
    CorpusEntry { name: "SeqPlruCL", file: "replacement" },
    CorpusEntry { name: "SetAssocLruCL", file: "replacement" },
    CorpusEntry { name: "ReorderQueueCamCL", file: "replacement" },
    CorpusEntry { name: "SyncFifoCL", file: "sync_fifo" },
    CorpusEntry { name: "SyncFifoBufferedCL", file: "sync_fifo" },
    CorpusEntry { name: "MultiplierCL", file: "m_unit" },
    CorpusEntry { name: "SerDivCL", file: "m_unit" },
    CorpusEntry { name: "FpDivSqrtCL", file: "fp_divsqrt" },
];

/// Source labels parallel to `stdlib_sources(file)`, for
/// source-span attribution in `Encoded::source_map`.
pub fn stdlib_source_names(file: &str) -> Vec<String> {
    let names: &[&str] = if file == "packet" {
        &["packet.rs", "helpers.rs"]
    } else if file == "pipeline" {
        &["pipeline.rs", "lib.rs", "packet.rs", "helpers.rs"]
    } else {
        // file label is the stdlib module stem.
        return vec![
            format!("{file}.rs"),
            "packet.rs".to_string(),
            "helpers.rs".to_string(),
        ];
    };
    names.iter().map(|n| n.to_string()).collect()
}

pub fn encode_corpus_entry(entry: &CorpusEntry) -> Result<Encoded, String> {
    let cfg = corpus_config(entry.name).source_names(stdlib_source_names(entry.file));
    encode(&stdlib_sources(entry.file), &cfg)
}
