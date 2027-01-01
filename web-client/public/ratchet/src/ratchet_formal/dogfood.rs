//! Signoff / impact / requirements dogfood: this crate
//! signs off one of its own encoded designs in CI
//! instead of only testing the signoff machinery on
//! fixtures.
//!
//! The run discharges two obligations over the encoded
//! `PipeValidCL` corpus specialization (payload `u64`)
//! fresh on every invocation — an IC3 safety proof
//! (output slot never consumed while invalid,
//! pair-required) and a connectivity reachable-state
//! witness (output slot becomes valid, so the safety
//! property is not vacuous over a dead design) — folds
//! them into a [`SignoffBundle`], traces the committed
//! requirement set (`formal-signoff/requirements.json`)
//! against the bundle, and diffs auto-extracted
//! regression-impact inputs (encoder sources, encoded
//! artifact digest, requirement texts) against the
//! committed baseline manifest
//! (`formal-signoff/manifest.json`).
//!
//! Gate semantics: the run is ready only when the
//! bundle is signoff-ready, the requirement trace is
//! signoff-ready, and every impact obligation
//! carry-forwards against the baseline. A source,
//! encoder, or requirement-text change that stales a
//! verdict therefore fails CI by name until the
//! baseline is regenerated with `--update-baseline`
//! in the same change — the stale set is exactly the
//! review surface. Discharge itself is never skipped
//! on a carry-forward: selection is the regression
//! report and baseline gate, not a proof cache.
//!
//! Boundaries named: solver identity is not an impact
//! input here (program paths and binary bytes differ
//! between CI and a developer machine, so binding them
//! would stale the baseline on every environment
//! change); CI pins the solver suite and the bundle
//! records the engine legs that discharged. Scope is
//! the one design above; the rest of the corpus signs
//! off through the formal suite, ledgered as an
//! exclusion in the bundle rather than implied.

use crate::connectivity::{check_connectivity_with, ConnectivityCheck, ConnectivityOptions};
use crate::corpus::{encode_corpus_entry, stdlib_source_names, stdlib_sources, CorpusEntry};
use crate::ic3::{prove_safety_ic3_with, Ic3Options};
use crate::impact::{ImpactSelection, RegressionManifest};
use crate::impact_auto::extract_encoded_impact;
use crate::requirements::{
    trace_requirements, EvidenceLink, Requirement, RequirementKind, RequirementSet,
    RequirementTrace,
};
use crate::signoff::SignoffBundle;
use crate::smt::Expr;
use crate::solver::SolverConfig;
use std::path::PathBuf;

/// Signoff obligation name of the IC3 safety proof.
pub const DOGFOOD_IC3_OBLIGATION: &str = "pipe-valid-no-consume-while-invalid";
/// Signoff obligation name of the connectivity witness
/// (`add_connectivity` prefixes the check name).
pub const DOGFOOD_CONNECTIVITY_OBLIGATION: &str = "connectivity:pipe-valid-valid-reachable";
/// Baseline manifest name; a baseline with any other
/// name refuses instead of diffing against a foreign
/// manifest.
pub const DOGFOOD_MANIFEST_NAME: &str = "ratchet-formal-signoff";

/// The canonical requirement set. The committed
/// `formal-signoff/requirements.json` must equal this
/// set's JSON exactly (drift fails the dogfood test);
/// regenerate it with
/// `ratchet-formal-signoff --print-requirements`.
/// Editing requirement text here and in the JSON
/// stales exactly the linked obligation against the
/// baseline, by design.
pub fn dogfood_requirement_set() -> RequirementSet {
    let mut set = RequirementSet::new("ratchet-formal-signoff");
    set.add(
        Requirement::new(
            "REQ-PIPE-0",
            "PipeValidCL slot lifecycle",
            "The PipeValidCL output slot lifecycle shall be \
             safe and live at the corpus specialization \
             (payload u64) signed off in CI.",
            "crates/ratchet-stdlib/src/elastic.rs (PipeValidCL)",
        )
        .kind(RequirementKind::Functional),
    );
    set.add(
        Requirement::new(
            "REQ-PIPE-1",
            "No consume while invalid",
            "PipeValidCL shall never mark its output slot \
             consumed while the slot is invalid, for all \
             cycle counts.",
            "crates/ratchet-stdlib/src/elastic.rs (PipeValidCL)",
        )
        .kind(RequirementKind::Safety)
        .parent("REQ-PIPE-0")
        .evidence(&[EvidenceLink::verifies(DOGFOOD_IC3_OBLIGATION)]),
    );
    set.add(
        Requirement::new(
            "REQ-PIPE-2",
            "Output slot becomes valid",
            "PipeValidCL output slot shall become valid \
             within 8 cycles of reset under some legal \
             input sequence, so the safety requirement is \
             not vacuous over a dead design.",
            "crates/ratchet-stdlib/src/elastic.rs (PipeValidCL)",
        )
        .kind(RequirementKind::Functional)
        .parent("REQ-PIPE-0")
        .evidence(&[EvidenceLink::verifies(DOGFOOD_CONNECTIVITY_OBLIGATION)]),
    );
    set
}

/// Inputs of one dogfood run.
#[derive(Clone, Debug)]
pub struct DogfoodOptions {
    /// Committed requirement set JSON
    /// (`ratchet.requirements/1`).
    pub requirements: PathBuf,
    /// Committed baseline manifest JSON
    /// (`ratchet.regression-impact/1`).
    pub baseline: PathBuf,
    /// Artifact directory: signoff bundle, requirement
    /// trace, impact selection, and the advanced
    /// manifest are written here on every run, ready
    /// or not.
    pub out_dir: PathBuf,
    /// Regenerate the baseline from this run's fresh
    /// discharge instead of gating on carry-forward.
    /// Bundle and trace readiness still gate.
    pub update_baseline: bool,
    /// Solver configuration for both discharges
    /// (pair-required by default; see
    /// [`SolverConfig::from_env`]).
    pub solver: SolverConfig,
}

/// Outcome of one dogfood run. `ready` is the CI
/// gate; `failures` names every reason it is false.
#[derive(Clone, Debug)]
pub struct DogfoodReport {
    pub bundle: SignoffBundle,
    pub trace: RequirementTrace,
    /// Selection against the baseline; `None` when no
    /// baseline existed (first run / regeneration).
    pub selection: Option<ImpactSelection>,
    /// Obligation-definition drift between baseline and
    /// this run, named per obligation. `select` diffs
    /// inputs only, so a redefined obligation under
    /// identical inputs is caught here, not there.
    pub definition_drift: Vec<String>,
    pub baseline_existed: bool,
    pub baseline_updated: bool,
    pub ready: bool,
    pub failures: Vec<String>,
}

impl DogfoodReport {
    /// One-line-per-artifact summary for CI logs.
    pub fn summary(&self) -> String {
        let selection = match &self.selection {
            Some(sel) if sel.all_carry_forward() && self.definition_drift.is_empty() => {
                format!(
                    "impact: {} obligation(s) carry forward, none affected",
                    sel.carry_forward.len()
                )
            }
            Some(sel) => format!(
                "impact: {} affected, {} carry forward, {} definition drift",
                sel.affected.len(),
                sel.carry_forward.len(),
                self.definition_drift.len()
            ),
            None => "impact: no baseline selection".to_string(),
        };
        let mut out = format!(
            "{}\n{}\n{}\ndogfood signoff: {}",
            self.bundle.summary(),
            self.trace.summary(),
            selection,
            if self.ready { "READY" } else { "NOT READY" },
        );
        for failure in &self.failures {
            out.push_str(&format!("\n  failure: {failure}"));
        }
        out
    }
}

/// Run the dogfood signoff. Refusals (unreadable or
/// malformed requirements/baseline, dangling evidence
/// link, foreign baseline name, encode/discharge
/// errors) return `Err` naming the cause; a completed
/// run that is not ready returns `Ok` with
/// `ready == false` and named failures, artifacts
/// written either way.
pub fn run_dogfood_signoff(options: &DogfoodOptions) -> Result<DogfoodReport, String> {
    let requirements_text = std::fs::read_to_string(&options.requirements).map_err(|e| {
        format!(
            "dogfood signoff: reading requirements `{}`: {e}",
            options.requirements.display()
        )
    })?;
    let requirement_set = RequirementSet::from_json(&requirements_text)
        .map_err(|e| format!("dogfood signoff: requirements: {e}"))?;

    // Fresh discharge over the encoded design.
    let entry = CorpusEntry {
        name: "PipeValidCL",
        file: "elastic",
    };
    let encoded = encode_corpus_entry(&entry)
        .map_err(|e| format!("dogfood signoff: encoding PipeValidCL: {e}"))?;
    let bad = Expr::and(vec![
        Expr::bool_var("out.consumed"),
        Expr::bool_var("out.valid").not(),
    ]);
    let ic3_options = Ic3Options {
        // IC3 discovers the lifecycle clause itself;
        // inheriting the encoder's auto-invariant would
        // sign off the encoder, not the design.
        use_auto_invariant: false,
        solver: options.solver.clone(),
        ..Ic3Options::default()
    };
    let ic3_report = prove_safety_ic3_with(&encoded.ts, &bad, &ic3_options)
        .map_err(|e| format!("dogfood signoff: IC3 discharge: {e}"))?;
    let connectivity_options = ConnectivityOptions {
        solver: options.solver.clone(),
        ..ConnectivityOptions::default()
    };
    let connectivity_report = check_connectivity_with(
        &encoded.ts,
        &[ConnectivityCheck::ReachableState {
            name: "pipe-valid-valid-reachable".to_string(),
            state: "out.valid".to_string(),
            value: 1,
            depth: 8,
        }],
        &connectivity_options,
    )
    .map_err(|e| format!("dogfood signoff: connectivity discharge: {e}"))?;

    let mut bundle = SignoffBundle::new("ratchet-formal-signoff");
    bundle.add_ic3(DOGFOOD_IC3_OBLIGATION, &ic3_report);
    bundle.add_connectivity(&connectivity_report);
    bundle.add_exclusion(
        "corpus-scope",
        "ratchet-formal",
        "this bundle signs off PipeValidCL at the corpus \
         specialization only; the remaining corpus designs \
         sign off through the formal suite, not this bundle",
    );
    bundle.add_note(
        "solver identity is not a regression-impact input in \
         this bundle: CI pins the solver suite and the \
         obligation legs record the discharging engines",
    );

    let trace = trace_requirements(&requirement_set, &bundle)
        .map_err(|errors| format!("dogfood signoff: requirement trace: {}", errors.join("; ")))?;
    trace.add_to_bundle(&mut bundle);
    if let Err(errors) = bundle.validate() {
        return Err(format!(
            "dogfood signoff: bundle invalid: {}",
            errors.join("; ")
        ));
    }

    // Auto-extracted impact graph: encoder sources +
    // encoded artifact per obligation, requirement
    // texts wired to the obligations they verify.
    let sources = stdlib_sources(entry.file);
    let source_names = stdlib_source_names(entry.file);
    let source_pairs: Vec<(&str, &[u8])> = source_names
        .iter()
        .map(|n| n.as_str())
        .zip(sources.iter().map(|s| s.as_bytes()))
        .collect();
    let mut extracted =
        extract_encoded_impact(DOGFOOD_IC3_OBLIGATION, "ic3", &encoded, &source_pairs, None)?;
    extracted = extracted.union(extract_encoded_impact(
        DOGFOOD_CONNECTIVITY_OBLIGATION,
        "connectivity",
        &encoded,
        &source_pairs,
        None,
    )?)?;
    requirement_set.wire_impact(&mut extracted)?;
    let current_manifest = extracted.clone().into_manifest(DOGFOOD_MANIFEST_NAME)?;

    // Baseline diff: input selection plus obligation
    // definition drift.
    let baseline_existed = options.baseline.exists();
    let mut selection = None;
    let mut definition_drift = Vec::new();
    if baseline_existed {
        let baseline_text = std::fs::read_to_string(&options.baseline).map_err(|e| {
            format!(
                "dogfood signoff: reading baseline `{}`: {e}",
                options.baseline.display()
            )
        })?;
        let baseline = RegressionManifest::from_json(&baseline_text)
            .map_err(|e| format!("dogfood signoff: baseline: {e}"))?;
        if baseline.name != DOGFOOD_MANIFEST_NAME {
            return Err(format!(
                "dogfood signoff: baseline manifest named `{}`, \
                 expected `{DOGFOOD_MANIFEST_NAME}` (named refusal; \
                 refusing to diff against a foreign manifest)",
                baseline.name
            ));
        }
        for obligation in &current_manifest.obligations {
            match baseline
                .obligations
                .iter()
                .find(|o| o.name == obligation.name)
            {
                None => definition_drift.push(format!(
                    "obligation `{}` is new (not in baseline)",
                    obligation.name
                )),
                Some(old)
                    if old.class != obligation.class
                        || sorted(&old.inputs) != sorted(&obligation.inputs)
                        || sorted(&old.depends_on) != sorted(&obligation.depends_on) =>
                {
                    definition_drift.push(format!(
                        "obligation `{}` definition changed \
                     (class/inputs/dependencies differ from baseline)",
                        obligation.name
                    ));
                }
                Some(_) => {}
            }
        }
        for obligation in &baseline.obligations {
            if !current_manifest
                .obligations
                .iter()
                .any(|o| o.name == obligation.name)
            {
                definition_drift.push(format!(
                    "obligation `{}` removed (in baseline, not in this run)",
                    obligation.name
                ));
            }
        }
        selection = Some(baseline.select(&extracted.inputs)?);
    }

    // Advanced manifest: this run's graph with fresh
    // verdicts recorded. Written to the artifact
    // directory always, and over the baseline only
    // under `update_baseline` with a ready bundle and
    // trace — a blocked run never re-baselines.
    let mut advanced = current_manifest;
    for obligation in &extracted.obligations {
        let status = bundle
            .obligations
            .iter()
            .find(|o| o.name == obligation.name)
            .map(|o| o.status.name())
            .unwrap_or("unknown");
        advanced.record_verdict(&obligation.name, status)?;
    }
    // Self-check: the advanced manifest carry-forwards
    // against its own inputs, exactly. A selection bug
    // here would make every later baseline diff lie.
    let self_selection = advanced.select(&extracted.inputs)?;
    if !self_selection.all_carry_forward() {
        return Err(format!(
            "dogfood signoff: advanced manifest does not \
             carry forward against its own inputs: {}",
            self_selection.render()
        ));
    }

    let mut failures = Vec::new();
    if !bundle.signoff_ready() {
        failures.push(format!("signoff bundle blocked: {}", bundle.summary()));
    }
    if !trace.signoff_ready() {
        failures.push(format!(
            "requirement trace not signoff-ready: {}",
            trace.summary()
        ));
    }
    let bundle_trace_ready = failures.is_empty();
    if options.update_baseline {
        if !bundle_trace_ready {
            failures.push(
                "baseline not updated: bundle/trace not ready \
                 (a blocked run never re-baselines)"
                    .to_string(),
            );
        }
    } else if !baseline_existed {
        failures.push(format!(
            "no baseline manifest at `{}` (regenerate with \
             --update-baseline after a ready run)",
            options.baseline.display()
        ));
    } else {
        if let Some(sel) = &selection {
            for affected in &sel.affected {
                failures.push(format!(
                    "impact: obligation `{}` stale against baseline \
                     ({}); re-discharge is fresh in this run, but the \
                     baseline must be regenerated with \
                     --update-baseline in the same change",
                    affected.name,
                    affected.reasons.join("; ")
                ));
            }
        }
        for drift in &definition_drift {
            failures.push(format!("impact: {drift}"));
        }
    }
    let ready = failures.is_empty();
    let baseline_updated = options.update_baseline && bundle_trace_ready;
    if baseline_updated {
        if let Some(parent) = options.baseline.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    format!(
                        "dogfood signoff: creating baseline directory `{}`: {e}",
                        parent.display()
                    )
                })?;
            }
        }
        advanced.export_json_to(&options.baseline)?;
    }

    // Artifacts on every completed run, ready or not:
    // a red CI run still uploads what it discharged.
    std::fs::create_dir_all(&options.out_dir).map_err(|e| {
        format!(
            "dogfood signoff: creating artifact directory `{}`: {e}",
            options.out_dir.display()
        )
    })?;
    let write = |name: &str, text: &str| -> Result<(), String> {
        let path = options.out_dir.join(name);
        std::fs::write(&path, text)
            .map_err(|e| format!("dogfood signoff: writing `{}`: {e}", path.display()))
    };
    write("signoff.json", &bundle.to_json())?;
    write("signoff.txt", &bundle.render())?;
    write("requirement-trace.json", &trace.to_json())?;
    write("requirement-trace.txt", &trace.render())?;
    let selection_text = match &selection {
        Some(sel) => {
            let mut text = sel.render();
            for drift in &definition_drift {
                text.push_str(&format!("definition drift: {drift}\n"));
            }
            text
        }
        None => "no baseline manifest; no selection computed\n".to_string(),
    };
    write("impact-selection.txt", &selection_text)?;
    write("manifest.json", &advanced.to_json())?;

    Ok(DogfoodReport {
        bundle,
        trace,
        selection,
        definition_drift,
        baseline_existed,
        baseline_updated,
        ready,
        failures,
    })
}

fn sorted(values: &[String]) -> Vec<&str> {
    let mut out: Vec<&str> = values.iter().map(|v| v.as_str()).collect();
    out.sort_unstable();
    out
}
