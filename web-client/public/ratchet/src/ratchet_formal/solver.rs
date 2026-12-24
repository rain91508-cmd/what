//! Solver-selection configuration (vendored-seed patch): the
//! WHAT browser has exactly one SMT engine, z3 behind the
//! synchronous host import `env.smt_eval` (docs/z3.md), so the
//! only valid configuration here is single-engine z3. The
//! upstream z3 + cvc5 pair-required discipline cannot run in
//! the browser and is refused by name at configuration time
//! (`SolverConfig::check_shape`) rather than silently weakened:
//! a browser verdict is z3's alone, never pair agreement.
//! Engine kinds and the pair policy variant are retained for
//! API compatibility with upstream callers.
//!
//! Configuration surface, as upstream: engines via
//! `RATCHET_FORMAL_SOLVERS` (only `z3` validates here),
//! agreement via `RATCHET_FORMAL_AGREEMENT` (only `single`
//! validates), timeout via
//! `RATCHET_FORMAL_SOLVER_TIMEOUT_SECS` (enforced by z3's
//! `:timeout` option; the host call is synchronous). Program
//! paths (`RATCHET_FORMAL_Z3` etc.) are accepted and ignored:
//! there is no subprocess to point at.
//!
//! Capability discipline is unchanged: before discharge, the
//! engine is probed on representative queries for the logics
//! the query needs (QF_LIA / QF_BV / mixed), through the same
//! host bridge as discharge, so a missing or incapable bridge
//! fails loudly by name at startup or first discharge, never
//! as a silent `Unknown` mid-proof.

use crate::smt::{Expr, Query, Solver, SolverResult, Sort, Verdict};
use std::time::Duration;

/// An SMT-LIB engine kind. Only Z3 is available in the
/// WHAT browser seed; the other kinds are retained for
/// API compatibility and refused by name at
/// configuration/discharge (vendored-seed patch).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EngineKind {
    Z3,
    Cvc5,
    Bitwuzla,
}

impl EngineKind {
    pub fn name(self) -> &'static str {
        match self {
            EngineKind::Z3 => "z3",
            EngineKind::Cvc5 => "cvc5",
            EngineKind::Bitwuzla => "bitwuzla",
        }
    }
    /// Environment variable carrying a program-path override.
    pub fn path_env(self) -> &'static str {
        match self {
            EngineKind::Z3 => "RATCHET_FORMAL_Z3",
            EngineKind::Cvc5 => "RATCHET_FORMAL_CVC5",
            EngineKind::Bitwuzla => "RATCHET_FORMAL_BITWUZLA",
        }
    }
    pub fn parse(s: &str) -> Result<EngineKind, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "z3" => Ok(EngineKind::Z3),
            "cvc5" => Ok(EngineKind::Cvc5),
            "bitwuzla" => Ok(EngineKind::Bitwuzla),
            other => Err(format!(
                "unknown solver engine `{other}` (supported: z3, cvc5, bitwuzla; named refusal)"
            )),
        }
    }
    /// Default argv for SMT-LIB on stdin with model output.
    pub fn default_args(self) -> Vec<String> {
        match self {
            EngineKind::Z3 => vec!["-in".into(), "-smt2".into()],
            EngineKind::Cvc5 => {
                vec!["--lang=smt2".into(), "--produce-models".into()]
            }
            EngineKind::Bitwuzla => vec!["--produce-models".into()],
        }
    }
}

/// One configured engine: kind + program path (+ argv override).
#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub kind: EngineKind,
    pub program: String,
    pub args: Vec<String>,
}

impl EngineConfig {
    /// Engine at its default program name, with the path-env
    /// override applied when set.
    pub fn new(kind: EngineKind) -> EngineConfig {
        let program = std::env::var(kind.path_env())
            .unwrap_or_else(|_| kind.name().to_string());
        EngineConfig {
            kind,
            program,
            args: kind.default_args(),
        }
    }
    pub fn with_program(kind: EngineKind, program: impl Into<String>) -> EngineConfig {
        EngineConfig {
            kind,
            program: program.into(),
            args: kind.default_args(),
        }
    }
    pub fn solver(&self, timeout: Duration) -> Solver {
        Solver {
            name: self.kind.name().to_string(),
            program: self.program.clone(),
            args: self.args.clone(),
            kind: Some(self.kind),
            timeout: Some(timeout),
        }
    }
}

/// How many engines must agree on a definite verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgreementPolicy {
    /// Upstream standing ruling: at least two engines.
    /// Refused by name in the WHAT browser seed, which has
    /// exactly one engine (vendored-seed patch).
    PairRequired,
    /// Explicit user configuration: exactly one engine; its
    /// definite verdict stands alone. Named in every result
    /// summary so a single-engine verdict is never mistaken
    /// for a pair verdict.
    SingleEngine,
}

impl AgreementPolicy {
    pub fn name(self) -> &'static str {
        match self {
            AgreementPolicy::PairRequired => "pair",
            AgreementPolicy::SingleEngine => "single",
        }
    }
    pub fn parse(s: &str) -> Result<AgreementPolicy, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pair" | "pair-required" => Ok(AgreementPolicy::PairRequired),
            "single" | "single-engine" => Ok(AgreementPolicy::SingleEngine),
            other => Err(format!(
                "unknown agreement policy `{other}` (expected pair|single; named refusal)"
            )),
        }
    }
}

/// Logics a query needs, from its free-variable sorts. This is
/// exactly the logic selection `Query::to_smtlib` performs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueryNeeds {
    pub lia: bool,
    pub bv: bool,
}

impl QueryNeeds {
    pub fn of_query(q: &Query) -> QueryNeeds {
        let mut vars = std::collections::BTreeMap::new();
        for a in &q.asserts {
            a.free_vars(&mut vars);
        }
        QueryNeeds {
            lia: vars.values().any(|s| *s == Sort::Int),
            bv: vars.values().any(|s| matches!(s, Sort::Bv(_))),
        }
    }
    pub fn logic_name(self) -> &'static str {
        match (self.lia, self.bv) {
            (true, true) => "QF_AUFBVLIA",
            (true, false) => "QF_LIA",
            _ => "QF_BV",
        }
    }
    fn describe(self) -> String {
        match (self.lia, self.bv) {
            (true, true) => "Int-sorted + bitvector (QF_AUFBVLIA)".into(),
            (true, false) => "Int-sorted (QF_LIA)".into(),
            _ => "bitvector (QF_BV)".into(),
        }
    }
}

/// Probed capability of one engine. `detail` carries the
/// engine's own refusal text when a logic is unsupported, so
/// the ledger can name the reason, not just the outcome.
#[derive(Clone, Debug)]
pub struct EngineCapabilities {
    pub kind: EngineKind,
    pub program: String,
    pub available: bool,
    pub qf_bv: bool,
    pub qf_lia: bool,
    pub mixed: bool,
    pub detail: String,
}

impl EngineCapabilities {
    pub fn supports(&self, needs: QueryNeeds) -> bool {
        match (needs.lia, needs.bv) {
            (true, true) => self.mixed,
            (true, false) => self.qf_lia,
            _ => self.qf_bv,
        }
    }
}

/// Solver selection: engines, per-query timeout, agreement
/// policy. The public configuration surface; the legacy
/// `check_both` / `solver_gate` entry points are this config
/// read from the environment.
#[derive(Clone, Debug)]
pub struct SolverConfig {
    pub engines: Vec<EngineConfig>,
    pub timeout: Duration,
    pub policy: AgreementPolicy,
}

impl Default for SolverConfig {
    fn default() -> Self {
        SolverConfig::default_pair()
    }
}

impl SolverConfig {
    /// Vendored-seed patch: the name is retained for API
    /// compatibility, but the browser default is the single
    /// host z3 (env.smt_eval), single-engine policy, 120 s.
    /// There is no second solver to pair with.
    pub fn default_pair() -> SolverConfig {
        SolverConfig::single(EngineKind::Z3)
    }

    pub fn single(kind: EngineKind) -> SolverConfig {
        SolverConfig {
            engines: vec![EngineConfig::new(kind)],
            timeout: Duration::from_secs(120),
            policy: AgreementPolicy::SingleEngine,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> SolverConfig {
        self.timeout = timeout;
        self
    }

    /// Read configuration from the process environment.
    /// Unset selection variables reproduce the browser
    /// default (single-engine z3) exactly; a malformed or
    /// non-z3/pair selection is a named error at
    /// `check_shape`, never a silent fallback.
    pub fn from_env() -> Result<SolverConfig, String> {
        Self::from_env_map(&|k| std::env::var(k).ok())
    }

    /// [`SolverConfig::from_env`] over an explicit lookup, so
    /// config parsing is testable without mutating the
    /// process environment.
    pub fn from_env_map(
        get: &dyn Fn(&str) -> Option<String>,
    ) -> Result<SolverConfig, String> {
        let mut cfg = SolverConfig::default_pair();
        // Path overrides first (compat: these alone never
        // change selection or policy).
        for e in &mut cfg.engines {
            if let Some(p) = get(e.kind.path_env()) {
                e.program = p;
            }
        }
        if let Some(sel) = get("RATCHET_FORMAL_SOLVERS") {
            let mut engines = Vec::new();
            for part in sel.split(',') {
                if part.trim().is_empty() {
                    continue;
                }
                let kind = EngineKind::parse(part)?;
                if engines
                    .iter()
                    .any(|e: &EngineConfig| e.kind == kind)
                {
                    return Err(format!(
                        "RATCHET_FORMAL_SOLVERS lists {} twice (named refusal)",
                        kind.name()
                    ));
                }
                let mut e = EngineConfig::new(kind);
                if let Some(p) = get(kind.path_env()) {
                    e.program = p;
                }
                engines.push(e);
            }
            if engines.is_empty() {
                return Err(
                    "RATCHET_FORMAL_SOLVERS is empty (named refusal)".into(),
                );
            }
            cfg.engines = engines;
            // Vendored-seed patch: the base policy is
            // single-engine; check_shape below refuses any
            // selection that is not exactly [z3] by name.
        }
        if let Some(p) = get("RATCHET_FORMAL_AGREEMENT") {
            cfg.policy = AgreementPolicy::parse(&p)?;
        }
        if let Some(t) = get("RATCHET_FORMAL_SOLVER_TIMEOUT_SECS") {
            let secs: u64 = t.trim().parse().map_err(|_| {
                format!(
                    "RATCHET_FORMAL_SOLVER_TIMEOUT_SECS=`{t}` is not a number of seconds (named refusal)"
                )
            })?;
            cfg.timeout = Duration::from_secs(secs);
        }
        cfg.check_shape()?;
        Ok(cfg)
    }

    /// Structural validity: engine count vs policy. Checked at
    /// construction-from-env and again at discharge, so a
    /// hand-built config cannot smuggle a policy violation.
    pub fn check_shape(&self) -> Result<(), String> {
        // Vendored-seed patch: the browser has exactly one
        // engine (z3 via env.smt_eval), so any other shape --
        // pair policy, a second engine, a non-z3 engine -- is a
        // named refusal here rather than a verdict that could
        // be mistaken for cross-checked.
        if self.policy != AgreementPolicy::SingleEngine
            || self.engines.len() != 1
            || self.engines[0].kind != EngineKind::Z3
        {
            return Err(format!(
                "WHAT browser seed is single-solver z3 via \
                 env.smt_eval (no cvc5/bitwuzla, no pair \
                 agreement); configured solvers [{}], agreement \
                 {} -- named refusal",
                self.engine_names(),
                self.policy.name()
            ));
        }
        Ok(())
    }


    pub fn engine_names(&self) -> String {
        self.engines
            .iter()
            .map(|e| e.kind.name())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// One-line summary naming engines + policy, for verdict
    /// tables (a single-engine verdict must read as one).
    pub fn describe(&self) -> String {
        format!(
            "solvers [{}], agreement {}, timeout {}s",
            self.engine_names(),
            self.policy.name(),
            self.timeout.as_secs()
        )
    }

    /// Probe every configured engine on representative
    /// SAT + UNSAT queries per logic. Probing runs the real
    /// discharge dialect (the same SMT-LIB emission, through
    /// the env.smt_eval host bridge), so a pass means the
    /// host z3 answers this crate's queries, not just that
    /// the import exists.
    pub fn probe(&self) -> Vec<EngineCapabilities> {
        self.engines.iter().map(|e| self.probe_engine(e)).collect()
    }

    fn probe_engine(&self, e: &EngineConfig) -> EngineCapabilities {
        // Capability is a property of the engine binary +
        // argv, not of the query: cache per process so the
        // per-discharge gate costs no subprocesses after the
        // first probe of each configured engine.
        use std::sync::{Mutex, OnceLock};
        static CACHE: OnceLock<Mutex<Vec<EngineCapabilities>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(guard) = cache.lock() {
            if let Some(c) = guard
                .iter()
                .find(|c| c.kind == e.kind && c.program == e.program)
            {
                return c.clone();
            }
        }
        let caps = self.probe_engine_uncached(e);
        if let Ok(mut guard) = cache.lock() {
            guard.push(caps.clone());
        }
        caps
    }

    fn probe_engine_uncached(&self, e: &EngineConfig) -> EngineCapabilities {
        let solver = e.solver(self.timeout.min(Duration::from_secs(30)));
        if !solver.available() {
            return EngineCapabilities {
                kind: e.kind,
                program: e.program.clone(),
                available: false,
                qf_bv: false,
                qf_lia: false,
                mixed: false,
                detail: format!(
                    "{} unavailable in the WHAT browser seed \
                     (single-solver z3 via env.smt_eval)",
                    e.kind.name()
                ),
            };
        }
        let mut detail = String::new();
        let mut run = |needs: QueryNeeds| -> bool {
            for (q, want_sat) in representative_queries(needs) {
                match solver.check(&q) {
                    Ok(r) if want_sat && r.is_sat() => {}
                    Ok(r) if !want_sat && r.is_unsat() => {}
                    Ok(r) => {
                        detail = format!(
                            "{} {} probe: expected {}, got {:?}",
                            e.kind.name(),
                            needs.logic_name(),
                            if want_sat { "sat" } else { "unsat" },
                            r.verdict
                        );
                        return false;
                    }
                    Err(msg) => {
                        detail = format!(
                            "{} {} probe refused: {msg}",
                            e.kind.name(),
                            needs.logic_name()
                        );
                        return false;
                    }
                }
            }
            true
        };
        let qf_bv = run(QueryNeeds { lia: false, bv: true });
        let qf_lia = run(QueryNeeds { lia: true, bv: false });
        let mixed = run(QueryNeeds { lia: true, bv: true });
        EngineCapabilities {
            kind: e.kind,
            program: e.program.clone(),
            available: true,
            qf_bv,
            qf_lia,
            mixed,
            detail,
        }
    }

    /// Startup capability gate: every configured engine must
    /// be present and support `needs`. Failure names the
    /// engine, the logic, and the engine's own refusal.
    pub fn validate(&self, needs: QueryNeeds) -> Result<Vec<EngineCapabilities>, String> {
        self.check_shape()?;
        let caps = self.probe();
        for c in &caps {
            if !c.available {
                return Err(format!(
                    "solver {} unavailable: {} (named failure at startup)",
                    c.kind.name(),
                    c.detail
                ));
            }
            if !c.supports(needs) {
                return Err(format!(
                    "solver {} does not support {} queries needed by this discharge: {} (configure a {}-capable engine or restrict the query set; named failure at startup, not mid-discharge)",
                    c.kind.name(),
                    needs.describe(),
                    c.detail,
                    needs.logic_name()
                ));
            }
        }
        Ok(caps)
    }

    /// Discharge one query under this configuration.
    ///
    /// Capability is checked first (probe per engine for the
    /// query's logics): an incapable engine is a named
    /// `Err`, never an `Unknown` verdict. Absent engines
    /// yield `Unknown` results (skip discipline; callers
    /// gate on availability / `RATCHET_FORMAL_REQUIRE_SOLVERS`
    /// as before). Vendored-seed patch: check_shape has
    /// already refused every non-single-z3 shape, so there
    /// is no pair-disagreement leg in the browser.
    pub fn check(&self, q: &Query) -> Result<Vec<SolverResult>, String> {
        self.check_shape()?;
        let needs = QueryNeeds::of_query(q);
        // Capability gate for present engines. Absent engines
        // keep the skip discipline (Unknown result below);
        // present-but-incapable is the loud failure.
        for e in &self.engines {
            let solver = e.solver(self.timeout);
            if solver.available() {
                let caps = self.probe_engine(e);
                if !caps.supports(needs) {
                    return Err(format!(
                        "solver {} does not support {} queries: {} (named failure before discharge)",
                        e.kind.name(),
                        needs.describe(),
                        caps.detail
                    ));
                }
            }
        }
        let mut results = Vec::new();
        for e in &self.engines {
            let solver = e.solver(self.timeout);
            let r = if solver.available() {
                solver.check(q).unwrap_or_else(|msg| SolverResult {
                    solver: e.kind.name().to_string(),
                    verdict: Verdict::Unknown(msg),
                    elapsed: Duration::ZERO,
                })
            } else {
                SolverResult {
                    solver: e.kind.name().to_string(),
                    verdict: Verdict::Unknown(format!(
                        "solver absent: {} (SKIP, not a verdict)",
                        e.program
                    )),
                    elapsed: Duration::ZERO,
                }
            };
            results.push(r);
        }
        if self.policy == AgreementPolicy::PairRequired {
            let definite: Vec<&SolverResult> = results
                .iter()
                .filter(|r| r.is_sat() || r.is_unsat())
                .collect();
            if let Some(first) = definite.first() {
                for other in &definite[1..] {
                    if other.is_sat() != first.is_sat() {
                        return Err(format!(
                            "solver disagreement: {}={:?} {}={:?} (definite disagreement is a hard failure)",
                            first.solver, first.verdict, other.solver, other.verdict
                        ));
                    }
                }
            }
        }
        Ok(results)
    }

    /// Are all configured engines present (in the browser:
    /// is this a wasm32 guest with the host z3 bridge)?
    /// Prints the explicit SKIP line per absent engine
    /// (never silent).
    pub fn available(&self) -> bool {
        let mut all = true;
        for e in &self.engines {
            if !e.solver(self.timeout).available() {
                eprintln!(
                    "SKIP: {} unavailable (single-solver z3 via \
                     env.smt_eval in the WHAT shell); formal \
                     discharge not run",
                    e.kind.name()
                );
                all = false;
            }
        }
        all
    }
}

/// Representative SAT + UNSAT queries per logic, emitted
/// through the same `Query` path as real discharge.
fn representative_queries(needs: QueryNeeds) -> Vec<(Query, bool)> {
    let mut sat = Query::new();
    let mut unsat = Query::new();
    if needs.bv {
        let x = Expr::bv_var("probe_x", 8);
        sat.assert(Expr::eq(x.clone(), Expr::bv(3, 8)));
        unsat.assert(Expr::eq(x.clone(), Expr::bv(3, 8)));
        unsat.assert(Expr::eq(x, Expr::bv(4, 8)));
    }
    if needs.lia {
        let y = Expr::int_var("probe_y");
        sat.assert(Expr::ugt(y.clone(), Expr::int(3)));
        unsat.assert(Expr::ugt(y.clone(), Expr::int(3)));
        unsat.assert(Expr::ult(y, Expr::int(2)));
    }
    vec![(sat, true), (unsat, false)]
}
