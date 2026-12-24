//! Multi-seed regression runner: run the same test across seeds,
//! collect failures with their seed (the reproduction key), and
//! summarize. Coverage merge across seeds is [`Coverpoint::merge`]
//! applied by the caller, who owns the coverpoints.
//!
//! [`Coverpoint::merge`]: crate::coverage::Coverpoint::merge

use crate::executor::TestResult;

pub struct RegressionResult {
    pub name: String,
    pub seeds_run: usize,
    pub failures: Vec<(u64, TestResult)>,
}

impl RegressionResult {
    pub fn passed(&self) -> bool {
        self.failures.is_empty()
    }

    pub fn summary(&self) -> String {
        let mut out = format!(
            "regression {}: {}/{} seeds passed",
            self.name,
            self.seeds_run - self.failures.len(),
            self.seeds_run
        );
        for (seed, result) in &self.failures {
            out.push_str(&format!(
                "\n  FAIL seed {seed} ({} errors, {} cycles)",
                result.errors, result.cycles
            ));
        }
        out
    }
}

/// Run `make(seed)` for each seed. Every seed runs even after a
/// failure, so one regression reports all failing seeds at once.
pub fn run_regression(
    name: &str,
    seeds: &[u64],
    mut make: impl FnMut(u64) -> TestResult,
) -> RegressionResult {
    let mut failures = Vec::new();
    for &seed in seeds {
        let result = make(seed);
        if !result.passed {
            failures.push((seed, result));
        }
    }
    RegressionResult {
        name: name.to_string(),
        seeds_run: seeds.len(),
        failures,
    }
}

/// Seed list helper: `seed_range(1, 100)` is 1..=100.
pub fn seed_range(first: u64, count: u64) -> Vec<u64> {
    (first..first + count).collect()
}

/// Result of a traced run: test outcome plus the FST artifact.
pub struct TracedResult {
    pub result: crate::executor::TestResult,
    pub trace_path: std::path::PathBuf,
    pub trace_bytes: u64,
    pub trace_signals: Option<usize>,
}

/// Run a test with FST tracing enabled, finishing the trace
/// afterwards. Correlates the report (cycles, tap events,
/// objection trace) with a waveform artifact for debug: same
/// seed + knobs reproduce both.
pub fn run_test_traced(
    name: &str,
    sim: &mut ratchet::Sim,
    env: impl crate::executor::Component + 'static,
    config: crate::executor::RunConfig,
    trace_path: impl AsRef<std::path::Path>,
) -> std::io::Result<TracedResult> {
    let trace_path = trace_path.as_ref().to_path_buf();
    sim.trace_fst(&trace_path)?;
    let signals = sim.trace_signal_count();
    let result = crate::executor::run_test(name, sim, env, config);
    sim.trace_finish()?;
    let trace_bytes = std::fs::metadata(&trace_path)?.len();
    Ok(TracedResult {
        result,
        trace_path,
        trace_bytes,
        trace_signals: signals,
    })
}
