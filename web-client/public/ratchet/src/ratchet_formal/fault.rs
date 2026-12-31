//! Formal fault injection (2026-12-28): fault-tolerance
//! signoff by injecting hardware faults into a transition
//! system and classifying each fault against correctness
//! assertions and detection criteria.
//!
//! Fault models, per bit of every Bool/BV state register
//! and input: transient bit-flip (single-event upset: the
//! bit reads flipped for exactly the injection cycle, then
//! the design runs on from whatever state that produced),
//! permanent stuck-at-zero / stuck-at-one (state: forced in
//! init and every next-state; input: forced at every read).
//! Int and datatype signals have no bit census and are
//! listed as excluded with reasons, never silently skipped.
//! `FaultOptions::max_bits` (default 1) widens generation
//! to multi-bit faults: every subset of up to that many
//! bit sites of one kind, within or across signals,
//! injected simultaneously (one shared injection cycle /
//! any-cycle selector for transient faults).
//!
//! Each fault is discharged by bounded search, pair-required,
//! modulo the blocks' assume/restrict statements:
//!   - SilentCorruption: some legal trace violates a
//!     correctness assertion and no detection criterion
//!     (detection assertions, plus encoder obligations under
//!     `include_obligations`, default on) ever fires on it.
//!   - Detected: correctness can be violated only on traces
//!     where detection fires, or detection fires while
//!     correctness holds (contained).
//!   - Tolerated: correctness holds, detection never fires,
//!     but the faulty design observably diverges from the
//!     golden one within the bound (equivalence miter).
//!   - Masked: no observable divergence within the bound.
//! The baseline must satisfy correctness and must not fire
//! detection within the bound -- otherwise attribution is
//! meaningless and the campaign refuses by name. Every
//! verdict is bounded: masked/tolerated are within-depth
//! statements, never unbounded fault tolerance. This is the
//! runtime-fault dual of mutation score (permanent design
//! mutants vs assertions): here the design is correct and
//! the fault is in the running hardware.

use crate::prop::{NamedProp, Prop, PropKind};
use crate::smt::{Expr, Query, SolverResult, Sort};
use crate::solver::{AgreementPolicy, SolverConfig};
use crate::ts::{TransitionSystem, Var};
use crate::vacuity::{history_need, unwrap_always};
use std::collections::{BTreeMap, BTreeSet};

/// One fault model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FaultKind {
    /// State bit reads flipped for exactly the injection
    /// cycle (single-event upset).
    TransientStateFlip,
    /// State bit forced to zero in init and every
    /// next-state.
    PermanentStateStuckAtZero,
    /// State bit forced to one in init and every
    /// next-state.
    PermanentStateStuckAtOne,
    /// Input bit reads flipped for exactly the injection
    /// cycle.
    TransientInputFlip,
    /// Input bit forced to zero at every read.
    PermanentInputStuckAtZero,
    /// Input bit forced to one at every read.
    PermanentInputStuckAtOne,
}

impl FaultKind {
    pub fn name(self) -> &'static str {
        match self {
            FaultKind::TransientStateFlip => "transient-state-flip",
            FaultKind::PermanentStateStuckAtZero => "permanent-state-stuck-at-zero",
            FaultKind::PermanentStateStuckAtOne => "permanent-state-stuck-at-one",
            FaultKind::TransientInputFlip => "transient-input-flip",
            FaultKind::PermanentInputStuckAtZero => "permanent-input-stuck-at-zero",
            FaultKind::PermanentInputStuckAtOne => "permanent-input-stuck-at-one",
        }
    }
    pub fn all() -> Vec<FaultKind> {
        vec![
            FaultKind::TransientStateFlip,
            FaultKind::PermanentStateStuckAtZero,
            FaultKind::PermanentStateStuckAtOne,
            FaultKind::TransientInputFlip,
            FaultKind::PermanentInputStuckAtZero,
            FaultKind::PermanentInputStuckAtOne,
        ]
    }
    pub fn is_transient(self) -> bool {
        matches!(
            self,
            FaultKind::TransientStateFlip | FaultKind::TransientInputFlip
        )
    }
    pub fn site(self) -> FaultSiteKind {
        match self {
            FaultKind::TransientStateFlip
            | FaultKind::PermanentStateStuckAtZero
            | FaultKind::PermanentStateStuckAtOne => FaultSiteKind::State,
            FaultKind::TransientInputFlip
            | FaultKind::PermanentInputStuckAtZero
            | FaultKind::PermanentInputStuckAtOne => FaultSiteKind::Input,
        }
    }
}

/// Which signals are fault sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FaultSiteKind {
    State,
    Input,
}

impl FaultSiteKind {
    pub fn name(self) -> &'static str {
        match self {
            FaultSiteKind::State => "state",
            FaultSiteKind::Input => "input",
        }
    }
}

/// Fault generation + campaign options. Empty `kinds` /
/// `sites` means all of them. Empty `injection_cycles`
/// means cycle 0 for `generate_faults`, and every cycle of
/// the unroll depth for `check_fault_campaign`.
#[derive(Clone, Debug)]
pub struct FaultOptions {
    /// Cap on faults discharged, in deterministic
    /// generation order; the report names the generated
    /// total and whether the cap truncated it.
    pub max_faults: Option<usize>,
    pub kinds: Vec<FaultKind>,
    pub sites: Vec<FaultSiteKind>,
    /// Injection cycles for transient faults. Permanent
    /// faults are generated once, not per cycle.
    pub injection_cycles: Vec<usize>,
    /// Encoder obligations as detection criteria (named
    /// `obligation:<class>`), on top of the detection
    /// assertions. Default on: obligations are the design's
    /// own checkers.
    pub include_obligations: bool,
    /// Classify non-detected, correctness-holding faults
    /// by bounded equivalence miter (masked vs tolerated).
    /// Default on; off folds both into Tolerated.
    pub classify_masked: bool,
    /// Largest number of bit sites faulted simultaneously
    /// (multi-bit fault). Default 1 (single-bit). Values
    /// above 1 generate every subset of 2..=max_bits bit
    /// sites of each kind on top of the single-bit faults,
    /// within or across signals; transient subsets share
    /// one injection cycle. Campaigns refuse values
    /// outside 1..=4 by name (the subset census grows
    /// combinatorially); generation clamps to that range.
    pub max_bits: usize,
}

impl Default for FaultOptions {
    fn default() -> Self {
        FaultOptions {
            max_faults: None,
            kinds: Vec::new(),
            sites: Vec::new(),
            injection_cycles: Vec::new(),
            include_obligations: true,
            classify_masked: true,
            max_bits: 1,
        }
    }
}

/// One faulted bit site of a (possibly multi-bit) fault.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FaultBit {
    pub site: FaultSiteKind,
    pub site_name: String,
    pub bit: u32,
}

/// One generated fault: the faulty transition system plus
/// its stable identity. Single-bit ids are
/// `<site>:<name>[<bit>]:<kind>` plus `@<cycle>` for
/// transient faults; multi-bit ids join the bit sites
/// with `+` before the kind. `site`/`site_name`/`bit`
/// name the first bit site; `bit_sites` is the full set.
#[derive(Clone, Debug)]
pub struct Fault {
    pub id: String,
    pub kind: FaultKind,
    pub site: FaultSiteKind,
    pub site_name: String,
    pub bit: u32,
    /// Every faulted bit site (one for a single-bit fault).
    pub bit_sites: Vec<FaultBit>,
    /// Injection cycle for transient faults.
    pub cycle: Option<usize>,
    pub description: String,
    pub ts: TransitionSystem,
}

/// A signal that cannot be a fault site, with the reason.
#[derive(Clone, Debug)]
pub struct FaultExclusion {
    pub site: FaultSiteKind,
    pub site_name: String,
    pub reason: String,
}

fn bit_count(sort: Sort) -> Option<u32> {
    match sort {
        Sort::Bool => Some(1),
        Sort::Bv(w) if (1..=128).contains(&w) => Some(w),
        _ => None,
    }
}

fn bit_mask(bits: &[u32]) -> u128 {
    bits.iter().fold(0u128, |m, b| m | (1u128 << b))
}

fn flip_expr(e: Expr, sort: Sort, bits: &[u32]) -> Expr {
    match sort {
        Sort::Bool => e.not(),
        Sort::Bv(w) => Expr::bvxor(e, Expr::bv(bit_mask(bits), w)),
        _ => unreachable!("flip of non-bit sort"),
    }
}

fn stuck_expr(e: Expr, sort: Sort, bits: &[u32], one: bool) -> Expr {
    match sort {
        Sort::Bool => Expr::Bool(one),
        Sort::Bv(w) => {
            if one {
                Expr::bvor(e, Expr::bv(bit_mask(bits), w))
            } else {
                let full = if w >= 128 {
                    u128::MAX
                } else {
                    (1u128 << w) - 1
                };
                Expr::bvand(e, Expr::bv(full ^ bit_mask(bits), w))
            }
        }
        _ => unreachable!("stuck-at of non-bit sort"),
    }
}

/// Substitute every read of `name` in the tick-visible
/// expressions (step, constraints, next-state, post-commit,
/// outputs, leaves, obligations) with `replacement`, which
/// itself reads `name`. Init is untouched: a transient
/// fault at cycle 0 flips the read view, not the stored
/// initial value, and an input has no init.
fn substitute_reads(ts: &mut TransitionSystem, name: &str, replacement: Expr) {
    let map: BTreeMap<String, Expr> = [(name.to_string(), replacement)].into_iter().collect();
    for a in &mut ts.step {
        a.expr = a.expr.subst(&map);
    }
    for c in &mut ts.constraints {
        *c = c.subst(&map);
    }
    for (_, e) in &mut ts.next_state {
        *e = e.subst(&map);
    }
    for (_, e) in &mut ts.post_commit {
        *e = e.subst(&map);
    }
    for (_, e) in &mut ts.outputs {
        *e = e.subst(&map);
    }
    for e in ts.leaves.values_mut() {
        *e = e.subst(&map);
    }
    for (_, e) in &mut ts.obligations {
        *e = e.subst(&map);
    }
}

fn fault_ts(
    ts: &TransitionSystem,
    kind: FaultKind,
    targets: &[(Var, Vec<u32>)],
    cycle: Option<usize>,
) -> TransitionSystem {
    let mut out = ts.clone();
    match kind {
        FaultKind::PermanentStateStuckAtZero | FaultKind::PermanentStateStuckAtOne => {
            let one = kind == FaultKind::PermanentStateStuckAtOne;
            for (var, bits) in targets {
                for (n, e) in &mut out.init {
                    if n == &var.name {
                        *e = stuck_expr(e.clone(), var.sort, bits, one);
                    }
                }
                for (n, e) in &mut out.next_state {
                    if n == &var.name {
                        *e = stuck_expr(e.clone(), var.sort, bits, one);
                    }
                }
            }
        }
        FaultKind::PermanentInputStuckAtZero | FaultKind::PermanentInputStuckAtOne => {
            let one = kind == FaultKind::PermanentInputStuckAtOne;
            for (var, bits) in targets {
                let read = Expr::var(var.name.clone(), var.sort);
                let replacement = stuck_expr(read, var.sort, bits, one);
                substitute_reads(&mut out, &var.name, replacement);
            }
        }
        FaultKind::TransientStateFlip | FaultKind::TransientInputFlip => {
            match cycle {
                Some(k) => {
                    // One shared cycle counter for every bit
                    // site of a multi-bit fault.
                    let mut counter = "__fault_cycle".to_string();
                    while out.state.iter().any(|v| v.name == counter)
                        || out.inputs.iter().any(|v| v.name == counter)
                    {
                        counter.push('_');
                    }
                    let at_k = Expr::eq(Expr::int_var(counter.clone()), Expr::int(k as i128));
                    for (var, bits) in targets {
                        let read = Expr::var(var.name.clone(), var.sort);
                        let replacement =
                            Expr::ite(at_k.clone(), flip_expr(read.clone(), var.sort, bits), read);
                        substitute_reads(&mut out, &var.name, replacement);
                    }
                    out.state.push(Var {
                        name: counter.clone(),
                        sort: Sort::Int,
                    });
                    out.init.push((counter.clone(), Expr::int(0)));
                    out.next_state.push((
                        counter.clone(),
                        Expr::add(Expr::int_var(counter), Expr::int(1)),
                    ));
                }
                None => {
                    // Any-cycle transient (unbounded route): a
                    // nondeterministic injection selector input
                    // chooses the single flip cycle, or never.
                    // `__fault_fired` latches once injected, so
                    // every bit site flips for exactly that
                    // one shared cycle.
                    let mut fired = "__fault_fired".to_string();
                    while out.state.iter().any(|v| v.name == fired)
                        || out.inputs.iter().any(|v| v.name == fired)
                    {
                        fired.push('_');
                    }
                    let mut inject = "__fault_inject".to_string();
                    while out.state.iter().any(|v| v.name == inject)
                        || out.inputs.iter().any(|v| v.name == inject)
                    {
                        inject.push('_');
                    }
                    let active = Expr::and(vec![
                        Expr::bool_var(inject.clone()),
                        Expr::bool_var(fired.clone()).not(),
                    ]);
                    for (var, bits) in targets {
                        let read = Expr::var(var.name.clone(), var.sort);
                        let replacement = Expr::ite(
                            active.clone(),
                            flip_expr(read.clone(), var.sort, bits),
                            read,
                        );
                        substitute_reads(&mut out, &var.name, replacement);
                    }
                    out.inputs.push(Var {
                        name: inject.clone(),
                        sort: Sort::Bool,
                    });
                    out.state.push(Var {
                        name: fired.clone(),
                        sort: Sort::Bool,
                    });
                    out.init.push((fired.clone(), Expr::Bool(false)));
                    out.next_state.push((
                        fired.clone(),
                        Expr::or(vec![Expr::bool_var(fired), Expr::bool_var(inject)]),
                    ));
                }
            }
        }
    }
    out.name = format!("{}+fault", ts.name);
    out
}

/// Every fault site that cannot be injected, with reasons:
/// Int/datatype signals (no bit census), BV wider than
/// 128, and state variables without init/next-state
/// entries (incomplete census).
pub fn fault_exclusions(ts: &TransitionSystem) -> Vec<FaultExclusion> {
    let mut out = Vec::new();
    for (site, vars) in [
        (FaultSiteKind::State, &ts.state),
        (FaultSiteKind::Input, &ts.inputs),
    ] {
        for v in vars {
            let reason = match v.sort {
                Sort::Int => Some("Int signal has no bit census".to_string()),
                Sort::Data(n) => Some(format!("datatype signal ({n}) has no bit census")),
                Sort::Bv(w) if !(1..=128).contains(&w) => {
                    Some(format!("BV width {w} outside 1..=128"))
                }
                _ => None,
            };
            if let Some(reason) = reason {
                out.push(FaultExclusion {
                    site,
                    site_name: v.name.clone(),
                    reason,
                });
                continue;
            }
            if site == FaultSiteKind::State {
                if !ts.init.iter().any(|(n, _)| n == &v.name) {
                    out.push(FaultExclusion {
                        site,
                        site_name: v.name.clone(),
                        reason: "state variable has no init entry".into(),
                    });
                } else if !ts.next_state.iter().any(|(n, _)| n == &v.name) {
                    out.push(FaultExclusion {
                        site,
                        site_name: v.name.clone(),
                        reason: "state variable has no next-state entry".into(),
                    });
                }
            }
        }
    }
    out
}

/// Count the full fault census but construct at most
/// `limit` faulty systems (a multi-bit census is counted,
/// not built, past the cap). Returns (faults, total).
fn generate_all_mode_capped(
    ts: &TransitionSystem,
    options: &FaultOptions,
    any_cycle: bool,
    limit: Option<usize>,
) -> (Vec<Fault>, usize) {
    let kinds: Vec<FaultKind> = if options.kinds.is_empty() {
        FaultKind::all()
    } else {
        options.kinds.clone()
    };
    let sites: Vec<FaultSiteKind> = if options.sites.is_empty() {
        vec![FaultSiteKind::State, FaultSiteKind::Input]
    } else {
        options.sites.clone()
    };
    let cycles: Vec<usize> = if options.injection_cycles.is_empty() {
        vec![0]
    } else {
        let mut c = options.injection_cycles.clone();
        c.sort_unstable();
        c.dedup();
        c
    };
    let excluded: BTreeSet<(FaultSiteKind, String)> = fault_exclusions(ts)
        .into_iter()
        .map(|e| (e.site, e.site_name))
        .collect();
    // Multi-bit width, clamped to the named campaign range.
    let max_bits = options.max_bits.clamp(1, 4);
    let mut out = Vec::new();
    let mut total = 0usize;
    for kind in &kinds {
        let site = kind.site();
        if !sites.contains(&site) {
            continue;
        }
        let vars = match site {
            FaultSiteKind::State => &ts.state,
            FaultSiteKind::Input => &ts.inputs,
        };
        // Bit-site census for this kind, in signal order.
        let mut bit_sites: Vec<(Var, u32)> = Vec::new();
        for v in vars {
            if excluded.contains(&(site, v.name.clone())) {
                continue;
            }
            let bits = bit_count(v.sort).expect("non-excluded sort has bits");
            for bit in 0..bits {
                bit_sites.push((v.clone(), bit));
            }
        }
        // Every subset of 1..=max_bits bit sites, by size
        // then lexicographic census order. Size 1 first, so
        // the single-bit census (and its order) is unchanged
        // when max_bits widens.
        let mut subsets: Vec<Vec<usize>> = Vec::new();
        for size in 1..=max_bits.min(bit_sites.len()) {
            fn combine(
                n: usize,
                size: usize,
                start: usize,
                cur: &mut Vec<usize>,
                out: &mut Vec<Vec<usize>>,
            ) {
                if cur.len() == size {
                    out.push(cur.clone());
                    return;
                }
                for i in start..n {
                    if n - i < size - cur.len() {
                        break;
                    }
                    cur.push(i);
                    combine(n, size, i + 1, cur, out);
                    cur.pop();
                }
            }
            combine(bit_sites.len(), size, 0, &mut Vec::new(), &mut subsets);
        }
        for subset in subsets {
            let chosen: Vec<FaultBit> = subset
                .iter()
                .map(|&i| FaultBit {
                    site,
                    site_name: bit_sites[i].0.name.clone(),
                    bit: bit_sites[i].1,
                })
                .collect();
            // Group bits per signal for mask application.
            let mut targets: Vec<(Var, Vec<u32>)> = Vec::new();
            for &i in &subset {
                let (var, bit) = &bit_sites[i];
                match targets.iter_mut().find(|(v, _)| v.name == var.name) {
                    Some((_, bits)) => bits.push(*bit),
                    None => targets.push((var.clone(), vec![*bit])),
                }
            }
            let fault_cycles: Vec<Option<usize>> = if kind.is_transient() && !any_cycle {
                cycles.iter().map(|c| Some(*c)).collect()
            } else {
                vec![None]
            };
            let sites_id = chosen
                .iter()
                .map(|b| format!("{}:{}[{}]", b.site.name(), b.site_name, b.bit))
                .collect::<Vec<_>>()
                .join("+");
            let sites_desc = chosen
                .iter()
                .map(|b| format!("bit {} of {} {}", b.bit, b.site.name(), b.site_name))
                .collect::<Vec<_>>()
                .join(" + ");
            for cycle in fault_cycles {
                total += 1;
                if limit.is_some_and(|cap| out.len() >= cap) {
                    continue;
                }
                let id = match cycle {
                    Some(k) => format!("{}:{}@{}", sites_id, kind.name(), k),
                    None if kind.is_transient() => {
                        format!("{}:{}@any", sites_id, kind.name())
                    }
                    None => format!("{}:{}", sites_id, kind.name()),
                };
                let description = match cycle {
                    Some(k) => format!("{} {} at cycle {}", kind.name(), sites_desc, k),
                    None if kind.is_transient() => {
                        format!("{} {} at any cycle", kind.name(), sites_desc)
                    }
                    None => format!("{} {}", kind.name(), sites_desc),
                };
                out.push(Fault {
                    id,
                    kind: *kind,
                    site,
                    site_name: chosen[0].site_name.clone(),
                    bit: chosen[0].bit,
                    bit_sites: chosen.clone(),
                    cycle,
                    description,
                    ts: fault_ts(ts, *kind, &targets, cycle),
                });
            }
        }
    }
    (out, total)
}

/// Generate every fault under the options (cap applied;
/// at max_bits > 1 the cap bounds construction, not just
/// discharge), deterministically, with stable ids.
/// Excluded signals are named by `fault_exclusions`.
pub fn generate_faults(ts: &TransitionSystem, options: &FaultOptions) -> Vec<Fault> {
    generate_all_mode_capped(ts, options, false, options.max_faults).0
}

/// Classification of one discharged fault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaultStatus {
    /// No observable divergence from golden within the
    /// bound.
    Masked,
    /// Diverges, but correctness holds and detection
    /// never fires within the bound.
    Tolerated,
    /// Detection fires on every correctness-violating
    /// trace, or fires while correctness holds
    /// (contained). `by`/`attempt` name the replayed
    /// witness criterion when it replays concretely.
    Detected {
        by: Option<String>,
        attempt: Option<usize>,
    },
    /// A legal trace violates correctness with no
    /// detection firing on it.
    SilentCorruption {
        by: Option<String>,
        attempt: Option<usize>,
    },
    /// A discharge leg was Unknown / not pair-agreed.
    Unknown,
    /// Refused by name (criterion window, ...).
    Refused(String),
}

impl FaultStatus {
    pub fn name(&self) -> &'static str {
        match self {
            FaultStatus::Masked => "masked",
            FaultStatus::Tolerated => "tolerated",
            FaultStatus::Detected { .. } => "detected",
            FaultStatus::SilentCorruption { .. } => "silent-corruption",
            FaultStatus::Unknown => "unknown",
            FaultStatus::Refused(_) => "refused",
        }
    }
}

/// One discharged fault leg with every query's results.
#[derive(Clone, Debug)]
pub struct FaultLeg {
    pub id: String,
    pub kind: FaultKind,
    pub site: FaultSiteKind,
    pub site_name: String,
    pub bit: u32,
    /// Every faulted bit site (multi-bit faults list all).
    pub bit_sites: Vec<FaultBit>,
    pub cycle: Option<usize>,
    pub description: String,
    pub status: FaultStatus,
    pub silent_results: Vec<SolverResult>,
    pub correctness_results: Vec<SolverResult>,
    pub detection_results: Vec<SolverResult>,
    pub equivalence_results: Vec<SolverResult>,
}

/// Baseline discharge state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultBaseline {
    CleanWithinBound,
    Unknown,
}

impl FaultBaseline {
    pub fn name(&self) -> &'static str {
        match self {
            FaultBaseline::CleanWithinBound => "clean-within-bound",
            FaultBaseline::Unknown => "unknown",
        }
    }
}

/// Campaign report.
#[derive(Clone, Debug)]
pub struct FaultReport {
    pub name: String,
    pub depth: usize,
    pub baseline: FaultBaseline,
    pub baseline_results: Vec<SolverResult>,
    pub assumptions: Vec<String>,
    pub ignored_covers: Vec<String>,
    pub correctness: Vec<String>,
    pub detection: Vec<String>,
    pub excluded: Vec<FaultExclusion>,
    pub generated: usize,
    pub truncated: bool,
    pub legs: Vec<FaultLeg>,
}

impl FaultReport {
    fn count(&self, f: impl Fn(&FaultStatus) -> bool) -> usize {
        self.legs.iter().filter(|l| f(&l.status)).count()
    }
    pub fn masked(&self) -> usize {
        self.count(|s| matches!(s, FaultStatus::Masked))
    }
    pub fn tolerated(&self) -> usize {
        self.count(|s| matches!(s, FaultStatus::Tolerated))
    }
    pub fn detected(&self) -> usize {
        self.count(|s| matches!(s, FaultStatus::Detected { .. }))
    }
    pub fn silent(&self) -> usize {
        self.count(|s| matches!(s, FaultStatus::SilentCorruption { .. }))
    }
    pub fn unknown(&self) -> usize {
        self.count(|s| matches!(s, FaultStatus::Unknown))
    }
    pub fn refused(&self) -> usize {
        self.count(|s| matches!(s, FaultStatus::Refused(_)))
    }
    /// (masked + tolerated + detected) / classified, where
    /// classified excludes unknown/refused. None when
    /// nothing classified.
    pub fn coverage(&self) -> Option<f64> {
        let classified = self.masked() + self.tolerated() + self.detected() + self.silent();
        if classified == 0 {
            None
        } else {
            Some((self.masked() + self.tolerated() + self.detected()) as f64 / classified as f64)
        }
    }
    pub fn summary(&self) -> String {
        format!(
            "fault campaign {} depth {}: {} faults ({} generated{}), masked {}, tolerated {}, detected {}, silent {}, unknown {}, refused {}, coverage {}, baseline {}",
            self.name,
            self.depth,
            self.legs.len(),
            self.generated,
            if self.truncated { ", truncated by cap" } else { "" },
            self.masked(),
            self.tolerated(),
            self.detected(),
            self.silent(),
            self.unknown(),
            self.refused(),
            match self.coverage() {
                Some(c) => format!("{:.1}%", c * 100.0),
                None => "n/a".to_string(),
            },
            self.baseline.name(),
        )
    }
    pub fn render(&self) -> String {
        let mut s = self.summary();
        s.push('\n');
        for e in &self.excluded {
            s.push_str(&format!(
                "  [excluded] {} {}: {}\n",
                e.site.name(),
                e.site_name,
                e.reason
            ));
        }
        for leg in &self.legs {
            s.push_str(&format!("  [{}] {}", leg.status.name(), leg.description));
            let hit = match &leg.status {
                FaultStatus::Detected { by, attempt }
                | FaultStatus::SilentCorruption { by, attempt } => {
                    by.as_ref().map(|by| (by, attempt))
                }
                _ => None,
            };
            if let Some((by, attempt)) = hit {
                s.push_str(&format!(" ({by}"));
                if let Some(t) = attempt {
                    s.push_str(&format!(", attempt {t}"));
                }
                s.push(')');
            }
            if let FaultStatus::Refused(e) = &leg.status {
                s.push_str(&format!(" ({e})"));
            }
            s.push('\n');
        }
        s
    }
}

fn counted(cfg: &SolverConfig, results: &[SolverResult]) -> Option<bool> {
    let sat = results.iter().filter(|r| r.is_sat()).count();
    let unsat = results.iter().filter(|r| r.is_unsat()).count();
    let need = match cfg.policy {
        AgreementPolicy::PairRequired => 2,
        AgreementPolicy::SingleEngine => 1,
    };
    match (sat, unsat) {
        (n, 0) if n >= need => Some(true),
        (0, n) if n >= need => Some(false),
        _ => None,
    }
}

struct Criteria {
    /// (name, unwrapped prop, expect-form)
    correctness: Vec<(String, Prop, bool)>,
    detection: Vec<(String, Prop, bool)>,
    assumptions: Vec<Prop>,
    assumption_names: Vec<String>,
    ignored_covers: Vec<String>,
}

fn split_blocks(correctness: &[NamedProp], detection: &[NamedProp]) -> Result<Criteria, String> {
    let mut out = Criteria {
        correctness: Vec::new(),
        detection: Vec::new(),
        assumptions: Vec::new(),
        assumption_names: Vec::new(),
        ignored_covers: Vec::new(),
    };
    for (props, is_detection) in [(correctness, false), (detection, true)] {
        for p in props {
            p.validate_form()?;
            let name = p.name.clone().unwrap_or_else(|| p.kind.name().to_string());
            match p.kind {
                PropKind::Assert | PropKind::Expect => {
                    let entry = (name, unwrap_always(&p.prop), p.kind == PropKind::Expect);
                    if is_detection {
                        out.detection.push(entry);
                    } else {
                        out.correctness.push(entry);
                    }
                }
                PropKind::Assume | PropKind::Restrict => {
                    out.assumption_names.push(name);
                    out.assumptions.push(unwrap_always(&p.prop));
                }
                PropKind::Cover => out.ignored_covers.push(name),
            }
        }
    }
    Ok(out)
}

fn attempts_of(prop: &Prop, depth: usize, expect: bool, what: &str) -> Result<Vec<usize>, String> {
    let w = prop.window().ok_or_else(|| {
        format!(
            "fault: {what} is liveness / has no finite SMT window (refused by name; bounded assertions only on this route, ranking/Büchi discharge liveness)"
        )
    })? as usize;
    if w >= depth {
        return Err(format!(
            "fault: {what} window {w} does not fit unroll depth {depth} (refused by name; increase depth)"
        ));
    }
    let first = history_need(prop);
    if expect {
        if first == 0 {
            Ok(vec![0])
        } else {
            Err(format!(
                "fault: {what} is an expect with history need {first} (refused by name; expect attempts start at cycle 0)"
            ))
        }
    } else if first < depth - w {
        Ok((first..depth - w).collect())
    } else {
        Err(format!(
            "fault: {what} history need {first} leaves no attempt in depth {depth} (refused by name; increase depth)"
        ))
    }
}

fn assumption_exprs(
    ts: &TransitionSystem,
    criteria: &Criteria,
    depth: usize,
) -> Result<Vec<Expr>, String> {
    let mut out = Vec::new();
    for (name, a) in criteria
        .assumption_names
        .iter()
        .zip(criteria.assumptions.iter())
    {
        for t in attempts_of(a, depth, false, &format!("assumption {name}"))? {
            out.push(a.compile_at(ts, t, depth)?);
        }
    }
    Ok(out)
}

/// Bad expression for one criterion set: some attempt
/// decided false (correctness) / fired (detection, whose
/// assertions are written as the firing condition), or an
/// included obligation violated, within the depth.
fn bad_expr(
    ts: &TransitionSystem,
    set: &[(String, Prop, bool)],
    depth: usize,
    obligations: bool,
    negate: bool,
    what: &str,
) -> Result<Expr, String> {
    let mut bads = Vec::new();
    for (name, prop, expect) in set {
        for t in attempts_of(prop, depth, *expect, &format!("{what} {name}"))? {
            let e = prop.compile_at(ts, t, depth)?;
            bads.push(if negate { e.not() } else { e });
        }
    }
    if obligations {
        for (_, e) in &ts.obligations {
            for t in 0..depth {
                bads.push(ts.at_cycle(e, t));
            }
        }
    }
    Ok(Expr::or(bads))
}

fn query_with(
    ts: &TransitionSystem,
    criteria: &Criteria,
    depth: usize,
    assert: Expr,
) -> Result<Query, String> {
    let mut q = Query::new();
    ts.unroll(&mut q, depth);
    for e in assumption_exprs(ts, criteria, depth)? {
        q.assert(e);
    }
    q.assert(assert);
    Ok(q)
}

/// Replay a SAT model on `ts`: which criterion of `set`
/// is violated/fired at which attempt, concretely.
fn replay_hit(
    ts: &TransitionSystem,
    set: &[(String, Prop, bool)],
    depth: usize,
    obligations: bool,
    negate: bool,
    model: &BTreeMap<String, u128>,
) -> Option<(String, usize)> {
    let inputs = ts.witness_inputs(model, depth);
    let mut state = ts.initial_state();
    let mut rows: Vec<BTreeMap<String, u128>> = Vec::new();
    let mut obligation_hit: Option<(String, usize)> = None;
    for t in 0..depth {
        let (env, next, _outputs, legal, violated) = ts.eval_tick(&state, &inputs[t]);
        if !legal {
            return None;
        }
        if obligations && obligation_hit.is_none() {
            if let Some(class) = violated.first() {
                obligation_hit = Some((format!("obligation:{class}"), t));
            }
        }
        rows.push(
            ts.leaves
                .iter()
                .map(|(n, e)| (n.clone(), e.eval(&env)))
                .collect(),
        );
        state = next;
    }
    let widths = Prop::ts_leaf_widths(ts);
    for (name, prop, expect) in set {
        let bound = prop.bind_leaf_widths(&widths);
        let attempts = attempts_of(prop, depth, *expect, name).ok()?;
        for t in attempts {
            let want = if negate { Some(false) } else { Some(true) };
            if bound.eval(&rows, t) == want {
                return Some((name.clone(), t));
            }
        }
    }
    obligation_hit
}

fn unroll_prefixed(q: &mut Query, ts: &TransitionSystem, depth: usize, prefix: &str) {
    let inputs: BTreeSet<String> = ts.inputs.iter().map(|v| v.name.clone()).collect();
    let rename_at = |prefix: &str, inputs: &BTreeSet<String>, t: usize| {
        let prefix = prefix.to_string();
        let inputs = inputs.clone();
        move |n: &str| {
            if inputs.contains(n) {
                format!("{n}@{t}")
            } else {
                format!("{prefix}{n}@{t}")
            }
        }
    };
    for (name, expr) in &ts.init {
        let lhs = Expr::var(
            format!("{prefix}{name}@0"),
            ts.state_sort(name).expect("init var"),
        );
        q.assert(Expr::eq(lhs, expr.rename(&rename_at(prefix, &inputs, 0))));
    }
    for t in 0..depth {
        let rename = rename_at(prefix, &inputs, t);
        for a in &ts.step {
            let lhs = Expr::var(format!("{prefix}{}@{t}", a.target), a.sort);
            q.assert(Expr::eq(lhs, a.expr.rename(&rename)));
        }
        for c in &ts.constraints {
            q.assert(c.rename(&rename));
        }
        for (name, expr) in &ts.next_state {
            let lhs = Expr::var(
                format!("{prefix}{name}@{}", t + 1),
                ts.state_sort(name).expect("next var"),
            );
            q.assert(Expr::eq(lhs, expr.rename(&rename)));
        }
    }
}

/// Bounded divergence miter: shared inputs, assumptions on
/// the golden side, divergence = any golden leaf, output,
/// or state value differs within the depth. The faulty
/// side may carry extra state (the transient cycle
/// counter); only golden state is compared.
fn divergence_query(
    golden: &TransitionSystem,
    faulty: &TransitionSystem,
    criteria: &Criteria,
    depth: usize,
) -> Result<Query, String> {
    let mut q = Query::new();
    unroll_prefixed(&mut q, golden, depth, "gold_");
    unroll_prefixed(&mut q, faulty, depth, "fault_");
    let inputs: BTreeSet<String> = golden.inputs.iter().map(|v| v.name.clone()).collect();
    for e in assumption_exprs(golden, criteria, depth)? {
        q.assert(e.rename(&|n: &str| match n.rsplit_once('@') {
            Some((base, t)) if !inputs.contains(base) => format!("gold_{base}@{t}"),
            _ => n.to_string(),
        }));
    }
    let rename_side = |prefix: &str, ts: &TransitionSystem, t: usize| {
        let prefix = prefix.to_string();
        let inputs: BTreeSet<String> = ts.inputs.iter().map(|v| v.name.clone()).collect();
        move |n: &str| {
            if inputs.contains(n) {
                format!("{n}@{t}")
            } else {
                format!("{prefix}{n}@{t}")
            }
        }
    };
    let mut divergences = Vec::new();
    for t in 0..=depth {
        for v in &golden.state {
            divergences.push(
                Expr::eq(
                    Expr::var(format!("gold_{}@{t}", v.name), v.sort),
                    Expr::var(format!("fault_{}@{t}", v.name), v.sort),
                )
                .not(),
            );
        }
        if t < depth {
            for e in golden.leaves.values() {
                divergences.push(
                    Expr::eq(
                        e.rename(&rename_side("gold_", golden, t)),
                        e.rename(&rename_side("fault_", faulty, t)),
                    )
                    .not(),
                );
            }
            for (name, e) in &golden.outputs {
                let m = faulty
                    .outputs
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, e)| e)
                    .unwrap_or(e);
                divergences.push(
                    Expr::eq(
                        e.rename(&rename_side("gold_", golden, t)),
                        m.rename(&rename_side("fault_", faulty, t)),
                    )
                    .not(),
                );
            }
        }
    }
    q.assert(Expr::or(divergences));
    Ok(q)
}

/// Bounded formal fault campaign under an explicit solver
/// configuration. Correctness assertions must hold;
/// detection assertions are written as firing conditions
/// (assert the checker output, not its absence). Covers
/// are named as ignored. Refuses by name when the baseline
/// violates correctness or fires detection within the
/// bound, when there is no correctness criterion, when an
/// injection cycle is outside the depth, or when a
/// criterion/assumption has no finite window fitting the
/// depth.
fn validate_fault_options(options: &FaultOptions) -> Result<(), String> {
    if !(1..=4).contains(&options.max_bits) {
        return Err(format!(
            "fault: max_bits {} outside 1..=4 (refused by name; the multi-bit subset census grows combinatorially -- cap the fault count instead)",
            options.max_bits
        ));
    }
    Ok(())
}

pub fn check_fault_campaign_with(
    ts: &TransitionSystem,
    correctness: &[NamedProp],
    detection: &[NamedProp],
    depth: usize,
    options: &FaultOptions,
    cfg: &SolverConfig,
) -> Result<FaultReport, String> {
    validate_fault_options(options)?;
    if depth == 0 {
        return Err("fault: unroll depth 0 (refused by name; depth >= 1)".into());
    }
    for k in &options.injection_cycles {
        if *k >= depth {
            return Err(format!(
                "fault: injection cycle {k} outside unroll depth {depth} (refused by name; cycles are 0..depth)"
            ));
        }
    }
    let criteria = split_blocks(correctness, detection)?;
    if criteria.correctness.is_empty() {
        return Err(
            "fault: no correctness criterion (refused by name; give at least one assert/expect statement in the correctness block)"
                .into(),
        );
    }
    let correctness_names: Vec<String> = criteria
        .correctness
        .iter()
        .map(|(n, _, _)| n.clone())
        .collect();
    let mut detection_names: Vec<String> = criteria
        .detection
        .iter()
        .map(|(n, _, _)| n.clone())
        .collect();
    if options.include_obligations {
        detection_names.extend(
            ts.obligation_classes()
                .iter()
                .map(|c| format!("obligation:{c}")),
        );
    }

    // Baseline first: violated correctness or firing
    // detection unfaulted makes attribution meaningless.
    let baseline_bad = bad_expr(
        ts,
        &criteria.correctness,
        depth,
        false,
        true,
        "correctness assertion",
    )?;
    let baseline_query = query_with(ts, &criteria, depth, baseline_bad)?;
    let baseline_results = cfg.check(&baseline_query)?;
    let mut baseline = match counted(cfg, &baseline_results) {
        Some(true) => {
            let by = baseline_results
                .iter()
                .filter_map(|r| r.model())
                .find_map(|m| replay_hit(ts, &criteria.correctness, depth, false, true, m))
                .map(|(name, t)| format!("{name} at attempt {t}"))
                .unwrap_or_else(|| "a correctness assertion".to_string());
            return Err(format!(
                "fault: baseline design already violates {by} within depth {depth} (refused by name; fix the design or the assertion before injecting faults)"
            ));
        }
        Some(false) => FaultBaseline::CleanWithinBound,
        None => FaultBaseline::Unknown,
    };
    if !detection_names.is_empty() {
        let det_bad = bad_expr(
            ts,
            &criteria.detection,
            depth,
            options.include_obligations,
            false,
            "detection assertion",
        )?;
        let det_query = query_with(ts, &criteria, depth, det_bad)?;
        let det_results = cfg.check(&det_query)?;
        match counted(cfg, &det_results) {
            Some(true) => {
                let by = det_results
                    .iter()
                    .filter_map(|r| r.model())
                    .find_map(|m| {
                        replay_hit(
                            ts,
                            &criteria.detection,
                            depth,
                            options.include_obligations,
                            false,
                            m,
                        )
                    })
                    .map(|(name, t)| format!("{name} at attempt {t}"))
                    .unwrap_or_else(|| "a detection criterion".to_string());
                return Err(format!(
                    "fault: detection already fires unfaulted ({by}) within depth {depth} (refused by name; a detector that fires without a fault cannot attribute detection)"
                ));
            }
            Some(false) => {}
            None => baseline = FaultBaseline::Unknown,
        }
    }

    // Campaign injection cycles default to every cycle.
    let mut gen_options = options.clone();
    if gen_options.injection_cycles.is_empty() {
        gen_options.injection_cycles = (0..depth).collect();
    }
    let (faults, generated) = generate_all_mode_capped(ts, &gen_options, false, options.max_faults);
    let truncated = options.max_faults.is_some_and(|cap| generated > cap);

    let mut legs = Vec::new();
    for fault in &faults {
        legs.push(discharge_fault(ts, fault, &criteria, depth, options, cfg)?);
    }

    Ok(FaultReport {
        name: ts.name.clone(),
        depth,
        baseline,
        baseline_results,
        assumptions: criteria.assumption_names.clone(),
        ignored_covers: criteria.ignored_covers.clone(),
        correctness: correctness_names,
        detection: detection_names,
        excluded: fault_exclusions(ts),
        generated,
        truncated,
        legs,
    })
}

fn discharge_fault(
    golden: &TransitionSystem,
    fault: &Fault,
    criteria: &Criteria,
    depth: usize,
    options: &FaultOptions,
    cfg: &SolverConfig,
) -> Result<FaultLeg, String> {
    let ts = &fault.ts;
    let mut leg = FaultLeg {
        id: fault.id.clone(),
        kind: fault.kind,
        site: fault.site,
        site_name: fault.site_name.clone(),
        bit: fault.bit,
        bit_sites: fault.bit_sites.clone(),
        cycle: fault.cycle,
        description: fault.description.clone(),
        status: FaultStatus::Unknown,
        silent_results: Vec::new(),
        correctness_results: Vec::new(),
        detection_results: Vec::new(),
        equivalence_results: Vec::new(),
    };
    let build = |assert: Expr| query_with(ts, criteria, depth, assert);
    let correctness_bad = match bad_expr(
        ts,
        &criteria.correctness,
        depth,
        false,
        true,
        "correctness assertion",
    ) {
        Ok(e) => e,
        Err(e) => {
            leg.status = FaultStatus::Refused(e);
            return Ok(leg);
        }
    };
    let detection_bad = match bad_expr(
        ts,
        &criteria.detection,
        depth,
        options.include_obligations,
        false,
        "detection assertion",
    ) {
        Ok(e) => e,
        Err(e) => {
            leg.status = FaultStatus::Refused(e);
            return Ok(leg);
        }
    };
    // Silent corruption: correctness violated and detection
    // never fires on the same trace.
    let silent_assert = Expr::and(vec![correctness_bad.clone(), detection_bad.clone().not()]);
    let silent_query = match build(silent_assert) {
        Ok(q) => q,
        Err(e) => {
            leg.status = FaultStatus::Refused(e);
            return Ok(leg);
        }
    };
    leg.silent_results = cfg.check(&silent_query)?;
    match counted(cfg, &leg.silent_results) {
        Some(true) => {
            let hit = leg
                .silent_results
                .iter()
                .filter_map(|r| r.model())
                .find_map(|m| replay_hit(ts, &criteria.correctness, depth, false, true, m));
            leg.status = FaultStatus::SilentCorruption {
                by: hit.as_ref().map(|(n, _)| n.clone()),
                attempt: hit.map(|(_, t)| t),
            };
            return Ok(leg);
        }
        Some(false) => {}
        None => return Ok(leg),
    }
    // No silent trace: can correctness be violated at all
    // (then every such trace is detected)?
    let correctness_query = match build(correctness_bad) {
        Ok(q) => q,
        Err(e) => {
            leg.status = FaultStatus::Refused(e);
            return Ok(leg);
        }
    };
    leg.correctness_results = cfg.check(&correctness_query)?;
    match counted(cfg, &leg.correctness_results) {
        Some(true) => {
            let hit = leg
                .correctness_results
                .iter()
                .filter_map(|r| r.model())
                .find_map(|m| {
                    replay_hit(
                        ts,
                        &criteria.detection,
                        depth,
                        options.include_obligations,
                        false,
                        m,
                    )
                });
            leg.status = FaultStatus::Detected {
                by: hit.as_ref().map(|(n, _)| n.clone()),
                attempt: hit.map(|(_, t)| t),
            };
            return Ok(leg);
        }
        Some(false) => {}
        None => return Ok(leg),
    }
    // Correctness holds: does detection fire (contained)?
    if !criteria.detection.is_empty() || options.include_obligations {
        let detection_query = match build(detection_bad) {
            Ok(q) => q,
            Err(e) => {
                leg.status = FaultStatus::Refused(e);
                return Ok(leg);
            }
        };
        leg.detection_results = cfg.check(&detection_query)?;
        match counted(cfg, &leg.detection_results) {
            Some(true) => {
                let hit = leg
                    .detection_results
                    .iter()
                    .filter_map(|r| r.model())
                    .find_map(|m| {
                        replay_hit(
                            ts,
                            &criteria.detection,
                            depth,
                            options.include_obligations,
                            false,
                            m,
                        )
                    });
                leg.status = FaultStatus::Detected {
                    by: hit.as_ref().map(|(n, _)| n.clone()),
                    attempt: hit.map(|(_, t)| t),
                };
                return Ok(leg);
            }
            Some(false) => {}
            None => return Ok(leg),
        }
    }
    // Neither: masked or tolerated by divergence miter.
    if !options.classify_masked {
        leg.status = FaultStatus::Tolerated;
        return Ok(leg);
    }
    match divergence_query(golden, ts, criteria, depth) {
        Ok(q) => {
            leg.equivalence_results = cfg.check(&q)?;
            leg.status = match counted(cfg, &leg.equivalence_results) {
                Some(true) => FaultStatus::Tolerated,
                Some(false) => FaultStatus::Masked,
                None => FaultStatus::Unknown,
            };
        }
        Err(e) => leg.status = FaultStatus::Refused(e),
    }
    Ok(leg)
}

/// Bounded formal fault campaign under the environment
/// solver configuration, default options.
pub fn check_fault_campaign(
    ts: &TransitionSystem,
    correctness: &[NamedProp],
    detection: &[NamedProp],
    depth: usize,
) -> Result<FaultReport, String> {
    let cfg = SolverConfig::from_env()?;
    check_fault_campaign_with(
        ts,
        correctness,
        detection,
        depth,
        &FaultOptions::default(),
        &cfg,
    )
}

// ---------------------------------------------------------------------------
// Unbounded (all-lengths) fault campaign (2026-12-30).
//
// The bounded campaign above answers within a depth:
// masked/tolerated are within-depth statements and a
// transient fault is injected at named cycles. The
// unbounded route discharges the classification over
// every length by IC3 safety over a history-monitor
// augmentation (`crate::history_monitor`): correctness
// attempts decided false and detection attempts decided
// true (plus included obligations) become latched state
// events, assumptions become tick constraints, and each
// classification leg is an IC3 proof or a concretely
// replayed counterexample prefix. Transient faults with
// no named injection cycles inject at *any* cycle (a
// nondeterministic selector input chooses the single flip
// cycle, or never); named injection cycles keep the
// fixed-cycle fault systems.
//
// Detection semantics, named precisely because they
// differ from the bounded route: unbounded detection
// must fire no later than the correctness violation
// (same cycle counts). The bounded route also credits
// detection that fires after the violation but within
// the depth; over all lengths that is a liveness
// statement ("detection eventually"), not safety, so
// this route reports a correctness violation reached
// with no detection up to that cycle as
// silent-corruption -- detection before corruption is
// the signoff shape. Masked/tolerated additionally
// require correctness proven at every cycle and
// detection proven never to fire, then split by an
// unbounded divergence product against golden.
//
// Boundaries, named: liveness criteria refuse (ranking /
// Büchi discharge liveness); `expect` criteria refuse
// (a cycle-0 attempt is finite -- the bounded campaign
// discharges it exactly); IC3 caps / solver Unknowns
// report Unknown with the reason named, never a
// classification; the baseline must prove correctness
// and no detection over all lengths for a
// non-provisional campaign, a baseline counterexample
// refuses by name, a baseline Unknown is provisional.

use crate::history_monitor::{
    augment, compile_attempt, divergence_predicates, divergence_product, MonitorEvent,
};
use crate::ic3::{prove_safety_ic3_with, Ic3Options, Ic3Report, Ic3Verdict};

/// Classification of one fault over all lengths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnboundedFaultStatus {
    /// No observable divergence from golden at any cycle
    /// (IC3-proven), correctness holds, detection never
    /// fires.
    Masked,
    /// Diverges at some cycle, but correctness holds at
    /// every cycle and detection never fires (both
    /// IC3-proven).
    Tolerated,
    /// Detection fires no later than any correctness
    /// violation (IC3-proven), and detection or a
    /// contained violation is reachable. `by`/`attempt`
    /// name the replayed witness criterion.
    Detected {
        by: Option<String>,
        attempt: Option<usize>,
    },
    /// A legal trace reaches a correctness violation with
    /// no detection firing up to that cycle (IC3
    /// counterexample, replayed concretely).
    SilentCorruption {
        by: Option<String>,
        attempt: Option<usize>,
    },
    /// A discharge leg was Unknown, reason named. Never a
    /// classification.
    Unknown(String),
    /// Refused by name (criterion window, ...).
    Refused(String),
}

impl UnboundedFaultStatus {
    pub fn name(&self) -> &'static str {
        match self {
            UnboundedFaultStatus::Masked => "masked",
            UnboundedFaultStatus::Tolerated => "tolerated",
            UnboundedFaultStatus::Detected { .. } => "detected",
            UnboundedFaultStatus::SilentCorruption { .. } => "silent-corruption",
            UnboundedFaultStatus::Unknown(_) => "unknown",
            UnboundedFaultStatus::Refused(_) => "refused",
        }
    }
}

/// One fault discharged over all lengths.
#[derive(Clone, Debug)]
pub struct UnboundedFaultLeg {
    pub id: String,
    pub kind: FaultKind,
    pub site: FaultSiteKind,
    pub site_name: String,
    pub bit: u32,
    /// Every faulted bit site (multi-bit faults list all).
    pub bit_sites: Vec<FaultBit>,
    /// Injection cycle for fixed-cycle transient faults;
    /// None for permanent and any-cycle transient faults.
    pub cycle: Option<usize>,
    pub description: String,
    pub status: UnboundedFaultStatus,
    /// Final-verification solver legs of the IC3 proofs
    /// behind the verdict.
    pub results: Vec<SolverResult>,
    /// IC3 verdict summaries behind the classification.
    pub notes: Vec<String>,
}

/// Baseline discharge state, all lengths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnboundedFaultBaseline {
    /// Correctness holds and detection never fires at any
    /// cycle (IC3-proven).
    CleanProven,
    Unknown,
}

impl UnboundedFaultBaseline {
    pub fn name(&self) -> &'static str {
        match self {
            UnboundedFaultBaseline::CleanProven => "clean-proven",
            UnboundedFaultBaseline::Unknown => "unknown",
        }
    }
}

/// Unbounded campaign report.
#[derive(Clone, Debug)]
pub struct UnboundedFaultReport {
    pub name: String,
    pub baseline: UnboundedFaultBaseline,
    pub baseline_notes: Vec<String>,
    pub assumptions: Vec<String>,
    pub ignored_covers: Vec<String>,
    pub correctness: Vec<String>,
    pub detection: Vec<String>,
    pub excluded: Vec<FaultExclusion>,
    pub generated: usize,
    pub truncated: bool,
    pub legs: Vec<UnboundedFaultLeg>,
}

impl UnboundedFaultReport {
    fn count(&self, f: impl Fn(&UnboundedFaultStatus) -> bool) -> usize {
        self.legs.iter().filter(|l| f(&l.status)).count()
    }
    pub fn masked(&self) -> usize {
        self.count(|s| matches!(s, UnboundedFaultStatus::Masked))
    }
    pub fn tolerated(&self) -> usize {
        self.count(|s| matches!(s, UnboundedFaultStatus::Tolerated))
    }
    pub fn detected(&self) -> usize {
        self.count(|s| matches!(s, UnboundedFaultStatus::Detected { .. }))
    }
    pub fn silent(&self) -> usize {
        self.count(|s| matches!(s, UnboundedFaultStatus::SilentCorruption { .. }))
    }
    pub fn unknown(&self) -> usize {
        self.count(|s| matches!(s, UnboundedFaultStatus::Unknown(_)))
    }
    pub fn refused(&self) -> usize {
        self.count(|s| matches!(s, UnboundedFaultStatus::Refused(_)))
    }
    /// (masked + tolerated + detected) / classified,
    /// where classified excludes unknown/refused.
    pub fn coverage(&self) -> Option<f64> {
        let classified = self.masked() + self.tolerated() + self.detected() + self.silent();
        if classified == 0 {
            None
        } else {
            Some((self.masked() + self.tolerated() + self.detected()) as f64 / classified as f64)
        }
    }
    pub fn summary(&self) -> String {
        format!(
            "unbounded fault campaign {}: {} faults ({} generated{}), masked {}, tolerated {}, detected {}, silent {}, unknown {}, refused {}, coverage {}, baseline {}",
            self.name,
            self.legs.len(),
            self.generated,
            if self.truncated { ", truncated by cap" } else { "" },
            self.masked(),
            self.tolerated(),
            self.detected(),
            self.silent(),
            self.unknown(),
            self.refused(),
            match self.coverage() {
                Some(c) => format!("{:.1}%", c * 100.0),
                None => "n/a".to_string(),
            },
            self.baseline.name(),
        )
    }
    pub fn render(&self) -> String {
        let mut s = self.summary();
        s.push('\n');
        for e in &self.excluded {
            s.push_str(&format!(
                "  [excluded] {} {}: {}\n",
                e.site.name(),
                e.site_name,
                e.reason
            ));
        }
        for leg in &self.legs {
            s.push_str(&format!("  [{}] {}", leg.status.name(), leg.description));
            match &leg.status {
                UnboundedFaultStatus::Detected {
                    by: Some(by),
                    attempt,
                }
                | UnboundedFaultStatus::SilentCorruption {
                    by: Some(by),
                    attempt,
                } => {
                    s.push_str(&format!(" ({by}"));
                    if let Some(t) = attempt {
                        s.push_str(&format!(", attempt {t}"));
                    }
                    s.push(')');
                }
                UnboundedFaultStatus::Unknown(e) | UnboundedFaultStatus::Refused(e) => {
                    s.push_str(&format!(" ({e})"));
                }
                _ => {}
            }
            s.push('\n');
        }
        s
    }
}

/// Generate faults for the unbounded campaign: transient
/// faults inject at any cycle unless
/// `options.injection_cycles` names fixed cycles.
pub fn generate_faults_unbounded(ts: &TransitionSystem, options: &FaultOptions) -> Vec<Fault> {
    let any_cycle = options.injection_cycles.is_empty();
    generate_all_mode_capped(ts, options, any_cycle, options.max_faults).0
}

fn ic3_results(report: &Ic3Report) -> Vec<SolverResult> {
    report
        .final_obligations
        .iter()
        .flat_map(|o| o.results.iter().cloned())
        .collect()
}

/// Monitored correctness/detection query for one system.
/// Returns the monitored system, the correctness `bad`
/// expression (any correctness latch), and the detection
/// expression (any detection latch; `false` when there is
/// no detection criterion).
fn fault_monitor(
    ts: &TransitionSystem,
    criteria: &Criteria,
    include_obligations: bool,
) -> Result<(TransitionSystem, Expr, Expr), String> {
    let mut assumptions = Vec::new();
    for (name, a) in criteria
        .assumption_names
        .iter()
        .zip(criteria.assumptions.iter())
    {
        assumptions.push(compile_attempt(
            ts,
            a,
            false,
            &format!("fault: assumption {name}"),
        )?);
    }
    let mut events = Vec::new();
    let mut corr_latches = Vec::new();
    for (name, prop, expect) in &criteria.correctness {
        if *expect {
            return Err(format!(
                "fault: correctness assertion {name} is an expect (refused by name on the unbounded route; a cycle-0 attempt is finite -- use the bounded campaign)"
            ));
        }
        let mut attempt = compile_attempt(
            ts,
            prop,
            false,
            &format!("fault: correctness assertion {name}"),
        )?;
        attempt.expr = attempt.expr.not();
        corr_latches.push(events.len());
        events.push(MonitorEvent::Attempt(attempt));
    }
    let mut det_latches = Vec::new();
    for (name, prop, expect) in &criteria.detection {
        if *expect {
            return Err(format!(
                "fault: detection assertion {name} is an expect (refused by name on the unbounded route; a cycle-0 attempt is finite -- use the bounded campaign)"
            ));
        }
        let attempt = compile_attempt(
            ts,
            prop,
            true,
            &format!("fault: detection assertion {name}"),
        )?;
        det_latches.push(events.len());
        events.push(MonitorEvent::Attempt(attempt));
    }
    if include_obligations && !ts.obligations.is_empty() {
        det_latches.push(events.len());
        events.push(MonitorEvent::OneTick(Expr::or(
            ts.obligations.iter().map(|(_, e)| e.clone()).collect(),
        )));
    }
    let monitored = augment(ts, &assumptions, &events, "fault")?;
    let latch_or = |idxs: &[usize]| {
        Expr::or(
            idxs.iter()
                .map(|i| Expr::bool_var(monitored.latches[*i].clone()))
                .collect(),
        )
    };
    Ok((
        monitored.ts,
        latch_or(&corr_latches),
        latch_or(&det_latches),
    ))
}

fn replay_ic3_hit(
    ts: &TransitionSystem,
    set: &[(String, Prop, bool)],
    obligations: bool,
    negate: bool,
    report: &Ic3Report,
) -> Option<(String, usize)> {
    let Ic3Verdict::Counterexample(cex) = &report.verdict else {
        return None;
    };
    let depth = cex.inputs.len();
    if depth == 0 {
        return None;
    }
    let mut model = BTreeMap::new();
    for (t, row) in cex.inputs.iter().enumerate() {
        for (n, v) in row {
            model.insert(format!("{n}@{t}"), *v);
        }
    }
    replay_hit(ts, set, depth, obligations, negate, &model)
}

/// Unbounded formal fault campaign under explicit IC3
/// options (caps, predicates, solver policy).
/// Correctness assertions must hold; detection assertions
/// are firing conditions that must fire no later than any
/// correctness violation. Covers are named as ignored.
/// Refuses by name when the baseline violates correctness
/// or fires detection at some cycle, when there is no
/// correctness criterion, or when a criterion/assumption
/// is liveness or an `expect`.
pub fn check_fault_campaign_unbounded_with(
    ts: &TransitionSystem,
    correctness: &[NamedProp],
    detection: &[NamedProp],
    options: &FaultOptions,
    ic3: &Ic3Options,
) -> Result<UnboundedFaultReport, String> {
    validate_fault_options(options)?;
    let criteria = split_blocks(correctness, detection)?;
    if criteria.correctness.is_empty() {
        return Err(
            "fault: no correctness criterion (refused by name; give at least one assert statement in the correctness block)"
                .into(),
        );
    }
    let correctness_names: Vec<String> = criteria
        .correctness
        .iter()
        .map(|(n, _, _)| n.clone())
        .collect();
    let mut detection_names: Vec<String> = criteria
        .detection
        .iter()
        .map(|(n, _, _)| n.clone())
        .collect();
    if options.include_obligations {
        detection_names.extend(
            ts.obligation_classes()
                .iter()
                .map(|c| format!("obligation:{c}")),
        );
    }

    // Baseline first: violated correctness or firing
    // detection unfaulted makes attribution meaningless.
    let (baseline_ts, baseline_corr, baseline_det) =
        fault_monitor(ts, &criteria, options.include_obligations)?;
    let mut baseline = UnboundedFaultBaseline::CleanProven;
    let mut baseline_notes = Vec::new();
    let corr_report = prove_safety_ic3_with(&baseline_ts, &baseline_corr, ic3)?;
    baseline_notes.push(format!("baseline correctness: {}", corr_report.summary()));
    match &corr_report.verdict {
        Ic3Verdict::Counterexample(_) => {
            let by = replay_ic3_hit(ts, &criteria.correctness, false, true, &corr_report)
                .map(|(name, t)| format!("{name} at attempt {t}"))
                .unwrap_or_else(|| "a correctness assertion".to_string());
            return Err(format!(
                "fault: baseline design already violates {by} (refused by name; fix the design or the assertion before injecting faults)"
            ));
        }
        Ic3Verdict::Proven => {}
        Ic3Verdict::Unknown(_) => baseline = UnboundedFaultBaseline::Unknown,
    }
    if !detection_names.is_empty() {
        let det_report = prove_safety_ic3_with(&baseline_ts, &baseline_det, ic3)?;
        baseline_notes.push(format!("baseline detection: {}", det_report.summary()));
        match &det_report.verdict {
            Ic3Verdict::Counterexample(_) => {
                let by = replay_ic3_hit(
                    ts,
                    &criteria.detection,
                    options.include_obligations,
                    false,
                    &det_report,
                )
                .map(|(name, t)| format!("{name} at attempt {t}"))
                .unwrap_or_else(|| "a detection criterion".to_string());
                return Err(format!(
                    "fault: detection already fires unfaulted ({by}) (refused by name; a detector that fires without a fault cannot attribute detection)"
                ));
            }
            Ic3Verdict::Proven => {}
            Ic3Verdict::Unknown(_) => baseline = UnboundedFaultBaseline::Unknown,
        }
    }

    let any_cycle = options.injection_cycles.is_empty();
    let (faults, generated) = generate_all_mode_capped(ts, options, any_cycle, options.max_faults);
    let truncated = options.max_faults.is_some_and(|cap| generated > cap);

    // Assumptions compiled on golden, for the divergence
    // product (bounded route: same side).
    let product_assumptions: Result<Vec<_>, String> = criteria
        .assumption_names
        .iter()
        .zip(criteria.assumptions.iter())
        .map(|(name, a)| compile_attempt(ts, a, false, &format!("fault: assumption {name}")))
        .collect();
    let product_assumptions = product_assumptions?;

    let mut legs = Vec::new();
    for fault in &faults {
        legs.push(discharge_fault_unbounded(
            ts,
            fault,
            &criteria,
            options,
            ic3,
            &product_assumptions,
        )?);
    }

    Ok(UnboundedFaultReport {
        name: ts.name.clone(),
        baseline,
        baseline_notes,
        assumptions: criteria.assumption_names.clone(),
        ignored_covers: criteria.ignored_covers.clone(),
        correctness: correctness_names,
        detection: detection_names,
        excluded: fault_exclusions(ts),
        generated,
        truncated,
        legs,
    })
}

fn discharge_fault_unbounded(
    golden: &TransitionSystem,
    fault: &Fault,
    criteria: &Criteria,
    options: &FaultOptions,
    ic3: &Ic3Options,
    product_assumptions: &[crate::history_monitor::CompiledAttempt],
) -> Result<UnboundedFaultLeg, String> {
    let ts = &fault.ts;
    let mut leg = UnboundedFaultLeg {
        id: fault.id.clone(),
        kind: fault.kind,
        site: fault.site,
        site_name: fault.site_name.clone(),
        bit: fault.bit,
        bit_sites: fault.bit_sites.clone(),
        cycle: fault.cycle,
        description: fault.description.clone(),
        status: UnboundedFaultStatus::Unknown("not discharged".into()),
        results: Vec::new(),
        notes: Vec::new(),
    };
    let (monitored_ts, corr_bad, det_bad) =
        match fault_monitor(ts, criteria, options.include_obligations) {
            Ok(m) => m,
            Err(e) => {
                leg.status = UnboundedFaultStatus::Refused(e);
                return Ok(leg);
            }
        };
    // Silent corruption: correctness violated with no
    // detection up to that cycle.
    let silent_bad = Expr::and(vec![corr_bad.clone(), det_bad.clone().not()]);
    let silent = prove_safety_ic3_with(&monitored_ts, &silent_bad, ic3)?;
    leg.results.extend(ic3_results(&silent));
    leg.notes.push(format!("silent: {}", silent.summary()));
    match &silent.verdict {
        Ic3Verdict::Counterexample(_) => {
            let hit = replay_ic3_hit(ts, &criteria.correctness, false, true, &silent);
            leg.status = UnboundedFaultStatus::SilentCorruption {
                by: hit.as_ref().map(|(n, _)| n.clone()),
                attempt: hit.map(|(_, t)| t),
            };
            return Ok(leg);
        }
        Ic3Verdict::Proven => {}
        Ic3Verdict::Unknown(reason) => {
            leg.status = UnboundedFaultStatus::Unknown(format!(
                "silent-corruption discharge unknown: {reason}"
            ));
            return Ok(leg);
        }
    }
    // No silent trace: can correctness be violated at all
    // (then detection fired no later than the violation)?
    let corr = prove_safety_ic3_with(&monitored_ts, &corr_bad, ic3)?;
    leg.results.extend(ic3_results(&corr));
    leg.notes.push(format!("correctness: {}", corr.summary()));
    match &corr.verdict {
        Ic3Verdict::Counterexample(_) => {
            let hit = replay_ic3_hit(
                ts,
                &criteria.detection,
                options.include_obligations,
                false,
                &corr,
            );
            leg.status = UnboundedFaultStatus::Detected {
                by: hit.as_ref().map(|(n, _)| n.clone()),
                attempt: hit.map(|(_, t)| t),
            };
            return Ok(leg);
        }
        Ic3Verdict::Proven => {}
        Ic3Verdict::Unknown(reason) => {
            leg.status =
                UnboundedFaultStatus::Unknown(format!("correctness discharge unknown: {reason}"));
            return Ok(leg);
        }
    }
    // Correctness holds at every cycle: does detection
    // fire (contained)?
    let has_detection = !criteria.detection.is_empty()
        || (options.include_obligations && !ts.obligations.is_empty());
    if has_detection {
        let det = prove_safety_ic3_with(&monitored_ts, &det_bad, ic3)?;
        leg.results.extend(ic3_results(&det));
        leg.notes.push(format!("detection: {}", det.summary()));
        match &det.verdict {
            Ic3Verdict::Counterexample(_) => {
                let hit = replay_ic3_hit(
                    ts,
                    &criteria.detection,
                    options.include_obligations,
                    false,
                    &det,
                );
                leg.status = UnboundedFaultStatus::Detected {
                    by: hit.as_ref().map(|(n, _)| n.clone()),
                    attempt: hit.map(|(_, t)| t),
                };
                return Ok(leg);
            }
            Ic3Verdict::Proven => {}
            Ic3Verdict::Unknown(reason) => {
                leg.status =
                    UnboundedFaultStatus::Unknown(format!("detection discharge unknown: {reason}"));
                return Ok(leg);
            }
        }
    }
    // Neither: masked or tolerated by divergence product.
    if !options.classify_masked {
        leg.status = UnboundedFaultStatus::Tolerated;
        leg.notes
            .push("masked classification off: divergence unclassified".into());
        return Ok(leg);
    }
    match divergence_product(golden, ts, "fault_", product_assumptions, "fault") {
        Err(e) => leg.status = UnboundedFaultStatus::Refused(e),
        Ok(product) => {
            let bad = Expr::bool_var(product.latches[0].clone());
            let mut product_ic3 = ic3.clone();
            product_ic3
                .predicates
                .extend(divergence_predicates(golden, ts, "fault_"));
            let report = prove_safety_ic3_with(&product.ts, &bad, &product_ic3)?;
            leg.results.extend(ic3_results(&report));
            leg.notes.push(format!("divergence: {}", report.summary()));
            leg.status = match &report.verdict {
                Ic3Verdict::Counterexample(_) => UnboundedFaultStatus::Tolerated,
                Ic3Verdict::Proven => UnboundedFaultStatus::Masked,
                Ic3Verdict::Unknown(reason) => {
                    UnboundedFaultStatus::Unknown(format!("divergence discharge unknown: {reason}"))
                }
            };
        }
    }
    Ok(leg)
}

/// Unbounded formal fault campaign under the environment
/// solver configuration, default options.
pub fn check_fault_campaign_unbounded(
    ts: &TransitionSystem,
    correctness: &[NamedProp],
    detection: &[NamedProp],
) -> Result<UnboundedFaultReport, String> {
    let mut ic3 = Ic3Options::default();
    ic3.solver = SolverConfig::from_env()?;
    check_fault_campaign_unbounded_with(ts, correctness, detection, &FaultOptions::default(), &ic3)
}
