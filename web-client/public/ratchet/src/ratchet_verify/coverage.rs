//! Functional coverage (MVP spec §8): coverpoints with named bins,
//! ignore/illegal bins, two-coverpoint crosses, transition bins,
//! and N-way crosses. Sampling is explicit. Merge across seeds is
//! implemented (shape-checked), as is a hand-rolled JSON coverage
//! database format (save/load/merge-from-serialized, see
//! `merge_serialized_runs`).
//!
//! Semantics are aligned with the formal layer's coverage
//! (`ratchet-formal`): illegal bins are checked before ignore
//! bins, so a value in both is a named illegal failure, never
//! silently dropped; overlapping regular bins are refused by
//! name instead of first-match attribution. Predicate overlap
//! is not decidable at construction in general, so overlap is
//! refused by name when a sampled/classified value matches more
//! than one bin (duplicate labels/values refuse at registration).

use std::rc::Rc;

type Pred<T> = Rc<dyn Fn(&T) -> bool>;

struct Bin<T> {
    label: String,
    pred: Pred<T>,
    hits: u64,
}

/// A coverpoint over values of `T`. A sampled value matching
/// more than one regular bin is refused by name (overlap), never
/// first-match attributed. `illegal` matches are reported by
/// [`Coverpoint::sample`] returning the illegal label and take
/// precedence over `ignore`; `ignore` matches are dropped.
pub struct Coverpoint<T> {
    name: String,
    bins: Vec<Bin<T>>,
    ignore: Vec<Pred<T>>,
    illegal: Vec<Bin<T>>,
    samples: u64,
    ignored: u64,
    unhit_samples: u64,
}

impl<T> Coverpoint<T> {
    pub fn new(name: &str) -> Self {
        Coverpoint {
            name: name.to_string(),
            bins: Vec::new(),
            ignore: Vec::new(),
            illegal: Vec::new(),
            samples: 0,
            ignored: 0,
            unhit_samples: 0,
        }
    }

    pub fn bin(mut self, label: &str, pred: impl Fn(&T) -> bool + 'static) -> Self {
        assert!(
            !self.bins.iter().any(|b| b.label == label),
            "coverage overlap refused by name: coverpoint `{}` duplicate bin label `{label}`",
            self.name
        );
        self.bins.push(Bin {
            label: label.to_string(),
            pred: Rc::new(pred),
            hits: 0,
        });
        self
    }

    /// Convenience: one bin per value in `values`, labeled by Debug.
    pub fn bins_for_values(mut self, values: &[T]) -> Self
    where
        T: Clone + PartialEq + std::fmt::Debug + 'static,
    {
        for (i, v) in values.iter().enumerate() {
            assert!(
                !values[..i].contains(v),
                "coverage overlap refused by name: coverpoint `{}` duplicate bin value {v:?}",
                self.name
            );
            let v = v.clone();
            self.bins.push(Bin {
                label: format!("{v:?}"),
                pred: Rc::new(move |x: &T| *x == v),
                hits: 0,
            });
        }
        self
    }

    pub fn ignore(mut self, pred: impl Fn(&T) -> bool + 'static) -> Self {
        self.ignore.push(Rc::new(pred));
        self
    }

    pub fn illegal(mut self, label: &str, pred: impl Fn(&T) -> bool + 'static) -> Self {
        self.illegal.push(Bin {
            label: label.to_string(),
            pred: Rc::new(pred),
            hits: 0,
        });
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Label of the bin `v` falls in, without recording a hit.
    /// Panics naming the bins if `v` matches more than one
    /// (overlap refused by name, as in [`Coverpoint::sample`]).
    pub fn classify(&self, v: &T) -> Option<String> {
        let mut hits = self.bins.iter().filter(|b| (b.pred)(v));
        let first = hits.next()?;
        if let Some(second) = hits.next() {
            panic!(
                "coverage overlap refused by name: coverpoint `{}` bins `{}` and `{}` both match the sampled value",
                self.name, first.label, second.label
            );
        }
        Some(first.label.clone())
    }

    /// Record one sample. Returns `Err(label)` if an illegal bin
    /// was hit (the caller reports it as an error), `Ok(Some(label))`
    /// for a bin hit, `Ok(None)` for ignored/unbinned samples.
    pub fn sample(&mut self, v: &T) -> Result<Option<String>, String> {
        self.samples += 1;
        // Illegal before ignore (aligned with formal coverage):
        // a value in both is a named illegal failure.
        for b in &mut self.illegal {
            if (b.pred)(v) {
                b.hits += 1;
                return Err(b.label.clone());
            }
        }
        if self.ignore.iter().any(|p| p(v)) {
            self.ignored += 1;
            return Ok(None);
        }
        let matched: Vec<usize> = self
            .bins
            .iter()
            .enumerate()
            .filter(|(_, b)| (b.pred)(v))
            .map(|(i, _)| i)
            .collect();
        match matched.as_slice() {
            [] => {
                self.unhit_samples += 1;
                Ok(None)
            }
            [i] => {
                self.bins[*i].hits += 1;
                Ok(Some(self.bins[*i].label.clone()))
            }
            [i, j, ..] => Err(format!(
                "coverage overlap refused by name: coverpoint `{}` bins `{}` and `{}` both match the sampled value",
                self.name, self.bins[*i].label, self.bins[*j].label
            )),
        }
    }

    pub fn bin_labels(&self) -> Vec<&str> {
        self.bins.iter().map(|b| b.label.as_str()).collect()
    }

    pub fn bin_hits(&self, label: &str) -> u64 {
        self.bins
            .iter()
            .find(|b| b.label == label)
            .map(|b| b.hits)
            .unwrap_or(0)
    }

    pub fn hit_bins(&self) -> usize {
        self.bins.iter().filter(|b| b.hits > 0).count()
    }

    pub fn total_bins(&self) -> usize {
        self.bins.len()
    }

    pub fn percent(&self) -> f64 {
        if self.bins.is_empty() {
            100.0
        } else {
            100.0 * self.hit_bins() as f64 / self.bins.len() as f64
        }
    }

    pub fn unhit_labels(&self) -> Vec<String> {
        self.bins
            .iter()
            .filter(|b| b.hits == 0)
            .map(|b| b.label.clone())
            .collect()
    }

    /// Merge counts from another run of the same coverpoint
    /// (same name and bin labels, e.g. across seeds). Mismatched
    /// shape is an error naming the difference, never a silent
    /// partial merge.
    pub fn merge(&mut self, other: &Coverpoint<T>) -> Result<(), String> {
        if self.name != other.name {
            return Err(format!(
                "coverage merge: name mismatch {} vs {}",
                self.name, other.name
            ));
        }
        let mine: Vec<&str> = self.bins.iter().map(|b| b.label.as_str()).collect();
        let theirs: Vec<&str> = other.bins.iter().map(|b| b.label.as_str()).collect();
        if mine != theirs {
            return Err(format!(
                "coverage merge {}: bin labels differ {mine:?} vs {theirs:?}",
                self.name
            ));
        }
        for (a, b) in self.bins.iter_mut().zip(other.bins.iter()) {
            a.hits += b.hits;
        }
        for (a, b) in self.illegal.iter_mut().zip(other.illegal.iter()) {
            a.hits += b.hits;
        }
        self.samples += other.samples;
        self.ignored += other.ignored;
        self.unhit_samples += other.unhit_samples;
        Ok(())
    }

    pub fn report_line(&self) -> String {
        let unhit = self.unhit_labels();
        format!(
            "coverage {}: {}/{} bins ({:.1}%), {} samples{}",
            self.name,
            self.hit_bins(),
            self.total_bins(),
            self.percent(),
            self.samples,
            if unhit.is_empty() {
                String::new()
            } else {
                format!(", unhit: {}", unhit.join(", "))
            }
        )
    }
}

/// Cross of two coverpoints: cartesian bins over their labels,
/// minus ignored combinations. Sample with the same values the two
/// coverpoints sample.
pub struct Cross<A, B> {
    name: String,
    a_labels: Vec<String>,
    b_labels: Vec<String>,
    ignore: Vec<(String, String)>,
    hits: std::collections::HashMap<(String, String), u64>,
    samples: u64,
    _marker: std::marker::PhantomData<(A, B)>,
}

impl<A, B> Cross<A, B> {
    pub fn new(name: &str, a: &Coverpoint<A>, b: &Coverpoint<B>) -> Self {
        Cross {
            name: name.to_string(),
            a_labels: a.bins.iter().map(|x| x.label.clone()).collect(),
            b_labels: b.bins.iter().map(|x| x.label.clone()).collect(),
            ignore: Vec::new(),
            hits: std::collections::HashMap::new(),
            samples: 0,
            _marker: std::marker::PhantomData,
        }
    }

    pub fn ignore(mut self, a_label: &str, b_label: &str) -> Self {
        self.ignore.push((a_label.to_string(), b_label.to_string()));
        self
    }

    fn is_ignored(&self, a: &str, b: &str) -> bool {
        self.ignore.iter().any(|(x, y)| x == a && y == b)
    }

    pub fn sample(&mut self, a: &Coverpoint<A>, av: &A, b: &Coverpoint<B>, bv: &B) {
        if let (Some(al), Some(bl)) = (a.classify(av), b.classify(bv)) {
            self.sample_labels(&al, &bl);
        }
    }

    pub fn sample_labels(&mut self, al: &str, bl: &str) {
        if !self.is_ignored(al, bl) {
            *self
                .hits
                .entry((al.to_string(), bl.to_string()))
                .or_insert(0) += 1;
            self.samples += 1;
        }
    }

    pub fn total_bins(&self) -> usize {
        self.a_labels
            .iter()
            .flat_map(|a| self.b_labels.iter().map(move |b| (a, b)))
            .filter(|(a, b)| !self.is_ignored(a, b))
            .count()
    }

    pub fn hit_bins(&self) -> usize {
        self.hits.len()
    }

    pub fn percent(&self) -> f64 {
        let total = self.total_bins();
        if total == 0 {
            100.0
        } else {
            100.0 * self.hit_bins() as f64 / total as f64
        }
    }

    pub fn merge(&mut self, other: &Cross<A, B>) -> Result<(), String> {
        if self.name != other.name
            || self.a_labels != other.a_labels
            || self.b_labels != other.b_labels
            || self.ignore != other.ignore
        {
            return Err(format!(
                "coverage merge: cross {} shape mismatch",
                self.name
            ));
        }
        for (k, v) in &other.hits {
            *self.hits.entry(k.clone()).or_insert(0) += *v;
        }
        self.samples += other.samples;
        Ok(())
    }

    pub fn report_line(&self) -> String {
        let mut unhit = Vec::new();
        for a in &self.a_labels {
            for b in &self.b_labels {
                if !self.is_ignored(a, b) && !self.hits.contains_key(&(a.clone(), b.clone())) {
                    unhit.push(format!("{a}x{b}"));
                }
            }
        }
        format!(
            "coverage {}: {}/{} cross bins ({:.1}%), {} samples{}",
            self.name,
            self.hit_bins(),
            self.total_bins(),
            self.percent(),
            self.samples,
            if unhit.is_empty() {
                String::new()
            } else {
                format!(", unhit: {}", unhit.join(", "))
            }
        )
    }
}

/// Coverage-driven generation: per-bin item generators; each draw
/// targets a randomly chosen *unhit* bin (all bins once coverage
/// is full), samples the coverpoint, and returns the item. Closes
/// coverage holes by construction instead of by seed luck.
type BinGen<T> = Box<dyn FnMut(&mut crate::stimulus::Rng) -> T>;

pub struct CoverageDriven<T> {
    coverpoint: std::rc::Rc<std::cell::RefCell<Coverpoint<T>>>,
    generators: Vec<(String, BinGen<T>)>,
}

impl<T> CoverageDriven<T> {
    pub fn new(coverpoint: std::rc::Rc<std::cell::RefCell<Coverpoint<T>>>) -> Self {
        CoverageDriven {
            coverpoint,
            generators: Vec::new(),
        }
    }

    /// Register the generator for one bin label. Unknown labels
    /// panic at registration, not at draw time.
    pub fn bin_gen(
        mut self,
        label: &str,
        gen: impl FnMut(&mut crate::stimulus::Rng) -> T + 'static,
    ) -> Self {
        assert!(
            self.coverpoint.borrow().bin_labels().contains(&label),
            "coverage-driven: unknown bin {label:?} for coverpoint {}",
            self.coverpoint.borrow().name()
        );
        self.generators.push((label.to_string(), Box::new(gen)));
        self
    }

    pub fn gen(&mut self, rng: &mut crate::stimulus::Rng) -> T {
        assert!(
            !self.generators.is_empty(),
            "coverage-driven: no bin generators registered"
        );
        let unhit = self.coverpoint.borrow().unhit_labels();
        let candidates: Vec<usize> = self
            .generators
            .iter()
            .enumerate()
            .filter(|(_, (label, _))| unhit.is_empty() || unhit.contains(label))
            .map(|(i, _)| i)
            .collect();
        let pick = candidates[rng.below(candidates.len() as u64) as usize];
        let item = (self.generators[pick].1)(rng);
        let _ = self.coverpoint.borrow_mut().sample(&item);
        item
    }

    pub fn percent(&self) -> f64 {
        self.coverpoint.borrow().percent()
    }
}

// ---------- transition bins, N-way cross, serialization ----------
//
// Additive cluster: `Transitions` (prev -> curr pairs over bin
// labels, `*` wildcard endpoints, illegal/ignore transitions),
// `NCross` (N axes, wildcard ignore/illegal patterns, sampling by
// labels or bin indices/tuples), and a hand-rolled JSON coverage
// database format (no new dependencies) for `Coverpoint`, `Cross`,
// `Transitions`, and `NCross`. Predicates are not serializable, so
// loading applies counts onto a freshly constructed coverpoint of
// the same shape (name and labels/patterns shape-checked, as in
// `merge`); a mismatched or malformed document is an error naming
// the difference and leaves the target unchanged.

use std::collections::{HashMap, HashSet};

/// Minimal JSON value for the coverage database format. Numbers
/// are counts, so only non-negative integers are accepted.
#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(text: &'a str) -> Result<Json, String> {
        let mut p = JsonParser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        let v = p.value()?;
        p.ws();
        if p.pos != p.bytes.len() {
            return Err(format!(
                "coverage json: trailing characters at byte {}",
                p.pos
            ));
        }
        Ok(v)
    }

    fn ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Result<u8, String> {
        self.ws();
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "coverage json: unexpected end of input".to_string())
    }

    fn expect(&mut self, b: u8) -> Result<(), String> {
        if self.peek()? == b {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "coverage json: expected `{}` at byte {}",
                b as char, self.pos
            ))
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        match self.peek()? {
            b'{' => {
                self.pos += 1;
                let mut obj = Vec::new();
                if self.peek()? == b'}' {
                    self.pos += 1;
                    return Ok(Json::Obj(obj));
                }
                loop {
                    let key = match self.value()? {
                        Json::Str(s) => s,
                        _ => {
                            return Err(format!(
                                "coverage json: object key must be a string at byte {}",
                                self.pos
                            ))
                        }
                    };
                    self.expect(b':')?;
                    let val = self.value()?;
                    obj.push((key, val));
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Ok(Json::Obj(obj));
                        }
                        c => {
                            return Err(format!(
                                "coverage json: expected `,` or `}}`, found `{}` at byte {}",
                                c as char, self.pos
                            ))
                        }
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut arr = Vec::new();
                if self.peek()? == b']' {
                    self.pos += 1;
                    return Ok(Json::Arr(arr));
                }
                loop {
                    arr.push(self.value()?);
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Ok(Json::Arr(arr));
                        }
                        c => {
                            return Err(format!(
                                "coverage json: expected `,` or `]`, found `{}` at byte {}",
                                c as char, self.pos
                            ))
                        }
                    }
                }
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            c if c.is_ascii_digit() => {
                let start = self.pos;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                    self.pos += 1;
                }
                if self.pos < self.bytes.len()
                    && matches!(self.bytes[self.pos], b'.' | b'e' | b'E' | b'-' | b'+')
                {
                    return Err("coverage json: counts must be non-negative integers".to_string());
                }
                let text = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
                text.parse::<u64>()
                    .map(Json::Num)
                    .map_err(|_| format!("coverage json: count `{text}` out of range"))
            }
            c => Err(format!(
                "coverage json: unexpected `{}` at byte {}",
                c as char, self.pos
            )),
        }
    }

    fn literal(&mut self, word: &str, val: Json) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(val)
        } else {
            Err(format!(
                "coverage json: invalid literal at byte {}",
                self.pos
            ))
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("coverage json: truncated \\u escape".to_string());
        }
        let text = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "coverage json: invalid \\u escape".to_string())?;
        let v = u32::from_str_radix(text, 16)
            .map_err(|_| "coverage json: invalid \\u escape".to_string())?;
        self.pos += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let b = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| "coverage json: unterminated string".to_string())?;
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| "coverage json: unterminated escape".to_string())?;
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            if (0xd800..0xdc00).contains(&hi) {
                                // High surrogate: a low one must follow.
                                if self.bytes[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    let lo = self.hex4()?;
                                    if (0xdc00..0xe000).contains(&lo) {
                                        let c = 0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00);
                                        out.push(char::from_u32(c).ok_or_else(|| {
                                            "coverage json: invalid surrogate pair".to_string()
                                        })?);
                                    } else {
                                        return Err(
                                            "coverage json: invalid surrogate pair".to_string()
                                        );
                                    }
                                } else {
                                    return Err("coverage json: unpaired surrogate".to_string());
                                }
                            } else {
                                out.push(char::from_u32(hi).ok_or_else(|| {
                                    "coverage json: invalid \\u escape".to_string()
                                })?);
                            }
                        }
                        _ => return Err("coverage json: invalid escape".to_string()),
                    }
                }
                _ => {
                    // Copy the full UTF-8 sequence starting at b.
                    let start = self.pos - 1;
                    let len = if b < 0x80 {
                        1
                    } else if b >= 0xf0 {
                        4
                    } else if b >= 0xe0 {
                        3
                    } else {
                        2
                    };
                    let end = start + len;
                    if end > self.bytes.len() {
                        return Err("coverage json: truncated UTF-8".to_string());
                    }
                    out.push_str(
                        std::str::from_utf8(&self.bytes[start..end])
                            .map_err(|_| "coverage json: invalid UTF-8".to_string())?,
                    );
                    self.pos = end;
                }
            }
        }
    }
}

/// JSON-quoted, escaped form of `s`.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_str_array(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| json_escape(s)).collect();
    format!("[{}]", parts.join(","))
}

fn json_opt(s: &Option<String>) -> String {
    match s {
        Some(v) => json_escape(v),
        None => "null".to_string(),
    }
}

fn json_get<'a>(obj: &'a Json, key: &str) -> Option<&'a Json> {
    match obj {
        Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

fn json_req<'a>(obj: &'a Json, key: &str, ctx: &str) -> Result<&'a Json, String> {
    json_get(obj, key).ok_or_else(|| format!("coverage json {ctx}: missing field `{key}`"))
}

fn json_req_str(obj: &Json, key: &str, ctx: &str) -> Result<String, String> {
    match json_req(obj, key, ctx)? {
        Json::Str(s) => Ok(s.clone()),
        _ => Err(format!(
            "coverage json {ctx}: field `{key}` must be a string"
        )),
    }
}

fn json_req_u64(obj: &Json, key: &str, ctx: &str) -> Result<u64, String> {
    match json_req(obj, key, ctx)? {
        Json::Num(n) => Ok(*n),
        _ => Err(format!(
            "coverage json {ctx}: field `{key}` must be a non-negative integer"
        )),
    }
}

fn json_req_arr<'a>(obj: &'a Json, key: &str, ctx: &str) -> Result<&'a [Json], String> {
    match json_req(obj, key, ctx)? {
        Json::Arr(a) => Ok(a),
        _ => Err(format!(
            "coverage json {ctx}: field `{key}` must be an array"
        )),
    }
}

fn json_labels(v: &Json, ctx: &str) -> Result<Vec<String>, String> {
    match v {
        Json::Arr(items) => items
            .iter()
            .map(|i| match i {
                Json::Str(s) => Ok(s.clone()),
                _ => Err(format!("coverage json {ctx}: labels must be strings")),
            })
            .collect(),
        _ => Err(format!("coverage json {ctx}: expected an array of labels")),
    }
}

fn json_opt_label(v: &Json, ctx: &str) -> Result<Option<String>, String> {
    match v {
        Json::Null => Ok(None),
        Json::Str(s) => Ok(Some(s.clone())),
        _ => Err(format!(
            "coverage json {ctx}: expected a label or null (wildcard)"
        )),
    }
}

/// Parse a coverage document and check its kind/version header.
fn json_parse_doc(text: &str, kind: &str) -> Result<Json, String> {
    let doc = JsonParser::parse(text)?;
    let got = json_req_str(&doc, "kind", kind)?;
    if got != kind {
        return Err(format!(
            "coverage json: expected kind `{kind}`, found `{got}`"
        ));
    }
    let version = json_req_u64(&doc, "version", kind)?;
    if version != 1 {
        return Err(format!(
            "coverage json {kind}: unsupported version {version}"
        ));
    }
    Ok(doc)
}

fn apply_count(dst: &mut u64, v: u64, merge: bool) {
    if merge {
        *dst += v;
    } else {
        *dst = v;
    }
}

/// A coverage object that can save its state to a JSON string and
/// load/merge such a string back. Implemented by `Coverpoint`,
/// `Cross`, `Transitions`, and `NCross`; the inherent methods of
/// the same names do the work, so importing this trait is only
/// needed for generic helpers such as [`merge_serialized_runs`].
pub trait SerializableCoverage {
    fn to_json(&self) -> String;
    /// Replace counts with the serialized state (shape-checked).
    fn load_json(&mut self, json: &str) -> Result<(), String>;
    /// Add the serialized counts to the current counts
    /// (shape-checked), e.g. merging another run/seed.
    fn merge_json(&mut self, json: &str) -> Result<(), String>;
    fn report_line(&self) -> String;
}

/// Caller-owned merged report across runs: merge each serialized
/// run into `target` (which the caller constructs and keeps; there
/// is no global coverage registry) and return its report line.
/// Each run is shape-checked and applied atomically; if a later
/// run fails, earlier runs stay merged and the error names the
/// offending run index.
pub fn merge_serialized_runs<C: SerializableCoverage>(
    target: &mut C,
    runs: &[&str],
) -> Result<String, String> {
    for (i, run) in runs.iter().enumerate() {
        target
            .merge_json(run)
            .map_err(|e| format!("merge_serialized_runs: run {i}: {e}"))?;
    }
    Ok(target.report_line())
}

// ----- Coverpoint / Cross serialization -----

impl<T> Coverpoint<T> {
    pub fn samples(&self) -> u64 {
        self.samples
    }

    pub fn ignored(&self) -> u64 {
        self.ignored
    }

    pub fn illegal_hits(&self, label: &str) -> u64 {
        self.illegal
            .iter()
            .find(|b| b.label == label)
            .map(|b| b.hits)
            .unwrap_or(0)
    }

    /// Serialize counts (not predicates) as a JSON document.
    pub fn to_json(&self) -> String {
        let bins: Vec<String> = self
            .bins
            .iter()
            .map(|b| {
                format!(
                    "{{\"label\":{},\"hits\":{}}}",
                    json_escape(&b.label),
                    b.hits
                )
            })
            .collect();
        let illegal: Vec<String> = self
            .illegal
            .iter()
            .map(|b| {
                format!(
                    "{{\"label\":{},\"hits\":{}}}",
                    json_escape(&b.label),
                    b.hits
                )
            })
            .collect();
        format!(
            "{{\"kind\":\"coverpoint\",\"version\":1,\"name\":{},\"bins\":[{}],\"illegal\":[{}],\"samples\":{},\"ignored\":{},\"unhit_samples\":{}}}",
            json_escape(&self.name),
            bins.join(","),
            illegal.join(","),
            self.samples,
            self.ignored,
            self.unhit_samples
        )
    }

    /// Replace counts from a [`Coverpoint::to_json`] document of
    /// the same shape (name, bin labels, illegal labels).
    pub fn load_json(&mut self, json: &str) -> Result<(), String> {
        self.apply_json(json, false)
    }

    /// Add counts from a serialized run of the same shape.
    pub fn merge_json(&mut self, json: &str) -> Result<(), String> {
        self.apply_json(json, true)
    }

    fn apply_json(&mut self, json: &str, merge: bool) -> Result<(), String> {
        let doc = json_parse_doc(json, "coverpoint")?;
        let ctx = format!("coverpoint `{}`", self.name);
        let name = json_req_str(&doc, "name", &ctx)?;
        if name != self.name {
            return Err(format!(
                "coverage merge: name mismatch {} vs {}",
                self.name, name
            ));
        }
        let read_bins = |key: &str, mine: &[Bin<T>]| -> Result<Vec<u64>, String> {
            let arr = json_req_arr(&doc, key, &ctx)?;
            let mut labels = Vec::new();
            let mut hits = Vec::new();
            for entry in arr {
                labels.push(json_req_str(entry, "label", &ctx)?);
                hits.push(json_req_u64(entry, "hits", &ctx)?);
            }
            let mine_labels: Vec<&str> = mine.iter().map(|b| b.label.as_str()).collect();
            if labels.iter().map(|s| s.as_str()).collect::<Vec<_>>() != mine_labels {
                return Err(format!(
                    "coverage merge {}: {} labels differ {mine_labels:?} vs {labels:?}",
                    self.name,
                    if key == "bins" { "bin" } else { key }
                ));
            }
            Ok(hits)
        };
        // Validate everything before mutating (atomic apply).
        let bin_hits = read_bins("bins", &self.bins)?;
        let illegal_hits = read_bins("illegal", &self.illegal)?;
        let samples = json_req_u64(&doc, "samples", &ctx)?;
        let ignored = json_req_u64(&doc, "ignored", &ctx)?;
        let unhit_samples = json_req_u64(&doc, "unhit_samples", &ctx)?;
        for (b, h) in self.bins.iter_mut().zip(bin_hits) {
            apply_count(&mut b.hits, h, merge);
        }
        for (b, h) in self.illegal.iter_mut().zip(illegal_hits) {
            apply_count(&mut b.hits, h, merge);
        }
        apply_count(&mut self.samples, samples, merge);
        apply_count(&mut self.ignored, ignored, merge);
        apply_count(&mut self.unhit_samples, unhit_samples, merge);
        Ok(())
    }
}

impl<T> SerializableCoverage for Coverpoint<T> {
    fn to_json(&self) -> String {
        Coverpoint::to_json(self)
    }
    fn load_json(&mut self, json: &str) -> Result<(), String> {
        Coverpoint::load_json(self, json)
    }
    fn merge_json(&mut self, json: &str) -> Result<(), String> {
        Coverpoint::merge_json(self, json)
    }
    fn report_line(&self) -> String {
        Coverpoint::report_line(self)
    }
}

impl<A, B> Cross<A, B> {
    pub fn samples(&self) -> u64 {
        self.samples
    }

    pub fn hits_for(&self, a_label: &str, b_label: &str) -> u64 {
        self.hits
            .get(&(a_label.to_string(), b_label.to_string()))
            .copied()
            .unwrap_or(0)
    }

    pub fn unhit_labels(&self) -> Vec<String> {
        let mut unhit = Vec::new();
        for a in &self.a_labels {
            for b in &self.b_labels {
                if !self.is_ignored(a, b) && !self.hits.contains_key(&(a.clone(), b.clone())) {
                    unhit.push(format!("{a}x{b}"));
                }
            }
        }
        unhit
    }

    /// Serialize counts as a JSON document (hits sorted, so the
    /// output is deterministic).
    pub fn to_json(&self) -> String {
        let ignore: Vec<String> = self
            .ignore
            .iter()
            .map(|(a, b)| format!("[{},{}]", json_escape(a), json_escape(b)))
            .collect();
        let mut hits: Vec<(&(String, String), &u64)> = self.hits.iter().collect();
        hits.sort();
        let hits: Vec<String> = hits
            .iter()
            .map(|((a, b), h)| {
                format!(
                    "{{\"a\":{},\"b\":{},\"hits\":{}}}",
                    json_escape(a),
                    json_escape(b),
                    h
                )
            })
            .collect();
        format!(
            "{{\"kind\":\"cross\",\"version\":1,\"name\":{},\"a_labels\":{},\"b_labels\":{},\"ignore\":[{}],\"hits\":[{}],\"samples\":{}}}",
            json_escape(&self.name),
            json_str_array(&self.a_labels),
            json_str_array(&self.b_labels),
            ignore.join(","),
            hits.join(","),
            self.samples
        )
    }

    pub fn load_json(&mut self, json: &str) -> Result<(), String> {
        self.apply_json(json, false)
    }

    pub fn merge_json(&mut self, json: &str) -> Result<(), String> {
        self.apply_json(json, true)
    }

    fn apply_json(&mut self, json: &str, merge: bool) -> Result<(), String> {
        let doc = json_parse_doc(json, "cross")?;
        let ctx = format!("cross `{}`", self.name);
        let name = json_req_str(&doc, "name", &ctx)?;
        let a_labels = json_labels(json_req(&doc, "a_labels", &ctx)?, &ctx)?;
        let b_labels = json_labels(json_req(&doc, "b_labels", &ctx)?, &ctx)?;
        let mut ignore = Vec::new();
        for entry in json_req_arr(&doc, "ignore", &ctx)? {
            let pair = json_labels(entry, &ctx)?;
            if pair.len() != 2 {
                return Err(format!(
                    "coverage json {ctx}: ignore entries must be [a, b] pairs"
                ));
            }
            ignore.push((pair[0].clone(), pair[1].clone()));
        }
        if name != self.name
            || a_labels != self.a_labels
            || b_labels != self.b_labels
            || ignore != self.ignore
        {
            return Err(format!(
                "coverage merge: cross {} shape mismatch",
                self.name
            ));
        }
        let mut hits: Vec<((String, String), u64)> = Vec::new();
        let mut seen = HashSet::new();
        for entry in json_req_arr(&doc, "hits", &ctx)? {
            let a = json_req_str(entry, "a", &ctx)?;
            let b = json_req_str(entry, "b", &ctx)?;
            let h = json_req_u64(entry, "hits", &ctx)?;
            if !self.a_labels.contains(&a) || !self.b_labels.contains(&b) {
                return Err(format!(
                    "coverage json {ctx}: hit combination {a}x{b} is not a cross bin"
                ));
            }
            if self.is_ignored(&a, &b) {
                return Err(format!(
                    "coverage json {ctx}: hit combination {a}x{b} is an ignored bin"
                ));
            }
            if !seen.insert((a.clone(), b.clone())) {
                return Err(format!(
                    "coverage json {ctx}: duplicate hit combination {a}x{b}"
                ));
            }
            hits.push(((a, b), h));
        }
        let samples = json_req_u64(&doc, "samples", &ctx)?;
        if !merge {
            self.hits.clear();
        }
        for (k, h) in hits {
            let slot = self.hits.entry(k).or_insert(0);
            apply_count(slot, h, merge);
        }
        apply_count(&mut self.samples, samples, merge);
        Ok(())
    }
}

impl<A, B> SerializableCoverage for Cross<A, B> {
    fn to_json(&self) -> String {
        Cross::to_json(self)
    }
    fn load_json(&mut self, json: &str) -> Result<(), String> {
        Cross::load_json(self, json)
    }
    fn merge_json(&mut self, json: &str) -> Result<(), String> {
        Cross::merge_json(self, json)
    }
    fn report_line(&self) -> String {
        Cross::report_line(self)
    }
}

// ----- transition bins -----

struct TransBin {
    label: String,
    from: Option<String>, // None = `*` (any)
    to: Option<String>,
    hits: u64,
}

impl TransBin {
    fn matches(&self, from: &str, to: &str) -> bool {
        self.from.as_deref().map_or(true, |f| f == from)
            && self.to.as_deref().map_or(true, |t| t == to)
    }
}

/// Transition bins over bin labels: `prev -> curr` pairs, as in
/// SystemVerilog `bins t = (a => b)`. Endpoints may be `*` (any
/// label), so `( * => idle )` and `( req => * )` are ordinary
/// bins; a transition matching several bins hits all of them.
/// Illegal transitions are checked before ignore transitions
/// (aligned with `Coverpoint`): a pair matching both is a named
/// illegal failure, never silently dropped. Ignore transitions
/// drop the pair without hitting regular bins.
///
/// Sampling is stateful: [`Transitions::sample_label`] remembers
/// the previous label; the first label only sets it. Call
/// [`Transitions::reset`] at test/reset boundaries so no spurious
/// transition is fabricated across them.
pub struct Transitions {
    name: String,
    labels: Vec<String>,
    bins: Vec<TransBin>,
    illegal: Vec<TransBin>,
    ignore: Vec<(Option<String>, Option<String>)>,
    prev: Option<String>,
    samples: u64,
    ignored: u64,
}

impl Transitions {
    pub fn new(name: &str, labels: &[&str]) -> Self {
        let mut seen = HashSet::new();
        for l in labels {
            assert!(
                seen.insert(*l),
                "coverage overlap refused by name: transitions `{name}` duplicate label `{l}`"
            );
            assert!(
                *l != "*",
                "transitions `{name}`: `*` is the wildcard, not a label"
            );
        }
        Transitions {
            name: name.to_string(),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            bins: Vec::new(),
            illegal: Vec::new(),
            ignore: Vec::new(),
            prev: None,
            samples: 0,
            ignored: 0,
        }
    }

    /// Transitions over a coverpoint's bin labels.
    pub fn for_coverpoint<T>(name: &str, cp: &Coverpoint<T>) -> Self {
        Transitions::new(name, &cp.bin_labels())
    }

    fn endpoint(&self, e: &str) -> Option<String> {
        if e == "*" {
            None
        } else {
            assert!(
                self.labels.iter().any(|l| l == e),
                "transitions `{}`: unknown label `{e}` (labels: {:?})",
                self.name,
                self.labels
            );
            Some(e.to_string())
        }
    }

    /// A transition bin labeled `from->to` (`*` = any endpoint).
    pub fn transition(self, from: &str, to: &str) -> Self {
        let label = format!("{from}->{to}");
        self.transition_named(&label, from, to)
    }

    pub fn transition_named(mut self, label: &str, from: &str, to: &str) -> Self {
        assert!(
            !self.bins.iter().any(|b| b.label == label),
            "coverage overlap refused by name: transitions `{}` duplicate bin label `{label}`",
            self.name
        );
        let bin = TransBin {
            label: label.to_string(),
            from: self.endpoint(from),
            to: self.endpoint(to),
            hits: 0,
        };
        self.bins.push(bin);
        self
    }

    /// An illegal transition, labeled `illegal:from->to`.
    pub fn illegal(self, from: &str, to: &str) -> Self {
        let label = format!("illegal:{from}->{to}");
        self.illegal_named(&label, from, to)
    }

    pub fn illegal_named(mut self, label: &str, from: &str, to: &str) -> Self {
        assert!(
            !self.illegal.iter().any(|b| b.label == label),
            "coverage overlap refused by name: transitions `{}` duplicate illegal label `{label}`",
            self.name
        );
        let bin = TransBin {
            label: label.to_string(),
            from: self.endpoint(from),
            to: self.endpoint(to),
            hits: 0,
        };
        self.illegal.push(bin);
        self
    }

    /// Drop this transition without hitting regular bins
    /// (illegal transitions still take precedence).
    pub fn ignore(mut self, from: &str, to: &str) -> Self {
        let pair = (self.endpoint(from), self.endpoint(to));
        self.ignore.push(pair);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn labels(&self) -> Vec<&str> {
        self.labels.iter().map(|s| s.as_str()).collect()
    }

    pub fn prev(&self) -> Option<&str> {
        self.prev.as_deref()
    }

    /// Forget the previous label (test/reset boundary).
    pub fn reset(&mut self) {
        self.prev = None;
    }

    fn check_label(&self, label: &str) -> Result<(), String> {
        if self.labels.iter().any(|l| l == label) {
            Ok(())
        } else {
            Err(format!(
                "transitions `{}`: unknown label `{label}` (labels: {:?})",
                self.name, self.labels
            ))
        }
    }

    /// Evaluate one `from -> to` pair without touching the
    /// remembered previous label. Returns the labels of all bins
    /// hit, `Ok(None)` for an ignored pair, and `Err(label)` for
    /// an illegal transition.
    pub fn sample_pair(&mut self, from: &str, to: &str) -> Result<Option<Vec<String>>, String> {
        self.check_label(from)?;
        self.check_label(to)?;
        self.samples += 1;
        let mut illegal_label = None;
        for b in &mut self.illegal {
            if b.matches(from, to) {
                b.hits += 1;
                if illegal_label.is_none() {
                    illegal_label = Some(b.label.clone());
                }
            }
        }
        if let Some(label) = illegal_label {
            return Err(label);
        }
        if self.ignore.iter().any(|(f, t)| {
            f.as_deref().map_or(true, |f| f == from) && t.as_deref().map_or(true, |t| t == to)
        }) {
            self.ignored += 1;
            return Ok(None);
        }
        let mut hit = Vec::new();
        for b in &mut self.bins {
            if b.matches(from, to) {
                b.hits += 1;
                hit.push(b.label.clone());
            }
        }
        Ok(Some(hit))
    }

    /// Sample the next label in a sequence. The first label after
    /// construction/`reset` only sets the previous label and
    /// returns `Ok(None)`. The previous label advances even on an
    /// illegal/ignored transition (the state did move).
    pub fn sample_label(&mut self, label: &str) -> Result<Option<Vec<String>>, String> {
        self.check_label(label)?;
        let prev = self.prev.replace(label.to_string());
        match prev {
            None => Ok(None),
            Some(from) => self.sample_pair(&from, label),
        }
    }

    /// Sample a value through a coverpoint's classification. An
    /// unbinned value breaks the chain (previous label cleared)
    /// rather than fabricating adjacency across the gap.
    pub fn sample<T>(&mut self, cp: &Coverpoint<T>, v: &T) -> Result<Option<Vec<String>>, String> {
        match cp.classify(v) {
            Some(label) => self.sample_label(&label),
            None => {
                self.prev = None;
                Ok(None)
            }
        }
    }

    pub fn bin_hits(&self, label: &str) -> u64 {
        self.bins
            .iter()
            .find(|b| b.label == label)
            .map(|b| b.hits)
            .unwrap_or(0)
    }

    pub fn illegal_hits(&self, label: &str) -> u64 {
        self.illegal
            .iter()
            .find(|b| b.label == label)
            .map(|b| b.hits)
            .unwrap_or(0)
    }

    pub fn hit_bins(&self) -> usize {
        self.bins.iter().filter(|b| b.hits > 0).count()
    }

    pub fn total_bins(&self) -> usize {
        self.bins.len()
    }

    pub fn percent(&self) -> f64 {
        if self.bins.is_empty() {
            100.0
        } else {
            100.0 * self.hit_bins() as f64 / self.bins.len() as f64
        }
    }

    pub fn unhit_labels(&self) -> Vec<String> {
        self.bins
            .iter()
            .filter(|b| b.hits == 0)
            .map(|b| b.label.clone())
            .collect()
    }

    pub fn samples(&self) -> u64 {
        self.samples
    }

    pub fn ignored(&self) -> u64 {
        self.ignored
    }

    fn shape_matches(&self, other: &Transitions) -> bool {
        let bins = |t: &Transitions| {
            t.bins
                .iter()
                .map(|b| (b.label.clone(), b.from.clone(), b.to.clone()))
                .collect::<Vec<_>>()
        };
        let illegal = |t: &Transitions| {
            t.illegal
                .iter()
                .map(|b| (b.label.clone(), b.from.clone(), b.to.clone()))
                .collect::<Vec<_>>()
        };
        self.name == other.name
            && self.labels == other.labels
            && bins(self) == bins(other)
            && illegal(self) == illegal(other)
            && self.ignore == other.ignore
    }

    /// Merge counts from another run of the same transitions
    /// (shape-checked). The remembered previous label is not
    /// merged.
    pub fn merge(&mut self, other: &Transitions) -> Result<(), String> {
        if !self.shape_matches(other) {
            return Err(format!(
                "coverage merge: transitions {} shape mismatch",
                self.name
            ));
        }
        for (a, b) in self.bins.iter_mut().zip(other.bins.iter()) {
            a.hits += b.hits;
        }
        for (a, b) in self.illegal.iter_mut().zip(other.illegal.iter()) {
            a.hits += b.hits;
        }
        self.samples += other.samples;
        self.ignored += other.ignored;
        Ok(())
    }

    pub fn report_line(&self) -> String {
        let unhit = self.unhit_labels();
        format!(
            "coverage {}: {}/{} transition bins ({:.1}%), {} samples{}",
            self.name,
            self.hit_bins(),
            self.total_bins(),
            self.percent(),
            self.samples,
            if unhit.is_empty() {
                String::new()
            } else {
                format!(", unhit: {}", unhit.join(", "))
            }
        )
    }

    fn trans_bins_json(bins: &[TransBin]) -> String {
        let parts: Vec<String> = bins
            .iter()
            .map(|b| {
                format!(
                    "{{\"label\":{},\"from\":{},\"to\":{},\"hits\":{}}}",
                    json_escape(&b.label),
                    json_opt(&b.from),
                    json_opt(&b.to),
                    b.hits
                )
            })
            .collect();
        format!("[{}]", parts.join(","))
    }

    /// Serialize counts and the previous label (so a run can
    /// resume mid-sequence after `load_json`).
    pub fn to_json(&self) -> String {
        let ignore: Vec<String> = self
            .ignore
            .iter()
            .map(|(f, t)| format!("[{},{}]", json_opt(f), json_opt(t)))
            .collect();
        format!(
            "{{\"kind\":\"transitions\",\"version\":1,\"name\":{},\"labels\":{},\"bins\":{},\"illegal\":{},\"ignore\":[{}],\"prev\":{},\"samples\":{},\"ignored\":{}}}",
            json_escape(&self.name),
            json_str_array(&self.labels),
            Self::trans_bins_json(&self.bins),
            Self::trans_bins_json(&self.illegal),
            ignore.join(","),
            json_opt(&self.prev),
            self.samples,
            self.ignored
        )
    }

    /// Replace counts (and the previous label) from a serialized
    /// document of the same shape.
    pub fn load_json(&mut self, json: &str) -> Result<(), String> {
        self.apply_json(json, false)
    }

    /// Add counts from a serialized run of the same shape. The
    /// previous label is not merged.
    pub fn merge_json(&mut self, json: &str) -> Result<(), String> {
        self.apply_json(json, true)
    }

    fn apply_json(&mut self, json: &str, merge: bool) -> Result<(), String> {
        let doc = json_parse_doc(json, "transitions")?;
        let ctx = format!("transitions `{}`", self.name);
        let name = json_req_str(&doc, "name", &ctx)?;
        let labels = json_labels(json_req(&doc, "labels", &ctx)?, &ctx)?;
        let read_bins = |key: &str, mine: &[TransBin]| -> Result<Vec<u64>, String> {
            let arr = json_req_arr(&doc, key, &ctx)?;
            let mut shape = Vec::new();
            let mut hits = Vec::new();
            for entry in arr {
                shape.push((
                    json_req_str(entry, "label", &ctx)?,
                    json_opt_label(json_req(entry, "from", &ctx)?, &ctx)?,
                    json_opt_label(json_req(entry, "to", &ctx)?, &ctx)?,
                ));
                hits.push(json_req_u64(entry, "hits", &ctx)?);
            }
            let mine_shape: Vec<_> = mine
                .iter()
                .map(|b| (b.label.clone(), b.from.clone(), b.to.clone()))
                .collect();
            if shape != mine_shape {
                return Err(format!("coverage merge {}: {key} shape differs", self.name));
            }
            Ok(hits)
        };
        let bin_hits = read_bins("bins", &self.bins)?;
        let illegal_hits = read_bins("illegal", &self.illegal)?;
        let mut ignore = Vec::new();
        for entry in json_req_arr(&doc, "ignore", &ctx)? {
            match entry {
                Json::Arr(pair) if pair.len() == 2 => ignore.push((
                    json_opt_label(&pair[0], &ctx)?,
                    json_opt_label(&pair[1], &ctx)?,
                )),
                _ => {
                    return Err(format!(
                        "coverage json {ctx}: ignore entries must be [from, to] pairs"
                    ))
                }
            }
        }
        if name != self.name || labels != self.labels || ignore != self.ignore {
            return Err(format!(
                "coverage merge: transitions {} shape mismatch",
                self.name
            ));
        }
        let prev = json_opt_label(json_req(&doc, "prev", &ctx)?, &ctx)?;
        if let Some(p) = &prev {
            self.check_label(p)
                .map_err(|e| format!("coverage json {ctx}: {e}"))?;
        }
        let samples = json_req_u64(&doc, "samples", &ctx)?;
        let ignored = json_req_u64(&doc, "ignored", &ctx)?;
        for (b, h) in self.bins.iter_mut().zip(bin_hits) {
            apply_count(&mut b.hits, h, merge);
        }
        for (b, h) in self.illegal.iter_mut().zip(illegal_hits) {
            apply_count(&mut b.hits, h, merge);
        }
        if !merge {
            self.prev = prev;
        }
        apply_count(&mut self.samples, samples, merge);
        apply_count(&mut self.ignored, ignored, merge);
        Ok(())
    }
}

impl SerializableCoverage for Transitions {
    fn to_json(&self) -> String {
        Transitions::to_json(self)
    }
    fn load_json(&mut self, json: &str) -> Result<(), String> {
        Transitions::load_json(self, json)
    }
    fn merge_json(&mut self, json: &str) -> Result<(), String> {
        Transitions::merge_json(self, json)
    }
    fn report_line(&self) -> String {
        Transitions::report_line(self)
    }
}

// ----- N-way cross -----

/// Bin-index tuples/vecs accepted by [`NCross::sample`]:
/// `&[usize]`, `Vec<usize>`, `[usize; N]`, and tuples of 2–4
/// indices.
pub trait IntoIndices {
    fn into_indices(self) -> Vec<usize>;
}

impl IntoIndices for &[usize] {
    fn into_indices(self) -> Vec<usize> {
        self.to_vec()
    }
}

impl IntoIndices for Vec<usize> {
    fn into_indices(self) -> Vec<usize> {
        self
    }
}

impl<const N: usize> IntoIndices for [usize; N] {
    fn into_indices(self) -> Vec<usize> {
        self.to_vec()
    }
}

impl IntoIndices for (usize, usize) {
    fn into_indices(self) -> Vec<usize> {
        vec![self.0, self.1]
    }
}

impl IntoIndices for (usize, usize, usize) {
    fn into_indices(self) -> Vec<usize> {
        vec![self.0, self.1, self.2]
    }
}

impl IntoIndices for (usize, usize, usize, usize) {
    fn into_indices(self) -> Vec<usize> {
        vec![self.0, self.1, self.2, self.3]
    }
}

struct IllegalCombo {
    label: String,
    pattern: Vec<Option<String>>, // None = `*` (any)
    hits: u64,
}

fn pattern_matches(pattern: &[Option<String>], combo: &[String]) -> bool {
    pattern
        .iter()
        .zip(combo.iter())
        .all(|(p, c)| p.as_deref().map_or(true, |p| p == c))
}

/// Cross of N coverpoints/axes: cartesian bins over the axes'
/// labels, minus ignore/illegal combinations. Patterns are label
/// lists with `*` as a wildcard per axis, e.g.
/// `ignore(&["add", "full", "*"])`. Illegal combinations are
/// checked before ignore combinations (aligned with
/// `Coverpoint`) and are excluded from the coverage denominator,
/// as are ignored combinations. Declare all axes before
/// ignore/illegal patterns (arity is checked at registration).
pub struct NCross {
    name: String,
    axes: Vec<(String, Vec<String>)>,
    ignore: Vec<Vec<Option<String>>>,
    illegal: Vec<IllegalCombo>,
    hits: HashMap<Vec<String>, u64>,
    samples: u64,
    ignored: u64,
}

impl NCross {
    pub fn new(name: &str) -> Self {
        NCross {
            name: name.to_string(),
            axes: Vec::new(),
            ignore: Vec::new(),
            illegal: Vec::new(),
            hits: HashMap::new(),
            samples: 0,
            ignored: 0,
        }
    }

    pub fn axis(mut self, name: &str, labels: &[&str]) -> Self {
        assert!(
            !self.axes.iter().any(|(n, _)| n == name),
            "coverage overlap refused by name: ncross `{}` duplicate axis `{name}`",
            self.name
        );
        let mut seen = HashSet::new();
        for l in labels {
            assert!(
                seen.insert(*l),
                "coverage overlap refused by name: ncross `{}` axis `{name}` duplicate label `{l}`",
                self.name
            );
            assert!(
                *l != "*",
                "ncross `{}` axis `{name}`: `*` is the wildcard, not a label",
                self.name
            );
        }
        self.axes.push((
            name.to_string(),
            labels.iter().map(|s| s.to_string()).collect(),
        ));
        self
    }

    /// An axis over a coverpoint's bin labels.
    pub fn axis_from<T>(self, name: &str, cp: &Coverpoint<T>) -> Self {
        self.axis(name, &cp.bin_labels())
    }

    fn pattern(&self, labels: &[&str]) -> Vec<Option<String>> {
        assert!(
            labels.len() == self.axes.len(),
            "ncross `{}`: pattern {labels:?} has {} entries, expected {} (declare all axes first)",
            self.name,
            labels.len(),
            self.axes.len()
        );
        labels
            .iter()
            .zip(self.axes.iter())
            .map(|(l, (axis, axis_labels))| {
                if *l == "*" {
                    None
                } else {
                    assert!(
                        axis_labels.iter().any(|x| x == l),
                        "ncross `{}`: unknown label `{l}` for axis `{axis}` (labels: {axis_labels:?})",
                        self.name
                    );
                    Some(l.to_string())
                }
            })
            .collect()
    }

    /// Drop combinations matching this pattern (`*` = any).
    pub fn ignore(mut self, labels: &[&str]) -> Self {
        let pattern = self.pattern(labels);
        self.ignore.push(pattern);
        self
    }

    /// An illegal combination, labeled `illegal:a x b x ...`.
    pub fn illegal(self, labels: &[&str]) -> Self {
        let label = format!("illegal:{}", labels.join(" x "));
        self.illegal_named(&label, labels)
    }

    pub fn illegal_named(mut self, label: &str, labels: &[&str]) -> Self {
        assert!(
            !self.illegal.iter().any(|b| b.label == label),
            "coverage overlap refused by name: ncross `{}` duplicate illegal label `{label}`",
            self.name
        );
        let pattern = self.pattern(labels);
        self.illegal.push(IllegalCombo {
            label: label.to_string(),
            pattern,
            hits: 0,
        });
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn axis_names(&self) -> Vec<&str> {
        self.axes.iter().map(|(n, _)| n.as_str()).collect()
    }

    pub fn axis_labels(&self, axis: &str) -> Vec<&str> {
        self.axes
            .iter()
            .find(|(n, _)| n == axis)
            .map(|(_, labels)| labels.iter().map(|s| s.as_str()).collect())
            .unwrap_or_default()
    }

    fn evaluate(&mut self, combo: Vec<String>) -> Result<Option<Vec<String>>, String> {
        self.samples += 1;
        let mut illegal_label = None;
        for b in &mut self.illegal {
            if pattern_matches(&b.pattern, &combo) {
                b.hits += 1;
                if illegal_label.is_none() {
                    illegal_label = Some(b.label.clone());
                }
            }
        }
        if let Some(label) = illegal_label {
            return Err(label);
        }
        if self.ignore.iter().any(|p| pattern_matches(p, &combo)) {
            self.ignored += 1;
            return Ok(None);
        }
        *self.hits.entry(combo.clone()).or_insert(0) += 1;
        Ok(Some(combo))
    }

    /// Sample one combination by bin labels. Returns the
    /// combination hit, `Ok(None)` if ignored, and `Err` naming
    /// the illegal combination / arity / unknown label.
    pub fn sample_labels(&mut self, labels: &[&str]) -> Result<Option<Vec<String>>, String> {
        if labels.len() != self.axes.len() {
            return Err(format!(
                "ncross `{}`: sample has {} entries, expected {} axes {:?}",
                self.name,
                labels.len(),
                self.axes.len(),
                self.axis_names()
            ));
        }
        let mut combo = Vec::with_capacity(labels.len());
        for (l, (axis, axis_labels)) in labels.iter().zip(self.axes.iter()) {
            if !axis_labels.iter().any(|x| x == l) {
                return Err(format!(
                    "ncross `{}`: unknown label `{l}` for axis `{axis}` (labels: {axis_labels:?})",
                    self.name
                ));
            }
            combo.push(l.to_string());
        }
        self.evaluate(combo)
    }

    /// Sample one combination by bin indices: a slice, vec,
    /// array, or tuple of 2–4 indices (see [`IntoIndices`]).
    pub fn sample<I: IntoIndices>(&mut self, indices: I) -> Result<Option<Vec<String>>, String> {
        let indices = indices.into_indices();
        if indices.len() != self.axes.len() {
            return Err(format!(
                "ncross `{}`: sample has {} indices, expected {} axes {:?}",
                self.name,
                indices.len(),
                self.axes.len(),
                self.axis_names()
            ));
        }
        let mut combo = Vec::with_capacity(indices.len());
        for (i, (axis, axis_labels)) in indices.iter().zip(self.axes.iter()) {
            match axis_labels.get(*i) {
                Some(l) => combo.push(l.clone()),
                None => {
                    return Err(format!(
                        "ncross `{}`: bin index {i} out of range for axis `{axis}` ({} bins)",
                        self.name,
                        axis_labels.len()
                    ))
                }
            }
        }
        self.evaluate(combo)
    }

    /// All combinations excluded from the denominator (ignore and
    /// illegal patterns expanded over wildcards).
    fn excluded(&self) -> HashSet<Vec<String>> {
        let mut out = HashSet::new();
        let patterns = self
            .ignore
            .iter()
            .chain(self.illegal.iter().map(|b| &b.pattern));
        for pattern in patterns {
            let mut combos: Vec<Vec<String>> = vec![Vec::new()];
            for (p, (_, axis_labels)) in pattern.iter().zip(self.axes.iter()) {
                let choices: Vec<&String> = match p {
                    Some(l) => vec![l],
                    None => axis_labels.iter().collect(),
                };
                let mut next = Vec::new();
                for combo in &combos {
                    for c in &choices {
                        let mut combo = combo.clone();
                        combo.push((*c).clone());
                        next.push(combo);
                    }
                }
                combos = next;
            }
            out.extend(combos);
        }
        out
    }

    pub fn total_bins(&self) -> usize {
        if self.axes.is_empty() {
            return 0;
        }
        let product: usize = self.axes.iter().map(|(_, labels)| labels.len()).product();
        product - self.excluded().len()
    }

    pub fn hit_bins(&self) -> usize {
        self.hits.len()
    }

    pub fn percent(&self) -> f64 {
        let total = self.total_bins();
        if total == 0 {
            100.0
        } else {
            100.0 * self.hit_bins() as f64 / total as f64
        }
    }

    /// Unhit combinations, in axis-label order. Enumerates the
    /// cartesian product, as the report must name every hole.
    pub fn unhit(&self) -> Vec<Vec<String>> {
        let excluded = self.excluded();
        let mut combos: Vec<Vec<String>> = vec![Vec::new()];
        for (_, axis_labels) in &self.axes {
            let mut next = Vec::new();
            for combo in &combos {
                for l in axis_labels {
                    let mut combo = combo.clone();
                    combo.push(l.clone());
                    next.push(combo);
                }
            }
            combos = next;
        }
        combos
            .into_iter()
            .filter(|c| !excluded.contains(c) && !self.hits.contains_key(c))
            .collect()
    }

    pub fn unhit_labels(&self) -> Vec<String> {
        self.unhit().iter().map(|c| c.join(" x ")).collect()
    }

    pub fn hits_for_labels(&self, labels: &[&str]) -> u64 {
        let combo: Vec<String> = labels.iter().map(|s| s.to_string()).collect();
        self.hits.get(&combo).copied().unwrap_or(0)
    }

    pub fn hits_for_indices(&self, indices: &[usize]) -> u64 {
        if indices.len() != self.axes.len() {
            return 0;
        }
        let mut combo = Vec::with_capacity(indices.len());
        for (i, (_, axis_labels)) in indices.iter().zip(self.axes.iter()) {
            match axis_labels.get(*i) {
                Some(l) => combo.push(l.clone()),
                None => return 0,
            }
        }
        self.hits.get(&combo).copied().unwrap_or(0)
    }

    pub fn illegal_hits(&self, label: &str) -> u64 {
        self.illegal
            .iter()
            .find(|b| b.label == label)
            .map(|b| b.hits)
            .unwrap_or(0)
    }

    pub fn samples(&self) -> u64 {
        self.samples
    }

    pub fn ignored(&self) -> u64 {
        self.ignored
    }

    fn shape_matches(&self, other: &NCross) -> bool {
        let illegal = |x: &NCross| {
            x.illegal
                .iter()
                .map(|b| (b.label.clone(), b.pattern.clone()))
                .collect::<Vec<_>>()
        };
        self.name == other.name
            && self.axes == other.axes
            && self.ignore == other.ignore
            && illegal(self) == illegal(other)
    }

    /// Merge counts from another run of the same cross
    /// (shape-checked).
    pub fn merge(&mut self, other: &NCross) -> Result<(), String> {
        if !self.shape_matches(other) {
            return Err(format!(
                "coverage merge: ncross {} shape mismatch",
                self.name
            ));
        }
        for (k, v) in &other.hits {
            *self.hits.entry(k.clone()).or_insert(0) += *v;
        }
        for (a, b) in self.illegal.iter_mut().zip(other.illegal.iter()) {
            a.hits += b.hits;
        }
        self.samples += other.samples;
        self.ignored += other.ignored;
        Ok(())
    }

    pub fn report_line(&self) -> String {
        let unhit = self.unhit_labels();
        format!(
            "coverage {}: {}/{} {}-way cross bins ({:.1}%), {} samples{}",
            self.name,
            self.hit_bins(),
            self.total_bins(),
            self.axes.len(),
            self.percent(),
            self.samples,
            if unhit.is_empty() {
                String::new()
            } else {
                format!(", unhit: {}", unhit.join(", "))
            }
        )
    }

    fn pattern_json(pattern: &[Option<String>]) -> String {
        let parts: Vec<String> = pattern.iter().map(json_opt).collect();
        format!("[{}]", parts.join(","))
    }

    /// Serialize counts as a JSON document (hits sorted, so the
    /// output is deterministic).
    pub fn to_json(&self) -> String {
        let axes: Vec<String> = self
            .axes
            .iter()
            .map(|(n, labels)| format!("[{},{}]", json_escape(n), json_str_array(labels)))
            .collect();
        let ignore: Vec<String> = self.ignore.iter().map(|p| Self::pattern_json(p)).collect();
        let illegal: Vec<String> = self
            .illegal
            .iter()
            .map(|b| {
                format!(
                    "{{\"label\":{},\"pattern\":{},\"hits\":{}}}",
                    json_escape(&b.label),
                    Self::pattern_json(&b.pattern),
                    b.hits
                )
            })
            .collect();
        let mut hits: Vec<(&Vec<String>, &u64)> = self.hits.iter().collect();
        hits.sort();
        let hits: Vec<String> = hits
            .iter()
            .map(|(combo, h)| format!("{{\"combo\":{},\"hits\":{}}}", json_str_array(combo), h))
            .collect();
        format!(
            "{{\"kind\":\"ncross\",\"version\":1,\"name\":{},\"axes\":[{}],\"ignore\":[{}],\"illegal\":[{}],\"hits\":[{}],\"samples\":{},\"ignored\":{}}}",
            json_escape(&self.name),
            axes.join(","),
            ignore.join(","),
            illegal.join(","),
            hits.join(","),
            self.samples,
            self.ignored
        )
    }

    pub fn load_json(&mut self, json: &str) -> Result<(), String> {
        self.apply_json(json, false)
    }

    pub fn merge_json(&mut self, json: &str) -> Result<(), String> {
        self.apply_json(json, true)
    }

    fn apply_json(&mut self, json: &str, merge: bool) -> Result<(), String> {
        let doc = json_parse_doc(json, "ncross")?;
        let ctx = format!("ncross `{}`", self.name);
        let name = json_req_str(&doc, "name", &ctx)?;
        let mut axes = Vec::new();
        for entry in json_req_arr(&doc, "axes", &ctx)? {
            match entry {
                Json::Arr(pair) if pair.len() == 2 => {
                    let axis_name = match &pair[0] {
                        Json::Str(s) => s.clone(),
                        _ => {
                            return Err(format!(
                                "coverage json {ctx}: axis entries must be [name, labels]"
                            ))
                        }
                    };
                    axes.push((axis_name, json_labels(&pair[1], &ctx)?));
                }
                _ => {
                    return Err(format!(
                        "coverage json {ctx}: axis entries must be [name, labels]"
                    ))
                }
            }
        }
        let read_pattern = |v: &Json| -> Result<Vec<Option<String>>, String> {
            match v {
                Json::Arr(items) => items.iter().map(|i| json_opt_label(i, &ctx)).collect(),
                _ => Err(format!(
                    "coverage json {ctx}: patterns must be arrays of labels/null"
                )),
            }
        };
        let mut ignore = Vec::new();
        for entry in json_req_arr(&doc, "ignore", &ctx)? {
            ignore.push(read_pattern(entry)?);
        }
        let mut illegal_shape = Vec::new();
        let mut illegal_hits = Vec::new();
        for entry in json_req_arr(&doc, "illegal", &ctx)? {
            illegal_shape.push((
                json_req_str(entry, "label", &ctx)?,
                read_pattern(json_req(entry, "pattern", &ctx)?)?,
            ));
            illegal_hits.push(json_req_u64(entry, "hits", &ctx)?);
        }
        let mine_illegal: Vec<_> = self
            .illegal
            .iter()
            .map(|b| (b.label.clone(), b.pattern.clone()))
            .collect();
        if name != self.name
            || axes != self.axes
            || ignore != self.ignore
            || illegal_shape != mine_illegal
        {
            return Err(format!(
                "coverage merge: ncross {} shape mismatch",
                self.name
            ));
        }
        let excluded = self.excluded();
        let mut hits: Vec<(Vec<String>, u64)> = Vec::new();
        let mut seen = HashSet::new();
        for entry in json_req_arr(&doc, "hits", &ctx)? {
            let combo = json_labels(json_req(entry, "combo", &ctx)?, &ctx)?;
            let h = json_req_u64(entry, "hits", &ctx)?;
            let valid = combo.len() == self.axes.len()
                && combo
                    .iter()
                    .zip(self.axes.iter())
                    .all(|(l, (_, labels))| labels.contains(l));
            if !valid {
                return Err(format!(
                    "coverage json {ctx}: hit combination {} is not a cross bin",
                    combo.join(" x ")
                ));
            }
            if excluded.contains(&combo) {
                return Err(format!(
                    "coverage json {ctx}: hit combination {} is an ignore/illegal bin",
                    combo.join(" x ")
                ));
            }
            if !seen.insert(combo.clone()) {
                return Err(format!(
                    "coverage json {ctx}: duplicate hit combination {}",
                    combo.join(" x ")
                ));
            }
            hits.push((combo, h));
        }
        let samples = json_req_u64(&doc, "samples", &ctx)?;
        let ignored = json_req_u64(&doc, "ignored", &ctx)?;
        if !merge {
            self.hits.clear();
        }
        for (k, h) in hits {
            let slot = self.hits.entry(k).or_insert(0);
            apply_count(slot, h, merge);
        }
        for (b, h) in self.illegal.iter_mut().zip(illegal_hits) {
            apply_count(&mut b.hits, h, merge);
        }
        apply_count(&mut self.samples, samples, merge);
        apply_count(&mut self.ignored, ignored, merge);
        Ok(())
    }
}

impl SerializableCoverage for NCross {
    fn to_json(&self) -> String {
        NCross::to_json(self)
    }
    fn load_json(&mut self, json: &str) -> Result<(), String> {
        NCross::load_json(self, json)
    }
    fn merge_json(&mut self, json: &str) -> Result<(), String> {
        NCross::merge_json(self, json)
    }
    fn report_line(&self) -> String {
        NCross::report_line(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bins_ignore_illegal_and_cross() {
        let mut op = Coverpoint::new("op")
            .bins_for_values(&[0u64, 1, 2])
            .ignore(|v| *v == 99)
            .illegal("reserved", |v| *v == 3);
        let mut occ = Coverpoint::new("occ")
            .bin("empty", |v: &u64| *v == 0)
            .bin("some", |v: &u64| *v >= 1 && *v < 4)
            .bin("full", |v: &u64| *v >= 4);
        let mut cross = Cross::new("op_x_occ", &op, &occ).ignore("0", "full");

        assert_eq!(op.sample(&0).unwrap(), Some("0".to_string()));
        assert_eq!(op.sample(&99).unwrap(), None);
        assert_eq!(op.sample(&3).unwrap_err(), "reserved");
        occ.sample(&0).unwrap();
        cross.sample(&op, &0, &occ, &0);
        cross.sample(&op, &0, &occ, &4); // ignored combination

        assert_eq!(op.hit_bins(), 1);
        assert_eq!(op.total_bins(), 3);
        assert_eq!(cross.hit_bins(), 1);
        assert_eq!(cross.total_bins(), 8);
        assert!(op.report_line().contains("unhit: 1, 2"));
    }
    #[test]
    fn illegal_takes_precedence_over_ignore() {
        // Negative control: value in both ignore and illegal must
        // be a named illegal failure, never silently dropped.
        let mut cp = Coverpoint::new("op")
            .bins_for_values(&[0u64, 1])
            .ignore(|v| *v == 3)
            .illegal("reserved", |v| *v == 3);
        assert_eq!(cp.sample(&3).unwrap_err(), "reserved");
        assert_eq!(cp.ignored, 0);
    }

    #[test]
    fn overlapping_bins_refused_by_name() {
        // Negative control: overlapping predicate bins refuse by
        // name at sample time, never first-match attribution.
        let mut cp = Coverpoint::new("occ")
            .bin("lo", |v: &u64| *v <= 4)
            .bin("hi", |v: &u64| *v >= 4);
        let err = cp.sample(&4).unwrap_err();
        assert!(err.contains("overlap refused by name"), "{err}");
        assert!(err.contains("`lo`") && err.contains("`hi`"), "{err}");
        assert_eq!(cp.hit_bins(), 0);
        // Non-overlapping samples still attribute normally.
        assert_eq!(cp.sample(&0).unwrap(), Some("lo".to_string()));
    }

    #[test]
    #[should_panic(expected = "overlap refused by name")]
    fn classify_overlap_refused_by_name() {
        let cp = Coverpoint::new("occ")
            .bin("lo", |v: &u64| *v <= 4)
            .bin("hi", |v: &u64| *v >= 4);
        let _ = cp.classify(&4);
    }

    #[test]
    #[should_panic(expected = "duplicate bin label")]
    fn duplicate_bin_label_refused_at_registration() {
        let _ = Coverpoint::new("occ")
            .bin("lo", |v: &u64| *v == 0)
            .bin("lo", |v: &u64| *v == 1);
    }
}
