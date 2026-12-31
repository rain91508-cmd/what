//! Auto-dependency extraction for regression impact
//! selection (`crate::impact`).
//!
//! The manifest's declared graph is exact, but hand-wiring
//! it is the soundness-flavoured tail: an input nobody
//! remembered to reference stales nothing. This module
//! derives the graph from artifacts that already carry
//! the dependency identity instead:
//!
//! - an `Encoded` design plus the exact source texts the
//!   encoder consumed (every source is an input, spanned
//!   or not — census/spec/contract lowering reads them
//!   all — plus a digest of the encoded artifact itself,
//!   so an encoder/config change that moves the transition
//!   system stales the verdict even under identical
//!   sources);
//! - a solver `Query` (its exact SMT-LIB text) and a
//!   `SolverConfig` (engines, program, args, the resolved
//!   program file's bytes when it can be found, policy,
//!   timeout, portfolio budget);
//! - a `ProofCertificate` (query hash, policy/verdict,
//!   per-leg engine/program/args/version/evidence hashes,
//!   Lean export hash);
//! - a `SignoffBundle` (each obligation depends on the
//!   ledger entries that name it and on its engine legs);
//! - a Rust file closure from entry files: `mod`
//!   declarations (including `#[path]` and inline modules),
//!   `include!`/`include_str!`/`include_bytes!` literal
//!   paths, `self::`/`super::`/`crate::` use paths that
//!   resolve to files, and Cargo path/workspace
//!   dependencies under the root.
//!
//! Extraction is conservative and named about its
//! boundaries: anything it cannot resolve (a cfg-gated
//! module with no file in the checkout, an external-crate
//! use root, a solver program that cannot be found to
//! hash) is reported in `notes`, never silently dropped;
//! anything structurally wrong (source list not parallel
//! to the encoder's source names, a missing non-cfg
//! module file, a non-literal include path, a ledger
//! entry naming an unknown obligation) refuses by name.
//! Merging an extraction into a manifest refuses on a
//! same-name input with a different digest or a same-name
//! obligation with a different definition — that is a
//! baseline change for `select`/`advance` to judge, not
//! something extraction papers over.

use crate::cert::{sha256_hex, ProofCertificate};
use crate::encode::Encoded;
use crate::impact::{ImpactInput, ImpactObligation, RegressionManifest};
use crate::signoff::SignoffBundle;
use crate::smt::Query;
use crate::solver::SolverConfig;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};

/// One extracted dependency graph fragment: inputs with
/// digests, obligations wired to them, and named notes
/// for every boundary the extractor hit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractedImpact {
    pub inputs: Vec<ImpactInput>,
    pub obligations: Vec<ImpactObligation>,
    pub notes: Vec<String>,
}

impl ExtractedImpact {
    pub fn input_names(&self) -> Vec<&str> {
        self.inputs.iter().map(|i| i.name.as_str()).collect()
    }
    pub fn obligation_names(&self) -> Vec<&str> {
        self.obligations.iter().map(|o| o.name.as_str()).collect()
    }

    fn add_input(&mut self, input: ImpactInput) -> Result<(), String> {
        if let Some(existing) = self.inputs.iter().find(|i| i.name == input.name) {
            if existing.digest != input.digest {
                return Err(format!(
                    "impact auto-extraction: input `{}` extracted with two \
                     different digests (named refusal; one name, one content)",
                    input.name
                ));
            }
            return Ok(());
        }
        self.inputs.push(input);
        Ok(())
    }

    fn add_obligation(&mut self, obligation: ImpactObligation) -> Result<(), String> {
        if let Some(existing) = self.obligations.iter().find(|o| o.name == obligation.name) {
            let same = existing.class == obligation.class
                && set(&existing.inputs) == set(&obligation.inputs)
                && set(&existing.depends_on) == set(&obligation.depends_on);
            if !same {
                return Err(format!(
                    "impact auto-extraction: obligation `{}` extracted with two \
                     different definitions (named refusal)",
                    obligation.name
                ));
            }
            return Ok(());
        }
        self.obligations.push(obligation);
        Ok(())
    }

    fn note(&mut self, note: String) {
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    /// Union two extractions (e.g. an encoded design and
    /// the query discharged over it). Same-name conflicts
    /// refuse by name, exactly as in `merge_into`.
    pub fn union(mut self, other: ExtractedImpact) -> Result<ExtractedImpact, String> {
        for input in other.inputs {
            self.add_input(input)?;
        }
        for obligation in other.obligations {
            self.add_obligation(obligation)?;
        }
        for note in other.notes {
            self.note(note);
        }
        Ok(self)
    }

    /// Wire extra already-extracted inputs into an
    /// already-extracted obligation (composition: the
    /// encoded-design obligation also depends on the
    /// solver-config inputs). Unknown obligation or input
    /// names refuse by name.
    pub fn add_obligation_inputs(
        &mut self,
        obligation: &str,
        inputs: &[&str],
    ) -> Result<(), String> {
        for input in inputs {
            if !self.inputs.iter().any(|i| i.name == *input) {
                return Err(format!(
                    "impact auto-extraction: cannot wire unknown input `{input}` \
                     into obligation `{obligation}` (named refusal)"
                ));
            }
        }
        let o = self
            .obligations
            .iter_mut()
            .find(|o| o.name == obligation)
            .ok_or_else(|| {
                format!(
                    "impact auto-extraction: unknown obligation `{obligation}` \
                     (named refusal)"
                )
            })?;
        for input in inputs {
            if !o.inputs.iter().any(|i| i == input) {
                o.inputs.push(input.to_string());
            }
        }
        o.inputs.sort();
        Ok(())
    }

    /// Merge into a manifest. Inputs/obligations already
    /// present with identical digest/definition are kept
    /// once; a same-name difference refuses by name and
    /// leaves the manifest untouched (the merge is
    /// all-or-nothing, validated before it lands).
    pub fn merge_into(&self, manifest: &mut RegressionManifest) -> Result<(), String> {
        let mut next = manifest.clone();
        for input in &self.inputs {
            if let Some(existing) = next.inputs.iter().find(|i| i.name == input.name) {
                if existing.digest != input.digest {
                    return Err(format!(
                        "impact auto-extraction: manifest `{}` input `{}` digest \
                         differs from the extracted digest (named refusal; diff \
                         it with select/advance, do not re-baseline silently)",
                        manifest.name, input.name
                    ));
                }
            } else {
                next.add_input(input.clone());
            }
        }
        for obligation in &self.obligations {
            if let Some(existing) = next.obligations.iter().find(|o| o.name == obligation.name) {
                let same = existing.class == obligation.class
                    && set(&existing.inputs) == set(&obligation.inputs)
                    && set(&existing.depends_on) == set(&obligation.depends_on);
                if !same {
                    return Err(format!(
                        "impact auto-extraction: manifest `{}` obligation `{}` \
                         definition differs from the extracted definition \
                         (named refusal)",
                        manifest.name, obligation.name
                    ));
                }
            } else {
                next.add_obligation(obligation.clone());
            }
        }
        next.validate()?;
        *manifest = next;
        Ok(())
    }

    /// A fresh manifest carrying exactly this extraction.
    pub fn into_manifest(self, name: &str) -> Result<RegressionManifest, String> {
        let mut manifest = RegressionManifest::new(name);
        self.merge_into(&mut manifest)?;
        Ok(manifest)
    }

    pub fn render(&self) -> String {
        let mut out = format!(
            "extracted impact: {} inputs, {} obligations, {} notes\n",
            self.inputs.len(),
            self.obligations.len(),
            self.notes.len()
        );
        for o in &self.obligations {
            out.push_str(&format!(
                "  obligation {} ({}) <- [{}]\n",
                o.name,
                o.class,
                o.inputs.join(", ")
            ));
        }
        for note in &self.notes {
            out.push_str(&format!("  note: {note}\n"));
        }
        out
    }
}

fn set(items: &[String]) -> BTreeSet<&str> {
    items.iter().map(|s| s.as_str()).collect()
}

fn digest_material(parts: &[&str]) -> String {
    let mut material = String::from("ratchet.impact-auto/1\n");
    for part in parts {
        material.push_str(part);
        material.push('\0');
    }
    sha256_hex(material.as_bytes())
}

/// Solver-configuration inputs: one per engine (kind,
/// program, args, and the resolved program file's bytes
/// when found — a solver upgrade under the same path
/// stales verdicts) plus one `solver-config` input over
/// policy/timeout/portfolio and the engine digests.
/// The proof cache is excluded by name in the notes: it
/// changes where an answer came from, not the answer.
pub fn extract_solver_config_impact(
    config: &SolverConfig,
) -> Result<ExtractedImpact, String> {
    config.check_shape()?;
    let mut out = ExtractedImpact::default();
    let mut engine_digests: Vec<String> = Vec::new();
    for engine in &config.engines {
        let kind = engine.kind.name();
        let (binary, found) = match resolve_program(&engine.program) {
            Some(path) => match std::fs::read(&path) {
                Ok(bytes) => (sha256_hex(&bytes), true),
                Err(_) => (digest_material(&["unreadable", &engine.program]), false),
            },
            None => (digest_material(&["unresolved", &engine.program]), false),
        };
        if !found {
            out.note(format!(
                "solver program `{}` for engine {kind} could not be resolved \
                 to a readable file; its input digest binds the program \
                 string and args only, not the binary bytes",
                engine.program
            ));
        }
        let digest = digest_material(&[
            "solver-engine",
            kind,
            &engine.program,
            &engine.args.join("\0"),
            &binary,
        ]);
        engine_digests.push(format!("{kind}={digest}"));
        out.add_input(ImpactInput::new(&format!("solver:{kind}"), &digest))?;
    }
    let config_digest = digest_material(&[
        "solver-config",
        config.policy.name(),
        &format!(
            "{}.{:09}",
            config.timeout.as_secs(),
            config.timeout.subsec_nanos()
        ),
        &config.portfolio_workers.to_string(),
        &engine_digests.join("\n"),
    ]);
    out.add_input(ImpactInput::new("solver-config", &config_digest))?;
    if config.proof_cache.is_some() {
        out.note(
            "proof cache excluded from solver-config extraction: cache \
             provenance does not change a verdict"
                .to_string(),
        );
    }
    Ok(out)
}

fn resolve_program(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if program.contains('/') {
        return path.is_file().then(|| path.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Encoded-design extraction: every source text the
/// encoder consumed is an input (parallel to
/// `encoded.source_map.source_names`, names must match
/// exactly), plus `encoded:<component>` digesting the
/// artifact (transition system, source map, invariant,
/// props/assumes/covers, contracts, caller sites, method
/// summaries, schedule, ghost/probe ledgers, action
/// faults/programs). The scanner derivation is excluded
/// by name in the notes — it is a re-derivation artifact,
/// and its sources are inputs already. A solver config,
/// when given, wires its inputs into the obligation too.
pub fn extract_encoded_impact(
    name: &str,
    class: &str,
    encoded: &Encoded,
    sources: &[(&str, &[u8])],
    config: Option<&SolverConfig>,
) -> Result<ExtractedImpact, String> {
    let names = &encoded.source_map.source_names;
    if sources.len() != names.len() {
        return Err(format!(
            "impact auto-extraction: obligation `{name}` given {} source \
             texts for {} encoder sources (named refusal; sources are \
             parallel to Encoded::source_map.source_names)",
            sources.len(),
            names.len()
        ));
    }
    for (i, ((given, _), expected)) in sources.iter().zip(names.iter()).enumerate() {
        if given != expected {
            return Err(format!(
                "impact auto-extraction: obligation `{name}` source {i} \
                 named `{given}`, encoder recorded `{expected}` (named \
                 refusal; a mislabelled source would stale the wrong \
                 obligation)",
                name = name
            ));
        }
    }
    let ts = &encoded.ts;
    if ts.name.trim().is_empty() {
        return Err(format!(
            "impact auto-extraction: obligation `{name}` over an encoded \
             design with an empty component name (named refusal)"
        ));
    }
    // Source-map drift refuses instead of misattributing.
    let map = &encoded.source_map;
    for (what, spans, total) in [
        ("step", &map.step_spans, ts.step.len()),
        ("next_state", &map.next_state_spans, ts.next_state.len()),
        ("output", &map.output_spans, ts.outputs.len()),
    ] {
        if spans.len() != total {
            return Err(format!(
                "impact auto-extraction: obligation `{name}` source map \
                 {what} spans {} for {total} entries (named refusal; \
                 drifted source map)",
                spans.len()
            ));
        }
        for span in spans.iter().flatten() {
            if span.source >= names.len() {
                return Err(format!(
                    "impact auto-extraction: obligation `{name}` span \
                     source {} outside {} sources (named refusal)",
                    span.source,
                    names.len()
                ));
            }
        }
    }
    let mut out = ExtractedImpact::default();
    let mut inputs: Vec<String> = Vec::new();
    for (source_name, bytes) in sources {
        out.add_input(ImpactInput::of_bytes(source_name, bytes))?;
        inputs.push(source_name.to_string());
    }
    let artifact = format!(
        "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n\
         {:?}\n{:?}\n{:?}\n{:?}\n{:?}",
        ts,
        map,
        encoded.invariant,
        encoded.props,
        encoded.assumes,
        encoded.covers,
        encoded.contracts,
        encoded.caller_sites,
        encoded.methods,
        encoded.schedule_dag,
        encoded.ghost_leaves,
        encoded.probe_layers,
        encoded.probe_leaves,
        encoded.action_faults,
        encoded.action_programs,
    );
    let artifact_name = format!("encoded:{}", ts.name);
    out.add_input(ImpactInput::new(
        &artifact_name,
        &digest_material(&["encoded-artifact", &ts.name, &artifact]),
    ))?;
    inputs.push(artifact_name);
    if let Some(config) = config {
        let solver = extract_solver_config_impact(config)?;
        inputs.extend(solver.input_names().iter().map(|s| s.to_string()));
        out = out.union(solver)?;
    }
    inputs.sort();
    inputs.dedup();
    let input_refs: Vec<&str> = inputs.iter().map(|s| s.as_str()).collect();
    out.add_obligation(ImpactObligation::new(name, class, &input_refs))?;
    // Provenance notes: which sources actually carry
    // spans, and the synthetic (unspanned) assignment
    // count the artifact digest covers.
    let mut spanned_sources: BTreeSet<usize> = BTreeSet::new();
    let mut synthetic = 0usize;
    for spans in [&map.step_spans, &map.next_state_spans, &map.output_spans] {
        for span in spans {
            match span {
                Some(s) => {
                    spanned_sources.insert(s.source);
                }
                None => synthetic += 1,
            }
        }
    }
    let unspanned: Vec<&str> = names
        .iter()
        .enumerate()
        .filter(|(i, _)| !spanned_sources.contains(i))
        .map(|(_, n)| n.as_str())
        .collect();
    if !unspanned.is_empty() {
        out.note(format!(
            "sources [{}] carry no spans but are inputs anyway: the \
             encoder consumed them (census/spec/contract lowering)",
            unspanned.join(", ")
        ));
    }
    if synthetic > 0 {
        out.note(format!(
            "{synthetic} synthetic encoder assignments carry no span; \
             they are covered by the encoded-artifact digest"
        ));
    }
    out.note(
        "scanner derivation excluded from the encoded-artifact digest; \
         its sources are inputs"
            .to_string(),
    );
    Ok(out)
}

/// Query extraction: the exact SMT-LIB text is the input,
/// plus solver-config inputs when a config is given.
pub fn extract_query_impact(
    name: &str,
    class: &str,
    query: &Query,
    config: Option<&SolverConfig>,
) -> Result<ExtractedImpact, String> {
    let mut out = ExtractedImpact::default();
    let query_name = format!("query:{name}");
    out.add_input(ImpactInput::of_bytes(
        &query_name,
        query.to_smtlib().as_bytes(),
    ))?;
    let mut inputs = vec![query_name];
    if let Some(config) = config {
        let solver = extract_solver_config_impact(config)?;
        inputs.extend(solver.input_names().iter().map(|s| s.to_string()));
        out = out.union(solver)?;
    }
    inputs.sort();
    let input_refs: Vec<&str> = inputs.iter().map(|s| s.as_str()).collect();
    out.add_obligation(ImpactObligation::new(name, class, &input_refs))?;
    Ok(out)
}

/// Certificate extraction: query hash, verdict/policy/
/// notes/Lean hash, and one input per engine leg
/// (program, args, version, verdict, evidence hashes,
/// SAT model). Elapsed time and cache provenance are
/// excluded by name in the notes.
pub fn extract_certificate_impact(
    cert: &ProofCertificate,
) -> Result<ExtractedImpact, String> {
    cert.validate_shape()?;
    let mut out = ExtractedImpact::default();
    let mut inputs: Vec<String> = Vec::new();
    let query_name = format!("certificate-query:{}", cert.name);
    out.add_input(ImpactInput::new(&query_name, &cert.query_sha256))?;
    inputs.push(query_name);
    let cert_name = format!("certificate:{}", cert.name);
    out.add_input(ImpactInput::new(
        &cert_name,
        &digest_material(&[
            "certificate",
            &cert.name,
            cert.verdict.name(),
            &cert.policy,
            cert.lean_sha256.as_deref().unwrap_or(""),
            &cert.notes.join("\n"),
        ]),
    ))?;
    inputs.push(cert_name);
    for leg in &cert.legs {
        let model: Vec<String> = leg
            .model
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let leg_name = format!("solver-leg:{}", leg.engine);
        out.add_input(ImpactInput::new(
            &leg_name,
            &digest_material(&[
                "certificate-leg",
                &leg.engine,
                &leg.program,
                &leg.args.join("\0"),
                &leg.version,
                &leg.verdict,
                leg.proof_format.as_deref().unwrap_or(""),
                leg.proof_sha256.as_deref().unwrap_or(""),
                &model.join("\n"),
                &leg.note,
            ]),
        ))?;
        inputs.push(leg_name);
    }
    inputs.sort();
    let input_refs: Vec<&str> = inputs.iter().map(|s| s.as_str()).collect();
    out.add_obligation(ImpactObligation::new(
        &cert.name,
        "proof-certificate",
        &input_refs,
    ))?;
    out.note(
        "certificate leg elapsed time and cache provenance excluded: \
         they do not change the verdict or its evidence"
            .to_string(),
    );
    Ok(out)
}

/// Signoff extraction: each obligation depends on the
/// ledger entries naming it (kind/owner/status/detail
/// digested) and on its engine legs by name. A ledger
/// entry naming an unknown obligation refuses by name.
/// Engine versions are not in the bundle; the note says
/// so (pair with solver-config or certificate extraction
/// for version identity). Proof-cache stats are excluded.
pub fn extract_signoff_impact(bundle: &SignoffBundle) -> Result<ExtractedImpact, String> {
    let mut out = ExtractedImpact::default();
    let known: BTreeSet<&str> = bundle.obligations.iter().map(|o| o.name.as_str()).collect();
    let mut per_obligation: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in &bundle.ledger {
        let input_name = format!(
            "ledger:{}:{}:{}",
            entry.kind.name(),
            entry.owner,
            entry.name
        );
        out.add_input(ImpactInput::new(
            &input_name,
            &digest_material(&[
                "signoff-ledger",
                entry.kind.name(),
                &entry.owner,
                &entry.name,
                entry.status.name(),
                &entry.detail,
            ]),
        ))?;
        for obligation in &entry.obligations {
            if !known.contains(obligation.as_str()) {
                return Err(format!(
                    "impact auto-extraction: signoff bundle `{}` {} ledger \
                     entry `{}` names unknown obligation `{obligation}` \
                     (named refusal)",
                    bundle.name,
                    entry.kind.name(),
                    entry.name
                ));
            }
            per_obligation
                .entry(obligation.clone())
                .or_default()
                .push(input_name.clone());
        }
    }
    for obligation in &bundle.obligations {
        let mut inputs = per_obligation
            .get(&obligation.name)
            .cloned()
            .unwrap_or_default();
        for engine in &obligation.engines {
            let input_name = format!("solver-engine:{engine}");
            out.add_input(ImpactInput::new(
                &input_name,
                &digest_material(&["signoff-engine", engine]),
            ))?;
            inputs.push(input_name);
        }
        inputs.sort();
        inputs.dedup();
        let input_refs: Vec<&str> = inputs.iter().map(|s| s.as_str()).collect();
        out.add_obligation(ImpactObligation::new(
            &obligation.name,
            &obligation.class,
            &input_refs,
        ))?;
    }
    out.note(
        "signoff engine legs bind engine names only; versions live in \
         solver-config/certificate extraction"
            .to_string(),
    );
    if bundle.proof_cache.is_some() {
        out.note("signoff proof-cache stats excluded from extraction".to_string());
    }
    Ok(out)
}

// ---- Rust file closure --------------------------------

/// Rust file-closure extraction: from entry files under
/// `root`, every file the entries transitively pull in —
/// `mod` declarations (file, `mod.rs`, `#[path]`, inline
/// modules), literal `include!`/`include_str!`/
/// `include_bytes!` paths, `self::`/`super::`/`crate::`
/// use paths resolving to files, and Cargo manifests
/// with their path/workspace dependencies (each path
/// dependency's manifest and `src/lib.rs`/`src/main.rs`
/// join the closure). Input names are root-relative
/// paths. Boundaries are notes, not silence: external
/// use roots, unresolved relative use paths (inline
/// items), and cfg-gated modules with no file present.
/// Structural problems refuse by name: entry escaping
/// the root, missing entry/module/include file,
/// ambiguous `foo.rs` + `foo/mod.rs`, non-literal
/// include path, unparseable Rust, unparseable `include!`
/// fragment.
pub fn extract_rust_file_impact(
    name: &str,
    class: &str,
    root: &Path,
    entries: &[&str],
) -> Result<ExtractedImpact, String> {
    if entries.is_empty() {
        return Err(format!(
            "impact auto-extraction: obligation `{name}` given no entry \
             files (named refusal)"
        ));
    }
    if !root.is_dir() {
        return Err(format!(
            "impact auto-extraction: root {} is not a directory (named refusal)",
            root.display()
        ));
    }
    let mut closure = RustClosure {
        root: root.to_path_buf(),
        inputs: BTreeMap::new(),
        notes: BTreeSet::new(),
        external_roots: BTreeSet::new(),
    };
    // Queue: (root-relative file, crate-root dir if known).
    let mut queue: VecDeque<(PathBuf, Option<PathBuf>)> = VecDeque::new();
    let mut visited: BTreeSet<(PathBuf, Option<PathBuf>)> = BTreeSet::new();
    for entry in entries {
        let rel = normalize_relative(Path::new(entry)).ok_or_else(|| {
            format!(
                "impact auto-extraction: entry `{entry}` is absolute or \
                 escapes the root (named refusal)"
            )
        })?;
        if !root.join(&rel).is_file() {
            return Err(format!(
                "impact auto-extraction: entry file `{entry}` not found \
                 under {} (named refusal)",
                root.display()
            ));
        }
        let crate_root = crate_root_of(&rel);
        queue.push_back((rel, crate_root));
    }
    // The root manifest, when present, is an input and
    // its path/workspace dependencies join the closure.
    let mut manifests: VecDeque<PathBuf> = VecDeque::new();
    if root.join("Cargo.toml").is_file() {
        manifests.push_back(PathBuf::from("Cargo.toml"));
    }
    let mut seen_manifests: BTreeSet<PathBuf> = BTreeSet::new();
    while let Some(manifest) = manifests.pop_front() {
        if !seen_manifests.insert(manifest.clone()) {
            continue;
        }
        let (deps, members) = closure.read_manifest(&manifest)?;
        let base = manifest.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        for dep in deps.into_iter().chain(members) {
            let Some(dir) = normalize_relative(&base.join(&dep)) else {
                closure.notes.insert(format!(
                    "Cargo dependency path `{}` in {} escapes the root; \
                     not extracted (extract it under its own root)",
                    dep.display(),
                    manifest.display()
                ));
                continue;
            };
            let dep_manifest = dir.join("Cargo.toml");
            if root.join(&dep_manifest).is_file() {
                manifests.push_back(dep_manifest);
            } else {
                closure.notes.insert(format!(
                    "Cargo dependency `{}` has no Cargo.toml under the \
                     root; only its sources are extracted",
                    dir.display()
                ));
            }
            for lib in ["src/lib.rs", "src/main.rs"] {
                let rel = dir.join(lib);
                if root.join(&rel).is_file() {
                    queue.push_back((rel.clone(), crate_root_of(&rel)));
                }
            }
        }
    }
    while let Some((rel, crate_root)) = queue.pop_front() {
        if !visited.insert((rel.clone(), crate_root.clone())) {
            continue;
        }
        let found = closure.read_rust_file(&rel, crate_root.as_deref())?;
        for next in found {
            queue.push_back((next, crate_root.clone()));
        }
    }
    if !closure.external_roots.is_empty() {
        closure.notes.insert(format!(
            "external use roots [{}] not extracted: they are outside \
             this root (their versions belong in Cargo.lock / tool \
             inputs)",
            closure
                .external_roots
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut out = ExtractedImpact::default();
    let mut input_names: Vec<String> = Vec::new();
    for (input_name, digest) in &closure.inputs {
        out.add_input(ImpactInput::new(input_name, digest))?;
        input_names.push(input_name.clone());
    }
    input_names.sort();
    let input_refs: Vec<&str> = input_names.iter().map(|s| s.as_str()).collect();
    out.add_obligation(ImpactObligation::new(name, class, &input_refs))?;
    for note in closure.notes {
        out.note(note);
    }
    Ok(out)
}

struct RustClosure {
    root: PathBuf,
    /// Root-relative path (with `/`) -> content digest.
    inputs: BTreeMap<String, String>,
    notes: BTreeSet<String>,
    external_roots: BTreeSet<String>,
}

fn crate_root_of(rel: &Path) -> Option<PathBuf> {
    match rel.file_name().and_then(|n| n.to_str()) {
        Some("lib.rs") | Some("main.rs") => {
            Some(rel.parent().map(|p| p.to_path_buf()).unwrap_or_default())
        }
        _ => None,
    }
}

/// Lexical normalization of a root-relative path: `.`
/// dropped, `..` pops, escaping the root (or an absolute
/// path) is `None`.
fn normalize_relative(path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        return None;
    }
    Some(out)
}

fn rel_name(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

impl RustClosure {
    fn record(&mut self, rel: &Path) -> Result<Vec<u8>, String> {
        let bytes = std::fs::read(self.root.join(rel)).map_err(|e| {
            format!(
                "impact auto-extraction: cannot read {}: {e} (named refusal)",
                rel.display()
            )
        })?;
        self.inputs
            .insert(rel_name(rel), sha256_hex(&bytes));
        Ok(bytes)
    }

    /// Record a Cargo manifest and return its path
    /// dependency dirs + workspace member dirs (relative
    /// to the manifest's directory, as written).
    fn read_manifest(
        &mut self,
        rel: &Path,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
        let bytes = self.record(rel)?;
        let text = String::from_utf8_lossy(&bytes);
        let mut deps = Vec::new();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("");
            // `path = "..."` inside a dependency table or
            // inline table. A `[lib] path =` also matches:
            // including it is conservative, never wrong.
            // `path` as a whole key: start of line or
            // after `{`/`,` in an inline table, so a
            // dependency named e.g. `mypath` cannot match.
            for (pos, _) in line.match_indices("path") {
                let before_ok = pos == 0
                    || matches!(line[..pos].chars().last(), Some(' ' | '\t' | '{' | ','));
                let rest = line[pos + 4..].trim_start();
                if before_ok {
                    if let Some(rest) = rest.strip_prefix('=') {
                        if let Some(value) = quoted(rest.trim()) {
                            deps.push(PathBuf::from(value));
                        }
                    }
                }
            }
        }
        // Workspace members = [ "a", "b/*", ... ], possibly
        // spanning lines; globs expand one level.
        let mut members = Vec::new();
        let members_at = text
            .match_indices("members")
            .map(|(pos, _)| pos)
            .find(|pos| {
                *pos == 0
                    || text[..*pos].ends_with('\n')
                    || text[..*pos].ends_with(' ')
            });
        if let Some(start) = members_at {
            if let Some(open) = text[start..].find('[') {
                let body = &text[start + open + 1..];
                let end = body.find(']').unwrap_or(body.len());
                for value in quoted_all(&body[..end]) {
                    if let Some(prefix) = value.strip_suffix("/*") {
                        let base = rel
                            .parent()
                            .map(|p| p.join(prefix))
                            .unwrap_or_else(|| PathBuf::from(prefix));
                        if let Ok(entries) = std::fs::read_dir(self.root.join(&base)) {
                            let mut dirs: Vec<PathBuf> = entries
                                .flatten()
                                .filter(|e| e.path().is_dir())
                                .map(|e| {
                                    PathBuf::from(prefix).join(e.file_name())
                                })
                                .collect();
                            dirs.sort();
                            members.extend(dirs);
                        }
                    } else {
                        members.push(PathBuf::from(value));
                    }
                }
            }
        }
        Ok((deps, members))
    }

    /// Record one file; for `.rs` files return the
    /// root-relative files it pulls in.
    fn read_rust_file(
        &mut self,
        rel: &Path,
        crate_root: Option<&Path>,
    ) -> Result<Vec<PathBuf>, String> {
        let bytes = self.record(rel)?;
        if rel.extension().and_then(|e| e.to_str()) != Some("rs") {
            return Ok(Vec::new());
        }
        let text = String::from_utf8(bytes).map_err(|_| {
            format!(
                "impact auto-extraction: {} is not UTF-8 Rust source \
                 (named refusal)",
                rel.display()
            )
        })?;
        let file = syn::parse_file(&text).map_err(|e| {
            format!(
                "impact auto-extraction: {} does not parse as Rust: {e} \
                 (named refusal)",
                rel.display()
            )
        })?;
        let mut found = Vec::new();
        let module_dir = module_dir_of(rel);
        self.walk_items(&file.items, rel, &module_dir, crate_root, &mut found)?;
        // include! family anywhere in the file (fn bodies
        // included), via syn's visitor.
        let mut macros = IncludeMacros {
            paths: Vec::new(),
            bad: Vec::new(),
        };
        syn::visit::Visit::visit_file(&mut macros, &file);
        for bad in macros.bad {
            return Err(format!(
                "impact auto-extraction: {}: {bad} (named refusal)",
                rel.display()
            ));
        }
        let parent = rel.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        for (kind, written) in macros.paths {
            let Some(target) = normalize_relative(&parent.join(&written)) else {
                return Err(format!(
                    "impact auto-extraction: {} {kind}! path `{written}` \
                     escapes the root (named refusal; extract it under \
                     its own root)",
                    rel.display()
                ));
            };
            if !self.root.join(&target).is_file() {
                return Err(format!(
                    "impact auto-extraction: {} {kind}! file `{written}` \
                     not found (named refusal)",
                    rel.display()
                ));
            }
            if kind == "include" {
                // The fragment's own dependencies count:
                // it must parse as items to extract them.
                let frag = std::fs::read_to_string(self.root.join(&target))
                    .map_err(|e| {
                        format!(
                            "impact auto-extraction: cannot read {}: {e} \
                             (named refusal)",
                            target.display()
                        )
                    })?;
                if syn::parse_file(&frag).is_err() {
                    return Err(format!(
                        "impact auto-extraction: include! fragment {} \
                         does not parse as Rust items; its dependencies \
                         cannot be extracted (named refusal)",
                        target.display()
                    ));
                }
            }
            found.push(target);
        }
        Ok(found)
    }

    fn walk_items(
        &mut self,
        items: &[syn::Item],
        file_rel: &Path,
        module_dir: &Path,
        crate_root: Option<&Path>,
        found: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        for item in items {
            match item {
                syn::Item::Mod(module) => {
                    let path_attr = path_attribute(&module.attrs);
                    if let Some((_, inner)) = &module.content {
                        let inner_dir = match &path_attr {
                            Some(written) => normalize_relative(
                                &module_dir.join(written),
                            )
                            .ok_or_else(|| {
                                format!(
                                    "impact auto-extraction: {} #[path] \
                                     `{written}` escapes the root (named \
                                     refusal)",
                                    file_rel.display()
                                )
                            })?,
                            None => module_dir.join(module.ident.to_string()),
                        };
                        self.walk_items(inner, file_rel, &inner_dir, crate_root, found)?;
                    } else if let Some(written) = path_attr {
                        let target = normalize_relative(&module_dir.join(&written))
                            .ok_or_else(|| {
                                format!(
                                    "impact auto-extraction: {} #[path] \
                                     `{written}` escapes the root (named \
                                     refusal)",
                                    file_rel.display()
                                )
                            })?;
                        if !self.root.join(&target).is_file() {
                            return Err(format!(
                                "impact auto-extraction: {} mod {} \
                                 #[path] file `{written}` not found \
                                 (named refusal)",
                                file_rel.display(),
                                module.ident
                            ));
                        }
                        found.push(target);
                    } else {
                        let ident = module.ident.to_string();
                        let flat = module_dir.join(format!("{ident}.rs"));
                        let nested = module_dir.join(&ident).join("mod.rs");
                        match (
                            self.root.join(&flat).is_file(),
                            self.root.join(&nested).is_file(),
                        ) {
                            (true, true) => {
                                return Err(format!(
                                    "impact auto-extraction: {} mod {ident} \
                                     is ambiguous: both {} and {} exist \
                                     (named refusal)",
                                    file_rel.display(),
                                    flat.display(),
                                    nested.display()
                                ));
                            }
                            (true, false) => found.push(flat),
                            (false, true) => found.push(nested),
                            (false, false) => {
                                if has_cfg(&module.attrs) {
                                    self.notes.insert(format!(
                                        "cfg-gated mod {ident} in {} has \
                                         no file in this checkout; not \
                                         extracted",
                                        file_rel.display()
                                    ));
                                } else {
                                    return Err(format!(
                                        "impact auto-extraction: {} mod \
                                         {ident} file not found (tried {} \
                                         and {}; named refusal)",
                                        file_rel.display(),
                                        flat.display(),
                                        nested.display()
                                    ));
                                }
                            }
                        }
                    }
                }
                syn::Item::Use(item_use) => {
                    let mut paths = Vec::new();
                    flatten_use(&item_use.tree, &mut Vec::new(), &mut paths);
                    for segments in paths {
                        self.resolve_use(
                            &segments,
                            file_rel,
                            module_dir,
                            crate_root,
                            found,
                        );
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn resolve_use(
        &mut self,
        segments: &[String],
        file_rel: &Path,
        module_dir: &Path,
        crate_root: Option<&Path>,
        found: &mut Vec<PathBuf>,
    ) {
        let Some(first) = segments.first() else {
            return;
        };
        let (base, rest): (PathBuf, &[String]) = match first.as_str() {
            "self" => (module_dir.to_path_buf(), &segments[1..]),
            "super" => {
                // Each leading `super` climbs one module
                // directory from the current module dir.
                let mut base = module_dir.to_path_buf();
                let mut rest = &segments[..];
                while rest.first().map(|s| s.as_str()) == Some("super") {
                    base.pop();
                    rest = &rest[1..];
                }
                (base, rest)
            }
            "crate" => match crate_root {
                Some(root) => (root.to_path_buf(), &segments[1..]),
                None => {
                    self.notes.insert(format!(
                        "crate:: use in {} not extracted: entry is not a \
                         crate root (lib.rs/main.rs), so the crate's \
                         module tree is not known here",
                        file_rel.display()
                    ));
                    return;
                }
            },
            other => {
                self.external_roots.insert(other.to_string());
                return;
            }
        };
        // Longest prefix of `rest` that names a module file.
        for len in (1..=rest.len()).rev() {
            let mut stem = base.clone();
            for segment in &rest[..len] {
                stem.push(segment);
            }
            let flat = stem.with_extension("rs");
            let nested = stem.join("mod.rs");
            if self.root.join(&flat).is_file() {
                found.push(flat);
                return;
            }
            if self.root.join(&nested).is_file() {
                found.push(nested);
                return;
            }
        }
        if !rest.is_empty() {
            self.notes.insert(format!(
                "use {} in {} resolves to no module file (inline item \
                 or re-export); the containing file is already an input",
                segments.join("::"),
                file_rel.display()
            ));
        }
    }
}

/// Directory a file's child modules live in: `foo.rs`
/// children in `foo/`, `foo/mod.rs`/`lib.rs`/`main.rs`
/// children beside the file.
fn module_dir_of(rel: &Path) -> PathBuf {
    let parent = rel.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    match rel.file_stem().and_then(|s| s.to_str()) {
        Some("mod") | Some("lib") | Some("main") => parent,
        Some(stem) => parent.join(stem),
        None => parent,
    }
}

fn path_attribute(attrs: &[syn::Attribute]) -> Option<String> {
    for attr in attrs {
        if attr.path().is_ident("path") {
            if let syn::Meta::NameValue(meta) = &attr.meta {
                if let syn::Expr::Lit(expr) = &meta.value {
                    if let syn::Lit::Str(value) = &expr.lit {
                        return Some(value.value());
                    }
                }
            }
        }
        // #[cfg_attr(..., path = "...")] — conservative:
        // the file joins the closure whether or not the
        // cfg holds in this build.
        if attr.path().is_ident("cfg_attr") {
            let tokens = attr.to_token_stream_string();
            if let Some(pos) = tokens.find("path") {
                if let Some(value) = quoted(tokens[pos..].trim_start_matches("path").trim_start_matches([' ', '='])) {
                    return Some(value);
                }
            }
        }
    }
    None
}

trait TokenString {
    fn to_token_stream_string(&self) -> String;
}
impl TokenString for syn::Attribute {
    fn to_token_stream_string(&self) -> String {
        use quote::ToTokens;
        self.meta.to_token_stream().to_string()
    }
}

fn has_cfg(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .any(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
}

fn flatten_use(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    out: &mut Vec<Vec<String>>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            flatten_use(&path.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            let mut full = prefix.clone();
            full.push(name.ident.to_string());
            out.push(full);
        }
        syn::UseTree::Rename(rename) => {
            let mut full = prefix.clone();
            full.push(rename.ident.to_string());
            out.push(full);
        }
        syn::UseTree::Glob(_) => out.push(prefix.clone()),
        syn::UseTree::Group(group) => {
            for item in &group.items {
                flatten_use(item, prefix, out);
            }
        }
    }
}

struct IncludeMacros {
    paths: Vec<(&'static str, String)>,
    bad: Vec<String>,
}

impl<'ast> syn::visit::Visit<'ast> for IncludeMacros {
    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        let kind = node
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default();
        let kind: Option<&'static str> = match kind.as_str() {
            "include" => Some("include"),
            "include_str" => Some("include_str"),
            "include_bytes" => Some("include_bytes"),
            _ => None,
        };
        if let Some(kind) = kind {
            match syn::parse2::<syn::LitStr>(node.tokens.clone()) {
                Ok(lit) => self.paths.push((kind, lit.value())),
                Err(_) => self.bad.push(format!(
                    "{kind}! with a non-literal path cannot be extracted"
                )),
            }
        }
        syn::visit::visit_macro(self, node);
    }
}

fn quoted(text: &str) -> Option<String> {
    let text = text.trim();
    let inner = text.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

fn quoted_all(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        match after.find('"') {
            Some(end) => {
                out.push(after[..end].to_string());
                rest = &after[end + 1..];
            }
            None => break,
        }
    }
    out
}
