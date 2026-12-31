//! Consolidated signoff bundle: one artifact listing every
//! formal obligation, its verdict and engine legs, every
//! assumption / axiom / fairness / declassification the
//! verdicts are modulo, every exclusion with its reason,
//! and the Unknown / failed / refused census — instead of
//! restating those in prose per landing.
//!
//! A bundle is data. Callers add obligations directly or
//! through adapters from the existing report types
//! (IC3/CEGAR/parametric/info-flow/float/closure/vacuity/
//! mutation/fault/coverage/contract/certificate); assumptions named by
//! those reports enter the ledger automatically, owned by
//! the obligation that depends on them. Nothing is
//! silently dropped: an Unknown, a refusal, a bounded-only
//! verdict, an axiom and an exclusion each stay visible in
//! the census and in the status rollup.
//!
//! Status rollup:
//! - `Blocked`: any failed / Unknown / refused obligation,
//!   a refused ledger entry, an invalid bundle, or no
//!   obligations at all (an empty bundle signs off nothing).
//! - `Conditional`: signoff-ready, but modulo named
//!   assumptions/axioms/fairness/declassifications,
//!   exclusions, or bounded-only verdicts.
//! - `Clean`: every obligation proven unbounded and the
//!   ledger empty or fully discharged.
//!
//! `render()` is the human artifact; `to_json()` is the
//! machine artifact (schema `ratchet.signoff/1`, hand-rolled,
//! no new dependencies). `merge_signoff_bundles` consolidates
//! bundles from separate runs: identical entries merge,
//! conflicting verdicts for one obligation refuse by name,
//! never a silent pick.

use crate::cegar::{CegarReport, CegarVerdict};
use crate::cert::{CertCheckReport, CertCheckStatus, ProofCertificate};
use crate::closure::{ClosureReport, ClosureStatus};
use crate::connectivity::{ConnectivityCensus, ConnectivityReport, ConnectivityVerdict};
use crate::contract::ContractProof;
use crate::coverage::{CoverReport, PerInstanceCoverReport};
use crate::fault::{FaultReport, FaultStatus, UnboundedFaultReport, UnboundedFaultStatus};
use crate::float::{FpReport, FpVerdict};
use crate::ic3::{Ic3Report, Ic3Verdict};
use crate::impact::ImpactSelection;
use crate::info_flow::{InfoFlowReport, InfoFlowVerdict};
use crate::mutation::{
    MutationReport, MutationStatus, UnboundedMutationReport, UnboundedMutationStatus,
};
use crate::parametric::{ParametricReport, ParametricVerdict};
use crate::proof_cache::ProofCacheStats;
use crate::smt::SolverResult;
use crate::structural::{
    StructuralBmcReport, StructuralBmcVerdict, StructuralReport, StructuralVerdict,
};
use crate::throughput::{
    ThroughputBmcReport, ThroughputBmcVerdict, ThroughputReport, ThroughputVerdict,
};
use crate::vacuity::{VacuityReport, VacuityStatus};

/// Verdict of one signoff obligation. `Bounded` is a
/// passing verdict that holds only within a stated bound
/// (mutation kill, fault classification, bounded
/// noninterference, ...): signoff-ready, never `Clean`.
/// `Assumed` is an obligation discharged by axiom, not by
/// proof. Neither is ever folded into `Proven`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignoffObligationStatus {
    Proven,
    Bounded,
    Assumed,
    Failed,
    Unknown,
    Refused,
}

impl SignoffObligationStatus {
    pub fn name(&self) -> &'static str {
        match self {
            SignoffObligationStatus::Proven => "proven",
            SignoffObligationStatus::Bounded => "bounded",
            SignoffObligationStatus::Assumed => "assumed",
            SignoffObligationStatus::Failed => "failed",
            SignoffObligationStatus::Unknown => "unknown",
            SignoffObligationStatus::Refused => "refused",
        }
    }
    /// Blocks signoff outright.
    pub fn blocking(&self) -> bool {
        matches!(
            self,
            SignoffObligationStatus::Failed
                | SignoffObligationStatus::Unknown
                | SignoffObligationStatus::Refused
        )
    }
}

/// One obligation in the bundle: a named claim, its class
/// (discharge route / report kind), verdict, the engines
/// that discharged it, how many of those legs were answered
/// by the proof cache, and the originating summary detail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignoffObligation {
    pub name: String,
    pub class: String,
    pub status: SignoffObligationStatus,
    pub engines: Vec<String>,
    pub cached_legs: usize,
    pub detail: String,
}

impl SignoffObligation {
    pub fn new(
        name: &str,
        class: &str,
        status: SignoffObligationStatus,
        detail: &str,
    ) -> SignoffObligation {
        SignoffObligation {
            name: name.to_string(),
            class: class.to_string(),
            status,
            engines: Vec::new(),
            cached_legs: 0,
            detail: detail.to_string(),
        }
    }
    /// Record engine legs (names + proof-cache provenance)
    /// from a discharge's solver results.
    pub fn with_legs(mut self, legs: &[SolverResult]) -> SignoffObligation {
        self.engines = legs.iter().map(|l| l.solver.clone()).collect();
        self.cached_legs = legs.iter().filter(|l| l.cached).count();
        self
    }
}

/// What a ledger entry is. Assumptions, axioms, fairness
/// and declassifications are conditions a verdict is
/// modulo; exclusions are scope deliberately left out,
/// reason required.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignoffLedgerKind {
    Assumption,
    Axiom,
    Fairness,
    Declassification,
    Exclusion,
}

impl SignoffLedgerKind {
    pub fn name(&self) -> &'static str {
        match self {
            SignoffLedgerKind::Assumption => "assumption",
            SignoffLedgerKind::Axiom => "axiom",
            SignoffLedgerKind::Fairness => "fairness",
            SignoffLedgerKind::Declassification => "declassification",
            SignoffLedgerKind::Exclusion => "exclusion",
        }
    }
}

/// Discharge state of a ledger entry. `Assumed` entries are
/// conditions signoff is modulo; `Discharged` entries were
/// themselves proven and no longer condition the verdict;
/// `Excluded` is scope left out with a reason; `Refused`
/// blocks signoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignoffLedgerStatus {
    Assumed,
    Discharged,
    Excluded,
    Refused,
}

impl SignoffLedgerStatus {
    pub fn name(&self) -> &'static str {
        match self {
            SignoffLedgerStatus::Assumed => "assumed",
            SignoffLedgerStatus::Discharged => "discharged",
            SignoffLedgerStatus::Excluded => "excluded",
            SignoffLedgerStatus::Refused => "refused",
        }
    }
}

/// One assumption/axiom/exclusion ledger entry: named,
/// owned (who or what introduced it), with the obligations
/// that depend on it. An entry with no owner or, for an
/// exclusion, no reason refuses by name at insertion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignoffLedgerEntry {
    pub name: String,
    pub kind: SignoffLedgerKind,
    pub owner: String,
    pub status: SignoffLedgerStatus,
    pub detail: String,
    /// Names of obligations depending on this entry.
    pub obligations: Vec<String>,
}

/// Whole-bundle status rollup. See module docs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignoffStatus {
    Clean,
    Conditional,
    Blocked,
}

impl SignoffStatus {
    pub fn name(&self) -> &'static str {
        match self {
            SignoffStatus::Clean => "clean",
            SignoffStatus::Conditional => "conditional",
            SignoffStatus::Blocked => "blocked",
        }
    }
}

/// Counts + named lists behind the rollup: the
/// Unknown/exclusion census in one place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SignoffCensus {
    pub obligations: usize,
    pub proven: usize,
    pub bounded: usize,
    pub assumed: usize,
    pub failed: Vec<String>,
    pub unknown: Vec<String>,
    pub refused: Vec<String>,
    pub assumptions: usize,
    pub axioms: usize,
    pub fairness: usize,
    pub declassifications: usize,
    pub exclusions: Vec<String>,
    pub discharged_ledger: usize,
    pub refused_ledger: Vec<String>,
    pub cached_legs: usize,
    pub engine_legs: usize,
}

/// The consolidated signoff artifact.
#[derive(Clone, Debug)]
pub struct SignoffBundle {
    pub name: String,
    pub obligations: Vec<SignoffObligation>,
    pub ledger: Vec<SignoffLedgerEntry>,
    pub notes: Vec<String>,
    pub proof_cache: Option<ProofCacheStats>,
}

impl SignoffBundle {
    pub fn new(name: &str) -> SignoffBundle {
        assert!(
            !name.trim().is_empty(),
            "signoff bundle: empty bundle name (named refusal)"
        );
        SignoffBundle {
            name: name.to_string(),
            obligations: Vec::new(),
            ledger: Vec::new(),
            notes: Vec::new(),
            proof_cache: None,
        }
    }

    /// Add one obligation. Empty name/class and a duplicate
    /// obligation name refuse by name: two verdicts under
    /// one name is exactly the ambiguity signoff exists to
    /// remove.
    pub fn add_obligation(&mut self, obligation: SignoffObligation) -> &mut Self {
        assert!(
            !obligation.name.trim().is_empty(),
            "signoff bundle `{}`: obligation with empty name (named refusal)",
            self.name
        );
        assert!(
            !obligation.class.trim().is_empty(),
            "signoff bundle `{}`: obligation `{}` with empty class (named refusal)",
            self.name,
            obligation.name
        );
        assert!(
            !self.obligations.iter().any(|o| o.name == obligation.name),
            "signoff bundle `{}`: duplicate obligation `{}` (named refusal; \
             merge bundles to consolidate runs)",
            self.name,
            obligation.name
        );
        self.obligations.push(obligation);
        self
    }

    /// Add a ledger entry. An identical entry (kind, name,
    /// owner, status, detail) merges its obligation
    /// references — the same assumption modulo several
    /// obligations is one ledger line. The same
    /// kind+name+owner with a different status or detail
    /// refuses by name.
    pub fn add_ledger(&mut self, entry: SignoffLedgerEntry) -> &mut Self {
        assert!(
            !entry.name.trim().is_empty(),
            "signoff bundle `{}`: {} ledger entry with empty name (named refusal)",
            self.name,
            entry.kind.name()
        );
        assert!(
            !entry.owner.trim().is_empty(),
            "signoff bundle `{}`: {} `{}` with no owner (named refusal; \
             every assumption/axiom/exclusion is owned)",
            self.name,
            entry.kind.name(),
            entry.name
        );
        if entry.kind == SignoffLedgerKind::Exclusion {
            assert!(
                !entry.detail.trim().is_empty(),
                "signoff bundle `{}`: exclusion `{}` with no reason (named refusal)",
                self.name,
                entry.name
            );
        }
        if let Some(existing) = self
            .ledger
            .iter_mut()
            .find(|e| e.kind == entry.kind && e.name == entry.name && e.owner == entry.owner)
        {
            assert!(
                existing.status == entry.status && existing.detail == entry.detail,
                "signoff bundle `{}`: conflicting {} ledger entry `{}` (owner `{}`): \
                 {} `{}` vs {} `{}` (named refusal)",
                self.name,
                entry.kind.name(),
                entry.name,
                entry.owner,
                existing.status.name(),
                existing.detail,
                entry.status.name(),
                entry.detail
            );
            for obligation in entry.obligations {
                if !existing.obligations.contains(&obligation) {
                    existing.obligations.push(obligation);
                }
            }
            return self;
        }
        self.ledger.push(entry);
        self
    }

    fn ledger_entry(
        &mut self,
        kind: SignoffLedgerKind,
        name: &str,
        owner: &str,
        status: SignoffLedgerStatus,
        detail: &str,
        obligation: Option<&str>,
    ) -> &mut Self {
        self.add_ledger(SignoffLedgerEntry {
            name: name.to_string(),
            kind,
            owner: owner.to_string(),
            status,
            detail: detail.to_string(),
            obligations: obligation.map(|o| vec![o.to_string()]).unwrap_or_default(),
        })
    }

    pub fn add_assumption(&mut self, name: &str, owner: &str, detail: &str) -> &mut Self {
        self.ledger_entry(
            SignoffLedgerKind::Assumption,
            name,
            owner,
            SignoffLedgerStatus::Assumed,
            detail,
            None,
        )
    }

    pub fn add_axiom(&mut self, name: &str, owner: &str, detail: &str) -> &mut Self {
        self.ledger_entry(
            SignoffLedgerKind::Axiom,
            name,
            owner,
            SignoffLedgerStatus::Assumed,
            detail,
            None,
        )
    }

    pub fn add_exclusion(&mut self, name: &str, owner: &str, reason: &str) -> &mut Self {
        self.ledger_entry(
            SignoffLedgerKind::Exclusion,
            name,
            owner,
            SignoffLedgerStatus::Excluded,
            reason,
            None,
        )
    }

    /// Ledger every assumption a report names, owned by and
    /// referencing the obligation it conditions.
    fn add_report_assumptions(&mut self, owner: &str, obligation: &str, assumptions: &[String]) {
        for assumption in assumptions {
            self.ledger_entry(
                SignoffLedgerKind::Assumption,
                assumption,
                owner,
                SignoffLedgerStatus::Assumed,
                "named assumption of the originating report; verdict is modulo it",
                Some(obligation),
            );
        }
    }

    pub fn add_note(&mut self, note: &str) -> &mut Self {
        self.notes.push(note.to_string());
        self
    }

    pub fn set_proof_cache(&mut self, stats: ProofCacheStats) -> &mut Self {
        self.proof_cache = Some(stats);
        self
    }

    // ---- Adapters from existing report types ----

    pub fn add_ic3(&mut self, name: &str, report: &Ic3Report) -> &mut Self {
        let status = match &report.verdict {
            Ic3Verdict::Proven => SignoffObligationStatus::Proven,
            Ic3Verdict::Counterexample(_) => SignoffObligationStatus::Failed,
            Ic3Verdict::Unknown(_) => SignoffObligationStatus::Unknown,
        };
        let legs: Vec<SolverResult> = report
            .final_obligations
            .iter()
            .flat_map(|o| o.results.iter().cloned())
            .collect();
        self.add_obligation(
            SignoffObligation::new(name, "ic3", status, &report.summary()).with_legs(&legs),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        self
    }

    /// Connectivity legs: unbounded Proven / witnessed
    /// reachable-state (concretely replayed, definite)
    /// sign off Proven; no-witness-within-bound is
    /// Bounded, never folded into Proven; Failed /
    /// Unknown (incl. vacuous conditional) block.
    pub fn add_connectivity(&mut self, report: &ConnectivityReport) -> &mut Self {
        for leg in &report.legs {
            let status = match &leg.verdict {
                ConnectivityVerdict::Proven | ConnectivityVerdict::Witness(_) => {
                    SignoffObligationStatus::Proven
                }
                ConnectivityVerdict::NoWitnessWithinBound { .. } => {
                    SignoffObligationStatus::Bounded
                }
                ConnectivityVerdict::Failed(_) => SignoffObligationStatus::Failed,
                ConnectivityVerdict::Unknown(_) => SignoffObligationStatus::Unknown,
            };
            let name = format!("connectivity:{}", leg.name);
            self.add_obligation(
                SignoffObligation::new(&name, "connectivity", status, &leg.summary())
                    .with_legs(&leg.results),
            );
            self.add_report_assumptions(&report.name, &name, &report.assumptions);
        }
        self
    }

    /// Structural census findings enter the ledger as
    /// exclusions (scope to disposition, reason named),
    /// never silently dropped; a clean census adds
    /// nothing.
    pub fn add_connectivity_census(
        &mut self,
        owner: &str,
        census: &ConnectivityCensus,
    ) -> &mut Self {
        for finding in census.findings() {
            self.add_exclusion(
                &format!("connectivity-census:{finding}"),
                owner,
                "structural census finding; disposition (spare / deliberate / fix) belongs to the owner",
            );
        }
        self
    }

    pub fn add_cegar(&mut self, name: &str, report: &CegarReport) -> &mut Self {
        let status = match &report.verdict {
            CegarVerdict::Proven => SignoffObligationStatus::Proven,
            CegarVerdict::Counterexample(_) => SignoffObligationStatus::Failed,
            CegarVerdict::Unknown(_) => SignoffObligationStatus::Unknown,
        };
        let legs: Vec<SolverResult> = report
            .final_obligations
            .iter()
            .flat_map(|o| o.results.iter().cloned())
            .collect();
        self.add_obligation(
            SignoffObligation::new(name, "cegar", status, &report.summary()).with_legs(&legs),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        self
    }

    pub fn add_parametric(&mut self, name: &str, report: &ParametricReport) -> &mut Self {
        let status = match &report.verdict {
            ParametricVerdict::Proven => SignoffObligationStatus::Proven,
            ParametricVerdict::NotProven(_) => SignoffObligationStatus::Failed,
            // An empty domain proved nothing: Unknown for
            // signoff, never a vacuous Proven.
            ParametricVerdict::VacuousDomain => SignoffObligationStatus::Unknown,
            ParametricVerdict::Unknown(_) => SignoffObligationStatus::Unknown,
        };
        let legs: Vec<SolverResult> = report
            .obligations
            .iter()
            .flat_map(|o| o.results.iter().cloned())
            .collect();
        self.add_obligation(
            SignoffObligation::new(name, "parametric", status, &report.summary()).with_legs(&legs),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        self
    }

    pub fn add_structural(&mut self, name: &str, report: &StructuralReport) -> &mut Self {
        let status = match &report.verdict {
            StructuralVerdict::Proven => SignoffObligationStatus::Proven,
            StructuralVerdict::NotProven(_) => SignoffObligationStatus::Failed,
            // An empty domain proved nothing: Unknown for
            // signoff, never a vacuous Proven.
            StructuralVerdict::VacuousDomain => SignoffObligationStatus::Unknown,
            StructuralVerdict::Unknown(_) => SignoffObligationStatus::Unknown,
        };
        let legs: Vec<SolverResult> = report
            .obligations
            .iter()
            .flat_map(|o| o.results.iter().cloned())
            .collect();
        self.add_obligation(
            SignoffObligation::new(name, "structural", status, &report.summary()).with_legs(&legs),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        self
    }

    pub fn add_structural_bmc(&mut self, name: &str, report: &StructuralBmcReport) -> &mut Self {
        let status = match &report.verdict {
            StructuralBmcVerdict::NoBadWithinBound => SignoffObligationStatus::Bounded,
            StructuralBmcVerdict::Counterexample(_) => SignoffObligationStatus::Failed,
            StructuralBmcVerdict::VacuousDomain => SignoffObligationStatus::Unknown,
            StructuralBmcVerdict::Unknown(_) => SignoffObligationStatus::Unknown,
        };
        let legs: Vec<SolverResult> = report
            .obligations
            .iter()
            .flat_map(|o| o.results.iter().cloned())
            .collect();
        self.add_obligation(
            SignoffObligation::new(name, "structural-bmc", status, &report.summary())
                .with_legs(&legs),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        self
    }

    pub fn add_throughput(&mut self, name: &str, report: &ThroughputReport) -> &mut Self {
        let status = match &report.verdict {
            ThroughputVerdict::Proven => SignoffObligationStatus::Proven,
            // A vacuous bound certifies no service:
            // Unknown for signoff, never a vacuous Proven.
            ThroughputVerdict::Vacuous => SignoffObligationStatus::Unknown,
            ThroughputVerdict::Counterexample(_) => SignoffObligationStatus::Failed,
            ThroughputVerdict::Unknown(_) => SignoffObligationStatus::Unknown,
        };
        self.add_obligation(
            SignoffObligation::new(name, "throughput", status, &report.summary())
                .with_legs(&report.results),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        self
    }

    pub fn add_throughput_bmc(&mut self, name: &str, report: &ThroughputBmcReport) -> &mut Self {
        let status = match &report.verdict {
            ThroughputBmcVerdict::NoViolationWithinBound => SignoffObligationStatus::Bounded,
            ThroughputBmcVerdict::VacuousWithinBound => SignoffObligationStatus::Unknown,
            ThroughputBmcVerdict::Counterexample(_) => SignoffObligationStatus::Failed,
            ThroughputBmcVerdict::Unknown(_) => SignoffObligationStatus::Unknown,
        };
        self.add_obligation(
            SignoffObligation::new(name, "throughput-bmc", status, &report.summary())
                .with_legs(&report.results),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        self
    }

    pub fn add_info_flow(&mut self, name: &str, report: &InfoFlowReport) -> &mut Self {
        let status = match report.verdict {
            InfoFlowVerdict::ProvenInductive => SignoffObligationStatus::Proven,
            InfoFlowVerdict::ProvenBounded => SignoffObligationStatus::Bounded,
            InfoFlowVerdict::Leak => SignoffObligationStatus::Failed,
            InfoFlowVerdict::Unknown => SignoffObligationStatus::Unknown,
        };
        let legs: Vec<SolverResult> = report
            .legs
            .iter()
            .flat_map(|l| l.results.iter().cloned())
            .collect();
        self.add_obligation(
            SignoffObligation::new(name, "info-flow", status, &report.summary()).with_legs(&legs),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        for declassification in &report.declassifications {
            self.ledger_entry(
                SignoffLedgerKind::Declassification,
                declassification,
                name,
                SignoffLedgerStatus::Assumed,
                "named declassification; difference permitted only where it holds",
                Some(name),
            );
        }
        self
    }

    /// `expect_proof` distinguishes `prove_fp` (SAT is a
    /// counterexample: Failed) from `check_fp_sat` (SAT is
    /// the witness sought: Bounded — a satisfiability
    /// witness, not a proof of a universal claim).
    pub fn add_fp(&mut self, name: &str, report: &FpReport, expect_proof: bool) -> &mut Self {
        let status = match &report.verdict {
            FpVerdict::Proven => SignoffObligationStatus::Proven,
            FpVerdict::Sat(_) if expect_proof => SignoffObligationStatus::Failed,
            FpVerdict::Sat(_) => SignoffObligationStatus::Bounded,
            FpVerdict::Unknown(_) => SignoffObligationStatus::Unknown,
        };
        self.add_obligation(
            SignoffObligation::new(name, "float", status, &report.summary())
                .with_legs(&report.legs),
        );
        self.add_report_assumptions(name, name, &report.assumptions);
        self
    }

    /// One obligation per closure leg, named
    /// `<group>:<leg id>`. Reachable-but-unhit is Failed
    /// (closable is not closed); within-bound-only is
    /// Unknown (never closure). Ignore bins enter the
    /// ledger as exclusions, counted, never discharged.
    pub fn add_closure(&mut self, report: &ClosureReport) -> &mut Self {
        for leg in &report.legs {
            let status = match &leg.status {
                ClosureStatus::Hit | ClosureStatus::ProvenUnreachable => {
                    SignoffObligationStatus::Proven
                }
                ClosureStatus::Reachable => SignoffObligationStatus::Failed,
                ClosureStatus::UnreachableWithinBound | ClosureStatus::Unknown => {
                    SignoffObligationStatus::Unknown
                }
                ClosureStatus::Refused(_) => SignoffObligationStatus::Refused,
            };
            let name = format!("{}:{}", report.group, leg.id);
            self.add_obligation(
                SignoffObligation::new(
                    &name,
                    "coverage-closure",
                    status,
                    &format!("{} ({})", leg.label, leg.status.name()),
                )
                .with_legs(&leg.bounded_results),
            );
        }
        for assumption in &report.assumptions {
            self.ledger_entry(
                SignoffLedgerKind::Assumption,
                assumption,
                &report.group,
                SignoffLedgerStatus::Assumed,
                "named assumption of the originating report; verdict is modulo it",
                None,
            );
            if let Some(entry) = self.ledger.iter_mut().find(|e| {
                e.kind == SignoffLedgerKind::Assumption
                    && &e.name == assumption
                    && e.owner == report.group
            }) {
                for leg in &report.legs {
                    let reference = format!("{}:{}", report.group, leg.id);
                    if !entry.obligations.contains(&reference) {
                        entry.obligations.push(reference);
                    }
                }
            }
        }
        if report.excluded_ignore > 0 {
            self.add_exclusion(
                &format!("{}:ignore-bins", report.group),
                &report.group,
                &format!(
                    "{} ignore bin(s)/combination(s) outside the coverage goal by definition",
                    report.excluded_ignore
                ),
            );
        }
        if report.illegal_hits > 0 {
            self.add_obligation(SignoffObligation::new(
                &format!("{}:illegal-hits", report.group),
                "coverage-closure",
                SignoffObligationStatus::Failed,
                &format!("{} illegal bin hit(s) sampled", report.illegal_hits),
            ));
        }
        self
    }

    /// One obligation per vacuity leg, named
    /// `<statement>:<path>`. Reachable is Proven (the
    /// antecedent can fire); unreachable within the bound
    /// is Failed for signoff — the statement is vacuous
    /// over the searched bound, which is the defect
    /// vacuity checking exists to surface.
    pub fn add_vacuity(&mut self, report: &VacuityReport) -> &mut Self {
        for leg in &report.legs {
            let status = match &leg.status {
                VacuityStatus::Reachable => SignoffObligationStatus::Proven,
                VacuityStatus::UnreachableWithinBound => SignoffObligationStatus::Failed,
                VacuityStatus::Unknown => SignoffObligationStatus::Unknown,
                VacuityStatus::Refused(_) => SignoffObligationStatus::Refused,
            };
            let name = format!("{}:{}", report.name, leg.obligation.path);
            self.add_obligation(
                SignoffObligation::new(&name, "vacuity", status, &leg.obligation.description)
                    .with_legs(&leg.results),
            );
            self.add_report_assumptions(&report.name, &name, &report.assumptions);
        }
        self
    }

    /// One obligation per mutant. Killed is Bounded (kill
    /// within the depth, never unbounded adequacy);
    /// survived is Failed (observable property weakness);
    /// equivalent-within-bound is an exclusion with the
    /// bounded-equivalence reason, out of the denominator
    /// exactly as the mutation score treats it. Truncation
    /// by cap is an exclusion, never silent.
    pub fn add_mutation(&mut self, report: &MutationReport) -> &mut Self {
        for leg in &report.legs {
            let name = format!("{}:{}", report.name, leg.id);
            match &leg.status {
                MutationStatus::EquivalentWithinBound => {
                    self.add_exclusion(
                        &name,
                        &report.name,
                        "mutant equivalent within the bound; excluded from the \
                         adjusted mutation denominator (bounded verdict only)",
                    );
                }
                status => {
                    let mapped = match status {
                        MutationStatus::Killed { .. } => SignoffObligationStatus::Bounded,
                        MutationStatus::Survived => SignoffObligationStatus::Failed,
                        MutationStatus::Unknown => SignoffObligationStatus::Unknown,
                        MutationStatus::Refused(_) => SignoffObligationStatus::Refused,
                        MutationStatus::EquivalentWithinBound => unreachable!(),
                    };
                    let mut legs = leg.results.clone();
                    legs.extend(leg.equivalence_results.iter().cloned());
                    self.add_obligation(
                        SignoffObligation::new(
                            &name,
                            "mutation",
                            mapped,
                            &format!("{} ({})", leg.description, status.name()),
                        )
                        .with_legs(&legs),
                    );
                    self.add_report_assumptions(&report.name, &name, &report.assumptions);
                }
            }
        }
        if report.truncated {
            self.add_exclusion(
                &format!("{}:mutant-cap", report.name),
                &report.name,
                &format!(
                    "mutant cap truncated the generated set ({} generated)",
                    report.generated
                ),
            );
        }
        for cover in &report.ignored_covers {
            self.add_exclusion(
                &format!("{}:cover:{}", report.name, cover),
                &report.name,
                "cover statement is not a mutation kill criterion",
            );
        }
        self
    }

    /// One obligation per fault. Masked/tolerated/detected
    /// are Bounded (within-depth classification, never
    /// unbounded fault tolerance); silent corruption is
    /// Failed. Excluded signals and cap truncation enter
    /// the ledger with their reasons.
    pub fn add_fault(&mut self, report: &FaultReport) -> &mut Self {
        for leg in &report.legs {
            let status = match &leg.status {
                FaultStatus::Masked | FaultStatus::Tolerated | FaultStatus::Detected { .. } => {
                    SignoffObligationStatus::Bounded
                }
                FaultStatus::SilentCorruption { .. } => SignoffObligationStatus::Failed,
                FaultStatus::Unknown => SignoffObligationStatus::Unknown,
                FaultStatus::Refused(_) => SignoffObligationStatus::Refused,
            };
            let name = format!("{}:{}", report.name, leg.id);
            let mut legs = leg.silent_results.clone();
            legs.extend(leg.correctness_results.iter().cloned());
            legs.extend(leg.detection_results.iter().cloned());
            legs.extend(leg.equivalence_results.iter().cloned());
            self.add_obligation(
                SignoffObligation::new(
                    &name,
                    "fault-injection",
                    status,
                    &format!("{} ({})", leg.description, leg.status.name()),
                )
                .with_legs(&legs),
            );
            self.add_report_assumptions(&report.name, &name, &report.assumptions);
        }
        for excluded in &report.excluded {
            self.add_exclusion(&excluded.site_name, &report.name, &excluded.reason);
        }
        if report.truncated {
            self.add_exclusion(
                &format!("{}:fault-cap", report.name),
                &report.name,
                &format!(
                    "fault cap truncated the generated set ({} generated)",
                    report.generated
                ),
            );
        }
        self
    }

    /// One obligation per mutant, all lengths. Killed is
    /// Bounded (a concrete kill witness; adequacy over the
    /// mutant set is still the score, not a proof);
    /// survived is Failed (proven property weakness);
    /// equivalent over all lengths is an exclusion with
    /// the proven-equivalence reason, out of the
    /// denominator exactly as the score treats it.
    /// Truncation by cap is an exclusion, never silent.
    pub fn add_mutation_unbounded(&mut self, report: &UnboundedMutationReport) -> &mut Self {
        for leg in &report.legs {
            let name = format!("{}:{}", report.name, leg.id);
            match &leg.status {
                UnboundedMutationStatus::Equivalent => {
                    self.add_exclusion(
                        &name,
                        &report.name,
                        "mutant equivalent over all lengths (IC3-proven); excluded \
                         from the adjusted mutation denominator",
                    );
                }
                status => {
                    let mapped = match status {
                        UnboundedMutationStatus::Killed { .. } => SignoffObligationStatus::Bounded,
                        UnboundedMutationStatus::Survived => SignoffObligationStatus::Failed,
                        UnboundedMutationStatus::Unknown(_) => SignoffObligationStatus::Unknown,
                        UnboundedMutationStatus::Refused(_) => SignoffObligationStatus::Refused,
                        UnboundedMutationStatus::Equivalent => unreachable!(),
                    };
                    self.add_obligation(
                        SignoffObligation::new(
                            &name,
                            "mutation-unbounded",
                            mapped,
                            &format!("{} ({})", leg.description, status.name()),
                        )
                        .with_legs(&leg.results),
                    );
                    self.add_report_assumptions(&report.name, &name, &report.assumptions);
                }
            }
        }
        if report.truncated {
            self.add_exclusion(
                &format!("{}:mutant-cap", report.name),
                &report.name,
                &format!(
                    "mutant cap truncated the generated set ({} generated)",
                    report.generated
                ),
            );
        }
        for cover in &report.ignored_covers {
            self.add_exclusion(
                &format!("{}:cover:{}", report.name, cover),
                &report.name,
                "cover statement is not a mutation kill criterion",
            );
        }
        self
    }

    /// One obligation per fault, all lengths.
    /// Masked/tolerated/detected are Proven (IC3
    /// classification over every length, modulo the named
    /// assumptions); silent corruption is Failed. Excluded
    /// signals and cap truncation enter the ledger with
    /// their reasons.
    pub fn add_fault_unbounded(&mut self, report: &UnboundedFaultReport) -> &mut Self {
        for leg in &report.legs {
            let status = match &leg.status {
                UnboundedFaultStatus::Masked
                | UnboundedFaultStatus::Tolerated
                | UnboundedFaultStatus::Detected { .. } => SignoffObligationStatus::Proven,
                UnboundedFaultStatus::SilentCorruption { .. } => SignoffObligationStatus::Failed,
                UnboundedFaultStatus::Unknown(_) => SignoffObligationStatus::Unknown,
                UnboundedFaultStatus::Refused(_) => SignoffObligationStatus::Refused,
            };
            let name = format!("{}:{}", report.name, leg.id);
            self.add_obligation(
                SignoffObligation::new(
                    &name,
                    "fault-injection-unbounded",
                    status,
                    &format!("{} ({})", leg.description, leg.status.name()),
                )
                .with_legs(&leg.results),
            );
            self.add_report_assumptions(&report.name, &name, &report.assumptions);
        }
        for excluded in &report.excluded {
            self.add_exclusion(&excluded.site_name, &report.name, &excluded.reason);
        }
        if report.truncated {
            self.add_exclusion(
                &format!("{}:fault-cap", report.name),
                &report.name,
                &format!(
                    "fault cap truncated the generated set ({} generated)",
                    report.generated
                ),
            );
        }
        self
    }

    /// Functional coverage as one obligation: goal met
    /// (weighted percent >= `goal`, 100 by default) with
    /// no illegal hits is Proven; below goal is Failed;
    /// a disabled collector or an empty group is Unknown —
    /// no samples counted is not coverage. An instance
    /// report's obligation names its instance, so several
    /// instances of one covergroup never alias.
    pub fn add_coverage(&mut self, report: &CoverReport) -> &mut Self {
        let status = if report.illegal_hits > 0 {
            SignoffObligationStatus::Failed
        } else if !report.enabled || report.total == 0 {
            SignoffObligationStatus::Unknown
        } else if report.weighted_pct >= report.goal as f64 {
            SignoffObligationStatus::Proven
        } else {
            SignoffObligationStatus::Failed
        };
        let name = match &report.instance {
            Some(instance) => format!("{instance}:{}", report.name),
            None => report.name.clone(),
        };
        self.add_obligation(SignoffObligation::new(
            &name,
            "functional-coverage",
            status,
            &format!(
                "{}/{} bins hit ({:.1}% weighted, goal {}), {} samples, {} illegal hits, enabled={}",
                report.hit,
                report.total,
                report.weighted_pct,
                report.goal,
                report.samples,
                report.illegal_hits,
                report.enabled
            ),
        ));
        self
    }

    /// Per-instance functional coverage as one obligation:
    /// Proven only when every reported instance meets its
    /// own goal (when `per_instance`) and the merged type
    /// meets the type goal (when `merge_instances`) — a
    /// merged-full type with a partial instance is Failed,
    /// never hidden by the merge. Illegal hits anywhere
    /// are Failed; no instances, a disabled instance, or
    /// an empty group is Unknown.
    pub fn add_per_instance_coverage(&mut self, report: &PerInstanceCoverReport) -> &mut Self {
        let instance_status = |r: &CoverReport| {
            if r.illegal_hits > 0 {
                SignoffObligationStatus::Failed
            } else if !r.enabled || r.total == 0 {
                SignoffObligationStatus::Unknown
            } else if r.weighted_pct >= r.goal as f64 {
                SignoffObligationStatus::Proven
            } else {
                SignoffObligationStatus::Failed
            }
        };
        let mut statuses: Vec<SignoffObligationStatus> = Vec::new();
        if report.per_instance {
            if report.instances.is_empty() {
                statuses.push(SignoffObligationStatus::Unknown);
            }
            statuses.extend(report.instances.iter().map(instance_status));
        }
        if report.merge_instances {
            match &report.merged {
                Some(merged) => statuses.push(instance_status(merged)),
                None => statuses.push(SignoffObligationStatus::Unknown),
            }
        }
        if report.illegal_hits > 0 {
            statuses.push(SignoffObligationStatus::Failed);
        }
        let status = if statuses
            .iter()
            .any(|s| *s == SignoffObligationStatus::Failed)
        {
            SignoffObligationStatus::Failed
        } else if statuses.is_empty()
            || statuses
                .iter()
                .any(|s| *s == SignoffObligationStatus::Unknown)
        {
            SignoffObligationStatus::Unknown
        } else {
            SignoffObligationStatus::Proven
        };
        let instances = report
            .instances
            .iter()
            .map(|r| {
                format!(
                    "{} {}/{} ({:.1}%/goal {})",
                    r.instance.as_deref().unwrap_or("?"),
                    r.hit,
                    r.total,
                    r.weighted_pct,
                    r.goal
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.add_obligation(SignoffObligation::new(
            &report.name,
            "functional-coverage",
            status,
            &format!(
                "per_instance={} merge_instances={} type {:.1}%/goal {}, instances [{}], {} instance-samples, {} illegal hits",
                report.per_instance,
                report.merge_instances,
                report.pct(),
                report.goal,
                instances,
                report.samples,
                report.illegal_hits
            ),
        ));
        self
    }

    /// Contract discharge: proven is Proven; an
    /// axiom-assumed ensures is Assumed with every axiom in
    /// the ledger (never folded into Proven); anything else
    /// is Failed with the contract verdict as detail.
    /// Not-run legs and caller residue enter the ledger.
    pub fn add_contract(&mut self, name: &str, proof: &ContractProof) -> &mut Self {
        let status = if proof.proven() {
            SignoffObligationStatus::Proven
        } else if proof.ensures_assumed {
            SignoffObligationStatus::Assumed
        } else {
            SignoffObligationStatus::Failed
        };
        let legs: Vec<SolverResult> = proof
            .ensures_legs
            .iter()
            .chain(proof.div_guard_legs.iter())
            .chain(proof.never_panics_legs.iter())
            .chain(proof.variant_legs.iter())
            .chain(proof.loop_invariant_legs.iter())
            .flat_map(|(_, leg)| [leg.0.clone(), leg.1.clone()])
            .collect();
        self.add_obligation(
            SignoffObligation::new(name, "contract", status, &proof.verdict()).with_legs(&legs),
        );
        for axiom in &proof.axioms_used {
            self.ledger_entry(
                SignoffLedgerKind::Axiom,
                axiom,
                name,
                SignoffLedgerStatus::Assumed,
                "ensures assumed under this axiom, not discharged",
                Some(name),
            );
        }
        for not_run in &proof.not_run {
            self.ledger_entry(
                SignoffLedgerKind::Exclusion,
                not_run,
                name,
                SignoffLedgerStatus::Excluded,
                "contract leg not run, reason in the entry name",
                Some(name),
            );
        }
        for residue in &proof.requires_residue {
            self.ledger_entry(
                SignoffLedgerKind::Assumption,
                residue,
                name,
                SignoffLedgerStatus::Assumed,
                "caller-site requires residue the discharge is conditional on",
                Some(name),
            );
        }
        self
    }

    /// Fold a proof certificate + its independent check in.
    /// Checked evidence under pair policy is Proven;
    /// checked evidence under explicit single policy and
    /// unchecked pair evidence are Bounded (signoff-ready,
    /// never Clean, reason in the detail); a failed check
    /// is Failed. Unchecked reasons also enter the ledger
    /// as assumptions the verdict is modulo.
    pub fn add_certificate(
        &mut self,
        name: &str,
        cert: &ProofCertificate,
        check: &CertCheckReport,
    ) -> &mut Self {
        let status = match check.status {
            CertCheckStatus::Checked if cert.policy == "pair" => SignoffObligationStatus::Proven,
            CertCheckStatus::Checked | CertCheckStatus::Unchecked => {
                SignoffObligationStatus::Bounded
            }
            CertCheckStatus::Failed => SignoffObligationStatus::Failed,
        };
        let mut obligation = SignoffObligation::new(
            name,
            "proof-cert",
            status,
            &format!("{}; {}", cert.summary(), check.summary()),
        );
        obligation.engines = cert.legs.iter().map(|l| l.engine.clone()).collect();
        obligation.cached_legs = cert.legs.iter().filter(|l| l.cached).count();
        self.add_obligation(obligation);
        for reason in &check.unchecked_reasons {
            self.ledger_entry(
                SignoffLedgerKind::Assumption,
                &format!("unchecked evidence: {reason}"),
                name,
                SignoffLedgerStatus::Assumed,
                "certificate evidence not independently checked; verdict rests on the engine pair",
                Some(name),
            );
        }
        self
    }

    // ---- Census, validation, rollup ----

    /// Fold a regression impact selection in: every
    /// affected obligation enters as Unknown (its recorded
    /// verdict, if any, is stale and must not sign off),
    /// carry-forward obligations are noted as standing on
    /// byte-identical inputs. An affected name already in
    /// the bundle refuses by name via add_obligation:
    /// re-discharging it is a new verdict, not an overwrite.
    pub fn add_impact_selection(&mut self, selection: &ImpactSelection) -> &mut Self {
        for affected in &selection.affected {
            self.add_obligation(SignoffObligation::new(
                &affected.name,
                "regression-impact",
                SignoffObligationStatus::Unknown,
                &format!(
                    "stale under regression impact selection: {}",
                    affected.reasons.join("; ")
                ),
            ));
        }
        if !selection.carry_forward.is_empty() {
            self.add_note(&format!(
                "regression impact: {} obligation(s) carry forward on                  byte-identical inputs: {}",
                selection.carry_forward.len(),
                selection.carry_forward.join(", ")
            ));
        }
        if !selection.added_inputs.is_empty() {
            self.add_note(&format!(
                "regression impact: added input(s) unreferenced by any                  obligation: {}",
                selection.added_inputs.join(", ")
            ));
        }
        self
    }

    pub fn census(&self) -> SignoffCensus {
        let mut census = SignoffCensus {
            obligations: self.obligations.len(),
            ..Default::default()
        };
        for obligation in &self.obligations {
            match obligation.status {
                SignoffObligationStatus::Proven => census.proven += 1,
                SignoffObligationStatus::Bounded => census.bounded += 1,
                SignoffObligationStatus::Assumed => census.assumed += 1,
                SignoffObligationStatus::Failed => census.failed.push(obligation.name.clone()),
                SignoffObligationStatus::Unknown => census.unknown.push(obligation.name.clone()),
                SignoffObligationStatus::Refused => census.refused.push(obligation.name.clone()),
            }
            census.engine_legs += obligation.engines.len();
            census.cached_legs += obligation.cached_legs;
        }
        for entry in &self.ledger {
            match (entry.kind, entry.status) {
                (_, SignoffLedgerStatus::Refused) => census.refused_ledger.push(entry.name.clone()),
                (_, SignoffLedgerStatus::Discharged) => census.discharged_ledger += 1,
                (SignoffLedgerKind::Assumption, _) => census.assumptions += 1,
                (SignoffLedgerKind::Axiom, _) => census.axioms += 1,
                (SignoffLedgerKind::Fairness, _) => census.fairness += 1,
                (SignoffLedgerKind::Declassification, _) => census.declassifications += 1,
                (SignoffLedgerKind::Exclusion, _) => census.exclusions.push(entry.name.clone()),
            }
        }
        census
    }

    /// Structural validity, independent of verdicts:
    /// non-empty bundle with obligations, no duplicate or
    /// unnamed obligations, owned ledger entries, reasoned
    /// exclusions, and every ledger obligation reference
    /// resolving to an obligation in the bundle. Errors are
    /// named, all of them, never first-only.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.name.trim().is_empty() {
            errors.push("signoff bundle: empty bundle name".to_string());
        }
        if self.obligations.is_empty() {
            errors.push(format!(
                "signoff bundle `{}`: no obligations (an empty bundle signs off nothing)",
                self.name
            ));
        }
        let mut seen: Vec<&str> = Vec::new();
        for obligation in &self.obligations {
            if obligation.name.trim().is_empty() || obligation.class.trim().is_empty() {
                errors.push(format!(
                    "signoff bundle `{}`: obligation with empty name or class",
                    self.name
                ));
            }
            if seen.contains(&obligation.name.as_str()) {
                errors.push(format!(
                    "signoff bundle `{}`: duplicate obligation `{}`",
                    self.name, obligation.name
                ));
            }
            seen.push(&obligation.name);
            if obligation.cached_legs > obligation.engines.len() {
                errors.push(format!(
                    "signoff bundle `{}`: obligation `{}` claims {} cached legs of {} engine legs",
                    self.name,
                    obligation.name,
                    obligation.cached_legs,
                    obligation.engines.len()
                ));
            }
        }
        for entry in &self.ledger {
            if entry.name.trim().is_empty() || entry.owner.trim().is_empty() {
                errors.push(format!(
                    "signoff bundle `{}`: {} ledger entry with empty name or owner",
                    self.name,
                    entry.kind.name()
                ));
            }
            if entry.kind == SignoffLedgerKind::Exclusion && entry.detail.trim().is_empty() {
                errors.push(format!(
                    "signoff bundle `{}`: exclusion `{}` with no reason",
                    self.name, entry.name
                ));
            }
            for reference in &entry.obligations {
                if !seen.contains(&reference.as_str()) {
                    errors.push(format!(
                        "signoff bundle `{}`: {} `{}` references unknown obligation `{}`",
                        self.name,
                        entry.kind.name(),
                        entry.name,
                        reference
                    ));
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    pub fn status(&self) -> SignoffStatus {
        if self.validate().is_err() {
            return SignoffStatus::Blocked;
        }
        let census = self.census();
        if !census.failed.is_empty()
            || !census.unknown.is_empty()
            || !census.refused.is_empty()
            || !census.refused_ledger.is_empty()
        {
            return SignoffStatus::Blocked;
        }
        if census.bounded > 0
            || census.assumed > 0
            || census.assumptions > 0
            || census.axioms > 0
            || census.fairness > 0
            || census.declassifications > 0
            || !census.exclusions.is_empty()
        {
            return SignoffStatus::Conditional;
        }
        SignoffStatus::Clean
    }

    /// Signoff-ready: Clean or Conditional. Blocked is not
    /// signoff, however many obligations proved.
    pub fn signoff_ready(&self) -> bool {
        self.status() != SignoffStatus::Blocked
    }

    pub fn summary(&self) -> String {
        let census = self.census();
        format!(
            "signoff `{}`: {} — {}/{} proven, {} bounded, {} assumed, \
             {} failed, {} unknown, {} refused; ledger {} assumption(s), \
             {} axiom(s), {} fairness, {} declassification(s), {} exclusion(s), \
             {} discharged; {}/{} engine legs cached",
            self.name,
            self.status().name(),
            census.proven,
            census.obligations,
            census.bounded,
            census.assumed,
            census.failed.len(),
            census.unknown.len(),
            census.refused.len(),
            census.assumptions,
            census.axioms,
            census.fairness,
            census.declassifications,
            census.exclusions.len(),
            census.discharged_ledger,
            census.cached_legs,
            census.engine_legs,
        )
    }

    /// Human artifact: status, census, every obligation,
    /// the full ledger, proof-cache stats, notes, and any
    /// validation errors. Deterministic in insertion order.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Signoff bundle: {}\n\n", self.name));
        out.push_str(&format!("Status: **{}**\n\n", self.status().name()));
        out.push_str(&format!("{}\n\n", self.summary()));
        if let Err(errors) = self.validate() {
            out.push_str("## Validation errors\n\n");
            for error in &errors {
                out.push_str(&format!("- {error}\n"));
            }
            out.push('\n');
        }
        out.push_str("## Obligations\n\n");
        out.push_str("| Obligation | Class | Status | Engines | Cached | Detail |\n");
        out.push_str("|---|---|---|---|---|---|\n");
        for obligation in &self.obligations {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} |\n",
                md_cell(&obligation.name),
                md_cell(&obligation.class),
                obligation.status.name(),
                md_cell(&obligation.engines.join(", ")),
                obligation.cached_legs,
                md_cell(&obligation.detail),
            ));
        }
        out.push_str("\n## Assumption / axiom / exclusion ledger\n\n");
        if self.ledger.is_empty() {
            out.push_str("(empty — no assumptions, axioms, or exclusions)\n");
        } else {
            out.push_str("| Kind | Name | Owner | Status | Obligations | Detail |\n");
            out.push_str("|---|---|---|---|---|---|\n");
            for entry in &self.ledger {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} |\n",
                    entry.kind.name(),
                    md_cell(&entry.name),
                    md_cell(&entry.owner),
                    entry.status.name(),
                    md_cell(&entry.obligations.join(", ")),
                    md_cell(&entry.detail),
                ));
            }
        }
        let census = self.census();
        out.push_str("\n## Unknown / failed / refused census\n\n");
        out.push_str(&format!(
            "- failed: {}\n- unknown: {}\n- refused: {}\n- refused ledger: {}\n- exclusions: {}\n",
            list_or_none(&census.failed),
            list_or_none(&census.unknown),
            list_or_none(&census.refused),
            list_or_none(&census.refused_ledger),
            list_or_none(&census.exclusions),
        ));
        if let Some(stats) = &self.proof_cache {
            out.push_str(&format!(
                "\n## Proof cache\n\n- memory hits: {}\n- disk hits: {}\n- misses: {}\n\
                 - stores: {}\n- corrupt: {}\n- stale version: {}\n- unknown skipped: {}\n",
                stats.memory_hits,
                stats.disk_hits,
                stats.misses,
                stats.stores,
                stats.corrupt,
                stats.stale_version,
                stats.unknown_skipped,
            ));
        }
        if !self.notes.is_empty() {
            out.push_str("\n## Notes\n\n");
            for note in &self.notes {
                out.push_str(&format!("- {note}\n"));
            }
        }
        out
    }

    /// Machine artifact, schema `ratchet.signoff/1`.
    pub fn to_json(&self) -> String {
        let census = self.census();
        let errors = self.validate().err().unwrap_or_default();
        let mut out = String::new();
        out.push_str("{\"schema\":\"ratchet.signoff/1\",\"name\":");
        json_escape(&self.name, &mut out);
        out.push_str(&format!(
            ",\"status\":\"{}\",\"signoff_ready\":{},\"valid\":{}",
            self.status().name(),
            self.signoff_ready(),
            errors.is_empty()
        ));
        out.push_str(",\"validation_errors\":");
        json_str_list(&errors, &mut out);
        out.push_str(&format!(
            ",\"census\":{{\"obligations\":{},\"proven\":{},\"bounded\":{},\"assumed\":{},\
             \"assumptions\":{},\"axioms\":{},\"fairness\":{},\"declassifications\":{},\
             \"discharged_ledger\":{},\"cached_legs\":{},\"engine_legs\":{}",
            census.obligations,
            census.proven,
            census.bounded,
            census.assumed,
            census.assumptions,
            census.axioms,
            census.fairness,
            census.declassifications,
            census.discharged_ledger,
            census.cached_legs,
            census.engine_legs,
        ));
        out.push_str(",\"failed\":");
        json_str_list(&census.failed, &mut out);
        out.push_str(",\"unknown\":");
        json_str_list(&census.unknown, &mut out);
        out.push_str(",\"refused\":");
        json_str_list(&census.refused, &mut out);
        out.push_str(",\"refused_ledger\":");
        json_str_list(&census.refused_ledger, &mut out);
        out.push_str(",\"exclusions\":");
        json_str_list(&census.exclusions, &mut out);
        out.push_str("},\"obligations\":[");
        for (i, obligation) in self.obligations.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            json_escape(&obligation.name, &mut out);
            out.push_str(",\"class\":");
            json_escape(&obligation.class, &mut out);
            out.push_str(&format!(
                ",\"status\":\"{}\",\"cached_legs\":{}",
                obligation.status.name(),
                obligation.cached_legs
            ));
            out.push_str(",\"engines\":");
            json_str_list(&obligation.engines, &mut out);
            out.push_str(",\"detail\":");
            json_escape(&obligation.detail, &mut out);
            out.push('}');
        }
        out.push_str("],\"ledger\":[");
        for (i, entry) in self.ledger.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"kind\":\"{}\",\"status\":\"{}\"",
                entry.kind.name(),
                entry.status.name()
            ));
            out.push_str(",\"name\":");
            json_escape(&entry.name, &mut out);
            out.push_str(",\"owner\":");
            json_escape(&entry.owner, &mut out);
            out.push_str(",\"detail\":");
            json_escape(&entry.detail, &mut out);
            out.push_str(",\"obligations\":");
            json_str_list(&entry.obligations, &mut out);
            out.push('}');
        }
        out.push_str("],\"proof_cache\":");
        match &self.proof_cache {
            None => out.push_str("null"),
            Some(stats) => out.push_str(&format!(
                "{{\"memory_hits\":{},\"disk_hits\":{},\"misses\":{},\"stores\":{},\
                 \"corrupt\":{},\"stale_version\":{},\"unknown_skipped\":{}}}",
                stats.memory_hits,
                stats.disk_hits,
                stats.misses,
                stats.stores,
                stats.corrupt,
                stats.stale_version,
                stats.unknown_skipped,
            )),
        }
        out.push_str(",\"notes\":");
        json_str_list(&self.notes, &mut out);
        out.push('}');
        out
    }

    pub fn export_json_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_json())
    }

    pub fn export_render_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        std::fs::write(path, self.render())
    }
}

/// Consolidate bundles from separate runs into one.
/// Identical obligations/ledger entries merge (ledger
/// obligation references union, proof-cache stats sum);
/// the same obligation name with a different class, status,
/// engines, or detail refuses by name — consolidation
/// never silently picks a verdict. An empty input list
/// refuses by name.
pub fn merge_signoff_bundles(
    name: &str,
    bundles: &[SignoffBundle],
) -> Result<SignoffBundle, String> {
    if bundles.is_empty() {
        return Err(format!(
            "signoff merge `{name}`: no bundles to merge (named refusal)"
        ));
    }
    let mut merged = SignoffBundle::new(name);
    for bundle in bundles {
        for obligation in &bundle.obligations {
            if let Some(existing) = merged
                .obligations
                .iter()
                .find(|o| o.name == obligation.name)
            {
                if existing != obligation {
                    return Err(format!(
                        "signoff merge `{name}`: conflicting obligation `{}`: \
                         {} ({}, {}) vs {} ({}, {}) (named refusal)",
                        obligation.name,
                        existing.status.name(),
                        existing.class,
                        existing.detail,
                        obligation.status.name(),
                        obligation.class,
                        obligation.detail,
                    ));
                }
            } else {
                merged.obligations.push(obligation.clone());
            }
        }
        for entry in &bundle.ledger {
            // Reuse insertion merge/conflict rules, but as a
            // named error rather than a panic.
            let conflict = merged.ledger.iter().any(|e| {
                e.kind == entry.kind
                    && e.name == entry.name
                    && e.owner == entry.owner
                    && (e.status != entry.status || e.detail != entry.detail)
            });
            if conflict {
                return Err(format!(
                    "signoff merge `{name}`: conflicting {} ledger entry `{}` \
                     (owner `{}`) (named refusal)",
                    entry.kind.name(),
                    entry.name,
                    entry.owner
                ));
            }
            merged.add_ledger(entry.clone());
        }
        for note in &bundle.notes {
            if !merged.notes.contains(note) {
                merged.notes.push(note.clone());
            }
        }
        if let Some(stats) = &bundle.proof_cache {
            match &mut merged.proof_cache {
                None => merged.proof_cache = Some(stats.clone()),
                Some(total) => {
                    total.memory_hits += stats.memory_hits;
                    total.disk_hits += stats.disk_hits;
                    total.misses += stats.misses;
                    total.stores += stats.stores;
                    total.corrupt += stats.corrupt;
                    total.stale_version += stats.stale_version;
                    total.unknown_skipped += stats.unknown_skipped;
                }
            }
        }
    }
    Ok(merged)
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn list_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "(none)".to_string()
    } else {
        items.join(", ")
    }
}

fn json_escape(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_str_list(items: &[String], out: &mut String) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_escape(item, out);
    }
    out.push(']');
}
