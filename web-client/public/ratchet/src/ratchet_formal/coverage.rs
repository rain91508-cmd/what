//! Functional coverage: the Ratchet-native equivalent of
//! SystemVerilog covergroups — coverpoints over property
//! leaves, bins (ranges/values), ignore_bins, illegal_bins,
//! crosses (with ignore/illegal combinations), temporal
//! coverpoints (sequence/transition/latency bins over
//! bounded SVA sequences, with temporal crosses against a
//! value coverpoint classified at the attempt-start cycle),
//! collection over campaign traces (runtime on/off, default
//! on), per-instance covergroups (one definition, many
//! design instances, SV `per_instance`/`merge_instances`
//! options), reporting with per-bin counts, JSON export and UCIS
//! 1.0 XML interchange export, and cover-directed generation
//! targets. See docs/FORMAL_CRG.md for the feature ledger.
//!
//! Semantics choices (named, SV-aligned where the surface
//! maps): bins of one coverpoint must not overlap (refused by
//! name — deterministic cross attribution); ignore bins take
//! precedence and are excluded from the coverage goal; illegal
//! bins take precedence over regular bins and a hit is a named
//! failure, never a counted bin. Cross totals are the product
//! of regular bin counts minus ignore/illegal combinations.

use crate::crg::CrgError;
use crate::prop::{NamedProp, Prop, PropKind, StmtForm};
use crate::smt::Expr;
use crate::ts::TransitionSystem;
use std::collections::{BTreeMap, BTreeSet};

type Res<T> = Result<T, CrgError>;

#[derive(Clone, Debug)]
pub struct Bin {
    pub name: String,
    pub lo: u128,
    pub hi: u128,
}

impl Bin {
    pub fn range(name: &str, lo: u128, hi: u128) -> Bin {
        Bin {
            name: name.into(),
            lo,
            hi,
        }
    }
    pub fn value(name: &str, v: u128) -> Bin {
        Bin::range(name, v, v)
    }
    fn contains(&self, v: u128) -> bool {
        self.lo <= v && v <= self.hi
    }
}

#[derive(Clone, Debug)]
pub struct Coverpoint {
    pub name: String,
    /// Property leaf sampled by this coverpoint.
    pub leaf: String,
    pub bins: Vec<Bin>,
    pub ignore_bins: Vec<Bin>,
    pub illegal_bins: Vec<Bin>,
    pub weight: u64,
}

impl Coverpoint {
    pub fn new(name: &str, leaf: &str) -> Coverpoint {
        Coverpoint {
            name: name.into(),
            leaf: leaf.into(),
            bins: Vec::new(),
            ignore_bins: Vec::new(),
            illegal_bins: Vec::new(),
            weight: 1,
        }
    }
    pub fn bin(mut self, b: Bin) -> Coverpoint {
        self.bins.push(b);
        self
    }
    /// SV `bins x[] = {[lo:hi]}` split into `count` bins.
    pub fn bins_split(mut self, prefix: &str, lo: u128, hi: u128, count: usize) -> Coverpoint {
        assert!(count > 0 && lo <= hi);
        let span = hi - lo + 1;
        for i in 0..count {
            let b_lo = lo + span * i as u128 / count as u128;
            let b_hi = lo + span * (i as u128 + 1) / count as u128 - 1;
            if b_lo <= b_hi {
                self.bins
                    .push(Bin::range(&format!("{prefix}_{i}"), b_lo, b_hi));
            }
        }
        self
    }
    pub fn ignore_bin(mut self, b: Bin) -> Coverpoint {
        self.ignore_bins.push(b);
        self
    }
    pub fn illegal_bin(mut self, b: Bin) -> Coverpoint {
        self.illegal_bins.push(b);
        self
    }
    pub fn weight(mut self, w: u64) -> Coverpoint {
        self.weight = w;
        self
    }
    fn validate(&self) -> Res<()> {
        if self.bins.is_empty() {
            return Err(CrgError::Refused(format!(
                "coverpoint `{}` has no bins",
                self.name
            )));
        }
        if self.weight == 0 {
            return Err(CrgError::Refused(format!(
                "coverpoint `{}` has zero weight",
                self.name
            )));
        }
        for (i, a) in self.bins.iter().enumerate() {
            if a.lo > a.hi {
                return Err(CrgError::Refused(format!(
                    "bin `{}.{}` has empty range {}..={}",
                    self.name, a.name, a.lo, a.hi
                )));
            }
            for b in &self.bins[i + 1..] {
                if a.lo <= b.hi && b.lo <= a.hi {
                    return Err(CrgError::Refused(format!(
                        "coverpoint `{}` bins `{}` and `{}` overlap (refused by name: deterministic cross attribution)",
                        self.name, a.name, b.name
                    )));
                }
            }
        }
        Ok(())
    }
    /// Classify a sampled value: Ok(Some(bin)) counted,
    /// Ok(None) ignored/unbinned, Err illegal hit.
    fn classify(&self, v: u128) -> Res<Option<&Bin>> {
        for b in &self.illegal_bins {
            if b.contains(v) {
                return Err(CrgError::Illegal(format!(
                    "illegal bin hit: coverpoint `{}` (leaf `{}`) value {v} in illegal bin `{}` [{}:{}]",
                    self.name, self.leaf, b.name, b.lo, b.hi
                )));
            }
        }
        for b in &self.ignore_bins {
            if b.contains(v) {
                return Ok(None);
            }
        }
        Ok(self.bins.iter().find(|b| b.contains(v)))
    }
}

#[derive(Clone, Debug)]
pub struct Cross {
    pub name: String,
    pub points: Vec<String>,
    /// Combinations (bin name per point, in `points` order)
    /// excluded from the goal.
    pub ignore_combos: Vec<Vec<String>>,
    pub illegal_combos: Vec<Vec<String>>,
    pub weight: u64,
}

impl Cross {
    pub fn new(name: &str, points: &[&str]) -> Cross {
        Cross {
            name: name.into(),
            points: points.iter().map(|s| s.to_string()).collect(),
            ignore_combos: Vec::new(),
            illegal_combos: Vec::new(),
            weight: 1,
        }
    }
    pub fn ignore_combo(mut self, combo: &[&str]) -> Cross {
        self.ignore_combos
            .push(combo.iter().map(|s| s.to_string()).collect());
        self
    }
    pub fn illegal_combo(mut self, combo: &[&str]) -> Cross {
        self.illegal_combos
            .push(combo.iter().map(|s| s.to_string()).collect());
        self
    }
    pub fn weight(mut self, w: u64) -> Cross {
        self.weight = w;
        self
    }
}

/// One temporal (sequence) bin: a bounded SVA sequence
/// attempted every sampled cycle. A hit is counted once
/// per attempt, at the cycle the sequence first matches
/// (its deciding cycle); an attempt that has not matched
/// by `attempt + window` expires uncounted. `description`
/// is the bin's definition identity for report merge
/// (the `Prop` itself is not serializable): two runs merge
/// only when name, description, and window agree, so the
/// description must spell the sequence (the transition /
/// latency constructors generate it).
#[derive(Clone, Debug)]
pub struct SequenceBin {
    pub name: String,
    pub description: String,
    pub prop: Prop,
}

impl SequenceBin {
    pub fn new(name: &str, description: &str, prop: Prop) -> SequenceBin {
        SequenceBin {
            name: name.into(),
            description: description.into(),
            prop,
        }
    }
    /// SV transition bin `bins t = (v0 => v1 => ...)`:
    /// the leaf takes each value on consecutive cycles.
    pub fn transition(name: &str, leaf: &str, values: &[u128]) -> SequenceBin {
        SequenceBin::transition_delay(name, leaf, values, 1, 1)
    }
    /// Transition bin with a delay range between
    /// successive values: `v0 ##[lo:hi] v1 ##[lo:hi] ...`.
    pub fn transition_delay(
        name: &str,
        leaf: &str,
        values: &[u128],
        lo: u32,
        hi: u32,
    ) -> SequenceBin {
        assert!(
            values.len() >= 2,
            "transition bin needs at least two values"
        );
        assert!(lo <= hi, "transition delay range is empty");
        let cmp = |v: u128| {
            assert!(v <= i128::MAX as u128, "transition value exceeds i128");
            Prop::cmp(leaf, "==", v as i128)
        };
        let mut prop = cmp(*values.last().unwrap());
        for v in values[..values.len() - 1].iter().rev() {
            prop = Prop::Concat(Box::new(cmp(*v)), lo, Some(hi), Box::new(prop));
        }
        let spelled = values
            .iter()
            .map(|v| format!("{leaf}=={v}"))
            .collect::<Vec<_>>()
            .join(&format!(" ##[{lo}:{hi}] "));
        SequenceBin::new(name, &spelled, prop)
    }
    /// Latency bin: `start ##[lo:hi] end` — the end leaf
    /// rises/holds `lo..=hi` cycles after the start leaf.
    /// Attempts are counted once even when `end` holds on
    /// several cycles inside the range.
    pub fn latency(name: &str, start: &str, end: &str, lo: u32, hi: u32) -> SequenceBin {
        assert!(lo <= hi, "latency range is empty");
        SequenceBin::new(
            name,
            &format!("{start} ##[{lo}:{hi}] {end}"),
            Prop::Concat(
                Box::new(Prop::leaf(start)),
                lo,
                Some(hi),
                Box::new(Prop::leaf(end)),
            ),
        )
    }
    /// Decision window in cycles beyond the attempt cycle.
    pub fn window(&self) -> Option<u32> {
        self.prop.window()
    }
    fn validate(&self, point: &str) -> Res<()> {
        if self.name.is_empty() || self.description.is_empty() {
            return Err(CrgError::Refused(format!(
                "temporal coverpoint `{point}` sequence bin needs a name and a description (the description is its merge identity; refused by name)"
            )));
        }
        // Sequence form only: property forms (implication,
        // disable iff, strong/weak, ...) refuse by name,
        // exactly as `cover sequence` refuses them.
        let named = NamedProp {
            kind: PropKind::Cover,
            form: StmtForm::Sequence,
            name: Some(self.name.clone()),
            prop: self.prop.clone(),
            action: None,
        };
        if let Err(e) = named.validate_form() {
            return Err(CrgError::Refused(format!(
                "temporal coverpoint `{point}` bin `{}`: {e}",
                self.name
            )));
        }
        if let Some(e) = self.prop.native_only_error() {
            return Err(CrgError::Refused(format!(
                "temporal coverpoint `{point}` bin `{}`: {e} (refused by name; temporal bins collect on the cycle evaluator)",
                self.name
            )));
        }
        if let Some(e) = self.prop.breadth_error() {
            return Err(CrgError::Refused(format!(
                "temporal coverpoint `{point}` bin `{}`: {e}",
                self.name
            )));
        }
        match self.prop.window() {
            None => Err(CrgError::Refused(format!(
                "temporal coverpoint `{point}` bin `{}` is liveness/unbounded (no finite decision window; refused by name -- bound the sequence, e.g. ##[lo:hi] or goto within a bound)",
                self.name
            ))),
            Some(w) if w > 128 => Err(CrgError::Refused(format!(
                "temporal coverpoint `{point}` bin `{}` window {w} exceeds 128 cycles (refused by name)",
                self.name
            ))),
            Some(_) if self.prop.admits_empty() => Err(CrgError::Refused(format!(
                "temporal coverpoint `{point}` bin `{}` admits the empty match (refused by name; it would hit every attempt)",
                self.name
            ))),
            Some(_) => Ok(()),
        }
    }
}

/// Temporal coverpoint: sequence bins (regular / ignore /
/// illegal) attempted every cycle. Unlike value bins,
/// several sequence bins may hit on the same cycle (they
/// are not a classification); an illegal sequence hit is
/// a named failure and takes precedence over regular
/// hits deciding on the same cycle. Ignore sequence bins
/// are outside the goal and never counted; they do not
/// suppress regular bins.
#[derive(Clone, Debug)]
pub struct TemporalCoverpoint {
    pub name: String,
    pub bins: Vec<SequenceBin>,
    pub ignore_bins: Vec<SequenceBin>,
    pub illegal_bins: Vec<SequenceBin>,
    pub weight: u64,
}

impl TemporalCoverpoint {
    pub fn new(name: &str) -> TemporalCoverpoint {
        TemporalCoverpoint {
            name: name.into(),
            bins: Vec::new(),
            ignore_bins: Vec::new(),
            illegal_bins: Vec::new(),
            weight: 1,
        }
    }
    pub fn bin(mut self, b: SequenceBin) -> TemporalCoverpoint {
        self.bins.push(b);
        self
    }
    pub fn ignore_bin(mut self, b: SequenceBin) -> TemporalCoverpoint {
        self.ignore_bins.push(b);
        self
    }
    pub fn illegal_bin(mut self, b: SequenceBin) -> TemporalCoverpoint {
        self.illegal_bins.push(b);
        self
    }
    pub fn weight(mut self, w: u64) -> TemporalCoverpoint {
        self.weight = w;
        self
    }
    fn validate(&self) -> Res<()> {
        if self.bins.is_empty() {
            return Err(CrgError::Refused(format!(
                "temporal coverpoint `{}` has no bins",
                self.name
            )));
        }
        if self.weight == 0 {
            return Err(CrgError::Refused(format!(
                "temporal coverpoint `{}` has zero weight",
                self.name
            )));
        }
        let mut names = BTreeSet::new();
        for b in self
            .bins
            .iter()
            .chain(self.ignore_bins.iter())
            .chain(self.illegal_bins.iter())
        {
            if !names.insert(b.name.clone()) {
                return Err(CrgError::Refused(format!(
                    "temporal coverpoint `{}` declares sequence bin `{}` more than once across regular/ignore/illegal (refused by name; counts would alias)",
                    self.name, b.name
                )));
            }
            b.validate(&self.name)?;
        }
        Ok(())
    }
}

/// Cross of a temporal coverpoint with a value
/// coverpoint. A combination `[sequence_bin, value_bin]`
/// hits when a sequence attempt matches and the value
/// coverpoint classified into `value_bin` on the
/// attempt-start cycle (the context that initiated the
/// sequence). Ignore/illegal combinations follow the
/// value-cross rules.
#[derive(Clone, Debug)]
pub struct TemporalCross {
    pub name: String,
    pub temporal_point: String,
    pub point: String,
    pub ignore_combos: Vec<Vec<String>>,
    pub illegal_combos: Vec<Vec<String>>,
    pub weight: u64,
}

impl TemporalCross {
    pub fn new(name: &str, temporal_point: &str, point: &str) -> TemporalCross {
        TemporalCross {
            name: name.into(),
            temporal_point: temporal_point.into(),
            point: point.into(),
            ignore_combos: Vec::new(),
            illegal_combos: Vec::new(),
            weight: 1,
        }
    }
    pub fn ignore_combo(mut self, combo: &[&str]) -> TemporalCross {
        self.ignore_combos
            .push(combo.iter().map(|s| s.to_string()).collect());
        self
    }
    pub fn illegal_combo(mut self, combo: &[&str]) -> TemporalCross {
        self.illegal_combos
            .push(combo.iter().map(|s| s.to_string()).collect());
        self
    }
    pub fn weight(mut self, w: u64) -> TemporalCross {
        self.weight = w;
        self
    }
}

/// Per-sequence-bin hit count (attempts matched).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SequenceBinCount {
    pub id: String,
    /// Hierarchical path: [group, temporal coverpoint, bin].
    pub path: Vec<String>,
    pub name: String,
    pub description: String,
    pub window: u32,
    pub count: u64,
}

/// Detailed per-temporal-coverpoint report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TemporalCoverpointReport {
    pub id: String,
    pub path: Vec<String>,
    pub name: String,
    pub weight: u64,
    pub hit: usize,
    pub total: usize,
    pub bins: Vec<SequenceBinCount>,
    pub ignore_bins: Vec<SequenceBinCount>,
    pub illegal_bins: Vec<SequenceBinCount>,
}

/// Detailed per-temporal-cross report; combinations are
/// `[sequence_bin, value_bin]` in declaration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TemporalCrossReport {
    pub id: String,
    pub path: Vec<String>,
    pub name: String,
    pub temporal_point: String,
    pub point: String,
    pub weight: u64,
    pub hit: usize,
    pub total: usize,
    pub combos: Vec<CrossComboCount>,
    pub ignore_combos: Vec<Vec<String>>,
    pub illegal_combos: Vec<Vec<String>>,
}

/// Per-bin hit count for one regular/ignore/illegal bin.
/// `count` is the number of samples classified into the bin
/// (0 for a bin never hit; ignore/illegal bins are never
/// counted, so their counts stay 0 by construction).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BinCount {
    /// Stable id: percent-encoded path components joined
    /// by `/` (see `stable_id`).
    pub id: String,
    /// Hierarchical path: [group, coverpoint, bin].
    pub path: Vec<String>,
    pub name: String,
    pub lo: u128,
    pub hi: u128,
    pub count: u64,
}

/// Detailed per-coverpoint report: every declared bin with
/// its hit count, in declaration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoverpointReport {
    pub id: String,
    /// Hierarchical path: [group, coverpoint].
    pub path: Vec<String>,
    pub name: String,
    pub leaf: String,
    pub weight: u64,
    pub hit: usize,
    pub total: usize,
    pub bins: Vec<BinCount>,
    pub ignore_bins: Vec<BinCount>,
    pub illegal_bins: Vec<BinCount>,
}

/// Per-combination hit count for one cross combination
/// (`bins` = bin name per point, in cross point order).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrossComboCount {
    pub id: String,
    /// Hierarchical path: [group, cross, bin...].
    pub path: Vec<String>,
    pub bins: Vec<String>,
    pub count: u64,
}

/// Detailed per-cross report: every regular combination
/// (product of regular bins minus ignore/illegal combos)
/// with its hit count, in declaration enumeration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrossReport {
    pub id: String,
    /// Hierarchical path: [group, cross].
    pub path: Vec<String>,
    pub name: String,
    pub points: Vec<String>,
    pub weight: u64,
    pub hit: usize,
    pub total: usize,
    pub combos: Vec<CrossComboCount>,
    pub ignore_combos: Vec<Vec<String>>,
    pub illegal_combos: Vec<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct CoverReport {
    /// Stable id of the covergroup (percent-encoded name).
    pub id: String,
    /// Hierarchical path: [group].
    pub path: Vec<String>,
    /// Covergroup name.
    pub name: String,
    /// Design instance path (e.g. `top.u_fifo0`) when this
    /// report is one instance of a per-instance covergroup;
    /// `None` for a type (merged / single) report. Instance
    /// reports carry the instance as the first path
    /// component, so ids never alias across instances or
    /// with the type report.
    pub instance: Option<String>,
    /// SV `option.per_instance`: instance data reported
    /// separately (true on every instance report).
    pub per_instance: bool,
    /// SV `type_option.merge_instances`: instance counts
    /// merge into the type report (false = type coverage
    /// is the instance-weighted average, no merged counts).
    pub merge_instances: bool,
    /// SV instance `option.weight` (type-average weight).
    pub instance_weight: u64,
    /// SV `option.goal` percent (1..=100).
    pub goal: u64,
    /// Whether collection was enabled when the report was
    /// taken (disabled = no samples were counted while off).
    pub enabled: bool,
    pub samples: u64,
    pub illegal_hits: u64,
    /// (name, hit, total) per coverpoint, declaration order.
    pub points: Vec<(String, usize, usize)>,
    pub crosses: Vec<(String, usize, usize)>,
    /// Per-bin counts, parallel to `points`/`crosses`.
    pub point_details: Vec<CoverpointReport>,
    pub cross_details: Vec<CrossReport>,
    /// (name, hit, total) per temporal coverpoint/cross.
    pub temporal_points: Vec<(String, usize, usize)>,
    pub temporal_crosses: Vec<(String, usize, usize)>,
    pub temporal_point_details: Vec<TemporalCoverpointReport>,
    pub temporal_cross_details: Vec<TemporalCrossReport>,
    pub hit: usize,
    pub total: usize,
    /// Weight-averaged coverage percent (SV covergroup
    /// `get_coverage` shape).
    pub weighted_pct: f64,
}

impl Default for CoverReport {
    fn default() -> CoverReport {
        CoverReport {
            id: String::new(),
            path: Vec::new(),
            name: String::new(),
            instance: None,
            per_instance: false,
            merge_instances: true,
            instance_weight: 1,
            goal: 100,
            enabled: false,
            samples: 0,
            illegal_hits: 0,
            points: Vec::new(),
            crosses: Vec::new(),
            point_details: Vec::new(),
            cross_details: Vec::new(),
            temporal_points: Vec::new(),
            temporal_crosses: Vec::new(),
            temporal_point_details: Vec::new(),
            temporal_cross_details: Vec::new(),
            hit: 0,
            total: 0,
            weighted_pct: 0.0,
        }
    }
}

/// Stable id of a hierarchical path (see `stable_id`).
fn id_of(path: &[String]) -> String {
    stable_id(&path.iter().map(|x| x.as_str()).collect::<Vec<_>>())
}

/// Stable hierarchical id: each path component
/// percent-encoded (unreserved `A-Za-z0-9._-` kept, every
/// other UTF-8 byte `%XX`), joined by `/`. Deterministic
/// from names alone — same definition, same id, every run;
/// a `/` inside a name can never alias a path boundary.
pub fn stable_id(components: &[&str]) -> String {
    let mut out = String::new();
    for (i, comp) in components.iter().enumerate() {
        if i > 0 {
            out.push('/');
        }
        for b in comp.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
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

fn json_bin(b: &BinCount, out: &mut String) {
    out.push_str("{\"id\":");
    json_escape(&b.id, out);
    out.push_str(",\"path\":");
    json_str_list(&b.path, out);
    out.push_str(",\"name\":");
    json_escape(&b.name, out);
    // lo/hi are u128: strings, so no JSON parser loses
    // precision above 2^53.
    out.push_str(&format!(
        ",\"lo\":\"{}\",\"hi\":\"{}\",\"count\":{}}}",
        b.lo, b.hi, b.count
    ));
}

fn json_bins(bins: &[BinCount], out: &mut String) {
    out.push('[');
    for (i, b) in bins.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_bin(b, out);
    }
    out.push(']');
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

fn json_combo_list(combos: &[Vec<String>], out: &mut String) {
    out.push('[');
    for (i, combo) in combos.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_str_list(combo, out);
    }
    out.push(']');
}

impl CoverReport {
    pub fn pct(&self) -> f64 {
        if self.total == 0 {
            100.0
        } else {
            self.hit as f64 * 100.0 / self.total as f64
        }
    }
    pub fn render(&self) -> String {
        let mut s = format!(
            "functional coverage: {}/{} bins ({:.1}%, weighted {:.1}%) over {} samples\n",
            self.hit,
            self.total,
            self.pct(),
            self.weighted_pct,
            self.samples
        );
        if let Some(instance) = &self.instance {
            s.push_str(&format!(
                "  instance {instance} of {} (per_instance={}, merge_instances={}, weight={}, goal={})\n",
                self.name, self.per_instance, self.merge_instances, self.instance_weight,
                self.goal
            ));
        }
        for (name, hit, total) in &self.points {
            s.push_str(&format!("  coverpoint {name}: {hit}/{total}\n"));
        }
        for (name, hit, total) in &self.crosses {
            s.push_str(&format!("  cross {name}: {hit}/{total}\n"));
        }
        for (name, hit, total) in &self.temporal_points {
            s.push_str(&format!("  temporal coverpoint {name}: {hit}/{total}\n"));
        }
        for (name, hit, total) in &self.temporal_crosses {
            s.push_str(&format!("  temporal cross {name}: {hit}/{total}\n"));
        }
        if !self.enabled {
            s.push_str("  (collection disabled)\n");
        }
        s
    }

    /// Machine-readable export, schema `ratchet.coverage/1`:
    /// covergroup name/enabled/samples/illegal_hits, totals
    /// and percents, per-coverpoint bins (name, lo/hi as
    /// decimal strings, hit count incl. zeros, ignore and
    /// illegal bins), and per-cross combinations with hit
    /// counts. Hand-rolled: no new dependency.
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\"schema\":\"ratchet.coverage/1\",\"id\":");
        json_escape(&self.id, &mut out);
        out.push_str(",\"path\":");
        json_str_list(&self.path, &mut out);
        out.push_str(",\"name\":");
        json_escape(&self.name, &mut out);
        // Instance identity/options are additive in schema
        // /1: a default type report keeps its historical
        // byte shape; an instance (or non-default options)
        // spells them so run merge can refuse aliasing.
        if self.instance.is_some()
            || self.per_instance
            || !self.merge_instances
            || self.instance_weight != 1
            || self.goal != 100
        {
            out.push_str(",\"instance\":");
            match &self.instance {
                Some(instance) => json_escape(instance, &mut out),
                None => out.push_str("null"),
            }
            out.push_str(&format!(
                ",\"per_instance\":{},\"merge_instances\":{},\"instance_weight\":{},\"goal\":{}",
                self.per_instance, self.merge_instances, self.instance_weight, self.goal
            ));
        }
        out.push_str(&format!(
            ",\"enabled\":{},\"samples\":{},\"illegal_hits\":{},\"hit\":{},\"total\":{},\"pct\":{:.4},\"weighted_pct\":{:.4},\"coverpoints\":[",
            self.enabled,
            self.samples,
            self.illegal_hits,
            self.hit,
            self.total,
            self.pct(),
            self.weighted_pct
        ));
        for (i, p) in self.point_details.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            json_escape(&p.id, &mut out);
            out.push_str(",\"path\":");
            json_str_list(&p.path, &mut out);
            out.push_str(",\"name\":");
            json_escape(&p.name, &mut out);
            out.push_str(",\"leaf\":");
            json_escape(&p.leaf, &mut out);
            out.push_str(&format!(
                ",\"weight\":{},\"hit\":{},\"total\":{},\"bins\":",
                p.weight, p.hit, p.total
            ));
            json_bins(&p.bins, &mut out);
            out.push_str(",\"ignore_bins\":");
            json_bins(&p.ignore_bins, &mut out);
            out.push_str(",\"illegal_bins\":");
            json_bins(&p.illegal_bins, &mut out);
            out.push('}');
        }
        out.push_str("],\"crosses\":[");
        for (i, c) in self.cross_details.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            json_escape(&c.id, &mut out);
            out.push_str(",\"path\":");
            json_str_list(&c.path, &mut out);
            out.push_str(",\"name\":");
            json_escape(&c.name, &mut out);
            out.push_str(",\"points\":");
            json_str_list(&c.points, &mut out);
            out.push_str(&format!(
                ",\"weight\":{},\"hit\":{},\"total\":{},\"combos\":[",
                c.weight, c.hit, c.total
            ));
            for (j, combo) in c.combos.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push_str("{\"id\":");
                json_escape(&combo.id, &mut out);
                out.push_str(",\"path\":");
                json_str_list(&combo.path, &mut out);
                out.push_str(",\"bins\":");
                json_str_list(&combo.bins, &mut out);
                out.push_str(&format!(",\"count\":{}}}", combo.count));
            }
            out.push_str("],\"ignore_combos\":");
            json_combo_list(&c.ignore_combos, &mut out);
            out.push_str(",\"illegal_combos\":");
            json_combo_list(&c.illegal_combos, &mut out);
            out.push('}');
        }
        out.push_str("],\"temporal_coverpoints\":[");
        for (i, p) in self.temporal_point_details.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            json_escape(&p.id, &mut out);
            out.push_str(",\"path\":");
            json_str_list(&p.path, &mut out);
            out.push_str(",\"name\":");
            json_escape(&p.name, &mut out);
            out.push_str(&format!(
                ",\"weight\":{},\"hit\":{},\"total\":{}",
                p.weight, p.hit, p.total
            ));
            for (key, bins) in [
                ("bins", &p.bins),
                ("ignore_bins", &p.ignore_bins),
                ("illegal_bins", &p.illegal_bins),
            ] {
                out.push_str(&format!(",\"{key}\":["));
                for (j, b) in bins.iter().enumerate() {
                    if j > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"id\":");
                    json_escape(&b.id, &mut out);
                    out.push_str(",\"path\":");
                    json_str_list(&b.path, &mut out);
                    out.push_str(",\"name\":");
                    json_escape(&b.name, &mut out);
                    out.push_str(",\"description\":");
                    json_escape(&b.description, &mut out);
                    out.push_str(&format!(",\"window\":{},\"count\":{}}}", b.window, b.count));
                }
                out.push(']');
            }
            out.push('}');
        }
        out.push_str("],\"temporal_crosses\":[");
        for (i, c) in self.temporal_cross_details.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            json_escape(&c.id, &mut out);
            out.push_str(",\"path\":");
            json_str_list(&c.path, &mut out);
            out.push_str(",\"name\":");
            json_escape(&c.name, &mut out);
            out.push_str(",\"temporal_point\":");
            json_escape(&c.temporal_point, &mut out);
            out.push_str(",\"point\":");
            json_escape(&c.point, &mut out);
            out.push_str(&format!(
                ",\"weight\":{},\"hit\":{},\"total\":{},\"combos\":[",
                c.weight, c.hit, c.total
            ));
            for (j, combo) in c.combos.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push_str("{\"id\":");
                json_escape(&combo.id, &mut out);
                out.push_str(",\"path\":");
                json_str_list(&combo.path, &mut out);
                out.push_str(",\"bins\":");
                json_str_list(&combo.bins, &mut out);
                out.push_str(&format!(",\"count\":{}}}", combo.count));
            }
            out.push_str("],\"ignore_combos\":");
            json_combo_list(&c.ignore_combos, &mut out);
            out.push_str(",\"illegal_combos\":");
            json_combo_list(&c.illegal_combos, &mut out);
            out.push('}');
        }
        out.push_str("]}");
        out
    }
}

fn xml_escape(s: &str, attr: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            '\'' if attr => out.push_str("&apos;"),
            // Control characters (incl. tab/newline/CR in
            // attributes, which XML would normalize away)
            // as character references, so names round-trip.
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

fn xml_text(s: &str) -> String {
    let mut out = String::new();
    xml_escape(s, false, &mut out);
    out
}

fn xml_user_attr(out: &mut String, indent: &str, key: &str, value: &str) {
    out.push_str(&format!(
        "{indent}<userAttr key=\"{key}\" type=\"str\">{}</userAttr>\n",
        xml_text(value)
    ));
}

impl CoverReport {
    /// UCIS 1.0 XML interchange export (Accellera Unified
    /// Coverage Interoperability Standard), functional
    /// coverage subset: namespace-qualified root with
    /// `writtenTime`, one `instanceCoverages` (with its
    /// required `id`) holding one `covergroupCoverage`
    /// with a single `cgInstance`. A type report is type
    /// data (`per_instance="false"`,
    /// `merge_instances="true"` by default); an instance
    /// report names its design instance in
    /// `instanceCoverages name` (covergroup type in
    /// `moduleName`) with `per_instance="true"` and its
    /// own weight/goal/merge option. A group with no
    /// coverpoints emits no `cgInstance`, whose schema
    /// type requires at least one coverpoint.
    /// Coverpoints (regular, then temporal — the schema
    /// orders every coverpoint before every cross) carry
    /// every bin (`alias` is the bin name, the schema
    /// allows no `name`/`key` on a bin;
    /// `type="bins"`/`"ignore"`/`"illegal"`, `range
    /// from/to` exact decimal, `contents coverageCount`
    /// incl. zeros) with `auto_bin_max="0"` (all bins
    /// explicit, no consumer auto-binning); the sampled
    /// leaf rides `exprString`. Crosses carry `crossExpr`
    /// per point and one `crossBin` per regular
    /// combination (bin indices into each point's regular
    /// bins) plus ignore/illegal combinations (indices
    /// -1, count 0). Weights map to `options weight`.
    /// Ratchet-only data with no UCIS home (stable
    /// hierarchical id, enabled, samples, illegal_hits)
    /// rides `userAttr`. Hand-rolled: no new dependency.
    /// The document validates against the vendored UCIS
    /// 1.0 schema (`crate::ucis::validate_ucis_xml`);
    /// debug builds assert that on every export.
    pub fn to_ucis_xml(&self) -> String {
        let written = crate::ucis::ucis_now();
        let mut out = crate::ucis::ucis_prolog(&[(1, "ratchet-formal")], &written);
        self.write_instance_coverages(&mut out, 0);
        out.push_str("</UCIS>\n");
        debug_assert!(
            crate::ucis::validate_ucis_xml(&out).is_ok(),
            "functional UCIS export must validate against the vendored schema: {:?}",
            crate::ucis::validate_ucis_xml(&out)
        );
        out
    }

    /// One `instanceCoverages` element for this report
    /// (shared by the single-report export and the
    /// per-instance export, which emits one per design
    /// instance under a single prolog).
    fn write_instance_coverages(&self, out: &mut String, key: usize) {
        let instance_name = self.instance.as_deref().unwrap_or(&self.name);
        out.push_str(&format!(
            "  <instanceCoverages name=\"{}\" moduleName=\"{}\" key=\"{key}\">\n",
            xml_attr(instance_name),
            xml_attr(&self.name)
        ));
        out.push_str("    <id file=\"1\" line=\"1\" inlineCount=\"1\"/>\n");
        out.push_str("    <covergroupCoverage weight=\"1\">\n");
        let has_points = !self.point_details.is_empty() || !self.temporal_point_details.is_empty();
        if has_points {
            out.push_str(&format!(
                "      <cgInstance name=\"{}\" key=\"{key}\">\n",
                xml_attr(&self.name)
            ));
            out.push_str(&format!(
                "        <options weight=\"{}\" goal=\"{}\" at_least=\"1\" \
                 per_instance=\"{}\" merge_instances=\"{}\" auto_bin_max=\"0\"/>\n",
                self.instance_weight, self.goal, self.per_instance, self.merge_instances
            ));
            out.push_str(&format!(
                "        <cgId cgName=\"{0}\" moduleName=\"{0}\">\n",
                xml_attr(&self.name)
            ));
            out.push_str("          <cginstSourceId file=\"1\" line=\"1\" inlineCount=\"1\"/>\n");
            out.push_str("          <cgSourceId file=\"1\" line=\"1\" inlineCount=\"1\"/>\n");
            out.push_str("        </cgId>\n");
            for (pi, point) in self.point_details.iter().enumerate() {
                out.push_str(&format!(
                    "        <coverpoint name=\"{}\" key=\"{pi}\" exprString=\"{}\">\n",
                    xml_attr(&point.name),
                    xml_attr(&point.leaf)
                ));
                out.push_str(&format!(
                    "          <options weight=\"{}\" goal=\"100\" at_least=\"1\" \
                     auto_bin_max=\"0\" comment=\"{}\"/>\n",
                    point.weight,
                    xml_attr(&format!("leaf={}", point.leaf))
                ));
                for (bins, kind) in [
                    (&point.bins, "bins"),
                    (&point.ignore_bins, "ignore"),
                    (&point.illegal_bins, "illegal"),
                ] {
                    for bin in bins {
                        out.push_str(&format!(
                            "          <coverpointBin alias=\"{}\" type=\"{kind}\">\n",
                            xml_attr(&bin.name)
                        ));
                        out.push_str(&format!(
                            "            <range from=\"{}\" to=\"{}\">\n",
                            bin.lo, bin.hi
                        ));
                        out.push_str(&format!(
                            "              <contents coverageCount=\"{}\"/>\n",
                            bin.count
                        ));
                        out.push_str("            </range>\n");
                        xml_user_attr(out, "            ", "ratchet_id", &bin.id);
                        out.push_str("          </coverpointBin>\n");
                    }
                }
                out.push_str("        </coverpoint>\n");
            }
            // Temporal coverpoints: UCIS has no sequence-bin
            // element in the functional subset, so they ride
            // coverpoint shapes with the sequence definition
            // in userAttr (range 0..0 is a placeholder, never
            // a value range). They precede the crosses: the
            // schema orders coverpoints before crosses.
            for (pi, point) in self.temporal_point_details.iter().enumerate() {
                out.push_str(&format!(
                    "        <coverpoint name=\"{}\" key=\"t{pi}\">\n",
                    xml_attr(&point.name)
                ));
                out.push_str(&format!(
                    "          <options weight=\"{}\" goal=\"100\" at_least=\"1\" \
                     auto_bin_max=\"0\" comment=\"temporal\"/>\n",
                    point.weight
                ));
                for (bins, kind) in [
                    (&point.bins, "bins"),
                    (&point.ignore_bins, "ignore"),
                    (&point.illegal_bins, "illegal"),
                ] {
                    for bin in bins {
                        out.push_str(&format!(
                            "          <coverpointBin alias=\"{}\" type=\"{kind}\">\n",
                            xml_attr(&bin.name)
                        ));
                        out.push_str("            <range from=\"0\" to=\"0\">\n");
                        out.push_str(&format!(
                            "              <contents coverageCount=\"{}\"/>\n",
                            bin.count
                        ));
                        out.push_str("            </range>\n");
                        xml_user_attr(out, "            ", "ratchet_id", &bin.id);
                        xml_user_attr(out, "            ", "ratchet_temporal", "true");
                        xml_user_attr(out, "            ", "ratchet_sequence", &bin.description);
                        xml_user_attr(
                            out,
                            "            ",
                            "ratchet_window",
                            &bin.window.to_string(),
                        );
                        out.push_str("          </coverpointBin>\n");
                    }
                }
                out.push_str("        </coverpoint>\n");
            }
            for (ci, cross) in self.cross_details.iter().enumerate() {
                out.push_str(&format!(
                    "        <cross name=\"{}\" key=\"{ci}\">\n",
                    xml_attr(&cross.name)
                ));
                out.push_str(&format!(
                    "          <options weight=\"{}\" goal=\"100\" at_least=\"1\"/>\n",
                    cross.weight
                ));
                for point in &cross.points {
                    out.push_str(&format!(
                        "          <crossExpr>{}</crossExpr>\n",
                        xml_text(point)
                    ));
                }
                // Bin index of a combination component within
                // its coverpoint's regular bins (-1 when the
                // report does not resolve it, and for every
                // ignore/illegal combination).
                let bin_index = |point_name: &str, bin_name: &str| -> i64 {
                    self.point_details
                        .iter()
                        .find(|p| p.name == point_name)
                        .and_then(|p| p.bins.iter().position(|b| b.name == bin_name))
                        .map(|i| i as i64)
                        .unwrap_or(-1)
                };
                let cross_bin =
                    |out: &mut String, bins: &[String], kind: &str, count: u64, indices: bool| {
                        out.push_str(&format!(
                            "          <crossBin alias=\"&lt;{}&gt;\" type=\"{kind}\">\n",
                            xml_attr(&bins.join(","))
                        ));
                        for (point, bin) in cross.points.iter().zip(bins.iter()) {
                            let index = if indices { bin_index(point, bin) } else { -1 };
                            out.push_str(&format!("            <index>{index}</index>\n"));
                        }
                        out.push_str(&format!(
                            "            <contents coverageCount=\"{count}\"/>\n"
                        ));
                        out.push_str("          </crossBin>\n");
                    };
                for combo in &cross.combos {
                    cross_bin(out, &combo.bins, "bins", combo.count, true);
                }
                for combo in &cross.ignore_combos {
                    cross_bin(out, combo, "ignore", 0, false);
                }
                for combo in &cross.illegal_combos {
                    cross_bin(out, combo, "illegal", 0, false);
                }
                out.push_str("        </cross>\n");
            }
            for (ci, cross) in self.temporal_cross_details.iter().enumerate() {
                out.push_str(&format!(
                    "        <cross name=\"{}\" key=\"t{ci}\">\n",
                    xml_attr(&cross.name)
                ));
                out.push_str(&format!(
                    "          <options weight=\"{}\" goal=\"100\" at_least=\"1\"/>\n",
                    cross.weight
                ));
                for expr in [&cross.temporal_point, &cross.point] {
                    out.push_str(&format!(
                        "          <crossExpr>{}</crossExpr>\n",
                        xml_text(expr)
                    ));
                }
                let seq_index = |bin_name: &str| -> i64 {
                    self.temporal_point_details
                        .iter()
                        .find(|p| p.name == cross.temporal_point)
                        .and_then(|p| p.bins.iter().position(|b| b.name == bin_name))
                        .map(|i| i as i64)
                        .unwrap_or(-1)
                };
                let val_index = |bin_name: &str| -> i64 {
                    self.point_details
                        .iter()
                        .find(|p| p.name == cross.point)
                        .and_then(|p| p.bins.iter().position(|b| b.name == bin_name))
                        .map(|i| i as i64)
                        .unwrap_or(-1)
                };
                let cross_bin =
                    |out: &mut String, bins: &[String], kind: &str, count: u64, indices: bool| {
                        out.push_str(&format!(
                            "          <crossBin alias=\"&lt;{}&gt;\" type=\"{kind}\">\n",
                            xml_attr(&bins.join(","))
                        ));
                        let (a, b) = if indices && bins.len() == 2 {
                            (seq_index(&bins[0]), val_index(&bins[1]))
                        } else {
                            (-1, -1)
                        };
                        out.push_str(&format!("            <index>{a}</index>\n"));
                        out.push_str(&format!("            <index>{b}</index>\n"));
                        out.push_str(&format!(
                            "            <contents coverageCount=\"{count}\"/>\n"
                        ));
                        out.push_str("          </crossBin>\n");
                    };
                for combo in &cross.combos {
                    cross_bin(out, &combo.bins, "bins", combo.count, true);
                }
                for combo in &cross.ignore_combos {
                    cross_bin(out, combo, "ignore", 0, false);
                }
                for combo in &cross.illegal_combos {
                    cross_bin(out, combo, "illegal", 0, false);
                }
                out.push_str("        </cross>\n");
            }
            out.push_str("      </cgInstance>\n");
        }
        xml_user_attr(out, "      ", "ratchet_id", &self.id);
        if let Some(instance) = &self.instance {
            xml_user_attr(out, "      ", "ratchet_instance", instance);
        }
        xml_user_attr(
            out,
            "      ",
            "ratchet_enabled",
            if self.enabled { "true" } else { "false" },
        );
        xml_user_attr(out, "      ", "ratchet_samples", &self.samples.to_string());
        xml_user_attr(
            out,
            "      ",
            "ratchet_illegal_hits",
            &self.illegal_hits.to_string(),
        );
        out.push_str("    </covergroupCoverage>\n");
        out.push_str("  </instanceCoverages>\n");
    }
}

/// One uncovered bin/combination as a directed-generation
/// target: a hard constraint over one tick's leaf expressions.
#[derive(Clone, Debug)]
pub struct CoverTarget {
    pub label: String,
    pub expr: Expr,
}

/// One uncovered temporal bin/combination as a directed
/// target: the sequence property an attempt must match
/// (for a temporal cross, with the value bin classified
/// at the attempt-start cycle, named in the label).
#[derive(Clone, Debug)]
pub struct TemporalCoverTarget {
    pub label: String,
    pub description: String,
    pub prop: Prop,
    /// Temporal cross only: (value coverpoint, value bin)
    /// classified at the attempt-start cycle.
    pub value: Option<(String, String)>,
}

/// One in-flight sequence attempt.
#[derive(Clone)]
struct PendingAttempt {
    attempt: usize,
    point: String,
    bin: String,
    illegal: bool,
    window: u32,
    /// Value-bin classification at the attempt-start
    /// cycle (temporal-cross context).
    value_bins: BTreeMap<String, Option<String>>,
}

#[derive(Clone)]
pub struct Covergroup {
    pub name: String,
    /// Design instance path when this collector is one
    /// instance of a per-instance covergroup (see
    /// `PerInstanceCovergroups`); `None` for the type
    /// definition / single collector.
    instance: Option<String>,
    /// SV `option.per_instance` (default false).
    per_instance: bool,
    /// SV `type_option.merge_instances` (default true).
    merge_instances: bool,
    /// SV instance `option.weight` (default 1).
    instance_weight: u64,
    /// SV `option.goal` percent (default 100).
    goal: u64,
    points: Vec<Coverpoint>,
    crosses: Vec<Cross>,
    temporal_points: Vec<TemporalCoverpoint>,
    temporal_crosses: Vec<TemporalCross>,
    point_hits: BTreeMap<String, BTreeMap<String, u64>>,
    cross_hits: BTreeMap<String, BTreeMap<Vec<String>, u64>>,
    temporal_hits: BTreeMap<String, BTreeMap<String, u64>>,
    temporal_cross_hits: BTreeMap<String, BTreeMap<Vec<String>, u64>>,
    /// Sampled rows of the current run segment (bounded;
    /// see `sample`), in-flight sequence attempts, and
    /// the absolute cycle of the next sample.
    history: Vec<BTreeMap<String, u128>>,
    history_base: usize,
    cycle: usize,
    pending: Vec<PendingAttempt>,
    pub samples: u64,
    pub illegal_hits: u64,
    /// Runtime collection switch (default on, preserving
    /// historical behavior). Off: `sample`/`sample_trace`
    /// return immediately — no leaf lookup, no classify, no
    /// counts, no illegal-bin check.
    enabled: bool,
}

impl Covergroup {
    pub fn new(name: &str) -> Covergroup {
        Covergroup {
            name: name.into(),
            instance: None,
            per_instance: false,
            merge_instances: true,
            instance_weight: 1,
            goal: 100,
            points: Vec::new(),
            crosses: Vec::new(),
            temporal_points: Vec::new(),
            temporal_crosses: Vec::new(),
            point_hits: BTreeMap::new(),
            cross_hits: BTreeMap::new(),
            temporal_hits: BTreeMap::new(),
            temporal_cross_hits: BTreeMap::new(),
            history: Vec::new(),
            history_base: 0,
            cycle: 0,
            pending: Vec::new(),
            samples: 0,
            illegal_hits: 0,
            enabled: true,
        }
    }

    /// Whether coverage collection is currently on.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Runtime on/off switch. Turning collection off does
    /// not clear counts already collected; turning it back
    /// on resumes counting from them.
    pub fn set_enabled(&mut self, enabled: bool) {
        if !enabled && self.enabled {
            // Rows seen while off are never retro-counted,
            // and a sequence must not span the gap.
            self.begin_run();
        }
        self.enabled = enabled;
    }

    /// Start a new run segment: temporal history and
    /// in-flight sequence attempts are dropped (counts
    /// already collected are preserved). Call between
    /// independent traces so no sequence attempt spans
    /// the boundary.
    pub fn begin_run(&mut self) {
        self.history.clear();
        self.history_base = 0;
        self.cycle = 0;
        self.pending.clear();
    }

    /// Builder form of `set_enabled`.
    pub fn with_enabled(mut self, enabled: bool) -> Covergroup {
        self.enabled = enabled;
        self
    }

    /// SV `option.per_instance`: keep and report each
    /// design instance's coverage separately.
    pub fn with_per_instance(mut self, per_instance: bool) -> Covergroup {
        self.per_instance = per_instance;
        self
    }
    /// SV `type_option.merge_instances`: merge instance
    /// counts into the type report. When false, type
    /// coverage is the instance-weighted average of the
    /// instance coverages and no merged counts exist.
    pub fn with_merge_instances(mut self, merge_instances: bool) -> Covergroup {
        self.merge_instances = merge_instances;
        self
    }
    /// SV instance `option.weight` (type-average weight;
    /// validated > 0 at instantiation).
    pub fn with_instance_weight(mut self, weight: u64) -> Covergroup {
        self.instance_weight = weight;
        self
    }
    /// SV `option.goal` percent (validated 1..=100 at
    /// instantiation).
    pub fn with_goal(mut self, goal: u64) -> Covergroup {
        self.goal = goal;
        self
    }
    pub fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }
    pub fn per_instance(&self) -> bool {
        self.per_instance
    }
    pub fn merge_instances(&self) -> bool {
        self.merge_instances
    }
    pub fn instance_weight(&self) -> u64 {
        self.instance_weight
    }
    pub fn goal(&self) -> u64 {
        self.goal
    }

    fn validate_options(&self) -> Res<()> {
        if self.instance_weight == 0 {
            return Err(CrgError::Refused(format!(
                "covergroup `{}` has zero instance weight (refused by name)",
                self.name
            )));
        }
        if self.goal == 0 || self.goal > 100 {
            return Err(CrgError::Refused(format!(
                "covergroup `{}` goal {} is outside 1..=100 percent (refused by name)",
                self.name, self.goal
            )));
        }
        if !self.per_instance && !self.merge_instances {
            return Err(CrgError::Refused(format!(
                "covergroup `{}` sets per_instance=false and merge_instances=false (refused by name: no instance data and no merged type data would be reported)",
                self.name
            )));
        }
        Ok(())
    }

    /// Clear every collected count/history (definition and
    /// options preserved).
    pub fn reset_counts(&mut self) {
        for hits in self.point_hits.values_mut() {
            hits.clear();
        }
        for hits in self.cross_hits.values_mut() {
            hits.clear();
        }
        for hits in self.temporal_hits.values_mut() {
            hits.clear();
        }
        for hits in self.temporal_cross_hits.values_mut() {
            hits.clear();
        }
        self.samples = 0;
        self.illegal_hits = 0;
        self.begin_run();
    }

    /// One design instance of this covergroup definition:
    /// same points/crosses/temporal bins, fresh counts,
    /// `per_instance` on, report paths prefixed by the
    /// instance path. Sampling takes local leaf rows (the
    /// instance's own leaves); `PerInstanceCovergroups`
    /// samples many instances from one prefixed row.
    pub fn instantiate(&self, instance: &str) -> Res<Covergroup> {
        if instance.is_empty() {
            return Err(CrgError::Refused(format!(
                "covergroup `{}` instance path is empty (refused by name)",
                self.name
            )));
        }
        if let Some(existing) = &self.instance {
            return Err(CrgError::Refused(format!(
                "covergroup `{}` is already instance `{existing}`; instantiate from the type definition, not from an instance (refused by name)",
                self.name
            )));
        }
        self.validate_options()?;
        let mut group = self.clone();
        group.instance = Some(instance.to_string());
        group.per_instance = true;
        group.reset_counts();
        Ok(group)
    }

    /// Hierarchical report path prefix: `[instance, group]`
    /// for an instance, `[group]` for the type.
    fn path_prefix(&self) -> Vec<String> {
        match &self.instance {
            Some(instance) => vec![instance.clone(), self.name.clone()],
            None => vec![self.name.clone()],
        }
    }
    fn label_prefix(&self) -> String {
        match &self.instance {
            Some(instance) => format!("{instance}:"),
            None => String::new(),
        }
    }
    /// Declared coverpoints, in declaration order.
    /// Read-only access for formal closure discharge
    /// (crate::closure), which must enumerate exactly
    /// the bins sampling classifies.
    pub fn points(&self) -> &[Coverpoint] {
        &self.points
    }

    /// Declared crosses, in declaration order.
    pub fn crosses(&self) -> &[Cross] {
        &self.crosses
    }
    /// Declared temporal coverpoints, in declaration order.
    pub fn temporal_points(&self) -> &[TemporalCoverpoint] {
        &self.temporal_points
    }
    /// Declared temporal crosses, in declaration order.
    pub fn temporal_crosses(&self) -> &[TemporalCross] {
        &self.temporal_crosses
    }
    fn name_taken(&self, name: &str) -> bool {
        self.points.iter().any(|p| p.name == name)
            || self.crosses.iter().any(|c| c.name == name)
            || self.temporal_points.iter().any(|p| p.name == name)
            || self.temporal_crosses.iter().any(|c| c.name == name)
    }

    pub fn add_point(&mut self, p: Coverpoint) -> Res<()> {
        p.validate()?;
        if self.name_taken(&p.name) {
            return Err(CrgError::Refused(format!(
                "duplicate coverpoint `{}`",
                p.name
            )));
        }
        self.point_hits.insert(p.name.clone(), BTreeMap::new());
        self.points.push(p);
        Ok(())
    }
    pub fn add_cross(&mut self, c: Cross) -> Res<()> {
        if self.name_taken(&c.name) {
            return Err(CrgError::Refused(format!("duplicate cross `{}`", c.name)));
        }
        if c.points.len() < 2 {
            return Err(CrgError::Refused(format!(
                "cross `{}` needs at least two coverpoints",
                c.name
            )));
        }
        for name in &c.points {
            if !self.points.iter().any(|p| &p.name == name) {
                return Err(CrgError::Refused(format!(
                    "cross `{}` names unknown coverpoint `{name}`",
                    c.name
                )));
            }
        }
        for combo in c.ignore_combos.iter().chain(c.illegal_combos.iter()) {
            if combo.len() != c.points.len() {
                return Err(CrgError::Refused(format!(
                    "cross `{}` combo {combo:?} arity != {} points",
                    c.name,
                    c.points.len()
                )));
            }
            for (point_name, bin_name) in c.points.iter().zip(combo.iter()) {
                let point = self.points.iter().find(|p| &p.name == point_name).unwrap();
                if !point.bins.iter().any(|b| &b.name == bin_name) {
                    return Err(CrgError::Refused(format!(
                        "cross `{}` combo names unknown bin `{point_name}.{bin_name}`",
                        c.name
                    )));
                }
            }
        }
        self.cross_hits.insert(c.name.clone(), BTreeMap::new());
        self.crosses.push(c);
        Ok(())
    }

    pub fn add_temporal_point(&mut self, p: TemporalCoverpoint) -> Res<()> {
        p.validate()?;
        if self.name_taken(&p.name) {
            return Err(CrgError::Refused(format!(
                "duplicate temporal coverpoint `{}`",
                p.name
            )));
        }
        self.temporal_hits.insert(p.name.clone(), BTreeMap::new());
        self.temporal_points.push(p);
        Ok(())
    }
    pub fn add_temporal_cross(&mut self, c: TemporalCross) -> Res<()> {
        if self.name_taken(&c.name) {
            return Err(CrgError::Refused(format!(
                "duplicate temporal cross `{}`",
                c.name
            )));
        }
        if c.weight == 0 {
            return Err(CrgError::Refused(format!(
                "temporal cross `{}` has zero weight",
                c.name
            )));
        }
        let tpoint = self
            .temporal_points
            .iter()
            .find(|p| p.name == c.temporal_point)
            .ok_or_else(|| {
                CrgError::Refused(format!(
                    "temporal cross `{}` names unknown temporal coverpoint `{}`",
                    c.name, c.temporal_point
                ))
            })?;
        let point = self
            .points
            .iter()
            .find(|p| p.name == c.point)
            .ok_or_else(|| {
                CrgError::Refused(format!(
                    "temporal cross `{}` names unknown coverpoint `{}`",
                    c.name, c.point
                ))
            })?;
        let mut combos = BTreeSet::new();
        for combo in c.ignore_combos.iter().chain(c.illegal_combos.iter()) {
            if combo.len() != 2 {
                return Err(CrgError::Refused(format!(
                    "temporal cross `{}` combo {combo:?} arity != 2 ([sequence_bin, value_bin])",
                    c.name
                )));
            }
            if !combos.insert(combo.clone()) {
                return Err(CrgError::Refused(format!(
                    "temporal cross `{}` declares combination {combo:?} more than once across ignore/illegal (refused by name)",
                    c.name
                )));
            }
            if !tpoint.bins.iter().any(|b| b.name == combo[0]) {
                return Err(CrgError::Refused(format!(
                    "temporal cross `{}` combo names unknown sequence bin `{}.{}`",
                    c.name, c.temporal_point, combo[0]
                )));
            }
            if !point.bins.iter().any(|b| b.name == combo[1]) {
                return Err(CrgError::Refused(format!(
                    "temporal cross `{}` combo names unknown bin `{}.{}`",
                    c.name, c.point, combo[1]
                )));
            }
        }
        self.temporal_cross_hits
            .insert(c.name.clone(), BTreeMap::new());
        self.temporal_crosses.push(c);
        Ok(())
    }

    /// Census validation against a transition system: every
    /// coverpoint leaf must exist (inputs/outputs are exposed
    /// as leaves by `Campaign`).
    pub fn validate(&self, ts: &TransitionSystem) -> Res<()> {
        for p in &self.points {
            if !ts.leaves.contains_key(&p.leaf) {
                return Err(CrgError::Refused(format!(
                    "coverpoint `{}` leaf `{}` is not in the census of {} (leaves: {})",
                    p.name,
                    p.leaf,
                    ts.name,
                    ts.leaves.keys().cloned().collect::<Vec<_>>().join(", ")
                )));
            }
        }
        for p in &self.temporal_points {
            for b in p
                .bins
                .iter()
                .chain(p.ignore_bins.iter())
                .chain(p.illegal_bins.iter())
            {
                let mut leaves = BTreeSet::new();
                b.prop.leaves(&mut leaves);
                for leaf in leaves {
                    if !ts.leaves.contains_key(&leaf) {
                        return Err(CrgError::Refused(format!(
                            "temporal coverpoint `{}` bin `{}` leaf `{leaf}` is not in the census of {} (leaves: {})",
                            p.name,
                            b.name,
                            ts.name,
                            ts.leaves.keys().cloned().collect::<Vec<_>>().join(", ")
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// Census validation for an instance against a
    /// hierarchy transition system whose leaves are
    /// prefixed by the instance path (`top.u0.count`).
    /// A type collector validates its local leaves as-is.
    pub fn validate_prefixed(&self, ts: &TransitionSystem) -> Res<()> {
        let prefix = match &self.instance {
            Some(instance) => format!("{instance}."),
            None => String::new(),
        };
        let check = |leaf: &str, what: String| -> Res<()> {
            let prefixed = format!("{prefix}{leaf}");
            if ts.leaves.contains_key(&prefixed) {
                Ok(())
            } else {
                Err(CrgError::Refused(format!(
                    "{what} leaf `{prefixed}` is not in the census of {} (leaves: {})",
                    ts.name,
                    ts.leaves.keys().cloned().collect::<Vec<_>>().join(", ")
                )))
            }
        };
        for p in &self.points {
            check(&p.leaf, format!("coverpoint `{}`", p.name))?;
        }
        for p in &self.temporal_points {
            for b in p
                .bins
                .iter()
                .chain(p.ignore_bins.iter())
                .chain(p.illegal_bins.iter())
            {
                let mut leaves = BTreeSet::new();
                b.prop.leaves(&mut leaves);
                for leaf in leaves {
                    check(
                        &leaf,
                        format!("temporal coverpoint `{}` bin `{}`", p.name, b.name),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Sample one cycle's leaf row. Illegal bin/combination
    /// hits are named errors (and counted in `illegal_hits`).
    pub fn sample(&mut self, row: &BTreeMap<String, u128>) -> Res<()> {
        match self.sample_inner(row) {
            Ok(()) => Ok(()),
            Err(e) => Err(match (&self.instance, e) {
                (Some(instance), CrgError::Illegal(m)) => {
                    CrgError::Illegal(format!("instance `{instance}`: {m}"))
                }
                (Some(instance), CrgError::Refused(m)) => {
                    CrgError::Refused(format!("instance `{instance}`: {m}"))
                }
                (_, e) => e,
            }),
        }
    }

    fn sample_inner(&mut self, row: &BTreeMap<String, u128>) -> Res<()> {
        if !self.enabled {
            // Collection off: no sampling overhead or counts
            // (row is not even inspected).
            return Ok(());
        }
        self.samples += 1;
        // Temporal leaves must be present: a missing leaf
        // would silently never hit, so refuse by name
        // before anything is counted this cycle.
        for p in &self.temporal_points {
            for b in p.bins.iter().chain(p.illegal_bins.iter()) {
                let mut leaves = BTreeSet::new();
                b.prop.leaves(&mut leaves);
                for leaf in leaves {
                    if !row.contains_key(&leaf) {
                        return Err(CrgError::Refused(format!(
                            "temporal coverpoint `{}` bin `{}` leaf `{leaf}` missing from sample row",
                            p.name, b.name
                        )));
                    }
                }
            }
        }
        let mut bin_of: BTreeMap<String, Option<String>> = BTreeMap::new();
        for p in &self.points {
            let v = row.get(&p.leaf).copied().ok_or_else(|| {
                CrgError::Refused(format!(
                    "coverpoint `{}` leaf `{}` missing from sample row",
                    p.name, p.leaf
                ))
            })?;
            match p.classify(v) {
                Ok(Some(bin)) => {
                    *self
                        .point_hits
                        .get_mut(&p.name)
                        .unwrap()
                        .entry(bin.name.clone())
                        .or_insert(0) += 1;
                    bin_of.insert(p.name.clone(), Some(bin.name.clone()));
                }
                Ok(None) => {
                    bin_of.insert(p.name.clone(), None);
                }
                Err(e) => {
                    self.illegal_hits += 1;
                    // The row never entered temporal
                    // history; no sequence spans it.
                    self.begin_run();
                    return Err(e);
                }
            }
        }
        for c in &self.crosses {
            let combo: Option<Vec<String>> = c
                .points
                .iter()
                .map(|name| bin_of.get(name).cloned().flatten())
                .collect();
            let Some(combo) = combo else { continue };
            if c.illegal_combos.contains(&combo) {
                self.illegal_hits += 1;
                // begin_run, inlined for disjoint borrows.
                self.history.clear();
                self.history_base = 0;
                self.cycle = 0;
                self.pending.clear();
                return Err(CrgError::Illegal(format!(
                    "illegal cross combination hit: cross `{}` combo {combo:?}",
                    c.name
                )));
            }
            if c.ignore_combos.contains(&combo) {
                continue;
            }
            *self
                .cross_hits
                .get_mut(&c.name)
                .unwrap()
                .entry(combo)
                .or_insert(0) += 1;
        }
        if !self.temporal_points.is_empty() {
            self.sample_temporal(row, &bin_of)?;
        }
        Ok(())
    }

    /// Temporal sampling for one cycle: record the row,
    /// start an attempt for every regular/illegal
    /// sequence bin, and resolve in-flight attempts.
    /// A hit counts once per attempt at its deciding
    /// (first-match) cycle; attempts expire after their
    /// window. Illegal sequence/cross hits take
    /// precedence over regular hits deciding this cycle
    /// (regular hits are dropped, not counted).
    fn sample_temporal(
        &mut self,
        row: &BTreeMap<String, u128>,
        bin_of: &BTreeMap<String, Option<String>>,
    ) -> Res<()> {
        let cycle = self.cycle;
        self.history.push(row.clone());
        for p in &self.temporal_points {
            for (bins, illegal) in [(&p.bins, false), (&p.illegal_bins, true)] {
                for b in bins {
                    self.pending.push(PendingAttempt {
                        attempt: cycle,
                        point: p.name.clone(),
                        bin: b.name.clone(),
                        illegal,
                        window: b.window().expect("validated window"),
                        value_bins: bin_of.clone(),
                    });
                }
            }
        }
        let mut hits: Vec<PendingAttempt> = Vec::new();
        let mut keep: Vec<PendingAttempt> = Vec::new();
        for att in std::mem::take(&mut self.pending) {
            let point = self
                .temporal_points
                .iter()
                .find(|p| p.name == att.point)
                .expect("pending point");
            let bins = if att.illegal {
                &point.illegal_bins
            } else {
                &point.bins
            };
            let bin = bins
                .iter()
                .find(|b| b.name == att.bin)
                .expect("pending bin");
            let rel = att.attempt - self.history_base;
            if bin.prop.eval(&self.history, rel) == Some(true) {
                hits.push(att);
            } else if cycle - att.attempt >= att.window as usize {
                // Expired unmatched: never counted.
            } else {
                keep.push(att);
            }
        }
        self.pending = keep;
        self.cycle += 1;
        // Bound history: pending attempts are within 128
        // cycles and $past depth is at most 128, so
        // retaining >1024 rows keeps every evaluation
        // exact.
        if self.history.len() > 2048 {
            self.history.drain(..1024);
            self.history_base += 1024;
        }
        if let Some(att) = hits.iter().find(|a| a.illegal) {
            self.illegal_hits += 1;
            return Err(CrgError::Illegal(format!(
                "illegal sequence bin hit: temporal coverpoint `{}` bin `{}` attempt cycle {} matched at cycle {cycle}",
                att.point, att.bin, att.attempt
            )));
        }
        // Temporal-cross combinations from regular hits.
        let mut cross_hits: Vec<(String, Vec<String>)> = Vec::new();
        for att in &hits {
            for c in &self.temporal_crosses {
                if c.temporal_point != att.point {
                    continue;
                }
                let Some(Some(value_bin)) = att.value_bins.get(&c.point) else {
                    continue;
                };
                let combo = vec![att.bin.clone(), value_bin.clone()];
                if c.illegal_combos.contains(&combo) {
                    self.illegal_hits += 1;
                    return Err(CrgError::Illegal(format!(
                        "illegal temporal cross combination hit: cross `{}` combo {combo:?} attempt cycle {} matched at cycle {cycle}",
                        c.name, att.attempt
                    )));
                }
                if !c.ignore_combos.contains(&combo) {
                    cross_hits.push((c.name.clone(), combo));
                }
            }
        }
        for att in &hits {
            *self
                .temporal_hits
                .get_mut(&att.point)
                .unwrap()
                .entry(att.bin.clone())
                .or_insert(0) += 1;
        }
        for (name, combo) in cross_hits {
            *self
                .temporal_cross_hits
                .get_mut(&name)
                .unwrap()
                .entry(combo)
                .or_insert(0) += 1;
        }
        Ok(())
    }

    /// Sample a trace as consecutive cycles of the
    /// current run segment. Call `begin_run` first for
    /// an independent trace so no sequence attempt spans
    /// the boundary.
    pub fn sample_trace(&mut self, rows: &[BTreeMap<String, u128>]) -> Res<()> {
        for row in rows {
            self.sample(row)?;
        }
        Ok(())
    }

    fn cross_total(&self, c: &Cross) -> usize {
        let product: usize = c
            .points
            .iter()
            .map(|name| {
                self.points
                    .iter()
                    .find(|p| &p.name == name)
                    .unwrap()
                    .bins
                    .len()
            })
            .product();
        product - c.ignore_combos.len() - c.illegal_combos.len()
    }

    pub fn report(&self) -> CoverReport {
        let prefix = self.path_prefix();
        let mut report = CoverReport {
            id: id_of(&prefix),
            path: prefix.clone(),
            name: self.name.clone(),
            instance: self.instance.clone(),
            per_instance: self.per_instance,
            merge_instances: self.merge_instances,
            instance_weight: self.instance_weight,
            goal: self.goal,
            enabled: self.enabled,
            samples: self.samples,
            illegal_hits: self.illegal_hits,
            ..Default::default()
        };
        let mut weighted_sum = 0.0;
        let mut weight_total = 0.0;
        for p in &self.points {
            let hit = self.point_hits[&p.name].len();
            let total = p.bins.len();
            report.points.push((p.name.clone(), hit, total));
            let counts = &self.point_hits[&p.name];
            let detail = |bins: &[Bin]| -> Vec<BinCount> {
                bins.iter()
                    .map(|b| BinCount {
                        id: id_of(&[prefix.clone(), vec![p.name.clone(), b.name.clone()]].concat()),
                        path: [prefix.clone(), vec![p.name.clone(), b.name.clone()]].concat(),
                        name: b.name.clone(),
                        lo: b.lo,
                        hi: b.hi,
                        count: counts.get(&b.name).copied().unwrap_or(0),
                    })
                    .collect()
            };
            report.point_details.push(CoverpointReport {
                id: id_of(&[prefix.clone(), vec![p.name.clone()]].concat()),
                path: [prefix.clone(), vec![p.name.clone()]].concat(),
                name: p.name.clone(),
                leaf: p.leaf.clone(),
                weight: p.weight,
                hit,
                total,
                bins: detail(&p.bins),
                ignore_bins: detail(&p.ignore_bins),
                illegal_bins: detail(&p.illegal_bins),
            });
            report.hit += hit;
            report.total += total;
            weighted_sum += p.weight as f64 * hit as f64 / total as f64;
            weight_total += p.weight as f64;
        }
        for c in &self.crosses {
            let hit = self.cross_hits[&c.name].len();
            let total = self.cross_total(c);
            report.crosses.push((c.name.clone(), hit, total));
            // Enumerate every regular combination in
            // declaration order, count 0 when never hit.
            let point_bins: Vec<Vec<&Bin>> = c
                .points
                .iter()
                .map(|name| {
                    self.points
                        .iter()
                        .find(|p| &p.name == name)
                        .unwrap()
                        .bins
                        .iter()
                        .collect()
                })
                .collect();
            let mut combos: Vec<Vec<String>> = vec![Vec::new()];
            for bins in &point_bins {
                let mut next = Vec::new();
                for prefix in &combos {
                    for bin in bins {
                        let mut combo = prefix.clone();
                        combo.push(bin.name.clone());
                        next.push(combo);
                    }
                }
                combos = next;
            }
            let combo_counts = combos
                .into_iter()
                .filter(|names| {
                    !c.ignore_combos.contains(names) && !c.illegal_combos.contains(names)
                })
                .map(|names| {
                    let mut path = prefix.clone();
                    path.push(c.name.clone());
                    path.extend(names.iter().cloned());
                    CrossComboCount {
                        id: stable_id(&path.iter().map(|x| x.as_str()).collect::<Vec<_>>()),
                        path,
                        count: self.cross_hits[&c.name].get(&names).copied().unwrap_or(0),
                        bins: names,
                    }
                })
                .collect();
            report.cross_details.push(CrossReport {
                id: id_of(&[prefix.clone(), vec![c.name.clone()]].concat()),
                path: [prefix.clone(), vec![c.name.clone()]].concat(),
                name: c.name.clone(),
                points: c.points.clone(),
                weight: c.weight,
                hit,
                total,
                combos: combo_counts,
                ignore_combos: c.ignore_combos.clone(),
                illegal_combos: c.illegal_combos.clone(),
            });
            report.hit += hit;
            report.total += total;
            if total > 0 {
                weighted_sum += c.weight as f64 * hit as f64 / total as f64;
                weight_total += c.weight as f64;
            }
        }
        for p in &self.temporal_points {
            let hit = self.temporal_hits[&p.name].len();
            let total = p.bins.len();
            report.temporal_points.push((p.name.clone(), hit, total));
            let counts = &self.temporal_hits[&p.name];
            let detail = |bins: &[SequenceBin]| -> Vec<SequenceBinCount> {
                bins.iter()
                    .map(|b| SequenceBinCount {
                        id: id_of(&[prefix.clone(), vec![p.name.clone(), b.name.clone()]].concat()),
                        path: [prefix.clone(), vec![p.name.clone(), b.name.clone()]].concat(),
                        name: b.name.clone(),
                        description: b.description.clone(),
                        window: b.window().expect("validated window"),
                        count: counts.get(&b.name).copied().unwrap_or(0),
                    })
                    .collect()
            };
            report
                .temporal_point_details
                .push(TemporalCoverpointReport {
                    id: id_of(&[prefix.clone(), vec![p.name.clone()]].concat()),
                    path: [prefix.clone(), vec![p.name.clone()]].concat(),
                    name: p.name.clone(),
                    weight: p.weight,
                    hit,
                    total,
                    bins: detail(&p.bins),
                    ignore_bins: detail(&p.ignore_bins),
                    illegal_bins: detail(&p.illegal_bins),
                });
            report.hit += hit;
            report.total += total;
            weighted_sum += p.weight as f64 * hit as f64 / total as f64;
            weight_total += p.weight as f64;
        }
        for c in &self.temporal_crosses {
            let tpoint = self
                .temporal_points
                .iter()
                .find(|p| p.name == c.temporal_point)
                .unwrap();
            let point = self.points.iter().find(|p| p.name == c.point).unwrap();
            let mut combos: Vec<Vec<String>> = Vec::new();
            for sb in &tpoint.bins {
                for vb in &point.bins {
                    combos.push(vec![sb.name.clone(), vb.name.clone()]);
                }
            }
            let combo_counts: Vec<CrossComboCount> = combos
                .into_iter()
                .filter(|names| {
                    !c.ignore_combos.contains(names) && !c.illegal_combos.contains(names)
                })
                .map(|names| {
                    let mut path = prefix.clone();
                    path.push(c.name.clone());
                    path.extend(names.iter().cloned());
                    CrossComboCount {
                        id: stable_id(&path.iter().map(|x| x.as_str()).collect::<Vec<_>>()),
                        path,
                        count: self.temporal_cross_hits[&c.name]
                            .get(&names)
                            .copied()
                            .unwrap_or(0),
                        bins: names,
                    }
                })
                .collect();
            let hit = self.temporal_cross_hits[&c.name].len();
            let total = combo_counts.len();
            report.temporal_crosses.push((c.name.clone(), hit, total));
            report.temporal_cross_details.push(TemporalCrossReport {
                id: id_of(&[prefix.clone(), vec![c.name.clone()]].concat()),
                path: [prefix.clone(), vec![c.name.clone()]].concat(),
                name: c.name.clone(),
                temporal_point: c.temporal_point.clone(),
                point: c.point.clone(),
                weight: c.weight,
                hit,
                total,
                combos: combo_counts,
                ignore_combos: c.ignore_combos.clone(),
                illegal_combos: c.illegal_combos.clone(),
            });
            report.hit += hit;
            report.total += total;
            if total > 0 {
                weighted_sum += c.weight as f64 * hit as f64 / total as f64;
                weight_total += c.weight as f64;
            }
        }
        report.weighted_pct = if weight_total > 0.0 {
            weighted_sum / weight_total * 100.0
        } else {
            100.0
        };
        report
    }

    /// JSON export of the current report
    /// (`CoverReport::to_json`, schema `ratchet.coverage/1`).
    pub fn export_json(&self) -> String {
        self.report().to_json()
    }

    /// Write the JSON export to `path` (created/truncated).
    pub fn export_json_to(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        std::fs::write(path, self.export_json())
    }

    /// UCIS 1.0 XML interchange export of the current
    /// report (`CoverReport::to_ucis_xml`).
    pub fn export_ucis_xml(&self) -> String {
        self.report().to_ucis_xml()
    }

    /// Write the UCIS XML export to `path`
    /// (created/truncated).
    pub fn export_ucis_xml_to(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        std::fs::write(path, self.export_ucis_xml())
    }

    fn bin_expr(&self, ts: &TransitionSystem, point: &Coverpoint, bin: &Bin) -> Expr {
        self.bin_expr_with_leaf(ts.leaves[&point.leaf].clone(), bin)
    }

    fn bin_expr_with_leaf(&self, leaf: Expr, bin: &Bin) -> Expr {
        // Compare in the leaf's sort; Bool leaves are 0/1.
        let sort = leaf.sort();
        let lit = |v: u128| match sort {
            crate::smt::Sort::Bool => Expr::Bool(v != 0),
            crate::smt::Sort::Bv(w) => Expr::bv(v, w),
            crate::smt::Sort::Int => Expr::int(v as i128),
            crate::smt::Sort::Data(name) => {
                panic!("coverage bin over datatype sort `{name}` (named refusal; bins are scalar)")
            }
        };
        if bin.lo == bin.hi {
            Expr::eq(leaf, lit(bin.lo))
        } else {
            Expr::and(vec![
                Expr::uge(leaf.clone(), lit(bin.lo)),
                Expr::ule(leaf, lit(bin.hi)),
            ])
        }
    }

    /// Uncovered bins/combinations as directed targets, in
    /// declaration order (crosses after points). The caller
    /// tries targets until one is SAT from the current state;
    /// UNSAT targets are unreachable this cycle, not failures.
    pub fn uncovered_targets(&self, ts: &TransitionSystem) -> Res<Vec<CoverTarget>> {
        self.uncovered_targets_inner(ts, false)
    }

    /// `uncovered_targets` against a hierarchy transition
    /// system whose leaves are prefixed by the instance
    /// path (`top.u0.count`); target expressions spell the
    /// prefixed leaves and labels name the instance.
    pub fn uncovered_targets_prefixed(&self, ts: &TransitionSystem) -> Res<Vec<CoverTarget>> {
        self.uncovered_targets_inner(ts, true)
    }

    fn uncovered_targets_inner(
        &self,
        ts: &TransitionSystem,
        prefixed: bool,
    ) -> Res<Vec<CoverTarget>> {
        if prefixed {
            self.validate_prefixed(ts)?;
        } else {
            self.validate(ts)?;
        }
        let leaf_of = |point: &Coverpoint| -> Expr {
            if prefixed {
                let key = match &self.instance {
                    Some(instance) => format!("{instance}.{}", point.leaf),
                    None => point.leaf.clone(),
                };
                ts.leaves[&key].clone()
            } else {
                ts.leaves[&point.leaf].clone()
            }
        };
        let mut out = Vec::new();
        for p in &self.points {
            for bin in &p.bins {
                if !self.point_hits[&p.name].contains_key(&bin.name) {
                    out.push(CoverTarget {
                        label: format!("{}{}.{}", self.label_prefix(), p.name, bin.name),
                        expr: self.bin_expr_with_leaf(leaf_of(p), bin),
                    });
                }
            }
        }
        for c in &self.crosses {
            // Enumerate combinations in declaration order.
            let point_bins: Vec<Vec<&Bin>> = c
                .points
                .iter()
                .map(|name| {
                    self.points
                        .iter()
                        .find(|p| &p.name == name)
                        .unwrap()
                        .bins
                        .iter()
                        .collect()
                })
                .collect();
            let mut combos: Vec<Vec<&Bin>> = vec![Vec::new()];
            for bins in &point_bins {
                let mut next = Vec::new();
                for prefix in &combos {
                    for bin in bins {
                        let mut combo = prefix.clone();
                        combo.push(bin);
                        next.push(combo);
                    }
                }
                combos = next;
            }
            for combo in combos {
                let names: Vec<String> = combo.iter().map(|b| b.name.clone()).collect();
                if c.ignore_combos.contains(&names)
                    || c.illegal_combos.contains(&names)
                    || self.cross_hits[&c.name].contains_key(&names)
                {
                    continue;
                }
                let exprs: Vec<Expr> = c
                    .points
                    .iter()
                    .zip(combo.iter())
                    .map(|(point_name, bin)| {
                        let point = self.points.iter().find(|p| &p.name == point_name).unwrap();
                        self.bin_expr_with_leaf(leaf_of(point), bin)
                    })
                    .collect();
                out.push(CoverTarget {
                    label: format!("{}{}[{}]", self.label_prefix(), c.name, names.join(",")),
                    expr: Expr::and(exprs),
                });
            }
        }
        Ok(out)
    }

    /// Uncovered temporal bins/combinations as directed
    /// targets, in declaration order (temporal crosses
    /// after temporal points). Cover-directed campaigns
    /// plan multi-cycle stimulus toward these targets
    /// (bounded-unroll planning from the current state);
    /// they also feed closure discharge.
    pub fn uncovered_temporal_targets(&self) -> Vec<TemporalCoverTarget> {
        let mut out = Vec::new();
        for p in &self.temporal_points {
            for bin in &p.bins {
                if !self.temporal_hits[&p.name].contains_key(&bin.name) {
                    out.push(TemporalCoverTarget {
                        label: format!("{}{}.{}", self.label_prefix(), p.name, bin.name),
                        description: bin.description.clone(),
                        prop: bin.prop.clone(),
                        value: None,
                    });
                }
            }
        }
        for c in &self.temporal_crosses {
            let tpoint = self
                .temporal_points
                .iter()
                .find(|p| p.name == c.temporal_point)
                .unwrap();
            let point = self.points.iter().find(|p| p.name == c.point).unwrap();
            for sb in &tpoint.bins {
                for vb in &point.bins {
                    let names = vec![sb.name.clone(), vb.name.clone()];
                    if c.ignore_combos.contains(&names)
                        || c.illegal_combos.contains(&names)
                        || self.temporal_cross_hits[&c.name].contains_key(&names)
                    {
                        continue;
                    }
                    out.push(TemporalCoverTarget {
                        label: format!("{}{}[{}]", self.label_prefix(), c.name, names.join(",")),
                        description: format!(
                            "{} with {}.{} at attempt start",
                            sb.description, c.point, vb.name
                        ),
                        prop: sb.prop.clone(),
                        value: Some((c.point.clone(), vb.name.clone())),
                    });
                }
            }
        }
        out
    }

    /// Whether any temporal bin/combination is still
    /// uncovered (cover-directed campaigns keep sampling
    /// plain cycles toward them instead of stopping).
    pub fn has_uncovered_temporal(&self) -> bool {
        !self.uncovered_temporal_targets().is_empty()
    }

    /// One-tick classification expression for a temporal
    /// target's cross value bin (attempt-start context),
    /// or None for a plain temporal bin. Unknown
    /// point/bin names refuse by name.
    pub fn temporal_target_value_expr(
        &self,
        ts: &TransitionSystem,
        target: &TemporalCoverTarget,
    ) -> Res<Option<Expr>> {
        let Some((point_name, bin_name)) = &target.value else {
            return Ok(None);
        };
        let point = self
            .points
            .iter()
            .find(|p| &p.name == point_name)
            .ok_or_else(|| {
                CrgError::Refused(format!(
                    "temporal target `{}` value coverpoint `{point_name}` not in covergroup `{}` (refused by name)",
                    target.label, self.name
                ))
            })?;
        let bin = point.bins.iter().find(|b| &b.name == bin_name).ok_or_else(|| {
            CrgError::Refused(format!(
                "temporal target `{}` value bin `{point_name}.{bin_name}` not declared (refused by name)",
                target.label
            ))
        })?;
        Ok(Some(self.bin_expr(ts, point, bin)))
    }
}

/// Maximum design instances in one per-instance
/// covergroup collection (refused by name beyond).
pub const PER_INSTANCE_CAP: usize = 1024;

/// Per-instance covergroup collection: one covergroup
/// definition instantiated per design instance (SV
/// covergroup instances), each with its own counts,
/// temporal history, runtime enable, weight, and goal.
///
/// Options (from the template, SV names): `per_instance`
/// keeps/reports instance data separately;
/// `merge_instances` merges instance counts into the type
/// report. Both false refuses by name (nothing would be
/// reported). With `merge_instances=false` there is no
/// merged-count type report: type coverage is the
/// instance-weighted average of instance coverages.
/// With `per_instance=false` only the merged type report
/// is exposed (instance counts still collect separately
/// internally and merge exactly).
pub struct PerInstanceCovergroups {
    template: Covergroup,
    instances: Vec<Covergroup>,
}

impl PerInstanceCovergroups {
    pub fn new(template: Covergroup) -> Res<PerInstanceCovergroups> {
        if let Some(instance) = template.instance() {
            return Err(CrgError::Refused(format!(
                "per-instance covergroup `{}` template is already instance `{instance}` (refused by name; pass the type definition)",
                template.name
            )));
        }
        template.validate_options()?;
        Ok(PerInstanceCovergroups {
            template,
            instances: Vec::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.template.name
    }
    pub fn per_instance(&self) -> bool {
        self.template.per_instance()
    }
    pub fn merge_instances(&self) -> bool {
        self.template.merge_instances()
    }
    pub fn template(&self) -> &Covergroup {
        &self.template
    }
    pub fn instances(&self) -> &[Covergroup] {
        &self.instances
    }
    pub fn instance_paths(&self) -> Vec<String> {
        self.instances
            .iter()
            .map(|g| g.instance().expect("instance").to_string())
            .collect()
    }
    pub fn instance(&self, path: &str) -> Option<&Covergroup> {
        self.instances.iter().find(|g| g.instance() == Some(path))
    }
    pub fn instance_mut(&mut self, path: &str) -> Option<&mut Covergroup> {
        self.instances
            .iter_mut()
            .find(|g| g.instance() == Some(path))
    }
    fn instance_mut_named(&mut self, path: &str) -> Res<&mut Covergroup> {
        let name = self.template.name.clone();
        self.instance_mut(path).ok_or_else(|| {
            CrgError::Refused(format!(
                "covergroup `{name}` has no instance `{path}` (refused by name; add_instance first)"
            ))
        })
    }

    /// Add a design instance with the template weight/goal.
    pub fn add_instance(&mut self, path: &str) -> Res<()> {
        self.add_instance_with(path, self.template.instance_weight(), self.template.goal())
    }

    /// Add a design instance with its own SV
    /// `option.weight` / `option.goal`.
    pub fn add_instance_with(&mut self, path: &str, weight: u64, goal: u64) -> Res<()> {
        if self.instances.len() >= PER_INSTANCE_CAP {
            return Err(CrgError::Refused(format!(
                "covergroup `{}` instance cap {PER_INSTANCE_CAP} exceeded (refused by name)",
                self.template.name
            )));
        }
        if self.instance(path).is_some() {
            return Err(CrgError::Refused(format!(
                "covergroup `{}` instance `{path}` declared more than once (refused by name; counts would alias)",
                self.template.name
            )));
        }
        let mut group = self.template.clone();
        group.instance_weight = weight;
        group.goal = goal;
        let group = group.instantiate(path)?;
        self.instances.push(group);
        Ok(())
    }

    /// Sample one cycle for one instance from its local
    /// leaf row.
    pub fn sample(&mut self, path: &str, row: &BTreeMap<String, u128>) -> Res<()> {
        self.instance_mut_named(path)?.sample(row)
    }
    pub fn sample_trace(&mut self, path: &str, rows: &[BTreeMap<String, u128>]) -> Res<()> {
        self.instance_mut_named(path)?.sample_trace(rows)
    }

    /// Sample one cycle for every instance from one
    /// hierarchy row whose leaves are prefixed by instance
    /// path (`top.u0.count`, `top.u1.count`, ...). Each
    /// instance sees only its own leaves, so temporal
    /// attempts never span instances. Instances sample in
    /// declaration order; an illegal hit names its
    /// instance and stops the cycle (earlier instances
    /// already counted it).
    pub fn sample_prefixed(&mut self, row: &BTreeMap<String, u128>) -> Res<()> {
        for group in &mut self.instances {
            let prefix = format!("{}.", group.instance().expect("instance"));
            let local: BTreeMap<String, u128> = row
                .iter()
                .filter_map(|(k, v)| k.strip_prefix(&prefix).map(|leaf| (leaf.to_string(), *v)))
                .collect();
            group.sample(&local)?;
        }
        Ok(())
    }
    pub fn sample_prefixed_trace(&mut self, rows: &[BTreeMap<String, u128>]) -> Res<()> {
        for row in rows {
            self.sample_prefixed(row)?;
        }
        Ok(())
    }

    pub fn begin_run(&mut self, path: &str) -> Res<()> {
        self.instance_mut_named(path)?.begin_run();
        Ok(())
    }
    pub fn begin_all_runs(&mut self) {
        for group in &mut self.instances {
            group.begin_run();
        }
    }
    pub fn set_enabled(&mut self, path: &str, enabled: bool) -> Res<()> {
        self.instance_mut_named(path)?.set_enabled(enabled);
        Ok(())
    }
    pub fn set_all_enabled(&mut self, enabled: bool) {
        for group in &mut self.instances {
            group.set_enabled(enabled);
        }
    }

    /// Census-validate every instance against a hierarchy
    /// transition system with instance-prefixed leaves.
    pub fn validate_prefixed(&self, ts: &TransitionSystem) -> Res<()> {
        for group in &self.instances {
            group.validate_prefixed(ts)?;
        }
        Ok(())
    }

    pub fn report(&self) -> PerInstanceCoverReport {
        let all: Vec<CoverReport> = self.instances.iter().map(|g| g.report()).collect();
        let merged = if self.merge_instances() {
            Some(if all.is_empty() {
                // No instances yet: the type report is the
                // template definition at zero counts.
                let mut zero = self.template.report();
                zero.per_instance = false;
                zero.merge_instances = true;
                zero
            } else {
                let mut merged =
                    merge_instance_reports(&all).expect("instances share one definition");
                merged.goal = self.template.goal();
                merged
            })
        } else {
            None
        };
        PerInstanceCoverReport::assemble(
            self.template.name.clone(),
            self.per_instance(),
            self.merge_instances(),
            self.template.goal(),
            if self.per_instance() {
                all.clone()
            } else {
                Vec::new()
            },
            merged,
            &all,
        )
    }

    pub fn export_json(&self) -> String {
        self.report().to_json()
    }
    pub fn export_json_to(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        std::fs::write(path, self.export_json())
    }
    pub fn export_ucis_xml(&self) -> String {
        self.report().to_ucis_xml()
    }
    pub fn export_ucis_xml_to(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        std::fs::write(path, self.export_ucis_xml())
    }
}

/// Whole per-instance covergroup report: per-instance
/// reports (empty when `per_instance=false`), the merged
/// type report (`None` when `merge_instances=false`), and
/// aggregate samples/illegal/enabled over every instance.
/// `hit`/`total` are the merged type bins when merging,
/// else the sum of instance bins (instance-bin goal).
#[derive(Clone, Debug)]
pub struct PerInstanceCoverReport {
    pub id: String,
    pub path: Vec<String>,
    pub name: String,
    pub per_instance: bool,
    pub merge_instances: bool,
    pub goal: u64,
    pub instances: Vec<CoverReport>,
    pub merged: Option<CoverReport>,
    pub samples: u64,
    pub illegal_hits: u64,
    pub enabled: bool,
    pub hit: usize,
    pub total: usize,
}

impl PerInstanceCoverReport {
    fn assemble(
        name: String,
        per_instance: bool,
        merge_instances: bool,
        goal: u64,
        instances: Vec<CoverReport>,
        merged: Option<CoverReport>,
        aggregate_source: &[CoverReport],
    ) -> PerInstanceCoverReport {
        let (samples, illegal_hits, enabled) = if aggregate_source.is_empty() {
            match &merged {
                Some(m) => (m.samples, m.illegal_hits, m.enabled),
                None => (0, 0, false),
            }
        } else {
            (
                aggregate_source.iter().map(|r| r.samples).sum(),
                aggregate_source.iter().map(|r| r.illegal_hits).sum(),
                aggregate_source.iter().any(|r| r.enabled),
            )
        };
        let (hit, total) = match &merged {
            Some(m) => (m.hit, m.total),
            None => (
                instances.iter().map(|r| r.hit).sum(),
                instances.iter().map(|r| r.total).sum(),
            ),
        };
        PerInstanceCoverReport {
            id: stable_id(&[&name]),
            path: vec![name.clone()],
            name,
            per_instance,
            merge_instances,
            goal,
            instances,
            merged,
            samples,
            illegal_hits,
            enabled,
            hit,
            total,
        }
    }

    /// Type coverage percent (SV `get_coverage` shape):
    /// merged weighted percent when merging instances,
    /// else the instance-weighted average of instance
    /// weighted percents.
    pub fn pct(&self) -> f64 {
        if let Some(merged) = &self.merged {
            return merged.weighted_pct;
        }
        let weight: u64 = self.instances.iter().map(|r| r.instance_weight).sum();
        if weight == 0 {
            return 100.0;
        }
        self.instances
            .iter()
            .map(|r| r.instance_weight as f64 * r.weighted_pct)
            .sum::<f64>()
            / weight as f64
    }
    pub fn get_coverage(&self) -> f64 {
        self.pct()
    }
    /// Instance coverage percent (SV `get_inst_coverage`
    /// shape): the named instance's weighted percent when
    /// `per_instance`, else the merged type percent (no
    /// instance data is kept separately). `None` for an
    /// unknown instance when `per_instance`.
    pub fn get_inst_coverage(&self, instance: &str) -> Option<f64> {
        if self.per_instance {
            self.instances
                .iter()
                .find(|r| r.instance.as_deref() == Some(instance))
                .map(|r| r.weighted_pct)
        } else {
            self.merged.as_ref().map(|m| m.weighted_pct)
        }
    }
    pub fn instance_report(&self, instance: &str) -> Option<&CoverReport> {
        self.instances
            .iter()
            .find(|r| r.instance.as_deref() == Some(instance))
    }

    pub fn render(&self) -> String {
        let mut s = format!(
            "per-instance coverage {}: {:.1}% type (goal {}, per_instance={}, merge_instances={}) over {} instance-samples, {} illegal hits\n",
            self.name,
            self.pct(),
            self.goal,
            self.per_instance,
            self.merge_instances,
            self.samples,
            self.illegal_hits
        );
        for report in &self.instances {
            s.push_str(&format!(
                "  instance {}: {}/{} bins ({:.1}% weighted, goal {})\n",
                report.instance.as_deref().unwrap_or("?"),
                report.hit,
                report.total,
                report.weighted_pct,
                report.goal
            ));
        }
        if let Some(merged) = &self.merged {
            s.push_str(&format!(
                "  merged type: {}/{} bins ({:.1}% weighted)\n",
                merged.hit, merged.total, merged.weighted_pct
            ));
        }
        if !self.enabled {
            s.push_str("  (collection disabled)\n");
        }
        s
    }

    /// Machine-readable export, schema
    /// `ratchet.coverage-instances/1`: type name/options/
    /// goal, aggregates, per-instance `ratchet.coverage/1`
    /// reports, and the merged type report or null.
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\"schema\":\"ratchet.coverage-instances/1\",\"id\":");
        json_escape(&self.id, &mut out);
        out.push_str(",\"path\":");
        json_str_list(&self.path, &mut out);
        out.push_str(",\"name\":");
        json_escape(&self.name, &mut out);
        out.push_str(&format!(
            ",\"per_instance\":{},\"merge_instances\":{},\"goal\":{},\"enabled\":{},\"samples\":{},\"illegal_hits\":{},\"hit\":{},\"total\":{},\"pct\":{:.4},\"instances\":[",
            self.per_instance,
            self.merge_instances,
            self.goal,
            self.enabled,
            self.samples,
            self.illegal_hits,
            self.hit,
            self.total,
            self.pct()
        ));
        for (i, report) in self.instances.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&report.to_json());
        }
        out.push_str("],\"merged\":");
        match &self.merged {
            Some(merged) => out.push_str(&merged.to_json()),
            None => out.push_str("null"),
        }
        out.push('}');
        out
    }

    /// UCIS 1.0 XML: one `instanceCoverages` per design
    /// instance (each holding its `cgInstance` with
    /// `per_instance="true"` and its weight/goal/merge
    /// option; consumers merge instances into type data
    /// when `merge_instances="true"`), or the single merged
    /// type element when `per_instance=false`. Validates
    /// against the vendored schema (debug-asserted).
    pub fn to_ucis_xml(&self) -> String {
        let written = crate::ucis::ucis_now();
        let mut out = crate::ucis::ucis_prolog(&[(1, "ratchet-formal")], &written);
        if self.per_instance && !self.instances.is_empty() {
            for (key, report) in self.instances.iter().enumerate() {
                report.write_instance_coverages(&mut out, key);
            }
        } else if let Some(merged) = &self.merged {
            merged.write_instance_coverages(&mut out, 0);
        } else {
            // No instances and no merged report: one empty
            // type element (schema-valid, no cgInstance).
            let empty = CoverReport {
                name: self.name.clone(),
                id: self.id.clone(),
                path: self.path.clone(),
                per_instance: self.per_instance,
                merge_instances: self.merge_instances,
                goal: self.goal,
                ..Default::default()
            };
            empty.write_instance_coverages(&mut out, 0);
        }
        out.push_str("</UCIS>\n");
        debug_assert!(
            crate::ucis::validate_ucis_xml(&out).is_ok(),
            "per-instance UCIS export must validate against the vendored schema: {:?}",
            crate::ucis::validate_ucis_xml(&out)
        );
        out
    }
}

// ---------- merge / consolidate run JSON ----------

/// Minimal JSON value for reading back `ratchet.coverage/1`
/// exports (hand-rolled, no new dependency). Only the
/// shapes the exporter emits need to round-trip; anything
/// else is a named refusal, never a silent partial merge.
#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn err(&self, what: &str) -> CrgError {
        CrgError::Refused(format!(
            "coverage JSON merge refused: {what} at byte {}",
            self.pos
        ))
    }
    fn ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> Res<u8> {
        self.ws();
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| self.err("unexpected end of input"))
    }
    fn expect(&mut self, b: u8) -> Res<()> {
        if self.peek()? == b {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.err(&format!("expected `{}`", b as char)))
        }
    }
    fn literal(&mut self, lit: &str, value: Json) -> Res<Json> {
        if self.bytes[self.pos..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(value)
        } else {
            Err(self.err("bad literal"))
        }
    }
    fn string(&mut self) -> Res<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let b = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| self.err("unterminated string"))?;
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| self.err("unterminated escape"))?;
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| self.err("short \\u escape"))?;
                            let text =
                                std::str::from_utf8(hex).map_err(|_| self.err("bad \\u escape"))?;
                            let mut code = u32::from_str_radix(text, 16)
                                .map_err(|_| self.err("bad \\u escape"))?;
                            self.pos += 4;
                            // Surrogate pair.
                            if (0xd800..0xdc00).contains(&code)
                                && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u".as_slice())
                            {
                                let hex2 = self
                                    .bytes
                                    .get(self.pos + 2..self.pos + 6)
                                    .ok_or_else(|| self.err("short surrogate"))?;
                                let lo = u32::from_str_radix(
                                    std::str::from_utf8(hex2)
                                        .map_err(|_| self.err("bad surrogate"))?,
                                    16,
                                )
                                .map_err(|_| self.err("bad surrogate"))?;
                                if (0xdc00..0xe000).contains(&lo) {
                                    code = 0x10000 + ((code - 0xd800) << 10) + (lo - 0xdc00);
                                    self.pos += 6;
                                }
                            }
                            out.push(
                                char::from_u32(code)
                                    .ok_or_else(|| self.err("bad \\u codepoint"))?,
                            );
                        }
                        _ => return Err(self.err("bad escape")),
                    }
                }
                _ => {
                    // Reassemble one UTF-8 char.
                    let start = self.pos - 1;
                    let mut end = self.pos;
                    while end < self.bytes.len() && (self.bytes[end] & 0xc0) == 0x80 {
                        end += 1;
                    }
                    let text = std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| self.err("invalid UTF-8 in string"))?;
                    out.push_str(text);
                    self.pos = end;
                }
            }
        }
    }
    fn number(&mut self) -> Res<Json> {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
            )
        {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| self.err("bad number"))?;
        text.parse::<f64>()
            .map(Json::Num)
            .map_err(|_| self.err("bad number"))
    }
    fn value(&mut self) -> Res<Json> {
        match self.peek()? {
            b'{' => {
                self.pos += 1;
                let mut obj = Vec::new();
                if self.peek()? == b'}' {
                    self.pos += 1;
                    return Ok(Json::Obj(obj));
                }
                loop {
                    let key = self.string()?;
                    self.expect(b':')?;
                    let val = self.value()?;
                    obj.push((key, val));
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Ok(Json::Obj(obj));
                        }
                        _ => return Err(self.err("expected `,` or `}`")),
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
                        _ => return Err(self.err("expected `,` or `]`")),
                    }
                }
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            _ => self.number(),
        }
    }
}

fn parse_json(text: &str) -> Res<Json> {
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let value = parser.value()?;
    parser.ws();
    if parser.pos != parser.bytes.len() {
        return Err(parser.err("trailing data after JSON value"));
    }
    Ok(value)
}

fn merge_refused(what: String) -> CrgError {
    CrgError::Refused(format!("coverage JSON merge refused: {what}"))
}

fn jfield<'a>(obj: &'a Json, key: &str) -> Res<&'a Json> {
    match obj {
        Json::Obj(fields) => fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .ok_or_else(|| merge_refused(format!("missing field `{key}`"))),
        _ => Err(merge_refused(format!("expected object for `{key}`"))),
    }
}

fn jstr(obj: &Json, key: &str) -> Res<String> {
    match jfield(obj, key)? {
        Json::Str(s) => Ok(s.clone()),
        _ => Err(merge_refused(format!("field `{key}` is not a string"))),
    }
}

fn jbool(obj: &Json, key: &str) -> Res<bool> {
    match jfield(obj, key)? {
        Json::Bool(b) => Ok(*b),
        _ => Err(merge_refused(format!("field `{key}` is not a bool"))),
    }
}

fn ju64(obj: &Json, key: &str) -> Res<u64> {
    match jfield(obj, key)? {
        Json::Num(n) if *n >= 0.0 && n.fract() == 0.0 && *n <= u64::MAX as f64 => Ok(*n as u64),
        _ => Err(merge_refused(format!(
            "field `{key}` is not a non-negative integer"
        ))),
    }
}

fn jarr<'a>(obj: &'a Json, key: &str) -> Res<&'a [Json]> {
    match jfield(obj, key)? {
        Json::Arr(items) => Ok(items),
        _ => Err(merge_refused(format!("field `{key}` is not an array"))),
    }
}

fn jstr_list(obj: &Json, key: &str) -> Res<Vec<String>> {
    jarr(obj, key)?
        .iter()
        .map(|item| match item {
            Json::Str(s) => Ok(s.clone()),
            _ => Err(merge_refused(format!("field `{key}` holds a non-string"))),
        })
        .collect()
}

fn jbin(obj: &Json) -> Res<BinCount> {
    let lo: u128 = jstr(obj, "lo")?
        .parse()
        .map_err(|_| merge_refused("bin `lo` is not a decimal u128".into()))?;
    let hi: u128 = jstr(obj, "hi")?
        .parse()
        .map_err(|_| merge_refused("bin `hi` is not a decimal u128".into()))?;
    Ok(BinCount {
        id: jstr(obj, "id")?,
        path: jstr_list(obj, "path")?,
        name: jstr(obj, "name")?,
        lo,
        hi,
        count: ju64(obj, "count")?,
    })
}

fn jbins(obj: &Json, key: &str) -> Res<Vec<BinCount>> {
    jarr(obj, key)?.iter().map(jbin).collect()
}

fn report_from_json(text: &str) -> Res<CoverReport> {
    let root = parse_json(text)?;
    report_from_json_obj(&root)
}

fn report_from_json_obj(root: &Json) -> Res<CoverReport> {
    let schema = jstr(root, "schema")?;
    if schema != "ratchet.coverage/1" {
        return Err(merge_refused(format!(
            "schema `{schema}` is not `ratchet.coverage/1`"
        )));
    }
    let has_field0 = |obj: &Json, key: &str| match obj {
        Json::Obj(fields) => fields.iter().any(|(k, _)| k == key),
        _ => false,
    };
    // Instance identity/options are additive: older
    // exports omit them and parse as a default type report.
    let instance = if has_field0(root, "instance") {
        match jfield(root, "instance")? {
            Json::Null => None,
            Json::Str(v) if !v.is_empty() => Some(v.clone()),
            _ => {
                return Err(merge_refused(
                    "field `instance` is not a non-empty string or null".into(),
                ))
            }
        }
    } else {
        None
    };
    let per_instance = if has_field0(root, "per_instance") {
        jbool(root, "per_instance")?
    } else {
        instance.is_some()
    };
    let merge_instances = if has_field0(root, "merge_instances") {
        jbool(root, "merge_instances")?
    } else {
        true
    };
    let instance_weight = if has_field0(root, "instance_weight") {
        ju64(root, "instance_weight")?
    } else {
        1
    };
    let goal = if has_field0(root, "goal") {
        ju64(root, "goal")?
    } else {
        100
    };
    if instance_weight == 0 || goal == 0 || goal > 100 {
        return Err(merge_refused(format!(
            "instance_weight {instance_weight} / goal {goal} outside weight > 0, goal 1..=100"
        )));
    }
    if instance.is_some() && !per_instance {
        return Err(merge_refused(
            "instance report with per_instance=false (instance data would alias type data)".into(),
        ));
    }
    let mut report = CoverReport {
        id: jstr(root, "id")?,
        path: jstr_list(root, "path")?,
        name: jstr(root, "name")?,
        instance,
        per_instance,
        merge_instances,
        instance_weight,
        goal,
        enabled: jbool(root, "enabled")?,
        samples: ju64(root, "samples")?,
        illegal_hits: ju64(root, "illegal_hits")?,
        ..Default::default()
    };
    for p in jarr(root, "coverpoints")? {
        report.point_details.push(CoverpointReport {
            id: jstr(p, "id")?,
            path: jstr_list(p, "path")?,
            name: jstr(p, "name")?,
            leaf: jstr(p, "leaf")?,
            weight: ju64(p, "weight")?,
            hit: ju64(p, "hit")? as usize,
            total: ju64(p, "total")? as usize,
            bins: jbins(p, "bins")?,
            ignore_bins: jbins(p, "ignore_bins")?,
            illegal_bins: jbins(p, "illegal_bins")?,
        });
    }
    for c in jarr(root, "crosses")? {
        let mut combos = Vec::new();
        for combo in jarr(c, "combos")? {
            combos.push(CrossComboCount {
                id: jstr(combo, "id")?,
                path: jstr_list(combo, "path")?,
                bins: jstr_list(combo, "bins")?,
                count: ju64(combo, "count")?,
            });
        }
        let combo_lists = |key: &str| -> Res<Vec<Vec<String>>> {
            jarr(c, key)?
                .iter()
                .map(|item| match item {
                    Json::Arr(names) => names
                        .iter()
                        .map(|n| match n {
                            Json::Str(s) => Ok(s.clone()),
                            _ => Err(merge_refused(format!("`{key}` holds a non-string"))),
                        })
                        .collect(),
                    _ => Err(merge_refused(format!("`{key}` holds a non-array"))),
                })
                .collect()
        };
        report.cross_details.push(CrossReport {
            id: jstr(c, "id")?,
            path: jstr_list(c, "path")?,
            name: jstr(c, "name")?,
            points: jstr_list(c, "points")?,
            weight: ju64(c, "weight")?,
            hit: ju64(c, "hit")? as usize,
            total: ju64(c, "total")? as usize,
            combos,
            ignore_combos: combo_lists("ignore_combos")?,
            illegal_combos: combo_lists("illegal_combos")?,
        });
    }
    // Temporal sections are additive in schema /1:
    // exports from before temporal covergroups omit them
    // and parse as empty (merging such a run with a
    // temporal run then refuses on definition mismatch).
    let jseq_bins = |obj: &Json, key: &str| -> Res<Vec<SequenceBinCount>> {
        jarr(obj, key)?
            .iter()
            .map(|b| {
                Ok(SequenceBinCount {
                    id: jstr(b, "id")?,
                    path: jstr_list(b, "path")?,
                    name: jstr(b, "name")?,
                    description: jstr(b, "description")?,
                    window: ju64(b, "window")? as u32,
                    count: ju64(b, "count")?,
                })
            })
            .collect()
    };
    let has_field = |obj: &Json, key: &str| match obj {
        Json::Obj(fields) => fields.iter().any(|(k, _)| k == key),
        _ => false,
    };
    if has_field(root, "temporal_coverpoints") {
        for p in jarr(root, "temporal_coverpoints")? {
            report
                .temporal_point_details
                .push(TemporalCoverpointReport {
                    id: jstr(p, "id")?,
                    path: jstr_list(p, "path")?,
                    name: jstr(p, "name")?,
                    weight: ju64(p, "weight")?,
                    hit: ju64(p, "hit")? as usize,
                    total: ju64(p, "total")? as usize,
                    bins: jseq_bins(p, "bins")?,
                    ignore_bins: jseq_bins(p, "ignore_bins")?,
                    illegal_bins: jseq_bins(p, "illegal_bins")?,
                });
        }
    }
    if has_field(root, "temporal_crosses") {
        for c in jarr(root, "temporal_crosses")? {
            let mut combos = Vec::new();
            for combo in jarr(c, "combos")? {
                combos.push(CrossComboCount {
                    id: jstr(combo, "id")?,
                    path: jstr_list(combo, "path")?,
                    bins: jstr_list(combo, "bins")?,
                    count: ju64(combo, "count")?,
                });
            }
            let combo_lists = |key: &str| -> Res<Vec<Vec<String>>> {
                jarr(c, key)?
                    .iter()
                    .map(|item| match item {
                        Json::Arr(names) => names
                            .iter()
                            .map(|n| match n {
                                Json::Str(s) => Ok(s.clone()),
                                _ => Err(merge_refused(format!("`{key}` holds a non-string"))),
                            })
                            .collect(),
                        _ => Err(merge_refused(format!("`{key}` holds a non-array"))),
                    })
                    .collect()
            };
            report.temporal_cross_details.push(TemporalCrossReport {
                id: jstr(c, "id")?,
                path: jstr_list(c, "path")?,
                name: jstr(c, "name")?,
                temporal_point: jstr(c, "temporal_point")?,
                point: jstr(c, "point")?,
                weight: ju64(c, "weight")?,
                hit: ju64(c, "hit")? as usize,
                total: ju64(c, "total")? as usize,
                combos,
                ignore_combos: combo_lists("ignore_combos")?,
                illegal_combos: combo_lists("illegal_combos")?,
            });
        }
    }
    recompute_totals(&mut report);
    Ok(report)
}

/// Recompute hit/total/weighted fields from per-bin counts
/// (single source of truth after a merge).
fn recompute_totals(report: &mut CoverReport) {
    report.points.clear();
    report.crosses.clear();
    report.temporal_points.clear();
    report.temporal_crosses.clear();
    report.hit = 0;
    report.total = 0;
    let mut weighted_sum = 0.0;
    let mut weight_total = 0.0;
    for p in &mut report.point_details {
        p.hit = p.bins.iter().filter(|b| b.count > 0).count();
        p.total = p.bins.len();
        report.points.push((p.name.clone(), p.hit, p.total));
        report.hit += p.hit;
        report.total += p.total;
        if p.total > 0 {
            weighted_sum += p.weight as f64 * p.hit as f64 / p.total as f64;
            weight_total += p.weight as f64;
        }
    }
    for c in &mut report.cross_details {
        c.hit = c.combos.iter().filter(|b| b.count > 0).count();
        c.total = c.combos.len();
        report.crosses.push((c.name.clone(), c.hit, c.total));
        report.hit += c.hit;
        report.total += c.total;
        if c.total > 0 {
            weighted_sum += c.weight as f64 * c.hit as f64 / c.total as f64;
            weight_total += c.weight as f64;
        }
    }
    for p in &mut report.temporal_point_details {
        p.hit = p.bins.iter().filter(|b| b.count > 0).count();
        p.total = p.bins.len();
        report
            .temporal_points
            .push((p.name.clone(), p.hit, p.total));
        report.hit += p.hit;
        report.total += p.total;
        if p.total > 0 {
            weighted_sum += p.weight as f64 * p.hit as f64 / p.total as f64;
            weight_total += p.weight as f64;
        }
    }
    for c in &mut report.temporal_cross_details {
        c.hit = c.combos.iter().filter(|b| b.count > 0).count();
        c.total = c.combos.len();
        report
            .temporal_crosses
            .push((c.name.clone(), c.hit, c.total));
        report.hit += c.hit;
        report.total += c.total;
        if c.total > 0 {
            weighted_sum += c.weight as f64 * c.hit as f64 / c.total as f64;
            weight_total += c.weight as f64;
        }
    }
    report.weighted_pct = if weight_total > 0.0 {
        weighted_sum / weight_total * 100.0
    } else {
        100.0
    };
}

fn same_seq_bin_definition(a: &[SequenceBinCount], b: &[SequenceBinCount]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.id == y.id
                && x.path == y.path
                && x.name == y.name
                && x.description == y.description
                && x.window == y.window
        })
}

fn same_bin_definition(a: &[BinCount], b: &[BinCount]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.id == y.id && x.path == y.path && x.name == y.name && x.lo == y.lo && x.hi == y.hi
        })
}

/// Consolidate coverage reports from multiple runs of the
/// same covergroup definition: samples/illegal_hits and
/// every per-bin/per-combination count sum, hit/total and
/// percents recompute from counts, `enabled` is true when
/// any input run had collection on. Definition mismatch
/// (group id, leaf, weight, bin/combo sets or bounds) is a
/// named refusal — never a silent partial merge.
pub fn merge_reports(reports: &[CoverReport]) -> Res<CoverReport> {
    let Some(first) = reports.first() else {
        return Err(merge_refused("no input reports".into()));
    };
    let mut merged = first.clone();
    for other in &reports[1..] {
        if other.id != merged.id || other.path != merged.path {
            return Err(merge_refused(format!(
                "covergroup id `{}` does not match `{}`",
                other.id, merged.id
            )));
        }
        if other.instance != merged.instance
            || other.per_instance != merged.per_instance
            || other.merge_instances != merged.merge_instances
            || other.instance_weight != merged.instance_weight
            || other.goal != merged.goal
        {
            return Err(merge_refused(format!(
                "covergroup `{}` instance/options differ between runs (instance {:?} vs {:?}, per_instance {}/{}, merge_instances {}/{}, weight {}/{}, goal {}/{})",
                merged.id,
                other.instance,
                merged.instance,
                other.per_instance,
                merged.per_instance,
                other.merge_instances,
                merged.merge_instances,
                other.instance_weight,
                merged.instance_weight,
                other.goal,
                merged.goal
            )));
        }
        merged.samples += other.samples;
        merged.illegal_hits += other.illegal_hits;
        merged.enabled |= other.enabled;
        if other.point_details.len() != merged.point_details.len()
            || other.cross_details.len() != merged.cross_details.len()
            || other.temporal_point_details.len() != merged.temporal_point_details.len()
            || other.temporal_cross_details.len() != merged.temporal_cross_details.len()
        {
            return Err(merge_refused(
                "coverpoint/cross count differs between runs".into(),
            ));
        }
        for (dst, src) in merged
            .point_details
            .iter_mut()
            .zip(other.point_details.iter())
        {
            if dst.id != src.id
                || dst.leaf != src.leaf
                || dst.weight != src.weight
                || !same_bin_definition(&dst.bins, &src.bins)
                || !same_bin_definition(&dst.ignore_bins, &src.ignore_bins)
                || !same_bin_definition(&dst.illegal_bins, &src.illegal_bins)
            {
                return Err(merge_refused(format!(
                    "coverpoint `{}` definition differs between runs",
                    dst.id
                )));
            }
            for (d, s) in dst.bins.iter_mut().zip(src.bins.iter()) {
                d.count += s.count;
            }
        }
        for (dst, src) in merged
            .cross_details
            .iter_mut()
            .zip(other.cross_details.iter())
        {
            if dst.id != src.id
                || dst.points != src.points
                || dst.weight != src.weight
                || dst.ignore_combos != src.ignore_combos
                || dst.illegal_combos != src.illegal_combos
                || dst.combos.len() != src.combos.len()
                || dst
                    .combos
                    .iter()
                    .zip(src.combos.iter())
                    .any(|(d, s)| d.id != s.id || d.path != s.path || d.bins != s.bins)
            {
                return Err(merge_refused(format!(
                    "cross `{}` definition differs between runs",
                    dst.id
                )));
            }
            for (d, s) in dst.combos.iter_mut().zip(src.combos.iter()) {
                d.count += s.count;
            }
        }
        for (dst, src) in merged
            .temporal_point_details
            .iter_mut()
            .zip(other.temporal_point_details.iter())
        {
            if dst.id != src.id
                || dst.weight != src.weight
                || !same_seq_bin_definition(&dst.bins, &src.bins)
                || !same_seq_bin_definition(&dst.ignore_bins, &src.ignore_bins)
                || !same_seq_bin_definition(&dst.illegal_bins, &src.illegal_bins)
            {
                return Err(merge_refused(format!(
                    "temporal coverpoint `{}` definition differs between runs",
                    dst.id
                )));
            }
            for (d, s) in dst.bins.iter_mut().zip(src.bins.iter()) {
                d.count += s.count;
            }
        }
        for (dst, src) in merged
            .temporal_cross_details
            .iter_mut()
            .zip(other.temporal_cross_details.iter())
        {
            if dst.id != src.id
                || dst.temporal_point != src.temporal_point
                || dst.point != src.point
                || dst.weight != src.weight
                || dst.ignore_combos != src.ignore_combos
                || dst.illegal_combos != src.illegal_combos
                || dst.combos.len() != src.combos.len()
                || dst
                    .combos
                    .iter()
                    .zip(src.combos.iter())
                    .any(|(d, s)| d.id != s.id || d.path != s.path || d.bins != s.bins)
            {
                return Err(merge_refused(format!(
                    "temporal cross `{}` definition differs between runs",
                    dst.id
                )));
            }
            for (d, s) in dst.combos.iter_mut().zip(src.combos.iter()) {
                d.count += s.count;
            }
        }
    }
    recompute_totals(&mut merged);
    Ok(merged)
}

/// Consolidate multiple run exports (`ratchet.coverage/1`
/// JSON texts) into one full test-run coverage JSON.
/// Order-independent for counts; see `merge_reports` for
/// the refusal rules.
pub fn merge_coverage_json(inputs: &[&str]) -> Res<String> {
    if inputs.is_empty() {
        return Err(merge_refused("no input JSON documents".into()));
    }
    let reports: Vec<CoverReport> = inputs
        .iter()
        .map(|text| report_from_json(text))
        .collect::<Res<Vec<_>>>()?;
    Ok(merge_reports(&reports)?.to_json())
}

/// Consolidate multiple run exports (`ratchet.coverage/1`
/// JSON texts) into one full test-run coverage report,
/// exported as UCIS 1.0 XML (`CoverReport::to_ucis_xml`).
/// Same refusal rules as `merge_coverage_json`.
pub fn merge_coverage_ucis_xml(inputs: &[&str]) -> Res<String> {
    if inputs.is_empty() {
        return Err(merge_refused("no input JSON documents".into()));
    }
    let reports: Vec<CoverReport> = inputs
        .iter()
        .map(|text| report_from_json(text))
        .collect::<Res<Vec<_>>>()?;
    Ok(merge_reports(&reports)?.to_ucis_xml())
}

/// Strip instance identity from a report, yielding the
/// type-shaped report (paths/ids lose the instance
/// component) whose counts merge across instances.
fn type_shaped(report: &CoverReport) -> CoverReport {
    let mut out = report.clone();
    if report.instance.is_none() {
        return out;
    }
    fn strip(path: &mut Vec<String>) -> String {
        if path.len() > 1 {
            path.remove(0);
        }
        id_of(path)
    }
    out.id = strip(&mut out.path);
    for point in &mut out.point_details {
        point.id = strip(&mut point.path);
        for bin in point
            .bins
            .iter_mut()
            .chain(point.ignore_bins.iter_mut())
            .chain(point.illegal_bins.iter_mut())
        {
            bin.id = strip(&mut bin.path);
        }
    }
    for cross in &mut out.cross_details {
        cross.id = strip(&mut cross.path);
        for combo in &mut cross.combos {
            combo.id = strip(&mut combo.path);
        }
    }
    for point in &mut out.temporal_point_details {
        point.id = strip(&mut point.path);
        for bin in point
            .bins
            .iter_mut()
            .chain(point.ignore_bins.iter_mut())
            .chain(point.illegal_bins.iter_mut())
        {
            bin.id = strip(&mut bin.path);
        }
    }
    for cross in &mut out.temporal_cross_details {
        cross.id = strip(&mut cross.path);
        for combo in &mut cross.combos {
            combo.id = strip(&mut combo.path);
        }
    }
    out.instance = None;
    out.per_instance = false;
    out.merge_instances = true;
    out.instance_weight = 1;
    // Instance goals differ per instance; the type goal
    // is set by the collection layer over the merge.
    out.goal = 100;
    out
}

/// Merge instance reports of one covergroup definition
/// into the type report: counts/samples/illegal hits sum
/// across instances, hit/total/percents recompute.
/// Refuses by name: no reports, a type report in the set,
/// the same instance twice (that is run consolidation —
/// `merge_reports`), differing covergroup name/goal/
/// merge option, or any definition mismatch.
pub fn merge_instance_reports(reports: &[CoverReport]) -> Res<CoverReport> {
    let Some(first) = reports.first() else {
        return Err(merge_refused("no instance reports".into()));
    };
    let mut seen = BTreeSet::new();
    for report in reports {
        let Some(instance) = &report.instance else {
            return Err(merge_refused(format!(
                "covergroup `{}` report has no instance (type data cannot merge as an instance)",
                report.id
            )));
        };
        if !seen.insert(instance.clone()) {
            return Err(merge_refused(format!(
                "covergroup `{}` instance `{instance}` appears more than once (run consolidation is merge_reports, instance merge is merge_instance_reports)",
                report.name
            )));
        }
        // Instance goals may differ (each instance has its
        // own option.goal); the merged type goal is the
        // template goal, set by the collection/report
        // layer over this merge.
        if report.name != first.name
            || report.merge_instances != first.merge_instances
        {
            return Err(merge_refused(format!(
                "covergroup instance `{instance}` name/merge_instances differs from instance `{}`",
                first.instance.as_deref().unwrap_or("?")
            )));
        }
    }
    let shaped: Vec<CoverReport> = reports.iter().map(type_shaped).collect();
    merge_reports(&shaped)
}

fn per_instance_report_from_json(text: &str) -> Res<PerInstanceCoverReport> {
    let root = parse_json(text)?;
    let schema = jstr(&root, "schema")?;
    if schema != "ratchet.coverage-instances/1" {
        return Err(merge_refused(format!(
            "schema `{schema}` is not `ratchet.coverage-instances/1`"
        )));
    }
    let name = jstr(&root, "name")?;
    let per_instance = jbool(&root, "per_instance")?;
    let merge_instances = jbool(&root, "merge_instances")?;
    let goal = ju64(&root, "goal")?;
    if goal == 0 || goal > 100 {
        return Err(merge_refused(format!("goal {goal} outside 1..=100")));
    }
    if !per_instance && !merge_instances {
        return Err(merge_refused(
            "per_instance=false and merge_instances=false (no coverage data)".into(),
        ));
    }
    let mut instances = Vec::new();
    for item in jarr(&root, "instances")? {
        instances.push(report_from_json_obj(item)?);
    }
    if !per_instance && !instances.is_empty() {
        return Err(merge_refused(
            "per_instance=false export carries instance reports".into(),
        ));
    }
    let merged = match jfield(&root, "merged")? {
        Json::Null => None,
        other => Some(report_from_json_obj(other)?),
    };
    if merge_instances != merged.is_some() {
        return Err(merge_refused(format!(
            "merge_instances={merge_instances} but merged report is {}",
            if merged.is_some() { "present" } else { "null" }
        )));
    }
    // Consistency: one definition, distinct instances,
    // merged counts exactly the instance merge when both
    // sides are present (a tampered merged section must
    // not silently replace instance data).
    let mut seen = BTreeSet::new();
    for report in &instances {
        let Some(instance) = &report.instance else {
            return Err(merge_refused(format!(
                "instances entry `{}` has no instance",
                report.id
            )));
        };
        if report.name != name {
            return Err(merge_refused(format!(
                "instance `{instance}` name differs from the type report"
            )));
        }
        if !seen.insert(instance.clone()) {
            return Err(merge_refused(format!(
                "instance `{instance}` appears more than once"
            )));
        }
    }
    if let Some(merged) = &merged {
        if merged.instance.is_some() || merged.name != name || merged.goal != goal {
            return Err(merge_refused(
                "merged report is not the type report of this covergroup".into(),
            ));
        }
        if per_instance && !instances.is_empty() {
            let expect = merge_instance_reports(&instances)?;
            if expect.samples != merged.samples
                || expect.illegal_hits != merged.illegal_hits
                || expect.hit != merged.hit
                || expect.total != merged.total
                || expect
                    .point_details
                    .iter()
                    .zip(merged.point_details.iter())
                    .any(|(a, b)| {
                        a.bins
                            .iter()
                            .zip(b.bins.iter())
                            .any(|(x, y)| x.count != y.count)
                    })
                || expect
                    .cross_details
                    .iter()
                    .zip(merged.cross_details.iter())
                    .any(|(a, b)| {
                        a.combos
                            .iter()
                            .zip(b.combos.iter())
                            .any(|(x, y)| x.count != y.count)
                    })
                || expect
                    .temporal_point_details
                    .iter()
                    .zip(merged.temporal_point_details.iter())
                    .any(|(a, b)| {
                        a.bins
                            .iter()
                            .zip(b.bins.iter())
                            .any(|(x, y)| x.count != y.count)
                    })
                || expect
                    .temporal_cross_details
                    .iter()
                    .zip(merged.temporal_cross_details.iter())
                    .any(|(a, b)| {
                        a.combos
                            .iter()
                            .zip(b.combos.iter())
                            .any(|(x, y)| x.count != y.count)
                    })
            {
                return Err(merge_refused(
                    "merged report counts do not equal the merge of the instance reports".into(),
                ));
            }
        }
    }
    let aggregate: Vec<CoverReport> = if instances.is_empty() {
        Vec::new()
    } else {
        instances.clone()
    };
    Ok(PerInstanceCoverReport::assemble(
        name,
        per_instance,
        merge_instances,
        goal,
        instances,
        merged,
        &aggregate,
    ))
}

/// Consolidate per-instance reports from multiple runs:
/// instances union by path (an instance present in
/// several runs consolidates by `merge_reports`; a new
/// instance joins), the merged type report recomputes
/// from the union when merging. Name/options/goal or
/// definition mismatch refuses by name.
pub fn merge_per_instance_reports(
    reports: &[PerInstanceCoverReport],
) -> Res<PerInstanceCoverReport> {
    let Some(first) = reports.first() else {
        return Err(merge_refused("no input per-instance reports".into()));
    };
    for other in &reports[1..] {
        if other.name != first.name
            || other.per_instance != first.per_instance
            || other.merge_instances != first.merge_instances
            || other.goal != first.goal
        {
            return Err(merge_refused(format!(
                "per-instance covergroup `{}` name/options/goal differs between runs",
                first.name
            )));
        }
    }
    if first.per_instance {
        let mut order: Vec<String> = Vec::new();
        let mut by_instance: BTreeMap<String, Vec<CoverReport>> = BTreeMap::new();
        for report in reports {
            for instance in &report.instances {
                let path = instance.instance.clone().expect("instance report");
                if !by_instance.contains_key(&path) {
                    order.push(path.clone());
                }
                by_instance.entry(path).or_default().push(instance.clone());
            }
        }
        let mut instances = Vec::new();
        for path in &order {
            instances.push(merge_reports(&by_instance[path])?);
        }
        let merged = if first.merge_instances {
            Some(if instances.is_empty() {
                let merged: Vec<CoverReport> =
                    reports.iter().filter_map(|r| r.merged.clone()).collect();
                merge_reports(&merged)?
            } else {
                let mut merged = merge_instance_reports(&instances)?;
                merged.goal = first.goal;
                merged
            })
        } else {
            None
        };
        Ok(PerInstanceCoverReport::assemble(
            first.name.clone(),
            true,
            first.merge_instances,
            first.goal,
            instances.clone(),
            merged,
            &instances,
        ))
    } else {
        let merged: Vec<CoverReport> = reports.iter().filter_map(|r| r.merged.clone()).collect();
        if merged.len() != reports.len() {
            return Err(merge_refused(
                "per_instance=false run without a merged type report".into(),
            ));
        }
        Ok(PerInstanceCoverReport::assemble(
            first.name.clone(),
            false,
            first.merge_instances,
            first.goal,
            Vec::new(),
            Some(merge_reports(&merged)?),
            &[],
        ))
    }
}

/// Consolidate `ratchet.coverage-instances/1` run exports
/// into one per-instance JSON (see
/// `merge_per_instance_reports` for the refusal rules).
pub fn merge_per_instance_coverage_json(inputs: &[&str]) -> Res<String> {
    if inputs.is_empty() {
        return Err(merge_refused("no input JSON documents".into()));
    }
    let reports: Vec<PerInstanceCoverReport> = inputs
        .iter()
        .map(|text| per_instance_report_from_json(text))
        .collect::<Res<Vec<_>>>()?;
    Ok(merge_per_instance_reports(&reports)?.to_json())
}

/// Consolidate `ratchet.coverage-instances/1` run exports
/// into one per-instance UCIS 1.0 XML document.
pub fn merge_per_instance_coverage_ucis_xml(inputs: &[&str]) -> Res<String> {
    if inputs.is_empty() {
        return Err(merge_refused("no input JSON documents".into()));
    }
    let reports: Vec<PerInstanceCoverReport> = inputs
        .iter()
        .map(|text| per_instance_report_from_json(text))
        .collect::<Res<Vec<_>>>()?;
    Ok(merge_per_instance_reports(&reports)?.to_ucis_xml())
}
