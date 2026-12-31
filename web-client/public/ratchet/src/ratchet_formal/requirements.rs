//! Requirement traceability: requirements as data, linked
//! to the formal evidence that verifies them, with the
//! verification status of every requirement derived from a
//! signoff bundle instead of restated in prose.
//!
//! A `RequirementSet` is the requirement side: each
//! requirement has a stable id, title, normative text, a
//! source reference (spec section, standard clause, issue),
//! a kind, an optional parent (decomposition), evidence
//! links naming signoff obligations, and an optional
//! waiver (owner + reason required). The set persists as
//! JSON (schema `ratchet.requirements/1`, hand-rolled, no
//! new dependencies) so it can live in the repo next to
//! the spec it traces.
//!
//! `trace_requirements` joins the set against a
//! `SignoffBundle` and derives, per requirement:
//! - `Verified`: linked evidence present, every linked
//!   obligation `Proven`, at least one link in a verifying
//!   role (`Verifies`/`Covers`), and no ledger condition
//!   (assumption/axiom/fairness/declassification/exclusion)
//!   naming a linked obligation;
//! - `Conditional`: evidence passes but only bounded /
//!   axiom-assumed, modulo named ledger conditions, or
//!   through supporting-role links only — signoff-ready,
//!   never folded into `Verified`;
//! - `Partial`: a decomposed requirement whose children
//!   are a mix of verified/conditional/waived and
//!   unverified — some of the requirement is evidenced,
//!   some is not;
//! - `Failed` / `Unknown`: a linked obligation failed, or
//!   is Unknown/refused (a refused obligation is Unknown
//!   for the requirement, named in the row detail);
//! - `Unverified`: no evidence links (and no evidenced
//!   children) — the requirement claims nothing yet;
//! - `Waived`: explicitly waived with owner and reason;
//!   a waiver on a parent waives its subtree.
//!
//! Parent status rolls up from children (plus the
//! parent's own evidence when it has any): Failed and
//! Unknown dominate, then Partial, then Conditional;
//! all-Verified/Waived children with at least one Verified
//! roll up Verified, all-Waived rolls up Waived, and a
//! parent with no evidence anywhere below it is
//! Unverified. The trace also censuses the reverse
//! direction: signoff obligations no requirement links to
//! are orphan evidence, listed by name, never silently
//! dropped. A link naming an obligation the bundle does
//! not contain refuses by name — dangling evidence is
//! exactly the ambiguity traceability exists to remove.
//!
//! Requirement text is also a regression-impact input:
//! `impact_inputs` digests each requirement's canonical
//! form, and `extract_impact` / `wire_impact` wire every
//! evidence obligation to the requirements it verifies,
//! so editing a requirement's text stales exactly the
//! verdicts that were discharged against the old text.
//!
//! Boundary: this module records and joins claims; it
//! discharges nothing. A `Verified` requirement is exactly
//! as strong as the obligations linked to it — the link
//! itself (that this proof really is about that
//! requirement) is the author's assertion, made explicit
//! and auditable here rather than implicit in prose.

use crate::cert::sha256_hex;
use crate::impact::{ImpactInput, ImpactObligation};
use crate::impact_auto::ExtractedImpact;
use crate::signoff::{
    SignoffBundle, SignoffLedgerStatus, SignoffObligation, SignoffObligationStatus,
};
use std::collections::{BTreeMap, BTreeSet};

/// What sort of requirement this is. Recorded for the
/// matrix and the digest; status derivation does not
/// depend on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequirementKind {
    Functional,
    Safety,
    Performance,
    Interface,
    Constraint,
}

impl RequirementKind {
    pub fn name(&self) -> &'static str {
        match self {
            RequirementKind::Functional => "functional",
            RequirementKind::Safety => "safety",
            RequirementKind::Performance => "performance",
            RequirementKind::Interface => "interface",
            RequirementKind::Constraint => "constraint",
        }
    }
    fn from_name(name: &str) -> Option<RequirementKind> {
        match name {
            "functional" => Some(RequirementKind::Functional),
            "safety" => Some(RequirementKind::Safety),
            "performance" => Some(RequirementKind::Performance),
            "interface" => Some(RequirementKind::Interface),
            "constraint" => Some(RequirementKind::Constraint),
            _ => None,
        }
    }
}

/// How a linked obligation evidences the requirement.
/// `Verifies` (a proof/check of the requirement itself)
/// and `Covers` (coverage closure over its stimulus
/// space) can carry a requirement to `Verified`;
/// `Supports` (related evidence: mutation score, fault
/// campaign, a neighbouring proof) caps the requirement
/// at `Conditional` on its own — supporting evidence is
/// not verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceRole {
    Verifies,
    Covers,
    Supports,
}

impl EvidenceRole {
    pub fn name(&self) -> &'static str {
        match self {
            EvidenceRole::Verifies => "verifies",
            EvidenceRole::Covers => "covers",
            EvidenceRole::Supports => "supports",
        }
    }
    fn from_name(name: &str) -> Option<EvidenceRole> {
        match name {
            "verifies" => Some(EvidenceRole::Verifies),
            "covers" => Some(EvidenceRole::Covers),
            "supports" => Some(EvidenceRole::Supports),
            _ => None,
        }
    }
    fn verifying(&self) -> bool {
        matches!(self, EvidenceRole::Verifies | EvidenceRole::Covers)
    }
}

/// One evidence link: the name of a signoff obligation
/// and the role it plays for this requirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceLink {
    pub obligation: String,
    pub role: EvidenceRole,
}

impl EvidenceLink {
    pub fn verifies(obligation: &str) -> EvidenceLink {
        EvidenceLink {
            obligation: obligation.to_string(),
            role: EvidenceRole::Verifies,
        }
    }
    pub fn covers(obligation: &str) -> EvidenceLink {
        EvidenceLink {
            obligation: obligation.to_string(),
            role: EvidenceRole::Covers,
        }
    }
    pub fn supports(obligation: &str) -> EvidenceLink {
        EvidenceLink {
            obligation: obligation.to_string(),
            role: EvidenceRole::Supports,
        }
    }
}

/// An explicit waiver: this requirement is not verified,
/// by decision, owned, with a reason. A waiver is a
/// disposition, not a verdict — it never reads as
/// `Verified`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequirementWaiver {
    pub owner: String,
    pub reason: String,
}

/// One requirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requirement {
    pub id: String,
    pub title: String,
    /// The normative text. Digested for impact selection:
    /// editing it stales the linked verdicts.
    pub text: String,
    /// Where the requirement comes from (spec section,
    /// standard clause, issue id).
    pub source: String,
    pub kind: RequirementKind,
    /// Decomposition parent id, if any.
    pub parent: Option<String>,
    pub evidence: Vec<EvidenceLink>,
    pub waiver: Option<RequirementWaiver>,
}

impl Requirement {
    pub fn new(id: &str, title: &str, text: &str, source: &str) -> Requirement {
        Requirement {
            id: id.to_string(),
            title: title.to_string(),
            text: text.to_string(),
            source: source.to_string(),
            kind: RequirementKind::Functional,
            parent: None,
            evidence: Vec::new(),
            waiver: None,
        }
    }
    pub fn kind(mut self, kind: RequirementKind) -> Requirement {
        self.kind = kind;
        self
    }
    pub fn parent(mut self, parent: &str) -> Requirement {
        self.parent = Some(parent.to_string());
        self
    }
    pub fn evidence(mut self, links: &[EvidenceLink]) -> Requirement {
        self.evidence = links.to_vec();
        self
    }
    pub fn waived(mut self, owner: &str, reason: &str) -> Requirement {
        self.waiver = Some(RequirementWaiver {
            owner: owner.to_string(),
            reason: reason.to_string(),
        });
        self
    }
    /// Content digest of the requirement's canonical form
    /// (id, title, text, source, kind, parent). Evidence
    /// links and the waiver are deliberately excluded:
    /// re-linking evidence or recording a waiver does not
    /// change what the requirement *says*, so it must not
    /// stale verdicts discharged against its text.
    pub fn digest(&self) -> String {
        let mut material = String::from("ratchet.requirement/1");
        for field in [
            self.id.as_str(),
            self.title.as_str(),
            self.text.as_str(),
            self.source.as_str(),
            self.kind.name(),
            self.parent.as_deref().unwrap_or(""),
        ] {
            material.push('\u{1f}');
            material.push_str(field);
        }
        sha256_hex(material.as_bytes())
    }
    /// Impact input name for this requirement.
    pub fn impact_input_name(&self) -> String {
        format!("requirement:{}", self.id)
    }
}

/// The requirement side of the trace.
#[derive(Clone, Debug)]
pub struct RequirementSet {
    pub name: String,
    pub requirements: Vec<Requirement>,
}

impl RequirementSet {
    pub fn new(name: &str) -> RequirementSet {
        assert!(
            !name.trim().is_empty(),
            "requirement set: empty set name (named refusal)"
        );
        RequirementSet {
            name: name.to_string(),
            requirements: Vec::new(),
        }
    }

    /// Add one requirement. Empty id/title/text/source and
    /// a duplicate id refuse by name: two requirements
    /// under one id is exactly the ambiguity traceability
    /// exists to remove. Structural checks that need the
    /// whole set (parents, cycles) live in `validate`.
    pub fn add(&mut self, requirement: Requirement) -> &mut Self {
        for (field, value) in [
            ("id", &requirement.id),
            ("title", &requirement.title),
            ("text", &requirement.text),
            ("source", &requirement.source),
        ] {
            assert!(
                !value.trim().is_empty(),
                "requirement set `{}`: requirement `{}` with empty {field} \
                 (named refusal)",
                self.name,
                requirement.id
            );
        }
        assert!(
            !self.requirements.iter().any(|r| r.id == requirement.id),
            "requirement set `{}`: duplicate requirement id `{}` \
             (named refusal)",
            self.name,
            requirement.id
        );
        self.requirements.push(requirement);
        self
    }

    pub fn get(&self, id: &str) -> Option<&Requirement> {
        self.requirements.iter().find(|r| r.id == id)
    }

    pub fn children_of(&self, id: &str) -> Vec<&Requirement> {
        self.requirements
            .iter()
            .filter(|r| r.parent.as_deref() == Some(id))
            .collect()
    }

    pub fn roots(&self) -> Vec<&Requirement> {
        self.requirements
            .iter()
            .filter(|r| r.parent.is_none())
            .collect()
    }

    /// Structural validity of the set alone: unique
    /// non-empty ids/titles/texts/sources, parents that
    /// exist, no parent cycles, owned+reasoned waivers, no
    /// duplicate evidence link (same obligation and role)
    /// on one requirement. Errors are named, all of them,
    /// never first-only.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.name.trim().is_empty() {
            errors.push("requirement set: empty set name".to_string());
        }
        if self.requirements.is_empty() {
            errors.push(format!(
                "requirement set `{}`: no requirements (an empty set traces nothing)",
                self.name
            ));
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for req in &self.requirements {
            for (field, value) in [
                ("id", &req.id),
                ("title", &req.title),
                ("text", &req.text),
                ("source", &req.source),
            ] {
                if value.trim().is_empty() {
                    errors.push(format!(
                        "requirement set `{}`: requirement `{}` with empty {field}",
                        self.name, req.id
                    ));
                }
            }
            if !seen.insert(req.id.as_str()) {
                errors.push(format!(
                    "requirement set `{}`: duplicate requirement id `{}`",
                    self.name, req.id
                ));
            }
            if let Some(waiver) = &req.waiver {
                if waiver.owner.trim().is_empty() || waiver.reason.trim().is_empty() {
                    errors.push(format!(
                        "requirement set `{}`: requirement `{}` waived without \
                         owner or reason",
                        self.name, req.id
                    ));
                }
            }
            let mut links: BTreeSet<(&str, &'static str)> = BTreeSet::new();
            for link in &req.evidence {
                if link.obligation.trim().is_empty() {
                    errors.push(format!(
                        "requirement set `{}`: requirement `{}` links an \
                         obligation with empty name",
                        self.name, req.id
                    ));
                }
                if !links.insert((link.obligation.as_str(), link.role.name())) {
                    errors.push(format!(
                        "requirement set `{}`: requirement `{}` links \
                         obligation `{}` as {} twice",
                        self.name,
                        req.id,
                        link.obligation,
                        link.role.name()
                    ));
                }
            }
        }
        let ids: BTreeSet<&str> = self.requirements.iter().map(|r| r.id.as_str()).collect();
        for req in &self.requirements {
            if let Some(parent) = &req.parent {
                if parent == &req.id {
                    errors.push(format!(
                        "requirement set `{}`: requirement `{}` is its own parent",
                        self.name, req.id
                    ));
                } else if !ids.contains(parent.as_str()) {
                    errors.push(format!(
                        "requirement set `{}`: requirement `{}` has unknown \
                         parent `{parent}`",
                        self.name, req.id
                    ));
                }
            }
        }
        // Parent cycles: walk each chain with a visited set.
        for req in &self.requirements {
            let mut chain: BTreeSet<&str> = BTreeSet::new();
            let mut cur = req;
            loop {
                if !chain.insert(cur.id.as_str()) {
                    errors.push(format!(
                        "requirement set `{}`: parent cycle through \
                         requirement `{}`",
                        self.name, cur.id
                    ));
                    break;
                }
                match &cur.parent {
                    Some(parent) => match self.get(parent) {
                        Some(next) => cur = next,
                        None => break,
                    },
                    None => break,
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// One impact input per requirement, digested from its
    /// canonical form. Feed these to
    /// `RegressionManifest::select` alongside the design
    /// inputs: a requirement-text edit then stales exactly
    /// the obligations wired to it.
    pub fn impact_inputs(&self) -> Vec<ImpactInput> {
        self.requirements
            .iter()
            .map(|r| ImpactInput::new(&r.impact_input_name(), &r.digest()))
            .collect()
    }

    /// Wire this set's requirement inputs into an existing
    /// extraction (e.g. `extract_signoff_impact`): adds the
    /// `requirement:<id>` inputs and wires every evidence
    /// obligation to the requirements it verifies.
    /// Composition route, because `union` refuses a
    /// same-name obligation defined twice. A link naming
    /// an obligation the extraction does not contain, or a
    /// requirement input already present with a different
    /// digest, refuses by name.
    pub fn wire_impact(&self, extracted: &mut ExtractedImpact) -> Result<(), String> {
        self.validate().map_err(|errors| errors.join("; "))?;
        for input in self.impact_inputs() {
            if let Some(existing) = extracted.inputs.iter().find(|i| i.name == input.name) {
                if existing.digest != input.digest {
                    return Err(format!(
                        "requirement traceability: input `{}` already extracted \
                         with a different digest (named refusal; one name, one \
                         requirement text)",
                        input.name
                    ));
                }
            } else {
                extracted.inputs.push(input);
            }
        }
        let mut per_obligation: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for req in &self.requirements {
            for link in &req.evidence {
                per_obligation
                    .entry(link.obligation.as_str())
                    .or_default()
                    .push(req.impact_input_name());
            }
        }
        for (obligation, inputs) in per_obligation {
            let refs: Vec<&str> = inputs.iter().map(|s| s.as_str()).collect();
            extracted.add_obligation_inputs(obligation, &refs)?;
        }
        Ok(())
    }

    /// Standalone extraction against a signoff bundle:
    /// requirement inputs plus one obligation per linked
    /// evidence obligation (class taken from the bundle),
    /// wired to the requirements it verifies. Dangling
    /// links refuse by name.
    pub fn extract_impact(&self, bundle: &SignoffBundle) -> Result<ExtractedImpact, String> {
        self.validate().map_err(|errors| errors.join("; "))?;
        let mut per_obligation: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for req in &self.requirements {
            for link in &req.evidence {
                if !bundle.obligations.iter().any(|o| o.name == link.obligation) {
                    return Err(format!(
                        "requirement traceability: requirement `{}` links \
                         obligation `{}` which signoff bundle `{}` does not \
                         contain (named refusal; dangling evidence)",
                        req.id, link.obligation, bundle.name
                    ));
                }
                per_obligation
                    .entry(link.obligation.as_str())
                    .or_default()
                    .push(req.impact_input_name());
            }
        }
        let mut out = ExtractedImpact {
            inputs: self.impact_inputs(),
            obligations: Vec::new(),
            notes: Vec::new(),
        };
        for (obligation, mut inputs) in per_obligation {
            inputs.sort();
            inputs.dedup();
            let class = bundle
                .obligations
                .iter()
                .find(|o| o.name == obligation)
                .map(|o| o.class.as_str())
                .unwrap_or("requirement-evidence");
            let refs: Vec<&str> = inputs.iter().map(|s| s.as_str()).collect();
            out.obligations
                .push(ImpactObligation::new(obligation, class, &refs));
        }
        Ok(out)
    }

    /// Machine artifact for the set itself (schema
    /// `ratchet.requirements/1`): persist next to the spec,
    /// reload with `from_json`.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"schema\":\"ratchet.requirements/1\",\"name\":");
        json_escape(&self.name, &mut out);
        out.push_str(",\"requirements\":[");
        for (i, req) in self.requirements.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            json_escape(&req.id, &mut out);
            out.push_str(",\"title\":");
            json_escape(&req.title, &mut out);
            out.push_str(",\"text\":");
            json_escape(&req.text, &mut out);
            out.push_str(",\"source\":");
            json_escape(&req.source, &mut out);
            out.push_str(",\"kind\":");
            json_escape(req.kind.name(), &mut out);
            out.push_str(",\"parent\":");
            match &req.parent {
                Some(parent) => json_escape(parent, &mut out),
                None => out.push_str("null"),
            }
            out.push_str(",\"evidence\":[");
            for (j, link) in req.evidence.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push_str("{\"obligation\":");
                json_escape(&link.obligation, &mut out);
                out.push_str(",\"role\":");
                json_escape(link.role.name(), &mut out);
                out.push('}');
            }
            out.push_str("],\"waiver\":");
            match &req.waiver {
                Some(waiver) => {
                    out.push_str("{\"owner\":");
                    json_escape(&waiver.owner, &mut out);
                    out.push_str(",\"reason\":");
                    json_escape(&waiver.reason, &mut out);
                    out.push('}');
                }
                None => out.push_str("null"),
            }
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// Reload a set written by `to_json`. Wrong schema,
    /// unknown kind/role, missing fields and malformed
    /// JSON refuse by name; the reloaded set must also
    /// pass `validate`.
    pub fn from_json(text: &str) -> Result<RequirementSet, String> {
        let value =
            parse_json(text).map_err(|e| format!("requirement set JSON: {e} (named refusal)"))?;
        let obj = value
            .as_obj()
            .ok_or("requirement set JSON: top level is not an object (named refusal)")?;
        match get_str(obj, "schema") {
            Some("ratchet.requirements/1") => {}
            other => {
                return Err(format!(
                    "requirement set JSON: schema {other:?} is not \
                     ratchet.requirements/1 (named refusal)"
                ))
            }
        }
        let name = get_str(obj, "name")
            .ok_or("requirement set JSON: missing string field `name` (named refusal)")?;
        let mut set = RequirementSet::new(name);
        let reqs = get(obj, "requirements")
            .and_then(|v| v.as_arr())
            .ok_or("requirement set JSON: missing array field `requirements` (named refusal)")?;
        for entry in reqs {
            let entry = entry
                .as_obj()
                .ok_or("requirement set JSON: requirement is not an object (named refusal)")?;
            let field = |key: &str| -> Result<&str, String> {
                get_str(entry, key).ok_or_else(|| {
                    format!(
                        "requirement set JSON: requirement missing string field \
                         `{key}` (named refusal)"
                    )
                })
            };
            let kind_name = field("kind")?;
            let kind = RequirementKind::from_name(kind_name).ok_or_else(|| {
                format!(
                    "requirement set JSON: unknown requirement kind `{kind_name}` \
                     (named refusal)"
                )
            })?;
            let mut req = Requirement::new(
                field("id")?,
                field("title")?,
                field("text")?,
                field("source")?,
            )
            .kind(kind);
            match get(entry, "parent") {
                Some(Json::Null) | None => {}
                Some(Json::Str(parent)) => req.parent = Some(parent.clone()),
                Some(_) => {
                    return Err("requirement set JSON: `parent` is not a string or null \
                         (named refusal)"
                        .to_string())
                }
            }
            if let Some(evidence) = get(entry, "evidence") {
                let evidence = evidence
                    .as_arr()
                    .ok_or("requirement set JSON: `evidence` is not an array (named refusal)")?;
                for link in evidence {
                    let link = link.as_obj().ok_or(
                        "requirement set JSON: evidence link is not an object \
                         (named refusal)",
                    )?;
                    let obligation = get_str(link, "obligation").ok_or(
                        "requirement set JSON: evidence link missing `obligation` \
                         (named refusal)",
                    )?;
                    let role_name = get_str(link, "role").ok_or(
                        "requirement set JSON: evidence link missing `role` \
                         (named refusal)",
                    )?;
                    let role = EvidenceRole::from_name(role_name).ok_or_else(|| {
                        format!(
                            "requirement set JSON: unknown evidence role \
                             `{role_name}` (named refusal)"
                        )
                    })?;
                    req.evidence.push(EvidenceLink {
                        obligation: obligation.to_string(),
                        role,
                    });
                }
            }
            match get(entry, "waiver") {
                Some(Json::Null) | None => {}
                Some(Json::Obj(waiver)) => {
                    let owner = get_str(waiver, "owner")
                        .ok_or("requirement set JSON: waiver missing `owner` (named refusal)")?;
                    let reason = get_str(waiver, "reason")
                        .ok_or("requirement set JSON: waiver missing `reason` (named refusal)")?;
                    req.waiver = Some(RequirementWaiver {
                        owner: owner.to_string(),
                        reason: reason.to_string(),
                    });
                }
                Some(_) => {
                    return Err("requirement set JSON: `waiver` is not an object or null \
                         (named refusal)"
                        .to_string())
                }
            }
            set.add(req);
        }
        set.validate().map_err(|errors| errors.join("; "))?;
        Ok(set)
    }
}

/// Derived verification status of one requirement. See
/// module docs for the exact derivation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequirementStatus {
    Verified,
    Conditional,
    Partial,
    Failed,
    Unknown,
    Unverified,
    Waived,
}

impl RequirementStatus {
    pub fn name(&self) -> &'static str {
        match self {
            RequirementStatus::Verified => "verified",
            RequirementStatus::Conditional => "conditional",
            RequirementStatus::Partial => "partial",
            RequirementStatus::Failed => "failed",
            RequirementStatus::Unknown => "unknown",
            RequirementStatus::Unverified => "unverified",
            RequirementStatus::Waived => "waived",
        }
    }
    /// Blocks a traceability signoff: the requirement is
    /// not evidenced to a passing standard.
    pub fn blocking(&self) -> bool {
        matches!(
            self,
            RequirementStatus::Failed
                | RequirementStatus::Unknown
                | RequirementStatus::Partial
                | RequirementStatus::Unverified
        )
    }
}

/// One evidence link joined with its bundle verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceVerdict {
    pub obligation: String,
    pub role: EvidenceRole,
    pub class: String,
    pub status: SignoffObligationStatus,
}

/// One row of the trace matrix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequirementTraceRow {
    pub id: String,
    pub title: String,
    pub kind: RequirementKind,
    pub parent: Option<String>,
    pub depth: usize,
    pub status: RequirementStatus,
    pub evidence: Vec<EvidenceVerdict>,
    /// Ledger conditions (assumption/axiom/fairness/
    /// declassification/exclusion names) naming a linked
    /// obligation — what a Conditional verdict is modulo.
    pub conditions: Vec<String>,
    pub children: Vec<String>,
    pub waiver: Option<RequirementWaiver>,
    /// Why the status is what it is, in one line.
    pub detail: String,
}

/// Counts behind the trace rollup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequirementCensus {
    pub requirements: usize,
    pub verified: usize,
    pub conditional: usize,
    pub partial: Vec<String>,
    pub failed: Vec<String>,
    pub unknown: Vec<String>,
    pub unverified: Vec<String>,
    pub waived: Vec<String>,
    pub orphan_obligations: Vec<String>,
}

/// The joined trace: one row per requirement (decomposition
/// order: roots in insertion order, children under their
/// parent), the orphan-evidence census, and the rollup.
#[derive(Clone, Debug)]
pub struct RequirementTrace {
    pub set_name: String,
    pub bundle_name: String,
    pub rows: Vec<RequirementTraceRow>,
    pub orphan_obligations: Vec<String>,
}

impl RequirementTrace {
    pub fn row(&self, id: &str) -> Option<&RequirementTraceRow> {
        self.rows.iter().find(|r| r.id == id)
    }

    pub fn census(&self) -> RequirementCensus {
        let mut census = RequirementCensus {
            requirements: self.rows.len(),
            orphan_obligations: self.orphan_obligations.clone(),
            ..Default::default()
        };
        for row in &self.rows {
            match row.status {
                RequirementStatus::Verified => census.verified += 1,
                RequirementStatus::Conditional => census.conditional += 1,
                RequirementStatus::Partial => census.partial.push(row.id.clone()),
                RequirementStatus::Failed => census.failed.push(row.id.clone()),
                RequirementStatus::Unknown => census.unknown.push(row.id.clone()),
                RequirementStatus::Unverified => census.unverified.push(row.id.clone()),
                RequirementStatus::Waived => census.waived.push(row.id.clone()),
            }
        }
        census
    }

    /// Traceability signoff-ready: no requirement failed,
    /// unknown, partial or unverified. Conditional and
    /// waived requirements are ready modulo their named
    /// conditions/waivers; orphan evidence does not block
    /// (it is reported, and may be evidence for
    /// requirements outside this set).
    pub fn signoff_ready(&self) -> bool {
        self.rows.iter().all(|r| !r.status.blocking())
    }

    /// Every requirement Verified outright — no conditions,
    /// no waivers.
    pub fn fully_verified(&self) -> bool {
        !self.rows.is_empty()
            && self
                .rows
                .iter()
                .all(|r| r.status == RequirementStatus::Verified)
    }

    pub fn summary(&self) -> String {
        let census = self.census();
        format!(
            "requirement trace `{}` over bundle `{}`: {}/{} verified, {} \
             conditional, {} partial, {} failed, {} unknown, {} unverified, \
             {} waived; {} orphan obligation(s)",
            self.set_name,
            self.bundle_name,
            census.verified,
            census.requirements,
            census.conditional,
            census.partial.len(),
            census.failed.len(),
            census.unknown.len(),
            census.unverified.len(),
            census.waived.len(),
            census.orphan_obligations.len(),
        )
    }

    /// Human artifact: the trace matrix. Deterministic:
    /// decomposition order, evidence in link order.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Requirement trace: {}\n\n", self.set_name));
        out.push_str(&format!("{}\n\n", self.summary()));
        out.push_str("| Requirement | Kind | Status | Evidence | Conditions |\n");
        out.push_str("|---|---|---|---|---|\n");
        for row in &self.rows {
            let indent = "  ".repeat(row.depth);
            let evidence = if row.evidence.is_empty() {
                "(none)".to_string()
            } else {
                row.evidence
                    .iter()
                    .map(|e| format!("{} ({}, {})", e.obligation, e.role.name(), e.status.name()))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let conditions = if row.conditions.is_empty() {
                "(none)".to_string()
            } else {
                row.conditions.join(", ")
            };
            out.push_str(&format!(
                "| {indent}{} {} | {} | {} | {} | {} |\n",
                row.id,
                row.title,
                row.kind.name(),
                row.status.name(),
                evidence,
                conditions
            ));
        }
        let census = self.census();
        out.push_str("\n## Gaps\n\n");
        for (label, ids) in [
            ("failed", &census.failed),
            ("unknown", &census.unknown),
            ("partial", &census.partial),
            ("unverified", &census.unverified),
            ("waived", &census.waived),
            ("orphan obligations", &census.orphan_obligations),
        ] {
            out.push_str(&format!(
                "- {label}: {}\n",
                if ids.is_empty() {
                    "(none)".to_string()
                } else {
                    ids.join(", ")
                }
            ));
        }
        out
    }

    /// Machine artifact (schema
    /// `ratchet.requirement-trace/1`).
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"schema\":\"ratchet.requirement-trace/1\",\"set\":");
        json_escape(&self.set_name, &mut out);
        out.push_str(",\"bundle\":");
        json_escape(&self.bundle_name, &mut out);
        out.push_str(",\"signoff_ready\":");
        out.push_str(if self.signoff_ready() {
            "true"
        } else {
            "false"
        });
        out.push_str(",\"rows\":[");
        for (i, row) in self.rows.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            json_escape(&row.id, &mut out);
            out.push_str(",\"title\":");
            json_escape(&row.title, &mut out);
            out.push_str(",\"kind\":");
            json_escape(row.kind.name(), &mut out);
            out.push_str(",\"parent\":");
            match &row.parent {
                Some(parent) => json_escape(parent, &mut out),
                None => out.push_str("null"),
            }
            out.push_str(&format!(",\"depth\":{},\"status\":", row.depth));
            json_escape(row.status.name(), &mut out);
            out.push_str(",\"evidence\":[");
            for (j, ev) in row.evidence.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push_str("{\"obligation\":");
                json_escape(&ev.obligation, &mut out);
                out.push_str(",\"role\":");
                json_escape(ev.role.name(), &mut out);
                out.push_str(",\"class\":");
                json_escape(&ev.class, &mut out);
                out.push_str(",\"status\":");
                json_escape(ev.status.name(), &mut out);
                out.push('}');
            }
            out.push_str("],\"conditions\":");
            json_str_list(&row.conditions, &mut out);
            out.push_str(",\"children\":");
            json_str_list(&row.children, &mut out);
            out.push_str(",\"detail\":");
            json_escape(&row.detail, &mut out);
            out.push('}');
        }
        out.push_str("],\"orphan_obligations\":");
        json_str_list(&self.orphan_obligations, &mut out);
        out.push('}');
        out
    }

    /// Fold the trace into a signoff bundle, one
    /// `requirement:<id>` obligation per requirement, so a
    /// requirement gap blocks signoff instead of riding
    /// along: Verified → Proven, Conditional → Bounded,
    /// Partial/Unknown/Unverified → Unknown, Failed →
    /// Failed, Waived → Assumed plus a ledger exclusion
    /// carrying the waiver owner and reason. Call once per
    /// bundle (duplicate obligation names refuse by name
    /// in the bundle, as everywhere).
    pub fn add_to_bundle(&self, bundle: &mut SignoffBundle) {
        for row in &self.rows {
            let status = match row.status {
                RequirementStatus::Verified => SignoffObligationStatus::Proven,
                RequirementStatus::Conditional => SignoffObligationStatus::Bounded,
                RequirementStatus::Partial
                | RequirementStatus::Unknown
                | RequirementStatus::Unverified => SignoffObligationStatus::Unknown,
                RequirementStatus::Failed => SignoffObligationStatus::Failed,
                RequirementStatus::Waived => SignoffObligationStatus::Assumed,
            };
            bundle.add_obligation(SignoffObligation::new(
                &format!("requirement:{}", row.id),
                "requirement",
                status,
                &row.detail,
            ));
            if let Some(waiver) = &row.waiver {
                bundle.add_exclusion(
                    &format!("requirement:{} waiver", row.id),
                    &waiver.owner,
                    &waiver.reason,
                );
            }
        }
    }
}

/// Join a requirement set against a signoff bundle.
/// Structural problems (invalid set, dangling evidence
/// links) refuse by name, all of them; verdicts never
/// refuse — a failed requirement is a row, not an error.
pub fn trace_requirements(
    set: &RequirementSet,
    bundle: &SignoffBundle,
) -> Result<RequirementTrace, Vec<String>> {
    let mut errors = set.validate().err().unwrap_or_default();
    let obligations: BTreeMap<&str, &SignoffObligation> = bundle
        .obligations
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();
    for req in &set.requirements {
        for link in &req.evidence {
            if !obligations.contains_key(link.obligation.as_str()) {
                errors.push(format!(
                    "requirement trace: requirement `{}` links obligation \
                     `{}` which signoff bundle `{}` does not contain \
                     (dangling evidence)",
                    req.id, link.obligation, bundle.name
                ));
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    // Ledger conditions per obligation: assumed/excluded
    // entries naming it. Discharged entries no longer
    // condition the verdict; refused entries condition it
    // adversely (named, and the obligation itself is
    // already not Proven in any sane bundle — if it claims
    // Proven anyway, the condition still caps the
    // requirement at Conditional rather than letting the
    // refusal hide).
    let mut conditions: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for entry in &bundle.ledger {
        if entry.status == SignoffLedgerStatus::Discharged {
            continue;
        }
        for obligation in &entry.obligations {
            conditions
                .entry(obligation.as_str())
                .or_default()
                .push(format!("{}:{}", entry.kind.name(), entry.name));
        }
    }

    // Own-evidence status per requirement, then rollup.
    let mut own: BTreeMap<&str, (RequirementStatus, Vec<EvidenceVerdict>, Vec<String>, String)> =
        BTreeMap::new();
    for req in &set.requirements {
        let evidence: Vec<EvidenceVerdict> = req
            .evidence
            .iter()
            .map(|link| {
                let obligation = obligations[link.obligation.as_str()];
                EvidenceVerdict {
                    obligation: link.obligation.clone(),
                    role: link.role,
                    class: obligation.class.clone(),
                    status: obligation.status,
                }
            })
            .collect();
        let mut row_conditions: Vec<String> = Vec::new();
        for link in &req.evidence {
            if let Some(named) = conditions.get(link.obligation.as_str()) {
                for condition in named {
                    if !row_conditions.contains(condition) {
                        row_conditions.push(condition.clone());
                    }
                }
            }
        }
        let (status, detail) = own_status(req, &evidence, &row_conditions);
        own.insert(req.id.as_str(), (status, evidence, row_conditions, detail));
    }

    fn rollup(
        set: &RequirementSet,
        own: &BTreeMap<&str, (RequirementStatus, Vec<EvidenceVerdict>, Vec<String>, String)>,
        id: &str,
        memo: &mut BTreeMap<String, RequirementStatus>,
    ) -> RequirementStatus {
        if let Some(status) = memo.get(id) {
            return *status;
        }
        let req = set.get(id).expect("validated set");
        let status = if req.waiver.is_some() {
            // A waiver on a parent waives its subtree.
            RequirementStatus::Waived
        } else {
            let children = set.children_of(id);
            if children.is_empty() {
                own[id].0
            } else {
                let mut parts: Vec<RequirementStatus> = children
                    .iter()
                    .map(|child| rollup(set, own, &child.id, memo))
                    .collect();
                // The parent's own evidence counts as one
                // more part when it has any; a parent with
                // no own evidence is a pure rollup and its
                // Unverified does not drag the children.
                if !req.evidence.is_empty() {
                    parts.push(own[id].0);
                }
                combine(&parts)
            }
        };
        memo.insert(id.to_string(), status);
        status
    }

    let mut memo: BTreeMap<String, RequirementStatus> = BTreeMap::new();
    let mut rows: Vec<RequirementTraceRow> = Vec::new();
    fn emit(
        set: &RequirementSet,
        own: &BTreeMap<&str, (RequirementStatus, Vec<EvidenceVerdict>, Vec<String>, String)>,
        memo: &mut BTreeMap<String, RequirementStatus>,
        id: &str,
        depth: usize,
        rows: &mut Vec<RequirementTraceRow>,
    ) {
        let req = set.get(id).expect("validated set");
        let status = rollup(set, own, id, memo);
        let (_, evidence, row_conditions, own_detail) = &own[id];
        let children: Vec<String> = set.children_of(id).iter().map(|c| c.id.clone()).collect();
        let detail = if req.waiver.is_some() {
            let waiver = req.waiver.as_ref().expect("checked");
            format!("waived by {}: {}", waiver.owner, waiver.reason)
        } else if children.is_empty() {
            own_detail.clone()
        } else if req.evidence.is_empty() {
            format!(
                "rollup of {} child requirement(s): {}",
                children.len(),
                status.name()
            )
        } else {
            format!(
                "own evidence {} + rollup of {} child requirement(s): {}",
                own[id].0.name(),
                children.len(),
                status.name()
            )
        };
        rows.push(RequirementTraceRow {
            id: req.id.clone(),
            title: req.title.clone(),
            kind: req.kind,
            parent: req.parent.clone(),
            depth,
            status,
            evidence: evidence.clone(),
            conditions: row_conditions.clone(),
            children: children.clone(),
            waiver: req.waiver.clone(),
            detail,
        });
        for child in children {
            emit(set, own, memo, &child, depth + 1, rows);
        }
    }
    for root in set.roots() {
        emit(set, &own, &mut memo, &root.id, 0, &mut rows);
    }

    let linked: BTreeSet<&str> = set
        .requirements
        .iter()
        .flat_map(|r| r.evidence.iter().map(|l| l.obligation.as_str()))
        .collect();
    let orphan_obligations: Vec<String> = bundle
        .obligations
        .iter()
        .filter(|o| !linked.contains(o.name.as_str()))
        .map(|o| o.name.clone())
        .collect();

    Ok(RequirementTrace {
        set_name: set.name.clone(),
        bundle_name: bundle.name.clone(),
        rows,
        orphan_obligations,
    })
}

/// Status from a requirement's own evidence links alone.
fn own_status(
    req: &Requirement,
    evidence: &[EvidenceVerdict],
    conditions: &[String],
) -> (RequirementStatus, String) {
    if req.waiver.is_some() {
        let waiver = req.waiver.as_ref().expect("checked");
        return (
            RequirementStatus::Waived,
            format!("waived by {}: {}", waiver.owner, waiver.reason),
        );
    }
    if evidence.is_empty() {
        return (
            RequirementStatus::Unverified,
            "no evidence linked".to_string(),
        );
    }
    let failed: Vec<&str> = evidence
        .iter()
        .filter(|e| e.status == SignoffObligationStatus::Failed)
        .map(|e| e.obligation.as_str())
        .collect();
    if !failed.is_empty() {
        return (
            RequirementStatus::Failed,
            format!("evidence failed: {}", failed.join(", ")),
        );
    }
    let unknown: Vec<String> = evidence
        .iter()
        .filter(|e| {
            matches!(
                e.status,
                SignoffObligationStatus::Unknown | SignoffObligationStatus::Refused
            )
        })
        .map(|e| format!("{} ({})", e.obligation, e.status.name()))
        .collect();
    if !unknown.is_empty() {
        return (
            RequirementStatus::Unknown,
            format!("evidence not discharged: {}", unknown.join(", ")),
        );
    }
    // Everything linked passes (Proven/Bounded/Assumed).
    let mut caps: Vec<String> = Vec::new();
    let bounded: Vec<&str> = evidence
        .iter()
        .filter(|e| e.status != SignoffObligationStatus::Proven)
        .map(|e| e.obligation.as_str())
        .collect();
    if !bounded.is_empty() {
        caps.push(format!("bounded/assumed evidence: {}", bounded.join(", ")));
    }
    if !evidence.iter().any(|e| e.role.verifying()) {
        caps.push("supporting-role evidence only".to_string());
    }
    if !conditions.is_empty() {
        caps.push(format!("modulo {}", conditions.join(", ")));
    }
    if caps.is_empty() {
        (
            RequirementStatus::Verified,
            format!(
                "verified by {}",
                evidence
                    .iter()
                    .map(|e| e.obligation.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
    } else {
        (RequirementStatus::Conditional, caps.join("; "))
    }
}

/// Rollup combination over child (and possibly own)
/// statuses. Failed/Unknown dominate; a mix with
/// Unverified is Partial when anything is evidenced and
/// Unverified when nothing is; Conditional caps; Waived
/// is neutral unless everything is waived.
fn combine(parts: &[RequirementStatus]) -> RequirementStatus {
    use RequirementStatus::*;
    if parts.contains(&Failed) {
        return Failed;
    }
    if parts.contains(&Unknown) {
        return Unknown;
    }
    let evidenced = parts
        .iter()
        .any(|s| matches!(s, Verified | Conditional | Waived));
    if parts.contains(&Partial) {
        return Partial;
    }
    if parts.contains(&Unverified) {
        return if evidenced { Partial } else { Unverified };
    }
    if parts.contains(&Conditional) {
        return Conditional;
    }
    if parts.contains(&Verified) {
        return Verified;
    }
    // All waived (parts is never empty at a rollup).
    Waived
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

// Minimal JSON reader for `RequirementSet::from_json`:
// objects, arrays, strings, null, and literals (numbers /
// booleans parse so a wrong-typed field refuses by name
// instead of as a syntax error). Duplicate object keys
// refuse: one name, one value.
enum Json {
    Null,
    Bool,
    Num,
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn as_obj(&self) -> Option<&Vec<(String, Json)>> {
        match self {
            Json::Obj(obj) => Some(obj),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Arr(arr) => Some(arr),
            _ => None,
        }
    }
}

fn get<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn get_str<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a str> {
    match get(obj, key) {
        Some(Json::Str(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn parse_json(text: &str) -> Result<Json, String> {
    let bytes: Vec<char> = text.chars().collect();
    let mut pos = 0usize;
    let value = parse_value(&bytes, &mut pos)?;
    skip_ws(&bytes, &mut pos);
    if pos != bytes.len() {
        return Err(format!("trailing characters at offset {pos}"));
    }
    Ok(value)
}

fn skip_ws(bytes: &[char], pos: &mut usize) {
    while *pos < bytes.len() && bytes[*pos].is_whitespace() {
        *pos += 1;
    }
}

fn parse_value(bytes: &[char], pos: &mut usize) -> Result<Json, String> {
    skip_ws(bytes, pos);
    match bytes.get(*pos) {
        Some('{') => {
            *pos += 1;
            let mut obj: Vec<(String, Json)> = Vec::new();
            skip_ws(bytes, pos);
            if bytes.get(*pos) == Some(&'}') {
                *pos += 1;
                return Ok(Json::Obj(obj));
            }
            loop {
                skip_ws(bytes, pos);
                let key = parse_string(bytes, pos)?;
                if obj.iter().any(|(k, _)| k == &key) {
                    return Err(format!("duplicate object key `{key}`"));
                }
                skip_ws(bytes, pos);
                if bytes.get(*pos) != Some(&':') {
                    return Err(format!("expected `:` at offset {pos}"));
                }
                *pos += 1;
                let value = parse_value(bytes, pos)?;
                obj.push((key, value));
                skip_ws(bytes, pos);
                match bytes.get(*pos) {
                    Some(',') => *pos += 1,
                    Some('}') => {
                        *pos += 1;
                        return Ok(Json::Obj(obj));
                    }
                    _ => return Err(format!("expected `,` or `}}` at offset {pos}")),
                }
            }
        }
        Some('[') => {
            *pos += 1;
            let mut arr = Vec::new();
            skip_ws(bytes, pos);
            if bytes.get(*pos) == Some(&']') {
                *pos += 1;
                return Ok(Json::Arr(arr));
            }
            loop {
                arr.push(parse_value(bytes, pos)?);
                skip_ws(bytes, pos);
                match bytes.get(*pos) {
                    Some(',') => *pos += 1,
                    Some(']') => {
                        *pos += 1;
                        return Ok(Json::Arr(arr));
                    }
                    _ => return Err(format!("expected `,` or `]` at offset {pos}")),
                }
            }
        }
        Some('"') => Ok(Json::Str(parse_string(bytes, pos)?)),
        Some(_) => {
            let start = *pos;
            while *pos < bytes.len()
                && !bytes[*pos].is_whitespace()
                && !matches!(bytes[*pos], ',' | '}' | ']')
            {
                *pos += 1;
            }
            let literal: String = bytes[start..*pos].iter().collect();
            match literal.as_str() {
                "null" => Ok(Json::Null),
                "true" => Ok(Json::Bool),
                "false" => Ok(Json::Bool),
                "" => Err(format!("unexpected end of input at offset {pos}")),
                _ if literal
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E')) =>
                {
                    Ok(Json::Num)
                }
                _ => Err(format!("unknown literal `{literal}`")),
            }
        }
        None => Err("unexpected end of input".to_string()),
    }
}

fn parse_string(bytes: &[char], pos: &mut usize) -> Result<String, String> {
    if bytes.get(*pos) != Some(&'"') {
        return Err(format!("expected string at offset {pos}"));
    }
    *pos += 1;
    let mut out = String::new();
    loop {
        match bytes.get(*pos) {
            None => return Err("unterminated string".to_string()),
            Some('"') => {
                *pos += 1;
                return Ok(out);
            }
            Some('\\') => {
                *pos += 1;
                match bytes.get(*pos) {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('b') => out.push('\u{8}'),
                    Some('f') => out.push('\u{c}'),
                    Some('u') => {
                        let hex: String = bytes
                            .get(*pos + 1..*pos + 5)
                            .ok_or("truncated \\u escape")?
                            .iter()
                            .collect();
                        let code = u32::from_str_radix(&hex, 16)
                            .map_err(|_| format!("bad \\u escape `{hex}`"))?;
                        // Surrogate pairs are refused by name
                        // rather than decoded wrong: requirement
                        // text with astral characters round-trips
                        // as UTF-8 through to_json, which never
                        // emits \u escapes for them.
                        let c = char::from_u32(code)
                            .ok_or_else(|| format!("\\u escape `{hex}` is not a scalar value"))?;
                        out.push(c);
                        *pos += 4;
                    }
                    other => return Err(format!("bad escape {other:?}")),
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
