//! Formal layer for Ratchet (hybrid path, C1): transition
//! semantics encoding for the stdlib subset, SMT discharge
//! via the env.smt_eval host bridge (single-solver z3 in
//! the WHAT browser seed; no two-solver agreement), and an
//! SVA-style assertion surface with concrete evaluator and
//! monitor compilation. See docs/FORMAL_C1.md and docs/FORMAL_C1_LEDGER.md.

pub mod contract;
pub mod corpus;
pub mod coverage;
pub mod crg;
pub mod encode;
pub mod prop;
pub mod solver;
pub mod refine;
pub mod schedule;
pub mod sv;
pub mod smt;
pub mod ts;

pub use contract::Contract;
pub use encode::{
    encode, CallerSite, EncodeConfig, Encoded, MethodSummary, ScheduleAction,
    ScheduleDag,
};
pub use prop::Prop;
pub use smt::{solver_gate, solvers_available, Expr, Query, Solver, SolverResult, Sort, Verdict};
pub use solver::{
    AgreementPolicy, EngineCapabilities, EngineConfig, EngineKind, QueryNeeds, SolverConfig,
};
pub use schedule::{
    check_miter, check_pair_commutativity, check_schedule_invariance,
    check_two_orders, incomparable_pairs, legal_extension, replay_divergence,
    ScheduleInvarianceReport, ScheduleMiterResult, ScheduleReplay,
    ScheduleVerdict,
};
pub use ts::TransitionSystem;
