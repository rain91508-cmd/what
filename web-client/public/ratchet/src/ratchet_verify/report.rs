//! Reporting and named runtime knobs (MVP spec §4, grill G2).
//!
//! No factory, no wildcard-path config database: typed builders and
//! `dyn` variation slots are the override mechanism, and this flat
//! knob registry is the runtime-reconfiguration surface.

use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Error,
    Fatal,
}

impl Severity {
    pub fn label(&self) -> &'static str {
        match self {
            Severity::Info => "INFO",
            Severity::Warning => "WARN",
            Severity::Error => "ERROR",
            Severity::Fatal => "FATAL",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ReportEntry {
    pub cycle: u64,
    pub severity: Severity,
    pub path: String,
    pub message: String,
}

/// Accumulated test report. Errors/fatals are counted and fail the
/// test at report phase; info entries below the verbosity knob are
/// dropped at record time.
#[derive(Debug)]
pub struct Report {
    pub entries: Vec<ReportEntry>,
    pub errors: usize,
    pub warnings: usize,
    pub suppressed: usize,
    pub verbosity: u8,
}

impl Report {
    pub fn new(verbosity: u8) -> Self {
        Report {
            entries: Vec::new(),
            errors: 0,
            warnings: 0,
            suppressed: 0,
            verbosity,
        }
    }

    pub fn record(&mut self, cycle: u64, severity: Severity, level: u8, path: &str, msg: String) {
        match severity {
            Severity::Info => {
                if level > self.verbosity {
                    return;
                }
            }
            Severity::Warning => self.warnings += 1,
            Severity::Error | Severity::Fatal => self.errors += 1,
        }
        self.entries.push(ReportEntry {
            cycle,
            severity,
            path: path.to_string(),
            message: msg,
        });
    }

    pub fn note_suppressed(&mut self) {
        self.suppressed += 1;
    }

    pub fn render_entries(&self) -> String {
        let mut out = String::new();
        for e in &self.entries {
            out.push_str(&format!(
                "[{:>8}] {} [{}] {}\n",
                e.cycle,
                e.severity.label(),
                e.path,
                e.message
            ));
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum KnobValue {
    Int(i64),
    Bool(bool),
    Str(String),
}

impl KnobValue {
    pub fn parse(s: &str) -> KnobValue {
        if let Ok(v) = s.parse::<i64>() {
            KnobValue::Int(v)
        } else if let Ok(v) = s.parse::<bool>() {
            KnobValue::Bool(v)
        } else {
            KnobValue::Str(s.to_string())
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            KnobValue::Int(_) => "int",
            KnobValue::Bool(_) => "bool",
            KnobValue::Str(_) => "string",
        }
    }
}

/// Flat named-knob registry. Values come from the test builder or
/// `--knob name=value` CLI arguments; reads declare their default
/// at the read site. A knob set from the CLI but never read is an
/// error at end of run (typo protection), as is a type mismatch.
#[derive(Clone, Debug, Default)]
pub struct Knobs {
    values: HashMap<String, KnobValue>,
    from_cli: HashSet<String>,
    read: HashSet<String>,
    defaults_seen: Vec<(String, KnobValue)>,
}

impl Knobs {
    pub fn new() -> Self {
        Knobs::default()
    }

    pub fn set(&mut self, name: &str, value: KnobValue) {
        self.values.insert(name.to_string(), value);
    }

    pub fn set_int(&mut self, name: &str, value: i64) {
        self.set(name, KnobValue::Int(value));
    }

    pub fn set_bool(&mut self, name: &str, value: bool) {
        self.set(name, KnobValue::Bool(value));
    }

    pub fn set_str(&mut self, name: &str, value: &str) {
        self.set(name, KnobValue::Str(value.to_string()));
    }

    /// Builder-style chaining.
    pub fn with_int(mut self, name: &str, value: i64) -> Self {
        self.set_int(name, value);
        self
    }

    pub fn with_bool(mut self, name: &str, value: bool) -> Self {
        self.set_bool(name, value);
        self
    }

    pub fn with_str(mut self, name: &str, value: &str) -> Self {
        self.set_str(name, value);
        self
    }

    /// Parse `--knob name=value` pairs from an argument list.
    /// Returns the remaining (non-knob) arguments.
    pub fn parse_cli(&mut self, args: &[String]) -> Result<Vec<String>, String> {
        let mut rest = Vec::new();
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--knob" {
                let kv = args
                    .get(i + 1)
                    .ok_or_else(|| "--knob without name=value".to_string())?;
                let (name, value) = kv
                    .split_once('=')
                    .ok_or_else(|| format!("--knob {kv}: expected name=value"))?;
                self.values
                    .insert(name.to_string(), KnobValue::parse(value));
                self.from_cli.insert(name.to_string());
                i += 2;
            } else if let Some(kv) = args[i].strip_prefix("--knob=") {
                let (name, value) = kv
                    .split_once('=')
                    .ok_or_else(|| format!("--knob={kv}: expected name=value"))?;
                self.values
                    .insert(name.to_string(), KnobValue::parse(value));
                self.from_cli.insert(name.to_string());
                i += 1;
            } else {
                rest.push(args[i].clone());
                i += 1;
            }
        }
        Ok(rest)
    }

    pub fn is_set(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    fn lookup(&mut self, name: &str, default: KnobValue) -> Result<KnobValue, String> {
        self.read.insert(name.to_string());
        match self.values.get(name) {
            Some(v) => {
                if std::mem::discriminant(v) != std::mem::discriminant(&default) {
                    return Err(format!(
                        "knob {name}: set as {} but read as {}",
                        v.kind(),
                        default.kind()
                    ));
                }
                Ok(v.clone())
            }
            None => {
                if !self.defaults_seen.iter().any(|(n, _)| n == name) {
                    self.defaults_seen.push((name.to_string(), default.clone()));
                }
                Ok(default)
            }
        }
    }

    pub fn get_i64(&mut self, name: &str, default: i64) -> Result<i64, String> {
        match self.lookup(name, KnobValue::Int(default))? {
            KnobValue::Int(v) => Ok(v),
            _ => unreachable!("lookup checked kind"),
        }
    }

    pub fn get_u64(&mut self, name: &str, default: u64) -> Result<u64, String> {
        let v = self.get_i64(name, default as i64)?;
        if v < 0 {
            return Err(format!("knob {name}: negative value {v} read as u64"));
        }
        Ok(v as u64)
    }

    pub fn get_bool(&mut self, name: &str, default: bool) -> Result<bool, String> {
        match self.lookup(name, KnobValue::Bool(default))? {
            KnobValue::Bool(v) => Ok(v),
            _ => unreachable!("lookup checked kind"),
        }
    }

    pub fn get_str(&mut self, name: &str, default: &str) -> Result<String, String> {
        match self.lookup(name, KnobValue::Str(default.to_string()))? {
            KnobValue::Str(v) => Ok(v),
            _ => unreachable!("lookup checked kind"),
        }
    }

    /// CLI knobs that were never read (likely typos).
    pub fn unread_cli_knobs(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .from_cli
            .iter()
            .filter(|n| !self.read.contains(*n))
            .cloned()
            .collect();
        v.sort();
        v
    }

    /// Header dump: every set knob and every defaulted knob, sorted.
    pub fn dump(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut names: Vec<&String> = self.values.keys().collect();
        names.sort();
        for n in names {
            lines.push(format!("  knob {n} = {:?}", self.values[n]));
        }
        let mut defaults = self.defaults_seen.clone();
        defaults.sort_by(|a, b| a.0.cmp(&b.0));
        for (n, v) in defaults {
            if !self.values.contains_key(&n) {
                lines.push(format!("  knob {n} = {v:?} (default)"));
            }
        }
        if lines.is_empty() {
            "  (no knobs)".to_string()
        } else {
            lines.join("\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knob_cli_parse_and_unread_detection() {
        let mut knobs = Knobs::new();
        let args: Vec<String> = ["--knob", "burst=8", "--knob=fast=true", "other"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let rest = knobs.parse_cli(&args).unwrap();
        assert_eq!(rest, vec!["other".to_string()]);
        assert_eq!(knobs.get_u64("burst", 1).unwrap(), 8);
        assert_eq!(knobs.unread_cli_knobs(), vec!["fast".to_string()]);
        assert!(knobs.get_bool("burst", false).is_err());
    }
}
