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
//! there is no subprocess to point at. Portfolio parallelism
//! (`RATCHET_FORMAL_PORTFOLIO_WORKERS` > 1) is refused by
//! name: concurrent discharge would interleave `(reset)` +
//! replay scripts on the one shared host z3 context. The
//! proof cache is memory-only here (`=memory`); a
//! directory-backed cache is refused by name, since a verdict
//! read from guest files would not be the host z3's.
//!
//! Capability discipline is unchanged: before discharge, the
//! engine is probed on representative queries for the logics
//! the query needs (QF_LIA / QF_BV / mixed), through the same
//! host bridge as discharge, so a missing or incapable bridge
//! fails loudly by name at startup or first discharge, never
//! as a silent `Unknown` mid-proof.

use crate::proof_cache::ProofCache;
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
    Yices,
}

impl EngineKind {
    pub fn name(self) -> &'static str {
        match self {
            EngineKind::Z3 => "z3",
            EngineKind::Cvc5 => "cvc5",
            EngineKind::Bitwuzla => "bitwuzla",
            EngineKind::Yices => "yices",
        }
    }
    /// Default program name on PATH. Yices' SMT-LIB front
    /// end is `yices-smt2` (the `yices` binary speaks the
    /// native Yices language, not SMT-LIB).
    pub fn default_program(self) -> &'static str {
        match self {
            EngineKind::Yices => "yices-smt2",
            other => other.name(),
        }
    }
    /// Environment variable carrying a program-path override.
    pub fn path_env(self) -> &'static str {
        match self {
            EngineKind::Z3 => "RATCHET_FORMAL_Z3",
            EngineKind::Cvc5 => "RATCHET_FORMAL_CVC5",
            EngineKind::Bitwuzla => "RATCHET_FORMAL_BITWUZLA",
            EngineKind::Yices => "RATCHET_FORMAL_YICES",
        }
    }
    pub fn parse(s: &str) -> Result<EngineKind, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "z3" => Ok(EngineKind::Z3),
            "cvc5" => Ok(EngineKind::Cvc5),
            "bitwuzla" => Ok(EngineKind::Bitwuzla),
            "yices" => Ok(EngineKind::Yices),
            other => Err(format!(
                "unknown solver engine `{other}` (supported: z3, cvc5, bitwuzla, yices; named refusal)"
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
            // yices-smt2 reads SMT-LIB on stdin as-is;
            // (get-model) in the query drives model output.
            EngineKind::Yices => vec![],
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
        let program =
            std::env::var(kind.path_env()).unwrap_or_else(|_| kind.default_program().to_string());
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
    /// Unbounded quantifiers or recursive definitions:
    /// non-QF logic (ALL), capability-probed per engine.
    pub quantified: bool,
    /// Mutually recursive definitions (`define-funs-rec`):
    /// some engines accept define-fun-rec but refuse the
    /// mutual form, so this is probed separately.
    pub mutual_rec: bool,
    /// Inductive datatypes (`declare-datatypes`): probed
    /// separately; some engines refuse datatype sorts.
    pub datatypes: bool,
    /// Floating-point theory (`QF_FP`, or `QF_BVFP` when
    /// `bv` also holds): probed separately; yices has no
    /// FP theory and refuses the logic by name.
    pub fp: bool,
    /// Array theory (`QF_AX`/`QF_ABV`/`QF_ALIA`, mixed
    /// `QF_AUFBVLIA`): probed separately.
    pub arrays: bool,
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
            quantified: q.asserts.iter().any(|a| a.has_quantifier())
                || q.defs
                    .iter()
                    .any(|d| d.recursive || d.body.has_quantifier()),
            mutual_rec: q.has_mutual_recursion(),
            datatypes: !q.datatypes.is_empty(),
            fp: false,
            arrays: false,
        }
    }
    /// Needs for an SMT-LIB logic name (translator queries
    /// carry their own `(set-logic ...)`; the capability gate
    /// still needs the classification). Unknown logics are a
    /// named refusal, never a guess.
    pub fn from_logic_name(logic: &str) -> Result<QueryNeeds, String> {
        match logic {
            "QF_BV" => Ok(QueryNeeds {
                lia: false,
                bv: true,
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: false,
                arrays: false,
            }),
            "QF_LIA" | "QF_NIA" => Ok(QueryNeeds {
                lia: true,
                bv: false,
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: false,
                arrays: false,
            }),
            "QF_AUFBVLIA" | "QF_AUFBVNIA" => Ok(QueryNeeds {
                lia: true,
                bv: true,
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: false,
                arrays: false,
            }),
            "QF_AX" => Ok(QueryNeeds {
                lia: false,
                bv: false,
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: false,
                arrays: true,
            }),
            "QF_ABV" => Ok(QueryNeeds {
                lia: false,
                bv: true,
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: false,
                arrays: true,
            }),
            "QF_ALIA" | "QF_AUFLIA" => Ok(QueryNeeds {
                lia: true,
                bv: false,
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: false,
                arrays: true,
            }),
            "ALL" => Ok(QueryNeeds {
                lia: true,
                bv: true,
                quantified: true,
                mutual_rec: false,
                datatypes: false,
                fp: false,
                arrays: false,
            }),
            "QF_FP" => Ok(QueryNeeds {
                lia: false,
                bv: false,
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: true,
                arrays: false,
            }),
            "QF_BVFP" => Ok(QueryNeeds {
                lia: false,
                bv: true,
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: true,
                arrays: false,
            }),
            other => Err(format!("unknown SMT logic `{other}` (named refusal)")),
        }
    }

    pub fn logic_name(self) -> &'static str {
        if self.fp {
            return if self.bv { "QF_BVFP" } else { "QF_FP" };
        }
        if self.datatypes || self.quantified {
            return "ALL";
        }
        if self.arrays {
            return match (self.lia, self.bv) {
                (true, true) => "QF_AUFBVLIA",
                (true, false) => "QF_ALIA",
                (false, true) => "QF_ABV",
                (false, false) => "QF_AX",
            };
        }
        match (self.lia, self.bv) {
            (true, true) => "QF_AUFBVLIA",
            (true, false) => "QF_LIA",
            _ => "QF_BV",
        }
    }
    fn describe(self) -> String {
        if self.fp {
            return if self.bv {
                "floating-point + bitvector (QF_BVFP)".into()
            } else {
                "floating-point (QF_FP)".into()
            };
        }
        if self.arrays && self.quantified {
            return "quantified array theory (ALL)".into();
        }
        if self.arrays && !self.quantified {
            return format!("array theory ({})", self.logic_name());
        }
        if self.datatypes {
            return "inductive datatype (declare-datatypes, ALL)".into();
        }
        if self.mutual_rec {
            return "mutually recursive (define-funs-rec, ALL)".into();
        }
        if self.quantified {
            return "quantified/recursive (ALL)".into();
        }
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
    pub quantified: bool,
    pub mutual_rec: bool,
    pub datatypes: bool,
    pub fp: bool,
    pub arrays: bool,
    pub detail: String,
}

impl EngineCapabilities {
    pub fn supports(&self, needs: QueryNeeds) -> bool {
        if needs.fp {
            return self.fp;
        }
        if needs.arrays && needs.quantified {
            // Quantified array theory (structural family
            // proofs): both capabilities, neither alone
            // suffices.
            return self.arrays && self.quantified;
        }
        if needs.arrays && !needs.quantified {
            return self.arrays;
        }
        if needs.datatypes {
            return self.datatypes;
        }
        if needs.mutual_rec {
            return self.mutual_rec;
        }
        if needs.quantified {
            return self.quantified;
        }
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
    /// Opt-in proof cache (default `None` = uncached).
    /// Clones share the cache and its counters.
    pub proof_cache: Option<ProofCache>,
    /// Portfolio concurrency budget: maximum solver
    /// subprocesses in flight across one discharge's fresh
    /// legs (or one `check_many` batch). `1` (default) is
    /// the standing sequential discharge. Scheduling only;
    /// see the module docs for the await-all-legs rule.
    pub portfolio_workers: usize,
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
            proof_cache: None,
            portfolio_workers: 1,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> SolverConfig {
        self.timeout = timeout;
        self
    }

    /// Enable the proof cache for discharges under this
    /// config (see [`crate::proof_cache`]).
    pub fn with_proof_cache(mut self, cache: ProofCache) -> SolverConfig {
        self.proof_cache = Some(cache);
        self
    }

    /// Enable portfolio parallelism with a budget of
    /// `workers` concurrent solver subprocesses (default
    /// 1 = sequential). `0` and absurd budgets refuse by
    /// name at [`SolverConfig::check_shape`].
    pub fn with_portfolio_workers(mut self, workers: usize) -> SolverConfig {
        self.portfolio_workers = workers;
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
    pub fn from_env_map(get: &dyn Fn(&str) -> Option<String>) -> Result<SolverConfig, String> {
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
                if engines.iter().any(|e: &EngineConfig| e.kind == kind) {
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
                return Err("RATCHET_FORMAL_SOLVERS is empty (named refusal)".into());
            }
            cfg.engines = engines;
            // Vendored-seed patch: the base policy is
            // single-engine; check_shape below refuses any
            // selection that is not exactly [z3] by name.
        }
        if let Some(p) = get("RATCHET_FORMAL_AGREEMENT") {
            cfg.policy = AgreementPolicy::parse(&p)?;
        }
        if let Some(c) = get("RATCHET_FORMAL_PROOF_CACHE") {
            cfg.proof_cache = match c.trim() {
                "off" => None,
                "memory" => Some(ProofCache::memory_only()),
                "" => {
                    return Err(
                        "RATCHET_FORMAL_PROOF_CACHE is empty (expected a directory, `memory`, or `off`; named refusal)"
                            .into(),
                    )
                }
                dir => Some(ProofCache::new(dir)),
            };
        }
        if let Some(w) = get("RATCHET_FORMAL_PORTFOLIO_WORKERS") {
            let workers: usize = w.trim().parse().map_err(|_| {
                format!(
                    "RATCHET_FORMAL_PORTFOLIO_WORKERS=`{w}` is not a worker count (named refusal)"
                )
            })?;
            cfg.portfolio_workers = workers;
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
        // Portfolio > 1 would discharge concurrently; the host
        // bridge is one shared z3 context and every script
        // starts with (reset), so interleaved scripts would
        // corrupt each other. Sequential only, by name.
        if self.portfolio_workers != 1 {
            return Err(format!(
                "portfolio workers {} refused in the WHAT browser \
                 seed: env.smt_eval is one shared z3 context, \
                 discharge is sequential (named refusal)",
                self.portfolio_workers
            ));
        }
        // A directory-backed proof cache could answer from
        // guest files instead of the host z3; memory-only
        // memoization of this run's own host verdicts is the
        // only cache shape that validates here.
        if let Some(cache) = &self.proof_cache {
            if let Some(dir) = cache.dir() {
                return Err(format!(
                    "directory proof cache {} refused in the WHAT \
                     browser seed: verdicts must come from the \
                     host z3 via env.smt_eval, not guest files \
                     (memory cache only; named refusal)",
                    dir.display()
                ));
            }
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
        let cache = match &self.proof_cache {
            Some(c) => format!(", {}", c.describe()),
            None => String::new(),
        };
        let portfolio = if self.portfolio_workers > 1 {
            format!(", portfolio {} workers", self.portfolio_workers)
        } else {
            String::new()
        };
        format!(
            "solvers [{}], agreement {}, timeout {}s{cache}{portfolio}",
            self.engine_names(),
            self.policy.name(),
            self.timeout.as_secs()
        )
    }

    /// The counted verdict over discharge results
    /// (vendored-seed patch): check_shape admits exactly
    /// one engine, the host z3, so its definite verdict
    /// counts alone -- `Some(true)` (SAT) / `Some(false)`
    /// (UNSAT) -- and is never pair agreement. Unknown
    /// neither counts nor vetoes; definite disagreement
    /// in a hand-built result set is still `None`.
    pub fn agreed_verdict(results: &[SolverResult]) -> Option<bool> {
        let mut sat = 0usize;
        let mut unsat = 0usize;
        for r in results {
            if r.is_sat() {
                sat += 1;
            } else if r.is_unsat() {
                unsat += 1;
            }
        }
        match (sat, unsat) {
            (n, 0) if n >= 1 => Some(true),
            (0, n) if n >= 1 => Some(false),
            _ => None,
        }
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
        // Hold the cache lock across the probe: under
        // portfolio discharge many threads miss the cache at
        // once, and check-then-probe would stampede the same
        // engine with duplicate probe sets. Probing is
        // one-time per engine+program, so serializing it
        // costs nothing steady-state.
        let mut guard = cache.lock().expect("probe cache");
        if let Some(c) = guard
            .iter()
            .find(|c| c.kind == e.kind && c.program == e.program)
        {
            return c.clone();
        }
        let caps = self.probe_engine_uncached(e);
        guard.push(caps.clone());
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
                quantified: false,
                mutual_rec: false,
                datatypes: false,
                fp: false,
                arrays: false,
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
        let qf_bv = run(QueryNeeds {
            lia: false,
            bv: true,
            quantified: false,
            mutual_rec: false,
            datatypes: false,
            fp: false,
            arrays: false,
        });
        let qf_lia = run(QueryNeeds {
            lia: true,
            bv: false,
            quantified: false,
            mutual_rec: false,
            datatypes: false,
            fp: false,
            arrays: false,
        });
        let mixed = run(QueryNeeds {
            lia: true,
            bv: true,
            quantified: false,
            mutual_rec: false,
            datatypes: false,
            fp: false,
            arrays: false,
        });
        let quantified = run(QueryNeeds {
            lia: false,
            bv: false,
            quantified: true,
            mutual_rec: false,
            datatypes: false,
            fp: false,
            arrays: false,
        });
        let mutual_rec = run(QueryNeeds {
            lia: false,
            bv: false,
            quantified: true,
            mutual_rec: true,
            datatypes: false,
            fp: false,
            arrays: false,
        });
        let datatypes = run(QueryNeeds {
            lia: false,
            bv: false,
            quantified: true,
            mutual_rec: false,
            datatypes: true,
            fp: false,
            arrays: false,
        });
        // FP probe: raw SMT-LIB text (the Query AST has no
        // FP sort; crate::float emits its own text). The
        // representative pair covers QF_BVFP -- FP arithmetic
        // plus a BV reinterpret conversion -- so a pass
        // covers both QF_FP and the mixed logic. SAT leg:
        // commutativity instance; UNSAT leg: +0/-0 are
        // SMT-distinct, so asserting their SMT equality is
        // unsatisfiable in a correct FP theory.
        let fp = {
            let sat_text = "(set-logic QF_BVFP)\n\
                (declare-const probe_fx (_ FloatingPoint 8 24))\n\
                (declare-const probe_fb (_ BitVec 32))\n\
                (assert (fp.eq (fp.add RNE probe_fx ((_ to_fp 8 24) probe_fb)) \
                                 (fp.add RNE ((_ to_fp 8 24) probe_fb) probe_fx)))\n\
                (check-sat)\n(get-model)\n";
            let unsat_text = "(set-logic QF_FP)\n\
                (declare-const probe_fx (_ FloatingPoint 8 24))\n\
                (assert (= probe_fx probe_fx))\n\
                (assert (= (_ +zero 8 24) (_ -zero 8 24)))\n\
                (check-sat)\n(get-model)\n";
            let mut ok = true;
            for (text, want_sat) in [(sat_text, true), (unsat_text, false)] {
                match solver.check_smtlib(text) {
                    Ok(r) if want_sat && r.is_sat() => {}
                    Ok(r) if !want_sat && r.is_unsat() => {}
                    Ok(r) => {
                        detail = format!(
                            "{} QF_BVFP probe: expected {}, got {:?}",
                            e.kind.name(),
                            if want_sat { "sat" } else { "unsat" },
                            r.verdict
                        );
                        ok = false;
                        break;
                    }
                    Err(msg) => {
                        detail = format!(
                            "{} QF_BVFP probe refused: {msg}",
                            e.kind.name()
                        );
                        ok = false;
                        break;
                    }
                }
            }
            ok
        };
        // Array probe: raw SMT-LIB text (the Query AST has
        // no array sort; crate::array emits its own text).
        // QF_ABV pair: read-over-write at the stored index
        // is SAT, asserting the read differs is UNSAT in a
        // correct array theory.
        let arrays = {
            let sat_text = "(set-logic QF_ABV)\n\
                (declare-const probe_a (Array (_ BitVec 8) (_ BitVec 8)))\n\
                (declare-const probe_i (_ BitVec 8))\n\
                (assert (= (select (store probe_a probe_i (_ bv7 8)) probe_i) (_ bv7 8)))\n\
                (check-sat)\n(get-model)\n";
            let unsat_text = "(set-logic QF_ABV)\n\
                (declare-const probe_a (Array (_ BitVec 8) (_ BitVec 8)))\n\
                (declare-const probe_i (_ BitVec 8))\n\
                (assert (not (= (select (store probe_a probe_i (_ bv7 8)) probe_i) (_ bv7 8))))\n\
                (check-sat)\n(get-model)\n";
            let mut ok = true;
            for (text, want_sat) in [(sat_text, true), (unsat_text, false)] {
                match solver.check_smtlib(text) {
                    Ok(r) if want_sat && r.is_sat() => {}
                    Ok(r) if !want_sat && r.is_unsat() => {}
                    Ok(r) => {
                        detail = format!(
                            "{} QF_ABV probe: expected {}, got {:?}",
                            e.kind.name(),
                            if want_sat { "sat" } else { "unsat" },
                            r.verdict
                        );
                        ok = false;
                        break;
                    }
                    Err(msg) => {
                        detail = format!(
                            "{} QF_ABV probe refused: {msg}",
                            e.kind.name()
                        );
                        ok = false;
                        break;
                    }
                }
            }
            ok
        };
        EngineCapabilities {
            kind: e.kind,
            program: e.program.clone(),
            available: true,
            qf_bv,
            qf_lia,
            mixed,
            quantified,
            mutual_rec,
            datatypes,
            fp,
            arrays,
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
        self.discharge(QueryNeeds::of_query(q), &q.to_smtlib())
    }

    /// Discharge a pre-emitted SMT-LIB query text under this
    /// configuration (Tier 3 step 5 translator queries).
    /// `needs` names the logics the text uses, for the same
    /// capability gate `check` applies; pair-required
    /// agreement and absent-solver skip discipline are
    /// identical. The verdict class is the caller's to name
    /// (translator queries are `lean+smt`: Lean-stated spec,
    /// SMT-trusted discharge, no reconstruction claimed).
    pub fn check_smtlib(&self, text: &str, needs: QueryNeeds) -> Result<Vec<SolverResult>, String> {
        self.discharge(needs, text)
    }

    /// Discharge a batch of queries, one result vector per
    /// query in input order. With portfolio workers > 1 the
    /// queries run concurrently under the same total
    /// subprocess budget (split across concurrent queries,
    /// so a batch never exceeds the budget however the
    /// legs nest); with 1 worker this is exactly sequential
    /// `check` per query. Every query is discharged even if
    /// another errors (capability refusal, definite
    /// disagreement); the returned error is the lowest-index
    /// one, so the outcome is deterministic regardless of
    /// completion order. Pair-required counting per query
    /// is unchanged.
    pub fn check_many(
        &self,
        queries: &[Query],
    ) -> Result<Vec<Vec<SolverResult>>, String> {
        let texts: Vec<(QueryNeeds, String)> = queries
            .iter()
            .map(|q| (QueryNeeds::of_query(q), q.to_smtlib()))
            .collect();
        self.discharge_many(&texts)
    }

    /// [`SolverConfig::check_many`] over pre-emitted
    /// SMT-LIB texts with their capability needs.
    pub fn check_smtlib_many(
        &self,
        queries: &[(String, QueryNeeds)],
    ) -> Result<Vec<Vec<SolverResult>>, String> {
        let texts: Vec<(QueryNeeds, String)> =
            queries.iter().map(|(t, n)| (*n, t.clone())).collect();
        self.discharge_many(&texts)
    }

    fn discharge_many(
        &self,
        queries: &[(QueryNeeds, String)],
    ) -> Result<Vec<Vec<SolverResult>>, String> {
        self.check_shape()?;
        // Split the budget: `concurrent` queries in flight,
        // each allowed `leg_workers` concurrent legs, with
        // concurrent * leg_workers <= portfolio_workers.
        let concurrent = self.portfolio_workers.min(queries.len().max(1));
        let leg_workers = (self.portfolio_workers / concurrent).max(1);
        let results = run_bounded(queries, concurrent, |&(needs, ref text)| {
            self.discharge_with_leg_workers(needs, text, leg_workers)
        });
        let mut out = Vec::with_capacity(results.len());
        for r in results {
            out.push(r?);
        }
        Ok(out)
    }

    fn discharge(
        &self,
        needs: QueryNeeds,
        text: &str,
    ) -> Result<Vec<SolverResult>, String> {
        self.discharge_with_leg_workers(needs, text, self.portfolio_workers)
    }

    fn discharge_with_leg_workers(
        &self,
        needs: QueryNeeds,
        text: &str,
        leg_workers: usize,
    ) -> Result<Vec<SolverResult>, String> {
        self.check_shape()?;
        // Phase 1: proof-cache lookup per leg. A hit is a
        // definite verdict for this exact query text from
        // this engine kind + argv (+ version, when the
        // present engine reports one). It discharges even
        // if the engine is now absent, named `cached` on
        // the result; pair counting below is unchanged.
        let mut slots: Vec<Option<SolverResult>> = Vec::new();
        for e in &self.engines {
            let hit = self.proof_cache.as_ref().and_then(|cache| {
                let version = engine_version(e);
                cache.lookup(e, version.as_deref(), text)
            });
            slots.push(hit.map(|verdict| SolverResult {
                solver: e.kind.name().to_string(),
                verdict,
                elapsed: Duration::ZERO,
                cached: true,
            }));
        }
        // Phase 2: capability gate for present engines that
        // missed, before any fresh discharge (absent engines
        // keep the skip discipline; present-but-incapable
        // is the loud failure).
        for (e, slot) in self.engines.iter().zip(slots.iter()) {
            if slot.is_some() {
                continue;
            }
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
        // Phase 3: fresh discharge of misses, concurrently
        // under the leg budget when portfolio is enabled;
        // store definite legs only (the cache refuses
        // Unknown itself; a store failure is named, the
        // cache was explicitly enabled). Every leg is
        // awaited -- no early cancel on an agreeing pair,
        // an unseen leg could still disagree -- and results
        // reassemble in configuration order.
        let misses: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.is_none())
            .map(|(i, _)| i)
            .collect();
        let fresh = run_bounded(&misses, leg_workers, |&i| {
            let e = &self.engines[i];
            let solver = e.solver(self.timeout);
            let r = if solver.available() {
                solver
                    .check_smtlib(text)
                    .unwrap_or_else(|msg| SolverResult {
                        solver: e.kind.name().to_string(),
                        verdict: Verdict::Unknown(msg),
                        elapsed: Duration::ZERO,
                        cached: false,
                    })
            } else {
                SolverResult {
                    solver: e.kind.name().to_string(),
                    verdict: Verdict::Unknown(format!(
                        "solver absent: {} (SKIP, not a verdict)",
                        e.program
                    )),
                    elapsed: Duration::ZERO,
                    cached: false,
                }
            };
            if let Some(cache) = &self.proof_cache {
                if r.is_sat() || r.is_unsat() {
                    let version = engine_version(e).unwrap_or_default();
                    cache.store(e, &version, text, &r.verdict)?;
                }
            }
            Ok::<SolverResult, String>(r)
        });
        let mut fresh = fresh.into_iter();
        let mut results = Vec::new();
        for slot in slots {
            match slot {
                Some(r) => results.push(r),
                None => results.push(fresh.next().expect("one fresh leg per miss")?),
            }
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

/// Run `f` over `items` with at most `workers` concurrent
/// executions, returning results in input order. Work is
/// claimed through a shared index (no chunk barrier: a slow
/// item never stalls finished workers), and every item runs
/// even if another panics-free errors -- error selection is
/// the caller's, by index, deterministic. `workers == 1`
/// (or a single item) runs inline with no threads spawned,
/// which is the standing sequential discharge exactly.
fn run_bounded<T, R, F>(items: &[T], workers: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let workers = workers.min(items.len()).max(1);
    if workers == 1 {
        return items.iter().map(&f).collect();
    }
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<R>>> =
        items.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= items.len() {
                    break;
                }
                let r = f(&items[i]);
                *slots[i].lock().expect("portfolio slot") = Some(r);
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| slot.into_inner().expect("portfolio slot").expect("every item ran"))
        .collect()
}

/// Present engine's version string (`<program> --version`,
/// stdout+stderr trimmed), memoized per program file
/// (path + mtime + size, so a binary replaced mid-process
/// is re-probed and its cached legs stale out). `None`
/// when the program cannot be run or
/// reports nothing: the proof cache then accepts the
/// recorded version (absent-engine restore), and a fresh
/// definite leg is stored under the empty version, which
/// any later present engine's version stales out.
fn engine_version(e: &EngineConfig) -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<Vec<(String, Option<String>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let stamp = std::fs::metadata(&e.program)
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{}@{mtime}/{}", e.program, m.len())
        })
        .unwrap_or_else(|_| e.program.clone());
    if let Ok(guard) = cache.lock() {
        if let Some((_, v)) = guard.iter().find(|(p, _)| p == &stamp) {
            return v.clone();
        }
    }
    let version = std::process::Command::new(&e.program)
        .arg("--version")
        .output()
        .ok()
        .and_then(|out| {
            let mut s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.is_empty() {
                s = String::from_utf8_lossy(&out.stderr).trim().to_string();
            }
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        });
    if let Ok(mut guard) = cache.lock() {
        guard.push((stamp, version.clone()));
    }
    version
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
    if needs.mutual_rec {
        // define-funs-rec probe: mutually recursive
        // even/odd over BV8, through the same Query emission
        // as real discharge. Both legs are UNSAT-form: cvc5
        // proves UNSAT through recursive definitions but
        // returns Unknown on SAT (no model search through
        // define-funs-rec), and contract discharge asserts
        // the negation, so UNSAT legs are the capability
        // that matters.
        let n = Expr::bv_var("n", 8);
        let dec = Expr::sub(n.clone(), Expr::bv(1, 8));
        let is_zero = Expr::eq(n.clone(), Expr::bv(0, 8));
        let even = crate::smt::FunDef {
            name: "probe_is_even".into(),
            params: vec![("n".into(), Sort::Bv(8))],
            body: Expr::ite(
                is_zero.clone(),
                Expr::Bool(true),
                Expr::App("probe_is_odd".into(), vec![dec.clone()], Sort::Bool),
            ),
            recursive: true,
            datatypes: Vec::new(),
        };
        let odd = crate::smt::FunDef {
            name: "probe_is_odd".into(),
            params: vec![("n".into(), Sort::Bv(8))],
            body: Expr::ite(
                is_zero,
                Expr::Bool(false),
                Expr::App("probe_is_even".into(), vec![dec], Sort::Bool),
            ),
            recursive: true,
            datatypes: Vec::new(),
        };
        sat.define(even.clone());
        sat.define(odd.clone());
        sat.assert(Expr::App(
            "probe_is_odd".into(),
            vec![Expr::bv(4, 8)],
            Sort::Bool,
        ));
        unsat.define(even);
        unsat.define(odd);
        unsat.assert(Expr::App("probe_is_even".into(), vec![Expr::bv(4, 8)], Sort::Bool).not());
        return vec![(sat, false), (unsat, false)];
    }
    if needs.datatypes {
        // Datatype probe: recursive list, constructor
        // distinctness + selector projection. UNSAT-form
        // legs (discharge asserts negations).
        let dt = crate::smt::DataTypeDef::new(
            "ProbeList",
            vec![
                ("ProbeList_Nil".into(), Vec::new()),
                (
                    "ProbeList_Cons".into(),
                    vec![
                        ("ProbeList_Cons_0".into(), Sort::Bv(8)),
                        ("ProbeList_Cons_1".into(), Sort::Data("ProbeList")),
                    ],
                ),
            ],
        )
        .expect("probe datatype");
        let nil = dt.construct("ProbeList_Nil", Vec::new()).unwrap();
        let cons = dt
            .construct("ProbeList_Cons", vec![Expr::bv(7, 8), nil.clone()])
            .unwrap();
        sat.define_datatype(dt.clone());
        sat.assert(Expr::eq(cons.clone(), nil.clone()).not());
        unsat.define_datatype(dt.clone());
        unsat.assert(Expr::eq(
            dt.select("ProbeList_Cons", 0, cons).unwrap(),
            Expr::bv(8, 8),
        ));
        return vec![(sat, true), (unsat, false)];
    }
    if needs.quantified {
        let j = Expr::int_var("probe_j");
        sat.assert(Expr::forall(
            vec![("probe_j".into(), Sort::Int)],
            Expr::implies(
                Expr::uge(j.clone(), Expr::int(0)),
                Expr::uge(Expr::add(j.clone(), j.clone()), j),
            ),
        ));
        let i = Expr::int_var("probe_i");
        unsat.assert(Expr::forall(
            vec![("probe_i".into(), Sort::Int)],
            Expr::uge(Expr::add(i.clone(), i.clone()), i),
        ));
    }
    vec![(sat, true), (unsat, false)]
}
