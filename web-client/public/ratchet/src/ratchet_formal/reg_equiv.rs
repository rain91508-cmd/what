//! Register-mapped two-design equivalence (SV<->SV miter).
//!
//! C3 (`refine`) proves generated SV against the formal
//! reference encoding of the *same* Ratchet source. This
//! module proves two independent SV designs against each
//! other -- the ported design against its original -- at
//! internal-register granularity, not just IO ports.
//!
//! The correspondence is data: a map pairing register
//! expressions on each side (whole registers, bit slices,
//! constants, or concatenations of those -- split state on
//! one side against merged state on the other, in either
//! direction, many-to-many), each pair keyed by an origin
//! name (the
//! translator annotation key; renaming/flattening on either
//! side does not break the map as long as the expressions
//! are updated), with an optional condition expression
//! under which equality is required (slot payload only
//! while valid, Poison payload only while init -- the C3
//! conditional-correspondence pattern).
//!
//! Proof shape is simultaneous induction, the C3 sliced
//! decomposition generalized: assume every mapped pair
//! equal at the induction start (`$initstate`, prove mode)
//! and every non-asserted pair at every past cycle (the
//! hypothesis; asserted pairs are never assumed in the
//! same cycle, so no slice is trivial), plus aligned
//! reset and equal inputs (shared miter inputs drive both
//! designs through the connection map); assert one pair
//! (a slice) at every following cycle. The BMC base leg
//! carries no pair assumptions: each slice base is
//! established from reset alone.
//! Each register slice therefore sees one next-state cone
//! pair, assuming its input cone already mapped and
//! equivalent. The conjunction of slices covering every
//! pair plus the `io` output slice, each with a BMC base
//! from reset, is the equivalence theorem;
//! `check_slice_coverage` is the coverage gate (every pair
//! asserted in some slice -- an assumed pair asserted
//! nowhere is an unproven hypothesis).
//!
//! Hard cases are map data, not new proof shapes:
//! - split/merged state: concatenation expressions on
//!   either side (replication of constants included);
//!   bits may repeat inside or across pairs (sign
//!   extension, a retiming delay line re-observing the
//!   source register at a different phase) -- census
//!   requires coverage at least once, and the slice
//!   coverage gate requires every pair asserted.
//! - encoding relations: a pair may carry a relation
//!   template over `$a`/`$b` instead of equality, with
//!   independent side widths (one-hot vs binary, Gray vs
//!   binary). The relation is the clause; it must pin the
//!   encoding (an under-constrained relation proves a
//!   weaker theorem, exactly as written).
//! - retiming phase offsets: a pair (and the `io` slice,
//!   via `io_phase`) may lag by a bounded number of clock
//!   cycles; positive phase means side b holds side a's
//!   value from `phase` cycles ago. The clause is guarded
//!   until enough post-reset cycles have elapsed, and the
//!   delayed side is spelled with `$past` inside the
//!   clocked assume/assert block (never a clause wire:
//!   yosys rejects `$past` outside clocked blocks).
//! - memories: unpacked-array declarations written by
//!   statement-start nonblocking assignment are censused
//!   at total packed width (highest index in the high
//!   bits) and observed through a flattened port, so a
//!   memory pairs against banked memories or packed
//!   registers by concatenation. A memory with no
//!   censused write, a multi-dimensional array, or an
//!   array initializer refuses by name. Unreset state
//!   (memories, plain uninit registers) pairs only with
//!   `init_assumed`: initial equality is then an explicit
//!   hypothesis of the theorem, assumed in the BMC base
//!   as well as at `$initstate`, never silent.
//!
//! Soundness rests on map completeness, so both netlists
//! are censused over the whole hierarchy: elaboration
//! from the top module follows instantiations of modules
//! defined in the same SV text, and every register or
//! memory (statement-start nonblocking-assignment target,
//! width from its declaration) is keyed by its instance
//! path (`u_child.u_leaf.count_q`; top-module state is
//! unqualified). Every bit must be covered bit for bit by
//! mapped slices or ledgered as an exclusion with a
//! reason (dead unselected state, debug counters).
//! Unmapped state, uncovered bits, width mismatches, and
//! reason-less exclusions refuse by name -- never silent.
//! Census boundaries: nonblocking targets not at
//! statement start, generate-region instantiations,
//! instance arrays, recursive instantiation, and
//! instantiations of modules not defined in the SV text
//! (blackboxes) are not recognized; a design using them
//! for state must spell it so the census sees it or the
//! map refuses as unmapped/unknown by name (a declared
//! memory with no censused write refuses outright, since
//! its state would otherwise be silent).
//!
//! Boundaries: cycle-level equivalence under aligned
//! edge reset and equal inputs; mid-cycle/async behavior
//! and multi-clock are outside. Phase offsets are whole
//! clock cycles under the shared clock, not clock-domain
//! retiming. Discharge is sby prove (k-induction) + BMC base
//! per slice via `refine::sby_config`, pair-required any
//! two independent engines, mutant FAIL control per
//! design pair.

use crate::refine::Miter;
use crate::sv::sanitize;
use std::collections::{BTreeMap, BTreeSet};

/// One side of the equivalence: an SV module and its
/// clock/reset port spelling.
#[derive(Clone, Debug)]
pub struct RegEquivSide {
    pub module: String,
    pub sv: String,
    pub clock_port: String,
    pub reset_port: String,
    pub reset_active_low: bool,
}

/// One mapped register pair. `a_expr`/`b_expr` are
/// instance-path expressions in each design: a register
/// or memory name, a qualified path
/// `u_child.u_leaf.count_q`, a bit slice of either
/// (`...count_q[hi:lo]` / `...count_q[i]`, of the
/// flattened memory bits for a memory), a sized
/// constant, or a concatenation `{x, y[3:0], 2'b00}` of
/// those (split/merged state). `width` is the a-side
/// width; `b_width` differs only under a relation.
/// `cond` is a miter-scope expression over observation
/// wires (`obs_a_<reg>` for a top register,
/// `obs_a_h_<encoded path>` for a qualified register)
/// and map wires; the clause is required only while it
/// holds.
#[derive(Clone, Debug)]
pub struct RegPair {
    pub origin: String,
    pub a_expr: String,
    pub b_expr: String,
    pub width: u32,
    pub cond: Option<String>,
    /// Encoding relation template over `$a`/`$b`
    /// (combinational, miter scope) replacing equality.
    pub relation: Option<String>,
    /// B-side width when it differs (relation pairs).
    pub b_width: Option<u32>,
    /// Retiming phase in clock cycles: positive means
    /// b holds a's value from `phase` cycles ago,
    /// negative the converse. Bounded to +-8.
    pub phase: i32,
    /// Initial equality is an explicit hypothesis
    /// (unreset memory / uninit state), assumed in the
    /// BMC base too.
    pub init_assumed: bool,
}

impl RegPair {
    pub fn new(origin: &str, a_expr: &str, b_expr: &str, width: u32) -> Self {
        RegPair {
            origin: origin.into(),
            a_expr: a_expr.into(),
            b_expr: b_expr.into(),
            width,
            cond: None,
            relation: None,
            b_width: None,
            phase: 0,
            init_assumed: false,
        }
    }
    pub fn cond(mut self, cond: &str) -> Self {
        self.cond = Some(cond.into());
        self
    }
    /// Encoding relation: `template` over `$a`/`$b`
    /// replaces equality; `b_width` is the b-side width.
    pub fn relation(mut self, b_width: u32, template: &str) -> Self {
        self.b_width = Some(b_width);
        self.relation = Some(template.into());
        self
    }
    /// Retiming phase offset in clock cycles (b lags a
    /// by `phase` when positive).
    pub fn phase(mut self, phase: i32) -> Self {
        self.phase = phase;
        self
    }
    /// Assume initial equality explicitly (unreset
    /// memory / uninit state).
    pub fn init_assumed(mut self) -> Self {
        self.init_assumed = true;
        self
    }
    fn b_width(&self) -> u32 {
        self.b_width.unwrap_or(self.width)
    }
}

/// One mapped output pair, asserted in the `io` slice
/// while not in reset. Expressions are miter-scope: wires
/// declared in `RegEquivMap::wires` and connected to the
/// design outputs through the connection map, observation
/// wires `obs_a_<reg>`/`obs_b_<reg>`, or constants.
/// Hierarchical references are not used anywhere in the
/// emitted miter: the yosys AST frontend implicitly
/// declares them as undef wires (measured 2026-12-28), so
/// registers are observed through observation ports
/// injected into the miter copies of both designs.
#[derive(Clone, Debug)]
pub struct IoPair {
    pub origin: String,
    pub a_expr: String,
    pub b_expr: String,
    pub width: u32,
}

/// The correspondence map. `inputs` are shared miter
/// inputs; `a_conns`/`b_conns` connect design ports to
/// expressions over them (packed arguments, tied valids).
/// Clock/reset connections are generated from the sides.
#[derive(Clone, Debug, Default)]
pub struct RegEquivMap {
    pub inputs: Vec<(String, u32)>,
    /// Miter-scope wires (output connection targets).
    pub wires: Vec<(String, u32)>,
    pub a_conns: Vec<(String, String)>,
    pub b_conns: Vec<(String, String)>,
    pub registers: Vec<RegPair>,
    pub outputs: Vec<IoPair>,
    /// Ledgered unmapped registers: (name, reason).
    pub exclude_a: Vec<(String, String)>,
    pub exclude_b: Vec<(String, String)>,
    /// Retiming phase of the `io` slice in clock cycles
    /// (positive: b outputs lag a outputs). +-8.
    pub io_phase: i32,
}

fn strip_comments(sv: &str) -> String {
    // Length-preserving (comment bytes become spaces,
    // newlines kept) so offsets in the stripped text are
    // offsets in the original -- hierarchy observation
    // injection rewrites by offset. String literals are
    // not comment starts.
    let bytes = sv.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(bytes.len());
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            out[i] = b' ';
            out[i + 1] = b' ';
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            if i + 1 < bytes.len() {
                out[i] = b' ';
                out[i + 1] = b' ';
                i += 2;
            } else {
                i = bytes.len();
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| sv.to_string())
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}


/// One censused memory: unpacked array flattened to
/// total packed width, highest index in the high bits.
#[derive(Clone, Debug)]
struct MemoryInfo {
    lo_idx: u32,
    hi_idx: u32,
}

fn is_path(s: &str) -> bool {
    !s.is_empty() && s.split('.').all(is_ident)
}

fn join_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}.{name}")
    }
}

/// Encode an instance path into one SV identifier segment:
/// `_` doubles, `.` becomes a single `_`, so distinct
/// paths encode distinctly (`a.b_c` -> `a_b__c`,
/// `a_b.c` -> `a__b_c`).
fn encode_path(path: &str) -> String {
    path.split('.')
        .map(|seg| seg.replace('_', "__"))
        .collect::<Vec<_>>()
        .join("_")
}

/// Observation wire in miter scope for one census
/// register. Top-module registers keep the historical
/// `obs_<side>_<reg>` spelling (hand-written conditions
/// name them); qualified registers spell
/// `obs_<side>_h_<encoded path>`. A collision between the
/// two spellings refuses by name at miter emission.
fn obs_wire_name(side: &str, path: &str) -> String {
    if path.contains('.') {
        format!("obs_{side}_h_{}", encode_path(path))
    } else {
        format!("obs_{side}_{path}")
    }
}

fn obs_port_name(rel_path: &str) -> String {
    // Local registers keep the historical spelling;
    // qualified paths encode (collision-checked).
    if rel_path.contains('.') {
        format!("__reg_equiv_obs_{}", encode_path(rel_path))
    } else {
        format!("__reg_equiv_obs_{rel_path}")
    }
}

// ---------- hierarchy elaboration ----------

#[derive(Clone, Debug)]
struct ModuleDef {
    name: String,
    /// Byte offset of the header `;`.
    header_end: usize,
    port_open: Option<usize>,
    port_close: Option<usize>,
    body_start: usize,
    /// Byte offset of `endmodule`.
    end_start: usize,
}

#[derive(Clone, Debug)]
struct Instantiation {
    module: String,
    name: String,
    conn_open: usize,
    conn_close: usize,
    named: bool,
    empty: bool,
}

fn skip_ws(text: &str, mut i: usize) -> usize {
    while i < text.len() && text.as_bytes()[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn scan_ident(text: &str, i: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    if i >= bytes.len() || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    Some((&text[i..j], j))
}

/// Offset just past the `)` matching the `(` at `open`,
/// skipping string literals.
fn balanced_paren(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Identifier tokens outside string literals, with byte
/// offsets.
fn ident_tokens(text: &str) -> Vec<(usize, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(bytes.len());
        } else if let Some((tok, j)) = scan_ident(text, i) {
            out.push((i, tok));
            i = j;
        } else {
            i += 1;

        }
    }
    out
}

fn parse_modules(text: &str) -> Result<BTreeMap<String, ModuleDef>, String> {
    let mut modules: BTreeMap<String, ModuleDef> = BTreeMap::new();
    let toks = ident_tokens(text);
    let mut t = 0;
    while t < toks.len() {
        let (idx, tok) = toks[t];
        t += 1;
        if tok != "module" && tok != "macromodule" {
            continue;
        }
        let mut i = skip_ws(text, idx + tok.len());
        // Optional lifetime / import before the name is not
        // in the census fragment.
        let (name, j) = scan_ident(text, i).ok_or_else(|| {
            "reg_equiv census: module with no name (refused by name)".to_string()
        })?;
        let name = name.to_string();
        i = skip_ws(text, j);
        if i < text.len() && text.as_bytes()[i] == b'#' {
            i = skip_ws(text, i + 1);
            if i >= text.len() || text.as_bytes()[i] != b'(' {
                return Err(format!(
                    "reg_equiv census: module {name} parameter list malformed (refused by name)"
                ));
            }
            i = balanced_paren(text, i).ok_or_else(|| {
                format!("reg_equiv census: module {name} parameter list unterminated")
            })?;
            i = skip_ws(text, i);
        }
        let (mut port_open, mut port_close) = (None, None);
        if i < text.len() && text.as_bytes()[i] == b'(' {
            let past = balanced_paren(text, i).ok_or_else(|| {
                format!("reg_equiv census: module {name} port list unterminated")
            })?;
            port_open = Some(i);
            port_close = Some(past - 1);
            i = skip_ws(text, past);
        }
        if i >= text.len() || text.as_bytes()[i] != b';' {
            return Err(format!(
                "reg_equiv census: module {name} header does not end in `;` (refused by name)"
            ));
        }
        let header_end = i;
        // Body runs to the matching endmodule (modules do
        // not nest in SV).
        let mut end_start = None;
        while t < toks.len() {
            let (eidx, etok) = toks[t];
            t += 1;
            if etok == "endmodule" {
                end_start = Some(eidx);
                break;
            }
            if etok == "module" || etok == "macromodule" {
                return Err(format!(
                    "reg_equiv census: module {name} has no endmodule before the next module (refused by name)"
                ));
            }
        }
        let end_start = end_start
            .ok_or_else(|| format!("reg_equiv census: module {name} has no endmodule"))?;
        if modules.contains_key(&name) {
            return Err(format!(
                "reg_equiv census: module {name} defined twice (refused by name)"
            ));
        }
        modules.insert(
            name.clone(),
            ModuleDef {
                name,
                header_end,
                port_open,
                port_close,
                body_start: header_end + 1,
                end_start,
            },
        );
    }
    Ok(modules)
}

const SV_KEYWORDS: &[&str] = &[
    "always", "always_comb", "always_ff", "always_latch", "and", "assert", "assign",
    "assume", "automatic", "begin", "bind", "bit", "break", "buf", "bufif0", "bufif1",
    "byte", "case", "casex", "casez", "checker", "class", "clocking", "cmos", "const",
    "constraint", "continue", "cover", "covergroup", "coverpoint", "cross", "deassign",
    "default", "defparam", "disable", "do", "edge", "else", "end", "endcase",
    "endchecker", "endclass", "endclocking", "endconfig", "endfunction", "endgenerate",
    "endgroup", "endinterface", "endmodule", "endpackage", "endprimitive", "endprogram",
    "endproperty", "endspecify", "endsequence", "endtable", "endtask", "enum", "event",
    "expect", "export", "extends", "extern", "final", "for", "force", "foreach", "forever",
    "fork", "forkjoin", "function", "generate", "genvar", "global", "highz0", "highz1",
    "if", "iff", "ignore_bins", "illegal_bins", "implements", "implies", "import",
    "incdir", "include", "initial", "inout", "input", "inside", "instance", "int",
    "integer", "interconnect", "interface", "intersect", "join", "join_any", "join_none",
    "large", "let", "liblist", "library", "local", "localparam", "logic", "longint",
    "macromodule", "matches", "medium", "modport", "module", "nand", "negedge", "nettype",
    "new", "nexttime", "nmos", "nor", "noshowcancelled", "not", "notif0", "notif1",
    "null", "or", "output", "package", "packed", "parameter", "pmos", "posedge",
    "primitive", "priority", "program", "property", "protected", "pull0", "pull1",
    "pulldown", "pullup", "pulsestyle_ondetect", "pulsestyle_onevent", "pure", "rand",
    "randc", "randcase", "randsequence", "rcmos", "real", "realtime", "ref", "reg",
    "reject_on", "release", "repeat", "restrict", "return", "rnmos", "rpmos", "rtran",
    "rtranif0", "rtranif1", "s_always", "s_eventually", "s_nexttime", "s_until",
    "s_until_with", "scalared", "sequence", "shortint", "shortreal", "showcancelled",
    "signed", "small", "soft", "solve", "specify", "specparam", "static", "string",
    "strong", "strong0", "strong1", "struct", "super", "supply0", "supply1", "sync_accept_on",
    "sync_reject_on", "table", "tagged", "task", "this", "throughout", "time",
    "timeprecision", "timeunit", "tran", "tranif0", "tranif1", "tri", "tri0", "tri1",
    "triand", "trior", "trireg", "type", "typedef", "union", "unique", "unique0",
    "until", "until_with", "untyped", "use", "uwire", "var", "vectored", "virtual",
    "void", "wait", "wait_order", "wand", "weak", "weak0", "weak1", "while", "wildcard",
    "wire", "with", "within", "wor", "xnor", "xor",
];

/// Parse one instantiation tail after the module name:
/// `[#(...)] name (conns) [, name (conns)]* ;`. Returns
/// the instances and the offset past the `;`, or None when
/// the shape does not match (a mere mention of the name).
fn parse_inst_tail(
    text: &str,
    module: &str,
    mut i: usize,
    parent: &str,
) -> Result<Option<(Vec<Instantiation>, usize)>, String> {
    i = skip_ws(text, i);
    if i < text.len() && text.as_bytes()[i] == b'#' {
        let j = skip_ws(text, i + 1);
        if j >= text.len() || text.as_bytes()[j] != b'(' {
            return Ok(None);
        }
        match balanced_paren(text, j) {
            Some(past) => i = skip_ws(text, past),
            None => return Ok(None),
        }
    }
    let mut out = Vec::new();
    loop {
        let Some((name, j)) = scan_ident(text, i) else {
            return Ok(None);
        };
        if SV_KEYWORDS.contains(&name) {
            return Ok(None);
        }
        let name = name.to_string();
        i = skip_ws(text, j);
        if i < text.len() && text.as_bytes()[i] == b'[' {
            return Err(format!(
                "reg_equiv census: instance array `{name}` of {module} in {parent} (refused by name; spell each instance)"
            ));
        }
        if i >= text.len() || text.as_bytes()[i] != b'(' {
            return Ok(None);
        }
        let conn_open = i;
        let Some(past) = balanced_paren(text, i) else {
            return Ok(None);
        };
        let conn_close = past - 1;
        let inner = text[conn_open + 1..conn_close].trim();
        out.push(Instantiation {
            module: module.to_string(),
            name,
            conn_open,
            conn_close,
            named: inner.starts_with('.'),
            empty: inner.is_empty(),
        });
        i = skip_ws(text, past);
        if i < text.len() && text.as_bytes()[i] == b',' {
            i = skip_ws(text, i + 1);
            continue;
        }
        if i < text.len() && text.as_bytes()[i] == b';' {
            return Ok(Some((out, i + 1)));
        }
        return Ok(None);
    }
}

fn parse_instantiations(
    text: &str,
    def: &ModuleDef,
    modules: &BTreeMap<String, ModuleDef>,
) -> Result<Vec<Instantiation>, String> {
    let body = &text[def.body_start..def.end_start];
    // Generate regions: conditional elaboration is outside
    // the census fragment.
    let mut generate_spans: Vec<(usize, usize)> = Vec::new();
    let mut generate_stack: Vec<usize> = Vec::new();
    for (idx, tok) in ident_tokens(body) {
        match tok {
            "generate" => generate_stack.push(idx),
            "endgenerate" => {
                if let Some(start) = generate_stack.pop() {
                    generate_spans.push((start, idx));
                }
            }
            "bind" => {
                return Err(format!(
                    "reg_equiv census: bind statement in {} (refused by name; bound state is outside the census)",
                    def.name
                ));
            }
            _ => {}
        }
    }
    for start in generate_stack {
        generate_spans.push((start, body.len()));
    }
    let in_generate = |pos: usize| generate_spans.iter().any(|(a, b)| pos >= *a && pos < *b);

    let mut out: Vec<Instantiation> = Vec::new();
    let toks = ident_tokens(body);
    let mut t = 0;
    while t < toks.len() {
        let (idx, tok) = toks[t];
        t += 1;
        if SV_KEYWORDS.contains(&tok) {
            continue;
        }
        // Only statement-start positions can instantiate:
        // after `;`, `{`, `}`, a label `:`, or the start.
        let before = body[..idx].trim_end();
        let stmt_start = before.is_empty()
            || before.ends_with(';')
            || before.ends_with('{')
            || before.ends_with('}')
            || before.ends_with(':')
            || ["begin", "else", "end", "generate"]
                .iter()
                .any(|kw| {
                    before.ends_with(kw)
                        && before[..before.len() - kw.len()]
                            .chars()
                            .next_back()
                            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
                });
        if !stmt_start {
            continue;
        }
        let after = idx + tok.len();
        if modules.contains_key(tok) {
            if let Some((insts, past)) =
                parse_inst_tail(body, tok, after, &def.name)?
            {
                if in_generate(idx) {
                    return Err(format!(
                        "reg_equiv census: instantiation of {tok} inside a generate region in {} (refused by name; conditional elaboration is outside the census)",
                        def.name
                    ));
                }
                for inst in insts {
                    out.push(Instantiation {
                        conn_open: inst.conn_open + def.body_start,
                        conn_close: inst.conn_close + def.body_start,
                        ..inst
                    });
                }
                while t < toks.len() && toks[t].0 < past {
                    t += 1;
                }
            }
        } else if let Some((insts, _past)) =
            parse_inst_tail(body, tok, after, &def.name)?
        {
            // `Ident name (conns);` with Ident undefined in
            // this text: a blackbox whose state the census
            // cannot see. Never silent.
            return Err(format!(
                "reg_equiv census: instantiation `{}` of module {tok} in {}, which is not defined in the SV text (refused by name; blackbox state is outside the census)",
                insts[0].name, def.name
            ));
        }
    }
    let mut names: BTreeSet<&str> = BTreeSet::new();
    for inst in &out {
        if !names.insert(inst.name.as_str()) {
            return Err(format!(
                "reg_equiv census: duplicate instance name `{}` in {} (refused by name)",
                inst.name, def.name
            ));
        }
    }
    Ok(out)
}

struct Elaborated {
    /// Qualified register path -> width, whole design.
    census: BTreeMap<String, u32>,
    /// (instance path, module) for every instance below
    /// the top, in elaboration order.
    instances: Vec<(String, String)>,
    modules: BTreeMap<String, ModuleDef>,
    /// Reachable module -> its relative register census
    /// (local registers plus descendant paths).
    relative: BTreeMap<String, BTreeMap<String, u32>>,
    instantiations: BTreeMap<String, Vec<Instantiation>>,
    /// Reachable module -> its local memories.
    memories: BTreeMap<String, BTreeMap<String, MemoryInfo>>,
}

fn elaborate(sv: &str, top: &str) -> Result<Elaborated, String> {
    let text = strip_comments(sv);
    let modules = parse_modules(&text)?;
    if !modules.contains_key(top) {
        return Err(format!(
            "reg_equiv census: module {top} not found (refused by name)"
        ));
    }
    let mut instantiations: BTreeMap<String, Vec<Instantiation>> = BTreeMap::new();
    let mut relative: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    let mut memories: BTreeMap<String, BTreeMap<String, MemoryInfo>> = BTreeMap::new();
    fn rel_census(
        text: &str,
        module: &str,
        modules: &BTreeMap<String, ModuleDef>,
        instantiations: &mut BTreeMap<String, Vec<Instantiation>>,
        relative: &mut BTreeMap<String, BTreeMap<String, u32>>,
        memories: &mut BTreeMap<String, BTreeMap<String, MemoryInfo>>,
        stack: &mut Vec<String>,
    ) -> Result<BTreeMap<String, u32>, String> {
        if let Some(done) = relative.get(module) {
            return Ok(done.clone());
        }
        if stack.iter().any(|m| m == module) {
            return Err(format!(
                "reg_equiv census: recursive instantiation of {module} ({}; refused by name)",
                stack.join(" -> ")
            ));
        }
        let def = &modules[module];
        let (mut census, local_memories) =
            census_module_body(&text[def.body_start..def.end_start], module)?;
        memories.insert(module.to_string(), local_memories);
        let insts = parse_instantiations(text, def, modules)?;
        stack.push(module.to_string());
        for inst in &insts {
            let child = rel_census(
                text,
                &inst.module,
                modules,
                instantiations,
                relative,
                memories,
                stack,
            )?;
            for (reg, w) in child {
                census.insert(join_path(&inst.name, &reg), w);
            }
        }
        stack.pop();
        instantiations.insert(module.to_string(), insts);
        relative.insert(module.to_string(), census.clone());
        Ok(census)
    }
    let census = rel_census(
        &text,
        top,
        &modules,
        &mut instantiations,
        &mut relative,
        &mut memories,
        &mut Vec::new(),
    )?;
    // Instance list by walking the reachable tree.
    let mut instances = Vec::new();
    fn walk(
        module: &str,
        prefix: &str,
        instantiations: &BTreeMap<String, Vec<Instantiation>>,
        out: &mut Vec<(String, String)>,
    ) {
        if let Some(insts) = instantiations.get(module) {
            for inst in insts {
                let path = join_path(prefix, &inst.name);
                out.push((path.clone(), inst.module.clone()));
                walk(&inst.module, &path, instantiations, out);
            }
        }
    }
    walk(top, "", &instantiations, &mut instances);
    Ok(Elaborated {
        census,
        instances,
        modules,
        relative,
        instantiations,
        memories,
    })
}

/// Census every register of a whole design, elaborating
/// the hierarchy from `top`: qualified instance path
/// (`u_child.u_leaf.count_q`) -> width. Top-module
/// registers are unqualified.
pub fn census_design_registers(
    sv: &str,
    top: &str,
) -> Result<BTreeMap<String, u32>, String> {
    Ok(elaborate(sv, top)?.census)
}

/// Every instance below the top as (instance path,
/// module), in elaboration order.
pub fn census_design_instances(
    sv: &str,
    top: &str,
) -> Result<Vec<(String, String)>, String> {
    Ok(elaborate(sv, top)?.instances)
}

/// Census the registers of one module (local registers
/// only, no hierarchy): statement-start
/// nonblocking-assignment targets with declared widths.
/// Returns name -> width, sorted. For a whole design use
/// `census_design_registers`.
pub fn census_registers(sv: &str, module: &str) -> Result<BTreeMap<String, u32>, String> {
    let text = strip_comments(sv);
    let modules = parse_modules(&text)?;
    let def = modules.get(module).ok_or_else(|| {
        format!("reg_equiv census: module {module} not found (refused by name)")
    })?;
    Ok(census_module_body(&text[def.body_start..def.end_start], module)?.0)
}

fn census_module_body(
    body: &str,
    module: &str,
) -> Result<(BTreeMap<String, u32>, BTreeMap<String, MemoryInfo>), String> {

    // Declarations: `[input|output|inout] logic|reg|wire|var
    // [signed] [hi:lo] name, ...;`, integer-family types,
    // and unpacked arrays `logic [hi:lo] name [depth];` /
    // `name [hi:lo];` (memories).
    let mut decls: BTreeMap<String, u32> = BTreeMap::new();
    let mut memories: BTreeMap<String, MemoryInfo> = BTreeMap::new();
    for stmt in body.split(';') {
        let toks: Vec<&str> = stmt.split_whitespace().collect();
        let mut i = 0;
        if toks
            .first()
            .is_some_and(|t| matches!(*t, "input" | "output" | "inout"))
        {
            i += 1;
        }
        let int_width = match toks.get(i).copied() {
            Some("byte") => Some(8),
            Some("shortint") => Some(16),
            Some("int") | Some("integer") => Some(32),
            Some("longint") | Some("time") => Some(64),
            Some("bit") => Some(1),
            _ => None,
        };
        if int_width.is_none()
            && !toks
                .get(i)
                .is_some_and(|t| matches!(*t, "logic" | "reg" | "wire" | "var"))
        {
            continue;
        }
        i += 1;
        if toks.get(i).is_some_and(|t| *t == "signed" || *t == "unsigned") {
            i += 1;
        }
        let mut width = int_width.unwrap_or(1);
        let joined = toks[i..].join(" ");
        let mut rest = joined.as_str();
        if int_width.is_none() {
            if let Some(r) = rest.strip_prefix('[') {
                let close = r
                    .find(']')
                    .ok_or_else(|| "reg_equiv census: unterminated packed dimension".to_string())?;
                let dim = &r[..close];
                let (hi, lo) = dim
                    .split_once(':')
                    .ok_or_else(|| format!("reg_equiv census: bad packed dimension [{dim}]"))?;
                let hi: i64 = hi.trim().parse().map_err(|_| {
                    format!("reg_equiv census: non-constant packed dimension [{dim}] (refused by name)")
                })?;
                let lo: i64 = lo.trim().parse().map_err(|_| {
                    format!("reg_equiv census: non-constant packed dimension [{dim}] (refused by name)")
                })?;
                width = (hi - lo).unsigned_abs() as u32 + 1;
                rest = r[close + 1..].trim_start();
                if rest.starts_with('[') {
                    return Err(format!(
                        "reg_equiv census: multiple packed dimensions in {module} (refused by name)"
                    ));
                }
            }
        }
        if rest.contains('{') {
            return Err(format!(
                "reg_equiv census: declaration initializer with braces in {module} (refused by name; array initializers are not censused)"
            ));
        }
        for name in split_top_commas(rest) {
            let name = name.trim();
            let name = name.split('=').next().unwrap_or(name).trim();
            let ident_end = name
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(name.len());
            if ident_end == 0 {
                continue;
            }
            let (ident, tail) = name.split_at(ident_end);
            let tail = tail.trim();
            if tail.is_empty() {
                if is_ident(ident) {
                    decls.insert(ident.to_string(), width);
                }
                continue;
            }
            // Unpacked array: a memory.
            let dim = tail
                .strip_prefix('[')
                .and_then(|r| r.strip_suffix(']'))
                .ok_or_else(|| {
                    format!(
                        "reg_equiv census: declaration `{name}` in {module} not recognized (refused by name)"
                    )
                })?;
            if dim.contains('[') || dim.contains(']') {
                return Err(format!(
                    "reg_equiv census: multi-dimensional unpacked array `{ident}` in {module} (refused by name)"
                ));
            }
            let (lo_idx, hi_idx) = match dim.split_once(':') {
                Some((h, l)) => {
                    let h: u32 = h.trim().parse().map_err(|_| {
                        format!("reg_equiv census: memory `{ident}` non-constant bound [{dim}] (refused by name)")
                    })?;
                    let l: u32 = l.trim().parse().map_err(|_| {
                        format!("reg_equiv census: memory `{ident}` non-constant bound [{dim}] (refused by name)")
                    })?;
                    (h.min(l), h.max(l))
                }
                None => {
                    let depth: u32 = dim.trim().parse().map_err(|_| {
                        format!("reg_equiv census: memory `{ident}` non-constant depth [{dim}] (refused by name)")
                    })?;
                    if depth == 0 {
                        return Err(format!(
                            "reg_equiv census: memory `{ident}` depth 0 (refused by name)"
                        ));
                    }
                    (0, depth - 1)
                }
            };
            let depth = hi_idx - lo_idx + 1;
            let total = width.checked_mul(depth).filter(|t| *t <= 65536).ok_or_else(|| {
                format!(
                    "reg_equiv census: memory `{ident}` total width {width}x{depth} exceeds 65536 bits (refused by name)"
                )
            })?;
            if is_ident(ident) {
                decls.insert(ident.to_string(), total);
                memories.insert(
                    ident.to_string(),
                    MemoryInfo {
                        lo_idx,
                        hi_idx,
                    },
                );
            }
        }
    }

    // Nonblocking targets at statement start (line start,
    // optionally after begin/else/end keywords on the line).
    // A memory write `mem[idx] <= ...` (optionally with a
    // bit/part select after the index) censuses the memory.
    let mut regs: BTreeMap<String, u32> = BTreeMap::new();
    for line in body.lines() {
        let mut s = line.trim();
        loop {
            let mut stripped = false;
            for kw in ["begin", "else", "end"] {
                if let Some(r) = s.strip_prefix(kw) {
                    if r.chars().next().is_some_and(|c| c.is_whitespace()) {
                        s = r.trim_start();
                        stripped = true;
                    }
                }
            }
            if !stripped {
                break;
            }
        }
        let ident_end = s
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(s.len());
        if ident_end == 0 {
            continue;
        }
        let name = &s[..ident_end];
        let mut rest = s[ident_end..].trim_start();
        for _ in 0..2 {
            if rest.starts_with('[') {
                // Match nested brackets: mem[addr[1:0]] <= ...
                let mut depth = 0i32;
                let mut close = None;
                for (i, c) in rest.char_indices() {
                    match c {
                        '[' => depth += 1,
                        ']' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(i);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(close) = close {
                    rest = rest[close + 1..].trim_start();
                    continue;
                }
            }
            break;
        }
        if rest.starts_with("<=") && !rest.starts_with("<==") {
            if let Some(w) = decls.get(name) {
                regs.insert(name.to_string(), *w);
            }
        }
    }
    for name in memories.keys() {
        if !regs.contains_key(name) {
            return Err(format!(
                "reg_equiv census: memory `{name}` in {module} has no statement-start nonblocking write (refused by name; uncensused memory state would be silent)"
            ));
        }
    }
    Ok((regs, memories))
}

/// Split on commas not nested in braces/brackets.
fn split_top_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Parse a map expression: sized constant, register or
/// memory name, bit slice, concatenation `{x, y[3:0],
/// 2'b00}`, or replication `{4{x}}` of those. Returns the
/// covered (base register, lo, hi) components (empty for
/// a constant); validates total width against `width`.
fn parse_expr(
    expr: &str,
    width: u32,
    census: &BTreeMap<String, u32>,
    side: &str,
    origin: &str,
) -> Result<Vec<(String, u32, u32)>, String> {
    let (components, w) = parse_expr_infer(expr, census, side, origin)?;
    if w != width {
        return Err(format!(
            "reg_equiv map `{origin}`: {side} expression `{}` is {w} bits, pair width {width} (refused by name)",
            expr.trim()
        ));
    }
    Ok(components)
}

fn parse_expr_infer(
    expr: &str,
    census: &BTreeMap<String, u32>,
    side: &str,
    origin: &str,
) -> Result<(Vec<(String, u32, u32)>, u32), String> {
    let e = expr.trim();
    // Concatenation / replication.
    if let Some(inner) = e.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
        let inner = inner.trim();
        if inner.is_empty() {
            return Err(format!(
                "reg_equiv map `{origin}`: {side} expression `{e}` empty concatenation (refused by name)"
            ));
        }
        // Replication `{n{...}}`: a leading count directly
        // before a brace group, as the sole component.
        let digits: usize = inner
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .map(|c| c.len_utf8())
            .sum();
        if digits > 0 && inner[digits..].trim_start().starts_with('{') {
            let count: u32 = inner[..digits].parse().map_err(|_| {
                format!("reg_equiv map `{origin}`: {side} replication `{e}` bad count")
            })?;
            if count == 0 || count > 64 {
                return Err(format!(
                    "reg_equiv map `{origin}`: {side} replication count {count} outside 1..=64 (refused by name)"
                ));
            }
            let (components, w) =
                parse_expr_infer(inner[digits..].trim(), census, side, origin)?;
            let mut out = Vec::new();
            for _ in 0..count {
                out.extend(components.iter().cloned());
            }
            if out.len() > 256 {
                return Err(format!(
                    "reg_equiv map `{origin}`: {side} expression `{e}` expands past 256 components (refused by name)"
                ));
            }
            return Ok((out, w * count));
        }
        let mut components = Vec::new();
        let mut total = 0u32;
        for part in split_top_commas(inner) {
            let (c, w) = parse_expr_infer(part, census, side, origin)?;
            components.extend(c);
            total += w;
        }
        if components.len() > 256 {
            return Err(format!(
                "reg_equiv map `{origin}`: {side} expression `{e}` expands past 256 components (refused by name)"
            ));
        }
        return Ok((components, total));
    }
    // Sized constant.
    if let Some((n, rest)) = e.split_once('\'') {
        if let Ok(n) = n.trim().parse::<u32>() {
            if rest.starts_with(['b', 'h', 'd', 'o', 'B', 'H', 'D', 'O']) {
                return Ok((Vec::new(), n));
            }
        }
    }
    let (name, slice) = match e.split_once('[') {
        Some((n, r)) => {
            let r = r.strip_suffix(']').ok_or_else(|| {
                format!("reg_equiv map `{origin}`: {side} expression `{e}` malformed slice")
            })?;
            (n.trim(), Some(r.trim()))
        }
        None => (e, None),
    };
    if !is_path(name) {
        return Err(format!(
            "reg_equiv map `{origin}`: {side} expression `{e}` is not a register, instance-path register, slice, constant, or concatenation (refused by name)"
        ));
    }
    let decl_w = census.get(name).ok_or_else(|| {
        format!(
            "reg_equiv map `{origin}`: {side} register `{name}` not in census (refused by name; census sees statement-start nonblocking targets)"
        )
    })?;
    let (lo, hi) = match slice {
        None => (0, decl_w - 1),
        Some(s) => match s.split_once(':') {
            Some((h, l)) => {
                let hi: u32 = h.trim().parse().map_err(|_| {
                    format!("reg_equiv map `{origin}`: {side} slice `{e}` non-constant bound")
                })?;
                let lo: u32 = l.trim().parse().map_err(|_| {
                    format!("reg_equiv map `{origin}`: {side} slice `{e}` non-constant bound")
                })?;
                (lo, hi)
            }
            None => {
                let i: u32 = s.parse().map_err(|_| {
                    format!("reg_equiv map `{origin}`: {side} slice `{e}` non-constant index")
                })?;
                (i, i)
            }
        },
    };
    if hi >= *decl_w || lo > hi {
        return Err(format!(
            "reg_equiv map `{origin}`: {side} slice `{e}` outside declared width {decl_w} (refused by name)"
        ));
    }
    Ok((vec![(name.to_string(), lo, hi)], hi - lo + 1))
}

/// Translate a map expression to miter scope: register /
/// memory names become observation wires, constants pass
/// through, concatenations and replications recurse.
fn obs_expr(side: &str, expr: &str) -> String {
    let e = expr.trim();
    if let Some(inner) = e.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
        let inner = inner.trim();
        let digits: usize = inner
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .map(|c| c.len_utf8())
            .sum();
        if digits > 0 && inner[digits..].trim_start().starts_with('{') {
            return format!(
                "{{{}{}}}",
                &inner[..digits],
                obs_expr(side, inner[digits..].trim())
            );
        }
        let parts: Vec<String> = split_top_commas(inner)
            .iter()
            .map(|part| obs_expr(side, part))
            .collect();
        return format!("{{{}}}", parts.join(", "));
    }
    if e.contains('\'') {
        return e.to_string();
    }
    let (name, rest) = match e.split_once('[') {
        Some((n, r)) => (n.trim(), format!("[{r}")),
        None => (e, String::new()),
    };
    format!("{}{rest}", obs_wire_name(side, name))
}

fn check_side(
    side: &str,
    census: &BTreeMap<String, u32>,
    covered: &BTreeMap<String, Vec<(u32, u32, String)>>,
    excludes: &[(String, String)],
) -> Result<(), String> {
    let mut excluded: BTreeMap<&str, &str> = BTreeMap::new();
    for (name, reason) in excludes {
        if reason.trim().is_empty() {
            return Err(format!(
                "reg_equiv census {side}: exclusion of `{name}` has no reason (refused by name; ledgered exclusions carry a reason)"
            ));
        }
        if !census.contains_key(name) {
            return Err(format!(
                "reg_equiv census {side}: excluded register `{name}` not in census (refused by name)"
            ));
        }
        if covered.contains_key(name) {
            return Err(format!(
                "reg_equiv census {side}: register `{name}` is both mapped and excluded (refused by name)"
            ));
        }
        excluded.insert(name, reason);
    }
    for (name, w) in census {
        if excluded.contains_key(name.as_str()) {
            continue;
        }
        let slices = covered.get(name).ok_or_else(|| {
            format!(
                "reg_equiv census {side}: register `{name}` ({w} bits) is unmapped and not ledgered (refused by name; unmapped state is the soundness hole)"
            )
        })?;
        // Coverage at least once; re-observation across
        // pairs is allowed (retiming delay lines, sign
        // extension), each pair gated by slice coverage.
        let mut bits = vec![false; *w as usize];
        for (lo, hi, _origin) in slices {
            for b in *lo..=*hi {
                bits[b as usize] = true;
            }
        }
        if let Some(b) = bits.iter().position(|x| !x) {
            return Err(format!(
                "reg_equiv census {side}: register `{name}` bit {b} uncovered by the map (refused by name)"
            ));
        }
    }
    Ok(())
}

/// Coverage gate: every register pair and the `io` slice
/// must be asserted in some slice of the decomposition.
pub fn check_slice_coverage(map: &RegEquivMap, slices: &[&str]) -> Result<(), String> {
    let mut asserted: Vec<&str> = Vec::new();
    for s in slices {
        asserted.extend(s.split('+'));
    }
    for p in &map.registers {
        if !asserted.contains(&p.origin.as_str()) {
            return Err(format!(
                "reg_equiv coverage: register pair `{}` asserted in no slice (unproven hypothesis; refused by name)",
                p.origin
            ));
        }
    }
    if !map.outputs.is_empty() && !asserted.contains(&"io") {
        return Err(
            "reg_equiv coverage: output `io` slice asserted nowhere (refused by name)".into(),
        );
    }
    Ok(())
}


/// Inject observation output ports for every census
/// register into a copy of the whole design, so the miter
/// references registers through ports/wires, never
/// hierarchical references. Every reachable module gains
/// an output port per register in its subtree (local
/// registers assigned directly, descendant registers
/// threaded through each instantiation's connection list,
/// named or positional), so a register deep in the
/// hierarchy surfaces at the top module under its full
/// instance path. A module instantiated several times is
/// rewritten once; each instantiation connects its own
/// parent wires. Header boundary: ANSI port lists (the
/// Ratchet emitter and hand-written ANSI headers both
/// spell them so); a non-ANSI header or an empty
/// positional connection list on a module with ports
/// refuses by name.
fn inject_obs_ports(sv: &str, top: &str, elab: &Elaborated) -> Result<String, String> {
    let text = strip_comments(sv);
    let mut edits: Vec<(usize, String)> = Vec::new();
    for (module, rel_census) in &elab.relative {
        if rel_census.is_empty() {
            continue;
        }
        let def = &elab.modules[module];
        // Observation port names must not collide.
        let mut port_names: BTreeMap<String, &str> = BTreeMap::new();
        for rel in rel_census.keys() {
            let port = obs_port_name(rel);
            if let Some(prev) = port_names.insert(port.clone(), rel) {
                return Err(format!(
                    "reg_equiv obs injection: registers `{prev}` and `{rel}` in {module} encode to the same observation port `{port}` (refused by name)"
                ));
            }
        }
        let ports: Vec<String> = rel_census
            .iter()
            .map(|(rel, w)| format!("output {} {}", logic_decl(*w), obs_port_name(rel)))
            .collect();
        match (def.port_open, def.port_close) {
            (Some(open), Some(close)) => {
                let inner = &text[open + 1..close];
                if inner.trim().is_empty() {
                    edits.push((close, format!("\n    {}\n", ports.join(",\n    "))));
                } else {
                    if !ident_tokens(inner)
                        .iter()
                        .any(|(_, t)| ["input", "output", "inout", "ref"].contains(t))
                    {
                        return Err(format!(
                            "reg_equiv obs injection: module {module} has a non-ANSI port header (refused by name; spell port directions in the header)"
                        ));
                    }
                    edits.push((close, format!(",\n    {}", ports.join(",\n    "))));
                }
            }
            _ => {
                edits.push((
                    def.header_end,
                    format!(" (\n    {}\n)", ports.join(",\n    ")),
                ));
            }
        }
        // Local registers assign directly; descendant
        // registers arrive through instantiation
        // connections below.
        let mut assigns = String::new();
        for rel in rel_census.keys() {
            if !rel.contains('.') {
                // Memories observe flattened: highest index
                // in the high bits, matching census order.
                if let Some(mem) = elab.memories.get(module).and_then(|m| m.get(rel)) {
                    let words: Vec<String> = (mem.lo_idx..=mem.hi_idx)
                        .rev()
                        .map(|i| format!("{rel}[{i}]"))
                        .collect();
                    assigns.push_str(&format!(
                        "    assign {} = {{{}}};\n",
                        obs_port_name(rel),
                        words.join(", ")
                    ));
                } else {
                    assigns.push_str(&format!("    assign {} = {rel};\n", obs_port_name(rel)));
                }
            }
        }
        if !assigns.is_empty() {
            edits.push((def.end_start, assigns));
        }
        if let Some(insts) = elab.instantiations.get(module) {
            for inst in insts {
                let Some(child_census) = elab.relative.get(&inst.module) else {
                    continue;
                };
                if child_census.is_empty() {
                    continue;
                }
                if inst.empty {
                    let child_def = &elab.modules[&inst.module];
                    let child_has_ports = match (child_def.port_open, child_def.port_close) {
                        (Some(o), Some(c)) => !text[o + 1..c].trim().is_empty(),
                        _ => false,
                    };
                    if child_has_ports {
                        return Err(format!(
                            "reg_equiv obs injection: instantiation `{}` of {} in {module} has an empty connection list (refused by name; observation ports cannot be appended positionally)",
                            inst.name, inst.module
                        ));
                    }
                }
                let additions: Vec<String> = child_census
                    .keys()
                    .map(|rel| {
                        let parent_port = obs_port_name(&join_path(&inst.name, rel));
                        if inst.named {
                            format!(".{}({parent_port})", obs_port_name(rel))
                        } else {
                            parent_port
                        }
                    })
                    .collect();
                let prefix = if inst.empty { "" } else { ", " };
                edits.push((
                    inst.conn_close,
                    format!("{prefix}{}", additions.join(", ")),
                ));
            }
        }
    }
    let _ = top;
    edits.sort_by_key(|(pos, _)| std::cmp::Reverse(*pos));
    let mut out = strip_comments(sv);
    for (pos, text) in edits {
        out.insert_str(pos, &text);
    }
    Ok(out)
}

fn logic_decl(w: u32) -> String {
    if w <= 1 {
        "logic".into()
    } else {
        format!("logic [{}:0]", w - 1)
    }
}

/// Substitute `$a`/`$b` in a relation template. Both
/// placeholders must appear; any other `$` refuses.
fn relation_clause(
    template: &str,
    a_e: &str,
    b_e: &str,
    origin: &str,
) -> Result<String, String> {
    let mut out = String::new();
    let (mut seen_a, mut seen_b) = (false, false);
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            match bytes.get(i + 1) {
                Some(b'a') if !bytes.get(i + 2).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') => {
                    out.push_str(&format!("({a_e})"));
                    seen_a = true;
                    i += 2;
                }
                Some(b'b') if !bytes.get(i + 2).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') => {
                    out.push_str(&format!("({b_e})"));
                    seen_b = true;
                    i += 2;
                }
                _ => {
                    return Err(format!(
                        "reg_equiv map `{origin}`: relation template `{template}` has a placeholder other than $a/$b (refused by name)"
                    ));
                }
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    if !seen_a || !seen_b {
        return Err(format!(
            "reg_equiv map `{origin}`: relation template `{template}` must mention both $a and $b (refused by name)"
        ));
    }
    Ok(format!("({out})"))
}

/// Emit the two-design miter. `slice` is None (all pairs
/// + io), one origin, `io`, or origins joined by `+`.
/// Assumptions are identical in every slice: aligned
/// reset, shared inputs, and (prove mode) every mapped
/// pair at `$initstate`.
pub fn emit_reg_equiv_miter(
    a: &RegEquivSide,
    b: &RegEquivSide,
    map: &RegEquivMap,
    slice: Option<&str>,
) -> Result<Miter, String> {
    if map.registers.is_empty() {
        return Err("reg_equiv map: no register pairs (refused by name)".into());
    }
    let elab_a = elaborate(&a.sv, &a.module)?;
    let elab_b = elaborate(&b.sv, &b.module)?;
    let census_a = &elab_a.census;
    let census_b = &elab_b.census;
    let mut covered_a: BTreeMap<String, Vec<(u32, u32, String)>> = BTreeMap::new();
    let mut covered_b: BTreeMap<String, Vec<(u32, u32, String)>> = BTreeMap::new();
    let mut origins: Vec<&str> = Vec::new();
    for p in &map.registers {
        if origins.contains(&p.origin.as_str()) || p.origin == "io" {
            return Err(format!(
                "reg_equiv map: duplicate/reserved origin `{}` (refused by name)",
                p.origin
            ));
        }
        origins.push(&p.origin);
        if p.phase.abs() > 8 {
            return Err(format!(
                "reg_equiv map `{}`: phase {} outside +-8 cycles (refused by name)",
                p.origin, p.phase
            ));
        }
        if p.relation.is_none() && p.b_width.is_some_and(|w| w != p.width) {
            return Err(format!(
                "reg_equiv map `{}`: b_width differs without a relation (refused by name; equality needs equal widths)",
                p.origin
            ));
        }
        for (n, lo, hi) in parse_expr(&p.a_expr, p.width, &census_a, "a", &p.origin)? {
            covered_a.entry(n).or_default().push((lo, hi, p.origin.clone()));
        }
        for (n, lo, hi) in parse_expr(&p.b_expr, p.b_width(), &census_b, "b", &p.origin)? {
            covered_b.entry(n).or_default().push((lo, hi, p.origin.clone()));
        }
    }
    if map.io_phase.abs() > 8 {
        return Err(format!(
            "reg_equiv map: io_phase {} outside +-8 cycles (refused by name)",
            map.io_phase
        ));
    }
    check_side("a", &census_a, &covered_a, &map.exclude_a)?;
    check_side("b", &census_b, &covered_b, &map.exclude_b)?;

    let (assert_regs, assert_io): (Vec<&RegPair>, bool) = match slice {
        None => (map.registers.iter().collect(), true),
        Some(s) => {
            let mut regs = Vec::new();
            let mut io = false;
            for term in s.split('+') {
                if term == "io" {
                    io = true;
                } else if let Some(p) = map.registers.iter().find(|p| p.origin == term) {
                    regs.push(p);
                } else {
                    return Err(format!(
                        "reg_equiv slice `{term}` unknown (refused by name; origins {:?} plus io, joined by +)",
                        origins
                    ));
                }
            }
            (regs, io)
        }
    };

    let top = "reg_equiv_miter".to_string();
    let mut m = String::new();
    m.push_str(&format!("module {top} (\n    input logic clk,\n    input logic rst"));
    for (name, w) in &map.inputs {
        m.push_str(&format!(",\n    input {} {}", logic_decl(*w), name));
    }
    m.push_str("\n);\n");
    for (name, w) in &map.wires {
        m.push_str(&format!("    wire {} {};\n", logic_decl(*w), name));
    }
    for (side, census) in [("a", census_a), ("b", census_b)] {
        let mut wire_names: BTreeMap<String, &str> = BTreeMap::new();
        for (name, w) in census {
            let wire = obs_wire_name(side, name);
            if let Some(prev) = wire_names.insert(wire.clone(), name) {
                return Err(format!(
                    "reg_equiv obs wires: registers `{prev}` and `{name}` on side {side} encode to the same wire `{wire}` (refused by name)"
                ));
            }
            m.push_str(&format!("    wire {} {wire};\n", logic_decl(*w)));
        }
    }
    let inst = |m: &mut String, side: &RegEquivSide, inst: &str, conns: &[(String, String)]| {
        m.push_str(&format!("    {} {} (\n", side.module, inst));
        let rst_expr = if side.reset_active_low { "!rst" } else { "rst" };
        m.push_str(&format!(
            "        .{} (clk),\n        .{} ({})",
            side.clock_port, side.reset_port, rst_expr
        ));
        for (port, expr) in conns {
            m.push_str(&format!(",\n        .{port} ({expr})"));
        }
        m.push_str("\n    );\n");
    };
    let mut a_conns = map.a_conns.clone();
    for name in census_a.keys() {
        a_conns.push((obs_port_name(name), obs_wire_name("a", name)));
    }
    let mut b_conns = map.b_conns.clone();
    for name in census_b.keys() {
        b_conns.push((obs_port_name(name), obs_wire_name("b", name)));
    }
    inst(&mut m, a, "u_a", &a_conns);
    inst(&mut m, b, "u_b", &b_conns);

    // Clause per pair. Unphased clauses are wires
    // (`map_<origin>`); phased clauses inline `$past`
    // in the clocked block (yosys rejects `$past` in a
    // wire assign), guarded until enough post-reset
    // cycles have elapsed for the delay to be meaningful.
    let phased = |expr: String, delay: i32| -> String {
        if delay > 0 {
            format!("$past({expr}, {delay})")
        } else {
            expr
        }
    };
    let mut clause_exprs: Vec<String> = Vec::new();
    let mut init_clause_exprs: Vec<String> = Vec::new();
    let mut clause_names: BTreeMap<String, &str> = BTreeMap::new();
    for p in &map.registers {
        if p.phase == 0 {
            let wire = format!("map_{}", sanitize(&p.origin));
            if let Some(prev) = clause_names.insert(wire.clone(), &p.origin) {
                return Err(format!(
                    "reg_equiv map: origins `{prev}` and `{}` encode to the same clause wire `{wire}` (refused by name)",
                    p.origin
                ));
            }
        }
        let a_obs = obs_expr("a", &p.a_expr);
        let b_obs = obs_expr("b", &p.b_expr);
        let base = |a_e: String, b_e: String| -> Result<String, String> {
            match &p.relation {
                None => Ok(format!("({a_e} == {b_e})")),
                Some(t) => relation_clause(t, &a_e, &b_e, &p.origin),
            }
        };
        let wrap_cond = |clause: String| match &p.cond {
            Some(c) => format!("(!({c}) || {clause})"),
            None => clause,
        };
        // Initial-equality hypothesis is unphased: the
        // two states start equal, then phase applies.
        init_clause_exprs.push(wrap_cond(base(a_obs.clone(), b_obs.clone())?));
        let a_e = phased(a_obs, p.phase);
        let b_e = phased(b_obs, -p.phase);
        let clause = wrap_cond(base(a_e, b_e)?);
        if p.phase == 0 {
            let wire = format!("map_{}", sanitize(&p.origin));
            m.push_str(&format!("    wire {wire} = {clause};\n"));
            clause_exprs.push(wire);
        } else {
            clause_exprs.push(format!(
                "(__reg_equiv_cycles <= {} || {clause})",
                p.phase.abs()
            ));
        }
    }
    let io_expr = if map.outputs.is_empty() {
        None
    } else if map.io_phase == 0 {
        let parts: Vec<String> = map
            .outputs
            .iter()
            .map(|o| format!("({} == {})", o.a_expr, o.b_expr))
            .collect();
        m.push_str(&format!("    wire io_clause = ({});\n", parts.join(" && ")));
        Some("io_clause".to_string())
    } else {
        let parts: Vec<String> = map
            .outputs
            .iter()
            .map(|o| {
                format!(
                    "({} == {})",
                    phased(format!("({})", o.a_expr), map.io_phase),
                    phased(format!("({})", o.b_expr), -map.io_phase)
                )
            })
            .collect();
        Some(format!(
            "(__reg_equiv_cycles <= {} || ({}))",
            map.io_phase.abs(),
            parts.join(" && ")
        ))
    };

    let need_cycles = map.io_phase != 0 || map.registers.iter().any(|p| p.phase != 0);
    m.push_str("`ifdef RATCHET_FORMAL_ASSERT\n    reg past_valid = 0;\n    always @(posedge clk) past_valid <= 1;\n");
    if need_cycles {
        m.push_str(
            "    reg [3:0] __reg_equiv_cycles = 0;\n    always @(posedge clk) if (__reg_equiv_cycles < 15) __reg_equiv_cycles <= __reg_equiv_cycles + 1;\n",
        );
    }
    m.push_str(
        "    always @(posedge clk) begin\n        if (!past_valid) assume (rst); else assume (!rst);\n",
    );
    // Explicit initial-equality hypotheses (unreset
    // memory / uninit state): assumed in the BMC base
    // as well as prove mode, and named in the notes.
    for (p, init_clause) in map.registers.iter().zip(&init_clause_exprs) {
        if p.init_assumed {
            m.push_str(&format!(
                "        if (!past_valid) assume ({init_clause});\n"
            ));
        }
    }
    m.push_str("`ifdef RATCHET_FORMAL_PROVE\n        if ($initstate) begin\n");
    for clause in &clause_exprs {
        m.push_str(&format!("            assume ({clause});\n"));
    }
    m.push_str("        end\n`endif\n");
    // Simultaneous-induction hypothesis (prove only):
    // every pair not asserted in this slice is assumed at
    // every past cycle. The BMC base assumes nothing
    // beyond explicit init_assumed hypotheses.
    let asserted: Vec<&str> = assert_regs.iter().map(|p| p.origin.as_str()).collect();
    m.push_str("`ifdef RATCHET_FORMAL_PROVE\n        if (past_valid) begin\n");
    for (p, clause) in map.registers.iter().zip(&clause_exprs) {
        if !asserted.contains(&p.origin.as_str()) {
            m.push_str(&format!("            assume ({clause});\n"));
        }
    }
    m.push_str("        end\n`endif\n");
    m.push_str("        if (past_valid) begin\n");
    for p in &assert_regs {
        let idx = map.registers.iter().position(|q| q.origin == p.origin).unwrap();
        m.push_str(&format!("            assert ({});\n", clause_exprs[idx]));
    }
    m.push_str("        end\n");
    if assert_io {
        if let Some(io) = &io_expr {
            m.push_str(&format!(
                "        if (!rst) begin\n            assert ({io});\n        end\n"
            ));
        }
    }
    m.push_str("    end\n`endif\nendmodule\n");

    let mut notes = vec![format!(
        "reg_equiv census: a {} registers ({} instances), b {} registers ({} instances), {} pairs, {} outputs, exclusions a {:?} b {:?}",
        census_a.len(),
        elab_a.instances.len(),
        census_b.len(),
        elab_b.instances.len(),
        map.registers.len(),
        map.outputs.len(),
        map.exclude_a,
        map.exclude_b
    )];
    if let Some(s) = slice {
        notes.push(format!("reg_equiv sliced miter: asserting only `{s}`"));
    }
    for p in &map.registers {
        if p.relation.is_some() {
            notes.push(format!(
                "reg_equiv relation pair `{}`: {} ({} vs {} bits)",
                p.origin,
                p.relation.as_deref().unwrap_or_default(),
                p.width,
                p.b_width()
            ));
        }
        if p.phase != 0 {
            notes.push(format!(
                "reg_equiv phase pair `{}`: b lags a by {} cycles",
                p.origin, p.phase
            ));
        }
        if p.init_assumed {
            notes.push(format!(
                "reg_equiv init_assumed pair `{}`: initial equality is a hypothesis of the theorem",
                p.origin
            ));
        }
    }
    if map.io_phase != 0 {
        notes.push(format!(
            "reg_equiv io_phase: b outputs lag a outputs by {} cycles",
            map.io_phase
        ));
    }
    Ok(Miter {
        sv: format!(
            "{}\n{}\n{m}",
            inject_obs_ports(&a.sv, &a.module, &elab_a)?,
            inject_obs_ports(&b.sv, &b.module, &elab_b)?
        ),
        top,
        notes,
    })
}

// ---------------------------------------------------------------------
// Translator auto-annotation: register manifest + census drift gate.
//
// The hand-written map above rots per design revision. The
// translator (ratchet-sv SV export) already knows every
// register it emits: `Emitted::signals` is the leaf-binding
// table (boundary-state leaf -> schedule-versioned SV
// signals, `q` = the register). `RegManifest::from_emitted`
// turns that into a sidecar annotation manifest keyed by
// origin (the leaf spelling), with the equality condition
// derived from the leaf class (slot payload only while
// valid, batch entry only below `len`, Poison payload only
// while init). The original design carries a hand-authored
// manifest with the same origins (constants where it has no
// counterpart register); `map_from_manifests` pairs origins
// into a `RegEquivMap`, so the map is regenerated, not
// maintained.
//
// Drift gate: `RegManifest::check_census` re-censuses the
// SV and requires every register bit annotated or ledgered
// and every annotation present at its declared width. A
// renamed/added/removed/resized register, or a stale
// manifest checked against regenerated SV, refuses by name
// -- map drift fails loudly instead of silently weakening
// the equivalence theorem. Run per corpus design in tests
// (`tests/reg_manifest.rs`), this is the CI census gate.
//
// Hierarchy designs annotate whole: `from_emitted_design`
// keys origins by instance-path leaf (`pipe_valid.out.valid`;
// the top component's own leaves are unprefixed) and
// qualifies each register expression with the SV instance
// path (`pipe_valid.out_valid_q`, top core `core.<reg>`),
// recording every instance so the drift gate also catches
// renamed/removed instances and module swaps. Manifest
// JSON is schema `ratchet.reg-manifest/1` for a flat
// design and `ratchet.reg-manifest/2` when instances are
// recorded, hand-rolled (no new dependency), deterministic
// field order; malformed input, wrong schema, and unknown
// fields refuse by name, never a partial manifest.
//
// Annotation expressions may be concatenations or whole
// memories (split/merged pairing through manifests);
// relation, phase, and init_assumed are hand-map fields,
// not manifest schema. Boundaries: externalized
// instances refuse by name (their state is outside the
// SV text). Plain uninit state (no init leaf) annotates
// with `uninit` and no condition; pairing it refuses by
// name, since its pre-first-write value is arbitrary.

use ratchet_sv::{Emitted, EmittedDesign, LeafClass};

/// One annotated register slice: origin key (instance-path
/// leaf spelling on the Ratchet side, matched origin on
/// the original side), the SV expression in the design
/// scope (register, instance-path register, bit slice of
/// either, or sized constant), width, the condition
/// under which this side's value is meaningful (spelled
/// over origin names, e.g. `req.valid` or
/// `(2 < push_batch.len)`; translated to observation wires
/// at map build), and whether the register is not
/// reset-loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegAnnotation {
    pub origin: String,
    pub expr: String,
    pub width: u32,
    pub cond: Option<String>,
    pub uninit: bool,
}

/// One instance in a hierarchy manifest: the origin path
/// (dot-separated field path from the top component, `""`
/// for the top core; hand-authored manifests spell the SV
/// path here), the SV instance path in the elaborated
/// design (`core` for the top core, flattened `a_b` for a
/// nested Ratchet instance, nested `u_mid.u_leaf` in a
/// hand-written hierarchy), its module, and the component
/// it came from (empty when hand-authored).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegInstance {
    pub path: String,
    pub sv_path: String,
    pub module: String,
    pub component: String,
}

/// Sidecar register annotation manifest for one design
/// (flat or hierarchical).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegManifest {
    pub design: String,
    pub module: String,
    pub clock: String,
    pub reset: String,
    pub reset_active_low: bool,
    /// Recorded instances (hierarchy manifests); empty for
    /// a flat design. When non-empty the drift gate
    /// requires them to match the elaborated SV exactly.
    pub instances: Vec<RegInstance>,
    pub registers: Vec<RegAnnotation>,
    /// Ledgered unmapped registers: (name, reason).
    pub exclusions: Vec<(String, String)>,
    /// Ledgered origins with no counterpart on the other
    /// side: (origin, reason). A whole-register excluded
    /// origin also ledgers its register in the census.
    pub excluded_origins: Vec<(String, String)>,
}

fn derive_cond(
    leaf: &str,
    class: LeafClass,
    uninit: bool,
    leaves: &BTreeSet<&str>,
) -> Option<String> {
    match class {
        LeafClass::SlotPayload => {
            let slot = leaf.split(".payload").next()?;
            let valid = format!("{slot}.valid");
            leaves.contains(valid.as_str()).then_some(valid)
        }
        LeafClass::BatchEntry => {
            let (batch, rest) = leaf.split_once(".entry[")?;
            let idx: u32 = rest.split(']').next()?.parse().ok()?;
            let len = format!("{batch}.len");
            leaves
                .contains(len.as_str())
                .then(|| format!("({idx} < {len})"))
        }
        LeafClass::State if uninit => {
            let plain = format!("{leaf}.init");
            if leaves.contains(plain.as_str()) {
                return Some(plain);
            }
            // Array element: data[0] -> data.init[0].
            if let Some(open) = leaf.rfind('[') {
                let cand = format!("{}.init{}", &leaf[..open], &leaf[open..]);
                if leaves.contains(cand.as_str()) {
                    return Some(cand);
                }
            }
            None
        }
        _ => None,
    }
}

impl RegManifest {
    /// Auto-annotate one emitted module from the
    /// translator's leaf-binding table. Clock/reset are the
    /// emitter convention (`clk`, async active-high `rst`).
    /// Leaves with no register (`#[next]`, slot consumed)
    /// do not annotate.
    pub fn from_emitted(emitted: &Emitted) -> RegManifest {
        let leaves: BTreeSet<&str> = emitted.signals.iter().map(|s| s.leaf.as_str()).collect();
        let registers = emitted
            .signals
            .iter()
            .filter_map(|s| {
                s.q.as_ref().map(|q| RegAnnotation {
                    origin: s.leaf.clone(),
                    expr: q.expr.clone(),
                    width: q.width,
                    cond: derive_cond(&s.leaf, s.class, s.uninit, &leaves),
                    uninit: s.uninit,
                })
            })
            .collect();
        RegManifest {
            design: emitted.component.clone(),
            module: emitted.module_name.clone(),
            clock: "clk".into(),
            reset: "rst".into(),
            reset_active_low: false,
            instances: Vec::new(),
            registers,
            exclusions: Vec::new(),
            excluded_origins: Vec::new(),
        }
    }

    /// Auto-annotate a whole emitted hierarchy design.
    /// Origins are the instance-path leaves of
    /// `EmittedDesign::signals`; each register expression
    /// is qualified with the SV instance name of the
    /// instance owning the leaf (the top core's own leaves
    /// qualify with `core`, a nested instance with its
    /// flattened wrapper name), and every instantiated
    /// module is recorded for the drift gate. Refuses by
    /// name: externalized instances (state outside the SV
    /// text) and `expose_versions` emissions (the leaf
    /// table then names observation ports, not registers;
    /// re-emit without it).
    pub fn from_emitted_design(emitted: &EmittedDesign) -> Result<RegManifest, String> {
        let mut instances: Vec<RegInstance> = Vec::new();
        for inst in &emitted.instances {
            if inst.external {
                return Err(format!(
                    "reg manifest {}: instance `{}` ({}) is externalized (refused by name; its state is outside the SV text)",
                    emitted.component, inst.path, inst.component
                ));
            }
            // Pure-wiring instances instantiate no module:
            // the top reports the wrapper itself, a child
            // reports an empty module name.
            if inst.module_name.is_empty()
                || (inst.path.is_empty() && inst.module_name == emitted.top_module)
            {
                continue;
            }
            instances.push(RegInstance {
                path: inst.path.clone(),
                sv_path: inst.instance_name.clone(),
                module: inst.module_name.clone(),
                component: inst.component.clone(),
            });
        }
        let leaves: BTreeSet<&str> = emitted.signals.iter().map(|s| s.leaf.as_str()).collect();
        let mut registers = Vec::new();
        for sig in &emitted.signals {
            let Some(q) = &sig.q else { continue };
            if q.obs.is_some() {
                return Err(format!(
                    "reg manifest {}: leaf `{}` names an observation port (refused by name; re-emit the design without expose_versions)",
                    emitted.component, sig.leaf
                ));
            }
            // Owning instance: longest origin path that
            // prefixes the leaf (the top core's path is "").
            let owner = instances
                .iter()
                .filter(|inst| {
                    inst.path.is_empty()
                        || sig
                            .leaf
                            .strip_prefix(&inst.path)
                            .is_some_and(|rest| rest.starts_with('.'))
                })
                .max_by_key(|inst| inst.path.len())
                .ok_or_else(|| {
                    format!(
                        "reg manifest {}: leaf `{}` has a register but no owning instance (refused by name)",
                        emitted.component, sig.leaf
                    )
                })?;
            registers.push(RegAnnotation {
                origin: sig.leaf.clone(),
                expr: format!("{}.{}", owner.sv_path, q.expr),
                width: q.width,
                cond: derive_cond(&sig.leaf, sig.class, sig.uninit, &leaves),
                uninit: sig.uninit,
            });
        }
        Ok(RegManifest {
            design: emitted.component.clone(),
            module: emitted.top_module.clone(),
            clock: "clk".into(),
            reset: "rst".into(),
            reset_active_low: false,
            instances,
            registers,
            exclusions: Vec::new(),
            excluded_origins: Vec::new(),
        })
    }

    /// The equivalence side this manifest describes.
    pub fn side(&self, sv: String) -> RegEquivSide {
        RegEquivSide {
            module: self.module.clone(),
            sv,
            clock_port: self.clock.clone(),
            reset_port: self.reset.clone(),
            reset_active_low: self.reset_active_low,
        }
    }

    /// Census drift gate: the manifest against the SV it
    /// annotates. The whole hierarchy is elaborated from
    /// the manifest module; every census register bit must
    /// be covered by an annotation slice or a ledgered
    /// exclusion, every annotation must name a census
    /// register at its declared width, and recorded
    /// instances must match the elaborated instances
    /// exactly (path and module). Any drift refuses by
    /// name.
    pub fn check_census(&self, sv: &str) -> Result<(), String> {
        let drift = |e: String| format!("reg manifest drift ({}): {e}", self.design);
        let elab = elaborate(sv, &self.module).map_err(drift)?;
        let census = &elab.census;
        if !self.instances.is_empty() {
            let mut recorded: BTreeMap<&str, &RegInstance> = BTreeMap::new();
            for inst in &self.instances {
                if recorded.insert(inst.sv_path.as_str(), inst).is_some() {
                    return Err(drift(format!(
                        "duplicate recorded instance `{}` (refused by name)",
                        inst.sv_path
                    )));
                }
            }
            for (path, module) in &elab.instances {
                match recorded.get(path.as_str()) {
                    None => {
                        return Err(drift(format!(
                            "instance `{path}` ({module}) is not recorded in the manifest (refused by name)"
                        )));
                    }
                    Some(inst) if inst.module != *module => {
                        return Err(drift(format!(
                            "instance `{path}` is module {module} in the SV but {} in the manifest (refused by name)",
                            inst.module
                        )));
                    }
                    _ => {}
                }
            }
            for inst in &self.instances {
                if !elab.instances.iter().any(|(p, _)| p == &inst.sv_path) {
                    return Err(drift(format!(
                        "recorded instance `{}` ({}) is not in the SV hierarchy (refused by name)",
                        inst.sv_path, inst.module
                    )));
                }
            }
        }
        let mut covered: BTreeMap<String, Vec<(u32, u32, String)>> = BTreeMap::new();
        let mut origins: BTreeSet<&str> = BTreeSet::new();
        for a in &self.registers {
            if !origins.insert(a.origin.as_str()) {
                return Err(drift(format!(
                    "duplicate origin `{}` (refused by name)",
                    a.origin
                )));
            }
            for (n, lo, hi) in
                parse_expr(&a.expr, a.width, &census, &self.design, &a.origin).map_err(drift)?
            {
                covered.entry(n).or_default().push((lo, hi, a.origin.clone()));
            }
        }
        for (origin, reason) in &self.excluded_origins {
            if reason.trim().is_empty() {
                return Err(drift(format!(
                    "excluded origin `{origin}` has no reason (refused by name)"
                )));
            }
            if !origins.contains(origin.as_str()) {
                return Err(drift(format!(
                    "excluded origin `{origin}` is not annotated (refused by name)"
                )));
            }
        }
        check_side(&self.design, census, &covered, &self.exclusions).map_err(drift)
    }

    /// Serialize as manifest JSON: schema
    /// `ratchet.reg-manifest/1` for a flat design,
    /// `ratchet.reg-manifest/2` (with recorded instances)
    /// for a hierarchy design.
    pub fn to_json(&self) -> String {
        fn esc(s: &str, out: &mut String) {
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
        }
        let schema = if self.instances.is_empty() {
            "ratchet.reg-manifest/1"
        } else {
            "ratchet.reg-manifest/2"
        };
        let mut o = format!("{{\n  \"schema\": \"{schema}\"");
        for (k, v) in [
            ("design", &self.design),
            ("module", &self.module),
            ("clock", &self.clock),
            ("reset", &self.reset),
        ] {
            o.push_str(&format!(",\n  \"{k}\": "));
            esc(v, &mut o);
        }
        o.push_str(&format!(
            ",\n  \"reset_active_low\": {}",
            self.reset_active_low
        ));
        if !self.instances.is_empty() {
            o.push_str(",\n  \"instances\": [");
            for (i, inst) in self.instances.iter().enumerate() {
                if i > 0 {
                    o.push(',');
                }
                o.push_str("\n    {\"path\": ");
                esc(&inst.path, &mut o);
                o.push_str(", \"sv_path\": ");
                esc(&inst.sv_path, &mut o);
                o.push_str(", \"module\": ");
                esc(&inst.module, &mut o);
                o.push_str(", \"component\": ");
                esc(&inst.component, &mut o);
                o.push('}');
            }
            o.push_str("\n  ]");
        }
        o.push_str(",\n  \"registers\": [");
        for (i, a) in self.registers.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str("\n    {\"origin\": ");
            esc(&a.origin, &mut o);
            o.push_str(", \"expr\": ");
            esc(&a.expr, &mut o);
            o.push_str(&format!(", \"width\": {}, \"cond\": ", a.width));
            match &a.cond {
                Some(c) => esc(c, &mut o),
                None => o.push_str("null"),
            }
            o.push_str(&format!(", \"uninit\": {}}}", a.uninit));
        }
        o.push_str("\n  ],\n  \"exclusions\": [");
        for (i, (n, r)) in self.exclusions.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str("\n    {\"name\": ");
            esc(n, &mut o);
            o.push_str(", \"reason\": ");
            esc(r, &mut o);
            o.push('}');
        }
        o.push_str("\n  ],\n  \"excluded_origins\": [");
        for (i, (n, r)) in self.excluded_origins.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str("\n    {\"origin\": ");
            esc(n, &mut o);
            o.push_str(", \"reason\": ");
            esc(r, &mut o);
            o.push('}');
        }
        o.push_str("\n  ]\n}\n");
        o
    }

    /// Parse manifest JSON (`ratchet.reg-manifest/1` flat
    /// or `ratchet.reg-manifest/2` with instances). Wrong
    /// schema, malformed JSON, missing/unknown fields, and
    /// wrong field types refuse by name.
    pub fn from_json(text: &str) -> Result<RegManifest, String> {
        let v = manifest_json::parse(text)?;
        let obj = manifest_json::obj(&v, "manifest")?;
        let schema = manifest_json::str_field(obj, "schema", "manifest")?;
        let fields: &[&str] = match schema {
            "ratchet.reg-manifest/1" => &[
                "schema",
                "design",
                "module",
                "clock",
                "reset",
                "reset_active_low",
                "registers",
                "exclusions",
                "excluded_origins",
            ],
            "ratchet.reg-manifest/2" => &[
                "schema",
                "design",
                "module",
                "clock",
                "reset",
                "reset_active_low",
                "instances",
                "registers",
                "exclusions",
                "excluded_origins",
            ],
            _ => {
                return Err(format!(
                    "reg manifest: schema `{schema}` is not ratchet.reg-manifest/1 or ratchet.reg-manifest/2 (refused by name)"
                ));
            }
        };
        manifest_json::fields(obj, fields, "manifest")?;
        let mut instances = Vec::new();
        if schema == "ratchet.reg-manifest/2" {
            for item in manifest_json::arr_field(obj, "instances", "manifest")? {
                let r = manifest_json::obj(item, "instances[]")?;
                manifest_json::fields(
                    r,
                    &["path", "sv_path", "module", "component"],
                    "instances[]",
                )?;
                instances.push(RegInstance {
                    path: manifest_json::str_field(r, "path", "instances[]")?.into(),
                    sv_path: manifest_json::str_field(r, "sv_path", "instances[]")?.into(),
                    module: manifest_json::str_field(r, "module", "instances[]")?.into(),
                    component: manifest_json::str_field(r, "component", "instances[]")?.into(),
                });
            }
        }
        let mut registers = Vec::new();
        for item in manifest_json::arr_field(obj, "registers", "manifest")? {
            let r = manifest_json::obj(item, "registers[]")?;
            manifest_json::fields(
                r,
                &["origin", "expr", "width", "cond", "uninit"],
                "registers[]",
            )?;
            registers.push(RegAnnotation {
                origin: manifest_json::str_field(r, "origin", "registers[]")?.into(),
                expr: manifest_json::str_field(r, "expr", "registers[]")?.into(),
                width: manifest_json::u32_field(r, "width", "registers[]")?,
                cond: manifest_json::opt_str_field(r, "cond", "registers[]")?,
                uninit: manifest_json::bool_field(r, "uninit", "registers[]")?,
            });
        }
        let pairs = |key: &str, name_key: &str| -> Result<Vec<(String, String)>, String> {
            let mut out = Vec::new();
            for item in manifest_json::arr_field(obj, key, "manifest")? {
                let r = manifest_json::obj(item, key)?;
                manifest_json::fields(r, &[name_key, "reason"], key)?;
                out.push((
                    manifest_json::str_field(r, name_key, key)?.into(),
                    manifest_json::str_field(r, "reason", key)?.into(),
                ));
            }
            Ok(out)
        };
        Ok(RegManifest {
            design: manifest_json::str_field(obj, "design", "manifest")?.into(),
            module: manifest_json::str_field(obj, "module", "manifest")?.into(),
            clock: manifest_json::str_field(obj, "clock", "manifest")?.into(),
            reset: manifest_json::str_field(obj, "reset", "manifest")?.into(),
            reset_active_low: manifest_json::bool_field(obj, "reset_active_low", "manifest")?,
            instances,
            registers,
            exclusions: pairs("exclusions", "name")?,
            excluded_origins: pairs("excluded_origins", "origin")?,
        })
    }
}

/// Translate a condition spelled over origin names to
/// miter scope for one side: each origin becomes its
/// observation expression. A dotted/indexed token that is
/// not an annotated origin refuses by name (typo guard);
/// plain identifiers pass through as miter wires.
fn translate_cond(
    cond: &str,
    side: &str,
    manifest: &RegManifest,
    origin: &str,
) -> Result<String, String> {
    let mut anns: Vec<&RegAnnotation> = manifest.registers.iter().collect();
    anns.sort_by_key(|a| std::cmp::Reverse(a.origin.len()));
    let bytes = cond.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let boundary_before = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'.');
        let mut replaced = false;
        if boundary_before {
            for a in &anns {
                if cond[i..].starts_with(&a.origin) {
                    let end = i + a.origin.len();
                    let boundary_after = end == bytes.len()
                        || !(bytes[end].is_ascii_alphanumeric()
                            || bytes[end] == b'_'
                            || bytes[end] == b'.'
                            || bytes[end] == b'[');
                    if boundary_after {
                        out.push_str(&format!("({})", obs_expr(side, &a.expr)));
                        i = end;
                        replaced = true;
                        break;
                    }
                }
            }
        }
        if replaced {
            continue;
        }
        // Dotted/indexed token that matched no origin: typo.
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || bytes[i] == b'.'
                    || bytes[i] == b'['
                    || bytes[i] == b']')
            {
                i += 1;
            }
            let tok = &cond[start..i];
            if tok.contains('.') || tok.contains('[') {
                return Err(format!(
                    "reg manifest cond for `{origin}`: `{tok}` is not an annotated origin on side {side} (refused by name)"
                ));
            }
            out.push_str(tok);
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    Ok(out)
}

/// Build the correspondence map by pairing manifest origins.
/// `template` supplies inputs/wires/connections/outputs;
/// register pairs and exclusions come from the manifests.
/// Unmatched origins (not ledgered in `excluded_origins`),
/// width mismatches, plain-uninit pairing, and unknown
/// condition origins refuse by name.
pub fn map_from_manifests(
    a: &RegManifest,
    b: &RegManifest,
    template: RegEquivMap,
) -> Result<RegEquivMap, String> {
    let mut map = template;
    fn excluded<'m>(m: &'m RegManifest) -> BTreeMap<&'m str, &'m str> {
        m.excluded_origins
            .iter()
            .map(|(o, r)| (o.as_str(), r.as_str()))
            .collect()
    }
    let (ex_a, ex_b) = (excluded(a), excluded(b));
    for (m, ex) in [(a, &ex_a), (b, &ex_b)] {
        for (origin, reason) in ex {
            if reason.trim().is_empty() {
                return Err(format!(
                    "reg manifest {}: excluded origin `{origin}` has no reason (refused by name)",
                    m.design
                ));
            }
            if !m.registers.iter().any(|r| r.origin == *origin) {
                return Err(format!(
                    "reg manifest {}: excluded origin `{origin}` is not annotated (refused by name)",
                    m.design
                ));
            }
        }
    }
    let b_by_origin: BTreeMap<&str, &RegAnnotation> =
        b.registers.iter().map(|r| (r.origin.as_str(), r)).collect();
    let mut paired_b: BTreeSet<&str> = BTreeSet::new();
    for ra in &a.registers {
        if ex_a.contains_key(ra.origin.as_str()) || ex_b.contains_key(ra.origin.as_str()) {
            continue;
        }
        let rb = b_by_origin.get(ra.origin.as_str()).ok_or_else(|| {
            format!(
                "reg manifest map: origin `{}` annotated on {} has no counterpart on {} and is not ledgered in excluded_origins (refused by name)",
                ra.origin, a.design, b.design
            )
        })?;
        paired_b.insert(rb.origin.as_str());
        if ra.width != rb.width {
            return Err(format!(
                "reg manifest map: origin `{}` width {} on {} vs {} on {} (refused by name)",
                ra.origin, ra.width, a.design, rb.width, b.design
            ));
        }
        for (r, m) in [(ra, a), (rb, b)] {
            if r.uninit && r.cond.is_none() {
                return Err(format!(
                    "reg manifest map: origin `{}` on {} is plain uninit state with no condition (refused by name; pre-first-write value is arbitrary)",
                    r.origin, m.design
                ));
            }
        }
        let cond_a = ra
            .cond
            .as_deref()
            .map(|c| translate_cond(c, "a", a, &ra.origin))
            .transpose()?;
        let cond_b = rb
            .cond
            .as_deref()
            .map(|c| translate_cond(c, "b", b, &rb.origin))
            .transpose()?;
        let cond = match (cond_a, cond_b) {
            (Some(x), Some(y)) => Some(format!("({x} && {y})")),
            (x, y) => x.or(y),
        };
        map.registers.push(RegPair {
            origin: ra.origin.clone(),
            a_expr: ra.expr.clone(),
            b_expr: rb.expr.clone(),
            width: ra.width,
            cond,
            relation: None,
            b_width: None,
            phase: 0,
            init_assumed: false,
        });
    }
    for rb in &b.registers {
        if ex_a.contains_key(rb.origin.as_str()) || ex_b.contains_key(rb.origin.as_str()) {
            continue;
        }
        if !paired_b.contains(rb.origin.as_str()) {
            return Err(format!(
                "reg manifest map: origin `{}` annotated on {} has no counterpart on {} and is not ledgered in excluded_origins (refused by name)",
                rb.origin, b.design, a.design
            ));
        }
    }
    // Exclusions: manifest ledger plus whole-register
    // excluded origins (their register bits are otherwise
    // unmapped state).
    for (m, ex, dst) in [
        (a, &ex_a, &mut map.exclude_a),
        (b, &ex_b, &mut map.exclude_b),
    ] {
        dst.extend(m.exclusions.iter().cloned());
        for r in &m.registers {
            if let Some(reason) = ex.get(r.origin.as_str()) {
                let e = r.expr.trim();
                if e.contains('\'') {
                    continue;
                }
                if e.contains('[') || e.starts_with('{') {
                    return Err(format!(
                        "reg manifest {}: excluded origin `{}` is a slice/concatenation `{e}`; ledger its register bits explicitly (refused by name)",
                        m.design, r.origin
                    ));
                }
                if !dst.iter().any(|(n, _)| n == e) {
                    dst.push((e.to_string(), reason.to_string()));
                }
            }
        }
    }
    Ok(map)
}

/// Minimal JSON reader for the manifest schema (hand-rolled,
/// no new dependency). Only the shapes `to_json` emits need
/// to round-trip; anything else is a named refusal.
mod manifest_json {
    #[derive(Clone, Debug, PartialEq)]
    pub enum Json {
        Null,
        Bool(bool),
        Num(f64),
        Str(String),
        Arr(Vec<Json>),
        Obj(Vec<(String, Json)>),
    }

    pub fn parse(text: &str) -> Result<Json, String> {
        let mut p = Parser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        let v = p.value()?;
        p.ws();
        if p.pos != p.bytes.len() {
            return Err("reg manifest JSON: trailing data (refused by name)".into());
        }
        Ok(v)
    }

    struct Parser<'a> {
        bytes: &'a [u8],
        pos: usize,
    }

    impl Parser<'_> {
        fn err(&self, what: &str) -> String {
            format!("reg manifest JSON at byte {}: {what} (refused by name)", self.pos)
        }
        fn ws(&mut self) {
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
        }
        fn peek(&mut self) -> Result<u8, String> {
            self.ws();
            self.bytes
                .get(self.pos)
                .copied()
                .ok_or_else(|| self.err("unexpected end"))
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
                            _ => return Err(self.err("object key is not a string")),
                        };
                        if self.peek()? != b':' {
                            return Err(self.err("expected `:`"));
                        }
                        self.pos += 1;
                        let val = self.value()?;
                        obj.push((key, val));
                        match self.peek()? {
                            b',' => self.pos += 1,
                            b'}' => {
                                self.pos += 1;
                                return Ok(Json::Obj(obj));
                            }
                            _ => return Err(self.err("expected `,` or `}`")),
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
                            _ => return Err(self.err("expected `,` or `]`")),
                        }
                    }
                }
                b'"' => Ok(Json::Str(self.string()?)),
                b't' => self.literal("true", Json::Bool(true)),
                b'f' => self.literal("false", Json::Bool(false)),
                b'n' => self.literal("null", Json::Null),
                _ => self.number(),
            }
        }
        fn literal(&mut self, word: &str, v: Json) -> Result<Json, String> {
            if self.bytes[self.pos..].starts_with(word.as_bytes()) {
                self.pos += word.len();
                Ok(v)
            } else {
                Err(self.err("bad literal"))
            }
        }
        fn number(&mut self) -> Result<Json, String> {
            let start = self.pos;
            while self.pos < self.bytes.len()
                && matches!(self.bytes[self.pos], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
            {
                self.pos += 1;
            }
            let text = std::str::from_utf8(&self.bytes[start..self.pos])
                .map_err(|_| self.err("bad number"))?;
            text.parse::<f64>()
                .map(Json::Num)
                .map_err(|_| self.err("bad number"))
        }
        fn string(&mut self) -> Result<String, String> {
            // Caller peeked the opening quote.
            self.pos += 1;
            let mut out = String::new();
            loop {
                let c = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| self.err("unterminated string"))?;
                self.pos += 1;
                match c {
                    b'"' => return Ok(out),
                    b'\\' => {
                        let e = *self
                            .bytes
                            .get(self.pos)
                            .ok_or_else(|| self.err("unterminated escape"))?;
                        self.pos += 1;
                        match e {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'b' => out.push('\u{8}'),
                            b'f' => out.push('\u{c}'),
                            b'u' => {
                                let hex = self
                                    .bytes
                                    .get(self.pos..self.pos + 4)
                                    .ok_or_else(|| self.err("bad \\u escape"))?;
                                let hex = std::str::from_utf8(hex)
                                    .map_err(|_| self.err("bad \\u escape"))?;
                                let n = u32::from_str_radix(hex, 16)
                                    .map_err(|_| self.err("bad \\u escape"))?;
                                self.pos += 4;
                                out.push(
                                    char::from_u32(n).ok_or_else(|| self.err("bad \\u escape"))?,
                                );
                            }
                            _ => return Err(self.err("bad escape")),
                        }
                    }
                    _ => {
                        // UTF-8 continuation: copy the full char.
                        let rest = &self.bytes[self.pos - 1..];
                        let s = std::str::from_utf8(rest)
                            .map_err(|_| self.err("bad UTF-8 in string"))?;
                        let ch = s.chars().next().ok_or_else(|| self.err("bad string"))?;
                        out.push(ch);
                        self.pos += ch.len_utf8() - 1;
                    }
                }
            }
        }
    }

    pub fn obj<'a>(v: &'a Json, what: &str) -> Result<&'a [(String, Json)], String> {
        match v {
            Json::Obj(o) => Ok(o),
            _ => Err(format!(
                "reg manifest: {what} is not an object (refused by name)"
            )),
        }
    }
    pub fn fields(obj: &[(String, Json)], allowed: &[&str], what: &str) -> Result<(), String> {
        for (k, _) in obj {
            if !allowed.contains(&k.as_str()) {
                return Err(format!(
                    "reg manifest: {what} field `{k}` unknown (refused by name)"
                ));
            }
        }
        for k in allowed {
            if !obj.iter().any(|(n, _)| n == k) {
                return Err(format!(
                    "reg manifest: {what} field `{k}` missing (refused by name)"
                ));
            }
        }
        Ok(())
    }
    fn field<'a>(obj: &'a [(String, Json)], key: &str, what: &str) -> Result<&'a Json, String> {
        obj.iter()
            .find(|(n, _)| n == key)
            .map(|(_, v)| v)
            .ok_or_else(|| format!("reg manifest: {what} field `{key}` missing (refused by name)"))
    }
    pub fn str_field<'a>(
        obj: &'a [(String, Json)],
        key: &str,
        what: &str,
    ) -> Result<&'a str, String> {
        match field(obj, key, what)? {
            Json::Str(s) => Ok(s),
            _ => Err(format!(
                "reg manifest: {what} field `{key}` is not a string (refused by name)"
            )),
        }
    }
    pub fn opt_str_field(
        obj: &[(String, Json)],
        key: &str,
        what: &str,
    ) -> Result<Option<String>, String> {
        match field(obj, key, what)? {
            Json::Null => Ok(None),
            Json::Str(s) => Ok(Some(s.clone())),
            _ => Err(format!(
                "reg manifest: {what} field `{key}` is not a string or null (refused by name)"
            )),
        }
    }
    pub fn bool_field(obj: &[(String, Json)], key: &str, what: &str) -> Result<bool, String> {
        match field(obj, key, what)? {
            Json::Bool(b) => Ok(*b),
            _ => Err(format!(
                "reg manifest: {what} field `{key}` is not a bool (refused by name)"
            )),
        }
    }
    pub fn u32_field(obj: &[(String, Json)], key: &str, what: &str) -> Result<u32, String> {
        match field(obj, key, what)? {
            Json::Num(n) if *n >= 0.0 && n.fract() == 0.0 && *n <= u32::MAX as f64 => Ok(*n as u32),
            _ => Err(format!(
                "reg manifest: {what} field `{key}` is not a u32 (refused by name)"
            )),
        }
    }
    pub fn arr_field<'a>(
        obj: &'a [(String, Json)],
        key: &str,
        what: &str,
    ) -> Result<&'a [Json], String> {
        match field(obj, key, what)? {
            Json::Arr(a) => Ok(a),
            _ => Err(format!(
                "reg manifest: {what} field `{key}` is not an array (refused by name)"
            )),
        }
    }
}
