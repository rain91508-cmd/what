//! Constrained-random generation (CRG): the Ratchet-native
//! equivalent of SystemVerilog `rand`/`constraint`/`randomize()`
//! over the formal layer's transition systems and over plain
//! named variables. See docs/FORMAL_CRG.md for the feature
//! ledger, measured latency/bias, and named refusals.
//!
//! Sampling algorithm (honest limit, measured in G1): draw a
//! seeded random proposal for every `rand` variable (uniform in
//! its domain, `dist`-weighted, or the next `randc` permutation
//! element), assert each proposal pin behind a boolean indicator,
//! and `check-sat-assuming` all indicators in one incremental
//! solver session. On UNSAT, drop one assumption from the unsat
//! core (proposal pins before soft constraints, lower
//! `solve_before` priority first, seeded tie-break) and retry.
//! The result always satisfies every hard constraint; it is
//! *not* uniform over the legal space — SMT sampling is
//! corner-biased, and `dist` fidelity is best-effort/measured.
//! Every sample is re-checked with the concrete evaluator
//! before it is returned (legality self-check); a sample that
//! fails it is a named error, never silently delivered.
//!
//! Solver discipline (vendored-seed patch): one solver, z3,
//! through the `env.smt_eval` host bridge (docs/z3.md); no
//! subprocess, no solver binding, no cvc5 fallback, and no
//! two-solver agreement claim. Its unsat cores drive
//! pin-dropping; legality is proven per sample by the
//! concrete evaluator. Solver absence is a named error here
//! (tests gate with `solver_gate` skip lines as in C1).

use crate::prop::Prop;
use crate::smt::{smt_name, Expr, Query, Solver, Sort};
use crate::solver::{EngineConfig, EngineKind, QueryNeeds, SolverConfig};
use crate::ts::{TransitionSystem, Var};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub enum CrgError {
    /// Hard constraints are contradictory (named, with the
    /// constraint names in scope). Never a hang or a crash.
    Unsat(String),
    /// A form outside the supported surface, refused by name.
    Refused(String),
    /// Solver absent / unknown / protocol failure.
    Solver(String),
    /// Concrete legality self-check failed (planted-illegal
    /// path or encoder/solver bug): the sample is withheld.
    Illegal(String),
}

impl std::fmt::Display for CrgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CrgError::Unsat(s) => write!(f, "CRG UNSAT: {s}"),
            CrgError::Refused(s) => write!(f, "CRG refused: {s}"),
            CrgError::Solver(s) => write!(f, "CRG solver: {s}"),
            CrgError::Illegal(s) => write!(f, "CRG illegal sample withheld: {s}"),
        }
    }
}
impl std::error::Error for CrgError {}

type Res<T> = Result<T, CrgError>;

/// Deterministic seeded RNG (SplitMix64). Same seed + same
/// constraint set + same solver = bit-exact campaign replay.
#[derive(Clone, Debug)]
pub struct Rng(pub u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x9e37_79b9_7f4a_7c15)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        assert!(n > 0);
        // Rejection sampling: no modulo bias.
        let zone = u64::MAX - (u64::MAX % n);
        loop {
            let v = self.next_u64();
            if v < zone {
                return v % n;
            }
        }
    }
    /// Uniform in `lo..=hi` (inclusive), u128 domain.
    pub fn range(&mut self, lo: u128, hi: u128) -> u128 {
        assert!(lo <= hi);
        if lo == 0 && hi == u128::MAX {
            return ((self.next_u64() as u128) << 64) | self.next_u64() as u128;
        }
        let span = hi - lo; // < u128::MAX here
        if span < u64::MAX as u128 {
            return lo + self.below(span as u64 + 1) as u128;
        }
        // Wide span: masked rejection.
        let bits = 128 - span.leading_zeros();
        let mask = if bits >= 128 {
            u128::MAX
        } else {
            (1u128 << bits) - 1
        };
        loop {
            let v = (((self.next_u64() as u128) << 64) | self.next_u64() as u128) & mask;
            if v <= span {
                return lo + v;
            }
        }
    }
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i as u64 + 1) as usize;
            v.swap(i, j);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RandKind {
    Rand,
    /// SV `randc`: cycle through a shuffled permutation of the
    /// domain without repetition until exhausted, then reshuffle
    /// (avoiding an immediate repeat across the boundary).
    Randc,
}

/// One randomizable variable with an inclusive proposal domain.
/// The domain bounds the *proposal*; hard constraints may narrow
/// the legal space further (pins outside it are dropped).
#[derive(Clone, Debug)]
pub struct RandVar {
    pub name: String,
    pub sort: Sort,
    pub lo: u128,
    pub hi: u128,
    pub kind: RandKind,
}

impl RandVar {
    pub fn bool(name: &str) -> RandVar {
        RandVar {
            name: name.into(),
            sort: Sort::Bool,
            lo: 0,
            hi: 1,
            kind: RandKind::Rand,
        }
    }
    pub fn bv(name: &str, width: u32) -> RandVar {
        let hi = if width >= 128 {
            u128::MAX
        } else {
            (1u128 << width) - 1
        };
        RandVar {
            name: name.into(),
            sort: Sort::Bv(width),
            lo: 0,
            hi,
            kind: RandKind::Rand,
        }
    }
    pub fn bv_range(name: &str, width: u32, lo: u128, hi: u128) -> RandVar {
        RandVar {
            name: name.into(),
            sort: Sort::Bv(width),
            lo,
            hi,
            kind: RandKind::Rand,
        }
    }
    /// Int-sort (count-like) variable. Domain must be explicit
    /// and nonnegative: unbounded or negative Int `rand` is
    /// refused by name at `Randomizer` build time (signed rand
    /// is spelled as a BV width plus signed constraints).
    pub fn int_range(name: &str, lo: u128, hi: u128) -> RandVar {
        RandVar {
            name: name.into(),
            sort: Sort::Int,
            lo,
            hi,
            kind: RandKind::Rand,
        }
    }
    pub fn randc(mut self) -> RandVar {
        self.kind = RandKind::Randc;
        self
    }
    fn value_expr(&self, v: u128) -> Expr {
        match self.sort {
            Sort::Bool => Expr::Bool(v != 0),
            Sort::Bv(w) => Expr::bv(v, w),
            Sort::Int => Expr::int(v as i128),
            Sort::Data(name) => {
                panic!("rand variable of datatype sort `{name}` (named refusal; rand is scalar)")
            }
        }
    }
    fn var_expr(&self) -> Expr {
        Expr::var(self.name.clone(), self.sort)
    }
}

/// SV `dist`: weighted proposal ranges. `:=` weights are per
/// value, `:/` weights are split across the range. Fidelity is
/// best-effort: pin-dropping under hard constraints distorts it,
/// and the distortion is measured, not hidden.
#[derive(Clone, Debug)]
pub struct Dist {
    pub var: String,
    /// (lo, hi, weight, per_value)
    pub entries: Vec<(u128, u128, u64, bool)>,
}

impl Dist {
    pub fn new(var: &str) -> Dist {
        Dist {
            var: var.into(),
            entries: Vec::new(),
        }
    }
    /// `lo..=hi := weight` (weight per value).
    pub fn per_value(mut self, lo: u128, hi: u128, weight: u64) -> Dist {
        self.entries.push((lo, hi, weight, true));
        self
    }
    /// `lo..=hi :/ weight` (weight split across the range).
    pub fn split(mut self, lo: u128, hi: u128, weight: u64) -> Dist {
        self.entries.push((lo, hi, weight, false));
        self
    }
    fn draw(&self, rng: &mut Rng) -> u128 {
        // Effective weight per entry as f64-free rational:
        // scale per-value entries by range size, capped.
        let mut weights: Vec<u128> = Vec::new();
        let mut total: u128 = 0;
        for (lo, hi, w, per) in &self.entries {
            let size = hi - lo + 1;
            let eff = if *per {
                (*w as u128).saturating_mul(size.min(1_000_000))
            } else {
                *w as u128
            };
            weights.push(eff);
            total += eff;
        }
        let mut pick = rng.range(0, total - 1);
        for (i, (lo, hi, _, _)) in self.entries.iter().enumerate() {
            if pick < weights[i] {
                return rng.range(*lo, *hi);
            }
            pick -= weights[i];
        }
        unreachable!()
    }
}

/// SV soft constraint: satisfied whenever the hard constraints
/// allow it; dropped (lowest weight first) only under conflict.
#[derive(Clone, Debug)]
pub struct Soft {
    pub name: String,
    pub expr: Expr,
    pub weight: u64,
}

/// Constraint-expression helpers (the `constraint { ... }`
/// vocabulary over named variables).
pub fn cmp(var: &RandVar, op: &str, value: u128) -> Expr {
    let (a, b) = (var.var_expr(), var.value_expr(value));
    match op {
        "==" => Expr::eq(a, b),
        "!=" => Expr::eq(a, b).not(),
        "<" => Expr::ult(a, b),
        "<=" => Expr::ule(a, b),
        ">" => Expr::ugt(a, b),
        ">=" => Expr::uge(a, b),
        other => panic!("crg::cmp op {other}"),
    }
}

/// `var inside { [lo:hi], ... }`.
pub fn inside(var: &RandVar, ranges: &[(u128, u128)]) -> Expr {
    Expr::or(
        ranges
            .iter()
            .map(|(lo, hi)| Expr::and(vec![cmp(var, ">=", *lo), cmp(var, "<=", *hi)]))
            .collect(),
    )
}

/// SV implication constraint `a -> b`.
pub fn implies(a: Expr, b: Expr) -> Expr {
    Expr::implies(a, b)
}

// ---------- incremental solver session ----------

enum Check {
    Sat,
    Unsat(Vec<String>),
    Unknown(String),
}

/// One CRG solver session over the host bridge (vendored-seed
/// patch): upstream this is a persistent solver subprocess; in
/// the browser there is one shared z3 context behind
/// `env.smt_eval` (docs/z3.md), so the session instead keeps a
/// transcript of its declarations and base assertions and
/// replays `(reset)` + transcript + query per check/get call.
/// Push/pop are guest-side transcript truncation, so the
/// transcript stays bounded by the declaration block plus the
/// current sample's assertions; replay cost per query is linear
/// in that, which demo-scale constraint sets do not notice.
/// Isolation matches the subprocess: a session never sees
/// another session's or a discharge's declarations, and vice
/// versa. Single solver: z3 (its unsat cores drive
/// pin-dropping); there is no cvc5 fallback in the browser.
pub struct Session {
    pub solver_name: String,
    transcript: String,
    /// Transcript length at each open push, for pop truncation.
    stack: Vec<usize>,
    /// Last check-sat(-assuming) command, replayed before a
    /// get-value/get-unsat-core so the model/core it reads is
    /// the one that check produced.
    last_check: Option<String>,
    pending: Option<Res<String>>,
}

impl Session {
    pub fn open(solver: &Solver) -> Res<Session> {
        if solver.name != "z3" {
            return Err(CrgError::Solver(format!(
                "{}: not available in the WHAT browser seed \
                 (single-solver z3 via env.smt_eval; no {} engine) \
                 -- named refusal, sampling never fabricates a sample",
                solver.name, solver.name
            )));
        }
        Ok(Session {
            solver_name: solver.name.clone(),
            transcript: String::new(),
            stack: Vec::new(),
            last_check: None,
            pending: None,
        })
    }

    fn eval(&self, script: &str) -> Res<String> {
        crate::smt::host_smt_eval(script)
            .map_err(|e| CrgError::Solver(format!("{}: {e}", self.solver_name)))
    }

    fn send(&mut self, cmd: &str) -> Res<()> {
        let cmd = cmd.trim();
        if cmd.starts_with("(push") {
            self.stack.push(self.transcript.len());
            return Ok(());
        }
        if cmd.starts_with("(pop") {
            match self.stack.pop() {
                Some(len) => self.transcript.truncate(len),
                None => {
                    return Err(CrgError::Solver(
                        "CRG session pop without a matching push".into(),
                    ))
                }
            }
            self.last_check = None;
            return Ok(());
        }
        if cmd.starts_with("(exit") {
            self.transcript.clear();
            self.stack.clear();
            self.last_check = None;
            return Ok(());
        }
        if cmd.starts_with("(check-sat") {
            let script = format!("(reset)\n{}\n{cmd}\n", self.transcript);
            self.pending = Some(self.eval(&script).map(|r| r.trim().to_string()));
            self.last_check = Some(cmd.to_string());
            return Ok(());
        }
        if cmd.starts_with("(get-") {
            let mut script = format!("(reset)\n{}\n", self.transcript);
            if let Some(check) = &self.last_check {
                script.push_str(check);
                script.push('\n');
            }
            script.push_str(cmd);
            script.push('\n');
            self.pending = Some(self.eval(&script).map(|r| {
                // Drop the replayed check's sat/unsat/unknown
                // line; the response wanted is the get-* form.
                let r = r.trim();
                match r.split_once('\n') {
                    Some((first, rest))
                        if matches!(first.trim(), "sat" | "unsat" | "unknown") =>
                    {
                        rest.trim().to_string()
                    }
                    _ => r.to_string(),
                }
            }));
            return Ok(());
        }
        // Declaration/assertion block: transcript only, evaluated
        // as part of the next query's replay.
        self.transcript.push_str(cmd);
        self.transcript.push('\n');
        Ok(())
    }

    /// Read the response the last query command produced.
    fn read_response(&mut self) -> Res<String> {
        self.pending.take().unwrap_or_else(|| {
            Err(CrgError::Solver(format!(
                "{}: read with no pending query response",
                self.solver_name
            )))
        })
    }

    pub fn declare(&mut self, vars: &BTreeMap<String, Sort>) -> Res<()> {
        let has_int = vars.values().any(|s| *s == Sort::Int);
        let has_bv = vars.values().any(|s| matches!(s, Sort::Bv(_)));
        let logic = match (has_int, has_bv) {
            (true, true) => "QF_AUFBVLIA",
            (true, false) => "QF_LIA",
            _ => "QF_BV",
        };
        let mut s = format!("(set-logic {logic})\n");
        s.push_str("(set-option :produce-unsat-cores true)\n");
        s.push_str("(set-option :produce-models true)\n");
        if self.solver_name == "z3" {
            let secs: u64 = std::env::var("RATCHET_FORMAL_SOLVER_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30);
            s.push_str(&format!("(set-option :timeout {})\n", secs * 1000));
        }
        for (name, sort) in vars {
            s.push_str(&format!(
                "(declare-const {} {})\n",
                smt_name(name),
                sort.smt()
            ));
        }
        self.send(&s)
    }

    pub fn push(&mut self) -> Res<()> {
        self.send("(push 1)")
    }
    pub fn pop(&mut self) -> Res<()> {
        self.send("(pop 1)")
    }
    pub fn assert_expr(&mut self, e: &Expr) -> Res<()> {
        self.send(&format!("(assert {})", e.to_smt()))
    }

    fn check_assuming(&mut self, assumptions: &[String]) -> Res<Check> {
        if assumptions.is_empty() {
            self.send("(check-sat)")?;
        } else {
            let list: Vec<String> = assumptions.iter().map(|a| smt_name(a)).collect();
            self.send(&format!("(check-sat-assuming ({}))", list.join(" ")))?;
        }
        let resp = self.read_response()?;
        match resp.as_str() {
            "sat" => Ok(Check::Sat),
            "unsat" => {
                if assumptions.is_empty() {
                    return Ok(Check::Unsat(Vec::new()));
                }
                self.send("(get-unsat-core)")?;
                let core = self.read_response()?;
                if core.starts_with("(error") {
                    // Solver without usable cores: empty core
                    // drives the priority-drop fallback.
                    return Ok(Check::Unsat(Vec::new()));
                }
                Ok(Check::Unsat(parse_core(&core)))
            }
            other => Ok(Check::Unknown(other.to_string())),
        }
    }

    fn get_values(&mut self, names: &[String]) -> Res<BTreeMap<String, u128>> {
        let list: Vec<String> = names.iter().map(|n| smt_name(n)).collect();
        self.send(&format!("(get-value ({}))", list.join(" ")))?;
        let resp = self.read_response()?;
        if resp.starts_with("(error") {
            return Err(CrgError::Solver(format!("get-value: {resp}")));
        }
        Ok(parse_values(&resp))
    }
}

// No Drop impl (vendored-seed patch): the host context is
// reset by the next query's replay, so a dropped session
// leaves no subprocess to kill.

fn tokenize(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '(' | ')' => out.push(c.to_string()),
            '|' => {
                let mut tok = String::new();
                for c2 in chars.by_ref() {
                    if c2 == '|' {
                        break;
                    }
                    tok.push(c2);
                }
                out.push(tok);
            }
            c if c.is_whitespace() => {}
            c => {
                let mut tok = c.to_string();
                while let Some(&c2) = chars.peek() {
                    if c2.is_whitespace() || c2 == '(' || c2 == ')' {
                        break;
                    }
                    tok.push(c2);
                    chars.next();
                }
                out.push(tok);
            }
        }
    }
    out
}

fn parse_core(s: &str) -> Vec<String> {
    tokenize(s)
        .into_iter()
        .filter(|t| t != "(" && t != ")")
        .collect()
}

fn parse_values(s: &str) -> BTreeMap<String, u128> {
    let toks = tokenize(s);
    let mut out = BTreeMap::new();
    let mut i = 0;
    while i < toks.len() {
        // ( name value... )
        if toks[i] == "(" && i + 1 < toks.len() && toks[i + 1] != "(" {
            let name = toks[i + 1].clone();
            let mut j = i + 2;
            let value: Option<u128> = if j < toks.len() && toks[j] == "(" {
                // (_ bvN W) or (- N)
                if j + 2 < toks.len() && toks[j + 1] == "_" {
                    let v = toks[j + 2]
                        .strip_prefix("bv")
                        .and_then(|n| n.parse::<u128>().ok());
                    j += 5; // ( _ bvN W )
                    v
                } else if j + 2 < toks.len() && toks[j + 1] == "-" {
                    let v = toks[j + 2].parse::<i128>().ok().map(|n| (-n) as u128);
                    j += 4;
                    v
                } else {
                    None
                }
            } else if j < toks.len() {
                let v = match toks[j].as_str() {
                    "true" => Some(1),
                    "false" => Some(0),
                    t => t
                        .strip_prefix("#x")
                        .and_then(|h| u128::from_str_radix(h, 16).ok())
                        .or_else(|| {
                            t.strip_prefix("#b")
                                .and_then(|b| u128::from_str_radix(b, 2).ok())
                        })
                        .or_else(|| t.parse::<i128>().ok().map(|n| n as u128)),
                };
                j += 1;
                v
            } else {
                None
            };
            if let Some(v) = value {
                out.insert(name, v);
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    out
}

// ---------- randomizer ----------

#[derive(Clone, Debug, Default)]
pub struct SampleStats {
    pub samples: u64,
    pub solves: u64,
    pub pins_dropped: u64,
    pub soft_dropped: u64,
    pub total_time: Duration,
    pub last_time: Duration,
    pub last_solves: u64,
}

impl SampleStats {
    pub fn mean_ms(&self) -> f64 {
        if self.samples == 0 {
            0.0
        } else {
            self.total_time.as_secs_f64() * 1000.0 / self.samples as f64
        }
    }
}

/// The `randomize()` engine: rand variables + hard/soft/dist/
/// solve-before constraints + a seeded RNG + one incremental
/// solver session. Context variables/assertions let a campaign
/// pin the current concrete state and tick semantics around the
/// randomized inputs without redeclaring.
pub struct Randomizer {
    vars: Vec<RandVar>,
    hard: Vec<(String, Expr)>,
    soft: Vec<Soft>,
    dists: BTreeMap<String, Dist>,
    /// solve_before edges (a before b): a's pin outranks b's.
    solve_before: Vec<(String, String)>,
    context_vars: Vec<Var>,
    context_asserts: Vec<Expr>,
    /// Assertions asserted once at session open (tick semantics
    /// that do not change per sample), outside push/pop.
    base_asserts: Vec<(String, Expr)>,
    /// Measurement-only engine override (G1 per-engine spike).
    pub engine: Option<Solver>,
    /// Solver-selection config (formal layer Gate S). Default:
    /// read from the environment at session open; in the
    /// browser seed the only valid configuration is
    /// single-engine z3 (capability-probed through the host
    /// bridge), since legality is proven per sample by
    /// concrete self-check rather than pair agreement.
    pub solver_config: Option<SolverConfig>,
    rng: Rng,
    session: Option<Session>,
    declared: Option<BTreeMap<String, Sort>>,
    /// (vars, softs, context_vars, base) counts frozen at
    /// session open; reconfiguring afterwards is refused.
    frozen_counts: Option<(usize, usize, usize, usize)>,
    randc_remaining: BTreeMap<String, Vec<u128>>,
    randc_last: BTreeMap<String, u128>,
    /// G1 comparison mode: fresh session (transcript rebuilt
    /// from declarations) per sample instead of one
    /// incremental session.
    pub fresh_session_per_sample: bool,
    pub stats: SampleStats,
}

impl Randomizer {
    pub fn new(seed: u64) -> Randomizer {
        Randomizer {
            vars: Vec::new(),
            hard: Vec::new(),
            soft: Vec::new(),
            dists: BTreeMap::new(),
            solve_before: Vec::new(),
            context_vars: Vec::new(),
            context_asserts: Vec::new(),
            base_asserts: Vec::new(),
            engine: None,
            solver_config: None,
            rng: Rng::new(seed),
            session: None,
            declared: None,
            frozen_counts: None,
            randc_remaining: BTreeMap::new(),
            randc_last: BTreeMap::new(),
            fresh_session_per_sample: false,
            stats: SampleStats::default(),
        }
    }

    pub fn add_var(&mut self, v: RandVar) -> &mut Self {
        self.vars.push(v);
        self
    }
    pub fn add_hard(&mut self, name: &str, e: Expr) -> &mut Self {
        self.hard.push((name.into(), e));
        self
    }
    pub fn add_soft(&mut self, name: &str, e: Expr, weight: u64) -> &mut Self {
        self.soft.push(Soft {
            name: name.into(),
            expr: e,
            weight,
        });
        self
    }
    pub fn add_dist(&mut self, d: Dist) -> &mut Self {
        self.dists.insert(d.var.clone(), d);
        self
    }
    /// SV `solve a before b`.
    pub fn solve_before(&mut self, a: &str, b: &str) -> &mut Self {
        self.solve_before.push((a.into(), b.into()));
        self
    }
    pub fn add_context_var(&mut self, v: Var) -> &mut Self {
        self.context_vars.push(v);
        self
    }
    /// Replace the per-sample context assertions (concrete
    /// state, tick semantics, directed target). Free variables
    /// must already be declared (rand/context/constraint vars).
    pub fn add_base(&mut self, name: &str, e: Expr) -> &mut Self {
        self.base_asserts.push((name.into(), e));
        self
    }
    pub fn set_context(&mut self, asserts: Vec<Expr>) {
        self.context_asserts = asserts;
    }
    pub fn var(&self, name: &str) -> Option<&RandVar> {
        self.vars.iter().find(|v| v.name == name)
    }

    fn validate(&self) -> Res<()> {
        let mut seen = BTreeMap::new();
        for v in &self.vars {
            if seen.insert(v.name.clone(), v.sort).is_some() {
                return Err(CrgError::Refused(format!(
                    "duplicate rand variable `{}`",
                    v.name
                )));
            }
            match v.sort {
                Sort::Bv(w) => {
                    if w == 0 || w > 128 {
                        return Err(CrgError::Refused(format!(
                            "rand variable {} BV width {w} outside 1..=128",
                            v.name
                        )));
                    }
                    if w < 128 && v.hi >= (1u128 << w) {
                        return Err(CrgError::Refused(format!(
                            "rand variable {} domain hi {} exceeds BV{w} range",
                            v.name, v.hi
                        )));
                    }
                }
                Sort::Int => {
                    if v.hi > i128::MAX as u128 {
                        return Err(CrgError::Refused(format!(
                            "rand variable {} Int domain exceeds i128 range",
                            v.name
                        )));
                    }
                }
                Sort::Bool => {}
                Sort::Data(name) => {
                    return Err(CrgError::Refused(format!(
                        "rand variable {} of datatype sort `{name}` (named refusal; rand is scalar)",
                        v.name
                    )));
                }
            }
            if v.lo > v.hi {
                return Err(CrgError::Refused(format!(
                    "rand variable `{}` has empty domain {}..={}",
                    v.name, v.lo, v.hi
                )));
            }
            if v.kind == RandKind::Randc {
                let size = v.hi - v.lo + 1;
                if size > 4096 {
                    return Err(CrgError::Refused(format!(
                        "randc variable `{}` domain size {size} > 4096 (permutation cap; refused by name)",
                        v.name
                    )));
                }
                if self.dists.contains_key(&v.name) {
                    return Err(CrgError::Refused(format!(
                        "randc variable `{}` with dist (SV forbids the combination)",
                        v.name
                    )));
                }
            }
        }
        for (name, d) in &self.dists {
            let v = self
                .var(name)
                .ok_or_else(|| CrgError::Refused(format!("dist on unknown variable `{name}`")))?;
            if d.entries.is_empty() {
                return Err(CrgError::Refused(format!(
                    "dist on `{name}` has no entries"
                )));
            }
            for (lo, hi, w, _) in &d.entries {
                if *w == 0 || lo > hi || *lo < v.lo || *hi > v.hi {
                    return Err(CrgError::Refused(format!(
                        "dist entry [{lo}:{hi}] weight {w} on `{name}` outside domain {}..={} or zero weight",
                        v.lo, v.hi
                    )));
                }
            }
        }
        for s in &self.soft {
            if s.weight == 0 {
                return Err(CrgError::Refused(format!(
                    "soft constraint `{}` has zero weight",
                    s.name
                )));
            }
        }
        // solve_before: known vars, acyclic.
        let _ = self.priorities()?;
        Ok(())
    }

    /// Priority rank per var (higher = solved earlier = pin
    /// dropped later). Longest-path rank over solve_before.
    fn priorities(&self) -> Res<BTreeMap<String, i64>> {
        let names: Vec<&str> = self.vars.iter().map(|v| v.name.as_str()).collect();
        for (a, b) in &self.solve_before {
            for n in [a, b] {
                if !names.contains(&n.as_str()) {
                    return Err(CrgError::Refused(format!(
                        "solve_before names unknown variable `{n}`"
                    )));
                }
            }
        }
        let mut rank: BTreeMap<String, i64> = names.iter().map(|n| (n.to_string(), 0)).collect();
        // Relax |V| times; a further change means a cycle.
        for _ in 0..=names.len() {
            let mut changed = false;
            for (a, b) in &self.solve_before {
                // a before b: rank(a) >= rank(b) + 1
                let want = rank[b] + 1;
                if rank[a] < want {
                    rank.insert(a.clone(), want);
                    changed = true;
                }
            }
            if !changed {
                return Ok(rank);
            }
        }
        Err(CrgError::Refused(
            "solve_before cycle (refused by name)".into(),
        ))
    }

    fn ensure_session(&mut self) -> Res<()> {
        if self.session.is_some() {
            return Ok(());
        }
        self.validate()?;
        let mut declared: BTreeMap<String, Sort> = BTreeMap::new();
        for v in &self.vars {
            declared.insert(v.name.clone(), v.sort);
        }
        for v in &self.context_vars {
            match declared.get(&v.name) {
                Some(s) if *s != v.sort => {
                    return Err(CrgError::Refused(format!(
                        "context variable `{}` sort conflicts with rand variable",
                        v.name
                    )))
                }
                _ => {
                    declared.insert(v.name.clone(), v.sort);
                }
            }
        }
        for (_, e) in &self.hard {
            e.free_vars(&mut declared);
        }
        for s in &self.soft {
            s.expr.free_vars(&mut declared);
        }
        for e in &self.context_asserts {
            e.free_vars(&mut declared);
        }
        for (_, e) in &self.base_asserts {
            e.free_vars(&mut declared);
        }
        for i in 0..self.vars.len() {
            declared.insert(format!("__crg_pin_{i}"), Sort::Bool);
        }
        for i in 0..self.soft.len() {
            declared.insert(format!("__crg_soft_{i}"), Sort::Bool);
        }
        let solver = if let Some(engine) = &self.engine {
            engine.clone()
        } else {
            let config = match &self.solver_config {
                Some(c) => c.clone(),
                None => SolverConfig::from_env().map_err(CrgError::Solver)?,
            };
            let needs = QueryNeeds {
                lia: declared.values().any(|s| *s == Sort::Int),
                bv: declared.values().any(|s| matches!(s, Sort::Bv(_))),
                quantified: false,
                mutual_rec: false,
                datatypes: declared.values().any(|s| s.is_data()),
                fp: false,
                arrays: false,
            };
            let caps = config.probe();
            let chosen = config
                .engines
                .iter()
                .zip(caps.iter())
                .find(|(_, c)| c.available && c.supports(needs));
            match chosen {
                Some((engine, _)) => engine.solver(config.timeout),
                None => {
                    let detail: Vec<String> = caps
                        .iter()
                        .map(|c| {
                            format!(
                                "{} available={} supports-{}={} {}",
                                c.kind.name(),
                                c.available,
                                needs.logic_name(),
                                c.supports(needs),
                                c.detail
                            )
                        })
                        .collect();
                    return Err(CrgError::Solver(format!(
                        "no configured engine can sample {} ({}); SKIP is the caller gate, sampling never fabricates a sample",
                        needs.logic_name(),
                        detail.join("; ")
                    )));
                }
            }
        };
        let mut session = Session::open(&solver)?;
        session.declare(&declared)?;
        self.frozen_counts = Some((
            self.vars.len(),
            self.soft.len(),
            self.context_vars.len(),
            self.base_asserts.len(),
        ));
        for (_, e) in &self.base_asserts.clone() {
            session.assert_expr(e)?;
        }
        self.declared = Some(declared);
        self.session = Some(session);
        Ok(())
    }

    fn proposal(&mut self, v: &RandVar) -> u128 {
        if v.kind == RandKind::Randc {
            let remaining = self.randc_remaining.entry(v.name.clone()).or_default();
            if remaining.is_empty() {
                let mut perm: Vec<u128> = (v.lo..=v.hi).collect();
                self.rng.shuffle(&mut perm);
                // No immediate repeat across the boundary.
                if perm.len() > 1 {
                    if let Some(last) = self.randc_last.get(&v.name) {
                        if perm.last() == Some(last) {
                            let n = perm.len();
                            perm.swap(0, n - 1);
                        }
                    }
                }
                *remaining = perm;
            }
            let val = remaining.pop().unwrap();
            self.randc_last.insert(v.name.clone(), val);
            return val;
        }
        if let Some(d) = self.dists.get(&v.name).cloned() {
            return d.draw(&mut self.rng);
        }
        self.rng.range(v.lo, v.hi)
    }

    /// SV `randomize()`: one legal sample of every rand
    /// variable, or a named UNSAT/refusal. Inline constraints
    /// (SV `randomize() with { ... }`) are hard for this call.
    pub fn randomize(&mut self) -> Res<BTreeMap<String, u128>> {
        self.randomize_with(&[])
    }

    pub fn randomize_with(&mut self, inline: &[(String, Expr)]) -> Res<BTreeMap<String, u128>> {
        let t0 = Instant::now();
        self.ensure_session()?;
        if let Some(frozen) = self.frozen_counts {
            let now = (
                self.vars.len(),
                self.soft.len(),
                self.context_vars.len(),
                self.base_asserts.len(),
            );
            if now != frozen && !self.fresh_session_per_sample {
                return Err(CrgError::Refused(
                    "randomizer reconfigured after the solver session opened (vars/soft/context/base are frozen at first randomize; build a new Randomizer) — refused by name"
                        .into(),
                ));
            }
        }
        // Context/inline free vars must be declared already.
        {
            let declared = self.declared.as_ref().unwrap();
            let mut fv = BTreeMap::new();
            for e in &self.context_asserts {
                e.free_vars(&mut fv);
            }
            for (_, e) in inline {
                e.free_vars(&mut fv);
            }
            for name in fv.keys() {
                if !declared.contains_key(name) {
                    return Err(CrgError::Refused(format!(
                        "constraint/context variable `{name}` was not declared before the session opened (declare it as rand/context/constraint var first)"
                    )));
                }
            }
        }
        let priorities = self.priorities()?;
        let vars = self.vars.clone();
        let proposals: Vec<u128> = vars.iter().map(|v| self.proposal(v)).collect();

        // Assumption bookkeeping: pins then softs.
        let mut active: Vec<Assump> = Vec::new();
        for (i, v) in vars.iter().enumerate() {
            active.push(Assump {
                indicator: format!("__crg_pin_{i}"),
                is_soft: false,
                key: (0, priorities[&v.name]),
                label: format!("pin {}={}", v.name, proposals[i]),
            });
        }
        for (i, s) in self.soft.iter().enumerate() {
            active.push(Assump {
                indicator: format!("__crg_soft_{i}"),
                is_soft: true,
                key: (1, s.weight as i64),
                label: format!("soft {}", s.name),
            });
        }

        let hard = self.hard.clone();
        let soft = self.soft.clone();
        let context = self.context_asserts.clone();
        let declared_names: Vec<String> = self.vars.iter().map(|v| v.name.clone()).collect();
        let base = self.base_asserts.clone();
        let mut session = self.session.take().unwrap();
        let pushed = session.push();
        let result = match pushed {
            Err(e) => Err(e),
            Ok(()) => sample_loop(
                &mut session,
                &vars,
                &proposals,
                &hard,
                &soft,
                &context,
                inline,
                &declared_names,
                &base,
                active,
                &mut self.rng,
                &mut self.stats,
            ),
        };
        let _ = session.pop();
        if !self.fresh_session_per_sample {
            self.session = Some(session);
        }
        let elapsed = t0.elapsed();
        if result.is_ok() {
            self.stats.samples += 1;
            self.stats.total_time += elapsed;
            self.stats.last_time = elapsed;
        }
        result
    }
}

#[derive(Clone)]
struct Assump {
    indicator: String,
    is_soft: bool,
    /// Drop order key: smaller drops first. Pins (0, rank)
    /// before softs (1, weight).
    key: (i64, i64),
    #[allow(dead_code)]
    label: String,
}

#[allow(clippy::too_many_arguments)]
fn sample_loop(
    session: &mut Session,
    vars: &[RandVar],
    proposals: &[u128],
    hard: &[(String, Expr)],
    soft: &[Soft],
    context: &[Expr],
    inline: &[(String, Expr)],
    declared_names: &[String],
    base: &[(String, Expr)],
    mut active: Vec<Assump>,
    rng: &mut Rng,
    stats: &mut SampleStats,
) -> Res<BTreeMap<String, u128>> {
    for e in context {
        session.assert_expr(e)?;
    }
    for (_, e) in hard {
        session.assert_expr(e)?;
    }
    for (_, e) in inline {
        session.assert_expr(e)?;
    }
    // Rand domains are hard bounds (the SV type/constraint
    // bound), not merely proposal ranges: a dropped pin must
    // never let the solver leave the domain.
    for v in vars {
        if v.sort != Sort::Bool {
            session.assert_expr(&Expr::uge(v.var_expr(), v.value_expr(v.lo)))?;
            session.assert_expr(&Expr::ule(v.var_expr(), v.value_expr(v.hi)))?;
        }
    }
    for (i, v) in vars.iter().enumerate() {
        let pin = Expr::eq(
            Expr::bool_var(format!("__crg_pin_{i}")),
            Expr::eq(v.var_expr(), v.value_expr(proposals[i])),
        );
        session.assert_expr(&pin)?;
    }
    for (i, s) in soft.iter().enumerate() {
        let ind = Expr::eq(Expr::bool_var(format!("__crg_soft_{i}")), s.expr.clone());
        session.assert_expr(&ind)?;
    }
    let mut solves = 0u64;
    loop {
        solves += 1;
        let names: Vec<String> = active.iter().map(|a| a.indicator.clone()).collect();
        match session.check_assuming(&names)? {
            Check::Sat => {
                let model = session.get_values(declared_names)?;
                stats.solves += solves;
                stats.last_solves = solves;
                let mut env = model;
                for (i, v) in vars.iter().enumerate() {
                    env.entry(v.name.clone()).or_insert(proposals[i]);
                }
                // Reconstruct defined variables (state literals,
                // SSA tick assignments) concretely instead of
                // asking the solver for every internal.
                let defining: Vec<&Expr> =
                    context.iter().chain(base.iter().map(|(_, e)| e)).collect();
                loop {
                    let mut progressed = false;
                    for e in &defining {
                        if let Expr::Eq(a, b) = e {
                            if let Expr::Var(name, _) = &**a {
                                if !env.contains_key(name) {
                                    let mut fv = BTreeMap::new();
                                    b.free_vars(&mut fv);
                                    if fv.keys().all(|n| env.contains_key(n)) {
                                        let val = b.eval(&env);
                                        env.insert(name.clone(), val);
                                        progressed = true;
                                    }
                                }
                            }
                        }
                    }
                    if !progressed {
                        break;
                    }
                }
                check_sample(&env, context, "context")?;
                for (name, e) in base {
                    // Base assertions over variables the concrete
                    // reconstruction could not reach are checked
                    // by the campaign tick evaluation; those it
                    // reached are checked here.
                    let mut fv = BTreeMap::new();
                    e.free_vars(&mut fv);
                    if fv.keys().all(|n| env.contains_key(n)) {
                        check_sample(&env, std::slice::from_ref(e), name)?;
                    }
                }
                for (name, e) in hard {
                    check_sample(&env, std::slice::from_ref(e), name)?;
                }
                for (name, e) in inline {
                    check_sample(&env, std::slice::from_ref(e), name)?;
                }
                return Ok(vars
                    .iter()
                    .map(|v| (v.name.clone(), env.get(&v.name).copied().unwrap_or(0)))
                    .collect());
            }
            Check::Unsat(core) => {
                if active.is_empty() {
                    stats.solves += solves;
                    stats.last_solves = solves;
                    let names: Vec<&str> = hard.iter().map(|(n, _)| n.as_str()).collect();
                    let inline_names: Vec<&str> = inline.iter().map(|(n, _)| n.as_str()).collect();
                    return Err(CrgError::Unsat(format!(
                        "hard constraints contradictory (hard: [{}], inline: [{}], context assertions: {}); no legal sample exists",
                        names.join(", "),
                        inline_names.join(", "),
                        context.len()
                    )));
                }
                let cand_idx: Vec<usize> = if core.is_empty() {
                    (0..active.len()).collect()
                } else {
                    active
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| core.contains(&a.indicator))
                        .map(|(i, _)| i)
                        .collect()
                };
                let cand_idx = if cand_idx.is_empty() {
                    (0..active.len()).collect()
                } else {
                    cand_idx
                };
                let min_key = cand_idx.iter().map(|&i| active[i].key).min().unwrap();
                let tied: Vec<usize> = cand_idx
                    .into_iter()
                    .filter(|&i| active[i].key == min_key)
                    .collect();
                let drop_idx = tied[rng.below(tied.len() as u64) as usize];
                let dropped = active.remove(drop_idx);
                if dropped.is_soft {
                    stats.soft_dropped += 1;
                } else {
                    stats.pins_dropped += 1;
                }
            }
            Check::Unknown(why) => {
                return Err(CrgError::Solver(format!(
                    "solver returned unknown during sampling: {why}"
                )))
            }
        }
    }
}

/// Bitwuzla as a sampling engine candidate (measurement path
/// only; solver-selection config is owned elsewhere). Path via
/// RATCHET_FORMAL_BITWUZLA, mirroring the z3/cvc5 env pattern.
/// Note: BV logics only — QF_LIA / mixed Int+BV queries are
/// refused by the engine, which the G1 spike records.
pub fn bitwuzla_solver() -> Solver {
    EngineConfig::new(EngineKind::Bitwuzla).solver(Duration::from_secs(30))
}

/// Concrete legality self-check: every assertion must evaluate
/// true under `env`. This is the planted-illegal-path gate: a
/// sample (however produced) that violates a hard constraint is
/// caught here by name.
pub fn check_sample(env: &BTreeMap<String, u128>, asserts: &[Expr], label: &str) -> Res<()> {
    for e in asserts {
        let mut fv = BTreeMap::new();
        e.free_vars(&mut fv);
        for name in fv.keys() {
            if !env.contains_key(name) {
                return Err(CrgError::Illegal(format!(
                    "self-check `{label}`: variable `{name}` missing from sample"
                )));
            }
        }
        if e.eval(env) == 0 {
            return Err(CrgError::Illegal(format!(
                "self-check `{label}` violated by sample {env:?}: {e}"
            )));
        }
    }
    Ok(())
}

// ---------- transition-system campaigns ----------

/// Infer an Int input's proposal bound from `input <= c` /
/// `input < c` legality constraints; user override wins.
fn int_bound(ts: &TransitionSystem, name: &str, overrides: &BTreeMap<String, u128>) -> Res<u128> {
    if let Some(b) = overrides.get(name) {
        return Ok(*b);
    }
    let mut bound: Option<u128> = None;
    for c in &ts.constraints {
        if let Expr::BvCmp(op, a, b) = c {
            if let (Expr::Var(n, Sort::Int), Expr::Bv(v, 0)) = (&**a, &**b) {
                if n == name {
                    let cand = match *op {
                        "<=" => Some(*v),
                        "<" => v.checked_sub(1),
                        _ => None,
                    };
                    if let Some(cand) = cand {
                        bound = Some(bound.map_or(cand, |x: u128| x.min(cand)));
                    }
                }
            }
        }
    }
    bound.ok_or_else(|| {
        CrgError::Refused(format!(
            "Int input `{name}` of {} has no inferable proposal bound (no `<= c` legality constraint); supply an explicit bound — unbounded Int rand is refused by name",
            ts.name
        ))
    })
}

fn input_rand_var(
    ts: &TransitionSystem,
    v: &Var,
    suffix: &str,
    overrides: &BTreeMap<String, u128>,
) -> Res<RandVar> {
    let name = format!("{}{suffix}", v.name);
    Ok(match v.sort {
        Sort::Bool => RandVar::bool(&name),
        Sort::Bv(w) => RandVar::bv(&name, w),
        Sort::Int => {
            let hi = int_bound(ts, &v.name, overrides)?;
            RandVar::int_range(&name, 0, hi)
        }
        Sort::Data(name) => {
            return Err(CrgError::Refused(format!(
                "rand variable {} of datatype sort `{name}` (named refusal; rand is scalar)",
                v.name
            )))
        }
    })
}

/// Compile a window-0 assume property to a one-tick expression
/// (strip the `@0` cycle suffix from the monitor compiler).
fn prop_tick_expr(ts: &TransitionSystem, p: &Prop) -> Res<Expr> {
    prop_tick_expr_kind(ts, p, false)
}

/// Cover-directed form: the decided-true (hit) condition,
/// so a `disable iff` cover target is not satisfied by
/// the abort condition itself.
fn prop_tick_hit_expr(ts: &TransitionSystem, p: &Prop) -> Res<Expr> {
    prop_tick_expr_kind(ts, p, true)
}

fn prop_tick_expr_kind(ts: &TransitionSystem, p: &Prop, hit: bool) -> Res<Expr> {
    match p.window() {
        Some(0) => {}
        Some(w) => {
            return Err(CrgError::Refused(format!(
                "temporal assume property (window {w}) in per-cycle mode; use transaction mode (bounded unroll) — refused by name here"
            )))
        }
        None => {
            return Err(CrgError::Refused(
                "unbounded (`always`) assume property in per-cycle mode; use transaction mode where it is bounded by the unroll depth".into(),
            ))
        }
    }
    let e = if hit {
        p.compile_hit_at(ts, 0, 1)
    } else {
        p.compile_at(ts, 0, 1)
    }
    .map_err(CrgError::Refused)?;
    Ok(e.rename(&|n| n.strip_suffix("@0").unwrap_or(n).to_string()))
}

#[derive(Clone, Debug)]
pub struct StepRecord {
    pub cycle: usize,
    pub inputs: BTreeMap<String, u128>,
    pub outputs: BTreeMap<String, u128>,
    pub leaves: BTreeMap<String, u128>,
    pub state_after: BTreeMap<String, u128>,
    pub obligation_violations: Vec<String>,
}

/// A planned multi-cycle stimulus toward one temporal
/// cover target: concrete per-cycle inputs from the
/// campaign's current state, replay-verified against
/// legality, assume properties, and hard constraints,
/// whose attempt starting at `attempt_cycle` (relative
/// to the plan) matches the sequence (and, for a
/// temporal cross, classifies into the value bin at
/// that cycle). Executing the plan samples the hit at
/// or before its last cycle.
#[derive(Clone, Debug)]
pub struct TemporalPlan {
    pub label: String,
    pub attempt_cycle: usize,
    pub inputs: Vec<BTreeMap<String, u128>>,
}

/// Per-cycle state-aware campaign: each cycle, sample legal
/// inputs from the tick legality constraints plus assume
/// properties given the current concrete state, self-check,
/// then step the encoded transition system concretely. The
/// differential gate (campaign vs simulator) lives in tests.
pub struct Campaign {
    pub ts: TransitionSystem,
    pub randomizer: Randomizer,
    pub state: BTreeMap<String, u128>,
    assume_tick: Vec<Expr>,
    pub assume_props: Vec<Prop>,
    pub cover_props: Vec<Prop>,
    pub history: Vec<StepRecord>,
}

impl Campaign {
    pub fn new(
        mut ts: TransitionSystem,
        seed: u64,
        assume_props: Vec<Prop>,
        int_bounds: &BTreeMap<String, u128>,
    ) -> Res<Campaign> {
        // CRG surface: inputs and outputs are exposed as
        // property leaves (assume/cover over controllable and
        // observable signals), alongside the encoder census.
        for v in &ts.inputs {
            ts.leaves
                .entry(v.name.clone())
                .or_insert_with(|| Expr::var(v.name.clone(), v.sort));
        }
        for (name, e) in &ts.outputs.clone() {
            ts.leaves.entry(name.clone()).or_insert_with(|| e.clone());
        }
        let mut randomizer = Randomizer::new(seed);
        for v in &ts.inputs {
            randomizer.add_var(input_rand_var(&ts, v, "", int_bounds)?);
        }
        for v in &ts.state {
            randomizer.add_context_var(v.clone());
        }
        for a in &ts.step {
            randomizer.add_context_var(Var {
                name: a.target.clone(),
                sort: a.sort,
            });
        }
        let mut assume_tick = Vec::new();
        for p in &assume_props {
            assume_tick.push(prop_tick_expr(&ts, p)?);
        }
        // Declare leaf-expression variables too (directed
        // targets assert over leaf expressions).
        for e in ts.leaves.values() {
            let mut fv = BTreeMap::new();
            e.free_vars(&mut fv);
            for (name, sort) in fv {
                randomizer.add_context_var(Var { name, sort });
            }
        }
        for a in &ts.step {
            randomizer.add_base(
                "tick-step",
                Expr::eq(Expr::var(a.target.clone(), a.sort), a.expr.clone()),
            );
        }
        for c in &ts.constraints {
            randomizer.add_base("tick-legality", c.clone());
        }
        for e in &assume_tick {
            randomizer.add_base("assume", e.clone());
        }
        let state = ts.initial_state();
        Ok(Campaign {
            ts,
            randomizer,
            state,
            assume_tick,
            assume_props,
            cover_props: Vec::new(),
            history: Vec::new(),
        })
    }

    /// Build a campaign from an encoded component, consuming
    /// its declared assume properties as generation
    /// constraints, its cover properties for collection, and
    /// its callee contract requires predicates (C2) as
    /// per-call generation constraints: a sampled call must
    /// satisfy the callee requires at its call point
    /// (pre-state snapshot and argument leaves substituted
    /// from the method summary, as in contract discharge).
    pub fn from_encoded(
        enc: &crate::encode::Encoded,
        seed: u64,
        int_bounds: &BTreeMap<String, u128>,
    ) -> Res<Campaign> {
        let assume_props: Vec<Prop> = enc.assumes.iter().map(|(_, p)| p.clone()).collect();
        let mut campaign = Campaign::new(enc.ts.clone(), seed, assume_props, int_bounds)?;
        for (_, p) in &enc.covers {
            campaign.add_cover_prop(p.clone())?;
        }
        for contract in &enc.contracts {
            let summaries: Vec<_> = enc
                .methods
                .iter()
                .filter(|m| m.name == contract.method)
                .collect();
            if summaries.is_empty() {
                return Err(CrgError::Refused(format!(
                    "contract {}: no callee method in encoding of {} (named refusal)",
                    contract.name(),
                    enc.ts.name
                )));
            }
            for summary in summaries {
                let mut subst: BTreeMap<String, Expr> = BTreeMap::new();
                subst.insert("ok".to_string(), summary.rdy.clone());
                for (arg_name, leaves) in &summary.arg_inputs {
                    for (suffix, input) in leaves {
                        let sort = summary
                            .input_sorts
                            .get(input)
                            .copied()
                            .unwrap_or(Sort::Bool);
                        subst.insert(
                            format!("arg:{arg_name}{suffix}"),
                            Expr::var(input.clone(), sort),
                        );
                    }
                }
                if let Some(idx) = summary.family_idx {
                    let mut fv = BTreeMap::new();
                    contract.requires.free_vars(&mut fv);
                    for name in fv.keys() {
                        if let Some(rest) = name.strip_prefix("arg:") {
                            let is_arg = summary.arg_inputs.iter().any(|(n, _)| n == rest);
                            if !is_arg && !rest.contains(".") && !rest.contains("[") {
                                subst.insert(name.clone(), Expr::bv(idx as u128, 64));
                            }
                        }
                        if let Some(leaf) = name.strip_prefix("pre:") {
                            if leaf.contains("[idx]") {
                                let resolved = leaf.replace("[idx]", &format!("[{idx}]"));
                                if let Some(e) = summary.pre.get(&resolved) {
                                    subst.insert(name.clone(), e.clone());
                                }
                            }
                        }
                    }
                }
                for (leaf, expr) in &summary.pre {
                    subst.insert(format!("pre:{leaf}"), expr.clone());
                }
                // Tier 2: the sampler speaks the expansion
                // form (its incremental solver protocol has
                // no define-fun registration); spec
                // applications expand back before sampling.
                let defs: BTreeMap<String, crate::smt::FunDef> = contract
                    .spec_defs
                    .iter()
                    .map(|d| (d.name.clone(), d.clone()))
                    .collect();
                let requires = contract.requires.expand_apps(&defs).subst(&subst);
                // Census: every abstract leaf must resolve.
                let mut fv = BTreeMap::new();
                requires.free_vars(&mut fv);
                for name in fv.keys() {
                    if name.contains(":") {
                        return Err(CrgError::Refused(format!(
                            "contract {}: requires leaf {name} does not resolve at call site {} (named refusal)",
                            contract.name(),
                            summary.called_input
                        )));
                    }
                    campaign.randomizer.add_context_var(Var {
                        name: name.clone(),
                        sort: fv[name],
                    });
                }
                let constraint =
                    Expr::implies(Expr::bool_var(summary.called_input.clone()), requires);
                campaign
                    .randomizer
                    .add_base(&format!("requires:{}", contract.name()), constraint);
            }
        }
        Ok(campaign)
    }

    pub fn add_cover_prop(&mut self, p: Prop) -> Res<()> {
        p.validate(&self.ts).map_err(CrgError::Refused)?;
        self.cover_props.push(p);
        Ok(())
    }

    /// One cycle. `directed` is an extra hard target for this
    /// cycle (cover-directed generation); UNSAT propagates as a
    /// named error so the caller can try another target.
    pub fn step_directed(&mut self, directed: Option<(String, Expr)>) -> Res<StepRecord> {
        let mut context: Vec<Expr> = Vec::new();
        for v in &self.ts.state {
            let val = self.state.get(&v.name).copied().unwrap_or(0);
            let lit = match v.sort {
                Sort::Bool => Expr::Bool(val != 0),
                Sort::Bv(w) => Expr::bv(val, w),
                Sort::Int => Expr::int(val as i128),
                Sort::Data(name) => {
                    panic!(
                        "CRG state leaf of datatype sort `{name}` (named refusal; state is scalar)"
                    )
                }
            };
            context.push(Expr::eq(Expr::var(v.name.clone(), v.sort), lit));
        }
        self.randomizer.set_context(context);
        let inline: Vec<(String, Expr)> = directed.into_iter().collect();
        let inputs = self.randomizer.randomize_with(&inline)?;
        // Concrete legality self-check on the tick itself.
        let (env, next, outputs, legal, violated) = self.ts.eval_tick(&self.state, &inputs);
        if !legal {
            return Err(CrgError::Illegal(format!(
                "{} cycle {}: sampled inputs {inputs:?} violate tick legality (state {:?})",
                self.ts.name,
                self.history.len(),
                self.state
            )));
        }
        check_sample(&env, &self.assume_tick, "assume")?;
        let leaves: BTreeMap<String, u128> = self
            .ts
            .leaves
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&env)))
            .collect();
        let record = StepRecord {
            cycle: self.history.len(),
            inputs,
            outputs,
            leaves,
            state_after: next.clone(),
            obligation_violations: violated,
        };
        self.state = next;
        self.history.push(record.clone());
        Ok(record)
    }

    pub fn step(&mut self) -> Res<StepRecord> {
        self.step_directed(None)
    }

    pub fn run(&mut self, cycles: usize) -> Res<()> {
        for _ in 0..cycles {
            self.step()?;
        }
        Ok(())
    }

    /// One cycle directed at a window-0 cover property
    /// (cover-directed generation for ).
    pub fn step_cover_prop(&mut self, p: &Prop) -> Res<StepRecord> {
        let expr = prop_tick_hit_expr(&self.ts, p)?;
        self.step_directed(Some(("cover-prop".into(), expr)))
    }


    /// Plan multi-cycle stimulus toward one temporal
    /// cover target from the current state: bounded
    /// unroll of `horizon` ticks (current state pinned,
    /// legality + assume + hard constraints + rand
    /// domains every tick), sequence hit attempted at
    /// every fitting start cycle, temporal-cross value
    /// classification at the attempt start. SAT returns
    /// a replay-verified plan truncated at the deciding
    /// cycle; UNSAT/Unknown within the horizon returns
    /// None (unreachable from here within the horizon is
    /// not a failure -- the campaign tries the next
    /// target or a plain cycle). Soft constraints and
    /// dist are proposal shaping and do not bind the
    /// plan (named boundary, as with directed targets).
    /// Planning does not advance the campaign.
    pub fn plan_temporal_target(
        &self,
        group: &crate::coverage::Covergroup,
        target: &crate::coverage::TemporalCoverTarget,
        horizon: usize,
    ) -> Res<Option<TemporalPlan>> {
        if horizon == 0 || horizon > 128 {
            return Err(CrgError::Refused(format!(
                "temporal plan horizon {horizon} outside 1..=128 (refused by name)"
            )));
        }
        let window = match target.prop.window() {
            Some(w) => w as usize,
            None => {
                return Err(CrgError::Refused(format!(
                    "temporal target `{}` is liveness/unbounded (refused by name; no finite plan horizon)",
                    target.label
                )))
            }
        };
        let history = crate::vacuity::history_need(&target.prop);
        if history + window >= horizon {
            return Ok(None);
        }
        let value_expr = group.temporal_target_value_expr(&self.ts, target)?;
        let mut q = Query::new();
        for t in 0..horizon {
            self.ts.unroll_tick(&mut q, t);
            for a in &self.assume_tick {
                q.assert(self.ts.at_cycle(a, t));
            }
            // Base asserts carry contract requires etc.;
            // tick step/legality duplicates from the
            // unroll are harmless.
            for (_, e) in &self.randomizer.base_asserts {
                q.assert(self.ts.at_cycle(e, t));
            }
            for (_, e) in &self.randomizer.hard {
                q.assert(self.ts.at_cycle(e, t));
            }
            for v in &self.randomizer.vars {
                let var = Expr::var(format!("{}@{t}", v.name), v.sort);
                match v.sort {
                    Sort::Bool => {
                        if v.lo == 1 {
                            q.assert(var);
                        } else if v.hi == 0 {
                            q.assert(var.not());
                        }
                    }
                    Sort::Data(_) => {}
                    _ => {
                        q.assert(Expr::uge(var.clone(), v.value_expr(v.lo)));
                        q.assert(Expr::ule(var, v.value_expr(v.hi)));
                    }
                }
            }
        }
        // Pin the current concrete state at cycle 0
        // (unroll_tick does not assert init).
        for v in &self.ts.state {
            let val = self.state.get(&v.name).copied().unwrap_or(0);
            let lit = match v.sort {
                Sort::Bool => Expr::Bool(val != 0),
                Sort::Bv(w) => Expr::bv(val, w),
                Sort::Int => Expr::int(val as i128),
                Sort::Data(name) => {
                    return Err(CrgError::Refused(format!(
                        "temporal plan over datatype state `{name}` (refused by name)"
                    )))
                }
            };
            q.assert(Expr::eq(
                Expr::var(format!("{}@0", v.name), v.sort),
                lit,
            ));
        }
        let mut hits = Vec::new();
        for start in history..horizon - window {
            let hit = target
                .prop
                .compile_hit_at(&self.ts, start, horizon)
                .map_err(CrgError::Refused)?;
            hits.push(match &value_expr {
                Some(e) => Expr::and(vec![hit, self.ts.at_cycle(e, start)]),
                None => hit,
            });
        }
        q.assert(Expr::or(hits));
        let cfg = match &self.randomizer.solver_config {
            Some(c) => c.clone(),
            None => SolverConfig::from_env().map_err(CrgError::Solver)?,
        };
        let results = cfg.check(&q).map_err(CrgError::Solver)?;
        // Planning is generation, not proof: one SAT
        // model replay-verified concretely suffices; a
        // definite disagreement between engines is still
        // a hard error.
        let sat = results.iter().filter(|r| r.is_sat()).count();
        let unsat = results.iter().filter(|r| r.is_unsat()).count();
        if sat > 0 && unsat > 0 {
            return Err(CrgError::Solver(format!(
                "temporal plan for `{}`: engines disagree SAT/UNSAT (hard failure)",
                target.label
            )));
        }
        if sat == 0 {
            return Ok(None);
        }
        for model in results.iter().filter_map(|r| r.model()) {
            let inputs = self.ts.witness_inputs(model, horizon);
            if let Some(plan) = self.replay_temporal_plan(target, value_expr.as_ref(), &inputs) {
                return Ok(Some(plan));
            }
        }
        Err(CrgError::Illegal(format!(
            "temporal plan for `{}`: SAT model did not replay concretely (withheld)",
            target.label
        )))
    }

    /// Concrete replay of planned inputs from the current
    /// state: every tick legal, assume-satisfying, and
    /// hard-constraint-satisfying; first attempt matching
    /// the target truncates the plan at its deciding
    /// cycle.
    fn replay_temporal_plan(
        &self,
        target: &crate::coverage::TemporalCoverTarget,
        value_expr: Option<&Expr>,
        inputs: &[BTreeMap<String, u128>],
    ) -> Option<TemporalPlan> {
        let mut state = self.state.clone();
        let mut rows = Vec::new();
        let mut envs = Vec::new();
        for tick_inputs in inputs {
            let (env, next, _outputs, legal, _violated) =
                self.ts.eval_tick(&state, tick_inputs);
            if !legal
                || self.assume_tick.iter().any(|a| a.eval(&env) == 0)
                || self
                    .randomizer
                    .hard
                    .iter()
                    .any(|(_, e)| e.eval(&env) == 0)
            {
                return None;
            }
            rows.push(
                self.ts
                    .leaves
                    .iter()
                    .map(|(n, e)| (n.clone(), e.eval(&env)))
                    .collect::<BTreeMap<_, _>>(),
            );
            envs.push(env);
            state = next;
        }
        let bound = target
            .prop
            .bind_leaf_widths(&Prop::ts_leaf_widths(&self.ts));
        for start in 0..rows.len() {
            if bound.eval(&rows, start) != Some(true) {
                continue;
            }
            if let Some(e) = value_expr {
                if e.eval(&envs[start]) == 0 {
                    continue;
                }
            }
            let cycle = bound
                .decision_cycle(&rows, start)
                .map(|(d, _)| d)
                .unwrap_or(start);
            return Some(TemporalPlan {
                label: target.label.clone(),
                attempt_cycle: start,
                inputs: inputs[..=cycle].to_vec(),
            });
        }
        None
    }

    /// Execute one planned cycle with exact inputs
    /// (legality + assume + hard-constraint self-check,
    /// same as a sampled cycle; soft/dist do not bind).
    pub fn step_planned(
        &mut self,
        inputs: &BTreeMap<String, u128>,
    ) -> Res<StepRecord> {
        let (env, next, outputs, legal, violated) = self.ts.eval_tick(&self.state, inputs);
        if !legal {
            return Err(CrgError::Illegal(format!(
                "{} cycle {}: planned inputs {inputs:?} violate tick legality (state {:?})",
                self.ts.name,
                self.history.len(),
                self.state
            )));
        }
        check_sample(&env, &self.assume_tick, "assume")?;
        for (name, e) in &self.randomizer.hard {
            if e.eval(&env) == 0 {
                return Err(CrgError::Illegal(format!(
                    "{} cycle {}: planned inputs violate hard constraint `{name}`",
                    self.ts.name,
                    self.history.len()
                )));
            }
        }
        let leaves: BTreeMap<String, u128> = self
            .ts
            .leaves
            .iter()
            .map(|(n, e)| (n.clone(), e.eval(&env)))
            .collect();
        let record = StepRecord {
            cycle: self.history.len(),
            inputs: inputs.clone(),
            outputs,
            leaves,
            state_after: next.clone(),
            obligation_violations: violated,
        };
        self.state = next;
        self.history.push(record.clone());
        Ok(record)
    }

    /// Cover-directed campaign: repeatedly target the first
    /// uncovered bin/combination reachable from the current
    /// state (UNSAT target = unreachable this cycle, try the
    /// next; no reachable target = one plain cycle), sampling
    /// coverage each cycle, until closure or .
    pub fn run_cover_directed(
        &mut self,
        group: &mut crate::coverage::Covergroup,
        max_cycles: usize,
    ) -> Res<crate::coverage::CoverReport> {
        self.run_cover_directed_with_horizon(group, max_cycles, 16)
    }

    /// Cover-directed campaign with an explicit temporal
    /// planning horizon: value bins target one cycle at
    /// a time as before; when no value target is
    /// reachable this cycle and temporal bins remain
    /// uncovered, plan multi-cycle stimulus toward the
    /// first plannable temporal target (bounded unroll
    /// from the current state) and execute the plan,
    /// sampling every cycle. No plannable target within
    /// the horizon = one plain cycle (the state moves;
    /// planning retries from there). Plan cycles count
    /// against `max_cycles`; a plan longer than the
    /// remaining budget is not started.
    pub fn run_cover_directed_with_horizon(
        &mut self,
        group: &mut crate::coverage::Covergroup,
        max_cycles: usize,
        horizon: usize,
    ) -> Res<crate::coverage::CoverReport> {
        if horizon == 0 || horizon > 128 {
            return Err(CrgError::Refused(format!(
                "temporal plan horizon {horizon} outside 1..=128 (refused by name)"
            )));
        }
        if !group.enabled() {
            // Collection off: no targeting or sampling
            // overhead; plain campaign for the same cycles,
            // counts untouched.
            self.run(max_cycles)?;
            return Ok(group.report());
        }
        group.validate(&self.ts)?;
        let mut spent = 0usize;
        while spent < max_cycles {
            let targets = group.uncovered_targets(&self.ts)?;
            let temporal_targets = group.uncovered_temporal_targets();
            if targets.is_empty() && temporal_targets.is_empty() {
                break;
            }
            let mut stepped = false;
            for target in targets {
                match self.step_directed(Some((target.label.clone(), target.expr))) {
                    Ok(rec) => {
                        group.sample(&rec.leaves)?;
                        spent += 1;
                        stepped = true;
                        break;
                    }
                    Err(CrgError::Unsat(_)) => continue,
                    Err(e) => return Err(e),
                }
            }
            if stepped {
                continue;
            }
            // Multi-cycle temporal stimulus planning.
            let remaining = max_cycles - spent;
            let mut planned = false;
            for target in &temporal_targets {
                let plan_horizon = horizon.min(remaining);
                if let Some(plan) = self.plan_temporal_target(group, target, plan_horizon)? {
                    if plan.inputs.len() > remaining {
                        continue;
                    }
                    for inputs in &plan.inputs {
                        let rec = self.step_planned(inputs)?;
                        group.sample(&rec.leaves)?;
                        spent += 1;
                    }
                    planned = true;
                    break;
                }
            }
            if !planned {
                let rec = self.step()?;
                group.sample(&rec.leaves)?;
                spent += 1;
            }
        }
        Ok(group.report())
    }

    /// Leaf rows for property/coverage evaluation.
    pub fn leaf_rows(&self) -> Vec<BTreeMap<String, u128>> {
        self.history.iter().map(|r| r.leaves.clone()).collect()
    }

    /// Cover-property attempt counts over the campaign trace:
    /// (attempts decided true, attempts decided false,
    /// undecided at trace end) per cover property.
    pub fn cover_prop_counts(&self) -> Vec<(usize, usize, usize)> {
        let rows = self.leaf_rows();
        let widths = Prop::ts_leaf_widths(&self.ts);
        self.cover_props
            .iter()
            .map(|p| {
                let mut t = 0;
                let mut f = 0;
                let mut u = 0;
                for cycle in 0..rows.len() {
                    match p.eval_with_widths(&rows, cycle, &widths) {
                        Some(true) => t += 1,
                        Some(false) => f += 1,
                        None => u += 1,
                    }
                }
                (t, f, u)
            })
            .collect()
    }
}

/// Transaction mode: bounded-unroll generation under temporal
/// assume properties. Samples all `depth` cycles' inputs in one
/// solve (legality + assume monitors over the unroll), then
/// replays concretely cycle by cycle as the legality
/// self-check. Returns per-cycle input maps.
pub fn randomize_transaction(
    ts: &TransitionSystem,
    depth: usize,
    seed: u64,
    assume_props: &[Prop],
    int_bounds: &BTreeMap<String, u128>,
) -> Res<Vec<BTreeMap<String, u128>>> {
    if depth == 0 {
        return Err(CrgError::Refused("transaction depth 0".into()));
    }
    let mut randomizer = Randomizer::new(seed);
    for t in 0..depth {
        for v in &ts.inputs {
            randomizer.add_var(input_rand_var(ts, v, &format!("@{t}"), int_bounds)?);
        }
    }
    // Context: the full unroll (init + ticks + next links).
    let mut q = Query::new();
    ts.unroll(&mut q, depth);
    for e in &q.asserts {
        let mut fv = BTreeMap::new();
        e.free_vars(&mut fv);
        for (name, sort) in fv {
            randomizer.add_context_var(Var { name, sort });
        }
    }
    randomizer.set_context(q.asserts);
    // Temporal assume monitors at every attempt cycle whose
    // window fits; `always` is bounded by the unroll depth.
    let mut inline: Vec<(String, Expr)> = Vec::new();
    for (pi, p) in assume_props.iter().enumerate() {
        match p.window() {
            None => {
                let e = p.compile_at(ts, 0, depth).map_err(CrgError::Refused)?;
                inline.push((format!("assume{pi}_always"), e));
            }
            Some(w) => {
                if (w as usize) >= depth {
                    return Err(CrgError::Refused(format!(
                        "temporal assume property window {w} does not fit transaction depth {depth} (refused by name; deepen the unroll)"
                    )));
                }
                for t in 0..depth - w as usize {
                    let e = p.compile_at(ts, t, depth).map_err(CrgError::Refused)?;
                    inline.push((format!("assume{pi}@{t}"), e));
                }
            }
        }
    }
    let sample = randomizer.randomize_with(&inline)?;
    // Concrete replay self-check.
    let mut state = ts.initial_state();
    let mut rows: Vec<BTreeMap<String, u128>> = Vec::new();
    let mut per_cycle = Vec::new();
    for t in 0..depth {
        let inputs: BTreeMap<String, u128> = ts
            .inputs
            .iter()
            .map(|v| {
                (
                    v.name.clone(),
                    sample.get(&format!("{}@{t}", v.name)).copied().unwrap_or(0),
                )
            })
            .collect();
        let (env, next, _outputs, legal, _violated) = ts.eval_tick(&state, &inputs);
        if !legal {
            return Err(CrgError::Illegal(format!(
                "{} transaction cycle {t}: sampled inputs {inputs:?} violate tick legality on replay",
                ts.name
            )));
        }
        rows.push(
            ts.leaves
                .iter()
                .map(|(n, e)| (n.clone(), e.eval(&env)))
                .collect(),
        );
        state = next;
        per_cycle.push(inputs);
    }
    let widths = Prop::ts_leaf_widths(ts);
    for (pi, p) in assume_props.iter().enumerate() {
        let w = p.window().unwrap_or(0) as usize;
        for t in 0..rows.len().saturating_sub(w) {
            if p.eval_with_widths(&rows, t, &widths) == Some(false) {
                return Err(CrgError::Illegal(format!(
                    "transaction assume property {pi} violated on concrete replay at cycle {t}"
                )));
            }
        }
    }
    Ok(per_cycle)
}
