//! Functional coverage: the Ratchet-native equivalent of
//! SystemVerilog covergroups — coverpoints over property
//! leaves, bins (ranges/values), ignore_bins, illegal_bins,
//! crosses (with ignore/illegal combinations), collection over
//! campaign traces, reporting, and cover-directed generation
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
use crate::smt::Expr;
use crate::ts::TransitionSystem;
use std::collections::BTreeMap;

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

#[derive(Clone, Debug, Default)]
pub struct CoverReport {
    pub samples: u64,
    /// (name, hit, total, weighted pct contribution name)
    pub points: Vec<(String, usize, usize)>,
    pub crosses: Vec<(String, usize, usize)>,
    pub hit: usize,
    pub total: usize,
    /// Weight-averaged coverage percent (SV covergroup
    /// `get_coverage` shape).
    pub weighted_pct: f64,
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
        for (name, hit, total) in &self.points {
            s.push_str(&format!("  coverpoint {name}: {hit}/{total}\n"));
        }
        for (name, hit, total) in &self.crosses {
            s.push_str(&format!("  cross {name}: {hit}/{total}\n"));
        }
        s
    }
}

/// One uncovered bin/combination as a directed-generation
/// target: a hard constraint over one tick's leaf expressions.
#[derive(Clone, Debug)]
pub struct CoverTarget {
    pub label: String,
    pub expr: Expr,
}

pub struct Covergroup {
    pub name: String,
    points: Vec<Coverpoint>,
    crosses: Vec<Cross>,
    point_hits: BTreeMap<String, BTreeMap<String, u64>>,
    cross_hits: BTreeMap<String, BTreeMap<Vec<String>, u64>>,
    pub samples: u64,
    pub illegal_hits: u64,
}

impl Covergroup {
    pub fn new(name: &str) -> Covergroup {
        Covergroup {
            name: name.into(),
            points: Vec::new(),
            crosses: Vec::new(),
            point_hits: BTreeMap::new(),
            cross_hits: BTreeMap::new(),
            samples: 0,
            illegal_hits: 0,
        }
    }
    pub fn add_point(&mut self, p: Coverpoint) -> Res<()> {
        p.validate()?;
        if self.points.iter().any(|x| x.name == p.name) {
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
        Ok(())
    }

    /// Sample one cycle's leaf row. Illegal bin/combination
    /// hits are named errors (and counted in `illegal_hits`).
    pub fn sample(&mut self, row: &BTreeMap<String, u128>) -> Res<()> {
        self.samples += 1;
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
        Ok(())
    }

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
        let mut report = CoverReport {
            samples: self.samples,
            ..Default::default()
        };
        let mut weighted_sum = 0.0;
        let mut weight_total = 0.0;
        for p in &self.points {
            let hit = self.point_hits[&p.name].len();
            let total = p.bins.len();
            report.points.push((p.name.clone(), hit, total));
            report.hit += hit;
            report.total += total;
            weighted_sum += p.weight as f64 * hit as f64 / total as f64;
            weight_total += p.weight as f64;
        }
        for c in &self.crosses {
            let hit = self.cross_hits[&c.name].len();
            let total = self.cross_total(c);
            report.crosses.push((c.name.clone(), hit, total));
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

    fn bin_expr(&self, ts: &TransitionSystem, point: &Coverpoint, bin: &Bin) -> Expr {
        let leaf = ts.leaves[&point.leaf].clone();
        // Compare in the leaf's sort; Bool leaves are 0/1.
        let sort = leaf.sort();
        let lit = |v: u128| match sort {
            crate::smt::Sort::Bool => Expr::Bool(v != 0),
            crate::smt::Sort::Bv(w) => Expr::bv(v, w),
            crate::smt::Sort::Int => Expr::int(v as i128),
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
        self.validate(ts)?;
        let mut out = Vec::new();
        for p in &self.points {
            for bin in &p.bins {
                if !self.point_hits[&p.name].contains_key(&bin.name) {
                    out.push(CoverTarget {
                        label: format!("{}.{}", p.name, bin.name),
                        expr: self.bin_expr(ts, p, bin),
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
                        self.bin_expr(ts, point, bin)
                    })
                    .collect();
                out.push(CoverTarget {
                    label: format!("{}[{}]", c.name, names.join(",")),
                    expr: Expr::and(exprs),
                });
            }
        }
        Ok(out)
    }
}
