//! Formal layer for Ratchet (hybrid path, C1): transition
//! semantics encoding for the stdlib subset, SMT discharge
//! via the env.smt_eval host bridge (single-solver z3 in
//! the WHAT browser seed; no two-solver agreement), and an
//! SVA-style assertion surface with concrete evaluator and
//! monitor compilation. See docs/FORMAL_C1.md and docs/FORMAL_C1_LEDGER.md.

pub mod array;
pub mod buchi;
pub mod cert;
mod cert_theory;
pub mod cegar;
pub mod code_coverage;
pub mod cex;
pub mod data_induction;
pub mod dogfood;
pub mod closure;
pub mod compose_gate;
pub mod connectivity;
pub mod contract;
pub mod corpus;
pub mod coverage;
pub mod crg;
pub mod encode;
pub mod fault;
pub mod float;
pub(crate) mod history_monitor;
pub mod ic3;
pub mod impact;
pub mod impact_auto;
pub mod info_flow;
pub mod inv_synth;
pub mod lean_corpus;
pub mod lean_scanner;
pub mod leanspec;
pub mod ltl;
pub mod mutation;
pub mod parametric;
pub mod proof_cache;
pub mod prop;
pub mod protocol;
pub mod rank;
pub mod refine;
pub mod requirements;
pub mod reg_equiv;
pub mod schedule;
pub mod signoff;
pub mod smt;
pub mod solver;
pub mod structural;
pub mod spec;
pub mod sv;
pub mod syn_parse;
pub mod throughput;
pub mod ts;
pub mod ucis;
pub mod vacuity;
pub mod vcgen;

pub use array::{
    check_arr_sat, check_arr_sat_with, prove_arr, prove_arr_with, ArrExpr, ArrPred,
    ArrReport, ArrSort, ArrValue, ArrVerdict, BindSort, ElemExpr, ElemSort, ScalarExpr,
    ScalarSort, Value,
};
pub use cert::{
    certify_query, certify_smtlib, check_certificate, check_certificate_with_lean,
    check_lean_text, lean_export_query, sha256_hex, CertCheckReport, CertCheckStatus,
    CertLeg, CertVerdict, ProofCertificate,
};
pub use cegar::{
    cone_of_influence, prove_safety_cegar, prove_safety_cegar_with,
    slice_transition_system, CegarIteration, CegarOptions, CegarReport, CegarVerdict,
};
pub use code_coverage::{
    merge_code_coverage_reports, CodeCoverage, CodeCoverageKind, CodeCoverageOptions,
    CodeCoveragePoint, CodeCoverageReport, McDcDecisionPatterns,
    McDcMaskingDecisionPatterns, McDcMaskingWitness, McDcWitness,
    SourceLineCoverage,
};
pub use data_induction::{
    induction_obligations, nested_induction_definitions, prove_by_induction,
    prove_by_induction_with, prove_by_mutual_induction, prove_by_mutual_induction_with,
    prove_forall_by_induction, prove_forall_by_induction_with, InductionLeg, InductionMotive,
    InductionObligation, InductionReport, InductionVerdict,
};
pub use ucis::{validate_ucis_xml, UCIS_XSD};
pub use cex::{CexFstQuery, CexMinimizeOptions, CexSignal, CexTrace, MinimizedCex};
pub use closure::{
    check_coverage_closure, check_coverage_closure_with, ClosureKind, ClosureLeg,
    ClosureObligation, ClosureOptions, ClosureProof, ClosureReport, ClosureStatus,
    ClosureWitness,
};
pub use connectivity::{
    check_connectivity, check_connectivity_with, connectivity_census, ConnectivityCensus,
    ConnectivityCheck, ConnectivityCounterexample, ConnectivityLeg, ConnectivityOptions,
    ConnectivityReport, ConnectivityVerdict, CONNECTIVITY_MAX_DELAY,
    CONNECTIVITY_MAX_ONE_HOT,
};
pub use contract::Contract;
pub use float::{
    bits_abs, bits_copysign, bits_exponent, bits_fraction, bits_is_canonical_nan,
    bits_is_infinite, bits_is_nan, bits_is_normal, bits_is_qnan, bits_is_snan,
    bits_is_subnormal, bits_is_zero, bits_make_nan, bits_neg, bits_pack, bits_payload,
    bits_quiet_nan, bits_sign, check_fp_sat, check_fp_sat_with, classify_bits,
    classify_nan_bits, is_qnan_bits, is_snan_bits, nan_payload_bits, nan_result_bits,
    prove_fp, prove_fp_with, quiet_nan_bits, FpClass, FpExpr, FpFormat, FpNanKind,
    FpNanPolicy, FpPred, FpReport, FpVerdict, RoundingMode,
};
pub use fault::{
    check_fault_campaign, check_fault_campaign_unbounded, check_fault_campaign_unbounded_with,
    check_fault_campaign_with, fault_exclusions, generate_faults, generate_faults_unbounded,
    Fault, FaultBaseline, FaultBit, FaultExclusion, FaultKind, FaultLeg, FaultOptions, FaultReport,
    FaultSiteKind, FaultStatus, UnboundedFaultBaseline, UnboundedFaultLeg, UnboundedFaultReport,
    UnboundedFaultStatus,
};
pub use info_flow::{
    check_info_flow, check_info_flow_with, prove_info_flow_step, prove_info_flow_step_with,
    taint_report, Declassification, InfoFlowCounterexample, InfoFlowLeg, InfoFlowOptions,
    InfoFlowPolicy, InfoFlowReport, InfoFlowVerdict, TaintFlow, TaintKind,
};
pub use inv_synth::{
    synthesize_buchi_invariant, synthesize_parametric_invariant, BuchiInvariantSynthesis,
    InvariantSynthOptions, InvariantSynthVerdict, ParametricInvariantSynthesis,
};
pub use dogfood::{
    dogfood_requirement_set, run_dogfood_signoff, DogfoodOptions, DogfoodReport,
};
pub use ic3::{
    prove_safety_ic3, prove_safety_ic3_with, Ic3Counterexample, Ic3Obligation,
    Ic3Options, Ic3Report, Ic3Verdict,
};
pub use impact::{
    AffectedObligation, ImpactInput, ImpactObligation, ImpactSelection, RecordedVerdict,
    RegressionManifest,
};
pub use impact_auto::{
    extract_certificate_impact, extract_encoded_impact, extract_query_impact,
    extract_rust_file_impact, extract_signoff_impact, extract_solver_config_impact,
    ExtractedImpact,
};
pub use encode::{
    encode, transcription_details, ActionFaults, ActionProgram, BodyInfer, BodyTySite, CallerSite,
    CensusField, EncodeConfig, Encoded, HelperArg, HelperTySite, LocalEvent, LocalOrigin,
    MethodSummary, ProbeLayer, RawAttr, RawConstructStmt, RawEnumDef, RawExpr, RawFieldDecl,
    RawGenericArg, RawHelperBody, RawHelperInput, RawHelperSig, RawHierarchy, RawInterfaceDef,
    RawMethodBody, RawPat, RawRename, RawStructDef, RawToken, RawType, ScanAction, ScanExprAst,
    ScanHelper, ScanMethod, ScanStmtAst, ScanSummary, ScanTouch, ScannerDerivation, ScheduleAction,
    ScheduleDag, TyRes, ValueTyDeriv,
};
pub use mutation::{
    check_mutation_score, check_mutation_score_unbounded, check_mutation_score_unbounded_with,
    check_mutation_score_with, generate_mutants, Mutant, MutationBaseline, MutationKind,
    MutationLeg, MutationOptions, MutationReport, MutationSiteKind, MutationStatus,
    UnboundedMutationBaseline, UnboundedMutationLeg, UnboundedMutationReport,
    UnboundedMutationStatus,
};
pub use parametric::{
    check_parametric_bmc, check_parametric_bmc_with, prove_safety_parametric,
    prove_safety_parametric_with, ParametricBmcReport, ParametricBmcVerdict,
    ParametricCounterexample, ParametricObligation, ParametricOptions, ParametricReport,
    ParametricSystem, ParametricVerdict, ParametricWitness,
};
pub use proof_cache::{ProofCache, ProofCacheInspect, ProofCacheStats};
pub use prop::Prop;
pub use rank::{
    synthesize_buchi_rank, synthesize_buchi_rank_lexicographic, synthesize_eventually_rank,
    synthesize_eventually_rank_lexicographic, LexRankSynthesis, RankOptions, RankSynthesis,
    RankVerdict, LEX_RANK_MAX_COMPONENTS,
};
pub use structural::{
    check_structural_bmc, check_structural_bmc_with, prove_safety_structural,
    prove_safety_structural_with, structural_all, structural_any, structural_count,
    structural_left, structural_next, structural_prev, structural_right, structural_sum,
    FamilyField, StructuralBmcReport, StructuralBmcVerdict, StructuralCounterexample,
    StructuralObligation, StructuralOptions, StructuralProperty, StructuralReport,
    StructuralSystem, StructuralVerdict, StructuralWitness, STRUCTURAL_INDEX,
    STRUCTURAL_INDEX2, STRUCTURAL_INSTANTIATE_CAP,
};
pub use requirements::{
    trace_requirements, EvidenceLink, EvidenceRole, EvidenceVerdict, Requirement,
    RequirementCensus, RequirementKind, RequirementSet, RequirementStatus,
    RequirementTrace, RequirementTraceRow, RequirementWaiver,
};
pub use schedule::{
    check_miter, check_pair_commutativity, check_schedule_invariance, check_two_orders,
    incomparable_pairs, legal_extension, replay_divergence, ScheduleInvarianceReport,
    ScheduleMiterResult, ScheduleReplay, ScheduleVerdict,
};
pub use signoff::{
    merge_signoff_bundles, SignoffBundle, SignoffCensus, SignoffLedgerEntry,
    SignoffLedgerKind, SignoffLedgerStatus, SignoffObligation, SignoffObligationStatus,
    SignoffStatus,
};
pub use smt::{
    solver_gate, solvers_available, DataTypeDef, Expr, FunDef, Query, Solver, SolverResult, Sort,
    Verdict,
};
pub use solver::{
    AgreementPolicy, EngineCapabilities, EngineConfig, EngineKind, QueryNeeds, SolverConfig,
};
pub use ts::{SlicedProof, SourceMap, SourceSpan, TransitionSystem};
pub use vacuity::{
    check_vacuity, check_vacuity_block, check_vacuity_with, named_vacuity_obligations,
    trace_vacuity, vacuity_covers, vacuity_obligations, TraceVacuityLeg,
    TraceVacuityReport, VacuityKind, VacuityLeg, VacuityObligation, VacuityReport,
    VacuityStatus,
};
pub use protocol::{
    apb, axi_channel, credit, eventually_progress, latency_bound, ready_valid, req_ack,
    throughput_at_least, throughput_at_most, Apb, AxiChannel, Credit, ProtocolPack, ReadyValid,
    ReqAck,
};
pub use throughput::{
    check_throughput_bmc, check_throughput_bmc_with, prove_throughput, prove_throughput_with,
    throughput_leaf, ThroughputBmcReport, ThroughputBmcVerdict, ThroughputBound,
    ThroughputCounterexample, ThroughputKind, ThroughputOptions, ThroughputReport,
    ThroughputVerdict, ThroughputWindow, THROUGHPUT_WINDOW_CAP,
};
