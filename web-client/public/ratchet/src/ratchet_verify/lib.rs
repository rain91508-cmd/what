//! UVM-inspired verification layer for Ratchet (MVP spec:
//! `ratchet-verify-mvp-spec-2026-12-22.md`, grill G1–G6).
//!
//! Testbench-side only: unrestricted plain Rust driving a
//! [`ratchet::Sim`] through external interfaces and monitor taps.
//! CL components, the synth subset, and schedule derivation are
//! untouched. Deliberately not a literal UVM port: no factory, no
//! `config_db`, no RAL (deferred), no declarative constraints
//! (deferred to the formal support) — typed builders, `dyn`
//! variation slots, named knobs, constructive stimulus.
//!
//! Shape of a test:
//!
//! ```ignore
//! let mut sim = Sim::new();
//! // ... build DUT, bind, declare_external, elaborate ...
//! let result = run_test("my_test", &mut sim, MyEnv::new(/* handles */),
//!                       RunConfig { seed: 42, ..Default::default() });
//! assert!(result.passed, "{}", result.report);
//! ```
//!
//! The arbiter→queue worked example (feature `example`) is the
//! template: `ratchet_verify::example::run_arbiter_queue`.

pub mod agent;
pub mod callbacks;
pub mod coverage;
#[cfg(feature = "crg")]
pub mod crg;
pub mod env;
pub mod event;
pub mod executor;
pub mod predictor;
pub mod ral;
pub mod regression;
pub mod report;
pub mod scoreboard;
pub mod seqlib;
pub mod stimulus;
pub mod temporal;
pub mod tlm;
pub mod trlog;

#[cfg(feature = "example")]
pub mod example;

pub use agent::{
    spawn_backpressure_sink, spawn_capped_sink, spawn_reactive_responder,
    spawn_ready_valid_driver, spawn_tap_monitor, AgentMode, CappedSink, DelayPattern,
    OutstandingCounter, OverflowPolicy, QuiescenceTimeout, QuiescenceTracker, ResponderStats,
    SinkStats, StallPattern,
};
pub use callbacks::{shared_callbacks, CallbackList, SharedCallbacks};
pub use coverage::{
    merge_serialized_runs, CoverageDriven, Coverpoint, Cross, IntoIndices, NCross,
    SerializableCoverage, Transitions,
};
#[cfg(feature = "crg")]
pub use crg::CrgGenerator;
pub use event::{Barrier, BarrierWait, Event, EventWait};
pub use env::Env;
pub use executor::{
    parse_seed_cli, run_test, seed_override_from_env, CatchAction, Children, Component, Ctx,
    NextCycle, ObjectionGuard, RunConfig, RuntimePhase, TestResult,
};
pub use predictor::Predictor;
pub use ral::{
    Access, BitBashSeq, BusAccess, BusRsp, Field, IdentityAdapter, MirrorCheckSeq, RalPredictor,
    RegAdapter, RegBlock, RegReadSeq, RegWriteSeq, Register, ResetCheckSeq, UpdateSeq,
};
pub use regression::{run_regression, run_test_traced, seed_range, RegressionResult, TracedResult};
pub use report::{KnobValue, Knobs, Report, Severity};
pub use scoreboard::{
    eq_comparator, field_mask_compare, field_masked_comparator, mask_compare, mask_mismatch,
    masked_comparator, ActualSubscriber, CmpScoreboard, Comparator, ExpectedSubscriber, FieldMask,
    FlushReport, LatencyStats, MultiPortScoreboard, PortOrdering, Scoreboard, TaggedScoreboard,
};
pub use seqlib::{choice_seq, gen_seq, items_seq, repeat_seq, ChoiceSeq, RepeatSeq};
pub use stimulus::{
    gen_where, FilterGen, Generator, GeneratorExt, MapGen, PairGen, Randc, Rng, VecGen,
};
pub use temporal::{
    assert_always, assert_eventually_within, assert_implies_within, spawn_assert_captured,
    spawn_assert_captured_disable_if, spawn_heartbeat, CapturedCheck,
};
pub use tlm::{
    seq_fn, spawn_transport_provider, AnalysisPort, ArbFuture, ArbGuard, FnSequence, Item, SendOne,
    SendOneOptions, SeqArbMode, SeqCtx, SeqDone, SeqHandle, SeqItemPort, SeqOptions, SeqStatus,
    Sequence, Sequencer, Subscriber, TlmFifo, TransportFuture, TransportPort,
};
pub use trlog::TrLog;

/// Everything a testbench file usually wants in scope.
pub mod prelude {
    pub use crate::agent::{
        spawn_backpressure_sink, spawn_capped_sink, spawn_reactive_responder,
        spawn_ready_valid_driver, spawn_tap_monitor, AgentMode, CappedSink, DelayPattern,
        OverflowPolicy, QuiescenceTracker,
    };
    pub use crate::callbacks::{shared_callbacks, CallbackList};
    pub use crate::coverage::{
        merge_serialized_runs, CoverageDriven, Coverpoint, Cross, NCross, Transitions,
    };
    #[cfg(feature = "crg")]
    pub use crate::crg::CrgGenerator;
    pub use crate::event::{Barrier, Event};
    pub use crate::env::Env;
    pub use crate::executor::{
        parse_seed_cli, run_test, seed_override_from_env, CatchAction, Children, Component, Ctx,
        ObjectionGuard, RunConfig, RuntimePhase, TestResult,
    };
    pub use crate::predictor::Predictor;
    pub use crate::ral::{
        Access, BitBashSeq, BusAccess, BusRsp, Field, IdentityAdapter, MirrorCheckSeq,
        RalPredictor, RegBlock, RegReadSeq, RegWriteSeq, Register, ResetCheckSeq, UpdateSeq,
    };
    pub use crate::regression::{run_regression, run_test_traced, seed_range};
    pub use crate::report::Knobs;
    pub use crate::scoreboard::{
        CmpScoreboard, FieldMask, MultiPortScoreboard, PortOrdering, Scoreboard, TaggedScoreboard,
    };
    pub use crate::seqlib::{choice_seq, gen_seq, items_seq, repeat_seq};
    pub use crate::stimulus::{gen_where, Generator, GeneratorExt, Randc, Rng};
    pub use crate::temporal::{
        assert_always, assert_eventually_within, assert_implies_within, spawn_assert_captured,
        spawn_assert_captured_disable_if, spawn_heartbeat, CapturedCheck,
    };
    pub use crate::tlm::{
        seq_fn, spawn_transport_provider, AnalysisPort, SendOne, SendOneOptions, SeqArbMode,
        SeqCtx, SeqHandle, SeqItemPort, SeqOptions, SeqStatus, Sequence, Sequencer, Subscriber,
        TlmFifo, TransportPort,
    };
    pub use crate::trlog::TrLog;
}
