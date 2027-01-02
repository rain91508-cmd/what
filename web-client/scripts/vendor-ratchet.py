#!/usr/bin/env python3
"""Vendor the Ratchet seed sources into web-client/public/ratchet/.

WHAT compiles Ratchet models with the in-browser rustc, which cannot
load proc macros and has no cargo. So the browser needs, as plain
files it can fetch:

  - the ratchet / ratchet-derive / ratchet-stdlib / ratchet-kdb /
    ratchet-sv / ratchet-compose / ratchet-formal /
    ratchet-verify sources
    (unexpanded; ratchet-derive is a runtime dependency of the
    ratchet crate since the elaboration core moved into it —
    sim.rs calls ratchet_derive::elab — so it is seeded and
    compiled as an rlib like ratchet-sv, not only expanded from;
    ratchet-expand.wasm expands the macro-using files before rustc
    sees them; ratchet-sv, ratchet-compose and ratchet-formal
    use no ratchet macros
    and compile straight from the seed), and
  - the exact registry dependency sources those crates need
    (fst-writer and its transitive deps, plus unicode-ident /
    proc-macro2 / quote / syn for ratchet-sv + ratchet-formal),
    patched where the browser build cannot use the upstream form
    (fst-writer's thiserror derive; see PATCHES below for the full
    list, including the solver-subprocess patches).
    Files a seed .rs pulls in via include_str!/include_bytes!/include!
    from outside src/ are vendored too (twox-hash's README.md, its
    crate doc; ratchet-formal corpus.rs's ../../ratchet-stdlib/src/*
    includes, duplicated under ratchet-stdlib/src/), or the browser
    build would fail on the include.

Solver discharge in the browser is single-solver z3 through the
host import env.smt_eval (docs/z3.md): the vendored
ratchet-formal smt.rs/crg.rs/solver.rs are patched from solver
subprocesses to that bridge, and no two-solver agreement is
claimed from a browser run.

This script copies both from a ratchet checkout plus the local cargo
registry cache, and writes the manifests that pin what was copied:

  public/ratchet/
    src/{ratchet,ratchet_derive,ratchet_stdlib,ratchet_kdb,
         ratchet_sv,ratchet_compose,ratchet_formal,
         ratchet_verify}/*.rs
                                                   ratchet crates
    ratchet-stdlib/src/*.rs   corpus.rs include_str! duplicates
    deps/<crate>/src/**/*.rs                       registry deps
    seed-files.json   sorted relative paths of every seed file
                      (all .rs, plus any include_str! targets)
    PIN.json          ratchet commit, dep versions + checksums,
                      patches, build recipe, expand-wasm hash
    README.md         layout + update procedure
    THIRD-PARTY-NOTICES.txt
    ratchet-expand.wasm   (built by tools/ratchet-expand/build.sh;
                           preserved by this script, hashed into PIN)
    ratchet-frontend.wasm (Variant B frontend, built by
                           tools/ratchet-frontend/build.sh; preserved
                           and hashed likewise)
    host/{ratchet-host,elab,fst,kdb}.mjs
                          (JS host for frontend-emitted model wasm,
                           browser-patched by that build.sh;
                           preserved and hashed likewise)

Usage:
  python3 web-client/scripts/vendor-ratchet.py [ratchet-checkout]
      (default: ~/workspace/ratchet)

The dependency versions below are pinned here, not read from the
checkout: they are the versions the browser build recipe (editions,
feature cfgs, extern order -- recorded in PIN.json) was verified
against. If the checkout's Cargo.lock does not contain a pinned
version, this script fails rather than vendoring something untested.
Re-running is idempotent and deterministic (no timestamps); only the
generated paths above are replaced; ratchet-expand.wasm,
ratchet-frontend.wasm and host/ are kept (and hashed into PIN).
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
WEB_CLIENT = SCRIPT_DIR.parent
REPO = WEB_CLIENT.parent
DEST = WEB_CLIENT / "public" / "ratchet"
EXPAND_LOCK = REPO / "tools" / "ratchet-expand" / "Cargo.lock"

# (crate dir in the ratchet checkout, seed dir under public/ratchet/src)
# Build order: each crate's externs are built before it.
# ratchet-sv and ratchet-compose are here because ratchet-formal
# depends on them (compose_gate.rs); ratchet-verify's `example`
# feature is NOT built (it would need
# ratchet-stdlib as an extern; the expanded example.rs is vendored
# but cfg'd out), its `crg` feature IS (the CRG adapter over
# ratchet-formal).
RATCHET_CRATES = [
    # ratchet-derive first: the ratchet crate depends on it at
    # runtime (elab core + summary types), not only via macros.
    ("ratchet-derive", "ratchet_derive"),
    ("ratchet", "ratchet"),
    ("ratchet-stdlib", "ratchet_stdlib"),
    ("ratchet-kdb", "ratchet_kdb"),
    ("ratchet-sv", "ratchet_sv"),
    ("ratchet-compose", "ratchet_compose"),
    ("ratchet-formal", "ratchet_formal"),
    ("ratchet-verify", "ratchet_verify"),
]
# Build recipe for the ratchet crates (sequential rustc, no cargo):
# edition, --extern crate names, feature cfgs, and whether the
# sources pass through ratchet-expand first (ratchet-sv,
# ratchet-compose and ratchet-formal contain no ratchet macros
# -- only source text they parse -- so they compile straight
# from the seed; expanding
# them would only reprint 25k lines). ratchet additionally needs
# CARGO_PKG_VERSION in the environment (env! in src/sim.rs, the FST
# header version string); the script fills in the vendored version.
RATCHET_BUILD = {
    # No ratchet macros of its own; compiles straight from the
    # seed against the syn/quote/proc-macro2 chain (which the
    # sim/debug builds therefore also need now).
    "ratchet-derive": {"edition": "2021",
                       "externs": ["syn", "proc_macro2", "quote"],
                       "cfg": [], "expand": False},
    "ratchet": {"edition": "2021",
                "externs": ["fst_writer", "ratchet_derive"],
                "cfg": [], "expand": True},
    "ratchet-stdlib": {"edition": "2021", "externs": ["ratchet"],
                       "cfg": [], "expand": True},
    "ratchet-kdb": {"edition": "2021", "externs": ["ratchet"],
                    "cfg": [], "expand": True},
    "ratchet-sv": {"edition": "2021",
                   "externs": ["ratchet", "syn", "proc_macro2", "quote"],
                   "cfg": [], "expand": False, "patched": True},
    # No ratchet macros (only #[cl_interface] in doc comments);
    # compiles straight from the seed against ratchet alone.
    "ratchet-compose": {"edition": "2021", "externs": ["ratchet"],
                        "cfg": [], "expand": False},
    # fst_writer for cex.rs counterexample export, ratchet_compose
    # for compose_gate.rs (both upstream [dependencies]).
    "ratchet-formal": {"edition": "2021",
                       "externs": ["ratchet_sv", "ratchet_compose",
                                   "fst_writer", "syn", "proc_macro2",
                                   "quote"],
                       "cfg": [], "expand": False, "patched": True},
    "ratchet-verify": {"edition": "2021",
                       "externs": ["ratchet", "ratchet_formal"],
                       "cfg": ['feature="crg"'], "expand": True,
                       "patched": True},
}

# Registry dependencies, in build order (each entry's externs are
# built before it). cfg = feature cfgs cargo would have passed for
# the feature set ratchet's dependency graph selects.
DEPS = [
    # via miniz_oxide default-features=false: no "std" feature
    {"name": "adler2", "version": "2.0.1", "edition": "2021",
     "crate_name": "adler2", "cfg": [], "externs": []},
    # default features = with-alloc (no std)
    {"name": "miniz_oxide", "version": "0.9.1", "edition": "2021",
     "crate_name": "miniz_oxide", "cfg": ['feature="with-alloc"'],
     "externs": ["adler2"]},
    # via lz4_flex default-features=false + xxhash32 only
    {"name": "twox-hash", "version": "2.1.5", "edition": "2021",
     "crate_name": "twox_hash", "cfg": ['feature="xxhash32"'],
     "externs": []},
    # default features: std(=alloc), safe-encode, safe-decode, frame,
    # checked-decode
    {"name": "lz4_flex", "version": "0.14.2", "edition": "2021",
     "crate_name": "lz4_flex",
     "cfg": ['feature="std"', 'feature="alloc"', 'feature="safe-encode"',
             'feature="safe-decode"', 'feature="frame"',
             'feature="checked-decode"'],
     "externs": ["twox_hash"]},
    # edition 2024; thiserror derive patched out (see below)
    {"name": "fst-writer", "version": "0.3.2", "edition": "2024",
     "crate_name": "fst_writer", "cfg": [],
     "externs": ["lz4_flex", "miniz_oxide"], "patched": True},
    # --- ratchet-sv / ratchet-formal dependency chain ---
    # Deliberate divergence from the cargo graph: the `proc-macro`
    # feature of proc-macro2/quote/syn is OFF (there is no
    # libproc_macro in wasm32-wasip1; proc-macro2's fallback
    # implementation is what runs). Everything else matches the
    # features ratchet-sv/ratchet-formal select (syn full/parsing/
    # printing/visit -- visit is ratchet-formal's -- plus the
    # default derive/clone-impls; proc-macro2
    # span-locations, whose build.rs cfg `span_locations` is
    # passed by hand since no build script runs in the browser).
    {"name": "unicode-ident", "version": "1.0.27", "edition": "2021",
     "crate_name": "unicode_ident", "cfg": [], "externs": []},
    {"name": "proc-macro2", "version": "1.0.107", "edition": "2021",
     "crate_name": "proc_macro2",
     "cfg": ['feature="span-locations"', "span_locations"],
     "externs": ["unicode_ident"],
     "note": "proc-macro feature omitted (no libproc_macro in "
             "wasm32-wasip1; fallback implementation); "
             "span_locations is the cfg its build.rs emits for "
             "the span-locations feature, passed by hand"},
    {"name": "quote", "version": "1.0.47", "edition": "2021",
     "crate_name": "quote", "cfg": [], "externs": ["proc_macro2"],
     "note": "proc-macro feature omitted (see proc-macro2)"},
    {"name": "syn", "version": "2.0.119", "edition": "2021",
     "crate_name": "syn",
     "cfg": ['feature="clone-impls"', 'feature="derive"',
             'feature="full"', 'feature="parsing"',
             'feature="printing"', 'feature="visit"'],
     "externs": ["proc_macro2", "quote", "unicode_ident"],
     # src/gen/token.css is a documentation stylesheet, not
     # compiled or include_str!'d; the only non-.rs file dropped.
     "ignore": ["gen/token.css"],
     "note": "proc-macro feature omitted (see proc-macro2); "
             "src/gen/token.css (doc stylesheet) not vendored"},
]

# fst-writer's FstWriteError derives thiserror::Error; proc macros are
# unavailable to the in-browser rustc, so the vendored copy replaces
# the derive with hand-written Display/Error/From impls producing the
# same messages. Applied to deps/fst-writer/src/lib.rs after copying;
# the script fails if the upstream text no longer matches exactly.
FST_WRITER_PATCH_OLD = '''#[derive(Debug, thiserror::Error)]
pub enum FstWriteError {
    #[error("I/O operation failed")]
    Io(#[from] std::io::Error),
    #[error("The string is too large (max length: {0}): {1}")]
    StringTooLong(usize, String),
    #[error("Cannot change the time from {0} to {1}. Time must always increase!")]
    TimeDecrease(u64, u64),
    #[error("Invalid signal id: {0:?}")]
    InvalidSignalId(FstSignalId),
    #[error("Invalid bit-vector signal character: {0}")]
    InvalidCharacter(char),
}'''
FST_WRITER_PATCH_NEW = '''#[derive(Debug)]
pub enum FstWriteError {
    Io(std::io::Error),
    StringTooLong(usize, String),
    TimeDecrease(u64, u64),
    InvalidSignalId(FstSignalId),
    InvalidCharacter(char),
}
impl std::fmt::Display for FstWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(_) => write!(f, "I/O operation failed"),
            Self::StringTooLong(a, b) => {
                write!(f, "The string is too large (max length: {a}): {b}")
            }
            Self::TimeDecrease(a, b) => write!(
                f,
                "Cannot change the time from {a} to {b}. Time must always increase!"
            ),
            Self::InvalidSignalId(id) => write!(f, "Invalid signal id: {id:?}"),
            Self::InvalidCharacter(c) => {
                write!(f, "Invalid bit-vector signal character: {c}")
            }
        }
    }
}
impl std::error::Error for FstWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}
impl From<std::io::Error> for FstWriteError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}'''

# --- solver-subprocess patches: single-solver z3 via env.smt_eval ---
# Upstream ratchet-formal discharges SMT queries by spawning solver
# subprocesses (z3 + cvc5 pair agreement for formal verdicts, one
# incremental session for CRG sampling). The browser has no
# subprocesses and exactly one solver: z3 behind the synchronous
# host import env.smt_eval(ptr, len, outPtr, outCap) -> len
# (docs/z3.md), one persistent context per guest run. The patches
# below rewire smt.rs (discharge), crg.rs (CRG Session), and
# solver.rs (configuration) to that bridge, with (reset)+replay
# per query for isolation on the shared context, and refuse every
# non-z3 / pair shape by name so a browser verdict is never
# mistaken for a cross-checked one. Exact-text and anchored-block
# replacements; the script fails if upstream text drifts.

SMT_HOST_BRIDGE = r'''
/// Host solver bridge (vendored-seed patch): the WHAT shell
/// provides one synchronous host import,
/// `env.smt_eval(ptr, len, outPtr, outCap) -> len` (docs/z3.md),
/// backed by a single z3 context per guest run. The request is
/// UTF-8 SMT-LIB; the response is z3's verbatim output. A return
/// value larger in magnitude than `outCap` is the full response
/// (or, negative, host-error message) length, held by the host
/// and drained with `smt_eval(0, 0, outPtr, biggerCap)` without
/// re-evaluating. Requests/responses are capped at 1 MiB by the
/// host buffer; larger scripts are chunked here at command
/// boundaries (the context persists across calls, so chunking
/// between commands is safe) and the responses concatenated.
///
/// Isolation: the context is shared by every smt_eval user in
/// the guest, so callers here always start their script with
/// `(reset)` and replay their full declarations/assertions per
/// query (see crg::Session) -- no state leaks between a CRG
/// session, a formal discharge, and a capability probe, at the
/// cost of replaying the script per query.
#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    fn smt_eval(ptr: *const u8, len: i32, out_ptr: *mut u8, out_cap: i32) -> i32;
}

pub(crate) fn host_smt_eval(script: &str) -> Result<String, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = script;
        Err("env.smt_eval host import is only available in the \
             WHAT browser shell (wasm32, single-solver z3); this \
             native build of the vendored seed cannot discharge \
             SMT queries -- use upstream ratchet-formal natively"
            .to_string())
    }
    #[cfg(target_arch = "wasm32")]
    {
        if script.is_empty() {
            // An empty request is the host's drain call, not an
            // evaluation; never send one as a script.
            return Ok(String::new());
        }
        // Host buffer cap is 1 MiB (1_048_512 usable); stay under.
        // Chunk only at command boundaries (paren depth back to
        // zero at a newline): the host parses each call's text as
        // complete commands on the persistent context, so a
        // command split across calls is a parse error, while
        // declarations/assertions chunked between commands are
        // safe. A single command over the cap refuses by name.
        const CHUNK: usize = 1_000_000;
        let mut response = String::new();
        let mut rest = script;
        loop {
            let (chunk, tail) = if rest.len() <= CHUNK {
                (rest, "")
            } else {
                match command_boundary(rest, CHUNK) {
                    Some(cut) => rest.split_at(cut),
                    None => {
                        return Err(format!(
                            "env.smt_eval: single SMT-LIB command over \
                             the {CHUNK}-byte host request chunk cap; \
                             refused by name"
                        ));
                    }
                }
            };
            response.push_str(&host_smt_eval_once(chunk)?);
            if tail.is_empty() {
                return Ok(response);
            }
            rest = tail;
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn host_smt_eval_once(request: &str) -> Result<String, String> {
    let mut buf = vec![0u8; 64 * 1024];
    let n = unsafe {
        smt_eval(
            request.as_ptr(),
            request.len() as i32,
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    let full = n.unsigned_abs() as usize;
    if full > buf.len() {
        if full > 64 * 1024 * 1024 {
            return Err(format!(
                "env.smt_eval: host response length {full} over the \
                 64 MiB guest cap; refused by name"
            ));
        }
        buf.resize(full, 0);
        // Drain the held response; do not resend the request
        // (evaluation has side effects on the z3 context).
        let m = unsafe {
            smt_eval(core::ptr::null(), 0, buf.as_mut_ptr(), buf.len() as i32)
        };
        if m.unsigned_abs() as usize != full || (m < 0) != (n < 0) {
            return Err(format!(
                "env.smt_eval: drain returned {m}, expected {n}; \
                 host bridge protocol failure"
            ));
        }
    }
    let text = String::from_utf8_lossy(&buf[..full]).into_owned();
    if n < 0 {
        Err(format!("env.smt_eval host error: {text}"))
    } else {
        Ok(text)
    }
}

/// Last offset <= `cap` at which a complete SMT-LIB command has
/// just ended (paren depth zero at a newline), or None if the
/// first command alone exceeds `cap`. Quoted symbols |...| and
/// string literals "..." are skipped so parens inside them do
/// not count.
#[cfg(target_arch = "wasm32")]
fn command_boundary(script: &str, cap: usize) -> Option<usize> {
    let bytes = script.as_bytes();
    let mut depth: i64 = 0;
    let mut i = 0;
    let mut best = None;
    while i < bytes.len() && i <= cap {
        match bytes[i] {
            b'|' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'|' {
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'"' {
                        if bytes.get(i + 1) == Some(&b'"') {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'\n' if depth == 0 && i > 0 => best = Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    best.filter(|&cut| cut <= cap)
}
'''

SMT_SOLVER_CHECK_NEW = r'''    pub fn available(&self) -> bool {
        // Vendored-seed patch: the only engine is the host z3
        // behind env.smt_eval, present exactly when this code
        // runs as a wasm32 guest in the WHAT shell. A missing
        // bridge surfaces as a named host error at discharge /
        // probe time, never as a fabricated verdict.
        self.name == "z3" && cfg!(target_arch = "wasm32")
    }
    pub fn check(&self, q: &Query) -> Result<SolverResult, String> {
        self.check_smtlib(&q.to_smtlib())
    }

    /// Discharge a pre-emitted SMT-LIB query text through the
    /// host bridge (vendored-seed patch; upstream spawns the
    /// engine subprocess). The text must carry its own
    /// `(set-logic ...)`, declarations, `(check-sat)` and
    /// `(get-model)`, exactly as upstream.
    pub fn check_smtlib(&self, input: &str) -> Result<SolverResult, String> {
        if self.name != "z3" {
            return Err(format!(
                "{}: not available in the WHAT browser seed \
                 (single-solver z3 via env.smt_eval; no {} engine) \
                 -- named refusal, not a verdict",
                self.name, self.name
            ));
        }
        let input = input.to_string();
        if let Ok(path) = std::env::var("RATCHET_FORMAL_DUMP_QUERY") {
            let _ = std::fs::write(&path, &input);
        }
        // Per-query timeout (env, default 120s) as an SMT-LIB
        // option: the host call is synchronous and cannot be
        // interrupted from the guest, so z3 itself enforces the
        // bound and reports `unknown` past it.
        let timeout_secs: u64 = match self.timeout {
            Some(d) => d.as_secs().max(1),
            None => std::env::var("RATCHET_FORMAL_SOLVER_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(120),
        };
        // (reset) first: the host z3 context is shared by every
        // smt_eval user in this guest (see host_smt_eval). The
        // timeout option goes after the text's own (set-logic)
        // line when it leads with one (Query::to_smtlib does),
        // else right after (reset), before the text.
        let script = match input.split_once('\n') {
            Some((logic, rest)) if logic.trim_start().starts_with("(set-logic") => {
                format!(
                    "(reset)\n{logic}\n(set-option :timeout {})\n{rest}",
                    timeout_secs * 1000
                )
            }
            _ => format!(
                "(reset)\n(set-option :timeout {})\n{input}",
                timeout_secs * 1000
            ),
        };
        let t0 = Instant::now();
        let stdout =
            host_smt_eval(&script).map_err(|e| format!("{}: {e}", self.name))?;
        let elapsed = t0.elapsed();
        let verdict = parse_verdict(&stdout)
            .ok_or_else(|| format!("{}: unparseable output: {stdout}", self.name))?;
        Ok(SolverResult {
            solver: self.name.clone(),
            verdict,
            elapsed,
            cached: false,
        })
    }
}
'''

SMT_CHECK_STRICT_NEW = r'''#[allow(dead_code)]
fn check_both_strict(q: &Query) -> (SolverResult, SolverResult) {
    // Vendored-seed patch: single-solver z3; the second slot is
    // the named no-second-engine Unknown, as in check_both.
    let z = Solver::z3().check(q).expect("z3 host discharge");
    assert!(
        z.is_sat() || z.is_unsat(),
        "z3 returned unknown: {:?}",
        z.verdict
    );
    let none = SolverResult {
        solver: "none (single-engine policy)".into(),
        verdict: Verdict::Unknown(
            "single-engine agreement policy: no second engine configured (explicit user configuration, not a pair verdict)"
                .into(),
        ),
        elapsed: Duration::ZERO,
        cached: false,
    };
    (z, none)
}
'''

CRG_SESSION_NEW = r'''/// One CRG solver session over the host bridge (vendored-seed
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

'''

SOLVER_RS_HEADER_NEW = r'''//! Solver-selection configuration (vendored-seed patch): the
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
'''

SOLVER_CHECK_SHAPE_NEW = r'''    pub fn check_shape(&self) -> Result<(), String> {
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

'''

# Exact-text patches: (seed-relative file, [(old, new), ...]).
# Anchored-block patches are applied in apply_seed_patches().
EXACT_PATCHES = [
    ("src/ratchet_formal/lib.rs", [(
        "//! semantics encoding for the stdlib subset, SMT discharge\n"
        "//! via SMT-LIB subprocesses (two-solver agreement), and an",
        "//! semantics encoding for the stdlib subset, SMT discharge\n"
        "//! via the env.smt_eval host bridge (single-solver z3 in\n"
        "//! the WHAT browser seed; no two-solver agreement), and an",
    )]),
    ("src/ratchet_formal/smt.rs", [
        (
            "//! SMT expression AST, SMT-LIB emission, and solver subprocess\n"
            "//! driver (spike ruling: SMT-LIB text to solver subprocesses, no\n"
            "//! solver-binding crate, two-solver agreement on final verdicts).",
            "//! SMT expression AST, SMT-LIB emission, and solver discharge\n"
            "//! through the WHAT host import `env.smt_eval` (vendored-seed\n"
            "//! patch: single solver, z3, provided by the shell host; no\n"
            "//! subprocess, no solver-binding crate, and no second-solver\n"
            "//! agreement claim -- a verdict here is z3's alone).",
        ),
        (
            "use std::collections::BTreeMap;\n"
            "use std::fmt;\n"
            "use std::io::Write;\n"
            "use std::process::{Command, Stdio};\n"
            "use std::time::{Duration, Instant};",
            "use std::collections::BTreeMap;\n"
            "use std::fmt;\n"
            "use std::time::{Duration, Instant};\n"
            + SMT_HOST_BRIDGE,
        ),
        (
            "/// A solver subprocess: SMT-LIB on stdin, verdict + model on\n"
            "/// stdout. Both z3 and cvc5 accept this shape.",
            "/// A solver engine: SMT-LIB discharge through the host\n"
            "/// bridge (vendored-seed patch). Only z3 exists in the\n"
            "/// browser; `program`/`args` are retained for API\n"
            "/// compatibility and unused, and non-z3 engines refuse\n"
            "/// by name at discharge.",
        ),
        (
            "/// Solver-absent discipline, mirroring ratchet-sv tool\n"
            "/// discovery: absent solvers print explicit SKIP lines (never a\n"
            "/// silent pass, never a panic on spawn);\n"
            "/// `RATCHET_FORMAL_REQUIRE_SOLVERS=1` makes absence a failure\n"
            "/// for callers that check `require_solvers()`.",
            "/// Solver-absent discipline (vendored-seed patch): the\n"
            "/// single host z3 is absent exactly when this code is not\n"
            "/// a wasm32 guest in the WHAT shell; absence prints\n"
            "/// explicit SKIP lines (never a silent pass);\n"
            "/// `RATCHET_FORMAL_REQUIRE_SOLVERS=1` makes absence a\n"
            "/// failure for callers that check `require_solvers()`.",
        ),
        (
            "/// Run both solvers; agreement is required on every final\n"
            "/// verdict (standing ruling). Absent solvers and spawn\n"
            "/// failures yield Unknown results (never panic-on-spawn);\n"
            "/// disagreement between two definite verdicts is an\n"
            "/// encoder/solver bug and still panics, naming both.",
            "/// Discharge through the configured engines (vendored-seed\n"
            "/// patch: exactly one, the host z3; the second slot is\n"
            "/// the named no-second-engine Unknown). The name is\n"
            "/// retained for upstream callers; no agreement between\n"
            "/// solvers is checked or claimed in the browser.",
        ),
        (
            '"solver absent: {} (SKIP, not a verdict)"',
            '"solver absent: {} (SKIP, not a verdict; single-solver z3 via env.smt_eval)"',
        ),
    ]),
    ("src/ratchet_formal/crg.rs", [
        (
            "//! Solver discipline mirrors C1: SMT-LIB subprocess, no solver\n"
            "//! binding, zero new dependencies. Sampling uses one solver\n"
            "//! (z3 preferred: its unsat cores drive pin-dropping; cvc5\n"
            "//! fallback drops by priority without a core) because legality\n"
            "//! is proven per sample by the concrete evaluator, not by\n"
            "//! two-solver agreement. Solver absence is a named error here\n"
            "//! (tests gate with `solver_gate` skip lines as in C1).",
            "//! Solver discipline (vendored-seed patch): one solver, z3,\n"
            "//! through the `env.smt_eval` host bridge (docs/z3.md); no\n"
            "//! subprocess, no solver binding, no cvc5 fallback, and no\n"
            "//! two-solver agreement claim. Its unsat cores drive\n"
            "//! pin-dropping; legality is proven per sample by the\n"
            "//! concrete evaluator. Solver absence is a named error here\n"
            "//! (tests gate with `solver_gate` skip lines as in C1).",
        ),
        (
            "use std::collections::BTreeMap;\n"
            "use std::io::{BufRead, BufReader, Write};\n"
            "use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};\n"
            "use std::time::{Duration, Instant};",
            "use std::collections::BTreeMap;\n"
            "use std::time::{Duration, Instant};",
        ),
        (
            "    /// Solver-selection config (formal layer Gate S). Default:\n"
            "    /// read from the environment at session open; sampling\n"
            "    /// uses the first configured engine that is available and\n"
            "    /// supports the needed logic (capability-probed), since\n"
            "    /// legality is proven per sample by concrete self-check\n"
            "    /// rather than pair agreement.",
            "    /// Solver-selection config (formal layer Gate S). Default:\n"
            "    /// read from the environment at session open; in the\n"
            "    /// browser seed the only valid configuration is\n"
            "    /// single-engine z3 (capability-probed through the host\n"
            "    /// bridge), since legality is proven per sample by\n"
            "    /// concrete self-check rather than pair agreement.",
        ),
        (
            "    /// G1 comparison mode: fresh solver subprocess per sample\n"
            "    /// instead of one incremental session.",
            "    /// G1 comparison mode: fresh session (transcript rebuilt\n"
            "    /// from declarations) per sample instead of one\n"
            "    /// incremental session.",
        ),
        (
            "impl Drop for Session {\n"
            "    fn drop(&mut self) {\n"
            "        let _ = self.send(\"(exit)\");\n"
            "        let _ = self.child.kill();\n"
            "        let _ = self.child.wait();\n"
            "    }\n"
            "}",
            "// No Drop impl (vendored-seed patch): the host context is\n"
            "// reset by the next query's replay, so a dropped session\n"
            "// leaves no subprocess to kill.",
        ),
    ]),
    ("src/ratchet_formal/solver.rs", [
        (
            "/// A supported SMT-LIB subprocess engine.",
            "/// An SMT-LIB engine kind. Only Z3 is available in the\n"
            "/// WHAT browser seed; the other kinds are retained for\n"
            "/// API compatibility and refused by name at\n"
            "/// configuration/discharge (vendored-seed patch).",
        ),
        (
            "    /// Standing ruling (default; engine-pair re-ruling\n"
            "    /// 2026-12-25): any two independent engines agreeing on\n"
            "    /// a definite verdict -- distinct engine kinds, not a\n"
            "    /// named pair -- and definite disagreement between any\n"
            "    /// two is a hard failure.\n"
            "    PairRequired,",
            "    /// Upstream standing ruling: at least two engines.\n"
            "    /// Refused by name in the WHAT browser seed, which has\n"
            "    /// exactly one engine (vendored-seed patch).\n"
            "    PairRequired,",
        ),
        (
            "    /// Standing default: z3 + cvc5, pair-required, 120 s.\n"
            "    /// Path-env overrides apply; selection does not change.\n"
            "    pub fn default_pair() -> SolverConfig {\n"
            "        SolverConfig {\n"
            "            engines: vec![\n"
            "                EngineConfig::new(EngineKind::Z3),\n"
            "                EngineConfig::new(EngineKind::Cvc5),\n"
            "            ],\n"
            "            timeout: Duration::from_secs(120),\n"
            "            policy: AgreementPolicy::PairRequired,\n"
            "            proof_cache: None,\n"
            "            portfolio_workers: 1,\n"
            "        }\n"
            "    }",
            "    /// Vendored-seed patch: the name is retained for API\n"
            "    /// compatibility, but the browser default is the single\n"
            "    /// host z3 (env.smt_eval), single-engine policy, 120 s.\n"
            "    /// There is no second solver to pair with.\n"
            "    pub fn default_pair() -> SolverConfig {\n"
            "        SolverConfig::single(EngineKind::Z3)\n"
            "    }",
        ),
        (
            "    /// Read configuration from the process environment.\n"
            "    /// Unset selection variables reproduce the standing\n"
            "    /// default exactly; a malformed selection is a named\n"
            "    /// error, never a silent fallback.",
            "    /// Read configuration from the process environment.\n"
            "    /// Unset selection variables reproduce the browser\n"
            "    /// default (single-engine z3) exactly; a malformed or\n"
            "    /// non-z3/pair selection is a named error at\n"
            "    /// `check_shape`, never a silent fallback.",
        ),
        (
            "            cfg.engines = engines;\n"
            "            // Selecting exactly one engine without naming a\n"
            "            // policy is still pair-required by default: the\n"
            "            // policy check below then refuses by name rather\n"
            "            // than silently weakening to single-engine.",
            "            cfg.engines = engines;\n"
            "            // Vendored-seed patch: the base policy is\n"
            "            // single-engine; check_shape below refuses any\n"
            "            // selection that is not exactly [z3] by name.",
        ),
        (
            "    /// Probe every configured engine on representative\n"
            "    /// SAT + UNSAT queries per logic. Probing runs the real\n"
            "    /// subprocess dialect (the same SMT-LIB emission as\n"
            "    /// discharge), so a pass means the engine answers this\n"
            "    /// crate's queries, not just that the binary exists.",
            "    /// Probe every configured engine on representative\n"
            "    /// SAT + UNSAT queries per logic. Probing runs the real\n"
            "    /// discharge dialect (the same SMT-LIB emission, through\n"
            "    /// the env.smt_eval host bridge), so a pass means the\n"
            "    /// host z3 answers this crate's queries, not just that\n"
            "    /// the import exists.",
        ),
        (
            "                detail: format!(\n"
            "                    \"{} not found (set {} or PATH)\",\n"
            "                    e.kind.name(),\n"
            "                    e.kind.path_env()\n"
            "                ),",
            "                detail: format!(\n"
            "                    \"{} unavailable in the WHAT browser seed \\\n"
            "                     (single-solver z3 via env.smt_eval)\",\n"
            "                    e.kind.name()\n"
            "                ),",
        ),
        (
            "    /// Are all configured engines present? Prints the\n"
            "    /// explicit SKIP line per absent engine (never silent).",
            "    /// Are all configured engines present (in the browser:\n"
            "    /// is this a wasm32 guest with the host z3 bridge)?\n"
            "    /// Prints the explicit SKIP line per absent engine\n"
            "    /// (never silent).",
        ),
        (
            "                eprintln!(\n"
            "                    \"SKIP: {} not found (set {} or PATH); formal discharge not run\",\n"
            "                    e.kind.name(),\n"
            "                    e.kind.path_env()\n"
            "                );",
            "                eprintln!(\n"
            "                    \"SKIP: {} unavailable (single-solver z3 via \\\n"
            "                     env.smt_eval in the WHAT shell); formal \\\n"
            "                     discharge not run\",\n"
            "                    e.kind.name()\n"
            "                );",
        ),
        (
            "    /// gate on availability / `RATCHET_FORMAL_REQUIRE_SOLVERS`\n"
            "    /// as before). Definite disagreement under pair-required\n"
            "    /// is a named `Err` carrying both verdicts.",
            "    /// gate on availability / `RATCHET_FORMAL_REQUIRE_SOLVERS`\n"
            "    /// as before). Vendored-seed patch: check_shape has\n"
            "    /// already refused every non-single-z3 shape, so there\n"
            "    /// is no pair-disagreement leg in the browser.",
        ),
        (
            "    /// The counted pair-required verdict over discharge\n"
            "    /// results, per the 2026-12-25 engine-pair ruling:\n"
            "    /// `Some(true)` (SAT) / `Some(false)` (UNSAT) when at\n"
            "    /// least two independent engines return that definite\n"
            "    /// verdict and no engine returns the opposite definite\n"
            "    /// verdict. Unknown legs neither count nor veto. One\n"
            "    /// definite leg alone is `None` -- never proven.\n"
            "    /// (Definite disagreement is already a hard `Err` in\n"
            "    /// discharge; this also returns `None` for it so a\n"
            "    /// caller inspecting raw results cannot count it.)\n"
            "    pub fn agreed_verdict(results: &[SolverResult]) -> Option<bool> {\n"
            "        let mut sat = 0usize;\n"
            "        let mut unsat = 0usize;\n"
            "        for r in results {\n"
            "            if r.is_sat() {\n"
            "                sat += 1;\n"
            "            } else if r.is_unsat() {\n"
            "                unsat += 1;\n"
            "            }\n"
            "        }\n"
            "        match (sat, unsat) {\n"
            "            (n, 0) if n >= 2 => Some(true),\n"
            "            (0, n) if n >= 2 => Some(false),\n"
            "            _ => None,\n"
            "        }\n"
            "    }",
            "    /// The counted verdict over discharge results\n"
            "    /// (vendored-seed patch): check_shape admits exactly\n"
            "    /// one engine, the host z3, so its definite verdict\n"
            "    /// counts alone -- `Some(true)` (SAT) / `Some(false)`\n"
            "    /// (UNSAT) -- and is never pair agreement. Unknown\n"
            "    /// neither counts nor vetoes; definite disagreement\n"
            "    /// in a hand-built result set is still `None`.\n"
            "    pub fn agreed_verdict(results: &[SolverResult]) -> Option<bool> {\n"
            "        let mut sat = 0usize;\n"
            "        let mut unsat = 0usize;\n"
            "        for r in results {\n"
            "            if r.is_sat() {\n"
            "                sat += 1;\n"
            "            } else if r.is_unsat() {\n"
            "                unsat += 1;\n"
            "            }\n"
            "        }\n"
            "        match (sat, unsat) {\n"
            "            (n, 0) if n >= 1 => Some(true),\n"
            "            (0, n) if n >= 1 => Some(false),\n"
            "            _ => None,\n"
            "        }\n"
            "    }",
        ),
    ]),
    ("src/ratchet_formal/contract.rs", [
        (
            "//! - Trusted base: the encoder (tick semantics, call-point\n"
            "//!   snapshots, derived readiness), the summary derivation\n"
            "//!   behind the schedule, and the solver pair's agreement.",
            "//! - Trusted base: the encoder (tick semantics, call-point\n"
            "//!   snapshots, derived readiness), the summary derivation\n"
            "//!   behind the schedule, and -- in the WHAT browser seed\n"
            "//!   (vendored-seed patch) -- the single host z3's verdict;\n"
            "//!   there is no solver-pair agreement to lean on here.",
        ),
        (
            "/// Verdict of one discharge leg: both solvers' results.\n"
            "pub type Leg = (SolverResult, SolverResult);\n"
            "\n"
            "pub fn leg_unsat(leg: &Leg) -> bool {\n"
            "    leg.0.is_unsat() && leg.1.is_unsat()\n"
            "}\n"
            "pub fn leg_sat(leg: &Leg) -> bool {\n"
            "    leg.0.is_sat() && leg.1.is_sat()\n"
            "}",
            "/// Verdict of one discharge leg (vendored-seed patch:\n"
            "/// single-solver z3 in the browser; the second slot is\n"
            "/// the named no-second-engine Unknown, retained for API\n"
            "/// shape and never counted as agreement).\n"
            "pub type Leg = (SolverResult, SolverResult);\n"
            "\n"
            "pub fn leg_unsat(leg: &Leg) -> bool {\n"
            "    leg.0.is_unsat()\n"
            "}\n"
            "pub fn leg_sat(leg: &Leg) -> bool {\n"
            "    leg.0.is_sat()\n"
            "}",
        ),
        (
            "    format!(\n"
            "        \"{}/{} ({:.3}s/{:.3}s)\",\n"
            "        v(&leg.0),\n"
            "        v(&leg.1),\n"
            "        leg.0.elapsed.as_secs_f64(),\n"
            "        leg.1.elapsed.as_secs_f64()\n"
            "    )",
            "    format!(\n"
            "        \"{}:{} (single-solver; second slot {}:{})\",\n"
            "        leg.0.solver,\n"
            "        v(&leg.0),\n"
            "        leg.1.solver,\n"
            "        v(&leg.1)\n"
            "    )",
        ),
    ]),
    ("src/ratchet_formal/ts.rs", [
        (
            "    /// Bounded model checking: is `bad` (one-tick expression)\n"
            "    /// reachable within `depth` ticks from init? Two-solver.",
            "    /// Bounded model checking: is `bad` (one-tick expression)\n"
            "    /// reachable within `depth` ticks from init?\n"
            "    /// Single-solver z3 in the browser seed (vendored-seed\n"
            "    /// patch; second slot is the no-second-engine Unknown).",
        ),
        (
            "    /// One-step induction of invariant `inv` (state expression):\n"
            "    /// init => inv, and inv ∧ tick => inv'. Returns\n"
            "    /// (base, step) solver pairs.",
            "    /// One-step induction of invariant `inv` (state expression):\n"
            "    /// init => inv, and inv ∧ tick => inv'. Returns\n"
            "    /// (base, step) discharge legs (single-solver z3 in the\n"
            "    /// browser seed).",
        ),
        (
            "            format!(\n"
            "                \"{:?} (z3 {:.3}s, cvc5 {:.3}s)\",",
            "            format!(\n"
            "                \"{:?} ({} {:.3}s, {} {:.3}s)\",",
        ),
        (
            "                p.0.elapsed.as_secs_f64(),\n"
            "                p.1.elapsed.as_secs_f64()",
            "                p.0.solver,\n"
            "                p.0.elapsed.as_secs_f64(),\n"
            "                p.1.solver,\n"
            "                p.1.elapsed.as_secs_f64()",
        ),
    ]),
    ("src/ratchet_formal/refine.rs", [
        (
            "//! Discharge is SymbiYosys `prove` (k-induction, smtbmc\n"
            "//! engines; pair-required -- any two independent engines\n"
            "//! agreeing, engine-pair ruling 2026-12-25, default\n"
            "//! z3+cvc5) plus a BMC base check from reset.",
            "//! Discharge is SymbiYosys `prove` (k-induction, smtbmc\n"
            "//! engines; upstream pair-required, any two independent\n"
            "//! engines agreeing) plus a BMC base check from reset.\n"
            "//! Vendored-seed patch: that\n"
            "//! SV-tool leg has no browser equivalent (no yosys/sby\n"
            "//! subprocesses in WHAT) and skips/refuses by name here;\n"
            "//! no refinement verdict is claimed from a browser run.",
        ),
        (
            "//! yosys/sby translation, and solver-pair agreement. The",
            "//! yosys/sby translation, and (upstream) solver-pair\n"
            "//! agreement. The",
        ),
    ]),
    ("src/ratchet_verify/crg.rs", [(
        "//! Requires an SMT solver at runtime (z3 preferred;\n"
        "//! `RATCHET_FORMAL_Z3` path override). Solver absence and",
        "//! Requires the single host z3 at runtime (env.smt_eval in\n"
        "//! the WHAT shell; no second solver). Solver absence and",
    )]),
    ("src/ratchet_sv/fuzz.rs", [(
        "fn repo_root() -> PathBuf {\n"
        "    // crates/ratchet-sv -> repo root.\n"
        "    PathBuf::from(env!(\"CARGO_MANIFEST_DIR\"))\n"
        "        .parent()\n"
        "        .and_then(|p| p.parent())\n"
        "        .map(|p| p.to_path_buf())\n"
        "        .unwrap_or_else(|| PathBuf::from(\".\"))\n"
        "}",
        "fn repo_root() -> PathBuf {\n"
        "    // Vendored-seed patch: no cargo manifest dir in the\n"
        "    // browser build (env!(\"CARGO_MANIFEST_DIR\") is\n"
        "    // unavailable to the shell rustc); SV fuzz tool\n"
        "    // discovery falls back to the project root, where the\n"
        "    // tools are absent and the fuzz legs skip/refuse by\n"
        "    // name as upstream.\n"
        "    match option_env!(\"CARGO_MANIFEST_DIR\") {\n"
        "        Some(dir) => PathBuf::from(dir)\n"
        "            .parent()\n"
        "            .and_then(|p| p.parent())\n"
        "            .map(|p| p.to_path_buf())\n"
        "            .unwrap_or_else(|| PathBuf::from(\".\")),\n"
        "        None => PathBuf::from(\".\"),\n"
        "    }\n"
        "}",
    )]),
]

PATCHES = [
    {
        "crate": "fst-writer 0.3.2",
        "file": "deps/fst-writer/src/lib.rs",
        "description": (
            "Removed the thiserror::Error derive on FstWriteError (proc "
            "macros are unavailable to the in-browser rustc) and replaced "
            "it with hand-written Display, std::error::Error, and "
            "From<std::io::Error> impls producing identical messages."
        ),
    },
    {
        "crate": "ratchet-formal",
        "file": "src/ratchet_formal/smt.rs",
        "description": (
            "Solver discharge rewired from subprocesses to the "
            "env.smt_eval host import (single-solver z3, docs/z3.md): "
            "host_smt_eval bridge with 1 MiB request chunking and "
            "held-response drain, (reset) before each query for "
            "isolation on the shared host context, per-query timeout "
            "as z3's :timeout option, non-z3 engines refused by name, "
            "check and check_smtlib (pre-emitted SMT-LIB text) both "
            "discharge through the bridge, "
            "check_both/check_both_strict no longer claim two-solver "
            "agreement (second slot is the named no-second-engine "
            "Unknown). Native (non-wasm32) builds compile but every "
            "discharge is a named error; use upstream natively."
        ),
    },
    {
        "crate": "ratchet-formal",
        "file": "src/ratchet_formal/crg.rs",
        "description": (
            "CRG Session rewired from a persistent solver subprocess "
            "to transcript replay over env.smt_eval: declarations and "
            "base assertions are kept as a transcript, push/pop are "
            "guest-side transcript truncation (bounded transcript), "
            "and each check-sat(-assuming)/get-value/get-unsat-core "
            "replays (reset)+transcript+query (get-* also replays "
            "the last check) on the single host z3. No cvc5 fallback; "
            "non-z3 sessions refused by name. declare/push/pop/"
            "assert/check/get method bodies are upstream verbatim."
        ),
    },
    {
        "crate": "ratchet-formal",
        "file": "src/ratchet_formal/solver.rs",
        "description": (
            "Solver configuration pinned to the browser's single "
            "engine: default is single-engine z3 (default_pair name "
            "retained, body replaced), and check_shape refuses pair "
            "policy, multiple engines, non-z3 engines, portfolio "
            "workers != 1 (concurrent discharge would interleave "
            "(reset) scripts on the one shared host context), and "
            "directory-backed proof caches (verdicts from guest "
            "files; memory-only memoization validates) by name, "
            "so RATCHET_FORMAL_SOLVERS/AGREEMENT/PORTFOLIO_WORKERS/"
            "PROOF_CACHE cannot smuggle a two-solver or non-host "
            "claim into a browser run. agreed_verdict counts the "
            "single host-z3 definite leg alone (never pair "
            "agreement), so array/float/data-induction legs are "
            "not permanently Unknown in the browser. Capability probing "
            "runs through the host bridge. lib.rs header updated to "
            "match (no two-solver agreement)."
        ),
    },
    {
        "crate": "ratchet-formal",
        "file": "src/ratchet_formal/{contract,ts,refine}.rs",
        "description": (
            "Single-solver leg semantics: contract leg_unsat/leg_sat "
            "count the host z3 verdict alone (upstream required both "
            "solvers, which could never pass in the browser), leg/"
            "safety summaries label results by their actual solver "
            "names instead of hardcoded z3/cvc5, and the trusted-base "
            "/ refinement docs state that pair agreement and the "
            "yosys/sby leg do not run in the browser."
        ),
    },
    {
        "crate": "ratchet-verify",
        "file": "src/ratchet_verify/crg.rs",
        "description": (
            "Doc only: CRG adapter states the single host z3 "
            "(env.smt_eval) instead of a preferred solver with a "
            "path override. No code change."
        ),
    },
    {
        "crate": "ratchet-sv",
        "file": "src/ratchet_sv/fuzz.rs",
        "description": (
            "env!(\"CARGO_MANIFEST_DIR\") in repo_root() replaced "
            "with option_env! + project-root fallback: the shell "
            "rustc has no cargo manifest dir, and the SV fuzz tools "
            "are absent in the browser, so those legs skip/refuse "
            "by name as upstream."
        ),
    },
]

UPDATE_PROCEDURE = [
    "Update the ratchet checkout to the commit to vendor.",
    "Re-copy crates/ratchet-derive from that checkout into "
    "tools/ratchet-expand/vendor/ratchet-derive/ (src/lib.rs and "
    "LICENSE-MIT/LICENSE-APACHE verbatim; keep the pinned Cargo.toml "
    "and README.md there).",
    "Rebuild the expander: tools/ratchet-expand/build.sh (installs "
    "web-client/public/ratchet/ratchet-expand.wasm).",
    "Rebuild the Variant B frontend + JS host: "
    "tools/ratchet-frontend/build.sh <ratchet-checkout> (installs "
    "ratchet-frontend.wasm and host/*.mjs, browser-patched; it "
    "refuses a checkout that is not at the PIN commit, so run it "
    "after the re-vendor below has updated the pin, then re-run "
    "the vendor script once more to record the new hashes).",
    "Re-vendor the seed: python3 web-client/scripts/vendor-ratchet.py "
    "<ratchet-checkout> (refreshes src/, deps/, seed-files.json, "
    "PIN.json including the new wasm sha256, README.md, "
    "THIRD-PARTY-NOTICES.txt).",
    "Verify: expand the vendored stdlib/verify trees with the new "
    "ratchet-expand.wasm and check no ratchet macro tokens remain; "
    "build a model end to end in the browser shell, including "
    "`make crg`, `make formal` (single-solver z3 via env.smt_eval) "
    "and `make frontend` (Variant B emit-tb-wasm + ratchet-run) "
    "in ratchet-picorv32.",
    "Commit the seed, PIN.json, ratchet-expand.wasm, "
    "ratchet-frontend.wasm, host/*.mjs, and the vendored "
    "ratchet-derive together so the pin always matches the tree.",
]

GENERATED = ["src", "deps", "ratchet-stdlib", "seed-files.json",
             "PIN.json", "README.md", "THIRD-PARTY-NOTICES.txt"]


def fail(msg):
    print(f"ERROR: {msg}", file=sys.stderr)
    sys.exit(1)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def read_toml(path):
    with open(path, "rb") as f:
        return tomllib.load(f)


def git(checkout, *args):
    r = subprocess.run(["git", "-C", str(checkout), *args],
                       capture_output=True, text=True)
    if r.returncode != 0:
        fail(f"git {' '.join(args)} in {checkout}: {r.stderr.strip()}")
    return r.stdout.strip()


def registry_crate_dir(name, version):
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    roots = sorted((cargo_home / "registry" / "src").glob("index.crates.io-*"))
    for root in roots:
        d = root / f"{name}-{version}"
        if d.is_dir():
            return d
    fail(f"{name} {version} not found in the cargo registry cache "
         f"({cargo_home}/registry/src); run `cargo fetch` in a project "
         f"depending on it first")


def crate_license(crate_dir):
    """License expression from the registry crate's original manifest."""
    orig = crate_dir / "Cargo.toml.orig"
    manifest = read_toml(orig if orig.exists() else crate_dir / "Cargo.toml")
    lic = manifest.get("package", {}).get("license")
    if not lic:
        fail(f"no license field in {crate_dir}/Cargo.toml.orig")
    return lic


def license_texts(crate_dir):
    """[(file name, text)] for LICENSE* files, identical texts merged."""
    by_text = {}
    for p in sorted(crate_dir.iterdir()):
        if p.is_file() and p.name.upper().startswith("LICENSE"):
            by_text.setdefault(p.read_text(), []).append(p.name)
    if not by_text:
        fail(f"no LICENSE file in {crate_dir}")
    return [(", ".join(names), text) for text, names in by_text.items()]


def lock_checksums(lock_path):
    """{(name, version): checksum} for registry packages in a Cargo.lock."""
    out = {}
    for pkg in read_toml(lock_path).get("package", []):
        if "checksum" in pkg:
            out[(pkg["name"], pkg["version"])] = pkg["checksum"]
    return out


INCLUDE_RE = re.compile(
    r'include(?:_str|_bytes)?!\s*\(\s*"([^"]+)"\s*\)')


def copy_rs_tree(src, dst, what, ignore=()):
    """Copy .rs files from src to dst preserving structure.

    Fails on anything else under src: a non-.rs file (include_str!
    data, a build script's output) would silently break the browser
    build if dropped, so vendoring must stop and be re-thought.
    The only exception is an explicit per-dependency `ignore` list
    of src-relative paths known not to be compiled or included
    (today: syn's src/gen/token.css documentation stylesheet).
    include_str!/include_bytes!/include! targets are copied as well,
    at the same relative position to dst as they hold to src --
    twox-hash's crate doc is include_str!("../README.md"), and
    ratchet-formal corpus.rs includes ../../ratchet-stdlib/src/*.rs
    (duplicated under ratchet-stdlib/src/ in the seed); without
    those files the browser build fails. Returns (copied .rs
    paths, copied extra paths), both relative to DEST.
    """
    copied = []
    extras = []
    for p in sorted(src.rglob("*")):
        if p.is_dir():
            continue
        if p.relative_to(src).as_posix() in ignore:
            continue
        if p.suffix != ".rs":
            fail(f"{what}: unexpected non-.rs file {p}; the seed copies "
                 f"only .rs sources, check whether the browser build "
                 f"needs this file")
        rel = p.relative_to(src)
        target = dst / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(p, target)
        copied.append(target.relative_to(DEST).as_posix())
        for inc in INCLUDE_RE.findall(p.read_text()):
            inc_src = (p.parent / inc).resolve()
            if not inc_src.is_file():
                fail(f"{what}: {p} includes {inc!r}, which does not "
                     f"exist at {inc_src}")
            inc_dst = Path(os.path.normpath(
                dst / os.path.relpath(inc_src, src.resolve())))
            if DEST.resolve() not in inc_dst.resolve().parents:
                fail(f"{what}: {p} includes {inc!r} ({inc_src}), which "
                     f"would land outside the seed at {inc_dst}; "
                     f"cannot vendor that")
            if inc_dst.resolve() == target.resolve():
                continue
            if not inc_dst.exists():
                inc_dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(inc_src, inc_dst)
            rel_dst = inc_dst.relative_to(DEST).as_posix()
            if rel_dst not in copied and rel_dst not in extras:
                extras.append(rel_dst)
    if not copied:
        fail(f"{what}: no .rs files under {src}")
    return copied, extras


def apply_exact(path, old, new, what):
    text = path.read_text()
    if text.count(old) != 1:
        fail(f"{what}: patch does not apply cleanly to {path} "
             f"({text.count(old)} matches); upstream changed, "
             f"update the patch in vendor-ratchet.py")
    path.write_text(text.replace(old, new))


def apply_block(path, start_marker, end_marker, new, what, must_contain):
    """Replace text[start_marker:end_marker] with `new`.

    For large upstream blocks (a whole impl) whose replacement is
    wholesale: markers must be unique and the old block must
    still contain the expected signatures, so an upstream
    restructure fails vendoring instead of silently dropping
    changed semantics.
    """
    text = path.read_text()
    if text.count(start_marker) != 1 or text.count(end_marker) != 1:
        fail(f"{what}: patch anchors not unique in {path}; upstream "
             f"changed, update the patch in vendor-ratchet.py")
    start = text.index(start_marker)
    end = text.index(end_marker)
    if end <= start:
        fail(f"{what}: patch anchors out of order in {path}")
    old_block = text[start:end]
    for needle in must_contain:
        if needle not in old_block:
            fail(f"{what}: expected {needle!r} in the block being "
                 f"replaced in {path}; upstream changed, update "
                 f"the patch in vendor-ratchet.py")
    path.write_text(text[:start] + new + text[end:])


def apply_seed_patches():
    """Apply every patch in PATCHES to the copied seed tree."""
    apply_exact(DEST / "deps" / "fst-writer" / "src" / "lib.rs",
                FST_WRITER_PATCH_OLD, FST_WRITER_PATCH_NEW,
                "fst-writer thiserror")
    for rel, pairs in EXACT_PATCHES:
        for old, new in pairs:
            apply_exact(DEST / rel, old, new, rel)
    smt = DEST / "src" / "ratchet_formal" / "smt.rs"
    apply_block(
        smt,
        "    pub fn available(&self) -> bool {",
        "\n/// Solver-absent discipline",
        SMT_SOLVER_CHECK_NEW,
        "ratchet-formal smt.rs Solver::available/check",
        ["Command::new", "parse_verdict", "pub fn check(&self",
         "pub fn check_smtlib(&self"],
    )
    apply_block(
        smt,
        "#[allow(dead_code)]\nfn check_both_strict",
        "\nfn parse_verdict",
        SMT_CHECK_STRICT_NEW,
        "ratchet-formal smt.rs check_both_strict",
        ["Solver::cvc5()", "solver disagreement"],
    )
    crg = DEST / "src" / "ratchet_formal" / "crg.rs"
    apply_block(
        crg,
        "/// One persistent solver subprocess",
        "    pub fn declare(&mut self",
        CRG_SESSION_NEW,
        "ratchet-formal crg.rs Session",
        ["pub struct Session", "Command::new", "fn send(",
         "fn read_response(", "pub fn open("],
    )
    solver = DEST / "src" / "ratchet_formal" / "solver.rs"
    apply_block(
        solver,
        "//! Solver-selection configuration",
        # Stop before the first use, not at crate::smt: upstream
        # has `use crate::proof_cache::ProofCache;` between the
        # header and the smt import, and ending at smt silently
        # swallowed it (ProofCache undeclared in solver.rs).
        "\nuse crate::proof_cache::ProofCache;",
        SOLVER_RS_HEADER_NEW,
        "ratchet-formal solver.rs header",
        ["z3 + cvc5 pair", "RATCHET_FORMAL_SOLVERS"],
    )
    apply_block(
        solver,
        "    pub fn check_shape(&self) -> Result<(), String> {",
        "\n    pub fn engine_names",
        SOLVER_CHECK_SHAPE_NEW,
        "ratchet-formal solver.rs check_shape",
        ["PairRequired", "SingleEngine", "portfolio_workers"],
    )


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("checkout", nargs="?", default="~/workspace/ratchet",
                    help="ratchet checkout (default: ~/workspace/ratchet)")
    args = ap.parse_args()
    checkout = Path(args.checkout).expanduser().resolve()
    if not (checkout / "crates").is_dir() or not (checkout / "Cargo.lock").is_file():
        fail(f"{checkout} does not look like a ratchet checkout "
             f"(no crates/ or Cargo.lock)")

    commit = git(checkout, "rev-parse", "HEAD")
    # Dirty only counts for paths this script vendors (plus the
    # manifests/licenses it reads): an untracked example elsewhere in
    # the checkout does not make the seed diverge from the commit.
    vendored_paths = [
        p for c, _ in RATCHET_CRATES
        for p in (f"crates/{c}/src", f"crates/{c}/Cargo.toml")] + [
        "crates/ratchet-derive/src", "Cargo.toml", "Cargo.lock",
        "frontend/host", "frontend/ratchet-frontend/src",
        "frontend/Cargo.toml", "frontend/Cargo.lock",
        "LICENSE-MIT", "LICENSE-APACHE"]
    dirty = bool(git(checkout, "status", "--porcelain", "--",
                     *vendored_paths))
    if dirty:
        print(f"WARNING: {checkout} has uncommitted changes; the seed "
              f"will not match commit {commit} exactly (recorded in "
              f"PIN.json)", file=sys.stderr)

    workspace = read_toml(checkout / "Cargo.toml")
    ratchet_license = workspace.get("workspace", {}).get("package", {}).get("license")
    if not ratchet_license:
        fail(f"no workspace license in {checkout}/Cargo.toml")
    checksums = lock_checksums(checkout / "Cargo.lock")

    # Resolve and validate everything before touching the destination.
    ratchet_info = []
    for crate, seed_dir in RATCHET_CRATES:
        crate_dir = checkout / "crates" / crate
        manifest = read_toml(crate_dir / "Cargo.toml")["package"]
        build = dict(RATCHET_BUILD[crate])
        if crate == "ratchet":
            build["env"] = {"CARGO_PKG_VERSION": manifest["version"]}
        ratchet_info.append({
            "name": crate,
            "version": manifest["version"],
            "seedDir": f"src/{seed_dir}",
            "crateName": seed_dir,
            **build,
            "_src": crate_dir / "src",
        })

    dep_info = []
    for dep in DEPS:
        checksum = checksums.get((dep["name"], dep["version"]))
        if not checksum:
            fail(f"{dep['name']} {dep['version']} is not in "
                 f"{checkout}/Cargo.lock; the pinned browser build "
                 f"recipe may no longer match this checkout")
        crate_dir = registry_crate_dir(dep["name"], dep["version"])
        dep_info.append({
            "name": dep["name"],
            "version": dep["version"],
            "checksum": checksum,
            "license": crate_license(crate_dir),
            "seedDir": f"deps/{dep['name']}/src",
            "edition": dep["edition"],
            "crateName": dep["crate_name"],
            "cfg": dep["cfg"],
            "externs": dep["externs"],
            "patched": bool(dep.get("patched")),
            **({"note": dep["note"]} if dep.get("note") else {}),
            **({"ignore": dep["ignore"]} if dep.get("ignore") else {}),
            "_dir": crate_dir,
        })

    # Replace the generated tree; ratchet-expand.wasm,
    # ratchet-frontend.wasm and host/ are preserved (not in
    # GENERATED) and hashed into PIN below.
    DEST.mkdir(parents=True, exist_ok=True)
    for name in GENERATED:
        p = DEST / name
        if p.is_dir():
            shutil.rmtree(p)
        elif p.exists():
            p.unlink()

    seed_files = []
    for info in ratchet_info:
        # Flat src/*.rs only, as upstream lays it out; a subdirectory
        # appearing upstream must be noticed, not silently recursed.
        subdirs = [p for p in info["_src"].iterdir() if p.is_dir() and p.name != "bin"]  # bin/ = native CLIs, not seed
        if subdirs:
            fail(f"{info['name']}: unexpected subdirectory "
                 f"{subdirs[0]} in crate src; update vendor-ratchet.py")
        copied, extras = copy_rs_tree(
            info["_src"], DEST / info["seedDir"], info["name"],
            # bin/ native CLIs are not part of the browser seed.
            # ucis-1.0.xsd is ignored here only so copy_rs_tree
            # does not reject a non-.rs file: ucis.rs include_str!s
            # it, and the include handling in copy_rs_tree vendors
            # it as an extra file (recorded in PIN extraFiles).
            ignore=tuple(
                q.relative_to(info["_src"]).as_posix()
                for q in info["_src"].rglob("*")
                if q.is_file() and (q.relative_to(info["_src"]).parts[0] == "bin"
                                    or q.name == "ucis-1.0.xsd")))
        info["extraFiles"] = extras
        seed_files += copied + extras
    for info in dep_info:
        copied, extras = copy_rs_tree(
            info["_dir"] / "src", DEST / info["seedDir"],
            f"{info['name']} {info['version']}",
            ignore=tuple(info.get("ignore", ())))
        info["extraFiles"] = extras
        seed_files += copied + extras

    apply_seed_patches()

    seed_files.sort()
    (DEST / "seed-files.json").write_text(
        json.dumps(seed_files, indent=2) + "\n")

    wasm = DEST / "ratchet-expand.wasm"
    wasm_info = None
    if wasm.is_file():
        wasm_info = {"file": "ratchet-expand.wasm",
                     "size": wasm.stat().st_size,
                     "sha256": sha256_file(wasm)}
    else:
        print("WARNING: ratchet-expand.wasm not present; PIN.json "
              "records null. Run tools/ratchet-expand/build.sh, then "
              "re-run this script.", file=sys.stderr)

    frontend_wasm = DEST / "ratchet-frontend.wasm"
    frontend_info = None
    if frontend_wasm.is_file():
        frontend_info = {"file": "ratchet-frontend.wasm",
                         "size": frontend_wasm.stat().st_size,
                         "sha256": sha256_file(frontend_wasm)}
    else:
        print("WARNING: ratchet-frontend.wasm not present; PIN.json "
              "records null. Run tools/ratchet-frontend/build.sh, "
              "then re-run this script.", file=sys.stderr)
    host_files = []
    for name in ("ratchet-host.mjs", "elab.mjs", "fst.mjs", "kdb.mjs"):
        host_file = DEST / "host" / name
        if host_file.is_file():
            host_files.append({
                "file": f"host/{name}",
                "size": host_file.stat().st_size,
                "sha256": sha256_file(host_file)})
        else:
            print(f"WARNING: host/{name} not present; PIN.json omits "
                  "it. Run tools/ratchet-frontend/build.sh, then "
                  "re-run this script.", file=sys.stderr)
    frontend = {
        "wasm": frontend_info,
        "host": host_files,
        "build": ("tools/ratchet-frontend/build.sh (cargo build "
                  "--profile wasm --target wasm32-wasip1 "
                  "-p ratchet-frontend from a patched copy of the "
                  "checkout's frontend/; patch-frontend.py moves "
                  "the parse-cache dir off std::env::temp_dir(), "
                  "which panics on wasm32-wasip1, into the WASI "
                  "preopen as .ratchet-frontend-cache/ — the shell "
                  "filters that prefix out of project writeback; "
                  "host/*.mjs copied from frontend/host/ with the "
                  "browser patches in "
                  "tools/ratchet-frontend/patch-host.py: in-memory "
                  "FST bytes instead of node:fs/zlib/Buffer, raw "
                  "FST time table)"),
        "commands": ("ratchet-frontend <args...> (WASI) and "
                     "ratchet-run <model.wasm> <firmware.hex> "
                     "[dump.fst] [design.kdb] (JS host; SocCL "
                     "construct contract; canonical Vec header "
                     "{cap, ptr, len}, construct deposits "
                     "firmware into tb.code itself; emitKdb "
                     "writes the KDB after elaboration)"),
    }

    pin = {
        "description": (
            "Pin for the vendored Ratchet seed in this directory. "
            "Generated by web-client/scripts/vendor-ratchet.py; do "
            "not edit by hand."
        ),
        "ratchet": {
            "commit": commit,
            "dirty": dirty,
            "license": ratchet_license,
            "crates": [{k: v for k, v in i.items() if not k.startswith("_")}
                       for i in ratchet_info],
        },
        "dependencies": [{k: v for k, v in i.items() if not k.startswith("_")}
                         for i in dep_info],
        "patches": PATCHES,
        "solver": {
            "engine": "z3 (single solver; no cvc5/bitwuzla, no "
                      "two-solver agreement claim in the browser)",
            "hostImport": "env.smt_eval(ptr, len, outPtr, outCap) "
                          "-> len (i32; docs/z3.md)",
            "protocol": (
                "Request is UTF-8 SMT-LIB evaluated on the guest's "
                "persistent host z3 context; response is z3's "
                "verbatim output. |return| > outCap means the full "
                "response (negative: host-error message) is held "
                "by the host and drained with smt_eval(0, 0, "
                "outPtr, biggerCap) without re-evaluating. "
                "Requests chunk at command boundaries under the host's "
                "1 MiB buffer cap. Every discharge/CRG query starts "
                "with (reset) and replays its declarations/"
                "assertions, so the shared context never leaks "
                "state between users. Binaries using it link with "
                "--allow-undefined so env.smt_eval stays an import; "
                "wasirun provides it, Simulate does not."
            ),
        },
        "ratchetExpandWasm": wasm_info,
        "ratchetFrontend": frontend,
        "seedFiles": {"manifest": "seed-files.json",
                      "count": len(seed_files)},
        "updateProcedure": UPDATE_PROCEDURE,
    }
    (DEST / "PIN.json").write_text(json.dumps(pin, indent=2) + "\n")

    write_readme(commit, dirty, ratchet_license, ratchet_info, dep_info,
                 wasm_info, len(seed_files), frontend)
    write_notices(checkout, commit, ratchet_license, dep_info)

    total = sum((DEST / f).stat().st_size for f in seed_files)
    print(f"vendored ratchet @ {commit[:12]}{' (dirty)' if dirty else ''} "
          f"from {checkout}")
    for info in ratchet_info:
        n = sum(1 for f in seed_files if f.startswith(info["seedDir"] + "/"))
        print(f"  {info['seedDir']}: {info['name']} {info['version']}"
              f"{' (patched)' if info.get('patched') else ''}, {n} files")
    for info in dep_info:
        n = sum(1 for f in seed_files if f.startswith(info["seedDir"] + "/"))
        print(f"  {info['seedDir']}: {info['name']} {info['version']}"
              f"{' (patched)' if info['patched'] else ''}, {n} files")
    print(f"  seed-files.json: {len(seed_files)} files, {total} bytes total")
    if wasm_info:
        print(f"  ratchet-expand.wasm: {wasm_info['size']} bytes "
              f"sha256={wasm_info['sha256']}")
    if frontend_info:
        print(f"  ratchet-frontend.wasm: {frontend_info['size']} bytes "
              f"sha256={frontend_info['sha256']}")
    for host_file in host_files:
        print(f"  {host_file['file']}: {host_file['size']} bytes "
              f"sha256={host_file['sha256']}")


def build_recipe_lines(ratchet_info, dep_info):
    lines = []
    for info in dep_info:
        cfg = " ".join(f'--cfg \'{c}\'' for c in info["cfg"])
        externs = " ".join(f"--extern {e}=lib{e}.rlib" for e in info["externs"])
        lines.append(
            f"{info['crateName']}: --edition {info['edition']} "
            f"--crate-type rlib --crate-name {info['crateName']} "
            f"{cfg} {externs} {info['seedDir']}/lib.rs".replace("  ", " "))
    for info in ratchet_info:
        cfg = " ".join(f'--cfg \'{c}\'' for c in info["cfg"])
        externs = " ".join(f"--extern {e}=lib{e}.rlib" for e in info["externs"])
        env = ""
        if "env" in info:
            env = " ".join(f"{k}={v}" for k, v in info["env"].items()) + " "
        # expand=True crates compile the ratchet-expand output of
        # seedDir/*.rs, not the seed files directly.
        src = (f"build/expanded/{info['crateName']}/lib.rs"
               if info["expand"] else f"{info['seedDir']}/lib.rs")
        expand = " [ratchet-expand first]" if info["expand"] else ""
        lines.append(
            f"{info['crateName']}: {env}--edition {info['edition']} "
            f"--crate-type rlib --crate-name {info['crateName']} "
            f"{cfg} {externs} {src}{expand}".replace("  ", " "))
    return lines


def write_readme(commit, dirty, ratchet_license, ratchet_info, dep_info,
                 wasm_info, seed_count, frontend):
    dep_rows = "\n".join(
        f"| {i['name']} | {i['version']} | {i['license']} | "
        f"`{i['seedDir']}/` |{' patched (see below)' if i['patched'] else ''} |"
        for i in dep_info)
    crate_rows = "\n".join(
        f"| {i['name']} | {i['version']} | `{i['seedDir']}/` |"
        f"{' patched (see below)' if i.get('patched') else ''} |"
        for i in ratchet_info)
    patch_rows = "\n".join(
        f"- `{p['file']}` ({p['crate']}): {p['description']}"
        for p in PATCHES)
    recipe = "\n".join(build_recipe_lines(ratchet_info, dep_info))
    steps = "\n".join(f"{n}. {s}" for n, s in enumerate(UPDATE_PROCEDURE, 1))
    wasm_line = (
        f"`ratchet-expand.wasm` ({wasm_info['size']} bytes, sha256 "
        f"`{wasm_info['sha256']}`) is built from "
        f"`tools/ratchet-expand/` by its `build.sh`."
        if wasm_info else
        "`ratchet-expand.wasm` is built from `tools/ratchet-expand/` "
        "by its `build.sh` (not present when this seed was vendored).")
    frontend_wasm = frontend["wasm"]
    frontend_line = (
        f"`ratchet-frontend.wasm` ({frontend_wasm['size']} bytes, "
        f"sha256 `{frontend_wasm['sha256']}`) plus the JS host "
        "`host/{ratchet-host,elab,fst,kdb}.mjs` (hashes in `PIN.json`) "
        "are the Variant B frontend path: shell `ratchet-frontend "
        "emit-tb-wasm <model.rs> <out.wasm>` compiles a model "
        "straight to host-driven wasm + sidecar, and `ratchet-run "
        "<model.wasm> <firmware.hex> [dump.fst] [design.kdb]` "
        "executes it under "
        "the JS host — no rustc. Built/copied by "
        "`tools/ratchet-frontend/build.sh` (host browser patches: "
        "in-memory FST bytes instead of node:fs/zlib/Buffer)."
        if frontend_wasm else
        "`ratchet-frontend.wasm` + `host/*.mjs` (Variant B "
        "frontend path) are built by "
        "`tools/ratchet-frontend/build.sh` (not present when this "
        "seed was vendored).")
    (DEST / "README.md").write_text(f"""# Vendored Ratchet seed

Plain-file sources the browser needs to compile Ratchet models with
the in-browser rustc (no cargo, no proc macros): the ratchet crates
unexpanded (ratchet, ratchet-derive — a runtime dependency of
ratchet since the elaboration core moved into it — ratchet-stdlib,
ratchet-kdb, ratchet-sv, ratchet-compose, ratchet-formal,
ratchet-verify with its `crg` feature), plus the
exact registry dependency sources they need. Files using Ratchet
macros must pass through `ratchet-expand.wasm` before rustc
(ratchet-derive, ratchet-sv, ratchet-compose and ratchet-formal
use none and compile
straight from the seed); expansion is syntactic only, the Ratchet compiler
driver's semantic checks do not run in the browser.

Generated by `web-client/scripts/vendor-ratchet.py` — do not edit by
hand. `PIN.json` is the machine-readable pin (commit, checksums,
patches, solver bridge, build recipe, wasm hash); `seed-files.json`
lists every seed file ({seed_count} files: every `.rs`, plus any
`include_str!` targets such as twox-hash's README and
ratchet-formal corpus.rs's `ratchet-stdlib/src/*.rs` duplicates) as
sorted paths relative to this directory. {wasm_line}
{frontend_line}

## Provenance

Ratchet commit `{commit}`{' (checkout had uncommitted changes when vendored)' if dirty else ''},
license {ratchet_license}:

| crate | version | seed dir | |
|---|---|---|---|
{crate_rows}

Registry dependencies (checksums in `PIN.json`):

| crate | version | license | seed dir | |
|---|---|---|---|---|
{dep_rows}

Full license texts: `THIRD-PARTY-NOTICES.txt`.

## Patches

Every modified file, applied by the vendor script (which fails if
upstream text drifts); all other seed files are verbatim:

{patch_rows}

## Solver: single-solver z3 via `env.smt_eval`

Formal discharge and CRG sampling run on exactly one solver, z3,
through the synchronous host import
`env.smt_eval(ptr, len, outPtr, outCap) -> len` (docs/z3.md).
There is no cvc5/bitwuzla in the browser and **no two-solver
agreement claim** from a browser run; non-z3/pair configurations
refuse by name. The host context is shared per guest run, so every
query starts with `(reset)` and replays its declarations/assertions
(CRG sessions keep a bounded transcript; push/pop truncate it).
Binaries using the bridge link with `--allow-undefined` so
`env.smt_eval` stays an import; `wasirun` provides it, Simulate
does not. The formal SV-tool legs (yosys/sby subprocesses in
ratchet-formal's `sv` module) have no browser equivalent and
skip/refuse by name as upstream.

## Build recipe

Sequential `rustc --target wasm32-wasip1 -O -C overflow-checks=on`
per crate, in this order (`-L dependency=<out dir>` throughout;
`CARGO_PKG_VERSION` must be in ratchet's environment for its `env!`
FST version string; `[ratchet-expand first]` crates compile the
expanded copy of their seed dir):

```
{recipe}
```

## Update procedure

{steps}
""")


def write_notices(checkout, commit, ratchet_license, dep_info):
    sections = []

    def section(title, license_expr, source, texts):
        body = [f"{'=' * 72}\n{title}\nLicense: {license_expr}\n"
                f"Source: {source}\n"]
        for name, text in texts:
            body.append(f"{'-' * 72}\n{name}:\n\n{text.rstrip()}\n")
        sections.append("\n".join(body))

    section(
        "ratchet, ratchet-derive, ratchet-stdlib, ratchet-kdb, "
        "ratchet-sv, ratchet-compose, "
        "ratchet-formal, ratchet-verify (seed sources, some patched "
        "see PIN.json), ratchet-derive (vendored in "
        "tools/ratchet-expand, compiled into ratchet-expand.wasm), "
        "ratchet-frontend (compiled into ratchet-frontend.wasm) and "
        "the JS host host/*.mjs (browser-patched, see PIN.json)",
        ratchet_license,
        f"ratchet repository, commit {commit}",
        license_texts(checkout))

    # Crates compiled into ratchet-expand.wasm (syn/quote/...), from
    # the tool's committed lockfile. Since ratchet-sv/formal joined
    # the seed, syn/quote/proc-macro2/unicode-ident are both seed
    # deps and expand-wasm deps at the same versions: one section
    # each, titled for both roles, not duplicated license texts.
    expand_deps = (lock_checksums(EXPAND_LOCK)
                   if EXPAND_LOCK.is_file() else {})
    if not EXPAND_LOCK.is_file():
        print(f"WARNING: {EXPAND_LOCK} not found; THIRD-PARTY-NOTICES "
              f"omits the ratchet-expand.wasm dependencies",
              file=sys.stderr)
    seed_deps = {(i["name"], i["version"]) for i in dep_info}
    for info in dep_info:
        also = (" (also compiled into ratchet-expand.wasm)"
                if (info["name"], info["version"]) in expand_deps
                else "")
        section(f"{info['name']} {info['version']}"
                f"{' (patched, see PIN.json)' if info['patched'] else ''}"
                f"{also}",
                info["license"],
                f"crates.io, checksum {info['checksum']}",
                license_texts(info["_dir"]))
    for (name, version), checksum in sorted(expand_deps.items()):
        if (name, version) in seed_deps:
            continue
        crate_dir = registry_crate_dir(name, version)
        section(f"{name} {version} (compiled into ratchet-expand.wasm)",
                crate_license(crate_dir),
                f"crates.io, checksum {checksum}",
                license_texts(crate_dir))

    # Crates compiled into ratchet-frontend.wasm (cranelift, serde,
    # ...), from the checkout's frontend/Cargo.lock. The frontend
    # crate itself and ratchet-derive are ratchet-licensed (first
    # section); registry deps already sectioned above (syn/quote/
    # proc-macro2 at the same versions) are not duplicated.
    frontend_lock = checkout / "frontend" / "Cargo.lock"
    frontend_deps = (lock_checksums(frontend_lock)
                     if frontend_lock.is_file() else {})
    if not frontend_lock.is_file():
        print(f"WARNING: {frontend_lock} not found; "
              "THIRD-PARTY-NOTICES omits the ratchet-frontend.wasm "
              "dependencies", file=sys.stderr)
    sectioned = set(seed_deps) | set(expand_deps)
    # In frontend/Cargo.lock but not in the wasm32-wasip1 build
    # (cranelift-native is cfg(not(target_arch = "wasm32"))-only;
    # libc/mach2 are its deps, stable_deref_trait an unenabled
    # feature dep) — verified with `cargo tree --target
    # wasm32-wasip1 -p ratchet-frontend` at the pin. A future
    # native-only dep missing from the registry cache fails loudly
    # in registry_crate_dir; re-verify and extend this set.
    native_only = {"cranelift-native", "libc", "mach2",
                   "stable_deref_trait"}
    # Some wasmtime-project crates ship no LICENSE file in the
    # .crate (the text lives at their repo root); fall back to a
    # sibling frontend dep with the identical license expression
    # that does ship it, and say so in the section.
    license_fallback = {}
    for (name, version) in sorted(frontend_deps):
        if name in native_only:
            continue
        crate_dir = registry_crate_dir(name, version)
        if any(q.is_file() and q.name.upper().startswith("LICENSE")
               for q in crate_dir.iterdir()):
            license_fallback.setdefault(
                crate_license(crate_dir), (name, version, crate_dir))
    for (name, version), checksum in sorted(frontend_deps.items()):
        if (name, version) in sectioned or name in native_only:
            continue
        crate_dir = registry_crate_dir(name, version)
        license_expr = crate_license(crate_dir)
        source = f"crates.io, checksum {checksum}"
        if any(q.is_file() and q.name.upper().startswith("LICENSE")
               for q in crate_dir.iterdir()):
            texts = license_texts(crate_dir)
        else:
            fb = license_fallback.get(license_expr)
            if not fb:
                fail(f"{name} {version} ships no LICENSE file and no "
                     f"frontend dep with license {license_expr!r} "
                     "does either; add its license text handling to "
                     "vendor-ratchet.py")
            texts = license_texts(fb[2])
            source += (f" (crate ships no LICENSE file; text from "
                       f"{fb[0]} {fb[1]}, same license "
                       f"{license_expr})")
        section(f"{name} {version} (compiled into "
                "ratchet-frontend.wasm)",
                license_expr, source, texts)

    header = (
        "Third-party notices for the vendored Ratchet seed, "
        "ratchet-expand.wasm,\nratchet-frontend.wasm and host/*.mjs "
        "in this directory. Generated by "
        "web-client/scripts/vendor-ratchet.py from\nthe license files "
        "of the exact vendored versions; see PIN.json for the pin.\n\n")
    (DEST / "THIRD-PARTY-NOTICES.txt").write_text(
        header + "\n".join(sections))


if __name__ == "__main__":
    main()
