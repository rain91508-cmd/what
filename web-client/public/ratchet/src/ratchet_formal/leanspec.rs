//! Tier 3 step 4: Lean spec definitions on the contract
//! surface.
//!
//! A `#[requires]` / `#[ensures]` predicate may reference a
//! named Lean spec definition:
//!
//! ```ignore
//! #[ensures(ok && lean_spec(
//!     "RatchetFormalLean.BypassQueue.QueueInvariant", 4, post_state))]
//! ```
//!
//! Lowering (in `contract.rs`) turns the reference into an
//! `Expr::App` named `lean_spec__<qualified name with `.`
//! spelled `__`>`, records `lean:<qualified name>` in
//! `specs_used`, and admits the reserved state-snapshot
//! leaves `pre_state` / `post_state` as arguments (bound by
//! the VC-generation leaf binding table to the semantics
//! snapshot terms; they have no SMT leaf form).
//!
//! Census validation is against the actual `formal-lean`
//! sources: [`LeanSpecRegistry::scan_dir`] parses every
//! top-level `def` (namespace-qualified name, binder names
//! and type text, return type text, body text) and hashes
//! signature + body (FNV-1a, deterministic, mirroring the
//! Tier 2 spec mangling). A reference validates only if the
//! name exists and the binding table's parameter/return
//! type classes match the parsed signature; the verdict
//! identity is `<qualified name>@<hash>`, so mutating the
//! Lean definition changes the hash and invalidates any
//! verdict recorded under the old identity (named, checked
//! by [`LeanSpecRegistry::check_identity`]).
//!
//! Discharge paths:
//! - Lean: VC generation emits the reference by qualified
//!   name (`vcgen::VcConfig::lean_spec`).
//! - SMT: where the Lean body is in the small fragment
//!   [`lean_spec_smt_form`] understands (leaf parameters,
//!   arithmetic/comparison/boolean connectives over
//!   `Nat`/`Int`/`Bool`), it generates the Tier 2
//!   `define-fun` form from the same definition — the same
//!   object the step-5 translator emits for such a spec.
//!   Where no SMT form exists (e.g. `QueueInvariant`, whose
//!   parameters include the semantics `State`), SMT
//!   discharge refuses by name; nothing is silently
//!   abstracted or dropped.
//!
//! Trusted base: this source scanner (signature/body
//! extraction — a definition it cannot parse is absent
//! from the registry and references to it refuse by name),
//! the reviewed leaf binding table, and the Lean kernel
//! for the `lean` discharge class. See
//! `docs/FORMAL_TIER3_SPECSURFACE.md`.

use crate::smt::{Expr, FunDef, Sort};
use crate::vcgen::LeanTy;
use std::collections::BTreeMap;
use std::path::Path;

/// Application-name prefix for Lean spec references in
/// contract predicates.
pub const LEAN_SPEC_APP_PREFIX: &str = "lean_spec__";

/// `Expr::App` name for a qualified Lean spec name.
pub fn lean_spec_app_name(qualified: &str) -> String {
    format!("{LEAN_SPEC_APP_PREFIX}{}", qualified.replace('.', "__"))
}

/// Qualified Lean spec name from an application name, if
/// it is a Lean spec reference.
pub fn lean_spec_qualified(app_name: &str) -> Option<String> {
    app_name
        .strip_prefix(LEAN_SPEC_APP_PREFIX)
        .map(|rest| rest.replace("__", "."))
}

/// Deterministic FNV-1a hash (16 hex digits), mirroring
/// the Tier 2 spec mangling discipline.
pub fn fnv1a_hex(text: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// One Lean spec definition as scanned from `formal-lean`
/// sources.
#[derive(Clone, Debug)]
pub struct LeanSpecDef {
    /// Namespace-qualified name, e.g.
    /// `RatchetFormalLean.BypassQueue.QueueInvariant`.
    pub qualified: String,
    /// Explicit binders `(name, type text)` in order.
    /// Implicit binders are not part of the surface
    /// signature; a definition whose explicit signature
    /// cannot be parsed is absent from the registry.
    pub params: Vec<(String, String)>,
    /// Return type text (`Prop`, `Nat`, ...).
    pub return_ty: String,
    /// Body text, whitespace-normalized.
    pub body: String,
    /// Hash of qualified name + signature + body.
    pub hash: String,
    /// Source file the definition was scanned from.
    pub source: String,
}

impl LeanSpecDef {
    /// Verdict identity: `<qualified name>@<hash>`.
    pub fn identity(&self) -> String {
        format!("{}@{}", self.qualified, self.hash)
    }
    /// Parameter type classes, where each parameter type
    /// is a leaf class (`Nat`/`Int`/`Bool`/`Prop`/
    /// `BitVec w`); other types are `Custom`.
    pub fn param_tys(&self) -> Vec<LeanTy> {
        self.params.iter().map(|(_, ty)| lean_ty_of(ty)).collect()
    }
    pub fn return_lean_ty(&self) -> LeanTy {
        lean_ty_of(&self.return_ty)
    }
}

/// Map Lean type text to a VC-generation type class.
/// Unrecognized types keep their text as `Custom`, so a
/// binding must spell the same type to validate.
pub fn lean_ty_of(text: &str) -> LeanTy {
    let t = text.trim();
    match t {
        "Prop" => LeanTy::Prop,
        "Bool" => LeanTy::Bool,
        "Nat" => LeanTy::Nat,
        "Int" => LeanTy::Int,
        _ => match t
            .strip_prefix("BitVec ")
            .and_then(|w| w.trim().parse::<u32>().ok())
        {
            Some(w) => LeanTy::BitVec(w),
            None => LeanTy::Custom(t.to_string()),
        },
    }
}

/// Registry of Lean spec definitions scanned from source.
#[derive(Clone, Debug, Default)]
pub struct LeanSpecRegistry {
    pub defs: BTreeMap<String, LeanSpecDef>,
}

impl LeanSpecRegistry {
    /// Scan every `.lean` file under `dir` (recursively)
    /// for top-level definitions. Files that cannot be
    /// read are an error naming the path; definitions
    /// whose signature shape is outside the scanner's
    /// fragment are skipped (references to them then
    /// refuse by name as unknown).
    pub fn scan_dir(dir: &Path) -> Result<LeanSpecRegistry, String> {
        let mut reg = LeanSpecRegistry::default();
        let mut stack = vec![dir.to_path_buf()];
        let mut files = Vec::new();
        while let Some(d) = stack.pop() {
            let entries = std::fs::read_dir(&d)
                .map_err(|e| format!("lean spec census: read {}: {e}", d.display()))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("lean spec census: {e}"))?;
                let path = entry.path();
                if path.is_dir() {
                    // Build artifacts are not source.
                    if path.file_name().is_some_and(|n| n == ".lake") {
                        continue;
                    }
                    stack.push(path);
                } else if path.extension().is_some_and(|x| x == "lean") {
                    files.push(path);
                }
            }
        }
        files.sort();
        for path in files {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("lean spec census: read {}: {e}", path.display()))?;
            reg.scan_source(&text, &path.display().to_string());
        }
        Ok(reg)
    }

    /// Scan one source text. Namespace tracking covers
    /// `namespace A.B` / `end A.B` / bare `end`.
    pub fn scan_source(&mut self, text: &str, source: &str) {
        let mut namespaces: Vec<String> = Vec::new();
        let lines: Vec<&str> = text.lines().collect();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i].trim();
            if let Some(ns) = line.strip_prefix("namespace ") {
                namespaces.push(ns.trim().to_string());
                i += 1;
                continue;
            }
            if line == "end" || line.starts_with("end ") {
                namespaces.pop();
                i += 1;
                continue;
            }
            if let Some(rest) = line.strip_prefix("def ") {
                // Collect the definition: header up to `:=`,
                // then body lines until a blank line or a
                // line starting a new top-level declaration.
                let mut chunk = rest.to_string();
                let mut j = i;
                while !chunk.contains(":=") && j + 1 < lines.len() {
                    j += 1;
                    chunk.push(' ');
                    chunk.push_str(lines[j].trim());
                }
                if let Some((header, _)) = chunk.split_once(":=") {
                    let mut body_lines: Vec<String> = Vec::new();
                    if let Some((_, first)) = chunk.split_once(":=") {
                        if !first.trim().is_empty() {
                            body_lines.push(first.trim().to_string());
                        }
                    }
                    let mut k = j + 1;
                    while k < lines.len() {
                        let l = lines[k];
                        let t = l.trim();
                        if t.is_empty()
                            || is_top_level_decl(t)
                            || t.starts_with("/--")
                            || t.starts_with("/-!")
                        {
                            break;
                        }
                        body_lines.push(t.to_string());
                        k += 1;
                    }
                    if let Some(def) = parse_def_header(
                        header.trim(),
                        &namespaces.join("."),
                        &body_lines.join(" "),
                        source,
                    ) {
                        self.defs.insert(def.qualified.clone(), def);
                    }
                    i = k;
                    continue;
                }
            }
            i += 1;
        }
    }

    pub fn get(&self, qualified: &str) -> Option<&LeanSpecDef> {
        self.defs.get(qualified)
    }

    /// Validate one contract-surface reference: the name
    /// must exist and the binding's parameter/return type
    /// classes must match the scanned signature. Returns
    /// the verdict identity on success.
    pub fn validate(
        &self,
        qualified: &str,
        param_tys: &[LeanTy],
        return_ty: LeanTy,
    ) -> Result<String, String> {
        let def = self.defs.get(qualified).ok_or_else(|| {
            format!(
                "lean spec `{qualified}` not found in formal-lean census \
                 (named refusal: unknown Lean spec definition)"
            )
        })?;
        let want = def.param_tys();
        if want.len() != param_tys.len() {
            return Err(format!(
                "lean spec `{qualified}` takes {} explicit argument(s), \
                 binding supplies {} (named refusal)",
                want.len(),
                param_tys.len()
            ));
        }
        for (idx, (w, g)) in want.iter().zip(param_tys).enumerate() {
            if w != g {
                return Err(format!(
                    "lean spec `{qualified}` argument {idx} type {} \
                     vs binding {} (named refusal)",
                    w.lean_name(),
                    g.lean_name()
                ));
            }
        }
        if def.return_lean_ty() != return_ty {
            return Err(format!(
                "lean spec `{qualified}` returns {} vs binding {} \
                 (named refusal)",
                def.return_lean_ty().lean_name(),
                return_ty.lean_name()
            ));
        }
        Ok(def.identity())
    }

    /// Check a recorded verdict identity against the
    /// current definition: a mutated definition changes
    /// the hash and invalidates the verdict by name.
    pub fn check_identity(&self, identity: &str) -> Result<(), String> {
        let (qualified, hash) = identity.rsplit_once('@').ok_or_else(|| {
            format!("lean spec identity `{identity}` has no hash (named refusal)")
        })?;
        let def = self.defs.get(qualified).ok_or_else(|| {
            format!(
                "lean spec verdict identity `{identity}`: definition \
                 `{qualified}` no longer in formal-lean census \
                 (verdict invalidated)"
            )
        })?;
        if def.hash != hash {
            return Err(format!(
                "lean spec verdict identity `{identity}` invalidated: \
                 definition `{qualified}` now hashes {} (definition \
                 mutated since the verdict was recorded)",
                def.hash
            ));
        }
        Ok(())
    }
}

fn is_top_level_decl(t: &str) -> bool {
    [
        "def ",
        "theorem ",
        "lemma ",
        "namespace ",
        "end",
        "structure ",
        "inductive ",
        "instance ",
        "abbrev ",
        "section",
        "variable ",
        "import ",
        "open ",
        "#",
    ]
    .iter()
    .any(|p| t.starts_with(p))
}

/// Parse `name (a b : T) (c : U) : Ret` (explicit binders
/// only; implicit `{..}` binders are skipped, as they are
/// not part of the surface application).
fn parse_def_header(
    header: &str,
    namespace: &str,
    body: &str,
    source: &str,
) -> Option<LeanSpecDef> {
    let name_end = header
        .find(|c: char| c.is_whitespace() || c == '(' || c == '{' || c == ':')
        .unwrap_or(header.len());
    let name = &header[..name_end];
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '\'')
    {
        return None;
    }
    let rest = &header[name_end..];
    // Return type: text after the last top-level `:` that
    // is outside binders. Walk binders first.
    let mut params: Vec<(String, String)> = Vec::new();
    let mut idx = 0;
    let bytes = rest.as_bytes();
    let mut return_ty: Option<String> = None;
    while idx < rest.len() {
        let c = rest[idx..].chars().next().unwrap();
        if c.is_whitespace() {
            idx += 1;
            continue;
        }
        if c == '(' || c == '{' {
            let close = if c == '(' { ')' } else { '}' };
            let mut depth = 0usize;
            let start = idx;
            while idx < rest.len() {
                let ch = rest[idx..].chars().next().unwrap();
                if ch == c {
                    depth += 1;
                } else if ch == close {
                    depth -= 1;
                    if depth == 0 {
                        idx += 1;
                        break;
                    }
                }
                idx += ch.len_utf8();
            }
            let binder = &rest[start + 1..idx.saturating_sub(1)];
            if c == '(' {
                let (names, ty) = binder.split_once(':')?;
                for n in names.split_whitespace() {
                    params.push((n.to_string(), ty.trim().to_string()));
                }
            }
            continue;
        }
        if c == ':' {
            return_ty = Some(rest[idx + 1..].trim().to_string());
            break;
        }
        // Unparenthesized binder or other shape: outside
        // the scanner fragment.
        let _ = bytes;
        return None;
    }
    let return_ty = return_ty?;
    if return_ty.is_empty() {
        return None;
    }
    let qualified = if namespace.is_empty() {
        name.to_string()
    } else {
        format!("{namespace}.{name}")
    };
    let body_norm = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let sig = format!(
        "{qualified}({}) : {return_ty} := {body_norm}",
        params
            .iter()
            .map(|(n, t)| format!("{n} : {t}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let hash = fnv1a_hex(&sig);
    Some(LeanSpecDef {
        qualified,
        params,
        return_ty,
        body: body_norm,
        hash,
        source: source.to_string(),
    })
}

/// Generate the SMT `define-fun` form of a Lean spec
/// definition where the body is in fragment: parameters
/// are `Nat`/`Int`/`Bool` leaves, body is arithmetic
/// (`+ - *`, unary `-`), comparisons (`< ≤ > ≥ = ≠`),
/// boolean connectives (`∧ ∨ ¬ →`), parentheses, integer
/// literals (optionally `(n : Nat)`/`(n : Int)` cast),
/// and parameter references. `Nat` parameters encode as
/// SMT `Int` (the step-5 translator's leaf discipline;
/// nonnegativity is the caller's binding obligation,
/// exactly as for Tier 2 specs over count leaves).
/// Anything else refuses by name, naming the construct —
/// that refusal is what makes SMT discharge of e.g.
/// `QueueInvariant` a named refusal rather than a silent
/// abstraction.
pub fn lean_spec_smt_form(def: &LeanSpecDef) -> Result<FunDef, String> {
    let mut params: Vec<(String, Sort)> = Vec::new();
    for (name, ty) in &def.params {
        let sort = match ty.trim() {
            "Nat" | "Int" => Sort::Int,
            "Bool" => Sort::Bool,
            other => {
                return Err(format!(
                    "lean spec `{}` parameter `{name}` has type `{other}`: \
                     no SMT form (named refusal; Lean discharge only)",
                    def.qualified
                ))
            }
        };
        params.push((name.clone(), sort));
    }
    let ret_sort = match def.return_ty.trim() {
        "Prop" | "Bool" => Sort::Bool,
        "Nat" | "Int" => Sort::Int,
        other => {
            return Err(format!(
                "lean spec `{}` returns `{other}`: no SMT form \
                 (named refusal; Lean discharge only)",
                def.qualified
            ))
        }
    };
    let mut parser = BodyParser {
        toks: tokenize_body(&def.body),
        pos: 0,
        params: &params,
        qualified: &def.qualified,
    };
    let body = parser.parse_expr(0)?;
    if parser.pos != parser.toks.len() {
        return Err(format!(
            "lean spec `{}` body has trailing construct `{}`: no SMT form \
             (named refusal; Lean discharge only)",
            def.qualified,
            parser.toks[parser.pos..].join(" ")
        ));
    }
    if body.sort() != ret_sort {
        return Err(format!(
            "lean spec `{}` body sort {:?} vs return {:?}: no SMT form \
             (named refusal)",
            def.qualified,
            body.sort(),
            ret_sort
        ));
    }
    Ok(FunDef {
        name: lean_spec_app_name(&def.qualified),
        params,
        body,
        recursive: false,
        datatypes: Vec::new(),
    })
}

fn tokenize_body(body: &str) -> Vec<String> {
    let mut toks = Vec::new();
    let mut cur = String::new();
    for c in body.chars() {
        if c.is_whitespace() {
            if !cur.is_empty() {
                toks.push(std::mem::take(&mut cur));
            }
        } else if "()".contains(c) {
            if !cur.is_empty() {
                toks.push(std::mem::take(&mut cur));
            }
            toks.push(c.to_string());
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        toks.push(cur);
    }
    toks
}

struct BodyParser<'a> {
    toks: Vec<String>,
    pos: usize,
    params: &'a [(String, Sort)],
    qualified: &'a str,
}

impl BodyParser<'_> {
    fn peek(&self) -> Option<&str> {
        self.toks.get(self.pos).map(|s| s.as_str())
    }
    fn bump(&mut self) -> Option<String> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }
    fn refuse(&self, what: &str) -> String {
        format!(
            "lean spec `{}` body construct `{what}`: no SMT form \
             (named refusal; Lean discharge only)",
            self.qualified
        )
    }
    /// Precedence: → (1) ∧ ∨ (2) comparisons (3) + - (4)
    /// * (5) atoms.
    fn parse_expr(&mut self, min_prec: u8) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let (op, prec) = match self.peek() {
                Some("→") => ("→", 1),
                Some("∧") => ("∧", 2),
                Some("∨") => ("∨", 2),
                Some("<") => ("<", 3),
                Some("≤") => ("≤", 3),
                Some(">") => (">", 3),
                Some("≥") => ("≥", 3),
                Some("=") => ("=", 3),
                Some("≠") => ("≠", 3),
                Some("+") => ("+", 4),
                Some("-") => ("-", 4),
                Some("*") => ("*", 5),
                _ => break,
            };
            if prec < min_prec {
                break;
            }
            self.bump();
            let rhs = self.parse_expr(prec + 1)?;
            lhs = match op {
                "→" => Expr::implies(lhs, rhs),
                "∧" => Expr::and(vec![lhs, rhs]),
                "∨" => Expr::or(vec![lhs, rhs]),
                "<" => Expr::ult(lhs, rhs),
                "≤" => Expr::ule(lhs, rhs),
                ">" => Expr::ugt(lhs, rhs),
                "≥" => Expr::uge(lhs, rhs),
                "=" => Expr::eq(lhs, rhs),
                "≠" => Expr::eq(lhs, rhs).not(),
                "+" => Expr::add(lhs, rhs),
                "-" => Expr::sub(lhs, rhs),
                "*" => Expr::mul(lhs, rhs),
                _ => unreachable!(),
            };
        }
        Ok(lhs)
    }
    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some("¬") => {
                self.bump();
                Ok(self.parse_unary()?.not())
            }
            Some("-") => {
                self.bump();
                Ok(Expr::sub(Expr::int(0), self.parse_unary()?))
            }
            _ => self.parse_atom(),
        }
    }
    fn parse_atom(&mut self) -> Result<Expr, String> {
        let tok = self.bump().ok_or_else(|| self.refuse("<end of body>"))?;
        match tok.as_str() {
            "(" => {
                // `(n : Nat)` / `(n : Int)` literal cast, or
                // a parenthesized expression.
                if let (Some(n), Some(":")) = (
                    self.toks.get(self.pos).and_then(|t| t.parse::<i128>().ok()),
                    self.toks.get(self.pos + 1).map(|s| s.as_str()),
                ) {
                    self.pos += 2;
                    let _ty = self.bump();
                    if self.bump().as_deref() != Some(")") {
                        return Err(self.refuse("literal cast"));
                    }
                    return Ok(Expr::int(n));
                }
                let e = self.parse_expr(0)?;
                if self.bump().as_deref() != Some(")") {
                    return Err(self.refuse("unbalanced parenthesis"));
                }
                Ok(e)
            }
            "True" => Ok(Expr::Bool(true)),
            "False" => Ok(Expr::Bool(false)),
            _ => {
                if let Ok(n) = tok.parse::<i128>() {
                    return Ok(Expr::int(n));
                }
                if let Some((name, sort)) = self.params.iter().find(|(n, _)| n == &tok) {
                    return Ok(Expr::Var(name.clone(), *sort));
                }
                Err(self.refuse(&tok))
            }
        }
    }
}

/// Qualified names of Lean spec references in a contract
/// predicate, first-use order.
pub fn lean_spec_refs(e: &Expr) -> Vec<String> {
    fn walk(e: &Expr, out: &mut Vec<String>) {
        match e {
            Expr::App(name, args, _) => {
                if let Some(q) = lean_spec_qualified(name) {
                    if !out.contains(&q) {
                        out.push(q);
                    }
                }
                for a in args {
                    walk(a, out);
                }
            }
            Expr::Not(a)
            | Expr::BvNot(a)
            | Expr::BvNeg(a)
            | Expr::ZExt(a, _)
            | Expr::SExt(a, _)
            | Expr::Extract(a, _, _) => walk(a, out),
            Expr::And(v) | Expr::Or(v) => {
                for c in v {
                    walk(c, out);
                }
            }
            Expr::Implies(a, b)
            | Expr::Eq(a, b)
            | Expr::BvBin(_, a, b)
            | Expr::BvCmp(_, a, b)
            | Expr::Concat(a, b) => {
                walk(a, out);
                walk(b, out);
            }
            Expr::Ite(c, a, b) => {
                walk(c, out);
                walk(a, out);
                walk(b, out);
            }
            Expr::Forall(_, body) | Expr::Exists(_, body) => walk(body, out),
            Expr::DataApp(_, args, _) => {
                for a in args {
                    walk(a, out);
                }
            }
            Expr::Bool(_) | Expr::Bv(_, _) | Expr::Var(_, _) => {}
        }
    }
    let mut out = Vec::new();
    walk(e, &mut out);
    out
}

/// Coerce Lean spec application arguments to the SMT
/// form's parameter sorts (surface literals lower as
/// BV64; a `Nat`/`Int` form parameter is SMT `Int`).
/// Literal arguments convert; width changes on BV
/// arguments zero-extend/extract; a non-literal argument
/// whose sort cannot match the form parameter refuses
/// by name rather than producing a malformed query.
pub fn coerce_lean_spec_args(e: &Expr, forms: &[FunDef]) -> Result<Expr, String> {
    Ok(match e {
        Expr::App(name, args, sort) => {
            let args: Vec<Expr> = args
                .iter()
                .map(|a| coerce_lean_spec_args(a, forms))
                .collect::<Result<_, _>>()?;
            if lean_spec_qualified(name).is_some() {
                if let Some(form) = forms.iter().find(|d| &d.name == name) {
                    if form.params.len() != args.len() {
                        return Err(format!(
                            "lean spec `{}` arity {} vs SMT form {} (named refusal)",
                            lean_spec_qualified(name).unwrap(),
                            args.len(),
                            form.params.len()
                        ));
                    }
                    let mut coerced = Vec::new();
                    for (i, (arg, (_, want))) in
                        args.into_iter().zip(form.params.iter()).enumerate()
                    {
                        coerced.push(coerce_arg(arg, *want).ok_or_else(|| {
                            format!(
                                "lean spec `{}` argument {i} sort cannot match \
                                 SMT form parameter {want:?} (named refusal)",
                                lean_spec_qualified(name).unwrap()
                            )
                        })?);
                    }
                    return Ok(Expr::App(name.clone(), coerced, *sort));
                }
            }
            Expr::App(name.clone(), args, *sort)
        }
        Expr::Not(a) => Expr::Not(Box::new(coerce_lean_spec_args(a, forms)?)),
        Expr::And(v) => Expr::And(
            v.iter()
                .map(|c| coerce_lean_spec_args(c, forms))
                .collect::<Result<_, _>>()?,
        ),
        Expr::Or(v) => Expr::Or(
            v.iter()
                .map(|c| coerce_lean_spec_args(c, forms))
                .collect::<Result<_, _>>()?,
        ),
        Expr::Implies(a, b) => Expr::Implies(
            Box::new(coerce_lean_spec_args(a, forms)?),
            Box::new(coerce_lean_spec_args(b, forms)?),
        ),
        Expr::Eq(a, b) => Expr::Eq(
            Box::new(coerce_lean_spec_args(a, forms)?),
            Box::new(coerce_lean_spec_args(b, forms)?),
        ),
        Expr::Ite(c, a, b) => Expr::Ite(
            Box::new(coerce_lean_spec_args(c, forms)?),
            Box::new(coerce_lean_spec_args(a, forms)?),
            Box::new(coerce_lean_spec_args(b, forms)?),
        ),
        Expr::BvBin(op, a, b) => Expr::BvBin(
            op,
            Box::new(coerce_lean_spec_args(a, forms)?),
            Box::new(coerce_lean_spec_args(b, forms)?),
        ),
        Expr::BvCmp(op, a, b) => Expr::BvCmp(
            op,
            Box::new(coerce_lean_spec_args(a, forms)?),
            Box::new(coerce_lean_spec_args(b, forms)?),
        ),
        Expr::BvNot(a) => Expr::BvNot(Box::new(coerce_lean_spec_args(a, forms)?)),
        Expr::BvNeg(a) => Expr::BvNeg(Box::new(coerce_lean_spec_args(a, forms)?)),
        Expr::ZExt(a, w) => Expr::ZExt(Box::new(coerce_lean_spec_args(a, forms)?), *w),
        Expr::SExt(a, w) => Expr::SExt(Box::new(coerce_lean_spec_args(a, forms)?), *w),
        Expr::Extract(a, hi, lo) => {
            Expr::Extract(Box::new(coerce_lean_spec_args(a, forms)?), *hi, *lo)
        }
        Expr::Concat(a, b) => Expr::Concat(
            Box::new(coerce_lean_spec_args(a, forms)?),
            Box::new(coerce_lean_spec_args(b, forms)?),
        ),
        Expr::Forall(binders, body) => Expr::Forall(
            binders.clone(),
            Box::new(coerce_lean_spec_args(body, forms)?),
        ),
        Expr::Exists(binders, body) => Expr::Exists(
            binders.clone(),
            Box::new(coerce_lean_spec_args(body, forms)?),
        ),
        Expr::DataApp(name, args, sort) => Expr::DataApp(
            name.clone(),
            args.iter()
                .map(|a| coerce_lean_spec_args(a, forms))
                .collect::<Result<_, _>>()?,
            *sort,
        ),
        Expr::Bool(_) | Expr::Bv(_, _) | Expr::Var(_, _) => e.clone(),
    })
}

fn coerce_arg(arg: Expr, want: Sort) -> Option<Expr> {
    if arg.sort() == want {
        return Some(arg);
    }
    match (arg, want) {
        (Expr::Bv(v, 64), Sort::Int) => Some(Expr::int(v as u64 as i64 as i128)),
        (Expr::Bv(v, _), Sort::Int) => Some(Expr::int(v as i128)),
        (Expr::Bv(v, 0), Sort::Bv(w)) => Some(Expr::bv(v, w)),
        (a, Sort::Bv(w)) => match a.sort() {
            Sort::Bv(v) if v < w => Some(a.zext(w)),
            Sort::Bv(v) if v > w => Some(Expr::Extract(Box::new(a), w - 1, 0)),
            _ => None,
        },
        _ => None,
    }
}
