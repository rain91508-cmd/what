//! Proof certificates: independently checkable evidence for
//! an SMT discharge, instead of trusting the pair of engines
//! that produced the verdict.
//!
//! A certificate (`ratchet.proof-cert/1` JSON) binds, by
//! SHA-256, the exact SMT-LIB query text, the counted
//! verdict, every engine leg (kind, program, argv, version,
//! verdict, proof-cache provenance), and the evidence each
//! leg carries:
//!
//! - SAT: the model. Checked by concrete replay against
//!   the query's assertions ([`check_certificate`] with the
//!   [`Query`]); a model that does not satisfy every assert
//!   is a named failure, never a verdict.
//! - UNSAT: the engine's proof text, captured at discharge
//!   (cvc5 Alethe, z3 native). The in-tree Alethe checker
//!   verifies the propositional/equality fragment step by
//!   step: assumptions must be query asserts (consumed
//!   once each), resolution is chain-checked pivot by
//!   pivot, reordering/contraction are set-checked,
//!   `symm`/`not_symm`/`trans`/`refl` are shape-checked,
//!   and the boolean tautology rules (`and_pos`, `or_pos`,
//!   `equiv_pos1`, ...) are brute-force checked over the
//!   clause's atoms. The final step must derive the empty
//!   clause (or the single `false` literal). Anchored subproofs are scope-checked: inner
//!   assumptions must be discharged by the matching
//!   `subproof` step, whose conclusion is the negated
//!   assumptions plus the inner clause. `trust`/
//!   `undefined`/unknown theory steps -- the pinned cvc5
//!   emits `undefined` steps for theory lemmas -- are
//!   checked independently: the step's premises must
//!   entail its conclusion. Bool/BV steps are decided by
//!   bit-blasting the entailment to CNF and running an
//!   in-tree CDCL SAT solver; Int (linear arithmetic and
//!   nonlinear polynomials by relaxation/enumeration),
//!   array (select/store/const, extensionality), datatype
//!   (constructors/selectors/testers, injectivity,
//!   acyclicity), floating-point (classification,
//!   comparison, equality, abs/neg/min/max, and exact
//!   arithmetic/conversion circuits over bit patterns),
//!   equality/uninterpreted-function, and
//!   quantified steps (instantiation plus skolem
//!   witnesses) are decided by the ground theory checker
//!   in `cert_theory` (lazy SMT over the same CDCL core,
//!   congruence closure, an exact rational simplex with
//!   integer branching, and FP bit-pattern circuits).
//!   UNSAT checks the step; a genuine counterexample
//!   fails it by name. A step outside those fragments
//!   (nonlinear Int, FP arithmetic/conversions,
//!   Real/String arithmetic, recursive definitions) or over
//!   the encoding/conflict caps makes the leg
//!   **unchecked, named by rule and count** -- an
//!   abstracted step is never folded into Checked, and a
//!   merely abstract counterexample never fails it. Z3
//!   native proofs have no in-tree checker and are
//!   likewise recorded-unchecked, named.
//! - UNSAT, Int/Bool fragment: a Lean export of the query
//!   (theorem `False` from the asserts, `omega` / Bool
//!   case split), kernel-checked by running Lean and
//!   gating `#print axioms` to
//!   {propext, Classical.choice, Quot.sound}
//!   ([`check_certificate_with_lean`]). BV sorts refuse the
//!   Lean export by name: `bv_decide` rests on a native
//!   axiom outside that gate, so it is not a kernel
//!   certificate here.
//!
//! Status discipline mirrors the rest of the formal layer:
//! `Checked` only when an evidence route fully verifies
//! (model replay, fully-verified Alethe, or Lean kernel);
//! `Unchecked` when the verdict stands on the engine pair
//! with the unchecked reason named; `Failed` on any
//! binding/agreement/replay/step violation. Unknown
//! verdicts refuse certification by name -- a timeout is a
//! fact about a budget, not a certificate. Pair-required
//! counting is unchanged: a certificate never upgrades a
//! single definite leg under pair policy, and definite
//! disagreement is a hard failure at capture and at check.

use crate::cert_theory::{check_ground_theory_step, prop_entails, TheoryDecls};
use crate::smt::{Expr, Query, Sort, Verdict};
use crate::solver::{AgreementPolicy, EngineKind, QueryNeeds, SolverConfig};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Counted verdict a certificate carries. Definite only:
/// Unknown refuses certification by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertVerdict {
    Sat,
    Unsat,
}

impl CertVerdict {
    pub fn name(self) -> &'static str {
        match self {
            CertVerdict::Sat => "sat",
            CertVerdict::Unsat => "unsat",
        }
    }
    fn parse(s: &str) -> Result<CertVerdict, String> {
        match s {
            "sat" => Ok(CertVerdict::Sat),
            "unsat" => Ok(CertVerdict::Unsat),
            other => Err(format!(
                "proof certificate verdict `{other}` is not sat|unsat (named refusal)"
            )),
        }
    }
}

/// One engine leg of a certificate, with its evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertLeg {
    pub engine: String,
    pub program: String,
    pub args: Vec<String>,
    pub version: String,
    /// `sat` | `unsat` | `unknown`.
    pub verdict: String,
    pub cached: bool,
    pub elapsed_ms: u64,
    /// SAT model (name -> value, booleans 0/1, Int values
    /// as two's-complement u128 exactly as `Verdict::Sat`
    /// carries them). Empty on UNSAT/Unknown legs.
    pub model: BTreeMap<String, u128>,
    /// `alethe` | `z3-native` when a proof was captured.
    pub proof_format: Option<String>,
    pub proof_text: Option<String>,
    pub proof_sha256: Option<String>,
    /// Why this leg carries no (checked) proof, when so.
    pub note: String,
}

impl CertLeg {
    pub fn is_sat(&self) -> bool {
        self.verdict == "sat"
    }
    pub fn is_unsat(&self) -> bool {
        self.verdict == "unsat"
    }
    pub fn is_definite(&self) -> bool {
        self.is_sat() || self.is_unsat()
    }
}

/// A proof certificate: query + counted verdict + legs +
/// evidence, hash-bound. JSON schema `ratchet.proof-cert/1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofCertificate {
    pub name: String,
    pub query_smtlib: String,
    pub query_sha256: String,
    pub verdict: CertVerdict,
    /// `pair` | `single`, as discharged.
    pub policy: String,
    pub legs: Vec<CertLeg>,
    /// Lean export of the query (Int/Bool fragment only),
    /// attached at capture when the fragment allows.
    pub lean_text: Option<String>,
    pub lean_sha256: Option<String>,
    pub notes: Vec<String>,
}

impl ProofCertificate {
    pub fn summary(&self) -> String {
        let legs: Vec<String> = self
            .legs
            .iter()
            .map(|l| {
                let proof = match &l.proof_format {
                    Some(f) => format!(", proof {f}"),
                    None => String::new(),
                };
                format!("{}={}{proof}", l.engine, l.verdict)
            })
            .collect();
        format!(
            "certificate `{}` {} ({} policy, legs [{}], query sha256 {}…)",
            self.name,
            self.verdict.name(),
            self.policy,
            legs.join(", "),
            &self.query_sha256[..self.query_sha256.len().min(12)]
        )
    }

    /// Structural validity: hashes bind, legs are distinct
    /// engines, definite legs agree with the counted
    /// verdict, and the counted verdict is earned under
    /// the named policy. Evidence checking is
    /// [`check_certificate`]; this is the shape gate both
    /// capture and import run.
    pub fn validate_shape(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("proof certificate name is empty (named refusal)".into());
        }
        if self.query_smtlib.trim().is_empty() {
            return Err(format!(
                "proof certificate `{}` carries no query text (named refusal)",
                self.name
            ));
        }
        if sha256_hex(self.query_smtlib.as_bytes()) != self.query_sha256 {
            return Err(format!(
                "proof certificate `{}` query hash mismatch: text does not match recorded sha256 (tampered or corrupt; named failure)",
                self.name
            ));
        }
        if self.policy != "pair" && self.policy != "single" {
            return Err(format!(
                "proof certificate `{}` policy `{}` is not pair|single (named refusal)",
                self.name, self.policy
            ));
        }
        if self.legs.is_empty() {
            return Err(format!(
                "proof certificate `{}` has no engine legs (named refusal)",
                self.name
            ));
        }
        let mut engines = BTreeSet::new();
        let mut agreeing = 0usize;
        for leg in &self.legs {
            if !engines.insert(leg.engine.clone()) {
                return Err(format!(
                    "proof certificate `{}` lists engine {} twice: one engine cannot satisfy pair-required by agreeing with itself (named refusal)",
                    self.name, leg.engine
                ));
            }
            match leg.verdict.as_str() {
                "sat" | "unsat" => {
                    if leg.verdict != self.verdict.name() {
                        return Err(format!(
                            "proof certificate `{}` leg {}={} disagrees with counted verdict {} (definite disagreement is a hard failure)",
                            self.name,
                            leg.engine,
                            leg.verdict,
                            self.verdict.name()
                        ));
                    }
                    agreeing += 1;
                }
                "unknown" => {}
                other => {
                    return Err(format!(
                        "proof certificate `{}` leg {} verdict `{other}` is not sat|unsat|unknown (named refusal)",
                        self.name, leg.engine
                    ))
                }
            }
            if let (Some(text), Some(hash)) = (&leg.proof_text, &leg.proof_sha256) {
                if sha256_hex(text.as_bytes()) != *hash {
                    return Err(format!(
                        "proof certificate `{}` leg {} proof hash mismatch (tampered or corrupt; named failure)",
                        self.name, leg.engine
                    ));
                }
            }
            if leg.proof_text.is_some() != leg.proof_sha256.is_some()
                || leg.proof_text.is_some() != leg.proof_format.is_some()
            {
                return Err(format!(
                    "proof certificate `{}` leg {} proof format/text/hash are not all present or all absent (named refusal)",
                    self.name, leg.engine
                ));
            }
            if leg.is_sat() && self.verdict == CertVerdict::Unsat {
                return Err(format!(
                    "proof certificate `{}` leg {} is sat under an unsat certificate (hard failure)",
                    self.name, leg.engine
                ));
            }
        }
        let needed = if self.policy == "pair" { 2 } else { 1 };
        if agreeing < needed {
            return Err(format!(
                "proof certificate `{}` counted verdict {} rests on {agreeing} definite leg(s) under {} policy, needs {needed} (a single leg never counts under pair-required; named refusal)",
                self.name,
                self.verdict.name(),
                self.policy
            ));
        }
        if let (Some(text), Some(hash)) = (&self.lean_text, &self.lean_sha256) {
            if sha256_hex(text.as_bytes()) != *hash {
                return Err(format!(
                    "proof certificate `{}` Lean export hash mismatch (tampered or corrupt; named failure)",
                    self.name
                ));
            }
        }
        if self.lean_text.is_some() != self.lean_sha256.is_some() {
            return Err(format!(
                "proof certificate `{}` Lean text/hash are not both present or both absent (named refusal)",
                self.name
            ));
        }
        Ok(())
    }
}

/// Outcome of independently checking a certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertCheckStatus {
    /// An evidence route fully verified.
    Checked,
    /// Verdict stands on the engine pair; the unchecked
    /// reason is named, never folded into Checked.
    Unchecked,
    /// Binding, agreement, replay, or proof-step violation.
    Failed,
}

impl CertCheckStatus {
    pub fn name(self) -> &'static str {
        match self {
            CertCheckStatus::Checked => "checked",
            CertCheckStatus::Unchecked => "unchecked",
            CertCheckStatus::Failed => "failed",
        }
    }
}

/// Independent-check report for one certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertCheckReport {
    pub status: CertCheckStatus,
    pub verdict: CertVerdict,
    pub policy: String,
    /// Legs whose evidence fully verified.
    pub checked_legs: Vec<String>,
    pub unchecked_reasons: Vec<String>,
    pub failures: Vec<String>,
    /// Alethe rule census over every captured Alethe proof.
    pub rule_census: BTreeMap<String, usize>,
    /// `trust`/`undefined` steps that were NOT
    /// independently checked (outside the Bool/BV theory
    /// fragment or over a cap), across captured proofs.
    pub trust_steps: usize,
    /// Theory steps (`trust`/`undefined`/unknown rule)
    /// independently checked by bit-blasting the
    /// premises-entail-conclusion obligation to CNF and
    /// deciding it with the in-tree CDCL solver.
    pub bv_theory_steps: usize,
    /// Theory steps independently checked by the ground
    /// theory checker (Int/array/datatype/FP/equality/
    /// quantified entailment; see `cert_theory`).
    pub theory_steps: usize,
    /// Total Alethe steps examined.
    pub steps: usize,
    pub model_replayed: bool,
    pub lean_checked: bool,
    pub lean_axioms: Vec<String>,
}

impl CertCheckReport {
    pub fn checked(&self) -> bool {
        self.status == CertCheckStatus::Checked
    }
    pub fn summary(&self) -> String {
        let mut parts = vec![format!(
            "{} {} ({} policy)",
            self.status.name(),
            self.verdict.name(),
            self.policy
        )];
        if !self.checked_legs.is_empty() {
            parts.push(format!("checked legs [{}]", self.checked_legs.join(", ")));
        }
        if self.model_replayed {
            parts.push("model replayed".into());
        }
        if self.lean_checked {
            parts.push(format!(
                "lean kernel, axioms [{}]",
                self.lean_axioms.join(", ")
            ));
        }
        if self.steps > 0 {
            parts.push(format!(
                "alethe {} steps, {} trust/undefined unchecked, {} bv-theory checked, {} ground-theory checked",
                self.steps, self.trust_steps, self.bv_theory_steps, self.theory_steps
            ));
        }
        for r in &self.unchecked_reasons {
            parts.push(format!("unchecked: {r}"));
        }
        for f in &self.failures {
            parts.push(format!("failed: {f}"));
        }
        parts.join("; ")
    }
}

/// Discharge `query` under `cfg` and capture a certificate:
/// pair-required counting unchanged, proof text captured
/// per UNSAT leg where the engine produces one, Lean
/// export attached for the Int/Bool fragment. A discharge
/// with no counted definite verdict refuses by name.
pub fn certify_query(
    cfg: &SolverConfig,
    name: &str,
    query: &Query,
) -> Result<ProofCertificate, String> {
    let text = query.to_smtlib();
    let mut cert = certify_text(cfg, name, &text, QueryNeeds::of_query(query))?;
    if cert.verdict == CertVerdict::Unsat {
        match lean_export_query(name, query) {
            Ok(lean) => {
                cert.lean_sha256 = Some(sha256_hex(lean.as_bytes()));
                cert.lean_text = Some(lean);
            }
            Err(reason) => cert.notes.push(format!("no Lean export: {reason}")),
        }
    }
    cert.validate_shape()?;
    Ok(cert)
}

/// [`certify_query`] over pre-emitted SMT-LIB text. No
/// [`Query`] rides along, so a SAT model cannot be
/// replay-checked from the certificate alone and no Lean
/// export is generated; both are named at check time.
pub fn certify_smtlib(
    cfg: &SolverConfig,
    name: &str,
    text: &str,
    needs: QueryNeeds,
) -> Result<ProofCertificate, String> {
    certify_text(cfg, name, text, needs)
}

fn certify_text(
    cfg: &SolverConfig,
    name: &str,
    text: &str,
    needs: QueryNeeds,
) -> Result<ProofCertificate, String> {
    if name.trim().is_empty() {
        return Err("proof certificate name is empty (named refusal)".into());
    }
    let results = cfg.check_smtlib(text, needs)?;
    let verdict = counted_verdict(cfg, &results).ok_or_else(|| {
        let legs: Vec<String> = results
            .iter()
            .map(|r| format!("{}={:?}", r.solver, r.verdict))
            .collect();
        format!(
            "certificate `{name}` refused: no counted definite verdict under {} policy (legs [{}]); Unknown is a fact about a budget, not a certificate (named refusal)",
            cfg.policy.name(),
            legs.join(", ")
        )
    })?;
    let mut legs = Vec::new();
    for (engine, result) in cfg.engines.iter().zip(results.iter()) {
        let (verdict_name, model) = match &result.verdict {
            Verdict::Sat(m) => ("sat", m.clone()),
            Verdict::Unsat => ("unsat", BTreeMap::new()),
            Verdict::Unknown(_) => ("unknown", BTreeMap::new()),
        };
        let mut leg = CertLeg {
            engine: engine.kind.name().to_string(),
            program: engine.program.clone(),
            args: engine.args.clone(),
            version: engine_version(&engine.program).unwrap_or_default(),
            verdict: verdict_name.to_string(),
            cached: result.cached,
            elapsed_ms: result.elapsed.as_millis() as u64,
            model,
            proof_format: None,
            proof_text: None,
            proof_sha256: None,
            note: String::new(),
        };
        if verdict == CertVerdict::Unsat && leg.is_unsat() {
            capture_proof(
                cfg,
                engine.kind,
                &engine.program,
                &engine.args,
                text,
                &mut leg,
            )?;
        }
        legs.push(leg);
    }
    let cert = ProofCertificate {
        name: name.to_string(),
        query_sha256: sha256_hex(text.as_bytes()),
        query_smtlib: text.to_string(),
        verdict,
        policy: cfg.policy.name().to_string(),
        legs,
        lean_text: None,
        lean_sha256: None,
        notes: Vec::new(),
    };
    cert.validate_shape()?;
    Ok(cert)
}

fn counted_verdict(
    cfg: &SolverConfig,
    results: &[crate::smt::SolverResult],
) -> Option<CertVerdict> {
    match cfg.policy {
        AgreementPolicy::PairRequired => SolverConfig::agreed_verdict(results).map(|sat| {
            if sat {
                CertVerdict::Sat
            } else {
                CertVerdict::Unsat
            }
        }),
        AgreementPolicy::SingleEngine => results.first().and_then(|r| {
            if r.is_sat() {
                Some(CertVerdict::Sat)
            } else if r.is_unsat() {
                Some(CertVerdict::Unsat)
            } else {
                None
            }
        }),
    }
}

/// Capture one UNSAT leg's proof text by re-discharging
/// with proof production. Capture failure is a named note
/// on the leg (the verdict already counted); a capture
/// that disagrees with the counted verdict is a hard
/// failure, exactly like discharge disagreement.
fn capture_proof(
    cfg: &SolverConfig,
    kind: EngineKind,
    program: &str,
    args: &[String],
    text: &str,
    leg: &mut CertLeg,
) -> Result<(), String> {
    let (format, mut argv, input) = match kind {
        EngineKind::Cvc5 => {
            let mut argv = args.to_vec();
            argv.push("--produce-proofs".into());
            argv.push("--proof-format-mode=alethe".into());
            ("alethe", argv, proof_query_text(text))
        }
        EngineKind::Z3 => (
            "z3-native",
            args.to_vec(),
            format!(
                "(set-option :produce-proofs true)\n{}",
                proof_query_text(text)
            ),
        ),
        other => {
            leg.note = format!(
                "{} produces no proof text this layer captures (named boundary; verdict rests on the engine pair)",
                other.name()
            );
            return Ok(());
        }
    };
    let _ = &mut argv;
    match run_solver(program, &argv, &input, cfg.timeout) {
        Ok(stdout) => {
            let mut lines = stdout.lines();
            match lines.next().map(str::trim) {
                Some("unsat") => {
                    let proof: String = lines.collect::<Vec<_>>().join("\n");
                    let proof = proof.trim().to_string();
                    if proof.is_empty() {
                        leg.note = format!(
                            "{} proof capture returned no proof text (named boundary)",
                            kind.name()
                        );
                    } else {
                        leg.proof_sha256 = Some(sha256_hex(proof.as_bytes()));
                        leg.proof_text = Some(proof);
                        leg.proof_format = Some(format.to_string());
                    }
                    Ok(())
                }
                Some(other) => Err(format!(
                    "proof capture disagreement: {} counted unsat but proof discharge answered `{other}` (definite disagreement is a hard failure)",
                    kind.name()
                )),
                None => {
                    leg.note = format!(
                        "{} proof capture returned no verdict (named boundary)",
                        kind.name()
                    );
                    Ok(())
                }
            }
        }
        Err(reason) => {
            leg.note = format!(
                "{} proof capture failed: {reason} (named boundary; verdict rests on the engine pair)",
                kind.name()
            );
            Ok(())
        }
    }
}

/// Query text with `(get-model)` replaced by `(get-proof)`.
fn proof_query_text(text: &str) -> String {
    let mut out = text.trim_end().to_string();
    if let Some(stripped) = out.strip_suffix("(get-model)") {
        out = stripped.trim_end().to_string();
    }
    out.push_str("\n(get-proof)\n");
    out
}

fn run_solver(
    program: &str,
    args: &[String],
    input: &str,
    timeout: Duration,
) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {program}: {e}"))?;
    child
        .stdin
        .as_mut()
        .expect("stdin piped")
        .write_all(input.as_bytes())
        .map_err(|e| format!("write stdin: {e}"))?;
    drop(child.stdin.take());
    // Drain stdout/stderr concurrently: a proof larger
    // than the pipe buffer (nonlinear/FP-arithmetic
    // proofs routinely are) would otherwise deadlock
    // against the wait loop and report a false timeout.
    let mut out_pipe = child.stdout.take().expect("stdout piped");
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let mut err_pipe = child.stderr.take().expect("stderr piped");
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout.max(Duration::from_secs(1));
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("timeout after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(format!("wait: {e}")),
        }
    }
    let out_bytes = out_thread.join().unwrap_or_default();
    let err_bytes = err_thread.join().unwrap_or_default();
    let stdout = String::from_utf8_lossy(&out_bytes).to_string();
    if stdout.trim().is_empty() {
        let stderr = String::from_utf8_lossy(&err_bytes);
        let first = stderr.lines().next().unwrap_or("no output");
        return Err(format!("{program} produced no verdict: {first}"));
    }
    Ok(stdout)
}

fn engine_version(program: &str) -> Option<String> {
    let out = Command::new(program).arg("--version").output().ok()?;
    let mut s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        s = String::from_utf8_lossy(&out.stderr).trim().to_string();
    }
    if s.is_empty() {
        None
    } else {
        Some(s.lines().next().unwrap_or_default().to_string())
    }
}

/// Independently check a certificate. `query` enables SAT
/// model replay (and must be the query the certificate
/// binds, by exact SMT-LIB text). Lean evidence is not run
/// here; see [`check_certificate_with_lean`].
pub fn check_certificate(cert: &ProofCertificate, query: Option<&Query>) -> CertCheckReport {
    check_inner(cert, query, None)
}

/// [`check_certificate`] plus Lean kernel checking of the
/// attached export when present. `lean_program` defaults
/// to `lean` on PATH (or `$RATCHET_FORMAL_LEAN`); an
/// absent Lean is a named unchecked reason, never a pass.
pub fn check_certificate_with_lean(
    cert: &ProofCertificate,
    query: Option<&Query>,
    lean_program: Option<&str>,
) -> CertCheckReport {
    let program = lean_program
        .map(str::to_string)
        .or_else(|| std::env::var("RATCHET_FORMAL_LEAN").ok())
        .unwrap_or_else(|| "lean".to_string());
    check_inner(cert, query, Some(&program))
}

fn check_inner(
    cert: &ProofCertificate,
    query: Option<&Query>,
    lean_program: Option<&str>,
) -> CertCheckReport {
    let mut report = CertCheckReport {
        status: CertCheckStatus::Unchecked,
        verdict: cert.verdict,
        policy: cert.policy.clone(),
        checked_legs: Vec::new(),
        unchecked_reasons: Vec::new(),
        failures: Vec::new(),
        rule_census: BTreeMap::new(),
        trust_steps: 0,
        bv_theory_steps: 0,
        theory_steps: 0,
        steps: 0,
        model_replayed: false,
        lean_checked: false,
        lean_axioms: Vec::new(),
    };
    if let Err(e) = cert.validate_shape() {
        report.failures.push(e);
        report.status = CertCheckStatus::Failed;
        return report;
    }
    if let Some(q) = query {
        if q.to_smtlib() != cert.query_smtlib {
            report.failures.push(format!(
                "certificate `{}` binds a different query text than the one supplied for replay (named failure)",
                cert.name
            ));
            report.status = CertCheckStatus::Failed;
            return report;
        }
    }
    match cert.verdict {
        CertVerdict::Sat => check_sat(cert, query, &mut report),
        CertVerdict::Unsat => check_unsat(cert, &mut report),
    }
    if let (Some(lean_text), Some(program)) = (&cert.lean_text, lean_program) {
        match check_lean_text(lean_text, program) {
            Ok(axioms) => {
                report.lean_checked = true;
                report.lean_axioms = axioms;
            }
            Err(reason) => {
                if reason.starts_with("lean absent") {
                    report.unchecked_reasons.push(reason);
                } else {
                    report.failures.push(reason);
                }
            }
        }
    } else if cert.lean_text.is_some() && report.checked_legs.is_empty() && !report.model_replayed {
        report.unchecked_reasons.push(
            "Lean export attached but not kernel-checked in this call (use check_certificate_with_lean; named boundary)"
                .into(),
        );
    }
    report.status = if !report.failures.is_empty() {
        CertCheckStatus::Failed
    } else if !report.checked_legs.is_empty() || report.model_replayed || report.lean_checked {
        CertCheckStatus::Checked
    } else {
        CertCheckStatus::Unchecked
    };
    report
}

fn check_sat(cert: &ProofCertificate, query: Option<&Query>, report: &mut CertCheckReport) {
    let Some(query) = query else {
        report.unchecked_reasons.push(
            "SAT model not replayed: no Query supplied to check against (certificate alone binds the model to the query hash; named boundary)"
                .into(),
        );
        return;
    };
    // Expand spec applications so concrete evaluation sees
    // the definition bodies; recursive/quantified/datatype
    // asserts refuse replay by name, never approximate.
    let defs: BTreeMap<String, crate::smt::FunDef> = query
        .defs
        .iter()
        .map(|d| (d.name.clone(), d.clone()))
        .collect();
    for leg in cert.legs.iter().filter(|l| l.is_sat()) {
        match replay_model(query, &defs, &leg.model) {
            Ok(()) => {
                report.model_replayed = true;
                report.checked_legs.push(leg.engine.clone());
            }
            Err(reason) => {
                if reason.starts_with("replay refused") {
                    report
                        .unchecked_reasons
                        .push(format!("{}: {reason}", leg.engine));
                } else {
                    report
                        .failures
                        .push(format!("{} model replay: {reason}", leg.engine));
                }
            }
        }
    }
    if report.checked_legs.is_empty()
        && report.failures.is_empty()
        && report.unchecked_reasons.is_empty()
    {
        report
            .unchecked_reasons
            .push("no SAT leg carries a model to replay (named boundary)".into());
    }
}

fn replay_model(
    query: &Query,
    defs: &BTreeMap<String, crate::smt::FunDef>,
    model: &BTreeMap<String, u128>,
) -> Result<(), String> {
    if !query.datatypes.is_empty() {
        return Err(
            "replay refused: datatype query has no scalar model replay (named refusal)".into(),
        );
    }
    for (i, assert) in query.asserts.iter().enumerate() {
        if assert.has_quantifier() || assert.has_data_app() {
            return Err(format!(
                "replay refused: assert {i} is quantified/datatype, not concretely evaluable (named refusal)"
            ));
        }
        let expanded =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| assert.expand_apps(defs)))
                .map_err(|_| {
                    format!(
                "replay refused: assert {i} spec expansion refused (recursive spec; named refusal)"
            )
                })?;
        let mut vars = BTreeMap::new();
        expanded.free_vars(&mut vars);
        for name in vars.keys() {
            if !model.contains_key(name) {
                return Err(format!(
                    "model has no value for variable `{name}` needed by assert {i} (named failure)"
                ));
            }
        }
        let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| expanded.eval(model)))
            .map_err(|_| format!("assert {i} evaluation refused (named failure)"))?;
        if value == 0 {
            return Err(format!(
                "assert {i} evaluates false under the model (named failure)"
            ));
        }
    }
    Ok(())
}

fn check_unsat(cert: &ProofCertificate, report: &mut CertCheckReport) {
    let asserts = query_asserts(&cert.query_smtlib);
    let decls = query_decls(&cert.query_smtlib);
    let theory_decls = TheoryDecls::from_query_text(&cert.query_smtlib);
    let mut any_proof = false;
    for leg in cert.legs.iter().filter(|l| l.is_unsat()) {
        match (&leg.proof_format, &leg.proof_text) {
            (Some(format), Some(text)) if format == "alethe" => {
                any_proof = true;
                match check_alethe(text, &asserts, &decls, &theory_decls, report) {
                    Ok(()) => report.checked_legs.push(leg.engine.clone()),
                    Err(AletheOutcome::Unchecked(reason)) => {
                        report
                            .unchecked_reasons
                            .push(format!("{}: {reason}", leg.engine));
                    }
                    Err(AletheOutcome::Failed(reason)) => {
                        report
                            .failures
                            .push(format!("{} alethe proof: {reason}", leg.engine));
                    }
                }
            }
            (Some(format), Some(_)) => {
                any_proof = true;
                report.unchecked_reasons.push(format!(
                    "{}: {format} proof recorded, no in-tree checker for this format (named boundary)",
                    leg.engine
                ));
            }
            _ => {
                let note = if leg.note.is_empty() {
                    "no proof text captured".to_string()
                } else {
                    leg.note.clone()
                };
                report
                    .unchecked_reasons
                    .push(format!("{}: {note}", leg.engine));
            }
        }
    }
    if !any_proof && cert.lean_text.is_none() {
        report.unchecked_reasons.push(
            "no leg carries proof evidence and no Lean export is attached; verdict rests on the engine pair (named boundary)"
                .into(),
        );
    }
}

// ---------- Alethe checker (propositional/equality fragment) ----------

enum AletheOutcome {
    Unchecked(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Sexpr {
    Atom(String),
    List(Vec<Sexpr>),
}

impl Sexpr {
    pub(crate) fn print(&self) -> String {
        match self {
            Sexpr::Atom(a) => a.clone(),
            Sexpr::List(items) => {
                let inner: Vec<String> = items.iter().map(|i| i.print()).collect();
                format!("({})", inner.join(" "))
            }
        }
    }
    pub(crate) fn head(&self) -> Option<&str> {
        match self {
            Sexpr::List(items) => match items.first() {
                Some(Sexpr::Atom(a)) => Some(a),
                _ => None,
            },
            Sexpr::Atom(_) => None,
        }
    }
    pub(crate) fn is_atom(&self, s: &str) -> bool {
        matches!(self, Sexpr::Atom(a) if a == s)
    }
    pub(crate) fn items(&self) -> &[Sexpr] {
        match self {
            Sexpr::List(items) => items,
            Sexpr::Atom(_) => &[],
        }
    }
    pub(crate) fn atom(&self) -> Option<&str> {
        match self {
            Sexpr::Atom(a) => Some(a),
            Sexpr::List(_) => None,
        }
    }
}

pub(crate) fn parse_sexprs(text: &str) -> Result<Vec<Sexpr>, String> {
    let mut toks: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            ';' => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '(' | ')' => {
                if !cur.is_empty() {
                    toks.push(std::mem::take(&mut cur));
                }
                toks.push(ch.to_string());
            }
            '|' => {
                cur.push(ch);
                for c in chars.by_ref() {
                    cur.push(c);
                    if c == '|' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    toks.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        toks.push(cur);
    }
    fn parse_one(toks: &[String], pos: &mut usize) -> Result<Sexpr, String> {
        let tok = toks
            .get(*pos)
            .ok_or_else(|| "unexpected end of s-expression".to_string())?;
        *pos += 1;
        if tok == "(" {
            let mut items = Vec::new();
            loop {
                match toks.get(*pos).map(String::as_str) {
                    Some(")") => {
                        *pos += 1;
                        return Ok(Sexpr::List(items));
                    }
                    Some(_) => items.push(parse_one(toks, pos)?),
                    None => return Err("unbalanced '(' in s-expression".into()),
                }
            }
        } else if tok == ")" {
            Err("unbalanced ')' in s-expression".into())
        } else {
            Ok(Sexpr::Atom(tok.clone()))
        }
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < toks.len() {
        out.push(parse_one(&toks, &mut pos)?);
    }
    Ok(out)
}

/// Normalize for assume/assert matching: expand `let`,
/// spell `(_ bvN W)` as `#b...` (cvc5's proof spelling),
/// drop redundant `not (not x)`.
/// Node count of `e` after let expansion, saturating
/// at `cap + 1`. cvc5 FP proofs let-bind a bit-blast
/// DAG whose tree expansion is exponential; expanding
/// it would exhaust memory, so callers cap-check first
/// and report the step unchecked by name instead.
pub(crate) fn expanded_size_capped(e: &Sexpr, cap: usize) -> usize {
    fn go(e: &Sexpr, env: &BTreeMap<String, usize>, cap: usize) -> usize {
        match e {
            Sexpr::Atom(a) => env.get(a).copied().unwrap_or(1),
            Sexpr::List(items) => {
                if e.head() == Some("let") && items.len() == 3 {
                    if let Sexpr::List(bindings) = &items[1] {
                        let mut env = env.clone();
                        for binding in bindings {
                            if let Sexpr::List(pair) = binding {
                                if pair.len() == 2 {
                                    if let Sexpr::Atom(name) = &pair[0] {
                                        let size = go(&pair[1], &env, cap);
                                        env.insert(name.clone(), size);
                                    }
                                }
                            }
                        }
                        return go(&items[2], &env, cap);
                    }
                }
                let mut total = 1usize;
                for item in items {
                    total = total.saturating_add(go(item, env, cap));
                    if total > cap {
                        return cap + 1;
                    }
                }
                total
            }
        }
    }
    go(e, &BTreeMap::new(), cap)
}

pub(crate) const MAX_EXPANDED_NODES: usize = 100_000;

pub(crate) fn normalize(e: &Sexpr) -> Sexpr {
    match e {
        Sexpr::Atom(a) => {
            // Canonical BV literal spelling: cvc5 proofs
            // spell `#x01` as `#b00000001` (via
            // `(_ bv1 8)`), so hex literals canonicalize
            // to binary for clause matching.
            if let Some(hex) = a.strip_prefix("#x") {
                if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    if let Ok(value) = u128::from_str_radix(hex, 16) {
                        let width = hex.len() * 4;
                        return Sexpr::Atom(format!("#b{value:0width$b}"));
                    }
                }
            }
            Sexpr::Atom(a.clone())
        }
        Sexpr::List(items) => {
            if e.head() == Some("let") && items.len() == 3 {
                if let Sexpr::List(bindings) = &items[1] {
                    let mut body = items[2].clone();
                    for binding in bindings {
                        if let Sexpr::List(pair) = binding {
                            if pair.len() == 2 {
                                if let Sexpr::Atom(name) = &pair[0] {
                                    body = subst_atom(&body, name, &pair[1]);
                                }
                            }
                        }
                    }
                    return normalize(&body);
                }
            }
            if e.head() == Some("_") && items.len() == 3 {
                if let (Sexpr::Atom(bv), Sexpr::Atom(w)) = (&items[1], &items[2]) {
                    if let (Some(n), Ok(width)) = (bv.strip_prefix("bv"), w.parse::<usize>()) {
                        if let Ok(value) = n.parse::<u128>() {
                            return Sexpr::Atom(format!("#b{value:0width$b}"));
                        }
                    }
                }
            }
            // FP special constants canonicalize to the
            // `(fp #bs #be #bf)` spelling cvc5 proofs use,
            // so assume/assert matching sees one form.
            if e.head() == Some("_") && items.len() == 4 {
                if let (Sexpr::Atom(name), Sexpr::Atom(eb), Sexpr::Atom(sb)) =
                    (&items[1], &items[2], &items[3])
                {
                    if let (Ok(eb), Ok(sb)) = (eb.parse::<usize>(), sb.parse::<usize>()) {
                        let sign = if name.starts_with('-') { 1 } else { 0 };
                        let exp = match name.as_str() {
                            "+zero" | "-zero" => Some(0usize),
                            "+oo" | "-oo" if eb < usize::BITS as usize => Some((1usize << eb) - 1),
                            _ => None,
                        };
                        if let Some(exp) = exp {
                            if sb >= 1 {
                                return Sexpr::List(vec![
                                    Sexpr::Atom("fp".into()),
                                    Sexpr::Atom(format!("#b{sign}")),
                                    Sexpr::Atom(format!("#b{exp:0eb$b}")),
                                    Sexpr::Atom(format!("#b{:0width$b}", 0, width = sb - 1)),
                                ]);
                            }
                        }
                    }
                }
            }
            let items: Vec<Sexpr> = items.iter().map(|e| normalize(&e)).collect();
            if items.len() == 2 && items[0].is_atom("not") {
                if let Sexpr::List(inner) = &items[1] {
                    if inner.len() == 2 && inner[0].is_atom("not") {
                        return inner[1].clone();
                    }
                }
            }
            Sexpr::List(items)
        }
    }
}

pub(crate) fn subst_atom(e: &Sexpr, name: &str, value: &Sexpr) -> Sexpr {
    match e {
        Sexpr::Atom(a) if a == name => value.clone(),
        Sexpr::Atom(_) => e.clone(),
        Sexpr::List(items) => {
            // Do not substitute under a shadowing let binder
            // of the same name in the body.
            if e.head() == Some("let") && items.len() == 3 {
                if let Sexpr::List(bindings) = &items[1] {
                    let shadowed = bindings.iter().any(|b| {
                        matches!(b, Sexpr::List(pair) if pair.len() == 2 && pair[0].is_atom(name))
                    });
                    if shadowed {
                        return e.clone();
                    }
                }
            }
            Sexpr::List(items.iter().map(|i| subst_atom(i, name, value)).collect())
        }
    }
}

/// Assert bodies of a query text, normalized, as a multiset
/// (printed form -> remaining count).
fn query_asserts(text: &str) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    if let Ok(forms) = parse_sexprs(text) {
        for form in &forms {
            if form.head() == Some("assert") {
                if let Sexpr::List(items) = form {
                    if items.len() == 2 {
                        *out.entry(normalize(&items[1]).print()).or_insert(0) += 1;
                    }
                }
            }
        }
    }
    out
}

fn complement(lit: &Sexpr) -> Sexpr {
    match lit {
        Sexpr::List(items) if items.len() == 2 && items[0].is_atom("not") => items[1].clone(),
        other => Sexpr::List(vec![Sexpr::Atom("not".into()), other.clone()]),
    }
}

fn clause_set(lits: &[Sexpr]) -> BTreeSet<String> {
    lits.iter().map(|l| l.print()).collect()
}

/// Chain resolution: fold premises left to right, each
/// step resolving on exactly one pivot (backtracking over
/// pivot choice, bounded). Returns true iff some chain
/// derives exactly `conclusion` as a set.
fn resolution_derives(premises: &[Vec<Sexpr>], conclusion: &[Sexpr]) -> bool {
    fn fold(
        current: Vec<Sexpr>,
        rest: &[Vec<Sexpr>],
        conclusion: &BTreeSet<String>,
        budget: &mut usize,
    ) -> bool {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        if rest.is_empty() {
            return clause_set(&current) == *conclusion;
        }
        let next = &rest[0];
        // Candidate pivots: literal in current whose
        // complement is in next, or vice versa.
        let mut tried: BTreeSet<String> = BTreeSet::new();
        for lit in &current {
            let comp = complement(lit);
            if next.contains(&comp) && tried.insert(lit.print()) {
                let mut resolvent: Vec<Sexpr> =
                    current.iter().filter(|l| *l != lit).cloned().collect();
                for l in next {
                    if *l != comp && !resolvent.contains(l) {
                        resolvent.push(l.clone());
                    }
                }
                if fold(resolvent, &rest[1..], conclusion, budget) {
                    return true;
                }
            }
        }
        false
    }
    if premises.is_empty() {
        return false;
    }
    // Alethe resolution drops `false` literals
    // implicitly: a false literal never satisfies a
    // clause, so it is inert in every premise and in
    // the conclusion -- unless a `(not false)` literal
    // is present, in which case `false` is a real
    // resolution pivot and must be kept.
    fn derives(premises: &[Vec<Sexpr>], conclusion: &[Sexpr]) -> bool {
        let has_not_false = premises
            .iter()
            .chain(std::iter::once(&conclusion.to_vec()))
            .flatten()
            .any(|l| complement(l).is_atom("false") && !l.is_atom("true"));
        let strip_false = |clause: &[Sexpr]| -> Vec<Sexpr> {
            if has_not_false {
                return clause.to_vec();
            }
            clause
                .iter()
                .filter(|l| !l.is_atom("false"))
                .cloned()
                .collect()
        };
        let premises: Vec<Vec<Sexpr>> = premises.iter().map(|c| strip_false(c)).collect();
        let conclusion = strip_false(conclusion);
        let conclusion_set = clause_set(&conclusion);
        let mut budget = 4096usize;
        fold(
            premises[0].clone(),
            &premises[1..],
            &conclusion_set,
            &mut budget,
        )
    }
    if derives(premises, conclusion) {
        return true;
    }
    // A top-level `(or ...)` literal in a clause is a
    // flattened disjunction: `(cl (or A B))` is the
    // clause A \/ B, and cvc5 sometimes resolves on A
    // or B inside it (e.g. against `(cl (or A B) (not
    // A))`). Expanding or-literals in premises and
    // conclusion preserves each clause's meaning, so a
    // chain derivation of the expanded conclusion is a
    // derivation of the original. Tried second: other
    // steps resolve on the `(or ...)` literal itself.
    fn expand_or(clause: &[Sexpr]) -> Vec<Sexpr> {
        let mut out = Vec::new();
        for lit in clause {
            match lit {
                Sexpr::List(items) if items.len() > 1 && items[0].is_atom("or") => {
                    out.extend(expand_or(&items[1..]));
                }
                _ => out.push(lit.clone()),
            }
        }
        out
    }
    let expanded: Vec<Vec<Sexpr>> = premises.iter().map(|c| expand_or(c)).collect();
    derives(&expanded, &expand_or(conclusion))
}

/// Propositional tautology check over the clause's atoms
/// (non-boolean subterms are atoms; `=` between boolean
/// formulas is iff). Atom cap keeps brute force bounded;
/// over-cap is unchecked, never assumed.
fn clause_is_tautology(lits: &[Sexpr]) -> Result<bool, String> {
    fn is_bool_formula(e: &Sexpr, standalone: &BTreeSet<String>) -> bool {
        // A subterm that also stands alone as (part of) a
        // literal is a Bool atom whatever its head -- BV
        // comparisons (`bvult`, ...) are the common case
        // in equiv_pos2 clauses over theory atoms.
        if standalone.contains(&e.print()) {
            return true;
        }
        match e {
            Sexpr::Atom(a) => a == "true" || a == "false",
            Sexpr::List(_) => matches!(
                e.head(),
                Some(
                    "and"
                        | "or"
                        | "not"
                        | "=>"
                        | "ite"
                        | "="
                        | "distinct"
                        | "bvult"
                        | "bvule"
                        | "bvugt"
                        | "bvuge"
                        | "bvslt"
                        | "bvsle"
                        | "bvsgt"
                        | "bvsge"
                )
            ),
        }
    }
    fn collect_atoms(e: &Sexpr, standalone: &BTreeSet<String>, atoms: &mut BTreeSet<String>) {
        match e {
            Sexpr::Atom(a) => {
                if a != "true" && a != "false" {
                    atoms.insert(e.print());
                }
            }
            Sexpr::List(items) => match e.head() {
                Some("and" | "or") => {
                    for i in &items[1..] {
                        collect_atoms(i, standalone, atoms);
                    }
                }
                Some("not") if items.len() == 2 => collect_atoms(&items[1], standalone, atoms),
                Some("=>") if items.len() == 3 => {
                    collect_atoms(&items[1], standalone, atoms);
                    collect_atoms(&items[2], standalone, atoms);
                }
                Some("ite") if items.len() == 4 => {
                    for i in &items[1..] {
                        collect_atoms(i, standalone, atoms);
                    }
                }
                Some("=")
                    if items.len() == 3
                        && is_bool_formula(&items[1], standalone)
                        && is_bool_formula(&items[2], standalone) =>
                {
                    collect_atoms(&items[1], standalone, atoms);
                    collect_atoms(&items[2], standalone, atoms);
                }
                _ => {
                    atoms.insert(e.print());
                }
            },
        }
    }
    fn eval(e: &Sexpr, standalone: &BTreeSet<String>, env: &BTreeMap<String, bool>) -> bool {
        match e {
            Sexpr::Atom(a) => match a.as_str() {
                "true" => true,
                "false" => false,
                _ => env.get(&e.print()).copied().unwrap_or(false),
            },
            Sexpr::List(items) => match e.head() {
                Some("and") => items[1..].iter().all(|i| eval(i, standalone, env)),
                Some("or") => items[1..].iter().any(|i| eval(i, standalone, env)),
                Some("not") if items.len() == 2 => !eval(&items[1], standalone, env),
                Some("=>") if items.len() == 3 => {
                    !eval(&items[1], standalone, env) || eval(&items[2], standalone, env)
                }
                Some("ite") if items.len() == 4 => {
                    if eval(&items[1], standalone, env) {
                        eval(&items[2], standalone, env)
                    } else {
                        eval(&items[3], standalone, env)
                    }
                }
                Some("=")
                    if items.len() == 3
                        && is_bool_formula(&items[1], standalone)
                        && is_bool_formula(&items[2], standalone) =>
                {
                    eval(&items[1], standalone, env) == eval(&items[2], standalone, env)
                }
                _ => env.get(&e.print()).copied().unwrap_or(false),
            },
        }
    }
    let standalone: BTreeSet<String> = lits
        .iter()
        .flat_map(|l| {
            let mut v = vec![l.print()];
            if let Sexpr::List(items) = l {
                if items.len() == 2 && items[0].is_atom("not") {
                    v.push(items[1].print());
                }
            }
            v
        })
        .collect();
    let mut atoms = BTreeSet::new();
    for lit in lits {
        collect_atoms(lit, &standalone, &mut atoms);
    }
    if atoms.len() > 20 {
        return Err(format!(
            "clause has {} atoms, over the 20-atom tautology-check cap (named boundary)",
            atoms.len()
        ));
    }
    let atoms: Vec<String> = atoms.into_iter().collect();
    for mask in 0..(1usize << atoms.len()) {
        let env: BTreeMap<String, bool> = atoms
            .iter()
            .enumerate()
            .map(|(i, a)| (a.clone(), (mask >> i) & 1 == 1))
            .collect();
        if !lits.iter().any(|l| eval(l, &standalone, &env)) {
            return Ok(false);
        }
    }
    Ok(true)
}

const TAUTOLOGY_RULES: &[&str] = &[
    "and_pos",
    "and_neg",
    "or_pos",
    "or_neg",
    "equiv_pos1",
    "equiv_pos2",
    "equiv_neg1",
    "equiv_neg2",
    "not_pos",
    "not_neg",
    "implies_pos",
    "implies_neg",
    "ite_pos1",
    "ite_pos2",
    "ite_neg1",
    "ite_neg2",
    "equiv1",
    "equiv2",
    "equiv_simplify",
    "implies_simplify",
    "implies",
    "not_and",
    "not_or",
    "not_not",
    "not_implies",
    "true",
    "false",
];

/// One anchored subproof scope: assumptions introduced
/// after `(anchor :step ID)` must be discharged by the
/// matching `subproof` step, whose conclusion is the
/// negated assumptions plus the inner proof's last
/// clause (`false` when the inner clause is empty).
struct ProofScope {
    step_id: String,
    assumes: Vec<(String, Sexpr)>,
    inner_last: Option<Vec<Sexpr>>,
    /// An inner step/assume exceeded the let-expansion
    /// cap: the subproof conclusion is unchecked, and
    /// steps depending on it inherit the taint.
    tainted: bool,
}

fn check_alethe(
    text: &str,
    asserts: &BTreeMap<String, usize>,
    decls: &BTreeMap<String, DeclSort>,
    theory_decls: &TheoryDecls,
    report: &mut CertCheckReport,
) -> Result<(), AletheOutcome> {
    // Proof-local declarations (skolems) extend the
    // query declarations for theory-step checking; the
    // SAT conflict budget is shared across the proof.
    let mut decls = decls.clone();
    let mut theory_decls = theory_decls.clone();
    let mut conflict_budget = 2_000_000usize;
    let forms =
        parse_sexprs(text).map_err(|e| AletheOutcome::Failed(format!("unparseable proof: {e}")))?;
    if forms.is_empty() {
        return Err(AletheOutcome::Unchecked(
            "empty Alethe proof text (named boundary)".into(),
        ));
    }
    let mut remaining_asserts = asserts.clone();
    // step id -> (clause literals, scope path). A premise
    // is usable only from its own scope or a descendant:
    // inner subproof steps do not leak outward.
    let mut clauses: BTreeMap<String, (Vec<Sexpr>, Vec<String>, bool)> = BTreeMap::new();
    let mut unchecked: Vec<String> = Vec::new();
    let mut scopes: Vec<ProofScope> = Vec::new();
    let mut last_clause: Option<Vec<Sexpr>> = None;
    let scope_path = |scopes: &[ProofScope]| -> Vec<String> {
        scopes.iter().map(|s| s.step_id.clone()).collect()
    };
    for form in &forms {
        let Sexpr::List(items) = form else {
            return Err(AletheOutcome::Failed(format!(
                "proof form `{}` is not a list",
                form.print()
            )));
        };
        match form.head() {
            Some("anchor") => {
                // (anchor :step ID [:args (...)]): opens a
                // subproof scope. Binder args (quantifier
                // proofs) declare scope-local variables;
                // the discharge shape is still verified,
                // but the binder semantics are a named
                // boundary unless the args are plain
                // (name sort) pairs we can declare.
                let mut step_id: Option<String> = None;
                let mut i = 1;
                while i < items.len() {
                    match items[i].atom() {
                        Some(":step") => {
                            step_id = items.get(i + 1).and_then(|e| e.atom()).map(str::to_string);
                            i += 2;
                        }
                        Some(":args") => {
                            if let Some(args) = items.get(i + 1) {
                                for arg in args.items() {
                                    let pair = arg.items();
                                    if pair.len() == 2 {
                                        if let Some(name) = pair[0].atom() {
                                            theory_decls.add_var(name, pair[1].clone());
                                        }
                                    } else {
                                        unchecked.push(format!(
                                            "anchor binder `{}` is outside the checked Alethe fragment (named boundary)",
                                            arg.print()
                                        ));
                                    }
                                }
                            }
                            i += 2;
                        }
                        _ => i += 1,
                    }
                }
                let Some(step_id) = step_id else {
                    return Err(AletheOutcome::Failed(format!(
                        "anchor `{}` names no :step (named failure)",
                        form.print()
                    )));
                };
                if scopes.len() >= 64 {
                    return Err(AletheOutcome::Failed(
                        "proof subproof nesting exceeds 64 scopes (named failure)".into(),
                    ));
                }
                scopes.push(ProofScope {
                    step_id,
                    assumes: Vec::new(),
                    inner_last: None,
                    tainted: false,
                });
            }
            Some("assume") => {
                if items.len() != 3 {
                    return Err(AletheOutcome::Failed(format!(
                        "malformed assume `{}`",
                        form.print()
                    )));
                }
                let Sexpr::Atom(id) = &items[1] else {
                    return Err(AletheOutcome::Failed("assume id is not an atom".into()));
                };
                let over_cap =
                    expanded_size_capped(&items[2], MAX_EXPANDED_NODES) > MAX_EXPANDED_NODES;
                if over_cap {
                    unchecked.push(format!(
                        "assume {id} exceeds the {MAX_EXPANDED_NODES}-node let-expansion cap (named boundary)"
                    ));
                }
                let body = if over_cap {
                    items[2].clone()
                } else {
                    normalize(&items[2])
                };
                if over_cap {
                    // Tainted: stored unexpanded, downstream
                    // steps inherit unchecked status.
                } else if scopes.is_empty() {
                    // Top-level assumptions must be query
                    // asserts, consumed once each.
                    let key = body.print();
                    match remaining_asserts.get_mut(&key) {
                        Some(n) if *n > 0 => *n -= 1,
                        _ => {
                            return Err(AletheOutcome::Failed(format!(
                                "assume {id} `{key}` is not a query assert (or is assumed more times than asserted; named failure)"
                            )));
                        }
                    }
                } else if let Some(scope) = scopes.last_mut() {
                    scope.assumes.push((id.clone(), body.clone()));
                }
                let path = scope_path(&scopes);
                if clauses
                    .insert(id.clone(), (vec![body], path, over_cap))
                    .is_some()
                {
                    return Err(AletheOutcome::Failed(format!(
                        "duplicate proof step id {id}"
                    )));
                }
                let clause = clauses.get(id).map(|(c, _, _)| c.clone());
                if let Some(scope) = scopes.last_mut() {
                    scope.inner_last = clause;
                    scope.tainted |= over_cap;
                } else {
                    last_clause = clause;
                }
            }
            Some("step") => {
                report.steps += 1;
                if items.len() < 3 {
                    return Err(AletheOutcome::Failed(format!(
                        "malformed step `{}`",
                        form.print()
                    )));
                }
                let Sexpr::Atom(id) = &items[1] else {
                    return Err(AletheOutcome::Failed("step id is not an atom".into()));
                };
                let over_cap =
                    expanded_size_capped(&items[2], MAX_EXPANDED_NODES) > MAX_EXPANDED_NODES;
                let mut conclusion: Vec<Sexpr> = if over_cap {
                    unchecked.push(format!(
                        "step {id} exceeds the {MAX_EXPANDED_NODES}-node let-expansion cap (named boundary)"
                    ));
                    // Extract clause literals without
                    // expanding the let DAG.
                    let mut form = &items[2];
                    loop {
                        match form {
                            Sexpr::List(l) if form.head() == Some("let") && l.len() == 3 => {
                                form = &l[2];
                            }
                            _ => break,
                        }
                    }
                    match form {
                        Sexpr::List(l) if l.first().map(|i| i.is_atom("cl")) == Some(true) => {
                            l[1..].to_vec()
                        }
                        _ => vec![items[2].clone()],
                    }
                } else {
                    let clause_form = normalize(&items[2]);
                    let Sexpr::List(clause_items) = &clause_form else {
                        return Err(AletheOutcome::Failed(format!(
                            "step {id} conclusion is not a clause"
                        )));
                    };
                    if clause_items.first().map(|i| i.is_atom("cl")) != Some(true) {
                        return Err(AletheOutcome::Failed(format!(
                            "step {id} conclusion `{}` does not start with cl",
                            clause_form.print()
                        )));
                    }
                    clause_items[1..].to_vec()
                };
                let mut tainted = over_cap;
                let mut rule = String::new();
                let mut premises: Vec<String> = Vec::new();
                let mut discharge: Vec<String> = Vec::new();
                let mut i = 3;
                while i < items.len() {
                    match &items[i] {
                        Sexpr::Atom(a) if a == ":rule" => {
                            if let Some(Sexpr::Atom(r)) = items.get(i + 1) {
                                rule = r.clone();
                            }
                            i += 2;
                        }
                        Sexpr::Atom(a) if a == ":premises" => {
                            if let Some(Sexpr::List(ps)) = items.get(i + 1) {
                                for p in ps {
                                    if let Sexpr::Atom(name) = p {
                                        premises.push(name.clone());
                                    }
                                }
                            }
                            i += 2;
                        }
                        Sexpr::Atom(a) if a == ":discharge" => {
                            if let Some(Sexpr::List(ps)) = items.get(i + 1) {
                                for p in ps {
                                    if let Sexpr::Atom(name) = p {
                                        discharge.push(name.clone());
                                    }
                                }
                            }
                            i += 2;
                        }
                        Sexpr::Atom(a) if a == ":args" => {
                            i += 2;
                        }
                        _ => i += 1,
                    }
                }
                if rule.is_empty() {
                    return Err(AletheOutcome::Failed(format!("step {id} names no rule")));
                }
                *report.rule_census.entry(rule.clone()).or_insert(0) += 1;
                if rule == "subproof" {
                    // Close the innermost scope: it must be
                    // this step's anchor, discharge exactly
                    // its assumptions, and conclude the
                    // negated assumptions plus the inner
                    // last clause (false when empty).
                    let Some(scope) = scopes.pop() else {
                        return Err(AletheOutcome::Failed(format!(
                            "step {id} is a subproof with no open anchor scope (named failure)"
                        )));
                    };
                    if scope.step_id != *id {
                        return Err(AletheOutcome::Failed(format!(
                            "step {id} subproof closes anchor {} (named failure)",
                            scope.step_id
                        )));
                    }
                    let assumed: BTreeSet<&str> =
                        scope.assumes.iter().map(|(a, _)| a.as_str()).collect();
                    let discharged: BTreeSet<&str> = discharge.iter().map(String::as_str).collect();
                    if assumed != discharged {
                        return Err(AletheOutcome::Failed(format!(
                            "step {id} subproof discharges {discharge:?} but its scope assumed {:?} (named failure)",
                            scope.assumes.iter().map(|(a, _)| a).collect::<Vec<_>>()
                        )));
                    }
                    tainted |= scope.tainted;
                    let mut expected: Vec<Sexpr> = scope
                        .assumes
                        .iter()
                        .map(|(_, body)| normalize(&complement(body)))
                        .collect();
                    match &scope.inner_last {
                        Some(inner) if !inner.is_empty() => expected.extend(inner.iter().cloned()),
                        _ => expected.push(Sexpr::Atom("false".into())),
                    }
                    if !tainted && clause_set(&expected) != clause_set(&conclusion) {
                        return Err(AletheOutcome::Failed(format!(
                            "step {id} subproof conclusion `{}` is not the negated discharged assumptions plus the inner clause (named failure)",
                            clause_set(&conclusion)
                                .into_iter()
                                .collect::<Vec<_>>()
                                .join(" ")
                        )));
                    }
                } else {
                    let path = scope_path(&scopes);
                    let mut premise_clauses: Vec<Vec<Sexpr>> = Vec::new();
                    for p in &premises {
                        match clauses.get(p) {
                            Some((c, premise_path, premise_tainted))
                                if path.starts_with(premise_path.as_slice()) =>
                            {
                                tainted |= *premise_tainted;
                                premise_clauses.push(c.clone())
                            }
                            Some(_) => {
                                return Err(AletheOutcome::Failed(format!(
                                    "step {id} premise {p} belongs to a closed or sibling subproof scope (named failure)"
                                )));
                            }
                            None => {
                                return Err(AletheOutcome::Failed(format!(
                                    "step {id} premise {p} is unknown or forward-referenced (named failure)"
                                )));
                            }
                        }
                    }
                    // cvc5 prints `la_generic` antecedent
                    // literals unnegated: the clause as
                    // printed, `(< y 4) (<= y 3)`, is not
                    // valid, while the clause downstream
                    // resolution consumes,
                    // `(not (< y 4)) (<= y 3)`, is. Try the
                    // printed clause first; if it does not
                    // hold, try the antecedent-negated
                    // reading and store that clause. Either
                    // stored clause is independently
                    // entailed, so this cannot manufacture
                    // a lemma.
                    let mut la_reinterpreted = false;
                    if tainted && !over_cap {
                        unchecked.push(format!(
                            "step {id} depends on a step over the let-expansion cap (named boundary)"
                        ));
                        la_reinterpreted = true;
                    }
                    if rule == "la_generic" && conclusion.len() >= 2 && !tainted {
                        let printed_holds = check_ground_theory_step(
                            &theory_decls,
                            &premise_clauses,
                            &conclusion,
                            &mut conflict_budget,
                        ) == Ok(true);
                        if !printed_holds {
                            let mut reinterpreted: Vec<Sexpr> = conclusion[..conclusion.len() - 1]
                                .iter()
                                .map(|l| normalize(&complement(l)))
                                .collect();
                            reinterpreted.push(conclusion.last().unwrap().clone());
                            if check_ground_theory_step(
                                &theory_decls,
                                &premise_clauses,
                                &reinterpreted,
                                &mut conflict_budget,
                            ) == Ok(true)
                            {
                                conclusion = reinterpreted;
                                report.theory_steps += 1;
                                la_reinterpreted = true;
                            }
                        }
                    }
                    if !la_reinterpreted {
                        check_alethe_step(
                            id,
                            &rule,
                            &conclusion,
                            &premise_clauses,
                            &decls,
                            &theory_decls,
                            &mut conflict_budget,
                            report,
                            &mut unchecked,
                        )?;
                    }
                }
                let path = scope_path(&scopes);
                if clauses
                    .insert(id.clone(), (conclusion.clone(), path, tainted))
                    .is_some()
                {
                    return Err(AletheOutcome::Failed(format!(
                        "duplicate proof step id {id}"
                    )));
                }
                if let Some(scope) = scopes.last_mut() {
                    scope.inner_last = Some(conclusion);
                    scope.tainted |= tainted;
                } else {
                    last_clause = Some(conclusion);
                }
            }
            Some("declare-const") | Some("declare-fun") => {
                for (name, sort) in query_decls(&form.print()) {
                    decls.entry(name).or_insert(sort);
                }
                theory_decls.add_form(form);
            }
            Some(other) => {
                unchecked.push(format!(
                    "proof form `{other}` is outside the checked Alethe fragment (named boundary)"
                ));
            }
            None => {
                return Err(AletheOutcome::Failed(format!(
                    "proof form `{}` has no head",
                    form.print()
                )));
            }
        }
    }
    if let Some(scope) = scopes.last() {
        return Err(AletheOutcome::Failed(format!(
            "proof ends inside anchor scope {} with no subproof discharge (named failure)",
            scope.step_id
        )));
    }
    match last_clause {
        // The empty clause, or the single `false`
        // literal cvc5 derives as its final theory step.
        Some(clause) if clause.is_empty() || (clause.len() == 1 && clause[0].is_atom("false")) => {}
        Some(clause) => {
            return Err(AletheOutcome::Failed(format!(
                "proof does not derive the empty clause (last clause has {} literal(s); named failure)",
                clause.len()
            )));
        }
        None => {
            return Err(AletheOutcome::Failed(
                "proof has no steps (named failure)".into(),
            ));
        }
    }
    if unchecked.is_empty() {
        Ok(())
    } else {
        // Dedupe, keep first-seen order.
        let mut seen = BTreeSet::new();
        unchecked.retain(|r| seen.insert(r.clone()));
        Err(AletheOutcome::Unchecked(unchecked.join("; ")))
    }
}

fn check_alethe_step(
    id: &str,
    rule: &str,
    conclusion: &[Sexpr],
    premises: &[Vec<Sexpr>],
    decls: &BTreeMap<String, DeclSort>,
    theory_decls: &TheoryDecls,
    conflict_budget: &mut usize,
    report: &mut CertCheckReport,
    unchecked: &mut Vec<String>,
) -> Result<(), AletheOutcome> {
    let failed = |msg: String| AletheOutcome::Failed(format!("step {id} rule {rule}: {msg}"));
    match rule {
        "resolution" => {
            if premises.is_empty() {
                return Err(failed("resolution with no premises".into()));
            }
            if !resolution_derives(premises, conclusion) {
                return Err(failed(format!(
                    "conclusion `{}` is not a chain resolvent of its premises (named failure)",
                    clause_set(conclusion)
                        .into_iter()
                        .collect::<Vec<_>>()
                        .join(" ")
                )));
            }
            Ok(())
        }
        "reordering" | "contraction" => {
            if premises.len() != 1 {
                return Err(failed(format!(
                    "expected one premise, got {}",
                    premises.len()
                )));
            }
            if clause_set(&premises[0]) != clause_set(conclusion) {
                return Err(failed(
                    "conclusion is not the premise clause as a set (named failure)".into(),
                ));
            }
            Ok(())
        }
        "symm" | "not_symm" => {
            if premises.len() != 1 || premises[0].len() != 1 || conclusion.len() != 1 {
                return Err(failed(
                    "expected one premise literal and one conclusion literal".into(),
                ));
            }
            let flip = |e: &Sexpr| -> Option<Sexpr> {
                let Sexpr::List(items) = e else { return None };
                if items.len() == 3 && items[0].is_atom("=") {
                    Some(Sexpr::List(vec![
                        items[0].clone(),
                        items[2].clone(),
                        items[1].clone(),
                    ]))
                } else {
                    None
                }
            };
            let (premise, concl) = if rule == "symm" {
                (premises[0][0].clone(), conclusion[0].clone())
            } else {
                (complement(&premises[0][0]), complement(&conclusion[0]))
            };
            match flip(&premise) {
                Some(flipped) if flipped == concl => Ok(()),
                _ => Err(failed(format!(
                    "conclusion `{}` is not the symmetric flip of premise `{}` (named failure)",
                    conclusion[0].print(),
                    premises[0][0].print()
                ))),
            }
        }
        "trans" => {
            if premises.len() != 2 || conclusion.len() != 1 {
                return Err(failed(
                    "expected two premises and one conclusion literal".into(),
                ));
            }
            let eq_parts = |e: &Sexpr| -> Option<(Sexpr, Sexpr)> {
                let Sexpr::List(items) = e else { return None };
                if items.len() == 3 && items[0].is_atom("=") {
                    Some((items[1].clone(), items[2].clone()))
                } else {
                    None
                }
            };
            let ok = (|| {
                let (a, b) = eq_parts(premises[0].first()?)?;
                let (b2, c) = eq_parts(premises[1].first()?)?;
                let (a2, c2) = eq_parts(&conclusion[0])?;
                Some(b == b2 && a == a2 && c == c2)
            })()
            .unwrap_or(false);
            if ok {
                Ok(())
            } else {
                Err(failed(
                    "conclusion is not the transitivity of its premises (named failure)".into(),
                ))
            }
        }
        "refl" | "eq_reflexive" => {
            if conclusion.len() != 1 {
                return Err(failed("expected one conclusion literal".into()));
            }
            let ok = matches!(&conclusion[0], Sexpr::List(items)
                if items.len() == 3 && items[0].is_atom("=") && items[1] == items[2]);
            if ok {
                Ok(())
            } else {
                Err(failed(
                    "conclusion is not a reflexive equality (named failure)".into(),
                ))
            }
        }
        other if TAUTOLOGY_RULES.contains(&other) => match clause_is_tautology(conclusion) {
            Ok(true) => Ok(()),
            // Some tautology-named rules carry premises
            // (equiv1/equiv2 over an equality premise):
            // propositional entailment from the premises
            // is the same check, generalized.
            _ if prop_entails(premises, conclusion, conflict_budget) == Some(true) => Ok(()),
            Ok(false) => Err(failed(
                "conclusion clause is not a propositional tautology (named failure)".into(),
            )),
            Err(reason) => {
                unchecked.push(format!("step {id} rule {rule}: {reason}"));
                Ok(())
            }
        },
        other => {
            // `trust`/`undefined` and every other rule
            // name (cong, la_generic, lia_generic,
            // implies, not_and, equiv1, ...): the step
            // counts only if its premises independently
            // entail its conclusion -- propositionally,
            // over Bool/BV by bit-blasting, or over the
            // ground Int/array/datatype/FP/equality
            // fragment. The rule name itself is never
            // trusted.
            check_theory_step(
                id,
                other,
                conclusion,
                premises,
                decls,
                theory_decls,
                conflict_budget,
                report,
                unchecked,
            )
        }
    }
}

/// One theory step: checked iff the premise clauses
/// entail the conclusion clause, decided propositionally,
/// by Bool/BV bit-blasting, or by the ground theory
/// checker. A genuine counterexample fails the step by
/// name; outside every fragment or over a cap is
/// unchecked, named.
#[allow(clippy::too_many_arguments)]
fn check_theory_step(
    id: &str,
    rule: &str,
    conclusion: &[Sexpr],
    premises: &[Vec<Sexpr>],
    decls: &BTreeMap<String, DeclSort>,
    theory_decls: &TheoryDecls,
    conflict_budget: &mut usize,
    report: &mut CertCheckReport,
    unchecked: &mut Vec<String>,
) -> Result<(), AletheOutcome> {
    if prop_entails(premises, conclusion, conflict_budget) == Some(true) {
        return Ok(());
    }
    let bv_reason = match check_bv_theory_step(decls, premises, conclusion, conflict_budget) {
        Ok(true) => {
            report.bv_theory_steps += 1;
            return Ok(());
        }
        Ok(false) => {
            return Err(AletheOutcome::Failed(format!(
                "step {id} rule {rule}: BV theory step does not hold -- premise clauses do not entail the conclusion clause (counterexample assignment exists; named failure)"
            )));
        }
        Err(reason) => reason,
    };
    match check_ground_theory_step(theory_decls, premises, conclusion, conflict_budget) {
        Ok(true) => {
            report.theory_steps += 1;
            Ok(())
        }
        Ok(false) => Err(AletheOutcome::Failed(format!(
            "step {id} rule {rule}: theory step does not hold -- premise clauses do not entail the conclusion clause (counterexample exists; named failure)"
        ))),
        Err(reason) => {
            if rule == "trust" || rule == "undefined" {
                report.trust_steps += 1;
            }
            unchecked.push(format!(
                "step {id} rule `{rule}` is not independently checked: {reason} (BV route: {bv_reason})"
            ));
            Ok(())
        }
    }
}

// ---------- BV theory step checking (bit-blast + CDCL) ----------
//
// The pinned cvc5 emits `undefined` steps for BV theory
// lemmas: the step's premises are earlier clauses and its
// conclusion is the theory fact. Such a step is checked
// here independently of the solver: bit-blast the
// entailment (premise clauses true, conclusion clause
// false) over the Bool/BV fragment and decide it with an
// in-tree CDCL SAT solver. UNSAT = the step is a valid
// theory lemma; SAT = a counterexample assignment exists
// and the step fails by name; anything outside the
// fragment (Int, quantifiers, datatypes, uninterpreted
// applications, width mismatch) or over the encoding /
// conflict caps is unchecked, named -- never assumed.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeclSort {
    Bool,
    Bv(usize),
    /// Declared, but outside the BV theory fragment
    /// (Int, datatype, function with parameters, ...).
    Other,
}

/// Nullary declarations of a query text, for BV theory
/// step checking. A name neither the query nor the proof
/// declares is outside the fragment: its sort is unknown,
/// so the step is unchecked by name rather than guessed.
fn query_decls(text: &str) -> BTreeMap<String, DeclSort> {
    fn sort_of(e: &Sexpr) -> DeclSort {
        match e {
            Sexpr::Atom(a) if a == "Bool" => DeclSort::Bool,
            Sexpr::List(items)
                if items.len() == 3 && items[0].is_atom("_") && items[1].is_atom("BitVec") =>
            {
                match &items[2] {
                    Sexpr::Atom(w) => w
                        .parse::<usize>()
                        .map(DeclSort::Bv)
                        .unwrap_or(DeclSort::Other),
                    _ => DeclSort::Other,
                }
            }
            _ => DeclSort::Other,
        }
    }
    let mut out = BTreeMap::new();
    if let Ok(forms) = parse_sexprs(text) {
        for form in &forms {
            let Sexpr::List(items) = form else { continue };
            match form.head() {
                Some("declare-const") if items.len() == 3 => {
                    if let Sexpr::Atom(name) = &items[1] {
                        out.insert(name.clone(), sort_of(&items[2]));
                    }
                }
                Some("declare-fun") if items.len() == 4 => {
                    if let Sexpr::Atom(name) = &items[1] {
                        let nullary = matches!(&items[2], Sexpr::List(params) if params.is_empty());
                        out.insert(
                            name.clone(),
                            if nullary {
                                sort_of(&items[3])
                            } else {
                                DeclSort::Other
                            },
                        );
                    }
                }
                _ => {}
            }
        }
    }
    out
}

pub(crate) const BV_TRUE: i32 = 1;
pub(crate) const BV_FALSE: i32 = -1;
/// Encoding caps for one theory step. Over-cap is
/// unchecked by name, never a verdict.
const BV_MAX_WIDTH: usize = 512;
const BV_MAX_VARS: i32 = 400_000;
const BV_MAX_CLAUSES: usize = 1_200_000;
const BV_MAX_NODES: usize = 200_000;

pub(crate) struct Blaster<'a> {
    decls: &'a BTreeMap<String, DeclSort>,
    pub(crate) clauses: Vec<Vec<i32>>,
    pub(crate) nvars: i32,
    cache: BTreeMap<String, i32>,
    bool_vars: BTreeMap<String, i32>,
    bv_vars: BTreeMap<String, Vec<i32>>,
    nodes: usize,
    pub(crate) overflow: bool,
}

impl<'a> Blaster<'a> {
    pub(crate) fn new(decls: &'a BTreeMap<String, DeclSort>) -> Blaster<'a> {
        Blaster {
            decls,
            clauses: vec![vec![BV_TRUE]],
            nvars: 1,
            cache: BTreeMap::new(),
            bool_vars: BTreeMap::new(),
            bv_vars: BTreeMap::new(),
            nodes: 0,
            overflow: false,
        }
    }

    fn fresh(&mut self) -> i32 {
        self.nvars += 1;
        if self.nvars > BV_MAX_VARS {
            self.overflow = true;
        }
        self.nvars
    }

    pub(crate) fn clause(&mut self, lits: &[i32]) {
        if self.clauses.len() >= BV_MAX_CLAUSES {
            self.overflow = true;
            return;
        }
        // Drop false literals, dedupe; a clause containing
        // both a literal and its complement is a tautology.
        let mut out: Vec<i32> = Vec::new();
        for &l in lits {
            if l == BV_FALSE {
                continue;
            }
            if l == BV_TRUE || out.contains(&-l) {
                return;
            }
            if !out.contains(&l) {
                out.push(l);
            }
        }
        self.clauses.push(out);
    }

    pub(crate) fn gate_and(&mut self, a: i32, b: i32) -> i32 {
        if a == BV_FALSE || b == BV_FALSE || a == -b {
            return BV_FALSE;
        }
        if a == BV_TRUE {
            return b;
        }
        if b == BV_TRUE || a == b {
            return a;
        }
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        let key = format!("and {a} {b}");
        if let Some(&c) = self.cache.get(&key) {
            return c;
        }
        let c = self.fresh();
        self.clause(&[-c, a]);
        self.clause(&[-c, b]);
        self.clause(&[c, -a, -b]);
        self.cache.insert(key, c);
        c
    }

    pub(crate) fn gate_or(&mut self, a: i32, b: i32) -> i32 {
        -self.gate_and(-a, -b)
    }

    pub(crate) fn gate_xor(&mut self, a: i32, b: i32) -> i32 {
        if a == BV_FALSE {
            return b;
        }
        if b == BV_FALSE {
            return a;
        }
        if a == BV_TRUE {
            return -b;
        }
        if b == BV_TRUE {
            return -a;
        }
        if a == b {
            return BV_FALSE;
        }
        if a == -b {
            return BV_TRUE;
        }
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        let key = format!("xor {a} {b}");
        if let Some(&c) = self.cache.get(&key) {
            return c;
        }
        let c = self.fresh();
        self.clause(&[-c, a, b]);
        self.clause(&[-c, -a, -b]);
        self.clause(&[c, a, -b]);
        self.clause(&[c, -a, b]);
        self.cache.insert(key, c);
        c
    }

    pub(crate) fn gate_ite(&mut self, s: i32, a: i32, b: i32) -> i32 {
        if s == BV_TRUE {
            return a;
        }
        if s == BV_FALSE {
            return b;
        }
        if a == b {
            return a;
        }
        if a == BV_TRUE && b == BV_FALSE {
            return s;
        }
        if a == BV_FALSE && b == BV_TRUE {
            return -s;
        }
        if a == -b {
            // ite(s, a, not a) == xnor(s, a)
            return -self.gate_xor(s, a);
        }
        let key = format!("ite {s} {a} {b}");
        if let Some(&c) = self.cache.get(&key) {
            return c;
        }
        let c = self.fresh();
        self.clause(&[-c, -s, a]);
        self.clause(&[-c, s, b]);
        self.clause(&[c, -s, -a]);
        self.clause(&[c, s, -b]);
        self.cache.insert(key, c);
        c
    }

    fn bool_var(&mut self, name: &str) -> i32 {
        if let Some(&v) = self.bool_vars.get(name) {
            return v;
        }
        let v = self.fresh();
        self.bool_vars.insert(name.to_string(), v);
        v
    }

    fn bv_var(&mut self, name: &str, width: usize) -> Vec<i32> {
        if let Some(bits) = self.bv_vars.get(name) {
            return bits.clone();
        }
        let bits: Vec<i32> = (0..width).map(|_| self.fresh()).collect();
        self.bv_vars.insert(name.to_string(), bits.clone());
        bits
    }

    fn tick(&mut self) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > BV_MAX_NODES {
            return Err(format!(
                "BV theory step exceeds the {BV_MAX_NODES}-node encoding cap (named boundary)"
            ));
        }
        Ok(())
    }

    /// Sort inference for dispatch (`=` Bool vs BV, ite
    /// branches). `None` = cannot tell; the evaluator then
    /// refuses by name rather than guessing.
    fn sort_of(&self, e: &Sexpr) -> Option<DeclSort> {
        match e {
            Sexpr::Atom(a) => {
                if a == "true" || a == "false" {
                    Some(DeclSort::Bool)
                } else if let Some(hex) = a.strip_prefix("#x") {
                    Some(DeclSort::Bv(hex.len() * 4))
                } else if let Some(bin) = a.strip_prefix("#b") {
                    Some(DeclSort::Bv(bin.len()))
                } else {
                    self.decls.get(a).copied()
                }
            }
            Sexpr::List(items) => {
                if let Some((op, _)) = indexed_op(e) {
                    return match op.as_str() {
                        "extract" => {
                            let hi: usize =
                                items[0].clone().into_items()[2].atom_text()?.parse().ok()?;
                            let lo: usize =
                                items[0].clone().into_items()[3].atom_text()?.parse().ok()?;
                            Some(DeclSort::Bv(hi + 1 - lo))
                        }
                        "zero_extend" | "sign_extend" => {
                            let n: usize =
                                items[0].clone().into_items()[2].atom_text()?.parse().ok()?;
                            match self.sort_of(&items[1]) {
                                Some(DeclSort::Bv(w)) => Some(DeclSort::Bv(w + n)),
                                _ => None,
                            }
                        }
                        "repeat" => {
                            let n: usize =
                                items[0].clone().into_items()[2].atom_text()?.parse().ok()?;
                            match self.sort_of(&items[1]) {
                                Some(DeclSort::Bv(w)) => Some(DeclSort::Bv(w * n)),
                                _ => None,
                            }
                        }
                        "rotate_left" | "rotate_right" => self.sort_of(&items[1]),
                        "bitOf" => Some(DeclSort::Bool),
                        _ if op.starts_with("bv") => {
                            // (_ bvN W)
                            items[0].clone().into_items()[2]
                                .atom_text()?
                                .parse::<usize>()
                                .ok()
                                .map(DeclSort::Bv)
                        }
                        _ => None,
                    };
                }
                if e.head() == Some("_") && items.len() == 3 {
                    // (_ bvN W) literal (normalize usually
                    // respells it #b..., but do not rely on it)
                    return items[2]
                        .atom_text()?
                        .parse::<usize>()
                        .ok()
                        .map(DeclSort::Bv);
                }
                match e.head()? {
                    "not" | "and" | "or" | "xor" | "=>" | "=" | "distinct" | "bvult" | "bvule"
                    | "bvugt" | "bvuge" | "bvslt" | "bvsle" | "bvsgt" | "bvsge" => {
                        Some(DeclSort::Bool)
                    }
                    "ite" => self.sort_of(items.get(2)?),
                    "concat" => {
                        let mut total = 0usize;
                        for item in &items[1..] {
                            match self.sort_of(item) {
                                Some(DeclSort::Bv(w)) => total += w,
                                _ => return None,
                            }
                        }
                        Some(DeclSort::Bv(total))
                    }
                    "bvcomp" | "bvredand" | "bvredor" | "bvredxor" => Some(DeclSort::Bv(1)),
                    "bvnot" | "bvneg" | "bvand" | "bvor" | "bvxor" | "bvnand" | "bvnor"
                    | "bvxnor" | "bvadd" | "bvsub" | "bvmul" | "bvudiv" | "bvurem" | "bvsdiv"
                    | "bvsrem" | "bvsmod" | "bvshl" | "bvlshr" | "bvashr" => {
                        // Bv(0) = BV of unknown width (an
                        // undeclared operand): dispatch to
                        // the BV evaluator, which refuses
                        // by name, instead of guessing Bool.
                        Some(match self.sort_of(items.get(1)?) {
                            Some(DeclSort::Bv(w)) => DeclSort::Bv(w),
                            _ => DeclSort::Bv(0),
                        })
                    }
                    _ => None,
                }
            }
        }
    }

    pub(crate) fn eval_bool(&mut self, e: &Sexpr) -> Result<i32, String> {
        self.tick()?;
        match e {
            Sexpr::Atom(a) => match a.as_str() {
                "true" => Ok(BV_TRUE),
                "false" => Ok(BV_FALSE),
                _ => match self.decls.get(a) {
                    Some(DeclSort::Bool) => Ok(self.bool_var(a)),
                    None => Err(format!(
                        "`{a}` is not declared in the query or proof, so its sort is unknown (named boundary)"
                    )),
                    Some(DeclSort::Bv(w)) => Err(format!(
                        "`{a}` is BitVec {w}, not Bool, in BV theory step (named boundary)"
                    )),
                    Some(DeclSort::Other) => Err(format!(
                        "`{a}` is declared outside the Bool/BV fragment (named boundary)"
                    )),
                },
            },
            Sexpr::List(items) => {
                if let Some((op, _)) = indexed_op(e) {
                    if op == "bitOf" {
                        let idx: usize = items[0].clone().into_items()[2]
                            .atom_text()
                            .and_then(|t| t.parse().ok())
                            .ok_or("bitOf index is not a numeral (named boundary)")?;
                        let bits = self.eval_bv(&items[1])?;
                        return bits.get(idx).copied().ok_or_else(|| {
                            format!(
                                "bitOf {idx} outside width {} in BV theory step (named boundary)",
                                bits.len()
                            )
                        });
                    }
                    return Err(format!(
                        "indexed operator `{op}` is not Bool in BV theory step (named boundary)"
                    ));
                }
                let head = e.head().unwrap_or("");
                let args = &items[1..];
                let arity = |n: usize| -> Result<(), String> {
                    if args.len() == n {
                        Ok(())
                    } else {
                        Err(format!(
                            "`{head}` with {} argument(s) in BV theory step (named boundary)",
                            args.len()
                        ))
                    }
                };
                match head {
                    "not" => {
                        arity(1)?;
                        Ok(-self.eval_bool(&args[0])?)
                    }
                    "and" | "or" | "xor" => {
                        if args.is_empty() {
                            return Err(format!(
                                "`{head}` with no arguments in BV theory step (named boundary)"
                            ));
                        }
                        let mut acc = self.eval_bool(&args[0])?;
                        for arg in &args[1..] {
                            let v = self.eval_bool(arg)?;
                            acc = match head {
                                "and" => self.gate_and(acc, v),
                                "or" => self.gate_or(acc, v),
                                _ => self.gate_xor(acc, v),
                            };
                        }
                        Ok(acc)
                    }
                    "=>" => {
                        arity(2)?;
                        let a = self.eval_bool(&args[0])?;
                        let b = self.eval_bool(&args[1])?;
                        Ok(self.gate_or(-a, b))
                    }
                    "=" => {
                        arity(2)?;
                        match (self.sort_of(&args[0]), self.sort_of(&args[1])) {
                            (Some(DeclSort::Bv(_)), _) | (_, Some(DeclSort::Bv(_))) => {
                                let a = self.eval_bv(&args[0])?;
                                let b = self.eval_bv(&args[1])?;
                                self.check_widths(&a, &b, "=")?;
                                Ok(self.eq_bits(&a, &b))
                            }
                            _ => {
                                let a = self.eval_bool(&args[0])?;
                                let b = self.eval_bool(&args[1])?;
                                Ok(-self.gate_xor(a, b))
                            }
                        }
                    }
                    "distinct" => {
                        if args.len() < 2 {
                            return Err(
                                "`distinct` with fewer than two arguments in BV theory step (named boundary)"
                                    .into(),
                            );
                        }
                        let mut acc = BV_TRUE;
                        for i in 0..args.len() {
                            for j in i + 1..args.len() {
                                let eq = self.eval_bool(&Sexpr::List(vec![
                                    Sexpr::Atom("=".into()),
                                    args[i].clone(),
                                    args[j].clone(),
                                ]))?;
                                acc = self.gate_and(acc, -eq);
                            }
                        }
                        Ok(acc)
                    }
                    "ite" => {
                        arity(3)?;
                        let s = self.eval_bool(&args[0])?;
                        let a = self.eval_bool(&args[1])?;
                        let b = self.eval_bool(&args[2])?;
                        Ok(self.gate_ite(s, a, b))
                    }
                    "bvult" | "bvule" | "bvugt" | "bvuge" | "bvslt" | "bvsle" | "bvsgt"
                    | "bvsge" => {
                        arity(2)?;
                        let a = self.eval_bv(&args[0])?;
                        let b = self.eval_bv(&args[1])?;
                        self.check_widths(&a, &b, head)?;
                        let signed = head.starts_with("bvs");
                        let (a, b) = if signed {
                            (flip_sign(&a), flip_sign(&b))
                        } else {
                            (a, b)
                        };
                        Ok(match head {
                            "bvult" | "bvslt" => self.ult_bits(&a, &b),
                            "bvule" | "bvsle" => -self.ult_bits(&b, &a),
                            "bvugt" | "bvsgt" => self.ult_bits(&b, &a),
                            _ => -self.ult_bits(&a, &b),
                        })
                    }
                    other => Err(format!(
                        "operator `{other}` is outside the Bool/BV theory fragment (named boundary)"
                    )),
                }
            }
        }
    }

    fn check_widths(&self, a: &[i32], b: &[i32], op: &str) -> Result<(), String> {
        if a.len() == b.len() && !a.is_empty() && a.len() <= BV_MAX_WIDTH {
            Ok(())
        } else {
            Err(format!(
                "`{op}` operand widths {} and {} in BV theory step (named boundary)",
                a.len(),
                b.len()
            ))
        }
    }

    pub(crate) fn bits_of_bv_expr(&mut self, e: &Sexpr) -> Result<Vec<i32>, String> {
        self.eval_bv(e)
    }

    fn eval_bv(&mut self, e: &Sexpr) -> Result<Vec<i32>, String> {
        self.tick()?;
        match e {
            Sexpr::Atom(a) => {
                if let Some(bin) = a.strip_prefix("#b") {
                    if bin.is_empty() || bin.len() > BV_MAX_WIDTH {
                        return Err(format!(
                            "BV literal `{a}` width outside 1..={BV_MAX_WIDTH} (named boundary)"
                        ));
                    }
                    let mut bits = Vec::new();
                    for ch in bin.chars().rev() {
                        bits.push(match ch {
                            '0' => BV_FALSE,
                            '1' => BV_TRUE,
                            _ => {
                                return Err(format!(
                                    "BV literal `{a}` is not binary (named boundary)"
                                ))
                            }
                        });
                    }
                    return Ok(bits);
                }
                if let Some(hex) = a.strip_prefix("#x") {
                    if hex.is_empty() || hex.len() * 4 > BV_MAX_WIDTH {
                        return Err(format!(
                            "BV literal `{a}` width outside 1..={BV_MAX_WIDTH} (named boundary)"
                        ));
                    }
                    let mut bits = Vec::new();
                    for ch in hex.chars().rev() {
                        let digit = ch.to_digit(16).ok_or_else(|| {
                            format!("BV literal `{a}` is not hexadecimal (named boundary)")
                        })?;
                        for k in 0..4 {
                            bits.push(if (digit >> k) & 1 == 1 {
                                BV_TRUE
                            } else {
                                BV_FALSE
                            });
                        }
                    }
                    return Ok(bits);
                }
                match self.decls.get(a) {
                    Some(DeclSort::Bv(w)) => {
                        let w = *w;
                        if w == 0 || w > BV_MAX_WIDTH {
                            return Err(format!(
                                "`{a}` width {w} outside 1..={BV_MAX_WIDTH} (named boundary)"
                            ));
                        }
                        Ok(self.bv_var(a, w))
                    }
                    Some(DeclSort::Bool) => Err(format!(
                        "`{a}` is Bool, not BitVec, in BV theory step (named boundary)"
                    )),
                    Some(DeclSort::Other) => Err(format!(
                        "`{a}` is declared outside the Bool/BV fragment (named boundary)"
                    )),
                    None => Err(format!(
                        "`{a}` is not declared in the query, so its BV width is unknown (named boundary)"
                    )),
                }
            }
            Sexpr::List(items) => {
                if let Some((op, _)) = indexed_op(e) {
                    let idx_items = items[0].clone().into_items();
                    let num = |i: usize| -> Result<usize, String> {
                        idx_items
                            .get(i)
                            .and_then(|s| s.atom_text())
                            .and_then(|t| t.parse().ok())
                            .ok_or_else(|| {
                                format!(
                                    "indexed operator `{op}` argument is not a numeral (named boundary)"
                                )
                            })
                    };
                    if let Some(rest) = op.strip_prefix("bv") {
                        // (_ bvN W)
                        let width = num(2)?;
                        let value: u128 = rest.parse().map_err(|_| {
                            format!("BV literal `(_ {op} {width})` is malformed (named boundary)")
                        })?;
                        if width == 0 || width > BV_MAX_WIDTH {
                            return Err(format!(
                                "BV literal width {width} outside 1..={BV_MAX_WIDTH} (named boundary)"
                            ));
                        }
                        return Ok((0..width)
                            .map(|k| {
                                if k < 128 && (value >> k) & 1 == 1 {
                                    BV_TRUE
                                } else {
                                    BV_FALSE
                                }
                            })
                            .collect());
                    }
                    let x = self.eval_bv(&items[1])?;
                    return match op.as_str() {
                        "extract" => {
                            let (hi, lo) = (num(2)?, num(3)?);
                            if lo > hi || hi >= x.len() {
                                Err(format!(
                                    "extract {hi} {lo} outside width {} in BV theory step (named boundary)",
                                    x.len()
                                ))
                            } else {
                                Ok(x[lo..=hi].to_vec())
                            }
                        }
                        "zero_extend" => {
                            let n = num(2)?;
                            if x.len() + n > BV_MAX_WIDTH {
                                return Err("zero_extend over width cap (named boundary)".into());
                            }
                            let mut bits = x;
                            bits.resize(bits.len() + n, BV_FALSE);
                            Ok(bits)
                        }
                        "sign_extend" => {
                            let n = num(2)?;
                            if x.len() + n > BV_MAX_WIDTH {
                                return Err("sign_extend over width cap (named boundary)".into());
                            }
                            let sign = *x.last().unwrap_or(&BV_FALSE);
                            let mut bits = x;
                            bits.resize(bits.len() + n, sign);
                            Ok(bits)
                        }
                        "repeat" => {
                            let n = num(2)?;
                            if n == 0 || x.len() * n > BV_MAX_WIDTH {
                                return Err("repeat over width cap (named boundary)".into());
                            }
                            Ok((0..n).flat_map(|_| x.iter().copied()).collect())
                        }
                        "rotate_left" | "rotate_right" => {
                            let n = num(2)? % x.len();
                            let mut bits = x.clone();
                            if op == "rotate_left" {
                                bits.rotate_right(n);
                            } else {
                                bits.rotate_left(n);
                            }
                            Ok(bits)
                        }
                        other => Err(format!(
                            "indexed operator `{other}` is outside the Bool/BV theory fragment (named boundary)"
                        )),
                    };
                }
                let head = e.head().unwrap_or("");
                let args = &items[1..];
                if head == "_" && args.len() == 2 {
                    // (_ bvN W) literal
                    let (Some(op), Some(wtext)) = (args[0].atom_text(), args[1].atom_text()) else {
                        return Err("BV literal is malformed (named boundary)".into());
                    };
                    let width: usize = wtext.parse().map_err(|_| {
                        "BV literal width is not a numeral (named boundary)".to_string()
                    })?;
                    let value: u128 = op
                        .strip_prefix("bv")
                        .and_then(|n| n.parse().ok())
                        .ok_or_else(|| {
                            format!("BV literal `(_ {op} {width})` is malformed (named boundary)")
                        })?;
                    if width == 0 || width > BV_MAX_WIDTH {
                        return Err(format!(
                            "BV literal width {width} outside 1..={BV_MAX_WIDTH} (named boundary)"
                        ));
                    }
                    return Ok((0..width)
                        .map(|k| {
                            if k < 128 && (value >> k) & 1 == 1 {
                                BV_TRUE
                            } else {
                                BV_FALSE
                            }
                        })
                        .collect());
                }
                let arity = |n: usize| -> Result<(), String> {
                    if args.len() == n {
                        Ok(())
                    } else {
                        Err(format!(
                            "`{head}` with {} argument(s) in BV theory step (named boundary)",
                            args.len()
                        ))
                    }
                };
                match head {
                    "concat" => {
                        if args.len() < 2 {
                            return Err(
                                "`concat` with fewer than two arguments in BV theory step (named boundary)"
                                    .into(),
                            );
                        }
                        let mut parts = Vec::new();
                        for arg in args {
                            parts.push(self.eval_bv(arg)?);
                        }
                        let total: usize = parts.iter().map(|p| p.len()).sum();
                        if total > BV_MAX_WIDTH {
                            return Err("concat over width cap (named boundary)".into());
                        }
                        // First argument is most significant.
                        Ok(parts.into_iter().rev().flatten().collect())
                    }
                    "bvnot" => {
                        arity(1)?;
                        Ok(self.eval_bv(&args[0])?.iter().map(|b| -b).collect())
                    }
                    "bvneg" => {
                        arity(1)?;
                        let x = self.eval_bv(&args[0])?;
                        Ok(self.neg_bits(&x))
                    }
                    "bvand" | "bvor" | "bvxor" | "bvnand" | "bvnor" | "bvxnor" | "bvadd"
                    | "bvmul" => {
                        if args.len() < 2 {
                            return Err(format!(
                                "`{head}` with fewer than two arguments in BV theory step (named boundary)"
                            ));
                        }
                        let mut acc = self.eval_bv(&args[0])?;
                        for arg in &args[1..] {
                            let v = self.eval_bv(arg)?;
                            self.check_widths(&acc, &v, head)?;
                            acc = match head {
                                "bvand" | "bvnand" => acc
                                    .iter()
                                    .zip(&v)
                                    .map(|(&a, &b)| self.gate_and(a, b))
                                    .collect(),
                                "bvor" | "bvnor" => acc
                                    .iter()
                                    .zip(&v)
                                    .map(|(&a, &b)| self.gate_or(a, b))
                                    .collect(),
                                "bvxor" | "bvxnor" => acc
                                    .iter()
                                    .zip(&v)
                                    .map(|(&a, &b)| self.gate_xor(a, b))
                                    .collect(),
                                "bvadd" => self.add_bits(&acc, &v, BV_FALSE).0,
                                _ => self.mul_bits(&acc, &v),
                            };
                        }
                        if matches!(head, "bvnand" | "bvnor" | "bvxnor") {
                            acc = acc.iter().map(|b| -b).collect();
                        }
                        Ok(acc)
                    }
                    "bvsub" | "bvudiv" | "bvurem" | "bvsdiv" | "bvsrem" | "bvsmod" | "bvshl"
                    | "bvlshr" | "bvashr" => {
                        arity(2)?;
                        let a = self.eval_bv(&args[0])?;
                        let b = self.eval_bv(&args[1])?;
                        self.check_widths(&a, &b, head)?;
                        Ok(match head {
                            "bvsub" => self.sub_bits(&a, &b),
                            "bvudiv" => self.divmod_unsigned(&a, &b).0,
                            "bvurem" => self.divmod_unsigned(&a, &b).1,
                            "bvsdiv" => self.sdiv_bits(&a, &b),
                            "bvsrem" => self.srem_bits(&a, &b),
                            "bvsmod" => self.smod_bits(&a, &b),
                            "bvshl" => self.shift_bits(&a, &b, ShiftKind::Left),
                            "bvlshr" => self.shift_bits(&a, &b, ShiftKind::RightLogical),
                            _ => self.shift_bits(&a, &b, ShiftKind::RightArith),
                        })
                    }
                    "ite" => {
                        arity(3)?;
                        let s = self.eval_bool(&args[0])?;
                        let a = self.eval_bv(&args[1])?;
                        let b = self.eval_bv(&args[2])?;
                        self.check_widths(&a, &b, head)?;
                        Ok(a.iter()
                            .zip(&b)
                            .map(|(&x, &y)| self.gate_ite(s, x, y))
                            .collect())
                    }
                    "bvcomp" => {
                        arity(2)?;
                        let a = self.eval_bv(&args[0])?;
                        let b = self.eval_bv(&args[1])?;
                        self.check_widths(&a, &b, head)?;
                        Ok(vec![self.eq_bits(&a, &b)])
                    }
                    "bvredand" | "bvredor" | "bvredxor" => {
                        arity(1)?;
                        let x = self.eval_bv(&args[0])?;
                        let mut acc = x[0];
                        for &bit in &x[1..] {
                            acc = match head {
                                "bvredand" => self.gate_and(acc, bit),
                                "bvredor" => self.gate_or(acc, bit),
                                _ => self.gate_xor(acc, bit),
                            };
                        }
                        Ok(vec![acc])
                    }
                    other => Err(format!(
                        "operator `{other}` is outside the Bool/BV theory fragment (named boundary)"
                    )),
                }
            }
        }
    }

    pub(crate) fn eq_bits(&mut self, a: &[i32], b: &[i32]) -> i32 {
        let mut acc = BV_TRUE;
        for (&x, &y) in a.iter().zip(b) {
            if x != y {
                let ne = self.gate_xor(x, y);
                acc = self.gate_and(acc, -ne);
                if acc == BV_FALSE {
                    break;
                }
            }
        }
        acc
    }

    /// Ripple adder: sum bits and carry out.
    pub(crate) fn add_bits(&mut self, a: &[i32], b: &[i32], cin: i32) -> (Vec<i32>, i32) {
        let mut carry = cin;
        let mut sum = Vec::with_capacity(a.len());
        for (&x, &y) in a.iter().zip(b) {
            let xy = self.gate_xor(x, y);
            sum.push(self.gate_xor(xy, carry));
            let gen = self.gate_and(x, y);
            let prop = self.gate_and(xy, carry);
            carry = self.gate_or(gen, prop);
        }
        (sum, carry)
    }

    pub(crate) fn neg_bits(&mut self, a: &[i32]) -> Vec<i32> {
        let not: Vec<i32> = a.iter().map(|b| -b).collect();
        let zero = vec![BV_FALSE; a.len()];
        self.add_bits(&not, &zero, BV_TRUE).0
    }

    pub(crate) fn sub_bits(&mut self, a: &[i32], b: &[i32]) -> Vec<i32> {
        let not_b: Vec<i32> = b.iter().map(|x| -x).collect();
        self.add_bits(a, &not_b, BV_TRUE).0
    }

    /// Unsigned `a < b`: carry chain of `a + ~b + 1`
    /// without materializing sum bits.
    pub(crate) fn ult_bits(&mut self, a: &[i32], b: &[i32]) -> i32 {
        let mut carry = BV_TRUE;
        for (&x, &y) in a.iter().zip(b) {
            // majority(x, ~y, carry)
            let gen = self.gate_and(x, -y);
            let prop = self.gate_or(x, -y);
            let prop = self.gate_and(prop, carry);
            carry = self.gate_or(gen, prop);
        }
        -carry
    }

    pub(crate) fn mul_bits(&mut self, a: &[i32], b: &[i32]) -> Vec<i32> {
        let w = a.len();
        let mut acc = vec![BV_FALSE; w];
        for (i, &bit) in b.iter().enumerate() {
            if bit == BV_FALSE {
                continue;
            }
            let mut partial = vec![BV_FALSE; w];
            for (j, &abit) in a.iter().enumerate() {
                if i + j < w {
                    partial[i + j] = self.gate_and(abit, bit);
                }
            }
            acc = self.add_bits(&acc, &partial, BV_FALSE).0;
        }
        acc
    }

    /// Restoring unsigned division. SMT-LIB zero-divisor
    /// semantics fall out of the circuit: `bvudiv x 0` is
    /// all-ones and `bvurem x 0` is `x`.
    pub(crate) fn divmod_unsigned(&mut self, a: &[i32], b: &[i32]) -> (Vec<i32>, Vec<i32>) {
        let w = a.len();
        let mut rem = vec![BV_FALSE; w + 1];
        let mut quot = vec![BV_FALSE; w];
        let b_ext: Vec<i32> = b.iter().copied().chain([BV_FALSE]).collect();
        for i in (0..w).rev() {
            // rem = (rem << 1) | a[i]
            rem.rotate_right(1);
            rem[0] = a[i];
            let ge = -self.ult_bits(&rem, &b_ext);
            let diff = self.sub_bits(&rem, &b_ext);
            rem = rem
                .iter()
                .zip(&diff)
                .map(|(&r, &d)| self.gate_ite(ge, d, r))
                .collect();
            quot[i] = ge;
        }
        rem.truncate(w);
        (quot, rem)
    }

    fn abs_bits(&mut self, a: &[i32]) -> Vec<i32> {
        let sign = *a.last().unwrap_or(&BV_FALSE);
        let neg = self.neg_bits(a);
        a.iter()
            .zip(&neg)
            .map(|(&x, &y)| self.gate_ite(sign, y, x))
            .collect()
    }

    fn sdiv_bits(&mut self, a: &[i32], b: &[i32]) -> Vec<i32> {
        let abs_a = self.abs_bits(a);
        let abs_b = self.abs_bits(b);
        let (q, _) = self.divmod_unsigned(&abs_a, &abs_b);
        let differ = self.gate_xor(
            *a.last().unwrap_or(&BV_FALSE),
            *b.last().unwrap_or(&BV_FALSE),
        );
        let neg_q = self.neg_bits(&q);
        q.iter()
            .zip(&neg_q)
            .map(|(&x, &y)| self.gate_ite(differ, y, x))
            .collect()
    }

    fn srem_bits(&mut self, a: &[i32], b: &[i32]) -> Vec<i32> {
        let abs_a = self.abs_bits(a);
        let abs_b = self.abs_bits(b);
        let (_, r) = self.divmod_unsigned(&abs_a, &abs_b);
        let sign = *a.last().unwrap_or(&BV_FALSE);
        let neg_r = self.neg_bits(&r);
        r.iter()
            .zip(&neg_r)
            .map(|(&x, &y)| self.gate_ite(sign, y, x))
            .collect()
    }

    fn smod_bits(&mut self, a: &[i32], b: &[i32]) -> Vec<i32> {
        let r = self.srem_bits(a, b);
        let zero = vec![BV_FALSE; a.len()];
        let r_nonzero = -self.eq_bits(&r, &zero);
        let sign_diff = self.gate_xor(
            *r.last().unwrap_or(&BV_FALSE),
            *b.last().unwrap_or(&BV_FALSE),
        );
        let adjust = self.gate_and(r_nonzero, sign_diff);
        let adjusted = self.add_bits(&r, b, BV_FALSE).0;
        r.iter()
            .zip(&adjusted)
            .map(|(&x, &y)| self.gate_ite(adjust, y, x))
            .collect()
    }

    pub(crate) fn shift_bits(&mut self, a: &[i32], amount: &[i32], kind: ShiftKind) -> Vec<i32> {
        let w = a.len();
        let fill = match kind {
            ShiftKind::RightArith => *a.last().unwrap_or(&BV_FALSE),
            _ => BV_FALSE,
        };
        let mut cur = a.to_vec();
        for (k, &bit) in amount.iter().enumerate() {
            if bit == BV_FALSE {
                continue;
            }
            let shift = 1usize.checked_shl(k as u32).unwrap_or(usize::MAX);
            let shifted: Vec<i32> = (0..w)
                .map(|i| match kind {
                    ShiftKind::Left => {
                        if shift <= i {
                            cur[i - shift]
                        } else {
                            BV_FALSE
                        }
                    }
                    _ => {
                        if i + shift < w {
                            cur[i + shift]
                        } else {
                            fill
                        }
                    }
                })
                .collect();
            cur = cur
                .iter()
                .zip(&shifted)
                .map(|(&x, &y)| self.gate_ite(bit, y, x))
                .collect();
        }
        // Amount at or beyond the width: SMT-LIB shift
        // semantics saturate to zero / sign fill. The
        // barrel stages above already produce that for
        // amounts whose binary decomposition reaches the
        // width, except when width is not a power of two
        // and the amount lands between width and the next
        // stage; mux explicitly so the circuit is exact
        // for every width.
        let width_const: Vec<i32> = (0..w)
            .map(|k| {
                if k < usize::BITS as usize && (w >> k) & 1 == 1 {
                    BV_TRUE
                } else {
                    BV_FALSE
                }
            })
            .collect();
        let in_range = self.ult_bits(amount, &width_const);
        cur.iter()
            .map(|&x| self.gate_ite(in_range, x, fill))
            .collect()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ShiftKind {
    Left,
    RightLogical,
    RightArith,
}

fn flip_sign(bits: &[i32]) -> Vec<i32> {
    let mut out = bits.to_vec();
    if let Some(msb) = out.last_mut() {
        *msb = -*msb;
    }
    out
}

/// `((_ op args...) operand)` shape: returns the indexed
/// operator name and the operand count check is the
/// caller's.
fn indexed_op(e: &Sexpr) -> Option<(String, usize)> {
    let Sexpr::List(items) = e else { return None };
    let Sexpr::List(idx) = items.first()? else {
        return None;
    };
    if idx.len() < 2 || !idx[0].is_atom("_") {
        return None;
    }
    match &idx[1] {
        Sexpr::Atom(op) => Some((op.clone(), items.len() - 1)),
        _ => None,
    }
}

impl Sexpr {
    fn atom_text(&self) -> Option<&str> {
        match self {
            Sexpr::Atom(a) => Some(a),
            _ => None,
        }
    }
    fn into_items(self) -> Vec<Sexpr> {
        match self {
            Sexpr::List(items) => items,
            Sexpr::Atom(_) => Vec::new(),
        }
    }
}

/// Decide one theory step: do the premise clauses entail
/// the conclusion clause over Bool/BV? `Ok(true)` =
/// entailed (checked), `Ok(false)` = counterexample
/// exists (the step is invalid), `Err(reason)` = outside
/// the fragment or over a cap (unchecked, named).
/// `conflict_budget` is shared across a whole proof so a
/// certificate cannot make the checker run unboundedly.
fn check_bv_theory_step(
    decls: &BTreeMap<String, DeclSort>,
    premises: &[Vec<Sexpr>],
    conclusion: &[Sexpr],
    conflict_budget: &mut usize,
) -> Result<bool, String> {
    let mut blaster = Blaster::new(decls);
    // Premise clauses hold; conclusion clause fails.
    for premise in premises {
        let mut lits = Vec::new();
        for lit in premise {
            lits.push(blaster.eval_bool(lit)?);
        }
        blaster.clause(&lits);
    }
    for lit in conclusion {
        let v = blaster.eval_bool(lit)?;
        blaster.clause(&[-v]);
    }
    if blaster.overflow {
        return Err(format!(
            "BV theory step exceeds the encoding cap ({BV_MAX_VARS} vars / {BV_MAX_CLAUSES} clauses; named boundary)"
        ));
    }
    match cdcl_solve(&blaster.clauses, blaster.nvars, conflict_budget) {
        Some(true) => Ok(false),
        Some(false) => Ok(true),
        None => Err(
            "BV theory step exceeds the SAT conflict budget for this certificate (named boundary)"
                .into(),
        ),
    }
}

// ---------- CDCL SAT solver (in-tree, for theory steps) ----------
//
// Watched literals, 1-UIP clause learning, VSIDS-style
// activity bumping, phase saving, Luby restarts. The
// conflict budget is the caller's; exhausting it is
// `None` (unchecked), never a verdict.

struct Cdcl {
    clauses: Vec<Vec<i32>>,
    watches: Vec<Vec<usize>>,
    assign: Vec<i8>,
    level: Vec<usize>,
    reason: Vec<Option<usize>>,
    trail: Vec<i32>,
    trail_lim: Vec<usize>,
    qhead: usize,
    activity: Vec<f64>,
    var_inc: f64,
    phase: Vec<bool>,
    seen: Vec<bool>,
}

impl Cdcl {
    fn lit_index(lit: i32) -> usize {
        (lit.unsigned_abs() as usize) * 2 + usize::from(lit < 0)
    }

    fn value_lit(&self, lit: i32) -> Option<bool> {
        match self.assign[lit.unsigned_abs() as usize] {
            0 => None,
            v => Some((v > 0) == (lit > 0)),
        }
    }

    fn decision_level(&self) -> usize {
        self.trail_lim.len()
    }

    fn enqueue(&mut self, lit: i32, reason: Option<usize>) -> bool {
        match self.value_lit(lit) {
            Some(v) => v,
            None => {
                let var = lit.unsigned_abs() as usize;
                self.assign[var] = if lit > 0 { 1 } else { -1 };
                self.level[var] = self.decision_level();
                self.reason[var] = reason;
                self.trail.push(lit);
                true
            }
        }
    }

    fn propagate(&mut self) -> Option<usize> {
        while self.qhead < self.trail.len() {
            let p = self.trail[self.qhead];
            self.qhead += 1;
            let false_lit = -p;
            let ws = std::mem::take(&mut self.watches[Self::lit_index(false_lit)]);
            let mut kept: Vec<usize> = Vec::with_capacity(ws.len());
            let mut conflict = None;
            for (i, &cid) in ws.iter().enumerate() {
                if conflict.is_some() {
                    kept.push(cid);
                    continue;
                }
                // Ensure the falsified literal sits at [1].
                if self.clauses[cid][0] == false_lit {
                    self.clauses[cid].swap(0, 1);
                }
                debug_assert_eq!(self.clauses[cid][1], false_lit);
                let first = self.clauses[cid][0];
                if self.value_lit(first) == Some(true) {
                    kept.push(cid);
                    continue;
                }
                let mut moved = false;
                for k in 2..self.clauses[cid].len() {
                    if self.value_lit(self.clauses[cid][k]) != Some(false) {
                        self.clauses[cid].swap(1, k);
                        let watch = self.clauses[cid][1];
                        self.watches[Self::lit_index(watch)].push(cid);
                        moved = true;
                        break;
                    }
                }
                if moved {
                    continue;
                }
                kept.push(cid);
                if self.value_lit(first) == Some(false) {
                    conflict = Some(cid);
                    let _ = i;
                } else if !self.enqueue(first, Some(cid)) {
                    conflict = Some(cid);
                }
            }
            self.watches[Self::lit_index(false_lit)] = kept;
            if conflict.is_some() {
                return conflict;
            }
        }
        None
    }

    fn cancel_until(&mut self, level: usize) {
        if self.decision_level() <= level {
            return;
        }
        let keep = self.trail_lim[level];
        for &lit in &self.trail[keep..] {
            let var = lit.unsigned_abs() as usize;
            self.phase[var] = self.assign[var] > 0;
            self.assign[var] = 0;
            self.reason[var] = None;
            self.level[var] = 0;
        }
        self.trail.truncate(keep);
        self.trail_lim.truncate(level);
        // Remaining trail entries were propagated before
        // the cancelled decisions; unprocessed entries
        // belonged to the conflict level and are gone.
        self.qhead = self.trail.len();
    }

    fn bump(&mut self, var: usize) {
        self.activity[var] += self.var_inc;
        if self.activity[var] > 1e100 {
            for a in self.activity.iter_mut() {
                *a *= 1e-100;
            }
            self.var_inc *= 1e-100;
        }
    }

    /// 1-UIP analysis. Returns the learnt clause (asserting
    /// literal first, highest-level other literal second)
    /// and the backtrack level.
    fn analyze(&mut self, conflict: usize) -> (Vec<i32>, usize) {
        let mut learnt = vec![0i32];
        let mut path_c = 0usize;
        let mut p: Option<i32> = None;
        let mut idx = self.trail.len() as isize - 1;
        let mut cid = conflict;
        loop {
            let clause = self.clauses[cid].clone();
            for &q in &clause {
                // Skip the implied literal itself; watched-
                // literal swaps may have moved it from [0].
                if Some(q) == p {
                    continue;
                }
                let var = q.unsigned_abs() as usize;
                if !self.seen[var] && self.level[var] > 0 {
                    self.bump(var);
                    self.seen[var] = true;
                    if self.level[var] >= self.decision_level() {
                        path_c += 1;
                    } else {
                        learnt.push(q);
                    }
                }
            }
            while !self.seen[self.trail[idx as usize].unsigned_abs() as usize] {
                idx -= 1;
            }
            let lit = self.trail[idx as usize];
            idx -= 1;
            self.seen[lit.unsigned_abs() as usize] = false;
            path_c -= 1;
            p = Some(lit);
            if path_c == 0 {
                break;
            }
            cid = self.reason[lit.unsigned_abs() as usize]
                .expect("implied literal on the conflict path has a reason clause");
        }
        learnt[0] = -p.expect("conflict analysis finds a UIP");
        self.var_inc *= 1.0 / 0.95;
        let mut backtrack = 0usize;
        if learnt.len() > 1 {
            let mut max_i = 1;
            for i in 1..learnt.len() {
                let var = learnt[i].unsigned_abs() as usize;
                self.seen[var] = false;
                if self.level[var] > backtrack {
                    backtrack = self.level[var];
                    max_i = i;
                }
            }
            learnt.swap(1, max_i);
        }
        (learnt, backtrack)
    }

    fn pick_var(&self) -> Option<usize> {
        let mut best: Option<usize> = None;
        let mut best_activity = -1.0f64;
        for var in 1..self.assign.len() {
            if self.assign[var] == 0 && self.activity[var] > best_activity {
                best_activity = self.activity[var];
                best = Some(var);
            }
        }
        best
    }
}

fn luby(i: usize) -> usize {
    // Standard Luby sequence.
    let mut k = 1usize;
    while (1usize << k) - 1 < i {
        k += 1;
    }
    if i == (1usize << k) - 1 {
        1usize << (k - 1)
    } else {
        luby(i - (1usize << (k - 1)) + 1)
    }
}

/// `Some(true)` SAT, `Some(false)` UNSAT, `None` conflict
/// budget exhausted.
fn cdcl_solve(clauses: &[Vec<i32>], nvars: i32, conflict_budget: &mut usize) -> Option<bool> {
    cdcl_solve_model(clauses, nvars, conflict_budget).map(|m| m.is_some())
}

/// Like [`cdcl_solve`], but SAT returns the assignment
/// (indexed by variable, index 0 unused; unassigned
/// variables read false). Outer `None` is budget
/// exhaustion, inner `None` is UNSAT.
pub(crate) fn cdcl_solve_model(
    clauses: &[Vec<i32>],
    nvars: i32,
    conflict_budget: &mut usize,
) -> Option<Option<Vec<bool>>> {
    let n = nvars.max(0) as usize;
    let mut solver = Cdcl {
        clauses: Vec::new(),
        watches: vec![Vec::new(); 2 * (n + 1)],
        assign: vec![0; n + 1],
        level: vec![0; n + 1],
        reason: vec![None; n + 1],
        trail: Vec::new(),
        trail_lim: Vec::new(),
        qhead: 0,
        activity: vec![0.0; n + 1],
        var_inc: 1.0,
        phase: vec![false; n + 1],
        seen: vec![false; n + 1],
    };
    for clause in clauses {
        for &lit in clause {
            solver.activity[lit.unsigned_abs() as usize] += 1.0;
        }
        match clause.len() {
            0 => return Some(None),
            1 => {
                if !solver.enqueue(clause[0], None) {
                    return Some(None);
                }
            }
            _ => {
                let cid = solver.clauses.len();
                solver.watches[Cdcl::lit_index(clause[0])].push(cid);
                solver.watches[Cdcl::lit_index(clause[1])].push(cid);
                solver.clauses.push(clause.clone());
            }
        }
    }
    if solver.propagate().is_some() {
        return Some(None);
    }
    let mut restarts = 0usize;
    let mut conflicts_since_restart = 0usize;
    loop {
        match solver.propagate() {
            Some(conflict) => {
                if solver.decision_level() == 0 {
                    return Some(None);
                }
                if *conflict_budget == 0 {
                    return None;
                }
                *conflict_budget -= 1;
                conflicts_since_restart += 1;
                let (learnt, backtrack) = solver.analyze(conflict);
                solver.cancel_until(backtrack);
                if learnt.len() == 1 {
                    if !solver.enqueue(learnt[0], None) {
                        return Some(None);
                    }
                } else {
                    let cid = solver.clauses.len();
                    solver.watches[Cdcl::lit_index(learnt[0])].push(cid);
                    solver.watches[Cdcl::lit_index(learnt[1])].push(cid);
                    solver.clauses.push(learnt.clone());
                    if !solver.enqueue(learnt[0], Some(cid)) {
                        return Some(None);
                    }
                }
                if conflicts_since_restart >= luby(restarts + 1) * 100 {
                    restarts += 1;
                    conflicts_since_restart = 0;
                    solver.cancel_until(0);
                }
            }
            None => match solver.pick_var() {
                None => return Some(Some(solver.assign.iter().map(|&v| v > 0).collect())),
                Some(var) => {
                    solver.trail_lim.push(solver.trail.len());
                    let lit = if solver.phase[var] {
                        var as i32
                    } else {
                        -(var as i32)
                    };
                    solver.enqueue(lit, None);
                }
            },
        }
    }
}

#[cfg(test)]
mod bv_theory_tests {
    use super::*;

    fn decls() -> BTreeMap<String, DeclSort> {
        BTreeMap::from([
            ("x".to_string(), DeclSort::Bv(8)),
            ("y".to_string(), DeclSort::Bv(8)),
            ("w".to_string(), DeclSort::Bv(64)),
            ("p".to_string(), DeclSort::Bool),
            ("a".to_string(), DeclSort::Bv(4)),
            ("b".to_string(), DeclSort::Bv(4)),
        ])
    }

    fn clause(text: &str) -> Vec<Sexpr> {
        parse_sexprs(text)
            .expect("parse")
            .into_iter()
            .map(|e| normalize(&e))
            .collect()
    }

    fn entails(premises: &[&str], conclusion: &str) -> Result<bool, String> {
        let premises: Vec<Vec<Sexpr>> = premises.iter().map(|p| clause(p)).collect();
        let mut budget = 100_000usize;
        check_bv_theory_step(&decls(), &premises, &clause(conclusion), &mut budget)
    }

    #[test]
    fn valid_bv_lemmas_check_and_mutations_fail() {
        // Each valid lemma, then the same shape with a
        // mutated constant/operator that must NOT entail.
        let cases: &[(&[&str], &str, &str)] = &[
            (
                &["(= x #b00000011)"],
                "(= (= #b00000100 x) false)",
                "(= (= #b00000011 x) false)",
            ),
            (
                &[],
                "(= (bvadd x y) (bvadd y x))",
                "(= (bvadd x y) (bvsub y x))",
            ),
            (
                &[],
                "(= (bvuge x #b00000101) (not (bvult x #b00000101)))",
                "(= (bvuge x #b00000101) (not (bvult x #b00000110)))",
            ),
            (
                &[],
                "(not (= (bvadd w #b0000000000000000000000000000000000000000000000000000000000000001) w))",
                "(not (= (bvadd w #b0000000000000000000000000000000000000000000000000000000000000000) w))",
            ),
            (
                &[],
                "(= (concat ((_ extract 7 4) x) ((_ extract 3 0) x)) x)",
                "(= (concat ((_ extract 3 0) x) ((_ extract 7 4) x)) x)",
            ),
            (
                &[],
                "(= (bvudiv x #b00000001) x)",
                "(= (bvudiv x #b00000010) x)",
            ),
            (
                &[],
                "(= (bvsdiv x #b00000000) (ite (bvslt x #b00000000) #b00000001 #b11111111))",
                "(= (bvsdiv x #b00000000) #b11111111)",
            ),
            (
                &[],
                "(= (bvshl x #b00001000) #b00000000)",
                "(= (bvshl x #b00000111) #b00000000)",
            ),
            (
                &[],
                "(= (bvashr x #b11111111) (ite (bvslt x #b00000000) #b11111111 #b00000000))",
                "(= (bvashr x #b11111111) #b00000000)",
            ),
            (
                &["(bvult x y)"],
                "(not (bvult y x))",
                "(bvult y x)",
            ),
            (
                &[],
                "(= ((_ zero_extend 56) x) ((_ zero_extend 56) x))",
                "(= ((_ sign_extend 56) x) ((_ zero_extend 56) x))",
            ),
            (
                &[],
                "(= (bvmul a b) (bvmul b a))",
                "(= (bvmul a b) (bvadd b a))",
            ),
            (
                &[],
                "(= ((_ rotate_left 3) x) ((_ rotate_right 5) x))",
                "(= ((_ rotate_left 3) x) ((_ rotate_right 4) x))",
            ),
            (
                &[],
                "(= ((_ repeat 2) a) (concat a a))",
                "(= ((_ repeat 2) a) (concat a b))",
            ),
            (
                &[],
                "(= (bvsub x y) (bvadd x (bvneg y)))",
                "(= (bvsub x y) (bvadd x y))",
            ),
            (
                &["(distinct x y)"],
                "(not (= x y))",
                "(= x y)",
            ),
            (
                &[],
                "(= (bvand x #b11111111) x)",
                "(= (bvand x #b00000000) x)",
            ),
            (
                &[],
                "(or (= (bvsrem x #b00000010) #b00000000) (= (bvsrem x #b00000010) #b00000001) (= (bvsrem x #b00000010) #b11111111))",
                "(or (= (bvsrem x #b00000010) #b00000000) (= (bvsrem x #b00000010) #b00000001))",
            ),
            (
                &[],
                "(or (= (bvsmod x #b00000010) #b00000000) (= (bvsmod x #b00000010) #b00000001))",
                "(= (bvsmod x #b00000010) #b00000000)",
            ),
            (
                &[],
                "(= (bvcomp x x) #b1)",
                "(= (bvcomp x x) #b0)",
            ),
            (
                &[],
                "(= (bvlshr x #b00001000) #b00000000)",
                "(= (bvlshr x #b00000111) #b00000000)",
            ),
        ];
        for (premises, valid, mutated) in cases {
            assert_eq!(
                entails(premises, valid),
                Ok(true),
                "valid lemma must check: {valid}"
            );
            assert_eq!(
                entails(premises, mutated),
                Ok(false),
                "mutated lemma must not entail: {mutated}"
            );
        }
    }

    #[test]
    fn outside_fragment_is_unchecked_named() {
        // Undeclared BV variable: width unknown.
        let err = entails(&[], "(= (bvadd z z) z)").expect_err("undeclared refuses");
        assert!(err.contains("not declared"), "{err}");
        // Int operator.
        let err = entails(&[], "(< x y)").expect_err("int op refuses");
        assert!(err.contains("outside"), "{err}");
        // Width mismatch.
        let err = entails(&[], "(= x w)").expect_err("width mismatch refuses");
        assert!(err.contains("widths"), "{err}");
    }

    #[test]
    fn cdcl_matches_brute_force_on_random_cnf() {
        // Deterministic LCG; small random 3-CNFs decided
        // both by CDCL and by exhaustive assignment.
        let mut state = 0x243f6a8885a308d3u64;
        let mut next = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as usize
        };
        for trial in 0..300 {
            let nvars = 12i32;
            let nclauses = 20 + next() % 60;
            let mut clauses: Vec<Vec<i32>> = Vec::new();
            for _ in 0..nclauses {
                let mut clause = Vec::new();
                for _ in 0..3 {
                    let var = 1 + (next() % nvars as usize) as i32;
                    clause.push(if next() % 2 == 0 { var } else { -var });
                }
                clauses.push(clause);
            }
            let brute = (0..(1usize << nvars)).any(|mask| {
                clauses.iter().all(|clause| {
                    clause.iter().any(|&lit| {
                        let value = (mask >> (lit.unsigned_abs() - 1)) & 1 == 1;
                        value == (lit > 0)
                    })
                })
            });
            let mut budget = 100_000usize;
            let got = cdcl_solve(&clauses, nvars, &mut budget);
            assert_eq!(got, Some(brute), "trial {trial}: {clauses:?}");
        }
    }
}

// ---------- Lean export (Int/Bool fragment) ----------

/// Export a query as a Lean theorem: `False` from the
/// asserts as hypotheses, proved by `omega` (Int present)
/// or Bool case split + `simp_all`. Only the Int/Bool
/// fragment exports; BV/datatype/quantifier/spec/div-mod
/// refuse by name. The export is evidence only once
/// [`check_certificate_with_lean`] kernel-checks it and
/// gates the axiom list.
pub fn lean_export_query(name: &str, query: &Query) -> Result<String, String> {
    if !query.datatypes.is_empty() || !query.defs.is_empty() {
        return Err(
            "datatype/spec definitions are outside the Lean certificate fragment (named refusal)"
                .into(),
        );
    }
    let mut vars: BTreeMap<String, Sort> = BTreeMap::new();
    for assert in &query.asserts {
        assert.free_vars(&mut vars);
    }
    for (var, sort) in &vars {
        match sort {
            Sort::Bool | Sort::Int => {}
            Sort::Bv(w) => {
                return Err(format!(
                    "variable `{var}` is BitVec {w}: BV is outside the Lean certificate fragment (bv_decide rests on a native axiom outside the kernel gate; named refusal)"
                ));
            }
            Sort::Data(d) => {
                return Err(format!(
                    "variable `{var}` is datatype {d}: outside the Lean certificate fragment (named refusal)"
                ));
            }
        }
    }
    let theorem = format!("cert_{}", sanitize_ident(name));
    let mut binders = String::new();
    for (var, sort) in &vars {
        let ty = match sort {
            Sort::Bool => "Bool",
            Sort::Int => "Int",
            _ => unreachable!("checked above"),
        };
        binders.push_str(&format!(" ({} : {ty})", lean_ident(var)));
    }
    let mut hyps = String::new();
    for (i, assert) in query.asserts.iter().enumerate() {
        hyps.push_str(&format!(" (h{i} : {})", lean_prop(assert)?));
    }
    let has_int = vars.values().any(|s| *s == Sort::Int);
    let bool_vars: Vec<&String> = vars
        .iter()
        .filter(|(_, s)| **s == Sort::Bool)
        .map(|(n, _)| n)
        .collect();
    let tactic = if has_int {
        if bool_vars.is_empty() {
            "omega".to_string()
        } else if bool_vars.len() <= 8 {
            let cases: Vec<String> = bool_vars
                .iter()
                .map(|v| format!("cases {}", lean_ident(v)))
                .collect();
            format!("{} <;> simp_all <;> omega", cases.join(" <;> "))
        } else {
            "simp_all <;> omega".to_string()
        }
    } else if bool_vars.len() <= 16 {
        let cases: Vec<String> = bool_vars
            .iter()
            .map(|v| format!("cases {}", lean_ident(v)))
            .collect();
        if cases.is_empty() {
            "simp_all".to_string()
        } else {
            format!("{} <;> simp_all", cases.join(" <;> "))
        }
    } else {
        return Err(format!(
            "{} Bool variables exceed the 16-variable Lean case-split cap (named refusal)",
            bool_vars.len()
        ));
    };
    Ok(format!(
        "-- ratchet proof certificate Lean export: {name}\n\
         -- query sha256 {}\n\
         theorem {theorem}{binders}{hyps} : False := by\n  {tactic}\n\
         #print axioms {theorem}\n",
        sha256_hex(query.to_smtlib().as_bytes())
    ))
}

fn sanitize_ident(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, 'x');
    }
    out
}

fn lean_ident(name: &str) -> String {
    // Quote anything that is not a plain Lean identifier so
    // encoder names (dots, primes) survive verbatim.
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '\'')
        && !name.chars().next().is_some_and(|c| c.is_ascii_digit());
    if plain {
        name.to_string()
    } else {
        format!("«{name}»")
    }
}

fn lean_prop(e: &Expr) -> Result<String, String> {
    Ok(match e {
        Expr::Bool(true) => "True".into(),
        Expr::Bool(false) => "False".into(),
        Expr::Var(name, Sort::Bool) => format!("({} = true)", lean_ident(name)),
        Expr::Not(a) => format!("(¬ {})", lean_prop(a)?),
        Expr::And(items) => {
            if items.is_empty() {
                "True".into()
            } else {
                let parts: Vec<String> = items.iter().map(lean_prop).collect::<Result<_, _>>()?;
                format!("({})", parts.join(" ∧ "))
            }
        }
        Expr::Or(items) => {
            if items.is_empty() {
                "False".into()
            } else {
                let parts: Vec<String> = items.iter().map(lean_prop).collect::<Result<_, _>>()?;
                format!("({})", parts.join(" ∨ "))
            }
        }
        Expr::Implies(a, b) => format!("({} → {})", lean_prop(a)?, lean_prop(b)?),
        Expr::Eq(a, b) => match a.sort() {
            Sort::Int => format!("({} = {})", lean_int(a)?, lean_int(b)?),
            Sort::Bool => format!("({} = {})", lean_bool(a)?, lean_bool(b)?),
            other => {
                return Err(format!(
                "equality over {other:?} is outside the Lean certificate fragment (named refusal)"
            ))
            }
        },
        Expr::Ite(c, a, b) if e.sort() == Sort::Bool => format!(
            "(if {} then {} else {})",
            lean_prop(c)?,
            lean_prop(a)?,
            lean_prop(b)?
        ),
        Expr::BvCmp(op, a, b) if a.sort() == Sort::Int => {
            let op = match *op {
                "<" | "bvult" | "bvslt" => "<",
                "<=" | "bvule" | "bvsle" => "≤",
                ">" | "bvugt" | "bvsgt" => ">",
                ">=" | "bvuge" | "bvsge" => "≥",
                other => {
                    return Err(format!(
                        "Int comparison `{other}` is outside the Lean certificate fragment (named refusal)"
                    ))
                }
            };
            format!("({} {op} {})", lean_int(a)?, lean_int(b)?)
        }
        other => {
            return Err(format!(
                "expression {other:?} is outside the Lean certificate fragment (named refusal)"
            ))
        }
    })
}

fn lean_bool(e: &Expr) -> Result<String, String> {
    Ok(match e {
        Expr::Bool(b) => b.to_string(),
        Expr::Var(name, Sort::Bool) => lean_ident(name),
        Expr::Not(a) => format!("(!{})", lean_bool(a)?),
        Expr::And(items) => {
            let parts: Vec<String> = items.iter().map(lean_bool).collect::<Result<_, _>>()?;
            if parts.is_empty() {
                "true".into()
            } else {
                format!("({})", parts.join(" && "))
            }
        }
        Expr::Or(items) => {
            let parts: Vec<String> = items.iter().map(lean_bool).collect::<Result<_, _>>()?;
            if parts.is_empty() {
                "false".into()
            } else {
                format!("({})", parts.join(" || "))
            }
        }
        Expr::Ite(c, a, b) => format!(
            "(if {} then {} else {})",
            lean_prop(c)?,
            lean_bool(a)?,
            lean_bool(b)?
        ),
        other => {
            return Err(format!(
                "Bool expression {other:?} is outside the Lean certificate fragment (named refusal)"
            ))
        }
    })
}

fn lean_int(e: &Expr) -> Result<String, String> {
    Ok(match e {
        Expr::Bv(v, 0) => {
            let v = *v as i128;
            if v < 0 {
                format!("(-{})", -v)
            } else {
                v.to_string()
            }
        }
        Expr::Var(name, Sort::Int) => lean_ident(name),
        Expr::BvBin(op, a, b) if a.sort() == Sort::Int => {
            let op = match *op {
                "+" => "+",
                "-" => "-",
                "*" => "*",
                other => {
                    return Err(format!(
                        "Int operation `{other}` is outside the Lean certificate fragment (div/mod totalization differs; named refusal)"
                    ))
                }
            };
            format!("({} {op} {})", lean_int(a)?, lean_int(b)?)
        }
        Expr::BvNeg(a) if a.sort() == Sort::Int => format!("(-{})", lean_int(a)?),
        Expr::Ite(c, a, b) => format!(
            "(if {} then {} else {})",
            lean_prop(c)?,
            lean_int(a)?,
            lean_int(b)?
        ),
        other => {
            return Err(format!(
                "Int expression {other:?} is outside the Lean certificate fragment (named refusal)"
            ))
        }
    })
}

/// Kernel-check a Lean export: run Lean on the text and
/// gate `#print axioms` to the standing allowed set.
/// Returns the axiom list. Absent Lean is a named
/// `lean absent` error (unchecked), a Lean failure or an
/// out-of-gate axiom is a named failure.
pub fn check_lean_text(text: &str, lean_program: &str) -> Result<Vec<String>, String> {
    let dir = std::env::temp_dir().join(format!(
        "ratchet-cert-lean-{}-{}",
        std::process::id(),
        &sha256_hex(text.as_bytes())[..16]
    ));
    std::fs::create_dir_all(&dir).map_err(|e| format!("lean check temp dir: {e}"))?;
    let path = dir.join("Cert.lean");
    std::fs::write(&path, text).map_err(|e| format!("lean check write: {e}"))?;
    let out = Command::new(lean_program).arg(&path).output();
    let _ = std::fs::remove_dir_all(&dir);
    let out = match out {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "lean absent: `{lean_program}` not found, Lean export not kernel-checked (named boundary)"
            ));
        }
        Err(e) => return Err(format!("lean check spawn {lean_program}: {e}")),
    };
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        let first = stderr
            .lines()
            .chain(stdout.lines())
            .find(|l| !l.trim().is_empty())
            .unwrap_or("no output");
        return Err(format!("lean kernel check failed: {first} (named failure)"));
    }
    // Parse `'thm' depends on axioms: [a, b]` (or the
    // no-axioms spelling).
    let mut axioms: Vec<String> = Vec::new();
    let mut saw_axioms = false;
    for line in stdout.lines() {
        if line.contains("does not depend on any axioms") {
            saw_axioms = true;
        } else if let Some(rest) = line.split("depends on axioms:").nth(1) {
            saw_axioms = true;
            let rest = rest.trim().trim_start_matches('[').trim_end_matches(']');
            if !rest.is_empty() {
                axioms = rest.split(',').map(|a| a.trim().to_string()).collect();
            }
        }
    }
    if !saw_axioms {
        return Err("lean kernel check produced no #print axioms line (named failure)".into());
    }
    const ALLOWED: &[&str] = &["propext", "Classical.choice", "Quot.sound"];
    for axiom in &axioms {
        if !ALLOWED.contains(&axiom.as_str()) {
            return Err(format!(
                "lean certificate depends on axiom `{axiom}` outside the gate {{propext, Classical.choice, Quot.sound}} (named failure)"
            ));
        }
    }
    Ok(axioms)
}

// ---------- JSON (ratchet.proof-cert/1, hand-rolled) ----------

impl ProofCertificate {
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n");
        let field = |out: &mut String, first: bool, key: &str, value: &str| {
            if !first {
                out.push_str(",\n");
            }
            out.push_str("  ");
            json_escape(key, out);
            out.push_str(": ");
            out.push_str(value);
        };
        let quoted = |s: &str| {
            let mut v = String::new();
            json_escape(s, &mut v);
            v
        };
        field(&mut out, true, "schema", &quoted("ratchet.proof-cert/1"));
        field(&mut out, false, "name", &quoted(&self.name));
        field(&mut out, false, "verdict", &quoted(self.verdict.name()));
        field(&mut out, false, "policy", &quoted(&self.policy));
        field(&mut out, false, "query_sha256", &quoted(&self.query_sha256));
        field(&mut out, false, "query_smtlib", &quoted(&self.query_smtlib));
        // legs
        let mut legs = String::from("[\n");
        for (i, leg) in self.legs.iter().enumerate() {
            if i > 0 {
                legs.push_str(",\n");
            }
            legs.push_str("    {\n");
            let lf = |legs: &mut String, first: bool, key: &str, value: &str| {
                if !first {
                    legs.push_str(",\n");
                }
                legs.push_str("      ");
                json_escape(key, legs);
                legs.push_str(": ");
                legs.push_str(value);
            };
            lf(&mut legs, true, "engine", &quoted(&leg.engine));
            lf(&mut legs, false, "program", &quoted(&leg.program));
            let args: Vec<String> = leg.args.iter().map(|a| quoted(a)).collect();
            lf(&mut legs, false, "args", &format!("[{}]", args.join(", ")));
            lf(&mut legs, false, "version", &quoted(&leg.version));
            lf(&mut legs, false, "verdict", &quoted(&leg.verdict));
            lf(
                &mut legs,
                false,
                "cached",
                if leg.cached { "true" } else { "false" },
            );
            lf(&mut legs, false, "elapsed_ms", &leg.elapsed_ms.to_string());
            let model: Vec<String> = leg
                .model
                .iter()
                .map(|(k, v)| format!("{}: {}", quoted(k), quoted(&v.to_string())))
                .collect();
            lf(
                &mut legs,
                false,
                "model",
                &format!("{{{}}}", model.join(", ")),
            );
            lf(
                &mut legs,
                false,
                "proof_format",
                &leg.proof_format
                    .as_deref()
                    .map(&quoted)
                    .unwrap_or_else(|| "null".into()),
            );
            lf(
                &mut legs,
                false,
                "proof_sha256",
                &leg.proof_sha256
                    .as_deref()
                    .map(&quoted)
                    .unwrap_or_else(|| "null".into()),
            );
            lf(
                &mut legs,
                false,
                "proof_text",
                &leg.proof_text
                    .as_deref()
                    .map(&quoted)
                    .unwrap_or_else(|| "null".into()),
            );
            lf(&mut legs, false, "note", &quoted(&leg.note));
            legs.push_str("\n    }");
        }
        legs.push_str("\n  ]");
        field(&mut out, false, "legs", &legs);
        field(
            &mut out,
            false,
            "lean_sha256",
            &self
                .lean_sha256
                .as_deref()
                .map(&quoted)
                .unwrap_or_else(|| "null".into()),
        );
        field(
            &mut out,
            false,
            "lean_text",
            &self
                .lean_text
                .as_deref()
                .map(&quoted)
                .unwrap_or_else(|| "null".into()),
        );
        let notes: Vec<String> = self.notes.iter().map(|n| quoted(n)).collect();
        field(&mut out, false, "notes", &format!("[{}]", notes.join(", ")));
        out.push_str("\n}\n");
        out
    }

    pub fn export_json_to(&self, path: impl AsRef<std::path::Path>) -> Result<(), String> {
        std::fs::write(path.as_ref(), self.to_json())
            .map_err(|e| format!("write certificate {}: {e}", path.as_ref().display()))
    }

    /// Parse a `ratchet.proof-cert/1` document. Wrong
    /// schema, unknown/missing fields, and hash mismatches
    /// refuse by name; a parsed certificate still needs
    /// [`check_certificate`] for evidence.
    pub fn from_json(text: &str) -> Result<ProofCertificate, String> {
        let root = parse_json(text)?;
        let obj = root.as_obj().ok_or_else(|| {
            "proof certificate JSON root is not an object (named refusal)".to_string()
        })?;
        const FIELDS: &[&str] = &[
            "schema",
            "name",
            "verdict",
            "policy",
            "query_sha256",
            "query_smtlib",
            "legs",
            "lean_sha256",
            "lean_text",
            "notes",
        ];
        for key in obj.keys() {
            if !FIELDS.contains(&key.as_str()) {
                return Err(format!(
                    "proof certificate JSON field `{key}` is unknown (named refusal)"
                ));
            }
        }
        let get_str = |key: &str| -> Result<String, String> {
            obj.get(key)
                .and_then(Json::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    format!("proof certificate JSON field `{key}` missing or not a string (named refusal)")
                })
        };
        let get_opt_str = |key: &str| -> Result<Option<String>, String> {
            match obj.get(key) {
                Some(Json::Null) => Ok(None),
                Some(Json::Str(s)) => Ok(Some(s.clone())),
                _ => Err(format!(
                    "proof certificate JSON field `{key}` missing or not a string/null (named refusal)"
                )),
            }
        };
        let schema = get_str("schema")?;
        if schema != "ratchet.proof-cert/1" {
            return Err(format!(
                "proof certificate schema `{schema}` is not ratchet.proof-cert/1 (named refusal)"
            ));
        }
        let legs_json = obj.get("legs").and_then(Json::as_arr).ok_or_else(|| {
            "proof certificate JSON field `legs` missing or not an array (named refusal)"
                .to_string()
        })?;
        let mut legs = Vec::new();
        for leg_json in legs_json {
            legs.push(parse_leg_json(leg_json)?);
        }
        let notes =
            match obj.get("notes").and_then(Json::as_arr) {
                Some(items) => items
                    .iter()
                    .map(|i| {
                        i.as_str().map(str::to_string).ok_or_else(|| {
                            "proof certificate JSON notes entry is not a string (named refusal)"
                                .to_string()
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                None => return Err(
                    "proof certificate JSON field `notes` missing or not an array (named refusal)"
                        .into(),
                ),
            };
        let cert = ProofCertificate {
            name: get_str("name")?,
            verdict: CertVerdict::parse(&get_str("verdict")?)?,
            policy: get_str("policy")?,
            query_sha256: get_str("query_sha256")?,
            query_smtlib: get_str("query_smtlib")?,
            legs,
            lean_sha256: get_opt_str("lean_sha256")?,
            lean_text: get_opt_str("lean_text")?,
            notes,
        };
        cert.validate_shape()?;
        Ok(cert)
    }
}

fn parse_leg_json(value: &Json) -> Result<CertLeg, String> {
    let obj = value
        .as_obj()
        .ok_or_else(|| "proof certificate leg is not an object (named refusal)".to_string())?;
    const FIELDS: &[&str] = &[
        "engine",
        "program",
        "args",
        "version",
        "verdict",
        "cached",
        "elapsed_ms",
        "model",
        "proof_format",
        "proof_sha256",
        "proof_text",
        "note",
    ];
    for key in obj.keys() {
        if !FIELDS.contains(&key.as_str()) {
            return Err(format!(
                "proof certificate leg field `{key}` is unknown (named refusal)"
            ));
        }
    }
    let get_str = |key: &str| -> Result<String, String> {
        obj.get(key)
            .and_then(Json::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                format!(
                    "proof certificate leg field `{key}` missing or not a string (named refusal)"
                )
            })
    };
    let get_opt_str = |key: &str| -> Result<Option<String>, String> {
        match obj.get(key) {
            Some(Json::Null) => Ok(None),
            Some(Json::Str(s)) => Ok(Some(s.clone())),
            _ => Err(format!(
                "proof certificate leg field `{key}` missing or not a string/null (named refusal)"
            )),
        }
    };
    let args = match obj.get("args").and_then(Json::as_arr) {
        Some(items) => items
            .iter()
            .map(|i| {
                i.as_str().map(str::to_string).ok_or_else(|| {
                    "proof certificate leg args entry is not a string (named refusal)".to_string()
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        None => {
            return Err(
                "proof certificate leg field `args` missing or not an array (named refusal)".into(),
            )
        }
    };
    let cached = match obj.get("cached") {
        Some(Json::Bool(b)) => *b,
        _ => {
            return Err(
                "proof certificate leg field `cached` missing or not a bool (named refusal)".into(),
            )
        }
    };
    let elapsed_ms = match obj.get("elapsed_ms") {
        Some(Json::Num(n)) if *n >= 0.0 && n.fract() == 0.0 => *n as u64,
        _ => {
            return Err(
                "proof certificate leg field `elapsed_ms` missing or not a nonnegative integer (named refusal)"
                    .into(),
            )
        }
    };
    let model = match obj.get("model").and_then(Json::as_obj) {
        Some(entries) => {
            let mut model = BTreeMap::new();
            for (k, v) in entries {
                let value: u128 = v
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| {
                        format!(
                            "proof certificate leg model value for `{k}` is not a decimal string (named refusal)"
                        )
                    })?;
                model.insert(k.clone(), value);
            }
            model
        }
        None => {
            return Err(
                "proof certificate leg field `model` missing or not an object (named refusal)"
                    .into(),
            )
        }
    };
    Ok(CertLeg {
        engine: get_str("engine")?,
        program: get_str("program")?,
        args,
        version: get_str("version")?,
        verdict: get_str("verdict")?,
        cached,
        elapsed_ms,
        model,
        proof_format: get_opt_str("proof_format")?,
        proof_sha256: get_opt_str("proof_sha256")?,
        proof_text: get_opt_str("proof_text")?,
        note: get_str("note")?,
    })
}

fn json_escape(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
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

#[derive(Clone, Debug)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
    fn as_obj(&self) -> Option<&BTreeMap<String, Json>> {
        match self {
            Json::Obj(o) => Some(o),
            _ => None,
        }
    }
}

fn parse_json(text: &str) -> Result<Json, String> {
    struct Parser<'a> {
        bytes: &'a [u8],
        pos: usize,
    }
    impl Parser<'_> {
        fn ws(&mut self) {
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
        }
        fn peek(&mut self) -> Result<u8, String> {
            self.ws();
            self.bytes.get(self.pos).copied().ok_or_else(|| {
                "proof certificate JSON ends unexpectedly (named refusal)".to_string()
            })
        }
        fn expect(&mut self, byte: u8) -> Result<(), String> {
            if self.peek()? == byte {
                self.pos += 1;
                Ok(())
            } else {
                Err(format!(
                    "proof certificate JSON expected `{}` at byte {} (named refusal)",
                    byte as char, self.pos
                ))
            }
        }
        fn value(&mut self) -> Result<Json, String> {
            match self.peek()? {
                b'{' => {
                    self.pos += 1;
                    let mut obj = BTreeMap::new();
                    if self.peek()? == b'}' {
                        self.pos += 1;
                        return Ok(Json::Obj(obj));
                    }
                    loop {
                        let key = match self.value()? {
                            Json::Str(s) => s,
                            _ => return Err(
                                "proof certificate JSON object key is not a string (named refusal)"
                                    .into(),
                            ),
                        };
                        self.expect(b':')?;
                        let value = self.value()?;
                        if obj.insert(key.clone(), value).is_some() {
                            return Err(format!(
                                "proof certificate JSON duplicate key `{key}` (named refusal)"
                            ));
                        }
                        match self.peek()? {
                            b',' => self.pos += 1,
                            b'}' => {
                                self.pos += 1;
                                return Ok(Json::Obj(obj));
                            }
                            other => {
                                return Err(format!(
                                "proof certificate JSON expected , or }} got `{}` (named refusal)",
                                other as char
                            ))
                            }
                        }
                    }
                }
                b'[' => {
                    self.pos += 1;
                    let mut arr = Vec::new();
                    if self.peek()? == b']' {
                        self.pos += 1;
                        return Ok(Json::Arr(arr));
                    }
                    loop {
                        arr.push(self.value()?);
                        match self.peek()? {
                            b',' => self.pos += 1,
                            b']' => {
                                self.pos += 1;
                                return Ok(Json::Arr(arr));
                            }
                            other => {
                                return Err(format!(
                                "proof certificate JSON expected , or ] got `{}` (named refusal)",
                                other as char
                            ))
                            }
                        }
                    }
                }
                b'"' => Ok(Json::Str(self.string()?)),
                b't' => self.literal("true", Json::Bool(true)),
                b'f' => self.literal("false", Json::Bool(false)),
                b'n' => self.literal("null", Json::Null),
                b'-' | b'0'..=b'9' => self.number(),
                other => Err(format!(
                    "proof certificate JSON unexpected `{}` at byte {} (named refusal)",
                    other as char, self.pos
                )),
            }
        }
        fn literal(&mut self, word: &str, value: Json) -> Result<Json, String> {
            if self.bytes[self.pos..].starts_with(word.as_bytes()) {
                self.pos += word.len();
                Ok(value)
            } else {
                Err(format!(
                    "proof certificate JSON bad literal at byte {} (named refusal)",
                    self.pos
                ))
            }
        }
        fn number(&mut self) -> Result<Json, String> {
            let start = self.pos;
            while self.pos < self.bytes.len()
                && matches!(
                    self.bytes[self.pos],
                    b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                )
            {
                self.pos += 1;
            }
            let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| {
                "proof certificate JSON number is not UTF-8 (named refusal)".to_string()
            })?;
            text.parse::<f64>()
                .map(Json::Num)
                .map_err(|_| format!("proof certificate JSON bad number `{text}` (named refusal)"))
        }
        fn string(&mut self) -> Result<String, String> {
            self.expect(b'"')?;
            let mut out = String::new();
            loop {
                let byte = *self.bytes.get(self.pos).ok_or_else(|| {
                    "proof certificate JSON unterminated string (named refusal)".to_string()
                })?;
                self.pos += 1;
                match byte {
                    b'"' => return Ok(out),
                    b'\\' => {
                        let esc = *self.bytes.get(self.pos).ok_or_else(|| {
                            "proof certificate JSON unterminated escape (named refusal)".to_string()
                        })?;
                        self.pos += 1;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\u{0008}'),
                            b'f' => out.push('\u{000c}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let hex =
                                    self.bytes.get(self.pos..self.pos + 4).ok_or_else(|| {
                                        "proof certificate JSON short \\u escape (named refusal)"
                                            .to_string()
                                    })?;
                                let hex = std::str::from_utf8(hex).map_err(|_| {
                                    "proof certificate JSON bad \\u escape (named refusal)"
                                        .to_string()
                                })?;
                                let mut code = u32::from_str_radix(hex, 16).map_err(|_| {
                                    "proof certificate JSON bad \\u escape (named refusal)"
                                        .to_string()
                                })?;
                                self.pos += 4;
                                // Surrogate pair.
                                if (0xd800..0xdc00).contains(&code)
                                    && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                                {
                                    let hex2 = std::str::from_utf8(
                                        &self.bytes[self.pos + 2..self.pos + 6],
                                    )
                                    .unwrap_or("");
                                    if let Ok(low) = u32::from_str_radix(hex2, 16) {
                                        if (0xdc00..0xe000).contains(&low) {
                                            code =
                                                0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                                            self.pos += 6;
                                        }
                                    }
                                }
                                out.push(char::from_u32(code).ok_or_else(|| {
                                    "proof certificate JSON \\u escape is not a scalar (named refusal)"
                                        .to_string()
                                })?);
                            }
                            other => {
                                return Err(format!(
                                    "proof certificate JSON bad escape `\\{}` (named refusal)",
                                    other as char
                                ))
                            }
                        }
                    }
                    _ => {
                        // Reassemble one UTF-8 scalar.
                        let start = self.pos - 1;
                        let mut end = self.pos;
                        while end < self.bytes.len() && (self.bytes[end] & 0xc0) == 0x80 {
                            end += 1;
                        }
                        let s = std::str::from_utf8(&self.bytes[start..end]).map_err(|_| {
                            "proof certificate JSON string is not UTF-8 (named refusal)".to_string()
                        })?;
                        out.push_str(s);
                        self.pos = end;
                    }
                }
            }
        }
    }
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let value = parser.value()?;
    parser.ws();
    if parser.pos != text.len() {
        return Err("proof certificate JSON has trailing content (named refusal)".into());
    }
    Ok(value)
}

// ---------- SHA-256 (no new dependencies) ----------

/// SHA-256 hex digest. Hand-rolled (zero-new-dependencies
/// discipline); pinned by the standard test vectors in
/// `tests/proof_cert.rs`.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}
