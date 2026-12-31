//! Code coverage (2026-12-28): statement / branch / path /
//! condition / toggle / FSM / assertion coverage over an
//! encoded transition system, complementing the functional
//! covergroups in `coverage.rs`.
//!
//! The census is derived from the transition system itself,
//! never hand-listed, so it cannot drift from the design:
//!   - statement: one point per SSA step assignment,
//!     next-state assignment, and output assignment. When
//!     the collector is built with the encoder source map
//!     (`CodeCoverage::from_encoded` /
//!     `with_source_map`), statement/branch/condition
//!     points carry the source span of the statement or
//!     expression they were lowered from and the report
//!     rolls up per-source-line coverage; without a map
//!     (hand-built transition system) points are SSA sites
//!     only and that absence is listed in `excluded`,
//!     never silent;
//!   - branch: both arms of every `ite` in a design
//!     expression (step / next-state / output), counted
//!     only when the `ite` is reached -- an `ite` nested in
//!     an untaken arm is not reached that tick;
//!   - path: one point per syntactic control-flow path
//!     through each branching design expression site
//!     (step / next-state / output assignment), where a
//!     path is the ordered sequence of `ite` arm decisions
//!     reached in one evaluation of that site, spelled
//!     `root=then,root.2=else` over the same expression
//!     node paths branch points use. Independent `ite`s in
//!     one expression multiply (every combination is a
//!     path, which is exactly what branch coverage cannot
//!     distinguish); an `ite` in an untaken arm contributes
//!     no decision that tick. The census is syntactic, so
//!     a path whose decisions contradict each other (an
//!     `ite` condition that re-derives the same decision
//!     through a nested `ite`) is censused and stays
//!     uncovered: uncovered means unobserved, never
//!     proven unreachable. Straight-line sites have the single
//!     path their statement point already counts and get
//!     no path points. Path census is capped per site
//!     (`path_max_per_site`, default 256) and in total
//!     (`path_max_total`, default 32768): a site over
//!     either cap is excluded by name with the cap, never
//!     partially censused (a partial denominator would
//!     misstate the percentage), and `path_coverage:
//!     false` turns the category off. Whole-tick paths
//!     (the product over every site) and multi-tick paths
//!     are not this category: the former is the product
//!     of the per-site censuses, the latter is FSM
//!     transition / temporal coverage territory;
//!   - condition: true/false outcome of every operand of a
//!     boolean `and` / `or` / `implies` in a design
//!     expression, under the same reachability rule;
//!   - mcdc: unique-cause MC/DC independence of every such
//!     operand -- hit when two sampled evaluations of the
//!     same decision differ only in that operand and the
//!     decision outcome flips. The point count is the
//!     number of distinct independence pattern pairs
//!     observed; reports carry the sampled pattern sets, so
//!     merging runs recomputes pairs over the union and
//!     equals a single collector exactly;
//!   - mcdc-masking: masking MC/DC independence of every
//!     atomic condition occurrence in a maximal boolean
//!     decision tree (`and` / `or` / `implies` / `not`
//!     not nested under another boolean operator). Hit
//!     when two sampled evaluations of the decision differ
//!     in that condition and in outcome, and the condition
//!     is decisive in both evaluations (flipping only it
//!     flips the outcome each time) -- other conditions
//!     may differ where they do not decide the outcome,
//!     which is what lets coupled conditions (e.g. `x > 0`
//!     and `x <= 0` in one decision) show independence
//!     that unique-cause cannot. Count, witnesses, pattern
//!     carriage, and merge recomputation mirror `mcdc`;
//!     reports also carry the decision-tree structure so
//!     merge can recompute decisiveness. A condition that
//!     is masked in every sampled evaluation, or whose
//!     independence evaluations are unreachable, stays
//!     uncovered;
//!   - toggle: per-bit 0->1 and 1->0 transitions of state,
//!     input, and output signals between consecutive
//!     sampled ticks (Bool and bitvector signals; Int and
//!     datatype signals have no finite bit census and are
//!     listed as excluded, never silently dropped);
//!   - FSM: visited values and taken transitions of state
//!     variables with a small finite domain (Bool, or
//!     bitvector up to `fsm_max_width`, default 4); wider
//!     or Int/datatype state is excluded by name unless
//!     explicitly selected, which refuses;
//!   - assertion: pass/fail counts of every encoder
//!     obligation class, evaluated each tick. SVA property
//!     attempt coverage is the vacuity checker's territory,
//!     not duplicated here.
//!
//! Collection mirrors covergroups: runtime on/off (default
//! on; off samples nothing and clears toggle continuity so
//! a gap never fabricates a transition), per-point counts
//! including zeros, merge of runs over the identical census
//! (mismatch refuses by name), JSON export
//! (`ratchet.code-coverage/1`), and UCIS 1.0 XML
//! code-coverage sections (statement/branch/toggle/FSM/
//! assertion) next to the functional subset in
//! `coverage.rs`. Both UCIS exports validate against
//! the vendored UCIS 1.0 schema (`crate::ucis`). Spec-application,
//! datatype, and quantified expressions in design or
//! obligation positions refuse by name at census time --
//! they have no concrete evaluation to instrument.

use crate::crg::CrgError;
use crate::encode::Encoded;
use crate::smt::{Expr, Sort};
use crate::ts::{SourceMap, SourceSpan, TransitionSystem};
use std::collections::{BTreeMap, BTreeSet};

type Res<T> = Result<T, CrgError>;

fn refused<T>(msg: String) -> Res<T> {
    Err(CrgError::Refused(msg))
}

/// One code-coverage category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CodeCoverageKind {
    Statement,
    Branch,
    Path,
    Condition,
    McDc,
    McDcMasking,
    Toggle,
    FsmState,
    FsmTransition,
    Assertion,
}

impl CodeCoverageKind {
    pub fn name(self) -> &'static str {
        match self {
            CodeCoverageKind::Statement => "statement",
            CodeCoverageKind::Branch => "branch",
            CodeCoverageKind::Path => "path",
            CodeCoverageKind::Condition => "condition",
            CodeCoverageKind::McDc => "mcdc",
            CodeCoverageKind::McDcMasking => "mcdc-masking",
            CodeCoverageKind::Toggle => "toggle",
            CodeCoverageKind::FsmState => "fsm-state",
            CodeCoverageKind::FsmTransition => "fsm-transition",
            CodeCoverageKind::Assertion => "assertion",
        }
    }
    pub fn all() -> Vec<CodeCoverageKind> {
        vec![
            CodeCoverageKind::Statement,
            CodeCoverageKind::Branch,
            CodeCoverageKind::Path,
            CodeCoverageKind::Condition,
            CodeCoverageKind::McDc,
            CodeCoverageKind::McDcMasking,
            CodeCoverageKind::Toggle,
            CodeCoverageKind::FsmState,
            CodeCoverageKind::FsmTransition,
            CodeCoverageKind::Assertion,
        ]
    }
}

/// Census options.
#[derive(Clone, Debug)]
pub struct CodeCoverageOptions {
    /// Widest bitvector state variable auto-selected as an
    /// FSM (domain 2^width values, squared transitions).
    /// Default 4; above 6 refuses by name.
    pub fsm_max_width: u32,
    /// Explicit FSM state variables. Empty = auto-select
    /// every Bool / narrow-bitvector state variable.
    /// Naming a non-state, Int/datatype, or too-wide
    /// variable refuses by name.
    pub fsm_vars: Vec<String>,
    pub toggle_state: bool,
    pub toggle_inputs: bool,
    pub toggle_outputs: bool,
    /// Path census on/off. Default on.
    pub path_coverage: bool,
    /// Most syntactic paths censused for one design
    /// expression site. Default 256; a branching site
    /// over the cap is excluded by name, never partially
    /// censused. Zero or above 1048576 refuses by name.
    pub path_max_per_site: usize,
    /// Most path points in the whole census. Default
    /// 32768; branching sites past the total (in
    /// execution order) are excluded by name. Zero or
    /// above 4194304 refuses by name.
    pub path_max_total: usize,
}

impl Default for CodeCoverageOptions {
    fn default() -> Self {
        CodeCoverageOptions {
            fsm_max_width: 4,
            fsm_vars: Vec::new(),
            toggle_state: true,
            toggle_inputs: true,
            toggle_outputs: true,
            path_coverage: true,
            path_max_per_site: 256,
            path_max_total: 32768,
        }
    }
}

/// One census point with its hit count (zeros included).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeCoveragePoint {
    pub id: String,
    pub kind: CodeCoverageKind,
    pub name: String,
    pub count: u64,
    /// Source span of the statement/expression this point
    /// was lowered from (statement/branch/condition points
    /// built with an encoder source map); `None` for
    /// signal-level points (toggle/FSM/assertion) and for
    /// synthetic encoder assignments.
    pub span: Option<SourceSpan>,
}

/// Per-source-line rollup over spanned statement points:
/// a line is hit when any statement point starting on it
/// was sampled. Branch/condition points refine within
/// the line and are not double-counted here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLineCoverage {
    pub source: usize,
    pub source_name: String,
    pub line: u32,
    pub hit: usize,
    pub total: usize,
}

impl CodeCoveragePoint {
    pub fn hit(&self) -> bool {
        self.count > 0
    }
}

/// A collected code-coverage report over one design census.
#[derive(Clone, Debug)]
pub struct CodeCoverageReport {
    pub design: String,
    pub samples: u64,
    pub enabled: bool,
    /// Labels for point-span source indices; empty when
    /// the census was built without a source map.
    pub source_names: Vec<String>,
    pub points: Vec<CodeCoveragePoint>,
    /// Signals/variables with no finite census in a
    /// category, each with its reason. Never silent.
    pub excluded: Vec<String>,
    /// Sampled operand patterns per MC/DC decision, keyed
    /// `mcdc:{site}:{path}`. Carried so merging runs
    /// recomputes independence pairs over the union.
    pub mcdc_patterns: BTreeMap<String, McDcDecisionPatterns>,
    /// Sampled atomic-condition patterns per masking
    /// MC/DC decision, keyed `mcdc-masking:{site}:{path}`,
    /// with the decision-tree structure needed to
    /// recompute decisiveness on merge.
    pub mcdc_masking_patterns: BTreeMap<String, McDcMaskingDecisionPatterns>,
}

/// Sampled patterns of one MC/DC decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McDcDecisionPatterns {
    /// `and`, `or`, or `implies`.
    pub op: String,
    pub patterns: Vec<Vec<bool>>,
}

/// Sampled patterns of one masking MC/DC decision: the
/// decision-tree structure over atomic conditions
/// `c0`, `c1`, ... in occurrence order (e.g.
/// `or(and(c0,c1),and(c2,c3))`), and the distinct sampled
/// atomic-condition vectors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McDcMaskingDecisionPatterns {
    pub structure: String,
    pub patterns: Vec<Vec<bool>>,
}

impl CodeCoverageReport {
    /// (hit, total) for one category.
    pub fn category(&self, kind: CodeCoverageKind) -> (usize, usize) {
        let mut hit = 0;
        let mut total = 0;
        for p in &self.points {
            if p.kind == kind {
                total += 1;
                if p.hit() {
                    hit += 1;
                }
            }
        }
        (hit, total)
    }
    pub fn hit(&self) -> usize {
        self.points.iter().filter(|p| p.hit()).count()
    }
    pub fn total(&self) -> usize {
        self.points.len()
    }
    pub fn pct(&self) -> f64 {
        if self.total() == 0 {
            100.0
        } else {
            self.hit() as f64 * 100.0 / self.total() as f64
        }
    }
    pub fn category_pct(&self, kind: CodeCoverageKind) -> f64 {
        let (hit, total) = self.category(kind);
        if total == 0 {
            100.0
        } else {
            hit as f64 * 100.0 / total as f64
        }
    }
    /// Every point never hit, in census order.
    pub fn uncovered(&self) -> Vec<&CodeCoveragePoint> {
        self.points.iter().filter(|p| !p.hit()).collect()
    }
    /// Every path point never hit, in census order. An
    /// uncovered path is unobserved, not proven
    /// unreachable: the path census is syntactic and
    /// includes decision combinations no evaluation can
    /// take.
    pub fn uncovered_paths(&self) -> Vec<&CodeCoveragePoint> {
        self.points
            .iter()
            .filter(|p| p.kind == CodeCoverageKind::Path && !p.hit())
            .collect()
    }
    /// Path points of one design expression site
    /// (`step:<target>`, `next:<name>`, `output:<name>`),
    /// in census order. Empty for a straight-line site, a
    /// site excluded by a path cap (named in `excluded`),
    /// or path coverage turned off.
    pub fn path_points(&self, site: &str) -> Vec<&CodeCoveragePoint> {
        let prefix = format!("path:{site}:");
        self.points
            .iter()
            .filter(|p| p.kind == CodeCoverageKind::Path && p.id.starts_with(&prefix))
            .collect()
    }
    pub fn point(&self, id: &str) -> Option<&CodeCoveragePoint> {
        self.points.iter().find(|p| p.id == id)
    }
    pub fn source_name(&self, source: usize) -> String {
        self.source_names
            .get(source)
            .cloned()
            .unwrap_or_else(|| format!("source#{source}"))
    }
    /// Per-source-line rollup over spanned statement
    /// points, sorted by (source, line). Empty when the
    /// census carries no spans.
    pub fn source_lines(&self) -> Vec<SourceLineCoverage> {
        let mut by_line: BTreeMap<(usize, u32), (usize, usize)> = BTreeMap::new();
        for p in &self.points {
            if p.kind != CodeCoverageKind::Statement {
                continue;
            }
            if let Some(span) = p.span {
                let e = by_line
                    .entry((span.source, span.start_line))
                    .or_default();
                e.1 += 1;
                if p.hit() {
                    e.0 += 1;
                }
            }
        }
        by_line
            .into_iter()
            .map(|((source, line), (hit, total))| SourceLineCoverage {
                source,
                source_name: self.source_name(source),
                line,
                hit,
                total,
            })
            .collect()
    }
    /// Lines with no hit statement point.
    pub fn uncovered_lines(&self) -> Vec<SourceLineCoverage> {
        self.source_lines()
            .into_iter()
            .filter(|l| l.hit == 0)
            .collect()
    }
    /// First independence witness per hit MC/DC point, in
    /// point-id order, derived from the pattern sets.
    pub fn mcdc_witnesses(&self) -> Vec<McDcWitness> {
        let mut out = Vec::new();
        for (key, decision) in &self.mcdc_patterns {
            let Some(op) = DecisionOp::from_name(&decision.op) else {
                continue;
            };
            let set: BTreeSet<&Vec<bool>> = decision.patterns.iter().collect();
            let width = decision.patterns.first().map_or(0, |p| p.len());
            for i in 0..width {
                for pattern in &decision.patterns {
                    if !pattern[i] {
                        continue;
                    }
                    let mut flipped = pattern.clone();
                    flipped[i] = false;
                    if set.contains(&flipped) && op.outcome(pattern) != op.outcome(&flipped) {
                        out.push(McDcWitness {
                            point_id: format!("{key}:op{i}"),
                            operand: i,
                            pattern_with_true: pattern.clone(),
                            pattern_with_false: flipped,
                        });
                        break;
                    }
                }
            }
        }
        out.sort_by(|a, b| a.point_id.cmp(&b.point_id));
        out
    }
    /// First masking independence witness per hit
    /// mcdc-masking point, in point-id order, derived
    /// from the pattern sets and decision structures.
    /// A malformed structure yields no witness for that
    /// decision (merge refuses it by name instead).
    pub fn mcdc_masking_witnesses(&self) -> Vec<McDcMaskingWitness> {
        let mut out = Vec::new();
        for (key, decision) in &self.mcdc_masking_patterns {
            let Some(tree) = MaskTree::parse(&decision.structure) else {
                continue;
            };
            let width = decision.patterns.first().map_or(0, |p| p.len());
            if !tree.conditions_exact(width) {
                continue;
            }
            for i in 0..width {
                if let Some((with_true, with_false)) =
                    masking_witness(&tree, &decision.patterns, i)
                {
                    out.push(McDcMaskingWitness {
                        point_id: format!("{key}:cond{i}"),
                        condition: i,
                        pattern_with_true: with_true,
                        pattern_with_false: with_false,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.point_id.cmp(&b.point_id));
        out
    }
    pub fn render(&self) -> String {
        let mut s = format!(
            "code coverage {}: {}/{} points ({:.1}%) over {} samples\n",
            self.design,
            self.hit(),
            self.total(),
            self.pct(),
            self.samples
        );
        for kind in CodeCoverageKind::all() {
            let (hit, total) = self.category(kind);
            if total > 0 {
                s.push_str(&format!(
                    "  {}: {hit}/{total} ({:.1}%)\n",
                    kind.name(),
                    self.category_pct(kind)
                ));
            }
        }
        let lines = self.source_lines();
        if !lines.is_empty() {
            let hit_lines = lines.iter().filter(|l| l.hit > 0).count();
            s.push_str(&format!(
                "  source lines: {hit_lines}/{} ({:.1}%)\n",
                lines.len(),
                hit_lines as f64 * 100.0 / lines.len() as f64
            ));
            for l in lines.iter().filter(|l| l.hit == 0) {
                s.push_str(&format!(
                    "  uncovered line: {}:{}\n",
                    l.source_name, l.line
                ));
            }
        }
        for e in &self.excluded {
            s.push_str(&format!("  excluded: {e}\n"));
        }
        if !self.enabled {
            s.push_str("  (collection disabled)\n");
        }
        s
    }

    /// Machine-readable export, schema
    /// `ratchet.code-coverage/1`. Hand-rolled: no new
    /// dependency.
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\"schema\":\"ratchet.code-coverage/1\",\"design\":");
        json_escape(&self.design, &mut out);
        out.push_str(&format!(
            ",\"enabled\":{},\"samples\":{},\"hit\":{},\"total\":{},\"pct\":{:.4},\"categories\":{{",
            self.enabled,
            self.samples,
            self.hit(),
            self.total(),
            self.pct()
        ));
        for (i, kind) in CodeCoverageKind::all().iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let (hit, total) = self.category(*kind);
            out.push_str(&format!(
                "\"{}\":{{\"hit\":{},\"total\":{},\"pct\":{:.4}}}",
                kind.name(),
                hit,
                total,
                self.category_pct(*kind)
            ));
        }
        out.push_str("},\"source_names\":[");
        for (i, name) in self.source_names.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json_escape(name, &mut out);
        }
        out.push_str("],\"points\":[");
        for (i, p) in self.points.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            json_escape(&p.id, &mut out);
            out.push_str(&format!(",\"kind\":\"{}\",\"name\":", p.kind.name()));
            json_escape(&p.name, &mut out);
            out.push_str(&format!(",\"count\":{}", p.count));
            match p.span {
                Some(span) => out.push_str(&format!(
                    ",\"span\":{{\"source\":{},\"start_line\":{},\"start_col\":{},\"end_line\":{},\"end_col\":{}}}}}",
                    span.source, span.start_line, span.start_col, span.end_line, span.end_col
                )),
                None => out.push_str(",\"span\":null}"),
            }
        }
        out.push_str("],\"lines\":[");
        for (i, l) in self.source_lines().iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"source\":");
            json_escape(&l.source_name, &mut out);
            out.push_str(&format!(
                ",\"line\":{},\"hit\":{},\"total\":{}}}",
                l.line, l.hit, l.total
            ));
        }
        out.push_str("],\"mcdcPatterns\":{");
        for (i, (key, decision)) in self.mcdc_patterns.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json_escape(key, &mut out);
            out.push_str(":{\"op\":");
            json_escape(&decision.op, &mut out);
            out.push_str(",\"patterns\":[");
            for (j, pattern) in decision.patterns.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push('[');
                for (k, bit) in pattern.iter().enumerate() {
                    if k > 0 {
                        out.push(',');
                    }
                    out.push_str(if *bit { "true" } else { "false" });
                }
                out.push(']');
            }
            out.push_str("]}");
        }
        out.push_str("},\"mcdcMaskingPatterns\":{");
        for (i, (key, decision)) in self.mcdc_masking_patterns.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json_escape(key, &mut out);
            out.push_str(":{\"structure\":");
            json_escape(&decision.structure, &mut out);
            out.push_str(",\"patterns\":[");
            for (j, pattern) in decision.patterns.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push('[');
                for (k, bit) in pattern.iter().enumerate() {
                    if k > 0 {
                        out.push(',');
                    }
                    out.push_str(if *bit { "true" } else { "false" });
                }
                out.push(']');
            }
            out.push_str("]}");
        }
        out.push_str("},\"excluded\":[");
        for (i, e) in self.excluded.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json_escape(e, &mut out);
        }
        out.push_str("]}");
        out
    }

    /// UCIS 1.0 XML code-coverage sections, in schema
    /// order inside one `instanceCoverages` (with its
    /// required `id`): `toggleCoverage` (one
    /// `toggleObject` per signal, `toggleBit` per bit,
    /// `toggle` per direction), `blockCoverage`
    /// (`statement` per statement point), `conditionCoverage`
    /// (`expr` per condition / MC/DC independence point,
    /// distinguished by `ratchet_id`), `branchCoverage`
    /// (one `statement` per `ite` site, `branch` per
    /// arm; path points ride a second `branchCoverage`
    /// section with `statementType="path"`, one
    /// `statement` per site and one `branch` per path,
    /// because the UCIS 1.0 schema has no path-coverage
    /// section -- the `ratchet_id` userAttr keeps the
    /// stable point id), `fsmCoverage` (one `fsm` per
    /// variable,
    /// `state` / `stateTransition`), and
    /// `assertionCoverage` (one `assertion` per
    /// obligation class with `passBin`/`failBin`). Every
    /// census point carries its count including zeros;
    /// spanned points put file/line in the schema `id`
    /// element and the full span in `ratchet_span`.
    /// Ratchet-only data (stable point id, samples,
    /// enabled, exclusions) rides `userAttr`. The
    /// document validates against the vendored UCIS 1.0
    /// schema (`crate::ucis::validate_ucis_xml`); debug
    /// builds assert that on every export.
    pub fn to_ucis_xml(&self) -> String {
        let written = crate::ucis::ucis_now();
        let files: Vec<(u64, &str)> = if self.source_names.is_empty() {
            vec![(1, "ratchet-formal")]
        } else {
            self.source_names
                .iter()
                .enumerate()
                .map(|(i, n)| (i as u64 + 1, n.as_str()))
                .collect()
        };
        let mut out = crate::ucis::ucis_prolog(&files, &written);
        out.push_str(&format!(
            "  <instanceCoverages name=\"{0}\" moduleName=\"{0}\" key=\"0\">\n",
            xml_attr(&self.design)
        ));
        out.push_str("    <id file=\"1\" line=\"1\" inlineCount=\"1\"/>\n");
        let pts = |kind: CodeCoverageKind| -> Vec<&CodeCoveragePoint> {
            self.points.iter().filter(|p| p.kind == kind).collect()
        };
        // Schema STATEMENT_ID for a point: its span when
        // attributed, else the placeholder source.
        let id_xml = |indent: &str, p: &CodeCoveragePoint| -> String {
            match p.span {
                Some(span) => format!(
                    "{indent}<id file=\"{}\" line=\"{}\" inlineCount=\"1\"/>\n",
                    span.source + 1,
                    span.start_line.max(1)
                ),
                None => format!("{indent}<id file=\"1\" line=\"1\" inlineCount=\"1\"/>\n"),
            }
        };
        // A BIN element: contents count plus the stable
        // id / span userAttrs.
        let bin_xml = |out: &mut String, indent: &str, elem: &str, p: &CodeCoveragePoint| {
            out.push_str(&format!("{indent}<{elem}>\n"));
            out.push_str(&format!(
                "{indent}  <contents coverageCount=\"{}\"/>\n",
                p.count
            ));
            xml_user_attr(out, &format!("{indent}  "), "ratchet_id", &p.id);
            if let Some(span) = p.span {
                xml_user_attr(
                    out,
                    &format!("{indent}  "),
                    "ratchet_span",
                    &span.render(&self.source_name(span.source)),
                );
            }
            out.push_str(&format!("{indent}</{elem}>\n"));
        };
        // Group points by a key, first-seen order.
        fn group<'a>(
            points: Vec<&'a CodeCoveragePoint>,
            key: impl Fn(&CodeCoveragePoint) -> String,
        ) -> Vec<(String, Vec<&'a CodeCoveragePoint>)> {
            let mut groups: Vec<(String, Vec<&CodeCoveragePoint>)> = Vec::new();
            for p in points {
                let k = key(p);
                match groups.iter_mut().find(|(g, _)| *g == k) {
                    Some((_, v)) => v.push(p),
                    None => groups.push((k, vec![p])),
                }
            }
            groups
        }

        // Toggle: "state:mode[0] 0->1" grouped by signal.
        let toggles = pts(CodeCoverageKind::Toggle);
        if !toggles.is_empty() {
            out.push_str("    <toggleCoverage>\n");
            let signal = |p: &CodeCoveragePoint| {
                let lhs = p.name.rsplit_once(' ').map(|(l, _)| l).unwrap_or(&p.name);
                lhs.split_once('[')
                    .map(|(s, _)| s.to_string())
                    .unwrap_or_else(|| lhs.to_string())
            };
            for (sig, points) in group(toggles, signal) {
                out.push_str(&format!(
                    "      <toggleObject name=\"{0}\" key=\"{0}\">\n",
                    xml_attr(&sig)
                ));
                out.push_str(&id_xml("        ", points[0]));
                let bit = |p: &CodeCoveragePoint| {
                    p.name
                        .rsplit_once(' ')
                        .map(|(l, _)| l.to_string())
                        .unwrap_or_else(|| p.name.clone())
                };
                for (bit_name, bit_points) in group(points, bit) {
                    out.push_str(&format!(
                        "        <toggleBit name=\"{0}\" key=\"{0}\">\n",
                        xml_attr(&bit_name)
                    ));
                    for p in bit_points {
                        let dir = p.name.rsplit_once(' ').map(|(_, d)| d).unwrap_or("");
                        let (from, to) = dir.split_once("->").unwrap_or(("0", "1"));
                        out.push_str(&format!(
                            "          <toggle from=\"{}\" to=\"{}\">\n",
                            xml_attr(from),
                            xml_attr(to)
                        ));
                        bin_xml(&mut out, "            ", "bin", p);
                        out.push_str("          </toggle>\n");
                    }
                    out.push_str("        </toggleBit>\n");
                }
                out.push_str("      </toggleObject>\n");
            }
            out.push_str("    </toggleCoverage>\n");
        }

        // Statement: blockCoverage > statement.
        let statements = pts(CodeCoverageKind::Statement);
        if !statements.is_empty() {
            out.push_str("    <blockCoverage>\n");
            for p in statements {
                out.push_str("      <statement>\n");
                out.push_str(&id_xml("        ", p));
                bin_xml(&mut out, "        ", "bin", p);
                xml_user_attr(&mut out, "        ", "ratchet_name", &p.name);
                out.push_str("      </statement>\n");
            }
            out.push_str("    </blockCoverage>\n");
        }

        // Condition + MC/DC (unique-cause and masking):
        // conditionCoverage > expr, one per point.
        let conditions: Vec<&CodeCoveragePoint> = self
            .points
            .iter()
            .filter(|p| {
                matches!(
                    p.kind,
                    CodeCoverageKind::Condition
                        | CodeCoverageKind::McDc
                        | CodeCoverageKind::McDcMasking
                )
            })
            .collect();
        if !conditions.is_empty() {
            out.push_str("    <conditionCoverage>\n");
            for (i, p) in conditions.iter().enumerate() {
                out.push_str(&format!(
                    "      <expr name=\"{}\" key=\"{}\" exprString=\"{}\" \
                     index=\"{i}\" width=\"1\">\n",
                    xml_attr(&p.name),
                    xml_attr(&p.id),
                    xml_attr(&p.name)
                ));
                out.push_str(&id_xml("        ", p));
                out.push_str(&format!(
                    "        <subExpr>{}</subExpr>\n",
                    xml_attr(&p.name)
                ));
                bin_xml(&mut out, "        ", "bin", p);
                out.push_str("      </expr>\n");
            }
            out.push_str("    </conditionCoverage>\n");
        }

        // Branch: one statement per ite site, branch per arm.
        let branches = pts(CodeCoverageKind::Branch);
        if !branches.is_empty() {
            out.push_str("    <branchCoverage>\n");
            let site = |p: &CodeCoveragePoint| {
                p.name
                    .split_once(" ite@")
                    .map(|(s, _)| s.to_string())
                    .unwrap_or_else(|| p.name.clone())
            };
            for (site_name, points) in group(branches, site) {
                out.push_str(&format!(
                    "      <statement statementType=\"ite\" branchExpr=\"{}\">\n",
                    xml_attr(&site_name)
                ));
                out.push_str(&id_xml("        ", points[0]));
                for p in points {
                    out.push_str("        <branch>\n");
                    out.push_str(&id_xml("          ", p));
                    bin_xml(&mut out, "          ", "branchBin", p);
                    xml_user_attr(&mut out, "          ", "ratchet_name", &p.name);
                    out.push_str("        </branch>\n");
                }
                out.push_str("      </statement>\n");
            }
            out.push_str("    </branchCoverage>\n");
        }

        // Path: UCIS 1.0 has no path section, so paths
        // ride a second branchCoverage section (schema
        // order allows repeats before fsmCoverage), one
        // statement per site, one branch per path.
        let paths = pts(CodeCoverageKind::Path);
        if !paths.is_empty() {
            out.push_str("    <branchCoverage>\n");
            let site = |p: &CodeCoveragePoint| {
                p.name
                    .split_once(" path ")
                    .map(|(s, _)| s.to_string())
                    .unwrap_or_else(|| p.name.clone())
            };
            for (site_name, points) in group(paths, site) {
                out.push_str(&format!(
                    "      <statement statementType=\"path\" branchExpr=\"{}\">\n",
                    xml_attr(&site_name)
                ));
                out.push_str(&id_xml("        ", points[0]));
                for p in points {
                    out.push_str("        <branch>\n");
                    out.push_str(&id_xml("          ", p));
                    bin_xml(&mut out, "          ", "branchBin", p);
                    xml_user_attr(&mut out, "          ", "ratchet_name", &p.name);
                    out.push_str("        </branch>\n");
                }
                out.push_str("      </statement>\n");
            }
            out.push_str("    </branchCoverage>\n");
        }

        // FSM: one fsm per variable; states then transitions.
        let fsm_states = pts(CodeCoverageKind::FsmState);
        let fsm_trans = pts(CodeCoverageKind::FsmTransition);
        if !fsm_states.is_empty() || !fsm_trans.is_empty() {
            out.push_str("    <fsmCoverage>\n");
            let state_var = |p: &CodeCoveragePoint| {
                p.name
                    .split_once('=')
                    .map(|(v, _)| v.to_string())
                    .unwrap_or_else(|| p.name.clone())
            };
            let trans_var = |p: &CodeCoveragePoint| {
                p.name
                    .split_once(' ')
                    .map(|(v, _)| v.to_string())
                    .unwrap_or_else(|| p.name.clone())
            };
            let mut vars: Vec<String> = Vec::new();
            for p in fsm_states.iter().chain(fsm_trans.iter()) {
                let v = if p.kind == CodeCoverageKind::FsmState {
                    state_var(p)
                } else {
                    trans_var(p)
                };
                if !vars.contains(&v) {
                    vars.push(v);
                }
            }
            for var in vars {
                out.push_str(&format!(
                    "      <fsm name=\"{}\">\n",
                    xml_attr(&var)
                ));
                for p in fsm_states.iter().filter(|p| state_var(p) == var) {
                    let value = p.name.split_once('=').map(|(_, v)| v).unwrap_or("");
                    out.push_str(&format!(
                        "        <state stateName=\"{}\" stateValue=\"{}\">\n",
                        xml_attr(&p.name),
                        xml_attr(value)
                    ));
                    bin_xml(&mut out, "          ", "stateBin", p);
                    out.push_str("        </state>\n");
                }
                for p in fsm_trans.iter().filter(|p| trans_var(p) == var) {
                    let dir = p.name.split_once(' ').map(|(_, d)| d).unwrap_or("");
                    let (from, to) = dir.split_once("->").unwrap_or(("0", "0"));
                    out.push_str("        <stateTransition>\n");
                    out.push_str(&format!(
                        "          <state>{}</state>\n",
                        xml_attr(from)
                    ));
                    out.push_str(&format!("          <state>{}</state>\n", xml_attr(to)));
                    bin_xml(&mut out, "          ", "transitionBin", p);
                    out.push_str("        </stateTransition>\n");
                }
                out.push_str("      </fsm>\n");
            }
            out.push_str("    </fsmCoverage>\n");
        }

        // Assertion: one assertion per obligation class.
        let assertions = pts(CodeCoverageKind::Assertion);
        if !assertions.is_empty() {
            out.push_str("    <assertionCoverage>\n");
            let class = |p: &CodeCoveragePoint| {
                p.name
                    .rsplit_once(' ')
                    .map(|(c, _)| c.to_string())
                    .unwrap_or_else(|| p.name.clone())
            };
            for (class_name, points) in group(assertions, class) {
                out.push_str(&format!(
                    "      <assertion name=\"{}\" assertionKind=\"obligation\">\n",
                    xml_attr(&class_name)
                ));
                for p in points
                    .iter()
                    .filter(|p| {
                        !matches!(
                            p.name.rsplit_once(' ').map(|(_, s)| s),
                            Some("pass") | Some("fail")
                        )
                    })
                {
                    bin_xml(&mut out, "        ", "coverBin", p);
                }
                // Schema order: cover, pass, fail, ... --
                // emit pass before fail regardless of census
                // order.
                for (suffix, elem) in [("pass", "passBin"), ("fail", "failBin")] {
                    for p in points
                        .iter()
                        .filter(|p| p.name.rsplit_once(' ').map(|(_, s)| s) == Some(suffix))
                    {
                        bin_xml(&mut out, "        ", elem, p);
                    }
                }
                out.push_str("      </assertion>\n");
            }
            out.push_str("    </assertionCoverage>\n");
        }

        xml_user_attr(
            &mut out,
            "    ",
            "ratchet_samples",
            &self.samples.to_string(),
        );
        xml_user_attr(
            &mut out,
            "    ",
            "ratchet_enabled",
            if self.enabled { "true" } else { "false" },
        );
        for e in &self.excluded {
            xml_user_attr(&mut out, "    ", "ratchet_excluded", e);
        }
        out.push_str("  </instanceCoverages>\n");
        out.push_str("</UCIS>\n");
        debug_assert!(
            crate::ucis::validate_ucis_xml(&out).is_ok(),
            "code-coverage UCIS export must validate against the vendored schema: {:?}",
            crate::ucis::validate_ucis_xml(&out)
        );
        out
    }

}

/// Merge runs over the identical census: counts and samples
/// sum, `enabled` is true when any run collected. MC/DC
/// (unique-cause and masking) pattern sets union and pair
/// counts recompute over the
/// union, so a merged report equals one collector that
/// sampled every run. Design,
/// point set, or exclusion mismatch refuses by name --
/// never a partial merge.
pub fn merge_code_coverage_reports(reports: &[CodeCoverageReport]) -> Res<CodeCoverageReport> {
    let Some(first) = reports.first() else {
        return refused("code coverage merge: no reports".into());
    };
    let mut merged = first.clone();
    for r in &reports[1..] {
        if r.design != merged.design
            || r.excluded != merged.excluded
            || r.source_names != merged.source_names
            || r.points.len() != merged.points.len()
            || r.points.iter().zip(merged.points.iter()).any(|(a, b)| {
                a.id != b.id || a.kind != b.kind || a.name != b.name || a.span != b.span
            })
        {
            return refused(format!(
                "code coverage merge: census mismatch between `{}` and `{}` (design, point set, or exclusions differ)",
                merged.design, r.design
            ));
        }
        merged.samples += r.samples;
        merged.enabled = merged.enabled || r.enabled;
        for (a, b) in r.points.iter().zip(merged.points.iter_mut()) {
            b.count += a.count;
        }
        for (key, decision) in &r.mcdc_patterns {
            match merged.mcdc_patterns.get_mut(key) {
                Some(existing) => {
                    if existing.op != decision.op {
                        return refused(format!(
                            "code coverage merge: MC/DC decision `{key}` op mismatch (`{}` vs `{}`)",
                            existing.op, decision.op
                        ));
                    }
                    for pattern in &decision.patterns {
                        if !existing.patterns.contains(pattern) {
                            existing.patterns.push(pattern.clone());
                        }
                    }
                    existing.patterns.sort();
                }
                None => {
                    merged.mcdc_patterns.insert(key.clone(), decision.clone());
                }
            }
        }
        for (key, decision) in &r.mcdc_masking_patterns {
            match merged.mcdc_masking_patterns.get_mut(key) {
                Some(existing) => {
                    if existing.structure != decision.structure {
                        return refused(format!(
                            "code coverage merge: masking MC/DC decision `{key}` structure mismatch (`{}` vs `{}`)",
                            existing.structure, decision.structure
                        ));
                    }
                    for pattern in &decision.patterns {
                        if !existing.patterns.contains(pattern) {
                            existing.patterns.push(pattern.clone());
                        }
                    }
                    existing.patterns.sort();
                }
                None => {
                    merged
                        .mcdc_masking_patterns
                        .insert(key.clone(), decision.clone());
                }
            }
        }
    }
    // Recompute MC/DC pair counts over the unioned patterns
    // (the summed counts above would miss pairs split
    // across runs and double-count pairs seen in two runs).
    for point in merged.points.iter_mut() {
        if point.kind == CodeCoverageKind::McDc {
            point.count = 0;
        }
    }
    let decisions: Vec<(String, McDcDecisionPatterns)> = merged
        .mcdc_patterns
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (key, decision) in &decisions {
        let Some(op) = DecisionOp::from_name(&decision.op) else {
            return refused(format!(
                "code coverage merge: MC/DC decision `{key}` has unknown op `{}`",
                decision.op
            ));
        };
        let set: BTreeSet<&Vec<bool>> = decision.patterns.iter().collect();
        let width = decision.patterns.first().map_or(0, |p| p.len());
        for i in 0..width {
            let mut pairs = 0u64;
            for pattern in &decision.patterns {
                if !pattern[i] {
                    continue;
                }
                let mut flipped = pattern.clone();
                flipped[i] = false;
                if set.contains(&flipped) && op.outcome(pattern) != op.outcome(&flipped) {
                    pairs += 1;
                }
            }
            let id = format!("{key}:op{i}");
            if let Some(point) = merged.points.iter_mut().find(|p| p.id == id) {
                point.count = pairs;
            }
        }
    }
    // Same recomputation for masking MC/DC over the
    // unioned atomic-condition patterns; a malformed
    // structure or a pattern whose width disagrees with
    // the structure refuses by name.
    for point in merged.points.iter_mut() {
        if point.kind == CodeCoverageKind::McDcMasking {
            point.count = 0;
        }
    }
    let masking: Vec<(String, McDcMaskingDecisionPatterns)> = merged
        .mcdc_masking_patterns
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (key, decision) in &masking {
        let Some(tree) = MaskTree::parse(&decision.structure) else {
            return refused(format!(
                "code coverage merge: masking MC/DC decision `{key}` has malformed structure `{}`",
                decision.structure
            ));
        };
        let width = tree.condition_count();
        if !tree.conditions_exact(width)
            || decision.patterns.iter().any(|p| p.len() != width)
        {
            return refused(format!(
                "code coverage merge: masking MC/DC decision `{key}` structure `{}` disagrees with its pattern width",
                decision.structure
            ));
        }
        for (i, pairs) in masking_pair_counts(&tree, &decision.patterns)
            .into_iter()
            .enumerate()
        {
            let id = format!("{key}:cond{i}");
            if let Some(point) = merged.points.iter_mut().find(|p| p.id == id) {
                point.count = pairs;
            }
        }
    }
    Ok(merged)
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

fn xml_escape(s: &str, attr: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\'' if attr => out.push_str("&apos;"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("&#x{:X};", c as u32));
            }
            c => out.push(c),
        }
    }
}

fn xml_attr(s: &str) -> String {
    let mut out = String::new();
    xml_escape(s, true, &mut out);
    out
}

fn xml_user_attr(out: &mut String, indent: &str, key: &str, value: &str) {
    let mut text = String::new();
    xml_escape(value, false, &mut text);
    out.push_str(&format!(
        "{indent}<userAttr key=\"{key}\" type=\"str\">{text}</userAttr>\n"
    ));
}

/// One toggle signal: category, name, width.
#[derive(Clone)]
struct ToggleSignal {
    category: &'static str,
    name: String,
    width: u32,
}

/// First unique-cause MC/DC independence witness for one
/// operand: the two sampled operand patterns of its
/// decision, differing only in that operand, with opposite
/// decision outcomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McDcWitness {
    pub point_id: String,
    pub operand: usize,
    pub pattern_with_true: Vec<bool>,
    pub pattern_with_false: Vec<bool>,
}

/// First masking MC/DC independence witness for one atomic
/// condition occurrence: the two sampled condition vectors
/// of its decision, differing in that condition (other
/// conditions may differ where masked) with opposite
/// decision outcomes and the condition decisive in both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McDcMaskingWitness {
    pub point_id: String,
    pub condition: usize,
    pub pattern_with_true: Vec<bool>,
    pub pattern_with_false: Vec<bool>,
}

/// Code-coverage collector bound to one transition system
/// census.
pub struct CodeCoverage {
    ts: TransitionSystem,
    source_names: Vec<String>,
    points: Vec<CodeCoveragePoint>,
    index: BTreeMap<String, usize>,
    excluded: Vec<String>,
    toggle_signals: Vec<ToggleSignal>,
    fsm_vars: Vec<String>,
    /// Sites with a path census (branching and within
    /// both path caps); sampling bumps exactly these.
    path_sites: BTreeSet<String>,
    samples: u64,
    enabled: bool,
    /// Distinct sampled operand patterns per decision,
    /// keyed `mcdc:{site}:{path}`. Persists across
    /// `begin_run` and disabled gaps: an independence pair
    /// is two evaluations, not a continuity claim.
    mcdc_patterns: BTreeMap<String, (DecisionOp, BTreeSet<Vec<bool>>)>,
    mcdc_witnesses: BTreeMap<String, McDcWitness>,
    /// Distinct sampled atomic-condition vectors per
    /// maximal decision tree, keyed
    /// `mcdc-masking:{site}:{path}`. Same persistence as
    /// `mcdc_patterns`.
    mcdc_masking_patterns: BTreeMap<String, (MaskTree, BTreeSet<Vec<bool>>)>,
    mcdc_masking_witnesses: BTreeMap<String, McDcMaskingWitness>,
    /// Previous tick's toggle signal values, keyed
    /// `category:name`. Cleared by `begin_run` and by
    /// turning collection off, so a discontinuity never
    /// fabricates a transition.
    prev: BTreeMap<String, u128>,
}

impl CodeCoverage {
    pub fn new(ts: TransitionSystem) -> Res<CodeCoverage> {
        Self::with_options(ts, CodeCoverageOptions::default())
    }

    /// Collector over an encoded design, with source-span
    /// attribution from `Encoded::source_map`.
    pub fn from_encoded(enc: &Encoded) -> Res<CodeCoverage> {
        Self::with_source_map(
            enc.ts.clone(),
            CodeCoverageOptions::default(),
            &enc.source_map,
        )
    }

    pub fn with_source_map(
        ts: TransitionSystem,
        options: CodeCoverageOptions,
        source_map: &SourceMap,
    ) -> Res<CodeCoverage> {
        Self::build(ts, options, Some(source_map))
    }

    pub fn with_options(ts: TransitionSystem, options: CodeCoverageOptions) -> Res<CodeCoverage> {
        Self::build(ts, options, None)
    }

    fn build(
        ts: TransitionSystem,
        options: CodeCoverageOptions,
        source_map: Option<&SourceMap>,
    ) -> Res<CodeCoverage> {
        if options.path_max_per_site == 0 || options.path_max_per_site > 1_048_576 {
            return refused(format!(
                "code coverage: path_max_per_site {} outside 1..=1048576",
                options.path_max_per_site
            ));
        }
        if options.path_max_total == 0 || options.path_max_total > 4_194_304 {
            return refused(format!(
                "code coverage: path_max_total {} outside 1..=4194304",
                options.path_max_total
            ));
        }
        if options.fsm_max_width > 6 {
            return refused(format!(
                "code coverage: fsm_max_width {} > 6 (transition census would exceed 4096 points per variable)",
                options.fsm_max_width
            ));
        }
        let mut points: Vec<CodeCoveragePoint> = Vec::new();
        let mut excluded: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut add = |points: &mut Vec<CodeCoveragePoint>,
                       kind: CodeCoverageKind,
                       id: String,
                       name: String,
                       span: Option<SourceSpan>|
         -> Res<()> {
            if !seen.insert(id.clone()) {
                return refused(format!(
                    "code coverage census of {}: duplicate point `{id}`",
                    ts.name
                ));
            }
            points.push(CodeCoveragePoint {
                id,
                kind,
                name,
                count: 0,
                span,
            });
            Ok(())
        };

        // Source-map validation: span vectors parallel to
        // the transition system, span sources named. Drift
        // refuses by name instead of misattributing lines.
        let source_names: Vec<String> = match source_map {
            Some(map) => {
                for (what, spans, total) in [
                    ("step", &map.step_spans, ts.step.len()),
                    ("next_state", &map.next_state_spans, ts.next_state.len()),
                    ("outputs", &map.output_spans, ts.outputs.len()),
                ] {
                    if spans.len() != total {
                        return refused(format!(
                            "code coverage census of {}: source map {what} spans {} for {total} sites (drifted source map; rebuild from the same encoding)",
                            ts.name,
                            spans.len()
                        ));
                    }
                    for span in spans.iter().flatten() {
                        if span.source >= map.source_names.len() {
                            return refused(format!(
                                "code coverage census of {}: source span names source {} but the map labels {} sources",
                                ts.name,
                                span.source,
                                map.source_names.len()
                            ));
                        }
                        if span.start_line == 0 {
                            return refused(format!(
                                "code coverage census of {}: source span with line 0 (synthesized location; encoder maps those to no span)",
                                ts.name
                            ));
                        }
                    }
                }
                map.source_names.clone()
            }
            None => Vec::new(),
        };
        let span_at = |spans: Option<&Vec<Option<SourceSpan>>>, i: usize| {
            spans.and_then(|v| v.get(i).copied()).flatten()
        };

        // Design expression sites, in execution order.
        let mut sites: Vec<(String, &Expr, Option<SourceSpan>)> = Vec::new();
        for (i, a) in ts.step.iter().enumerate() {
            sites.push((
                format!("step:{}", a.target),
                &a.expr,
                span_at(source_map.map(|m| &m.step_spans), i),
            ));
        }
        for (i, (name, e)) in ts.next_state.iter().enumerate() {
            sites.push((
                format!("next:{name}"),
                e,
                span_at(source_map.map(|m| &m.next_state_spans), i),
            ));
        }
        for (i, (name, e)) in ts.outputs.iter().enumerate() {
            sites.push((
                format!("output:{name}"),
                e,
                span_at(source_map.map(|m| &m.output_spans), i),
            ));
        }

        // Census validation: concrete-evaluable expressions
        // over defined variables only.
        let mut defined: BTreeSet<String> = BTreeSet::new();
        for v in ts.state.iter().chain(ts.inputs.iter()) {
            defined.insert(v.name.clone());
        }
        for a in &ts.step {
            validate_expr(&ts.name, &format!("step:{}", a.target), &a.expr, &defined)?;
            defined.insert(a.target.clone());
        }
        for (site, e, _) in sites.iter().skip(ts.step.len()) {
            validate_expr(&ts.name, site, e, &defined)?;
        }
        for (class, e) in &ts.obligations {
            validate_expr(&ts.name, &format!("obligation:{class}"), e, &defined)?;
        }

        let mut spanned_statements = 0usize;
        let mut path_sites: BTreeSet<String> = BTreeSet::new();
        let mut path_total = 0usize;
        for (site, e, span) in &sites {
            if span.is_some() {
                spanned_statements += 1;
            }
            add(
                &mut points,
                CodeCoverageKind::Statement,
                format!("statement:{site}"),
                site.clone(),
                *span,
            )?;
            census_expr(site, e, "root", *span, false, &mut points, &mut add)?;
            // Path census for this site: every syntactic
            // combination of reached `ite` decisions, or a
            // named exclusion when a cap would be exceeded
            // (never a partial census).
            if options.path_coverage && contains_ite(e) {
                let count = path_count_capped(e, options.path_max_per_site);
                if count > options.path_max_per_site {
                    excluded.push(format!(
                        "path {site}: more than {} syntactic paths (path_max_per_site {}); site excluded from the path census, raise the cap or disable path coverage",
                        options.path_max_per_site, options.path_max_per_site
                    ));
                } else if path_total + count > options.path_max_total {
                    excluded.push(format!(
                        "path {site}: {count} paths would exceed path_max_total {} (already {path_total}); site excluded from the path census, raise the cap or disable path coverage",
                        options.path_max_total
                    ));
                } else {
                    for decisions in expr_paths(e, "root") {
                        let signature = path_signature(&decisions);
                        add(
                            &mut points,
                            CodeCoverageKind::Path,
                            format!("path:{site}:{signature}"),
                            format!("{site} path {signature}"),
                            *span,
                        )?;
                    }
                    path_total += count;
                    path_sites.insert(site.clone());
                }
            }
        }
        // Source-span attribution census, never silent.
        match source_map {
            None => excluded.push(
                "source-span: no encoder source map (hand-built transition system); statement points are SSA sites with no source-line mapping"
                    .to_string(),
            ),
            Some(_) if spanned_statements < sites.len() => excluded.push(format!(
                "source-span: {}/{} statement points carry a source span; the rest are synthetic encoder assignments outside any source statement",
                spanned_statements,
                sites.len()
            )),
            Some(_) => {}
        }

        // Toggle census.
        let mut toggle_signals: Vec<ToggleSignal> = Vec::new();
        let mut toggle_of = |category: &'static str,
                             name: &str,
                             sort: Sort,
                             points: &mut Vec<CodeCoveragePoint>,
                             excluded: &mut Vec<String>,
                             signals: &mut Vec<ToggleSignal>|
         -> Res<()> {
            let width = match sort {
                Sort::Bool => 1,
                Sort::Bv(w) if (1..=128).contains(&w) => w,
                Sort::Bv(w) => {
                    excluded.push(format!(
                        "toggle {category}:{name}: bitvector width {w} has no per-bit census"
                    ));
                    return Ok(());
                }
                Sort::Int => {
                    excluded.push(format!(
                        "toggle {category}:{name}: Int signal has no finite bit census"
                    ));
                    return Ok(());
                }
                Sort::Data(d) => {
                    excluded.push(format!(
                        "toggle {category}:{name}: datatype `{d}` signal has no bit census"
                    ));
                    return Ok(());
                }
            };
            for bit in 0..width {
                for dir in ["0->1", "1->0"] {
                    add(
                        points,
                        CodeCoverageKind::Toggle,
                        format!("toggle:{category}:{name}[{bit}]:{dir}"),
                        format!("{category}:{name}[{bit}] {dir}"),
                        None,
                    )?;
                }
            }
            signals.push(ToggleSignal {
                category,
                name: name.to_string(),
                width,
            });
            Ok(())
        };
        if options.toggle_state {
            for v in &ts.state {
                toggle_of(
                    "state",
                    &v.name,
                    v.sort,
                    &mut points,
                    &mut excluded,
                    &mut toggle_signals,
                )?;
            }
        }
        if options.toggle_inputs {
            for v in &ts.inputs {
                toggle_of(
                    "input",
                    &v.name,
                    v.sort,
                    &mut points,
                    &mut excluded,
                    &mut toggle_signals,
                )?;
            }
        }
        if options.toggle_outputs {
            for (name, e) in &ts.outputs {
                toggle_of(
                    "output",
                    name,
                    e.sort(),
                    &mut points,
                    &mut excluded,
                    &mut toggle_signals,
                )?;
            }
        }

        // FSM census.
        let mut fsm_vars: Vec<String> = Vec::new();
        let fsm_domain = |sort: Sort| -> Option<u128> {
            match sort {
                Sort::Bool => Some(2),
                Sort::Bv(w) if w >= 1 && w <= options.fsm_max_width => Some(1u128 << w),
                _ => None,
            }
        };
        if options.fsm_vars.is_empty() {
            for v in &ts.state {
                match fsm_domain(v.sort) {
                    Some(_) => fsm_vars.push(v.name.clone()),
                    None => excluded.push(format!(
                        "fsm state:{}: sort {:?} has no small finite domain (fsm_max_width {})",
                        v.name, v.sort, options.fsm_max_width
                    )),
                }
            }
        } else {
            for name in &options.fsm_vars {
                let Some(v) = ts.state.iter().find(|v| &v.name == name) else {
                    return refused(format!(
                        "code coverage: fsm_vars names `{name}`, not a state variable of {}",
                        ts.name
                    ));
                };
                if fsm_domain(v.sort).is_none() {
                    return refused(format!(
                        "code coverage: fsm_vars `{name}` sort {:?} has no small finite domain (fsm_max_width {})",
                        v.sort, options.fsm_max_width
                    ));
                }
                if fsm_vars.contains(name) {
                    return refused(format!("code coverage: fsm_vars duplicates `{name}`"));
                }
                fsm_vars.push(name.clone());
            }
        }
        for name in &fsm_vars {
            let v = ts.state.iter().find(|v| &v.name == name).unwrap();
            let domain = fsm_domain(v.sort).unwrap();
            for value in 0..domain {
                add(
                    &mut points,
                    CodeCoverageKind::FsmState,
                    format!("fsm-state:{name}={value}"),
                    format!("{name}={value}"),
                    None,
                )?;
            }
            for from in 0..domain {
                for to in 0..domain {
                    add(
                        &mut points,
                        CodeCoverageKind::FsmTransition,
                        format!("fsm-transition:{name}:{from}->{to}"),
                        format!("{name} {from}->{to}"),
                        None,
                    )?;
                }
            }
        }

        // Assertion census: encoder obligation classes.
        let mut classes: BTreeSet<&str> = BTreeSet::new();
        for (class, _) in &ts.obligations {
            if !classes.insert(class.as_str()) {
                return refused(format!(
                    "code coverage census of {}: duplicate obligation class `{class}`",
                    ts.name
                ));
            }
            for outcome in ["pass", "fail"] {
                add(
                    &mut points,
                    CodeCoverageKind::Assertion,
                    format!("assertion:{class}:{outcome}"),
                    format!("{class} {outcome}"),
                    None,
                )?;
            }
        }

        let index = points
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id.clone(), i))
            .collect();
        Ok(CodeCoverage {
            ts,
            source_names,
            points,
            index,
            excluded,
            toggle_signals,
            fsm_vars,
            path_sites,
            samples: 0,
            enabled: true,
            mcdc_patterns: BTreeMap::new(),
            mcdc_witnesses: BTreeMap::new(),
            mcdc_masking_patterns: BTreeMap::new(),
            mcdc_masking_witnesses: BTreeMap::new(),
            prev: BTreeMap::new(),
        })
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }
    /// Runtime on/off. Turning off clears toggle continuity;
    /// counts already collected are preserved.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.prev.clear();
        }
    }
    pub fn with_enabled(mut self, enabled: bool) -> CodeCoverage {
        self.set_enabled(enabled);
        self
    }
    /// Start a new run: toggle continuity resets, counts do
    /// not.
    pub fn begin_run(&mut self) {
        self.prev.clear();
    }
    pub fn samples(&self) -> u64 {
        self.samples
    }
    /// First independence witness per hit MC/DC point, in
    /// point-id order.
    pub fn mcdc_witnesses(&self) -> Vec<McDcWitness> {
        self.mcdc_witnesses.values().cloned().collect()
    }
    /// First masking independence witness per hit
    /// mcdc-masking point, in point-id order.
    pub fn mcdc_masking_witnesses(&self) -> Vec<McDcMaskingWitness> {
        self.mcdc_masking_witnesses.values().cloned().collect()
    }

    /// Record one reached decision evaluation for MC/DC.
    /// A repeated pattern adds nothing; a new pattern pairs
    /// with each already-seen pattern differing in exactly
    /// one operand whose flip changes the outcome.
    fn record_mcdc(&mut self, site: &str, path: &str, op: DecisionOp, pattern: Vec<bool>) {
        let key = format!("mcdc:{site}:{path}");
        let seen = &mut self
            .mcdc_patterns
            .entry(key.clone())
            .or_insert_with(|| (op, BTreeSet::new()))
            .1;
        if seen.contains(&pattern) {
            return;
        }
        let outcome = op.outcome(&pattern);
        let mut hits: Vec<(usize, Vec<bool>)> = Vec::new();
        for i in 0..pattern.len() {
            let mut flipped = pattern.clone();
            flipped[i] = !flipped[i];
            if seen.contains(&flipped) && op.outcome(&flipped) != outcome {
                hits.push((i, flipped));
            }
        }
        seen.insert(pattern.clone());
        for (i, flipped) in hits {
            let point_id = format!("{key}:op{i}");
            self.bump(&point_id);
            self.mcdc_witnesses
                .entry(point_id.clone())
                .or_insert_with(|| {
                    let (pattern_with_true, pattern_with_false) = if pattern[i] {
                        (pattern.clone(), flipped)
                    } else {
                        (flipped, pattern.clone())
                    };
                    McDcWitness {
                        point_id,
                        operand: i,
                        pattern_with_true,
                        pattern_with_false,
                    }
                });
        }
    }
    /// Record one reached maximal-decision evaluation for
    /// masking MC/DC. A repeated condition vector adds
    /// nothing; a new vector pairs with each already-seen
    /// vector that forms a masking independence pair for
    /// some condition.
    fn record_mcdc_masking(
        &mut self,
        site: &str,
        path: &str,
        tree: MaskTree,
        pattern: Vec<bool>,
    ) {
        let key = format!("mcdc-masking:{site}:{path}");
        let entry = self
            .mcdc_masking_patterns
            .entry(key.clone())
            .or_insert_with(|| (tree.clone(), BTreeSet::new()));
        if entry.1.contains(&pattern) {
            return;
        }
        let mut hits: Vec<(usize, Vec<bool>)> = Vec::new();
        for seen in &entry.1 {
            for i in 0..pattern.len() {
                if is_masking_pair(&tree, &pattern, seen, i) {
                    hits.push((i, seen.clone()));
                }
            }
        }
        entry.1.insert(pattern.clone());
        for (i, other) in hits {
            let point_id = format!("{key}:cond{i}");
            self.bump(&point_id);
            self.mcdc_masking_witnesses
                .entry(point_id.clone())
                .or_insert_with(|| {
                    let (pattern_with_true, pattern_with_false) = if pattern[i] {
                        (pattern.clone(), other)
                    } else {
                        (other, pattern.clone())
                    };
                    McDcMaskingWitness {
                        point_id,
                        condition: i,
                        pattern_with_true,
                        pattern_with_false,
                    }
                });
        }
    }
    pub fn report(&self) -> CodeCoverageReport {
        CodeCoverageReport {
            design: self.ts.name.clone(),
            samples: self.samples,
            enabled: self.enabled,
            source_names: self.source_names.clone(),
            points: self.points.clone(),
            excluded: self.excluded.clone(),
            mcdc_patterns: self
                .mcdc_patterns
                .iter()
                .map(|(key, (op, patterns))| {
                    (
                        key.clone(),
                        McDcDecisionPatterns {
                            op: op.name().to_string(),
                            patterns: patterns.iter().cloned().collect(),
                        },
                    )
                })
                .collect(),
            mcdc_masking_patterns: self
                .mcdc_masking_patterns
                .iter()
                .map(|(key, (tree, patterns))| {
                    (
                        key.clone(),
                        McDcMaskingDecisionPatterns {
                            structure: tree.encode(),
                            patterns: patterns.iter().cloned().collect(),
                        },
                    )
                })
                .collect(),
        }
    }

    fn bump(&mut self, id: &str) {
        if let Some(&i) = self.index.get(id) {
            self.points[i].count += 1;
        }
    }

    /// Sample one tick from an explicit boundary state and
    /// inputs. Returns (next state, outputs) exactly as
    /// `TransitionSystem::eval_tick` computes them; missing
    /// state/input values refuse by name. While disabled,
    /// nothing is counted (the tick is still evaluated and
    /// returned).
    pub fn sample_tick(
        &mut self,
        state: &BTreeMap<String, u128>,
        inputs: &BTreeMap<String, u128>,
    ) -> Res<(BTreeMap<String, u128>, BTreeMap<String, u128>)> {
        for v in &self.ts.state {
            if !state.contains_key(&v.name) {
                return refused(format!(
                    "code coverage sample of {}: missing state `{}`",
                    self.ts.name, v.name
                ));
            }
        }
        for v in &self.ts.inputs {
            if !inputs.contains_key(&v.name) {
                return refused(format!(
                    "code coverage sample of {}: missing input `{}`",
                    self.ts.name, v.name
                ));
            }
        }
        for v in self.ts.state.iter().chain(self.ts.inputs.iter()) {
            let value = if self.ts.state.iter().any(|s| s.name == v.name) {
                state[&v.name]
            } else {
                inputs[&v.name]
            };
            let in_range = match v.sort {
                Sort::Bool => value <= 1,
                Sort::Bv(w) if w < 128 => value < (1u128 << w),
                _ => true,
            };
            if !in_range {
                return refused(format!(
                    "code coverage sample of {}: value {value} out of range for `{}` sort {:?}",
                    self.ts.name, v.name, v.sort
                ));
            }
        }
        let mut env: BTreeMap<String, u128> = BTreeMap::new();
        for v in &self.ts.state {
            env.insert(v.name.clone(), state[&v.name]);
        }
        for v in &self.ts.inputs {
            env.insert(v.name.clone(), inputs[&v.name]);
        }
        // Evaluate in execution order, instrumenting each
        // site as it is reached.
        let step: Vec<(String, Expr)> = self
            .ts
            .step
            .iter()
            .map(|a| (a.target.clone(), a.expr.clone()))
            .collect();
        for (target, expr) in &step {
            if self.enabled {
                let site = format!("step:{target}");
                self.bump(&format!("statement:{site}"));
                let mut decisions = Vec::new();
                self.instrument(&site, expr, "root", &env, false, &mut decisions);
                self.bump_path(&site, &decisions);
            }
            let value = expr.eval(&env);
            env.insert(target.clone(), value);
        }
        let next_sites: Vec<(String, Expr)> = self.ts.next_state.clone();
        let mut next: BTreeMap<String, u128> = BTreeMap::new();
        for (name, expr) in &next_sites {
            if self.enabled {
                let site = format!("next:{name}");
                self.bump(&format!("statement:{site}"));
                let mut decisions = Vec::new();
                self.instrument(&site, expr, "root", &env, false, &mut decisions);
                self.bump_path(&site, &decisions);
            }
            next.insert(name.clone(), expr.eval(&env));
        }
        let output_sites: Vec<(String, Expr)> = self.ts.outputs.clone();
        let mut outputs: BTreeMap<String, u128> = BTreeMap::new();
        for (name, expr) in &output_sites {
            if self.enabled {
                let site = format!("output:{name}");
                self.bump(&format!("statement:{site}"));
                let mut decisions = Vec::new();
                self.instrument(&site, expr, "root", &env, false, &mut decisions);
                self.bump_path(&site, &decisions);
            }
            outputs.insert(name.clone(), expr.eval(&env));
        }
        if self.enabled {
            self.samples += 1;
            // Assertion: obligation pass/fail this tick.
            let obligations: Vec<(String, Expr)> = self.ts.obligations.clone();
            for (class, expr) in &obligations {
                let outcome = if expr.eval(&env) != 0 { "fail" } else { "pass" };
                self.bump(&format!("assertion:{class}:{outcome}"));
            }
            // FSM: value at tick start, transition to next.
            for name in self.fsm_vars.clone() {
                let from = state[name.as_str()];
                let to = next[name.as_str()];
                self.bump(&format!("fsm-state:{name}={from}"));
                self.bump(&format!("fsm-transition:{name}:{from}->{to}"));
            }
            // Toggle: against the previous sampled tick.
            let mut current: BTreeMap<String, u128> = BTreeMap::new();
            for sig in &self.toggle_signals.clone() {
                let value = match sig.category {
                    "state" => state[sig.name.as_str()],
                    "input" => inputs[sig.name.as_str()],
                    _ => outputs[sig.name.as_str()],
                };
                let key = format!("{}:{}", sig.category, sig.name);
                if let Some(&prev) = self.prev.get(&key) {
                    for bit in 0..sig.width {
                        let was = (prev >> bit) & 1;
                        let now = (value >> bit) & 1;
                        if was != now {
                            let dir = if was == 0 { "0->1" } else { "1->0" };
                            self.bump(&format!(
                                "toggle:{}:{}[{bit}]:{dir}",
                                sig.category, sig.name
                            ));
                        }
                    }
                }
                current.insert(key, value);
            }
            self.prev = current;
        }
        Ok((next, outputs))
    }

    /// Sample a trace of input rows from the initial state.
    /// Toggle continuity resets at the trace start. Returns
    /// the final boundary state.
    pub fn sample_trace(
        &mut self,
        input_rows: &[BTreeMap<String, u128>],
    ) -> Res<BTreeMap<String, u128>> {
        self.begin_run();
        let mut state = self.ts.initial_state();
        for row in input_rows {
            let (next, _) = self.sample_tick(&state, row)?;
            state = next;
        }
        Ok(state)
    }

    /// Bump the path point for one evaluated site, when
    /// the site has a path census. The signature is the
    /// decisions `instrument` recorded in reach order, so
    /// it names exactly the census point for the path
    /// this evaluation took.
    fn bump_path(&mut self, site: &str, decisions: &[(String, bool)]) {
        if self.path_sites.contains(site) {
            let id = format!("path:{site}:{}", path_signature(decisions));
            self.bump(&id);
        }
    }

    /// Count branch arms and condition outcomes reached in
    /// one design expression under `env`. Values come from
    /// `Expr::eval` itself, so instrumentation cannot
    /// diverge from concrete semantics.
    /// `in_decision` is true inside a maximal boolean
    /// decision tree already recorded for masking MC/DC;
    /// crossing a non-boolean node (ite, comparison, ...)
    /// resets it, so a decision nested there is its own
    /// maximal tree.
    fn instrument(
        &mut self,
        site: &str,
        expr: &Expr,
        path: &str,
        env: &BTreeMap<String, u128>,
        in_decision: bool,
        decisions: &mut Vec<(String, bool)>,
    ) {
        match expr {
            Expr::Ite(cond, then, els) => {
                let taken = cond.eval(env) != 0;
                let arm = if taken { "then" } else { "else" };
                self.bump(&format!("branch:{site}:{path}:{arm}"));
                decisions.push((path.to_string(), taken));
                self.instrument(site, cond, &child(path, 0), env, false, decisions);
                if taken {
                    self.instrument(site, then, &child(path, 1), env, false, decisions);
                } else {
                    self.instrument(site, els, &child(path, 2), env, false, decisions);
                }
            }
            Expr::And(operands) | Expr::Or(operands) => {
                if !in_decision {
                    self.record_masking_decision(site, path, expr, env);
                }
                let op = if matches!(expr, Expr::And(_)) {
                    DecisionOp::And
                } else {
                    DecisionOp::Or
                };
                let pattern: Vec<bool> = operands.iter().map(|o| o.eval(env) != 0).collect();
                for (i, operand) in operands.iter().enumerate() {
                    let outcome = if pattern[i] { "true" } else { "false" };
                    self.bump(&format!("condition:{site}:{path}:op{i}:{outcome}"));
                    self.instrument(site, operand, &child(path, i), env, true, decisions);
                }
                self.record_mcdc(site, path, op, pattern);
            }
            Expr::Implies(a, b) => {
                if !in_decision {
                    self.record_masking_decision(site, path, expr, env);
                }
                let pattern: Vec<bool> = [a.as_ref(), b.as_ref()]
                    .iter()
                    .map(|o| o.eval(env) != 0)
                    .collect();
                for (i, operand) in [a.as_ref(), b.as_ref()].iter().enumerate() {
                    let outcome = if pattern[i] { "true" } else { "false" };
                    self.bump(&format!("condition:{site}:{path}:op{i}:{outcome}"));
                    self.instrument(site, operand, &child(path, i), env, true, decisions);
                }
                self.record_mcdc(site, path, DecisionOp::Implies, pattern);
            }
            Expr::Not(a) => {
                let decision = !in_decision && contains_decision(expr);
                if decision {
                    self.record_masking_decision(site, path, expr, env);
                }
                self.instrument(
                    site,
                    a,
                    &child(path, 0),
                    env,
                    in_decision || decision,
                    decisions,
                );
            }
            _ => {
                for (i, sub) in children(expr).iter().enumerate() {
                    self.instrument(site, sub, &child(path, i), env, false, decisions);
                }
            }
        }
    }

    /// Evaluate the atomic conditions of one maximal
    /// decision tree and record the vector for masking
    /// MC/DC. Values come from `Expr::eval` itself.
    fn record_masking_decision(
        &mut self,
        site: &str,
        path: &str,
        expr: &Expr,
        env: &BTreeMap<String, u128>,
    ) {
        let mut conditions: Vec<&Expr> = Vec::new();
        let tree = masking_tree(expr, &mut conditions);
        let pattern: Vec<bool> = conditions.iter().map(|c| c.eval(env) != 0).collect();
        self.record_mcdc_masking(site, path, tree, pattern);
    }
}

#[derive(Clone, Copy)]
enum DecisionOp {
    And,
    Or,
    Implies,
}

impl DecisionOp {
    fn name(self) -> &'static str {
        match self {
            DecisionOp::And => "and",
            DecisionOp::Or => "or",
            DecisionOp::Implies => "implies",
        }
    }
    fn from_name(name: &str) -> Option<DecisionOp> {
        match name {
            "and" => Some(DecisionOp::And),
            "or" => Some(DecisionOp::Or),
            "implies" => Some(DecisionOp::Implies),
            _ => None,
        }
    }
    fn outcome(self, pattern: &[bool]) -> bool {
        match self {
            DecisionOp::And => pattern.iter().all(|&b| b),
            DecisionOp::Or => pattern.iter().any(|&b| b),
            DecisionOp::Implies => !pattern[0] || pattern[1],
        }
    }
}

fn child(path: &str, i: usize) -> String {
    if path.is_empty() {
        format!("{i}")
    } else {
        format!("{path}.{i}")
    }
}

/// Direct subexpressions, in census/instrument order.
fn children(expr: &Expr) -> Vec<&Expr> {
    match expr {
        Expr::Bool(_) | Expr::Bv(..) | Expr::Var(..) => Vec::new(),
        Expr::Not(a)
        | Expr::BvNot(a)
        | Expr::BvNeg(a)
        | Expr::ZExt(a, _)
        | Expr::SExt(a, _)
        | Expr::Extract(a, _, _) => vec![a.as_ref()],
        Expr::Eq(a, b) | Expr::BvBin(_, a, b) | Expr::BvCmp(_, a, b) | Expr::Concat(a, b) => {
            vec![a.as_ref(), b.as_ref()]
        }
        Expr::Ite(c, a, b) => vec![c.as_ref(), a.as_ref(), b.as_ref()],
        Expr::And(v) | Expr::Or(v) => v.iter().collect(),
        Expr::Implies(a, b) => vec![a.as_ref(), b.as_ref()],
        Expr::App(_, args, _) | Expr::DataApp(_, args, _) => args.iter().collect(),
        Expr::Forall(_, body) | Expr::Exists(_, body) => vec![body.as_ref()],
    }
}

/// Whether an expression contains an `ite` anywhere
/// (branching site for the path census).
fn contains_ite(expr: &Expr) -> bool {
    matches!(expr, Expr::Ite(..)) || children(expr).iter().any(|sub| contains_ite(sub))
}

/// Syntactic path count of an expression, capped at
/// `cap + 1` so an over-cap site is detected without
/// enumerating (or overflowing on) its paths: an `ite`
/// multiplies its condition paths by the sum of its arm
/// paths, every other node multiplies its children's.
fn path_count_capped(expr: &Expr, cap: usize) -> usize {
    let limit = cap + 1;
    let mul = |a: usize, b: usize| a.saturating_mul(b).min(limit);
    match expr {
        Expr::Ite(cond, then, els) => mul(
            path_count_capped(cond, cap),
            path_count_capped(then, cap)
                .saturating_add(path_count_capped(els, cap))
                .min(limit),
        ),
        _ => children(expr)
            .iter()
            .fold(1usize, |acc, sub| mul(acc, path_count_capped(sub, cap))),
    }
}

/// Every syntactic path through an expression as the
/// ordered `ite` decisions one evaluation reaching them
/// records: an `ite` decision first, then its condition's
/// decisions, then the taken arm's -- the same reach
/// order `instrument` records, so a sampled evaluation's
/// signature names exactly one of these. Callers gate on
/// `path_count_capped` first; enumeration is exponential
/// in independent `ite`s by definition.
fn expr_paths(expr: &Expr, path: &str) -> Vec<Vec<(String, bool)>> {
    match expr {
        Expr::Ite(cond, then, els) => {
            let cond_paths = expr_paths(cond, &child(path, 0));
            let mut out = Vec::new();
            for (taken, arm, index) in [(true, then, 1usize), (false, els, 2usize)] {
                for cond_path in &cond_paths {
                    for arm_path in expr_paths(arm, &child(path, index)) {
                        let mut decisions = vec![(path.to_string(), taken)];
                        decisions.extend(cond_path.iter().cloned());
                        decisions.extend(arm_path);
                        out.push(decisions);
                    }
                }
            }
            out
        }
        _ => {
            let mut out: Vec<Vec<(String, bool)>> = vec![Vec::new()];
            for (i, sub) in children(expr).iter().enumerate() {
                let sub_paths = expr_paths(sub, &child(path, i));
                let mut next = Vec::with_capacity(out.len() * sub_paths.len());
                for prefix in &out {
                    for sub_path in &sub_paths {
                        let mut decisions = prefix.clone();
                        decisions.extend(sub_path.iter().cloned());
                        next.push(decisions);
                    }
                }
                out = next;
            }
            out
        }
    }
}

/// Path signature: `root=then,root.2=else` over the
/// expression node paths branch points use.
fn path_signature(decisions: &[(String, bool)]) -> String {
    decisions
        .iter()
        .map(|(node, taken)| format!("{node}={}", if *taken { "then" } else { "else" }))
        .collect::<Vec<_>>()
        .join(",")
}

fn census_expr(
    site: &str,
    expr: &Expr,
    path: &str,
    span: Option<SourceSpan>,
    in_decision: bool,
    points: &mut Vec<CodeCoveragePoint>,
    add: &mut dyn FnMut(
        &mut Vec<CodeCoveragePoint>,
        CodeCoverageKind,
        String,
        String,
        Option<SourceSpan>,
    ) -> Res<()>,
) -> Res<()> {
    // Masking MC/DC points: one per atomic condition
    // occurrence of a maximal boolean decision tree.
    let maximal = !in_decision
        && match expr {
            Expr::And(_) | Expr::Or(_) | Expr::Implies(_, _) => true,
            Expr::Not(_) => contains_decision(expr),
            _ => false,
        };
    if maximal {
        let mut conditions: Vec<&Expr> = Vec::new();
        masking_tree(expr, &mut conditions);
        for k in 0..conditions.len() {
            add(
                points,
                CodeCoverageKind::McDcMasking,
                format!("mcdc-masking:{site}:{path}:cond{k}"),
                format!("{site} mcdc-masking@{path} cond{k} independence"),
                span,
            )?;
        }
    }
    match expr {
        Expr::Ite(_, _, _) => {
            for arm in ["then", "else"] {
                add(
                    points,
                    CodeCoverageKind::Branch,
                    format!("branch:{site}:{path}:{arm}"),
                    format!("{site} ite@{path} {arm}"),
                    span,
                )?;
            }
        }
        Expr::And(operands) | Expr::Or(operands) => {
            for i in 0..operands.len() {
                for outcome in ["true", "false"] {
                    add(
                        points,
                        CodeCoverageKind::Condition,
                        format!("condition:{site}:{path}:op{i}:{outcome}"),
                        format!("{site} cond@{path} op{i} {outcome}"),
                        span,
                    )?;
                }
                add(
                    points,
                    CodeCoverageKind::McDc,
                    format!("mcdc:{site}:{path}:op{i}"),
                    format!("{site} mcdc@{path} op{i} independence"),
                    span,
                )?;
            }
        }
        Expr::Implies(_, _) => {
            for i in 0..2 {
                for outcome in ["true", "false"] {
                    add(
                        points,
                        CodeCoverageKind::Condition,
                        format!("condition:{site}:{path}:op{i}:{outcome}"),
                        format!("{site} cond@{path} op{i} {outcome}"),
                        span,
                    )?;
                }
                add(
                    points,
                    CodeCoverageKind::McDc,
                    format!("mcdc:{site}:{path}:op{i}"),
                    format!("{site} mcdc@{path} op{i} independence"),
                    span,
                )?;
            }
        }
        _ => {}
    }
    let child_in_decision = match expr {
        Expr::And(_) | Expr::Or(_) | Expr::Implies(_, _) => true,
        Expr::Not(_) => in_decision || maximal,
        _ => false,
    };
    for (i, sub) in children(expr).iter().enumerate() {
        census_expr(
            site,
            sub,
            &child(path, i),
            span,
            child_in_decision,
            points,
            add,
        )?;
    }
    Ok(())
}

/// Whether a boolean tree (through `not` only) contains a
/// decision operator. An atomic condition such as a
/// comparison stops the search: a decision inside it is
/// its own maximal tree.
fn contains_decision(expr: &Expr) -> bool {
    match expr {
        Expr::And(_) | Expr::Or(_) | Expr::Implies(_, _) => true,
        Expr::Not(a) => contains_decision(a),
        _ => false,
    }
}

/// Decision-tree shape over atomic condition occurrences
/// `c0`, `c1`, ... in traversal order, for masking MC/DC.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MaskTree {
    Cond(usize),
    Not(Box<MaskTree>),
    And(Vec<MaskTree>),
    Or(Vec<MaskTree>),
    Implies(Box<MaskTree>, Box<MaskTree>),
}

impl MaskTree {
    fn outcome(&self, pattern: &[bool]) -> bool {
        match self {
            MaskTree::Cond(i) => pattern[*i],
            MaskTree::Not(a) => !a.outcome(pattern),
            MaskTree::And(v) => v.iter().all(|t| t.outcome(pattern)),
            MaskTree::Or(v) => v.iter().any(|t| t.outcome(pattern)),
            MaskTree::Implies(a, b) => !a.outcome(pattern) || b.outcome(pattern),
        }
    }
    /// Condition `i` is decisive (unmasked) in `pattern`
    /// when flipping only it flips the decision outcome:
    /// the boolean difference at that evaluation.
    fn decisive(&self, pattern: &[bool], i: usize) -> bool {
        let mut flipped = pattern.to_vec();
        flipped[i] = !flipped[i];
        self.outcome(pattern) != self.outcome(&flipped)
    }
    fn condition_count(&self) -> usize {
        match self {
            MaskTree::Cond(_) => 1,
            MaskTree::Not(a) => a.condition_count(),
            MaskTree::And(v) | MaskTree::Or(v) => {
                v.iter().map(|t| t.condition_count()).sum()
            }
            MaskTree::Implies(a, b) => a.condition_count() + b.condition_count(),
        }
    }
    /// The condition indices are exactly `0..width`, each
    /// once -- the shape the collector generates.
    fn conditions_exact(&self, width: usize) -> bool {
        fn collect(tree: &MaskTree, out: &mut Vec<usize>) {
            match tree {
                MaskTree::Cond(i) => out.push(*i),
                MaskTree::Not(a) => collect(a, out),
                MaskTree::And(v) | MaskTree::Or(v) => {
                    for t in v {
                        collect(t, out);
                    }
                }
                MaskTree::Implies(a, b) => {
                    collect(a, out);
                    collect(b, out);
                }
            }
        }
        let mut indices = Vec::new();
        collect(self, &mut indices);
        indices.sort_unstable();
        indices == (0..width).collect::<Vec<_>>()
    }
    fn encode(&self) -> String {
        match self {
            MaskTree::Cond(i) => format!("c{i}"),
            MaskTree::Not(a) => format!("not({})", a.encode()),
            MaskTree::And(v) => format!(
                "and({})",
                v.iter().map(|t| t.encode()).collect::<Vec<_>>().join(",")
            ),
            MaskTree::Or(v) => format!(
                "or({})",
                v.iter().map(|t| t.encode()).collect::<Vec<_>>().join(",")
            ),
            MaskTree::Implies(a, b) => {
                format!("implies({},{})", a.encode(), b.encode())
            }
        }
    }
    fn parse(text: &str) -> Option<MaskTree> {
        fn parse_at(bytes: &[u8], pos: &mut usize) -> Option<MaskTree> {
            let rest = &bytes[*pos..];
            let take = |pos: &mut usize, word: &str| -> bool {
                if bytes[*pos..].starts_with(word.as_bytes()) {
                    *pos += word.len();
                    true
                } else {
                    false
                }
            };
            if take(pos, "not(") {
                let a = parse_at(bytes, pos)?;
                if !take(pos, ")") {
                    return None;
                }
                Some(MaskTree::Not(Box::new(a)))
            } else if take(pos, "and(") || take(pos, "or(") {
                let is_and = rest.starts_with(b"and(");
                let mut items = Vec::new();
                if !take(pos, ")") {
                    loop {
                        items.push(parse_at(bytes, pos)?);
                        if take(pos, ")") {
                            break;
                        }
                        if !take(pos, ",") {
                            return None;
                        }
                    }
                }
                Some(if is_and {
                    MaskTree::And(items)
                } else {
                    MaskTree::Or(items)
                })
            } else if take(pos, "implies(") {
                let a = parse_at(bytes, pos)?;
                if !take(pos, ",") {
                    return None;
                }
                let b = parse_at(bytes, pos)?;
                if !take(pos, ")") {
                    return None;
                }
                Some(MaskTree::Implies(Box::new(a), Box::new(b)))
            } else if take(pos, "c") {
                let start = *pos;
                while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
                    *pos += 1;
                }
                if start == *pos {
                    return None;
                }
                let index: usize =
                    std::str::from_utf8(&bytes[start..*pos]).ok()?.parse().ok()?;
                Some(MaskTree::Cond(index))
            } else {
                None
            }
        }
        let bytes = text.as_bytes();
        let mut pos = 0;
        let tree = parse_at(bytes, &mut pos)?;
        if pos != bytes.len() {
            return None;
        }
        Some(tree)
    }
}

/// Split a maximal boolean decision tree into its shape
/// and atomic condition occurrences in traversal order.
/// Anything that is not `and` / `or` / `implies` / `not`
/// is an atomic condition.
fn masking_tree<'a>(expr: &'a Expr, conditions: &mut Vec<&'a Expr>) -> MaskTree {
    match expr {
        Expr::And(operands) => MaskTree::And(
            operands
                .iter()
                .map(|o| masking_tree(o, conditions))
                .collect(),
        ),
        Expr::Or(operands) => MaskTree::Or(
            operands
                .iter()
                .map(|o| masking_tree(o, conditions))
                .collect(),
        ),
        Expr::Implies(a, b) => MaskTree::Implies(
            Box::new(masking_tree(a, conditions)),
            Box::new(masking_tree(b, conditions)),
        ),
        Expr::Not(a) => MaskTree::Not(Box::new(masking_tree(a, conditions))),
        _ => {
            conditions.push(expr);
            MaskTree::Cond(conditions.len() - 1)
        }
    }
}

/// Masking independence pair for condition `i`: the
/// condition and the outcome both differ, and the
/// condition is decisive in both evaluations. Other
/// conditions may differ where masked.
fn is_masking_pair(tree: &MaskTree, p: &[bool], q: &[bool], i: usize) -> bool {
    p[i] != q[i]
        && tree.outcome(p) != tree.outcome(q)
        && tree.decisive(p, i)
        && tree.decisive(q, i)
}

/// Distinct masking independence pair counts per
/// condition over a pattern set.
fn masking_pair_counts(tree: &MaskTree, patterns: &[Vec<bool>]) -> Vec<u64> {
    let width = patterns.first().map_or(0, |p| p.len());
    let mut counts = vec![0u64; width];
    for (a, p) in patterns.iter().enumerate() {
        for q in &patterns[a + 1..] {
            for i in 0..width {
                if is_masking_pair(tree, p, q, i) {
                    counts[i] += 1;
                }
            }
        }
    }
    counts
}

/// First masking witness pair for condition `i`, oriented
/// true/false, over a pattern set.
fn masking_witness(
    tree: &MaskTree,
    patterns: &[Vec<bool>],
    i: usize,
) -> Option<(Vec<bool>, Vec<bool>)> {
    for p in patterns {
        if !p[i] {
            continue;
        }
        for q in patterns {
            if is_masking_pair(tree, p, q, i) {
                return Some((p.clone(), q.clone()));
            }
        }
    }
    None
}

fn validate_expr(design: &str, site: &str, expr: &Expr, defined: &BTreeSet<String>) -> Res<()> {
    match expr {
        Expr::App(name, _, _) => {
            return refused(format!(
                "code coverage census of {design}: {site} contains spec application `{name}` (no concrete evaluation to instrument; expand first)"
            ));
        }
        Expr::DataApp(name, _, _) => {
            return refused(format!(
                "code coverage census of {design}: {site} contains datatype application `{name}` (no concrete evaluation to instrument)"
            ));
        }
        Expr::Forall(..) | Expr::Exists(..) => {
            return refused(format!(
                "code coverage census of {design}: {site} contains a quantifier (no concrete evaluation to instrument)"
            ));
        }
        _ => {}
    }
    let mut free = BTreeMap::new();
    expr.free_vars(&mut free);
    for name in free.keys() {
        if !defined.contains(name) {
            return refused(format!(
                "code coverage census of {design}: {site} reads undefined variable `{name}`"
            ));
        }
    }
    for sub in children(expr) {
        validate_expr(design, site, sub, defined)?;
    }
    Ok(())
}
