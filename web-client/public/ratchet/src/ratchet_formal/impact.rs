//! Formal regression impact selection: given a manifest of
//! named inputs (source files, specs, solver configuration,
//! tool versions — anything whose content a verdict depends
//! on, identified by a content digest), obligations that
//! depend on those inputs (directly or through other
//! obligations), and verdicts recorded against the input
//! fingerprint at discharge time, select exactly the
//! obligations a change affects.
//!
//! The proof cache answers "this exact query was discharged
//! before"; it cannot answer "the design changed, which
//! verdicts are stale". This module is that answer:
//! `select` diffs current input digests against the
//! manifest and partitions obligations into
//! - affected: a transitive input changed or was removed,
//!   no verdict was recorded, or the recorded fingerprint
//!   no longer matches — the verdict (if any) is stale and
//!   the obligation must be re-discharged;
//! - carry-forward: every transitive input is byte-identical
//!   and the recorded fingerprint matches, so the verdict
//!   stands without re-running.
//!
//! Selection is exact, not heuristic: an obligation is
//! affected iff its transitive input closure intersects the
//! changed/removed set, it has no recorded verdict, or its
//! fingerprint drifted (definition edited under the same
//! inputs). Added inputs that no obligation references are
//! reported, never silently ignored — wiring a new input
//! into an obligation is the caller's explicit act, and
//! until then it selects nothing. Unknown dependencies,
//! dependency cycles, duplicates and empty names refuse by
//! name. The manifest is data: `to_json`/`from_json`
//! (schema `ratchet.regression-impact/1`, hand-rolled, no
//! new dependencies) so a CI job can persist it between
//! runs and diff the next checkout against it.

use crate::cert::sha256_hex;
use std::collections::{BTreeMap, BTreeSet};

/// One named input and the digest of its content at
/// manifest time. The digest is opaque (sha256 of file
/// bytes via `of_bytes`/`of_file`, a git blob id, a tool
/// version string): selection only compares equality, and
/// the fingerprint hashes the digest, never the content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImpactInput {
    pub name: String,
    pub digest: String,
}

impl ImpactInput {
    pub fn new(name: &str, digest: &str) -> ImpactInput {
        assert!(
            !name.trim().is_empty(),
            "regression impact: input with empty name (named refusal)"
        );
        assert!(
            !digest.trim().is_empty(),
            "regression impact: input `{name}` with empty digest (named refusal)"
        );
        ImpactInput {
            name: name.to_string(),
            digest: digest.to_string(),
        }
    }
    /// Digest = sha256 of the exact bytes.
    pub fn of_bytes(name: &str, bytes: &[u8]) -> ImpactInput {
        ImpactInput::new(name, &sha256_hex(bytes))
    }
    /// Digest = sha256 of the file's exact bytes. A missing
    /// or unreadable file is a named error, never an empty
    /// digest that would compare equal to another absence.
    pub fn of_file(name: &str, path: &std::path::Path) -> Result<ImpactInput, String> {
        let bytes = std::fs::read(path).map_err(|e| {
            format!(
                "regression impact: input `{name}` cannot read {}: {e} (named refusal)",
                path.display()
            )
        })?;
        Ok(ImpactInput::of_bytes(name, &bytes))
    }
}

/// One formal obligation and what it depends on: input
/// names directly, and other obligations whose verdicts it
/// builds on (composition, register-map pairs over a
/// refinement proof, a closure leg over a covergroup
/// definition). Dependency is transitive for selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImpactObligation {
    pub name: String,
    pub class: String,
    pub inputs: Vec<String>,
    pub depends_on: Vec<String>,
}

impl ImpactObligation {
    pub fn new(name: &str, class: &str, inputs: &[&str]) -> ImpactObligation {
        assert!(
            !name.trim().is_empty(),
            "regression impact: obligation with empty name (named refusal)"
        );
        assert!(
            !class.trim().is_empty(),
            "regression impact: obligation `{name}` with empty class (named refusal)"
        );
        ImpactObligation {
            name: name.to_string(),
            class: class.to_string(),
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
            depends_on: Vec::new(),
        }
    }
    pub fn depends_on(mut self, obligations: &[&str]) -> ImpactObligation {
        self.depends_on = obligations.iter().map(|s| s.to_string()).collect();
        self
    }
}

/// A verdict recorded at discharge time, bound to the
/// obligation fingerprint (definition + transitive input
/// digests) it was discharged under. A verdict whose
/// fingerprint no longer matches is stale by construction,
/// even if the caller forgot to diff inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedVerdict {
    pub obligation: String,
    pub status: String,
    pub fingerprint: String,
}

/// The persisted regression state: inputs, obligations,
/// recorded verdicts.
#[derive(Clone, Debug)]
pub struct RegressionManifest {
    pub name: String,
    pub inputs: Vec<ImpactInput>,
    pub obligations: Vec<ImpactObligation>,
    pub verdicts: Vec<RecordedVerdict>,
}

/// One affected obligation and every reason it was
/// selected, so a re-run list is auditable, not just named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AffectedObligation {
    pub name: String,
    pub reasons: Vec<String>,
}

/// The partition `select` computes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImpactSelection {
    pub changed_inputs: Vec<String>,
    pub removed_inputs: Vec<String>,
    /// Current inputs the manifest does not know. Reported
    /// (a new file may need wiring into an obligation) but
    /// select nothing until an obligation references them.
    pub added_inputs: Vec<String>,
    pub affected: Vec<AffectedObligation>,
    /// Obligations whose recorded verdict stands.
    pub carry_forward: Vec<String>,
    /// Recorded verdicts that are stale (subset of affected
    /// that had a verdict): these must not sign off.
    pub stale_verdicts: Vec<String>,
}

impl ImpactSelection {
    pub fn affected_names(&self) -> Vec<&str> {
        self.affected.iter().map(|a| a.name.as_str()).collect()
    }
    /// Nothing to re-run: every obligation carries forward.
    pub fn all_carry_forward(&self) -> bool {
        self.affected.is_empty()
    }
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "regression impact: {} changed, {} removed, {} added inputs; \
             {} affected, {} carry-forward, {} stale verdicts\n",
            self.changed_inputs.len(),
            self.removed_inputs.len(),
            self.added_inputs.len(),
            self.affected.len(),
            self.carry_forward.len(),
            self.stale_verdicts.len()
        ));
        for a in &self.affected {
            out.push_str(&format!("  rerun {}: {}\n", a.name, a.reasons.join("; ")));
        }
        for name in &self.carry_forward {
            out.push_str(&format!("  carry {name}\n"));
        }
        for name in &self.added_inputs {
            out.push_str(&format!(
                "  added input {name} (unreferenced; selects nothing until wired)\n"
            ));
        }
        out
    }
}

impl RegressionManifest {
    pub fn new(name: &str) -> RegressionManifest {
        assert!(
            !name.trim().is_empty(),
            "regression impact: empty manifest name (named refusal)"
        );
        RegressionManifest {
            name: name.to_string(),
            inputs: Vec::new(),
            obligations: Vec::new(),
            verdicts: Vec::new(),
        }
    }

    pub fn add_input(&mut self, input: ImpactInput) -> &mut Self {
        assert!(
            !self.inputs.iter().any(|i| i.name == input.name),
            "regression impact manifest `{}`: duplicate input `{}` (named refusal)",
            self.name,
            input.name
        );
        self.inputs.push(input);
        self
    }

    pub fn add_obligation(&mut self, obligation: ImpactObligation) -> &mut Self {
        assert!(
            !self.obligations.iter().any(|o| o.name == obligation.name),
            "regression impact manifest `{}`: duplicate obligation `{}` (named refusal)",
            self.name,
            obligation.name
        );
        self.obligations.push(obligation);
        self
    }

    /// Structural validity: every referenced input and
    /// obligation exists, no dependency cycles, verdicts
    /// name known obligations exactly once. Selection
    /// refuses an invalid manifest by name rather than
    /// guessing at a dangling reference.
    pub fn validate(&self) -> Result<(), String> {
        let inputs: BTreeSet<&str> = self.inputs.iter().map(|i| i.name.as_str()).collect();
        if inputs.len() != self.inputs.len() {
            return Err(format!(
                "regression impact manifest `{}`: duplicate input name (named refusal)",
                self.name
            ));
        }
        let obligations: BTreeMap<&str, &ImpactObligation> = self
            .obligations
            .iter()
            .map(|o| (o.name.as_str(), o))
            .collect();
        if obligations.len() != self.obligations.len() {
            return Err(format!(
                "regression impact manifest `{}`: duplicate obligation name (named refusal)",
                self.name
            ));
        }
        for o in &self.obligations {
            for input in &o.inputs {
                if !inputs.contains(input.as_str()) {
                    return Err(format!(
                        "regression impact manifest `{}`: obligation `{}` depends on \
                         unknown input `{input}` (named refusal)",
                        self.name, o.name
                    ));
                }
            }
            for dep in &o.depends_on {
                if !obligations.contains_key(dep.as_str()) {
                    return Err(format!(
                        "regression impact manifest `{}`: obligation `{}` depends on \
                         unknown obligation `{dep}` (named refusal)",
                        self.name, o.name
                    ));
                }
                if dep == &o.name {
                    return Err(format!(
                        "regression impact manifest `{}`: obligation `{}` depends on \
                         itself (named refusal)",
                        self.name, o.name
                    ));
                }
            }
        }
        // Cycle check by DFS colouring.
        fn visit<'a>(
            name: &'a str,
            obligations: &BTreeMap<&'a str, &'a ImpactObligation>,
            state: &mut BTreeMap<&'a str, u8>,
            manifest: &str,
        ) -> Result<(), String> {
            match state.get(name) {
                Some(2) => return Ok(()),
                Some(1) => {
                    return Err(format!(
                        "regression impact manifest `{manifest}`: dependency cycle \
                         through obligation `{name}` (named refusal)"
                    ))
                }
                _ => {}
            }
            state.insert(name, 1);
            for dep in &obligations[name].depends_on {
                visit(dep, obligations, state, manifest)?;
            }
            state.insert(name, 2);
            Ok(())
        }
        let mut state = BTreeMap::new();
        for o in &self.obligations {
            visit(&o.name, &obligations, &mut state, &self.name)?;
        }
        let mut seen = BTreeSet::new();
        for v in &self.verdicts {
            if !obligations.contains_key(v.obligation.as_str()) {
                return Err(format!(
                    "regression impact manifest `{}`: verdict for unknown obligation \
                     `{}` (named refusal)",
                    self.name, v.obligation
                ));
            }
            if !seen.insert(v.obligation.as_str()) {
                return Err(format!(
                    "regression impact manifest `{}`: duplicate verdict for obligation \
                     `{}` (named refusal)",
                    self.name, v.obligation
                ));
            }
            if v.status.trim().is_empty() || v.fingerprint.trim().is_empty() {
                return Err(format!(
                    "regression impact manifest `{}`: verdict for obligation `{}` \
                     with empty status or fingerprint (named refusal)",
                    self.name, v.obligation
                ));
            }
        }
        Ok(())
    }

    fn obligation(&self, name: &str) -> Option<&ImpactObligation> {
        self.obligations.iter().find(|o| o.name == name)
    }

    /// Transitive input closure of an obligation.
    pub fn input_closure(&self, obligation: &str) -> Result<BTreeSet<String>, String> {
        self.validate()?;
        if self.obligation(obligation).is_none() {
            return Err(format!(
                "regression impact manifest `{}`: unknown obligation `{obligation}` \
                 (named refusal)",
                self.name
            ));
        }
        let mut out = BTreeSet::new();
        let mut stack = vec![obligation.to_string()];
        let mut seen = BTreeSet::new();
        while let Some(name) = stack.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            let o = self.obligation(&name).expect("validated");
            for input in &o.inputs {
                out.insert(input.clone());
            }
            for dep in &o.depends_on {
                stack.push(dep.clone());
            }
        }
        Ok(out)
    }

    fn fingerprint_with(
        &self,
        obligation: &str,
        digests: &BTreeMap<String, String>,
        memo: &mut BTreeMap<String, String>,
    ) -> Result<String, String> {
        if let Some(fp) = memo.get(obligation) {
            return Ok(fp.clone());
        }
        let o = self.obligation(obligation).ok_or_else(|| {
            format!(
                "regression impact manifest `{}`: unknown obligation `{obligation}` \
                 (named refusal)",
                self.name
            )
        })?;
        let mut material = String::new();
        material.push_str("ratchet.regression-impact/1\n");
        material.push_str(&format!("obligation\0{}\0{}\n", o.name, o.class));
        let mut inputs: Vec<&String> = o.inputs.iter().collect();
        inputs.sort();
        inputs.dedup();
        for input in inputs {
            let digest = digests.get(input).ok_or_else(|| {
                format!(
                    "regression impact manifest `{}`: obligation `{}` input `{input}` \
                     has no current digest (removed input; named refusal)",
                    self.name, o.name
                )
            })?;
            material.push_str(&format!("input\0{input}\0{digest}\n"));
        }
        let mut deps: Vec<&String> = o.depends_on.iter().collect();
        deps.sort();
        deps.dedup();
        for dep in deps {
            let dep_fp = self.fingerprint_with(dep, digests, memo)?;
            material.push_str(&format!("depends\0{dep}\0{dep_fp}\n"));
        }
        let fp = sha256_hex(material.as_bytes());
        memo.insert(obligation.to_string(), fp.clone());
        Ok(fp)
    }

    /// Fingerprint of an obligation under the manifest's
    /// own input digests: definition (name, class, direct
    /// inputs, dependencies) plus every transitive input
    /// digest, through dependency fingerprints.
    pub fn fingerprint(&self, obligation: &str) -> Result<String, String> {
        self.validate()?;
        let digests: BTreeMap<String, String> = self
            .inputs
            .iter()
            .map(|i| (i.name.clone(), i.digest.clone()))
            .collect();
        self.fingerprint_with(obligation, &digests, &mut BTreeMap::new())
    }

    /// Record (or replace) the verdict for an obligation,
    /// bound to its current fingerprint. Re-recording after
    /// a re-run is the normal flow; the old fingerprint is
    /// gone, not merged.
    pub fn record_verdict(&mut self, obligation: &str, status: &str) -> Result<(), String> {
        assert!(
            !status.trim().is_empty(),
            "regression impact manifest `{}`: verdict for `{obligation}` with empty \
             status (named refusal)",
            self.name
        );
        let fingerprint = self.fingerprint(obligation)?;
        self.verdicts.retain(|v| v.obligation != obligation);
        self.verdicts.push(RecordedVerdict {
            obligation: obligation.to_string(),
            status: status.to_string(),
            fingerprint,
        });
        Ok(())
    }

    /// Diff current input digests against the manifest and
    /// partition obligations into affected / carry-forward.
    /// Current inputs are the caller's fresh digest list
    /// (same names); duplicates refuse by name.
    pub fn select(&self, current: &[ImpactInput]) -> Result<ImpactSelection, String> {
        self.validate()?;
        let mut current_map: BTreeMap<String, String> = BTreeMap::new();
        for input in current {
            if current_map
                .insert(input.name.clone(), input.digest.clone())
                .is_some()
            {
                return Err(format!(
                    "regression impact manifest `{}`: duplicate current input `{}` \
                     (named refusal)",
                    self.name, input.name
                ));
            }
        }
        let manifest_map: BTreeMap<String, String> = self
            .inputs
            .iter()
            .map(|i| (i.name.clone(), i.digest.clone()))
            .collect();
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        for (name, digest) in &manifest_map {
            match current_map.get(name) {
                None => removed.push(name.clone()),
                Some(now) if now != digest => changed.push(name.clone()),
                _ => {}
            }
        }
        let added: Vec<String> = current_map
            .keys()
            .filter(|name| !manifest_map.contains_key(*name))
            .cloned()
            .collect();
        // Affected fixpoint in dependency order: reasons
        // name the touched inputs in the closure, affected
        // dependencies, missing verdict, fingerprint drift.
        let mut affected: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut carry_forward = Vec::new();
        let mut stale_verdicts = Vec::new();
        let mut memo: BTreeMap<String, String> = BTreeMap::new();
        // Dependency order (deps first) so an affected
        // dependency is known when its dependents are judged,
        // regardless of manifest insertion order.
        let mut order: Vec<&ImpactObligation> = Vec::new();
        let mut placed: BTreeSet<&str> = BTreeSet::new();
        fn place<'a>(
            o: &'a ImpactObligation,
            manifest: &'a RegressionManifest,
            placed: &mut BTreeSet<&'a str>,
            order: &mut Vec<&'a ImpactObligation>,
        ) {
            if !placed.insert(o.name.as_str()) {
                return;
            }
            for dep in &o.depends_on {
                if let Some(d) = manifest.obligation(dep) {
                    place(d, manifest, placed, order);
                }
            }
            order.push(o);
        }
        for o in &self.obligations {
            place(o, self, &mut placed, &mut order);
        }
        for o in order {
            let closure = self.input_closure(&o.name)?;
            let mut reasons: Vec<String> = Vec::new();
            for input in &closure {
                if changed.contains(input) {
                    reasons.push(format!("input `{input}` changed"));
                } else if removed.contains(input) {
                    reasons.push(format!("input `{input}` removed"));
                }
            }
            for dep in &o.depends_on {
                if affected.contains_key(dep) {
                    reasons.push(format!("depends on affected obligation `{dep}`"));
                }
            }
            let verdict = self.verdicts.iter().find(|v| v.obligation == o.name);
            match verdict {
                None => reasons.push("no recorded verdict".to_string()),
                Some(v) => {
                    // Fingerprint under current digests; a
                    // removed closure input makes it
                    // uncomputable, which is itself stale.
                    match self.fingerprint_with(&o.name, &current_map, &mut memo) {
                        Ok(now) if now == v.fingerprint => {}
                        Ok(_) => {
                            if reasons.is_empty() {
                                reasons.push(
                                    "verdict fingerprint stale (definition or digest drift)"
                                        .to_string(),
                                );
                            }
                        }
                        Err(_) => {
                            if reasons.is_empty() {
                                reasons.push(
                                    "verdict fingerprint uncomputable under current inputs"
                                        .to_string(),
                                );
                            }
                        }
                    }
                }
            }
            if reasons.is_empty() {
                carry_forward.push(o.name.clone());
            } else {
                if verdict.is_some() {
                    stale_verdicts.push(o.name.clone());
                }
                affected.insert(o.name.clone(), reasons);
            }
        }
        carry_forward.sort();
        stale_verdicts.sort();
        Ok(ImpactSelection {
            changed_inputs: changed,
            removed_inputs: removed,
            added_inputs: added,
            affected: affected
                .into_iter()
                .map(|(name, reasons)| AffectedObligation { name, reasons })
                .collect(),
            carry_forward,
            stale_verdicts,
        })
    }

    /// Advance the manifest to current inputs after the
    /// affected obligations have been re-discharged and
    /// their verdicts re-recorded: replace input digests,
    /// drop removed inputs that no obligation references
    /// (a still-referenced removed input refuses by name —
    /// deleting a depended-on input is a manifest edit,
    /// not an advance), add new inputs.
    pub fn advance(&mut self, current: &[ImpactInput]) -> Result<(), String> {
        self.validate()?;
        let selection = self.select(current)?;
        let referenced: BTreeSet<String> = self
            .obligations
            .iter()
            .flat_map(|o| o.inputs.iter().cloned())
            .collect();
        for name in &selection.removed_inputs {
            if referenced.contains(name) {
                return Err(format!(
                    "regression impact manifest `{}`: cannot advance, removed input \
                     `{name}` is still referenced by an obligation (named refusal; \
                     edit the manifest explicitly)",
                    self.name
                ));
            }
        }
        self.inputs = current.to_vec();
        self.validate()
    }

    pub fn to_json(&self) -> String {
        fn q(s: &str) -> String {
            let mut out = String::from("\"");
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        fn arr(items: &[String]) -> String {
            let inner: Vec<String> = items.iter().map(|s| q(s)).collect();
            format!("[{}]", inner.join(","))
        }
        let inputs: Vec<String> = self
            .inputs
            .iter()
            .map(|i| format!("{{\"name\":{},\"digest\":{}}}", q(&i.name), q(&i.digest)))
            .collect();
        let obligations: Vec<String> = self
            .obligations
            .iter()
            .map(|o| {
                format!(
                    "{{\"name\":{},\"class\":{},\"inputs\":{},\"depends_on\":{}}}",
                    q(&o.name),
                    q(&o.class),
                    arr(&o.inputs),
                    arr(&o.depends_on)
                )
            })
            .collect();
        let verdicts: Vec<String> = self
            .verdicts
            .iter()
            .map(|v| {
                format!(
                    "{{\"obligation\":{},\"status\":{},\"fingerprint\":{}}}",
                    q(&v.obligation),
                    q(&v.status),
                    q(&v.fingerprint)
                )
            })
            .collect();
        format!(
            "{{\"schema\":\"ratchet.regression-impact/1\",\"name\":{},\"inputs\":[{}],\
             \"obligations\":[{}],\"verdicts\":[{}]}}",
            q(&self.name),
            inputs.join(","),
            obligations.join(","),
            verdicts.join(",")
        )
    }

    /// Parse a manifest written by `to_json`. Wrong schema,
    /// unknown/missing fields and an invalid manifest
    /// refuse by name; nothing is partially imported.
    pub fn from_json(text: &str) -> Result<RegressionManifest, String> {
        let root = parse_json(text)?;
        let obj = as_obj(&root, "manifest")?;
        check_keys(
            obj,
            &["schema", "name", "inputs", "obligations", "verdicts"],
            "manifest",
        )?;
        let schema = as_str(get(obj, "schema")?, "schema")?;
        if schema != "ratchet.regression-impact/1" {
            return Err(format!(
                "regression impact manifest: unsupported schema `{schema}` \
                 (expected ratchet.regression-impact/1; named refusal)"
            ));
        }
        let mut manifest = RegressionManifest::new(as_str(get(obj, "name")?, "name")?);
        for item in as_arr(get(obj, "inputs")?, "inputs")? {
            let o = as_obj(item, "input")?;
            check_keys(o, &["name", "digest"], "input")?;
            manifest.add_input(ImpactInput::new(
                as_str(get(o, "name")?, "input.name")?,
                as_str(get(o, "digest")?, "input.digest")?,
            ));
        }
        for item in as_arr(get(obj, "obligations")?, "obligations")? {
            let o = as_obj(item, "obligation")?;
            check_keys(o, &["name", "class", "inputs", "depends_on"], "obligation")?;
            let inputs = as_str_arr(get(o, "inputs")?, "obligation.inputs")?;
            let deps = as_str_arr(get(o, "depends_on")?, "obligation.depends_on")?;
            let input_refs: Vec<&str> = inputs.iter().map(|s| s.as_str()).collect();
            let dep_refs: Vec<&str> = deps.iter().map(|s| s.as_str()).collect();
            manifest.add_obligation(
                ImpactObligation::new(
                    as_str(get(o, "name")?, "obligation.name")?,
                    as_str(get(o, "class")?, "obligation.class")?,
                    &input_refs,
                )
                .depends_on(&dep_refs),
            );
        }
        for item in as_arr(get(obj, "verdicts")?, "verdicts")? {
            let o = as_obj(item, "verdict")?;
            check_keys(o, &["obligation", "status", "fingerprint"], "verdict")?;
            manifest.verdicts.push(RecordedVerdict {
                obligation: as_str(get(o, "obligation")?, "verdict.obligation")?.to_string(),
                status: as_str(get(o, "status")?, "verdict.status")?.to_string(),
                fingerprint: as_str(get(o, "fingerprint")?, "verdict.fingerprint")?.to_string(),
            });
        }
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn export_json_to(&self, path: &std::path::Path) -> Result<(), String> {
        std::fs::write(path, self.to_json()).map_err(|e| {
            format!(
                "regression impact manifest `{}`: cannot write {}: {e}",
                self.name,
                path.display()
            )
        })
    }
}

// ---- minimal JSON reader (objects/arrays/strings only;
// the manifest schema has no numbers/booleans/null, and
// anything else refuses by name instead of being coerced)

enum Json {
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

fn as_obj<'a>(v: &'a Json, what: &str) -> Result<&'a [(String, Json)], String> {
    match v {
        Json::Obj(o) => Ok(o),
        _ => Err(format!(
            "regression impact manifest: {what} is not an object (named refusal)"
        )),
    }
}
fn as_arr<'a>(v: &'a Json, what: &str) -> Result<&'a [Json], String> {
    match v {
        Json::Arr(a) => Ok(a),
        _ => Err(format!(
            "regression impact manifest: {what} is not an array (named refusal)"
        )),
    }
}
fn as_str<'a>(v: &'a Json, what: &str) -> Result<&'a str, String> {
    match v {
        Json::Str(s) => Ok(s),
        _ => Err(format!(
            "regression impact manifest: {what} is not a string (named refusal)"
        )),
    }
}
fn as_str_arr(v: &Json, what: &str) -> Result<Vec<String>, String> {
    as_arr(v, what)?
        .iter()
        .map(|item| as_str(item, what).map(|s| s.to_string()))
        .collect()
}
fn get<'a>(obj: &'a [(String, Json)], key: &str) -> Result<&'a Json, String> {
    obj.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .ok_or_else(|| format!("regression impact manifest: missing field `{key}` (named refusal)"))
}
fn check_keys(obj: &[(String, Json)], allowed: &[&str], what: &str) -> Result<(), String> {
    for (k, _) in obj {
        if !allowed.contains(&k.as_str()) {
            return Err(format!(
                "regression impact manifest: unknown field `{k}` in {what} (named refusal)"
            ));
        }
    }
    let mut seen = BTreeSet::new();
    for (k, _) in obj {
        if !seen.insert(k.as_str()) {
            return Err(format!(
                "regression impact manifest: duplicate field `{k}` in {what} (named refusal)"
            ));
        }
    }
    Ok(())
}

fn parse_json(text: &str) -> Result<Json, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut pos = 0usize;
    fn ws(chars: &[char], pos: &mut usize) {
        while *pos < chars.len() && chars[*pos].is_whitespace() {
            *pos += 1;
        }
    }
    fn value(chars: &[char], pos: &mut usize) -> Result<Json, String> {
        ws(chars, pos);
        match chars.get(*pos) {
            Some('"') => Ok(Json::Str(string(chars, pos)?)),
            Some('[') => {
                *pos += 1;
                let mut items = Vec::new();
                ws(chars, pos);
                if chars.get(*pos) == Some(&']') {
                    *pos += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    items.push(value(chars, pos)?);
                    ws(chars, pos);
                    match chars.get(*pos) {
                        Some(',') => *pos += 1,
                        Some(']') => {
                            *pos += 1;
                            return Ok(Json::Arr(items));
                        }
                        other => {
                            return Err(format!(
                                "regression impact manifest: expected `,` or `]` in array, \
                                 found {other:?} (named refusal)"
                            ))
                        }
                    }
                }
            }
            Some('{') => {
                *pos += 1;
                let mut fields = Vec::new();
                ws(chars, pos);
                if chars.get(*pos) == Some(&'}') {
                    *pos += 1;
                    return Ok(Json::Obj(fields));
                }
                loop {
                    ws(chars, pos);
                    let key = string(chars, pos)?;
                    ws(chars, pos);
                    if chars.get(*pos) != Some(&':') {
                        return Err("regression impact manifest: expected `:` in object \
                             (named refusal)"
                            .to_string());
                    }
                    *pos += 1;
                    let v = value(chars, pos)?;
                    fields.push((key, v));
                    ws(chars, pos);
                    match chars.get(*pos) {
                        Some(',') => *pos += 1,
                        Some('}') => {
                            *pos += 0;
                            *pos += 1;
                            return Ok(Json::Obj(fields));
                        }
                        other => {
                            return Err(format!(
                                "regression impact manifest: expected `,` or `}}` in \
                                 object, found {other:?} (named refusal)"
                            ))
                        }
                    }
                }
            }
            other => Err(format!(
                "regression impact manifest: unsupported JSON value {other:?} \
                 (schema carries strings/arrays/objects only; named refusal)"
            )),
        }
    }
    fn string(chars: &[char], pos: &mut usize) -> Result<String, String> {
        ws(chars, pos);
        if chars.get(*pos) != Some(&'"') {
            return Err("regression impact manifest: expected string (named refusal)".to_string());
        }
        *pos += 1;
        let mut out = String::new();
        loop {
            match chars.get(*pos) {
                None => {
                    return Err(
                        "regression impact manifest: unterminated string (named refusal)"
                            .to_string(),
                    )
                }
                Some('"') => {
                    *pos += 1;
                    return Ok(out);
                }
                Some('\\') => {
                    *pos += 1;
                    match chars.get(*pos) {
                        Some('"') => out.push('"'),
                        Some('\\') => out.push('\\'),
                        Some('/') => out.push('/'),
                        Some('n') => out.push('\n'),
                        Some('r') => out.push('\r'),
                        Some('t') => out.push('\t'),
                        Some('b') => out.push('\u{0008}'),
                        Some('f') => out.push('\u{000c}'),
                        Some('u') => {
                            let hex: String = chars.iter().skip(*pos + 1).take(4).collect();
                            let code = u32::from_str_radix(&hex, 16).map_err(|_| {
                                "regression impact manifest: bad \\u escape (named refusal)"
                                    .to_string()
                            })?;
                            out.push(char::from_u32(code).ok_or_else(|| {
                                "regression impact manifest: bad \\u codepoint \
                                 (named refusal)"
                                    .to_string()
                            })?);
                            *pos += 4;
                        }
                        other => {
                            return Err(format!(
                                "regression impact manifest: bad escape {other:?} \
                                 (named refusal)"
                            ))
                        }
                    }
                    *pos += 1;
                }
                Some(c) => {
                    out.push(*c);
                    *pos += 1;
                }
            }
        }
    }
    let v = value(&chars, &mut pos)?;
    ws(&chars, &mut pos);
    if pos != chars.len() {
        return Err(
            "regression impact manifest: trailing content after JSON value (named refusal)"
                .to_string(),
        );
    }
    Ok(v)
}
