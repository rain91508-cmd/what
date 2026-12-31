//! Counterexample -> FST waveform export, and counterexample
//! minimization (delta-debug shrink of a witness).
//!
//! A solver SAT verdict carries a model: assignments to
//! `name@cycle` variables. [`TransitionSystem::counterexample_trace`]
//! replays that witness concretely (witness inputs through
//! `eval_tick`, starting from the model's cycle-0 boundary
//! state when present, else the encoded init), so the trace
//! shows the state/inputs/outputs/leaves the transition
//! system itself computes — not raw solver assignments, which
//! may omit don't-cares. [`CexTrace::write_fst`] writes the
//! trace as an FST waveform openable in WHAT/GTKWave: one
//! scope per signal class under the component scope, a `clk`
//! toggling at half-cycle times (1 ns timescale, posedge at
//! odd times), and a `violation` marker asserted for the
//! whole first violating cycle. Per-obligation-class flags
//! and a `legal` flag ride along so the viewer shows *which*
//! obligation fired and whether the tick was legal stimulus.
//!
//! Callers who only want to choose an output directory use
//! [`TransitionSystem::write_counterexample_fst_in_dir`] (one
//! query) or [`TransitionSystem::write_counterexamples_fst_in_dir`]
//! (a batch, e.g. one query per failing contract). Files are
//! auto-named `<component>_<contract>_<class>_cycle<cycle>.fst`;
//! an existing file is never overwritten — collisions take a
//! `_2`, `_3`, ... suffix before the extension.
//!
//! The final row (cycle = depth) is the boundary state after
//! the last tick; inputs/outputs/leaves hold their last-cycle
//! values there (waveform hold convention), and `violation`
//! is deasserted.

use crate::smt::{Expr, Sort};
use crate::ts::TransitionSystem;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// One waveform signal: hierarchy path (last segment is the
/// variable name) and width in bits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CexSignal {
    pub path: Vec<String>,
    pub width: u32,
}

impl CexSignal {
    pub fn dotted(&self) -> String {
        self.path.join(".")
    }
}

/// A replayed counterexample trace: `cycles[t][i]` is signal
/// `i`'s value during cycle `t`, for `t` in `0..=depth`.
#[derive(Clone, Debug)]
pub struct CexTrace {
    pub name: String,
    pub signals: Vec<CexSignal>,
    pub cycles: Vec<Vec<u128>>,
    /// First cycle where `bad` (or any obligation class, when
    /// no explicit `bad` was given) fired, if any.
    pub violation_cycle: Option<usize>,
    /// Obligation classes violated per cycle (`violated[t]`,
    /// empty for the final boundary row).
    pub violated: Vec<Vec<String>>,
    /// Whether each tick's stimulus was legal (`legal[t]`,
    /// `true` for the final boundary row).
    pub legal: Vec<bool>,
}

impl CexTrace {
    pub fn depth(&self) -> usize {
        self.cycles.len().saturating_sub(1)
    }

    /// Obligation class segment for the auto file name: the
    /// classes violated at the first violating cycle, joined
    /// with `_` (`bad` when an explicit bad expression fired
    /// without an obligation class, `no_violation` when the
    /// replay never fired).
    pub fn violation_class(&self) -> String {
        match self.violation_cycle {
            Some(t) if !self.violated[t].is_empty() => self.violated[t]
                .iter()
                .map(|c| sanitize(c))
                .collect::<Vec<_>>()
                .join("_"),
            Some(_) => "bad".to_string(),
            None => "no_violation".to_string(),
        }
    }

    /// Auto file name for this trace under `contract`:
    /// `<component>_<contract>_<class>_cycle<cycle>.fst`
    /// (`cycle_none` when the replay never fired). Every
    /// segment is sanitized to `[A-Za-z0-9_]`, so contract
    /// names like `BypassQueueCL.enq` become
    /// `BypassQueueCL_enq`.
    pub fn auto_file_name(&self, contract: &str) -> String {
        let cycle = match self.violation_cycle {
            Some(t) => format!("cycle{t}"),
            None => "cycle_none".to_string(),
        };
        format!(
            "{}_{}_{}_{}.fst",
            sanitize(&self.name),
            sanitize(contract),
            self.violation_class(),
            cycle
        )
    }

    pub fn signal_index(&self, dotted: &str) -> Option<usize> {
        self.signals.iter().position(|s| s.dotted() == dotted)
    }

    pub fn value(&self, dotted: &str, cycle: usize) -> Option<u128> {
        let i = self.signal_index(dotted)?;
        self.cycles.get(cycle).map(|row| row[i])
    }

    /// Write the trace as FST. Times are half-cycles at a
    /// 1 ns timescale: cycle `t` spans times `2t` (clk low)
    /// to `2t+1` (clk high, the posedge), matching the
    /// simulator trace convention so WHAT/GTKWave show the
    /// same clocking. Width > 1 variables carry the
    /// `[msb:0]` range in their FST name (WHAT/KDB contract,
    /// same as `Sim::trace_fst`).
    pub fn write_fst(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        use fst_writer::{
            FstFileType, FstInfo, FstScopeType, FstSignalType, FstVarDirection, FstVarType,
        };
        let to_io = |e: fst_writer::FstWriteError| {
            std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
        };
        let date = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| format!("{}s since epoch", d.as_secs()))
            .unwrap_or_default();
        let info = FstInfo {
            start_time: 0,
            timescale_exponent: -9,
            version: concat!("ratchet-formal ", env!("CARGO_PKG_VERSION")).to_string(),
            date,
            file_type: FstFileType::Verilog,
        };
        let mut header = fst_writer::open_fst(path.as_ref(), &info).map_err(to_io)?;
        // Signals are already in scope-sorted order by
        // construction; sort defensively so scopes nest.
        let mut order: Vec<usize> = (0..self.signals.len()).collect();
        order.sort_by(|&a, &b| self.signals[a].path.cmp(&self.signals[b].path));
        let mut ids: Vec<Option<fst_writer::FstSignalId>> = vec![None; self.signals.len()];
        let mut scope_stack: Vec<String> = Vec::new();
        for &i in &order {
            let def = &self.signals[i];
            let (var_name, scope_path) = def.path.split_last().expect("signal path non-empty");
            let mut common = 0;
            while common < scope_stack.len()
                && common < scope_path.len()
                && scope_stack[common] == scope_path[common]
            {
                common += 1;
            }
            while scope_stack.len() > common {
                header.up_scope().map_err(to_io)?;
                scope_stack.pop();
            }
            while scope_stack.len() < scope_path.len() {
                let seg = scope_path[scope_stack.len()].clone();
                scope_stack.push(seg.clone());
                let scope_type = if scope_stack.len() == 1 {
                    FstScopeType::Module
                } else {
                    FstScopeType::Struct
                };
                header.scope(&seg, "", scope_type).map_err(to_io)?;
            }
            let fst_name = if def.width > 1 {
                format!("{var_name}[{}:0]", def.width - 1)
            } else {
                var_name.clone()
            };
            let id = header
                .var(
                    &fst_name,
                    FstSignalType::bit_vec(def.width),
                    FstVarType::Bit,
                    FstVarDirection::Implicit,
                    None,
                )
                .map_err(to_io)?;
            ids[i] = Some(id);
        }
        while !scope_stack.is_empty() {
            header.up_scope().map_err(to_io)?;
            scope_stack.pop();
        }
        let mut writer = header.finish().map_err(to_io)?;
        let clk = self.signal_index(&format!("{}.clk", sanitize(&self.name)));
        for (t, row) in self.cycles.iter().enumerate() {
            for half in 0..2u64 {
                writer.time_change(2 * t as u64 + half).map_err(to_io)?;
                for (i, def) in self.signals.iter().enumerate() {
                    let v = if Some(i) == clk { half as u128 } else { row[i] };
                    let leaf: Vec<u8> = (0..def.width)
                        .map(|k| {
                            let bit = def.width - 1 - k;
                            if bit < 128 && (v >> bit) & 1 == 1 {
                                b'1'
                            } else {
                                b'0'
                            }
                        })
                        .collect();
                    writer
                        .signal_change(ids[i].expect("declared"), &leaf)
                        .map_err(to_io)?;
                }
            }
        }
        let mut out = writer.finish().map_err(to_io)?;
        use std::io::Write;
        out.flush()
    }
}

fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("_{s}")
    } else {
        s
    }
}

/// Split a census name into scope segments on `.`, sanitizing
/// each segment for FST.
fn path_segments(name: &str) -> Vec<String> {
    name.split('.').map(sanitize).collect()
}

fn sort_width(sort: Sort, values: &[u128]) -> u32 {
    match sort {
        Sort::Bool => 1,
        Sort::Bv(w) => w.max(1),
        Sort::Data(name) => {
            panic!("counterexample FST: datatype sort `{name}` has no waveform width (named refusal)")
        }
        Sort::Int => {
            // Count-like projections: nonnegative and small in
            // practice. A negative model value arrives as
            // two's-complement u128; show the full width then.
            if values.iter().any(|&v| v >= (1u128 << 127)) {
                128
            } else {
                let bits = values
                    .iter()
                    .map(|&v| 128 - v.leading_zeros())
                    .max()
                    .unwrap_or(0);
                bits.max(32)
            }
        }
    }
}

/// One counterexample query for the batch auto-naming API:
/// the contract (or property/check) name that failed, its
/// solver model, the unroll depth, and the optional explicit
/// bad expression. One query produces one FST file.
pub struct CexFstQuery<'a> {
    pub contract: &'a str,
    pub model: &'a BTreeMap<String, u128>,
    pub depth: usize,
    pub bad: Option<&'a Expr>,
}

/// First non-existing path in `dir` for `file_name`: the name
/// itself, else `<stem>_2.fst`, `<stem>_3.fst`, ... Existing
/// files (earlier runs, earlier queries in a batch) are
/// never overwritten.
fn collision_free_path(dir: &Path, file_name: &str) -> PathBuf {
    let stem = file_name.strip_suffix(".fst").unwrap_or(file_name);
    let mut candidate = dir.join(file_name);
    let mut n = 2;
    while candidate.exists() {
        candidate = dir.join(format!("{stem}_{n}.fst"));
        n += 1;
    }
    candidate
}

impl TransitionSystem {
    /// Replay a solver model as a counterexample trace.
    ///
    /// `depth` is the unroll depth the model came from.
    /// `bad`, when given, is the one-tick bad expression whose
    /// first firing cycle the `violation` marker shows; when
    /// `None`, the marker shows the first cycle any safety
    /// obligation class fires. Replay starts from the model's
    /// cycle-0 boundary state where present (induction-step
    /// models), else the encoded init (BMC models).
    pub fn counterexample_trace(
        &self,
        model: &BTreeMap<String, u128>,
        depth: usize,
        bad: Option<&Expr>,
    ) -> CexTrace {
        let top = sanitize(&self.name);
        let init = self.initial_state();
        let mut state: BTreeMap<String, u128> = self
            .state
            .iter()
            .map(|v| {
                let val = model
                    .get(&format!("{}@0", v.name))
                    .copied()
                    .unwrap_or_else(|| init.get(&v.name).copied().unwrap_or(0));
                (v.name.clone(), val)
            })
            .collect();
        let witness = self.witness_inputs(model, depth);

        // Per-cycle raw values keyed by signal slot, filled
        // class by class below. Slot order = signal order.
        struct Slot {
            path: Vec<String>,
            sort: Sort,
        }
        let mut slots: Vec<Slot> = Vec::new();
        let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
        let mut add_slot = |slots: &mut Vec<Slot>, path: Vec<String>, sort: Sort| {
            let mut p = path;
            if !seen.insert(p.clone()) {
                let mut n = 2;
                loop {
                    let mut q = p.clone();
                    let last = q.last_mut().expect("path");
                    *last = format!("{last}_{n}");
                    if seen.insert(q.clone()) {
                        p = q;
                        break;
                    }
                    n += 1;
                }
            }
            slots.push(Slot { path: p, sort });
        };
        add_slot(&mut slots, vec![top.clone(), "clk".into()], Sort::Bool);
        add_slot(
            &mut slots,
            vec![top.clone(), "violation".into()],
            Sort::Bool,
        );
        add_slot(&mut slots, vec![top.clone(), "legal".into()], Sort::Bool);
        let state_base = slots.len();
        for v in &self.state {
            let mut p = vec![top.clone(), "state".into()];
            p.extend(path_segments(&v.name));
            add_slot(&mut slots, p, v.sort);
        }
        let input_base = slots.len();
        for v in &self.inputs {
            let mut p = vec![top.clone(), "inputs".into()];
            p.extend(path_segments(&v.name));
            add_slot(&mut slots, p, v.sort);
        }
        let output_base = slots.len();
        for (n, e) in &self.outputs {
            let mut p = vec![top.clone(), "outputs".into()];
            p.extend(path_segments(n));
            add_slot(&mut slots, p, e.sort());
        }
        let leaf_base = slots.len();
        for (n, e) in &self.leaves {
            let mut p = vec![top.clone(), "leaves".into()];
            p.extend(path_segments(n));
            add_slot(&mut slots, p, e.sort());
        }
        let obligation_base = slots.len();
        for (n, _) in &self.obligations {
            let mut p = vec![top.clone(), "obligations".into()];
            p.extend(path_segments(n));
            add_slot(&mut slots, p, Sort::Bool);
        }

        let mut cycles: Vec<Vec<u128>> = Vec::with_capacity(depth + 1);
        let mut violated: Vec<Vec<String>> = Vec::with_capacity(depth + 1);
        let mut legal: Vec<bool> = Vec::with_capacity(depth + 1);
        let mut violation_cycle: Option<usize> = None;
        let mut held: Vec<u128> = vec![0; slots.len()];
        for t in 0..depth {
            let inputs = &witness[t];
            let (env, next, outputs, tick_legal, tick_violated) = self.eval_tick(&state, inputs);
            let fired = match bad {
                Some(b) => b.eval(&env) != 0,
                None => !tick_violated.is_empty(),
            };
            if fired && violation_cycle.is_none() {
                violation_cycle = Some(t);
            }
            let mut row = vec![0u128; slots.len()];
            row[1] = u128::from(violation_cycle == Some(t));
            row[2] = u128::from(tick_legal);
            for (i, v) in self.state.iter().enumerate() {
                row[state_base + i] = state.get(&v.name).copied().unwrap_or(0);
            }
            for (i, v) in self.inputs.iter().enumerate() {
                row[input_base + i] = inputs.get(&v.name).copied().unwrap_or(0);
            }
            for (i, (n, _)) in self.outputs.iter().enumerate() {
                row[output_base + i] = outputs.get(n).copied().unwrap_or(0);
            }
            for (i, (_, e)) in self.leaves.iter().enumerate() {
                row[leaf_base + i] = e.eval(&env);
            }
            for (i, (n, _)) in self.obligations.iter().enumerate() {
                row[obligation_base + i] = u128::from(tick_violated.contains(n));
            }
            held = row.clone();
            cycles.push(row);
            violated.push(tick_violated);
            legal.push(tick_legal);
            state = next;
        }
        // Final boundary row: state after the last tick,
        // inputs/outputs/leaves held, marker deasserted.
        let mut row = held;
        row[1] = 0;
        row[2] = 1;
        for (i, v) in self.state.iter().enumerate() {
            row[state_base + i] = state.get(&v.name).copied().unwrap_or(0);
        }
        for i in obligation_base..slots.len() {
            row[i] = 0;
        }
        cycles.push(row);
        violated.push(Vec::new());
        legal.push(true);

        let signals: Vec<CexSignal> = slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let values: Vec<u128> = cycles.iter().map(|r| r[i]).collect();
                CexSignal {
                    path: s.path.clone(),
                    width: sort_width(s.sort, &values),
                }
            })
            .collect();
        CexTrace {
            name: self.name.clone(),
            signals,
            cycles,
            violation_cycle,
            violated,
            legal,
        }
    }

    /// Replay `model` and write it as an FST waveform at
    /// `path`, returning the trace for inspection. See
    /// [`TransitionSystem::counterexample_trace`].
    pub fn write_counterexample_fst(
        &self,
        model: &BTreeMap<String, u128>,
        depth: usize,
        bad: Option<&Expr>,
        path: impl AsRef<Path>,
    ) -> std::io::Result<CexTrace> {
        let trace = self.counterexample_trace(model, depth, bad);
        trace.write_fst(path)?;
        Ok(trace)
    }

    /// Replay `model` and write it as an FST waveform into
    /// directory `dir` under an auto-generated name,
    /// `<component>_<contract>_<class>_cycle<cycle>.fst`
    /// (see [`CexTrace::auto_file_name`]). The directory is
    /// created if missing; an existing file of the same name
    /// is never overwritten (collisions take `_2`, `_3`, ...
    /// suffixes). Returns the path written and the trace.
    pub fn write_counterexample_fst_in_dir(
        &self,
        dir: impl AsRef<Path>,
        contract: &str,
        model: &BTreeMap<String, u128>,
        depth: usize,
        bad: Option<&Expr>,
    ) -> std::io::Result<(PathBuf, CexTrace)> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let trace = self.counterexample_trace(model, depth, bad);
        let path = collision_free_path(dir, &trace.auto_file_name(contract));
        trace.write_fst(&path)?;
        Ok((path, trace))
    }

    /// Batch form for multiple failing contracts/checks:
    /// one auto-named FST per query in directory `dir`
    /// (created if missing), in query order. Queries whose
    /// auto names collide — same component, contract, class,
    /// and cycle — take `_2`, `_3`, ... suffixes rather than
    /// overwriting each other or earlier runs. Returns the
    /// `(path, trace)` pairs in query order.
    pub fn write_counterexamples_fst_in_dir(
        &self,
        dir: impl AsRef<Path>,
        queries: &[CexFstQuery<'_>],
    ) -> std::io::Result<Vec<(PathBuf, CexTrace)>> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let mut out = Vec::with_capacity(queries.len());
        for q in queries {
            let trace = self.counterexample_trace(q.model, q.depth, q.bad);
            let path = collision_free_path(dir, &trace.auto_file_name(q.contract));
            trace.write_fst(&path)?;
            out.push((path, trace));
        }
        Ok(out)
    }

    /// Differential replay check: every boundary-state and
    /// input value the model actually assigns must equal the
    /// replayed trace. Returns mismatch descriptions (empty =
    /// replay agrees with the solver witness). A mismatch
    /// means the model is not a trace of this transition
    /// system (wrong depth, stale encoding, or solver model
    /// for a different query) — the FST would mislead.
    pub fn counterexample_replay_mismatches(
        &self,
        model: &BTreeMap<String, u128>,
        trace: &CexTrace,
    ) -> Vec<String> {
        let top = sanitize(&self.name);
        let mut out = Vec::new();
        let mut check = |class: &str, name: &str, t: usize| {
            if let Some(&want) = model.get(&format!("{name}@{t}")) {
                let dotted = format!("{top}.{class}.{}", path_segments(name).join("."));
                match trace.value(&dotted, t) {
                    Some(got) if got == want => {}
                    Some(got) => out.push(format!("{name}@{t}: model {want} != replay {got}")),
                    None => out.push(format!("{name}@{t}: no trace signal {dotted}")),
                }
            }
        };
        for t in 0..=trace.depth() {
            for v in &self.state {
                check("state", &v.name, t);
            }
            if t < trace.depth() {
                for v in &self.inputs {
                    check("inputs", &v.name, t);
                }
            }
        }
        out
    }
}

/// Options for [`TransitionSystem::minimize_counterexample`].
/// Every move is accepted only when replay still fires the
/// same violation (the explicit `bad`, or the same
/// obligation classes at the first violating cycle) with a
/// legal prefix whenever the original prefix was legal.
#[derive(Clone, Copy, Debug)]
pub struct CexMinimizeOptions {
    /// Delta-debug removal of whole cycles (contiguous
    /// chunks, then single cycles) from the witness inputs.
    pub remove_cycles: bool,
    /// Greedily simplify each input value toward zero
    /// (zero, smaller powers of two, clearing set bits).
    pub simplify_inputs: bool,
    /// Try replacing a model-supplied cycle-0 state
    /// (induction-step witness) with the encoded init as a
    /// whole; accepted only when the violation survives, so
    /// a minimized trace that took this move is reachable
    /// from init. The initial state is otherwise never
    /// edited piecemeal, so an induction witness keeps the
    /// state its invariant was about.
    pub try_encoded_init: bool,
    /// Replay-trial budget. Exhausting it stops the search
    /// and reports `complete == false` on the result rather
    /// than claiming 1-minimality.
    pub max_trials: usize,
}

impl Default for CexMinimizeOptions {
    fn default() -> Self {
        CexMinimizeOptions {
            remove_cycles: true,
            simplify_inputs: true,
            try_encoded_init: true,
            max_trials: 100_000,
        }
    }
}

/// A minimized counterexample: the replayed trace, a solver
/// model map for it (feedable to the FST APIs; replay
/// mismatches against it are empty by construction), and
/// search statistics. When `complete` is true the witness
/// is 1-minimal for the enabled moves: no single cycle
/// removal and no single input simplification preserves
/// the violation. That is a local minimum, not a proof of
/// global minimality.
#[derive(Clone, Debug)]
pub struct MinimizedCex {
    pub trace: CexTrace,
    pub model: BTreeMap<String, u128>,
    /// Ticks in the minimized witness (`trace.depth()`).
    pub depth: usize,
    pub original_depth: usize,
    pub original_violation_cycle: usize,
    /// Candidate replays tried during the search.
    pub trials: usize,
    /// Moves accepted (cycle removals, input
    /// simplifications, init replacement).
    pub accepted_reductions: usize,
    /// `original_depth - depth`: suffix truncation after
    /// the first violation plus removed cycles.
    pub removed_cycles: usize,
    pub input_simplifications: usize,
    pub initial_state_replaced: bool,
    pub complete: bool,
}

/// One minimization candidate: fixed initial boundary state
/// plus per-cycle witness inputs.
#[derive(Clone)]
struct CexCandidate {
    init_state: BTreeMap<String, u128>,
    inputs: Vec<BTreeMap<String, u128>>,
}

impl TransitionSystem {
    /// Replay a candidate; `Some((violation_cycle, classes,
    /// legal_prefix))` at the first firing cycle, else
    /// `None`. Classes are the obligation classes violated
    /// at that cycle (possibly empty for an explicit `bad`
    /// with no obligation firing).
    fn cex_candidate_verdict(
        &self,
        cand: &CexCandidate,
        bad: Option<&Expr>,
    ) -> Option<(usize, Vec<String>, bool)> {
        let mut state = cand.init_state.clone();
        let mut legal_prefix = true;
        for (t, inputs) in cand.inputs.iter().enumerate() {
            let (env, next, _outputs, legal, violated) = self.eval_tick(&state, inputs);
            legal_prefix &= legal;
            let fired = match bad {
                Some(b) => b.eval(&env) != 0,
                None => !violated.is_empty(),
            };
            if fired {
                return Some((t, violated, legal_prefix));
            }
            state = next;
        }
        None
    }

    /// Minimize a counterexample witness by delta debugging:
    /// truncate after the first violation, remove cycles,
    /// and simplify input values, accepting a move only
    /// when concrete replay still fires the same violation
    /// (same obligation classes at the first violating
    /// cycle; legal prefix preserved when the original was
    /// legal). No solver calls: every candidate is decided
    /// by replay, so the result is a witness of this
    /// transition system by construction.
    ///
    /// Panics by name when the original model does not
    /// replay to a violation — there is nothing to shrink,
    /// and silently returning the input would mislead.
    pub fn minimize_counterexample(
        &self,
        model: &BTreeMap<String, u128>,
        depth: usize,
        bad: Option<&Expr>,
    ) -> MinimizedCex {
        self.minimize_counterexample_with_options(model, depth, bad, CexMinimizeOptions::default())
    }

    /// [`TransitionSystem::minimize_counterexample`] with
    /// explicit move/budget options.
    pub fn minimize_counterexample_with_options(
        &self,
        model: &BTreeMap<String, u128>,
        depth: usize,
        bad: Option<&Expr>,
        options: CexMinimizeOptions,
    ) -> MinimizedCex {
        let original_depth = depth;
        let encoded_init = self.initial_state();
        let full_init = |from_model: bool| -> BTreeMap<String, u128> {
            self.state
                .iter()
                .map(|v| {
                    let val = if from_model {
                        model
                            .get(&format!("{}@0", v.name))
                            .copied()
                            .unwrap_or_else(|| encoded_init.get(&v.name).copied().unwrap_or(0))
                    } else {
                        encoded_init.get(&v.name).copied().unwrap_or(0)
                    };
                    (v.name.clone(), val)
                })
                .collect()
        };
        let mut cand = CexCandidate {
            init_state: full_init(true),
            inputs: self.witness_inputs(model, depth),
        };
        let (orig_vc, target_classes, orig_legal) =
            self.cex_candidate_verdict(&cand, bad).unwrap_or_else(|| {
                panic!(
                    "counterexample minimization: model does not replay to a \
                     violation within depth {depth} (named refusal)"
                )
            });
        let require_legal = orig_legal;
        // Canonical form: nothing after the first violation.
        cand.inputs.truncate(orig_vc + 1);

        let mut trials = 0usize;
        let mut accepted = 0usize;
        let mut input_simplifications = 0usize;
        let mut initial_state_replaced = false;
        let mut budget_exhausted = false;

        // One trial: does this candidate preserve the
        // violation identity (and legality, when required)?
        // On acceptance the candidate is truncated to its
        // own first violation.
        macro_rules! preserves {
            ($trial:expr) => {{
                if trials >= options.max_trials {
                    budget_exhausted = true;
                    None
                } else {
                    trials += 1;
                    let mut trial = $trial;
                    match self.cex_candidate_verdict(&trial, bad) {
                        Some((vc, classes, legal))
                            if classes == target_classes && (!require_legal || legal) =>
                        {
                            trial.inputs.truncate(vc + 1);
                            Some(trial)
                        }
                        _ => None,
                    }
                }
            }};
        }

        if options.try_encoded_init {
            let encoded = full_init(false);
            if encoded != cand.init_state {
                let trial = CexCandidate {
                    init_state: encoded,
                    inputs: cand.inputs.clone(),
                };
                if let Some(trial) = preserves!(trial) {
                    cand = trial;
                    accepted += 1;
                    initial_state_replaced = true;
                }
            }
        }

        // Alternate cycle removal and input simplification
        // to a fixpoint: each can enable the other.
        loop {
            let mut changed = false;
            if options.remove_cycles {
                // Contiguous chunks first (ddmin), down to
                // single cycles; restart the scan at the same
                // chunk size after every acceptance.
                let mut chunk = cand.inputs.len() / 2;
                while chunk >= 1 && !budget_exhausted {
                    let mut i = 0;
                    while i + chunk <= cand.inputs.len() && cand.inputs.len() > 1 {
                        let keep = cand.inputs.len() - chunk;
                        if keep == 0 {
                            break;
                        }
                        let mut trial = cand.clone();
                        trial.inputs.drain(i..i + chunk);
                        match preserves!(trial) {
                            Some(trial) => {
                                cand = trial;
                                accepted += 1;
                                changed = true;
                                // Same i: a new chunk slid in.
                            }
                            None => i += chunk,
                        }
                        if budget_exhausted {
                            break;
                        }
                    }
                    chunk /= 2;
                }
            }
            if options.simplify_inputs && !budget_exhausted {
                for t in 0..cand.inputs.len() {
                    for v in &self.inputs {
                        loop {
                            let cur = cand.inputs[t].get(&v.name).copied().unwrap_or(0);
                            let mut took = false;
                            for simpler in simpler_values(cur, v.sort) {
                                let mut trial = cand.clone();
                                trial.inputs[t].insert(v.name.clone(), simpler);
                                if let Some(trial) = preserves!(trial) {
                                    cand = trial;
                                    accepted += 1;
                                    input_simplifications += 1;
                                    changed = true;
                                    took = true;
                                    break;
                                }
                                if budget_exhausted {
                                    break;
                                }
                            }
                            if !took || budget_exhausted {
                                break;
                            }
                            // The accepted trial may have
                            // truncated later cycles away.
                            if t >= cand.inputs.len() {
                                break;
                            }
                        }
                        if t >= cand.inputs.len() || budget_exhausted {
                            break;
                        }
                    }
                    if t >= cand.inputs.len() || budget_exhausted {
                        break;
                    }
                }
            }
            if !changed || budget_exhausted {
                break;
            }
        }

        // Materialize the model map by simulation so the
        // result feeds the FST/replay APIs directly.
        let depth = cand.inputs.len();
        let mut model_out: BTreeMap<String, u128> = BTreeMap::new();
        let mut state = cand.init_state.clone();
        for (t, inputs) in cand.inputs.iter().enumerate() {
            for v in &self.state {
                model_out.insert(
                    format!("{}@{t}", v.name),
                    state.get(&v.name).copied().unwrap_or(0),
                );
            }
            for v in &self.inputs {
                model_out.insert(
                    format!("{}@{t}", v.name),
                    inputs.get(&v.name).copied().unwrap_or(0),
                );
            }
            let (_env, next, _o, _l, _v) = self.eval_tick(&state, inputs);
            state = next;
        }
        for v in &self.state {
            model_out.insert(
                format!("{}@{depth}", v.name),
                state.get(&v.name).copied().unwrap_or(0),
            );
        }
        let trace = self.counterexample_trace(&model_out, depth, bad);
        debug_assert!(trace.violation_cycle.is_some());
        debug_assert!(self
            .counterexample_replay_mismatches(&model_out, &trace)
            .is_empty());
        MinimizedCex {
            trace,
            model: model_out,
            depth,
            original_depth,
            original_violation_cycle: orig_vc,
            trials,
            accepted_reductions: accepted,
            removed_cycles: original_depth - depth,
            input_simplifications,
            initial_state_replaced,
            complete: !budget_exhausted,
        }
    }

    /// Minimize, then write the minimized trace as an FST
    /// into directory `dir` under the auto-generated name
    /// (violation cycle of the minimized witness). Returns
    /// the path written and the minimization result.
    pub fn write_minimized_counterexample_fst_in_dir(
        &self,
        dir: impl AsRef<Path>,
        contract: &str,
        model: &BTreeMap<String, u128>,
        depth: usize,
        bad: Option<&Expr>,
    ) -> std::io::Result<(PathBuf, MinimizedCex)> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let minimized = self.minimize_counterexample(model, depth, bad);
        let path = collision_free_path(dir, &minimized.trace.auto_file_name(contract));
        minimized.trace.write_fst(&path)?;
        Ok((path, minimized))
    }
}

/// Values strictly simpler than `cur` for `sort`, simplest
/// first. Simplicity is lexicographic (popcount, value) for
/// unsigned sorts, so every accepted simplification
/// strictly decreases it and the search terminates. Int
/// values simplify toward zero in signed magnitude.
fn simpler_values(cur: u128, sort: Sort) -> Vec<u128> {
    let mut out: Vec<u128> = Vec::new();
    let mut push = |v: u128| {
        if v != cur && !out.contains(&v) {
            out.push(v);
        }
    };
    match sort {
        Sort::Bool => push(0),
        Sort::Bv(w) => {
            let mask = if w >= 128 { u128::MAX } else { (1u128 << w) - 1 };
            let cur = cur & mask;
            push(0);
            // Smaller powers of two, then clearing each set
            // bit (highest first).
            let mut p = 1u128;
            while p < cur {
                push(p);
                match p.checked_mul(2) {
                    Some(n) => p = n,
                    None => break,
                }
            }
            for bit in (0..128).rev() {
                if cur & (1u128 << bit) != 0 {
                    push(cur & !(1u128 << bit));
                }
            }
            out.retain(|&v| {
                (v.count_ones(), v) < (cur.count_ones(), cur) && v & !mask == 0
            });
            out.sort_by_key(|&v| (v.count_ones(), v));
        }
        Sort::Int => {
            let s = cur as i128;
            push(0);
            if s != 0 {
                push(s.signum() as u128);
                push((s / 2) as u128);
                push((s - s.signum()) as u128);
            }
            out.retain(|&v| (v as i128).unsigned_abs() < s.unsigned_abs());
            out.sort_by_key(|&v| (v as i128).unsigned_abs());
        }
        Sort::Data(name) => {
            panic!(
                "counterexample minimization: datatype sort `{name}` has no \
                 simpler values (named refusal)"
            )
        }
    }
    out
}
