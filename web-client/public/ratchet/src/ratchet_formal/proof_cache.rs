//! Proof cache: reuse of definite solver verdicts across
//! discharges and across runs.
//!
//! A definite verdict (SAT with its model, or UNSAT) is a
//! mathematical fact about one exact SMT-LIB query text as
//! answered by one engine kind with one argv and one engine
//! version. The cache stores exactly that, per engine leg:
//!
//! - key = hash(engine kind, argv, exact query text); the
//!   entry file also carries the full query text and a hit
//!   requires byte equality, so a hash collision is a miss,
//!   never a wrong verdict;
//! - the entry carries the engine version that produced it;
//!   a present engine reporting a different version is a
//!   stale miss (re-discharge, overwrite), while an absent
//!   engine may still be answered from cache -- that is the
//!   CI-restore case, and the result is named `cached`;
//! - `Unknown` (timeout, absent, spawn failure) is never
//!   stored: a timeout is a fact about a budget, not about
//!   the query, so the timeout is deliberately not in the
//!   key and a definite verdict discharges at any budget;
//! - pair-required discipline is unchanged: legs are cached
//!   independently, two agreeing definite legs still count,
//!   one cached leg alone never counts, and definite
//!   disagreement between cached legs is the same hard
//!   failure as between fresh legs;
//! - a corrupt, truncated, checksum-mismatching, or
//!   query-mismatching entry is a counted miss, never a
//!   verdict. The cache directory is a trusted store at the
//!   same level as the solver binaries: the checksum detects
//!   corruption, it is not a signature against a writer who
//!   can recompute it.
//!
//! Opt-in only: `RATCHET_FORMAL_PROOF_CACHE=<dir>` (or
//! `=memory` for in-process memoization only, `=off` to
//! disable explicitly), or [`ProofCache`] on a
//! [`crate::solver::SolverConfig`] via `with_proof_cache`.
//! Default discharge is uncached. Scope is SMT-LIB
//! discharge through `SolverConfig`; sby/yosys refinement
//! legs and Lean are not cached here.

use crate::smt::Verdict;
use crate::solver::EngineConfig;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Counters for one cache (shared across clones).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProofCacheStats {
    pub memory_hits: u64,
    pub disk_hits: u64,
    pub misses: u64,
    pub stores: u64,
    /// Entries present but unusable (parse, checksum, or
    /// query mismatch). Always a miss, never a verdict.
    pub corrupt: u64,
    /// Entries whose recorded engine version differs from
    /// the present engine's version.
    pub stale_version: u64,
    /// Unknown verdicts offered for storage and refused.
    pub unknown_skipped: u64,
}

impl ProofCacheStats {
    pub fn hits(&self) -> u64 {
        self.memory_hits + self.disk_hits
    }
}

/// On-disk census of a cache directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProofCacheInspect {
    pub entries: u64,
    pub bytes: u64,
    pub corrupt: u64,
}

#[derive(Default)]
struct Inner {
    /// key -> (engine version, verdict)
    memo: HashMap<String, (String, Verdict)>,
    stats: ProofCacheStats,
}

/// A proof cache: in-process memo plus, unless memory-only,
/// a directory of entry files (`<dir>/<2 hex>/<key>.entry`).
#[derive(Clone)]
pub struct ProofCache {
    dir: Option<PathBuf>,
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for ProofCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProofCache")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl ProofCache {
    /// Directory-backed cache. The directory is created on
    /// first store; construction touches no filesystem.
    pub fn new(dir: impl Into<PathBuf>) -> ProofCache {
        ProofCache {
            dir: Some(dir.into()),
            inner: Arc::new(Mutex::new(Inner::default())),
        }
    }

    /// In-process memoization only: repeated identical
    /// queries in one run discharge once per engine.
    pub fn memory_only() -> ProofCache {
        ProofCache {
            dir: None,
            inner: Arc::new(Mutex::new(Inner::default())),
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn describe(&self) -> String {
        match &self.dir {
            Some(d) => format!("proof cache {}", d.display()),
            None => "proof cache memory".to_string(),
        }
    }

    pub fn stats(&self) -> ProofCacheStats {
        self.inner.lock().map(|g| g.stats).unwrap_or_default()
    }

    fn key(engine: &EngineConfig, query: &str) -> String {
        let mut material = Vec::new();
        material.extend_from_slice(engine.kind.name().as_bytes());
        material.push(0);
        for a in &engine.args {
            material.extend_from_slice(a.as_bytes());
            material.push(0);
        }
        material.push(0xff);
        material.extend_from_slice(query.as_bytes());
        hash128_hex(&material)
    }

    fn entry_path(&self, key: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|d| d.join(&key[..2]).join(format!("{key}.entry")))
    }

    /// Look up one engine leg. `version` is the present
    /// engine's version string when the engine answered a
    /// version probe; `None` (absent engine) accepts the
    /// recorded version. A hit is a definite verdict for
    /// this exact query text; anything else is a miss.
    pub fn lookup(
        &self,
        engine: &EngineConfig,
        version: Option<&str>,
        query: &str,
    ) -> Option<Verdict> {
        let key = Self::key(engine, query);
        if let Ok(mut g) = self.inner.lock() {
            if let Some((recorded, verdict)) = g.memo.get(&key).cloned() {
                if version.is_none() || version == Some(recorded.as_str()) {
                    g.stats.memory_hits += 1;
                    return Some(verdict);
                }
                g.memo.remove(&key);
                g.stats.stale_version += 1;
                g.stats.misses += 1;
                return None;
            }
        }
        let Some(path) = self.entry_path(&key) else {
            if let Ok(mut g) = self.inner.lock() {
                g.stats.misses += 1;
            }
            return None;
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Ok(mut g) = self.inner.lock() {
                    g.stats.misses += 1;
                }
                return None;
            }
            Err(_) => {
                if let Ok(mut g) = self.inner.lock() {
                    g.stats.corrupt += 1;
                    g.stats.misses += 1;
                }
                return None;
            }
        };
        match parse_entry(&text, engine, query) {
            Ok((recorded_version, verdict)) => {
                if let Some(v) = version {
                    if v != recorded_version {
                        if let Ok(mut g) = self.inner.lock() {
                            g.stats.stale_version += 1;
                            g.stats.misses += 1;
                        }
                        return None;
                    }
                }
                if let Ok(mut g) = self.inner.lock() {
                    g.stats.disk_hits += 1;
                    g.memo.insert(key, (recorded_version, verdict.clone()));
                }
                Some(verdict)
            }
            Err(()) => {
                if let Ok(mut g) = self.inner.lock() {
                    g.stats.corrupt += 1;
                    g.stats.misses += 1;
                }
                None
            }
        }
    }

    /// Store one engine leg. Definite verdicts only:
    /// `Unknown` is counted and refused (`Ok(false)`), never
    /// written. Disk write failure is a named `Err` -- the
    /// cache was explicitly enabled, so an unwritable
    /// directory is a configuration error, not a silent
    /// no-op.
    pub fn store(
        &self,
        engine: &EngineConfig,
        version: &str,
        query: &str,
        verdict: &Verdict,
    ) -> Result<bool, String> {
        if matches!(verdict, Verdict::Unknown(_)) {
            if let Ok(mut g) = self.inner.lock() {
                g.stats.unknown_skipped += 1;
            }
            return Ok(false);
        }
        let key = Self::key(engine, query);
        if let Some(path) = self.entry_path(&key) {
            let text = render_entry(engine, version, query, verdict);
            write_atomic(&path, &text).map_err(|e| {
                format!(
                    "proof cache: cannot write entry {}: {e} (named failure; cache explicitly enabled)",
                    path.display()
                )
            })?;
        }
        if let Ok(mut g) = self.inner.lock() {
            g.stats.stores += 1;
            g.memo.insert(key, (version.to_string(), verdict.clone()));
        }
        Ok(true)
    }

    /// Census the directory: entry files, total bytes, and
    /// entries that fail to parse at all (schema/checksum;
    /// query identity needs a query, so it is not checked
    /// here). Memory-only caches inspect as empty.
    pub fn inspect(&self) -> ProofCacheInspect {
        let mut out = ProofCacheInspect::default();
        let Some(dir) = &self.dir else {
            return out;
        };
        for path in entry_files(dir) {
            out.entries += 1;
            if let Ok(meta) = std::fs::metadata(&path) {
                out.bytes += meta.len();
            }
            match std::fs::read_to_string(&path) {
                Ok(text) if parse_entry_shape(&text).is_ok() => {}
                _ => out.corrupt += 1,
            }
        }
        out
    }

    /// Remove every entry (disk and memo). Returns the
    /// number of entry files removed.
    pub fn clear(&self) -> Result<u64, String> {
        if let Ok(mut g) = self.inner.lock() {
            g.memo.clear();
        }
        let Some(dir) = &self.dir else {
            return Ok(0);
        };
        let mut removed = 0u64;
        for path in entry_files(dir) {
            std::fs::remove_file(&path)
                .map_err(|e| format!("proof cache: cannot remove {}: {e}", path.display()))?;
            removed += 1;
        }
        Ok(removed)
    }

    /// Evict oldest entries (by modification time) until
    /// the directory is at most `max_bytes`. Returns
    /// (removed, remaining bytes). Memo entries for evicted
    /// keys are dropped too, so a later lookup in this
    /// process re-discharges rather than answering from a
    /// pruned entry.
    pub fn prune_to_bytes(&self, max_bytes: u64) -> Result<(u64, u64), String> {
        let Some(dir) = &self.dir else {
            return Ok((0, 0));
        };
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        let mut total = 0u64;
        for path in entry_files(dir) {
            if let Ok(meta) = std::fs::metadata(&path) {
                total += meta.len();
                files.push((
                    meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                    meta.len(),
                    path,
                ));
            }
        }
        files.sort();
        let mut removed = 0u64;
        for (_, len, path) in files {
            if total <= max_bytes {
                break;
            }
            let key = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            std::fs::remove_file(&path)
                .map_err(|e| format!("proof cache: cannot prune {}: {e}", path.display()))?;
            if let Ok(mut g) = self.inner.lock() {
                g.memo.remove(&key);
            }
            total -= len;
            removed += 1;
        }
        Ok((removed, total))
    }
}

fn entry_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(subs) = std::fs::read_dir(dir) else {
        return out;
    };
    for sub in subs.flatten() {
        let p = sub.path();
        if p.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&p) {
                for e in entries.flatten() {
                    let ep = e.path();
                    if ep.extension().is_some_and(|x| x == "entry") {
                        out.push(ep);
                    }
                }
            }
        }
    }
    out.sort();
    out
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{n}", std::process::id()));
    std::fs::write(&tmp, text)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// 128-bit FNV-1a pair with splitmix finalizers. Collision
/// safety does not rest on this hash: entries carry the
/// full query and hits require byte equality.
fn hash128_hex(material: &[u8]) -> String {
    fn fnv(material: &[u8], seed: u64) -> u64 {
        let mut h = seed;
        for &b in material {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^= h >> 31;
        h
    }
    format!(
        "{:016x}{:016x}",
        fnv(material, 0xcbf2_9ce4_8422_2325),
        fnv(material, 0x8422_2325_cbf2_9ce4)
    )
}

/// Percent-encode everything except printable ASCII and
/// space, plus the structural `%;=`.
fn escape(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if (b.is_ascii_graphic() || b == b' ') && !matches!(b, b'%' | b';' | b'=') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn unescape(s: &str) -> Result<String, ()> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| ())?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| ())?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn render_entry(engine: &EngineConfig, version: &str, query: &str, verdict: &Verdict) -> String {
    let (verdict_name, model) = match verdict {
        Verdict::Unsat => ("unsat", String::new()),
        Verdict::Sat(m) => (
            "sat",
            m.iter()
                .map(|(k, v)| format!("{}={v}", escape(k)))
                .collect::<Vec<_>>()
                .join(";"),
        ),
        Verdict::Unknown(_) => unreachable!("unknown never stored"),
    };
    let args = engine
        .args
        .iter()
        .map(|a| escape(a))
        .collect::<Vec<_>>()
        .join(";");
    let checksum = entry_checksum(
        engine.kind.name(),
        &args,
        version,
        verdict_name,
        &model,
        query,
    );
    format!(
        "ratchet.proof-cache/1\nengine-kind: {}\nengine-program: {}\nengine-args: {args}\nengine-version: {}\nverdict: {verdict_name}\nmodel: {model}\nchecksum: {checksum}\n\n{query}",
        engine.kind.name(),
        escape(&engine.program),
        escape(version),
    )
}

fn entry_checksum(
    kind: &str,
    args_escaped: &str,
    version: &str,
    verdict_name: &str,
    model_escaped: &str,
    query: &str,
) -> String {
    let mut material = Vec::new();
    for part in [kind, args_escaped, version, verdict_name, model_escaped] {
        material.extend_from_slice(part.as_bytes());
        material.push(0);
    }
    material.extend_from_slice(query.as_bytes());
    hash128_hex(&material)
}

/// Parse and fully validate an entry against the expected
/// engine and exact query text.
fn parse_entry(text: &str, engine: &EngineConfig, query: &str) -> Result<(String, Verdict), ()> {
    let (fields, body) = parse_entry_shape(text)?;
    if body != query {
        return Err(());
    }
    if fields["engine-kind"] != engine.kind.name() {
        return Err(());
    }
    let args: Vec<String> = if fields["engine-args"].is_empty() {
        Vec::new()
    } else {
        fields["engine-args"]
            .split(';')
            .map(unescape)
            .collect::<Result<_, _>>()?
    };
    if args != engine.args {
        return Err(());
    }
    let version = unescape(&fields["engine-version"])?;
    let verdict = verdict_of(&fields)?;
    Ok((version, verdict))
}

/// Parse header + checksum only (no expected query/engine).
/// Returns header fields and the query body.
fn parse_entry_shape(text: &str) -> Result<(BTreeMap<String, String>, &str), ()> {
    let (head, body) = text.split_once("\n\n").ok_or(())?;
    let mut lines = head.lines();
    if lines.next() != Some("ratchet.proof-cache/1") {
        return Err(());
    }
    let mut fields = BTreeMap::new();
    for line in lines {
        let (k, v) = line.split_once(": ").ok_or(())?;
        match k {
            "engine-kind" | "engine-program" | "engine-args" | "engine-version" | "verdict"
            | "model" | "checksum" => {}
            _ => return Err(()),
        }
        if fields.insert(k.to_string(), v.to_string()).is_some() {
            return Err(());
        }
    }
    for k in [
        "engine-kind",
        "engine-program",
        "engine-args",
        "engine-version",
        "verdict",
        "model",
        "checksum",
    ] {
        if !fields.contains_key(k) {
            return Err(());
        }
    }
    let version = unescape(&fields["engine-version"])?;
    let want = entry_checksum(
        &fields["engine-kind"],
        &fields["engine-args"],
        &version,
        &fields["verdict"],
        &fields["model"],
        body,
    );
    if want != fields["checksum"] {
        return Err(());
    }
    verdict_of(&fields)?;
    Ok((fields, body))
}

fn verdict_of(fields: &BTreeMap<String, String>) -> Result<Verdict, ()> {
    match fields["verdict"].as_str() {
        "unsat" => {
            if !fields["model"].is_empty() {
                return Err(());
            }
            Ok(Verdict::Unsat)
        }
        "sat" => {
            let mut model = BTreeMap::new();
            if !fields["model"].is_empty() {
                for pair in fields["model"].split(';') {
                    let (k, v) = pair.split_once('=').ok_or(())?;
                    let name = unescape(k)?;
                    let value: u128 = v.parse().map_err(|_| ())?;
                    if model.insert(name, value).is_some() {
                        return Err(());
                    }
                }
            }
            Ok(Verdict::Sat(model))
        }
        _ => Err(()),
    }
}
